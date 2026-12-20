# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline worker capacity acceptance: OpenSSL, JEWEL_TEST_BINARY, Playwright and Chrome.

Only the disposable database has synthetic probes, reservations and opaque key
markers. JEWEL_UI_SCREENSHOTS optionally saves the isolated readiness panel.
"""
import base64
from contextlib import closing
import hashlib
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import select
import socket
import sqlite3
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']
PATH = 'servers/worker-readiness'
TOGGLE = '[data-worker-readiness-toggle]'
PANEL = '[data-worker-readiness]'
REFRESH = '[data-worker-readiness-refresh]'
SUMMARY = '[data-worker-summary]'
ROW = '[data-worker-id]'


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


def pin(label):
    return 'SHA256:' + base64.b64encode(hashlib.sha256(label.encode()).digest()).decode().rstrip('=')


def seed(db, port):
    ids, items = {}, []

    def node(name, reason, *, role='worker', status='ready', confirmed=1, alias=None, key=b'fixture',
             sandbox=1, deadline=1, pipe=1, enrolled=False, capacity=1, free=0, probe=True):
        sid = ids[name] = str(uuid4())
        fingerprint = pin(alias or name) if alias != '' else ''
        db.execute('''INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,
                      host_key_fingerprint,capacity) VALUES(?,?,'127.0.0.1',?,'runner',?,'local',?,?,?,?)''',
                   (sid, name, port, role, status, confirmed, fingerprint, capacity))
        if key is not None:
            db.execute('INSERT INTO server_keys(server_id,ciphertext) VALUES(?,?)', (sid, key))
        if probe:
            info = dict(os='linux', arch='x86_64', job_sandbox=sandbox, job_deadline=deadline, job_env_pipe=pipe)
            db.execute('INSERT INTO server_probes(server_id,last_probe) VALUES(?,?)', (sid, json.dumps(dict(node=info))))
        if enrolled:
            db.execute('''INSERT INTO trusted_workers(server_id,fingerprint,enrolled_by)
                          SELECT ?,?,id FROM users WHERE username='admin' ''', (sid, fingerprint))
        if reason is not None:
            items.append(dict(id=sid, name=name, role=role, reason=reason, free_slots=free))

    db.execute('PRAGMA foreign_keys=ON')
    with db:
        # No queued work, and no dispatcher may recover these synthetic leases.
        db.executemany('''INSERT OR REPLACE INTO scheduler_leases(name,holder,expires_at)
                          VALUES(?,'readiness-test',datetime('now','+30 minutes'))''', [('jobs',), ('agents',)])
        node('north', 'ready', capacity=4, free=4, pipe=0)
        node('south', 'ready', capacity=5, free=2)
        node('vault', 'ready', role='trusted', enrolled=True, capacity=3, free=3)
        node('retired', None, status='revoked', alias='north', confirmed=0, key=None)
        node('unreachable', 'not_ready', status='offline', confirmed=0, key=None, probe=False)
        node('pending', 'unconfirmed', confirmed=0, alias='shared', key=None)
        node('empty-pin', 'unconfirmed', alias='')
        node('shared', 'duplicate_pin', key=None)
        node('mirror', 'duplicate_pin')
        node('mirror-peer', 'duplicate_pin', role='trusted', enrolled=True, alias='mirror')
        node('cross-role', 'duplicate_pin')
        node('deploy', None, role='deploy', status='offline', alias='cross-role', confirmed=0, key=None, probe=False)
        node('missing', 'missing_key', key=None, probe=False)
        node('empty-key', 'missing_key', key=b'')
        node('unknown', 'sandbox', probe=False)
        node('boolean', 'sandbox', sandbox=True, deadline=0)
        node('decimal', 'sandbox', sandbox=1.0)
        node('longlabel' * 6, 'sandbox', sandbox='1')
        node('timer', 'deadline', deadline=True)
        node('timer-pipe', 'deadline', role='trusted', deadline=0, pipe=0)
        node('pipe', 'env_pipe', role='trusted', pipe='1')
        node('unenrolled', 'trust', role='trusted')
        node('occupied', 'busy')

        db.execute("""INSERT INTO repositories(id,owner,name,default_branch,visibility)
                      VALUES('repo','admin','capacity','main','private')""")
        db.execute("""INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                      VALUES('task','repo','Capacity','','group','human_required',0)""")
        db.execute("INSERT INTO runs(id,task_id,state) VALUES('run','task','Working')")
        db.execute("""INSERT INTO agent_dispatch(run_id,phase,worker,attempt,expires)
                      VALUES('run','running',?,'fixture',datetime('now','+30 minutes'))""", (ids['south'],))
        assert db.execute('SELECT worker,slots FROM worker_slots').fetchall() == [(ids['south'], 2)]
        db.executemany("""INSERT INTO jobs(id,job_key,run_id,runner_server_id,workflow_name,trust_level,state,
                          commands,attempts,started_at,heartbeat_at,attempt_deadline,workflow_deadline)
                          VALUES(?1,?1,'run',?2,'Checks','presubmit',?3,'[["true"]]',1,CURRENT_TIMESTAMP,
                                 CURRENT_TIMESTAMP,unixepoch()+1800,unixepoch()+1800)""", [
            ('active', ids['south'], 'running'), ('finished', ids['south'], 'succeeded'),
            ('first', ids['occupied'], 'running'), ('second', ids['occupied'], 'running'),
            ('untrusted', ids['unenrolled'], 'running')])
        db.execute('''INSERT INTO server_grants(server_id,user_id,manage,operate,can_use,deploy)
                      SELECT ?,id,1,0,0,0 FROM users WHERE username='operator' ''', (ids['north'],))
    return dict(workers=2, trusted=1, items=items)


def change_capacity(db, full):
    # A group reserves two slots and one job uses another. A changed enrollment
    # pin must fail the trusted_nodes check even with all three capabilities.
    with db:
        db.execute("UPDATE servers SET capacity=? WHERE name='south'", (5 if full else 3,))
        db.execute("UPDATE trusted_workers SET fingerprint=? WHERE server_id=(SELECT id FROM servers WHERE name='vault')",
                   (pin('vault' if full else 'previous'),))


def check_response(data, expected):
    assert set(data) == {'workers', 'trusted', 'items'} and isinstance(data['items'], list)
    for key in ('workers', 'trusted'):
        assert type(data[key]) is int and data[key] == expected[key], key
    assert len(data['items']) == len(expected['items'])
    by_id = {item['id']: item for item in data['items']}
    for item in expected['items']:
        row = by_id[item['id']]
        assert type(row['free_slots']) is int and row == item, item['name']


def activate(control):
    expect(control).to_be_visible()
    expect(control).to_be_enabled()
    expect(control).to_have_accessible_name(re.compile(r'\S'))
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    page = control.page
    if page.viewport_size['width'] == 390:
        box = control.bounding_box()
        assert min(box['width'], box['height']) >= 44, box
        control.tap()
    else:
        assert control.evaluate('el => el.tabIndex >= 0')
        control.focus()
        expect(control).to_be_focused()
        page.keyboard.press('Enter')


def layout(panel, lang, state):
    width = panel.page.viewport_size['width']
    assert panel.evaluate('''(el, width) => innerWidth === width && document.documentElement.scrollWidth <= width &&
        [el, ...el.querySelectorAll('[data-worker-summary], [data-worker-id], button, p, [role=alert]'),
         document.querySelector('[data-worker-readiness-toggle]')].every(node => {
            const box = node.getBoundingClientRect();
            return box.left >= -1 && box.right <= width + 1 && node.scrollWidth <= node.clientWidth + 1;
        })''', width), (lang, width, state)
    assert panel.evaluate(r'''el => !el.innerText.includes(localStorage.jewel_token) &&
        !/SHA256:|127\.0\.0\.1|PRIVATE KEY|Bearer /i.test(el.innerText)''')
    if state in ('full', 'short', 'error') and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
        panel.screenshot(path=Path(folder) / f'worker-readiness-{lang}-{width}-{state}.png', animations='disabled',
                         mask=[panel.locator('input, textarea, [contenteditable=true]')])


def check_panel(panel, expected, lang, state):
    expect(panel).to_be_visible()
    summary = panel.locator(SUMMARY)
    expect(summary).to_be_visible()
    for key in ('workers', 'trusted'):
        expect(summary).to_have_attribute('data-' + key, str(expected[key]))
    # Check visible counts and the two targets without fixing translated prose.
    goals = summary.locator(':scope > *').all_inner_texts()
    roles = summary.locator('strong').all_inner_texts()
    assert len(set(roles)) == 2 and all(roles)
    assert len(goals) == 2
    for text, key, target in zip(goals, ('workers', 'trusted'), (2, 1), strict=True):
        numbers = [int(n) for n in re.findall(r'\d+', text)]
        assert numbers[:2] == [expected[key], target], (lang, state, key, numbers)
    rows = panel.locator(ROW)
    expect(rows).to_have_count(len(expected['items']))
    rendered = rows.evaluate_all('''rows => rows.map(el => ({...el.dataset, text:el.innerText,
        visible:el.checkVisibility({visibilityProperty:true, opacityProperty:true})}))''')
    by_id = {row['workerId']: row for row in rendered}
    labels = {}
    for item in expected['items']:
        row = by_id[item['id']]
        name, reason, free = item['name'], item['reason'], str(item['free_slots'])
        assert row['visible'] and row['reason'] == reason and row['freeSlots'] == free, (lang, state, name)
        role = roles[0 if item['role'] == 'worker' else 1]
        assert name in row['text'] and role in row['text'] and free in re.findall(r'\d+', row['text']), (lang, state, name)
        label = re.sub(r'[\s\d]+', '', row['text'].replace(name, '', 1))
        assert label and labels.setdefault((item['role'], label), reason) == reason, (lang, state, name)
    expect(panel.locator(REFRESH)).to_be_enabled()
    layout(panel, lang, state)


def exercise(browser, db, token, lang, width, height, full, *, denied=False):
    base = api.__globals__['base']
    endpoint = base + '/api/v1/' + PATH
    storage = [dict(name='jewel_token', value=token), dict(name='jewel_locale', value=lang)]
    page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                            is_mobile=width == 390, has_touch=width == 390,
                            storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
    requests, errors = [], []
    toggle, panel = page.locator(TOGGLE), page.locator(PANEL)
    refresh = panel.locator(REFRESH)
    short = dict(workers=1, trusted=0, items=[
        dict(item, reason='busy', free_slots=0) if item['name'] == 'south' else
        dict(item, reason='trust', free_slots=0) if item['name'] == 'vault' else item for item in full['items']])

    def local_only(route):
        req = route.request
        if req.method != 'GET' or not req.url.startswith(base + '/') or '/probe' in req.url:
            errors.append('Blocked unexpected write, probe or nonlocal request')
            return route.abort()
        route.continue_()

    def record(req):
        if req.url.startswith(endpoint):
            requests.append(req.url == endpoint and req.method == 'GET')

    def real(control, expected, state, count):
        with page.expect_response(endpoint) as receipt:
            activate(control)
        response = receipt.value
        assert response.request.method == 'GET' and response.status == 200
        assert response.headers['cache-control'] == 'private, no-store'
        check_response(response.json(), expected)
        check_panel(panel, expected, lang, state)
        assert requests == [True] * count

    def failure(status, payload, state):
        # Hold the refresh before answering: stale totals and rows should also
        # be absent while the request is in flight, including on slow links.
        pending = []
        page.route(endpoint, lambda route: pending.append(route), times=1)
        with page.expect_request(endpoint) as sent:
            activate(refresh)
        assert sent.value.method == 'GET'
        expect(refresh).to_be_disabled()
        expect(panel.locator(SUMMARY)).to_have_count(0)
        expect(panel.locator(ROW)).to_have_count(0)
        with page.expect_response(endpoint) as receipt:
            pending.pop().fulfill(status=status, json=payload)
        assert receipt.value.status == status
        expect(panel.get_by_role('alert')).to_be_visible()
        expect(panel.locator(SUMMARY)).to_have_count(0)
        expect(panel.locator(ROW)).to_have_count(0)
        expect(refresh).to_be_enabled()
        layout(panel, lang, state)

    try:
        page.set_default_timeout(12000)
        page.context.route('**/*', local_only)
        page.context.route_web_socket('**/*', lambda ws: ws.close())
        page.context.on('request', record)
        page.on('pageerror', lambda _: errors.append('JavaScript error'))
        page.goto(base + '/#/servers')
        expect(page.locator('html')).to_have_attribute('lang', lang)
        expect(page.locator('#view h1')).to_be_visible()
        if token != fixture['STATIC']:
            expect(page.get_by_role('heading', name='north', exact=True)).to_be_visible()
        page.wait_for_load_state('networkidle')
        expect(panel).to_be_hidden()
        assert not requests and not errors, errors
        if denied:
            expect(toggle).to_have_count(0)
            return
        expect(toggle).to_have_attribute('aria-expanded', 'false')
        # An ordinary pool refresh must leave the optional report unopened.
        with page.expect_response(base + '/api/v1/servers') as pool:
            page.evaluate("window.dispatchEvent(new Event('online'))")
        assert pool.value.status == 200 and not requests
        real(toggle, full, 'full', 1)
        expect(toggle).to_have_attribute('aria-expanded', 'true')
        change_capacity(db, False)
        real(refresh, short, 'short', 2)
        failure(503, {}, 'error')
        change_capacity(db, True)
        real(refresh, full, 'recovered', 4)
        failure(200, dict(full, items=[dict(full['items'][0], free_slots=-1), *full['items'][1:]]), 'invalid')
        real(refresh, full, 'restored', 6)
        activate(toggle)
        expect(toggle).to_have_attribute('aria-expanded', 'false')
        expect(panel).to_be_hidden()
        page.wait_for_load_state('networkidle')
        assert requests == [True] * 6 and not errors, errors
        print(f'{lang} {width}x{height}: manual GET, 2/1 to 1/0, service and invalid-data retry, collapse OK')
    finally:
        page.context.close()


def run(db, admin, listener, markers):
    assert re.fullmatch(r'http://127\.0\.0\.1:\d+', api.__globals__['base'])
    check_response(api(PATH, token=admin), dict(workers=0, trusted=0, items=[]))
    initial = api('admin/members', dict(username='operator'), admin, 201)['initial_password']
    member = api('auth/login', dict(username='operator', password=initial))['token']
    password = secrets.token_hex(24)
    api('auth/change-password', dict(username='operator', password=password), member)
    markers.extend([initial, member, password])
    listener.bind(('127.0.0.1', 0))
    listener.listen(8)  # No SSH daemon; pending connections reveal even short-lived dial attempts.
    full = seed(db, listener.getsockname()[1])
    for token, status in [(None, 401), (fixture['STATIC'], 403), (member, 403)]:
        api(PATH, token=token, status=status)
    check_response(api(PATH, token=admin), full)
    assert not select.select([listener], [], [], 0)[0], 'Unexpected SSH connection'
    print('Loopback API: empty pool, admin, manager, static token, anonymous and all ten reasons OK')
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for denied in (member, fixture['STATIC']):
                exercise(browser, db, denied, 'en', 1440, 900, full, denied=True)
            for lang in ('zh-CN', 'zh-TW', 'en'):
                for width, height in ((1440, 900), (390, 844)):
                    exercise(browser, db, admin, lang, width, height, full)
                    assert not select.select([listener], [], [], 0)[0], 'Unexpected SSH connection'
        finally:
            browser.close()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    markers = [fixture['STATIC']]
    with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=markers) as (directory, admin, _),
          closing(sqlite3.connect(directory / 'jewel.db')) as db, socket.socket() as listener):
        run(db, admin, listener, markers)
