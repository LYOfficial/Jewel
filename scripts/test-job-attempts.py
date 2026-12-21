# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline Chrome acceptance for Run → Jobs → Worker assignments.

Run with an already built JEWEL_TEST_BINARY and optionally JEWEL_UI_SCREENSHOTS.
The disposable server handles login, workflow submission, history and artifacts.
Only assignment GETs receive synthetic replies. No worker, SSH key or assignment table is needed.
"""
from contextlib import closing
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import sqlite3
import sys
import traceback
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
EAST, WEST, TRUSTED = (str(uuid4()) for _ in range(3))
MARKER = 'fixture-private-diagnostic'
DENIED = dict(code='forbidden', error=MARKER, message=MARKER, details=dict(http_status=403))


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected Jewel redirect')


def seed(db, admin, credentials):
    initial = api('admin/members', dict(username='operator'), admin, 201)['initial_password']
    member = api('auth/login', dict(username='operator', password=initial))['token']
    password = secrets.token_hex(24)
    credentials.extend((initial, member, password))
    api('auth/change-password', dict(username='operator', password=password), member)
    identity = api('auth/me', token=member)['identity']
    assert identity['is_superadmin'] is False
    repo = api('repositories', dict(owner='operator', name='checks'), admin, 201)['repository']['id']
    actor = api('auth/me', token=admin)['identity']['user']['id']
    task = api('tasks', dict(owner='operator', repository='checks', title='Worker history', mode='single'), admin, 201)
    run = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
    path = f'runs/{run}/jobs'
    db.execute('PRAGMA foreign_keys=ON')
    with db:
        db.execute("""INSERT OR REPLACE INTO scheduler_leases(name,holder,expires_at)
                      VALUES('jobs','attempts-web',datetime('now','+15 minutes'))""")
        db.executemany("""INSERT INTO servers(id,name,host,port,user,role,region)
                          VALUES(?,?,'127.0.0.1',?,'fixture',?,'local')""", [
            (EAST, 'east-current', 2201, 'worker'), (WEST, 'west-current', 2202, 'worker'),
            (TRUSTED, 'trusted-current', 2203, 'trusted')])
        db.execute('INSERT INTO server_grants VALUES(?,?,0,0,1,0)', (WEST, identity['user']['id']))

    # The member owns a real delegated job and can read its ordinary details.
    for token, trust, keys in [(admin, 'presubmit', ['waiting', 'stopped']), (admin, 'postsubmit', ['report']),
                               (member, 'presubmit', ['compile'])]:
        workflow = 'name: Checks\njobs:\n' + ''.join(f'  {key}:\n    steps: [{{run: echo fixture}}]\n' for key in keys)
        created = api(path, dict(workflow=workflow, trust_level=trust), token, 201)['items']
        assert {item['job_key'] for item in created} == set(keys)
    # Set up the job summaries without claiming anything. Keep the unclaimed job
    # at zero attempts and use the versions returned by the real compact history.
    with db:
        # Periodic Run refreshes pin the window at the selected job. Keep the
        # next test case below it even if those reads occur during a slow test.
        db.execute("""UPDATE jobs SET created_at=datetime('now', CASE job_key
                      WHEN 'compile' THEN '-21 minutes' WHEN 'report' THEN '-22 minutes'
                      WHEN 'stopped' THEN '-23 minutes' ELSE '-24 minutes' END) WHERE run_id=?""", (run,))
        db.executemany("""UPDATE jobs SET state=?1, attempts=?2, state_version=?3, runner_server_id=?4,
                          started_at=datetime('now','-20 minutes'),
                          finished_at=CASE WHEN ?1!='running' THEN CURRENT_TIMESTAMP END,
                          heartbeat_at=CASE WHEN ?1='running' THEN CURRENT_TIMESTAMP END,
                          attempt_deadline=CASE WHEN ?1='running' THEN unixepoch()+1200 END
                          WHERE run_id=?5 AND job_key=?6""", [
            ('succeeded', 3, 7, WEST, run, 'compile'), ('running', 1, 1, TRUSTED, run, 'report'),
            ('cancelled', 1, 2, EAST, run, 'stopped')])
        # Trusted membership is a pinned merge check, never just a postsubmit label.
        pr, origin, base, merged = str(uuid4()), 'a'*40, 'b'*40, 'c'*40
        source = '.github/workflows/checks.yml'
        db.execute("""INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch,state)
                      VALUES(?,?,'Fixture','','agent/'||?,'main','merged')""", (pr, repo, run))
        db.execute('INSERT INTO merge_revisions(pr_id,source_oid,target_oid,merge_oid) VALUES(?,?,?,?)',
                   (pr, origin, base, merged))
        db.execute("INSERT INTO agent_dispatch(run_id,phase,pr_id) VALUES(?,'done',?)", (run, pr))
        db.execute("""INSERT INTO merge_check_subscriptions(run_id,actor,pr_id,attempt,outcome)
                      VALUES(?,?,?,'fixture','matched')""", (run, actor, pr))
        db.execute("""INSERT INTO workflow_grants(run_id,actor,repository_id,branch,revision,path)
                      VALUES(?,?,?,'main',?,?)""", (run, actor, repo, base, source))
        db.execute("""INSERT INTO merge_check_jobs SELECT id,?,?,'report' FROM jobs
                      WHERE run_id=? AND job_key='report'""", (pr, source, run))
        db.execute("""INSERT INTO trusted_jobs SELECT job_id,?,'report','fixture',?,?
                      FROM merge_check_jobs WHERE pr_id=?""", (run, origin, merged, pr))
    history = path + '?limit=25'
    jobs = {j['job_key']: j for j in api(history, token=admin)['items']}
    assert api(history, token=member)['items'] == [jobs['compile']]
    assert jobs['compile']['runner_server_id'] == WEST and jobs['report']['state'] == 'running'
    assert jobs['report']['trusted'] is True and jobs['report']['merge_oid'] == merged
    assert jobs['waiting']['attempts'] == 0 and jobs['stopped']['state'] == 'cancelled'
    return run, jobs, password


def receipt(job, *items):
    return dict(job_id=job['id'], run_id=job['run_id'], state_version=job['state_version'],
                attempts=job['attempts'], items=list(items))


def attempt(number, server, name, state):
    start = 1796000000 + 300 * number
    return dict(attempt=number, server_id=server, name=name, role='trusted' if server == TRUSTED else 'worker',
                claimed_at=start, ended_at=None if state == 'running' else start + 121, state=state)


# Each comparison is with the target bound at claim time. Even on the same
# worker, a later claim says nothing about an older row without the field.
FIRST = attempt(1, EAST, 'old-east-' + 'x' * 52, 'failed')
SECOND = dict(attempt(2, EAST, 'renamed-east', 'requeued'), cross_region=True)
LAST = dict(attempt(3, WEST, 'replacement-west', 'succeeded'), cross_region=False)
ACTIVE = dict(attempt(1, TRUSTED, 'trusted-report', 'running'), cross_region=True)
STOPPED = attempt(1, EAST, 'interrupted-east', 'cancelled')


def malformed(good):
    first, middle, last = good['items']
    for field, value in [('run_id', str(uuid4())), ('state_version', good['state_version'] - 1),
                         ('state_version', str(good['state_version'])), ('attempts', 4), ('attempts', '3'),
                         ('host', MARKER), ('items', None), ('items', [None]), ('items', [first, last]),
                         ('items', [first, middle]), ('items', [middle, first, last]),
                         ('items', [first, middle, middle, last]), ('items', [first, first, last])]:
        yield field, {**good, field: value}
    for field in good:
        yield 'missing ' + field, {k: v for k, v in good.items() if k != field}
    for field in first:  # The legacy row has only the required fields.
        yield 'missing row ' + field, dict(good, items=[first, {k: v for k, v in middle.items() if k != field}, last])
    for value in (None, 0, 1, 'false'):
        yield f'cross_region={json.dumps(value)}', dict(good, items=[first, dict(middle, cross_region=value), last])
    yield 'raw target region', dict(good, items=[dict(first, target_region=MARKER), middle, last])
    for field, value in [('attempt', 0), ('attempt', 2.5), ('attempt', '2'), ('role', 'deploy'),
                         ('name', '  '), ('name', 42), ('server_id', ''), ('server_id', None), ('env', MARKER),
                         ('claimed_at', None), ('claimed_at', -1), ('claimed_at', 1.5), ('claimed_at', '1'),
                         ('ended_at', None), ('ended_at', middle['claimed_at'] - 1), ('ended_at', 2**53),
                         ('ended_at', middle['ended_at'] + 0.5), ('ended_at', str(middle['ended_at'])),
                         ('state', 'running'), ('state', 'queued')]:
        yield 'row ' + field, dict(good, items=[first, {**middle, field: value}, last])
    yield 'running before last', dict(good, items=[dict(first, state='running', ended_at=None), middle, last])
    yield 'succeeded before last', dict(good, items=[dict(first, state='succeeded'), middle, last])
    for change in (dict(server_id=EAST), dict(role='trusted'), dict(state='failed'), dict(state='running', ended_at=None)):
        yield 'summary mismatch', dict(good, items=[first, middle, {**last, **change}])


class Offline:
    def __init__(self, context, base):
        self.base = base
        self.token = self.expected = self.pending = None
        self.errors = []
        context.route('**/*', self.route)
        context.route_web_socket('**/*', lambda ws: ws.close())
        context.on('weberror', lambda _: self.errors.append('JavaScript error'))
        context.on('dialog', lambda dialog: (self.errors.append('dialog'), dialog.dismiss()))

    def route(self, route):
        req = route.request
        login = req.url == self.base + '/api/v1/auth/login' and req.method == 'POST' and not self.token
        if not req.url.startswith(self.base + '/') or (req.method != 'GET' and not login):
            self.errors.append('Unexpected origin or write')
            return route.abort()
        if '/attempts' in urlsplit(req.url).path and '/api/v1/jobs/' in req.url:
            if (req.url != self.expected or req.post_data is not None or not self.token
                    or req.headers.get('authorization') != 'Bearer ' + self.token):
                self.errors.append('Unexpected, duplicate or unauthenticated assignment request')
                return route.abort()
            self.expected = None
            self.pending = route
            return
        # Leave the real Run and log event streams unbuffered.
        route.continue_()

    def clean(self):
        assert not self.errors and self.expected is self.pending is None


def exercise(context, base, run, jobs, lang, width, user, password, credentials):
    m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    offline = Offline(context, base)
    page = context.new_page()
    page.set_default_timeout(10000)
    if user == 'static':
        offline.token = fixture['STATIC']
    page.goto(base)
    if user != 'static':
        page.locator('[autocomplete=username]').fill(user)
        login = page.locator('[autocomplete=current-password]')
        login.fill(password)
        with page.expect_response(base + '/api/v1/auth/login') as response:
            login.press('Enter')
        assert response.value.status == 200
        offline.token = response.value.json()['token']
        credentials.append(offline.token)
    page.locator('aside nav').wait_for(state='attached')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    page.goto(base + '/#/run/' + run)
    panel = page.locator('[data-job-attempts]')
    toggle, refresh, error, partial, empty = [page.locator(f'[data-job-attempts-{name}]')
                                              for name in ('toggle', 'refresh', 'error', 'partial', 'empty')]
    rows = page.locator('[data-job-attempt]')
    regions = page.locator('[data-attempt-region]')
    region_labels = {'cross': m['attemptRegionCross'], 'same': m['attemptRegionSame'],
                     'unknown': m['attemptRegionUnknown']}
    assert len(set(region_labels.values())) == 3

    def control(node):
        expect(node).to_be_visible()
        expect(node).to_be_enabled()
        expect(node).to_have_accessible_name(re.compile(r'\S'))
        box = node.bounding_box()
        assert box and min(box['width'], box['height']) >= 44

    def activate(node):
        if node is toggle or node is refresh or width == 390:
            control(node)
        node.evaluate('el => el.scrollIntoView({block:"center"})')
        if width == 390:
            node.tap()
        else:
            node.focus()
            expect(node).to_be_focused()
            page.keyboard.press('Enter')

    def job(key):
        return page.locator('button[aria-expanded]').filter(has=page.locator(f'b[title="{key}"]'))

    def cleared():
        for node in (rows, regions, error, partial, empty):
            expect(node).to_have_count(0)
        offline.clean()

    def closed():
        control(toggle)
        expect(toggle).to_have_accessible_name(m['workerHistory'])
        expect(toggle).to_have_attribute('aria-expanded', 'false')
        expect(panel).to_be_hidden()
        expect(refresh).to_be_hidden()
        cleared()

    def expand(key):
        button = job(key)
        expect(button).to_have_attribute('aria-expanded', 'false')
        offline.clean()
        with page.expect_response(base + '/api/v1/jobs/' + jobs[key]['id'] + '/artifacts') as event:
            activate(button)
        assert event.value.status == 200 and event.value.json()['items'] == []
        expect(button).to_have_attribute('aria-expanded', 'true')
        expect(page.get_by_text(m['noLinkedArtifacts'], exact=True)).to_be_visible()
        if user == 'admin':
            closed()
            expect(button.locator('..').locator('[data-job-attempts-toggle]')).to_be_visible()
        else:
            expect(toggle).to_have_count(0)
            expect(panel).to_have_count(0)
            expect(refresh).to_have_count(0)
            expect(page.get_by_text(m['workerHistory'], exact=True)).to_have_count(0)
            cleared()

    def layout(stage):
        card = panel.locator('..')
        card.evaluate('el => el.scrollIntoView({block:"center"})')
        if width == 390:
            assert card.evaluate('''el => {
                const {top, bottom, left, width} = el.getBoundingClientRect();
                return [top + 4, bottom - 4].every(y => el.contains(document.elementFromPoint(left + width / 2, y)));
            }''')
        assert panel.evaluate('''(el, width) => innerWidth === width && document.documentElement.scrollWidth <= width &&
            [el.parentElement, ...el.parentElement.querySelectorAll(
                'button, div, p, li, strong, code, time, [data-attempt-region]')].every(n => {
                const r = n.getBoundingClientRect();
                return r.left >= -1 && r.right <= width + 1 && (!n.clientWidth || n.scrollWidth <= n.clientWidth + 1);
            })''', width)
        if stage in ('retried', 'denied'):
            # A narrow font must not reduce the refresh or retry hit area.
            assert refresh.evaluate('''el => {
                const style = el.getAttribute('style');
                try {
                    el.style.fontSize = '2px';
                    const {width, height} = el.getBoundingClientRect();
                    return getComputedStyle(el).fontSize === '2px' && Math.min(width, height) >= 44;
                } finally {
                    if (style === null) el.removeAttribute('style');
                    else el.setAttribute('style', style);
                }
            }''')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            card.screenshot(path=Path(folder) / f'job-attempts-{lang}-{width}-{stage}.png', animations='disabled')
        offline.clean()

    def begin(key, node):
        offline.clean()
        endpoint = base + '/api/v1/jobs/' + jobs[key]['id'] + '/attempts'
        offline.expected = endpoint
        with page.expect_request(endpoint):
            activate(node)
        expect(panel).to_be_visible()
        expect(toggle).to_have_attribute('aria-expanded', 'true')
        expect(toggle).to_have_attribute('aria-controls', panel.get_attribute('id'))
        expect(panel).to_have_attribute('aria-busy', 'true')
        expect(panel).to_contain_text(m['loadingDetails'])
        request, offline.pending = offline.pending, None
        assert request is not None
        cleared()
        return request

    def deliver(key, node, body, status=200):
        request = begin(key, node)
        with page.expect_response(request.request.url) as event:
            request.fulfill(status=status, json=body, headers={'cache-control': 'private, no-store'})
        assert event.value.status == status

    def read(key, node, body, status=200):
        deliver(key, node, body, status)
        expect(panel).to_have_attribute('aria-busy', 'false')
        expect(panel).to_contain_text(m['assignmentHint'])
        expect(panel).not_to_contain_text(MARKER)
        control(refresh)
        offline.clean()

    def rejected(denied=False):
        expect(error).to_be_visible()
        expect(error).to_have_attribute('role', 'alert')
        expect(error).to_have_text(m['inboxExpired' if denied else 'couldNotLoadDataTryAgain'])
        expect(refresh).to_have_accessible_name(m['retry'])
        for node in (rows, regions, empty, partial):
            expect(node).to_have_count(0)
        for label in region_labels.values():
            expect(panel.get_by_text(label, exact=True)).to_have_count(0)
        text = panel.text_content()
        assert all(item[k] not in text for item in (FIRST, SECOND, LAST, ACTIVE, STOPPED) for k in ('name', 'server_id'))
        offline.clean()

    def ready(body):
        expect(error).to_have_count(0)
        expect(refresh).to_have_accessible_name(m['refresh'])
        missing = body['attempts'] - len(body['items'])
        if missing:
            expect(partial).to_be_visible()
            expect(partial).to_contain_text(m['historyGap'])
            expect(partial).to_contain_text(f"{len(body['items'])}/{body['attempts']}")
        else:
            expect(partial).to_have_count(0)
        if body['attempts']:
            expect(empty).to_have_count(0)
        else:
            expect(empty).to_be_visible()
            expect(empty).to_have_text(m['notClaimed'])
        expect(rows).to_have_count(len(body['items']))
        expect(regions).to_have_count(len(body['items']))
        for i, item in enumerate(body['items']):
            row = rows.nth(i)
            expect(row).to_be_visible()
            expect(row).to_have_js_property('tagName', 'LI')
            expect(row).to_have_attribute('data-job-attempt', str(item['attempt']))
            kind = {True: 'cross', False: 'same', None: 'unknown'}[item.get('cross_region')]
            region = row.locator(f'[data-attempt-region="{kind}"]')
            expect(region).to_be_visible()
            expect(region).to_have_text(region_labels[kind])
            for value in (f"#{item['attempt']}", item['name'], item['server_id'],
                          m['terms'][item['role']], m['terms'][item['state']]):
                expect(row).to_contain_text(value)
            stamps = [item['claimed_at']]
            if item['ended_at'] is not None:
                stamps.append(item['ended_at'])
            times = row.locator('time')
            expect(times).to_have_count(len(stamps))
            local = page.evaluate('''([lang, stamps]) => stamps.map(seconds =>
                new Date(seconds * 1000).toLocaleString(lang, {hour12: false}))''', [lang, stamps])
            for index, stamp in enumerate(stamps):
                iso = datetime.fromtimestamp(stamp, timezone.utc).isoformat(timespec='milliseconds').replace('+00:00', 'Z')
                expect(times.nth(index)).to_have_attribute('datetime', iso)
                expect(times.nth(index)).to_be_visible()
                expect(times.nth(index)).to_have_text(local[index])
        expect(panel).not_to_contain_text(re.compile(r'(east|west|trusted)-current|127\.0\.0\.1|Invalid Date'))
        offline.clean()

    expect(job('compile')).to_be_visible()
    expect(toggle).to_have_count(0)
    expect(panel).to_have_count(0)
    expand('compile')
    if user != 'admin':
        return

    full = receipt(jobs['compile'], FIRST, SECOND, LAST)
    suffix = receipt(jobs['compile'], SECOND, LAST)
    legacy = receipt(jobs['compile'])
    read('compile', toggle, full)
    ready(full)
    layout('retried')
    if width == 1440:
        toggle.focus()
        page.keyboard.press('Tab')
        expect(refresh).to_be_focused()
    read('compile', refresh, DENIED, 403)
    rejected(denied=True)
    layout('denied')
    read('compile', refresh, suffix)
    ready(suffix)
    expect(panel).not_to_contain_text(FIRST['name'])
    layout('partial')
    read('compile', refresh, dict(full, job_id=jobs['report']['id']))
    rejected()
    read('compile', refresh, legacy)
    ready(legacy)
    activate(toggle)
    closed()

    # Delay the already parsed JSON. Holding only a route can silently turn the
    # late response test into a cancellation test when Chromium aborts the GET.
    page.evaluate('''url => {
        const original = window.fetch;
        window.fetch = async (input, init) => {
            if (new URL(input, location.href).href !== url) return original(input, init);
            window.fetch = original;
            const response = await original(input, init);
            const read = response.json.bind(response);
            response.json = async () => {
                const parsed = await read();
                await new Promise(resolve => { window.releaseAttempts = resolve; });
                return parsed;
            };
            return response;
        };
    }''', base + '/api/v1/jobs/' + jobs['compile']['id'] + '/attempts')
    deliver('compile', toggle, full)
    page.wait_for_function('() => !!window.releaseAttempts')
    activate(toggle)
    closed()
    read('compile', toggle, DENIED, 403)
    rejected(denied=True)
    page.evaluate('() => window.releaseAttempts()')
    page.evaluate('() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done())))')
    rejected(denied=True)
    read('compile', refresh, full)
    ready(full)

    if lang == 'en' and width == 1440:
        for index, (case, damaged) in enumerate(malformed(full), 1):
            print('Reject:', index, case, flush=True)
            read('compile', refresh, damaged)
            rejected()
        read('compile', refresh, full)
        ready(full)

    # Reload while private rows are visible. Returning to the same job still
    # requires a new explicit read; the reply now has a historical gap.
    page.reload()
    expect(page.locator('html')).to_have_attribute('lang', lang)
    expect(job('compile')).to_be_visible()
    expect(toggle).to_have_count(0)
    cleared()
    expand('compile')
    read('compile', toggle, suffix)
    ready(suffix)
    for key, items in [('report', [ACTIVE]), ('stopped', [STOPPED]), ('waiting', [])]:
        expand(key)
        body = receipt(jobs[key], *items)
        read(key, toggle, body)
        ready(body)
        if key == 'report':
            layout('trusted')
    layout('empty')
    if lang == 'en' and width == 1440:
        # A different tab ending this session must also clear the selected job.
        page.reload()
        expand('compile')
        read('compile', toggle, full)
        ready(full)
        other = context.new_page()
        try:
            other.goto(base + '/logo.svg')
            with page.expect_navigation():
                other.evaluate("localStorage.removeItem('jewel_token')")
            expect(page.locator('[autocomplete=current-password]')).to_be_visible()
            expect(toggle).to_have_count(0)
            expect(panel).to_have_count(0)
            cleared()
        finally:
            other.close()


def main():
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    credentials = [fixture['STATIC']]
    with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=credentials) as (directory, admin, password),
          closing(sqlite3.connect(directory / 'jewel.db', timeout=5)) as db, sync_playwright() as pw):
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        run, jobs, member_password = seed(db, admin, credentials)
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for width, height in ((1440, 900), (390, 844)):
                cases = [('operator', 'en'), ('static', 'en')] + [('admin', lang) for lang in ('en', 'zh-CN', 'zh-TW')]
                for user, lang in cases:
                    print('Worker assignments:', user, lang, width, height, flush=True)
                    storage = [dict(name='jewel_locale', value=lang)]
                    if user == 'static':
                        storage.append(dict(name='jewel_token', value=fixture['STATIC']))
                    context = browser.new_context(viewport=dict(width=width, height=height), is_mobile=width == 390,
                                                  has_touch=width == 390, service_workers='block', timezone_id='UTC',
                                                  storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                    try:
                        exercise(context, base, run, jobs, lang, width, user,
                                 password if user == 'admin' else member_password, credentials)
                    finally:
                        context.close()
        finally:
            browser.close()
    print('Worker assignments: roles, on-demand reads, claim-time regions, retries, gaps, '
          'stale and invalid replies, reload and layout OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    try:
        main()
    except Exception as error:
        # Browser failures may contain login fields, headers or response bodies.
        frames = [f.lineno for f in traceback.extract_tb(error.__traceback__) if Path(f.filename).name == Path(__file__).name]
        print(f'Worker assignments failed: {type(error).__name__}, script lines {frames}', file=sys.stderr)
        sys.exit(1)
