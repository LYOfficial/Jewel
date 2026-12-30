# SPDX-License-Identifier: GPL-3.0-or-later
"""C1: browse private Git checkpoints with a real local Jewel login and Chrome.

Requires Git, OpenSSL, Playwright and an embedded-Web JEWEL_TEST_BINARY.
JEWEL_UI_SCREENSHOTS optionally saves views of the disposable fixture.
"""

import json
import os
import re
import runpy
import sqlite3
import subprocess
import sys
import time
import traceback
from contextlib import closing
from pathlib import Path
from urllib.request import ProxyHandler, build_opener, install_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright

from read_checkpoint import open_copy

ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
CASES = [(lang, w, h) for lang in ('zh-CN', 'zh-TW', 'en') for w, h in ((1440, 900), (390, 844))]
MARKER = 'unconfirmed-checkpoint-content'


def bundle(run, source, number):
    usage = dict(input_tokens=number, output_tokens=4)
    events = [('run.started', dict(prompt='Review')), ('message', dict(text=f'Private record {number:03}')),
              ('run.finished', dict(steps=1, usage=usage))]
    transcript = ''.join(json.dumps(dict(run_id=run, kind=k, data=v)) + '\n' for k, v in events)
    return {'plan.md': f'Private plan {number:03} · 检查点回放', 'transcript.ndjson': transcript, 'tools.ndjson': '',
            'manifest.json': json.dumps(dict(run_id=run, role='coder', business_commit=source, redactions=0)),
            'usage.json': json.dumps(usage)}


def commit(ref, number, message, files, parent=None):
    # fast-import counts UTF-8 bytes, including on Windows.
    def data(text):
        return f'data {len(text.encode())}\n{text}\n'

    commands = f'commit {ref}\ncommitter Jewel <fixture@localhost> {1797000000 + number} +0000\n' + data(message)
    if parent:
        commands += f'from {parent}\n'
    for name, text in files.items():
        commands += f'M 100644 inline {name}\n' + data(text)
    return commands + '\n'


class Chain:
    def __init__(self, directory, admin):
        api('repositories', dict(owner='admin', name='pages'), admin, 201)
        self.repo = directory / 'repos/admin/pages.git'

        def new_run(title):
            task = api('tasks', dict(owner='admin', repository='pages', title=title), admin, 201)['id']
            return api(f'tasks/{task}/runs', {}, admin, 201)['id']

        self.empty = new_run('Empty history')
        self.run = new_run('Review checkpoints')
        self.ref = 'refs/jewel/runs/' + self.run
        self.path = f'runs/{self.run}/checkpoints/'
        branch = 'agent/' + self.run
        self.git('fast-import', '--quiet', data=commit('refs/heads/main', 0, 'Base', {'review.txt': 'before\n'}) +
                 commit('refs/heads/' + branch, 1, 'Change', {'review.txt': 'after\n'}, 'refs/heads/main'))
        self.source = self.git('rev-parse', 'refs/heads/' + branch)
        files = bundle(self.run, self.source, 1)
        files['plan.md'] = fixture['STATIC']
        body = dict(business_commit=self.source, files=[dict(path=k, content=v) for k, v in files.items()])
        self.first = api(self.path[:-1], body, admin, 201)['commit_id']
        self.original = api(self.path + self.first, token=admin)['files']
        assert self.original['plan.md'] == '[REDACTED]' and json.loads(self.original['manifest.json'])['redactions'] == 1
        self.pr = api('pull-requests', dict(owner='admin', repository='pages', title='Review', body='Review plans',
                                            source_branch=branch, target_branch='main'), admin, 201)['id']
        # Only seed the scheduler binding and publication event, as in test-web-feedback.py.
        event = json.dumps(dict(kind='agent.published', pull_request_id=self.pr, source_oid=self.source))
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute("INSERT INTO agent_dispatch(run_id,pr_id,phase) VALUES(?,?,'review')", (self.run, self.pr))
            db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (self.run,))
            db.execute("INSERT INTO run_events(run_id,sequence,state,message) SELECT ?,max(sequence)+1,'PrCreated',? "
                       "FROM run_events WHERE run_id=?", (self.run, event, self.run))
        self.ids = [self.first]
        self.append(102)
        page = api(self.path + 'history?limit=101', token=admin)
        assert page['head'] == self.ids[0] and page['next_offset'] == 100
        assert [item['id'] for item in page['items']] == self.ids[:100]
        tail = api(self.path + f'history?head={self.ids[0]}&offset=100&limit=100', token=admin)
        assert 'next_offset' not in tail and [item['id'] for item in tail['items']] == self.ids[100:]
        assert api('pull-requests/' + self.pr, token=admin)['publication']['checkpoint'] == self.first

    def git(self, *args, data=''):
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
        env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)
        return subprocess.check_output(['git', *args], cwd=self.repo, env=env, input=data.encode(),
                                       timeout=20, stderr=subprocess.PIPE).decode().strip()

    def append(self, count):
        # Moving only the private ref isolates pagination from the run's live event stream.
        start = len(self.ids) + 1
        commands = ''.join(commit(self.ref, n, 'Checkpoint for ' + self.source, bundle(self.run, self.source, n),
                                  self.ids[0] if n == start else None) for n in range(start, start + count))
        self.git('fast-import', '--quiet', data=commands)
        latest = self.git('rev-list', self.ref).splitlines()
        assert latest[count:] == self.ids and self.source not in latest
        self.ids = latest


