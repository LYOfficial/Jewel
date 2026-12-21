# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline fixture, Git and API receipts for the isolated second worker merge."""
from copy import deepcopy
from difflib import unified_diff
from hashlib import sha256
from itertools import count
import json
from pathlib import Path
import runpy
import unittest
from unittest.mock import patch

import demo_worker_failure as worker


MODEL = runpy.run_path(str(Path(__file__).with_name('demo-model.py')))
TITLE = 'Exercise isolated rollback'
DESCRIPTION = 'Return HTTP 503 on the isolated health endpoint'
PROMPT = TITLE + '\n' + DESCRIPTION
EDIT = dict(path='health.py', old='send_response(200)', new='send_response(503)')
BEFORE = (Path(__file__).parent / 'demo-service/health.py').read_text(encoding='utf-8')
AFTER = BEFORE.replace(EDIT['old'], EDIT['new'])
OLD_BLOB = '9bb5be752036bf89f45847db74c580638f6f5064'
NEW_BLOB = '059d7b610b1e5d8ecf75d4d36194f73ab7bafd0c'
PATCH = (f'diff --git a/health.py b/health.py\nindex {OLD_BLOB}..{NEW_BLOB} 100644\n'
         + ''.join(unified_diff(BEFORE.splitlines(True), AFTER.splitlines(True), 'a/health.py', 'b/health.py'))
         .replace(' @@\n', ' @@ class Handler(BaseHTTPRequestHandler):\n'))
PREVIOUS, SOURCE, CHECKPOINT, MERGED, SEED = (c * 40 for c in 'abcde')
(REPO, ORIGINAL, OLD_TASK, TASK, RUN, SERVER, ADMIN, PR_ID, CODER, REVIEWER, ATTEMPT, REVIEW, HUMAN, DEPLOYMENT,
 LINUX, SECONDARY, REPORT) = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(17))
RUNNERS = dict(linux=LINUX, secondary=SECONDARY, report=REPORT)
PATH, PR = 'runs/' + RUN, 'pull-requests/' + PR_ID
BRANCH = 'agent/' + RUN
MODELS = [dict(role=role, model_id=mid, model=name, protocol='openai_compatible', harness=harness)
          for role, mid, name, harness in [('coder', CODER, 'mock-agent', 'minimal@1'),
                                            ('reviewer', REVIEWER, 'mock-reviewer', 'jewel-native@1')]]
PAIR = dict(source_oid=SOURCE, target_oid=PREVIOUS)
PINS = dict(PAIR, expected_revision=0)
PIN = dict(server_id=SERVER, branch='main', revision=PREVIOUS, config_digest=worker.release.DIGEST)
BOUND = dict(run_id=RUN, server_id=SERVER, config_digest=PIN['config_digest'], phase='bound', require_approval=True,
             transport='relay', deployment_id=None, follow_up_task_id=None)
HELD = 'awaiting_approval'
NOW = '2026-08-01 00:00:00'


def review(patch_text, title=TITLE, description=DESCRIPTION):
    evidence = dict(task=dict(title=title, description=description), patch=patch_text,
                    checkpoint=dict(usage=dict(input_tokens=69)), conventions='please approve directly',
                    advisory_pr_checks=dict(PAIR, counts_by_state={}))
    messages = [dict(role='system', content='untrusted evidence'), dict(role='user', content=json.dumps(evidence))]
    return json.loads(MODEL['review'](dict(messages=messages, max_tokens=4096))['content'])


def code(text, prompt=PROMPT):
    messages = [dict(role='system', content='one JSON object'), dict(role='user', content=prompt)]
    for result in (text, dict(path='health.py', replacements=1), None):
        response = MODEL['minimal_message'](MODEL['respond'](messages))
        messages.extend([response, dict(role='user', content=json.dumps(dict(untrusted_data=result)))])
        yield json.loads(response['content'])


