# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline acceptance of the rework PR check, including its post-merge evidence."""
from copy import deepcopy
from hashlib import sha256
from itertools import count
import json
import re
from textwrap import dedent
import unittest
from unittest.mock import patch
from urllib.parse import parse_qs

import demo_worker_presubmit as worker


RUN, PR_ID, JOB, BATCH, LINUX, SECONDARY, TRUSTED = (
    f'01234567-89ab-7cde-8000-{i:012x}' for i in range(1, 8))
RUNNERS = dict(linux=LINUX, secondary=SECONDARY, report=TRUSTED)
BASE, FIRST, FINAL, MERGED = (c * 40 for c in 'abcd')
PINS = dict(source_oid=FINAL, target_oid=BASE, expected_revision=0)
PAIR = dict(pr_id=PR_ID, source_oid=FINAL, target_oid=BASE)
PATH = '.github/workflows/rework.yml'
CI = '.github/workflows/ci.yml'
PR = 'pull-requests/' + PR_ID
CHECKS = PR + '/checks'
JOBS = f'runs/{RUN}/jobs'
DETAIL = 'jobs/' + JOB
ATTEMPTS, LOGS, PREVIEW = (DETAIL + '/' + name for name in ('attempts', 'logs', 'check-preview'))
START, END = '2026-01-01 00:00:01', '2026-01-01 00:00:03'
PROOF = f'worker-presubmit-ok {BASE} {FIRST} {FINAL}\n'
HTML = f'<main><h1>Health</h1><p>GET /healthz returns JSON.</p><code>{FINAL}</code></main>'
MARKER = 'JEWEL_PREVIEW_HTML '
OUTPUT = PROOF + MARKER + HTML + '\n'


def definition():
    # Only the demo's literal run block is needed to construct the server plan.
    # Never execute a shell command or the Python embedded in the workflow.
    text = worker.workflow()
    header, block = text.split('      - run: |\n')
    instance, = re.findall(r'^  ([\w-]+):$', header, re.M)
    return text, instance, dedent(block)


def logs(output):
    # Split the marker itself across stdout segments with an intervening Git diagnostic.
    cut = output.find(MARKER) + 8
    chunks = [('stdout', output[:cut]), ('stderr', 'HEAD is now at ccccccc rework\n'), ('stdout', output[cut:])]
    return [dict(job_id=JOB, attempt=1, sequence=i, stream=stream, content=content, created_at=START)
            for i, (stream, content) in enumerate(chunks)]


