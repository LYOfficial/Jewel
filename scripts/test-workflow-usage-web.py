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
artifact_mib_per_workflow=2
'''
MIB = 1 << 20
LINKED = 12345
FULL = dict(running=2, parallel_limit=2, artifact_bytes=2*MIB, artifact_limit_bytes=2*MIB)
PARTIAL = dict(FULL, running=1, artifact_bytes=LINKED)


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


def seed(db, admin):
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
        db.execute("""UPDATE jobs SET state='running',finished_at=NULL,heartbeat_at=CURRENT_TIMESTAMP,
                      attempt_deadline=unixepoch()+1200 WHERE id IN ('producer','unrelated')""")
        db.execute("""INSERT INTO artifacts(digest,size,media_type,retention_until)
                      VALUES(?,?,'text/plain',datetime('now','+7 days'))""", ('a'*64, LINKED))
        db.execute("INSERT INTO job_artifacts(job_id,digest,name) VALUES('producer',?,'report')", ('a'*64,))
        reserve(db, 'unrelated', 'b', 777)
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

    def job(key):
        return page.locator('button[aria-expanded]').filter(has=page.get_by_text(key, exact=True))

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
        assert response.value.request.method == 'GET'

    set_full(db, True)
    real(job('inspect'), FULL, 'full')
    # Hold the GET before it reaches Jewel: old values must disappear even while
    # the request is pending. Release it against the updated real database.
    pending = []
    page.route(endpoint, lambda route: pending.append(route), times=1)
    with page.expect_request(endpoint):
        activate(refresh)
    expect(panel.get_by_text(m['loadingDetails'], exact=True)).to_be_visible()
    expect(refresh).to_be_disabled()
    expect(usage).to_have_count(0)
    set_full(db, False)
    with page.expect_response(endpoint) as updated:
        pending.pop().continue_()
    assert updated.value.json() == dict(items=[], workflow_usage=PARTIAL)
    check(PARTIAL, 'partial')

    # A lower limit can leave existing usage above either cap. Never clamp it.
    lowered = dict(FULL, parallel_limit=1, artifact_limit_bytes=MIB)
    simulate(refresh, dict(items=[], workflow_usage=lowered))
    check(lowered, 'lowered')
    for single in (dict(PARTIAL, running=2), dict(FULL, running=1)):
        simulate(refresh, dict(items=[], workflow_usage=single))
        check(single, 'one-limit-reached')
    parallel = dict(running=0, parallel_limit=2)
    simulate(refresh, dict(items=[], workflow_usage=parallel))
    check(parallel, 'parallel-only')

    invalid = [dict(PARTIAL, artifact_bytes=-1)]
    if lang == 'en' and width == 1440:
        invalid += [None, {}, [], dict(running=1), dict(parallel_limit=2), dict(artifact_bytes=1),
                    dict(artifact_limit_bytes=MIB), dict(parallel, artifact_bytes=0),
                    dict(PARTIAL, running=0.5), dict(PARTIAL, running='1'), dict(PARTIAL, parallel_limit=0),
                    dict(PARTIAL, parallel_limit=257), dict(PARTIAL, artifact_bytes=2**53),
                    dict(PARTIAL, artifact_limit_bytes=MIB+1), dict(PARTIAL, artifact_limit_bytes=2**41)]
    for index, damaged in enumerate(invalid):
        simulate(retry if index else refresh, dict(items=[], workflow_usage=damaged))
        expect(panel.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
        expect(retry).to_be_enabled()
        expect(usage).to_have_count(0)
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
    simulate(refresh, {}, status=503)
    expect(panel.get_by_role('alert')).to_be_visible()
    expect(usage).to_have_count(0)
    expect(empty).to_have_count(0)
    real(retry, PARTIAL, 'service-recovered')

    # Older servers return only items. Keep the existing list and discard both counters.
    item = dict(digest='d'*64, size=321, media_type='text/plain', created_at='2026-12-01 00:00:00',
                retention_until='2027-01-01 00:00:00')
    simulate(refresh, dict(items=[item]))
    expect(panel.get_by_text('d'*12 + '…', exact=True)).to_be_visible()
    expect(panel.get_by_role('button', name=m['artifactDownload'], exact=True)).to_be_enabled()
    expect(usage).to_have_count(0)
    expect(empty).to_have_count(0)
    layout('legacy-response')
    real(refresh, PARTIAL, 'restored')
    real(job('unrelated'), dict(PARTIAL, artifact_bytes=777), 'other-batch', 'unrelated')
    real(job('historical'), dict(artifact_bytes=0, artifact_limit_bytes=2*MIB), 'pre-graph', 'historical')
    expect(job('inspect')).to_have_attribute('aria-expanded', 'false')
    print(f'{lang} {width}: full, refresh, lower limits, invalid usage, retry, old response and batch switch OK')


def exercise(browser, db, base, run, password, width, height):
    mobile = width == 390
    page = browser.new_page(viewport=dict(width=width, height=height), is_mobile=mobile, has_touch=mobile,
                            service_workers='block')
    errors = []

    def local_only(route):
        request = route.request
        login = request.url == base + '/api/v1/auth/login' and request.method == 'POST'
        if not request.url.startswith(base + '/') or (request.method not in ('GET', 'HEAD') and not login):
            errors.append('Blocked a nonlocal request or unexpected write')
            return route.abort()
        route.continue_()

    try:
        page.set_default_timeout(12000)
        page.context.route('**/*', local_only)
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.goto(base)
        login = page.locator('[autocomplete=current-password]')
        login.fill(password)
        login.press('Enter')
        page.locator('aside nav').wait_for(state='attached')
        page.goto(base + '/#/run/' + run)
        for lang, m in messages.items():
            check_locale(page, db, base, lang, m)
            assert not errors, errors
    finally:
        page.context.close()


if __name__ == '__main__':
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    with fixture['instance'](config_text=CONFIG) as (directory, admin, password), \
            closing(sqlite3.connect(directory / 'jewel.db', timeout=5)) as db, sync_playwright() as playwright:
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        run = seed(db, admin)
        browser = playwright.chromium.launch(channel='chrome', args=['--no-proxy-server'], timeout=20000)
        try:
            for width, height in [(1440, 900), (390, 844)]:
                exercise(browser, db, base, run, password, width, height)
        finally:
            browser.close()
