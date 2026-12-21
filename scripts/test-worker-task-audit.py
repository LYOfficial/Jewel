# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the pre-dispatch worker task audit against disposable SQLite snapshots."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from demo_worker_task_audit import verify_storage


ADMIN, REPO, CODER, REVIEWER, TASK, RUN, OTHER = (f'12345678-abcd-7123-b000-{i:012x}' for i in range(7))
REQUEST = '0123456789abcdef' * 2
# Fixed SHA-256 of the compact [CreateTaskInput, TaskPreview] in Rust field order.
DIGEST = bytes.fromhex('07afaef7a037af00c9d12ed516ac1d9879517b3d3732b9ab3213c81f03e704f7')
AT = '2026-01-01 00:00:01'
RECEIPT = dict(task_id=TASK, id=RUN, state='Created', rework_count=0, state_version=0, updated_at=AT, created_at=AT)
# Deliberately permute HTTP keys to exercise the independent digest reconstruction.
MODELS = [dict(model_id=CODER, role='coder', model='mock-agent', harness='minimal@1', protocol='openai_compatible'),
          dict(model_id=REVIEWER, role='reviewer', model='mock-reviewer', harness='jewel-native@1',
               protocol='openai_compatible')]
CREATED = dict(event='run.created', run_id=RUN, task_id=TASK, actor=ADMIN, sequence=0)
SELECTED = dict(kind='models.selected', run_id=RUN, models=MODELS)


def populate(db):
    db.executescript('''
        CREATE TABLE users(id,username,kind,is_superadmin);
        CREATE TABLE auth_accounts(user_id,must_change_password);
        CREATE TABLE auth_sessions(user_id,created_at,expires_at);
        CREATE TABLE repositories(id,owner,name,visibility,default_branch);
        CREATE TABLE tasks(id,repository_id,title,description,mode,merge_policy,max_rework,created_at);
        CREATE TABLE runs(id,task_id,state,rework_count,created_at,updated_at,state_version);
        CREATE TABLE task_requests(actor,request_id,digest BLOB,run_id);
        CREATE TABLE run_creators(run_id,user_id);
        CREATE TABLE run_models(run_id,role,model_id,model,protocol,harness);
        CREATE TABLE run_events(run_id,sequence,state,message,created_at);
        CREATE TABLE audit_log(id INTEGER PRIMARY KEY,event TEXT,created_at TEXT);
        CREATE TABLE agent_dispatch(run_id);
        CREATE TABLE jobs(run_id);
        CREATE TABLE run_children(run_id);
    ''')
    db.execute("INSERT INTO users VALUES (?,'admin','human',1)", (ADMIN,))
    db.execute('INSERT INTO auth_accounts VALUES (?,0)', (ADMIN,))
    db.execute("INSERT INTO auth_sessions VALUES (?,'2026-01-01 00:00:00',datetime('now','+1 day'))", (ADMIN,))
    db.execute("INSERT INTO repositories VALUES (?,'acme','e2e-api','private','main')", (REPO,))
    db.execute("""INSERT INTO tasks VALUES (?,?,'Document health response',
                  'Document the health endpoint and response format','single','agent_plus_human',1,?)""", (TASK, REPO, AT))
    db.execute("INSERT INTO runs VALUES (?,?,'Created',0,?,?,0)", (RUN, TASK, AT, AT))
    db.execute('INSERT INTO task_requests VALUES (?,?,?,?)', (ADMIN, REQUEST, DIGEST, RUN))
    db.execute('INSERT INTO run_creators VALUES (?,?)', (RUN, ADMIN))
    db.executemany('INSERT INTO run_models VALUES (:run,:role,:model_id,:model,:protocol,:harness)',
                   [dict(item, run=RUN) for item in reversed(MODELS)])
    db.execute("INSERT INTO run_events VALUES (?,0,'Created','run created',?)", (RUN, AT))
    db.execute("INSERT INTO run_events VALUES (?,1,'Created',?,'2026-01-01 00:00:02')", (RUN, json.dumps(SELECTED)))
    db.executemany('INSERT INTO audit_log(event,created_at) VALUES (?,?)', [
        (json.dumps(dict(event='repository.models', repository_id=REPO)), AT),
        (json.dumps(CREATED), AT), (json.dumps(SELECTED), '2026-01-01 00:00:02')])


