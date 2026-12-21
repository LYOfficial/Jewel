# SPDX-License-Identifier: GPL-3.0-or-later
"""Start the reviewed rework check once and verify its mobile PR link across reload."""
import re

from playwright.sync_api import expect

from demo_worker_release import receipt_json, timestamp
from demo_worker_verify import ID, REWORK, WORKFLOW, require, same_json


STATES = ('queued', 'running', 'succeeded')


def _revision(run, empty):
    pr, edit = empty['pr_id'], empty['edit_revision']
    source, target = empty['source_oid'], empty['target_oid']
    digest = empty['workflows'][1]['digest']
    revision = dict(pr_id=pr, edit_revision=edit, source_oid=source, target_oid=target)
    workflows = [dict(path=WORKFLOW, matches=False, reason='event_mismatch'),
                 dict(path=REWORK, matches=True, reason=None, jobs=1, digest=digest)]
    require(ID.fullmatch(pr) and ID.fullmatch(run) and pr != run and type(edit) is int and 0 <= edit < 2**53
            and source != target and all(re.fullmatch('[0-9a-f]{40}', oid) and oid != '0' * 40 for oid in (source, target))
            and re.fullmatch('[0-9a-f]{64}', digest)
            and same_json(empty, dict(revision, dispatch='available', discovery_pending=False,
                                      workflow_changed=False, workflows=workflows, items=[])), 'invalid check reference')
    return revision


def _exchange(page, response, endpoint, authorization, body=None):
    request = response.request
    require(request.url == response.url == endpoint and request.frame == page.main_frame
            and request.resource_type == 'fetch' and request.redirected_from is None and request.redirected_to is None
            and request.headers.get('authorization') == authorization and not response.from_service_worker
            and response.headers.get('cache-control') == ('private, no-store' if body is None else 'no-store')
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json',
            'invalid mobile check exchange')
    if body is None:
        require(request.method == 'GET' and request.post_data_buffer is None and response.status == 200,
                'invalid mobile check read')
    else:
        require(request.method == 'POST' and response.status == 201 and request.headers.get('content-type') == 'application/json'
                and same_json(receipt_json(request.post_data_buffer), body), 'wrong mobile check submission')
    return receipt_json(response.body())


def _queued(receipt, revision, run):
    job, = receipt['items']
    batch, _, instance = job['job_key'].partition(':')
    require(same_json(receipt, dict(revision, workflow=REWORK, items=[job]))
            and ID.fullmatch(job['id']) and ID.fullmatch(batch) and len({revision['pr_id'], run, job['id'], batch}) == 4
            and instance == 'rework' and job['run_id'] == run and job['workflow_name'] == REWORK
            and job['trust_level'] == 'presubmit' and job['state'] == 'queued' and same_json(job['attempts'], 0)
            and same_json(job['state_version'], 0) and job['finished_at'] is None, 'wrong queued check')
    return job


def _panel(page, location, run, revision):
    source, target = revision['source_oid'], revision['target_oid']
    expect(page).to_have_url(location)
    expect(page.locator('html')).to_have_attribute('lang', 'en')
    expect(page.locator('aside a[href="#/settings"]')).to_have_attribute('title', 'admin')
    view = page.locator('#view')
    head = view.locator('h1 + div')
    expect(head.locator('.j-chip').first).to_have_text('Open')
    expect(head.locator('.j-chip').nth(1)).to_have_text(f'agent/{run} → main')
    expect(head.locator(f'a[href="#/run/{run}"]')).to_be_visible()
    expect(head.locator(f'span[title="{source}"]')).to_have_text('Code commit ' + source[:8])
    pair = view.locator(f'p[title="{source} → {target}"]')
    expect(pair).to_be_visible()
    expect(pair).to_have_text(f'{source[:8]} → {target[:8]}')
    panel = view.locator('.j-repo-checks')
    expect(panel).to_have_accessible_name('Repository checks')
    expect(panel.locator('[aria-busy]')).to_have_attribute('aria-busy', 'false')
    advisory = f'Checks use source {source[:8]} and workflows from target {target[:8]}.'
    expect(panel.get_by_text(advisory)).to_be_visible()
    paths = panel.locator('h3')
    expect(paths).to_have_text([WORKFLOW, REWORK])
    expect(paths.first).to_be_visible()
    expect(paths.last).to_be_visible()
    other = paths.first.locator('xpath=..')
    expect(other.get_by_text('No pull request trigger configured.', exact=True)).to_be_visible()
    expect(panel.locator('select, [role=status], [role=alert]')).to_have_count(0)
    return panel


