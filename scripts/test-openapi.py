# SPDX-License-Identifier: GPL-3.0-or-later
"""Validate the exported contract against the actual server and disposable Git repositories."""
import hashlib
import json
from base64 import b64encode
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, closing
from datetime import datetime, timezone
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import os
from pathlib import Path
import re
import runpy
import secrets
import sqlite3
import subprocess
import tempfile
import socket
import threading
from urllib.parse import urlsplit
from urllib.error import HTTPError
from urllib.request import Request, urlopen
from uuid import uuid4

from jsonschema import Draft202012Validator
from openapi_spec_validator import validate

from remote_contract import REMOTE, ROUTES


imports = runpy.run_path(str(Path(__file__).with_name('test-import.py')))
fixture = imports['oauth']
Forge = imports['Forge']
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
    assert document['components']['securitySchemes']['gateway'] == {
        'type': 'apiKey', 'in': 'header', 'name': 'x-jewel-gateway-token'}
    checks = document['components']['schemas']['WorkerChecks']
    assert 'bwrap_size' not in checks['required'] and checks['properties']['bwrap_size']['type'] == 'boolean'
    release = checks['properties']['release']
    assert 'release' not in checks['required']
    if '$ref' in release:
        release = document['components']['schemas'][release['$ref'].rsplit('/', 1)[1]]
    assert release['type'] == 'string' and sorted(release['enum']) == ['debian_12', 'ubuntu_22_04', 'ubuntu_24_04']
    comparison = document['components']['schemas']['NodeComparison']
    assert 'resume' not in comparison['required']
    assert comparison['properties']['resume']['$ref'] == '#/components/schemas/NodeResume'
    resume = Draft202012Validator(document['components']['schemas']['NodeResume'])
    valid = dict(verified_bytes=262144, total_bytes=262145)
    assert resume.is_valid(valid) and resume.is_valid(dict(verified_bytes=66846720, total_bytes=67108864))
    for invalid in (None, {}, dict(valid, extra=1), dict(valid, verified_bytes=0), dict(valid, verified_bytes=262145),
                    dict(valid, total_bytes=262144), dict(valid, total_bytes=67108865)):
        assert not resume.is_valid(invalid)
    ranges = Draft202012Validator(document['components']['schemas']['RunEditSnapshot']['properties']['ranges'])
    assert ranges.is_valid([]) and ranges.is_valid([[1, 2]] * 1024)
    for invalid in ([[1]], [[1, 2, 3]], [[0, 1]], [[1, 1.5]], [[1, 2]] * 1025):
        assert not ranges.is_valid(invalid)
    # Check even references inside optional branches not selected by the samples below.
    for ref in re.findall(r'"\$ref": "([^"]+)"', json.dumps(document)):
        assert ref.startswith('#/components/schemas/') and ref.split('/')[-1] in document['components']['schemas'], ref
    return document


def check_oauth(call, directory, admin, member, extra_secrets):
    settings, links = 'admin/oauth', 'external-identities'
    configure, remove = settings+'/github', links+'/github/unlink'
    start, finish = 'oauth/start', 'oauth/finish'
    def current():
        return next(row for row in call(settings)['items'] if row['provider'] == 'github')

    original = current()
    assert original['client_id'] is None and call('oauth/providers', token=None) == {'items': []}
    body = dict(enabled=True, client_id='demo-github', client_secret=fixture['SECRET'], expected_revision=original['revision'])
    for token in (member, fixture['STATIC']):
        call(settings, status=403, token=token)
        call(configure, body, 403, token=token)
    call(links, status=403, token=fixture['STATIC'])
    call(configure, dict(body, enabled=False), 400)
    for path, limit in [(configure, 32768), (remove, 4096), (start, 4096), (finish, 16384)]:
        api(path, dict(payload='x'*limit), admin, 413)
        api(path, dict(unexpected=True), admin, 422)
    with closing(sqlite3.connect(directory/'jewel.db')) as db:
        def deny():
            db.executescript("""CREATE TRIGGER decline_oauth BEFORE INSERT ON audit_log
                WHEN NEW.event->>'$.kind' GLOB 'oauth.*' BEGIN SELECT RAISE(ABORT,'fixture'); END;""")

        def allow():
            db.executescript('DROP TRIGGER decline_oauth;')

        def flow(token):
            auth = call(start, dict(provider='github', intent='link' if token else 'login'), token=token)
            pending = dict(browser=auth['browser'], **fixture['authorize'](auth['url']))
            extra_secrets.extend([pending['browser'], pending['code'], pending['state']])
            return pending

        deny()
        call(configure, body, 500)
        assert current() == original
        allow()
        receipt = call(configure, body)
        assert receipt == dict(ok=True, enabled=True, provider='github', revision=current()['revision'])
        call(configure, body, 409)
        assert call('oauth/providers', token=None) == {'items': ['github']}
        register = dict(provider='github', intent='register')
        call(start, register, 404, token=None)
        call(start, register, 409)
        call(start, dict(register, history=False), 400, token=None)
        call(start, dict(provider='github', intent='login'), 409)
        call(start, dict(provider='github', intent='link'), 403, token=None)
        deny()
        call(finish, flow(member), 500, token=member)
        assert call(links, token=member)['items'] == []
        allow()
        late = flow(member)
        assert call(finish, flow(member), token=member) == {'token': None}
        assert call(links)['items'] == []
        old, = call(links, token=member)['items']
        assert old['aliases'] == 3 and old['external_id'] == '31'
        pin = dict(expected_revision=old['revision'])
        call(remove, pin, 409)
        deny()
        call(remove, pin, 500, token=member)
        assert call(links, token=member)['items'] == [old]
        sessions = db.execute('SELECT count(*) FROM auth_sessions').fetchone()
        call(finish, flow(None), 500, token=None)
        assert db.execute('SELECT count(*) FROM auth_sessions').fetchone() == sessions
        allow()
        assert call(remove, pin, token=member) == dict(ok=True, provider='github', removed_revision=old['revision'])
        call(finish, late, 409, token=member)
        assert not db.execute('SELECT 1 FROM contributor_aliases').fetchall()
        call(finish, flow(member), token=member)
        call(remove, pin, 409, token=member)
        login = call(finish, flow(None), token=None)['token']
        extra_secrets.append(login)
        new, = call(links, token=login)['items']
        assert old['revision'] != new['revision']
        grants = 'import-authorizations'
        upgrade = dict(provider='github', intent='import', history=False)
        call(start, upgrade, 403)
        call(start, dict(upgrade, intent='link'), 400, token=login)
        call(start, dict(provider='github', intent='import'), 400, token=login)
        call(grants, token=fixture['STATIC'], status=403)

        def grant(token, status=200):
            auth = call(start, upgrade, token=token)
            pending = dict(browser=auth['browser'], **fixture['authorize'](auth['url'], history=False))
            extra_secrets.extend([pending['browser'], pending['code'], pending['state']])
            result = call(finish, pending, status, token=token)
            if status == 200:
                assert result['token'] is None
                item = result['authorization']
                assert item['external_id'] == '31' and item['history'] is False
                assert call(grants, token=token)['items'] == [item]
                return item['id']

        deny()
        grant(login, 500)
        assert not call(grants, token=login)['items']
        allow()
        gid = grant(login)
        revoke = f'{grants}/{gid}/revoke'
        for caller in (admin, member):
            assert not call(grants, token=caller)['items']
            call(revoke, method='POST', status=404, token=caller)
            call('import-jobs/discover', dict(provider='github', grant=gid), 403, token=caller)
        deny()
        call(revoke, method='POST', status=500, token=login)
        assert call(grants, token=login)['items'][0]['id'] == gid
        allow()
        call(revoke, method='POST', status=204, token=login)
        call(revoke, method='POST', status=404, token=login)
        grant(login)
        revoked = flow(login)
        call('auth/logout', status=204, method='POST', token=login)
        assert not db.execute('SELECT id FROM import_grants').fetchall()
        call(finish, revoked, 403, token=login)
        assert revoked['code'] in fixture['Provider'].codes
        grant(member)
        call(remove, dict(expected_revision=new['revision']), token=member)
        assert not call(grants, token=member)['items']
        call(configure, dict(enabled=False, expected_revision=receipt['revision']))
        assert current()['client_id'] is None and current()['revision'] != original['revision']
        call(configure, body, 409)
    print('OAuth: real TLS callbacks, original session, stale settings and links, atomic audit and ABA OK')


def check_organization_teams(call, spec, admin, alice, org, user_id):
    path = f'admin/organizations/{org}/teams'
    repo = call('repositories', dict(owner='team', name='engine'), 201)['repository']
    initial = call(path)
    assert initial['members'] == [dict(user_id=user_id, username='alice')]
    assert initial['repositories'] == [dict(id=repo['id'], name='engine')] and initial['items'] == []
    grant = dict(repository_id=repo['id'], role='read')
    create = dict(expected_revision=initial['revision'], team_id=None, name='engineers', user_ids=[user_id], grants=[grant])
    for token, status in ((None, 401), (alice, 403), (fixture['STATIC'], 403)):
        call(path, status=status, token=token)
        call(path, create, status, method='PUT', token=token)
    call('admin/organizations/missing/teams', status=404)
    schema = Draft202012Validator(spec).evolve(schema=spec['components']['schemas']['TeamChange'])
    assert not schema.is_valid(dict(create, grants=[dict(grant, role='owner')]))
    missing = {k: v for k, v in create.items() if k != 'team_id'}
    assert not schema.is_valid(missing)
    api(path, missing, admin, 422, method='PUT')
    api(path, dict(create, extra=True), admin, 422, method='PUT')
    api(path, dict(create, name='x' * 65536), admin, 413, method='PUT')

    created = call(path, create, method='PUT')
    team, = created['items']
    assert team['id'] and team == dict(id=team['id'], name='engineers', user_ids=[user_id], grants=[grant])
    assert created['revision'] != initial['revision'] and call(path) == created
    write = dict(grant, role='write')
    change = dict(create, expected_revision=created['revision'], team_id=team['id'], grants=[write])
    call(path, dict(change, name='renamed'), 400, method='PUT')
    updated = call(path, change, method='PUT')
    assert updated['items'] == [dict(team, grants=[write])] and updated['revision'] != created['revision']
    clear = dict(change, user_ids=[], grants=[])
    assert call(path, clear, 409, method='PUT')['code'] == 'organization_teams_changed'
    assert call(path) == updated
    cleared = call(path, dict(clear, expected_revision=updated['revision']), method='PUT')
    assert cleared['items'] == [dict(team, user_ids=[], grants=[])] and cleared['revision'] != updated['revision']
    assert call(path) == cleared
    print('Organization teams: human superadmin, create, immutable name, grant replacement, stale revision and removal OK')


def check_team_approvals(call, spec, admin, outsider, extra_secrets):
    invite = call('admin/members', dict(username='signer'), 201)
    user = invite['user']['id']
    signer = call('auth/login', dict(username='signer', password=invite['initial_password']), token=None)['token']
    password = secrets.token_hex(20)
    extra_secrets.extend([invite['initial_password'], password, signer])
    call('auth/change-password', dict(username='signer', password=password), token=signer)
    org = call('organizations', dict(name='Quality', slug='quality'), 201)['id']
    members = f'admin/organizations/{org}/members'
    teams = f'admin/organizations/{org}/teams'
    repo = call('repositories', dict(owner='quality', name='library'), 201)['repository']
    code = 'repositories/quality/library/'
    policy = code + 'path-approvals'
    grants = [dict(repository_id=repo['id'], role='read')]
    rule = 'src/ @quality/reviewers'
    draft = dict(revision=0, rules=rule)

    def role(value):
        call(members, dict(user_id=user, role=value, expected_revision=call(members)['revision']))

    def team(users, access):
        roster = call(teams)
        team_id = roster['items'][0]['id'] if roster['items'] else None
        call(teams, dict(expected_revision=roster['revision'], team_id=team_id, name='reviewers',
                         user_ids=users, grants=access), method='PUT')

    # Inherited code access cannot substitute for the team's explicit grant.
    role('reporter')
    team([user], [])
    call(policy, draft, 400, method='PUT')
    team([], grants)
    call(policy, draft, 400, method='PUT')
    team([user], grants)
    call('organizations', dict(name='Mirror', slug='mirror'), 201)
    call('repositories', dict(owner='mirror', name='library'), 201)
    call('repositories/mirror/library/path-approvals', draft, 400, method='PUT')
    for invalid in ('src/ @signer', 'src/ @quality/missing', rule + '/extra'):
        call(policy, dict(draft, rules=invalid), 400, method='PUT')
    call(policy, draft, 403, method='PUT', token=signer)
    saved = call(policy, dict(draft, rules=rule+'\n'+rule), method='PUT')
    assert saved == call(policy) == dict(revision=1, rules=rule)

    def commit(branch, head, path, content, **options):
        change = dict(path=path, content=content, create_only=not head)
        body = dict(branch=branch, expected_head=head, changes=[change], message='Update '+path, **options)
        return call(code+'commit', body, 201)['commit_id']

    base = commit('main', '', 'src/lib.txt', 'base\n', initialize=True)
    project = dict(owner='quality', repository='library', title='Review library')
    # A team token in the prospective .jewel/owners is invalid, and a change
    # outside src/ must not be disclosed through the restricted endpoint.
    bad = commit('local-rule', base, '.jewel/owners', rule+'\n', create_from='main')
    local = 'pull-requests/' + call('pull-requests', dict(project, source_branch='local-rule'), 201)['id']
    assert call(local+'/diff')['path_approvals'] == dict(invalid=True)
    call(local+'/team-approval', token=signer, status=403)
    local_pins = dict(expected_revision=0, policy_revision=saved['revision'], assignment_revision='0'*64, source_oid=bad, target_oid=base)
    call(local+'/team-approval', local_pins, 403, token=signer)

    # Use a non-default target so both tips can advance through the real editor.
    call(code+'branches', dict(name='release'), 201)
    head = commit('topic', base, 'src/lib.txt', 'first\n', create_from='main')
    request = dict(project, source_branch='topic', target_branch='release', body='Private PR description')
    call('pull-requests', request, 403, token=signer)
    pull = call('pull-requests', request, 201)
    pr = 'pull-requests/' + pull['id']
    endpoint, reviews, merge = pr+'/team-approval', pr+'/reviews', pr+'/merge'
    pins = dict(expected_revision=pull['edit_revision'], source_oid=head, target_oid=base)
    pending = dict(pattern='src/', username='quality/reviewers', platform=True, approved=False)
    signed = dict(pending, approved=True, signed_by='signer')
    seen = '0'*64

    def signature():
        return dict(pins, policy_revision=saved['revision'], assignment_revision=seen)

    def sign():
        nonlocal seen
        diff = call(pr+'/diff')
        assert pending in diff['path_approvals']['items']
        preview = call(endpoint, token=signer)
        seen = preview['assignment_revision']
        assert re.fullmatch('[0-9a-f]{64}', seen)
        assert preview == dict(pr_id=pull['id'], edit_revision=pins['expected_revision'], policy_revision=saved['revision'],
                               assignment_revision=seen,
                               source_branch='topic', target_branch='release', source_oid=pins['source_oid'],
                               target_oid=pins['target_oid'], patch=preview['patch'], files=preview['files'], items=[pending])
        assert [f['path'] for f in preview['files']] == ['src/lib.txt']
        assert 'notes.txt' not in preview['patch'] and '-base' in preview['patch']
        assert ('+first' if pins['source_oid'] == initial_head else '+second') in preview['patch']
        receipt = call(endpoint, signature(), token=signer)
        assert receipt == dict(preview, items=[signed])
        return receipt

    def denied(token, status=403):
        call(endpoint, status=status, token=token)
        call(endpoint, signature(), status, token=token)

    denied(None, 401)
    for token in (admin, fixture['STATIC'], outsider):
        denied(token)
    for path in (pr, pr+'/diff', pr+'/history', reviews, pr+'/checks', pr+'/merge-pool', policy):
        call(path, status=403, token=signer)
    assert pull['id'] not in {row['id'] for row in call('pull-requests', token=signer)['items']}
    call(pr, dict(action='close', expected_revision=0), 403, method='PATCH', token=signer)
    call(reviews, dict(pins, decision='approve'), 403, token=signer)
    op = spec['paths']['/api/v1/pull-requests/{id}/team-approval']['post']
    schema = Draft202012Validator(spec).evolve(schema=op['requestBody']['content']['application/json']['schema'])
    for body in (pins, dict(signature(), signed_by='admin')):
        assert not schema.is_valid(body)
        api(endpoint, body, signer, 422)
    api(endpoint, dict(signature(), source_oid='x'*4096), signer, 413)

    initial_head = head
    call(endpoint, signature(), 409, token=signer)
    receipt = sign()
    # A permission upgrade preserves continuous explicit access and the signature.
    team([user], [dict(grants[0], role='write')])
    call(endpoint, signature(), 409, token=signer)
    seen = call(endpoint, token=signer)['assignment_revision']
    assert seen != receipt['assignment_revision']
    assert call(endpoint, token=signer) == call(endpoint, signature(), token=signer) == dict(receipt, assignment_revision=seen)
    event, = call('admin/audit/search', dict(q='path_approval.signed'))['items']
    assert event['actor'] == user and event['resource_id'] == pull['id']
    assert call(pr+'/diff')['path_approvals']['items'] == [signed]
    assert call(reviews)['items'] == []
    assert 'human approval' in call(merge, pins, 409)['error']
    call(reviews, dict(pins, decision='approve'), 201)
    # Removing the grant or leaving the organization retires the signature
    # permanently, even when the same user, team, grant and Git pair return.
    team([user], [])
    call(code+'tree', token=signer)
    denied(signer)
    assert call(merge, pins, 409)['error'] == 'path_approval_required'
    team([user], grants)
    assert call(merge, pins, 409)['error'] == 'path_approval_required'
    call(endpoint, signature(), 409, token=signer)
    sign()
    role('none')
    denied(signer)
    role('team_only')
    denied(signer)
    team([user], grants)
    assert call(merge, pins, 409)['error'] == 'path_approval_required'

    # Change one pin at a time. Each old POST must fail and each new GET
    # must show a pending rule before the next signature is accepted.
    sign()
    head = commit('topic', head, 'src/lib.txt', 'second\n')
    call(endpoint, signature(), 409, token=signer)
    pins['source_oid'] = head
    sign()
    target = commit('release', base, 'notes.txt', 'release\n')
    call(endpoint, signature(), 409, token=signer)
    pins['target_oid'] = target
    sign()
    edit = dict(action='edit', expected_revision=pins['expected_revision'], title='Revised library', body='')
    revised = call(pr, edit, method='PATCH')
    call(endpoint, signature(), 409, token=signer)
    pins['expected_revision'] = revised['edit_revision']
    sign()
    mixed = call(policy, dict(saved, rules=rule+'\nsrc/ @admin'), method='PUT')
    call(endpoint, signature(), 409, token=signer)
    saved = mixed
    sign()
    personal = dict(pattern='src/', username='admin', platform=True, approved=False)
    assert call(pr+'/diff')['path_approvals']['items'] == [personal, signed]
    assert 'human approval' in call(merge, pins, 409)['error']
    call(reviews, dict(pins, decision='approve'), 201)
    assert call(pr+'/diff')['path_approvals']['items'] == [dict(personal, approved=True), signed]
    call(merge, pins, 403, token=signer)
    assert call(merge, pins)['state'] == 'merged'
    denied(signer)
    print('Team approvals: scoped diff, role and grant revocation, both tips, edit, policy and separate human review OK')


def check_default_branch(call, directory, admin, alice, repo, original, oid):
    rid = repo['id']
    bare = directory / 'repos/admin' / (repo['name']+'.git')
    endpoint = f'repositories/{rid}/default-branch'
    url = endpoint+'?target=topic'
    head = bare/'HEAD'
    marker = bare/'jewel-default-pending'

    def git(*args):
        return subprocess.check_output(['git', '-C', bare, *args], timeout=10).strip().decode()

    def change(pin, status=200):
        return call(endpoint, pin, status, method='PUT')

    initial = call(url)
    assert initial == dict(repository_id=rid, previous=original, previous_oid=oid, target='topic',
                           target_oid=oid, revision=initial['revision'])
    assert re.fullmatch('[0-9a-f]{64}', initial['revision'])
    for token in [fixture['STATIC'], alice]:
        call(url, status=403, token=token)
        call(endpoint, initial, 403, method='PUT', token=token)
    for target in ('HEAD', 'agent', 'agent/run', '-unsafe', 'bad..name', original):
        call(endpoint+'?target='+target, status=400)
        change(dict(initial, target=target), 400)
    api(endpoint, dict(initial, extra='unexpected'), admin, 422, method='PUT')
    api(endpoint, dict(initial, extra='x'*4096), admin, 413, method='PUT')
    for key in ['repository_id', 'previous_oid', 'target_oid', 'revision']:
        change(dict(initial, **{key: 'f'*40}), 409)
    git('symbolic-ref', 'refs/heads/alias', 'refs/heads/topic')
    call(endpoint+'?target=alias', status=409)
    change(dict(initial, target='alias'), 409)
    git('symbolic-ref', '--delete', 'refs/heads/alias')
    git('pack-refs', '--all')
    with closing(sqlite3.connect(directory/'jewel.db')) as db:
        def clean(expected):
            assert git('symbolic-ref', 'HEAD') == 'refs/heads/'+expected
            assert db.execute('SELECT default_branch FROM repositories WHERE id=?', (rid,)).fetchone() == (expected,)
            assert not marker.exists() and not db.execute('SELECT 1 FROM default_branch_intents').fetchall()

        db.executescript('''CREATE TRIGGER deny_default AFTER INSERT ON default_branch_intents BEGIN
            UPDATE auth_accounts SET must_change_password=1 WHERE user_id=NEW.actor; END;''')
        change(initial, 403)
        clean(original)
        db.executescript('''DROP TRIGGER deny_default;
            UPDATE auth_accounts SET must_change_password=0 WHERE user_id=(SELECT id FROM users WHERE username='admin');
            CREATE TABLE fail_default(id TEXT REFERENCES repositories(id) DEFERRABLE INITIALLY DEFERRED);
            CREATE TRIGGER fail_branch AFTER UPDATE OF default_branch ON repositories BEGIN
            INSERT INTO fail_default VALUES('missing'); END;''')
        change(initial, 500)
        clean(original)
        db.executescript('DROP TRIGGER fail_branch; DROP TABLE fail_default;')
        assert not db.execute("SELECT 1 FROM audit_log WHERE event->>'$.event'='repository.default_branch'").fetchall()
        receipt = change(initial)
        assert receipt['change'] == initial and receipt['revision'] != initial['revision']
        clean('topic')
        back = call(endpoint+'?target='+original)
        assert back['revision'] == receipt['revision']
        assert db.execute('SELECT target_branch FROM pull_requests WHERE repository_id=?', (rid,)).fetchall() == [(original,)]
        assert call('repositories/admin/'+repo['name']+'/tree')['ref'] == 'topic'
        assert change(back)['revision'] != initial['revision']
        change(initial, 409)  # returning to the same branch and tips must not revive the preview
        clean(original)
        # Interrupt on both sides of COMMIT, using the actual hard-link witnesses.
        for committed in [False, True]:
            pin = call(url)
            nonce = secrets.token_hex(32)
            db.execute('INSERT INTO default_branch_intents VALUES(?,?,?,?,?,?,?,?,?,?,?)',
                       (rid, nonce, 'admin', repo['name'], original, 'topic', oid, oid, pin['revision'], 'fixture', committed))
            marker.mkdir()
            os.link(head, marker/(nonce+'.old'))
            new = marker/(nonce+'.new')
            new.write_bytes(b'ref: refs/heads/topic\n')
            sibling = marker/(nonce+'.next')
            os.link(new, sibling)
            sibling.replace(head)
            if committed:
                db.execute("UPDATE repositories SET default_branch='topic' WHERE id=?", (rid,))
            db.commit()
            call(url, status=409)
            if not committed:
                # Unknown evidence must isolate just this repository, without
                # abandoning the journal or removing the witness on restart.
                stray = marker/'unexpected'
                stray.write_bytes(b'preserve')
                Forge.restart()
                api('repositories/admin/'+repo['name']+'/tree', token=admin, status=404)
                assert stray.read_bytes() == b'preserve' and head.samefile(new)
                assert db.execute('SELECT nonce FROM default_branch_intents').fetchall() == [(nonce,)]
                stray.unlink()
            Forge.restart()
            clean('topic' if committed else original)
        task = call('tasks', dict(owner='admin', repository=repo['name'], title='branch fence'), 201)
        run = call(f"tasks/{task['id']}/runs", {}, 201)
        pin = call(endpoint+'?target='+original)
        assert change(pin, 409)['error'] == 'default_branch_busy'
        db.execute("UPDATE runs SET state='Cancelled' WHERE id=?", (run['id'],))
        db.execute("""INSERT INTO workflow_schedules(id,run_id,actor,repository_id,branch,path,cron,digest,revision,due)
            SELECT 'branch-fence',?,id,?,'topic','check','* * * * *','pin',?,unixepoch()+3600 FROM users WHERE username='admin'""",
                   (run['id'], rid, oid))
        db.commit()
        assert change(pin, 409)['error'] == 'default_branch_workflows'
        db.execute("DELETE FROM workflow_schedules WHERE id='branch-fence'")
        db.commit()
        jobs = 'runs/'+run['id']+'/jobs'
        direct = dict(workflow='''jobs:
  implicit:
    steps: [{uses: actions/checkout@v4}, {run: echo default}]
  explicit:
    steps: [{uses: actions/checkout@v4, with: {ref: topic}}, {run: echo topic}]
''', labels=['offline-fixture'])
        rows = call(jobs, direct, 201)['items']
        assert change(pin, 409)['error'] == 'default_branch_busy'
        paths = {row['job_key']: 'jobs/'+row['id'] for row in rows}
        stopped = {row['job_key']: call(paths[row['job_key']]+'/cancel', dict(expected_version=row['state_version']))
                   for row in rows}
        group = paths['implicit']+'/retry-group'
        expected = call(group)['expected']
        assert len(expected) == 2
        db.execute('INSERT INTO default_branch_intents VALUES(?,?,?,?,?,?,?,?,?,?,?)',
                   (rid, secrets.token_hex(32), 'admin', repo['name'], 'topic', original, oid, oid, pin['revision'], 'fixture', 0))
        db.commit()
        call(jobs, dict(workflow='jobs:\n  fenced:\n    steps: [{run: echo fenced}]'), 409)
        call(group, dict(expected=expected), 409)
        retry = dict(expected_version=stopped['explicit']['state_version'])
        call(paths['explicit']+'/retry', retry, 409)
        db.execute('DELETE FROM default_branch_intents WHERE repository_id=?', (rid,))
        db.commit()
        change(pin)
        clean(original)
        call(group, status=409)
        change(call(url))
        call(group, dict(expected=expected), 409)
        call(paths['implicit']+'/retry', dict(expected_version=stopped['implicit']['state_version'], force=True), 409)
        assert call(paths['explicit']+'/retry', retry)['state'] == 'queued'
        assert call(paths['implicit']) == stopped['implicit']
    print('Default branch: packed refs, permissions, CAS, ABA, audit, deferred COMMIT, recovery, isolation and retry fences OK')


