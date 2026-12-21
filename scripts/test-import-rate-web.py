# SPDX-License-Identifier: GPL-3.0-or-later
"""I4 offline Chrome acceptance: real local login, simulated import jobs and SSE.

Run with Playwright, Chrome, OpenSSL and an embedded-Web JEWEL_TEST_BINARY.
JEWEL_UI_SCREENSHOTS optionally saves masked views. Budget: 150 seconds.
"""

import _thread
import json
import os
import re
import runpy
import sys
import threading
import time
import traceback
from copy import deepcopy
from datetime import datetime, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from queue import Empty, Queue
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
CASES = [(lang, w, h) for lang in ('zh-CN', 'zh-TW', 'en') for w, h in ((1440, 900), (390, 844))]
MARKER = 'unexpected-provider-body'
AUTH_ERROR = '任务超时或授权不可用'
REPOS = ('alpha', 'bravo', 'charlie', 'delta')


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


class Stream(BaseHTTPRequestHandler):
    """Keep one response open across updates so a reconnect cannot mask a lost wait."""

    def log_message(self, *args):
        pass

    def do_GET(self):
        channel = self.server.channels.pop(self.path, None)
        if not channel or 'Authorization' in self.headers or 'Cookie' in self.headers:
            return self.send_error(400)
        self.send_response(200)
        self.send_header('Content-Type', 'text/event-stream')
        self.send_header('Access-Control-Allow-Origin', '*')
        self.send_header('Cache-Control', 'no-store')
        self.end_headers()
        try:
            self.wfile.write(b': connected\n\n')
            while (frame := channel.get(timeout=45)) is not None:
                self.wfile.write(frame)
        except (ConnectionError, Empty):
            pass


def report(user, provider, now):
    key = str(uuid4())
    stamp = datetime.fromtimestamp(now - 60, timezone.utc).isoformat()
    job = dict(id=key, user_id=user, provider=provider, created_at=stamp, updated_at=stamp,
               state='running', cursor=None, imported=0, failed=0, skipped=0)
    items = [dict(item=dict(id=str(uuid4()), job_id=key, state='running', error=None,
                            source_url=f'https://{provider}.com/writer/{name}', target_owner='admin',
                            target_name=name), summary=None) for name in REPOS]
    return dict(job=job, items=items, excluded=['Wiki'])


def snapshot(source, deadlines, cursor=None):
    job = dict(source['job'], cursor=cursor)
    job.pop('rate_limits', None)
    # Intentionally unrelated to report order. The key is the item's UUID.
    if deadlines:
        job['rate_limits'] = [dict(item_id=source['items'][i]['item']['id'], retry_at=at)
                              for i, at in deadlines.items()]
    return job


def terminal(source, state):
    result = deepcopy(source)
    result['job'] = dict(snapshot(source, {}), state=state)
    for row in result['items']:
        row['item']['state'] = state
        if state == 'succeeded':
            result['job']['imported'] += 1
            row['summary'] = dict(refs=1, commits=2, pulls=1, issues=2, comments=3, lfs=False, history=True,
                                  branch='main', contributors=[], unclaimed=[], missing=[])
        elif state == 'failed':
            result['job']['failed'] += 1
            row['item']['error'] = AUTH_ERROR
    return result


def malformed(source):
    job = source['job']
    first, second = job['rate_limits']
    for limits in (None, [], {}, [None], [first, first], [dict(first, item_id='bad-id')],
                   [dict(first, item_id=job['id'])], [dict(first, item_id=str(uuid4()))],
                   [dict(first, body=MARKER)], [dict(item_id=first['item_id'])],
                   [dict(first, item_id=str(uuid4())) for _ in range(5)]):
        yield dict(source, job=dict(job, rate_limits=limits))
    for at in (0, -1, True, None, 1.5, str(first['retry_at']), 8640000000001, 2**53):
        yield dict(source, job=dict(job, rate_limits=[dict(first, retry_at=at), second]))
    for state in ('queued', 'skipped', 'cancelled', 'failed'):
        bad = deepcopy(source)
        bad['items'][0]['item']['state'] = state
        yield bad
    for state in ('succeeded', 'cancelled', 'failed'):
        bad = terminal(source, state)
        bad['job']['rate_limits'] = job['rate_limits']
        yield bad


