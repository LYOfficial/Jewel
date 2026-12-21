# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the original SSH checkout while an actual model call is in flight."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import traceback
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from remote_contract import RemoteContract, WORKSPACE


assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')


def report_failure(kind, error, trace):
    # Public annotations must not include HTTP bodies, cookies or browser arguments.
    frames = [f.lineno for f in traceback.extract_tb(trace) if f.filename == __file__]
    if frames:
        location = ', '.join(map(str, frames))
        print(f'::error file=scripts/test-workspace.py,line={frames[-1]}::'
              f'Workspace handoff failed ({kind.__name__}, lines {location})', file=sys.stderr)
    sys.__excepthook__(kind, error, trace)


if os.getenv('GITHUB_ACTIONS') == 'true':
    sys.excepthook = report_failure

session = sys.stdin.readline().strip()
static = os.environ['JEWEL_API_TOKEN']
contract = RemoteContract(sys.argv[1], session)


def api(path, body=None, status=200, token=session):
    req = Request(sys.argv[1] + '/api/v1/' + path, None if body is None else json.dumps(body).encode(),
                  {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
    try:
        response = urlopen(req, timeout=15)
    except HTTPError as error:
        response = error
    with response:
        assert response.status == status, (path, response.status, status)
        if path.endswith(('/file', '/commit', '/list')) and status == 200:
            assert response.headers['Cache-Control'] == 'private, no-store'
        raw = response.read()
        result = json.loads(raw) if raw else None
        if '/takeover/' in path:
            contract.check(path.rsplit('/', 1)[1], body, status, result)
        return result


def compose(service, *args):
    return subprocess.check_output(['docker', 'compose', 'exec', '-T', service, *args], text=True, timeout=40)


def wait_for(read):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(.2)
    raise AssertionError('timed out waiting for handoff: ' + str(api(run)))


def start():
    task = api('tasks', dict(owner='acme', repository='e2e-api', title='Workspace handoff',
                             description='Preserve the intermediate test edit', merge_policy='agent_plus_human'), 201)
    path = 'runs/' + api('tasks/' + task['id'] + '/runs', {}, 201)['id']
    api(path + '/dispatch', {}, 202)
    wait_for_provider()
    return path


def wait_for_provider():
    compose('mock-llm', 'python', '-c', '''import time,pathlib
deadline=time.monotonic()+30
while not pathlib.Path('/tmp/handoff').exists():
    assert time.monotonic()<deadline
    time.sleep(.1)''')


run = start()
preview = api(run)['takeover_preview']
attempt = preview['attempt']
root = '/home/jewel/.jewel/jobs/'
directory, = [p for p in compose('sshd-worker', 'ls', root).splitlines() if p.startswith(attempt + '-')]
original = root + directory + '/repo/test_health.py'
pending = compose('sshd-worker', 'cat', original)
assert 'agent pending' in pending
lock = run + '/takeover'
lease = api(lock, dict(expected=preview), 201)['takeover']['id']
try:
    workspace = wait_for(lambda: api(lock).get('workspace'))
    assert workspace['attempt'] == attempt and workspace['takeover_id'] == lease
    assert 'workspace' not in api(lock, token=static)
    endpoint = lock + '/file'
    request = dict(takeover_id=lease, attempt=attempt, path='test_health.py')
    api(endpoint, request, 403, static)
    api(endpoint, dict(request, attempt='old'), 409)
    api(endpoint, dict(request, takeover_id='old'), 409)
    for path in ['../checkpoint', '.git/config', '.env', 'relay.txt', 'missing']:
        api(endpoint, dict(request, path=path), 422)
    file = api(endpoint, request)
    assert file['content'] == pending and file['sha256'] == hashlib.sha256(pending.encode()).hexdigest()
    edited = pending.replace('agent pending', '人工核验通过')
    save = dict(request, content=edited, expected_sha256=file['sha256'])
    api(endpoint, dict(save, content='token=private'), 422)
    saved = api(endpoint, save)
    api(endpoint, save, 409)
    assert saved['content'] == compose('sshd-worker', 'cat', original) == edited
    assert saved == api(endpoint, request)
    events = [json.loads(e['message']) for e in api(run + '/events')['items'] if e['message'].startswith('{')]
    assert [e['kind'] for e in events if e['kind'].startswith('workspace.')] == ['workspace.ready', 'workspace.saved']
    assert '人工核验通过' not in str(events)
    api(lock + '/release', dict(takeover_id=lease, reason='End test of discarded edits'))
    api(endpoint, request, 409)
    wait_for(lambda: directory not in compose('sshd-worker', 'ls', root).splitlines())
    assert api(run)['state'] == 'Paused'
    api(run + '/transition', dict(state='Cancelled', message='End workspace test'))
finally:
    compose('mock-llm', 'rm', '-f', '/tmp/handoff')
print('Stopped single Agent, edited same SSH checkout, digest conflict, lease fencing and cleanup OK')


def git(*args):
    return compose('jewel', 'git', '-C', '/data/repos/acme/e2e-api.git', *args).strip()


def events_of(kind):
    events = (json.loads(e['message']) for e in api(run + '/events')['items'] if e['message'].startswith('{'))
    return [e for e in events if e.get('kind') == kind]


def verify_publication(base, returned):
    human = returned['commit_id']
    assert returned['status'] == 'returned' and returned['diff_summary'] == 'test_health.py +1 -1'
    assert git('log', '-1', '--format=%an|%cn|%s|%P', human) == f'admin|admin|Verify the health test|{base}'
    assert git('show', human + ':test_health.py') == edited.strip()
    assert git('rev-parse', f"refs/jewel/handoffs/{returned['id']}/{human}") == human
    review, = wait_for(lambda: events_of('review.completed'))
    roles = {m['role']: m['model_id'] for m in api(run + '/models')['items']}
    assert review['verdict'] == 'approve' and review['model_id'] == roles['reviewer'] != roles['coder']
    assert api(run)['rework_count'] == 0 and api(run)['state'] == 'Reviewing'
    first, second = events_of('agent.checkout')
    assert first['attempt'] != second['attempt'] and [first['data']['base'], second['data']['base']] == [base, human]
    record, = events_of('workspace.committed')
    assert api(run + '/takeover')['takeover'] == returned
    assert record['commit_id'] == human and record['attempt'] == first['attempt'] == returned['workspace_attempt']
    published, = events_of('agent.published')
    checkpoint, = events_of('checkpoint.appended')
    source = published['source_oid']
    assert source == checkpoint['business_commit'] == git('rev-parse', 'agent/' + run.split('/')[1])
    assert git('rev-parse', source + '^') == human and git('rev-parse', 'main') == base
    assert git('show', source + ':test_health.py') == edited.strip()
    assert git('diff', '--name-only', human, source) == 'handoff.md'


run = start()
lock = run + '/takeover'
try:
    preview = api(run)['takeover_preview']
    lease = api(lock, dict(expected=preview), 201)['takeover']['id']
    workspace = wait_for(lambda: api(lock).get('workspace'))
    base = git('rev-parse', 'main')
    assert workspace['base'] == base
    request = dict(takeover_id=lease, attempt=preview['attempt'], path='test_health.py')
    listing = dict(request, path='')
    api(lock + '/list', listing, 403, static)
    api(lock + '/list', dict(listing, path='.jewel'), 422)
    api(lock + '/list', dict(listing, path='../'), 422)
    page = api(lock + '/list', listing)
    paths = {e['name'] for e in page['items']}
    assert 'test_health.py' in paths and not paths.intersection({'.git', '.jewel', 'relay.txt'})
    file = api(lock + '/file', dict(request, compare=True))
    assert file['base'] == base and file['original'].strip() == git('show', base + ':test_health.py')
    assert file['content'] == pending
    saved = api(lock + '/file', dict(request, content=edited, expected_sha256=file['sha256']))
    submit = dict(workspace, files={'test_health.py': saved['sha256']},
                  note='Keep the human edit', message='Verify the health test')
    commit = lock + '/commit'
    api(commit, submit, 403, static)
    api(commit, dict(submit, base='0' * 40), 409)
    api(commit, dict(submit, files={'test_health.py': file['sha256']}), 409)
    api(commit, dict(submit, files={'.git/config': file['sha256']}), 422)
    api(commit, dict(submit, files={}), 422)
    problem = api(commit, dict(submit, holder='other'), 422)
    assert problem['code'] == 'invalid_fields' and 'holder' not in str(problem)
    assert not events_of('workspace.committed')
    result = api(commit, submit)
    contract.require(WORKSPACE)
    returned = result['takeover']
    assert returned['workspace_attempt'] == workspace['attempt']
    assert returned['id'] == lease
    api(commit, submit, 409)
    api(lock + '/list', listing, 409)
    api(lock + '/file', request, 409)
finally:
    compose('mock-llm', 'rm', '-f', '/tmp/handoff')

verify_publication(base, returned)
queued = events_of('agent.queued')[0]
assert not api(run + '/jobs')['items'] and not queued['auto_checks'] and not queued['post_merge_checks']
assert not queued['run_checks'] and queued['run_oid'] is None
print('Human Git parent, private checkout, fresh attempt, combined review and single publication OK')


def check_retry(page, url, shipped, job, worker):
    from playwright.sync_api import expect

    page.goto(f'{url}/#/run/{shipped}?job={job}')
    page.locator('[data-job-attempts-toggle]').click()
    expect(page.locator('[data-job-attempt]')).to_have_count(2)
    select = page.locator('select[data-job-log-filter]')
    for number, marker in [('1', 'retrying'), ('2', '[REDACTED]health version OK')]:
        expect(page.locator(f'[data-job-attempt="{number}"] code')).to_have_text(worker)
        expect(page.locator(f'[data-job-attempt="{number}"] [data-attempt-region="cross"]')).to_be_visible()
        select.select_option(number)
        expect(select).to_have_value(number)
        expect(page.locator(f'[data-job-log-attempt]:not([data-job-log-attempt="{number}"])')).to_have_count(0)
        # The marker can span multiple worker polls. Omit the display labels.
        rows = page.locator(f'[data-job-log-attempt="{number}"]')
        page.wait_for_function('''([selector,marker]) => Array.from(document.querySelectorAll(selector),
            row => Array.from(row.childNodes).filter(n => n.nodeType === 3).map(n => n.data).join('')
        ).join('').includes(marker)''', arg=[f'[data-job-log-attempt="{number}"]', marker], timeout=10000)
        assert all('mask-example' not in text for text in rows.all_text_contents())
    print('Chromium: matched both worker assignments to the failed and successful sandbox logs OK')


def browser_handoff(browser, account):
    from playwright.sync_api import expect

    global run
    url = sys.argv[1]
    assert urlsplit(url).hostname in ('127.0.0.1', 'localhost', '::1')
    messages = json.loads((Path(__file__).resolve().parents[1] / 'web/src/i18n/zh-CN.json').read_text(encoding='utf8'))
    page = browser.new_page(viewport={'width': 1440, 'height': 960}, locale='zh-CN')
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))

    def button(key):
        return page.get_by_role('button', name=messages[key], exact=True)

    page.goto(url)
    page.locator('[autocomplete=username]').fill(account['username'])
    page.locator('[autocomplete=current-password]').fill(account['password'])
    button('signIn').click()
    expect(page.locator('aside a[title="admin"]')).to_be_visible()
    # The single available worker and target carry deliberately different region labels.
    shipped, deployment = sys.argv[2:4]
    page.goto(url + '/#/run/' + shipped)
    warning = messages['crossRegionWorkers'].format('worker-a · west', 'deploy-b · east')
    expect(page.get_by_text(warning)).to_be_visible()
    # Check the actual SSH rework and reviewer records on the shipped Run,
    # after main has advanced. No fixtures or request interception here.
    reviews = []
    for event in api(f'runs/{shipped}/events')['items']:
        if event['message'].startswith('{'):
            info = json.loads(event['message'])
            if info.get('kind') == 'review.completed':
                reviews.append((event['sequence'], info))
    assert [r['verdict'] for _, r in reviews] == ['request_changes', 'approve']
    page.locator('.j-run-tabs').get_by_role('button', name=messages['changes'], exact=True).click()
    page.locator('[data-review-rounds-toggle]').click()
    rounds = page.locator('[data-review-round]')
    expect(rounds).to_have_count(2)
    for i, (_, record) in enumerate(reviews):
        expect(rounds.nth(i)).to_have_attribute('data-current', 'true' if i else 'false')
        expect(rounds.nth(i).locator('summary')).to_contain_text(record['source_oid'][:8])
    expect(rounds.first).to_contain_text('Missing test coverage')
    expect(rounds.first).to_contain_text('add a version test')
    rounds.first.locator('[data-review-replay]').click()
    logs = page.locator('.j-run-body').get_by_role('region', name=messages['logs'], exact=True)
    expect(logs).to_be_focused()
    expect(logs.locator(f'[data-sequence="{reviews[0][0]}"]')).to_contain_text(reviews[0][1]['review_id'])
    print('Chromium: shipped Run, first review findings, rework approval and matching log OK')
    page.locator(f'a[href="#/deploys/{deployment}"]').click()
    progress = page.get_by_role('progressbar', name=messages['relayConfirmed'])
    expect(progress).to_be_visible()
    assert progress.evaluate('p => p.value === p.max && p.max > 524288')
    expect(page.get_by_text(messages['relayReused'])).to_be_visible()
    expect(page.locator(f'.j-deployment-detail a[href="#/run/{shipped}"]')).to_be_visible()
    print('Chromium: cross-region fallback, exact managed deployment link and confirmed transfer OK')
    check_retry(page, url, shipped, *sys.argv[4:6])
    page.goto(url + '/#/')
    page.locator('main > header').get_by_role('button', name=messages['newTask'], exact=True).click()
    form = page.locator('dialog.j-task')
    form.locator('[name=repository]').select_option(label='acme/e2e-api')
    form.locator('[name=title]').fill('Workspace handoff')
    form.locator('textarea').fill('Preserve the intermediate test edit')
    expect(form.locator('dl')).to_contain_text('mock-agent')
    expect(form.locator('dl')).to_contain_text('mock-reviewer')
    form.locator('summary').click()
    form.locator('[name=merge_policy]').select_option('agent_plus_human')
    with page.expect_response(url + '/api/v1/task-runs') as created:
        form.locator('button[type=submit]').click()
    assert created.value.status == 201
    run = 'runs/' + created.value.json()['id']
    endpoint = url + '/api/v1/' + run
    page.wait_for_url(url + '/#/run/' + run.split('/')[1])
    assert created.value.request.post_data_json['preview']['models'] == api(run + '/models')['items']
    toggle = page.get_by_role('checkbox', name=messages['autoChecks'])
    expect(toggle).not_to_be_checked()
    toggle.check()
    expect(page.get_by_role('checkbox', name=messages['postMergeChecks'])).not_to_be_checked()
    with page.expect_response(endpoint + '/dispatch') as dispatched:
        button('dispatchAgent').click()
    assert dispatched.value.status == 202 and dispatched.value.request.post_data_json == dict(auto_checks=True)
    wait_for_provider()
    expect(page.locator('.j-run-code [data-change=added]')).to_contain_text('print("agent pending")', timeout=15000)
    preview = api(run)['takeover_preview']
    assert preview['state'] == 'Working'
    attempt = preview['attempt']
    directory, = [p for p in compose('sshd-worker', 'ls', root).splitlines() if p.startswith(attempt + '-')]
    original = root + directory + '/repo/test_health.py'
    assert compose('sshd-worker', 'cat', original) == pending
    button('takeOver').click()
    expect(page.get_by_role('dialog')).to_contain_text(messages['takeoverDiscard'])
    with page.expect_response(lambda r: r.url == endpoint + '/takeover' and r.request.method == 'POST') as acquired:
        button('confirmTakeover').click()
    assert acquired.value.status == 201 and acquired.value.request.post_data_json['expected'] == preview
    lease = acquired.value.json()['takeover']['id']
    button('workspaceEdit').click(timeout=20000)
    dialog = page.locator('dialog.j-workspace')
    expect(dialog.locator('nav [title="test_health.py"]')).to_have_count(2)
    dialog.locator('nav [title="test_health.py"]').last.click()
    field = dialog.locator('.cm-content')
    expect(field).to_contain_text('agent pending')
    include = dialog.get_by_role('checkbox', name=messages['workspaceSelect'])
    include.check()
    field.click()
    page.keyboard.press('Control+a')
    page.keyboard.insert_text(edited)
    with page.expect_response(endpoint + '/takeover/file') as saved:
        button('workspaceSave').click()
    digest = hashlib.sha256(edited.encode()).hexdigest()
    assert saved.value.status == 200 and saved.value.json()['sha256'] == digest
    assert compose('sshd-worker', 'cat', original) == edited
    expect(include).not_to_be_checked()
    include.check()
    dialog.locator('aside input').fill('Verify the health test')
    dialog.locator('textarea').fill('Keep the human edit')
    button('workspaceReview').click()
    expect(field).to_contain_text('人工核验通过')
    expect(dialog.locator('.cm-deletedChunk')).to_contain_text('health version OK')
    with page.expect_response(endpoint + '/takeover/commit') as result:
        button('workspaceCommit').click()
    assert result.value.status == 200 and result.value.headers['cache-control'] == 'private, no-store'
    assert result.value.request.post_data_json['files'] == {'test_health.py': digest}
    returned = result.value.json()['takeover']
    assert returned['id'] == lease and returned['workspace_attempt'] == attempt
    expect(dialog).to_have_count(0)
    page.locator('summary').filter(has_text='admin').click()
    expect(page.locator('details pre').filter(has_text=returned['commit_id'])).to_be_visible()
    verify_publication(base, returned)
    expect(page.locator('.j-run-code')).to_contain_text('Verified the human edit.', timeout=15000)
    expect(button('workspaceEdit')).to_have_count(0)
    published, = events_of('agent.published')
    checks = 'pull-requests/' + published['pull_request_id'] + '/checks?results_only=true'
    wait_for(lambda: not api(checks)['discovery_pending'])
    result = api(checks)
    assert result['source_oid'] == published['source_oid'] and result['target_oid'] == base
    assert len(result['items']) == 3
    expected = {row['job_id'] for row in result['items']}
    assert len(expected) == 3
    wait_for(lambda: {row['job_id'] for row in api(checks)['items'] if row['state'] == 'succeeded'} == expected)
    assert not errors, errors
    page.close()
    print('Chromium: login, atomic task, live edit, same SSH checkout, reviewed Git handoff and resumption OK')


if os.getenv('JEWEL_E2E_BROWSER') == '1':
    from playwright.sync_api import sync_playwright

    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=os.getenv('JEWEL_E2E_BROWSER_CHANNEL'))
        try:
            browser_handoff(browser, json.loads(sys.stdin.readline()))
        finally:
            compose('mock-llm', 'rm', '-f', '/tmp/handoff')
            browser.close()