class TaskAudit(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / 'task #1.sqlite'
        self.fixture = sqlite3.connect(':memory:', isolation_level=None)
        self.addCleanup(self.fixture.close)
        populate(self.fixture)
        self.restore()

    def restore(self, statement=None, *args):
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            self.fixture.backup(db)
            if statement:
                db.execute(statement, args)

    def verify(self, **changes):
        args = dict(database=self.path, admin=ADMIN, repository=REPO, models=MODELS, receipt=RECEIPT, request_id=REQUEST)
        return verify_storage(**(args | changes))

    def test_original_receipt_read_only(self):
        before = self.path.read_bytes()
        self.assertIs(self.verify(), True)
        self.assertEqual(before, self.path.read_bytes())
        missing = self.path.with_name('missing.sqlite')
        with self.assertRaises(RuntimeError):
            self.verify(database=missing)
        self.assertFalse(missing.exists())

    def test_one_snapshot_with_concurrent_commit(self):
        connect = sqlite3.connect
        with closing(connect(self.path, isolation_level=None)) as writer:
            writer.execute('PRAGMA journal_mode=WAL')

            def reader(*args, **kwargs):
                self.assertEqual(args[0], self.path.resolve().as_uri() + '?mode=ro')
                self.assertIs(kwargs.get('uri'), True)
                db = connect(*args, **kwargs)

                def commit_during_read(statement):
                    if 'FROM runs' in statement:
                        writer.execute('INSERT INTO jobs VALUES (?)', (RUN,))

                db.set_trace_callback(commit_during_read)
                return db

            with patch.object(sqlite3, 'connect', side_effect=reader):
                self.assertIs(self.verify(), True)
            self.assertEqual(writer.execute('SELECT count(*) FROM jobs').fetchone(), (1,))
            with self.assertRaises(RuntimeError):
                self.verify()

    def test_inputs(self):
        for change in (dict(admin=OTHER), dict(repository=OTHER), dict(request_id=REQUEST.upper()),
                       dict(request_id=REQUEST[:-1]), dict(request_id='a' * 32), dict(models=MODELS[::-1]),
                       dict(models=[MODELS[0], dict(MODELS[1], model_id=CODER)]),
                       dict(models=[dict(MODELS[0], harness='other'), MODELS[1]])):
            with self.subTest(key=next(iter(change))), self.assertRaises(RuntimeError):
                self.verify(**change)
        for key, value in [('can_control', True), ('state', 'Queued'), ('task_id', OTHER), ('id', TASK),
                           ('state_version', False), ('rework_count', 0.0), ('updated_at', 'bad')]:
            with self.subTest(key=key), self.assertRaises(RuntimeError):
                self.verify(receipt=dict(RECEIPT, **{key: value}))

    def test_missing_or_extra_records(self):
        for table in ('auth_sessions', 'tasks', 'runs', 'task_requests', 'run_creators', 'run_events', 'run_models'):
            for statement in (f'DELETE FROM {table}', f'INSERT INTO {table} SELECT * FROM {table}'):
                self.restore(statement)
                with self.subTest(statement=statement), self.assertRaises(RuntimeError):
                    self.verify()
        for table in ('jobs', 'agent_dispatch', 'run_children'):
            self.restore(f'INSERT INTO {table} VALUES (?)', RUN)
            with self.subTest(table=table), self.assertRaises(RuntimeError):
                self.verify()

    def test_changed_storage(self):
        for statement in (
            "UPDATE users SET kind='agent'", 'UPDATE users SET is_superadmin=0', 'UPDATE auth_accounts SET must_change_password=1',
            "UPDATE auth_sessions SET user_id='other'", "UPDATE auth_sessions SET expires_at='2000-01-01 00:00:00'",
            "UPDATE repositories SET visibility='public'", "UPDATE repositories SET default_branch='other'",
            "UPDATE tasks SET repository_id='other'", "UPDATE tasks SET description='different'", 'UPDATE tasks SET max_rework=2',
            "UPDATE tasks SET merge_policy='auto'", "UPDATE tasks SET mode='group'", "UPDATE tasks SET created_at='invalid'",
            "UPDATE runs SET state='Queued'", 'UPDATE runs SET state_version=1', 'UPDATE runs SET rework_count=1',
            "UPDATE runs SET updated_at='2026-01-01 00:00:02'", "UPDATE runs SET task_id='other'",
            "UPDATE task_requests SET actor='other'", "UPDATE task_requests SET run_id='other'",
            'UPDATE task_requests SET digest=zeroblob(32)', 'UPDATE task_requests SET digest=hex(digest)',
            "UPDATE run_creators SET user_id='other'", "UPDATE run_models SET model_id='other'",
            "UPDATE run_events SET message='queued' WHERE sequence=0", 'UPDATE run_events SET sequence=3 WHERE sequence=1',
            "UPDATE run_events SET created_at='2026-01-01 00:00:00'", 'DELETE FROM audit_log WHERE id=2',
            'DELETE FROM audit_log WHERE id=3', 'UPDATE audit_log SET id=4 WHERE id=2',
            'INSERT INTO audit_log(event,created_at) SELECT event,created_at FROM audit_log WHERE id=2',
        ):
            self.restore(statement)
            with self.subTest(statement=statement), self.assertRaises(RuntimeError):
                self.verify()

    def test_ambiguous_or_mismatched_json(self):
        for raw in (json.dumps(dict(CREATED, sequence=False)), json.dumps(dict(CREATED, actor=OTHER)),
                    json.dumps(dict(CREATED, task_id=OTHER)), json.dumps(CREATED)[:-1] + ',"sequence":0}',
                    '{"actor":"private-canary"', json.dumps(dict(CREATED, extra='private-canary'))):
            self.restore('UPDATE audit_log SET event=? WHERE id=2', raw)
            with self.assertRaises(RuntimeError) as error:
                self.verify()
            self.assertNotIn('private-canary', str(error.exception))
        for statement in ('UPDATE audit_log SET event=? WHERE id=3', 'UPDATE run_events SET message=? WHERE sequence=1'):
            for raw in (json.dumps(dict(SELECTED, models=MODELS[::-1])), json.dumps(dict(SELECTED, run_id=OTHER)),
                        json.dumps(SELECTED).replace('"role": "coder"', '"role":"coder","role":"coder"')):
                self.restore(statement, raw)
                with self.subTest(statement=statement), self.assertRaises(RuntimeError):
                    self.verify()

    def test_foreign_or_later_audit(self):
        for event in (dict(CREATED, run_id=OTHER), dict(SELECTED, run_id=OTHER),
                      dict(event='run.transition', run_id=RUN, sequence=2, to='Queued')):
            self.restore('INSERT INTO audit_log(event,created_at) VALUES (?,?)', json.dumps(event), AT)
            with self.assertRaises(RuntimeError):
                self.verify()


if __name__ == '__main__':
    unittest.main()
