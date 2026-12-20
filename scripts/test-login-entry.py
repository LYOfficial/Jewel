# SPDX-License-Identifier: GPL-3.0-or-later
"""Check anonymous entry and session restoration in Chrome on a disposable Jewel server."""
import json
import os
import re
import runpy
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
messages = {lang: json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
            for lang in ('en', 'zh-TW', 'zh-CN')}
MARKER = 'fixture-unsaved-token-8352'
BOOTSTRAP = '/api/v1/bootstrap'
LOADING = '[data-session-loading]'
SHELL = 'aside, nav, [role=navigation], #view, .j-new-task'


def capture(page, lang, state):
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (state, lang, page.viewport_size)
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        width = page.viewport_size['width']
        page.screenshot(path=Path(folder) / f'login-entry-{state}-{width}-{lang}.png',
                        mask=[page.locator('input:visible, textarea:visible')])


def check_dialog(page, lang, touch):
    m = messages[lang]
    opener = page.get_by_role('button', name=m['useADeploymentToken'], exact=True)
    dialog = page.locator('dialog[open]')
    field = dialog.locator('input[type=password]')
    close = dialog.get_by_role('button', name=m['close'], exact=True)
    cancel = dialog.get_by_role('button', name=m['cancel'], exact=True)
    save = dialog.get_by_role('button', name=m['saveAndConnect'], exact=True)

    def activate(button):
        if touch:
            button.tap()
        else:
            button.press('Enter')

    def cycle(*buttons):
        # Start and finish on the password input, crossing both dialog boundaries.
        for key, targets in [('Tab', buttons), ('Shift+Tab', reversed(buttons))]:
            for target in (*targets, field):
                page.keyboard.press(key)
                expect(target).to_be_focused()

    # The final empty reopen also verifies disposal after using the close icon.
    for action in ('escape', 'cancel', 'close', 'reopen'):
        activate(opener)
        expect(dialog).to_be_visible()
        assert dialog.evaluate("el => el.matches(':modal') && el.scrollWidth <= el.clientWidth")
        expect(dialog).to_have_accessible_name(m['connectToJewelApi'])
        expect(field).to_have_accessible_name(m['deploymentToken'])
        expect(field).to_be_focused()
        expect(field).to_have_value('')
        expect(save).to_be_disabled()
        if action == 'escape':
            box = close.bounding_box()
            assert box and min(box['width'], box['height']) >= 44, box
            expect(close).to_be_in_viewport(ratio=1)
            capture(page, lang, 'dialog')
            cycle(cancel, close)
        if action != 'reopen':
            field.fill(MARKER)
            expect(save).to_be_enabled()
        if action == 'escape':
            cycle(cancel, save, close)
        if action in ('escape', 'reopen'):
            page.keyboard.press('Escape')
        else:
            activate(cancel if action == 'cancel' else close)
        expect(dialog).to_have_count(0)
        expect(opener).to_be_focused()
        assert page.evaluate('''marker => !localStorage.getItem('jewel_token') &&
            !JSON.stringify([localStorage, sessionStorage]).includes(marker)''', MARKER)


