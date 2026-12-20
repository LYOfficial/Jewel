# SPDX-License-Identifier: GPL-3.0-or-later
"""Run the scanned static binaries with a private forge and three KVM workers."""
import base64
from contextlib import closing, contextmanager
import gzip
import hashlib
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import traceback

from demo_endpoint import binding
from demo_worker_enroll import check_probe


SCRIPTS = Path(__file__).resolve().parent
HOSTS = [('linux', 'worker-a'), ('secondary', 'worker-d'), ('report', 'trusted-c')]


def digest(data):
    return hashlib.sha256(data).hexdigest()


def runtime(sha, verified, root):
    # download-artifact checked the outer digest. Read only the two static
    # executables, never unpack arbitrary paths, links or metadata on the host.
    assert re.fullmatch('[a-f0-9]{40}', sha)
    image = (verified / 'image.id').read_text().strip()
    assert re.fullmatch('sha256:[a-f0-9]{64}', image)
    archive = (verified / 'image.tar.gz').read_bytes()
    limit = 192 * 1024**2
    binaries = {}
    with tarfile.open(fileobj=io.BytesIO(archive), mode='r:gz') as tar:
        files = {}
        for item in tar:
            if item.isfile():
                assert item.name not in files and item.size < limit
                files[item.name] = item

        def blob(name):
            data = tar.extractfile(files[name]).read()
            assert name == 'blobs/sha256/' + digest(data)
            return data

        entry, = json.load(tar.extractfile(files['manifest.json']))
        assert entry['RepoTags'] == ['jewel:verified-' + sha] and entry['Config'] == 'blobs/sha256/' + image[7:]
        config = json.loads(blob(entry['Config']))
        assert config['os'] == 'linux' and config['architecture'] == 'amd64'
        for name, expected in zip(entry['Layers'], config['rootfs']['diff_ids'], strict=True):
            raw = blob(name)
            if raw.startswith(b'\x1f\x8b'):
                with gzip.GzipFile(fileobj=io.BytesIO(raw)) as packed:
                    raw = packed.read(limit)
            assert len(raw) < limit and 'sha256:' + digest(raw) == expected
            with tarfile.open(fileobj=io.BytesIO(raw), mode='r:') as layer:
                for member in layer:
                    path = member.name.removeprefix('./')
                    if path in ('usr/local/bin/jewel', 'usr/local/bin/jewel-node'):
                        assert member.isfile() and path not in binaries
                        data = layer.extractfile(member).read()
                        assert data.startswith(b'\x7fELF\x02\x01') and data[18:20] == b'\x3e\x00'
                        binaries[path] = data
    assert len(binaries) == 2
    for path, data in binaries.items():
        dest = root / Path(path).name
        with dest.open('xb') as out:
            out.write(data)
        dest.chmod(0o700)
    print(f'Worker runtime: {sha} {image} {digest(archive)}')
    return digest(binaries['usr/local/bin/jewel-node'])


class Provider(runpy.run_path(str(SCRIPTS / 'demo-model.py'))['Provider']):
    def log_message(self, *args):
        pass


class Fixture(ThreadingHTTPServer):
    def handle_error(self, *args):
        print('Worker model: unexpected fixture request', file=sys.stderr)


def client(port, data, canaries):
    session = None

    def api(path, body=None, status=200, *, method=None):
        headers = {'Content-Type': 'application/json'}
        if session:
            headers['Authorization'] = 'Bearer ' + session
        with closing(HTTPConnection('127.0.0.1', port, timeout=60)) as conn:
            conn.request(method or ('GET' if body is None else 'POST'), '/api/v1/' + path,
                         None if body is None else json.dumps(body).encode(), headers)
            with conn.getresponse() as response:
                if response.status != status:
                    print(f'Worker API: HTTP {response.status} expected {status}', file=sys.stderr)
                    raise AssertionError
                raw = response.read()
                assert not any(value in raw for value in canaries)
                return json.loads(raw) if raw else None

    login = dict(line.split('=', 1) for line in (data / 'bootstrap-admin.txt').read_text().splitlines())
    session = api('auth/login', login)['token']
    password = secrets.token_hex(24)
    canaries.extend([session.encode(), password.encode()])
    api('auth/change-password', dict(username='admin', password=password))
    return api


