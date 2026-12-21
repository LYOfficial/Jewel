# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline SQLite evidence for one mobile PR check, before human approval."""
from contextlib import closing
from hashlib import sha256
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from demo_worker_check_audit import verify_storage
from demo_worker_presubmit import SCRIPT, workflow


ADMIN, RUN, PR, JOB, BATCH, OTHER = (f'12345678-abcd-7123-b000-{i:012x}' for i in range(6))
PATH = '.github/workflows/rework.yml'
AT = '2026-01-01 00:00:00'
SOURCE, BASE = 'a' * 40, 'b' * 40
REVISION = dict(pr_id=PR, source_oid=SOURCE, target_oid=BASE, edit_revision=0)
DEFINITIONS = [dict(path='.github/workflows/ci.yml', matches=False, reason='event_mismatch'),
               dict(path=PATH, matches=True, reason=None, jobs=1, digest=sha256(workflow().encode()).hexdigest())]
EMPTY = dict(REVISION, dispatch='available', discovery_pending=False, workflow_changed=False, workflows=DEFINITIONS, items=[])
COMMANDS = [['__jewel_checkout__', 'agent/' + RUN, '', 'pinned'], ['git', 'checkout', '--detach', SOURCE], ['sh', '-c', SCRIPT]]
QUEUED = dict(id=JOB, run_id=RUN, job_key=BATCH + ':rework', workflow_name=PATH, trust_level='presubmit',
              needs='[]', matrix='{}', env='{}', step_env='[{},{},{}]', required_labels='["linux"]',
              commands=json.dumps(COMMANDS), state='queued', state_version=0, attempts=0, max_attempts=3,
              runner_server_id=None, error=None, timeout_minutes=30, workflow_deadline=1767247200,
              attempt_deadline=None, created_at=AT, started_at=None, finished_at=None)
RECEIPT = dict(REVISION, workflow=PATH, items=[QUEUED])
CHECK = dict(REVISION, path=PATH, batch=BATCH)
REQUEST = dict(event='workflow.requested', trigger='pull_request', actor=ADMIN, run_id=RUN, check=CHECK)
UNUSED = ('check_subscriptions', 'pending_checks', 'pr_watches', 'trusted_jobs', 'merge_check_jobs',
          'dispatched_jobs', 'workflow_dispatches', 'workflow_schedules', 'push_grants', 'merge_pool')


def populate(db):
    # No agent publication, review history, model, secret, or deployment tables are needed.
    db.executescript('''
        CREATE TABLE auth_sessions(user_id,created_at,expires_at);
        CREATE TABLE users(id,username,kind,is_superadmin);
        CREATE TABLE auth_accounts(user_id,must_change_password);
        CREATE TABLE runs(id,created_at);
        CREATE TABLE audit_log(event,created_at);
        CREATE TABLE workflow_checks(job_id,pr_id,source_oid,target_oid,path,instance);
        CREATE TABLE merge_check_subscriptions(run_id,actor,attempt,pr_id,failures,due,outcome);
        CREATE TABLE jobs(id,run_id,job_key,workflow_name,trust_level,needs,matrix,env,step_env,required_labels,
                          commands,state,state_version,attempts,max_attempts,runner_server_id,error,timeout_minutes,
                          workflow_deadline,attempt_deadline,created_at,started_at,finished_at,auto_assign,delegated_by,
                          run_oid,schedule_oid,scheduled_at,push_oid,push_branch);
    ''')
    for table in UNUSED:
        db.execute(f'CREATE TABLE {table}(id)')
    db.execute("INSERT INTO auth_sessions VALUES (?,?,datetime('now','+1 day'))", (ADMIN, AT))
    db.execute("INSERT INTO users VALUES (?,'admin','human',1)", (ADMIN,))
    db.execute('INSERT INTO auth_accounts VALUES (?,0)', (ADMIN,))
    db.execute('INSERT INTO runs VALUES (?,?)', (RUN, AT))
    db.execute('INSERT INTO merge_check_subscriptions VALUES (?,?,NULL,NULL,0,NULL,NULL)', (RUN, ADMIN))
    db.execute('''INSERT INTO jobs VALUES (:id,:run_id,:job_key,:workflow_name,:trust_level,:needs,:matrix,:env,
                  :step_env,:required_labels,:commands,:state,:state_version,:attempts,:max_attempts,:runner_server_id,
                  :error,:timeout_minutes,:workflow_deadline,:attempt_deadline,:created_at,:started_at,:finished_at,
                  1,NULL,NULL,NULL,NULL,NULL,NULL)''', QUEUED)
    db.execute("INSERT INTO workflow_checks VALUES (?,?,?,?,?,'rework')", (JOB, PR, SOURCE, BASE, PATH))
    db.execute('INSERT INTO audit_log VALUES (?,?)', (json.dumps(REQUEST, sort_keys=True), AT))


