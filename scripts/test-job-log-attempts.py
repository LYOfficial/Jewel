# SPDX-License-Identifier: GPL-3.0-or-later
"""Run → Jobs: filter live output by claim, using a disposable Jewel and Chrome.

Set JEWEL_TEST_BINARY to the built server and JEWEL_UI_SCREENSHOTS for evidence.
The controller serves every response. SQLite stands in for workers and retention;
no SSH credentials, worker execution or external network access are needed.
"""
from contextlib import closing
import json
import os
from pathlib import Path
import re
import runpy
import sqlite3
import sys
import traceback
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import ProxyHandler, Request, build_opener, install_opener, urlopen

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
shared = runpy.run_path(str(ROOT / 'scripts/test-job-attempts.py'))
fixture, api = shared['fixture'], shared['api']
INITIAL = [(0, None, 'stdout', 'legacy-output'), (1, 1, 'system', 'east-start'),
           (2, 1, 'stderr', 'east-failure'), (3, 2, 'stdout', 'second-start')]
LIVE = [(4, 2, 'stderr', 'second-interrupted'), (5, 3, 'stdout', 'west-retry')]
BOUNDARY = [(6, None, 'expired', '')]
FRESH = [(7, 3, 'stdout', 'west-finished'), (8, None, 'system', 'unassigned-after-expiry')]
REPORT = [(0, 1, 'stdout', 'trusted-only')]
STOPPED = [(0, None, 'stderr', 'legacy-only')]
REVOKED = [(9, 3, 'stderr', 'after-revocation')]
INSERT = 'INSERT INTO job_logs(job_id,sequence,attempt,stream,content) VALUES(?,?,?,?,?)'


def write(db, job, rows, *, reset=False):
    with db:
        if reset:
            db.execute('DELETE FROM job_logs WHERE job_id=?', (job,))
        db.executemany(INSERT, [(job, *row) for row in rows])


def check_wire(base, job, token, expected, after=None):
    """Independently compare the wire records, including explicit nulls and SSE ids."""
    path = f'jobs/{job}/logs'
    headers = {'Authorization': 'Bearer ' + token}
    url = base + '/api/v1/' + path + '/stream'
    if after is not None:
        headers['Last-Event-ID'] = str(after)
        url += '?after=999'  # The resume header wins.
        path += f'?after={after}'
    items = api(path, token=token)['items']
    with urlopen(Request(url, headers=headers), timeout=5) as response:
        assert response.status == 200 and response.headers.get_content_type() == 'text/event-stream'
        assert 'private, no-store' in response.headers['Cache-Control']
        for item, row in zip(items, expected, strict=True):
            assert item['job_id'] == job
            assert tuple(item[k] for k in ('sequence', 'attempt', 'stream', 'content')) == row
            assert item['attempt'] is None or (type(item['attempt']) is int and item['attempt'] > 0)
            frame = b''
            while (line := response.readline()) not in (b'\n', b'\r\n'):
                assert line and len(frame) < 8192
                frame += line
            fields = dict(line.split(':', 1) for line in frame.decode().splitlines())
            data = json.loads(fields['data'])
            assert int(fields['id']) == row[0] and data == item and type(data['attempt']) is type(item['attempt'])


