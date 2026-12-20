# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise invitation-only registration in Chrome and a disposable, already built Jewel."""
import os
import re
import runpy
import secrets
import time
from pathlib import Path
from urllib.parse import urlencode

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
providers = {'github': ('GitHub', 'https://github.com/login/oauth/authorize'),
             'gitee': ('Gitee', 'https://gitee.com/oauth/authorize')}
cases = [('en', 1440, 900, 'github'), ('zh-TW', 390, 844, 'gitee'), ('zh-CN', 360, 800, 'github')]


def exercise(page, admin, password, locale, provider):
    base = api.__globals__['base']
    endpoint = base + '/api/v1/'
    listing, start, finish = (endpoint + 'oauth/' + path for path in ('providers', 'start', 'finish'))
    name, authorize = providers[provider]
    other = 'gitee' if provider == 'github' else 'github'
    m = messages[locale]
    width = page.viewport_size['width']
    errors, writes, lost_tokens = [], [], []
    page.on('pageerror', lambda e: errors.append(e.name))

    def local_only(route):
        if route.request.url.startswith(base + '/'):
            return route.continue_()
        errors.append('unexpected non-Jewel request')
        route.abort('blockedbyclient')

    # Only the one-shot provider navigation below takes precedence. Even a
    # typo in its URL cannot fall through to a real authorization endpoint.
    page.context.route('**/*', local_only)

    def observe(request):
        if request.method == 'POST' and request.url.startswith(endpoint):
            writes.append(request.url[len(endpoint):])

    page.on('request', observe)
    picker = page.locator('select:has(option[value="zh-TW"])')
    form = page.locator('main form')
    alert = form.get_by_role('alert')
    register = page.locator(f'button[data-register={provider}]')
    registrations = page.locator('button[data-register]')
    current = page.locator('[autocomplete=current-password]')
    new = page.locator('[autocomplete=new-password]')
    username = page.locator('[autocomplete=username]')
    login = page.get_by_role('button', name=m['providerLogin'].format(name), exact=True)
    other_login = page.get_by_role('button', name=m['providerLogin'].format(providers[other][0]), exact=True)
    nav = page.locator('aside nav')
    # The shell can mount before the authenticated dashboard has been loaded.
    account_link = page.locator('aside a[href="#/settings"]')

    def press(control):
        expect(control).to_be_enabled()
        control.evaluate("e => e.scrollIntoView({block:'center'})")
        if width < 820:
            assert control.bounding_box()['height'] >= 44
            control.tap()
        else:
            control.focus()
            expect(control).to_be_focused()
            page.keyboard.press('Enter')

    def layout(element, capture=None):
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (locale, width)
        assert element.evaluate('e => e.scrollWidth <= e.clientWidth + 1 && e.getBoundingClientRect().left >= 0 '
                                '&& e.getBoundingClientRect().right <= innerWidth + 1'), (locale, width)
        if capture and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
            # Only clean forms before typing. Mask even the assigned fixture username.
            assert element.locator('input[type=password]').input_value() == ''
            assert not page.evaluate('location.search || sessionStorage.getItem("jewel_oauth_browser")')
            assert not element.evaluate('e => { const token = localStorage.getItem("jewel_token"); '
                                        'return token && e.innerText.includes(token); }')
            Path(folder).mkdir(parents=True, exist_ok=True)
            element.screenshot(path=Path(folder) / f'oauth-invite-{locale}-{width}-{capture}.png',
                               mask=[element.locator('input')])

    def signed_out():
        expect(current).to_be_visible()
        expect(register).to_be_enabled()
        assert page.url == base + '/#/login'
        assert page.evaluate('localStorage.getItem("jewel_token")') is None
        assert page.evaluate('sessionStorage.getItem("jewel_oauth_browser")') is None

    def users():
        return {u['username']: u['id'] for u in api('users', token=admin)['items']}

    def identity(restricted):
        token = page.evaluate('localStorage.getItem("jewel_token")')
        assert token and token != admin
        assert page.evaluate('sessionStorage.getItem("jewel_oauth_browser")') is None
        assert not page.evaluate('values => values.some(v => JSON.stringify([localStorage, sessionStorage]).includes(v))',
                                 [fixture['ACCESS'], fixture['SECRET'], password])
        me = api('auth/me', token=token)['identity']
        assert me['must_change_password'] is restricted and me['is_superadmin'] is False
        assert me['user']['username'] == 'invited-1' and me['user']['kind'] == 'human'
        assert users() == {**before, 'invited-1': me['user']['id']}
        return token

    def oauth(intent, status, *, account=123, handle='writer', lose=False):
        callbacks = []

        def redirect(route):
            assert route.request.is_navigation_request() and route.request.method == 'GET'
            # The shared fixture checks login scopes, callback, state and PKCE.
            params = fixture['authorize'](route.request.url, account=account, login=handle)
            callbacks.append(params)
            route.fulfill(status=302, headers={'location': base + f'/oauth/{provider}/callback?' + urlencode(params)})

        def lost(route):
            response = route.fetch(max_redirects=0, timeout=15000)
            assert response.status == 200
            lost_tokens.append(response.json()['token'])
            route.abort('connectionreset')

        page.route(authorize + '**', redirect, times=1)
        button = register if intent == 'register' else login
        offset = len(writes)
        with page.expect_response(start) as started:
            if lose:
                page.route(finish, lost, times=1)
                with page.expect_request(finish) as sent:
                    press(button)
                expect(page.get_by_text(m['errors']['Failed to fetch'], exact=True)).to_be_visible()
                request = sent.value
                assert api('auth/me', token=lost_tokens[-1])['identity']['must_change_password'] is True
                signed_out()
            else:
                with page.expect_response(finish) as finished:
                    press(button)
                response = finished.value
                assert response.status == status and response.headers['cache-control'] == 'private, no-store'
                request = response.request
                if status != 200:
                    error = response.json()
                    if intent == 'register':
                        assert error['code'] == {403: 'oauth_invitation_required', 409: 'oauth_registration_conflict'}[status]
                    expect(page.get_by_text(m['errors'][error['error']], exact=True)).to_be_visible()
                    signed_out()
                    layout(form)
                elif intent == 'register':
                    expect(new).to_be_visible(timeout=10000)
                else:
                    expect(account_link).to_have_attribute('title', 'invited-1', timeout=10000)
        assert started.value.status == 200
        assert started.value.request.post_data_json == dict(provider=provider, intent=intent)
        assert all('authorization' not in r.headers for r in (started.value.request, request))
        params, = callbacks
        body = request.post_data_json
        assert re.fullmatch(r'[\w-]{43}', body['browser']) and body == dict(**params, browser=body['browser'])
        assert writes[offset:] == ['oauth/start', 'oauth/finish']
        assert not page.evaluate('values => values.some(v => JSON.stringify([location.href, localStorage, sessionStorage]).includes(v))',
                                 [body['browser'], body['state'], body['code']])

    def linked(handle):
        expect(account_link).to_have_attribute('title', 'invited-1')
        page.goto(base + '/#/settings')
        card = page.locator('.j-card').filter(has=page.get_by_role('heading', name=m['linkedAccounts'], exact=True))
        unlink = card.get_by_role('button', name=m['unlink'] + ' ' + name, exact=True)
        expect(unlink).to_be_enabled()
        expect(card).to_contain_text('@' + handle)
        expect(registrations).to_have_count(0)
        layout(card)
        token = identity(False)
        link, = api('external-identities', token=token)['items']
        assert (link['provider'], link['external_id'], link['login']) == (provider, '123', handle)
        assert api('import-authorizations', token=token)['items'] == []
        api('admin/oauth', token=token, status=403)
        return unlink

    def logout():
        token = page.evaluate('localStorage.getItem("jewel_token")')
        with page.expect_response(endpoint + 'auth/logout') as out:
            press(page.get_by_role('button', name=m['signOutOfThisBrowser'], exact=True))
        assert out.value.status == 204
        signed_out()
        api('auth/me', token=token, status=401)

    before = users()
    assert 'invited-1' not in before
    fixture['configure'](other, admin)
    page.goto(base + '/#/login')
    expect(current).to_be_visible()
    picker.select_option(locale)
    expect(other_login).to_be_visible()
    expect(login).to_have_count(0)
    expect(registrations).to_have_count(0)
    assert api('oauth/providers') == dict(items=[other])
    fixture['configure'](provider, admin)
    with page.expect_response(listing) as listed:
        page.reload()
    public = listed.value.json()
    assert sorted(public['items']) == sorted(providers) and public == dict(items=public['items'], registration=[provider])
    expect(registrations).to_have_count(1)
    expect(register).to_be_visible()
    for language, catalog in messages.items():
        picker.select_option(language)
        expect(register).to_have_accessible_name(catalog['providerRegister'].format(name))
        expect(register).to_have_accessible_description(catalog['registrationHelp'])
        expect(page.get_by_text(catalog['registrationHelp'], exact=True)).to_be_visible()
        layout(register)
    picker.select_option(locale)
    expect(login).to_be_enabled()
    expect(other_login).to_be_enabled()
    layout(form, 'entry')

    if locale == 'en':
        # An inconsistent public listing must not manufacture a registration button.
        page.route(listing, lambda r: r.fulfill(json=dict(items=[other], registration=[provider])), times=1)
        page.reload()
        expect(alert).to_have_text(m['couldNotLoadDataTryAgain'])
        expect(registrations).to_have_count(0)
        press(page.get_by_role('button', name=m['refresh'], exact=True))
        expect(register).to_be_enabled()
        current.focus()
        for _ in range(8):
            page.keyboard.press('Tab')
            if register.evaluate('e => e === document.activeElement'):
                break
        expect(register).to_be_focused()

        def excessive_scope(route):
            result = route.fetch(max_redirects=0).json()
            result['url'] += '&scope=repo'
            route.fulfill(json=result)

        page.route(start, excessive_scope, times=1)
        press(register)
        expect(alert).to_have_text(m['authorizationFailed'])
        signed_out()
        assert writes == ['oauth/start']
    elif width == 360:
        pending = []
        page.route(start, lambda r: pending.append(r), times=1)
        with page.expect_request(start):
            press(register)
        for button in (register, login, other_login):
            expect(button).to_be_disabled()
        pending.pop().abort('connectionreset')
        expect(alert).to_have_text(m['errors']['Failed to fetch'])
        signed_out()
        assert writes == ['oauth/start']

    oauth('login', 403)
    assert users() == before
    # Same provider handle and fixture email as the invitee, different numeric ID.
    oauth('register', 403, account=124)
    assert users() == before
    committed = None
    if locale == 'en':
        oauth('register', 200, lose=True)
        committed = users()
        assert set(committed) == {*before, 'invited-1'}
        page.reload()
        signed_out()
        assert writes.count('oauth/finish') == 3
        oauth('register', 403, account=124)
        assert users() == committed
    oauth('register', 200)

    token = identity(True)
    registered = users()
    if committed is not None:
        assert registered == committed and token not in lost_tokens
    for path in ('bootstrap', 'external-identities', 'import-authorizations'):
        assert api(path, token=token, status=403)['code'] == 'password_change_required'
    count = len(writes)
    page.reload()
    expect(new).to_be_visible()
    assert page.url == base + '/#/settings' and identity(True) == token
    expect(nav).to_have_count(0)
    expect(page.get_by_role('heading', name=m['firstSignIn'], exact=True)).to_be_visible()
    expect(username).to_have_value('invited-1')
    assert username.evaluate('e => e.readOnly')
    expect(new).to_have_attribute('minlength', '12')
    layout(form, 'first-sign-in')
    save = page.get_by_role('button', name=m['saveNewCredentials'], exact=True)
    new.fill('x' * 11)
    press(save)
    assert new.evaluate('e => e.validity.tooShort') and len(writes) == count
    new.fill(password)
    with (page.expect_response(endpoint + 'bootstrap') as loaded,
          page.expect_response(endpoint + 'auth/change-password') as changed):
        press(save)
    assert changed.value.status == 200 and loaded.value.status == 200
    assert changed.value.json()['must_change_password'] is False
    assert changed.value.request.post_data_json == dict(username='invited-1', password=password)
    assert writes[count:] == ['auth/change-password']
    for abandoned in lost_tokens:
        api('auth/me', token=abandoned, status=401)
    linked('writer')
    logout()

    oauth('register', 409)
    oauth('login', 200, handle='renamed')
    unlink = linked('renamed')
    page.reload()
    expect(unlink).to_be_enabled()
    if locale == 'en':
        page.once('dialog', lambda d: d.accept())
        with page.expect_response(endpoint + 'external-identities/' + provider + '/unlink') as removed:
            press(unlink)
        assert removed.value.status == 200
        expect(page.get_by_role('button', name=m['link'] + ' ' + name, exact=True)).to_be_enabled()
        assert api('external-identities', token=identity(False))['items'] == []
    logout()
    if locale == 'en':
        oauth('register', 409)
        oauth('login', 403)
    username.fill('invited-1')
    current.fill(password)
    with page.expect_response(endpoint + 'auth/login') as local:
        press(page.get_by_role('button', name=m['signIn'], exact=True))
    assert local.value.status == 200 and writes.count('auth/login') == 1
    expect(account_link).to_have_attribute('title', 'invited-1')
    identity(False)
    assert users() == registered
    assert not errors and not fixture['Provider'].grants
    print(f'{locale} {width}px {name}: invitation, restricted session, password, binding, OAuth and local login OK')


if __name__ == '__main__':
    os.environ['no_proxy'] = os.environ['NO_PROXY'] = '127.0.0.1,localhost'
    with sync_playwright() as playwright:
        # Chrome's implicit loopback bypass keeps Jewel reachable. Block even
        # background DNS and connections that Playwright routing cannot see.
        browser = playwright.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:9',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for locale, width, height, provider in cases:
                password = secrets.token_hex(24)
                toml = f'''[[oauth.invitations]]
provider="{provider}"
external_id="123"
username="invited-1"
expires_at={int(time.time()) + 3600}
'''
                with fixture['instance'](config_text=toml, extra_secrets=(password,)) as (_, admin, _):
                    page = browser.new_page(viewport=dict(width=width, height=height), has_touch=width < 820,
                                            service_workers='block')
                    try:
                        exercise(page, admin, password, locale, provider)
                    finally:
                        page.close()
        finally:
            browser.close()
