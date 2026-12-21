# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline reconciliation immediately after binding, before the first workflow value."""
import json
from pathlib import Path
import runpy
import sqlite3
import unittest
from unittest.mock import patch

from demo_worker_bind_audit import verify_storage
from demo_worker_release import _binding


fixture = runpy.run_path(str(Path(__file__).with_name('test-worker-dispatch-audit.py')))
ADMIN, RUN, SERVER, OTHER, AT = (fixture[k] for k in ('ADMIN', 'RUN', 'DEPLOY', 'OTHER', 'AT'))
BOUND = _binding(RUN, fixture['BASE'], SERVER)
AUDIT = fixture['AUDITS'][3]
DATABASE = Path(__file__).with_name('binding #1.sqlite')
MEMORY = 'file:/worker-bind?vfs=memdb'


def populate(db):
    # Rewind the dispatch fixture to just after release.bound, before prepare_grant.
    fixture['populate'](db)
    db.executescript('''
        DELETE FROM audit_log WHERE id>4;
        DELETE FROM run_events WHERE sequence>1;
        DELETE FROM workflow_values;
        DELETE FROM workflow_grants;
        DELETE FROM workflow_bindings;
        DELETE FROM merge_check_subscriptions;
        DELETE FROM agent_dispatch;
        ALTER TABLE runs ADD COLUMN state_version DEFAULT 0;
        ALTER TABLE runs ADD COLUMN rework_count DEFAULT 0;
        ALTER TABLE runs ADD COLUMN updated_at;
        UPDATE runs SET state='Created',updated_at=created_at;
        ALTER TABLE servers ADD COLUMN name;
        ALTER TABLE servers ADD COLUMN region;
        ALTER TABLE servers ADD COLUMN status;
        ALTER TABLE servers ADD COLUMN host_key_confirmed;
        UPDATE servers SET name='deploy-b',region='west',status='ready',host_key_confirmed=1 WHERE role='deploy';
        ALTER TABLE run_releases ADD COLUMN proxy_required DEFAULT 0;
        ALTER TABLE run_releases ADD COLUMN port_block;
        CREATE TABLE deployments(run_id);
        CREATE TABLE merge_intents(run_id);
        CREATE TABLE publication_intents(run_id);
        CREATE TABLE workflow_checks(job_id);
        CREATE TABLE dispatched_jobs(job_id);
        CREATE TABLE merge_check_jobs(job_id);
        CREATE TABLE pending_pushes(grant_id);
    ''')
    db.execute('INSERT INTO audit_log(event,created_at) VALUES (?,?)', (json.dumps(dict(event='server.probed')), AT))


