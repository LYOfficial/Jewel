# SPDX-License-Identifier: GPL-3.0-or-later
"""Merge one deliberate HTTP 503 in the disposable loopback worker demo. Leave delivery on hold."""
from hashlib import sha1, sha256
from pathlib import Path
import re
import time

import demo_worker_merge as first
import demo_worker_release as release
from demo_worker_verify import ID, require, same_json


TITLE = 'Exercise isolated rollback'
DESCRIPTION = 'Return HTTP 503 on the isolated health endpoint'
PROMPT = TITLE + '\n' + DESCRIPTION
EDIT = dict(path='health.py', old='send_response(200)', new='send_response(503)')
OID = re.compile('[0-9a-f]{40}')
STATES = ('Created', 'Queued', 'Planning', 'Working', 'PrCreated', 'Reviewing', 'Approved', 'Merging', 'Merged')


def _matches(record, **fields):
    return all(key in record and same_json(record[key], value) for key, value in fields.items())


def _blob(text):
    # The cluster's Git helper strips stdout. Compare the Git blob ID to include the final newline.
    data = text.encode()
    return sha1(f'blob {len(data)}\0'.encode() + data, usedforsecurity=False).hexdigest()


def _fetch(git, branch):
    git('fetch', '-q', 'origin', 'refs/heads/' + branch)
    oid = git('rev-parse', 'FETCH_HEAD')
    require(OID.fullmatch(oid), 'invalid fetched revision')
    return oid


def _fixture(api, git, previous, server, runners, before):
    require(OID.fullmatch(previous) and ID.fullmatch(server) and server not in runners.values()
            and before.count(EDIT['old']) == 1 and re.fullmatch(r'http://127\.0\.0\.1:[1-9][0-9]{0,4}/git/acme/e2e-api\.git',
                                                               git('remote', 'get-url', '--all', 'origin')),
            'expected isolated worker repository and target')
    require(_fetch(git, 'main') == previous and git('rev-parse', previous + ':health.py') == _blob(before)
            and git('rev-parse', previous + ':health.md') == _blob(first.DOCUMENT), 'unexpected first merge')
    actor = api('auth/me')['identity']
    user = actor['user']
    require(actor['is_superadmin'] is True and actor['must_change_password'] is False
            and user['kind'] == 'human' and ID.fullmatch(user['id']), 'expected active human administrator')
    hosts = {(s['id'], s['role'], s['name'], s['host']) for s in api('servers')['items']}
    require(hosts == {(runners['linux'], 'worker', 'worker-a', '127.0.0.2'),
                      (runners['secondary'], 'worker', 'worker-d', '127.0.0.3'),
                      (runners['report'], 'trusted', 'trusted-c', '127.0.0.4'),
                      (server, 'deploy', 'deploy-b', '127.0.0.5')} and len(set(runners.values())) == 3,
            'expected isolated loopback guests')
    repo, = api('repositories')['items']
    healthy, = api('deployments')['items']
    prior = healthy['run_id']
    require(_matches(repo, owner='acme', name='e2e-api', visibility='private', default_branch='main')
            and _matches(healthy, server_id=server, state='succeeded', health='healthy', revision=previous)
            and ID.fullmatch(prior), 'expected first healthy private deployment')
    original = api('runs/' + prior)
    require(_matches(original, id=prior, state='Succeeded') and ID.fullmatch(original['task_id'])
            and _matches(api('tasks/' + original['task_id']), repository_id=repo['id'], title=first.TITLE),
            'unexpected original task')
    saved = api('repositories/acme/e2e-api/models')
    models = saved['items']
    require(saved['repository_id'] == repo['id'] and len(models) == 2
            and api(f'runs/{prior}/models') == dict(run_id=prior, items=models), 'changed model bindings')
    profiles = {m['id']: m for m in api('models')['items']}
    for binding, role, name, harness in zip(models, ('coder', 'reviewer'), ('mock-agent', 'mock-reviewer'),
                                            ('minimal@1', 'jewel-native@1'), strict=True):
        profile = profiles[binding['model_id']]
        spec = dict(model=name, harness=harness, protocol='openai_compatible')
        require(binding == dict(spec, role=role, model_id=profile['id'])
                and _matches(profile, **spec, scope='repository:acme/e2e-api', name=name)
                and re.fullmatch(r'http://127\.0\.0\.1:[1-9][0-9]{0,4}', profile['base_url']),
                'unexpected fixture model')
    return user, repo['id'], original, models


