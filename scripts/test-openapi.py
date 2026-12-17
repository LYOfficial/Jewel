# SPDX-License-Identifier: GPL-3.0-or-later
"""Validate the exported contract against the actual server and disposable Git repositories."""
import json
from http.client import HTTPConnection
import os
from pathlib import Path
import re
import runpy
import secrets
import sqlite3
import subprocess
import tempfile
from urllib.parse import urlsplit

from jsonschema import Draft202012Validator
from openapi_spec_validator import validate


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']


def export():
    with tempfile.TemporaryDirectory() as tmp:
        env = {k: v for k, v in os.environ.items() if not k.startswith('JEWEL_')}
        env.update(JEWEL_DATA_DIR=tmp, JEWEL_CONFIG=str(Path(tmp) / 'missing.toml'), JEWEL_MASTER_KEY='invalid')
        document = json.loads(subprocess.check_output([fixture['JEWEL'], 'openapi'], env=env, timeout=15))
        assert not list(Path(tmp).iterdir())
    validate(document)
    assert document['openapi'].startswith('3.1.') and document['security'] == [{'session': []}]
    assert document['components']['securitySchemes']['session']['scheme'].lower() == 'bearer'
    # Check even references inside optional branches not selected by the samples below.
    for ref in re.findall(r'"\$ref": "([^"]+)"', json.dumps(document)):
        assert ref.startswith('#/components/schemas/') and ref.split('/')[-1] in document['components']['schemas'], ref
    return document


