# SPDX-License-Identifier: GPL-3.0-or-later
"""Read-only reconciliation after the first mobile approval, before any signature."""
from contextlib import closing, nullcontext
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, call, patch

import demo_worker_cluster as cluster


RUN, PR, ADMIN, HUMAN, OTHER = (f'12345678-abcd-7123-b000-{i:012x}' for i in range(5))
PINS = dict(source_oid='a' * 40, target_oid='b' * 40, expected_revision=0)
EVENT = dict(event='pull_request.reviewed', actor=ADMIN, review_id=HUMAN, pull_request_id=PR,
             inline=False, edit_revision=0, severity=None, decision='approve',
             source_oid=PINS['source_oid'], target_oid=PINS['target_oid'])


class Approval(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / 'review db.sqlite'
        self.api = {'auth/me': dict(identity=dict(user=dict(id=ADMIN, username='admin', kind='human'),
                                                 is_superadmin=True)),
                    'pull-requests/' + PR: dict(state='open'), 'runs/' + RUN: dict(state='Reviewing')}
        self.ui = Mock()
        self.human = dict(id=HUMAN, submitted_at='2026-01-01 00:00:00')
        self.ui.approve_pr.return_value = self.human
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute('CREATE TABLE audit_log(event TEXT)')
            db.execute('CREATE TABLE auth_sessions(user_id TEXT)')

    def exercise(self, *events, sessions=(ADMIN,)):
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute('DELETE FROM auth_sessions')
            db.executemany('INSERT INTO auth_sessions VALUES (?)', [(user,) for user in sessions])
            db.execute('DELETE FROM audit_log')
            db.executemany('INSERT INTO audit_log VALUES (?)', [(row,) for row in events])
        self.ui.reset_mock()
        reads = Mock(side_effect=self.api.__getitem__)
        with patch.object(cluster, 'mobile', return_value=nullcontext(self.ui)) as mobile:
            result = cluster.approve_pr(reads, self.path, 3000, 'fixture', [], RUN, [dict(pull_request_id=PR)], PINS)
        mobile.assert_called_once_with(3000, 'fixture', [])
        self.ui.approve_pr.assert_called_once_with(RUN, [dict(pull_request_id=PR)], PINS)
        self.assertEqual(reads.call_args_list, [call(key) for key in self.api])
        self.assertEqual(result, self.human)

    def test_only_matching_pr(self):
        self.exercise(json.dumps(dict(EVENT, pull_request_id=OTHER)), json.dumps(EVENT))

    def test_missing_duplicate_or_wrong_audit(self):
        raw = json.dumps(EVENT)
        for rows in ((), (raw, raw), (raw[:-1] + ',"actor":"' + ADMIN + '"}',)):
            with self.subTest(rows=len(rows)), self.assertRaises((AssertionError, RuntimeError)):
                self.exercise(*rows)
        for field, value in [('actor', OTHER), ('review_id', OTHER), ('pull_request_id', OTHER),
                             ('source_oid', 'd' * 40), ('target_oid', 'e' * 40), ('decision', 'comment'),
                             ('inline', 0), ('edit_revision', False), ('severity', 'info')]:
            with self.subTest(field=field), self.assertRaises(AssertionError):
                self.exercise(json.dumps(dict(EVENT, **{field: value})))

    def test_session_and_pr_state(self):
        for sessions in ((), (OTHER,), (ADMIN, ADMIN)):
            with self.subTest(sessions=len(sessions)), self.assertRaises(AssertionError):
                self.exercise(json.dumps(EVENT), sessions=sessions)
        for path in ('runs/' + RUN, 'pull-requests/' + PR):
            with patch.dict(self.api[path], state='merged'), self.assertRaises(AssertionError):
                self.exercise(json.dumps(EVENT))

    def test_reject_wrong_identity_before_opening_browser(self):
        for field, value in [('is_superadmin', 1), ('user', dict(id=ADMIN, username='admin', kind='bot'))]:
            with patch.dict(self.api['auth/me']['identity'], {field: value}), self.assertRaises(AssertionError):
                self.exercise(json.dumps(EVENT))
            self.ui.approve_pr.assert_not_called()


if __name__ == '__main__':
    unittest.main()