class Imports:
    def __init__(self, page, server, base, secrets):
        self.base, self.server, self.secrets = base, server, secrets
        self.root = base + '/api/v1/import-jobs'
        self.stream = f'http://127.0.0.1:{server.server_port}/'
        self.errors = []
        self.token = self.channel = self.cancel_status = None
        self.revoked = False
        self.cursors = []
        self.writes = 0
        page.context.route('**/*', self.route)
        page.on('pageerror', lambda _: self.errors.append('page error'))

    @property
    def detail(self):
        return self.root + '/' + self.current['job']['id']

    def route(self, route):
        req = route.request
        url = req.url
        if url.startswith(self.base + '/') and not any(s in url for s in self.secrets):
            if not url.startswith(self.root):
                if req.method == 'GET' or (url == self.base + '/api/v1/auth/login' and req.method == 'POST'
                                           and not self.token):
                    return route.continue_()
            elif self.token and req.headers.get('authorization') == 'Bearer ' + self.token:
                if req.method == 'GET':
                    if self.revoked:
                        return route.continue_()
                    if url == self.root:
                        return route.fulfill(json=dict(items=self.jobs))
                    if url == self.detail:
                        return route.fulfill(json=self.current)
                    if url == self.detail + '/events' and req.headers.get('accept') == 'text/event-stream':
                        self.cursors.append(req.headers.get('last-event-id'))
                        self.close_stream()
                        path = str(uuid4())
                        self.channel = self.server.channels['/' + path] = Queue()
                        # Strip all credentials before handing this connection to the loopback sink.
                        return route.continue_(url=self.stream + path, headers={'accept': 'text/event-stream'})
                elif req.method == 'POST' and url == self.detail + '/cancel' and self.cancel_status and not req.post_data:
                    self.writes += 1
                    status, self.cancel_status = self.cancel_status, None
                    if status != 204:
                        return route.fulfill(status=status, json=dict(message=MARKER))
                    self.current = terminal(self.current, 'cancelled')
                    return route.fulfill(status=204)
        self.errors.append('unexpected origin, write or credentials')
        route.abort()

    def close_stream(self):
        if self.channel:
            self.channel.put(None)
            self.channel = None

    def connected(self, response):
        return response.url.startswith(self.stream) or response.url == self.detail + '/events'

    def send(self, sequence, job):
        body = json.dumps(dict(job, sequence=sequence))
        self.channel.put(f'id: {sequence}\ndata: {body}\n\n'.encode())


def activate(control):
    expect(control).to_be_enabled()
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    if control.page.viewport_size['width'] == 390:
        control.tap()
    else:
        control.press('Enter')


def inspect(page, secrets, phase=None):
    assert page.evaluate('''([marker, ...secrets]) => {
        const visible = [location.href, document.body.innerHTML,
            ...Array.from(document.querySelectorAll('input,textarea'), el => el.value)].join(' ');
        return ![marker, ...secrets].some(s => visible.includes(s)) &&
            !JSON.stringify([localStorage, sessionStorage]).includes(marker) &&
            document.documentElement.scrollWidth <= innerWidth &&
            [...document.querySelectorAll('#view section, [data-import-rate-limit], [data-retry-at], [data-import-waiting]')]
                .every(el => {
                    const box = el.getBoundingClientRect();
                    return box.left >= -1 && box.right <= innerWidth + 1 && el.scrollWidth <= el.clientWidth + 1;
                });
    }''', [MARKER, *secrets])
    if phase and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
        lang = page.locator('html').get_attribute('lang')
        width = page.viewport_size['width']
        page.screenshot(path=Path(folder) / f'import-rate-{lang}-{width}-{phase}.png', animations='disabled',
                        mask=[page.locator('input, textarea'), page.get_by_text(re.compile(r'\S+@\S+'))])


