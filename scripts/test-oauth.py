# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline OAuth integration. Only the disposable Jewel process trusts this fixture CA."""
import base64
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import socket
import sqlite3
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import traceback
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError, URLError
from urllib.parse import parse_qsl, urlsplit
from urllib.request import Request, urlopen


ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')) / 'debug'
JEWEL = os.environ.get('JEWEL_TEST_BINARY', BIN / ('jewel-server.exe' if os.name == 'nt' else 'jewel-server'))
SECRET, STATIC, ACCESS = (secrets.token_hex(24) for _ in range(3))


def report_failure(kind, error, trace):
    # Shared by the browser and Git integration scripts. Keep response bodies,
    # browser arguments and fixture credentials out of public CI annotations.
    frames = [f for f in traceback.extract_tb(trace) if Path(f.filename).resolve().parent == ROOT / 'scripts']
    if frames:
        frame = frames[-1]
        print(f'::error file=scripts/{Path(frame.filename).name},line={frame.lineno}::'
              f'{kind.__name__} in {frame.name} (lines {", ".join(str(f.lineno) for f in frames)})', file=sys.stderr)
    sys.__excepthook__(kind, error, trace)


if os.getenv('GITHUB_ACTIONS') == 'true':
    sys.excepthook = report_failure


def authorize(url, account=31, login='writer', history=None):
    parts = urlsplit(url)
    provider = {'github.com': 'github', 'gitee.com': 'gitee'}[parts.hostname]
    assert parts.scheme == 'https' and parts.path == ('/login/oauth/authorize' if provider == 'github' else '/oauth/authorize')
    params = dict(parse_qsl(parts.query))
    assert params['response_type'] == 'code' and params['client_id'] == 'demo-' + provider
    scope = 'read:user user:email' if provider == 'github' else 'user_info'
    if history is not None:
        scope = 'repo read:org' if provider == 'github' else 'user_info projects groups' + (' pull_requests issues notes' if history else '')
    assert params['scope'] == scope
    assert params['code_challenge_method'] == 'S256' and len(params['state']) >= 32
    assert params['redirect_uri'] == base + f'/oauth/{provider}/callback'
    code = secrets.token_urlsafe(24)
    Provider.codes[code] = (params, account, login)
    return dict(code=code, state=params['state'], provider=provider)


class Provider(BaseHTTPRequestHandler):
    codes = {}
    accounts = {}
    grants = {}
    refreshes = {}
    refreshed = 0
    refresh_account = None
    override_scope = False
    expires_in = 3600
    on_refresh = None

    def log_message(self, *args):
        pass

    def do_CONNECT(self):
        # No forwarding: terminate each local TLS connection inside the fixture.
        assert self.path in ('github.com:443', 'api.github.com:443', 'gitee.com:443')
        self.send_response_only(200)
        self.end_headers()
        with self.server.tls.wrap_socket(self.connection, server_side=True) as stream:
            type(self)(stream, self.client_address, self.server)

    def reply(self, value, status=200):
        body = json.dumps(value).encode()
        self.send_response(status)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        params = dict(parse_qsl(self.rfile.read(int(self.headers['Content-Length'])).decode()))
        assert self.headers['User-Agent'].startswith('Jewel/') and ACCESS not in self.path
        if params['grant_type'] == 'refresh_token':
            assert self.headers['Host'] == 'gitee.com' and self.path == '/oauth/token'
            assert params['client_id'] == 'demo-gitee' and params['client_secret'] == SECRET
            old = self.refreshes.pop(params['refresh_token'])
            provider, account, login = self.accounts.pop(old)
            scope = self.grants.pop(old)
            Provider.refreshed += 1
            callback, Provider.on_refresh = Provider.on_refresh, None
            if callback:
                callback()
            return self.issue(provider, self.refresh_account or account, login, scope)
        original, account, login = self.codes.pop(params['code'])
        assert params['client_id'] == original['client_id'] and params['client_secret'] == SECRET
        assert params['grant_type'] == 'authorization_code' and params['redirect_uri'] == original['redirect_uri']
        provider = params['client_id'][5:]
        assert self.headers['Host'] == provider + '.com'
        assert self.path == ('/oauth/token' if provider == 'gitee' else '/login/oauth/access_token')
        challenge = hashlib.sha256(params['code_verifier'].encode()).digest()
        assert base64.urlsafe_b64encode(challenge).decode().rstrip('=') == original['code_challenge']
        self.issue(provider, account, login, original['scope'])

    def issue(self, provider, account, login, scope):
        token = ACCESS + secrets.token_hex(8)
        bearer = 'Bearer ' + token
        self.accounts[bearer] = (provider, account, login)
        payload = dict(access_token=token, token_type='bearer', scope=scope.replace(' ', ',') if provider == 'github' else scope)
        if self.override_scope is not False:
            payload['scope'] = self.override_scope
        if 'repo' in scope or 'projects' in scope:
            self.grants[bearer] = scope
            if provider == 'gitee':
                refresh = ACCESS + secrets.token_hex(16)
                self.refreshes[refresh] = bearer
                payload.update(refresh_token=refresh, expires_in=self.expires_in)
        self.reply(payload)

    def do_GET(self):
        assert self.headers['User-Agent'].startswith('Jewel/')
        provider, account, login = self.accounts[self.headers['Authorization']]
        assert self.headers['Host'] == ('api.github.com' if provider == 'github' else 'gitee.com')
        if self.path == '/user/emails?per_page=100' and provider == 'github':
            return self.reply([dict(email='Writer@Example.org', verified=True),
                               dict(email='unverified@example.org', verified=False)])
        assert self.path == ('/user' if provider == 'github' else '/api/v5/user')
        self.reply(dict(id=account, login=login, email='unverified@example.org'))


