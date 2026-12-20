# SPDX-License-Identifier: GPL-3.0-or-later
"""Read the held PR's successful ordinary check before allowing the demo to merge."""
import json
import os
import sys
import traceback
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from demo_endpoint import verify
from demo_receipts import CHECK_PREVIEW_OK


def open_preview(base, account, snapshot):
    from playwright.sync_api import expect, sync_playwright

    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=os.getenv('JEWEL_E2E_BROWSER_CHANNEL'))
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), service_workers='block')
            page.set_default_timeout(15000)
            job, run = snapshot['job_id'], snapshot['run_id']
            path = f'{base}/api/v1/jobs/{job}/check-preview'
            reads, errors = [], []
            def allow_local(route):
                if route.request.url.startswith(base + '/') and route.request.frame == page.main_frame:
                    return route.continue_()
                errors.append(True)
                route.abort()

            page.route('**/*', allow_local)
            page.on('request', lambda req: reads.append(req.method) if req.url == path else None)
            page.on('pageerror', lambda _: errors.append(True))
            page.goto(base)
            page.locator('[autocomplete=username]').fill(account['username'])
            login = page.locator('[autocomplete=current-password]')
            login.fill(account['password'])
            login.press('Enter')
            page.locator('aside nav').wait_for(state='attached')
            page.goto(base + '/#/pr/' + snapshot['pr_id'])
            page.locator(f'.j-repo-checks a[href="#/run/{run}?job={job}"]').click()
            toggle = page.locator('[data-check-preview-toggle]')
            toggle.wait_for()
            assert not reads
            with page.expect_response(path) as event:
                toggle.click()
            assert event.value.status == 200 and event.value.json() == snapshot
            panel = page.locator('[data-check-preview]')
            expect(panel.locator('code')).to_have_text([snapshot['source_oid'], snapshot['target_oid']])
            expect(panel.locator('iframe')).to_have_attribute('sandbox', '')
            frame = panel.frame_locator('iframe')
            expect(frame.locator('main h1')).to_have_text('Health')
            expect(frame.locator('main p')).to_have_text('Version 1')
            toggle.click()
            expect(panel).to_have_count(0)
            toggle.click()
            expect(frame.locator('main p')).to_have_text('Version 1')
            assert reads == ['GET', 'GET'] and not errors
            print('Chromium: opened the sandbox page from the held PR check before merge OK')
        finally:
            browser.close()


def check(base, pr, run, job, source, target):
    verify()
    assert base == 'http://' + os.environ['JEWEL_HTTP_BIND']
    token = sys.stdin.readline().strip()

    def read(path, actor=token, expected=200):
        req = Request(f'{base}/api/v1/{path}', headers={'Authorization': 'Bearer ' + actor})
        try:
            response = urlopen(req, timeout=10)
        except HTTPError as exc:
            response = exc
        with response:
            assert response.status == expected and response.headers['Cache-Control'] == 'private, no-store'
            assert response.headers.get_content_type() == 'application/json'
            return json.load(response)

    checks = read(f'pull-requests/{pr}/checks?results_only=true')
    assert (checks['pr_id'], checks['source_oid'], checks['target_oid']) == (pr, source, target)
    assert len(checks['items']) == 3 and checks['items'][0]['job_id'] == job
    assert all(c['state'] == 'succeeded' and c['run_id'] == run for c in checks['items'])
    for other in checks['items'][1:]:
        assert 'html' not in read('jobs/' + other['job_id'] + '/check-preview', expected=404)
    path = 'jobs/' + job
    item = read(path)
    assert item['id'] == job and item['run_id'] == run and item['state'] == 'succeeded'
    assert item['trust_level'] == 'presubmit' and item['attempts'] == 1 and source != target
    assert 'html' not in read(path + '/check-preview', os.environ['JEWEL_API_TOKEN'], 403)
    snapshot = read(path + '/check-preview')
    html = '<main><h1>Health</h1><p>Version 1</p></main>'
    assert snapshot == dict(job_id=job, run_id=run, state_version=item['state_version'], attempt=1,
                            pr_id=pr, source_oid=source, target_oid=target, html=html)
    assert type(snapshot['attempt']) is int and type(snapshot['state_version']) is int
    rows = read(path + '/logs')['items']
    assert all(row['job_id'] == job and type(row['attempt']) is int and row['attempt'] == 1 for row in rows)
    output = ''.join(row['content'] for row in rows if row['stream'] == 'stdout')
    assert [line for line in output.splitlines() if line.startswith('JEWEL_PREVIEW_HTML')] == ['JEWEL_PREVIEW_HTML ' + html]
    print(CHECK_PREVIEW_OK, flush=True)
    if os.getenv('JEWEL_E2E_BROWSER') == '1':
        open_preview(base, json.loads(sys.stdin.readline()), snapshot)


if __name__ == '__main__':
    try:
        check(*sys.argv[1:])
    except Exception as error:
        lines = [f.lineno for f in traceback.extract_tb(error.__traceback__) if f.filename == __file__]
        print(f'Check preview failed: {type(error).__name__}, script lines {lines}', file=sys.stderr)
        sys.exit(1)
