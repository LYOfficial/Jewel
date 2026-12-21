# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise merged Run verification against offline JobRecord and JobSummary responses."""
from collections import Counter
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
import hmac
import io
import json
import unittest
from unittest.mock import patch

from demo_worker_verify import script, verify


RUN, TASK, REPO, PR, BATCH, CHECK, REVISION, A, D, C, PRE, LINUX, SECONDARY, REPORT = (
    f'01234567-89ab-7cde-8000-{i:012x}' for i in range(14))
RUNNERS = dict(linux=A, secondary=D, report=C)
BASE, SOURCE, MERGE = (c * 40 for c in 'abc')
SECRET = '0123456789abcdef' * 4
CI, REWORK = '.github/workflows/ci.yml', '.github/workflows/rework.yml'
JOBS = f'runs/{RUN}/jobs'
HISTORY = JOBS + '?limit=4'
GRANT = f'runs/{RUN}/workflow-grant'
DENIED = dict(code='record_not_found', details=dict(http_status=404))


def responses():
    full, compact = [], []
    grant = dict(branch='main', path=CI, revision=BASE, attached=True, revoked=False)
    binding = dict(job='report', name='REPORT_KEY', env='REPORT_KEY', kind='secret',
                   scope='repository:' + REPO, revision=REVISION)
    data = {
        JOBS: dict(items=full, post_merge_discovery='matched'),
        HISTORY: dict(items=compact, post_merge_discovery='matched', workflow_grant=grant,
                      counts=dict(presubmit=1, postsubmit=3), workers=sorted([A, D, C]),
                      missing=False, older=False, newer=False, queued=False),
        GRANT: dict(branch='main', revision=MERGE, items=[dict(path=CI, bindings=[binding])]),
        'runs/' + RUN: dict(id=RUN, task_id=TASK, state='Merged', rework_count=1),
        'tasks/' + TASK: dict(id=TASK, repository_id=REPO, max_rework=1, merge_policy='agent_plus_human'),
        'repositories': dict(items=[dict(id=REPO, owner='acme', name='e2e-api', visibility='private',
                                         default_branch='main')]),
        'auth/me': dict(identity=dict(is_superadmin=True, user=dict(kind='human'))),
    }
    # Deliberately reuse the linux label and worker, and vary the order between lists.
    for job_id, key, runner, name, start in (
            (LINUX, 'linux', A, 'worker-a', 3), (PRE, 'rework', A, 'worker-a', 0),
            (SECONDARY, 'secondary', D, 'worker-d', 3), (REPORT, 'report', C, 'trusted-c', 5)):
        pre, report = job_id == PRE, job_id == REPORT
        branch, oid = ('agent/' + RUN, SOURCE) if pre else ('main', MERGE)
        commands = [['__jewel_checkout__', branch, '', 'pinned'], ['git', 'checkout', '--detach', oid],
                    ['sh', '-c', 'offline check' if pre else script(key)]]
        job = dict(id=job_id, run_id=RUN, job_key=(CHECK if pre else BATCH) + ':' + key,
                   workflow_name=REWORK if pre else CI, trust_level='presubmit' if pre else 'postsubmit',
                   needs=json.dumps([BATCH + ':linux', BATCH + ':secondary'] if report else []), matrix='{}',
                   state='succeeded', runner_server_id=runner, state_version=2, attempts=1, error=None,
                   max_attempts=3, timeout_minutes=30, workflow_deadline=1767247200, attempt_deadline=1767227400 + start,
                   created_at='2026-01-01 00:00:00' if pre else '2026-01-01 00:00:02',
                   started_at=f'2026-01-01 00:00:0{start}', finished_at=f'2026-01-01 00:00:0{start + 1}')
        if not pre:
            job['merge_oid'] = MERGE
        summary = dict(job, dispatch_oid=None, run_oid=None, schedule_oid=None, scheduled_at=None)
        if pre:
            summary.update(merge_oid=None, check_pr_id=PR, check_source_oid=SOURCE, check_target_oid=BASE)
        if report:
            summary['trusted'] = True
        compact.insert(0, summary)
        job.update(commands=json.dumps(commands), env='{}', required_labels=json.dumps(['linux' if pre or report else key]),
                   step_env=json.dumps([{}, {}, {'MASK_CANARY': 'jewel-mask-probe'} if report else {}]))
        full.append(job)
        path = 'jobs/' + job_id
        data[path] = job.copy()
        if pre:
            continue  # Presubmit logs, attempts and preview belong to the separate recheck.
        assignment = dict(attempt=1, server_id=runner, name=name, role='trusted' if report else 'worker',
                          state='succeeded', cross_region=False, claimed_at=1767225600 + start, ended_at=1767225601 + start)
        data[path + '/attempts'] = dict(job_id=job_id, run_id=RUN, state_version=2, attempts=1, items=[assignment])
        proof = f'worker-sandbox-ok {key} {BASE} {MERGE}'
        output = proof + '\n'
        if report:
            output += 'injected ' + hmac.digest(SECRET.encode(), proof.encode(), 'sha256').hex() + '\nmask [REDACTED]\n'
        data[path + '/logs'] = dict(items=[dict(job_id=job_id, sequence=0, attempt=1, stream='stdout', content=output)])
    return data


