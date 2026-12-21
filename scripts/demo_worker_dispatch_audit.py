# SPDX-License-Identifier: GPL-3.0-or-later
"""Reconcile the first mobile dispatch on the disposable controller before manual checks."""
from contextlib import closing
from pathlib import Path
import re
import sqlite3

from demo_worker_release import DIGEST, receipt_json, timestamp
from demo_worker_verify import ID, WORKFLOW, require, same_json


def _ids(*values):
    require(all(type(v) is str and ID.fullmatch(v) for v in values) and len(set(values)) == len(values),
            'invalid dispatch identifiers')


def _pins(admin, run, approval):
    require(type(approval) is dict and type(approval.get('bindings')) is list and len(approval['bindings']) == 1
            and type(approval['bindings'][0]) is dict, 'expected one dispatch binding')
    binding, base = approval['bindings'][0], approval.get('revision')
    scope, revision = binding.get('scope'), binding.get('revision')
    require(type(scope) is str and scope.startswith('repository:') and type(base) is str
            and re.fullmatch('[0-9a-f]{40}', base), 'invalid dispatch pins')
    repo = scope.removeprefix('repository:')
    _ids(admin, run, repo, revision)
    expected = dict(job='report', env='REPORT_KEY', kind='secret', name='REPORT_KEY', scope=scope, revision=revision)
    require(same_json(approval, dict(branch='main', revision=base, path=WORKFLOW, bindings=[expected])),
            'unexpected dispatch approval')
    return repo, expected


def _origin(db, admin, run, repo):
    sessions = db.execute('''SELECT s.user_id,u.username,u.kind,u.is_superadmin,a.must_change_password,
                                    datetime(s.expires_at)>CURRENT_TIMESTAMP,s.created_at
                             FROM auth_sessions s LEFT JOIN users u ON u.id=s.user_id
                             LEFT JOIN auth_accounts a ON a.user_id=s.user_id''').fetchall()
    require(len(sessions) == 1 and same_json(sessions[0][:6], [admin, 'admin', 'human', 1, 0, 1]),
            'expected only the original administrator session')
    runs = db.execute('SELECT id,task_id,created_at FROM runs').fetchall()
    require(len(runs) == 1 and runs[0][0] == run, 'expected one original Run')
    _, task, created = runs[0]
    require(timestamp(sessions[0][6]) <= timestamp(created)
            and db.execute('SELECT run_id,user_id FROM run_creators').fetchall() == [(run, admin)]
            and db.execute('SELECT run_id,actor FROM task_requests').fetchall() == [(run, admin)],
            'unexpected dispatch creator')
    tasks = db.execute('''SELECT t.id,t.repository_id,t.mode,t.merge_policy,t.max_rework,p.owner,p.name,
                                 p.default_branch,p.visibility FROM tasks t LEFT JOIN repositories p ON p.id=t.repository_id''')
    require(same_json(tasks.fetchall(), [[task, repo, 'single', 'agent_plus_human', 1, 'acme', 'e2e-api', 'main', 'private']]),
            'unexpected dispatch task or repository')
    models = db.execute('SELECT run_id,role,model_id,model,protocol,harness FROM run_models ORDER BY role').fetchall()
    require(len(models) == 2 and all(row[0] == run for row in models), 'unexpected dispatch models')
    coder, reviewer = (row[2] for row in models)
    pinned = [dict(role='coder', model_id=coder, model='mock-agent', protocol='openai_compatible', harness='minimal@1'),
              dict(role='reviewer', model_id=reviewer, model='mock-reviewer', protocol='openai_compatible',
                   harness='jewel-native@1')]
    fields = ('role', 'model_id', 'model', 'protocol', 'harness')
    require([dict(zip(fields, row[1:], strict=True)) for row in models] == pinned, 'wrong dispatch model roles')
    releases = db.execute('''SELECT r.run_id,r.server_id,s.role,r.config_digest,r.transport,r.phase,r.require_approval,
                                    r.delegated_by,r.deployment_id,r.follow_up_task_id
                             FROM run_releases r LEFT JOIN servers s ON s.id=r.server_id''').fetchall()
    require(len(releases) == 1, 'expected one bound release')
    server = releases[0][1]
    _ids(admin, run, repo, task, coder, reviewer, server)
    require(same_json(releases[0], [run, server, 'deploy', DIGEST, 'relay', 'bound', 1, None, None, None]),
            'wrong deployment binding before dispatch')
    return created, task, pinned, server


def _grant(db, admin, run, repo, base, binding):
    grants = db.execute('SELECT run_id,actor,repository_id,branch,revision,path,revoked FROM workflow_grants')
    require(grants.fetchall() == [(run, admin, repo, 'main', base, WORKFLOW, None)], 'wrong or revoked workflow grant')
    bindings = db.execute('SELECT run_id,job,env,kind,name,scope,revision FROM workflow_bindings')
    metadata = (binding['kind'], binding['name'], binding['scope'], binding['revision'])
    require(bindings.fetchall() == [(run, binding['job'], binding['env'], *metadata)], 'wrong granted binding')
    # Read metadata only, never the wrapped key or ciphertext.
    values = db.execute('SELECT kind,name,scope,revision,updated_at FROM workflow_values').fetchall()
    require(len(values) == 1 and values[0][:4] == metadata, 'stale workflow binding')
    entry = dict(zip(('kind', 'name', 'scope', 'revision', 'updated_at'), values[0], strict=True))
    subscriptions = db.execute('SELECT run_id,actor,attempt,pr_id,failures,due,outcome FROM merge_check_subscriptions')
    require(same_json(subscriptions.fetchall(), [[run, admin, None, None, 0, None, None]]),
            'expected one dormant post-merge subscription')
    unexpected = db.execute('''SELECT 1 FROM check_subscriptions UNION ALL SELECT 1 FROM pending_checks
                               UNION ALL SELECT 1 FROM jobs UNION ALL SELECT 1 FROM trusted_jobs
                               UNION ALL SELECT 1 FROM workflow_dispatches UNION ALL SELECT 1 FROM workflow_schedules
                               UNION ALL SELECT 1 FROM push_grants UNION ALL SELECT 1 FROM merge_pool
                               UNION ALL SELECT 1 FROM release_git_grants UNION ALL SELECT 1 FROM run_children''')
    require(unexpected.fetchone() is None, 'unexpected checks, grants or child work')
    # Rework can requeue the same dispatch and change its worker. Only check ownership if still present.
    dispatch = db.execute('SELECT run_id,delegated_by,worker FROM agent_dispatch').fetchall()
    require(not dispatch or len(dispatch) == 1 and dispatch[0][:2] == (run, None), 'delegated or foreign dispatch')
    if dispatch and dispatch[0][2] is not None:
        _worker(db, dispatch[0][2])
    return entry