def _center(page, node):
    node.evaluate('el => el.scrollIntoView({block: "center", behavior: "instant"})')
    expect(node).to_be_in_viewport()
    box = node.bounding_box()
    require(box and min(box['width'], box['height']) >= 44
            and page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'invalid mobile check layout')


def _result(checks, empty, job, previous=None):
    result, = checks['items']
    state, finished = result['state'], result['finished_at']
    expected = dict(job_id=job['id'], run_id=job['run_id'], path=REWORK, instance='rework', state=state,
                    attempts=0 if state == 'queued' else 1, finished_at=finished)
    require(state in STATES and same_json(checks, dict(empty, items=[expected])), 'wrong mobile check result')
    if state == 'succeeded':
        require(timestamp(finished) >= timestamp(job['created_at']), 'invalid check completion time')
    else:
        require(finished is None, 'unfinished check has a completion time')
    if previous:
        require(STATES.index(state) >= STATES.index(previous['state'])
                and (previous['state'] != 'succeeded' or previous == result), 'check regressed on reload')
    return result


def _link(page, panel, result):
    link = panel.locator('a')
    expect(link).to_have_count(1)
    expect(link).to_have_attribute('href', f'#/run/{result["run_id"]}?job={result["job_id"]}')
    expect(link).to_have_attribute('title', 'rework')
    expect(link.locator('xpath=ancestor::ul[1]/preceding-sibling::h3')).to_have_text(REWORK)
    expect(link.get_by_text('rework', exact=True)).to_be_visible()
    expect(link.locator('.j-chip')).to_have_text(result['state'].capitalize())
    expect(panel.locator('[aria-busy] button, [role=alert]')).to_have_count(0)
    _center(page, link)


def start_check(page, base, run, empty, confirm) -> dict:
    """Delegate the sole tap to confirm and return its original batch for full plan verification."""
    revision = _revision(run, empty)
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url == base + '/'
            and page.viewport_size == dict(width=390, height=844), 'unexpected mobile check home')
    token = page.evaluate("localStorage.getItem('jewel_token')")
    require(isinstance(token, str) and re.fullmatch('[A-Za-z0-9_-]{43}', token), 'missing mobile check session')
    authorization = 'Bearer ' + token
    location = f'{base}/#/pr/{revision["pr_id"]}'
    endpoint = f'{base}/api/v1/pull-requests/{revision["pr_id"]}/checks'
    body = dict(path=REWORK, source_oid=revision['source_oid'], target_oid=revision['target_oid'])
    if revision['edit_revision']:
        body['expected_revision'] = revision['edit_revision']

    # Track full discovery requests separately from the card's results_only polls.
    events = []

    def requested(request):
        if request.method != 'GET' or request.url == endpoint:
            events.append(request)

    def responded(response):
        request = response.request
        if (response.url == endpoint and request.method == 'POST') or request.resource_type == 'document':
            events.append(response)

    page.on('request', requested)
    page.on('response', responded)
    try:
        with page.expect_response(endpoint) as initial:
            page.goto(location)
        require(same_json(_exchange(page, initial.value, endpoint, authorization), empty), 'unexpected initial checks')
        panel = _panel(page, location, run, revision)
        expect(panel.locator('a')).to_have_count(0)
        expect(panel.locator('[aria-busy] button')).to_have_count(1)
        button = panel.get_by_role('button', name='Run check', exact=True)
        expect(button).to_be_visible()
        expect(button.locator('xpath=preceding-sibling::h3')).to_have_text(REWORK)
        expect(button).to_be_enabled()
        _center(page, button)
        require(events == [initial.value.request] and page.url == location, 'unexpected activity before check')
        with (page.expect_response(lambda r: r.url == endpoint and r.request.method == 'GET') as readback,
              page.expect_response(lambda r: r.url == endpoint and r.request.method == 'POST') as posted):
            receipt = confirm(button)
        # The automatic GET must have started after the actual creation response.
        created = posted.value
        sequence = [initial.value.request, created.request, created, readback.value.request]
        require(events == sequence
                and same_json(_exchange(page, created, endpoint, authorization, body), receipt), 'ambiguous check receipt')
        job = _queued(receipt, revision, run)
        result = _result(_exchange(page, readback.value, endpoint, authorization), empty, job)
        _link(page, _panel(page, location, run, revision), result)
        with page.expect_response(endpoint) as refreshed:
            document = page.reload()
            require(document.status == 200, 'mobile check refresh failed')
        reopened = _result(_exchange(page, refreshed.value, endpoint, authorization), empty, job, result)
        _link(page, _panel(page, location, run, revision), reopened)
        require(events == [*sequence, document, refreshed.value.request]
                and page.url == location, 'unexpected activity after check')
        return receipt
    finally:
        page.remove_listener('response', responded)
        page.remove_listener('request', requested)
