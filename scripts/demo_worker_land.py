# SPDX-License-Identifier: GPL-3.0-or-later
"""Merge the signed worker publication from a fresh mobile administrator session."""
from contextlib import ExitStack
import re

from playwright.sync_api import expect

from demo_worker_approve import BODY, _history, _read, _revision, _session, _shown
from demo_worker_merge import DOCUMENT, TITLE
from demo_worker_release import receipt_json
from demo_worker_team import PATCH, PENDING
from demo_worker_verify import ID, REWORK, require, same_json


def _approved(run, reviews, pins):
    first, final, human = reviews
    revision = _revision(run, [first, final], pins)
    pr = revision['pr_id']
    expected = dict(id=human['id'], submitted_at=human['submitted_at'], pull_request_id=pr,
                    reviewer='admin', decision='approve', body=BODY, source_oid=pins['source_oid'],
                    target_oid=pins['target_oid'], edit_revision=pins['expected_revision'])
    require(ID.fullmatch(human['id']) and human['id'] not in (run, pr, first['id'], final['id'])
            and isinstance(human['submitted_at'], str) and human['submitted_at'].strip()
            and same_json(human, expected), 'expected one administrator approval on the reviewed version')
    return revision


def _visit(page, base, token, revision, *, refresh):
    pr = revision['pr_id']
    endpoint = f'{base}/api/v1/pull-requests/{pr}'
    # Refresh the signed-in home first; a hash change alone preserves the old dashboard.
    with ExitStack() as stack:
        bootstrap = stack.enter_context(page.expect_response(base + '/api/v1/bootstrap'))
        reads = {path: stack.enter_context(page.expect_response(endpoint + path))
                 for path in ('', '/reviews', '/merge-pool', '/diff', '/checks')}
        require(page.reload().status == 200, 'mobile merge refresh failed')
        if not refresh:
            expect(page.locator('aside nav')).to_be_attached()
            page.goto(f'{base}/#/pr/{pr}')
    snapshot = _read(page, bootstrap.value, token)
    data = {path: _read(page, response.value, token) for path, response in reads.items()}
    record, = [p for p in snapshot['pullRequests'] if p['id'] == pr]
    require(same_json(data[''], dict(record, publication=data['']['publication']))
            and same_json(data['/merge-pool'], dict(pr_id=pr, run_id=None, candidate=None)),
            'wrong manual pull request')
    checks = data['/checks']
    require(same_json({key: checks[key] for key in revision}, revision) and checks['discovery_pending'] is False
            and checks['dispatch'] == ('closed' if refresh else 'available'), 'wrong mobile merge checks')
    return snapshot, record, data


def _open(run, revision, reviews, snapshot, record, data):
    _, repo, task = _session(snapshot, run)
    source, target = revision['source_oid'], revision['target_oid']
    publication = data['']['publication']
    checkpoint = publication['checkpoint']
    branches = dict(source_branch='agent/' + run, target_branch='main')
    require(record['state'] == 'open' and record['title'] == TITLE and record.get('source_provider') is None
            and record['repository_id'] == repo and record['repository_owner'] == 'acme'
            and record['repository_name'] == 'e2e-api' and branches.items() <= record.items()
            and same_json(record['edit_revision'], revision['edit_revision'])
            and re.fullmatch('[0-9a-f]{40}', checkpoint) and checkpoint not in (source, target)
            and same_json(publication, dict(run_id=run, source_oid=source, checkpoint=checkpoint))
            and same_json(data['/reviews'], dict(items=reviews)), 'wrong approved worker publication')
    signed = dict(PENDING, approved=True, signed_by='signer')
    file = dict(path='health.md', start=0, additions=1, deletions=0, binary=False)
    patch = data['/diff']['patch']
    diff = dict(revision, **branches, files=[file], patch=patch)
    require(PATCH.fullmatch(patch) and same_json(data['/diff'], dict(diff, path_approvals=dict(items=[signed]))),
            'wrong worker diff or missing team signature')
    job, = data['/checks']['items']
    require(data['/checks']['workflow_changed'] is False and job['run_id'] == run and ID.fullmatch(job['job_id'])
            and job['path'] == REWORK and job['instance'] == 'rework' and job['state'] == 'succeeded'
            and same_json(job['attempts'], 1), 'wrong presubmit before mobile merge')
    return task, diff, job


