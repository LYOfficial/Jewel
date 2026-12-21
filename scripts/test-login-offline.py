# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise connection changes on an already open Jewel login page in Chrome."""
import os
import re
import runpy
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright


entry = runpy.run_path(str(Path(__file__).with_name('test-login-entry.py')))
fixture, messages = entry['fixture'], entry['messages']
BOOTSTRAP = entry['BOOTSTRAP']
LOGIN = '/api/v1/auth/login'
PROVIDERS = '/api/v1/oauth/providers'


def capture(page, panel, lang, state):
    width = page.viewport_size['width']
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (lang, width, state)
    assert panel.evaluate('''el => el.scrollWidth <= el.clientWidth &&
        el.getBoundingClientRect().left >= 0 && el.getBoundingClientRect().right <= innerWidth'''), (lang, width, state)
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        assert page.evaluate('''() => [...document.querySelectorAll('input')].every(el =>
            !el.value.trim() || !document.body.innerText.includes(el.value.trim()))''')
        page.screenshot(path=Path(folder) / f'login-offline-{state}-{width}-{lang}.png',
                        full_page=state == 'form', mask=[page.locator('input:visible, textarea:visible')])


def request_submit(form):
    # Bypass the disabled submit button. Verify that native validation did not
    # silently skip the submit event and that the app prevented navigation.
    assert form.evaluate('''el => {
        let submit;
        el.addEventListener('submit', event => { submit = event; }, {once: true});
        el.requestSubmit();
        return submit?.defaultPrevented;
    }''')


