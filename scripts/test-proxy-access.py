# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise Jewel's HTTP proxy against a disposable, forwarding-only SSH peer."""
import base64
import json
import logging
import os
import secrets
import select
import signal
import socket
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing, contextmanager
from http.client import HTTPConnection, HTTPResponse, parse_headers
from pathlib import Path
from uuid import uuid4

import paramiko
from nacl.bindings import crypto_aead_xchacha20poly1305_ietf_encrypt

from registry_fixture import keypair


ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')) / 'debug'
JEWEL = Path(os.environ.get('JEWEL_TEST_BINARY', BIN / ('jewel-server.exe' if os.name == 'nt' else 'jewel-server'))).resolve()
LOCAL = '127.0.0.1'
A, B, CHILD, D = ('a.example.test', 'b.example.test', 'child.a.example.test', 'd.example.test')
TLS = 'secure.example.test'
SITES = (A, B, CHILD, D, TLS)
NETWORK_MARKERS = (b'127.0.0.', b'192.0.2.', b'2001:db8:')
INITIAL = {
    A: dict(allow=['127.0.0.0/8'], deny=['127.0.0.1/32']),
    B: dict(allow=['192.0.2.0/24', '2001:db8::/32']),
    D: dict(deny=['192.0.2.0/24']),
    TLS: dict(allow=['::/0'], deny=['::1/128']),
}
REVISED = {
    A: dict(allow=['127.0.0.0/8']),
    CHILD: dict(deny=['127.0.0.1/32']),
    TLS: dict(allow=['::1/128']),
}


class Failure(Exception):
    """Only fixed labels, HTTP status codes and counts may be reported."""


def check(condition, label):
    if not condition:
        raise Failure(label)


def interrupted(signum, frame):
    # Unwind the active contexts on CI cancellation as well as Ctrl+C.
    raise SystemExit(128 + signum)


def ports():
    with socket.socket() as api, socket.socket() as proxy, socket.socket(socket.AF_INET6) as https:
        for sock in (api, proxy):
            sock.bind((LOCAL, 0))
        https.bind(('::1', 0))
        return tuple(sock.getsockname()[1] for sock in (api, proxy, https))


def configure(path, addresses, rules):
    api, proxy, https = addresses
    text = f'''[http]
host = "{LOCAL}"
port = {api}
public_base_url = "http://{LOCAL}:{api}"
[probes]
interval_seconds = 0
[proxy]
enabled = true
http = "{LOCAL}:{proxy}"
https = "[::1]:{https}"
hsts_seconds = 600
suffixes = "example.test"
'''
    for host, lists in rules.items():
        text += f'[[proxy.access]]\nhostname = "{host}"\n'
        for field, networks in lists.items():
            text += f'{field} = {json.dumps(networks)}\n'
    path.write_text(text, encoding='utf-8')


def seed(directory, ssh_port, target, host_key, private, master):
    # Only edit the stopped, freshly migrated database. All sites share a single
    # successful deployment and backend, so a warm transport can mask new traffic.
    server = str(uuid4())
    nonce = secrets.token_bytes(24)
    sealed = nonce + crypto_aead_xchacha20poly1305_ietf_encrypt(
        private, f'server-key:{server}'.encode(), nonce, master)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('PRAGMA foreign_keys = ON')
        db.execute('''INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
                      VALUES(?,'fixture',?,?,'deploy','deploy','local','ready',1,?)''',
                   (server, LOCAL, ssh_port, host_key.fingerprint))
        db.execute('INSERT INTO server_keys(server_id,ciphertext) VALUES(?,?)', (server, sealed))
        db.execute("""INSERT INTO repositories(id,owner,name,default_branch,visibility)
                      VALUES('repo','admin','fixture','main','private')""")
        db.execute("""INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                      VALUES('task','repo','fixture','','single','human_required',0)""")
        db.execute("INSERT INTO runs(id,task_id,state) VALUES('run','task','Succeeded')")
        db.execute("""INSERT INTO deployments(id,run_id,server_id,revision,state,health)
                      VALUES('deployment','run',?,?,'succeeded','healthy')""", (server, 'a' * 40))
        db.execute("""INSERT INTO run_releases(run_id,server_id,config_digest,deployment_id,phase)
                      VALUES('run',?,?,'deployment','finished')""", (server, 'b' * 64))
        db.executemany("""INSERT INTO proxy_hosts(hostname,deployment_id,port,source,generation)
                          VALUES(?,'deployment',?,'none',?)""", [(host, target, str(uuid4())) for host in SITES])
        check(db.execute('SELECT id FROM current_proxy_targets').fetchall() == [('deployment',)], 'inactive fixture')
        subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                        '-subj', f'/CN={TLS}', '-addext', f'subjectAltName=DNS:{TLS}',
                        '-keyout', 'tls.key', '-out', 'tls.pem'], cwd=directory, check=True,
                       stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
        cert = (directory / 'tls.pem').read_text()
        nonce = secrets.token_bytes(24)
        payload = json.dumps([cert, (directory / 'tls.key').read_text()]).encode()
        sealed = nonce + crypto_aead_xchacha20poly1305_ietf_encrypt(payload, f'proxy:{TLS}'.encode(), nonce, master)
        db.execute("UPDATE proxy_hosts SET source='custom',certificate=?,expires=unixepoch()+86000 WHERE hostname=?",
                   (sealed, TLS))
        return ssl.create_default_context(cadata=cert)