def _inspect(page, location, publication, diff, job, reviews, merged=None):
    run, checkpoint = publication['run_id'], publication['checkpoint']
    source, target = diff['source_oid'], diff['target_oid']
    expect(page).to_have_url(location)
    expect(page.locator('html')).to_have_attribute('lang', 'en')
    expect(page.locator('aside a[href="#/settings"]')).to_have_attribute('title', 'admin')
    view = page.locator('#view')
    _shown(view.locator('a[href="#/r/acme~e2e-api/pulls"]'), 'acme/e2e-api')
    _shown(view.locator('h1'), f'{TITLE} #{diff["pr_id"][:8]}')
    chips = view.locator('h1 + div')
    _shown(chips.locator('.j-chip').first, 'Merged' if merged else 'Open')
    _shown(chips.locator('.j-chip').nth(1), f'agent/{run} → main')
    _shown(chips.locator(f'a[href="#/run/{run}"]'), 'Run ' + run[:8])
    _shown(chips.locator(f'span[title="{source}"]'), 'Code commit ' + source[:8])
    _shown(chips.locator(f'a[href="#/run/{run}?checkpoint={checkpoint}"]'), 'Checkpoint ' + checkpoint[:8])
    _shown(view.locator(f'p[title="{source} → {target}"]'), f'{source[:8]} → {target[:8]}')
    file = view.locator('.j-diff-file')
    expect(file).to_have_count(1)
    file.scroll_into_view_if_needed()
    expect(file).to_be_in_viewport()
    _shown(file.locator('h3 bdi'), 'health.md')
    _shown(file.locator('h3 .j-chip'), '+1')
    expect(file.locator('.j-diff-line')).to_have_count(3)
    expect(file.locator('.j-diff-line[data-side=meta] code')).to_have_text(
        ['New file · mode 100644', '@@ -0,0 +1 @@'], use_inner_text=True)
    _shown(file.locator('.j-diff-line[data-side=source] code'), '+' + DOCUMENT.rstrip('\n'))
    link = view.locator('.j-repo-checks a')
    expect(link).to_have_attribute('href', f'#/run/{run}?job={job["job_id"]}')
    _shown(link.locator('.j-chip'), 'Succeeded')
    _history(view, reviews)
    expect(view.get_by_role('alert')).to_have_count(0)
    expect(view.get_by_role('button', name='Approve and merge', exact=True)).to_have_count(0)
    require(page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'mobile merge overflow')
    if merged:
        _shown(view.locator(f'p[title="{merged}"]'), 'Merge commit ' + merged[:8])
        expect(view.get_by_text('This pull request has ended.', exact=True)).to_be_visible()
        expect(view.locator('[data-merge-approved], [data-approve-only], .j-review-actions, textarea')).to_have_count(0)
        return

    manual = 'Merging requires manual approval. Changes on either branch require a new review.'
    expect(view.get_by_text(manual, exact=True)).to_be_visible()
    row = view.locator('h3:text-is("Path approvals") + ul > li')
    row.evaluate('el => el.scrollIntoView({block: "center"})')
    expect(row).to_be_in_viewport()
    _shown(row, 'Approved @acme/reviewers · health.md\nPlatform rule · One team member can sign\nSigned by @signer')
    editor = view.get_by_role('textbox', name='Reviews', exact=True)
    expect(editor).to_be_editable()
    expect(editor).to_have_value('')
    expect(view.locator('button[data-approve-only]')).to_be_disabled()
    status = view.locator('button[data-approve-only] + [role=status]')
    _shown(status, 'You approved this version. The pull request is still open.')
    status.evaluate('el => el.scrollIntoView({block: "center"})')
    expect(status).to_be_in_viewport()
    button = view.locator('button[data-merge-approved]')
    _shown(button, 'Merge approved version')
    expect(button).to_have_accessible_name('Merge approved version')
    expect(button).to_be_enabled()
    expect(button).to_be_in_viewport()
    box = button.bounding_box()
    require(box and min(box['width'], box['height']) >= 44, 'small mobile merge button')
    expect(page).to_have_url(location)
    return button


