# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the second, deliberately unhealthy release without booting a guest."""
from contextlib import nullcontext, redirect_stderr, redirect_stdout
from copy import deepcopy
from io import StringIO
import json
import unittest
from unittest.mock import Mock, patch

import demo_worker_cluster as cluster
from demo_worker_release import DIGEST
from demo_worker_rollback import rollback


RUN, TASK, SERVER, DEPLOY, ADMIN, REPO, FOLLOW, FIRST, GOOD = (
    f'12345678-abcd-7123-b000-{i:012x}' for i in range(9))
PREVIOUS, MERGED = 'a' * 40, 'b' * 40
PATH = 'runs/' + RUN
DETAIL = 'deployments/' + DEPLOY
RELEASE, EVENTS = PATH + '/release', PATH + '/events'
INVESTIGATE, NEW_TASK = DETAIL + '/follow-up', 'tasks/' + FOLLOW
HELD = 'awaiting_approval'
START, END = '2026-01-01 00:00:01', '2026-01-01 00:00:05'
REASON = 'HTTP health check expected 200, got Some(503)'
CANARY = 'private-rollback-value-34df'
BOUND = dict(server_id=SERVER, run_id=RUN, transport='relay', config_digest=DIGEST, require_approval=True,
             deployment_id=None, follow_up_task_id=None, phase='bound')


def receipts():
    release = dict(BOUND, phase=HELD, deployment_id=DEPLOY)
    run = dict(id=RUN, task_id=TASK, state='Merged', state_version=9, rework_count=0, can_control=False,
               created_at=START, updated_at=START)
    task = dict(id=TASK, repository_id=REPO, repository_owner='acme', repository_name='e2e-api',
                title='Exercise isolated rollback', description='Return HTTP 503 on the isolated health endpoint',
                mode='single', merge_policy='agent_plus_human', max_rework=0, created_at=START)
    staff = dict(user=dict(id=ADMIN, username='admin', display_name=CANARY, kind='human', created_at=START),
                 is_superadmin=True, must_change_password=False)
    detail = dict(id=DEPLOY, run_id=RUN, server_id=SERVER, revision=MERGED, state=HELD, release_phase=HELD,
                  rollback_revision=None, created_at=START, updated_at=START, transfer=None, port_audit=None,
                  transport='relay', health='pending', retry=None)
    rows = []

    def add(state, message, at=END):
        rows.append(dict(sequence=len(rows), state=state, message=message, created_at=at))

    add('Created', 'run created', START)
    add('Reviewing', json.dumps(dict(kind='review.completed', verdict='approve')), START)
    add('Merged', f'merged {MERGED}; deployment {DEPLOY} {HELD}', START)
    before = {PATH: run, DETAIL: detail, RELEASE: release, EVENTS: dict(items=deepcopy(rows)),
              'tasks/' + TASK: task, 'auth/me': dict(identity=staff), PATH + '/jobs': dict(items=[])}
    link = dict(bytes_per_second=1000000, rtt_us=1000)
    progress = dict(total=30720, confirmed=30720, manifests=1, resumed_at=0, estimate_ms=9, elapsed_ms=8,
                    pass_estimate_ms=9, pass_elapsed_ms=8, remaining_ms=0, updated_at=END, **link)
    pin = dict(deployment_id=DEPLOY, server_id=SERVER, revision=MERGED)
    add('Merged', json.dumps(dict(kind='release.approved', actor=ADMIN, **pin)))
    add('Deploying', 'SSH transfer: SHA-256 verified chunks')
    archive = 'SSH archive ' + 'd' * 64 + ': '
    add('Deploying', archive + 'verified 0/30720 bytes on target')
    add('Deploying', json.dumps(dict(event='relay.sending', link=link, offset=0, wire_bytes=8000,
                                     estimate_ms=9, remaining_ms=9, deadline_ms=30000)))
    add('Deploying', archive + '30720/30720 bytes (zstd, 5800 transmitted before base64, 8 ms)')
    add('Verifying', 'node reported health check result')
    add('VerifyFailed', REASON)
    add('RollingBack', 'node attempted rollback')
    add('RolledBack', 'rollback health check passed')
    failure = dict(pin, run_id=RUN, rollback_revision=PREVIOUS, result='RolledBack')
    description = dict(failure, checkpoint_ref='refs/jewel/runs/' + RUN, reason=REASON)
    done = deepcopy(before)
    done.update({PATH: dict(run, state='RolledBack', state_version=14, updated_at=END),
                 DETAIL: dict(detail, state='rolled_back', health='failed', release_phase='finished',
                              rollback_revision=PREVIOUS, updated_at=END, transfer=progress),
                 RELEASE: dict(release, phase='finished', follow_up_task_id=FOLLOW), EVENTS: dict(items=rows),
                 NEW_TASK: dict(task, id=FOLLOW, title='Investigate failed deployment', merge_policy='human_required',
                                created_at=END, description=json.dumps(description)),
                 INVESTIGATE: dict(failure, task_id=FOLLOW, investigation_run_id=None,
                                   repository_owner='acme', repository_name='e2e-api')})
    return before, done


