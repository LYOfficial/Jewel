# SPDX-License-Identifier: GPL-3.0-or-later
"""Verify the controller never writes a release on behalf of the mobile session."""
from contextlib import nullcontext
from copy import deepcopy
from pathlib import Path
import unittest
from unittest.mock import Mock, call, patch

import demo_worker_cluster as cluster
from demo_worker_release import DIGEST


ADMIN, TASK, RUN, SERVER = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(4))
BASE = 'a' * 40
PATH = 'runs/' + RUN
RELEASE = PATH + '/release'
PIN = dict(server_id=SERVER, branch='main', revision=BASE, config_digest=DIGEST)
PLAN = dict(expected=PIN, transport='relay', strategy='script', require_approval=True, steps=1,
            rollback_steps=1, timeout_seconds=30, archive_bytes=20480, estimate=None)
BOUND = dict(run_id=RUN, server_id=SERVER, config_digest=DIGEST, transport='relay', phase='bound',
             require_approval=True, deployment_id=None, follow_up_task_id=None)


class MobileBinding(unittest.TestCase):
    def setUp(self):
        identity = dict(is_superadmin=True, must_change_password=False, user=dict(id=ADMIN, username='admin', kind='human'))
        run = dict(id=RUN, task_id=TASK, can_control=True, state='Created', state_version=0)
        self.before = {'auth/me': dict(identity=identity), PATH: run, RELEASE: dict(code='record_not_found'),
                       RELEASE + '/preview': deepcopy(PLAN)}
        self.after = {'auth/me': dict(identity=deepcopy(identity)), PATH: run.copy(), RELEASE: BOUND.copy(),
                      PATH + '/jobs': dict(items=[])}
        self.ui = Mock()
        self.ui.bind_target.return_value = BOUND.copy()
        self.api = Mock(side_effect=self.request)

    def request(self, path, body=None, *, status=200):
        sent = self.ui.bind_target.called
        if path == RELEASE + '/preview':
            self.assertFalse(sent)
            self.assertEqual(body, dict(server_id=SERVER, transport='relay'))
        elif body is not None:
            self.fail('unexpected controller write')
        self.assertEqual(status, 404 if path == RELEASE and not sent else 200)
        return deepcopy((self.after if sent else self.before)[path])

    def exercise(self, verified=True):
        with patch.object(cluster, 'mobile', return_value=nullcontext(self.ui)), \
                patch('demo_worker_bind_audit.verify_storage', return_value=verified) as audit:
            result = cluster.bind_target(self.api, Path('controller.db'), 3000, 'fixture', [], RUN, BASE, SERVER)
        audit.assert_called_once_with(Path('controller.db'), ADMIN, RUN, BOUND)
        self.ui.bind_target.assert_called_once_with(RUN, PLAN, BOUND)
        self.assertEqual(result, BOUND)

    def test_pinned_before_dispatch(self):
        self.exercise()
        self.assertEqual(self.api.call_args_list, [call('auth/me'), call(PATH), call(RELEASE, status=404),
                         call(RELEASE + '/preview', dict(server_id=SERVER, transport='relay')), call(RELEASE),
                         call(PATH), call('auth/me'), call(PATH + '/jobs')])

    def test_invalid_before_preview(self):
        for key, change in [('auth/me', dict(identity=dict(self.before['auth/me']['identity'], is_superadmin=1))),
                            (PATH, dict(can_control=False)), (PATH, dict(state_version=False)),
                            (PATH, dict(state='Queued')), (RELEASE, dict(code='unknown'))]:
            with self.subTest(key=key), patch.dict(self.before[key], change), self.assertRaises(AssertionError):
                self.exercise()
            self.ui.bind_target.assert_not_called()

    def test_changed_preview(self):
        for change in (dict(expected=dict(PIN, revision='b' * 40)), dict(require_approval=1), dict(steps=True),
                       dict(transport='git-build'), dict(rollback_steps=0), dict(archive_bytes=0)):
            with self.subTest(change=change), patch.dict(self.before[RELEASE + '/preview'], change), self.assertRaises(RuntimeError):
                self.exercise()
            self.ui.bind_target.assert_not_called()

    def test_uncertain_receipt_only_reads_back(self):
        self.ui.bind_target.side_effect = TimeoutError
        with self.assertRaises(TimeoutError):
            self.exercise()
        self.ui.bind_target.assert_called_once_with(RUN, PLAN, BOUND)
        self.assertEqual(self.api.call_args_list[4:], [call(PATH), call(RELEASE)])

    def test_unbound_readback_preserves_first_failure(self):
        def request(path, *args, **kwargs):
            if path == RELEASE and self.ui.bind_target.called:
                raise AssertionError('still unbound')
            return self.request(path, *args, **kwargs)

        self.api.side_effect = request
        self.ui.bind_target.side_effect = TimeoutError
        with patch.object(cluster, 'print', create=True), self.assertRaises(TimeoutError):
            self.exercise()
        self.ui.bind_target.assert_called_once()
        self.assertEqual(self.api.call_args_list[4:], [call(PATH), call(RELEASE)])

    def test_bad_binding_or_readback(self):
        for obj, change in ((self.ui.bind_target.return_value, dict(require_approval=1)),
                            (self.after[RELEASE], dict(server_id=ADMIN)), (self.after[RELEASE], dict(phase='queued')),
                            (self.after[PATH], dict(state_version=False)), (self.after[PATH], dict(task_id=ADMIN)),
                            (self.after['auth/me']['identity'], dict(is_superadmin=1)),
                            (self.after[PATH + '/jobs'], dict(items=[{}]))):
            self.ui.reset_mock()
            with self.subTest(change=change), patch.dict(obj, change), self.assertRaises(AssertionError):
                self.exercise()
            self.ui.bind_target.assert_called_once_with(RUN, PLAN, BOUND)

    def test_unconfirmed_audit(self):
        with self.assertRaises(AssertionError):
            self.exercise(1)
        self.ui.bind_target.assert_called_once_with(RUN, PLAN, BOUND)


if __name__ == '__main__':
    unittest.main()