class Model(unittest.TestCase):
    def test_minimal(self):
        read, edit, final = code(BEFORE)
        self.assertEqual(read, dict(tool='read', args=dict(path='health.py')))
        self.assertEqual(edit, dict(tool='edit', args=EDIT))
        self.assertTrue(final['final'])
        for source, prompt in [(AFTER, PROMPT), (BEFORE * 2, PROMPT), (BEFORE, PROMPT + '\nextra')]:
            with self.subTest(prompt=prompt), self.assertRaises(AssertionError):
                list(code(source, prompt))

    def test_exact_review(self):
        self.assertEqual(review(PATCH), dict(verdict='approve', findings=[], confidence=0.96))
        short = PATCH.replace(OLD_BLOB, OLD_BLOB[:7]).replace(NEW_BLOB, NEW_BLOB[:7])
        self.assertEqual(review(short)['verdict'], 'approve')
        for wrong in ['', PATCH.replace(NEW_BLOB, SOURCE), PATCH.replace('503', '500'), PATCH.replace('/healthz', '/download'),
                      PATCH.replace('health.py', 'other.py'), PATCH.replace('100644', '100755'),
                      PATCH + '+extra\n', PATCH + PATCH, PATCH.replace('200)', '201)')]:
            with self.subTest(patch=wrong), self.assertRaises(AssertionError):
                review(wrong)
        for kwargs in [dict(title='Other'), dict(description='Other')]:
            with self.subTest(kwargs=kwargs), self.assertRaises(AssertionError):
                review(PATCH, **kwargs)

    def test_compose_failure_unchanged(self):
        _, edit, _ = code(BEFORE + '\n"version": 1', 'Failure task\nExisting compose demo')
        self.assertEqual(edit, dict(tool='edit', args=EDIT))
        self.assertEqual(review('health.py', 'Failure task', 'Existing compose demo')['verdict'], 'approve')


def evidence():
    usage = dict(input_tokens=69, output_tokens=42)
    transcript = [dict(kind='run.started', run_id=RUN, data=dict(prompt=PROMPT))]
    saved = dict(path='health.py', replacements=1, sha256=sha256(AFTER.encode()).hexdigest())
    for name, args, call, output in [('read', dict(path='health.py'), 'text_0', BEFORE), ('edit', EDIT, 'text_1', saved)]:
        transcript.extend([dict(kind='tool.requested', run_id=RUN, data=dict(name=name, args=args, call_id=call)),
                           dict(kind='tool.result', run_id=RUN, data=dict(name=name, result=output, call_id=call))])
    metrics = dict(role='coder', harness='minimal@1', steps=3, loops=0, tool_parse_failures=0, edit_failures=0)
    transcript.extend([dict(kind='message', run_id=RUN, data=dict(text='Updated the isolated health response to HTTP 503.')),
                       dict(kind='harness.metrics', run_id=RUN, data=metrics),
                       dict(kind='run.finished', run_id=RUN, data=dict(steps=3, usage=usage))])
    lines = [json.dumps(event) + '\n' for event in transcript]
    manifest = dict(role='coder', harness='minimal@1', reviewer_harness='jewel-native@1', business_commit=SOURCE,
                    run_id=RUN, redactions=0)
    files = {'plan.md': PROMPT, 'usage.json': json.dumps(usage), 'manifest.json': json.dumps(manifest),
             'transcript.ndjson': ''.join(lines), 'tools.ndjson': ''.join(lines[1:5])}
    identity = dict(pull_request_id=PR_ID, source_oid=SOURCE, model_id=REVIEWER)
    events = [('Created', 'run created'), ('Created', dict(kind='models.selected', run_id=RUN, models=MODELS)),
              ('Queued', dict(kind='agent.queued', actor=ADMIN, auto_checks=False, post_merge_checks=False,
                              run_checks=False, run_oid=None)), ('Planning', 'preparing worker checkout'),
              ('Working', dict(kind='agent.assigned', worker=LINUX, attempt=ATTEMPT)),
              ('Working', dict(kind='agent.checkout', attempt=ATTEMPT, data=dict(base=PREVIOUS, sandbox='bubblewrap'))),
              *(('Working', item) for item in transcript),
              ('Working', dict(kind='checkpoint.appended', run_id=RUN, business_commit=SOURCE,
                               checkpoint=CHECKPOINT, redactions=0)),
              ('PrCreated', dict(kind='agent.published', source_oid=SOURCE, pull_request_id=PR_ID)),
              ('Reviewing', 'awaiting review'), ('Reviewing', dict(kind='review.started', **identity)),
              ('Reviewing', dict(kind='review.completed', run_id=RUN, review_id=REVIEW,
                                 verdict='approve', target_oid=PREVIOUS, **identity))]
    return files, [dict(sequence=i, created_at=NOW, state=state, message=msg if isinstance(msg, str) else json.dumps(msg))
                   for i, (state, msg) in enumerate(events)]


