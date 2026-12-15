# SPDX-License-Identifier: GPL-3.0-or-later
"""Server grants, personal repository boundaries and first sign-in on a disposable instance."""
import json
import runpy
import secrets
import sqlite3
import subprocess
from contextlib import closing
from pathlib import Path
from urllib.request import Request, urlopen

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
m = json.loads((ROOT / 'web/src/i18n/zh-CN.json').read_text(encoding='utf8'))


def check_takeover(directory, base, admin_page, member, path, admin, user, static, audit_user, alice):
    lease = path + '/takeover'
    url = base + '/#/run/' + path.split('/')[1]
    page = admin_page.context.new_page()
    for actor in (admin, static):
        api(lease, dict(holder='alice'), actor, 403)
    member.goto(url)
    with member.expect_response(lambda r: r.url == base + '/api/v1/' + lease and r.request.method == 'POST') as created:
        member.get_by_role('button', name=m['takeOver'], exact=True).click()
    first = created.value.json()['takeover']
    assert created.value.status == 201 and first['holder'] == 'alice'
    assert not api(path, token=user)['can_resume']
    expect(member.get_by_role('button', name=m['returnWorkspace'])).to_be_visible()
    expect(member.get_by_role('button', name=m['releaseTakeover'])).to_have_count(0)
    old = dict(takeover_id=first['id'])
    api(lease, {}, admin, 409)
    api(lease + '/return', old, admin, 409)
    api(lease + '/return', old, static, 403)
    api(lease + '/release', dict(old, reason='member'), user, 403)
    api(lease + '/release', dict(old, reason=' '), admin, 400)
    page.goto(url)
    release = page.get_by_role('button', name=m['releaseTakeover'])
    expect(release).to_be_visible()
    expect(page.get_by_role('button', name=m['returnWorkspace'])).to_have_count(0)
    page.once('dialog', lambda dialog: dialog.dismiss())
    release.click()
    assert api(lease, token=user)['takeover']['status'] == 'active'
    reason = '等待确认修改内容'
    page.once('dialog', lambda dialog: dialog.accept(reason))
    release.click()
    expect(page.get_by_text(reason, exact=False).first).to_be_visible()
    expect(page.get_by_text(m['stillPaused'], exact=False)).to_be_visible()
    assert api(path, token=user)['state'] == 'Paused'
    assert api(path, token=user)['can_resume']
    picker = page.locator('select:has(option[value="zh-TW"])').first
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        picker.select_option(lang)
        expect(page.get_by_text(messages['stillPaused'], exact=False)).to_be_visible()
        expect(page.get_by_role('button', name=messages['resume'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    second = api(lease, {}, user, 201)['takeover']
    assert second['id'] != old['takeover_id']
    assert api(lease + '/return', old, user, 409)['error'] == 'takeover_changed'
    api(lease + '/release', dict(old, reason='stale'), admin, 409)
    member.reload()
    member.once('dialog', lambda dialog: dialog.accept('checked'))
    with member.expect_response(base + '/api/v1/' + lease + '/return') as returned:
        member.get_by_role('button', name=m['returnWorkspace']).click()
    result = returned.value.json()['takeover']
    assert result['id'] == second['id'] and result['note'] == 'checked'
    assert api(path, token=user)['state'] == 'Queued'
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        rows = db.execute('''SELECT actor,status FROM run_takeovers WHERE run_id=? ORDER BY rowid''',
                          (first['run_id'],)).fetchall()
        assert rows == [(alice, 'released'), (alice, 'returned')], rows
        events = [json.loads(event) for event, in db.execute(
            "SELECT event FROM audit_log WHERE event LIKE '%takeover.released%'")]
        assert len(events) == 1 and events[0]['actor'] == audit_user and events[0]['takeover_id'] == first['id']
        assert reason not in str(events)
    page.close()
    print('Mobile takeover, forced release reason, paused reacquisition, stale lock and return OK')


def check_path_approvals(directory, base, page, member, admin, user):
    route = 'repositories/alice/demo/path-approvals'
    api(route, token=user, status=403)
    api(route, token=fixture['STATIC'], status=403)
    assert api(route, token=admin) == dict(revision=0, rules='')
    page.goto(base + '/#/r/alice~demo/settings')
    page.reload()
    field = page.get_by_label(m['pathApprovals'], exact=True)
    field.fill('protected/ @bob')
    save = page.get_by_role('button', name=m['saveChanges'], exact=True)
    save.click()
    expect(page.get_by_text(m['errors']['invalid value: path approval rules'])).to_be_visible()
    field.fill('protected/ @admin')
    save.click()
    expect(page.get_by_text(m['pathPolicySaved'])).to_be_visible()
    assert api(route, token=admin) == dict(revision=1, rules='protected/ @admin')
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    repo = directory / 'repos/alice/demo.git'
    work = directory / 'seed'

    def git(*args):
        return subprocess.check_output(['git', '-C', work, '-c', 'user.name=Demo',
                                        '-c', 'user.email=test@example.org', *args], text=True).strip()

    (work / 'protected').mkdir()
    (work / 'protected/data').write_bytes(b'\0\xff')
    owners = work / '.jewel/owners'
    owners.write_text('unrelated/ @alice\n')
    git('add', '.')
    git('commit', '-qm', 'owners')
    git('push', '-q', repo, 'main')
    before = git('rev-parse', 'HEAD')
    owners.unlink()
    git('mv', 'protected/data', 'moved')
    git('commit', '-qam', 'move and remove policy')
    git('push', '-q', repo, 'HEAD:refs/heads/proposal')
    pr = api('pull-requests', dict(owner='alice', repository='demo', title='Move files',
             source_branch='proposal', target_branch='main'), user, 201)['id']
    path = 'pull-requests/' + pr
    diff = api(path + '/diff', token=user)
    assert [(r['username'], r['platform'], r['approved']) for r in diff['path_approvals']['items']] == [
        ('admin', True, False), ('alice', False, False)]
    url = base + '/#/pr/' + pr
    member.goto(url)
    expect(member.get_by_text(m['platformRule'], exact=True)).to_be_visible()
    with member.expect_response(base + '/api/v1/' + path + '/reviews') as review:
        member.get_by_role('button', name=m['terms']['approve'], exact=True).click()
    assert review.value.status == 201
    assert api(path + '/merge', {}, user, 409)['error'] == 'path_approval_required'
    assert git('--git-dir=' + str(repo), 'rev-parse', 'main') == before
    page.goto(url)
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_text(messages['awaitingSignature'], exact=True)).to_have_count(1)
        expect(page.get_by_text(messages['platformRule'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.get_by_role('button', name=m['approveAndMerge']).click()
    expect(page.get_by_role('heading', name=m['reviewedChanges'] + ' 3', exact=True)).to_be_visible()
    expect(page.locator('.j-diff-file')).to_have_count(3)
    expect(page.locator('.j-diff-file h3').filter(has_text=m['binaryFile'])).to_have_count(2)
    expect(page.locator('.j-diff-line[data-side=target] code')).to_have_text('-unrelated/ @alice')
    assert git('--git-dir=' + str(repo), 'rev-parse', 'main^1') == before
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        entry = json.loads(db.execute("SELECT event FROM audit_log WHERE event LIKE '%pull_request.merged%' ORDER BY id DESC LIMIT 1").fetchone()[0])
        assert entry['id'] == pr and len(entry['path_approvals']) == 2
        assert all(r['approved'] for r in entry['path_approvals'])
    print('Mobile path approvals: binary rename, rule deletion, missing approval, two signatures and merge audit OK')


def exercise(directory, admin, password, browser):
    base = api.__globals__['base']
    static = fixture['STATIC']
    worker, target = [api('servers', dict(name=role, role=role, host='localhost', user='demo'), admin, 201)['id']
                      for role in ('worker', 'deploy')]
    permissions = 'servers/' + worker + '/permissions'
    history = 'servers/' + worker + '/probe-history'
    deploy_permissions = 'servers/' + target + '/permissions'
    errors = []

    def login(name, secret):
        page = browser.new_context(viewport={'width': 375, 'height': 812}).new_page()
        page.on('pageerror', lambda e: errors.append(str(e)))
        page.goto(base)
        page.locator('[autocomplete=username]').fill(name)
        page.locator('[autocomplete=current-password]').fill(secret)
        page.get_by_role('button', name=m['signIn'], exact=True).click()
        return page

    page = login('admin', password)
    page.locator('aside nav').wait_for(state='attached')
    page.goto(base + '/#/admin')
    page.get_by_label(m['username'], exact=True).fill('alice')
    with page.expect_response(base + '/api/v1/admin/members') as created:
        page.get_by_role('button', name=m['createMember']).click()
    assert created.value.status == 201 and created.value.headers['cache-control'] == 'no-store'
    alice = created.value.json()['user']['id']
    initial = page.locator('section [role=status] code').inner_text()
    account = dict(username='alice', password=initial)
    old = api('auth/login', account)['token']
    assert api('auth/me', token=old)['identity']['must_change_password']
    api('bootstrap', token=old, status=403)
    api('auth/change-password', dict(username='renamed', password=secrets.token_hex(16)), old, 403)
    member = login('alice', initial)
    expect(member.locator('input[readonly]')).to_have_value('alice')
    member.reload()
    expect(member.locator('input[readonly]')).to_have_value('alice')
    secret = secrets.token_hex(16)
    member.locator('form input[type=password]').fill(secret)
    member.get_by_role('button', name=m['saveNewCredentials']).click()
    member.locator('aside nav').wait_for(state='attached')
    expect(member.locator('a[href="#/admin"]')).to_have_count(0)
    api('auth/me', token=old, status=401)
    user = api('auth/login', dict(username='alice', password=secret))['token']
    for actor in (user, static):
        api('admin/members', dict(username='other'), actor, 403)
        api(permissions, token=actor, status=403)
        api(history, token=actor, status=403)
    api('admin/members', dict(username='ALICE'), admin, 409)
    api('organizations', dict(name='Alice', slug='alice'), admin, 400)
    bob = api('admin/members', dict(username='bob'), admin, 201)
    manager = api('auth/login', dict(username='bob', password=bob['initial_password']))['token']
    api('auth/change-password', dict(username='bob', password=secrets.token_hex(16)), manager)
    bob_id = bob['user']['id']
    print('Mobile account creation, first sign-in, fixed username, other session invalidation OK')

    def grant(uid, **rights):
        return dict(dict(user_id=uid, manage=False, operate=False, can_use=False, deploy=False), **rights)

    for path in ('users', 'organizations', 'admin/oauth', 'proxy'):
        api(path, token=user, status=403)
    api('repositories', dict(owner='bob', name='demo'), user, 403)
    api('repositories', dict(owner='bob', name='demo', visibility='private'), manager, 201)
    api('repositories', dict(owner='alice', name='demo', visibility='private'), user, 201)
    api('repositories/bob/demo/tree', token=user, status=403)
    model = api('models', dict(name='local', model='demo', base_url='https://fixture.invalid/v1',
                               api_key=secrets.token_hex(16)), admin, 201)['id']
    api('models/' + model + '/usage', token=user, status=403)
    snapshot = api('bootstrap', token=user)
    assert all(snapshot[k] == [] for k in ('models', 'users', 'organizations', 'servers'))
    assert [r['owner'] for r in snapshot['repositories']] == ['alice']
    with urlopen(Request(base + '/api/v1/repositories/alice/demo/models', json.dumps(dict(coder=model)).encode(),
                         {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + admin}, method='PUT')) as r:
        assert r.status == 200
    linked, = api('models', token=user)['items']
    assert linked['id'] == model and not linked['api_key_last4'] and not linked['base_url']
    assert api('bootstrap', token=manager)['models'] == []
    task = api('tasks', dict(owner='alice', repository='demo', title='Build'), user, 201)['id']
    run = api('tasks/' + task + '/runs', {}, user, 201)['id']
    path = 'runs/' + run
    for resource in ('tasks/' + task, path, path + '/events', path + '/jobs', path + '/models', path + '/release'):
        api(resource, token=manager, status=403)
    api(path + '/dispatch', {}, user, 403)
    api(path + '/release', dict(server_id=target), user, 403)
    api(path + '/workflow', {}, user, 403)
    assert api(path, token=user)['can_control'] is False
    api(path + '/transition', dict(state='Queued', message='queue'), user, 403)
    api(permissions, grant(alice, deploy=True), admin, 400)
    api(deploy_permissions, grant(alice, can_use=True), admin, 400)
    api(permissions, grant(bob_id, manage=True), admin)
    api(permissions, grant(bob_id, operate=True), manager, 403)
    api(permissions, grant(alice, manage=True), manager, 403)
    api(permissions, grant(alice, operate=True), manager)
    api('servers/' + worker + '/probe', {}, user, 409)
    assert api(history, token=user) == dict(interval_seconds=0, items=[])
    assert api(history, token=manager)['items'] == []
    api('servers/' + target + '/probe-history', token=manager, status=403)
    api('servers/' + worker + '/install-node', dict(confirm=True), user, 403)
    update = 'servers/' + worker + '/node-update'
    for actor in (user, static):
        api(update, dict(action='check'), actor, 403)
        api(update, dict(action='apply', confirm=True, installed_sha256='a'*64, bundled_sha256='b'*64), actor, 403)
    api(update, dict(action='check'), manager, 400)
    api('servers/' + target + '/node-update', dict(action='check'), manager, 403)
    api('servers/' + worker + '/docker', dict(method='info'), manager, 403)
    api('servers/' + worker + '/install-node', dict(confirm=False), manager, 400)
    api(path + '/dispatch', {}, user, 403)
    api(permissions, grant(alice), manager)
    api(history, token=user, status=403)
    print('Cross-account repository, model, run and manager boundaries OK')

    page.goto(base + '/#/servers')
    page.get_by_role('button', name=m['serverPermissions']).first.click()
    selector = page.get_by_label(m['grantMember'])
    selector.select_option(alice)
    if page.get_by_label(m['grantUse']).count() == 0:
        page.get_by_role('button', name=m['serverPermissions']).first.click()
        page.get_by_role('button', name=m['serverPermissions']).last.click()
        selector.select_option(alice)
    page.get_by_label(m['grantUse']).check()
    page.get_by_role('button', name=m['saveChanges'], exact=True).click()
    expect(page.get_by_text(m['grantSaved'])).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    member.goto(base + '/#/servers')
    member.reload()
    expect(member.get_by_text(m['rightUse'], exact=True)).to_be_visible()
    expect(member.get_by_role('button', name=m['serverPermissions'])).to_have_count(0)
    api('servers/' + worker + '/probe', {}, user, 403)
    api(history, token=user, status=403)
    workflow = dict(workflow='name: CI\njobs:\n  build:\n    steps:\n      - run: echo ok\n')
    api(path + '/jobs', dict(workflow, trust_level='postsubmit'), user, 403)
    api(path + '/jobs', dict(workflow, runner_server_id=target), user, 403)
    job = 'jobs/' + api(path + '/jobs', workflow, user, 201)['items'][0]['id']
    api(job + '/logs', token=user)
    api(job + '/logs', token=manager, status=403)
    api(job + '/artifacts', token=manager, status=403)
    api(path + '/dispatch', {}, user, 202)
    assert api(path, token=user)['can_control'] is True
    api(path + '/transition', dict(state='Working', message='start'), user, 403)
    api(path + '/takeover', dict(holder='bob', lease_seconds=60), user, 403)
    audit_user = api('auth/me', token=admin)['identity']['user']['id']
    extra = api('tasks/' + task + '/runs', {}, user, 201)['id']
    transitions = 'runs/' + extra + '/transition'
    api(transitions, dict(state='Queued', message='queued by automation'), static)
    api(transitions, dict(state='Paused', message='inspect before running', actor=alice), admin)
    api(transitions, dict(state='Paused', message='duplicate'), admin, 409)
    api('audit', dict(event='run.transition', actor=alice, run_id=extra, sequence=3), static, 202)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        rows = db.execute('''WITH records AS (SELECT CASE WHEN json_valid(event) THEN event END AS e FROM audit_log)
            SELECT e->>'$.actor', e->>'$.event', r.message FROM records LEFT JOIN run_events r
            ON r.run_id=e->>'$.run_id' AND r.sequence=e->>'$.sequence'
            WHERE e->>'$.run_id'=? AND e->>'$.event' IN ('run.created','run.transition')
            ORDER BY r.sequence''', (extra,)).fetchall()
        assert rows == [(alice, 'run.created', 'run created'), ('api-token', 'run.transition', 'queued by automation'),
                        (audit_user, 'run.transition', 'inspect before running')], rows
        submitted = json.loads(db.execute('SELECT event FROM audit_log WHERE event LIKE ? ORDER BY id DESC LIMIT 1',
                                          ('%client.submitted%',)).fetchone()[0])
        assert submitted['actor'] == 'api-token' and submitted['payload']['run_id'] == extra
    print('Run audit actor, reason replay, rejected transition and external audit isolation OK')
    check_takeover(directory, base, page, member, path, admin, user, static, audit_user, alice)
    api(transitions, dict(state='NeedsHuman', message='inspect'), admin)
    inspection = page.context.new_page()
    inspection.goto(base + '/#/run/' + extra)
    inspection.once('dialog', lambda d: d.accept())
    with inspection.expect_response(base + '/api/v1/' + transitions) as cancelled:
        inspection.get_by_role('button', name=m['cancel'], exact=True).click()
    assert cancelled.value.json()['state'] == 'Cancelled'
    expect(inspection.get_by_role('button', name=m['takeOver'], exact=True)).to_have_count(0)
    assert not api('runs/' + extra, token=admin)['can_control']
    inspection.close()
    page.get_by_role('button', name=m['revokeServer']).click()
    expect(page.get_by_role('button', name=m['revokeServer'])).to_have_count(0)
    for suffix in ('', '/logs', '/logs/stream', '/artifacts'):
        api(job + suffix, token=user, status=403)
    assert api(path + '/jobs', token=user)['items'] == []
    assert len(api(path + '/jobs', token=static)['items']) == 1
    assert not errors, errors
    print('Mobile grant and revoke, delegated presubmit and log visibility OK')

    # Publish a real default branch to the disposable bare repo. No deployment is executed.
    source = directory / 'seed'
    (source / '.jewel').mkdir(parents=True)
    config = Path('scripts/demo-service/.jewel/jewel.yml')
    (source / '.jewel/jewel.yml').write_bytes((ROOT / config).read_bytes())
    for args in [('init', '-qb', 'main'), ('add', '.'), ('-c', 'user.name=Demo', '-c', 'user.email=test@example.org',
                  'commit', '-qm', 'seed'), ('push', '-q', directory / 'repos/alice/demo.git', 'main')]:
        subprocess.run(['git', *args], cwd=source, check=True)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE servers SET host_key_confirmed=1,status='ready' WHERE id=?", (target,))
    api(deploy_permissions, grant(alice, deploy=True), admin)
    api('servers/' + target + '/docker', dict(method='info'), user, 403)
    api('deployments', {}, user, 403)
    api(path + '/release', dict(server_id=target), user)
    assert api(path + '/release', token=user)['phase'] == 'bound'
    api(deploy_permissions, grant(alice), admin)
    api(path + '/release', token=admin, status=404)
    print('Managed release binding and pre-merge revocation OK')
    check_path_approvals(directory, base, page, member, admin, user)

    # No legacy key is configured in this disposable instance. A failed check
    # must persist a localized diagnostic without trying to log in to a host.
    host = api('servers', dict(name='legacy', role='worker', host='localhost', user='demo',
               host_key_confirmed=True, host_key_fingerprint='SHA256:fixture'), admin, 201)['id']
    for _ in range(4):
        assert api('servers/' + host + '/probe', {}, admin, 502)['error'] == 'probe_credentials'
    page.goto(base + '/#/servers')
    page.reload()
    card = page.locator('.j-card').filter(has=page.get_by_role('heading', name='legacy', exact=True))
    card.get_by_role('button', name=m['details'], exact=True).click()
    region = card.locator('section')
    expect(region.get_by_role('listitem')).to_have_count(3)
    region.get_by_role('button', name=m['allProbes'].format(4)).click()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(region.get_by_text(messages['errors']['probe_credentials'], exact=True)).to_have_count(4)
        expect(region.get_by_text(messages['probeSummary'].format(4, 0))).to_be_visible()
        expect(card.get_by_role('button', name=messages['checkNodeUpdate'])).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    # Keep the browser contract separate from the two real SSH upgrades in test-enroll.py.
    url = base + '/api/v1/servers/' + host + '/node-update'
    hashes = dict(installed_sha256='a' * 64, bundled_sha256='b' * 64)
    calls = []

    def update_response(route):
        calls.append(route.request.post_data_json)
        if calls[-1]['action'] == 'check':
            route.fulfill(json=dict(arch='x86_64', **hashes))
        else:
            route.fulfill(status=409, json=dict(error='node_update_changed'))

    page.route(url, update_response)
    card.get_by_role('button', name=m['checkNodeUpdate']).click()
    expect(card.get_by_text(hashes['installed_sha256'])).to_be_visible()
    expect(card.get_by_text(hashes['bundled_sha256'])).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    apply = card.get_by_role('button', name=m['applyNodeUpdate'])
    page.once('dialog', lambda dialog: dialog.dismiss())
    apply.click()
    assert calls == [dict(action='check')]
    page.once('dialog', lambda dialog: dialog.accept())
    apply.click()
    expect(card.get_by_role('alert')).to_have_text(m['errors']['node_update_changed'])
    expect(apply).to_have_count(0)
    assert calls == [dict(action='check'), dict(action='apply', confirm=True, **hashes)]
    print('Mobile node comparison, cancel, digest confirmation and stale result invalidation OK')
    assert not errors, errors
    print('Server-specific check history, 375px expansion and three localized failure states OK')


if __name__ == '__main__':
    with fixture['instance']() as instance, sync_playwright() as playwright:
        chrome = playwright.chromium.launch(channel='chrome')
        try:
            exercise(*instance, chrome)
        finally:
            chrome.close()
