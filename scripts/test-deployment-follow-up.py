# SPDX-License-Identifier: GPL-3.0-or-later
"""Chrome acceptance for deployment investigations against a disposable Jewel.

Use JEWEL_TEST_BINARY built with the current UI. JEWEL_UI_SCREENSHOTS optionally
selects an output directory for the confirmation and existing Run panels.
"""
import json
import os
import runpy
import secrets
import sqlite3
from contextlib import closing
from pathlib import Path
from urllib.parse import urlsplit
from uuid import UUID, uuid4

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).resolve().with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
REPO = 'delivery-service'
REASON = 'fixture-only target diagnostics'
RESULTS = ('Failed', 'RolledBack', 'RollbackFailed')


def seed(db, admin, server, result):
    task = api('tasks', dict(owner='admin', repository=REPO, title='Deliver service', mode='single'), admin, 201)
    run = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
    deployment = str(uuid4())
    revision = secrets.token_hex(20)
    rollback = secrets.token_hex(20) if result in ('RolledBack', 'RollbackFailed') else None
    path = 'deployments/' + deployment
    state, health, source = {
        'Healthy': ('succeeded', 'healthy', 'Succeeded'),
        'Failed': ('failed', 'failed', 'NeedsHuman'),
        'RolledBack': ('rolled_back', 'failed', 'RolledBack'),
        'RollbackFailed': ('failed', 'failed', 'NeedsHuman'),
    }[result]
    inspect = result == 'Failed'
    follow_up = None
    with db:
        db.execute('UPDATE runs SET state=? WHERE id=?', ('Deploying' if inspect else source, run))
        db.execute('''INSERT INTO deployments(id,run_id,server_id,revision,state,health,rollback_revision)
                      VALUES(?,?,?,?,?,?,?)''', (deployment, run, server, revision, 'deploying' if inspect else state,
                                                 'pending' if inspect else health, rollback))
        if rollback:
            # Match finish_release_in for rollback outcomes without running a node.
            follow_up = str(uuid4())
            db.execute('''INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                SELECT ?,t.repository_id,'Investigate failed deployment',
                  json_object('deployment_id',d.id,'run_id',r.id,'revision',d.revision,'server_id',d.server_id,
                              'rollback_revision',d.rollback_revision,'result',?,'reason',?,
                              'checkpoint_ref','refs/jewel/runs/'||r.id),'single','human_required',t.max_rework
                FROM deployments d JOIN runs r ON r.id=d.run_id JOIN tasks t ON t.id=r.task_id WHERE d.id=?''',
                       (follow_up, result, REASON, deployment))
        db.execute('''INSERT INTO run_releases(run_id,server_id,config_digest,deployment_id,phase,follow_up_task_id)
                      VALUES(?,?,?,?,?,?)''', (run, server, secrets.token_hex(32), deployment,
                                               'inspection' if inspect else 'finished', follow_up))
    if inspect:
        # Exercise the real supervised failure path, including automatic task creation.
        api(path + '/inspection', dict(server_id=server, revision=revision, reason=REASON, confirm=True), admin)
    detail = api(path, token=admin)
    assert (detail['state'], detail['health'], detail['release_phase']) == (state, health, 'finished')
    assert (detail['run_id'], detail['server_id'], detail['revision'], detail['rollback_revision']) == (
        run, server, revision, rollback)
    assert api('runs/' + run, token=admin)['state'] == source
    linked = api(f'runs/{run}/release', token=admin)['follow_up_task_id']
    if not inspect:
        assert linked == follow_up
    if result == 'Healthy':
        return detail, None
    investigation = api('tasks/' + linked, token=admin)
    assert investigation['repository_id'] == task['repository_id'] and linked != task['id']
    assert (investigation['mode'], investigation['merge_policy'], investigation['max_rework']) == (
        'single', 'human_required', task['max_rework'])
    context = dict(deployment_id=deployment, run_id=run, server_id=server, revision=revision,
                   rollback_revision=rollback, result=result)
    description = json.loads(investigation['description'])
    assert REASON in description['reason']
    assert description == dict(context, reason=description['reason'], checkpoint_ref='refs/jewel/runs/' + run)
    return detail, dict(context, task_id=linked, repository_owner='admin', repository_name=REPO,
                        investigation_run_id=None)


