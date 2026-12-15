# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise locale changes against a disposable Jewel instance and Chromium."""
import json
import runpy
import sqlite3
from contextlib import closing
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
    picker.select_option('zh-CN')
    m = messages['zh-CN']
    page.goto(base + '/#/servers')
    page.get_by_role('button', name=m['addServer'], exact=True).click()
    dialog = page.get_by_role('dialog')
    dialog.locator('select:has(option[value="private_key"])').select_option('private_key')
    select = dialog.get_by_label(m['selectPersonalKey'])
    expect(select).to_be_visible()
    dialog.get_by_role('button', name=m['addPersonalKey']).click()
    dialog.get_by_label(m['addPersonalKey'], exact=True).select_option('generate')
    dialog.get_by_label(m['privateKeyTitle']).fill('fixture')
    with page.expect_response(base + '/api/v1/ssh-keys') as response:
        dialog.get_by_role('button', name=m['savePersonalKey']).click()
    key = response.value.json()
    assert response.value.status == 201 and key['public_key'].startswith('ssh-ed25519 ')
    assert set(key) == {'id', 'title', 'fingerprint', 'public_key', 'created_at'}
    expect(select).to_have_value(key['id'])
    assert base + '/api/v1/servers/identity' not in calls
    dialog.get_by_role('button', name=m['close'], exact=True).click()
    page.goto(base + '/#/settings')
    vault = page.locator('section').filter(has_text=m['personalKeyVault']).filter(has_text='fixture')
    expect(vault.get_by_text(key['fingerprint'], exact=True)).to_be_visible()
    page.once('dialog', lambda d: d.accept())
    vault.get_by_role('button', name=m['remove']).click()
    expect(vault).to_have_count(0)
    assert not errors, errors
    print('Immediate private key selector, generation, selection and personal vault removal OK')


def check_legacy_job(page, directory, admin):
    api = fixture['api']
    api('repositories', dict(owner='admin', name='jobs'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='jobs', title='Recovery'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state,created_at) "
                   "VALUES('legacy',?,'CI','check','presubmit','running',datetime('now','-2 hours'))", (run,))
    page.set_viewport_size(dict(width=375, height=812))
    page.goto(api.__globals__['base'] + '/#/run/' + run)
    page.reload()
    for lang, m in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_text(m['errors']['job has no commands'], exact=True)).to_be_visible(timeout=12000)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    assert api('jobs/legacy', token=admin)['state'] == 'failed'
    print('Scheduler retired legacy job; mobile recovery diagnostics in all three languages OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page()
            exercise(page, fixture['api'].__globals__['base'], password)
            check_legacy_job(page, directory, admin)
        finally:
            browser.close()
