# SPDX-License-Identifier: GPL-3.0-or-later
"""Test repository editing in Chrome against a disposable, already built JEWEL_TEST_BINARY."""
import os
import re
import runpy
import subprocess
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
FILE, OTHER, MIXED = 'price.py', 'notes.txt', 'mixed.txt'
ORIGINAL = 'def price():\r\n    # 金额 🌏\r\n  return 17\r\n'
INDENTED = ORIGINAL.replace('  return', '    return')
FINAL = INDENTED.replace('17', '170')
BRANCH = 'updates/mobile'
COMMANDS = ('undo', 'redo', 'indent', 'outdent')
CONTROLS = ('line', 'go', *COMMANDS)


def seed(directory, admin):
    api('repositories', dict(owner='admin', name='mobile'), admin, 201)
    repo = directory / 'repos/admin/mobile.git'
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
    env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)

    def git(*args, data=''):
        # Keep raw bytes for CRLF checks; avoid checkout filters and host Git settings.
        return subprocess.check_output(['git', '-c', 'user.name=Test', '-c', 'user.email=ui@localhost', *args],
                                       cwd=repo, env=env, input=data.encode(), timeout=15)

    def entry(mode, path, text):
        oid = git('hash-object', '-w', '--stdin', data=text).decode().strip()
        return f'{mode} blob {oid}\t{path}\n'

    entries = (entry('100755', FILE, ORIGINAL) + entry('100644', MIXED, 'one\r\ntwo\n') +
               entry('100644', OTHER, ''.join(f'row {i}\n' for i in range(1, 121))))
    tree = git('mktree', data=entries).decode().strip()
    head = git('commit-tree', tree, '-m', 'Base').decode().strip()
    git('update-ref', 'refs/heads/main', head)
    return git, head