class Scenario:
    def __init__(self):
        self.before, self.done = receipts()
        self.queued = dict(self.before[DETAIL], state='queued', release_phase='queued')
        self.executing = dict(self.queued, state='deploying', release_phase='executing',
                              transfer=self.done[DETAIL]['transfer'].copy(), rollback_revision=PREVIOUS)
        self.actions, self.pending = [], []
        self.lost = False
        self.elapsed = 0
        self.reads = []

    def approve(self, held, body):
        expected = dict(server_id=SERVER, revision=MERGED, confirm=True, decision='approve')
        if held != self.before[DETAIL] or body != expected or body['confirm'] is not True or self.actions != ['healthy']:
            raise AssertionError('unexpected decision or duplicate write')
        self.actions.append('approved')
        if self.lost:
            raise ConnectionResetError('lost approval')
        return deepcopy(self.queued)

    def api(self, path, body=None, status=200):
        if body is not None:
            raise AssertionError('only the mobile browser may write the second approval')
        if status != 200:
            raise AssertionError('unexpected read status')
        approved = 'approved' in self.actions
        if approved:
            self.reads.append(path)
        if approved and path == DETAIL and self.pending:
            return deepcopy(self.pending.pop(0))
        return deepcopy((self.done if approved else self.before)[path])

    def check_deployed(self, previous):
        if previous != PREVIOUS or self.actions:
            raise AssertionError('expected prior service before approval')
        self.actions.append('healthy')

    def check_rolled_back(self, previous, merged):
        if (previous, merged) != (PREVIOUS, MERGED) or self.actions != ['healthy', 'approved']:
            raise AssertionError('wrong guest recovery check')
        self.actions.append('restored')

    def sleep(self, seconds):
        self.elapsed += seconds
        if seconds <= 0 or self.elapsed > 120:
            raise AssertionError('unbounded wait')

    def check(self):
        with patch('time.monotonic', side_effect=lambda: self.elapsed), patch('time.sleep', self.sleep):
            return rollback(self.api, BOUND.copy(), PREVIOUS, MERGED, self, self)