def check_rename(call, spec, admin, alice, password, extra_secrets):
    old, new = 'rename-source', 'rename-result'
    before, after = (f'repositories/admin/{name}/' for name in (old, new))
    endpoint = before + 'rename'
    draft = dict(owner='admin', name=old, default_branch='next/start')
    repo = call('repositories', draft, 201)['repository']
    other = call('repositories', dict(draft, name='rename-taken'), 201)['repository']
    rid = repo['id']
    pin = dict(repository_id=rid, new_name=new)
    op = spec['paths']['/api/v1/repositories/{owner}/{repo}/rename']['post']
    assert op['requestBody']['required']
    schema = Draft202012Validator(spec).evolve(schema=op['requestBody']['content']['application/json']['schema'])
    assert schema.is_valid(pin)
    assert op['responses']['200']['content']['application/json']['schema']['$ref'] == '#/components/schemas/RepositoryRecord'

    change = dict(branch=draft['default_branch'], initialize=True, expected_head='', message='Before rename',
                  changes=[dict(path='proof.txt', content='preserved\n', create_only=True)])
    oid = call(before + 'commit', change, 201)['commit_id']
    issue = 'issues/' + call(before + 'issues', dict(title='Before rename'), 201)['id']
    note = call(issue + '/comments', dict(body='Keep this discussion'), 201)
    history = call(issue)
    assert history['repository_id'] == rid and history['comment_count'] == 1

    # Even a delegated repository admin cannot rename. Keep the same scoped
    # read credential across the move to exercise Git authorization by ID.
    members = f'repositories/{rid}/members'
    grant = dict(username='alice', role='admin', expected_revision=call(members)['revision'])
    roster = call(members, grant)['items']
    visible, = [r for r in call('repositories', token=alice)['items'] if r['id'] == rid]
    assert visible['can_manage_members'] and not visible['project_access']
    receipt = call('git-tokens', dict(title='rename', repository_id=rid, writable=False, days=1), 201, token=alice)
    reader = receipt['token']
    extra_secrets.append(reader)
    base = api.__globals__['base']

    def git(*args, denied=False):
        env = dict(os.environ, GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.extraHeader',
                   GIT_CONFIG_VALUE_0='Authorization: Bearer ' + reader)
        proc = subprocess.run(['git', '-c', 'credential.helper=', '-c', 'http.followRedirects=false', *args],
                              cwd=client, env=env, capture_output=True, timeout=30)
        assert bool(proc.returncode) == denied, (args, proc.returncode)
        return proc.stdout

    def conflict(path, body):
        assert call(path, body, 409)['code'] == 'repository_rename_conflict'

    revoked = call('auth/login', dict(username='admin', password=password), token=None)['token']
    extra_secrets.append(revoked)
    call('auth/logout', method='POST', token=revoked, status=204)
    for token, status in [(None, 401), (revoked, 401), (reader, 401), (alice, 403), (fixture['STATIC'], 403)]:
        call(endpoint, pin, status, token=token)
    # The same destination in another namespace is neither a collision nor
    # permission for that namespace's owner to rename their own repository.
    sibling = call('repositories', dict(owner='alice', name=new), 201, token=alice)['repository']
    call(f'repositories/alice/{new}/rename', dict(repository_id=sibling['id'], new_name=old), 403, token=alice)
    for bad in [dict(pin, owner='alice'), dict(repository_id=rid), dict(new_name=new),
                dict(pin, repository_id=1), dict(pin, new_name=None), [rid, new]]:
        assert not schema.is_valid(bad)
        api(endpoint, bad, admin, 422)
    for name in ['', '.', '..', 'bad..name', 'a/b', 'a\\b', 'a b', 'x'*101, old, old.upper(), 'bad.git', 'bad.GiT']:
        api(endpoint, dict(pin, new_name=name), admin, 400)
    stale = dict(pin, repository_id=other['id'])
    conflict(endpoint, stale)
    for name in (other['name'], other['name'].upper()):
        conflict(endpoint, dict(pin, new_name=name))
    # A padded, otherwise valid stale request distinguishes the exact limit
    # from both JSON extraction errors and semantic name length validation.
    server = urlsplit(base)
    headers = {'Authorization': 'Bearer ' + admin, 'Content-Type': 'application/json'}
    for size, status in [(4096, 409), (4097, 413)]:
        with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as http:
            http.request('POST', '/api/v1/' + endpoint, json.dumps(stale).encode().ljust(size), headers)
            with http.getresponse() as response:
                assert response.status == status and json.load(response)['details'] == dict(http_status=status)

    original, renamed = (base + '/git/admin/' + name + '.git' for name in (old, new))
    with tempfile.TemporaryDirectory() as client:
        assert git('ls-remote', original, 'HEAD').split() == [oid.encode(), b'HEAD']
        call(after + 'tree', status=404)
        result = call(endpoint, pin)
        assert result.keys() == {'id', 'owner', 'name', 'default_branch', 'visibility', 'created_at'}
        assert result == dict(repo, name=new)
        call(before + 'tree', status=404)
        assert call(after + 'commits', token=alice)['head'] == oid
        git('ls-remote', original, denied=True)
        git('clone', '-q', '--bare', '--template=', renamed, 'copy.git')
        assert git('-C', 'copy.git', 'symbolic-ref', 'HEAD').strip() == b'refs/heads/next/start'
        assert git('-C', 'copy.git', 'rev-parse', 'HEAD').strip() == oid.encode()
        assert git('-C', 'copy.git', 'show', 'HEAD:proof.txt') == b'preserved\n'

    Forge.restart()
    for name in (old, old.upper()):
        call('repositories', dict(draft, name=name), 400)
        conflict(after + 'rename', dict(pin, new_name=name))
    conflict(f"repositories/admin/{other['name']}/rename", dict(stale, new_name=old))
    assert call(f'repositories/alice/{new}/tree', token=alice)['empty_repository']
    call('repositories', dict(owner='alice', name=old), 201, token=alice)
    call(before + 'tree', status=404)
    assert call(after + 'blob?path=proof.txt', token=alice)['content'] == 'preserved\n'
    assert call(f"repositories/admin/{other['name']}/tree")['empty_repository']
    # Automation bypasses user-level Git grants. Reject both old URL forms
    # at the repository boundary itself, including redirects to the new URL.
    for url in (original, original.removesuffix('.git')):
        with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as http:
            http.request('GET', urlsplit(url).path + '/info/refs?service=git-upload-pack',
                         headers={'Authorization': 'Bearer ' + fixture['STATIC']})
            with http.getresponse() as response:
                assert response.status == 404
    assert call(issue) == dict(history, repository_name=new)
    assert call(after + 'issues')['items'] == [dict(history, repository_name=new)]
    assert call(issue + '/comments')['items'] == [note]
    call(after + 'issues', token=alice, status=403)
    assert call(members, token=alice)['items'] == roster
    assert [r for r in call('repositories', token=alice)['items'] if r['id'] == rid] == [dict(visible, name=new)]
    assert dict(receipt['item'], name=new) in call('git-tokens', token=alice)['items']
    call('git-tokens/' + receipt['item']['id'] + '/revoke', method='POST', status=204, token=alice)
    event, = call('admin/audit/search', dict(q='repository.renamed'))['items']
    assert event['event'] == 'repository.renamed' and event['resource_id'] == rid
    assert event['actor'] == call('auth/me')['identity']['user']['id']
    print('Repository rename: original admin, strict JSON, conflicts, Git clone, grants, issues, audit and restart OK')


def check_repository_trash(call, spec, admin, alice, password, extra_secrets, org):
    root = 'admin/repository-trash'
    draft = dict(owner='admin', name='trash-code', default_branch='next/start', visibility='internal')
    rid = call('repositories', draft, 201)['repository']['id']
    detail = root + '/' + rid
    trash, restore = detail + '/trash', detail + '/restore'
    code, members = 'repositories/admin/trash-code/', f'repositories/{rid}/members'
    change = dict(branch=draft['default_branch'], initialize=True, expected_head='', message='Keep this commit',
                  changes=[dict(path='proof.txt', content='preserved\n', create_only=True)])
    oid = call(code + 'commit', change, 201)['commit_id']
    grant = dict(username='alice', role='admin', expected_revision=call(members)['revision'])
    roster = call(members, grant)
    neighbor = call('repositories', dict(owner='admin', name='trash-neighbor'), 201)['repository']
    personal = dict(title='trash', repository_id=rid, writable=True, days=1)
    agents = 'admin/agent-git-tokens'
    bot = dict(username='trash-bot', scope='docs', repository_id=rid, days=1)
    writer = call('git-tokens', personal, 201, token=alice)
    agent = call(agents, bot, 201)
    control = call('git-tokens', dict(personal, repository_id=neighbor['id']), 201)
    extra_secrets.extend([writer['token'], agent['token'], control['token']])
    static = fixture['STATIC']
    server = urlsplit(api.__globals__['base'])

    def pin(entry):
        return {key: entry[key] for key in ('owner', 'name', 'revision')}

    def conflict(path, body):
        assert call(path, body, 409)['code'] == 'repository_trash_conflict'

    def request(path, token, statuses, body=None):
        headers = {'Authorization': 'Bearer ' + token}
        if isinstance(body, dict):
            body = json.dumps(body).encode()
        if body is not None:
            headers['Content-Type'] = 'application/json'
        with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as http:
            http.request('GET' if body is None else 'POST', path, body, headers)
            with http.getresponse() as response:
                assert response.status in statuses, (path, response.status, statuses)
                return response.status, response.read()

    def refs(token, statuses, suffix='.git', service='git-upload-pack'):
        return request(f'/git/admin/trash-code{suffix}/info/refs?service={service}', token, statuses)[1]

    def race(path, form):
        with ThreadPoolExecutor(2) as pool:
            attempts = [pool.submit(request, '/api/v1/' + path, admin, (200, 409), form) for _ in range(2)]
            winner, loser = sorted(attempt.result() for attempt in attempts)
        assert (winner[0], loser[0]) == (200, 409)
        assert json.loads(loser[1])['code'] == 'repository_trash_conflict'
        return json.loads(winner[1])

    def revoked_credentials():
        assert writer['item']['id'] not in {r['id'] for r in call('git-tokens', token=alice)['items']}
        assert agent['item']['id'] not in {r['id'] for r in call(agents)['items']}
        assert control['item'] in call('git-tokens')['items']
        for token in (writer['token'], agent['token']):
            refs(token, (401, 403, 404))

    def visible(token):
        rows = [r for r in call('repositories', token=token)['items'] if r['id'] == rid]
        assert rows == [r for r in call('bootstrap', token=token)['repositories'] if r['id'] == rid]
        return rows

    revisions = set()

    def state(entry, deleted):
        assert entry == dict(repository_id=rid, owner=draft['owner'], name=draft['name'],
                             revision=entry['revision'], deleted_at=entry['deleted_at'])
        assert isinstance(entry['revision'], str) and entry['revision'] and entry['revision'] not in revisions
        revisions.add(entry['revision'])
        if deleted:
            assert isinstance(entry['deleted_at'], str) and entry['deleted_at']
        else:
            assert entry['deleted_at'] is None
        assert call(detail) == entry and call(root) == dict(items=[entry] if deleted else [])
        conflict(trash if deleted else restore, pin(entry))
        return pin(entry)

    def guard(action, form):
        path = detail + '/' + action
        op = spec['paths']['/api/v1/admin/repository-trash/{id}/' + action]['post']
        assert op['requestBody']['required']
        schema = Draft202012Validator(spec).evolve(schema=op['requestBody']['content']['application/json']['schema'])
        missing = [{k: v for k, v in form.items() if k != field} for field in form]
        for bad in [dict(form, repository_id=rid), dict(form, revision=0), list(form.values()), *missing]:
            assert not schema.is_valid(bad)
            api(path, bad, admin, 422)
        for field, value in [('owner', 'alice'), ('name', neighbor['name'])]:
            conflict(path, dict(form, **{field: value}))
        stale = json.dumps(dict(form, name=neighbor['name'])).encode()
        for size, status in [(4096, 409), (4097, 413)]:
            _, error = request('/api/v1/' + path, admin, (status,), stale.ljust(size))
            assert json.loads(error)['details'] == dict(http_status=status)

        # Revoke the initiating admin after the server starts reading the body.
        # The other, still-live session of the same user cannot authorize it.
        revoked = call('auth/login', dict(username='admin', password=password), token=None)['token']
        extra_secrets.append(revoked)
        body = json.dumps(form).encode()
        with socket.create_connection((server.hostname, server.port), timeout=10) as sock, sock.makefile('rb') as stream:
            sock.sendall((f'POST /api/v1/{path} HTTP/1.1\r\nHost: {server.netloc}\r\n'
                          f'Authorization: Bearer {revoked}\r\nContent-Length: {len(body)}\r\n'
                          'Content-Type: application/json\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n').encode())
            assert stream.readline().startswith(b'HTTP/1.1 100 ')
            while stream.readline().strip():
                pass
            call('auth/logout', method='POST', token=revoked, status=204)
            sock.sendall(body)
            assert stream.readline().startswith(b'HTTP/1.1 403 ')
        for token, status in [(None, 401), (revoked, 401), (writer['token'], 401), (agent['token'], 401),
                              (alice, 403), (static, 403)]:
            call(root, status=status, token=token)
            call(detail, status=status, token=token)
            call(path, form, status, token=token)
        assert pin(call(detail)) == form

    owned = call('repositories', dict(owner='alice', name='trash-code'), 201, token=alice)['repository']
    own = root + '/' + owned['id']
    call(own + '/trash', pin(call(own)), 403, token=alice)
    original = state(call(detail), False)
    guard('trash', original)
    before = [visible(token) for token in (admin, alice, static)]
    assert all(len(rows) == 1 for rows in before) and before[1][0]['can_manage_members']
    for token in (writer['token'], agent['token'], static):
        assert oid.encode() in refs(token, (200,))
    removed = call(trash, original)
    deleted = state(removed, True)
    conflict(trash, original)
    guard('restore', deleted)
    for token in (admin, alice, static):
        assert visible(token) == []
        for route in ('tree', 'blob?path=proof.txt'):
            request('/api/v1/' + code + route, token, (403, 404))
    request('/api/v1/' + members, admin, (403, 404))
    request(f'/api/v1/repositories/{rid}/visibility', admin, (403, 404, 409),
            dict(visibility='public', expected_revision=roster['revision']))
    request('/api/v1/' + code + 'branches', admin, (403, 404, 409), dict(name='hidden'))
    request('/api/v1/git-tokens', alice, (403, 404, 409), dict(personal, title='hidden'))
    for suffix in ('.git', ''):
        for service in ('git-upload-pack', 'git-receive-pack'):
            refs(static, (403, 404), suffix, service)
    for owner in ('ADMIN', 'admin.'):
        request(f'/git/{owner}/trash-code.git/info/refs?service=git-upload-pack', static, (403, 404))
    revoked_credentials()

    Forge.restart()
    assert call(root) == dict(items=[removed]) and call(detail) == removed
    assert visible(admin) == visible(alice) == []
    assert call('repositories/alice/trash-code/tree', token=alice)['empty_repository']
    for name in (draft['name'], draft['name'].upper()):
        request('/api/v1/repositories', admin, (400, 409), dict(draft, name=name))
        call('repositories/admin/trash-neighbor/rename', dict(repository_id=neighbor['id'], new_name=name), 409)
    refs(static, (403, 404))
    restored = state(call(restore, deleted), False)
    assert oid.encode() in refs(static, (200,))
    revoked_credentials()
    conflict(restore, deleted)
    # Run a second cycle to reject stale forms in both directions even when
    # owner, name, state and the entire Git history match the first cycle.
    conflict(trash, original)
    again = state(race(trash, restored), True)
    conflict(restore, deleted)
    final = race(restore, again)
    state(final, False)
    Forge.restart()
    assert call(detail) == final and call(root) == dict(items=[])
    assert [visible(token) for token in (admin, alice, static)] == before
    current = call(members, token=alice)
    assert current['items'] == roster['items'] and current['visibility'] == draft['visibility']
    assert call(code + 'commits', token=alice)['head'] == oid
    assert call(code + 'blob?path=proof.txt', token=alice)['content'] == 'preserved\n'
    revoked_credentials()
    fresh = call('git-tokens', personal, 201, token=alice)
    extra_secrets.append(fresh['token'])
    assert oid.encode() in refs(fresh['token'], (200,))
    for token, receipt in [(alice, fresh), (admin, control)]:
        call('git-tokens/' + receipt['item']['id'] + '/revoke', method='POST', status=204, token=token)

    # Use isolated repositories so no other association can mask a missing fence.
    for kind in ('task', 'issue', 'pull', 'webhook', 'team'):
        owner = 'team' if kind == 'team' else 'admin'
        name = 'trash-' + kind
        linked = call('repositories', dict(owner=owner, name=name), 201)['repository']['id']
        path = f'repositories/{owner}/{name}/'
        project = dict(owner=owner, repository=name, title='Block deletion')
        if kind == 'task':
            call('tasks', project, 201)
        elif kind == 'issue':
            call(path + 'issues', dict(title=project['title']), 201)
        elif kind == 'pull':
            call(path + 'commit', dict(change, branch='main'), 201)
            call(path + 'branches', dict(name='topic'), 201)
            call('pull-requests', dict(project, source_branch='topic'), 201)
        elif kind == 'webhook':
            hook = call(f'repositories/{linked}/webhooks', dict(url='https://hooks.invalid/trash', events=['push']), 201)
            extra_secrets.append(hook['secret'])
        else:
            teams = f'admin/organizations/{org}/teams'
            user = call('auth/me', token=alice)['identity']['user']['id']
            call(teams, dict(expected_revision=call(teams)['revision'], team_id=None, name='keepers', user_ids=[user],
                             grants=[dict(repository_id=linked, role='read')]), method='PUT')
        endpoint = root + '/' + linked
        active = call(endpoint)
        conflict(endpoint + '/trash', pin(active))
        assert call(endpoint) == active and active['deleted_at'] is None
    assert call(root) == dict(items=[])
    actor = call('auth/me')['identity']['user']['id']
    for event in ('repository.trashed', 'repository.restored'):
        rows = call('admin/audit/search', dict(q=event))['items']
        assert [(r['event'], r['actor'], r['resource_id']) for r in rows] == [(event, actor, rid)] * 2
    print('Repository trash: original session, strict forms, association fences, ABA, Git revocation, restart and audit OK')


def check_registries(call, spec, admin, alice, password, extra_secrets, directory):
    path = 'admin/registries'
    route = '/api/v1/' + path
    server = urlsplit(api.__globals__['base'])
    repository = 'ghcr.io/acme/site'
    op = spec['paths'][route]['post']
    assert op['requestBody']['required']
    schema = Draft202012Validator(spec).evolve(schema=op['requestBody']['content']['application/json']['schema'])
    markers = []
    variants = spec['components']['schemas']['RegistryChange']['oneOf']
    inputs, = [item['properties'] for item in variants if 'username' in item['properties']]
    assert all(inputs[key]['writeOnly'] for key in ('username', 'secret'))

    def credentials(maximum=False):
        user, secret = secrets.token_hex(16), secrets.token_hex(24)
        username, value = user + '!~', secret + ':!~'
        if maximum:
            username, value = username.ljust(128, 'U'), value.ljust(4096, 'S')
        markers.extend([user, secret, b64encode(f'{username}:{value}'.encode()).decode()[:64]])
        return dict(username=username, secret=value)

    first, second = credentials(), credentials(maximum=True)
    extra_secrets.extend(markers)

    def redacted(value):
        data = value if isinstance(value, bytes) else json.dumps(value).encode()
        assert not any(marker.encode() in data for marker in markers), 'registry credential leaked'
        return value

    def storage():
        # Check the live WAL before a restart can checkpoint and discard it.
        for name in ('jewel.db', 'jewel.db-wal', 'server.log'):
            redacted((directory / name).read_bytes())

    def request(body=None, status=200, token=admin):
        result = redacted(call(path, body, status, token=token))
        if status == 409:
            assert result['code'] == 'registry_changed'
        return result

    started = datetime.now(timezone.utc).replace(microsecond=0)
    digest = re.compile('[0-9a-f]{64}')
    current = request()
    assert current == dict(revision=current['revision'], last_operation=None, items=[])
    assert digest.fullmatch(current['revision'])
    revisions, versions = {current['revision']}, set()

    def form(name=repository, auth=None):
        body = dict(action='remove' if auth is None else 'save', repository=name,
                    expected_revision=current['revision'], operation_id=str(uuid4()))
        return {**body, **(auth or {})}

    def commit(body, receipt=None):
        nonlocal current
        result = request(body) if receipt is None else receipt
        assert result.keys() == {'revision', 'last_operation', 'items'}
        assert digest.fullmatch(result['revision']) and result['revision'] not in revisions
        revisions.add(result['revision'])
        assert result['last_operation'] == body['operation_id']
        rows = {row['repository']: row for row in current['items']}
        name = body['repository']
        if body['action'] == 'remove':
            del rows[name]
        else:
            row, = [item for item in result['items'] if item['repository'] == name]
            assert row.keys() == {'repository', 'updated_at', 'version'}
            assert digest.fullmatch(row['version']) and (name, row['version']) not in versions
            versions.add((name, row['version']))
            stamp = datetime.strptime(row['updated_at'], '%Y-%m-%d %H:%M:%S')
            assert stamp.isoformat(' ') == row['updated_at']
            assert started <= stamp.replace(tzinfo=timezone.utc) <= datetime.now(timezone.utc)
            rows[name] = row
        assert result['items'] == [rows[key] for key in sorted(rows)]
        assert request() == result
        current = result

    def guard(body):
        other = call('auth/login', dict(username='admin', password=password), token=None)['token']
        extra_secrets.append(other)
        revision = request(token=other)['revision']
        assert digest.fullmatch(revision) and revision != current['revision']
        request(body, 409, other)
        own = dict(body, expected_revision=revision, operation_id=str(uuid4()))
        request(own, 409)
        if current['last_operation']:
            request(dict(own, operation_id=current['last_operation']), 409, other)
        # Hold a valid form after authentication. The original admin is still
        # logged in, but cannot stand in for the session that sent the headers.
        data = json.dumps(dict(own, operation_id=str(uuid4()))).encode()
        with socket.create_connection((server.hostname, server.port), timeout=10) as sock, sock.makefile('rb') as stream:
            sock.sendall((f'POST {route} HTTP/1.1\r\nHost: {server.netloc}\r\n'
                          f'Authorization: Bearer {other}\r\nContent-Length: {len(data)}\r\n'
                          'Content-Type: application/json\r\nExpect: 100-continue\r\nConnection: close\r\n\r\n').encode())
            assert stream.readline().startswith(b'HTTP/1.1 100 ')
            while stream.readline().strip():
                pass
            call('auth/logout', method='POST', token=other, status=204)
            sock.sendall(data)
            assert stream.readline().startswith(b'HTTP/1.1 403 ')
            redacted(stream.read())
        for token, status in [(None, 401), (other, 401), (alice, 403), (fixture['STATIC'], 403)]:
            request(status=status, token=token)
            request(body, status, token)
        assert request() == current

    guard(form(auth=first))
    save, remove = form(auth=first), form()
    for valid in (save, remove):
        assert schema.is_valid(valid)
        missing = [{k: v for k, v in valid.items() if k != field} for field in valid]
        wrong = [dict(valid, **{field: None}) for field in valid]
        for bad in [dict(valid, unexpected=True), list(valid.values()), *missing, *wrong]:
            assert not schema.is_valid(bad)
            redacted(api(path, bad, admin, 422))
    assert not schema.is_valid(dict(save, action='rotate'))
    for bad in [dict(remove, username=first['username']), dict(remove, secret=first['secret']), dict(remove, **first)]:
        assert not schema.is_valid(bad)
        redacted(api(path, bad, admin, 422))

    prefix = 'pull-1.example.org/a.b_c-d/0/'
    longest = prefix.ljust(255, 'z')
    for name in ['', 'localhost/a/b', '127.0.0.1/a/b', '[::1]/a/b', 'ghcr.io:443/a/b', 'a..b/c/d',
                 '-a.io/a/b', 'a-.io/a/b', 'a_b.io/a/b', 'a'*64 + '.io/a/b', 'ghcr.io./a/b',
                 'GHCR.io/a/b', 'ghcr.io/Acme/site', '界.io/a/b', 'ghcr.io/a/界', 'https://' + repository,
                 'user@' + repository, 'ghcr.io', 'ghcr.io/acme', 'ghcr.io//site', 'ghcr.io/a/../site',
                 'ghcr.io/_a/b', 'ghcr.io/a-/b', 'ghcr.io/a/b..c', 'ghcr.io/a/b__c', 'ghcr.io/a/b--c',
                 'ghcr.io/a/b._c', 'ghcr.io/a/b%2fc', 'ghcr.io/a/b\\c', ' ' + repository, repository + ' ',
                 repository + '/', repository + ':latest', repository + '@sha256:' + 'a'*64, longest + 'z']:
        redacted(api(path, form(name, first), admin, 400))
    for field in first:
        invalid = ['', ' leading', 'trailing ', 'a b', 'a\tb', 'a\nb', 'a\0b', 'a\x7fb', 'é', second[field] + 'x']
        if field == 'username':
            invalid.append('name:password')
        for value in invalid:
            redacted(api(path, form(auth={**first, field: value}), admin, 400))
    op_id = 'abcdef01-2345-4678-89ab-cdef01234567'
    for field, invalid in [('operation_id', ['', op_id.upper(), op_id.replace('-', ''), '{' + op_id + '}',
                                            op_id.replace('-4', '-1'), op_id.replace('-8', '-7')]),
                           ('expected_revision', ['', 'a'*63, 'a'*65, 'A'*64, 'g'*64]),
                           ('repository', [repository + ':tag', repository + '/'])]:
        for value in invalid:
            for auth in (first, None):
                redacted(api(path, dict(form(auth=auth), **{field: value}), admin, 400))
    request(form(), 404)
    assert request() == current

    save, stale = form(auth=first), form(auth=second)
    commit(save)
    storage()
    guard(form(auth=second))
    guard(form())
    request(save, 409)
    request(dict(form(auth=second), operation_id=save['operation_id']), 409)
    headers = {'Authorization': 'Bearer ' + admin, 'Content-Type': 'application/json'}
    encoded = json.dumps(stale).encode()
    for payload, status in [(encoded[:-1], 400), (b'{"secret":"duplicate",' + encoded[1:], 422)]:
        with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as http:
            http.request('POST', route, payload, headers)
            with http.getresponse() as response:
                assert response.status == status
                redacted(response.read())
    for size, status in [(16384, 409), (16385, 413)]:
        with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as http:
            http.request('POST', route, json.dumps(stale).encode().ljust(size), headers)
            with http.getresponse() as response:
                assert response.status == status
                error = redacted(json.load(response))
                assert error['details'] == dict(http_status=status)
                if status == 409:
                    assert error['code'] == 'registry_changed'

    old_remove = form()
    commit(form(auth=second))
    request(old_remove, 409)
    storage()
    Forge.restart()
    assert request() == current
    request(dict(form(), operation_id=save['operation_id']), 409)
    removed = form()
    commit(removed)
    # Empty -> populated -> empty, then recreate with the original credentials.
    request(dict(stale, operation_id=str(uuid4())), 409)
    request(form(), 404)
    commit(form(auth=first))
    request(dict(old_remove, operation_id=str(uuid4())), 409)
    request(dict(form(), operation_id=removed['operation_id']), 409)
    request(dict(form('ghcr.io/acme/other', second), operation_id=save['operation_id']), 409)
    assert request() == current

    # Different paths still contend for the same directory revision.
    barrier = threading.Barrier(2, timeout=10)

    def race(body):
        with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as http:
            barrier.wait()
            http.request('POST', route, json.dumps(body).encode(), headers)
            with http.getresponse() as response:
                return response.status, body, redacted(json.load(response))

    contenders = [form(repository + suffix, second) for suffix in ('-web', '/web')]
    with ThreadPoolExecutor(2) as pool:
        winner, loser = sorted(pool.map(race, contenders), key=lambda result: result[0])
    assert (winner[0], loser[0]) == (200, 409) and loser[2]['code'] == 'registry_changed'
    commit(winner[1], winner[2])
    actor = call('auth/me')['identity']['user']['id']
    for event, count in [('registry.created', 3), ('registry.rotated', 1), ('registry.removed', 1)]:
        audit = redacted(call('admin/audit/search', dict(q=event)))
        assert [(item['event'], item['actor']) for item in audit['items']] == [(event, actor)] * count

    commit(form(longest, dict(username='!', secret=':')))
    for index in reversed(range(32 - len(current['items']))):
        commit(form(f'ghcr.io/acme/app-{index:02}', first))
    assert len(current['items']) == 32
    request(form('ghcr.io/acme/overflow', first), 409)
    assert request() == current
    commit(form(auth=second))
    commit(form())
    commit(form('ghcr.io/acme/overflow', first))
    storage()
    Forge.restart()
    assert request() == current
    print('Registry credentials: session fencing, strict forms, CAS, replay, ABA, capacity, audit, redaction and restart OK')


def check_registry_pulls(call, directory, admin, alice, extra):
    from registry_fixture import registry_peer

    path = 'admin/registry-pulls'
    empty = dict(targets=[], items=[])
    assert call(path) == empty

    def pending(count):
        with urlopen(api.__globals__['base'] + '/metrics', timeout=5) as response:
            assert f'jewel_registry_pulls_pending {count}' in response.read().decode().splitlines()

    with registry_peer(directory, Forge, extra) as peer:
        target = dict(server_id=peer.server_id, repository=peer.repository)
        container = 'a' * 64
        history = f'servers/{peer.server_id}/containers/{container}/stats-history'
        for actor, status in [(None, 401), (alice, 403), (fixture['STATIC'], 403)]:
            call(history, token=actor, status=status)
        assert call(history) == dict(server_id=peer.server_id, container_id=container, items=[])
        call(history + '?limit=1', status=400)
        call(history.replace(container, container.upper()), status=400)
        call(history.replace(peer.server_id, 'missing'), status=404)
        assert peer.calls == []
        catalog = peer.save(api, admin)

        def form():
            item, = [i for i in catalog['items'] if i['repository'] == peer.repository]
            return dict(target, operation_id=str(uuid4()), version=item['version'], digest=peer.digest,
                        revision=catalog['revision'], confirm=True)

        assert call(path) == dict(targets=[dict(target, name=peer.name)], items=[])
        body = form()
        detail = path + '/' + body['operation_id']
        check = detail + '/check'
        for actor, status in [(None, 401), (alice, 403), (fixture['STATIC'], 403)]:
            for endpoint, data in [(path, None), (path, body), (detail, None), (check, {})]:
                call(endpoint, data, status, token=actor)
        call(detail, status=404)
        call(check, {}, 404)
        call(path, dict(body, server_id=str(uuid4())), 403)
        call(path, dict(body, version='c'*64), 409)
        for change in [dict(confirm=False), dict(digest='latest'), dict(digest=peer.digest.upper()),
                       dict(repository='docker.io/acme/site'), dict(operation_id='not-an-id')]:
            api(path, dict(body, **change), admin, 400)
        for endpoint, data in [(path, body), (check, {})]:
            api(endpoint, list(data.values()), admin, 422)
            api(endpoint, dict(data, secret='not-allowed'), admin, 422)
            api(endpoint, dict(data, padding='x'*4096), admin, 413)
        host = urlsplit(api.__globals__['base'])

        def raw(endpoint, payload, expected_status):
            with closing(HTTPConnection(host.hostname, host.port, timeout=5)) as http:
                http.request('POST', '/api/v1/' + endpoint, payload,
                             {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + admin})
                with http.getresponse() as response:
                    assert response.status == expected_status, (endpoint, response.status, expected_status)

        raw(path, b'{"confirm":true,' + json.dumps(body).encode()[1:], 422)
        for endpoint, payload, status in [(path, json.dumps(dict(body, confirm=False)).encode(), 400),
                                          (check, b'{}', 404)]:
            raw(endpoint, payload.ljust(4096), status)
            raw(endpoint, payload.ljust(4097), 413)

        def update(sql, *args):
            with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
                assert db.execute(sql, args).rowcount == 1

        fingerprint = 'UPDATE servers SET host_key_fingerprint=? WHERE id=?'
        update(fingerprint, 'SHA256:' + 'A'*43, peer.server_id)
        assert call(path) == empty
        call(path, body, 409)
        update(fingerprint, peer.host.fingerprint, peer.server_id)
        peer.mode = 'legacy'
        call(path, body, 502)
        peer.mode = 'duplicate_info'
        call(path, body, 502)
        peer.mode = 'verified'
        key_change = 'UPDATE server_keys SET ciphertext=? WHERE server_id=?'
        peer.before_info = lambda: update(key_change, Forge.seal_server_key(peer.server_id, peer.key), peer.server_id)
        call(path, body, 409)
        demote = "UPDATE users SET is_superadmin=? WHERE username='admin'"
        peer.before_info = lambda: update(demote, 0)
        try:
            call(path, body, 403)
        finally:
            peer.before_info = None
            update(demote, 1)
        with closing(sqlite3.connect(directory / 'jewel.db')) as db:
            db.executescript("""CREATE TRIGGER deny_admission BEFORE INSERT ON audit_log
                WHEN NEW.event->>'$.event'='registry.pull_admitted' BEGIN SELECT RAISE(ABORT,'no audit'); END;""")
            try:
                call(path, body, 500)
                call(detail, status=404)
                pending(0)
            finally:
                db.execute('DROP TRIGGER deny_admission')
        # Rotate the credential while the real SSH connection is open. A stale
        # form must not send the old OR the new value, even after node.info.
        peer.before_info = lambda: peer.save(api, admin)
        call(path, body, 409)
        peer.before_info = None
        assert not peer.calls and call(path)['items'] == []
        catalog = call('admin/registries')
        expected = []
        for mode in ('verified', 'failed', 'disconnect', 'mismatch', 'extra', 'duplicate'):
            peer.mode = mode
            body = form()
            operation = body['operation_id']
            detail = path + '/' + operation
            check = detail + '/check'
            result = call(path, body)
            expected.append(('registry.pull', operation))
            assert peer.calls == expected
            assert result == call(detail) and all(result[k] == body[k] for k in (
                'server_id', 'repository', 'digest', 'operation_id', 'version'))
            if mode in ('verified', 'failed'):
                assert result['state'] == mode
            else:
                assert result['state'] == 'pending' and result['image_id'] is None
                if mode == 'disconnect':
                    Forge.restart()
                    pending(1)
                    revoke = 'servers/' + peer.server_id + '/revoke'
                    assert call(revoke, dict(action='check'), 409)['code'] == 'revoke_pull'
                    assert call(detail) == result and result in call(path)['items']
                    call(path, form(), 409)
                    peer.mode = 'pending'
                    assert call(check, {}) == result
                    expected.append(('registry.status', operation))
                peer.mode = 'verified'
                result = call(check, {})
                expected.append(('registry.status', operation))
                assert result['state'] == 'verified'
            assert result['image_id'] == (None if mode == 'failed' else peer.image)
            assert call(check, {}) == call(detail) == result
            call(path, body, 409)
            assert peer.calls == expected
        assert len(call(path)['items']) == 6
        pending(0)
        assert api(revoke, dict(action='check'), admin)['pending'] is False
        events = call('admin/audit/search', dict(q=operation))['items']
        assert [e['event'] for e in events] == ['registry.pull_verified', 'registry.pull_admitted']
        assert not any(marker in json.dumps(call(path)) for marker in (peer.secret, peer.username))
        with closing(sqlite3.connect(directory / 'jewel.db')) as db:
            assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
    Forge.restart()
    assert not call(path)['targets'] and call(detail) == result
    call(path, form(), 403)
    print('Registry pulls: pinned SSH, legacy denial, rotated credentials, strict forms, replay, restart and status-only recovery OK')


