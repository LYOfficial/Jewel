# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the real controller and SSH transport. Never run a received command."""
import argparse
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from hashlib import sha256
import json
import logging
from pathlib import Path
import runpy
import secrets
import shutil
import socket
import sqlite3
import sys
from tempfile import TemporaryDirectory
import time
from urllib.request import ProxyHandler, Request, build_opener, install_opener, urlopen

import paramiko

from registry_fixture import keypair


ROOT = Path(__file__).resolve().parents[1]
peer = runpy.run_path(str(ROOT / 'scripts/test-server-disable.py'))
Connection = peer['Connection']
Connection.check_auth_publickey.__globals__['USER'] = 'root'
api, fixture = peer['api'], peer['fixture']
COMMAND = (ROOT / 'crates/jewel-ssh/src/prepare-worker.sh').read_bytes()
CHECKS = (ROOT / 'crates/jewel-ssh/src/worker-checks.sh').read_bytes()
# An inert architecture header in a private directory next to a controller copy.
ELF = b'\x7fELF\x02\x01\x01' + bytes(11) + b'\x3e\x00' + bytes(44)
BLOCK = 256 * 1024
INSTALL = (ROOT / 'crates/jewel-ssh/src/install-node.sh').read_bytes()
PREFIX = (ROOT / 'crates/jewel-ssh/src/check-node-prefix.sh').read_bytes()


def inspect(stack, conn, command, output, status=0):
    channel, stream = conn.channel(stack)
    assert not stream.read(1) and conn.commands[-1].endswith(command)
    if command == COMMAND:
        assert conn.commands[-1] == COMMAND
    if output:
        channel.sendall(output)
    channel.send_exit_status(status)
    channel.shutdown_write()


def probe(stack, conn, mode, arch='x86_64'):
    channel, stream = conn.channel(stack)
    assert json.loads(stream.readline(4096)) == dict(id=0, method='worker.identity', params={})
    assert conn.commands == [b'~/.jewel/bin/jewel-node worker']
    if mode == 'missing':
        channel.shutdown_write()
        channel.send_exit_status(127)
        return
    if mode == 'duplicate':
        channel.sendall(b'{"id":0,"result":{"unprivileged":false,"unprivileged":true}}\n')
        assert not stream.readline(4096)
        return
    reply = (dict(error=dict(code=-32601, message='unsupported')) if mode == 'legacy' else
             dict(result=dict(unprivileged=mode == 'ready')))
    channel.sendall(json.dumps(dict(id=0, **reply)).encode() + b'\n')
    # A legacy node's optimistic capability claim must never qualify the host.
    info = dict(os='linux', arch=arch, hostname='fixture', git=True, bubblewrap=True,
                job_deadline=1, job_env_pipe=1, agent_sandbox=1, job_sandbox=1, docker=False, podman=False)
    calls = [('node.info', info)]
    if mode == 'ready':
        calls.extend([('node.relay_probe', 0), ('node.relay_probe', 32768)])
    for method, result in calls:
        request = json.loads(stream.readline(65536))
        assert request['method'] == method
        channel.sendall(json.dumps(dict(id=request['id'], result=result)).encode() + b'\n')
    assert not stream.readline(4096)
    if mode != 'ready':
        reply = {'blocked': b'121111\n', 'apt': b'101132\n', 'legacy': b'10113\n'}
        inspect(stack, conn, CHECKS, reply[mode])
        assert len(conn.commands) == 2 and conn.commands[-1] == CHECKS


