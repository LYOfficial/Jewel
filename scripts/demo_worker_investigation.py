# SPDX-License-Identifier: GPL-3.0-or-later
"""Read back the mobile administrator's investigation of the worker demo rollback."""
from contextlib import closing
import re
import sqlite3

from demo_worker_release import receipt_json, timestamp
from demo_worker_rollback import REASON, REPOSITORY
from demo_worker_verify import ID, require, same_json


EVENT = 'release.investigation_created'
TITLE = 'Investigate failed deployment'


def _id(value):
    return isinstance(value, str) and ID.fullmatch(value)


def _target(pending, run_id):
    require(isinstance(pending, dict), 'missing pending investigation')
    ids = [pending.get(key) for key in ('deployment_id', 'run_id', 'server_id', 'task_id')] + [run_id]
    require(all(map(_id, ids)) and len(set(ids)) == len(ids), 'invalid investigation identifiers')
    revisions = [pending.get(key) for key in ('revision', 'rollback_revision')]
    require(all(isinstance(oid, str) and re.fullmatch('[0-9a-f]{40}', oid) and oid != '0' * 40 for oid in revisions)
            and revisions[0] != revisions[1], 'invalid rollback revisions')
    target = {key: pending[key] for key in ('deployment_id', 'run_id', 'server_id', 'revision', 'rollback_revision')}
    target['result'] = 'RolledBack'
    require(same_json(pending, dict(target, **REPOSITORY, task_id=pending['task_id'], investigation_run_id=None)),
            'expected the unopened worker rollback receipt')
    return target


def _records(api, path):
    # An omitted Run could conceal a second investigation for this task.
    page = api(path)
    require(isinstance(page, dict) and page.keys() == {'items'} and isinstance(page['items'], list),
            'incomplete investigation list')
    rows = {}
    for row in page['items']:
        require(isinstance(row, dict) and _id(row.get('id')) and row['id'] not in rows,
                'invalid or duplicate investigation record')
        rows[row['id']] = row
    return rows


def _task(api, target, task_id, source):
    tasks = _records(api, 'tasks')
    prior = tasks.get(source['task_id'])
    require(prior and _id(prior.get('repository_id')) and REPOSITORY.items() <= prior.items()
            and prior.get('mode') == 'single' and prior.get('merge_policy') == 'agent_plus_human'
            and same_json(prior.get('max_rework'), 0) and prior['id'] != task_id,
            'wrong rollback source task')
    task = api('tasks/' + task_id)
    require(isinstance(task, dict) and isinstance(task.get('description'), str), 'missing investigation task')
    expected = dict(REPOSITORY, id=task_id, repository_id=prior['repository_id'], title=TITLE, mode='single',
                    merge_policy='human_required', max_rework=0, description=task['description'],
                    created_at=task.get('created_at'))
    require(same_json(task, expected) and same_json([t for t in tasks.values() if t.get('title') == TITLE], [task])
            and timestamp(source.get('updated_at')) <= timestamp(task['created_at']), 'wrong investigation task')
    evidence = dict(target, reason=REASON, checkpoint_ref='refs/jewel/runs/' + target['run_id'])
    require(same_json(receipt_json(task['description']), evidence), 'wrong investigation evidence')
    return task


def _history(api, path, run, original):
    # insert_run records creation and the bound model snapshot. Dispatch would queue the Run.
    before = api('runs/' + original + '/models')
    models = before.get('items') if isinstance(before, dict) else None
    require(isinstance(models, list) and len(models) == 2 and same_json(before, dict(run_id=original, items=models))
            and all(isinstance(m, dict) and _id(m.get('model_id')) for m in models)
            and models[0]['model_id'] != models[1]['model_id'], 'invalid source model snapshot')
    expected = [dict(role='coder', model_id=models[0]['model_id'], model='mock-agent',
                     protocol='openai_compatible', harness='minimal@1'),
                dict(role='reviewer', model_id=models[1]['model_id'], model='mock-reviewer',
                     protocol='openai_compatible', harness='jewel-native@1')]
    require(same_json(models, expected)
            and same_json(api(path + '/models'), dict(run_id=run['id'], items=models)),
            'wrong investigation model snapshot')
    page = api(path + '/events')
    rows = page.get('items') if isinstance(page, dict) else None
    require(isinstance(rows, list) and len(rows) == 2 and all(isinstance(r, dict) for r in rows),
            'unexpected investigation history')
    first, second = rows
    message = second.get('message')
    expected = [dict(sequence=0, state='Created', message='run created', created_at=first.get('created_at')),
                dict(sequence=1, state='Created', message=message, created_at=second.get('created_at'))]
    require(same_json(page, dict(items=expected)) and isinstance(message, str)
            and same_json(receipt_json(message), dict(kind='models.selected', run_id=run['id'], models=models))
            and timestamp(run['created_at']) <= timestamp(first['created_at']) <= timestamp(second['created_at']),
            'investigation changed or dispatched')
    require(same_json(api(path + '/jobs'), dict(items=[])), 'unexpected investigation jobs')
    return rows