def secure(port, context):
    with socket.create_connection(('::1', port), timeout=10) as client, context.wrap_socket(client, server_hostname=TLS) as sock:
        sock.sendall(f'GET /healthz HTTP/1.1\r\nHost: {TLS}\r\nX-Forwarded-For: 192.0.2.42\r\nConnection: close\r\n\r\n'.encode())
        with HTTPResponse(sock) as response:
            response.begin()
            check(response.getheader('Strict-Transport-Security') == 'max-age=600', 'TLS lost HSTS')
            return response.status, response.getheader('Cache-Control'), response.read()


def request(port, path, headers, body=None, timeout=12):
    # No system proxy, redirects or DNS resolution of the supplied Host.
    with closing(HTTPConnection(LOCAL, port, timeout=timeout)) as http:
        http.request('GET' if body is None else 'POST', path, body, headers)
        with http.getresponse() as response:
            return response.status, response.getheader('Cache-Control', ''), response.read()


@contextmanager
def serving(options, port):
    with subprocess.Popen([JEWEL, 'serve'], **options, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as process:
        try:
            deadline = time.monotonic() + 30
            while time.monotonic() < deadline:
                check(process.poll() is None, 'Jewel exited before readiness')
                try:
                    status, _, body = request(port, '/readyz', {}, timeout=1)
                    if status == 200 and json.loads(body) == {'status': 'ready'}:
                        break
                except OSError:
                    pass
                time.sleep(.05)
            else:
                raise Failure('Jewel readiness timed out')
            yield
            check(process.poll() is None, 'Jewel exited during checks')
        finally:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=10)


def api(port, path, token=None, data=None, expected=200):
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    status, cache, body = request(port, '/api/v1/' + path, headers, json.dumps(data).encode() if data else None)
    check(status == expected, f'{path}: expected {expected}, got {status}')
    result = json.loads(body)
    if path == 'proxy' or path.endswith('/sites'):
        text = json.dumps(result).lower()
        check(not any(addr in text.encode() for addr in NETWORK_MARKERS), 'proxy disclosed network')
        if status == 200:
            check(cache == 'private, no-store', 'cacheable proxy settings')
        else:
            check('items' not in result and not any(host in text for host in SITES), 'unauthorized proxy disclosure')
    return result


def sessions(directory, port):
    def activate(credentials):
        token = api(port, 'auth/login', data=credentials)['token']
        changed = api(port, 'auth/change-password', token, dict(username=credentials['username'], password=secrets.token_hex(24)))
        check(changed['must_change_password'] is False, 'password change required')
        return token

    bootstrap = directory / 'bootstrap-admin.txt'
    admin = activate(dict(line.split('=', 1) for line in bootstrap.read_text().splitlines()))
    bootstrap.unlink(missing_ok=True)
    member = api(port, 'admin/members', admin, dict(username='reader'), 201)
    return admin, activate(dict(username='reader', password=member['initial_password']))


def settings(port, admin, member, static, rules):
    sites = 'deployments/deployment/sites'
    for token, status in ((None, 401), (member, 403), (static, 403)):
        api(port, 'proxy', token, expected=status)
        api(port, sites, token, expected=status)
    result = api(port, 'proxy', admin)
    check(result['enabled'] is True and result['acme'] is False, 'unexpected proxy mode')
    rows = result['items']
    tls, = (row for row in rows if row['hostname'] == TLS)
    expected_sites = dict(deployment_id='deployment', run_id='run', server_id=tls['server_id'], revision='a'*40,
                          items=[dict(hostname=TLS, expires=tls['expires'])])
    check(api(port, sites, admin) == expected_sites, 'incorrect deployment HTTPS sites or extra fields')
    check(sorted(row['hostname'] for row in rows) == sorted(SITES), 'incorrect route set')
    for row in rows:
        check(row['active'] is True and row['current'] is True, 'inactive approved route')
        lists = rules.get(row['hostname'], {})
        expected = {key: len(lists.get(key, [])) for key in ('allow', 'deny')}
        check(row['access'] == expected and all(type(n) is int for n in row['access'].values()), 'wrong access counts')