def exercise(page, base, password, lang, touch):
    m = messages[lang]
    url = base + '/#/runs'
    scripts, pending, bootstraps, errors = [], [], [], []
    cold, anonymous, refreshing = True, True, False

    def intercept(route):
        request = route.request
        if not request.url.startswith(base + '/'):
            errors.append('external request')
            return route.abort()
        if (MARKER in request.url or MARKER in str(request.headers) or
                MARKER.encode() in (request.post_data_buffer or b'')):
            errors.append('unsaved token sent')
            return route.abort()
        path = urlsplit(request.url).path
        if path == BOOTSTRAP:
            bootstraps.append(request.method)
            if refreshing:
                return pending.append(route)
        if anonymous and (path == BOOTSTRAP or request.method != 'GET' or 'authorization' in request.headers):
            errors.append('unexpected anonymous request')
            return route.abort()
        if cold and request.resource_type == 'script':
            return scripts.append(route)
        route.continue_()

    page.context.route('**/*', intercept)
    # Playwright can deliver request and DOM events before the route callback.
    # Wait for the handler to retain the actual route before testing either hold.
    page.expose_function('fixtureRouteHeld', lambda kind: bool(scripts if kind == 'script' else pending))
    page.on('pageerror', lambda error: errors.append(type(error).__name__))
    # Observe insertions as well as stable states: a shell flashed and removed
    # during hydration would otherwise escape an assertion on the login page.
    page.add_init_script('''
        window.shellFlashed = false;
        window.shellObserver = new MutationObserver(records => {
            const shell = '%s';
            for (const record of records) for (const node of record.addedNodes) {
                if (node.nodeType === 1 && (node.matches(shell) || node.querySelector(shell)))
                    window.shellFlashed = true;
            }
        });
        window.shellObserver.observe(document, {childList: true, subtree: true});
    ''' % SHELL)

    def location():
        expect(page).to_have_url(url)
        expect(page.locator('html')).to_have_attribute('lang', lang)
        assert page.evaluate("localStorage.getItem('jewel_locale')") == lang

    def no_shell():
        location()
        expect(page.locator(SHELL)).to_have_count(0)
        expect(page.get_by_role('button', name=m['newTask'], exact=True)).to_have_count(0)
        assert not page.evaluate('window.shellFlashed')
        assert not errors, errors

    def loading(state):
        expect(page.locator(LOADING)).to_be_visible()
        expect(page.locator('button, form, input, select, a[href]')).to_have_count(0)
        no_shell()
        capture(page, lang, state)

    def workspace():
        nav = page.get_by_role('navigation', name=m['navigation'], exact=True)
        runs = nav.get_by_role('link', name=m['runs'], exact=True)
        expect(runs).to_be_visible()
        expect(runs).to_have_attribute('aria-current', 'page')
        expect(page.locator(LOADING)).to_have_count(0)
        expect(page.locator('[autocomplete=current-password]')).to_have_count(0)
        location()
        assert not errors, errors

    page.goto(url, wait_until='domcontentloaded', timeout=8000)
    page.wait_for_function("() => window.fixtureRouteHeld('script')", timeout=8000)
    assert scripts, 'No external script was intercepted'
    loading('cold')
    cold = False
    for route in scripts:
        route.continue_()
    login = page.locator('[autocomplete=current-password]')
    expect(login).to_be_visible()
    expect(page.locator(LOADING)).to_have_count(0)
    expect(page.get_by_role('heading', name=m['signInToJewel'], exact=True)).to_be_visible()
    expect(page.get_by_role('combobox', name=m['language'], exact=True)).to_have_value(lang)
    no_shell()
    capture(page, lang, 'anonymous')
    check_dialog(page, lang, touch)
    no_shell()
    assert not bootstraps

    login.fill(password)
    page.evaluate('window.shellObserver.disconnect()')
    anonymous = False
    with page.expect_response(base + '/api/v1/auth/login') as signed_in:
        page.get_by_role('button', name=m['signIn'], exact=True).click()
    assert signed_in.value.status == 200
    workspace()
    assert bootstraps == ['GET']

    if lang == 'en' and not touch:
        # Use a disposable local session. Its revocation must be visible on
        # refresh before the operator can connect with the fixture API token.
        assert page.evaluate('''async () => (await fetch('/api/v1/auth/logout', {
            method:'POST', headers:{authorization:'Bearer '+localStorage.jewel_token}
        })).status''') == 204
        bootstraps.clear()
        page.reload()
        expect(login).to_be_visible()
        expect(page.locator('form').get_by_role('alert')).to_have_text(m['signInWithAnAdministratorAccountOr'])
        assert page.url == base + '/#/login' and not page.evaluate('window.shellFlashed')
        assert page.evaluate('!localStorage.getItem("jewel_token")') and bootstraps == ['GET']
        page.get_by_role('button', name=m['useADeploymentToken'], exact=True).click()
        dialog = page.locator('dialog[open]')
        dialog.locator('input').fill('  ' + fixture['STATIC'] + '  ')
        with page.expect_response(base + BOOTSTRAP) as restored:
            dialog.get_by_role('button', name=m['saveAndConnect'], exact=True).click()
        assert restored.value.status == 200 and bootstraps == ['GET', 'GET']
        expect(dialog).to_have_count(0)
        expect(page.locator('aside nav')).to_be_visible()
        assert not errors, errors
        page.goto(url)
        workspace()

    bootstraps.clear()
    refreshing = True
    page.reload()
    page.wait_for_function("() => window.fixtureRouteHeld('bootstrap')", timeout=8000)
    # The head script prefetches before React mounts. Wait until the app has
    # consumed the prefetch, so the assertion also covers hydrated startup.
    assert page.evaluate('''async () => {
        const end = performance.now() + 6000;
        while (Object.hasOwn(window, 'jewelBootstrap')) {
            if (performance.now() >= end) return false;
            await new Promise(requestAnimationFrame);
        }
        return true;
    }''')
    held, = pending
    response = held.fetch(timeout=5000, max_redirects=0)
    try:
        assert response.status == 200
        loading('restoring')
        assert bootstraps == ['GET']
        page.evaluate('window.shellObserver.disconnect()')
        refreshing = False
        held.fulfill(response=response)
    finally:
        response.dispose()
    workspace()
    assert bootstraps == ['GET']


if __name__ == '__main__':
    with fixture['instance'](extra_secrets=(MARKER,)) as (_, _, password), sync_playwright() as playwright:
        base = fixture['api'].__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        browser = playwright.chromium.launch(channel='chrome')
        try:
            for width, height in [(1440, 900), (390, 844), (360, 800)]:
                touch = width < 820
                for lang in messages:
                    state = dict(cookies=[], origins=[dict(origin=base, localStorage=[dict(name='jewel_locale', value=lang)])])
                    with browser.new_context(viewport=dict(width=width, height=height), is_mobile=touch,
                                             has_touch=touch, storage_state=state, service_workers='block') as context:
                        exercise(context.new_page(), base, password, lang, touch)
                    print(f'{lang} {width}x{height}: cold entry, token dialog and single bootstrap on reload OK')
        finally:
            browser.close()