def _number(value):
    require(isinstance(value, str) and re.fullmatch('[1-9][0-9]{0,18}', value) and int(value) < 2**63,
            'invalid audit identifier or cursor')
    return int(value)


def _audit(api, deployment, created):
    me = api('auth/me')
    identity = me.get('identity') if isinstance(me, dict) else None
    user = identity.get('user') if isinstance(identity, dict) else None
    require(isinstance(user, dict) and _id(user.get('id')) and user.get('kind') == 'human'
            and user.get('username') == 'admin' and identity.get('is_superadmin') is True
            and identity.get('must_change_password') is False, 'expected the active worker administrator')
    # Search exposes deployment_id as resource_id, not the raw event's task and Run IDs.
    query = dict(q=EVENT)
    found = None
    upper = 2**63
    while True:
        page = api('admin/audit/search', query)
        require(isinstance(page, dict) and page.keys() == {'items', 'next'} and isinstance(page['items'], list),
                'invalid investigation audit page')
        for row in page['items']:
            require(found is None and isinstance(row, dict), 'duplicate or invalid investigation audit')
            expected = dict(id=row.get('id'), created_at=row.get('created_at'), event=EVENT,
                            actor=user['id'], username='admin', resource_id=deployment)
            require(same_json(row, expected) and _number(row['id']) < upper
                    and timestamp(created) <= timestamp(row['created_at']), 'wrong investigation audit')
            found = row
        cursor = page['next']
        if cursor is None:
            require(found is not None, 'missing investigation audit')
            return found
        # The scan can advance through empty filtered pages.
        require(_number(cursor) < upper and (not found or int(cursor) <= int(found['id'])), 'invalid audit order')
        upper = int(cursor)
        query = dict(q=EVENT, before=cursor)


def _snapshot(api, link, target):
    run_id, task_id = link['investigation_run_id'], link['task_id']
    require(same_json(api('deployments/' + link['deployment_id'] + '/follow-up'), link),
            'investigation link changed')
    runs = _records(api, 'runs')
    source = runs.get(link['run_id'])
    require(source and source.get('state') == 'RolledBack' and all(_id(r.get('task_id')) for r in runs.values()),
            'wrong investigation source run')
    task = _task(api, target, task_id, source)
    path = 'runs/' + run_id
    detail = api(path)
    created = detail.get('created_at') if isinstance(detail, dict) else None
    run = dict(id=run_id, task_id=task_id, state='Created', state_version=0, rework_count=0,
               created_at=created, updated_at=created)
    require(run_id not in (source['task_id'], task['repository_id']) and same_json(detail, dict(run, can_control=True))
            and timestamp(task['created_at']) <= timestamp(created)
            and same_json([r for r in runs.values() if r['task_id'] == task_id], [run]),
            'expected exactly one new Created investigation run')
    rows = _history(api, path, run, source['id'])
    audit = _audit(api, link['deployment_id'], rows[-1]['created_at'])
    return source, task, run, rows, audit


def verify(api, pending, run_id) -> bool:
    """Reconcile the unopened GET and mobile Run ID twice, using only reads."""
    target = _target(pending, run_id)
    link = dict(pending, investigation_run_id=run_id)
    saved = _snapshot(api, link, target)
    require(same_json(_snapshot(api, link, target), saved), 'investigation receipts changed')
    return True


def verify_storage(database, pending, run_id, admin):
    """Reconcile private audit fields and the dispatch queue in this disposable controller only."""
    with closing(sqlite3.connect(database.resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
        db.execute('BEGIN')
        events = db.execute("SELECT event FROM audit_log WHERE json_extract(event, '$.event')=?", (EVENT,)).fetchall()
        expected = dict(event=EVENT, actor=admin, deployment_id=pending['deployment_id'], run_id=pending['run_id'],
                        task_id=pending['task_id'], investigation_run_id=run_id)
        require(len(events) == 1 and same_json(receipt_json(events[0][0]), expected), 'wrong raw investigation audit')
        require(db.execute('SELECT 1 FROM agent_dispatch WHERE run_id=?', (run_id,)).fetchone() is None,
                'investigation unexpectedly dispatched')