def activate(control):
    page = control.page
    expect(control).to_be_enabled()
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    if page.viewport_size['width'] == 390:
        box = control.bounding_box()
        assert min(box['width'], box['height']) >= 44
        control.tap()
    else:
        control.focus()
        expect(control).to_be_focused()
        assert control.evaluate('el => el.tabIndex >= 0 && !el.hidden')
        page.keyboard.press('Enter')


def inspect(panel, phase=None):
    page = panel.page
    assert panel.evaluate('''(el, marker) => {
        const controls = [...el.querySelectorAll('button,select,pre,[role=alert]')];
        return !document.body.innerHTML.includes(marker) &&
            !JSON.stringify([localStorage, sessionStorage]).includes(marker) &&
            document.documentElement.scrollWidth <= innerWidth && el.scrollWidth <= el.clientWidth + 1 &&
            controls.every(node => {
                const box = node.getBoundingClientRect();
                return box.left >= -1 && box.right <= innerWidth + 1 &&
                    (!node.matches('button,[role=alert]') || node.scrollWidth <= node.clientWidth + 1) &&
                    (innerWidth > 390 || !node.matches('select,button') || Math.min(box.width,box.height) >= 44);
            });
    }''', MARKER)
    if phase and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
        lang = page.locator('html').get_attribute('lang')
        width = page.viewport_size['width']
        panel.evaluate("el => el.scrollIntoView({block:'center'})")
        page.screenshot(path=Path(folder) / f'checkpoint-pages-{lang}-{width}-{phase}.png', animations='disabled',
                        mask=[page.locator('input,textarea')])


def real(response):
    assert response.status == 200 and response.request.method == 'GET'
    assert response.headers['cache-control'] == 'private, no-store'
    return response.json()


def check_history(response, run, ids, offset):
    result = real(response)
    expected = dict(run_id=run, head=ids[0], items=result['items'])
    if len(ids) > offset + 50:
        expected['next_offset'] = offset + 50
    assert result == expected and [item['id'] for item in result['items']] == ids[offset:offset + 50]
    assert 'next_offset' not in result or type(result['next_offset']) is int
    return result


def broken_pages(good, other_run, wrong_head, previous):
    rows = good['items']
    for bad in (None, '100', True, 50, 99, 101, 2**53):
        yield dict(good, next_offset=bad)
    yield dict(good, run_id=other_run)
    yield dict(good, head=wrong_head)
    yield dict(good, head=rows[0]['id'])
    yield dict(good, items=rows[:-1])
    yield dict(run_id=good['run_id'], head=good['head'], items=[])
    yield dict(good, items=[*rows, dict(rows[0], id=wrong_head)])
    for row in (None, rows[1], previous, dict(rows[0], id=good['head']), dict(rows[0], id='BAD'),
                dict(rows[0], authored_at='broken')):
        yield dict(good, items=[row, *rows[1:]])


