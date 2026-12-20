# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline I3 Chrome acceptance. Run with an embedded-Web Jewel, Playwright,
Chrome, Git, ssh-keygen and OpenSSL. JEWEL_TEST_BINARY overrides the debug binary;
JEWEL_UI_SCREENSHOTS optionally saves masked screenshots. Budget: 180 seconds.

Only the provider, selected storage replies and missing legacy byte evidence
are simulated. Both 507 responses and the Git publication refusal come from Jewel.
"""

import _thread
import base64
import hashlib
import json
import os
import re
import runpy
import secrets
import sqlite3
import ssl
import subprocess
import threading
import time
from contextlib import closing, contextmanager, suppress
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
imports = runpy.run_path(str(ROOT / 'scripts/test-import.py'))
api, git, PAT = imports['api'], imports['git'], imports['PAT']
MIB = 1 << 20
EXCEEDED, UNKNOWN = 'import_quota_exceeded', 'import_quota_unknown'
CONFIG = '[data]\nreserve_mib=32\n[import]\ntotal_mib=1\n'
CASES = [(lang, width, height) for lang in ('zh-CN', 'zh-TW', 'en')
         for width, height in ((1440, 900), (390, 844), (360, 800))]


class Forge(imports['Forge']):
    # Initially underestimate both real Git trees. After publication, give the
    # next preview a plausible estimate that exceeds the remaining allowance.
    size_kib = 5

    def reply(self, value, status=200):
        for row in value if isinstance(value, list) else [value]:
            if isinstance(row, dict) and 'full_name' in row:
                row['size'] = self.size_kib
        super().reply(value, status)


@contextmanager
def browser_tls(directory):
    # The shared fixture terminates forge TLS and binds Jewel on loopback HTTP.
    # Give Chrome its own pinned HTTPS origin, forwarding only to that instance.
    upstream = urlsplit(api.__globals__['base'])
    assert upstream.hostname == '127.0.0.1' and upstream.port
    key, cert = directory / 'web.key', directory / 'web.pem'
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                    '-subj', '/CN=127.0.0.1', '-addext', 'subjectAltName=IP:127.0.0.1',
                    '-keyout', key, '-out', cert], check=True, capture_output=True, timeout=10)
    public = subprocess.run(['openssl', 'pkey', '-in', key, '-pubout', '-outform', 'DER'],
                            check=True, capture_output=True, timeout=5).stdout
    pin = base64.b64encode(hashlib.sha256(public).digest()).decode()
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(cert, key)

    class Relay(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'
        timeout = 15

        def handle(self):
            # Navigation may abort a bootstrap or an auxiliary admin read.
            with suppress(ConnectionError, ssl.SSLEOFError):
                super().handle()

        def log_message(self, *args):
            pass

        def do_GET(self):
            if not self.path.startswith('/') or self.headers.get('Transfer-Encoding'):
                return self.send_error(400)
            body = self.rfile.read(int(self.headers.get('Content-Length', 0)))
            headers = {k: v for k, v in self.headers.items() if k.lower() not in ('host', 'connection')}
            with closing(HTTPConnection(upstream.hostname, upstream.port, timeout=12)) as conn:
                conn.request(self.command, self.path, body or None, headers)
                reply = conn.getresponse()
                data = reply.read()
                self.send_response_only(reply.status)
                for name, value in reply.getheaders():
                    if name.lower() not in ('connection', 'transfer-encoding', 'content-length'):
                        self.send_header(name, value)
                if reply.status not in (204, 304):
                    self.send_header('Content-Length', str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        do_POST = do_GET

    with ThreadingHTTPServer(('127.0.0.1', 0), Relay) as server:
        server.socket = tls.wrap_socket(server.socket, server_side=True, do_handshake_on_connect=False)
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            yield f'https://127.0.0.1:{server.server_port}', pin
        finally:
            server.shutdown()
            thread.join(timeout=2)


def quota(used, reserved):
    return dict(limit_bytes=MIB, used_bytes=used, reserved_bytes=reserved)


def seed(directory, admin):
    assert api('admin/storage', token=admin)['import_quota'] == quota(0, 0)
    api('admin/storage', token=imports['oauth']['STATIC'], status=403)
    Forge.src = imports['fixture'](directory)
    (Forge.src / 'payload.dat').write_bytes(secrets.token_bytes(600 * 1024))
    git(Forge.src, 'add', 'payload.dat')
    git(Forge.src, 'commit', '-m', 'Underestimated Git content')
    selection = [dict(source='https://github.com/' + source, owner='admin', name=name)
                 for source, name in [('writer/one', 'kept'), ('team/two', 'refused')]]
    plan = dict(access=dict(provider='github', pat=PAT), repositories=selection, history=False, collision='fail')
    preview = api('import-jobs/preview', plan, admin)
    assert preview['size_kib'] == 10
    ticket = api('import-jobs', dict(plan, confirmation=preview['confirmation']), admin, 202)
    report = imports['wait']('import-jobs/' + ticket['id'], admin, lambda j: j['state'] not in ('queued', 'running'))
    kept, refused = report['items']
    assert report['job']['state'] == 'failed' and kept['item']['state'] == 'succeeded'
    assert refused['item']['state'] == 'failed' and refused['item']['error'] == EXCEEDED
    assert refused['summary'] is None and refused['retry']['job_id'] is None
    used = kept['summary']['bytes']
    assert MIB // 2 < used < MIB and api('admin/storage', token=admin)['import_quota'] == quota(used, 0)
    Forge.size_kib = 768
    return report


def check_member(browser, base, admin, local_only):
    member = api('admin/members', dict(username='reader'), admin, 201)
    token = api('auth/login', dict(username='reader', password=member['initial_password']))['token']
    api('auth/change-password', dict(username='reader', password=secrets.token_hex(24)), token)
    api('admin/storage', token=token, status=403)
    storage = [dict(name='jewel_token', value=token), dict(name='jewel_locale', value='en')]
    page = browser.new_page(service_workers='block', viewport=dict(width=360, height=800),
                            storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
    page.context.route('**/*', local_only)
    reads = []
    page.on('request', lambda req: reads.append(req.method) if req.url.endswith('/api/v1/admin/storage') else None)
    try:
        m = json.loads((ROOT / 'web/src/i18n/en.json').read_text(encoding='utf8'))
        page.goto(base + '/#/admin')
        expect(page.get_by_text(m['superAdministratorAccessRequired'], exact=True)).to_be_visible()
        expect(page.locator('[data-import-quota], a[href="#/admin"]')).to_have_count(0)
        assert not reads
    finally:
        page.context.close()


@contextmanager
def legacy_summary(directory, item):
    # Simulate an upgraded installation in this disposable database only.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        original, = db.execute('SELECT summary FROM import_results WHERE item_id=?', (item,)).fetchone()
        legacy = json.loads(original)
        assert legacy.pop('bytes') > 0
        update = 'UPDATE import_results SET summary=? WHERE item_id=?'
        with db:
            changed = db.execute(update, (json.dumps(legacy), item))
            assert changed.rowcount == 1
        try:
            yield
        finally:
            with db:
                restored = db.execute(update, (original, item))
                assert restored.rowcount == 1


def activate(control):
    expect(control).to_be_enabled()
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    if control.page.viewport_size['width'] < 700:
        control.tap()
    else:
        control.press('Enter')


def inspect(control, phase=None):
    page = control.page
    expect(control).to_be_visible()
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    assert control.evaluate('''(el, pat) => {
        const text = document.body.innerText;
        return !text.includes(localStorage.jewel_token) &&
            !JSON.stringify([text, location.href, localStorage, sessionStorage]).includes(pat) &&
            document.documentElement.scrollWidth <= innerWidth &&
            [el, ...el.querySelectorAll('p, button, [data-import-quota]')].every(node => {
                const box = node.getBoundingClientRect();
                return box.left >= 0 && box.right <= innerWidth && node.scrollWidth <= node.clientWidth + 1;
            });
    }''', PAT), (phase, page.viewport_size)
    if phase and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
        lang = page.locator('html').get_attribute('lang')
        width = page.viewport_size['width']
        page.screenshot(path=Path(folder) / f'import-quota-{lang}-{width}-{phase}.png', animations='disabled',
                        mask=[page.locator('input[type=password]'), page.get_by_text(re.compile(r'\S+@\S+'))])


def invalid_quotas():
    yield from (None, [], {}, dict(limit_bytes=MIB, used_bytes=0), dict(quota(0, 0), extra=1))
    for field, values in [('limit_bytes', (0, MIB + 1, 2**40 + MIB, str(MIB), None)),
                          ('used_bytes', (-1, None, False, 1.5, 2**53)),
                          ('reserved_bytes', (-1, None, True, '5', 2**53))]:
        for value in values:
            yield {**quota(0, 0), field: value}


def admin_card(page, base, m, used, index):
    url = base + '/api/v1/admin/storage'
    disk = page.get_by_role('region', name=m['dataDisk'], exact=True)
    panel = disk.locator('[data-import-quota]')
    meter = disk.get_by_role('meter', name=m['dataDisk'], exact=True)
    alert = disk.get_by_role('alert')
    refresh = disk.get_by_role('button', name=m['refresh'], exact=True)
    values = {s for s in m.values() if isinstance(s, str)}

    def read(action, simulated=None):
        if simulated is not None:
            page.route(url, lambda route: route.fulfill(json=simulated), times=1)
        with page.expect_response(url) as event:
            action()
        response = event.value
        assert response.status == 200 and response.request.method == 'GET'
        if simulated is None:
            assert response.headers['cache-control'] == 'no-store'
        return response.json()

    def show(sample, state, phase=None):
        expect(meter).to_be_visible()
        expect(alert).to_have_count(0)
        expect(panel).to_have_attribute('data-import-quota', state)
        expect(panel).to_contain_text('1 MiB')
        # Compare against the active catalog without depending on new key names.
        assert panel.locator('b').inner_text() in {s.replace('{0}', '1 MiB') for s in values if '{0}' in s}
        if state == 'unknown':
            expect(panel).not_to_contain_text(re.compile(r'\d B\b'))
        else:
            def amount(n):
                return f'{n // MIB:,} MiB' if n and n % MIB == 0 else f'{n:,} B'

            actual, pending = amount(sample['used_bytes']), amount(sample['reserved_bytes'])
            expect(panel).to_contain_text(actual)
            expect(panel).to_contain_text(pending)
            usage = panel.locator('p').first.inner_text()
            assert usage in {s.replace('{0}', actual).replace('{1}', pending)
                             for s in values if '{0}' in s and '{1}' in s}
        if state != 'available':
            warning = panel.locator('p').last
            expect(warning).to_be_visible()
            assert warning.inner_text() in values
        inspect(disk, phase)

    def click():
        activate(refresh)

    real = read(lambda: page.goto(base + '/#/admin'))
    assert real['import_quota'] == quota(used, 0) and real['reserve_bytes'] == 32 * MIB
    show(real['import_quota'], 'available', 'used')
    # Simulate outstanding estimates, a lowered limit, and an older server.
    for sample, state in [(quota(used, 12345), 'available'), (quota(used, MIB - used), 'full'),
                          (quota(MIB + 73, 24), 'full')]:
        read(click, dict(real, import_quota=sample))
        show(sample, state, 'full' if sample['used_bytes'] > MIB else None)
    read(click, {k: v for k, v in real.items() if k != 'import_quota'})
    expect(panel).to_have_count(0)
    expect(meter).to_be_visible()
    expect(alert).to_have_count(0)
    for bad in list(invalid_quotas())[index::len(CASES)]:
        current = read(click)['import_quota']
        assert current == quota(used, 0)
        show(current, 'available')
        read(click, dict(real, import_quota=bad))
        expect(alert).to_have_text(m['couldNotLoadDataTryAgain'])
        expect(panel).to_have_count(0)
        expect(meter).to_have_count(0)
        inspect(disk)
    restored = read(click)
    assert restored['import_quota'] == quota(used, 0)
    show(real['import_quota'], 'available')

    def unknown():
        current = read(lambda: page.goto(base + '/#/admin'))['import_quota']
        assert current == quota(None, None)
        show(current, 'unknown', 'unknown')
        reloaded = read(page.reload)
        assert reloaded['import_quota'] == current
        show(current, 'unknown')

    return unknown


def rejected(page, base, m, report, code, retry):
    root = base + '/api/v1/import-jobs'
    view = page.locator('#view')
    path = base + '/#/imports'
    if retry:
        path += '/' + report['job']['id']
        page.goto(path)
        item = report['items'][1]['item']['id']
        row = view.locator('section').filter(has_text='admin/refused')
        expect(row.get_by_text(m['errors'][EXCEEDED], exact=True)).to_be_visible()
        expect(view.locator('a[href="#/r/admin~kept"]')).to_be_visible()
        activate(row.locator(f'[data-retry-item="{item}"]'))
        form = row.locator('[data-import-retry]')
        form.locator('input[type=password]').fill(PAT)
        preview, submit = form.locator('[data-retry-preview]'), form.locator('[data-retry-submit]')
    else:
        # The new-import wizard is desktop-only. Retry is also touch accessible.
        page.goto(path)
        form = view

        def button(key):
            return view.get_by_role('button', name=m[key], exact=True)

        view.locator('input[type=password]').fill(PAT)
        activate(button('findRepositories'))
        view.locator('fieldset label').filter(has_text='one').get_by_role('checkbox').check()
        activate(button('next'))
        view.get_by_label(m['destinationRepository'], exact=True).fill('new-import')
        preview, submit = button('generatePreview'), button('confirmImport')
    with page.expect_response(root + '/preview') as event:
        activate(preview)
    response = event.value
    assert response.status == 200 and response.request.method == 'POST'
    result, plan = response.json(), response.request.post_data_json
    assert result['size_kib'] == Forge.size_kib and not result['items'][0]['skip']
    assert plan.get('retry_item') == (item if retry else None)
    expect(form).to_contain_text('768 KiB')
    with page.expect_response(lambda r: r.url == root and r.request.method == 'POST') as event:
        activate(submit)
    response = event.value
    assert response.request.post_data_json == dict(plan, confirmation=result['confirmation']), 'changed submission'
    assert response.status == 507 and response.json()['code'] == code
    assert response.headers['cache-control'] == 'private, no-store'
    alert = form.get_by_role('alert')
    expect(alert).to_have_text(m['errors'][code])
    expect(page).to_have_url(path)
    expect(view).not_to_contain_text(code)
    inspect(alert, code + ('-retry' if retry else '-new'))
    if retry:
        expect(submit).to_have_count(0)
        expect(preview).to_be_enabled()
        page.reload()
        expect(row.get_by_text(m['errors'][EXCEEDED], exact=True)).to_be_visible()
        expect(row.locator('[data-retry-item]')).to_be_enabled()
        expect(row.locator('[data-retry-job], input[type=password]')).to_have_count(0)


def exercise(browser, directory, admin, base, report):
    kept = report['items'][0]
    jobs = api('import-jobs', token=admin)
    errors = []
    root = base + '/api/v1/import-jobs'

    def local_only(route):
        req = route.request
        if not req.url.startswith(base + '/') or PAT in req.url or admin in req.url:
            errors.append('unexpected URL')
            return route.abort()
        if req.url == base + '/api/v1/admin/storage' and req.method != 'GET':
            errors.append('unexpected storage write')
            return route.abort()
        route.continue_()

    check_member(browser, base, admin, local_only)
    for index, (lang, width, height) in enumerate(CASES):
        m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
        storage = [dict(name='jewel_token', value=admin), dict(name='jewel_locale', value=lang)]
        page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                                is_mobile=width < 700, has_touch=width < 700,
                                storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
        page.set_default_timeout(12000)
        page.context.route('**/*', local_only)
        page.on('pageerror', lambda error: errors.append('page error'))
        writes = []
        # Admin audit search also uses POST; count only import requests here.
        def record(req, log=writes):
            if req.method == 'POST' and req.url.startswith(root):
                log.append(req.url)

        page.on('request', record)
        try:
            unknown = admin_card(page, base, m, kept['summary']['bytes'], index)
            expect(page.locator('html')).to_have_attribute('lang', lang)
            expected = [root + '/preview', root]
            if width >= 700:
                rejected(page, base, m, report, EXCEEDED, retry=False)
                assert writes == [root + '/discover', *expected]
                writes.clear()
            rejected(page, base, m, report, EXCEEDED, retry=True)
            assert writes == expected
            with legacy_summary(directory, kept['item']['id']):
                unknown()
                rejected(page, base, m, report, UNKNOWN, retry=True)
            assert writes == expected * 2 and not errors
            assert api('import-jobs', token=admin) == jobs
            assert api('import-jobs/' + report['job']['id'], token=admin) == report
            print(f'{lang} {width}x{height}: quota refresh, simulated storage faults, real 507s and report reload OK')
        finally:
            page.context.close()
    repos = directory / 'repos/admin'
    assert git(repos / 'kept.git', 'rev-parse', 'HEAD') == git(Forge.src, 'rev-parse', 'HEAD')
    assert not any((repos / name).exists() for name in ('refused.git', 'new-import.git'))
    assert api('admin/storage', token=admin)['import_quota'] == quota(kept['summary']['bytes'], 0)


def main():
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1', GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1')
    with imports['oauth']['instance'](Forge, extra_secrets=[PAT], config_text=CONFIG) as (directory, admin, _):
        report = seed(directory, admin)
        with browser_tls(directory) as (base, pin), sync_playwright() as pw:
            browser = pw.chromium.launch(channel='chrome', args=[
                '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
                '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1', '--ignore-certificate-errors-spki-list=' + pin,
            ])
            try:
                exercise(browser, directory, admin, base, report)
            finally:
                browser.close()


if __name__ == '__main__':
    start = time.monotonic()
    timer = threading.Timer(180, _thread.interrupt_main)
    timer.daemon = True
    timer.start()
    try:
        main()
    finally:
        timer.cancel()
    print(f'I3 browser acceptance OK in {time.monotonic() - start:.1f}s (loopback TLS, emulated mobile)')