@contextmanager
def controller(root, binary, canaries):
    data = root / 'data'
    data.mkdir(mode=0o700)
    port = int(binding().split(':')[1])
    master = secrets.token_bytes(32)
    canaries.extend([master, base64.b64encode(master)])
    # QEMU user networking maps 10.0.2.2 to this host's loopback. The agent
    # uses its own SSH tunnel; only the pinned job checkout needs this URL.
    env = {k: v for k, v in os.environ.items() if k in ('PATH', 'HOME', 'TMPDIR', 'SYSTEMROOT', 'TEMP', 'TMP')}
    env.update(JEWEL_DATA_DIR=str(data), JEWEL_MASTER_KEY=base64.b64encode(master).decode(),
               JEWEL_HTTP_HOST='127.0.0.1', JEWEL_HTTP_PORT=str(port), JEWEL_PROBES_INTERVAL_SECONDS='0',
               JEWEL_PUBLIC_BASE_URL=f'http://10.0.2.2:{port}', GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0')
    log = root / 'server.log'
    with log.open('xb') as output:
        proc = subprocess.Popen([binary, 'serve'], cwd=data, env=env, stdin=subprocess.DEVNULL,
                                stdout=output, stderr=output)
        try:
            deadline = time.monotonic() + 25
            while proc.poll() is None and time.monotonic() < deadline:
                try:
                    with closing(HTTPConnection('127.0.0.1', port, timeout=2)) as conn:
                        conn.request('GET', '/readyz')
                        with conn.getresponse() as response:
                            if response.status == 200:
                                break
                except (ConnectionRefusedError, TimeoutError):
                    pass
                time.sleep(.1)
            else:
                raise RuntimeError('controller startup')
            yield client(port, data, canaries), port
            assert proc.poll() is None
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=3)
    assert (data / 'jewel.db').is_file()
    for file in (log, *data.glob('jewel.db*')):
        raw = file.read_bytes()
        assert not any(value in raw for value in canaries)


@contextmanager
def repository(api, port, root, canaries):
    api('organizations', dict(name='Acme', slug='acme'), 201)
    repo = api('repositories', dict(owner='acme', name='e2e-api', visibility='private', default_branch='main'), 201)
    grant = api('git-tokens', dict(title='worker-fixture', repository_id=repo['repository']['id'],
                                   writable=True, days=1), 201)
    canaries.append(grant['token'].encode())
    env = dict(os.environ, GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='2',
               GIT_CONFIG_KEY_0='http.extraHeader', GIT_CONFIG_VALUE_0='Authorization: Bearer ' + grant['token'],
               GIT_CONFIG_KEY_1='http.followRedirects', GIT_CONFIG_VALUE_1='false')

    def git(*args):
        return subprocess.run(['git', *args], cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                              check=True, timeout=30, encoding='utf8').stdout.strip()

    try:
        root.mkdir(mode=0o700)
        git('init', '-q', '-b', 'main')
        git('config', 'user.name', 'Worker fixture')
        git('config', 'user.email', 'demo@localhost')
        git('remote', 'add', 'origin', f'http://127.0.0.1:{port}/git/acme/e2e-api.git')
        yield git
    finally:
        api('git-tokens/' + grant['item']['id'] + '/revoke', {}, 204)


