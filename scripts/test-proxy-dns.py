# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the DNS-01 scheduler, real Git declarations, TLS and crash recovery offline."""
import base64
import hashlib
import ipaddress
import json
import os
import runpy
import secrets
import signal
import socket
import sqlite3
import ssl
import subprocess
import tempfile
import threading
import time
from contextlib import closing, contextmanager
from datetime import datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, urlsplit
from uuid import UUID

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import NameOID

from registry_fixture import keypair


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-proxy-access.py'))
LOCAL, HOST = '127.0.0.1', 'app.example.test'
ZONE, OWN, TOKEN = secrets.token_hex(16), secrets.token_hex(16), secrets.token_hex(24)
RECORDS = f'/client/v4/zones/{ZONE}/dns_records'
FOREIGN = dict(type='TXT', name='_acme-challenge.' + HOST, id=secrets.token_hex(16), content='other', comment=None)
PEM = serialization.Encoding.PEM


def server_binary():
    # Resolve the test artifact through Cargo, never by guessing the newest executable.
    result = subprocess.run(['cargo', 'test', '--locked', '--offline', '-j', '2', '-p', 'jewel-server',
                             '--bin', 'jewel-server', '--no-run', '--message-format=json'], cwd=ROOT,
                            stdout=subprocess.PIPE, check=True, timeout=190)
    binaries = [row['executable'] for row in map(json.loads, result.stdout.splitlines())
                if row.get('executable') and row['target']['name'] == 'jewel-server' and row['profile']['test']]
    assert len(binaries) == 1
    return binaries[0]


def b64(data):
    return base64.urlsafe_b64encode(data).decode().rstrip('=')


def decode(text):
    return base64.urlsafe_b64decode(text + '=' * (-len(text) % 4))


def digest(data):
    return b64(hashlib.sha256(data).digest())