def exercise(context, db, admin, credentials, base, run, jobs, user, password, lang, width):
    messages = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    job = jobs['compile']['id']
    write(db, job, INITIAL, reset=True)
    login = base + '/api/v1/auth/login'
    assignments = base + f'/api/v1/jobs/{job}/attempts'
    token = None
    errors, reads, history = [], [], []

    def route(request_route):
        req = request_route.request
        allowed = req.method == 'GET' or (req.method == 'POST' and req.url == login and token is None)
        if not allowed or not req.url.startswith(base + '/') or any(s in req.url for s in credentials):
            errors.append('origin, credentials or write')
            return request_route.abort()
        path = urlsplit(req.url).path
        if re.match(r'/api/v1/jobs/[^/]+/(logs|attempts)\b', path):
            if not token or req.headers.get('authorization') != 'Bearer ' + token:
                errors.append('unauthenticated read')
                return request_route.abort()
            if path.endswith('/attempts'):
                history.append(req.url)
            else:
                reads.append(req.url)
        request_route.continue_()

    context.route('**/*', route)
    context.route_web_socket('**/*', lambda ws: ws.close())
    context.on('weberror', lambda _: errors.append('JavaScript error'))
    context.on('dialog', lambda dialog: (errors.append('dialog'), dialog.dismiss()))
    page = context.new_page()
    page.set_default_timeout(12000)
    page.goto(base)
    page.locator('[autocomplete=username]').fill(user)
    field = page.locator('[autocomplete=current-password]')
    field.fill(password)
    with page.expect_response(login) as signed_in:
        field.press('Enter')
    assert signed_in.value.status == 200
    token = signed_in.value.json()['token']
    credentials.append(token)
    identity = api('auth/me', token=token)['identity']
    assert identity['is_superadmin'] is (user == 'admin') and identity['user']['username'] == user
    page.locator('aside nav').wait_for(state='attached')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    select = page.locator('select[data-job-log-filter]')
    rows = page.locator('[data-job-log-attempt]')
    visible = page.locator('[data-job-log-attempt]:visible')
    expired = page.get_by_text(messages['jobLogsExpired'].split('{0}')[0])
    body = page.locator('body')
    toggle = page.locator('[data-job-attempts-toggle]')
    expected_reads, expected_history = [], []

    def clean():
        assert not errors and reads == expected_reads
        assert history == expected_history

    def absent(records):
        expect(body).not_to_contain_text(re.compile('|'.join(re.escape(row[-1]) for row in records if row[-1])))

    def control(node):
        expect(node).to_be_enabled()
        expect(node).to_be_visible()
        expect(node).to_have_accessible_name(re.compile(r'\S'))
        node.evaluate('el => el.scrollIntoView({block:"center", behavior:"instant"})')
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

    def open_job(key, action):
        stream = base + '/api/v1/jobs/' + jobs[key]['id'] + '/logs/stream'
        expected_reads.append(stream)
        # A queued job may send no body until the first SSE heartbeat.
        if key == 'waiting':
            with page.expect_request(stream) as opened:
                action()
            request = opened.value
        else:
            with page.expect_response(stream) as opened:
                action()
            response = opened.value
            assert response.status == 200 and response.headers['content-type'].startswith('text/event-stream')
            request = response.request
        assert 'last-event-id' not in request.headers
        expect(page.locator('html')).to_have_attribute('lang', lang)
        clean()

    def job_button(key):
        return page.locator('button[aria-expanded]').filter(has=page.locator(f'b[title="{key}"]'))

    def verify(records, selected='all', *, boundary=False):
        groups = {str(n) if n is not None else 'unknown' for _, n, _, _ in records}
        if groups - {'unknown'}:
            expect(select).to_have_value(selected)
            options = select.locator('option')
            expect(options).to_have_count(len(groups) + 1)
            labels = options.evaluate_all('els => els.map(e => [e.value, e.label.trim()])')
            assert {key for key, _ in labels} == groups | {'all'}
            assert len({label for _, label in labels}) == len(labels)
            for key, label in labels:
                if key.isdecimal():
                    assert key in label
                else:
                    assert re.search('[a-zA-Z]' if lang == 'en' else '[\u3400-\u9fff]', label)
        else:
            expect(select).to_have_count(0)
        wanted = [row for row in records if selected in ('all', str(row[1]) if row[1] is not None else 'unknown')]
        expect(visible).to_have_count(len(wanted))
        for i, (_, number, stream, content) in enumerate(wanted):
            segment = visible.nth(i)
            expect(segment).to_have_attribute('data-job-log-attempt', str(number) if number is not None else 'unknown')
            expect(segment).to_contain_text(stream)
            expect(segment).to_contain_text(content)
        if boundary:
            expect(expired).to_be_visible()
            absent(INITIAL + LIVE)
        else:
            expect(expired).to_have_count(0)
        clean()

    def choose(value):
        control(select)
        if width == 390:
            # Tap the actual control. Chrome's native option popup is outside the DOM.
            select.tap()
            page.keyboard.press('Escape')
            select.select_option(value)
        else:
            select.focus()
            expect(select).to_be_focused()
            values = select.locator('option').evaluate_all('els => els.map(e => e.value)')
            delta = values.index(value) - values.index(select.input_value())
            for _ in range(abs(delta)):
                page.keyboard.press('ArrowDown' if delta > 0 else 'ArrowUp')
                expect(select).to_be_focused()
        expect(select).to_have_value(value)
        clean()

    def capture(stage):
        control(select)
        assert page.evaluate('w => innerWidth === w && document.documentElement.scrollWidth <= w', width)
        assert visible.evaluate_all('''els => els.every(el => {
            const r = el.getBoundingClientRect();
            return r.left >= -1 && r.right <= innerWidth + 1;
        })''')
        html = page.content()
        assert not any(secret in html for secret in credentials)
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            path = Path(folder) / f'job-log-attempts-{user}-{lang}-{width}-{stage}.png'
            page.screenshot(path=path, animations='disabled')
        clean()

    check_wire(base, job, token, INITIAL)
    url = base + f'/#/run/{run}?job={job}'
    open_job('compile', lambda: page.goto(url))
    verify(INITIAL)
    if user == 'admin':
        expected_history.append(assignments)
        with page.expect_response(assignments) as assigned:
            activate(toggle)
        assert assigned.value.status == 200 and history == [assignments]
        workers = assigned.value.json()['items']
        assert [(w['attempt'], w['server_id']) for w in workers] == [(1, shared['EAST']), (2, shared['EAST']), (3, shared['WEST'])]
        for worker in workers:
            entry = page.locator(f'[data-job-attempt="{worker["attempt"]}"]')
            expect(entry).to_contain_text(worker['name'])
            expect(entry).to_contain_text(worker['server_id'])
    else:
        expect(toggle).to_have_count(0)
        expect(body).not_to_contain_text(re.compile('east-before|east-renamed|west-replacement'))
        api(f'jobs/{job}/attempts', token=token, status=403)
        api('jobs/' + jobs['report']['id'] + '/logs', token=token, status=403)

    choose('1')
    verify(INITIAL, '1')
    choose('2')
    verify(INITIAL, '2')
    # One matching segment and a new, hidden attempt on the original connection.
    write(db, job, LIVE)
    verify(INITIAL + LIVE, '2')
    capture('live')
    check_wire(base, job, token, LIVE, after=3)
    for choice in ('unknown', 'all', '3'):
        choose(choice)
        verify(INITIAL + LIVE, choice)
        if choice == 'unknown':
            capture('unknown')

    # Keep the same sequence space as the retention sweep. Even a selected #3
    # must reset, and stay reset when #3 subsequently appears again.
    write(db, job, BOUNDARY, reset=True)
    expect(expired).to_be_visible(timeout=10000)
    verify([], boundary=True)
    expect(rows).to_have_count(0)
    # The null on the marker alone must not create an unknown-output option.
    write(db, job, FRESH[:1])
    verify(FRESH[:1], boundary=True)
    choose('3')
    # Emulate an old writer which has no attempt column in its INSERT.
    with db:
        seq, _, stream, content = FRESH[1]
        db.execute('INSERT INTO job_logs(job_id,sequence,stream,content) VALUES(?,?,?,?)', (job, seq, stream, content))
    verify(FRESH, '3', boundary=True)
    check_wire(base, job, token, BOUNDARY + FRESH)
    assert [item['sequence'] for item in api(f'jobs/{job}/logs?after=6', token=token)['items']] == [7, 8]
    for choice in ('unknown', '3'):
        choose(choice)
        verify(FRESH, choice, boundary=True)
    capture('expired')
    open_job('compile', page.reload)
    verify(FRESH, boundary=True)
    choose('unknown')
    verify(FRESH, 'unknown', boundary=True)
    activate(job_button('compile'))
    expect(rows).to_have_count(0)
    expect(select).to_have_count(0)
    expect(expired).to_have_count(0)
    absent(INITIAL + LIVE + FRESH)
    clean()
    open_job('compile', lambda: activate(job_button('compile')))
    verify(FRESH, boundary=True)
    choose('3')
    verify(FRESH, '3', boundary=True)

    if user == 'admin':
        def switch(key):
            open_job(key, lambda: activate(job_button(key)))

        switch('report')
        verify(REPORT)
        absent(INITIAL + LIVE + FRESH)
        choose('1')
        verify(REPORT, '1')
        switch('stopped')
        verify(STOPPED)
        absent(INITIAL + LIVE + FRESH + REPORT)
        switch('waiting')
        verify([])
        absent(INITIAL + LIVE + FRESH + REPORT + STOPPED)
    else:
        # Leave the Run and the session readable. Revoke only the delegated job.
        page.evaluate('''marker => {
            window.exposed = false;
            new MutationObserver(() => {
                if (document.body.textContent.includes(marker)) window.exposed = true;
            }).observe(document.body, {subtree:true, childList:true, characterData:true});
        }''', REVOKED[0][-1])
        permissions = 'servers/' + shared['WEST'] + '/permissions'
        grant = dict(user_id=identity['user']['id'], manage=False, operate=False, can_use=False, deploy=False)
        api(permissions, grant, admin)
        write(db, job, REVOKED)
        api(f'jobs/{job}/logs', token=token, status=403)
        # Never try to read an unbounded response body if a regression returns 200.
        request = Request(base + f'/api/v1/jobs/{job}/logs/stream', headers={'Authorization': 'Bearer ' + token})
        try:
            with urlopen(request, timeout=5):
                raise AssertionError('Revoked log stream admitted')
        except HTTPError as denied:
            with denied:
                assert denied.status == 403 and 'no-store' in denied.headers['Cache-Control']
        assert api(f'jobs/{job}/logs', token=admin)['items'][-1]['content'] == REVOKED[0][-1]
        expect(rows).to_have_count(0, timeout=15000)
        expect(select).to_have_count(0)
        expect(expired).to_have_count(0)
        absent(INITIAL + LIVE + FRESH + REVOKED)
        assert page.evaluate('window.exposed === false')
        assert api('auth/me', token=token)['identity']['user']['id'] == grant['user_id']
        # An EOF after revocation may lead to a final denied reconnect.
        assert not errors and not history and set(reads) == set(expected_reads)
        page.close()
        api(permissions, dict(grant, can_use=True), admin)


