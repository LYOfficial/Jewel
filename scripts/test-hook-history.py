# SPDX-License-Identifier: GPL-3.0-or-later
"""B1: browse paused webhook history in Chrome against a disposable local Jewel.

Requires Git, OpenSSL, Playwright and an embedded-Web JEWEL_TEST_BINARY.
Set JEWEL_UI_SCREENSHOTS to retain masked views of the local fixtures.
"""

import json
import os
import re
import runpy
import secrets
import sqlite3
import sys
import time
import traceback
from contextlib import closing
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit
from urllib.request import ProxyHandler, build_opener, install_opener

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
CASES = [(lang, w, h) for lang in ('zh-CN', 'zh-TW', 'en') for w, h in ((1440, 900), (390, 844))]
EVENTS = dict(push='hooksPush', pr='pullRequests', review='reviews', run='runs', deploy='deployments', ping='hooksTest')
HOST = 'history.invalid'
PAYLOAD = 'private-hook-payload-' + secrets.token_hex(12)
MARKER = 'untrusted-response-' + secrets.token_hex(12)


def snapshot(db):
    return (db.execute('SELECT * FROM webhooks ORDER BY id').fetchall(),
            db.execute('SELECT * FROM webhook_deliveries ORDER BY seq').fetchall())


class History:
    def __init__(self, db, admin, sensitive):
        self.db = db
        repo = api('repositories', dict(owner='admin', name='hooks'), admin, 201)['repository']['id']
        other = api('repositories', dict(owner='admin', name='neighbor'), admin, 201)['repository']['id']
        self.path = f'repositories/{repo}/webhooks'

        def create(host):
            path = secrets.token_hex(24)
            request = dict(url=f'https://{host}/{path}', events=list(EVENTS)[:-1])
            receipt = api(self.path, request, admin, 201)
            sensitive.extend([path, receipt['secret']])
            with db:
                assert db.execute('UPDATE webhooks SET paused=1 WHERE id=?', (receipt['id'],)).rowcount == 1
            return receipt['id']

        # No event is fired. Only insert terminal rows, and only after both hooks are paused.
        self.hook = create(HOST)
        self.sibling = create('sibling.invalid')
        self.endpoint = f'{self.path}/{self.hook}/deliveries'
        with db:
            self.foreign = self.insert(self.sibling, 0)
        initial = api('admin/members', dict(username='observer'), admin, 201)['initial_password']
        member = api('auth/login', dict(username='observer', password=initial))['token']
        password = secrets.token_hex(24)
        sensitive.extend([initial, member, password])
        api('auth/change-password', dict(username='observer', password=password), member)
        assert api('auth/me', token=member)['identity']['is_superadmin'] is False
        for path, token, status in ((self.endpoint, fixture['STATIC'], 403),
                                    (self.endpoint, member, 403),
                                    (self.endpoint.replace(repo, other), admin, 404),
                                    (self.endpoint + '?before=' + self.foreign['id'], admin, 404)):
            error = api(path, token=token, status=status)
            assert not {'items', 'hook_id', 'next_before'} & error.keys()
            assert all(value not in json.dumps(error) for value in [*sensitive, PAYLOAD, self.foreign['id']])
        api('auth/logout', {}, member, 204)

    def insert(self, hook, n):
        failed = n % 3 != 0
        status = (503 if n % 2 else None) if failed else 204
        error = ('http' if status else 'destination') if failed else None
        row = dict(id=secrets.token_hex(16), event=list(EVENTS)[n % len(EVENTS)],
                   created_at=f'2026-12-10 08:{n:02}:00', state='failed' if failed else 'delivered',
                   attempts=5 if failed else 1 + n % 4, status=status, error=error)
        self.db.execute('''INSERT INTO webhook_deliveries(hook,payload,id,event,created_at,state,attempts,status,error)
                           VALUES(:hook,:payload,:id,:event,:created_at,:state,:attempts,:status,:error)''',
                        dict(row, hook=hook, payload=json.dumps(dict(private=PAYLOAD))))
        return row

    def seed(self):
        with self.db:
            self.db.execute('DELETE FROM webhook_deliveries WHERE hook=?', (self.hook,))
            self.rows = [self.insert(self.hook, i) for i in range(1, 48)][::-1]
            self.saved = snapshot(self.db)

    def append(self):
        with self.db:
            assert snapshot(self.db) == self.saved
            self.rows.insert(0, self.insert(self.hook, 49))
            self.saved = snapshot(self.db)

    def expire(self, cursor):
        with self.db:
            assert snapshot(self.db) == self.saved
            assert self.db.execute('DELETE FROM webhook_deliveries WHERE hook=? AND id=?',
                                   (self.hook, cursor)).rowcount == 1
            self.rows = [r for r in self.rows if r['id'] != cursor]
            self.saved = snapshot(self.db)


