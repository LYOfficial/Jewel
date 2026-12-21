# SPDX-License-Identifier: GPL-3.0-or-later
"""Reconcile the mobile task-runs receipt before the disposable controller dispatches anything."""
from contextlib import closing
from hashlib import sha256
import json
import re
import sqlite3

from demo_worker_merge import DESCRIPTION, TITLE
from demo_worker_release import receipt_json, timestamp
from demo_worker_verify import ID, require, same_json


# Field order is significant for serde_json::to_vec(&(input, preview)) in task_runs.rs.
SPEC = dict(title=TITLE, description=DESCRIPTION, mode='single', merge_policy='agent_plus_human', max_rework=1)


def _expected(admin, repository, models, receipt, request_id):
    require(isinstance(request_id, str) and re.fullmatch('[0-9a-f]{32}', request_id), 'invalid task request ID')
    require(isinstance(receipt, dict) and isinstance(models, list) and len(models) == 2
            and all(isinstance(item, dict) for item in models), 'missing task creation receipt')
    run, task, created = receipt.get('id'), receipt.get('task_id'), receipt.get('created_at')
    coder, reviewer = (item.get('model_id') for item in models)
    ids = (admin, repository, task, run, coder, reviewer)
    require(all(isinstance(value, str) and ID.fullmatch(value) for value in ids) and len(set(ids)) == len(ids),
            'invalid task creation identifiers')
    expected = dict(id=run, task_id=task, state='Created', state_version=0, rework_count=0,
                    created_at=created, updated_at=created)
    require(same_json(receipt, expected), 'expected the original Created Run receipt')
    # Rebuild ModelSelection in declaration order, independent of HTTP object key order.
    pinned = [dict(role='coder', model_id=coder, model='mock-agent', protocol='openai_compatible', harness='minimal@1'),
              dict(role='reviewer', model_id=reviewer, model='mock-reviewer', protocol='openai_compatible',
                   harness='jewel-native@1')]
    require(same_json(models, pinned), 'unexpected task model preview')
    task_input = dict(owner='acme', repository='e2e-api', **SPEC)
    preview = dict(repository_id=repository, default_branch='main', models=pinned, tester_harness=None)
    digest = sha256(json.dumps([task_input, preview], separators=(',', ':'), ensure_ascii=False).encode()).digest()
    return expected, pinned, digest


def _history(db, admin, run, task, created, models):
    events = db.execute('SELECT run_id,sequence,state,message,created_at FROM run_events ORDER BY sequence').fetchall()
    require(len(events) == 2, 'unexpected initial Run event count')
    first, second = events
    selected = dict(kind='models.selected', run_id=run, models=models)
    require(same_json(first[:4], [run, 0, 'Created', 'run created'])
            and same_json(second[:3], [run, 1, 'Created']) and isinstance(second[3], str)
            and same_json(receipt_json(second[3]), selected), 'wrong initial Run events')

    # Scan the small disposable log strictly: duplicate JSON keys must not hide a second creation.
    audits = []
    for raw, at in db.execute('SELECT event,created_at FROM audit_log ORDER BY id'):
        require(isinstance(raw, str), 'invalid task audit encoding')
        event = receipt_json(raw)
        require(isinstance(event, dict), 'invalid task audit record')
        if (event.get('event') == 'run.created' or event.get('kind') == 'models.selected'
                or event.get('run_id') is not None or event.get('task_id') is not None):
            audits.append((event, at))
    creation = dict(event='run.created', actor=admin, run_id=run, task_id=task, sequence=0)
    require(same_json([event for event, _ in audits], [creation, selected]), 'unexpected task creation audit')
    require(timestamp(created) <= timestamp(first[4]) <= timestamp(audits[0][1])
            <= timestamp(second[4]) <= timestamp(audits[1][1]), 'wrong task creation chronology')


def _records(db, sql):
    cursor = db.cursor()
    cursor.row_factory = sqlite3.Row
    return [dict(row) for row in cursor.execute(sql)]


def _snapshot(db, admin, repository, models, receipt, request_id, digest):
    run, task, created = receipt['id'], receipt['task_id'], receipt['created_at']
    sessions = db.execute('''SELECT s.user_id,u.username,u.kind,u.is_superadmin,a.must_change_password,
                                    datetime(s.expires_at)>CURRENT_TIMESTAMP,s.created_at
                             FROM auth_sessions s LEFT JOIN users u ON u.id=s.user_id
                             LEFT JOIN auth_accounts a ON a.user_id=s.user_id''').fetchall()
    require(len(sessions) == 1 and sessions[0][:6] == (admin, 'admin', 'human', 1, 0, 1),
            'expected only the controller administrator session')
    repo = db.execute('SELECT owner,name,default_branch,visibility FROM repositories WHERE id=?', (repository,))
    require(repo.fetchall() == [('acme', 'e2e-api', 'main', 'private')], 'wrong task repository')
    tasks = _records(db, 'SELECT id,repository_id,title,description,mode,merge_policy,max_rework,created_at FROM tasks')
    require(len(tasks) == 1, 'expected a single task')
    started = tasks[0].pop('created_at')
    require(same_json(tasks[0], dict(SPEC, id=task, repository_id=repository))
            and timestamp(sessions[0][6]) <= timestamp(started) <= timestamp(created), 'wrong initial task')
    runs = _records(db, 'SELECT id,task_id,state,state_version,rework_count,created_at,updated_at FROM runs')
    require(same_json(runs, [receipt]), 'unexpected persisted Run')
    requests = db.execute('SELECT actor,request_id,digest,run_id FROM task_requests')
    require(requests.fetchall() == [(admin, request_id, digest, run)], 'wrong task request or preview digest')
    require(db.execute('SELECT run_id,user_id FROM run_creators').fetchall() == [(run, admin)], 'wrong Run creator')
    rows = _records(db, 'SELECT run_id,role,model_id,model,protocol,harness FROM run_models ORDER BY role')
    require(same_json(rows, [dict(item, run_id=run) for item in models]), 'wrong persisted Run models')
    _history(db, admin, run, task, created, models)
    work = db.execute('SELECT 1 FROM agent_dispatch UNION ALL SELECT 1 FROM jobs UNION ALL SELECT 1 FROM run_children')
    require(work.fetchone() is None, 'unexpected dispatch, job or child Run')


def verify_storage(database, admin, repository, models, receipt, request_id) -> bool:
    """Check one committed snapshot after mobile logout, before release binding or dispatch."""
    try:
        expected, pinned, digest = _expected(admin, repository, models, receipt, request_id)
        with closing(sqlite3.connect(database.resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
            db.execute('BEGIN')
            _snapshot(db, admin, repository, pinned, expected, request_id, digest)
    except (sqlite3.Error, OSError, TypeError, ValueError, RecursionError):
        # SQLite decoding errors can include the offending field's contents.
        raise RuntimeError('Unable to verify task creation storage') from None
    return True
