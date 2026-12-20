# SPDX-License-Identifier: GPL-3.0-or-later
"""Check published HTML in Run → Changes with Chrome and an already built JEWEL_TEST_BINARY."""
import json
import os
import runpy
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path
from urllib.parse import parse_qs, urlsplit

from playwright.sync_api import expect, sync_playwright


preview = runpy.run_path(str(Path(__file__).resolve().with_name('test-run-preview.py')))
fixture, messages, api = preview['fixture'], preview['messages'], preview['api']
PROBE = preview['PROBE']
INDEX, ADDED, DELETED = 'a.html', 'b 发布 +.htm', 'c.html'
PLAIN, BINARY = '0.html.txt', '1.html'
BEFORE, AFTER = 'Target page', 'Published page'
NEW, OLD = 'New page', 'Removed page'
REPLAY = 'Only a fragment from the live tool log'
FOOTER = 'Unchanged text outside the patch'


def document(heading):
    return preview['document'](heading).replace('</body>', f'<footer>{FOOTER}</footer></body>')


def history(directory, branch):
    repo = directory / 'repos/admin/preview.git'
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
    env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)

    def git(*args, data=''):
        return subprocess.check_output(['git', '-c', 'user.name=Test', '-c', 'user.email=ui@localhost', *args],
                                       cwd=repo, env=env, input=data.encode(), timeout=15).decode().rstrip('\n')

    def commit(files, *parent):
        blobs = {path: git('hash-object', '-w', '--stdin', data=text) for path, text in files.items()}
        tree = git('mktree', '-z', data=''.join(f'100644 blob {oid}\t{p}\0' for p, oid in blobs.items()))
        return git('commit-tree', tree, *parent, '-m', 'Run changes fixture')

    base = {INDEX: document(BEFORE), DELETED: document(OLD)}
    published = {INDEX: document(AFTER), ADDED: document(NEW), PLAIN: '<h1>Plain text</h1>\n', BINARY: '\0binary'}
    target = commit(base)
    source = commit(published, '-p', target)
    child = commit({**base, INDEX: document('Coder contribution')}, '-p', target)
    patch = git('diff', '--no-color', target, child, '--', INDEX) + '\n'
    snapshot = dict(role='coder', target_oid=target, source_oid=child, patch=patch,
                    files=[dict(path=INDEX, start=0, additions=1, deletions=1, binary=False)])
    git('update-ref', 'refs/heads/main', target)
    git('update-ref', 'refs/heads/' + branch, source)

    def move():
        for name, oid, files in [('main', target, base), (branch, source, published)]:
            head = commit({**files, INDEX: document('Moved ' + name)}, '-p', oid)
            git('update-ref', 'refs/heads/' + name, head, oid)

    return target, source, snapshot, move


def seed(directory, admin):
    api('repositories', dict(owner='admin', name='preview'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='preview', title='Review published HTML', mode='group'), admin, 201)
    run = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
    branch = 'agent/' + run
    target, source, snapshot, move = history(directory, branch)
    pr = api('pull-requests', dict(owner='admin', repository='preview', title='HTML changes', body='Fixture',
                                   source_branch=branch, target_branch='main'), admin, 201)['id']
    diff = api(f'pull-requests/{pr}/diff', token=admin)
    assert (diff['pr_id'], diff['source_branch'], diff['target_oid'], diff['source_oid']) == (pr, branch, target, source)
    assert [f['path'] for f in diff['files']] == [PLAIN, BINARY, INDEX, ADDED, DELETED]
    assert [f['path'] for f in diff['files'] if f['binary']] == [BINARY]
    assert FOOTER not in subset(diff, INDEX)['patch']
    events = preview['checkout']('first', target) + [
        dict(kind='child.started', data=dict(role='coder', base=target)),
        dict(kind='tool.requested', data=dict(name='read', call_id='coder:1', args=dict(path=INDEX))),
        dict(kind='tool.result', data=dict(name='read', call_id='coder:1', result=REPLAY)),
        dict(kind='child.finished', data=dict(role='coder', patch_ref=snapshot['source_oid'], changed_files=[INDEX])),
    ]
    preview['append_events'](directory, run, events)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('INSERT INTO child_diffs VALUES(?,?,?)', (run, len(events), json.dumps(snapshot)))
    assert api(f'runs/{run}/children/diff/{len(events)}', token=admin) == snapshot

    def publish():
        event = dict(kind='agent.published', pull_request_id=pr, source_oid=source)
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (run,))
            db.execute("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'PrCreated',?)",
                       (run, len(events) + 1, json.dumps(event)))
        assert json.loads(api(f'runs/{run}/events', token=admin)['items'][-1]['message']) == event

    return run, diff, publish, move


