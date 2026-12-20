# SPDX-License-Identifier: GPL-3.0-or-later
"""Run → Jobs → presubmit app snapshot, against a disposable loopback Jewel.

Use JEWEL_TEST_BINARY for a prebuilt server, JEWEL_UI_SCREENSHOTS for optional
panel captures. Chrome's mobile viewport and touch are emulated. No worker,
SSH key, repository checkout or external service is needed.
"""
import _thread
from contextlib import closing
import json
import os
from pathlib import Path
import re
import runpy
import sqlite3
import sys
import threading
import traceback
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, Request, build_opener, install_opener, urlopen
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
shared = runpy.run_path(str(ROOT / 'scripts/test-job-attempts.py'))
fixture, api = shared['fixture'], shared['api']
PREFIX = 'JEWEL_PREVIEW_HTML '
LIMIT = 128 * 1024
PROBE = '__check_preview_probe__'
PRIVATE = 'private-preview-diagnostic'
INSERT = 'INSERT INTO job_logs(job_id,sequence,attempt,stream,content) VALUES(?,?,?,?,?)'


def document(heading):
    # Probe both local and external loads: the parent CSP may block only the latter.
    return (f'<!doctype html><html><head><link rel="stylesheet" href="/{PROBE}.css">'
            f'<meta http-equiv="refresh" content="0;url=/{PROBE}"><base target="_top">'
            f'<style>body{{background:url(/{PROBE}.png)}}h1{{display:none}}</style></head><body>'
            f'<h1 onclick="parent.postMessage(\'{PROBE}\',\'*\')">{heading}</h1>'
            '<p>静态快照 · 靜態快照 <strong>Safe &amp; sound</strong> &lt;img&gt;</p>'
            f'<script>parent.postMessage("{PROBE}","*")</script><script src="/{PROBE}.js"></script>'
            f'<img src="/{PROBE}" onerror="alert(1)"><img src="https://preview.invalid/{PROBE}">'
            f'<iframe src="/{PROBE}"></iframe><a href="/{PROBE}">Label</a>'
            f'<form action="/{PROBE}"><button>Send</button></form><svg><image href="/{PROBE}"/></svg>'
            '</body></html>')


def logs(db, job, *rows):
    with db:
        db.execute('DELETE FROM job_logs WHERE job_id=?', (job,))
        db.executemany(INSERT, [(job, seq, *row) for seq, row in enumerate(rows)])


def publish(db, job, html):
    # Split the prefix, document and final LF across independent writes.
    logs(db, job, (1, 'stdout', PREFIX + 'old-claim\n'), (2, 'stdout', 'unfinished'),
         (3, 'stdout', 'building\n' + PREFIX[:8]), (3, 'stderr', PREFIX + 'stderr-only\n'),
         (3, 'stdout', PREFIX[8:] + html[:30]), (3, 'system', PREFIX + 'system-only\n'),
         (3, 'stdout', html[30:]), (3, 'stdout', '\nfinished\n'))


def path(job):
    return f'jobs/{job}/check-preview'


def receipt(job, html):
    return dict(job_id=job['id'], run_id=job['run_id'], state_version=job['state_version'],
                attempt=job['attempts'], pr_id=job['check_pr_id'], source_oid=job['check_source_oid'],
                target_oid=job['check_target_oid'], html=html)


def exact(value, expected):
    assert value == expected and all(type(value[k]) is type(v) for k, v in expected.items())


def missing(job, token, status=404):
    # The shared HTTP client also checks private/no-store and the error envelope.
    error = api(path(job), token=token, status=status)
    assert 'html' not in error and all(s not in json.dumps(error) for s in (PROBE, PREFIX, PRIVATE, 'old-claim'))


