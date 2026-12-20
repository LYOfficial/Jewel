# SPDX-License-Identifier: GPL-3.0-or-later
"""Private Registry in the disposable inner daemon's isolated network namespace."""
import base64
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import subprocess
import sys
import tempfile
import traceback
from uuid import UUID

import demo_endpoint
from demo_fixtures import candidates
import demo_lease
from demo_receipts import DIGEST_OK, REGISTRY_OK
from demo_registry_checks import _inventory, _remove, exercise
import demo_registry_seed as seed


IMAGE = 'public.ecr.aws/docker/library/registry:3@sha256:5899cc96578f6bebce9d7cf8a910ced5f15b42ca5914544d2552ba8e89cfb92a'
ISOLATE = ['--pull', 'never', '--read-only', '--security-opt', 'no-new-privileges', '--cap-drop', 'ALL',
           '--pids-limit', '96', '--memory', '160m']
CERTS = '/etc/docker/certs.d/' + seed.HOST


def run(*args, data=b'', fail=False, logs=False):
    # Capture both streams; no CLI errors or response bodies in public output.
    result = subprocess.run(args, input=data, capture_output=True, timeout=50)
    assert (result.returncode == 0) != fail
    return result.stdout + result.stderr if fail or logs else result.stdout


def compose(*args, **kwargs):
    return run('docker', 'compose', '--profile', 'demo', *args, **kwargs)


def inside(service, *args, **kwargs):
    return compose('exec', '-T', service, *args, **kwargs)


def engine(*args, **kwargs):
    return inside('demo-engine', 'docker', *args, **kwargs)


def container(ident):
    assert re.fullmatch('[0-9a-f]{64}', ident)
    item, = json.loads(run('docker', 'inspect', '--type', 'container', ident))
    assert item['Id'] == ident and item['State']['Running']
    return item


def service(name, project):
    item = container(compose('ps', '-q', name).decode().strip())
    labels = item['Config']['Labels']
    assert labels['com.docker.compose.project'] == project and labels['com.docker.compose.service'] == name
    return item


def isolated_network(project):
    item = service('demo-engine', project)
    assert item['HostConfig']['NetworkMode'] == 'none' and not item['HostConfig']['PortBindings']
    assert engine('info', '--format', '{{.Driver}}').strip() == b'vfs'
    config = json.loads(engine('info', '--format', '{{json .RegistryConfig}}'))
    assert not config['InsecureRegistryCIDRs'] and not config.get('Mirrors')
    assert all(index['Secure'] for index in config['IndexConfigs'].values())
    return 'container:' + item['Id']


def helper(project, network):
    return [*demo_lease.helper(project), *ISOLATE, '--network', network]


def python(project, network, code, data, *mounts):
    image = os.environ['JEWEL_DEMO_PYTHON']
    assert re.fullmatch('sha256:[0-9a-f]{64}', image)
    return run(*helper(project, network), '-i', *mounts, image, 'python3', '-I', '-c', code,
               data=json.dumps(data).encode())


@contextmanager
def registry(project, network, root, image):
    # The four lease-owned files may be mode 0600 under a different host UID.
    # No other host paths, Docker sockets or project volumes are mounted.
    config = ['REGISTRY_HTTP_ADDR=127.0.0.1:443', 'REGISTRY_HTTP_TLS_CERTIFICATE=/fixture/server.crt',
              'REGISTRY_HTTP_TLS_KEY=/fixture/server.key', 'REGISTRY_AUTH=htpasswd',
              'REGISTRY_AUTH_HTPASSWD_REALM=Jewel', 'REGISTRY_AUTH_HTPASSWD_PATH=/fixture/htpasswd',
              'REGISTRY_LOG_LEVEL=error', 'REGISTRY_LOG_ACCESSLOG_DISABLED=true']
    ident = run(*helper(project, network), '-d', '--cap-add', 'NET_BIND_SERVICE', '--cap-add', 'DAC_OVERRIDE',
                '--mount', f'type=bind,src={root},dst=/fixture,readonly',
                '--tmpfs', '/var/lib/registry:rw,noexec,nosuid,nodev,size=32m',
                *[arg for value in config for arg in ('-e', value)], image).decode().strip()
    assert re.fullmatch('[0-9a-f]{64}', ident)
    try:
        item = container(ident)
        assert item['Config']['Labels'][demo_lease.HELPER] == project
        assert item['HostConfig']['NetworkMode'] == network and not item['HostConfig']['PortBindings']
        yield ident
    finally:
        run('docker', 'rm', '-fv', ident)


