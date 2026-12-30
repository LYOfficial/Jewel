# SPDX-License-Identifier: GPL-3.0-or-later
"""First-use flow with real accounts and Git, a recorded worker response and no dispatch."""
import json
import os
import re
import runpy
import secrets
import sys
import time
import traceback
from pathlib import Path
from urllib.request import ProxyHandler, build_opener, install_opener

from playwright.sync_api import expect, sync_playwright

ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
BRANCH = 'release/first'
WORKER = dict(id='worker-1', role='worker', status='ready', name='local', user='demo', port=22,
              host='fixture.invalid', region='local', host_key_confirmed=1, host_key_fingerprint='SHA256:' + 'A' * 43,
              labels='[]', capacity=1, last_probe=dict(node=dict(os='linux', arch='x86_64', agent_sandbox=1)))


def account(admin, password, member, hidden):
    if not member:
        return 'admin', password, admin
    # Public code is visible to this account but cannot be used to create project tasks.
    api('repositories', dict(owner='admin', name='shared', visibility='public'), admin, 201)
    initial = api('admin/members', dict(username='writer'), admin, 201)['initial_password']
    writer = api('auth/login', dict(username='writer', password=initial))['token']
    password = secrets.token_hex(20)
    api('auth/change-password', dict(username='writer', password=password), writer)
    hidden.extend([initial, writer, password])
    return 'writer', password, writer


def prepare(admin, actor, path, member, hidden):
    api(path + '/commit', dict(branch=BRANCH, expected_head='', initialize=True, message='Initial commit',
                               changes=[dict(path='README.md', content='# First\n', create_only=True)]), actor, 201)
    key = secrets.token_hex(23)
    hidden.append(key)
    model = api('models', dict(name='offline', model='example', base_url='https://fixture.invalid/v1',
                               scope='repository:' + path.split('/', 1)[1], api_key=key), admin, 201)['id']
    if member:
        api(path + '/models', dict(coder=model), admin, method='PUT')
    items = api(path + '/coding-options', token=actor)['items']
    assert [item['model_id'] for item in items] == [model]
    return model


def activate(control, touch):
    expect(control).to_be_enabled()
    if touch:
        box = control.bounding_box()
        if min(box['height'], box['width']) < 44:
            print(f'Touch target {box["width"]:.2f} x {box["height"]:.2f} px', flush=True)
        assert min(box['height'], box['width']) >= 44
        control.tap()
    else:
        control.focus()
        expect(control).to_be_focused()
        control.press('Enter')


def inspect(card):
    assert card.evaluate("""el => document.documentElement.scrollWidth <= innerWidth &&
        el.scrollWidth <= el.clientWidth + 1 && [...el.querySelectorAll('select,a,button')].every(node => {
          const box = node.getBoundingClientRect();
          return Math.min(box.width, box.height) >= 44 && box.left >= 0 && box.right <= innerWidth + 1;
        })""")