def check_prefix(admin, password, extra, listener, pool, db, host, key, path):
    data = ELF.ljust(BLOCK, b'A') + b'B' * BLOCK + b'C'
    (Path(api.__globals__['JEWEL']).parent / 'jewel-node-x86_64').write_bytes(data)
    digest = sha256(data).hexdigest()
    old = '1' * 64
    prefix = sha256(data[:BLOCK]).hexdigest()
    extra.append(prefix)
    line = f'resume {BLOCK} {prefix} {BLOCK + 17}\n'
    route = path + '/node-update'
    outcomes = []
    for case, installed, detail, status, verified in [
            ('absent', old, '', 200, None), ('tail', old, line, 200, BLOCK),
            ('aligned', old, f'resume {2*BLOCK} {sha256(data[:-1]).hexdigest()} {2*BLOCK}\n', 200, 2*BLOCK),
            ('changed', old, line.replace(prefix, '0' * 64), 200, None), ('same', digest, line, 200, None),
            ('duplicate', old, line * 2, 502, None), ('invalid', old, 'resume x\n', 502, None),
            ('logout', old, line, 403, None)]:
        with ExitStack() as stack:
            token = admin
            if case == 'logout':
                token = api('auth/login', dict(username='admin', password=password))['token']
                extra.append(token)
            future = pool.submit(api, route, dict(action='check'), token, status)
            conn = Connection(stack, listener, host, key=key)
            inspect(stack, conn, b'uname -s && uname -m', b'Linux\nx86_64\n')
            if case == 'logout':
                api('auth/logout', {}, token, 204)
            inspect(stack, conn, PREFIX, f'{installed}  jewel-node\n{detail}'.encode())
            result = future.result()
            assert conn.commands == [b'uname -s && uname -m', PREFIX]
            if status == 200:
                expected = dict(arch='x86_64', installed_sha256=installed, bundled_sha256=digest)
                if verified:
                    expected['resume'] = dict(verified_bytes=verified, total_bytes=len(data))
                    assert all(type(n) is int for n in result['resume'].values())
                assert result == expected, case
                outcomes.append('checked')
            else:
                assert 'error' in result and 'resume' not in result and digest not in json.dumps(result)
                outcomes.append('forbidden' if status == 403 else 'node_install_failed')
    peer['quiet'](listener)
    events = [json.loads(row[0]) for row in db.execute(
        "SELECT event FROM audit_log WHERE json_extract(event,'$.event')='server.check_node_update' ORDER BY id")]
    assert [e['outcome'] for e in events] == [stage for end in outcomes for stage in ('checking_platform', end)]
    for event in events:
        assert event.keys() == {'event', 'server_id', 'actor', 'outcome', 'arch', 'sha256', 'previous_sha256'}
    assert 'node_upload' not in api('servers', token=admin)['items'][0]
    print('Controller prefix check: matching blocks, omitted hints, invalid replies, logout and audit OK')


