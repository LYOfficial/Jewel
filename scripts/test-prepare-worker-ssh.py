# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the real controller and SSH transport. Never run a received command."""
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


def inspect(stack, conn, command, output, status=0):
    channel, stream = conn.channel(stack)
    assert not stream.read(1) and conn.commands[-1].endswith(command)
    if command == COMMAND:
        assert conn.commands[-1] == COMMAND
    if output:
        channel.sendall(output)
    channel.send_exit_status(status)
    channel.shutdown_write()


def probe(stack, conn, mode):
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
    info = dict(os='linux', arch='x86_64', hostname='fixture', git=True, bubblewrap=True,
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
        inspect(stack, conn, CHECKS, b'12113\n' if mode == 'blocked' else b'10113\n')
        assert len(conn.commands) == 2 and conn.commands[-1] == CHECKS


def exercise(admin, password, extra, listener, pool, db):
    host = keypair()[1]
    bootstrap = secrets.token_hex(24)
    extra.append(bootstrap)
    target = dict(host='127.0.0.1', port=listener.getsockname()[1], name='prepare', user='root', role='worker',
                  region='west', host_key_confirmed=True, host_key_fingerprint=host.fingerprint,
                  login=dict(method='password', password=bootstrap))
    with ExitStack() as stack:
        future = pool.submit(api, 'servers', target, admin, 201)
        first = Connection(stack, listener, host, password=bootstrap)
        line = first.edit(stack, b'install')
        key = paramiko.Ed25519Key(data=base64.b64decode(line.split()[2], validate=True))
        Connection(stack, listener, host, key=key)
        sid = future.result()['id']
    path = 'servers/' + sid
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
    assert 'bwrap_size' not in node['worker_checks']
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
            if mode == 'blocked':
                node = result['body']['node']
                assert node['worker_checks']['bwrap'] is True and node['worker_checks']['bwrap_size'] is False
                assert node['job_env_pipe'] == node['agent_sandbox'] == 0
                assert result['body']['server']['last_probe']['node'] == node
                print('Worker SSH: installed Bubblewrap without --size, blocked receipt and stored probe OK')
    assert api(route, dict(confirm=True), admin, 409)['error'] == 'worker_prepare_unavailable'
    peer['quiet'](listener)
    rows = db.execute("SELECT event FROM audit_log WHERE json_extract(event,'$.event')='server.prepare_worker' ORDER BY id")
    assert [json.loads(event)['outcome'] for event, in rows] == ['checking_platform', 'check_failed'] * 2 + [
        item for outcome in ('worker_prepare_packages', 'sandbox_unavailable', 'prepared')
        for item in ('checking_platform', 'started', outcome)]
    print('Worker SSH: root, strict identity, legacy, digest, concurrent denial, logout, failure reprobe and audit OK')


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
    install_opener(build_opener(ProxyHandler({})))
    logging.getLogger('paramiko').addHandler(logging.NullHandler())
    extra = ['-----BEGIN OPENSSH PRIVATE KEY-----']
    with TemporaryDirectory() as temp, ExitStack() as cleanup:
        binary = Path(fixture['JEWEL'])
        api.__globals__['JEWEL'] = shutil.copy(binary, temp)
        cleanup.callback(remove_binary, Path(api.__globals__['JEWEL']))
        (Path(temp) / 'jewel-node-x86_64').write_bytes(ELF)
        with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=extra) as (directory, admin, password),
              closing(sqlite3.connect(directory / 'jewel.db', isolation_level=None)) as db,
              socket.socket() as listener, ThreadPoolExecutor(1) as pool):
            listener.bind(('127.0.0.1', 0))
            listener.listen(8)
            listener.settimeout(8)
            exercise(admin, password, extra, listener, pool, db)
