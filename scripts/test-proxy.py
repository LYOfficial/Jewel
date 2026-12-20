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
from demo_receipts import SITES_OK
from remote_contract import PROXY, SITES, RemoteContract


def compose(*args, data=None):
    return subprocess.check_output(['docker', 'compose', *args], input=data, timeout=40).decode().strip()


def jewel(*args, data=None):
    return compose('exec', '-T', 'jewel', *args, data=data)


def check_sites(base, previous, rollback, current, run, target, revision):
    # The earlier release was followed by interrupted manual execution and
    # inspection. Only a new verified release removes that ambiguity.
    verify()
    assert base == 'http://' + os.environ['JEWEL_HTTP_BIND']
    token = sys.stdin.readline().strip()
    contract = RemoteContract(base, token)

    def read(deployment, expected, actor=token):
        path = base + '/api/v1/deployments/' + deployment + '/sites'
        try:
            response = urlopen(Request(path, headers={'Authorization': 'Bearer ' + actor}), timeout=10)
        except HTTPError as exc:
            response = exc
        with response:
            assert response.status == expected and response.headers['Cache-Control'] == 'private, no-store'
            data = json.load(response)
            contract.check('sites', None, response.status, data)
            if expected != 200:
                assert 'items' not in data and 'app.test' not in json.dumps(data)
            return data

    assert len({previous, rollback, current}) == 3
    read(previous, 404)
    read(rollback, 404)
    read(current, 403, os.environ['JEWEL_API_TOKEN'])
    receipt = read(current, 200)
    site, = receipt['items']
    assert type(site['expires']) is int and site['expires'] > time.time()
    assert receipt == dict(deployment_id=current, run_id=run, server_id=target, revision=revision,
                           items=[dict(hostname='app.test', expires=site['expires'])])
    contract.require(SITES)
    print(SITES_OK)
    if os.getenv('JEWEL_E2E_BROWSER') == '1':
        open_site(base, receipt, json.loads(sys.stdin.readline()))


def open_site(base, receipt, account):
    from playwright.sync_api import expect, sync_playwright

    # app.test and its private CA are local to the Compose network. Bridge
    # only that one navigation, without forwarding browser credentials.
    opened, refused = [], []

    def bridge(route):
        req = route.request
        if req.url.startswith(base + '/'):
            return route.continue_()
        if (req.url != 'https://app.test/' or req.method != 'GET' or not req.is_navigation_request()
                or {'authorization', 'referer', 'cookie'} & req.all_headers().keys()):
            refused.append(True)
            return route.abort()
        # The proxy limit remains one request per second after the previous health check.
        content = jewel('curl', '-fsS', '--max-time', '8', '--retry', '1', '--retry-delay', '1', '--cacert', '/data/demo-root.pem',
                        '--connect-to', 'app.test:443:127.0.0.1:8443', req.url)
        assert json.loads(content) == dict(status='ok', version=1)
        opened.append(req.url)
        route.fulfill(status=200, content_type='text/plain', body=content)

    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=os.getenv('JEWEL_E2E_BROWSER_CHANNEL'))
        try:
            page = browser.new_page(viewport=dict(width=390, height=844), has_touch=True, service_workers='block')
            page.context.route('**/*', bridge)
            page.goto(base)
            page.locator('[autocomplete=username]').fill(account['username'])
            page.locator('[autocomplete=current-password]').fill(account['password'])
            page.locator('[autocomplete=current-password]').press('Enter')
            page.locator('aside nav').wait_for(state='attached')
            deployment = receipt['deployment_id']
            page.goto(base + '/#/deploys/' + deployment)
            with page.expect_response(base + '/api/v1/deployments/' + deployment + '/sites') as result:
                page.locator('[data-sites-toggle]').tap()
            assert result.value.status == 200 and result.value.json() == receipt
            link = page.locator('a[data-site-link]')
            expect(link).to_have_attribute('href', 'https://app.test/')
            assert not opened and not refused
            with page.expect_popup() as event:
                link.tap()
            popup = event.value
            popup.wait_for_load_state()
            assert popup.evaluate('!opener && !document.referrer && !localStorage.getItem("jewel_token")')
            assert json.loads(popup.locator('body').inner_text()) == dict(status='ok', version=1)
            assert opened == ['https://app.test/'] and not refused
            print('Chromium: opened the verified release from deployment detail through the private HTTPS bridge OK')
        finally:
            browser.close()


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
        elif path.endswith('/sites'):
            operation = 'sites'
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
    # Active forwarding alone cannot attest to the version after inspection.
    api('/deployments/' + deployment + '/sites', expected=404)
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
    if sys.argv[1] == 'sites':
        check_sites(*sys.argv[2:])
    else:
        main(*sys.argv[1:])
