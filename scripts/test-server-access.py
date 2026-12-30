# SPDX-License-Identifier: GPL-3.0-or-later
"""Server grants, personal repository boundaries and first sign-in on a disposable instance."""
import hashlib
import json
import os
import runpy
import secrets
import sqlite3
import subprocess
import sys
import time
from contextlib import closing
from pathlib import Path
from urllib.request import Request, urlopen
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
m = json.loads((ROOT / 'web/src/i18n/zh-CN.json').read_text(encoding='utf8'))


def check_model_bindings(base, page, admin, model, reviewer, private):
    path = 'repositories/alice/demo/models'
    url = base + '/api/v1/' + path
    original = api(path, token=admin)
    coder, critic = original['items']
    assert coder['model_id'] == model and critic['model_id'] == reviewer
    page.goto(base + '/#/r/alice~demo/settings')
    card = page.locator('#repo-models')
    field = card.locator('select').last
    save = card.get_by_role('button', name=m['saveAssignments'], exact=True)
    retry = card.get_by_role('button', name=m['retry'], exact=True)
    keep = card.get_by_role('button', name=m['policyKeepDraft'], exact=True)
    expect(field).to_have_value(reviewer)
    expect(card.locator(f'option[value="{private}"]')).to_have_count(0)
    field.select_option('')
    proposed = dict(original, revision='f'*64, items=[coder])
    for status, body in [(201, proposed), (200, dict(proposed, repository_id='wrong')),
                         (200, dict(proposed, revision=original['revision'])),
                         (200, dict(proposed, items=[dict(coder, harness='wrong')]))]:
        calls = []

        def wrong(route, *, code=status, value=body, log=calls):
            log.append(route.request.method)
            if route.request.method == 'PUT':
                assert route.request.post_data_json == dict(expected_revision=original['revision'], items=[coder])
                route.fulfill(status=code, json=value)
            else:
                route.fulfill(json=dict(original, items=[critic, coder]))

        page.route(url, wrong, times=2)
        save.click()
        expect(retry).to_be_visible()
        expect(card.get_by_text(m['bindingsUnconfirmed'])).to_be_visible()
        expect(field).to_be_disabled()
        expect(field).to_have_value('')
        expect(save).to_be_disabled()
        assert calls == ['PUT', 'GET']
        retry.click()
        keep.click()
    competing = api(path, dict(coder=reviewer), admin, method='PUT')
    with page.expect_response(lambda r: r.url == url and r.request.method == 'PUT') as conflict:
        save.click()
    assert conflict.value.status == 409
    expect(keep).to_be_visible()
    previous = page.viewport_size
    for lang in ('en', 'zh-TW', 'zh-CN'):
        labels = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=360, height=820))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(card.get_by_text(labels['errors']['model_bindings_changed'])).to_be_visible()
        expect(card.get_by_text(labels['bindingsCurrent'])).to_be_visible()
        expect(card.get_by_text(labels['bindingsDraft'])).to_be_visible()
        expect(card.locator('select').first).to_have_value(model)
        expect(field).to_be_disabled()
        assert card.evaluate('e=>e.scrollWidth<=e.clientWidth')
    page.set_viewport_size(previous)
    keep.click()
    writes = []

    def lost(route):
        writes.append(route.request.post_data_json)
        assert route.fetch().status == 200
        route.abort()

    page.route(url, lost, times=1)
    save.click()
    expect(card.get_by_text(m['bindingsUnconfirmed'])).to_be_visible()
    card.get_by_role('button', name=m['adoptLatest']).click()
    expect(save).to_be_disabled()
    assert writes == [dict(expected_revision=competing['revision'], items=[coder])]
    single = api(path, token=admin)
    assert single['items'] == [coder]
    field.select_option(reviewer)
    with page.expect_response(url) as restored:
        save.click()
    assert restored.value.request.post_data_json == dict(expected_revision=single['revision'], items=[coder, critic])
    expect(card.get_by_text(m['assignmentsSaved'])).to_be_visible()
    assert api(path, token=admin)['items'] == original['items']
    print('Model assignments: scoped list, invalid receipts, locked drafts, trilingual conflict, lost write and recovery OK')


def check_task_dialog(base, page, member, admin, user, model):
    endpoint = base + '/api/v1/task-runs'
    repo = api('repositories', dict(owner='alice', name='draft', default_branch='trunk'), user, 201)['repository']
    reviewer = api('models', dict(name='critic', model='demo-critic', base_url='https://fixture.invalid/v1',
                                  api_key=secrets.token_hex(16)), admin, 201)['id']
    alice = api('auth/me', token=user)['identity']['user']['id']
    page.goto(base + '/#/models')
    page.get_by_role('button', name=m['addModel'], exact=True).click()
    registration = page.get_by_role('dialog', name=m['addModel'])
    registration.get_by_placeholder('primary', exact=True).fill('alice-coder')
    registration.get_by_placeholder('gpt-4.1', exact=True).fill('personal-coder')
    registration.locator('input[type=url]').fill('https://fixture.invalid/v1')
    registration.locator('input[type=password]').fill(secrets.token_hex(16))
    registration.locator('select[name=scope]').select_option('personal:' + alice)
    with page.expect_response(base + '/api/v1/models') as registered:
        registration.locator('button[type=submit]').click()
    assert registered.value.status == 201
    private = registered.value.json()['id']
    expect(page.get_by_text(m['terms']['personal'] + ' · alice', exact=True)).to_be_visible()
    before = api('bootstrap', token=user)
    member.goto(base + '/#/r/alice~demo/settings')
    member.reload()
    launch = member.locator('.j-new-task')
    launch.click()
    dialog = member.locator('dialog.j-task')
    title = dialog.locator('[name=title]')
    expect(title).to_be_focused()
    member.keyboard.press('Escape')
    expect(launch).to_be_focused()
    launch.click()
    expect(dialog.locator('[name=repository] option:checked')).to_have_text('alice/demo')
    submit = dialog.locator('button[type=submit]')
    expect(dialog.locator('dl')).to_contain_text('demo')
    choice = dialog.locator('select[name=coder_choice]')
    choice.select_option('priority')
    expect(dialog.locator('dl')).to_contain_text('personal-coder')
    options_url = base + '/api/v1/repositories/alice/demo/coding-options'
    valid = api('repositories/alice/demo/coding-options', token=user)['items']
    member.route(options_url, lambda route: route.fulfill(json={'items': [None, *valid]}), times=1)
    dialog.get_by_role('button', name=m['refresh'], exact=True).click()
    expect(dialog.get_by_text(m['couldNotLoadDataTryAgain'], exact=True)).to_be_visible()
    title.fill('Check malformed priority')
    expect(submit).to_be_disabled()
    dialog.get_by_role('button', name=m['refresh'], exact=True).click()
    expect(dialog.locator('dl')).to_contain_text('personal-coder')
    expect(submit).to_be_enabled()
    title.fill('例' * 67)
    expect(submit).to_be_disabled()
    title.fill('Check task snapshots')
    dialog.locator('textarea').fill('保留此说明')
    member.once('dialog', lambda d: d.dismiss())
    member.evaluate('location.hash="/runs"')
    member.wait_for_url(base + '/#/r/alice~demo/settings')
    expect(title).to_have_value('Check task snapshots')
    # Hold back the old repository's response until the new preview is ready.
    late = []
    old_models = base + '/api/v1/repositories/alice/demo/models'
    valid_binding = api('repositories/alice/demo/models', token=user)
    for code, response in [(201, valid_binding), (200, dict(valid_binding, repository_id=repo['id']))]:
        member.route(old_models, lambda r, *, s=code, v=response: r.fulfill(status=s, json=v), times=1)
        dialog.get_by_role('button', name=m['refresh'], exact=True).click()
        retry = dialog.get_by_role('button', name=m['retry'] + ' · ' + m['modelsAndHarness'])
        expect(retry).to_be_visible()
        expect(submit).to_be_disabled()
        retry.click()
        expect(submit).to_be_enabled()
    member.route(old_models, lambda route: late.append(route), times=1)
    with member.expect_request(old_models):
        dialog.get_by_role('button', name=m['refresh'], exact=True).click()
    expect(submit).to_be_disabled()
    dialog.locator('[name=repository]').select_option(repo['id'])
    expect(dialog.get_by_text('trunk', exact=True)).to_be_visible()
    expect(dialog.get_by_text(m['taskNoCoder'])).to_be_visible()
    expect(choice).to_have_value('')
    choice.select_option(private)
    expect(dialog.locator('dl')).to_contain_text('personal-coder')
    choice.select_option('')
    late[0].fulfill(json=api('repositories/alice/demo/models', token=user))
    dialog.locator('.j-task-mode').last.click()
    expect(submit).to_be_disabled()
    expect(dialog.locator('dl')).to_have_count(0)
    dialog.locator('[name=repository]').select_option(label='alice/demo')
    choice.select_option(private)
    dialog.locator('summary').click()
    policy = dialog.locator('[name=merge_policy]')
    expect(policy.locator('option[value=auto]')).to_have_count(0)
    policy.select_option('agent_plus_human')
    expect(dialog.get_by_role('alert')).to_have_text(m['taskReviewerNeeded'])
    policy.select_option('human_required')
    dialog.locator('[name=tester_harness]').select_option('minimal@1')
    limit = dialog.locator('[name=max_rework]')
    limit.fill('21')
    expect(submit).to_be_disabled()
    limit.fill('0')
    expect(submit).to_be_enabled()
    for lang in ('en', 'zh-TW', 'zh-CN'):
        dialog.locator('header select').select_option(lang)
        expect(title).to_have_value('Check task snapshots')
        expect(choice).to_have_value(private)
        expect(dialog.locator('dl')).to_contain_text('personal-coder')
        expect(dialog.locator('dl')).to_contain_text('minimal@1')
        assert dialog.evaluate('el=>[el, el.querySelector(".j-task-scroll")].every(e=>e.scrollWidth<=e.clientWidth)')
    # Rebind after preview. No orphan Task should survive the rejected first Run.
    with urlopen(Request(base + '/api/v1/repositories/alice/demo/models', json.dumps(dict(coder=model, reviewer=reviewer)).encode(),
                         {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + admin}, method='PUT')) as r:
        assert r.status == 200
    with member.expect_response(endpoint) as stale:
        submit.click()
    assert stale.value.status == 409
    expect(dialog.get_by_role('alert')).to_have_text(m['taskChanged'])
    expect(dialog.locator('dl')).to_contain_text('demo-critic')
    expect(dialog.locator('[name=coder_harness],[name=reviewer_harness],[name=planner_harness]')).to_have_count(0)
    assert api('bootstrap', token=user)['tasks'] == before['tasks']
    policy.select_option('agent_plus_human')
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        for width, height in ((1440, 1000), (375, 812)):
            member.set_viewport_size(dict(width=width, height=height))
            member.evaluate('v=>document.documentElement.dataset.theme=v', 'dark' if width == 375 else 'light')
            dialog.locator('.j-task-scroll').evaluate('e=>e.scrollTop=e.scrollHeight')
            member.screenshot(path=Path(folder) / f'task-{width}.png')
    # Drop only the response after SQLite committed; retry must resolve the same run.
    receipts = []

    def lose_receipt(route):
        response = route.fetch()
        receipts.append((route.request.post_data_json, response.json()))
        route.abort()

    member.route(endpoint, lose_receipt, times=1)
    submit.click()
    expect(dialog.get_by_role('alert')).to_have_text(m['taskUncertain'])
    expect(title).to_be_disabled()
    # A proxy may reject subsequent retries before they reach the server.
    rejections = (429, 403, 409)
    codes = iter(rejections)
    member.route(endpoint, lambda route: route.fulfill(status=next(codes), json={}), times=len(rejections))
    for status in rejections:
        with member.expect_response(endpoint) as rejected:
            submit.click()
        assert rejected.value.status == status and rejected.value.request.post_data_json == receipts[0][0]
        expect(dialog.get_by_role('alert')).to_have_text(m['taskUncertain'])
        expect(submit).to_have_text(m['retry'])
        expect(title).to_be_disabled()
    warnings = []
    member.once('dialog', lambda d: (warnings.append(d.message), d.dismiss()))
    member.keyboard.press('Escape')
    assert warnings == [m['taskLeaveUnconfirmed']]
    with member.expect_response(endpoint) as retried:
        submit.click()
    original, run = receipts[0]
    assert original['preview']['coder_choice'] == private
    assert 'role_harnesses' not in original['preview']
    assert retried.value.request.post_data_json == original and retried.value.json() == run
    assert run['state'] == 'Created'
    member.wait_for_url(base + '/#/run/' + run['id'])
    after = api('bootstrap', token=user)
    for key in ('tasks', 'runs'):
        assert len(after[key]) == len(before[key]) + 1
    task = api('tasks/' + run['task_id'], token=user)
    assert task['merge_policy'] == 'agent_plus_human' and task['max_rework'] == 0 and task['description'] == '保留此说明'
    pinned = api('runs/' + run['id'] + '/models', token=user)['items']
    assert [(r['role'], r['model_id']) for r in pinned] == [('coder', private), ('reviewer', reviewer), ('tester', private)]
    assert pinned[-1]['harness'] == 'minimal@1'
    for change in (dict(owner='bob'), dict(merge_policy='auto')):
        api('task-runs', dict(original, task=dict(original['task'], **change)), user, 403)
    check_model_bindings(base, page, admin, model, reviewer, private)
    page.reload()
    page.locator('.j-new-task').click()
    form = page.locator('dialog.j-task')
    form.locator('[name=title]').fill('Single auto candidate')
    form.locator('summary').click()
    form.locator('[name=merge_policy]').select_option('auto')
    admin_choice = form.locator('[name=coder_choice]')
    admin_choice.select_option(reviewer)
    expect(form.locator('[type=submit]')).to_be_disabled()
    expect(admin_choice.locator(f'option[value="{private}"]')).to_have_count(0)
    admin_choice.select_option('')
    form.locator('.j-task-mode').last.click()
    roles = dict(coder='text-tools@1', planner='jewel-native@1', reviewer='minimal@1')
    for role, harness in roles.items():
        form.locator(f'[name={role}_harness]').select_option(harness)
    for lang in ('en', 'zh-TW', 'zh-CN'):
        form.locator('header select').select_option(lang)
        words = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        expect(form.get_by_text(words['plannerWorkerHint'])).to_be_visible()
        for role, harness in dict(roles, tester=roles['coder']).items():
            expect(form.get_by_text(words['terms'][role], exact=True).locator('xpath=following-sibling::dd[1]')).to_contain_text(harness)
        assert form.evaluate('el=>[el, el.querySelector(".j-task-scroll")].every(e=>e.scrollWidth<=e.clientWidth)')
    form.locator('.j-task-mode').first.click()
    expect(form.locator('[name=planner_harness]')).to_have_count(0)
    expect(form.get_by_text(m['plannerWorkerHint'])).to_have_count(0)
    page.route(base + '/api/v1/runs/*/models', lambda r: r.fulfill(json=dict(r.fetch().json(), run_id='wrong')), times=1)
    with page.expect_response(endpoint) as created:
        form.locator('[type=submit]').click()
    submitted = created.value.request.post_data_json['preview']
    assert submitted['role_harnesses'] == dict(coder=roles['coder'], reviewer=roles['reviewer'])
    assert submitted['models'] == api('repositories/alice/demo/models', token=admin)['items']
    assert {p['role']: p['harness'] for p in api('runs/'+created.value.json()['id']+'/models', token=admin)['items']} == submitted['role_harnesses']
    automatic = api('tasks/' + created.value.json()['task_id'], token=admin)
    assert automatic['mode'] == 'single' and automatic['merge_policy'] == 'auto' and automatic['max_rework'] == 2
    retry = page.get_by_role('button', name=m['retry'] + ' · ' + m['modelsAndHarness'])
    expect(retry).to_be_visible()
    expect(page.get_by_role('region', name=m['confirmAutomaticMerging'])).to_have_count(0)
    expect(page.get_by_role('button', name=m['dispatchAgent'])).to_have_count(0)
    retry.click()
    check_auto_merge(page, base, created.value.json()['id'], admin)
    print('Task previews, stale binding rollback, lost receipt, role snapshots, limits and policy permissions OK')


def check_auto_merge(page, base, run, admin):
    path = 'runs/' + run + '/auto-merge'
    url = base + '/api/v1/' + path
    page.wait_for_url(base + '/#/run/' + run)
    panel = page.get_by_role('region', name=m['confirmAutomaticMerging'])
    field = panel.get_by_role('textbox', name=m['requiredTestCommand'])
    save = panel.get_by_role('button', name=m['lockCommandAndConfirm'])
    dispatch = page.get_by_role('button', name=m['dispatchAgent'])
    args = ['python3', 'unit test.py']
    command = '\n'.join(args)
    expect(field).to_be_enabled()
    expect(dispatch).to_have_count(0)
    for bad in ['__jewel_checkout__', '界'*1366, 'x\n'*65, 'test\n'+('y'*4096+'\n')*8]:
        field.fill(bad)
        save.click()
        expect(panel.get_by_text(m['enterAProgramAndArgumentsOnePer'])).to_be_visible()
    field.fill(command)
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        words = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=820))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        view = page.get_by_role('region', name=words['confirmAutomaticMerging'])
        expect(view.get_by_role('textbox', name=words['requiredTestCommand'])).to_have_value(command)
        expect(view.get_by_role('checkbox')).to_be_checked()
        assert view.evaluate('e=>e.scrollWidth<=e.clientWidth')
    page.once('dialog', lambda d: d.dismiss())
    save.click()
    assert api(path, token=admin)['configuration'] is None
    for code, wrong in [(200, {}), (201, dict(run_id='other')), (201, dict(configuration=dict(held=False, command=args))),
                        (201, dict(configuration=dict(held=True, command=['true'])))]:
        attempts = []

        def mismatch(route, *, calls=attempts, status=code, change=wrong):
            calls.append(route.request.method)
            receipt = dict(run_id=run, configuration=dict(command=args, held=True))
            if route.request.method == 'POST':
                route.fulfill(status=status, json={**receipt, **change})
            else:
                route.fulfill(json=dict(receipt, run_id='different'))

        page.route(url, mismatch, times=2)
        page.once('dialog', lambda d: d.accept())
        save.click()
        retry = panel.get_by_role('button', name=m['retry'])
        expect(retry).to_be_visible()
        expect(panel.get_by_text(m['autoMergeUnconfirmed'])).to_be_visible()
        expect(dispatch).to_have_count(0)
        assert attempts == ['POST', 'GET']
        retry.click()
        expect(field).to_have_value(command)
    writes = []

    def lost(route):
        response = route.fetch()
        writes.append((response.status, route.request.post_data_json))
        route.abort()

    page.route(url, lost, times=1)
    page.once('dialog', lambda d: d.accept())
    save.click()
    expect(panel.get_by_text(m['autoMergeUnconfirmed'])).to_be_visible()
    expect(panel.locator('code')).to_have_text(json.dumps(args, separators=(',', ':')))
    expect(dispatch).to_be_visible()
    assert writes == [(201, dict(command=args, held=True, confirm=True))]
    assert api(path, token=admin) == dict(run_id=run, configuration=dict(command=args, held=True))
    print('Automatic merge: confirmation, trilingual drafts, mismatched receipts, read failure and lost response OK')


def check_issues(directory, base, member, admin, user):
    path = 'repositories/alice/draft/issues'
    project = dict(owner='alice', repository='draft', title='Linked project')
    pr = api('pull-requests', dict(project, source_branch='issue-pr', target_branch='trunk'), user, 201)['id']
    other = api('tasks', dict(project, repository='demo'), user, 201)['id']
    for i in range(27):
        api(path, dict(title=f'Item {i:02}'+(' [%_]' if not i else ''), body='private discussion'), user, 201)
    first = api(path+'?summary=true&state=open', token=user)
    last = api(path+'?offset=25&state=open', token=user)
    assert first['open'] == 27 and first['more'] and len(first['items']) == 25 and not last['more']
    assert len({v['id'] for v in first['items']+last['items']}) == 27 and 'body' not in first['items'][0]
    api(path+'?state=invalid', token=user, status=400)
    api(path+'?q='+'x'*129, token=user, status=400)
    member.goto(base+'/#/r/alice~draft/issues')
    member.reload()
    panel = member.locator('#issue-list')
    expect(panel.locator('li')).to_have_count(25)
    panel.get_by_role('button', name=m['inboxNext']).click()
    expect(panel.locator('li')).to_have_count(2)
    panel.get_by_role('searchbox').fill(' iTem 00 [%_] ')
    expect(panel.locator('li')).to_have_count(1)
    expect(panel.get_by_role('button', name=m['inboxPrevious'])).to_have_count(0)
    panel.get_by_role('button', name=m['newIssue']).click()
    dialog = member.get_by_role('dialog', name=m['newIssue'])
    title = dialog.get_by_label(m['title'], exact=True)
    title.fill('界'*67)
    expect(dialog.get_by_role('button', name=m['create'], exact=True)).to_be_disabled()
    title.fill('Review release')
    dialog.locator('textarea').fill('Do not copy these instructions into the task')
    with member.expect_response(base+'/api/v1/'+path) as created:
        dialog.get_by_role('button', name=m['create'], exact=True).click()
    issue = created.value.json()
    assert issue['author'] == 'alice' and issue['edit_revision'] == 0
    url = base+'/#/r/alice~draft/issue/'+issue['id']
    member.wait_for_url(url, timeout=5000)
    member.reload()
    detail = member.locator('#issue-detail')
    def button(key):
        return detail.get_by_role('button', name=m[key], exact=True)
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        words = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        member.set_viewport_size(dict(width=width, height=820))
        member.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(detail.get_by_role('button', name=words['issueTask'])).to_be_visible()
        assert member.evaluate('document.documentElement.scrollWidth <= innerWidth')
    item = 'issues/'+issue['id']
    edit = dict(title='Another change', body='New body', state='open', expected_revision=0)
    api(item, edit, fixture['STATIC'], 403, method='PATCH')
    api(item, dict(edit, author='alice'), user, 422, method='PATCH')
    api(item, dict(title='old', body='', state='open'), user, 422, method='PATCH')
    api(item+'/comments', dict(author='alice', body='forged'), user, 422)
    link = dict(target={'task': other}, linked=True, expected_revision=0)
    api(item+'/links', link, user, 409)
    api(item+'/links', link, fixture['STATIC'], 403)
    button('edit').click()
    draft = detail.get_by_label(m['title'], exact=True)
    draft.fill('Local edit')
    note = detail.get_by_label(m['writeAComment'])
    note.fill('First line\nSecond line')
    button('send').click()
    expect(note).to_have_value('')
    expect(draft).to_have_value('Local edit')
    assert api(item, token=user)['comment_count'] == 1
    assert api(item, edit, admin, method='PATCH')['edit_revision'] == 1
    button('saveChanges').click()
    expect(detail.get_by_text(m['issueDraftStale'])).to_be_visible()
    expect(detail.locator('h2')).to_have_text(edit['title'])
    expect(draft).to_have_value('Local edit')
    expect(button('saveChanges')).to_be_disabled()
    button('cancelEdit').click()
    button('closeIssue').click()
    button('reopen').click()
    expect(button('closeIssue')).to_be_enabled()
    link.update(target={'pull_request': pr}, expected_revision=3)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.execute("CREATE TRIGGER reject_link BEFORE INSERT ON audit_log WHEN NEW.event LIKE '%issue.linked%' BEGIN SELECT RAISE(ABORT,'interrupt'); END")
        db.commit()
        api(item+'/links', link, user, 500)
        db.execute('DROP TRIGGER reject_link')
        db.commit()
    assert not api(item, token=user)['pull_request_ids']
    detail.get_by_role('combobox').select_option(json.dumps(link['target'], separators=(',', ':')))
    button('link').click()
    expect(detail.locator(f'a[href="#/pr/{pr}"]')).to_be_visible()
    api(item+'/links', link, admin, 409)
    detail.get_by_role('button', name=m['unlink']+' · Linked project').click()
    expect(detail.locator(f'a[href="#/pr/{pr}"]')).to_have_count(0)
    assert api(item, token=user)['edit_revision'] == 5
    before = api('bootstrap', token=user)
    button('issueTask').click()
    task = member.locator('dialog.j-task')
    expect(task.get_by_text(m['issueTaskHint'])).to_be_visible()
    expect(task.locator('textarea')).to_have_value('')
    task.get_by_role('button', name=m['unlink'], exact=True).click()
    task.get_by_role('button', name=m['linkIssue']).click()
    task.get_by_role('searchbox').fill('another change')
    task.get_by_role('button', name='Another change').click()
    task.locator('[name=title]').fill('Verify this release')
    submit = task.locator('[type=submit]')
    expect(submit).to_be_enabled()
    api(item, dict(edit, title='Recheck before linking', expected_revision=5), admin, method='PATCH')
    endpoint = base+'/api/v1/task-runs'
    with member.expect_response(endpoint) as rejected:
        submit.click()
    assert rejected.value.status == 409 and api('bootstrap', token=user)['tasks'] == before['tasks']
    expect(submit).to_be_disabled()
    task.get_by_role('button', name=m['issueCheck']).click()
    with member.expect_response(endpoint) as accepted:
        submit.click()
    run = accepted.value.json()
    member.wait_for_url(base+'/#/run/'+run['id'])
    body = accepted.value.request.post_data_json
    assert body['preview']['issue'] == dict(id=issue['id'], expected_revision=6)
    assert api('task-runs', body, user, 201) == run
    assert api(item, token=user)['task_ids'] == [run['task_id']]
    assert api(item, token=user)['edit_revision'] == 7
    member.goto(url)
    expect(detail.locator(f'a[href="#/run/{run["id"]}"]')).to_have_text('Verify this release')
    print('Issues: trilingual 25+2, literal search, comments, draft conflict, PR links, atomic Task and replay OK')


def check_repository_visibility(directory, base, member, admin, user, alice, page):
    page.set_viewport_size(dict(width=375, height=812))
    page.goto(base + '/#/admin/users')
    page.locator('select:has(option[value="zh-TW"])').first.select_option('zh-CN')
    panel = page.get_by_role('region', name=m['organizations'], exact=True)
    panel.get_by_role('button', name=m['orgCreate']).click()
    panel.locator('[name=name]').fill('Shared')
    panel.locator('[name=slug]').fill('shared')
    with page.expect_response(base + '/api/v1/organizations') as created:
        panel.get_by_role('button', name=m['create'], exact=True).click()
    assert created.value.status == 201
    org = created.value.json()['id']
    endpoint = f'admin/organizations/{org}/members'
    url = base + '/api/v1/' + endpoint
    form = page.locator('form:has(select[name=user])')
    form.locator('select[name=user]').select_option(alice)
    initial = api(endpoint, token=admin)
    manager = api('auth/me', token=admin)['identity']['user']['id']
    assert all(i['role'] is None and i['user_id'] != manager for i in initial['items'])
    change = dict(user_id=alice, role='guest', expected_revision=initial['revision'])
    for actor in (fixture['STATIC'], user):
        api(endpoint, token=actor, status=403)
        api(endpoint, change, actor, 403)
    api(endpoint, dict(change, role='admin'), admin, 400)
    api(endpoint, dict(change, user_id=manager), admin, 404)
    assert api(endpoint, token=admin) == initial
    # Include an ABA change by a second administrator's tab.
    added = api(endpoint, change, admin)
    removed = api(endpoint, dict(change, role='none', expected_revision=added['revision']), admin)
    assert removed['items'] == initial['items'] and removed['revision'] != initial['revision']
    form.locator('[name=role]').select_option('owner')
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(url) as conflict:
        form.locator('[type=submit]').click()
    assert conflict.value.status == 409
    expect(panel.get_by_role('alert')).to_have_text(m['orgRefresh'])
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    assert api(endpoint, token=admin) == removed
    ids = {}
    for owner, name, visibility in [('shared', 'code', 'private'), ('bob', 'docs', 'public'), ('bob', 'team', 'internal')]:
        ids[name] = api('repositories', dict(owner=owner, name=name, visibility=visibility), admin, 201)['repository']['id']
    work = directory / 'shared-seed'
    work.mkdir()

    def git(*args):
        return subprocess.check_output(['git', '-C', work, '-c', 'user.name=Demo', '-c', 'user.email=demo@example.org',
                                        *args], text=True).strip()

    git('init', '-q', '-b', 'main')
    (work / 'shared.txt').write_text('shared text\n')
    git('add', '.')
    git('commit', '-qm', 'shared seed')
    bare = directory / 'repos/shared/code.git'
    git('push', '-q', bare, 'main')
    head = git('rev-parse', 'HEAD')
    path = 'repositories/shared/code/'
    params = dict(owner='shared', repository='code', title='Private task')
    task = api('tasks', params, admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    issue = api(path + 'issues', dict(title='Private issue', body='project only'), admin, 201)['id']

    def role(value):
        lang = {'team_only': 'zh-CN', 'reporter': 'en', 'developer': 'zh-TW', None: 'zh-CN'}[value]
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        form.locator('select[name=user]').select_option(alice)
        form.locator('select[name=role]').select_option(value or 'none')
        expect(form.get_by_text(messages['orgPolicy'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        dialogs = []
        page.once('dialog', lambda d: (dialogs.append(d.message), d.dismiss()))
        form.locator('[type=submit]').click()
        assert '@alice' in dialogs[0] and 'shared' in dialogs[0]
        page.once('dialog', lambda d: d.accept())
        with page.expect_response(url) as updated:
            form.locator('[type=submit]').click()
        assert updated.value.status == 200 and 'no-store' in updated.value.headers['cache-control']
        assert updated.value.json() == api(endpoint, token=admin)
        expect(form.get_by_role('status')).to_have_text(messages['orgSaved'].format('alice'))
        snapshot = api('bootstrap', token=user)
        assert snapshot['repositories'] == api('repositories', token=user)['items']
        seen = {r['id']: (r['can_push'], r['project_access']) for r in snapshot['repositories']}
        assert seen.get(ids['code']) == ((value == 'developer', False) if value in ('reporter', 'developer') else None)
        assert seen[ids['docs']] == seen[ids['team']] == (False, False)
        assert not any(r['owner'] == 'bob' and r['name'] == 'demo' for r in snapshot['repositories'])
        assert all(t['id'] != task for t in snapshot['tasks']) and all(r['id'] != run for r in snapshot['runs'])
        for route in (path+'issues', 'issues/'+issue, 'tasks/'+task, 'runs/'+run, path+'models', path+'path-approvals'):
            api(route, token=user, status=403)
        api('tasks', params, user, 403)
        api('pull-requests', dict(params, source_branch='topic'), user, 403)
        api(path+'issues', dict(title='denied'), user, 403)

    role('team_only')
    check_team_editor(page, base, admin, user, org, alice, ids['code'])
    role('reporter')
    check_code_refs(bare, git, path, user, head)
    assert api(path+'search', dict(branch='main', expected_head=head, query='shared'), user)['items']
    edit = dict(branch='topic', create_from='main', expected_head=head, message='test',
                changes=[dict(path='shared.txt', content='new')])
    api(path+'commit', edit, user, 403)
    api(path+'branches', dict(name='topic', from_branch='main'), user, 403)
    spec = dict(title='shared', repository_id=ids['code'], writable=True, days=1)
    api('git-tokens', spec, user, 403)
    member.set_viewport_size(dict(width=375, height=812))
    member.goto(base + '/#/repos')
    member.reload()
    member.locator('#view a[href="#/r/shared~code"]').click()
    view = member.locator('#view')
    view.get_by_text('shared.txt', exact=True).click()
    file = view.locator('.j-repo-file')
    for lang in ('en', 'zh-TW', 'zh-CN'):
        member.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        expect(file.get_by_text(messages['readOnly'], exact=True)).to_be_visible()
        for label in ('newTask', 'newFile', 'edit', 'newPullRequest'):
            expect(member.get_by_role('button', name=messages[label], exact=True)).to_have_count(0)
        expect(view.get_by_role('button', name=messages['codeSearch'])).to_be_visible()
        assert member.evaluate('document.documentElement.scrollWidth <= innerWidth')
    expect(view.locator('nav a')).to_have_count(3)
    search = member.get_by_role('combobox', name=m['globalSearch'])
    search.click()
    results = member.locator('#quick-results')
    expect(results).to_be_visible()
    expect(results.locator('[href="#/admin"]')).to_have_count(0)
    search.fill('>')
    expect(results.get_by_role('option')).to_have_count(2)
    expect(results).not_to_contain_text(m['newTask'])
    for query in (run, 'bob/demo', 'Private task'):
        search.fill(query)
        expect(member.get_by_text(m['noMatches'], exact=True)).to_be_visible()
    search.fill('shared/code')
    expect(results.get_by_role('option')).to_have_attribute('href', '#/r/shared~code')
    search.press('Escape')
    view.get_by_role('button', name=m['clone'], exact=True).click()
    clone = member.get_by_role('dialog', name=m['cloneRepository'])
    expect(clone.get_by_text(m['readOnly'], exact=True)).to_be_visible()
    clone.get_by_role('button', name=m['done']).click()
    check_tag_browser(member, base, path, bare, git, user, head)
    for tab in ['issues', 'pulls', 'settings', 'runs']:
        member.goto(base + '/#/r/shared~code/' + tab)
        expect(view.get_by_text(m['accessDenied'], exact=True)).to_be_visible()
    role('developer')
    member.reload()
    # Wait for the refreshed member's permissions and router to mount before
    # navigating away from the denied project tab.
    expect(view.get_by_text(m['gitTokenWrite'], exact=True)).to_be_visible()
    check_tag_editor(member, base, path, bare, git, head)
    member.goto(base + '/#/r/shared~code')
    member.reload()
    view.get_by_text('shared.txt', exact=True).click()
    file.get_by_role('button', name=m['edit'], exact=True).click()
    expect(file.get_by_role('button', name=m['createBranchAndCommit'])).to_be_visible()
    expect(file.get_by_label(m['editPropose'])).to_have_count(0)
    member.goto(base + '/#/settings')
    card = member.get_by_role('region', name=m['gitTokens'])
    card.get_by_role('button', name=m['gitTokenAdd']).click()
    card.locator('[name=repository]').select_option(ids['code'])
    card.locator('[name=access]').select_option('write')
    card.locator('[name=repository]').select_option(ids['team'])
    expect(card.locator('[name=access]')).to_have_value('read')
    expect(card.locator('[name=access] option')).to_have_count(1)
    member.locator('.j-new-task').click()
    choices = member.locator('dialog.j-task [name=repository] option')
    choices.first.wait_for(state='attached')
    assert set(choices.all_text_contents()) == {'alice/demo', 'alice/draft'}
    member.keyboard.press('Escape')
    commit = api(path+'commit', edit, user, 201)['commit_id']
    assert git('-C', bare, 'show', '-s', '--format=%an', commit) == 'alice'
    role(None)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        changes = [json.loads(e) for e, in db.execute("SELECT event FROM audit_log WHERE event LIKE '%organization.role%' ORDER BY id")]
        assert [(e['previous'], e['role']) for e in changes] == [
            (None, 'guest'), ('guest', None), (None, 'team_only'), ('team_only', 'reporter'),
            ('reporter', 'developer'), ('developer', None)]
        assert all(e['actor'] == manager and e['user_id'] == alice and e['organization_id'] == org for e in changes)
    print('Organization roles: three locales, superadmin session, cancelled changes, stale revision and audit OK')
    api(path+'branches', token=user, status=403)
    api(path+'tags', token=user, status=403)
    api(path+'commit', dict(edit, branch='late'), user, 403)
    member.goto(base + '/#/r/shared~code')
    member.reload()
    expect(view.get_by_text(m['repositoryNotFound'], exact=True)).to_be_visible()
    print('Repository discovery: org role changes, public/internal, code-only access, three locales and token scope OK')
    check_collaborators(directory, base, page, member, admin, user, ids['code'], endpoint, alice)

    # A restored database can predate the namespace collision checks. Even a
    # matching organization owner role must not unlock personal project APIs.
    personal = dict(owner='alice', repository='demo', title='personal only')
    tid = api('tasks', personal, user, 201)['id']
    rid = api(f'tasks/{tid}/runs', {}, user, 201)['id']
    iid = api('repositories/alice/demo/issues', dict(title='personal issue'), user, 201)['id']
    pr = dict(personal, source_branch='legacy-collision')
    pid = api('pull-requests', pr, user, 201)['id']
    allocated = api('models', token=user)['items']
    assert any(row['scope'] == 'personal:' + alice for row in allocated)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO organizations(id,name,slug) VALUES('legacy','Legacy','alice')")
        db.execute("INSERT INTO organization_memberships VALUES('legacy',?,'owner')", (alice,))
    try:
        snapshot = api('bootstrap', token=user)
        assert all(not row['project_access'] for row in snapshot['repositories'])
        assert not any(snapshot[key] for key in ['tasks', 'pullRequests', 'runs', 'models'])
        for key in ['tasks', 'pull-requests', 'runs', 'models']:
            assert not api(key, token=user)['items']
        for route in ('tasks/'+tid, 'runs/'+rid, 'issues/'+iid, 'pull-requests/'+pid,
                      'repositories/alice/demo/issues', 'repositories/alice/demo/models',
                      'repositories/alice/demo/coding-options'):
            api(route, token=user, status=403)
        api('repositories', dict(owner='alice', name='collision'), user, 403)
        api('tasks', personal, user, 403)
        api('pull-requests', dict(pr, source_branch='other'), user, 403)
        api('pull-requests/'+pid, dict(action='close', expected_revision=0), user, 403, method='PATCH')
    finally:
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute("DELETE FROM organization_memberships WHERE organization_id='legacy'")
            db.execute("DELETE FROM organizations WHERE id='legacy'")
    assert api('tasks/'+tid, token=user)['id'] == tid
    assert api('bootstrap', token=user)['models'] == allocated
    print('Legacy organization collision: personal listings, detail and mutations isolated OK')


def check_team_editor(page, base, admin, user, org, alice, repo):
    path = f'admin/organizations/{org}/teams'
    url = base + '/api/v1/' + path
    card = page.get_by_role('group', name='shared', exact=True)
    form = card.locator('form:has(select[name=team_id])')
    member = form.get_by_role('checkbox', name='@alice', exact=True)
    grant = form.get_by_role('combobox', name='shared/code', exact=True)
    submit = form.locator('[type=submit]')

    def confirm():
        page.once('dialog', lambda d: d.accept())
        submit.click()

    def visible():
        return [(r['can_push'], r['project_access']) for r in api('bootstrap', token=user)['repositories'] if r['id'] == repo]

    card.get_by_role('button', name=m['orgTeams']).click()
    field = form.locator('[name=name]')
    field.fill('..')
    expect(submit).to_be_disabled()
    field.fill('writers')
    member.check()
    grant.select_option('read')
    page.once('dialog', lambda d: d.dismiss())
    submit.click()
    assert api(path, token=admin)['items'] == []
    with page.expect_response(url) as created:
        confirm()
    assert created.value.status == 200 and 'no-store' in created.value.headers['cache-control']
    state = created.value.json()
    assert state == api(path, token=admin) and visible() == [(False, False)]
    expect(form.get_by_role('status')).to_have_text(m['teamSaved'].format('writers'))
    page.reload()
    card.get_by_role('button', name=m['orgTeams']).click()
    for lang, width in [('zh-CN', 390), ('zh-TW', 360), ('en', 1440)]:
        page.set_viewport_size(dict(width=width, height=844))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        catalog = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        expect(form.get_by_text(catalog['teamPolicy'], exact=True)).to_be_visible()
        expect(member).to_be_checked()
        expect(grant).to_have_value('read')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')

    # A competing edit invalidates this confirmation; the UI must require a fresh read.
    grant.select_option('write')
    changed = dict(team_id=state['items'][0]['id'], name='writers', user_ids=[alice], grants=[],
                   expected_revision=state['revision'])
    api(path, changed, admin, method='PUT')
    with page.expect_response(url) as stale:
        confirm()
    assert stale.value.status == 409 and not visible()
    expect(card.get_by_role('alert')).to_have_text(catalog['teamChanged'])
    card.get_by_role('button', name=catalog['teamReload']).click()
    expect(grant).to_have_value('')

    # Commit a real PUT but drop its receipt. Reload must recover without a second PUT.
    calls = []

    def lost(route):
        calls.append(route.request.method)
        if route.request.method == 'PUT':
            assert route.fetch().status == 200
            route.abort()
        else:
            route.continue_()

    grant.select_option('write')
    page.route(url, lost)
    try:
        confirm()
        expect(card.get_by_role('alert')).to_have_text(catalog['teamUnknown'])
        expect(submit).to_have_count(0)
        card.get_by_role('button', name=catalog['teamReload']).click()
        expect(grant).to_have_value('write')
        assert calls == ['PUT', 'GET'] and visible() == [(True, False)]
    finally:
        page.unroute(url, lost)

    # Even a correct target and revision cannot authenticate a partial directory.
    def partial(route):
        response = route.fetch()
        assert response.status == 200
        route.fulfill(response=response, json=dict(response.json(), repositories=[]))

    page.route(url, partial, times=1)
    form.get_by_role('button', name=catalog['teamClearGrants']).click()
    confirm()
    expect(card.get_by_role('alert')).to_have_text(catalog['teamUnknown'])
    card.get_by_role('button', name=catalog['teamReload']).click()
    expect(grant).to_have_value('')
    assert not visible()
    form.get_by_role('button', name=catalog['teamClearMembers']).click()
    with page.expect_response(url) as saved:
        confirm()
    assert saved.value.status == 200 and not visible()
    expect(member).not_to_be_checked()
    expect(grant).to_have_value('')
    page.set_viewport_size(dict(width=375, height=812))
    card.get_by_role('button', name=catalog['orgMembers']).click()
    print('Team UI: create, reload, three locales, stale edits, lost receipt, clear and member readback OK')


def check_team_signatures(base, page, member, admin, user, alice):
    org = api('organizations', dict(name='Quality', slug='quality'), admin, 201)['id']
    repo = api('repositories', dict(owner='quality', name='library', visibility='private'), admin, 201)['repository']
    roles = f'admin/organizations/{org}/members'
    teams = f'admin/organizations/{org}/teams'
    api(roles, dict(user_id=alice, role='team_only', expected_revision=api(roles, token=admin)['revision']), admin)
    grant = dict(name='reviewers', team_id=None, user_ids=[alice], grants=[dict(repository_id=repo['id'], role='read')],
                 expected_revision=api(teams, token=admin)['revision'])
    roster = api(teams, grant, admin, method='PUT')
    code = 'repositories/quality/library/'
    policy = code+'path-approvals'
    rule = 'src/ @quality/reviewers'
    page.set_viewport_size(dict(width=1440, height=900))
    page.goto(base + '/#/r/quality~library/settings')
    page.reload()
    page.locator('select:has(option[value="zh-TW"])').first.select_option('zh-CN')
    field = page.locator('#repo-policy textarea')
    save = page.locator('#repo-policy').get_by_role('button', name=m['saveChanges'], exact=True)
    for bad in ('src/ @other/reviewers', rule+'/nested'):
        field.fill(bad)
        save.click()
        expect(page.locator('#repo-policy [role=alert]')).to_have_text(m['errors']['invalid value: path approval rules'])
    field.fill(rule)
    save.click()
    expect(page.get_by_text(m['pathPolicySaved'], exact=True)).to_be_visible()
    page.reload()
    expect(field).to_have_value(rule)
    initial = dict(branch='main', expected_head='', initialize=True, message='Seed',
                   changes=[dict(path='src/lib.txt', content='before\n', create_only=True)])
    target = api(code+'commit', initial, admin, 201)['commit_id']
    change = dict(branch='topic', expected_head=target, create_from='main', message='Edit',
                  changes=[dict(path='src/lib.txt', content='after\n')])
    source = api(code+'commit', change, admin, 201)['commit_id']
    pr = api('pull-requests', dict(owner='quality', repository='library', title='Private review title',
                                   source_branch='topic'), admin, 201)['id']
    url = base + '/#/team-approval/' + pr
    endpoint = base + '/api/v1/pull-requests/' + pr + '/team-approval'
    page.goto(base + '/#/pr/' + pr)
    copy = page.get_by_role('button', name=m['copyTeamLink'], exact=True)
    page.evaluate('Object.defineProperty(navigator,"clipboard",{value:{writeText:t=>window.savedLink=t},configurable:true})')
    copy.click()
    assert page.evaluate('window.savedLink') == url
    page.evaluate('Object.defineProperty(navigator,"clipboard",{value:undefined,configurable:true})')
    copy.click()
    expect(page.get_by_text(url, exact=True)).to_be_visible()
    requests = []

    def watch(req):
        if '/api/v1/pull-requests/' + pr in req.url:
            requests.append((req.method, req.url))

    member.on('request', watch)
    member.goto(url)
    member.reload()
    for lang, width in [('en', 1440), ('zh-TW', 360), ('zh-CN', 390)]:
        member.set_viewport_size(dict(width=width, height=844 if width < 500 else 900))
        member.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        catalog = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        sign = member.get_by_role('button', name=catalog['signTeamApproval'], exact=True)
        expect(sign).to_be_visible()
        assert sign.bounding_box()['height'] >= 44
        for value in (source, target, catalog['teamOneSigner']):
            expect(member.get_by_text(value, exact=True)).to_be_visible()
        expect(member.locator('.j-diff-file').first).to_be_visible()
        expect(member.locator('.j-review-actions')).to_have_count(0)
        expect(member.get_by_text('Private review title')).to_have_count(0)
        assert member.evaluate('document.documentElement.scrollWidth <= innerWidth')
    assert requests and all(r == ('GET', endpoint) for r in requests)
    api(policy, dict(revision=1, rules=rule+'\nsrc/ @admin'), admin, method='PUT')
    requests.clear()
    with member.expect_response(endpoint) as stale:
        sign.click()
    assert stale.value.status == 409
    expect(member.get_by_text(m['teamApprovalStale'])).to_be_visible()
    expect(sign).to_be_visible()
    assert requests == [('POST', endpoint), ('GET', endpoint)]

    seen = api('pull-requests/'+pr+'/team-approval', token=user)['assignment_revision']

    def lost(route):
        assert route.request.post_data_json == dict(expected_revision=0, policy_revision=2,
                                                    assignment_revision=seen, source_oid=source, target_oid=target)
        assert route.fetch().status == 200
        route.abort()

    requests.clear()
    member.route(endpoint, lost, times=1)
    sign.focus()
    sign.press('Enter')
    expect(member.get_by_text(m['teamApprovalUnknown'])).to_be_visible()
    signed = m['teamSignedBy'].format('alice')
    expect(member.get_by_text(signed, exact=True)).to_be_visible()
    assert requests == [('POST', endpoint), ('GET', endpoint)]
    member.reload()
    expect(member.get_by_text(signed, exact=True)).to_be_visible()
    expect(sign).to_have_count(0)
    page.reload()
    expect(page.get_by_text(signed, exact=True)).to_be_visible()
    expect(page.get_by_text(m['awaitingSignature'], exact=True)).to_have_count(1)
    change = dict(grant, team_id=roster['items'][0]['id'], expected_revision=roster['revision'])
    revoked = api(teams, dict(change, grants=[]), admin, method='PUT')
    member.get_by_role('button', name=m['refreshDiff'], exact=True).click()
    expect(member.get_by_text(m['accessDenied'], exact=True)).to_be_visible()
    expect(member.locator('.j-diff-file')).to_have_count(0)
    expect(sign).to_have_count(0)
    member.remove_listener('request', watch)
    api('pull-requests/'+pr+'/team-approval', token=user, status=403)
    api(teams, dict(change, expected_revision=revoked['revision']), admin, method='PUT')
    member.reload()
    expect(sign).to_be_visible()
    expect(member.get_by_text(signed, exact=True)).to_have_count(0)
    sign.click()
    expect(member.get_by_text(signed, exact=True)).to_be_visible()
    page.reload()
    expect(page.get_by_text(signed, exact=True)).to_be_visible()
    with page.expect_response(endpoint.removesuffix('team-approval')+'merge') as merge:
        page.get_by_role('button', name=m['approveAndMerge']).click()
    assert merge.value.status == 200
    page.reload()
    assert api('pull-requests/'+pr, token=admin)['state'] == 'merged'
    assert api(code+'blob?path=src/lib.txt', token=user)['content'] == 'after\n'
    print('Team signature UI: shared link, three locales, keyboard, stale/lost receipt, revocation, re-sign and merge OK')


def check_collaborators(directory, base, page, member, admin, user, repo, org, alice):
    path = f'repositories/{repo}/members'
    url = base + '/api/v1/' + path
    settings = base + '/#/r/shared~code/settings'
    initial = api(path, token=admin)
    assert initial['items'] == [] and initial['can_assign_admin']
    request = dict(username='alice', role='read', expected_revision=initial['revision'])
    for actor in (user, fixture['STATIC']):
        api(path, token=actor, status=403)
        api(path, request, actor, 403)
    api(path, dict(request, role='owner'), admin, 400)
    for name in ('admin', 'missing', 'ALICE'):
        api(path, dict(request, username=name), admin, 404)
    page.goto(settings)
    page.reload()
    card = page.get_by_role('region', name=m['repoMembers'])
    card.locator('[name=username]').fill('alice')
    added = api(path, request, admin)
    removed = api(path, dict(request, role='none', expected_revision=added['revision']), admin)
    assert removed['items'] == [] and removed['revision'] != initial['revision']
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(url) as conflict:
        card.locator('[type=submit]').click()
    assert conflict.value.status == 409
    expect(card.get_by_role('alert')).to_have_text(m['orgRefresh'])
    card.get_by_role('button', name=m['refresh'], exact=True).click()

    def grant(lang, role):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        catalog = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        form = page.get_by_role('region', name=catalog['repoMembers'])
        expect(form.get_by_text(catalog['repoGrantInfo'])).to_be_visible()
        if role == 'read':
            form.locator('[name=username]').fill('alice')
        else:
            form.get_by_text('@alice', exact=True).click()
        form.locator('[name=role]').select_option(role)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        dialogs = []
        page.once('dialog', lambda d: (dialogs.append(d.message), d.dismiss()))
        form.locator('[type=submit]').click()
        assert '@alice' in dialogs[0] and 'shared/code' in dialogs[0]
        page.once('dialog', lambda d: d.accept())
        with page.expect_response(url) as changed:
            form.locator('[type=submit]').click()
        assert changed.value.status == 200 and 'no-store' in changed.value.headers['cache-control']
        expect(form.get_by_role('status')).to_have_text(catalog['orgSaved'].format('alice'))
        assert api(path, token=admin) == changed.value.json()
        visible = [r for r in api('bootstrap', token=user)['repositories'] if r['id'] == repo]
        if role == 'none':
            assert visible == []
        else:
            current, = visible
            assert not current['project_access'] and current['can_push'] == (role != 'read')
            assert current['can_manage_members'] == (role == 'admin')

    grant('en', 'read')
    api('repositories/shared/code/branches', token=user)
    api(path, token=user, status=403)
    grant('zh-TW', 'admin')
    member.goto(settings)
    member.reload()
    delegated = member.get_by_role('region', name=m['repoMembers'])
    expect(delegated.get_by_role('button').filter(has_text='@alice')).to_be_disabled()
    expect(member.get_by_text(m['agentModels'], exact=True)).to_have_count(0)
    expect(delegated.locator('option[value=admin]')).to_have_count(0)
    for route in ('models', 'issues', 'path-approvals'):
        api('repositories/shared/code/' + route, token=user, status=403)
    current = api(path, token=user)
    assert not current['can_assign_admin'] and len(current['items']) == 1
    expect(member.locator('#repo-access')).to_have_count(0)
    api(f'repositories/{repo}/visibility', dict(visibility='public', expected_revision=current['revision']), user, 403)
    change = dict(username='bob', role='write', expected_revision=current['revision'])
    api(path, dict(change, username='alice'), user, 403)
    api(path, dict(change, role='admin'), user, 403)
    delegated.locator('[name=username]').fill('bob')
    delegated.locator('[name=role]').select_option('write')
    member.once('dialog', lambda d: d.accept())
    with member.expect_response(url) as changed:
        delegated.locator('[type=submit]').click()
    assert changed.value.status == 200
    stale = dict(change, role='none', expected_revision=changed.value.json()['revision'])
    revision = api(org, token=admin)['revision']
    org_role = api(org, dict(user_id=alice, role='developer', expected_revision=revision), admin)
    api(path, stale, user, 409)
    current = api(path, token=user)
    assert current['items'][0] == dict(username='alice', role='admin', inherited='write')
    api(path, dict(stale, expected_revision=current['revision']), user)
    api(org, dict(user_id=alice, role='none', expected_revision=org_role['revision']), admin)
    page.reload()
    grant('zh-CN', 'none')
    api(path, token=user, status=403)
    api(path, change, user, 403)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        events = [json.loads(e) for e, in db.execute("SELECT event FROM audit_log WHERE event LIKE '%repository.role%' ORDER BY id")]
        assert [(e['previous'], e['role']) for e in events] == [('none', 'read'), ('read', 'none'), ('none', 'read'),
                                                              ('read', 'admin'), ('none', 'write'), ('write', 'none'), ('admin', 'none')]
        assert all(e['repository_id'] == repo for e in events) and events[4]['actor'] == alice
    owned = next(r for r in api('repositories', token=user)['items'] if r['owner'] == 'alice' and r['name'] == 'demo')
    own = f"repositories/{owned['id']}/members"
    snapshot = api(own, token=user)
    assert owned['can_manage_members'] and snapshot['can_assign_admin'] and snapshot['items'] == []
    api(own, dict(request, expected_revision=snapshot['revision']), user, 404)
    api(own, dict(change, role='admin', expected_revision=initial['revision']), user, 409)
    appointed = api(own, dict(change, role='admin', expected_revision=snapshot['revision']), user)
    assert appointed['items'] == [dict(username='bob', role='admin', inherited='none')]
    assert api(own, dict(change, role='none', expected_revision=appointed['revision']), user)['items'] == []
    public = next(r for r in api('repositories', token=user)['items'] if r['owner'] == 'bob' and r['name'] == 'docs')
    public_path = f"repositories/{public['id']}/members"
    state = api(public_path, token=admin)
    public_change = dict(request, role='write', expected_revision=state['revision'])
    state = api(public_path, public_change, admin)
    assert state['items'] == [dict(username='alice', role='write', inherited='read')]
    api(public_path, dict(request, role='none', expected_revision=state['revision']), admin)
    assert public in api('repositories', token=user)['items']
    print('Repository grants: trilingual mobile, direct and inherited access, delegation, stale revisions and audit OK')
    check_visibility_changes(directory, base, page, admin, user, repo, owned['id'], alice)


def check_visibility_changes(directory, base, page, admin, user, repo, personal, alice):
    members = f'repositories/{repo}/members'
    path = f'repositories/{repo}/visibility'
    endpoint = base + '/api/v1/' + path
    before = api(members, token=admin)
    assert before['visibility'] == 'private' and not before['items']
    request = dict(expected_revision=before['revision'], visibility='public')
    for token, status in [(None, 401), (user, 403), (fixture['STATIC'], 403)]:
        api(path, request, token, status)
    api(path, dict(request, visibility='unlisted'), admin, 400)
    api(path, dict(request, visibility='private'), admin, 409)
    api(path, dict(request, owner='alice'), admin, 422)
    yours = f'repositories/{personal}'
    own = api(yours + '/members', token=user)
    api(yours + '/visibility', request, user, 409)
    for value in ('internal', 'private'):
        own = api(yours + '/visibility', dict(visibility=value, expected_revision=own['revision']), user)
        assert own['visibility'] == value

    chunks = ROOT / 'web/dist/_next/static/chunks'
    script, = [p.name for p in chunks.glob('*.js') if b'repo-policy' in p.read_bytes()]
    assert script not in (ROOT / 'web/dist/index.html').read_text(encoding='utf8')
    chunk_url = base + '/_next/static/chunks/' + script + '*'
    page.route(chunk_url, lambda r: r.fulfill(status=404, body=''))
    page.reload()
    alert = page.get_by_role('alert').filter(has_text=m['pageLoadFailed'])
    expect(alert).to_be_visible(timeout=10000)
    page.unroute(chunk_url)
    panel = page.locator('#repo-access')
    expect(panel).to_be_visible()
    page.route(base + '/api/v1/repositories/shared/code/models', lambda r: r.fulfill(status=503, json={}), times=1)
    alert.get_by_role('button').click()
    models = page.locator('#repo-models')
    models.get_by_role('button', name=m['retry'], exact=True).click()
    expect(models.locator('select').first).to_be_enabled()
    nav = page.get_by_role('navigation', name=m['repositorySettings'])
    nav.get_by_role('button', name=m['visibility'], exact=True).click()
    expect(panel).to_be_focused()
    assert panel.bounding_box()['y'] >= 55

    # Returning to private must not revive stale visibility or member confirmations.
    shared = api(path, request, admin)
    hidden = api(path, dict(visibility='private', expected_revision=shared['revision']), admin)
    assert hidden['revision'] != before['revision']
    api(members, dict(username='alice', role='read', expected_revision=before['revision']), admin, 409)
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(endpoint) as stale:
        panel.get_by_role('button', name=m['terms']['internal']).click()
    assert stale.value.status == 409 and stale.value.json()['error'] == 'repository_visibility_changed'
    card = page.locator('#repo-members')
    expect(card.get_by_role('alert')).to_have_text(m['visibilityRefresh'])
    expect(panel).to_have_count(0)
    card.get_by_role('button', name=m['refresh'], exact=True).click()
    for lang, value, width in [('en', 'internal', 360), ('zh-TW', 'public', 960), ('zh-CN', 'private', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        catalog = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        label = catalog['terms'][value]
        switch = panel.get_by_role('button', name=label, exact=True)
        dialogs = []
        page.once('dialog', lambda d, log=dialogs: (log.append(d.message), d.dismiss()))
        switch.click()
        warning = catalog['visibilityPrivate' if value == 'private' else 'visibilityShared']
        assert warning in dialogs[0] and 'shared/code' in dialogs[0]
        expect(switch).to_have_attribute('aria-pressed', 'false')
        page.once('dialog', lambda d: d.accept())
        with page.expect_response(endpoint) as changed:
            switch.click()
        assert changed.value.status == 200 and changed.value.json() == api(members, token=admin)
        expect(switch).to_have_attribute('aria-pressed', 'true')
        expect(panel.get_by_role('status')).to_have_text(catalog['visibilitySaved'].format(label))
        expect(page.locator('#view h1 + .j-chip')).to_have_text(label)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        api('repositories/shared/code/branches', token=user, status=403 if value == 'private' else 200)
        api('repositories/shared/code/branches', status=401)
        api('repositories/shared/code/issues', token=user, status=403)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        events = [json.loads(e) for e, in db.execute("SELECT event FROM audit_log WHERE json_valid(event) AND json_extract(event,'$.event')='repository.visibility' ORDER BY id")]
        assert [e['visibility'] for e in events] == ['internal', 'private', 'public', 'private', 'internal', 'public', 'private']
        assert all(e['repository_id'] == personal and e['actor'] == alice for e in events[:2])
        assert all(e['repository_id'] == repo for e in events[2:])
        assert events[-1]['revision'] == changed.value.json()['revision']
    print('Visibility: owner vs delegate, shared revision, audit, mobile locales, deferred settings and retry OK')


def check_code_refs(bare, git, path, user, head):
    # Keep the checkpoint disconnected from the branch graph, even by name.
    def run(*args):
        return git('-C', bare, *args)

    private = run('commit-tree', head + '^{tree}', '-m', 'unpublished')
    hidden = 'refs/jewel/runs/private'
    run('update-ref', hidden, private)
    run('symbolic-ref', 'refs/heads/alias', hidden)
    run('symbolic-ref', 'refs/tags/alias', hidden)
    assert api(path+'tags', token=user) == dict(items=[], more=False)
    run('update-ref', 'refs/replace/' + head, private)
    assert [b['name'] for b in api(path+'branches', token=user)['items']] == ['main']
    for ref in ('main', 'refs/heads/main', head):
        item, = api(path+'commits?ref_name='+ref, token=user)['items']
        assert item['id'] == head and item['subject'] == 'shared seed'
        assert 'shared text' in api(path+'blob?path=shared.txt&ref_name='+ref, token=user)['content']
    for ref in (hidden, private, private[:12], 'jewel/runs/private', 'alias', 'refs/tags/alias', 'main~0',
                'refs/replace/'+head, run('rev-parse', head+'^{tree}'), run('rev-parse', head+':shared.txt')):
        for route in ('tree?', 'blob?path=shared.txt&', 'commits?'):
            api(path+route+'ref_name='+ref, token=user, status=400)
    api(path+'search', dict(branch='alias', expected_head=private, query='shared'), user, 409)
    run('update-ref', '-d', 'refs/replace/' + head)
    run('symbolic-ref', '--delete', 'refs/tags/alias')
    run('symbolic-ref', '--delete', 'refs/heads/alias')
    print('Code reads: direct refs, exact commits, hidden checkpoints, aliases and replace refs OK')


def check_compose_digest(browser, directory, admin):
    base = api.__globals__['base']
    identity = api('auth/me', token=admin)['identity']
    assert identity['is_superadmin'] and identity['user']['username'] == 'admin'
    api('repositories', dict(owner='admin', name='digest'), admin, 201)
    target = api('servers', dict(name='deploy', role='deploy', host='localhost', user='demo', region='east'), admin, 201)['id']
    repository = 'registry.example.org/acme/' + 'service' * 32
    prefix = repository + '@sha256:'
    images = dict(service='frontend', image=prefix + 'a' * 64, rollback_image=prefix + 'b' * 64)
    updated = dict(images, image=prefix + 'c' * 64)

    def policy(refs, head=''):
        health = dict(kind='http', host='127.0.0.1', port=8080, path='/healthz')
        deploy = dict(refs, strategy='compose_digest', require_approval=True, timeout_seconds=60,
                      project_dir='/srv/digest', project_name='digest', compose_file='compose.yml',
                      health=health, rollback_health=health)
        config = json.dumps(dict(deploy=deploy)) + '\n'
        change = dict(path='.jewel/jewel.yml', content=config, create_only=not head)
        branch = dict(branch='candidate', create_from='main') if head else dict(branch='main', initialize=True)
        body = dict(branch, expected_head=head, message='Pin Compose images', changes=[change])
        revision = api('repositories/admin/digest/commit', body, admin, 201)['commit_id']
        return dict(branch='main', revision=revision, server_id=target, config_digest=hashlib.sha256(config.encode()).hexdigest())

    pin = policy(images)
    task = api('tasks', dict(owner='admin', repository='digest', title='Review Compose images'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    path = f'runs/{run}/release'
    binding = base + '/api/v1/' + path
    preview = binding + '/preview'
    # Simulate readiness and capabilities locally. Nothing is dispatched to a node.
    node = dict(os='linux', arch='x86_64', docker=True, compose_preflight=1, deployment_policy=1, port_audit=1)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE servers SET host_key_confirmed=1,status='ready' WHERE id=?", (target,))
        db.execute('INSERT INTO server_probes(server_id,last_probe) VALUES(?,?)', (target, json.dumps(dict(node=node))))

    storage = dict(cookies=[], origins=[dict(origin=base, localStorage=[dict(name='jewel_token', value=admin)])])
    context = browser.new_context(storage_state=storage, viewport=dict(width=360, height=844))
    page = context.new_page()
    errors, writes = [], []
    page.on('pageerror', lambda e: errors.append(str(e)))
    page.on('request', lambda r: writes.append(r.post_data_json) if r.url == binding and r.method == 'POST' else None)
    page.goto(base + '/#/run/' + run)
    language = page.locator('select:has(option[value="zh-TW"])').first
    language.select_option('zh-CN')
    choice = page.get_by_label(m['selectDeployTarget'], exact=True)
    submit = page.get_by_role('button', name=m['bindDeployTarget'], exact=True)
    refresh = page.get_by_role('button', name=m['refreshReleasePreview'], exact=True)
    summary = page.get_by_role('region', name=m['releasePreview'], exact=True)
    with page.expect_response(preview) as legacy:
        choice.press('ArrowDown')
    assert legacy.value.status == 409 and 'compose_digest_unavailable' in legacy.value.json()['error']
    expect(choice).to_have_value(target)
    expect(refresh).to_be_enabled()
    expect(submit).to_be_disabled()
    expect(summary).to_have_count(0)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('UPDATE server_probes SET last_probe=? WHERE server_id=?',
                   (json.dumps(dict(node=dict(node, compose_digest=1))), target))

    def review(expected, refs):
        with page.expect_response(preview) as result:
            refresh.press('Enter')
        assert result.value.status == 200 and 'no-store' in result.value.headers['cache-control']
        plan = result.value.json()
        assert plan['strategy'] == 'compose_digest' and plan['require_approval'] is True
        assert plan['digest_images'] == refs and plan['expected'] == expected
        expect(summary).to_contain_text(expected['revision'][:12])
        expect(submit).to_be_enabled()
        return plan

    plan = review(pin, images)
    assert api(path, dict(server_id=target, require_approval=True), admin, 409)['code'] == 'release_preview_changed'
    fields = [('service', 'releaseService'), ('image', 'releaseNewImage'), ('rollback_image', 'releaseRollbackImage')]
    for locale in ('en', 'zh-TW', 'zh-CN'):
        words = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        language.select_option(locale)
        panel = page.get_by_role('region', name=words['releasePreview'], exact=True)
        approval = page.get_by_role('checkbox', name=words['requireDeploymentApproval'], exact=True)
        for width in (360, 390, 1440):
            page.set_viewport_size(dict(width=width, height=900 if width == 1440 else 844))
            expect(panel.get_by_role('heading')).to_contain_text('Docker Compose')
            expect(panel).to_contain_text(words['releaseCacheOnly'])
            expect(panel).to_contain_text(words['releasePlanCounts'].format(1, 1, 60))
            expect(panel).to_contain_text(words['releaseForcedApproval'])
            for key, label in fields:
                value = panel.locator('p').filter(has_text=words[label]).locator('code')
                expect(value).to_have_text(images[key])
                expect(value).to_be_visible()
            expect(approval).to_be_checked()
            expect(approval).to_be_disabled()
            expect(page.get_by_label(words['selectDeployTarget'], exact=True)).to_have_value(target)
            expect(page.get_by_label(words['releaseTransport'], exact=True)).to_have_value('relay')
            assert panel.evaluate('''el => document.documentElement.scrollWidth <= innerWidth &&
                [el, ...el.querySelectorAll('p')].every(p =>
                    p.scrollWidth <= p.clientWidth && p.scrollHeight <= p.clientHeight)'''), (locale, width)

    # A malformed refresh must also discard the last usable preview.
    invalid = [dict(require_approval=False), dict(strategy='compose'), dict(steps=2), dict(rollback_steps=0),
               dict(digest_images=None), dict(digest_images=dict(images, service='-invalid')),
               dict(digest_images=dict(images, extra='unreviewed')),
               dict(digest_images=dict(service=images['service'], image=images['image'])),
               dict(digest_images=dict(images, image=repository + ':latest')),
               dict(digest_images=dict(images, rollback_image=images['rollback_image'][:-1])),
               dict(digest_images=dict(images, rollback_image=images['image'])),
               dict(digest_images=dict(images, rollback_image=images['rollback_image'].replace('acme/', 'other/')))]
    for change in invalid:
        page.route(preview, lambda route, *, bad=dict(plan, **change): route.fulfill(json=bad), times=1)
        with page.expect_response(preview) as response:
            refresh.press('Enter')
        assert response.value.json() == dict(plan, **change)
        expect(page.get_by_role('alert').filter(has_text=m['releaseEstimateFailed'])).to_be_visible()
        expect(summary).to_have_count(0)
        expect(submit).to_be_disabled()
    assert not writes
    api(path, token=admin, status=404)
    review(pin, images)
    # Advance only the fixture's bare default branch after the administrator reviewed it.
    current = policy(updated, pin['revision'])
    subprocess.run(['git', 'update-ref', 'refs/heads/main', current['revision'], pin['revision']],
                   cwd=directory / 'repos/admin/digest.git', check=True)
    page.set_viewport_size(dict(width=390, height=844))
    page.get_by_label(m['releaseTransport'], exact=True).press('Tab')
    expect(submit).to_be_focused()
    with page.expect_response(binding) as stale:
        page.keyboard.press('Enter')
    assert stale.value.status == 409 and stale.value.json()['code'] == 'release_preview_changed'
    expect(page.get_by_role('alert').filter(has_text=m['releasePreviewChanged'])).to_be_visible()
    expect(summary).to_have_count(0)
    expect(submit).to_be_disabled()
    api(path, token=admin, status=404)
    review(current, updated)
    expect(summary.get_by_text(updated['image'], exact=True)).to_be_visible()
    expect(summary.get_by_text(updated['rollback_image'], exact=True)).to_be_visible()
    expect(summary.get_by_text(images['image'], exact=True)).to_have_count(0)
    with page.expect_response(binding) as bound:
        submit.press('Enter')
    assert bound.value.status == 200
    receipt = bound.value.json()
    assert receipt['run_id'] == run and receipt['server_id'] == target and receipt['phase'] == 'bound'
    assert receipt['require_approval'] is True and receipt['config_digest'] == current['config_digest']
    assert receipt['transport'] == 'relay' and receipt['deployment_id'] is None
    notice = page.get_by_text(m['deployAfterApproval'].format('deploy · east'), exact=True)
    expect(notice).to_be_visible()
    with page.expect_response(binding) as reread:
        page.reload()
    assert reread.value.request.method == 'GET' and reread.value.json() == receipt == api(path, token=admin)
    expect(notice).to_be_visible()
    expect(submit).to_have_count(0)
    assert writes == [dict(server_id=target, expected=p, require_approval=True) for p in (pin, current)]
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        (event,), = db.execute("""SELECT event FROM audit_log WHERE event->>'$.event'='release.bound'
                                  AND event->>'$.run_id'=?""", (run,)).fetchall()
    audit = json.loads(event)
    assert audit['actor'] == identity['user']['id'] and audit['digest_images'] == updated
    assert audit['require_approval'] is True and audit['config_digest'] == current['config_digest']
    assert not errors, errors
    context.close()
    print('Compose digest: original admin, 3 locales x 360/390/1440, full refs, keyboard, forced approval, '
          f'old node, {len(invalid)} invalid previews, missing/stale pin 409, binding, reload and audit OK')


def check_registry_pulls(browser, directory, admin, extra_secrets):
    from registry_fixture import registry_peer

    base = api.__globals__['base']
    endpoint = base + '/api/v1/admin/registry-pulls'
    storage = dict(cookies=[], origins=[dict(origin=base, localStorage=[dict(name='jewel_token', value=admin)])])
    errors, writes, reads = [], [], []
    with registry_peer(directory, fixture['Provider'], extra_secrets) as peer:
        peer.save(api, admin)
        context = browser.new_context(storage_state=storage, viewport=dict(width=390, height=844))
        page = context.new_page()
        page.on('pageerror', lambda e: errors.append(type(e).__name__))
        page.on('request', lambda r: (writes if r.method == 'POST' else reads).append(r.url)
                if r.url.startswith(endpoint) else None)
        page.goto(base + '/#/servers')
        page.locator('a[href="#/servers/registries"]').press('Enter')
        start = page.locator(f'[data-registry-pull="{peer.repository}"]')
        dialog = page.locator('#registry-pull-dialog[open]')
        field = dialog.locator('#registry-pull-digest')
        confirm = dialog.locator('#registry-pull-confirm')
        panel = page.locator('#registry-pulls')

        def review(words=m):
            start.press('Enter')
            expect(field).to_be_focused()
            expect(dialog.locator('select')).to_have_value(peer.server_id)
            for invalid in ['latest', peer.digest.upper(), peer.digest[:-1]]:
                field.fill(invalid)
                expect(dialog.locator('#registry-pull-next')).to_be_disabled()
            field.fill(peer.digest)
            field.press('Enter')
            expect(dialog.get_by_text(words['registryPullSend'], exact=True)).to_be_visible()
            for value in (peer.server_id, peer.name, peer.repository, peer.digest):
                expect(dialog.get_by_text(value, exact=True)).to_be_visible()
            assert dialog.evaluate('el => el.scrollWidth <= el.clientWidth && document.documentElement.scrollWidth <= innerWidth')
            return dialog.locator('code').last.inner_text()

        for locale, width in [('en', 360), ('zh-TW', 1440), ('zh-CN', 390)]:
            words = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
            page.set_viewport_size(dict(width=width, height=900 if width > 820 else 844))
            page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
            expect(start).to_have_text(words['registryPull'])
            review(words)
            if width < 820:
                assert min(start.bounding_box()['height'], confirm.bounding_box()['height']) >= 44
            page.keyboard.press('Escape')
            expect(dialog).to_have_count(0)
        assert not writes
        review()
        peer.save(api, admin)
        with page.expect_response(endpoint) as response:
            confirm.click()
        assert response.value.status == 409 and not peer.calls
        expect(panel.get_by_role('alert')).to_have_text(m['registryChanged'])
        page.locator('main').get_by_role('button', name=m['refresh'], exact=True).click()
        expect(start).to_be_enabled()

        def lose(route):
            assert route.request.method == 'POST' and route.fetch().status == 200
            route.abort()

        operation = review()
        detail = endpoint + '/' + operation
        result = panel.locator(f'[data-operation-id="{operation}"]')
        page.route(endpoint, lose, times=1)
        page.route(detail, lambda route: route.abort(), times=1)
        confirm.press('Enter')
        expect(result).to_have_attribute('data-state', 'unknown')
        expect(start).to_be_disabled()
        result.locator('[data-pull-read]').press('Enter')
        expect(result).to_have_attribute('data-state', 'verified')
        expect(result.get_by_text(peer.image, exact=True)).to_be_visible()
        assert reads.count(detail) == 2 and peer.calls == [('registry.pull', operation)]
        peer.mode = 'disconnect'
        second = review()
        confirm.click()
        pending = panel.locator(f'[data-operation-id="{second}"]')
        expect(pending).to_have_attribute('data-state', 'pending')
        page.reload()
        expect(result).to_have_attribute('data-state', 'verified')
        expect(pending).to_have_attribute('data-state', 'pending')
        expect(start).to_be_disabled()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        catalog = api('admin/registries', token=admin)
        api('admin/registries', dict(action='remove', repository=peer.repository, operation_id=str(uuid4()),
                                     expected_revision=catalog['revision']), admin)
        page.reload()
        expect(pending.locator('[data-pull-check]')).to_be_enabled()
        expect(start).to_have_count(0)
        peer.mode = 'failed'
        check = endpoint + '/' + second + '/check'
        page.route(check, lose, times=1)
        pending.locator('[data-pull-check]').press('Enter')
        expect(pending).to_have_attribute('data-state', 'failed')
        expect(pending.get_by_text(m['registryPullFailed'], exact=True)).to_be_visible()
        assert peer.calls == [('registry.pull', operation), ('registry.pull', second), ('registry.status', second)]
        peer.save(api, admin)
        page.reload()
        review()
        other = context.new_page()
        other.goto(base + '/readyz')
        other.evaluate('token => localStorage.setItem("jewel_token", token)', fixture['STATIC'])
        expect(page.get_by_text(m['superAdministratorAccessRequired'], exact=True)).to_be_visible()
        expect(dialog).to_have_count(0)
        expect(panel).to_have_count(0)
        assert writes == [endpoint, endpoint, endpoint, check] and not errors
        context.close()
    print('Pre-pull: keyboard, locales, cancel, CAS, lost POST and GET, pending refresh, status only and session switch OK')


def check_registries(browser, admin, extra_secrets):
    base = api.__globals__['base']
    path = 'admin/registries'
    endpoint = base + '/api/v1/' + path
    repository = 'ghcr.io/acme/' + 'site' * 32
    link = 'a[href="#/servers/registries"]'
    errors, writes, reads = [], [], []
    markers = [secrets.token_hex(19) for _ in range(4)]
    extra_secrets.extend(markers)
    initial = api('admin/members', dict(username='registry-reader'), admin, 201)['initial_password']
    reader = api('auth/login', dict(username='registry-reader', password=initial))['token']
    api('auth/change-password', dict(username='registry-reader', password=secrets.token_hex(18)), reader)

    def visit(token):
        storage = dict(cookies=[], origins=[dict(origin=base, localStorage=[dict(name='jewel_token', value=token)])])
        page = browser.new_context(storage_state=storage, viewport=dict(width=390, height=844)).new_page()
        page.on('pageerror', lambda e: errors.append(type(e).__name__))
        page.on('request', lambda req: (writes if req.method == 'POST' else reads).append(req.method)
                if req.url == endpoint else None)
        page.goto(base + '/#/servers')
        expect(page.get_by_text(m['connectOverSshToUseAServer'], exact=True)).to_be_visible()
        return page

    for actor in (fixture['STATIC'], reader):
        denied = visit(actor)
        expect(denied.locator(link)).to_have_count(0)
        denied.goto(base + '/#/servers/registries')
        expect(denied.get_by_text(m['superAdministratorAccessRequired'], exact=True)).to_be_visible()
        denied.context.close()
    assert not reads and not writes
    page = visit(admin)
    page.locator(link).press('Enter')
    dialog = page.locator('dialog[open]')
    address = dialog.get_by_placeholder('ghcr.io/acme/site')
    submit = dialog.locator('button[type=submit]')
    fields = dialog.locator('input[type=password]')
    card = page.locator(f'section[aria-label="{repository}"]')

    def button(key, words=m):
        return page.get_by_role('button', name=words[key], exact=True)

    def fill(index):
        expect(fields).to_have_count(2)
        for i in range(2):
            field = fields.nth(i)
            assert field.input_value() == '' and field.get_attribute('autocomplete') == 'new-password'
            field.fill(markers[index+i])

    def clean():
        expect(dialog).to_have_count(0)
        snapshot = page.evaluate('JSON.stringify([localStorage,sessionStorage,location.href,document.body.innerHTML,'
                                 'Array.from(document.querySelectorAll("input"), el => el.value)])')
        assert not any(marker in snapshot for marker in markers)

    for locale, width in [('en', 360), ('zh-TW', 1440), ('zh-CN', 390)]:
        words = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=900 if width > 820 else 844))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        expect(page.get_by_text(words['registryScope'], exact=True)).to_be_visible()
        add = button('registryAdd', words)
        add.press('Enter')
        expect(address).to_be_focused()
        address.fill(repository + ':latest')
        expect(submit).to_be_disabled()
        address.fill(repository)
        address.press('Enter')
        expect(dialog.locator('code')).to_have_text(repository)
        expect(fields.first).to_be_focused()
        fill(0)
        assert dialog.evaluate('el => el.scrollWidth <= el.clientWidth && document.documentElement.scrollWidth <= innerWidth')
        if width < 820:
            assert min(fields.first.bounding_box()['height'], submit.bounding_box()['height']) >= 44
        page.keyboard.press('Escape')
        clean()
    assert not writes
    add.click()
    address.fill(repository)
    submit.click()
    fill(0)
    fields.first.fill('bad:user')
    submit.click()
    expect(dialog.get_by_role('alert')).to_have_text(m['registryRules'])
    fill(0)
    assert not writes

    def lose(route):
        assert route.request.method == 'POST'
        reply = route.fetch()
        assert reply.status == 200
        route.abort()

    page.route(endpoint, lose, times=1)
    submit.click()
    saved = page.get_by_text(m['registrySaved'].format(repository), exact=True)
    expect(saved).to_be_visible()
    clean()
    page.reload()
    expect(card).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    add.click()
    address.fill(repository)
    expect(dialog.get_by_text(m['registryDuplicate'])).to_be_visible()
    expect(submit).to_be_disabled()
    page.keyboard.press('Escape')
    button('registryRotate').click()
    fill(2)

    def rotate():
        return api(path, dict(action='save', repository=repository, username=markers[0], secret=markers[1],
                              expected_revision=api(path, token=admin)['revision'], operation_id=str(uuid4())), admin)

    rotate()
    with page.expect_response(endpoint) as response:
        submit.click()
    assert response.value.status == 409
    expect(page.get_by_text(m['registryChanged'], exact=True)).to_be_visible()
    clean()
    page.locator('main').get_by_role('button', name=m['refresh'], exact=True).click()
    button('registryRotate').click()
    fill(2)

    def superseded(route):
        # A second real write wins before GET. The path and version changed,
        # but neither proves that the original request succeeded.
        assert route.fetch().status == 200
        rotate()
        route.abort()

    page.route(endpoint, superseded, times=1)
    submit.click()
    unknown = page.get_by_text(m['registryUnknown'].format(repository), exact=True)
    expect(unknown).to_be_visible()
    clean()
    with page.expect_request(endpoint) as request:
        button('registryCheck').press('Enter')
    assert request.value.method == 'GET'
    expect(button('registryCheck')).to_be_enabled()
    expect(button('registryRotate')).to_be_disabled()
    expect(unknown).to_be_visible()
    expect(saved).to_have_count(0)
    assert len(writes) == 3
    page.reload()
    before = api(path, token=admin)
    button('registryRotate').click()
    fill(2)
    submit.click()
    expect(saved).to_be_visible()
    assert api(path, token=admin)['items'][0]['version'] != before['items'][0]['version']
    clean()
    button('registryRemove').click()
    expect(dialog.get_by_text(m['registryRemoveHint'])).to_be_visible()
    expect(fields).to_have_count(0)
    dialog.get_by_role('button', name=m['cancel'], exact=True).click()
    button('registryRemove').click()
    page.route(endpoint, lose, times=1)
    submit.press('Enter')
    expect(page.get_by_text(m['registryRemoved'].format(repository), exact=True)).to_be_visible()
    page.reload()
    expect(page.get_by_text(m['registryEmpty'], exact=True)).to_be_visible()
    add.click()
    address.fill(repository)
    submit.click()
    fill(0)
    other = page.context.new_page()
    other.goto(base + '/readyz')
    other.evaluate('token => localStorage.setItem("jewel_token", token)', reader)
    expect(page.get_by_text(m['superAdministratorAccessRequired'], exact=True)).to_be_visible()
    clean()
    assert len(writes) == 5 and not errors and not api(path, token=admin)['items']
    page.context.close()
    print('Registry: permissions, keyboard, three locales, 409, rotation, lost/overwritten receipts, session and redaction OK')


def check_repository_trash(browser, admin):
    base = api.__globals__['base']
    owner, name = 'admin', 'recover-code'
    path = f'{owner}/{name}'
    repo = api('repositories', dict(owner=owner, name=name), admin, 201)['repository']
    rid = repo['id']
    route = f'#/r/{owner}~{name}'
    settings = base + '/' + route + '/settings'
    listing = base + '/#/repos'
    state = 'admin/repository-trash/' + rid
    detail = base + '/api/v1/' + state
    errors, writes = [], []

    def visit(token):
        storage = dict(cookies=[], origins=[dict(origin=base, localStorage=[dict(name='jewel_token', value=token)])])
        page = browser.new_page(storage_state=storage, viewport=dict(width=390, height=844))
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.goto(settings)
        expect(page.locator('#repo-general')).to_be_visible()
        return page

    automated = visit(fixture['STATIC'])
    expect(automated.locator('#repo-trash')).to_have_count(0)
    automated.goto(listing)
    expect(automated.locator(f'a[href="{route}"]')).to_be_visible()
    expect(automated.locator('#repository-trash')).to_have_count(0)
    automated.close()
    page = visit(admin)
    page.on('request', lambda r: writes.append((r.url, r.post_data_json))
            if r.method == 'POST' and r.url.startswith(detail) else None)
    card = page.locator('#repo-trash')
    field = page.locator('#repo-trash-path')
    submit = page.locator('#repo-trash-submit')
    check = page.locator('#repo-trash-check')
    expect(field).to_be_editable()
    for bad in (name, path.upper(), path + ' '):
        field.fill(bad)
        expect(submit).to_be_disabled()
    field.fill(path)
    locales = [('en', 360), ('zh-TW', 1440), ('zh-CN', 390)]

    def language(locale, width):
        page.set_viewport_size(dict(width=width, height=900 if width > 820 else 844))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        return json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))

    for locale, width in locales:
        words = language(locale, width)
        nav = page.get_by_role('navigation', name=words['repositorySettings'], exact=True)
        nav.get_by_role('button', name=words['trashRepository'], exact=True).press('Enter')
        expect(card).to_be_focused()
        page.keyboard.press('Tab')
        expect(field).to_be_focused()
        expect(card).to_contain_text(words['trashScope'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if width < 820:
            assert min(field.bounding_box()['height'], submit.bounding_box()['height']) >= 44
        prompts = []
        page.once('dialog', lambda d, log=prompts: (log.append(d.message), d.dismiss()))
        field.press('Enter')
        assert prompts == [words['trashConfirm'].format(path) + '\n' + words['trashAccess']]
    assert not writes

    # Another session completed both actions. A stale form must not remove the repo again.
    def action(verb):
        key = api(state, token=admin)['revision']
        return api(state + '/' + verb, dict(owner=owner, name=name, revision=key), admin)

    action('trash')
    current = action('restore')
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(detail + '/trash') as conflict:
        submit.click()
    assert conflict.value.status == 409
    expect(card.get_by_role('alert')).to_have_text(m['errors']['repository_trash_conflict'])
    check.press('Enter')
    expect(field).to_be_editable()
    field.fill(path)

    def lose_receipt(route):
        response = route.fetch()
        assert response.status == 200 and response.json()['repository_id'] == rid
        route.abort()

    page.route(detail + '/trash', lose_receipt, times=1)
    page.route(detail, lambda r: r.fulfill(status=200, json=current), times=1)
    page.once('dialog', lambda d: d.accept())
    field.press('Enter')
    expect(card.get_by_role('alert')).to_have_text(m['trashUnconfirmed'])
    expect(field).not_to_be_editable()
    expect(submit).to_have_count(0)
    check.press('Enter')
    expect(page).to_have_url(listing)
    trash = page.locator('#repository-trash')
    restore = page.locator('#repo-restore-' + rid)
    link = page.locator(f'a[href="{route}"]')
    expect(restore).to_be_visible()
    expect(link).to_have_count(0)
    page.reload()
    expect(restore).to_be_visible()
    for locale, width in locales:
        words = language(locale, width)
        page.locator('#repository-trash-open').press('Enter')
        expect(trash).to_be_focused()
        expect(trash).to_contain_text(words['restoreImpact'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if width < 820:
            assert restore.bounding_box()['height'] >= 44
        prompts = []
        page.once('dialog', lambda d, log=prompts: (log.append(d.message), d.dismiss()))
        restore.press('Enter')
        assert prompts == [words['restoreConfirm'].format(path) + '\n' + words['restoreImpact']]
    removed = api(state, token=admin)
    page.route(detail + '/restore', lose_receipt, times=1)
    page.once('dialog', lambda d: d.accept())
    restore.press('Enter')
    expect(trash).to_contain_text(m['repositoryRestored'].format(path))
    expect(trash).to_contain_text(m['trashEmpty'])
    expect(link).to_be_visible()
    page.reload()
    expect(link).to_be_visible()
    assert len(writes) == 3 and writes[0][0] == detail + '/trash'
    assert writes[1:] == [(detail + '/' + verb, dict(owner=owner, name=name, revision=item['revision']))
                          for verb, item in [('trash', current), ('restore', removed)]]
    assert not errors, errors
    page.close()
    print('Trash: admin-only, three languages, keyboard, cancellation, stale pin, lost receipts and refresh OK')


def check_repository_rename(browser, admin):
    base = api.__globals__['base']
    listing = base + '/api/v1/repositories'
    owner, old, taken = 'rename-team', 'original', 'occupied'
    api('organizations', dict(name='Rename team', slug=owner), admin, 201)
    repo = api('repositories', dict(owner=owner, name=old), admin, 201)['repository']
    api('repositories', dict(owner=owner, name=taken), admin, 201)
    writes, errors = [], []

    def url(name):
        return f'{base}/#/r/{owner}~{name}/settings'

    def open_settings(token):
        state = dict(cookies=[], origins=[dict(origin=base, localStorage=[dict(name='jewel_token', value=token)])])
        page = browser.new_page(storage_state=state, viewport=dict(width=375, height=812))
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.goto(url(old))
        expect(page.locator('#repo-general')).to_be_visible()
        return page

    automated = open_settings(fixture['STATIC'])
    expect(automated.locator('#repo-rename')).to_have_count(0)
    automated.close()
    page = open_settings(admin)
    page.on('request', lambda r: writes.append((r.url, r.post_data_json)) if r.url.endswith('/rename') else None)
    card = page.locator('#repo-rename')
    field = card.get_by_role('textbox')
    submit = card.locator('[type=submit]')
    retry = card.get_by_role('button', name=m['renameCheck'], exact=True)
    endpoint = f'{listing}/{owner}/{old}/rename'
    policy = page.locator('#repo-policy textarea')
    policy.fill('src/ @admin')
    for bad in (old, old.upper(), 'project.GiT', 'a/b', 'a..b', 'a' * 101, 'con.txt', '-bad', 'bad.'):
        field.fill(bad)
        expect(submit).to_be_disabled()
    field.fill('r' * 100)
    for locale, width in [('en', 360), ('zh-TW', 1280), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        words = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        nav = page.get_by_role('navigation', name=words['repositorySettings'], exact=True)
        nav.get_by_role('button', name=words['renameRepository'], exact=True).press('Enter')
        expect(card).to_be_focused()
        page.keyboard.press('Tab')
        expect(card.get_by_label(words['newRepositoryName'], exact=True)).to_be_focused()
        expect(card).to_contain_text(words['renameImpact'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if width < 820:
            assert min(field.bounding_box()['height'], submit.bounding_box()['height']) >= 44
        prompts = []
        page.once('dialog', lambda d, log=prompts: (log.append(d.message), d.dismiss()))
        field.press('Enter')
        prompt = words['renameConfirm'].format(f'{owner}/{old}', f'{owner}/' + 'r' * 100)
        assert prompts == [prompt + '\n' + words['renameImpact']]
    assert not writes

    # Matching a name alone would switch to the other repository after this 409.
    field.fill(taken)
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(endpoint) as conflict, page.expect_response(listing):
        submit.click()
    assert conflict.value.status == 409 and conflict.value.json()['code'] == 'repository_rename_conflict'
    expect(card.get_by_role('alert')).to_contain_text(m['errors']['repository_rename_conflict'])
    expect(field).to_have_value(taken)
    expect(page).to_have_url(url(old))
    expect(submit).to_have_count(0)
    retry.click()
    expect(field).to_be_editable()
    assert writes == [(endpoint, dict(repository_id=repo['id'], new_name=taken))]

    def check_saved(name):
        expect(page).to_have_url(url(name))
        expect(page.locator('#view h1')).to_have_text(f'{owner}/{name}')
        expect(card.get_by_role('status')).to_contain_text(m['renameSaved'].format(f'{owner}/{name}'))
        expect(card.locator('code')).to_have_text(f'git remote set-url origin {base}/git/{owner}/{name}.git')
        expect(field).to_have_value('')
        expect(policy).to_have_value('src/ @admin')
        expect(policy).to_be_editable()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')

    field.fill('renamed')
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(endpoint) as saved, page.expect_response(base + '/api/v1/bootstrap'):
        field.press('Enter')
    assert saved.value.status == 200 and saved.value.json() == dict(repo, name='renamed')
    check_saved('renamed')

    def lose_receipt(route):
        response = route.fetch()
        assert response.status == 200 and response.json() == dict(repo, name='recovered')
        route.abort()

    # A failed read-back must leave only the GET available, never another POST.
    second = f'{listing}/{owner}/renamed/rename'
    page.route(second, lose_receipt, times=1)
    page.route(listing, lambda r: r.fulfill(status=200, json=dict(items=[])), times=1)
    field.fill('recovered')
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(listing):
        submit.click()
    expect(card.get_by_role('alert')).to_have_text(m['renameUnconfirmed'])
    expect(field).to_have_value('recovered')
    expect(field).not_to_be_editable()
    expect(submit).to_have_count(0)
    expect(page).to_have_url(url('renamed'))
    with page.expect_response(listing):
        retry.press('Enter')
    check_saved('recovered')

    # A plausible id/name pair is not a complete 200 receipt. Even when the list
    # still shows the old name, repeated checks cannot replay the original request.
    third = f'{listing}/{owner}/recovered/rename'
    partial = dict(id=repo['id'], owner=owner, name='incomplete')
    page.route(third, lambda r: r.fulfill(status=200, json=partial), times=1)
    field.fill('incomplete')
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(listing):
        submit.click()
    expect(card.get_by_role('alert')).to_contain_text(m['renameUnconfirmed'])
    with page.expect_response(listing):
        retry.click()
    expect(card.get_by_role('alert')).to_contain_text(m['renameCurrent'].format(f'{owner}/recovered'))
    expect(field).to_have_value('incomplete')
    expect(submit).to_have_count(0)
    expect(page).to_have_url(url('recovered'))
    expected = [(endpoint, taken), (endpoint, 'renamed'), (second, 'recovered'), (third, 'incomplete')]
    assert writes == [(path, dict(repository_id=repo['id'], new_name=name)) for path, name in expected]

    # Simulate a changed session while this document still holds the draft.
    reads = []
    page.on('request', lambda r: reads.append(r.method) if r.url == listing else None)
    page.evaluate('value => localStorage.setItem("jewel_token", value)', fixture['STATIC'])
    retry.click()
    expect(card.get_by_role('alert')).to_have_text(m['sessionChanged'])
    expect(field).to_have_value('incomplete')
    assert not reads and len(writes) == len(expected)
    page.once('dialog', lambda d: d.accept())
    page.goto(base + '/#/repos')
    expect(page.locator(f'a[href="#/r/{owner}~recovered"]')).to_be_visible()
    for name in (old, 'renamed'):
        expect(page.locator(f'a[href="#/r/{owner}~{name}"]')).to_have_count(0)
    page.close()
    assert not errors, errors
    print('Repository rename: admin, keyboard, three locales, conflict, drafts, real rename and lost receipt OK')


def check_default_branch(page, base, admin, directory):
    repo = api('repositories', dict(owner='admin', name='switch-default'), admin, 201)['repository']
    code = 'repositories/admin/switch-default/'
    endpoint = base+'/api/v1/repositories/'+repo['id']+'/default-branch'
    bare = directory/'repos/admin/switch-default.git'
    branch = 'release/'+'v'*90
    page.goto(base+'/#/r/admin~switch-default/settings')
    page.reload()
    panel = page.locator('#repo-general')
    page.locator('select:has(option[value="zh-TW"])').first.select_option('zh-CN')
    panel.get_by_role('button', name=m['switchDefault'], exact=True).click()
    expect(panel).to_contain_text(m['chooseTwoDifferentNonAgentBranchesYou'])
    seed = dict(initialize=True, expected_head='', branch='main', message='initial',
                changes=[dict(path='file.txt', content='hello', create_only=True)])
    oid = api(code+'commit', seed, admin, 201)['commit_id']
    api(code+'branches', dict(name=branch), admin, 201)
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    select = panel.locator('select')
    select.select_option(branch)
    confirm = panel.locator('button.j-btn-primary')
    expect(confirm).to_be_enabled()
    for locale, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(panel).to_contain_text(messages['defaultImpact'])
        expect(panel.locator('code')).to_have_count(2)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    # A real competing commit invalidates the displayed target.
    change = dict(branch=branch, expected_head=oid, message='advance', changes=[dict(path='file.txt', content='world')])
    newer = api(code+'commit', change, admin, 201)['commit_id']
    with page.expect_response(endpoint) as stale:
        confirm.click()
    assert stale.value.status == 409
    expect(panel.get_by_role('alert')).to_have_text(m['errors']['default_branch_changed'])
    expect(confirm).to_have_count(0)
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    select.select_option(branch)
    expect(panel.locator('code').last).to_have_text(newer[:12])
    with page.expect_response(endpoint) as switched:
        confirm.click()
    assert switched.value.status == 200 and 'private, no-store' in switched.value.headers['cache-control']
    expect(panel.get_by_role('status')).to_have_text(m['defaultSaved'].format(branch))
    assert api(code+'blob?path=file.txt', token=admin)['content'] == 'world'
    assert (bare/'HEAD').read_bytes() == ('ref: refs/heads/'+branch+'\n').encode()
    panel.get_by_role('button', name=m['switchDefault'], exact=True).click()
    select.select_option('main')
    expect(confirm).to_be_enabled()
    writes = []

    def lost_receipt(route):
        response = route.fetch()
        assert response.status == 200
        data = response.json()
        writes.append(data['change']['target'])
        data['change']['target_oid'] = '0'*40
        route.fulfill(response=response, json=data)

    page.route(endpoint, lost_receipt)
    confirm.click()
    expect(panel.get_by_role('alert')).to_have_text(m['branchUnconfirmed'])
    expect(panel.locator('bdi').first).to_have_text('main')
    expect(confirm).to_have_count(0)
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    expect(select).to_have_value('')
    assert writes == ['main'] and (bare/'HEAD').read_bytes() == b'ref: refs/heads/main\n'
    page.unroute(endpoint, lost_receipt)
    print('Default branch UI: empty, three languages, mobile, stale tip, real switch and lost receipt OK')


def check_tag_browser(page, base, path, bare, git, user, head):
    def run(*args):
        return git('-C', bare, *args)

    panel = page.locator('#repo-refs')
    page.goto(base + '/#/r/shared~code/branches')
    expect(panel.get_by_text(m['defaultBranchLabel'], exact=True)).to_be_visible()
    expect(panel.get_by_text(m['editProtected'], exact=True)).to_be_visible()
    expect(panel).to_contain_text('Demo')
    panel.get_by_role('searchbox').fill('missing')
    expect(panel).to_contain_text(m['noMatches'])
    panel.get_by_role('button', name=m['tags'], exact=True).click()
    expect(panel).to_contain_text(m['noTags'])
    expect(panel.get_by_role('button', name=m['createTag'])).to_have_count(0)
    release = run('commit-tree', head + '^{tree}', '-m', 'tagged release')
    run('tag', '-a', 'main', release, '-m', 'release note')
    run('tag', 'v1', head)
    run('tag', 'file', head+':shared.txt')
    run('tag', '-a', 'directory', head+'^{tree}', '-m', 'snapshot')
    for i in range(23):
        run('tag', f'z-{i:02}', head)
    run('symbolic-ref', 'refs/tags/0-hidden', 'refs/tags/main')
    branch, = api(path+'branches', token=user)['items']
    assert branch['name'] == 'main' and branch['author'] == 'Demo' and branch['committed_at']
    first = api(path+'tags', token=user)
    last = api(path+'tags?offset=25&limit=2', token=user)
    assert first['more'] and len(first['items']) == 25 and not last['more'] and len(last['items']) == 2
    tags = {t['name']: t for t in first['items'] + last['items']}
    assert len(tags) == 27 and tags['main']['annotated'] and tags['main']['commit_id'] == release
    filtered = api(path+'tags?offset=20&limit=3&q=Z-', token=user)
    assert [t['name'] for t in filtered['items']] == ['z-20', 'z-21', 'z-22'] and not filtered['more']
    for query in ('hidden', '%2A', '--sort%3Drefname'):
        assert api(path+'tags?q='+query, token=user) == dict(items=[], more=False)
    for query in ('x'*129, 'v%00'):
        api(path+'tags?q='+query, token=user, status=400)
    assert tags['main']['object_id'] == run('rev-parse', 'refs/tags/main') != release
    assert tags['v1']['commit_id'] == tags['v1']['object_id'] == head and not tags['v1']['annotated']
    assert tags['file']['created_at'] is None and tags['directory']['created_at']
    for name in ('file', 'directory'):
        assert tags[name]['commit_id'] is None
        api(path+'commits?ref_name=refs/tags/'+name, token=user, status=400)
    for ref, expected in [('main', head), ('refs/tags/main', release), (release, release)]:
        assert api(path+'commits?ref_name='+ref, token=user)['items'][0]['id'] == expected
    endpoint = base + '/api/v1/' + path + 'tags?offset=0&limit=25'
    page.route(endpoint, lambda r: r.fulfill(status=503, json={}), times=1)
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    expect(panel.get_by_role('alert')).to_be_visible()
    with page.expect_response(endpoint) as retry:
        panel.get_by_role('button', name=m['retry'], exact=True).click()
    assert retry.value.status == 200 and 'no-store' in retry.value.headers['cache-control']
    main = panel.locator('li').filter(has=page.get_by_text('main', exact=True))
    expect(panel.get_by_role('button', name=m['deleteTag'])).to_have_count(0)
    main.get_by_role('button', name=m['commitsLabel'], exact=True).click()
    expect(main).to_contain_text('tagged release')
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        labels = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        expect(main).to_contain_text(labels['annotatedTag'])
        expect(panel).to_contain_text(labels['lightweightTag'])
        expect(panel.get_by_role('searchbox', name=labels['tagFilter'])).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    panel.get_by_role('button', name=m['inboxNext'], exact=True).click()
    expect(panel.locator('li')).to_have_count(2)
    expect(panel).to_contain_text(m['nonCommitTag'])
    search = panel.get_by_role('searchbox', name=m['tagFilter'])
    with page.expect_response(endpoint + '&q=Z-2') as matches:
        search.fill('Z-2')
    assert matches.value.status == 200
    expect(panel.locator('li')).to_have_count(3)
    expect(panel).to_contain_text('z-22')
    expect(panel.get_by_role('button', name=m['inboxNext'], exact=True)).to_have_count(0)
    search.fill('*')
    expect(panel).to_contain_text(m['noMatches'])
    search.fill('')
    expect(panel.locator('li')).to_have_count(25)
    panel.get_by_role('button', name=m['inboxNext'], exact=True).click()
    expect(panel.locator('li')).to_have_count(2)
    panel.get_by_role('button', name=m['inboxPrevious'], exact=True).click()
    expect(panel.locator('li')).to_have_count(25)
    page.goto(base + '/#/r/shared~code/commits')
    expect(panel).to_contain_text('shared seed')
    expect(panel).not_to_contain_text('tagged release')
    run('symbolic-ref', '--delete', 'refs/tags/0-hidden')
    run('tag', '-d', *tags)
    api(path+'commits?ref_name='+release, token=user, status=400)
    print('Tags: read-only member, same-name branch, aliases, literal search, page reset, retry and locales OK')

    history = [head]
    for index in range(22):
        history.append(run('commit-tree', head+'^{tree}', '-p', history[-1], '-m', f'entry {index:02}'))
    tip = history[-1]
    run('update-ref', 'refs/heads/history', tip)
    commits = path+'commits?ref_name='
    first = api(commits+'history', token=user)
    assert first['head'] == tip and first['more'] and [i['id'] for i in first['items']] == history[::-1][:20]
    assert api(commits+tip+'&offset=23', token=user) == dict(items=[], more=False, head=tip)
    api(commits+tip+'&offset=2147483648', token=user, status=400)
    api(commits+tip+'&path=../shared.txt', token=user, status=400)
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    branch = panel.get_by_role('combobox', name=m['viewCommitHistoryByBranch'])
    branch.select_option('history')
    region = panel.get_by_role('region', name=m['commitsLabel'], exact=True)
    expect(region.locator('small')).to_have_count(20)
    expect(region).to_contain_text('entry 21')
    next_tip = run('commit-tree', head+'^{tree}', '-p', tip, '-m', 'updated history tip')
    run('update-ref', 'refs/heads/history', next_tip, tip)
    url = base+'/api/v1/'+commits+tip+'&offset=20&limit=20'
    page.route(url, lambda r: r.fulfill(status=503, json={}), times=1)
    region.get_by_role('button', name=m['inboxNext']).click()
    expect(region.get_by_role('alert')).to_be_visible()
    expect(region.get_by_role('heading')).to_be_focused()
    with page.expect_response(url) as retry:
        region.get_by_role('button', name=m['retry']).click()
    last = retry.value.json()
    assert last['head'] == tip and not last['more'] and [i['id'] for i in last['items']] == history[::-1][20:]
    expect(region.locator('small')).to_have_count(3)
    expect(region.get_by_role('button', name=m['inboxNext'])).to_be_disabled()
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        labels = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        region = panel.get_by_role('region', name=labels['commitsLabel'], exact=True)
        expect(region.get_by_role('heading')).to_contain_text(labels['historyPage'].replace('{0}', '2'))
        expect(region.get_by_role('searchbox', name=labels['historyPath'])).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    search = region.get_by_role('searchbox')
    search.fill('shared.*')
    search.press('Enter')
    expect(region).to_contain_text(m['noMatches'])
    search.fill('shared.txt')
    region.get_by_role('button', name=m['search'], exact=True).click()
    expect(region.locator('small')).to_have_count(1)
    expect(region).to_contain_text('shared seed')
    expect(region.get_by_role('heading')).to_contain_text(m['historyPage'].replace('{0}', '1'))
    region.get_by_role('button', name=m['allCommits']).click()
    expect(region).to_contain_text('entry 21')
    expect(region).not_to_contain_text('updated history tip')
    panel.get_by_role('button', name=m['refresh'], exact=True).click()
    expect(region).to_contain_text('updated history tip')
    branch.select_option('main')
    expect(region.locator('small')).to_have_count(1)
    run('update-ref', '-d', 'refs/heads/history', next_tip)
    api(commits+tip+'&offset=20', token=user, status=400)
    print('History: pinned 20+3 across branch advance, literal paths, retry, focus, refresh and root removal OK')


def check_tag_editor(page, base, path, bare, git, head):
    def run(*args):
        return git('-C', bare, *args)

    def button(scope, key):
        return scope.get_by_role('button', name=m[key], exact=True)

    page.locator('#view nav a[href="#/r/shared~code/branches"]').click()
    panel = page.locator('#repo-refs')
    button(panel, 'tags').click()
    endpoint = base + '/api/v1/' + path
    name = 'releases/v1'
    branch = 'topic/release'
    run('update-ref', 'refs/heads/'+branch, head)
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        labels = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        launcher = panel.get_by_role('button', name=labels['createTag'], exact=True)
        launcher.click()
        form = panel.get_by_role('dialog', name=labels['createTag'])
        expect(form).to_contain_text(head)
        expect(form.get_by_label(labels['tagName'])).to_be_focused()
        form.locator('input').fill('版'*43)
        expect(form.get_by_role('button', name=labels['createTag'])).to_be_disabled()
        expect(form).to_contain_text(labels['lightweightTag'])
        assert form.evaluate('el=>el.scrollWidth<=el.clientWidth')
        page.keyboard.press('Escape')
        expect(launcher).to_be_focused()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.route(endpoint+'branches', lambda r: r.fulfill(status=503, json={}), times=1)
    launcher.click()
    expect(form.get_by_role('alert')).to_be_visible()
    form.locator('input').fill(name)
    button(form, 'refresh').click()
    form.locator('select').select_option(branch)
    form.locator('textarea').fill('第一版')
    expect(form).to_contain_text(m['annotatedTag'])
    changed = run('commit-tree', head+'^{tree}', '-p', head, '-m', 'new release tip')
    run('update-ref', 'refs/heads/'+branch, changed, head)
    button(form, 'createTag').click()
    expect(form.get_by_role('alert')).to_have_text(m['tagCreateConflict'])
    expect(button(form, 'createTag')).to_be_disabled()
    button(form, 'refresh').click()
    expect(form).to_contain_text(changed)
    expect(form.locator('textarea')).to_have_value('第一版')
    with page.expect_response(endpoint+'tags') as created:
        button(form, 'createTag').click()
    assert created.value.status == 201
    oid = created.value.json()['object_id']
    assert oid != changed and run('rev-parse', 'refs/tags/'+name+'^{}') == changed
    expect(panel.locator('li')).to_contain_text(name)
    expect(panel.get_by_role('status')).to_contain_text(oid)
    button(panel, 'deleteTag').click()
    delete = panel.get_by_role('dialog', name=m['deleteTag'])
    expect(delete).to_contain_text(oid)
    delete.locator('input').fill(name.upper())
    expect(button(delete, 'deleteTag')).to_be_disabled()
    run('update-ref', 'refs/tags/'+name, changed, oid)
    delete.locator('input').fill(name)
    button(delete, 'deleteTag').click()
    expect(delete.get_by_role('alert')).to_have_text(m['tagDeleteConflict'])
    expect(button(delete, 'deleteTag')).to_be_disabled()
    button(delete, 'cancel').click()
    button(panel, 'refresh').click()
    expect(panel.locator('li')).to_contain_text(m['lightweightTag'])
    button(panel, 'deleteTag').click()
    expect(delete).to_contain_text(changed)
    delete.locator('input').fill(name)
    button(delete, 'deleteTag').click()
    expect(panel).to_contain_text(m['noMatches'])
    expect(panel.get_by_role('status')).to_contain_text(m['tagDeleted'].format(name))
    assert not run('tag', '--list', name)
    run('update-ref', '-d', 'refs/heads/'+branch, changed)
    print('Tag editor: trilingual focus, byte limits, retry, pinned tip, stale deletion and exact confirmation OK')


def check_model_revoke(page, member, base, admin, user, alice):
    profile, = [row for row in api('models', token=user)['items'] if row['name'] == 'alice-coder']
    url = base + '/api/v1/models/' + profile['id'] + '/revoke'
    for tab in (page, member):
        tab.set_viewport_size(dict(width=375, height=812))
        tab.goto(base + '/#/models')
        tab.reload()
        expect(tab.get_by_role('heading', name='alice-coder', exact=True)).to_be_visible()
    expect(member.get_by_role('button', name=m['modelRevoke'])).to_have_count(0)
    card = page.locator('.j-card').filter(has=page.get_by_role('heading', name='alice-coder', exact=True))
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        catalog = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        dialogs = []
        page.once('dialog', lambda d, seen=dialogs: (seen.append(d.message), d.dismiss()))
        button = card.get_by_role('button', name=catalog['modelRevoke'], exact=True)
        button.click()
        assert dialogs == [catalog['modelRevokeConfirm'].format('alice-coder', '@alice')]
        assert button.bounding_box()['height'] >= 44
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    assert profile in api('models', token=user)['items']
    page.route(url, lambda r: r.fulfill(status=503, json={}), times=1)
    page.once('dialog', lambda d: d.accept())
    button.click()
    expect(card.get_by_role('alert')).to_have_text(m['modelRevokeCheck'])
    expect(button).to_be_enabled()

    def lost_receipt(route):
        assert route.request.post_data_json == dict(recipient_id=alice, confirm=True)
        assert route.fetch().status == 204
        route.abort()

    page.route(url, lost_receipt, times=1)
    page.once('dialog', lambda d: d.accept())
    button.click()
    expect(card.get_by_role('status')).to_contain_text(m['grantRevoked'])
    expect(card.get_by_role('button')).to_have_count(0)
    assert next(row for row in api('models', token=admin)['items'] if row['id'] == profile['id'])['revoked_at']
    member.reload()
    member.locator('aside nav').wait_for(state='attached')
    expect(member.get_by_role('heading', name='alice-coder', exact=True)).to_have_count(0)
    assert profile['id'] not in [row['model_id'] for row in api('repositories/alice/demo/coding-options', token=user)['items']]
    print('Personal model revocation: three locales, recipient, cancel, retry, lost receipt and member isolation OK')


def check_account_change(member, base, password):
    # Keep a dirty task open while another tab signs out and changes user.
    member.set_viewport_size(dict(width=375, height=812))
    member.goto(base + '/#/r/alice~demo/settings')
    member.locator('.j-new-task').click()
    dialog = member.locator('dialog.j-task')
    title = dialog.locator('[name=title]')
    title.fill('Do not send this draft as another user')
    submit = dialog.locator('[type=submit]')
    expect(submit).to_be_enabled()
    other = member.context.new_page()
    other.goto(base + '/#/settings')
    attempts = []
    member.route(base + '/api/v1/task-runs', lambda route: (attempts.append(True), route.abort()))
    prompts = []

    def keep_draft(prompt):
        prompts.append(prompt.type)
        prompt.dismiss()

    member.on('dialog', keep_draft)
    try:
        other.get_by_role('button', name=m['signOutOfThisBrowser']).click()
        other.locator('[autocomplete=current-password]').fill(password)
        other.get_by_role('button', name=m['signIn'], exact=True).click()
        other.locator('a[href="#/admin"]').first.wait_for(state='attached')
        member.bring_to_front()
        submit.click()
        expect(dialog.get_by_role('alert')).to_have_text(m['sessionChanged'])
        expect(title).to_have_value('Do not send this draft as another user')
        assert not attempts and 'beforeunload' in prompts
    finally:
        member.remove_listener('dialog', keep_draft)
        other.close()
    member.once('dialog', lambda d: d.accept())
    member.reload()
    member.locator('a[href="#/admin"]').first.wait_for(state='attached')
    expect(dialog).to_have_count(0)
    print('Cross-tab sign-out and account switch: cancelled reload preserved draft, no task sent, reload adopted new login OK')


def check_guidance(directory, base, member, worker, user, manager, alice):
    task = api('tasks', dict(owner='alice', repository='demo', title='Check roles', mode='group'), user, 201)
    run = api(f"tasks/{task['id']}/runs", {}, user, 201)['id']
    path = 'runs/' + run
    api(path + '/dispatch', {}, user, 202)
    queued = api(path, token=user)
    # Simulate only the assignment, without connecting to a real SSH server.
    attempt = secrets.token_hex(16)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE runs SET state='Working' WHERE id=?", (run,))
        db.execute("""UPDATE agent_dispatch SET phase='running',worker=?,attempt=?,expires=datetime('now','+120 seconds')
                   WHERE run_id=?""", (worker, attempt, run))
        db.execute("""INSERT INTO run_events(run_id,sequence,state,message)
                   SELECT ?,max(sequence)+1,'Working',? FROM run_events WHERE run_id=?""",
                   (run, json.dumps(dict(kind='agent.assigned', worker=worker, attempt=attempt)), run))
    endpoint = path + '/guidance'
    api(path + '/edits/1', token=manager, status=403)
    api(path + '/edits/1', token=user, status=404)
    assert api(path, token=user)['guidance'] == dict(attempt=attempt, roles=['coder', 'planner', 'tester'])
    assert 'guidance' not in api(path, token=fixture['STATIC'])
    body = dict(attempt=attempt, role='tester', text='补充负数测试', request_id=secrets.token_hex(16))
    for actor in (manager, fixture['STATIC']):
        api(endpoint, body, actor, 403)
    for change in (dict(text=' '), dict(text='X'*501), dict(text='first\nsecond'), dict(role='reviewer')):
        assert api(endpoint, body | change, user, 400)['error'] == 'guidance_invalid'
    api(endpoint, dict(body, attempt='stale'), user, 409)
    page = member.context.new_page()
    page.set_viewport_size(dict(width=375, height=812))
    # Deliver a delayed detail response behind the actual assignment events.
    # Neither the queued snapshot nor an earlier Working attempt is actionable.
    detail_url = base + '/api/v1/' + path
    working = api(path, token=user)
    stale = dict(working, takeover_preview=dict(working['takeover_preview'], attempt='previous'))
    take = page.get_by_role('button', name=m['takeOver'], exact=True)
    for snapshot in (queued, stale):
        page.route(detail_url, lambda route, _request, value=snapshot: route.fulfill(json=value))
        page.goto(base + '/#/run/' + run)
        expect(take).to_be_disabled()
        page.unroute(detail_url)
        page.goto('about:blank')
    page.goto(base + '/#/run/' + run)
    expect(take).to_be_enabled()
    box = page.get_by_role('textbox', name=m['guidanceLabel'])
    page.get_by_role('combobox', name=m['role'], exact=True).select_option('tester')
    expect(page.locator('.j-new-task')).to_be_hidden()
    box.fill('password=invalid')
    box.press('Enter')
    expect(page.get_by_text(m['errors']['guidance_invalid'])).to_be_visible()
    expect(box).to_have_value('password=invalid')
    box.fill(body['text'])
    for lang in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        msg = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        expect(page.get_by_role('textbox', name=msg['guidanceLabel'])).to_have_value(body['text'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    url = base + '/api/v1/' + endpoint
    attempts = []

    def wrong_receipt(route):
        attempts.append(route.request.post_data_json)
        route.fulfill(status=200 if len(attempts) == 1 else 202, json={'sequence': 1 if len(attempts) == 1 else 0})

    page.route(url, wrong_receipt, times=2)
    for _ in range(2):
        with page.expect_response(url):
            box.press('Enter')
        expect(page.locator('.j-run-guidance [role=alert]')).to_be_visible()
        expect(box).to_have_value(body['text'])
    with page.expect_response(url) as queued:
        box.press('Enter')
    request = queued.value.request.post_data_json
    assert attempts == [request, request]
    assert request == dict(body, request_id=request['request_id'])
    receipt = queued.value.json()
    assert queued.value.status == 202 and api(endpoint, request, user, 202) == receipt
    api(endpoint, dict(request, role='coder'), user, 409)
    expect(box).to_have_value('')
    expect(page.get_by_role('combobox', name=m['role'], exact=True)).to_have_value('tester')
    status = page.locator('section[aria-label="' + m['guidanceLabel'] + '"] [role=status]')
    expect(status).to_contain_text(body['text'])
    expect(status).to_contain_text(m['terms']['guidance.queued'])
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        for width in (375, 1440):
            page.set_viewport_size(dict(width=width, height=900))
            if width == 1440:
                page.evaluate('document.documentElement.dataset.theme="dark"')
            box.evaluate('e=>e.scrollIntoView({block:"center"})')
            page.screenshot(path=Path(folder) / f'guidance-{width}.png')
    box.fill('不要转交下一轮')
    page.get_by_role('button', name=m['takeOver'], exact=True).click()
    expect(page.get_by_role('dialog')).to_contain_text(m['takeoverDiscard'])
    page.keyboard.press('Escape')
    expect(page.get_by_role('dialog')).to_have_count(0)
    api(path + '/transition', dict(state='Cancelled', message='done'), user)
    expect(status).to_contain_text(m['guideUnconfirmed'])
    expect(page.get_by_text('不要转交下一轮', exact=False)).to_be_visible()
    expect(box).to_have_count(0)
    api(endpoint, body, user, 409)
    page.reload()
    expect(status).to_contain_text(m['guideUnconfirmed'])
    page.close()
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        audit, = [json.loads(e) for e, in db.execute("SELECT event FROM audit_log WHERE event LIKE '%guidance.queued%'")]
        assert audit['actor'] == alice and audit['sequence'] == receipt['sequence'] and body['text'] not in str(audit)
        rows = [e for e, in db.execute('SELECT message FROM run_events WHERE run_id=?', (run,))]
        assert 'password=' not in str(rows) and sum('guidance.queued' in e for e in rows) == 1
    print('Guidance: mobile role selection, three locales, idempotency, authorization, stale drafts and replay OK')


def check_workspace_editor(member, base, lease, first):
    # Browser contract only: the local test worker has no SSH service. The
    # Compose suite checks the actual checkout, Git parent and reviewer.
    page = member.context.new_page()
    errors, commits = [], []
    page.on('pageerror', lambda e: errors.append(str(e)))
    endpoint = base + '/api/v1/' + lease
    active = dict(takeover_id=first['id'], attempt='current', base='a'*40)
    state = dict(takeover=first, workspace=active)
    receipt = dict(first, status='returned', returned_at=first['acquired_at'], workspace_attempt=active['attempt'], commit_id='b'*40,
                   diff_summary='说明.md +1 -0', note='继续执行')
    url = base + '/#/run/' + first['run_id']
    original = {'src/demo.py': 'return 1\r\n', '说明.md': None}
    files = {'src/demo.py': 'return 2\r\n', '说明.md': '确认修改\n'}

    def digest(name):
        return hashlib.sha256(files[name].encode()).hexdigest()

    def respond(route):
        if route.request.url == endpoint:
            return route.fulfill(json=state)
        body = route.request.post_data_json
        assert all(body[k] == active[k] for k in ('takeover_id', 'attempt'))
        name = body.get('path')
        if route.request.url.endswith('/list'):
            items = ([dict(name='demo.py', directory=False)] if name == 'src' else
                     [dict(name='src', directory=True), dict(name='说明.md', directory=False)])
            return route.fulfill(json=dict(path=name, items=items, truncated=False))
        if route.request.url.endswith('/commit'):
            commits.append(body)
            if len(commits) == 1:
                return route.fulfill(status=409, json={'error': 'workspace_changed'})
            state.clear()
            state.update(takeover=receipt)
            if len(commits) == 2:
                return route.abort('connectionreset')
            return route.fulfill(json=dict(takeover=receipt, files=[dict(path='说明.md', start=0, additions=1,
                                                                        deletions=0, binary=False)]))
        if name not in files:
            return route.fulfill(status=422, json={'error': 'workspace_file_unavailable'})
        if 'content' in body:
            if body['expected_sha256'] != digest(name):
                return route.fulfill(status=409, json={'error': 'workspace_changed'})
            files[name] = body['content']
            return route.fulfill(json=dict(path=name, content=files[name], sha256=digest(name)))
        assert body['compare']
        route.fulfill(json=dict(path=name, content=files[name], sha256=digest(name),
                                base=active['base'], original=original[name]))

    page.route(endpoint + '**', respond)
    page.set_viewport_size(dict(width=1440, height=900))
    page.goto(url)
    page.get_by_role('button', name=m['workspaceEdit']).click()
    dialog = page.locator('dialog.j-workspace')

    def button(key):
        return dialog.get_by_role('button', name=m[key], exact=True)

    def snap(width, height):
        page.set_viewport_size(dict(width=width, height=height))
        if width < 820:
            expect(dialog.locator('footer button').first).to_be_in_viewport(ratio=1)
            assert dialog.locator('footer button, footer label').evaluate_all('''els => els.every(el => {
                const b = el.getBoundingClientRect();
                return b.height >= 44 && b.width >= 44 && b.bottom <= innerHeight && b.right <= innerWidth;
            })''')
        assert dialog.evaluate('''el=>[el, el.querySelector('footer'), el.querySelector('.j-workspace-body')]
            .every(node => node.scrollWidth<=node.clientWidth) && el.getBoundingClientRect().bottom<=innerHeight''')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(folder) / f'workspace-{width}.png')

    dialog.get_by_label(m['workspacePath']).fill('missing')
    button('workspaceOpen').click()
    expect(dialog.get_by_role('alert')).to_have_text(m['workspaceUnavailable'])

    def damaged(route):
        route.fulfill(json=dict(path='说明.md', content='wrong', original=None, base=active['base'], sha256=digest('说明.md')))

    page.route(endpoint + '/file', damaged, times=1)
    dialog.get_by_role('button', name='说明.md').click()
    expect(dialog.get_by_role('alert')).to_have_text(m['workspaceConflict'])
    expect(dialog.locator('.cm-content')).to_have_count(0)
    dialog.get_by_role('button', name='说明.md').click()
    include = dialog.get_by_role('checkbox', name=m['workspaceSelect'])
    include.check()
    dialog.get_by_role('button', name='src', exact=True).click()
    dialog.get_by_role('button', name='demo.py', exact=True).click()
    field = dialog.locator('.cm-content')
    expect(field).to_contain_text('return 2')
    button('editPreview').click()
    expect(dialog.locator('.cm-deletedChunk')).to_contain_text('return 1')
    button('editBack').click()
    field.click()
    page.keyboard.press('Control+Home')
    page.keyboard.press('End')
    page.keyboard.insert_text('0')
    expect(field).to_contain_text('return 20')
    expect(include).to_be_disabled()
    page.once('dialog', lambda d: d.dismiss())
    page.keyboard.press('Escape')
    expect(field).to_contain_text('return 20')
    files['src/demo.py'] = 'return 3\r\n'
    button('workspaceSave').click()
    expect(dialog.get_by_role('alert')).to_have_text(m['workspaceConflict'])
    expect(field).to_contain_text('return 20')
    page.once('dialog', lambda d: d.accept())
    button('workspaceReopen').click()
    expect(field).to_contain_text('return 3')
    field.click()
    page.keyboard.press('Control+Home')
    page.keyboard.press('End')
    page.keyboard.insert_text('1')
    button('workspaceSave').click()
    expect(dialog.get_by_text(m['workspaceSaved'])).to_be_visible()
    assert files['src/demo.py'] == 'return 31\r\n'
    include.check()
    button('workspaceReopen').click()
    expect(include).to_be_enabled()
    expect(include).to_be_checked()
    files['src/demo.py'] = 'return 32\r\n'
    button('workspaceReopen').click()
    expect(field).to_contain_text('return 32')
    expect(include).not_to_be_checked()
    expect(dialog.get_by_role('status')).to_have_text(m['workspaceReselect'])
    include.check()
    dialog.locator('textarea').fill('继续执行')
    title = dialog.locator('aside input')
    title.fill('测'*167)
    expect(button('workspaceReview')).to_be_disabled()
    title.fill('人工校对')
    for lang in ('en', 'zh-TW', 'zh-CN'):
        page.evaluate('lang=>window.dispatchEvent(new StorageEvent("storage",{key:"jewel_locale",newValue:lang}))', lang)
        catalog = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        expect(dialog.locator('h2')).to_have_text(catalog['workspaceEdit'])
        expect(title).to_have_value('人工校对')
    snap(1440, 900)
    page.evaluate('document.documentElement.dataset.theme="dark"')
    expect(dialog.locator('footer label')).to_have_count(0)
    page.set_viewport_size(dict(width=375, height=812))
    expect(dialog.locator('footer label')).to_be_visible()
    expect(dialog.get_by_text(m['workspaceMultiple'])).to_be_visible()
    snap(375, 812)
    expect(button('workspaceReview')).to_be_disabled()
    expect(field).to_have_attribute('contenteditable', 'false')
    page.set_viewport_size(dict(width=960, height=768))
    dialog.locator('.j-workspace-jump').press('Enter')
    expect(title).to_be_focused()
    expect(title).to_be_in_viewport(ratio=1)
    button('workspaceReview').click()
    expect(button('editBack')).to_be_focused()
    expect(field).to_have_attribute('contenteditable', 'false')
    expect(field).to_contain_text('确认修改')
    dialog.get_by_role('button', name='src/demo.py').click()
    expect(field).to_contain_text('return 32')
    expect(dialog.locator('.cm-deletedChunk')).to_contain_text('return 1')
    snap(960, 768)
    page.keyboard.press('Escape')
    expect(button('workspaceReview')).to_be_focused()
    assert not commits
    button('workspaceReview').click()
    button('workspaceCommit').click()
    expect(dialog.get_by_role('alert')).to_have_text(m['workspaceConflict'])
    assert commits == [dict(active, files={k: digest(k) for k in files}, note='继续执行', message='人工校对')]
    button('editBack').click()
    expect(title).to_have_value('人工校对')
    # A refresh failure must lock writes even if the previous checkout is still displayed.
    def unavailable(route):
        route.fulfill(status=503, json={'error': 'unavailable'})

    page.route(endpoint, unavailable)
    page.context.set_offline(True)
    page.context.set_offline(False)
    expect(dialog.get_by_role('alert')).to_have_text(m['workspaceLost'], timeout=15000)
    expect(button('workspaceReview')).to_be_disabled()
    expect(field).to_have_attribute('contenteditable', 'false')
    expect(title).to_have_value('人工校对')
    page.once('dialog', lambda d: d.accept())
    button('close').click()
    page.unroute(endpoint, unavailable)
    # A real-looking lease for the wrong file set is not proof of a successful handoff.
    invalid_commits = []

    def wrong_files(route):
        invalid_commits.append(route.request.post_data_json)
        route.fulfill(json=dict(takeover=receipt, files=[]))

    page.route(endpoint + '/commit', wrong_files, times=1)
    page.reload()
    page.get_by_role('button', name=m['workspaceEdit']).click()
    dialog.get_by_role('button', name='说明.md').click()
    include.check()
    title.fill('人工校对')
    dialog.locator('textarea').fill('继续执行')
    button('workspaceReview').click()
    button('workspaceCommit').click()
    expect(dialog.get_by_role('alert')).to_have_text(m['workspaceUncertain'])
    expect(button('workspaceCommit')).to_be_disabled()
    button('editBack').click()
    expect(title).to_have_value('人工校对')
    expect(button('workspaceReview')).to_be_disabled()
    assert len(invalid_commits) == 1
    page.once('dialog', lambda d: d.accept())
    button('close').click()
    for lost in [True, False]:
        state.update(takeover=first, workspace=active)
        page.set_viewport_size(dict(width=390, height=844))
        page.reload()
        page.get_by_role('button', name=m['workspaceEdit']).click()
        dialog.get_by_role('button', name='说明.md').click()
        include.check()
        if lost:
            field.click()
            page.keyboard.press('Control+Home')
            page.keyboard.insert_text('已')
            expect(include).to_be_disabled()
            snap(360, 740)
            button('workspaceSave').click()
            expect(include).not_to_be_checked()
            expect(dialog.get_by_role('status')).to_have_text(m['workspaceReselect'])
            assert files['说明.md'] == '已确认修改\n'
            snap(768, 1024)
            include.check()
        dialog.locator('.j-workspace-jump').click()
        expect(title).to_be_focused()
        expect(title).to_be_in_viewport(ratio=1)
        title.fill('人工校对')
        dialog.locator('textarea').fill('继续执行')
        button('workspaceReview').click()
        snap(390, 844)
        button('workspaceCommit').click()
        if lost:
            expect(dialog.get_by_text(m['workspaceReceipt'].format(receipt['commit_id']))).to_be_visible()
            expect(button('workspaceCommit')).to_be_disabled()
            button('editBack').click()
            expect(title).to_have_value('人工校对')
            page.once('dialog', lambda d: d.accept())
            button('close').click()
        expect(dialog).to_have_count(0)
        page.locator('summary').filter(has_text='alice').click()
        expect(page.locator('details pre').filter(has_text=receipt['commit_id'])).to_contain_text(receipt['diff_summary'])
    assert len(commits) == 3 and all(c['files'] == {'说明.md': digest('说明.md')} for c in commits[1:])
    del receipt['workspace_attempt']
    page.reload()
    page.locator('summary').filter(has_text='alice').click()
    expect(page.locator('details pre').filter(has_text=receipt['commit_id'])).to_have_count(0)
    # A revocation may win while the operator is reviewing a human handoff.
    # The failed CAS refreshes the Run without closing the original checkout.
    state.update(takeover=first, workspace=active)
    page.reload()
    page.get_by_role('button', name=m['workspaceEdit']).click()
    dialog.get_by_role('button', name='说明.md').click()
    include.check()
    title.fill('保留手动修改')
    button('workspaceReview').click()

    def stopped(route):
        detail = route.fetch().json()
        detail['takeover_preview']['return_state'] = 'NeedsHuman'
        route.fulfill(json=detail)

    def refuse(route):
        page.route(endpoint.removesuffix('/takeover'), stopped)
        route.fulfill(status=409, json={'error': 'workspace_changed'})

    page.route(endpoint + '/commit', refuse, times=1)
    button('workspaceCommit').click()
    expect(button('workspaceCommit')).to_be_disabled()
    for lang in ('en', 'zh-TW', 'zh-CN'):
        page.evaluate('lang=>window.dispatchEvent(new StorageEvent("storage",{key:"jewel_locale",newValue:lang}))', lang)
        catalog = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        expect(dialog.get_by_role('alert')).to_have_text(catalog['workspaceStopped'])
        expect(dialog.get_by_role('button', name=catalog['workspaceCommit'])).to_be_disabled()
        expect(dialog).not_to_contain_text(catalog['workspaceConfirm'].format(1))
        snap(375, 812)
    button('editBack').click()
    expect(title).to_have_value('保留手动修改')
    expect(field).to_contain_text('已确认修改')
    expect(button('workspaceReview')).to_be_disabled()
    page.once('dialog', lambda d: d.accept())
    button('close').click()
    page.close()
    assert not errors, errors
    print('Workspace UI: changed and new files, CRLF, 409 drafts, selection, review, lost lease and three locales OK')


def check_takeover(directory, base, admin_page, member, path, admin, user, static, audit_user, alice):
    lease = path + '/takeover'
    url = base + '/#/run/' + path.split('/')[1]
    page = admin_page.context.new_page()
    for actor in (admin, static):
        api(lease, dict(holder='alice'), actor, 403)
    member.goto(url)
    preview = api(path, token=user)['takeover_preview']
    assert preview['return_state'] == 'Queued' and preview['previous_lease'] is None
    assert 'takeover_preview' not in api(path, token=static)
    api(lease, dict(expected=dict(preview, return_state='Reviewing')), user, 409)
    dialog = member.get_by_role('dialog')
    picker = member.locator('select:has(option[value="zh-TW"])').first
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        picker.select_option(lang)
        take = member.get_by_role('button', name=messages['takeOver'], exact=True)
        take.click()
        expect(dialog).to_contain_text(messages['handoffQueued'])
        expect(dialog).not_to_contain_text(messages['takeoverDiscard'])
        assert dialog.evaluate('e=>e.scrollWidth<=e.clientWidth')
        member.keyboard.press('Escape')
        expect(take).to_be_focused()
    assert api(lease, token=user)['takeover'] is None
    writes = []
    address = base + '/api/v1/' + lease

    def uncertain(route):
        if route.request.method != 'POST':
            return route.continue_()
        writes.append(route.request.post_data_json)
        if len(writes) == 1:
            return route.abort('connectionreset')
        record = dict(id='other', run_id=path.split('/')[1], holder='alice', status='active',
                      expires_at='2026-12-18 01:30:00', acquired_at='2026-12-18 01:00:00',
                      note=None, diff_summary=None, commit_id=None, returned_at=None)
        if len(writes) == 2:
            record['holder'] = 'other'
        route.fulfill(status=200 if len(writes) == 3 else 201, json=dict(takeover=record))

    member.route(address, uncertain)
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        picker.select_option(lang)
        member.get_by_role('button', name=messages['takeOver'], exact=True).click()
        submit = dialog.get_by_role('button', name=messages['confirmTakeover'])
        submit.click()
        expect(dialog.get_by_role('alert')).to_have_text(messages['runUnconfirmed'])
        expect(submit).to_be_disabled()
        dialog.get_by_role('button', name=messages['close']).click()
    member.unroute(address, uncertain)
    assert writes == [dict(lease_seconds=1800, expected=preview)] * 3
    take.click()
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        for width, height in ((1440, 900), (390, 844)):
            member.set_viewport_size(dict(width=width, height=height))
            expect(dialog).to_be_visible()
            member.screenshot(path=Path(folder) / f'takeover-{width}.png')
        member.set_viewport_size(dict(width=375, height=812))
    with member.expect_response(lambda r: r.url == base + '/api/v1/' + lease and r.request.method == 'POST') as created:
        dialog.get_by_role('button', name=m['confirmTakeover']).click()
    assert created.value.request.post_data_json == dict(lease_seconds=1800, expected=preview)
    first = created.value.json()['takeover']
    assert created.value.status == 201 and first['holder'] == 'alice'
    assert not api(path, token=user)['can_resume']
    expect(member.get_by_role('button', name=m['returnWorkspace'])).to_be_visible()
    expect(member.get_by_role('button', name=m['workspaceEdit'])).to_have_count(0)
    check_workspace_editor(member, base, lease, first)
    expect(member.get_by_role('button', name=m['releaseTakeover'])).to_have_count(0)
    member.get_by_role('button', name=m['returnWorkspace']).click()
    dialog.get_by_role('textbox').fill('待确认')
    member.route(address + '/return', lambda r: r.fulfill(json=dict(takeover=dict(
        first, id='old', status='returned', returned_at=first['acquired_at'], note='待确认'))), times=1)
    dialog.get_by_role('button', name=m['confirmHandoff']).click()
    expect(dialog.get_by_role('alert')).to_have_text(m['runUnconfirmed'])
    expect(dialog.get_by_role('textbox')).to_have_value('待确认')
    expect(dialog.get_by_role('button', name=m['confirmHandoff'])).to_be_disabled()
    dialog.get_by_role('button', name=m['close']).click()
    member.get_by_role('button', name=m['returnWorkspace']).click()
    dialog.get_by_role('textbox').fill('保留旧交接草稿')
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
    release.click()
    force = page.get_by_role('dialog')
    force.get_by_role('button', name=m['cancel']).click()
    assert api(lease, token=user)['takeover']['status'] == 'active'
    reason = '等待确认修改内容'
    release.click()
    submit = force.get_by_role('button', name=m['releaseTakeover'])
    for invalid in ('   ', '中'*667):
        force.get_by_role('textbox').fill(invalid)
        expect(submit).to_be_disabled()
    force.get_by_role('textbox').fill(reason)
    submit.click()
    expect(force).to_have_count(0)
    expect(dialog.get_by_role('alert')).to_have_text(m['handoffChanged'], timeout=15000)
    expect(dialog.get_by_role('textbox')).to_have_value('保留旧交接草稿')
    expect(dialog.get_by_role('button', name=m['confirmHandoff'])).to_be_disabled()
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
    paused = api(path, token=user)['takeover_preview']
    assert paused['previous_lease'] == first['id']
    api(lease, dict(expected=dict(paused, previous_lease=None)), user, 409)
    second = api(lease, dict(expected=paused), user, 201)['takeover']
    assert second['id'] != old['takeover_id']
    assert api(lease + '/return', old, user, 409)['error'] == 'takeover_changed'
    api(lease + '/release', dict(old, reason='stale'), admin, 409)
    member.reload()
    member.get_by_role('button', name=m['returnWorkspace']).click()
    note = 'checked\n保留原有测试'
    dialog.get_by_role('textbox').fill(note)
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        member.evaluate('document.documentElement.dataset.theme="dark"')
        member.screenshot(path=Path(folder) / 'handoff-375.png')
        member.evaluate('document.documentElement.dataset.theme="light"')
    with member.expect_response(base + '/api/v1/' + lease + '/return') as returned:
        dialog.get_by_role('button', name=m['confirmHandoff']).click()
    result = returned.value.json()['takeover']
    assert returned.value.request.post_data_json['expected']['previous_lease'] == second['id']
    assert result['id'] == second['id'] and result['note'] == note
    expect(dialog).to_have_count(0)
    member.locator('summary').filter(has_text='alice').click()
    expect(member.get_by_text('保留原有测试', exact=False)).to_be_visible()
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


def check_pull_changes(directory, base, member, admin, user, path, diff):
    endpoint = base + '/api/v1/' + path
    review = dict(source_oid=diff['source_oid'], target_oid=diff['target_oid'], decision='approve')
    edit = dict(action='edit', title='Revised plan', body='proposal details', expected_revision=0)
    api(path, edit, fixture['STATIC'], 403, method='PATCH')
    api(path, dict(edit, source_branch='unexpected'), user, 422, method='PATCH')
    api(path, dict(edit, title='界'*67), user, 400, method='PATCH')
    api(path, dict(edit, title='Move files', body=''), user, 409, method='PATCH')
    api(path + '/reviews', review, user, 201)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.execute("CREATE TRIGGER reject_edit BEFORE INSERT ON audit_log WHEN NEW.event LIKE '%pull_request.edited%' BEGIN SELECT RAISE(ABORT,'interrupt'); END")
        db.commit()
        api(path, edit, user, 500, method='PATCH')
        db.execute('DROP TRIGGER reject_edit')
        db.commit()
        assert api(path, token=user)['edit_revision'] == 0
    member.reload()
    picker = member.locator('select:has(option[value="zh-TW"])').first
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        words = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        member.set_viewport_size(dict(width=width, height=820))
        picker.select_option(lang)
        button = member.get_by_role('button', name=words['editPull'], exact=True)
        button.click()
        form = member.get_by_role('form', name=words['editPull'])
        expect(form.get_by_text(words['editPullHint'])).to_be_visible()
        expect(form.get_by_role('button', name=words['saveChanges'])).to_be_disabled()
        assert member.evaluate('document.documentElement.scrollWidth <= innerWidth')
        form.get_by_role('button', name=words['cancel']).click()
    button.click()
    title = form.get_by_label(m['title'], exact=True)
    title.fill('Keep my draft')
    assert api(path, edit, admin, method='PATCH')['edit_revision'] == 1
    save = form.get_by_role('button', name=m['saveChanges'])
    save.click()
    expect(form.get_by_text(m['pullDraftStale'])).to_be_visible()
    expect(title).to_have_value('Keep my draft')
    expect(save).to_be_disabled()
    form.get_by_role('button', name=m['cancel']).click()
    button.click()
    expect(title).to_have_value(edit['title'])
    title.fill('Move protected files')
    form.get_by_role('textbox', name=m['description'], exact=True).fill('updated description')
    member.route(endpoint, lambda r: r.fulfill(json=dict(id='another', edit_revision=2)), times=1)
    save.click()
    expect(form.get_by_text(m['pullUnconfirmed'])).to_be_visible()
    expect(title).to_have_value('Move protected files')
    assert api(path, token=user)['edit_revision'] == 1
    with member.expect_response(lambda r: r.url == endpoint and r.request.method == 'PATCH') as saved:
        save.click()
    assert saved.value.status == 200 and saved.value.json()['edit_revision'] == 2
    expect(member.get_by_text('updated description', exact=True)).to_be_visible()
    assert not any(r['approved'] for r in api(path + '/diff', token=user)['path_approvals']['items'])
    api(path + '/reviews', dict(review, expected_revision=2), user, 201)
    for key, revision in [('closePull', 3), ('reopenPull', 4)]:
        action = member.get_by_role('button', name=m[key], exact=True)
        action.click()
        confirm = member.get_by_role('form', name=m[key])
        expect(confirm.get_by_text(m[key+'Hint'])).to_be_visible()
        with member.expect_response(lambda r: r.url == endpoint and r.request.method == 'PATCH') as changed:
            confirm.get_by_role('button', name=m[key]).click()
        assert changed.value.status == 200 and changed.value.json()['edit_revision'] == revision
        if revision == 3:
            expect(member.get_by_role('button', name=m['reopenPull'], exact=True)).to_be_visible()
            expect(member.get_by_role('textbox', name=m['reviews'])).to_have_count(0)
            api(path + '/reviews', dict(review, expected_revision=3), user, 409)
            api(path, dict(edit, expected_revision=3), user, 409, method='PATCH')
    expect(button).to_be_enabled()
    expect(member.get_by_text(m['olderVersion'].strip(), exact=False)).to_have_count(2)
    api(path + '/reviews', review, user, 409)
    api(path + '/reviews', dict(review, expected_revision=2), user, 409)
    api(path + '/merge', {}, user, 409)
    assert 'human approval' in api(path + '/merge', dict(expected_revision=4), user, 409)['error']
    assert not any(r['approved'] for r in api(path + '/diff', token=user)['path_approvals']['items'])
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        events = [json.loads(e) for e, in db.execute('SELECT event FROM audit_log WHERE event LIKE ? ORDER BY id',
                  ('%'+path.split('/')[-1]+'%',)) if 'pull_request.reviewed' not in e and 'edit_revision' in e]
        assert [e['event'] for e in events] == ['pull_request.created'] + ['pull_request.edited']*2 + [
            'pull_request.closed', 'pull_request.reopened']
        assert [e['edit_revision'] for e in events] == [0, 1, 2, 3, 4]
        assert events[1]['actor'] != events[2]['actor'] and 'updated description' not in str(events)
    print('Ordinary PR: mobile edits, three locales, stale draft, audit rollback, close/reopen and expired approvals OK')


def check_policy_receipts(base, page, admin, route):
    endpoint = base + '/api/v1/' + route
    card = page.locator('#repo-policy')
    field = card.locator('textarea')
    save = card.get_by_role('button', name=m['saveChanges'], exact=True)
    keep = card.get_by_role('button', name=m['policyKeepDraft'], exact=True)
    retry = card.get_by_role('button', name=m['retry'], exact=True)
    draft = '# draft\nprotected/ @admin\nprotected/ @admin'
    field.fill(draft)
    for status, revision, rules in [(201, 2, 'protected/ @admin'), (200, 1, 'protected/ @admin'),
                                    (200, 2, '* @admin'), (200, 2, '')]:
        calls = []

        def wrong(route, *, log=calls, code=status, version=revision, text=rules):
            log.append(route.request.method)
            if route.request.method == 'PUT':
                route.fulfill(status=code, json=dict(revision=version, rules=text))
            else:
                route.fulfill(json=dict(revision=1, rules='bad rule'))

        page.route(endpoint, wrong, times=2)
        save.click()
        expect(retry).to_be_visible()
        expect(card.get_by_text(m['policyUnconfirmed'])).to_be_visible()
        expect(field).not_to_be_editable()
        expect(save).to_be_disabled()
        expect(field).to_have_value(draft)
        assert calls == ['PUT', 'GET']
        retry.click()
        keep.click()
        expect(field).to_have_value(draft)
    # A concurrent operator replaces the rules. A stale write must not silently
    # acquire the new revision and overwrite them, even after a successful read.
    other = 'src/' + 'f'*160 + ' @admin'
    assert api(route, dict(revision=1, rules=other), admin, method='PUT')['revision'] == 2
    with page.expect_response(lambda r: r.url == endpoint and r.request.method == 'PUT') as conflict:
        save.click()
    assert conflict.value.status == 409
    expect(card.locator('pre')).to_have_text(other)
    previous = page.viewport_size
    for lang in ('en', 'zh-TW', 'zh-CN'):
        labels = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=360, height=820))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(card.get_by_text(labels['errors']['path_policy_changed'])).to_be_visible()
        expect(card.get_by_role('button', name=labels['saveChanges'])).to_be_disabled()
        expect(field).to_have_value(draft)
        assert card.evaluate('e=>e.scrollWidth<=e.clientWidth')
    page.set_viewport_size(previous)
    keep.click()
    writes = []

    def lost(receipt):
        writes.append(receipt.request.post_data_json)
        assert receipt.fetch().status == 200
        receipt.abort()

    page.route(endpoint, lost, times=1)
    save.click()
    expect(card.get_by_text(m['policyUnconfirmed'])).to_be_visible()
    expect(card.locator('pre')).to_have_text('protected/ @admin')
    expect(save).to_be_disabled()
    expect(field).to_have_value(draft)
    card.get_by_role('button', name=m['adoptLatest']).click()
    expect(field).to_have_value('protected/ @admin')
    expect(save).to_be_disabled()
    assert writes == [dict(revision=2, rules=draft)]
    assert api(route, token=admin) == dict(revision=3, rules='protected/ @admin')
    print('Path policy: bad receipts, locked drafts, refresh retry, trilingual conflict and lost committed write OK')


def check_path_approvals(directory, base, page, member, admin, user):
    route = 'repositories/alice/demo/path-approvals'
    api(route, token=user, status=403)
    api(route, token=fixture['STATIC'], status=403)
    assert api(route, token=admin) == dict(revision=0, rules='')
    page.goto(base + '/#/r/alice~demo/settings')
    page.reload()
    field = page.get_by_label(m['pathApprovals'], exact=True)
    field.fill('protected/ @bob')
    save = page.locator('form').filter(has=field).get_by_role('button', name=m['saveChanges'], exact=True)
    save.click()
    expect(page.get_by_text(m['errors']['invalid value: path approval rules'])).to_be_visible()
    field.fill('protected/ @admin')
    save.click()
    expect(page.get_by_text(m['pathPolicySaved'])).to_be_visible()
    assert api(route, token=admin) == dict(revision=1, rules='protected/ @admin')
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    check_policy_receipts(base, page, admin, route)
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
    item, = [i for i in api('notifications', token=user)['items'] if i['resource'] == pr]
    assert item['kind'] == 'review' and item['unread']
    member.goto(base + '/#/')
    member.reload()
    member.locator(f'a[href="#/pr/{pr}"]').filter(has_text=m['inboxReview']).click()
    expect(member).to_have_url(url)
    expect(member.get_by_text(m['platformRule'], exact=True)).to_be_visible()
    expect(member.get_by_text(m['checksForbidden'], exact=True)).to_be_visible()
    denied = api(path + '/checks', token=user)
    assert denied['dispatch'] == 'forbidden' and 'runs' not in denied
    api(path + '/checks', dict(path='.github/workflows/ci.yml', source_oid=diff['source_oid'],
                               target_oid=diff['target_oid']), user, 409)
    check_pull_changes(directory, base, member, admin, user, path, diff)
    with member.expect_response(base + '/api/v1/' + path + '/reviews') as review:
        member.get_by_role('button', name=m['terms']['approve'], exact=True).click()
    assert review.value.status == 201
    assert api(path + '/merge', dict(expected_revision=4), user, 409)['error'] == 'path_approval_required'
    pins = dict(expected_revision=4, source_oid=diff['source_oid'], target_oid=before)
    for method in ['squash', 'rebase']:
        body = dict(pins, method=method)
        api(path + '/merge', body, fixture['STATIC'], 403)
        api(path + '/merge', dict(method=method, expected_revision=4), user, 409)
        api(path + '/merge', dict(body, source_oid=before), user, 409)
        api(path + '/merge', dict(body, target_oid=diff['source_oid']), user, 409)
        assert api(path + '/merge', body, user, 409)['error'] == 'path_approval_required'
    api(path + '/merge', dict(pins, method='unexpected'), user, 422)
    assert git('--git-dir=' + str(repo), 'rev-parse', 'main') == before
    page.goto(url)
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_text(messages['awaitingSignature'], exact=True)).to_have_count(1)
        expect(page.get_by_text(messages['platformRule'], exact=True)).to_be_visible()
        method = page.get_by_role('combobox', name=messages['mergeMethod'], exact=True)
        for value in ['merge', 'rebase', 'squash']:
            method.select_option(value)
            expect(page.get_by_text(messages[value+'Hint'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    review_url = base + '/api/v1/' + path + '/reviews'
    pool_url = base + '/api/v1/' + path + '/merge-pool'
    merge_url = base + '/api/v1/' + path + '/merge'
    draft = page.get_by_role('textbox', name=m['reviews'], exact=True)
    draft.fill('Review before squash')
    approve = page.get_by_role('button', name=m['approveAndMerge'])
    attempts = []

    def forbid_merge(route):
        attempts.append('merge')
        route.abort()

    def bad_approval(route):
        attempts.append('review')
        receipt = dict(review.value.json(), reviewer='admin', body='Review before squash', target_oid='0'*40)
        route.fulfill(status=201, json=receipt)

    page.route(merge_url, forbid_merge)
    page.route(review_url, bad_approval, times=1)
    page.route(pool_url, lambda r: r.fulfill(json=dict(pr_id='other', run_id=None, candidate=None)), times=1)
    approve.click()
    expect(page.get_by_text(m['pullUnconfirmed'])).to_be_visible()
    expect(approve).to_be_disabled()
    expect(draft).to_have_value('Review before squash')
    page.get_by_role('alert').filter(has_text=m['refreshFailedShowingPreviousStatus']).get_by_role('button', name=m['retry']).click()
    expect(approve).to_be_enabled()
    assert attempts == ['review']
    page.unroute(merge_url, forbid_merge)
    with page.expect_request(merge_url) as sent:
        page.get_by_role('button', name=m['approveAndMerge']).click()
    assert sent.value.post_data_json == dict(pins, method='squash')
    expect(page.get_by_role('heading', name=m['reviewedChanges'] + ' 3', exact=True)).to_be_visible()
    expect(page.locator('.j-diff-file')).to_have_count(3)
    expect(page.locator('.j-diff-file h3').filter(has_text=m['binaryFile'])).to_have_count(2)
    expect(page.locator('.j-diff-line[data-side=target] code')).to_have_text('-unrelated/ @alice')
    assert git('--git-dir=' + str(repo), 'show', '-s', '--format=%P %s', 'main') == before + ' Move protected files'
    assert api(path + '/diff', token=user)['merge_method'] == 'squash'
    expect(page.get_by_text(m['squashMerge'], exact=False)).to_be_visible()
    api(path, dict(action='close', expected_revision=4), admin, 409, method='PATCH')
    assert all(i['resource'] != pr for i in api('notifications', token=user)['items'])
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        entry = json.loads(db.execute("SELECT event FROM audit_log WHERE event LIKE '%pull_request.merged%' ORDER BY id DESC LIMIT 1").fetchone()[0])
        assert entry['id'] == pr and entry['edit_revision'] == 4 and len(entry['path_approvals']) == 2
        assert entry['method'] == 'squash'
        assert all(r['approved'] for r in entry['path_approvals'])
    print('Mobile path approvals: trilingual merge methods, stale tips, binary rename, two signatures and squash audit OK')


def check_repository_checks(directory, base, member, admin, user, manager, task, permissions, grant, alice):
    run = api(f'tasks/{task}/runs', {}, user, 201)['id']
    branch = 'agent/' + run
    repo = directory / 'repos/alice/demo.git'
    work = directory / 'seed'

    def git(*args):
        return subprocess.check_output(['git', '-C', work, '-c', 'user.name=Demo',
                                        '-c', 'user.email=test@example.org', *args], text=True).strip()

    git('fetch', '-q', repo, 'main')
    git('checkout', '-q', '--detach', 'FETCH_HEAD')
    ci = '.github/workflows/ci.yml'
    workflow = (ROOT / 'scripts/demo-service' / ci).read_text(encoding='utf8')
    (work / ci).parent.mkdir(parents=True)
    (work / ci).write_text(workflow, encoding='utf8')
    (work / '.github/workflows/docs.yml').write_text(workflow.replace('**/*.py', 'docs/**'), encoding='utf8')
    git('add', '.')
    git('commit', '-qm', 'add checks')
    git('push', '-q', repo, 'HEAD:refs/heads/main')
    target = git('rev-parse', 'HEAD')
    (work / 'health.py').write_text('def health(): return {"status": "ok"}\n')
    (work / ci).write_text('on: push\njobs: {}\n')
    git('add', '.')
    git('commit', '-qm', 'proposal')
    git('push', '-q', repo, 'HEAD:refs/heads/' + branch)
    source = git('rev-parse', 'HEAD')
    pr = api('pull-requests', dict(owner='alice', repository='demo', title='Verify checks',
             source_branch=branch, target_branch='main'), user, 201)['id']
    path = 'pull-requests/' + pr + '/checks'
    api('pull-requests/' + pr, dict(action='close', expected_revision=0), admin, 409, method='PATCH')
    body = dict(source_oid=source, target_oid=target, path=ci)
    api(path, token=manager, status=403)
    api(path, body, manager, 403)
    api(path, body, user, 403)
    page = member.context.new_page()
    page.set_viewport_size(dict(width=360, height=800))
    page.goto(base + '/#/pr/' + pr)
    panel = page.locator('.j-repo-checks')
    start = panel.get_by_role('button', name=m['startCheck'])
    expect(panel.get_by_text(m['checksForbidden'])).to_be_visible()
    expect(start).to_have_count(0)
    api(permissions, grant(alice, can_use=True), admin)
    panel.get_by_role('button', name=m['refresh']).click()
    expect(start).to_be_enabled()
    api(path, dict(body, run_id=run), user, 409)
    expect(page.locator('.j-new-task')).to_be_hidden()
    draft = page.get_by_label(m['reviews'], exact=True)
    draft.fill('Keep this review while the source changes')
    git('commit', '--allow-empty', '-qm', 'updated proposal')
    git('push', '-q', repo, 'HEAD:refs/heads/' + branch)
    endpoint = base + '/api/v1/' + path
    with page.expect_response(lambda r: r.url == endpoint and r.request.method == 'POST') as stale:
        start.click()
    assert stale.value.status == 409 and stale.value.request.post_data_json == body
    expect(panel.get_by_role('alert')).to_have_text(m['branchesChangedReviewTheDiffAndApprovals'])
    expect(panel.get_by_role('link')).to_have_count(0)
    panel.get_by_role('button', name=m['refreshDiff']).click()
    expect(start).to_be_enabled()
    body['source_oid'] = git('rev-parse', 'HEAD')
    with page.expect_response(lambda r: r.url == endpoint and r.request.method == 'POST') as created:
        start.click()
    assert created.value.status == 201 and created.value.request.post_data_json == body
    rows = created.value.json()['items']
    assert len(rows) == 3 and all(row['state'] == 'queued' for row in rows)
    job = rows[0]['id']
    links = panel.get_by_role('link')
    expect(links).to_have_count(3)
    expect(links.first.get_by_text('variant=normal', exact=True)).to_be_visible()
    expect(start).to_have_count(0)
    api(path, body, user, 409)
    assert api(f'jobs/{job}/cancel', {}, user, 428)['error'] == 'job_version_required'
    api(f'jobs/{job}/cancel', dict(expected_version=rows[0]['state_version']), user)
    expect(links.first).to_contain_text(m['terms']['cancelled'], timeout=8000)
    for lang, width in [('en', 360), ('zh-TW', 390), ('zh-CN', 1440)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=900))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        page.evaluate('theme=>document.documentElement.dataset.theme=theme', 'dark' if lang == 'zh-TW' else 'light')
        for key in ('checksChanged', 'checksPaths', 'repoChecks'):
            expect(panel.get_by_text(messages[key], exact=True)).to_be_visible()
        expect(panel).to_contain_text(messages['checksAdvisory'].format(body['source_oid'][:8], target[:8]))
        expect(links.first).to_contain_text(messages['terms']['cancelled'])
        expect(draft if lang == 'zh-CN' else page.get_by_label(messages['reviews'], exact=True)).to_have_value(
            'Keep this review while the source changes')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            panel.evaluate('el => el.scrollIntoView({block:"center"})')
            page.screenshot(path=Path(folder) / f'checks-{lang}.png', animations='disabled')
    link = f'#/run/{run}?job={job}'
    expect(links.first).to_have_attribute('href', link)
    with page.expect_request(base + f'/api/v1/jobs/{job}/logs/stream'):
        links.first.click()
    expect(page).to_have_url(base + '/' + link)
    expect(page.locator('button[aria-expanded=true]').filter(has_text='verify[')).to_contain_text(ci)
    expect(page.get_by_text(m['waitingForSandbox'], exact=True)).to_be_visible()
    history = f'runs/{run}/jobs?limit=1&focus={job}'
    visible = api(history, token=user)
    assert visible['items'][0]['id'] == job and visible['counts'] == {'presubmit': 3} and visible['queued']
    assert visible['items'][0]['check_pr_id'] == pr
    assert visible['items'][0]['check_source_oid'] == body['source_oid']
    assert visible['items'][0]['check_target_oid'] == target
    assert not visible['missing'] and 'post_merge_discovery' not in visible
    page.go_back()
    expect(links).to_have_count(3)
    api(permissions, grant(alice), admin)
    expect(panel.get_by_text(m['checksForbidden'])).to_be_visible(timeout=8000)
    expect(links).to_have_count(0)
    assert not api(path, token=user)['items'] and len(api(path, token=admin)['items']) == 3
    hidden = api(history, token=user)
    assert hidden == api(f'runs/{run}/jobs?limit=1&focus=unknown', token=user)
    assert hidden == dict(items=[], counts={}, queued=False, workers=[], newer=False, older=False, missing=True)
    api(f'jobs/{job}/logs', token=user, status=403)
    # A regular branch chooses a Run only for job history. It must never
    # acquire agent publication, review or merge-pool associations.
    git('push', '-q', repo, 'HEAD:refs/heads/feature/ordinary', target + ':refs/heads/release')
    regular = dict(owner='alice', repository='demo', title='Ordinary check', source_branch='feature/ordinary')
    ordinary = api('pull-requests', regular, user, 201)['id']
    route = f'pull-requests/{ordinary}/checks'
    alternate = api('pull-requests', dict(regular, target_branch='release'), user, 201)['id']
    alternate_route = f'pull-requests/{alternate}/checks'
    record = api(f'tasks/{task}/runs', {}, user, 201)['id']
    foreign = api('tasks', dict(owner='bob', repository='demo', title='Private check'), manager, 201)['id']
    other = api(f'tasks/{foreign}/runs', {}, manager, 201)['id']
    request = dict(body, run_id=record)
    watch = route + '/watch'
    api(route, body, user, 409)
    for token in (manager, user, fixture['STATIC']):
        api(route, request, token, 403)
        api(watch, request, token, 403)
    api(watch, token=fixture['STATIC'], status=403)
    api(watch, dict(request, run_id=other), admin, 403)
    api(alternate_route + '/watch', request, admin, 403)
    api(path + '/watch', request, admin, 409)
    api(route, dict(body, run_id=other), admin, 403)
    api(alternate_route, request, admin, 403)
    assert api(alternate_route, token=admin)['dispatch'] == 'unlinked'
    assert 'runs' not in api(route, token=fixture['STATIC'])
    api(permissions, grant(alice, can_use=True), admin)
    api(route, dict(body, run_id=other), user, 403)
    api(route, dict(request, runner_server_id='missing'), user, 403)
    api(route, dict(request, source_oid=source), user, 409)
    api(watch, dict(request, source_oid=source), user, 409)
    api(watch, dict(request, target_oid=source), user, 409)
    api(watch, dict(request, runner_server_id='missing'), user, 422)
    api(watch, dict(request, actor=alice), user, 422)
    api(watch, dict(request, path='health.py'), user, 409)
    preview = api(route, token=user)
    assert preview['dispatch'] == 'select_run' and not preview['items']
    assert record in [r['id'] for r in preview['runs']] and other not in str(preview)
    assert 'runs' not in api(route + '?results_only=true', token=user)
    checks_url = base + '/api/v1/' + route
    page.route(checks_url, lambda r: r.fulfill(json=dict(preview, pr_id=alternate)), times=1)
    page.goto(base + '/#/pr/' + ordinary)
    expect(panel.get_by_role('alert')).to_be_visible()
    expect(start).to_have_count(0)
    panel.get_by_role('button', name=m['refresh']).click()
    expect(start).to_be_disabled()
    for lang, width in [('zh-TW', 360), ('en', 820), ('en', 960), ('zh-CN', 375)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=820))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(panel.get_by_text(messages['checkRunHint'])).to_be_visible()
        chooser = panel.get_by_role('combobox', name=messages['checkRunLabel'])
        expect(chooser).to_have_value('')
        subscription = panel.get_by_role('combobox', name=messages['prWatchLabel'])
        expect(subscription).to_have_value('')
        subscription.select_option(ci)
        enable = panel.get_by_role('button', name=messages['prWatchStart'])
        expect(enable).to_be_disabled()
        if width <= 820:
            for control in (enable, subscription, chooser, panel.get_by_role('button', name=messages['startCheck'])):
                box = control.bounding_box()
                assert box['height'] >= 44 and box['x'] >= 0 and box['x'] + box['width'] <= width, (lang, width, box)
        subscription.select_option('')
        assert page.locator('.j-review-actions').evaluate('''bar => {
            const bounds = bar.getBoundingClientRect();
            return [...bar.querySelectorAll('button')].every(button => {
                const box = button.getBoundingClientRect();
                return box.left >= bounds.left && box.right <= bounds.right && box.height >= 44 &&
                       button.scrollHeight <= button.clientHeight && button.scrollWidth <= button.clientWidth;
            });
        }'''), (lang, width)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    draft.fill('Keep this review through a failed read-back')
    chooser.select_option(record)
    # Reject a batch for another revision, then fail the read-back. Never replay the write.
    wrong = dict(pr_id=ordinary, edit_revision=0, target_oid=target, source_oid=source, workflow=ci,
                 items=[dict(row, run_id=record) for row in rows])
    attempts = []

    def wrong_batch(r):
        attempts.append(r.request.method)
        if r.request.method == 'POST':
            r.fulfill(status=201, json=wrong)
        else:
            r.fulfill(status=503, json={})

    page.route(checks_url, wrong_batch, times=2)
    start.click()
    expect(panel.get_by_text(m['checksUnconfirmed'])).to_be_visible()
    expect(panel.get_by_role('alert')).to_have_count(2)
    expect(start).to_have_count(0)
    assert attempts == ['POST', 'GET'] and wrong['source_oid'] != request['source_oid']
    panel.get_by_role('button', name=m['refresh']).click()
    chooser.select_option(record)
    expect(draft).to_have_value('Keep this review through a failed read-back')
    correct = dict(wrong, source_oid=request['source_oid'])
    for status, result in [(200, correct), (201, dict(correct, workflow='.github/workflows/docs.yml')),
                           (201, dict(correct, items=rows)), (201, dict(correct, items=[correct['items'][0]]*3))]:
        def bad_receipt(r, *, status=status, result=result):
            assert r.request.method == 'POST'
            r.fulfill(status=status, json=result)

        page.route(checks_url, bad_receipt, times=1)
        with page.expect_response(lambda r: r.url == checks_url and r.request.method == 'GET'):
            start.click()
        expect(start).to_be_enabled()
        expect(panel.get_by_text(m['checksUnconfirmed'])).to_be_visible()
    draft.fill('')
    with page.expect_response(lambda r: r.url == base + '/api/v1/' + route and r.request.method == 'POST') as accepted:
        start.click()
    assert accepted.value.status == 201 and accepted.value.request.post_data_json == request
    items = accepted.value.json()['items']
    assert len(items) == 3 and all(j['trust_level'] == 'presubmit' and j['run_id'] == record for j in items)
    assert json.loads(items[0]['commands'])[:2] == [['__jewel_checkout__', regular['source_branch'], '', 'pinned'],
                                                  ['git', 'checkout', '--detach', request['source_oid']]]
    expect(links).to_have_count(3)
    expect(panel.get_by_role('alert')).to_have_count(0)
    expect(links.first).to_have_attribute('href', f'#/run/{record}?job={items[0]["id"]}')
    expect(chooser).to_have_count(0)
    assert api(f'pull-requests/{ordinary}/merge-pool', token=admin)['run_id'] is None
    assert api(f'runs/{record}', token=user)['state'] == 'Created'
    api(route, dict(body, run_id=run), user, 409)
    links.first.click()
    back = page.locator(f'a[href="#/pr/{ordinary}"]').filter(has_text=m['pullRequestsTab'])
    expect(back).to_be_visible()
    for oid in (request['source_oid'], target):
        expect(back.locator('..').get_by_text(oid, exact=True)).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    back.click()
    expect(links).to_have_count(3)
    subscription.select_option(ci)
    chooser.select_option(record)
    receipts = []
    # A matching workflow on a different branch pair must not count as approval.
    definition = next(w for w in preview['workflows'] if w['path'] == ci)
    subscription_receipt = dict(id=record, pr_id=ordinary, run_id=record, path=ci, digest=definition['digest'],
                                source_branch=regular['source_branch'], target_branch='main', due=1, failures=0,
                                source_oid=None, target_oid=None, outcome=None)
    for change in [dict(target_branch='release'), dict(digest='0'*64), dict(run_id=run)]:
        unrelated = dict(subscription_receipt, **change)
        page.route(checks_url + '/watch', lambda r, *, data=unrelated: r.fulfill(status=201, json=data), times=1)
        with page.expect_response(lambda r: r.url == checks_url and r.request.method == 'GET'):
            enable.click()
        expect(panel.get_by_text(m['checksUnconfirmed'])).to_be_visible()
        expect(subscription).to_have_value('')
        subscription.select_option(ci)
        chooser.select_option(record)

    def lose_subscription(route):
        response = route.fetch()
        receipts.append((route.request.post_data_json, response.status, response.json()))
        route.abort()

    page.route(base + '/api/v1/' + watch, lose_subscription, times=1)
    enable.click()
    stop = panel.get_by_role('button', name=m['prWatchStop'])
    expect(stop).to_be_enabled(timeout=10000)
    expect(panel.get_by_text(m['checksUnconfirmed'])).to_be_visible()
    assert len(receipts) == 1 and receipts[0][:2] == (request, 201), receipts
    saved = receipts[0][2]
    assert 'actor' not in saved and 'delegated_by' not in saved
    assert saved['digest'] == hashlib.sha256(subprocess.check_output(['git', '-C', work, 'show', target + ':' + ci])).hexdigest()
    assert stop.bounding_box()['height'] >= 44
    api(watch, request, admin, 409)
    stop_url = watch + '/' + saved['id'] + '/stop'
    api(stop_url, {}, fixture['STATIC'], 403)
    api(stop_url, {}, manager, 403)

    def scanned(outcome, head=None, into=None):
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute('UPDATE pr_watches SET due=0 WHERE pr_id=? AND due IS NOT NULL', (ordinary,))
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            value = api(watch, token=user)['watch']
            if value and value['outcome'] == outcome and (not head or value['source_oid'] == head) and (
                    not into or value['target_oid'] == into):
                return value
            time.sleep(.1)
        raise TimeoutError((outcome, value))

    scanned('existing', request['source_oid'], target)
    assert len(api(route, token=user)['items']) == 3
    git('commit', '--allow-empty', '-qm', 'ordinary source update')
    head = git('rev-parse', 'HEAD')
    git('push', '-q', repo, 'HEAD:refs/heads/feature/ordinary')
    scanned('queued', head, target)
    latest = api(route + '?results_only=true', token=user)
    assert len(latest['items']) == 3 and latest['watch']['id'] == saved['id']
    first = api('jobs/' + latest['items'][0]['job_id'], token=user)
    assert first['trust_level'] == 'presubmit' and first['run_id'] == record
    assert json.loads(first['commands'])[1] == ['git', 'checkout', '--detach', head]
    api(route, dict(request, source_oid=head), user, 409)
    git('checkout', '-q', '--detach', target)
    git('commit', '--allow-empty', '-qm', 'ordinary target update')
    into = git('rev-parse', 'HEAD')
    git('push', '-q', repo, 'HEAD:refs/heads/main')
    scanned('queued', head, into)
    assert len(api(route, token=user)['items']) == 3
    assert api(f'runs/{record}', token=user)['state'] == 'Created'
    assert api(f'pull-requests/{ordinary}/merge-pool', token=admin)['run_id'] is None
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        assert db.execute('SELECT count(*),count(DISTINCT graph_id) FROM jobs WHERE run_id=? AND delegated_by=?',
                          (record, alice)).fetchone() == (9, 3)
    (work / ci).write_text(workflow + '\n# changed\n', encoding='utf8')
    git('commit', '-qam', 'new definition needs explicit approval')
    git('push', '-q', repo, 'HEAD:refs/heads/main')
    assert scanned('changed')['due'] is None
    assert not api(route, token=user)['items']
    page.reload()
    expect(panel.get_by_text(m['prWatchPaused'])).to_be_visible()
    page.route(base + '/api/v1/' + stop_url, lambda r: r.fulfill(
        json=dict(stopped=True, pr_id=ordinary, watch_id=record)), times=1)
    stop.click()
    expect(panel.get_by_text(m['checksUnconfirmed'])).to_be_visible()
    expect(stop).to_be_enabled()
    stop.click()
    expect(subscription).to_be_enabled()
    expect(panel.get_by_role('alert')).to_have_count(0)
    api(stop_url, {}, admin, 404)
    git('revert', '--no-edit', 'HEAD')
    git('push', '-q', repo, 'HEAD:refs/heads/main')
    target = body['target_oid'] = git('rev-parse', 'HEAD')
    git('checkout', '-q', '--detach', request['source_oid'])
    filtered = api(watch, dict(request, source_oid=head, target_oid=target, path='.github/workflows/docs.yml'), user, 201)
    assert filtered['id'] != saved['id']
    api(stop_url, {}, admin, 404)
    scanned('filtered', head, target)
    page.reload()
    expect(stop).to_be_enabled()
    expect(links).to_have_count(0)
    api(route, dict(request, source_oid=head, target_oid=target), user, 201)
    panel.get_by_role('button', name=m['refresh']).click()
    expect(links).to_have_count(3)
    api(permissions, grant(alice), admin)
    assert api(watch, token=admin)['watch'] is None
    expect(panel.get_by_text(m['checksForbidden'])).to_be_visible(timeout=8000)
    expect(links).to_have_count(0)
    print('Ordinary PR: explicit same-repository Run, exact pins, no agent binding, trilingual UI and revocation OK')
    api(permissions, grant(alice, can_use=True), admin)
    assert api(watch, token=user)['watch'] is None
    api(watch, dict(request, source_oid=head, target_oid=target, path='.github/workflows/docs.yml'), user, 201)
    api('pull-requests/' + ordinary, dict(action='close', expected_revision=0), user, method='PATCH')
    api('pull-requests/' + ordinary, dict(action='reopen', expected_revision=1), user, method='PATCH')
    assert api(watch, token=user)['watch'] is None
    old = dict(request, source_oid=head, target_oid=target, path='.github/workflows/docs.yml')
    api(watch, old, user, 409)
    api(route, old, user, 409)
    current = api(watch, dict(old, expected_revision=2), user, 201)
    api(watch + '/' + current['id'] + '/stop', {}, user)
    print('Ordinary PR watch: lost receipt, deduplication, both heads, digest pause, mobile stop and final grant removal OK')
    auto = api(f'tasks/{task}/runs', {}, user, 201)['id']
    dispatch = f'runs/{auto}/dispatch'
    for invalid in [dict(auto_checks='true'), dict(auto_checks=True, actor=alice), dict(post_merge_checks=1)]:
        api(dispatch, invalid, user, 422)
    api(dispatch, dict(auto_checks=True, post_merge_checks=True), user, 403)
    api(dispatch, dict(post_merge_checks=True), fixture['STATIC'], 403)
    page.goto(base + '/#/run/' + auto)
    page.reload()
    toggle = page.get_by_role('checkbox', name=m['autoChecks'])
    expect(toggle).not_to_be_checked()
    expect(page.get_by_role('checkbox', name=m['postMergeChecks'])).to_have_count(0)
    toggle.check()
    panels = page.locator('.j-run-panels')
    expect(panels).to_be_visible()
    for lang, width in [('en', 360), ('zh-TW', 390), ('zh-CN', 1440)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=850))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_role('checkbox', name=messages['autoChecks'])).to_be_checked()
        if width < 820:
            assert panels.evaluate('el=>getComputedStyle(el).gridTemplateColumns.split(" ").length===1')
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    with page.expect_response(base + '/api/v1/' + dispatch) as accepted:
        page.get_by_role('button', name=m['dispatchAgent']).click()
    assert accepted.value.status == 202 and accepted.value.request.post_data_json == dict(auto_checks=True)
    api(dispatch, {}, user, 409)
    branch = 'agent/' + auto
    git('push', '-q', repo, 'HEAD:refs/heads/' + branch)
    auto_pr = secrets.token_hex(16)
    checks = f'pull-requests/{auto_pr}/checks'
    # The disposable worker cannot run an agent. Seed its publication at the
    # outbox boundary and hold discovery until the first empty UI read.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        assert db.execute('SELECT run_id,actor FROM check_subscriptions').fetchall() == [(auto, alice)]
        with db:
            db.execute('''INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch)
                          SELECT ?,repository_id,title,'',?,target_branch FROM pull_requests WHERE id=?''',
                       (auto_pr, branch, pr))
            db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (auto,))
            db.execute("UPDATE agent_dispatch SET phase='review',pr_id=? WHERE run_id=?", (auto_pr, auto))

        def publish(attempt, head, into):
            with db:
                db.execute('''INSERT INTO pending_checks(attempt,run_id,pr_id,source_oid,target_oid,due)
                              VALUES(?,?,?,?,?,'2099-01-01')''', (attempt, auto, auto_pr, head, into))

        def discover(attempt, outcome):
            with db:
                db.execute('UPDATE pending_checks SET due=CURRENT_TIMESTAMP WHERE attempt=?', (attempt,))
            deadline = time.monotonic() + 20
            while time.monotonic() < deadline:
                row = db.execute('''SELECT event FROM audit_log WHERE json_valid(event)
                    AND event->>'$.event'='workflow.discovery' AND event->>'$.publication'=?''', (attempt,)).fetchone()
                if row:
                    receipt = json.loads(row[0])
                    assert receipt['actor'] == alice and receipt['outcome'] == outcome, receipt
                    return
                time.sleep(.15)
            raise TimeoutError(attempt)

        publish('stale', source, target)
        assert not api(checks + '?results_only=true', token=user)['discovery_pending']
        discover('stale', 'stale')
        publish('revoked', body['source_oid'], target)
        api(permissions, grant(alice), admin)
        assert not api(checks + '?results_only=true', token=user)['discovery_pending']
        discover('revoked', 'ineligible')
        assert not api(checks, token=admin)['items']
        api(permissions, grant(alice, can_use=True), admin)
        publish('matching', body['source_oid'], target)
        page.goto(base + '/#/pr/' + auto_pr)
        expect(panel.get_by_text(m['discoveringChecks'])).to_be_visible()
        expect(start).to_have_count(0)
        draft.fill('Review during discovery')
        discover('matching', 'matched')
        expect(links).to_have_count(3, timeout=10000)
        expect(panel.get_by_text(m['discoveringChecks'])).to_have_count(0)
        expect(draft).to_have_value('Review during discovery')
        assert db.execute('SELECT DISTINCT delegated_by FROM jobs WHERE run_id=?', (auto,)).fetchall() == [(alice,)]
        api(checks, body, user, 409)
        page.close()

        # Each definition is individually legal. Aggregate limits apply before
        # inserting any graph, even the small matching ci.yml from above.
        git('checkout', '-q', '--detach', target)
        for kind, count, padding in [('instances', 130, 0), ('bytes', 80, 60000), ('invalid', 0, 0)]:
            matrix = f'on: pull_request\njobs:\n  large:\n    matrix: {{n: {list(range(count))}}}\n'
            matrix += '    steps: [{run: echo ok' + 'x' * padding + '}]\n'
            for name in ['a', 'b']:
                (work / f'.github/workflows/{name}.yml').write_text(matrix, encoding='utf8')
            git('add', '.')
            git('commit', '-qm', kind)
            git('push', '-q', repo, 'HEAD:refs/heads/main')
            target = git('rev-parse', 'HEAD')
            publish(kind, body['source_oid'], target)
            discover(kind, 'limit_exceeded' if count else 'invalid_definition')
            result = api(checks, token=user)
            assert sum(f['matches'] for f in result['workflows']) == (3 if count else 1), result
            assert len(result['items']) == (0 if count else 3) and not result['discovery_pending']

        # A temporarily missing ref must be retried, then acknowledged once.
        git('push', '-q', repo, ':refs/heads/' + branch)
        publish('unavailable', body['source_oid'], target)
        for failure in range(1, 6):
            with db:
                db.execute('UPDATE pending_checks SET due=CURRENT_TIMESTAMP WHERE run_id=?', (auto,))
            deadline = time.monotonic() + 10
            while time.monotonic() < deadline:
                row = db.execute('SELECT failures,unixepoch(due)-unixepoch() FROM pending_checks WHERE run_id=?',
                                 (auto,)).fetchone()
                if row and row[0] == failure:
                    assert 2**(failure-1)-1 <= row[1] <= 2**(failure-1), row
                    break
                time.sleep(.05)
            else:
                raise TimeoutError((failure, row))
        discover('unavailable', 'unavailable')
        assert not db.execute('SELECT 1 FROM pending_checks WHERE run_id=?', (auto,)).fetchall()
        git('push', '-q', repo, body['source_oid'] + ':refs/heads/' + branch)
        # 4 existing workflows plus 29 new ones. The same immutable snapshot
        # cannot become valid on retry; no graph may be partially dispatched.
        for i in range(29):
            (work / f'.github/workflows/extra-{i}.yml').write_text(workflow, encoding='utf8')
        git('add', '.github/workflows')
        git('commit', '-qm', 'too many definitions')
        git('push', '-q', repo, 'HEAD:refs/heads/main')
        target = git('rev-parse', 'HEAD')
        publish('too-many-files', body['source_oid'], target)
        discover('too-many-files', 'limit_exceeded')
        for request in [None, dict(body, target_oid=target)]:
            assert api(checks, request, user, 413)['error'] == 'workflow file limit exceeded'
        assert not api(checks + '?results_only=true', token=user)['items']
        api(permissions, grant(alice), admin)
    print('Opt-in dispatch, stale publication, revoked grant, automatic matrix and discovery polling OK')
    print('Aggregate instance and byte budgets, invalid definitions and bounded Git retries OK')
    print('PR checks: current pair, retained review, trilingual matrix results, exact log link and revoked access OK')


def check_post_merge(directory, base, admin_page, admin, user, task):
    work = directory / 'seed'
    repo = directory / 'repos/alice/demo.git'

    def git(*args):
        return subprocess.check_output(['git', '-C', work, '-c', 'user.name=Demo',
                                        '-c', 'user.email=test@example.org', *args], text=True).strip()

    # Replace the previous limit fixtures with one definition and prove a PR
    # cannot select a different command for its own merge event.
    git('fetch', '-q', repo, 'main')
    git('checkout', '-q', '--detach', 'FETCH_HEAD')
    git('rm', '-qr', '.github/workflows')
    path = '.jewel/workflows/after.yml'
    (work / path).parent.mkdir(exist_ok=True)
    workflow = ('on: jewel.merged\njobs:\n  verify-merged:\n    secrets:\n      CHECK_KEY: ${{ secrets.MERGE_KEY }}\n'
                '    steps:\n      - uses: actions/checkout@v7\n      - run: echo original\n')
    (work / path).write_text(workflow, encoding='utf8')
    git('add', path)
    git('commit', '-qm', 'Check merges')
    git('push', '-q', repo, 'HEAD:refs/heads/main')
    target = git('rev-parse', 'HEAD')
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    endpoint = 'runs/' + run
    preview = endpoint + '/workflow-grant'
    for actor in (user, fixture['STATIC']):
        api(preview, token=actor, status=403)
    assert api(preview, token=admin)['items'] == [dict(path=path, reason='unavailable')]
    vault = 'admin/workflow-values/instance'
    key = dict(name='MERGE_KEY', kind='secret', value=secrets.token_hex(30))
    saved = api(vault, key, admin)
    binding = dict(job='verify-merged', env='CHECK_KEY', scope='instance', kind='secret', name='MERGE_KEY', revision=saved['revision'])
    approval = dict(branch='main', revision=target, path=path, bindings=[binding])
    def submit(grant, status):
        api(endpoint + '/dispatch', dict(post_merge_checks=True, workflow_grant=grant), admin, status)
    api(endpoint + '/dispatch', dict(workflow_grant=approval), admin, 400)
    api(endpoint + '/jobs', dict(workflow=workflow, trust_level='postsubmit'), admin, 400)
    for bad in [dict(revision='0'*40), dict(branch='other'), dict(path='../bad'), dict(bindings=[]),
                *(dict(bindings=[dict(binding, **{field: 'other'})]) for field in binding)]:
        submit(dict(approval, **bad), 409)
    assert api(endpoint, token=admin)['state'] == 'Created'
    page = admin_page.context.new_page()
    page.goto(base + '/#/run/' + run)
    toggle = page.get_by_role('checkbox', name=m['postMergeChecks'])
    expect(toggle).not_to_be_checked()
    invalid_grant = dict(branch='main', revision=target, items=[dict(path=path, bindings=[binding, binding])])
    page.route(base + '/api/v1/' + preview, lambda route: route.fulfill(json=invalid_grant), times=1)
    toggle.check()
    panel = page.get_by_role('region', name=m['grantTitle'])
    expect(panel.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
    expect(page.get_by_role('button', name=m['dispatchAgent'])).to_be_disabled()
    panel.get_by_role('button', name=m['refresh']).click()
    choice = panel.get_by_role('combobox')
    expect(choice).to_have_value('')
    choice.select_option(path)
    confirm = panel.get_by_role('checkbox', name=m['grantConfirm'])
    expect(confirm).not_to_be_checked()
    dispatch = page.get_by_role('button', name=m['dispatchAgent'])
    expect(dispatch).to_be_disabled()
    confirm.check()
    expect(dispatch).to_be_enabled()
    toggle.uncheck()
    toggle.check()
    expect(choice).to_have_value('')
    choice.select_option(path)
    expect(confirm).not_to_be_checked()
    confirm.check()
    saved = api(vault, dict(key, value=secrets.token_hex(30), expected_revision=saved['revision']), admin)
    submit(approval, 409)
    binding['revision'] = saved['revision']
    panel.get_by_role('button', name=m['refresh']).click()
    expect(choice).to_have_value('')
    choice.select_option(path)
    expect(panel).to_contain_text(saved['revision'][-12:])
    expect(confirm).not_to_be_checked()
    confirm.check()
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_role('checkbox', name=messages['postMergeChecks'])).to_be_checked()
        region = page.get_by_role('region', name=messages['grantTitle'])
        expect(region.get_by_role('checkbox', name=messages['grantConfirm'])).to_be_checked()
        expect(region).to_contain_text('CHECK_KEY ← MERGE_KEY')
        expect(region).to_contain_text(messages['grantWaiting'])
        assert key['value'] not in page.content()
        expect(page.get_by_role('checkbox', name=messages['autoChecks'])).not_to_be_checked()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    with page.expect_response(base + '/api/v1/' + endpoint + '/dispatch') as accepted:
        page.get_by_role('button', name=m['dispatchAgent']).click()
    assert accepted.value.status == 202 and accepted.value.request.post_data_json == dict(auto_checks=False, post_merge_checks=True, workflow_grant=approval)
    branch = 'agent/' + run
    (work / path).write_text(workflow.replace('original', 'replacement'), encoding='utf8')
    git('commit', '-qam', 'Update workflow')
    git('push', '-q', repo, 'HEAD:refs/heads/' + branch)
    source = git('rev-parse', 'HEAD')
    pr = secrets.token_hex(16)
    url = 'pull-requests/' + pr
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        # Only synthesize the absent worker's publication. Review, Git merge,
        # version recording, discovery and job planning use the real server.
        with db:
            db.execute('''INSERT INTO pull_requests(id,repository_id,title,body,source_branch,target_branch)
                          SELECT ?,repository_id,title,'',?,'main' FROM tasks WHERE id=?''', (pr, branch, task))
            db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (run,))
            db.execute("UPDATE agent_dispatch SET phase='review',pr_id=? WHERE run_id=?", (pr, run))
            db.execute('''CREATE TRIGGER hold_discovery AFTER UPDATE OF attempt ON merge_check_subscriptions
                          BEGIN UPDATE merge_check_subscriptions SET due='2099-01-01' WHERE run_id=NEW.run_id; END''')
        api(url + '/reviews', dict(source_oid=source, target_oid=target, decision='approve'), admin, 201)
        assert api(endpoint + '/jobs', token=admin) == dict(items=[])
        api(url + '/merge', {}, admin)
        assert api(endpoint + '/jobs', token=admin) == dict(items=[], post_merge_discovery='pending')
        git('fetch', '-q', repo, 'main')
        git('checkout', '-q', '--detach', 'FETCH_HEAD')
        merge = git('rev-parse', 'HEAD')
        assert git('show', '-s', '--format=%P', 'HEAD') == target + ' ' + source
        git('commit', '--allow-empty', '-qm', 'Later version')
        git('push', '-q', repo, 'HEAD:refs/heads/main', ':refs/heads/' + branch)
        page.reload()
        expect(page.get_by_text(m['discoveringChecks'], exact=True)).to_be_visible()
        with db:
            db.execute('DROP TRIGGER hold_discovery')
            db.execute('UPDATE merge_check_subscriptions SET due=CURRENT_TIMESTAMP WHERE run_id=?', (run,))
        check = page.get_by_role('button').filter(has_text='verify-merged')
        expect(check).to_contain_text(merge[:8], timeout=20000)
        check.click()
        expect(page.locator('code').filter(has_text=merge)).to_be_visible()
        expect(panel).to_contain_text(m['grantUnused'])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        page.close()
        result = api(endpoint + '/jobs', token=admin)
        assert result['post_merge_discovery'] == 'matched'
        job, = result['items']
        assert job['merge_oid'] == merge and job['trust_level'] == 'postsubmit'
        assert db.execute('SELECT count(*) FROM workflow_grants WHERE run_id=?', (run,)).fetchone() == (1,)
        assert db.execute('SELECT count(*) FROM trusted_jobs WHERE job_id=?', (job['id'],)).fetchone() == (0,)
        assert 'CHECK_KEY' not in json.dumps(job)
        assert job['workflow_name'] == path and 'original' in job['commands'] and 'replacement' not in job['commands']
        assert json.loads(job['commands'])[:2] == [['__jewel_checkout__', 'main', '', 'pinned'], ['git', 'checkout', '--detach', merge]]
        assert api(endpoint + '/jobs', token=user) == dict(items=[])
        assert not api(url + '/checks', token=admin)['items']
        api('jobs/' + job['id'] + '/execute', dict(argv=['true']), admin, 409)
        api('jobs/' + job['id'] + '/logs', token=user, status=403)
    # A new Run sees the advanced target. Revoke before the merge, without
    # relying on the tip staying fixed or removing the shared vault entry.
    other = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    endpoint = 'runs/' + other
    pin = dict(path=path, branch='main', revision=git('rev-parse', 'HEAD'))
    submit(dict(pin, bindings=[binding]), 202)
    revoke = endpoint + '/workflow-grant/revoke'
    history = endpoint + '/jobs?limit=25'
    for actor in (user, fixture['STATIC']):
        assert 'workflow_grant' not in api(history, token=actor)
        api(revoke, pin, actor, 403)
    for bad in (dict(branch='other'), dict(path='other'), dict(revision=target)):
        api(revoke, dict(pin, **bad), admin, 409)
    assert api(history, token=admin)['workflow_grant'] == dict(pin, attached=False, revoked=False)
    page = admin_page.context.new_page()
    page.set_viewport_size(dict(width=360, height=800))
    page.goto(base + '/#/run/' + other)
    panel = page.get_by_role('region', name=m['grantTitle'])
    button = panel.get_by_role('button', name=m['grantRevoke'])
    page.once('dialog', lambda d: d.dismiss())
    button.click()
    assert not api(history, token=admin)['workflow_grant']['revoked']
    page.route(base + '/api/v1/' + revoke, lambda route: route.fulfill(json={'revoked': False}), times=1)
    page.once('dialog', lambda d: d.accept())
    button.click()
    expect(panel.get_by_role('alert')).to_have_text(m['jobUnconfirmed'])
    page.once('dialog', lambda d: d.accept())
    with page.expect_response(base + '/api/v1/' + revoke) as revoked:
        button.click()
    assert revoked.value.status == 200 and revoked.value.request.post_data_json == pin
    expect(panel).to_contain_text(m['grantRevoked'])
    expect(button).to_have_count(0)
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.close()
    api(revoke, pin, admin, 409)
    assert api(history, token=admin)['workflow_grant']['revoked']
    assert not api(f'runs/{run}/jobs?limit=25', token=admin)['workflow_grant']['revoked']
    api(vault + '/' + saved['revision'] + '/remove', {}, admin)
    print('Post-merge workflow: trilingual grant, stale and forged grants refused, edited workflow stripped, exact commit and mobile receipt OK')


def check_manual_workflow(directory, base, member, admin, user, manager, task, permissions, grant, alice, admin_page):
    work = directory / 'seed'
    repo = directory / 'repos/alice/demo.git'
    path = '.github/workflows/ci.yml'
    run = api(f'tasks/{task}/runs', {}, user, 201)['id']
    endpoint = 'runs/' + run + '/workflows'
    url = base + '/api/v1/' + endpoint

    def git(*args):
        return subprocess.check_output(['git', '-C', work, '-c', 'user.name=Demo',
                                        '-c', 'user.email=test@example.org', *args], text=True).strip()

    def advance():
        git('commit', '--allow-empty', '-qm', 'advance main')
        git('push', '-q', repo, 'HEAD:refs/heads/main')
        return git('rev-parse', 'HEAD')

    assert api(endpoint, token=admin)['items'] == []  # jewel.merged only
    no_match = api(endpoint + '?event=jewel.run', token=admin)
    assert not no_match.pop('items')
    assert api('runs/' + run + '/dispatch', dict(run_checks=no_match), admin, 422)['error'] == 'no_run_workflow'
    (work / path).parent.mkdir(parents=True, exist_ok=True)
    workflow = (ROOT / 'scripts/demo-service' / path).read_text(encoding='utf8')
    (work / path).write_text(workflow, encoding='utf8')
    invalid = '.github/workflows/override.yml'
    (work / invalid).write_text(workflow.replace('checkout@v7', 'checkout@v7\n        with: {ref: other}'), encoding='utf8')
    git('add', path, invalid)
    original = advance()
    body = dict(branch='main', revision=original, path=path, request_id=secrets.token_hex(16))
    for token in (manager, fixture['STATIC'], user):
        api(endpoint, token=token, status=403)
        api(endpoint, body, token, 403)
    api(permissions, grant(alice, can_use=True), admin)
    preview = api(endpoint, token=user)
    valid, broken = preview['items']
    assert valid == dict(path=path, jobs=3) and 'override ref' in broken['reason'], preview
    api(endpoint, dict(body, path=invalid), user, 400)
    api(endpoint, dict(body, path='.jewel/workflows/after.yml'), user, 400)
    api(endpoint, dict(body, path='../ci.yml'), user, 404)
    api(endpoint, dict(body, request_id=''), user, 400)
    api(endpoint, dict(body, trust_level='postsubmit'), user, 422)
    page = member.context.new_page()
    page.goto(base + '/#/run/' + run)
    panel = page.locator('.j-manual-workflow')
    page.route(url, lambda route: route.fulfill(json=dict(preview, items=[valid, valid])), times=1)
    panel.get_by_role('button', name=m['manualWorkflow']).click()
    expect(panel.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
    with page.expect_response(url) as repaired:
        panel.get_by_role('button', name=m['refresh']).click()
    assert repaired.value.headers['cache-control'] == 'no-store'
    expect(panel).to_contain_text(original)
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(panel.get_by_role('button', name=messages['runWorkflowJobs'].replace('{0}', '3'))).to_be_enabled()
        expect(panel).to_contain_text(messages['errors'][broken['reason']])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    start = panel.get_by_role('button', name=m['runWorkflowJobs'].replace('{0}', '3'))
    revision = advance()
    start.click()
    expect(panel.get_by_role('alert')).to_have_text(m['workflowChanged'])
    expect(panel).to_contain_text(revision)
    assert api('runs/' + run + '/jobs', token=admin)['items'] == []
    receipts = []

    def lose_receipt(route):
        response = route.fetch()
        receipts.append((route.request.post_data_json, response.json()))
        route.abort()

    page.route(url, lose_receipt, times=1)
    start.click()
    expect(panel.get_by_role('alert')).to_have_text(m['workflowUncertain'])
    expect(panel.get_by_role('button', name=m['refresh'])).to_be_disabled()
    request, result = receipts[0]
    rows = result['items']
    assert len(rows) == 3 and all(j['dispatch_oid'] == revision and j['trust_level'] == 'presubmit' for j in rows)
    assert all(json.loads(j['commands'])[1] == ['git', 'checkout', '--detach', revision] for j in rows[:2])
    dependency, = json.loads(rows[2]['needs'])
    assert dependency.endswith(':verify') and all(j['job_key'].startswith(dependency + '[') for j in rows[:2])
    latest = advance()
    retry = panel.get_by_role('button', name=m['retry'])
    page.route(url, lambda route: route.fulfill(status=403, json={}), times=1)
    retry.click()
    expect(panel.get_by_role('alert')).to_have_text(m['workflowUncertain'])
    for bad in (dict(workflow=invalid), dict(items=rows[:2]), dict(items=[rows[0], *rows[:2]]),
                *(dict(items=[dict(rows[0], **change), *rows[1:]]) for change in
                  [dict(run_id='wrong'), dict(id='bad'), dict(job_key=rows[1]['job_key']), dict(trust_level='postsubmit')])):
        page.route(url, lambda route, _request, data=bad: route.fulfill(status=201, json=dict(result, **data)), times=1)
        with page.expect_response(url) as damaged:
            retry.click()
        assert damaged.value.request.post_data_json == request
        expect(panel.get_by_role('alert')).to_have_text(m['workflowUncertain'])
    with page.expect_response(url) as received:
        retry.click()
    assert received.value.headers['cache-control'] == 'no-store'
    assert received.value.request.post_data_json == request
    assert [j['id'] for j in received.value.json()['items']] == [j['id'] for j in rows]
    expect(panel.get_by_role('status')).to_contain_text(path)
    expect(page.get_by_role('button').filter(has_text=revision[:8])).to_have_count(3)
    page.close()
    api(endpoint, dict(request, revision=latest), user, 409)
    api(endpoint, dict(request, request_id=secrets.token_hex(16)), user, 409)
    api('jobs/' + rows[0]['id'] + '/execute', dict(argv=['true']), user, 409)
    job = 'jobs/' + rows[0]['id']
    cancelled = api(job + '/cancel', dict(expected_version=rows[0]['state_version']), user)
    assert cancelled['state'] == 'cancelled' and cancelled['dispatch_oid'] == revision
    retry = dict(expected_version=cancelled['state_version'])
    api(job + '/retry', retry, manager, 403)
    group = job + '/retry-group'
    snapshot = dict(expected=api(group, token=user)['expected'])
    api(group, token=manager, status=403)
    api(group, snapshot, manager, 403)
    api(permissions, grant(alice), admin)
    api(job + '/retry', retry, user, 403)
    for actor in (user, admin, fixture['STATIC']):
        api(group, token=actor, status=403)
        api(group, snapshot, actor, 403)
    assert api(job, token=admin)['state'] == 'cancelled'
    api(endpoint, request, user, 403)
    assert not api('runs/' + run + '/jobs', token=user)['items']
    assert len(api('runs/' + run + '/jobs', token=admin)['items']) == 3
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        events = db.execute("SELECT event FROM audit_log WHERE json_valid(event) AND json_extract(event,'$.trigger')='workflow_dispatch' AND json_extract(event,'$.run_id')=?", (run,)).fetchall()
        assert len(events) == 1 and json.loads(events[0][0])['request'] == request
    print('Manual workflow: access, stale branch, trilingual mobile, lost receipt, exact replay after advance and revocation OK')

    # A dispatch is all-or-nothing across definitions and the agent itself.
    initial = 'runs/' + api(f'tasks/{task}/runs', {}, user, 201)['id']
    preview_url = initial + '/workflows?event=jewel.run'
    dispatch = initial + '/dispatch'
    target = dict(branch='main', revision=latest)
    for token in (manager, fixture['STATIC'], user):
        api(preview_url, token=token, status=403)
        api(dispatch, dict(run_checks=target), token, 403)
    api(permissions, grant(alice, can_use=True), admin)
    api(initial + '/workflows?event=push', token=user, status=400)
    api(dispatch, dict(run_checks=dict(target, path=path)), user, 422)
    assert api(dispatch, dict(run_checks=target), user, 422)['error'] == 'invalid_run_workflow'
    assert api(initial, token=user)['state'] == 'Created'
    page = member.context.new_page()
    page.goto(base + '/#/' + initial.replace('runs/', 'run/'))
    toggle = page.get_by_role('checkbox', name=m['runChecks'])
    expect(toggle).not_to_be_checked()
    toggle.check()
    panel = page.locator('.j-run-baseline')
    start = page.get_by_role('button', name=m['dispatchAgent'])
    expect(panel).to_contain_text(invalid)
    expect(start).to_be_disabled()
    git('rm', '-q', invalid)
    extra = '.github/workflows/second.yml'
    large = f'on: jewel.run\njobs:\n  large:\n    matrix: {{n: {list(range(254))}}}\n    steps: [{{run: echo ok}}]\n'
    (work / extra).write_text(large, encoding='utf8')
    git('add', extra)
    target['revision'] = advance()
    assert api(preview_url, token=user)['items'][-1]['reason'] == 'run_workflow_limit'
    assert api(dispatch, dict(run_checks=target), user, 422)['error'] == 'run_workflow_limit'
    (work / extra).write_text('on: jewel.run\njobs:\n  verify:\n    steps: [{run: echo second}]\n', encoding='utf8')
    git('add', extra)
    target['revision'] = advance()
    assert api(initial + '/workflows', token=user)['items'] == [valid]
    oversized = dict(target, items=[valid, dict(path=extra, jobs=254)])
    page.route(base + '/api/v1/' + preview_url, lambda route: route.fulfill(json=oversized), times=1)
    panel.get_by_role('button', name=m['refresh']).click()
    expect(panel.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
    expect(start).to_be_disabled()
    panel.get_by_role('button', name=m['refresh']).click()
    expect(panel).to_contain_text(target['revision'])
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_role('checkbox', name=messages['runChecks'])).to_be_checked()
        expect(panel).to_contain_text(messages['runWorkflowJobs'].format(3))
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    target['revision'] = advance()
    with page.expect_response(base + '/api/v1/' + dispatch) as stale:
        start.click()
    assert stale.value.status == 409 and not api(initial + '/jobs', token=user)['items']
    panel.get_by_role('button', name=m['refresh']).click()
    expect(panel).to_contain_text(target['revision'])
    page.route(base + '/api/v1/' + dispatch, lambda route: route.fulfill(status=200, json={}), times=1)
    with page.expect_response(base + '/api/v1/' + initial):
        start.click()
    expect(page.get_by_text(m['dispatchUnconfirmed'], exact=True)).to_be_visible()
    assert api(initial, token=user)['state'] == 'Created'
    with page.expect_response(base + '/api/v1/' + dispatch) as accepted:
        start.click()
    assert accepted.value.status == 202 and accepted.value.request.post_data_json == dict(auto_checks=False, run_checks=target)
    expect(page.get_by_role('button').filter(has_text=m['runBaseline'])).to_have_count(4)
    page.close()
    api(dispatch, dict(run_checks=target), user, 409)
    jobs = api(initial + '/jobs', token=user)['items']
    assert len(jobs) == 4 and all(j['run_oid'] == target['revision'] and j['trust_level'] == 'presubmit' for j in jobs)
    assert {j['workflow_name'] for j in jobs} == {path, extra}
    assert len({j['job_key'].split(':')[0] for j in jobs}) == 2
    for j in jobs:
        commands = json.loads(j['commands'])
        if j['workflow_name'] == path and not json.loads(j['needs']):
            assert commands[1] == ['git', 'checkout', '--detach', target['revision']]
        api('jobs/' + j['id'] + '/execute', dict(argv=['true']), user, 409)
    api(permissions, grant(alice), admin)
    assert not api(initial + '/jobs', token=user)['items']
    # Unclaimed jobs wait for a current grant, just like the agent reservation.
    assert api(initial + '/jobs', token=admin)['items'] == jobs
    for j in jobs:
        api('jobs/' + j['id'] + '/cancel', dict(expected_version=j['state_version']), user, 403)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        assert not db.execute('SELECT id FROM authorized_jobs WHERE run_id=?', (initial.split('/')[1],)).fetchall()
    print('jewel.run: permission, invalid and oversized graphs, trilingual preview, stale dispatch, atomic graphs and revocation OK')

    # Keep wall-clock timing out of this test; Compose separately waits for a real UTC boundary.
    cron = '13 04 * * *'
    text = workflow.replace("'* * * * *'", repr(cron))
    (work / path).write_text(text, encoding='utf8')
    git('add', path)
    revision = advance()
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    schedules = f'runs/{run}/schedules'
    body = dict(branch='main', revision=revision, path=path)
    for token in (user, manager, fixture['STATIC']):
        api(schedules, token=token, status=403)
        api(schedules, body, token, 403)
    api(schedules, dict(body, cron='* * * * *'), admin, 422)
    api(schedules, dict(body, path=extra), admin, 400)
    api(schedules, dict(body, path='../ci.yml'), admin, 404)
    assert api(schedules, token=admin) == dict(branch='main', revision=revision, schedules=[], items=[dict(valid, cron=cron)])
    page = admin_page.context.new_page()
    page.goto(base + '/#/run/' + run)
    panel = page.locator('.j-schedules')
    panel.get_by_role('button', name=m['scheduleWorkflows']).click()
    expect(panel).to_contain_text(revision)
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(panel.get_by_role('button', name=messages['enableSchedule'].format(3))).to_be_enabled()
        expect(panel).to_contain_text(cron)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    def corrupt_trigger(route):
        result = route.fetch()
        assert result.status == 201
        data = result.json()
        if 'watch' in data:
            data['watch'] = 'different'
        else:
            data['revision'] = '0'*40
        route.fulfill(status=201, json=data)

    def corrupt_stop(route):
        assert route.fetch().json() == {'stopped': True}
        route.fulfill(json={'stopped': False})

    def invalid_preview(url, rows, key, bad):
        data = api(url, token=admin)
        data[key] = rows
        refresh = panel.get_by_role('button', name=m['refresh'])
        page.route(base + '/api/v1/' + url, lambda r: r.fulfill(json=data), times=1)
        refresh.click()
        expect(panel.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
        expect(panel.get_by_role('button', name=m['remove'])).to_have_count(0)
        expect(panel.get_by_role('button', name=bad)).to_have_count(0)
        with page.expect_response(base + '/api/v1/' + url) as restored:
            refresh.click()
        assert restored.value.headers['cache-control'] == 'no-store'
        expect(panel.get_by_role('button', name=m['remove'])).to_be_visible()

    start = panel.get_by_role('button', name=m['enableSchedule'].format(3))
    page.once('dialog', lambda d: d.dismiss())
    start.click()
    assert not api(schedules, token=admin)['schedules']
    body['revision'] = advance()
    page.on('dialog', lambda d: d.accept())
    start.click()
    expect(panel.get_by_role('alert')).to_have_text(m['scheduleConflict'])
    expect(panel).to_contain_text(body['revision'])
    page.route(base + '/api/v1/' + schedules, corrupt_trigger, times=1)
    start.click()
    expect(panel.get_by_role('alert')).to_have_text(m['scheduleUnconfirmed'])
    remove = panel.get_by_role('button', name=m['remove'])
    expect(remove).to_be_visible()
    entry, = api(schedules, token=admin)['schedules']
    assert entry['due'] % 86400 == 4*3600 + 13*60
    for rows in ([dict(entry, due=10**15)], [entry, entry], [dict(entry, run_id='another')]):
        invalid_preview(schedules, rows, 'schedules', m['enableSchedule'].format(3))
    stop = '/' + entry['id'] + '/stop'
    api(schedules + stop, {}, user, 403)
    api(initial + '/schedules' + stop, {}, admin, 404)
    api(initial + '/schedules', body, admin, 409)
    latest = advance()
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        def fire(slot, outcome):
            with db:
                db.execute('UPDATE workflow_schedules SET due=? WHERE id=?', (slot, entry['id']))
            deadline = time.monotonic() + 15
            while True:
                row = db.execute('SELECT last_at,outcome,due FROM workflow_schedules WHERE id=?', (entry['id'],)).fetchone()
                if row[0] == slot:
                    assert row[1] == outcome, row
                    return row[2]
                assert time.monotonic() < deadline, row
                time.sleep(.1)
        assert fire(60, 'queued') > time.time()
        assert fire(120, 'busy') > time.time()
        (work / path).write_text(text + '\n# changed\n', encoding='utf8')
        git('add', path)
        advance()
        assert fire(180, 'changed') is None
    rows = api(f'runs/{run}/jobs', token=admin)['items']
    assert len(rows) == 3 and not api(f'runs/{run}/jobs', token=user)['items']
    hidden = api(f'runs/{run}/jobs?limit=25&focus=' + rows[0]['id'], token=user)
    assert hidden == dict(items=[], counts={}, queued=False, workers=[], newer=False, older=False, missing=True)
    for j in rows:
        assert j['trust_level'] == 'periodic' and j['scheduled_at'] == 60 and j['schedule_oid'] == latest
        if not json.loads(j['needs']):
            assert json.loads(j['commands'])[1] == ['git', 'checkout', '--detach', latest]
        api('jobs/' + j['id'] + '/execute', dict(argv=['true']), admin, 409)
    panel.get_by_role('button', name=m['refresh']).click()
    expect(panel).to_contain_text(m['schedulePaused'])
    page.route(base + '/api/v1/' + schedules + stop, corrupt_stop, times=1)
    remove.click()
    expect(panel.get_by_role('alert')).to_have_text(m['scheduleUnconfirmed'])
    expect(start).to_be_enabled()
    api(schedules + stop, {}, admin, 404)
    page.reload()
    checks = page.get_by_role('button').filter(has_text=m['scheduledVersion'])
    expect(checks).to_have_count(3)
    checks.first.click()
    expect(page.locator('code').filter(has_text=latest)).to_be_visible()
    page.close()
    print('Schedules: admin only, stale preview, UTC, unique path, pinned jobs, busy skip, changed definition and removal OK')

    endpoint = f'runs/{run}/pushes'
    body = dict(branch='main', revision=git('rev-parse', 'HEAD'), path=path, watch='feature/login')
    for token in (user, manager, fixture['STATIC']):
        api(endpoint, token=token, status=403)
        api(endpoint, body, token, 403)
    page = admin_page.context.new_page()
    page.goto(base + '/#/run/' + run)
    panel = page.locator('.j-pushes')
    panel.get_by_role('button', name=m['pushWorkflows']).click()
    expect(panel).to_contain_text(body['revision'])
    for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        branch = panel.get_by_label(messages['watchBranch'])
        start = panel.get_by_role('button', name=messages['enablePush'].format(3))
        branch.fill('main')
        expect(start).to_be_disabled()
        branch.fill(body['watch'])
        expect(start).to_be_enabled()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.once('dialog', lambda d: d.dismiss())
    start.click()
    assert not api(endpoint, token=admin)['grants']
    page.on('dialog', lambda d: d.accept())
    body['revision'] = advance()
    start.click()
    expect(panel.get_by_role('alert')).to_have_text(m['pushConflict'])
    expect(panel).to_contain_text(body['revision'])
    page.route(base + '/api/v1/' + endpoint, corrupt_trigger, times=1)
    start.click()
    expect(panel.get_by_role('alert')).to_have_text(m['pushUnconfirmed'])
    expect(panel).to_contain_text(m['pushWaiting'])
    entry, = api(endpoint, token=admin)['grants']
    assert all(entry[k] == v for k, v in body.items())
    for rows in ([dict(entry, retrying=1)], [dict(entry, id='..')], [dict(entry, last_oid=1)]):
        invalid_preview(endpoint, rows, 'grants', m['enablePush'].format(3))
    stop = endpoint + '/' + entry['id'] + '/stop'
    api(stop, {}, user, 403)
    api(initial + '/pushes', body, admin, 409)
    # Hold the real receipt while inspecting the translated outstanding count.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT OR REPLACE INTO scheduler_leases VALUES('pushes','fixture',datetime('now','+5 minutes'))")
    # The repository owner and static automation can push but cannot spend
    # the administrator's worker grant. Use the same branch for all three.
    def push(token):
        env = dict(os.environ, GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.extraHeader',
                   GIT_CONFIG_VALUE_0='Authorization: Bearer ' + token, GIT_TERMINAL_PROMPT='0')
        subprocess.run(['git', '-C', work, 'push', '-q', base + '/git/alice/demo.git',
                        'HEAD:refs/heads/' + body['watch']], env=env, check=True, timeout=20)

    for token in (user, fixture['STATIC'], admin):
        (work / 'health.py').write_text(secrets.token_hex(10), encoding='utf8')
        git('add', 'health.py')
        git('commit', '-qm', 'check writer')
        push(token)
    tip = git('rev-parse', 'HEAD')
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        assert db.execute('SELECT new_oid FROM pending_pushes WHERE grant_id=?', (entry['id'],)).fetchall() == [(tip,)]
        panel.get_by_role('button', name=m['refresh']).click()
        for lang, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
            messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
            page.set_viewport_size(dict(width=width, height=812))
            page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
            expect(panel).to_contain_text(messages['pushPending'].format(1))
            expect(panel).not_to_contain_text(messages['pushWaiting'])
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        with db:
            db.execute("DELETE FROM scheduler_leases WHERE name='pushes'")
    deadline = time.monotonic() + 15
    while api(endpoint, token=admin)['grants'][0]['last_oid'] != tip:
        assert time.monotonic() < deadline
        time.sleep(.2)
    panel.get_by_role('button', name=m['refresh']).click()
    expect(panel).to_contain_text(m['scheduleQueued'])
    expect(panel).not_to_contain_text(m['pushPending'].format(1))
    expect(panel).to_contain_text(tip[:8])
    page.route(base + '/api/v1/' + stop, corrupt_stop, times=1)
    panel.get_by_role('button', name=m['remove']).click()
    expect(panel.get_by_role('alert')).to_have_text(m['pushUnconfirmed'])
    expect(start).to_be_enabled()
    api(stop, {}, admin, 404)
    page.reload()
    jobs = page.get_by_role('button').filter(has_text=m['pushVersion'])
    expect(jobs).to_have_count(3)
    jobs.first.click()
    expect(page.locator('code').filter(has_text=tip)).to_be_visible()
    assert not api(f'runs/{run}/jobs?limit=25', token=user)['items']
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.close()
    print('Push: trilingual preview, confirmation, admin writer isolation, pinned history, stale grant and removal OK')


def json_reply(status, payload):
    return lambda route: route.fulfill(status=status, json=payload)


def check_notifications(directory, base, member, admin, user, manager, run, extra, job):
    api('notifications', token=fixture['STATIC'], status=403)
    api('notifications/read', dict(ids=['0'*32]), fixture['STATIC'], 403)
    for query in ('page=0', 'limit=51', 'limit=0'):
        api('notifications?' + query, token=user, status=400)
    for ids in ([], ['bad'], ['0'*32]*51):
        api('notifications/read', dict(ids=ids), user, 400)
    # A completed dispatcher attempt in the disposable database, with the
    # existing delegated job, its original workflow and its real grants.
    job_id = job.split('/')[1]
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE jobs SET state='failed',finished_at=CURRENT_TIMESTAMP WHERE id=?", (job_id,))
    inbox = api('notifications', token=user)
    assert inbox == api('bootstrap', token=user)['inbox']
    assert inbox['unread'] == inbox['total'] == 2, inbox
    first, second = inbox['items']
    assert (first['kind'], first['resource'], first['run_id']) == ('job', job_id, run)
    assert second['resource'] == extra and second['state'] == 'NeedsHuman'
    assert api('notifications?limit=1&page=2', token=user)['items'] == [second]
    assert api('notifications', token=manager)['total'] == 0
    receipt = dict(ids=[first['id']])
    assert not api('notifications/read', receipt, manager)['changed']
    page = member.context.new_page()
    page.set_viewport_size(dict(width=1440, height=900))
    page.goto(base)
    bell = page.get_by_role('button', name=m['notifications'], exact=True)
    expect(bell).to_have_attribute('title', m['inboxUnread'].format(2))
    bell.click()
    dialog = page.get_by_role('dialog', name=m['notificationsLabel'])
    expect(dialog.get_by_role('link')).to_have_count(2)
    route = base + '/api/v1/notifications?limit=10&page=1&unread=false'
    page.route(route, lambda req: req.fulfill(status=503, json={}), times=1)
    dialog.get_by_role('button', name=m['refresh']).click()
    expect(dialog.get_by_role('alert')).to_have_text(m['inboxRefreshFailed'])
    expect(dialog.get_by_role('link')).to_have_count(0)
    with page.expect_response(route) as restored:
        page.context.set_offline(True)
        page.context.set_offline(False)
    assert restored.value.headers['cache-control'] == 'private, no-store'
    expect(dialog.get_by_role('link')).to_have_count(2)
    for code, value in [(202, inbox), (200, dict(inbox, items=[first, first])),
                        (200, dict(inbox, items=[dict(first, run_id=None), second]))]:
        page.route(route, json_reply(code, value), times=1)
        dialog.get_by_role('button', name=m['refresh']).click()
        expect(dialog.get_by_role('alert')).to_have_text(m['inboxRefreshFailed'])
        expect(dialog.get_by_role('link')).to_have_count(0)
        dialog.get_by_role('button', name=m['refresh']).click()
        expect(dialog.get_by_role('link')).to_have_count(2)
    attempts = []

    def bad_read(r):
        attempts.append(r.request.post_data_json)
        r.fulfill(json=dict(changed=2))

    page.route(base + '/api/v1/notifications/read', bad_read)
    page.route(route, lambda r: r.abort(), times=1)
    dialog.get_by_role('button', name=m['inboxRead'] + ' · ' + first['title'], exact=True).click()
    expect(dialog.get_by_role('alert')).to_have_text(m['inboxRefreshFailed'])
    expect(dialog.get_by_role('button', name=m['inboxPageRead'])).to_be_disabled()
    dialog.get_by_role('button', name=m['refresh']).click()
    expect(dialog.get_by_role('link')).to_have_count(2)
    assert attempts == [receipt]
    page.unroute(base + '/api/v1/notifications/read', bad_read)
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        page.screenshot(path=Path(folder) / 'inbox-desktop.png')
    dialog.get_by_role('button', name=m['inboxRead'] + ' · ' + first['title'], exact=True).click()
    dialog.get_by_role('button', name=m['inboxUnread'].format(1)).click()
    expect(dialog.get_by_role('link')).to_have_count(1)
    assert not api('notifications/read', receipt, user)['changed']
    assert api('notifications', token=admin)['unread'] == 2
    dialog.get_by_role('button', name=m['inboxPageRead']).click()
    expect(dialog.get_by_text(m['inboxEmpty'])).to_be_visible()
    page.keyboard.press('Escape')
    expect(dialog).to_have_count(0)
    expect(bell).to_be_focused()
    page.reload()
    expect(bell).to_have_attribute('title', m['inboxUnread'].format(0))
    with page.expect_request(base + '/api/v1/' + job + '/logs/stream'):
        page.locator(f'a[href="#/run/{run}?job={job_id}"]').click()
    expect(page.locator('button[aria-expanded=true]').filter(has_text=first['title'])).to_be_visible()
    page.close()
    print('Inbox: authorized job link, pagination, receipts, reload, keyboard and cross-account isolation OK')


def check_storage_inbox(directory, base, member, admin, user, host, alice, grant, sample):
    path = 'servers/' + host
    href = '#/' + path + '/storage'
    page = member.context.new_page()
    page.set_viewport_size(dict(width=375, height=812))
    page.goto(base)
    page.locator('aside nav').wait_for(state='attached')
    # The session started before permission was granted. A live inbox link
    # must work without refreshing bootstrap or leaking the SSH endpoint.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("UPDATE servers SET status='ready' WHERE id=?", (host,))
        db.execute('''INSERT INTO probe_history(server_id,automatic,status,disk_available_bytes,
                      disk_total_bytes,workspace_cleanup,artifact_quota,build_cache) VALUES(?,1,'ready',0,?,?,?,?)''',
                    (host, sample['disk_total_bytes'], json.dumps(sample['workspace_cleanup']),
                    json.dumps(sample['artifact_quota']), json.dumps(sample['build_cache'])))

    def alerts(token):
        return [n for n in api('notifications?limit=50', token=token)['items'] if n['resource'] == host]

    api(path + '/permissions', grant(alice, can_use=True), admin)
    assert not alerts(user)
    for endpoint, field in [('bootstrap', 'servers'), ('servers', 'items')]:
        row = next(r for r in api(endpoint, token=user)[field] if r['id'] == host)
        assert 'build_cache' not in row['last_probe']['node']
        assert 'worker_checks' not in row['last_probe']['node']
    api(path + '/probe-history', token=user, status=403)
    api(path + '/permissions', grant(alice, operate=True), admin)
    row = next(r for r in api('servers', token=user)['items'] if r['id'] == host)
    assert row['last_probe']['node']['worker_checks'] == sample['worker_checks']
    assert api(path + '/probe-history', token=user)['items'][0]['build_cache'] == sample['build_cache']
    items = alerts(user)
    assert {n['state'] for n in items} == {'disk_critical', 'cleanup_error', 'artifact_full', 'cache_high'}
    assert all(n['kind'] == 'server' and n['context'] == 'worker' and n['unread'] and
               n['title'] == 'legacy' and n['run_id'] is None for n in items)
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        page.get_by_role('button', name=messages['moreNavigation']).click()
        page.get_by_role('button', name=messages['notifications']).click()
        dialog = page.get_by_role('dialog', name=messages['notificationsLabel'])
        links = dialog.locator(f'a[href="{href}"]')
        expect(links).to_have_count(4)
        expect(links.get_by_text(messages['cacheHigh'], exact=True)).to_be_visible()
        expect(links.get_by_text(messages['quotaFull'], exact=True)).to_be_visible()
        expect(links.get_by_text(messages['inboxCleanup'], exact=True)).to_be_visible()
        critical = links.filter(has_text=messages['diskCritical'])
        expect(critical).to_contain_text(messages['worker'])
        assert dialog.evaluate('el => el.scrollWidth <= el.clientWidth')
        if locale != 'zh-CN':
            page.keyboard.press('Escape')
    with page.expect_response(base + '/api/v1/notifications/read') as read:
        critical.click()
    assert read.value.json()['changed'] == 1
    page.wait_for_url(base + '/' + href)
    expect(page.get_by_role('meter')).to_have_attribute('aria-valuenow', '0')
    expect(page.get_by_role('heading', name=m['probeHistory'])).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    assert {n['state'] for n in alerts(user) if n['unread']} == {'cleanup_error', 'artifact_full', 'cache_high'}
    assert all(n['unread'] for n in alerts(admin))
    refresh = page.get_by_role('main').get_by_role('button', name=m['refresh'], exact=True)
    page.route(base + '/api/v1/servers', lambda r: r.fulfill(json={'items': [None]}), times=1)
    refresh.click()
    expect(page.get_by_text(m['couldNotLoadDataTryAgain'])).to_be_visible()
    expect(page.get_by_role('meter')).to_have_count(0)
    refresh.click()
    expect(page.get_by_role('meter')).to_have_attribute('aria-valuenow', '0')
    page.set_viewport_size(dict(width=1440, height=900))
    page.get_by_role('main').get_by_role('link', name=m['serverPool'], exact=True).click()
    expect(page.get_by_role('meter')).to_have_attribute('aria-valuenow', '0')
    card = page.locator('.j-card').filter(has=page.get_by_role('heading', name='legacy', exact=True))
    card.get_by_role('button', name=m['details'], exact=True).click()
    expect(card.get_by_role('heading', name=m['probeHistory'])).to_be_visible()
    expect(card.get_by_role('button', name=m['checkServerKey'])).to_have_count(0)
    expect(card.get_by_role('button', name=m['checkNodeUpdate'])).to_have_count(0)
    page.go_back()
    expect(page.get_by_role('heading', name=m['probeHistory'])).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    api(path + '/permissions', grant(alice, can_use=True), admin)
    page.get_by_role('main').get_by_role('button', name=m['refresh'], exact=True).click()
    expect(page.get_by_text(m['inboxExpired'])).to_be_visible()
    expect(page.get_by_role('meter')).to_have_count(0)
    assert not alerts(user)
    assert not api('notifications/read', dict(ids=[n['id'] for n in items]), user)['changed']
    api(path + '/permissions', grant(alice), admin)
    assert api(path + '/probe', {}, admin, 502)['error'] == 'probe_credentials'
    assert not alerts(admin)
    page.close()
    print('Storage inbox: permission changes, personal receipts, three locales, live 375px deep link and offline OK')


def check_delivery_inbox(base, member, admin, user, manager, run, target, grant, alice, bob, admin_page):
    permissions = 'servers/' + target + '/permissions'
    api(permissions, grant(bob, operate=True), admin)
    dashboard = admin_page.context.new_page()
    dashboard.goto(base)
    metric = dashboard.locator('.j-card').filter(has_text=m['deploymentSuccessRate'])
    expect(metric).to_contain_text('—')
    expect(metric).to_contain_text(m['noData'])
    success = api('deployments', dict(run_id=run, server_id=target, revision='initial', health='healthy'), admin, 201)['id']
    api('deployments/' + success + '/state', dict(state='succeeded'), admin)
    for i in range(16):
        api('deployments', dict(run_id=run, server_id=target, revision=f'queued-{i}'), admin, 201)
    ids = []
    for index in range(11):
        deployment = api('deployments', dict(run_id=run, server_id=target, revision=f'release-{index}',
                         rollback_revision='previous-release', health='failed'), admin, 201)['id']
        ids.append(deployment)
        api('deployments/' + deployment + '/state', dict(state='failed'), admin)
        if index == 1:
            api('deployments/' + deployment + '/state', dict(state='rolled_back'), admin)
            dashboard.reload()
            expect(metric).to_contain_text('33%')
            expect(metric).to_contain_text(m['deploymentCount'].format(3))
            dashboard.close()
    before = api('notifications', token=user)['items'][0]
    api('deployments/' + ids[-1] + '/state', dict(state='rolled_back'), admin)
    after = api('notifications', token=user)['items'][0]
    assert before['id'] != after['id'] and after['state'] == 'rolled_back' and after['run_id'] == run
    assert not api('notifications/read', dict(ids=[before['id']]), user)['changed']
    operator = api('notifications', token=manager)
    assert operator['total'] == 11 and all(i['run_id'] is None and i['kind'] == 'deployment' for i in operator['items'])
    detail = 'deployments/' + ids[-1]
    config = (ROOT / 'scripts/demo-service/.jewel/jewel.yml').read_text(encoding='utf8')
    plan = api(detail + '/plan', dict(config=config), admin)['plan']
    required = config.replace('deploy:', 'deploy:\n  require_approval: true')
    assert api(detail + '/plan', dict(config=required), admin)['require_approval'] is True
    api(detail + '/plan', dict(config=required.replace('require_approval:', 'require_aproval:')), admin, 400)
    check = plan['health_check']
    assert plan['timeout_seconds'] == 30 and check == plan['rollback_health_check']
    assert (check['attempts'], check['consecutive_successes'], check['interval_ms']) == (6, 2, 200)
    api(detail + '/plan', dict(config=config.replace('attempts: 6', 'attempts: 1')), admin, 400)
    api(detail + '/execute', dict(plan=dict(plan, timeout_seconds=0)), admin, 400)
    api(detail + '/execute', dict(plan=dict(plan, rollback_health_check=dict(check, attempts=1))), admin, 400)
    original = api(detail, token=manager)
    assert original['run_id'] is None and original['transfer'] is None and original['release_phase'] is None and original['retry'] is None
    assert api(detail, token=user)['run_id'] == run
    complete = api('deployments', token=manager)['items']
    assert len(complete) == 28 and all(d['run_id'] is None for d in complete)
    summary = api('bootstrap', token=manager)
    assert summary['deployments'] == complete[:4]
    counts = dict(total=28, finished=12, succeeded=1)
    assert summary['deploymentCounts'] == counts
    for query in ['limit=0', 'limit=101', 'before=', 'after=a&before=b', 'actor=admin']:
        api('deployments?' + query, token=manager, status=400)
    first = api('deployments?limit=25', token=manager)
    assert first == dict(items=complete[:25], counts=counts, missing=False, older=True, newer=False)
    last = api('deployments?before=' + complete[24]['id'], token=manager)
    assert last == dict(items=complete[25:], counts=counts, missing=False, older=False, newer=True)
    assert api('deployments?after=' + complete[25]['id'], token=manager) == first
    assert api('deployments?after=unknown', token=manager) == dict(first, missing=True)
    assert api('deployments?limit=1', token=user)['items'][0]['run_id'] == run
    assert api('deployments?limit=1', token=fixture['STATIC']) == api('deployments?limit=1', token=admin)
    page = member.context.new_page()
    page.set_viewport_size(dict(width=360, height=740))
    page.goto(base)
    expect(page.locator('.j-card').filter(has_text=m['deploymentSuccessRate'])).to_contain_text('8%')
    search = page.get_by_role('combobox', name=m['globalSearch'])
    search.click()
    search.fill('release-10')
    expect(page.locator('#quick-results [aria-selected=true]')).to_have_attribute('href', '#/deploys/' + ids[-1])
    search.fill(ids[0])
    expect(page.get_by_text(m['noMatches'], exact=True)).to_be_visible()
    search.press('Escape')
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        menu = page.get_by_role('button', name=messages['moreNavigation'])
        menu.click()
        if lang == 'zh-TW':
            page.get_by_role('button', name=messages['switchTheme']).click()
            expect(page.locator('html')).to_have_attribute('data-theme', 'dark')
            menu.click()
        page.get_by_role('button', name=messages['notifications']).click()
        dialog = page.get_by_role('dialog')
        expect(dialog.get_by_role('link')).to_have_count(10)
        assert dialog.evaluate('el=>el.scrollWidth<=el.clientWidth && el.getBoundingClientRect().bottom<=innerHeight')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(folder) / f'inbox-{lang}.png')
        dialog.get_by_role('button', name=messages['inboxNext']).click()
        expect(dialog.get_by_role('link')).to_have_count(1)
        dialog.get_by_role('button', name=messages['inboxPrevious']).click()
        expect(dialog.locator(f'a[href="#/deploys/{ids[-1]}"]')).to_contain_text(messages['terms']['rolled_back'])
        if lang != 'zh-CN':
            page.keyboard.press('Escape')
            expect(menu).to_be_focused()
    page.route(base + '/api/v1/' + detail, lambda req: req.fulfill(status=503, json={}), times=1)
    dialog.locator(f'a[href="#/deploys/{ids[-1]}"]').click()
    page.get_by_role('button', name=m['retry'], exact=True).click()
    expect(page.get_by_text('previous-release')).to_be_visible()
    expect(page.locator(f'a[href="#/run/{run}"]')).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    history_url = base + '/api/v1/deployments?limit=25'
    page.route(history_url, lambda r: r.fulfill(json=dict(first, counts=dict(counts, finished=0))), times=1)
    page.locator('a[href="#/deploys"]').filter(has_text=m['deploymentHistory']).click()
    cards = page.locator('a[href^="#/deploys/"]:visible')
    expect(page.get_by_text(m['couldNotLoadDataTryAgain'])).to_be_visible()
    expect(cards).to_have_count(0)
    page.get_by_role('button', name=m['retry'], exact=True).click()
    expect(cards).to_have_count(25)
    target_name = next((s['name'] for s in api('bootstrap', token=user)['servers'] if s['id'] == target), target[:8])
    page.route(base + '/api/v1/deployments?limit=25&before=*', lambda r: r.fulfill(status=503, json={}), times=1)
    for lang, width in [('en', 360), ('zh-TW', 820), ('zh-CN', 1440)]:
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=800))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        nav = page.get_by_role('navigation', name=messages['deploymentHistory'])
        row = cards.first.locator('xpath=ancestor::tr')
        expect(row.locator('bdi')).to_have_text(target_name)
        expect(row.locator('.j-chip')).to_have_text([messages['terms']['rolled_back'], messages['terms']['failed']])
        expect(row).to_contain_text(run[:8])
        assert row.evaluate('r=>r.scrollWidth <= r.clientWidth')
        forward = nav.get_by_role('button', name=messages['inboxNext'])
        back = nav.get_by_role('button', name=messages['inboxPrevious'])
        expect(back).to_be_disabled()
        assert forward.bounding_box()['height'] >= 44
        forward.click()
        if lang == 'en':
            page.get_by_role('button', name=messages['retry'], exact=True).click()
        expect(cards).to_have_count(3)
        expect(cards.last).to_have_attribute('href', '#/deploys/' + success)
        expect(forward).to_be_disabled()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        back.click()
        expect(cards).to_have_count(25)
        expect(cards.first).to_have_attribute('href', '#/deploys/' + ids[-1])
    page.set_viewport_size(dict(width=360, height=740))
    print('Deployment history: 4 recent of 28, scoped totals, 25+3 rows, retry and trilingual navigation OK')
    # Browser contract fixture. The SSH resume and rollback counters are checked in e2e-demo.sh.
    transfer = dict(confirmed=524288, total=1048576, resumed_at=0, manifests=2, rtt_us=200000,
                    pass_estimate_ms=3600, pass_elapsed_ms=2200, remaining_ms=1500,
                    bytes_per_second=131072, estimate_ms=1500, elapsed_ms=None, updated_at=original['updated_at'])
    retry = dict(failures=16, since=original['created_at'], retry_at=original['updated_at'], alerted=True)
    snapshot = dict(original, state='deploying', health='pending', release_phase='transferring', transfer=transfer, retry=retry)
    url = base + '/api/v1/' + detail
    page.route(url, lambda route: route.fulfill(json=snapshot))
    page.locator(f'a[href="#/deploys/{ids[-1]}"]:visible').click()
    expect(page.get_by_text('previous-release')).to_be_visible()
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_role('progressbar', name=messages['relayConfirmed'])).to_have_attribute('value', '524288')
        expect(page.get_by_text(messages['relayTransferring'])).to_be_visible()
        expect(page.get_by_text(messages['terms']['release_stalled'])).to_be_visible()
        expect(page.get_by_text(messages['releaseResumeTransfer'])).to_be_visible()
        expect(page.get_by_text(messages['relayPassEstimate'].format('3.6 ' + messages['s'].strip()))).to_be_visible()
        expect(page.get_by_text(messages['relayRemaining'].format('1.5 ' + messages['s'].strip()))).to_have_count(0)
        expect(page.get_by_text('50%', exact=True)).to_be_visible()
        assert page.get_by_text('50%', exact=True).evaluate('e=>e.scrollWidth<=e.clientWidth && getComputedStyle(e).whiteSpace==="nowrap"')
        expect(page.locator('.j-new-task')).not_to_be_visible()
        expect(page.locator(f'a[href="#/run/{run}"]')).to_have_count(0)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(folder) / f'deployment-{lang}.png', full_page=True)
    page.route(url, lambda route: route.fulfill(status=503, json={}), times=1)
    expect(page.get_by_text(m['refreshFailedShowingThePreviousResultAnd'], exact=False)).to_be_visible(timeout=7000)
    expect(page.get_by_text('50%', exact=True)).to_be_visible()
    snapshot.update(retry=None)
    expect(page.get_by_text(m['relayRemaining'].format('1.5 ' + m['s']))).to_be_visible(timeout=7000)
    snapshot.update(retry=retry)
    snapshot.update(release_phase='executing')
    retry.update(failures=1, alerted=False)
    transfer.update(confirmed=1048576, elapsed_ms=1800, pass_elapsed_ms=4000, remaining_ms=0)
    expect(page.get_by_text(m['relayExecuting'])).to_be_visible(timeout=7000)
    expect(page.get_by_text(m['releaseRetrying'])).to_be_visible()
    expect(page.get_by_text(m['releaseCheckJournal'])).to_be_visible()
    expect(page.get_by_text(m['relayPassElapsed'].format('4 ' + m['s']), exact=True)).to_be_visible()
    snapshot.update(retry=None)
    expect(page.get_by_text(m['releaseRetrying'])).to_have_count(0, timeout=7000)
    expect(page.get_by_text('100%', exact=True)).to_be_visible()
    expect(page.get_by_text(m['terms']['rolled_back'], exact=True)).to_have_count(0)
    snapshot.update(port_audit=dict(block=True, complete=False, exposed=2))
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(page.get_by_text(messages['portAuditBlocked'], exact=True)).to_be_visible(timeout=7000)
        expect(page.get_by_text(messages['portAuditIncomplete'], exact=True)).to_be_visible()
        expect(page.get_by_text(messages['portExposed'].format(2), exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    snapshot.update(release_phase='inspection', revision='a' * 40, port_audit=None)
    expect(page.get_by_text(m['inspectionHold'])).to_be_visible(timeout=7000)
    expect(page.get_by_text(m['portAuditBlocked'])).to_have_count(0)
    expect(page.locator('.j-deployment-detail form')).to_have_count(0)
    body = dict(server_id=target, revision=snapshot['revision'], reason='checked', confirm=True)
    for actor in (user, manager, fixture['STATIC']):
        api(detail + '/inspection', body, actor, 403)
    api(detail + '/inspection', dict(body, confirm=False), admin, 400)
    api(detail + '/inspection', body, admin, 409)
    view = admin_page.context.new_page()
    view.set_viewport_size(dict(width=360, height=740))
    view.route(url, lambda route: route.fulfill(json=snapshot))
    view.goto(base + '/#/deploys/' + ids[-1])
    form = view.locator('.j-deployment-detail form')
    notes = form.get_by_role('textbox')
    submit = form.get_by_role('button')
    expect(submit).to_be_disabled()
    notes.fill('查' * 667)
    form.get_by_role('checkbox').check()
    expect(submit).to_be_disabled()
    notes.fill('checked')
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        view.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(submit).to_have_text(messages['inspectionClose'])
        expect(submit).to_be_enabled()
        assert view.evaluate('document.documentElement.scrollWidth <= innerWidth')
        assert submit.evaluate('e=>e.getBoundingClientRect().bottom <= innerHeight - 60')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            view.screenshot(path=Path(folder) / f'inspection-{lang}.png', full_page=True)
    with view.expect_response(url + '/inspection') as response:
        submit.click()
    assert response.value.status == 409 and response.value.request.post_data_json == body
    expect(form.get_by_role('alert')).to_be_visible()
    expect(submit).to_be_disabled()
    expect(notes).to_have_value('checked')
    checkbox = form.get_by_role('checkbox')
    attempts = []

    def wrong_inspection(route):
        attempts.append(route.request.post_data_json)
        route.fulfill(json=dict(snapshot, server_id='other', state='failed', health='failed', release_phase='finished'))

    view.route(url + '/inspection', wrong_inspection)
    checkbox.check()
    view.route(url, lambda r: r.fulfill(json=dict(snapshot, id='wrong')))
    submit.click()
    expect(form.get_by_role('alert')).to_have_text(m['deploymentUnconfirmed'])
    reload = view.get_by_role('button', name=m['retry'], exact=True)
    expect(reload).to_be_visible()
    expect(notes).to_have_value('checked')
    expect(checkbox).not_to_be_checked()
    expect(checkbox).to_be_disabled()
    expect(submit).to_be_disabled()
    view.unroute(url)
    view.route(url, lambda route: route.fulfill(json=snapshot))
    reload.click()
    expect(checkbox).to_be_enabled()
    expect(submit).to_be_disabled()
    assert attempts == [body]
    snapshot.update(state='awaiting_approval', release_phase='awaiting_approval', transfer=None)
    expect(page.get_by_text(m['deploymentApprovalHold'])).to_be_visible(timeout=7000)
    expect(page.get_by_role('button', name=m['approveDeployment'])).to_have_count(0)
    decision = dict(server_id=target, revision=snapshot['revision'], decision='reject', confirm=True)
    for actor in (user, manager, fixture['STATIC']):
        api(detail + '/decision', decision, actor, 403)
    api(detail + '/decision', dict(decision, confirm=False), admin, 400)
    view.get_by_role('button', name=m['rejectDeployment'], exact=True).click(timeout=7000)
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        view.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(view.get_by_text(messages['rejectDeploymentHint'])).to_be_visible()
        assert view.evaluate('document.documentElement.scrollWidth <= innerWidth')
    with view.expect_response(url + '/decision') as response:
        view.get_by_role('button', name=m['confirmRejectDeployment']).click()
    assert response.value.status == 409 and response.value.request.post_data_json == decision
    expect(view.get_by_text(m['deploymentApprovalConflict'])).to_be_visible()
    expect(view.get_by_role('button', name=m['confirmRejectDeployment'])).to_have_count(0)
    reject = view.get_by_role('button', name=m['rejectDeployment'], exact=True)
    decided = dict(snapshot, state='rejected', health='not_checked', release_phase='finished')
    for code, result in [(202, decided), (200, dict(decided, revision='wrong')), (200, snapshot)]:
        reject.click()
        view.route(url + '/decision', json_reply(code, result), times=1)
        view.route(url, lambda r: r.fulfill(status=503, json={}), times=1)
        view.get_by_role('button', name=m['confirmRejectDeployment']).click()
        expect(view.get_by_text(m['deploymentUnconfirmed'])).to_be_visible()
        expect(reload).to_be_visible()
        expect(reject).to_be_disabled()
        reload.click()
        expect(reject).to_be_enabled()
    reject.click()
    view.route(url + '/decision', lambda r: r.fulfill(status=403, json={}), times=1)
    view.route(url, lambda r: r.abort())
    view.get_by_role('button', name=m['confirmRejectDeployment']).click()
    expect(view.locator('.j-deployment-detail [role=alert]')).to_be_visible()
    expect(view.get_by_text(snapshot['revision'], exact=True)).to_have_count(0)
    expect(reject).to_have_count(0)
    view.close()
    api(permissions, grant(alice), admin)
    api(permissions, grant(bob), admin)
    page.unroute(url)
    expect(page.get_by_text(m['inboxExpired'])).to_be_visible(timeout=7000)
    expect(page.get_by_role('progressbar')).to_have_count(0)
    expect(page.get_by_text(m['inspectionHold'])).to_have_count(0)
    page.close()
    for token in (manager, user):
        api(detail, token=token, status=404)
        assert api('deployments?before=' + ids[-1], token=token) == api('deployments?before=unknown', token=token)
        assert api('bootstrap', token=token)['deploymentCounts'] == dict(total=0, finished=0, succeeded=0)
        assert api('notifications', token=token)['total'] == 0
        assert not api('notifications/read', dict(ids=[after['id']]), token)['changed']
    print('Deployment inbox: replacement, rollback, operator scope, mobile paging, three locales and revocation OK')


def check_workflow_values(directory, page, admin, user, repo, extra_secrets):
    root = 'admin/workflow-values/'
    org = api('organizations', dict(name='Workflow', slug='workflow'), admin, 201)['id']
    scopes = ['repository:' + repo, 'organization:' + org, 'instance']
    values = [secrets.token_hex(32) for _ in range(6)]
    extra_secrets.extend(values)
    entry = dict(kind='secret', name='RELEASE_TOKEN', value=values[0])
    for actor in (user, fixture['STATIC']):
        api(root + 'instance', token=actor, status=403)
        api(root + 'instance', entry, actor, 403)
    api(root + 'repository:missing', entry, admin, 404)
    for invalid in (dict(name='JEWEL_RESERVED'), dict(name='1BAD'), dict(name='lower'), dict(kind='other'),
                    dict(value='多'*1366), dict(value=''), dict(value='a\nb'), dict(value='\0'), dict(extra=True)):
        response = api(root + 'instance', dict(entry, **invalid), admin, 400)
        assert values[0] not in json.dumps(response)
    page.reload()
    for index, (locale, width) in enumerate([('en', 360), ('zh-TW', 960), ('zh-CN', 375)]):
        scope = scopes[index]
        path = root + scope
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        volume = page.get_by_role('region', name=messages['dataDisk'])
        expect(volume.get_by_role('meter', name=messages['dataDisk'])).to_be_visible()
        with page.expect_response(api.__globals__['base'] + '/api/v1/admin/storage') as refreshed:
            volume.get_by_role('button', name=messages['refresh'], exact=True).click()
        assert refreshed.value.headers['cache-control'] == 'no-store'
        assert refreshed.value.json()['reserve_bytes'] == 2**30
        expect(volume).to_contain_text('MiB')
        invalid = [dict(reserve_bytes='1024'), dict(disk_total_bytes=None),
                   dict(disk_available_bytes=2, disk_total_bytes=1)][index]
        corrupt = dict(refreshed.value.json(), **invalid)
        page.route(refreshed.value.url, lambda r, _request, data=corrupt: r.fulfill(json=data), times=1)
        volume.get_by_role('button', name=messages['refresh'], exact=True).click()
        expect(volume.get_by_role('alert')).to_have_text(messages['couldNotLoadDataTryAgain'])
        expect(volume.get_by_role('meter')).to_have_count(0)
        volume.get_by_role('button', name=messages['refresh'], exact=True).click()
        expect(volume.get_by_role('meter')).to_be_visible()
        panel = page.get_by_role('region', name=messages['workflowValues'])
        panel.get_by_label(messages['scope'], exact=True).select_option(scope)
        expect(panel).to_contain_text(messages['workflowValuesEmpty'])
        panel.get_by_role('button', name=messages['addWorkflowValue']).click()
        panel.locator('[name=name]').fill(entry['name'])
        panel.locator('[name=value]').fill(values[index])
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        panel.get_by_role('button', name=messages['create'], exact=True).click()
        expect(panel.get_by_role('status')).to_have_text(messages['workflowValueSaved'])
        saved, = api(path, token=admin)['items']
        assert set(saved) == {'name', 'kind', 'scope', 'revision', 'updated_at'} and saved['scope'] == scope
        url = api.__globals__['base'] + '/api/v1/' + path.replace(':', '%3A')
        invalid = [[dict(saved, scope='wrong')], [saved, saved], [dict(saved, revision='../bad')]][index]
        page.route(url, lambda route, _request, data=invalid: route.fulfill(json={'items': data}), times=1)
        refresh = panel.get_by_role('button', name=messages['refresh'], exact=True)
        refresh.click()
        expect(panel.get_by_role('alert')).to_have_text(messages['couldNotLoadDataTryAgain'])
        expect(panel.get_by_role('button', name=messages['addWorkflowValue'])).to_be_disabled()
        expect(panel.get_by_role('button', name=messages['remove'], exact=True)).to_have_count(0)
        refresh.click()
        api(path, entry, admin, 409)
        panel.get_by_role('button', name=messages['replaceWorkflowValue']).click()
        expect(panel.locator('[name=value]')).to_have_value('')
        panel.locator('[name=value]').fill(values[index+3])
        if index == 0:
            api(path, dict(entry, expected_revision=saved['revision']), admin)
        if index == 1:
            def stale_receipt(route, _request, previous=saved):
                response = route.fetch()
                assert response.status == 200 and response.json()['revision'] != previous['revision']
                route.fulfill(json=previous)
            page.route(url, stale_receipt, times=1)
        panel.get_by_role('button', name=messages['saveChanges']).click()
        if index < 2:
            expect(panel.get_by_role('alert')).to_have_text(messages['workflowValueChanged' if not index else 'workflowValueUnknown'])
            expect(panel.locator('[name=value]')).to_have_count(0)
            refresh.click()
        else:
            expect(panel.get_by_role('status')).to_have_text(messages['workflowValueSaved'])
        current, = api(path, token=admin)['items']
        assert current['revision'] != saved['revision']
        api(path + '/' + saved['revision'] + '/remove', {}, admin, 409)
        api(path + '/' + current['revision'] + '/remove', {}, user, 403)
        if index == 2:
            def lost_removal(route):
                assert route.fetch().json() == {'removed': True}
                route.fulfill(json={'removed': False})
            page.route(url + '/' + current['revision'] + '/remove', lost_removal, times=1)
        page.once('dialog', lambda d: d.accept())
        panel.get_by_role('button', name=messages['remove'], exact=True).click()
        if index == 2:
            expect(panel.get_by_role('alert')).to_have_text(messages['workflowValueUnknown'])
            refresh.click()
            expect(panel).to_contain_text(messages['workflowValuesEmpty'])
        else:
            expect(panel.get_by_role('status')).to_have_text(messages['workflowValueRemoved'])
        assert not api(path, token=admin)['items']
        api(path, dict(entry, kind='variable', value=values[index]), admin)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        assert db.execute('SELECT count(DISTINCT wrapped_key) FROM workflow_values').fetchone() == (3,)
        assert db.execute("SELECT count(*) FROM audit_log WHERE event LIKE '%workflow_value.%'").fetchone() == (12,)
    # Windows locks the live shared-memory file. instance() checks all sidecars after shutdown.
    for file in (directory / 'server.log', directory / 'jewel.db', *directory.glob('jewel.db-wal')):
        content = file.read_bytes()
        assert not any(v.encode() in content for v in values)
    print('Workflow vault: three scopes, three locales, write-only values, stale edits, revocation and audit OK')


def check_token_recovery(page, card, endpoint, repository, agent):
    add = card.get_by_role('button', name=m['gitTokenAdd'])
    refresh = card.get_by_role('button', name=m['refresh'])
    remove = card.get_by_role('button', name=m['gitTokenRevoke'])
    add.click()
    if agent:
        card.locator('[name=username]').fill('docs-bot')
        card.locator('[name=scope]').fill('translations')
    else:
        card.locator('[name=title]').fill('review grant')
    card.locator('[name=repository]').select_option(repository)
    writes = []

    def wrong_receipt(route):
        assert route.request.method == 'POST'
        response = route.fetch(timeout=10000)
        assert response.status == 201
        result = response.json()
        writes.append(result['item'])
        mismatch = dict(prefix='agent/external/docs-bot/other/') if agent else dict(writable=True)
        route.fulfill(status=201, json=dict(result, item=dict(result['item'], **mismatch)))

    page.route(endpoint, wrong_receipt, times=1)
    card.get_by_role('button', name=m['gitTokenCreate']).click()
    expect(card.get_by_role('alert')).to_contain_text(m['gitTokenUnknown'])
    expect(card.locator('code')).to_have_count(0)
    expect(add).to_be_disabled()
    row, = writes
    invalid = dict(row, prefix='agent/external/another/test/') if agent else dict(row, writable='true')
    for status, items in [(202, [row]), (200, [invalid]), (200, [row, row])]:
        page.route(endpoint, json_reply(status, dict(items=items)), times=1)
        with page.expect_response(endpoint):
            refresh.click()
        expect(refresh).to_be_visible()
        expect(remove).to_have_count(0)
        expect(add).to_be_disabled()
    with page.expect_response(endpoint) as restored:
        refresh.click()
    assert restored.value.headers['cache-control'] == 'private, no-store'
    assert restored.value.json()['items'] == [row]
    expect(card.locator('code')).to_have_count(0)
    url = endpoint + '/' + row['id'] + '/revoke'

    def lost_revoke(route):
        assert route.fetch(timeout=10000).status == 204
        writes.append('revoked')
        route.abort('connectionreset')

    page.once('dialog', lambda d: d.accept())
    page.route(url, lost_revoke, times=1)
    remove.click()
    expect(card.get_by_role('alert')).to_contain_text(m['gitTokenUnknown'])
    expect(add).to_be_disabled()
    with page.expect_response(endpoint) as recovered:
        refresh.click()
    assert recovered.value.json()['items'] == [] and writes == [row, 'revoked']
    expect(add).to_be_enabled()


def check_agent_tokens(page, base, repository, admin, user):
    path = 'admin/agent-git-tokens'
    endpoint = base + '/api/v1/' + path
    spec = dict(username='docs-bot', scope='translations', days=7, repository_id=repository)
    api(path, spec, user, 403)
    api(path, token=user, status=403)
    page.reload()
    card = page.get_by_role('region', name=m['agentGitTokens'])
    card.get_by_role('button', name=m['gitTokenAdd']).click()
    card.locator('[name=username]').fill(spec['username'])
    card.locator('[name=repository]').select_option(repository)
    card.locator('[name=scope]').fill('invalid/scope')
    assert not card.locator('form').evaluate('el => el.checkValidity()')
    card.locator('[name=scope]').fill(spec['scope'])
    expect(card.locator('[name=days]')).to_have_value('7')
    prefix = 'agent/external/docs-bot/translations/'
    expect(card.locator('output')).to_have_text(prefix)
    with page.expect_response(endpoint) as response:
        card.get_by_role('button', name=m['gitTokenCreate']).click()
    assert response.value.status == 201 and 'no-store' in response.value.headers['cache-control']
    issued = response.value.json()
    assert issued['token'].startswith('jewel_bot_') and issued['item']['prefix'] == prefix
    assert card.locator('code').inner_text() == issued['token']
    assert issued['token'] not in page.evaluate('JSON.stringify([localStorage,sessionStorage,location.href])')
    api(path + '/' + issued['item']['id'] + '/revoke', {}, user, 403)
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(page.get_by_text(messages['gitTokenOnce'].format(spec['username']))).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.reload()
    expect(card.get_by_text(prefix, exact=True)).to_be_visible()
    expect(card.locator('code')).to_have_count(0)
    remove = card.get_by_role('button', name=m['gitTokenRevoke'])
    page.once('dialog', lambda d: d.dismiss())
    remove.click()
    assert api(path, token=admin)['items'] == [issued['item']]
    page.once('dialog', lambda d: d.accept())
    remove.click()
    expect(remove).to_have_count(0)
    assert not api(path, token=admin)['items']
    check_token_recovery(page, card, endpoint, repository, True)
    print('Agent Git tokens: admin-only, mobile prefix preview, three locales, one-time secret and revoke OK')


def check_git_tokens(member, base, repository, user, manager):
    endpoint = base + '/api/v1/git-tokens'
    api('git-tokens', dict(title='wrong', repository_id=repository, writable=False, days=30), manager, 403)
    member.goto(base + '/#/settings')
    member.reload()
    card = member.locator('section').filter(has=member.get_by_text(m['gitTokens'], exact=True))
    card.get_by_role('button', name=m['gitTokenAdd']).click()
    expect(card.locator('[name=access]')).to_have_value('read')
    expect(card.locator('[name=days]')).to_have_value('30')
    card.locator('[name=title]').fill('移动终端')
    card.locator('[name=repository]').select_option(repository)
    card.locator('[name=days]').fill('7')
    with member.expect_response(endpoint) as response:
        card.get_by_role('button', name=m['gitTokenCreate']).click()
    assert response.value.status == 201 and 'no-store' in response.value.headers['cache-control']
    issued = response.value.json()
    assert issued['token'].startswith('jewel_git_') and not issued['item']['writable']
    assert card.locator('code').inner_text() == issued['token']
    assert issued['token'] not in member.evaluate('JSON.stringify([localStorage,sessionStorage,location.href])')
    assert not api('git-tokens', token=manager)['items']
    api('git-tokens/' + issued['item']['id'] + '/revoke', {}, manager, 404)
    for locale in ('en', 'zh-TW', 'zh-CN'):
        member.locator('select:has(option[value="zh-TW"])').select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(member.get_by_text(messages['gitTokenOnce'].format('alice'))).to_be_visible()
        assert member.evaluate('document.documentElement.scrollWidth <= innerWidth')
    card.get_by_role('button', name=m['done'], exact=True).click()
    expect(card.locator('code')).to_have_count(0)
    member.reload()
    expect(card.get_by_text('移动终端', exact=True)).to_be_visible()
    expect(card.locator('code')).to_have_count(0)
    remove = card.get_by_role('button', name=m['gitTokenRevoke'])
    member.once('dialog', lambda d: d.dismiss())
    remove.click()
    assert api('git-tokens', token=user)['items'] == [issued['item']]
    member.once('dialog', lambda d: d.accept())
    remove.click()
    expect(remove).to_have_count(0)
    assert not api('git-tokens', token=user)['items']
    check_token_recovery(member, card, endpoint, repository, False)
    print('Personal Git tokens: mobile, three locales, one-time display, owner isolation, cancel and revoke OK')


def check_worker_rollout(source, base, snapshot, machine):
    # No real SSH here. Intercept every request to the synthetic workers and
    # exercise the real admin login, confirmation, reload and UI state machine.
    page = source.context.new_page()
    page.set_default_timeout(10000)
    errors, calls = [], []
    page.on('pageerror', lambda error: errors.append(type(error).__name__))
    nodes = []
    for i, arch in enumerate(['x86_64', 'aarch64', 'x86_64']):
        node = dict(os='linux', version='1', arch=arch, job_sandbox=1, job_deadline=1, agent_sandbox=1, job_env_pipe=1)
        nodes.append(dict(machine, id=f'worker-{i}', name=f'worker-{i}', role='trusted' if i == 1 else 'worker',
                          host=f'host-{i}.invalid', status='ready', host_key_fingerprint='SHA256:' + str(i) * 43,
                          last_probe=dict(node=node)))
    servers = base + '/api/v1/servers'
    page.route(base + '/api/v1/bootstrap', lambda route: route.fulfill(json=dict(snapshot, servers=nodes)))
    page.route(servers, lambda route: route.fulfill(json=dict(items=nodes)))
    digests = ['a' * 64, 'b' * 64, 'c' * 64]
    target = ['c' * 64, 'd' * 64, 'c' * 64]
    mode = 'success'

    def respond(route):
        request = route.request
        assert request.method == 'POST'
        name = request.url.split('/')[-2]
        i = next(i for i, n in enumerate(nodes) if n['id'] == name)
        arch = nodes[i]['last_probe']['node']['arch']
        body = request.post_data_json
        calls.append((i, body['action']))
        if body == dict(action='check'):
            return route.fulfill(json=dict(arch=arch, installed_sha256=digests[i], bundled_sha256=target[i]))
        assert request.headers['x-jewel-node-receipt'] == '1'
        assert body == dict(action='rollout', confirm=True, name=name, arch=arch, installed_sha256=digests[i],
                            bundled_sha256=target[i], host_key_fingerprint=nodes[i]['host_key_fingerprint'])
        if mode == 'lost':
            return route.fulfill(status=202, body='\n{"status":200,')
        if mode == 'busy':
            return route.fulfill(status=409, json=dict(error='node_rollout_unavailable'))
        if mode != 'mismatch':
            digests[i] = target[i]
        node = nodes[i]['last_probe']['node']
        receipt = dict(node=dict(node, job_env_pipe=0) if mode == 'regressed' else node, server=nodes[i])
        return route.fulfill(status=202, json=dict(status=200, body=receipt))

    page.route(servers + '/worker-*/node-update', respond)
    page.goto(base + '/#/servers')
    for lang, mode in [('en', 'lost'), ('zh-TW', 'busy'), ('zh-CN', 'mismatch'), ('zh-CN', 'regressed'), ('zh-CN', 'success')]:
        calls.clear()
        digests[:] = ['a' * 64, 'b' * 64, 'c' * 64]
        m = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        page.get_by_role('button', name=m['workerRollout'], exact=True).click()
        dialog = page.get_by_role('dialog', name=m['workerRollout'])
        checks = dialog.get_by_role('checkbox')
        expect(checks).to_have_count(3)
        for i in [1, 2, 0]:
            expect(checks.nth(i)).not_to_be_checked()
            checks.nth(i).check()
        dialog.get_by_role('button', name=m['rolloutPreview']).click()
        apply = dialog.get_by_role('button', name=m['rolloutApply'])
        expect(apply).to_be_enabled()
        expect(dialog).to_contain_text(m['rolloutCount'].format(2, 3))
        expect(dialog.locator('[data-rollout-worker="worker-1"]')).to_contain_text(target[1])
        assert dialog.evaluate('el => el.scrollWidth <= el.clientWidth + 1 && document.documentElement.scrollWidth <= innerWidth')
        preview = [(i, 'check') for i in (1, 2, 0)]
        assert calls == preview
        page.once('dialog', lambda d: d.dismiss())
        apply.click()
        assert calls == preview
        page.once('dialog', lambda d: d.accept())
        apply.click()
        if mode == 'success':
            expect(dialog).to_contain_text(m['rolloutDone'].format(2))
            assert calls == preview + [(1, 'rollout'), (1, 'check'), (0, 'rollout'), (0, 'check')]
        else:
            alert = dialog.get_by_role('alert')
            expect(alert).to_contain_text(m['rolloutStopped'])
            reasons = {'lost': m['errors']['node_receipt_unknown'], 'busy': m['errors']['node_rollout_unavailable'],
                       'mismatch': m['rolloutVersion'], 'regressed': m['rolloutCapabilities']}
            expect(alert).to_contain_text(reasons[mode])
            assert calls == preview + [(1, 'rollout')] + ([(1, 'check')] if mode == 'mismatch' else [])
        expect(apply).to_have_count(0)
        dialog.get_by_role('button', name=m['close'], exact=True).click()
        expect(dialog).to_have_count(0)
    assert not errors
    page.close()
    print('Rolling updates: mobile tri-lingual preview, exact order, stop on unknown, busy, mismatch and missing capability OK')


def check_server_reads(page, base, admin, host, card):
    endpoint = base + '/api/v1/servers'
    data = api('servers', token=admin)['items']
    row = next(s for s in data if s['id'] == host)
    invalid = [dict(items=[row, row]), dict(items=[dict(row, labels='{}')]),
               dict(items=[dict(row, node_upload=dict(received=10, total=9, updating=True, elapsed_seconds=1))])]
    for locale, bad in zip(('en', 'zh-TW', 'zh-CN'), invalid, strict=True):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        page.route(endpoint, lambda r, _request, data=bad: r.fulfill(json=data), times=1)
        with page.expect_response(endpoint):
            page.evaluate('window.dispatchEvent(new Event("online"))')
        alert = page.get_by_role('alert').filter(has_text=messages['serverRefreshFailed'])
        expect(alert).to_be_visible()
        expect(card.get_by_role('button', name=messages['editServer'])).to_be_enabled()
        expect(card.get_by_role('progressbar')).to_have_count(0)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        with page.expect_response(endpoint) as result:
            alert.get_by_role('button', name=messages['retry']).click()
        assert result.value.status == 200 and result.value.request.method == 'GET'
        expect(alert).to_have_count(0)

    path = 'servers/' + host + '/probe-history'
    url = base + '/api/v1/' + path
    history = api(path, token=admin)
    latest = history['items'][0]
    assert len(history['items']) == 4
    region = card.get_by_role('region', name=m['probeHistory'])
    interrupted = 'probe_handshake_interrupted_twice'
    samples = list(history['items'])
    samples[0] = dict(latest, automatic=True, status='offline', error=interrupted)
    samples[1] = dict(samples[1], status='ready', error=None)
    recheck = dict(items=samples, interval_seconds=300, recheck_after_seconds=30)
    for index, bad in enumerate(({}, dict(history, interval_seconds=-1), dict(history, items=[latest, latest]),
                                 dict(recheck, recheck_after_seconds=0), dict(recheck, interval_seconds=0),
                                 dict(recheck, items=[dict(samples[0], automatic=False), samples[1]]),
                                 dict(recheck, items=[samples[0], samples[2]]),
                                 dict(recheck, items=[dict(samples[0], error='probe_credentials'), samples[1]]),
                                 dict(history, items=history['items'][::-1]),
                                 dict(history, items=[dict(latest, checked_at='invalid')]),
                                 dict(history, items=[dict(latest, error={})]), dict(history, items=[None]),
                                 dict(history, items=[dict(latest, build_cache=dict(bytes=4, idle_bytes=5))]),
                                 dict(history, items=[dict(latest, build_cache=dict(unknown=True, bytes=4))]),
                                 dict(history, items=[dict(latest, artifact_quota=dict(limit_bytes=8, used_bytes=-1))]),
                                 dict(history, items=[dict(latest, workspace_cleanup='unknown')]),
                                 dict(history, items=[dict(latest, id=i) for i in range(97, 0, -1)]))):
        page.route(url, lambda r, _request, data=bad: r.fulfill(json=data), times=1)
        with page.expect_response(url):
            if index:
                region.get_by_role('button', name=m['retry']).click()
            else:
                card.get_by_role('button', name=m['details'], exact=True).click()
        expect(region.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
        expect(region.get_by_role('listitem')).to_have_count(0)
        expect(card.get_by_role('button', name=m['checkServerKey'])).to_be_enabled()
    late = []
    page.route(url, lambda r: late.append(r), times=1)
    with page.expect_request(url):
        region.get_by_role('button', name=m['retry']).click()
    expect(card.get_by_text(m['loadingHistory'])).to_be_visible()
    card.get_by_role('button', name=m['collapse'], exact=True).click()
    card.get_by_role('button', name=m['details'], exact=True).click()
    expect(region.get_by_role('listitem')).to_have_count(3)
    late[0].fulfill(json=dict(history, items=[]))
    expect(region.get_by_text(m['probeSummary'].format(4, 0))).to_be_visible()
    card.get_by_role('button', name=m['collapse'], exact=True).click()
    def early_recheck(route):
        route.fulfill(json=recheck)

    page.route(url, early_recheck)
    card.get_by_role('button', name=m['details'], exact=True).click()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        panel = card.get_by_role('region', name=messages['probeHistory'])
        expect(panel.get_by_text(messages['probeRecheck'].format(30))).to_be_visible()
        expect(panel.get_by_text(messages['errors'][interrupted], exact=True)).to_be_visible()
        failures = panel.get_by_role('button', name=messages['probeErrorsOnly'].format(3))
        failures.click()
        expect(failures).to_have_attribute('aria-pressed', 'true')
        expect(panel.get_by_text(messages['probeNoLink'])).to_have_count(0)
        expect(panel.get_by_role('listitem')).to_have_count(3)
        panel.get_by_role('button', name=messages['allProbes'].format(4)).click()
        expect(failures).to_have_attribute('aria-pressed', 'false')
        expect(panel.get_by_role('listitem')).to_have_count(4)
        panel.get_by_role('button', name=messages['collapse'], exact=True).click()
        expect(panel.get_by_role('listitem')).to_have_count(3)
        expect(panel.get_by_text(messages['probeNoLink'])).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.unroute(url, early_recheck)
    stages = ['probe_handshake', 'probe_login_incomplete', 'probe_node_channel']
    samples = [dict(history['items'][i], error=stage) for i, stage in enumerate(stages)]
    card.get_by_role('button', name=m['collapse'], exact=True).click()
    page.route(url, lambda r: r.fulfill(json=dict(history, items=samples)), times=1)
    card.get_by_role('button', name=m['details'], exact=True).click()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        for stage in stages:
            expect(card.get_by_text(messages['errors'][stage], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    card.get_by_role('button', name=m['collapse'], exact=True).click()
    card.get_by_role('button', name=m['details'], exact=True).click()
    expect(region.get_by_text(m['probeSummary'].format(4, 0))).to_be_visible()
    print('Server reads: stale summary retained, scoped retry, invalid samples and late response isolation OK')


def exercise(directory, admin, password, browser, extra_secrets):
    base = api.__globals__['base']
    static = fixture['STATIC']
    worker, target = [api('servers', dict(name=role, role=role, host='localhost', user='demo', region=region), admin, 201)['id']
                      for role, region in [('worker', 'west'), ('deploy', 'east')]]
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
    page.get_by_role('link', name=m['adminUsers'], exact=True).click()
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
    for tab in ('admin', 'admin/usage', 'admin/users'):
        member.goto(base + '/#/' + tab)
        expect(member.get_by_text(m['superAdministratorAccessRequired'], exact=True)).to_be_visible()
    member.goto(base + '/#/')
    api('auth/me', token=old, status=401)
    user = api('auth/login', dict(username='alice', password=secret))['token']
    for actor in (user, static):
        api('admin/members', dict(username='other'), actor, 403)
        api('admin/storage', token=actor, status=403)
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
    search = dict(branch='main', expected_head='0' * 40, query='demo')
    api('repositories/bob/demo/search', search, user, 403)
    api('repositories/alice/demo/search', search, user, 409)
    api('repositories/bob/demo/new-file', dict(branch='main', expected_head='0' * 40, path='a.txt'), user, 403)
    model = api('models', dict(name='local', model='demo', base_url='https://fixture.invalid/v1',
                               api_key=secrets.token_hex(16)), admin, 201)['id']
    api('models/' + model + '/usage', token=user, status=403)
    snapshot = api('bootstrap', token=user)
    assert all(snapshot[k] == [] for k in ('models', 'users', 'organizations', 'servers'))
    assert [r['owner'] for r in snapshot['repositories']] == ['alice']
    check_git_tokens(member, base, snapshot['repositories'][0]['id'], user, manager)
    check_agent_tokens(page, base, snapshot['repositories'][0]['id'], admin, user)
    check_workflow_values(directory, page, admin, user, snapshot['repositories'][0]['id'], extra_secrets)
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
    preview_path = path + '/release/preview'
    for token in (user, manager, static):
        api(preview_path, dict(server_id=target), token, 403)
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
    settings_path = 'servers/' + worker + '/settings'
    old_settings = dict(name='worker', region='west', labels=[], capacity=1)
    new_settings = dict(name='builder', region='north', labels=['linux', 'x86_64'], capacity=3)
    edit = dict(expected=old_settings, settings=new_settings)
    for actor in (user, static):
        api(settings_path, edit, actor, 403, method='PUT')
    api('servers/' + target + '/settings', edit, manager, 403, method='PUT')
    api('servers/' + target + '/settings', dict(expected=dict(old_settings, name='deploy', region='east'),
        settings=new_settings), admin, 400, method='PUT')
    update = 'servers/' + worker + '/node-update'
    rotation = 'servers/' + worker + '/key-rotation'
    for actor in (user, manager, static):
        api('servers/' + worker + '/revoke', dict(action='check'), actor, 403)
        api('servers/' + worker + '/revoke', dict(action='apply', confirm=True, expected={}), actor, 403)
    for actor in (user, static):
        api(rotation, dict(action='check'), actor, 403)
        api(rotation, dict(action='apply', confirm=True, previous='SHA256:test'), actor, 403)
    assert api(rotation, dict(action='check'), manager, 409)['error'] == 'rotation_unavailable'
    api('servers/' + target + '/key-rotation', dict(action='check'), manager, 403)
    for actor in (user, static):
        api(update, dict(action='check'), actor, 403)
        api(update, dict(action='apply', confirm=True, installed_sha256='a'*64, bundled_sha256='b'*64), actor, 403)
    api(update, dict(action='check'), manager, 400)
    api('servers/' + target + '/node-update', dict(action='check'), manager, 403)
    api('servers/' + worker + '/docker', dict(method='info'), manager, 403)
    api('servers/' + worker + '/install-node', dict(confirm=False), manager, 400)
    api('servers/' + worker + '/prepare-worker', dict(confirm=True), manager, 403)
    api(path + '/dispatch', {}, user, 403)
    api(path + '/children/diff/0', token=manager, status=403)
    api(path + '/children/diff/0', token=user, status=404)
    api(permissions, grant(alice), manager)
    api(history, token=user, status=403)
    print('Cross-account repository, model, run and manager boundaries OK')

    page.goto(base + '/#/servers')
    dedicated = dict(name='trusted', role='trusted', host='localhost', user='demo',
                     host_key_fingerprint='SHA256:dedicated', host_key_confirmed=True)
    api('servers', dedicated, admin, 400)
    api('servers', dict(dedicated, login=dict(method='password', password='unused')), admin, 409)
    api('servers', dict(dedicated, role='arbitrary'), admin, 400)
    identity_url = base + '/api/v1/servers/identity'
    assert api('servers/identity', dict(host='duplicate.invalid', port=22, name='..'), admin, 400)['error'] == 'invalid value: server name'
    api('servers/identity', dict(host='duplicate.invalid', port=22, name='worker'), user, 403)
    for locale, width in [('en', 360), ('zh-TW', 960), ('zh-CN', 375)]:
        page.set_viewport_size(dict(width=width, height=812))
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        opener = page.get_by_role('button', name=messages['addServer'])
        opener.click()
        dialog = page.get_by_role('dialog', name=messages['addServer'])
        name = dialog.get_by_placeholder('worker-a')
        expect(name).to_be_focused()
        assert dialog.evaluate('d => d.matches(":modal")')
        dialog.locator('select:has(option[value="trusted"])').select_option('trusted')
        expect(dialog.get_by_text(messages['trustedWorkerHint'])).to_be_visible()
        name.fill('worker')
        dialog.get_by_placeholder('10.0.0.11').fill('duplicate.invalid')
        dialog.get_by_placeholder('jewel', exact=True).fill('runner')
        dialog.get_by_label(messages['serverLabels']).fill('linux， x86_64, linux, ')
        read = dialog.get_by_role('button', name=messages['readServerIdentity'])
        with page.expect_response(identity_url) as preflight:
            read.click()
        assert preflight.value.request.post_data_json == dict(host='duplicate.invalid', port=22, name='worker')
        assert preflight.value.status == 409 and preflight.value.json()['error'] == 'server_name_taken'
        expect(dialog.get_by_role('alert')).to_have_text(messages['errors']['server_name_taken'])
        expect(name).to_be_focused()
        expect(dialog.locator('[name=password]')).to_have_count(0)
        name.fill('available')
        expect(dialog.get_by_role('alert')).to_have_count(0)
        page.route(identity_url, lambda route: route.fulfill(json={'fingerprint': 'SHA256:short'}), times=1)
        read.click()
        expect(dialog.get_by_role('alert')).to_have_text(messages['cannotReadServerIdentity'])
        expect(dialog.locator('[name=password]')).to_have_count(0)
        # Only the SSH handshake is stubbed here. Exercise a race with another registration at final POST.
        page.route(identity_url, lambda route: route.fulfill(json={'fingerprint': 'SHA256:' + 'A' * 43}), times=2)
        read.click()
        expect(dialog.locator('#server-identity')).to_be_focused()
        dialog.get_by_role('checkbox').check()
        dialog.locator('[name=password]').fill('must-be-cleared')
        name.fill('worker')
        expect(dialog.locator('[name=password]')).to_have_count(0)
        read.click()
        expect(dialog.get_by_role('checkbox')).not_to_be_checked()
        dialog.get_by_role('checkbox').check()
        password_field = dialog.locator('[name=password]')
        password_field.fill('unused')
        with page.expect_response(base + '/api/v1/servers') as conflict:
            dialog.get_by_role('button', name=messages['signInAndAdd']).click()
        assert conflict.value.status == 409 and conflict.value.json()['error'] == 'server_name_taken'
        assert conflict.value.request.post_data_json['labels'] == ['linux', 'x86_64']
        expect(dialog.get_by_role('alert')).to_have_text(messages['errors']['server_name_taken'])
        expect(name).to_be_focused()
        expect(password_field).to_have_value('')
        expect(dialog.get_by_placeholder('worker-a')).to_have_value('worker')
        assert dialog.evaluate('d => d.scrollWidth <= d.clientWidth')
        page.keyboard.press('Escape')
        expect(opener).to_be_focused()
    page.unroute(identity_url)
    print('Dedicated workers: managed enrollment only, host isolation, trilingual name conflict before SSH OK')
    card = page.locator('.j-card').filter(has=page.get_by_role('heading', name='worker', exact=True))
    edit_button = card.get_by_role('button', name=m['editServer'])
    edit_button.click()
    dialog = page.get_by_role('dialog')
    expect(dialog.get_by_label(m['name'], exact=True)).to_have_value('worker')
    expect(dialog.get_by_role('button', name=m['saveChanges'])).to_be_disabled()
    dialog.get_by_label(m['name'], exact=True).fill('deploy')
    dialog.get_by_role('button', name=m['saveChanges']).click()
    expect(dialog.get_by_role('alert')).to_have_text(m['errors']['server_name_taken'])
    expect(dialog.get_by_label(m['name'], exact=True)).to_be_focused()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        dialog.locator('select:has(option[value="zh-TW"])').select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(dialog.get_by_role('alert')).to_have_text(messages['errors']['server_name_taken'])
        expect(dialog.get_by_text(messages['serverIdentityHint'])).to_be_visible()
        assert dialog.evaluate('d => d.scrollWidth <= d.clientWidth')
    dialog.get_by_label(m['name'], exact=True).fill('builder')
    dialog.get_by_label(m['region'], exact=True).fill('north')
    dialog.get_by_label(m['serverLabels']).fill('linux， x86_64, linux, ')
    dialog.get_by_label(m['concurrencyLabel']).fill('3')
    with page.expect_response(base + '/api/v1/' + settings_path) as saved:
        dialog.get_by_role('button', name=m['saveChanges']).click()
    assert saved.value.status == 200 and saved.value.request.post_data_json == edit
    expect(page.get_by_text(m['serverSaved'])).to_be_visible()
    changed_card = page.locator('.j-card').filter(has=page.get_by_role('heading', name='builder', exact=True))
    expect(changed_card.get_by_role('button', name=m['editServer'])).to_be_focused()
    changed_card.get_by_role('button', name=m['editServer']).click()
    expect(dialog.get_by_label(m['serverLabels'])).to_have_value('linux, x86_64')
    assert api(settings_path, dict(expected=new_settings, settings=old_settings), manager, method='PUT') == old_settings
    dialog.get_by_label(m['region'], exact=True).fill('stale')
    dialog.get_by_role('button', name=m['saveChanges']).click()
    expect(dialog.get_by_role('alert')).to_have_text(m['errors']['server_settings_changed'])
    expect(dialog.get_by_role('alert')).to_be_focused()
    assert dialog.evaluate('el => el.matches(":modal")')
    expect(dialog.get_by_role('button', name=m['saveChanges'])).to_be_disabled()
    page.keyboard.press('Escape')
    expect(edit_button).to_be_focused()
    deploy_card = page.locator('.j-card').filter(has=page.get_by_role('heading', name='deploy', exact=True))
    deploy_card.get_by_role('button', name=m['editServer']).click()
    expect(dialog.get_by_label(m['concurrencyLabel'])).to_have_count(0)
    dialog.get_by_label(m['region'], exact=True).fill('lost-receipt')
    deploy_path = 'servers/' + target + '/settings'
    original = dict(old_settings, name='deploy', region='east')
    changed = dict(original, region='lost-receipt')

    def lose_receipt(route):
        assert route.request.post_data_json == dict(expected=original, settings=changed)
        assert route.fetch().status == 200
        route.abort()

    page.route(base + '/api/v1/' + deploy_path, lose_receipt, times=1)
    with page.expect_response(base + '/api/v1/bootstrap'):
        dialog.get_by_role('button', name=m['saveChanges']).click()
    expect(dialog.get_by_role('alert')).to_have_text(m['errors']['server_edit_unknown'])
    expect(dialog.get_by_role('button', name=m['saveChanges'])).to_be_disabled()
    page.keyboard.press('Escape')
    expect(deploy_card.get_by_text('lost-receipt', exact=False)).to_be_visible()
    assert api(deploy_path, dict(expected=changed, settings=original), admin, method='PUT') == original
    print('Trilingual server edits, name conflict, delegated management and concurrent change protection OK')
    endpoint = base + '/api/v1/' + permissions
    page.route(endpoint, lambda route: route.fulfill(json=dict(users=[], items=[{}])), times=1)
    card.get_by_role('button', name=m['serverPermissions']).click()
    expect(card.get_by_text(m['couldNotLoadDataTryAgain'])).to_be_visible()
    card.get_by_role('button', name=m['retry'], exact=True).click()
    selector = card.get_by_label(m['grantMember'])
    selector.select_option(alice)
    save_rights = card.get_by_role('button', name=m['saveChanges'], exact=True)
    expect(save_rights).to_be_disabled()
    api(permissions, grant(alice, operate=True), manager)
    card.get_by_label(m['grantUse']).check()
    with page.expect_response(lambda r: r.url == endpoint and r.request.method == 'PUT') as conflict:
        save_rights.click()
    assert conflict.value.status == 409
    assert conflict.value.request.post_data_json == dict(expected=grant(alice), grant=grant(alice, can_use=True))
    expect(selector).to_have_value('')
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(card.get_by_text(messages['grantChanged'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    selector.select_option(alice)
    expect(card.get_by_label(m['grantOperate'])).to_be_checked()
    expect(card.get_by_label(m['grantUse'])).not_to_be_checked()

    def lose_grant(route):
        assert route.request.method == 'PUT'
        assert route.request.post_data_json == dict(expected=grant(alice, operate=True), grant=grant(alice))
        assert route.fetch().status == 200
        route.fulfill(status=200, json=grant(bob_id))

    page.route(endpoint, lose_grant, times=1)
    with page.expect_response(lambda r: r.url == endpoint and r.request.method == 'GET'):
        card.get_by_role('button', name=m['revokeServer']).click()
    expect(card.get_by_text(m['grantReceiptUnknown'], exact=True)).to_be_visible()
    expect(selector).to_have_value('')
    selector.select_option(alice)
    expect(card.get_by_label(m['grantOperate'])).not_to_be_checked()
    expect(card.get_by_role('button', name=m['revokeServer'])).to_have_count(0)
    print('Host grants: malformed list recovery, competing manager, translated conflict and mismatched revoke receipt OK')
    page.get_by_label(m['grantUse']).check()
    page.get_by_role('button', name=m['saveChanges'], exact=True).click()
    expect(page.get_by_text(m['grantSaved'])).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    member.goto(base + '/#/servers')
    member.reload()
    expect(member.get_by_text(m['rightUse'], exact=True)).to_be_visible()
    expect(member.get_by_role('button', name=m['serverPermissions'])).to_have_count(0)
    expect(member.get_by_role('button', name=m['editServer'])).to_have_count(0)
    # Keep the same server visible while removing and restoring management.
    # An old dialog must not be resurrected by a later poll.
    for manage in (True, False, True, False):
        api(permissions, grant(alice, can_use=True, manage=manage), admin)
        with member.expect_response(base + '/api/v1/servers'):
            member.evaluate('window.dispatchEvent(new Event("online"))')
        button = member.get_by_role('button', name=m['editServer'])
        expect(button).to_have_count(int(manage))
        expect(member.get_by_role('dialog')).to_have_count(0)
        if manage:
            button.click()
            region = member.get_by_role('dialog').get_by_label(m['region'], exact=True)
            expect(region).to_have_value('west')
            region.fill('discarded')
    # Use the same granted worker with an old, malformed or verified probe.
    view = member.context.new_page()
    view.set_viewport_size(dict(width=360, height=760))
    snapshot = api('bootstrap', token=user)
    machine = next(s for s in snapshot['servers'] if s['id'] == worker)
    info = dict(os='linux', arch='x86_64', git=True, agent_runtime=True, job_sandbox=1)
    machine.update(status='ready', host_key_confirmed=1, last_probe=dict(node=info))
    view.route(base + '/api/v1/bootstrap', lambda route: route.fulfill(json=snapshot))
    view.goto(base + '/#/run/' + run)
    for locale in ('en', 'zh-TW', 'zh-CN'):
        view.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(view.get_by_text(messages['waitingForWorker'])).to_be_visible()
        assert view.evaluate('document.documentElement.scrollWidth <= innerWidth')
    for value in ('1', 1):
        info.update(agent_sandbox=value)
        view.reload()
        expect(view.locator('.j-run-steps')).to_be_visible()
        expect(view.get_by_text(m['waitingForWorker'])).to_have_count(int(value != 1))
        view.goto(base + '/#/servers')
        machine_card = view.locator('.j-card').filter(has=view.get_by_role('heading', name='worker', exact=True))
        machine_card.get_by_role('button', name=m['details'], exact=True).click()
        expect(machine_card.get_by_role('button', name=m['offboardCheck'])).to_have_count(0)
        badge = m['nodeDetected' if value == 1 else 'nodeNotDetected']
        expect(machine_card.get_by_text(m['nodeAgentSandbox'] + ' · ' + badge, exact=True)).to_be_visible()
        expect(machine_card.get_by_text(m['nodeBothBlocked' if value != 1 else 'nodeJobsBlocked'])).to_be_visible()
        expect(machine_card.get_by_text(m['nodeFeatureHint'].format(m['nodeDeadline']))).to_be_visible()
        expect(machine_card.get_by_text(m['nodeRefreshHint'])).to_have_count(int(value != 1))
        view.goto(base + '/#/run/' + run)
    info.update(agent_sandbox=0, agent_runtime=False, git=False, job_sandbox=0, job_deadline=1, planner_harness=1)
    view.goto(base + '/#/servers')
    view.reload()
    expect(machine_card.get_by_text(m['nodeBothBlocked'])).to_be_visible()
    expect(machine_card.get_by_text(m['nodeIsolationHint'])).to_have_count(0)
    machine_card.get_by_role('button', name=m['details'], exact=True).click()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        view.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        for key in ('nodeBothBlocked', 'nodeIsolationHint', 'nodeGitHint', 'nodeRuntimeHint'):
            expect(machine_card.get_by_text(messages[key], exact=True)).to_be_visible()
        expect(machine_card.get_by_text(messages['nodePlannerHarness'] + ' · ' + messages['nodeDetected'])).to_be_visible()
        assert view.evaluate('document.documentElement.scrollWidth <= innerWidth')
    checks = dict(root=True, bwrap=False, prlimit=False, python='outdated', git=False)
    # A use-only member must never see a trusted worker. Exercise the
    # diagnostics and trusted capabilities in an actual administrator view.
    machine['role'] = 'trusted'
    view.reload()
    expect(view.get_by_role('alert').filter(has_text=m['couldNotLoadDataTryAgain'])).to_be_visible()
    expect(machine_card).to_have_count(0)
    view.close()
    view = page.context.new_page()
    view.set_viewport_size(dict(width=360, height=760))
    snapshot = api('bootstrap', token=admin)
    machine = next(s for s in snapshot['servers'] if s['id'] == worker)
    machine.update(status='ready', host_key_confirmed=1, last_probe=dict(node=info))
    view.route(base + '/api/v1/bootstrap', lambda route: route.fulfill(json=snapshot))
    info.update(worker_checks=checks, git=True)
    view.goto(base + '/#/servers')
    machine_card = view.locator('.j-card').filter(has=view.get_by_role('heading', name='worker', exact=True))
    machine_card.get_by_role('button', name=m['details'], exact=True).click()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        view.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        for key in ('nodeRootHint', 'nodePythonOld', 'nodeGitHint'):
            expect(machine_card.get_by_text(messages[key], exact=True)).to_be_visible()
        for name, package in (('bwrap', 'Bubblewrap'), ('prlimit', 'util-linux')):
            text = messages['nodeProgramHint'].format('/usr/bin/' + name, package)
            expect(machine_card.get_by_text(text, exact=True)).to_be_visible()
        for key in ('nodeIsolationHint', 'nodeRuntimeHint', 'nodePolicyHint'):
            expect(machine_card.get_by_text(messages[key], exact=True)).to_have_count(0)
        assert view.evaluate('document.documentElement.scrollWidth <= innerWidth')
    checks.update(root=False, bwrap=True, prlimit=True, git=True)
    for status, text in [('failed', m['nodePythonFailed']), ('ready', m['nodeRuntimeHint']),
                         ('unavailable', m['nodeProgramHint'].format('/usr/bin/python3', 'Python 3.11+'))]:
        checks['python'] = status
        view.reload()
        machine_card.get_by_role('button', name=m['details'], exact=True).click()
        expect(machine_card.get_by_text(text, exact=True)).to_be_visible()
        expect(machine_card.get_by_text(m['nodePolicyHint'])).to_be_visible()
        expect(machine_card.get_by_text(m['nodeRootHint'])).to_have_count(0)
    info.update(git=True, job_sandbox=1, job_env_pipe='1')
    view.reload()
    expect(machine_card.get_by_text(m['nodeAgentBlocked'])).to_be_visible()
    machine['role'] = 'trusted'
    view.reload()
    machine_card.get_by_role('button', name=m['details'], exact=True).click()
    expect(machine_card.get_by_text(m['nodeJobsBlocked'])).to_be_visible()
    expect(machine_card.get_by_text(m['nodeFeatureHint'].format(m['nodeEnvPipe']))).to_be_visible()
    expect(machine_card.get_by_text(m['nodeRuntimeHint'])).to_have_count(0)
    expect(machine_card.get_by_text('/usr/bin/python3', exact=False)).to_have_count(0)
    info.update(job_env_pipe=1)
    view.reload()
    expect(machine_card).to_be_visible()
    for key in ('nodeAgentBlocked', 'nodeJobsBlocked', 'nodeBothBlocked'):
        expect(machine_card.get_by_text(m[key])).to_have_count(0)
    view.close()
    print('Mobile agent queue and sandbox capability: old probe, string, integer and three locales OK')
    api('servers/' + worker + '/probe', {}, user, 403)
    api(history, token=user, status=403)
    workflow = dict(workflow='name: CI\njobs:\n  build:\n    steps:\n      - run: echo ok\n')
    api(path + '/jobs', dict(workflow, trust_level='postsubmit'), user, 403)
    api(path + '/jobs', dict(workflow, runner_server_id=target), user, 403)
    job = 'jobs/' + api(path + '/jobs', workflow, user, 201)['items'][0]['id']
    conflict = 'jobs:\n  a: {steps: [{run: echo one}]}\n  build: {needs: a, steps: [{run: echo two}]}\n'
    api(path + '/jobs', dict(workflow=conflict), user, 409)
    assert [j['job_key'] for j in api(path + '/jobs', token=user)['items']] == ['build']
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
    check_guidance(directory, base, member, worker, user, manager, alice)
    check_takeover(directory, base, page, member, path, admin, user, static, audit_user, alice)
    api(transitions, dict(state='NeedsHuman', message='inspect'), admin)
    check_notifications(directory, base, member, admin, user, manager, run, extra, job)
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
    assert api('notifications', token=user)['total'] == 0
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
    api('servers/' + target + '/docker', dict(method='listeners'), user, 403)
    api('deployments', {}, user, 403)
    api(preview_path, dict(server_id=worker), user, 403)
    api(preview_path, dict(server_id=worker), admin, 409)
    api(preview_path, dict(server_id=target, revision='main'), user, 422)
    git_request = dict(server_id=target, transport='git-build')
    auto = dict(server_id=target, transport='auto')
    api(preview_path, auto, user, 403)
    api(preview_path, git_request, user, 403)
    api(preview_path, git_request, admin, 409)
    api(preview_path, dict(server_id=target, transport='other'), admin, 422)
    plan = api(preview_path, dict(server_id=target), user)
    assert api(preview_path, auto, admin) == plan
    pin = plan['expected']
    assert pin == dict(branch='main', server_id=target,
                       revision=subprocess.check_output(['git', 'rev-parse', 'HEAD'], cwd=source, text=True).strip(),
                       config_digest=hashlib.sha256(subprocess.check_output(['git', 'show', 'HEAD:.jewel/jewel.yml'], cwd=source)).hexdigest())
    assert plan['estimate'] is None and plan['strategy'] == 'script' and not plan['require_approval']
    assert plan['steps'] == plan['rollback_steps'] == 1 and plan['timeout_seconds'] == 30
    assert plan['archive_bytes'] == len(subprocess.check_output(['git', 'archive', '--format=tar', 'HEAD'], cwd=source))
    assert 'demo-release' not in json.dumps(plan)
    for key in pin:
        stale = dict(pin, **{key: 'other'})
        assert api(path + '/release', dict(server_id=target, expected=stale), user, 409)['error'] == 'release_preview_changed'
    for malformed in [None, {}, dict(pin, strategy='script'), dict(pin, transport='auto')]:
        api(path + '/release', dict(server_id=target, expected=malformed), user, 422)
    api(path + '/release', token=admin, status=404)
    # A real binding, with the previous job assignment in the disposable fixture.
    placement = member.context.new_page()
    placement.set_viewport_size(dict(width=360, height=760))
    placement.goto(base + '/#/run/' + run)
    choice = placement.get_by_label(m['selectDeployTarget'])
    preview_url = base + '/api/v1/' + preview_path
    placement.route(preview_url, lambda r: r.fulfill(json=dict(plan, steps=-1)), times=1)
    choice.select_option(target)
    expect(placement.get_by_text(m['releaseEstimateFailed'])).to_be_visible()
    expect(placement.get_by_role('button', name=m['bindDeployTarget'])).to_be_disabled()
    placement.get_by_role('button', name=m['refreshReleasePreview']).click()
    expect(placement.get_by_text(m['releaseNoProbe'])).to_be_visible()
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('INSERT INTO server_probes(server_id,last_probe) VALUES(?,?)',
                   (target, json.dumps(dict(node=dict(os='linux', arch='x86_64', git=True, git_build=1),
                                            link=dict(rtt_us=200000, bytes_per_second=10000)))))
    git_preview = api(preview_path, git_request, admin)
    assert git_preview['expected'] == dict(pin, transport='git-build') and git_preview['archive_bytes'] == plan['archive_bytes']
    git_estimate = git_preview['estimate']
    assert git_estimate['estimate_ms'] == 800 + (git_estimate['wire_bytes']+9)//10
    picked = api(preview_path, auto, admin)
    assert picked['expected'] == pin and picked['transport'] == 'relay'
    costs = picked['estimate']['comparison']
    assert costs['relay']['estimate_ms'] == picked['estimate']['estimate_ms'] < costs['git-build']['estimate_ms']
    assert costs['git-build']['estimate_ms'] == git_estimate['estimate_ms']
    api(path + '/release', dict(server_id=target, expected=git_preview['expected']), user, 403)
    expect(placement.get_by_label(m['releaseTransport'])).to_have_count(0)
    git_page = page.context.new_page()
    git_page.set_viewport_size(dict(width=360, height=760))
    git_page.goto(base + '/#/run/' + run)
    git_page.get_by_label(m['selectDeployTarget']).select_option(target)
    selector = git_page.locator('select:has(option[value="git-build"])')
    invalid = dict(picked, estimate=dict(picked['estimate'], comparison={'relay': costs['relay']}))
    git_page.route(preview_url, lambda r: r.fulfill(json=invalid), times=1)
    selector.select_option('auto')
    expect(git_page.get_by_text(m['releaseEstimateFailed'])).to_be_visible()
    expect(git_page.get_by_role('button', name=m['bindDeployTarget'])).to_be_disabled()
    git_page.get_by_role('button', name=m['refreshReleasePreview']).click()
    expect(git_page.get_by_role('region', name=m['releasePreview'])).to_contain_text(m['relayTransport'])
    selector.select_option('git-build')
    for lang in ('en', 'zh-TW', 'zh-CN'):
        labels = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        git_page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        expect(git_page.get_by_role('region', name=labels['releasePreview'])).to_contain_text(labels['gitArchive'].split('{0}')[0])
        expect(git_page.get_by_label(labels['releaseTransport'])).to_have_value('git-build')
        assert git_page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    selector.select_option('relay')
    expect(git_page.get_by_role('region', name=m['releasePreview'])).to_contain_text(m['releaseArchive'].split('{0}')[0])
    git_page.close()
    print('Git snapshot preview: administrator only, node capability, wire budget and mobile language switching OK')
    with placement.expect_response(base + '/api/v1/' + preview_path) as refreshed:
        placement.get_by_role('button', name=m['refreshReleasePreview']).click()
    assert 'no-store' in refreshed.value.headers['cache-control']
    estimate = refreshed.value.json()['estimate']
    assert 0 < estimate['wire_bytes'] < plan['archive_bytes']
    assert estimate['estimate_ms'] == 200 + (estimate['wire_bytes']+9)//10
    assert costs['relay']['wire_bytes'] == estimate['wire_bytes']
    for lang in ('en', 'zh-TW', 'zh-CN'):
        labels = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        placement.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        summary = placement.get_by_role('region', name=labels['releasePreview'])
        expect(summary).to_contain_text(labels['releaseScript'])
        expect(summary).to_contain_text(pin['revision'][:12])
        expect(summary).to_contain_text(labels['releaseEstimate'].split('{0}')[0])
        assert placement.evaluate('document.documentElement.scrollWidth <= innerWidth')
    # Incompressible content changes the winner on the same link. The old
    # preview must still be rejected even though the release config is identical.
    (source / 'payload.bin').write_bytes(secrets.token_bytes(32768))
    for args in [('add', 'payload.bin'), ('-c', 'user.name=Demo', '-c', 'user.email=test@example.org', 'commit', '-qm', 'move'),
                 ('push', '-q', directory / 'repos/alice/demo.git', 'main')]:
        subprocess.run(['git', *args], cwd=source, check=True)
    picked = api(preview_path, auto, admin)
    assert picked['expected']['transport'] == picked['transport'] == 'git-build'
    costs = picked['estimate']['comparison']
    assert costs['git-build']['estimate_ms'] == picked['estimate']['estimate_ms'] < costs['relay']['estimate_ms']
    api(path + '/release', dict(server_id=target, expected=picked['expected']), user, 403)
    print('Automatic SSH/Git selection: missing probe, real wire costs, opposite winners, concrete pins and authority OK')
    submit = placement.get_by_role('button', name=m['bindDeployTarget'])
    with placement.expect_response(base + '/api/v1/' + path + '/release') as rejected:
        submit.click()
    assert rejected.value.status == 409 and rejected.value.request.post_data_json['expected'] == pin
    expect(placement.get_by_text(m['releasePreviewChanged'])).to_be_visible()
    expect(submit).to_be_disabled()
    api(path + '/release', token=admin, status=404)
    with placement.expect_response(base + '/api/v1/' + preview_path) as current:
        placement.get_by_role('button', name=m['refreshReleasePreview']).click()
    current_pin = current.value.json()['expected']
    assert current_pin['revision'] != pin['revision']
    expect(placement.get_by_text(m['preferWorkerRegion'].format('east'))).to_be_visible()
    expect(placement.locator('.j-new-task')).to_be_hidden()
    menu = placement.get_by_role('button', name=m['moreNavigation'])
    menu.click()
    placement.get_by_role('button', name=m['newTask'], exact=True).click()
    expect(placement.locator('dialog.j-task')).to_be_visible()
    placement.keyboard.press('Escape')
    expect(menu).to_be_focused()
    expect(choice).to_have_value(target)
    placement.get_by_role('checkbox', name=m['requireDeploymentApproval']).check()
    with placement.expect_response(base + '/api/v1/' + path + '/release') as bound:
        placement.get_by_role('button', name=m['bindDeployTarget']).click()
    assert bound.value.status == 200 and bound.value.json()['server_id'] == target
    assert bound.value.request.post_data_json['expected'] == current_pin
    assert bound.value.json()['require_approval'] is True
    assert api(path + '/release', token=user)['phase'] == 'bound'
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('UPDATE jobs SET runner_server_id=?,started_at=created_at WHERE id=?', (worker, job.split('/')[1]))
    api(permissions, grant(alice, can_use=True), admin)
    placement.reload()
    for lang in ('en', 'zh-TW', 'zh-CN'):
        messages = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        placement.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        placement.evaluate('theme=>document.documentElement.dataset.theme=theme', 'dark' if lang == 'zh-TW' else 'light')
        notice = messages['crossRegionWorkers'].format('worker · west', 'deploy · east')
        expect(placement.get_by_text(notice)).to_be_visible()
        assert placement.evaluate('document.documentElement.scrollWidth <= innerWidth')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            placement.screenshot(path=Path(folder) / f'placement-{lang}.png')
    for region in (' EAST ', ' ', 'west'):
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute('UPDATE servers SET region=? WHERE id=?', (region, worker))
        placement.reload()
        expect(placement.get_by_text(m['deployAfterApproval'].format('deploy · east'))).to_be_visible()
        expect(placement.get_by_text(m['crossRegionWorkers'].split('{')[0])).to_have_count(int(region == 'west'))
    api(permissions, grant(alice), admin)
    placement.reload()
    expect(placement.get_by_text(m['deployAfterApproval'].format('deploy · east'))).to_be_visible()
    expect(placement.get_by_text(notice)).to_have_count(0)
    api(deploy_permissions, grant(alice), admin)
    api(path + '/release', token=admin, status=404)
    api(preview_path, dict(server_id=target), user, 403)
    api(path + '/release', dict(server_id=target, expected=current_pin), user, 403)
    # A new default-branch policy must win even when a client explicitly opts out.
    policy = source / '.jewel/jewel.yml'
    policy.write_bytes(policy.read_bytes().replace(b'deploy:', b'deploy:\n  require_approval: true'))
    for args in [('-c', 'user.name=Demo', '-c', 'user.email=test@example.org', 'commit', '-qam', 'require approval'),
                 ('push', '-q', directory / 'repos/alice/demo.git', 'main')]:
        subprocess.run(['git', *args], cwd=source, check=True)
    api(deploy_permissions, grant(alice, deploy=True), admin)
    placement.reload()
    choice.select_option(target)
    expect(placement.get_by_text(m['releaseForcedApproval'])).to_be_visible()
    forced = placement.get_by_role('checkbox', name=m['requireDeploymentApproval'])
    expect(forced).to_be_checked()
    expect(forced).to_be_disabled()
    choice.select_option('')
    expect(forced).to_have_count(0)
    expect(submit).to_have_count(0)
    expect(placement.get_by_text(m['releaseForcedApproval'])).to_have_count(0)
    choice.select_option(target)
    expect(forced).to_be_checked()
    expect(forced).to_be_disabled()
    expect(submit).to_be_enabled()
    print('Mobile release preview: three locales, missing sample, compressed wire estimate, stale HEAD and forced approval OK')
    binding_url = base + '/api/v1/' + path + '/release'
    writes = []

    def uncertain(route):
        if route.request.method != 'POST':
            return route.continue_()
        writes.append(route.request.post_data_json)
        response = route.fetch()
        assert response.status == 200 and response.json()['require_approval']
        route.fulfill(json=dict(response.json(), require_approval=False))

    placement.route(binding_url, uncertain)
    submit.click()
    for lang in ('en', 'zh-TW', 'zh-CN'):
        labels = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
        placement.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
        alert = placement.get_by_role('alert').filter(has_text=labels['releaseUnconfirmed'])
        expect(alert).to_be_visible()
        expect(placement.get_by_role('button', name=labels['bindDeployTarget'])).to_have_count(0)
        assert placement.evaluate('document.documentElement.scrollWidth <= innerWidth')
    alert.get_by_role('button', name=m['refresh']).click()
    expect(placement.get_by_text(m['deployAfterApproval'].format('deploy · east'))).to_be_visible()
    placement.unroute(binding_url, uncertain)
    assert len(writes) == 1 and writes[0]['require_approval']
    api(deploy_permissions, grant(alice), admin)
    print('Release receipts: invalid costs, missing comparison, lost approval, three locales and reread without replay OK')
    for body in (dict(server_id=target), dict(server_id=target, require_approval=False)):
        api(deploy_permissions, grant(alice, deploy=True), admin)
        assert api(path + '/release', body, user)['require_approval'] is True
        api(deploy_permissions, grant(alice), admin)
        api(path + '/release', token=admin, status=404)
    placement.reload()
    expect(placement.locator('.j-run-steps')).to_be_visible()
    expect(placement.get_by_text('deploy · east', exact=False)).to_have_count(0)
    placement.close()
    print('Mobile release binding, trilingual cross-region assignment, worker and target revocation OK')
    check_path_approvals(directory, base, page, member, admin, user)
    api(deploy_permissions, grant(alice, deploy=True), admin)
    check_delivery_inbox(base, member, admin, user, manager, run, target, grant, alice, bob_id, page)
    check_repository_checks(directory, base, member, admin, user, manager, task, permissions, grant, alice)
    check_post_merge(directory, base, page, admin, user, task)
    check_manual_workflow(directory, base, member, admin, user, manager, task, permissions, grant, alice, page)

    # No legacy key is configured in this disposable instance. A failed check
    # must persist a localized diagnostic without trying to log in to a host.
    host_key = 'SHA256:' + 'D' * 42 + 'A'
    host = api('servers', dict(name='legacy', role='worker', host='localhost', user='demo',
               host_key_confirmed=True, host_key_fingerprint=host_key), admin, 201)['id']
    page.goto(base + '/#/servers')
    page.reload()
    card = page.locator('.j-card').filter(has=page.get_by_role('heading', name='legacy', exact=True))
    expect(card.get_by_text(m['nodeFirstInstall'])).to_be_visible()
    expect(card.get_by_role('button', name=m['installNode'])).to_be_enabled()
    snapshot = api('bootstrap', token=admin)
    machine = next(s for s in snapshot['servers'] if s['id'] == host)
    check_worker_rollout(page, base, snapshot, machine)
    alert = page.get_by_role('alert').filter(has_text=m['couldNotLoadDataTryAgain'])
    for code, broken in [(200, dict(snapshot, servers=[dict(machine, labels='{}')])),
                         (200, dict(snapshot, identity=dict(snapshot['identity'], is_superadmin='false'))),
                         (200, dict(snapshot, inbox=dict(snapshot['inbox'], unread=-1))),
                         (200, dict(snapshot, runs=[None])), (201, snapshot)]:
        page.route(base + '/api/v1/bootstrap', json_reply(code, broken), times=1)
        page.reload()
        expect(alert).to_be_visible()
        expect(card).to_have_count(0)
    alert.get_by_role('button', name=m['refresh']).click()
    expect(card.get_by_text(m['nodeFirstInstall'])).to_be_visible()
    machine['node_upload'] = dict(updating=False, reused=262144, received=262144, total=1048576, elapsed_seconds=39)
    page.route(base + '/api/v1/bootstrap', lambda route: route.fulfill(json=snapshot))
    page.reload()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').first.select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(card.get_by_role('progressbar', name=messages['nodeInstalling'])).to_have_attribute('value', '262144')
        expect(card.get_by_text(messages['nodeReused'].replace('{0}', '262,144'), exact=True)).to_be_visible()
        expect(card.get_by_text('25%', exact=True)).to_be_visible()
        expect(card.get_by_text(messages['nodeFirstInstall'])).to_have_count(0)
        expect(card.get_by_role('button', name=messages['nodeInstalling'])).to_be_disabled()
        expect(card.get_by_role('button', name=messages['editServer'])).to_be_disabled()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    machine['node_upload'].update(updating=True, received=1048576)
    del machine['node_upload']['reused']  # Older controllers omit the verified prefix.
    page.reload()
    expect(card.get_by_text(m['nodeVerifying'])).to_be_visible()
    expect(card.get_by_text(m['nodeReused'].replace('{0}', '262,144'), exact=True)).to_have_count(0)
    expect(card.get_by_role('progressbar', name=m['nodeUpdating'])).to_be_visible()
    page.unroute(base + '/api/v1/bootstrap')
    for _ in range(4):
        assert api('servers/' + host + '/probe', {}, admin, 502)['error'] == 'probe_credentials'
    page.goto(base + '/#/servers')
    page.reload()
    expect(card.get_by_role('progressbar')).to_have_count(0)
    expect(card.get_by_text(m['nodeFirstInstall'])).to_have_count(0)
    check_server_reads(page, base, admin, host, card)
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
    refusal = (409, 'node_update_changed')
    apply = card.get_by_role('button', name=m['applyNodeUpdate'])
    for invalid in (hashes, dict(hashes, arch='other'), dict(hashes, arch='x86_64', installed_sha256='a' * 63),
                    dict(hashes, arch='aarch64', bundled_sha256=['b' * 64])):
        page.route(url, lambda route, _request, body=invalid: route.fulfill(json=body), times=1)
        with page.expect_response(url):
            card.get_by_role('button', name=m['checkNodeUpdate']).click()
        expect(card.get_by_role('alert')).to_have_text(m['errors']['node_check_invalid'])
        expect(apply).to_have_count(0)

    def update_response(route):
        calls.append(route.request.post_data_json)
        if calls[-1]['action'] == 'check':
            route.fulfill(json=dict(arch='x86_64', **hashes))
        else:
            assert route.request.headers['x-jewel-node-receipt'] == '1'
            if refusal[0] == 409:
                route.fulfill(status=409, json=dict(error=refusal[1]))
            elif refusal[0] == 504:
                route.fulfill(status=504, body='Gateway Timeout')
            elif refusal[0] == 500:
                route.fulfill(status=500, json=dict(code='internal_server_error', message='internal server error',
                                                      error='internal_server_error', details=dict(http_status=500)))
            elif refusal[0] == 202:
                route.fulfill(status=202, body='\n\n{"status":200,"body":')
            elif refusal[0] == 200:
                route.fulfill(status=202, json=dict(status=200, body=dict(server=dict(id=host, status='ready'),
                                                                         node=dict(os='linux', arch='aarch64', version='1'))))
            elif refusal[0] == 403:
                route.fulfill(status=202, json=dict(status=403, body=dict(error='forbidden')))
            else:
                route.fulfill(status=202, json=dict(status=refusal[0], body=dict(error=refusal[1])))

    page.route(url, update_response)
    card.get_by_role('button', name=m['checkNodeUpdate']).click()
    expect(card.get_by_text(hashes['installed_sha256'])).to_be_visible()
    expect(card.get_by_text(hashes['bundled_sha256'])).to_be_visible()
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    page.once('dialog', lambda dialog: dialog.dismiss())
    apply.click()
    assert calls == [dict(action='check')]
    page.once('dialog', lambda dialog: dialog.accept())
    apply.click()
    expect(card.get_by_role('alert')).to_have_text(m['errors']['node_update_changed'])
    expect(apply).to_have_count(0)
    assert calls == [dict(action='check'), dict(action='apply', confirm=True, **hashes)]
    for refusal in ((507, 'node_storage_full'), (502, 'node_update_rolled_back'), (409, 'node_update_inspection'),
                    (502, 'node_transfer_interrupted'), (502, 'node_upload_incomplete'),
                    (504, 'node_receipt_unknown'), (500, 'node_receipt_unknown'), (202, 'node_receipt_unknown'),
                    (200, 'node_receipt_unknown'), (403, 'node_receipt_denied')):
        card.get_by_role('button', name=m['checkNodeUpdate']).click()
        page.once('dialog', lambda dialog: dialog.accept())
        apply.click()
        for locale in ('en', 'zh-TW', 'zh-CN'):
            page.locator('select:has(option[value="zh-TW"])').select_option(locale)
            messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
            expect(card.get_by_role('alert')).to_have_text(messages['errors'][refusal[1]])
            expect(apply).to_have_count(0)
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    print('Mobile node comparison, cancel, confirmation, stale state, storage, rollback and inspection OK')
    key_url = base + '/api/v1/servers/' + host + '/key-rotation'
    check_key = card.get_by_role('button', name=m['checkServerKey'])
    waiting = []
    page.route(key_url, lambda route: waiting.append(route), times=1)
    with page.expect_request(key_url):
        check_key.click()
    expect(card.get_by_role('button', name=m['collapse'], exact=True)).to_be_disabled()
    waiting[0].continue_()
    expect(card.get_by_role('button', name=m['collapse'], exact=True)).to_be_enabled()
    expect(card.get_by_role('alert')).to_have_text(m['errors']['rotation_unavailable'])
    fingerprints = dict(previous='SHA256:' + 'A' * 43, next='SHA256:' + 'B' * 42 + 'A')
    rotate = card.get_by_role('button', name=m['rotateKey'])
    resume = card.get_by_role('button', name=m['resumeRotation'])

    def invalid_check(endpoint, button, invalid, absent):
        page.route(endpoint, lambda route: route.fulfill(json=invalid), times=1)
        with page.expect_response(endpoint) as response:
            button.click()
        assert response.value.request.post_data_json == dict(action='check')
        expect(button).to_be_enabled()
        expect(card.get_by_role('alert')).to_have_text(m['errors']['key_check_invalid'])
        for locator in absent:
            expect(locator).to_have_count(0)

    for invalid in (dict(phase='unknown', **fingerprints), dict(phase='completed', **fingerprints),
                    dict(phase='ready', **fingerprints), dict(phase='staging', previous=host_key, next=None),
                    dict(phase='retiring', previous=host_key, next=host_key),
                    dict(phase='ready', previous=[host_key], next=None)):
        invalid_check(key_url, check_key, invalid, [rotate, resume, card.get_by_text(m['rotationDone'])])
    phase = 'ready'
    rotations = []

    def key_response(route):
        rotations.append(route.request.post_data_json)
        if rotations[-1]['action'] == 'check':
            route.fulfill(json=dict(phase=phase, previous=fingerprints['previous'],
                                    next=None if phase == 'ready' else fingerprints['next']))
        elif phase == 'ready':
            route.fulfill(status=502, json=dict(error='rotation_pending'))
        else:
            route.fulfill(json=dict(phase='completed', **fingerprints))

    page.route(key_url, key_response)
    check_key.click()
    page.once('dialog', lambda dialog: dialog.dismiss())
    rotate.click()
    assert rotations == [dict(action='check')]
    page.once('dialog', lambda dialog: dialog.accept())
    rotate.click()
    expect(card.get_by_role('alert')).to_have_text(m['errors']['rotation_pending'])
    expect(rotate).to_have_count(0)
    assert rotations[-1] == dict(action='apply', confirm=True, previous=fingerprints['previous'], next=None)
    for next_phase, message in [('staging', 'rotationStaging'), ('retiring', 'rotationRetiring')]:
        phase = next_phase
        check_key.click()
        for locale in ('en', 'zh-TW', 'zh-CN'):
            page.locator('select:has(option[value="zh-TW"])').select_option(locale)
            messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
            expect(card.get_by_text(messages[message], exact=True)).to_be_visible()
            expect(card.get_by_text(fingerprints['next'], exact=True)).to_be_visible()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    for response, code in [(dict(json=dict(phase='completed', previous=host_key, next=fingerprints['next'])),
                            'key_receipt_unknown'),
                           (dict(json=dict(phase='completed', previous=fingerprints['previous'], next=host_key)),
                            'key_receipt_unknown'),
                           (dict(status=504, body='Gateway Timeout'), 'key_receipt_unknown'),
                           (dict(status=403, json=dict(error='forbidden')), 'key_receipt_denied')]:
        page.route(key_url, lambda route, _request, data=response: route.fulfill(**data), times=1)
        page.once('dialog', lambda dialog: dialog.accept())
        with page.expect_response(key_url) as sent:
            resume.click()
        assert sent.value.request.post_data_json == dict(action='apply', confirm=True, **fingerprints)
        for locale in ('en', 'zh-TW', 'zh-CN'):
            page.locator('select:has(option[value="zh-TW"])').select_option(locale)
            messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
            expect(card.get_by_role('alert')).to_have_text(messages['errors'][code])
            expect(resume).to_have_count(0)
            expect(card.get_by_text(messages['rotationDone'])).to_have_count(0)
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
        check_key.click()
        expect(resume).to_be_enabled()
    page.once('dialog', lambda dialog: dialog.accept())
    resume.click()
    expect(card.get_by_text(m['rotationDone'])).to_be_visible()
    expect(card.get_by_role('button', name=m['resumeRotation'])).to_have_count(0)
    assert rotations[-1] == dict(action='apply', confirm=True, **fingerprints)
    page.unroute(key_url, key_response)
    print('Mobile dedicated SSH key: legacy refusal, cancel, pending, trilingual resume and fingerprints OK')
    # Browser contract only. Real SSH removal and alternate key sources run in Compose.
    revoke_url = base + '/api/v1/servers/' + host + '/revoke'
    check = card.get_by_role('button', name=m['offboardCheck'])
    check.click()
    expect(card.get_by_role('alert')).to_have_text(m['errors']['revoke_unavailable'])
    preview = dict(host_key=host_key, key='SHA256:' + 'C' * 42 + 'A', pending=False, archives=2)
    confirm = card.get_by_role('button', name=m['offboardConfirm'])
    field = card.get_by_label(m['offboardType'].format('legacy'))
    for invalid in (dict(key=host_key), dict(key='SHA256:short'), dict(key=[preview['key']]), dict(pending=0),
                    dict(archives=-1), dict(archives='2'), dict(archives=2**53)):
        invalid_check(revoke_url, check, dict(preview, **invalid), [field, confirm])
    requests = []

    def removal_response(route):
        requests.append(route.request.post_data_json)
        if requests[-1]['action'] == 'check':
            route.fulfill(json=preview)
        elif not preview['pending']:
            route.fulfill(status=409, json=dict(error='revoke_inspect'))
        else:
            route.fulfill(json=dict(phase='revoked', key=preview['key']))

    page.route(revoke_url, removal_response)
    check.click()
    field.fill('Legacy')
    expect(confirm).to_be_disabled()
    card.get_by_role('button', name=m['cancel'], exact=True).click()
    assert requests == [dict(action='check')]
    check.click()
    expect(field).to_have_value('')
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        expect(card.get_by_text(messages['offboardImpact'].format(2))).to_be_visible()
        expect(card.get_by_text(preview['key'], exact=True)).to_be_visible()
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    field.fill('legacy')
    with page.expect_response(base + '/api/v1/bootstrap'):
        confirm.click()
    expect(card.get_by_role('alert')).to_have_text(m['errors']['revoke_inspect'])
    assert requests[-1] == dict(action='apply', confirm=True, expected=preview)
    check.click()
    field.fill('legacy')
    page.route(revoke_url, lambda route: route.fulfill(json=dict(phase='revoked', key=host_key)), times=1)
    with page.expect_response(base + '/api/v1/bootstrap'):
        confirm.click()
    expect(card.get_by_role('alert')).to_have_text(m['errors']['key_receipt_unknown'])
    expect(field).to_have_count(0)
    expect(confirm).to_have_count(0)
    expect(check).to_be_enabled()
    assert requests[-1] == dict(action='check')
    snapshot = api('bootstrap', token=admin)
    machine = next(s for s in snapshot['servers'] if s['id'] == host)
    machine['status'] = 'revoking'
    preview['pending'] = True

    def offboarding_snapshot(route):
        route.fulfill(json=snapshot)

    page.route(base + '/api/v1/bootstrap', offboarding_snapshot)
    page.reload()
    expect(card.get_by_text(m['offboardPending'])).to_be_visible()
    for button in ('checkNodeUpdate', 'checkServerKey', 'checkCapabilities', 'serverPermissions', 'installNode', 'editServer'):
        expect(card.get_by_role('button', name=m[button])).to_have_count(0)
    card.get_by_role('button', name=m['offboardResume']).click()
    field.fill('legacy')
    snapshot['servers'].remove(machine)
    confirm.click()
    expect(page.get_by_text(m['offboardDone'].format('legacy'))).to_be_visible()
    expect(card).to_have_count(0)
    assert requests[-1] == dict(action='apply', confirm=True, expected=preview)
    page.unroute(base + '/api/v1/bootstrap', offboarding_snapshot)
    page.unroute(revoke_url, removal_response)
    print('Mobile SSH offboarding: admin restriction, exact name, trilingual impact, interrupted and resumed OK')
    # Keep the last good sample visible through a failed check. Older samples
    # have no total; a missing cleanup response must not read as zero errors.
    gib = 2**30
    sample = dict(os='linux', arch='x86_64', git=True, disk_available_bytes=0, disk_total_bytes=100*gib,
                  worker_checks=dict(root=False, bwrap=False, prlimit=True, git=True, python='ready'),
                  build_cache=dict(bytes=23*gib, idle_bytes=18*gib),
                  artifact_quota=dict(limit_bytes=8*gib, used_bytes=9*gib),
                  workspace_cleanup=dict(removed=3, errors=1, pressure=True))
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('INSERT INTO server_probes(server_id,last_probe) VALUES(?,?)',
                   (host, json.dumps(dict(node=sample))))
        db.executemany('''INSERT INTO probe_history(server_id,automatic,status,disk_available_bytes,
                       disk_total_bytes,workspace_cleanup,artifact_quota,build_cache) VALUES(?,1,'ready',?,?,?,?,?)''', [
            (host, 4*gib, None, None, json.dumps(dict(limit_bytes=None, used_bytes=0)), None),
            (host, 5*gib, 100*gib, json.dumps(dict(failed=True)), json.dumps(dict(limit_bytes=gib, used_bytes=None)),
             json.dumps(dict(unknown=True))),
            (host, 65*gib, 100*gib, json.dumps(dict(removed=0, errors=0, pressure=True)),
             json.dumps(dict(limit_bytes=10*gib, used_bytes=9*gib)), json.dumps(dict(bytes=0, idle_bytes=0))),
        ])
    assert api('servers/' + host + '/probe', {}, admin, 502)['error'] == 'probe_credentials'
    page.reload()
    expect(card.get_by_role('meter')).to_have_attribute('aria-valuenow', '0')
    card.get_by_role('button', name=m['details'], exact=True).click()
    region.get_by_role('button', name=m['allProbes'].format(8)).click()
    for locale in ('en', 'zh-TW', 'zh-CN'):
        page.locator('select:has(option[value="zh-TW"])').select_option(locale)
        messages = json.loads((ROOT / f'web/src/i18n/{locale}.json').read_text(encoding='utf8'))
        meter = card.get_by_role('meter', name=messages['nodeDisk'])
        expect(meter).to_have_attribute('aria-valuemax', str(100*gib))
        expect(card.get_by_text(messages['diskCritical'], exact=True)).to_be_visible()
        expect(card.get_by_text(messages['quotaUsed'].format('9 GiB', '8 GiB'), exact=True)).to_be_visible()
        expect(card.get_by_text(messages['quotaFull'], exact=True)).to_be_visible()
        expect(card.get_by_text(messages['cacheUsage'].format('23 GiB', '18 GiB'), exact=True)).to_be_visible()
        expect(card.get_by_text(messages['cacheHigh'], exact=True)).to_be_visible()
        expect(region.get_by_text(messages['cacheUsage'].format('0 KiB', '0 KiB'), exact=True)).to_have_count(1)
        expect(region.get_by_text(messages['cacheUnknown'], exact=True)).to_have_count(1)
        expect(card.get_by_text(messages['cleanupResult'].format(3, 1))).to_be_visible()
        for key in ('diskLow', 'workspacePressure', 'cleanupFailed', 'quotaLow', 'quotaUnknown', 'quotaInvalid'):
            expect(region.get_by_text(messages[key], exact=True)).to_have_count(1)
        expect(region.get_by_text(messages['probeFreeDisk'].format(4), exact=True)).to_have_count(1)
        assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
    print('Node disk: offline snapshot, zero free, relative warning, workspace pressure, failures and old samples OK')
    check_storage_inbox(directory, base, member, admin, user, host, alice, grant, sample)
    assert not errors, errors
    print('Server-specific check history, 375px expansion and three localized failure states OK')
    check_task_dialog(base, page, member, admin, user, model)
    check_issues(directory, base, member, admin, user)
    check_repository_visibility(directory, base, member, admin, user, alice, page)
    check_team_signatures(base, page, member, admin, user, alice)
    check_default_branch(page, base, admin, directory)
    check_repository_rename(browser, admin)
    check_repository_trash(browser, admin)
    check_registries(browser, admin, extra_secrets)
    check_model_revoke(page, member, base, admin, user, alice)
    check_account_change(member, base, password)
    assert not errors, errors
    check_registry_pulls(browser, directory, admin, extra_secrets)


if __name__ == '__main__':
    extra_secrets = []
    with fixture['instance'](extra_secrets=extra_secrets) as instance, sync_playwright() as playwright:
        chrome = playwright.chromium.launch(channel='chrome')
        try:
            if sys.argv[1:] == ['--repository-rename']:
                check_repository_rename(chrome, instance[1])
            elif sys.argv[1:] == ['--repository-trash']:
                check_repository_trash(chrome, instance[1])
            elif sys.argv[1:] == ['--registries']:
                check_registries(chrome, instance[1], extra_secrets)
            elif sys.argv[1:] == ['--registry-pulls']:
                check_registry_pulls(chrome, instance[0], instance[1], extra_secrets)
            elif sys.argv[1:] == ['--compose-digest']:
                check_compose_digest(chrome, instance[0], instance[1])
            else:
                exercise(*instance, chrome, extra_secrets)
        finally:
            chrome.close()