def forged(ip):
    return {'X-Forwarded-For': ip, 'Forwarded': 'for=' + ip, 'X-Real-IP': ip}


class Peer(paramiko.ServerInterface):
    def __init__(self, stack, listener, host_key, client_key, target, port):
        self.stack, self.listener, self.host_key, self.client_key = stack, listener, host_key, client_key
        self.target, self.port = target, port
        self.transport = None
        self.channels = 0
        self.responses = 0
        self.rejections = 0

    def get_allowed_auths(self, username):
        return 'publickey'

    def check_auth_publickey(self, username, key):
        return paramiko.AUTH_SUCCESSFUL if username == 'deploy' and key == self.client_key else paramiko.AUTH_FAILED

    def check_channel_direct_tcpip_request(self, chanid, origin, destination):
        self.channels += 1
        if destination == (LOCAL, self.target):
            return paramiko.OPEN_SUCCEEDED
        return paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED

    def quiet(self):
        # No accept loop: even a short-lived SSH connection remains queued. On a
        # reused SSH connection count channel opens, including rejected attempts.
        check(not select.select([self.listener], [], [], .1)[0], 'unexpected upstream TCP connection')
        check(self.channels == self.responses, 'unexpected upstream channel')

    def denied(self, host, headers=None):
        status, cache, body = request(self.port, '/healthz', {'Host': host, **(headers or {})})
        check(status == 403 and cache == 'no-store', f'expected non-cacheable 403, got {status}')
        check(not any(addr in body.lower() for addr in NETWORK_MARKERS), '403 disclosed network')
        self.quiet()
        self.rejections += 1

    def close(self):
        self.transport.close()
        if self.transport.ident is not None:
            self.transport.join(timeout=5)
            check(not self.transport.is_alive(), 'SSH thread still running')

    def allowed(self, host, headers=None, tls=None):
        # Keep the SSH exchange on the test thread so failures propagate directly.
        # The peer serves HTTP inside the channel; it never dials the destination.
        path = '/healthz'
        with ThreadPoolExecutor(1) as pool:
            future = (pool.submit(secure, *tls) if tls else
                      pool.submit(request, self.port, path, {'Host': host, **(headers or {})}))
            if self.transport is None:
                client, _ = self.listener.accept()
                self.stack.enter_context(client)
                self.transport = paramiko.Transport(client)
                self.stack.callback(self.close)
                self.transport.add_server_key(self.host_key)
                handshake = threading.Event()
                self.transport.start_server(event=handshake, server=self)
                check(handshake.wait(5) and self.transport.is_active(), 'SSH handshake failed')
            channel = self.transport.accept(6)
            check(channel is not None, 'missing upstream channel')
            channel.settimeout(5)
            with channel, channel.makefile('rb') as stream:
                check(stream.readline(1024) == f'GET {path} HTTP/1.1\r\n'.encode(), 'wrong upstream request')
                fields = parse_headers(stream)
                check(fields.get_all('Host') == [host] and fields.get_all('X-Forwarded-Host') == [host], 'wrong host')
                check(fields.get_all('X-Forwarded-Proto') == ['https' if tls else 'http'], 'wrong protocol')
                check(fields.get_all('X-Forwarded-For') == ['::1' if tls else LOCAL]
                      and 'Forwarded' not in fields and 'X-Real-IP' not in fields,
                      'forged client identity forwarded')
                body = secrets.token_hex(24).encode()
                channel.sendall(f'HTTP/1.1 200 OK\r\nContent-Length: {len(body)}\r\nConnection: close\r\n\r\n'.encode() + body)
            status, _, payload = future.result(timeout=12)
            check(status == 200 and payload == body, f'expected upstream 200, got {status}')
            self.responses += 1
            self.quiet()