@contextmanager
def trusted(digest, root):
    # Prove the actual daemon rejects the unknown CA, not merely that a
    # separate HTTPS client checks certificates. Never send auth in this probe.
    reference = seed.REPOSITORY + '@' + digest
    inside('demo-engine', 'sh', '-ec', 'test ! -e "$1"', 'check', CERTS)
    error = engine('image', 'pull', reference, fail=True)
    assert b'x509: certificate signed by unknown authority' in error
    inside('demo-engine', 'sh', '-ec', 'mkdir -p /etc/docker/certs.d && mkdir "$1"', 'trust', CERTS)
    try:
        inside('demo-engine', 'sh', '-ec', 'cat > "$1/ca.crt"', 'trust', CERTS, data=(root / 'ca.crt').read_bytes())
        error = engine('image', 'pull', reference, fail=True)
        assert any(code in error.lower() for code in (b'no basic auth credentials', b'unauthorized', b'401'))
        yield
    finally:
        inside('demo-engine', 'sh', '-ec', 'rm -f "$1/ca.crt" && rmdir "$1"', 'untrust', CERTS)


@contextmanager
def authorized(project, server_id):
    assert str(UUID(server_id)) == server_id
    pin = inside('sshd-deploy', 'ssh-keygen', '-lf', '/etc/ssh/ssh_host_ed25519_key.pub').decode().split()[1]
    assert re.fullmatch('SHA256:[A-Za-z0-9+/]{43}', pin)
    toml = (f'[[deploy.registry_targets]]\nserver_id = "{server_id}"\nfingerprint = "{pin}"\n'
            f'repository = "{seed.REPOSITORY}"\n')
    controller = service('jewel', project)

    def restart():
        compose('restart', 'jewel')
        compose('up', '-d', '--no-deps', '--no-build', '--pull', 'never', '--wait', 'jewel')
        demo_endpoint.verify()
        observed = service('jewel', project)
        assert observed['Id'] == controller['Id'] and observed['Image'] == controller['Image']
        inside('jewel', 'curl', '-fsS', '--max-time', '5', 'http://127.0.0.1:3000/readyz')

    inside('jewel', 'sh', '-ec', 'set -C; umask 077; cat > /data/demo-registry.toml', data=toml.encode())
    try:
        restart()
        yield
    finally:
        inside('jewel', 'rm', '/data/demo-registry.toml')
        restart()


def verify_records(ident, receipts, username, secret):
    markers = [username.encode(), secret.encode()]
    for password in (secret, 'wrong-' + secret):
        markers.append(base64.b64encode(f'{username}:{password}'.encode()))
        auth = dict(username=username, password=password, serveraddress=seed.HOST)
        for order in (True, False):
            markers.append(base64.urlsafe_b64encode(json.dumps(auth, sort_keys=order, separators=(',', ':')).encode()))

    def check(data):
        assert not any(marker in data for marker in markers)

    check(run('docker', 'logs', ident, logs=True))
    check(compose('logs', '--no-color', 'jewel', 'sshd-deploy', 'demo-engine', logs=True))
    database = inside('jewel', 'cat', '/data/jewel.db', '/data/jewel.db-wal')
    assert database.startswith(b'SQLite format 3') and receipts[0]['digest'].encode() in database
    check(database)
    check(inside('sshd-deploy', 'tar', '-C', '/', '-cf', '-', 'home/jewel', 'tmp'))
    inside('sshd-deploy', 'test', '!', '-e', '/home/jewel/.docker/config.json')
    records = inside('sshd-deploy', 'sh', '-ec',
                     'cd /home/jewel/.jewel/registry-pulls; for f in *.json; do cat "$f"; echo; done')
    rows = [json.loads(line) for line in records.splitlines()]
    expected = {r['operation_id']: r for r in receipts}
    assert len(rows) == len(expected) == len(receipts) and len(rows) in (2, 4)
    for row in rows:
        target = row['target']
        receipt = expected.pop(target['operation_id'])
        assert target == {k: receipt[k] for k in ('operation_id', 'server_id', 'repository', 'digest', 'version')}
        assert row['outcome'] == ('failed' if receipt['state'] == 'failed' else {'verified': receipt['image_id']})
        assert target['operation_id'].encode() in database
        encoded = json.dumps([target, row['outcome']], separators=(',', ':')).encode()
        assert row['checksum'] == hashlib.sha256(encoded).hexdigest()