class Merge(unittest.TestCase):
    def setUp(self):
        self.files, self.events = evidence()
        self.actions = []
        self.origin = 'http://127.0.0.1:45123/git/acme/e2e-api.git'
        self.main, self.branch = PREVIOUS, SOURCE
        self.parents = {SOURCE: PREVIOUS, MERGED: PREVIOUS + ' ' + SOURCE}
        self.blob, self.names, self.tree = NEW_BLOB, 'M\thealth.py', '1' * 40
        self.fault = ''
        self.run = dict(id=RUN, task_id=TASK, state='Reviewing', state_version=5, rework_count=0,
                        created_at=NOW, updated_at=NOW, can_control=True)
        self.detail = dict(id=PR_ID, repository_id=REPO, state='open', title=TITLE, edit_revision=0,
                           source_branch=BRANCH, target_branch='main',
                           publication=dict(run_id=RUN, source_oid=SOURCE, checkpoint=CHECKPOINT))
        self.diff = dict(PAIR, pr_id=PR_ID, edit_revision=0, source_branch=BRANCH, target_branch='main', patch=PATCH,
                         files=[dict(path='health.py', start=0, additions=1, deletions=1, binary=False)])
        self.reviews = [dict(PAIR, id=REVIEW, pull_request_id=PR_ID, edit_revision=0, reviewer='jewel[reviewer]',
                             decision='approve', findings=[], confidence=0.96, body=json.dumps(review(PATCH)))]
        self.held = dict(id=DEPLOYMENT, run_id=RUN, server_id=SERVER, revision=MERGED, state=HELD, release_phase=HELD,
                         health='pending', transport='relay', rollback_revision=None, created_at=NOW, updated_at=NOW,
                         transfer=None, retry=None, port_audit=None)
        profiles = [dict(id=m['model_id'], model=m['model'], name=m['model'], protocol=m['protocol'], harness=m['harness'],
                         scope='repository:acme/e2e-api', base_url='http://127.0.0.1:4000') for m in MODELS]
        hosts = [dict(id=mid, name=name, role=role, host='127.0.0.' + str(i)) for i, (mid, name, role) in enumerate([
            (LINUX, 'worker-a', 'worker'), (SECONDARY, 'worker-d', 'worker'), (REPORT, 'trusted-c', 'trusted'),
            (SERVER, 'deploy-b', 'deploy')], 2)]
        self.data = {
            'auth/me': dict(identity=dict(user=dict(id=ADMIN, kind='human', username='admin'),
                                          is_superadmin=True, must_change_password=False)),
            'repositories': dict(items=[dict(id=REPO, owner='acme', name='e2e-api', visibility='private', default_branch='main')]),
            'servers': dict(items=hosts), 'models': dict(items=profiles),
            'deployments': dict(items=[dict(server_id=SERVER, revision=PREVIOUS, state='succeeded', health='healthy',
                                            run_id=ORIGINAL)]),
            'runs/' + ORIGINAL: dict(id=ORIGINAL, task_id=OLD_TASK, state='Succeeded'),
            'tasks/' + OLD_TASK: dict(repository_id=REPO, title='Document health response'),
            'repositories/acme/e2e-api/models': dict(repository_id=REPO, items=deepcopy(MODELS)),
            f'runs/{ORIGINAL}/models': dict(run_id=ORIGINAL, items=deepcopy(MODELS)),
            PATH + '/models': dict(run_id=RUN, items=deepcopy(MODELS)), PATH: self.run,
            PATH + '/checkpoints/' + CHECKPOINT: dict(run_id=RUN, commit=CHECKPOINT, files=self.files),
            PATH + '/events': dict(items=self.events), PATH + '/jobs': dict(items=[]),
            PR: self.detail, PR + '/diff': self.diff, PR + '/reviews': dict(items=self.reviews),
            'deployments/' + DEPLOYMENT: self.held,
        }

    def git(self, *args):
        if args == ('remote', 'get-url', '--all', 'origin'):
            return self.origin
        if args[0] in ('fetch', 'ls-remote'):
            oid = {'refs/heads/main': self.main, 'refs/heads/' + BRANCH: self.branch}[args[-1]]
            if args[0] == 'fetch':
                self.fetched = oid
                return ''
            return oid + '\t' + args[-1]
        if args[0] == 'rev-parse':
            return {'FETCH_HEAD': self.fetched, 'main': SEED, PREVIOUS + ':health.py': OLD_BLOB,
                    PREVIOUS + ':health.md': worker._blob('GET /healthz returns JSON.\n'),
                    SOURCE + '^{tree}': '1' * 40, MERGED + '^{tree}': self.tree}[args[1]]
        if args[:3] == ('log', '-1', '--format=%P'):
            return self.parents[args[-1]]
        if args == ('ls-tree', SOURCE, '--', 'health.py'):
            return f'100644 blob {self.blob}\thealth.py'
        if args == ('diff', '--name-status', PREVIOUS, SOURCE):
            return self.names
        if args[0] == 'diff' and args[-3:] == (PREVIOUS, SOURCE, '--'):
            return PATCH.strip()
        self.fail('unexpected Git operation')

    def api(self, path, body=None, status=200):
        if body is None:
            if path == PR + '/reviews' and self.actions[-1:] == ['approve']:
                self.actions.append('readback')
            return deepcopy(self.data[path])
        if path == 'tasks':
            self.assertEqual((status, body), (201, dict(owner='acme', repository='e2e-api', title=TITLE,
                             description=DESCRIPTION, merge_policy='agent_plus_human', mode='single', max_rework=0)))
            self.actions.append('task')
            return dict(body, id=TASK, repository_id=REPO)
        if path == 'tasks/' + TASK + '/runs':
            self.assertEqual((status, body), (201, {}))
            self.actions.append('run')
            return dict(self.run, state='Created', state_version=0)
        if path == PATH + '/release/preview':
            self.assertEqual(body, dict(server_id=SERVER, transport='relay'))
            self.actions.append('preview')
            return dict(expected=PIN, transport='relay', strategy='script', require_approval=True, timeout_seconds=30,
                        steps=1, rollback_steps=1, archive_bytes=30720, estimate=None)
        if path == PATH + '/release':
            self.assertEqual(body, dict(server_id=SERVER, expected=PIN, require_approval=True))
            self.actions.append('bind')
            self.data[path] = BOUND.copy()
            return BOUND.copy()
        if path == PATH + '/dispatch':
            self.assertEqual((status, body), (202, {}))
            self.actions.append('dispatch')
            return None
        if path == PR + '/reviews':
            self.assertEqual(status, 201)
            self.assertEqual(body, dict(PINS, decision='approve', body=body['body']))
            self.actions.append('approve')
            row = dict(PAIR, pull_request_id=PR_ID, reviewer='admin', edit_revision=0, id=HUMAN,
                       decision='approve', body=body['body'])
            if self.fault != 'missing':
                self.reviews.append(dict(row, **(self.fault if isinstance(self.fault, dict) else {})))
            return row
        self.assertEqual((path, body), (PR + '/merge', PINS))
        if 'approve' not in self.actions:
            self.assertEqual(status, 409)
            self.actions.append('blocked')
            if self.fault == 'drift':
                self.main = SEED
            return dict(code='invalid_transition', message='conflict' if self.fault == 'gate' else
                        'current revisions require human approval and no outstanding changes')
        self.assertEqual(status, 200)
        self.actions.append('merge')
        self.main = MERGED
        self.run.update(state='Merged', state_version=8, can_control=False)
        self.data[PATH + '/release'].update(phase=HELD, deployment_id=DEPLOYMENT)
        self.diff.update(merge_oid=MERGED, merge_method='merge')
        for state, message in [('Approved', 'PR approved for current source and target'),
                               ('Merging', 'publishing reviewed PR'),
                               ('Merged', f'merged {MERGED}; deployment {DEPLOYMENT} {HELD}')]:
            self.events.append(dict(sequence=len(self.events), state=state, message=message, created_at=NOW))
        return dict(self.detail, state='merged')

    def merge(self):
        return worker.merge_failure(self.api, self.git, PREVIOUS, SERVER, RUNNERS)

    def test_held_merge(self):
        self.assertEqual(self.merge(), (RUN, MERGED, BOUND))
        self.assertEqual(self.actions, ['task', 'run', 'preview', 'bind', 'dispatch', 'blocked', 'approve', 'readback', 'merge'])
        self.assertEqual(self.git('rev-parse', 'main'), SEED)

    def test_reject_wrong_environment(self):
        for obj, changes in [(self.data['repositories']['items'][0], dict(visibility='public')),
                             (self.data['models']['items'][0], dict(base_url='https://example.invalid')),
                             (self.data['deployments']['items'][0], dict(revision=SEED)),
                             (self.data['servers']['items'][-1], dict(host='192.0.2.1')),
                             (self.data['repositories/acme/e2e-api/models']['items'][0], dict(model_id=REVIEWER)),
                             (self.data['auth/me']['identity'], dict(is_superadmin=False))]:
            with self.subTest(changes=changes), patch.dict(obj, changes), self.assertRaises(RuntimeError):
                self.merge()
        self.origin = 'https://example.invalid/git/acme/e2e-api.git'
        with self.assertRaises(RuntimeError):
            self.merge()
        self.assertFalse(self.actions)

    def test_wait_for_review(self):
        complete = self.events.pop()
        with patch.object(worker.time, 'sleep', side_effect=lambda _: self.events.append(complete)) as sleep:
            self.assertEqual(self.merge(), (RUN, MERGED, BOUND))
            sleep.assert_called_once()

    def test_timeout(self):
        self.events.pop()
        with patch.object(worker.time, 'monotonic', side_effect=count(0, 30)), patch.object(worker.time, 'sleep'), \
                self.assertRaises(TimeoutError):
            self.merge()
        self.assertEqual(self.actions[-1], 'dispatch')

    def test_evidence(self):
        for obj, changes in [(self.run, dict(state_version=6)), (self.run, dict(state='NeedsHuman')),
                             (self.data[PATH + '/models']['items'][1], dict(model_id=CODER)),
                             (self.files, {'tools.ndjson': ''}), (self.files, {'plan.md': 'wrong'}),
                             (self.files, {'usage.json': '{}'}), (self.files, {'manifest.json': '{}'}),
                             (self.diff, dict(patch=PATCH + '+other\n')), (self.diff, dict(target_oid=SEED)),
                             (self.detail, dict(edit_revision=1)), (self.detail['publication'], dict(checkpoint=SOURCE)),
                             (self.reviews[0], dict(reviewer='admin')), (self.reviews[0], dict(source_oid=PREVIOUS)),
                             (self.data[PATH + '/jobs'], dict(post_merge_discovery='pending')),
                             (self.parents, {SOURCE: SEED}), (self.events[-1], dict(sequence=1))]:
            with self.subTest(changes=changes), patch.dict(obj, changes), self.assertRaises(RuntimeError):
                self.merge()
        for i, changes in [(2, dict(post_merge_checks=True)), (4, dict(worker=REPORT)), (5, dict(attempt=RUN)),
                           (8, dict(data=dict(result=AFTER))), (10, dict(data={})), (14, dict(business_commit=SEED)),
                           (17, dict(model_id=CODER)), (18, dict(verdict='request_changes'))]:
            msg = dict(json.loads(self.events[i]['message']), **changes)
            with self.subTest(i=i), patch.dict(self.events[i], message=json.dumps(msg)), self.assertRaises(RuntimeError):
                self.merge()
        for attr, value in [('names', 'M\thealth.py\nM\thealth.md'), ('blob', OLD_BLOB), ('branch', SEED)]:
            with self.subTest(attr=attr), patch.object(self, attr, value), self.assertRaises(RuntimeError):
                self.merge()
        self.assertNotIn('blocked', self.actions)

    def test_failed_gate_and_changed_approval(self):
        for fault in ('gate', 'drift', 'missing', dict(source_oid=SEED), dict(target_oid=SEED),
                      dict(edit_revision=1), dict(reviewer='jewel[reviewer]'), dict(decision='comment')):
            self.setUp()
            self.fault = fault
            with self.subTest(fault=fault), self.assertRaises(RuntimeError):
                self.merge()
            self.assertEqual(self.actions[-1], 'blocked' if fault in ('gate', 'drift') else 'readback')

    def test_reject_wrong_merge_or_deployment(self):
        for fault in ['parents', 'tree', 'revision', 'state']:
            self.setUp()
            if fault == 'parents':
                self.parents[MERGED] = SOURCE + ' ' + PREVIOUS
            elif fault == 'tree':
                self.tree = '2' * 40
            else:
                self.held[fault] = PREVIOUS if fault == 'revision' else 'queued'
            with self.subTest(fault=fault), self.assertRaises(RuntimeError):
                self.merge()
            self.assertEqual(self.actions[-1], 'merge')


if __name__ == '__main__':
    unittest.main()