def exercise(page, base, password, lang, touch, *, use_token=False):
    m = messages[lang]
    url = base + '/#/runs'
    errors, attempts = [], []
    ready = manual = False

    def intercept(route):
        request = route.request
        if not request.url.startswith(base + '/'):
            errors.append('external request')
            return route.abort()
        if request.method == 'GET' and request.url == base + PROVIDERS:
            return route.fulfill(json={'items': ['github'], 'registration': ['github']})
        if not manual and (request.method != 'GET' or 'authorization' in request.headers):
            errors.append('unexpected anonymous request')
            return route.abort()
        route.continue_()

    def observe(request):
        # Count attempts, including requests that fail before a response while offline.
        path = urlsplit(request.url).path
        if path in (LOGIN, BOOTSTRAP, '/api/v1/oauth/start'):
            attempts.append((request.method, path))
        if not manual and path.startswith('/api/') and (ready or path != PROVIDERS):
            errors.append('unexpected API request before manual sign-in')

    page.context.route('**/*', intercept)
    page.context.on('request', observe)
    page.on('pageerror', lambda error: errors.append(type(error).__name__))
    page.goto(url)
    picker = page.get_by_role('combobox', name=m['language'], exact=True)
    username = page.locator('[autocomplete=username]')
    current = page.locator('[autocomplete=current-password]')
    form = page.locator('form').filter(has=current)
    dialog = page.locator('dialog[open]')
    field = dialog.locator('input[type=password]')
    token = '  ' + fixture['STATIC'] + '  '

    def button(panel, name):
        return panel.get_by_role('button', name=name, exact=True)

    sign_in = button(form, m['signIn'])
    opener = button(form, m['useADeploymentToken'])
    github = button(form, m['providerLogin'].format('GitHub'))
    register = button(form, m['providerRegister'].format('GitHub'))
    cancel = button(dialog, m['cancel'])
    close = button(dialog, m['close'])
    save = button(dialog, m['saveAndConnect'])

    def activate(control):
        if touch:
            control.tap()
        else:
            control.press('Enter')

    def anonymous():
        expect(page).to_have_url(url)
        expect(page.locator('html')).to_have_attribute('lang', lang)
        expect(username).to_have_value('offline-user')
        assert current.evaluate('(el, value) => el.value === value', password)
        assert page.evaluate('''() => !localStorage.getItem('jewel_token') &&
            !sessionStorage.getItem('jewel_oauth_browser') &&
            window.beforeOffline === JSON.stringify([localStorage, sessionStorage])''')
        expect(page.locator('aside nav, [data-session-loading]')).to_have_count(0)
        assert not errors and not attempts, (errors, attempts)

    def controls(offline):
        for control in (sign_in, opener, github, register):
            expect(control).to_be_visible()
            if offline:
                expect(control).to_be_disabled()
            else:
                expect(control).to_be_enabled()

    def notice(panel):
        status = panel.locator('[data-login-offline]')
        expect(status).to_be_visible()
        expect(status).to_have_attribute('role', 'status')
        expect(status).to_have_text(m['loginOffline'])
        return status

    def reconnect(button, *, move_to=None):
        expect(button).to_be_focused()
        page.context.set_offline(True)
        status = notice(form)
        controls(True)
        expect(status).to_be_focused()
        expect(status).to_be_in_viewport()
        if move_to is not None:
            move_to.focus()
            expect(move_to).to_be_focused()
        anonymous()
        page.context.set_offline(False)
        expect(status).to_be_hidden()
        controls(False)
        expect(button if move_to is None else move_to).to_be_focused()
        expect(button if move_to is None else move_to).to_be_in_viewport()
        anonymous()

    controls(False)
    if touch:
        for control in (picker, username, current, sign_in, github, register, opener):
            expect(control).to_be_visible()
            assert control.evaluate('''el => {
                const r = el.getBoundingClientRect();
                return Math.min(r.width, r.height) >= 44 && r.left >= 0 && r.right <= innerWidth;
            }''')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        picker.focus()
        page.keyboard.press('Tab')
        expect(username).to_be_focused()
        page.keyboard.press('Tab')
        expect(current).to_be_focused()
    ready = True
    expect(page.locator('[data-login-offline]')).to_be_hidden()
    page.evaluate('window.beforeOffline = JSON.stringify([localStorage, sessionStorage])')
    username.fill('offline-user')
    current.fill(password)
    page.context.set_offline(True)
    notice(form)
    controls(True)
    expect(current).to_be_focused()
    request_submit(form)
    for control in (opener, github, register):
        control.evaluate('el => el.click()')
    expect(dialog).to_have_count(0)
    anonymous()
    capture(page, form, lang, 'form')
    page.context.set_offline(False)
    expect(form.locator('[data-login-offline]')).to_be_hidden()
    controls(False)
    expect(current).to_be_focused()
    anonymous()

    if not use_token:
        # Continue from the password field using each restored Tab stop.
        for control in (sign_in, github, register, opener):
            page.keyboard.press('Tab')
            reconnect(control)
        for target in (username, picker):
            sign_in.focus()
            reconnect(sign_in, move_to=target)

    # First dismiss while disconnected, then recover with the modal still open.
    for dismiss in (True, False):
        activate(opener)
        expect(field).to_be_focused()
        expect(field).to_have_value('')
        expect(save).to_be_disabled()
        field.fill(token)
        expect(save).to_be_enabled()
        if dismiss:
            # A focused save button becomes disabled as the connection drops.
            save.focus()
            expect(save).to_be_focused()
        page.context.set_offline(True)
        notice(dialog)
        expect(field).to_be_focused()
        expect(save).to_be_disabled()
        expect(cancel).to_be_enabled()
        expect(close).to_be_enabled()
        request_submit(dialog.locator('form'))
        assert field.evaluate('(el, value) => el.value === value', token)
        anonymous()
        if dismiss:
            capture(page, dialog, lang, 'dialog')
            for target in (cancel, close, field):
                page.keyboard.press('Tab')
                expect(target).to_be_focused()
            if touch:
                cancel.tap()
            else:
                page.keyboard.press('Escape')
            expect(dialog).to_have_count(0)
            notice(form)
            controls(True)
            expect(current).to_be_focused()
            anonymous()
        page.context.set_offline(False)
        expect(page.locator('[data-login-offline]:visible')).to_have_count(0)
        if dismiss:
            controls(False)
            expect(current).to_be_focused()
        else:
            expect(field).to_be_focused()
            assert field.evaluate('(el, value) => el.value === value', token)
            expect(save).to_be_enabled()
        anonymous()

    if not use_token:
        activate(close)
        expect(dialog).to_have_count(0)
        expect(opener).to_be_focused()
        controls(False)
        anonymous()
        username.fill('admin')
    manual = True
    with page.expect_response(base + BOOTSTRAP) as loaded:
        if use_token:
            activate(save)
        else:
            with page.expect_response(base + LOGIN) as login:
                activate(sign_in)
            assert login.value.status == 200
    assert loaded.value.status == 200
    nav = page.get_by_role('navigation', name=m['navigation'], exact=True)
    runs = nav.get_by_role('link', name=m['runs'], exact=True)
    expect(runs).to_be_visible()
    expect(runs).to_have_attribute('aria-current', 'page')
    expect(page).to_have_url(url)
    expect(dialog).to_have_count(0)
    expect(current).to_have_count(0)
    if use_token:
        assert page.evaluate('value => localStorage.jewel_token === value', fixture['STATIC'])
    else:
        assert page.evaluate('!!localStorage.jewel_token')
    assert attempts == ([] if use_token else [('POST', LOGIN)]) + [('GET', BOOTSTRAP)], attempts
    assert not errors, errors


if __name__ == '__main__':
    with fixture['instance']() as (_, _, password), sync_playwright() as playwright:
        base = fixture['api'].__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        browser = playwright.chromium.launch(channel='chrome')
        try:
            cases = [(lang, w, h, False) for w, h in [(1440, 900), (390, 844)] for lang in messages]
            for lang, width, height, use_token in [*cases, ('en', 1440, 900, True)]:
                touch = width == 390
                state = dict(cookies=[], origins=[dict(origin=base, localStorage=[dict(name='jewel_locale', value=lang)])])
                with browser.new_context(viewport=dict(width=width, height=height), is_mobile=touch,
                                         has_touch=touch, storage_state=state, service_workers='block') as context:
                    exercise(context.new_page(), base, password, lang, touch, use_token=use_token)
                method = 'token' if use_token else 'password'
                if not use_token:
                    print(f'{lang} {width}x{height}: four login buttons restored, input and language focus preserved OK')
                print(f'{lang} {width}x{height}: offline form and dialog, manual {method} and single bootstrap OK')
        finally:
            browser.close()
