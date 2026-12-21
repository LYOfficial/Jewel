# SPDX-License-Identifier: GPL-3.0-or-later
"""Reconcile the first manually requested PR check on the disposable worker controller."""
from contextlib import closing
from hashlib import sha256
from pathlib import Path
import re
import sqlite3

from demo_worker_presubmit import PATH, _queued, workflow
from demo_worker_release import receipt_json, timestamp
from demo_worker_verify import ID, WORKFLOW, require, same_json


def _expected(admin, run, empty, receipt):
    require(type(empty) is dict and type(receipt) is dict, 'missing PR check receipts')
    revision = {key: empty[key] for key in ('pr_id', 'source_oid', 'target_oid', 'edit_revision')}
    ids = (admin, run, revision['pr_id'])
    require(all(type(value) is str and ID.fullmatch(value) for value in ids) and len(set(ids)) == 3,
            'invalid PR check identifiers')
    source, target, edit = revision['source_oid'], revision['target_oid'], revision['edit_revision']
    require(type(edit) is int and edit >= 0 and source != target
            and all(re.fullmatch('[0-9a-f]{40}', oid) for oid in (source, target)), 'invalid PR check revision')
    definitions = [dict(path=WORKFLOW, matches=False, reason='event_mismatch'),
                   dict(path=PATH, matches=True, reason=None, jobs=1, digest=sha256(workflow().encode()).hexdigest())]
    require(same_json(empty, dict(revision, dispatch='available', discovery_pending=False, workflow_changed=False,
                                  workflows=definitions, items=[])), 'unexpected initial PR checks')
    job = _queued(receipt, revision, run, set(ids))
    check = dict(revision, path=PATH, batch=job['job_key'].partition(':')[0])
    return job, check


def _session(db, admin, run):
    sessions = db.execute('''SELECT s.user_id,u.username,u.kind,u.is_superadmin,a.must_change_password,
                                    datetime(s.expires_at)>CURRENT_TIMESTAMP,s.created_at
                             FROM auth_sessions s LEFT JOIN users u ON u.id=s.user_id
                             LEFT JOIN auth_accounts a ON a.user_id=s.user_id''').fetchall()
    require(len(sessions) == 1 and same_json(sessions[0][:6], [admin, 'admin', 'human', 1, 0, 1]),
            'expected only the controller administrator session')
    created = timestamp(db.execute('SELECT created_at FROM runs WHERE id=?', (run,)).fetchone()[0])
    require(timestamp(sessions[0][6]) <= created, 'administrator session started after Run creation')
    return created


def _audit(db, admin, run, check, created, job):
    expected = dict(event='workflow.requested', trigger='pull_request', actor=admin, run_id=run, check=check)
    found = False
    # Parse before filtering: repeated JSON keys could conceal a second request or a publication trigger.
    for raw, at in db.execute('SELECT event,created_at FROM audit_log'):
        require(type(raw) is str, 'invalid PR check audit encoding')
        event = receipt_json(raw)
        require(type(event) is dict, 'invalid PR check audit record')
        code = event.get('event', event.get('kind'))
        require(type(code) is str and code != 'workflow.discovery' and not code.startswith('pr_watch.'),
                'unexpected PR check discovery or audit')
        if code == 'workflow.requested':
            require(not found and same_json(event, expected), 'wrong or repeated PR check request')
            require(created <= timestamp(at) <= timestamp(job['created_at']), 'invalid PR check chronology')
            found = True
    require(found, 'missing PR check request')


def _queue(db, admin, run, check, job):
    rows = db.execute('SELECT job_id,pr_id,source_oid,target_oid,path,instance FROM workflow_checks')
    require(rows.fetchall() == [(job['id'], check['pr_id'], check['source_oid'], check['target_oid'], PATH, 'rework')],
            'wrong PR check association')
    # A worker may claim or finish the job before logout. Compare the immutable plan with the original 201.
    jobs = db.cursor()
    jobs.row_factory = sqlite3.Row
    rows = jobs.execute('''SELECT id,run_id,workflow_name,job_key,trust_level,created_at,needs,matrix,commands,env,
                                  step_env,required_labels,max_attempts,timeout_minutes,workflow_deadline,state,
                                  auto_assign,delegated_by,run_oid,schedule_oid,scheduled_at,push_oid,push_branch
                           FROM jobs''').fetchall()
    require(len(rows) == 1 and rows[0]['state'] in ('queued', 'running', 'succeeded'), 'unexpected PR check queue')
    saved = dict(rows[0])
    expected = dict(job, state=saved['state'], auto_assign=1, delegated_by=None, run_oid=None, schedule_oid=None,
                    scheduled_at=None, push_oid=None, push_branch=None)
    require(same_json(saved, {key: expected[key] for key in saved}), 'wrong PR check job or origin')
    subscriptions = db.execute('SELECT run_id,actor,attempt,pr_id,failures,due,outcome FROM merge_check_subscriptions')
    require(same_json(subscriptions.fetchall(), [[run, admin, None, None, 0, None, None]]),
            'expected the dormant post-merge subscription')
    other = db.execute('''SELECT 1 FROM check_subscriptions UNION ALL SELECT 1 FROM pending_checks
                          UNION ALL SELECT 1 FROM pr_watches UNION ALL SELECT 1 FROM trusted_jobs
                          UNION ALL SELECT 1 FROM merge_check_jobs UNION ALL SELECT 1 FROM dispatched_jobs
                          UNION ALL SELECT 1 FROM workflow_dispatches UNION ALL SELECT 1 FROM workflow_schedules
                          UNION ALL SELECT 1 FROM push_grants UNION ALL SELECT 1 FROM merge_pool''')
    require(other.fetchone() is None, 'unexpected workflow subscriptions or job associations')


def verify_storage(database, admin, run, empty, receipt) -> bool:
    """Check one committed snapshot after mobile logout, before approval or merge."""
    try:
        job, check = _expected(admin, run, empty, receipt)
        with closing(sqlite3.connect(Path(database).resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
            db.execute('BEGIN')
            created = _session(db, admin, run)
            _audit(db, admin, run, check, created, job)
            _queue(db, admin, run, check, job)
    except (sqlite3.Error, OSError, TypeError, ValueError, LookupError, AttributeError, OverflowError, RecursionError):
        raise RuntimeError('Unable to verify PR check storage') from None
    return True
