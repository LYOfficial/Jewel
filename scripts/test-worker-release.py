# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline acceptance of the worker demo's approval gate and first SSH delivery."""
from contextlib import ExitStack, closing, nullcontext, redirect_stderr, redirect_stdout
from copy import deepcopy
from hashlib import sha256
from io import StringIO
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, call, patch

import demo_worker_release as worker


RUN, TASK, SERVER, DEPLOYMENT, ADMIN, OTHER = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(6))
BASE, SOURCE, MERGED = (c * 40 for c in 'abc')
RUN_PATH = 'runs/' + RUN
RELEASE, EVENTS = RUN_PATH + '/release', RUN_PATH + '/events'
PREVIEW = RELEASE + '/preview'
DETAIL = 'deployments/' + DEPLOYMENT
DECISION = DETAIL + '/decision'
START, END = '2026-01-01 00:00:01', '2026-01-01 00:00:05'
HELD = 'awaiting_approval'
CANARY = 'private-worker-receipt-7d4316'
TOTAL = 30720
LINK = dict(rtt_us=1000, bytes_per_second=1000000)
PIN = dict(server_id=SERVER, branch='main', revision=BASE, config_digest=sha256(worker.CONFIG.encode()).hexdigest())
BOUND = dict(run_id=RUN, server_id=SERVER, config_digest=PIN['config_digest'], transport='relay',
             phase='bound', require_approval=True, deployment_id=None, follow_up_task_id=None)
APPROVAL = dict(kind='release.approved', actor=ADMIN, deployment_id=DEPLOYMENT, server_id=SERVER, revision=MERGED)


def events(decisions, finished=False):
    # RunEventRecord.message is a mix of plain text and JSON. The decision is
    # recorded in Merged; only the scheduler can advance the Run to Deploying.
    rows = [('Created', 'run created'),
            ('Reviewing', json.dumps(dict(kind='review.completed', verdict='approve'))),
            ('Merged', f'merged {MERGED}; deployment {DEPLOYMENT} {HELD}')]
    rows.extend(('Merged', json.dumps(d)) for d in decisions)
    if finished:
        archive = 'SSH archive ' + 'd' * 64 + ': '
        sending = dict(event='relay.sending', offset=0, link=LINK, wire_bytes=8000,
                       estimate_ms=9, remaining_ms=9, deadline_ms=30000)
        rows.extend([('Deploying', 'SSH transfer: SHA-256 verified chunks'),
                     ('Deploying', archive + f'verified 0/{TOTAL} bytes on target'),
                     ('Deploying', json.dumps(sending)),
                     ('Deploying', archive + f'{TOTAL}/{TOTAL} bytes (zstd, 5800 transmitted before base64, 8 ms)'),
                     ('Verifying', 'node reported health check result'),
                     ('Succeeded', 'deployment health check passed')])
    return dict(items=[dict(sequence=i, state=state, message=message,
                            created_at=START if state in ('Created', 'Reviewing', 'Merged') else END)
                       for i, (state, message) in enumerate(rows)])


