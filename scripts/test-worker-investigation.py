# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline controller receipts after the mobile administrator opens an investigation."""
from collections import Counter
from contextlib import closing
from copy import deepcopy
import json
from pathlib import Path
import sqlite3
from tempfile import TemporaryDirectory
import unittest

from demo_worker_investigation import verify, verify_storage


DEPLOY, SERVER, SOURCE, ORIGINAL, TASK, RUN, REPO, ADMIN, CODER, REVIEWER, OTHER = (
    f'12345678-abcd-7123-b000-{i:012x}' for i in range(11))
FAILED, RESTORED = 'a' * 40, 'b' * 40
START, CREATED, END = '2026-01-01 00:00:01', '2026-01-01 00:00:02', '2026-01-01 00:00:03'
LINK = 'deployments/' + DEPLOY + '/follow-up'
DETAIL = 'runs/' + RUN
HISTORY, JOBS, MODELS = (DETAIL + suffix for suffix in ('/events', '/jobs', '/models'))
TASK_PATH = 'tasks/' + TASK
AUDIT = 'admin/audit/search'
EVENT = 'release.investigation_created'
CANARY = 'private-investigation-diagnostic'


class Fixture:
    def __init__(self):
        target = dict(deployment_id=DEPLOY, run_id=SOURCE, server_id=SERVER, revision=FAILED,
                      rollback_revision=RESTORED, result='RolledBack')
        repo = dict(repository_id=REPO, repository_owner='acme', repository_name='e2e-api')
        self.pending = dict(target, task_id=TASK, investigation_run_id=None,
                            repository_owner='acme', repository_name='e2e-api')
        original = dict(repo, id=ORIGINAL, title='Exercise isolated rollback', mode='single', created_at=START,
                        description='Return HTTP 503 on the isolated health endpoint', merge_policy='agent_plus_human',
                        max_rework=0)
        evidence = dict(target, reason='HTTP health check expected 200, got Some(503)',
                        checkpoint_ref='refs/jewel/runs/' + SOURCE)
        task = dict(original, id=TASK, title='Investigate failed deployment', merge_policy='human_required',
                    description=json.dumps(evidence))
        source = dict(id=SOURCE, task_id=ORIGINAL, state='RolledBack', state_version=13, rework_count=0,
                      created_at=START, updated_at=START)
        run = dict(id=RUN, task_id=TASK, state='Created', state_version=0, rework_count=0,
                   created_at=CREATED, updated_at=CREATED)
        models = [dict(role='coder', model='mock-agent', model_id=CODER, protocol='openai_compatible', harness='minimal@1'),
                  dict(role='reviewer', model='mock-reviewer', model_id=REVIEWER, protocol='openai_compatible',
                       harness='jewel-native@1')]
        selected = dict(kind='models.selected', run_id=RUN, models=models)
        events = [dict(sequence=0, state='Created', message='run created', created_at=CREATED),
                  dict(sequence=1, state='Created', message=json.dumps(selected), created_at=END)]
        identity = dict(is_superadmin=True, must_change_password=False,
                        user=dict(id=ADMIN, kind='human', username='admin', display_name=CANARY, created_at=START))
        self.data = {'auth/me': dict(identity=identity), LINK: dict(self.pending, investigation_run_id=RUN),
                     'tasks': dict(items=[task.copy(), original]), TASK_PATH: task,
                     'runs': dict(items=[run, source]), DETAIL: dict(run, can_control=True),
                     HISTORY: dict(items=events), JOBS: dict(items=[]), MODELS: dict(run_id=RUN, items=models),
                     'runs/' + SOURCE + '/models': dict(run_id=SOURCE, items=deepcopy(models))}
        self.event = dict(id='365', created_at=END, event=EVENT, actor=ADMIN, username='admin', resource_id=DEPLOY)
        self.pages = {None: dict(items=[], next='515'), '515': dict(items=[self.event], next='259'),
                      '259': dict(items=[], next=None)}
        self.calls = Counter()
        self.change = {}

    def api(self, path, body=None, status=200, *, method=None):
        if status != 200 or method is not None:
            raise AssertionError('unexpected status or method override')
        if path == AUDIT:
            cursor = body.get('before')
            expected = dict(q=EVENT) if cursor is None else dict(q=EVENT, before=cursor)
            if body != expected or cursor not in self.pages:
                raise AssertionError('wrong audit query')
            key, value = (path, cursor), self.pages[cursor]
        else:
            if path not in self.data or body is not None:
                raise AssertionError('unexpected endpoint or write')
            key, value = path, self.data[path]
        self.calls[key] += 1
        if self.calls[key] > 2:
            raise AssertionError('repeated cursor or unbounded retry')
        if self.calls[key] == 2 and key in self.change:
            value = self.change[key]
        return deepcopy(value)

    def check(self):
        return verify(self.api, self.pending, RUN)


