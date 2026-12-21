# SPDX-License-Identifier: GPL-3.0-or-later
"""Reconcile the first mobile release binding before preparing the workflow grant."""
from contextlib import closing
from pathlib import Path
import sqlite3

from demo_worker_dispatch_audit import _origin
from demo_worker_release import DIGEST, receipt_json, timestamp
from demo_worker_verify import require, same_json


def _history(db, admin, run, created, task, models, server):
    selected = dict(kind='models.selected', run_id=run, models=models)
    events = db.execute('SELECT run_id,sequence,state,message,created_at FROM run_events ORDER BY sequence').fetchall()
    require(len(events) == 2 and same_json(events[0][:4], [run, 0, 'Created', 'run created'])
            and same_json(events[1][:3], [run, 1, 'Created']) and type(events[1][3]) is str
            and same_json(receipt_json(events[1][3]), selected), 'unexpected Run events at binding')

    expected = [dict(event='run.created', actor=admin, run_id=run, task_id=task, sequence=0), selected,
                dict(event='release.bound', actor=admin, run_id=run, server_id=server, config_digest=DIGEST,
                     require_approval=True, transport='relay')]
    times = []
    for raw, at in db.execute('SELECT event,created_at FROM audit_log ORDER BY id'):
        require(type(raw) is str, 'invalid binding audit encoding')
        event = receipt_json(raw)
        require(type(event) is dict and ('event' in event) != ('kind' in event), 'ambiguous binding audit')
        code = event.get('event', event.get('kind'))
        require(type(code) is str and code, 'invalid binding audit code')
        # Enrollment and automatic server probes can surround the three Run records.
        if (not event.keys().isdisjoint(('run_id', 'task_id', 'deployment_id', 'job_id'))
                or code.startswith(('run.', 'models.', 'release.', 'deployment.', 'agent.', 'merge.', 'job.',
                                    'workflow.', 'workflow_value.', 'push.', 'schedule.'))):
            require(len(times) < len(expected) and same_json(event, expected[len(times)]), 'unexpected binding audit')
            times.append(timestamp(at))
    require(len(times) == 3 and timestamp(created) <= timestamp(events[0][4]) <= times[0]
            <= timestamp(events[1][4]) <= times[1] <= times[2], 'missing or disordered binding audit')


def _snapshot(db, admin, run, bound):
    tasks = db.execute('SELECT repository_id FROM tasks').fetchall()
    require(len(tasks) == 1, 'expected one task at binding')
    # Includes the original active admin session, creator, model pins and sole undelegated bound relay release.
    created, task, models, server = _origin(db, admin, run, tasks[0][0])
    # _binding checks the preview revision but does not include it in the persisted receipt.
    expected = dict(run_id=run, server_id=server, config_digest=DIGEST, transport='relay', phase='bound',
                    require_approval=True, deployment_id=None, follow_up_task_id=None)
    require(type(bound) is dict and same_json(bound, expected), 'wrong binding receipt')
    target = db.execute('''SELECT s.id,s.name,s.region,s.status,s.host_key_confirmed,r.proxy_required,r.port_block
                           FROM run_releases r JOIN servers s ON s.id=r.server_id''')
    require(same_json(target.fetchall(), [[server, 'deploy-b', 'west', 'ready', 1, 0, None]]), 'wrong deployment target')
    state = db.execute('SELECT state,state_version,rework_count,updated_at FROM runs')
    require(same_json(state.fetchall(), [['Created', 0, 0, created]]), 'Run changed before dispatch')
    _history(db, admin, run, created, task, models, server)
    # Check existence only; workflow values and credentials must never be read.
    work = db.execute('''SELECT 1 FROM deployments UNION ALL SELECT 1 FROM release_git_grants
                         UNION ALL SELECT 1 FROM agent_dispatch UNION ALL SELECT 1 FROM run_children
                         UNION ALL SELECT 1 FROM workflow_values UNION ALL SELECT 1 FROM workflow_grants
                         UNION ALL SELECT 1 FROM workflow_bindings UNION ALL SELECT 1 FROM workflow_dispatches
                         UNION ALL SELECT 1 FROM workflow_schedules UNION ALL SELECT 1 FROM push_grants
                         UNION ALL SELECT 1 FROM check_subscriptions UNION ALL SELECT 1 FROM pending_checks
                         UNION ALL SELECT 1 FROM merge_check_subscriptions UNION ALL SELECT 1 FROM merge_pool
                         UNION ALL SELECT 1 FROM merge_intents UNION ALL SELECT 1 FROM publication_intents
                         UNION ALL SELECT 1 FROM jobs UNION ALL SELECT 1 FROM trusted_jobs
                         UNION ALL SELECT 1 FROM workflow_checks UNION ALL SELECT 1 FROM dispatched_jobs
                         UNION ALL SELECT 1 FROM merge_check_jobs UNION ALL SELECT 1 FROM pending_pushes''')
    require(work.fetchone() is None, 'unexpected deployment, dispatch or workflow at binding')


def verify_storage(database, admin, run, bound) -> bool:
    """Verify one committed snapshot after mobile logout on the fresh demo controller."""
    try:
        with closing(sqlite3.connect(Path(database).resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
            db.execute('BEGIN')
            _snapshot(db, admin, run, bound)
    except (sqlite3.Error, OSError, TypeError, ValueError, RuntimeError, OverflowError):
        # SQLite decoding errors and filesystem exceptions can contain private data.
        raise RuntimeError('Unable to verify release binding storage') from None
    return True