def enroll(api, guests, node_digest):
    assert len({g.pin for g in guests}) == len({g.boot_id for g in guests}) == len({g.key for g in guests}) == 3
    assert [g.host for g in guests] == ['127.0.0.2', '127.0.0.3', '127.0.0.4']
    keys, runners = set(), {}
    for (label, name), guest in zip(HOSTS, guests, strict=True):
        address = dict(host=guest.host, port=guest.port, name=name)
        assert re.fullmatch('SHA256:[a-zA-Z0-9+/]{43}', guest.pin)
        assert api('servers/identity', address) == dict(fingerprint=guest.pin)
        trusted = label == 'report'
        config = dict(**address, user='jewel', role='trusted' if trusted else 'worker', region='west', capacity=1,
                      labels=['linux' if trusted else label], host_key_confirmed=True, host_key_fingerprint=guest.pin)
        row = api('servers', dict(config, login=dict(method='private_key', private_key=guest.key)), 201)
        assert row['status'] == 'pending' and not row.get('last_probe')
        runners[label] = row['id']
        prefix = 'servers/' + row['id']
        key = api(prefix + '/key-rotation', dict(action='check'))
        assert key['phase'] == 'ready' and key['next'] is None and key['previous'].startswith('SHA256:')
        keys.add(key['previous'])
        expected = dict(config, id=row['id'], labels=json.dumps(config['labels']))
        receipt = api(prefix + '/install-node', dict(confirm=True))
        if not check_probe(receipt, expected, 'x86_64'):
            assert check_probe(api(prefix + '/probe', {}), expected, 'x86_64')
        assert api(prefix + '/node-update', dict(action='check')) == dict(
            arch='x86_64', installed_sha256=node_digest, bundled_sha256=node_digest)
        print(f'Worker enrollment: {name} pinned SSH, matching node and sandbox OK')
    assert len(keys) == len(set(runners.values())) == 3 and keys.isdisjoint(g.pin for g in guests)
    return runners


def capacity(api, runners):
    rows = [dict(id=runners[label], name=name, role='trusted' if label == 'report' else 'worker',
                 reason='ready', free_slots=1) for label, name in HOSTS]
    assert api('servers/worker-readiness') == dict(workers=2, trusted=1, items=sorted(rows, key=lambda r: r['name']))


def exercise(root, guests, node_digest):
    from demo_worker_merge import merge
    from demo_worker_verify import verify

    secret = secrets.token_hex(32)
    canaries = [b'-----BEGIN OPENSSH PRIVATE KEY-----', b'demo-secret', b'review-fixture', secret.encode()]
    with Fixture(('127.0.0.1', 0), Provider) as provider, controller(root, root / 'jewel', canaries) as (api, port):
        thread = threading.Thread(target=provider.serve_forever, daemon=True)
        thread.start()
        try:
            runners = enroll(api, guests, node_digest)
            capacity(api, runners)
            with repository(api, port, root / 'repo', canaries) as git:
                run, base, revision = merge(api, git, f'http://127.0.0.1:{provider.server_port}', secret)
                assert re.fullmatch('[0-9a-f]{40}', revision)
                print(f'Worker merge: private agent edit, fixture review, administrator approval and Git {revision}')
            verify(api, run, base, revision, runners, secret)
            for guest in guests:
                guest.check_clean()
            capacity(api, runners)
            api('auth/logout', {}, 204)
        finally:
            provider.shutdown()
            thread.join(timeout=2)
            assert not thread.is_alive()


def main(sha, verified, image):
    from demo_worker_vms import workers

    assert sys.platform == 'linux' and os.geteuid() != 0 and Path('/dev/kvm').is_char_device()
    with tempfile.TemporaryDirectory(prefix='cluster-') as directory:
        root = Path(directory)
        node_digest = runtime(sha, Path(verified), root)
        machines = root / 'guests'
        machines.mkdir(mode=0o700)
        with workers(Path(image), machines) as guests:
            exercise(root, guests, node_digest)
    assert not root.exists()
    print('Worker cluster: three KVM boots, two ordinary jobs, one trusted report, masking and cleanup OK')


def terminate(*args):
    raise InterruptedError


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, terminate)
    try:
        main(*sys.argv[1:])
    except Exception as error:
        # Whitelist filenames and line numbers. Never emit private API, SSH or Git output.
        frames = [f'{Path(f.filename).name}:{f.lineno}' for f in traceback.extract_tb(error.__traceback__)
                  if Path(f.filename).parent == SCRIPTS]
        raise SystemExit('Worker cluster failed: ' + type(error).__name__ + ' ' + ' '.join(frames)) from None
