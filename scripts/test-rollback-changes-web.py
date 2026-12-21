# SPDX-License-Identifier: GPL-3.0-or-later
"""Chrome acceptance for rollback paths. Run with JEWEL_TEST_BINARY containing the current UI.

Login, bootstrap and session revocation use a disposable loopback Jewel. Deployment
details and comparison receipts are synthetic. Set JEWEL_UI_SCREENSHOTS to a
temporary directory to keep screenshots of the comparison panel only.
"""
import _thread
import json
import os
import re
import runpy
import secrets
import signal
import sqlite3
import sys
import threading
import time
import traceback
from contextlib import closing, contextmanager
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


fixture = runpy.run_path(str(Path(__file__).resolve().with_name('test-oauth.py')))
api = fixture['api']
CASES = [(lang, w, h) for w, h in ((1440, 900), (390, 844)) for lang in ('en', 'zh-CN', 'zh-TW')]
MARKER = 'private-response-' + secrets.token_hex(12)
LATE = 'stale/only-in-first-deployment.py'
PATHS = ['assets/banner.bin', 'docs/中文  說明.md', 'health.py', 'new/name.py', 'old/name.py',
         'src/<em>literal</em>.txt', 'tests/' + 'a' * 176 + '.py']
# Five legal components: 4 * (84 * 3 + 1) + 12 = 1024 UTF-8 bytes.
LIMIT = ('界' * 84 + '/') * 4 + 'boundary.txt'
MAX_PATHS = [f'files/{i:03}.txt' for i in range(199)] + [LIMIT]
PRIVATE = {'cache-control': 'private, no-store'}
TIMEOUT = 180


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect')


@contextmanager
def deadline():
    # Interrupt blocking calls on Linux CI. Windows lacks SIGALRM; combine a
    # watchdog with bounded Playwright, subprocess and loopback HTTP waits.
    if hasattr(signal, 'SIGALRM'):
        def expired(*_):
            raise TimeoutError('Chrome acceptance exceeded its deadline')

        previous = signal.signal(signal.SIGALRM, expired)
        try:
            signal.setitimer(signal.ITIMER_REAL, TIMEOUT)
            yield
        finally:
            signal.setitimer(signal.ITIMER_REAL, 0)
            signal.signal(signal.SIGALRM, previous)
    else:
        timer = threading.Timer(TIMEOUT, _thread.interrupt_main)
        timer.daemon = True
        timer.start()
        try:
            yield
        finally:
            timer.cancel()