class BindingAudit(unittest.TestCase):
    def setUp(self):
        self.connect = sqlite3.connect
        self.db = self.connect(MEMORY, uri=True, isolation_level=None, timeout=0)
        self.addCleanup(self.db.close)
        self.clean = self.connect(':memory:', isolation_level=None)
        self.addCleanup(self.clean.close)
        populate(self.clean)
        self.clean.backup(self.db)
        self.statements = []

        def reader(path, **kwargs):
            self.assertEqual(path, DATABASE.resolve().as_uri() + '?mode=ro')
            self.assertIs(kwargs.get('uri'), True)
            db = self.connect(MEMORY + '&mode=ro', **kwargs)
            db.set_trace_callback(self.statements.append)
            return db

        mock = patch.object(sqlite3, 'connect', side_effect=reader)
        self.reader = mock.start()
        self.addCleanup(mock.stop)

    def verify(self, **changes):
        return verify_storage(**(dict(database=DATABASE, admin=ADMIN, run=RUN, bound=BOUND) | changes))

    def reject(self, statement, *args):
        with self.subTest(statement=statement, args=args):
            self.clean.backup(self.db)
            self.db.execute(statement, args)
            with self.assertRaises(RuntimeError) as error:
                self.verify()
            self.assertNotIn('private-canary', str(error.exception))
            self.assertTrue(error.exception.__suppress_context__)

    def test_one_read_only_snapshot(self):
        self.assertIs(self.verify(), True)
        self.reader.assert_called_once()
        self.assertEqual(self.statements[0], 'BEGIN')
        self.assertTrue(all(s.startswith('SELECT ') for s in self.statements[1:]))
        self.assertNotRegex(' '.join(self.statements).lower(), r'token_hash|password_hash|ciphertext|wrapped_key')

    def test_snapshot_blocks_concurrent_commit(self):
        # Unlike WAL, the in-memory VFS blocks commits until the reader releases its snapshot.
        blocked = []
        connect = self.reader.side_effect

        def trace(statement):
            if 'FROM audit_log' in statement:
                try:
                    self.db.execute('INSERT INTO jobs DEFAULT VALUES')
                except sqlite3.OperationalError as error:
                    blocked.append(str(error))

        def reader(*args, **kwargs):
            db = connect(*args, **kwargs)
            db.set_trace_callback(trace)
            return db

        self.reader.side_effect = reader
        self.assertIs(self.verify(), True)
        self.assertEqual(blocked, ['database is locked'])
        self.reader.side_effect = connect
        self.db.execute('INSERT INTO jobs DEFAULT VALUES')
        with self.assertRaises(RuntimeError):
            self.verify()

    def test_missing_database(self):
        with patch.object(sqlite3, 'connect', self.connect), self.assertRaises(RuntimeError):
            self.verify(database=Path(__file__) / 'missing.sqlite')

    def test_receipt(self):
        for change in (dict(admin=OTHER), dict(admin=RUN), dict(run=SERVER), dict(run=None), dict(bound=[]),
                       dict(bound=None), dict(bound={}), dict(admin=ADMIN.upper())):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                self.verify(**change)
        for change in (dict(run_id=OTHER), dict(server_id=OTHER), dict(config_digest='a' * 64), dict(phase='queued'),
                       dict(transport='git-build'), dict(require_approval=1), dict(require_approval=False),
                       dict(deployment_id=OTHER), dict(follow_up_task_id=OTHER), dict(extra='private-canary')):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                self.verify(bound=BOUND | change)

    def test_origin(self):
        for table in ('auth_sessions', 'run_releases', 'runs', 'tasks', 'run_creators', 'task_requests', 'run_models',
                      'run_events'):
            self.reject(f'DELETE FROM {table}')
            self.reject(f'INSERT INTO {table} SELECT * FROM {table}')
        for statement in ("UPDATE users SET username='other'", "UPDATE users SET kind='agent'",
                          'UPDATE users SET is_superadmin=0', 'UPDATE auth_accounts SET must_change_password=1',
                          "UPDATE auth_sessions SET expires_at='2000-01-01 00:00:00'",
                          "UPDATE auth_sessions SET created_at='2026-01-01 00:00:02'", "UPDATE runs SET state='Queued'",
                          'UPDATE runs SET state_version=0.0', 'UPDATE runs SET rework_count=1',
                          "UPDATE runs SET updated_at='2026-01-01 00:00:02'", "UPDATE run_creators SET user_id='other'",
                          "UPDATE task_requests SET actor='other'", "UPDATE run_models SET model='other'",
                          "UPDATE run_events SET state='Queued' WHERE sequence=1", 'UPDATE run_events SET sequence=1.0',
                          "UPDATE run_events SET message='private-canary' WHERE sequence=1"):
            self.reject(statement)

    def test_target_and_release(self):
        for field in ('name', 'region', 'role', 'status', 'host_key_confirmed'):
            self.reject(f'UPDATE servers SET {field}=? WHERE id=?', 'other', SERVER)
        self.reject('DELETE FROM servers WHERE id=?', SERVER)
        for field in ('run_id', 'server_id', 'config_digest', 'transport', 'phase', 'delegated_by', 'deployment_id',
                      'follow_up_task_id'):
            self.reject(f'UPDATE run_releases SET {field}=?', OTHER)
        for value in (0, 1.0, '1', None):
            self.reject('UPDATE run_releases SET require_approval=?', value)
        self.reject('UPDATE run_releases SET proxy_required=1')
        self.reject('UPDATE run_releases SET port_block=0')

    def test_no_other_work(self):
        for table in ('deployments', 'agent_dispatch', 'workflow_values', 'workflow_grants', 'workflow_bindings',
                      'workflow_schedules', 'workflow_dispatches', 'push_grants', 'pending_pushes', 'jobs', 'trusted_jobs',
                      'release_git_grants', 'check_subscriptions', 'pending_checks', 'merge_check_subscriptions',
                      'merge_pool', 'run_children', 'merge_intents', 'publication_intents', 'workflow_checks',
                      'dispatched_jobs', 'merge_check_jobs'):
            self.reject(f'INSERT INTO {table} DEFAULT VALUES')

    def test_audit(self):
        for i in (2, 3, 4):
            self.reject('DELETE FROM audit_log WHERE id=?', i)
            self.reject('INSERT INTO audit_log(event,created_at) SELECT event,created_at FROM audit_log WHERE id=?', i)
        self.reject('UPDATE audit_log SET id=6 WHERE id=3')
        self.reject("UPDATE audit_log SET created_at='2026-01-01 00:00:00' WHERE id=4")
        for change in (dict(actor=OTHER), dict(run_id=OTHER), dict(server_id=OTHER), dict(config_digest='a' * 64),
                       dict(require_approval=1), dict(require_approval=False), dict(transport='git-build'),
                       dict(event='release.approved'), dict(extra='private-canary')):
            self.reject('UPDATE audit_log SET event=? WHERE id=4', json.dumps(AUDIT | change))
        for raw in (json.dumps(AUDIT).replace('"actor":', '"actor":"private-canary","actor":'),
                    '{"private-canary":', json.dumps(AUDIT).encode(), 'null', '[]'):
            self.reject('UPDATE audit_log SET event=? WHERE id=4', raw)
        self.reject("UPDATE audit_log SET event=CAST(x'707269766174652d63616e617279ff' AS TEXT) WHERE id=4")
        for event in (dict(event='server.probed', kind='release.bound'), dict(event='workflow_value.saved'),
                      dict(event='workflow.granted'), dict(kind='agent.queued'), dict(event='run.transition'),
                      dict(event='release.bound'), dict(event='other', run_id=OTHER)):
            self.reject('INSERT INTO audit_log(event,created_at) VALUES (?,?)', json.dumps(event), AT)


if __name__ == '__main__':
    unittest.main()
