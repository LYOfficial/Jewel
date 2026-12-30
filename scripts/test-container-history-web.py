# SPDX-License-Identifier: GPL-3.0-or-later
"""G4: container metrics in Chrome against a disposable loopback Jewel.

Requires OpenSSL, Python Playwright, Chrome and JEWEL_TEST_BINARY with the
current web export. Login and revocation are real. Intercept the deployment
inventory, Docker reads and history replies; no node or Docker daemon needed.
"""
import io
import json
import os
import re
import runpy
import secrets
import sys
import traceback
from contextlib import closing, redirect_stdout
from pathlib import Path
from urllib.request import ProxyHandler, build_opener, install_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
CASES = [(lang, w, h) for lang in ('zh-CN', 'zh-TW', 'en') for w, h in ((1440, 900), (390, 844))]
SERVER, DENIED = str(uuid4()), str(uuid4())
FIRST, SECOND = ('ab12' * 15 + suffix for suffix in ('1234', '1235'))
NAMES = {FIRST: 'api-blue', SECOND: 'api-green'}
MARKER = 'private-metrics-' + secrets.token_hex(12)
PRIVATE = {'cache-control': 'private, no-store'}
MAX_SAFE = 2**53 - 1


def sample(at, cpu, memory=113, limit=997, rx=227, tx=331, read=443, write=557):
    return dict(sampled_at=at, stats=dict(cpu=cpu, memory=memory, limit=limit, rx=rx, tx=tx, read=read, write=write))


NEW = sample('2024-03-01 00:03:17', 217.25)
PRIOR = sample('2024-03-01 00:03:07', 5.5, rx=27, tx=431, read=243, write=542)
TIED = sample(NEW['sampled_at'], None, None, None, 0, 14, 25, 36)
OLDER = sample('2024-02-29 23:57:43', 0, 0, 1024, 2048, 3 << 20, 4 << 30, 5 << 40)
OTHER = sample('2025-04-16 17:38:29', 63.75, 321, 654, 12, 34, 56, 78)
LATE = sample('2025-04-17 19:49:31', 389.25)
FULL = [NEW, TIED, OLDER] + [sample(f'2024-02-29 22:{59-i:02}:12', i + 0.25) for i in range(21)]
FULL[-1]['stats'].update(memory=None, limit=MAX_SAFE, write=MAX_SAFE)


def history(items, container=FIRST):
    return dict(server_id=SERVER, container_id=container, items=items)


def malformed():
    good = history([NEW, OLDER])
    for value in (None, [good], {}, dict(good, server_id=DENIED), dict(good, private=MARKER)):
        yield value
    for value in (SECOND, FIRST[:12], FIRST.upper(), FIRST + '0', FIRST[:-1] + 'z', MARKER):
        yield dict(good, container_id=value)
    for items in (None, {}, MARKER, [NEW, None], [NEW, []], [OLDER, NEW], [*FULL, FULL[-1]]):
        yield history(items)
    for obj in (good, OLDER, OLDER['stats']):
        for key in obj:
            partial = {k: v for k, v in obj.items() if k != key}
            if obj is good:
                yield partial
            else:
                yield history([NEW, partial if obj is OLDER else dict(OLDER, stats=partial)])
    yield history([NEW, dict(OLDER, debug=MARKER)])
    for at in (None, 0, MARKER, '2023-02-29 00:00:00', '2024-02-30 00:00:00', '2024-01-01 24:00:00',
               '2024-02-29 08:60:00', '2024-02-29 08:00:60', '2024-2-29 08:00:00', '2024-02-29T08:00:00Z',
               '2024-02-29 08:00:00.000', '2024-02-29 08:00:00\n', '2024-03-01 00:03:18'):
        yield history([NEW, dict(OLDER, sampled_at=at)])
    stats = OLDER['stats']
    for value in (None, [], MARKER, dict(stats, details=MARKER)):
        yield history([NEW, dict(OLDER, stats=value)])
    for field in stats:
        invalid = [-1, True, '1', MARKER]
        if field != 'cpu':
            invalid.extend([0.5, MAX_SAFE + 1])
        if field in ('rx', 'tx', 'read', 'write'):
            invalid.append(None)
        for value in invalid:
            yield history([NEW, dict(OLDER, stats={**stats, field: value})])
    # A legal JSON number whose JavaScript Number value is positive infinity.
    yield json.dumps(good).replace('217.25', '1e400')
    yield '{"private":"' + MARKER + '"'