def uploads(admin, listener, pool, db, host, key, path, *, initial, rolling=False):
    # The peer never executes INSTALL. Check the exact SSH payload, progress
    # and audit independently of the Linux receiver tests.
    old = None if initial else '1' * 64
    expected = []
    last_data = None
    route = path + ('/install-node' if initial else '/node-update')
    event = 'server.rollout_node' if rolling else 'server.install_node' if initial else 'server.update_node'
    cases = [
            ('refuse', 1, 507, 'node_storage_full'), ('oversize', 1, 502, 'node_install_failed'),
            ('repeat', 1, 502, 'node_install_failed'), ('extra', 1, 502, 'node_install_failed'),
            ('cut', 2*BLOCK+1, 502, 'node_upload_incomplete'),
            ('resume_cut', 2*BLOCK+1, 502, 'node_upload_incomplete'),
            ('mismatch', 1, 200, 'updated'), ('new', BLOCK, 200, 'updated'),
            *(('resume', n, 200, 'updated') for n in (1, BLOCK, BLOCK+1, 2*BLOCK, 2*BLOCK+1))]
    if rolling:
        cases = [('new', BLOCK, 200, 'updated'), ('resume', BLOCK + 1, 200, 'updated'),
                 ('resume_cut', 2 * BLOCK + 1, 502, 'node_upload_incomplete')]
    for mode, tail, status, outcome in cases:
        data = ELF.ljust(BLOCK, b'A') + (b'B' * BLOCK + b'C' * BLOCK + b'D')[:tail]
        if data != last_data:
            (Path(api.__globals__['JEWEL']).parent / 'jewel-node-x86_64').write_bytes(data)
            last_data = data
        digest = sha256(data).hexdigest()
        request = dict(confirm=True)
        if initial:
            if status == 200:
                outcome = 'installed'
        else:
            request.update(action='apply', installed_sha256=old, bundled_sha256=digest)
        if rolling:
            row, = api('servers', token=admin)['items']
            assert row['status'] == 'ready'
            request.update(action='rollout', arch='x86_64', name=row['name'], host_key_fingerprint=host.fingerprint)
        with ExitStack() as stack:
            future = pool.submit(api, route, request, admin, status)
            conn = Connection(stack, listener, host, key=key)
            inspect(stack, conn, b'uname -s && uname -m', b'Linux\nx86_64\n')
            if not initial:
                inspect(stack, conn, b'sha256sum jewel-node', old.encode() + b'  jewel-node\n')
            channel, stream = conn.channel(stack)
            policy = 'create-v1' if initial else f'resume-v1:{old}'
            header = f'{digest}\n{policy}\n{len(data)}\n'.encode()
            assert stream.read(len(header)) == header and conn.commands[-1] == INSTALL
            prefix = '0' * 64 if mode == 'mismatch' else sha256(data[:BLOCK]).hexdigest()
            offer = f'resume {BLOCK} {prefix}\n'.encode()
            offset = 0 if mode in ('mismatch', 'new') else BLOCK
            if mode == 'refuse':
                channel.shutdown_write()
                channel.send_exit_status(76)
            elif mode == 'oversize':
                channel.sendall(b'x' * 97)
            elif mode == 'extra':
                channel.sendall(b'ready\n.')
            elif mode not in ('new', 'cut'):
                channel.sendall(offer[:11])
                channel.sendall(offer[11:])
                assert stream.readline(32) == f'{offset}\n'.encode()
                if mode == 'repeat':
                    channel.sendall(offer)
            if mode in ('cut', 'resume_cut'):
                channel.sendall(b'ready\n')
                if mode == 'cut':
                    assert stream.read(BLOCK) == data[:BLOCK]
                    channel.sendall(b'.')
                # One block confirmed by ACK or reuse. Drain the two-block
                # window without another ACK; the last byte must stay unsent.
                assert stream.read(2 * BLOCK) == data[BLOCK:3 * BLOCK]
                channel.shutdown_write()
                channel.send_exit_status(80)
            if status == 200:
                channel.sendall(b'rea')
                channel.sendall(b'dy\n')
                for at in range(offset, len(data), BLOCK):
                    chunk = data[at:at+BLOCK]
                    assert stream.read(len(chunk)) == chunk
                    if at == offset:
                        row, = api('servers', token=admin)['items']
                        progress = row['node_upload']
                        if rolling:
                            assert row['status'] == 'degraded'
                        assert progress['updating'] is not initial
                        assert progress['reused'] == progress['received'] == offset and progress['total'] == len(data)
                    if at + BLOCK < len(data):
                        channel.sendall(b'.')
                assert not stream.read(1)
                channel.send_exit_status(0)
                channel.shutdown_write()
                probe(stack, Connection(stack, listener, host, key=key), 'ready')
                assert future.result()['node']['job_sandbox'] == 1
            else:
                assert future.result()['error'] == outcome
                assert not stream.read(1)
            assert len(conn.commands) == (2 if initial else 3)
            expected.append((mode, outcome, digest, len(data)))
    peer['quiet'](listener)
    rows = db.execute("SELECT event FROM audit_log WHERE json_extract(event,'$.event')=? ORDER BY id", (event,))
    events = [json.loads(event) for event, in rows]
    assert len(events) == 3 * len(expected)
    common = dict(event=event, server_id=path.split('/')[-1], actor=events[0]['actor'])
    for i, (mode, outcome, digest, total) in enumerate(expected):
        checking, started, terminal = events[3*i:3*i + 3]
        assert checking == dict(common, outcome='checking_platform', arch=None, sha256=None, previous_sha256=None), mode
        bundled = dict(common, arch='x86_64', sha256=digest, previous_sha256=old)
        assert started == dict(bundled, outcome='started'), mode
        reused = BLOCK if mode in ('resume', 'resume_cut') else 0
        confirmed = total if outcome in ('updated', 'installed') else 0
        if mode in ('cut', 'resume_cut'):
            confirmed = BLOCK
        counts = dict(reused_bytes=reused, confirmed_bytes=confirmed, total_bytes=total)
        assert terminal == dict(bundled, outcome=outcome, **counts), (mode, total)
        assert all(type(terminal[key]) is int for key in counts), (mode, total)
    row, = api('servers', token=admin)['items']
    assert 'node_upload' not in row
    if rolling:
        assert row['status'] == 'degraded'
        assert api(route, request, admin, 409)['error'] == 'node_rollout_unavailable'
        peer['quiet'](listener)
        print(event, 'drain, fresh probe, interrupted upload, no blind retries and byte audit OK')
        return
    print(event, 'interrupted window, SSH suffix, five boundaries, reset, progress, refusal, invalid replies and byte audit OK')


