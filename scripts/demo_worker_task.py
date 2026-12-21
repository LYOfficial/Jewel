# SPDX-License-Identifier: GPL-3.0-or-later
"""Create the worker demo's single-agent run through the mobile TaskDialog."""
from contextlib import ExitStack, contextmanager
import re
from uuid import UUID

from playwright.sync_api import expect

from demo_worker_merge import DESCRIPTION, TITLE
from demo_worker_release import receipt_json, timestamp
from demo_worker_verify import ID, require, same_json


POLICY = 'Agent review and human approval'
SPEC = dict(title=TITLE, description=DESCRIPTION, mode='single', merge_policy='agent_plus_human', max_rework=1)


def _json(page, response, token, status=200):
    request = response.request
    require(request.frame == page.main_frame and request.redirected_from is None and response.status == status
            and request.headers.get('authorization') == 'Bearer ' + token
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json',
            'invalid task response')
    if status == 201:
        require(request.method == 'POST' and request.headers.get('content-type') == 'application/json'
                and request.post_data_buffer, 'invalid task submission')
    else:
        require(request.method == 'GET' and request.post_data_buffer is None
                and response.headers.get('cache-control') == 'private, no-store', 'invalid private task read')
    data = receipt_json(response.body())
    require(isinstance(data, dict), 'invalid task receipt')
    return data


def _shown(node, text):
    expect(node).to_be_visible()
    expect(node).to_have_text(text, use_inner_text=True)


def _button(node, name):
    expect(node).to_have_accessible_name(name)
    expect(node).to_be_visible()
    expect(node).to_be_enabled()
    expect(node).to_be_in_viewport()
    box = node.bounding_box()
    require(box and min(box['width'], box['height']) >= 44, 'small mobile task button')
    return node


def _prepare(page, base, token, repository, models):
    expect(page.locator('html')).to_have_attribute('lang', 'en')
    expect(page.locator('aside a[href="#/settings"]')).to_have_attribute('title', 'admin')
    entry = _button(page.locator('main nav button.j-new-task'), 'New task')
    dialog = page.get_by_role('dialog', name='New task', exact=True)
    repo = dialog.locator('select[name=repository]')
    with page.expect_response(base + '/api/v1/repositories/acme/e2e-api/models') as preview:
        entry.tap()
        _shown(dialog.locator('#task-heading'), 'New task')
        if repo.input_value() != repository:
            repo.select_option(repository)
    bindings = _json(page, preview.value, token)
    revision = bindings.get('revision')
    require(isinstance(revision, str) and re.fullmatch('[0-9a-f]{64}', revision)
            and same_json(bindings, dict(repository_id=repository, revision=revision, items=models)),
            'unexpected repository models')

    title = dialog.locator('input[name=title]')
    description = dialog.locator('textarea')
    submit = dialog.locator('footer button[type=submit]')
    expect(submit).to_be_disabled()
    title.fill(TITLE)
    description.fill(DESCRIPTION)
    single = dialog.locator('label.j-task-mode:has(input[value=single])')
    _shown(single.locator('strong'), 'Single agent')
    single.tap()
    summary = dialog.locator('details summary')
    _shown(summary.locator('strong'), 'Advanced settings')
    summary.tap()
    policy = dialog.locator('select[name=merge_policy]')
    limit = dialog.locator('input[name=max_rework]')
    policy.select_option('agent_plus_human')
    limit.fill('1')

    expect(title).to_have_value(TITLE)
    expect(description).to_have_value(DESCRIPTION)
    expect(dialog.locator('input[name=mode]:checked')).to_have_value('single')
    expect(repo).to_have_value(repository)
    expect(repo.locator('option:checked')).to_have_text('acme/e2e-api')
    _shown(dialog.locator('span:text-is("Target branch") + div'), 'main')
    expect(dialog.get_by_role('button', name='Link issue', exact=True)).to_have_attribute('aria-expanded', 'false')
    expect(policy).to_have_value('agent_plus_human')
    expect(policy.locator('option:checked')).to_have_text(POLICY)
    expect(limit).to_have_value('1')
    _shown(summary.locator('span'), POLICY + ' · Rework 1')
    for name in ('coder_choice', 'coder_harness', 'reviewer_harness'):
        field = dialog.locator(f'select[name={name}]')
        expect(field).to_be_visible()
        expect(field).to_have_value('')
        label = 'Use repository binding' if name == 'coder_choice' else 'Use model profile'
        expect(field.locator('option:checked')).to_have_text(label)
    panel = dialog.locator('section[aria-live=polite]')
    _shown(panel.locator('strong'), 'Models and Harness')
    panel.locator('dl').scroll_into_view_if_needed()
    expect(panel.locator('dl')).to_be_in_viewport()
    expect(panel.locator('dt')).to_have_text(['Coder', 'Reviewer'], use_inner_text=True)
    expect(panel.locator('dd')).to_have_text([f"{m['model']} · {m['harness']}" for m in models], use_inner_text=True)
    _shown(dialog.locator('footer span'), 'Dispatch from the run after creation.')
    expect(dialog.get_by_role('alert')).to_have_count(0)
    require(dialog.evaluate('el => el.scrollWidth <= el.clientWidth && el.querySelector("form").checkValidity()'),
            'invalid mobile task form')
    return _button(submit, 'Create task')