def activate(control):
    page = control.page
    expect(control).to_be_visible()
    expect(control).to_be_enabled()
    if control.evaluate("el => el.matches('button')"):
        expect(control).to_have_accessible_name(re.compile(r'\S'))
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    if page.viewport_size['width'] == 390:
        box = control.bounding_box()
        assert min(box['width'], box['height']) >= 44
        control.tap()
    else:
        control.focus()
        expect(control).to_be_focused()
        assert control.evaluate('el => el.tabIndex >= 0')
        page.keyboard.press('Enter')


def private_json(response, sensitive, status=200):
    assert response.request.method == 'GET' and response.status == status
    assert response.headers['cache-control'] == 'private, no-store'
    text = response.text()
    assert all(value not in text for value in [*sensitive, PAYLOAD])
    return response.json()


def delay_json(page, url):
    # Hold a real, fully parsed response so AbortController alone cannot win this race.
    page.evaluate('''url => {
        const original = window.fetch;
        window.fetch = async (input, init) => {
            if (new URL(input, location.href).href !== url) return original(input, init);
            window.fetch = original;
            const response = await original(input, init);
            const read = response.json.bind(response);
            response.json = async () => {
                const parsed = await read();
                await new Promise(resolve => { window.releaseHistory = resolve; });
                return parsed;
            };
            return response;
        };
    }''', url)


def release_json(page):
    page.evaluate('''async () => {
        window.releaseHistory();
        delete window.releaseHistory;
        await new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)));
    }''')


def broken_pages(good, sibling, before):
    rows = good['items']
    yield dict(good, hook_id=sibling)
    yield dict(good, failed=True)
    yield dict(good, failed=0)
    yield dict(good, payload=MARKER)
    yield dict(good, next_before=rows[0]['id'])
    yield dict(good, next_before=None)
    yield dict(good, items=rows[1:])
    yield dict(good, items=[dict(rows[0], id=secrets.token_hex(16)), *rows])
    for row in (rows[1], dict(rows[0], id=before), dict(rows[0], id='A' * 32), dict(rows[0], event=MARKER),
                dict(rows[0], attempts=6), dict(rows[0], attempts=True), dict(rows[0], state=MARKER),
                dict(rows[0], status=99), dict(rows[0], error=MARKER), dict(rows[0], created_at=MARKER),
                dict(rows[0], payload=MARKER), {k: v for k, v in rows[0].items() if k != 'status'}):
        yield dict(good, items=[row, *rows[1:]])