def offline_updates(admin, password, extra, listener, pool, db, host, key, path):
    route = path + '/node-update'
    old, digest = '1' * 64, sha256(ELF).hexdigest()
    request = dict(action='offline', confirm=True, installed_sha256=old, bundled_sha256=digest)
    assert api(route, dict(request, confirm=False), admin, 400)['error'] == 'node_install_confirmation_required'
    for field in ('file', 'url', 'command', 'resume', 'arch'):
        api(route, dict(request, **{field: 'invalid'}), admin, 422)
    peer['quiet'](listener)

    def streamed(token):
        req = Request(api.__globals__['base'] + '/api/v1/' + route, json.dumps(request).encode(),
                      {'Authorization': 'Bearer ' + token, 'X-Jewel-Node-Receipt': '1', 'Content-Type': 'application/json'})
        with urlopen(req, timeout=15) as response:
            assert response.status == 202
            return json.load(response)

    sid = path.split('/')[-1]
    common = dict(event='server.update_node_offline', server_id=sid)
    expected = []
    for mode, status, outcome in [('stale', 409, 'node_update_changed'), ('logout', 403, 'forbidden'),
                                  ('dispatch', 409, 'node_offline_unavailable'), ('source', 409, 'node_offline_source'),
                                  ('wrong', 502, 'node_install_failed'), ('extra', 502, 'node_install_failed'),
                                  ('rollback', 502, 'node_update_rolled_back'), ('late_logout', 403, 'updated'),
                                  ('success', 200, 'updated')]:
        token = admin
        if mode in ('logout', 'late_logout'):
            token = api('auth/login', dict(username='admin', password=password))['token']
            extra.append(token)
        with ExitStack() as stack:
            admitted = mode not in ('stale', 'logout', 'dispatch')
            future = pool.submit(streamed, token) if admitted else pool.submit(api, route, request, token, status)
            conn = Connection(stack, listener, host, key=key)
            inspect(stack, conn, b'uname -s && uname -m', b'Linux\nx86_64\n')
            expected.append(dict(common, outcome='checking_platform', arch=None, sha256=None, previous_sha256=None))
            if mode == 'logout':
                api('auth/logout', {}, token, 204)
            if mode == 'dispatch':
                saved, = db.execute('SELECT last_probe FROM server_probes WHERE server_id=?', (sid,)).fetchone()
                stack.callback(db.execute, 'UPDATE server_probes SET last_probe=? WHERE server_id=?', (saved, sid))
                db.execute("UPDATE server_probes SET last_probe=json_set(last_probe,'$.node.job_sandbox',1) WHERE server_id=?", (sid,))
            previous = digest if mode == 'stale' else old
            detail = dict(common, arch='x86_64', sha256=digest, previous_sha256=previous)
            inspect(stack, conn, b'sha256sum jewel-node', previous.encode() + b'  jewel-node\n')
            if admitted:
                expected.append(dict(detail, outcome='started'))
                channel, stream = conn.channel(stack)
                header = f'{digest}\noffline-v1:{old}\n{len(ELF)}\n'.encode()
                assert stream.read(len(header) + 1) == header and not stream.read(1)
                assert conn.commands[-1] == INSTALL
                assert 'node_upload' not in api('servers', token=admin)['items'][0]
                assert api(route, request, admin, 429)['error'] == 'probe_busy'
                if mode == 'late_logout':
                    api('auth/logout', {}, token, 204)
                code = {'source': 86, 'rollback': 77}.get(mode, 0)
                if not code:
                    channel.sendall(b'ready\n' if mode == 'wrong' else b'offline-updated\n' + b'x' * (mode == 'extra'))
                channel.send_exit_status(code)
                channel.shutdown_write()
                if outcome == 'updated':
                    probe(stack, Connection(stack, listener, host, key=key), 'blocked')
                result = future.result()
                assert result['status'] == status, (mode, result['status'])
                body = result['body']
            else:
                body = future.result()
            if status == 200:
                assert body['node']['worker_checks']['release'] == 'ubuntu_22_04'
                assert body['node']['job_sandbox'] == 0
            elif status == 403:
                assert 'error' in body and 'node' not in body
            else:
                assert body['error'] == outcome, mode
            assert len(conn.commands) == (3 if admitted else 2)
            expected.append(dict(detail, outcome=outcome))
    peer['quiet'](listener)
    events = [json.loads(e) for e, in db.execute(
        "SELECT event FROM audit_log WHERE json_extract(event,'$.event')='server.update_node_offline' ORDER BY id")]
    actor = events[0]['actor']
    assert actor and events == [dict(e, actor=actor) for e in expected]
    assert not db.execute("SELECT 1 FROM audit_log WHERE json_extract(event,'$.event')='server.update_node'").fetchone()
    print('Controller offline update: double admission, private header only, refusal, logout, reprobe and audit OK')


