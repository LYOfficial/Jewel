# SPDX-License-Identifier: GPL-3.0-or-later
"""Use disposable Compose accounts and verify the independent SSH key hand-off."""
import json
import os
import subprocess
import sys
import traceback
from http.client import HTTPConnection, HTTPSConnection
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from demo_receipts import NODE_CREATE_OK, NODE_OFFLINE_OK, NODE_RESUME_OK
from remote_contract import RemoteContract, SSH


def interrupt_upload(compose, post, host, route, request):
    assert host == 'sshd-worker'
    wrapper = '/usr/local/bin/head'
    install = 'set -C; cat > "$1"; chmod 755 "$1"'
    compose(host, 'sh', '-ec', install, 'sh', wrapper, data='''#!/bin/sh
set -euC
if [ "$#" = 2 ] && [ "$1" = -c ] && [ "$2" = 262144 ] &&
   [ ! -f /proc/self/fd/0 ] && [ /proc/self/fd/1 -ef .jewel-upload-v1 ] &&
   [ "$(stat -c %s .jewel-upload-v1)" = 262144 ]; then
    /usr/bin/head -c 17
    # Drain the remainder of the two-block window without acknowledging it.
    drained=$(timeout 10 /usr/bin/head -c 524271 | wc -c)
    test "$drained" -eq 524271
    test "$(stat -c %s .jewel-upload-v1)" = 262161
    : > "$HOME/.resume-cut"
    exit 1
fi
exec /usr/bin/head "$@"
''')
    try:
        failure = post(route, request, 502, receipt=True)
        assert failure == {'error': 'node_upload_incomplete'}
        compose(host, 'test', '-f', '/home/jewel/.resume-cut')
    finally:
        compose(host, 'rm', '-f', wrapper, '/home/jewel/.resume-cut')


def resume_update(compose, post, host, update, apply, current, size, inode, backup):
    # Only the trailing "demo" differs. Interrupt the actual receiver on the
    # disposable worker and compare its partial file to the controller bundle.
    assert host == 'sshd-worker' and size > 3 * 262144
    prefix, partial = compose('jewel', 'sh', '-ec', '''
        for n in 262144 262161; do head -c "$n" /usr/local/bin/jewel-node | sha256sum; done
    ''').splitlines()
    wrapper = '/usr/local/bin/head'
    install = 'set -C; cat > "$1"; chmod 755 "$1"'
    interrupt_upload(compose, post, host, update, apply)

    def retained():
        return compose(host, 'sh', '-ec', '''
            cd /home/jewel/.jewel/bin
            test ! -e "$1" && test ! -L "$1" || exit 1
            test ! -e /home/jewel/.resume-first
            test ! -L .jewel-node.stage-v1/candidate
            test "$(stat -c '%U:%a' .jewel-node.stage-v1)" = jewel:700
            test "$(stat -c '%U:%a:%h:%s' .jewel-upload-v1)" = jewel:600:2:262161
            test .jewel-upload-v1 -ef .jewel-node.stage-v1/candidate
            stat -c '%i:%a:%h:%y:%z' jewel-node .jewel-upload-v1 .jewel-node.stage-v1
            sha256sum jewel-node .jewel-upload-v1
        ''', 'sh', backup, user='jewel')

    before = retained()
    assert before.split(':', 1)[0] == inode.strip()
    assert before.splitlines()[-2:] == [apply['installed_sha256'] + '  jewel-node',
                                       partial.split()[0] + '  .jewel-upload-v1']
    checked = post(update, dict(action='check'), 200)
    assert checked == dict(current, installed_sha256=apply['installed_sha256'],
                           resume=dict(verified_bytes=262144, total_bytes=size))
    assert retained() == before
    confirmed = dict(action='apply', confirm=True, installed_sha256=checked['installed_sha256'],
                     bundled_sha256=checked['bundled_sha256'])
    # Ignore head reading a path or a regular file on stdin (hashing or
    # copying the prefix). Snapshot the pin before the first SSH read.
    compose(host, 'sh', '-ec', install, 'sh', wrapper, data='''#!/bin/sh
set -euC
if [ "$#" = 2 ] && [ "$1" = -c ] && [ ! -f /proc/self/fd/0 ] &&
   [ /proc/self/fd/1 -ef .jewel-upload-v1 ] && [ ! -e "$HOME/.resume-first" ]; then
    { stat -c %s .jewel-upload-v1; sha256sum .jewel-upload-v1; } > "$HOME/.resume-first"
fi
exec /usr/bin/head "$@"
''')
    try:
        probe = post(update, confirmed, 200, receipt=True)
        evidence = compose(host, 'sh', '-ec', '''
            cd /home/jewel/.jewel/bin
            test ! -e .jewel-node.stage-v1 && test ! -L .jewel-node.stage-v1 || exit 1
            test ! -e .jewel-upload-v1 && test ! -L .jewel-upload-v1 || exit 1
            cat /home/jewel/.resume-first
        ''', user='jewel')
        assert evidence.split() == ['262144', prefix.split()[0], '.jewel-upload-v1']
        return probe
    finally:
        compose(host, 'rm', '-f', wrapper, '/home/jewel/.resume-first')


