# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise locale changes against a disposable Jewel instance and Chromium."""
import json
import runpy
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
messages = {lang: json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
            for lang in ('en', 'zh-TW', 'zh-CN')}


def exercise(page, base, password):
    errors, calls = [], []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.on('request', lambda r: calls.append(r.url) if '/api/v1/' in r.url else None)
    picker = page.locator('select:has(option[value="zh-TW"])')
    page.goto(base)
    page.locator('[autocomplete=current-password]').wait_for()
    picker.select_option('en')
    page.goto(base + '/oauth/github/callback?error=access_denied')
    key = 'authorizationWasCancelledOrExpiredTryAgain'
    expect(page.get_by_text(messages['en'][key], exact=True)).to_be_visible()
    assert page.url == base + '/#/login'
    picker.select_option('zh-TW')
    expect(page.get_by_text(messages['zh-TW'][key], exact=True)).to_be_visible()
    page.locator('[autocomplete=current-password]').fill(password)
    page.get_by_role('button', name=messages['zh-TW']['signIn'], exact=True).click()
    page.locator('aside nav').wait_for(state='attached')

    # Hold a response across the locale change; changing language must not
    # trigger a second operation. The fixture never touches a real proxy.
    pending = []
    host = 'fixture.example'
    route = dict(hostname=host, enabled=True, current=True, active=True, source='none',
                 server_id='fixture', generation='1', port=8080)
    url = base + '/api/v1/proxy'
    page.route(url, lambda r: r.fulfill(json=dict(enabled=True, targets=[], suffixes=[], acme=False, items=[route])))
    page.route(url + '/' + host, lambda r: pending.append(r))
    page.goto(base + '/#/servers/proxy')
    for status in (409, 200):
        action = page.get_by_role('button', name=messages['zh-TW']['disable'], exact=True)
        with page.expect_request(url + '/' + host):
            action.click()
        picker.select_option('en')
        pending.pop().fulfill(status=status, json={})
        for lang in messages:
            picker.select_option(lang)
            m = messages[lang]
            text = (m['actionCompleted'].format(host, m['disable']) if status == 200
                    else m['theDomainIsTakenOrDeploymentStatus'])
            expect(page.get_by_text(text, exact=True)).to_be_visible()
        picker.select_option('zh-TW')
        expect(action).to_be_enabled()
    assert calls.count(url + '/' + host) == 2 and calls.count(base + '/api/v1/bootstrap') == 1
    assert not errors, errors
    print('Saved locale on OAuth return, in-flight failure, success and no duplicate mutations OK')


if __name__ == '__main__':
    with fixture['instance']() as (_, _, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            exercise(browser.new_page(), fixture['api'].__globals__['base'], password)
        finally:
            browser.close()