def check_release_access(admin, extra, path, checks):
    data = api('admin/members', dict(username='observer'), admin, 201)
    password = data['initial_password']
    token = api('auth/login', dict(username='observer', password=password))['token']
    replacement = secrets.token_hex(24)
    extra.extend([password, token, replacement])
    api('auth/change-password', dict(username='observer', password=replacement), token)
    grant = dict(user_id=data['user']['id'], manage=False, operate=False, can_use=False, deploy=False)
    for right in ('can_use', 'operate', 'manage', 'can_use', None):
        api(path + '/permissions', grant | ({right: True} if right else {}), admin)
        if right == 'manage':
            api(path + '/node-update', dict(action='offline', confirm=True, installed_sha256='1' * 64,
                                            bundled_sha256=sha256(ELF).hexdigest()), token, 403)
        for endpoint, field in [('bootstrap', 'servers'), ('servers', 'items')]:
            rows = api(endpoint, token=token)[field]
            if right is None:
                assert rows == []
                continue
            row, = rows
            assert 'servers/' + row['id'] == path
            node = row['last_probe']['node']
            if right == 'can_use':
                assert 'worker_checks' not in node and 'ubuntu_22_04' not in json.dumps(row)
            else:
                assert node['worker_checks'] == checks
    api('auth/logout', {}, token, 204)


def enroll(admin, extra, listener, pool, name):
    host = keypair()[1]
    bootstrap = secrets.token_hex(24)
    extra.append(bootstrap)
    target = dict(host='127.0.0.1', port=listener.getsockname()[1], name=name, user='root', role='worker',
                  region='west', host_key_confirmed=True, host_key_fingerprint=host.fingerprint,
                  login=dict(method='password', password=bootstrap))
    with ExitStack() as stack:
        future = pool.submit(api, 'servers', target, admin, 201)
        first = Connection(stack, listener, host, password=bootstrap)
        line = first.edit(stack, b'install')
        key = paramiko.Ed25519Key(data=base64.b64decode(line.split()[2], validate=True))
        Connection(stack, listener, host, key=key)
        sid = future.result()['id']
    return host, key, 'servers/' + sid


