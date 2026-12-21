# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline dispatch reconciliation against fresh, disposable SQLite snapshots."""
from contextlib import closing
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from demo_worker_dispatch_audit import verify_storage
from demo_worker_release import DIGEST


ADMIN, REPO, TASK, RUN, CODER, REVIEWER, DEPLOY, WORKER, SECRET_ID, OTHER = (
    f'12345678-abcd-7123-b000-{i:012x}' for i in range(10))
AT = '2026-01-01 00:00:01'
BASE = '0123456789abcdef' * 2 + '01234567'
PATH = '.github/workflows/ci.yml'
VALUE = dict(scope='repository:' + REPO, kind='secret', name='REPORT_KEY', revision=SECRET_ID)
BINDING = dict(**VALUE, env='REPORT_KEY', job='report')
APPROVAL = dict(path=PATH, bindings=[BINDING], revision=BASE, branch='main')
MODELS = [dict(role='coder', model_id=CODER, model='mock-agent', protocol='openai_compatible', harness='minimal@1'),
          dict(role='reviewer', model_id=REVIEWER, model='mock-reviewer', protocol='openai_compatible', harness='jewel-native@1')]
SELECTED = dict(kind='models.selected', run_id=RUN, models=MODELS)
QUEUED = dict(kind='agent.queued', actor=ADMIN, post_merge_checks=True, auto_checks=False, run_checks=False, run_oid=None)
GRANTED = dict(event='workflow.granted', actor=ADMIN, run_id=RUN, approval=APPROVAL)
TRANSITION = {'event': 'run.transition', 'actor': ADMIN, 'run_id': RUN, 'sequence': 2, 'from': 'Created', 'to': 'Queued'}
AUDITS = [dict(event='repository.models', repository_id=REPO),
          dict(event='run.created', actor=ADMIN, run_id=RUN, task_id=TASK, sequence=0), SELECTED,
          dict(event='release.bound', actor=ADMIN, run_id=RUN, server_id=DEPLOY, config_digest=DIGEST,
               require_approval=True, transport='relay'),
          dict(event='workflow_value.saved', actor=ADMIN, entry=dict(VALUE, updated_at=AT), previous=None),
          GRANTED, TRANSITION]


