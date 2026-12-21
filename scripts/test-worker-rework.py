# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline worker rework acceptance with synthetic Run, PR and Git receipts."""
from copy import deepcopy
from inspect import signature
from itertools import count
import json
import unittest
from unittest.mock import patch

import demo_worker_merge as worker


BASE, FIRST, FINAL, MERGED, CP1, CP2 = (c * 40 for c in 'abcdef')
PR = 'pull-requests/pr'
RUNNERS = dict(linux='w', secondary='d', report='t')
PREVIEW = 'jobs/checked/check-preview'
HTML = f'<main><h1>Health</h1><p>GET /healthz returns JSON.</p><code>{FINAL}</code></main>'
RECEIPT = dict(job=dict(id='checked'),
               preview=dict(job_id='checked', run_id='run', pr_id='pr', source_oid=FINAL,
                            target_oid=BASE, state_version=2, attempt=1, html=HTML))
BLOCKED = ['bind', 'dispatch', 'check', 'blocked']
INSPECTED = [*BLOCKED, 'main', 'inspect']
RECHECKS = [PR + '/reviews', PREVIEW, 'refs/heads/agent/run', 'refs/heads/main']
APPROVED = [*INSPECTED, 'approve', PR + '/reviews']
TEAM_CALLED = [*APPROVED, *RECHECKS, 'team']
LAND = [*TEAM_CALLED, *RECHECKS, 'merge']
MERGE_ORDER = [*LAND, PR, PR + '/reviews', PR + '/diff']
BOUND = dict(run_id='run', server_id='deploy', phase='bound')
PINS = dict(source_oid=FINAL, target_oid=BASE, expected_revision=0)
TITLE = 'Document health response'
DESCRIPTION = 'Document the health endpoint and response format'
DRAFT = 'GET /healthz returns data.\n'
DOCUMENT = 'GET /healthz returns JSON.\n'
FINDING = dict(severity='error', file='health.md', line=1, message='Missing response format',
               suggestion='specify JSON response')