def mixed_nodes(admin, extra, pool, db, nodes):
    # Two synthetic peers, two different host keys and real packaged bytes.
    # Linux package jobs execute the native nodes separately on each CPU.
    with ExitStack() as listeners:
        workers = []
        for arch in ('x86_64', 'aarch64'):
            listener = listeners.enter_context(socket.socket())
            listener.bind(('127.0.0.1', 0))
            listener.listen(8)
            listener.settimeout(8)
            host, key, path = enroll(admin, extra, listener, pool, arch)
            with ExitStack() as stack:
                future = pool.submit(api, path + '/probe', {}, admin)
                probe(stack, Connection(stack, listener, host, key=key), 'ready', arch)
                assert future.result()['node']['arch'] == arch
            workers.append((arch, listener, host, key, path))
        installed = '1' * 64
        for arch, listener, host, key, path in workers:
            data = (nodes / f'jewel-node-{arch}').read_bytes()
            digest = sha256(data).hexdigest()
            route = path + '/node-update'
            for action in ['check', 'rollout', 'verify']:
                with ExitStack() as stack:
                    body = (dict(action='rollout', name=arch, arch=arch, confirm=True, installed_sha256=installed,
                                 bundled_sha256=digest, host_key_fingerprint=host.fingerprint)
                            if action == 'rollout' else dict(action='check'))
                    future = pool.submit(api, route, body, admin)
                    conn = Connection(stack, listener, host, key=key)
                    inspect(stack, conn, b'uname -s && uname -m', f'Linux\n{arch}\n'.encode())
                    before = digest if action == 'verify' else installed
                    command = b'sha256sum jewel-node' if action == 'rollout' else PREFIX
                    inspect(stack, conn, command, f'{before}  jewel-node\n'.encode())
                    if action != 'rollout':
                        assert future.result() == dict(arch=arch, installed_sha256=before, bundled_sha256=digest)
                        continue
                    channel, stream = conn.channel(stack)
                    header = f'{digest}\nresume-v1:{installed}\n{len(data)}\n'.encode()
                    assert stream.read(len(header)) == header and conn.commands[-1] == INSTALL
                    states = dict(db.execute('SELECT name,status FROM servers'))
                    assert states.pop(arch) == 'degraded' and list(states.values()) == ['ready']
                    channel.sendall(b'ready\n')
                    for at in range(0, len(data), BLOCK):
                        chunk = data[at:at+BLOCK]
                        assert stream.read(len(chunk)) == chunk
                        if at + BLOCK < len(data):
                            channel.sendall(b'.')
                    assert not stream.read(1)
                    channel.send_exit_status(0)
                    channel.shutdown_write()
                    probe(stack, Connection(stack, listener, host, key=key), 'ready', arch)
                    receipt = future.result()
                    assert receipt['server']['status'] == 'ready' and receipt['node']['arch'] == arch
            print(f'{arch}: confirmed {len(data)} packaged bytes over loopback SSH, reprobed and rechecked {digest}')