def populate(db):
    db.executescript('''
        CREATE TABLE auth_sessions(user_id,created_at,expires_at);
        CREATE TABLE users(id,username,kind,is_superadmin);
        CREATE TABLE auth_accounts(user_id,must_change_password);
        CREATE TABLE runs(id,task_id,created_at,state);
        CREATE TABLE tasks(id,repository_id,mode,merge_policy,max_rework);
        CREATE TABLE repositories(id,owner,name,default_branch,visibility);
        CREATE TABLE run_creators(run_id,user_id);
        CREATE TABLE task_requests(run_id,actor);
        CREATE TABLE run_models(run_id,role,model_id,model,protocol,harness);
        CREATE TABLE servers(id,role);
        CREATE TABLE run_releases(run_id,server_id,config_digest,transport,phase,require_approval,delegated_by,
                                  deployment_id,follow_up_task_id);
        CREATE TABLE workflow_values(scope,kind,name,revision,updated_at);
        CREATE TABLE workflow_grants(run_id,actor,repository_id,branch,revision,path,revoked);
        CREATE TABLE workflow_bindings(run_id,job,env,scope,kind,name,revision);
        CREATE TABLE merge_check_subscriptions(run_id,actor,attempt,pr_id,failures,due,outcome);
        CREATE TABLE agent_dispatch(run_id,delegated_by,worker,phase);
        CREATE TABLE check_subscriptions(run_id);
        CREATE TABLE pending_checks(run_id);
        CREATE TABLE workflow_dispatches(run_id);
        CREATE TABLE workflow_schedules(run_id);
        CREATE TABLE push_grants(run_id);
        CREATE TABLE merge_pool(run_id);
        CREATE TABLE jobs(run_id,run_oid);
        CREATE TABLE trusted_jobs(run_id);
        CREATE TABLE release_git_grants(run_id);
        CREATE TABLE run_children(run_id);
        CREATE TABLE run_events(run_id,sequence,state,message,created_at);
        CREATE TABLE audit_log(id INTEGER PRIMARY KEY,event,created_at);
    ''')
    db.execute("INSERT INTO auth_sessions VALUES (?,?,datetime('now','+1 day'))", (ADMIN, AT))
    db.execute("INSERT INTO users VALUES (?,'admin','human',1)", (ADMIN,))
    db.execute('INSERT INTO auth_accounts VALUES (?,0)', (ADMIN,))
    db.execute("INSERT INTO runs VALUES (?,?,?,'Queued')", (RUN, TASK, AT))
    db.execute("INSERT INTO tasks VALUES (?,?,'single','agent_plus_human',1)", (TASK, REPO))
    db.execute("INSERT INTO repositories VALUES (?,'acme','e2e-api','main','private')", (REPO,))
    db.execute('INSERT INTO run_creators VALUES (?,?)', (RUN, ADMIN))
    db.execute('INSERT INTO task_requests VALUES (?,?)', (RUN, ADMIN))
    db.executemany('INSERT INTO run_models VALUES (:run,:role,:model_id,:model,:protocol,:harness)',
                   [dict(item, run=RUN) for item in reversed(MODELS)])
    db.executemany('INSERT INTO servers VALUES (?,?)', [(DEPLOY, 'deploy'), (WORKER, 'worker'), (OTHER, 'trusted')])
    db.execute("INSERT INTO run_releases VALUES (?,?,?,'relay','bound',1,NULL,NULL,NULL)", (RUN, DEPLOY, DIGEST))
    db.execute('INSERT INTO workflow_values VALUES (:scope,:kind,:name,:revision,:at)', dict(VALUE, at=AT))
    db.execute("INSERT INTO workflow_grants VALUES (?,?,?,'main',?,?,NULL)", (RUN, ADMIN, REPO, BASE, PATH))
    db.execute('INSERT INTO workflow_bindings VALUES (:run,:job,:env,:scope,:kind,:name,:revision)', dict(BINDING, run=RUN))
    db.execute('INSERT INTO merge_check_subscriptions VALUES (?,?,NULL,NULL,0,NULL,NULL)', (RUN, ADMIN))
    db.execute("INSERT INTO agent_dispatch VALUES (?,NULL,NULL,'queued')", (RUN,))
    db.execute("INSERT INTO run_events VALUES (?,0,'Created','run created',?)", (RUN, AT))
    db.execute("INSERT INTO run_events VALUES (?,1,'Created',?,?)", (RUN, json.dumps(SELECTED), AT))
    db.execute("INSERT INTO run_events VALUES (?,2,'Queued',?,?)", (RUN, json.dumps(QUEUED), AT))
    db.executemany('INSERT INTO audit_log(event,created_at) VALUES (?,?)', [(json.dumps(e, sort_keys=True), AT) for e in AUDITS])