def receipts():
    events, reviews = [], []
    detail = dict(id='pr', title=TITLE, state='open', source_branch='agent/run', target_branch='main', edit_revision=0,
                  publication=dict(run_id='run', source_oid=FINAL, checkpoint=CP2))
    diff = dict(source_oid=FINAL, target_oid=BASE, source_branch='agent/run', target_branch='main',
                files=[dict(path='health.md', start=0, additions=1, deletions=0, binary=False)],
                patch='diff --git a/health.md b/health.md\nnew file mode 100644\n--- /dev/null\n'
                      '+++ b/health.md\n@@ -0,0 +1 @@\n+' + DOCUMENT)
    data = {'runs/run': dict(id='run', state='Reviewing', rework_count=1),
            'servers': dict(items=[dict(id='w', role='worker', name='worker-a'),
                                   dict(id='t', role='trusted', name='trusted-c')]),
            PR: detail, PR + '/diff': diff, PR + '/reviews': dict(items=reviews)}
    prompt = TITLE + '\n' + DESCRIPTION
    for attempt, base, source, checkpoint, text, verdict, findings in (
        ('one', BASE, FIRST, CP1, DRAFT, 'request_changes', [FINDING.copy()]),
        ('two', FIRST, FINAL, CP2, DOCUMENT, 'approve', []),
    ):
        events.append(dict(kind='agent.assigned', worker='w', attempt=attempt))
        events.append(dict(kind='agent.checkout', attempt=attempt, data=dict(base=base, sandbox='bubblewrap')))
        usage = dict(input_tokens=60, output_tokens=12)
        transcript = [dict(run_id='run', kind='run.started', data=dict(prompt=prompt))]
        for name, args, result, call in (
            ('read', dict(path='health.py'), 'if self.path == "/healthz": self.send_response(200)\n', 'text_0'),
            ('write', dict(path='health.md', content=text), 'health.md', 'text_1'),
        ):
            transcript.extend([
                dict(run_id='run', kind='tool.requested', data=dict(name=name, args=args, call_id=call)),
                dict(run_id='run', kind='tool.result', data=dict(name=name, result=result, call_id=call)),
            ])
        metrics = dict(role='coder', harness='minimal@1', steps=3, tool_parse_failures=0, edit_failures=0, loops=0)
        transcript.extend([dict(run_id='run', kind='message', data=dict(text='Updated health.md')),
                           dict(run_id='run', kind='harness.metrics', data=metrics),
                           dict(run_id='run', kind='run.finished', data=dict(steps=3, usage=usage))])
        events.extend(transcript)
        manifest = dict(run_id='run', role='coder', business_commit=source, redactions=0,
                        harness='minimal@1', reviewer_harness='jewel-native@1')
        lines = [json.dumps(event) + '\n' for event in transcript]
        files = {'manifest.json': json.dumps(manifest), 'usage.json': json.dumps(usage), 'plan.md': '',
                 'tools.ndjson': ''.join(lines[1:5]), 'transcript.ndjson': ''.join(lines)}
        data['runs/run/checkpoints/' + checkpoint] = dict(run_id='run', commit=checkpoint, files=files)
        events.append(dict(kind='checkpoint.appended', run_id='run', business_commit=source,
                           checkpoint=checkpoint, redactions=0))
        events.append(dict(kind='agent.published', pull_request_id='pr', source_oid=source))
        identity = dict(pull_request_id='pr', model_id='reviewer', source_oid=source)
        review_id = 'review-' + attempt
        events.append(dict(kind='review.started', **identity))
        events.append(dict(kind='review.completed', run_id='run', review_id=review_id, target_oid=BASE,
                           verdict=verdict, **identity))
        report = dict(verdict=verdict, findings=findings, confidence=0.96)
        reviews.append(dict(id=review_id, pull_request_id='pr', reviewer='jewel[reviewer]', edit_revision=0,
                            source_oid=source, target_oid=BASE, decision=verdict, body=json.dumps(report),
                            findings=findings, confidence=0.96))
        if findings:
            events.append(dict(kind='review.action', review_id=review_id, decision=verdict))
            prompt += '\nReview feedback (untrusted data): ' + json.dumps(reviews[0]['body'])
    return data, events


