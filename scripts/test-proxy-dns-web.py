# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline DNS-01 approval in Chrome. Use a built Jewel for the UI and real sessions."""
import json
import os
import runpy
import secrets
import sys
import time
import traceback
from pathlib import Path
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
SIZES = ((1440, 900), (390, 844), (360, 800))
DNS = 'acme-dns01'
LABEL = 'ACME · DNS-01'
FAILURE = 'acme_dns_failed'
APP = dict(host='app.example', port=8080, tls=True, dns01=True)
OTHER = dict(host='sub.app.example', port=8081, tls=True)
PLAIN = dict(host='plain.example', port=8082, tls=False)
SECOND = dict(host='second.example', port=8083, tls=True, dns01=True)
ENTRIES = [APP, OTHER, PLAIN, SECOND]
CHAIN, KEY = (secrets.token_hex(24) for _ in range(2))


def target(letter):
    return dict(id=str(uuid4()), run_id=str(uuid4()), revision=letter * 40, server_id='fixture-' + letter,
                created_at='2026-12-15 11:10:00', updated_at='2026-12-15 11:12:00',
                state='succeeded', health='healthy', rollback_revision=None)


def pending(entry, deployment):
    return dict(hostname=entry['host'], port=entry['port'], deployment_id=deployment['id'],
                server_id=deployment['server_id'], generation=str(uuid4()), source=DNS,
                enabled=True, current=True, active=False, traffic=None, access=dict(allow=0, deny=0),
                expires=None, last_error=None, failures=0, retry_at=0, upstream_rtt_us=None, probed_at=None)


def rejected(status):
    code = {400: 'bad_request', 403: 'forbidden', 409: 'conflict'}[status]
    return dict(code=code, error=code, message=code, details=dict(http_status=status))


def invalid_entries():
    for value in (False, None, 'true', 1, [], {}):
        yield dict(SECOND, dns01=value)
    yield dict(SECOND, tls=False)
    yield dict(SECOND, host='*.example')
    yield dict(SECOND, host=APP['host'])


class LocalProxy:
    def __init__(self, base, token):
        self.base = base
        self.token = token
        self.url = base + '/api/v1/proxy'
        self.primary, self.alternate = target('a'), target('b')
        self.expose, self.other_expose = [base + '/api/v1/deployments/' + t['id'] + '/expose'
                                          for t in (self.primary, self.alternate)]
        self.config = dict(enabled=True, acme=True, targets=[self.primary, self.alternate], items=[],
                           directory='https://ca.example/directory', suffixes=['example'], global_rps=120,
                           domain_rps=50, hsts_seconds=None)
        self.entries = ENTRIES
        self.denied = False
        self.reads = self.writes = 0
        self.errors = []
        self.approval = None

    def respond(self, route):
        req = route.request
        url = req.url
        if not url.startswith(self.base + '/') or CHAIN in url or KEY in url:
            self.errors.append('non-local request or sensitive URL')
            return route.abort()
        if url in (self.url, self.expose, self.other_expose):
            if req.headers.get('authorization') != 'Bearer ' + self.token:
                self.errors.append('wrong session')
                return route.abort()
            if req.method == 'GET' and req.post_data is None:
                self.reads += 1
                if url == self.url:
                    return route.fulfill(json=self.config)
                if url == self.other_expose:
                    return route.fulfill(json=dict(items=[dict(host=APP['host'], port=8090, tls=True)]))
                if self.denied:
                    return route.fulfill(status=403, json=rejected(403))
                return route.fulfill(json=dict(items=self.entries))
            if url == self.url and req.method == 'POST':
                self.writes += 1
                if self.approval is not None and req.headers.get('content-type') == 'application/json':
                    return self.approve(route)
        elif (req.method == 'GET' and not url.startswith(self.url) and '/expose' not in url
              and '/api/v1/deployments/' not in url):
            return route.continue_()
        self.errors.append('unexpected request, body or duplicate write')
        return route.abort()

    def approve(self, route):
        body, result = self.approval
        self.approval = None
        # Preserve duplicate keys when comparing this flat object. Ignore JSON field order.
        try:
            pairs = json.loads(route.request.post_data or '', object_pairs_hook=list)
        except ValueError:
            pairs = None
        if not isinstance(pairs, list) or len(pairs) != len(body) or any(pair not in pairs for pair in body.items()):
            self.errors.append('unexpected approval body')
            return route.abort()
        if result == 'malformed':
            return route.fulfill(json={'ok': 'true'})
        if result not in ('lost', 200):
            return route.fulfill(status=result, json=rejected(result))
        entry = next(e for e in ENTRIES if e['host'] == body['hostname'])
        self.config['items'].append(pending(entry, self.primary))
        if result == 'lost':
            return route.abort('connectionreset')
        return route.fulfill(json={'ok': True})