def check_creation(directory, admin, alice, actor):
    database = directory / 'jewel.db'
    parent = directory / 'repos' / 'alice'
    draft = dict(owner='alice', name='publication', default_branch='next/start')
    target = parent / 'publication.git'
    with closing(sqlite3.connect(database)) as db:
        def clean():
            assert not target.exists() and not list(parent.glob('.jewel-create-*'))
            assert not db.execute('SELECT id FROM repository_creations').fetchall()
            assert not db.execute("SELECT id FROM repositories WHERE owner='alice' AND name='publication'").fetchall()
            assert not db.execute("SELECT id FROM audit_log WHERE event->>'$.name'='publication'").fetchall()

        # Revoke after the request and reservation checks, before the final writer transaction.
        for change, undo in [
            ("INSERT INTO organizations(id,name,slug) VALUES('shadow','Shadow','alice')",
             "DELETE FROM organizations WHERE id='shadow'"),
            ("UPDATE auth_accounts SET must_change_password=1 WHERE user_id=(SELECT id FROM users WHERE username='alice')",
             'UPDATE auth_accounts SET must_change_password=0 WHERE user_id=?'),
        ]:
            db.executescript(f'CREATE TRIGGER deny_creation AFTER INSERT ON repository_creations BEGIN {change}; END;')
            api('repositories', draft, alice, 403)
            clean()
            db.execute('DROP TRIGGER deny_creation')
            db.execute(undo, (actor,) if '?' in undo else ())
            db.commit()
        db.executescript('''CREATE TRIGGER demote_creation AFTER INSERT ON repository_creations BEGIN
            UPDATE users SET is_superadmin=0 WHERE username='admin'; END;''')
        api('repositories', draft, admin, 403)
        clean()
        db.executescript("DROP TRIGGER demote_creation; UPDATE users SET is_superadmin=1 WHERE username='admin';")
        db.executescript('''CREATE TRIGGER reject_repo_audit BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='repository.created' BEGIN SELECT RAISE(ABORT,'no audit'); END;''')
        api('repositories', draft, alice, 500)
        clean()
        db.executescript('''DROP TRIGGER reject_repo_audit;
            CREATE TABLE fail_commit(id TEXT REFERENCES repositories(id) DEFERRABLE INITIALLY DEFERRED);
            CREATE TRIGGER fail_publish AFTER INSERT ON repositories BEGIN INSERT INTO fail_commit VALUES('missing'); END;''')
        api('repositories', draft, alice, 500)
        clean()
        db.executescript('''DROP TRIGGER fail_publish; DROP TABLE fail_commit;
            CREATE TRIGGER revoke_creation AFTER INSERT ON repository_creations BEGIN
            DELETE FROM auth_sessions WHERE user_id=(SELECT id FROM users WHERE username='alice'); END;''')
        api('repositories', draft, alice, 403)
        clean()
        db.execute('DROP TRIGGER revoke_creation')
        db.commit()
        api('auth/me', token=alice, status=401)
        repo = api('repositories', draft, fixture['STATIC'], 201)['repository']
        api('repositories', draft, admin, 400)
        api('repositories', dict(draft, name='Publication'), admin, 400)
        event, = db.execute("SELECT event FROM audit_log WHERE event->>'$.repository_id'=?", (repo['id'],)).fetchall()
        assert json.loads(event[0]) == dict(draft, event='repository.created', actor='api-token',
                                            repository_id=repo['id'], visibility='private')
        assert not list(parent.glob('.jewel-create-*'))
        marker = 'jewel-import-id'
        original = (target / 'HEAD').read_bytes()
        assert original.rstrip() == b'ref: refs/heads/next/start' and not (target / marker).exists()

        def race(branch):
            req = Request(api.__globals__['base'] + '/api/v1/repositories',
                          json.dumps(dict(draft, name='raced', default_branch=branch)).encode(),
                          {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + admin})
            try:
                with urlopen(req, timeout=10) as response:
                    assert response.status == 201 and json.load(response)['repository']['default_branch'] == branch
                    return branch
            except HTTPError as e:
                with e:
                    assert e.code == 400
        with ThreadPoolExecutor(2) as pool:
            winner, = filter(None, pool.map(race, ['one', 'two']))
        assert (parent / 'raced.git/HEAD').read_text().rstrip() == 'ref: refs/heads/' + winner
        assert db.execute("SELECT default_branch FROM repositories WHERE name='raced'").fetchall() == [(winner,)]
        assert db.execute("SELECT event->>'$.default_branch' FROM audit_log WHERE event->>'$.name'='raced'").fetchall() == [(winner,)]
        assert not list(parent.glob('.jewel-create-*'))

        occupied = parent / 'occupied.git'
        occupied.mkdir()
        for empty in [True, False]:
            if not empty:
                (occupied / 'original').write_bytes(b'preserve')
            api('repositories', dict(draft, name='occupied'), admin, 400)
            assert occupied.is_dir() and not (occupied / 'HEAD').exists()
        assert (occupied / 'original').read_bytes() == b'preserve'
        assert not db.execute("SELECT id FROM repositories WHERE name='occupied'").fetchall()

        def reserve(key, name):
            nonce = secrets.token_hex(32)
            db.execute("INSERT INTO repository_creations VALUES(?,'alice',?,'next/start','private',?)", (key, name, nonce))
            stage = parent / ('.jewel-create-' + nonce)
            stage.mkdir()
            witness = stage / marker
            witness.write_text(nonce)
            return witness

        # Both sides of the rename/COMMIT boundary, and a partial Git init.
        committed = reserve(repo['id'], 'publication')
        os.link(committed, target / marker)
        partial = reserve('partial', 'partial')
        (partial.parent / 'repo').mkdir()
        witness = reserve('failed', 'failed')
        failed = parent / 'failed.git'
        subprocess.run(['git', 'init', '-q', '--bare', '--template=', '-b', 'next/start', failed], check=True, timeout=10)
        (failed / marker).write_bytes(witness.read_bytes())
        stray = reserve('stray', 'stray').parent / 'unexpected'
        stray.write_bytes(b'private')
        nested = reserve('nested', 'nested').parent / 'repo/objects/pack/keep.pack'
        nested.parent.mkdir(parents=True)
        nested.write_bytes(b'pack')
        other = reserve('other', 'other')
        changed = parent / 'other.git'
        subprocess.run(['git', 'init', '-q', '--bare', '--template=', '-b', 'next/start', changed], check=True, timeout=10)
        os.link(other, changed / marker)
        data = changed / 'refs/heads/unexpected'
        data.write_bytes(b'preserve')
        db.commit()
    Forge.restart()
    assert not committed.parent.exists() and not partial.parent.exists()
    assert (target / 'HEAD').read_bytes() == original and not (target / marker).exists()
    assert api('repositories/alice/publication/tree', token=admin)['empty_repository']
    assert witness.exists() and (failed / marker).read_bytes() == witness.read_bytes()
    api('repositories/alice/failed/tree', token=fixture['STATIC'], status=404)
    url = api.__globals__['base'] + '/git/alice/failed.git/info/refs?service=git-upload-pack'
    try:
        with urlopen(Request(url, headers={'Authorization': 'Bearer ' + fixture['STATIC']}), timeout=5):
            raise AssertionError('unpublished repository visible over Git')
    except HTTPError as e:
        with e:
            assert e.code == 404
    with urlopen(api.__globals__['base'] + '/metrics', timeout=5) as response:
        assert 'jewel_repository_creations_pending 4' in response.read().decode().splitlines()
    assert stray.read_bytes() == b'private' and nested.read_bytes() == b'pack'
    assert data.read_bytes() == b'preserve' and (changed / marker).samefile(other)
    for path in (stray, nested, data):
        path.unlink()
    (failed / marker).unlink()
    os.link(witness, failed / marker)
    Forge.restart()
    assert not failed.exists() and not changed.exists() and not list(parent.glob('.jewel-create-*'))
    with closing(sqlite3.connect(database)) as db:
        assert not db.execute('SELECT id FROM repository_creations').fetchall()
    assert (target / 'HEAD').read_bytes() == original
    print('Repository creation: live permissions, race, audit, deferred COMMIT, copied marker, unknown files and two restarts OK')