def seed(db, admin, credentials):
    run, initial, password = shared['seed'](db, admin, credentials)
    job = initial['compile']['id']
    east, west = shared['EAST'], shared['WEST']
    claim = '''INSERT INTO job_attempts(job_id,attempt,server_id,name,role,claimed_at,ended_at,state)
               VALUES(?,?,?,'fixture',?,unixepoch()-?,unixepoch()-?,?)'''
    with db:
        # A cancelled PR check, a successful ordinary job, and a trusted merge
        # job all print a plausible marker. Only compile is an eligible check.
        db.execute("""UPDATE jobs SET state='succeeded',attempts=1,runner_server_id=?,
                      started_at=datetime('now','-20 minutes'),finished_at=CURRENT_TIMESTAMP
                      WHERE id=?""", (east, initial['waiting']['id']))
        db.execute("""UPDATE jobs SET state='succeeded',heartbeat_at=NULL,attempt_deadline=NULL,
                      finished_at=CURRENT_TIMESTAMP WHERE id=?""", (initial['report']['id'],))
        db.execute("""INSERT INTO workflow_checks(job_id,pr_id,source_oid,target_oid,path,instance)
                      SELECT j.id,m.pr_id,m.source_oid,m.target_oid,'.github/workflows/checks.yml',j.job_key
                      FROM jobs j JOIN agent_dispatch d ON d.run_id=j.run_id
                      JOIN merge_revisions m ON m.pr_id=d.pr_id WHERE j.run_id=? AND j.job_key IN ('compile','stopped')""",
                   (run,))
        db.executemany(claim, [(job, 1, east, 'worker', 1200, 950, 'failed'),
                               (job, 2, east, 'worker', 900, 650, 'requeued'),
                               (initial['stopped']['id'], 1, east, 'worker', 600, 0, 'cancelled'),
                               (initial['waiting']['id'], 1, east, 'worker', 600, 0, 'succeeded'),
                               (initial['report']['id'], 1, shared['TRUSTED'], 'trusted', 600, 0, 'succeeded')])
    for key in ('stopped', 'waiting', 'report'):
        other = initial[key]['id']
        logs(db, other, (1, 'stdout', PREFIX + PRIVATE + '\n'))
        missing(other, admin)
    # Simulate a stale successful summary over a cancelled worker claim. The
    # immutable assignment must independently qualify even when the job does.
    stopped = initial['stopped']['id']
    with db:
        db.execute("UPDATE jobs SET state='succeeded' WHERE id=?", (stopped,))
    missing(stopped, admin)
    with db:
        db.execute("UPDATE jobs SET state='cancelled' WHERE id=?", (stopped,))
    publish(db, job, document('Before final claim'))
    missing(job, admin)
    with db:
        db.execute(claim, (job, 3, west, 'worker', 600, 0, 'succeeded'))
        db.execute('UPDATE jobs SET runner_server_id=? WHERE id=?', (east, job))
    missing(job, admin)
    with db:
        db.execute('UPDATE jobs SET runner_server_id=? WHERE id=?', (west, job))
    jobs = {j['job_key']: j for j in api(f'runs/{run}/jobs?limit=25', token=admin)['items']}
    assert jobs['compile']['check_source_oid'] == 'a' * 40 and jobs['compile']['check_target_oid'] == 'b' * 40
    assert jobs['compile']['check_pr_id'] == jobs['stopped']['check_pr_id']
    assert jobs['stopped']['state'] == 'cancelled' and jobs['report']['trusted'] is True
    assert jobs['waiting']['state'] == 'succeeded' and 'check_pr_id' not in jobs['waiting']
    return run, jobs, password


