# SPDX-License-Identifier: GPL-3.0-or-later
"""Prepare a pinned, disposable Ubuntu VM using the scanned Jewel controller."""
from contextlib import closing
import json
import os
from pathlib import Path
import re
import signal
import sqlite3
import subprocess
import sys
import tempfile
import traceback

from demo_worker_cluster import SCRIPTS, controller, runtime, terminate
from demo_worker_native import GuestFailure, baseline, verify
from demo_worker_verify import same_json
from install_runtime import verify_archive


def check_probe(suite, receipt, server_id, pin, *, initial=False):
    assert suite in ('native-jammy', 'native-noble')
    server, node = receipt['server'], receipt['node']
    expected = dict(id=server_id, role='trusted', user='root', status='ready', host_key_confirmed=1,
                    host_key_fingerprint=pin)
    assert all(same_json(server.get(k), v) for k, v in expected.items())
    assert same_json(server['last_probe']['node'], node)
    assert node['os'] == 'linux' and node['arch'] == 'x86_64' and same_json(node.get('job_deadline'), 1)
    if suite == 'native-noble':
        assert same_json(node.get('parallelism'), 1)
    ready = not initial and suite == 'native-noble' and same_json(node.get('job_sandbox'), 1)
    for feature in ('job_sandbox', 'job_env_pipe', 'agent_sandbox'):
        assert same_json(node.get(feature), int(ready))
    if ready:
        assert 'worker_checks' not in node
    else:
        checks = dict(root=True, git=True, prlimit=True, bwrap=not initial,
                      release='ubuntu_22_04' if suite == 'native-jammy' else 'ubuntu_24_04',
                      python='outdated' if suite == 'native-jammy' else 'ready')
        if not initial:
            checks['bwrap_size'] = suite == 'native-noble'
        assert same_json(node.get('worker_checks'), checks)
    return ready


def check_capacity(payload, server_id, ready):
    assert same_json(payload.get('workers'), 0) and same_json(payload.get('trusted'), int(ready))
    assert isinstance(payload.get('items'), list) and len(payload['items']) == 1
    item = payload['items'][0]
    expected = dict(id=server_id, name='ubuntu-worker', role='trusted', free_slots=int(ready),
                    reason='ready' if ready else 'sandbox')
    assert all(same_json(item.get(k), v) for k, v in expected.items())


