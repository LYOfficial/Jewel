# SPDX-License-Identifier: GPL-3.0-or-later
"""Inspect both independent review rounds from the mobile Run page before approval."""
import re

from playwright.sync_api import expect

from demo_worker_release import receipt_json
from demo_worker_verify import ID, require, same_json


def _shown(field, text):
    expect(field).to_be_visible()
    expect(field).to_have_text(text, use_inner_text=True)


def _inspect(item):
    item.scroll_into_view_if_needed()
    expect(item).to_be_in_viewport()


def _read_on_tap(page, button, url):
    # Observe only the read issued by the UI when the reviewer opens this panel.
    with page.expect_response(url) as received:
        button.tap()
    response = received.value
    require(response.request.method == 'GET' and response.status == 200
            and response.headers.get('cache-control') == 'private, no-store', 'unexpected review page response')
    return receipt_json(response.body())


def _round(row, review, number):
    current = number == 2
    verdict = 'Approved' if current else 'Changes requested'
    expect(row).to_have_attribute('data-current', str(current).lower())
    _shown(row.locator('h3'), f'Round {number} · {verdict}')
    _shown(row.locator('.j-chip'), 'Current diff' if current else 'Earlier version')
    expect(row.locator('time')).to_be_visible()
    expect(row.locator('time')).to_have_attribute('datetime', review['submitted_at'])
    confidence = int(review['confidence'] * 100 + 0.5)
    _shown(row.locator('p.j-muted'), f'Review confidence: {confidence}%')

    target, source = review['target_oid'], review['source_oid']
    summary = row.locator('summary')
    _shown(summary.locator('code'), f'{target[:8]} → {source[:8]}')
    expect(row.locator('details[open]')).to_have_count(0)
    summary.tap()
    details = row.locator('details[open] dl')
    _inspect(details)
    expect(details.locator('dt')).to_have_text(['Target branch', 'Source branch'])
    expect(details.locator('dd')).to_have_count(2)
    for index, oid in enumerate((target, source)):
        expect(details.locator('dt').nth(index)).to_be_visible()
        _shown(details.locator('dd').nth(index), oid)


def verify_rounds(page, base, run, reviews) -> None:
    """Leave the signed-in page on Changes with both rounds expanded after refresh."""
    from demo_worker_merge import DOCUMENT, FINDING, TITLE

    first, final = reviews
    pr = final['pull_request_id']
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and ID.fullmatch(run) and ID.fullmatch(pr)
            and first['pull_request_id'] == pr and first['id'] != final['id']
            and first['target_oid'] == final['target_oid'] and first['source_oid'] != final['source_oid']
            and first['edit_revision'] == final['edit_revision'] and first['decision'] == 'request_changes'
            and final['decision'] == 'approve' and same_json(first['findings'], [FINDING]) and final['findings'] == []
            and all(r['reviewer'] == 'jewel[reviewer]' for r in reviews), 'unexpected review pair')
    location = base + '/#/run/' + run
    pull = base + '/api/v1/pull-requests/' + pr
    head = page.locator('.j-card:has(h1)')
    tabs = page.locator('.j-run-tabs')
    changes = tabs.get_by_role('button', name='Changes', exact=True)
    body = page.locator('.j-run-body')
    panel = body.locator('[data-review-rounds]')
    toggle = panel.get_by_role('button', name='Agent review history', exact=True)
    rows = panel.locator('[data-review-round]')

    # The first navigation may be a same-document hash change.
    page.goto(location)
    for refresh in (False, True):
        if refresh:
            require(page.reload().status == 200, 'run refresh failed')
        expect(page).to_have_url(location)
        _shown(head.locator('h1'), TITLE)
        expect(head.get_by_text('Run ID: ' + run[:8], exact=True)).to_be_visible()
        expect(head.locator('.j-chip:text-is("In review")')).to_be_visible()
        _shown(head.locator('a[href="#/r/acme~e2e-api"]'), 'acme/e2e-api')

        tabs.get_by_role('button', name='Run details', exact=True).tap()
        info = page.locator('#run-info')
        for label, value in [('Rework', '1 / 1'), ('Review policy', 'Agent review and human approval'),
                             ('Code commit', final['source_oid']), ('Branches', 'agent/' + run)]:
            _shown(info.locator(f'dt:text-is("{label}") + dd'), value)
        link = info.get_by_role('link', name='View pull request', exact=True)
        expect(link).to_be_visible()
        expect(link).to_have_attribute('href', '#/pr/' + pr)

        diff = _read_on_tap(page, changes, pull + '/diff')
        require(diff['pr_id'] == pr and diff['edit_revision'] == final['edit_revision']
                and diff['source_branch'] == 'agent/' + run and diff['target_branch'] == 'main'
                and diff['source_oid'] == final['source_oid'] and diff['target_oid'] == final['target_oid']
                and 'merge_oid' not in diff and 'merge_method' not in diff
                and same_json(diff['files'], [dict(path=FINDING['file'], start=0, additions=1, deletions=0, binary=False)])
                and diff['patch'].endswith('@@ -0,0 +1 @@\n+' + DOCUMENT), 'run diff does not match the reviewed branch')
        expect(changes).to_have_attribute('aria-pressed', 'true')
        file = body.locator('.j-diff-file')
        expect(file).to_have_count(1)
        _inspect(file)
        _shown(file.locator('h3 bdi'), FINDING['file'])
        _shown(file.locator('h3 .j-chip'), '+1')
        _shown(file.locator('.j-diff-line[data-side=source] code'), '+' + DOCUMENT.rstrip('\n'))
        expect(file.locator('.j-diff-line[data-side=target]')).to_have_count(0)

        expect(toggle).to_have_attribute('aria-expanded', 'false')
        expect(rows).to_have_count(0)
        history = _read_on_tap(page, toggle, pull + '/reviews')
        require(same_json(history, dict(items=reviews)), 'browser review history changed')
        expect(toggle).to_have_attribute('aria-expanded', 'true')
        expect(rows).to_have_count(2)
        expect(panel).not_to_contain_text('"verdict"')
        _round(rows.first, first, 1)
        group = rows.first.locator('.j-finding-group')
        _inspect(group)
        _shown(group.locator('h4'), 'Error · 1')
        _shown(group.locator('code'), f"{FINDING['file']}:+{FINDING['line']}")
        finding = group.locator('.j-finding')
        expect(finding).to_have_attribute('data-severity', FINDING['severity'])
        suggestion = 'Suggestion: ' + FINDING['suggestion']
        _shown(finding, FINDING['message'] + '\n' + suggestion)
        _shown(finding.locator('p'), suggestion)
        _round(rows.last, final, 2)
        expect(rows.last.locator('.j-finding-group, .j-finding')).to_have_count(0)
        for text in (FINDING['message'], FINDING['suggestion']):
            expect(rows.last).not_to_contain_text(text)
        expect(panel.locator('details[open]')).to_have_count(2)
        # Next mounts an empty role=alert in its route announcer's shadow root.
        announcer = page.locator('next-route-announcer #__next-route-announcer__')
        expect(announcer).to_be_empty()
        expect(page.get_by_role('alert').and_(page.locator(':not(#__next-route-announcer__)'))).to_have_count(0)
        expect(page).to_have_url(location)
