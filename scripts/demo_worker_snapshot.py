# SPDX-License-Identifier: GPL-3.0-or-later
"""Follow the held PR's check on mobile and inspect its isolated snapshot twice."""
import re

from playwright.sync_api import expect

from demo_worker_release import receipt_json
from demo_worker_verify import ID, REWORK, require, same_json


def _read(page, response, authorization):
    request = response.request
    require(request.frame == page.main_frame and request.method == 'GET' and request.post_data_buffer is None
            and request.redirected_from is None and request.headers.get('authorization') == authorization
            and response.status == 200 and response.headers.get('cache-control') == 'private, no-store'
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json',
            'invalid mobile check response')
    return receipt_json(response.body())


def _check_link(page, base, preview, authorization):
    pr, run, job = preview['pr_id'], preview['run_id'], preview['job_id']
    source, target = preview['source_oid'], preview['target_oid']
    location = f'{base}/#/pr/{pr}'
    with page.expect_response(f'{base}/api/v1/pull-requests/{pr}/checks') as received:
        if page.url == location:
            page.reload()
        else:
            page.goto(location)
    checks = _read(page, received.value, authorization)
    result, = checks['items']
    finished = result['finished_at']
    expected = dict(job_id=job, run_id=run, path=REWORK, instance='rework', state='succeeded', attempts=1,
                    finished_at=finished)
    require(checks['pr_id'] == pr and checks['source_oid'] == source and checks['target_oid'] == target
            and checks['dispatch'] == 'available' and checks['discovery_pending'] is False
            and isinstance(finished, str) and finished and same_json(checks['items'], [expected]),
            'wrong mobile PR check')
    expect(page).to_have_url(location)
    checks_panel = page.locator('.j-repo-checks')
    expect(checks_panel).to_contain_text(f'Checks use source {source[:8]} and workflows from target {target[:8]}.')
    link = checks_panel.locator('a')
    expect(link).to_have_count(1)
    expect(link).to_have_attribute('href', f'#/run/{run}?job={job}')
    expect(link).to_have_attribute('title', 'rework')
    expect(link.get_by_text('rework', exact=True)).to_be_visible()
    expect(link.locator('.j-chip')).to_have_text('Succeeded')
    expect(link.locator('xpath=ancestor::ul[1]/preceding-sibling::h3')).to_have_text(REWORK)
    return link, finished


def _versions(container, preview):
    for label, oid in [('Source branch', preview['source_oid']), ('Target branch', preview['target_oid'])]:
        line = container.locator('p').filter(has_text=label)
        expect(line).to_have_text(f'{label} {oid}')
        expect(line.locator('code')).to_be_visible()
        expect(line.locator('code')).to_have_text(oid)


def _job_toggle(page, history, preview, finished):
    job, = history['items']
    expected = dict(id=preview['job_id'], run_id=preview['run_id'], check_pr_id=preview['pr_id'],
                    check_source_oid=preview['source_oid'], check_target_oid=preview['target_oid'],
                    workflow_name=REWORK, trust_level='presubmit', state='succeeded', finished_at=finished,
                    attempts=preview['attempt'], state_version=preview['state_version'])
    batch, _, instance = job['job_key'].partition(':')
    require(same_json(history['counts'], {'presubmit': 1}) and ID.fullmatch(batch) and instance == 'rework'
            and all(history[key] is False for key in ('newer', 'older', 'missing', 'queued'))
            and same_json({key: job[key] for key in expected}, expected), 'wrong focused presubmit job')
    button = page.locator('button[aria-expanded]:has(b[title])')
    expect(button).to_have_count(1)
    expect(button).to_have_attribute('aria-expanded', 'true')
    expect(button.locator('b')).to_have_attribute('title', job['job_key'])
    expect(button.locator('b')).to_have_text('rework')
    expect(button.locator('small')).to_contain_text(REWORK)
    expect(button.locator('.j-chip')).to_have_text('Succeeded')
    row = button.locator('xpath=..')
    backlink = row.locator(f'a[href="#/pr/{preview["pr_id"]}"]')
    expect(backlink).to_be_visible()
    _versions(backlink.locator('xpath=..'), preview)
    toggle = row.locator('[data-check-preview-toggle]')
    expect(toggle).to_have_accessible_name('App preview from this check')
    expect(toggle).to_have_attribute('aria-expanded', 'false')
    expect(page.locator('[data-check-preview], iframe')).to_have_count(0)
    return toggle