class Issuer:
    def __init__(self, root):
        self.key = ec.generate_private_key(ec.SECP256R1())
        self.name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'Disposable Jewel test CA')])
        self.ca = self.issue(self.key.public_key(), None)
        (root / 'ca.pem').write_bytes(self.ca)
        key = ec.generate_private_key(ec.SECP256R1())
        (root / 'tls.pem').write_bytes(self.issue(key.public_key(), x509.IPAddress(ipaddress.ip_address(LOCAL))))
        (root / 'tls.key').write_bytes(key.private_bytes(PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
        self.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        self.tls.load_cert_chain(root / 'tls.pem', root / 'tls.key')

    def issue(self, key, san):
        now = datetime.now(timezone.utc)
        builder = (x509.CertificateBuilder().issuer_name(self.name).public_key(key)
                   .serial_number(x509.random_serial_number()).not_valid_before(now - timedelta(minutes=1))
                   .not_valid_after(now + timedelta(days=2)))
        if san is None:
            builder = builder.subject_name(self.name).add_extension(x509.BasicConstraints(ca=True, path_length=0), True)
        else:
            builder = builder.subject_name(x509.Name([])).add_extension(x509.SubjectAlternativeName([san]), True)
        return builder.sign(self.key, hashes.SHA256()).public_bytes(PEM)


class Peer(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, body, status=200, location=None):
        pem = isinstance(body, bytes)
        data = body if pem else json.dumps(body).encode()
        self.send_response(status)
        self.send_header('Replay-Nonce', secrets.token_urlsafe(24))
        self.send_header('Content-Length', str(len(data)))
        self.send_header('Content-Type', 'application/pem-certificate-chain' if pem else 'application/json')
        if location:
            self.send_header('Location', location)
        self.end_headers()
        if self.command != 'HEAD':
            self.wfile.write(data)

    def handle_request(self):
        try:
            state = self.server.state
            body = self.rfile.read(int(self.headers.get('Content-Length', 0)))
            if self.server.secure:
                assert 'Authorization' not in self.headers and TOKEN.encode() not in body
                self.acme(state, body)
            else:
                assert self.headers['Authorization'] == 'Bearer ' + TOKEN
                self.dns(state, body)
        except (BrokenPipeError, ConnectionResetError, ssl.SSLEOFError):
            pass
        except Exception as exc:
            self.server.state.errors.append((self.command, type(exc).__name__, exc.__traceback__.tb_next.tb_lineno
                                             if exc.__traceback__.tb_next else exc.__traceback__.tb_lineno))
            self.reply({}, 500)

    do_POST = do_HEAD = do_GET = do_DELETE = handle_request

    def dns(self, state, body):
        url = urlsplit(self.path)
        if self.command == 'POST':
            assert self.path == RECORDS and state.record is None
            item = json.loads(body)
            operation = item['comment'].removeprefix('jewel:')
            assert UUID(operation).version == 4
            value = digest(f'{state.challenge}.{state.thumb}'.encode())
            assert item == dict(name=FOREIGN['name'], type='TXT', ttl=60, comment='jewel:' + operation, content=value)
            assert state.intent() == [(HOST, ZONE, operation, value)]
            state.record = dict(item, id=OWN, content='"' + value + '"')
            state.posted = time.monotonic()
            state.creates += 1
            if state.mode == 'interrupt':
                # Hold the provider response until the controller is stopped.
                # Otherwise cleanup can finish during the route and site reads.
                assert state.interrupted.wait(20)
            return  # Lost POST acknowledgement.
        if self.command == 'DELETE':
            assert self.path == RECORDS + '/' + OWN and state.record and state.intent()
            state.deletes += 1
            state.record = None
            return  # Lost DELETE acknowledgement.
        assert self.command == 'GET' and url.path == RECORDS
        assert parse_qs(url.query) == dict(type=['TXT'], name=[FOREIGN['name']], page=['1'], per_page=['100'])
        rows = [FOREIGN]
        if state.record:
            rows.append(dict(state.record, content='changed') if state.conflict else state.record)
        state.lookups += 1
        self.reply(dict(success=True, errors=[], result=rows, result_info=dict(page=1, total_pages=1, total_count=len(rows))))

    def acme(self, state, body):
        base = state.ca_url
        if self.command == 'GET':
            assert self.path == '/directory'
            return self.reply(dict(newNonce=base + '/nonce', newAccount=base + '/account', newOrder=base + '/new'))
        if self.command == 'HEAD':
            assert self.path == '/nonce'
            return self.reply({}, 200)  # RFC 8555 §7.2: HEAD newNonce returns 200.
        assert self.command == 'POST'
        request = json.loads(body)
        protected = json.loads(decode(request['protected']))
        assert protected['url'] == base + self.path and protected['nonce']
        payload = json.loads(decode(request['payload'])) if request['payload'] else None
        if self.path == '/account':
            assert payload['termsOfServiceAgreed'] and not state.thumb
            # RFC 7638 §3.2: only the required EC members enter the thumbprint.
            key = {k: protected['jwk'][k] for k in ('crv', 'kty', 'x', 'y')}
            assert key['kty'] == 'EC' and key['crv'] == 'P-256'
            state.thumb = digest(json.dumps(key, sort_keys=True, separators=(',', ':')).encode())
            return self.reply(dict(status='valid'), 201, base + '/account/1')
        assert protected['kid'] == base + '/account/1'
        identity = dict(type='dns', value=HOST)
        if self.path == '/new':
            assert payload['identifiers'] == [identity]
            state.challenge = secrets.token_urlsafe(32)
            state.order = dict(status='pending', authorizations=[base + '/auth'], finalize=base + '/finalize')
            return self.reply(state.order, 201, base + '/order')
        challenge = dict(type='dns-01', token=state.challenge, url=base + '/challenge', status='pending')
        if self.path == '/auth':
            valid = state.order['status'] == 'ready'
            return self.reply(dict(identifier=identity, status='valid' if valid else 'pending',
                                   wildcard=state.mode == 'wildcard', challenges=[challenge]))
        if self.path == '/challenge':
            assert state.record and state.lookups and time.monotonic() - state.posted >= .28
            state.validations += 1
            if state.mode == 'timeout':
                state.block.wait(15)
                return
            state.order['status'] = 'invalid' if state.mode == 'failed' else 'ready'
            return self.reply(challenge)
        if self.path == '/order':
            return self.reply(state.order)
        if self.path == '/finalize':
            assert state.order['status'] == 'ready'
            csr = x509.load_der_x509_csr(decode(payload['csr']))
            san = csr.extensions.get_extension_for_class(x509.SubjectAlternativeName).value
            assert csr.is_signature_valid and list(san) == [x509.DNSName(HOST)]
            state.cert = state.issuer.issue(csr.public_key(), x509.DNSName(HOST))
            state.order.update(status='valid', certificate=base + '/certificate')
            return self.reply(state.order)
        assert self.path == '/certificate'
        self.reply(state.cert)


@contextmanager
def peer(state, secure):
    with ThreadingHTTPServer((LOCAL, 0), Peer) as server:
        server.secure = secure
        server.state = state
        if secure:
            server.socket = state.issuer.tls.wrap_socket(server.socket, server_side=True)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f'{"https" if secure else "http"}://{LOCAL}:{server.server_port}'
        finally:
            state.block.set()
            server.shutdown()
            thread.join(5)


class Scenario:
    record = None
    creates = deletes = lookups = validations = 0
    thumb = ''
    conflict = False
    mode = 'success'

    def __init__(self, root, binary):
        self.root, self.binary = root, binary
        self.data = root / 'data'
        self.data.mkdir()
        self.issuer = Issuer(root)
        self.errors, self.block = [], threading.Event()
        self.ports = fixture['ports']()
        self.port, _, self.https = self.ports
        self.master = secrets.token_bytes(32)
        self.static = secrets.token_hex(32)
        self.config = root / 'instance.toml'
        self.secret = root / 'dns.token'
        self.secret.write_text(TOKEN + '\n', encoding='ascii')
        self.secret.chmod(0o600)
        self.env = {k: v for k, v in os.environ.items() if k.upper() in {'PATH', 'SYSTEMROOT', 'WINDIR', 'PATHEXT', 'COMSPEC'}}
        self.env.update(JEWEL_CONFIG=str(self.config), JEWEL_DATA_DIR=str(self.data), JEWEL_API_TOKEN=self.static,
                        JEWEL_MASTER_KEY=base64.b64encode(self.master).decode(), HOME=str(root), USERPROFILE=str(root),
                        TMP=str(root), TEMP=str(root), TMPDIR=str(root), GIT_CONFIG_NOSYSTEM='1')

    def configure(self, enabled=True, zone=ZONE):
        fixture['configure'](self.config, self.ports, {HOST: dict(deny=['::1/128'])})
        with self.config.open('a', encoding='utf8') as out:
            out.write(f'\n[acme]\nagree_tos = {json.dumps(enabled)}\ndirectory = "{self.ca_url}/directory"\n'
                      f'root = {json.dumps(str(self.root / "ca.pem"))}\n[[acme.dns01]]\nhostname = "{HOST}"\n'
                      f'zone_id = "{zone}"\ntoken_file = {json.dumps(str(self.secret))}\n')

    def seed(self):
        self.configure()
        subprocess.run([fixture['JEWEL'], 'migrate'], env=self.env, cwd=self.root, capture_output=True, check=True, timeout=25)
        fixture['seed'](self.data, 2223, 8080, keypair()[1], keypair()[0], self.master)
        source = self.root / 'source'
        (source / '.jewel').mkdir(parents=True)
        manifest = (ROOT / 'scripts/demo-service/.jewel/jewel.yml').read_text(encoding='utf8').replace('app.test', HOST)
        manifest = manifest.replace('wrong.' + HOST + ', port: 8080, tls: false', 'other.' + HOST + ', port: 8080, tls: true')
        (source / '.jewel/jewel.yml').write_bytes(manifest.encode())

        def git(*args):
            return subprocess.run(['git', '-c', 'core.autocrlf=false', *args], cwd=source, env=self.env,
                                  check=True, capture_output=True, timeout=12).stdout.decode().strip()

        git('init', '-b', 'main')
        git('add', '.')
        git('-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.test', 'commit', '-m', 'test')
        git('clone', '--bare', '.', str(self.data / 'repos/admin/fixture.git'))
        with closing(sqlite3.connect(self.data / 'jewel.db')) as db, db:
            db.execute('DELETE FROM proxy_hosts')
            db.execute('UPDATE deployments SET revision=?', (git('rev-parse', 'HEAD'),))
            db.execute('UPDATE run_releases SET config_digest=?', (hashlib.sha256(manifest.encode()).hexdigest(),))

    def query(self, sql):
        with closing(sqlite3.connect(self.data / 'jewel.db')) as db, db:
            return db.execute(sql).fetchall()

    def intent(self):
        return self.query('SELECT hostname,zone_id,operation,value FROM acme_dns_challenge')

    def until(self, condition):
        deadline = time.monotonic() + 18
        while time.monotonic() < deadline:
            assert not self.errors, self.errors
            assert self.process.poll() is None, 'child stopped'
            if condition():
                return
            time.sleep(.04)
        raise AssertionError(f'condition timed out in {self.mode}: {self.creates}/{self.deletes}/{self.validations}')

    @contextmanager
    def serve(self):
        with (self.root / 'output').open('ab') as out, subprocess.Popen(
                [self.binary, '--ignored', '--exact', 'proxy::dns::fixture_server', '--nocapture'],
                cwd=self.root, env=self.env, stdin=subprocess.DEVNULL, stdout=out, stderr=subprocess.STDOUT) as process:
            self.process = process
            try:
                def ready():
                    try:
                        return fixture['request'](self.port, '/readyz', {}, timeout=1)[0] == 200
                    except OSError:
                        return False
                self.until(ready)
                yield
                assert not self.errors, self.errors
            finally:
                if process.poll() is None:
                    process.kill()
                process.wait(timeout=10)

    def call(self, path='proxy', data=None, code=200, actor=None):
        headers = {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + (actor or self.admin)}
        status, cache, body = fixture['request'](self.port, '/api/v1/' + path, headers, json.dumps(data).encode() if data else None)
        assert status == code, (path, status, code)
        assert not any(s.encode() in body for s in (TOKEN, ZONE, 'dns.token', 'BEGIN PRIVATE KEY'))
        if status == 200:
            assert cache == 'private, no-store'
            return json.loads(body)

    def route(self):
        return self.call()['items'][0]

    def check_tls(self):
        context = ssl.create_default_context(cadata=self.issuer.ca.decode())
        with socket.create_connection(('::1', self.https), timeout=4) as conn, context.wrap_socket(conn, server_hostname=HOST) as tls:
            assert tls.getpeercert(binary_form=True) == ssl.PEM_cert_to_DER_cert(self.cert.decode())
            tls.sendall(f'GET / HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n\r\n'.encode())
            assert tls.recv(256).startswith(b'HTTP/1.1 403')  # Guarded without contacting SSH.

    def run(self):
        self.seed()
        path = 'deployments/deployment/expose'
        post = dict(hostname=HOST, port=8080, deployment_id='deployment', source='acme-dns01')
        with self.serve():
            self.admin, member = fixture['sessions'](self.data, self.port)
            sites = 'deployments/deployment/sites'
            server, revision = self.query('SELECT server_id, revision FROM deployments')[0]
            empty = dict(deployment_id='deployment', run_id='run', server_id=server, revision=revision, items=[])
            assert self.call(sites) == empty
            for actor in (member, self.static):
                self.call(path, code=403, actor=actor)
                self.call('proxy', post, 403, actor)
            assert self.call(path)['items'] == [dict(host=HOST, port=8080, tls=True, dns01=True),
                                                dict(host='plain.' + HOST, port=8080, tls=False),
                                                dict(host='other.' + HOST, port=8080, tls=True)]
            for bad, code in [(dict(hostname='plain.' + HOST), 403), (dict(hostname='other.' + HOST), 400),
                              (dict(hostname='*.' + HOST), 400), (dict(chain='bad'), 400), (dict(zone_id=ZONE), 422)]:
                self.call('proxy', dict(post, **bad), code)
            assert not self.creates and self.call('proxy', post) == {'ok': True}
            self.until(lambda: self.route()['active'])
            assert self.route()['expires'] and not self.intent() and self.creates == self.deletes == self.validations == 1
            receipt = dict(empty, items=[dict(hostname=HOST, expires=self.route()['expires'])])
            assert self.call(sites) == receipt
            self.check_tls()
        print('DNS-01: exact TLS declarations from Git, roles, TXT digest, lost receipts, CA CSR and live SNI OK')
        for mode in ('failed', 'wildcard', 'timeout'):
            self.mode = mode
            self.query('UPDATE proxy_hosts SET retry_at=0,last_error=NULL')
            prev = self.creates
            with self.serve():
                self.until(lambda: self.route()['last_error'] == 'acme_dns_failed')
                assert self.route()['active'] and self.route()['retry_at'] > time.time() and not self.intent()
                assert self.deletes == self.creates == prev + int(mode != 'wildcard')
                assert self.call(sites) == receipt
                self.check_tls()
        self.block.set()
        print('Renewal: CA denial, wildcard refusal and timeout retain original certificate and clean records OK')
        self.mode = 'interrupt'
        self.interrupted = threading.Event()
        self.query('UPDATE proxy_hosts SET retry_at=0,last_error=NULL')
        try:
            with self.serve():
                self.until(lambda: self.record is not None)
                self.call('proxy/' + HOST, dict(generation=self.route()['generation'], action='delete'))
                assert self.call(sites) == empty
        finally:
            self.interrupted.set()
        assert self.intent() and self.record
        prev = self.creates
        reads = self.lookups
        self.configure(zone='0' * 32)
        with self.serve():
            assert not self.call()['items'] and self.intent() and self.lookups == reads
        self.configure()
        self.conflict = True
        with self.serve():
            self.until(lambda: self.lookups > reads)
            reads = self.lookups
            self.call('proxy', post)
            self.until(lambda: self.lookups > reads)
            assert self.creates == prev and self.record and self.intent()
        self.configure(enabled=False)
        self.conflict = False
        with self.serve():
            self.until(lambda: not self.intent())
            assert not self.record and self.creates == self.deletes == prev
            assert not self.route()['active'] and 'dns01' not in self.call(path)['items'][0]
            assert self.call(sites) == empty
            self.call('proxy', post, 400)
        events = self.query("SELECT event FROM audit_log WHERE event->>'$.kind'='proxy' ORDER BY id")
        actions = [json.loads(event)['action'] for event, in events]
        assert actions.count('dns_begin') == actions.count('dns_finish') == prev and actions.count('issued') == 1
        assert ZONE not in str(events) and 'jewel:' not in str(events)
        assert not self.query('PRAGMA foreign_key_check') and self.query('PRAGMA integrity_check') == [('ok',)]
        for file in [self.root / 'output', *self.data.glob('jewel.db*')]:
            assert TOKEN.encode() not in file.read_bytes()
        print('Restart: deleted route, mismatched zone, ownership conflict, retry suspension, cleanup, SQLite and redaction OK')


if __name__ == '__main__':
    signal.signal(signal.SIGTERM, fixture['interrupted'])
    binary = server_binary()
    with tempfile.TemporaryDirectory(prefix='jewel-dns-') as tmp:
        scenario = Scenario(Path(tmp).resolve(), binary)
        with peer(scenario, True) as scenario.ca_url, peer(scenario, False) as url:
            scenario.env['JEWEL_TEST_DNS_BASE'] = url + '/client/v4'
            scenario.run()