def exercise(page, history, base, password, sensitive, index):
    lang, width, _ = CASES[index]
    m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    page.set_default_timeout(12000)
    hooks = base + '/api/v1/' + history.path
    endpoint = base + '/api/v1/' + history.endpoint
    requests, errors = [], []
    token = ''

    def guard(route):
        request = route.request
        if not request.url.startswith(base + '/') or any(s in request.url for s in [*sensitive, PAYLOAD]):
            errors.append('unexpected origin or sensitive URL')
            return route.abort()
        if '/webhooks' in request.url and (request.method != 'GET' or
                                          request.headers.get('authorization') != 'Bearer ' + token or
                                          request.url.split('?')[0] not in (hooks, endpoint)):
            errors.append('unexpected webhook request')
            return route.abort()
        route.continue_()

    def observe(request):
        if '/webhooks' in request.url:
            requests.append(request.url)
            if request.method != 'GET' or request.headers.get('authorization') != 'Bearer ' + token:
                errors.append('unexpected mutation or session')

    page.on('request', observe)
    page.on('pageerror', lambda _: errors.append('page error'))
    page.on('console', lambda msg: errors.append('sensitive console') if any(
        s in msg.text for s in [*sensitive, PAYLOAD]) else None)
    page.route('**/*', guard)
    page.goto(base)
    page.locator('[autocomplete=username]').fill('admin')
    page.locator('[autocomplete=current-password]').fill(password)
    with page.expect_response(base + '/api/v1/auth/login') as login:
        activate(page.locator('form button[type=submit]'))
    assert login.value.status == 200
    token = login.value.json()['token']
    sensitive.append(token)
    page.locator('aside nav').wait_for(state='attached')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    assert page.evaluate('innerWidth') == width
    if width == 390:
        assert page.evaluate('navigator.maxTouchPoints > 0')

    panel = page.locator('#repo-hooks')
    article = panel.locator('article').filter(has_text=HOST)
    summary = article.locator('details summary')
    current = article.locator('[data-hook-page]')
    rows = current.locator('[data-delivery-id]')
    refresh = panel.get_by_role('button', name=m['refresh'], exact=True)

    def control(action):
        return article.locator(f'[data-hook-history="{action}"]')

    def inspect(anchor=None, phase=None):
        assert not errors, errors
        ids = [r['id'] for r in history.rows] + [history.foreign['id']]
        assert page.evaluate('''([sensitive, ids, token]) => {
            const storage = JSON.stringify([localStorage, sessionStorage]);
            const html = document.body.innerHTML;
            return !html.includes(token) && !sensitive.some(s => html.includes(s) || storage.includes(s)) &&
                !ids.some(id => storage.includes(id)) && document.documentElement.scrollWidth <= innerWidth;
        }''', [[s for s in sensitive if s != token] + [PAYLOAD], ids, token])
        assert panel.evaluate('''el => el.scrollWidth <= el.clientWidth + 1 &&
            [...el.querySelectorAll('[data-hook-history],[data-hook-page],[data-delivery-id]')].every(node => {
                const b = node.getBoundingClientRect();
                return !b.width || (b.x >= -1 && b.right <= innerWidth + 1 &&
                    node.scrollWidth <= node.clientWidth + 1 && (innerWidth > 390 ||
                    !node.hasAttribute('data-hook-history') || Math.min(b.width,b.height) >= 44));
            })''')
        if phase and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
            anchor.evaluate("el => el.scrollIntoView({block:'center'})")
            page.screenshot(path=Path(folder) / f'hook-history-{lang}-{width}-{phase}.png', animations='disabled',
                            mask=[page.locator('input,textarea')])

    def settings(action='visit'):
        start = len(requests)
        with page.expect_response(hooks) as response:
            if action == 'reload':
                page.reload()
            elif action == 'refresh':
                activate(refresh)
            else:
                page.goto(base + '/#/r/admin~hooks/settings')
        result = private_json(response.value, sensitive)
        items = {item['id']: item for item in result['items']}
        assert set(items) == {history.hook, history.sibling}
        assert all(item['paused'] is True and item['pending'] == 0 for item in items.values())
        assert items[history.sibling]['recent'] == [history.foreign]
        assert items[history.hook]['recent'] == history.rows[:20]
        expect(page.locator('html')).to_have_attribute('lang', lang)
        expect(summary).to_have_text(m['hooksHistory'])
        expect(article).to_contain_text(m['terms']['paused'])
        expect(current).to_have_count(0)
        if not article.locator('details').evaluate('el => el.open'):
            activate(summary)
        expect(control('open')).to_have_accessible_name(m['viewAll'])
        expect(control('open')).to_have_attribute('aria-expanded', 'false')
        ids = article.locator('details code').all_inner_texts()
        assert ids == [row['id'] for row in history.rows[:20]]
        if width == 1440:
            summary.focus()
            page.keyboard.press('Tab')
            expect(control('open')).to_be_focused()
        assert requests[start:] == [hooks]
        inspect()

    def validate(response, expected):
        value = private_json(response, sensitive)
        assert json.dumps(value, sort_keys=True) == json.dumps(expected, sort_keys=True)

    def listing(expected, phase=None):
        items = expected['items']
        expect(current).to_be_visible()
        expect(control('close')).to_have_attribute('aria-expanded', 'true')
        expect(rows.first).to_have_attribute('data-delivery-id', items[0]['id'])
        expect(rows).to_have_count(len(items))
        texts = rows.evaluate_all('''(nodes, dates) => nodes.map((node, i) => {
            const date = new Date(dates[i].replace(' ', 'T') + 'Z');
            if (node.querySelector('time')?.dateTime !== date.toISOString()) throw Error('delivery time');
            return [node.dataset.deliveryId, node.innerText,
                date.toLocaleString(document.documentElement.lang, {hour12: false})];
        })''', [item['created_at'] for item in items])
        for item, (delivery, text, timestamp) in zip(items, texts, strict=True):
            assert delivery == item['id'] and delivery in text
            state = 'success' if item['state'] == 'delivered' else item['state']
            assert m['terms'][state] in text and m[EVENTS[item['event']]] in text
            assert m['hooksAttempt'].format(item['attempts']) in text
            assert ' '.join(timestamp.split()) in ' '.join(text.split())
            if item['status']:
                assert f"HTTP {item['status']}" in text
            else:
                assert item['error'] == 'destination' and f"{m['findingError']}: destination" in text
        expect(control('failed')).to_have_attribute('aria-pressed', str(expected['failed']).lower())
        expect(control('all')).to_have_attribute('aria-pressed', str(not expected['failed']).lower())
        assert control('older').is_enabled() == ('next_before' in expected)
        expect(control('retry')).to_have_count(0)
        inspect(rows.first, phase)

    def receipt(source, failed=False):
        value = dict(hook_id=history.hook, failed=failed, items=source[:20])
        if len(source) > 20:
            value['next_before'] = source[19]['id']
        return value

    def read(action, expected, before=None, phase=None, number=1):
        query = [('state', 'failed')] if expected['failed'] else []
        if before:
            query.append(('before', before))
        start = len(requests)
        with page.expect_response(lambda r: r.url.split('?')[0] == endpoint) as received:
            activate(control(action))
        raw_query = urlsplit(received.value.url).query
        if query:
            assert sorted(parse_qsl(raw_query, keep_blank_values=True, strict_parsing=True)) == sorted(query)
        else:
            assert received.value.url == endpoint
        validate(received.value, expected)
        listing(expected, phase)
        expect(current.get_by_role('status')).to_have_text(m['auditPage'].format(number, len(expected['items'])))
        assert requests[start:] == [received.value.url]
        return expected.get('next_before')

    def delay_older(cursor):
        delayed = endpoint + '?before=' + cursor
        delay_json(page, delayed)
        with page.expect_response(delayed) as pending:
            activate(control('older'))
        validate(pending.value, receipt(history.rows[20:]))
        page.wait_for_function('() => !!window.releaseHistory')
        expect(current.get_by_role('status')).to_have_text(m['loadingHistory'])
        expect(control('older')).to_be_disabled()
        expect(rows).to_have_count(0)

    def mock(action, url, status, body):
        start = len(requests)
        page.route(url, lambda route: route.fulfill(status=status, json=body), times=1)
        with page.expect_response(url) as response:
            activate(control(action))
        assert response.value.status == status and requests[start:] == [url]
        if status != 403:
            expect(current.get_by_role('alert')).to_contain_text(m['couldNotLoadDataTryAgain'])
            expect(control('retry')).to_have_accessible_name(m['retry'])
            expect(rows).to_have_count(0)
            expect(control('older')).to_be_disabled()
            if width == 1440:
                expect(control('retry')).to_be_focused()
            inspect()

    settings()
    original = history.rows.copy()
    before = read('open', receipt(original))
    for action, label in [('all', m['all']), ('failed', m['terms']['failed']), ('older', m['inboxNext']),
                          ('latest', m['latestJobs']), ('close', m['close'])]:
        expect(control(action)).to_have_accessible_name(label)
    history.append()
    second = endpoint + '?before=' + before
    good = receipt(original[20:])
    failure = dict(code='request_failed', error=MARKER, message=MARKER, details=dict(http_status=503))
    mock('older', second, 503, failure)
    inspect(control('retry'), 'retry')
    for bad in list(broken_pages(good, history.sibling, before))[index::len(CASES)]:
        mock('retry', second, 200, bad)
    tail = read('retry', good, before, 'older', number=2)
    read('older', receipt(original[40:]), tail, number=3)
    cursor = read('latest', receipt(history.rows))
    failed = [item for item in history.rows if item['state'] == 'failed']
    delay_older(cursor)
    cursor = read('failed', receipt(failed, True))
    release_json(page)
    listing(receipt(failed, True))
    read('older', receipt(failed[20:], True), cursor, 'failed', number=2)
    # The page identity alone is insufficient if a successful row slips through the failed filter.
    mock('latest', endpoint + '?state=failed', 200, receipt(history.rows, True))
    read('retry', receipt(failed, True))
    cursor = read('all', receipt(history.rows))

    # Simulate retention deleting a boundary, then let the real server resolve the cursor.
    history.expire(cursor)
    with page.expect_response(endpoint + '?before=' + cursor) as expired:
        activate(control('older'))
    error = private_json(expired.value, sensitive, 404)
    assert 'items' not in error
    expect(current.get_by_role('alert')).to_have_text(m['inboxExpired'])
    expect(rows).to_have_count(0)
    expect(control('retry')).to_have_count(0)
    if width == 1440:
        expect(control('latest')).to_be_focused()
    read('latest', receipt(history.rows))
    settings('reload')

    cursor = read('open', receipt(history.rows))
    count = len(requests)
    activate(control('close'))
    expect(current).to_have_count(0)
    expect(control('open')).to_be_visible()
    assert len(requests) == count
    read('open', receipt(history.rows))
    delay_older(cursor)
    denial = dict(code='forbidden', error=MARKER, message=MARKER, details=dict(http_status=403))
    mock('failed', endpoint + '?state=failed', 403, denial)
    expect(panel.get_by_role('alert')).to_have_text(m['accessDenied'])
    expect(panel.locator('article')).to_have_count(0)
    if width == 1440:
        expect(refresh).to_be_focused()
    release_json(page)
    expect(panel.locator('article')).to_have_count(0)
    html = panel.inner_html()
    assert not any(item['id'] in html for item in [*history.rows, history.foreign])
    inspect(panel.get_by_role('alert'), 'denied')

    # Re-enter with a valid session, then revoke that exact browser token before its next read.
    settings('refresh')
    read('open', receipt(history.rows))

    def revoke(route):
        api('auth/logout', {}, token, 204)
        route.fallback()

    delayed = endpoint + '?before=' + cursor
    page.route(delayed, revoke, times=1)
    with page.expect_response(delayed) as revoked:
        activate(control('older'))
    assert private_json(revoked.value, sensitive, 401)['code'] == 'authentication_required'
    expect(page.locator('[autocomplete=current-password]')).to_be_visible()
    expect(panel).to_have_count(0)
    assert page.evaluate('''ids => !localStorage.getItem('jewel_token') &&
        !ids.some(id => JSON.stringify([document.body.innerHTML, localStorage, sessionStorage]).includes(id))''',
                         [r['id'] for r in history.rows] + [token, PAYLOAD, MARKER])
    assert not errors, errors