def server(sid, user_id):
    return dict(id=sid, name='deploy-' + sid[:8], host='127.0.0.1', port=22, user='deploy', role='deploy',
                region='local', status='ready', capacity=1, labels='[]', host_key_confirmed=1,
                host_key_fingerprint='SHA256:' + 'a' * 43, last_probe=dict(node=dict(os='linux', arch='amd64', docker=True)),
                permissions=dict(user_id=user_id, manage=False, operate=sid == SERVER, can_use=False, deploy=True))


class Routes:
    """Consume each explicitly requested read once. Reject background sampling and writes."""

    def __init__(self, page, base, sensitive):
        self.base = base
        self.login = base + '/api/v1/auth/login'
        self.prefix = base + '/api/v1/servers/' + SERVER
        self.token = self.expected = self.held = None
        self.sensitive = sensitive
        self.docker = []
        self.errors = []
        self.page = page
        page.context.route('**/*', self.route)
        page.context.route_web_socket('**/*', lambda ws: (self.errors.append('socket'), ws.close()))
        page.on('pageerror', lambda _: self.errors.append('JavaScript'))
        page.on('console', lambda msg: self.errors.append('console') if any(s in msg.text for s in sensitive) else None)

    def reject(self, route):
        self.errors.append('unexpected request')
        route.abort()

    def route(self, route):
        req = route.request
        if not req.url.startswith(self.base + '/') or any(s in req.url for s in self.sensitive):
            return self.reject(route)
        if req.url == self.login and req.method == 'POST' and self.token is None:
            response = route.fetch(max_redirects=0, timeout=10000)
            assert response.status == 200
            self.token = response.json()['token']
            self.sensitive.append(self.token)
            return route.fulfill(response=response)
        get = req.method == 'GET' and req.post_data_buffer is None
        auth = self.token and req.headers.get('authorization') == 'Bearer ' + self.token
        if req.url == self.base + '/api/v1/bootstrap' and get and auth:
            response = route.fetch(max_redirects=0, timeout=10000)
            assert response.status == 200
            data = response.json()
            identity = data['identity']
            assert identity['user']['kind'] == 'human' and identity['is_superadmin'] is False
            assert identity['user']['username'] == 'operator' and not data['servers']
            data['servers'] = [server(sid, identity['user']['id']) for sid in (SERVER, DENIED)]
            return route.fulfill(json=data, headers=PRIVATE)
        if req.url == self.prefix + '/docker' and auth and req.method == 'POST' and self.docker:
            expected, reply, status = self.docker.pop(0)
            if req.post_data_json != expected:
                return self.reject(route)
            return route.fulfill(status=status, json=dict(docker=reply) if status == 200 else reply, headers=PRIVATE)
        if get and auth and req.url == self.expected:
            self.held, self.expected = route, None
            self.page.evaluate('window.historyHeld = true')
            return
        if not get or req.url.startswith(self.base + '/api/v1/servers') or 'stats-history' in req.url:
            return self.reject(route)
        route.continue_()

    def clean(self):
        assert not self.errors and not self.docker and self.expected is self.held is None

    def take_history(self):
        # Poll a synchronous flag set by the route handler. An exposed
        # function returns a Promise, which can be truthy before the GET
        # arrives when sampling has to wait for a Docker POST first.
        self.page.wait_for_function('() => window.historyHeld === true')
        self.page.evaluate('delete window.historyHeld')
        route, self.held = self.held, None
        assert route is not None and self.expected is None
        return route

    def allow(self, method, reply, *, status=200, **params):
        self.docker.append((dict(method=method, **params), reply, status))


