# SPDX-License-Identifier: GPL-3.0-or-later
"""Linux: python3 scripts/test-registry-pull.py [jewel-node or extracted package directory].

JEWEL_NODE_BIN may also select an already built standalone node. Only the
Engine is simulated; every RPC has a fresh process and the same temporary HOME.
"""
import base64
from http.server import BaseHTTPRequestHandler
import json
import os
from pathlib import Path
import re
import secrets
import socketserver
import subprocess
import sys
import tempfile
import threading
from urllib.parse import parse_qs, unquote, urlsplit
from uuid import uuid4


if not sys.platform.startswith('linux') or not __debug__:
    raise SystemExit('Use Linux Python with assertions enabled')


REPOSITORY = 'ghcr.io/acme/site'
DIGEST = 'sha256:' + 'ab' * 32
OTHER = 'sha256:' + 'cd' * 32
IMAGE = 'sha256:' + 'ef' * 32  # Image configuration ID, not the manifest digest.
REFERENCE = REPOSITORY + '@' + DIGEST
SERVER = str(uuid4())
USERNAME = 'pull-' + secrets.token_hex(12)
SECRET = 'test-' + secrets.token_hex(24)
CREDENTIALS = dict(username=USERNAME, secret=SECRET)
SENSITIVE = {USERNAME.encode(), SECRET.encode()}
for value in (USERNAME, SECRET, USERNAME + ':' + SECRET):
    SENSITIVE.add(base64.b64encode(value.encode()).rstrip(b'='))


def check_clean(data, source):
    assert not any(marker in data for marker in SENSITIVE), f'Credential leaked in {source}'


def scan(home):
    for path in home.rglob('*'):
        check_clean(os.fsencode(path.name), 'state filename')
        if path.is_symlink():
            check_clean(os.fsencode(os.readlink(path)), 'link target')
        elif path.is_file():
            check_clean(path.read_bytes(), 'persistent state')


def line(**fields):
    return json.dumps(fields, separators=(',', ':')).encode() + b'\r\n'


def progress(case):
    # Docker JSONMessage stream: Digest and Status are separate status strings.
    # An up-to-date local image still requires the pull and a separate inspect.
    data = line(status='Pulling from acme/site', id=DIGEST)
    data += line(status='Already exists', progressDetail={}, id='123456789abc')
    if case in ('error', 'embedded error'):
        message = f'denied: {USERNAME} {SECRET}'
        if case == 'error':
            return data + line(errorDetail={'message': message}, error=message)
        # Make the error field itself decisive, even with a valid final status.
        data += line(status='Pulling fs layer', errorDetail={'message': message})
    if case == 'malformed':
        data += b'{broken}\r\n'
    data += line(status='Digest: ' + (OTHER if case == 'wrong digest' else DIGEST))
    if case == 'incomplete':
        return data
    verb = 'Image is up to date' if case == 'cached' else 'Downloaded newer image'
    reference = REPOSITORY + '@' + OTHER if case == 'wrong status' else REFERENCE
    return data + line(status=f'Status: {verb} for {reference}')


