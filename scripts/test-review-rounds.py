# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise Run → Changes review history in Chrome with an already built JEWEL_TEST_BINARY."""
import json
import os
import runpy
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path
from urllib.parse import urlsplit
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).resolve().with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
FILE = 'limits.py'
DRAFT, FIXED = 'return count <= limit', 'return count < limit'
ISSUE = 'The upper bound is exclusive.'
SUGGESTION = 'Use count < limit and test the exact boundary.'
REPORTS = [dict(verdict='request_changes', confidence=0.94, findings=[
    dict(severity='error', file=FILE, line=2, message=ISSUE, suggestion=SUGGESTION)]),
    dict(verdict='approve', confidence=0.98, findings=[])]


def history(directory, branch):
    repo = directory / 'repos/admin/rounds.git'
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
    env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)

    def git(*args, data=''):
        return subprocess.check_output(['git', '-c', 'user.name=Test', '-c', 'user.email=ui@localhost', *args],
                                       cwd=repo, env=env, input=data.encode(), timeout=15).decode().strip()

    def commit(line, *parent):
        blob = git('hash-object', '-w', '--stdin', data=f'def allowed(count, limit):\n    {line}\n')
        tree = git('mktree', data=f'100644 blob {blob}\t{FILE}\n')
        return git('commit-tree', tree, *parent, '-m', 'Review fixture')

    target = commit('return True')
    first = commit(DRAFT, '-p', target)
    second = commit(FIXED, '-p', first)
    git('update-ref', 'refs/heads/main', target)
    ref = 'refs/heads/' + branch
    git('update-ref', ref, first)

    def move_target():
        moved = commit('return False', '-p', target)
        git('update-ref', 'refs/heads/main', moved, target)
        return moved

    return target, first, second, lambda: git('update-ref', ref, second, first), move_target


def seed(directory, admin):
    api('repositories', dict(owner='admin', name='rounds'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='rounds', title='Check the upper bound', mode='single'), admin, 201)
    run = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
    branch = 'agent/' + run
    target, first, second, rework, move_target = history(directory, branch)
    pr = api('pull-requests', dict(owner='admin', repository='rounds', title='Enforce limit', body='Fixture',
                                   source_branch=branch, target_branch='main'), admin, 201)['id']
    url = 'pull-requests/' + pr
    model = str(uuid4())
    ids = sorted([str(uuid4()), str(uuid4())], reverse=True)
    events = []

    def event(state, message):
        text = message if isinstance(message, str) else json.dumps(message)
        events.append((run, len(events) + 1, state, text))  # Sequence zero is the server's run creation.
        return len(events)

    def publish(source):
        event('PrCreated', dict(kind='agent.published', pull_request_id=pr, source_oid=source))
        event('Reviewing', 'awaiting review')
        event('Reviewing', dict(kind='review.started', pull_request_id=pr, source_oid=source, model_id=model))

    def complete(index, source):
        return event('Reviewing', dict(kind='review.completed', review_id=ids[index], run_id=run,
                                       pull_request_id=pr, model_id=model, source_oid=source, target_oid=target,
                                       verdict=REPORTS[index]['verdict']))

    def diff(source, base, line):
        value = api(url + '/diff', token=admin)
        assert (value['pr_id'], value['source_branch'], value['source_oid'], value['target_oid']) == (pr, branch, source, base)
        assert [f['path'] for f in value['files']] == [FILE] and line in value['patch']
        return value

    insert = 'INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,?,?)'
    event('Working', dict(kind='agent.assigned', worker='fixture', attempt=str(uuid4())))
    publish(first)
    start = len(events)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (run,))
        db.executemany(insert, events)
    assert api(url + '/reviews', token=admin) == {'items': []}

    def finish():
        rejected = complete(0, first)
        event('Rework', dict(kind='review.action', review_id=ids[0], decision='request_changes'))
        event('Working', dict(kind='agent.assigned', worker='fixture', attempt=str(uuid4())))
        # Separate the two destinations by more than a virtual log viewport.
        for n in range(35):
            event('Working', dict(kind='message', data=dict(text=f'Boundary case {n}')))
        rework()
        publish(second)
        approved = complete(1, second)
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute('PRAGMA foreign_keys=ON')
            db.execute("UPDATE runs SET rework_count=1 WHERE id=?", (run,))
            db.execute("INSERT OR IGNORE INTO users(id,username,display_name,kind) VALUES "
                       "('system:reviewer','jewel[reviewer]','Jewel Reviewer','agent')")
            # The API orders by reviews.rowid. Force the UI to join by ID and order by event sequence.
            for i, source in [(1, second), (0, first)]:
                report = REPORTS[i]
                db.execute("INSERT INTO reviews(id,pull_request_id,reviewer,decision,body) "
                           "VALUES(?,?,'jewel[reviewer]',?,?)", (ids[i], pr, report['verdict'], json.dumps(report)))
                db.execute("INSERT INTO review_revisions(review_id,reviewer_id,source_oid,target_oid) "
                           "VALUES(?,'system:reviewer',?,?)", (ids[i], source, target))
            db.executemany(insert, events[start:])
        rows = api(f'runs/{run}/events', token=admin)['items']
        assert [(r['sequence'], r['state'], r['message']) for r in rows[1:]] == [e[1:] for e in events]
        reviews = api(url + '/reviews', token=admin)
        assert [r['id'] for r in reviews['items']] == ids[::-1]
        for row, sequence, report in zip(reversed(reviews['items']), (rejected, approved), REPORTS, strict=True):
            info = json.loads(rows[sequence]['message'])
            assert row['id'] == info['review_id'] and row['pull_request_id'] == pr
            assert row['reviewer'] == 'jewel[reviewer]' and row['decision'] == info['verdict']
            assert row['source_oid'] == info['source_oid'] and row['target_oid'] == info['target_oid']
            assert json.loads(row['body']) == report and row['findings'] == report['findings']
            assert row['confidence'] == report['confidence']
        return diff(second, target, FIXED), reviews, (rejected, approved)

    return run, diff(first, target, DRAFT), finish, lambda: diff(second, move_target(), FIXED)