def api(path, data=None, token=None, status=200, *, method=None):
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    req = Request(base + '/api/v1/' + path, None if data is None else json.dumps(data).encode(), headers, method=method)
    try:
        response = urlopen(req, timeout=15)
    except HTTPError as exc:
        response = exc
    with response:
        raw = response.read()
        assert response.status == status, (path, response.status, status)
        if status == 200 and (path in ('git-keys', 'git-tokens', 'admin/agent-git-tokens', 'admin/registries', 'proxy') or
                              path.startswith('admin/registry-pulls') or path == 'servers/worker-readiness' or
                              re.fullmatch(r'servers/[^/]+/probe-history', path) or
                              re.fullmatch(r'runs/[^/]+/release(?:/preview)?', path) or
                              re.fullmatch(r'models/[^/]+/(usage|adaptation-reports|adapt|harness)|runs/[^/]+/(edits|children/diff)/\d+', path)):
            assert response.headers.get('Cache-Control') == 'private, no-store', path
        if status == 201 and re.fullmatch(r'models/[^/]+/tokens', path):
            assert response.headers.get('Cache-Control') == 'private, no-store', path
        if status in (200, 201) and (path.endswith(('/path-approvals', '/models')) or
                                     re.fullmatch(r'deployments(?:/[^/]+/(?:plan|state))?', path) or
                                     re.fullmatch(r'runs/[^/]+/checkpoints(?:/[^/]+)?', path) or
                                     re.fullmatch(r'pull-requests(?:/[^/]+(?:/(?:reviews|merge|merge-pool|diff|history|team-approval))?)?', path)):
            assert response.headers.get('Cache-Control') == 'private, no-store', path
        if path.startswith('auth/') or path.partition('?')[0] in ('admin/audit/search', 'admin/usage'):
            assert 'no-store' in response.headers['Cache-Control']
            assert response.headers['X-Frame-Options'] == 'DENY'
            assert response.headers['X-Content-Type-Options'] == 'nosniff'
            assert not response.headers.get('Set-Cookie')
        if status == 429:
            assert 1 <= int(response.headers['Retry-After']) <= 60
        assert SECRET.encode() not in raw and ACCESS.encode() not in raw
        if path.startswith(('oauth/', 'admin/oauth', 'external-identities')) and status == 200:
            assert response.headers['Cache-Control'] == 'private, no-store'
        if path.startswith(('import-jobs', 'import-authorizations')) and status < 300:
            assert response.headers['Cache-Control'] == 'private, no-store'
        value = json.loads(raw) if raw and response.headers.get_content_type() == 'application/json' else None
        if status >= 400:
            assert response.headers['Cache-Control'] == 'private, no-store'
            assert isinstance(value, dict) and re.fullmatch('[a-z][a-z0-9_]{0,95}', value['code'])
            assert all(isinstance(value[key], str) and value[key] for key in ('error', 'message'))
            assert value['details'] == dict(http_status=status)
            if value['code'] == 'authentication_required':
                assert status == 401 and response.headers['WWW-Authenticate'] == 'Bearer'
            if status == 405:
                assert response.headers['Allow']
        return value


