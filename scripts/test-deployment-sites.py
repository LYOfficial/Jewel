# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline deployment-site acceptance with Chrome, Playwright and a disposable Jewel.

JEWEL_TEST_BINARY should include the current UI. JEWEL_UI_SCREENSHOTS optionally
saves deployment details. Only the optional site_reader field, site listings and
destination pages are synthetic. The TLS test covers actual grants and domains.
"""
import json
import os
import re
import runpy
import secrets
import sqlite3
import sys
import time
import traceback
from contextlib import closing
from pathlib import Path
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


fixture = runpy.run_path(str(Path(__file__).resolve().with_name('test-oauth.py')))
api = fixture['api']
CONSOLE = 'https://console.test'
PREFIX = CONSOLE + '/api/v1/'
APP = 'app.delivery.test'
LONG = 'release-' + 'x' * 55 + '.blue-green.delivery.test'
OTHER = 'replacement.delivery.test'
DENIED = dict(code='forbidden', error='forbidden', message='forbidden', details=dict(http_status=403))
MISSING = object()


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected Jewel redirect')


def seed(db, admin, credentials):
    initial = api('admin/members', dict(username='operator'), admin, 201)['initial_password']
    member = api('auth/login', dict(username='operator', password=initial))['token']
    password = secrets.token_hex(24)
    credentials.extend((initial, member, password))
    api('auth/change-password', dict(username='operator', password=password), member)
    actor = api('auth/me', token=member)['identity']['user']['id']
    server = str(uuid4())
    with db:
        db.execute('PRAGMA foreign_keys=ON')
        db.execute('''INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
                      VALUES(?,'delivery','127.0.0.1',2222,'demo','deploy','test','ready',1)''', (server,))
        db.execute('INSERT INTO server_grants VALUES(?,?,0,1,0,0)', (server, actor))
    for owner in ('admin', 'operator'):
        api('repositories', dict(owner=owner, name='delivery'), admin, 201)

    def add(owner='admin', state='succeeded', health='healthy', managed=True):
        task = api('tasks', dict(owner=owner, repository='delivery', title='Release service', mode='single'), admin, 201)
        run = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
        deployment, revision = str(uuid4()), secrets.token_hex(20)
        held = state == 'awaiting_approval'
        phase = 'awaiting_approval' if held else 'finished'
        run_state = 'Merged' if held else 'Succeeded' if state == 'succeeded' else 'NeedsHuman'
        with db:
            db.execute('UPDATE runs SET state=? WHERE id=?', (run_state, run))
            db.execute('''INSERT INTO deployments(id,run_id,server_id,revision,state,health)
                          VALUES(?,?,?,?,?,?)''', (deployment, run, server, revision, state, health))
            if managed:
                db.execute('''INSERT INTO run_releases(run_id,server_id,config_digest,deployment_id,phase,require_approval)
                              VALUES(?,?,?,?,?,?)''', (run, server, secrets.token_hex(32), deployment, phase, held))
        detail = api('deployments/' + deployment, token=admin)
        assert (detail['run_id'], detail['server_id'], detail['revision']) == (run, server, revision)
        assert (detail['state'], detail['health'], detail['release_phase']) == (state, health, phase if managed else None)
        return detail

    excluded = [add(managed=False), add(state='failed'), add(health='failed'), add(state='failed', health='failed')]
    member_excluded = [add('operator', managed=False), add('operator', state='failed'), add('operator', health='failed'),
                       add('operator', state='awaiting_approval', health='pending')]
    second, current = add(), add('operator')
    # This operator can see the personal Run even before receiving deploy permission.
    assert api('deployments/' + current['id'], token=member) == current
    redacted = api('deployments/' + second['id'], token=member)
    assert redacted == dict(second, run_id=None)
    return current, second, excluded, password, member, redacted, member_excluded, actor


def listing(item, *hosts):
    expires = int(time.time()) + 86400
    return dict(deployment_id=item['id'], run_id=item['run_id'], server_id=item['server_id'], revision=item['revision'],
                items=[dict(hostname=host, expires=expires) for host in hosts])


def invalid(item, second):
    good = listing(item, APP)
    for field, value in [('deployment_id', second['id']), ('run_id', second['run_id']),
                         ('server_id', str(uuid4())), ('revision', second['revision'])]:
        yield field, {**good, field: value}
    row, = good['items']
    for expires in (int(time.time()) - 1, str(row['expires']), row['expires'] + 0.5, None):
        yield 'expiry', dict(good, items=[dict(row, expires=expires)])
    for host in (urlsplit(CONSOLE).hostname, 'UPPER.test', 'app.test.', 'a..test', '-bad.test', 'a' * 64 + '.test',
                 'https://app.test', 'app.test:443', 'app.test/console', 'app.test@other.test', 'app.test?query',
                 'app.test#fragment', 'app.test\\other.test', '*.test', '127.0.0.1', 'xn--bcher-kva.test'):
        yield host, listing(item, host)
    yield 'items', dict(good, items=None)
    yield 'malformed sibling', listing(item, APP, 'app.test/path')
    yield 'duplicate hostname', listing(item, APP, APP)
    yield 'unexpected field', dict(good, items=[dict(row, port=80)])


class Offline:
    """Give the real console a valid HTTPS hostname so the same-origin negative case is meaningful."""

    def __init__(self, context):
        self.base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', self.base)
        self.token = self.expected = self.destination = None
        self.pending, self.opened, self.errors = [], [], []
        context.route('**/*', self.route)
        context.route_web_socket('**/*', lambda ws: ws.close())
        context.on('weberror', lambda _: self.errors.append('JavaScript error'))
        context.on('dialog', lambda dialog: (self.errors.append('dialog'), dialog.dismiss()))

    def block(self, route, reason):
        self.errors.append(reason)
        route.abort()

    def route(self, route):
        req = route.request
        if not req.url.startswith(CONSOLE + '/'):
            # Context interception includes the very first navigation of a new tab.
            if (req.url != self.destination or req.method != 'GET' or req.post_data is not None
                    or not req.is_navigation_request() or req.resource_type != 'document'):
                return self.block(route, 'unexpected external request or prefetch')
            self.destination = None
            self.opened.append(req)
            return route.fulfill(content_type='text/html', body='<link rel="icon" href="data:,"><p>Offline destination</p>')
        if req.method != 'GET' and not (req.url == PREFIX + 'auth/login' and req.method == 'POST' and not self.token):
            return self.block(route, 'unexpected write')
        path = urlsplit(req.url).path
        if path.startswith('/api/v1/deployments/') and '/sites' in path:
            if (req.url != self.expected or not self.token or req.post_data is not None
                    or req.headers.get('authorization') != 'Bearer ' + self.token):
                return self.block(route, 'unexpected, duplicate or unauthenticated sites request')
            self.expected = None
            self.pending.append(route)
            return
        if path.startswith('/api/v1/proxy') or (path.startswith('/api/v1/deployments/') and '/expose' in path):
            return self.block(route, 'unexpected proxy read')
        self.loopback(route)

    def loopback(self, route, reader=None, *, detail=None, site_reader=MISSING):
        # Never continue a browser request to the network. Forward only the console
        # path to the fixed loopback origin, without following redirects.
        req = route.request
        assert req.url.startswith(CONSOLE + '/')
        headers = {**req.headers, 'accept-encoding': 'identity'}
        if reader:
            headers['authorization'] = 'Bearer ' + reader
        actual = route.fetch(url=self.base + req.url[len(CONSOLE):], headers=headers,
                             max_redirects=0, max_retries=0, timeout=12000)
        if 300 <= actual.status < 400:
            return self.block(route, 'unexpected redirect')
        if site_reader is not MISSING:
            # Only decorate the actual member's own HTTP response, never a
            # bootstrap summary or a detail fetched with substituted credentials.
            assert reader is None and actual.status == 200 and actual.json() == detail
            assert 'site_reader' not in detail
            return route.fulfill(json=dict(detail, site_reader=site_reader), headers={'cache-control': 'private, no-store'})
        route.fulfill(response=actual)

    def clean(self):
        assert not self.errors, self.errors
        assert self.expected is self.destination is None and not self.pending and not self.opened


def exercise(context, lang, width, user, password, credentials, current, second, excluded, granted=False):
    offline = Offline(context)
    page = context.new_page()
    page.set_default_timeout(10000)
    thorough = user == 'admin' and lang == 'en' and width == 1440
    if thorough or granted:
        page.clock.install()
    page.goto(CONSOLE)
    page.locator('[autocomplete=username]').fill(user)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    with page.expect_response(PREFIX + 'auth/login') as event:
        login.press('Enter')
    assert event.value.status == 200
    offline.token = event.value.json()['token']
    credentials.append(offline.token)
    if user != 'admin':
        identity = api('auth/me', token=offline.token)['identity']
        assert identity['user']['username'] == user and identity['is_superadmin'] is False
    page.locator('aside nav').wait_for(state='attached')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    detail = page.locator('.j-deployment-detail')
    toggle, refresh, empty, error = [detail.locator(f'[data-sites-{name}]') for name in ('toggle', 'refresh', 'empty', 'error')]
    links = page.locator('a[data-site-link]')
    endpoint = PREFIX + 'deployments/' + current['id'] + '/sites'

    flag = True if granted else MISSING
    labels = json.loads((fixture['ROOT'] / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))

    def interact(node):
        if width == 390:
            node.tap()
        else:
            node.press('Enter')

    def member_controls():
        expect(page.locator('a[href^="#/servers/proxy"]')).to_have_count(0)
        for key in ('approveDeployment', 'rejectDeployment'):
            expect(detail.get_by_role('button', name=labels[key], exact=True)).to_have_count(0)

    def visit(item, reload=False, reader=None, *, site_reader=flag, history=False):
        address = CONSOLE + '/#/deploys/' + item['id']
        url = PREFIX + 'deployments/' + item['id']
        # Hold the detail request: a dashboard summary alone must never enable sites.
        held = []
        page.route(url, lambda route: held.append(route), times=1)
        with page.expect_request(url):
            if reload:
                page.reload()
            elif history:
                row = page.locator(f'#view table a[href="#/deploys/{item["id"]}"]')
                row.evaluate('el => el.scrollIntoView({block:"center"})')
                interact(row)
            else:
                page.goto(address)
        expect(toggle).to_have_count(0)
        absent()
        offline.clean()
        with page.expect_response(url) as response:
            request = held.pop()
            assert request.request.method == 'GET' and request.request.headers.get('authorization') == 'Bearer ' + offline.token
            offline.loopback(request, reader, detail=item, site_reader=site_reader)
        expected = item if site_reader is MISSING else dict(item, site_reader=site_reader)
        assert response.value.status == 200 and response.value.json() == expected
        expect(page).to_have_url(address)
        expect(detail.get_by_text(item['id'], exact=True)).to_be_visible()
        if granted:
            member_controls()
            if item['run_id']:
                expect(detail.locator(f'a[href="#/run/{item["run_id"]}"]')).to_be_visible()
        offline.clean()

    def absent():
        expect(links).to_have_count(0)
        expect(detail.locator('a[href^="https:"]')).to_have_count(0)

    def excluded_view(item, reader=None, *, site_reader=flag, reload=False):
        visit(item, reader=reader, site_reader=site_reader, reload=reload)
        expect(toggle).to_have_count(0)
        expect(refresh).to_have_count(0)
        absent()
        offline.clean()

    if user != 'admin' and not granted:
        excluded_view(current)
        excluded_view(second)
        # A true flag cannot restore a redacted Run or offer links for it.
        excluded_view(second, site_reader=True, reload=True)
        return
    if thorough:
        for item, reader in excluded:
            excluded_view(item, reader)
    if granted:
        if lang == 'en' and width == 1440:
            for i, value in enumerate((False, None, 1, 'true', {}, [])):
                excluded_view(current, site_reader=value, reload=i > 0)
        for item in excluded:
            excluded_view(item)
            if item['release_phase'] == 'awaiting_approval':
                expect(detail.get_by_text(labels['deploymentApprovalHold'], exact=True)).to_be_visible()
                expect(detail.locator('aside button, aside form')).to_have_count(0)
        # The server list must not advertise proxy management. Direct navigation
        # must also refuse access without requesting the proxy table.
        page.goto(CONSOLE + '/#/servers')
        expect(page.locator('#view').get_by_role('heading', name=labels['serverPool'], exact=True)).to_be_visible()
        member_controls()
        page.goto(CONSOLE + '/#/servers/proxy')
        expect(page.locator('#view').get_by_text(labels['superAdministratorAccessRequired'], exact=True)).to_be_visible()
        offline.clean()

    def control(node):
        expect(node).to_be_visible()
        expect(node).to_be_enabled()
        expect(node).to_have_accessible_name(re.compile(r'\S'))
        box = node.bounding_box()
        assert box and min(box['width'], box['height']) >= 44, box

    def prepare(node):
        control(node)
        node.evaluate('el => el.scrollIntoView({block:"center"})')
        offline.clean()

    def activate(node):
        prepare(node)
        interact(node)

    def layout(stage):
        assert detail.evaluate('''(el, width) => innerWidth === width && document.documentElement.scrollWidth <= width &&
            [el, ...el.querySelectorAll('[data-sites-toggle], [data-sites-refresh], [data-sites-empty], [data-sites-error], [data-site-link]')]
            .every(node => {
                const r = node.getBoundingClientRect();
                return r.left >= -1 && r.right <= width + 1 && node.scrollWidth <= node.clientWidth + 1;
            })''', width), (lang, width, stage)
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            if granted:
                stage = 'reader-' + stage
            detail.screenshot(path=Path(folder) / f'deployment-sites-{lang}-{width}-{stage}.png', animations='disabled')
        offline.clean()

    def closed():
        control(toggle)
        expect(toggle).to_have_attribute('aria-expanded', 'false')
        absent()
        for node in (refresh, empty, error):
            expect(node).to_be_hidden()
        offline.clean()

    def begin(node):
        prepare(node)
        offline.expected = endpoint
        with page.expect_request(endpoint):
            interact(node)
        absent()
        assert offline.expected is None and len(offline.pending) == 1
        return offline.pending.pop()

    def read(node, body, status=200):
        request = begin(node)
        with page.expect_response(endpoint) as received:
            request.fulfill(status=status, json=body, headers={'cache-control': 'private, no-store'})
        assert received.value.status == status

    def message(node):
        expect(node).to_be_visible()
        expect(node).to_have_text(re.compile(r'\S'))
        expect(empty if node is error else error).to_be_hidden()
        absent()
        control(refresh)
        offline.clean()
        return node.inner_text()

    def ready(*hosts):
        expect(links).to_have_count(len(hosts))
        expect(detail.locator('a[href^="https:"]')).to_have_count(len(hosts))
        for host in hosts:
            link = links.filter(has_text=host)
            control(link)
            expect(link).to_have_attribute('href', f'https://{host}/')
            expect(link).to_have_attribute('target', '_blank')
            expect(link).to_have_attribute('referrerpolicy', 'no-referrer')
            assert {'noopener', 'noreferrer'} <= set((link.get_attribute('rel') or '').split())
            assert link.get_attribute('ping') is None
        expect(page.locator('link[href*=".test"][rel~="preconnect"], link[href*=".test"][rel~="dns-prefetch"], '
                            'link[href*=".test"][rel~="prefetch"]')).to_have_count(0)
        expect(empty).to_be_hidden()
        expect(error).to_be_hidden()
        control(refresh)
        if granted:
            member_controls()
            expect(detail.get_by_text(labels['sitesReaderHint'], exact=True)).to_be_visible()
        offline.clean()

    def open_site():
        target = f'https://{APP}/'
        link = links.filter(has_text=APP)
        prepare(link)
        offline.destination = target
        with context.expect_page() as opened:
            interact(link)
        tab = opened.value
        try:
            expect(tab).to_have_url(target)
            tab.wait_for_load_state()
            assert tab.evaluate('''() => window.opener === null && !document.referrer && !window.name &&
                !localStorage.length && !sessionStorage.length''')
            request, = offline.opened
            headers = request.all_headers()
            assert not {'authorization', 'cookie', 'referer', 'origin'}.intersection(headers)
            markers = [CONSOLE, 'console.test', offline.token, current['id'], current['run_id'], current['server_id'], current['revision']]
            assert all(value not in str(headers) for value in markers)
            offline.opened.clear()
        finally:
            tab.close()
        expect(page).to_have_url(CONSOLE + '/#/deploys/' + current['id'])
        ready(APP, LONG)

    visit(current)
    closed()
    title = toggle.inner_text()
    read(toggle, listing(current))
    empty_text = message(empty)
    layout('empty')
    read(refresh, listing(current, APP, LONG))
    ready(APP, LONG)
    layout('links')
    open_site()
    read(refresh, DENIED, 403)
    denied_text = message(error)
    layout('denied')
    read(refresh, listing(current, OTHER))
    ready(OTHER)
    activate(toggle)
    closed()
    read(toggle, listing(current, APP))
    ready(APP)
    visit(current, reload=True)
    closed()

    if granted:
        assert (title, empty_text, denied_text) == (labels['sites'], labels['sitesEmpty'], labels['inboxExpired'])
        read(toggle, listing(current, APP))
        ready(APP)
        page.goto(CONSOLE + '/#/deploys')
        expect(page.locator('#view table')).to_be_visible()
        absent()
        offline.clean()
        visit(current, history=True)
        closed()
        read(toggle, listing(current, OTHER))
        ready(OTHER)

    if thorough:
        # A closed request may already have been cancelled by the browser. Even
        # if delivered, its answer must not replace a later successful read.
        late = begin(toggle)
        activate(toggle)
        closed()
        read(toggle, listing(current, OTHER))
        ready(OTHER)
        late.fulfill(json=listing(current, APP))
        page.evaluate('() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done())))')
        ready(OTHER)
        for name, body in invalid(current, second):
            print('Reject:', name, flush=True)
            read(refresh, body)
            message(error)
            read(refresh, listing(current, OTHER))
            ready(OTHER)
    if thorough or granted:
        short = listing(current, APP)
        short['items'][0]['expires'] = page.evaluate('Math.floor(Date.now()/1000) + 20')
        read(refresh, short)
        ready(APP)
        page.clock.fast_forward(21000)
        absent()
        if granted:
            expect(detail.get_by_text(labels['expired'], exact=True)).to_be_visible()
        read(refresh, listing(current, APP))
        ready(APP)
        links.first.focus()
        context.set_offline(True)
        try:
            offline_text = message(error)
            if granted:
                assert offline_text == labels['offline']
            expect(refresh).to_be_focused()
            activate(refresh)
            message(error)
        finally:
            context.set_offline(False)
        assert page.evaluate('navigator.onLine')
        absent()
        read(refresh, listing(current, APP))
        ready(APP)
        page.clock.fast_forward(61000)
        absent()
        read(refresh, listing(current, APP))
        ready(APP)
    if granted:
        # A real detail fetched again without the optional field loses the
        # entire panel, even if a previous authorized read still had time left.
        excluded_view(current, site_reader=MISSING, reload=True)
    if thorough:
        # The app reloads on a cross-tab logout. The new document must require login.
        other = context.new_page()
        try:
            other.goto(CONSOLE + '/logo.svg')
            with page.expect_navigation():
                other.evaluate("localStorage.removeItem('jewel_token')")
            expect(page.locator('[autocomplete=current-password]')).to_be_visible()
            absent()
        finally:
            other.close()
        offline.clean()
    return title, empty_text, denied_text


def main():
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    credentials = []
    with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=credentials) as (directory, admin, password),
          closing(sqlite3.connect(directory / 'jewel.db')) as db, sync_playwright() as pw):
        current, second, excluded, member_password, member, redacted, member_excluded, actor = seed(db, admin, credentials)
        # Keep admin bootstrap and use the operator's real detail for just one
        # GET: deployments.run_id is NOT NULL, but history can redact that field.
        ineligible = [(item, None) for item in excluded] + [(redacted, member)]
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            def run(lang, width, height, user='admin', *, granted=False):
                print('Deployment sites:', 'site reader' if granted else user, lang, width, height, flush=True)
                storage = [dict(name='jewel_locale', value=lang)]
                context = browser.new_context(viewport=dict(width=width, height=height), is_mobile=width == 390,
                                              has_touch=width == 390, service_workers='block',
                                              storage_state=dict(cookies=[], origins=[dict(origin=CONSOLE, localStorage=storage)]))
                try:
                    return exercise(context, lang, width, user, password if user == 'admin' else member_password,
                                    credentials, current, second if user == 'admin' else redacted,
                                    member_excluded if granted else ineligible, granted)
                finally:
                    context.close()

            run('en', 1440, 900, 'operator')
            for width, height in ((1440, 900), (390, 844)):
                texts = [run(lang, width, height) for lang in ('en', 'zh-CN', 'zh-TW')]
                assert len(set(texts)) == 3, 'Expected localized site controls and messages'
            # Switch only after all original operate-only and admin cases, including
            # the redacted detail that is inaccessible with deploy permission alone.
            with db:
                changed = db.execute('UPDATE server_grants SET operate=0,deploy=1 WHERE server_id=? AND user_id=?',
                                     (current['server_id'], actor))
                assert changed.rowcount == 1
            assert api('deployments/' + current['id'], token=member) == current
            api('deployments/' + second['id'], token=member, status=404)
            for width, height in ((1440, 900), (390, 844)):
                texts = [run(lang, width, height, 'operator', granted=True) for lang in ('en', 'zh-CN', 'zh-TW')]
                assert len(set(texts)) == 3, 'Expected localized member site controls and messages'
        finally:
            browser.close()
    print('Deployment sites: admin and member permissions, on-demand reads, retry, expiry and isolated navigation OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    try:
        main()
    except Exception as error:
        # Avoid printing request data, session tokens or the login DOM in CI.
        lines = [f.lineno for f in traceback.extract_tb(error.__traceback__) if Path(f.filename).name == Path(__file__).name]
        print(f'Deployment sites failed: {type(error).__name__}, script lines {lines}', file=sys.stderr)
        sys.exit(1)
