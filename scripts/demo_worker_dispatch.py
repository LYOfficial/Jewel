# SPDX-License-Identifier: GPL-3.0-or-later
"""Review a pinned post-merge grant twice and dispatch the mobile worker demo once."""
import re
from uuid import UUID

from playwright.sync_api import expect

from demo_worker_merge import TITLE
from demo_worker_release import receipt_json
from demo_worker_verify import ID, WORKFLOW, require, same_json


STATES = dict(Queued='Queued', Planning='Planning', Working='Working', PrCreated='Pull request created',
              Reviewing='In review', Rework='Reworking')
GRANT = 'Post-merge access'
POST_MERGE = 'Check the merge commit automatically without blocking deployment'


def _pinned(run, approval):
    require(isinstance(approval, dict) and approval.keys() == {'branch', 'revision', 'path', 'bindings'}
            and isinstance(approval['revision'], str) and re.fullmatch('[0-9a-f]{40}', approval['revision'])
            and approval['revision'] != '0' * 40
            and isinstance(approval['bindings'], list) and len(approval['bindings']) == 1,
            'invalid dispatch approval')
    binding, = approval['bindings']
    require(isinstance(binding, dict) and binding.keys() == {'job', 'env', 'name', 'kind', 'scope', 'revision'}
            and isinstance(binding['scope'], str) and binding['scope'].startswith('repository:'),
            'invalid dispatch binding')
    ids = run, binding['scope'].removeprefix('repository:'), binding['revision']
    require(all(isinstance(i, str) and ID.fullmatch(i) and UUID(i).int for i in ids)
            and len(set(ids)) == 3, 'invalid dispatch identities')
    report = dict(job='report', env='REPORT_KEY', name='REPORT_KEY', kind='secret',
                  scope=binding['scope'], revision=binding['revision'])
    pinned = dict(branch='main', revision=approval['revision'], path=WORKFLOW, bindings=[report])
    require(same_json(approval, pinned), 'wrong dispatch workflow or report binding')
    return pinned


def _request(page, response, url, method, status):
    request = response.request
    require(request.url == response.url == url and request.method == method and request.frame == page.main_frame
            and request.resource_type == 'fetch' and request.redirected_from is None and request.redirected_to is None
            and not response.from_service_worker and response.status == status, 'unexpected dispatch exchange')
    return request


def _read(page, response, url, cache):
    request = _request(page, response, url, 'GET', 200)
    require(request.post_data_buffer is None and response.headers.get('cache-control') == cache
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json',
            'invalid dispatch read')
    return receipt_json(response.body())


def _shown(node, text):
    expect(node).to_be_visible()
    expect(node).to_have_text(text, use_inner_text=True)


def _center(node):
    node.evaluate('el => el.scrollIntoView({block: "center", behavior: "instant"})')
    expect(node).to_be_in_viewport()


def _header(page, location, run):
    expect(page).to_have_url(location)
    expect(page.locator('html')).to_have_attribute('lang', 'en')
    expect(page.locator('aside a[href="#/settings"]')).to_have_attribute('title', 'admin')
    head = page.locator('.j-card:has(h1)')
    _shown(head.locator('h1'), TITLE)
    expect(head.get_by_text('Run ID: ' + run[:8], exact=True)).to_be_visible()
    _shown(head.locator('a[href="#/r/acme~e2e-api"]'), 'acme/e2e-api')
    expect(head.locator('.j-chip:text-is("Single agent")')).to_be_visible()
    return head


def _authorize(panel, button, pinned):
    choice = panel.get_by_role('combobox', name=GRANT, exact=True)
    authorize = panel.get_by_role('checkbox', name='Authorize these versions for this run only', exact=True)
    expect(choice).to_be_visible()
    expect(choice).to_have_value('')
    expect(choice.locator('option')).to_have_text(['No secrets or variables (default)', WORKFLOW])
    expect(authorize).to_have_count(0)
    choice.select_option(WORKFLOW)
    expect(choice).to_have_value(WORKFLOW)
    _shown(panel.locator(':scope > code'), 'main · ' + pinned['revision'])
    row = panel.get_by_role('list', name='Workflow secrets and variables', exact=True).get_by_role('listitem')
    expect(row).to_have_count(1)
    _center(row)
    _shown(row.locator(':scope > code'), 'report · REPORT_KEY ← REPORT_KEY')
    revision = pinned['bindings'][0]['revision']
    _shown(row.locator('span'), 'Secret · Repository · ' + revision[-12:])
    expect(row.locator('span code')).to_have_attribute('title', revision)
    expect(panel.get_by_role('alert')).to_have_count(0)
    expect(authorize).to_be_visible()
    expect(authorize).not_to_be_checked()
    expect(button).to_be_disabled()
    _center(authorize)
    authorize.check()
    expect(authorize).to_be_checked()
    expect(button).to_be_enabled()


