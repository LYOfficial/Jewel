# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise locale changes against a disposable Jewel instance and Chromium."""
import json
import runpy
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
messages = {lang: json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
            for lang in ('en', 'zh-TW', 'zh-CN')}


def exercise(page, base, password):
    errors, calls = [], []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.on('request', lambda r: calls.append(r.url) if '/api/v1/' in r.url else None)
    picker = page.locator('select:has(option[value="zh-TW"])')
    page.goto(base)
    page.locator('[autocomplete=current-password]').wait_for()
    picker.select_option('en')
    page.goto(base + '/oauth/github/callback?error=access_denied')
    key = 'authorizationWasCancelledOrExpiredTryAgain'
    expect(page.get_by_text(messages['en'][key], exact=True)).to_be_visible()
    assert page.url == base + '/#/login'
    picker.select_option('zh-TW')
    expect(page.get_by_text(messages['zh-TW'][key], exact=True)).to_be_visible()
    page.locator('[autocomplete=current-password]').fill(password)
    page.get_by_role('button', name=messages['zh-TW']['signIn'], exact=True).click()
    page.locator('aside nav').wait_for(state='attached')

    # Hold a response across the locale change; changing language must not
    # trigger a second operation. The fixture never touches a real proxy.
    pending = []
    host = 'fixture.example'
    route = dict(hostname=host, enabled=True, current=True, active=True, source='none',
                 traffic=dict(requests=317, errors_5xx=1, samples=256, p95_us=2450),
                 upstream_rtt_us=560, probed_at='2026-12-15 11:12:13',
                 server_id='fixture', generation='1', port=8080)
    url = base + '/api/v1/proxy'
    page.route(url, lambda r: r.fulfill(json=dict(enabled=True, targets=[], suffixes=[], acme=False, items=[route],
                                                 global_rps=120, domain_rps=50, hsts_seconds=300)))
    page.route(url + '/' + host, lambda r: pending.append(r))
    page.set_viewport_size(dict(width=375, height=812))
    page.goto(base + '/#/servers/proxy')
    for status in (409, 200):
        action = page.get_by_role('button', name=messages['zh-TW']['disable'], exact=True)
        with page.expect_request(url + '/' + host):
            action.click()
        picker.select_option('en')
        pending.pop().fulfill(status=status, json={})
        for lang in messages:
            picker.select_option(lang)
            m = messages[lang]
            text = (m['actionCompleted'].format(host, m['disable']) if status == 200
                    else m['theDomainIsTakenOrDeploymentStatus'])
            expect(page.get_by_text(text, exact=True)).to_be_visible()
            for key, args in [('routeRequests', (317,)), ('routeFailures', (1,)), ('routeLatency', (2.45, 256)),
                              ('proxyGlobalRate', (120,)), ('proxyDomainRate', (50,)), ('proxyHsts', (300,))]:
                expect(page.get_by_text(m[key].format(*args), exact=True)).to_be_visible()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        picker.select_option('zh-TW')
        expect(action).to_be_enabled()
    assert calls.count(url + '/' + host) == 2 and calls.count(base + '/api/v1/bootstrap') == 1
    assert not errors, errors
    print('Saved locale on OAuth return, in-flight failure, success and no duplicate mutations OK')
    picker.select_option('zh-CN')
    m = messages['zh-CN']
    page.goto(base + '/#/servers')
    page.get_by_role('button', name=m['addServer'], exact=True).click()
    dialog = page.get_by_role('dialog')
    dialog.locator('select:has(option[value="private_key"])').select_option('private_key')
    select = dialog.get_by_label(m['selectPersonalKey'])
    expect(select).to_be_visible()
    dialog.get_by_role('button', name=m['addPersonalKey']).click()
    dialog.get_by_label(m['addPersonalKey'], exact=True).select_option('generate')
    dialog.get_by_label(m['privateKeyTitle']).fill('fixture')
    with page.expect_response(base + '/api/v1/ssh-keys') as response:
        dialog.get_by_role('button', name=m['savePersonalKey']).click()
    key = response.value.json()
    assert response.value.status == 201 and key['public_key'].startswith('ssh-ed25519 ')
    assert set(key) == {'id', 'title', 'fingerprint', 'public_key', 'created_at'}
    expect(select).to_have_value(key['id'])
    assert base + '/api/v1/servers/identity' not in calls
    dialog.get_by_role('button', name=m['close'], exact=True).click()
    page.goto(base + '/#/settings')
    vault = page.locator('section').filter(has_text=m['personalKeyVault']).filter(has_text='fixture')
    expect(vault.get_by_text(key['fingerprint'], exact=True)).to_be_visible()
    page.once('dialog', lambda d: d.accept())
    vault.get_by_role('button', name=m['remove']).click()
    expect(vault).to_have_count(0)
    assert not errors, errors
    print('Immediate private key selector, generation, selection and personal vault removal OK')