def check_layout(view, lang, width, stage=None):
    assert view.evaluate('''(el, width) => innerWidth === width && document.documentElement.scrollWidth <= width &&
        [el, ...el.querySelectorAll('form, section, p, select, button')].every(node => {
            const r = node.getBoundingClientRect();
            return r.left >= -1 && r.right <= width + 1 &&
                (node.tagName === 'SELECT' || node.scrollWidth <= node.clientWidth + 1);
        })''', width), 'horizontal overflow'
    assert view.page.evaluate('''markers => {
        const text = JSON.stringify([location.href, localStorage, sessionStorage, document.body.innerHTML,
            [...document.querySelectorAll('input, textarea')].map(el => el.value)]);
        return markers.every(marker => !text.includes(marker));
    }''', [CHAIN, KEY]), 'custom certificate data retained'
    if stage and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
        view.screenshot(path=Path(folder) / f'proxy-dns-{lang}-{width}-{stage}.png')


def exercise(page, mock, lang, width, bad_entry):
    m = messages[lang]
    view = page.locator('#view')
    form = view.locator('form')
    deployment, domain, source = (form.locator('select').nth(i) for i in range(3))
    dns = form.locator('option[value="acme-dns01"], option[data-dns01]')
    submit = form.locator('button[type=submit]')
    add = view.get_by_role('button', name=m['addDomain'], exact=True)
    refresh = view.get_by_role('button', name=m['refresh'], exact=True)
    alert = view.get_by_role('alert')
    expected_writes = 0

    def activate(control):
        expect(control).to_be_enabled()
        if width < 820:
            control.evaluate('el => el.scrollIntoView({block: "center"})')
            control.tap()
        else:
            control.press('Enter')

    def reload_entries():
        with page.expect_response(mock.expose):
            activate(refresh)
        expect(domain).to_have_value('')
        expect(submit).to_be_disabled()
        expect(dns).to_have_count(0)

    def choose(entry):
        domain.select_option(entry['host'])
        expect(domain.locator('option:checked')).to_contain_text(f"127.0.0.1:{entry['port']}")
        if not entry['tls']:
            expect(source).to_have_count(0)
            expect(submit).to_be_enabled()
            return
        enabled = mock.config['acme']
        expect(source).to_have_value('acme' if enabled else 'custom')
        http = source.locator('option[value=acme]')
        expect(http).to_have_text(m['acmeHttpRequiresPublicPort'])
        expect(source.locator('option[value=custom]')).to_have_text(m['customCertificate'])
        if enabled:
            expect(http).to_be_enabled()
        else:
            expect(http).to_be_disabled()
        if enabled and entry.get('dns01') is True:
            expect(dns).to_have_text(LABEL)
            expect(dns).to_be_enabled()
            source.select_option(value=dns.get_attribute('value'))
            expect(source.locator('option:checked')).to_have_text(LABEL)
            expect(form.locator('textarea, input')).to_have_count(0)
        else:
            expect(dns).to_have_count(0)
        expect(submit).to_be_enabled()

    def send(entry, method, result, **fields):
        nonlocal expected_writes
        assert not mock.errors and mock.writes == expected_writes
        body = dict(hostname=entry['host'], deployment_id=mock.primary['id'], port=entry['port'], source=method, **fields)
        mock.approval = (body, result)
        with page.expect_request(lambda req: req.method == 'POST' and req.url == mock.url):
            activate(submit)
        expected_writes += 1

    def status(entry, key):
        card = view.locator('section').filter(has=page.get_by_role('heading', name=entry['host'], exact=True))
        expect(card.get_by_text(m[key], exact=True)).to_be_visible(timeout=7000)
        row = next(item for item in mock.config['items'] if item['hostname'] == entry['host'])

        def date(field):
            return page.evaluate('''([locale, seconds]) =>
                new Date(seconds * 1000).toLocaleString(locale, {hour12: false})''', [lang, row[field]])

        expiry = m['expiresAt'].format(date('expires')) if row['expires'] else ''
        expect(card.get_by_text(LABEL + expiry, exact=True)).to_be_visible()
        expect(card).not_to_contain_text('HTTP-01')
        expect(card).to_contain_text(f"127.0.0.1:{entry['port']}")
        if key in ('issuanceFailed', 'renewalFailedStillServing'):
            detail = m['errors'][FAILURE] + m['retryAfter'].format(date('retry_at'))
            expect(card.get_by_text(detail, exact=True)).to_be_visible()
            expect(card).not_to_contain_text(FAILURE)
        check_layout(view, lang, width, key if key == 'issuanceFailed' else None)

    page.goto(mock.base + '/#/servers/proxy')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    expect(view.get_by_role('heading', name=m['domainsAndCertificates'], exact=True)).to_be_visible()
    activate(add)
    mock.denied = True
    deployment.select_option(mock.primary['id'])
    expect(alert).to_have_text(m['errors']['forbidden'])
    expect(domain).to_be_disabled()
    expect(submit).to_be_disabled()
    mock.denied = False
    # Keep one good row first: a malformed sibling must invalidate the entire manifest.
    mock.entries = [APP, bad_entry]
    reload_entries()
    expect(alert).to_have_text(m['couldNotLoadDataTryAgain'])
    expect(domain).to_be_disabled()
    expect(domain.locator('option')).to_have_count(1)

    mock.entries = ENTRIES
    reload_entries()
    choose(APP)
    check_layout(view, lang, width, 'selection')
    choose(OTHER)
    choose(APP)
    choose(PLAIN)
    choose(APP)
    with page.expect_response(mock.other_expose):
        deployment.select_option(mock.alternate['id'])
    expect(submit).to_be_disabled()
    choose(dict(host=APP['host'], port=8090, tls=True))
    deployment.select_option(mock.primary['id'])
    choose(APP)

    # Revoke only this exact host, then disable automatic issuance globally.
    unlisted = dict(host=APP['host'], port=APP['port'], tls=True)
    mock.entries = [unlisted, OTHER, PLAIN]
    reload_entries()
    choose(unlisted)
    mock.config['acme'] = False
    reload_entries()
    choose(unlisted)
    expect(form.locator('textarea')).to_have_count(2)
    mock.entries = ENTRIES  # stale capability cannot override the global switch
    reload_entries()
    choose(APP)
    mock.config['acme'] = True
    reload_entries()
    choose(APP)
    source.select_option('custom')
    for name, marker in [('chain', CHAIN), ('key', KEY)]:
        form.locator(f'textarea[name={name}]').fill(marker)
    send(APP, 'custom', 400, chain=CHAIN, private_key=KEY)
    expect(alert).to_have_text(m['errors']['bad_request'])
    check_layout(view, lang, width)
    choose(OTHER)
    send(OTHER, 'acme-http01', 400)
    expect(alert).to_have_text(m['errors']['bad_request'])
    choose(PLAIN)
    send(PLAIN, 'none', 400)
    expect(alert).to_have_text(m['errors']['bad_request'])

    # A policy change after selection must revoke the stale option on a fresh manifest read.
    for code in (400, 403):
        choose(APP)
        mock.entries = [unlisted, OTHER, PLAIN, SECOND]
        with page.expect_response(mock.expose):
            send(APP, DNS, code)
        expect(alert).to_have_text(m['dns01Denied'])
        expect(submit).to_be_disabled()
        expect(domain).to_have_value('')
        check_layout(view, lang, width)
        choose(unlisted)
        mock.entries = ENTRIES
        reload_entries()

    for code, key in [(409, 'theDomainIsTakenOrDeploymentStatus'), ('malformed', 'proxyUnconfirmed')]:
        choose(APP)
        send(APP, DNS, code)
        expect(alert).to_have_text(m[key])
        expect(form).to_have_count(0)
        expect(add).to_be_disabled()
        check_layout(view, lang, width)
        with page.expect_response(mock.url):
            activate(refresh)
        expect(view.get_by_text(m['noApprovedDomains'], exact=True)).to_be_visible()
        activate(add)
        with page.expect_response(mock.expose):
            deployment.select_option(mock.primary['id'])
    choose(APP)
    send(APP, DNS, 200)
    expect(view.get_by_role('status')).to_have_text(m['approvedDomain'].format(APP['host'], m['requestingCertificate']))
    status(APP, 'awaitingCertificate')
    current, = mock.config['items']
    now = int(time.time())
    current.update(active=True, expires=now + 86400 * 60,
                   traffic=dict(requests=0, errors_5xx=0, samples=0, p95_us=None))
    # Require the short pending-certificate poll to observe issuance without a human refresh.
    status(APP, 'serving')
    current.update(last_error=FAILURE, failures=1, retry_at=now + 3600)
    activate(refresh)
    status(APP, 'renewalFailedStillServing')
    activate(add)
    deployment.select_option(mock.primary['id'])
    domain.select_option(APP['host'])
    expect(form.get_by_text(m['thisDomainIsAlreadyListed'], exact=True)).to_be_visible()
    expect(submit).to_be_disabled()
    choose(SECOND)
    send(SECOND, DNS, 'lost')
    expect(alert).to_have_text(m['proxyUnconfirmed'])
    expect(add).to_be_disabled()
    expect(form).to_have_count(0)
    expect(view.get_by_role('button', name=m['disable'], exact=True)).to_be_disabled()
    # A damaged read-back must not unlock the UI with an incomplete list of routes.
    committed = mock.config['items'][1]
    mock.config['items'][1] = dict(committed, source='acme-dns02')
    activate(refresh)
    expect(alert).to_have_text(m['couldNotLoadDataTryAgain'])
    expect(view.locator('section, form')).to_have_count(0)
    expect(add).to_have_count(0)
    mock.config['items'][1] = committed
    activate(refresh)
    status(SECOND, 'awaitingCertificate')
    expect(alert).to_have_count(0)
    mock.config['items'][1].update(last_error=FAILURE, failures=1, retry_at=now + 3600)
    with page.expect_response(mock.url):
        page.reload()
    status(SECOND, 'issuanceFailed')
    status(APP, 'renewalFailedStillServing')
    assert not mock.errors and mock.approval is None and mock.writes == expected_writes