def _wait(api, run, task, actor, models):
    path = 'runs/' + run
    version = 1
    with release.budget() as deadline:
        while True:
            release.check_deadline(deadline)
            current = api(path)
            state = current['state']
            require(state in STATES[version:6] and _matches(current, id=run, task_id=task, rework_count=0,
                                                          state_version=STATES.index(state)), 'wrong review state')
            version = current['state_version']
            if state == 'Reviewing':
                rows = api(path + '/events')['items']
                release.check_deadline(deadline)
                require(all(same_json(row['sequence'], i) for i, row in enumerate(rows)), 'missing run event')
                events = [release.receipt_json(row['message']) for row in rows if row['message'].startswith('{')]
                selected = dict(kind='models.selected', run_id=run, models=models)
                queued = dict(kind='agent.queued', actor=actor, auto_checks=False, post_merge_checks=False,
                              run_checks=False, run_oid=None)
                kinds = [event['kind'] for event in events[2:]]
                require(same_json(events[:2], [selected, queued]) and kinds in (first.ROUND[:-2], first.ROUND[:-1], first.ROUND),
                        'unexpected dispatch or review history')
                if kinds == first.ROUND:
                    require([row['state'] for row in rows] == ['Created', 'Created', 'Queued', 'Planning',
                            *(['Working'] * 11), 'PrCreated', 'Reviewing', 'Reviewing', 'Reviewing']
                            and events[-1]['verdict'] == 'approve', 'expected one approved publication')
                    return rows, events[2:]
            time.sleep(1)


def _checkpoint(api, run, transcript, checkpoint, before, after):
    start, read, result, edit, saved, _, metrics, finish = transcript
    require(all(event['run_id'] == run for event in transcript) and start['data']['prompt'] == PROMPT
            and _matches(metrics['data'], role='coder', harness='minimal@1', steps=3, loops=0,
                         tool_parse_failures=0, edit_failures=0) and same_json(finish['data']['steps'], 3),
            'wrong isolated coder execution')
    receipt = dict(path='health.py', replacements=1, sha256=sha256(after.encode()).hexdigest())
    for request, response, call, name, args, output in (
        (read, result, 'text_0', 'read', dict(path='health.py'), before),
        (edit, saved, 'text_1', 'edit', EDIT, receipt),
    ):
        require(same_json(request['data'], dict(call_id=call, name=name, args=args))
                and same_json(response['data'], dict(call_id=call, name=name, result=output)), 'wrong health edit')
    commit = checkpoint['checkpoint']
    replay = api(f'runs/{run}/checkpoints/{commit}')
    files = replay['files']
    manifest = dict(run_id=run, business_commit=checkpoint['business_commit'], role='coder', redactions=0,
                    harness='minimal@1', reviewer_harness='jewel-native@1')
    require(_matches(replay, run_id=run, commit=commit)
            and files.keys() == {'manifest.json', 'usage.json', 'tools.ndjson', 'transcript.ndjson', 'plan.md'}
            and same_json(release.receipt_json(files['manifest.json']), manifest) and files['plan.md'] == PROMPT
            and same_json(release.receipt_json(files['usage.json']), finish['data']['usage']), 'wrong checkpoint')
    for name, expected in [('transcript.ndjson', transcript), ('tools.ndjson', transcript[1:5])]:
        replayed = [release.receipt_json(line) for line in files[name].splitlines()]
        require(same_json(replayed, expected), 'wrong checkpoint replay')


def _publication(api, git, run, repo, previous, models, runners, events, before):
    assigned, checkout, *transcript, checkpoint, published, started, verdict = events
    source, commit, pr_id = published['source_oid'], checkpoint['checkpoint'], published['pull_request_id']
    require(assigned['worker'] in (runners['linux'], runners['secondary']) and ID.fullmatch(assigned['attempt'])
            and checkout['attempt'] == assigned['attempt'] and checkout['data'] == dict(base=previous, sandbox='bubblewrap')
            and OID.fullmatch(source) and OID.fullmatch(commit) and len({previous, source, commit}) == 3
            and _matches(checkpoint, run_id=run, business_commit=source, redactions=0), 'wrong publication')
    after = before.replace(EDIT['old'], EDIT['new'])
    _checkpoint(api, run, transcript, checkpoint, before, after)
    identity = dict(pull_request_id=pr_id, model_id=models[1]['model_id'], source_oid=source)
    require(ID.fullmatch(pr_id) and ID.fullmatch(verdict['review_id']) and _matches(started, **identity)
            and _matches(verdict, **identity, target_oid=previous, run_id=run), 'wrong review identity')
    pr = 'pull-requests/' + pr_id
    branch = 'agent/' + run
    detail = api(pr)
    require(_matches(detail, id=pr_id, repository_id=repo, title=TITLE, state='open', edit_revision=0,
                     source_branch=branch, target_branch='main',
                     publication=dict(run_id=run, source_oid=source, checkpoint=commit)), 'wrong pull request')
    pair = dict(source_oid=source, target_oid=previous)
    review, = api(pr + '/reviews')['items']
    require(_matches(review, **pair, id=verdict['review_id'], pull_request_id=pr_id, edit_revision=0,
                     reviewer='jewel[reviewer]', decision='approve', confidence=0.96, findings=[])
            and release.receipt_json(review['body']) == dict(verdict='approve', confidence=0.96, findings=[]),
            'wrong independent review')
    require(_fetch(git, branch) == source and git('log', '-1', '--format=%P', source) == previous
            and git('diff', '--name-status', previous, source) == 'M\thealth.py'
            and git('ls-tree', source, '--', 'health.py') == f'100644 blob {_blob(after)}\thealth.py',
            'wrong agent commit')
    diff = api(pr + '/diff')
    files = [dict(path='health.py', start=0, additions=1, deletions=1, binary=False)]
    patch = git('diff', '--binary', '--no-color', '--no-renames', '--unified=3', previous, source, '--') + '\n'
    require(_matches(diff, **pair, pr_id=pr_id, edit_revision=0, source_branch=branch, target_branch='main',
                     files=files, patch=patch) and 'merge_oid' not in diff, 'wrong Git patch')
    return pr, dict(pair, expected_revision=detail['edit_revision']), review, patch