class Receipts:
    """Each request sees a fresh JSON snapshot, including after a rejected decision."""

    def __init__(self):
        self.preview = dict(expected=PIN.copy(), strategy='script', require_approval=True, timeout_seconds=30,
                            steps=1, rollback_steps=1, transport='relay', archive_bytes=20480,
                            estimate=dict(link=LINK, probed_at=START, wire_bytes=7000, estimate_ms=8))
        self.binding, self.readback = BOUND.copy(), BOUND.copy()
        user = dict(id=ADMIN, username='admin', display_name=CANARY, kind='human', created_at=START)
        self.me = dict(identity=dict(user=user, is_superadmin=True, must_change_password=False))
        run = dict(id=RUN, task_id=TASK, state='Merged', state_version=12, rework_count=1,
                   created_at=START, updated_at=START, can_control=False)
        release = dict(BOUND, deployment_id=DEPLOYMENT, phase=HELD)
        detail = dict(id=DEPLOYMENT, run_id=RUN, server_id=SERVER, revision=MERGED, state=HELD, health='pending',
                      rollback_revision=None, created_at=START, updated_at=START, release_phase=HELD,
                      transport='relay', transfer=None, port_audit=None, retry=None)
        self.before = {RUN_PATH: run, RELEASE: release, DETAIL: detail, EVENTS: events([])}
        self.after = deepcopy(self.before)
        self.conflict = dict(code='conflict', message='conflict', error='conflict', details=dict(http_status=409))
        self.queued = dict(detail, state='queued', release_phase='queued')
        progress = dict(total=TOTAL, confirmed=TOTAL, resumed_at=0, manifests=1, **LINK, estimate_ms=9, elapsed_ms=8,
                        pass_estimate_ms=9, pass_elapsed_ms=8, remaining_ms=0, updated_at=END)
        self.active = dict(detail, state='deploying', release_phase='executing', transfer=progress)
        self.done = {RUN_PATH: dict(run, state='Succeeded', state_version=15, updated_at=END),
                     RELEASE: dict(release, phase='finished'), EVENTS: events([APPROVAL], True),
                     DETAIL: dict(detail, state='succeeded', health='healthy', release_phase='finished',
                                  transfer=progress.copy(), updated_at=END,
                                  port_audit=dict(block=False, complete=True, exposed=0))}
        self.calls, self.decisions, self.polls = [], [], []
        self.bound = None
        self.elapsed = self.delay = 0
        self.fail = None

    def sleep(self, seconds):
        self.elapsed += seconds
        if self.elapsed > 120:
            raise AssertionError('release wait exceeded 120 seconds')

    def api(self, path, body=None, status=200, *, method=None):
        if len(self.calls) > 1000:
            raise AssertionError('unbounded polling')
        if body is not None:
            self.calls.append(path)
            if method not in (None, 'POST'):
                raise AssertionError('unexpected method')
            target = dict(server_id=SERVER)
            if path == PREVIEW and status == 200 and body in (target, dict(target, transport='relay')):
                return deepcopy(self.preview)
            if (path == RELEASE and status == 200 and body == dict(target, expected=PIN, require_approval=True)
                    and body['require_approval'] is True):
                return deepcopy(self.binding)
            if path != DECISION:
                raise AssertionError('unexpected write or unpinned binding')
            self.decisions.append(deepcopy(body))
            stale = len(self.decisions) == 1
            expected = dict(server_id=SERVER, revision=BASE if stale else MERGED, decision='approve', confirm=True)
            if (len(self.decisions) > 2 or body != expected or body['confirm'] is not True
                    or status != (409 if stale else 200)):
                raise AssertionError('unexpected decision, status or retry')
            if stale and self.fail == 'accepted stale':
                # demo_worker_cluster.client raises on the unexpected HTTP 200.
                raise AssertionError('expected HTTP 409')
            if not stale and self.fail == 'lost':
                raise ConnectionResetError('approval committed, response lost')
            return deepcopy(self.conflict if stale else self.queued)

        if method not in (None, 'GET') or status != 200:
            raise AssertionError('unexpected read')
        if path == 'auth/me':
            return deepcopy(self.me)
        if self.bound is None:
            self.calls.append('read binding')
            if path != RELEASE:
                raise AssertionError('unexpected pre-merge read')
            return deepcopy(self.readback)
        stage = len(self.decisions)
        self.calls.append((stage, path))
        if stage == 2 and path == DETAIL:
            if self.polls:
                return deepcopy(self.polls.pop(0))
            if self.elapsed < self.delay:
                return deepcopy(self.active)
            if self.fail == 'slow read':
                self.elapsed += 121
        snapshot = (self.before, self.after, self.done)[stage]
        if path not in snapshot:
            raise AssertionError('unexpected endpoint')
        return deepcopy(snapshot[path])

    def bind(self):
        self.bound = worker.bind(self.api, RUN, BASE, SERVER)
        return self.bound

    def deploy(self):
        self.bind()
        return worker.deploy(self.api, self.bound, BASE, MERGED, self)

    def check_unpublished(self):
        self.calls.append('unpublished')
        if self.fail == 'already live' or (self.fail == 'live after conflict' and self.decisions):
            raise RuntimeError('service already running')

    def check_deployed(self, revision):
        self.calls.append(('deployed', revision))
        if self.fail == 'guest mismatch':
            raise RuntimeError('guest readback mismatch')