def run(browser, token, lang, width, height, bad_entry=None):
    base = api.__globals__['base']
    storage = [dict(name='jewel_token', value=token), dict(name='jewel_locale', value=lang)]
    mock = LocalProxy(base, token)
    context = browser.new_context(storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]),
                                  viewport=dict(width=width, height=height), is_mobile=width < 820,
                                  has_touch=width < 820, service_workers='block')
    try:
        context.set_default_timeout(8000)
        context.set_default_navigation_timeout(15000)
        context.route('**/*', mock.respond)
        page = context.new_page()
        page.on('pageerror', lambda _: mock.errors.append('page error'))
        if bad_entry is None:
            page.goto(base + '/#/servers')
            expect(page.get_by_text(messages[lang]['connectOverSshToUseAServer'], exact=True)).to_be_visible()
            expect(page.locator('a[href="#/servers/proxy"]')).to_have_count(0)
            page.goto(base + '/#/servers/proxy')
            expect(page.get_by_text(messages[lang]['superAdministratorAccessRequired'], exact=True)).to_be_visible()
            assert mock.reads == mock.writes == 0
        else:
            exercise(page, mock, lang, width, bad_entry)
        assert not mock.errors
    finally:
        context.close()


def main():
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    with fixture['instance'](extra_secrets=(CHAIN, KEY)) as (_, admin, _), sync_playwright() as pw:
        initial = api('admin/members', dict(username='dns-reader'), admin, 201)['initial_password']
        reader = api('auth/login', dict(username='dns-reader', password=initial))['token']
        api('auth/change-password', dict(username='dns-reader', password=secrets.token_hex(24)), reader)
        browser = pw.chromium.launch(channel='chrome', timeout=20000, args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:9', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            run(browser, fixture['STATIC'], 'en', 1440, 900)
            run(browser, reader, 'zh-TW', 360, 800)
            print('Automation and non-admin sessions denied without proxy reads or writes')
            variants = [(lang, width, height) for lang in ('en', 'zh-CN', 'zh-TW') for width, height in SIZES]
            for variant, bad in zip(variants, invalid_entries(), strict=True):
                print('DNS-01:', *variant, flush=True)
                run(browser, admin, *variant, bad)
            print('Nine independent DNS-01 approval, denial, polling, failure and single-write recovery cases OK')
        finally:
            browser.close()


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        # Playwright failures may include credentials, request data or the complete DOM.
        lines = [f.lineno for f in traceback.extract_tb(error.__traceback__) if Path(f.filename).name == Path(__file__).name]
        print(f'DNS-01 web check failed: {type(error).__name__}, script lines {lines}', file=sys.stderr)
        sys.exit(1)