def main():
    install_opener(build_opener(ProxyHandler({}), shared['NoRedirect']()))
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    credentials = [fixture['STATIC']]
    with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=credentials) as (directory, admin, password),
          closing(sqlite3.connect(directory / 'jewel.db', timeout=5)) as db, sync_playwright() as pw):
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        credentials.extend((admin, password))
        run, jobs, member_password = shared['seed'](db, admin, credentials)
        with db:
            db.executemany('''INSERT INTO job_attempts(job_id,attempt,server_id,name,role,claimed_at,ended_at,state)
                              VALUES(?,?,?,?,'worker',unixepoch()-?,unixepoch()-?,?)''', [
                (jobs['compile']['id'], 1, shared['EAST'], 'east-before', 1200, 950, 'failed'),
                (jobs['compile']['id'], 2, shared['EAST'], 'east-renamed', 900, 650, 'requeued'),
                (jobs['compile']['id'], 3, shared['WEST'], 'west-replacement', 600, 0, 'succeeded')])
        write(db, jobs['report']['id'], REPORT)
        write(db, jobs['stopped']['id'], STOPPED)
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for width, height in ((1440, 900), (390, 844)):
                for lang in ('en', 'zh-CN', 'zh-TW'):
                    for user, secret in [('admin', password), ('operator', member_password)]:
                        print('Job log attempts:', user, lang, width, height, flush=True)
                        storage = [dict(name='jewel_locale', value=lang)]
                        context = browser.new_context(viewport=dict(width=width, height=height), is_mobile=width == 390,
                                                      has_touch=width == 390, service_workers='block', timezone_id='UTC',
                                                      storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                        try:
                            exercise(context, db, admin, credentials, base, run, jobs, user, secret, lang, width)
                        finally:
                            context.close()
        finally:
            browser.close()
    print('Job log attempts: 12 cases, JSON/SSE, live filters, worker history, expiry, reload, switching and revocation OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    try:
        main()
    except Exception as error:
        # Never print login fields, request headers, response bodies or DOM snapshots.
        frames = [f.lineno for f in traceback.extract_tb(error.__traceback__) if Path(f.filename).name == Path(__file__).name]
        print(f'Job log attempts failed: {type(error).__name__}, script lines {frames}', file=sys.stderr)
        sys.exit(1)
