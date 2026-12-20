# SPDX-License-Identifier: GPL-3.0-or-later
"""Replay run HTML previews in Chrome. Use an already built JEWEL_TEST_BINARY."""
import hashlib
import json
import os
import runpy
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
INDEX = 'index.html'
PROBE = '__jewel_preview_probe__'


def document(heading):
    # Include same-origin URLs too: the outer page's CSP can block external
    # fetches even if a parser starts loading resources before sanitization.
    return f'''<!doctype html><html><head><base target="_top">
<link rel="stylesheet" href="/{PROBE}.css"><meta http-equiv="refresh" content="0;url=/{PROBE}">
<style>h1{{display:none}}body{{background:url(/{PROBE}.png)}}</style></head><body>
<h1 style="color:red" onclick="parent.postMessage('{PROBE}','*')">{heading}</h1>
<p>正文 <strong>Safe &amp; sound</strong> &lt;img&gt;</p><ul><li>One</li></ul>
<table><tr><td>Cell</td></tr></table><a href="/{PROBE}" target="_top">Link label</a>
<script>parent.postMessage('{PROBE}','*')</script><script src="/{PROBE}.js"></script>
<img src="/{PROBE}.png" onerror="alert(1)"><img src="https://preview.invalid/{PROBE}">
<iframe src="/{PROBE}"></iframe><form action="/{PROBE}"><input autofocus><button>Send</button></form>
<svg><image href="/{PROBE}"/></svg><object data="/{PROBE}"></object><video poster="/{PROBE}"></video>
</body></html>'''


def history(directory):
    # Write objects directly in Jewel's disposable bare repo. No remote,
    # operator checkout, global Git configuration or signing hooks involved.
    repo = directory / 'repos/admin/preview.git'
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
    env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)

    def git(*args, data=''):
        return subprocess.check_output(['git', '-c', 'user.name=Test', '-c', 'user.email=ui@localhost', *args],
                                       cwd=repo, env=env, input=data.encode(), timeout=15).decode().strip()

    limit = '<h1>Boundary</h1><p>正文</p>\n'
    # Keep the code viewer's virtualized lines small, and use multibyte text
    # so the over-limit case still fits in 128 Ki UTF-16 code units.
    lines, tail = divmod(128 * 1024 - len(limit.encode()), 128)
    limit += (' ' * 127 + '\n') * lines + ' ' * tail
    files = {INDEX: document('Pinned checkout'), 'about.htm': document('Another file'),
             'index.html.txt': '<h1>Plain text</h1>', 'empty.html': '',
             'hidden.htm': f'<script>alert("{PROBE}")</script><img src="/{PROBE}">',
             'limit.htm': limit, 'large.html': limit + 'x'}
    blobs = {path: git('hash-object', '-w', '--stdin', data=text) for path, text in files.items()}

    def revision(*parent):
        tree = git('mktree', data=''.join(f'100644 blob {oid}\t{path}\n' for path, oid in blobs.items()))
        return git('commit-tree', tree, *parent, '-m', 'Preview fixture')

    pinned = revision()
    git('update-ref', 'refs/heads/main', pinned)
    blobs[INDEX] = git('hash-object', '-w', '--stdin', data=document('Moved branch'))
    head = revision('-p', pinned)
    return pinned, head, lambda: git('update-ref', 'refs/heads/main', head, pinned)


def append_events(directory, run, events, start=1, edits=None):
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        if start == 1:
            db.execute("UPDATE runs SET state='Working' WHERE id=?", (run,))
        db.executemany("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Working',?)",
                       [(run, i, json.dumps(e)) for i, e in enumerate(events, start)])
        db.executemany('INSERT INTO edit_snapshots VALUES(?,?,?)',
                       [(run, i, json.dumps(e)) for i, e in (edits or {}).items()])


def checkout(attempt, oid):
    return [dict(kind='agent.assigned', attempt=attempt),
            dict(kind='agent.checkout', attempt=attempt, data=dict(base=oid))]