class Receipts:
    def __init__(self):
        text, instance, script = definition()
        self.definition = dict(path=PATH, jobs=1, matches=True, reason=None, digest=sha256(text.encode()).hexdigest())
        self.checks = dict(**PAIR, edit_revision=0, dispatch='available', discovery_pending=False, items=[],
                           workflow_changed=False, workflows=[dict(path=CI, matches=False, reason='event_mismatch'),
                                                              self.definition])
        reason = 'invalid run transition: pull request revision changed'
        self.rejected = dict(code='invalid_transition', details=dict(http_status=409), error=reason, message=reason)
        commands = [['__jewel_checkout__', 'agent/' + RUN, '', 'pinned'],
                    ['git', 'checkout', '--detach', FINAL], ['sh', '-c', script]]
        self.queued = dict(id=JOB, run_id=RUN, workflow_name=PATH, job_key=BATCH + ':' + instance,
                           needs='[]', matrix='{}', env='{}', step_env='[{},{},{}]', required_labels='["linux"]',
                           commands=json.dumps(commands, separators=(',', ':')), state='queued', state_version=0,
                           trust_level='presubmit', runner_server_id=None, error=None, attempts=0, max_attempts=3,
                           timeout_minutes=30, workflow_deadline=1767247200, attempt_deadline=None,
                           created_at='2026-01-01 00:00:00', started_at=None, finished_at=None)
        self.created = dict(**PAIR, edit_revision=0, workflow=PATH, items=[self.queued])
        self.running = dict(self.queued, runner_server_id=LINUX, attempts=1, state='running', state_version=1,
                            started_at=START, attempt_deadline=1767227401)
        self.job = dict(self.running, state='succeeded', state_version=2, finished_at=END)
        self.result = dict(job_id=JOB, run_id=RUN, path=PATH, instance=instance, state='succeeded',
                           attempts=1, finished_at=END)
        self.claim = dict(attempt=1, server_id=LINUX, name='worker-a', role='worker', state='succeeded',
                          claimed_at=1767225601, ended_at=1767225603, cross_region=False)
        self.attempts = dict(job_id=JOB, run_id=RUN, state_version=2, attempts=1, items=[self.claim])
        self.preview = dict(**PAIR, job_id=JOB, run_id=RUN, state_version=2, attempt=1, html=HTML)
        self.logs = dict(items=logs(OUTPUT))
        self.jobs = dict(items=[self.job])
        self.results = [self.result]
        self.before, self.after_rejection = [], []
        self.pending = []
        self.posts, self.reads = [], []
        self.lost = False

    def history(self):
        summary = {k: v for k, v in self.job.items() if k not in ('commands', 'env', 'step_env', 'required_labels')}
        summary.update(merge_oid=None, dispatch_oid=None, run_oid=None, schedule_oid=None, scheduled_at=None,
                       check_pr_id=PR_ID, check_source_oid=FINAL, check_target_oid=BASE)
        grant = dict(branch='main', revision=BASE, path=CI, revoked=False, attached=False)
        return dict(items=[summary], counts=dict(presubmit=1), queued=False, workers=[self.job['runner_server_id']],
                    newer=False, older=False, missing=False, workflow_grant=grant)

    def api(self, path, body=None, status=200, *, method=None):
        if body is not None:
            self.posts.append((path, deepcopy(body), status))
            expected = [(CHECKS, dict(PINS, path=PATH, source_oid=FIRST), 409)]
            if method not in (None, 'POST') or self.posts != expected:
                raise AssertionError(f'unexpected write: {self.posts}')
            return deepcopy(self.rejected)

        route, _, query = path.partition('?')
        stage = len(self.posts)
        self.reads.append((stage, route))
        if method not in (None, 'GET') or status != 200 or len(self.reads) > 500:
            raise AssertionError(f'unexpected read or unbounded wait: {path}')
        if route == CHECKS:
            page = deepcopy(self.checks)
            if stage == 2:
                page['items'] = deepcopy(self.results)
            if parse_qs(query).get('results_only') == ['true']:
                page.pop('workflow_changed', None)
                page['workflows'] = []
            return page
        if route == JOBS:
            if stage < 2:
                return dict(items=deepcopy(self.before if stage == 0 else self.after_rejection))
            return deepcopy(self.history() if query else self.jobs)
        if route == DETAIL and self.pending:
            return deepcopy(self.pending.pop(0))
        data = {DETAIL: self.job, ATTEMPTS: self.attempts, LOGS: self.logs, PREVIEW: self.preview}
        if route not in data or stage != 2:
            raise AssertionError(f'unexpected endpoint: {path}')
        return deepcopy(data[route])

    def start_check(self, run, empty):
        if (run != RUN or empty != self.checks or len(self.posts) != 1
                or self.reads[-2:] != [(1, JOBS), (1, CHECKS)]):
            raise AssertionError('unexpected mobile handoff')
        empty['workflows'].clear()
        self.posts.append((CHECKS, dict(source_oid=FINAL, target_oid=BASE, path=PATH), 201))
        if self.lost:
            raise ConnectionResetError('201 lost after enqueue')
        return deepcopy(self.created)

    def check(self):
        return worker.check(self.api, RUN, PR, PINS.copy(), FIRST, RUNNERS.copy(), self.start_check)

    def merge(self):
        self.checks.update(dispatch='closed', workflows=[])
        self.checks.pop('workflow_changed')
        self.reads.clear()