def delay_parsed(page, url):
    # Pause after the body is complete. Aborting fetch cannot retract the parsed value.
    page.evaluate('''url => {
        const original = window.fetch;
        window.fetch = async (input, init) => {
            if (new URL(input.url ?? input, location.href).href !== url) return original(input, init);
            window.fetch = original;
            const response = await original(input, init);
            const read = response.json.bind(response);
            response.json = async () => {
                const body = await read();
                await new Promise(resolve => { window.releaseHistory = resolve; });
                return body;
            };
            return response;
        };
    }''', url)


def activate(node):
    page = node.page
    expect(node).to_be_visible()
    expect(node).to_be_enabled()
    expect(node).to_have_accessible_name(re.compile(r'\S'))
    node.evaluate('el => el.scrollIntoView({block:"center", behavior:"instant"})')
    if page.viewport_size['width'] == 390:
        box = node.bounding_box()
        assert box and min(box['width'], box['height']) >= 44
        node.tap()
    else:
        assert node.evaluate('el => el.tabIndex >= 0')
        node.focus()
        expect(node).to_be_focused()
        page.keyboard.press('Enter')


def check_narrow_targets(view, labels, current, names=()):
    # Exercise both pressed states without switching tabs or opening any drawers.
    tabs = ('overview', 'containers', 'images', 'volumes', 'networks', 'portAudit', 'projects')
    buttons = [view.get_by_role('button', name=labels[key], exact=True, pressed=key == current) for key in tabs]
    buttons.extend(view.get_by_role('button', name=labels['viewNamed'].format(name), exact=True) for name in names)
    targets = buttons[0]
    for index, button in enumerate(buttons):
        try:
            expect(button).to_be_visible()
            expect(button).to_be_enabled()
        except Exception:
            print(f'Narrow {current}: target {index + 1} unavailable', file=sys.stderr)
            raise
        if index:
            targets = targets.or_(button)

    # At 4px even the five-character CJK label fits in <44px with the normal padding.
    # Shrink only the text, together, so wrapping and intrinsic widths are real.
    # Measure and restore synchronously, even on a failed check. Never return DOM text.
    failure = targets.evaluate_all('''(buttons, count) => {
        if (buttons.length !== count) return ['count', buttons.length, count];
        const styles = buttons.map(el => el.getAttribute('style'));
        const x = scrollX, y = scrollY;
        try {
            const fontSize = '4px';
            for (const el of buttons) el.style.setProperty('font-size', fontSize, 'important');
            const rects = buttons.map(el => el.getBoundingClientRect());
            for (const [i, el] of buttons.entries()) {
                const r = rects[i];
                if (getComputedStyle(el).fontSize !== fontSize) return ['font', i + 1];
                if (r.width < 44 || r.height < 44) return ['size', i + 1, r.width, r.height];
                if (r.left < 0 || r.right > innerWidth) return ['bounds', i + 1, r.left, r.right];
                for (let node = el; node; node = node.parentElement) {
                    if (node.scrollWidth > node.clientWidth + 1)
                        return ['overflow', i + 1, node.scrollWidth, node.clientWidth];
                }
                const overlap = rects.findIndex((other, j) => j < i && r.left < other.right &&
                    r.right > other.left && r.top < other.bottom && r.bottom > other.top);
                if (overlap >= 0) return ['overlap', i + 1, overlap + 1];
            }
            if (document.documentElement.scrollWidth > innerWidth)
                return ['page', document.documentElement.scrollWidth, innerWidth];
            for (const [i, el] of buttons.entries()) {
                el.scrollIntoView({block: 'center', inline: 'nearest', behavior: 'instant'});
                const r = el.getBoundingClientRect();
                if (!el.contains(document.elementFromPoint(r.left + r.width / 2, r.top + r.height / 2)))
                    return ['hit', i + 1, r.left, r.top];
            }
        } finally {
            buttons.forEach((el, i) => {
                if (styles[i] === null) el.removeAttribute('style');
                else el.setAttribute('style', styles[i]);
            });
            window.scrollTo({left: x, top: y, behavior: 'instant'});
        }
    }''', 10 if current == 'containers' else 7)
    if failure:
        print(f'Narrow {current}:', *failure, file=sys.stderr)
        raise AssertionError