class Release(unittest.TestCase):
    def setUp(self):
        self.r = Receipts()
        self.output = StringIO()
        stack = ExitStack()
        self.addCleanup(stack.close)
        stack.enter_context(redirect_stdout(self.output))
        stack.enter_context(redirect_stderr(self.output))
        stack.enter_context(patch('time.monotonic', side_effect=lambda: self.r.elapsed))
        stack.enter_context(patch('time.sleep', side_effect=lambda seconds: self.r.sleep(seconds)))

    def tearDown(self):
        self.assertFalse(CANARY in self.output.getvalue(), 'private response printed')

    def rejected(self, decisions):
        with self.assertRaises((RuntimeError, ValueError)) as caught:
            self.r.deploy()
        self.assertFalse(CANARY in str(caught.exception), 'private response in exception')
        self.assertEqual(len(self.r.decisions), decisions)

    def test_approval_required_without_exposure(self):
        original = Path(__file__).with_name('demo-service').joinpath('.jewel/jewel.yml').read_text(encoding='utf-8')
        prefix, rest = original.split('  expose:\n')
        expected = prefix + '  commands:\n' + rest.split('  commands:\n')[1]
        self.assertEqual(worker.CONFIG.count('  require_approval: true\n'), 1)
        self.assertEqual(worker.CONFIG.replace('  require_approval: true\n', ''), expected)

    def cluster_fixture(self, stack, runners, events):
        import demo_worker_cluster as cluster

        root = Path(stack.enter_context(TemporaryDirectory()))
        (root / 'data').mkdir()
        with closing(sqlite3.connect(root / 'data' / 'jewel.db')) as db, db:
            db.execute('CREATE TABLE auth_sessions(user_id TEXT NOT NULL)')
            db.execute('INSERT INTO auth_sessions VALUES (?)', (ADMIN,))
            db.execute('CREATE TABLE audit_log(id INTEGER PRIMARY KEY, event TEXT NOT NULL)')
            db.executemany('INSERT INTO audit_log(event) VALUES (?)',
                           [(json.dumps(event),) for event in [dict(event='server.install_node'), *events]])
        # Keep the real read-only audit check, without sockets, threads, Git or guests.
        api, ui = Mock(), Mock()
        stack.enter_context(patch.multiple(
            cluster, Fixture=Mock(return_value=nullcontext(Mock(server_port=8080))),
            controller=Mock(return_value=nullcontext((api, 3000, CANARY))), repository=Mock(return_value=nullcontext()),
            mobile=Mock(return_value=nullcontext(ui)),
            threading=Mock(), enroll=Mock(return_value=(runners, SERVER)), capacity=Mock(),
            secrets=Mock(token_hex=Mock(return_value='f' * 64))))
        cluster.threading.Thread.return_value.is_alive.return_value = False
        return root, api, ui

    def preparation(self):
        return [dict(event='server.prepare_worker', server_id='trusted-c', actor=ADMIN, outcome=stage)
                for stage in ('checking_platform', 'started', 'prepared')]

    def test_cluster_rejects_invalid_preparation_before_repository(self):
        import demo_worker_cluster as cluster

        check, start, ready = self.preparation()
        for fault, events in [('missing', [check, start]), ('duplicate', [check, start, ready, ready]),
                              ('order', [start, check, ready]), ('actor', [check, start, dict(ready, actor=OTHER)]),
                              ('server', [check, start, dict(ready, server_id='worker-a')]),
                              ('blocked', [check, start, dict(ready, outcome='sandbox_unavailable')])]:
            with self.subTest(fault=fault), ExitStack() as stack:
                runners = dict(report='trusted-c')
                root, api, _ = self.cluster_fixture(stack, runners, events)
                with self.assertRaises(AssertionError):
                    cluster.exercise(root, [Mock() for _ in range(4)], '0' * 64)
                cluster.repository.assert_not_called()
                cluster.capacity.assert_called_once_with(api, runners)  # finish_session only
                api.assert_called_once_with('auth/logout', {}, 204)
                self.assertNotIn('Worker preparation:', self.output.getvalue())

    def test_cluster_requires_both_w8_checks_before_deployment(self):
        import demo_worker_cluster as cluster

        guests = [Mock() for _ in range(4)]
        runners = dict(linux='worker-a', secondary='worker-d', report='trusted-c')
        receipt = object()
        for failure, steps in (('verify', 2), ('inspect_artifact', 3), ('recheck', 4), ('deploy', 5),
                               ('exercise_rollback', 6), ('inspect_investigation', 7), (None, 7)):
            with self.subTest(failure=failure), ExitStack() as stack:
                flow = Mock()
                flow.merge.return_value = RUN, BASE, MERGED, receipt, BOUND.copy()
                flow.verify.return_value = dict(id='linux')
                flow.exercise_rollback.return_value = evidence = object()
                flow.deploy.return_value = DEPLOYMENT
                if failure:
                    getattr(flow, failure).side_effect = RuntimeError('W8 failed')
                root, api, ui = self.cluster_fixture(stack, runners, self.preparation())
                database = root / 'data' / 'jewel.db'
                stack.enter_context(patch('demo_worker_merge.merge', flow.merge))
                stack.enter_context(patch('demo_worker_verify.verify', flow.verify))
                stack.enter_context(patch.object(cluster, 'inspect_artifact', flow.inspect_artifact))
                stack.enter_context(patch('demo_worker_presubmit.recheck', flow.recheck))
                stack.enter_context(patch.object(worker, 'deploy', flow.deploy))
                stack.enter_context(patch.object(cluster, 'exercise_rollback', flow.exercise_rollback))
                stack.enter_context(patch.object(cluster, 'inspect_investigation', flow.inspect_investigation))
                with self.assertRaisesRegex(RuntimeError, 'W8 failed') if failure else nullcontext():
                    cluster.exercise(root, guests, '0' * 64)
                create, bind, dispatch, check, inspect, approve, team, land = flow.merge.call_args.args[-8:]
                self.assertIs(create.func, cluster.create_task)
                self.assertIs(bind.func, cluster.bind_target)
                self.assertEqual(bind.args, create.args)
                self.assertIs(dispatch.func, cluster.dispatch_agent)
                self.assertEqual(dispatch.args, create.args)
                self.assertIs(check.func, cluster.start_check)
                self.assertEqual(check.args, create.args)
                self.assertEqual(create.args, (api, database, 3000, CANARY, inspect.args[2]))
                self.assertIs(inspect.func, cluster.inspect_review)
                self.assertEqual(inspect.args[:2], (3000, CANARY))
                self.assertIs(approve.func, cluster.approve_pr)
                self.assertEqual(approve.args, (api, database, 3000, CANARY, inspect.args[2]))
                self.assertIs(team.func, cluster.team_approval)
                self.assertEqual(team.args, (api, None, 3000, inspect.args[2]))
                self.assertIs(land.func, cluster.land_pr)
                self.assertEqual(land.args, (api, None, database, 3000, CANARY, inspect.args[2]))
                expected = [call.merge(api, None, 'http://127.0.0.1:8080', 'f' * 64, runners, SERVER,
                                       create, bind, dispatch, check, inspect, approve, team, land),
                            call.verify(api, RUN, BASE, MERGED, runners, 'f' * 64, receipt),
                            call.inspect_artifact(api, 3000, CANARY, inspect.args[2], dict(id='linux'), MERGED, guests[:-1]),
                            call.recheck(api, receipt), call.deploy(api, BOUND, BASE, MERGED, guests[-1]),
                            call.exercise_rollback(api, None, runners, SERVER, guests[-1], RUN, MERGED, DEPLOYMENT, ui),
                            call.inspect_investigation(api, None, 3000, CANARY, inspect.args[2], guests[-1], evidence, database)]
                self.assertEqual(flow.method_calls, expected[:steps])
                self.assertEqual(cluster.mobile.call_count, int(steps >= 6))
                if not failure:
                    self.assertEqual(cluster.mobile.call_args.args[:2], (3000, CANARY))

    def test_pinned_binding_and_one_approval_after_rejection(self):
        r = self.r
        r.delay = 2
        self.assertEqual(r.deploy(), DEPLOYMENT)
        self.assertEqual(r.bound, BOUND)
        self.assertEqual(r.calls[:3], [PREVIEW, RELEASE, 'read binding'])
        self.assertEqual([d['revision'] for d in r.decisions], [BASE, MERGED])
        first, second = [i for i, action in enumerate(r.calls) if action == DECISION]
        self.assertEqual(r.calls[first - 1], 'unpublished')
        self.assertEqual(r.calls[second - 1], 'unpublished')
        for stage, window in enumerate((r.calls[:first], r.calls[first + 1:second], r.calls[second + 1:])):
            for path in (RELEASE, DETAIL, RUN_PATH, EVENTS):
                self.assertIn((stage, path), window)
        self.assertGreaterEqual(r.elapsed, r.delay)
        self.assertEqual(r.calls[-1], ('deployed', MERGED))
        self.assertEqual(r.calls.count(('deployed', MERGED)), 1)

    def test_completed_release_cannot_be_approved_again(self):
        self.r.before = deepcopy(self.r.done)
        self.rejected(0)

    def test_scheduler_can_claim_before_decision_response(self):
        r = self.r
        # decide() reads DeploymentDetail after committing. A manifest can
        # appear between this read and the next, before any bytes are sent.
        r.queued = dict(r.active, release_phase='transferring', transfer=None)
        manifest = dict(r.active['transfer'], confirmed=0, rtt_us=None, bytes_per_second=None,
                        estimate_ms=None, elapsed_ms=None, pass_estimate_ms=None, pass_elapsed_ms=None,
                        remaining_ms=None)
        sending = dict(r.active['transfer'], confirmed=0, elapsed_ms=None, pass_elapsed_ms=None, remaining_ms=9)
        r.polls = [dict(r.queued, transfer=manifest), dict(r.queued, transfer=sending), r.active]
        self.assertEqual(r.deploy(), DEPLOYMENT)
        self.assertFalse(r.polls)
        self.assertEqual(len(r.decisions), 2)

    def test_no_phase_regression_or_early_health(self):
        for receipt in (self.r.queued, dict(self.r.active, health='healthy'),
                        dict(self.r.active, release_phase='inspection'), dict(self.r.active, revision=SOURCE)):
            with self.subTest(phase=receipt['release_phase'], health=receipt['health']):
                self.r = Receipts()
                self.r.polls = [self.r.active, receipt]
                self.rejected(2)

    def test_preview_must_match_reviewed_target_and_policy_before_binding(self):
        for field, value in (('server_id', OTHER), ('branch', 'other'), ('revision', SOURCE),
                             ('config_digest', '0' * 64), ('transport', 'git-build'), ('require_approval', False),
                             ('strategy', 'compose_digest'), ('steps', True), ('rollback_steps', 0),
                             ('timeout_seconds', 60), ('archive_bytes', 0), ('archive_bytes', 524289)):
            with self.subTest(field=field):
                self.r = Receipts()
                preview = self.r.preview
                (preview['expected'] if field in PIN else preview)[field] = value
                with self.assertRaises(RuntimeError):
                    self.r.bind()
                self.assertEqual(self.r.calls, [PREVIEW])
        self.r = Receipts()
        self.r.preview['expected']['transport'] = 'git-build'
        with self.assertRaises(RuntimeError):
            self.r.bind()
        self.assertEqual(self.r.calls, [PREVIEW])

    def test_binding_receipt_and_readback(self):
        for name in ('binding', 'readback'):
            for field, value in (('run_id', OTHER), ('server_id', OTHER), ('config_digest', '0' * 64),
                                 ('phase', HELD), ('deployment_id', DEPLOYMENT), ('require_approval', False),
                                 ('transport', 'git-build')):
                with self.subTest(name=name, field=field):
                    self.r = Receipts()
                    getattr(self.r, name)[field] = value
                    with self.assertRaises(RuntimeError):
                        self.r.bind()
                    self.assertEqual(self.r.calls.count(RELEASE), 1)

    def test_tampering_before_either_decision(self):
        for stage, name in enumerate(('before', 'after')):
            for path, change in (
                (RUN_PATH, dict(id=OTHER)), (RUN_PATH, dict(state='Deploying')),
                (RELEASE, dict(server_id=OTHER)), (RELEASE, dict(run_id=OTHER)), (RELEASE, dict(phase='queued')),
                (RELEASE, dict(require_approval=False)), (RELEASE, dict(config_digest='0' * 64)),
                (DETAIL, dict(id=OTHER)), (DETAIL, dict(run_id=OTHER)), (DETAIL, dict(server_id=OTHER)),
                (DETAIL, dict(revision=BASE)), (DETAIL, dict(revision=SOURCE)), (DETAIL, dict(state='queued')),
                (DETAIL, dict(release_phase='queued')), (DETAIL, dict(health='healthy')),
                (DETAIL, dict(transport='git-build')), (DETAIL, dict(transfer=dict(total=TOTAL, confirmed=0))),
            ):
                with self.subTest(name=name, path=path, change=change):
                    self.r = Receipts()
                    getattr(self.r, name)[path].update(change)
                    self.rejected(stage)

    def test_old_revision_must_be_refused_without_changing_snapshot(self):
        self.r.fail = 'accepted stale'
        with self.assertRaisesRegex(AssertionError, 'expected HTTP 409'):
            self.r.deploy()
        self.assertEqual(len(self.r.decisions), 1)
        for path, change in ((DETAIL, dict(created_at=END, updated_at=END)), (RUN_PATH, dict(task_id=OTHER)),
                             (EVENTS, dict(message='run history changed')),
                             (DECISION, dict(code='invalid_transition'))):
            with self.subTest(path=path):
                self.r = Receipts()
                if path == DECISION:
                    self.r.conflict.update(change)
                elif path == EVENTS:
                    self.r.after[EVENTS]['items'][0].update(change)
                else:
                    self.r.after[path].update(change)
                self.rejected(1)

    def test_actor_and_preexisting_approval(self):
        for change in (dict(is_superadmin=False), dict(user=dict(id=ADMIN, kind='bot'))):
            with self.subTest(change=change):
                self.r = Receipts()
                self.r.me['identity'].update(change)
                self.rejected(0)
        self.r = Receipts()
        self.r.before[EVENTS] = events([APPROVAL])
        self.rejected(0)

    def test_guest_is_checked_before_approval_and_after_delivery(self):
        for fault, count in (('already live', 0), ('live after conflict', 1), ('guest mismatch', 2)):
            with self.subTest(fault=fault):
                self.r = Receipts()
                self.r.fail = fault
                self.rejected(count)

    def test_no_replay_on_lost_approval_or_stalled_deployment(self):
        for fault in ('lost', 'stalled', 'slow read'):
            with self.subTest(fault=fault):
                self.r = Receipts()
                self.r.fail = fault
                self.r.delay = 121 if fault == 'stalled' else 0
                with self.assertRaises(ConnectionResetError if fault == 'lost' else TimeoutError):
                    self.r.deploy()
                self.assertEqual(len(self.r.decisions), 2)
                self.assertNotIn(('deployed', MERGED), self.r.calls)

    def test_approval_receipt_identity(self):
        for change in (dict(id=OTHER), dict(run_id=OTHER), dict(server_id=OTHER), dict(revision=BASE),
                       dict(state=HELD, release_phase=HELD)):
            with self.subTest(change=change):
                self.r = Receipts()
                self.r.queued.update(change)
                self.rejected(2)

    def test_missing_duplicate_or_wrong_approval_event(self):
        for decisions in ([], [APPROVAL, APPROVAL], [dict(APPROVAL, revision=SOURCE)], [dict(APPROVAL, actor=OTHER)],
                          [dict(APPROVAL, server_id=OTHER)], [dict(APPROVAL, deployment_id=OTHER)],
                          [dict(APPROVAL, kind='release.rejected')]):
            with self.subTest(decisions=decisions):
                self.r = Receipts()
                self.r.done[EVENTS] = events(decisions, True)
                self.rejected(2)

    def test_approval_order_and_relay_history(self):
        for index, change in ((0, dict(message=CANARY)), (-7, dict(state='Deploying')), (-6, dict(sequence=0)),
                              (-5, dict(message='SSH archive missing')), (-4, dict(message='{}')),
                              (-3, dict(message=f'SSH archive {"e" * 64}: {TOTAL}/{TOTAL} bytes '
                                                '(zstd, 5800 transmitted before base64, 8 ms)')),
                              (-2, dict(state='VerifyFailed')), (-1, dict(message='health check failed'))):
            with self.subTest(index=index):
                self.r = Receipts()
                self.r.done[EVENTS]['items'][index].update(change)
                self.rejected(2)

    def test_terminal_readbacks_must_agree(self):
        for path, change in (
            (RUN_PATH, dict(id=OTHER)), (RUN_PATH, dict(state='NeedsHuman')), (RUN_PATH, dict(state_version=14)),
            (RELEASE, dict(deployment_id=OTHER)), (RELEASE, dict(server_id=OTHER)), (RELEASE, dict(phase='inspection')),
            (RELEASE, dict(transport='git-build')), (RELEASE, dict(follow_up_task_id=TASK)),
            (DETAIL, dict(id=OTHER)), (DETAIL, dict(run_id=OTHER)), (DETAIL, dict(server_id=OTHER)),
            (DETAIL, dict(revision=SOURCE)), (DETAIL, dict(release_phase='inspection')), (DETAIL, dict(state='failed')),
            (DETAIL, dict(health='failed')), (DETAIL, dict(transport='git-build')), (DETAIL, dict(transfer=None)),
            (DETAIL, dict(port_audit=None)), (DETAIL, dict(port_audit=dict(block=False, complete=True, exposed=1))),
            (DETAIL, dict(rollback_revision=BASE)),
            (DETAIL, dict(retry=dict(failures=1, since=START, retry_at=END, alerted=False))),
        ):
            with self.subTest(path=path, change=change):
                self.r = Receipts()
                self.r.done[path].update(change)
                self.rejected(2)

    def test_incomplete_or_impossible_relay_receipts(self):
        for change in (dict(total=0, confirmed=0), dict(total=True, confirmed=True), dict(confirmed=TOTAL - 1),
                       dict(confirmed=TOTAL + 1), dict(manifests=0), dict(manifests=True), dict(remaining_ms=1),
                       dict(pass_elapsed_ms=9), dict(resumed_at=TOTAL), dict(bytes_per_second=0), dict(rtt_us=True)):
            with self.subTest(change=change):
                self.r = Receipts()
                self.r.done[DETAIL]['transfer'].update(change)
                self.rejected(2)

    def test_diagnostics_do_not_echo_private_receipts(self):
        # An unrelated private event must not appear in successful demo output either.
        for snapshot in (self.r.before, self.r.after, self.r.done):
            snapshot[EVENTS]['items'][1]['message'] = json.dumps(dict(kind='message', content=CANARY))
        self.assertEqual(self.r.deploy(), DEPLOYMENT)
        self.r = Receipts()
        self.r.done[DETAIL]['health'] = CANARY
        self.rejected(2)
        self.r = Receipts()
        self.r.before[DETAIL]['revision'] = CANARY
        self.rejected(0)


if __name__ == '__main__':
    unittest.main()