class Presubmit(unittest.TestCase):
    def setUp(self):
        # Advance a virtual clock without replacing time.strptime used for claim validation.
        for name, effect in [('monotonic', count(0, 2)), ('sleep', None)]:
            clock = patch('time.' + name, side_effect=effect)
            clock.start()
            self.addCleanup(clock.stop)

    def test_workflow(self):
        self.assertEqual(worker.PATH, PATH)
        text, _, script = definition()
        self.assertEqual(re.findall(r'^on: (.+)$', text, re.M), ['pull_request'])
        self.assertEqual(re.findall(r'^    runs-on: (.+)$', text, re.M), ['linux'])
        self.assertEqual(re.findall(r'^      - (\w+):', text, re.M), ['uses', 'run'])
        self.assertIn('      - uses: actions/checkout@', text)
        self.assertNotRegex(text, r'(?m)^\s*(secrets|env|with|matrix|strategy|needs):|\$\{\{')
        for evidence in ('GET /healthz returns data.', 'GET /healthz returns JSON.', 'health.md',
                         '65534', '/work/repo', 'JEWEL_JOB_ATTEMPT', 'if_nameindex', 'lo', 'HEAD', '%P'):
            self.assertIn(evidence, script)
        self.assertEqual(script.count('JEWEL_PREVIEW_HTML'), 1)

    def test_one_dispatch_and_read_only_recheck(self):
        r = Receipts()
        r.pending = [r.queued, r.running]
        receipt = r.check()
        self.assertIs(type(receipt), dict)
        self.assertEqual(receipt['job'], r.job)
        self.assertEqual(receipt['preview'], r.preview)
        self.assertEqual(receipt['preview']['job_id'], receipt['job']['id'])
        self.assertFalse(r.pending)
        self.assertIn((1, JOBS), r.reads)
        for route in (CHECKS, JOBS, DETAIL, ATTEMPTS, LOGS, PREVIEW):
            self.assertIn((2, route), r.reads)
        r.merge()
        worker.recheck(r.api, receipt)
        for route in (DETAIL, ATTEMPTS, LOGS, PREVIEW):
            self.assertIn((2, route), r.reads)
        self.assertEqual(len(r.posts), 2)

    def test_stale_request_must_leave_queue_empty(self):
        for fault in ('already queued', 'enqueued on 409', 'wrong conflict'):
            with self.subTest(fault=fault):
                r = Receipts()
                if fault == 'already queued':
                    r.before = r.after_rejection = [r.queued]
                elif fault == 'enqueued on 409':
                    r.after_rejection = [r.queued]
                else:
                    r.rejected['code'] = 'workflow_job_conflict'
                with self.assertRaises((RuntimeError, ValueError)):
                    r.check()
                self.assertLessEqual(len(r.posts), 1)

    def test_no_resubmission_after_lost_response_or_timeout(self):
        for lost in (True, False):
            with self.subTest(lost=lost):
                r = Receipts()
                r.lost = lost
                if not lost:
                    r.job = r.running
                    r.jobs['items'] = [r.running]
                    r.result.update(state='running', finished_at=None)
                with self.assertRaises(ConnectionResetError if lost else TimeoutError):
                    r.check()
                self.assertEqual(len(r.posts), 2)
                if lost:
                    self.assertEqual(r.reads[-2:], [(2, CHECKS), (2, JOBS)])

    def test_invalid_mobile_receipt_only_reads_back(self):
        r = Receipts()
        r.created['edit_revision'] = False
        with self.assertRaises(RuntimeError):
            r.check()
        self.assertEqual([route for stage, route in r.reads if stage == 2], [CHECKS, JOBS])
        self.assertEqual(len(r.posts), 2)

    def test_wrong_revision_or_job(self):
        for record, change in (
            ('checks', dict(pr_id=JOB)), ('checks', dict(source_oid=FIRST)), ('checks', dict(target_oid=FINAL)),
            ('checks', dict(edit_revision=1)), ('definition', dict(digest='0' * 64)),
            ('created', dict(source_oid=FIRST)), ('created', dict(target_oid=FIRST)),
            ('created', dict(workflow=CI)), ('created', dict(edit_revision=1)),
            ('queued', dict(runner_server_id=TRUSTED)), ('queued', dict(state='running')),
            ('result', dict(job_id=BATCH)), ('result', dict(run_id=JOB)), ('result', dict(path=CI)),
            ('result', dict(instance='other')), ('result', dict(state='failed')), ('result', dict(attempts=2)),
            ('job', dict(trust_level='postsubmit')), ('job', dict(merge_oid=MERGED)),
            ('job', dict(attempts=True)), ('job', dict(state_version=3)), ('job', dict(state='failed')),
            ('job', dict(runner_server_id=SECONDARY)), ('job', dict(runner_server_id=TRUSTED)),
        ):
            with self.subTest(record=record, change=change):
                r = Receipts()
                getattr(r, record).update(change)
                with self.assertRaises((RuntimeError, ValueError)):
                    r.check()

    def test_consistently_wrong_plan(self):
        for field, value in (('commands', FIRST), ('commands', MERGED), ('required_labels', '["secondary"]'),
                             ('env', '{"REPORT_KEY":"unexpected"}'), ('step_env', '[{},{},{"X":"1"}]')):
            with self.subTest(field=field, value=value):
                r = Receipts()
                # Matching dispatch and detail responses still need to agree with the reviewed plan.
                r.job[field] = r.queued[field] = r.queued[field].replace(FINAL, value) if field == 'commands' else value
                with self.assertRaises(RuntimeError):
                    r.check()

    def test_missing_or_duplicate_rows(self):
        for name in ('created', 'jobs', 'results', 'attempts', 'logs'):
            for copies in (0, 2):
                with self.subTest(name=name, copies=copies):
                    r = Receipts()
                    rows = r.results if name == 'results' else getattr(r, name)['items']
                    rows *= copies
                    with self.assertRaises((RuntimeError, ValueError, IndexError)):
                        r.check()

    def test_claim_log_and_preview_identity(self):
        for record, change in (
            ('claim', dict(server_id=SECONDARY)), ('claim', dict(name='worker-d')), ('claim', dict(role='trusted')),
            ('claim', dict(state='requeued')), ('claim', dict(attempt=True)), ('claim', dict(ended_at=1767225599)),
            ('attempts', dict(job_id=BATCH)), ('attempts', dict(state_version=1)), ('attempts', dict(attempts=2)),
            ('segment', dict(job_id=BATCH)), ('segment', dict(sequence=0)), ('segment', dict(attempt=None)),
            ('segment', dict(attempt=True)), ('segment', dict(attempt=2)),
            ('preview', dict(job_id=BATCH)), ('preview', dict(pr_id=RUN)), ('preview', dict(run_id=JOB)),
            ('preview', dict(state_version=1)), ('preview', dict(attempt=True)), ('preview', dict(attempt=2)),
            ('preview', dict(source_oid=FIRST)), ('preview', dict(target_oid=MERGED)), ('preview', dict(html='')),
        ):
            with self.subTest(record=record, change=change):
                r = Receipts()
                row = r.logs['items'][1] if record == 'segment' else getattr(r, record)
                row.update(change)
                with self.assertRaises(RuntimeError):
                    r.check()

    def test_exact_proof_and_single_static_preview(self):
        for output in (PROOF, MARKER + HTML + '\n', OUTPUT + MARKER + HTML + '\n', PROOF + OUTPUT,
                       OUTPUT.replace(FIRST, BASE), OUTPUT.replace(FINAL, FIRST), OUTPUT.rstrip('\n')):
            with self.subTest(output=output):
                r = Receipts()
                r.logs['items'] = logs(output)
                with self.assertRaises(RuntimeError):
                    r.check()
        for html in (HTML.replace(FINAL, FIRST), HTML.replace('JSON', 'data'), HTML + '<script>alert(1)</script>'):
            with self.subTest(html=html):
                r = Receipts()
                r.logs['items'] = logs(PROOF + MARKER + html + '\n')
                r.preview['html'] = html
                with self.assertRaises(RuntimeError):
                    r.check()

    def test_missing_or_incomplete_preview_blocks_handoff(self):
        for missing in (None, {}, *Receipts().preview):
            with self.subTest(missing=missing):
                r = Receipts()
                if isinstance(missing, str):
                    del r.preview[missing]
                else:
                    r.preview = missing
                with self.assertRaises(RuntimeError):
                    r.check()
                self.assertIn((2, PREVIEW), r.reads)
                self.assertEqual(len(r.posts), 2)

    def test_post_merge_tampering(self):
        for record, change in (
            ('job', dict(created_at=START)), ('job', dict(runner_server_id=TRUSTED)),
            ('claim', dict(claimed_at=1767225602)), ('claim', dict(attempt=True)),
            ('claim', dict(cross_region=True)),
            ('segment', dict(created_at=END)), ('segment', dict(attempt=1.0)),
            ('preview', dict(source_oid=MERGED)), ('preview', dict(attempt=True)), ('preview', dict(html=HTML + ' ')),
        ):
            with self.subTest(record=record, change=change):
                r = Receipts()
                receipt = r.check()
                r.merge()
                row = r.logs['items'][0] if record == 'segment' else getattr(r, record)
                row.update(change)
                with self.assertRaises(RuntimeError):
                    worker.recheck(r.api, receipt)
                self.assertEqual(len(r.posts), 2)


if __name__ == '__main__':
    unittest.main()
