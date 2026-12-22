# SPDX-License-Identifier: GPL-3.0-or-later
"""Container stats via a disposable Rust controller and two pinned loopback SSH peers."""
from contextlib import closing, contextmanager, redirect_stdout
from datetime import UTC, datetime
from http.client import HTTPConnection
import io
import json
import logging
from pathlib import Path
import runpy
import secrets
import socket
import sqlite3
import threading
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, build_opener, install_opener

from registry_fixture import RegistryPeer


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api, provider = fixture['api'], fixture['Provider']
CONTAINER = 'ab09' * 16
SIBLING = CONTAINER[:-1] + '8'
INFO = dict(docker=True, docker_rpc=2)
STAMP = '%Y-%m-%d %H:%M:%S'
STATS = dict(cpu=205.125, memory=4194304, limit=8388608, rx=0, tx=1, read=2**64 - 1, write=493)
UNKNOWN = dict(cpu=None, memory=None, limit=None, rx=0, tx=0, read=0, write=0)
REJECTED = dict(STATS, write=7284940136517719)


def wire(**fields):
    return json.dumps(fields, separators=(',', ':')).encode() + b'\n'


class Listener(socket.socket):
    # Count connections even if the client disconnects before authentication or node.info.
    connections = 0

    def accept(self):
        client = super().accept()
        self.connections += 1
        return client


class Deployment(RegistryPeer):
    def handle(self, channel, stream):
        info = json.loads(stream.readline(32768))
        assert info == dict(id=1, method='node.info', params={})
        self.calls.append('node.info')
        channel.sendall(wire(id=1, result=self.info))
        line = stream.readline(32768)
        if not line:
            return
        request = json.loads(line)
        assert request['method'] == 'docker.stats' and request['id'] == 2
        resource = request['params']['resource']
        assert request['params'] == dict(resource=resource, confirmation=None, keep=None, tail=None, since=None, pins=[])
        self.calls.append(resource)
        if self.before_reply:
            self.before_reply()
        channel.sendall(self.reply)
        assert not stream.readline(32768)


@contextmanager
def deployment(db, name, markers):
    with Listener() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen(4)
        sock.settimeout(.2)
        peer = Deployment(sock, markers)
        with db:
            db.execute('''INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
                          VALUES(?,?,'127.0.0.1',?,'deploy','deploy','local','ready',1,?)''',
                       (peer.server_id, name, sock.getsockname()[1], peer.host.fingerprint))
            db.execute('INSERT INTO server_keys VALUES(?,?)',
                       (peer.server_id, provider.seal_server_key(peer.server_id, peer.key)))
        thread = threading.Thread(target=peer.serve, daemon=True)
        thread.start()
        try:
            yield peer
        finally:
            peer.stop.set()
            thread.join(timeout=8)
            assert not thread.is_alive() and not peer.errors, peer.errors


def unique_object(pairs):
    obj = dict(pairs)
    assert len(obj) == len(pairs), 'Duplicate HTTP response field'
    return obj


def check_stats(value, expected):
    assert value == expected, 'Unexpected fields or counter values'
    # Python considers False == 0 and True == 1.
    assert all(v is None or type(v) in (int, float) for v in value.values())


def invalid_replies(secret):
    for field in STATS:
        missing = REJECTED.copy()
        del missing[field]
        yield 'missing ' + field, wire(id=2, result=missing)
    for field, value in [('cpu', -0.5), ('memory', -1), ('limit', True), ('rx', -1), ('tx', None),
                         ('read', secret), ('write', False), ('rx', 2**64), ('tx', 0.5), ('cpu', '1.0')]:
        yield 'invalid ' + field, wire(id=2, result=dict(REJECTED, **{field: value}))
    yield 'extra field', wire(id=2, result=dict(REJECTED, detail=secret))
    yield 'array', wire(id=2, result=list(REJECTED.values()))
    yield 'duplicate field', wire(id=2, result=REJECTED).replace(b'"cpu":', b'"c\\u0070u":0,"cpu":')
    yield 'wrong RPC id', wire(id=3, result=REJECTED)
    yield 'node error', wire(id=2, error=dict(code=-32001, message=secret))