def exercise(page, mock, password, user, index):
    lang, width, _ = CASES[index]
    m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    page.set_default_timeout(8000)
    page.clock.install()
    page.goto(mock.base)
    page.locator('[autocomplete=username]').fill('admin')
    page.locator('[autocomplete=current-password]').fill(password)
    with page.expect_response(mock.base + '/api/v1/auth/login') as login:
        activate(page.locator('form button[type=submit]'))
    assert login.value.status == 200
    mock.token = login.value.json()['token']
    mock.secrets.append(mock.token)
    page.locator('aside nav').wait_for(state='attached')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    view = page.locator('#view')
    refresh = view.get_by_role('button', name=m['refresh'], exact=True)
    cancel = view.get_by_role('button', name=m['cancelImport'], exact=True)
    problem = view.get_by_text(m['couldNotLoadDataTryAgain'], exact=True)
    listing = mock.base + '/#/imports'

    def now():
        return page.evaluate('Math.floor(Date.now()/1000)')

    def link(source):
        return view.locator(f'a[href="#/imports/{source["job"]["id"]}"]')

    def waits(deadlines, phase=None):
        expect(view.locator('[data-import-rate-limit]')).to_have_count(len(deadlines))
        expect(view.locator('[data-retry-at]')).to_have_count(len(deadlines))
        for i, at in deadlines.items():
            item = mock.current['items'][i]['item']
            section = view.locator('section').filter(has_text=item['source_url'])
            expect(section).to_contain_text('admin/' + REPOS[i] + ' · ' + m['importing'])
            wait = section.locator(f'[data-import-rate-limit="{item["id"]}"]')
            stamp = wait.locator(f'time[datetime][data-retry-at="{at}"]')
            expect(stamp).to_be_visible()
            iso = datetime.fromtimestamp(at, timezone.utc).strftime('%Y-%m-%dT%H:%M:%S.000Z')
            expect(stamp).to_have_attribute('datetime', iso)
            local = page.evaluate('([lang, iso]) => new Date(iso).toLocaleString(lang)', [lang, iso])
            expect(stamp).to_have_text(local)
            expect(wait).to_have_text(m['importRateLimit'] + ' ' + local)
        if not deadlines:
            expect(view.get_by_text(m['importRateLimit'], exact=False)).to_have_count(0)
        if phase:
            view.locator('section').first.evaluate("el => el.scrollIntoView({block:'center'})")
        inspect(page, mock.secrets, phase)

    def open_report(action, deadlines):
        with page.expect_response(mock.detail) as read, page.expect_response(mock.connected) as stream:
            action()
        assert read.value.status == stream.value.status == 200 and mock.cursors[-1] == '0'
        expect(view.get_by_role('heading', name=m['importProgress'], exact=True)).to_be_visible()
        expect(cancel).to_be_enabled()
        waits(deadlines)

    def finished(state):
        expect(view.get_by_role('heading', name=m['importReport'], exact=True)).to_be_visible()
        expect(view.locator('section')).to_have_count(len(REPOS))
        label = m['importFailed' if state == 'failed' else state]
        for name in REPOS:
            expect(view.get_by_text('admin/' + name + ' · ' + label, exact=True)).to_be_visible()
        expect(cancel).to_have_count(0)
        waits({})

    current = report(user, 'github' if width == 1440 else 'gitee', now())
    other = report(user, 'gitee' if width == 1440 else 'github', now())
    both = {1: now() + 600, 0: now() + 240}
    current['job'] = snapshot(current, both)
    mock.current = current
    # A malformed list must not disclose even a valid sibling or a partial count.
    five = [dict(item_id=str(uuid4()), retry_at=now() + 100) for _ in range(5)]
    mock.jobs = [current['job'], dict(other['job'], rate_limits=five)]
    page.goto(listing)
    expect(problem).to_be_visible()
    expect(view.locator('a[href^="#/imports/"]')).to_have_count(0)
    short = snapshot(other, {0: now() + 15})
    mock.jobs = [current['job'], short]
    activate(refresh)
    expect(link(current)).to_contain_text(m['importWaiting'].format(2))
    expect(link(other)).to_contain_text(m['importWaiting'].format(1))
    page.clock.fast_forward(16000)
    expect(link(other)).not_to_contain_text(m['importWaiting'].format(1))
    expect(link(current)).to_contain_text(m['importWaiting'].format(2))
    link(current).evaluate("el => el.scrollIntoView({block:'center'})")
    inspect(page, mock.secrets, 'list')
    open_report(lambda: activate(link(current)), both)
    waits(both, 'waiting')
    open_report(page.reload, both)

    # An unrelated worker advances the cursor; neither wait should move or disappear.
    mock.send(1, snapshot(current, both, 'admin/charlie: 读取历史 issues'))
    expect(view.get_by_text('admin/charlie: ' + m['readingHistory'].format('issues'), exact=False)).to_be_visible()
    waits(both)
    one = {1: both[1]}
    mock.send(2, snapshot(current, one))
    waits(one, 'resumed')
    current['job'] = snapshot(current, one)
    mock.jobs = [current['job'], other['job']]
    page.goto(listing)
    expect(link(current)).to_contain_text(m['importWaiting'].format(1))
    open_report(lambda: activate(link(current)), one)
    mock.send(1, snapshot(current, {}, 'admin/bravo: 等待限流恢复，预计 777 秒'))
    waits({})
    expect(view).not_to_contain_text(m['rateLimitDelay'].format(777))
    four = {i: now() + 300 + i * 90 for i in range(4)}
    mock.send(2, snapshot(current, four))
    waits(four)
    near = {0: now() + 15, 1: now() + 30}
    mock.send(3, snapshot(current, near))
    waits(near)
    page.clock.fast_forward(16000)
    waits({1: near[1]})
    page.clock.fast_forward(15000)
    waits({})
    # A replayed expired deadline must not reappear alongside a new one.
    mock.send(4, snapshot(current, {0: near[0], 1: both[1]}))
    waits(one)

    # The invalid frame must not advance the resume cursor or install its payload.
    bad = snapshot(current, both, MARKER)
    bad['rate_limits'][0]['item_id'] = str(uuid4())
    with page.expect_response(mock.connected) as retry:
        mock.send(5, bad)
        expect(view.get_by_text(m['streamRetrying'], exact=True)).to_be_visible()
        waits(one)
    assert retry.value.status == 200 and mock.cursors[-1] == '4'
    current['job'] = snapshot(current, both)
    mock.send(5, current['job'])
    waits(both)

    # Spread independent invalid report shapes over the six locale/viewport cases.
    invalid = list(malformed(current))[index::len(CASES)]
    for number, broken in enumerate(invalid):
        mock.current = broken
        with page.expect_response(mock.detail):
            if number == 0:
                page.reload()
            else:
                activate(refresh)
        expect(problem).to_be_visible()
        expect(cancel).to_have_count(0)
        expect(view.locator('section')).to_have_count(0)
        waits({})
    mock.current = current
    open_report(lambda: activate(refresh), both)
    mock.current = terminal(current, 'succeeded')
    with page.expect_response(mock.detail):
        mock.send(1, mock.current['job'])
    finished('succeeded')
    expect(view.locator('a[href^="#/r/admin~"]')).to_have_count(len(REPOS))

    other['job'] = snapshot(other, both)
    mock.jobs = [other['job'], mock.current['job']]
    mock.current = other
    activate(view.get_by_role('link', name=m['backToImports'], exact=True))
    expect(link(other)).to_contain_text(m['importWaiting'].format(2))
    expect(link(current)).not_to_contain_text(m['importWaiting'].format(2))
    open_report(lambda: activate(link(other)), both)

    def request_cancel(status):
        mock.cancel_status = status
        confirmations = []

        def confirm(dialog):
            confirmations.append(dialog.type == 'confirm' and dialog.message == m['cancelUnpublishedImportsImportedRepositoriesWillBe'])
            dialog.accept()

        page.once('dialog', confirm)
        with page.expect_response(mock.detail + '/cancel') as receipt:
            activate(cancel)
        assert receipt.value.status == status and confirmations == [True]

    # A wrong success status leaves cancellation uncertain. No automatic
    # resubmission; refresh must confirm the still-running job before retrying.
    request_cancel(200)
    expect(view.get_by_text(m['importUnconfirmed'], exact=True)).to_be_visible()
    expect(cancel).to_be_disabled()
    waits({})
    open_report(lambda: activate(refresh), both)
    assert mock.writes == 1
    with page.expect_response(mock.detail):
        request_cancel(204)
    assert mock.writes == 2
    finished('cancelled')
    page.reload()
    finished('cancelled')

    # A provider grant can fail while the viewer still has a valid Jewel session.
    lost = report(user, current['job']['provider'], now())
    lost['job'] = snapshot(lost, both)
    mock.current = lost
    open_report(lambda: page.goto(listing + '/' + lost['job']['id']), both)
    mock.current = terminal(lost, 'failed')
    with page.expect_response(mock.detail):
        mock.send(1, mock.current['job'])
    finished('failed')
    expect(view.get_by_text(m['errors'][AUTH_ERROR], exact=True)).to_have_count(len(REPOS))

    # Revoke only this browser's real session. EOF forces an authenticated
    # reconnect to Jewel itself, then the refresh must return to local login.
    fresh = report(user, other['job']['provider'], now())
    fresh['job'] = snapshot(fresh, both)
    mock.current = fresh
    open_report(lambda: page.goto(listing + '/' + fresh['job']['id']), both)
    api('auth/logout', {}, mock.token, 204)
    mock.revoked = True
    with page.expect_response(mock.detail + '/events') as denied:
        mock.close_stream()
    assert denied.value.status == 401
    expect(view.get_by_text(m['streamStopped'], exact=True)).to_be_visible()
    expect(cancel).to_be_disabled()
    waits({}, 'revoked')
    with page.expect_response(mock.detail) as denied:
        activate(refresh)
    assert denied.value.status == 401
    expect(page.locator('[autocomplete=current-password]')).to_be_visible()
    expect(page.locator('[data-import-rate-limit], [data-retry-at]')).to_have_count(0)
    assert page.evaluate("localStorage.getItem('jewel_token') === null")
    assert not mock.errors and mock.writes == 2