def simulate_old_node(compose, host, node, expected, *, offline=False):
    # The stalled probe can still be executing this inode. Never append to a
    # live ELF (ETXTBSY); publish a separate executable on the same filesystem.
    compose(host, 'python3', '-I', '-c', '''
from hashlib import sha256
import os
from pathlib import Path
import stat
import sys
from tempfile import TemporaryDirectory

node = Path(sys.argv[1])
expected, suffix = sys.argv[2:]
installed = node.lstat()
assert stat.S_ISREG(installed.st_mode) and installed.st_nlink == 1
assert 0 < installed.st_size <= 67108864 - len(suffix)
data = node.read_bytes()
assert sha256(data).hexdigest() == expected
os.umask(0o077)
with TemporaryDirectory(dir=node.parent) as directory:
    old = Path(directory) / 'old'
    with old.open('xb') as stream:
        stream.write(data)
        stream.write(suffix.encode('ascii'))
    old.chmod(0o700)
    assert os.path.samestat(installed, node.lstat())
    if suffix == 'offline-test':
        source = Path(directory) / 'source'
        with source.open('xb') as stream:
            stream.write(data)
        # An existing source, including a dangling symlink, must win.
        os.link(source, str(node) + '.offline')
    old.replace(node)
''', node, expected, 'offline-test' if offline else 'demo', user='jewel')


def offline_update(compose, post, received, host, node, update, current, size):
    # Only on this disposable, sandbox-blocked worker.
    assert host == 'sshd-worker' and size > 1048576
    source = node + '.offline'
    expected = current['bundled_sha256']
    simulate_old_node(compose, host, node, expected, offline=True)
    inode = compose(host, 'stat', '-c', '%i', node).strip()
    old = compose(host, 'sha256sum', node).split()[0]
    assert old != expected and compose(host, 'sha256sum', source).split()[0] == expected
    before = compose(host, 'stat', '-c', '%i %a %U %h', source).split()
    assert before[0] != inode and before[1:] == ['600', 'jewel', '1']
    backup = node + '.backup-' + old
    assert post(update, dict(action='check'), 200) == dict(current, installed_sha256=old)
    request = dict(action='offline', confirm=True, installed_sha256=old, bundled_sha256=expected)
    post(update, request, 403, os.environ['JEWEL_API_TOKEN'])
    start = received()
    result = post(update, request, 200, receipt=True)
    assert 0 < received() - start < 1048576
    assert result['server']['status'] == 'ready'
    assert result['node']['job_sandbox'] == result['node']['agent_sandbox'] == 0
    assert result['node']['worker_checks']['bwrap'] is False
    assert compose(host, 'stat', '-c', '%i %a %U %h', source).split() == before
    assert compose(host, 'stat', '-c', '%i', backup).strip() == inode
    after = compose(host, 'stat', '-c', '%i %a %U %h', node).split()
    assert after[0] not in (inode, before[0]) and after[1:] == ['700', 'jewel', '1']
    assert [line.split()[0] for line in compose(host, 'sha256sum', node, backup, source).splitlines()] == [expected, old, expected]
    assert post(update, dict(action='check'), 200) == current
    assert post(update, request, 409)['error'] == 'node_update_changed'
    compose(host, 'sh', '-ec', '''
        cd /home/jewel/.jewel/bin
        rm "$1" "$2"
        for path in "$1" "$2" .jewel-upload-v1 .jewel-node.stage-v1; do
            test ! -e "$path" && test ! -L "$path" || exit 1
        done
    ''', 'sh', source, backup, user='jewel')