class History(unittest.TestCase):
    def setUp(self):
        self.data = responses()
        self.receipt = dict(job=self.data['jobs/' + PRE].copy(),
                            preview=dict(job_id=PRE, run_id=RUN, pr_id=PR, source_oid=SOURCE, target_oid=BASE))
        self.reads = Counter()
        self.writes = 0
        self.pending = []
        self.after = {}
        self.denied = DENIED

    def api(self, path, body=None, status=200):
        if body is not None:
            self.writes += 1
            self.assertTrue(path == JOBS and status == 404 and self.writes == 1 and body == dict(
                workflow='jobs:\n  denied:\n    runs-on: linux\n    steps: [{run: "true"}]\n', runner_server_id=C))
            return self.denied.copy()
        self.assertEqual(status, 200)
        self.reads[path] += 1
        if path == JOBS and self.pending:
            return self.pending.pop(0)
        if self.writes and path in self.after:
            return deepcopy(self.after[path])
        return deepcopy(self.data[path])

    def check(self):
        self.writes = 0
        verified = verify(self.api, RUN, BASE, MERGE, RUNNERS, SECRET, self.receipt)
        self.assertEqual(verified, self.data['jobs/' + LINUX])

    def test_four_jobs_and_denial_readback(self):
        self.pending = [dict(items=[self.receipt['job']], post_merge_discovery='pending'), deepcopy(self.data[JOBS])]
        self.pending[1]['items'][0].update(state='running', state_version=1, finished_at=None)
        with patch('time.sleep') as pause:
            self.check()
        self.assertEqual(pause.call_count, 2)
        self.assertEqual(self.writes, 1)
        self.assertEqual(self.reads[JOBS], 4)
        for path in (HISTORY, GRANT, 'jobs/' + PRE):
            self.assertEqual(self.reads[path], 2)
        for job in (LINUX, SECONDARY, REPORT):
            for suffix in ('', '/attempts', '/logs'):
                self.assertEqual(self.reads['jobs/' + job + suffix], 2)

    def test_missing_extra_or_duplicate(self):
        for path in (JOBS, HISTORY):
            items = self.data[path]['items']
            for i in range(4):
                for replacement in ([], [items[(i + 1) % 4]], [items[i], dict(items[i], id=TASK)]):
                    rows = items[:i] + replacement + items[i + 1:]
                    with self.subTest(path=path, index=i, size=len(rows)), patch.dict(self.data[path], items=rows), \
                            self.assertRaises(RuntimeError):
                        self.check()

    def test_history_and_grant(self):
        page = self.data[HISTORY]
        report, secondary, pre, linux = page['items']
        for record, change in (
            (page, dict(older=True)), (page, dict(queued=True)), (page, dict(workers=[A, A, D, C])),
            (page, dict(counts=dict(postsubmit=3))), (page, dict(counts=dict(presubmit=True, postsubmit=3))),
            (pre, dict(check_source_oid=MERGE)), (pre, dict(check_target_oid=SOURCE)), (pre, dict(check_pr_id=TASK)),
            (pre, dict(merge_oid=MERGE)), (pre, dict(attempts=1.0)), (pre, dict(trusted=True)),
            (linux, dict(trusted=True)), (secondary, dict(check_pr_id=PR)), (report, dict(trusted=1)),
            (report, dict(trusted=False)), (page['workflow_grant'], dict(attached=False)),
            (page['workflow_grant'], dict(revoked=True)), (page['workflow_grant'], dict(revision=MERGE)),
            (self.data[GRANT], dict(items=[*self.data[GRANT]['items'], dict(path=REWORK, bindings=[])])),
            (self.data[GRANT]['items'][0]['bindings'][0], dict(job='rework')),
        ):
            with self.subTest(fields=list(change)), patch.dict(record, change), self.assertRaises(RuntimeError):
                self.check()

    def test_plan_and_execution(self):
        linux, pre, secondary, report = self.data[JOBS]['items']
        for record, change in (
            (pre, dict(commands='[]')), (pre, dict(attempts=True)), (pre, dict(error='changed')),
            (self.data['jobs/' + PRE], dict(env='{"unexpected":"value"}')),
            (linux, dict(merge_oid=SOURCE)), (secondary, dict(runner_server_id=A)), (report, dict(needs='[]')),
            (self.data['jobs/' + REPORT + '/attempts']['items'][0], dict(role='worker')),
            (self.data['jobs/' + LINUX + '/attempts']['items'][0], dict(cross_region=0)),
            (self.data['jobs/' + SECONDARY + '/attempts']['items'][0], dict(cross_region=True)),
            (self.data['jobs/' + SECONDARY + '/logs']['items'][0], dict(attempt=2)),
            (self.data['jobs/' + SECONDARY + '/logs']['items'][0], dict(sequence=False)),
            (self.data['jobs/' + LINUX + '/logs']['items'][0], dict(content='wrong revision')),
        ):
            with self.subTest(fields=list(change)), patch.dict(record, change), self.assertRaises(RuntimeError):
                self.check()

    def test_presubmit_during_discovery(self):
        for change in (dict(state='running'), dict(attempts=1.0), dict(runner_server_id=C)):
            self.pending = [dict(items=[dict(self.receipt['job'], **change)], post_merge_discovery='pending')]
            with self.subTest(fields=list(change)), patch('time.sleep') as pause, self.assertRaises(RuntimeError):
                self.check()
            pause.assert_not_called()
            self.assertEqual(self.writes, 0)

    def test_invalid_presubmit_receipt(self):
        pre = self.data[JOBS]['items'][1]
        with patch.dict(self.receipt, clear=True), self.assertRaisesRegex(RuntimeError, 'missing presubmit'):
            self.check()
        for change in (dict(runner_server_id=D), dict(runner_server_id=C), dict(trust_level='postsubmit'),
                       dict(required_labels='["secondary"]'), dict(state='running'), dict(workflow_name=CI),
                       dict(job_key=CHECK + ':report')):
            with self.subTest(fields=list(change)), patch.dict(self.receipt['job'], change), patch.dict(pre, change), \
                    self.assertRaisesRegex(RuntimeError, 'presubmit receipt'):
                self.check()

    def test_job_alone_pins_history_source(self):
        del self.receipt['preview']
        self.check()
        self.data[HISTORY]['items'][2]['check_source_oid'] = 'd' * 40
        with self.assertRaises(RuntimeError):
            self.check()

    def test_rejection_and_changed_readback(self):
        self.denied = dict(DENIED, code='forbidden')
        with self.assertRaises(RuntimeError):
            self.check()
        self.denied = DENIED
        for path, change in (
            (JOBS, dict(items=self.data[JOBS]['items'][1:])), (HISTORY, dict(counts=dict(presubmit=1.0, postsubmit=3))),
            (GRANT, dict(revision=BASE)), ('jobs/' + PRE, dict(attempts=True)), ('jobs/' + REPORT, dict(attempts=2)),
            ('jobs/' + LINUX + '/logs', dict(items=[])), ('jobs/' + SECONDARY + '/attempts', dict(items=[])),
        ):
            self.after = {path: dict(self.data[path], **change)}
            with self.subTest(path=path), self.assertRaises(RuntimeError):
                self.check()
            self.assertEqual(self.writes, 1)

    def test_no_response_data_in_diagnostics(self):
        log = self.data['jobs/' + REPORT + '/logs']['items'][0]
        for value in (SECRET, SECRET[:14], 'private-diagnostic'):
            log['content'] = value
            output = io.StringIO()
            with redirect_stdout(output), redirect_stderr(output), self.assertRaises(RuntimeError) as error:
                self.check()
            self.assertFalse(value in output.getvalue() + str(error.exception))


if __name__ == '__main__':
    unittest.main()