def merge_failure(api, git, previous, server, runners) -> tuple[str, str, dict]:
    """Reuse the live demo checkout and pinned models after the first successful delivery."""
    before = Path(__file__).with_name('demo-service').joinpath('health.py').read_text(encoding='utf-8')
    user, repo, original, models = _fixture(api, git, previous, server, runners, before)
    spec = dict(title=TITLE, description=DESCRIPTION, mode='single', merge_policy='agent_plus_human', max_rework=0)
    task = api('tasks', dict(spec, owner='acme', repository='e2e-api'), 201)
    require(_matches(task, **spec, repository_id=repo) and ID.fullmatch(task['id'])
            and task['id'] != original['task_id'], 'wrong failure task')
    created = api('tasks/' + task['id'] + '/runs', {}, 201)
    run = created['id']
    path = 'runs/' + run
    require(ID.fullmatch(run) and run != original['id'] and _matches(created, task_id=task['id'], state='Created',
            state_version=0, rework_count=0) and api(path + '/models') == dict(run_id=run, items=models),
            'wrong new run or model snapshot')
    bound = release.bind(api, run, previous, server)
    api(path + '/dispatch', {}, 202)
    rows, events = _wait(api, run, task['id'], user['id'], models)
    pr, pins, review, patch = _publication(api, git, run, repo, previous, models, runners, events, before)
    source, pr_id = pins['source_oid'], review['pull_request_id']
    require(api(path + '/jobs') == dict(items=[]) and same_json(api(path + '/release'), bound),
            'unexpected workflow or changed release')
    blocked = api(pr + '/merge', pins, 409)
    branch = 'refs/heads/agent/' + run
    require(blocked['code'] == 'invalid_transition' and 'require human approval' in blocked['message']
            and git('ls-remote', 'origin', 'refs/heads/main').split() == [previous, 'refs/heads/main']
            and git('ls-remote', 'origin', branch).split() == [source, branch]
            and same_json(api(pr + '/reviews')['items'], [review]) and same_json(api(path + '/events')['items'], rows)
            and _matches(api(path), id=run, task_id=task['id'], state='Reviewing', state_version=5, rework_count=0),
            'missing administrator gate or changed review')
    body = 'Verified the single HTTP 503 edit for the isolated rollback exercise.'
    human = api(pr + '/reviews', dict(pins, decision='approve', body=body), 201)
    require(ID.fullmatch(human['id']) and human['id'] != review['id'] and _matches(human, pull_request_id=pr_id,
            reviewer=user['username'], source_oid=source, target_oid=previous, edit_revision=pins['expected_revision'],
            decision='approve', body=body) and same_json(api(pr + '/reviews')['items'], [review, human]),
            'administrator approval was not preserved')
    result = api(pr + '/merge', pins)
    require(_matches(result, id=pr_id, state='merged', edit_revision=pins['expected_revision']), 'merge failed')
    merged = _fetch(git, 'main')
    require(merged not in (previous, source) and git('log', '-1', '--format=%P', merged) == f'{previous} {source}'
            and git('rev-parse', merged + '^{tree}') == git('rev-parse', source + '^{tree}')
            and _matches(api(pr + '/diff'), pr_id=pr_id, edit_revision=pins['expected_revision'], source_oid=source,
                         target_oid=previous, merge_oid=merged, merge_method='merge', patch=patch), 'wrong merged main')
    actor, _, current, _, history = release.pending(api, bound, previous, merged, rework_count=0)
    require(actor == user['id'] and _matches(current, task_id=task['id'], state_version=STATES.index('Merged'))
            and same_json(history[:-3], rows) and [row['state'] for row in history[-3:]] == list(STATES[-3:])
            and api(path + '/jobs') == dict(items=[]), 'unexpected merge history or workflow')
    return run, merged, bound
