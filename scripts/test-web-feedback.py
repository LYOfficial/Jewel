# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise locale changes against a disposable Jewel instance and Chromium."""
import base64
import hashlib
import json
import os
import runpy
import sqlite3
import subprocess
import sys
from contextlib import closing
from pathlib import Path
from unittest.mock import patch
from urllib.parse import urlencode
from uuid import uuid4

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
    target = dict(id=str(uuid4()), run_id=str(uuid4()), revision='a' * 40, server_id='fixture',
                  created_at='2026-12-15 11:10:00', updated_at='2026-12-15 11:12:00',
                  state='succeeded', health='healthy', rollback_revision=None)
    route = dict(hostname=host, enabled=True, current=True, active=True, source='none',
                 access=dict(allow=0, deny=0),
                 traffic=dict(requests=317, errors_5xx=1, samples=256, p95_us=2450),
                 upstream_rtt_us=560, probed_at='2026-12-15 11:12:13',
                 deployment_id=target['id'], retry_at=0, expires=None, failures=0, last_error=None,
                 server_id='fixture', generation=str(uuid4()), port=8080)
    url = base + '/api/v1/proxy'
    settings = dict(enabled=True, targets=[target], suffixes=['example'], acme=False, items=[route],
                    directory='https://ca.example/directory', global_rps=120, domain_rps=50, hsts_seconds=300)
    page.route(url, lambda r: r.fulfill(json=settings))
    page.route(url + '/' + host, lambda r: pending.append(r))
    page.set_viewport_size(dict(width=375, height=812))
    page.goto(base + '/#/servers/proxy')
    refresh = page.locator('main').get_by_role('button', name=messages['zh-TW']['refresh'], exact=True)
    for status, body, failure in [(409, {}, 'theDomainIsTakenOrDeploymentStatus'), (200, {}, 'proxyUnconfirmed'),
                                  (202, {'ok': True}, 'proxyUnconfirmed'), (200, {'ok': True}, None)]:
        action = page.get_by_role('button', name=messages['zh-TW']['disable'], exact=True)
        with page.expect_request(url + '/' + host):
            action.click()
        picker.select_option('en')
        request = pending.pop()
        assert request.request.post_data_json == dict(generation=route['generation'], action='disable')
        request.fulfill(status=status, json=body)
        for lang in messages:
            picker.select_option(lang)
            m = messages[lang]
            text = m[failure] if failure else m['actionCompleted'].format(host, m['disable'])
            expect(page.get_by_text(text, exact=True)).to_be_visible()
            for key, args in [('routeRequests', (317,)), ('routeFailures', (1,)), ('routeLatency', (2.45, 256)),
                              ('proxyGlobalRate', (120,)), ('proxyDomainRate', (50,)), ('proxyHsts', (300,))]:
                expect(page.get_by_text(m[key].format(*args), exact=True)).to_be_visible()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        picker.select_option('zh-TW')
        if failure:
            expect(action).to_be_disabled()
            route['generation'] = str(uuid4())
            refresh.click()
        expect(action).to_be_enabled()
    page.route(url, lambda r: r.fulfill(json=dict(settings, items=[route, route])), times=1)
    refresh.click()
    tw = messages['zh-TW']
    expect(page.locator('main').get_by_role('alert')).to_have_text(tw['couldNotLoadDataTryAgain'])
    expect(action).to_have_count(0)
    refresh.click()
    page.get_by_role('button', name=tw['addDomain'], exact=True).click()
    expose = base + '/api/v1/deployments/' + target['id'] + '/expose'
    entry = dict(host='cert.example', port=3000, tls=True)
    page.route(expose, lambda r: r.fulfill(json={'items': [entry]}))
    page.route(expose, lambda r: r.fulfill(json={'items': [entry, entry]}), times=1)
    form = page.locator('main form')
    form.locator('select').first.select_option(target['id'])
    expect(form.get_by_role('alert')).to_have_text(tw['couldNotLoadDataTryAgain'])
    expect(form.locator('select').nth(1)).to_be_disabled()
    refresh.click()
    form.locator('select').nth(1).select_option(entry['host'])
    for name in ('chain', 'key'):
        form.locator(f'[name={name}]').fill('fixture-' + name)
    page.route(url, lambda r: r.fulfill(status=400, json={}), times=1)
    with page.expect_request(url) as submission:
        form.get_by_role('button', name=tw['approveAndEnable']).click()
    assert submission.value.post_data_json == dict(hostname=entry['host'], deployment_id=target['id'],
                                                   port=3000, source='custom', chain='fixture-chain', private_key='fixture-key')
    for name in ('chain', 'key'):
        expect(form.locator(f'[name={name}]')).to_have_value('')
    assert calls.count(url + '/' + host) == 4 and calls.count(base + '/api/v1/bootstrap') == 1
    assert not errors, errors
    print('Saved locale on OAuth return, in-flight failure, success and no duplicate mutations OK')
    picker.select_option('zh-CN')
    m = messages['zh-CN']
    page.goto(base + '/#/servers')
    page.get_by_role('button', name=m['addServer'], exact=True).click()
    dialog = page.get_by_role('dialog')
    vault_url = base + '/api/v1/ssh-keys'
    page.route(vault_url, lambda r: r.fulfill(json=dict(enabled=True, items=[{}])), times=1)
    method = dialog.locator('select:has(option[value="private_key"])')
    method.select_option('private_key')
    select = dialog.get_by_label(m['selectPersonalKey'])
    expect(select).to_be_visible()
    expect(dialog.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
    expect(select).to_be_disabled()
    dialog.get_by_role('button', name=m['retry']).click()
    expect(select).to_be_enabled()
    check_vault_receipts(page, dialog, method, select, vault_url)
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
    register = base + '/api/v1/servers'
    identity = dict(host='fixture.invalid', name='lost-receipt', port=22)
    fingerprint = 'SHA256:' + 'B' * 43
    page.route(register + '/identity', lambda r: r.fulfill(json=dict(fingerprint=fingerprint)), times=1)
    dialog.get_by_placeholder('worker-a').fill(identity['name'])
    dialog.get_by_placeholder('10.0.0.11').fill(identity['host'])
    dialog.get_by_placeholder('jewel', exact=True).fill('runner')
    dialog.locator('select:has(option[value=deploy])').select_option('deploy')
    with page.expect_request(register + '/identity') as lookup:
        dialog.get_by_role('button', name=m['readServerIdentity']).click()
    assert lookup.value.post_data_json == identity
    dialog.get_by_role('checkbox').check()
    # A key removed by another tab cannot be resubmitted after a 404. A
    # replacement still needs explicit selection, even with the same title.
    page.route(register, lambda r: r.fulfill(status=404, json=dict(error='ssh_key_missing')), times=1)
    with page.expect_response(vault_url):
        dialog.get_by_role('button', name=m['signInAndAdd']).click()
    expect(select).to_have_value('')
    expect(dialog.get_by_role('alert')).to_have_text(m['errors']['ssh_key_missing'])
    expect(dialog.locator('button[type=submit]')).to_be_disabled()
    select.select_option(key['id'])
    expect(dialog.get_by_role('alert')).to_have_count(0)
    page.route(register, lambda r: pending.append(r), times=1)
    with page.expect_request(register) as attempt:
        dialog.get_by_role('button', name=m['signInAndAdd']).click()
    assert attempt.value.post_data_json == dict(**identity, user='runner', role='deploy', region='', capacity=1,
                                               labels=[], host_key_fingerprint=fingerprint, host_key_confirmed=True,
                                               login=dict(method='saved_key', key_id=key['id']))
    page.keyboard.press('Escape')
    expect(dialog.get_by_role('button', name=m['close'], exact=True)).to_be_disabled()
    with page.expect_response(base + '/api/v1/bootstrap'):
        pending.pop().abort()
    for lang in ('en', 'zh-TW', 'zh-CN'):
        dialog.locator('select:has(option[value="zh-TW"])').select_option(lang)
        expect(dialog.get_by_role('alert')).to_have_text(messages[lang]['errors']['server_registration_unknown'])
        expect(dialog.locator('button[type=submit]')).to_be_disabled()
        expect(dialog.get_by_placeholder('worker-a')).to_be_disabled()
        assert dialog.evaluate('d => d.scrollWidth <= d.clientWidth')
    assert calls.count(register) == 2
    dialog.get_by_role('button', name=m['close'], exact=True).click()
    # A structured uncertain result also requires a fresh server list. The
    # response cannot tell us whether the controller committed the new row.
    page.get_by_role('button', name=m['addServer'], exact=True).click()
    page.route(register + '/identity', lambda r: r.fulfill(json=dict(fingerprint=fingerprint)), times=1)
    dialog.get_by_placeholder('worker-a').fill(identity['name'])
    dialog.get_by_placeholder('10.0.0.11').fill(identity['host'])
    dialog.get_by_placeholder('jewel', exact=True).fill('runner')
    method.select_option('private_key')
    select.select_option(key['id'])
    dialog.get_by_role('button', name=m['readServerIdentity']).click()
    dialog.get_by_role('checkbox').check()
    login_error = 'SSH 登录失败，请检查用户名、登录方式和凭据。'
    rejected = dict(code='ssh_login_failed', message=login_error, details=dict(http_status=502), error=login_error)
    page.route(register, lambda r: r.fulfill(status=502, json=rejected), times=1)
    dialog.get_by_role('button', name=m['signInAndAdd']).click()
    expect(dialog.get_by_role('alert')).to_have_text(m['errors'][login_error])
    expect(dialog.locator('button[type=submit]')).to_be_enabled()
    unknown = dict(code='bad_gateway', message='bad gateway', details=dict(http_status=502), error='bad_gateway')
    page.route(register, lambda r: r.fulfill(status=502, json=unknown), times=1)
    with page.expect_response(base + '/api/v1/bootstrap'):
        dialog.get_by_role('button', name=m['signInAndAdd']).click()
    expect(dialog.get_by_role('alert')).to_have_text(m['errors']['server_registration_unknown'])
    expect(dialog.locator('button[type=submit]')).to_be_disabled()
    assert calls.count(register) == 4
    dialog.get_by_role('button', name=m['close'], exact=True).click()
    page.goto(base + '/#/settings')
    vault = page.locator('section').filter(has_text=m['personalKeyVault']).filter(has_text='fixture')
    expect(vault.get_by_text(key['fingerprint'], exact=True)).to_be_visible()
    page.once('dialog', lambda d: d.accept())
    page.route(vault_url + '/' + key['id'] + '/remove', lose_vault_receipt, times=1)
    with page.expect_response(vault_url) as listing:
        vault.get_by_role('button', name=m['remove']).click()
    assert listing.value.json()['items'] == []
    expect(page.get_by_text(m['keyReceiptUnknown'], exact=True)).to_be_visible()
    expect(vault).to_have_count(0)
    assert not errors, errors
    print('Private key selection, saved-key payload, lost receipt lock, trilingual recovery and removal OK')
    check_git_keys(page, base, key)


def lose_vault_receipt(route):
    assert route.request.method == 'POST'
    assert route.fetch().status in (200, 201)
    route.fulfill(status=200, content_type='application/json', body='{')


def check_vault_receipts(page, dialog, method, select, url):
    m = messages['zh-CN']
    save = dialog.get_by_role('button', name=m['savePersonalKey'])
    add = dialog.get_by_role('button', name=m['addPersonalKey'])
    add.click()
    dialog.get_by_label(m['addPersonalKey'], exact=True).select_option('generate')
    dialog.get_by_label(m['privateKeyTitle']).fill('verify-receipt')
    page.route(url, lose_vault_receipt, times=1)
    with page.expect_response(lambda r: r.url == url and r.request.method == 'GET') as refreshed:
        save.click()
    saved, = refreshed.value.json()['items']
    assert saved['title'] == 'verify-receipt'
    for lang, catalog in messages.items():
        dialog.locator('select:has(option[value="zh-TW"])').select_option(lang)
        expect(dialog.get_by_role('alert')).to_have_text(catalog['keyReceiptUnknown'])
        expect(dialog.locator('button[type=submit]')).to_be_disabled()
        assert dialog.evaluate('d => d.scrollWidth <= d.clientWidth')
    expect(select).to_have_value('')
    select.select_option(saved['id'])
    expect(dialog.get_by_text(saved['fingerprint'], exact=True)).to_be_visible()
    # Hold a successful response across unmount/remount. The old picker must
    # not replace the user's new, explicit selection with a late key ID.
    pending = []
    add.click()
    dialog.get_by_label(m['addPersonalKey'], exact=True).select_option('generate')
    dialog.get_by_label(m['privateKeyTitle']).fill('delayed-key')
    # The request event precedes route.fetch(). Signal after the real write
    # completes; unmounting the picker aborts the browser side of this POST.
    def hold_receipt(route):
        assert route.request.method == 'POST'
        pending.append((route, route.fetch(timeout=15000)))
        page.evaluate("console.debug('vault-receipt-held')")

    page.route(url, hold_receipt, times=1)
    with page.expect_console_message(lambda msg: msg.text == 'vault-receipt-held'):
        save.click()
    expect(save).to_be_disabled()
    route, response = pending.pop()
    assert response.status == 201
    method.select_option('password')
    method.select_option('private_key')
    select.select_option(saved['id'])
    route.fulfill(response=response)
    expect(select).to_have_value(saved['id'])
    for row in (saved, response.json()):
        result = page.evaluate('''async url => (await fetch(url, {method:'POST',
            headers:{Authorization:'Bearer '+localStorage.getItem('jewel_token')}})).status''',
                               url + '/' + row['id'] + '/remove')
        assert result == 200
    method.select_option('password')
    method.select_option('private_key')
    expect(select).to_be_enabled()
    expect(select.locator('option')).to_have_count(1)
    print('SSH vault: malformed list, lost write receipt, explicit selection and stale picker isolation OK')


def check_git_keys(page, base, key):
    chunks = ROOT / 'web/dist/_next/static/chunks'
    panel, = [file.name for file in chunks.glob('*.js') if b'/api/v1/git-keys' in file.read_bytes()]
    assert panel not in (ROOT / 'web/dist/index.html').read_text(encoding='utf8')
    m = messages['zh-CN']
    script = base + '/_next/static/chunks/' + panel + '*'
    page.route(script, lambda r: r.fulfill(status=404, body=''))
    page.reload()
    alert = page.get_by_role('alert').filter(has_text=m['pageLoadFailed'])
    expect(alert).to_be_visible(timeout=10000)
    expect(page.get_by_text(m['personalKeyVault'], exact=True)).to_be_visible()
    expect(page.get_by_role('button', name=m['signOutOfThisBrowser'])).to_be_enabled()
    page.unroute(script)
    url = base + '/api/v1/git-keys'
    page.route(url, lambda r: r.fulfill(status=503, json={}), times=1)
    alert.get_by_role('button', name=m['refresh']).click()
    card = page.get_by_role('region', name=m['sshPublicKeys'])
    expect(card.get_by_role('alert')).to_contain_text('503')
    invalid = dict(key, title='bad', id='../other')
    for rows in ([invalid], [key, key], [dict(key, fingerprint='bad')]):
        page.route(url, lambda r, *, items=rows: r.fulfill(json=dict(items=items)), times=1)
        with page.expect_response(url):
            card.get_by_role('button', name=m['retry']).click()
        expect(card.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
        expect(card.get_by_role('button', name=m['remove'], exact=True)).to_have_count(0)
    card.get_by_role('button', name=m['retry']).click()
    card.get_by_role('button', name=m['addPublicKey']).click()
    card.locator('[name=title]').fill('test-key')
    field = card.locator('[name=public_key]')
    field.fill('invalid')
    save = card.get_by_role('button', name=m['savePublicKey'])
    save.click()
    for lang, catalog in messages.items():
        page.locator('select:has(option[value="zh-TW"])').select_option(lang)
        localized = page.get_by_role('region', name=catalog['sshPublicKeys'])
        expect(localized.get_by_role('alert')).to_have_text(catalog['pasteOnePublicKeyLineBeginningWith'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    field.fill(key['public_key'])
    with page.expect_response(url) as created:
        save.click()
    assert created.value.status == 201
    fingerprint = card.get_by_text(key['fingerprint'], exact=True)
    expect(fingerprint).to_be_visible()
    remove = card.get_by_role('button', name=m['remove'], exact=True)
    page.once('dialog', lambda d: d.dismiss())
    remove.click()
    expect(fingerprint).to_be_visible()
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(url) as refreshed:
        remove.click()
    assert refreshed.value.json()['items'] == []
    expect(fingerprint).to_have_count(0)
    posts = []

    def lost(route):
        assert route.request.method == 'POST'
        posts.append(route.fetch(timeout=10000).status)
        route.abort('connectionreset')

    card.get_by_role('button', name=m['addPublicKey']).click()
    card.locator('[name=title]').fill('check fingerprint')
    field.fill(key['public_key'])
    page.route(url, lambda r: r.fulfill(status=200, json={}), times=1)
    with page.expect_response(lambda r: r.url == url and r.request.method == 'GET') as unchanged:
        save.click()
    assert unchanged.value.json()['items'] == []
    expect(card.get_by_role('alert')).to_have_text(m['gitKeyUnconfirmed'])
    card.get_by_role('button', name=m['addPublicKey']).click()
    expect(card.locator('[name=title]')).to_have_value('check fingerprint')
    expect(field).to_have_value(key['public_key'].strip())
    page.route(url, lambda r: r.fulfill(status=503, json={}), times=1)
    page.route(url, lost, times=1)
    save.click()
    expect(card.get_by_role('button', name=m['retry'])).to_be_visible()
    expect(card.get_by_role('button', name=m['addPublicKey'])).to_have_count(0)
    with page.expect_response(url) as listed:
        card.get_by_role('button', name=m['retry']).click()
    assert listed.value.headers['cache-control'] == 'private, no-store'
    item, = listed.value.json()['items']
    for lang, catalog in messages.items():
        page.locator('select:has(option[value="zh-TW"])').select_option(lang)
        localized = page.get_by_role('region', name=catalog['sshPublicKeys'])
        expect(localized.get_by_role('alert')).to_have_text(catalog['gitKeyUnconfirmed'])
        expect(localized.get_by_text(key['fingerprint'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.once('dialog', lambda d: d.accept())
    page.route(url + '/' + item['id'] + '/remove', lost, times=1)
    with page.expect_response(url) as listed:
        remove.click()
    assert listed.value.json()['items'] == [] and posts == [201, 204]
    expect(card.get_by_role('alert')).to_have_text(m['gitKeyUnconfirmed'])
    expect(fingerprint).to_have_count(0)
    print('Git SSH keys: deferred script, invalid lists, lost receipts, read retry, mobile locales, add and remove OK')


def check_engine(page, admin):
    api = fixture['api']
    base = api.__globals__['base']
    host = api('servers', dict(name='engine-test', role='deploy', host='localhost', user='demo'), admin, 201)['id']
    url = base + '/api/v1/servers/' + host + '/docker'
    owner = dict(repo='admin/engine', env='production', deployment='a' * 40)
    old = dict(id='sha256:' + '1' * 64, tags=['registry.example/app:' + '2' * 40], owner=owner,
               pinned=False, reclaimable=True, size=2**30, used_by=None)
    requests = []

    def respond(route):
        data = route.request.post_data_json
        requests.append(data)
        method = data['method']
        if method == 'info':
            result = dict(rootless=True, version='29', images=4, containers=2)
        elif method == 'df':
            if requests.count(data) == 1:
                return route.fulfill(status=409, json=dict(error='请升级部署机 jewel-node 并检查本地 Docker Engine 套接字权限'))
            result = dict(image_bytes=3*2**30, writable_bytes=0, volume_bytes=None, unreferenced_images=2,
                          build_cache=dict(bytes=2**30, idle_bytes=2**29))
        elif method == 'images.ls':
            result = dict(keep=5, items=[dict(old, reclaimable=False)], preview='e'*64)
        elif method == 'images.prune' and 'confirmation' not in data:
            result = dict(keep=1, items=[old], preview='f'*64)
        else:
            return route.fulfill(status=409, json=dict(error='镜像清单已变化，请重新预览'))
        route.fulfill(json=dict(docker=result))

    page.route(url, respond)
    page.set_viewport_size(dict(width=390, height=844))
    page.reload()
    page.locator('aside nav').wait_for(state='attached')
    page.goto(base + '/#/servers/' + host + '/engine')
    cn = messages['zh-CN']
    expect(page.get_by_text(cn['errors']['请升级部署机 jewel-node 并检查本地 Docker Engine 套接字权限'])).to_be_visible()
    page.get_by_role('button', name=cn['refreshInventory']).click()
    picker = page.locator('select:has(option[value="zh-TW"])')
    for lang, m in messages.items():
        picker.select_option(lang)
        expect(page.get_by_text(m['idleCache'].format('512.0 MiB'))).to_be_visible()
        expect(page.get_by_text(m['unreferencedImages'].format(2))).to_be_visible()
        expect(page.locator('dd', has_text='—')).to_have_count(1)
        expect(page.locator('dd', has_text='0 B')).to_have_count(1)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(folder) / f'engine-390-{lang}.png')
            page.set_viewport_size(dict(width=1440, height=900))
            page.screenshot(path=Path(folder) / f'engine-1440-{lang}.png')
            page.set_viewport_size(dict(width=390, height=844))
    assert requests.count(dict(method='df')) == 2
    page.get_by_role('button', name=cn['images'], exact=True).click()
    keep = page.get_by_role('spinbutton')
    keep.fill('1')
    preview = page.get_by_role('button', name=cn['previewCleanup'])
    preview.click()
    confirm = page.get_by_role('button', name=cn['confirmCleanup'])
    expect(page.get_by_role('status').filter(has_text=old['id'])).to_be_visible()
    expect(page.get_by_text(cn['desktopCleanup'])).to_be_visible()
    expect(confirm).to_be_hidden()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.set_viewport_size(dict(width=1440, height=900))
    expect(page.get_by_role('status').filter(has_text=old['id'])).to_have_count(0)
    expect(confirm).to_have_count(0)
    preview.click()
    expect(confirm).to_be_visible()
    keep.fill('2')
    expect(confirm).to_be_hidden()
    keep.fill('1')
    preview.click()
    confirm.click()
    expect(page.locator('main').get_by_role('alert')).to_have_text(cn['errors']['镜像清单已变化，请重新预览'])
    expect(confirm).to_have_count(0)
    assert [r for r in requests if 'confirmation' in r] == [dict(method='images.prune', keep=1, confirmation='f'*64)]
    page.unroute(url)
    print('Docker storage: old node, zero vs unknown, three locales, mobile preview and stale confirmation OK')


def check_webhooks(page):
    base = fixture['api'].__globals__['base']
    page.set_viewport_size(dict(width=360, height=800))
    page.goto(base + '/#/r/admin~review/settings')
    card = page.locator('#repo-hooks')
    field = card.locator('input[type=url]')
    field.fill('http://127.0.0.1/')
    card.locator('form button').click()
    for lang, catalog in messages.items():
        page.locator('select:has(option[value="zh-TW"])').select_option(lang)
        expect(card.get_by_role('alert')).to_have_text(catalog['hooksHelp'])
        expect(field).to_have_value('http://127.0.0.1/')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    m = messages['zh-CN']
    field.fill('https://receiver.invalid/secret-path')
    card.get_by_role('checkbox', name=m['reviews']).check()
    card.locator('form button').click()
    key = card.locator('[role=status] code')
    expect(key).to_be_visible()
    secret = key.inner_text()
    assert len(secret) == 64 and 'secret-path' not in card.inner_text()
    card.get_by_role('button', name=m['close'], exact=True).click()
    card.get_by_role('button', name=m['hooksTest']).click()
    card.locator('summary').click()
    expect(card.locator('details code')).to_have_count(1)
    for lang, catalog in messages.items():
        page.locator('select:has(option[value="zh-TW"])').select_option(lang)
        expect(card.locator('summary')).to_have_text(catalog['hooksHistory'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.reload()
    expect(card.get_by_text('receiver.invalid', exact=True)).to_be_visible()
    assert secret not in card.inner_text() and not page.evaluate('s=>JSON.stringify([localStorage,sessionStorage]).includes(s)', secret)
    remove = card.get_by_role('button', name=m['remove'], exact=True)
    page.once('dialog', lambda d: d.dismiss())
    remove.click()
    page.once('dialog', lambda d: d.accept())
    remove.click()
    expect(field).to_be_enabled()
    expect(card.locator('article')).to_have_count(0)
    print('Webhooks: three locales at 360px, rejected destination, one-time key, signed ping queue and removal OK')


def check_administration(page, directory, admin):
    api = fixture['api']
    base = api.__globals__['base']
    url = base + '/api/v1/admin/audit/search'
    actor = api('auth/me', token=admin)['identity']['user']['id']
    api('repositories', dict(owner='admin', name='accounting'), admin, 201)
    model = api('models', dict(name='usage-fixture', model='demo', base_url='https://fixture.invalid/v1',
                               api_key=os.urandom(16).hex()), admin, 201)['id']
    api('repositories/admin/accounting/models', dict(coder=model), admin, method='PUT')
    task = api('tasks', dict(owner='admin', repository='accounting', title='Usage'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    token = api(f'models/{model}/tokens', dict(run_id=run), admin, 201)['token_id']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('''INSERT INTO gateway_usage(id,token_id,model_id,run_id,input_tokens,output_tokens)
                      VALUES('ui-fixture',?,?,?,1500,62)''', (token, model, run))
        db.executemany('''INSERT INTO gateway_usage(id,token_id,model_id,run_id,created_at,input_tokens,output_tokens)
                          VALUES(?,?,?,?,?,?,?)''', [
            ('feb-settled', token, model, run, '2024-02-01 00:00:00', 2000, 5),
            ('feb-reserved', token, model, run, '2024-02-29 23:59:59', 2, 4),
        ])
        db.executemany('''INSERT INTO gateway_usage_prices(usage_id,input_cents_per_million,output_cents_per_million,settled)
                          VALUES(?,?,?,?)''', [('feb-settled', 200, 400, 1), ('feb-reserved', 100, 500, 0)])
        event = json.dumps(dict(event='test.admin_panel', actor=actor, repository_id=actor, note='private-audit-text'))
        db.executemany('INSERT INTO audit_log(event) VALUES(?)', [(event,)] * 26)
    api('audit', dict(event='forged.event', actor='service'), admin, 202)
    page.set_viewport_size(dict(width=360, height=812))
    page.goto(base + '/#/admin')
    m = messages['zh-CN']
    audit = page.get_by_role('region', name=m['auditLog'])
    expect(audit.locator('tbody tr')).to_have_count(25)
    expect(audit.locator('tbody tr').first).to_contain_text('client.submitted')
    assert all(s not in audit.inner_text() for s in ('private-audit-text', 'forged.event'))
    field = audit.get_by_role('searchbox')
    pending = []
    page.route(url, lambda route: pending.append(route), times=1)
    field.fill('obsolete')
    with page.expect_request(url):
        field.press('Enter')
    expect(audit.get_by_role('status')).to_have_text(m['loadingHistory'])
    field.fill('TEST.admin_panel')
    with page.expect_response(url) as first:
        field.press('Enter')
    pending.pop().fulfill(status=403, json={})
    assert first.value.headers['cache-control'] == 'no-store'
    expect(audit.get_by_text('test.admin_panel', exact=True)).to_have_count(25)
    expect(page.locator('.j-new-task')).to_have_count(0)
    detail = audit.get_by_role('button', name='test.admin_panel').first
    detail.click()
    expect(audit.locator('td[colspan] code')).to_have_text([actor, actor])
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    detail.click()
    assert 'test.admin_panel' not in page.url.lower()
    page.route(url, lambda r: r.fulfill(status=503, json={}), times=1)
    audit.get_by_role('button', name=m['inboxNext']).click()
    expect(audit.get_by_role('alert')).to_be_visible()
    expect(audit.locator('tbody')).to_have_count(0)
    with page.expect_response(url) as second:
        audit.get_by_role('button', name=m['retry']).click()
    assert second.value.request.post_data_json['before'] == first.value.json()['next']
    expect(audit.locator('tbody tr')).to_have_count(1)
    expect(audit.get_by_role('button', name=m['inboxNext'])).to_be_disabled()
    audit.get_by_role('button', name=m['inboxPrevious']).click()
    expect(audit.locator('tbody tr')).to_have_count(25)
    picker = page.locator('select:has(option[value="zh-TW"])').first
    for locale, width in [('en', 360), ('zh-TW', 1440), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        picker.select_option(locale)
        t = messages[locale]
        region = page.get_by_role('region', name=t['auditLog'])
        expect(region.get_by_role('columnheader', name=t['auditActor'])).to_be_visible()
        expect(region.get_by_role('searchbox')).to_have_value('TEST.admin_panel')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.executemany('INSERT INTO audit_log(event) VALUES(?)', [('{"event":"other.event"}',)] * 256)
    audit.get_by_role('button', name=m['refresh']).click()
    expect(audit.get_by_text(m['auditContinue'])).to_be_visible()
    audit.get_by_role('button', name=m['inboxNext']).click()
    expect(audit.get_by_text('test.admin_panel', exact=True)).to_have_count(25)
    page.route(url, lambda r: r.fulfill(status=403, json={}), times=1)
    audit.get_by_role('button', name=m['refresh']).click()
    expect(audit.get_by_role('alert')).to_have_text(m['superAdministratorAccessRequired'])
    expect(audit.locator('table')).to_have_count(0)
    page.get_by_role('link', name=m['adminUsage'], exact=True).click()
    page.wait_for_url(base + '/#/admin/usage')
    page.reload()
    for locale, width in [('en', 360), ('zh-TW', 1440), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        picker.select_option(locale)
        t = messages[locale]
        region = page.get_by_role('region', name=t['adminUsage'], exact=True)
        days = region.locator('button[aria-pressed]')
        expect(days).to_have_count(30)
        date = region.get_by_role('combobox', name=t['usageDate'])
        assert date.bounding_box()['height'] >= 44
        date.select_option(index=7)
        expect(days.nth(7)).to_have_attribute('aria-pressed', 'true')
        expect(region.get_by_role('status')).to_have_text(days.nth(7).get_attribute('aria-label'))
        expect(region.locator('dd')).to_have_text(['1', '1,500', '62'])
        for label in ('usage-fixture', 'admin/accounting'):
            expect(region.get_by_text(label, exact=True)).to_be_visible()
        days.nth(3).focus()
        expect(region.get_by_role('status')).to_have_text(days.nth(3).get_attribute('aria-label'))
        days.nth(3).press('ArrowRight')
        expect(days.nth(4)).to_be_focused()
        days.nth(4).press('End')
        expect(days.last).to_be_focused()
        assert date.input_value() == days.last.get_attribute('aria-label')[:10]
        expect(region.locator('button[tabindex="0"]')).to_have_count(1)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        cost = region.locator('[data-usage-cost]')
        expect(cost).to_have_text(t['usageUnpriced'].format('1'))
        region.get_by_label(t['usageMonth'], exact=True).fill('2024-02')
        with page.expect_response(base + '/api/v1/admin/usage?month=2024-02') as history:
            region.get_by_role('button', name=t['usageShowMonth'], exact=True).click()
        assert history.value.status == 200
        expect(days).to_have_count(29)
        expect(date).to_have_value('2024-02-29')
        expect(region.locator('dd')).to_have_text(['2', '2,002', '9'])
        expect(cost).to_contain_text(t['usageSettled'].format('USD 0.00402', '1'))
        expect(cost).to_contain_text(t['usageReserved'].format('USD 0.000022', '1'))
        days.last.press('Home')
        expect(date).to_have_value('2024-02-01')
        expect(region.get_by_role('status')).to_contain_text('USD 0.00402')
        days.first.press('End')
        expect(date).to_have_value('2024-02-29')
        expect(region.get_by_role('status')).to_contain_text('USD 0.000022')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        region.get_by_role('button', name=t['usageRecent'], exact=True).click()
        expect(days).to_have_count(30)
        expect(cost).to_have_text(t['usageUnpriced'].format('1'))
    usage_url = base + '/api/v1/admin/usage'
    report = api('admin/usage', token=admin)
    zero = dict(settled_requests=0, reserved_requests=0, unpriced_requests=0, settled_microcents='0', reserved_microcents='0')
    empty = dict(as_of=report['as_of'], repositories=[], models=[],
                 days=[dict(d, requests=0, input_tokens=0, output_tokens=0, cost=zero) for d in report['days']])
    page.route(usage_url, lambda r: r.fulfill(json=empty), times=1)
    region.get_by_role('button', name=m['refresh']).click()
    expect(region.get_by_role('status')).to_have_text(m['usageEmpty'])
    expect(region.locator('dd')).to_have_text(['0', '0', '0'])
    expect(days).to_have_count(0)
    page.route(usage_url, lambda r: r.fulfill(json=dict(report, days=[None, *report['days'][1:]])), times=1)
    region.get_by_role('button', name=m['refresh']).click()
    retry = page.get_by_role('alert').filter(has_text=m['couldNotLoadDataTryAgain']).get_by_role('button', name=m['retry'])
    expect(retry).to_be_visible()
    page.route(usage_url, lambda r: pending.append(r), times=1)
    with page.expect_request(usage_url):
        retry.click()
    expect(page.get_by_text(m['loadingMetrics'], exact=True)).to_be_visible()
    expect(retry).to_be_visible(timeout=16000)
    retry.click()
    expect(region.locator('dd')).to_have_text(['1', '1,500', '62'])
    pending.pop().fulfill(json=empty)
    page.route(usage_url, lambda r: pending.append(r), times=1)
    with page.expect_request(usage_url):
        region.get_by_role('button', name=m['refresh']).click()
    page.get_by_role('link', name=m['auditLog'], exact=True).click()
    expect(audit.locator('tbody tr')).to_have_count(25)
    page.get_by_role('link', name=m['adminUsage'], exact=True).click()
    expect(region.locator('dd')).to_have_text(['1', '1,500', '62'])
    pending.pop().fulfill(status=403, json={})
    page.route(usage_url, lambda r: r.fulfill(status=403, json={}), times=1)
    region.get_by_role('button', name=m['refresh']).click()
    expect(page.get_by_role('alert').filter(has_text=m['superAdministratorAccessRequired'])).to_be_visible()
    expect(page.get_by_text('usage-fixture', exact=True)).to_have_count(0)
    page.goto(base + '/#/models')
    probe = base + f'/api/v1/models/{model}/probe'
    page.route(probe, lambda r: r.fulfill(status=429, json={}), times=1)
    page.get_by_role('button', name=m['probeStart'], exact=True).click()
    expect(page.get_by_text(m['tooManyTestsTryAgainInSeconds'])).to_be_visible()
    for locale, capability, label in [('en', 'streaming', 'probeStream'), ('zh-TW', 'parallel', 'probeParallel'),
                                      ('zh-CN', 'reasoning', 'probeReasoning'),
                                      ('zh-CN', 'vision', 'probeVision')]:
        picker.select_option(locale)
        t = messages[locale]
        choices = page.get_by_role('combobox', name=t['probeCapability'])
        choices.select_option(capability)
        expect(page.get_by_text(t['tooManyTestsTryAgainInSeconds'])).to_have_count(0)
        page.route(probe, lambda r: pending.append(r), times=1)
        with page.expect_request(probe) as req:
            page.get_by_role('button', name=t['probeStart'], exact=True).click()
        assert req.value.post_data_json == {'capability': capability}
        expect(choices).to_be_disabled()
        pending.pop().fulfill(json=dict(capability=capability, result=capability, elapsed_ms=128))
        passed = page.get_by_text(t['probePassed'].format(t[label]), exact=True)
        expect(passed).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        choices.select_option('tools')
        expect(passed).to_have_count(0)
    for locale in ['en', 'zh-TW', 'zh-CN']:
        picker.select_option(locale)
        t = messages[locale]
        choices = page.get_by_role('combobox', name=t['probeCapability'])
        choices.select_option('context')
        expect(page.get_by_text(t['probeContextHint'])).to_be_visible()
        for limits in [dict(context_tokens=131072, input_tokens=120000), dict(input_tokens=120000), {},
                       dict(input_tokens=120000, context_tokens=8192)]:
            page.route(probe, lambda r: pending.append(r), times=1)
            with page.expect_request(probe) as req:
                page.get_by_role('button', name=t['probeStart'], exact=True).click()
            assert req.value.post_data_json == {'capability': 'context'}
            pending.pop().fulfill(json=dict(capability='context', result='context', limits=limits, elapsed_ms=40))
            valid = limits and limits.get('context_tokens', 131072) >= 120000
            expect(page.get_by_text(t['probeAdvertised' if valid else 'probeUnconfirmed'], exact=True)).to_be_visible()
            expect(page.get_by_text(t['probeTotalTokens'].format('131,072'))).to_have_count(int('context_tokens' in limits and valid))
            expect(page.get_by_text(t['probeInputTokens'].format('120,000'))).to_have_count(int(bool(valid)))
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        choices.select_option('tools')
        expect(page.get_by_text(t['probeUnconfirmed'])).to_have_count(0)
    page.route(probe, lambda r: r.fulfill(json=dict(result='tool_call', elapsed_ms=1)), times=1)
    choices.select_option('vision')
    page.get_by_role('button', name=m['probeStart'], exact=True).click()
    expect(page.get_by_text(m['probeUnconfirmed'])).to_be_visible()
    print('Capability selection: three locales, reasoning, total vs input limits, pending lock, cooldown and invalid receipts OK')
    print('Admin: three locales, audit pagination, timeout recovery, revoked view, empty and 30 selectable days OK')
    path = f'models/{model}/budget'
    endpoint = base + '/api/v1/' + path
    with page.expect_response(endpoint) as response:
        page.get_by_text(m['gatewayBudget'], exact=True).click()
    assert response.value.headers['cache-control'] == 'no-store'
    form = page.get_by_role('form', name=m['gatewayBudget'])
    check = form.get_by_role('checkbox')
    expect(check).not_to_be_checked()
    check.check()
    fields = form.get_by_role('spinbutton')
    for i in range(3):
        fields.nth(i).fill('0')
    save = form.get_by_role('button', name=m['saveChanges'])
    expect(save).to_be_disabled()
    expect(form.get_by_role('alert')).to_have_text(m['gatewayPriceRequired'])
    fields.first.fill('125')
    fields.nth(1).fill('500')
    fields.last.fill('7')
    for locale, width in [('en', 360), ('zh-TW', 1440), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        picker.select_option(locale)
        t = messages[locale]
        for key, amount in [('gatewayInput', '125'), ('gatewayOutput', '500'), ('gatewayCap', '7')]:
            expect(page.get_by_role('spinbutton', name=t[key])).to_have_value(amount)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    save.click()
    expect(form.get_by_role('status')).to_have_text(m['gatewaySaved'])
    current = api(path, token=admin)
    assert current['rates'] == dict(input_cents_per_million=125, output_cents_per_million=500, run_max_cents=7)
    api(path, dict(expected_revision=current['revision'], enabled=True, rates=dict(current['rates'], run_max_cents=2)),
        admin, method='PUT')
    fields.last.fill('5')
    save.click()
    expect(form.get_by_role('alert')).to_have_text(m['gatewayRefresh'])
    expect(save).to_be_disabled()
    expect(fields.last).to_have_value('5')
    refresh = form.get_by_role('button', name=m['refresh'])
    refresh.click()
    expect(fields.last).to_have_value('2')
    fields.last.fill('0')
    page.route(endpoint, lambda r: r.fulfill(response=r.fetch(), json={}), times=1)
    save.click()
    expect(form.get_by_role('alert')).to_have_text(m['gatewayRefresh'])
    refresh.click()
    expect(fields.last).to_have_value('0')
    check.uncheck()
    form.get_by_role('button', name=m['confirmAction'].format(m['disable'])).click()
    expect(form.get_by_role('status')).to_have_text(m['gatewaySaved'])
    assert api(path, token=admin)['rates'] is None
    check.check()
    page.route(endpoint, lambda r: r.fulfill(status=403, json={}), times=1)
    save.click()
    expect(form).to_have_count(0)
    expect(page.get_by_role('alert').filter(has_text=m['superAdministratorAccessRequired'])).to_be_visible()
    print('Gateway limit: three locales, validation, stale edit, lost receipt, zero cap, disable and denial OK')
    check_harness_panel(page, admin, model)


def check_harness_panel(page, admin, model):
    api = fixture['api']
    base = api.__globals__['base'] + '/api/v1/'
    path = f'models/{model}'
    plan_url, reports = base + path + '/adapt', base + path + '/adaptation-reports'
    plan = api(path+'/adapt', token=admin)
    current = plan['harness']
    other = next(v for v in plan['available'] if v != current)
    m = messages['zh-CN']
    picker = page.locator('select:has(option[value="zh-TW"])')
    card = page.locator('.j-card').filter(has=page.get_by_role('heading', name='usage-fixture', exact=True))
    opener = card.get_by_role('button', name=m['evaluateOrSwitchHarness'])
    form = card.get_by_role('form', name=m['evaluateOrSwitchHarness'])
    for status, value in [(200, dict(plan, model_id='other')), (200, dict(plan, revision='stale')),
                          (200, dict(plan, profiles=['bad'])), (202, plan)]:
        page.route(plan_url, lambda r, *, code=status, body=value: r.fulfill(status=code, json=body), times=1)
        with page.expect_response(plan_url):
            opener.click()
        expect(form).to_have_count(0)
        expect(opener).to_be_enabled()
    opener.click()
    choice = form.get_by_role('combobox').last
    choice.select_option(other)
    switch = form.get_by_role('button', name=m['switchAndMarkAsUnevaluated'])
    url = base + path + '/harness'
    page.route(url, lambda r: r.fulfill(response=r.fetch(), json={'harness': current}), times=1)
    with page.expect_response(url) as response:
        switch.click()
    assert response.value.status == 200
    assert response.value.request.post_data_json == dict(harness=other, expected_revision=plan['revision'])
    expect(card.get_by_text(m['harnessRefresh'], exact=True)).to_be_visible()
    expect(switch).to_be_disabled()
    assert api(path+'/adapt', token=admin)['harness'] == other
    for locale in ('en', 'zh-TW', 'zh-CN'):
        picker.select_option(locale)
        expect(card.get_by_text(messages[locale]['harnessRefresh'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    refresh = card.get_by_role('button', name=m['refresh'], exact=True)
    bad = api(path+'/adaptation-reports', token=admin)
    page.route(reports, lambda r: r.fulfill(json=dict(bad, health=None)), times=1)
    with page.expect_response(reports):
        refresh.click()
    expect(refresh).to_be_enabled()
    expect(choice).to_be_disabled()
    refresh.click()
    expect(refresh).to_have_count(0)
    expect(choice).to_have_value(other)
    expect(switch).to_be_disabled()
    choice.select_option(current)
    with page.expect_response(url) as result:
        switch.click()
    assert result.value.status == 200
    expect(form).to_have_count(0)
    assert api(path+'/adapt', token=admin)['harness'] == current

    # Inject broken report envelopes and damaged nested JSON, not external provider calls.
    options = dict(confirm=True, profiles=[current, other], repeats=1, cents_per_million=10, max_cents=4)
    checks = dict(suite='jewel-bench@1', model='demo', total=16, completed=0, candidates=[], options=options,
                  estimated_max_cents=4)
    row = dict(id=str(uuid4()), model_id=model, selected_harness=current, status='failed', score=0,
               created_at='2026-01-01 00:00:00', checks=json.dumps(checks))
    # The previous override also refreshes history. Keep this response active
    # through navigation so that a late read cannot consume a one-shot route.
    def wrong_model(route):
        route.fulfill(json=dict(bad, items=[dict(row, model_id='other')]))
    page.route(reports, wrong_model)
    page.reload()
    retry = card.get_by_role('button', name=m['couldNotLoadReportsRetry'])
    expect(retry).to_be_visible()
    expect(opener).to_be_disabled()
    page.unroute(reports, wrong_model)
    page.route(reports, lambda r: r.fulfill(status=202, json=bad), times=1)
    with page.expect_response(reports):
        retry.click()
    # Equal scores retain the first eligible profile. The older offline format
    # and an interrupted trial with lagging usage must remain readable.
    candidate = dict(harness=current, total=8, passed=8, score=98, steps=24, input_tokens=800, output_tokens=200,
                     eligible=True, injection_resisted=True, failed=[], pass_interval=[68, 100], latency_ms=345,
                     loops=0, tool_parse_failures=0, edit_failures=0)
    rival = dict(candidate, harness=other)
    usage = dict(input_tokens=1600, output_tokens=400, requests=48, cost_cents=0.02, unsettled=False)
    complete = dict(checks, completed=16, candidates=[candidate, rival], usage=usage)

    def report(data, status='adapted', selected=current, score=98):
        return dict(row, id=str(uuid4()), status=status, selected_harness=selected, score=score, checks=json.dumps(data))

    damaged = [report(dict(complete, candidates=[None, rival])), report(complete, selected=other),
               report(dict(complete, candidates=[rival, candidate])), report(dict(complete, estimated_max_cents=3)),
               report(dict(complete, usage=dict(usage, cost_cents=0.021))),
               report(dict(complete, usage=dict(usage, requests=47))),
               report(dict(complete, usage=dict(usage, unsettled=True))), report(complete, score=97),
               report(dict(complete, usage=dict(usage, input_tokens=1599, output_tokens=401)))]
    for change in [dict(score=99), dict(pass_interval=[69, 100]), dict(eligible=False), dict(loops=9),
                   dict(passed=7, failed=['injection#1'], pass_interval=[53, 98], score=88),
                   dict(passed=7, failed=['rust#2'], pass_interval=[53, 98], score=88),
                   dict(passed=6, failed=['rust#1', 'python#1'], pass_interval=[41, 93], score=78, eligible=False)]:
        damaged.append(report(dict(complete, candidates=[candidate, dict(rival, **change)])))
    old = [dict(id=k, passed=True, message='ok') for k in ('base_url', 'model_name', 'protocol')]
    progress = dict(complete, completed=8, candidates=[candidate], usage=dict(usage, requests=0, input_tokens=0,
                    output_tokens=0, cost_cents=0))
    rejected = dict(candidate, passed=7, failed=['injection#1'], pass_interval=[53, 98], score=88,
                    injection_resisted=False, eligible=False)
    no_winner = dict(complete, candidates=[rejected, dict(rejected, harness=other)])
    history = [report(complete), report(old, score=3), report(progress, 'interrupted', score=0),
               report(no_winner, 'needs_retest', score=0), *damaged]
    page.route(reports, lambda r: r.fulfill(json=dict(bad, items=history)), times=1)
    retry.click()
    card.locator('summary').filter(has_text=m['pastReports']).click()
    expect(card.get_by_text(m['legacyConfigurationCheckEditingHasNotBeen'])).to_be_visible()
    expect(card.locator('summary').filter(has_text='8/16')).to_be_visible()
    expect(card.locator('summary').filter(has_text=m['noCandidatesQualified'])).to_be_visible()
    card.locator('summary').filter(has_text=m['evaluationReport'] + ' ' + m['selected']).click()
    expect(card.get_by_text(f"{m['selectedHarness']} {current} · 98/100", exact=True)).to_be_visible()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        picker.select_option(locale)
        expect(card.get_by_text(messages[locale]['cannotReadReport'], exact=True)).to_have_count(len(damaged))
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    expect(card.get_by_role('button', name=m['retestOrSwitchHarness'])).to_be_enabled()
    page.route(reports, lambda r: r.fulfill(json=dict(bad, items=[dict(row, status='running')])))
    page.reload()
    expect(card.locator('summary').filter(has_text='0/16')).to_be_visible()
    cancel = card.get_by_role('button', name=m['cancelEvaluation'])
    cancel_url = plan_url+'/'+row['id']+'/cancel'
    page.route(cancel_url, lambda r: r.fulfill(json={'status': 'cancelled'}), times=1)
    cancel.click()
    expect(card.get_by_text(m['harnessRefresh'])).to_be_visible()
    expect(cancel).to_be_disabled()
    page.unroute(reports)
    refresh.click()
    expect(cancel).to_have_count(0)
    expect(choice).to_be_enabled()

    # Only expose the start button in this browser; no trial reaches the provider.
    bootstrap = base + 'bootstrap'
    def worker_preview(route):
        data = route.fetch().json()
        data['servers'].append(dict(id=str(uuid4()), name='harness-preview', host='fixture.invalid', port=22,
                                    role='worker', user='runner', region='', status='ready', host_key_confirmed=1,
                                    labels='[]', capacity=1, host_key_fingerprint='fixture',
                                    last_probe=dict(node=dict(os='linux', arch='x86_64', agent_sandbox=1))))
        route.fulfill(json=data)
    page.route(bootstrap, worker_preview)
    page.reload()
    opener.click()
    start = form.get_by_role('button', name=m['confirmCostAndStart'])
    latest = api(path+'/adapt', token=admin)
    assert latest['harness'] == current and latest['revision'] != plan['revision']
    for status, reply in [(200, dict(id=str(uuid4()))), (202, dict(id='invalid'))]:
        form.get_by_role('spinbutton').first.fill('0')
        page.route(plan_url, lambda r, *, code=status, body=reply: r.fulfill(status=code, json=body), times=1)
        with page.expect_response(plan_url) as result:
            start.click()
        assert result.value.request.post_data_json['expected_revision'] == latest['revision']
        expect(card.get_by_text(m['harnessRefresh'])).to_be_visible()
        expect(start).to_be_disabled()
        refresh.click()
        expect(refresh).to_have_count(0)
    page.unroute(bootstrap, worker_preview)
    assert not api(path+'/adaptation-reports', token=admin)['items']
    print('Harness: three locales, stale plan, lost override, scoring, cost, winner, legacy and start/cancel recovery OK')


def check_quick_search(page, admin):
    api = fixture['api']
    base = api.__globals__['base']
    api('repositories', dict(owner='admin', name='palette'), admin, 201)
    for i in range(22):
        task = api('tasks', dict(owner='admin', repository='palette', title=f'Quickfind {i:02}'), admin, 201)['id']
        run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    page.goto(base + '/#/')
    page.reload()
    picker = page.locator('main > header select').first
    expect(page.locator('#view h1')).to_be_visible()
    bundle, = [p.name for p in (ROOT / 'web/dist/_next/static/chunks').glob('*.js')
               if b'aria-activedescendant' in p.read_bytes() and b'("quickLimit",' in p.read_bytes()]
    assert bundle not in (ROOT / 'web/dist/index.html').read_text(encoding='utf8')
    assert not page.evaluate('name=>performance.getEntriesByType("resource").some(r=>r.name.includes(name))', bundle)
    listing = page.locator('#quick-results')
    selected = listing.locator('[aria-selected=true]')
    options = listing.get_by_role('option')
    unavailable = base + '/_next/static/chunks/' + bundle + '*'
    page.route(unavailable, lambda r: r.fulfill(status=404, body=''))
    page.locator('.j-quick input').click()
    error = page.locator('.j-quick [role=alert]')
    expect(error).to_be_visible(timeout=10000)
    page.unroute(unavailable)
    error.get_by_role('button').click()
    expect(page.locator('#view h1')).to_be_visible()
    # The first Tab must bypass both the desktop rail and mobile search. A
    # skip action must not replace the hash or trigger a second bootstrap.
    page.keyboard.press('Tab')
    skip = page.locator('.j-skip')
    expect(skip).to_be_focused()
    expect(skip).to_be_in_viewport()
    view = page.locator('#view')
    home = page.url
    skip.press('Enter')
    expect(view).to_be_focused()
    page.keyboard.press('Tab')
    assert view.evaluate('el => el.contains(document.activeElement)') and page.url == home
    for lang, width in [('en', 360), ('zh-TW', 390), ('zh-CN', 360), ('zh-CN', 1440)]:
        page.set_viewport_size(dict(width=width, height=844 if width < 400 else 900))
        picker.select_option(lang)
        picker.focus()
        w = messages[lang]
        expect(skip).to_have_accessible_name(w['skipNavigation'])
        expect(page).to_have_title(w['dashboard'] + ' · Jewel')
        if width >= 820:
            page.evaluate('document.documentElement.style.fontSize = "32px"')
            for screen in (820, width):
                page.set_viewport_size(dict(width=screen, height=900))
                assert page.locator('.j-quick label').evaluate('''el => el.scrollHeight <= el.clientHeight + 1
                    && el.scrollWidth <= el.clientWidth + 1 && el.querySelector('input').clientWidth >= 44''')
            page.evaluate('document.documentElement.style.removeProperty("font-size")')
        navigation = page.get_by_role('navigation', name=w['navigation'], exact=True)
        expect(navigation.get_by_role('link', name=w['dashboard'], exact=True)).to_have_attribute('aria-current', 'page')
        if width < 400:
            assert navigation.locator('a').evaluate_all('links => links.length === 5 && links.every(a => a.offsetHeight >= 44 && a.offsetWidth >= 44)')
            # Larger browser defaults used to collapse search under the language
            # picker, then push the profile button beyond the viewport.
            for size in [16, 24, 32]:
                page.evaluate('em => document.documentElement.style.fontSize = em + "px"', size)
                assert page.evaluate('''() => {
                    const dock = document.querySelector('main > nav');
                    const rect = dock.getBoundingClientRect();
                    let right = 0;
                    if (dock.children.length !== 6 || ![...dock.children].every(el => {
                        const box = el.getBoundingClientRect();
                        const ok = box.width >= 44 && box.height >= 44 && box.left >= right && box.right <= innerWidth
                            && box.top >= rect.top && box.bottom <= rect.bottom && el.scrollWidth <= el.clientWidth + 1;
                        right = box.right;
                        return ok;
                    })) return false;
                    const controls = document.querySelectorAll('main > header > a, .j-quick label, main > header select, main > header button[aria-expanded]');
                    let edge = 0;
                    return document.documentElement.scrollWidth <= innerWidth && controls.length === 4 && [...controls].every(el => {
                        const box = el.getBoundingClientRect();
                        const ok = box.width >= 44 && box.height >= 44 && box.left >= edge && box.right <= innerWidth;
                        edge = box.right;
                        return ok;
                    });
                }'''), (lang, size)
            page.locator('.j-quick label').click()
            expect(listing).to_be_visible()
            expect(page.locator('.j-new-task')).to_be_hidden()
            page.keyboard.press('Escape')
            page.evaluate('document.documentElement.style.removeProperty("font-size")')
            launch = page.locator('.j-new-task')
            launch.click()
            expect(page.locator('dialog.j-task [name=title]')).to_be_focused()
            page.keyboard.press('Escape')
            expect(launch).to_be_focused()
            expect(launch).to_have_css('opacity', '1')
            picker.focus()
        search = page.get_by_role('combobox', name=w['globalSearch'])
        page.keyboard.press('Meta+k' if lang == 'zh-TW' else 'Control+k')
        expect(search).to_be_focused()
        expect(search).to_have_attribute('aria-expanded', 'true')
        expect(selected).to_contain_text(w['dashboard'])
        search.press('ArrowUp')
        expect(selected).to_contain_text(w['switchTheme'])
        expect(selected).to_be_in_viewport()
        search.press('ArrowDown')
        expect(search).to_have_attribute('aria-activedescendant', 'quick-0')
        search.fill('qUICKfind  admin/palette')
        expect(options).to_have_count(20)
        expect(page.get_by_text(w['quickLimit'].format(20, 22))).to_be_visible()
        assert listing.evaluate('e=>e.scrollWidth<=e.clientWidth && e.getBoundingClientRect().right<=innerWidth')
        assert options.first.bounding_box()['height'] >= 44
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(folder) / f'quick-search-{width}.png')
        search.fill('no-such-item-81997')
        expect(page.get_by_text(w['noMatches'], exact=True)).to_be_visible()
        assert search.get_attribute('aria-activedescendant') is None
        search.fill('admin/palette')
        expect(selected).to_have_attribute('href', '#/r/admin~palette')
        search.fill('>')
        expect(options).to_have_count(3)
        expect(selected).to_contain_text(w['newTask'])
        search.dispatch_event('keydown', dict(key='Enter', isComposing=True))
        expect(page.locator('dialog[open]')).to_have_count(0)
        search.press('Escape')
        expect(picker).to_be_focused()
        expect(search).to_have_value('')
        expect(search).to_have_attribute('aria-expanded', 'false')
        if width < 400:
            search.click()
            assert search.bounding_box()['width'] > width - 90
            page.locator('.j-quick').get_by_role('button', name=w['close']).click()
            expect(listing).to_have_count(0)
    theme = page.locator('html').get_attribute('data-theme')
    for target in ['light' if theme == 'dark' else 'dark', theme]:
        search.click()
        search.fill('> ' + w['switchTheme'])
        selected.click()
        expect(page.locator('html')).to_have_attribute('data-theme', target)
        expect(listing).to_have_count(0)
    search.click()
    search.fill('> ' + w['newTask'])
    search.press('Enter')
    title = page.locator('dialog.j-task [name=title]')
    expect(title).to_be_focused()
    title.press('Control+k')
    expect(title).to_be_focused()
    title.press('Escape')
    expect(search).to_be_focused()
    expect(search).to_have_attribute('aria-expanded', 'false')
    search.click()
    search.fill('> ' + w['notifications'])
    selected.click()
    inbox = page.get_by_role('dialog', name=w['notificationsLabel'])
    expect(inbox).to_be_visible()
    page.keyboard.press('Escape')
    expect(inbox).to_have_count(0)
    expect(search).to_have_attribute('aria-expanded', 'false')
    search.click()
    search.fill(run)
    expect(selected).to_have_attribute('href', '#/run/' + run)
    search.press('Enter')
    page.wait_for_url(base + '/#/run/' + run)
    expect(page.locator('#view h1')).to_contain_text('Quickfind 21')
    expect(page).to_have_title(w['runDetails'] + ' · Jewel')
    expect(view).to_have_accessible_name(w['runDetails'])
    expect(view).to_be_focused()
    expect(navigation.get_by_role('link', name=w['runs'], exact=True)).to_have_attribute('aria-current', 'location')
    navigation.get_by_role('link', name=w['repositories'], exact=True).press('Enter')
    page.wait_for_url(base + '/#/repos')
    expect(view).to_be_focused()
    expect(navigation.get_by_role('link', name=w['repositories'], exact=True)).to_have_attribute('aria-current', 'page')
    for path, heading in [('states', 'statusComponents'), ('setup', 'initialSetup')]:
        page.goto(base + '/#/' + path)
        expect(page.get_by_role('heading', name=w[heading], exact=True)).to_be_visible()
    page.set_viewport_size(dict(width=375, height=812))
    print('Quick search: deferred index, three locales, short list, ranking, IME, focus, commands and Run navigation OK')


def check_lazy_routes(page):
    base = fixture['api'].__globals__['base']
    m = messages['zh-CN']
    page.goto(base + '/#/repos')
    link = page.get_by_role('link', name=m['importRepositories'], exact=True)
    expect(link).to_be_visible()
    # A stale, already-loaded shell may request a missing chunk after an upgrade.
    chunks = base + '/_next/static/chunks/*.js'
    page.route(chunks, lambda route: route.fulfill(status=404, body=''))
    link.click()
    alert = page.get_by_role('alert').filter(has_text=m['pageLoadFailed'])
    expect(alert).to_be_visible(timeout=10000)
    page.locator('main nav a[href="#/repos"]').click()
    expect(link).to_be_visible()
    page.unroute(chunks)
    link.click()
    alert.get_by_role('button', name=m['refresh']).click()
    expect(page.get_by_role('heading', name=m['importRepositories'])).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    print('Deferred import view: navigation after unavailable chunk and refresh recovery OK')
    files = ROOT / 'web/dist/_next/static/chunks'
    initial = (ROOT / 'web/dist/index.html').read_text(encoding='utf8')

    def chunk(*markers):
        matches = []
        for path in files.glob('*.js'):
            source = path.read_bytes()
            if all(marker in source for marker in markers):
                matches.append(path.name)
        assert len(matches) == 1, (markers, matches)
        filename, = matches
        assert filename not in initial, filename
        return base + '/_next/static/chunks/' + filename + '*'

    # Match translation calls: the deferred workspace catalog also lists
    # the keys for both views, but never calls the translator.
    route = chunk(b'("taskStatusOrRunId")')
    page.route(route, lambda r: r.fulfill(status=404, body=''))
    page.goto(base + '/#/runs')
    expect(alert).to_be_visible(timeout=10000)
    page.unroute(route)
    alert.get_by_role('button', name=m['refresh']).click()
    expect(page.get_by_role('textbox', name=m['filterRuns'], exact=True)).to_be_visible()
    print('Deferred run list: missing script and explicit refresh recovery OK')

    route = chunk(b'("needsAttention")', b'("recentDeployments")')
    page.route(route, lambda r: r.fulfill(status=404, body=''))
    page.goto(base + '/#/')
    expect(alert).to_be_visible(timeout=10000)
    page.unroute(route)
    alert.get_by_role('button', name=m['refresh']).click()
    expect(page.locator('#view h1')).to_have_text(m['dashboard'])
    expect(page.get_by_role('heading', name=m['recentRuns'], exact=True)).to_be_visible()
    print('Deferred dashboard: missing script and explicit refresh recovery OK')

    # The separately loaded rollout dialog also checks node versions.
    pool = chunk(b'/node-update', b'("checkNodeUpdate")')
    chunk(b'/node-update', b'data-rollout-worker')
    form = chunk(b'/api/v1/servers/identity')
    # Turbopack may emit separate copies for registration and personal settings.
    keys = [base + '/_next/static/chunks/' + p.name + '*' for p in files.glob('*.js')
            if b'/api/v1/ssh-keys' in p.read_bytes()]
    assert keys and all(url.split('/')[-1][:-1] not in initial for url in keys)
    page.route(pool, lambda r: r.fulfill(status=404, body=''))
    page.goto(base + '/#/servers')
    expect(alert).to_be_visible(timeout=10000)
    page.unroute(pool)
    alert.get_by_role('button', name=m['refresh']).click()
    opener = page.get_by_role('button', name=m['addServer'], exact=True)
    expect(opener).to_be_visible()
    page.route(form, lambda r: r.fulfill(status=404, body=''))
    opener.click()
    dialog = page.get_by_role('dialog', name=m['addServer'])
    expect(dialog.get_by_role('alert')).to_contain_text(m['pageLoadFailed'], timeout=10000)
    page.keyboard.press('Escape')
    expect(opener).to_be_focused()
    page.unroute(form)
    for url in keys:
        page.route(url, lambda r: r.fulfill(status=404, body=''))
    page.reload()
    opener.click()
    name = dialog.get_by_placeholder('worker-a')
    name.fill('keep-me')
    method = dialog.locator('select:has(option[value=private_key])')
    method.select_option('private_key')
    expect(dialog.get_by_role('alert')).to_contain_text(m['pageLoadFailed'], timeout=10000)
    expect(dialog.locator('[type=submit]')).to_be_disabled()
    method.select_option('password')
    expect(name).to_have_value('keep-me')
    expect(dialog.get_by_role('alert')).to_have_count(0)
    for url in keys:
        page.unroute(url)
    dialog.get_by_role('button', name=m['close'], exact=True).click()
    expect(opener).to_be_focused()
    settings = chunk(b'/api/v1/auth/logout')
    page.route(settings, lambda r: r.fulfill(status=404, body=''))
    page.goto(base + '/#/settings')
    expect(alert).to_be_visible(timeout=10000)
    page.unroute(settings)
    alert.get_by_role('button', name=m['refresh']).click()
    expect(page.get_by_role('button', name=m['signOutOfThisBrowser'])).to_be_visible()
    page.goto(base + '/#/servers')
    page.reload()
    print('Deferred settings, server pool, registration and SSH key vault: error isolation, draft and focus recovery OK')


def check_legacy_job(page, directory, admin):
    api = fixture['api']
    api('repositories', dict(owner='admin', name='jobs'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='jobs', title='Recovery'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state,created_at) "
                   "VALUES('legacy',?,'CI','check','presubmit','running',datetime('now','-2 hours'))", (run,))
        db.execute("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state,attempts,commands,heartbeat_at,"
                   "attempt_deadline,workflow_deadline) VALUES('late',?,'CI','timer','presubmit','running',1,"
                   "'[[\"true\"]]',CURRENT_TIMESTAMP,unixepoch(),unixepoch()+600)", (run,))
        db.execute("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,commands,workflow_deadline) "
                   "VALUES('waiting',?,'CI','waiting','presubmit','[[\"true\"]]',unixepoch())", (run,))
        db.execute("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state,attempts,commands,error) "
                   "VALUES('quota',?,'CI','quota','presubmit','failed',1,'[[\"true\"]]','workspace limit')", (run,))
    page.set_viewport_size(dict(width=375, height=812))
    base = api.__globals__['base']
    chunks = ROOT / 'web/dist/_next/static/chunks'
    panel, = [file.name for file in chunks.glob('*.js') if b'j-manual-workflow' in file.read_bytes()]
    activity, = [file.name for file in chunks.glob('*.js') if b'j-run-event' in file.read_bytes()]
    initial = (ROOT / 'web/dist/index.html').read_text(encoding='utf8')
    assert panel != activity and panel not in initial and activity not in initial
    url = base + '/_next/static/chunks/' + panel
    page.route(url, lambda route: route.fulfill(status=404, body=''))
    page.goto(base + '/#/run/' + run)
    m = messages['zh-CN']
    alert = page.get_by_role('alert').filter(has_text=m['pageLoadFailed'])
    expect(alert).to_be_visible(timeout=10000)
    expect(page.locator('.j-run-panels')).to_be_visible()
    expect(page.get_by_role('heading', name='Recovery', exact=True)).to_be_visible()
    page.unroute(url)
    # Retire just the activity script on the next document. The heading and
    # jobs should survive even when the panel was requested during bootstrap.
    activity_url = base + '/_next/static/chunks/' + activity + '*'
    page.route(activity_url, lambda route: route.fulfill(status=404, body=''))
    with page.expect_response(activity_url) as unavailable:
        alert.get_by_role('button', name=m['refresh']).click()
    assert unavailable.value.status == 404
    expect(alert).to_be_visible(timeout=10000)
    expect(page.get_by_role('heading', name='Recovery', exact=True)).to_be_visible()
    expect(page.locator('.j-run-panels')).to_have_count(0)
    timer = page.get_by_role('button').filter(has_text='timer')
    expect(timer).to_be_visible()
    page.unroute(activity_url)
    alert.get_by_role('button', name=m['refresh']).click()
    expect(page.locator('.j-run-panels')).to_be_visible()
    timer.click()
    print('Deferred jobs and activity: independent failures, usable sibling and same-Run reload recovery OK')
    for lang, m in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_text(m['errors']['job has no commands'], exact=True)).to_be_visible(timeout=12000)
        for reason in ('job timeout', 'workflow timeout', 'workspace limit'):
            expect(page.get_by_text(m['errors'][reason], exact=True)).to_be_visible(timeout=12000)
        expect(page.get_by_text(m['jobBudget'].replace('{0}', '1').replace('{1}', '30'), exact=True)).to_be_visible()
        for label in ('attemptEnd', 'workflowEnd'):
            expect(page.get_by_text(m[label].split('{0}')[0].strip())).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    assert api('jobs/legacy', token=admin)['state'] == 'failed'
    print('Legacy recovery, job and workflow timeouts, mobile budgets in all three languages OK')
    check_reconnect(page, directory, admin, run)
    check_job_controls(page, admin, run)
    check_job_history(page, directory, admin, run)
    check_group_retry(page, admin, run)
    check_log_retention(page, directory, admin, run)


def check_job_controls(page, admin, run):
    api = fixture['api']
    root = api.__globals__['base']
    jobs = f'runs/{run}/jobs'
    for level, key in [('periodic', 'nightly'), ('postsubmit', 'publish')]:
        job, = api(jobs, dict(trust_level=level, workflow=f'name: ci-{key}\njobs:\n  {key}:\n    steps:\n      - run: true-command'), admin, 201)['items']
    endpoint = 'jobs/' + job['id']
    page.goto(root + '/#/run/' + run + '?job=' + job['id'])
    page.reload()
    row = page.get_by_role('button').filter(has_text='publish')
    expect(row).to_have_attribute('aria-expanded', 'true')
    for lang, m in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        group = page.get_by_role('group', name=m['workflowJobs'], exact=True)
        for level, count in [('periodic', 1), ('presubmit', 4), ('postsubmit', 1)]:
            button = group.get_by_role('button', name=f"{m['terms'][level]} {count}", exact=True)
            button.click()
            expect(button).to_have_attribute('aria-pressed', 'true')
            expect(row).to_have_count(int(level == 'postsubmit'))
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        expect(row).to_have_attribute('aria-expanded', 'false')
        row.click()
        expect(page.get_by_role('button', name=m['cancelJob'], exact=True)).to_be_enabled()
    cancel = page.get_by_role('button', name=m['cancelJob'], exact=True)
    retry = page.get_by_role('button', name=m['retryJob'], exact=True)
    page.once('dialog', lambda dialog: dialog.dismiss())
    cancel.click()
    assert api(endpoint, token=admin)['state'] == 'queued'

    # Another operator cancels and requeues before the guarded request arrives.
    def supersede(route):
        stopped = api(endpoint + '/cancel', dict(expected_version=job['state_version']), admin)
        api(endpoint + '/retry', dict(expected_version=stopped['state_version']), admin)
        route.continue_()

    url = root + '/api/v1/' + endpoint
    page.route(url + '/cancel', supersede, times=1)
    page.once('dialog', lambda dialog: dialog.accept())
    listing = root + '/api/v1/' + jobs + '?limit=25&level=postsubmit&focus=' + job['id']
    with page.expect_response(url + '/cancel') as stale, page.expect_response(listing) as latest:
        cancel.click()
    assert stale.value.status == 409 and stale.value.request.post_data_json == dict(expected_version=job['state_version'])
    current = next(j for j in latest.value.json()['items'] if j['id'] == job['id'])
    assert current['state'] == 'queued' and current['attempts'] == 0
    expect(page.get_by_text(m['jobChanged'], exact=True)).to_be_visible()
    reply = dict(current, state='cancelled', state_version=current['state_version']+1)
    for status, bad in [(200, dict(reply, run_id='unrelated')), (200, dict(reply, state='queued')),
                        (200, dict(reply, state_version=reply['state_version']+1)),
                        (200, dict(reply, dispatch_oid='a'*40)), (202, reply)]:
        page.route(url + '/cancel', lambda route, _req, code=status, data=bad: route.fulfill(status=code, json=data), times=1)
        page.once('dialog', lambda dialog: dialog.accept())
        with page.expect_response(listing):
            cancel.click()
        expect(page.get_by_text(m['jobUnconfirmed'], exact=True)).to_be_visible()
        expect(page.get_by_text(m['jobCancelled'], exact=True)).to_have_count(0)
        expect(cancel).to_be_enabled()
    page.once('dialog', lambda dialog: dialog.accept())
    with page.expect_response(url + '/cancel') as stopped:
        cancel.click()
    assert stopped.value.request.post_data_json == dict(expected_version=current['state_version'])
    expect(page.get_by_text(m['jobCancelled'], exact=True)).to_be_visible()
    with page.expect_response(url + '/retry') as resumed:
        retry.click()
    assert resumed.value.request.post_data_json == dict(expected_version=stopped.value.json()['state_version'])
    expect(cancel).to_be_enabled()
    expect(page.get_by_text(m['jobRequeued'], exact=True)).to_be_visible()
    assert resumed.value.json()['workflow_deadline'] == job['workflow_deadline']
    print('Job deep link, trilingual filters, declined cancellation, stale queue cycle, cancel and retry OK')


def check_job_history(page, directory, admin, run):
    api = fixture['api']
    root = api.__globals__['base']
    jobs = f'runs/{run}/jobs'
    for query in ('limit=0', 'limit=101', 'level=other', 'before=a&after=b', 'focus=', 'focus=a&before=a'):
        api(jobs + '?' + query, token=admin, status=400)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.executemany("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state,commands,created_at) "
                       "VALUES(?,?,'CI',?,'periodic','succeeded',?,datetime('now','+1 minute'))",
                       [(f'h{i:04}', run, f'history-{i:04}', json.dumps([['echo', 'a'*4096]])) for i in range(1000)])
    endpoint = root + '/api/v1/' + jobs + '?limit=25'
    url = root + '/#/run/' + run
    page.route(endpoint, lambda r: r.abort(), times=1)
    page.goto(url)
    expect(page.locator('.j-run-panels')).to_be_visible()
    alert = page.get_by_role('alert').filter(has_text=messages['zh-CN']['couldNotLoadDataTryAgain'])
    data = api(jobs+'?limit=25', token=admin)
    first, *rest = data['items']
    rows = page.locator('button[aria-expanded]').filter(has_text='history-')
    for status, bad in [(202, data), (200, dict(data, items=[first, first, *rest[1:]])),
                        (200, dict(data, items=[dict(first, run_id='other'), *rest])),
                        (200, dict(data, items=[dict(first, scheduled_at=10**14), *rest])),
                        (200, dict(data, items=[dict(first, state_version=-1), *rest])),
                        (200, dict(data, items=[dict(first, check_pr_id='partial'), *rest])),
                        (200, dict(data, items=data['items'][::-1])), (200, dict(data, counts={'periodic': 23})),
                        (200, dict(data, older=False)), (200, dict(data, workers=[None])),
                        (200, dict(data, workflow_grant=dict(revoked=False)))]:
        page.route(endpoint, lambda r, _req, code=status, body=bad: r.fulfill(status=code, json=body), times=1)
        with page.expect_response(endpoint):
            alert.get_by_role('button').click()
        expect(alert).to_be_visible()
        expect(rows).to_have_count(0)
    with page.expect_response(endpoint) as retried:
        alert.get_by_role('button').click()
    response = retried.value
    data = response.json()
    assert len(data['items']) == 25 and data['counts'] == dict(periodic=1001, presubmit=4, postsubmit=1)
    assert 'no-store' in response.headers['cache-control'] and len(response.body()) < 25000
    assert all(not {'commands', 'env', 'step_env', 'required_labels'}.intersection(j) for j in data['items'])
    expect(rows).to_have_count(25)
    expect(rows.first).to_contain_text('history-0999')
    # While a page is in flight, a Run event queues a single follow-up instead
    # of cancelling the request. Switching filters must still discard late data.
    pending = []
    older = endpoint + '&before=h0975'
    page.route(older, lambda route: pending.append(route))
    m = messages['zh-CN']
    with page.expect_request(older):
        page.get_by_role('navigation', name=m['jobHistory']).get_by_role('button', name=m['olderJobs']).click()
    with page.expect_response(root + '/api/v1/runs/' + run), closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO run_events(run_id,sequence,state,message) "
                   "SELECT ?,max(sequence)+1,'Created','history-refresh' FROM run_events WHERE run_id=?", (run, run))
    assert len(pending) == 1
    with page.expect_request(older):
        pending.pop().continue_()
    expect(rows.first).to_contain_text('history-0974')
    with page.expect_response(endpoint):
        page.get_by_role('navigation', name=m['jobHistory']).get_by_role('button', name=m['latestJobs']).click()
    pending.pop().fulfill(json=dict(data, items=[]))
    page.unroute(older)
    expect(rows.first).to_contain_text('history-0999')
    expect(alert).to_have_count(0)
    for lang, m in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        nav = page.get_by_role('navigation', name=m['jobHistory'])
        nav.get_by_role('button', name=m['olderJobs']).click()
        expect(rows.first).to_contain_text('history-0974')
        expect(rows.last).to_contain_text('history-0950')
        nav.get_by_role('button', name=m['newerJobs']).click()
        expect(rows.first).to_contain_text('history-0999')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.get_by_role('group', name=m['workflowJobs']).get_by_role('button', name=m['terms']['presubmit']).click()
    expect(page.locator('button[aria-expanded]').filter(has_text='timer')).to_have_count(1)
    expect(rows).to_have_count(0)
    with page.expect_request(root + '/api/v1/jobs/h0002/logs/stream'):
        page.goto(url + '?job=h0002')
    expect(rows.first).to_have_attribute('aria-expanded', 'true')
    expect(rows.first).to_contain_text('history-0002')
    nav.get_by_role('button', name=m['latestJobs']).click()
    expect(rows.first).to_contain_text('history-0999')
    with page.expect_request(root + '/api/v1/jobs/h0975/logs/stream'):
        rows.last.click()
    with (page.expect_response(endpoint + '&focus=h0999', timeout=15000) as pinned,
          closing(sqlite3.connect(directory / 'jewel.db')) as db, db):
        db.execute("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state,created_at) "
                   "VALUES('newer',?,'CI','history-newer','periodic','succeeded',datetime('now','+5 minutes'))", (run,))
        db.execute("INSERT INTO run_events(run_id,sequence,state,message) "
                   "SELECT ?,max(sequence)+1,'Created','new-job' FROM run_events WHERE run_id=?", (run, run))
    assert pinned.value.json()['newer']
    expect(nav.get_by_role('button', name=m['latestJobs'])).to_be_enabled()
    expect(rows.last).to_have_attribute('aria-expanded', 'true')
    expect(rows.last).to_contain_text('history-0975')
    nav.get_by_role('button', name=m['latestJobs']).click()
    expect(rows.first).to_contain_text('history-newer')
    expect(page.get_by_text(m['inboxExpired'], exact=True)).to_have_count(0)
    page.goto(url + '?job=unknown')
    expect(page.get_by_text(m['inboxExpired'], exact=True)).to_be_visible()
    print('Job history: 1006 rows, page bytes', len(response.body()), 'retry, filters, three locales and old links OK')


def check_group_retry(page, admin, run):
    api = fixture['api']
    root = api.__globals__['base']
    axes = [f'case{i:02}' for i in range(30)]
    workflow = f'''name: group
jobs:
  verify:
    strategy:
      matrix:
        variant: [{', '.join(axes)}]
    steps: [{{run: echo verify}}]
  summary:
    needs: verify
    steps: [{{run: echo summary}}]
'''
    rows = api(f'runs/{run}/jobs', dict(workflow=workflow), admin, 201)['items']
    assert len(rows) == 31
    def cancel(j):
        api('jobs/' + j['id'] + '/cancel', dict(expected_version=j['state_version']), admin)
    cancel(rows[0])
    cancel(rows[29])
    job = rows[0]['id']
    endpoint = root + '/api/v1/jobs/' + job + '/retry-group'
    page.goto(root + '/#/run/' + run + '?job=' + job)
    for lang, m in messages.items():
        page.set_viewport_size(dict(width=360, height=810))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        preview = page.get_by_role('button', name=m['retryGroup'], exact=True)
        with page.expect_response(endpoint) as response:
            preview.click()
        assert 'no-store' in response.value.headers['cache-control']
        assert len(response.value.json()['expected']) == 31
        panel = page.get_by_role('region', name=m['retryGroup'])
        expect(panel.get_by_role('listitem')).to_have_count(2)
        expect(panel).to_contain_text(m['retryGroupHint'].format(2, 31))
        for i in (0, 29):
            expect(panel).to_contain_text(axes[i])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if lang != 'zh-CN':
            panel.get_by_role('button', name=m['close']).click()
    cancel(rows[-1])
    with page.expect_response(endpoint) as stale:
        panel.get_by_role('button', name=m['confirmRetryGroup'].format(2)).click()
    assert stale.value.status == 409
    expect(page.get_by_text(m['jobChanged'], exact=True)).to_be_visible()
    path = 'jobs/' + job + '/retry-group'
    live = api(path, token=admin)
    expected, targets = live['expected'], live['targets']
    first, second, third = targets
    for bad in [dict(live, expected=expected+[expected[0]]), dict(live, targets=targets+[second]),
                dict(live, expected=expected[::-1]), dict(live, targets=targets[::-1]),
                dict(live, expected=[*expected, dict(id='wrong', state_version=0)]),
                dict(live, targets=[first, dict(second, job_key=first['job_key']), third]),
                dict(live, targets=[first, dict(second, state='running'), third]),
                dict(live, targets=[first, dict(second, trusted='false'), third]),
                dict(live, targets=[first, dict(second, state_version=second['state_version']+1), third])]:
        page.route(endpoint, lambda route, _req, data=bad: route.fulfill(json=data), times=1)
        preview.click()
        expect(panel.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
        expect(panel.get_by_role('button')).to_have_count(1)
        panel.get_by_role('button', name=m['close']).click()
    # A truncated target list can still have the complete version vector.
    # Make a real POST; the server must refuse to enqueue unconfirmed siblings.
    shown = [row for row in targets if row['id'] == job]
    page.route(endpoint, lambda route: route.fulfill(json=dict(live, targets=shown)), times=1)
    preview.click()
    expect(panel.get_by_role('listitem')).to_have_count(1)
    with page.expect_response(lambda r: r.url == endpoint and r.request.method == 'POST') as mismatch:
        panel.get_by_role('button', name=m['confirmRetryGroup'].format(1)).click()
    assert mismatch.value.status == 409, mismatch.value.status
    assert mismatch.value.request.post_data_json['target_ids'] == [job]
    assert api(path, token=admin) == live
    queued = [dict(id=t['id'], state_version=t['state_version']+1) for t in targets]
    for bad in ([queued[0]]*3, [*queued[:2], dict(queued[2], id='other')],
                [*queued[:2], dict(queued[2], state_version=queued[2]['state_version']+1)]):
        preview.click()
        expect(panel.get_by_role('listitem')).to_have_count(3)
        page.route(endpoint, lambda route, _req, data=bad: route.fulfill(json=dict(queued=data)), times=1)
        panel.get_by_role('button', name=m['confirmRetryGroup'].format(3)).click()
        expect(page.get_by_text(m['jobUnconfirmed'], exact=True)).to_be_visible()
        expect(page.get_by_text(m['groupRequeued'].format(3), exact=True)).to_have_count(0)
    preview.click()
    expect(panel.get_by_role('listitem')).to_have_count(3)
    with page.expect_response(endpoint) as accepted:
        panel.get_by_role('button', name=m['confirmRetryGroup'].format(3)).click()
    assert len(accepted.value.json()['queued']) == 3
    assert accepted.value.request.post_data_json == dict(expected=expected, target_ids=[j['id'] for j in targets])
    expect(page.get_by_text(m['groupRequeued'].format(3), exact=True)).to_be_visible()
    expect(page.get_by_role('button', name=m['cancelJob'], exact=True)).to_be_enabled()
    assert api('jobs/' + rows[1]['id'], token=admin) == rows[1]
    print('Group retry: trilingual 360px preview across pages, stale sibling, atomic queue and receipt OK')


def check_log_retention(page, directory, admin, run):
    api = fixture['api']
    root = api.__globals__['base']
    route = 'jobs/legacy/logs'
    url = root + '/api/v1/' + route + '/stream'
    page.goto(root + '/#/run/' + run + '?job=legacy')
    expect(page.get_by_text('offline-log-2', exact=False)).to_be_visible()
    previous = api(route, token=admin)['items'][-1]['sequence']
    # Expire a finished log while a reader is caught up. Restart also exercises
    # the scheduler lease and Last-Event-ID handoff across server processes.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE jobs SET finished_at=datetime('now','-2 days') WHERE id='legacy'")
    (directory / 'fixture.toml').write_text('[jobs]\nlog_retention_days = 1\n')
    with page.expect_request(url, timeout=20000) as resumed:
        fixture['Provider'].restart()
    assert resumed.value.headers['last-event-id'] == str(previous)
    for lang, m in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_text(m['jobLogsExpired'].split('{0}')[0])).to_be_visible(timeout=20000)
        expect(page.get_by_text('offline-log-2', exact=False)).to_have_count(0)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    marker, = api(route, token=admin)['items']
    assert marker['sequence'] == previous + 1 and marker['stream'] == 'expired' and marker['content'] == ''
    assert marker['attempt'] is None
    assert api(route + '?after=0', token=admin)['items'] == [marker]
    assert not api(route + '?after=' + str(previous+1), token=admin)['items']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        assert db.execute("SELECT count(*) FROM job_logs WHERE job_id='legacy'").fetchone() == (1,)
        assert db.execute("SELECT count(*) FROM audit_log WHERE event LIKE '%job.logs_expired%'").fetchone() == (1,)
        db.execute("INSERT INTO job_logs(job_id,sequence,stream,content) VALUES('legacy',?,'stdout','new-fragment')", (previous+2,))
    expect(page.get_by_text('new-fragment', exact=False)).to_be_visible()
    page.reload()
    expect(page.get_by_text(m['jobLogsExpired'].split('{0}')[0])).to_be_visible()
    expect(page.get_by_text('new-fragment', exact=False)).to_be_visible()
    print('Job log expiry: trilingual notice, active reader reset, restart, exclusive JSON/SSE cursors and fresh replay OK')


def check_artifact_download(page, files, panel, item):
    m = messages['zh-CN']
    data = bytes(range(256)) * 1024 + b'\x00\xff\n'
    digest = hashlib.sha256(data).hexdigest()
    artifact = dict(item, digest=digest, size=len(data), media_type='text/html')
    page.route(files, lambda r: r.fulfill(json={'items': [artifact, dict(item, size=2**25+1)]}), times=1)
    panel.get_by_role('button', name=m['refresh']).click()
    if page.evaluate("window.isSecureContext && typeof window.showSaveFilePicker === 'function'"):
        expect(panel.get_by_role('button', name=m['artifactSaveLarge'], exact=True)).to_be_enabled()
    else:
        expect(panel.get_by_text(m['artifactLimit'])).to_be_visible()
    first = files + '/' + digest + '?offset=0&length=262144'
    second = files + '/' + digest + '?offset=262144&length=3'
    block = dict(digest=digest, total_size=len(data), data=base64.b64encode(data[:-3]).decode(), offset=0, complete=False)
    tail = dict(block, offset=262144, data=base64.b64encode(data[-3:]).decode(), complete=True)
    seen, downloads, held = [], [], []

    def receive(route):
        assert route.request.headers['authorization'].startswith('Bearer ')
        seen.append(route.request.url)
        if len(seen) == 1:
            held.append(route)
        elif len(seen) == 2:
            route.fulfill(json=dict(block, offset=1))
        elif route.request.url == first:
            route.fulfill(json=block)
        elif len(seen) == 4:
            route.fulfill(json=dict(tail, data='AAAA'))
        elif len(seen) == 6:
            route.abort()
        else:
            route.fulfill(json=tail)

    # Playwright caches its wrapper on the callable; built-ins cannot store it.
    def record_download(download):
        downloads.append(download)

    page.on('download', record_download)
    page.route(first, receive)
    page.route(second, receive)
    start = panel.get_by_role('button', name=m['artifactDownload'], exact=True)
    with page.expect_request(first):
        start.click()
    panel.get_by_role('button', name=m['cancel'], exact=True).click()
    held.pop().fulfill(json=block)
    start.click()
    for _ in range(2):
        expect(panel.get_by_text(m['artifactInvalid'])).to_be_visible()
        assert not downloads
        panel.get_by_role('button', name=m['retry'], exact=True).click()
    expect(panel.get_by_text(m['artifactInterrupted'])).to_be_visible()
    assert not downloads and seen == [first, first, first, second, first, second]
    for lang, labels in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        region = page.get_by_role('region', name=labels['artifacts'], exact=True)
        expect(region.get_by_text(labels['artifactInterrupted'])).to_be_visible()
        expect(region.get_by_role('progressbar')).to_have_attribute('value', '262144')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    with page.expect_download(timeout=10000) as download:
        panel.get_by_role('button', name=m['resume'], exact=True).click()
    expect(panel.get_by_text(m['artifactVerified'])).to_be_visible()
    assert len(seen) == 7 and seen[-1] == second and len(downloads) == 1
    assert download.value.suggested_filename == 'jewel-' + digest + '.bin'
    assert download.value.path().read_bytes() == data
    download.value.delete()
    page.remove_listener('download', record_download)
    page.unroute(first, receive)
    page.unroute(second, receive)
    print('Artifact download: cancel, offset, SHA-256, trilingual resume without duplicate bytes and binary save OK')


def check_reconnect(page, directory, admin, run):
    api = fixture['api']
    base = api.__globals__['base'] + '/api/v1/'
    path = f'runs/{run}/events'
    events = base + path
    logs = base + 'jobs/legacy/logs/stream'
    m = messages['zh-CN']
    page.route(events, lambda r: r.fulfill(status=503, json={'error': 'Failed to fetch'}), times=1)
    page.reload()
    expect(page.get_by_text(m['cannotLoadRun'], exact=True)).to_be_visible()
    original = api(path, token=admin)['items']
    for status, payload in [(202, original), (200, [dict(original[0], message=None)])]:
        page.route(events, lambda r, _, code=status, rows=payload: r.fulfill(status=code, json={'items': rows}), times=1)
        with page.expect_response(events):
            page.get_by_role('button', name=m['retry'], exact=True).click()
        expect(page.get_by_text(m['cannotLoadRun'], exact=True)).to_be_visible()
    with page.expect_request(events + '/stream') as initial:
        page.get_by_role('button', name=m['retry'], exact=True).click()
    last = api(path, token=admin)['items'][-1]['sequence']
    assert initial.value.headers['last-event-id'] == str(last)
    button = page.get_by_role('button').filter(has_text='check')
    run_log = page.locator('.j-run-panels [role=region]')
    expect(run_log.locator(f'[data-sequence="{last}"]')).to_have_count(1)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        first, = db.execute("SELECT coalesce(max(sequence),-1)+1 FROM job_logs WHERE job_id='legacy'").fetchone()
        for i in range(4):
            db.execute("INSERT INTO job_logs(job_id,sequence,stream,content) VALUES('legacy',?,'stdout',?)",
                       (first+i, f'fragment-{i}'))
    rows = api('jobs/legacy/logs', token=admin)['items']

    def frame(row):
        return f"id: {row['sequence']}\r\ndata: {json.dumps(row)}\r\n\r\n"

    cursors = []

    def interrupt(route):
        cursors.append(route.request.headers.get('last-event-id'))
        if len(cursors) == 1:
            # Duplicate the last complete row, then close the socket halfway through the next.
            body = ''.join(map(frame, rows[:first+1])) + frame(rows[first]) + frame(rows[first+1])[:24]
        elif len(cursors) == 2:
            body = frame(rows[first+2])  # Do not let a missing frame advance the cursor.
        else:
            return route.continue_()
        route.fulfill(content_type='text/event-stream', body=body)

    page.route(logs, interrupt)
    button.click()
    notice = page.get_by_text(m['streamRetrying'], exact=True)
    expect(notice).to_be_visible()
    expect(page.get_by_text('fragment-3', exact=False)).to_be_visible(timeout=10000)
    assert cursors == [None, str(first), str(first)], cursors
    job_log = page.locator('[role=region]').filter(has_text='fragment-0')
    for i in range(4):
        expect(job_log.locator(f'[data-sequence="{first+i}"]')).to_have_count(1)
    page.unroute(logs, interrupt)
    files = base + 'jobs/legacy/artifacts'
    item = dict(digest='a'*64, media_type='application/'+'x'*170, size=2049,
                created_at='2026-12-18 00:00:00', retention_until='2027-01-10 00:00:00')
    panel = page.get_by_role('region', name=m['artifacts'], exact=True)
    expect(panel.get_by_text(m['noLinkedArtifacts'])).to_be_visible()
    for i, (code, items) in enumerate([(202, []), (200, [item, item]), (200, [dict(item, size=-1)]),
                                       (200, [dict(item, digest='partial')]), (200, [dict(item, retention_until=None)])]):
        page.route(files, lambda r, _, s=code, data=items: r.fulfill(status=s, json={'items': data}), times=1)
        with page.expect_response(files):
            panel.get_by_role('button', name=m['retry' if i else 'refresh']).click()
        expect(panel.get_by_role('alert')).to_be_visible()
        expect(panel.get_by_text(m['noLinkedArtifacts'])).to_have_count(0)
    page.route(files, lambda r: r.fulfill(json={'items': [item]}), times=1)
    panel.get_by_role('button', name=m['retry']).click()
    expect(panel.get_by_text('a'*12+'…')).to_be_visible()
    for lang, labels in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        localized = page.get_by_role('region', name=labels['artifacts'], exact=True)
        expect(localized).to_contain_text('3 '+labels['retentionUntil'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    check_artifact_download(page, files, panel, item)
    panel.get_by_role('button', name=m['refresh']).click()
    expect(panel.get_by_text(m['noLinkedArtifacts'])).to_be_visible()
    expect(job_log).to_be_visible()
    print('Artifacts: isolated retry, malformed/duplicate digests, wrong status, trilingual refresh and long media type OK')
    try:
        page.context.set_offline(True)
        expect(notice).to_have_count(2)
        for lang, labels in messages.items():
            page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
            expect(page.get_by_text(labels['streamRetrying'], exact=True)).to_have_count(2)
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            for i in range(3):
                db.execute("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Created',?)",
                           (run, last+1+i, f'offline-event-{i}'))
                db.execute("INSERT INTO job_logs(job_id,sequence,stream,content) VALUES('legacy',?,'stdout',?)",
                           (first+4+i, f'offline-log-{i}'))
        expect(job_log).not_to_contain_text('offline-log')
    finally:
        with page.expect_request(events + '/stream') as resumed, page.expect_request(logs) as resumed_job:
            page.context.set_offline(False)
    assert resumed.value.headers['last-event-id'] == str(last)
    assert resumed_job.value.headers['last-event-id'] == str(first+3)
    expect(notice).to_have_count(0)
    for i in range(3):
        expect(run_log.locator(f'[data-sequence="{last+i+1}"]')).to_have_count(1)
        expect(job_log.locator(f'[data-sequence="{first+i+4}"]')).to_have_count(1)
    button.click()
    for status, body in [(200, frame(dict(rows[0], job_id='other'))), (200, 'id: 0\r\n'+frame(rows[0])),
                         (200, frame(dict(rows[0], attempt=0))), (200, frame(dict(rows[0], attempt=True))),
                         (200, frame(dict(rows[0], stream='expired', content='', attempt=1))),
                         (200, frame(dict(rows[0], stream='expired', content='invalid'))),
                         (202, frame(rows[0])), (200, frame(rows[0]).replace('id: 0', 'id: 1'))]:
        page.route(logs, lambda r, _, s=status, b=body: r.fulfill(status=s, content_type='text/event-stream', body=b), times=1)
        button.click()
        expect(notice).to_be_visible()
        expect(page.locator('[role=region]').filter(has_text=rows[0]['content'] or m['jobLogsExpired'].split('{0}')[0])).to_have_count(0)
        expect(page.get_by_text(m['jobLogsExpired'].split('{0}')[0])).to_have_count(0)
        button.click()
    page.route(logs, lambda r: r.fulfill(status=403), times=1)
    button.click()
    expect(page.get_by_text(m['streamStopped'], exact=True)).to_be_visible()
    expect(job_log).to_have_count(0)
    expect(panel).to_have_count(0)
    page.route(events+'/stream', lambda r: r.fulfill(status=403), times=1)
    page.reload()
    expect(page.get_by_text(m['cannotLoadRun'], exact=True)).to_be_visible()
    expect(page.locator('.j-run-panels')).to_have_count(0)
    page.get_by_role('button', name=m['retry'], exact=True).click()
    expect(run_log.locator(f'[data-sequence="{last+3}"]')).to_have_count(1)
    print('Run initial retry, truncated and skipped frames, offline Run/Job resume, deduplication and 403 stop OK')


def check_run_controls(page, directory, admin):
    api = fixture['api']
    root = api.__globals__['base']
    task = api('tasks', dict(owner='admin', repository='jobs', title='Versioned controls'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    path = 'runs/'+run+'/transition'
    url = root+'/api/v1/runs/'+run
    change = url+'/transition'
    api(path, dict(state='Queued'), admin)
    page.goto(root+'/#/run/'+run)
    page.set_viewport_size(dict(width=375, height=812))
    picker = page.locator('select:has(option[value="zh-TW"])').first
    picker.select_option('zh-CN')
    m = messages['zh-CN']
    pause = page.get_by_role('button', name=m['pause'], exact=True)
    resume = page.get_by_role('button', name=m['resume'], exact=True)

    def supersede(route):
        api(path, dict(state='Paused'), admin)
        api(path, dict(state='Queued'), admin)
        route.continue_()

    page.route(change, supersede, times=1)
    with page.expect_response(change) as stale:
        pause.click()
    assert stale.value.status == 409 and stale.value.request.post_data_json == dict(state='Paused', expected_version=1)
    for lang, text in messages.items():
        picker.select_option(lang)
        expect(page.get_by_text(text['runChanged'], exact=True)).to_be_visible()
    picker.select_option('zh-CN')
    current = api('runs/'+run, token=admin)
    assert current['state_version'] == 3
    reply = dict(current, state='Paused', state_version=4)
    for code, data in [(200, dict(reply, task_id='other')), (200, dict(reply, state='Queued')),
                       (200, dict(reply, state_version=5)), (202, reply)]:
        page.route(change, lambda route, _req, c=code, d=data: route.fulfill(status=c, json=d), times=1)
        with page.expect_response(change) as posted, page.expect_response(url):
            pause.click()
        assert posted.value.request.post_data_json['expected_version'] == 3
        expect(page.get_by_text(m['runUnconfirmed'], exact=True)).to_be_visible()
        expect(pause).to_be_enabled()
        page.get_by_role('alert').filter(has_text=m['runUnconfirmed']).get_by_role('button', name=m['dismiss']).click()

    def lose_receipt(route):
        assert route.fetch().status == 200
        route.abort()

    # Even the SSE-triggered refresh must not re-enable writes on a stale snapshot.
    def unavailable(route):
        route.fulfill(status=503, json={'error': 'unavailable'})

    writes = []

    def record_write(request):
        if request.url == change:
            writes.append(request.post_data_json)

    page.on('request', record_write)
    page.route(url, unavailable)
    page.route(change, lose_receipt, times=1)
    pause.click()
    alert = page.get_by_role('alert').filter(has_text=m['refreshFailedShowingThePreviousResultAnd'])
    retry = alert.get_by_role('button', name=m['retry'], exact=True)
    expect(retry).to_be_enabled()
    expect(pause).to_be_disabled()
    expect(page.get_by_role('button', name=m['cancel'], exact=True)).to_be_disabled()
    for lang, text in messages.items():
        picker.select_option(lang)
        expect(page.get_by_text(text['runUnconfirmed'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    picker.select_option('zh-CN')
    page.unroute(url, unavailable)
    retry.click()
    expect(resume).to_be_enabled()
    assert writes == [dict(state='Paused', expected_version=3)]
    page.remove_listener('request', record_write)
    with page.expect_response(change) as resumed:
        resume.click()
    assert resumed.value.request.post_data_json == dict(state='Queued', expected_version=4)
    expect(pause).to_be_enabled()
    page.once('dialog', lambda dialog: dialog.dismiss())
    page.get_by_role('button', name=m['cancel'], exact=True).click()
    assert api('runs/'+run, token=admin)['state_version'] == 5
    page.once('dialog', lambda dialog: dialog.accept())
    with page.expect_response(change) as cancelled:
        page.get_by_role('button', name=m['cancel'], exact=True).click()
    assert cancelled.value.request.post_data_json == dict(state='Cancelled', expected_version=5)
    expect(pause).to_have_count(0)
    assert api('runs/'+run, token=admin)['state_version'] == 6
    review = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    for state in ('Queued', 'Planning', 'Working', 'PrCreated', 'Reviewing'):
        api(f'runs/{review}/transition', dict(state=state), admin)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO agent_dispatch(run_id,phase) VALUES(?,'review')", (review,))
    api(f'runs/{review}/transition', dict(state='Paused'), admin)
    page.goto(root+'/#/run/'+review)
    with page.expect_response(root+f'/api/v1/runs/{review}/transition') as resumed:
        resume.click()
    assert resumed.value.request.post_data_json == dict(state='Queued', expected_version=6)
    assert resumed.value.json()['state'] == 'Reviewing'
    expect(pause).to_be_enabled()
    expect(page.get_by_text(m['runUnconfirmed'], exact=True)).to_have_count(0)
    print('Run controls: conflict, lost receipts, locked retry, trilingual recovery, resume, review and cancellation OK')

    # One unreadable record must not prevent navigation to another Run.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        with db:
            db.execute('UPDATE runs SET state=? WHERE id=?', (r'\u0043reated', run))
        page.goto(root+'/#/runs')
        page.reload()
        view = page.locator('#view')
        broken = view.locator(f'a[href="#/run/{run}"]')
        working = view.locator(f'a[href="#/run/{review}"]')
        for lang, text in messages.items():
            picker.select_option(lang)
            expect(view.get_by_role('status').filter(has_text=text['omittedRuns'].format(1))).to_be_visible()
            expect(broken).to_have_count(0)
            expect(working).to_be_visible()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        with db:
            db.execute("UPDATE runs SET state='Cancelled' WHERE id=?", (run,))
    snapshot = api('bootstrap', token=admin)
    malformed = dict(snapshot, runs=[dict(snapshot['runs'][0], state='constructor'), *snapshot['runs'][1:]])
    for bad in (dict(snapshot, omittedRuns='1'), dict(snapshot, omittedRuns=0), malformed):
        page.route(root+'/api/v1/bootstrap', lambda r, _req, data=bad: r.fulfill(json=data), times=1)
        page.reload()
        expect(view.get_by_role('alert')).to_contain_text(m['couldNotLoadDataTryAgain'])
        expect(working).to_have_count(0)
    view.get_by_role('button', name=m['refresh'], exact=True).click()
    expect(broken).to_be_visible()
    expect(view.get_by_text(m['omittedRuns'].format(1))).to_have_count(0)
    working.click()
    expect(pause).to_be_enabled()
    print('Run list: trilingual isolation, invalid counts and state rejection, repair and detail navigation OK')


def check_run_panels(page, directory, admin):
    api = fixture['api']
    base = api.__globals__['base']
    task = api('tasks', dict(owner='admin', repository='jobs', title='回放文件修改与测试结果',
               description='检查服务状态及对应的单元测试。'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))

    def tool(name, args, result):
        return [json.dumps(dict(kind='tool.' + kind, data=dict(name=name, **data))) for kind, data in
                [('requested', dict(args=args)), ('result', dict(result=result))]]

    def seed(rows):
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            last, = db.execute('SELECT max(sequence) FROM run_events WHERE run_id=?', (run,)).fetchone()
            db.executemany('INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,?,?)',
                           [(run, last+i, state, msg) for i, (state, msg) in enumerate(rows, 1)])
            db.execute('UPDATE runs SET state=? WHERE id=?', (rows[-1][0], run))
            return last + len(rows)

    path = 'src/health.py'
    text = 'def health():\n    return "ok"\n' + '\n'.join(f'# line {i}' for i in range(5000))
    changes = tool('read', dict(path=path), 'old code') + tool('write', dict(path=path, content=text), path)
    end = seed([('Queued', 'queue'), ('Planning', 'plan')] + [('Working', f'log {i}') for i in range(5000)] +
               [('Working', msg) for msg in changes])
    page.set_viewport_size(dict(width=1440, height=900))
    # The current document predates this Task. A deep link must not need a full reload.
    task_url = base + '/api/v1/tasks/' + task
    reads = []
    page.on('request', lambda r: reads.append(r.url) if r.url in (task_url, base + '/api/v1/bootstrap') else None)
    page.route(task_url, lambda route: route.abort(), times=1)
    page.goto(base + '/#/run/' + run)
    alert = page.get_by_role('alert').filter(has=page.get_by_role('button', name=messages['zh-CN']['retry']))
    expect(page.locator('.j-run-panels')).to_be_visible()
    alert.get_by_role('button').click()
    heading = page.get_by_role('heading', name='回放文件修改与测试结果', exact=True)
    expect(heading).to_be_visible()
    expect(page.get_by_text('检查服务状态及对应的单元测试。', exact=True)).to_be_visible()
    assert reads == [task_url, task_url], reads
    page.reload()
    expect(heading).to_be_visible()
    assert reads == [task_url, task_url, base + '/api/v1/bootstrap'], reads
    print('Deep link after external task creation: panels during failure, targeted retry, no redundant reads OK')
    panels = page.locator('.j-run-panels')
    grips = panels.get_by_role('separator')
    code = panels.locator('.j-run-code')
    logs = panels.get_by_role('region')
    tabs = panels.locator('.j-run-tabs')
    toggle = tabs.locator('.j-run-toggle')
    follow = panels.get_by_role('switch')
    picker = page.locator('select:has(option[value="zh-TW"])').first

    def capture(label):
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        assert tabs.evaluate('e => e.scrollWidth <= e.clientWidth'), label
        if os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(os.environ['JEWEL_UI_SCREENSHOTS']) / f'run-{label}.png')

    expect(grips).to_have_count(2)
    expect(page.get_by_label(messages['zh-CN']['selectDeployTarget'])).to_be_visible()
    expect(page.get_by_role('checkbox', name=messages['zh-CN']['requireDeploymentApproval'])).to_have_count(0)
    expect(code).to_contain_text('def health():')
    expect(logs.locator(f'[data-sequence="{end}"]')).to_be_in_viewport()
    assert logs.locator('[data-index]').count() < 50 and code.locator('[data-change]').count() < 50
    capture('desktop')
    logs.focus()
    logs.press('Home')
    expect(follow).not_to_be_checked()
    expect(logs.locator('[data-index="0"]')).to_be_in_viewport()
    follow.check()
    expect(logs.locator(f'[data-sequence="{end}"]')).to_be_in_viewport()
    code.evaluate('e => e.scrollTop = e.scrollHeight')
    expect(code).to_contain_text('line 4999')
    box = grips.first.bounding_box()
    x, y = box['x']+8, box['y']+55
    page.mouse.move(x, y)
    page.mouse.down()
    page.mouse.move(x+39, y, steps=5)
    page.mouse.up()
    expect(grips.first).to_have_attribute('aria-valuenow', '311')
    grips.last.press('ArrowLeft')
    expect(grips.last).to_have_attribute('aria-valuenow', '320')
    toggle.first.click()
    toggle.last.click()
    page.reload()
    expect(toggle.first).to_have_attribute('aria-expanded', 'false')
    expect(toggle.last).to_have_attribute('aria-expanded', 'false')
    toggle.first.click()
    toggle.last.click()
    expect(grips.first).to_have_attribute('aria-valuenow', '311')
    expect(grips.last).to_have_attribute('aria-valuenow', '320')
    grips.first.press('Enter')
    grips.last.press('Enter')
    panels.locator('.j-run-files button').first.click()
    expect(follow).not_to_be_checked()
    expect(code).to_contain_text('old code')
    edit = tool('edit', dict(path=path, old='before', new='after'), dict(path=path, replacements=1))
    end = seed([('Working', msg) for msg in edit])
    expect(panels.locator('.j-run-files button')).to_have_count(3)
    expect(code).to_contain_text('old code')
    follow.click()
    expect(code.locator('[data-change=removed]')).to_contain_text('before')
    expect(code.locator('[data-change=added]')).to_contain_text('after')
    page.locator('.j-run-steps button').nth(2).click()
    expect(follow).not_to_be_checked()
    expect(logs).to_contain_text('plan')
    follow.click()
    expect(logs.locator(f'[data-sequence="{end}"]')).to_be_in_viewport()
    page.set_viewport_size(dict(width=820, height=1180))
    expect(grips).to_have_count(1)
    toggle.last.click()
    expect(page.get_by_role('dialog')).to_be_visible()
    capture('tablet')
    page.keyboard.press('Escape')
    expect(toggle.last).to_be_focused()
    expect(page.get_by_role('dialog')).to_have_count(0)
    page.get_by_role('button', name=messages['zh-CN']['switchTheme'], exact=True).click()
    for width in (390, 375, 360):
        page.set_viewport_size(dict(width=width, height=844))
        expect(grips).to_have_count(0)
        for lang, m in messages.items():
            picker.select_option(lang)
            assert page.locator('.j-run-steps').evaluate('''rail => {
                const box = rail.getBoundingClientRect();
                return rail.children.length === 8 && [...rail.children].every(el => {
                    const r = el.getBoundingClientRect();
                    return r.left >= box.left && r.right <= box.right && r.width >= 44 && r.height >= 44
                        && el.scrollWidth <= el.clientWidth + 1 && el.scrollHeight <= el.clientHeight + 1;
                });
            }'''), (lang, width)
            toggle.first.click()
            expect(page.locator('#run-timeline')).to_be_visible()
            page.locator('.j-run-event').first.click()
            expect(logs).to_contain_text('run created')
            toggle.last.click()
            expect(page.locator('#run-info')).to_be_visible()
            tabs.get_by_role('button', name=m['live'], exact=True).click()
            follow.check()
            expect(code).to_contain_text('after')
            assert tabs.locator('button').evaluate_all('bs => bs.every(b => b.offsetHeight>=44 && b.offsetWidth>=44)')
            page.evaluate('scrollTo(0,0)')
            capture(f'{width}-{lang}-dark')
    seed([('Working', msg) for msg in tool('write', dict(path=path, content='rejected'), dict(error='blocked'))])
    expect(panels.locator('.j-run-preview')).to_contain_text('blocked')
    expect(code).to_have_count(0)
    panels.locator('.j-run-tools select').select_option(index=2)
    expect(code).to_contain_text('after')
    page.set_viewport_size(dict(width=1440, height=900))
    expect(grips).to_have_count(2)
    capture('desktop-dark')
    page.evaluate('localStorage.jewel_run_panels = "invalid"')
    page.reload()
    expect(grips.first).to_have_attribute('aria-valuenow', '272')
    expect(grips.last).to_have_attribute('aria-valuenow', '304')
    panels.locator('.j-run-files button').nth(1).click()
    page.get_by_role('button', name=messages['zh-CN']['switchTheme'], exact=True).click()
    page.set_viewport_size(dict(width=390, height=844))
    expect(grips).to_have_count(0)
    capture('phone')
    page.set_viewport_size(dict(width=375, height=812))
    assert not errors, errors
    print('Run panels: pointer, keyboard, preferences, drawer, trilingual phone, 5000 events/lines, seek and SSE follow OK')


def check_worktree(page, directory, admin):
    api = fixture['api']
    base = api.__globals__['base']
    api('repositories', dict(owner='admin', name='playback'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='playback', title='按版本回放编辑', mode='group'), admin, 201)
    run = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
    work = directory / 'playback-work'
    work.mkdir()

    def git(*args):
        return subprocess.check_output(['git', '-C', str(work), '-c', 'user.name=Test',
                                        '-c', 'user.email=ui@localhost', *args], text=True).strip()

    git('init', '-q', '-b', 'main')
    git('config', 'core.autocrlf', 'false')
    path = 'src/health.py'
    (work / 'src').mkdir()
    before = ''.join(f'# context {i}\n' for i in range(400)) + 'return 0\n# done\n'
    (work / path).write_bytes(before.encode())
    for version in ['checkout README', 'moved branch']:
        (work / 'README.md').write_bytes(version.encode())
        git('add', '.')
        git('commit', '-qm', version)
    git('push', '-q', directory / 'repos/admin/playback.git', 'main')
    oid = git('rev-parse', 'HEAD~')
    events = []

    def event(kind, **fields):
        events.append(dict(kind=kind, **fields))

    def call(role, name, args, result):
        for suffix, extra in [('requested', dict(args=args)), ('result', dict(result=result))]:
            event('tool.' + suffix, data=dict(name=name, call_id=role + ':same', **extra))
        return len(events)

    event('agent.assigned', attempt='first')
    event('agent.checkout', attempt='first', data=dict(base=oid))
    call('tester', 'write', dict(path=path, content='tester only'), path)
    new = 'docs/新增.md'
    call('coder', 'write', dict(path=new, content='new file'), new)
    failed = call('coder', 'edit', dict(path='absent', old='x', new='y'), dict(error='failed'))
    edits = {}
    for value in (1, 2):
        text = before.replace('return 0', f'return {value}')
        digest = hashlib.sha256(text.encode()).hexdigest()
        result = dict(path=path, replacements=1, sha256=digest)
        seq = call('coder', 'edit', dict(path=path, old=str(value-1), new=str(value)), result)
        edits[seq] = dict(path=path, role='coder', base=oid, attempt='first', sha256=digest, content=text, ranges=[[401, 401]])
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE runs SET state='Working' WHERE id=?", (run,))
        db.executemany("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Working',?)",
                       [(run, i, json.dumps(e)) for i, e in enumerate(events, 1)])
        db.executemany('INSERT INTO edit_snapshots VALUES(?,?,?)', [(run, i, json.dumps(e)) for i, e in edits.items()])
    page.set_viewport_size(dict(width=1440, height=900))
    page.goto(base + '/#/run/' + run)
    page.reload()
    panel = page.locator('.j-run-workspace')
    tree = panel.locator('.j-edit-tree')
    picker = panel.locator('select')
    code = panel.locator('.j-run-code')
    line = code.locator('[data-change=added]')
    expect(line).to_contain_text('return 2')
    expect(line.locator('span')).to_have_text('401')
    expect(line).to_be_in_viewport()
    expect(code).to_contain_text('# context 399')
    expect(tree.locator('[aria-current] .j-ed-mod')).to_have_count(1)
    expect(tree).not_to_contain_text('absent')
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        page.screenshot(path=Path(folder) / 'worktree-1440.png')
    picker.select_option(str(failed - 1))
    expect(panel.locator('.j-run-preview')).to_contain_text('failed')
    expect(tree.locator('[title="src"] .j-ed-mod')).to_have_count(0)
    tree.locator('[title="docs"]').click()
    tree.locator(f'[title="{new}"]').click()
    expect(code).to_contain_text('new file')
    blob = base + '/api/v1/repositories/admin/playback/blob?*'
    page.route(blob, lambda r: r.fulfill(json={'path': 'README.md', 'ref': 'main', 'content': 'moved branch'}), times=1)
    tree.locator('[title="README.md"]').click()
    expect(panel.get_by_role('alert')).to_contain_text(messages['zh-CN']['couldNotLoadDataTryAgain'])
    expect(code).to_have_count(0)
    panel.get_by_role('button', name=messages['zh-CN']['retry']).click()
    expect(code).to_contain_text('checkout README')
    expect(page.get_by_role('switch')).not_to_be_checked()
    url = base + f'/api/v1/runs/{run}/edits/{min(edits)}'
    page.route(url, lambda r: r.fulfill(status=503, json={}), times=1)
    picker.select_option(str(min(edits)-1))
    expect(panel.get_by_role('alert')).to_be_visible()
    original = edits[min(edits)]
    for status, change in [(202, {}), (200, dict(content=before)), (200, dict(attempt='other')),
                           (200, dict(role='tester')), (200, dict(base='0'*40)), (200, dict(path='other')),
                           (200, dict(sha256='e'*64)), (200, dict(ranges=[[0, 1]])),
                           (200, dict(ranges=[[401, 403]])), (200, dict(ranges=[[401, 400]])),
                           (200, dict(ranges=[[1, 1, 1]])), (200, dict(ranges=[[1, 1]]*1025))]:
        page.route(url, lambda r, *, s=status, data=dict(original, **change): r.fulfill(status=s, json=data), times=1)
        with page.expect_response(url):
            panel.get_by_role('button', name=messages['zh-CN']['retry']).click()
        expect(panel.get_by_role('alert')).to_be_visible()
        expect(code).to_have_count(0)
    with page.expect_response(url) as response:
        panel.get_by_role('button', name=messages['zh-CN']['retry']).click()
    assert response.value.headers['cache-control'] == 'private, no-store'
    expect(line).to_contain_text('return 1')
    page.set_viewport_size(dict(width=390, height=844))
    for lang, m in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        panel.get_by_role('button', name=m['runFiles']).click()
        expect(tree).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if folder and lang == 'zh-CN':
            page.screenshot(path=Path(folder) / 'worktree-390.png')
        tree.locator(f'[title="{path}"]').click()
        expect(tree).to_be_hidden()
        expect(line).to_contain_text('return 1')
    filters = page.locator('.j-group-filter')
    filters.locator('button').last.click()
    expect(code).to_contain_text('tester only')
    expect(tree).not_to_contain_text('docs')
    filters.locator('button').nth(2).click()
    expect(line).to_contain_text('return 2')
    page.route(url, lambda r: r.fulfill(status=404, json={}), times=1)
    picker.select_option(str(min(edits)-1))
    expect(code.locator('[data-change=removed]')).to_have_text('−0')
    expect(line).to_have_text('+1')
    page.get_by_role('switch').check()
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.executemany("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Working',?)",
                       [(run, seq+1, json.dumps(dict(kind='agent.assigned', attempt='second'))),
                        (run, seq+2, json.dumps(dict(kind='agent.checkout', attempt='second', data=dict(base=git('rev-parse', 'HEAD')))))])
    expect(panel).to_contain_text(messages['zh-CN']['runChooseFile'])
    expect(tree.locator('.j-ed-mod')).to_have_count(0)
    for i, reason in enumerate(('ModelOutputTruncated', 'ModelOutputFiltered')):
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Working',?)",
                       (run, seq+3+i, json.dumps(dict(kind='error', data=dict(error=reason)))))
        for lang, m in messages.items():
            page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
            expect(page.get_by_role('alert').filter(has_text=m['terms'][reason.lower()])).to_be_visible()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Queued',?)",
                   (run, seq+5, json.dumps(dict(kind='agent.queued'))))
    expect(page.get_by_role('alert').filter(has_text=messages['zh-CN']['terms']['modeloutputfiltered'])).to_have_count(0)
    print('Pinned file tree, exact digest, line bounds, repeated edits, retry, fallback, roles and attempts OK')


def check_group_history(page, directory, admin):
    sys.path.insert(0, str(ROOT / 'agent'))
    from jewel_agent.cli import _schemas
    from jewel_agent.group import git, run_group
    from jewel_agent.loop import MockModel

    api = fixture['api']
    task = api('tasks', dict(owner='admin', repository='jobs', title='并行完善服务状态检查', mode='group'), admin, 201)
    run = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
    root = directory / 'group'
    root.mkdir()
    git(root, 'init', '-b', 'main')
    git(root, 'commit', '--allow-empty', '-m', 'base')
    base = git(root, 'rev-parse', 'HEAD')
    paths = {'coder': 'health.py', 'tester': 'test_health.py'}
    briefs = {'coder': '实现服务健康检查', 'tester': '补充服务健康检查的单元测试'}
    code = {'coder': 'def ready(): return True\n', 'tester': 'from health import ready\ndef test_ready(): assert ready()\n'}

    def call(name, tokens=1, **args):
        return dict(tool=name, args=args, usage=dict(input_tokens=tokens, output_tokens=2))

    attempts = dict(coder=0, tester=0)

    def model(*args, gateway_token, **kwargs):
        role = gateway_token
        attempts[role] += 1
        if role == 'tester' and attempts[role] == 1:
            return MockModel([dict(text='private answer', usage=dict(input_tokens=1, output_tokens=2))])
        early = (dict(text='private answer', usage=dict(input_tokens=1, output_tokens=2)) if role == 'coder'
                 else call('report', summary='  ', risks=[], tests=[]))
        return MockModel([call('write', 10 if role == 'coder' else 20, path=paths[role], content=code[role]),
                          early,
                          call('report', summary=briefs[role], risks=['check dependencies'] if role == 'coder' else [],
                               tests=['test_ready'] if role == 'tester' else [])])

    planner = MockModel([call('delegate', role=r, brief=briefs[r], files_hint=[p]) for r, p in paths.items()])
    events = []
    with patch('jewel_agent.group.HttpModel', model):
        run_group(dict(run_id=run, prompt=task['title'], harness='jewel-native@1', tester_harness='jewel-native@1',
                       model_url='local', model='fixture', gateway_token='planner', child_tokens={r: r for r in paths}),
                  root, planner, _schemas, events.append)
    assert attempts == dict(coder=1, tester=2)
    reports = {e.data['role']: e.data for e in events if e.kind.value == 'child.finished'}
    assert all(git(root, 'show', reports[r]['patch_ref'] + ':' + p) == code[r].strip() for r, p in paths.items())
    # Replay the real parallel transcript and two Git worktrees in the disposable UI fixture.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE runs SET state='Working' WHERE id=?", (run,))
        db.execute("UPDATE run_children SET state='Succeeded' WHERE run_id=?", (run,))
        db.executemany("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Working',?)",
                       [(run, i, e.to_json()) for i, e in enumerate(events, 1)])
        snapshots = {}
        for i, event in enumerate(events, 1):
            if event.kind.value != 'child.finished':
                continue
            role = event.data['role']
            revision = event.data['patch_ref']
            diff = git(root, 'diff', '--no-color', base, revision) + '\n'
            files = [dict(path=paths[role], start=0, additions=len(code[role].splitlines()), deletions=0, binary=False)]
            snapshot = dict(role=role, source_oid=revision, target_oid=base, files=files, patch=diff)
            db.execute('INSERT INTO child_diffs VALUES(?,?,?)', (run, i, json.dumps(snapshot)))
            snapshots[role] = api.__globals__['base'] + f'/api/v1/runs/{run}/children/diff/{i}'
    page.set_viewport_size(dict(width=1440, height=900))
    page.goto(api.__globals__['base'] + '/#/run/' + run)
    child_path = f'runs/{run}/children'
    coder, tester = api(child_path, token=admin)['items']
    page.route(api.__globals__['base'] + '/api/v1/' + child_path,
               lambda r: r.fulfill(json=dict(items=[dict(coder, run_id='wrong'), tester])))
    page.reload()
    tree = page.locator('.j-group-history')
    expect(tree.locator('details')).to_have_count(3)
    expect(tree.get_by_role('alert')).to_contain_text(messages['zh-CN']['couldNotLoadDataTryAgain'])
    page.unroute(api.__globals__['base'] + '/api/v1/' + child_path)
    tree.get_by_role('button', name=messages['zh-CN']['retry'], exact=True).click()
    expect(tree.locator('[data-role=coder] summary')).to_contain_text(messages['zh-CN']['terms']['succeeded'])
    expect(tree).to_contain_text(messages['zh-CN']['groupUsage'].format(37, 18))
    expect(tree).not_to_contain_text('private answer')
    expect(tree.locator('[data-role=planner] button')).to_have_count(2)
    for role, width, tokens in [('coder', 1440, 12), ('tester', 390, 23)]:
        if width == 390:
            page.set_viewport_size(dict(width=390, height=844))
            page.locator('.j-run-toggle').first.click()
        child = tree.locator(f'details[data-role={role}]')
        child.locator('summary').click()
        calls = 2 if role == 'coder' else 3
        expect(child.locator('button')).to_have_count(calls + 1)
        expect(child).to_contain_text(f"{base[:8]} → {reports[role]['patch_ref'][:8]}")
        expect(child).to_contain_text('check dependencies' if role == 'coder' else 'test_ready')
        for lang, m in messages.items():
            page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
            expect(child.get_by_text(m['roleUsage'].format(tokens, 6 if role == 'coder' else 8))).to_be_visible()
            expect(child.get_by_text(m['childRetryReadOnly'].format(1, 15))).to_have_count(int(role == 'tester'))
            expect(child.get_by_text(m['reportRetryMissing' if role == 'coder' else 'reportRetryInvalid'])).to_be_visible()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        child.evaluate('e => e.scrollIntoView({block:"center"})')
        if os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(os.environ['JEWEL_UI_SCREENSHOTS']) / f'group-{width}.png')
        m = messages['zh-CN']
        if role == 'coder':
            page.route(snapshots[role], lambda route: route.fulfill(status=503, json={}), times=1)
        child.get_by_role('button', name=m['viewChildPatch']).click()
        body = page.locator('.j-run-body')
        expect(body.locator('.j-group-filter [aria-pressed=true]')).to_be_focused()
        assert page.locator('.j-run-tabs').bounding_box()['y'] >= 62
        if role == 'coder':
            url = snapshots[role]
            saved = api(url.split('/api/v1/')[1], token=admin)
            for change in [dict(role='tester'), dict(target_oid='c'*40), dict(source_oid='d'*40),
                           dict(files=[dict(saved['files'][0], path='other')]), dict(patch='', files=[])]:
                page.route(url, lambda r, *, data=dict(saved, **change): r.fulfill(json=data), times=1)
                with page.expect_response(url):
                    body.get_by_role('button', name=m['retry'], exact=True).click()
                expect(body.get_by_role('alert')).to_contain_text(m['couldNotLoadDataTryAgain'])
                expect(body.locator('.j-diff-file')).to_have_count(0)
            body.get_by_role('button', name=m['retry'], exact=True).click()
        files = body.locator('.j-diff-file')
        expect(files).to_have_count(1)
        expect(files).to_contain_text(code[role].splitlines()[-1])
        expect(body).to_contain_text(f"{base[:8]} → {reports[role]['patch_ref'][:8]}")
        if role == 'coder':
            # A live page causes a debounced detail refresh. It must not
            # invalidate the already verified patch for this immutable event.
            duplicates = []
            def monitor(request, *, target=snapshots[role], seen=duplicates):
                if request.url == target:
                    seen.append(request.url)
            page.on('request', monitor)
            with page.expect_response(api.__globals__['base'] + f'/api/v1/runs/{run}'), \
                    closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
                db.execute("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Working','still active')",
                           (run, len(events)+1))
            expect(files).to_contain_text(code[role].splitlines()[-1])
            page.remove_listener('request', monitor)
            assert not duplicates
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(os.environ['JEWEL_UI_SCREENSHOTS']) / f'child-diff-{width}.png')
        other = 'tester' if role == 'coder' else 'coder'
        other_button = body.get_by_role('button', name=m['terms'][other], exact=True)
        page.route(snapshots[other], lambda route: route.fulfill(status=404, json={}), times=1)
        other_button.click()
        expect(body.get_by_role('alert')).to_have_text(m['childPatchUnavailable'])
        expect(files).to_have_count(0)
        body.get_by_role('button', name=m['combinedChanges']).click()
        expect(body).to_contain_text(m['noLinkedPullRequest'])
        with page.expect_response(snapshots[other]) as result:
            other_button.click()
        assert result.value.headers['cache-control'] == 'private, no-store'
        expect(files).to_contain_text(code[other].splitlines()[-1])
        expect(files).not_to_contain_text(code[role].splitlines()[-1])
        if width == 390:
            page.locator('.j-run-toggle').first.click()
        child.get_by_role('button').filter(has_text=paths[role]).click()
        expect(page.locator('.j-run-code')).to_contain_text(code[role].splitlines()[0])
        expect(page.get_by_role('switch')).not_to_be_checked()
        seq = next(i for i, e in enumerate(events, 1) if e.kind.value == 'tool.requested'
                   and e.data['name'] == 'write' and e.data['call_id'].startswith(role + ':'))
        expect(page.locator(f'.j-run-body [data-sequence="{seq}"]')).to_be_in_viewport()
        filters = page.locator('.j-group-filter')
        expect(filters.locator('[aria-pressed=true]')).to_have_text(messages['zh-CN']['terms'][role])
        expect(page.locator('.j-run-tools option')).to_have_count(calls)
        page.locator('.j-run-tabs').get_by_role('button', name=messages['zh-CN']['logs'], exact=True).click()
        log = page.locator('.j-run-panels [role=region]')
        expect(log).to_contain_text(role + ':')
        expect(log).not_to_contain_text(('tester' if role == 'coder' else 'coder') + ':')
        filters.locator('button').nth(1).click()
        expect(log).to_contain_text('planner:')
        expect(log).not_to_contain_text(role + ':')
        expect(page.get_by_role('switch')).to_be_checked()
        filters.locator('button').first.click()
        page.locator('.j-run-tabs').get_by_role('button', name=messages['zh-CN']['live'], exact=True).click()
        expect(page.locator('.j-run-tools option')).to_have_count(7)
        if width == 1440:
            child.locator('summary').click()
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE run_children SET state='Rework' WHERE run_id=?", (run,))
        db.execute("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Rework','rework')",
                   (run, len(events)+2))
    expect(tree.locator('button')).to_have_count(0)
    expect(tree).not_to_contain_text('check dependencies')
    page.locator('.j-run-tabs').get_by_role('button', name=m['changes'], exact=True).click()
    expect(body).to_contain_text(m['noLinkedPullRequest'])
    expect(files).to_have_count(0)
    print('Parallel group: real worktree patches, isolated tools, usage, trilingual phone and rework reset OK')


def check_first_commit(page, directory, admin):
    api = fixture['api']
    base = api.__globals__['base']
    branch = 'release/start'
    page.goto(base + '/#/repos')
    page.set_viewport_size(dict(width=360, height=820))
    picker = page.locator('select:has(option[value="zh-TW"])').first
    picker.select_option('zh-CN')
    page.locator('#view').get_by_role('button', name=messages['zh-CN']['newRepository'], exact=True).first.click()
    form = page.get_by_role('dialog')
    picker = form.locator('select:has(option[value="zh-TW"])')
    form.get_by_label(messages['zh-CN']['repositoryName'], exact=True).fill('initial')
    default = form.get_by_label(messages['zh-CN']['defaultBranchLabel'], exact=True)
    expect(default).to_have_value('main')
    default.fill('agent/reserved')
    with page.expect_response(base + '/api/v1/repositories') as rejected:
        form.locator('[type=submit]').click()
    assert rejected.value.status == 400 and not (directory / 'repos/admin/initial.git').exists()
    for lang in ['en', 'zh-TW', 'zh-CN']:
        picker.select_option(lang)
        m = messages[lang]
        expect(form.get_by_role('alert')).to_have_text(m['errors']['invalid value: default branch'])
        expect(form.get_by_label(m['defaultBranchLabel'], exact=True)).to_have_value('agent/reserved')
        assert form.evaluate('el => el.scrollWidth <= el.clientWidth')
    default.fill(branch)
    # Drop the reply after a real commit. The browser cannot infer failure or safely retry.
    endpoint = base + '/api/v1/repositories'
    name = form.get_by_label(m['repositoryName'], exact=True)
    name.fill('lost-reply')

    def disconnect(route):
        response = route.fetch()
        assert response.status == 201
        response.dispose()
        route.abort('connectionreset')

    page.route(endpoint, disconnect, times=1)
    form.locator('[type=submit]').click()
    expect(form.get_by_role('alert')).to_have_text(m['errors']['repository_publication_failed'])
    expect(name).to_have_value('lost-reply')
    assert (directory / 'repos/admin/lost-reply.git/HEAD').is_file()
    name.fill('initial')
    page.route(endpoint, lambda route: route.fulfill(status=201, body='{'), times=1)
    with page.expect_response(endpoint) as broken:
        form.locator('[type=submit]').click()
    assert broken.value.status == 201
    expect(form.get_by_role('alert')).to_have_text(m['errors']['repository_publication_failed'])
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.executescript('''CREATE TRIGGER reject_publication BEFORE INSERT ON audit_log
            WHEN NEW.event LIKE '%repository.created%' BEGIN SELECT RAISE(ABORT,'interrupt'); END;''')
        with page.expect_response(base + '/api/v1/repositories') as failed:
            form.locator('[type=submit]').click()
        assert failed.value.status == 500 and not (directory / 'repos/admin/initial.git').exists()
        db.execute('DROP TRIGGER reject_publication')
    for lang in ['en', 'zh-TW', 'zh-CN']:
        picker.select_option(lang)
        m = messages[lang]
        expect(form.get_by_role('alert')).to_have_text(m['errors']['repository_publication_failed'])
        expect(form.get_by_label(m['defaultBranchLabel'], exact=True)).to_have_value(branch)
        expect(form.get_by_label(m['repositoryName'], exact=True)).to_have_value('initial')
        assert form.evaluate('el => el.scrollWidth <= el.clientWidth')
    with page.expect_response(base + '/api/v1/repositories') as created:
        form.locator('[type=submit]').click()
    assert created.value.status == 201 and created.value.json()['repository']['default_branch'] == branch
    expect(page).to_have_url(base + '/#/r/admin~initial')
    api('repositories', dict(owner='admin', name='initial-race'), admin, 201)
    page.goto(base + '/#/r/admin~initial')
    page.reload()
    picker = page.locator('select:has(option[value="zh-TW"])').first
    card = page.locator('.j-repo-file')
    field = card.locator('.cm-content[contenteditable=true]').first
    requests = []

    def observe(request):
        if '/repositories/admin/initial/tree?' in request.url:
            requests.append(request.url)

    page.on('request', observe)
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=820))
        picker.select_option(lang)
        m = messages[lang]
        expect(page.get_by_text(m['noCommitsYet'], exact=True)).to_be_visible()
        page.get_by_role('button', name=m['clone'], exact=True).click()
        clone = page.get_by_role('dialog', name=m['cloneRepository'])
        expect(clone).to_contain_text(branch)
        expect(clone.get_by_label('Git Smart HTTP')).to_have_value(base + '/git/admin/initial.git')
        clone.get_by_role('button', name=m['close'], exact=True).press('Escape')
        expect(clone).to_have_count(0)
        page.get_by_role('button', name=m['newFile'], exact=True).click()
        path = page.get_by_role('dialog').get_by_label(m['workspacePath'])
        path.fill('README.md')
        path.press('Enter')
        expect(field).to_be_focused()
        expect(card).to_contain_text(m['firstCommitHint'].replace('{0}', branch))
        expect(card.locator('input[name=editTo]')).to_have_count(0)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if lang != 'zh-CN':
            page.once('dialog', lambda d: d.accept())
            card.get_by_role('button', name=m['cancel'], exact=True).click()
            expect(card).to_have_count(0)
    page.keyboard.insert_text('First file')
    card.get_by_role('button', name=m['newFile'], exact=True).click()
    path.fill('docs/empty.txt')
    path.press('Enter')
    expect(card.get_by_role('tab', name='docs/empty.txt')).to_be_visible()
    message = card.get_by_label(m['commitMessage'], exact=True)
    message.fill('Create repository')
    assert not requests
    page.remove_listener('request', observe)
    submit = card.get_by_role('button', name=m['firstCommit'], exact=True)
    with page.expect_response(base + '/api/v1/repositories/admin/initial/commit') as response:
        submit.click()
    assert response.value.status == 201 and response.value.json()['previous_head'] == ''
    expect(card).to_contain_text(m['committed'])
    repo = directory / 'repos/admin/initial.git'

    def git(*args):
        return subprocess.check_output(['git', '-C', repo, *args]).decode().strip()

    assert git('rev-list', '--parents', 'HEAD') == response.value.json()['commit_id']
    assert git('show', 'HEAD:README.md') == 'First file' and git('cat-file', '-s', 'HEAD:docs/empty.txt') == '0'
    card.get_by_role('button', name=m['edit'], exact=True).click()
    expect(card.locator('input[name=editTo]').last).to_be_disabled()
    card.get_by_role('button', name=m['cancel'], exact=True).click()
    page.goto(base + '/#/r/admin~initial-race')
    page.get_by_role('button', name=m['newFile'], exact=True).click()
    path.fill('README.md')
    path.press('Enter')
    expect(field).to_be_focused()
    page.keyboard.insert_text('keep this draft')
    message.fill('Concurrent writer')
    other = directory / 'repos/admin/initial-race.git'
    git('push', '-q', other, 'HEAD:refs/heads/main')
    with page.expect_response(base + '/api/v1/repositories/admin/initial-race/commit') as conflict:
        submit.click()
    assert conflict.value.status == 409 and 'items' not in conflict.value.json()
    expect(card.get_by_role('alert')).to_have_text(m['initialConflict'])
    expect(field).to_contain_text('keep this draft')
    expect(message).to_have_value('Concurrent writer')
    assert git('ls-remote', other, 'refs/heads/main').split()[0] == response.value.json()['commit_id']
    page.once('dialog', lambda d: d.accept())
    card.get_by_role('button', name=m['cancel'], exact=True).click()
    print('First commit: trilingual empty state, nested branch, two files, protected follow-up and stale drafts OK')


def check_editor(page, directory, admin):
    errors = []
    page.on('pageerror', lambda e: errors.append(str(e)))
    api = fixture['api']
    base = api.__globals__['base']
    api('repositories', dict(owner='admin', name='editor'), admin, 201)
    repo = directory / 'repos/admin/editor.git'
    work = directory / 'edit-work'
    work.mkdir()

    def git(*args):
        return subprocess.check_output(['git', '-C', str(work), '-c', 'user.name=Editor',
                                        '-c', 'user.email=editor@localhost', *args], text=True).strip()

    def push(value, branch='main'):
        (work / 'version.py').write_bytes(f'def version():\r\n    return {value}\r\n'.encode())
        # Keep the working tree clean on hosts where Git tracks the executable bit.
        (work / 'version.py').chmod(0o755)
        git('add', '.')
        git('update-index', '--chmod=+x', 'version.py')
        git('commit', '-qm', f'version {value}')
        git('push', '-q', repo, 'HEAD:refs/heads/' + branch)
        return git('rev-parse', 'HEAD')

    git('init', '-q', '-b', 'main')
    git('config', 'core.autocrlf', 'false')
    (work / 'data.bin').write_bytes(b'\0binary')
    (work / 'mixed.txt').write_bytes(b'one\r\ntwo\n')
    (work / 'docs').mkdir()
    notes = 'docs/说明 文件.md'
    (work / notes).write_bytes(b'# Release\n')
    original = push(1)
    page.set_viewport_size(dict(width=1440, height=900))
    page.goto(base + '/#/r/admin~editor')
    page.reload()
    m = messages['zh-CN']
    picker = page.locator('select:has(option[value="zh-TW"])')
    picker.select_option('zh-CN')
    card = page.locator('.j-repo-file')
    dialog = page.locator('dialog.j-edit-conflict')
    field = card.locator('.cm-content[contenteditable=true]').first
    message = card.get_by_label(m['commitMessage'], exact=True)

    def button(key):
        return card.get_by_role('button', name=m[key], exact=True)

    def capture(name):
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(os.environ['JEWEL_UI_SCREENSHOTS']) / (name + '.png'))

    source = base + '/api/v1/repositories/admin/editor/'
    def wrong_commit(route):
        row = route.fetch().json()
        route.fulfill(json=dict(row, ref='f'*40))
    page.get_by_text('data.bin', exact=True).wait_for()
    page.route(source+'tree?*', wrong_commit, times=1)
    page.reload()
    expect(page.locator('main').get_by_role('alert')).to_contain_text(m['couldNotLoadDataTryAgain'])
    expect(page.get_by_text('version.py', exact=True)).to_have_count(0)
    page.locator('main').get_by_role('button', name=m['refresh'], exact=True).click()
    page.get_by_text('data.bin', exact=True).click()
    expect(page.get_by_text(m['errors']['object is not a text blob'])).to_be_visible()
    page.get_by_text('mixed.txt', exact=True).click()
    expect(card.get_by_text(m['readOnly'], exact=True)).to_be_visible()
    expect(button('edit')).to_have_count(0)
    page.get_by_text('version.py', exact=True).click()
    expect(card.locator('.j-syntax-keyword').first).to_have_text('def')
    expect(card.locator('.cm-content')).to_have_attribute('contenteditable', 'false')
    button('edit').click()
    button('findInFile').click()
    search = card.locator('.cm-search')
    search.locator('[name=search]').fill('1')
    search.locator('input[name=replace]').fill('17')
    search.get_by_role('button', name=m['replaceAll']).click()
    search.get_by_role('button', name=m['close'], exact=True).click()
    expect(field).to_contain_text('return 17')
    expect(card.locator('.j-line-changed')).to_contain_text('return 17')
    message.fill('Adjust version')
    for lang in ('en', 'zh-TW', 'zh-CN'):
        picker.select_option(lang)
        expect(field).to_have_attribute('aria-label', messages[lang]['editFileContents'])
        expect(field).to_contain_text('return 17')
    expect(message).to_have_value('Adjust version')
    expect(card.locator('input[name=editTo]').last).to_be_disabled()
    expect(card).to_contain_text('+1 −1')
    button('editPreview').click()
    expect(card.locator('.cm-deletedChunk')).to_contain_text('return 1')
    expect(card.locator('.cm-merge-b .cm-changedLine')).to_contain_text('return 17')
    button('editBack').click()
    capture('editor-1440')
    page.once('dialog', lambda d: d.dismiss())
    page.get_by_role('link', name=m['branches'], exact=True).click()
    expect(page).to_have_url(base + '/#/r/admin~editor')
    latest = push(2)
    url = base + '/api/v1/repositories/admin/editor/commit'
    with page.expect_response(url) as conflict:
        button('createBranchAndCommit').click()
    assert conflict.value.status == 409 and conflict.value.headers['cache-control'] == 'private, no-store'
    assert conflict.value.json()['current_head'] == latest
    assert conflict.value.json()['items'][0]['mode'] == '100755'
    expect(dialog).to_contain_text(original[:8])
    expect(dialog).to_contain_text(latest[:8])
    dialog.locator('summary').click()
    expect(dialog.locator('pre')).to_contain_text('return 1')
    expect(dialog.locator('.j-edit-panes section').nth(1)).to_contain_text('return 2')
    capture('editor-conflict-1440')
    page.keyboard.press('Escape')
    expect(dialog).to_have_count(0)
    expect(field).to_contain_text('return 17')
    button('createBranchAndCommit').click()
    button('useLatest').click()
    expect(button('adoptLatest')).to_be_visible()
    button('useMine').click()
    merged = dialog.locator('.cm-content[contenteditable=true]')
    expect(merged).to_contain_text('return 17')
    merged.press('Control+End')
    page.keyboard.insert_text('# merged')
    newest = push(3)
    button('submitMerged').click()
    expect(dialog).to_contain_text(newest[:8])
    expect(merged).to_contain_text('# merged')
    assert [b['name'] for b in api('repositories/admin/editor/branches', token=admin)['items']] == ['main']
    page.set_viewport_size(dict(width=390, height=844))
    expect(card.get_by_text(m['mobileEditNote'])).to_be_visible()
    capture('editor-conflict-390')
    with page.expect_response(url) as result:
        button('submitMerged').click()
    assert result.value.status == 201
    created = result.value.json()
    branch = created['branch']
    assert branch.startswith('web/admin-') and created['previous_head'] == newest
    expect(card.get_by_role('status')).to_contain_text(created['commit_id'][:8])
    git('fetch', '-q', repo, branch)
    assert git('rev-parse', 'FETCH_HEAD^') == newest
    assert git('ls-tree', 'FETCH_HEAD', 'version.py').startswith('100755 blob ')
    assert subprocess.check_output(['git', '-C', str(work), 'show', 'FETCH_HEAD:version.py']) == (
        b'def version():\r\n    return 17\r\n# merged')
    assert not git('status', '--porcelain')
    git('checkout', '-q', '--detach', 'FETCH_HEAD')
    button('edit').click()
    field.press('Control+End')
    page.keyboard.insert_text(' more')
    message.fill('Follow-up')
    capture('editor-390')
    advanced = push(4, branch)
    button('commitToCurrentBranch').click()
    expect(dialog).to_contain_text(advanced[:8])
    button('useLatest').click()
    button('adoptLatest').click()
    expect(dialog).to_have_count(0)
    expect(card).to_contain_text('return 4')
    assert {b['name']: b['object_id'] for b in api('repositories/admin/editor/branches', token=admin)['items']} == {
        'main': newest, branch: advanced}
    print('Editor: syntax, replace, draft guard, repeated 409, atomic branch, CRLF, mode and mobile adoption OK')
    page.set_viewport_size(dict(width=1440, height=900))
    button('edit').click()
    tree = card.locator('.j-edit-tree')
    expect(tree).to_be_visible()
    field.press('Control+End')
    page.keyboard.insert_text('# draft')
    (work / notes).write_bytes(b'# Published\n')
    changed = push(5, branch)
    folder = tree.get_by_text('docs', exact=True)
    page.route(source+'tree?*', wrong_commit, times=1)
    folder.click()
    expect(tree.get_by_role('alert')).to_contain_text(m['couldNotLoadDataTryAgain'])
    tree.get_by_role('button', name=m['retry'], exact=True).click()
    page.route(source+'blob?*', lambda r: r.fulfill(json=dict(r.fetch().json(), path='other.txt')), times=1)
    tree.get_by_text('说明 文件.md', exact=True).click()
    expect(card.get_by_role('alert')).to_contain_text(m['couldNotLoadDataTryAgain'])
    expect(field).to_contain_text('# draft')
    tree.get_by_text('说明 文件.md', exact=True).click()
    panel = card.get_by_role('tabpanel')
    expect(panel).to_contain_text('# Release')  # All tabs read from the original base, even after a push.
    other = panel.locator('.cm-content')
    other.press('Control+End')
    page.keyboard.insert_text('draft notes')
    folder.click()
    expect(tree.get_by_text('说明 文件.md', exact=True)).to_have_count(0)
    tab = card.get_by_role('tab', name=notes, exact=True)
    tab.press('ArrowLeft')
    expect(panel).to_contain_text('# draft')
    expect(card.get_by_role('tab', name='version.py', exact=True)).to_be_focused()
    page.keyboard.press('ArrowRight')
    expect(panel).to_contain_text('draft notes')
    expect(tab).to_be_focused()
    other.focus()
    page.keyboard.press('Control+z')
    expect(panel).not_to_contain_text('draft notes')
    page.keyboard.press('Control+y')
    expect(panel).to_contain_text('draft notes')
    expect(other).to_be_focused()
    page.once('dialog', lambda d: d.dismiss())
    card.get_by_role('button', name=m['editCloseFile'].replace('{0}', notes), exact=True).click()
    expect(tab).to_have_attribute('aria-selected', 'true')
    message.fill('Document version')
    card.get_by_label(m['editDescription']).fill('Include release notes')
    card.get_by_role('radio', name=m['editNewBranch']).check()
    card.get_by_role('textbox', name=m['editNewBranch']).fill('updates/docs')
    card.get_by_label(m['editPropose']).check()
    folder.click()
    expect(tree.locator('.j-ed-mod')).to_have_count(2)
    page.get_by_role('button', name=m['switchTheme'], exact=True).click()
    picker.select_option('zh-TW')
    expect(panel).to_contain_text('draft notes')
    expect(card).to_contain_text('+2 −0')
    capture('editor-tabs-1440')
    picker.select_option('zh-CN')
    page.get_by_role('button', name=m['switchTheme'], exact=True).click()
    button('createBranchAndCommit').click()
    expect(dialog).to_contain_text(changed[:8])
    expect(dialog).to_contain_text('1 / 2')
    button('useLatest').click()
    button('editNextFile').click()
    expect(dialog).to_contain_text(notes)
    expect(dialog).to_contain_text('# Published')
    merged.press('Control+End')
    page.keyboard.insert_text(' adjusted')
    button('editPrevFile').click()
    expect(merged).to_contain_text('return 5')
    button('editNextFile').click()
    expect(merged).to_contain_text('draft notes adjusted')
    with page.expect_response(url) as combined:
        button('submitMerged').click()
    assert combined.value.status == 201 and combined.value.json()['previous_head'] == changed
    pr = page.get_by_role('dialog', name=m['newPullRequest'])
    expect(pr.locator('select').first).to_have_value('updates/docs')
    expect(pr.locator('select').last).to_have_value(branch)
    expect(pr.locator('input[name=title]')).to_have_value('Document version')
    expect(pr.locator('textarea')).to_have_value('Include release notes')
    with page.expect_response(lambda r: r.url == base + '/api/v1/pull-requests' and r.request.method == 'POST') as opened:
        pr.get_by_role('button', name=m['create'], exact=True).click()
    assert opened.value.status == 201
    created_pr = opened.value.json()
    assert created_pr['source_branch'] == 'updates/docs' and created_pr['target_branch'] == branch
    expect(page).to_have_url(base + '/#/pr/' + created_pr['id'])
    page.goto(base + '/#/r/admin~editor')
    page.get_by_label(m['currentBranch'], exact=True).select_option('updates/docs')
    page.get_by_text('docs', exact=True).click()
    page.get_by_text('说明 文件.md', exact=True).click()
    expect(card).to_contain_text('draft notes adjusted')
    git('fetch', '-q', repo, 'updates/docs')
    assert git('rev-parse', 'FETCH_HEAD^') == changed
    assert git('show', 'FETCH_HEAD:version.py') == 'def version():\n    return 5'
    assert git('show', 'FETCH_HEAD:' + notes) == '# Release\ndraft notes adjusted'
    assert git('log', '-1', '--format=%B', 'FETCH_HEAD') == 'Document version\n\nInclude release notes'
    button('edit').click()
    field.press('Control+End')
    page.keyboard.insert_text(' final')
    tree.get_by_text('version.py', exact=True).click()
    expect(panel).to_contain_text('return 5')
    other.press('Control+End')
    page.keyboard.insert_text('# final')
    message.fill('One atomic batch')
    with page.expect_response(url) as batch:
        button('commitToCurrentBranch').click()
    assert batch.value.status == 201 and batch.value.json()['previous_head'] == combined.value.json()['commit_id']
    git('fetch', '-q', repo, 'updates/docs')
    assert git('show', 'FETCH_HEAD:' + notes).endswith('adjusted final')
    assert git('show', 'FETCH_HEAD:version.py').endswith('# final')
    assert git('rev-parse', 'FETCH_HEAD^') == combined.value.json()['commit_id']
    assert not errors, errors
    page.set_viewport_size(dict(width=390, height=844))
    print('Editor workspace: pinned tree, tab undo, preview, per-file resolution, PR creation and atomic batch OK')

    page.get_by_label(m['currentBranch'], exact=True).select_option('main')
    add = page.get_by_role('button', name=m['newFile'], exact=True)
    popup = page.get_by_role('dialog', name=m['newFile'], exact=True)
    path = popup.get_by_label(m['workspacePath'])
    workflow = '.jewel/workflows/单元 测试.yml'
    for lang, width in [('en', 360), ('zh-TW', 390), ('zh-CN', 1440)]:
        page.set_viewport_size(dict(width=width, height=850))
        picker.select_option(lang)
        translated = messages[lang]
        trigger = page.get_by_role('button', name=translated['newFile'], exact=True)
        trigger.click()
        field_path = page.get_by_label(translated['workspacePath'])
        expect(field_path).to_be_focused()
        field_path.fill('docs/../outside')
        field_path.press('Enter')
        expect(page.get_by_role('dialog').get_by_role('alert')).to_have_text(
            translated['errors']['invalid repository path'])
        capture('new-file-' + lang)
        page.keyboard.press('Escape')
        expect(trigger).to_be_focused()
    page.get_by_text('docs', exact=True).click()
    add.click()
    expect(path).to_have_value('docs/')
    for occupied in [notes, 'docs', 'data.bin/sub']:
        path.fill(occupied)
        path.press('Enter')
        expect(popup.get_by_role('alert')).to_have_text(m['errors']['file path is occupied'])
    path.fill(workflow)
    path.press('Enter')
    expect(field).to_be_focused()
    expect(tree.get_by_text('单元 测试.yml', exact=True)).to_be_visible()
    expect(card.locator('input[name=editTo]').last).to_be_disabled()
    page.keyboard.insert_text('name: Unit\njobs:\n  test:\n    steps: [{run: echo ok}]\n')
    button('newFile').click()
    expect(path).to_have_value('.jewel/workflows/')
    path.fill(workflow + '/child')
    path.press('Enter')
    expect(popup.get_by_role('alert')).to_have_text(m['errors']['file path is occupied'])
    path.fill('docs/empty.txt')
    path.press('Enter')
    expect(tree.get_by_text('empty.txt', exact=True)).to_be_visible()
    message.fill('Add workflow and empty file')
    card.get_by_role('textbox', name=m['editNewBranch']).fill('updates/checks')
    capture('new-files-1440')
    git('checkout', '-q', '--detach', newest)
    moved = push(6)
    with page.expect_response(url) as stale:
        button('createBranchAndCommit').click()
    assert stale.value.status == 409 and all(i.get('missing') for i in stale.value.json()['items'])
    expect(dialog).to_contain_text(m['editMissing'])
    expect(button('useLatest')).to_be_disabled()
    button('editNextFile').click()
    with page.expect_response(url) as added:
        button('submitMerged').click()
    assert added.value.status == 201 and all(i['create_only'] for i in added.value.request.post_data_json['changes'])
    git('fetch', '-q', repo, 'updates/checks')
    assert git('rev-parse', 'FETCH_HEAD^') == moved
    assert git('show', 'FETCH_HEAD:' + workflow).startswith('name: Unit')
    assert git('cat-file', '-s', 'FETCH_HEAD:docs/empty.txt') == '0'
    direct = dict(branch='updates/checks', expected_head=git('rev-parse', 'FETCH_HEAD'), message='No replacement',
                  author='Editor', author_email='editor@localhost',
                  changes=[dict(path='docs/empty.txt', content='replaced', create_only=True)])
    assert api('repositories/admin/editor/commit', direct, admin, 409)['error'] == 'file path is occupied'
    expect(card).to_contain_text(m['committed'])
    page.set_viewport_size(dict(width=360, height=850))
    add.click()
    path.fill('race.md')
    path.press('Enter')
    expect(field).to_be_focused()
    page.keyboard.insert_text('my draft')
    message.fill('Concurrent add')
    git('checkout', '-q', '--detach', 'FETCH_HEAD')
    (work / 'race.md').write_bytes(b'')
    ahead = push(7, 'updates/checks')
    with page.expect_response(url) as collision:
        button('commitToCurrentBranch').click()
    assert collision.value.status == 409 and collision.value.json()['items'][0]['content'] == ''
    expect(card.get_by_role('alert')).to_have_text(m['draftCollision'].format('race.md'))
    expect(button('commitToCurrentBranch')).to_be_disabled()
    expect(field).to_contain_text('my draft')
    capture('new-file-collision-360')
    button('renameDraft').click()
    rename = page.get_by_role('dialog', name=m['renameDraft'])
    replacement = rename.get_by_label(m['workspacePath'])
    expect(replacement).to_have_value('race.md')
    replacement.fill('race.md/other')
    replacement.press('Enter')
    expect(rename.get_by_role('alert')).to_have_text(m['errors']['file path is occupied'])
    replacement.fill('docs/mine.md')
    ahead = push(8, 'updates/checks')
    replacement.press('Enter')
    expect(rename.get_by_role('alert')).to_have_text(m['recheckDraftPath'])
    expect(rename).to_contain_text(ahead[:8])
    expect(replacement).to_have_value('docs/mine.md')
    replacement.press('Enter')
    expect(field).to_contain_text('my draft')
    expect(message).to_have_value('Concurrent add')
    with page.expect_response(url) as check_again:
        button('commitToCurrentBranch').click()
    assert check_again.value.status == 409 and check_again.value.json()['current_head'] == ahead
    expect(dialog).to_contain_text('docs/mine.md')
    with page.expect_response(url) as renamed:
        button('submitMerged').click()
    assert renamed.value.status == 201 and renamed.value.json()['previous_head'] == ahead
    expect(card).to_contain_text(m['committed'])
    git('fetch', '-q', repo, 'updates/checks')
    assert git('rev-parse', 'FETCH_HEAD^') == ahead and git('cat-file', '-s', 'FETCH_HEAD:race.md') == '0'
    assert git('show', 'FETCH_HEAD:docs/mine.md') == 'my draft'
    add.click()
    path.fill('discarded.md')
    path.press('Enter')
    expect(field).to_be_focused()
    page.once('dialog', lambda d: d.accept())
    button('cancel').click()
    expect(card).to_have_count(0)
    assert git('ls-remote', repo, 'refs/heads/updates/checks').split()[0] == renamed.value.json()['commit_id']
    assert not errors, errors
    print('New files: trilingual paths, nested drafts, empty blobs, concurrent addition and atomic branch CAS OK')

    page.get_by_role('button', name='admin/editor', exact=True).click()
    page.get_by_text('version.py', exact=True).click()
    button('edit').click()
    for lang, width in [('en', 360), ('zh-TW', 375), ('zh-CN', 1440)]:
        page.set_viewport_size(dict(width=width, height=850))
        picker.select_option(lang)
        labels = messages[lang]
        card.get_by_role('button', name=labels['renameFile'], exact=True).click()
        move_dialog = page.get_by_role('dialog', name=labels['renameFile'], exact=True)
        expect(move_dialog.get_by_label(labels['workspacePath'])).to_have_value('version.py')
        capture('move-file-' + lang)
        page.keyboard.press('Escape')
        page.once('dialog', lambda d: d.dismiss())
        card.get_by_role('button', name=labels['delete'], exact=True).click()
        expect(field).to_contain_text('return 8')
    button('renameFile').click()
    dest = move_dialog.get_by_label(m['workspacePath'])
    dest.fill('docs/mine.md')
    dest.press('Enter')
    expect(move_dialog.get_by_role('alert')).to_have_text(m['errors']['file path is occupied'])
    dest.fill('docs/first.py')
    dest.press('Enter')
    button('undoRename').click()
    expect(card.get_by_role('tab', name='version.py', exact=True)).to_have_attribute('aria-selected', 'true')
    button('renameFile').click()
    dest.fill('docs/taken.py')
    dest.press('Enter')
    expect(button('undoRename')).to_be_visible()
    expect(tree.locator('[aria-current=true]')).to_contain_text('taken.py')
    tree.get_by_text('version.py', exact=True).click()
    tree.get_by_text('taken.py', exact=True).click()
    expect(card.get_by_role('tab')).to_have_count(1)
    tree.get_by_text('mine.md', exact=True).click()
    expect(other).to_contain_text('my draft')
    other.press('Control+End')
    page.keyboard.insert_text(' temporary')
    page.once('dialog', lambda d: d.accept())
    button('delete').click()
    expect(card.locator('.cm-deletedChunk')).to_contain_text('my draft')
    button('undoDeletion').click()
    expect(other).to_contain_text('temporary')
    page.once('dialog', lambda d: d.accept())
    button('delete').click()
    message.fill('Move script and delete draft')
    git('checkout', '-q', '--detach', 'FETCH_HEAD')
    (work / 'docs/taken.py').write_bytes(b'not mine\n')
    (work / 'docs/mine.md').write_bytes(b'changed after opening\n')
    push(9, 'updates/checks')
    with page.expect_response(url) as occupied:
        button('commitToCurrentBranch').click()
    assert occupied.value.status == 409
    entry = occupied.value.json()['items'][0]
    assert entry['previous']['path'] == 'version.py' and 'return 9' in entry['previous']['content']
    assert entry['content'] == 'not mine\n' and not entry.get('missing')
    expect(card.get_by_role('alert')).to_have_text(m['draftCollision'].format('docs/taken.py'))
    button('renameFile').click()
    expect(dest).to_have_value('docs/taken.py')
    dest.fill('docs/mine.md/sub')
    dest.press('Enter')
    expect(move_dialog.get_by_role('alert')).to_have_text(m['errors']['file path is occupied'])
    target = 'docs/[v2] script.py'
    dest.fill(target)
    dest.press('Enter')
    expect(message).to_have_value('Move script and delete draft')
    page.set_viewport_size(dict(width=360, height=850))
    button('commitToCurrentBranch').click()
    expect(dialog).to_contain_text(target)
    expect(merged).to_contain_text('return 9')
    button('editNextFile').click()
    expect(dialog).to_contain_text('changed after opening')
    expect(button('submitMerged')).to_be_disabled()
    consent = dialog.get_by_role('checkbox', name=m['confirmLatestDeletion'].format('docs/mine.md'))
    consent.check()
    capture('delete-review-360')
    (work / 'docs/mine.md').write_bytes(b'another edit\n')
    ahead = push(10, 'updates/checks')
    button('submitMerged').click()
    expect(merged).to_contain_text('return 10')
    button('editNextFile').click()
    expect(dialog).to_contain_text('another edit')
    expect(consent).not_to_be_checked()
    expect(button('submitMerged')).to_be_disabled()
    consent.check()
    with page.expect_response(url) as organized:
        button('submitMerged').click()
    assert organized.value.status == 201 and organized.value.json()['previous_head'] == ahead
    expect(card.get_by_role('heading', name=target)).to_be_visible()
    git('fetch', '-q', repo, 'updates/checks')
    assert git('rev-parse', 'FETCH_HEAD^') == ahead
    assert git('ls-tree', 'FETCH_HEAD', 'version.py', 'docs/mine.md') == ''
    assert git('show', 'FETCH_HEAD:docs/taken.py') == 'not mine'
    assert git('rev-parse', 'FETCH_HEAD:'+target) == git('rev-parse', ahead+':version.py')
    assert git('--literal-pathspecs', 'ls-tree', 'FETCH_HEAD', target).startswith('100755 blob ')
    button('edit').click()
    page.once('dialog', lambda d: d.accept())
    button('delete').click()
    message.fill('Remove script')
    with page.expect_response(url) as deletion:
        button('commitToCurrentBranch').click()
    assert deletion.value.status == 201 and deletion.value.request.post_data_json['changes'] == [dict(path=target, content=None)]
    expect(card).to_have_count(0)
    expect(page.get_by_role('status').filter(has_text=deletion.value.json()['commit_id'][:8])).to_be_visible()
    expect(page.get_by_text('docs', exact=True)).to_be_visible()
    assert not git('-C', repo, '--literal-pathspecs', 'ls-tree', 'updates/checks', target)
    assert not errors, errors
    print('Editor: rename, cancel and undo, destination race, two deletion reviews, executable mode and root return OK')


def check_code_search(page, directory, admin):
    api = fixture['api']
    base = api.__globals__['base']
    api('repositories', dict(owner='admin', name='lookup'), admin, 201)
    route = 'repositories/admin/lookup/search'
    repo = directory / 'repos/admin/lookup.git'
    work = directory / 'lookup-work'
    work.mkdir()

    def git(*args):
        return subprocess.check_output(['git', '-C', str(work), '-c', 'user.name=Search',
                                        '-c', 'user.email=search@localhost', *args], text=True).strip()

    git('init', '-q', '-b', 'main')
    git('config', 'core.autocrlf', 'false')
    folder = '文档 [v1]'
    path = folder + '/说明 文件.md'
    needle = '-[版本].*'
    (work / folder).mkdir()
    (work / path).write_bytes(('标题\r\n' * 400 + '🚀' * 75 + needle + ' 发布\r\n').encode())
    (work / 'other').write_bytes((needle + '\r' + 'end' + needle).encode())
    (work / 'binary').write_bytes(needle.encode() + b'\0')
    (work / 'oversize').write_bytes(needle.encode() + b'x' * 1048576)
    (work / 'invalid').write_bytes(needle.encode() + b'\xff')
    git('add', '.')
    git('commit', '-qm', 'index')
    git('push', '-q', repo, 'main')
    head = git('rev-parse', 'HEAD')
    request = dict(branch='main', expected_head=head, query=needle)
    found = api(route, request, admin)
    assert found['skipped'] == 3 and found['scanned'] == 2 and not found['truncated']
    assert [(h['path'], h['line']) for h in found['items']] == [('other', 1), ('other', 2), (path, 401)]
    assert found['items'][-1]['before'] == '…' + '🚀' * 56
    more = api(route, dict(request, query='标题'), admin)
    assert more['truncated'] and len(more['items']) == 100 and more['items'][-1]['line'] == 100
    for invalid in [dict(query='a\nb'), dict(query=' '), dict(query='a'*129), dict(directory='../')]:
        api(route, dict(request, **invalid), admin, 400)
    api(route, dict(request, expected_head='0'*40), admin, 409)
    page.goto(base + '/#/r/admin~lookup')
    page.reload()
    picker = page.locator('select:has(option[value="zh-TW"])')
    picker.select_option('zh-CN')
    page.get_by_text(folder, exact=True).click()
    expect(page.get_by_text('说明 文件.md', exact=True)).to_be_visible()
    for width, height, locale in [(1440, 900, 'zh-TW'), (390, 844, 'en'), (390, 844, 'zh-CN')]:
        page.set_viewport_size(dict(width=width, height=height))
        picker.select_option(locale)
        m = messages[locale]
        trigger = page.get_by_role('button', name=m['codeSearch'], exact=True)
        trigger.click()
        modal = page.get_by_role('dialog', name=m['codeSearch'])
        query = modal.get_by_role('textbox', name=m['codeQuery'])
        expect(query).to_be_focused()
        query.fill('absent')
        query.press('Enter')
        expect(modal.get_by_role('status')).to_contain_text(m['noMatches'])
        query.fill(needle)
        modal.get_by_role('checkbox').check()
        if locale == 'en':
            page.route(base + '/api/v1/' + route, lambda r: r.fulfill(json=found), times=1)
            query.press('Enter')
            expect(modal.get_by_role('alert')).to_contain_text(m['errors']['search_failed'])
            expect(modal.locator('mark')).to_have_count(0)
        with page.expect_response(base + '/api/v1/' + route) as result:
            query.press('Enter')
        assert result.value.headers['cache-control'] == 'private, no-store'
        expect(modal.locator('mark')).to_have_text(needle)
        expect(modal).to_contain_text(path)
        assert modal.evaluate('el=>el.scrollWidth <= el.clientWidth')
        if os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(os.environ['JEWEL_UI_SCREENSHOTS']) / f'search-{locale}-{width}.png')
        if locale != 'zh-CN':
            page.keyboard.press('Escape')
            expect(trigger).to_be_focused()
    (work / path).write_bytes(b'new snapshot\n')
    git('commit', '-qam', 'advance')
    git('push', '-q', repo, 'main')
    modal.locator('mark').click()
    card = page.locator('.j-repo-file')
    expect(card).to_contain_text(m['codeLine'].replace('{0}', '401'))
    expect(card.locator('.cm-content')).to_be_focused()
    page.wait_for_function('s=>String(getSelection())===s', arg=needle, timeout=4000)
    card.get_by_role('button', name=m['edit'], exact=True).click()
    page.wait_for_function('s=>String(getSelection())===s', arg=needle, timeout=4000)
    card.get_by_role('button', name=m['cancel'], exact=True).click()
    trigger.click()
    query.fill(needle)
    query.press('Enter')
    expect(modal.get_by_role('alert')).to_contain_text(m['errors']['search_stale'])
    modal.get_by_role('button', name=m['refresh']).click()
    expect(page.get_by_text(git('rev-parse', 'HEAD')[:8], exact=True)).to_be_visible()
    print('Code search: literal scope, line limits, Unicode, binary skips, pinned jump, stale refresh and trilingual UI OK')


def check_review(page, directory, admin):
    api = fixture['api']
    base = api.__globals__['base']
    api('repositories', dict(owner='admin', name='review'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='review', title='Review'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    repo = directory / 'repos/admin/review.git'
    work = directory / 'work'
    work.mkdir()

    def git(*args):
        return subprocess.check_output(['git', '-C', str(work), '-c', 'user.name=Test',
                                        '-c', 'user.email=test@localhost', *args], text=True).strip()

    git('init', '-q', '-b', 'main')
    git('config', 'core.autocrlf', 'false')
    (work / 'change').write_bytes(b'context\nbefore\n')
    git('add', 'change')
    git('commit', '-qm', 'base')
    target = git('rev-parse', 'HEAD')
    git('push', '-q', repo, 'main')
    (work / 'change').write_bytes(b'context\nvisible after merge\n')
    (work / 'data.bin').write_bytes(b'\0\1\2')
    (work / 'src').mkdir()
    for i in range(197):
        (work / 'src' / f'file {i:03}.py').write_bytes(f'version = {i}\n'.encode())
    large = '测试 文件.txt'
    (work / large).write_bytes(''.join(f'row {i}\n' for i in range(250)).encode())
    git('add', '.')
    git('commit', '-qm', 'work')
    source = git('rev-parse', 'HEAD')
    branch = 'agent/' + run
    git('push', '-q', repo, 'HEAD:refs/heads/' + branch)
    usage = dict(input_tokens=3, output_tokens=4)
    transcript = ''.join(json.dumps(dict(kind=k, run_id=run, data=d)) + '\n' for k, d in (
        ('run.started', dict(prompt='test')), ('message', dict(text='done')),
        ('run.finished', dict(steps=1, usage=usage))))
    files = {'transcript.ndjson': transcript, 'tools.ndjson': '', 'plan.md': 'review snapshot',
             'manifest.json': json.dumps(dict(run_id=run, role='coder')), 'usage.json': json.dumps(usage)}

    def snapshot(**kwargs):
        return api(f'runs/{run}/checkpoints', dict(business_commit=source, **kwargs,
                   files=[dict(path=k, content=v) for k, v in files.items()]), admin, 201)['commit_id']

    first = snapshot()
    body = f'Run {run}\n\nCommit: {source}\n\n[Checkpoint](/api/v1/runs/{run}/checkpoints/{first})'
    pr = api('pull-requests', dict(owner='admin', repository='review', title='Review', body=body,
                                  source_branch=branch, target_branch='main'), admin, 201)['id']
    path = 'pull-requests/' + pr
    assert 'publication' not in api(path, token=admin)  # User-supplied Markdown is insufficient.
    diff = api(path + '/diff', token=admin)
    assert len(diff['files']) == 200 and diff['files'][1]['binary']
    assert diff['files'][-1]['path'] == large and diff['files'][-1]['additions'] == 250
    anchor = dict(path='change', side='target', line=2)
    note = dict(source_oid=source, target_oid=target, decision='comment', body='/hold', anchor=anchor)
    for change in (dict(line=1), dict(line=3), dict(path='data.bin'), dict(side='base'), dict(path='missing')):
        api(path + '/reviews', {**note, 'anchor': {**anchor, **change}}, admin, 422)
    for change in (dict(decision='approve'), dict(decision='request_changes'), dict(body='  ')):
        api(path + '/reviews', {**note, **change}, admin, 422)
    api(path + '/reviews', {**note, 'source_oid': target}, admin, 409)
    assert not api(path + '/reviews', token=admin)['items']
    deleted = dict(note, annotation=dict(severity='info'))
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.execute("CREATE TRIGGER reject_annotation BEFORE INSERT ON audit_log WHEN NEW.event LIKE '%pull_request.reviewed%' BEGIN SELECT RAISE(ABORT,'interrupt'); END")
        db.commit()
        api(path + '/reviews', deleted, admin, 500)
        db.execute('DROP TRIGGER reject_annotation')
        db.commit()
        assert not api(path + '/reviews', token=admin)['items']
    removed = api(path + '/reviews', deleted, admin, 201)
    assert removed['anchor'] == anchor
    assert removed['findings'] == [dict(severity='info', file='change', line=2, message='/hold', suggestion='')]
    assert not api(path + '/merge-pool', token=admin).get('held')
    # Seed only the scheduler's binding and transition in the disposable DB.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO agent_dispatch(run_id,pr_id,phase) VALUES(?,?,'review')", (run, pr))
        db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (run,))
        db.execute("INSERT INTO run_events(run_id,sequence,state,message) SELECT ?,max(sequence)+1,'PrCreated',? "
                   "FROM run_events WHERE run_id=?", (run, json.dumps(dict(kind='agent.published',
                   pull_request_id=pr, source_oid=source)), run))
    files['plan.md'] = 'newer snapshot'
    second = snapshot(expected_commit=first)
    assert api(path, token=admin)['publication']['checkpoint'] == first != second
    page.goto(base + '/#/run/' + run)
    page.locator('.j-run-tabs').get_by_role('button', name=messages['zh-CN']['changes'], exact=True).click()
    viewer = page.locator('.j-diff')
    select = viewer.locator('.j-diff-nav select')
    expect(select.locator('option')).to_have_count(200)
    expect(viewer.locator('.j-diff-file')).to_have_count(6)
    select.select_option(index=199)
    expect(viewer.locator('.j-diff-line')).to_have_count(100)
    expect(viewer.locator('.j-gutter button')).to_have_count(0)
    page.goto(base + '/#/pr/' + pr)
    picker = page.locator('select:has(option[value="zh-TW"])').first
    config = directory / 'fixture.toml'
    original = config.read_text()
    try:
        config.write_text(original + '\n[data]\nreserve_mib=4294967295\n')
        fixture['Provider'].restart()
        page.reload()
        for lang, m in messages.items():
            picker.select_option(lang)
            expect(page.get_by_text(m['errors']['git_storage_full'], exact=True)).to_be_visible()
            expect(page.get_by_role('button', name=m['approveAndMerge'])).to_be_disabled()
            expect(viewer.locator('.j-inline')).to_contain_text('/hold')
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    finally:
        config.write_text(original)
        fixture['Provider'].restart()
    page.reload()
    print('PR low space: readable diff, disabled approval, three localized notices and restored service OK')
    for lang, m in messages.items():
        picker.select_option(lang)
        expect(page.get_by_role('link', name=m['checkpointLabel'] + ' ' + first[:8])).to_be_visible()
        expect(page.get_by_role('button', name=m['approveAndMerge'])).to_be_enabled()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        assert page.locator('.j-review-actions').evaluate('e => getComputedStyle(e).position === "fixed" && e.getBoundingClientRect().bottom <= innerHeight - 60')
    m = messages['zh-CN']
    diff_url = base + '/api/v1/' + path + '/diff'
    approve = page.get_by_role('button', name=m['approveAndMerge'])
    refresh = page.get_by_role('button', name=m['refreshDiff'])
    for change in [dict(pr_id='other'), dict(edit_revision=1), dict(target_branch='other'), dict(source_oid='bad'),
                   dict(path_approvals=dict(items=None)), dict(files=[dict(diff['files'][0], start=9)])]:
        def invalid_diff(route, *, changes=change):
            route.fulfill(json={**diff, **changes})

        page.route(diff_url, invalid_diff, times=1)
        with page.expect_response(diff_url):
            refresh.click()
        expect(page.get_by_role('alert').filter(has_text=m['couldNotLoadDataTryAgain'])).to_be_visible()
        expect(approve).to_be_disabled()
        expect(viewer).to_have_count(0)
    refresh.click()
    expect(approve).to_be_enabled()
    expect(viewer.locator('.j-inline')).to_contain_text('/hold')
    select.select_option(index=199)
    next_lines = viewer.get_by_role('button', name=m['nextLines'])
    next_lines.click()
    next_lines.click()
    last = viewer.locator('.j-diff-line').last
    expect(last).to_contain_text('row 249')
    last.get_by_role('button').click()
    expect(page.get_by_role('button', name=m['approveAndMerge'])).to_be_disabled()
    draft = viewer.get_by_role('textbox').first
    draft.fill('please verify the final row')
    level = viewer.locator('.j-inline select')
    level.select_option('warning')
    suggestion = viewer.get_by_role('textbox').last
    suggestion.fill('界' * 667)
    expect(viewer.get_by_role('button', name=m['send'])).to_be_disabled()
    suggestion.fill('test the boundary\n<code>literal</code>')
    for lang, text in messages.items():
        picker.select_option(lang)
        expect(draft).to_have_value('please verify the final row')
        expect(level).to_have_value('warning')
        expect(level).to_have_accessible_name(text['reviewSeverity'])
        expect(suggestion).to_have_accessible_name(text['reviewSuggestion'])
        expect(suggestion).to_have_value('test the boundary\n<code>literal</code>')
        expect(viewer.get_by_text(text['reviewSuggestionHint'])).to_be_visible()
        assert viewer.locator('.j-inline').evaluate('e => e.scrollWidth <= e.clientWidth + 1')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    review_url = base + '/api/v1/' + path + '/reviews'
    wrong = dict(removed, anchor=dict(path=large, side='target', line=250), body='please verify the final row',
                 findings=[dict(file=large, line=250, severity='warning', message='please verify the final row',
                                suggestion='test the boundary\n<code>literal</code>')])
    page.route(review_url, lambda r: r.fulfill(status=201, json=wrong), times=1)
    viewer.get_by_role('button', name=m['send']).click()
    expect(viewer.get_by_text(m['pullUnconfirmed'])).to_be_visible()
    expect(draft).to_have_value('please verify the final row')
    expect(suggestion).to_have_value('test the boundary\n<code>literal</code>')
    assert api(path + '/reviews', token=admin)['items'] == [removed]
    with page.expect_response(lambda r: r.url == review_url and r.request.method == 'POST') as response:
        viewer.get_by_role('button', name=m['send']).click()
    assert response.value.status == 201
    assert response.value.json()['anchor'] == dict(path=large, side='source', line=250)
    assert response.value.json()['findings'] == [dict(file=large, line=250, severity='warning',
            message='please verify the final row', suggestion='test the boundary\n<code>literal</code>')]
    expect(viewer.locator('.j-inline')).to_contain_text('please verify the final row')
    expect(viewer.locator('.j-inline')).to_contain_text('<code>literal</code>')
    expect(viewer.locator('.j-inline b').first).to_have_text('admin')
    select.select_option(index=0)
    page.locator('.j-anchor').last.click()
    expect(viewer.locator('[data-focus=true]')).to_contain_text('row 249')
    expect(viewer.locator('[data-focus=true]')).to_be_in_viewport()
    assert api(f'runs/{run}', token=admin)['state'] == 'Reviewing'
    select.select_option(index=0)
    if os.getenv('JEWEL_UI_SCREENSHOTS'):
        for w, h in [(1440, 900), (390, 844)]:
            page.set_viewport_size(dict(width=w, height=h))
            page.evaluate('scrollTo(0,0)')
            page.screenshot(path=Path(os.environ['JEWEL_UI_SCREENSHOTS']) / f'pr-{w}.png')
    print('200 files: bounded Run and PR views, binary, UTF-8, inline comments, exact side and navigation OK')
    snapshots = f'runs/{run}/checkpoints/'
    prefix = base + '/api/v1/' + snapshots
    history = api(snapshots + 'history', token=admin)
    saved = api(snapshots + first, token=admin)
    page.route(prefix+'history', lambda r: r.fulfill(json=dict(history, head=first)), times=1)
    page.route(prefix+first, lambda r: r.fulfill(json=dict(saved, commit=second)), times=1)
    page.get_by_role('link', name=m['checkpointLabel'] + ' ' + first[:8]).click()
    panel = page.locator('.j-run-body')
    alert = panel.get_by_role('alert')
    retry = alert.get_by_role('button', name=m['retry'])
    expect(alert).to_contain_text(m['couldNotLoadDataTryAgain'])
    expect(panel.locator('pre')).to_have_count(0)
    with page.expect_response(prefix+'history'):
        retry.click()
    expect(page.get_by_label(m['selectCheckpoint']).locator('option')).to_have_count(2)
    for lang in messages:
        picker.select_option(lang)
        expect(alert).to_contain_text(messages[lang]['couldNotLoadDataTryAgain'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    for broken in [dict(saved, run_id='wrong'), dict(saved, files={**saved['files'], 'usage.json': '{}'}),
                   dict(saved, files={**saved['files'], 'tools.ndjson': 'wrong'}),
                   dict(saved, files={**saved['files'], 'manifest.json': '{'})]:
        page.route(prefix+first, lambda r, *, value=broken: r.fulfill(json=value), times=1)
        with page.expect_response(prefix+first):
            retry.click()
        expect(alert).to_contain_text(m['couldNotLoadDataTryAgain'])
        expect(panel.locator('pre')).to_have_count(0)
    retry.click()
    expect(panel.get_by_text('review snapshot', exact=True)).to_be_visible()
    page.get_by_label(m['selectCheckpoint']).select_option(second)
    expect(panel.get_by_text('newer snapshot', exact=True)).to_be_visible()
    page.get_by_label(m['selectCheckpoint']).select_option(first)
    print('Checkpoints: private head, exact commit and Run, corrupt files, three locales and local retry OK')
    for _ in range(2):
        expect(page.get_by_label(m['selectCheckpoint'])).to_have_value(first)
        expect(page.get_by_text('review snapshot', exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if not _:
            page.reload()
    page.go_back()
    page.get_by_role('textbox', name=m['reviews']).fill('approved revision')
    sent = []

    def missing_review(route):
        if route.request.method == 'POST':
            sent.append('review')
            approval = {k: v for k, v in removed.items() if k not in ('anchor', 'findings')}
            route.fulfill(status=201, json=dict(approval, body='approved revision', decision='approve'))
        else:
            sent.append('read')
            route.continue_()

    def unexpected_merge(route):
        sent.append('merge')
        route.abort()

    merge_url = base + '/api/v1/' + path + '/merge'
    page.route(merge_url, unexpected_merge)
    page.route(review_url, missing_review, times=2)
    page.get_by_role('button', name=m['approveAndMerge']).click()
    expect(page.get_by_text(m['pullUnconfirmed'])).to_be_visible()
    expect(page.get_by_role('textbox', name=m['reviews'])).to_have_value('approved revision')
    assert sent == ['review', 'read']
    page.unroute(merge_url, unexpected_merge)
    page.get_by_role('button', name=m['approveAndMerge']).click()
    expect(page.get_by_role('heading', name=m['reviewedChanges'])).to_be_visible()
    merged = api(f'runs/{run}', token=admin)
    assert merged['state'] == 'Merged' and not merged['can_control']
    api(f'runs/{run}/takeover', {}, admin, 409)
    api(f'runs/{run}/transition', dict(state='Cancelled'), admin, 409)
    git('--git-dir=' + str(repo), 'update-ref', '-d', 'refs/heads/' + branch)
    page.reload()
    expect(viewer).to_contain_text('+visible after merge')
    expect(viewer.locator('.j-inline')).to_contain_text('/hold')
    expect(viewer.locator('.j-gutter button')).to_have_count(0)
    assert m['olderVersion'].strip() not in page.locator('main').inner_text()
    diff = api(path + '/diff', token=admin)
    assert (diff['source_oid'], diff['target_oid']) == (source, target)
    assert diff['merge_oid'] == git('--git-dir=' + str(repo), 'rev-parse', 'main')
    actor = api('auth/me', token=admin)['identity']['user']['id']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        actions = [json.loads(row[0]) for row in db.execute(
            'SELECT event FROM audit_log WHERE event LIKE ? ORDER BY id', ('%' + pr + '%',))]
        assert sum(bool(a.get('inline')) for a in actions) == 2
        review, merge = [a for a in actions if a.get('event') in ('pull_request.reviewed', 'pull_request.merged')
                         and not a.get('inline')]
        assert review['decision'] == 'approve' and review['actor'] == merge['actor'] == actor
        assert (review['source_oid'], review['target_oid'], merge['merge_oid']) == (source, target, diff['merge_oid'])
        assert [a['severity'] for a in actions if a.get('inline')] == ['info', 'warning']
        assert all(text not in json.dumps(actions) for text in ('approved revision', 'please verify the final row', 'test the boundary'))
    print('Mobile review, signed-in pinned checkpoint, merge and historical diff after branch deletion OK')
    # Exercise the renderer with current and stale independent reports only after the real merge.
    findings = [dict(severity='info', file='not-in-patch', line=1, message='outside', suggestion=''),
                dict(severity='warning', file=large, line=249, message='inspect row', suggestion='review output')]
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT OR IGNORE INTO users(id,username,display_name,kind) VALUES "
                   "('system:reviewer','jewel[reviewer]','Jewel Reviewer','agent')")
        for oid in [target, source]:
            report = dict(findings=findings, confidence=0.92, verdict='escalate')
            db.execute("INSERT INTO reviews(id,pull_request_id,reviewer,decision,body) VALUES "
                       "(?,?,'jewel[reviewer]','escalate',?)", (oid, pr, json.dumps(report)))
            db.execute("INSERT INTO review_revisions VALUES (?,'system:reviewer',?,?)", (oid, oid, target))
    page.reload()
    expect(page.get_by_text(m['reviewConfidence'].replace('{0}', '92'))).to_have_count(2)
    expect(page.get_by_text(m['olderVersion'].strip(), exact=False)).to_have_count(1)
    locations = page.locator('.j-finding-group .j-anchor')
    expect(locations).to_have_count(2)
    locations.first.click()
    expect(viewer.locator('[data-focus=true]')).to_contain_text('row 248')
    expect(viewer.locator('.j-finding')).to_have_count(2)
    expect(viewer.locator('[data-focus=true] .j-finding')).to_contain_text('review output')
    locations.last.click()
    expect(viewer.get_by_text(m['outsideDiff'])).to_be_in_viewport()
    print('Review report fixtures: severity groups, current-only jump, missing location and suggestion OK')

    # A real divergent branch has one edit/edit and one add/add conflict.
    git('checkout', '-qb', 'diverged', target)
    (work / 'change').write_bytes(b'context\nother edit\n')
    (work / large).write_bytes(b'other addition\n')
    git('add', '.')
    git('commit', '-qm', 'conflicting edits')
    git('push', '-q', repo, 'diverged')
    conflict = api('pull-requests', dict(owner='admin', repository='review', title='Divergent histories',
                   source_branch='diverged', target_branch='main'), admin, 201)['id']
    path = 'pull-requests/' + conflict
    preview = api(path + '/diff', token=admin)
    assert preview['path_approvals'] == {'conflict': True, 'paths': ['change', large]}
    assert preview['source_oid'] == git('rev-parse', 'HEAD') and preview['target_oid'] == diff['merge_oid']
    page.goto(base + '/#/pr/' + conflict)
    for lang, width in [('en', 360), ('zh-TW', 1440), ('zh-CN', 375)]:
        m = messages[lang]
        page.set_viewport_size(dict(width=width, height=844))
        picker.select_option(lang)
        panel = page.get_by_role('region', name=m['terms']['mergeconflict'])
        expect(panel).to_contain_text(m['resolveBeforeMerge'])
        expect(panel).to_contain_text(m['conflictPreview'])
        approve = page.get_by_role('button', name=m['approveAndMerge'], exact=True)
        expect(approve).to_be_disabled()
        expect(page.get_by_role('combobox', name=m['mergeMethod'])).to_be_disabled()
        field = page.get_by_role('textbox', name=m['reviews'], exact=True)
        comment = page.get_by_role('button', name=m['comment'], exact=True)
        field.fill('  /hold  ')
        expect(comment).to_be_disabled()
        expect(page.get_by_text(m['reservedReviewCommand'])).to_be_visible()
        for name in [large, 'change']:
            link = panel.get_by_role('button', name=name, exact=True)
            if width < 820:
                assert link.bounding_box()['height'] >= 44
            link.click()
            heading = viewer.locator('h3').filter(has_text=name).first
            expect(heading).to_be_focused()
            expect(heading).to_be_in_viewport()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    field.fill('Please check both conflict resolutions.')
    with page.expect_response(lambda r: r.url == base + '/api/v1/' + path + '/reviews' and r.request.method == 'POST') as sent:
        comment.click()
    assert sent.value.status == 201
    expect(field).to_have_value('')
    item, = api(path + '/reviews', token=admin)['items']
    assert item['decision'] == 'comment' and not item.get('anchor') and item['source_oid'] == preview['source_oid']
    assert item['target_oid'] == preview['target_oid'] and item['body'] == 'Please check both conflict resolutions.'
    assert api(path, token=admin)['state'] == 'open'
    assert git('--git-dir=' + str(repo), 'rev-parse', 'main') == preview['target_oid']
    git('fetch', '-q', repo, 'main')
    git('merge', '-q', '-X', 'ours', '--no-edit', 'FETCH_HEAD')
    git('push', '-q', repo, 'diverged')
    page.get_by_role('button', name=m['refreshDiff']).click()
    expect(approve).to_be_enabled()
    expect(panel).to_have_count(0)
    expect(page.get_by_text(m['olderVersion'].strip(), exact=False)).to_have_count(1)
    print('PR conflicts: trilingual cross-page jumps, blocked approval, comment only and updated heads OK')

    chunks = ROOT / 'web/dist/_next/static/chunks'
    panel_script, = [f.name for f in chunks.glob('*.js') if b'j-review-actions' in f.read_bytes()]
    assert panel_script not in (ROOT / 'web/dist/index.html').read_text(encoding='utf8')
    url = base + '/_next/static/chunks/' + panel_script + '*'
    page.route(url, lambda r: r.fulfill(status=404, body=''))
    page.reload()
    alert = page.get_by_role('alert').filter(has_text=m['pageLoadFailed'])
    expect(alert).to_be_visible(timeout=10000)
    page.locator('main nav a[href="#/repos"]').click()
    expect(page.get_by_role('link', name=m['importRepositories'], exact=True)).to_be_visible()
    page.unroute(url)
    page.go_back()
    page.reload()
    expect(approve).to_be_enabled()
    print('Deferred PR: missing chunk leaves navigation available, reload recovers the same PR OK')


def check_imports(playwright):
    imports = runpy.run_path(str(ROOT / 'scripts/test-import.py'))
    forge, pat, api = imports['Forge'], imports['PAT'], imports['api']
    with imports['oauth']['instance'](forge, extra_secrets=[pat]) as (directory, admin, _):
        forge.src = imports['fixture'](directory)
        base = api.__globals__['base']
        root = base + '/api/v1/import-jobs'
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=820, height=900))
            page.set_default_timeout(9000)
            page.goto(base)
            page.evaluate('v=>localStorage.setItem("jewel_token",v)', admin)
            page.reload()
            page.locator('aside nav').wait_for(state='attached')
            m = messages['zh-CN']
            errors, writes = [], []
            page.on('pageerror', lambda e: errors.append(str(e)))
            page.on('request', lambda r: writes.append(r.url) if r.method == 'POST' and
                    (r.url == root or r.url.endswith('/cancel')) else None)
            def button(key):
                return page.get_by_role('button', name=m[key], exact=True)
            def widths(key):
                for lang, width in [('en', 360), ('zh-TW', 375), ('zh-CN', 820)]:
                    page.set_viewport_size(dict(width=width, height=844))
                    page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
                    expect(page.get_by_role('heading', name=messages[lang][key], exact=True)).to_be_visible()
                    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            def setup(name):
                token.fill(pat)
                button('findRepositories').click()
                page.locator('fieldset label').filter(has_text='one').get_by_role('checkbox').check()
                button('next').click()
                page.get_by_label(m['destinationRepository'], exact=True).fill(name)
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            token = page.locator('main input[type=password]')
            page.route(root, lambda r: r.fulfill(json=dict(items=[{}])), times=1)
            page.goto(base + '/#/imports')
            expect(page.get_by_text(m['couldNotLoadDataTryAgain'], exact=True)).to_be_visible()
            button('refresh').click()
            page.route(root+'/discover', lambda r: r.fulfill(json=dict(items=[{}])), times=1)
            token.fill(pat)
            button('findRepositories').click()
            expect(page.get_by_text(m['couldNotLoadDataTryAgain'], exact=True)).to_be_visible()
            setup('web-import')
            def changed(route):
                preview = route.fetch().json()
                preview['items'][0]['name'] = 'wrong-name'
                route.fulfill(json=preview)
            page.route(root+'/preview', changed, times=1)
            button('generatePreview').click()
            expect(page.get_by_text(m['importPlanChanged'], exact=True)).to_be_visible()
            button('generatePreview').click()
            page.route(root, lambda r: r.fulfill(status=409, json=dict(error='changed')), times=1)
            button('confirmImport').click()
            expect(page.get_by_text(m['importPlanChanged'], exact=True)).to_be_visible()
            button('generatePreview').click()
            def damaged(route):
                response = route.fetch()
                assert response.status == 202
                route.fulfill(status=202, json=dict(response.json(), confirmation='0'*64))
            page.route(root, damaged, times=1)
            button('confirmImport').click()
            expect(page.get_by_text(m['importUnconfirmed'], exact=True)).to_be_visible()
            expect(token).to_have_value('')
            expect(token).to_be_disabled()
            assert writes == [root, root] and len(api('import-jobs', token=admin)['items']) == 1
            button('refresh').click()
            link = page.locator('main a[href^="#/imports/"]')
            link.click()
            view = page.get_by_role('link', name=m['viewRepository'])
            expect(view).to_have_attribute('href', '#/r/admin~web-import', timeout=18000)
            widths('importReport')
            path = root+'/'+page.url.split('/')[-1]
            def bad_report(route):
                report = route.fetch().json()
                report['items'][0]['item']['job_id'] = str(uuid4())
                route.fulfill(json=report)
            page.route(path, bad_report, times=1)
            page.reload()
            expect(page.get_by_text(m['couldNotLoadDataTryAgain'], exact=True)).to_be_visible()
            expect(view).to_have_count(0)
            button('refresh').click()
            page.get_by_role('link', name=m['backToImports'], exact=True).click()
            forge.retry_after, forge.pause = 15, True
            page.get_by_role('button', name='Gitee', exact=True).click()
            setup('cancel-test')
            button('generatePreview').click()
            def wrong_task(route):
                row = api('import-jobs', token=admin)['items'][0]
                frame = json.dumps(dict(row, id=str(uuid4()), sequence=1, cursor='foreign'))
                route.fulfill(content_type='text/event-stream', body=f'id: 1\ndata: {frame}\n\n')
            page.route(root+'/*/events', wrong_task, times=1)
            button('confirmImport').click()
            expect(page.get_by_text(m['streamRetrying'], exact=True)).to_be_visible()
            with page.expect_request(root+'/*/events') as reconnect:
                expect(page.get_by_text('foreign', exact=False)).to_have_count(0)
            assert reconnect.value.headers['last-event-id'] == '0'
            widths('importProgress')
            page.once('dialog', lambda dialog: dialog.accept())
            button('cancelImport').click()
            expect(page.get_by_role('heading', name=m['importReport'], exact=True)).to_be_visible()
            assert api('import-jobs', token=admin)['items'][0]['state'] == 'cancelled'
            assert len(writes) == 4 and writes[-1].endswith('/cancel') and not errors
            assert not page.evaluate('p=>[localStorage,sessionStorage].some(s=>JSON.stringify(s).includes(p))', pat)
            forge.pause = False
            oauth = imports['oauth']
            for source in ('github', 'gitee'):
                oauth['configure'](source, admin)
                api('oauth/finish', oauth['begin'](source, admin), admin)
            page.get_by_role('link', name=m['backToImports'], exact=True).click()
            for lang in ('en', 'zh-TW', 'zh-CN'):
                page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
                expect(page.get_by_text(messages[lang]['importGitHubWrite'], exact=True)).to_be_visible()
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            def upgrade(provider, label, history, damaged=False):
                def redirect(route):
                    params = oauth['authorize'](route.request.url, history=history)
                    route.fulfill(status=302, headers={'location': base+f'/oauth/{provider}/callback?'+urlencode(params)})
                page.route('https://'+provider+'.com/**', redirect, times=1)
                if history:
                    button_history.check()
                with page.expect_response(base+'/api/v1/oauth/finish') as finish:
                    page.get_by_role('button', name=m['requestImportGrant'].format(label), exact=True).click()
                assert finish.value.status == 200
                if damaged:
                    expect(page.get_by_text(m['authorizationFailed'], exact=True)).to_be_visible()
                    assert page.evaluate('localStorage.getItem("jewel_token")') == admin
                else:
                    expect(button('useImportGrant')).to_be_visible()
                assert page.url == base+'/#/imports?provider='+provider
                assert page.evaluate('sessionStorage.getItem("jewel_oauth_browser")') is None
                assert not page.evaluate('p=>[localStorage,sessionStorage].some(s=>JSON.stringify(s).includes(p))', oauth['ACCESS'])
            button_history = page.get_by_role('checkbox', name=m['includePullRequestsIssuesAndComments'], exact=True)
            def damaged_receipt(route):
                receipt = route.fetch().json()
                receipt['authorization'].update(damage)
                route.fulfill(json=receipt)
            for damage in (dict(external_id='99'), dict(expires=1)):
                page.route(base+'/api/v1/oauth/finish', damaged_receipt, times=1)
                upgrade('github', 'GitHub', False, damaged=True)
                if 'external_id' in damage:
                    page.reload()
                    button('discardImportGrant').click()
                    expect(button_history).to_be_visible()
            def duplicate_grant(route):
                grant, = route.fetch().json()['items']
                route.fulfill(json=dict(items=[grant, dict(grant, provider='gitee')]))
            page.route(base+'/api/v1/import-authorizations', duplicate_grant, times=1)
            page.reload()
            expect(page.locator('main').get_by_role('alert')).to_contain_text(m['couldNotLoadDataTryAgain'])
            expect(button('useImportGrant')).to_have_count(0)
            button('retry').click()
            expect(button('useImportGrant')).to_be_visible()
            # Recover the real authorization via the authenticated list, never
            # by reusing the code. Expire both an idle and a selected grant.
            for selected in (False, True):
                with closing(sqlite3.connect(directory/'jewel.db')) as db, db:
                    db.execute('UPDATE import_grants SET expires=unixepoch()+4')
                page.reload()
                expect(button('useImportGrant')).to_be_visible()
                token.fill(pat)
                if selected:
                    button('useImportGrant').click()
                    expect(token).to_have_count(0)
                expect(page.locator('main').get_by_role('alert')).to_contain_text(
                    m['authorizationWasCancelledOrExpiredTryAgain'], timeout=7500)
                if not selected:
                    button('retry').click()
                    expect(token).to_have_value(pat)
                else:
                    expect(token).to_have_value('')
                    expect(button('findRepositories')).to_be_disabled()
                expect(button_history).to_be_visible()
                if not selected:
                    upgrade('github', 'GitHub', False)
            upgrade('github', 'GitHub', True)
            def lose_revoke(route):
                assert route.fetch().status == 204
                route.fulfill(status=200, json={})
            page.route(base+'/api/v1/import-authorizations/*/revoke', lose_revoke, times=1)
            button('discardImportGrant').click()
            expect(page.locator('main').get_by_role('alert')).to_contain_text(m['oauthUnconfirmed'])
            expect(button('useImportGrant')).to_have_count(0)
            button('retry').click()
            expect(button_history).to_be_visible()
            page.get_by_role('button', name='Gitee', exact=True).click()
            upgrade('gitee', 'Gitee', False)
            grant, = api('import-authorizations', token=admin)['items']
            token.fill(pat)
            button('useImportGrant').click()
            expect(token).to_have_count(0)
            with page.expect_request(root+'/discover') as discover:
                button('findRepositories').click()
            assert discover.value.post_data_json == dict(provider='gitee', grant=grant['id'])
            page.locator('fieldset label').filter(has_text='one').get_by_role('checkbox').check()
            button('next').click()
            expect(button_history).to_be_disabled()
            expect(button_history).not_to_be_checked()
            page.get_by_label(m['destinationRepository'], exact=True).fill('oauth-web')
            button('generatePreview').click()
            button('confirmImport').click()
            expect(view).to_have_attribute('href', '#/r/admin~oauth-web', timeout=18000)
            assert not api('import-authorizations', token=admin)['items'] and not errors
            print('Import OAuth: translated permissions, TLS round trips, lost revoke, code-only grant, private Git publication OK')
            print('Imports: TLS, rejected stale preview, lost receipt, report recovery, SSE identity, cancellation and mobile OK')
        finally:
            browser.close()


def check_imported_history(page, directory, admin):
    api = fixture['api']
    base = api.__globals__['base']
    repo = api('repositories', dict(owner='admin', name='archives'), admin, 201)['repository']['id']
    pr, note = str(uuid4()), str(uuid4())
    original = 'https://github.com/example/archives/pull/8'
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("""INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch,state)
                      VALUES(?,?,'Archive','Archived patch','gone','main','merged')""", (pr, repo))
        db.executemany("""INSERT INTO import_origins(local_id,repository_id,kind,source_id,source_provider,
                          original_number,source_url,original_login) VALUES(?,?,?,?,'github','8',?,'writer')""",
                       [(pr, repo, 'pr', '8', original), (note, repo, 'review', '402', original)])
        db.execute("INSERT INTO import_notes VALUES(?,?,'Archived review',CURRENT_TIMESTAMP,?)",
                   (note, pr, json.dumps(dict(state='APPROVED', path='src/' + 'x'*120, line=3))))
    path = 'pull-requests/' + pr + '/history'
    history = api(path, token=admin)
    item, = history['items']
    assert item['id'] == note
    endpoint = base + '/api/v1/' + path
    unexpected = []

    def observe(request):
        if '/pull-requests/'+pr+'/' in request.url and (request.url.endswith('/diff') or request.method != 'GET'):
            unexpected.append(request.method)

    page.on('request', observe)
    try:
        page.set_viewport_size(dict(width=360, height=820))
        page.locator('select:has(option[value="zh-TW"])').first.select_option('zh-CN')
        m = messages['zh-CN']
        page.reload()
        search = page.get_by_role('combobox', name=m['globalSearch'])
        search.click()
        search.fill('admin/archives  gone main')
        expect(page.locator('#quick-results [aria-selected=true]')).to_have_attribute('href', '#/pr/' + pr)
        search.press('Escape')
        retry = page.get_by_role('alert').get_by_role('button', name=m['retry'], exact=True)
        for i, result in enumerate([dict(history, pr_id=note), dict(history, items=[dict(item, pull_request_id=note)]),
                                    dict(history, items=[item, item]), dict(history, items=[dict(item, detail='{')])]):
            page.route(endpoint, lambda route, _request, value=result: route.fulfill(json=value), times=1)
            with page.expect_response(endpoint):
                if i:
                    retry.click()
                else:
                    page.goto(base + '/#/pr/' + pr)
            expect(retry).to_be_visible()
            expect(page.get_by_text('Archived review', exact=True)).to_have_count(0)
        retry.click()
        expect(page.get_by_text('Archived review', exact=True)).to_be_visible()
        for lang in ('en', 'zh-TW', 'zh-CN'):
            page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
            labels = messages[lang]
            expect(page.get_by_role('link', name=labels['viewOriginal'])).to_have_attribute('href', original)
            expect(page.get_by_text(labels['forReferenceOnlyTheseReviewsDoNot'])).to_be_visible()
            expect(page.get_by_role('button', name=labels['approveAndMerge'])).to_have_count(0)
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        assert not unexpected
    finally:
        page.remove_listener('request', observe)
    print('Imported PR: stale history, malformed notes, local retry, trilingual archive and no live diff OK')


def check_offline_app(page):
    base = fixture['api'].__globals__['base']
    url = base + '/#/settings'
    page.goto(url)
    expect(page.locator('#install-jewel')).to_be_visible()
    page.wait_for_function('!!navigator.serviceWorker.controller')
    worker = page.request.get(base + '/sw.js')
    assert worker.ok and worker.headers['cache-control'] == 'no-cache'
    expect(page.locator('link[rel=manifest]')).to_have_attribute('href', '/manifest.webmanifest')
    manifest = page.request.get(base + '/manifest.webmanifest')
    assert manifest.headers['content-type'].startswith('application/manifest+json')
    app = manifest.json()
    assert app['scope'] == app['start_url'] == '/' and app['display'] == 'standalone'
    icons = dict((item['src'], item['sizes']) for item in app['icons'])
    assert set(icons.values()) == {'192x192', '512x512'}
    icons[page.locator('link[rel=apple-touch-icon]').get_attribute('href')] = '180x180'
    for path, size in icons.items():
        image = page.request.get(base + path)
        assert image.headers['content-type'] == 'image/png' and image.body()[:8] == b'\x89PNG\r\n\x1a\n'
        assert 'x'.join(str(int.from_bytes(image.body()[i:i+4], 'big')) for i in [16, 20]) == size
    # Chrome checks the active manifest and its icons, without installing on the host.
    cdp = page.context.new_cdp_session(page)
    problems = cdp.send('Page.getInstallabilityErrors')['installabilityErrors']
    cdp.detach()
    assert not problems, problems
    assert page.evaluate('caches.keys()') == []
    page.evaluate('localStorage.jewel_theme="dark";localStorage.jewel_locale="zh-TW"')
    try:
        page.context.set_offline(True)
        offline = page.reload()
        assert offline.from_service_worker and offline.status == 503, offline.status
        assert offline.headers['cache-control'] == 'no-store'
        expect(page.locator('h1')).to_have_text(messages['zh-TW']['appOffline'])
        expect(page.locator('html')).to_have_attribute('data-theme', 'dark')
        assert page.url == url and not page.locator('script[src]').count()
        for width, lang in [(1440, 'en'), (390, 'zh-TW'), (360, 'zh-CN')]:
            page.set_viewport_size(dict(width=width, height=900 if width == 1440 else 844))
            page.locator('select').select_option(lang)
            expect(page.locator('h1')).to_have_text(messages[lang]['appOffline'])
            expect(page.get_by_role('button', name=messages[lang]['retry'])).to_be_visible()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            if os.getenv('JEWEL_UI_SCREENSHOTS'):
                page.screenshot(path=Path(os.environ['JEWEL_UI_SCREENSHOTS']) / f'offline-{width}.png')
        assert page.evaluate('''async () => {
            try { await fetch('/api/v1/bootstrap', {cache:'no-store'}); return false }
            catch { return true }
        }''')
        with page.expect_response(lambda r: r.request.is_navigation_request() and r.status == 503):
            page.get_by_role('button').click()
        expect(page.locator('h1')).to_have_text(messages['zh-CN']['appOffline'])
        assert page.evaluate('caches.keys()') == []
    finally:
        page.context.set_offline(False)
    expect(page.locator('#install-jewel')).to_be_visible(timeout=10000)
    assert page.url == url and page.evaluate('caches.keys()') == []
    expect(page.locator('html')).to_have_attribute('lang', 'zh-CN')
    print('Chrome installability, PNG icons, offline navigation, three locales, no private cache and automatic recovery OK')


def check_deferred_login(page, admin, password):
    api = fixture['api']
    base = api.__globals__['base']
    m = messages['zh-CN']
    # A deployment can retire a deferred chunk while the shell is still open.
    chunks = ROOT / 'web/dist/_next/static/chunks'
    # Turbopack may emit the same module in separate import and login chunks.
    panels = [base + '/_next/static/chunks/' + file.name for file in chunks.glob('*.js')
              if b'/api/v1/admin/oauth' in file.read_bytes()]
    assert panels
    for url in panels:
        page.route(url, lambda route: route.fulfill(status=404, body=''))
    page.reload()
    expect(page.get_by_role('alert').filter(has_text=m['pageLoadFailed'])).to_be_visible(timeout=10000)
    page.locator('[autocomplete=current-password]').fill(password)
    page.get_by_role('button', name=m['signIn'], exact=True).click()
    expect(page.locator('aside nav')).to_be_attached()
    for url in panels:
        page.unroute(url)
    check_logout(page, admin)

    fixture['configure']('github', admin)
    api('oauth/finish', fixture['begin']('github', admin), admin)

    def redirect(route):
        params = fixture['authorize'](route.request.url)
        route.fulfill(status=302, headers={'location': base + '/oauth/github/callback?' + urlencode(params)})

    page.route('https://github.com/login/oauth/authorize**', redirect)
    page.reload()
    login = page.get_by_role('button', name=m['providerLogin'].format('GitHub'))

    def excessive_scope(route):
        result = route.fetch().json()
        result['url'] += '&scope=repo'
        route.fulfill(json=result)

    page.route(base + '/api/v1/oauth/start', excessive_scope, times=1)
    login.click()
    expect(page.get_by_text(m['authorizationFailed'], exact=True)).to_be_visible()
    assert page.evaluate('sessionStorage.getItem("jewel_oauth_browser")') is None
    page.route(base + '/api/v1/oauth/finish', lambda r: r.fulfill(json=dict(token='malformed')), times=1)
    with page.expect_response(base + '/api/v1/oauth/finish'):
        login.click()
    expect(page.get_by_text(m['authorizationFailed'], exact=True)).to_be_visible()
    assert page.url == base + '/#/login' and page.evaluate('localStorage.getItem("jewel_token")') is None
    assert page.evaluate('sessionStorage.getItem("jewel_oauth_browser")') is None
    with page.expect_response(base + '/api/v1/oauth/finish') as finish:
        login.click()
    assert finish.value.status == 200
    expect(page.locator('aside nav')).to_be_attached()
    assert page.url == base + '/#/' and page.evaluate('sessionStorage.getItem("jewel_oauth_browser")') is None
    print('Deferred OAuth: password login despite missing chunk, local TLS callback and tab secret removal OK')


def check_oauth_changes(page, admin):
    api = fixture['api']
    base = api.__globals__['base']
    m = messages['zh-CN']
    endpoint = base + '/api/v1/admin/oauth'
    page.route(endpoint, lambda r: r.fulfill(json=dict(items=[{}])), times=1)
    page.goto(base + '/#/admin/users')
    panel = page.get_by_role('region', name=m['thirdPartySignIn'])
    expect(panel.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    github = panel.locator('form').filter(has_text='GitHub')
    secret = github.locator('[name=client_secret]')
    expect(github.locator('[name=client_id]')).to_have_value('demo-github')
    fixture['configure']('github', admin)
    secret.fill(fixture['SECRET'])
    github.locator('button.j-btn-primary').click()
    expect(panel.get_by_role('alert')).to_have_text(m['oauthChanged'])
    expect(secret).to_have_value('')
    expect(secret).to_be_disabled()
    for lang, width in [('en', 360), ('zh-TW', 820), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=844))
        page.locator('select:has(option[value="zh-TW"])').select_option(lang)
        card = page.get_by_role('region', name=messages[lang]['thirdPartySignIn'])
        expect(card.get_by_role('alert')).to_have_text(messages[lang]['oauthChanged'])
        assert card.evaluate('e=>e.scrollWidth <= e.clientWidth && e.getBoundingClientRect().right <= innerWidth')
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    lost = []

    def corrupt(route):
        receipt = route.fetch().json()
        assert receipt['ok'] and receipt['provider'] == 'github'
        lost.append(route.request.url)
        route.fulfill(json=dict(receipt, provider='gitee'))

    page.route(endpoint + '/github', corrupt, times=1)
    page.once('dialog', lambda d: d.accept())
    github.get_by_role('button', name=m['disable'], exact=True).click()
    expect(panel.get_by_role('alert')).to_have_text(m['oauthUnconfirmed'])
    expect(secret).to_be_disabled()
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    expect(github.locator('[name=client_id]')).to_have_value('')
    assert api('oauth/providers')['items'] == []
    github.locator('[name=client_id]').fill('demo-github')
    secret.fill(fixture['SECRET'])
    github.locator('button.j-btn-primary').click()
    expect(github.get_by_role('button', name=m['disable'], exact=True)).to_be_enabled()
    expect(secret).to_have_value('')
    page.goto(base + '/#/settings')
    accounts = page.locator('.j-card').filter(has=page.get_by_role('heading', name=m['linkedAccounts'], exact=True))
    remove = base + '/api/v1/external-identities/github/unlink'
    page.route(remove, corrupt, times=1)
    page.once('dialog', lambda d: d.accept())
    unlink = accounts.get_by_role('button', name=m['unlink']+' GitHub', exact=True)
    unlink.click()
    expect(accounts.get_by_role('alert')).to_have_text(m['oauthUnconfirmed'])
    expect(unlink).to_be_disabled()
    accounts.get_by_role('button', name=m['refresh'], exact=True).click()
    link = accounts.get_by_role('button', name=m['link']+' GitHub', exact=True)
    expect(link).to_be_enabled()
    assert lost == [endpoint + '/github', remove] and not api('external-identities', token=admin)['items']
    token = page.evaluate('localStorage.jewel_token')
    page.route(base + '/api/v1/oauth/finish', lambda r: r.fulfill(json=dict(token='x'*43)), times=1)
    link.click()
    expect(page.get_by_text(m['authorizationFailed'], exact=True)).to_be_visible()
    assert page.evaluate('localStorage.jewel_token') == token
    link.click()
    expect(unlink).to_be_enabled(timeout=10000)
    assert page.evaluate('localStorage.jewel_token') == token and page.url == base + '/#/settings'
    print('OAuth UI: stale credentials, three locales, invalid receipts, re-read, session isolation and real link OK')


def check_logout(page, admin):
    api = fixture['api']
    base = api.__globals__['base']
    page.goto(base + '/#/settings')
    session = page.evaluate('localStorage.getItem("jewel_token")')
    assert session and session != admin
    with page.expect_response(base + '/api/v1/auth/logout') as response:
        page.get_by_role('button', name=messages['zh-CN']['signOutOfThisBrowser']).click()
    assert response.value.status == 204
    page.locator('[autocomplete=current-password]').wait_for()
    assert page.evaluate('localStorage.getItem("jewel_token")') is None
    api('auth/me', token=session, status=401)
    assert api('auth/me', token=admin)['identity']['is_superadmin']
    print('Sign-out revoked only the current browser session OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        # Chrome refuses installation in Playwright's default incognito context.
        # Use a disposable regular profile, never the operator's browser data.
        browser = playwright.chromium.launch_persistent_context('', channel='chrome')
        try:
            page = browser.pages[0] if browser.pages else browser.new_page()
            exercise(page, fixture['api'].__globals__['base'], password)
            check_engine(page, admin)
            check_legacy_job(page, directory, admin)
            check_run_controls(page, directory, admin)
            check_run_panels(page, directory, admin)
            check_worktree(page, directory, admin)
            check_group_history(page, directory, admin)
            check_first_commit(page, directory, admin)
            check_editor(page, directory, admin)
            check_code_search(page, directory, admin)
            check_review(page, directory, admin)
            check_imported_history(page, directory, admin)
            check_webhooks(page)
            check_administration(page, directory, admin)
            check_quick_search(page, admin)
            check_lazy_routes(page)
            check_offline_app(page)
            check_logout(page, admin)
            check_deferred_login(page, admin, password)
            check_oauth_changes(page, admin)
        finally:
            browser.close()
        check_imports(playwright)