def check_legacy_job(page, directory, admin):
    api = fixture['api']
    api('repositories', dict(owner='admin', name='jobs'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='jobs', title='Recovery'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO jobs(id,run_id,workflow_name,job_key,trust_level,state,created_at) "
                   "VALUES('legacy',?,'CI','check','presubmit','running',datetime('now','-2 hours'))", (run,))
    page.set_viewport_size(dict(width=375, height=812))
    page.goto(api.__globals__['base'] + '/#/run/' + run)
    page.reload()
    for lang, m in messages.items():
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_text(m['errors']['job has no commands'], exact=True)).to_be_visible(timeout=12000)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    assert api('jobs/legacy', token=admin)['state'] == 'failed'
    print('Scheduler retired legacy job; mobile recovery diagnostics in all three languages OK')


def check_review(page, directory, admin):
    api = fixture['api']
    base = api.__globals__['base']
    api('repositories', dict(owner='admin', name='review'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='review', title='Review'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    repo = directory / 'repos/admin/review.git'
    work = directory / 'work'
    work.mkdir()

    def git(*args):
        return subprocess.check_output(['git', '-C', str(work), '-c', 'user.name=Test',
                                        '-c', 'user.email=test@localhost', *args], text=True).strip()

    git('init', '-q', '-b', 'main')
    git('commit', '-qm', 'base', '--allow-empty')
    target = git('rev-parse', 'HEAD')
    git('push', '-q', repo, 'main')
    (work / 'change').write_text('visible after merge\n')
    git('add', 'change')
    git('commit', '-qm', 'work')
    source = git('rev-parse', 'HEAD')
    branch = 'agent/' + run
    git('push', '-q', repo, 'HEAD:refs/heads/' + branch)
    usage = dict(input_tokens=3, output_tokens=4)
    transcript = ''.join(json.dumps(dict(kind=k, run_id=run, data=d)) + '\n' for k, d in (
        ('run.started', dict(prompt='test')), ('message', dict(text='done')),
        ('run.finished', dict(steps=1, usage=usage))))
    files = {'transcript.ndjson': transcript, 'tools.ndjson': '', 'plan.md': 'review snapshot',
             'manifest.json': json.dumps(dict(run_id=run, role='coder')), 'usage.json': json.dumps(usage)}

    def snapshot(**kwargs):
        return api(f'runs/{run}/checkpoints', dict(business_commit=source, **kwargs,
                   files=[dict(path=k, content=v) for k, v in files.items()]), admin, 201)['commit_id']

    first = snapshot()
    body = f'Run {run}\n\nCommit: {source}\n\n[Checkpoint](/api/v1/runs/{run}/checkpoints/{first})'
    pr = api('pull-requests', dict(owner='admin', repository='review', title='Review', body=body,
                                  source_branch=branch, target_branch='main'), admin, 201)['id']
    path = 'pull-requests/' + pr
    assert 'publication' not in api(path, token=admin)  # User-supplied Markdown is insufficient.
    # Seed only the scheduler's binding and transition in the disposable DB.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO agent_dispatch(run_id,pr_id,phase) VALUES(?,?,'review')", (run, pr))
        db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (run,))
        db.execute("INSERT INTO run_events(run_id,sequence,state,message) SELECT ?,max(sequence)+1,'PrCreated',? "
                   "FROM run_events WHERE run_id=?", (run, json.dumps(dict(kind='agent.published',
                   pull_request_id=pr, source_oid=source)), run))
    files['plan.md'] = 'newer snapshot'
    second = snapshot(expected_commit=first)
    assert api(path, token=admin)['publication']['checkpoint'] == first != second
    page.goto(base + '/#/pr/' + pr)
    page.reload()
    picker = page.locator('select:has(option[value="zh-TW"])').first
    for lang, m in messages.items():
        picker.select_option(lang)
        expect(page.get_by_role('link', name=m['checkpointLabel'] + ' ' + first[:8])).to_be_visible()
        expect(page.get_by_role('button', name=m['approveAndMerge'])).to_be_enabled()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        assert page.locator('.j-review-actions').evaluate('e => getComputedStyle(e).position === "fixed" && e.getBoundingClientRect().bottom <= innerHeight - 60')
    m = messages['zh-CN']
    page.get_by_role('link', name=m['checkpointLabel'] + ' ' + first[:8]).click()
    for _ in range(2):
        expect(page.get_by_label(m['selectCheckpoint'])).to_have_value(first)
        expect(page.get_by_text('review snapshot', exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if not _:
            page.reload()
    page.go_back()
    page.get_by_role('textbox', name=m['reviews']).fill('approved revision')
    page.get_by_role('button', name=m['approveAndMerge']).click()
    expect(page.get_by_text(m['reviewedChanges'], exact=True)).to_be_visible()
    merged = api(f'runs/{run}', token=admin)
    assert merged['state'] == 'Merged' and not merged['can_control']
    api(f'runs/{run}/takeover', {}, admin, 409)
    api(f'runs/{run}/transition', dict(state='Cancelled'), admin, 409)
    git('--git-dir=' + str(repo), 'update-ref', '-d', 'refs/heads/' + branch)
    page.reload()
    expect(page.locator('pre')).to_contain_text('+visible after merge')
    assert m['olderVersion'].strip() not in page.locator('main').inner_text()
    diff = api(path + '/diff', token=admin)
    assert (diff['source_oid'], diff['target_oid']) == (source, target)
    assert diff['merge_oid'] == git('--git-dir=' + str(repo), 'rev-parse', 'main')
    actor = api('auth/me', token=admin)['identity']['user']['id']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        actions = [json.loads(row[0]) for row in db.execute(
            'SELECT event FROM audit_log WHERE event LIKE ? ORDER BY id', ('%' + pr + '%',))]
        review, merge = [a for a in actions if a.get('event') in ('pull_request.reviewed', 'pull_request.merged')]
        assert review['decision'] == 'approve' and review['actor'] == merge['actor'] == actor
        assert (review['source_oid'], review['target_oid'], merge['merge_oid']) == (source, target, diff['merge_oid'])
        assert 'approved revision' not in json.dumps(actions)
    print('Mobile review, signed-in pinned checkpoint, merge and historical diff after branch deletion OK')


def check_logout(page, admin):
    api = fixture['api']
    base = api.__globals__['base']
    page.goto(base + '/#/settings')
    session = page.evaluate('localStorage.getItem("jewel_token")')
    assert session and session != admin
    with page.expect_response(base + '/api/v1/auth/logout') as response:
        page.get_by_role('button', name=messages['zh-CN']['signOutOfThisBrowser']).click()
    assert response.value.status == 204
    page.locator('[autocomplete=current-password]').wait_for()
    assert page.evaluate('localStorage.getItem("jewel_token")') is None
    api('auth/me', token=session, status=401)
    assert api('auth/me', token=admin)['identity']['is_superadmin']
    print('Sign-out revoked only the current browser session OK')


if __name__ == '__main__':
    with fixture['instance']() as (directory, admin, password), sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page()
            exercise(page, fixture['api'].__globals__['base'], password)
            check_legacy_job(page, directory, admin)
            check_review(page, directory, admin)
            check_logout(page, admin)
        finally:
            browser.close()
