# SPDX-License-Identifier: GPL-3.0-or-later
"""Approve one reviewed worker publication on mobile and reopen the still-open PR."""
from contextlib import ExitStack
import re

from playwright.sync_api import expect

from demo_worker_merge import DOCUMENT, FINDING, TITLE
from demo_worker_release import receipt_json
from demo_worker_team import PATCH
from demo_worker_verify import ID, REWORK, require, same_json


BODY = 'Verified health.md against health.py.'


def _revision(run, reviews, pins):
    first, final = reviews
    pr = first['pull_request_id']
    ids = {run, pr, first['id'], final['id']}
    oids = {first['source_oid'], pins['source_oid'], pins['target_oid']}
    edit = pins['expected_revision']
    require(pins.keys() == {'source_oid', 'target_oid', 'expected_revision'} and type(edit) is int and edit >= 0
            and len(ids) == 4 and all(ID.fullmatch(i) for i in ids)
            and len(oids) == 3 and all(re.fullmatch('[0-9a-f]{40}', oid) for oid in oids)
            and final['source_oid'] == pins['source_oid'], 'invalid mobile approval references')
    for row, decision, findings in ((first, 'request_changes', [FINDING]), (final, 'approve', [])):
        report = dict(verdict=decision, confidence=row['confidence'], findings=findings)
        require(row['pull_request_id'] == pr and row['reviewer'] == 'jewel[reviewer]' and 'anchor' not in row
                and row['target_oid'] == pins['target_oid'] and same_json(row['edit_revision'], edit)
                and row['decision'] == decision and same_json(row['findings'], findings)
                and same_json(receipt_json(row['body']), report), 'wrong independent review for approval')
    return dict(pr_id=pr, source_oid=pins['source_oid'], target_oid=pins['target_oid'], edit_revision=edit)


def _read(page, response, token):
    request = response.request
    require(request.frame == page.main_frame and request.method == 'GET' and request.post_data_buffer is None
            and request.redirected_from is None and request.headers.get('authorization') == 'Bearer ' + token
            and response.status == 200 and response.headers.get('cache-control') == 'private, no-store'
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json',
            'invalid mobile approval read')
    return receipt_json(response.body())


def _session(snapshot, run):
    identity = snapshot['identity']
    user = identity['user']
    repo, = [r for r in snapshot['repositories'] if r['owner'] == 'acme' and r['name'] == 'e2e-api']
    current, = [r for r in snapshot['runs'] if r['id'] == run]
    task, = [t for t in snapshot['tasks'] if t['id'] == current['task_id']]
    require(identity['is_superadmin'] is True and identity['must_change_password'] is False
            and user['kind'] == 'human' and user['username'] == 'admin' and ID.fullmatch(user['id'])
            and ID.fullmatch(repo['id']) and repo['visibility'] == 'private' and repo['default_branch'] == 'main'
            and task['repository_id'] == repo['id'] and task['merge_policy'] == 'agent_plus_human'
            and task['title'] == TITLE and current['state'] == 'Reviewing' and same_json(current['rework_count'], 1),
            'wrong administrator, repository or worker run')
    return user['id'], repo['id'], task['id']


def _visit(page, base, token, run, revision, reviews, session, *, refresh):
    pr = revision['pr_id']
    location = f'{base}/#/pr/{pr}'
    endpoint = f'{base}/api/v1/pull-requests/{pr}'
    with ExitStack() as stack:
        reads = {path: stack.enter_context(page.expect_response(endpoint + path))
                 for path in ('', '/reviews', '/merge-pool', '/diff', '/checks')}
        if refresh:
            with page.expect_response(base + '/api/v1/bootstrap') as bootstrap:
                require(page.reload().status == 200, 'approval refresh failed')
        else:
            page.goto(location)
    if refresh:
        require(_session(_read(page, bootstrap.value, token), run) == session, 'approval session changed')
    data = {path: _read(page, response.value, token) for path, response in reads.items()}
    detail, diff, checks = data[''], data['/diff'], data['/checks']
    source = revision['source_oid']
    checkpoint = detail['publication']['checkpoint']
    branches = dict(source_branch='agent/' + run, target_branch='main')
    publication = dict(run_id=run, source_oid=source, checkpoint=checkpoint)
    require(detail['id'] == pr and detail['state'] == 'open' and detail['title'] == TITLE
            and detail['repository_owner'] == 'acme' and detail['repository_name'] == 'e2e-api'
            and detail['repository_id'] == session[1] and detail.get('source_provider') is None
            and branches.items() <= detail.items() and same_json(detail['edit_revision'], revision['edit_revision'])
            and re.fullmatch('[0-9a-f]{40}', checkpoint) and checkpoint not in (source, revision['target_oid'])
            and same_json(detail['publication'], publication)
            and same_json(data['/merge-pool'], dict(pr_id=pr, run_id=None, candidate=None))
            and same_json(data['/reviews'], dict(items=reviews)), 'wrong manual PR or review history')
    file = dict(path='health.md', start=0, additions=1, deletions=0, binary=False)
    expected = dict(revision, **branches, files=[file], patch=diff['patch'], path_approvals=dict(items=[]))
    require(PATCH.fullmatch(diff['patch']) and same_json(diff, expected), 'wrong or merged worker diff')
    job, = checks['items']
    require(same_json({key: checks[key] for key in revision}, revision) and checks['dispatch'] == 'available'
            and checks['discovery_pending'] is False and checks['workflow_changed'] is False
            and job['run_id'] == run and ID.fullmatch(job['job_id']) and job['path'] == REWORK
            and job['instance'] == 'rework' and job['state'] == 'succeeded' and same_json(job['attempts'], 1),
            'wrong presubmit for mobile approval')
    return publication, diff, job