def _dispatched(head, button):
    # SSE and the detail refresh can skip intermediate states. A paused scheduler stays queued.
    expect(button).to_have_count(0, timeout=15000)
    state = head.locator('.j-chip').first
    expect(state).to_have_text(re.compile(r'^\s*(?:' + '|'.join(STATES.values()) + r')\s*$'), timeout=15000)
    expect(state).to_be_visible()
    expect(head.locator('.j-run-actions input[type=checkbox]')).to_have_count(0)


def _reload(page, endpoint, run):
    # Only accept a read started by the new document, even if an old SSE refresh is in flight.
    navigated = False

    def committed(frame):
        nonlocal navigated
        if frame == page.main_frame:
            navigated = True

    page.on('framenavigated', committed)
    try:
        with page.expect_request(lambda r: navigated and r.url == endpoint) as refreshed:
            require(page.reload().status == 200, 'dispatched run reload failed')
        response = refreshed.value.response()
        require(response is not None, 'missing dispatched run readback')
        detail = _read(page, response, endpoint, 'private, no-store')
        require(isinstance(detail, dict) and detail.get('id') == run and detail.get('state') in STATES
                and type(detail.get('state_version')) is int and detail['state_version'] > 0,
                'wrong dispatched run after reload')
    finally:
        page.remove_listener('framenavigated', committed)


def dispatch(page, base, run, approval, confirm) -> bool:
    """Submit only via confirm(button), which returns the original Playwright Response."""
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base)
            and page.viewport_size == dict(width=390, height=844), 'unexpected mobile dispatch context')
    pinned = _pinned(run, approval)
    expected = dict(branch='main', revision=pinned['revision'], items=[dict(path=WORKFLOW, bindings=pinned['bindings'])])
    location = base + '/#/run/' + run
    endpoint = base + '/api/v1/runs/' + run
    preview, submit = endpoint + '/workflow-grant', endpoint + '/dispatch'
    calls = []

    def observe(request):
        if request.method != 'GET' or '/workflow-grant' in request.url or '/dispatch' in request.url:
            calls.append(request)

    page.on('request', observe)
    try:
        head = _header(page, location, run)
        expect(head.locator('.j-chip:text-is("Created")')).to_be_visible()
        bound = re.compile(r'^Deploy after merge and superadmin approval to: .+')
        expect(head.get_by_role('status').filter(has_text=bound)).to_be_visible()
        expect(page.locator('.j-run-body').get_by_text('This run has not been dispatched.', exact=True)).to_be_visible()
        actions = head.locator('.j-run-actions')
        button = page.get_by_role('button', name='Dispatch agent', exact=True)
        toggle = actions.get_by_role('checkbox', name=POST_MERGE, exact=True)
        expect(button).to_be_visible()
        expect(button).to_be_enabled()
        expect(toggle).not_to_be_checked()
        expect(actions.locator('input:checked')).to_have_count(0)
        panel = head.get_by_role('region', name=GRANT, exact=True)
        expect(panel).to_have_count(0)
        previews = []
        for refresh in (False, True):
            with page.expect_response(preview) as received:
                if refresh:
                    reload_grant = panel.get_by_role('button', name='Refresh', exact=True)
                    _center(reload_grant)
                    reload_grant.tap()
                else:
                    _center(toggle)
                    toggle.check()
            response = received.value
            require(same_json(_read(page, response, preview, 'no-store'), expected), 'wrong workflow grant preview')
            previews.append(response.request)
            require(calls == previews, 'unexpected request during grant review')
            expect(toggle).to_be_checked()
            _authorize(panel, button, pinned)

        expect(actions.locator('input:checked')).to_have_count(1)
        expect(toggle).to_be_checked()
        _center(button)
        box = button.bounding_box()
        require(box and min(box['width'], box['height']) >= 44
                and page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'invalid mobile dispatch layout')
        expect(page).to_have_url(location)
        require(calls == previews, 'unexpected write or grant before dispatch')
        with page.expect_response(submit) as posted:
            receipt = confirm(button)
        require(receipt is posted.value, 'dispatch receipt differs from the observed response')
        request = _request(page, posted.value, submit, 'POST', 202)
        body = dict(auto_checks=False, post_merge_checks=True, workflow_grant=pinned)
        require(request.header_value('content-type') == 'application/json' and request.post_data_buffer
                and same_json(receipt_json(request.post_data_buffer), body) and receipt.body() == b'',
                'wrong dispatch payload or nonempty receipt')
        _dispatched(head, button)
        expect(page).to_have_url(location)
        require(calls == [*previews, request], 'unexpected activity after dispatch')

        _reload(page, endpoint, run)
        _dispatched(_header(page, location, run), button)
        require(calls == [*previews, request], 'repeated dispatch or grant on reload')
        return True
    finally:
        page.remove_listener('request', observe)
