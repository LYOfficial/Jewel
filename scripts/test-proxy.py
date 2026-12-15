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


def compose(*args, data=None):
    return subprocess.check_output(['docker', 'compose', *args], input=data, timeout=40).decode().strip()


def jewel(*args, data=None):
    return compose('exec', '-T', 'jewel', *args, data=data)


def main(base, deployment):
    session = sys.stdin.readline().strip()

    def api(path='/proxy', body=None, expected=200, token=session):
        req = Request(base + '/api/v1' + path, json.dumps(body).encode() if body else None,
                      {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
        try:
            with urlopen(req, timeout=10) as response:
                assert response.status == expected, (path, response.status)
                return json.load(response)
        except HTTPError as exc:
            assert exc.code == expected, (path, exc.code, exc.read()[:300])

    def http(host):
        return jewel('curl', '-sS', '--max-time', '8', '-w', '%{http_code}', '-H', 'Host: ' + host,
                     'http://127.0.0.1:5002/healthz')

    def https(path, *args):
        return jewel('curl', '-fsS', '--max-time', '10', '--cacert', '/data/demo-root.pem',
                     '--connect-to', 'app.test:443:127.0.0.1:8443', *args, 'https://app.test' + path)

    def route(host):
        return next(item for item in api()['items'] if item['hostname'] == host)

    def change(host, action):
        api('/proxy/' + host, dict(generation=route(host)['generation'], action=action))

    assert http('app.test') == '404'
    assert api()['enabled'] and api()['acme']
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
    assert https('/healthz', '--http2', '-o', '/dev/null', '-w', '%{http_version}') == '2'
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
    res = client.getresponse()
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
    if os.environ.get('JEWEL_E2E_BENCH_PROXY') == '1':
        compose('up', '-d', '--no-deps', '--wait', 'bench-nginx')
        print(compose('exec', '-T', 'sshd-deploy', 'python3', '-I', '-', root,
                      data=Path(__file__).with_name('bench-proxy.py').read_bytes()))
    change('plain.app.test', 'disable')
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
    compose('restart', 'jewel')
    for _ in range(30):
        try:
            with urlopen(base + '/readyz', timeout=2):
                break
        except OSError:
            time.sleep(1)
    assert json.loads(https('/healthz')) == health
    assert route('app.test')['expires'] == item['expires']
    print('Pebble HTTPS: HTTP/1.1 + HTTP/2, WebSocket, SSE, forwarded headers, body limit, hot changes, restart and loopback-only B OK')


if __name__ == '__main__':
    main(*sys.argv[1:])