def _shown(node, text):
    expect(node).to_be_visible()
    expect(node).to_have_text(text, use_inner_text=True)


def _history(view, reviews):
    rows = view.locator('[data-review-id]')
    expect(rows).to_have_count(len(reviews))
    for index, review in enumerate(reviews):
        row = rows.nth(index)
        expect(row).to_have_attribute('data-review-id', review['id'])
        expect(row).to_have_attribute('data-current', 'false' if index == 0 else 'true')
        expect(row).to_have_attribute('data-decision', review['decision'])
    _shown(rows.first.locator(':scope > b'), 'Independent reviewer · Request changes · Older version')
    _shown(rows.nth(1).locator(':scope > b'), 'Independent reviewer · Approve')
    for index, review in enumerate(reviews[:2]):
        confidence = int(review['confidence'] * 100 + 0.5)
        _shown(rows.nth(index).locator('p.j-muted'), f'Review confidence: {confidence}%')
    _shown(rows.first.locator('.j-finding-group h4'), 'Error · 1')
    _shown(rows.first.locator('.j-finding-group code'), 'health.md:+1')
    _shown(rows.first.locator('.j-finding[data-severity=error]'),
           f'{FINDING["message"]}\nSuggestion: {FINDING["suggestion"]}')
    expect(rows.nth(1).locator('.j-finding')).to_have_count(0)
    if len(reviews) == 3:
        _shown(rows.last.locator(':scope > b'), 'admin · Approve')
        _shown(rows.last.locator(':scope > div'), BODY)