def byte_text(value):
    if value is None:
        return '—'
    for power, unit in enumerate(('B', 'KiB', 'MiB', 'GiB', 'TiB')):
        if value < 1024 ** (power + 1) or power == 4:
            return f'{value} B' if not power else f'{value / 1024**power:.1f} {unit}'


def pair(a, b):
    text = f'{byte_text(a)} / {byte_text(b)}'
    if max(a or 0, b or 0) >= 1024:
        text += ' ' + ' / '.join('—' if v is None else f'{v} B' for v in (a, b))
    return text


def check_samples(rows, items, labels):
    expect(rows).to_have_count(len(items))
    # Read rendered values in order, including both samples with the same UTC second.
    actual = rows.evaluate_all('''rows => rows.map(row => {
        const time = row.querySelector('time');
        const cells = [...row.querySelectorAll('dt, dd')];
        return [time.dateTime, time.innerText, ...cells.map(el => el.innerText)];
    })''')
    for item, values in zip(items, actual, strict=True):
        at, stats = item['sampled_at'], item['stats']
        cpu = '—' if stats['cpu'] is None else f"{stats['cpu']:.2f}%"
        assert [' '.join(v.split()) for v in values] == [
            at.replace(' ', 'T') + 'Z', at + ' UTC', 'CPU', cpu,
            labels['memoryAndLimit'], pair(stats['memory'], stats['limit']),
            labels['networkIO'], pair(stats['rx'], stats['tx']),
            labels['diskIO'], pair(stats['read'], stats['write']),
        ]