class Handler(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'
    timeout = 20

    def log_message(self, *args):
        pass  # Never echo raw request lines, headers or Engine errors.

    def parse_request(self):
        assert super().parse_request(), 'Malformed HTTP request'
        assert self.command in ('GET', 'POST'), 'Unexpected Engine method'
        return True

    def handle_engine(self):
        url = urlsplit(self.path)
        assert not (url.scheme or url.netloc or url.fragment), 'Expected local Engine path'
        path = re.sub(r'^/v[0-9]+\.[0-9]+/', '/', unquote(url.path))
        query = parse_qs(url.query, keep_blank_values=True, strict_parsing=True)
        assert self.headers.get('Content-Length', '0') == '0' and 'Transfer-Encoding' not in self.headers, 'Unexpected body'
        assert 'Authorization' not in self.headers and 'Proxy-Authorization' not in self.headers, 'Unexpected authorization'
        auth = self.headers.get_all('X-Registry-Auth', [])
        if self.command == 'POST':
            assert path == '/images/create' and query in (
                {'fromImage': [REFERENCE]}, {'fromImage': [REPOSITORY], 'tag': [DIGEST]},
            ), 'Pull did not pin the exact repository and digest'
            assert len(auth) == 1, 'Expected exactly one pull authorization'
            token = auth[0].encode()
            SENSITIVE.add(token.rstrip(b'='))
            config = json.loads(base64.b64decode(token, altchars=b'-_', validate=True))
            assert config == dict(username=USERNAME, password=SECRET, serveraddress='ghcr.io'), 'Wrong registry auth'
        else:
            assert not auth, 'Registry auth sent outside pull'
            assert not query, 'Unexpected Engine query'
        check_clean(self.raw_requestline, 'Engine request line')
        for key, value in self.headers.items():
            if key.lower() != 'x-registry-auth':
                check_clean(f'{key}: {value}'.encode(), 'Engine headers')

        case = self.server.case
        if self.command == 'POST':
            self.server.calls.append('pull')
            self.stream(case)
        elif path == '/info':
            self.server.calls.append('info')
            self.reply(SecurityOptions=['name=rootless'], ServerVersion='25.0.0', Containers=0, Images=1)
        else:
            assert path == f'/images/{REFERENCE}/json', 'Inspect must address the pulled reference'
            self.server.calls.append('inspect')
            # Matching the repository and digest in different entries is insufficient.
            digests = ['ghcr.io/acme/other@' + DIGEST, REPOSITORY + '@' + OTHER]
            if case != 'wrong reference':
                digests.append(REFERENCE)
            self.reply(Id=IMAGE[:-1] if case == 'short id' else IMAGE,
                       RepoDigests=None if case == 'missing digests' else digests)

    do_GET = do_POST = handle_engine

    def reply(self, **fields):
        body = json.dumps(fields).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(body)))
        self.send_header('Connection', 'close')
        self.end_headers()
        self.wfile.write(body)

    def stream(self, case):
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Transfer-Encoding', 'chunked')
        self.send_header('Connection', 'close')
        self.end_headers()
        if case == 'interrupt':
            self.server.started.set()
            self.server.finished.wait(35)  # Hold the stream open while other processes query the receipt.
            return
        body = progress(case)
        # HTTP chunks need not coincide with JSON lines. Even a valid final
        # status cannot prove success if the HTTP transfer then breaks off.
        chunks = (body[:13], body[13:])
        wire = b''.join(b'%x\r\n' % len(chunk) + chunk + b'\r\n' for chunk in chunks)
        self.wfile.write(wire if case == 'truncated' else wire + b'0\r\n\r\n')


class Engine(socketserver.ThreadingUnixStreamServer):
    def __init__(self, path):
        super().__init__(str(path), Handler)
        self.calls = []
        self.case = 'info'
        self.started = threading.Event()
        self.finished = threading.Event()

    def handle_error(self, request, client_address):
        # A handler exception must fail the test even for a negative scenario.
        error = sys.exc_info()[1]
        self.calls.append(str(error) if isinstance(error, AssertionError) else type(error).__name__)

    def expect(self, *calls):
        assert self.calls == list(calls), f'{self.case}: expected {calls}, observed {self.calls}'
        self.calls.clear()


def target():
    return dict(operation_id=str(uuid4()), server_id=SERVER, repository=REPOSITORY,
                digest=DIGEST, version='12' * 32)


def request(method, params):
    return json.dumps(dict(id=1, method=method, params=params)).encode() + b'\n'