def begin(provider, session=None, **account):
    start = api('oauth/start', dict(provider=provider, intent='link' if session else 'login'), session)
    return dict(browser=start['browser'], **authorize(start['url'], **account))


def configure(provider, admin):
    current = next(c for c in api('admin/oauth', token=admin)['items'] if c['provider'] == provider)
    return api('admin/oauth/' + provider, dict(expected_revision=current['revision'], enabled=True,
                                               client_id='demo-' + provider, client_secret=SECRET), admin)


def exercise(directory, admin):
    assert api('oauth/providers')['items'] == []
    api('admin/oauth', token=STATIC, status=403)
    api('external-identities', {}, admin, 405)
    api('oauth/start', dict(provider='github', intent='login'), status=404)
    api('oauth/start', dict(provider='github', intent='link'), STATIC, 403)
    for provider in ('github', 'gitee'):
        configure(provider, admin)
        assert provider in api('oauth/providers')['items']
        assert any(c['client_id'] == 'demo-' + provider for c in api('admin/oauth', token=admin)['items'])
        api('oauth/finish', begin(provider), status=403)
        link = begin(provider, admin)
        api('oauth/finish', dict(link, browser='wrong-tab'), admin, 400)
        api('oauth/finish', dict(link, state='expired'), admin, 400)
        api('oauth/finish', link, status=400)
        assert api('oauth/finish', link, admin)['token'] is None
        api('oauth/finish', link, admin, 400)
        api('oauth/finish', begin(provider, account=99), status=403)
        api('oauth/finish', begin(provider, admin, account=99), admin, 409)
        session = api('oauth/finish', begin(provider, login='renamed'))['token']
        assert api('auth/me', token=session)['identity']['user']['username'] == 'admin'
        assert api('external-identities', token=session)['items'][0]['login'] == 'renamed'
        with sqlite3.connect(directory / 'jewel.db') as db:
            aliases = {row[0] for row in db.execute('SELECT email FROM contributor_aliases')}
            assert aliases == ({'writer@example.org', '31+renamed@users.noreply.github.com',
                                'renamed@users.noreply.github.com'} if provider == 'github' else set())
        db.close()
        pending = begin(provider)
        updated = configure(provider, admin)
        api('oauth/finish', pending, status=409)
        pending = begin(provider, admin)
        link, = api('external-identities', token=admin)['items']
        api('external-identities/' + provider + '/unlink', dict(expected_revision=link['revision']), admin)
        api('oauth/finish', pending, admin, 409)
        assert pending['code'] in Provider.codes  # rejected before contacting the provider
        assert api('external-identities', token=admin)['items'] == []
        api('oauth/finish', begin(provider), status=403)
        api('admin/oauth/' + provider, dict(enabled=False, expected_revision=updated['revision']), admin)
        assert api('oauth/providers')['items'] == []
        print(provider, 'OAuth TLS, PKCE, session binding, stable ID, aliases, disabled signup, rotation and unlink OK')


def browser_port():
    # Some Windows dynamic ranges start at 1024 and include blocked browser
    # ports (e.g. 4045). Hold rejected sockets so the OS picks a new one.
    blocked = {1719, 1720, 1723, 2049, 3659, 4045, 5060, 5061, 6000, 6566, *range(6665, 6670), 6697, 10080}
    with ExitStack() as stack:
        for _ in range(24):
            sock = stack.enter_context(socket.socket())
            sock.bind(('127.0.0.1', 0))
            port = sock.getsockname()[1]
            if port >= 1024 and port not in blocked:
                return port
    raise RuntimeError('No browser-compatible loopback port')