def seed(directory, admin):
    api('repositories', dict(owner='admin', name='preview'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='preview', title='Preview replay', mode='group'), admin, 201)
    run = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
    pinned, head, move = history(directory)
    events = checkout('first', pinned)
    edits, sequences = {}, {}

    def call(label, name, args, result, role='coder'):
        sequences[label] = len(events) + 1
        for kind, payload in [('tool.requested', dict(args=args)), ('tool.result', dict(result=result))]:
            events.append(dict(kind=kind, data=dict(name=name, call_id=f'{role}:{label}', **payload)))
        return len(events)

    call('read', 'read', dict(path=INDEX), '<h1>Read fragment</h1>')
    call('write', 'write', dict(path='draft.htm', content='<h1>Write fragment</h1>'), 'draft.htm')
    call('partial', 'edit', dict(path='partial.html', old='old', new='<b>Partial edit</b>'),
         dict(path='partial.html', replacements=1))
    for label, role, old, new in [('tester', 'tester', 'Pinned checkout', 'Tester edit'),
                                  ('first', 'coder', 'Pinned checkout', 'First edit'),
                                  ('last', 'coder', 'First edit', 'Latest edit')]:
        text = document(new)
        digest = hashlib.sha256(text.encode()).hexdigest()
        seq = call(label, 'edit', dict(path=INDEX, old=old, new=new),
                   dict(path=INDEX, replacements=1, sha256=digest), role)
        edits[seq] = dict(path=INDEX, role=role, base=pinned, attempt='first', sha256=digest,
                          content=text, ranges=[[4, 4]])
    append_events(directory, run, events, edits=edits)
    return run, pinned, head, move, sequences, edits