def exercise(directory, db, admin, east, west, markers):
    host = urlsplit(api.__globals__['base'])
    assert host.hostname == '127.0.0.1'
    peers = (east, west)
    expected = {p: [] for p in peers}
    connections = {p: 0 for p in peers}

    def quiet():
        for peer in peers:
            assert not peer.errors, peer.errors
            assert peer.listener.connections == connections[peer], 'Unexpected SSH connection'
            assert peer.calls == expected[peer], 'Unexpected SSH RPC or container ID'

    def request(peer, path, token, status=200, body=None, case=''):
        headers = {'Content-Type': 'application/json'}
        if token:
            headers['Authorization'] = 'Bearer ' + token
        method = 'GET' if body is None else 'POST'
        with closing(HTTPConnection(host.hostname, host.port, timeout=15)) as client:
            client.request(method, f'/api/v1/servers/{peer.server_id}/{path}',
                           None if body is None else json.dumps(body), headers)
            with client.getresponse() as response:
                raw = response.read()
                assert response.status == status, (method, case or path, response.status, status)
                assert response.getheader('Cache-Control') == 'private, no-store'
                assert response.headers.get_content_type() == 'application/json'
                assert not any(s.encode() in raw or s in str(response.headers) for s in markers), 'Secret in HTTP response'
                value = json.loads(raw, object_pairs_hook=unique_object)
                if status >= 400:
                    assert set(value) == {'code', 'message', 'error', 'details'}
                    assert value['details'] == dict(http_status=status)
                    assert str(STATS['read']).encode() not in raw
        quiet()
        return value

    def history(peer, container, token, old, latest=None):
        result = request(peer, f'containers/{container}/stats-history', token)
        items = result['items']
        assert result == dict(server_id=peer.server_id, container_id=container, items=items)
        assert isinstance(items, list) and len(items) <= 24
        if latest:
            start, stats, end = latest
            stamp = items[0]['sampled_at']
            assert datetime.strptime(stamp, STAMP).strftime(STAMP) == stamp
            assert start <= stamp <= end, 'Expected the UTC time of this POST'
            old = [dict(sampled_at=stamp, stats=stats), *old[:23]]
        assert items == old, 'History changed, out of order, or crossed an isolation boundary'
        for item, wanted in zip(items, old, strict=True):
            check_stats(item['stats'], wanted['stats'])
        times = [item['sampled_at'] for item in items]
        assert times == sorted(times, reverse=True)
        return items

    def sample(peer, container, token, stats, old, *, status=200, info=INFO, before_reply=None, reply=None, case=''):
        peer.info = info
        peer.reply = reply or wire(id=2, result=stats)
        peer.before_reply = before_reply
        connections[peer] += 1
        expected[peer].append('node.info')
        if info == INFO:
            expected[peer].append(container)
        start = datetime.now(UTC).strftime(STAMP)
        result = request(peer, 'docker', token, status, dict(method='stats', resource=container), case)
        end = datetime.now(UTC).strftime(STAMP)
        if status == 200:
            assert set(result) == {'docker'}
            check_stats(result['docker'], stats)
            return history(peer, container, token, old, (start, stats, end))

    def denied(peer, token, status=403):
        request(peer, f'containers/{CONTAINER}/stats-history', token, status)
        request(peer, 'docker', token, status, dict(method='stats', resource=CONTAINER))

    def fingerprint(value):
        # This callback also runs in the SSH peer thread, after docker.stats was admitted.
        with closing(sqlite3.connect(directory / 'jewel.db', timeout=5)) as conn, conn:
            assert conn.execute('UPDATE servers SET host_key_fingerprint=? WHERE id=?', (value, east.server_id)).rowcount == 1

    history(east, CONTAINER, admin, [])
    rows = sample(east, CONTAINER, admin, STATS, [])
    history(east, SIBLING, admin, [])
    history(west, CONTAINER, admin, [])
    sibling = sample(east, SIBLING, admin, UNKNOWN, [])
    other = sample(west, CONTAINER, admin, dict(STATS, cpu=0, memory=0, limit=None), [])
    denied(east, None, 401)
    denied(east, fixture['STATIC'])
    invite = api('admin/members', dict(username='operator'), admin, 201)
    initial = invite['initial_password']
    member = api('auth/login', dict(username='operator', password=initial))['token']
    password = secrets.token_hex(24)
    markers.extend([initial, member, password])

    def grant(*, manage=False, operate=False, deploy=False):
        rights = dict(user_id=invite['user']['id'], manage=manage, operate=operate, deploy=deploy, can_use=False)
        assert api(f'servers/{east.server_id}/permissions', rights, admin) == rights

    grant(operate=True)
    denied(east, member)  # First login still requires a password change.
    api('auth/change-password', dict(username='operator', password=password), member)
    for rights in ({}, dict(manage=True), dict(deploy=True)):
        grant(**rights)
        denied(east, member)
    grant(operate=True)
    denied(west, member)
    with db:
        db.execute("UPDATE users SET kind='agent' WHERE id=?", (invite['user']['id'],))
    denied(east, member)
    with db:
        db.execute("UPDATE users SET kind='human' WHERE id=?", (invite['user']['id'],))
    for role, state, confirmed in [('worker', 'ready', 1), ('deploy', 'offline', 1), ('deploy', 'ready', 0)]:
        with db:
            db.execute('UPDATE servers SET role=?,status=?,host_key_confirmed=? WHERE id=?',
                       (role, state, confirmed, east.server_id))
        denied(east, admin, 409)
    with db:
        db.execute("UPDATE servers SET role='deploy',status='ready',host_key_confirmed=1 WHERE id=?", (east.server_id,))
    history(east, CONTAINER, member, rows)
    rows = sample(east, CONTAINER, member, UNKNOWN, rows)

    for query in ('?limit=24', '?offset=0', '?unknown='):
        request(east, f'containers/{CONTAINER}/stats-history{query}', member, 400)
    for bad in (CONTAINER[:12], CONTAINER[:-1], CONTAINER + '0', CONTAINER.upper(), 'g' + CONTAINER[1:]):
        request(east, f'containers/{bad}/stats-history', admin, 400)
        request(east, 'docker', admin, 400, dict(method='stats', resource=bad))
    request(east, f'containers/%61{CONTAINER[1:]}/stats-history', admin, 400)
    request(east, 'docker', admin, 400, dict(method='stats'))
    for info in (dict(INFO, docker=False), dict(INFO, docker_rpc=1)):
        sample(east, CONTAINER, admin, REJECTED, rows, status=409, info=info)
    for case, reply in invalid_replies(east.secret):
        sample(east, CONTAINER, member, REJECTED, rows, status=502, reply=reply, case=case)
    history(east, CONTAINER, admin, rows)

    # Revoke while the RPC is in flight. A second valid login cannot substitute for the original.
    sample(east, CONTAINER, member, REJECTED, rows, status=403, before_reply=grant)
    denied(east, member)
    history(east, CONTAINER, admin, rows)
    grant(operate=True)
    second = api('auth/login', dict(username='operator', password=password))['token']
    markers.append(second)
    sample(east, CONTAINER, second, REJECTED, rows, status=403,
           before_reply=lambda: api('auth/logout', {}, second, 204))
    denied(east, second, 401)
    history(east, CONTAINER, member, rows)
    sample(east, CONTAINER, member, REJECTED, rows, status=403,
           before_reply=lambda: fingerprint(west.host.fingerprint))
    history(east, CONTAINER, admin, [])
    fingerprint(east.host.fingerprint)
    history(east, CONTAINER, member, rows)
    # Even an orphaned row under an unknown host pin must fail the test.
    assert db.execute('SELECT count(*) FROM container_history').fetchone() == (len(rows + sibling + other),)

    # Values distinguish insertion order even when several writes share the same UTC second.
    for i in range(25):
        stats = dict(STATS, cpu=i + .25, rx=1000 + i, tx=2000 + i, write=3000 + i)
        rows = sample(east, CONTAINER, member, stats, rows)
    assert len(rows) == 24 and [row['stats']['rx'] for row in rows] == list(range(1024, 1000, -1))
    assert db.execute('SELECT count(*) FROM container_history WHERE server_id=? AND container_id=?',
                      (east.server_id, CONTAINER)).fetchone() == (24,)

    # Fill the second host with copies of its single real sample, then cross the 512-row limit via SSH.
    with db:
        db.executemany('''INSERT INTO container_history(server_id,target_pin,container_id,sampled_at,cpu,memory,memory_limit,rx,tx,read,write)
                          SELECT server_id,target_pin,?,sampled_at,cpu,memory,memory_limit,rx,tx,read,write
                          FROM container_history WHERE server_id=? AND container_id=?''',
                       [(f'{i:064x}', west.server_id, CONTAINER) for i in range(1, 512)])
    history(west, CONTAINER, admin, other)
    history(west, f'{1:064x}', admin, other)
    newest = sample(west, SIBLING, admin, dict(STATS, tx=713), [])
    assert db.execute('SELECT count(*) FROM container_history WHERE server_id=?', (west.server_id,)).fetchone() == (512,)
    provider.restart()
    history(west, CONTAINER, admin, [])
    history(west, f'{1:064x}', admin, other)
    history(west, SIBLING, admin, newest)
    history(east, CONTAINER, member, rows)
    history(east, SIBLING, admin, sibling)
    denied(west, member)
    assert not any(str(STATS['read']) in event for event, in db.execute('SELECT event FROM audit_log'))
    quiet()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    install_opener(build_opener(ProxyHandler({})))
    logging.getLogger('paramiko').addHandler(logging.NullHandler())
    markers = [fixture['STATIC'], '-----BEGIN OPENSSH PRIVATE KEY-----', str(REJECTED['write'])]
    with (redirect_stdout(io.StringIO()),
          fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=markers) as (directory, admin, _),
          closing(sqlite3.connect(directory / 'jewel.db', timeout=10)) as db,
          deployment(db, 'east', markers) as east, deployment(db, 'west', markers) as west):
        markers.append(admin)
        exercise(directory, db, admin, east, west, markers)
    print('Container metrics HTTP: authorized SSH samples, private history, isolation and revocation OK')