def offline_runtime():
    arch = inside('demo-engine', 'uname', '-m').decode().strip()
    assert arch in ('x86_64', 'aarch64')
    return {name: base64.b64encode(inside('demo-engine', 'cat', '/' + name)).decode()
            for name in ('bin/busybox', f'lib/ld-musl-{arch}.so.1')}


def main(base, server_id, revision, image):
    import demo_digest

    assert image in candidates(IMAGE, os.getenv('RUNNER_ENVIRONMENT') == 'github-hosted')
    assert re.fullmatch('[a-f0-9]{40}', revision)
    project = os.environ['COMPOSE_PROJECT_NAME']
    assert demo_lease.PROJECT.fullmatch(project) and project.startswith('jewel-e2e-')
    assert base == 'http://' + os.environ['JEWEL_HTTP_BIND']
    demo_endpoint.local_engine()
    demo_endpoint.verify()
    work = demo_lease.ROOT / project / 'work'
    demo_lease.private(work)
    # Even KEEP runs must be recoverable if interrupted with live credentials.
    keep = os.getenv('KEEP_JEWEL_E2E') == '1'
    if keep:
        demo_lease.mark(work.parent, demo_lease.engine())
    network = isolated_network(project)
    session = sys.stdin.readline().strip()
    username, secret = secrets.token_hex(16), secrets.token_hex(24)
    # Use the pinned Python 3.11 fixture's libcrypt, including on minimal VMs.
    entry = python(project, 'none', '''import crypt, json, sys
user, password = json.load(sys.stdin)
print(user + ':' + crypt.crypt(password, crypt.mksalt(crypt.METHOD_BLOWFISH)))''', [username, secret])
    with tempfile.TemporaryDirectory(dir=work) as directory:
        root = Path(directory)
        seed.prepare(root, username, secret, entry)
        with registry(project, network, root, image) as ident:
            code = Path(seed.__file__).read_text() + '''\nimport sys
print(json.dumps(seed(Path('/'), *json.load(sys.stdin))))'''
            def publish(runtime=None):
                return json.loads(python(project, network, code, [username, secret, runtime],
                                         '--user', f'{os.getuid()}:{os.getgid()}',
                                         '--mount', f'type=bind,src={root}/ca.crt,dst=/ca.crt,readonly'))

            digest, image_id = publish()
            runtime = offline_runtime()
            pair = [publish(runtime), publish(runtime)]
            assert len({digest, image_id, *pair[0], *pair[1]}) == 6
            before = _inventory()
            with trusted(digest, root), authorized(project, server_id):
                receipts = exercise(base, session, server_id, seed.REPOSITORY, digest, image_id, username, secret,
                                    offline=pair)
                assert len(receipts) == 4
                verify_records(ident, receipts, username, secret)
    # Registry, CA, credentials and target authorization are gone before switch.
    old, new = [(seed.REPOSITORY + '@' + manifest, config) for manifest, config in pair]
    observed = _inventory()
    with_old = [row for row in observed if row[0] != new[1]]
    assert [row for row in with_old if row[0] != old[1]] == before
    demo_digest.exercise(revision, *old, *new)
    _remove(*new, with_old)
    _remove(*old, before)
    if keep:
        (work.parent / 'owner').unlink()
    print(REGISTRY_OK)
    print(DIGEST_OK)


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    if sys.argv[1:] == ['image']:
        print(IMAGE)
    else:
        try:
            main(*sys.argv[1:])
        except Exception as exc:
            modules = {'demo_registry.py': 'main', 'demo_registry_checks.py': 'checks',
                       'demo_registry_seed.py': 'seed', 'demo_digest.py': 'digest'}
            frame = next(f for f in reversed(traceback.extract_tb(exc.__traceback__)) if Path(f.filename).name in modules)
            print(f'Registry diagnostic: module={modules[Path(frame.filename).name]} line={frame.lineno}', file=sys.stderr)
            raise SystemExit(1) from None
