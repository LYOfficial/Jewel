# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise inline review drafts in Chrome with an already built JEWEL_TEST_BINARY."""
import json
import os
import runpy
import subprocess
import sys
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
FILE = 'review-boundary.txt'
BODY = 'Check draft-body-7159\n请核对边界值'
SUGGESTION = 'Try draft-fix-2864\n<code>保留原值</code>'


def seed(directory, admin):
    api('repositories', dict(owner='admin', name='drafts'), admin, 201)
    repo = directory / 'repos/admin/drafts.git'
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
    env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)

    def git(*args, data=''):
        return subprocess.check_output(['git', '-c', 'user.name=Test', '-c', 'user.email=ui@localhost', *args],
                                       cwd=repo, env=env, input=data.encode(), timeout=15).decode().strip()

    def tree(version):
        blob = git('hash-object', '-w', '--stdin', data=f'context\n{version} first\n{version} second\n')
        return git('mktree', data=f'100644 blob {blob}\t{FILE}\n')

    # Both ordinary PRs start with identical OIDs. Moving either ref keeps the
    # patch and the selected line intact, so comparing just the patch would fail.
    target = git('commit-tree', tree('old'), '-m', 'Base')
    source = git('commit-tree', tree('new'), '-p', target, '-m', 'Change')
    git('update-ref', 'refs/heads/main', target)

    def pull(branch):
        git('update-ref', 'refs/heads/' + branch, source)
        return api('pull-requests', dict(owner='admin', repository='drafts', title=branch,
                                        source_branch=branch, target_branch='main'), admin, 201)['id']

    def move(branch):
        ref = 'refs/heads/' + branch
        old = git('rev-parse', ref)
        new = git('commit-tree', git('rev-parse', ref + '^{tree}'), '-p', old, '-m', 'Move ' + branch)
        git('update-ref', ref, new, old)

    def large():
        blob = git('hash-object', '-w', '--stdin', data=''.join(f'row {n}\n' for n in range(1, 251)))
        entries = git('ls-tree', source) + '\n' + ''.join(f'100644 blob {blob}\tz{i}.txt\n' for i in range(7))
        head = git('commit-tree', git('mktree', data=entries), '-p', source, '-m', 'More files')
        git('update-ref', 'refs/heads/other', head, source)

    return pull('topic'), pull('other'), move, large


