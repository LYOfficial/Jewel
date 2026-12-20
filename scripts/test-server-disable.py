# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline offboarding: python scripts/test-server-disable.py (Paramiko, OpenSSL, built jewel-server).

Jewel enrolls its own key and records both probe results. The loopback peer
models authorized_keys in memory; it never executes an incoming SSH command.
"""
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from http.client import HTTPConnection
import json
import logging
from pathlib import Path
import runpy
import secrets
import select
import socket
import sqlite3
import threading
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, build_opener, install_opener, urlopen

import paramiko

from registry_fixture import keypair


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']
CHECK = dict(action='check')
USER = 'runner'


class Connection(paramiko.ServerInterface):
    """One new SSH transport. Keep all assertions on the test thread."""

    def __init__(self, stack, listener, host, *, password=None, key=None, reject=False):
        self.password, self.key, self.reject = password, key, reject
        self.offers = []
        self.commands = []
        client = stack.enter_context(listener.accept()[0])
        self.transport = paramiko.Transport(client)
        stack.callback(self.close)
        self.transport.add_server_key(host)
        # The client intentionally aborts during key exchange on a changed pin.
        self.transport.start_server(event=threading.Event(), server=self)

    def close(self):
        # One session per transport. Closing the transport unlinks its channels
        # locally; Channel.close() could write to a client that already left.
        self.transport.close()
        if self.transport.ident is not None:
            self.transport.join(timeout=5)
            assert not self.transport.is_alive(), 'SSH fixture did not stop'

    def get_allowed_auths(self, username):
        return 'password' if self.password else 'publickey'

    def check_auth_password(self, username, password):
        valid = username == USER and password == self.password
        self.offers.append('bootstrap' if valid else 'unexpected')
        return paramiko.AUTH_SUCCESSFUL if valid else paramiko.AUTH_FAILED

    def check_auth_publickey(self, username, key):
        valid = username == USER and key == self.key
        self.offers.append('dedicated' if valid else 'unexpected')
        return paramiko.AUTH_SUCCESSFUL if valid and not self.reject else paramiko.AUTH_FAILED

    def check_channel_request(self, kind, chanid):
        return paramiko.OPEN_SUCCEEDED if kind == 'session' else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def check_channel_exec_request(self, channel, command):
        self.commands.append(command)
        return True

    def channel(self, stack):
        channel = self.transport.accept(6)
        assert channel is not None, 'Expected authenticated SSH session'
        channel.settimeout(5)
        return channel, stack.enter_context(channel.makefile('rb'))

    def edit(self, stack, action):
        channel, stream = self.channel(stack)
        data = stream.read(4096)
        assert len(self.commands) == 1 and b'authorized_keys' in self.commands[0]
        operation, line, previous, end = data.split(b'\n')
        assert operation == action and previous == end == b''
        channel.send_exit_status(0)
        return line

    def probe(self, stack):
        channel, stream = self.channel(stack)
        info = dict(os='linux', arch='x86_64', hostname='fixture', git=True, bubblewrap=True,
                    agent_sandbox=1, job_sandbox=1, docker=False, podman=False)
        for method, result in [('node.info', info), ('node.relay_probe', 0), ('node.relay_probe', 32768)]:
            request = json.loads(stream.readline(65536))
            assert self.commands == [b'~/.jewel/bin/jewel-node'] and request['method'] == method
            channel.sendall(json.dumps(dict(id=request['id'], result=result)).encode() + b'\n')


def quiet(listener):
    # No accept loop runs in the background. Even a short-lived connection
    # during local disable, restart or a rejected operation remains queued.
    assert not select.select([listener], [], [], .1)[0], 'Unexpected SSH connection'


def exercise(admin, password, extra, listener, pool, db):
    base = api.__globals__['base']
    host = keypair()[1]
    bootstrap = secrets.token_hex(24)
    extra.append(bootstrap)
    target = dict(host='127.0.0.1', port=listener.getsockname()[1], name='offline-worker')
    registration = dict(target, user=USER, role='worker', host_key_confirmed=True,
                        host_key_fingerprint=host.fingerprint, login=dict(method='password', password=bootstrap))

    def enroll():
        with ExitStack() as stack:
            future = pool.submit(api, 'servers', registration, admin, 201)
            first = Connection(stack, listener, host, password=bootstrap)
            line = first.edit(stack, b'install')
            flags, kind, encoded, comment = line.split()
            assert flags == b'no-agent-forwarding,no-X11-forwarding,no-pty' and kind == b'ssh-ed25519'
            public = paramiko.Ed25519Key(data=base64.b64decode(encoded, validate=True))
            verify = Connection(stack, listener, host, key=public)
            server = future.result()
            assert first.offers == ['bootstrap'] and set(verify.offers) == {'dedicated'} and not verify.commands
            assert comment == ('jewel-' + server['id']).encode() and server['name'] == target['name']
            assert server['status'] == 'pending' and 'login' not in server
            return server, public, line

    server, key, original = enroll()
    sid = server['id']
    path = 'servers/' + sid
    actor = api('auth/me', token=admin)['identity']['user']['id']
    envelope, = db.execute('SELECT ciphertext FROM server_keys WHERE server_id=?', (sid,)).fetchone()
    assert isinstance(envelope, bytes) and len(envelope) > 40 and b'PRIVATE KEY' not in envelope

    def revoke(body, status=200, token=admin):
        # Unlike login throttling, host exclusion (429) has no Retry-After.
        headers = {'Content-Type': 'application/json'}
        if token:
            headers['Authorization'] = 'Bearer ' + token
        with closing(HTTPConnection(urlsplit(base).netloc, timeout=15)) as client:
            client.request('POST', '/api/v1/' + path + '/revoke', json.dumps(body), headers)
            with client.getresponse() as response:
                assert response.getheader('Cache-Control') == 'private, no-store'
                result = json.load(response)
                assert response.status == status, (body['action'], status, response.status, result.get('code'))
                if status >= 400:
                    assert result['details'] == dict(http_status=status)
                    return result['code']
                return result

    def durable(status, *phases):
        row = db.execute('''SELECT name,status,host_key_confirmed,host_key_fingerprint,ciphertext
            FROM servers s LEFT JOIN server_keys k ON k.server_id=s.id WHERE s.id=?''', (sid,)).fetchone()
        released = status == 'revoked'
        assert row == (target['name'], status, int(not released), host.fingerprint, None if released else envelope)
        events = [json.loads(event) for event, in db.execute(
            "SELECT event FROM audit_log WHERE json_extract(event,'$.event')='server.revoke' ORDER BY rowid")]
        assert [e['phase'] for e in events] == list(phases)
        for event in events:
            assert event['actor'] == actor and event['server_id'] == sid and event['archives'] == 0
            assert event['key'] == key.fingerprint and event['host_key'] == host.fingerprint
        for route, field in [('servers', 'items'), ('bootstrap', 'servers')]:
            rows = [s for s in api(route, token=admin)[field] if s['id'] == sid]
            assert [(s['name'], s['status']) for s in rows] == ([] if released else [(target['name'], status)])
        with urlopen(base + '/metrics', timeout=5) as response:
            assert f'jewel_servers_revocations_pending {int(status == "revoking")}' in response.read().decode().splitlines()

    with ExitStack() as stack:
        future = pool.submit(api, path + '/probe', {}, admin)
        Connection(stack, listener, host, key=key).probe(stack)
        assert future.result()['server']['status'] == 'ready'
    preview = revoke(CHECK)
    assert preview == dict(host_key=host.fingerprint, key=key.fingerprint, pending=False, archives=0)
    disable = dict(action='disable', confirm=True, name=server['name'], expected=preview)
    quiet(listener)

    def interrupt(request, *, busy=False):
        with listener.accept()[0] as client, client.makefile('rb') as stream:
            client.settimeout(5)
            assert stream.read(4) == b'SSH-'
            if busy:
                assert revoke(disable, 429) == 'revoke_busy'
                durable('ready')
        return request.result()

    failed = interrupt(pool.submit(api, path + '/probe', {}, admin, 502), busy=True)
    assert failed['status'] == 'offline' and failed['code'] == 'probe_handshake'
    history = api(path + '/probe-history', token=admin)
    assert history['interval_seconds'] > 0 and [s['status'] for s in history['items']] == ['offline', 'ready']
    assert revoke(CHECK) == preview
    durable('offline')

    initial = api('admin/members', dict(username='operator'), admin, 201)['initial_password']
    member = api('auth/login', dict(username='operator', password=initial))['token']
    changed = secrets.token_hex(24)
    api('auth/change-password', dict(username='operator', password=changed), member)
    logged_out = api('auth/login', dict(username='admin', password=password))['token']
    assert revoke(CHECK, token=logged_out) == preview
    api('auth/logout', {}, logged_out, 204)
    extra.extend([initial, changed, member, logged_out])
    for token, denied in [(None, 401), (logged_out, 401), (fixture['STATIC'], 403), (member, 403)]:
        for body in (CHECK, disable):
            revoke(body, denied, token)
    uid = api('auth/me', token=member)['identity']['user']['id']
    grant = dict(user_id=uid, manage=True, operate=False, can_use=False, deploy=False)
    assert api(path + '/permissions', grant, admin) == grant
    revoke(disable, 403, member)
    assert revoke(disable, 409) == 'revoke_grants'
    api(path + '/permissions', dict(grant, manage=False), admin)
    # A real rename leaves both fingerprints and the archive count intact.
    settings = dict(name=server['name'], capacity=1, labels=[], region='')
    renamed = dict(settings, name='renamed-worker')
    rename = dict(expected=settings, settings=renamed)
    assert api(path + '/settings', rename, admin, method='PUT') == renamed
    assert revoke(disable, 409) == 'revoke_changed'
    api(path + '/settings', dict(expected=renamed, settings=settings), admin, method='PUT')
    for change in (dict(confirm=False), dict(name=''), dict(name=server['name'].upper()), dict(name=server['name'] + ' ')):
        assert revoke(dict(disable, **change), 409) == 'revoke_changed'
    for stale in (dict(key=host.fingerprint), dict(host_key=key.fingerprint), dict(archives=1), dict(pending=True)):
        assert revoke(dict(disable, expected=dict(preview, **stale)), 409) == 'revoke_changed'
    db.execute("""CREATE TRIGGER fail_disable BEFORE INSERT ON audit_log
        WHEN json_extract(NEW.event,'$.event')='server.revoke'
        BEGIN SELECT RAISE(ABORT,'fixture'); END""")
    try:
        assert revoke(disable, 500) == 'internal_server_error'
    finally:
        db.execute('DROP TRIGGER fail_disable')
    durable('offline')
    assert revoke(CHECK) == preview
    quiet(listener)
    print('Disable: in-flight probe, authority, grant, exact name, stale preview and audit rollback OK')

    assert revoke(disable) == dict(phase='disabled_local', key=key.fingerprint)
    quiet(listener)
    pending = dict(preview, pending=True)
    apply = dict(action='apply', confirm=True, expected=pending)

    def fenced(*phases):
        durable('revoking', 'disabled_local', *phases)
        assert revoke(CHECK) == pending
        assert api(path + '/probe', {}, admin, 409)['code'] == 'probe_unconfirmed'
        assert api(path + '/probe-history', token=admin) == dict(history, interval_seconds=0)
        assert api(path + '/key-rotation', CHECK, admin, 409)['code'] == 'rotation_unavailable'
        assert api('servers/identity', target, admin, 409)['code'] == 'server_name_taken'
        assert api('servers', registration, admin, 409)['code'] == 'server_name_taken'
        quiet(listener)

    fenced()
    assert api(path + '/settings', rename, admin, 409, method='PUT')['code'] == 'server_settings_changed'
    for duplicate in (disable, dict(disable, expected=pending), dict(apply, expected=preview)):
        assert revoke(duplicate, 409) == 'revoke_changed'
    fixture['Provider'].restart()
    fenced()
    assert interrupt(pool.submit(revoke, apply, 502)) == 'revoke_connection'
    fenced()
    print('Disable: zero SSH, durable pending state, retained key/name, blocked probes and interrupted retry OK')

    with ExitStack() as stack:
        changed_host = keypair()[1]
        future = pool.submit(revoke, apply, 409)
        wrong = Connection(stack, listener, changed_host)
        future.result()
        assert not wrong.offers and not wrong.commands
    fenced()
    # Simulate another authorized copy surviving a successful edit. Only the
    # second attempt removes the last copy. Inspect the fence before answering
    # each independent verification login on the original pinned host.
    retries = []
    for removed, status in [(False, 409), (True, 200)]:
        with ExitStack() as stack:
            future = pool.submit(revoke, apply, status)
            edit = Connection(stack, listener, host, key=key)
            assert edit.edit(stack, b'undo') == original and set(edit.offers) == {'dedicated'}
            assert select.select([listener], [], [], 5)[0], 'Missing independent SSH verification'
            retries.append('retry')
            durable('revoking', 'disabled_local', *retries)
            verify = Connection(stack, listener, host, key=key, reject=removed)
            receipt = future.result()
            assert set(verify.offers) == {'dedicated'} and not verify.commands
        if not removed:
            assert receipt == 'revoke_inspect'
            fenced('retry')
    assert receipt == dict(phase='revoked', key=key.fingerprint)
    durable('revoked', 'disabled_local', 'retry', 'retry', 'revoked')
    assert revoke(apply, 409) == 'revoke_unavailable'
    quiet(listener)
    replacement, new_key, _ = enroll()
    assert replacement['id'] != sid and new_key != key
    assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
    assert not db.execute('PRAGMA foreign_key_check').fetchall()
    quiet(listener)
    print('Revoke: changed pin, retained access, explicit old-key rejection, key removal and same-name enrollment OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    install_opener(build_opener(ProxyHandler({})))  # Never proxy loopback credentials.
    logging.getLogger('paramiko').addHandler(logging.NullHandler())
    extra = ['-----BEGIN OPENSSH PRIVATE KEY-----']
    with (fixture['instance'](extra_secrets=extra) as (directory, admin, password),
          closing(sqlite3.connect(directory / 'jewel.db', isolation_level=None)) as db,
          socket.socket() as listener, ThreadPoolExecutor(1) as pool):
        listener.bind(('127.0.0.1', 0))
        listener.listen(8)
        listener.settimeout(6)
        exercise(admin, password, extra, listener, pool, db)