def exercise(page, directory, admin, password):
    git, head = seed(directory, admin)
    base = api.__globals__['base']
    source = base + '/api/v1/repositories/admin/mobile/'
    writes, errors = [], []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.goto(base)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    login.press('Enter')
    page.locator('aside nav').wait_for(state='attached')

    def observe(request):
        if request.url.startswith(base + '/') and request.method not in ('GET', 'HEAD', 'OPTIONS'):
            writes.append((request.method, request.url))

    page.on('request', observe)
    page.goto(base + '/#/r/admin~mobile')
    picker = page.locator('select:has(option[value="zh-TW"])').first
    picker.select_option('en')
    m = messages['en']
    card = page.locator('.j-repo-file')
    # Inactive CodeMirror instances stay mounted, including during diff preview.
    panel = card.get_by_role('tabpanel')
    field = panel.locator('.cm-content')
    active = field.locator('.cm-activeLine')
    tools = {key: panel.get_by_test_id('editor-' + key) for key in CONTROLS}
    line = tools['line']
    visible_tools = page.locator(', '.join(f'[data-testid="editor-{key}"]:visible' for key in CONTROLS))

    def button(key):
        return card.get_by_role('button', name=m[key], exact=True)

    def activate(control):
        expect(control).to_be_enabled()
        control.evaluate("el => el.scrollIntoView({block:'center', inline:'nearest'})")
        if page.viewport_size['width'] < 820:
            control.tap()
        else:
            control.focus()
            expect(control).to_be_focused()
            page.keyboard.press('Enter')

    def capture(element, state):
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            element.evaluate("el => el.scrollIntoView({block:'center'})")
            page.screenshot(path=Path(folder) / f'mobile-editor-{state}-{page.viewport_size["width"]}-{lang}.png')

    def readonly():
        content = card.locator('.cm-content:visible')
        expect(content).to_have_attribute('contenteditable', 'false')
        expect(content).to_have_attribute('aria-readonly', 'true')
        expect(visible_tools).to_have_count(0)

    def document(text):
        # String expectations collapse leading whitespace. Match each short line exactly.
        expect(field.locator('.cm-line')).to_have_text([re.compile('^' + re.escape(s) + '$')
                                                        for s in text.split('\r\n')])

    def at_start(target):
        expect(field).to_be_focused()
        expect(active).to_have_text(re.compile('^' + re.escape(target) + '$'))
        # Check column zero, including the spaces before the first token.
        # CodeMirror schedules its focus update on a timer. Chrome may still
        # have a temporary selection in the first row on the next frame.
        position = field.evaluate('''async (field, target) => {
            const end = performance.now() + 1500;
            let state;
            do {
                await new Promise(requestAnimationFrame);
                const sel = getSelection(), node = sel.anchorNode;
                const row = (node?.parentElement && node.nodeType === Node.TEXT_NODE
                    ? node.parentElement : node)?.closest?.('.cm-line');
                const lines = [...field.querySelectorAll('.cm-line')];
                let column = null;
                if (row && field.contains(row)) {
                    const prefix = document.createRange();
                    prefix.selectNodeContents(row);
                    prefix.setEnd(node, sel.anchorOffset);
                    column = prefix.toString().length;
                }
                state = {focused: document.activeElement === field, collapsed: sel.isCollapsed,
                         renderedRow: lines.indexOf(row) + 1, column};
                if (state.focused && state.collapsed && column === 0 &&
                    row === field.querySelector('.cm-activeLine') && row.textContent === target) return null;
            } while (performance.now() < end);
            return state;
        }''', target, timeout=3000)
        assert position is None, (page.viewport_size['width'], picker.input_value(), target, position)

    def jump(number, target, enter=False):
        line.evaluate("el => el.scrollIntoView({block:'center'})")
        if page.viewport_size['width'] < 820:
            line.tap()
            expect(line).to_be_focused()
        line.fill(str(number))
        if enter:
            line.press('Enter')
        else:
            activate(tools['go'])
        expect(active).to_be_in_viewport()
        at_start(target)
        expect(panel.get_by_role('alert')).to_have_count(0)

    def command(key):
        activate(tools[key])
        expect(field).to_be_focused()

    def tab(path):
        activate(card.get_by_role('tab', name=path, exact=True))
        expect(panel).to_have_accessible_name(path)

    page.get_by_text(MIXED, exact=True).click()
    expect(card.get_by_text(m['readOnly'], exact=True)).to_be_visible()
    readonly()
    page.get_by_text(FILE, exact=True).click()
    expect(button('edit')).to_be_visible()
    readonly()
    activate(button('edit'))
    expect(tools['undo']).to_be_disabled()
    expect(tools['redo']).to_be_disabled()
    tree = card.locator('.j-edit-tree')
    activate(tree.get_by_title(MIXED, exact=True))
    expect(panel).to_have_accessible_name(MIXED)
    readonly()
    activate(card.get_by_role('button', name=m['editCloseFile'].format(MIXED), exact=True))
    page.set_viewport_size(dict(width=390, height=844))
    expect(tree).to_be_hidden()
    activate(button('editTree'))
    activate(tree.get_by_title(OTHER, exact=True))
    expect(panel).to_have_accessible_name(OTHER)
    expect(tree).to_be_hidden()
    jump(98, 'row 98')
    command('indent')
    expect(active).to_have_text(re.compile('^  row 98$'))
    tab(FILE)
    expect(tools['undo']).to_be_disabled()

    for width, height in [(1440, 900), (390, 844), (360, 800)]:
        page.set_viewport_size(dict(width=width, height=height))
        for lang, m in messages.items():
            picker.select_option(lang)
            expect(page.locator('html')).to_have_attribute('lang', lang)
            expect(field).to_have_accessible_name(m['editFileContents'])
            expect(visible_tools).to_have_count(len(CONTROLS))
            for key, control in tools.items():
                expect(control).to_have_accessible_name(m['lineNumber' if key == 'line' else key])
            expect(line).to_have_attribute('inputmode', 'numeric')
            expect(line).to_have_attribute('enterkeyhint', 'go')
            expect(line).to_have_attribute('placeholder', m['lineNumber'])
            assert visible_tools.evaluate_all('''nodes => nodes.every(el => {
                const r = el.getBoundingClientRect();
                return r.width >= 44 && r.height >= 44 && r.left >= 0 && r.right <= innerWidth + 1;
            })'''), (width, lang)
            if width == 1440:
                line.press('Tab')
                expect(tools['go']).to_be_focused()
            # Move away first so every locale must actually navigate, even after undo.
            jump(1, 'def price():', enter=True)
            jump(3, '  return 17', enter=width == 1440)
            invalid = ['', '-1', '2.5', '2x', '1e0', '9007199254740993'] if (width, lang) == (390, 'en') else []
            for raw in [*invalid, '0', '5']:
                line.fill(raw)
                if raw == '5':
                    activate(tools['go'])
                else:
                    line.press('Enter')
                expect(line).to_have_attribute('aria-invalid', 'true')
                expect(panel.get_by_role('alert')).to_have_text(m['lineRange'].format(4))
                expect(active).to_have_text(re.compile('^  return 17$'))
                document(ORIGINAL)
                expect(tools['undo']).to_be_disabled()
            if width == 1440:
                tools['go'].press('Tab')
                at_start('  return 17')
            # A valid jump clears the error and retains the original history.
            jump(3, '  return 17', enter=width != 1440)
            command('indent')
            document(INDENTED)
            expect(tools['redo']).to_be_disabled()
            command('undo')
            document(ORIGINAL)
            command('redo')
            document(INDENTED)
            capture(panel, 'indent')
            command('outdent')
            document(ORIGINAL)
            command('undo')
            document(INDENTED)
            command('undo')
            document(ORIGINAL)
            expect(tools['undo']).to_be_disabled()
    assert not writes and not errors, (writes, errors)
    print('Three locales at 1440/390/360: keyboard, touch, focus, jump, range errors and indentation history OK')

    jump(3, '  return 17')
    command('indent')
    page.keyboard.press('End')
    page.keyboard.insert_text('0')
    document(FINAL)
    tab(OTHER)
    command('undo')
    expect(active).to_have_text(re.compile('^row 98$'))
    expect(tools['undo']).to_be_disabled()
    tab(FILE)
    document(FINAL)
    expect(tools['redo']).to_be_disabled()
    tab(OTHER)
    command('redo')
    expect(active).to_have_text(re.compile('^  row 98$'))
    command('undo')
    page.once('dialog', lambda dialog: dialog.accept())
    activate(button('delete'))
    expect(button('undoDeletion')).to_be_visible()
    readonly()
    activate(button('undoDeletion'))
    tab(FILE)
    activate(button('editPreview'))
    expect(card.locator('.cm-deletedChunk:visible')).to_contain_text('return 17')
    expect(card.locator('.cm-merge-b .cm-changedLine:visible')).to_contain_text('return 170')
    readonly()
    capture(card.locator('.cm-merge-b:visible'), 'diff')
    activate(button('editBack'))
    document(FINAL)
    command('undo')
    document(INDENTED)
    command('redo')
    document(FINAL)
    card.get_by_label(m['commitMessage'], exact=True).fill('Adjust price')
    card.get_by_role('textbox', name=m['editNewBranch']).fill(BRANCH)
    assert not writes, writes

    # Hold the single real POST until the busy state is observable, then let Jewel handle it.
    url = source + 'commit'
    pending = []
    page.route(url, lambda route: pending.append(route), times=1)
    with page.expect_request(url) as request:
        activate(button('createBranchAndCommit'))
    expect(field).to_have_attribute('contenteditable', 'false')
    for control in tools.values():
        expect(control).to_be_disabled()
    assert request.value.post_data_json['changes'] == [dict(path=FILE, content=FINAL)]
    with page.expect_response(url) as posted:
        pending.pop().continue_()
    assert posted.value.status == 201
    receipt = posted.value.json()
    commit = receipt['commit_id']
    assert receipt['previous_head'] == head and receipt['branch'] == BRANCH
    expect(card.get_by_role('status')).to_contain_text(commit[:8])
    readonly()
    page.reload()
    page.get_by_label(m['currentBranch'], exact=True).select_option(BRANCH)
    with page.expect_response(source + 'blob?*') as readback:
        page.get_by_text(FILE, exact=True).tap()
    blob = readback.value.json()
    assert blob['ref'] == commit and blob['path'] == FILE and blob['content'] == FINAL
    expect(card).to_contain_text('return 170')
    readonly()
    capture(card, 'saved')
    refs = git('for-each-ref', '--format=%(refname:short) %(objectname)', 'refs/heads').decode().splitlines()
    assert dict(row.split() for row in refs) == {'main': head, BRANCH: commit}
    assert git('rev-list', '--parents', '-1', commit).decode().split() == [commit, head]
    assert git('diff-tree', '--no-commit-id', '--name-only', '-r', head, commit).splitlines() == [FILE.encode()]
    assert git('ls-tree', commit, FILE).startswith(b'100755 blob ')
    assert git('cat-file', 'blob', commit + ':' + FILE) == FINAL.encode()
    assert writes == [('POST', url)] and not errors, (writes, errors)
    print('Independent tabs, read-only states, mobile diff, one POST, reload, Git parent, file mode and CRLF OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block', has_touch=True)
            exercise(page, directory, admin, password)
        finally:
            browser.close()