def _rendered(page, toggle, preview):
    panel = page.locator('[data-check-preview]')
    expect(toggle).to_have_attribute('aria-expanded', 'true')
    expect(panel).to_be_visible()
    expect(panel).to_have_attribute('id', toggle.get_attribute('aria-controls'))
    expect(panel).to_have_attribute('aria-busy', 'false')
    expect(panel.locator('strong')).to_have_text('Attempt #1')
    _versions(panel, preview)
    iframe = panel.locator('iframe')
    expect(iframe).to_be_visible()
    expect(page.locator('iframe')).to_have_count(1)
    expect(iframe).to_have_attribute('title', 'HTML preview')
    expect(iframe).to_have_attribute('referrerpolicy', 'no-referrer')
    expect(iframe).to_have_attribute('sandbox', '')
    require(iframe.get_attribute('src') is None, 'external snapshot source')
    iframe.scroll_into_view_if_needed()
    frame = panel.frame_locator('iframe[srcdoc]')
    for tag, value in [('h1', 'Health'), ('p', 'GET /healthz returns JSON.'), ('code', preview['source_oid'])]:
        node = frame.locator('main > ' + tag)
        expect(node).to_be_visible()
        expect(node).to_have_text(value)
    require(frame.locator('body').evaluate('''(body, html) => document.URL === 'about:srcdoc'
        && self.origin === 'null' && body.innerHTML === html && !document.querySelector('script,link,base,iframe')
        && document.documentElement.scrollWidth <= innerWidth''', preview['html']), 'invalid isolated snapshot')
    policy = frame.locator('head meta[http-equiv="Content-Security-Policy" i]').get_attribute('content')
    rules = [rule.strip() for rule in policy.split(';') if rule.strip()]
    denied = ('default-src', 'script-src', 'form-action', 'frame-src', 'base-uri', 'object-src')
    expected = [f"{name} 'none'" for name in denied] + ["style-src 'unsafe-inline'"]
    require(sorted(rules) == sorted(expected), 'unexpected snapshot policy')


def verify_snapshot(page, base, preview):
    """Use the caller's signed-in page; raise on missing evidence and leave the second snapshot open."""
    pr, run, job = preview['pr_id'], preview['run_id'], preview['job_id']
    source, target = preview['source_oid'], preview['target_oid']
    html = f'<main><h1>Health</h1><p>GET /healthz returns JSON.</p><code>{source}</code></main>'
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url.startswith(base + '/')
            and len({pr, run, job}) == 3 and all(ID.fullmatch(i) for i in (pr, run, job)) and source != target
            and all(re.fullmatch('[0-9a-f]{40}', oid) for oid in (source, target))
            and same_json(preview, dict(pr_id=pr, run_id=run, job_id=job, source_oid=source, target_oid=target,
                                        state_version=2, attempt=1, html=html)), 'invalid presubmit reference')
    token = page.evaluate("localStorage.getItem('jewel_token')")
    require(isinstance(token, str) and re.fullmatch('[A-Za-z0-9_-]{43}', token), 'missing mobile session')
    authorization = 'Bearer ' + token
    location = f'{base}/#/run/{run}?job={job}'
    history_url = f'{base}/api/v1/runs/{run}/jobs?limit=25&focus={job}'
    endpoint = f'{base}/api/v1/jobs/{job}/check-preview'
    reads = []

    def observe(request):
        if '/api/' in request.url and '/check-preview' in request.url:
            reads.append(request.url)

    page.on('request', observe)
    try:
        link, finished = _check_link(page, base, preview, authorization)
        original = None
        for refresh in (False, True):
            with page.expect_response(lambda response: response.url == history_url) as received:
                if refresh:
                    require(page.reload().status == 200, 'mobile job refresh failed')
                else:
                    link.tap()
            history = _read(page, received.value, authorization)
            if refresh:
                require(same_json(history, original), 'mobile job changed on reload')
            else:
                original = history
            expect(page).to_have_url(location)
            toggle = _job_toggle(page, history, preview, finished)
            require(not reads, 'unexpected automatic snapshot request')
            with page.expect_response(endpoint) as snapshot:
                toggle.tap()
            require(same_json(_read(page, snapshot.value, authorization), preview), 'mobile snapshot changed')
            _rendered(page, toggle, preview)
            expect(page).to_have_url(location)
            require(reads == [endpoint], 'unexpected snapshot request count')
            reads.clear()
    finally:
        page.remove_listener('request', observe)