def exercise(page, admin, password, lang, member, hidden):
    user, password, actor = account(admin, password, member, hidden)
    base = api.__globals__['base']
    root = base + '/api/v1/'
    m = json.loads((ROOT / f'web/src/i18n/{lang}.json').read_text(encoding='utf8'))
    requests, errors = [], []
    page.set_default_timeout(12000)
    page.on('pageerror', lambda error: errors.append(type(error).__name__))

    def observe(request):
        if not request.url.startswith(base + '/') or any(secret in request.url for secret in hidden):
            errors.append('unexpected origin or secret in URL')
        if request.url.startswith(root):
            requests.append((request.method, request.url[len(root):]))

    page.on('request', observe)
    page.goto(base + '/')
    page.locator('[autocomplete=username]').fill(user)
    page.locator('[autocomplete=current-password]').fill(password)
    with page.expect_response(root + 'auth/login') as login:
        activate(page.locator('form button[type=submit]'), member)
    assert login.value.status == 200
    token = login.value.json()['token']
    hidden.append(token)
    card = page.locator('[data-first-run]')
    expect(card.get_by_role('heading')).to_have_text(m['firstRepoTitle'])
    expect(card.locator('select')).to_have_count(0)
    expect(card.get_by_role('link')).to_have_attribute('href', '#/imports')
    inspect(card)
    activate(card.get_by_role('button', name=m['newRepository'], exact=True), member)
    form = page.get_by_role('dialog')
    form.get_by_label(m['repositoryName'], exact=True).fill('intro')
    form.get_by_label(m['defaultBranchLabel'], exact=True).fill(BRANCH)
    with page.expect_response(root + 'repositories') as created:
        activate(form.locator('[type=submit]'), member)
    assert created.value.status == 201
    project = created.value.json()['repository']
    assert (project['owner'], project['visibility'], project['default_branch']) == (user, 'private', BRANCH)
    path = f'repositories/{user}/intro'
    expect(page.get_by_text(m['noCommitsYet'], exact=True)).to_be_visible()
    other = api('repositories', dict(owner=user, name='other'), actor, 201)['repository']
    # Return through a fresh document to get the second project and account-scoped bootstrap.
    page.goto(base + '/')
    page.reload()
    expect(card.get_by_role('heading')).to_have_text(m['firstRunTitle'])
    picker = card.locator('select')
    expect(picker.locator('option')).to_have_count(2)
    picker.select_option(project['id'])
    expect(card.get_by_role('link')).to_have_attribute('href', f'#/r/{user}~intro')
    results = card.locator('[data-first-results]')
    check = card.get_by_role('button', name=m['firstCheck'], exact=True)
    again = card.get_by_role('button', name=m['firstRecheck'], exact=True)
    launch = card.get_by_role('button', name=m['firstWriteTask'], exact=True)
    assert ('GET', path + '/coding-options') not in requests
    start = len(requests)
    activate(check, member)
    expect(results).to_contain_text(m['firstCommitNeeded'].format(BRANCH))
    expect(results).to_contain_text(m['firstAskCoder' if member else 'firstNoCoder'])
    expect(results).to_contain_text(m['firstAskWorker' if member else 'firstWorkerMissing'])
    expect(results.locator('a')).to_have_count(0 if member else 2)
    expect(launch).to_have_count(0)
    expected = {path + '/' + suffix for suffix in ('models', 'coding-options', 'branches')} | {'servers'}
    reads = [url for method, url in requests[start:] if method == 'GET' and url in expected]
    assert sorted(reads) == sorted(expected)
    inspect(card)

    # A mismatched receipt clears all progress. A pending read cannot populate another project.
    models = root + path + '/models'
    wrong = dict(api(path + '/models', token=actor), repository_id=other['id'])
    page.route(models, lambda route: route.fulfill(json=wrong), times=1)
    activate(again, member)
    expect(card.get_by_role('alert')).to_have_text(m['couldNotLoadDataTryAgain'])
    expect(results).to_have_count(0)
    held = []
    page.route(models, lambda route: held.append(route), times=1)
    with page.expect_request(models):
        activate(check, member)
    expect(card.get_by_role('button', name=m['loadingDetails'], exact=True)).to_be_disabled()
    picker.select_option(other['id'])
    held.pop().fulfill(json=wrong)
    expect(card.get_by_role('link')).to_have_attribute('href', f'#/r/{user}~other')
    expect(results).to_have_count(0)
    expect(card.get_by_role('alert')).to_have_count(0)
    picker.select_option(project['id'])

    model = prepare(admin, actor, path, member, hidden)
    person = api('auth/me', token=actor)['identity']['user']['id']
    grant = dict(user_id=person, can_use=True, operate=False, manage=False, deploy=False)
    worker = dict(WORKER, permissions=grant) if member else WORKER
    missing = dict(worker, permissions=dict(grant, can_use=False)) if member else dict(worker, role='trusted')
    page.route(root + 'servers', lambda route: route.fulfill(json=dict(items=[missing])), times=1)
    activate(check, member)
    expect(results).to_contain_text(m['firstBranchReady'].format(BRANCH))
    expect(results).to_contain_text(m['firstBound' if member else 'firstChooseCoder'])
    expect(results).to_contain_text(m['firstAskWorker' if member else 'firstWorkerMissing'])
    expect(launch).to_have_count(0)
    page.route(root + 'servers', lambda route: route.fulfill(json=dict(items=[worker])), times=1)
    activate(again, member)
    expect(results).to_contain_text(m['firstWorkerReady'])
    inspect(card)
    activate(launch, member)
    dialog = page.locator('dialog.j-task')
    expect(dialog.locator('[name=repository] option')).to_have_count(1)
    expect(dialog.locator('[name=repository]')).to_have_value(project['id'])
    dialog.locator('[name=title]').fill('Try my first run')
    submit = dialog.locator('button[type=submit]')
    if not member:
        expect(dialog).to_contain_text(m['firstChooseCoder'])
        expect(submit).to_be_disabled()
        dialog.locator('select[name=coder_choice]').select_option(model)
    expect(dialog.locator('dl')).to_contain_text('example')
    assert all(method == 'GET' for method, _ in requests[start:])
    with page.expect_response(root + 'task-runs') as submitted:
        activate(submit, member)
    assert submitted.value.status == 201
    body = submitted.value.request.post_data_json
    assert body['preview']['repository_id'] == project['id'] and body['preview']['default_branch'] == BRANCH
    assert body['preview']['models'][0]['model_id'] == model and body['task']['merge_policy'] == 'human_required'
    run = submitted.value.json()['id']
    page.wait_for_url(base + '/#/run/' + run)
    assert api('runs/' + run, token=actor)['state'] == 'Created'
    page.goto(base + '/')
    page.reload()
    expect(page.locator('a[href="#/run/' + run + '"]').first).to_be_visible()
    expect(card).to_have_count(0)
    assert [(method, url) for method, url in requests[start:] if method != 'GET'] == [('POST', 'task-runs')]
    assert not errors, errors


def main():
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    install_opener(build_opener(ProxyHandler({})))
    with sync_playwright() as pw:
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for lang in ('zh-CN', 'zh-TW', 'en'):
                for member in (False, True):
                    hidden = []
                    print(f'First run {lang}, mobile member={member}', flush=True)
                    with fixture['instance'](extra_secrets=hidden, config_text='[probes]\ninterval_seconds=0\n') as (_, admin, password):
                        base = api.__globals__['base']
                        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
                        storage = [dict(name='jewel_locale', value=lang)]
                        page = browser.new_page(service_workers='block', has_touch=member, is_mobile=member,
                                                viewport=dict(width=390, height=844) if member else dict(width=1440, height=900),
                                                storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                        try:
                            exercise(page, admin, password, lang, member, hidden)
                        finally:
                            page.context.close()
        finally:
            browser.close()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    start = time.monotonic()
    try:
        main()
    except Exception as error:
        frames = traceback.extract_tb(error.__traceback__)
        lines = [f'{Path(f.filename).name}:{f.lineno}' for f in frames if Path(f.filename).resolve().parent == ROOT / 'scripts']
        print(f'First run Chrome failed: {type(error).__name__}, {lines}', file=sys.stderr)
        sys.exit(1)
    print(f'First run Chrome OK in {time.monotonic() - start:.1f}s: private Git, scoped checks and single task, no dispatch')
