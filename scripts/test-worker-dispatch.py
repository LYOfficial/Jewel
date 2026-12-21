# SPDX-License-Identifier: GPL-3.0-or-later
"""Controller readbacks for the mobile post-merge grant and agent dispatch."""
from contextlib import nullcontext
from copy import deepcopy
from pathlib import Path
import unittest
from unittest.mock import Mock, call, patch

import demo_worker_cluster as cluster


ADMIN, TASK, RUN, REPO, VERSION = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(5))
PATH = 'runs/' + RUN
HISTORY = PATH + '/jobs?limit=1'
PIN = dict(branch='main', revision='b' * 40, path='.github/workflows/ci.yml')
BINDING = dict(kind='secret', name='REPORT_KEY', job='report', env='REPORT_KEY',
               scope='repository:' + REPO, revision=VERSION)
APPROVAL = dict(PIN, bindings=[BINDING])


class MobileDispatch(unittest.TestCase):
    def setUp(self):
        identity = dict(is_superadmin=True, must_change_password=False, user=dict(id=ADMIN, username='admin', kind='human'))
        run = dict(id=RUN, task_id=TASK, can_control=True, state='Created', state_version=0)
        jobs = dict(items=[], counts={}, queued=False, workers=[], newer=False, older=False, missing=False)
        self.before = {'auth/me': dict(identity=identity), PATH: run, HISTORY: jobs}
        self.after = {'auth/me': deepcopy(self.before['auth/me']), PATH: dict(run, state='Queued', state_version=1),
                      HISTORY: dict(jobs, workflow_grant=dict(PIN, revoked=False, attached=False))}
        self.ui = Mock()
        self.ui.dispatch_agent.return_value = True
        self.api = Mock(side_effect=lambda p: deepcopy((self.after if self.ui.dispatch_agent.called else self.before)[p]))

    def exercise(self, verified=True):
        with patch.object(cluster, 'mobile', return_value=nullcontext(self.ui)), \
                patch('demo_worker_dispatch_audit.verify_storage', return_value=verified) as audit:
            result = cluster.dispatch_agent(self.api, Path('controller.db'), 3000, 'fixture', [], RUN, APPROVAL)
        audit.assert_called_once_with(Path('controller.db'), ADMIN, RUN, APPROVAL)
        self.ui.dispatch_agent.assert_called_once_with(RUN, APPROVAL)
        self.assertIs(result, True)

    def test_accepted_even_if_worker_advanced(self):
        for state in ('Queued', 'Planning', 'Working', 'PrCreated', 'Reviewing', 'Rework'):
            self.ui.reset_mock()
            with self.subTest(state=state), patch.dict(self.after[PATH], state=state):
                self.exercise()

    def test_no_dispatch_on_unexpected_initial_state(self):
        for obj, fields in ((self.before['auth/me']['identity'], dict(is_superadmin=1)),
                            (self.before[PATH], dict(can_control=False)), (self.before[PATH], dict(state='Queued')),
                            (self.before[PATH], dict(state_version=False)), (self.before[HISTORY], dict(queued=0)),
                            (self.before[HISTORY], dict(workflow_grant=PIN))):
            with self.subTest(fields=fields), patch.dict(obj, fields), self.assertRaises(AssertionError):
                self.exercise()
            self.ui.dispatch_agent.assert_not_called()

    def test_lost_receipt_only_reads_run_and_history(self):
        self.ui.dispatch_agent.side_effect = TimeoutError
        with self.assertRaises(TimeoutError):
            self.exercise()
        self.ui.dispatch_agent.assert_called_once_with(RUN, APPROVAL)
        self.assertEqual(self.api.call_args_list, [call(p) for p in ('auth/me', PATH, HISTORY, PATH, HISTORY)])

    def test_bad_grant_or_readback(self):
        grant = self.after[HISTORY]['workflow_grant']
        for obj, fields in ((grant, dict(attached=True)), (grant, dict(revoked=0)), (grant, dict(branch='other')),
                            (grant, dict(revision='a' * 40)), (grant, dict(path='other')), (grant, dict(bindings=[])),
                            (self.after[HISTORY], dict(items=[{}])), (self.after[PATH], dict(state_version=True)),
                            (self.after[PATH], dict(state='Created')), (self.after[PATH], dict(task_id=ADMIN)),
                            (self.after['auth/me']['identity'], dict(is_superadmin=False))):
            self.ui.reset_mock()
            with self.subTest(fields=fields), patch.dict(obj, fields), self.assertRaises(AssertionError):
                self.exercise()
            self.ui.dispatch_agent.assert_called_once_with(RUN, APPROVAL)

    def test_incomplete_receipts(self):
        for sent, audit in ((1, True), (True, 1)):
            self.ui.reset_mock()
            self.ui.dispatch_agent.return_value = sent
            with self.assertRaises(AssertionError):
                self.exercise(audit)
            self.ui.dispatch_agent.assert_called_once_with(RUN, APPROVAL)


if __name__ == '__main__':
    unittest.main()