@contextmanager
def instance(handler=Provider, *, git_host_key=None, extra_secrets=(), config_text=''):
    global base
    with tempfile.TemporaryDirectory() as temp, ThreadingHTTPServer(('127.0.0.1', 0), handler) as provider:
        directory = Path(temp)
        ca, key, cert = (directory / name for name in ('ca.pem', 'key.pem', 'leaf.pem'))
        def openssl(*args):
            subprocess.run(['openssl', *args], cwd=directory, check=True, stdin=subprocess.DEVNULL,
                           stderr=subprocess.PIPE, timeout=30)
        openssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1', '-subj', '/CN=Jewel Fixture',
                '-addext', 'basicConstraints=critical,CA:TRUE', '-keyout', 'ca.key', '-out', ca)
        openssl('req', '-new', '-newkey', 'rsa:2048', '-nodes', '-subj', '/CN=github.com', '-keyout', key, '-out', 'csr')
        (directory / 'ext').write_text('subjectAltName=DNS:github.com,DNS:api.github.com,DNS:gitee.com\n')
        openssl('x509', '-req', '-in', 'csr', '-CA', ca, '-CAkey', 'ca.key', '-CAcreateserial', '-days', '1',
                '-extfile', 'ext', '-out', cert)
        provider.tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        provider.tls.load_cert_chain(cert, key)
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        port = browser_port()
        base = f'http://127.0.0.1:{port}'
        config = directory / 'fixture.toml'
        config.write_text(config_text, encoding='utf8')
        env = {k: v for k, v in os.environ.items() if not k.startswith('JEWEL_')}
        env.update(JEWEL_CONFIG=str(config), JEWEL_MASTER_KEY=base64.b64encode(secrets.token_bytes(32)).decode(),
                   JEWEL_PUBLIC_BASE_URL=base, JEWEL_HTTP_HOST='127.0.0.1', JEWEL_HTTP_PORT=str(port),
                   JEWEL_FORGE_CA=str(ca), JEWEL_FORGE_PROXY=f'127.0.0.1:{provider.server_port}',
                   JEWEL_DATA_DIR=temp, JEWEL_API_TOKEN=STATIC, JEWEL_PROXY_ENABLED='0')
        if git_host_key is not None:
            env.update(JEWEL_GIT_SSH_BIND='127.0.0.1:0', JEWEL_GIT_SSH_HOST_KEY=str(git_host_key))
        with (directory / 'server.log').open('wb') as log:
            server = None
            def restart():
                nonlocal server
                if server is not None:
                    server.kill()
                    server.wait(timeout=10)
                server = subprocess.Popen([JEWEL, 'serve'], env=env, stdout=log, stderr=log)
                for _ in range(200):
                    try:
                        with urlopen(base + '/readyz', timeout=1):
                            break
                    except URLError:
                        assert server.poll() is None
                        time.sleep(.05)
                else:
                    raise TimeoutError('Jewel did not start')
            try:
                restart()
                handler.restart = staticmethod(restart)
                def restore_fresh():
                    # Exercise an offline snapshot into another empty data directory.
                    # Keep the CA, listener, configuration and key in this fixture.
                    nonlocal server
                    server.terminate()
                    server.wait(timeout=10)
                    server = None
                    snapshot = directory / 'offline-snapshot'
                    fresh = directory / 'restored-data'
                    subprocess.run([JEWEL, 'backup', '--output', snapshot], env=env, capture_output=True,
                                   timeout=30, check=True)
                    env['JEWEL_DATA_DIR'] = str(fresh)
                    subprocess.run([JEWEL, 'restore', '--input', snapshot], env=env, capture_output=True,
                                   timeout=30, check=True)
                    restart()
                    return fresh
                handler.restore_fresh = staticmethod(restore_fresh)
                def seal_server_key(server_id, private):
                    from nacl.bindings import crypto_aead_xchacha20poly1305_ietf_encrypt
                    nonce = secrets.token_bytes(24)
                    return nonce + crypto_aead_xchacha20poly1305_ietf_encrypt(
                        private, f'server-key:{server_id}'.encode(), nonce, base64.b64decode(env['JEWEL_MASTER_KEY']))
                handler.seal_server_key = staticmethod(seal_server_key)
                handler.doctor = staticmethod(lambda: subprocess.run(
                    [JEWEL, 'doctor'], env=env, capture_output=True, timeout=15))
                credentials = dict(line.split('=', 1) for line in (directory / 'bootstrap-admin.txt').read_text().splitlines())
                admin = api('auth/login', credentials)['token']
                api('oauth/start', dict(provider='github', intent='link'), admin, 403)
                password = secrets.token_hex(24)
                api('auth/change-password', dict(username='admin', password=password), admin)
                yield directory, admin, password
            finally:
                if server:
                    server.terminate()
                    server.wait(timeout=10)
                provider.shutdown()
        for path in (directory / 'server.log', *directory.glob('jewel.db*')):
            data = path.read_bytes()
            assert not any(v.encode() in data for v in (SECRET, ACCESS, admin, password, *extra_secrets)), path.name
        print('No fixture OAuth secrets in SQLite, WAL or server output')