def _submit(page, base, token, button, confirm, identity, record, data, pins):
    endpoint = f'{base}/api/v1/pull-requests/{record["id"]}'
    me = base + '/api/v1/auth/me'
    expected = {endpoint + path: data[path] for path in ('', '/reviews', '/merge-pool', '/diff')}
    reads, writes = [], []

    def request_started(request):
        if request.method != 'GET':
            writes.append(request)

    def received(response):
        # The automatic readback after the POST must not count as a preflight read.
        if not writes and (response.url in expected or response.url == me):
            reads.append(response)

    page.on('request', request_started)
    page.on('response', received)
    try:
        receipt = confirm(button)
    finally:
        page.remove_listener('response', received)
        page.remove_listener('request', request_started)
    sent, = writes
    posted = sent.response()
    require(sent.method == 'POST' and sent.url == endpoint + '/merge' and sent.frame == page.main_frame
            and sent.redirected_from is None and sent.headers.get('authorization') == 'Bearer ' + token
            and sent.headers.get('content-type') == 'application/json'
            and same_json(receipt_json(sent.post_data_buffer), dict(pins, method='merge'))
            and posted is not None and posted.status == 200 and posted.headers.get('cache-control') == 'private, no-store'
            and posted.headers.get('content-type', '').partition(';')[0] == 'application/json'
            and isinstance(receipt, dict) and same_json(receipt_json(posted.body()), receipt)
            and isinstance(receipt['updated_at'], str) and receipt['updated_at'].strip()
            and same_json(receipt, dict(record, state='merged', updated_at=receipt['updated_at'])),
            'wrong mobile merge request or receipt')
    require({r.url for r in reads} == {*expected, me}, 'missing administrator or version check before merge')
    for response in reads:
        if response.url == me:
            request = response.request
            require(request.method == 'GET' and request.frame == page.main_frame and response.status == 200
                    and request.redirected_from is None and request.headers.get('authorization') == 'Bearer ' + token
                    and same_json(receipt_json(response.body()), dict(identity=identity)), 'administrator changed before merge')
        else:
            require(same_json(_read(page, response, token), expected[response.url]), 'approval or version changed before merge')
    return receipt


def land(page, base, run, reviews, pins, confirm) -> dict:
    """Use the existing administrator session. Only confirm(button) may tap and submit the merge."""
    revision = _approved(run, reviews, pins)
    location = f'{base}/#/pr/{revision["pr_id"]}'
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url in (base + '/', base + '/#/')
            and page.viewport_size == dict(width=390, height=844), 'unexpected mobile merge home')
    token = page.evaluate("localStorage.getItem('jewel_token')")
    require(isinstance(token, str) and re.fullmatch('[A-Za-z0-9_-]{43}', token), 'missing admin session')
    snapshot, record, data = _visit(page, base, token, revision, refresh=False)
    task, diff, job = _open(run, revision, reviews, snapshot, record, data)
    publication = data['']['publication']
    button = _inspect(page, location, publication, diff, job, reviews)
    receipt = _submit(page, base, token, button, confirm, snapshot['identity'], record, data, pins)

    # Wait for the UI to show the resulting commit before reloading the same PR.
    view = page.locator('#view')
    _shown(view.locator('h1 + div .j-chip').first, 'Merged')
    commit = view.locator('p[title]:has(code)')
    expect(commit).to_have_attribute('title', re.compile('^[0-9a-f]{40}$'))
    merged = commit.get_attribute('title')
    _shown(commit, 'Merge commit ' + merged[:8])
    _history(view, reviews)
    refreshed, saved, after = _visit(page, base, token, revision, refresh=True)
    current, = [r for r in refreshed['runs'] if r['id'] == run]
    require(same_json(refreshed['identity'], snapshot['identity']) and current['task_id'] == task
            and current['state'] == 'Merged' and same_json(current['rework_count'], 1)
            and same_json(saved, receipt) and same_json(after['']['publication'], publication)
            and same_json(after['/reviews'], dict(items=reviews)) and same_json(after['/checks']['items'], [job])
            and merged not in ('0' * 40, pins['source_oid'], pins['target_oid'], publication['checkpoint'],
                               reviews[0]['source_oid'])
            and same_json(after['/diff'], dict(diff, merge_oid=merged, merge_method='merge')),
            'merged publication, version, checks or reviews changed on refresh')
    _inspect(page, location, publication, diff, job, reviews, merged)
    return receipt