class Investigation(unittest.TestCase):
    def test_raw_audit_and_dispatch(self):
        pending = Fixture().pending
        event = dict(event=EVENT, actor=ADMIN, deployment_id=DEPLOY, run_id=SOURCE,
                     task_id=TASK, investigation_run_id=RUN)
        with TemporaryDirectory() as folder:
            path = Path(folder) / 'worker demo.db'
            with closing(sqlite3.connect(path, isolation_level=None)) as db:
                db.execute('CREATE TABLE audit_log(event TEXT)')
                db.execute('CREATE TABLE agent_dispatch(run_id TEXT)')
                for records in ([], [event, event], *([dict(event, **{key: OTHER})] for key in event)):
                    db.execute('DELETE FROM audit_log')
                    db.executemany('INSERT INTO audit_log VALUES(?)', [(json.dumps(e),) for e in records])
                    with self.assertRaises(RuntimeError):
                        verify_storage(path, pending, RUN, ADMIN)
                db.execute('DELETE FROM audit_log')
                db.execute('INSERT INTO audit_log VALUES(?)', (json.dumps(event),))
                db.execute('INSERT INTO agent_dispatch VALUES(?)', (SOURCE,))
                verify_storage(path, pending, RUN, ADMIN)
                db.execute('INSERT INTO agent_dispatch VALUES(?)', (RUN,))
                with self.assertRaises(RuntimeError):
                    verify_storage(path, pending, RUN, ADMIN)

    def reject(self, fixture):
        with self.assertRaises(RuntimeError) as error:
            fixture.check()
        self.assertNotIn(CANARY, str(error.exception))

    def test_two_readbacks_empty_audit_pages_and_second_boundary(self):
        f = Fixture()
        saved = deepcopy(f.pending)
        self.assertIs(f.check(), True)
        self.assertEqual(f.pending, saved)
        self.assertEqual(f.calls, {key: 2 for key in [*f.data, *((AUDIT, cursor) for cursor in f.pages)]})
        f = Fixture()
        f.pages = {None: dict(items=[f.event], next=None)}
        self.assertIs(f.check(), True)

    def test_invalid_pins_fail_before_any_request(self):
        for key, value in [('deployment_id', '../runs'), ('server_id', TASK), ('task_id', RUN), ('run_id', None),
                           ('revision', RESTORED), ('rollback_revision', '0' * 40), ('revision', 3), ('extra', None),
                           ('repository_owner', 'other'), ('result', 'Failed'), ('investigation_run_id', RUN)]:
            with self.subTest(key=key):
                f = Fixture()
                f.pending[key] = value
                self.reject(f)
                self.assertFalse(f.calls)
        for run in (SOURCE, DEPLOY, SERVER, TASK, False, None, RUN + '/dispatch'):
            f = Fixture()
            with self.subTest(run=run), self.assertRaises(RuntimeError):
                verify(f.api, f.pending, run)
            self.assertFalse(f.calls)
        f = Fixture()
        del f.pending['investigation_run_id']
        self.reject(f)
        self.assertFalse(f.calls)

    def test_exact_link_run_and_empty_jobs(self):
        for key in Fixture().data[LINK]:
            with self.subTest(key=key):
                f = Fixture()
                f.data[LINK][key] = OTHER
                self.reject(f)
        for path, change in [(LINK, dict(reason=CANARY)), (DETAIL, dict(id=OTHER)), (DETAIL, dict(task_id=ORIGINAL)),
                             (DETAIL, dict(state='Queued')), (DETAIL, dict(rework_count=False)),
                             (DETAIL, dict(state_version=0.0)), (DETAIL, dict(can_control=1)),
                             (DETAIL, dict(updated_at=END)), (DETAIL, dict(guidance={})),
                             (JOBS, dict(items=[dict(state='queued')])), (JOBS, dict(post_merge_discovery='pending')),
                             (JOBS, dict(items={})), ('runs', dict(omitted=1)), ('runs', dict(items=None)),
                             (MODELS, dict(run_id=SOURCE)), (MODELS, dict(items=[]))]:
            with self.subTest(path=path, change=change):
                f = Fixture()
                f.data[path].update(change)
                self.reject(f)

    def test_duplicate_missing_and_mismatched_lists(self):
        for path, change in [('runs', {}), ('runs', dict(id=OTHER, state='Queued')), ('runs', dict(task_id=OTHER)),
                             ('tasks', {}), ('tasks', dict(id=OTHER)), ('tasks', dict(title='other'))]:
            with self.subTest(path=path, change=change):
                f = Fixture()
                rows = f.data[path]['items']
                rows.append(dict(rows[0], **change))
                self.reject(f)
        for path, index, change in [('runs', 0, dict(state_version=False)), ('runs', 0, dict(task_id=OTHER)),
                                    ('runs', 1, dict(state='Succeeded')), ('tasks', 0, dict(max_rework=0.0)),
                                    ('tasks', 1, dict(repository_id=OTHER)), ('tasks', 1, dict(max_rework=False))]:
            with self.subTest(path=path, change=change):
                f = Fixture()
                f.data[path]['items'][index].update(change)
                self.reject(f)
        for path in ('runs', 'tasks'):
            for index in (0, 1):
                f = Fixture()
                del f.data[path]['items'][index]
                self.reject(f)

    def test_matching_task_list_and_detail_still_need_exact_failure(self):
        for key, value in [('id', OTHER), ('repository_id', OTHER), ('repository_name', 'other'), ('mode', 'group'),
                           ('merge_policy', 'auto'), ('max_rework', False), ('created_at', END), ('description', None)]:
            with self.subTest(key=key):
                f = Fixture()
                f.data[TASK_PATH][key] = value
                f.data['tasks']['items'][0] = f.data[TASK_PATH].copy()
                self.reject(f)
        for key in ('deployment_id', 'server_id', 'run_id', 'revision', 'rollback_revision', 'result', 'reason',
                    'checkpoint_ref', 'extra', 'duplicate'):
            with self.subTest(key=key):
                f = Fixture()
                task = f.data[TASK_PATH]
                raw = task['description']
                task['description'] = ('{"reason":"wrong",' + raw[1:] if key == 'duplicate' else
                                       json.dumps({**json.loads(raw), key: CANARY}))
                f.data['tasks']['items'][0] = task.copy()
                self.reject(f)

    def test_dispatch_and_rewritten_creation_events(self):
        for index, change in [(0, dict(sequence=False)), (0, dict(message=CANARY)), (1, dict(sequence=True)),
                              (1, dict(state='Queued')), (1, dict(created_at=START)), (1, dict(message=None)),
                              (1, dict(message='{"kind":"agent.queued"}')), (1, dict(message=CANARY))]:
            with self.subTest(index=index, change=change):
                f = Fixture()
                f.data[HISTORY]['items'][index].update(change)
                self.reject(f)
        f = Fixture()
        f.data[HISTORY]['items'].append(dict(sequence=2, state='Queued', message='{"kind":"agent.queued"}', created_at=END))
        self.reject(f)
        f = Fixture()
        f.data[HISTORY]['items'].pop()
        self.reject(f)
        f = Fixture()
        f.data[HISTORY]['items'][1]['message'] = f.data[HISTORY]['items'][1]['message'].replace(RUN, OTHER)
        self.reject(f)

    def test_consistent_but_invalid_model_snapshots(self):
        for change in (dict(model_id=CODER), dict(model_id=True), dict(role='coder'), dict(model='other'),
                       dict(harness='minimal@1'), dict(protocol=1)):
            with self.subTest(change=change):
                f = Fixture()
                models = f.data[MODELS]['items']
                models[1].update(change)
                f.data['runs/' + SOURCE + '/models']['items'] = deepcopy(models)
                f.data[HISTORY]['items'][1]['message'] = json.dumps(dict(kind='models.selected', run_id=RUN, models=models))
                self.reject(f)

    def test_run_id_reused_from_source_task_or_repository(self):
        for key in ('id', 'repository_id'):
            with self.subTest(key=key):
                f = Fixture()
                f.data['tasks']['items'][1][key] = RUN
                if key == 'id':
                    f.data['runs']['items'][1]['task_id'] = RUN
                else:
                    f.data['tasks']['items'][0][key] = RUN
                    f.data[TASK_PATH][key] = RUN
                self.reject(f)

    def test_required_administrator_and_exact_audit(self):
        for change in (dict(is_superadmin=1), dict(must_change_password=0), dict(user=None)):
            f = Fixture()
            f.data['auth/me']['identity'].update(change)
            self.reject(f)
        for key, value in [('event', EVENT + '.other'), ('actor', OTHER), ('username', 'signer'), ('resource_id', RUN),
                           ('id', 365), ('id', '515'), ('created_at', START), ('extra', CANARY)]:
            with self.subTest(key=key):
                f = Fixture()
                f.event[key] = value
                self.reject(f)
        f = Fixture()
        f.pages['515']['items'].clear()
        self.reject(f)
        for cursor in ('515', '259'):
            f = Fixture()
            f.pages[cursor]['items'].append(dict(f.event, id='222'))
            self.reject(f)

    def test_invalid_audit_pagination(self):
        for bad in ('515', '516', '366', '0', '-1', '01', str(2**63), 259, False, '1\n'):
            with self.subTest(cursor=bad):
                f = Fixture()
                f.pages['515']['next'] = bad
                self.reject(f)
        for bad in ({}, dict(items=[], next=None, extra=1), dict(items={}, next=None), dict(items=[])):
            f = Fixture()
            f.pages['259'] = bad
            self.reject(f)

    def test_drift_including_individually_valid_receipts(self):
        for key, change in [(LINK, dict(investigation_run_id=None)), (DETAIL, dict(state_version=1)),
                            (JOBS, dict(items=[{}])), (HISTORY, dict(items=[])), ('runs', dict(omitted=1)),
                            (TASK_PATH, dict(description=CANARY)), ('tasks', dict(items=[]))]:
            with self.subTest(key=key):
                f = Fixture()
                f.change[key] = dict(f.data[key], **change)
                self.reject(f)
        f = Fixture()
        f.change[AUDIT, '515'] = dict(items=[dict(f.event, id='364')], next='259')
        self.reject(f)
        f = Fixture()
        changed = dict(f.data[TASK_PATH], created_at=CREATED)
        f.change[TASK_PATH] = changed
        f.change['tasks'] = dict(items=[changed, f.data['tasks']['items'][1]])
        self.reject(f)


if __name__ == '__main__':
    unittest.main()
