# SPDX-License-Identifier: GPL-3.0-or-later
"""Inspect the rework as a mobile team member and verify one guarded signature."""
import re

from playwright.sync_api import expect

from demo_worker_merge import DOCUMENT, TITLE
from demo_worker_release import receipt_json
from demo_worker_verify import ID, require, same_json


def _pending(diff):
    source, target = diff['source_oid'], diff['target_oid']
    edit, policy = diff['edit_revision'], diff['policy_revision']
    rule = dict(pattern='health.md', username='acme/reviewers', platform=True, approved=False)
    file = dict(path='health.md', start=0, additions=1, deletions=0, binary=False)
    require(ID.fullmatch(diff['pr_id']) and source != target
            and all(re.fullmatch('[0-9a-f]{40}', oid) for oid in (source, target))
            and diff['source_branch'].startswith('agent/') and ID.fullmatch(diff['source_branch'].removeprefix('agent/'))
            and diff['target_branch'] == 'main' and type(edit) is int and edit >= 0
            and type(policy) is int and policy > 0 and re.fullmatch('[0-9a-f]{64}', diff['assignment_revision'])
            and same_json(diff['items'], [rule]) and same_json(diff['files'], [file])
            and re.fullmatch(r'diff --git a/health\.md b/health\.md\nnew file mode 100644\n'
                             r'(?:index 0{7,40}\.\.[0-9a-f]{7,40}\n)?--- /dev/null\n\+\+\+ b/health\.md\n'
                             r'@@ -0,0 \+1 @@\n\+' + re.escape(DOCUMENT), diff['patch']),
            'wrong pending team approval')


def _read(page, response, token, expected):
    request = response.request
    require(request.frame == page.main_frame and request.method == 'GET' and request.post_data_buffer is None
            and request.redirected_from is None and request.headers.get('authorization') == 'Bearer ' + token
            and response.status == 200 and response.headers.get('cache-control') == 'private, no-store'
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json',
            'invalid team approval response')
    diff = receipt_json(response.body())
    require(same_json(diff, expected), 'team approval changed')
    return diff


def _shown(node, value):
    expect(node).to_be_visible()
    expect(node).to_have_text(value, use_inner_text=True)


def _file(view):
    changes = view.locator('section.j-card:has(.j-diff)')
    _shown(changes.locator('.j-card-head h2'), 'Changed files')
    _shown(changes.locator('.j-card-head > span'), '1')
    file = changes.locator('.j-diff-file')
    expect(file).to_have_count(1)
    file.scroll_into_view_if_needed()
    expect(file).to_be_in_viewport()
    _shown(file.locator('h3 bdi'), 'health.md')
    _shown(file.locator('h3 .j-chip'), '+1')
    expect(file.locator('.j-diff-line')).to_have_count(3)
    expect(file.locator('.j-diff-line[data-side=meta] code')).to_have_text(
        ['New file · mode 100644', '@@ -0,0 +1 @@'], use_inner_text=True)
    line = file.locator('.j-diff-line[data-side=source]')
    expect(line.locator('.j-gutter span')).to_have_text(['', '1'])
    code = line.locator('code')
    _shown(code, '+' + DOCUMENT.rstrip('\n'))
    require(code.text_content() == '+' + DOCUMENT.rstrip('\n'), 'wrong mobile diff text')