def exercise(page, directory, admin, password):
    run, initial, finish, move = seed(directory, admin)
    base = api.__globals__['base']
    location = base + '/#/run/' + run
    endpoint = base + '/api/v1/'
    pull = endpoint + 'pull-requests/' + initial['pr_id']
    reviews_url, diff_url = pull + '/reviews', pull + '/diff'
    reads, expected, refreshes, errors = [], [], [], []

    def guard(route):
        if not route.request.url.startswith(base + '/'):
            errors.append(route.request.url)
            return route.abort()
        route.continue_()

    def record(request):
        path = urlsplit(request.url).path
        if path.rstrip('/').endswith('/reviews'):
            reads.append((request.method, request.url))
        if path.endswith(('/diff', '/bootstrap', '/events')):
            refreshes.append(path)

    page.context.route('**/*', guard)
    page.context.on('request', record)
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.on('dialog', lambda dialog: (errors.append(dialog.message), dialog.dismiss()))
    page.goto(base)
    page.locator('[autocomplete=current-password]').fill(password)
    page.locator('[autocomplete=current-password]').press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    locale = page.locator('select:has(option[value="zh-TW"])').first
    locale.select_option('en')
    m = messages['en']
    touch = False
    tabs = page.locator('.j-run-tabs')
    body = page.locator('.j-run-body')
    viewer = body.locator('.j-diff')
    panel = body.locator('[data-review-rounds]')
    toggle = panel.locator('button[data-review-rounds-toggle]')
    rounds = panel.locator('[data-review-round]')
    replay = panel.locator('button[data-review-replay]')
    retry = panel.locator('button[data-review-rounds-retry]')
    alert = panel.get_by_role('alert')

    def clean():
        assert page.url == location and not errors, (page.url, errors)
        assert reads == expected, (reads, expected)

    def tab(name):
        return tabs.get_by_role('button', name=m[name], exact=True)

    def activate(button):
        if touch:
            button.tap()
        else:
            button.press('Enter')

    def size(control):
        box = control.bounding_box()
        assert box and min(box['width'], box['height']) >= 44, (control, box)

    def layout():
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        assert panel.evaluate('''el => [el, ...el.querySelectorAll('[data-review-round]')].every(node =>
            node.scrollWidth <= node.clientWidth && node.getBoundingClientRect().left >= 0 &&
            node.getBoundingClientRect().right <= innerWidth)''')

    def empty():
        expect(rounds).to_have_count(0)
        expect(replay).to_have_count(0)
        for marker in (ISSUE, SUGGESTION, m['terms']['approved'], m['terms']['changes_requested']):
            expect(panel).not_to_contain_text(marker)
        clean()

    def collapsed():
        expect(panel).to_be_visible()
        expect(toggle).to_be_visible()
        expect(toggle).to_have_accessible_name(m['reviewRounds'])
        expect(toggle).to_have_attribute('aria-expanded', 'false')
        expect(retry).to_have_count(0)
        size(toggle)
        empty()
        layout()

    def changes(value, reviewed=True):
        with page.expect_response(diff_url) as response:
            activate(tab('changes'))
        assert response.value.status == 200 and response.value.json() == value
        expect(viewer).to_contain_text(FIXED if reviewed else DRAFT)
        if reviewed:
            collapsed()
        else:
            expect(panel).to_have_count(0)
            clean()

    page.goto(location)
    changes(initial, reviewed=False)
    page.goto(base + '/#/')
    expect(tabs).to_have_count(0)
    diff, reviews, sequences = finish()
    approved, rejected = reviews['items']
    page.goto(location)

    def request(button, status=200, payload=None):
        clean()
        expected.append(('GET', reviews_url))
        if payload is not None:
            page.route(reviews_url, lambda route: route.fulfill(status=status, json=payload), times=1)
        with page.expect_response(reviews_url) as result:
            activate(button)
        response = result.value
        assert response.status == status
        if payload is None:
            assert response.headers['cache-control'] == 'private, no-store' and response.json() == reviews
        expect(toggle).to_have_attribute('aria-expanded', 'true')
        clean()

    def rendered(current=True):
        expect(rounds).to_have_count(2)
        expect(replay).to_have_count(2)
        expect(panel).not_to_contain_text('"verdict"')
        expect(alert).to_have_count(0)
        expect(retry).to_have_count(0)
        for i, (review, decision) in enumerate([(rejected, 'changes_requested'), (approved, 'approved')]):
            row = rounds.nth(i)
            active = current and i == 1
            expect(row).to_have_attribute('data-current', str(active).lower())
            expect(row).to_contain_text(m['reviewRound'].format(i + 1))
            expect(row).to_contain_text(m['terms'][decision])
            expect(row).to_contain_text(m['reviewRoundCurrent' if active else 'reviewRoundHistorical'])
            expect(row).to_contain_text(m['reviewConfidence'].format(round(review['confidence'] * 100)))
            summary = row.locator('summary')
            expect(summary).to_contain_text(f"{review['target_oid'][:8]} → {review['source_oid'][:8]}")
            size(summary)
            button = row.locator('[data-review-replay]')
            expect(button).to_have_accessible_name(m['reviewRoundReplay'].format(i + 1))
            size(button)
        for text in (FILE + ':+2', ISSUE, m['findingSuggestion'].format(SUGGESTION)):
            expect(rounds.first).to_contain_text(text)
            expect(rounds.last).not_to_contain_text(text)
        expect(viewer).to_contain_text(FIXED)
        layout()
        clean()

    def replay_round(index):
        activate(replay.nth(index))
        expect(tab('logs')).to_have_attribute('aria-pressed', 'true')
        log = body.get_by_role('region', name=m['logs'], exact=True)
        expect(log).to_be_focused()
        expect(body.get_by_role('switch')).not_to_be_checked()
        target = log.locator(f'[data-sequence="{sequences[index]}"]')
        expect(target).to_be_in_viewport()
        expect(target).to_contain_text('review.completed')
        expect(target).to_contain_text((rejected, approved)[index]['id'])
        other = log.locator(f'[data-sequence="{sequences[1-index]}"]')
        if other.count():
            expect(other).not_to_be_in_viewport()
        expect(panel).to_have_count(0)
        clean()

    for width, height in [(1440, 900), (390, 844)]:
        touch = width == 390
        page.set_viewport_size(dict(width=width, height=height))
        for lang in messages:
            m = messages[lang]
            locale.select_option(lang)
            expect(page.locator('html')).to_have_attribute('lang', lang)
            expect(tab('changes')).to_be_visible()
            for index in range(2):
                changes(diff)
                request(toggle)
                rendered()
                if index == 0 and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
                    panel.screenshot(path=Path(folder) / f'review-rounds-{width}-{lang}.png')
                replay_round(index)
            print(f'{lang} {width}x{height}: lazy history, both verdicts, findings and focused log destinations OK')

    changes(diff)
    request(toggle)
    rendered()
    for i, review in enumerate((rejected, approved)):
        row = rounds.nth(i)
        activate(row.locator('summary'))
        for key in ('target_oid', 'source_oid'):
            expect(row.get_by_text(review[key], exact=True)).to_be_visible()
        layout()
    page.reload()
    changes(diff)
    request(toggle)
    rendered()
    activate(toggle)
    collapsed()
    previous = refreshes.copy()
    # Hold the parsed body of a genuine 200. A held Playwright route can no
    # longer be fulfilled once Chromium cancels the request on panel close.
    page.evaluate('''url => {
        const original = window.fetch;
        window.fetch = async function(input, init) {
            if (new URL(input, location.href).href !== url) return original(input, init);
            window.fetch = original;
            const response = await original(input, init);
            const json = response.json.bind(response);
            response.json = async () => {
                const value = await json();
                window.heldReviewSignal = init.signal;
                await new Promise(resolve => { window.releaseReview = resolve; });
                return value;
            };
            return response;
        };
    }''', reviews_url)
    expected.append(('GET', reviews_url))
    with page.expect_response(reviews_url) as delayed:
        activate(toggle)
    assert delayed.value.status == 200 and delayed.value.json() == reviews
    page.wait_for_function('() => !!window.releaseReview')
    expect(toggle).to_have_attribute('aria-expanded', 'true')
    empty()
    activate(toggle)
    collapsed()
    page.wait_for_function('() => window.heldReviewSignal.aborted')

    def failed(message):
        expect(alert).to_be_visible()
        expect(alert).to_contain_text(message)
        expect(retry).to_be_visible()
        expect(retry).to_have_accessible_name(m['retry'])
        size(retry)
        empty()
        layout()
        expect(viewer).to_contain_text(FIXED)
        assert refreshes == previous, refreshes

    forbidden = dict(code='forbidden', error='Forbidden', message='Forbidden', details=dict(http_status=403))
    request(toggle, 403, forbidden)
    failed(m['errors']['forbidden'])
    # Even a valid late reply from the closed panel must not replace a new denial.
    page.evaluate('() => window.releaseReview()')
    page.evaluate('() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))')
    failed(m['errors']['forbidden'])
    wrong = rejected['source_oid'][:-1] + ('0' if rejected['source_oid'][-1] != '0' else '1')
    for changed in [dict(source_oid=wrong), dict(pull_request_id=run), dict(target_oid=approved['source_oid'])]:
        request(retry, 200, dict(items=[approved, dict(rejected, **changed)]))
        failed(m['couldNotLoadDataTryAgain'])
    request(retry)
    rendered()
    assert refreshes == previous, refreshes
    print('Reload, close, late reply, 403, mismatched reviews and local recovery without a diff reload OK')

    activate(tab('live'))
    expect(panel).to_have_count(0)
    moved = move()
    assert moved['source_oid'] == diff['source_oid'] and moved['target_oid'] != diff['target_oid']
    changes(moved)
    request(toggle)
    rendered(current=False)
    activate(toggle)
    collapsed()
    print(f'Moved target: both rounds historical; {len(reads)} explicit review GETs OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), has_touch=True, service_workers='block')
            exercise(page, directory, admin, password)
        finally:
            browser.close()