class Recovery(unittest.TestCase):
    def setUp(self):
        self.output = StringIO()
        for redirect in (redirect_stdout, redirect_stderr):
            scope = redirect(self.output)
            scope.__enter__()
            self.addCleanup(scope.__exit__, None, None, None)

    def tearDown(self):
        self.assertNotIn(CANARY, self.output.getvalue())

    def test_held_then_queued_claimed_and_rolled_back(self):
        r = Scenario()
        r.pending = [r.queued, dict(r.executing, release_phase='transferring', transfer=None), r.executing]
        self.assertEqual(r.check(), (DEPLOY, FOLLOW))
        self.assertEqual(r.actions, ['healthy', 'approved', 'restored'])
        self.assertFalse(r.pending)

    def test_reject_before_approval(self):
        for path, key, value in [(RELEASE, 'server_id', GOOD), (RELEASE, 'require_approval', 1),
                                 (DETAIL, 'revision', PREVIOUS), (DETAIL, 'health', 'healthy'),
                                 (PATH, 'rework_count', False), (PATH, 'state', 'Deploying')]:
            with self.subTest(path=path, key=key):
                r = Scenario()
                r.before[path][key] = value
                with self.assertRaises(RuntimeError):
                    r.check()
                self.assertNotIn('approved', r.actions)

    def test_wrong_target_or_outcome(self):
        for path, key, value in [(RELEASE, 'deployment_id', GOOD), (RELEASE, 'follow_up_task_id', None),
                                 (DETAIL, 'state', 'succeeded'), (DETAIL, 'health', 'healthy'),
                                 (DETAIL, 'rollback_revision', MERGED), (DETAIL, 'revision', PREVIOUS),
                                 (DETAIL, 'server_id', GOOD), (PATH, 'state', 'NeedsHuman'),
                                 (PATH, 'state_version', 13), (NEW_TASK, 'merge_policy', 'agent_plus_human'),
                                 (NEW_TASK, 'repository_name', 'other'), (NEW_TASK, 'id', TASK),
                                 (INVESTIGATE, 'investigation_run_id', FIRST), (INVESTIGATE, 'revision', PREVIOUS)]:
            with self.subTest(path=path, key=key):
                r = Scenario()
                r.done[path][key] = value
                with self.assertRaises(RuntimeError):
                    r.check()

    def test_follow_up_corresponds_to_http_failure(self):
        for key, value in [('deployment_id', GOOD), ('server_id', GOOD), ('run_id', FIRST), ('result', 'Failed'),
                           ('revision', PREVIOUS), ('rollback_revision', MERGED), ('checkpoint_ref', 'refs/heads/main'),
                           ('reason', 'HTTP health check expected 200, got Some(500)')]:
            with self.subTest(key=key):
                r = Scenario()
                task = r.done[NEW_TASK]
                task['description'] = json.dumps({**json.loads(task['description']), key: value})
                with self.assertRaises(RuntimeError):
                    r.check()

    def test_no_false_positive_for_other_errors_or_rewritten_history(self):
        for index, change in [(0, dict(message=CANARY)), (3, dict(message='{}')),
                              (-4, dict(state='DeployFailed')), (-3, dict(message='unrelated 503')),
                              (-2, dict(state='RollingBack', sequence=False)), (-1, dict(message='failed'))]:
            with self.subTest(index=index):
                r = Scenario()
                r.done[EVENTS]['items'][index].update(change)
                with self.assertRaises(RuntimeError) as context:
                    r.check()
                self.assertNotIn(CANARY, str(context.exception))
        r = Scenario()
        reason = REASON.replace('503', '500')
        r.done[EVENTS]['items'][-3]['message'] = reason
        task = r.done[NEW_TASK]
        task['description'] = json.dumps(dict(json.loads(task['description']), reason=reason))
        with self.assertRaises(RuntimeError):
            r.check()

    def test_relay_and_attempted_restore(self):
        for change in [dict(confirmed=0), dict(manifests=True), dict(remaining_ms=20), dict(elapsed_ms=7)]:
            with self.subTest(change=change):
                r = Scenario()
                r.done[DETAIL]['transfer'].update(change)
                with self.assertRaises(RuntimeError):
                    r.check()
        r = Scenario()
        r.pending = [dict(r.executing, rollback_revision=None)]
        with self.assertRaises(RuntimeError):
            r.check()

    def test_lost_approval_and_timeout_never_repeat(self):
        r = Scenario()
        r.lost = True
        with self.assertRaises(ConnectionResetError):
            r.check()
        self.assertEqual(r.actions, ['healthy', 'approved'])
        self.assertEqual(r.reads, [DETAIL])
        for key, value in [('id', GOOD), ('revision', PREVIOUS), ('server_id', GOOD), ('state', HELD)]:
            with self.subTest(key=key):
                r = Scenario()
                r.queued[key] = value
                with self.assertRaises(RuntimeError):
                    r.check()
                self.assertEqual(r.actions, ['healthy', 'approved'])
                self.assertEqual(r.reads, [DETAIL])
        r = Scenario()
        r.pending = [r.executing] * 250
        with self.assertRaises(TimeoutError):
            r.check()
        self.assertEqual(r.actions, ['healthy', 'approved'])

    def test_second_run_preserves_first_and_remote_main(self):
        healthy = dict(id=GOOD, run_id=FIRST, server_id=SERVER, revision=PREVIOUS, state='succeeded', health='healthy')
        checked = dict(items=[dict(id=i) for i in range(4)], post_merge_discovery='matched')
        follow = dict(id=FOLLOW, title='Investigate failed deployment')
        changes = dict(deployment_id=DEPLOY, previous_deployment_id=GOOD, run_id=RUN, server_id=SERVER,
                       revision=MERGED, rollback_revision=PREVIOUS, paths=['health.py'])
        for fault in (None, 'first', 'target', 'jobs', 'changed', 'main', 'duplicate', 'file', 'prior', 'started',
                      'created', 'replaced', 'shifted', 'changed-again'):
            with self.subTest(fault=fault), patch('demo_worker_failure.merge_failure') as merge, \
                    patch('demo_worker_rollback.rollback', return_value=(DEPLOY, FOLLOW)) as restore:
                git = Mock(return_value=(PREVIOUS if fault == 'main' else MERGED) + '\trefs/heads/main')
                ui = Mock()
                link = receipts()[1][INVESTIGATE]
                merge.return_value = (RUN, MERGED, dict(BOUND, server_id=GOOD) if fault == 'target' else BOUND)
                api = Mock(side_effect=[healthy, dict(items=[]) if fault == 'jobs' else checked,
                                        dict(healthy, state='failed') if fault == 'first' else healthy,
                                        dict(state='Succeeded'), dict(items=[]) if fault == 'changed' else checked,
                                        dict(items=[follow, follow] if fault == 'duplicate' else [follow]),
                                        dict(changes, paths=[]) if fault == 'file' else
                                        dict(changes, previous_deployment_id=DEPLOY) if fault == 'prior' else changes,
                                        dict(link, investigation_run_id=RUN if fault == 'started' else None),
                                        dict(link, investigation_run_id=RUN) if fault == 'created' else
                                        dict(link, task_id=TASK) if fault == 'replaced' else link,
                                        dict(healthy, revision=MERGED) if fault == 'shifted' else healthy,
                                        dict(changes, paths=[]) if fault == 'changed-again' else changes])
                args = (api, git, {}, SERVER, object(), FIRST, PREVIOUS, GOOD, ui)
                if fault:
                    with self.assertRaises(AssertionError):
                        cluster.exercise_rollback(*args)
                else:
                    self.assertEqual(cluster.exercise_rollback(*args), (link, healthy, checked, changes))
                    git.assert_called_once_with('ls-remote', 'origin', 'refs/heads/main')
                    ui.verify.assert_called_once_with(changes)
                self.assertEqual(restore.call_count, int(fault not in ('target', 'jobs')))
                if restore.called:
                    self.assertIs(restore.call_args.args[-1], ui)

    def test_investigation_lost_or_ambiguous_reply_only_reads_link(self):
        for result in (ConnectionResetError(), None, True, '', RUN, FIRST):
            with self.subTest(result=result):
                data = receipts()[1]
                data[PATH + '/jobs'] = dict(items=[])
                api, ui, guest = Mock(side_effect=lambda path, rows=data: deepcopy(rows[path])), Mock(), Mock()
                evidence = data[INVESTIGATE], dict(run_id=FIRST), {}, {}
                ui.investigate.side_effect = [result]
                with patch.object(cluster, 'mobile', return_value=nullcontext(ui)), \
                        self.assertRaises((AssertionError, ConnectionResetError)):
                    cluster.inspect_investigation(api, None, 3000, CANARY, [], guest, evidence, None)
                ui.investigate.assert_called_once_with(evidence[0])
                self.assertEqual([c.args for c in api.call_args_list], [(path,) for path in (
                    INVESTIGATE, DETAIL, PATH, RELEASE, PATH + '/jobs', NEW_TASK, INVESTIGATE)])
                guest.check_rolled_back.assert_not_called()


if __name__ == '__main__':
    unittest.main()
