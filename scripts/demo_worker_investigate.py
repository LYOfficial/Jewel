# SPDX-License-Identifier: GPL-3.0-or-later
"""Create one guarded investigation from the worker demo's rolled-back deployment."""
import re
from uuid import UUID

from playwright.sync_api import expect

from demo_worker_release import receipt_json, timestamp
from demo_worker_verify import ID, require, same_json


def _pending(data):
    ids = {key: data[key] for key in ('deployment_id', 'run_id', 'server_id', 'task_id')}
    revisions = data['revision'], data['rollback_revision']
    expected = dict(ids, revision=revisions[0], rollback_revision=revisions[1], result='RolledBack',
                    repository_owner='acme', repository_name='e2e-api', investigation_run_id=None)
    require(all(isinstance(i, str) and ID.fullmatch(i) and UUID(i).int for i in ids.values())
            and len(set(ids.values())) == 4 and revisions[0] != revisions[1]
            and all(isinstance(r, str) and re.fullmatch('[0-9a-f]{40}', r) and r != '0' * 40 for r in revisions)
            and same_json(data, expected), 'invalid pending investigation')
    return expected


def _private(page, response, token, method='GET', *, status=200):
    request = response.request
    require(request.frame == page.main_frame and request.method == method and request.redirected_from is None
            and (method != 'GET' or request.post_data_buffer is None)
            and request.headers.get('authorization') == 'Bearer ' + token and response.status == status
            and response.headers.get('cache-control') == 'private, no-store'
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json',
            'invalid private investigation response')
    data = receipt_json(response.body())
    require(isinstance(data, dict), 'invalid investigation receipt')
    return data


def _shown(node, text):
    expect(node).to_be_visible()
    expect(node).to_have_text(text, use_inner_text=True)


def _control(panel, name, label):
    tag = 'a' if name == 'open' else 'button[type=button]'
    node = panel.locator(f'{tag}[data-follow-up-{name}]')
    _shown(node, label)
    expect(node).to_be_enabled()
    box = node.bounding_box()
    require(box and min(box['width'], box['height']) >= 44, 'small investigation target')
    return node


def _expand(page, location, endpoint, token, expected):
    expect(page).to_have_url(location)
    expect(page.locator('html')).to_have_attribute('lang', 'en')
    expect(page.locator('aside a[href="#/settings"]')).to_have_attribute('title', 'admin')
    detail = page.locator('.j-deployment-detail')
    _shown(detail.locator('.j-card-head h2'), 'deploy-b')
    _shown(detail.locator('.j-card-head [role=status]'), 'Rolled back')
    for label, value in [('Transfer method', 'Chunked SSH relay'), ('Health', 'Failed'),
                         ('Revision', expected['revision']), ('Rollback revision', expected['rollback_revision']),
                         ('Deployment ID', expected['deployment_id'])]:
        _shown(detail.locator(f':scope > dl > dt:text-is("{label}") + dd'), value)
    source = detail.locator(':scope > dl a')
    _shown(source, expected['run_id'][:8])
    expect(source).to_have_attribute('href', '#/run/' + expected['run_id'])
    expect(detail.get_by_role('alert')).to_have_count(0)
    panel = detail.locator('[data-follow-up]')
    toggle = _control(panel, 'toggle', 'Deployment investigation')
    expect(toggle).to_have_attribute('aria-expanded', 'false')
    expect(panel.locator('dl, a, button:not([data-follow-up-toggle])')).to_have_count(0)
    with page.expect_response(endpoint) as received:
        toggle.tap()
    require(same_json(_private(page, received.value, token), expected), 'investigation changed')
    return panel


def _panel(panel, data):
    expect(panel.locator('[data-follow-up-toggle]')).to_have_attribute('aria-expanded', 'true')
    _shown(panel.get_by_role('status'), 'Deployment failed. The health check passed at the time of rollback.')
    expect(panel.locator('dt')).to_have_text(['Repository', 'Investigation task ID'])
    _shown(panel.locator('dd').first, 'acme/e2e-api')
    _shown(panel.locator('dd').last, data['task_id'])
    expect(panel.locator('[role=alert], [data-follow-up-retry]')).to_have_count(0)
    require(panel.evaluate('el => document.documentElement.scrollWidth <= innerWidth && el.scrollWidth <= el.clientWidth'),
            'investigation overflow')


def _prepare(panel, pending):
    _panel(panel, pending)
    expect(panel.locator('a, [data-follow-up-confirm], [data-follow-up-cancel]')).to_have_count(0)
    hint = 'Only a run is created. No agent is dispatched and deployment is not retried.'
    expect(panel.get_by_text(hint, exact=True)).to_be_visible()
    _control(panel, 'start', 'Create investigation run').tap()
    button = _control(panel, 'confirm', 'Confirm run creation')
    expect(panel.locator('a, [data-follow-up-start]')).to_have_count(0)
    expect(panel.get_by_text(hint, exact=True)).to_be_visible()
    _panel(panel, pending)
    return button