def check_session_controls(admin):
    api('auth/logout', {}, STATIC, 403)
    for site in ('same-site', 'cross-site'):
        request = Request(base + '/api/v1/auth/logout', b'',
                          {'Authorization': 'Bearer ' + admin, 'Sec-Fetch-Site': site})
        try:
            with urlopen(request, timeout=5):
                raise AssertionError('Unexpected cross-origin write')
        except HTTPError as denied:
            assert denied.code == 403 and json.load(denied)['error'] == 'cross_origin_write'
    assert api('auth/me', token=admin)['identity']['is_superadmin']
    initial = api('admin/members', dict(username='fixture'), admin, 201)['initial_password']
    account = dict(username='fixture', password=initial)
    session = api('auth/login', account)['token']
    api('auth/logout', {}, session, 204)
    api('auth/me', token=session, status=401)
    # Exercise the window on a disposable local account, with a single fixed invalid input.
    rejected = dict(username='fixture', password='incorrect')
    for _ in range(5):
        assert api('auth/login', rejected, status=401)['error'] == 'invalid credentials'
    assert api('auth/login', account, status=429)['error'] == 'login_rate_limited'
    print('Cross-origin write policy, initial sign-out, login cooldown and no-store headers OK')


def check_shell_cache(admin):
    with urlopen(Request(base + '/', headers={'Accept-Encoding': 'gzip'}), timeout=5) as first:
        tag = first.headers['ETag']
        assert tag and first.headers['Content-Encoding'] == 'gzip' and first.read()
        assert 'no-cache' in first.headers['Cache-Control']
    conditional = {'If-None-Match': '"older", ' + tag, 'Accept-Encoding': 'gzip'}
    try:
        urlopen(Request(base + '/', headers=conditional), timeout=5)
        raise AssertionError('A matching shell should not be downloaded again')
    except HTTPError as cached:
        assert cached.code == 304 and cached.headers['ETag'] == tag and not cached.read()
    with urlopen(Request(base + '/', headers={'If-None-Match': '"older"'}), timeout=5) as changed:
        assert changed.status == 200 and b'jewelBootstrap' in changed.read()
    for path in ['/oauth/github/callback?code=fixture', '/api/v1/bootstrap']:
        request = Request(base + path, headers={**conditional, 'Authorization': 'Bearer ' + admin})
        with urlopen(request, timeout=5) as response:
            assert response.status == 200 and 'no-store' in response.headers['Cache-Control']
            assert 'ETag' not in response.headers
    print('HTML revalidation, version changes and non-cacheable OAuth/dashboard data OK')


def check_service_log(directory):
    marker = secrets.token_hex(24)
    headers = {'X-Request-ID': marker, 'Authorization': 'Bearer ' + marker}
    with urlopen(Request(base + '/oauth/github/callback?code=' + marker, headers=headers), timeout=5) as response:
        callback = response.headers['X-Request-ID']
    try:
        urlopen(Request(base + '/api/v1/runs/' + marker, headers=headers), timeout=5)
        raise AssertionError('expected authentication failure')
    except HTTPError as denied:
        assert denied.code == 401
        failed = denied.headers['X-Request-ID']
    assert callback and failed and callback != failed
    output = (directory / 'server.log').read_text(encoding='utf8')
    assert marker not in output and STATIC not in output
    records = [json.loads(line) for line in output.splitlines()]
    requests = {r['request_id']: r for r in records if r['message'] == 'HTTP response'}
    assert requests[callback]['route'] == 'fallback' and requests[callback]['status'] == 200
    assert requests[failed]['route'] == '/api/v1/runs/{id}' and requests[failed]['status'] == 401
    assert requests[failed]['method'] == 'GET' and requests[failed]['elapsed_us'] >= 0
    assert any(r['route'] == '/api/v1/auth/login' and r['method'] == 'POST' for r in requests.values())
    print('Structured logs correlate authentication failures without URL parameters, headers or bodies OK')


if __name__ == '__main__':
    with instance() as (directory, admin, _):
        check_shell_cache(admin)
        exercise(directory, admin)
        check_session_controls(admin)
        check_service_log(directory)
