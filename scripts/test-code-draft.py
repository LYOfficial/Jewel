# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise single-file drafts in Chrome against a disposable, already built JEWEL_TEST_BINARY."""
import os
import re
import runpy
import secrets
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


editor = runpy.run_path(str(Path(__file__).with_name('test-mobile-editor.py')))
fixture, messages, api = editor['fixture'], editor['messages'], editor['api']
FILE, ORIGINAL = editor['FILE'], editor['ORIGINAL']
MARKER = 'draft-only-8214'
FINAL = editor['FINAL'].replace('170', '170  # ' + MARKER)
TITLE, DETAILS, TOPIC = 'title-only-5937', 'details-only-2846', 'form/only-3482'


def interrupted_commit(page, commit_url, branches, branch, control, activate):
    # Keep both routes installed until the browser finishes its immediate read-back.
    # Removing the last one-shot handler during abort can race that GET in Chromium.
    calls, statuses, receipts = [], [], []

    def posting(request):
        return request.method == 'POST' and request.url == commit_url

    def intercept(route):
        request = route.request
        calls.append(request.method)
        if request.url == branches and request.method == 'GET':
            return route.continue_()
        try:
            if posting(request) and calls == ['POST']:
                result = route.fetch(timeout=15000, max_redirects=0, max_retries=0)
                statuses.append(result.status)
                if result.status == 201:
                    receipts.append(result.json())
        finally:
            route.abort('failed')

    page.route(commit_url, intercept)
    page.route(branches, intercept)
    phase = 'activation'
    try:
        control.evaluate('''el => {
            window.draftClicks = 0;
            el.addEventListener('click', e => { if (e.isTrusted) window.draftClicks++; }, true);
        }''')
        with page.expect_response(lambda r: r.url == branches and r.request.method == 'GET') as readback:
            with page.expect_event('requestfailed', predicate=posting, timeout=20000) as lost:
                with page.expect_request(posting, timeout=5000) as sent:
                    activate(control)
                    page.wait_for_function('window.draftClicks === 1', timeout=3000)
                    phase = 'POST'
                phase = 'interruption'
            assert sent.value == lost.value and lost.value.failure and statuses == [201]
            phase = 'readback'
        assert calls == ['POST', 'GET'] and readback.value.status == 200
        receipt, = receipts
        assert receipt['branch'] == branch
        tips = [b['object_id'] for b in readback.value.json()['items'] if b['name'] == branch]
        assert tips == [receipt['commit_id']] and page.evaluate('window.draftClicks') == 1
        phase = 'verified'
        return receipt
    finally:
        print('Interrupted code commit:', phase, calls, 'server statuses:', statuses, flush=True)
        page.unroute(branches, intercept)
        page.unroute(commit_url, intercept)


