# SPDX-License-Identifier: GPL-3.0-or-later
"""Validate the demo release via real Pebble, rustls and the enrolled deployment host."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from demo_endpoint import verify
from remote_contract import PROXY, RemoteContract


def compose(*args, data=None):
    return subprocess.check_output(['docker', 'compose', *args], input=data, timeout=40).decode().strip()


def jewel(*args, data=None):
    return compose('exec', '-T', 'jewel', *args, data=data)


def main(base, deployment):
    session = sys.stdin.readline().strip()
    contract = RemoteContract(base, session)

    def api(path='/proxy', body=None, expected=200, token=session):
        req = Request(base + '/api/v1' + path, json.dumps(body).encode() if body is not None else None,
                      {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        if path == '/proxy':
            operation = 'proxy-settings' if body is None else 'approve-proxy'
        elif path.endswith('/probe'):
            operation = 'probe'
        else:
            operation = 'expose' if path.endswith('/expose') else 'change-proxy'
        try:
            with urlopen(req, timeout=10) as response:
                assert response.status == expected, (path, response.status)
                result = json.load(response)
                if not path.endswith('/probe'):
                    assert response.headers['Cache-Control'] == 'private, no-store'
                    contract.check(operation, body, response.status, result)
                    if body is not None:
                        assert result == {'ok': True}
                return result
        except HTTPError as exc:
            if exc.code == 429 and path.endswith('/probe'):
                exc.close()
                return None
            with exc:
                assert exc.code == expected, (path, exc.code)
                contract.check(operation, body, exc.code, json.load(exc))

    def http(host):
        return jewel('curl', '-sS', '--max-time', '8', '-w', '%{http_code}', '-H', 'Host: ' + host,
                     'http://127.0.0.1:5002/healthz')

    def https(path, *args):
        return jewel('curl', '-fsS', '--max-time', '10', '--cacert', '/data/demo-root.pem',
                     '--connect-to', 'app.test:443:127.0.0.1:8443', *args, 'https://app.test' + path)

    def route(host):
        return next(item for item in api()['items'] if item['hostname'] == host)

    def totals():
        with urlopen(base + '/metrics', timeout=5) as response:
            text = response.read().decode()
        assert 'app.test' not in text and deployment not in text
        counters = dict(line.split() for line in text.splitlines() if line.startswith('jewel_proxy_'))
        return int(counters['jewel_proxy_requests_total']), int(counters['jewel_proxy_5xx_total'])

    def change(host, action):
        api('/proxy/' + host, dict(generation=route(host)['generation'], action=action))

    assert http('app.test') == '404'
    assert totals() == (0, 0)
    settings = api()
    assert settings['enabled'] and settings['acme'] and settings['hsts_seconds'] == 300
    assert settings['global_rps'] == 4000 and settings['domain_rps'] == 2000
    entries = api('/deployments/' + deployment + '/expose')['items']
    assert entries[0] == dict(host='app.test', port=8080, tls=True), entries
    post = dict(hostname='app.test', deployment_id=deployment, port=8080, source='acme-http01')
    api(body=post, token=os.environ['JEWEL_API_TOKEN'], expected=403)
    for fields in [dict(hostname='outside.test'), dict(hostname='other.app.test'), dict(port=3000),
                   dict(port=9000), dict(source='none'), dict(deployment_id='missing')]:
        api(body={**post, **fields}, expected=403)
    api(body={**post, 'hostname': 'аpp.test'}, expected=400)
    api(body={**post, 'hostname': 'wrong.app.test', 'source': 'none'}, expected=409)
    api(body={**post, 'source': 'custom', 'chain': 'invalid', 'private_key': 'invalid'}, expected=400)
    jewel('sh', '-ec', 'curl -fsS --cacert /data/pebble.minica.pem https://pebble:15000/roots/0 > /data/demo-root.pem')
    api(body=post)
    api(body={**post, 'hostname': 'App.TEST.'}, expected=409)
    for _ in range(90):
        item = route('app.test')
        assert not item['last_error'], item
        if item['active']:
            break
        time.sleep(1)
    assert item['active'] and item['expires'] > time.time() and 'certificate' not in item, item
    assert http('app.test') == '308'
    health = dict(status='ok', version=1)
    assert json.loads(https('/healthz', '--http1.1')) == health
    assert https('/healthz', '--http2', '-o', '/dev/null', '-w',
                 '%{http_version}:%header{strict-transport-security}') == '2:max-age=300'
    assert https('/events') == 'data: ready'
    headers = json.loads(https('/headers', '-H', 'X-Forwarded-For: forged', '-H', 'X-Forwarded-Proto: http'))
    assert headers == {'x-forwarded-for': '127.0.0.1', 'x-forwarded-proto': 'https', 'x-forwarded-host': 'app.test'}, headers
    assert jewel('curl', '-sS', '--cacert', '/data/demo-root.pem', '-w', '%{http_code}', '--data-binary', '@-',
                 'https://app.test:8443/healthz', data=b'x' * 2097153) == '413'
    api(body={**post, 'hostname': 'plain.app.test', 'source': 'none'})
    assert json.loads(http('plain.app.test')[:-3]) == health
    # Keep TLS requests in flight while a second hostname changes on the same backend.
    root = jewel('cat', '/data/demo-root.pem')
    load = '''
import http.client, ssl, sys, json
ctx = ssl.create_default_context(cadata=sys.argv[1])
client = http.client.HTTPSConnection('app.test', 8443, context=ctx, timeout=5)
for i in range(200):
    client.request('GET', '/healthz')
    if i == 0:
        connection = client.sock
    assert client.sock is connection
    res = client.getresponse()
    assert res.version == 11 and not res.will_close
    assert res.status == 200 and json.load(res) == dict(status='ok', version=1)
    if i == 0:
        print('ready', flush=True)
        assert input() == 'go'
print('ok')
'''
    with subprocess.Popen(['docker','compose','exec','-T','sshd-worker','python3','-I','-c',load,root],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as client:
        assert client.stdout.readline().strip() == b'ready'
        change('plain.app.test', 'disable')
        client.stdin.write(b'go\n')
        client.stdin.flush()
        change('plain.app.test', 'enable')
        for _ in range(8):
            change('plain.app.test', 'disable')
            change('plain.app.test', 'enable')
        assert client.communicate(timeout=30)[0].strip() == b'ok' and client.returncode == 0
    print('200 HTTPS requests across 18 route updates: OK')
    active = route('app.test')
    assert active['upstream_rtt_us'] > 0 and active['probed_at']
    traffic = active['traffic']
    assert traffic['requests'] == traffic['samples'] == 206 and traffic['errors_5xx'] == 0, traffic
    assert traffic['p95_us'] > 0
    assert route('plain.app.test')['traffic'] == dict(requests=0, samples=0, p95_us=None, errors_5xx=0)
    assert totals() == (207, 0)
    if os.environ.get('JEWEL_E2E_BENCH_PROXY') == '1':
        compose('up', '-d', '--no-deps', '--pull', 'never', '--wait', 'bench-nginx')
        print(compose('exec', '-T', 'sshd-deploy', 'python3', '-I', '-', root,
                      data=Path(__file__).with_name('bench-proxy.py').read_bytes()))
        assert route('app.test')['traffic']['samples'] == 256
        compose('stop', 'bench-nginx')
    stale = route('plain.app.test')['generation']
    change('plain.app.test', 'disable')
    api('/proxy/plain.app.test', dict(generation=stale, action='delete'), expected=409)
    assert route('plain.app.test')['traffic'] is None
    assert http('plain.app.test') == '404' and json.loads(https('/healthz')) == health
    change('plain.app.test', 'enable')
    assert json.loads(http('plain.app.test')[:-3]) == health
    change('plain.app.test', 'delete')
    assert http('plain.app.test') == '404'
    compose('exec', '-T', 'sshd-worker', 'python3', '-I', '-', data=b'''
import socket, ssl
ctx = ssl.create_default_context(cadata=''' + repr(root).encode() + b''')
with ctx.wrap_socket(socket.create_connection(('app.test', 8443), timeout=5), server_hostname='app.test') as s:
    s.sendall(b'GET /ws HTTP/1.1\\r\\nHost: app.test\\r\\nConnection: Upgrade\\r\\nUpgrade: websocket\\r\\nSec-WebSocket-Version: 13\\r\\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\\r\\n\\r\\n')
    buf = s.makefile('rb')
    assert b'101' in buf.readline()
    while buf.readline() not in (b'', b'\\r\\n'):
        pass
    assert buf.read(7) == b'\\x81\\x05ready'
''')
    compose('exec', '-T', 'sshd-deploy', 'python3', '-I', '-', data=b'''
import subprocess
rows = subprocess.check_output(['ss','-H','-lnt'],text=True).splitlines()
assert any(row.split()[3]=='127.0.0.1:8080' for row in rows), rows
assert all(row.split()[3].startswith(('127.', '[::1]:')) or row.split()[3].endswith(':22') for row in rows), rows
''')
    # Restart only the disposable target. Its SSH host key and release journal
    # persist, but the process listening on 8080 must be relaunched explicitly.
    assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')
    name = 'sshd-deploy'
    revision = compose('exec', '-T', name, 'cat', '/home/jewel/.jewel/current')
    before = totals()
    # Reset the scheduling interval before taking the demo node down briefly.
    for _ in range(20):
        if api('/servers/' + item['server_id'] + '/probe', {}):
            break
        time.sleep(.25)
    else:
        raise TimeoutError('Deployment node still busy')
    compose('restart', '-t', '1', name)
    start = time.monotonic()
    assert http('app.test') == '308'
    assert jewel('curl', '-sS', '--max-time', '7', '--cacert', '/data/demo-root.pem', '-w', '%{http_code}',
                 'https://app.test:8443/healthz') == '502'
    assert time.monotonic() - start < 7
    assert totals() == (before[0] + 2, 1) and route('app.test')['traffic']['errors_5xx'] == 1
    compose('exec', '-T', '-u', 'jewel', '-e', 'JEWEL_ROLLBACK_REVISION=' + revision, name,
            'python3', '/usr/local/bin/demo-release', 'restore')
    assert json.loads(https('/healthz', '--retry', '3', '--retry-delay', '1')) == health
    print('Per-domain metrics, bounded 502 and SSH recovery without a route reload OK')
    # Recreate the forge with a one-request bucket. Keep the enrolled nodes,
    # database and issued certificate to test policy changes on an active host.
    os.environ['JEWEL_DEMO_DOMAIN_RPS'] = '1'
    compose('up', '-d', '--no-deps', '--no-build', '--pull', 'never', 'jewel')
    verify()
    for _ in range(30):
        try:
            with urlopen(base + '/readyz', timeout=2):
                break
        except OSError:
            time.sleep(1)
    assert api()['domain_rps'] == 1
    expected = compose('exec', '-T', 'sshd-worker', 'python3', '-I', '-', root, data=b'''
import http.client, json, ssl, sys, time
c = http.client.HTTPSConnection('app.test', 8443, context=ssl.create_default_context(cadata=sys.argv[1]), timeout=5)
def healthy():
    c.request('GET', '/healthz')
    with c.getresponse() as r:
        assert r.status == 200 and json.load(r) == dict(status='ok', version=1)
healthy()
for i in range(6):
    c.request('GET', '/healthz')
    with c.getresponse() as r:
        r.read()
        if r.status == 429:
            assert r.getheader('Retry-After') == '1' and r.getheader('Cache-Control') == 'no-store'
            assert r.getheader('Strict-Transport-Security') == 'max-age=300'
            break
        assert r.status == 200
else:
    raise AssertionError('domain rate limit missing')
time.sleep(1.05)
healthy()
print(i + 3)
''')
    requests, failures = totals()
    assert requests == int(expected) and not failures and route('app.test')['traffic']['requests'] == requests
    assert route('app.test')['expires'] == item['expires']
    contract.require(set(PROXY) | {'proxy-settings'})
    print('HSTS, domain 429 and recovery after Retry-After OK')
    print('Pebble HTTPS: HTTP/1.1 + HTTP/2, WebSocket, SSE, forwarded headers, body limit, hot changes, restart and loopback-only B OK')


if __name__ == '__main__':
    main(*sys.argv[1:])