def exercise(page, base, password, sensitive, index):
    lang, width, height = CASES[index]
    m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    page.set_default_timeout(10000)
    page.clock.install()
    routes = Routes(page, base, sensitive)
    login = page.locator('[autocomplete=current-password]')
    view = page.locator('#view')
    dialog = page.get_by_role('dialog')
    tab = dialog.locator('[data-container-history-tab]')
    panel = dialog.locator('[data-container-history]')
    refresh = panel.locator('[data-container-history-refresh]')
    rows = panel.locator('[data-container-sample]')
    trend = panel.locator('[data-container-trend]')
    sample_button = panel.locator('[data-container-sampling]')
    status = panel.get_by_role('status')
    alert = panel.get_by_role('alert')
    stamps = [item['sampled_at'] for item in [*FULL, OTHER, LATE]]
    bad_id = (FIRST[:12], FIRST.upper(), 'z' + FIRST[1:])[index % 3]
    names = {**NAMES, bad_id: 'incomplete-id'}

    def inspect(stage=None, *, clear=False):
        assert page.evaluate('''([secrets, stamps, clear]) => {
            const html = document.body.innerHTML;
            const storage = JSON.stringify([Object.entries(localStorage).filter(([k]) => k !== 'jewel_token'),
                                            sessionStorage]);
            if (secrets.some(s => (html + storage + location.href).includes(s)) ||
                stamps.some(s => storage.includes(s) || (clear && html.includes(s))) ||
                html.includes(stamps.at(-1)) || html.includes('389.25%') ||
                document.documentElement.scrollWidth > innerWidth) return false;
            const nodes = document.querySelectorAll('dialog[open], [data-container-history-tab], ' +
                '[data-container-history], [data-container-history] :is(button, p, li, time, dt, dd, span)');
            return [...nodes].every(el => {
                const r = el.getBoundingClientRect();
                return r.width > 0 && r.height > 0 && r.left >= -1 && r.right <= innerWidth + 1 &&
                    el.scrollWidth <= el.clientWidth + 1;
            });
        }''', [sensitive, stamps, clear])
        if stage and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
            dialog.screenshot(path=Path(folder) / f'container-history-{lang}-{width}-{stage}.png', animations='disabled')
        routes.clean()

    def cleared():
        expect(page.locator('[data-container-history], [data-container-sample]')).to_have_count(0)
        inspect(clear=True)

    def open_drawer(cid):
        routes.allow('logs', dict(logs='logs-' + names[cid]), resource=cid)
        activate(view.get_by_role('button', name=m['viewNamed'].format(names[cid]), exact=True))
        expect(dialog).to_have_accessible_name(m['containerName'].format(names[cid]))
        expect(dialog.locator('pre')).to_have_text('logs-' + names[cid])
        expect(tab).to_have_accessible_name(m['containerHistory'])
        expect(tab).to_have_attribute('aria-pressed', 'false')
        cleared()

    def close_drawer():
        if width == 390:
            activate(dialog.get_by_role('button', name=m['close'], exact=True))
        else:
            page.keyboard.press('Escape')
        expect(dialog).to_have_count(0)
        cleared()

    def read(button, body, code=200, *, cid=FIRST, delay=False):
        routes.clean()
        url = f'{routes.prefix}/containers/{cid}/stats-history'
        if delay:
            delay_parsed(page, url)
        routes.expected = url
        with page.expect_response(url) as response:
            activate(button)
            # Request events can precede the route callback. Hold every reply until the
            # previous success, empty notice or error has actually been withdrawn.
            route = routes.take_history()
            expect(tab).to_have_attribute('aria-pressed', 'true')
            expect(status).to_have_text(m['loadingHistory'])
            expect(alert).to_have_count(0)
            expect(rows).to_have_count(0)
            inspect(clear=True)
            if code == 401:
                api('auth/logout', {}, routes.token, 204)
                body = api('auth/me', token=routes.token, status=401)
                assert body['code'] == 'authentication_required'
            raw = body if isinstance(body, str) else json.dumps(body, allow_nan=False)
            route.fulfill(status=code, body=raw, content_type='application/json', headers=PRIVATE)
        assert response.value.status == code and response.value.request.method == 'GET'
        if delay:
            page.wait_for_function('() => typeof window.releaseHistory === "function"')
        routes.clean()

    def release():
        page.evaluate('''async () => {
            window.releaseHistory();
            delete window.releaseHistory;
            await new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)));
        }''')

    def ready(items, stage=None):
        expect(panel).to_be_visible()
        expect(panel).to_have_accessible_name(m['containerHistory'])
        expect(panel.get_by_text(m['containerHistoryScope'], exact=True)).to_be_visible()
        expect(refresh).to_have_accessible_name(m['refresh'])
        expect(refresh).to_be_enabled()
        expect(dialog.get_by_role('checkbox')).to_have_count(0)
        expect(sample_button).to_have_accessible_name(m['startSampling'])
        expect(trend).to_have_count(int(len(items) >= 2))
        if items:
            check_samples(rows, items, m)
            expect(status).to_have_count(0)
        else:
            expect(status).to_be_visible()
            expect(status).to_have_text(m['containerHistoryEmpty'])
            expect(rows).to_have_count(0)
        expect(alert).to_have_count(0)
        inspect(stage, clear=not items)

    def failed(key='couldNotLoadDataTryAgain', stage=None):
        expect(alert).to_be_visible()
        expect(alert).to_have_text(m[key])
        expect(status).to_have_count(0)
        expect(page.locator('[data-container-sample]')).to_have_count(0)
        expect(page.locator('[data-container-trend], [data-container-sampling]')).to_have_count(0)
        expect(refresh).to_be_enabled()
        inspect(stage, clear=True)

    def value(key, text):
        expect(trend.locator(f'[data-trend-value="{key}"]')).to_have_text(text)

    def capture(number, *, delay=False):
        routes.clean()
        url = f'{routes.prefix}/containers/{FIRST}/stats-history'
        if delay:
            delay_parsed(page, url)
        routes.allow('stats', NEW['stats'], resource=FIRST)
        routes.expected = url
        with page.expect_response(url):
            if number == 1:
                activate(sample_button)
            else:
                page.clock.fast_forward(10500)
            route = routes.take_history()
            expect(refresh).to_be_disabled()
            expect(sample_button).to_have_accessible_name(m['stopSampling'])
            route.fulfill(json=history([LATE] if delay else [NEW, PRIOR]), headers=PRIVATE)
        if delay:
            page.wait_for_function('() => typeof window.releaseHistory === "function"')
        else:
            key = 'samplingEnded' if number == 12 else 'samplingProgress'
            expect(panel.get_by_text(m[key].format(number, 12), exact=True)).to_be_visible()
            check_samples(rows, [NEW, PRIOR], m)
            inspect()

    page.goto(base + '/#/servers/' + DENIED + '/engine')
    page.locator('[autocomplete=username]').fill('operator')
    login.fill(password)
    with page.expect_response(routes.login) as signed_in:
        activate(page.locator('form button[type=submit]'))
    assert signed_in.value.status == 200 and routes.token
    expect(page.locator('html')).to_have_attribute('lang', lang)
    assert page.evaluate('[innerWidth, innerHeight]') == [width, height]
    if width == 390:
        assert page.evaluate('navigator.maxTouchPoints > 0 && matchMedia("(pointer: coarse)").matches')
    else:
        assert page.evaluate('matchMedia("(pointer: fine)").matches')
    expect(view.get_by_text(m['cannotAccessDeploymentHost'], exact=True)).to_be_visible()
    cleared()

    routes.allow('info', dict(rootless=True, version='29', containers=len(names), images=1))
    routes.allow('df', dict(image_bytes=1024, writable_bytes=0, volume_bytes=None, unreferenced_images=0, build_cache=None))
    page.goto(base + '/#/servers/' + SERVER + '/engine')
    expect(view.get_by_text(m['unreferencedImages'].format(0), exact=True)).to_be_visible()
    if width == 390:
        check_narrow_targets(view, m, 'overview')
        routes.clean()
    routes.allow('ps', dict(items=[dict(id=cid, name=name, image='local/api:1', state='running', status='Up',
                                        ports=[], owner=None) for cid, name in names.items()]))
    activate(view.get_by_role('button', name=m['containers'], exact=True))
    expect(view.get_by_text(names[FIRST], exact=True)).to_be_visible()
    if width == 390:
        check_narrow_targets(view, m, 'containers', names.values())
    cleared()
    open_drawer(bad_id)
    activate(tab)
    failed()
    close_drawer()

    open_drawer(FIRST)
    read(tab, history([NEW, TIED, OLDER]))
    ready([NEW, TIED, OLDER], 'samples')
    if width == 1440:
        expect(tab).to_be_focused()
        page.keyboard.press('Tab')
        expect(dialog.get_by_role('button', name=m['details'], exact=True)).to_be_focused()
        page.keyboard.press('Tab')
        expect(refresh).to_be_focused()
    page.clock.fast_forward(16000)
    ready([NEW, TIED, OLDER])
    expect(trend).to_have_accessible_name(m['trendTitle'])
    value('cpu', '217.25%')
    activate(trend.locator('[data-metric="memory"]'))
    value('memory', '113 B')
    activate(trend.get_by_role('button', name=m['trendEarlier']))
    value('memory', '—')
    activate(trend.get_by_role('button', name=m['trendLater']))
    activate(trend.locator('[data-metric="network"]'))
    value('rx', '—')
    value('tx', '—')
    inspect()
    read(refresh, history([NEW, PRIOR]))
    ready([NEW, PRIOR])
    activate(trend.locator('[data-metric="network"]'))
    value('rx', '20 B/s')
    value('tx', '—')
    activate(trend.locator('[data-metric="disk"]'))
    value('read', '20 B/s')
    value('write', '1.5 B/s')
    expect(trend).to_contain_text(m['trendWindow'].format(10))
    inspect('rates')
    read(refresh, history([]))
    ready([], 'empty')
    capture(1)
    if index == 0:
        for number in range(2, 13):
            capture(number)
    else:
        capture(2, delay=True)
        activate(sample_button)
        expect(panel).to_contain_text(m['samplingEnded'].format(1, 12))
        release()
    page.clock.fast_forward(30000)
    ready([NEW, PRIOR])
    routes.allow('stats', dict(code='forbidden', error=MARKER), resource=FIRST, status=403)
    activate(sample_button)
    failed('inboxExpired')
    page.clock.fast_forward(16000)
    routes.clean()
    read(refresh, history([NEW]))
    ready([NEW])
    routes.allow('stats', dict(NEW['stats'], extra=MARKER), resource=FIRST)
    activate(sample_button)
    failed()
    read(refresh, history(FULL))
    ready(FULL)
    rows.last.scroll_into_view_if_needed()
    expect(rows.last).to_be_in_viewport()

    routes.allow('stats', sample(NEW['sampled_at'], 14.75)['stats'], resource=FIRST)
    activate(dialog.get_by_role('button', name=m['metrics'], exact=True))
    expect(dialog.get_by_text('14.75%', exact=True)).to_be_visible()
    cleared()
    read(tab, history([NEW]))
    ready([NEW])
    error = dict(code='request_failed', error=MARKER, message=MARKER, details=dict(http_status=503))
    read(refresh, error, 503)
    failed(stage='error')
    for number, bad in enumerate(list(malformed())[index::len(CASES)]):
        read(refresh, bad)
        try:
            failed()
        except AssertionError:
            print(f'Rejected-reply check {index + number * len(CASES) + 1} failed', file=sys.stderr)
            raise
    read(refresh, history([NEW]), 201)
    failed()
    read(refresh, history([OLDER]))
    ready([OLDER])

    # A newer read on the same tab must win even after the first JSON body resolves.
    read(refresh, history([LATE]), delay=True)
    read(refresh, history([NEW]))
    ready([NEW])
    release()
    ready([NEW])
    read(refresh, history([LATE]), delay=True)
    read(refresh, dict(error, code='forbidden', details=dict(http_status=403)), 403)
    failed('inboxExpired', 'denied')
    release()
    failed('inboxExpired')
    read(refresh, dict(error, code='not_found', details=dict(http_status=404)), 404)
    failed('inboxExpired')
    read(refresh, history([NEW]))
    ready([NEW])
    page.context.set_offline(True)
    try:
        failed('offline')
    finally:
        page.context.set_offline(False)
    page.wait_for_function('() => navigator.onLine')

    read(refresh, history([LATE]), delay=True)
    close_drawer()
    open_drawer(SECOND)
    read(tab, history([OTHER], SECOND), cid=SECOND)
    ready([OTHER])
    release()
    ready([OTHER])
    read(refresh, None, 401, cid=SECOND)
    expect(login).to_be_visible()
    assert page.evaluate('localStorage.getItem("jewel_token") === null')
    expect(dialog).to_have_count(0)
    cleared()


