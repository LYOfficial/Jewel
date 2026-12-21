# SPDX-License-Identifier: GPL-3.0-or-later
"""Review the first worker run's deployment twice and bind it once on mobile."""
from copy import deepcopy
import re
from uuid import UUID

from playwright.sync_api import expect

from demo_worker_dispatch import _center, _header, _shown
from demo_worker_release import CHUNK, DIGEST, receipt_json, timestamp
from demo_worker_verify import ID, require, same_json


TARGET = 'deploy-b · west'
MISSING = dict(code='record_not_found', details=dict(http_status=404),
               message='record not found', error='record not found')


def _pins(run, preview, bound):
    server = bound['server_id']
    revision = preview['expected']['revision']
    size = preview['archive_bytes']
    require(all(isinstance(i, str) and ID.fullmatch(i) and UUID(i).int for i in (run, server)) and run != server
            and re.fullmatch('[0-9a-f]{40}', revision) and revision != '0' * 40
            and type(size) is int and 0 < size <= CHUNK, 'invalid deployment pins')
    pin = dict(server_id=server, branch='main', revision=revision, config_digest=DIGEST)
    plan = dict(expected=pin, transport='relay', strategy='script', require_approval=True, steps=1,
                rollback_steps=1, timeout_seconds=30, archive_bytes=size, estimate=deepcopy(preview['estimate']))
    binding = dict(run_id=run, server_id=server, config_digest=DIGEST, transport='relay', phase='bound',
                   require_approval=True, deployment_id=None, follow_up_task_id=None)
    require(same_json(preview, plan) and same_json(bound, binding), 'unexpected deployment plan or binding')
    return plan, binding


def _private(page, response, token, url, *, status=200, body=None):
    request = response.request
    require(request.url == response.url == url and request.frame == page.main_frame
            and request.resource_type == 'fetch' and request.redirected_from is None and request.redirected_to is None
            and request.headers.get('authorization') == 'Bearer ' + token and not response.from_service_worker
            and response.status == status and response.headers.get('cache-control') == 'private, no-store'
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json',
            'invalid private deployment response')
    if body is None:
        require(request.method == 'GET' and request.post_data_buffer is None, 'invalid deployment read')
    else:
        require(request.method == 'POST' and request.headers.get('content-type') == 'application/json'
                and request.post_data_buffer and same_json(receipt_json(request.post_data_buffer), body),
                'invalid deployment submission')
    return receipt_json(response.body())


def _open(page, location, endpoint, token, binding, original=None):
    # The run page also polls every ten seconds. Ignore reads from the previous document on reload.
    navigated = original is None  # Opening the hash from home stays in the same document.

    def committed(frame):
        nonlocal navigated
        if frame == page.main_frame:
            navigated = True

    page.on('framenavigated', committed)
    try:
        with (page.expect_request(lambda r: navigated and r.url == endpoint) as detail,
              page.expect_request(lambda r: navigated and r.url == endpoint + '/release') as release):
            if original is None:
                page.goto(location)
            else:
                require(page.reload().status == 200, 'deployment reload failed')
    finally:
        page.remove_listener('framenavigated', committed)
    row = _private(page, detail.value.response(), token, endpoint)
    created, task = row['created_at'], row['task_id']
    timestamp(created)
    expected = dict(id=binding['run_id'], task_id=task, state='Created', state_version=0, rework_count=0,
                    created_at=created, updated_at=created, can_control=True)
    require(ID.fullmatch(task) and task not in (binding['run_id'], binding['server_id']) and same_json(row, expected)
            and (original is None or same_json(row, original)), 'unexpected run before dispatch')
    result = _private(page, release.value.response(), token, endpoint + '/release', status=404 if original is None else 200)
    require(same_json(result, MISSING if original is None else binding), 'unexpected deployment readback')
    return row, release.value


def _created(page, location, run):
    head = _header(page, location, run)
    expect(head.locator('.j-chip:text-is("Created")')).to_be_visible()
    expect(head.get_by_role('button', name='Dispatch agent', exact=True)).to_be_visible()
    expect(head.locator('.j-run-actions input:checked')).to_have_count(0)
    expect(page.locator('.j-run-body').get_by_text('This run has not been dispatched.', exact=True)).to_be_visible()
    return head


