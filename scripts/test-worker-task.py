# SPDX-License-Identifier: GPL-3.0-or-later
"""Check the controller's readback before the new mobile Run can be dispatched."""
from contextlib import nullcontext
from copy import deepcopy
from pathlib import Path
import unittest
from unittest.mock import Mock, call, patch

import demo_worker_cluster as cluster


ADMIN, REPO, TASK, RUN, CODER, REVIEWER = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(6))
MODELS = [dict(role=r, model_id=i, model=m, protocol='openai_compatible', harness=h) for r, i, m, h in (
    ('coder', CODER, 'mock-agent', 'minimal@1'), ('reviewer', REVIEWER, 'mock-reviewer', 'jewel-native@1'))]
STAMP = '2026-12-21 01:23:45'
KEY = 'a' * 32
RECEIPT = dict(id=RUN, task_id=TASK, created_at=STAMP, updated_at=STAMP, state='Created', state_version=0, rework_count=0)
SPEC = dict(id=TASK, repository_id=REPO, repository_owner='acme', repository_name='e2e-api', created_at=STAMP,
            title='Document health response', description='Document the health endpoint and response format',
            mode='single', merge_policy='agent_plus_human', max_rework=1)
PATH = 'runs/' + RUN


class MobileTask(unittest.TestCase):
    def setUp(self):
        self.created = False
        self.ui = Mock()
        self.key = KEY
        self.receipt = deepcopy(RECEIPT)
        self.initial = {'tasks': dict(items=[]), 'runs': dict(items=[])}
        self.saved = {'tasks': dict(items=[SPEC]), 'runs': dict(items=[RECEIPT]), 'tasks/' + TASK: deepcopy(SPEC),
                      PATH: dict(RECEIPT, can_control=True), PATH + '/jobs': dict(items=[]),
                      PATH + '/models': dict(run_id=RUN, items=deepcopy(MODELS))}
        self.identity = dict(is_superadmin=True, must_change_password=False, user=dict(id=ADMIN, username='admin', kind='human'))
        self.api = Mock(side_effect=self.read)
        self.ui.create_task.side_effect = self.submit

    def read(self, path):
        if path == 'auth/me':
            return dict(identity=deepcopy(self.identity))
        return deepcopy((self.saved if self.created else self.initial)[path])

    def submit(self, repo, models):
        self.assertFalse(self.created)
        self.assertEqual((repo, models), (REPO, MODELS))
        self.created = True
        return self.receipt, self.key

    def exercise(self, verified=True):
        with patch.object(cluster, 'mobile', return_value=nullcontext(self.ui)), \
                patch('demo_worker_task_audit.verify_storage', return_value=verified) as audit:
            result = cluster.create_task(self.api, Path('controller.db'), 3000, 'fixture', [], REPO, MODELS)
        audit.assert_called_once_with(Path('controller.db'), ADMIN, REPO, MODELS, RECEIPT, KEY)
        self.ui.create_task.assert_called_once_with(REPO, MODELS)
        self.assertEqual(result, RUN)

    def test_matching_task(self):
        self.exercise()

    def test_lost_creation_only_reads_both_lists(self):
        self.ui.create_task.side_effect = TimeoutError
        with self.assertRaises(TimeoutError):
            self.exercise()
        self.ui.create_task.assert_called_once()
        self.assertEqual(self.api.call_args_list, [call(p) for p in ('auth/me', 'tasks', 'runs', 'tasks', 'runs')])

    def test_block_existing_data_or_wrong_identity(self):
        for obj, change in ((self.initial, dict(tasks=dict(items=[SPEC]))), (self.initial, dict(runs=dict(items=[RECEIPT]))),
                            (self.identity, dict(is_superadmin=1)), (self.identity['user'], dict(kind='agent'))):
            with patch.dict(obj, change), self.assertRaises(AssertionError):
                self.exercise()
            self.ui.create_task.assert_not_called()

    def test_bad_readback(self):
        task = self.saved['tasks/' + TASK]
        for obj, data in ((self.receipt, dict(state_version=False)), (self.receipt, dict(rework_count=1)),
                          (task, dict(repository_id=ADMIN)), (task, dict(merge_policy='auto')), (task, dict(max_rework=True)),
                          (self.saved['runs'], dict(items=[RECEIPT] * 2)), (self.saved['tasks'], dict(items=[])),
                          (self.saved[PATH], dict(can_control=1)), (self.saved[PATH + '/models'], dict(items=MODELS[::-1])),
                          (self.saved[PATH + '/jobs'], dict(items=[{}]))):
            self.created = False
            with self.subTest(fields=list(data)), patch.dict(obj, data), self.assertRaises(AssertionError):
                self.exercise()
            self.assertTrue(self.created)

    def test_audit_required(self):
        with self.assertRaises(AssertionError):
            self.exercise(verified=False)
        self.assertTrue(self.created)


if __name__ == '__main__':
    unittest.main()