def _inspect(page, location, evidence, reviews):
    publication, diff, job = evidence
    run, checkpoint = publication['run_id'], publication['checkpoint']
    source, target = diff['source_oid'], diff['target_oid']
    expect(page).to_have_url(location)
    expect(page.locator('html')).to_have_attribute('lang', 'en')
    expect(page.locator('aside a[href="#/settings"]')).to_have_attribute('title', 'admin')
    view = page.locator('#view')
    _shown(view.locator('a[href="#/r/acme~e2e-api/pulls"]'), 'acme/e2e-api')
    _shown(view.locator('h1'), f'{TITLE} #{diff["pr_id"][:8]}')
    chips = view.locator('h1 + div')
    _shown(chips.locator('.j-chip').first, 'Open')
    _shown(chips.locator('.j-chip').nth(1), f'agent/{run} → main')
    _shown(chips.locator(f'a[href="#/run/{run}"]'), 'Run ' + run[:8])
    _shown(chips.locator(f'span[title="{source}"]'), 'Code commit ' + source[:8])
    _shown(chips.locator(f'a[href="#/run/{run}?checkpoint={checkpoint}"]'), 'Checkpoint ' + checkpoint[:8])
    _shown(view.locator(f'p[title="{source} → {target}"]'), f'{source[:8]} → {target[:8]}')
    manual = 'Merging requires manual approval. Changes on either branch require a new review.'
    expect(view.get_by_text(manual, exact=True)).to_be_visible()
    file = view.locator('.j-diff-file')
    expect(file).to_have_count(1)
    file.scroll_into_view_if_needed()
    expect(file).to_be_in_viewport()
    _shown(file.locator('h3 bdi'), 'health.md')
    _shown(file.locator('h3 .j-chip'), '+1')
    expect(file.locator('.j-diff-line')).to_have_count(3)
    _shown(file.locator('.j-diff-line[data-side=source] code'), '+' + DOCUMENT.rstrip('\n'))
    link = view.locator('.j-repo-checks a')
    expect(link).to_have_attribute('href', f'#/run/{run}?job={job["job_id"]}')
    _shown(link.locator('.j-chip'), 'Succeeded')
    _history(view, reviews)
    editor = view.get_by_role('textbox', name='Reviews', exact=True)
    expect(editor).to_be_editable()
    expect(editor).to_have_value('')
    merge = view.get_by_role('button', name='Approve and merge' if len(reviews) == 2 else 'Merge approved version', exact=True)
    expect(merge).to_be_visible()
    expect(merge).to_be_enabled()
    button = view.locator('button[data-approve-only]')
    status = view.locator('button[data-approve-only] + [role=status]')
    _shown(button, 'Approve without merging')
    expect(button).to_have_accessible_name('Approve without merging')
    if len(reviews) == 2:
        expect(status).to_have_count(0)
        editor.fill(BODY)
        expect(editor).to_have_value(BODY)
        expect(button).to_be_enabled()
    else:
        expect(button).to_be_disabled()
        _shown(status, 'You approved this version. The pull request is still open.')
    # Keep this button clear of the fixed mobile merge bar.
    button.evaluate('el => el.scrollIntoView({block: "center"})')
    expect(button).to_be_in_viewport()
    box = button.bounding_box()
    require(box and min(box['width'], box['height']) >= 44
            and page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'invalid mobile approval layout')
    expect(view.get_by_role('alert')).to_have_count(0)
    expect(page).to_have_url(location)
    return button


def approve(page, base, run, reviews, pins, confirm) -> dict:
    """Use the existing admin session. Only confirm(button) may submit the review."""
    revision = _revision(run, reviews, pins)
    pr = revision['pr_id']
    location = f'{base}/#/pr/{pr}'
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url in (base + '/', base + '/#/')
            and page.viewport_size == dict(width=390, height=844), 'unexpected mobile approval home')
    token = page.evaluate("localStorage.getItem('jewel_token')")
    require(isinstance(token, str) and re.fullmatch('[A-Za-z0-9_-]{43}', token), 'missing admin session')
    # Hash navigation alone does not reread the repository visibility or account.
    with page.expect_response(base + '/api/v1/bootstrap') as bootstrap:
        require(page.reload().status == 200, 'admin home refresh failed')
    session = _session(_read(page, bootstrap.value, token), run)
    expect(page.locator('aside nav')).to_be_attached()
    evidence = _visit(page, base, token, run, revision, reviews, session, refresh=False)
    button = _inspect(page, location, evidence, reviews)
    endpoint = f'{base}/api/v1/pull-requests/{pr}/reviews'
    # Only a GET after the 201 can confirm the write, even if preflight also reads reviews.
    responses = []

    def observe(response):
        if response.url == endpoint:
            responses.append(response)

    page.on('response', observe)
    try:
        receipt = confirm(button)
        require(isinstance(receipt, dict) and ID.fullmatch(receipt['id'])
                and receipt['id'] not in {r['id'] for r in reviews} and isinstance(receipt['submitted_at'], str)
                and receipt['submitted_at'].strip(), 'invalid mobile approval identity')
        expected = dict(id=receipt['id'], submitted_at=receipt['submitted_at'], pull_request_id=pr,
                        reviewer='admin', decision='approve', body=BODY, source_oid=pins['source_oid'],
                        target_oid=pins['target_oid'], edit_revision=pins['expected_revision'])
        require(same_json(receipt, expected), 'wrong mobile approval receipt')
        approved = [*reviews, receipt]
        _inspect(page, location, evidence, approved)
        require(len(responses) >= 2 and all(same_json(_read(page, r, token), dict(items=reviews))
                                            for r in responses[:-2]), 'unexpected review preflight')
        posted, readback = responses[-2:]
        require(posted.request.method == 'POST' and posted.status == 201 and same_json(receipt_json(posted.body()), receipt)
                and same_json(_read(page, readback, token), dict(items=approved)), 'approval not confirmed')
    finally:
        page.remove_listener('response', observe)
    refreshed = _visit(page, base, token, run, revision, approved, session, refresh=True)
    require(same_json(refreshed, evidence), 'publication, diff or presubmit changed after approval')
    _inspect(page, location, refreshed, approved)
    return receipt