def exercise(page, db, admin, password):
    base = api.__globals__['base']
    prefix = base + '/api/v1/'
    admin_id = api('auth/me', token=admin)['identity']['user']['id']
    api('repositories', dict(owner='admin', name=REPO), admin, 201)
    invite = api('admin/members', dict(username='operator'), admin, 201)
    member = api('auth/login', dict(username='operator', password=invite['initial_password']))['token']
    api('auth/change-password', dict(username='operator', password=secrets.token_hex(20)), member)
    actor = api('auth/me', token=member)['identity']['user']['id']
    server = str(uuid4())
    with db:
        db.execute('PRAGMA foreign_keys=ON')
        db.execute('''INSERT INTO servers(id,name,host,port,user,role,region)
                      VALUES(?,'delivery-target','unused.invalid',22,'demo','deploy','test')''', (server,))
        db.execute('INSERT INTO server_grants VALUES(?,?,0,1,0,0)', (server, actor))
    healthy, _ = seed(db, admin, server, 'Healthy')
    cases = [seed(db, admin, server, result) for result in RESULTS * 2]
    calls, expected, errors = [], [], []

    def local_only(route):
        req = route.request
        if not req.url.startswith(base + '/'):
            errors.append('external request')
            return route.abort()
        route.continue_()

    def record(req):
        if req.method != 'GET' or urlsplit(req.url).path.rstrip('/').endswith('/follow-up'):
            calls.append((req.method, req.url))

    def clean():
        assert not errors, errors
        assert calls == expected, (calls, expected)

    page.context.route('**/*', local_only)
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.on('dialog', lambda dialog: (errors.append(dialog.message), dialog.dismiss()))
    page.goto(base)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    login.press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    page.context.on('request', record)
    locale = page.locator('select:has(option[value="zh-TW"])').first
    detail = page.locator('.j-deployment-detail')
    panel = detail.locator('[data-follow-up]')
    toggle, start, cancel, confirm, retry = [panel.locator(f'button[data-follow-up-{name}]')
                                             for name in ('toggle', 'start', 'cancel', 'confirm', 'retry')]
    link = panel.locator('a[data-follow-up-open]')
    alert = panel.get_by_role('alert')

    def visit(item, reload=False):
        location = base + '/#/deploys/' + item['id']
        with page.expect_response(prefix + 'deployments/' + item['id']) as event:
            if reload:
                page.reload()
            else:
                page.goto(location)
        assert event.value.status == 200 and event.value.json() == item
        expect(page).to_have_url(location)
        expect(detail.get_by_text(item['id'], exact=True)).to_be_visible()
        clean()

    def scenario(item, preview, lang, width, height, fault=None):
        page.set_viewport_size(dict(width=width, height=height))
        locale.select_option(lang)
        m = messages[lang]
        task = preview['task_id']
        result = preview['result']
        endpoint = prefix + 'deployments/' + item['id'] + '/follow-up'
        body = {key: preview[key] for key in ('run_id', 'server_id', 'revision', 'task_id')}
        body['confirm'] = True

        def control(node, key):
            expect(node).to_be_visible()
            expect(node).to_be_enabled()
            expect(node).to_have_accessible_name(m[key])
            box = node.bounding_box()
            assert box and min(box['width'], box['height']) >= 44, (key, box)

        def activate(node):
            node.evaluate("el => el.scrollIntoView({block: 'center'})")
            if width == 390:
                node.tap()
            else:
                # Enter the panel at its toggle, then use the actual tab order.
                toggle.focus()
                if node is not toggle:
                    page.keyboard.press('Tab')
                if node is confirm:
                    expect(cancel).to_be_focused()
                    page.keyboard.press('Tab')
                expect(node).to_be_focused()
                page.keyboard.press('Enter')

        def layout(stage=None):
            expect(page.locator('html')).to_have_attribute('lang', lang)
            assert panel.evaluate('''el => document.documentElement.scrollWidth <= innerWidth &&
                [el, ...el.querySelectorAll('dd, p, button, a')].every(node => {
                    const box = node.getBoundingClientRect();
                    return box.left >= 0 && box.right <= innerWidth && node.scrollWidth <= node.clientWidth + 1;
                })'''), (lang, width, stage)
            for private in (REASON, 'refs/jewel/runs/', 'checkpoint_ref'):
                expect(panel).not_to_contain_text(private)
            if stage and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
                panel.screenshot(path=Path(folder) / f'deployment-follow-up-{width}-{lang}-{stage}.png',
                                 animations='disabled')
            clean()

        def absent(*nodes):
            for node in nodes:
                expect(node).to_have_count(0)

        def collapsed():
            control(toggle, 'followUpToggle')
            expect(toggle).to_have_attribute('aria-expanded', 'false')
            absent(start, cancel, confirm, retry, link, alert)
            expect(panel).not_to_contain_text(task)
            layout()

        def failed(key):
            expect(toggle).to_have_attribute('aria-expanded', 'true')
            expect(alert).to_have_text(m[key])
            expect(alert).to_be_visible()
            control(retry, 'refresh')
            absent(start, cancel, confirm, link)
            for value in (task, REPO, m['followUp' + result]):
                expect(panel).not_to_contain_text(value)
            layout()

        def ready(run=None):
            expect(toggle).to_have_attribute('aria-expanded', 'true')
            expect(panel.get_by_role('status')).to_be_visible()
            expect(panel.get_by_role('status')).to_have_text(m['followUp' + result])
            for text in ('admin/' + REPO, m['followUpTask'], task):
                expect(panel.get_by_text(text, exact=True)).to_be_visible()
            absent(alert, cancel, confirm, retry)
            if run:
                control(link, 'followUpOpen')
                expect(link).to_have_attribute('href', '#/run/' + run)
                absent(start)
            else:
                control(start, 'followUpStart')
                expect(panel.get_by_text(m['followUpHint'], exact=True)).to_be_visible()
                absent(link)
            layout()

        def request(node, method='GET', status=200):
            clean()
            expected.append((method, endpoint))
            with page.expect_response(endpoint) as event:
                activate(node)
            response = event.value
            assert response.status == status and response.request.method == method
            assert response.headers['cache-control'] == 'private, no-store'
            if method == 'POST':
                assert response.request.post_data_json == body
            clean()
            return response.json()

        def storage(run=None):
            rows = db.execute('SELECT id,state FROM runs WHERE task_id=?', (task,)).fetchall()
            assert rows == ([(run, 'Created')] if run else [])
            audit = db.execute('''SELECT json_extract(event,'$.investigation_run_id'),json_extract(event,'$.task_id'),
                                         json_extract(event,'$.run_id'),json_extract(event,'$.actor') FROM audit_log
                                  WHERE json_extract(event,'$.event')='release.investigation_created'
                                  AND json_extract(event,'$.deployment_id')=?''', (item['id'],)).fetchall()
            assert audit == ([(run, task, item['run_id'], admin_id)] if run else [])
            if run:
                assert not db.execute('SELECT 1 FROM agent_dispatch WHERE run_id=?', (run,)).fetchone()
            assert api('deployments/' + item['id'], token=admin) == item
            clean()

        def denied(route):
            # The operator can read deployment history but cannot investigate.
            route.continue_(headers={**route.request.headers, 'authorization': 'Bearer ' + member})

        def change_read(fields):
            def corrupt(route):
                assert route.request.method == 'GET'
                actual = route.fetch(max_redirects=0, max_retries=0)
                assert actual.status == 200
                route.fulfill(headers={'cache-control': actual.headers['cache-control']}, json={**actual.json(), **fields})
            page.route(endpoint, corrupt, times=1)

        def ask():
            activate(start)
            control(cancel, 'cancel')
            control(confirm, 'followUpConfirm')
            absent(start, link)
            clean()

        visit(item)
        collapsed()
        if fault == 'denied':
            page.route(endpoint, denied, times=1)
            request(toggle, status=403)
            failed('inboxExpired')
            for wrong in (dict(deployment_id=healthy['id']), dict(run_id=healthy['run_id']),
                          dict(server_id=str(uuid4())), dict(revision=healthy['revision']),
                          dict(rollback_revision=healthy['revision']), dict(result='RolledBack'),
                          dict(investigation_run_id=item['run_id'])):
                change_read(wrong)
                assert request(retry) == {**preview, **wrong}
                failed('couldNotLoadDataTryAgain')
            assert request(retry) == preview
            ready()
            ask()
            page.route(endpoint, denied, times=1)
            request(confirm, 'POST', 403)
            failed('inboxExpired')
            storage()
            activate(toggle)
            collapsed()
        assert request(toggle) == preview
        ready()
        ask()
        activate(cancel)
        ready()
        ask()
        layout('confirm')
        storage()
        if fault in ('lost', 'mismatch'):
            receipts = []

            def drop(route):
                assert route.request.method == 'POST' and route.request.post_data_json == body
                response = route.fetch(max_redirects=0, max_retries=0)
                assert response.status == 200 and response.headers['cache-control'] == 'private, no-store'
                receipts.append(response.json())
                route.abort('failed')

            # Drop the receipt after commit. In one case also damage the first
            # recovery GET to check that the retry still uses the original task.
            if fault == 'mismatch':
                change_read(dict(task_id=cases[0][1]['task_id']))
            page.route(endpoint, drop, times=1)
            expected.extend([('POST', endpoint), ('GET', endpoint)])
            with (page.expect_response(lambda r: r.url == endpoint and r.request.method == 'GET') as recovered,
                  page.expect_event('requestfailed', predicate=lambda r: r.url == endpoint and r.method == 'POST') as lost):
                activate(confirm)
            assert lost.value.failure and recovered.value.status == 200
            receipt, = receipts
            if fault == 'mismatch':
                assert recovered.value.json() == dict(receipt, task_id=cases[0][1]['task_id'])
                failed('runUnconfirmed')
                assert request(retry) == receipt
            else:
                assert recovered.value.json() == receipt
        else:
            receipt = request(confirm, 'POST')
        run = receipt['investigation_run_id']
        assert str(UUID(run)) == run and run != item['run_id']
        assert receipt == dict(preview, investigation_run_id=run)
        ready(run)
        storage(run)
        visit(item, reload=True)
        collapsed()
        assert request(toggle) == receipt
        ready(run)
        layout('open')
        with page.expect_response(prefix + 'runs/' + run) as opened:
            activate(link)
        assert opened.value.status == 200
        row = opened.value.json()
        assert (row['id'], row['task_id'], row['state']) == (run, task, 'Created')
        expect(page).to_have_url(base + '/#/run/' + run)
        expect(page.locator('.j-run-tabs')).to_be_visible()
        absent(panel)
        visit(item)
        collapsed()
        assert request(toggle) == receipt
        ready(run)
        # All three result explanations must translate in place, without a refetch.
        for other, translation in messages.items():
            if other != lang:
                locale.select_option(other)
                expect(panel.get_by_role('status')).to_have_text(translation['followUp' + result])
                expect(link).to_have_accessible_name(translation['followUpOpen'])
                expect(link).to_have_attribute('href', '#/run/' + run)
        locale.select_option(lang)
        ready(run)
        storage(run)
        print(f'{lang} {width}x{height}: {result}, {fault or "normal"}, cancel, confirm, reload and reopen OK')

    visit(healthy)
    expect(panel).to_have_count(0)
    for index, (item, preview) in enumerate(cases):
        width, height = (1440, 900) if index < 3 else (390, 844)
        scenario(item, preview, tuple(messages)[index % 3], width, height,
                 fault={0: 'denied', 4: 'lost', 5: 'mismatch'}.get(index))

    # A history-only operator sees the same deployment without the source Run or investigation.
    operator_view = api('deployments/' + cases[-1][0]['id'], token=member)
    assert operator_view['run_id'] is None
    page.evaluate("token => localStorage.setItem('jewel_token', token)", member)
    visit(operator_view, reload=True)
    expect(panel).to_have_count(0)
    clean()
    assert db.execute('SELECT count(*) FROM runs').fetchone() == (1 + 2 * len(cases),)
    assert db.execute('SELECT count(*) FROM deployments').fetchone() == (1 + len(cases),)
    print('Successful deployment and restricted operator have no entry; no duplicate Runs or redeployments OK')


if __name__ == '__main__':
    with (fixture['instance']() as (directory, admin, password), closing(sqlite3.connect(directory / 'jewel.db')) as db,
          sync_playwright() as playwright):
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), has_touch=True, service_workers='block')
            exercise(page, db, admin, password)
        finally:
            browser.close()