def exercise(page, directory, admin, password):
    base = api.__globals__['base']
    assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
    git, head = editor['seed'](directory, admin)
    repositories = base + '/api/v1/repositories'
    source = repositories + '/admin/mobile/'
    commit_url, branches = source + 'commit', source + 'branches'
    refs = {'main': head}
    errors, writes = [], []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.goto(base)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    with page.expect_response(base + '/api/v1/auth/login') as signed_in:
        login.press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    token = signed_in.value.json()['token']
    assert token and token != admin

    def observe(request):
        if request.url.startswith(base + '/') and request.method not in ('GET', 'HEAD', 'OPTIONS'):
            writes.append((request.method, request.url))

    def dialog(prompt):
        if prompt.type == 'beforeunload' or (prompt.type == 'confirm' and m['codeDraftDiscard'] in prompt.message):
            prompt.accept()
        else:
            errors.append('Unexpected dialog: ' + prompt.type)
            prompt.dismiss()

    lang, m = 'en', messages['en']
    page.on('request', observe)
    page.on('dialog', dialog)
    page.goto(base + '/#/r/admin~mobile')
    picker = page.locator('select:has(option[value="zh-TW"])').first
    card = page.locator('.j-repo-file')
    panel = card.get_by_role('tabpanel')
    field = panel.locator('.cm-content')
    bar = card.locator('.j-code-draft')
    restore = card.get_by_test_id('code-draft-restore')
    discard = card.get_by_test_id('code-draft-discard')
    save = card.get_by_test_id('code-draft-save')

    def button(key):
        return card.get_by_role('button', name=m[key], exact=True)

    def activate(control):
        expect(control).to_be_enabled()
        control.evaluate("el => el.scrollIntoView({block:'center', inline:'nearest'})")
        if page.viewport_size['width'] < 820:
            box = control.bounding_box()
            assert min(box['width'], box['height']) >= 44, box
            control.tap()
        else:
            control.focus()
            expect(control).to_be_focused()
            page.keyboard.press('Enter')

    def layout(state, anchor=None):
        width = page.viewport_size['width']
        expect(card).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (state, width, lang)
        assert card.locator('.j-code-draft, .j-code-draft button, .j-ed-grid').evaluate_all('''nodes =>
            nodes.every(el => {
                const r = el.getBoundingClientRect();
                return r.left >= 0 && r.right <= innerWidth + 1 && el.scrollWidth <= el.clientWidth + 1 &&
                    (innerWidth >= 820 || el.tagName !== 'BUTTON' || Math.min(r.width, r.height) >= 44);
            })'''), (state, width, lang)
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            # Only the synthetic editor is visible. Hide form values, draft markers and Git identifiers.
            (anchor or bar).evaluate("el => el.scrollIntoView({block:'start'})")
            page.screenshot(path=Path(folder) / f'code-draft-{state}-{width}-{lang}.png',
                            style='body { visibility: hidden !important } .j-repo-file { visibility: visible !important }',
                            mask=[card.locator('input:visible, textarea:visible, code:visible'),
                                  card.get_by_text(MARKER)])

    def document(text):
        expect(field.locator('.cm-line')).to_have_text([re.compile('^' + re.escape(s) + '$')
                                                        for s in text.split('\r\n')])
        expect(panel.locator('.j-editor-footer')).to_contain_text('CRLF')

    def form():
        return (card.get_by_label(m['commitMessage'], exact=True), card.get_by_label(m['editDescription'], exact=True),
                card.get_by_role('textbox', name=m['editNewBranch'], exact=True))

    def fresh_form():
        title, details, topic = form()
        expect(title).to_have_value('')
        expect(details).to_have_value('')
        expect(topic).not_to_have_value(TOPIC)

    def open_file():
        expect(page.locator('html')).to_have_attribute('lang', lang)
        expect(page.get_by_label(m['currentBranch'], exact=True)).to_have_value('main')
        with page.expect_response(source + 'blob?*') as read:
            page.get_by_text(FILE, exact=True).click()
        blob = read.value.json()
        assert blob['ref'] == head and blob['path'] == FILE and blob['content'] == ORIGINAL
        expect(bar).to_have_count(0)
        activate(button('edit'))
        expect(field).to_have_accessible_name(m['editFileContents'])
        document(ORIGINAL)
        fresh_form()

    def edit():
        line = panel.get_by_test_id('editor-line')
        line.fill('3')
        line.press('Enter')
        expect(field).to_be_focused()
        expect(field.locator('.cm-activeLine')).to_have_text(re.compile('^  return 17$'))
        activate(panel.get_by_test_id('editor-indent'))
        expect(field).to_be_focused()
        page.keyboard.press('End')
        page.keyboard.insert_text('0  # ' + MARKER)
        document(FINAL)

    def save_new(capture=False):
        before, local = page.evaluate('() => [{...sessionStorage}, {...localStorage}]')
        edit()
        expect(save).to_have_accessible_name(m['codeDraftSave'])
        expect(bar).to_contain_text(m['codeDraftHint'])
        title, details, topic = form()
        title.fill(TITLE)
        details.fill(DETAILS)
        topic.fill(TOPIC)
        if capture:
            layout('edit')
        activate(save)
        expect(card).to_contain_text(m['codeDraftSaved'])
        expect(save).to_have_accessible_name(m['codeDraftReplace'])
        expect(restore).to_have_count(0)
        document(FINAL)
        after = page.evaluate('() => ({...sessionStorage})')
        slot, = after.keys() - before.keys()
        assert after[slot] and all(after.get(k) == v for k, v in before.items())
        assert all(s not in slot + after[slot] for s in (token, admin, FILE, MARKER, TITLE, DETAILS, TOPIC, 'def price'))
        assert local == page.evaluate('() => ({...localStorage})')
        assert not writes, writes
        return slot

    def reopen(capture=False):
        page.reload()
        open_file()
        expect(restore).to_have_accessible_name(m['codeDraftRestore'])
        expect(discard).to_have_accessible_name(m['codeDraftDiscard'])
        expect(restore).to_be_enabled()
        document(ORIGINAL)
        if capture:
            layout('saved')

    def resume(capture=False):
        with page.expect_response(repositories) as grants, page.expect_response(branches) as tips:
            activate(restore)
        repo, = [r for r in grants.value.json()['items'] if r['owner'] == 'admin' and r['name'] == 'mobile']
        assert repo['can_push'] and any(b['name'] == 'main' and b['object_id'] == head for b in tips.value.json()['items'])
        expect(card).to_contain_text(m['codeDraftRestored'])
        expect(field).to_be_focused()
        document(FINAL)
        fresh_form()
        expect(restore).to_have_count(0)
        if capture:
            layout('restored')
            activate(button('editPreview'))
            expect(card.locator('.cm-deletedChunk:visible')).to_contain_text('return 17')
            expect(card.locator('.cm-merge-b .cm-changedLine:visible')).to_contain_text('return 170  # ' + MARKER)
            layout('diff', card.locator('.cm-merge-b:visible'))
            activate(button('editBack'))
            document(FINAL)
        assert not writes, writes

    def cleared(slot):
        assert page.evaluate('key => sessionStorage.getItem(key) === null', slot)
        expect(discard).to_have_count(0)
        expect(restore).to_have_count(0)

    def remove(slot):
        activate(discard)
        expect(discard).to_have_count(0)
        cleared(slot)

    def verify_git(branch, receipt):
        commit = receipt['commit_id']
        assert receipt['previous_head'] == head and receipt['branch'] == branch
        refs[branch] = commit
        assert git('rev-list', '--parents', '-1', commit).decode().split() == [commit, head]
        assert git('diff-tree', '--no-commit-id', '--name-only', '-r', head, commit).splitlines() == [FILE.encode()]
        assert git('ls-tree', commit, FILE).startswith(b'100755 blob ')
        assert git('cat-file', 'blob', commit + ':' + FILE) == FINAL.encode()
        actual = git('for-each-ref', '--format=%(refname:short) %(objectname)', 'refs/heads').decode().splitlines()
        assert dict(row.split() for row in actual) == refs
        assert writes == [('POST', commit_url)] and not errors, (writes, errors)

    def prepare(branch):
        title, _, topic = form()
        title.fill('Adjust price: ' + branch)
        topic.fill(branch)
        expect(button('createBranchAndCommit')).to_be_enabled()
        assert not writes, writes

    for width, height in [(1440, 900), (390, 844)]:
        page.set_viewport_size(dict(width=width, height=height))
        for lang in messages:
            m = messages[lang]
            picker.select_option(lang)
            open_file()
            slot = save_new(capture=True)
            reopen(capture=True)
            resume(capture=True)
            branch = f'drafts/{lang}-{width}'
            prepare(branch)
            with page.expect_response(commit_url) as posted:
                activate(button('createBranchAndCommit'))
            assert posted.value.status == 201
            expected = dict(branch=branch, create_from='main', expected_head=head, message='Adjust price: ' + branch,
                            changes=[dict(path=FILE, content=FINAL)])
            assert posted.value.request.post_data_json == expected
            receipt = posted.value.json()
            expect(card.get_by_role('status').filter(has_text=receipt['commit_id'][:8])).to_be_visible()
            expect(card.locator('.cm-content')).to_have_attribute('contenteditable', 'false')
            cleared(slot)
            page.reload()
            expect(page.get_by_text(FILE, exact=True)).to_be_visible()
            cleared(slot)
            verify_git(branch, receipt)
            writes.clear()
            print(f'{lang} {width}: manual restore, focus, diff, one POST, cleanup, Git bytes and mode OK')

    lang, m = 'en', messages['en']
    picker.select_option(lang)
    open_file()
    slot = save_new()
    reopen()
    # Editing blocks restore. Replacement remains scoped to the selected path.
    field.press('Control+End')
    page.keyboard.insert_text('# unsaved')
    expect(save).to_have_accessible_name(m['codeDraftReplace'])
    expect(restore).to_have_count(0)
    activate(button('editTree'))
    card.locator('.j-edit-tree').get_by_title(editor['OTHER'], exact=True).tap()
    expect(panel).to_have_accessible_name(editor['OTHER'])
    expect(bar).to_have_count(0)
    activate(card.get_by_role('tab', name=FILE, exact=True))
    expect(field).to_contain_text('# unsaved')
    expect(bar.locator('code')).to_have_text(FILE)
    expect(save).to_have_accessible_name(m['codeDraftReplace'])
    expect(restore).to_have_count(0)
    # A separate edit of this path must not consume the draft we declined to restore.
    branch = 'drafts/separate'
    prepare(branch)
    with page.expect_response(commit_url) as separate:
        activate(button('createBranchAndCommit'))
    assert separate.value.status == 201 and writes == [('POST', commit_url)]
    refs[branch] = separate.value.json()['commit_id']
    expect(card.get_by_role('status').filter(has_text=refs[branch][:8])).to_be_visible()
    assert git('cat-file', 'blob', refs[branch] + ':' + FILE) == (ORIGINAL + '# unsaved').encode()
    writes.clear()
    reopen()
    resume()
    # A definitive rejection returns the draft to the recoverable state.
    prepare(branch)
    with page.expect_response(commit_url) as rejected:
        activate(button('createBranchAndCommit'))
    assert rejected.value.status == 409 and writes == [('POST', commit_url)]
    expect(card.get_by_role('alert')).to_be_visible()
    expect(save).to_be_enabled()
    assert git('rev-parse', branch).decode().strip() == refs[branch]
    writes.clear()
    reopen()

    # Change only the commit, keeping the same tree and executable blob. The already
    # visible Restore action must detect this before touching the editor.
    tree = git('rev-parse', head + '^{tree}').decode().strip()
    moved = git('commit-tree', tree, '-p', head, '-m', 'Advance main').decode().strip()
    git('update-ref', 'refs/heads/main', moved, head)
    head = refs['main'] = moved
    activate(restore)
    expect(bar).to_contain_text(m['codeDraftStale'])
    expect(restore).to_have_count(0)
    document(ORIGINAL)
    page.reload()
    open_file()
    expect(bar).to_contain_text(m['codeDraftStale'])
    expect(restore).to_have_count(0)
    layout('stale')
    remove(slot)
    assert not writes, writes
    print('Dirty text, multiple tabs, moved branch with identical blob and explicit discard OK')

    # A second login by the same user must not see the first session's draft.
    slot = save_new()
    page.evaluate('token => localStorage.setItem("jewel_token", token)', admin)
    page.reload()
    open_file()
    edit()
    expect(save).to_have_accessible_name(m['codeDraftSave'])
    expect(discard).to_have_count(0)
    page.evaluate('token => localStorage.setItem("jewel_token", token)', token)
    reopen()
    page.evaluate("key => sessionStorage.setItem(key, 'broken')", slot)
    page.reload()
    open_file()
    expect(bar).to_contain_text(m['codeDraftInvalid'])
    expect(restore).to_have_count(0)
    remove(slot)

    # Expiration during an open editor must also be checked on explicit restore.
    slot = save_new()
    reopen()
    page.evaluate('''() => {
        const now = Date.now;
        Date.now = () => now() + 25 * 60 * 60 * 1000;
    }''')
    activate(restore)
    expect(bar).to_contain_text(m['codeDraftInvalid'])
    expect(restore).to_have_count(0)
    document(ORIGINAL)
    remove(slot)
    page.reload()
    open_file()
    edit()
    page.evaluate('''() => {
        const set = Storage.prototype.setItem;
        Storage.prototype.setItem = function (...args) {
            if (this === sessionStorage) throw new DOMException('Full', 'QuotaExceededError');
            return set.apply(this, args);
        };
    }''')
    activate(save)
    expect(card).to_contain_text(m['codeDraftFailed'])
    expect(save).to_be_enabled()
    document(FINAL)
    cleared(slot)
    page.reload()
    expect(page.get_by_text(FILE, exact=True)).to_be_visible()
    page.evaluate('''() => {
        Object.defineProperty(window, 'sessionStorage', {
            get() { throw new DOMException('Blocked', 'SecurityError'); }
        });
    }''')
    open_file()
    expect(bar).to_contain_text(m['codeDraftUnavailable'])
    edit()
    expect(save).to_have_count(0)
    assert not writes, writes
    print('Separate sessions, damaged and expired drafts, quota failure and denied access OK')

    # A real per-repository downgrade during editing must prevent decryption into the editor.
    account = 'draft-writer'
    initial = api('admin/members', dict(username=account), admin, 201)['initial_password']
    writer = api('auth/login', dict(username=account, password=initial))['token']
    api('auth/change-password', dict(username=account, password=secrets.token_hex(20)), writer)
    repo, = [r for r in api('repositories', token=admin)['items'] if r['owner'] == 'admin' and r['name'] == 'mobile']
    members = f"repositories/{repo['id']}/members"

    def grant(role):
        revision = api(members, token=admin)['revision']
        api(members, dict(username=account, role=role, expected_revision=revision), admin)

    grant('write')
    page.evaluate('token => localStorage.setItem("jewel_token", token)', writer)
    page.reload()
    open_file()
    slot = save_new()
    reopen()
    grant('read')
    with page.expect_response(repositories) as denied:
        activate(restore)
    assert not next(r for r in denied.value.json()['items'] if r['id'] == repo['id'])['can_push']
    expect(card).to_contain_text(m['accessDenied'])
    document(ORIGINAL)
    remove(slot)
    page.reload()
    page.get_by_text(FILE, exact=True).click()
    expect(card.get_by_text(m['readOnly'], exact=True)).to_be_visible()
    expect(button('edit')).to_have_count(0)
    grant('none')
    page.evaluate('token => localStorage.setItem("jewel_token", token)', token)
    print('Live repository write downgrade blocks restore and read-only re-entry OK')

    page.reload()
    open_file()
    slot = save_new()
    reopen()
    resume()
    activate(button('editTree'))
    card.locator('.j-edit-tree').get_by_title(editor['OTHER'], exact=True).tap()
    expect(panel).to_have_accessible_name(editor['OTHER'])
    expect(bar).to_have_count(0)
    branch = 'drafts/interrupted'
    prepare(branch)
    receipt = interrupted_commit(page, commit_url, branches, branch, button('createBranchAndCommit'), activate)
    commit = receipt['commit_id']
    expect(bar).to_contain_text(m['codeDraftUnconfirmed'])
    expect(card).to_contain_text(commit[:8])
    expect(button('createBranchAndCommit')).to_be_disabled()
    expect(save).to_have_count(0)
    expect(restore).to_have_count(0)
    layout('unconfirmed')
    page.reload()
    open_file()
    expect(bar).to_contain_text(m['codeDraftUnconfirmed'])
    expect(restore).to_have_count(0)
    # Even with valid new edits and a complete form, the unresolved draft blocks a retry.
    edit()
    title, _, topic = form()
    title.fill('Adjust price: ' + branch)
    topic.fill(branch)
    expect(save).to_have_count(0)
    expect(button('createBranchAndCommit')).to_be_disabled()
    remove(slot)
    expect(button('createBranchAndCommit')).to_be_enabled()
    document(FINAL)
    page.reload()
    open_file()
    cleared(slot)
    verify_git(branch, receipt)
    print('Lost real 201, read-only branch check, no resend across reload, discard and one Git commit OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block', has_touch=True)
            exercise(page, directory, admin, password)
        finally:
            browser.close()
