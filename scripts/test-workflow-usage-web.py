# SPDX-License-Identifier: GPL-3.0-or-later
"""Check workflow usage in Chrome with a disposable, already built JEWEL_TEST_BINARY.

The server reads real graph members, linked artifacts and upload reservations from
its temporary SQLite database. No worker is started or given SSH credentials.
"""
from contextlib import closing
import json
import os
from pathlib import Path
import re
import runpy
import sqlite3
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
messages = {lang: json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
            for lang in ('en', 'zh-TW', 'zh-CN')}
CONFIG = '''[probes]
interval_seconds=0
[jobs]
max_parallel_per_workflow=2
workspace_mib_per_workflow=5
artifact_mib_per_workflow=2
'''
MIB = 1 << 20
LINKED = 12345
WORKSPACE = dict(workspace_limit_bytes=5*MIB, workspace_per_slot_bytes=5*MIB//2)
FULL = dict(running=2, parallel_limit=2, artifact_bytes=2*MIB, artifact_limit_bytes=2*MIB, **WORKSPACE)
PARTIAL = dict(FULL, running=1, artifact_bytes=LINKED)
ITEM = dict(digest='d'*64, size=321, media_type='text/plain', created_at='2026-12-01 00:00:00',
            retention_until='2027-01-01 00:00:00')


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


def seed(db, admin):
    identity = api('auth/me', token=admin)['identity']
    assert identity['is_superadmin'] is True and identity['user']['kind'] == 'human'
    user = identity['user']['id']
    api('repositories', dict(owner='admin', name='jobs'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='jobs', title='Workflow usage'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    db.execute('PRAGMA foreign_keys=ON')
    with db:
        # No queued work. Keep the scheduler from recovering synthetic attempts.
        db.execute("""INSERT OR REPLACE INTO scheduler_leases(name,holder,expires_at)
                      VALUES('jobs','usage-web',datetime('now','+10 minutes'))""")
        db.executemany("""INSERT INTO servers(id,name,host,port,user,role,region)
                          VALUES(?1,?1,'127.0.0.1',?2,'runner','worker','local')""", [('east', 2221), ('west', 2222)])
        # Same Run and workflow name, two distinct batches and one pre-graph job.
        db.executemany("""INSERT INTO jobs(id,job_key,run_id,graph_id,runner_server_id,workflow_name,
                          trust_level,state,commands,attempts,started_at,finished_at,workflow_deadline)
                          VALUES(?1,?1,?2,?3,?4,'Checks','presubmit','succeeded','[["true"]]',1,
                                 CURRENT_TIMESTAMP,CURRENT_TIMESTAMP,unixepoch()+1800)""", [
            ('inspect', run, 'batch-a', 'east'), ('producer', run, 'batch-a', 'east'),
            ('reserving', run, 'batch-a', 'west'), ('unrelated', run, 'batch-b', 'west'),
            ('historical', run, None, 'east')])
        # Preserve access to just this job when the human loses the admin role.
        db.execute("INSERT INTO server_grants VALUES('east',?,0,0,1,0)", (user,))
        db.execute("UPDATE jobs SET delegated_by=? WHERE id='inspect'", (user,))
        db.execute("""UPDATE jobs SET state='running',finished_at=NULL,heartbeat_at=CURRENT_TIMESTAMP,
                      attempt_deadline=unixepoch()+1200 WHERE id IN ('producer','unrelated')""")
        db.execute("""INSERT INTO artifacts(digest,size,media_type,retention_until)
                      VALUES(?,?,'text/plain',datetime('now','+7 days'))""", ('a'*64, LINKED))
        db.execute("INSERT INTO job_artifacts(job_id,digest,name) VALUES('producer',?,'report')", ('a'*64,))
        reserve(db, 'unrelated', 'b', 777)
    api('jobs/inspect/artifacts', status=401)
    return run


def reserve(db, job, marker, size):
    db.execute('''INSERT INTO artifact_uploads(receipt,digest,server_id,job_id,job_version,admin,size_bytes)
                  SELECT ?,?,runner_server_id,id,state_version,1,? FROM jobs WHERE id=?''',
               (marker*32, marker*64, size, job))


def set_full(db, full):
    # Only a sibling changes. The inspected job keeps the same state_version.
    with db:
        if full:
            db.execute("""UPDATE jobs SET state='running',finished_at=NULL,heartbeat_at=CURRENT_TIMESTAMP,
                          attempt_deadline=unixepoch()+1200 WHERE id='reserving'""")
            reserve(db, 'reserving', 'c', 2*MIB - LINKED)
        else:
            db.execute("DELETE FROM artifact_uploads WHERE job_id='reserving'")
            db.execute("""UPDATE jobs SET state='succeeded',finished_at=CURRENT_TIMESTAMP,heartbeat_at=NULL
                          WHERE id='reserving'""")


def activate(control):
    page = control.page
    expect(control).to_be_enabled()
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    if page.viewport_size['width'] == 390:
        box = control.bounding_box()
        assert min(box['width'], box['height']) >= 44, box
        control.tap()
    else:
        control.focus()
        expect(control).to_be_focused()
        page.keyboard.press('Enter')


def job(page, key):
    return page.locator('button[aria-expanded]').filter(has=page.get_by_text(key, exact=True))


def no_workspace(panel):
    expect(panel.page.locator('[data-usage=workspace]')).to_have_count(0)
    for value in WORKSPACE.values():
        expect(panel).not_to_contain_text(str(value))


def no_usage(panel):
    expect(panel.page.locator('[data-workflow-usage]')).to_have_count(0)
    no_workspace(panel)


def check_locale(page, db, base, lang, m):
    page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
    expect(page.locator('html')).to_have_attribute('lang', lang)
    width = page.viewport_size['width']
    panel = page.get_by_role('region', name=m['artifacts'], exact=True)
    usage = panel.locator('[data-workflow-usage]')
    empty = panel.get_by_text(m['noLinkedArtifacts'], exact=True)
    refresh = panel.get_by_role('button', name=m['refresh'], exact=True)
    retry = panel.get_by_role('button', name=m['retry'], exact=True)
    endpoint = base + '/api/v1/jobs/inspect/artifacts'

    budget = m['workflowWorkspaceBudget']
    assert budget.count('{0}') == budget.count('{1}') == 1, lang

    def layout(state):
        expect(panel).to_be_visible()
        assert panel.evaluate('''el => document.documentElement.scrollWidth <= innerWidth &&
            [el, ...el.querySelectorAll('[data-workflow-usage], [data-usage], button, p')].every(node => {
                const box = node.getBoundingClientRect();
                return box.left >= 0 && box.right <= innerWidth + 1 && node.scrollWidth <= node.clientWidth + 1;
            })'''), (lang, width, state)
        if state in ('full', 'partial', 'error') and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
            panel.screenshot(path=Path(folder) / f'workflow-usage-{state}-{width}-{lang}.png')

    def check(expected, state):
        expect(empty).to_be_visible()
        expect(refresh).to_be_enabled()
        expect(panel.get_by_role('alert')).to_have_count(0)
        expect(usage).to_be_visible()
        for kind, key, current, maximum in [
            ('parallel', 'workflowConcurrency', 'running', 'parallel_limit'),
            ('artifacts', 'workflowArtifactUsage', 'artifact_bytes', 'artifact_limit_bytes'),
        ]:
            row = usage.locator(f'[data-usage={kind}]')
            if current not in expected:
                expect(row).to_have_count(0)
                continue
            used, limit = expected[current], expected[maximum]
            expect(row).to_be_visible()
            expect(row).to_contain_text(m[key].format(used, limit))
            warning = row.get_by_text(m['workflowLimitReached'], exact=True)
            if used >= limit:
                expect(warning).to_be_visible()
            else:
                expect(warning).to_have_count(0)
        if 'workspace_limit_bytes' in expected:
            total = expected['workspace_limit_bytes']
            per_slot = expected['workspace_per_slot_bytes']
            assert total % MIB == 0 and per_slot == total // expected['parallel_limit']
            assert MIB <= per_slot <= 2048*MIB
            row = usage.locator('[data-usage=workspace]')
            expect(row).to_be_visible()
            expect(row).to_have_text(budget.format(total, per_slot))
        else:
            no_workspace(panel)
        layout(state)

    def real(control, expected, state, key='inspect'):
        url = base + f'/api/v1/jobs/{key}/artifacts'
        with page.expect_response(url) as receipt:
            activate(control)
        response = receipt.value
        assert response.request.method == 'GET' and response.status == 200
        assert response.headers['cache-control'] == 'private, no-store'
        assert response.json() == dict(items=[], workflow_usage=expected), (lang, width, state)
        check(expected, state)

    def simulate(control, body, status=200):
        page.route(endpoint, lambda route: route.fulfill(status=status, json=body), times=1)
        with page.expect_response(endpoint) as response:
            activate(control)
        assert response.value.request.method == 'GET' and response.value.status == status

    set_full(db, True)
    real(job(page, 'inspect'), FULL, 'full')
    # Hold the GET before it reaches Jewel: old values must disappear even while
    # the request is pending. Release it against the updated real database.
    pending = []
    page.route(endpoint, lambda route: pending.append(route), times=1)
    with page.expect_request(endpoint):
        activate(refresh)
    expect(panel.get_by_text(m['loadingDetails'], exact=True)).to_be_visible()
    expect(refresh).to_be_disabled()
    no_usage(panel)
    set_full(db, False)
    with page.expect_response(endpoint) as updated:
        pending.pop().continue_()
    assert updated.value.json() == dict(items=[], workflow_usage=PARTIAL)
    check(PARTIAL, 'partial')

    # A lower limit can leave existing usage above either cap. Never clamp it.
    lowered = dict(FULL, parallel_limit=1, workspace_per_slot_bytes=5*MIB, artifact_limit_bytes=MIB)
    simulate(refresh, dict(items=[], workflow_usage=lowered))
    check(lowered, 'lowered')
    for single in (dict(PARTIAL, running=2), dict(FULL, running=1)):
        simulate(refresh, dict(items=[], workflow_usage=single))
        check(single, 'one-limit-reached')
    parallel = dict(running=0, parallel_limit=2)
    simulate(refresh, dict(items=[], workflow_usage=parallel))
    check(parallel, 'parallel-only')

    # Both older counters can be present without a workspace budget. Conversely,
    # a workspace budget requires concurrency, but no artifact quota.
    legacy = dict(parallel, artifact_bytes=LINKED, artifact_limit_bytes=2*MIB)
    uneven = dict(PARTIAL, parallel_limit=3, workspace_per_slot_bytes=5*MIB//3)
    for state, expected in [
        ('workspace-min', dict(parallel, workspace_limit_bytes=2*MIB, workspace_per_slot_bytes=MIB)),
        ('workspace-max', dict(running=0, parallel_limit=256, workspace_limit_bytes=256*2048*MIB,
                               workspace_per_slot_bytes=2048*MIB)),
        ('legacy-counters', legacy),
        ('workspace-remainder', uneven),
    ]:
        simulate(refresh, dict(items=[], workflow_usage=expected))
        check(expected, state)

    # 5 MiB leaves two bytes over three slots. Rounding to nearest gives the
    # wrong result, even though both values are within the per-slot range.
    invalid = [dict(uneven, workspace_per_slot_bytes=5*MIB//3 + 1), dict(PARTIAL, artifact_bytes=-1)]
    if lang == 'en' and width == 1440:
        invalid += [None, {}, [], dict(running=1), dict(parallel_limit=2), dict(artifact_bytes=1),
                    dict(artifact_limit_bytes=MIB), dict(parallel, artifact_bytes=0),
                    dict(legacy, running=0.5), dict(legacy, running='1'), dict(legacy, parallel_limit=0),
                    dict(legacy, parallel_limit=257), dict(PARTIAL, artifact_bytes=2**53),
                    dict(PARTIAL, artifact_limit_bytes=MIB+1), dict(PARTIAL, artifact_limit_bytes=2**41)]
        invalid += [
            WORKSPACE, dict(WORKSPACE, artifact_bytes=0, artifact_limit_bytes=MIB),
            dict(WORKSPACE, running=1), dict(WORKSPACE, parallel_limit=2),
            dict(legacy, workspace_limit_bytes=5*MIB), dict(legacy, workspace_per_slot_bytes=5*MIB//2),
            dict(PARTIAL, workspace_limit_bytes=5*MIB+1),  # Same floored share, total not whole MiB.
            dict(PARTIAL, workspace_limit_bytes=MIB, workspace_per_slot_bytes=MIB//2),
            dict(PARTIAL, workspace_limit_bytes=4097*MIB, workspace_per_slot_bytes=4097*MIB//2),
            dict(PARTIAL, workspace_limit_bytes=0, workspace_per_slot_bytes=0),
            dict(PARTIAL, parallel_limit=1),  # Stale share after reducing concurrency.
            dict(uneven, workspace_per_slot_bytes=5*MIB/3),
            dict(uneven, workspace_per_slot_bytes=5*MIB//3 - 1),
        ]
        for key, value in WORKSPACE.items():
            invalid.extend({**PARTIAL, key: bad} for bad in (None, True, str(value), -1, value+0.5, 2**53))
    for index, damaged in enumerate(invalid):
        simulate(retry if index else refresh, dict(items=[], workflow_usage=damaged))
        expect(panel.get_by_role('alert'), f'{lang} {width} invalid usage {index}: {damaged}').to_have_text(
            m['couldNotLoadDataTryAgain'])
        expect(retry).to_be_enabled()
        no_usage(panel)
        expect(empty).to_have_count(0)
        if not index:
            layout('error')
    if width == 390:
        # Exercise narrow glyphs independently of the host fonts. activate() rechecks the restored button before tapping.
        box = retry.bounding_box()
        assert min(box['width'], box['height']) >= 44, (lang, width, 'retry original', box)
        narrow = retry.evaluate('''el => {
            const style = el.getAttribute('style');
            try {
                el.style.fontSize = '2px';
                const {width, height} = el.getBoundingClientRect();
                return {width, height, fontSize: getComputedStyle(el).fontSize};
            } finally {
                if (style === null) el.removeAttribute('style');
                else el.setAttribute('style', style);
            }
        }''')
        assert narrow['fontSize'] == '2px' and min(narrow['width'], narrow['height']) >= 44, (
            lang, width, 'retry narrow glyphs', box, narrow)
    real(retry, PARTIAL, 'recovered')
    for status in (503, 403):
        simulate(refresh, {}, status=status)
        expect(panel.get_by_role('alert')).to_be_visible()
        no_usage(panel)
        expect(empty).to_have_count(0)
        real(retry, PARTIAL, f'recovered-{status}')

    # Older servers return only items. Keep the list and discard all usage.
    simulate(refresh, dict(items=[ITEM]))
    expect(panel.get_by_text('d'*12 + '…', exact=True)).to_be_visible()
    expect(panel.get_by_role('button', name=m['artifactDownload'], exact=True)).to_be_enabled()
    no_usage(panel)
    expect(empty).to_have_count(0)
    layout('legacy-response')
    real(refresh, PARTIAL, 'restored')
    real(job(page, 'unrelated'), dict(PARTIAL, artifact_bytes=777), 'other-batch', 'unrelated')
    # Hold a parsed success, so aborting a pending network request cannot mask
    # a late completion that restores the previous batch's workspace budget.
    other = base + '/api/v1/jobs/unrelated/artifacts'
    page.evaluate('''url => {
        const fetch = window.fetch;
        window.fetch = async (...args) => {
            const response = await fetch(...args);
            if (response.url !== url) return response;
            window.fetch = fetch;
            const read = response.json.bind(response);
            response.json = async () => {
                const parsed = await read();
                await new Promise(resolve => { window.releaseUsage = resolve; });
                return parsed;
            };
            return response;
        };
    }''', other)
    with page.expect_response(other) as late:
        activate(refresh)
    assert late.value.json() == dict(items=[], workflow_usage=dict(PARTIAL, artifact_bytes=777))
    page.wait_for_function('() => !!window.releaseUsage')
    expect(panel.get_by_text(m['loadingDetails'], exact=True)).to_be_visible()
    no_usage(panel)
    historical = dict(artifact_bytes=0, artifact_limit_bytes=2*MIB)
    real(job(page, 'historical'), historical, 'pre-graph', 'historical')
    page.evaluate('''() => {
        window.releaseUsage();
        delete window.releaseUsage;
        return new Promise(done => requestAnimationFrame(() => requestAnimationFrame(() => done())));
    }''')
    check(historical, 'late-response')
    expect(job(page, 'inspect')).to_have_attribute('aria-expanded', 'false')
    print(f'{lang} {width}: full, refresh, workspace bounds and floor, {len(invalid)} invalid replies, '
          'retry, denial, old responses and batch switch OK')


def check_restricted(page, base, role):
    endpoint = base + '/api/v1/jobs/inspect/artifacts'
    page.locator('aside nav').wait_for(state='attached')
    for lang, m in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.locator('html')).to_have_attribute('lang', lang)
        panel = page.get_by_role('region', name=m['artifacts'], exact=True)
        toggle = job(page, 'inspect')
        with page.expect_response(endpoint) as listed:
            activate(toggle)
        response = listed.value
        assert response.status == 200 and response.request.method == 'GET'
        assert response.headers['cache-control'] == 'private, no-store' and response.json() == dict(items=[])
        expect(panel.get_by_text(m['noLinkedArtifacts'], exact=True)).to_be_visible()
        no_usage(panel)

        # Even a syntactically valid admin reply must not expose counters to
        # this identity. A different item proves the new response was rendered.
        page.route(endpoint, lambda route: route.fulfill(json=dict(items=[ITEM], workflow_usage=FULL)), times=1)
        with page.expect_response(endpoint) as simulated:
            activate(panel.get_by_role('button', name=m['refresh'], exact=True))
        assert simulated.value.status == 200
        expect(panel.get_by_text('d'*12 + '…', exact=True)).to_be_visible()
        no_usage(panel)
        activate(toggle)
        expect(panel).to_have_count(0)
    print(f"{role} {page.viewport_size['width']}: items only, injected admin usage hidden in all locales OK")


def check_revocation(page, db, base, token):
    endpoint = base + '/api/v1/jobs/inspect/artifacts'
    m = messages[page.locator('html').get_attribute('lang')]
    panel = page.get_by_role('region', name=m['artifacts'], exact=True)
    with page.expect_response(endpoint) as before:
        activate(job(page, 'inspect'))
    assert before.value.json() == dict(items=[], workflow_usage=PARTIAL)
    expect(panel.locator('[data-usage=workspace]')).to_be_visible()
    try:
        with db:
            db.execute("UPDATE users SET is_superadmin=0 WHERE username='admin'")
        # Keep the same signed-in tab, job, state version and server grant.
        # The server must re-evaluate the role before returning the list.
        with page.expect_response(endpoint) as after:
            activate(panel.get_by_role('button', name=m['refresh'], exact=True))
        assert after.value.status == 200 and after.value.json() == dict(items=[])
        assert after.value.headers['cache-control'] == 'private, no-store'
        expect(panel.get_by_text(m['noLinkedArtifacts'], exact=True)).to_be_visible()
        no_usage(panel)
        with page.expect_response(base + '/api/v1/bootstrap') as boot:
            page.reload()
        assert boot.value.json()['identity']['is_superadmin'] is False
        check_restricted(page, base, 'demoted member')
        api('jobs/producer/artifacts', token=token, status=403)
    finally:
        with db:
            db.execute("UPDATE users SET is_superadmin=1 WHERE username='admin'")


def exercise(browser, db, base, run, password, width, height, credentials):
    mobile = width == 390
    storage = None
    if password is None:
        token = dict(name='jewel_token', value=fixture['STATIC'])
        storage = dict(cookies=[], origins=[dict(origin=base, localStorage=[token])])
    page = browser.new_page(viewport=dict(width=width, height=height), is_mobile=mobile, has_touch=mobile,
                            service_workers='block', storage_state=storage)
    errors = []

    def local_only(route):
        request = route.request
        login = password is not None and request.url == base + '/api/v1/auth/login' and request.method == 'POST'
        if not request.url.startswith(base + '/') or (request.method not in ('GET', 'HEAD') and not login):
            errors.append('Blocked a nonlocal request or unexpected write')
            return route.abort()
        route.continue_()

    try:
        page.set_default_timeout(12000)
        page.context.route('**/*', local_only)
        page.on('pageerror', lambda error: errors.append(str(error)))
        if password is None:
            with page.expect_response(base + '/api/v1/bootstrap') as boot:
                page.goto(base + '/#/run/' + run)
            assert boot.value.json()['identity'] is None
            check_restricted(page, base, 'static token')
            assert not errors, errors
            return
        page.goto(base)
        login = page.locator('[autocomplete=current-password]')
        login.fill(password)
        with page.expect_response(base + '/api/v1/auth/login') as signed_in:
            login.press('Enter')
        assert signed_in.value.status == 200
        token = signed_in.value.json()['token']
        credentials.append(token)
        page.locator('aside nav').wait_for(state='attached')
        page.goto(base + '/#/run/' + run)
        for lang, m in messages.items():
            check_locale(page, db, base, lang, m)
            assert not errors, errors
        check_revocation(page, db, base, token)
        assert not errors, errors
    finally:
        page.context.close()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    credentials = [fixture['STATIC']]
    with fixture['instance'](config_text=CONFIG, extra_secrets=credentials) as (directory, admin, password), \
            closing(sqlite3.connect(directory / 'jewel.db', timeout=5)) as db, sync_playwright() as playwright:
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        run = seed(db, admin)
        browser = playwright.chromium.launch(channel='chrome', args=['--no-proxy-server'], timeout=20000)
        try:
            for width, height in [(1440, 900), (390, 844)]:
                exercise(browser, db, base, run, password, width, height, credentials)
                exercise(browser, db, base, run, None, width, height, credentials)
        finally:
            browser.close()