def _worker(db, worker):
    require(type(worker) is str and ID.fullmatch(worker)
            and db.execute('SELECT role FROM servers WHERE id=?', (worker,)).fetchall() == [('worker',)],
            'wrong coding worker role')


def _events(db, admin, run, selected):
    queued = dict(kind='agent.queued', actor=admin, auto_checks=False, post_merge_checks=True, run_checks=False, run_oid=None)
    times = []
    for index, (owner, seq, state, raw, at) in enumerate(db.execute(
            'SELECT run_id,sequence,state,message,created_at FROM run_events ORDER BY sequence')):
        require(owner == run and type(seq) is int and seq == index and type(raw) is str and type(state) is str,
                'invalid dispatch history')
        times.append(timestamp(at))
        if index == 0:
            require(state == 'Created' and raw == 'run created', 'wrong initial dispatch event')
        elif index == 1:
            require(state == 'Created' and same_json(receipt_json(raw), selected), 'wrong model selection event')
        elif index == 2:
            require(state == 'Queued' and same_json(receipt_json(raw), queued), 'wrong dispatch event')
        else:
            event = receipt_json(raw) if raw.lstrip().startswith('{') else {}
            require(state not in ('Created', 'Queued') and event.get('kind') not in ('models.selected', 'agent.queued'),
                    'duplicate dispatch event')
            if event.get('kind') == 'agent.assigned':
                _worker(db, event.get('worker'))
    require(len(times) >= 3 and times == sorted(times), 'missing or disordered dispatch history')
    return times


def _history(db, admin, run, approval, entry, created, task, pinned, server):
    selected = dict(kind='models.selected', run_id=run, models=pinned)
    times = _events(db, admin, run, selected)
    # agents::dispatch_in writes workflow.granted immediately before transition_in. The reason lives only in run_events.
    expected = [dict(event='run.created', actor=admin, run_id=run, task_id=task, sequence=0), selected,
                dict(event='release.bound', actor=admin, run_id=run, server_id=server, config_digest=DIGEST,
                     require_approval=True, transport='relay'),
                dict(event='workflow_value.saved', actor=admin, entry=entry, previous=None),
                dict(event='workflow.granted', actor=admin, run_id=run, approval=approval),
                {'event': 'run.transition', 'actor': admin, 'run_id': run, 'sequence': 2, 'from': 'Created', 'to': 'Queued'}]
    audits = []
    for raw, at in db.execute('SELECT event,created_at FROM audit_log ORDER BY id'):
        require(type(raw) is str, 'invalid dispatch audit encoding')
        event = receipt_json(raw)
        require(type(event) is dict and event.get('run_id') in (None, run), 'invalid or foreign dispatch audit')
        code = event.get('event', event.get('kind'))
        require(type(code) is str, 'invalid dispatch audit code')
        if len(audits) == len(expected) - 1:
            require(code == 'run.transition', 'interrupted dispatch audit')
        if code == 'run.transition' and len(audits) >= len(expected):
            require(type(event.get('sequence')) is int and event['sequence'] > 2 and event.get('run_id') == run
                    and event.get('to') != 'Queued' and event.get('from') != 'Created', 'repeated queue transition')
        elif (code in ('run.created', 'models.selected', 'release.bound', 'agent.queued', 'run.transition', 'merge.confirmed')
              or code.startswith(('workflow.', 'workflow_value.', 'push.', 'schedule.'))):
            audits.append((event, timestamp(at)))
    require(same_json([event for event, _ in audits], expected), 'unexpected dispatch audit')
    creation, models, release, saved, grant, transition = (at for _, at in audits)
    require(timestamp(created) <= times[0] <= creation <= times[1] <= models <= release <= timestamp(entry['updated_at'])
            <= saved <= grant <= times[2] <= transition and (len(times) == 3 or transition <= times[3]),
            'invalid dispatch chronology')


def verify_storage(database, admin, run, approval) -> bool:
    """Verify a single committed snapshot after mobile logout, even if review has already started."""
    try:
        repo, binding = _pins(admin, run, approval)
        with closing(sqlite3.connect(Path(database).resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
            db.execute('BEGIN')
            origin = _origin(db, admin, run, repo)
            entry = _grant(db, admin, run, repo, approval['revision'], binding)
            _history(db, admin, run, approval, entry, *origin)
    except (sqlite3.Error, OSError, TypeError, ValueError, RecursionError):
        raise RuntimeError('Unable to verify dispatch storage') from None
    return True