def deployment(size):
    return dict(id=str(uuid4()), run_id=str(uuid4()), server_id=str(uuid4()), revision='ab' * (size // 2),
                rollback_revision='cd' * (size // 2), state='rolled_back', health='failed', release_phase='finished',
                created_at='2026-12-20 08:00:00', updated_at='2026-12-20 08:01:00', transport='relay',
                port_audit=None, retry=None, transfer=None)


def receipt(item, previous, paths):
    return dict(deployment_id=item['id'], run_id=item['run_id'], server_id=item['server_id'],
                revision=item['revision'], rollback_revision=item['rollback_revision'],
                previous_deployment_id=previous['id'], paths=paths)


def ineligible(item):
    other_size = 64 if len(item['revision']) == 40 else 40
    for change in (dict(transport=None), dict(release_phase=None), dict(release_phase='executing'), dict(state='failed'),
                   dict(health='healthy'), dict(run_id=None), dict(rollback_revision=None),
                   dict(rollback_revision=item['revision']), dict(rollback_revision='c' * other_size), dict(run_id='   ')):
        yield dict(item, **change, id=str(uuid4()))
    for key in ('revision', 'rollback_revision'):
        for value in (item[key].upper(), item[key][1:], 'g' + item[key][1:], '0' * len(item[key])):
            yield {**item, 'id': str(uuid4()), key: value}


def invalid(good):
    for key in good:
        yield 'missing ' + key, {k: v for k, v in good.items() if k != key}
    for key in ('deployment_id', 'run_id', 'server_id'):
        yield 'wrong ' + key, {**good, key: str(uuid4())}
    for key in ('revision', 'rollback_revision'):
        yield 'wrong ' + key, {**good, key: 'e' * len(good[key])}
    for value in (None, '', '  ', 1, good['deployment_id'], 'a\u202eb', 'a\nb'):
        yield 'previous deployment', dict(good, previous_deployment_id=value)
    yield 'extra field', dict(good, content=MARKER)
    yield 'array', [good]
    yield 'null', None
    for paths in (None, 'health.py', {}, ['health.py'] * 2, [*MAX_PATHS, 'z']):
        yield 'invalid list', dict(good, paths=paths)
    for value in (None, 1, {}, '', '/root', 'src/', 'a//b', '.', '..', 'a/./b', 'a/../b', 'a\\b',
                  'a\x00b', 'a\nb', 'a\x7fb', 'a\x85b', 'a\u061cb', 'a\u200eb', 'a\u200fb',
                  'a\u2028b', 'a\u2029b', 'a\u202ab', 'a\u202eb', 'a\u2066b', 'a\u2069b', 'a\ud800b', LIMIT + 'a'):
        # A valid sibling must not escape from a rejected receipt.
        yield 'invalid path', dict(good, paths=['health.py', value])


class Guard:
    """Only a single armed deployment GET can consume each response, including errors."""

    def __init__(self, page, base, sensitive, user):
        self.base = base
        self.prefix = base + '/api/v1/deployments/'
        self.login = base + '/api/v1/auth/login'
        self.token = fixture['STATIC'] if user == 'static' else None
        self.can_login = self.token is None
        self.sensitive = sensitive
        self.expected = self.held = None
        self.errors = []
        page.expose_function('rollbackHeld', lambda: self.held is not None)
        page.context.route('**/*', self.route)
        page.context.route_web_socket('**/*', lambda ws: (self.errors.append('socket'), ws.close()))
        page.context.on('weberror', lambda _: self.errors.append('JavaScript'))
        page.context.on('dialog', lambda d: (self.errors.append('dialog'), d.dismiss()))
        page.on('popup', lambda _: self.errors.append('popup'))
        page.on('console', lambda msg: self.errors.append('sensitive console') if any(
            s in msg.text for s in sensitive) else None)

    def block(self, route, reason):
        self.errors.append(reason)
        route.abort()

    def route(self, route):
        req = route.request
        if not req.url.startswith(self.base + '/') or any(value in req.url for value in self.sensitive):
            return self.block(route, 'external request or sensitive URL')
        if self.can_login and req.url == self.login and req.method == 'POST':
            self.can_login = False
            return route.continue_()
        if req.method != 'GET' or req.post_data_buffer is not None:
            return self.block(route, 'unexpected write or body')
        path = urlsplit(req.url).path
        if path.startswith('/api/v1/deployments') or 'rollback-changes' in path:
            if (not self.expected or req.url != self.expected[0] or not self.token or
                    req.headers.get('authorization') != 'Bearer ' + self.token):
                return self.block(route, 'unrequested, duplicate or unauthenticated read')
            body = self.expected[1]
            self.expected = None
            if path.endswith('/rollback-changes'):
                self.held = route
                return
            return route.fulfill(json=body, headers=PRIVATE)
        route.continue_()

    def clean(self):
        assert self.expected is self.held is None and not self.errors

    def read(self, page, url, action, body, status=200):
        self.clean()
        self.expected = (url, body)
        with page.expect_response(url) as response:
            action()
            if url.endswith('/rollback-changes'):
                # Wait for the route callback as well as the loading DOM. A previous
                # retry's alert must not satisfy the assertion for the next receipt.
                page.wait_for_function('() => window.rollbackHeld()')
                panel = page.locator('[data-rollback-changes]')
                expect(panel.get_by_role('status')).to_be_visible()
                expect(panel.locator('[data-rollback-toggle]')).to_be_focused()
                expect(panel.locator('[role=alert], [data-rollback-retry], [data-rollback-path], '
                                     '[data-rollback-previous]')).to_have_count(0)
                held, self.held = self.held, None
                if status == 401:
                    # Revoke the actual browser session out of band, then let Jewel reject this GET.
                    api('auth/logout', {}, self.token, 204)
                    held.continue_()
                else:
                    held.fulfill(status=status, content_type='application/json', body=json.dumps(body), headers=PRIVATE)
        actual = response.value
        assert actual.status == status and actual.request.method == 'GET'
        assert actual.headers['cache-control'] == 'private, no-store'
        if status == 401:
            assert actual.json()['code'] == 'authentication_required'
        self.clean()


def delay_json(page, endpoint):
    # Hold a parsed body, so a network abort alone cannot hide a stale update.
    page.evaluate('''url => {
        const original = window.fetch;
        window.fetch = async (input, init) => {
            if (new URL(input.url ?? input, location.href).href !== url) return original(input, init);
            window.fetch = original;
            const response = await original(input, init);
            const read = response.json.bind(response);
            response.json = async () => {
                const parsed = await read();
                await new Promise(resolve => { window.releaseRollback = resolve; });
                return parsed;
            };
            return response;
        };
    }''', endpoint)


def exercise(page, base, user, password, sensitive, index):
    lang, width, height = CASES[index]
    labels = json.loads((fixture['ROOT'] / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    guard = Guard(page, base, sensitive, user)
    page.set_default_timeout(10000)
    login = page.locator('[autocomplete=current-password]')
    if user == 'static':
        with page.expect_response(base + '/api/v1/bootstrap') as bootstrap:
            page.goto(base)
        assert bootstrap.value.json()['identity'] is None
    else:
        page.goto(base)
        page.locator('[autocomplete=username]').fill(user)
        login.fill(password)
        with page.expect_response(guard.login) as signed_in:
            login.press('Enter')
        assert signed_in.value.status == 200
        guard.token = signed_in.value.json()['token']
        sensitive.append(guard.token)
        identity = api('auth/me', token=guard.token)['identity']
        assert identity['user']['kind'] == 'human' and identity['user']['username'] == user
        assert identity['is_superadmin'] is (user == 'admin')
    page.locator('aside nav').wait_for(state='attached')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    # A desktop with a touchscreen can report multiple touch points while using a mouse.
    assert page.evaluate('[innerWidth, innerHeight]') == [width, height]
    if width == 390:
        assert page.evaluate('navigator.maxTouchPoints > 0 && matchMedia("(pointer: coarse)").matches')
    else:
        assert page.evaluate('matchMedia("(pointer: fine)").matches')
    item = deployment(40 if index % 2 == 0 else 64)
    if width == 390:
        item['transport'] = 'git-build'
    previous = dict(item, id=str(uuid4()), run_id=str(uuid4()), state='succeeded', health='healthy',
                    revision=item['rollback_revision'], rollback_revision=None)
    good = receipt(item, previous, PATHS)
    endpoint = guard.prefix + item['id'] + '/rollback-changes'
    detail = page.locator('.j-deployment-detail')
    panel = detail.locator('[data-rollback-changes]')
    toggle = panel.locator('button[data-rollback-toggle]')
    retry = panel.locator('button[data-rollback-retry]')
    link = panel.locator('a[data-rollback-previous]')
    rows = panel.locator('[data-rollback-path]')
    alert = panel.get_by_role('alert')

    def inspect(stage=None):
        assert page.evaluate('''([secrets, paths, late]) => {
            const html = document.body.innerHTML;
            const storage = JSON.stringify([Object.entries(localStorage).filter(([k]) => k !== 'jewel_token'), sessionStorage]);
            return !secrets.some(s => html.includes(s) || storage.includes(s)) &&
                !paths.some(p => storage.includes(p)) && !html.includes(late) &&
                document.documentElement.scrollWidth <= innerWidth;
        }''', [sensitive, [*PATHS, LATE, LIMIT], LATE])
        if stage:
            assert panel.evaluate('''el => [el, ...el.querySelectorAll('a, button, p, dd, [data-rollback-path]')].every(n => {
                const r = n.getBoundingClientRect();
                return r.left >= -1 && r.right <= innerWidth + 1 && n.scrollWidth <= n.clientWidth + 1;
            })''')
            if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
                panel.screenshot(path=Path(folder) / f'rollback-changes-{lang}-{width}-{stage}.png', animations='disabled')
        guard.clean()

    def control(node):
        expect(node).to_be_visible()
        expect(node).to_be_enabled()
        expect(node).to_have_accessible_name(re.compile(r'\S'))
        box = node.bounding_box()
        assert box and min(box['width'], box['height']) >= 44

    def activate(node):
        control(node)
        node.evaluate('e => e.scrollIntoView({block:"center", behavior:"instant"})')
        if width == 390:
            node.tap()
        else:
            node.focus()
            expect(node).to_be_focused()
            page.keyboard.press('Enter')

    def cleared():
        expect(page.locator('[data-rollback-path], [data-rollback-previous]')).to_have_count(0)
        text = page.locator('body').text_content()
        assert all(path not in text for path in [*PATHS, LATE, LIMIT, 'other/service.py'])
        inspect()

    def closed():
        control(toggle)
        expect(toggle).to_have_accessible_name(labels['changedFiles'])
        expect(toggle).to_have_attribute('aria-expanded', 'false')
        expect(retry).to_have_count(0)
        expect(alert).to_have_count(0)
        cleared()

    def visit(target, action=None, eligible=True):
        url = base + '/#/deploys/' + target['id']
        guard.read(page, guard.prefix + target['id'], action or (lambda: page.goto(url)), target)
        expect(page).to_have_url(url)
        expect(page.locator('html')).to_have_attribute('lang', lang)
        for text in (target['id'], target['revision']):
            expect(detail.locator('dl').get_by_text(text, exact=True).first).to_be_visible()
        if eligible:
            closed()
        else:
            expect(page.locator('[data-rollback-changes], [data-rollback-toggle], [data-rollback-retry]')).to_have_count(0)
            cleared()

    def read(node, body, status=200):
        guard.read(page, endpoint, lambda: activate(node), body, status)
        if status != 401:
            expect(toggle).to_have_attribute('aria-expanded', 'true')

    def ready(paths, stage=None):
        expect(rows).to_have_count(len(paths))
        control(link)
        expect(link).to_have_attribute('href', '#/deploys/' + previous['id'])
        expect(link).to_contain_text(labels['previousDeployment'])
        expect(link).to_contain_text(previous['id'])
        expect(panel.locator('dt')).to_contain_text([labels['rollbackRevision'], labels['failedRevision']])
        expect(panel.locator('dd')).to_have_text([previous['revision'], item['revision']])
        expect(panel.get_by_role('status')).to_have_text(f"{labels['changedFiles']} ({len(paths)})")
        empty = panel.locator('[data-rollback-empty]')
        if paths:
            expect(empty).to_have_count(0)
            expect(rows.first).to_be_visible()
            expect(rows.last).to_be_visible()
        else:
            expect(empty).to_be_visible()
            expect(empty).to_have_text(labels['noneLabel'])
        expect(alert).to_have_count(0)
        expect(retry).to_have_count(0)
        assert sorted(rows.all_text_contents()) == sorted(paths)
        expect(panel.locator('em, img, script, iframe, [data-rollback-path] a')).to_have_count(0)
        inspect(stage)

    def failed(key='couldNotLoadDataTryAgain'):
        expect(alert).to_be_visible()
        expect(alert).to_have_text(labels[key])
        expect(retry).to_have_accessible_name(labels['retry'])
        expect(panel.locator('dd, [data-rollback-count], [data-rollback-empty]')).to_have_count(0)
        cleared()
        expect(panel).not_to_contain_text(previous['id'])

    if user != 'admin':
        # Give both restricted identities a complete detail including the Run.
        visit(item, eligible=False)
        visit(item, page.reload, eligible=False)
        return

    for excluded in list(ineligible(item))[index::len(CASES)]:
        visit(excluded, eligible=False)
    visit(item)
    read(toggle, good)
    ready(PATHS, 'files')
    if width == 1440:
        expect(toggle).to_be_focused()
        page.keyboard.press('Tab')
        expect(link).to_be_focused()
        page.keyboard.press('Escape')
        expect(toggle).to_be_focused()
    else:
        activate(toggle)
    closed()
    read(toggle, dict(good, paths=[]))
    ready([], 'empty')
    visit(item, page.reload)
    read(toggle, good)
    ready(PATHS)
    visit(previous, lambda: activate(link), eligible=False)
    visit(item, page.go_back)

    error = dict(code='request_failed', error=MARKER, message=MARKER, details=dict(http_status=503))
    read(toggle, error, 503)
    failed()
    control(retry)
    inspect('error')
    bad = list(invalid(good))
    for i in range(index, len(bad), len(CASES)):
        name, body = bad[i]
        print(f'  Reject {i + 1}/{len(bad)}: {name}', flush=True)
        read(retry, body)
        failed()
    read(retry, good, 201)
    failed()
    read(retry, dict(good, paths=MAX_PATHS))
    ready(MAX_PATHS)
    activate(toggle)
    closed()

    delay_json(page, endpoint)
    read(toggle, dict(good, paths=[LATE]))
    page.wait_for_function('() => !!window.releaseRollback')
    cleared()
    other = deployment(64 if len(item['revision']) == 40 else 40)
    visit(other)
    other_paths = ['other/service.py']
    other_previous = dict(previous, id=str(uuid4()), server_id=other['server_id'], revision=other['rollback_revision'])
    guard.read(page, guard.prefix + other['id'] + '/rollback-changes', lambda: activate(toggle),
               receipt(other, other_previous, other_paths))
    expect(rows).to_have_text(other_paths)
    page.evaluate('''async () => {
        window.releaseRollback();
        delete window.releaseRollback;
        await new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)));
    }''')
    expect(rows).to_have_text(other_paths)
    expect(link).to_have_attribute('href', '#/deploys/' + other_previous['id'])
    inspect()
    visit(item)
    read(toggle, dict(error, code='forbidden', details=dict(http_status=403)), 403)
    failed('inboxExpired')
    inspect('denied')
    read(retry, dict(error, code='not_found', details=dict(http_status=404)), 404)
    failed('inboxExpired')
    read(retry, good)
    ready(PATHS)
    link.focus()
    page.context.set_offline(True)
    try:
        failed('offline')
        expect(toggle).to_be_focused()
    finally:
        page.context.set_offline(False)
    page.wait_for_function('() => navigator.onLine')
    read(retry, good)
    ready(PATHS)
    if width == 390:
        # Drop the session from a second tab while the paths are still visible.
        with closing(page.context.new_page()) as tab:
            tab.goto(base + '/logo.svg')
            with page.expect_navigation():
                tab.evaluate("localStorage.removeItem('jewel_token')")
    else:
        activate(toggle)
        closed()
        read(toggle, None, 401)
    expect(login).to_be_visible()
    expect(panel).to_have_count(0)
    assert page.evaluate("localStorage.getItem('jewel_token') === null")
    cleared()


def main():
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    sensitive = [fixture['STATIC'], MARKER]
    assert len(LIMIT.encode()) == 1024 and len(MAX_PATHS) == 200
    with (fixture['instance'](extra_secrets=sensitive, config_text='[probes]\ninterval_seconds=0\n') as (directory, admin, password),
          closing(sqlite3.connect(directory / 'jewel.db')) as db, sync_playwright() as pw):
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        initial = api('admin/members', dict(username='operator'), admin, 201)['initial_password']
        member = api('auth/login', dict(username='operator', password=initial))['token']
        member_password = secrets.token_hex(24)
        sensitive.extend([admin, password, initial, member, member_password])
        api('auth/change-password', dict(username='operator', password=member_password), member)
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for index, (lang, width, height) in enumerate(CASES):
                for user in (('static', 'operator', 'admin') if lang == 'en' else ('admin',)):
                    print(f'V4 Chrome {user} {lang} {width}x{height}', flush=True)
                    storage = [dict(name='jewel_locale', value=lang)]
                    if user == 'static':
                        storage.append(dict(name='jewel_token', value=fixture['STATIC']))
                    with closing(browser.new_context(
                        viewport=dict(width=width, height=height), is_mobile=width == 390,
                        has_touch=width == 390, service_workers='block',
                        storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]),
                    )) as context:
                        page = context.new_page()
                        exercise(page, base, user, password if user == 'admin' else member_password, sensitive, index)
            for table in ('tasks', 'runs', 'deployments'):
                assert db.execute(f'SELECT count(*) FROM {table}').fetchone() == (0,)
        finally:
            browser.close()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    start = time.monotonic()
    try:
        with deadline():
            main()
    except (Exception, KeyboardInterrupt) as error:
        # Playwright errors may include the login DOM, request headers or raw responses.
        lines = [f.lineno for f in traceback.extract_tb(error.__traceback__) if Path(f.filename).name == Path(__file__).name]
        print(f'V4 Chrome failed: {type(error).__name__}, script lines {lines}', file=sys.stderr)
        sys.exit(1)
    print(f'V4 Chrome OK in {time.monotonic() - start:.1f}s (real local login, simulated deployment and rollback reads)')