def exercise(page, directory, admin, password):
    pr, other, move, large = seed(directory, admin)
    base = api.__globals__['base']
    path = 'pull-requests/' + pr
    reviews = base + '/api/v1/' + path + '/reviews'
    errors, writes = [], []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.goto(base)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    with page.expect_response(base + '/api/v1/auth/login') as signed_in:
        login.press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    token = signed_in.value.json()['token']
    assert token and token != admin

    def observe(request):
        if request.url.startswith(base + '/api/v1/') and request.method not in ('GET', 'HEAD', 'OPTIONS'):
            writes.append((request.method, request.url))

    page.on('request', observe)
    picker = page.locator('select:has(option[value="zh-TW"])').first
    diff = page.locator('.j-diff')
    editor = diff.locator('.j-inline:has(textarea)')
    body, suggestion = editor.locator('textarea').first, editor.locator('textarea').nth(1)
    level = editor.locator('select')
    save = page.get_by_test_id('review-draft-save')
    restore = page.get_by_test_id('review-draft-restore')
    discard = page.get_by_test_id('review-draft-discard')
    bar = diff.locator('.j-review-draft-bar')

    def row(side):
        return diff.locator(f'.j-diff-line[data-side="{side}"]').filter(has_text='second')

    def visit(ident):
        with page.expect_response(base + '/api/v1/pull-requests/' + ident + '/diff') as loaded:
            page.goto(base + '/#/pr/' + ident)
        assert loaded.value.json()['pr_id'] == ident
        expect(row('source')).to_be_visible()

    def activate(button):
        expect(button).to_be_enabled()
        button.evaluate("el => el.scrollIntoView({block:'center', inline:'nearest'})")
        if page.viewport_size['width'] < 820:
            box = button.bounding_box()
            assert min(box['width'], box['height']) >= 44, box
            button.tap()
        else:
            button.focus()
            expect(button).to_be_focused()
            page.keyboard.press('Enter')

    def layout(panel, state):
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        assert panel.evaluate('el => el.scrollWidth <= el.clientWidth + 1 && el.getBoundingClientRect().left >= 0 '
                              '&& el.getBoundingClientRect().right <= innerWidth + 1')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            panel.evaluate("el => el.scrollIntoView({block:'center'})")
            page.screenshot(path=Path(folder) / f'review-draft-{state}-{page.viewport_size["width"]}-{lang}.png')

    def check_values(side):
        expect(row(side).locator('..').locator('.j-inline textarea')).to_have_count(2)
        expect(body).to_have_value(BODY)
        expect(level).to_have_value('warning')
        expect(suggestion).to_have_value(SUGGESTION)
        expect(editor.get_by_role('button', name=m['send'], exact=True)).to_be_enabled()

    def edit(side):
        activate(row(side).get_by_role('button'))
        expect(body).to_have_value('')
        expect(level).to_have_value('')
        body.fill(BODY)
        level.select_option('warning')
        suggestion.fill(SUGGESTION)
        check_values(side)

    def cancel():
        activate(editor.get_by_role('button', name=m['cancel'], exact=True))
        expect(editor).to_have_count(0)

    def no_draft():
        # Opening a blank editor waits for async storage initialization. A saved
        # draft would offer replacement here even if its banner appeared late.
        expect(row('source')).to_be_visible()
        expect(restore).to_have_count(0)
        activate(row('source').get_by_role('button'))
        expect(save).to_have_accessible_name(m['reviewDraftSave'])
        expect(body).to_have_value('')
        cancel()
        expect(bar).to_have_count(0)

    def save_new(side, capture=False):
        before, local = page.evaluate('() => [{...sessionStorage}, {...localStorage}]')
        edit(side)
        expect(save).to_have_accessible_name(m['reviewDraftSave'])
        suggestion.press('Tab')
        expect(save).to_be_focused()
        if capture:
            layout(editor, 'edit')
        activate(save)
        expect(editor).to_have_count(0)
        expect(restore).to_be_enabled()
        after = page.evaluate('() => ({...sessionStorage})')
        slot, = after.keys() - before.keys()
        delta = json.dumps({k: v for k, v in after.items() if before.get(k) != v}, ensure_ascii=False)
        assert after[slot] and all(s not in delta for s in (token, admin, 'draft-body-7159', 'draft-fix-2864', FILE))
        assert local == page.evaluate('() => ({...localStorage})')
        assert not writes, writes
        return slot

    def remove(slot):
        activate(discard)
        expect(bar).to_have_count(0)
        assert page.evaluate('key => sessionStorage.getItem(key) === null', slot)

    def interrupted():
        large()
        visit(other)
        picker.select_option('en')
        page.set_viewport_size(dict(width=390, height=844))
        files = diff.locator('.j-diff-nav select')
        files.select_option(index=7)
        advance = diff.get_by_role('button', name=m['nextLines'])
        advance.click()
        advance.click()
        activate(diff.locator('.j-diff-line').last.get_by_role('button'))
        body.fill('Check the last row')
        activate(save)
        expect(bar).to_contain_text('z6.txt:+250')
        page.reload()
        expect(files).to_have_value('0')
        endpoint = base + '/api/v1/pull-requests/' + other
        page.route(endpoint + '/diff', lambda r: r.fulfill(status=403, json={}), times=1)
        activate(restore)
        expect(diff.get_by_role('alert')).to_be_visible()
        expect(editor).to_have_count(0)
        activate(restore)
        expect(body).to_be_focused()
        expect(body).to_have_value('Check the last row')
        expect(files).to_have_value('7')
        expect(diff.locator('[data-focus=true]')).to_contain_text('row 250')
        assert not writes
        send = editor.get_by_role('button', name=m['send'], exact=True)
        url = endpoint + '/reviews'
        page.route(url, lambda r: r.fulfill(status=422, json={}), times=1)
        with page.expect_response(lambda r: r.url == url and r.request.method == 'POST') as rejected:
            activate(send)
        assert rejected.value.status == 422
        expect(editor.get_by_role('alert')).to_be_visible()
        expect(send).to_be_enabled()
        expect(body).to_have_value('Check the last row')
        assert not api('pull-requests/' + other + '/reviews', token=admin)['items']
        body.fill('Updated after rejection')
        activate(save)
        expect(restore).to_be_enabled()
        page.reload()
        activate(restore)
        expect(body).to_be_focused()
        expect(body).to_have_value('Updated after rejection')
        expect(files).to_have_value('7')
        expect(diff.locator('[data-focus=true]')).to_contain_text('row 250')

        # Keep interception in place across both requests. A one-shot handler
        # would remove the last route as the page starts its read-back.
        calls, receipts = [], []

        def posting(request):
            return request.url == url and request.method == 'POST'

        def drop_receipt(route):
            calls.append(route.request.method)
            if route.request.method == 'GET':
                return route.continue_()
            try:
                if calls == ['POST']:
                    result = route.fetch(timeout=10000, max_redirects=0, max_retries=0)
                    receipts.append((result.status, result.json()))
            finally:
                route.abort('failed')

        page.route(url, drop_receipt)
        try:
            with page.expect_response(lambda r: r.url == url and r.request.method == 'GET') as readback:
                with (page.expect_event('requestfailed', predicate=posting, timeout=15000) as lost,
                      page.expect_request(posting, timeout=5000)):
                    activate(send)
                assert lost.value.failure and len(receipts) == 1 and receipts[0][0] == 201
            assert calls == ['POST', 'GET'] and readback.value.status == 200
            item, = readback.value.json()['items']
            assert item == receipts[0][1]
        finally:
            print('Interrupted review:', calls, 'server statuses:', [status for status, _ in receipts])
            page.unroute(url, drop_receipt)
        assert item['anchor'] == dict(path='z6.txt', side='source', line=250)
        assert item['body'] == 'Updated after rejection'
        expect(editor.get_by_role('alert')).to_contain_text(m['reviewDraftUnconfirmed'])
        expect(send).to_be_disabled()
        expect(save).to_have_count(0)
        page.reload()
        expect(bar).to_contain_text(m['reviewDraftUnconfirmed'])
        expect(restore).to_have_count(0)
        expect(editor).to_have_count(0)
        activate(discard)
        expect(bar).to_have_count(0)
        assert api('pull-requests/' + other + '/reviews', token=admin)['items'] == [item]
        assert writes == [('POST', url)] * 2 and not errors, (writes, errors)
        print('File 8, line 250, forbidden read, explicit rejection, lost real 201, read-back and no resend OK')

    if sys.argv[1:] == ['--interrupted']:
        m = messages['en']
        interrupted()
        return

    visit(pr)
    for width, height in [(1440, 900), (390, 844), (360, 800)]:
        page.set_viewport_size(dict(width=width, height=height))
        for lang, m in messages.items():
            picker.select_option(lang)
            expect(page.locator('html')).to_have_attribute('lang', lang)
            side = 'source' if width == 390 else 'target'
            slot = save_new(side, capture=True)
            page.reload()
            expect(restore).to_have_accessible_name(m['resume'])
            expect(discard).to_have_accessible_name(m['reviewDraftDiscard'])
            expect(editor).to_have_count(0)
            expect(bar).to_contain_text(FILE)
            assert bar.evaluate('el => el.getBoundingClientRect().bottom <= '
                                'el.parentElement.querySelector(".j-diff-file").getBoundingClientRect().top + 1')
            layout(bar, 'saved')
            activate(restore)
            check_values(side)
            expect(body).to_be_focused()
            cancel()
            remove(slot)
            page.reload()
            no_draft()
    print('Both diff sides, save, reload, resume, discard, keyboard, touch and three locales at 1440/390/360 OK')

    # Same browser tab, same user, two independently issued sessions.
    slot = save_new('source')
    visit(other)
    no_draft()
    visit(pr)
    expect(restore).to_be_enabled()

    def switch_session(old, new):
        page.evaluate('''([old, next]) => {
            const key = Object.keys(localStorage).find(k => localStorage[k] === old);
            if (!key) throw Error('Missing fixture session');
            localStorage.setItem(key, next);
        }''', [old, new])
        page.reload()

    switch_session(token, admin)
    no_draft()
    switch_session(admin, token)
    expect(restore).to_be_enabled()
    page.evaluate("key => sessionStorage.setItem(key, 'broken')", slot)
    page.reload()
    expect(bar).to_contain_text(m['reviewDraftInvalid'])
    expect(restore).to_have_count(0)
    edit('target')
    cancel()
    remove(slot)

    # Fail a write after the storage handle opened, then check all input survives.
    edit('source')
    page.evaluate('''() => {
        const set = Storage.prototype.setItem;
        Storage.prototype.setItem = function (...args) {
            if (this === sessionStorage) throw new DOMException('Full', 'QuotaExceededError');
            return set.apply(this, args);
        };
    }''')
    activate(save)
    expect(editor.get_by_role('alert')).to_be_visible()
    check_values('source')
    body.fill('Still editable')
    cancel()
    page.reload()
    no_draft()

    # Deny access on the next hash navigation. Reload restores native storage.
    page.evaluate('''() => {
        Object.defineProperty(window, 'sessionStorage', {
            get() { throw new DOMException('Blocked', 'SecurityError'); }
        });
    }''')
    visit(other)
    expect(bar).to_contain_text(m['reviewDraftUnavailable'])
    edit('source')
    expect(save).to_have_count(0)
    cancel()
    page.reload()
    no_draft()
    visit(pr)
    print('Independent PRs and sessions, corrupt data, denied storage and quota failure OK')

    for change in ('topic', 'main', 'revision'):
        slot = save_new('target')
        if change == 'revision':
            api(path, dict(action='edit', expected_revision=0, title='Revised', body=''), admin, method='PATCH')
        else:
            move(change)
        # Even a banner already on screen must revalidate before applying a draft.
        activate(restore)
        expect(bar).to_contain_text(m['reviewDraftStale'])
        page.reload()
        expect(bar).to_contain_text(m['reviewDraftStale'])
        expect(restore).to_have_count(0)
        expect(editor).to_have_count(0)
        remove(slot)
    print('Moved source, target and PR edit revision rejected before and after reload OK')

    current = api(path + '/diff', token=admin)
    slot = save_new('source')
    page.reload()
    activate(restore)
    check_values('source')
    assert not writes and not api(path + '/reviews', token=admin)['items']
    with (page.expect_response(lambda r: r.url == reviews and r.request.method == 'POST') as posted,
          page.expect_response(lambda r: r.url == reviews and r.request.method == 'GET') as listed):
        activate(editor.get_by_role('button', name=m['send'], exact=True))
    assert posted.value.status == 201 and listed.value.status == 200
    receipt = posted.value.json()
    assert listed.value.json()['items'] == [receipt]
    assert receipt['anchor'] == dict(path=FILE, side='source', line=3)
    assert receipt['decision'] == 'comment' and receipt['body'] == BODY
    assert receipt['findings'] == [dict(file=FILE, line=3, severity='warning', message=BODY, suggestion=SUGGESTION)]
    assert all(receipt[k] == current[k] for k in ('source_oid', 'target_oid', 'edit_revision'))
    expect(editor).to_have_count(0)
    assert page.evaluate('key => sessionStorage.getItem(key) === null', slot)
    page.reload()
    no_draft()
    finding = row('source').locator('..').locator('.j-finding')
    expect(finding).to_contain_text(BODY)
    expect(finding).to_contain_text(SUGGESTION)
    assert writes == [('POST', reviews)], writes
    assert not errors, errors
    print('One review POST, matching server read-back and no old draft after reload OK')
    writes.clear()
    m = messages['en']
    interrupted()


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block', has_touch=True)
            exercise(page, directory, admin, password)
        finally:
            browser.close()