def exercise(page, directory, admin, password):
    base = api.__globals__['base']
    run, pinned, head, move, seq, edits = seed(directory, admin)
    location = base + '/#/run/' + run
    blob = base + '/api/v1/repositories/admin/preview/blob?*'
    first = base + f"/api/v1/runs/{run}/edits/{seq['first'] + 1}"
    unexpected, errors, reads = [], [], []

    def guard(route):
        url = route.request.url
        if not url.startswith(base + '/') or PROBE in url or (
            not route.request.is_navigation_request() and route.request.frame != page.main_frame
        ):
            unexpected.append(url)
            return route.abort()
        if '/edits/' in url or '/blob?' in url:
            reads.append(url)
        route.continue_()

    page.context.route('**/*', guard)
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.on('dialog', lambda d: (errors.append(d.message), d.dismiss()))
    page.on('popup', lambda p: unexpected.append(p.url))
    page.add_init_script(f"addEventListener('message', e => {{ if (e.data === '{PROBE}') window.previewRan = true }})")
    page.goto(base)
    page.locator('[autocomplete=current-password]').fill(password)
    page.locator('[autocomplete=current-password]').press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    page.goto(location)
    locale = page.locator('select:has(option[value="zh-TW"])').first
    panel = page.locator('.j-run-workspace')
    tree = panel.locator('.j-edit-tree')
    tools = panel.locator('.j-work-head select')
    view = panel.locator('.j-run-preview')
    code = view.locator('.j-run-code')
    toggle = panel.locator('button[data-testid=run-html-toggle]')
    iframe = view.locator('iframe')
    frame = view.frame_locator('iframe[sandbox=""][srcdoc]')
    alert = view.get_by_role('alert')
    follow = page.locator('.j-run-panels').get_by_role('switch')
    m = messages['en']
    locale.select_option('en')

    def choose(label):
        tools.select_option(str(seq[label]))

    def browse(path):
        if not tree.is_visible():
            panel.get_by_role('button', name=m['runFiles'], exact=True).click()
        tree.locator(f'button[title="{path}"]').click()
        if page.viewport_size['width'] <= 390:
            expect(tree).to_be_hidden()

    def unavailable():
        expect(toggle).to_have_count(0)
        expect(iframe).to_have_count(0)

    def source(marker, eligible=True):
        expect(code).to_be_visible()
        expect(code).to_contain_text(marker)
        if not eligible:
            return unavailable()
        expect(toggle).to_have_attribute('aria-pressed', 'false')
        expect(toggle).to_have_accessible_name(m['htmlPreview'])
        expect(view.get_by_text(m['htmlPreviewHint'], exact=True)).to_be_visible()
        expect(iframe).to_have_count(0)
        expect(alert).to_have_count(0)

    def open_preview():
        toggle.focus()
        expect(toggle).to_be_focused()
        page.keyboard.press('Enter')
        expect(toggle).to_have_attribute('aria-pressed', 'true')
        expect(toggle).to_have_accessible_name(m['backToCode'])
        expect(code).to_be_hidden()
        expect(follow).not_to_be_checked()

    def rendered(heading):
        expect(iframe).to_be_visible()
        expect(iframe).to_have_attribute('sandbox', '')
        expect(iframe).to_have_attribute('title', m['htmlPreview'])
        expect(iframe).to_have_attribute('referrerpolicy', 'no-referrer')
        assert iframe.get_attribute('src') is None
        expect(frame.locator('h1')).to_have_text(heading)
        expect(frame.locator('h1')).to_be_visible()
        if heading != 'Boundary':
            expect(frame.locator('p strong')).to_have_text('Safe & sound')
            expect(frame.locator('p')).to_have_text('正文 Safe & sound <img>')
            expect(frame.locator('ul li')).to_have_text('One')
            expect(frame.locator('table td')).to_have_text('Cell')
        doc = iframe.get_attribute('srcdoc')
        assert PROBE not in doc and 'display:none' not in doc and 'preview.invalid' not in doc
        body = frame.locator('body')
        expect(frame.locator('script,base,link,meta[http-equiv="refresh" i],a,form,input,button,img,svg,iframe,'
                             'object,video,body style')).to_have_count(0)
        assert body.evaluate('''body => document.URL === 'about:srcdoc' && self.origin === 'null'
            && [...body.querySelectorAll('*')].every(el => !el.attributes.length)
            && document.documentElement.scrollWidth <= innerWidth''')
        assert page.url == location and not page.evaluate('!!window.previewRan')
        assert not unexpected, unexpected

    def preview(heading):
        count = len(reads)
        open_preview()
        rendered(heading)
        assert len(reads) == count, 'Preview fetched a second copy of the selected file'

    def back(marker):
        toggle.press('Space')
        source(marker)

    def reject(url, action, cases):
        retry = alert.get_by_role('button', name=m['retry'], exact=True)
        for status, data in cases:
            page.route(url, lambda r, *, s=status, body=data: r.fulfill(status=s, json=body), times=1)
            with page.expect_response(url):
                action()
            expect(retry).to_be_visible()
            expect(code).to_have_count(0)
            unavailable()
            action = retry.click
        with page.expect_response(url) as response:
            retry.click()
        assert response.value.status == 200
        return response.value

    source('Latest edit')
    expect(follow).to_be_checked()
    preview('Latest edit')
    move()
    page.reload()
    source('Latest edit')
    expect(code.locator('[data-change=added]')).to_contain_text('Latest edit')
    for label, marker in [('write', 'Write fragment'), ('partial', 'Partial edit'), ('read', 'Read fragment')]:
        choose(label)
        source(marker, False)
    original = dict(path=INDEX, ref=pinned, content=document('Pinned checkout'))
    result = reject(blob, lambda: browse(INDEX), [(200, dict(original, ref=head, content=document('Moved branch'))),
                                                 (200, dict(original, path='about.htm')), (202, original)])
    assert parse_qs(urlsplit(result.url).query) == dict(ref_name=[pinned], path=[INDEX])
    assert result.json() == original
    source('Pinned checkout')
    preview('Pinned checkout')
    edit = edits[seq['first'] + 1]
    invalid = [dict(path='about.htm'), dict(base=head), dict(attempt='other'), dict(role='tester'), dict(ref=pinned),
               dict(content=document('Wrong digest')), dict(sha256='f' * 64), dict(ranges=[[4, 999]])]
    result = reject(first, lambda: choose('first'), [(403, {}), (503, {}), (202, edit),
                                                     *((200, dict(edit, **change)) for change in invalid)])
    assert result.headers['cache-control'] == 'private, no-store' and result.json() == edit
    source('First edit')
    preview('First edit')
    choose('last')
    source('Latest edit')
    preview('Latest edit')
    page.route(first, lambda r: r.fulfill(status=404, json={}), times=1)
    choose('first')
    source('First edit', False)
    expect(code.locator('[data-change=removed]')).to_contain_text('Pinned checkout')
    choose('last')
    source('Latest edit')
    pending = []
    page.route(first, lambda r: pending.append(r), times=1)
    with page.expect_request(first):
        choose('first')
    expect(view).to_contain_text(m['loadingSnapshot'])
    unavailable()
    choose('last')
    source('Latest edit')
    preview('Latest edit')
    pending.pop().fulfill(json=edit)
    rendered('Latest edit')
    # Simulate a plain HTTP installation where the browser cannot verify
    # the digest. A readable edit alone must not enable the preview.
    page.evaluate("Object.defineProperty(crypto, 'subtle', {value: undefined, configurable: true})")
    try:
        choose('first')
        source('First edit', False)
    finally:
        page.evaluate('delete crypto.subtle')
    choose('last')
    source('Latest edit')
    browse('index.html.txt')
    source('Plain text', False)
    print('Pinned commit, validated edits, rejected responses, retries, late response and fragments OK')

    browse('limit.htm')
    source('Boundary')
    preview('Boundary')
    for path, marker in [('large.html', 'Boundary'), ('empty.html', m['emptyFile']), ('hidden.htm', PROBE)]:
        browse(path)
        source(marker)
        open_preview()
        expect(alert).to_contain_text(m['htmlPreviewFailed'])
        expect(iframe).to_have_count(0)
        back(marker)
    browse('about.htm')
    source('Another file')
    preview('Another file')
    iframe.evaluate("el => el.dispatchEvent(new Event('error', {bubbles: false}))")
    expect(alert).to_contain_text(m['htmlPreviewFailed'])
    alert.get_by_role('button', name=m['retry']).click()
    rendered('Another file')
    print('UTF-8 128 KiB boundary, empty and stripped documents, recovery after iframe error OK')

    for width, height in [(1440, 900), (390, 844), (360, 800)]:
        page.set_viewport_size(dict(width=width, height=height))
        for lang, m in messages.items():
            locale.select_option(lang)
            expect(page.locator('html')).to_have_attribute('lang', lang)
            rendered('Another file')
            browse(INDEX)
            source('Latest edit')
            expect(view.locator('summary')).to_contain_text(m['runVerifiedEdit'])
            preview('Latest edit')
            expect(toggle).to_be_focused()
            assert toggle.bounding_box()['height'] >= 44
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            assert view.evaluate('el => el.scrollWidth <= el.clientWidth')
            if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
                panel.scroll_into_view_if_needed()
                page.screenshot(path=Path(folder) / f'run-html-{width}-{lang}.png')
            back('Latest edit')
            if width == 390:
                toggle.tap()
                rendered('Latest edit')
                toggle.tap()
                source('Latest edit')
                browse('empty.html')
                source(m['emptyFile'])
                open_preview()
                expect(alert).to_contain_text(m['htmlPreviewFailed'])
                expect(alert.get_by_role('button', name=m['retry'])).to_be_visible()
                back(m['emptyFile'])
            browse('about.htm')
            source('Another file')
            preview('Another file')
    print('Three locales at 1440, 390 and 360px, keyboard controls and sandboxed structure OK')

    filters = page.locator('.j-run-body .j-group-filter button')
    filters.last.click()
    source('Tester edit')
    preview('Tester edit')
    filters.first.click()
    source('Latest edit')
    preview('Latest edit')
    # A new checkout on the event stream must not replace a paused preview.
    new = checkout('second', head)
    new.extend([dict(kind='tool.requested', data=dict(name='read', call_id='coder:new', args=dict(path=INDEX))),
                dict(kind='tool.result', data=dict(name='read', call_id='coder:new', result='Second read'))])
    start = max(edits) + 1
    append_events(directory, run, new, start)
    expect(tools.locator(f'option[value="{start + 2}"]')).to_have_count(1, timeout=15000)
    rendered('Latest edit')
    follow.check()
    source('Second read', False)
    browse(INDEX)
    source('Moved branch')
    preview('Moved branch')
    back('Moved branch')
    assert not errors, errors
    assert not unexpected, unexpected
    print('Role and attempt isolation, paused follow, moved branch and zero preview requests OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block', has_touch=True)
            exercise(page, directory, admin, password)
        finally:
            browser.close()