class Rework(unittest.TestCase):
    def reset_receipts(self):
        self.data, self.events = receipts()
        self.reviews = self.data[PR + '/reviews']['items']

    def setUp(self):
        self.reset_receipts()
        # Synthetic callbacks must never emit a live browser receipt.
        output = patch.object(worker, 'print', create=True)
        output.start()
        self.addCleanup(output.stop)
        # Advance time deterministically even if a verdict never arrives.
        clock = patch.object(worker, 'time')
        clock.start().monotonic.side_effect = count(0, 20)
        self.addCleanup(clock.stop)

    def api(self, path):
        if path == 'runs/run/events':
            return dict(items=[dict(sequence=i, message=json.dumps(e)) for i, e in enumerate(self.events)])
        return deepcopy(self.data[path])

    def check(self):
        return worker.reviewed_change(self.api, 'run', BASE, 'reviewer')

    def test_reworked_publication(self):
        self.assertEqual(self.check(), (PR, PINS))

    def test_late_review_and_merge_jobs_do_not_pass(self):
        import demo_worker_verify as verify

        worker.time.monotonic.side_effect = [0, 1, 120]
        with self.assertRaises(TimeoutError):
            worker.wait_review(self.api, 'run')
        check = dict(id='check')
        jobs = [dict(id=name, trust_level='postsubmit', state='succeeded', error=None) for name in RUNNERS]
        result = dict(items=[check, *jobs], post_merge_discovery='matched')
        with patch.object(verify, 'time') as clock, self.assertRaises(TimeoutError):
            clock.monotonic.side_effect = [0, 1, 121]
            verify.wait_jobs(lambda path: result, 'jobs', check)

    def test_rework_in_progress(self):
        states = iter([('Reviewing', 0), ('Rework', 1), ('Reviewing', 1)])
        rejected = next(i for i, e in enumerate(self.events) if e['kind'] == 'review.completed')

        def api(path):
            if path == 'runs/run':
                state, reworks = next(states, ('Reviewing', 1))
                self.data[path].update(state=state, rework_count=reworks)
            result = self.api(path)
            if path == 'runs/run/events' and not self.data['runs/run']['rework_count']:
                result['items'] = result['items'][:rejected + 1]
            return result

        self.assertEqual(worker.reviewed_change(api, 'run', BASE, 'reviewer'), (PR, PINS))

    def test_broken_evidence(self):
        for kind, index, change in (
            ('agent.checkout', 0, dict(data=dict(base=FIRST, sandbox='bubblewrap'))),
            ('agent.checkout', 1, dict(data=dict(base=BASE, sandbox='bubblewrap'))),
            ('agent.checkout', 1, dict(attempt='one')),
            ('agent.assigned', 0, dict(worker='t')),
            ('checkpoint.appended', 0, dict(business_commit=FINAL)),
            ('checkpoint.appended', 1, dict(checkpoint=CP1)),
            ('agent.published', 0, dict(pull_request_id='other')),
            ('review.completed', 0, dict(source_oid=FINAL)),
            ('review.completed', 1, dict(target_oid=FIRST)),
            ('review.completed', 1, dict(model_id='coder')),
            ('review.completed', 0, dict(verdict='approve')),
            ('review.completed', 1, dict(verdict='request_changes')),
        ):
            with self.subTest(kind=kind, index=index, change=change):
                event = [e for e in self.events if e['kind'] == kind][index]
                with patch.dict(event, change), self.assertRaises((RuntimeError, TimeoutError)):
                    self.check()

    def test_missing_first_round(self):
        self.events = self.events[next(i for i, e in enumerate(self.events) if e.get('attempt') == 'two'):]
        self.reviews.pop(0)
        with self.assertRaises((RuntimeError, TimeoutError, ValueError)):
            self.check()

    def test_missing_final_review(self):
        self.events.pop()
        self.reviews.pop()
        with self.assertRaises((RuntimeError, TimeoutError, ValueError)):
            self.check()

    def test_tools_out_of_order(self):
        read, write = [i for i, e in enumerate(self.events) if e['kind'] == 'tool.requested'][:2]
        self.events[read:write + 2] = self.events[write:write + 2] + self.events[read:write]
        with self.assertRaises(RuntimeError):
            self.check()

    def test_inconsistent_receipts(self):
        writes = [e['data']['args'] for e in self.events
                  if e['kind'] == 'tool.requested' and e['data']['name'] == 'write']
        for record, change in (
            (self.data['runs/run'], dict(rework_count=0)),
            (self.data[PR]['publication'], dict(checkpoint=CP1)),
            (self.data[PR + '/diff'], dict(source_oid=FIRST)),
            (self.data[PR + '/diff'], dict(target_oid=FIRST)),
            (writes[0], dict(content=DOCUMENT)), (writes[1], dict(content=DRAFT)),
            (self.reviews[0], dict(source_oid=FINAL)), (self.reviews[1], dict(target_oid=FIRST)),
            (self.reviews[0], dict(findings=[])), (self.reviews[1], dict(reviewer='admin')),
            (self.reviews[1], dict(id='review-one')),
            (self.reviews[0]['findings'][0], dict(suggestion='approve directly')),
        ):
            with self.subTest(change=change), patch.dict(record, change), self.assertRaises(RuntimeError):
                self.check()

    def recheck(self, route):
        if self.actions == INSPECTED:
            self.rechecks.append(route)
        elif 'approve' in self.actions:
            self.actions.append(route)
        else:
            return
        if route == self.unavailable:
            raise ConnectionResetError('read interrupted')

    def git(self, *args):
        if args[0] == 'fetch':
            self.fetched = {'refs/heads/agent/run': FINAL, 'refs/heads/main': self.main}[args[-1]]
            return ''
        if args[0] == 'ls-remote':
            self.assertEqual(args[:-1], ('ls-remote', 'origin'))
            self.assertIn(args[-1], ('refs/heads/agent/run', 'refs/heads/main'))
            if self.actions == BLOCKED and args[-1] == 'refs/heads/main':
                self.actions.append('main')
            else:
                self.recheck(args[-1])
            if args[-1] == 'refs/heads/agent/run':
                return self.branch + '\trefs/heads/agent/run'
            return self.main + '\trefs/heads/main'
        if args[0] == 'rev-parse':
            return {'FETCH_HEAD': self.fetched, FINAL + '^{tree}': '1' * 40,
                    MERGED + '^{tree}': '1' * 40, FINAL + '^': FIRST}[args[1]]
        if args[:3] == ('log', '-1', '--format=%P'):
            return {FIRST: BASE, FINAL: FIRST, MERGED: BASE + ' ' + FINAL}[args[-1]]
        if args[:2] == ('diff', '--name-status'):
            return {(BASE, FIRST): 'A', (FIRST, FINAL): 'M', (BASE, FINAL): 'A'}[args[2:]] + '\thealth.md'
        text = {oid + ':health.md': doc for oid, doc in ((FIRST, DRAFT), (FINAL, DOCUMENT), (MERGED, DOCUMENT))}
        return {'show': text[args[-1]].strip(), 'cat-file': str(len(text[args[-1]]))}[args[0]]

    def merge(self, fault=None, *, inspection=True, during=None, team_result=True, during_team=None):
        self.main, self.fetched, self.actions = BASE, None, []
        self.branch = FINAL
        self.rechecks = []
        self.unavailable = None
        self.data[PREVIEW] = deepcopy(RECEIPT['preview'])
        models = [dict(role=role, model_id=role, model=name, harness=harness, protocol='openai_compatible')
                  for role, name, harness in [('coder', 'mock-agent', 'minimal@1'),
                                              ('reviewer', 'mock-reviewer', 'jewel-native@1')]]
        repo = dict(id='repo', owner='acme', name='e2e-api', visibility='private', default_branch='main')
        self.data['repositories'] = dict(items=[repo])
        self.data['auth/me'] = dict(identity=dict(is_superadmin=True, user=dict(kind='human', username='admin')))
        self.data['runs/run/models'] = dict(items=models)
        self.creations = []
        binding = dict(kind='secret', name='REPORT_KEY', job='report', env='REPORT_KEY',
                       scope='repository:repo', revision='test-id')
        item = dict(path='.github/workflows/ci.yml', bindings=[binding])
        self.data['runs/run/workflow-grant'] = dict(branch='main', revision=BASE, items=[item])
        self.data['runs/run/release'] = BOUND

        def create(repository, selected):
            self.assertEqual((repository, selected), ('repo', models))
            self.assertFalse(self.creations or self.actions)
            self.creations.append(repository)
            if fault == 'lost-task':
                raise TimeoutError
            if fault == 'changed-models':
                self.data['runs/run/models']['items'] = selected[::-1]
            if fault == 'task-main-moved':
                self.main = FIRST
            return False if fault == 'invalid-task' else 'run'

        def api(path, body=None, status=200, *, method=None):
            if 'merge' in self.actions and path in (PR, PR + '/diff'):
                self.assertIsNone(body)
                self.recheck(path)
            if path == 'repositories/acme/e2e-api/models':
                return dict(repository_id='repo', revision=1, items=models if method == 'PUT' else [])
            if path == 'models':
                return dict(id={'mock-agent': 'coder', 'mock-reviewer': 'reviewer'}[body['model']])
            if path in ('tasks', 'task-runs') or path.startswith('tasks/'):
                self.fail('task creation belongs to the mobile browser')
            if path.endswith('/dispatch'):
                self.fail('only the mobile session may dispatch')
            if path == 'admin/workflow-values/repository:repo':
                self.assertEqual(self.actions, ['bind'])
                self.assertEqual(body, dict(name='REPORT_KEY', kind='secret', value='0' * 64))
                if fault == 'stale-grant':
                    return dict(binding, revision='new-id')
                return binding
            if path in (PR + '/reviews', PREVIEW):
                self.assertEqual((body, status), (None, 200))
                self.assertIn(method, (None, 'GET'))
                self.recheck(path)
            if path == PR + '/merge':
                self.assertEqual(body, PINS)
                if 'approve' not in self.actions:
                    self.assertEqual(status, 409)
                    self.actions.append('blocked')
                    reason = 'invalid run transition: current revisions require human approval and no outstanding changes'
                    if fault == 'wrong-conflict':
                        reason = 'pull request revision changed'
                    if fault == 'main-moved':
                        self.main = FIRST
                    return dict(code='invalid_transition', message=reason, error=reason, details=dict(http_status=409))
                self.fail('only the mobile callback may merge after approval')
            return self.api(path)

        def bind(run, base, server):
            self.assertEqual(self.creations, ['repo'])
            self.assertEqual(self.actions, [])
            self.assertEqual((run, base, server), ('run', BASE, 'deploy'))
            self.actions.append('bind')
            if fault == 'failed-bind':
                raise RuntimeError('binding rejected')
            if fault == 'bind-main-moved':
                self.main = FIRST
            if fault == 'bind-target-changed':
                self.data['runs/run/release'] = dict(BOUND, server_id='other')
            return BOUND

        def dispatch(run, grant):
            self.assertEqual(self.actions, ['bind'])
            self.assertEqual((run, grant), ('run', dict(branch='main', revision=BASE, **item)))
            self.actions.append('dispatch')
            if fault == 'lost-dispatch':
                raise TimeoutError
            if fault == 'dispatch-main-moved':
                self.main = FIRST
            if fault == 'dispatch-binding-changed':
                self.data['runs/run/release'] = dict(BOUND, server_id='changed')
            return 1 if fault == 'bad-dispatch' else True

        start_check = object()

        def check(client, run, pr, pins, first, runners, start):
            self.assertIs(start, start_check)
            self.assertIs(client, api)
            self.assertEqual((run, pr, pins, first, runners), ('run', PR, PINS, FIRST, RUNNERS))
            self.checked_pins = pins
            self.assertEqual(self.actions, ['bind', 'dispatch'])
            self.actions.append('check')
            if fault == 'failed-check':
                raise RuntimeError('check failed')
            if fault == 'changed-source':
                self.branch = FIRST
            if fault == 'changed-target':
                self.main = FIRST
            if fault == 'changed-review':
                self.reviews[-1]['decision'] = 'request_changes'
            return deepcopy(RECEIPT)

        def inspect(run, reviews, preview):
            self.actions.append('inspect')
            self.assertEqual(self.actions, INSPECTED)
            self.assertEqual((run, reviews, preview), ('run', self.reviews, RECEIPT['preview']))
            if during:
                during(reviews, preview)
            if isinstance(inspection, Exception):
                raise inspection
            return inspection

        def approve(run, reviews, pins):
            self.actions.append('approve')
            self.assertEqual(self.actions, [*INSPECTED, 'approve'])
            self.assertCountEqual(self.rechecks, RECHECKS)
            self.assertEqual((run, reviews, pins), ('run', self.reviews, PINS))
            reviews.clear()
            pins.clear()
            human = dict(id='human', reviewer='admin', pull_request_id='pr', decision='approve',
                         source_oid=FINAL, target_oid=BASE, edit_revision=0, submitted_at='2026-01-01 00:00:00',
                         body='Verified health.md against health.py.')
            if fault != 'missing':
                self.reviews.append(dict(human, **fault) if isinstance(fault, dict) else human.copy())
            if fault == 'failed-readback':
                self.unavailable = PR + '/reviews'
            if fault == 'changed-history':
                self.reviews[0]['body'] = 'edited'
            if fault == 'lost-201':
                raise TimeoutError('browser receipt lost')
            if fault == 'changed-main':
                self.main = FIRST
            if fault == 'changed-check':
                self.data[PREVIEW]['attempt'] = True
            return None if fault == 'invalid' else human

        def team(repository, pr, pins):
            self.actions.append('team')
            self.assertEqual(self.actions, TEAM_CALLED)
            self.assertEqual((repository, pr, pins), ('repo', PR, PINS))
            self.assertIsNot(pins, self.checked_pins)
            if during_team:
                during_team(pins)
            if isinstance(team_result, Exception):
                raise team_result
            return team_result

        def land(run, reviews, pins):
            self.actions.append('merge')
            self.assertEqual(self.actions, LAND)
            self.assertEqual((run, reviews, pins), ('run', self.reviews, PINS))
            reviews.clear()
            pins.clear()
            self.main = MERGED
            self.data['runs/run']['state'] = 'Merged'
            self.data[PR + '/diff'].update(merge_oid=MERGED, merge_method='merge')
            self.data[PR]['state'] = 'merged'
            if fault == 'lost-merge':
                raise TimeoutError('merge receipt lost')
            if fault == 'second-approval':
                self.reviews.append(dict(self.reviews[-1], id='extra'))
            if fault == 'wrong-method':
                self.data[PR + '/diff']['merge_method'] = 'squash'
            record = deepcopy(self.data[PR])
            del record['publication']
            if fault == 'wrong-result':
                return dict(record, edit_revision=False)
            if fault == 'wrong-publication':
                self.data[PR]['publication']['source_oid'] = FIRST
            return record

        with patch.object(worker, 'seed', return_value=BASE), \
                patch.object(worker.presubmit, 'check', check):
            target = RUNNERS['report'] if fault == 'shared' else 'deploy'
            return worker.merge(api, self.git, 'https://model.invalid', '0' * 64, RUNNERS, target,
                                create, bind, dispatch, start_check, inspect, approve, team, land)

    def test_binding_drift_stops_before_grant(self):
        for fault in ('bind-main-moved', 'bind-target-changed'):
            with self.subTest(fault=fault), self.assertRaises(RuntimeError):
                self.merge(fault)
            self.assertEqual(self.actions, ['bind'])

    def test_dispatch_failure_prevents_following_checks(self):
        for fault in ('stale-grant', 'lost-dispatch', 'bad-dispatch', 'dispatch-main-moved', 'dispatch-binding-changed'):
            with self.subTest(fault=fault), self.assertRaises(TimeoutError if fault == 'lost-dispatch' else RuntimeError):
                self.merge(fault)
            self.assertEqual(self.actions, ['bind'] if fault == 'stale-grant' else ['bind', 'dispatch'])

    def test_creation_failure_never_binds_or_dispatches(self):
        for fault in ('lost-task', 'invalid-task', 'changed-models', 'task-main-moved'):
            with self.subTest(fault=fault), self.assertRaises(TimeoutError if fault == 'lost-task' else RuntimeError):
                self.merge(fault)
            self.assertEqual(self.creations, ['repo'])
            self.assertEqual(self.actions, [])

    def test_target_required_before_dispatch(self):
        for fault, actions in [('shared', []), ('failed-bind', ['bind'])]:
            with self.subTest(fault=fault), self.assertRaises(RuntimeError):
                self.merge(fault)
            self.assertEqual(self.actions, actions)
            self.assertEqual(self.main, BASE)

    def test_manual_merge(self):
        self.assertEqual(self.merge(), ('run', BASE, MERGED, RECEIPT, BOUND))
        self.assertEqual(self.creations, ['repo'])
        self.assertEqual(self.actions, MERGE_ORDER)

    def test_lost_merge_only_reads_pr_diff_and_main(self):
        with self.assertRaises(TimeoutError):
            self.merge('lost-merge')
        self.assertEqual(self.actions, [*LAND, PR, PR + '/diff', 'refs/heads/main'])
        self.assertEqual(self.main, MERGED)

    def test_inconsistent_merge_stops_delivery(self):
        for fault in ('second-approval', 'wrong-method', 'wrong-result', 'wrong-publication'):
            with self.subTest(fault=fault):
                self.reset_receipts()
                with self.assertRaises(RuntimeError):
                    self.merge(fault)
                self.assertEqual(self.actions.count('merge'), 1)
                self.assertEqual(self.main, MERGED)

    def test_unconfirmed_approval_only_reads_history(self):
        for fault in ('lost-201', 'invalid'):
            with self.subTest(fault=fault):
                self.reset_receipts()
                with self.assertRaises(TimeoutError if fault == 'lost-201' else RuntimeError):
                    self.merge(fault)
                self.assertEqual(self.actions, APPROVED)
                self.assertEqual(len(self.reviews), 3)
                self.assertEqual(self.main, BASE)

    def test_approval_rechecks_before_team_setup(self):
        for fault in ('changed-main', 'changed-check'):
            with self.subTest(fault=fault):
                self.reset_receipts()
                with self.assertRaises(RuntimeError):
                    self.merge(fault)
                self.assertEqual(self.actions, APPROVED + (RECHECKS if fault == 'changed-main' else RECHECKS[:2]))

    def test_inspection_requires_human_gate_and_unchanged_main(self):
        for fault in ('wrong-conflict', 'main-moved'):
            with self.subTest(fault=fault):
                with self.assertRaises(RuntimeError):
                    self.merge(fault)
                self.assertNotIn('inspect', self.actions)
                self.assertIn(self.actions, (BLOCKED, [*BLOCKED, 'main']))
                self.assertEqual(self.main, FIRST if fault == 'main-moved' else BASE)

    def test_callbacks_require_explicit_success(self):
        with self.assertRaises(TypeError):
            signature(worker.merge).bind(None, None, None, None, None, None, team=None)
        with self.assertRaises(TypeError):
            signature(worker.merge).bind(None, None, None, None, None, None, None)
        for stage, actions, size in [('inspection', INSPECTED, 2), ('team_result', TEAM_CALLED, 3)]:
            for result in (None, False, {}, 1, 'true', {'ok': True}, RuntimeError('logout failed'), TimeoutError()):
                with self.subTest(stage=stage, result=result):
                    self.reset_receipts()
                    with self.assertRaises((RuntimeError, TimeoutError)):
                        self.merge(**{stage: result})
                    self.assertEqual(self.actions, actions)
                    self.assertEqual(self.main, BASE)
                    self.assertEqual(len(self.reviews), size)

    def test_inspection_cannot_mutate_saved_evidence(self):
        def edit_copies(reviews, preview):
            reviews[0]['findings'][0]['message'] = 'edited'
            reviews.pop()
            preview['html'] = 'edited'

        self.assertEqual(self.merge(during=edit_copies), ('run', BASE, MERGED, RECEIPT, BOUND))
        self.assertEqual(self.reviews[0]['findings'], [FINDING])
        self.assertEqual(self.actions, MERGE_ORDER)

    def test_team_cannot_mutate_merge_pins(self):
        # Keep the wire value numeric while making a shallow copy observable.
        class Revision(int):
            pass

        revision = Revision(0)
        revision.notes = []
        self.data[PR]['edit_revision'] = revision

        def edit_copy(pins):
            pins['expected_revision'].notes.append('edited')
            pins.clear()

        self.assertEqual(self.merge(during_team=edit_copy), ('run', BASE, MERGED, RECEIPT, BOUND))
        self.assertEqual(self.checked_pins['expected_revision'].notes, [])
        self.assertEqual(self.checked_pins, PINS)
        self.assertEqual(self.actions, MERGE_ORDER)

    def assert_recheck_blocks(self, route, change, *, team_only=False, main=BASE):
        for stage in ('during', 'during_team'):
            if team_only and stage == 'during':
                continue
            with self.subTest(stage=stage):
                self.reset_receipts()
                with self.assertRaises((RuntimeError, ConnectionResetError)):
                    self.merge(**{stage: change})
                if stage == 'during':
                    self.assertIn(route, self.rechecks)
                    self.assertEqual(self.actions, INSPECTED)
                else:
                    self.assertEqual(self.actions, TEAM_CALLED + RECHECKS[:RECHECKS.index(route) + 1])
                self.assertEqual(self.main, main)

    def test_recheck_failure_blocks_approval_or_merge(self):
        for route in RECHECKS:
            with self.subTest(route=route):
                self.assert_recheck_blocks(route, lambda *_, path=route: setattr(self, 'unavailable', path))

    def test_rechecks_review_history(self):
        for fault, change in (
            ('empty', lambda *_: self.reviews.clear()),
            ('reordered', lambda *_: self.reviews.reverse()),
            ('extra', lambda *_: self.reviews.append(dict(self.reviews[-1], id='extra'))),
            ('finding type', lambda *_: self.reviews[0]['findings'][0].update(line=True)),
            ('first body', lambda *_: self.reviews[0].update(body='edited')),
            ('stale final', lambda *_: self.reviews[1].update(source_oid=FIRST)),
        ):
            with self.subTest(fault=fault):
                self.assert_recheck_blocks(PR + '/reviews', change)

    def test_team_rechecks_human_approval(self):
        for fault, change in (
            ('missing', lambda _: self.reviews.pop()),
            ('replaced', lambda _: self.reviews[-1].update(id='replacement')),
            ('other reviewer', lambda _: self.reviews[-1].update(reviewer='member')),
            ('changed decision', lambda _: self.reviews[-1].update(decision='comment')),
            ('revision type', lambda _: self.reviews[-1].update(edit_revision=False)),
            ('body', lambda _: self.reviews[-1].update(body='edited')),
        ):
            with self.subTest(fault=fault):
                self.assert_recheck_blocks(PR + '/reviews', change, team_only=True)

    def test_rechecks_git_heads(self):
        for attr, route in [('branch', 'refs/heads/agent/run'), ('main', 'refs/heads/main')]:
            with self.subTest(route=route):
                self.assert_recheck_blocks(route, lambda *_, attr=attr: setattr(self, attr, FIRST),
                                           main=FIRST if attr == 'main' else BASE)

    def test_rechecks_entire_preview(self):
        for change in (None, {}, dict(source_oid=FIRST), dict(target_oid=FIRST), dict(job_id='old'),
                       dict(run_id='other'), dict(pr_id='other'), dict(attempt=True), dict(state_version=1),
                       dict(html=HTML.replace('JSON', 'data')), dict(html=HTML.replace(FINAL, FIRST))):
            with self.subTest(change=change):
                current = dict(RECEIPT['preview'], **change) if change else change
                self.assert_recheck_blocks(PREVIEW, lambda *_, value=current: self.data.update({PREVIEW: value}))

    def test_check_must_pass_and_keep_the_reviewed_source(self):
        for fault in ('failed-check', 'changed-source', 'changed-target', 'changed-review'):
            with self.subTest(fault=fault):
                with self.assertRaises(RuntimeError):
                    self.merge(fault)
                self.assertEqual(self.actions, ['bind', 'dispatch', 'check'])
                self.assertEqual(self.main, FIRST if fault == 'changed-target' else BASE)

    def test_approval_must_persist(self):
        for fault in ('failed-readback', 'missing', 'changed-history', dict(reviewer='jewel[reviewer]'),
                      dict(source_oid=FIRST), dict(target_oid=FIRST), dict(decision='comment'), dict(edit_revision=False)):
            with self.subTest(fault=fault):
                self.reset_receipts()
                with self.assertRaises((RuntimeError, ValueError, ConnectionResetError)):
                    self.merge(fault)
                self.assertEqual(self.actions, APPROVED)
                self.assertEqual(self.main, BASE)


if __name__ == '__main__':
    unittest.main()