def subset(diff, *paths):
    """Keep real Git headers and reindex only the selected file blocks."""
    lines = diff['patch'].splitlines(keepends=True)
    files, patch = [], []
    for i, file in enumerate(diff['files']):
        if file['path'] in paths:
            files.append(dict(file, start=len(patch)))
            end = diff['files'][i + 1]['start'] if i + 1 < len(diff['files']) else len(lines)
            patch.extend(lines[file['start']:end])
    assert len(files) == len(paths)
    return dict(diff, files=files, patch=''.join(patch))


def exercise(page, directory, admin, password):
    run, diff, publish, move = seed(directory, admin)
    base = api.__globals__['base']
    location = base + '/#/run/' + run
    endpoint = base + '/api/v1/'
    diff_url = endpoint + 'pull-requests/' + diff['pr_id'] + '/diff'
    blob = endpoint + 'repositories/admin/preview/blob?*'
    source, target = diff['source_oid'], diff['target_oid']
    reads, expected, unexpected, errors = [], [], [], []

    def guard(route):
        req = route.request
        if not req.url.startswith(base + '/') or PROBE in req.url or (
            not req.is_navigation_request() and req.frame != page.main_frame
        ):
            unexpected.append(req.url)
            return route.abort()
        route.continue_()

    def record(req):
        url = urlsplit(req.url)
        if url.path.endswith('/blob') or '/edits/' in url.path:
            reads.append((req.method, url.path, parse_qs(url.query, keep_blank_values=True)))

    # Listen separately so even one-shot page routes for faults count as reads.
    page.context.route('**/*', guard)
    page.context.on('request', record)
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.on('dialog', lambda d: (errors.append(d.message), d.dismiss()))
    page.on('popup', lambda p: unexpected.append(p.url))
    page.add_init_script(f"addEventListener('message', e => {{ if (e.data === '{PROBE}') window.previewRan = true }})")
    page.goto(base)
    page.locator('[autocomplete=current-password]').fill(password)
    page.locator('[autocomplete=current-password]').press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    locale = page.locator('select:has(option[value="zh-TW"])').first
    locale.select_option('en')
    m = messages['en']
    page.goto(location)
    tabs = page.locator('.j-run-tabs')
    body = page.locator('.j-run-body')
    viewer = body.locator('.j-diff')
    filters = body.locator('.j-group-filter button')
    toggle = body.locator('button[data-testid=change-preview-toggle]')
    files = body.locator('select[data-testid=change-preview-file]')
    src = body.locator('button[data-testid=change-preview-source]')
    dst = body.locator('button[data-testid=change-preview-target]')
    iframe = body.locator('iframe')
    frame = body.frame_locator('iframe[sandbox=""][srcdoc]')
    alert = body.get_by_role('alert')

    def clean():
        assert page.url == location and not page.evaluate('!!window.previewRan')
        assert not errors, errors
        assert not unexpected, unexpected
        assert reads == expected, (reads, expected)

    def original():
        expect(viewer).to_be_visible()
        for side, text in [('source', AFTER), ('target', BEFORE)]:
            expect(viewer.locator(f'.j-diff-line[data-side={side}]').filter(has_text=text)).to_be_visible()

    def collapsed(available=True):
        if available:
            expect(toggle).to_have_attribute('aria-expanded', 'false')
            expect(toggle).to_have_accessible_name(m['htmlPreview'])
            expect(toggle).to_be_visible()
        else:
            expect(toggle).to_have_count(0)
        for item in (files, src, dst, iframe):
            expect(item).to_have_count(0)
        clean()

    def target_size(control):
        box = control.bounding_box()
        assert box and min(box['width'], box['height']) >= 44, (control, box)

    def live():
        tabs.get_by_role('button', name=m['live'], exact=True).click()
        expect(body.locator('.j-run-code')).to_contain_text(REPLAY)
        expect(body.get_by_role('switch')).to_be_checked()
        collapsed(False)

    def changes(override=None):
        if override is not None:
            page.route(diff_url, lambda r: r.fulfill(json=override), times=1)
        with page.expect_response(diff_url) as response:
            tabs.get_by_role('button', name=m['changes'], exact=True).click()
        assert response.value.status == 200
        return response.value.json()

    def request(action, path, oid, *, held=False):
        clean()
        expected.append(('GET', '/api/v1/repositories/admin/preview/blob', dict(ref_name=[oid], path=[path])))
        with (page.expect_request(blob) if held else page.expect_response(blob)) as result:
            action()
        clean()
        return result.value

    def rendered(path, oid, heading):
        expect(files).to_have_value(path)
        for button, version, label, missing in [(src, source, 'previewSource', DELETED),
                                                (dst, target, 'previewTarget', ADDED)]:
            if path == missing:
                expect(button).to_have_count(0)
                continue
            expect(button).to_be_visible()
            expect(button).to_have_attribute('aria-pressed', str(oid == version).lower())
            expect(button).to_contain_text(m[label])
            expect(button).to_contain_text(version[:8])
        expect(iframe).to_be_visible()
        expect(iframe).to_have_attribute('sandbox', '')
        expect(iframe).to_have_attribute('title', m['htmlPreview'])
        expect(iframe).to_have_attribute('referrerpolicy', 'no-referrer')
        assert iframe.get_attribute('src') is None
        expect(frame.locator('h1')).to_have_text(heading)
        expect(frame.locator('h1')).to_be_visible()
        expect(frame.locator('p strong')).to_have_text('Safe & sound')
        expect(frame.locator('table td')).to_have_text('Cell')
        expect(frame.locator('footer')).to_have_text(FOOTER)
        doc = iframe.get_attribute('srcdoc')
        assert PROBE not in doc and 'preview.invalid' not in doc and 'display:none' not in doc
        expect(frame.locator('script,base,link,meta[http-equiv="refresh" i],a,form,input,button,img,svg,iframe,'
                             'object,video,body style')).to_have_count(0)
        assert frame.locator('body').evaluate('''body => document.URL === 'about:srcdoc' && self.origin === 'null'
            && [...body.querySelectorAll('*')].every(el => !el.attributes.length)
            && document.documentElement.scrollWidth <= innerWidth''')
        expect(alert).to_have_count(0)
        clean()

    def show(action, path=INDEX, oid=source, heading=AFTER):
        result = request(action, path, oid)
        assert result.status == 200 and result.json() == dict(path=path, ref=oid, content=document(heading))
        rendered(path, oid, heading)

    live()
    assert changes() == diff
    original()
    collapsed(False)  # A matching branch in bootstrap alone is an ordinary PR.
    live()
    publish()
    expect(page.locator('#run-info')).to_contain_text(source, timeout=15000)
    # Wait for the stream's debounced refresh before injecting one-shot responses.
    header = page.locator('.j-card:has(h1)').filter(has_text='Review published HTML')
    expect(header.get_by_text(m['terms']['reviewing'], exact=True)).to_be_visible(timeout=15000)
    lookalike = source[:-1] + ('0' if source[-1] != '0' else '1')
    for override in [dict(diff, source_branch='agent/other'), subset(diff, PLAIN, BINARY),
                     dict(diff, source_oid=lookalike), dict(diff, pr_id=run)]:
        assert changes(override) == override
        if override['pr_id'] != diff['pr_id']:
            expect(alert).to_be_visible()
        else:
            expect(viewer.locator('.j-diff-file')).to_have_count(len(override['files']))
        collapsed(False)
        live()
    changes(subset(diff, DELETED))
    collapsed()
    show(toggle.click, DELETED, target, OLD)
    live()
    assert changes() == diff
    original()
    collapsed()
    show(toggle.click)
    filters.last.click()
    expect(viewer.locator('.j-diff-file')).to_have_count(1)
    expect(viewer).to_contain_text('Coder contribution')
    collapsed(False)
    with page.expect_response(diff_url) as combined:
        filters.first.click()
    assert combined.value.json() == diff
    original()
    collapsed()
    move()
    moved = api('pull-requests/' + diff['pr_id'] + '/diff', token=admin)
    assert moved['target_oid'] != target and moved['source_oid'] != source
    print('Ordinary PR, publication via live events, mismatch, ineligible files, deletion-only and child patch OK')

    show(toggle.click)
    retry = alert.get_by_role('button', name=m['retry'], exact=True)
    action = dst.click
    valid = dict(path=INDEX, ref=target, content=document(BEFORE))
    for status, payload in [(503, {}), (200, dict(valid, ref=source, content=document(AFTER))),
                            (200, dict(valid, path=DELETED)), (202, valid)]:
        page.route(blob, lambda r, *, s=status, value=payload: r.fulfill(status=s, json=value), times=1)
        assert request(action, INDEX, target).status == status
        expect(retry).to_be_visible()
        expect(iframe).to_have_count(0)
        original()
        action = retry.click
    show(retry.click, INDEX, target, BEFORE)

    # Hold valid replies across a file change and a close. Neither may revive an obsolete preview.
    for close in (False, True):
        pending = []
        page.route(blob, lambda r, *, held=pending: held.append(r), times=1)
        request(lambda: files.select_option(ADDED), ADDED, source, held=True)
        expect(files).to_have_value(ADDED)
        expect(iframe).to_have_count(0)
        if close:
            toggle.click()
            collapsed()
        else:
            show(lambda: files.select_option(DELETED), DELETED, target, OLD)
        pending.pop().fulfill(json=dict(path=ADDED, ref=source, content=document(NEW)))
        page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
        if close:
            collapsed()
        else:
            rendered(DELETED, target, OLD)
    print('Pinned reads after both branches moved, fault and wrong receipt retries, delayed response cleanup OK')

    for width, height in [(1440, 900), (390, 844)]:
        page.set_viewport_size(dict(width=width, height=height))
        for lang, m in messages.items():
            locale.select_option(lang)
            expect(page.locator('html')).to_have_attribute('lang', lang)
            collapsed()
            target_size(toggle)
            original()
            touch = width == 390
            show(toggle.tap if touch else lambda: toggle.press('Enter'))
            expect(toggle).to_have_attribute('aria-expanded', 'true')
            expect(toggle).to_have_accessible_name(m['editCloseFile'].format(m['htmlPreview']))
            expect(files).to_have_accessible_name(m['previewFile'])
            expect(body.get_by_text(m['htmlPreviewHint'], exact=True)).to_be_visible()
            assert files.locator('option').evaluate_all('opts => opts.map(o => o.value)') == [INDEX, ADDED, DELETED]
            for control in (toggle, files, src, dst):
                target_size(control)
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            assert body.locator('.j-change-preview').evaluate('el => el.scrollWidth <= el.clientWidth')
            if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
                body.locator('.j-change-preview').scroll_into_view_if_needed()
                page.screenshot(path=Path(folder) / f'change-preview-{width}-{lang}.png')
            if not touch:
                expect(toggle).to_be_focused()
                page.keyboard.press('Tab')
                expect(files).to_be_focused()
                page.keyboard.press('Tab')
                expect(dst).to_be_focused()
            show(dst.tap if touch else lambda: page.keyboard.press('Space'), INDEX, target, BEFORE)
            original()
            iframe.evaluate("el => el.dispatchEvent(new Event('error'))")
            expect(alert).to_contain_text(m['htmlPreviewFailed'])
            expect(iframe).to_have_count(0)
            again = alert.get_by_role('button', name=m['retry'], exact=True)
            expect(again).to_be_visible()
            target_size(again)
            show(again.tap if touch else lambda button=again: button.press('Enter'), INDEX, target, BEFORE)
            show(src.tap if touch else lambda: src.press('Enter'))
            show(lambda: files.select_option(ADDED), ADDED, source, NEW)
            show(lambda: files.select_option(DELETED), DELETED, target, OLD)
            show(lambda: files.select_option(INDEX))
            if touch:
                toggle.tap()
            else:
                toggle.press('Space')
            collapsed()
            expect(toggle).to_be_focused()
            original()
            print(f'{lang} {width}px: two revisions, added and removed files, sandbox, controls and diff OK')
    live()
    assert changes() == moved
    expect(viewer).to_contain_text('Moved main')
    collapsed(False)
    print(f'Live replay, refreshed unpublished branch, {len(reads)} explicit blob GETs, zero preview resource requests OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), has_touch=True, service_workers='block')
            exercise(page, directory, admin, password)
        finally:
            browser.close()