class DispatchAudit(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / 'dispatch #1.sqlite'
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
        return verify_storage(**(dict(database=self.path, admin=ADMIN, run=RUN, approval=APPROVAL) | changes))

    def reject(self, statement, *args):
        self.restore(statement, *args)
        with self.subTest(statement=statement), self.assertRaises(RuntimeError) as error:
            self.verify()
        self.assertNotIn('private-canary', str(error.exception))

    def test_read_only_and_missing_file(self):
        before = self.path.read_bytes()
        self.assertIs(self.verify(), True)
        self.assertEqual(before, self.path.read_bytes())
        missing = self.path.with_name('missing.sqlite')
        with self.assertRaises(RuntimeError):
            self.verify(database=missing)
        self.assertFalse(missing.exists())

    def test_one_snapshot(self):
        connect = sqlite3.connect
        with closing(connect(self.path, isolation_level=None)) as writer:
            writer.execute('PRAGMA journal_mode=WAL')

            def reader(*args, **kwargs):
                self.assertEqual(args[0], self.path.resolve().as_uri() + '?mode=ro')
                self.assertIs(kwargs.get('uri'), True)
                db = connect(*args, **kwargs)

                def commit(statement):
                    if 'FROM workflow_grants' in statement:
                        writer.execute("UPDATE workflow_grants SET revoked='rotation'")

                db.set_trace_callback(commit)
                return db

            with patch.object(sqlite3, 'connect', side_effect=reader):
                self.assertIs(self.verify(), True)
            with self.assertRaises(RuntimeError):
                self.verify()

    def test_scheduler_can_advance_and_dispatch_can_disappear(self):
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute("UPDATE agent_dispatch SET worker=?,phase='running'", (WORKER,))
            previous = 'Queued'
            for i, (state, message) in enumerate([
                ('Planning', 'preparing worker checkout'), ('Working', json.dumps(dict(kind='agent.assigned', worker=WORKER))),
                ('PrCreated', '{"kind":"agent.published"}'), ('Reviewing', 'awaiting review'),
                ('Rework', '{"kind":"review.action"}'), ('Working', json.dumps(dict(kind='agent.assigned', worker=WORKER))),
                ('PrCreated', '{"kind":"agent.published"}'), ('Reviewing', 'awaiting review'),
            ], 3):
                db.execute('UPDATE runs SET state=?', (state,))
                db.execute('INSERT INTO run_events VALUES (?,?,?,?,?)', (RUN, i, state, message, AT))
                transition = dict(TRANSITION, sequence=i, actor='system', to=state, **{'from': previous})
                db.execute('INSERT INTO audit_log(event,created_at) VALUES (?,?)', (json.dumps(transition), AT))
                previous = state
                if state == 'Reviewing':
                    db.execute('INSERT INTO audit_log(event,created_at) VALUES (?,?)',
                               (json.dumps(dict(kind='review.completed', run_id=RUN)), AT))
                if state == 'Rework':
                    db.execute('DELETE FROM agent_dispatch')
                self.assertIs(self.verify(), True)

    def test_inputs(self):
        for changes in (dict(admin=OTHER), dict(run=OTHER), dict(admin=RUN), dict(run=None), dict(approval=[])):
            with self.assertRaises(RuntimeError):
                self.verify(**changes)
        for changes in (dict(branch='dev'), dict(path='elsewhere'), dict(revision=BASE.upper()), dict(revision=BASE[1:]),
                        dict(revision=True), dict(bindings=[]), dict(bindings=[BINDING] * 2), dict(bindings=(BINDING,)),
                        dict(bindings=[False]), dict(extra=1)):
            with self.assertRaises(RuntimeError):
                self.verify(approval=APPROVAL | changes)
        for changes in (dict(job='linux'), dict(scope='instance'), dict(scope='repository:' + REPO.upper()),
                        dict(kind='variable'), dict(env='OTHER'), dict(name='OTHER'), dict(revision=SECRET_ID.upper()),
                        dict(revision=RUN), dict(revision=1), dict(value='private-canary')):
            with self.assertRaises(RuntimeError):
                self.verify(approval=dict(APPROVAL, bindings=[BINDING | changes]))

    def test_cardinality(self):
        for table in ('auth_sessions', 'runs', 'run_creators', 'task_requests', 'tasks', 'run_models', 'run_releases',
                      'workflow_values', 'workflow_grants', 'workflow_bindings', 'merge_check_subscriptions', 'run_events'):
            self.reject(f'DELETE FROM {table}')
            self.reject(f'INSERT INTO {table} SELECT * FROM {table}')
        for table in ('check_subscriptions', 'pending_checks', 'jobs', 'trusted_jobs', 'release_git_grants', 'run_children',
                      'workflow_dispatches', 'workflow_schedules', 'push_grants', 'merge_pool'):
            self.reject(f'INSERT INTO {table}(run_id) VALUES (?)', RUN)
        self.reject('INSERT INTO jobs VALUES (?,?)', RUN, BASE)
        self.reject('INSERT INTO agent_dispatch SELECT * FROM agent_dispatch')
        self.reject('INSERT INTO workflow_grants SELECT ?,actor,repository_id,branch,revision,path,NULL FROM workflow_grants', OTHER)

    def test_wrong_identity_or_role(self):
        for statement in (
            "UPDATE users SET kind='agent'", "UPDATE users SET username='member'", 'UPDATE users SET is_superadmin=0',
            'UPDATE users SET is_superadmin=1.0', 'UPDATE auth_accounts SET must_change_password=1',
            "UPDATE auth_sessions SET expires_at='2000-01-01 00:00:00'", "UPDATE auth_sessions SET user_id='unknown'",
            "UPDATE auth_sessions SET created_at='2026-01-01 00:00:02'", "UPDATE task_requests SET actor='other'",
            "UPDATE run_creators SET user_id='other'", "UPDATE tasks SET repository_id='other'",
            "UPDATE tasks SET merge_policy='auto'", "UPDATE repositories SET visibility='public'",
            "UPDATE repositories SET default_branch='other'", "UPDATE run_models SET role='tester' WHERE role='coder'",
            "UPDATE run_releases SET transport='git-build'", 'UPDATE run_releases SET require_approval=0',
            "UPDATE run_releases SET config_digest='other'", "UPDATE servers SET role='worker' WHERE role='deploy'",
            "UPDATE agent_dispatch SET delegated_by='other'", "UPDATE agent_dispatch SET run_id='other'",
        ):
            self.reject(statement)
        self.reject('UPDATE agent_dispatch SET worker=?', OTHER)
        self.reject("INSERT INTO run_events VALUES (?,3,'Working',?,?)", RUN,
                    json.dumps(dict(kind='agent.assigned', worker=OTHER)), AT)

    def test_wrong_or_spent_grant(self):
        for table, fields in [('workflow_grants', 'run_id actor repository_id branch revision path revoked'),
                              ('workflow_bindings', 'run_id job env kind name scope revision'),
                              ('workflow_values', 'kind name scope revision'),
                              ('merge_check_subscriptions', 'run_id actor attempt pr_id failures due outcome')]:
            for field in fields.split():
                self.reject(f'UPDATE {table} SET {field}=?', OTHER)
        self.reject('UPDATE merge_check_subscriptions SET failures=0.0')

    def test_queue_event(self):
        for change in (dict(actor=OTHER), dict(post_merge_checks=1), dict(post_merge_checks=False), dict(auto_checks=True),
                       dict(auto_checks=0), dict(run_checks=0.0), dict(run_checks=True), dict(run_oid=BASE),
                       dict(kind='agent.assigned'), dict(extra='private-canary')):
            self.reject('UPDATE run_events SET message=? WHERE sequence=2', json.dumps(QUEUED | change))
        for raw in (json.dumps(QUEUED)[:-1] + ',"actor":"private-canary"}', '{"private-canary":', json.dumps(QUEUED).encode()):
            self.reject('UPDATE run_events SET message=? WHERE sequence=2', raw)
        self.reject("UPDATE run_events SET state='Working' WHERE sequence=2")
        self.reject('UPDATE run_events SET sequence=2.0 WHERE sequence=2')
        self.reject("UPDATE run_events SET created_at='2026-01-01 00:00:02' WHERE sequence=2")
        self.reject("INSERT INTO run_events VALUES (?,3,'Working',?,?)", RUN, '  ' + json.dumps(QUEUED), AT)

    def test_audit(self):
        for i in range(2, 8):
            self.reject('DELETE FROM audit_log WHERE id=?', i)
            self.reject('INSERT INTO audit_log(event,created_at) SELECT event,created_at FROM audit_log WHERE id=?', i)
        self.reject('UPDATE audit_log SET id=8 WHERE id=6')
        self.reject("UPDATE audit_log SET created_at='2026-01-01 00:00:02' WHERE id=6")
        for event in (dict(TRANSITION, actor='system'), dict(TRANSITION, sequence=2.0), dict(TRANSITION, to='Working'),
                      dict(TRANSITION, **{'from': 'Rework'})):
            self.reject('UPDATE audit_log SET event=? WHERE id=7', json.dumps(event))
        for raw in (json.dumps(dict(GRANTED, actor=OTHER)), json.dumps(dict(GRANTED, run_id=OTHER)),
                    json.dumps(dict(GRANTED, approval=dict(APPROVAL, revision='f' * 40))),
                    json.dumps(GRANTED).replace('"job":', '"job":"private-canary","job":'),
                    '{"private-canary":', json.dumps(GRANTED).encode()):
            self.reject('UPDATE audit_log SET event=? WHERE id=6', raw)
        for event in (dict(GRANTED, run_id=OTHER), dict(event='workflow.revoked', run_id=RUN),
                      dict(event='workflow.requested', trigger='jewel.run', run_id=RUN), QUEUED):
            self.reject('INSERT INTO audit_log(event,created_at) VALUES (?,?)', json.dumps(event), AT)

    def test_dispatch_audit_pair_is_atomic(self):
        with closing(sqlite3.connect(self.path, isolation_level=None)) as db:
            db.execute('UPDATE audit_log SET id=8 WHERE id=7')
            db.execute('INSERT INTO audit_log VALUES (7,?,?)', (json.dumps(dict(event='server.probed')), AT))
        with self.assertRaises(RuntimeError):
            self.verify()


if __name__ == '__main__':
    unittest.main()
