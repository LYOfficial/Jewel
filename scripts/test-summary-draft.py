# SPDX-License-Identifier: GPL-3.0-or-later
"""Black-box PR summary draft acceptance with Chrome and a built JEWEL_TEST_BINARY."""
import os
import runpy
from pathlib import Path
from time import monotonic

from playwright.sync_api import expect, sync_playwright


inline = runpy.run_path(str(Path(__file__).with_name('test-review-draft.py')))
fixture, messages, api = inline['fixture'], inline['messages'], inline['api']
PREFIX = 'jewel:summary-draft:v1:'
BODY = 'Check summary-8127  \n\n请核对 <code>邊界值</code> 🔎'
LOST = 'Check summary-9258 after the interrupted response'


def exercise(page, directory, admin, password):
    pr, other, move, _ = inline['seed'](directory, admin)
    base = api.__globals__['base']
    root = base + '/api/v1/'
    path = 'pull-requests/' + pr
    errors, writes = [], []
    page.on('pageerror', lambda error: errors.append(type(error).__name__))
    page.goto(base)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    with page.expect_response(root + 'auth/login') as signed_in:
        login.press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    token = signed_in.value.json()['token']
    assert token and token != admin

    def observe(request):
        if request.url.startswith(root) and request.method not in ('GET', 'HEAD', 'OPTIONS'):
            writes.append((request.method, request.url))

    page.on('request', observe)
    picker = page.locator('select:has(option[value="zh-TW"])').first
    panel = page.locator('[data-summary-draft]')
    save = page.get_by_test_id('summary-draft-save')
    restore = page.get_by_test_id('summary-draft-restore')
    discard = page.get_by_test_id('summary-draft-discard')
    row = page.locator('.j-diff-line[data-side="source"]').filter(has_text='second')
    inline_restore = page.get_by_test_id('review-draft-restore')
    inline_body = page.locator('.j-diff .j-inline textarea').first

    def visit(ident):
        with page.expect_response(root + 'pull-requests/' + ident + '/diff') as result:
            page.goto(base + '/#/pr/' + ident)
        assert result.value.json()['pr_id'] == ident
        expect(row).to_be_visible()

    def locale(lang):
        nonlocal m, body, send, approve, changes
        picker.select_option(lang)
        expect(page.locator('html')).to_have_attribute('lang', lang)
        m = messages[lang]
        body = page.locator(f'textarea[aria-label="{m["reviews"]}"]')
        send, approve, changes = [page.get_by_role('button', name=m[key], exact=True)
                                  for key in ('comment', 'approveAndMerge', 'requestChanges')]
        expect(body).to_be_visible()

    def blocked(*controls):
        for control in controls:
            if control.is_visible():
                expect(control).to_be_disabled()

    def state(value):
        expect(panel).to_have_attribute('data-summary-draft', value)
        if value != 'ready':
            blocked(restore)

    def size(control):
        box = control.bounding_box()
        assert box and min(box['width'], box['height']) >= 44, box

    def activate(button):
        expect(button).to_be_enabled()
        button.evaluate("el => el.scrollIntoView({block:'center', inline:'nearest'})")
        if page.viewport_size['width'] == 390:
            size(button)
            button.tap()
        else:
            button.focus()
            expect(button).to_be_focused()
            page.keyboard.press('Enter')

    def layout(lang, status):
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        assert panel.evaluate('el => el.scrollWidth <= el.clientWidth + 1 && el.getBoundingClientRect().left >= 0 '
                              '&& el.getBoundingClientRect().right <= innerWidth + 1')
        size(body)
        for button in (save, restore, discard, send):
            if button.is_visible():
                size(button)
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            panel.evaluate("el => el.scrollIntoView({block:'center'})")
            page.screenshot(path=Path(folder) / f'summary-draft-{lang}-{page.viewport_size["width"]}-{status}.png')

    def slots(prefix=PREFIX):
        return page.evaluate('prefix => Object.entries(sessionStorage).filter(([k]) => k.startsWith(prefix))', prefix)

    def ready():
        state('ready')
        expect(panel.get_by_role('status')).to_have_text(m['reviewDraftReady'])
        expect(body).to_have_value('')
        expect(restore).to_have_accessible_name(m['codeDraftRestore'])
        expect(discard).to_have_accessible_name(m['reviewDraftDiscard'])
        expect(restore).to_be_enabled()
        expect(discard).to_be_enabled()

    def save_new(text=BODY):
        state('none')
        expect(body).to_have_value('')
        expect(save).to_have_accessible_name(m['reviewDraftSave'])
        local = page.evaluate('JSON.stringify(localStorage)')
        body.fill(text)
        assert not slots()
        activate(save)
        ready()
        expect(restore).to_be_focused()
        (key, value), = slots()
        assert value and all(s not in key + value for s in (token, admin, 'summary-8127', 'summary-9258'))
        assert page.evaluate('JSON.stringify(localStorage)') == local
        return key

    def resume(ident, text=BODY):
        ready()
        # Observe the first committed restoration, before any later animation
        # frame can hide a failed focus attempt on the disabled editor.
        body.evaluate('''textarea => {
            const panel = document.querySelector('[data-summary-draft]');
            window.summaryFocus = null;
            const observer = new MutationObserver(() => {
                if (panel.dataset.summaryDraft !== 'restored' || textarea.disabled) return;
                window.summaryFocus = document.activeElement === textarea;
                observer.disconnect();
            });
            observer.observe(panel.parentElement, {attributes:true, subtree:true});
        }''')
        endpoint = root + 'pull-requests/' + ident
        with (page.expect_response(endpoint) as current, page.expect_response(endpoint + '/diff') as diff):
            activate(restore)
        assert current.value.status == diff.value.status == 200
        assert current.value.json()['id'] == diff.value.json()['pr_id'] == ident
        state('restored')
        expect(panel.get_by_role('status')).to_have_text(m['summaryDraftRestored'])
        expect(body).to_be_focused()
        assert page.evaluate('window.summaryFocus') is True
        expect(body).to_have_value(text)
        expect(send).to_be_enabled()
        blocked(approve, changes)

    def remove():
        activate(discard)
        state('none')
        expect(body).to_be_focused()
        assert not slots()

    def publish(ident, text, *, lose=False):
        # A real transaction in both cases. Observe the slot at the POST boundary
        # and before releasing the history GET, even when Chrome loses the 201.
        target = 'pull-requests/' + ident
        url = root + target + '/reviews'
        diff = api(target + '/diff', token=admin)
        before = slots()
        assert len(before) == 1 and not api(target + '/reviews', token=admin)['items']
        calls, snapshots, receipts = [], [], []

        def intercept(route):
            method = route.request.method
            calls.append(method)
            snapshots.append(slots())
            if method == 'GET':
                return route.continue_()
            if calls != ['POST']:
                return route.abort('failed')
            result = route.fetch(timeout=10000, max_redirects=0, max_retries=0)
            receipts.append((result.status, result.json()))
            if lose:
                return route.abort('failed')
            route.fulfill(response=result)

        page.route(url, intercept)
        try:
            with (page.expect_response(lambda r: r.url == url and r.request.method == 'GET') as readback,
                  page.expect_request(lambda r: r.url == url and r.method == 'POST') as sent):
                activate(send)
            assert calls == ['POST', 'GET'], calls
            pending, at_read = snapshots
            assert pending == at_read and pending != before and pending[0][0] == before[0][0] and pending[0][1]
            assert sent.value.post_data_json == dict(body=text, decision='comment', expected_revision=diff['edit_revision'],
                                                     source_oid=diff['source_oid'], target_oid=diff['target_oid'])
            (status, receipt), = receipts
            assert status == 201 and readback.value.status == 200
            assert readback.value.json()['items'] == [receipt]
            assert receipt['pull_request_id'] == ident and receipt['reviewer'] == 'admin'
            assert receipt['decision'] == 'comment' and receipt['body'] == text
            assert 'anchor' not in receipt and 'findings' not in receipt
            assert all(receipt[k] == diff[k] for k in ('source_oid', 'target_oid', 'edit_revision'))
        finally:
            page.unroute(url, intercept)

        def confirmed_or_locked():
            expect(page.locator('.j-card').get_by_text(text, exact=True)).to_be_visible()
            if lose:
                state('uncertain')
                expect(panel.get_by_role('status')).to_have_text(m['reviewDraftUnconfirmed'])
                expect(body).to_be_disabled()
                blocked(send, save, approve, changes)
                assert slots() == pending
            else:
                state('none')
                expect(body).to_have_value('')
                assert not slots()

        confirmed_or_locked()
        with page.expect_response(url) as history:
            page.reload()
        assert history.value.request.method == 'GET' and history.value.json()['items'] == [receipt]
        confirmed_or_locked()
        assert api(target + '/reviews', token=admin)['items'] == [receipt]
        assert api(target, token=admin)['state'] == 'open'
        assert writes == [('POST', url)]
        writes.clear()

    m = body = send = approve = changes = None
    visit(pr)
    locale('en')
    expect(approve).to_be_enabled()
    expect(changes).to_be_enabled()
    key = save_new()
    visit(other)
    state('none')
    expect(body).to_have_value('')
    visit(pr)
    ready()
    body.fill('New input must survive')
    blocked(restore)
    expect(body).to_have_value('New input must survive')
    body.fill('')
    ready()
    page.route(root + path + '/diff', lambda route: route.fulfill(status=403, json={}), times=1)
    with page.expect_response(root + path + '/diff') as denied:
        activate(restore)
    assert denied.value.status == 403
    expect(panel.get_by_role('alert')).to_be_visible()
    expect(restore).to_be_enabled()
    expect(body).to_have_value('')
    resume(pr)
    for command in (' /hold\n', '/unhold', '\t/retest  ', '\u0085/hold\u0085'):
        body.fill(command)
        blocked(save, send, approve, changes)
    body.fill(BODY)
    expect(send).to_be_enabled()
    blocked(approve, changes)
    # Storage can fail after restore. Refuse the POST if the pending marker
    # cannot be persisted, and leave both the text and original draft intact.
    saved = slots()
    page.evaluate('''prefix => {
        const set = Storage.prototype.setItem;
        Storage.prototype.setItem = function (key, value) {
            if (this === sessionStorage && key.startsWith(prefix))
                throw new DOMException('Full', 'QuotaExceededError');
            return set.call(this, key, value);
        };
    }''', PREFIX)
    activate(send)
    expect(panel.get_by_role('alert')).to_be_visible()
    expect(body).to_have_value(BODY)
    assert not writes and slots() == saved
    page.reload()
    ready()
    # Use two independently issued human sessions belonging to the same user.
    page.evaluate('v => localStorage.setItem("jewel_token", v)', admin)
    page.reload()
    expect(row).to_be_visible()
    state('none')
    expect(body).to_have_value('')
    page.evaluate('v => localStorage.setItem("jewel_token", v)', token)
    page.reload()
    ready()
    page.evaluate("key => sessionStorage.setItem(key, 'broken')", key)
    page.reload()
    state('invalid')
    expect(body).to_have_value('')
    remove()
    save_new()
    page.evaluate('() => { const now = Date.now; Date.now = () => now() + 86400000; }')
    activate(restore)
    state('invalid')
    expect(body).to_have_value('')
    remove()
    page.reload()
    state('none')
    page.evaluate('''() => Object.defineProperty(window, 'sessionStorage', {
        get() { throw new DOMException('Blocked', 'SecurityError'); }
    }) && true''')
    visit(other)
    state('unavailable')
    blocked(save)
    page.reload()
    state('none')
    visit(pr)
    print('PR/session isolation, new input, 403, commands, quota, corruption, 24h expiry and denied storage OK')

    for change in ('topic', 'main', 'revision'):
        save_new()
        if change == 'revision':
            api(path, dict(action='edit', expected_revision=0, title='Revised', body=''), admin, method='PATCH')
        else:
            move(change)
        activate(restore)
        state('stale')
        expect(body).to_have_value('')
        page.reload()
        state('stale')
        expect(body).to_have_value('')
        remove()
    assert not writes
    print('Live and reloaded source, target and edit revision mismatches refused OK')

    # Keep a real, independently restorable inline draft throughout the matrix.
    activate(row.get_by_role('button'))
    inline_body.fill(inline['BODY'])
    activate(page.get_by_test_id('review-draft-save'))
    expect(inline_restore).to_be_enabled()
    saved_inline = slots('jewel:review-draft:v1:')
    assert len(saved_inline) == 1 and not slots()
    for width, height in ((1440, 900), (390, 844)):
        page.set_viewport_size(dict(width=width, height=height))
        for lang in ('en', 'zh-TW', 'zh-CN'):
            locale(lang)
            save_new()
            page.goto(base + '/#/runs')
            expect(page.get_by_label(m['filterRuns'], exact=True)).to_be_visible()
            expect(panel).to_have_count(0)
            page.go_back()
            ready()
            page.reload()
            expect(page.locator('html')).to_have_attribute('lang', lang)
            ready()
            expect(inline_restore).to_be_enabled()
            layout(lang, 'ready')
            resume(pr)
            layout(lang, 'restored')
            assert not errors and not writes and slots('jewel:review-draft:v1:') == saved_inline
            print(f'{lang} {width} save, Runs, back, reload, manual restore, focus and 44px OK')
            if width != 390 or lang != 'zh-CN':
                remove()
                expect(body).to_have_value('')

    publish(pr, BODY)
    assert slots('jewel:review-draft:v1:') == saved_inline
    activate(inline_restore)
    expect(inline_body).to_be_focused()
    expect(inline_body).to_have_value(inline['BODY'])
    expect(body).to_have_value('')
    print('One mobile comment, real 201, matching history and only the summary cleared OK')

    page.set_viewport_size(dict(width=1440, height=900))
    visit(other)
    locale('en')
    save_new(LOST)
    page.reload()
    resume(other, LOST)
    assert not writes
    publish(other, LOST, lose=True)
    remove()
    assert not writes and not errors
    print('Lost real 201, read-only history, uncertain after reload and no resend OK')


if __name__ == '__main__':
    started = monotonic()
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block', has_touch=True)
            page.set_default_timeout(10000)
            exercise(page, directory, admin, password)
        finally:
            browser.close()
    print(f'Summary draft acceptance: {monotonic() - started:.1f}s')