def exercise(node, home, engine):
    state = home / '.jewel'
    state.mkdir(mode=0o700)
    env = dict(HOME=str(home), TMPDIR=str(home), PATH=str(home / 'empty-bin'),
               JEWEL_NODE_STATE_DIR=str(state), JEWEL_DOCKER_SOCKET=engine.server_address)

    def rpc(method, params, *calls, reject=False):
        child = subprocess.run([node], cwd=home, env=env, input=request(method, params),
                               capture_output=True, timeout=15)
        engine.expect(*calls)
        check_clean(child.stdout, 'RPC output')
        check_clean(child.stderr, 'node stderr')
        scan(home)
        assert child.returncode == 0, f'{engine.case}: {method} exited {child.returncode}'
        reply = json.loads(child.stdout)
        field = 'error' if reject else 'result'
        assert reply.get('id') == 1 and set(reply) == {'id', field}, f'{engine.case}: expected {method} {field}'
        assert isinstance(reply[field], dict)
        if reject:
            assert type(reply[field].get('code')) is int and reply[field]['code'] < 0, 'Expected RPC rejection'
        return reply[field]

    def receipt(identity, outcome, *, pull=False, calls=()):
        method = 'registry.pull' if pull else 'registry.status'
        params = identity | CREDENTIALS if pull else identity
        result = rpc(method, params, *calls)
        expected = dict(identity, state=outcome, image_id=IMAGE if outcome == 'verified' else None)
        assert result == expected, f'{engine.case}: wrong {method} receipt, expected {outcome}'

    info = rpc('node.info', {}, 'info')
    assert type(info.get('registry_pull')) is int and info['registry_pull'] == 1, 'Missing registry_pull:1'
    engine.case = 'invalid request'
    for change in (dict(repository=REPOSITORY + ':latest'), dict(repository=REFERENCE),
                   dict(digest=DIGEST[:-1]), dict(digest='sha256:' + 'AB' * 32),
                   dict(version='A' * 64), dict(operation_id=uuid4().hex), dict(server_id='bad')):
        rpc('registry.pull', target() | CREDENTIALS | change, reject=True)
    rpc('registry.status', target() | CREDENTIALS, reject=True)

    inspected = ('download', 'cached', 'wrong reference', 'missing digests', 'short id')
    for case in (*inspected, 'error', 'embedded error', 'wrong digest', 'wrong status',
                 'malformed', 'incomplete', 'truncated'):
        engine.case = case
        identity = target()
        outcome = 'verified' if case in ('download', 'cached') else 'failed'
        calls = ('pull', 'inspect') if case in inspected else ('pull',)
        receipt(identity, outcome, pull=True, calls=calls)
        receipt(identity, outcome)
        receipt(identity, outcome, pull=True)  # Replayed RPC must never reach Engine.
        if case == 'download':
            for change in (dict(server_id=str(uuid4())), dict(repository='ghcr.io/acme/other'),
                           dict(digest=OTHER), dict(version='34' * 32)):
                rpc('registry.status', identity | change, reject=True)
                rpc('registry.pull', identity | change | CREDENTIALS, reject=True)
            receipt(identity, 'verified')
            # Find the record by the public operation ID, without relying on a
            # private filename or receipt schema. A torn receipt is not a retry.
            operation = identity['operation_id'].encode()
            records = [p for p in state.rglob('*') if not p.is_symlink() and p.is_file() and operation in p.read_bytes()]
            assert len(records) == 1, 'Expected one durable receipt for the operation'
            original = records[0].read_bytes()
            records[0].write_bytes(b'{')
            rpc('registry.status', identity, reject=True)
            rpc('registry.pull', identity | CREDENTIALS, reject=True)
            records[0].write_bytes(original)
            receipt(identity, 'verified')
    print('Registry: digest-only pull, scoped auth, stream failures, inspect evidence and replay OK')

    engine.case = 'status before pull'
    identity = target()
    receipt(identity, 'failed')
    receipt(identity, 'failed', pull=True)
    receipt(identity, 'failed')

    engine.case = 'interrupt'
    identity = target()
    with subprocess.Popen([node], cwd=home, env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            child.stdin.write(request('registry.pull', identity | CREDENTIALS))
            child.stdin.flush()
            assert engine.started.wait(10), 'Pull never reached Engine'
            engine.expect('pull')
            for name in ('cmdline', 'environ'):
                check_clean(Path(f'/proc/{child.pid}/{name}').read_bytes(), name)
            receipt(identity, 'pending')
            receipt(identity, 'pending', pull=True)
            assert child.poll() is None
        finally:
            child.kill()
            engine.finished.set()
            stdout, stderr = child.communicate(timeout=5)
        check_clean(stdout + stderr, 'interrupted node')
        assert not stdout, 'Pull replied before stream completion'
    receipt(identity, 'failed')
    receipt(identity, 'failed', pull=True)
    print('Registry: missing intent sealed, pending executor killed, durable failure and no resend or credential leaks OK')


def find_node():
    if len(sys.argv) > 2:
        raise SystemExit(__doc__)
    selected = sys.argv[1] if len(sys.argv) == 2 else os.environ.get('JEWEL_NODE_BIN')
    if selected:
        path = Path(selected).resolve()
        return path / 'jewel-node' if path.is_dir() else path
    target_dir = Path(os.environ.get('CARGO_TARGET_DIR', Path(__file__).resolve().parents[1] / 'target'))
    for folder in (target_dir / 'debug', target_dir / 'release', Path.home() / '.jewel/bin'):
        path = folder / 'jewel-node'
        if path.is_file():
            return path.resolve()
    raise SystemExit('Set JEWEL_NODE_BIN to an existing Linux jewel-node binary')


if __name__ == '__main__':
    node = find_node()
    with node.open('rb') as binary:
        assert binary.read(4) == b'\x7fELF', 'Expected a standalone Linux jewel-node executable'
    with tempfile.TemporaryDirectory(prefix='jewel-g2-') as tmp, Engine(Path(tmp) / 'engine.sock') as engine:
        thread = threading.Thread(target=engine.serve_forever, args=(0.05,), daemon=True)
        thread.start()
        try:
            exercise(node, Path(tmp), engine)
        finally:
            engine.finished.set()
            engine.shutdown()
            thread.join()
        engine.expect()