class CheckAudit(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / 'mobile #1.sqlite'
        self.db = sqlite3.connect(self.path, isolation_level=None)
        self.addCleanup(self.db.close)
        populate(self.db)

    def verify(self, **changes):
        return verify_storage(**(dict(database=self.path, admin=ADMIN, run=RUN, empty=EMPTY, receipt=RECEIPT) | changes))

    def reject(self, sql, *args):
        with self.subTest(sql=sql), closing(sqlite3.connect(':memory:')) as original:
            self.db.backup(original)
            try:
                self.db.execute(sql, args)
                with self.assertRaises(RuntimeError) as error:
                    self.verify()
                self.assertNotIn('private-canary', str(error.exception))
            finally:
                original.backup(self.db)

    def test_read_only_and_missing(self):
        before = self.path.read_bytes()
        self.assertIs(self.verify(), True)
        self.assertEqual(self.path.read_bytes(), before)
        missing = self.path.with_name('private-canary.sqlite')
        with self.assertRaises(RuntimeError) as error:
            self.verify(database=missing)
        self.assertNotIn('private-canary', str(error.exception))
        self.assertFalse(missing.exists())

    def test_one_snapshot_during_commit(self):
        self.db.execute('PRAGMA journal_mode=WAL')
        connect = sqlite3.connect

        def commit(sql):
            if 'FROM workflow_checks' in sql:
                self.db.execute('DELETE FROM workflow_checks')

        def reader(path, **kwargs):
            self.assertEqual(path, self.path.resolve().as_uri() + '?mode=ro')
            self.assertIs(kwargs['uri'], True)
            db = connect(path, **kwargs)
            db.set_trace_callback(commit)
            return db

        with patch.object(sqlite3, 'connect', side_effect=reader) as opened:
            self.assertIs(self.verify(), True)
            opened.assert_called_once()
        with self.assertRaises(RuntimeError):
            self.verify()

    def test_worker_progress_and_unrelated_audits(self):
        for audit in (dict(event='workflow.granted', run_id=RUN), dict(kind='review.completed', run_id=RUN)):
            self.db.execute('INSERT INTO audit_log VALUES (?,?)', (json.dumps(audit), AT))
        self.db.execute("UPDATE jobs SET state='running',state_version=1,attempts=1,runner_server_id=?,started_at=?",
                        (OTHER, AT))
        self.assertIs(self.verify(), True)
        self.db.execute("UPDATE jobs SET state='succeeded',state_version=2,finished_at=?", (AT,))
        self.assertIs(self.verify(), True)

    def test_receipts(self):
        for change in (dict(admin=RUN), dict(admin=OTHER), dict(run=None), dict(empty=[]), dict(receipt=None)):
            with self.assertRaises(RuntimeError):
                self.verify(**change)
        for change in (dict(pr_id=OTHER), dict(source_oid=BASE), dict(target_oid='c' * 40), dict(edit_revision=False),
                       dict(items=[{}]), dict(workflows=[]), dict(discovery_pending=True), dict(workflow_changed=True)):
            with self.assertRaises(RuntimeError):
                self.verify(empty=EMPTY | change)
        for change in (dict(items=[]), dict(items=[None]), dict(items=[QUEUED] * 2), dict(workflow='other'),
                       dict(edit_revision=0.0), dict(target_oid=SOURCE), dict(pr_id=OTHER), dict(extra='private-canary')):
            with self.assertRaises(RuntimeError):
                self.verify(receipt=RECEIPT | change)
        for change in (dict(job_key=OTHER + ':rework'), dict(job_key=JOB + ':rework'), dict(job_key=None),
                       dict(id=OTHER), dict(run_id=OTHER), dict(state='running'), dict(env='private-canary')):
            with self.assertRaises(RuntimeError) as error:
                self.verify(receipt=dict(RECEIPT, items=[QUEUED | change]))
            self.assertNotIn('private-canary', str(error.exception))

    def test_controller_session(self):
        for sql in ("UPDATE auth_sessions SET user_id='unknown'", "UPDATE auth_sessions SET expires_at='2000-01-01'",
                    "UPDATE auth_sessions SET created_at='2026-01-01 00:00:01'", "UPDATE users SET username='other'",
                    "UPDATE users SET kind='agent'", 'UPDATE users SET is_superadmin=0', 'UPDATE users SET is_superadmin=1.0',
                    'UPDATE auth_accounts SET must_change_password=1', 'DELETE FROM runs'):
            self.reject(sql)

    def test_cardinality_and_subscriptions(self):
        for table in ('auth_sessions', 'audit_log', 'workflow_checks', 'jobs', 'merge_check_subscriptions'):
            self.reject(f'DELETE FROM {table}')
            self.reject(f'INSERT INTO {table} SELECT * FROM {table}')
        for table in UNUSED:
            self.reject(f'INSERT INTO {table} VALUES (?)', OTHER)
        for field in ('run_id', 'actor', 'attempt', 'pr_id', 'failures', 'due', 'outcome'):
            self.reject(f'UPDATE merge_check_subscriptions SET {field}=?', OTHER)

    def test_audit_and_batch(self):
        for change in (dict(actor=OTHER), dict(run_id=OTHER), dict(trigger='workflow_dispatch'), dict(extra=1)):
            self.reject('UPDATE audit_log SET event=?', json.dumps(REQUEST | change))
        for change in (dict(pr_id=OTHER), dict(batch=OTHER), dict(source_oid=BASE), dict(target_oid=SOURCE),
                       dict(edit_revision=False), dict(edit_revision=1), dict(path='other'), dict(publication=OTHER),
                       dict(merge=None)):
            self.reject('UPDATE audit_log SET event=?', json.dumps(dict(REQUEST, check=CHECK | change)))
        for event in (dict(REQUEST, run_id=OTHER), dict(REQUEST, trigger='direct'), dict(event='workflow.discovery'),
                      dict(event='pr_watch.scan'), dict(kind='workflow.requested')):
            self.reject('INSERT INTO audit_log VALUES (?,?)', json.dumps(event), AT)
        self.reject("UPDATE audit_log SET created_at='2026-01-01 00:00:01'")

    def test_ambiguous_audit_and_redaction(self):
        for raw in ('{"private-canary":', 'null', json.dumps(REQUEST).encode(),
                    json.dumps(REQUEST).replace('"batch":', '"batch":"private-canary","batch":')):
            self.reject('UPDATE audit_log SET event=?', raw)
        self.reject('INSERT INTO audit_log VALUES (?,?)', '{"event":"workflow.requested","event":"other"}', AT)
        self.reject("UPDATE audit_log SET event=CAST('private-canary'||x'ff' AS TEXT)")

    def test_job_and_association(self):
        for field in ('job_id', 'pr_id', 'source_oid', 'target_oid', 'path', 'instance'):
            self.reject(f'UPDATE workflow_checks SET {field}=?', OTHER)
        for field in ('id', 'run_id', 'workflow_name', 'trust_level', 'created_at', 'commands', 'env', 'needs',
                      'step_env', 'matrix', 'required_labels', 'workflow_deadline', 'timeout_minutes', 'max_attempts',
                      'delegated_by', 'run_oid', 'schedule_oid', 'scheduled_at', 'push_oid', 'push_branch'):
            self.reject(f'UPDATE jobs SET {field}=?', 'private-canary')
        self.reject('UPDATE jobs SET job_key=?', OTHER + ':rework')
        self.reject('UPDATE jobs SET job_key=?', BATCH + ':other')
        self.reject('UPDATE jobs SET auto_assign=0')
        self.reject("UPDATE jobs SET state='failed'")


if __name__ == '__main__':
    unittest.main()