def main():
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    secrets = [MARKER]
    with (fixture['instance'](extra_secrets=secrets) as (_, admin, password), sync_playwright() as pw,
          ThreadingHTTPServer(('127.0.0.1', 0), Stream) as server):
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        user = api('auth/me', token=admin)['identity']['user']['id']
        secrets.extend([admin, password])
        server.channels = {}
        threading.Thread(target=server.serve_forever, daemon=True).start()
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for index, (lang, width, height) in enumerate(CASES):
                print(f'I4 Chrome {lang} {width}x{height}', flush=True)
                storage = [dict(name='jewel_locale', value=lang)]
                page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                                        is_mobile=width == 390, has_touch=width == 390, timezone_id='Asia/Taipei',
                                        storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                mock = Imports(page, server, base, secrets)
                try:
                    exercise(page, mock, password, user, index)
                finally:
                    mock.close_stream()
                    page.context.close()
            assert api('import-jobs', token=admin)['items'] == []
        finally:
            browser.close()
            server.shutdown()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    start = time.monotonic()
    timer = threading.Timer(150, _thread.interrupt_main)
    timer.daemon = True
    timer.start()
    try:
        main()
    except (Exception, KeyboardInterrupt) as error:
        # Never print response bodies, credentials, browser call logs or the login DOM.
        lines = [f.lineno for f in traceback.extract_tb(error.__traceback__) if Path(f.filename).name == Path(__file__).name]
        print(f'I4 Chrome failed: {type(error).__name__}, script lines {lines}', file=sys.stderr)
        sys.exit(1)
    finally:
        timer.cancel()
    print(f'I4 Chrome acceptance OK in {time.monotonic() - start:.1f}s (loopback, simulated import jobs and SSE)')