def check_model_choices(call, admin, alice, actor, shared, directory, extra_secrets):
    static = fixture['STATIC']
    recipients = 'admin/model-recipients'
    assert [u['username'] for u in call(recipients)['items']] == ['admin', 'alice']
    for token in (static, alice):
        call(recipients, status=403, token=token)
    profile = dict(name='mine', model='private-coder', base_url='https://fixture.invalid/v1',
                   scope='personal:' + actor, api_key=secrets.token_hex(24))
    extra_secrets.append(profile['api_key'])
    for token in (static, alice):
        call('models', profile, 403, token=token)
    call('models', dict(profile, scope='personal:alice'), 400)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.executescript('''CREATE TRIGGER reject_profile BEFORE INSERT ON audit_log WHEN NEW.event->>'$.event'='model.created'
                            BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        problem = api('models', profile, admin, 500)
        assert problem['code'] == 'internal_server_error' and 'fixture' not in str(problem) and profile['api_key'] not in str(problem)
        assert not db.execute('SELECT 1 FROM model_profiles WHERE scope=?', (profile['scope'],)).fetchone()
        db.executescript('DROP TRIGGER reject_profile;')
    private = call('models', profile, 201)['id']
    call('models', profile, 409)
    mine, = call('models', token=alice)['items']
    assert mine['id'] == private and not mine['api_key_last4'] and not mine['base_url']
    assert all(m['id'] != private for m in call('models', token=static)['items'])
    assert all(m['id'] != private for m in api('bootstrap', token=static)['models'])
    for suffix in ('usage', 'adaptation-reports'):
        api(f'models/{private}/{suffix}', token=static, status=403)
    repo = call('repositories', dict(owner='alice', name='choice'), 201, token=alice)['repository']
    path = 'repositories/alice/choice/'
    choices = path + 'coding-options'
    call(choices, status=403, token=static)
    call('repositories/admin/demo/coding-options', status=403, token=alice)
    reviewer = call('models', dict(profile, name='review', scope='repository:alice/choice'), 201)['id']
    endpoint = path+'models'
    empty = call(endpoint, token=alice)
    assert empty['repository_id'] == repo['id'] and not empty['items'] and re.fullmatch('[a-f0-9]{64}', empty['revision'])
    saved = call(endpoint, dict(coder=shared, reviewer=reviewer), method='PUT')
    bindings = saved['items']
    assert saved['revision'] != empty['revision'] and saved['repository_id'] == repo['id']
    change = dict(expected_revision=saved['revision'], items=bindings[:1])
    for token, status in ((None, 401), (alice, 403), (static, 403)):
        call(endpoint, change, status, token=token, method='PUT')
    for invalid in (dict(change, coder=shared), dict(change, expected_revision=None), dict(items=bindings),
                    dict(change, items=[dict(bindings[0], key='unknown')])):
        api(endpoint, invalid, admin, 422, method='PUT')
    api(endpoint, dict(coder='x'*32768), admin, 413, method='PUT')
    for roles in ([], bindings[::-1], bindings*2, bindings[:1]*2):
        call(endpoint, dict(change, items=roles), 400, method='PUT')
    for stale in (dict(change, expected_revision=empty['revision']), dict(change, items=[dict(bindings[0], harness='other')])):
        assert call(endpoint, stale, 409, method='PUT')['error'] == 'model_bindings_changed'
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.executescript('''CREATE TRIGGER reject_binding BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='repository.models' BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        api(endpoint, change, admin, 500, method='PUT')
        db.executescript('DROP TRIGGER reject_binding;')
        assert call(endpoint, token=static) == call(endpoint, token=alice) == saved
        single = call(endpoint, change, method='PUT')
        assert single['items'] == bindings[:1] and single['revision'] != saved['revision']
        restored = call(endpoint, dict(expected_revision=single['revision'], items=bindings), method='PUT')
        assert restored['items'] == bindings and restored['revision'] not in (saved['revision'], single['revision'])
        call(endpoint, change, 409, method='PUT')
        events = [json.loads(e) for e, in db.execute("SELECT event FROM audit_log WHERE event->>'$.event'='repository.models' AND event->>'$.repository_id'=? ORDER BY rowid", (repo['id'],))]
        assert [e['revision'] for e in events] == [v['revision'] for v in (saved, single, restored)]
        assert events[-1]['models'] == bindings and events[-1]['actor'] == api('auth/me', token=admin)['identity']['user']['id']
    print('Model bindings: versioned replacement, stale Harness, legacy compatibility, ABA and audit rollback OK')
    for invalid in (dict(coder=private), dict(coder=shared, reviewer=private)):
        call(path+'models', invalid, 400, method='PUT')
    assert call(path+'models')['items'] == bindings
    assert [m['model_id'] for m in call(choices)['items']] == [reviewer, shared]
    items = call(choices, token=alice)['items']
    assert [m['model_id'] for m in items] == [private, shared]
    assert set(items[0]) == {'model_id', 'scope', 'name', 'model', 'protocol', 'harness'}
    task = dict(owner='alice', repository='choice', title='Priority', mode='group', merge_policy='agent_plus_human')
    preview = dict(repository_id=repo['id'], default_branch='main', models=bindings, coder_choice='priority')
    check_auto_merge(call, admin, alice, directory, task, bindings, repo['id'])
    request = dict(task=task, preview=preview, request_id=secrets.token_hex(16))
    before = call('tasks', token=alice)
    assert call('task-runs', request, 409, token=alice)['error'] == 'task_preview_changed'
    assert call('tasks', token=alice) == before
    coder = dict(role='coder', **{k: items[0][k] for k in bindings[0] if k != 'role'})
    preview['models'] = [coder, bindings[1]]
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.executescript('''CREATE TRIGGER reject_selection BEFORE INSERT ON audit_log WHEN NEW.event->>'$.kind'='models.selected'
                            BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        api('task-runs', request, alice, 500)
        assert call('tasks', token=alice) == before
        assert not db.execute('SELECT 1 FROM run_models WHERE model_id=?', (private,)).fetchone()
        assert not db.execute('SELECT 1 FROM task_requests WHERE request_id=?', (request['request_id'],)).fetchone()
        db.executescript('DROP TRIGGER reject_selection;')
    run = call('task-runs', request, 201, token=alice)
    children = call(f"runs/{run['id']}/children", token=alice)['items']
    assert len(children) == 2 and all(row['run_id'] == run['id'] for row in children)
    url = f"tasks/{run['task_id']}/runs"
    roles = dict(coder='text-tools@1', planner='jewel-native@1', reviewer='minimal@1')
    override = dict(request_id=secrets.token_hex(16), task=task,
                    preview=dict(repository_id=repo['id'], default_branch='main', models=bindings, role_harnesses=roles))
    for token in (static, alice):
        call(url, dict(role_harnesses=roles), 403, token=token)
        call('task-runs', override, 403, token=token)
    for invalid in ({}, dict(coder='unknown@1'), dict(planner='edit-unified-diff@1'), dict(reviewer='text-tools@1')):
        call(url, dict(role_harnesses=invalid), 400)
    api(url, dict(role_harnesses=dict(tester='minimal@1')), admin, 422)
    call('task-runs', dict(override, task=dict(task, mode='single')), 400)
    stale = [dict(bindings[0], harness=roles['coder']), bindings[1]]
    call('task-runs', dict(override, preview=dict(override['preview'], models=stale)), 409)
    chosen = call('task-runs', override, 201)
    assert call('task-runs', override, 201) == chosen
    call('task-runs', dict(override, preview=dict(override['preview'], role_harnesses=dict(roles, coder='minimal@1'))), 409)
    for selected in (chosen, call(url, dict(role_harnesses=roles), 201)):
        pins = call(f"runs/{selected['id']}/models")['items']
        assert {p['role']: p['harness'] for p in pins} == dict(roles, tester=roles['coder'])
        assert all(p['model_id'] == (reviewer if p['role'] == 'reviewer' else shared) for p in pins)
    assert call(path+'models')['items'] == bindings
    for token in (admin, static):
        call(f'models/{private}/tokens', dict(run_id=run['id']), 403, token=token)
    call(url, dict(coder_choice=private), 403, token=static)
    call(url, dict(coder_choice=private), 409)
    call(url, dict(coder_choice=reviewer), 409, token=alice)
    api(f"runs/{run['id']}/dispatch", {}, admin, 403)
    second = call(url, dict(coder_choice=shared), 201, token=alice)
    assert call(f"runs/{second['id']}/models")['items'][0] == bindings[0]
    new = call('models', dict(profile, name='aaa'), 201)['id']
    assert call(choices, token=alice)['items'][0]['model_id'] == new
    assert call('task-runs', request, 201, token=alice) == run
    call('task-runs', dict(request, request_id=secrets.token_hex(16)), 409, token=alice)
    assert call(f"runs/{run['id']}/models")['items'] == [coder, bindings[1], dict(coder, role='tester')]
    revoke = f'models/{private}/revoke'
    confirm = dict(recipient_id=actor, confirm=True)
    for token in (static, alice):
        call(revoke, confirm, 403, token=token)
    call(revoke, dict(confirm, confirm=False), 400)
    call(revoke, dict(confirm, recipient_id='other'), 409)
    call(f'models/{shared}/revoke', confirm, 409)
    call('models/missing/revoke', confirm, 404)
    api(revoke, dict(confirm, unknown=True), admin, 422)
    api(revoke, dict(confirm, recipient_id='a'*4096), admin, 413)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.executescript('''CREATE TRIGGER reject_revoke BEFORE INSERT ON audit_log WHEN NEW.event->>'$.event'='model.revoked'
                            BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        api(revoke, confirm, admin, 500)
        assert [m['model_id'] for m in call(choices, token=alice)['items']] == [new, private, shared]
        db.executescript('DROP TRIGGER reject_revoke;')
    for _ in range(2):
        call(revoke, confirm, 204)
    call(revoke, dict(confirm, recipient_id='other'), 409)
    assert [m['model_id'] for m in call(choices, token=alice)['items']] == [new, shared]
    assert all(m['id'] != private for m in api('bootstrap', token=alice)['models'])
    revoked, = [m for m in call('models')['items'] if m['id'] == private]
    assert revoked['revoked_at'] and revoked['protocol'] == coder['protocol']
    assert call('task-runs', request, 201, token=alice) == run
    assert call(f"runs/{run['id']}/models")['items'] == [coder, bindings[1], dict(coder, role='tester')]
    call(url, dict(coder_choice=private), 409, token=alice)
    for capability in ('tools', 'streaming', 'vision', 'parallel', 'reasoning', 'context'):
        call(f'models/{private}/probe', dict(capability=capability), 403)
    call(f'models/{private}/adapt', status=403)
    call(f'models/{private}/harness', dict(harness='minimal@1'), status=403, method='PUT')
    assert call(f'models/{private}/adaptation-reports')['items'] == []
    assert call(f'models/{private}/usage') == dict(items=[], harness=[])
    for token in (static, alice):
        call(f'models/{private}/usage', token=token, status=403)
        call(f'models/{private}/adaptation-reports', token=token, status=403)
        call(f'models/{private}/tokens/missing/revoke', method='POST', token=token, status=403)
    call(f'models/{private}/tokens/missing/revoke', method='POST', status=404)
    call(f'models/{private}/budget', dict(enabled=False, expected_revision='0'), 403, method='PUT')
    event, = call('admin/audit/search', dict(q='model.revoked'))['items']
    assert event['resource_id'] == private
    print('Revocation: confirmation, recipient, rollback, replay, history, probe and adaptation isolation OK')
    call('repositories', dict(owner='team', name='choice'), 201)
    for name, scope in [('org', 'organization:team'), ('repo', 'repository:team/choice')]:
        call('models', dict(profile, name=name, scope=scope), 201)
    team = call('repositories/team/choice/coding-options')['items']
    assert [m['name'] for m in team] == ['repo', 'org', 'local']
    print('Models: personal isolation, scope order, privileged binding, stale preview and pinned roles OK')


def check_harness(call, directory, admin, alice, model):
    base = f'models/{model}'
    plan, switch, cancel = base+'/adapt', base+'/harness', base+'/adapt/missing/cancel'
    current = call(plan)
    assert current['model_id'] == model and current['profiles'] == current['available'][:4]
    assert (current['cases'], current['steps'], current['tokens']) == (8, 6, 20000)
    old = current['harness']
    new = next(h for h in current['available'] if h != old)
    assert re.fullmatch('[a-f0-9]{64}', current['revision'])
    options = dict(confirm=True, profiles=[new], repeats=1, cents_per_million=0, max_cents=0, expected_revision=current['revision'])
    selection = dict(harness=new, expected_revision=current['revision'])
    for token, status in [(None, 401), (alice, 403), (fixture['STATIC'], 403)]:
        call(plan, status=status, token=token)
        call(plan, options, status, token=token)
        call(switch, selection, status, token=token, method='PUT')
        call(cancel, status=status, token=token, method='POST')
    call('models/missing/adapt', status=404)
    for path, data, method in [(plan, options, 'POST'), (switch, selection, 'PUT')]:
        api(path, dict(data, expected_revision='x'*4096), admin, 413, method=method)
        api(path, dict(data, extra=False), admin, 422, method=method)
    call(plan, dict(options, confirm=False), 400)
    call(plan, dict(options, cents_per_million=1), 400)
    call(plan, options, 409)  # no ready SSH worker in this fixture
    call(cancel, status=409, method='POST')
    call(switch, dict(selection, harness='unknown@1'), 400, method='PUT')
    with closing(sqlite3.connect(directory/'jewel.db')) as db, db:
        db.execute("""CREATE TRIGGER reject_selection BEFORE INSERT ON audit_log
                    WHEN NEW.event->>'$.event'='harness.override' BEGIN SELECT RAISE(ABORT,'interrupt'); END""")
        api(switch, selection, admin, 500, method='PUT')
        assert call(plan) == current
        db.execute('DROP TRIGGER reject_selection')
    assert call(switch, selection, method='PUT') == dict(harness=new)
    assert call(plan)['harness'] == new
    call(switch, selection, 409, method='PUT')
    call(plan, options, 409)
    assert call(switch, dict(harness=old), method='PUT') == dict(harness=old)
    restored = call(plan)
    assert restored['harness'] == old and restored['revision'] != current['revision']
    call(switch, selection, 409, method='PUT')
    assert call(plan) == restored
    print('Harness: admin-only plan, no-worker denial, ABA, limits and audit rollback OK')


def check_budget(call, directory, admin, alice, model, run, extra_secrets):
    budget = f'models/{model}/budget'
    tokens = f'models/{model}/tokens'
    rates = dict(input_cents_per_million=125, output_cents_per_million=500, run_max_cents=7)
    change = dict(expected_revision='0', enabled=True, rates=rates)
    limit = dict(run_id=run, max_cents=1)
    for token, status in [(None, 401), (alice, 403), (fixture['STATIC'], 403)]:
        api(budget, token=token, status=status)
        api(budget, change, token, status, method='PUT')
    assert call(budget) == dict(revision='0', rates=None)
    call(tokens, limit, 400)
    api(tokens, dict(limit, max_cent=10), admin, 422)
    api(tokens, dict(limit, run_id='x'*4096), admin, 413)
    api(budget, dict(change, expected_revision='x'*4096), admin, 413, method='PUT')
    for invalid in [dict(change, rates=None), dict(change, enabled=False),
                    dict(change, rates=dict(rates, output_cents_per_million=0, input_cents_per_million=0)),
                    dict(change, rates=dict(rates, run_max_cents=-1)),
                    dict(change, rates=dict(rates, input_cents_per_million=10_000_001))]:
        api(budget, invalid, admin, 400, method='PUT')
    api(budget, dict(change, rates=dict(rates, extra=True)), admin, 422, method='PUT')
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.executescript('''CREATE TRIGGER reject_budget BEFORE INSERT ON audit_log WHEN NEW.event->>'$.event'='gateway.budget'
                            BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        api(budget, change, admin, 500, method='PUT')
        assert call(budget)['revision'] == '0'
        db.executescript('DROP TRIGGER reject_budget;')
        saved = call(budget, change, method='PUT')
        assert saved['rates'] == rates and call(budget) == saved
        call(budget, dict(change, expected_revision=saved['revision']), 409, method='PUT')
        call(tokens, dict(limit, max_cents=8), 400)
        db.executescript('''CREATE TRIGGER reject_credential BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event' LIKE 'gateway.token.%' BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        api(tokens, limit, admin, 500)
        assert not db.execute('SELECT 1 FROM gateway_tokens').fetchall()
        assert not db.execute('SELECT 1 FROM gateway_token_limits').fetchall()
        db.executescript('DROP TRIGGER reject_credential;')
        receipt = call(tokens, limit, 201, token=fixture['STATIC'])
        extra_secrets.append(receipt['token'])
        assert receipt['model'] == 'demo' and re.fullmatch(r'[A-Za-z0-9_-]{43}', receipt['token'])
        revoke = tokens + '/' + receipt['token_id'] + '/revoke'
        for token, status in [(None, 401), (alice, 403)]:
            call(tokens, limit, status, token=token)
            call(revoke, method='POST', token=token, status=status)
        call(tokens+'/missing/revoke', method='POST', status=404)
        db.executescript('''CREATE TRIGGER reject_credential BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='gateway.token.revoked' BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        api(revoke, token=admin, status=500, method='POST')
        assert db.execute('SELECT revoked FROM gateway_tokens').fetchall() == [(0,)]
        db.executescript('DROP TRIGGER reject_credential;')
        call(revoke, status=204, method='POST')
        call(revoke, status=204, method='POST', token=fixture['STATIC'])
        assert db.execute('SELECT revoked FROM gateway_tokens').fetchall() == [(1,)]
        revoked, issued = call('admin/audit/search', dict(q='gateway.token.'))['items']
        assert issued['event'] == 'gateway.token.issued' and issued['actor'] == 'api-token'
        assert revoked['event'] == 'gateway.token.revoked' and revoked['username'] == 'admin'
        assert issued['resource_id'] == revoked['resource_id'] == run
        for row in (issued, revoked):
            event = json.loads(db.execute('SELECT event FROM audit_log WHERE id=?', (row['id'],)).fetchone()[0])
            assert event['token_id'] == receipt['token_id'] and event['model_id'] == model
            assert 'token' not in event and 'token_hash' not in event
        off = call(budget, dict(expected_revision=saved['revision'], enabled=False), method='PUT')
        assert off['rates'] is None and off['revision'] not in ('0', saved['revision'])
        call(budget, change, 409, method='PUT')
        events = call('admin/audit/search', dict(q='gateway.budget'))['items']
        assert [r['resource_id'] for r in events] == [model, model]
    print('Gateway pricing: session checks, stale writes, audit rollback, token limit and revocation OK')


def check_chat(call, spec, check, admin, extra_secrets, directory):
    key = secrets.token_hex(24)
    usage = dict(prompt_tokens=12, completion_tokens=7)
    reply = dict(choices=[dict(message=dict(content='ready'))], usage=usage)
    stream = 'data: '+json.dumps(reply)+'\r\n\r\ndata: [DONE]\r\n\r\n'
    calls = []

    class Model(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def do_POST(self):
            data = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            calls.append(data)
            assert self.path == '/v1/chat/completions' and self.headers['Authorization'] == 'Bearer '+key
            assert 'x-jewel-gateway-token' not in self.headers and not {'run_id', 'gateway_token'} & data.keys()
            assert data['model'] == 'contract' and data['max_tokens'] == 256
            mode = data['messages'][0]['content']
            if mode == 'reject':
                self.send_response(400)
                self.end_headers()
                self.wfile.write(key.encode())
                return
            self.send_response(200)
            if data['stream']:
                assert data['stream_options']['include_usage']
                self.send_header('Content-Type', 'text/html' if mode == 'html' else 'text/event-stream; charset=utf-8')
                self.end_headers()
                self.wfile.write(stream.encode())
            else:
                self.send_header('Content-Type', 'application/json')
                self.end_headers()
                if mode == 'oversized':
                    # No Content-Length. This would be a valid object without a read limit.
                    self.wfile.write(b' ' * (4 * 1024 * 1024) + b'{}')
                else:
                    self.wfile.write(b'[]' if mode == 'array' else json.dumps(reply).encode())

    op = spec['paths']['/api/v1/models/{id}/chat']['post']
    schema = op['requestBody']['content']['application/json']['schema']
    assert spec['components']['schemas']['ModelChatRequest']['properties']['gateway_token']['writeOnly']
    valid = Draft202012Validator(spec).evolve(schema=schema)
    content = op['responses']['200']['content']
    assert set(content) == {'application/json', 'text/event-stream'}
    with ThreadingHTTPServer(('127.0.0.1', 0), Model) as provider, ExitStack() as stack:
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        stack.callback(provider.shutdown)
        call('repositories', dict(owner='admin', name='chat'), 201)
        model = call('models', dict(name='chat', model='contract', scope='repository:admin/chat', api_key=key,
                                    base_url=f'http://127.0.0.1:{provider.server_port}/v1'), 201)['id']
        call('repositories/admin/chat/models', dict(coder=model), method='PUT')
        task = call('tasks', dict(owner='admin', repository='chat', title='Chat contract'), 201)
        run = call('tasks/'+task['id']+'/runs', {}, 201)['id']
        path = 'models/'+model
        receipt = call(path+'/tokens', dict(run_id=run), 201)
        gateway = receipt['token']
        extra_secrets.extend([gateway, key])
        chat = path+'/chat'
        server = urlsplit(api.__globals__['base'])

        def send(body, status=200, endpoint=chat, duplicate=False):
            check(schema, body, 'chat request')
            payload = json.dumps(body).encode()
            with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as http:
                http.putrequest('POST', '/api/v1/'+endpoint)
                http.putheader('Content-Type', 'application/json')
                http.putheader('Content-Length', str(len(payload)))
                http.putheader('x-jewel-gateway-token', gateway)
                if duplicate:
                    http.putheader('x-jewel-gateway-token', gateway)
                http.endheaders(payload)
                with http.getresponse() as response:
                    assert response.status == status and str(status) in op['responses'], (endpoint, response.status)
                    raw = response.read()
                    if status != 200:
                        assert response.headers.get_content_type() == 'application/json'
                        assert response.headers['Cache-Control'] == 'private, no-store'
                        assert key.encode() not in raw and gateway.encode() not in raw
                        problem = json.loads(raw)
                        check(op['responses'][str(status)]['content']['application/json']['schema'], problem, 'chat rejection')
                        assert problem['details']['http_status'] == status
                        return problem['code']
                    media = response.headers.get_content_type()
                    assert 'private, no-store' in response.headers['Cache-Control']
                    if body.get('stream'):
                        assert media == 'text/event-stream' and response.headers['X-Accel-Buffering'] == 'no'
                        assert 'no-transform' in response.headers['Cache-Control']
                        value = raw.decode()
                        assert value == stream
                    else:
                        assert media == 'application/json'
                        value = json.loads(raw)
                        assert value == reply
                    check(content[media]['schema'], value, 'chat response')

        body = dict(run_id=run, messages=[dict(role='user', content='hello')])
        legacy = dict(body, gateway_token=gateway)
        call(chat, body, 401)
        call(chat, legacy, 401, token=None)
        send(body, 401, duplicate=True)
        send(dict(body, gateway_token='different'), 401)
        send(dict(body, run_id='other'), 403)
        send(body, 403, 'models/missing/chat')
        check_outer_limit(chat, admin)
        for change in [dict(messages=[]), dict(messages=[None]), dict(messages=[{}]*129), dict(tools=[{}]*129),
                       dict(tools=[1]), dict(max_tokens=0), dict(max_tokens=8193)]:
            invalid = dict(legacy, **change)
            assert not valid.is_valid(invalid)
            api(chat, invalid, admin, 400)
        assert not calls
        configured = call(path+'/budget', dict(expected_revision='0', enabled=True,
                          rates=dict(input_cents_per_million=100, output_cents_per_million=500,
                                     run_max_cents=10000)), method='PUT')
        send(body)
        send(dict(body, stream=True))
        assert call(chat, legacy) == reply
        assert call(path+'/usage')['items'] == [dict(model_id=model, run_id=run, requests=3, input_tokens=36, output_tokens=21)]
        call(path+'/budget', dict(expected_revision=configured['revision'], enabled=False), method='PUT')
        usage = call('admin/usage')
        for section, label in [('models', 'chat'), ('repositories', 'admin/chat')]:
            charged, = [row for row in usage[section] if row['label'] == label]
            assert charged['cost'] == dict(settled_requests=3, reserved_requests=0, unpriced_requests=0,
                                           settled_microcents='14100', reserved_microcents='0')
        for mode in ('html', 'array', 'oversized'):
            send(dict(body, stream=mode == 'html', messages=[dict(role='user', content=mode)]), 502)
        assert send(dict(body, messages=[dict(role='user', content='reject')]), 400) == 'provider_rejected'
        call(path+'/tokens/'+receipt['token_id']+'/revoke', status=204, method='POST')
        send(body, 401)
        call(chat, legacy, 401)
        gateway = call(path+'/tokens', dict(run_id=run), 201)['token']
        extra_secrets.append(gateway)
        with closing(sqlite3.connect(directory/'jewel.db')) as db:
            with db:
                db.execute('UPDATE runs SET state=? WHERE id=?', (b'Created', run))
            send(body, 401)
            call(path+'/tokens', dict(run_id=run), 500)
            with db:
                db.execute("UPDATE runs SET state='Created' WHERE id=?", (run,))
            send(body, 401)
        assert len(calls) == 7
        fresh = call(path+'/tokens', dict(run_id=run), 201)
        gateway = fresh['token']
        extra_secrets.append(gateway)
        send(body)
        assert len(calls) == 8
        call(path+'/tokens/'+fresh['token_id']+'/revoke', status=204, method='POST')
    print('Gateway chat: header scope, duplicate denial, JSON/SSE, settlement, response limits and revocation OK')


def check_enrollment(call, spec, admin, alice, extra_secrets):
    schemas = spec['components']['schemas']
    assert schemas['CreateServerRequest']['additionalProperties'] is False
    schema = Draft202012Validator(spec).evolve(schema=schemas['CreateServerRequest'])
    assert schemas['CreateServerRequest']['properties']['login']['writeOnly']
    variants = schemas['EnrollmentLogin']['oneOf']
    assert all(item['additionalProperties'] is False for item in variants)
    for field in ('private_key', 'passphrase', 'password'):
        prop, = [v['properties'][field] for v in variants if field in v['properties']]
        assert prop['writeOnly']
    endpoint = api('status', token=admin)['git_ssh']
    target = dict(host='127.0.0.1', port=endpoint['port'], name='loopback')
    identity = 'servers/identity'
    assert call(identity, target) == dict(fingerprint=endpoint['fingerprint'])
    draft = dict(target, user='demo', host_key_confirmed=True, host_key_fingerprint=endpoint['fingerprint'])
    assert schema.is_valid(draft) and not schema.is_valid(dict(draft, login=None))
    for token, status in [(None, 401), (fixture['STATIC'], 403), (alice, 403)]:
        call(identity, target, status, token=token)
        call('servers', draft, status, token=token)
    secret = secrets.token_hex(24)
    extra_secrets.append(secret)
    for path, body in [(identity, {**target, secret: True}), ('servers', dict(draft, password=secret)),
                       ('servers', dict(draft, login=None)),
                       ('servers', dict(draft, login=dict(method=secret))), ('ssh-keys', dict(method=secret)),
                       ('servers', dict(draft, login=dict(method='saved_key', key_id='missing', password=secret)))]:
        assert api(path, body, admin, 422)['code'] == 'invalid_ssh_request'
    for path, body, size in [(identity, target, 4096), ('servers', draft, 128 * 1024)]:
        assert api(path, dict(body, name='x' * size), admin, 413)['code'] == 'invalid_ssh_request'
    for path in (identity, 'servers', 'ssh-keys'):
        for mime, status in [('text/plain', 415), ('application/json', 400)]:
            req = Request(api.__globals__['base'] + '/api/v1/' + path, ('{"' + secret).encode(),
                          {'Authorization': 'Bearer ' + admin, 'Content-Type': mime})
            try:
                with urlopen(req, timeout=5):
                    raise AssertionError('invalid SSH request accepted')
            except HTTPError as exc:
                with exc:
                    assert exc.code == status and json.load(exc)['code'] == 'invalid_ssh_request'
    # The disposable Git SSH listener only supports public-key authentication.
    # Use a changed pin to reject the connection before sending any password.
    call('servers', dict(draft, host_key_fingerprint='SHA256:changed', login=dict(method='password', password=secret)), 409)
    call('servers', dict(draft, login=dict(method='private_key', private_key=secret, passphrase=secret)), 400)
    assert call('servers', dict(draft, login=dict(method='saved_key', key_id='missing')), 404)['error'] == 'ssh_key_missing'
    assert call('servers') == {'items': []}
    print('SSH registration: real host pin, roles, strict login fields, redacted errors and body limits OK')


def check_server_permissions(call, directory, admin, alice, server):
    path = 'servers/' + server + '/permissions'
    history = 'servers/' + server + '/probe-history'
    assert call(history) == {'items': [], 'interval_seconds': 0}
    call('servers/missing/probe-history', status=404)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.executemany('INSERT INTO probe_history(server_id,automatic,status,error,rtt_us) VALUES(?,1,?,?,?)',
                       [(server, 'offline', 'probe_timeout', i) for i in range(98)])
    samples = call(history)['items']
    assert [s['rtt_us'] for s in samples] == list(range(97, 1, -1))
    assert all(s['automatic'] and s['error'] == 'probe_timeout' and s['disk_total_bytes'] is None for s in samples)
    roster = call(path)
    assert not roster['items']
    uid, = [u['id'] for u in roster['users'] if u['username'] == 'alice']
    assert not any(u['username'] == 'admin' for u in roster['users'])
    empty = dict(user_id=uid, manage=False, operate=False, can_use=False, deploy=False)
    read = dict(empty, operate=True)
    use = dict(empty, can_use=True)
    change = dict(expected=empty, grant=use)
    for token in (alice, fixture['STATIC']):
        assert not call('servers', token=token)['items']
        call(history, status=403, token=token)
        call(path, token=token, status=403)
        call(path, read, 403, token=token)
        call(path, change, 403, method='PUT', token=token)
    for method, body in [('POST', read), ('PUT', change)]:
        api(path, dict(body, extra=True), admin, 422, method=method)
        api(path, dict(body, extra='z' * 4096), admin, 413, method=method)
    call(path, dict(change, grant=dict(use, deploy=True)), 400, method='PUT')
    assert call(path, read) == read
    assert call(history, token=alice)['items'] == samples
    call('servers/worker-readiness', token=alice, status=403)
    # A fresh failure on a previously ready, pinned server enables one earlier
    # check. No SSH connection or decryption is needed to read this schedule.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        with db:
            db.execute("INSERT INTO server_keys VALUES(?,x'00')", (server,))
            db.execute("INSERT INTO server_probes(server_id,last_probe) VALUES(?, '{}')", (server,))
            db.execute("UPDATE servers SET status='offline',host_key_confirmed=1,host_key_fingerprint='pin' WHERE id=?", (server,))
            db.executemany('INSERT INTO probe_history(server_id,automatic,status,error) VALUES(?,1,?,?)',
                           [(server, 'ready', None), (server, 'offline', 'probe_handshake_interrupted_twice')])
        page = call(history, token=alice)
        assert page['interval_seconds'] == 300 and page['recheck_after_seconds'] == 30
        assert [s['status'] for s in page['items'][:2]] == ['offline', 'ready']
        with db:
            db.execute('DELETE FROM server_keys WHERE server_id=?', (server,))
            db.execute('DELETE FROM server_probes WHERE server_id=?', (server,))
            db.execute("UPDATE servers SET status='pending',host_key_confirmed=0,host_key_fingerprint='' WHERE id=?", (server,))
        assert call(history, token=alice) == dict(interval_seconds=0, items=page['items'])
    visible, = call('servers', token=alice)['items']
    assert visible['permissions'] == read and visible['id'] == server and 'node_upload' not in visible
    assert call(path, change, 409, method='PUT')['error'] == 'server_grant_changed'
    call(path, dict(change, expected=dict(read, user_id='wrong')), 409, method='PUT')
    assert call(path)['items'] == [read]
    edit = dict(change, expected=read)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.execute("""CREATE TRIGGER fail_grant BEFORE INSERT ON audit_log WHEN NEW.event->>'$.kind'='server.grant'
                      BEGIN SELECT RAISE(ABORT,'test'); END""")
        try:
            api(path, edit, admin, 500, method='PUT')
            assert call(path)['items'] == [read]
        finally:
            db.execute('DROP TRIGGER fail_grant')
    assert call(path, edit, method='PUT') == use
    call(history, status=403, token=alice)
    call(path, dict(expected=read, grant=empty), 409, method='PUT')
    assert call(path)['items'] == [use]
    assert call(path, dict(expected=use, grant=empty), method='PUT') == empty
    assert not call('servers', token=alice)['items']
    assert not call(path)['items']
    assert len(call('admin/audit/search', dict(q='server.grant'))['items']) == 3
    print('Server grants: live roster, scoped replacement, stale edits, revocation and audit rollback OK')


def check_remote_actions(call, spec, server, admin, alice):
    # The host is unconfirmed. Reject the requests locally, before any SSH
    # connection; successes are verified in the Compose and isolated KVM fixtures.
    root = Draft202012Validator(spec)
    cases = {'probe': (None, 409), 'install-node': (dict(confirm=True), 400),
             'prepare-worker': (dict(confirm=True), 409),
             'node-update': (dict(action='check'), 400), 'key-rotation': (dict(action='check'), 409),
             'revoke': (dict(action='check'), 409), 'docker': (dict(method='info'), 409)}
    assert cases.keys() == REMOTE
    for name, (body, denied) in cases.items():
        path = f'servers/{server}/{name}'
        op = spec['paths']['/api/v1/servers/{id}/' + name]['post']
        for token, status in [(None, 401), (fixture['STATIC'], 403), (alice, 403), (admin, denied)]:
            call(path, body, status, token=token, method='POST')
        if name == 'probe':
            assert 'requestBody' not in op
            continue
        schema = root.evolve(schema=op['requestBody']['content']['application/json']['schema'])
        extra = dict(body, unknown=True)
        assert not schema.is_valid(extra)
        api(path, extra, admin, 422)
        api(path, dict(body, extra='x' * 4096), admin, 413)
        if name == 'revoke':
            preview = dict(host_key='SHA256:' + 'A' * 43, key='SHA256:' + 'B' * 43, pending=False, archives=0)
            disable = dict(action='disable', confirm=True, expected=preview, name='worker-a')
            assert schema.is_valid(disable)
            for invalid in [dict(disable, extra=True), dict(disable, action='apply'), dict(disable, name=None),
                            dict(disable, expected=dict(preview, extra=True)),
                            *({k: v for k, v in disable.items() if k != missing} for missing in disable)]:
                assert not schema.is_valid(invalid)
                api(path, invalid, admin, 422)
            for token, status in [(None, 401), (fixture['STATIC'], 403), (alice, 403), (admin, 409)]:
                call(path, disable, status, token=token)
            result = root.evolve(schema=op['responses']['200']['content']['application/json']['schema'])
            assert result.is_valid(preview)
            for phase in ('disabled_local', 'revoked'):
                assert result.is_valid(dict(phase=phase, key=preview['key']))
            assert not result.is_valid(dict(phase='revoking', key=preview['key']))
            assert not result.is_valid(dict(phase='disabled_local'))
        if name == 'node-update':
            update = dict(action='apply', confirm=True, installed_sha256='a' * 64, bundled_sha256='b' * 64)
            offline = dict(update, action='offline')
            rollout = dict(update, action='rollout', name='worker-a', host_key_fingerprint='SHA256:' + 'A' * 43, arch='x86_64')
            for action in (update, offline, rollout):
                assert schema.is_valid(action)
                for key in ('installed_sha256', 'bundled_sha256'):
                    for bad in ('', 'a' * 63, 'B' * 64, 'c' * 65):
                        assert not schema.is_valid(dict(action, **{key: bad}))
                for field in ('arch', 'file', 'url', 'command', 'resume'):
                    assert not schema.is_valid(dict(action, **{field: 'invalid'}))
                for key in action:
                    assert not schema.is_valid({k: v for k, v in action.items() if k != key})
            for token, status in [(None, 401), (fixture['STATIC'], 403), (alice, 403), (admin, 400)]:
                call(path, offline, status, token=token)
                call(path, rollout, status, token=token)
        if name == 'prepare-worker':
            call(path, dict(confirm=False), 400, token=admin)
        if name in ('install-node', 'node-update', 'prepare-worker'):
            header, = op['parameters']
            assert header['in'] == 'header' and header['name'] == 'X-Jewel-Node-Receipt' and not header['required']
            envelope = root.evolve(schema=op['responses']['202']['content']['application/json']['schema'])
            failure = dict(status=409, body=dict(error='node_update_changed'))
            assert envelope.is_valid(failure) and not envelope.is_valid(dict(failure, status=200))
            assert not envelope.is_valid(dict(failure, status=202)) and not envelope.is_valid(dict(status=502, body={}))
    rotation = root.evolve(schema=spec['components']['schemas']['KeyRotationReceipt'])
    ready = dict(phase='ready', previous='SHA256:' + 'A'*43, next=None)
    assert rotation.is_valid(ready) and not rotation.is_valid(dict(ready, next=ready['previous']))
    assert not rotation.is_valid(dict(ready, phase='completed'))


def check_server_settings(call, directory, admin, alice, spec):
    delay = Draft202012Validator(spec['components']['schemas']['ProbeHistory']['properties']['recheck_after_seconds'])
    assert delay.is_valid(30) and not any(delay.is_valid(v) for v in (None, 0, 29, 31, '30', True))
    original = dict(name='worker-a', region='west', labels=['linux'], capacity=3)
    draft = dict(original, host='localhost', user='demo')
    readiness = 'servers/worker-readiness'
    assert call(readiness) == dict(workers=0, trusted=0, items=[])
    row = call('servers', draft, 201)
    assert row['port'] == 22 and row['role'] == 'worker' and row['status'] == 'pending'
    assert call('servers')['items'] == [row] and 'permissions' not in row
    for token, status in [(None, 401), (fixture['STATIC'], 403), (alice, 403)]:
        call(readiness, token=token, status=status)
    item = dict(id=row['id'], name='worker-a', role='worker', free_slots=0, reason='not_ready')
    assert call(readiness) == dict(workers=0, trusted=0, items=[item])
    check_remote_actions(call, spec, row['id'], admin, alice)
    assert call('servers', draft, 409)['error'] == 'server_name_taken'
    assert call('servers/identity', dict(host='unused.invalid', name=row['name'], port=22), 409)['error'] == 'server_name_taken'
    check_server_permissions(call, directory, admin, alice, row['id'])
    path = 'servers/' + row['id'] + '/settings'
    changed = dict(name='worker-b', region='east', labels=['gpu', 'linux'], capacity=2)
    request = dict(expected=original, settings=changed)
    for token, status in [(None, 401), (fixture['STATIC'], 403), (alice, 403)]:
        api(path, request, token, status, method='PUT')
    for field in ('role', 'user', 'host', 'port', 'host_key_fingerprint', 'id', 'login', 'status'):
        api(path, dict(request, settings={**changed, field: 'other'}), admin, 422, method='PUT')
    for invalid in (dict(capacity=0), dict(capacity=1025), dict(labels=[' ']), dict(name='..')):
        call(path, dict(request, settings={**changed, **invalid}), 400, method='PUT')
    api(path, dict(request, padding=' ' * 16384), admin, 413, method='PUT')
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("INSERT INTO server_keys VALUES(?,x'00')", (row['id'],))
        db.execute("INSERT INTO server_rotations VALUES(?,x'01',0)", (row['id'],))
        db.commit()
        assert call(path, request, 409, method='PUT')['error'] == 'server_settings_changed'
        db.execute('DELETE FROM server_rotations WHERE server_id=?', (row['id'],))
        # Do not leave a synthetic, undecryptable credential for later key checks.
        db.execute('DELETE FROM server_keys WHERE server_id=?', (row['id'],))
        for status in ('revoking', 'revoked', 'pending'):
            db.execute('UPDATE servers SET status=? WHERE id=?', (status, row['id']))
            db.commit()
            assert call(readiness)['items'] == ([] if status == 'revoked' else [item])
            if status != 'pending':
                call(path, request, 409, method='PUT')
        db.execute("""INSERT INTO agent_dispatch(run_id,phase,worker)
                      SELECT id,'running',? FROM runs WHERE id NOT IN (SELECT run_id FROM agent_dispatch) LIMIT 2""",
                   (row['id'],))
        assert db.execute('SELECT sum(slots) FROM worker_slots WHERE worker=?', (row['id'],)).fetchone()[0] >= 2
        db.commit()
        lower = dict(request, settings=dict(changed, capacity=1))
        assert call(path, lower, 409, method='PUT')['error'] == 'server_capacity_busy'
        db.execute('DELETE FROM agent_dispatch WHERE worker=?', (row['id'],))
        db.execute("""CREATE TRIGGER fail_edit BEFORE INSERT ON audit_log WHEN NEW.event->>'$.event'='server.edited'
                      BEGIN SELECT RAISE(ABORT,'test'); END""")
        db.commit()
        api(path, request, admin, 500, method='PUT')
        db.execute('DROP TRIGGER fail_edit')
        db.commit()
    assert call(path, request, method='PUT') == changed
    assert call(path, request, 409, method='PUT')['error'] == 'server_settings_changed'
    assert call(path, dict(expected=changed, settings=changed), method='PUT') == changed
    event, = call('admin/audit/search', dict(q='server.edited'))['items']
    assert event['resource_id'] == row['id'] and event['username'] == 'admin'
    current = next(s for s in api('bootstrap', token=admin)['servers'] if s['id'] == row['id'])
    assert current == {**row, **changed, 'labels': '["gpu","linux"]'}
    print('Host settings: CAS, slot/lifecycle locks, audit rollback and immutable SSH identity OK')


def check_audit(call, directory, admin, revoked):
    path = 'admin/audit/search'
    api(path, {}, None, 401)
    api(path, {}, fixture['STATIC'], 403)
    for before in ('', '01', '-1', '0', '9223372036854775808', '+1'):
        call(path, dict(before=before), 400)
    for q in ('x' * 129, '\n'):
        api(path, dict(q=q), admin, 400)
    api(path, dict(unknown=1), admin, 422)
    api(path, dict(q='x' * 4096), admin, 413)
    actor = api('auth/me', token=admin)['identity']['user']['id']
    private = secrets.token_hex(17)
    for token in (None, revoked):
        call('audit', {}, 401, token=token)
    call('audit', dict(text='x' * 16384), 413)
    assert call('audit', ['external', 1], 202, token=fixture['STATIC']) == dict(accepted=True)
    assert call(path, dict(q='client.submitted'))['items'][0]['actor'] == 'api-token'
    payload = dict(event='spoofed.event', actor='system', id=actor, private=private)
    assert call('audit', payload, 202) == dict(accepted=True)
    newest = call(path, dict(q='CLIENT.SUBMITTED'))['items'][0]
    assert newest['event'] == 'client.submitted' and newest['username'] == 'admin'
    assert newest['actor'] == actor and newest['resource_id'] is None
    assert all(not call(path, dict(q=q))['items'] for q in (private, 'spoofed.event', '%'))
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        row, = db.execute('SELECT event FROM audit_log WHERE id=?', (newest['id'],)).fetchone()
        assert json.loads(row) == dict(event='client.submitted', actor=actor, payload=payload)
        db.executescript('''CREATE TRIGGER reject_client BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='client.submitted' BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        rejected = call('audit', {}, 500)
        assert rejected['accepted'] is False and rejected['code'] == 'audit_failed' and 'fixture' not in str(rejected)
        db.executescript('DROP TRIGGER reject_client;')
        for recursive in (0, 1):
            db.execute(f'PRAGMA recursive_triggers={recursive}')
            for sql in ("UPDATE audit_log SET event='change' WHERE id=?", 'DELETE FROM audit_log WHERE id=?',
                        "INSERT OR REPLACE INTO audit_log(id,event) VALUES(?,'replaced')",
                        "INSERT INTO audit_log(id,event) VALUES(?,'upsert') ON CONFLICT DO UPDATE SET event='changed'"):
                try:
                    db.execute(sql, (newest['id'],))
                    raise AssertionError('mutable audit log')
                except sqlite3.IntegrityError as err:
                    assert 'append only' in str(err)
        data = json.dumps(dict(kind='audit.fixture', actor=actor, pull_request_id=actor, reason=private))
        db.executemany('INSERT INTO audit_log(event) VALUES(?)', [(data,)] * 26)
        db.commit()
        first = call(path, dict(q='audit.fixture'))
        assert len(first['items']) == 25 and first['next'] == first['items'][-1]['id']
        assert all(i['resource_id'] == actor and i['username'] == 'admin' for i in first['items'])
        assert private not in json.dumps(first)
        db.execute('INSERT INTO audit_log(event) VALUES(?)', (data,))
        db.commit()
        second = call(path, dict(q='audit.fixture', before=first['next']))
        assert len(second['items']) == 1 and int(second['items'][0]['id']) < int(first['next'])
        assert call(path, dict(q='AdMiN'))['items'][0]['event'] == 'audit.fixture'
        db.executemany('INSERT INTO audit_log(event) VALUES(?)', [('legacy',)] * 253 + [
            (json.dumps(dict(event=123, actor=456, id=789)),), ('{broken',),
            (json.dumps(dict(event='oversize.event', payload='x' * 65536)),)])
        db.commit()
        assert all(i['event'] == 'unclassified' and not i['actor'] for i in call(path, {})['items'])
        gap = call(path, dict(q='audit.fixture'))
        assert gap['items'] == [] and gap['next']
        assert len(call(path, dict(q='audit.fixture', before=gap['next']))['items']) == 25
    print('Audit: immutable rows, live roles, metadata only, client isolation, legacy data and bounded cursor OK')


def check_git_keys(call, alice, key):
    endpoint = 'git-keys'
    request = dict(title=' Work ', public_key=key.with_suffix('.pub').read_text().strip())
    for token, status in ((None, 401), (fixture['STATIC'], 403)):
        call(endpoint, token=token, status=status)
        call(endpoint, request, status, token=token)
        call(endpoint + '/unknown/remove', method='POST', token=token, status=status)
    call(endpoint, dict(request, public_key=request['public_key'] + '\nsecond'), 400, token=alice)
    api(endpoint, dict(request, public_key='x' * 16384), alice, 413)
    api(endpoint, dict(request, user_id='admin'), alice, 422)
    call(endpoint, request, 201, token=alice)
    call(endpoint, request, 409)
    assert not call(endpoint)['items']
    item, = call(endpoint, token=alice)['items']
    assert item['title'] == 'Work' and re.fullmatch(r'SHA256:[A-Za-z0-9+/]{43}', item['fingerprint'])
    remove = endpoint + '/' + item['id'] + '/remove'
    call(remove, method='POST', status=404)
    with closing(sqlite3.connect(key.parent / 'jewel.db')) as db:
        db.execute("""CREATE TRIGGER fail_git_key BEFORE INSERT ON audit_log WHEN NEW.event->>'$.kind' LIKE 'git.key.%'
                      BEGIN SELECT RAISE(ABORT,'test'); END""")
        try:
            api(remove, token=alice, status=500, method='POST')
            assert call(endpoint, token=alice)['items'] == [item]
        finally:
            db.execute('DROP TRIGGER fail_git_key')
    call(remove, method='POST', status=204, token=alice)
    call(remove, method='POST', status=404, token=alice)
    assert not call(endpoint, token=alice)['items']
    print('Git public keys: ownership, duplicate, request limit, audit rollback and removal OK')


def check_vault(call, spec, alice, key, extra_secrets):
    schema = spec['components']['schemas']['KeyInput']
    variant, = [item for item in schema['oneOf'] if 'private_key' in item['properties']]
    assert all(variant['properties'][field]['writeOnly'] for field in ('private_key', 'passphrase'))
    assert all(item['additionalProperties'] is False for item in schema['oneOf'])
    assert call('ssh-keys', token=alice) == {'enabled': True, 'items': []}
    call('ssh-keys', token=fixture['STATIC'], status=403)
    generate = dict(method='generate', title='machine')
    call('ssh-keys', generate, 403, token=fixture['STATIC'])
    api('ssh-keys', dict(generate, private_key='extra'), alice, 422)
    api('ssh-keys', dict(method='import', title='missing'), alice, 422)
    call('ssh-keys', dict(generate, title='  '), 400, token=alice)
    generated = call('ssh-keys', generate, 201, token=alice)
    assert generated['public_key'].startswith('ssh-ed25519 ')
    call('ssh-keys', generate, 409, token=alice)
    assert call('ssh-keys', token=alice)['items'] == [generated]
    assert not call('ssh-keys')['items']
    remove = 'ssh-keys/' + generated['id'] + '/remove'
    with closing(sqlite3.connect(key.parent / 'jewel.db')) as db:
        db.execute("""CREATE TRIGGER fail_vault BEFORE INSERT ON audit_log WHEN NEW.event->>'$.kind' LIKE 'ssh.key.%'
                      BEGIN SELECT RAISE(ABORT,'test'); END""")
        try:
            api('ssh-keys', dict(generate, title='rollback'), alice, 500)
            api(remove, token=alice, status=500, method='POST')
            assert call('ssh-keys', token=alice)['items'] == [generated]
        finally:
            db.execute('DROP TRIGGER fail_vault')
    call(remove, status=403, method='POST', token=fixture['STATIC'])
    assert call(remove, status=404, method='POST')['error'] == 'ssh_key_missing'
    assert call(remove, token=alice, method='POST') == {'removed': True}
    call(remove, status=404, method='POST', token=alice)
    private = key.read_text()
    extra_secrets.append(private.splitlines()[-3])
    imported = call('ssh-keys', dict(method='import', title='machine', private_key=private, passphrase=None), 201)
    assert set(imported) == set(generated) == {'id', 'title', 'fingerprint', 'public_key', 'created_at'}
    assert imported['public_key'].split() == key.with_suffix('.pub').read_text().split()[:2]
    assert call('ssh-keys')['items'] == [imported]
    call('ssh-keys', dict(method='import', title='other', private_key=private), 409)
    call('ssh-keys/' + imported['id'] + '/remove', method='POST')
    assert not call('ssh-keys')['items']
    with closing(sqlite3.connect(key.parent / 'jewel.db')) as db:
        events = [json.loads(row[0]) for row in db.execute(
            "SELECT event FROM audit_log WHERE event->>'$.kind' LIKE 'ssh.key.%' ORDER BY id")]
        assert all(set(ev) == {'actor', 'kind', 'key_id'} for ev in events)
        assert [(ev['kind'], ev['key_id']) for ev in events] == [
            (kind, row['id']) for row in (generated, imported) for kind in ('ssh.key.add', 'ssh.key.remove')]
    print('SSH vault: ownership, import, generation, audit rollback and redaction OK')


def check_auto_merge(call, admin, member, directory, task, bindings, repo):
    created = call('task-runs', dict(task=dict(task, merge_policy='auto'), request_id=secrets.token_hex(16),
                                     preview=dict(repository_id=repo, default_branch='main', models=bindings)), 201)
    run = created['id']
    url = 'runs/'+run+'/auto-merge'
    data = dict(command=['python3', 'required.py'], held=True, confirm=True)
    for token, status in [(None, 401), (fixture['STATIC'], 403), (member, 403)]:
        call(url, status=status, token=token)
        call(url, data, status, token=token)
    call('runs/missing/auto-merge', status=404)
    call(url, dict(data, confirm=False), 400)
    for cmd in [[' '], ['__jewel_checkout__'], ['test', '\0'], ['界'*1366]]:
        call(url, dict(data, command=cmd), 400)
    for cmd in [[], ['x']*65]:
        api(url, dict(data, command=cmd), admin, 400)
    api(url, dict(data, actor='other'), admin, 422)
    api(url, dict(data, command=['x'*32768]), admin, 413)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.executescript('''CREATE TRIGGER reject_confirmation BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='merge.confirmed' BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        api(url, data, admin, 500)
        db.executescript('DROP TRIGGER reject_confirmation;')
        assert call(url) == dict(run_id=run, configuration=None)
        saved = call(url, data, 201)
        assert saved == dict(run_id=run, configuration=dict(command=data['command'], held=True))
        call(url, dict(data, held=False), 409)
        assert call(url) == saved
        event, = db.execute("SELECT event FROM audit_log WHERE event->>'$.event'='merge.confirmed' AND event->>'$.run_id'=?", (run,))
        assert 'required.py' not in event[0] and json.loads(event[0])['held']
    print('Auto merge: live admin, immutable command, request limits and atomic confirmation OK')


def check_run_control(call, admin, member, task, directory):
    run = call('tasks/'+task['id']+'/runs', {}, 201)
    path = 'runs/'+run['id']
    change, step = path+'/transition', path+'/workflow'
    assert run['state_version'] == 0 and call(path)['can_control']
    for url, data, limit in [(change, dict(state='Queued'), 16384), (step, {}, 4096)]:
        call(url, data, 401, token=None)
        call(url, data, 403, token=member)
        for value in (None, -1, '0', True):
            api(url, dict(data, expected_version=value), admin, 422)
        api(url, dict(data, expected_verison=0), admin, 422)
        api(url, dict(data, message='x'*limit), admin, 413)
    assert call(change, dict(state='Queued', actor='forged', expected_version=0))['state_version'] == 1
    assert call(step, dict(expected_version=0), 409)['error'] == 'run_changed'
    assert call(change, dict(state='Paused', expected_version=1))['state'] == 'Paused'
    assert call(path)['can_resume']
    assert call(change, dict(state='Queued'), token=fixture['STATIC'])['state_version'] == 3
    assert call(change, dict(state='Cancelled', expected_version=1), 409)['error'] == 'run_changed'
    for version, state in enumerate(['Planning', 'Working', 'PrCreated', 'Reviewing', 'Approved', 'Merging',
                                     'Merged', 'Deploying', 'Verifying', 'VerifyFailed', 'RollingBack'], 3):
        data = dict(expected_version=version)
        if state == 'Approved':
            call(step, data, 400)
            data['action'] = 'approve'
        elif state == 'Merging':
            if task['merge_policy'] != 'auto':
                call(step, data, 400)
            data['human_approved'] = True
        elif state == 'VerifyFailed':
            data['action'] = 'fail-health'
        elif state == 'RollingBack':
            data['action'] = 'rollback'
        receipt = call(step, data, token=fixture['STATIC'] if version == 3 else admin)
        assert (receipt['state'], receipt['state_version']) == (state, version+1)
    receipt = call(step, dict(expected_version=14))
    assert receipt['run']['state'] == 'RolledBack' and receipt['run']['state_version'] == 15
    follow_up = receipt['follow_up_task']
    assert follow_up == call('tasks/'+follow_up['id'])
    assert all(task[k] == follow_up[k] for k in ('merge_policy', 'max_rework', 'repository_id'))
    call(step, {}, 409)
    # This is a literal SQLite column. Decoding the second value as JSON
    # would turn it into Created and permit a transition to Queued.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        def snapshot():
            return (db.execute('SELECT state,state_version FROM runs WHERE id=?', (run['id'],)).fetchone(),
                    db.execute('SELECT count(*) FROM run_events WHERE run_id=?', (run['id'],)).fetchone(),
                    db.execute("SELECT count(*) FROM audit_log WHERE event->>'$.run_id'=?", (run['id'],)).fetchone())

        def deliveries():
            return db.execute("SELECT seq FROM webhook_deliveries WHERE event='run' AND payload->>'$.id'=? ORDER BY seq",
                              (run['id'],)).fetchall()

        queued = deliveries()
        assert queued
        for invalid in ('corrupt-'+secrets.token_hex(16), r'\u0043reated', b'Created'):
            with db:
                db.execute('UPDATE runs SET state=? WHERE id=?', (invalid, run['id']))
                db.execute("INSERT INTO notification_items(kind,resource) VALUES('run',?)", (run['id'],))
            before = snapshot()
            for url, body in ((path, None), (change, dict(state='Queued')), (step, {})):
                problem = call(url, body, 500, token=admin)
                assert problem['code'] == 'internal_server_error' and str(invalid) not in str(problem)
            assert snapshot() == before and deliveries() == queued
            for token in (admin, member, fixture['STATIC']):
                listing, view = call('runs', token=token), call('bootstrap', token=token)
                assert listing['items'] == view['runs']
                assert all(row['id'] != run['id'] for row in listing['items'])
                assert listing.get('omitted', 0) == view.get('omittedRuns', 0) == int(token != member)
                assert str(invalid) not in str(view)
            assert not any(n['resource'] == run['id'] for n in call('notifications')['items'])
            call(path, status=403, token=member)
            call(change, dict(state='Queued'), 403, token=member)
        with db:
            db.execute("UPDATE runs SET state='RolledBack' WHERE id=?", (run['id'],))
        assert call(path)['state'] == 'RolledBack' and 'omittedRuns' not in call('bootstrap')
        assert len(deliveries()) == len(queued) + 1 and 'omitted' not in call('runs')
    print('Run controls: versions, authorization, rollback, corrupt state isolation and outbox filtering OK')


def check_handoff(call, directory, admin, member, task):
    run = call('tasks/'+task['id']+'/runs', {}, 201)['id']
    path = 'runs/'+run
    lease, guide = path+'/takeover', path+'/guidance'
    release, give_back = lease+'/release', lease+'/return'
    call(lease, status=401, token=None)
    call(lease, status=403, token=member)
    assert call(lease) == {'takeover': None}
    message = dict(attempt=secrets.token_hex(16), role='coder', text='Check edge cases', request_id=secrets.token_hex(16))
    for url, data, limit in [(lease, {}, 4096), (release, dict(takeover_id='x', reason='stop'), 16384),
                             (give_back, dict(takeover_id='x'), 256*1024), (guide, message, 8192)]:
        for token, status in [(None, 401), (member, 403), (fixture['STATIC'], 403)]:
            call(url, data, status, token=token)
        api(url, dict(data, unexpected=True), admin, 422)
        api(url, dict(data, payload='x'*limit), admin, 413)
    call(path+'/transition', dict(state='Queued'))
    old = call(path)['takeover_preview']
    assert old['state_version'] == 1
    for state in ('Paused', 'Queued'):
        call(path+'/transition', dict(state=state))
    assert call(lease, dict(expected=old), 409)['error'] == 'takeover_changed'
    for value in (None, dict(old, state_version=None), dict(old, state_version=-1), dict(old, extra=True)):
        api(lease, dict(expected=value), admin, 422)
    call(lease, dict(holder='someone'), 403)
    api(lease, dict(lease_seconds=86401), admin, 400)
    first = call(lease, dict(expected=call(path)['takeover_preview'], lease_seconds=90), 201)
    assert first == call(lease, token=fixture['STATIC']) and first['takeover']['holder'] == 'admin'
    assert first['takeover']['status'] == 'active' and call(path)['state'] == 'Paused'
    reason = dict(takeover_id=first['takeover']['id'], reason='review locally')
    call(release, dict(reason, reason=' '), 400)
    assert call(release, reason)['takeover']['status'] == 'released'
    assert call(path)['state'] == 'Paused'
    legacy = call(path)['takeover_preview']
    del legacy['state_version']
    second = call(lease, dict(expected=legacy), 201)['takeover']
    checkout = dict(takeover_id=second['id'], attempt='missing')
    for action, data, limit in [('list', dict(path=''), 16384), ('file', dict(path='test.py', compare=True), 1024*1024),
                                ('commit', dict(base='a'*40, files={'test.py': 'b'*64}, message='Check'), 256*1024)]:
        endpoint = lease+'/'+action
        body = dict(checkout, **data)
        for token, status in [(None, 401), (member, 403), (fixture['STATIC'], 403)]:
            call(endpoint, body, status, token=token)
        assert call(endpoint, body, 409)['error'] == 'workspace_changed'
        api(endpoint, dict(body, holder='admin'), admin, 422)
        api(endpoint, dict(body, attempt='x'*limit), admin, 413)
    call(lease+'/file', dict(checkout, path='test.py', content='x'), 422)
    call(lease+'/list', dict(checkout, path='.git'), 422)
    assert call(lease) == {'takeover': second}
    call(release, reason, 409)
    current = call(path)['takeover_preview']
    request = dict(takeover_id=second['id'], note='检查完成', commit_id='unverified', expected=current)
    call(give_back, dict(request, holder='someone'), 403)
    call(give_back, dict(request, expected=dict(current, return_state='Queued')), 409)
    api(give_back, dict(request, expected=None), admin, 422)
    returned = call(give_back, request)['takeover']
    assert returned['id'] == second['id'] and returned['status'] == 'returned' and returned['note'] == request['note']
    assert 'workspace_attempt' not in returned and call(path)['state'] == 'Working'
    call(give_back, request, 409)
    call(guide, message, 409)
    # Only the dispatch assignment is a fixture; use a pending worker with no SSH connection.
    worker, = call('servers')['items']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute("""INSERT INTO agent_dispatch(run_id,phase,worker,attempt,expires)
                      VALUES(?,'running',?,?,datetime('now','+120 seconds'))""", (run, worker['id'], message['attempt']))
    call(guide, dict(message, text='a\nb'), 400)
    sent = call(guide, message, 202)
    assert sent['sequence'] > 0 and call(guide, message, 202) == sent
    call(guide, dict(message, text='changed'), 409)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('DELETE FROM agent_dispatch WHERE run_id=?', (run,))
    assert call(guide, message, 202) == sent
    call(guide, dict(message, request_id=secrets.token_hex(16)), 409)
    print('Handoff: versioned previews, exact receipts, forced release, stale lease and guidance replay OK')


def check_pull_checks(call, admin, member, run, path, target, directory):
    code = 'repositories/admin/triggers/'
    call(code+'branches', dict(name='proposal'), 201)
    source = call(code+'commit', dict(branch='proposal', expected_head=target, message='Proposal',
                  changes=[dict(path='example.txt', content='new\n', create_only=True)]), 201)['commit_id']
    pull = call('pull-requests', dict(owner='admin', repository='triggers', title='Check proposal',
                                      source_branch='proposal'), 201)
    url = 'pull-requests/'+pull['id']+'/checks'
    pool = 'pull-requests/'+pull['id']+'/merge-pool'
    call(pool, status=403, token=member)
    call('pull-requests/missing/merge-pool', status=404)
    assert call(pool) == call(pool, token=fixture['STATIC']) == dict(pr_id=pull['id'], run_id=None, candidate=None)
    watch = url+'/watch'
    view = call(url)
    assert view['dispatch'] == 'select_run' and view['runs'][0]['id'] == run and view['watch'] is None
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        state, = db.execute('SELECT state FROM runs WHERE id=?', (run,)).fetchone()
        with db:
            db.execute('UPDATE runs SET state=? WHERE id=?', (r'\u0043reated', run))
        missing = call(url)
        assert missing['dispatch'] == 'unlinked' and 'runs' not in missing
        with db:
            db.execute('UPDATE runs SET state=? WHERE id=?', (state, run))
        assert call(url)['runs'] == view['runs']
    definition, = [w for w in view['workflows'] if w['path'] == path and w['matches']]
    assert view['pr_id'] == pull['id'] and definition['jobs'] == 1
    assert call(url, token=fixture['STATIC'])['dispatch'] == 'unlinked'
    call(url+'?extra=true', status=400)
    request = dict(run_id=run, path=path, source_oid=source, target_oid=target, expected_revision=pull['edit_revision'])
    for route in (url, watch):
        for token, status in [(None, 401), (member, 403), (fixture['STATIC'], 403)]:
            if route == watch or token != fixture['STATIC']:
                call(route, status=status, token=token)
            call(route, request, status, token=token)
        call(route, dict(request, expected_revision=1), 409)
        call(route, dict(request, source_oid=target), 409)
        call(route, dict(request, path='x'*16384), 413)
        api(route, dict(request, actor='other'), admin, 422)
    receipt = call(url, request, 201)
    for key in ('pr_id', 'source_oid', 'target_oid', 'edit_revision'):
        assert receipt[key] == view[key]
    job, = receipt['items']
    assert receipt['workflow'] == job['workflow_name'] == path and job['run_id'] == run
    call(url, request, 409)
    saved = call(watch, request, 201)
    assert saved['pr_id'] == pull['id'] and saved['run_id'] == run and saved['path'] == path
    assert saved['digest'] == definition['digest']
    assert not {'actor', 'delegated_by', 'generation'}.intersection(saved)
    call(watch, request, 409)
    assert call(watch)['watch']['id'] == saved['id']
    results = call(url+'?results_only=true')
    assert 'runs' not in results and results['workflows'] == [] and results['watch']['id'] == saved['id']
    assert [row['job_id'] for row in results['items']] == [job['id']]
    stop = watch+'/'+saved['id']+'/stop'
    for token, status in [(None, 401), (member, 403), (fixture['STATIC'], 403)]:
        call(stop, method='POST', status=status, token=token)
    assert call(stop, method='POST') == dict(stopped=True, pr_id=pull['id'], watch_id=saved['id'])
    call(stop, method='POST', status=404)
    assert call(watch) == {'watch': None}
    preview = 'jobs/' + job['id'] + '/check-preview'
    for token, status in ((None, 401), (member, 403), (fixture['STATIC'], 403)):
        for route in (preview, 'jobs/missing/check-preview'):
            call(route, token=token, status=status)
    call('jobs/missing/check-preview', status=404)
    call(preview, status=404)
    # Use the real checkout pair and dispatched check. Simulate only the
    # successful worker and its log segments in this isolated controller.
    html = '<main>检查</main>'
    worker = str(uuid4())
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.execute('PRAGMA foreign_keys=ON')
        with db:
            db.execute("""INSERT INTO servers(id,name,host,port,user,role,region)
                          VALUES(?,'preview','unused.invalid',22,'demo','worker','test')""", (worker,))
            db.execute("""UPDATE jobs SET state='succeeded',attempts=1,runner_server_id=?,
                          started_at=CURRENT_TIMESTAMP,finished_at=CURRENT_TIMESTAMP WHERE id=?""", (worker, job['id']))
            db.execute("""INSERT INTO job_attempts(job_id,attempt,server_id,name,role,claimed_at,ended_at,state)
                          VALUES(?,1,?,'preview','worker',unixepoch(),unixepoch(),'succeeded')""", (job['id'], worker))
            db.executemany("INSERT INTO job_logs(job_id,sequence,stream,content,attempt) VALUES(?,?,'stdout',?,1)",
                           [(job['id'], 0, 'ok\nJEWEL_PRE'), (job['id'], 1, 'VIEW_HTML '+html+'\n')])
    expected = dict(job_id=job['id'], run_id=run, state_version=call('jobs/'+job['id'])['state_version'],
                    attempt=1, pr_id=pull['id'], source_oid=source, target_oid=target, html=html)
    assert call(preview) == expected
    req = Request(api.__globals__['base']+'/api/v1/'+preview, headers={'Authorization': 'Bearer '+admin})
    with urlopen(req, timeout=5) as response:
        assert response.headers['Cache-Control'] == 'private, no-store'
        assert response.headers.get_content_type() == 'application/json' and json.load(response) == expected
    call(preview, token=member, status=403)
    # Leave the immutable assignment intact, but remove the disposable worker
    # before the empty-pool checks. A stale assignment alone cannot expose HTML.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.execute('PRAGMA foreign_keys=ON')
        with db:
            db.execute('UPDATE jobs SET runner_server_id=NULL WHERE id=?', (job['id'],))
            db.execute('DELETE FROM servers WHERE id=?', (worker,))
    call(preview, status=404)
    print('Check preview: human session, exact PR pair, private JSON and split worker output OK')
    print('PR checks: target discovery, exact pair, dispatch, delegated visibility and watch receipts OK')


def check_workflow_triggers(call, directory, admin, member, replay):
    call('repositories', dict(owner='admin', name='triggers'), 201)
    task = call('tasks', dict(owner='admin', repository='triggers', title='Authorize triggers'), 201)['id']
    run = call('tasks/'+task+'/runs', {}, 201)['id']
    root = 'runs/'+run+'/'
    assert call(root+'jobs') == dict(items=[])
    assert call(root+'jobs?limit=25') == dict(items=[], counts={}, queued=False, workers=[], newer=False,
                                             older=False, missing=False)
    path = '.jewel/workflows/trigger.yml'
    cron = '13 04 * * *'
    definition = (f"on:\n  workflow_dispatch:\n  jewel.run:\n  pull_request:\n  push:\n  schedule:\n    - cron: '{cron}'\n"
                  'jobs:\n  verify:\n    steps:\n      - run: echo ok\n')
    bad = '.jewel/workflows/bad.yml'
    change = dict(branch='main', expected_head='', initialize=True, message='Verify triggers',
                  changes=[dict(path=path, content=definition, create_only=True),
                           dict(path=bad, content='jobs: [', create_only=True)])
    oid = call('repositories/admin/triggers/commit', change, 201)['commit_id']
    repo = directory/'repos'/'admin'/'triggers.git'
    target = dict(branch='main', revision=oid, path=path)
    for name, key, request in [('schedules', 'schedules', target), ('pushes', 'grants', dict(target, watch='topic'))]:
        url = root + name
        call('runs/missing/'+name, status=404)
        preview = call(url)
        assert preview[key] == [] and preview['revision'] == oid
        invalid, valid = sorted(preview['items'], key=lambda row: row['path'])
        assert invalid['path'] == bad and invalid['reason']
        assert valid == dict(path=path, jobs=1, **({'cron': cron} if name == 'schedules' else {}))
        call(url, dict(request, path=bad), 400)
        call(url, dict(request, path='missing'), 404)
        call(url, dict(request, revision='0'*40), 409)
        call(url, dict(request, branch='a'*16384), 413)
        api(url, dict(request, actor='forged'), admin, 422)
        if name == 'pushes':
            call(url, dict(request, watch='main'), 400)
        saved = call(url, request, 201)
        assert saved['run_id'] == run and all(saved[k] == v for k, v in request.items())
        assert call(url)[key] == [saved]
        call(url, request, 409)
        stop = url+'/'+saved['id']+'/stop'
        for token, status in ((None, 401), (member, 403), (fixture['STATIC'], 403)):
            call(url, token=token, status=status)
            call(url, request, status, token=token)
            call(stop, method='POST', status=status, token=token)
        # A disappeared default ref must never prevent stopping an existing trigger.
        ref = ['git', '-C', repo, 'update-ref']
        subprocess.run([*ref, '-d', 'refs/heads/main', oid], check=True, timeout=10)
        try:
            assert call(url) == {'items': [], 'unavailable': True, key: [saved]}
            assert call(stop, method='POST') == {'stopped': True}
            call(stop, method='POST', status=404)
        finally:
            subprocess.run([*ref, 'refs/heads/main', oid, '0'*40], check=True, timeout=10)
        assert call(url) == preview
    print('Workflow triggers: exact revisions, UTC timers, push grants, unavailable Git and stop receipts OK')
    url = root+'workflows'
    preview = call(url)
    assert preview == call(url+'?event=workflow_dispatch') == call(url+'?event=jewel.run')
    assert preview['branch'] == 'main' and preview['revision'] == oid
    invalid, valid = sorted(preview['items'], key=lambda row: row['path'])
    assert invalid['path'] == bad and invalid['reason'] and valid == dict(path=path, jobs=1)
    call(url+'?event=push', status=400)
    call(url+'?extra=1', status=400)
    request = dict(target, request_id=secrets.token_hex(16))
    call(url, dict(request, path=bad), 400)
    call(url, dict(request, path='missing'), 404)
    call(url, dict(request, branch='a'*16384), 413)
    call(url, dict(request, revision='0'*40), 409)
    api(url, dict(request, request_id='bad'), admin, 400)
    api(url, dict(request, trust_level='postsubmit'), admin, 422)
    receipt = call(url, request, 201)
    job, = receipt['items']
    assert receipt['workflow'] == job['workflow_name'] == path
    assert job['run_id'] == run and job['dispatch_oid'] == oid and job['trust_level'] == 'presubmit'
    for token, status in ((None, 401), (member, 403), (fixture['STATIC'], 403)):
        call(url, token=token, status=status)
        call(url, request, status, token=token)
    call(url, dict(request, path=bad), 409)
    # The authorization is live, but replay is independent of the current default tip.
    subprocess.run([*ref, '-d', 'refs/heads/main', oid], check=True, timeout=10)
    try:
        call(url, status=404)
        assert call(url, request, 201)['items'][0]['id'] == job['id']
        call(url, dict(request, request_id=secrets.token_hex(16)), 404)
    finally:
        subprocess.run([*ref, 'refs/heads/main', oid, '0'*40], check=True, timeout=10)
    print('Manual workflows: preview events, immutable job identity, authorization and replay without Git OK')
    replay(run, job['id'], member)
    check_job_controls(call, run, job, admin, member)
    check_pull_checks(call, admin, member, run, path, oid, directory)


def check_checkpoints(call, directory, run, other, admin, member, revoked):
    repo = directory/'repos'/'admin'/'demo.git'

    def git(*args):
        return subprocess.check_output(['git', '-C', repo, *args], text=True, timeout=10).strip()

    business = git('rev-parse', 'refs/heads/main')
    branch = 'refs/heads/agent/' + run
    git('update-ref', branch, business, '')
    path = f'runs/{run}/checkpoints'
    history = path + '/history'
    assert call(history) == dict(run_id=run, head=None, items=[])
    call(f'{history}?head={business}&offset=0', status=404)

    def bundle(run_id, plan=fixture['STATIC']):
        usage = dict(input_tokens=3, output_tokens=4)
        transcript = ''.join(json.dumps(dict(kind=k, run_id=run_id, data=d)) + '\n' for k, d in (
            ('run.started', dict(prompt='test')), ('message', dict(text='done')),
            ('run.finished', dict(steps=1, usage=usage))))
        files = {'transcript.ndjson': transcript, 'tools.ndjson': 'discard', 'plan.md': plan,
                 'manifest.json': json.dumps(dict(run_id=run_id, role='coder')), 'usage.json': json.dumps(usage)}
        return dict(business_commit=business, files=[dict(path=k, content=v) for k, v in files.items()])

    body = bundle(run)
    api(path, dict(body, files=body['files'][:-1]), admin, 422)
    check_outer_limit(path, admin)
    call(path, dict(body, files=[body['files'][0]]*5), 422)
    call(path, dict(body, business_commit='0'*len(business)), 409)
    call(history+'?limit=-1', status=400)
    call(path+'/HEAD', status=400)
    call(path+'/'+business, status=404)
    first = call(path, body, 201)
    ref = 'refs/jewel/runs/' + run
    assert first == dict(ref_name=ref, commit_id=git('rev-parse', ref), previous_commit=None)
    old = first['commit_id']
    call(path, body, 409)
    replay = path + '/' + old
    value = call(replay)
    assert value == call(replay, token=fixture['STATIC'])
    assert (value['run_id'], value['commit']) == (run, old)
    saved = value['files']
    assert set(saved) == {f['path'] for f in body['files']}
    assert saved['plan.md'] == '[REDACTED]' and saved['tools.ndjson'] == ''
    assert json.loads(saved['manifest.json']) == dict(run_id=run, business_commit=business, role='coder', redactions=1)
    for token, status in [(None, 401), (member, 403), (revoked, 401)]:
        call(history, token=token, status=status)
        call(replay, token=token, status=status)
        call(path, body, status, token=token)
    with closing(sqlite3.connect(directory/'jewel.db')) as db:
        def records():
            events = [json.loads(row[0]) for row in db.execute(
                "SELECT message FROM run_events WHERE run_id=? AND message LIKE '%checkpoint.appended%' ORDER BY sequence", (run,))]
            audit = [json.loads(row[0]) for row in db.execute(
                "SELECT event FROM audit_log WHERE event->>'$.kind'='checkpoint.appended' AND event->>'$.run_id'=? ORDER BY id", (run,))]
            actors = [row.pop('actor') for row in audit]
            assert events == audit
            return [row['checkpoint'] for row in events], actors

        owner = call('auth/me')['identity']['user']['id']
        assert records() == ([old], [owner])
        db.executescript("""CREATE TRIGGER fail_checkpoint BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.kind'='checkpoint.appended' BEGIN SELECT RAISE(ABORT,'audit'); END;""")
        call(path, dict(body, expected_commit=old), 500, token=fixture['STATIC'])
        new = git('rev-parse', ref)
        assert new != old and git('rev-parse', new+'^') == old
        assert records() == ([old], [owner])
        assert db.execute('SELECT run_id,previous_commit,checkpoint FROM checkpoint_intents').fetchall() == [(run, old, new)]
        call(path, dict(body, expected_commit=new), 409)
        db.executescript('DROP TRIGGER fail_checkpoint;')
        Forge.restart()
        assert records() == ([old, new], [owner, 'api-token'])
        assert not db.execute('SELECT 1 FROM checkpoint_intents').fetchall()
        # A crash before Git commit must never publish or invent an event.
        db.execute("""INSERT INTO checkpoint_intents(attempt,run_id,repository_id,actor,business_commit,previous_commit,checkpoint,redactions)
            SELECT 'aborted',?,id,'api-token',?,?,?,0 FROM repositories WHERE owner='admin' AND name='demo'""", (run, business, new, old))
        db.commit()
        Forge.restart()
        assert not db.execute('SELECT 1 FROM checkpoint_intents').fetchall()
        assert records() == ([old, new], [owner, 'api-token'])
        # A different ref tip is ambiguous. Preserve evidence, block appends,
        # and leave both Git and the audit trail alone until it is resolved.
        db.execute("""INSERT INTO checkpoint_intents(attempt,run_id,repository_id,actor,business_commit,previous_commit,checkpoint,redactions)
            SELECT 'ambiguous',?,id,'api-token',?,?,?,0 FROM repositories WHERE owner='admin' AND name='demo'""", (run, business, old, business))
        db.commit()
        Forge.restart()
        assert db.execute('SELECT attempt FROM checkpoint_intents').fetchall() == [('ambiguous',)]
        call(path, dict(body, expected_commit=new), 409)
        assert records() == ([old, new], [owner, 'api-token'])
        db.execute("DELETE FROM checkpoint_intents WHERE attempt='ambiguous'")
        db.commit()
        assert git('rev-parse', branch) == business and git('rev-parse', ref) == new

    page = call(history, token=fixture['STATIC'])
    items = page['items']
    assert page == dict(run_id=run, head=new, items=items) and [r['id'] for r in items] == [new, old]
    assert call(history+'?limit=2') == call(history+'?limit=101') == page
    start = call(history+'?limit=1')
    assert start == dict(page, items=items[:1], next_offset=1) and type(start['next_offset']) is int
    assert call(history+'?limit=0') == start
    pinned = f"{history}?head={start['head']}&offset="
    continuation = pinned + str(start['next_offset']) + '&limit=1'
    last = dict(page, items=items[1:])
    assert call(continuation) == last
    for token, status in [(None, 401), (member, 403), (revoked, 401)]:
        call(continuation, token=token, status=status)

    # A fresh read advances while both pinned pages and the original replay stay unchanged.
    latest = call(path, dict(bundle(run, 'updated plan'), expected_commit=new), 201)['commit_id']
    assert git('rev-parse', ref) == latest and git('rev-parse', latest+'^') == new
    current = call(history+'?limit=2')
    assert current['head'] == latest and current['next_offset'] == 2
    assert [r['id'] for r in current['items']] == [latest, new]
    middle = dict(run_id=run, head=latest, items=items[:1], next_offset=2)
    assert call(f'{history}?head={latest}&offset=1&limit=1') == middle
    assert call(pinned+'0&limit=1') == start
    assert call(continuation, token=fixture['STATIC']) == last
    for offset in (2, 2147483647):
        assert call(pinned+str(offset)) == dict(page, items=[])

    call(history+'?head='+new, status=400)
    call(history+'?offset=0', status=400)
    for offset in ('', '-1', '%2B1', '%201', '1.0', '1e0', 'x', '2147483648', '18446744073709551616', '1&offset=1'):
        call(pinned+offset, status=400)
    for head in ('', 'HEAD', new[:-1], 'A'*len(new), 'g'+new[1:]):
        call(f'{history}?head={head}&offset=0', status=400)

    other_path = f'runs/{other}/checkpoints'
    other_branch = 'refs/heads/agent/' + other
    git('update-ref', other_branch, business, '')
    try:
        foreign = call(other_path, bundle(other), 201)['commit_id']
        assert call(other_path+'/history')['head'] == git('rev-parse', 'refs/jewel/runs/'+other) == foreign
        for head in (business, foreign):
            call(f'{history}?head={head}&offset=0', status=404)
        call(f'{history}?head={foreign}&offset=0', token=member, status=403)
        call(path+'/'+foreign, status=404)
    finally:
        git('update-ref', '-d', other_branch, business)
    assert call(replay) == value
    print('Checkpoints: pinned pages across appends, private replay, dual CAS, redaction, audit failure and restart OK')


def check_snapshots(call, directory, run, member, revoked):
    content = 'verified\n'
    edit = dict(attempt='first', role='coder', path='a.txt', content=content, base='a'*40,
                ranges=[[1, 1]], sha256=hashlib.sha256(content.encode()).hexdigest())
    patch = dict(role='tester', target_oid='a'*40, source_oid='b'*40,
                 files=[dict(path='test', start=0, additions=1, deletions=0, binary=False)],
                 patch='diff --git a/test b/test\n@@ -0,0 +1 @@\n+test\n')
    with closing(sqlite3.connect(directory/'jewel.db')) as db, db:
        db.execute('PRAGMA foreign_keys=ON')
        seq, = db.execute('SELECT coalesce(max(sequence),0)+1 FROM run_events WHERE run_id=?', (run,)).fetchone()
        for i, kind, data in [(seq, 'tool.result', dict(name='edit', result=dict(path=edit['path'], sha256=edit['sha256']))),
                              (seq+1, 'child.finished', dict(role=patch['role'], patch_ref=patch['source_oid']))]:
            db.execute("INSERT INTO run_events(run_id,sequence,state,message) VALUES(?,?,'Working',?)",
                       (run, i, json.dumps(dict(kind=kind, data=data))))
        db.execute('INSERT INTO edit_snapshots VALUES(?,?,?)', (run, seq, json.dumps(edit)))
        db.execute('INSERT INTO child_diffs VALUES(?,?,?)', (run, seq+1, json.dumps(patch)))
    for path, i, other, value in [('edits', seq, seq+1, edit), ('children/diff', seq+1, seq, patch)]:
        prefix = f'runs/{run}/{path}/'
        url = prefix + str(i)
        assert call(url) == call(url, token=fixture['STATIC']) == value
        for token, status in [(None, 401), (revoked, 401), (member, 403)]:
            call(url, token=token, status=status)
        call(prefix + str(other), status=404)
        call(prefix + 'not-a-number', status=400)
        call(f'runs/missing/{path}/{i}', status=404)
    print('Run evidence: exact event, private responses, role boundaries and stale sessions OK')


def check_dashboard(call, admin, member, pull):
    static = fixture['STATIC']
    for token in (admin, member, static):
        view = call('bootstrap', token=token)
        assert view['status'] == call('status', token=token)
        for name in ('repositories', 'servers', 'models', 'tasks', 'runs', 'pull-requests', 'users', 'organizations'):
            key = 'pullRequests' if name == 'pull-requests' else name
            if token == member and name in ('users', 'organizations'):
                assert view[key] == []
                call(name, status=403, token=token)
            else:
                assert view[key] == call(name, token=token)['items'], name
        if token == static:
            assert view['identity'] is None and view['inbox'] is None and view['servers'] == []
        else:
            assert view['identity']['is_superadmin'] == (token == admin)
            assert view['inbox'] == call('notifications?limit=5', token=token)
    page = call('notifications?page=1&limit=50&unread=true')
    item, = [n for n in page['items'] if n['resource'] == pull]
    receipt = dict(ids=[item['id']])
    for token, status in [(None, 401), (static, 403)]:
        call('notifications', status=status, token=token)
        call('notifications/read', receipt, status, token=token)
    assert call('notifications/read', receipt, token=member) == dict(changed=0)
    assert call('notifications/read', receipt) == dict(changed=1)
    assert call('notifications/read', receipt) == dict(changed=0)
    assert call('bootstrap')['inbox']['unread'] == page['unread'] - 1
    for query in ('limit=51', 'page=0', 'limit=0', 'unknown=1'):
        call('notifications?' + query, status=400)
    for ids in ([], [item['id']]*51, ['g'*32], ['abc']):
        api('notifications/read', dict(ids=ids), admin, 400)
    api('notifications/read', dict(ids=['a'*16384]), admin, 413)
    api('notifications/read', dict(receipt, user='admin'), admin, 422)
    print('Dashboard: live lists, human and automation scope, inbox receipts, limits and isolation OK')


def check_proxy(call, spec, admin, member):
    schemas = spec['components']['schemas']
    detail = schemas['DeploymentDetail']
    fields, = [s for s in detail.get('allOf', [detail]) if 'site_reader' in s.get('properties', {})]
    assert 'site_reader' not in fields.get('required', [])
    reader = Draft202012Validator(spec).evolve(schema=fields['properties']['site_reader'])
    assert reader.is_valid(True) and all(not reader.is_valid(v) for v in (False, 1, 'true', None, {}))
    assert 'certificate' not in schemas['ProxyRoute']['properties']
    for name in ('private_key', 'chain'):
        assert schemas['ProxyApproval']['properties'][name]['writeOnly']
    declaration = Draft202012Validator(spec).evolve(schema=schemas['ProxyDeclaration'])
    entry = dict(host='app.test', port=8080, tls=True)
    assert declaration.is_valid(entry) and declaration.is_valid(dict(entry, dns01=True))
    assert all(not declaration.is_valid(dict(entry, dns01=v)) for v in (False, None, 'true', 1))
    source = Draft202012Validator(schemas['ProxyApproval']['properties']['source'])
    assert source.is_valid('acme-dns01') and not source.is_valid('dns01')
    settings = Draft202012Validator(spec).evolve(schema=schemas['ProxySettings'])
    assert not settings.is_valid({'enabled': True})
    sites = Draft202012Validator(spec).evolve(schema=schemas['DeploymentSites'])
    pins = dict(deployment_id='deployment', run_id='run', server_id='target', revision='a'*40)
    assert sites.is_valid(dict(pins, items=[dict(hostname='app.test', expires=2000000000)]))
    assert not sites.is_valid(dict(pins, items=[dict(hostname='app.test', expires=0)]))
    assert not sites.is_valid(dict(pins, items=[dict(hostname='app.test')]))
    assert call('proxy') == {'enabled': False}
    approval = dict(hostname='app.test', deployment_id='missing', port=8080, source='none')
    change = dict(generation='original', action='disable')
    for token, code in ((None, 401), (fixture['STATIC'], 403), (member, 403), (admin, 503)):
        if token != admin:
            call('proxy', token=token, status=code)
        call('proxy', approval, code, token=token)
        call('proxy/app.test', change, code, token=token)
        call('deployments/missing/expose', token=token, status=code)
        call('deployments/missing/sites', token=token, status=404 if token == admin else code)
    api('proxy', dict(approval, chain='x' * 262144), admin, 413)
    api('proxy/app.test', dict(change, generation='x' * 4096), admin, 413)
    api('proxy/app.test', dict(change, extra=True), admin, 422)
    api('proxy', dict(approval, private_key={'secret': fixture['SECRET']}), admin, 422)
    print('Proxy: disabled receipt, protected declarations, redacted keys, body limits and admin-only writes OK')


def check_deployment_history(call, directory, admin, member, actor, task):
    static = fixture['STATIC']
    assert call('deployments') == {'items': []}
    assert not call('deployments?limit=4')['items']
    # Prepare two held releases in the disposable instance. Neither can be
    # scheduled or contact a server. All decisions go through the HTTP router.
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        with db:
            db.execute("""INSERT INTO servers(id,name,host,port,user,role,region)
                VALUES('target','target','unused.invalid',22,'demo','deploy','test')""")
            for key, state, phase, status in [('a', 'Merged', 'awaiting_approval', 'awaiting_approval'),
                                              ('b', 'Deploying', 'inspection', 'deploying')]:
                db.execute('INSERT INTO runs(id,task_id,state) VALUES(?,?,?)', ('run-'+key, task, state))
                db.execute("""INSERT INTO deployments(id,run_id,server_id,revision,state,health)
                    VALUES(?,?,'target',?,?,'pending')""", (key, 'run-'+key, key*40, status))
                db.execute("""INSERT INTO run_releases(run_id,server_id,config_digest,deployment_id,phase,require_approval)
                    VALUES(?,'target','digest',?,?,1)""", ('run-'+key, key, phase))
            db.execute("INSERT INTO release_port_reports VALUES('b',1,1,0)")
            db.execute("""INSERT INTO release_transfers(deployment_id,digest,total,confirmed,resumed_at,manifests)
                VALUES('b','test',50,50,0,1)""")
        assert call('deployments', token=member) == {'items': []}
        call('deployments/b', status=404, token=member)
        with db:
            db.execute("INSERT INTO server_grants VALUES('target',?,0,1,0,0)", (actor,))
        for token in (admin, member, static):
            full = call('deployments', token=token)['items']
            assert [row['id'] for row in full] == ['b', 'a']
            assert all((row['run_id'] is None) == (token == member) for row in full)
            view = call('bootstrap', token=token)
            page = call('deployments?limit=1', token=token)
            assert view['deployments'] == full and page['items'] == full[:1] and page['older']
            assert view['deploymentCounts'] == page['counts'] == dict(total=2, finished=0, succeeded=0)
            assert call('deployments?before=b', token=token)['items'] == full[1:]
            assert call('deployments?after=a', token=token)['items'] == full[:1]
            assert call('deployments?before=gone', token=token)['missing']
            item = call('deployments/b', token=token)
            assert 'site_reader' not in item
            assert item['run_id'] == full[0]['run_id'] and item['transfer']['confirmed'] == 50
            assert item['port_audit'] == dict(block=True, complete=True, exposed=0)
        for query in ('limit=0', 'limit=101', 'before=b&after=a', 'after=', 'unknown=1',
                      'outcome=', 'outcome=deploying', 'outcome=failed&outcome=succeeded',
                      'prefix=', 'prefix=a&prefix=b', 'prefix=+a', 'prefix=a+', 'prefix=a%00b',
                      'prefix=' + '%E7%95%8C' * 43):
            call('deployments?' + query, status=400)
        for key, action, fields, state in [('a', 'decision', dict(decision='reject'), 'rejected'),
                                           ('b', 'inspection', dict(reason='verified target'), 'failed')]:
            path = 'deployments/' + key
            endpoint = path + '/' + action
            body = dict(fields, server_id='target', revision=key*40, confirm=True)
            for token, status in [(None, 401), (member, 403), (static, 403)]:
                call(endpoint, body, status, token=token)
            api(endpoint, dict(body, padding='x'*16384), admin, 413)
            api(endpoint, dict(body, actor='admin'), admin, 422)
            call(endpoint, dict(body, confirm=False), 400)
            call(endpoint, dict(body, revision='stale'), 409)
            call(endpoint, dict(body, server_id='wrong'), 409)
            if action == 'inspection':
                call(endpoint, dict(body, reason='界'*667), 400)
            before = call(path)
            db.executescript("""CREATE TRIGGER fail_decision BEFORE INSERT ON audit_log
                WHEN NEW.event->>'$.event' IN ('release.inspected','release.rejected')
                BEGIN SELECT RAISE(ABORT,'fixture'); END;""")
            api(endpoint, body, admin, 500)
            assert call(path) == before
            db.executescript('DROP TRIGGER fail_decision;')
            receipt = call(endpoint, body)
            assert receipt == call(path) and receipt['state'] == state and receipt['release_phase'] == 'finished'
            call(endpoint, body, 409)
        assert call('runs/run-b')['state'] == 'NeedsHuman'
        empty = dict(items=[], counts=dict(total=0, finished=0, succeeded=0), older=False, newer=False, missing=False)
        call('deployments?outcome=failed', token=None, status=401)
        for query in ('prefix=%25', 'prefix=_', 'prefix=' + '%E7%95%8C' * 42 + 'ab',
                      'outcome=rolled_back', 'outcome=succeeded', 'prefix=aa&outcome=failed'):
            assert call('deployments?' + query) == empty
        for token in (admin, member, static):
            rows = call('deployments', token=token)['items']
            failed = dict(empty, items=rows[:1], counts=dict(total=1, finished=1, succeeded=0))
            assert failed['items'][0]['id'] == 'b'
            assert call('deployments?outcome=failed', token=token) == failed
            assert call('deployments?prefix=BB&outcome=failed', token=token) == failed
            assert call('deployments?prefix=RUN-B', token=token) == (empty if token == member else failed)
            # A cursor outside the matching set has the same semantics as an unknown one.
            for cursor in ('a', 'gone'):
                assert call('deployments?outcome=failed&before=' + cursor, token=token) == dict(failed, missing=True)
            assert call('bootstrap', token=token)['deploymentCounts'] == dict(total=2, finished=1, succeeded=0)
        assert call('deployments?prefix=run-&before=b', token=member) == dict(empty, missing=True)
        assert call('deployments?prefix=run-&before=b')['items'] == call('deployments?prefix=aa')['items']
        # Use the actual task created by the inspection transaction. The
        # deployment history grant above must not authorize an investigation.
        endpoint = 'deployments/b/follow-up'
        call('deployments/a/follow-up', status=404)
        call('deployments/b/sites', status=404)
        call('deployments/b/sites', token=member, status=403)
        call('deployments/missing/follow-up', status=404)
        preview = call(endpoint)
        follow_up = call('runs/run-b/release')['follow_up_task_id']
        linked = call('tasks/'+follow_up)
        assert preview == dict(deployment_id='b', run_id='run-b', server_id='target', revision='b'*40,
                               task_id=follow_up, repository_owner=linked['repository_owner'],
                               repository_name=linked['repository_name'], result='Failed',
                               rollback_revision=None, investigation_run_id=None)
        pin = {key: preview[key] for key in ('run_id', 'server_id', 'revision', 'task_id')}
        confirm = dict(pin, confirm=True)
        for token, status in [(None, 401), (member, 403), (static, 403)]:
            call(endpoint, token=token, status=status)
            call(endpoint, confirm, status, token=token)
        api(endpoint, dict(confirm, padding='x'*4096), admin, 413)
        api(endpoint, dict(confirm, actor='admin'), admin, 422)
        api(endpoint, pin, admin, 422)
        call(endpoint, dict(pin, confirm=False), 400)
        for key in pin:
            call(endpoint, {**confirm, key: 'stale'}, 409)
        db.executescript("""CREATE TRIGGER reject_investigation BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event' = 'release.investigation_created'
            BEGIN SELECT RAISE(ABORT,'fixture'); END;""")
        api(endpoint, confirm, admin, 500)
        db.executescript('DROP TRIGGER reject_investigation;')
        assert call(endpoint) == preview
        before = call('deployments/b')
        with ThreadPoolExecutor(max_workers=2) as pool:
            first, other = pool.map(lambda _: api(endpoint, confirm, admin, 200), range(2))
        investigation = first['investigation_run_id']
        assert investigation and first == other == dict(preview, investigation_run_id=investigation)
        assert call(endpoint, confirm) == call(endpoint) == first
        assert call('deployments/b') == before and call('runs/run-b')['state'] == 'NeedsHuman'
        assert db.execute('SELECT id,state FROM runs WHERE task_id=?', (follow_up,)).fetchall() == [(investigation, 'Created')]
        assert db.execute("SELECT count(*) FROM audit_log WHERE event->>'$.event'='release.investigation_created' "
                          "AND event->>'$.investigation_run_id'=?", (investigation,)).fetchone() == (1,)
        assert not db.execute('SELECT 1 FROM agent_dispatch WHERE run_id=?', (investigation,)).fetchall()
        print('Deployment follow-up: human admin, exact pins, atomic audit and concurrent first Run recovery OK')
        with db:
            db.execute("DELETE FROM server_grants WHERE server_id='target'")
        call('deployments/a', token=member, status=404)
        assert call('deployments?outcome=failed&after=b', token=member) == dict(empty, missing=True)
        assert not call('bootstrap', token=member)['deployments']
    print('Deployment history: scoped filters, cursors, hidden run links, revocation, audited rejection and inspection OK')


def check_release(call, directory, spec, admin, member, model):
    static = fixture['STATIC']
    call('repositories', dict(owner='admin', name='delivery'), 201)
    code = 'repositories/admin/delivery/'
    config = (Path(__file__).parent / 'demo-service/.jewel/jewel.yml').read_text(encoding='utf8')
    change = dict(branch='main', expected_head='', initialize=True, message='Deployment policy',
                  changes=[dict(path='.jewel/jewel.yml', content=config, create_only=True)])
    oid = call(code+'commit', change, 201)['commit_id']
    call(code+'models', dict(coder=model), method='PUT')
    task = call('tasks', dict(owner='admin', repository='delivery', title='Bind target'), 201)['id']
    run = call('tasks/'+task+'/runs', {}, 201)['id']
    path = 'runs/'+run+'/release'
    preview = path+'/preview'
    target = dict(server_id='target')
    for token, status in ((None, 401), (member, 403), (static, 403)):
        call(preview, target, status, token=token)
        call(path, target, status, token=token)
    call(path, status=404)
    call(preview, target, 409)
    schema = Draft202012Validator(spec).evolve(schema=spec['components']['schemas']['BindRelease'])
    assert schema.is_valid(target) and not schema.is_valid(dict(target, expected=None))
    api(path, dict(target, expected=None), admin, 422)
    api(path, dict(server_id='x'*16384), admin, 413)
    api(preview, dict(server_id='x'*4096), admin, 413)
    with closing(sqlite3.connect(directory/'jewel.db')) as db:
        with db:
            db.execute("UPDATE servers SET host_key_confirmed=1,status='ready' WHERE id='target'")
        plan = call(preview, target)
        pin = dict(target, revision=oid, branch='main', config_digest=hashlib.sha256(config.encode()).hexdigest())
        assert plan['expected'] == pin and plan['estimate'] is None and plan['transport'] == 'relay'
        assert plan['strategy'] == 'script' and 'digest_images' not in plan
        assert 'demo-release' not in json.dumps(plan)
        assert call(path, dict(target, expected=dict(pin, revision='a'*40)), 409)['error'] == 'release_preview_changed'
        with db:
            sample = dict(link=dict(rtt_us=200000, bytes_per_second=10000), node=dict(git_build=1))
            db.execute("INSERT OR REPLACE INTO server_probes(server_id,last_probe) VALUES('target',?)", (json.dumps(sample),))
        auto = call(preview, dict(target, transport='auto'))
        estimate = auto['estimate']
        assert estimate['comparison'][auto['transport']]['estimate_ms'] == estimate['estimate_ms']
        git = call(preview, dict(target, transport='git-build'))
        assert git['expected'] == dict(pin, transport='git-build')
        body = dict(target, expected=git['expected'], require_approval=True)
        db.executescript("""CREATE TRIGGER fail_binding BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='release.bound' BEGIN SELECT RAISE(ABORT,'fixture'); END;""")
        api(path, body, admin, 500)
        call(path, status=404)
        assert not db.execute('SELECT 1 FROM release_git_grants WHERE run_id=?', (run,)).fetchone()
        db.executescript('DROP TRIGGER fail_binding;')
        bound = call(path, body)
        assert bound == call(path) == call(path, token=static)
        assert bound['phase'] == 'bound' and bound['require_approval'] and bound['transport'] == 'git-build'
        assert bound['config_digest'] == pin['config_digest'] and bound['run_id'] == run
        call(path, body, 409)
        call(path, token=member, status=403)
        event, = db.execute("SELECT event FROM audit_log WHERE event->>'$.event'='release.bound' AND event->>'$.run_id'=?", (run,))
        assert 'digest_images' not in json.loads(event[0])
    print('Managed release: pinned Git, relay and automatic costs, atomic audit, bounds and automation read OK')
    check_manual_deployment(call, directory, admin, member, run, oid)
    check_digest_release(call, directory, spec, admin, member, config)
    check_rollback_changes(call, directory, member, task, code, oid)


def check_rollback_changes(call, directory, member, task, code, previous):
    # Two visible Git commits, plus the persisted outcome of a node rollback.
    revision = call(code+'commit', dict(branch='comparison', create_from='main', expected_head=previous,
                    message='Change service', changes=[dict(path='health.py', content='pass\n', create_only=True)]),
                    201)['commit_id']
    prior, current, original, run, follow = (str(uuid4()) for _ in range(5))
    pins = dict(deployment_id=current, run_id=run, server_id='target', revision=revision, rollback_revision=previous)
    description = dict(pins, reason='fixture', result='RolledBack', checkpoint_ref='refs/jewel/runs/'+run)
    with closing(sqlite3.connect(directory/'jewel.db')) as db, db:
        db.execute('''INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                      SELECT ?,repository_id,'Investigate failed deployment',?,'single','human_required',max_rework
                      FROM tasks WHERE id=?''', (follow, json.dumps(description), task))
        for deployment, ident, state, oid, outcome, health, rollback, linked in (
                (prior, original, 'Succeeded', previous, 'succeeded', 'healthy', None, None),
                (current, run, 'RolledBack', revision, 'rolled_back', 'failed', previous, follow)):
            db.execute('INSERT INTO runs(id,task_id,state) VALUES(?,?,?)', (ident, task, state))
            db.execute('''INSERT INTO deployments(id,run_id,server_id,revision,state,health,rollback_revision)
                          VALUES(?,?,'target',?,?,?,?)''', (deployment, ident, oid, outcome, health, rollback))
            db.execute('''INSERT INTO run_releases(run_id,server_id,config_digest,deployment_id,phase,follow_up_task_id)
                          VALUES(?,'target','digest',?,'finished',?)''', (ident, deployment, linked))
    endpoint = 'deployments/'+current+'/rollback-changes'
    for token, status in ((None, 401), (member, 403), (fixture['STATIC'], 403)):
        call(endpoint, token=token, status=status)
    call(endpoint+'?revision='+previous, status=400)
    call('deployments/'+prior+'/rollback-changes', status=404)
    assert call(endpoint) == dict(pins, previous_deployment_id=prior, paths=['health.py'])
    assert call('deployments/'+current+'/follow-up')['investigation_run_id'] is None
    print('Rollback comparison: exact Git paths, admin only, no investigation dispatched OK')


def check_digest_release(call, directory, spec, admin, member, legacy):
    owner = call('auth/me', token=member)['identity']['user']
    project = dict(owner=owner['username'], repository='digest-delivery', title='Review digest switch')
    call('repositories', dict(owner=project['owner'], name=project['repository']), 201, token=member)
    code = f"repositories/{project['owner']}/{project['repository']}/"
    file = '.jewel/jewel.yml'
    seed = dict(branch='main', expected_head='', initialize=True, message='Initial policy',
                changes=[dict(path=file, content=legacy, create_only=True)])
    base = call(code+'commit', seed, 201, token=member)['commit_id']
    task = call('tasks', project, 201, token=member)['id']
    run = call('tasks/'+task+'/runs', {}, 201, token=member)['id']
    path = 'runs/'+run+'/release'
    preview = path+'/preview'
    target = dict(server_id='target')
    ref = 'registry.example.org/team/site@sha256:'
    images = dict(service='web', image=ref+'a'*64, rollback_image=ref+'b'*64)
    health = dict(kind='tcp', host='127.0.0.1', port=8080)
    policy = dict(strategy='compose_digest', project_dir='/srv/site', project_name='site', compose_file='compose.yml',
                  require_approval=True, health=health, rollback_health=health)

    def publish(branch, previous, config):
        # Advance the protected default branch through a reviewed PR independent of the Run.
        edit = dict(branch=branch, create_from='main', expected_head=previous, message=branch,
                    changes=[dict(path=file, content=config)])
        source = call(code+'commit', edit, 201, token=member)['commit_id']
        pull = call('pull-requests', dict(project, source_branch=branch), 201, token=member)
        pr = 'pull-requests/'+pull['id']
        pins = dict(source_oid=source, target_oid=previous, expected_revision=pull['edit_revision'])
        call(pr+'/reviews', dict(pins, decision='approve'), 201)
        assert call(pr+'/merge', pins)['state'] == 'merged'
        return call(code+'commits')['head']

    def reviewed(oid, config, refs):
        plan = call(preview, target)
        assert plan['strategy'] == 'compose_digest' and plan['digest_images'] == refs
        assert plan['require_approval'] is True and plan['steps'] == plan['rollback_steps'] == 1
        assert plan['transport'] == 'relay'
        assert plan['expected'] == dict(target, branch='main', revision=oid, config_digest=hashlib.sha256(config.encode()).hexdigest())
        schema = Draft202012Validator(spec).evolve(schema=spec['components']['schemas']['ReleasePreview'])
        for field in refs:
            incomplete = {k: v for k, v in refs.items() if k != field}
            assert not schema.is_valid(dict(plan, digest_images=incomplete)), field
        return dict(target, expected=plan['expected'], require_approval=False)

    permissions = 'servers/target/permissions'
    empty = dict(user_id=owner['id'], manage=False, operate=False, can_use=False, deploy=False)
    grant = dict(empty, deploy=True)
    capabilities = dict(compose_digest=1, compose_preflight=1, deployment_policy=1, port_audit=1)
    with closing(sqlite3.connect(directory/'jewel.db')) as db:
        original, = db.execute("SELECT last_probe FROM server_probes WHERE server_id='target'").fetchone()

        def probe(value):
            with db:
                assert db.execute("UPDATE server_probes SET last_probe=? WHERE server_id='target'", (value,)).rowcount == 1

        call(permissions, dict(expected=empty, grant=grant), method='PUT')
        try:
            # The owner can preview ordinary relay releases with this exact deployment grant.
            assert call(preview, target, token=member)['expected']['revision'] == base
            config = json.dumps(dict(deploy=dict(policy, **images)))
            oid = publish('switch', base, config)
            probe(json.dumps(dict(node=capabilities)))
            body = reviewed(oid, config, images)
            for token in (member, fixture['STATIC']):
                call(preview, target, 403, token=token)
                call(path, body, 403, token=token)
            assert call(path, target, 409)['code'] == 'release_preview_changed'
            forged = dict(body, digest_images=images)
            assert not Draft202012Validator(spec).evolve(schema=spec['components']['schemas']['BindRelease']).is_valid(forged)
            api(path, forged, admin, 422)
            # Losing any one capability after preview must also invalidate the bind.
            for missing in capabilities:
                probe(json.dumps(dict(node={k: v for k, v in capabilities.items() if k != missing})))
                for endpoint, request in ((preview, target), (path, body)):
                    assert 'compose_digest_unavailable' in call(endpoint, request, 409)['error'], missing
            probe(json.dumps(dict(node=capabilities)))
            updated = dict(images, rollback_image=ref+'c'*64)
            config = json.dumps(dict(deploy=dict(policy, **updated)))
            oid = publish('change-rollback', oid, config)
            assert call(path, body, 409)['code'] == 'release_preview_changed'
            stale = dict(body['expected'], revision=oid)
            assert call(path, dict(body, expected=stale), 409)['code'] == 'release_preview_changed'
            body = reviewed(oid, config, updated)
            db.execute("""CREATE TRIGGER fail_digest_binding BEFORE INSERT ON audit_log
                WHEN NEW.event->>'$.event'='release.bound' AND NEW.event->>'$.digest_images.service'='web'
                BEGIN SELECT RAISE(ABORT,'fixture'); END""")
            try:
                call(path, body, 500)
            finally:
                db.execute('DROP TRIGGER fail_digest_binding')
            call(path, status=404)
            audit = "SELECT event FROM audit_log WHERE event->>'$.event'='release.bound' AND event->>'$.run_id'=?"
            assert not db.execute(audit, (run,)).fetchall()
            bound = call(path, body)
            assert call(path) == bound and bound['phase'] == 'bound' and bound['deployment_id'] is None
            assert bound['require_approval'] is True and bound['config_digest'] == body['expected']['config_digest']
            assert bound['run_id'] == run and bound['server_id'] == 'target' and bound['transport'] == 'relay'
            call(path, body, 409)
            actor = call('auth/me')['identity']['user']['id']
            event, = db.execute(audit, (run,))
            assert json.loads(event[0]) == dict(target, event='release.bound', actor=actor, run_id=run, transport='relay',
                                                require_approval=True, config_digest=bound['config_digest'], digest_images=updated)
            rows = call('admin/audit/search', dict(q=run))['items']
            entry, = [row for row in rows if row['event'] == 'release.bound']
            assert entry['actor'] == actor and entry['resource_id'] == run and ref not in json.dumps(rows)
        finally:
            probe(original)
            call(permissions, dict(expected=grant, grant=empty), method='PUT')

    # A manual deployment must reject both sources of a valid policy and its raw node plan before SSH.
    item = call('deployments', dict(target, run_id=run, revision=oid), 201)
    manual = 'deployments/'+item['id']
    for request in ({}, dict(config=config)):
        assert 'managed release required' in call(manual+'/plan', request, 400)['error']
    deploy = dict(policy, **updated)
    for invalid in (dict(deploy, require_approval=False), dict(deploy, rollback_image=updated['image']),
                    dict(deploy, rollback_image=updated['rollback_image'].replace('/site@', '/other@')),
                    dict(deploy, image='registry.example.org/team/site:latest'),
                    *({k: v for k, v in deploy.items() if k != field} for field in ('health', 'rollback_health', 'service'))):
        bad = json.dumps(dict(deploy=invalid))
        assert 'deployment configuration' in call(manual+'/plan', dict(config=bad), 400)['error']
    prefix = ['docker', 'compose', '--project-directory', '/srv/site', '--project-name', 'site',
              '-f', '/srv/site/compose.yml', 'jewel-digest', updated['service']]
    plan = dict(plan_id='manual', revision=oid, timeout_seconds=1800, health_check=health, rollback_health_check=health,
                steps=[dict(id='switch', command=prefix+[updated['image']])],
                rollback_steps=[dict(id='rollback', command=prefix+[updated['rollback_image']])])
    assert call(manual+'/execute', dict(plan=plan), 400)['error'] == 'invalid value: deployment plan'
    assert call(manual)['state'] == 'queued'
    assert call(manual+'/state', dict(state='failed'))['state'] == 'failed'
    print('Compose digest: delegated owner denied, capability recheck, exact image pair, stale policy, approval, audit and manual fences OK')


def check_manual_deployment(call, directory, admin, member, run, oid):
    create = dict(run_id=run, server_id='target', revision=oid)
    state = dict(state='failed')
    execute = dict(plan=dict(plan_id='manual', revision=oid, steps=[dict(id='check', command=['true'])]))
    for token, status in ((None, 401), (member, 403), (fixture['STATIC'], 403)):
        call('deployments', create, status, token=token)
        for op, body in [('state', state), ('plan', {}), ('execute', execute), ('status', None), ('cancel', None), ('renew', {})]:
            call('deployments/a/' + op, body, status, method='POST', token=token)
    call('deployments', dict(create, run_id='missing'), 404)
    call('deployments', dict(create, revision=' '), 400)
    api('deployments', dict(create, revision='x'*16384), admin, 413)
    for op, body in [('state', state), ('execute', execute), ('cancel', None), ('renew', {})]:
        call('deployments/a/' + op, body, 409, method='POST')
    with closing(sqlite3.connect(directory/'jewel.db')) as db:
        db.executescript("""CREATE TRIGGER fail_manual BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event' LIKE 'deployment.%' BEGIN SELECT RAISE(ABORT,'fixture'); END;""")
        api('deployments', create, admin, 500)
        assert not db.execute('SELECT 1 FROM deployments WHERE run_id=?', (run,)).fetchone()
        db.execute('DROP TRIGGER fail_manual')
        item = call('deployments', create, 201)
        prefix = 'deployments/' + item['id'] + '/'
        assert item['state'] == 'queued' and item['health'] == 'pending'
        preview = call(prefix+'plan', {})
        assert preview['deployment'] == item and not preview['require_approval']
        plan = preview['plan']
        assert plan['revision'] == oid and plan['health_check']['kind'] == 'http'
        assert plan['steps'][0]['id'] == 'publish' and plan['rollback_steps'][0]['id'] == 'restore'
        inline = 'deploy:\n  strategy: systemd\n  unit: app\n  health: {kind: command, command: [probe]}\n'
        other = call(prefix+'plan', dict(config=inline, plan_id='other'))['plan']
        assert other['plan_id'] == 'other' and other['health_check']['kind'] == 'command'
        call(prefix+'plan', dict(config='bad'), 400)
        call(prefix+'execute', dict(plan=dict(plan, revision='stale')), 400)
        call(prefix+'execute', dict(plan=dict(plan, plan_id='release-'+item['id'])), 400)
        for invalid in (' ', 'x'*513):
            call(prefix+'plan', dict(config=inline, plan_id=invalid), 400)
            call(prefix+'execute', dict(plan=dict(plan, plan_id=invalid)), 400)
        call(prefix+'execute', dict(plan=plan), 409)  # No fingerprint; no SSH attempt.
        call(prefix+'status', status=409, method='POST')
        call(prefix+'cancel', status=409, method='POST')
        call(prefix+'renew', {}, 409)
        api(prefix+'renew', dict(lease_seconds=0), admin, 400)
        for op, body, size in [('plan', {}, 512*1024), ('execute', execute, 1024*1024), ('state', state, 4096), ('renew', {}, 4096)]:
            api(prefix+op, dict(body, extra='x'*size), admin, 413)
            assert api(prefix+op, dict(body, extra=True), admin, 422)['code'] == 'invalid_deployment_request'
            req = Request(api.__globals__['base']+'/api/v1/'+prefix+op, b'{}', {'Authorization': 'Bearer '+admin})
            try:
                urlopen(req, timeout=5).close()
                raise AssertionError('accepted non-JSON deployment request')
            except HTTPError as exc:
                with exc:
                    assert exc.code == 415 and json.load(exc)['code'] == 'invalid_deployment_request'
        assert call('deployments/'+item['id'])['state'] == 'queued'
        call(prefix+'state', dict(state, inspected=True), 409)
        call(prefix+'state', dict(state='unknown'), 400)
        assert call(prefix+'state', state)['state'] == 'failed'
        for stale in ('queued', 'deploying', 'verifying', 'succeeded'):
            call(prefix+'state', dict(state=stale), 409)
        events = db.execute("SELECT event->>'$.event' FROM audit_log WHERE event->>'$.deployment_id'=? ORDER BY id", (item['id'],))
        assert [e for e, in events] == ['deployment.created', 'deployment.state']
    print('Manual deployments: original admin, real Git and inline plans, audit rollback, managed fences and remote denials OK')


def check_outer_limit(path, admin):
    # The outer limit rejects Content-Length before reading any body. Sending
    # the entire 2 MiB can race the early close and hide the 413 on Windows.
    server = urlsplit(api.__globals__['base'])
    with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as http:
        http.request('POST', '/api/v1/' + path, headers={
            'Authorization': 'Bearer ' + admin, 'Content-Type': 'application/json',
            'Content-Length': str(2 * 1024 * 1024 + 1), 'Expect': '100-continue'})
        with http.getresponse() as response:
            assert response.status == 413 and response.headers.get_content_type() == 'application/json'
            assert response.headers['Cache-Control'] == 'private, no-store'
            problem = json.load(response)
            assert problem['code'] == 'payload_too_large' and problem['details'] == {'http_status': 413}


def check_job_controls(call, run, job, admin, member):
    path = 'jobs/' + job['id']
    assert call(path) == call(path, token=fixture['STATIC']) == job
    call('jobs/missing', status=404)
    start = dict(expected_version=job['state_version'])
    # A pinned manual workflow cannot be overridden even with the right version.
    call(path+'/execute', dict(start, argv=['true']), 409)
    for token, status in [(None, 401), (member, 403)]:
        call(path, token=token, status=status)
        for action in ('cancel', 'retry', 'state'):
            body = dict(start, state='cancelled') if action == 'state' else start
            call(path+'/'+action, body, status, token=token)
    for action in ('cancel', 'retry', 'state'):
        url = path+'/'+action
        body = dict(state='cancelled') if action == 'state' else {}
        assert call(url, body, 428)['error'] == 'job_version_required'
        call(url, dict(body, expected_version=None), 428)
        api(url, dict(body, **start, unknown=True), admin, 400 if action == 'cancel' else 422)
        api(url, dict(body, payload='x'*4096), admin, 413)
    call(path+'/state', dict(start, state='succeeded'), 409)
    stopped = call(path+'/cancel', start)
    assert stopped['state'] == 'cancelled' and stopped['state_version'] == job['state_version']+1
    call(path+'/retry', start, 409)
    call(path+'/retry-group', status=409)
    queued = call(path+'/retry', dict(expected_version=stopped['state_version'], force=True))
    assert queued['state'] == 'queued' and queued['state_version'] == stopped['state_version']+1
    assert all(queued[k] == job[k] for k in ('id', 'run_id', 'dispatch_oid', 'attempts', 'workflow_deadline'))
    call(path+'/cancel', start, 409)
    legacy = call(path+'/state', dict(state='cancelled', expected_version=queued['state_version']), token=fixture['STATIC'])
    assert legacy['state'] == 'cancelled' and legacy == call(path)
    assert call(path+'/attempts') == dict(job_id=job['id'], run_id=run, state_version=legacy['state_version'],
                                          attempts=0, items=[])
    workflow = 'jobs:\n  verify:\n    strategy:\n      matrix:\n        variant: [a, b, c]\n    steps: [{run: echo ok}]'
    url = 'runs/'+run+'/jobs'
    body = dict(workflow=workflow, workflow_name='Matrix', labels=['linux'])
    for token, status in [(None, 401), (member, 403)]:
        call(url, token=token, status=status)
        call(url+'?limit=1', token=token, status=status)
        call(url, body, status, token=token)
    for query in ('level=unknown', 'extra=1', 'limit=0', 'limit=101', 'before=a&after=b', 'focus=', 'focus='+'x'*129):
        call(url+'?'+query, status=400)
    call('runs/missing/jobs', body, 404)
    call(url, dict(body, runner_server_id='missing'), 404)
    assert call(url, dict(workflow='jobs: ['), 400)['code'] == 'invalid_workflow_yaml'
    marker = secrets.token_hex(20)
    for workflow in (f'jobs: {marker}', f'jobs:\n  test:\n    steps: [{{uses: {marker}}}]'):
        assert marker not in str(call(url, dict(workflow=workflow), 400))
    assert marker not in str(api(url+'?limit='+marker, token=admin, status=400))
    assert marker not in str(api(url, {marker: True}, admin, 422))
    call(url, dict(workflow='jobs:\n  test:\n    secrets:\n      KEY: ${{ secrets.KEY }}\n    steps: [{run: echo ok}]'), 400)
    api(url, dict(body, extra=True), admin, 422)
    api(url, dict(body, trust_level='invalid'), admin, 400)
    check_outer_limit(url, admin)
    assert call(url) == dict(items=[legacy])
    receipt = call(url, body, 201)
    assert receipt['workflow'] == 'Matrix'
    rows = receipt['items']
    assert len(rows) == 3
    execute = 'jobs/'+rows[0]['id']+'/execute'
    override = dict(argv=['true'], expected_version=rows[0]['state_version'])
    for token, status in [(None, 401), (member, 403)]:
        call(execute, override, status, token=token)
    call('jobs/missing/execute', override, 404)
    for request in [dict(argv=['true']), dict(override, expected_version=None)]:
        assert call(execute, request, 428)['error'] == 'job_version_required'
    call(execute, dict(override, expected_version=override['expected_version']+1), 409)
    call(execute, dict(override, allow_secrets=True), 403)
    call(execute, dict(override, cwd='/tmp'), 400)
    for argv in [['__jewel_checkout__'], [' '], ['echo', ''], ['echo', 'a\x00b']]:
        call(execute, dict(override, argv=argv), 400)
    for argv in [[], ['a']*257]:
        api(execute, dict(override, argv=argv), admin, 400)
    api(execute, dict(override, extra=True), admin, 422)
    api(execute, dict(override, argv=['x'*32768]), admin, 413)
    for token in (admin, fixture['STATIC']):
        assert call(execute, override, 409, token=token)['error'] == 'job_not_claimable'
    assert call('jobs/'+rows[0]['id']) == rows[0]
    print('Manual execution: protected plan, versions, argv, body limits and no worker side effects OK')
    call(url, body, 409)
    other = call(url, dict(workflow='jobs:\n  other:\n    steps: [{run: echo ok}]', trust_level='periodic'),
                 201, token=fixture['STATIC'])['items'][0]
    full = call(url)
    assert full == call(url, token=fixture['STATIC'])
    assert {j['id'] for j in full['items']} == {j['id'] for j in [legacy, other, *rows]}
    page = call(url+'?level=presubmit&limit=2')
    assert page['counts'] == dict(presubmit=4, periodic=1) and page['queued'] and page['older'] and not page['newer']
    assert all(j['run_id'] == run and j['trust_level'] == 'presubmit' and not {'env', 'commands', 'step_env'} & j.keys()
               for j in page['items'])
    older = call(url+'?level=presubmit&limit=2&before='+page['items'][-1]['id'])
    assert older['newer'] and not older['older'] and len(older['items']) == 2
    assert page == call(url+'?level=presubmit&limit=2&after='+older['items'][0]['id'], token=fixture['STATIC'])
    assert older == call(url+'?level=presubmit&limit=2&focus='+older['items'][0]['id'])
    assert dict(page, missing=True) == call(url+'?level=presubmit&limit=2&focus='+other['id'])
    print('Run jobs: full plans, summary windows, hidden cursors, direct submission, automation and conflicts OK')
    group = 'jobs/'+rows[0]['id']+'/retry-group'
    for row in rows[:2]:
        call('jobs/'+row['id']+'/cancel', dict(expected_version=row['state_version']))
    preview = call(group)
    expected = preview['expected']
    assert [j['id'] for j in expected] == sorted(j['id'] for j in rows)
    assert [j['id'] for j in preview['targets']] == sorted(j['id'] for j in rows[:2])
    assert all(j.keys() == {'id', 'state_version', 'state', 'job_key', 'attempts', 'max_attempts', 'trusted'}
               and not j['trusted'] and j['state'] == 'cancelled' for j in preview['targets'])
    for token, status in [(None, 401), (member, 403)]:
        call(group, token=token, status=status)
        call(group, dict(expected=expected), status, token=token)
    api(group, dict(payload='x'*32768), admin, 413)
    for bad in (expected[::-1], expected[:2], [expected[0]]*3):
        call(group, dict(expected=bad), 409)
    ids = [j['id'] for j in preview['targets']]
    for bad in (ids[:1], ids[::-1], ids[:1]*2, [ids[0], rows[2]['id']]):
        call(group, dict(expected=expected, target_ids=bad), 409)
    api(group, dict(expected=expected, target_ids=None), admin, 422)
    api(group, dict(expected=[dict(expected[0], unknown=True), *expected[1:]]), admin, 422)
    assert call(group, token=fixture['STATIC']) == preview
    receipt = call(group, dict(expected=expected, target_ids=ids))
    assert receipt == dict(queued=[dict(id=j['id'], state_version=j['state_version']+1) for j in preview['targets']])
    call(group, dict(expected=expected), 409)
    assert call('jobs/'+rows[2]['id']) == rows[2]
    print('Job controls: original pins, versions, automation, authorization, exact group vector and atomic retry OK')


def check_workflow_values(call, spec, admin, member, org, model, extra_secrets):
    repo = call('repositories', dict(owner='admin', name='workflow'), 201)['repository']['id']
    schema = spec['components']['schemas']['WorkflowValueWrite']
    assert schema['additionalProperties'] is False and schema['properties']['value']['writeOnly']
    write = Draft202012Validator(schema)
    prefix = 'admin/workflow-values/'
    secret = secrets.token_hex(30)
    extra_secrets.append(secret)
    entry = dict(name='RELEASE_KEY', kind='secret', value=secret)
    for invalid in [dict(value=''), dict(value='a\rb'), dict(value='\0'), dict(name='JEWEL_INTERNAL'),
                    dict(name='1BAD'), dict(kind='unknown'), {secret: 'bad'}]:
        body = dict(entry, **invalid)
        assert not write.is_valid(body)
        failure = api(prefix+'instance', body, admin, 400)
        assert failure['code'] == 'invalid_value' and failure['error'] == 'invalid value: workflow_value'
    api(prefix+'instance', dict(entry, value=secret+'x'*32768), admin, 413)
    call(prefix+'repository:missing', entry, 404)
    call(prefix+'instance', dict(entry, value='界'*1366), 400)
    for scope in ('instance', 'organization:'+org, 'repository:'+repo):
        path = prefix + scope.replace(':', '%3A')
        assert call(path) == {'items': []}
        item = call(path, dict(entry, kind='variable', value='\x01'*4096))
        assert set(item) == {'scope', 'kind', 'name', 'revision', 'updated_at'} and item['scope'] == scope
        assert call(path)['items'] == [item]
        change = dict(entry, kind='variable', expected_revision=item['revision'])
        remove = path+'/'+item['revision']+'/remove'
        for token, status in ((None, 401), (member, 403), (fixture['STATIC'], 403)):
            call(path, token=token, status=status)
            call(path, change, status, token=token)
            call(remove, token=token, method='POST', status=status)
        replaced = call(path, change)
        assert replaced['revision'] != item['revision'] and secret not in json.dumps(replaced)
        call(path, change, 409)
        call(remove, method='POST', status=409)
        assert call(path+'/'+replaced['revision']+'/remove', method='POST') == {'removed': True}
    path = '.jewel/workflows/release.yml'
    definition = ('on: jewel.merged\njobs:\n  verify:\n    secrets:\n      KEY: ${{ secrets.RELEASE_KEY }}\n'
                  '    steps:\n      - run: echo ok\n')
    code = 'repositories/admin/workflow/'
    change = dict(branch='main', expected_head='', initialize=True, message='Verify bindings',
                  changes=[dict(path=path, content=definition, create_only=True)])
    oid = call(code+'commit', change, 201)['commit_id']
    call(code+'models', dict(coder=model), method='PUT')
    task = call('tasks', dict(owner='admin', repository='workflow', title='Verify bindings'), 201)['id']
    run = 'runs/' + call('tasks/'+task+'/runs', {}, 201)['id']
    preview = run+'/workflow-grant'
    dispatch = run+'/dispatch'
    target = dict(branch='main', revision=oid, path=path)
    assert call(preview)['items'] == [dict(path=path, reason='unavailable')]
    vault = prefix+'instance'
    saved = call(vault, entry)
    binding = dict(job='verify', env='KEY', kind='secret', name=entry['name'], scope='instance', revision=saved['revision'])
    assert call(preview) == dict(branch='main', revision=oid, items=[dict(path=path, bindings=[binding])])
    grant = dict(post_merge_checks=True, workflow_grant=dict(target, bindings=[binding]))
    bad = dict(binding, unexpected=True)
    assert not Draft202012Validator(spec['components']['schemas']['WorkflowBinding']).is_valid(bad)
    api(dispatch, dict(grant, workflow_grant=dict(target, bindings=[bad])), admin, 422)
    for token in (member, fixture['STATIC']):
        call(preview, token=token, status=403)
        call(dispatch, grant, 403, token=token)
        call(preview+'/revoke', target, 403, token=token)
    call(dispatch, dict(grant, post_merge_checks=False), 400)
    replaced = call(vault, dict(entry, expected_revision=saved['revision']))
    call(dispatch, grant, 409)
    binding['revision'] = replaced['revision']
    call(dispatch, grant, 202)
    call(preview+'/revoke', dict(target, branch='other'), 409)
    assert call(preview+'/revoke', target) == {'revoked': True}
    call(preview+'/revoke', target, 409)
    call(vault+'/'+binding['revision']+'/remove', method='POST')
    print('Workflow values: three scopes, redaction, exact post-merge dispatch, rotation and revocation OK')


def check_unknown_reads(admin):
    assert api('openapi.json', status=401)['code'] == 'authentication_required'
    assert api('runs/' + str(uuid4()), status=401)['code'] == 'authentication_required'
    path = 'unknown-endpoint/' + secrets.token_hex(12) + '?private=' + secrets.token_hex(12)
    for token in (None, admin):
        assert api(path, token=token, status=404) == dict(
            code='not_found', message='not found', details=dict(http_status=404), error='not_found')
    base = api.__globals__['base']
    assert api(path, {}, status=401)['code'] == 'authentication_required'
    for method, headers in [('GET', {}), ('HEAD', {}), ('HEAD', {'Authorization': 'Bearer ' + admin})]:
        try:
            urlopen(Request(base + '/api/v1/' + path, method=method, headers=headers), timeout=5).close()
            raise AssertionError('unknown API returned success')
        except HTTPError as error:
            with error:
                assert error.code == 404 and 'WWW-Authenticate' not in error.headers
                assert error.headers['Cache-Control'] == 'private, no-store'
                assert error.headers['X-Content-Type-Options'] == 'nosniff'
                if method == 'HEAD':
                    assert not error.read()
    with urlopen(base + '/editor-callback', timeout=5) as response:
        assert response.status == 200 and response.headers.get_content_type() == 'text/html'
        assert response.headers['Cache-Control'] == 'no-store'
    try:
        urlopen(base + '/git/admin/missing.git/info/refs?service=git-upload-pack', timeout=5).close()
        raise AssertionError('anonymous private Git request succeeded')
    except HTTPError as error:
        with error:
            assert error.code == 401 and error.headers['WWW-Authenticate'] == 'Basic realm="Jewel Git"'
    print('Unknown API reads: anonymous and authenticated 404, protected routes 401, no path echo OK')


def check_hook_history(call, directory, hooks, original, admin, member, revoked, extra_secrets):
    # Isolate retained history from the live subscription and the delivery scheduler.
    path_marker = secrets.token_hex(20)
    sub = call(hooks, dict(url='https://history.invalid/'+path_marker, events=['deploy']), 201)
    hook_secret = sub['secret']
    extra_secrets.extend([path_marker, hook_secret])
    hook = sub['id']
    action = hooks+'/'+hook
    path = action+'/deliveries'
    empty = dict(hook_id=hook, failed=False, items=[])
    assert call(path) == empty
    for actor, status in ((None, 401), (fixture['STATIC'], 403), (member, 403), (revoked, 401)):
        call(path+'?state=failed', status=status, token=actor)
    call('repositories/'+str(uuid4())+'/webhooks/'+hook+'/deliveries', status=404)
    call(hooks+'/'+str(uuid4())+'/deliveries', status=404)
    for query in ('state=', 'state=pending', 'state=FAILED', 'state=failed&state=failed', 'before=',
                  'before='+'a'*31, 'before='+'F'*32, 'before='+'g'*32, 'before='+'a'*33,
                  'before='+'a'*32+'&before='+'a'*32, 'offset=20'):
        call(path+'?'+query, status=400)

    with closing(sqlite3.connect(directory/'jewel.db')) as db:
        db.execute('UPDATE webhooks SET paused=1 WHERE id=?', (hook,))
        ids = [uuid4().hex for _ in range(47)]
        insert = '''INSERT INTO webhook_deliveries(id,hook,event,payload,state,attempts,status,error)
                    VALUES(?,?,'deploy',?,?,?,?,?)'''
        payload = json.dumps({'id': 'private-payload-'+secrets.token_hex(16)})
        db.executemany(insert, [(value, hook, payload, *(
            ('delivered', 1, 204, None) if i % 2 else ('failed', 5, 503, 'http')))
            for i, value in enumerate(ids)])
        db.commit()

        def page(query, order, failed=False):
            data = call(path+query)
            rows = data['items']
            expected = dict(hook_id=hook, failed=failed, items=rows)
            if len(order) > 20:
                expected['next_before'] = order[19]
            assert data == expected and [r['id'] for r in rows] == order[:20]
            for row in rows:
                assert set(row) == {'id', 'event', 'created_at', 'state', 'attempts', 'status', 'error'}
                assert row['event'] == 'deploy' and row['created_at']
                if failed:
                    assert (row['state'], row['attempts'], row['status'], row['error']) == ('failed', 5, 503, 'http')
            assert all(v not in json.dumps(data) for v in [hook_secret, path_marker, 'private-payload-', 'history.invalid'])
            return data

        first = page('', ids[::-1])
        with urlopen(Request(api.__globals__['base']+'/api/v1/'+path,
                             headers={'Authorization': 'Bearer '+admin}), timeout=5) as res:
            assert res.headers['Cache-Control'] == 'private, no-store' and json.load(res) == first
        failed = page('?state=failed', ids[::-2], True)
        db.execute(insert, (uuid4().hex, hook, payload, 'pending', 0, None, None))
        db.commit()
        with urlopen(Request(api.__globals__['base']+'/api/v1/'+hooks,
                             headers={'Authorization': 'Bearer '+admin}), timeout=5) as res:
            assert res.headers['Cache-Control'] == 'private, no-store'
            recent, = [v['recent'] for v in json.load(res)['items'] if v['id'] == hook]
        assert recent == call(path)['items'] and recent[0]['state'] == 'pending'
        assert recent[1:] == first['items'][:-1]

        def records():
            return db.execute('SELECT * FROM webhook_deliveries WHERE hook=? ORDER BY seq', (hook,)).fetchall()

        before = records()
        second = page('?before='+first['next_before'], ids[::-1][20:])
        page('?before='+second['next_before'], ids[::-1][40:])
        page('?before='+ids[0], [])
        page('?state=failed&before='+failed['next_before'], ids[::-2][20:], True)
        call(path+'?state=failed&before='+ids[1], status=404)
        call(original+'/deliveries?before='+ids[0], status=404)
        assert records() == before
        db.execute('DELETE FROM webhook_deliveries WHERE id=?', (first['next_before'],))
        db.commit()
        call(path+'?before='+first['next_before'], status=404)
    call(action, dict(action='remove'), 204)
    call(path, status=404)
    print('Webhook history: retained pages, new arrivals, failed-only, private scope and expired cursor OK')


def exercise(spec, directory, admin, extra_secrets, password):
    check_unknown_reads(admin)
    assert api('openapi.json', token=admin) == spec
    assert api('openapi.json', token=fixture['STATIC']) == spec
    assert api('openapi.json', {}, admin, 405)['code'] == 'method_not_allowed'
    routes = {}
    for path, entry in spec['paths'].items():
        captures = set(re.findall(r'\{(\w+)\}', path))
        assert {p['name'] for p in entry.get('parameters', []) if p['required'] and p['in'] == 'path'} == captures
        for param in entry.get('parameters', []):
            if param['in'] == 'path':
                assert param['schema']['type'] == ('integer' if param['name'] == 'sequence' else 'string')
        for method, op in entry.items():
            if method == 'parameters':
                continue
            handshake = path in ('/api/v1/oauth/start', '/api/v1/oauth/finish')
            public = handshake or path in ('/api/v1/auth/status', '/api/v1/auth/login', '/api/v1/oauth/providers')
            security = [{}, {'session': []}] if handshake else [] if public else spec['security']
            if path == '/api/v1/models/{id}/chat':
                security = [{'gateway': []}]
            assert op.get('security', spec['security']) == security
            assert public or {'401', '403'} <= op['responses'].keys()
            if path.endswith('/webhooks/{hook}/deliveries'):
                assert {p['name']: p['schema']['pattern'] for p in op['parameters']
                        if p['in'] == 'query' and not p.get('required')} == {
                            'state': '^failed$', 'before': '^[0-9a-f]{32}$'}
            if path == '/api/v1/deployments' and method == 'get':
                assert {p['name'] for p in op['parameters'] if p['in'] == 'query' and not p.get('required')} == {
                    'limit', 'before', 'after', 'outcome', 'prefix'}
            assert 'default' in op['responses']
            for status, response in op['responses'].items():
                if status == 'default' or status.startswith(('4', '5')):
                    schema = response['content']['application/json']['schema']
                    assert {'$ref': '#/components/schemas/ApiError'} in schema.get('allOf', [schema])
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
        endpoint = path.partition('?')[0]
        op = routes.get((verb.lower(), endpoint))
        if not op:
            # Static suffixes (checkpoints/history) take precedence over captures.
            matches = [(pattern.count('[^/]+'), op) for (m, pattern), op in routes.items()
                       if m == verb.lower() and re.fullmatch(pattern, endpoint)]
            priority = min(n for n, _ in matches)
            op, = [candidate for n, candidate in matches if n == priority]
        label = op['operationId']
        if body is not None:
            check(op['requestBody']['content']['application/json']['schema'], body, label + ' request')
        else:
            assert not op.get('requestBody', {}).get('required'), label
        value = api(path, body, token, status, method=verb)
        responses = op['responses']
        response = responses.get(str(status), responses['default']) if status >= 400 else responses[str(status)]
        if 'content' in response:
            check(response['content']['application/json']['schema'], value, label + ' response')
        elif status < 300:
            assert value is None, label
        if status < 300:
            seen.add(label)
        return value

    def replay(run, job, member):
        # Real streams must close on logout even with another administrator
        # session alive. Write after logout so a stale reader would leak a row.
        token = call('auth/login', dict(username='admin', password=password), token=None)['token']
        extra_secrets.append(token)
        base = api.__globals__['base'] + '/api/v1/'
        with ExitStack() as stack:
            db = stack.enter_context(closing(sqlite3.connect(directory/'jewel.db')))
            insert = "INSERT INTO job_logs(job_id,sequence,stream,content) VALUES(?,?,'stdout',?)"
            artifacts = 'jobs/'+job+'/artifacts'
            attempts = 'jobs/'+job+'/attempts'
            for actor, status in ((None, 401), (member, 403), (fixture['STATIC'], 403)):
                for path in (attempts, 'jobs/missing/attempts'):
                    call(path, token=actor, status=status)
            call('jobs/missing/attempts', status=404)
            queued = call('jobs/'+job)
            empty = dict(job_id=job, run_id=run, state_version=queued['state_version'], attempts=0, items=[])
            assert call(attempts, token=token) == empty
            with urlopen(Request(base+attempts, headers={'Authorization': 'Bearer '+token}), timeout=5) as response:
                assert response.headers['Cache-Control'] == 'private, no-store' and json.load(response) == empty
            validator = root.evolve(schema=spec['components']['schemas']['JobAttempts'])
            row = dict(attempt=1, server_id='worker', name='first', role='worker', claimed_at=1700000000,
                       ended_at=None, state='running')
            sample = dict(empty, attempts=1, state_version=1, items=[row])
            assert validator.is_valid(sample)
            for region in (True, False, None, 0, 1, 'false'):
                assert validator.is_valid(dict(sample, items=[dict(row, cross_region=region)])) == (type(region) is bool)
            assert validator.is_valid(dict(sample, items=[dict(row, ended_at=1700000001, state='requeued')]))
            for key in row:
                assert not validator.is_valid(dict(sample, items=[{k: v for k, v in row.items() if k != key}]))
            for bad in (dict(role='deploy'), dict(state='queued'), dict(ended_at='unknown')):
                assert not validator.is_valid(dict(sample, items=[dict(row, **bad)]))
            call(artifacts, token=None, status=401)
            call(artifacts, token=member, status=403)
            call('jobs/missing/artifacts', status=404)
            assert call(artifacts) == dict(items=[])
            digest = 'a'*64
            with db:
                db.execute(insert, (job, 0, 'first'))
                db.execute("INSERT INTO job_logs(job_id,sequence,stream,content,attempt) VALUES(?,1,'stdout',?,2)",
                           (job, 'second\n续传'))
                db.execute("INSERT INTO artifacts(digest,size,media_type,retention_until) VALUES(?,42,'text/plain',datetime('now','+1 day'))", (digest,))
                db.executemany('INSERT INTO job_artifacts(job_id,digest,name) VALUES(?,?,?)', [(job, digest, name) for name in ['one', 'two']])
            item, = call(artifacts, token=fixture['STATIC'])['items']
            assert item['digest'] == digest and item['size'] == 42
            with urlopen(Request(base+artifacts, headers={'Authorization': 'Bearer '+token}), timeout=5) as response:
                assert 'private, no-store' in response.headers['Cache-Control'] and json.load(response)['items'] == [item]
            download = artifacts + '/' + digest
            upload = dict(name='test.txt', digest=digest, total_size=42, data='YQ==')
            for caller, status in ((None, 401), (member, 403)):
                call(artifacts, upload, status, token=caller)
                call(download, token=caller, status=status)
            for caller in (admin, fixture['STATIC']):
                call(artifacts, upload, 409, token=caller)
                call(download, token=caller, status=404)
            call('jobs/missing/artifacts', upload, 404)
            call(artifacts, dict(upload, data='invalid'), 400)
            call(artifacts, dict(upload, offset=42), 400)
            call(artifacts, dict(upload, encoding='zstd'), 400)
            call(artifacts, dict(upload, name='../invalid'), 400)
            for changes in [dict(total_size=0), dict(retention_days=3651), dict(encoding='gzip'), dict(digest='bad')]:
                api(artifacts, dict(upload, **changes), admin, 400)
            for body in [{}, dict(upload, receipt='forged')]:
                api(artifacts, body, admin, 422)
            check_outer_limit(artifacts, admin)
            for suffix in ['?offset=-1', '?length=0', '?length=4194305', '?length=1&length=2', '?unknown=1']:
                call(download + suffix, status=400)
            call(artifacts + '/bad', status=400)
            assert not db.execute('SELECT 1 FROM artifact_uploads WHERE job_id=?', (job,)).fetchall()
            streams = []
            for path in ['runs/'+run+'/events', 'jobs/'+job+'/logs']:
                live = path + '/stream'
                for url in (path, live):
                    call(url, token=None, status=401)
                    call(url, token=member, status=403)
                    call(url.replace(run, 'missing').replace(job, 'missing'), status=404)
                    call(url+'?after=no', status=400)
                items = call(path)['items']
                assert items and items == call(path+'?after=-1', token=fixture['STATIC'])['items']
                if path.endswith('/logs'):
                    assert [item['attempt'] for item in items] == [None, 2]
                    schema = root.evolve(schema=spec['components']['schemas']['JobLogRecord'])
                    assert not schema.is_valid({k: v for k, v in items[0].items() if k != 'attempt'})
                    for bad in (False, 0, -1, 1.5, '2'):
                        assert not schema.is_valid(dict(items[0], attempt=bad))
                assert call(path+'?after=0')['items'] == items[1:]
                headers = {'Authorization': 'Bearer '+token}
                with urlopen(Request(base+path, headers=headers), timeout=5) as response:
                    assert 'private, no-store' in response.headers['Cache-Control']
                op, = [op for (m, p), op in routes.items() if m == 'get' and re.fullmatch(p, live)]
                assert {('header', 'Last-Event-ID'), ('query', 'after')} <= {(p['in'], p['name']) for p in op['parameters']}
                if len(items) > 1:
                    headers['Last-Event-ID'] = '0'
                    live += '?after=999'
                response = stack.enter_context(urlopen(Request(base+live, headers=headers), timeout=5))
                assert response.status == 200 and response.headers.get_content_type() == 'text/event-stream'
                schema = op['responses']['200']['content']['text/event-stream']['schema']
                for item in items[1:] if 'Last-Event-ID' in headers else items:
                    frame = ''
                    while (line := response.readline()) != b'\n':
                        assert line and len(frame) < 8192, 'truncated or oversized fixture frame'
                        frame += line.decode()
                    check(schema, frame, op['operationId'])
                    fields = dict(line.split(':', 1) for line in frame.splitlines())
                    assert int(fields['id']) == item['sequence'] and json.loads(fields['data']) == item
                streams.append(response)
                seen.add(op['operationId'])
            call('auth/logout', method='POST', token=token, status=204)
            call(attempts, token=token, status=401)
            call('jobs/'+job+'/check-preview', token=token, status=401)
            call('jobs/'+job+'/check-preview', status=404)
            assert call(attempts) == empty
            print('Job assignments: private snapshot, required nullable end, session, member and static denials OK')
            with db:
                db.execute(insert, (job, 2, 'after logout'))
            for stream in streams:
                assert stream.readline() == b''
            assert call('jobs/'+job+'/logs?after=1')['items'][0]['content'] == 'after logout'
        print('JSON/SSE: job attempt numbers, legacy nulls, exclusive cursors, header precedence, live frames and logout isolation OK')

    def check_imports(member):
        base = 'import-jobs'
        discover, preview = base+'/discover', base+'/preview'
        access = dict(provider='github', pat=imports['PAT'])
        extra_secrets.append(imports['PAT'])
        Forge.src = imports['fixture'](directory)
        for path, limit in [(discover, 16384), (preview, 65536), (base, 65536)]:
            api(path, dict(padding='x'*limit), admin, 413)
            api(path, dict(unexpected=True), admin, 422)
        catalog = call(discover, access)
        assert catalog['default_owner'] == 'admin' and 'admin' in catalog['owners']
        selection = dict(source=catalog['items'][0]['source'], owner='admin', name='from-github')
        plan = dict(access=access, repositories=[selection], history=True, collision='skip')
        snapshot = call(preview, plan)
        assert snapshot['visibility'] == 'private' and not snapshot['items'][0]['skip']
        submit = dict(plan, confirmation=snapshot['confirmation'])
        call(base, dict(submit, history=False), 409)

        def session():
            token = call('auth/login', dict(username='admin', password=password), token=None)['token']
            extra_secrets.append(token)
            return token

        # Lose the initiating session while the provider is serving /user.
        for path, body in [(discover, access), (preview, plan), (base, submit)]:
            call(path, body, 403, token=fixture['STATIC'])
            revoked = session()
            Forge.on_account = lambda token=revoked: api('auth/logout', token=token, method='POST', status=204)
            call(path, body, 403, token=revoked)
            assert Forge.on_account is None
        assert not call(base)['items']
        with closing(sqlite3.connect(directory/'jewel.db')) as db:
            db.executescript("""CREATE TRIGGER reject_import BEFORE INSERT ON audit_log
                WHEN NEW.event->>'$.event' GLOB 'import.*' BEGIN SELECT RAISE(ABORT,'fixture'); END;""")
            call(base, submit, 500)
            for table in ['import_jobs', 'import_items', 'import_queue', 'import_results']:
                assert not db.execute('SELECT 1 FROM '+table).fetchall()
            db.execute('DROP TRIGGER reject_import')
            Forge.pause, Forge.retry_after = True, 30
            ticket = call(base, submit, 202)
            assert ticket['confirmation'] == submit['confirmation']
            job = ticket['id']
            path = base+'/'+job
            cancel, events = path+'/cancel', path+'/events'
            assert call(base)['items'][0]['id'] == job and not call(base, token=member)['items']
            for token, status in [(member, 404), (fixture['STATIC'], 403), (None, 401)]:
                call(path, token=token, status=status)
                call(cancel, method='POST', token=token, status=status)
                call(events, token=token, status=status)
            reader = session()
            paused = imports['wait'](path, admin, lambda j: bool(j.get('rate_limits')))
            delays = paused['job']['rate_limits']
            delay, = delays
            assert set(delay) == {'item_id', 'retry_at'} and delay['item_id'] == paused['items'][0]['item']['id']
            assert type(delay['retry_at']) is int and delay['retry_at'] > datetime.now(timezone.utc).timestamp()
            assert call(path)['job']['rate_limits'] == call(base)['items'][0]['rate_limits'] == delays
            url = api.__globals__['base']+'/api/v1/'+events
            op = spec['paths']['/api/v1/import-jobs/{id}/events']['get']
            schema = op['responses']['200']['content']['text/event-stream']['schema']
            def stream(cursor):
                headers = {'Authorization': 'Bearer '+reader, 'Last-Event-ID': str(cursor)}
                return urlopen(Request(url, headers=headers), timeout=5)
            for bad in ('invalid', -1, 2**53-1):
                try:
                    with stream(bad):
                        raise AssertionError('accepted invalid cursor')
                except HTTPError as e:
                    e.close()
                    assert e.code == 400
            with stream(41) as response:
                assert response.status == 200 and response.headers.get_content_type() == 'text/event-stream'
                assert response.headers['X-Accel-Buffering'] == 'no'
                assert 'private, no-store' in response.headers['Cache-Control']
                frame = ''
                while (line := response.readline()) != b'\n':
                    assert line and len(frame) < 8192
                    frame += line.decode()
                check(schema, frame, op['operationId'])
                fields = dict(line.split(':', 1) for line in frame.splitlines())
                row = json.loads(fields['data'])
                assert row.pop('sequence') == int(fields['id']) == 42 and row['id'] == job
                check(spec['components']['schemas']['ImportJobRecord'], row, 'import event')
                assert row['rate_limits'] == delays
                seen.add(op['operationId'])
                call('auth/logout', status=204, token=reader, method='POST')
                assert response.readline() == b''
            db.executescript("""CREATE TRIGGER reject_cancel BEFORE INSERT ON audit_log
                WHEN NEW.event->>'$.event'='import.finished' BEGIN SELECT RAISE(ABORT,'fixture'); END;""")
            call(cancel, method='POST', status=500)
            assert db.execute('SELECT job_id FROM import_queue').fetchall() == [(job,)]
            assert call(path)['job']['rate_limits'] == delays
            db.execute('DROP TRIGGER reject_cancel')
            call(cancel, method='POST', status=204)
            call(cancel, method='POST', status=409)
            stopped = call(path)['job']
            assert stopped['state'] == 'cancelled' and 'rate_limits' not in stopped
            assert not db.execute('SELECT 1 FROM import_rate_limits').fetchall()
            assert not db.execute('SELECT 1 FROM import_queue').fetchall()
        Forge.pause, Forge.retry_after = False, 1
        selection['name'] = 'from-github-complete'
        ticket = call(base, dict(plan, confirmation=call(preview, plan)['confirmation']), 202)
        path = base+'/'+ticket['id']
        imports['wait'](path, admin, lambda j: j['state'] not in ('queued', 'running'))
        report = call(path)
        assert report['job']['imported'] == 1 and len(report['items'][0]['summary']['contributors']) == 3
        row, = report['items']
        assert 'retry' not in row
        retry = dict(plan, retry_item=row['item']['id'], collision='fail')
        for endpoint in [preview, base]:
            call(endpoint, dict(retry, collision='skip'), 400)
            call(endpoint, retry, 404, token=member)
            call(endpoint, retry, 409)
        assert 'retry_item' in spec['components']['schemas']['ImportRequest']['properties']
        assert 'retry' in spec['components']['schemas']['ImportResult']['properties']
        assert set(spec['components']['schemas']['ImportRetry']['required']) == {'history', 'remote_id', 'job_id'}
        failed = dict(plan, collision='fail', repositories=[dict(selection, name='retry-schema')])
        confirmed = call(preview, failed)['confirmation']
        Forge.on_fetch = lambda: setattr(Forge, 'account', imports['OTHER'])
        parent = base + '/' + call(base, dict(failed, confirmation=confirmed), 202)['id']
        imports['wait'](parent, admin, lambda j: j['state'] not in ('queued', 'running'))
        Forge.account = imports['WRITER']
        failed_row, = call(parent)['items']
        assert failed_row['retry'] == dict(history=True, remote_id=snapshot['items'][0]['remote_id'], job_id=None)
        retry = dict(failed, retry_item=failed_row['item']['id'])
        ticket = call(base, dict(retry, confirmation=call(preview, retry)['confirmation']), 202)
        assert call(parent)['items'][0]['retry']['job_id'] == ticket['id']
        child = base + '/' + ticket['id']
        imports['wait'](child, admin, lambda j: j['state'] not in ('queued', 'running'))
        assert call(child)['job']['state'] == 'succeeded'
        call(base, dict(retry, confirmation=ticket['confirmation']), 409)
        assert {'contributors', 'unclaimed'} <= set(spec['components']['schemas']['ImportSummary']['required'])
        print('Imports: TLS, Git publication, account logout during provider I/O, SSE, owner scope and audit rollback OK')

    call('auth/status', token=None)
    call('auth/me')
    invite = call('admin/members', dict(username='alice'), 201)
    alice = call('auth/login', dict(username='alice', password=invite['initial_password']), token=None)['token']
    api('openapi.json', token=alice, status=403)
    call('ssh-keys', token=alice, status=403)
    alice_password = secrets.token_hex(20)
    call('auth/change-password', dict(username='alice', password=alice_password), token=alice)
    assert api('openapi.json', token=alice) == spec
    api('admin/audit/search', {}, alice, 403)
    for token, status in ((None, 401), (alice, 403), (fixture['STATIC'], 403)):
        api('admin/usage', token=token, status=status)
        api('admin/usage?month=2024-02', token=token, status=status)
        call('admin/storage', token=token, status=status)
    volume = call('admin/storage')
    assert volume.keys() == {'reserve_bytes', 'disk_available_bytes', 'disk_total_bytes'}
    assert volume['reserve_bytes'] == 1 << 30 and 0 <= volume['disk_available_bytes'] <= volume['disk_total_bytes']
    storage = root.evolve(schema=spec['components']['schemas']['DataVolume'])
    assert storage.is_valid(dict(volume, disk_available_bytes=None, disk_total_bytes=None))
    assert not storage.is_valid(dict(volume, reserve_bytes=0))
    quota = dict(limit_bytes=1 << 20, used_bytes=1025, reserved_bytes=2048)
    assert storage.is_valid(dict(volume, import_quota=quota))
    assert storage.is_valid(dict(volume, import_quota=dict(quota, used_bytes=None, reserved_bytes=None)))
    for bad in [None, {}, dict(quota, used_bytes=-1), dict(quota, reserved_bytes=-1),
                dict(quota, limit_bytes=1048577), dict(quota, limit_bytes=1 << 41)]:
        assert not storage.is_valid(dict(volume, import_quota=bad))
    for field in quota:
        assert not storage.is_valid(dict(volume, import_quota={k: v for k, v in quota.items() if k != field}))
    for key in volume:
        assert not storage.is_valid({k: v for k, v in volume.items() if k != key})
    empty = call('admin/usage')
    assert len(empty['days']) == 30 and not any(day['requests'] for day in empty['days'])
    assert not empty['models'] and not empty['repositories']
    assert empty['as_of'] == empty['days'][-1]['label']
    month = call('admin/usage?month=2024-02')
    assert [d['label'] for d in month['days']] == [f'2024-02-{n:02}' for n in range(1, 30)]
    current = call('admin/usage?month=' + empty['as_of'][:7])
    assert current['days'][0]['label'] == empty['as_of'][:7] + '-01'
    assert current['days'][-1]['label'] == empty['as_of']
    for invalid in ['month=2024-00', 'month=2024-13', 'month=2024-2', 'month=9999-12', 'month=',
                    'month=2024-01&month=2024-02', 'unexpected=1']:
        call('admin/usage?' + invalid, status=400)
    identity = dict(username='author', display_name='Author')
    call('users', identity, 201)
    call('users', identity)
    call('users')
    org = call('organizations', dict(name='Team', slug='team'), 201)
    call('organizations')
    members = 'admin/organizations/' + org['id'] + '/members'
    call(members, dict(role='guest', user_id=invite['user']['id'], expected_revision=call(members)['revision']))
    check_organization_teams(call, spec, admin, alice, org['id'], invite['user']['id'])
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
    key = directory / 'contract-key'
    subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', key], check=True, timeout=10)
    check_vault(call, spec, alice, key, extra_secrets)
    check_git_keys(call, alice, key)
    call('auth/logout', method='POST', token=alice, status=204)
    call('ssh-keys', token=alice, status=401)
    call('git-keys', token=alice, status=401)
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

    for endpoint, grant in [('git-tokens', dict(title='pull', writable=False)),
                            ('admin/agent-git-tokens', dict(username='assistant', scope='test'))]:
        request = dict(grant, repository_id=repo['id'], days=1)
        for token, status in ((None, 401), (fixture['STATIC'], 403), (alice, 401)):
            call(endpoint, token=token, status=status)
            call(endpoint, request, status, token=token)
            call(endpoint + '/missing/revoke', method='POST', status=status, token=token)
        api(endpoint, dict(request, days=0), admin, 400)
        api(endpoint, dict(request, repository_id='x' * 16384), admin, 413)
        api(endpoint, dict(request, issuer='admin'), admin, 422)
        receipt = call(endpoint, request, 201)
        extra_secrets.append(receipt['token'])
        call(endpoint, request, 409)
        api('openapi.json', token=receipt['token'], status=401)
        assert call(endpoint)['items'] == [receipt['item']]
        revoke = endpoint + '/' + receipt['item']['id'] + '/revoke'
        call(revoke, method='POST', status=204)
        call(revoke, method='POST', status=404)
        assert not call(endpoint)['items']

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
    assert stale['code'] == 'branch_changed' and stale['error'] == 'branch changed while editing'
    item, = stale['items']
    assert stale['current_head'] == head and item['missing'] and item['previous']['content'] == 'new\n'
    call(code + 'new-file', dict(branch='topic', expected_head=base, path='other'), 409)
    policy = code + 'path-approvals'
    fresh = call('auth/login', dict(username='alice', password=alice_password), token=None)['token']
    update = dict(revision=0, rules='# reviewed\ndemo.txt @admin\ndemo.txt @admin')
    for token, status in [(None, 401), (alice, 401), (fixture['STATIC'], 403), (fresh, 403)]:
        call(policy, token=token, status=status)
        call(policy, update, status, method='PUT', token=token)
    for rules in ['../invalid @admin', '* @alice', '#'+('界'*10923), '\n'.join(f'file{i} @admin' for i in range(129))]:
        call(policy, dict(update, rules=rules), 400, method='PUT')
    api(policy, dict(update, actor='admin'), admin, 422, method='PUT')
    api(policy, dict(update, rules='x'*(256*1024)), admin, 413, method='PUT')
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        db.executescript('''CREATE TRIGGER reject_policy BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='path_policy.updated' BEGIN SELECT RAISE(ABORT,'fixture'); END;''')
        api(policy, update, admin, 500, method='PUT')
        db.executescript('DROP TRIGGER reject_policy;')
        assert call(policy) == dict(revision=0, rules='')
        saved = call(policy, update, method='PUT')
        assert saved == dict(revision=1, rules='demo.txt @admin')
        assert call(policy, dict(update, rules=''), 409, method='PUT')['error'] == 'path_policy_changed'
        assert call(policy) == saved
        event, = db.execute("SELECT event FROM audit_log WHERE event->>'$.event'='path_policy.updated'")
        actor, = db.execute("SELECT id FROM users WHERE username='admin'").fetchone()
        assert json.loads(event[0])['rules'] == [['demo.txt', actor]] and json.loads(event[0])['actor'] == actor
    print('Path approvals: original admin, bounded rules, audit rollback, canonical receipt and stale revision OK')
    project = dict(owner='admin', repository='demo', title='Contract')
    pull = call('pull-requests', dict(project, source_branch='topic'), 201)
    check_dashboard(call, admin, fresh, pull['id'])
    pr = 'pull-requests/' + pull['id']
    call('pull-requests')
    call(pr)
    revision = call(pr, dict(action='edit', expected_revision=0, title='Review', body=''), method='PATCH')['edit_revision']
    pins = dict(expected_revision=revision, source_oid=head, target_oid=base)
    diff = call(pr + '/diff')
    assert diff['pr_id'] == pull['id'] and diff['edit_revision'] == revision
    assert diff['source_oid'] == head and diff['target_oid'] == base
    anchor = dict(path='demo.txt', side='source', line=1)
    reviews = pr + '/reviews'
    assert call(pr + '/history') == dict(pr_id=pull['id'], items=[])
    call('pull-requests/missing/history', status=404)
    for endpoint in ('pull-requests', pr, reviews, pr + '/diff', pr + '/history'):
        req = Request(api.__globals__['base'] + '/api/v1/' + endpoint, headers={'Authorization': 'Bearer ' + admin})
        with urlopen(req, timeout=10) as response:
            assert response.headers['Cache-Control'] == 'private, no-store'
            assert json.load(response) == call(endpoint, token=fixture['STATIC'])
        call(endpoint, token=alice, status=401)
        if endpoint != 'pull-requests':
            call(endpoint, token=fresh, status=403)
    assert pull['id'] not in {entry['id'] for entry in call('pull-requests', token=fresh)['items']}
    note = dict(pins, decision='comment', body='line', anchor=anchor)
    api(reviews, note, fixture['STATIC'], 401)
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
    merged = call(pr + '/diff')
    assert merged['merge_method'] == 'squash' and 'path_approvals' not in merged
    for name in ('pr_id', 'edit_revision', 'source_oid', 'target_oid', 'patch', 'files'):
        assert merged[name] == diff[name]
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
    # A bound, non-listening loopback socket gives a deterministic connection refusal.
    with socket.socket() as refused:
        refused.bind(('127.0.0.1', 0))
        model = call('models', dict(name='local', model='demo', base_url=f'http://127.0.0.1:{refused.getsockname()[1]}/v1',
                                    api_key=secrets.token_hex(16)), 201)['id']
        probe = f'models/{model}/probe'
        for token in (fixture['STATIC'], fresh):
            for mode in ('vision', 'reasoning', 'context'):
                call(probe, dict(capability=mode), 403, token=token)
        call('models/missing/probe', {}, 404)
        for invalid in (dict(capability='unknown'), dict(prompt='custom'), dict(image_url='file:///private')):
            api(probe, invalid, admin, 422)
        api(probe, dict(capability='x'*4096), admin, 413)
        report = call(probe, method='POST')
        assert report['result'] == 'unavailable' and report['capability'] == 'tools'
        call(probe, dict(capability='streaming'), 429)
        call(probe, dict(capability='context'), 429)
    check_harness(call, directory, admin, fresh, model)
    call(code + 'models', dict(coder=model), method='PUT')
    models = call(code + 'models')['items']
    task = call('tasks', project, 201)
    call('tasks')
    call('tasks/' + task['id'])
    other_run = call('tasks/' + task['id'] + '/runs', {}, 201)['id']
    preview = dict(repository_id=repo['id'], default_branch='main', models=models,
                   issue=dict(id=issue['id'], expected_revision=linked['edit_revision']))
    request = dict(request_id=secrets.token_hex(16), task=project, preview=preview)
    run = call('task-runs', request, 201)
    assert run == call('task-runs', request, 201)
    call('runs')
    call('runs/' + run['id'])
    children = 'runs/' + run['id'] + '/children'
    assert call(children) == call(children, token=fixture['STATIC']) == dict(items=[])
    call('runs/missing/children', status=404)
    call(children, token=fresh, status=403)
    check_snapshots(call, directory, run['id'], fresh, alice)
    check_checkpoints(call, directory, run['id'], other_run, admin, fresh, alice)
    call('tasks/' + task['id'], token=fresh, status=403)
    for endpoint in ('bootstrap', 'notifications', 'tasks', 'tasks/'+task['id'], 'runs', children,
                     'users', 'organizations', 'servers', 'repositories', 'deployments', 'deployments?limit=4',
                     'deployments?outcome=failed&prefix=abc'):
        req = Request(api.__globals__['base'] + '/api/v1/' + endpoint, headers={'Authorization': 'Bearer ' + admin})
        with urlopen(req, timeout=10) as response:
            assert response.headers['Cache-Control'] == 'private, no-store', endpoint
        api(endpoint, token=alice, status=401)
    pins = 'runs/' + run['id'] + '/models'
    assert call(pins) == call(pins, token=fixture['STATIC']) == dict(run_id=run['id'], items=models)
    for endpoint in (pins, code+'models'):
        for token, status in [(None, 401), (alice, 401), (fresh, 403)]:
            call(endpoint, token=token, status=status)
    call('runs/missing/models', status=404)
    call('repositories/admin/missing/models', status=404)
    check_budget(call, directory, admin, fresh, model, run['id'], extra_secrets)
    credential = call(f'models/{model}/tokens', dict(run_id=run['id']), 201)
    extra_secrets.append(credential['token'])
    token_id = credential['token_id']
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.executemany('''INSERT INTO gateway_usage(id,token_id,model_id,run_id,created_at,input_tokens,output_tokens)
            VALUES(?,?,?,?,datetime('now',?),?,?)''', [(str(i), token_id, model, run['id'], date, n, n+1)
             for i, (date, n) in enumerate([('-30 days', 100), ('-29 days', 10), ('-1 minute', 20), ('+1 day', 50)])])
        db.executemany('''INSERT INTO harness_metrics(model_id,run_id,attempt,role,harness,steps,tool_parse_failures,edit_failures,loops)
            VALUES(?,?,?,'coder',?,?,0,1,0)''', [(model, run['id'], f'try-{n}', models[0]['harness'], n) for n in (1, 3)])
        report_ids = [str(uuid4()), str(uuid4())]
        legacy = json.dumps([dict(id=k, passed=False, message='missing') for k in ('base_url', 'model_name', 'protocol')])
        db.executemany('''INSERT INTO harness_adaptation_reports(id,model_id,selected_harness,status,score,checks,created_at)
            VALUES(?,?,'minimal@1','needs_retest',0,?,'2026-01-01 00:00:00')''', [(key, model, legacy) for key in report_ids])
    reports = f'models/{model}/adaptation-reports'
    result = call(reports)
    assert result == call(reports, token=fixture['STATIC'])
    assert [row['id'] for row in result['items']] == report_ids[::-1]
    assert all(row['model_id'] == model for row in result['items'])
    assert result['health'] == dict(samples=2, steps=4, tool_parse_failures=0, edit_failures=2, loops=0)
    call('models/missing/adaptation-reports', status=404)
    usage = f'models/{model}/usage'
    assert call(usage) == call(usage, token=fixture['STATIC']) == dict(
        items=[dict(model_id=model, run_id=run['id'], requests=4, input_tokens=180, output_tokens=184)],
        harness=[dict(run_id=run['id'], role='coder', harness=models[0]['harness'], attempts=2, steps=4,
                      tool_parse_failures=0, edit_failures=2, loops=0)])
    call('models/missing/usage', status=404)
    for token, status in [(None, 401), (alice, 401), (fresh, 403)]:
        call(usage, status=status, token=token)
        call(reports, status=status, token=token)
        call(f'models/{model}/tokens', dict(run_id=run['id']), status, token=token)
        call(f'models/{model}/tokens/{token_id}/revoke', method='POST', status=status, token=token)
    report = call('admin/usage')
    assert len(report['days']) == len({d['label'] for d in report['days']}) == 30
    assert report['days'][0]['input_tokens'] == 10
    assert sum(day['output_tokens'] for day in report['days']) == 32
    for group, label in [('models', 'local'), ('repositories', 'admin/demo')]:
        assert report[group] == [dict(label=label, requests=2, input_tokens=30, output_tokens=32,
                                      cost=dict(settled_requests=0, reserved_requests=0, unpriced_requests=2,
                                                settled_microcents='0', reserved_microcents='0'))]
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
        # Windows locks bytes in the live WAL index. Inspect the live database
        # and WAL now, and all files (including -shm) after server shutdown.
        extra_secrets.extend([hook['secret'], target.split('/')[-1]])
        assert not any(v in json.dumps(result) for v in extra_secrets)
        for name in ('jewel.db', 'jewel.db-wal'):
            data = (directory / name).read_bytes()
            assert not any(v.encode() in data for v in extra_secrets), name
    finally:
        db.close()
    check_hook_history(call, directory, hooks, action, admin, fresh, alice, extra_secrets)
    check_run_control(call, admin, fresh, task, directory)
    call(action, dict(action='remove'), 204)
    call(action, dict(action='test'), 404)
    assert not call(hooks)['items']
    check_workflow_values(call, spec, admin, fresh, org['id'], model, extra_secrets)
    check_workflow_triggers(call, directory, admin, fresh, replay)
    check_model_choices(call, admin, fresh, invite['user']['id'], model, directory, extra_secrets)
    check_chat(call, spec, check, admin, extra_secrets, directory)
    for key, field in [('RepositoryBranchRequest', 'from_branch'), ('CreatePullRequestRequest', 'target_branch')]:
        definition = spec['components']['schemas'][key]
        assert field not in definition['required'] and definition['properties'][field]['type'] == 'string'
        assert 'default' not in definition['properties'][field]
    for invalid in ['HEAD', '-option', 'agent', 'agent/run', 'bad..name', 'test\u3000', '界'*84]:
        call('repositories', dict(owner='admin', name='invalid', default_branch=invalid), 400)
    assert not (directory / 'repos/admin/invalid.git').exists()
    for field in ['source_branch', 'target_branch']:
        api('pull-requests', {**project, 'source_branch': 'topic', field: 'bad..branch'}, admin, 400)
    for i, default in enumerate(['next/start', 'refs/tags/v1', 'a'*40]):
        name = f'custom-{i}'
        created = call('repositories', dict(owner='admin', name=name, default_branch=default), 201)['repository']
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
        if not i:
            check_default_branch(call, directory, admin, fresh, created, default, oid)
    for route, size, method in [('ssh-keys', 128 * 1024, 'POST'), (code + 'search', 8192, 'POST'), (code + 'tags', 32768, 'POST'),
                                (code + 'new-file', 8192, 'POST'), (members, 4096, 'POST'),
                                 (prefix + '/visibility', 4096, 'POST'), (hooks, 4096, 'POST'),
                                (pr, 640 * 1024, 'PATCH'), (pr + '/merge', 4096, 'POST')]:
        api(route, dict(payload='x' * size), admin, 413, method=method)
    check_outer_limit(code + 'commit', admin)
    file_schema = root.evolve(schema=spec['components']['schemas']['RepositoryFileChange'])
    assert file_schema.is_valid(dict(path='a', content=None)) and not file_schema.is_valid(dict(path='a'))
    for op in routes.values():
        if op['operationId'] in ('create_run', 'merge_pull_request', 'probe', 'dispatch_agent'):
            body = op['requestBody']
            assert not body.get('required')
            schema = root.evolve(schema=body['content']['application/json']['schema'])
            assert schema.is_valid({}) and not schema.is_valid(None)
    check_oauth(call, directory, admin, fresh, extra_secrets)
    check_imports(fresh)
    check_enrollment(call, spec, admin, fresh, extra_secrets)
    check_server_settings(call, directory, admin, fresh, spec)
    check_handoff(call, directory, admin, fresh, task)
    check_proxy(call, spec, admin, fresh)
    check_deployment_history(call, directory, admin, fresh, invite['user']['id'], task['id'])
    check_release(call, directory, spec, admin, fresh, model)
    check_team_approvals(call, spec, admin, fresh, extra_secrets)
    check_rename(call, spec, admin, fresh, password, extra_secrets)
    check_repository_trash(call, spec, admin, fresh, password, extra_secrets, org['id'])
    check_registries(call, spec, admin, fresh, password, extra_secrets, directory)
    check_registry_pulls(call, directory, admin, fresh, extra_secrets)
    call('audit', {}, 403, token=fresh)
    # Creation recovery deliberately revokes all of Alice's sessions.
    check_creation(directory, admin, fresh, invite['user']['id'])
    check_audit(call, directory, admin, fresh)
    ids = {op['operationId'] for op in routes.values()}
    assert len(ids) == len(routes)
    compose = {spec['paths'][path][verb]['operationId'] for path, verb in ROUTES.values()}
    assert ids - seen == compose, ids - seen
    print(f"OpenAPI {spec['openapi']}: {len(spec['paths'])} paths, {len(seen)} live operations, "
          f"{len(compose)} remote denials (success requires Compose or KVM), {len(spec['components']['schemas'])} schemas; "
          "CLI/HTTP, roles, body limits and revisions OK")


if __name__ == '__main__':
    contract = export()
    extra_secrets = []
    with tempfile.TemporaryDirectory() as tmp:
        host = Path(tmp) / 'host'
        subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', host], check=True, timeout=10)
        with fixture['instance'](Forge, git_host_key=host, extra_secrets=extra_secrets) as (directory, admin, password):
            exercise(contract, directory, admin, extra_secrets, password)