def _link(panel, created):
    link = _control(panel, 'open', 'Open investigation run')
    expect(link).to_have_attribute('href', '#/run/' + created['investigation_run_id'])
    expect(panel.locator('button:not([data-follow-up-toggle])')).to_have_count(0)
    _panel(panel, created)
    return link


def _open(page, base, link, token, run, task, expect_unbound):
    url = base + '/api/v1/runs/' + run
    with page.expect_response(url) as opened, page.expect_response(url + '/release') as release:
        expect_unbound(run)
        link.tap()
    missing = _private(page, release.value, token, status=404)
    require(missing.get('code') == 'record_not_found' and same_json(missing.get('details'), dict(http_status=404)),
            'expected no deployment binding for the investigation')
    record = _private(page, opened.value, token)
    created = record.get('created_at')
    timestamp(created)
    expected = dict(id=run, task_id=task, state='Created', state_version=0, rework_count=0,
                    can_control=True, created_at=created, updated_at=created)
    require(same_json(record, expected), 'wrong investigation run or task')
    expect(page).to_have_url(base + '/#/run/' + run)
    head = page.locator('.j-card:has(h1)')
    _shown(head.locator('h1'), 'Investigate failed deployment')
    expect(head.get_by_text('Run ID: ' + run[:8], exact=True)).to_be_visible()
    expect(head.locator('.j-chip:text-is("Created")')).to_be_visible()
    expect(head.locator('.j-chip:text-is("Single agent")')).to_be_visible()
    _shown(head.locator('a[href="#/r/acme~e2e-api"]'), 'acme/e2e-api')
    expect(page.locator('.j-run-body').get_by_text('This run has not been dispatched.', exact=True)).to_be_visible()
    page.locator('.j-run-tabs').get_by_role('button', name='Run details', exact=True).tap()
    _shown(page.locator('#run-info dt:text-is("Worker") + dd'), 'Unassigned')
    _shown(page.locator('#run-info dt:text-is("Review policy") + dd'), 'Manual approval')


def investigate(page, base, pending, confirm, expect_unbound) -> str:
    """Use the signed-in admin page. Only the caller's confirm(button) may submit, once."""
    pending = _pending(pending)
    deployment = pending['deployment_id']
    location = base + '/#/deploys/' + deployment
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url == location
            and page.viewport_size == dict(width=390, height=844), 'unexpected investigation page')
    token = page.evaluate("localStorage.getItem('jewel_token')")
    require(isinstance(token, str) and re.fullmatch('[A-Za-z0-9_-]{43}', token), 'missing admin session')
    detail = base + '/api/v1/deployments/' + deployment
    endpoint = detail + '/follow-up'
    calls = []

    def observe(request):
        if request.method != 'GET' or '/follow-up' in request.url:
            calls.append((request.method, request.url))

    read, write = ('GET', endpoint), ('POST', endpoint)
    page.on('request', observe)
    try:
        panel = _expand(page, location, endpoint, token, pending)
        _prepare(panel, pending)
        _control(panel, 'cancel', 'Cancel').tap()
        button = _prepare(panel, pending)
        expect(page).to_have_url(location)
        require(calls == [read], 'unexpected activity before investigation confirmation')
        # Observe the same response as the guard. Never retry a lost or ambiguous submission.
        with page.expect_response(endpoint) as posted:
            receipt = confirm(button)
        run = receipt.get('investigation_run_id') if isinstance(receipt, dict) else None
        require(isinstance(run, str) and ID.fullmatch(run) and UUID(run).version == 7 and run not in pending.values(),
                'invalid new investigation run ID')
        created = dict(pending, investigation_run_id=run)
        require(same_json(receipt, created) and same_json(_private(page, posted.value, token, 'POST'), created),
                'wrong investigation creation receipt')
        _link(panel, created)
        expect(page).to_have_url(location)
        require(calls == [read, write], 'unexpected investigation retry')
        with page.expect_response(detail) as refreshed:
            require(page.reload().status == 200, 'deployment refresh failed')
        item = _private(page, refreshed.value, token)
        rolled = dict(id=deployment, run_id=pending['run_id'], server_id=pending['server_id'],
                      revision=pending['revision'], rollback_revision=pending['rollback_revision'],
                      transport='relay', state='rolled_back', health='failed', release_phase='finished')
        require(rolled.items() <= item.items() and calls == [read, write], 'wrong refreshed rollback')
        panel = _expand(page, location, endpoint, token, created)
        _open(page, base, _link(panel, created), token, run, pending['task_id'], expect_unbound)
        require(calls == [read, write, read], 'unexpected investigation requests')
        return run
    finally:
        page.remove_listener('request', observe)