def _submission(page, response, token, receipt, repository, models):
    record = _json(page, response, token, 201)
    body = receipt_json(response.request.post_data_buffer)
    key = body.get('request_id') if isinstance(body, dict) else None
    task = dict(SPEC, owner='acme', repository='e2e-api')
    preview = dict(repository_id=repository, default_branch='main', models=models, tester_harness=None)
    require(isinstance(key, str) and re.fullmatch('[0-9a-f]{32}', key)
            and same_json(body, dict(request_id=key, task=task, preview=preview)), 'wrong task request')
    run, task_id = record.get('id'), record.get('task_id')
    created = record.get('created_at')
    timestamp(created)
    require(all(isinstance(i, str) and ID.fullmatch(i) and UUID(i).version == 7 for i in (run, task_id))
            and len({run, task_id, repository, *(m['model_id'] for m in models)}) == 5
            and same_json(receipt, record) and same_json(record, dict(
                id=run, task_id=task_id, state='Created', state_version=0, rework_count=0,
                created_at=created, updated_at=created)), 'wrong Created run receipt')
    return key


def _snapshot(snapshot, repository, receipt):
    identity = snapshot['identity']
    user = identity['user']
    repo, = [r for r in snapshot['repositories'] if r['id'] == repository]
    task, = [t for t in snapshot['tasks'] if t['id'] == receipt['task_id']]
    run, = [r for r in snapshot['runs'] if r['id'] == receipt['id']]
    timestamp(task['created_at'])
    expected = dict(SPEC, id=receipt['task_id'], repository_id=repository, repository_owner='acme',
                    repository_name='e2e-api', created_at=task['created_at'])
    require(identity['is_superadmin'] is True and identity['must_change_password'] is False
            and user['username'] == 'admin' and user['kind'] == 'human' and ID.fullmatch(user['id'])
            and repo['owner'] == 'acme' and repo['name'] == 'e2e-api' and repo['default_branch'] == 'main'
            and repo['visibility'] == 'private' and repo['project_access'] is True
            and same_json(task, expected) and same_json(run, receipt), 'wrong task, run or admin snapshot')
    return user['id'], task['created_at']


@contextmanager
def _reads(page, api, run=None):
    # TaskDialog navigates before confirm necessarily returns. Match a UUID initially,
    # then check each URL against the new run ID once the 201 has been verified.
    prefix = api + 'runs/'
    with ExitStack() as stack:
        reads = {'bootstrap': stack.enter_context(page.expect_response(api + 'bootstrap'))}
        for suffix in ('', '/models', '/release'):
            url = prefix + run + suffix if run else re.compile('^' + re.escape(prefix) + ID.pattern + suffix + '$')
            reads[suffix] = stack.enter_context(page.expect_response(url))
        yield reads


def _verify(page, base, token, reads, receipt, repository, models):
    run_url = base + '/api/v1/runs/' + receipt['id']
    for suffix in ('', '/models', '/release'):
        require(reads[suffix].value.url == run_url + suffix, 'wrong task run readback URL')
    missing = _json(page, reads['/release'].value, token, 404)
    require(same_json(missing, dict(code='record_not_found', details=dict(http_status=404),
                                    message='record not found', error='record not found')),
            'expected no release for the new run')
    require(same_json(_json(page, reads[''].value, token), dict(receipt, can_control=True))
            and same_json(_json(page, reads['/models'].value, token), dict(run_id=receipt['id'], items=models)),
            'task run or model snapshot changed')
    session = _snapshot(_json(page, reads['bootstrap'].value, token), repository, receipt)
    _inspect(page, base, receipt['id'], models)
    return session


