# SPDX-License-Identifier: GPL-3.0-or-later
"""Real wall-clock Chrome checks for a slow first paint and silent SSE loss."""
import runpy
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']


class SilentStream(BaseHTTPRequestHandler):
    """Send headers and a comment, then leave the socket open without EOF."""
    protocol_version = 'HTTP/1.1'

    def log_message(self, *args):
        pass

    def do_GET(self):
        self.send_response(200)
        self.send_header('Access-Control-Allow-Origin', '*')
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Cache-Control', 'no-store')
        self.end_headers()
        self.wfile.write(b': connected\n\n')
        self.wfile.flush()
        self.server.started = time.monotonic()
        self.connection.settimeout(65)
        try:
            if not self.connection.recv(1):
                self.server.disconnected.set()
        except ConnectionResetError:
            self.server.disconnected.set()
        self.close_connection = True


def exercise(page, admin, password, silent):
    base = api.__globals__['base']
    api('repositories', dict(owner='admin', name='network'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='network', title='Connection check'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    path = f'runs/{run}'
    events = path + '/events'
    last = api(events, token=admin)['items'][-1]['sequence']
    stream = base + '/api/v1/' + events + '/stream'
    page.goto(base)
    page.locator('[autocomplete=current-password]').fill(password)
    page.locator('[autocomplete=current-password]').press('Enter')
    expect(page.locator('aside nav')).to_be_visible()
    page.wait_for_function('!!navigator.serviceWorker.controller')
    page.goto('about:blank')

    # Keep the page online: only the first stream loses its heartbeats. No
    # credentials or application payloads are needed on the loopback sink.
    def interrupt(route):
        route.continue_(url=f'http://127.0.0.1:{silent.server_port}/silent', headers={'accept': 'text/event-stream'})

    page.route(stream, interrupt, times=1)
    requests = []
    page.on('request', lambda r: requests.append(r.url))
    cdp = page.context.new_cdp_session(page)
    cdp.send('Network.enable')
    cdp.send('Network.emulateNetworkConditions', dict(offline=False, latency=300, downloadThroughput=200000,
                                                      uploadThroughput=96000, connectionType='cellular3g'))
    with page.expect_response(lambda r: r.url.endswith('/silent') or r.url == stream, timeout=25000) as first:
        page.goto(base + '/#/run/' + run, wait_until='commit')
        expect(page.locator('#view [aria-busy=true]').first).to_be_visible(timeout=10000)
        expect(page.locator('aside nav')).to_be_visible()
        skeleton = page.evaluate('performance.now()')
        expect(page.locator('.j-run-panels')).to_be_visible(timeout=20000)
        panels = page.evaluate('performance.now()')
    assert first.value.status == 200 and silent.started
    assert requests.count(base + '/api/v1/bootstrap') == 1
    assert page.evaluate('navigator.onLine') and skeleton < panels
    print(f'300 ms latency, 200 kB/s: skeleton by {skeleton:.0f} ms, Run panels by {panels:.0f} ms, one bootstrap')
    cdp.detach()
    log = page.locator('.j-run-panels [role=region]')
    expect(log.locator(f'[data-sequence="{last}"]')).to_have_count(1)
    with page.expect_request(stream, timeout=60000) as retry:
        api(path + '/transition', dict(state='Paused', message='During silent loss'), admin)
        api(path + '/transition', dict(state='Cancelled', message='Still silent'), admin)
        expect(log.locator(f'[data-sequence="{last+1}"]')).to_have_count(0)
    elapsed = time.monotonic() - silent.started
    assert silent.disconnected.is_set() and 44 <= elapsed < 60, elapsed
    assert retry.value.headers['last-event-id'] == str(last)
    history = api(events, token=admin)['items']
    assert [r['state'] for r in history[last+1:]] == ['Paused', 'Cancelled']
    for row in history:
        expect(log.locator(f'[data-sequence="{row["sequence"]}"]')).to_have_count(1)
    assert requests.count(stream) == 2 and page.evaluate('navigator.onLine')
    print(f'Silent stream aborted and resumed at {elapsed:.2f}s from {last}; both transitions replayed exactly once')


if __name__ == '__main__':
    with fixture['instance']() as (_, admin, password), sync_playwright() as playwright, \
            ThreadingHTTPServer(('127.0.0.1', 0), SilentStream) as silent:
        silent.started = None
        silent.disconnected = threading.Event()
        threading.Thread(target=silent.serve_forever, daemon=True).start()
        browser = playwright.chromium.launch(channel='chrome')
        try:
            exercise(browser.new_page(viewport=dict(width=1440, height=900)), admin, password, silent)
        finally:
            browser.close()
            silent.shutdown()
