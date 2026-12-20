# SPDX-License-Identifier: GPL-3.0-or-later
"""Real loopback SSH transport, pinned ephemeral keys, disposable node RPC peer."""
import io
import json
import secrets
import socket
import sqlite3
import threading
from contextlib import closing, contextmanager
from uuid import uuid4

import paramiko
from cryptography.hazmat.primitives import serialization
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey


def keypair():
    raw = Ed25519PrivateKey.generate().private_bytes(
        serialization.Encoding.PEM, serialization.PrivateFormat.OpenSSH, serialization.NoEncryption())
    return raw, paramiko.Ed25519Key.from_private_key(io.StringIO(raw.decode()))


class Login(paramiko.ServerInterface):
    def __init__(self, expected):
        self.expected = expected

    def check_auth_publickey(self, username, key):
        return paramiko.AUTH_SUCCESSFUL if username == 'deploy' and key == self.expected else paramiko.AUTH_FAILED

    def check_channel_request(self, kind, chanid):
        return paramiko.OPEN_SUCCEEDED if kind == 'session' else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def check_channel_exec_request(self, channel, command):
        return command == b'~/.jewel/bin/jewel-node'


class RegistryPeer:
    repository = 'ghcr.io/acme/overflow'
    digest = 'sha256:' + 'b' * 64
    image = 'sha256:' + 'a' * 64
    name = 'pinned-registry-host'

    def __init__(self, sock, extra):
        self.listener = sock
        self.server_id = str(uuid4())
        self.username = secrets.token_hex(17)
        self.secret = secrets.token_hex(25) + ':tail'
        self.host = keypair()[1]
        self.key, self.client = keypair()
        extra.extend([self.username, self.secret, self.key.decode().splitlines()[1]])
        self.mode = 'verified'
        self.calls = []
        self.errors = []
        self.stop = threading.Event()
        self.before_info = None

    def serve(self):
        while not self.stop.is_set():
            try:
                client, _ = self.listener.accept()
            except socket.timeout:
                continue
            try:
                with client, paramiko.Transport(client) as transport:
                    transport.add_server_key(self.host)
                    transport.start_server(server=Login(self.client))
                    channel = transport.accept(5)
                    if channel is not None:
                        channel.settimeout(6)
                        with channel, channel.makefile('rb') as stream:
                            self.handle(channel, stream)
            except (EOFError, ConnectionResetError):
                pass
            except Exception as exc:
                self.errors.append(type(exc).__name__)

    def handle(self, channel, stream):
        def reply(request, result):
            channel.sendall((json.dumps(dict(id=request['id'], result=result)) + '\n').encode())

        info = json.loads(stream.readline(32768))
        assert info['method'] == 'node.info' and info['params'] == {}
        if self.before_info:
            self.before_info()
        if self.mode == 'duplicate_info':
            channel.sendall(b'{"id":1,"result":{"registry_pull":0,"registry_pull":1}}\n')
        else:
            reply(info, {} if self.mode == 'legacy' else dict(registry_pull=1))
        line = stream.readline(32768)
        if not line:
            return
        request = json.loads(line)
        method, params = request['method'], request['params']
        assert method in ('registry.pull', 'registry.status')
        self.calls.append((method, params['operation_id']))
        if method == 'registry.pull':
            assert params.pop('username') == self.username and params.pop('secret') == self.secret
        assert set(params) == {'operation_id', 'server_id', 'repository', 'digest', 'version'}
        assert params['server_id'] == self.server_id and params['repository'] == self.repository
        assert params['digest'] == self.digest
        if self.mode == 'disconnect':
            return
        receipt = dict(params, state='verified', image_id=self.image)
        if self.mode == 'mismatch':
            receipt['operation_id'] = str(uuid4())
        elif self.mode == 'extra':
            receipt['message'] = self.secret
        elif self.mode in ('failed', 'pending'):
            receipt.update(state=self.mode, image_id=None)
        if self.mode == 'duplicate':
            channel.sendall(b'{"id":2,"result":{"\\u0073tate":"failed",' + json.dumps(receipt).encode()[1:] + b'}\n')
        else:
            reply(request, receipt)
        assert not stream.readline(32768)

    def save(self, api, admin):
        current = api('admin/registries', token=admin)
        return api('admin/registries', dict(action='save', repository=self.repository, operation_id=str(uuid4()),
                                           expected_revision=current['revision'], username=self.username,
                                           secret=self.secret), admin)


@contextmanager
def registry_peer(directory, handler, extra):
    config = directory / 'fixture.toml'
    original = config.read_bytes()
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen(4)
        sock.settimeout(.2)
        peer = RegistryPeer(sock, extra)
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute("""INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
                VALUES (?,?,'127.0.0.1',?,'deploy','deploy','local','ready',1,?)""",
                       (peer.server_id, peer.name, sock.getsockname()[1], peer.host.fingerprint))
            db.execute('INSERT INTO server_keys VALUES(?,?)',
                       (peer.server_id, handler.seal_server_key(peer.server_id, peer.key)))
        thread = threading.Thread(target=peer.serve, daemon=True)
        thread.start()
        try:
            config.write_text(f'''[probes]
interval_seconds = 0
[[deploy.registry_targets]]
server_id = "{peer.server_id}"
fingerprint = "{peer.host.fingerprint}"
repository = "{peer.repository}"
''')
            handler.restart()
            yield peer
        finally:
            peer.stop.set()
            thread.join(timeout=8)
            config.write_bytes(original)
            assert not thread.is_alive() and not peer.errors, peer.errors