def exercise(spec, directory, admin):
    api('openapi.json', status=401)
    assert api('openapi.json', token=admin) == spec
    assert api('openapi.json', token=fixture['STATIC']) == spec
    api('openapi.json', {}, admin, 405)
    routes = {}
    for path, entry in spec['paths'].items():
        captures = set(re.findall(r'\{(\w+)\}', path))
        assert {p['name'] for p in entry.get('parameters', []) if p['required'] and p['in'] == 'path'} == captures
        for method, op in entry.items():
            if method == 'parameters':
                continue
            public = path in ('/api/v1/auth/status', '/api/v1/auth/login')
            assert op.get('security', spec['security']) == ([] if public else spec['security'])
            assert public or {'401', '403'} <= op['responses'].keys()
            pattern = re.sub(r'\{\w+\}', '[^/]+', path.removeprefix('/api/v1/'))
            routes[method, pattern] = op
    seen = set()
    root = Draft202012Validator(spec)

    def check(schema, value, label):
        problem = next(root.evolve(schema=schema).iter_errors(value), None)
        # Do not print request or response contents (including temporary credentials).
        if problem:
            raise AssertionError((label, list(problem.path), list(problem.schema_path)))

    def call(path, body=None, status=200, *, method=None, token=admin):
        verb = method or ('GET' if body is None else 'POST')
        op, = [op for (m, pattern), op in routes.items()
               if m == verb.lower() and re.fullmatch(pattern, path.partition('?')[0])]
        label = op['operationId']
        if body is not None:
            check(op['requestBody']['content']['application/json']['schema'], body, label + ' request')
        else:
            assert not op.get('requestBody', {}).get('required'), label
        value = api(path, body, token, status, method=verb)
        response = op['responses'][str(status)]
        if 'content' in response:
            check(response['content']['application/json']['schema'], value, label + ' response')
        elif status < 300:
            assert value is None, label
        if status < 300:
            seen.add(label)
        return value

    call('auth/status', token=None)
    call('auth/me')
    invite = call('admin/members', dict(username='alice'), 201)
    alice = call('auth/login', dict(username='alice', password=invite['initial_password']), token=None)['token']
    api('openapi.json', token=alice, status=403)
    call('auth/change-password', dict(username='alice', password=secrets.token_hex(20)), token=alice)
    assert api('openapi.json', token=alice) == spec
    identity = dict(username='author', display_name='Author')
    call('users', identity, 201)
    call('users', identity)
    call('users')
    org = call('organizations', dict(name='Team', slug='team'), 201)
    call('organizations')
    members = 'admin/organizations/' + org['id'] + '/members'
    call(members, dict(role='guest', user_id=invite['user']['id'], expected_revision=call(members)['revision']))
    repo = call('repositories', dict(owner='admin', name='demo'), 201)['repository']
    call('repositories')
    prefix = 'repositories/' + repo['id']
    members = prefix + '/members'
    role = dict(username='alice', role='read', expected_revision=call(members)['revision'])
    roster = call(members, role)
    call(members, role, 409)
    call(prefix + '/visibility', dict(visibility='internal', expected_revision=roster['revision']))
    hooks = prefix + '/webhooks'
    for url in ['http://example.org/', 'https://127.1/', 'https://[::1]/', 'https://x.localhost/',
                'https://a:b@example.org/', 'https://example.org:9000/', 'https://example.org/?secret',
                'https://example.org/#part', 'https://example.org/a/../b']:
        call(hooks, dict(url=url, events=['pr']), 400)
    api(hooks, token=fixture['STATIC'], status=403)
    api(hooks, token=alice, status=403)
    call('auth/logout', method='POST', token=alice, status=204)
    api('openapi.json', token=alice, status=401)
    target = 'https://hooks.invalid/' + secrets.token_hex(24)
    subscription = dict(url=target, events=['pr', 'review', 'deploy', 'push', 'run'])
    api(hooks, dict(subscription, secret='caller-supplied'), admin, 422)
    api(hooks, dict(subscription, events=['other']), admin, 422)
    for invalid in [[], ['run', 'run']]:
        api(hooks, dict(subscription, events=invalid), admin, 400)
    hook = call(hooks, subscription, 201)
    assert re.fullmatch('[a-f0-9]{64}', hook['secret'])
    action = hooks + '/' + hook['id']
    call(action, dict(action='test'), 204)
    call(action, dict(action='test'), 409)
    call(action, dict(action='resume'), 409)
    api(action, dict(action='remove'), fixture['STATIC'], 403)

    key = directory / 'contract-key'
    subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', key], check=True, timeout=10)
    call('git-keys', dict(title='key', public_key=key.with_suffix('.pub').read_text().strip()), 201)
    call('git-keys/' + call('git-keys')['items'][0]['id'] + '/remove', method='POST', status=204)
    for endpoint, grant in [('git-tokens', dict(title='pull', writable=False)),
                            ('admin/agent-git-tokens', dict(username='assistant', scope='test'))]:
        receipt = call(endpoint, dict(grant, repository_id=repo['id'], days=1), 201)
        api('openapi.json', token=receipt['token'], status=401)
        assert call(endpoint)['items'] == [receipt['item']]
        call(endpoint + '/' + receipt['item']['id'] + '/revoke', method='POST', status=204)

    code = 'repositories/admin/demo/'
    call(code + 'tree')
    seed = dict(branch='main', initialize=True, expected_head='')
    call(code + 'new-file', dict(seed, path='demo.txt'), 204)
    file = dict(path='demo.txt', content='base\n', create_only=True)
    base = call(code + 'commit', dict(seed, message='initial', changes=[file]), 201)['commit_id']
    call(code + 'tree')
    call(code + 'blob?path=demo.txt')
    call(code + 'search', dict(branch='main', expected_head=base, query='base'))
    call(code + 'commits?limit=1&path=demo.txt')
    call(code + 'branches', dict(name='topic'), 201)
    call(code + 'branches', dict(name='parallel'), 201)
    call(code + 'branches')
    tag = call(code + 'tags', dict(action='create', name='v1', branch='main', expected_head=base), 201)
    call(code + 'tags?q=v1')
    call(code + 'tags', dict(action='delete', name='v1', expected_object=tag['object_id']))
    edit = dict(branch='topic', expected_head=base, message='edit', changes=[dict(path='demo.txt', content='new\n')])
    head = call(code + 'commit', edit, 201)['commit_id']
    call(code + 'commit', edit, 409)
    rename = dict(path='moved.txt', previous_path='demo.txt', content='base\n')
    stale = call(code + 'commit', dict(edit, changes=[rename]), 409)
    item, = stale['items']
    assert stale['current_head'] == head and item['missing'] and item['previous']['content'] == 'new\n'
    call(code + 'new-file', dict(branch='topic', expected_head=base, path='other'), 409)
    policy = code + 'path-approvals'
    call(policy, dict(revision=call(policy)['revision'], rules='demo.txt @admin'), method='PUT')
    project = dict(owner='admin', repository='demo', title='Contract')
    pull = call('pull-requests', dict(project, source_branch='topic'), 201)
    pr = 'pull-requests/' + pull['id']
    call('pull-requests')
    call(pr)
    revision = call(pr, dict(action='edit', expected_revision=0, title='Review', body=''), method='PATCH')['edit_revision']
    pins = dict(expected_revision=revision, source_oid=head, target_oid=base)
    call(pr + '/diff')
    anchor = dict(path='demo.txt', side='source', line=1)
    reviews = pr + '/reviews'
    note = dict(pins, decision='comment', body='line', anchor=anchor)
    plain = call(reviews, note, 201)
    assert not {'findings', 'confidence', 'system_reviewer', 'annotation'} & plain.keys()
    schema = root.evolve(schema=spec['components']['schemas']['CreateReviewRequest'])
    annotation = dict(severity='critical', suggestion='界' * 666 + 'ok')
    annotated = dict(note, annotation=annotation)
    for invalid in (dict(annotated, findings=[]), dict(annotated, confidence=1),
                    dict(annotated, annotation=dict(annotation, file='other')),
                    dict(annotated, annotation=dict(annotation, severity='unknown'))):
        assert not schema.is_valid(invalid)
        api(reviews, invalid, admin, 422)
    for invalid in (dict(annotated, anchor=None, body='/hold'), dict(annotated, decision='approve'),
                    dict(annotated, annotation=dict(annotation, suggestion='界' * 667)),
                    dict(annotated, annotation=dict(annotation, suggestion='a\0b'))):
        call(reviews, invalid, 422)
    call(reviews, dict(annotated, expected_revision=0), 409)
    finding = call(reviews, annotated, 201)
    assert finding['findings'] == [dict(annotation, file='demo.txt', line=1, message='line')]
    assert 'confidence' not in finding and finding['anchor'] == anchor
    assert call(reviews)['items'] == [plain, finding]
    call(pr + '/reviews', dict(pins, decision='approve'), 201)
    call(pr + '/reviews')
    call(pr + '/merge', method='POST', status=409)
    call(pr + '/merge', dict(pins, method='squash'))
    call(pr + '/diff')
    change = dict(path='demo.txt', content='incompatible\n')
    call(code + 'commit', dict(edit, branch='parallel', changes=[change]), 201)
    other = 'pull-requests/' + call('pull-requests', dict(project, source_branch='parallel'), 201)['id']
    diff = call(other + '/diff')
    assert diff['path_approvals'] == dict(conflict=True, paths=['demo.txt'])
    tips = {key: diff[key] for key in ('source_oid', 'target_oid')}
    call(other + '/reviews', dict(tips, decision='approve'), 201)
    assert call(other + '/merge', tips, 409)['paths'] == ['demo.txt']

    issues = code + 'issues'
    call(issues + '?summary=true')
    issue = call(issues, dict(title='Contract'), 201)
    call(issues)
    call(issues + '?state=open')
    path = 'issues/' + issue['id']
    call(path)
    update = dict(title='Change', body='Details', expected_revision=0, state='open')
    updated = call(path, update, method='PATCH')
    call(path, update, 409, method='PATCH')
    call(path + '/comments', dict(body='Comment'), 201)
    call(path + '/comments')
    link = dict(expected_revision=updated['edit_revision'], target=dict(pull_request=pull['id']), linked=True)
    for name, value, url, method in [
        ('TagRequest', dict(action='delete', name='v1', expected_object=tag['object_id']), code + 'tags', 'POST'),
        ('PullRequestChange', dict(action='close', expected_revision=0), other, 'PATCH'),
        ('LinkTarget', link['target'], path + '/links', 'POST'),
    ]:
        schema = root.evolve(schema=spec['components']['schemas'][name])
        invalid = dict(value, unknown=True)
        assert schema.is_valid(value) and not schema.is_valid(invalid), name
        if name == 'LinkTarget':
            # serde_json treats a second external enum key as trailing input.
            api(url, dict(link, target=invalid), admin, 400, method=method)
        else:
            api(url, invalid, admin, 422, method=method)
    linked = call(path + '/links', link)
    model = api('models', dict(name='local', model='demo', base_url='https://fixture.invalid/v1',
                               api_key=secrets.token_hex(16)), admin, 201)['id']
    call(code + 'models', dict(coder=model), method='PUT')
    models = call(code + 'models')['items']
    task = call('tasks', project, 201)
    call('tasks')
    call('tasks/' + task['id'])
    call('tasks/' + task['id'] + '/runs', {}, 201)
    preview = dict(repository_id=repo['id'], default_branch='main', models=models,
                   issue=dict(id=issue['id'], expected_revision=linked['edit_revision']))
    request = dict(request_id=secrets.token_hex(16), task=project, preview=preview)
    run = call('task-runs', request, 201)
    assert run == call('task-runs', request, 201)
    call('runs')
    call('runs/' + run['id'])
    call('runs/' + run['id'] + '/models')
    result, = call(hooks)['items']
    assert result['id'] == hook['id'] and result['host'] == 'hooks.invalid'
    assert set(result['events']) == set(subscription['events']) and not result['paused']
    assert {'run', 'review', 'pr'} <= {row['event'] for row in result['recent']}
    db = sqlite3.connect(directory / 'jewel.db')
    try:
        rows = list(db.execute('SELECT event,payload FROM webhook_deliveries ORDER BY seq'))
        db.execute("""CREATE TRIGGER reject_creation BEFORE INSERT ON audit_log
                      WHEN NEW.event->>'$.event'='pull_request.created'
                      BEGIN SELECT RAISE(ABORT,'interrupt'); END""")
        db.commit()
        api('pull-requests', dict(project, source_branch='audit-failure'), admin, 500)
        assert not db.execute("SELECT id FROM pull_requests WHERE source_branch='audit-failure'").fetchall()
        assert rows == list(db.execute('SELECT event,payload FROM webhook_deliveries ORDER BY seq'))
        db.execute('DROP TRIGGER reject_creation')
        db.commit()
        assert rows[0] == ('ping', '{}') and sum(json.loads(p).get('id') == run['id'] for _, p in rows) == 1
        assert all('body' not in json.loads(p) and 'suggestion' not in json.loads(p) for _, p in rows)
        assert not any(v in json.dumps(result) or any(v.encode() in f.read_bytes() for f in directory.glob('jewel.db*'))
                       for v in [hook['secret'], target.split('/')[-1]])
    finally:
        db.close()
    call(action, dict(action='remove'), 204)
    call(action, dict(action='test'), 404)
    assert not call(hooks)['items']
    for key, field in [('RepositoryBranchRequest', 'from_branch'), ('CreatePullRequestRequest', 'target_branch')]:
        model = spec['components']['schemas'][key]
        assert field not in model['required'] and model['properties'][field]['type'] == 'string'
        assert 'default' not in model['properties'][field]
    for invalid in ['HEAD', '-option', 'agent', 'agent/run', 'bad..name', 'test\u3000', '界'*84]:
        call('repositories', dict(owner='admin', name='invalid', default_branch=invalid), 400)
    assert not (directory / 'repos/admin/invalid.git').exists()
    for field in ['source_branch', 'target_branch']:
        api('pull-requests', {**project, 'source_branch': 'topic', field: 'bad..branch'}, admin, 400)
    for i, default in enumerate(['next/start', 'refs/tags/v1', 'a'*40]):
        name = f'custom-{i}'
        call('repositories', dict(owner='admin', name=name, default_branch=default), 201)
        custom = f'repositories/admin/{name}/'
        reference = default if not i else 'refs/heads/'+default
        empty = call(custom+'tree')
        assert empty['empty_repository'] and empty['ref'] == reference
        oid = call(custom+'commit', dict(seed, branch=default, message='initial', changes=[file]), 201)['commit_id']
        assert call(custom+'tree')['ref'] == reference
        assert call(custom+'blob?path=demo.txt')['content'] == 'base\n'
        assert call(custom+'commits')['head'] == call(custom+'commits?ref_name='+reference)['head'] == oid
        assert call(custom+'branches', dict(name='topic'), 201)['object_id'] == oid
        assert call('pull-requests', dict(project, repository=name, source_branch='topic'), 201)['target_branch'] == default
    for route, size, method in [(code + 'search', 8192, 'POST'), (code + 'tags', 32768, 'POST'),
                                (code + 'new-file', 8192, 'POST'), (members, 4096, 'POST'),
                                 (prefix + '/visibility', 4096, 'POST'), (hooks, 4096, 'POST'),
                                (pr, 640 * 1024, 'PATCH'), (pr + '/merge', 4096, 'POST')]:
        api(route, dict(payload='x' * size), admin, 413, method=method)
    # The outer limit rejects Content-Length before reading any body. Sending
    # the entire 2 MiB can race the early close and hide the 413 on Windows.
    server = urlsplit(api.__globals__['base'])
    http = HTTPConnection(server.hostname, server.port, timeout=10)
    try:
        http.request('POST', '/api/v1/' + code + 'commit', headers={
            'Authorization': 'Bearer ' + admin, 'Content-Type': 'application/json',
            'Content-Length': str(2 * 1024 * 1024 + 1), 'Expect': '100-continue'})
        assert http.getresponse().status == 413
    finally:
        http.close()
    file_schema = root.evolve(schema=spec['components']['schemas']['RepositoryFileChange'])
    assert file_schema.is_valid(dict(path='a', content=None)) and not file_schema.is_valid(dict(path='a'))
    for op in routes.values():
        if op['operationId'] in ('create_run', 'merge_pull_request'):
            body = op['requestBody']
            assert not body.get('required')
            schema = root.evolve(schema=body['content']['application/json']['schema'])
            assert schema.is_valid({}) and not schema.is_valid(None)
    assert len(seen) == len(routes), {op['operationId'] for op in routes.values()} - seen
    print(f"OpenAPI {spec['openapi']}: {len(spec['paths'])} paths, {len(seen)} live operations, "
          f"{len(spec['components']['schemas'])} schemas; CLI/HTTP, roles, body limits and revisions OK")


if __name__ == '__main__':
    contract = export()
    with fixture['instance']() as (directory, admin, _):
        exercise(contract, directory, admin)
