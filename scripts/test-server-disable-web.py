# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline Chrome acceptance for disabling a pinned server without SSH.

Requires a built Jewel with the current UI (JEWEL_TEST_BINARY), OpenSSL,
Chrome, Playwright, Paramiko, cryptography and PyNaCl. JEWEL_UI_SCREENSHOTS
optionally saves masked images of the disposable server cards.
"""
import json
import os
import runpy
import select
import socket
import sqlite3
from contextlib import closing
from pathlib import Path
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright

from registry_fixture import keypair


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
Provider = fixture['Provider']
SIZES = ((1440, 900), (390, 844), (360, 800))
WARNINGS = {'zh-CN': '远端 SSH 密钥可能仍有效', 'zh-TW': '遠端 SSH 金鑰可能仍有效',
            'en': 'may still accept the SSH key'}


def install_key(db, server, markers):
    private, client = keypair()
    markers.append(private.decode().splitlines()[-3])
    sealed = Provider.seal_server_key(server, private)
    db.execute('''INSERT INTO server_keys(server_id,ciphertext) VALUES(?,?)
        ON CONFLICT(server_id) DO UPDATE SET ciphertext=excluded.ciphertext''', (server, sealed))
    return client.fingerprint, sealed


def activate(button):
    button.evaluate("el => el.scrollIntoView({block:'center'})")
    if button.page.viewport_size['width'] < 700:
        button.tap()
    else:
        button.press('Enter')


def inspect_card(card, lang, phase):
    page = card.page
    width = page.viewport_size['width']
    assert card.evaluate('''(el, width) => document.documentElement.scrollWidth <= width &&
        [el, ...el.querySelectorAll('button, input, label, p:not(.truncate), [aria-busy]')].every(node => {
            const box = node.getBoundingClientRect();
            return box.left >= 0 && box.right <= width && node.scrollWidth <= node.clientWidth + 1;
        })''', width), (lang, width, phase)
    assert page.evaluate('''() => {
        const visible = location.href + document.body.innerText;
        return !visible.includes(localStorage.jewel_token) &&
            !(visible + JSON.stringify([localStorage, sessionStorage])).includes('BEGIN OPENSSH PRIVATE KEY');
    }''')
    if phase in ('preview', 'pending') and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
        card.screenshot(path=Path(folder) / f'server-disable-{lang}-{width}-{phase}.png', animations='disabled',
                        mask=[card.locator('p').filter(has_text='SHA256:'), card.get_by_text('@127.0.0.1:')])


def exercise(page, base, db, port, markers, lang, index):
    m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    width = page.viewport_size['width']
    server, name = str(uuid4()), f'offline-{index}'
    host = keypair()[1].fingerprint
    with db:
        db.execute('''INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
            VALUES (?,?,'127.0.0.1',?,'deploy','deploy','local','offline',1,?)''', (server, name, port, host))
        key, sealed = install_key(db, server, markers)

    def verify_storage(pending):
        rows = db.execute('''SELECT name,status,host_key_confirmed,host_key_fingerprint,ciphertext FROM servers
            JOIN server_keys ON server_id=id WHERE id=?''', (server,)).fetchall()
        assert rows == [(name, 'revoking' if pending else 'offline', 1, host, sealed)]
        events = db.execute('''SELECT json_extract(event,'$.phase'), json_extract(event,'$.key'),
            json_extract(event,'$.host_key'), json_extract(event,'$.archives') FROM audit_log
            WHERE json_extract(event,'$.event')='server.revoke' AND json_extract(event,'$.server_id')=?''',
                            (server,)).fetchall()
        assert events == ([('disabled_local', key, host, 0)] if pending else [])

    endpoint = f'{base}/api/v1/servers/{server}/revoke'
    bootstrap = base + '/api/v1/bootstrap'
    requests, expected, errors = [], [], []

    def local_only(route):
        req = route.request
        if not req.url.startswith(base + '/') or (req.method != 'GET' and (req.method != 'POST' or req.url != endpoint)):
            errors.append('unexpected destination or write')
            return route.abort()
        route.continue_()

    def record(req):
        if req.url == endpoint:
            requests.append((req.method, req.post_data_json))

    page.context.route('**/*', local_only)
    page.on('request', record)
    page.on('pageerror', lambda error: errors.append('page error'))
    page.goto(base + '/#/servers')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    card = page.locator('#view .j-card').filter(has=page.get_by_role('heading', name=name, exact=True))
    field = card.get_by_label(m['offboardType'].format(name), exact=True)
    disable = card.locator('[data-disable-local]')
    done = page.get_by_text(m['offboardDone'].format(name), exact=True)

    def button(label):
        return card.get_by_role('button', name=m[label], exact=True)

    def expand():
        expect(card.get_by_text(m['terms']['offline'], exact=True)).to_be_visible()
        activate(button('details'))
        expect(card.get_by_text(m['noProbes'], exact=True)).to_be_visible()
        expect(button('offboardCheck')).to_be_enabled()
        expect(disable).to_have_count(0)

    def preview(pending=False):
        with page.expect_response(endpoint) as event:
            activate(button('offboardResume' if pending else 'offboardCheck'))
        expected.append(('POST', dict(action='check')))
        assert requests == expected and event.value.status == 200
        data = event.value.json()
        assert data == dict(host_key=host, key=key, pending=pending, archives=0)
        expect(field).to_have_value('')
        expect(button('offboardConfirm')).to_be_disabled()
        expect(card.get_by_text(m['offboardImpact'].format(data['archives']), exact=True)).to_be_visible()
        expect(card.locator('code:visible')).to_have_text([host, key])
        if pending:
            expect(disable).to_have_count(0)
            expect(button('offboardDisable')).to_have_count(0)
        else:
            expect(disable).to_have_accessible_name(m['offboardDisable'])
            expect(disable).to_be_disabled()
            expect(card.get_by_text(m['offboardDisableHint'], exact=True)).to_be_visible()
            assert WARNINGS[lang] in m['offboardDisableHint']
        return data

    def submit(data, status, *, lose=False):
        field.fill(name)
        expect(disable).to_be_enabled()
        expect(button('offboardConfirm')).to_be_enabled()
        if width == 1440:
            field.press('Tab')
            expect(button('cancel')).to_be_focused()
            page.keyboard.press('Tab')
            expect(disable).to_be_focused()
        expected.append(('POST', dict(action='disable', confirm=True, name=name, expected=data)))
        reads, receipts = [], []

        def drop_receipt(route):
            response = route.fetch(max_redirects=0, max_retries=0)
            receipts.append((response.status, response.json()))
            route.abort('failed')

        # Hold the actual follow-up GET so an early re-enabled check cannot go unnoticed.
        page.route(bootstrap, lambda route: reads.append(route), times=1)
        with page.expect_request(bootstrap) as read:
            if lose:
                page.route(endpoint, drop_receipt, times=1)
                with page.expect_event('requestfailed', predicate=lambda req: req.url == endpoint) as lost:
                    activate(disable)
                assert lost.value.failure
            else:
                with page.expect_response(endpoint) as sent:
                    activate(disable)
                receipts.append((sent.value.status, sent.value.json()))
        assert read.value.method == 'GET' and requests == expected
        assert len(receipts) == 1 and receipts[0][0] == status
        if status == 200:
            assert receipts[0][1] == dict(phase='disabled_local', key=key)
        if lose or status != 200:
            code = 'key_receipt_unknown' if lose else {403: 'key_receipt_denied', 409: 'revoke_changed'}[status]
            expect(card.get_by_role('alert')).to_have_text(m['errors'][code])
        expect(card.locator('[aria-busy=true]').get_by_role('button', name=m['working'], exact=True)).to_be_disabled()
        expect(button('collapse')).to_be_disabled()
        for control in (field, disable, button('offboardCheck'), button('offboardConfirm'), done):
            expect(control).to_have_count(0)
        verify_storage(status == 200)
        with page.expect_response(bootstrap) as refreshed:
            reads.pop().continue_()
        assert refreshed.value.status == 200 and requests == expected
        return refreshed.value.json()

    def pending_state(snapshot):
        row, = [item for item in snapshot['servers'] if item['id'] == server]
        assert (row['name'], row['status'], row['host_key_fingerprint']) == (name, 'revoking', host)
        expect(card.get_by_text(m['terms']['revoking'], exact=True)).to_be_visible()
        expect(card.get_by_text(m['offboardPending'], exact=True)).to_be_visible()
        assert WARNINGS[lang] in m['offboardPending']
        expect(button('offboardResume')).to_be_enabled()
        for label in ('offboardCheck', 'offboardDisable', 'checkCapabilities', 'checkServerKey', 'editServer',
                      'installNode', 'serverPermissions'):
            expect(button(label)).to_have_count(0)
        expect(disable).to_have_count(0)
        expect(done).to_have_count(0)
        assert requests == expected

    expand()
    preview()
    for wrong in (name.upper(), name + ' '):
        field.fill(wrong)
        expect(disable).to_be_disabled()
        expect(button('offboardConfirm')).to_be_disabled()
    activate(button('cancel'))
    expect(field).to_have_count(0)
    expect(disable).to_have_count(0)
    assert requests == expected
    if width == 1440:
        data = preview()
        try:
            with db:
                db.execute("UPDATE users SET is_superadmin=0 WHERE username='admin'")
            denied = submit(data, 403)
            assert not denied['identity']['is_superadmin'] and not denied['servers']
            expect(page.get_by_text(m['noManagedServers'], exact=True)).to_be_visible()
            expect(card).to_have_count(0)
        finally:
            with db:
                db.execute("UPDATE users SET is_superadmin=1 WHERE username='admin'")
        page.reload()
        expand()
    elif width == 390:
        data = preview()
        with db:
            key, sealed = install_key(db, server, markers)
        snapshot = submit(data, 409)
        assert any(row['id'] == server and row['status'] == 'offline' for row in snapshot['servers'])
        expect(button('offboardCheck')).to_be_enabled()
        expect(disable).to_have_count(0)
        inspect_card(card, lang, 'refused')

    data = preview()
    inspect_card(card, lang, 'preview')
    lose = width == 360 or (lang, width) in (('en', 1440), ('zh-TW', 390))
    pending_state(submit(data, 200, lose=lose))
    if not lose:
        expect(card.get_by_role('alert')).to_have_count(0)
    inspect_card(card, lang, 'readback')
    if index == 2:
        Provider.restart()
    with page.expect_response(bootstrap) as refreshed:
        page.reload()
    pending_state(refreshed.value.json())
    expect(card.get_by_role('alert')).to_have_count(0)
    inspect_card(card, lang, 'pending')
    preview(pending=True)
    field.fill(name)
    expect(button('offboardConfirm')).to_be_enabled()
    expect(disable).to_have_count(0)
    expect(button('offboardDisable')).to_have_count(0)
    inspect_card(card, lang, 'resume')
    activate(button('cancel'))
    expect(button('offboardResume')).to_be_enabled()
    verify_storage(True)
    assert requests == expected and not errors, errors
    print(f'{lang} {width}x{page.viewport_size["height"]}: single local disable, '
          f'{"lost" if lose else "received"} receipt, readback and pending reload OK')


def run(browser, directory, admin, markers):
    base = fixture['api'].__globals__['base']
    # No SSH daemon. Any attempt to dial this loopback port remains queued for detection.
    with socket.socket() as listener, closing(sqlite3.connect(directory / 'jewel.db')) as db:
        listener.bind(('127.0.0.1', 0))
        listener.listen(1)
        for number, lang in enumerate(WARNINGS):
            storage = [dict(name='jewel_token', value=admin), dict(name='jewel_locale', value=lang)]
            for offset, (width, height) in enumerate(SIZES):
                page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                                        is_mobile=width < 700, has_touch=width < 700,
                                        storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                page.set_default_timeout(15000)
                try:
                    exercise(page, base, db, listener.getsockname()[1], markers, lang, number * len(SIZES) + offset)
                    assert not select.select([listener], [], [], 0)[0], 'unexpected SSH connection'
                finally:
                    page.context.close()


if __name__ == '__main__':
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    markers = ['BEGIN OPENSSH PRIVATE KEY']
    with (
        fixture['instance'](extra_secrets=markers, config_text='[probes]\ninterval_seconds = 0\n') as (directory, admin, _),
        sync_playwright() as pw,
    ):
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            run(browser, directory, admin, markers)
        finally:
            browser.close()