def main():
    install_opener(build_opener(ProxyHandler({})))
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    sensitive = [MARKER, fixture['STATIC']]
    with (fixture['instance'](extra_secrets=sensitive, config_text='[probes]\ninterval_seconds=0\n') as (_, admin, _),
          sync_playwright() as pw):
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        initial = api('admin/members', dict(username='operator'), admin, 201)['initial_password']
        member = api('auth/login', dict(username='operator', password=initial))['token']
        password = secrets.token_hex(24)
        sensitive.extend([admin, initial, member, password])
        api('auth/change-password', dict(username='operator', password=password), member)
        api('auth/logout', {}, member, 204)
        with closing(pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])) as browser:
            for index, (lang, width, height) in enumerate(CASES):
                storage = [dict(name='jewel_locale', value=lang)]
                with closing(browser.new_context(
                    viewport=dict(width=width, height=height), is_mobile=width == 390, has_touch=width == 390,
                    service_workers='block', locale=lang, timezone_id='Asia/Shanghai',
                    storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]),
                )) as context:
                    try:
                        exercise(context.new_page(), base, password, sensitive, index)
                    except Exception:
                        print(f'Container history: {lang} {width}x{height}', file=sys.stderr)
                        raise


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    try:
        # Keep the shared fixture's cleanup checks, and emit just one success receipt.
        with redirect_stdout(io.StringIO()):
            main()
    except Exception as error:
        frames = traceback.extract_tb(error.__traceback__)
        lines = [frame.lineno for frame in frames if Path(frame.filename).name == Path(__file__).name]
        print(f'Container metrics Chrome failed: {type(error).__name__}, lines {lines}', file=sys.stderr)
        sys.exit(1)
    print('Container metrics Chrome: six locale/viewport pairs, trends, bounded sampling, stop and access loss OK')