def main():
    signal.signal(signal.SIGTERM, interrupted)
    logging.getLogger('paramiko').addHandler(logging.NullHandler())
    with tempfile.TemporaryDirectory(prefix='jewel-proxy-access-') as tmp, socket.socket() as listener:
        directory = Path(tmp).resolve()
        config = directory / 'jewel.toml'
        master, static = secrets.token_bytes(32), secrets.token_hex(32)
        env = {k: v for k, v in os.environ.items() if k.upper() in {'PATH', 'SYSTEMROOT', 'WINDIR', 'PATHEXT', 'COMSPEC'}}
        env.update(JEWEL_CONFIG=str(config), JEWEL_DATA_DIR=str(directory), JEWEL_API_TOKEN=static,
                   JEWEL_MASTER_KEY=base64.b64encode(master).decode(), HOME=tmp, USERPROFILE=tmp, TEMP=tmp, TMP=tmp, TMPDIR=tmp)
        options = dict(env=env, cwd=directory, stdin=subprocess.DEVNULL)
        listener.bind((LOCAL, 0))
        listener.listen(4)
        listener.settimeout(6)
        ssh_port = listener.getsockname()[1]
        addresses = ports()
        api_port, proxy_port, tls_port = addresses
        target = next(port for port in range(8080, 8090) if port not in (*addresses, ssh_port))
        host_key = keypair()[1]
        private, client_key = keypair()
        configure(config, addresses, INITIAL)
        subprocess.run([JEWEL, 'migrate'], **options, capture_output=True, check=True, timeout=30)
        context = seed(directory, ssh_port, target, host_key, private, master)

        with serving(options, api_port), ExitStack() as stack:
            admin, member = sessions(directory, api_port)
            settings(api_port, admin, member, static, INITIAL)
            peer = Peer(stack, listener, host_key, client_key, target, proxy_port)
            status, cache, _ = secure(tls_port, context)
            check(status == 403 and cache == 'no-store', 'expected IPv6 TLS rejection')
            peer.quiet()
            peer.rejections += 1
            peer.denied(A)
            peer.denied(f'{A.upper()}.:{proxy_port}', forged('127.55.1.2'))
            peer.denied(B)
            for key, value in forged('192.0.2.42').items():
                peer.denied(B, {key: value})
            peer.allowed(CHILD)
            peer.denied(B, forged('192.0.2.42'))
            peer.allowed(D, forged('192.0.2.42'))
            configure(config, addresses, REVISED)
            peer.denied(A)
            settings(api_port, admin, member, static, INITIAL)
            traffic = {r['hostname']: r['traffic'] for r in api(api_port, 'proxy', admin)['items']}
            check(sum(t['requests'] for t in traffic.values()) == peer.responses + peer.rejections
                  and traffic[TLS]['requests'] == 1 and not any(t['errors_5xx'] for t in traffic.values()),
                  'incorrect traffic counters')
            responses, rejections = peer.responses, peer.rejections

        configure(config, addresses, {A: dict(allow=['192.0.2.0/33'])})
        bad = subprocess.run([JEWEL, 'serve'], **options, capture_output=True, timeout=8)
        check(bad.returncode == 1 and b'cidr' in bad.stderr.lower(), 'missing invalid CIDR diagnostic')
        check(b'192.0.2.0' not in bad.stdout + bad.stderr, 'invalid CIDR disclosed')
        configure(config, addresses, REVISED)
        with serving(options, api_port), ExitStack() as stack:
            settings(api_port, admin, member, static, REVISED)
            peer = Peer(stack, listener, host_key, client_key, target, proxy_port)
            peer.denied(CHILD, forged('192.0.2.42'))
            peer.allowed(A, forged('192.0.2.42'))
            peer.allowed(B)
            peer.allowed(TLS, tls=(tls_port, context))
            peer.denied(CHILD)
            # A generation change invalidates the previous link. Check both the
            # empty list and the new loaded certificate without opening SSH.
            path = 'deployments/deployment/sites'
            initial = api(api_port, path, admin)
            for action in ('disable', 'enable'):
                tls, = (row for row in api(api_port, 'proxy', admin)['items'] if row['hostname'] == TLS)
                api(api_port, 'proxy/'+TLS, admin, dict(action=action, generation=tls['generation']))
                expected = initial if action == 'enable' else dict(initial, items=[])
                check(api(api_port, path, admin) == expected, 'stale TLS site after route change')
                peer.quiet()
            responses += peer.responses
            rejections += peer.rejections
    print('Proxy access: deny precedence, allow mismatch, forged headers, exact hosts, restart, private counts and roles OK')
    print('Deployment sites: exact TLS target, no HTTP sites, disable, re-enable and no extra SSH traffic OK')
    print(f'IPv4 HTTP, IPv6 HTTPS with HSTS: {responses} verified 200s; {rejections} non-cacheable 403s without SSH contact')


if __name__ == '__main__':
    try:
        main()
    except Exception as exc:
        # Never echo child logs, paths, response bodies, keys or credentials.
        lines = [str(f.lineno) for f in traceback.extract_tb(exc.__traceback__) if f.filename == __file__]
        label = str(exc) if isinstance(exc, Failure) else type(exc).__name__
        sys.exit(f'Proxy access failed: {label} (script lines {", ".join(lines)})')