def _review(head, choice, plan):
    pin = plan['expected']
    expect(choice).to_have_value(pin['server_id'])
    expect(choice.locator('option:checked')).to_have_text(TARGET)
    transport = head.get_by_role('combobox', name='Transfer method', exact=True)
    expect(transport).to_be_visible()
    expect(transport).to_have_value('relay')
    expect(transport.locator('option:checked')).to_have_text('Chunked SSH relay')
    panel = head.get_by_role('region', name='Deployment preview', exact=True)
    _center(panel)
    _shown(panel.locator('h4'), 'Deployment preview · Custom script')
    _shown(panel.locator('code'), 'main · ' + pin['revision'][:12])
    expect(panel.locator('code')).to_have_attribute('title', pin['revision'])
    estimate = plan['estimate']
    cost = ('No speed sample available. Probe the server and refresh for an estimate.' if estimate is None else
            f"Estimated transfer without cache: {estimate['wire_bytes']:,} bytes in {estimate['estimate_ms']:,} ms")
    for text in ('Deploy: 1 steps (30 s including verification) · Rollback: 1 steps',
                 f"SSH archive for the current default branch: {plan['archive_bytes']:,} bytes. Recalculated after merge.",
                 cost, 'The repository requires approval. This cannot be disabled.'):
        expect(panel.get_by_text(text, exact=True)).to_be_visible()
    approval = head.get_by_role('checkbox', name='Require superadmin approval after merge', exact=True)
    expect(approval).to_be_visible()
    expect(approval).to_be_checked()
    expect(approval).to_be_disabled()
    expect(head.get_by_role('alert')).to_have_count(0)


def _bound(head, choice, button):
    label = 'Deploy after merge and superadmin approval to: ' + TARGET
    _shown(head.get_by_role('status').filter(has_text=label), label)
    expect(choice).to_have_count(0)
    expect(button).to_have_count(0)
    expect(head.get_by_role('region', name='Deployment preview', exact=True)).to_have_count(0)
    expect(head.get_by_role('alert')).to_have_count(0)


def bind_target(page, base, run, preview, bound, confirm) -> dict:
    """Use the signed-in admin page; return confirm(button)'s original JSON after a fresh readback."""
    calls = []

    def observe(request):
        if request.method != 'GET' or '/release' in request.url:
            calls.append(request)

    stage = 'validate the mobile deployment session'
    try:
        require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url == base + '/'
                and page.viewport_size == dict(width=390, height=844), 'unexpected mobile deployment context')
        plan, binding = _pins(run, preview, bound)
        server = binding['server_id']
        location = base + '/#/run/' + run
        endpoint = base + '/api/v1/runs/' + run
        release = endpoint + '/release'
        token = page.evaluate("localStorage.getItem('jewel_token')")
        require(isinstance(token, str) and re.fullmatch('[A-Za-z0-9_-]{43}', token), 'missing admin session')
        expect(page.locator('html')).to_have_attribute('lang', 'en')
        expect(page.locator('aside a[href="#/settings"]')).to_have_attribute('title', 'admin')
        page.on('request', observe)
        try:
            stage = 'open the unbound Created run'
            original, first = _open(page, location, endpoint, token, binding)
            head = _created(page, location, run)
            choice = head.get_by_role('combobox', name='Select a deployment target after merge', exact=True)
            button = head.get_by_role('button', name='Bind deployment target', exact=True)
            refresh = head.get_by_role('button', name='Refresh deployment preview', exact=True)
            expect(choice).to_have_value('')
            expect(choice).to_be_visible()
            option = choice.locator('option').filter(has_text=re.compile('^' + re.escape(TARGET) + '$'))
            expect(option).to_have_attribute('value', server)
            expect(option).to_be_enabled()
            expect(button).to_have_count(0)
            expected = [first]
            for control in (choice, refresh):
                stage = 'select the deployment target' if control is choice else 'refresh the deployment preview'
                expect(control).to_be_enabled()
                _center(control)
                require(calls == expected, 'unexpected request before preview')
                with page.expect_response(release + '/preview', timeout=35000) as received:
                    if control is choice:
                        choice.select_option(value=server)
                    else:
                        refresh.tap()
                data = _private(page, received.value, token, release + '/preview',
                                body=dict(server_id=server, transport='relay'))
                require(same_json(data, preview) and same_json(data, plan), 'different deployment preview')
                expected.append(received.value.request)
                _review(head, choice, plan)
                expect(button).to_be_enabled()
                require(calls == expected, 'unexpected activity during deployment preview')

            stage = 'confirm the reviewed deployment once'
            _created(page, location, run)
            _center(button)
            box = button.bounding_box()
            require(box and min(box['width'], box['height']) >= 44
                    and page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                    and calls == expected, 'invalid mobile binding confirmation')
            with page.expect_response(release, timeout=35000) as posted:
                receipt = confirm(button)
            body = dict(server_id=server, expected=plan['expected'], require_approval=True)
            record = _private(page, posted.value, token, release, body=body)
            require(isinstance(receipt, dict) and same_json(receipt, bound) and same_json(receipt, binding)
                    and same_json(record, binding),
                    'unexpected deployment binding receipt')
            expected.append(posted.value.request)
            _bound(_created(page, location, run), choice, button)
            require(calls == expected, 'unexpected activity after binding')

            stage = 'reload the binding and verify the undispatched run'
            _, last = _open(page, location, endpoint, token, binding, original)
            _bound(_created(page, location, run), choice, button)
            require(calls == [*expected, last], 'unexpected activity on reload')
            return receipt
        finally:
            page.remove_listener('request', observe)
    except Exception:
        # Playwright failures can include actual DOM text, request data or identifiers.
        raise RuntimeError('Worker binding: ' + stage) from None