def _inspect(page, base, run, models):
    expect(page).to_have_url(base + '/#/run/' + run)
    expect(page.locator('html')).to_have_attribute('lang', 'en')
    expect(page.locator('dialog.j-task')).to_have_count(0)
    head = page.locator('.j-card:has(h1)')
    _shown(head.locator('h1'), TITLE)
    expect(head.get_by_text('Run ID: ' + run[:8], exact=True)).to_be_visible()
    for label in ('Created', 'Single agent'):
        expect(head.locator(f'.j-chip:text-is("{label}")')).to_be_visible()
    _shown(head.locator('a[href="#/r/acme~e2e-api"]'), 'acme/e2e-api')
    expect(head.get_by_role('button', name='Dispatch agent', exact=True)).to_be_visible()
    expect(head.locator('.j-run-actions input:checked')).to_have_count(0)
    expect(page.locator('.j-run-body').get_by_text('This run has not been dispatched.', exact=True)).to_be_visible()
    tabs = page.locator('.j-run-tabs')
    tabs.get_by_role('button', name='Task / Timeline', exact=True).tap()
    expect(page.locator('#run-timeline').get_by_text(DESCRIPTION, exact=True)).to_be_visible()
    _shown(page.locator('#run-timeline .j-run-event .j-chip'), 'Created')
    tabs.get_by_role('button', name='Run details', exact=True).tap()
    for label, value in [('Worker', 'Unassigned'), ('Review policy', POLICY), ('Rework', '0 / 1')]:
        _shown(page.locator(f'#run-info dt:text-is("{label}") + dd'), value)
    rows = page.locator('#run-info dt:text-is("Model snapshot") + dd p')
    expect(rows).to_have_text([f"{m['role'].title()} · {m['model']} {m['harness']}" for m in models], use_inner_text=True)


def create(page, base, repository, models, confirm, expect_unbound) -> tuple[dict, str]:
    """Submit once via confirm(button); return its unmodified 201 record and the observed request ID."""
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url in (base + '/', base + '/#/')
            and page.viewport_size == dict(width=390, height=844), 'unexpected mobile task home')
    token = page.evaluate("localStorage.getItem('jewel_token')")
    require(isinstance(token, str) and re.fullmatch('[A-Za-z0-9_-]{43}', token), 'missing admin session')
    require(isinstance(models, list) and len(models) == 2 and all(isinstance(m, dict) for m in models),
            'missing task bindings')
    coder, reviewer = (m.get('model_id') for m in models)
    ids = repository, coder, reviewer
    pinned = [dict(role='coder', model_id=coder, model='mock-agent', protocol='openai_compatible', harness='minimal@1'),
              dict(role='reviewer', model_id=reviewer, model='mock-reviewer', protocol='openai_compatible',
                   harness='jewel-native@1')]
    require(all(isinstance(i, str) and ID.fullmatch(i) and UUID(i).int for i in ids)
            and len(set(ids)) == 3 and same_json(models, pinned), 'invalid task bindings')
    api = base + '/api/v1/'
    endpoint = api + 'task-runs'
    calls = []

    def observe(request):
        if request.method != 'GET' or request.url == endpoint or request.url.endswith('/release'):
            calls.append((request.method, request.url))

    page.on('request', observe)
    try:
        button = _prepare(page, base, token, repository, pinned)
        require(not calls, 'unexpected requests before task confirmation')
        with _reads(page, api) as opened:
            with page.expect_response(lambda r: r.url == endpoint and r.request.method == 'POST') as posted:
                receipt = confirm(button)
            key = _submission(page, posted.value, token, receipt, repository, pinned)
        run = receipt['id']
        write, release = ('POST', endpoint), ('GET', api + 'runs/' + run + '/release')
        original = _verify(page, base, token, opened, receipt, repository, pinned)
        require(calls == [write, release], 'unexpected activity after task creation')
        with _reads(page, api, run) as refreshed:
            expect_unbound(run)
            require(page.reload().status == 200, 'task run refresh failed')
        current = _verify(page, base, token, refreshed, receipt, repository, pinned)
        require(current == original and calls == [write, release, release], 'task or session changed on refresh')
        return receipt, key
    finally:
        page.remove_listener('request', observe)
