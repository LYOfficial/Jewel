# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise per-file drafts in Chrome against a disposable, already built JEWEL_TEST_BINARY."""
import os
import re
import runpy
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


draft = runpy.run_path(str(Path(__file__).with_name('test-code-draft.py')))
editor, fixture, messages, api = draft['editor'], draft['fixture'], draft['messages'], draft['api']
FILE, OTHER = editor['FILE'], editor['OTHER']
NOTE = 'notes-only-6152'


def exercise(page, directory, admin, password):
    base = api.__globals__['base']
    assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
    git, head = editor['seed'](directory, admin)
    refs = {'main': head}
    notes = git('cat-file', 'blob', head + ':' + OTHER).decode()
    assert notes.count('row 98\n') == 1
    final = {FILE: draft['FINAL'], OTHER: notes.replace('row 98\n', f'row 98 {NOTE}\n')}
    repositories = base + '/api/v1/repositories'
    source = repositories + '/admin/mobile/'
    commit_url, branches = source + 'commit', source + 'branches'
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
            writes.append(request)

    def dialog(prompt):
        if prompt.type == 'beforeunload' or (prompt.type == 'confirm' and (
                prompt.message == m['discardUncommittedChanges'] or m['codeDraftDiscard'] in prompt.message)):
            prompt.accept()
        else:
            errors.append('Unexpected dialog: ' + prompt.type)
            prompt.dismiss()

    page.on('request', observe)
    page.on('dialog', dialog)
    page.goto(base + '/#/r/admin~mobile')
    picker = page.locator('select:has(option[value="zh-TW"])').first
    card = page.locator('.j-repo-file')
    # Only the selected CodeMirror panel is exposed to accessibility queries.
    panel = card.get_by_role('tabpanel')
    field = panel.locator('.cm-content')
    bar = card.locator('.j-code-draft')
    save = bar.get_by_test_id('code-draft-save')
    restore = bar.get_by_test_id('code-draft-restore')
    discard = bar.get_by_test_id('code-draft-discard')

    def button(key):
        return card.get_by_role('button', name=m[key], exact=True)

    def activate(control):
        expect(control).to_be_enabled()
        control.evaluate("el => el.scrollIntoView({block:'center', inline:'nearest'})")
        if width < 820:
            box = control.bounding_box()
            assert min(box['width'], box['height']) >= 44, box
            control.tap()
        else:
            control.focus()
            expect(control).to_be_focused()
            page.keyboard.press('Enter')

    def layout():
        expect(bar).to_have_count(1)
        expect(bar).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (width, lang)
        assert card.locator('.j-code-draft, .j-code-draft button, .j-ed-grid').evaluate_all('''nodes =>
            nodes.every(el => {
                const r = el.getBoundingClientRect();
                return r.left >= 0 && r.right <= innerWidth + 1 && el.scrollWidth <= el.clientWidth + 1 &&
                    (innerWidth >= 820 || el.tagName !== 'BUTTON' || Math.min(r.width, r.height) >= 44);
            })'''), (width, lang)

    def tab(path):
        activate(card.get_by_role('tab', name=path, exact=True))
        expect(panel).to_have_accessible_name(path)

    def open_file(path):
        expect(page.locator('html')).to_have_attribute('lang', lang)
        expect(page.get_by_label(m['currentBranch'], exact=True)).to_have_value('main')
        entry = page.get_by_text(path, exact=True)
        with page.expect_response(source + 'blob?*') as read:
            if width < 820:
                entry.tap()
            else:
                entry.click()
        blob = read.value.json()
        assert blob['ref'] == head and blob['path'] == path
        expect(bar).to_have_count(0)
        activate(button('edit'))
        expect(panel).to_have_accessible_name(path)
        expect(field).to_have_accessible_name(m['editFileContents'])

    def open_notes():
        if width < 820:
            activate(button('editTree'))
        activate(card.locator('.j-edit-tree').get_by_title(OTHER, exact=True))
        expect(panel).to_have_accessible_name(OTHER)
        expect(card.get_by_role('tab')).to_have_count(2)

    def jump(number, text):
        line = panel.get_by_test_id('editor-line')
        line.evaluate("el => el.scrollIntoView({block:'center'})")
        if width < 820:
            line.tap()
        line.fill(str(number))
        line.press('Enter')
        expect(field).to_be_focused()
        expect(field.locator('.cm-activeLine')).to_have_text(re.compile('^' + re.escape(text) + '$'))

    def document(path, changed=False):
        expect(panel).to_have_accessible_name(path)
        footer = panel.locator('.j-editor-footer')
        if path == FILE:
            text = final[FILE] if changed else editor['ORIGINAL']
            expect(field.locator('.cm-line')).to_have_text([re.compile('^' + re.escape(s) + '$')
                                                            for s in text.split('\r\n')])
            expect(footer.get_by_text('CRLF', exact=True)).to_be_visible()
        else:
            # CodeMirror virtualizes the long file; bring its changed line into view.
            jump(98, f'row 98 {NOTE}' if changed else 'row 98')
            expect(footer.get_by_text('LF', exact=True)).to_be_visible()

    def edit(path):
        document(path)
        if path == FILE:
            jump(3, '  return 17')
            activate(panel.get_by_test_id('editor-indent'))
            expect(field).to_be_focused()
        page.keyboard.press('End')
        page.keyboard.insert_text('0  # ' + draft['MARKER'] if path == FILE else ' ' + NOTE)
        document(path, changed=True)

    def session():
        return page.evaluate('() => ({...sessionStorage})')

    def save_pair():
        open_file(FILE)
        open_notes()
        tab(FILE)
        slots = {}
        local = page.evaluate('() => ({...localStorage})')
        for path in (FILE, OTHER):
            if path == OTHER:
                tab(OTHER)
            expect(bar).to_have_count(0)
            before = session()
            edit(path)
            expect(save).to_have_accessible_name(m['codeDraftSave'])
            expect(bar.locator('code')).to_have_text(path)
            expect(bar).to_contain_text(m['codeDraftMultiHint'])
            expect(discard).to_have_count(0)
            layout()
            assert session() == before
            activate(save)
            expect(card).to_contain_text(m['codeDraftSaved'])
            expect(save).to_have_accessible_name(m['codeDraftReplace'])
            expect(discard).to_have_accessible_name(m['codeDraftDiscard'])
            expect(restore).to_have_count(0)
            after = session()
            slot, = after.keys() - before.keys()
            assert after[slot] and all(after.get(k) == v for k, v in before.items())
            assert all(s not in slot + after[slot] for s in (token, admin, FILE, OTHER, draft['MARKER'], NOTE,
                                                            'def price', 'row 98'))
            slots[path] = slot
        assert slots[FILE] != slots[OTHER] and after[slots[FILE]] != after[slots[OTHER]]
        assert local == page.evaluate('() => ({...localStorage})')
        assert not writes and not errors, errors
        return slots

    def resume(path):
        expect(restore).to_have_accessible_name(m['codeDraftRestore'])
        expect(discard).to_have_accessible_name(m['codeDraftDiscard'])
        expect(save).to_have_count(0)
        document(path)
        layout()
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            bar.evaluate("el => el.scrollIntoView({block:'start'})")
            page.screenshot(path=Path(folder) / f'multi-draft-{path}-{width}-{lang}.png',
                            style='body { visibility: hidden !important } .j-repo-file { visibility: visible !important }',
                            mask=[card.locator('input:visible, textarea:visible, .j-ed-heading code'),
                                  card.get_by_text(draft['MARKER']), card.get_by_text(NOTE)])
        with page.expect_response(repositories) as grants, page.expect_response(branches) as tips:
            activate(restore)
        repo, = [r for r in grants.value.json()['items'] if r['owner'] == 'admin' and r['name'] == 'mobile']
        assert repo['can_push'] and any(b['name'] == 'main' and b['object_id'] == head for b in tips.value.json()['items'])
        expect(card).to_contain_text(m['codeDraftRestored'])
        expect(field).to_be_focused()
        document(path, changed=True)
        expect(restore).to_have_count(0)
        expect(save).to_have_accessible_name(m['codeDraftReplace'])
        layout()
        assert not writes

    def round_trip():
        slots = save_pair()
        page.reload()
        open_file(FILE)
        open_notes()
        # Restore in reverse order, checking that the first file still needs explicit restoration.
        resume(OTHER)
        tab(FILE)
        resume(FILE)
        tab(OTHER)
        document(OTHER, changed=True)
        expect(card.locator('.j-ed-changes button')).to_have_text([FILE, OTHER])
        return slots

    def prepare(branch):
        title = 'Update files: ' + branch
        card.get_by_label(m['commitMessage'], exact=True).fill(title)
        card.get_by_role('textbox', name=m['editNewBranch'], exact=True).fill(branch)
        return title

    def verify(branch, title, receipt, expected):
        commit = receipt['commit_id']
        assert receipt['previous_head'] == head and receipt['branch'] == branch
        assert [(r.method, r.url) for r in writes] == [('POST', commit_url)] and not errors, errors
        assert writes[0].post_data_json == dict(branch=branch, create_from='main', expected_head=head, message=title,
                                               changes=[dict(path=p, content=text) for p, text in expected.items()])
        refs[branch] = commit
        actual = git('for-each-ref', '--format=%(refname:short) %(objectname)', 'refs/heads').decode().splitlines()
        assert dict(row.split() for row in actual) == refs
        assert git('rev-list', '--parents', '-1', commit).decode().split() == [commit, head]
        assert git('diff-tree', '--no-commit-id', '--name-only', '-r', head, commit).decode().splitlines() == sorted(expected)
        for path, mode in ((FILE, b'100755'), (OTHER, b'100644')):
            assert git('ls-tree', commit, path).startswith(mode + b' blob ')
            assert git('cat-file', 'blob', commit + ':' + path) == expected[path].encode()
        writes.clear()

    def submit(branch, expected, cleared):
        title = prepare(branch)
        assert not writes
        with page.expect_response(commit_url) as posted:
            activate(button('createBranchAndCommit'))
        assert posted.value.status == 201
        receipt = posted.value.json()
        expect(card.get_by_role('status').filter(has_text=receipt['commit_id'][:8])).to_be_visible()
        expect(card.locator('.cm-content')).to_have_attribute('contenteditable', 'false')
        assert session().keys().isdisjoint(cleared)
        page.reload()
        expect(page.get_by_text(FILE, exact=True)).to_be_visible()
        assert session().keys().isdisjoint(cleared)
        verify(branch, title, receipt, expected)

    for width, height in [(1440, 900), (390, 844)]:
        page.set_viewport_size(dict(width=width, height=height))
        for lang in messages:
            m = messages[lang]
            picker.select_option(lang)
            slots = round_trip()
            submit(f'multi-drafts/{lang}-{width}', final, slots.values())
            print(f'{lang} {width}: two drafts, independent restore and focus, one POST, Git bytes, modes and cleanup OK')

    lang, m = 'en', messages['en']
    picker.select_option(lang)
    slots = round_trip()
    # A storage failure midway through marking must revert the first marker
    # without sending any Git request. Both drafts must still be restorable.
    prepare('multi-drafts/blocked')
    page.evaluate('''key => {
        const set = Storage.prototype.setItem;
        Storage.prototype.setItem = function (name, value) {
            if (this === sessionStorage && name === key) {
                Storage.prototype.setItem = set;
                throw new DOMException('Full', 'QuotaExceededError');
            }
            return set.call(this, name, value);
        };
    }''', slots[OTHER])
    activate(button('createBranchAndCommit'))
    expect(card.get_by_role('alert')).to_have_text(m['codeDraftFailed'])
    assert not writes
    page.reload()
    open_file(FILE)
    resume(FILE)
    open_notes()
    resume(OTHER)
    # A definitive server rejection must make every marked copy usable again.
    existing = f'multi-drafts/{lang}-{width}'
    prepare(existing)
    with page.expect_response(commit_url) as rejected:
        activate(button('createBranchAndCommit'))
    assert rejected.value.status == 409 and len(writes) == 1
    assert git('rev-parse', existing).decode().strip() == refs[existing]
    expect(card.get_by_role('alert')).to_be_visible()
    writes.clear()
    page.reload()
    open_file(FILE)
    resume(FILE)
    open_notes()
    resume(OTHER)
    print('Second pending write failure: zero POST; real 409: both drafts recoverable OK')
    # Close a restored tab, reopen it and commit a different edit without restoring again.
    retained = session()[slots[OTHER]]
    activate(card.get_by_role('button', name=m['editCloseFile'].format(OTHER), exact=True))
    expect(panel).to_have_accessible_name(FILE)
    assert session()[slots[OTHER]] == retained
    open_notes()
    expect(restore).to_be_enabled()
    document(OTHER)
    page.keyboard.press('End')
    page.keyboard.insert_text(' separate')
    expect(restore).to_have_count(0)
    expect(save).to_have_accessible_name(m['codeDraftReplace'])
    separate = {FILE: final[FILE], OTHER: notes.replace('row 98\n', 'row 98 separate\n')}
    submit('multi-drafts/separate', separate, [slots[FILE]])
    assert session()[slots[OTHER]] == retained
    open_file(FILE)
    open_notes()
    resume(OTHER)
    activate(discard)
    expect(discard).to_have_count(0)
    assert slots[OTHER] not in session()
    print('Closing a restored tab and submitting a separate edit preserves the unused draft OK')

    page.reload()
    slots = round_trip()
    branch = 'multi-drafts/interrupted'
    title = prepare(branch)
    receipts = []

    def lose_receipt(route):
        # Forward the POST once to the fixture and drop the real successful response.
        result = route.fetch(timeout=15000)
        assert route.request.method == 'POST' and result.status == 201
        receipts.append(result.json())
        route.abort('failed')

    def unconfirmed(path):
        expect(panel).to_have_accessible_name(path)
        if card.get_by_role('tab').count() > 1:
            expect(bar.locator('code')).to_have_text(path)
        expect(bar).to_contain_text(m['codeDraftUnconfirmed'])
        expect(discard).to_have_accessible_name(m['codeDraftDiscard'])
        expect(save).to_have_count(0)
        expect(restore).to_have_count(0)
        expect(button('createBranchAndCommit')).to_be_disabled()
        layout()

    page.route(commit_url, lose_receipt, times=1)
    with page.expect_response(lambda r: r.url == branches and r.request.method == 'GET' and bool(receipts)) as readback:
        activate(button('createBranchAndCommit'))
    receipt, = receipts
    commit = receipt['commit_id']
    assert {b['name']: b['object_id'] for b in readback.value.json()['items']}[branch] == commit
    expect(card).to_contain_text(commit[:8])
    unconfirmed(OTHER)
    tab(FILE)
    unconfirmed(FILE)
    # Open each path alone after reload so one warning cannot mask a recoverable sibling.
    for path in (FILE, OTHER):
        page.reload()
        open_file(path)
        unconfirmed(path)
        edit(path)
        prepare(branch)
        unconfirmed(path)
        pending = session()
        assert all(pending.get(slot) for slot in slots.values())
    activate(discard)
    expect(button('createBranchAndCommit')).to_be_enabled()
    assert slots[OTHER] not in session() and session()[slots[FILE]] == pending[slots[FILE]]
    verify(branch, title, receipt, final)
    print('Lost real 201: branch readback, both paths blocked independently after reload, one Git commit OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block', has_touch=True)
            exercise(page, directory, admin, password)
        finally:
            browser.close()