def wire(db, base, admin, job):
    ident = job['id']
    missing(ident, None, 401)
    missing(ident, fixture['STATIC'], 403)
    missing(str(uuid4()), admin)
    boundary = '界' * (LIMIT // 3) + 'ab'
    assert len(boundary.encode()) == LIMIT
    for body in ('x', '  <b>保持空格</b>  ', boundary):
        logs(db, ident, (3, 'stdout', PREFIX + body + '\n'))
        request = Request(base + '/api/v1/' + path(ident), headers={'Authorization': 'Bearer ' + admin})
        with urlopen(request, timeout=5) as response:
            assert response.status == 200 and response.headers.get_content_type() == 'application/json'
            assert response.headers['Cache-Control'] == 'private, no-store'
            exact(json.load(response), receipt(job, body))
    marker = PREFIX + PRIVATE + '\n'
    for line in ('', ' ' + marker, 'build: ' + marker, PREFIX, PREFIX + '\n', PREFIX + ' \t\u3000\n',
                 marker[:-1], marker + marker, PREFIX + 'a\x00b\n', PREFIX + 'a\rb\n', PREFIX + 'a\r\n',
                 PREFIX + boundary + 'x\n'):
        logs(db, ident, (3, 'stdout', line))
        missing(ident, admin)
    for attempt, stream in ((1, 'stdout'), (2, 'stdout'), (None, 'stdout'), (3, 'stderr'), (3, 'system')):
        logs(db, ident, (attempt, stream, marker), (3, 'stdout', 'no snapshot\n'))
        missing(ident, admin)
    for attempt in (None, 2, 4):
        logs(db, ident, (3, 'stdout', marker[:10]), (attempt, 'stdout', ''), (3, 'stdout', marker[10:]))
        missing(ident, admin)
    logs(db, ident, (3, 'stdout', marker), (None, 'expired', ''))
    missing(ident, admin)


class Guard:
    """Admit only a single explicit snapshot GET. Leave both SSE streams live."""

    def __init__(self, context, base, endpoint, credentials):
        self.base, self.endpoint, self.credentials = base, endpoint, credentials
        self.login = base + '/api/v1/auth/login'
        self.token = self.held = None
        self.expected = False
        self.errors = []
        context.route('**/*', self.route)
        context.route_web_socket('**/*', lambda ws: (self.errors.append('socket'), ws.close()))
        context.on('weberror', lambda _: self.errors.append('JavaScript'))
        context.on('dialog', lambda d: (self.errors.append('dialog'), d.dismiss()))

    def route(self, route):
        req = route.request
        login = req.method == 'POST' and req.url == self.login and self.token is None
        if (not req.url.startswith(self.base + '/') or PROBE in req.url or any(s in req.url for s in self.credentials)
                or (req.method != 'GET' and not login) or (not req.is_navigation_request() and req.frame.parent_frame)
                or (req.is_navigation_request() and urlsplit(req.url).path not in ('/', '/logo.svg'))):
            self.errors.append('origin, subframe, credentials or write')
            return route.abort()
        if '/check-preview' in urlsplit(req.url).path and '/api/' in req.url:
            if (req.url != self.endpoint or not self.expected or req.post_data is not None or not self.token
                    or req.headers.get('authorization') != 'Bearer ' + self.token):
                self.errors.append('unexpected preview')
                return route.abort()
            self.expected = False
            self.held = route
            return
        route.continue_()

    def clean(self, page):
        assert not self.expected and self.held is None and not self.errors
        assert not page.evaluate('!!window.previewRan || !!window.stalePreview')


def exercise(context, db, base, admin, credentials, run, jobs, user, password, lang, width):
    m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    job = jobs['compile']
    ident = job['id']
    endpoint = base + '/api/v1/' + path(ident)
    guard = Guard(context, base, endpoint, credentials)
    publish(db, ident, document('First snapshot'))
    page = context.new_page()
    page.set_default_timeout(10000)
    page.on('popup', lambda _: guard.errors.append('popup'))
    page.add_init_script(f"addEventListener('message', e => {{ if (e.data === '{PROBE}') window.previewRan = true }})")
    if user == 'static':
        guard.token = fixture['STATIC']
    page.goto(base)
    if user != 'static':
        page.locator('[autocomplete=username]').fill(user)
        field = page.locator('[autocomplete=current-password]')
        field.fill(password)
        with page.expect_response(guard.login) as signed_in:
            field.press('Enter')
        assert signed_in.value.status == 200
        guard.token = signed_in.value.json()['token']
        credentials.append(guard.token)
        identity = api('auth/me', token=guard.token)['identity']
        assert identity['user']['kind'] == 'human' and identity['user']['username'] == user
        assert identity['is_superadmin'] is (user == 'admin')
    page.locator('aside nav').wait_for(state='attached')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    location = base + '/#/run/' + run
    page.goto(location)
    toggle, refresh, error = [page.locator(f'[data-check-preview-{name}]') for name in ('toggle', 'refresh', 'error')]
    panel = page.locator('[data-check-preview]')
    iframe = page.locator('iframe')
    frame = panel.frame_locator('iframe[sandbox=""][srcdoc]')

    def button(key):
        return page.locator('button[aria-expanded]').filter(has=page.locator(f'b[title="{key}"]'))

    def control(node):
        expect(node).to_be_visible()
        expect(node).to_be_enabled()
        expect(node).to_have_accessible_name(re.compile(r'\S'))
        node.evaluate('el => el.scrollIntoView({block:"center",behavior:"instant"})')
        assert node.evaluate('''el => {
            const r = el.getBoundingClientRect();
            return Math.min(r.width,r.height) >= 44 && r.left >= 0 && r.right <= innerWidth + 1 &&
                el.contains(document.elementFromPoint(r.left+r.width/2, r.top+r.height/2));
        }''')

    def activate(node):
        control(node)
        if width == 390:
            node.tap()
        else:
            node.focus()
            expect(node).to_be_focused()
            page.keyboard.press('Enter')

    def cleared():
        for node in (panel, refresh, error, iframe):
            expect(node).to_have_count(0)
        guard.clean(page)

    def closed():
        control(toggle)
        expect(toggle).to_have_attribute('aria-expanded', 'false')
        expect(toggle).to_have_accessible_name(m['checkPreview'])
        cleared()

    def expand(key):
        item = button(key)
        expect(item).to_have_attribute('aria-expanded', 'false')
        url = base + '/api/v1/jobs/' + jobs[key]['id'] + '/artifacts'
        with page.expect_response(url) as event:
            activate(item)
        assert event.value.status == 200
        expect(item).to_have_attribute('aria-expanded', 'true')
        expect(page.get_by_text(m['noLinkedArtifacts'], exact=True)).to_be_visible()
        if key == 'compile' and user != 'static':
            closed()
        else:
            expect(toggle).to_have_count(0)
            cleared()

    def read(node, html=None, *, status=200, fault=None):
        guard.clean(page)
        guard.expected = True
        with page.expect_request(endpoint):
            activate(node)
        # Observe each loading transition, including consecutive invalid replies.
        # Otherwise an old alert can satisfy the assertion for the next request.
        expect(panel).to_have_attribute('aria-busy', 'true')
        expect(panel).to_contain_text(m['loadingPreview'])
        expect(error).to_have_count(0)
        expect(iframe).to_have_count(0)
        request, guard.held = guard.held, None
        assert request is not None
        with page.expect_response(endpoint) as event:
            if fault is None:
                request.continue_()
            else:
                request.fulfill(status=status, json=fault, headers={'cache-control': 'private, no-store'})
        response = event.value
        assert response.status == status and response.headers['cache-control'] == 'private, no-store'
        if fault is None:
            assert response.headers['content-type'].startswith('application/json')
            if status == 200:
                exact(response.json(), receipt(job, html))
            else:
                assert PROBE not in response.text() and 'html' not in response.json()
        expect(toggle).to_have_attribute('aria-expanded', 'true')
        expect(panel).to_be_visible()
        expect(toggle).to_have_attribute('aria-controls', panel.get_attribute('id'))
        expect(panel).to_contain_text(m['checkPreviewHint'])
        guard.clean(page)

    def rejected(key):
        expect(error).to_be_visible()
        expect(error).to_have_attribute('role', 'alert')
        expect(error).to_have_text(m[key])
        expect(panel).to_have_attribute('aria-busy', 'false')
        expect(refresh).to_have_accessible_name(m['retry'])
        control(refresh)
        expect(iframe).to_have_count(0)
        expect(panel).not_to_contain_text(re.compile(f'{PRIVATE}|{PROBE}|{PREFIX}'))
        guard.clean(page)

    def rendered(heading):
        expect(iframe).to_be_visible()
        expect(iframe).to_have_attribute('sandbox', '')
        expect(iframe).to_have_attribute('title', m['htmlPreview'])
        expect(iframe).to_have_attribute('referrerpolicy', 'no-referrer')
        assert iframe.get_attribute('src') is None
        expect(frame.locator('h1')).to_have_text(heading)
        expect(frame.locator('h1')).to_be_visible()
        expect(frame.locator('p')).to_have_text('静态快照 · 靜態快照 Safe & sound <img>')
        expect(frame.locator('script,link,base,meta[http-equiv="refresh" i],iframe,form,button,a,img,svg,body style')).to_have_count(0)
        assert frame.locator('body').evaluate('''body => document.URL === 'about:srcdoc' && self.origin === 'null'
            && [...body.querySelectorAll('*')].every(el => !el.attributes.length)
            && document.documentElement.scrollWidth <= innerWidth''')
        doc = iframe.get_attribute('srcdoc')
        assert not any(s in doc for s in [PROBE, 'preview.invalid', 'display:none', *credentials])
        assert all(f"{rule} 'none'" in doc for rule in ('default-src', 'script-src', 'form-action', 'frame-src'))
        expect(error).to_have_count(0)
        expect(panel).to_have_attribute('aria-busy', 'false')
        expect(panel).to_contain_text(m['checkPreviewAttempt'].replace('{0}', str(job['attempts'])))
        expect(panel).to_contain_text(m['htmlPreviewHint'])
        for key in ('check_source_oid', 'check_target_oid'):
            expect(panel).to_contain_text(job[key])
        expect(refresh).to_have_accessible_name(m['refresh'])
        control(refresh)
        assert panel.evaluate('''(el,w) => innerWidth === w && document.documentElement.scrollWidth <= w &&
            [el, ...el.querySelectorAll('p,iframe,button')].every(n => {
                const r = n.getBoundingClientRect(); return r.left >= -1 && r.right <= w+1;
            })''', width)
        outer = page.content()
        assert page.url == location and not any(secret in outer for secret in credentials)
        assert page.evaluate('''probe => ![localStorage, sessionStorage].some(s => JSON.stringify(s).includes(probe))''', PROBE)
        guard.clean(page)

    def show(node, heading):
        html = document(heading)
        publish(db, ident, html)
        read(node, html)
        rendered(heading)

    expect(button('compile')).to_be_visible()
    expect(toggle).to_have_count(0)
    cleared()
    expand('compile')
    expect(page.locator('[data-job-log-filter]')).to_be_visible()
    assert api(f'jobs/{ident}/logs', token=guard.token)['items'][0]['content'] == PREFIX + 'old-claim\n'
    if user == 'static':
        missing(ident, guard.token, 403)
        cleared()
        return
    if user == 'operator':
        expect(page.locator('[data-job-attempts-toggle]')).to_have_count(0)
        missing(jobs['report']['id'], guard.token, 403)
    read(toggle, document('First snapshot'))
    rendered('First snapshot')
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        panel.screenshot(path=Path(folder) / f'check-preview-{user}-{lang}-{width}.png', animations='disabled')
    if width == 1440:
        expect(toggle).to_be_focused()
        page.keyboard.press('Tab')
        expect(refresh).to_be_focused()
    show(refresh, 'Fresh snapshot')
    if width == 1440:
        expect(refresh).to_be_focused()
        page.keyboard.press('Escape')
    else:
        activate(toggle)
    closed()
    expect(toggle).to_be_focused()
    logs(db, ident, (3, 'stdout', 'missing\n'))
    read(toggle, status=404)
    rejected('checkPreviewMissing')
    show(refresh, 'Retry snapshot')
    activate(button('compile'))
    expect(toggle).to_have_count(0)
    cleared()
    expand('compile')
    show(toggle, 'Reopened snapshot')

    if user == 'operator':
        # Withdraw only this server grant, leaving the login and Run intact.
        permissions = 'servers/' + shared['WEST'] + '/permissions'
        grant = dict(user_id=identity['user']['id'], manage=False, operate=False, can_use=False, deploy=False)
        try:
            api(permissions, grant, admin)
            missing(ident, guard.token, 403)
            api(f'jobs/{ident}/logs', token=guard.token, status=403)
            exact(api(path(ident), token=admin), receipt(job, document('Reopened snapshot')))
            expect(toggle).to_have_count(0, timeout=15000)
            expect(page.locator('[data-job-log-filter]')).to_have_count(0)
            cleared()
            assert api('auth/me', token=guard.token)['identity'] == identity
            assert api(f'runs/{run}/jobs?limit=25', token=guard.token)['items'] == []
        finally:
            try:
                page.close()
            finally:
                api(permissions, dict(grant, can_use=True), admin)
        return

    # Delay the already parsed real reply: cancelling a pending route alone
    # would never exercise the stale completion after a successful new GET.
    page.evaluate('''url => {
        const original = window.fetch;
        window.fetch = async (input, init) => {
            const response = await original(input, init);
            if (response.url !== url) return response;
            window.fetch = original;
            window.previewOptions = [init.cache, init.redirect];
            const read = response.json.bind(response);
            response.json = async () => {
                const parsed = await read();
                await new Promise(resolve => { window.releasePreview = resolve; });
                return parsed;
            };
            return response;
        };
        new MutationObserver(() => {
            if ([...document.querySelectorAll('iframe')].some(f => f.srcdoc.includes('Late snapshot')))
                window.stalePreview = true;
        }).observe(document.body, {childList:true, subtree:true, attributes:true, attributeFilter:['srcdoc']});
    }''', endpoint)
    late = document('Late snapshot')
    publish(db, ident, late)
    read(refresh, late)
    page.wait_for_function('() => !!window.releasePreview')
    assert page.evaluate('window.previewOptions') == ['no-store', 'error']
    expect(panel).to_have_attribute('aria-busy', 'true')
    activate(toggle)
    closed()
    show(toggle, 'Current snapshot')
    page.evaluate('''() => { window.releasePreview();
        return new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done()))); }''')
    rendered('Current snapshot')
    read(refresh, status=503, fault=dict(code='unavailable', message=PRIVATE, error=PRIVATE, details=dict(http_status=503)))
    rejected('couldNotLoadDataTryAgain')
    read(refresh, status=403, fault=dict(code='forbidden', message=PRIVATE, error=PRIVATE, details=dict(http_status=403)))
    rejected('accessDenied')
    show(refresh, 'Recovered snapshot')
    bad = receipt(job, document(PRIVATE))
    changes = [dict(job_id=jobs['waiting']['id']), dict(run_id=str(uuid4())), dict(attempt=2),
               dict(state_version=job['state_version'] - 1), dict(pr_id=str(uuid4())),
               dict(source_oid='d' * 40), dict(target_oid='e' * 40), dict(extra=PRIVATE),
               dict(attempt='3'), dict(html=None), dict(html=' \t'), dict(html='a\rb'), dict(html='a\nb'),
               dict(html='a\0b'), dict(html='界' * (LIMIT // 3 + 1))]
    for change in changes if lang == 'en' and width == 1440 else changes[:1]:
        read(refresh, fault={**bad, **change})
        rejected('htmlPreviewFailed')
    if lang == 'en' and width == 1440:
        for key in bad:
            read(refresh, fault={k: v for k, v in bad.items() if k != key})
            rejected('htmlPreviewFailed')
        stripped = f'<script>alert("{PROBE}")</script>'
        publish(db, ident, stripped)
        read(refresh, stripped)
        rejected('htmlPreviewFailed')
    show(refresh, 'Online snapshot')
    iframe.focus()
    context.set_offline(True)
    try:
        page.wait_for_function('() => !navigator.onLine')
        rejected('checkPreviewOffline')
        expect(refresh).to_be_focused()
        activate(refresh)
        rejected('checkPreviewOffline')
    finally:
        context.set_offline(False)
    page.wait_for_function('() => navigator.onLine')
    rejected('checkPreviewOffline')
    show(refresh, 'Back online')
    page.reload()
    expect(button('compile')).to_be_visible()
    expect(toggle).to_have_count(0)
    cleared()
    expand('compile')
    show(toggle, 'Reloaded snapshot')
    if lang == 'en' and width == 1440:
        # The SSE retention marker also invalidates an already displayed frame.
        with db:
            db.execute(INSERT, (ident, 8, None, 'expired', ''))
        expect(page.get_by_text(m['jobLogsExpired'].split('{0}')[0])).to_be_visible(timeout=10000)
        closed()
        read(toggle, status=404)
        rejected('checkPreviewMissing')
        # Start a fresh subscription before resetting the fixture's sequence.
        activate(button('compile'))
        cleared()
        publish(db, ident, document('After retention'))
        expand('compile')
        read(toggle, document('After retention'))
        rendered('After retention')
    for key in ('report', 'stopped', 'waiting'):
        expand(key)
    if lang == 'en' and width == 1440:
        expand('compile')
        show(toggle, 'Before sign-out')
        other = context.new_page()
        try:
            other.goto(base + '/logo.svg')
            with page.expect_navigation():
                other.evaluate("localStorage.removeItem('jewel_token')")
            expect(page.locator('[autocomplete=current-password]')).to_be_visible()
            expect(toggle).to_have_count(0)
            cleared()
        finally:
            other.close()


def main():
    install_opener(build_opener(ProxyHandler({}), shared['NoRedirect']()))
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    credentials = [fixture['STATIC']]
    with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=credentials) as (directory, admin, password),
          closing(sqlite3.connect(directory / 'jewel.db', timeout=5)) as db, sync_playwright() as pw):
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        credentials.extend((admin, password))
        run, jobs, member_password = seed(db, admin, credentials)
        wire(db, base, admin, jobs['compile'])
        browser = pw.chromium.launch(channel='chrome', timeout=20000, args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for width, height in ((1440, 900), (390, 844)):
                for lang in ('en', 'zh-CN', 'zh-TW'):
                    cases = [('admin', password), ('operator', member_password)]
                    if lang == 'en':
                        cases.append(('static', None))
                    for user, secret in cases:
                        print('Check preview:', user, lang, width, height, flush=True)
                        storage = [dict(name='jewel_locale', value=lang)]
                        if user == 'static':
                            storage.append(dict(name='jewel_token', value=fixture['STATIC']))
                        context = browser.new_context(viewport=dict(width=width, height=height), is_mobile=width == 390,
                                                      has_touch=width == 390, service_workers='block', timezone_id='UTC',
                                                      storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                        try:
                            exercise(context, db, base, admin, credentials, run, jobs, user, secret, lang, width)
                        finally:
                            context.close()
        finally:
            browser.close()
    print('Check preview: HTTP boundaries, 12 human cases and 2 static token exclusions OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    timer = threading.Timer(210, _thread.interrupt_main)
    timer.daemon = True
    timer.start()
    try:
        main()
    except (Exception, KeyboardInterrupt) as error:
        # No raw Playwright traces, HTML, credentials, headers or server bodies in CI.
        frames = [f.lineno for f in traceback.extract_tb(error.__traceback__) if Path(f.filename).name == Path(__file__).name]
        print(f'Check preview failed: {type(error).__name__}, script lines {frames}', file=sys.stderr)
        sys.exit(1)
    finally:
        timer.cancel()