def _inspect(page, location, diff):
    expect(page).to_have_url(location)
    expect(page.locator('aside a[href="#/settings"]')).to_have_attribute('title', 'signer')
    view = page.locator('#view')
    _shown(view.locator('h1'), 'Team approval #' + diff['pr_id'][:8])
    branches = view.locator('div.j-card > div:has(bdi)')
    expect(branches).to_have_count(2)
    for index, side in enumerate(('source', 'target')):
        row = branches.nth(index)
        _shown(row.locator('p'), side.title() + ' branch')
        _shown(row.locator('bdi'), diff[side + '_branch'])
        _shown(row.locator('code'), diff[side + '_oid'])

    rules = view.locator('section.j-card:has(ul)')
    _shown(rules.locator('.j-card-head h2'), 'Path approvals')
    _shown(rules.locator('.j-card-head > span'), f'Active rules · Revision {diff["policy_revision"]}')
    row = rules.locator('li')
    expect(row).to_have_count(1)
    signed = diff['items'][0]['approved']
    status = 'Approved' if signed else 'Pending'
    _shown(row.locator(':scope > span'), status)
    _shown(row.locator('code bdi'), 'health.md')
    _shown(row.locator('div'), 'Platform rule · One team member can sign')
    signer = 'Signed by @signer'
    if signed:
        _shown(row.locator('p'), signer)
    else:
        expect(row.locator('p')).to_have_count(0)
    _shown(row, f'{status} @acme/reviewers · health.md\nPlatform rule · One team member can sign'
           + ('\n' + signer if signed else ''))
    _file(view)

    # Only refresh and (before confirmation) the team signature belong in this view.
    label = 'Sign listed team rules'
    expect(view.locator('button')).to_have_text(['Refresh diff'] if signed else ['Refresh diff', label])
    expect(view.locator('a, form, textarea, input, select, [role=button], [role=link]')).to_have_count(0)
    expect(page.locator('.j-review-actions, .j-repo-checks, a[href^="#/pr/"], a[href^="#/admin"]')).to_have_count(0)
    expect(page.get_by_text(TITLE, exact=True)).to_have_count(0)
    expect(page.locator('next-route-announcer #__next-route-announcer__')).to_be_empty()
    expect(page.locator('[role=alert]:not(#__next-route-announcer__)')).to_have_count(0)
    require(page.evaluate('document.documentElement.scrollWidth <= innerWidth'), 'team approval overflow')
    button = rules.get_by_role('button', name=label, exact=True)
    if signed:
        expect(page.get_by_role('button', name=label, exact=True)).to_have_count(0)
    else:
        button.scroll_into_view_if_needed()
        expect(button).to_be_visible()
        expect(button).to_be_enabled()
        require(button.bounding_box()['height'] >= 44, 'small team signature target')
    expect(page).to_have_url(location)
    return button


def sign(page, base, pending, confirm) -> None:
    """Use the caller's member session. Only confirm may tap or authorize a write."""
    _pending(pending)
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url in (base + '/', base + '/#/'),
            'unexpected member home')
    token = page.evaluate("localStorage.getItem('jewel_token')")
    require(isinstance(token, str) and re.fullmatch('[A-Za-z0-9_-]{43}', token), 'missing member session')
    location = f'{base}/#/team-approval/{pending["pr_id"]}'
    endpoint = f'{base}/api/v1/pull-requests/{pending["pr_id"]}/team-approval'
    reads = []

    def observe(request):
        if request.method == 'GET' and '/api/v1/pull-requests/' in request.url:
            reads.append(request.url)

    page.on('request', observe)
    try:
        with page.expect_response(endpoint) as received:
            page.goto(location)
        before = _read(page, received.value, token, pending)
        button = _inspect(page, location, before)
        require(reads == [endpoint], 'unexpected PR read before signature')
        rule, = before['items']
        signed = dict(before, items=[dict(rule, approved=True, signed_by='signer')])
        receipt = confirm(button)
        require(isinstance(receipt, dict) and same_json(receipt, signed), 'wrong team signature receipt')
        _inspect(page, location, signed)
        require(reads == [endpoint], 'unexpected PR read after signature')
        with page.expect_response(endpoint) as refreshed:
            require(page.reload().status == 200, 'team approval refresh failed')
        _read(page, refreshed.value, token, signed)
        _inspect(page, location, signed)
        require(reads == [endpoint, endpoint], 'unexpected refreshed team approval reads')
    finally:
        page.remove_listener('request', observe)