def check_audit(database, server_id, ready):
    with closing(sqlite3.connect(database.resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
        admins = db.execute('SELECT user_id FROM auth_sessions').fetchall()
        assert len(admins) == 1 and admins[0][0]
        rows = db.execute("SELECT event FROM audit_log WHERE json_extract(event,'$.event')="
                          "'server.prepare_worker' ORDER BY id").fetchall()
        assert [json.loads(event) for event, in rows] == [
            dict(event='server.prepare_worker', server_id=server_id, actor=admins[0][0], outcome=stage)
            for stage in ('checking_platform', 'started', 'prepared' if ready else 'sandbox_unavailable')]


def prepare(api, suite, root, port, pin, node_digest):
    address = dict(host='127.0.0.1', port=port, name='ubuntu-worker')
    assert api('servers/identity', address) == dict(fingerprint=pin)
    login = dict(method='private_key', private_key=Path('bootstrap').read_text())
    row = api('servers', dict(**address, user='root', role='trusted', region='west', labels=['linux'],
                              capacity=1, host_key_confirmed=True, host_key_fingerprint=pin, login=login), 201)
    assert row['status'] == 'pending' and not row.get('last_probe')
    sid = row['id']
    prefix = 'servers/' + sid
    key = api(prefix + '/key-rotation', dict(action='check'))
    assert key['phase'] == 'ready' and key['next'] is None and key['previous'].startswith('SHA256:')
    before = api(prefix + '/install-node', dict(confirm=True))
    assert not check_probe(suite, before, sid, pin, initial=True)
    check_capacity(api('servers/worker-readiness'), sid, False)
    print(f'Native worker: {suite} pinned root SSH, managed key, Bubblewrap absent and no capacity OK')
    result = api(prefix + '/prepare-worker', dict(confirm=True), 202)
    if result.get('status') != 200:
        code = result.get('body', {}).get('error')
        if isinstance(code, str) and re.fullmatch('worker_prepare_(root|os|packages|account|busy|failed|update|unavailable)', code):
            print('Worker preparation failed:', code, file=sys.stderr)
    assert set(result) == {'status', 'body'} and same_json(result['status'], 200)
    ready = check_probe(suite, result['body'], sid, pin)
    assert check_probe(suite, api(prefix + '/probe', {}), sid, pin) is ready
    assert api(prefix + '/node-update', dict(action='check')) == dict(
        arch='x86_64', installed_sha256=node_digest, bundled_sha256=node_digest)
    if ready:
        assert api(prefix + '/prepare-worker', dict(confirm=True), 409)['error'] == 'worker_prepare_unavailable'
    check_capacity(api('servers/worker-readiness'), sid, ready)
    check_audit(root / 'data' / 'jewel.db', sid, ready)
    return ready


def main(suite, sha, verified, digest, port):
    assert sys.platform == 'linux' and os.geteuid() != 0 and Path('/dev/kvm').is_char_device()
    assert suite in ('native-jammy', 'native-noble') and 0 < int(port) <= 65535
    verify_archive(Path(verified), sha, digest)
    pin = subprocess.check_output(['ssh-keygen', '-E', 'sha256', '-lf', 'host.pub'], timeout=5,
                                  stderr=subprocess.DEVNULL, text=True).split()[1]
    assert re.fullmatch('SHA256:[A-Za-z0-9+/]{43}', pin)

    def ssh(source):
        args = ['ssh', '-F', '/dev/null', '-T', '-i', 'client', '-p', port, '-oBatchMode=yes',
                '-oIdentitiesOnly=yes', '-oPreferredAuthentications=publickey', '-oIdentityAgent=none',
                '-oForwardAgent=no', '-oClearAllForwardings=yes', '-oHostKeyAlgorithms=ssh-ed25519',
                '-oHostKeyAlias=jewel-guest', '-oStrictHostKeyChecking=yes', '-oUserKnownHostsFile=known_hosts',
                '-oGlobalKnownHostsFile=/dev/null', '-oConnectTimeout=5', 'root@127.0.0.1', 'python3 -I -B -']
        reply = subprocess.run(args, input=source.encode(), timeout=45, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
        if not reply.stdout.endswith(b'\n') or len(reply.stdout) > 80:
            raise RuntimeError('Invalid guest response')
        line = reply.stdout[:-1].decode('ascii')
        if reply.returncode != (87 if line.startswith('failed:') else 0):
            raise RuntimeError('Unexpected guest exit status')
        return line

    with tempfile.TemporaryDirectory(prefix='native-') as directory:
        root = Path(directory)
        node_digest = runtime(sha, Path(verified), root)
        boot = baseline(suite, ssh)
        canaries = [b'-----BEGIN OPENSSH PRIVATE KEY-----', Path('bootstrap').read_bytes().splitlines()[1]]
        with controller(root, root / 'jewel', canaries) as (api, _, _password):
            try:
                ready = prepare(api, suite, root, int(port), pin, node_digest)
                outcome = verify(suite, ssh, boot, ready)
                blocked = 'size-missing' if suite == 'native-jammy' else 'apparmor-denied'
                assert outcome == ('ready' if ready else blocked)
            finally:
                api('auth/logout', {}, 204)
    assert not root.exists()
    tmpfs = '64MiB-ENOSPC-reused' if ready else 'blocked'
    print(f'Native worker: {suite} installed, unprivileged, outcome={outcome} trusted={int(ready)} tmpfs={tmpfs} '
          'reprobe, audit, logout and cleanup OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, terminate)
    try:
        main(*sys.argv[1:])
    except GuestFailure as error:
        raise SystemExit('Native worker failed: guest stage=' + error.stage) from None
    except Exception as error:
        frames = [f'{Path(f.filename).name}:{f.lineno}' for f in traceback.extract_tb(error.__traceback__)
                  if Path(f.filename).parent == SCRIPTS]
        raise SystemExit('Native worker failed: ' + type(error).__name__ + ' ' + ' '.join(frames)) from None