def main():
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    install_opener(build_opener(ProxyHandler({})))
    sensitive = [fixture['STATIC'], MARKER]
    with (fixture['instance'](extra_secrets=sensitive) as (directory, admin, password),
          closing(sqlite3.connect(directory / 'jewel.db')) as db, sync_playwright() as pw):
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        sensitive.extend([admin, password])
        history = History(db, admin, sensitive)
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for index, (lang, width, height) in enumerate(CASES):
                print(f'B1 Chrome {lang} {width}x{height}', flush=True)
                history.seed()
                storage = [dict(name='jewel_locale', value=lang)]
                page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                                        is_mobile=width == 390, has_touch=width == 390,
                                        storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                try:
                    exercise(page, history, base, password, sensitive, index)
                finally:
                    page.context.close()
                assert snapshot(db) == history.saved
            assert PAYLOAD.encode() not in (directory / 'server.log').read_bytes()
        finally:
            browser.close()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    start = time.monotonic()
    try:
        main()
    except Exception as error:
        # Keep response bodies, credentials and the login DOM out of diagnostics.
        frames = traceback.extract_tb(error.__traceback__)
        lines = [f'{Path(f.filename).name}:{f.lineno}' for f in frames if Path(f.filename).resolve().parent == ROOT / 'scripts']
        print(f'B1 Chrome failed: {type(error).__name__}, {lines}', file=sys.stderr)
        sys.exit(1)
    print(f'B1 Chrome OK in {time.monotonic() - start:.1f}s: retained deliveries, filters, retries and revocation')