def main(base, role, name, fingerprint):
    assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')
    token = sys.stdin.readline().strip()
    contract = RemoteContract(base, token)
    host = 'sshd-' + role

    def compose(service, *args, data=None, user=None):
        flags = ['--user', user] if user else []
        return subprocess.check_output(['docker', 'compose', 'exec', '-T', *flags, service, *args],
                                       input=data, text=True, timeout=20)

    def post(path, body, expected, auth=token, *, receipt=False):
        endpoint = path if path.startswith('/ssh-keys') else '/servers' + path
        request = Request(base + '/api/v1' + endpoint, json.dumps(body).encode(),
                          {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + auth})
        if receipt:
            request.add_header('X-Jewel-Node-Receipt', '1')
        try:
            response = urlopen(request, timeout=15 if receipt else 45)
        except HTTPError as error:
            response = error
        with response:
            if receipt:
                assert response.status == 202 and response.headers['X-Accel-Buffering'] == 'no'
                if role == 'worker' and path.endswith('/install-node') and expected == 200:
                    # The reader stalls for 17s; neither headers alone nor a
                    # single leading byte can satisfy this socket timeout.
                    assert response.read(2) == b'\n\n'
                    assert post(path, body, 429)['error'] == 'probe_busy'
                    for route, key in (('servers', 'items'), ('bootstrap', 'servers')):
                        req = Request(base + '/api/v1/' + route, headers={'Authorization': 'Bearer ' + token})
                        with urlopen(req, timeout=5) as view:
                            rows = json.load(view)[key]
                        uploads = [(row['id'], row['node_upload']) for row in rows if 'node_upload' in row]
                        (server_id, progress), = uploads
                        assert server_id == path.split('/')[1]
                        assert progress['updating'] is False and progress['elapsed_seconds'] >= 9
                        assert progress['reused'] == progress['received'] == 262144 < progress['total']
                envelope = json.load(response)
                contract.check(path.rsplit('/', 1)[-1], body, response.status, envelope)
                assert envelope['status'] == expected, (role, envelope['status'], envelope['body'].get('error'))
                assert not {'login', 'password', 'private_key'}.intersection(envelope['body'])
                return envelope['body']
            result = json.load(response)
            contract.check(path.rsplit('/', 1)[-1], body, response.status, result)
            if response.status == 422 and result.get('error') == 'node_incompatible':
                logs = subprocess.check_output(['docker', 'compose', 'logs', '--tail', '30', 'jewel'], text=True)
                for stage in ('platform', 'digest', 'startup'):
                    if f'node {stage} check failed' in logs:
                        print(f'{role} node {stage} check failed', file=sys.stderr)
            assert response.status == expected, (role, response.status, result.get('error'))
            assert 'login' not in result and 'password' not in result and 'private_key' not in result
            return result

    address = dict(host=host, port=22)
    post('/identity', address, 403, os.environ['JEWEL_API_TOKEN'])
    assert post('/identity', address, 200) == {'fingerprint': fingerprint}
    if role != 'deploy':
        password = os.environ['DEMO_WORKER_PASSWORD']
        compose(host, 'chpasswd', data='jewel:' + password + '\n')
        login = dict(method='password', password=password)
    else:
        phrase = os.environ['DEMO_KEY_PHRASE']
        encrypted = compose('jewel', 'sh', '-ec', '''
            key=$(mktemp)
            trap 'rm -f "$key"' EXIT
            cp /data/demo_ed25519 "$key"
            read -r phrase
            ssh-keygen -p -P '' -N "$phrase" -f "$key" >/dev/null
            cat "$key"
        ''', data=phrase + '\n')
        login = dict(method='private_key', private_key=encrypted, passphrase=phrase)
    request = dict(**address, name=name, user='jewel', role=role, capacity=2,
                   region='west' if role == 'worker' else 'east', labels=['linux'],
                   host_key_fingerprint=fingerprint, host_key_confirmed=True, login=login)
    path = '/home/jewel/.ssh/authorized_keys'
    before = compose(host, 'cat', path)
    post('', dict(request, host_key_confirmed=False), 400)
    post('', dict(request, host_key_fingerprint='SHA256:mismatch'), 409)
    if role != 'deploy':
        post('', dict(request, login=dict(login, password='wrong')), 502)
    else:
        post('', dict(request, login=dict(login, passphrase='wrong')), 400)
        entry = dict(method='import', title='bootstrap', private_key=encrypted, passphrase=phrase)
        post('/ssh-keys', entry, 403, os.environ['JEWEL_API_TOKEN'])
        post('/ssh-keys', dict(entry, passphrase='wrong'), 400)
        saved = post('/ssh-keys', entry, 201)
        assert set(saved) == {'id', 'title', 'fingerprint', 'public_key', 'created_at'}
        post('/ssh-keys', dict(entry, title='duplicate'), 409)
        request['login'] = dict(method='saved_key', key_id=saved['id'])
        # Pause just after the atomic rename, before the remote command
        # acknowledges it. Only the disposable SSH account sees this shim.
        wrapper = '/usr/local/bin/sync'
        compose(host, 'sh', '-ec', 'set -C; cat > "$1"; chmod 755 "$1"', 'sh', wrapper, data='''#!/bin/sh
set -eu
/usr/bin/sync "$@"
if [ "$1" = . ] && grep -q ' jewel-' authorized_keys; then
    if [ -e "$HOME/.fail-sync" ]; then exit 1; fi
    touch "$HOME/.renamed"
    timeout 10 sh -c 'until [ -e "$HOME/.release" ]; do sleep .05; done'
fi
''')
        url = urlsplit(base)
        client = (HTTPSConnection if url.scheme == 'https' else HTTPConnection)(url.netloc, timeout=10)
        try:
            client.request('POST', url.path + '/api/v1/servers', json.dumps(request),
                           {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
            compose(host, 'timeout', '10', 'sh', '-ec', 'until test -e /home/jewel/.renamed; do sleep .05; done')
            client.close()
            assert ' jewel-' in compose(host, 'cat', path)
            post('/ssh-keys/' + saved['id'] + '/remove', {}, 200)
            compose(host, 'touch', '/home/jewel/.release')
            compose(host, 'timeout', '12', 'sh', '-ec', 'while grep -q " jewel-" "$1"; do sleep .05; done', 'sh', path)
            assert compose(host, 'cat', path) == before
            replacement = post('/ssh-keys', entry, 201)
            assert replacement['id'] != saved['id']
            assert post('', request, 404)['error'] == 'ssh_key_missing'
            saved = replacement
            request['login']['key_id'] = saved['id']
            compose(host, 'touch', '/home/jewel/.fail-sync')
            assert post('', request, 502)['error'] != 'server_registration_unknown'
            assert compose(host, 'cat', path) == before
            print('SSH enrollment: client disconnect, removed key and failed final sync compensated OK', file=sys.stderr)
        finally:
            client.close()
            compose(host, 'unlink', wrapper)
            compose(host, 'rm', '-f', '/home/jewel/.renamed', '/home/jewel/.release', '/home/jewel/.fail-sync')
    assert compose(host, 'cat', path) == before
    # Exercise the exact same name, SSH account and pinned host twice.
    temporary = post('', request, 201)
    occupied = dict(host='duplicate.invalid', port=22, name=name)
    assert post('/identity', occupied, 409)['error'] == 'server_name_taken'
    prefix = '/' + temporary['id']
    revoke = prefix + '/revoke'
    preview = post(revoke, dict(action='check'), 200)
    assert preview == dict(host_key=fingerprint, key=preview['key'], pending=False, archives=0)
    assert preview['key'].startswith('SHA256:') and preview['key'] != fingerprint
    apply = dict(action='apply', confirm=True, expected=preview)
    post(revoke, apply, 403, os.environ['JEWEL_API_TOKEN'])
    post(revoke, dict(apply, confirm=False), 409)
    for stale in (dict(key=fingerprint), dict(host_key=preview['key']), dict(archives=1), dict(pending=True)):
        assert post(revoke, dict(apply, expected=dict(preview, **stale)), 409)['error'] == 'revoke_changed'
    original = compose(host, 'cat', path)
    assert original.startswith(before) and ' jewel-' + temporary['id'] in original

    def revocations():
        with urlopen(base + '/metrics', timeout=10) as response:
            values = dict(s.split() for s in response.read().decode().splitlines() if not s.startswith('#'))
        return int(values['jewel_servers_revocations_pending'])

    if role == 'worker':
        compose(host, 'ln', path, path + '.extra')
        try:
            assert post(revoke, apply, 409)['error'] == 'revoke_inspect'
            assert revocations() == 1 and compose(host, 'cat', path) == original
            assert post('', request, 409)['error'] == 'server_name_taken'
            assert post('/identity', occupied, 409)['error'] == 'server_name_taken'
            post(prefix + '/probe', {}, 409)
            post(prefix + '/key-rotation', dict(action='check'), 409)
            assert post(revoke, apply, 409)['error'] == 'revoke_changed'
            apply['expected'] = post(revoke, dict(action='check'), 200)
            assert apply['expected'] == dict(preview, pending=True)
        finally:
            compose(host, 'unlink', path + '.extra')
        compose(host, 'test', '!', '-e', path + '2')
        compose(host, 'cp', '-p', path, path + '2')
        try:
            assert post(revoke, apply, 409)['error'] == 'revoke_inspect'
            assert revocations() == 1 and compose(host, 'cat', path) == before
        finally:
            compose(host, 'unlink', path + '2')
    if role == 'deploy':
        disable = dict(apply, action='disable', name=name)
        assert post(revoke, dict(disable, name=name + '-other'), 409)['error'] == 'revoke_changed'
        assert post(revoke, disable, 200) == dict(phase='disabled_local', key=preview['key'])
        assert revocations() == 1 and compose(host, 'cat', path) == original
        assert post(revoke, disable, 409)['error'] == 'revoke_changed'
        assert post(revoke, apply, 409)['error'] == 'revoke_changed'
        assert post('/identity', occupied, 409)['error'] == 'server_name_taken'
        post(prefix + '/probe', {}, 409)
        apply['expected'] = post(revoke, dict(action='check'), 200)
        assert apply['expected'] == dict(preview, pending=True)
    assert post(revoke, apply, 200) == dict(phase='revoked', key=preview['key'])
    assert revocations() == 0 and compose(host, 'cat', path) == before
    assert post(revoke, apply, 409)['error'] == 'revoke_unavailable'
    post(prefix + '/probe', {}, 409)
    for endpoint, field in [('bootstrap', 'servers'), ('servers', 'items')]:
        with urlopen(Request(base + '/api/v1/' + endpoint, headers={'Authorization': 'Bearer ' + token}), timeout=10) as r:
            assert all(s['id'] != temporary['id'] for s in json.load(r)[field])
    if role == 'trusted':
        post('', dict(request, role='worker', name='untrusted-alias'), 409)
    assert post('/identity', dict(address, name=name), 200) == {'fingerprint': fingerprint}
    post('', dict(request, host_key_fingerprint='SHA256:mismatch'), 409)
    assert compose(host, 'cat', path) == before
    result = post('', request, 201)
    assert result['id'] != temporary['id'] and result['name'] == temporary['name'] == name
    assert result['status'] == 'pending' and not result.get('last_probe')
    assert post(revoke, apply, 409)['error'] == 'revoke_unavailable'
    print(role, 'SSH offboarding: rejection, bootstrap preservation, replay denial and same-name re-enrollment OK', file=sys.stderr)
    keys = compose(host, 'cat', path)
    assert keys.startswith(before) and keys.count(' jewel-') == 1 and ' jewel-' + result['id'] in keys
    assert post('', request, 409)['error'] == 'server_name_taken'
    if role == 'trusted':
        for other in ('worker', 'deploy'):
            post('', dict(request, name='alias', host='unused.invalid', role=other), 409)
            post('', dict(request, name='alias', host_key_fingerprint='SHA256:other', role=other), 409)
    assert compose(host, 'cat', path).split() == keys.split()
    if role != 'deploy':
        compose(host, 'passwd', '-d', 'jewel')
    else:
        post('/ssh-keys/' + saved['id'] + '/remove', {}, 200)
        post('', dict(request, name=name + '-missing-key'), 404)
    rotate = '/' + result['id'] + '/key-rotation'

    def pending_keys():
        with urlopen(base + '/metrics', timeout=10) as response:
            values = dict(s.split() for s in response.read().decode().splitlines() if not s.startswith('#'))
        return int(values['jewel_servers_key_rotations_pending'])

    post(rotate, dict(action='check'), 403, os.environ['JEWEL_API_TOKEN'])
    state = post(rotate, dict(action='check'), 200)
    assert set(state) == {'previous', 'next', 'phase'} and state['phase'] == 'ready' and state['next'] is None
    assert state['previous'].startswith('SHA256:') and state['previous'] not in (fingerprint, preview['key'])
    change = dict(action='apply', confirm=True, previous=state['previous'], next=None)
    post(rotate, dict(change, previous=fingerprint), 409)
    post(rotate, dict(change, confirm=False), 409)
    if role == 'worker':
        # Break only the ownership evidence; sshd still accepts this public key.
        compose(host, 'ln', path, path + '.extra')
        try:
            assert post(rotate, change, 409)['error'] == 'rotation_inspect'
            assert post('/' + result['id'] + '/revoke', dict(action='check'), 409)['error'] == 'revoke_rotation'
            pending = post(rotate, dict(action='check'), 200)
            assert pending_keys() == 1
            assert pending['previous'] == state['previous'] and pending['phase'] == 'staging'
            assert pending['next'].startswith('SHA256:') and pending['next'] != state['previous']
            post(rotate, change, 409)
            change['next'] = pending['next']
        finally:
            compose(host, 'unlink', path + '.extra')
        # OpenSSH also checks authorized_keys2. The retirement receipt must
        # remain pending while the old credential is still accepted there.
        compose(host, 'test', '!', '-e', path + '2')
        compose(host, 'cp', '-p', path, path + '2')
        try:
            assert post(rotate, change, 409)['error'] == 'rotation_inspect'
            assert post(rotate, dict(action='check'), 200) == dict(pending, phase='retiring')
            assert pending_keys() == 1 and keys.splitlines()[-1] not in compose(host, 'cat', path)
        finally:
            compose(host, 'unlink', path + '2')
    rotated = post(rotate, change, 200)
    assert pending_keys() == 0
    assert rotated['phase'] == 'completed' and rotated['previous'] == state['previous'] != rotated['next']
    assert change['next'] in (None, rotated['next'])
    post(rotate, change, 409)
    assert post(rotate, dict(action='check'), 200) == dict(previous=rotated['next'], next=None, phase='ready')
    current = compose(host, 'cat', path)
    assert current.startswith(before) and current.count(' jewel-') == 1 and keys.splitlines()[-1] not in current
    print(role, 'SSH rotation: new login, old key refused, bootstrap preserved and replay denied OK', file=sys.stderr)
    node = '/home/jewel/.jewel/bin/jewel-node'
    install = '/' + result['id'] + '/install-node'
    post(install, dict(confirm=True), 403, os.environ['JEWEL_API_TOKEN'])
    post(install, dict(confirm=False), 400)
    compose(host, 'test', '!', '-e', node)
    request = Request(base + '/api/v1/servers' + install, b'{"confirm":true,"arch":"aarch64"}',
                      {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + token})
    try:
        with urlopen(request, timeout=10):
            raise AssertionError('Client-selected architecture should be rejected')
    except HTTPError as exc:
        assert exc.code == 422
        exc.close()
    compose(host, 'test', '!', '-e', node)
    missing = post('/' + result['id'] + '/probe', {}, 502)
    assert missing['code'] == 'node_not_installed' and missing['status'] == 'pending'
    assert missing['error'] == 'remote node exited with status 127'
    assert post('/' + result['id'] + '/node-update', dict(action='check'), 409)['error'] == 'node_not_installed'
    # The disposable workers have one network and no other active clients.
    # Verify actual wire bytes, including the capability probe, rather than
    # inferring compression from the preferred algorithm list.
    def received():
        return int(compose(host, 'cat', '/sys/class/net/eth0/statistics/rx_bytes'))

    if role == 'worker':
        interrupt_upload(compose, post, host, install, dict(confirm=True))
        compose(host, 'sh', '-ec', '''
            cd /home/jewel/.jewel/bin
            test ! -e jewel-node && test ! -L jewel-node || exit 1
            test "$(stat -c '%U:%a:%h:%s' .jewel-upload-v1)" = jewel:600:2:262161
            test .jewel-upload-v1 -ef .jewel-node.stage-v1/candidate
        ''')
    before_upload = received() if role != 'deploy' else None
    if role == 'worker':
        # Pause after one confirmed block, past the handshake deadline. The
        # other blocks queued by the controller must not count as received.
        wrapper = '/usr/local/bin/head'
        compose(host, 'sh', '-ec', 'set -C; cat > "$1"; chmod 755 "$1"', 'sh', wrapper,
                data='#!/bin/sh\nif [ "$1" = -c ] && [ "$(stat -c %s .jewel-upload-v1)" = 262144 ]; then\n'
                     '    touch "$HOME/.stalled"; sleep 17\nfi\nexec /usr/bin/head "$@"\n')
        try:
            probe = post(install, dict(confirm=True), 200, receipt=True)
            compose(host, 'test', '-e', '/home/jewel/.stalled')
            compose(host, 'sh', '-ec', '''
                cd /home/jewel/.jewel/bin
                test ! -e .jewel-node.stage-v1 && test ! -L .jewel-node.stage-v1 || exit 1
                test ! -e .jewel-upload-v1 && test ! -L .jewel-upload-v1
            ''')
            print('SSH node upload survived a 17s reader stall OK', file=sys.stderr)
        finally:
            compose(host, 'unlink', wrapper)
    else:
        probe = post(install, dict(confirm=True), 200)
    if before_upload is not None:
        wire = received() - before_upload
        size = int(compose(host, 'stat', '-c', '%s', node))
        assert (0 < wire < size if role == 'worker' else wire >= size), (role, wire, size)
        print(role, 'SSH installation: received', wire, 'bytes for', size, 'byte node', file=sys.stderr)
    assert probe['server']['status'] == 'ready' and probe['node']['version'] and probe['node']['git']
    if role == 'worker':
        print(NODE_CREATE_OK, file=sys.stderr)
    info = probe['node']
    assert info['os'] == 'linux' and info['arch'] == compose(host, 'uname', '-m').strip()
    assert info['agent_runtime'] is True
    assert info['workspace_gc'] == 1
    assert info['workspace_budget'] == 1
    assert info['job_artifacts'] == 1
    assert info['artifact_recovery'] == 1
    assert info['archive_retention'] == 1
    assert info['artifact_quota']['limit_bytes'] == 8 << 30
    assert info['artifact_quota']['used_bytes'] == 0
    assert info['image_retention'] == 1
    assert info['docker_df'] == 1
    assert info['cache_probe'] == 1
    if role != 'deploy':
        assert not info['docker'] and 'build_cache' not in info
    assert info['port_audit'] == info['proxy_verify'] == info['manual_fence'] == 1
    if role == 'deploy':
        assert 'workspace_cleanup' not in info
    else:
        report = info['workspace_cleanup']
        assert report['removed'] == report['errors'] == 0 and isinstance(report['pressure'], bool)
    if role != 'deploy':
        if info.get('job_sandbox') != 1 and os.environ.get('GITHUB_ACTIONS') == 'true':
            # Report only fixed capability bits, never the RPC payload or SSH arguments.
            print('::error file=scripts/test-enroll.py::Offline sandbox probe failed; '
                  f'bubblewrap={info.get("bubblewrap") is True}, user_namespace={info.get("user_namespace") is True}',
                  file=sys.stderr)
        assert info['job_sandbox'] == 1, 'worker failed the offline sandbox probe'
        assert info['job_deadline'] == 1, 'worker cannot enforce job deadlines'
        assert info['job_env_pipe'] == 1, 'worker cannot deliver the job environment privately'
        assert info['agent_sandbox'] == 1, 'worker failed the isolated runtime and gateway probe'
    compose(host, 'python3', '-I', '-c', 'import importlib.util; assert importlib.util.find_spec("jewel_agent") is None')
    assert info['parallelism'] >= 1 and info['memory_total_bytes'] > 0 and info['disk_available_bytes'] > 0
    assert info['disk_total_bytes'] >= info['disk_available_bytes']
    assert all(isinstance(info[k], bool) for k in ('user_namespace', 'systemd_user', 'bubblewrap'))
    assert probe['server']['probed_at'] and probe['server']['last_probe'] == dict(node=info, link=probe['link'])
    with urlopen(Request(base + '/api/v1/bootstrap', headers={'Authorization': 'Bearer ' + token}), timeout=5) as r:
        row = next(row for row in json.load(r)['servers'] if row['id'] == result['id'])
        assert row == probe['server']
    assert compose(host, 'stat', '-c', '%a %U', node).strip() == '700 jewel'
    expected = compose('jewel', 'sha256sum', '/usr/local/bin/jewel-node').split()[0]
    inode = compose(host, 'stat', '-c', '%i', node)
    assert post(install, dict(confirm=True), 409, receipt=role == 'worker')['error'] == 'node_already_exists'
    assert compose(host, 'stat', '-c', '%i', node) == inode
    assert compose(host, 'sha256sum', node).split()[0] == expected
    update = '/' + result['id'] + '/node-update'
    post(update, dict(action='check'), 403, os.environ['JEWEL_API_TOKEN'])
    current = post(update, dict(action='check'), 200)
    assert current == dict(arch=info['arch'], installed_sha256=expected, bundled_sha256=expected)
    apply = dict(action='apply', confirm=True, installed_sha256=expected, bundled_sha256=expected)
    post(update, apply, 409)
    assert compose(host, 'stat', '-c', '%i', node) == inode
    # Give the disposable node a distinct digest without changing its ELF program.
    simulate_old_node(compose, host, node, expected)
    replaced = compose(host, 'stat', '-c', '%i', node)
    assert replaced != inode
    inode = replaced
    previous = compose(host, 'sha256sum', node).split()[0]
    assert post(update, dict(action='check'), 200) == dict(current, installed_sha256=previous)
    post(update, apply, 409)
    apply['installed_sha256'] = previous
    post(update, dict(apply, confirm=False), 400)
    post(update, dict(apply, bundled_sha256='0' * 64), 409)
    backup = node + '.backup-' + previous
    if role == 'deploy':
        # Hold the digest read on the disposable host until the requesting
        # session is logged out. The original admin session remains valid.
        login_request = Request(base + '/api/v1/auth/login', sys.stdin.readline().strip().encode(),
                                {'Content-Type': 'application/json'})
        with urlopen(login_request, timeout=12) as response:
            second = json.load(response)['token']
        assert second != token
        wrapper = '/usr/local/bin/sha256sum'
        compose(host, 'sh', '-ec', 'set -C; cat > "$1"; chmod 755 "$1"', 'sh', wrapper, data='''#!/bin/sh
set -eu
if [ "$1" = jewel-node ]; then
    touch "$HOME/.digest-started"
    timeout 10 sh -c 'until [ -e "$HOME/.digest-release" ]; do sleep .05; done'
fi
exec /usr/bin/sha256sum "$@"
''')
        url = urlsplit(base)
        client = (HTTPSConnection if url.scheme == 'https' else HTTPConnection)(url.netloc, timeout=20)
        try:
            headers = {'Authorization': 'Bearer ' + second, 'Content-Type': 'application/json',
                       'X-Jewel-Node-Receipt': '1'}
            client.request('POST', url.path + '/api/v1/servers' + update, json.dumps(apply), headers)
            compose(host, 'timeout', '10', 'sh', '-ec', 'until test -e /home/jewel/.digest-started; do sleep .05; done')
            with urlopen(Request(base + '/api/v1/auth/logout', b'', headers), timeout=5) as response:
                assert response.status == 204
            compose(host, 'touch', '/home/jewel/.digest-release')
            with client.getresponse() as response:
                assert response.status == 403 and 'error' in json.load(response)
            assert compose(host, 'stat', '-c', '%i', node) == inode
            assert compose(host, 'sha256sum', node).split()[0] == previous
            compose(host, 'test', '!', '-e', backup)
            print('SSH node update: logout during digest check blocked upload before admission OK', file=sys.stderr)
        finally:
            client.close()
            compose(host, 'rm', '-f', wrapper, '/home/jewel/.digest-started', '/home/jewel/.digest-release')
    compose(host, 'ln', '-s', node, backup)
    assert post(update, apply, 409)['error'] == 'node_update_changed'
    compose(host, 'unlink', backup)
    assert compose(host, 'stat', '-c', '%i', node) == inode
    if role == 'worker':
        probe = resume_update(compose, post, host, update, apply, current, size, inode, backup)
    else:
        probe = post(update, apply, 200)
    assert probe['server']['status'] == 'ready' and probe['node']['agent_runtime'] is True
    assert 'worker_checks' not in probe['node']
    assert compose(host, 'stat', '-c', '%a %U', node).strip() == '700 jewel'
    assert compose(host, 'stat', '-c', '%i', node) != inode
    assert compose(host, 'stat', '-c', '%i', backup) == inode
    assert compose(host, 'sha256sum', backup).split()[0] == previous
    assert compose(host, 'sha256sum', node).split()[0] == expected
    if role == 'worker':
        print(NODE_RESUME_OK, file=sys.stderr)
    post(update, apply, 409)
    assert post(update, dict(action='check'), 200) == current
    compose(host, 'unlink', backup)
    print(role, 'node update: digest checks, backup conflict, atomic replacement and replay refusal OK', file=sys.stderr)
    rollout = dict(apply, action='rollout', arch=current['arch'], name=name, host_key_fingerprint=fingerprint)
    post(update, rollout, 403, os.environ['JEWEL_API_TOKEN'])
    if role == 'worker':
        simulate_old_node(compose, host, node, expected)
        assert compose(host, 'sha256sum', node).split()[0] == previous
        post(update, dict(rollout, confirm=False), 400)
        for stale in (dict(name=name + '-other'), dict(host_key_fingerprint='SHA256:mismatch')):
            assert post(update, dict(rollout, **stale), 409)['error'] == 'node_rollout_unavailable'
        wrong_arch = 'aarch64' if rollout['arch'] == 'x86_64' else 'x86_64'
        for stale in (dict(arch=wrong_arch), dict(bundled_sha256='0' * 64), dict(installed_sha256=expected)):
            assert post(update, dict(rollout, **stale), 409)['error'] == 'node_update_changed'
        assert compose(host, 'sha256sum', node).split()[0] == previous
        probe = post(update, rollout, 200, receipt=True)
        assert probe['server']['id'] == result['id'] and probe['server']['status'] == 'ready'
        assert probe['server']['host_key_fingerprint'] == fingerprint and probe['node']['arch'] == current['arch']
        assert post(update, dict(action='check'), 200) == current
        assert post(update, rollout, 409)['error'] == 'node_update_changed'
        assert compose(host, 'sha256sum', backup).split()[0] == previous
        compose(host, 'unlink', backup)
        print('Rolling SSH update: identity, architecture, digests, streamed receipt and fresh probe OK', file=sys.stderr)
    if role == 'deploy':
        assert post(update, rollout, 409)['error'] == 'node_rollout_unavailable'
        # Use the real SSH probe before any deployment or transfer is active.
        server = '/' + result['id']

        def quota_check(full):
            report = post(server + '/probe', {}, 200)['node']['artifact_quota']
            assert report == dict(limit_bytes=1 << 20 if full else 8 << 30, used_bytes=1 << 20 if full else 0)
            headers = {'Authorization': 'Bearer ' + token}
            for path in ('/servers' + server + '/probe-history', '/notifications?limit=50'):
                with urlopen(Request(base + '/api/v1' + path, headers=headers), timeout=10) as response:
                    items = json.load(response)['items']
                if path.endswith('probe-history'):
                    assert items[0]['artifact_quota'] == report
                else:
                    alerts = [i['state'] for i in items if i['resource'] == result['id'] and i['state'].startswith('artifact_')]
                    assert alerts == (['artifact_full'] if full else [])
            with urlopen(base + '/metrics', timeout=10) as response:
                values = dict(s.split() for s in response.read().decode().splitlines() if not s.startswith('#'))
            for level in ('full', 'low'):
                assert int(values['jewel_servers_artifact_quota_' + level]) == int(full)

        root = '/home/jewel/.jewel/'
        compose(host, 'python3', '-I', '-c', '''
from pathlib import Path
root = Path('/home/jewel/.jewel')
(root / 'artifacts').mkdir(exist_ok=True)
with (root / 'artifacts/quota-test').open('xb') as f: f.truncate(1 << 20)
with (root / 'artifact-quota-mib').open('x') as f: f.write('1')
''', user='jewel')
        try:
            quota_check(True)
        finally:
            compose(host, 'unlink', root + 'artifact-quota-mib')
            compose(host, 'unlink', root + 'artifacts/quota-test')
        quota_check(False)
        print('Artifact quota: SSH, history, alerts, metrics and recovery OK', file=sys.stderr)
    if role == 'worker':
        # Keep a real node.info response but stall the next RPC past its cap.
        # The controller must record the failed cleanup and discard the channel.
        probe_path = '/' + result['id'] + '/probe'
        original = node + '.probe-original'
        compose(host, 'mv', node, original)
        try:
            compose(host, 'sh', '-ec', 'set -C; cat > "$1"; chmod 700 "$1"', 'sh', node,
                    user='jewel', data='''#!/usr/bin/python3 -I
import json, subprocess, sys, time
with subprocess.Popen([__file__ + '.probe-original'], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
    request = sys.stdin.buffer.readline()
    assert json.loads(request)['method'] == 'node.info'
    child.stdin.write(request)
    child.stdin.flush()
    sys.stdout.buffer.write(child.stdout.readline())
    sys.stdout.buffer.flush()
    assert json.loads(sys.stdin.buffer.readline())['method'] == 'workspace.gc'
    time.sleep(10)
''')
            stalled = post(probe_path, {}, 200)
            assert stalled['server']['status'] == 'ready' and stalled['link'] is None
            assert stalled['node']['job_sandbox'] == 1
            assert stalled['node']['workspace_cleanup'] == {'failed': True}
            assert stalled['server']['last_probe'] == dict(node=stalled['node'], link=None)
        finally:
            compose(host, 'mv', '-f', original, node)
        recovered = post(probe_path, {}, 200)
        assert recovered['link']['bytes_per_second'] > 0 and recovered['node']['workspace_cleanup']['errors'] == 0
        print('SSH probe: stalled cleanup, retained readiness and fresh channel recovery OK', file=sys.stderr)
        # Only in this disposable worker, make the real sandbox unavailable.
        # Reuse the pinned SSH transport to distinguish a missing executable
        # from a host policy failure, then verify that the next probe clears it.
        program = '/usr/bin/bwrap'
        mode = compose(host, 'stat', '-c', '%a', program).strip()
        compose(host, 'chmod', '600', program)
        try:
            restricted = post('/' + result['id'] + '/probe', {}, 200)
            assert restricted['server']['status'] == 'ready'
            assert restricted['node']['agent_sandbox'] == restricted['node']['job_sandbox'] == 0
            assert restricted['node']['worker_checks'] == dict(root=False, bwrap=False, prlimit=True,
                                                               git=True, python='ready', release='debian_12')
            assert restricted['server']['last_probe']['node'] == restricted['node']
            offline_update(compose, post, received, host, node, update, current, size)
        finally:
            compose(host, 'chmod', mode, program)
        probe = post('/' + result['id'] + '/probe', {}, 200)
        assert 'worker_checks' not in probe['node']
        assert probe['node']['agent_sandbox'] == probe['node']['job_sandbox'] == 1
        assert post(update, dict(apply, action='offline'), 409)['error'] == 'node_offline_unavailable'
        print(NODE_OFFLINE_OK, file=sys.stderr)
        print('SSH worker diagnostics: restricted Bubblewrap, system paths and recovery OK', file=sys.stderr)
        # Interrupt the node only in the disposable container; retain the
        # successful snapshot until the manual check in e2e-demo recovers it.
        compose(host, 'chmod', '600', node)
        try:
            failed = post('/' + result['id'] + '/probe', {}, 502)
            assert failed['status'] == 'degraded'
            with urlopen(Request(base + '/api/v1/bootstrap', headers={'Authorization': 'Bearer ' + token}), timeout=5) as r:
                row = next(row for row in json.load(r)['servers'] if row['id'] == result['id'])
                assert row['status'] == 'degraded' and row['last_probe'] == probe['server']['last_probe']
        finally:
            compose(host, 'chmod', '700', node)
    if role in ('worker', 'deploy'):
        contract.require(SSH, streamed=role == 'worker')
    print(role, 'SSH login, dedicated key, non-root node installation, digest and overwrite refusal OK', file=sys.stderr)
    print(json.dumps(result))


if __name__ == '__main__':
    try:
        main(*sys.argv[1:])
    except Exception as error:
        if os.environ.get('GITHUB_ACTIONS') == 'true':
            line = next(f.lineno for f in reversed(traceback.extract_tb(error.__traceback__)) if f.filename == __file__)
            print(f'::error file=scripts/test-enroll.py,line={line}::Node enrollment failed ({type(error).__name__})',
                  file=sys.stderr)
        raise