def exercise(admin, password, extra, listener, pool, db):
    host, key, path = enroll(admin, extra, listener, pool, 'prepare')
    for mode in ('missing', 'duplicate', 'legacy'):
        with ExitStack() as stack:
            future = pool.submit(api, path + '/probe', {}, admin, 200 if mode == 'legacy' else 502)
            probe(stack, Connection(stack, listener, host, key=key), mode)
            result = future.result()
            if mode == 'missing':
                assert result['status'] == 'pending'
    node = result['node']
    assert node['job_sandbox'] == node['job_env_pipe'] == node['agent_sandbox'] == 0
    assert node['worker_checks']['root'] is True and node['worker_checks']['bwrap'] is False
    assert 'bwrap_size' not in node['worker_checks'] and 'release' not in node['worker_checks']
    route = path + '/prepare-worker'

    def prepare(token):
        req = Request(api.__globals__['base'] + '/api/v1/' + route, b'{"confirm":true}',
                      {'Authorization': 'Bearer ' + token, 'X-Jewel-Node-Receipt': '1', 'Content-Type': 'application/json'})
        with urlopen(req, timeout=15) as response:
            assert response.status == 202
            return json.load(response)

    for mode, status, error in [('old', 409, 'worker_prepare_update'), ('logout', 403, None),
                                ('apt', 502, 'worker_prepare_packages'), ('blocked', 200, None), ('ready', 200, None)]:
        with ExitStack() as stack:
            token = admin if mode != 'logout' else api('auth/login', dict(username='admin', password=password))['token']
            future = pool.submit(prepare, token)
            installer = Connection(stack, listener, host, key=key)
            inspect(stack, installer, b'uname -s && uname -m', b'Linux\nx86_64\n')
            assert api(route, dict(confirm=True), admin, 429)['error'] == 'worker_prepare_busy'
            if mode == 'logout':
                api('auth/logout', {}, token, 204)
            digest = '0' * 64 if mode == 'old' else sha256(ELF).hexdigest()
            inspect(stack, installer, b'sha256sum jewel-node', digest.encode() + b'  jewel-node\n')
            if mode not in ('old', 'logout'):
                inspect(stack, installer, COMMAND, b'' if mode == 'apt' else b'ready\n', 83 if mode == 'apt' else 0)
                probe(stack, Connection(stack, listener, host, key=key), mode)
            result = future.result()
            assert len(installer.commands) == (2 if mode in ('old', 'logout') else 3)
            assert result['status'] == status, mode
            if error:
                assert result['body']['error'] == error
            if status == 200:
                assert result['body']['node']['job_sandbox'] == int(mode == 'ready')
            if mode in ('apt', 'blocked', 'ready'):
                saved, = api('servers', token=admin)['items']
                assert 'servers/' + saved['id'] == path
                last = saved['last_probe']['node']
                if mode == 'ready':
                    assert 'worker_checks' not in last
                else:
                    expected = 'ubuntu_24_04' if mode == 'apt' else 'ubuntu_22_04'
                    assert last['worker_checks']['release'] == expected and last['job_sandbox'] == 0
            if mode == 'blocked':
                node = result['body']['node']
                assert node == last
                assert node['worker_checks']['bwrap'] is True and node['worker_checks']['bwrap_size'] is False
                assert node['job_env_pipe'] == node['agent_sandbox'] == 0
                assert result['body']['server']['last_probe']['node'] == node
                check_release_access(admin, extra, path, node['worker_checks'])
                print('Worker SSH: installed Bubblewrap without --size, blocked receipt and stored probe OK')
                offline_updates(admin, password, extra, listener, pool, db, host, key, path)
    assert api(route, dict(confirm=True), admin, 409)['error'] == 'worker_prepare_unavailable'
    offline = dict(action='offline', confirm=True, installed_sha256='1' * 64, bundled_sha256=sha256(ELF).hexdigest())
    assert api(path + '/node-update', offline, admin, 409)['error'] == 'node_offline_unavailable'
    print('Worker release: legacy omitted, Noble and Jammy persisted, permission changes and ready cleared OK')
    peer['quiet'](listener)
    rows = db.execute("SELECT event FROM audit_log WHERE json_extract(event,'$.event')='server.prepare_worker' ORDER BY id")
    assert [json.loads(event)['outcome'] for event, in rows] == ['checking_platform', 'check_failed'] * 2 + [
        item for outcome in ('worker_prepare_packages', 'sandbox_unavailable', 'prepared')
        for item in ('checking_platform', 'started', outcome)]
    print('Worker SSH: root, strict identity, legacy, digest, concurrent denial, logout, failure reprobe and audit OK')
    check_prefix(admin, password, extra, listener, pool, db, host, key, path)
    for initial in (True, False):
        uploads(admin, listener, pool, db, host, key, path, initial=initial)
    uploads(admin, listener, pool, db, host, key, path, initial=False, rolling=True)


def remove_binary(path):
    # Windows can keep a just-terminated executable mapped briefly after wait().
    deadline = time.monotonic() + 3
    while True:
        try:
            path.unlink()
            return
        except PermissionError:
            if sys.platform != 'win32' or time.monotonic() >= deadline:
                raise
            time.sleep(.05)


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable assertions')
    parser = argparse.ArgumentParser()
    parser.add_argument('--nodes', type=Path, help='exercise the mixed Linux package bundle only')
    args = parser.parse_args()
    install_opener(build_opener(ProxyHandler({})))
    logging.getLogger('paramiko').addHandler(logging.NullHandler())
    extra = ['-----BEGIN OPENSSH PRIVATE KEY-----']
    with TemporaryDirectory() as temp, ExitStack() as cleanup:
        binary = Path(fixture['JEWEL'])
        api.__globals__['JEWEL'] = shutil.copy(binary, temp)
        cleanup.callback(remove_binary, Path(api.__globals__['JEWEL']))
        if args.nodes:
            for cpu in ['x86_64', 'aarch64']:
                shutil.copyfile(args.nodes / f'jewel-node-{cpu}', Path(temp) / f'jewel-node-{cpu}')
        else:
            (Path(temp) / 'jewel-node-x86_64').write_bytes(ELF)
        with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=extra) as (directory, admin, password),
              closing(sqlite3.connect(directory / 'jewel.db', isolation_level=None)) as db,
              socket.socket() as listener, ThreadPoolExecutor(1) as pool):
            if args.nodes:
                mixed_nodes(admin, extra, pool, db, args.nodes)
            else:
                listener.bind(('127.0.0.1', 0))
                listener.listen(8)
                listener.settimeout(8)
                exercise(admin, password, extra, listener, pool, db)
