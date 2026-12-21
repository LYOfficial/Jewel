# SPDX-License-Identifier: GPL-3.0-or-later
"""Reconcile the mobile merge with the isolated controller and source tree."""
from contextlib import closing, nullcontext
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, call, patch

import demo_worker_cluster as cluster


RUN, PR, ADMIN, ATTEMPT, OTHER = (f'12345678-abcd-7123-b000-{i:012x}' for i in range(5))
SOURCE, TARGET, MERGE, TREE = (c * 40 for c in 'abcd')
PINS = dict(source_oid=SOURCE, target_oid=TARGET, expected_revision=0)
REVIEWS = [dict(pull_request_id=PR, id=str(i)) for i in range(3)]
SIGNED = dict(pattern='health.md', username='acme/reviewers', platform=True, approved=True, signed_by='signer')
EVENT = dict(event='pull_request.merged', id=PR, actor=ADMIN, attempt=ATTEMPT, recovered=False, edit_revision=0,
             source_oid=SOURCE, target_oid=TARGET, tree_oid=TREE, merge_oid=MERGE, method='merge',
             path_approvals=[SIGNED], job_id=None)


class Landing(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / 'land db.sqlite'
        self.api = {'auth/me': dict(identity=dict(user=dict(id=ADMIN, username='admin', kind='human'),
                                                 is_superadmin=True)),
                    'pull-requests/' + PR + '/diff': dict(merge_oid=MERGE)}
        self.ui = Mock()
        self.ui.land.return_value = dict(id=PR, state='merged')
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute('CREATE TABLE audit_log(event TEXT)')
            db.execute('CREATE TABLE auth_sessions(user_id TEXT)')
            db.execute('CREATE TABLE merge_intents(pr_id TEXT)')
            db.execute('CREATE TABLE merge_revisions(pr_id,source_oid,target_oid,merge_oid,method)')
            db.execute('INSERT INTO auth_sessions VALUES (?)', (ADMIN,))
            db.execute('INSERT INTO merge_revisions VALUES (?,?,?,?,?)', (PR, SOURCE, TARGET, MERGE, 'merge'))

    def exercise(self, *events):
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute('DELETE FROM audit_log')
            db.executemany('INSERT INTO audit_log VALUES (?)', [(row,) for row in events])
        self.ui.reset_mock()
        reads, git = Mock(side_effect=self.api.__getitem__), Mock(return_value=TREE)
        with patch.object(cluster, 'mobile', return_value=nullcontext(self.ui)) as mobile:
            result = cluster.land_pr(reads, git, self.path, 3000, 'fixture', [], RUN, REVIEWS, PINS)
        mobile.assert_called_once_with(3000, 'fixture', [])
        self.ui.land.assert_called_once_with(RUN, REVIEWS, PINS)
        git.assert_called_once_with('rev-parse', SOURCE + '^{tree}')
        self.assertEqual(reads.call_args_list, [call(key) for key in self.api])
        self.assertEqual(result, self.ui.land.return_value)

    def test_one_matching_merge(self):
        self.exercise(json.dumps(dict(EVENT, id=OTHER)), json.dumps(EVENT))

    def test_missing_duplicate_or_wrong_audit(self):
        raw = json.dumps(EVENT)
        for rows in ((), (raw, raw), (raw[:-1] + ',"actor":"' + ADMIN + '"}',)):
            with self.subTest(rows=len(rows)), self.assertRaises((AssertionError, RuntimeError)):
                self.exercise(*rows)
        for key, value in [('actor', OTHER), ('attempt', 'x'), ('source_oid', TARGET), ('target_oid', SOURCE),
                           ('merge_oid', SOURCE), ('tree_oid', MERGE), ('method', 'rebase'), ('recovered', 0),
                           ('job_id', OTHER), ('edit_revision', False), ('path_approvals', []),
                           ('path_approvals', [dict(SIGNED, signed_by='admin')])]:
            with self.subTest(key=key), self.assertRaises(AssertionError):
                self.exercise(json.dumps(dict(EVENT, **{key: value})))

    def test_mismatched_database(self):
        for statement in ("UPDATE merge_revisions SET method='squash'", 'DELETE FROM auth_sessions',
                          'INSERT INTO merge_intents SELECT pr_id FROM merge_revisions'):
            with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
                db.execute('BEGIN')
                db.execute(statement)
                db.commit()
            with self.subTest(statement=statement), self.assertRaises(AssertionError):
                self.exercise(json.dumps(EVENT))
            with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
                db.execute("UPDATE merge_revisions SET method='merge'")
                db.execute('DELETE FROM auth_sessions')
                db.execute('INSERT INTO auth_sessions VALUES (?)', (ADMIN,))

    def test_wrong_identity_before_browser(self):
        with patch.dict(self.api['auth/me']['identity'], is_superadmin=1), self.assertRaises(AssertionError):
            self.exercise(json.dumps(EVENT))
        self.ui.land.assert_not_called()


if __name__ == '__main__':
    unittest.main()