def exercise(page, chain, base, password, secrets, index):
    lang, width, _ = CASES[index]
    m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    page.set_default_timeout(12000)
    errors, requests = [], []
    copies = []
    passphrase = 'Jewel 封存 ' + uuid4().hex
    secrets.append(passphrase)
    page.on('download', lambda download: copies.append(download))
    page.on('pageerror', lambda _: errors.append('page error'))
    prefix = base + '/api/v1/' + chain.path
    history = prefix + 'history'
    ids = chain.ids.copy()
    pinned = f'{history}?head={ids[0]}&offset='
    second = pinned + '50'

    def observe(request):
        if request.url.startswith('blob:' + base + '/'):
            return
        if not request.url.startswith(base + '/') or any(secret in request.url for secret in secrets):
            errors.append('unexpected origin or credential in URL')
        if passphrase.encode() in (request.post_data_buffer or b'') or passphrase in str(request.headers):
            errors.append('unexpected passphrase')
        if request.url.startswith(prefix):
            requests.append(request.url)
            if request.method != 'GET' or request.headers.get('authorization') != 'Bearer ' + token:
                errors.append('unexpected write or session')

    token = ''
    page.on('request', observe)
    page.goto(base)
    page.locator('[autocomplete=username]').fill('admin')
    page.locator('[autocomplete=current-password]').fill(password)
    with page.expect_response(base + '/api/v1/auth/login') as login:
        activate(page.locator('form button[type=submit]'))
    assert login.value.status == 200
    token = login.value.json()['token']
    secrets.append(token)
    page.locator('aside nav').wait_for(state='attached')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    assert page.evaluate('innerWidth') == width
    # Windows desktops can also expose touch. Exercise the keyboard directly there.
    if width == 390:
        assert page.evaluate('navigator.maxTouchPoints > 0')

    tab = page.locator('.j-run-tabs').get_by_role('button', name=m['checkpointsTab'], exact=True)
    panel = page.locator('.j-run-body').get_by_role('region', name=m['checkpointsTab'], exact=True)
    picker = panel.get_by_label(m['selectCheckpoint'], exact=True)
    file = panel.get_by_label(m['snapshotFile'], exact=True)
    text = panel.locator('pre')
    older = panel.locator('button[data-checkpoint-page=older]')
    newer = panel.locator('button[data-checkpoint-page=newer]')
    latest = panel.locator('button[data-checkpoint-page=latest]')
    alert = panel.get_by_role('alert')
    retry = alert.get_by_role('button', name=m['retry'], exact=True)
    status = panel.get_by_role('status')

    def files(oid):
        if oid == chain.first:
            return chain.original
        return bundle(chain.run, chain.source, len(chain.ids) - chain.ids.index(oid))

    def replay(oid, name='plan.md'):
        expect(picker).to_have_value(oid)
        expect(file).to_have_value(name)
        expect(text).to_be_visible()
        assert text.text_content() == (files(oid)[name] or m['emptyFile'])

    def listing(snapshot, offset, selected, name='plan.md', phase=None):
        expect(status).to_have_text(m['historyPage'].format(offset // 50 + 1))
        expect(alert).to_have_count(0)
        expect(older).to_have_accessible_name(m['inboxNext'])
        expect(newer).to_have_accessible_name(m['inboxPrevious'])
        rows = snapshot[offset:offset + 50]
        expected = rows if selected in rows else [selected, *rows]
        expect(picker.locator('option')).to_have_count(len(expected))
        assert picker.evaluate('el => Array.from(el.options, o => o.value)') == expected
        assert picker.evaluate('el => Array.from(el.options).every(o => o.text.includes(o.value.slice(0,8)))')
        assert older.is_enabled() == (offset + 50 < len(snapshot)) and newer.is_enabled() == (offset > 0)
        replay(selected, name)
        inspect(panel, phase)

    def turn(button, offset, selected, filename='plan.md', phase=None):
        start = len(requests)
        url = pinned + str(offset)
        with page.expect_response(url) as read:
            activate(button)
        check_history(read.value, chain.run, ids, offset)
        listing(ids, offset, selected, filename, phase)
        if width == 1440:
            expect(picker).to_be_focused()
        assert requests[start:] == [url]

    def read_files(response, oid):
        assert real(response) == dict(run_id=chain.run, commit=oid, files=files(oid))

    page.goto(base + '/#/run/' + chain.empty)
    with page.expect_response(base + f'/api/v1/runs/{chain.empty}/checkpoints/history') as empty:
        activate(tab)
    assert real(empty.value) == dict(run_id=chain.empty, head=None, items=[])
    expect(panel.get_by_text(m['noCheckpoints'], exact=True)).to_be_visible()
    expect(panel.locator('select,pre,[data-checkpoint-page]')).to_have_count(0)

    with page.expect_response(base + f'/api/v1/runs/{chain.run}'):
        page.goto(base + '/#/run/' + chain.run)
    with page.expect_response(history) as initial, page.expect_response(prefix + ids[0]) as current:
        activate(tab)
    first_page = check_history(initial.value, chain.run, ids, 0)
    read_files(current.value, ids[0])
    listing(ids, 0, ids[0])
    assert requests == [history, prefix + ids[0]]
    # A new private tip between reads must not shift the boundary at item 51.
    chain.append(1)
    assert chain.ids[1:] == ids
    good = api(chain.path + f'history?head={ids[0]}&offset=50', token=token)
    assert good['next_offset'] == 100 and [r['id'] for r in good['items']] == ids[50:100]
    held = []
    page.route(second, lambda route: held.append(route), times=1)
    with page.expect_request(second):
        if width == 1440:
            picker.focus()
            page.keyboard.press('Shift+Tab')
            expect(older).to_be_focused()
            assert older.evaluate("el => el.matches(':focus-visible') && getComputedStyle(el).outlineStyle !== 'none'")
            page.keyboard.press('Space')
        else:
            activate(older)
    expect(status).to_have_text(m['loadingHistory'])
    expect(newer).to_be_disabled()
    expect(older).to_be_disabled()
    replay(ids[0])
    if width == 1440:
        expect(picker).to_be_focused()
    with page.expect_response(second) as failed:
        held.pop().fulfill(status=503, json=dict(code='request_failed', message=MARKER, error=MARKER,
                                               details=dict(http_status=503)))
    assert failed.value.status == 503
    expect(retry).to_be_visible()
    expect(alert).to_contain_text(m['errors']['request_failed'])
    if width == 1440:
        expect(retry).to_be_focused()
    replay(ids[0])
    inspect(panel, 'retry')

    # Split invalid receipts over the six cases; keep the exact request and the selected replay on retry.
    broken = list(broken_pages(good, chain.empty, chain.source, first_page['items'][-1]))[index::len(CASES)]
    for bad in broken:
        if bad['items']:
            bad['items'] = [*bad['items'][:-1], dict(bad['items'][-1], subject=MARKER)]
        page.route(second, lambda route, *, value=bad: route.fulfill(json=value), times=1)
        with page.expect_response(second):
            activate(retry)
        expect(alert).to_contain_text(m['couldNotLoadDataTryAgain'])
        expect(picker.locator('option')).to_have_count(1)
        expect(older).to_be_disabled()
        replay(ids[0])
        inspect(panel)
    with page.expect_response(second) as recovered:
        activate(retry)
    assert check_history(recovered.value, chain.run, ids, 50) == good
    listing(ids, 50, ids[0])
    assert requests[2:] == [second] * (len(broken) + 2)
    if width == 1440:
        expect(picker).to_be_focused()

    # The 51st record is distinct from both the displayed head and the PR's original snapshot.
    early = ids[50]
    invalid = dict(run_id=chain.run, commit=ids[49], files={**files(early), 'plan.md': MARKER})
    page.route(prefix + early, lambda route: route.fulfill(json=invalid), times=1)
    with page.expect_response(prefix + early):
        picker.select_option(early)
    expect(alert).to_contain_text(m['couldNotLoadDataTryAgain'])
    expect(text).to_have_count(0)
    inspect(panel)
    with page.expect_response(prefix + early) as saved:
        activate(retry)
    read_files(saved.value, early)
    listing(ids, 50, early, phase='early')
    for name in ('manifest.json', 'usage.json', 'tools.ndjson', 'transcript.ndjson'):
        file.select_option(name)
        replay(early, name)
    turn(older, 100, early, 'transcript.ndjson', 'last')
    with page.expect_response(prefix + chain.first) as oldest:
        picker.select_option(chain.first)
    read_files(oldest.value, chain.first)
    replay(chain.first, 'transcript.ndjson')
    file.select_option('plan.md')
    replay(chain.first)
    turn(newer, 50, chain.first)
    turn(newer, 0, chain.first)
    expect(latest).to_have_accessible_name(m['latestJobs'])
    if index == 0:
        # Return to Latest while page two is pending. A late denial for
        # the superseded request must not tear down the newly authorized page.
        page.route(second, lambda route: held.append(route), times=1)
        with page.expect_request(second):
            activate(older)
        expect(status).to_have_text(m['loadingHistory'])
    with page.expect_response(history) as refreshed:
        activate(latest)
    check_history(refreshed.value, chain.run, chain.ids, 0)
    if index == 0:
        held.pop().fulfill(status=403, json=dict(error='forbidden'))
    listing(chain.ids, 0, chain.first)
    assert requests.count(history) == 2 and requests.count(prefix + chain.first) == 1

    # Reject either half of the private view: an earlier successful sibling must disappear too.
    denied_url = f'{history}?head={chain.ids[0]}&offset=50' if width == 1440 else prefix + chain.ids[0]
    denial = dict(code='forbidden', message=MARKER, error=MARKER, details=dict(http_status=403))
    page.route(denied_url, lambda route: route.fulfill(status=403, json=denial), times=1)
    with page.expect_response(denied_url):
        if width == 1440:
            activate(older)
        else:
            picker.select_option(chain.ids[0])
    expect(alert).to_contain_text(m['errors']['forbidden'])
    if width == 1440:
        expect(retry).to_be_focused()
    expect(panel.locator('select,pre,[data-checkpoint-page]')).to_have_count(0)
    expect(panel).not_to_contain_text('[REDACTED]')
    inspect(panel, 'denied')
    restored = chain.first if width == 1440 else chain.ids[0]
    with page.expect_response(history) as reread, page.expect_response(prefix + restored) as confirmed:
        activate(retry)
    check_history(reread.value, chain.run, chain.ids, 0)
    read_files(confirmed.value, restored)
    listing(chain.ids, 0, restored)

    page.goto(base + '/#/pr/' + chain.pr)
    link = page.get_by_role('link', name=m['checkpointLabel'] + ' ' + chain.first[:8], exact=True)
    deep_link = f'#/run/{chain.run}?checkpoint={chain.first}'
    expect(link).to_have_attribute('href', deep_link)
    link.evaluate("el => el.scrollIntoView({block:'center'})")
    with page.expect_response(history) as linked, page.expect_response(prefix + chain.first) as original:
        if width == 390:
            link.tap()
        else:
            link.press('Enter')
    assert page.url == base + '/' + deep_link
    check_history(linked.value, chain.run, chain.ids, 0)
    read_files(original.value, chain.first)
    listing(chain.ids, 0, chain.first, phase='pr')
    if index == 0:
        page.reload()
        listing(chain.ids, 0, chain.first)

    # Keep the PR's original, redacted checkpoint selected while a newer
    # private head exists. Never export a changed or unauthorized replay.
    copy = panel.locator('[data-checkpoint-copy]')
    opener = copy.get_by_role('button', name=m['checkpointCopy'], exact=True)
    save = copy.get_by_role('button', name=m['checkpointDownload'], exact=True)
    first = copy.get_by_label(m['checkpointPassphrase'], exact=True)
    second_password = copy.get_by_label(m['checkpointRepeat'], exact=True)

    def fill_copy(repeat):
        first.fill(passphrase)
        second_password.fill(repeat)

    activate(opener)
    inspect(panel)
    start = len(requests)
    fill_copy(passphrase + 'x')
    activate(save)
    expect(alert).to_have_text(m['checkpointPassphraseInvalid'])
    expect(first).to_have_value('')
    expect(second_password).to_have_value('')
    assert len(requests) == start and not copies
    target = prefix + chain.first
    changed = dict(run_id=chain.run, commit=chain.first, files={**chain.original, 'plan.md': MARKER})
    page.route(target, lambda route: route.fulfill(json=changed), times=1)
    fill_copy(passphrase)
    with page.expect_response(target):
        activate(save)
    expect(alert).to_have_text(m['checkpointCopyFailed'])
    assert not copies
    replay(chain.first)
    inspect(panel)
    fill_copy(passphrase)
    with page.expect_download() as saved, page.expect_response(target) as authorized:
        activate(save)
    read_files(authorized.value, chain.first)
    expect(copy.get_by_role('status')).to_have_text(m['checkpointCopyRequested'])
    assert requests[start:] == [target, target] and len(copies) == 1
    download = saved.value
    assert download.suggested_filename == 'jewel-checkpoint.jcp' and download.url.startswith('blob:' + base + '/')
    encrypted = download.path().read_bytes()
    assert all(s.encode() not in encrypted for s in [passphrase, chain.first, chain.run, '[REDACTED]'])
    restored, business = open_copy(encrypted, passphrase)
    assert business == chain.source and restored == dict(run_id=chain.run, commit=chain.first, files=chain.original)
    assert page.evaluate('secret => !JSON.stringify([localStorage,sessionStorage,document.body.innerHTML]).includes(secret)',
                         passphrase)
    activate(opener)
    fill_copy(passphrase)
    activate(copy.get_by_role('button', name=m['cancel'], exact=True))
    expect(first).to_have_count(0)
    listing(chain.ids, 0, chain.first)

    # Revoke the browser session only after the exact continuation has left the UI.
    def revoke(route):
        api('auth/logout', {}, token, 204)
        route.continue_()

    exporting = index in (1, 4)
    if exporting:
        activate(opener)
        fill_copy(passphrase)
    url = target if exporting else f'{history}?head={chain.ids[0]}&offset=50'
    page.route(url, revoke, times=1)
    with page.expect_response(url) as revoked:
        activate(save if exporting else older)
    assert revoked.value.status == 401 and revoked.value.json()['code'] == 'authentication_required'
    expect(page.locator('[autocomplete=current-password]')).to_be_visible()
    expect(panel).to_have_count(0)
    assert len(copies) == 1
    assert page.evaluate(r'''() => !localStorage.getItem('jewel_token') &&
        !/Private (record|plan)|\[REDACTED\]/.test(JSON.stringify([localStorage, sessionStorage, document.body.innerText]))''')
    assert not errors, errors


def main():
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    install_opener(build_opener(ProxyHandler({})))
    secrets = [fixture['STATIC'], MARKER]
    with fixture['instance'](extra_secrets=secrets) as (directory, admin, password), sync_playwright() as pw:
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        secrets.extend([admin, password])
        chain = Chain(directory, admin)
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for index, (lang, width, height) in enumerate(CASES):
                print(f'C1 Chrome {lang} {width}x{height}', flush=True)
                storage = [dict(name='jewel_locale', value=lang)]
                page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                                        is_mobile=width == 390, has_touch=width == 390,
                                        storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                try:
                    exercise(page, chain, base, password, secrets, index)
                finally:
                    page.context.close()
        finally:
            browser.close()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    start = time.monotonic()
    try:
        main()
    except Exception as error:
        # Never print credentials, response bodies or the login DOM to CI.
        frames = traceback.extract_tb(error.__traceback__)
        lines = [f'{Path(f.filename).name}:{f.lineno}' for f in frames if Path(f.filename).resolve().parent == ROOT / 'scripts']
        print(f'C1 Chrome failed: {type(error).__name__}, {lines}', file=sys.stderr)
        sys.exit(1)
    print(f'C1 Chrome OK in {time.monotonic() - start:.1f}s: pinned Git history, replay, PR links, retries, '
          'encrypted download, offline verification and revocation')
