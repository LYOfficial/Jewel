# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise workflow admission over loopback HTTP with a disposable Jewel server.

SQLite supplies the worker capabilities, live attempts and legacy graph IDs.
There is no worker key: admitted jobs fail locally before SSH. This tests real
claims, cancellation, scheduling and receipts. No remote command runs.
"""
from contextlib import closing
import os
from pathlib import Path
import runpy
import sqlite3
import subprocess
import time
from unittest.mock import patch


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']
BASE = '[probes]\ninterval_seconds=0\n'
LIMIT = BASE + '[jobs]\nmax_parallel_per_workflow=1\n'
ZERO = BASE + '[jobs]\nmax_parallel_per_workflow=0\n'


def reserve(db):
    with db:
        db.execute("""INSERT OR REPLACE INTO scheduler_leases(name,holder,expires_at)
                      VALUES('jobs','workflow-test',datetime('now','+5 minutes'))""")


def release(db):
    with db:
        deleted = db.execute("DELETE FROM scheduler_leases WHERE name='jobs' AND holder='workflow-test'")
        assert deleted.rowcount == 1


def restart_with_env_limit():
    # instance() strips inherited JEWEL_* variables. Add only this override to
    # the next real child, leaving the fixture's saved environment unchanged.
    launch = subprocess.Popen

    def serve(args, *, env, **kwargs):
        assert args == [fixture['JEWEL'], 'serve'] and 'JEWEL_SSH_PRIVATE_KEY' not in env
        return launch(args, env=dict(env, JEWEL_JOBS_MAX_PARALLEL_PER_WORKFLOW='1'), **kwargs)

    with patch.object(subprocess, 'Popen', serve):
        fixture['Provider'].restart()


def prepare(db, admin):
    api('repositories', dict(owner='admin', name='jobs'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='jobs', title='Parallelism'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    path = f'runs/{run}/jobs'

    def enqueue(*keys):
        workflow = 'name: SameName\njobs:\n' + ''.join(
            f'  {key}:\n    steps: [{{run: echo fixture}}]\n' for key in keys)
        rows = api(path, dict(workflow=workflow), admin, 201)['items']
        assert {j['job_key'] for j in rows} == set(keys)
        assert all(j['workflow_name'] == 'SameName' and j['state'] == 'queued' for j in rows)

    # No worker yet. Restart under the reserved lease to fence any scheduler
    # pass already in flight when we acquired it. Keep a full dispatch page
    # of older, capped jobs in front of the independent batch.
    reserve(db)
    enqueue('holder', 'manual', 'omitted', 'zero', *(f'wait{i}' for i in range(16)))
    enqueue('other', 'background')
    enqueue('legacyholder', 'legacy', 'legacybackground')
    fixture['Provider'].restart()
    with db:
        db.execute("""INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,capacity)
                      VALUES('worker','fixture','127.0.0.1',0,'runner','worker','test','ready',1,4)""")
        db.execute("""INSERT INTO server_probes(server_id,last_probe)
                      VALUES('worker','{"node":{"job_sandbox":1,"job_deadline":1}}')""")
        # Make the first missing-key failure terminal so retries cannot race reads.
        db.execute('UPDATE jobs SET max_attempts=1 WHERE run_id=?', (run,))
        db.execute("UPDATE jobs SET graph_id=NULL WHERE run_id=? AND job_key LIKE 'legacy%'", (run,))
        db.execute("""UPDATE jobs SET state='running',runner_server_id='worker',attempts=1,
                      started_at=CURRENT_TIMESTAMP,heartbeat_at=CURRENT_TIMESTAMP,
                      attempt_deadline=min(workflow_deadline,unixepoch()+timeout_minutes*60)
                      WHERE run_id=? AND job_key IN ('holder','legacyholder')""", (run,))
    graphs = dict(db.execute('SELECT job_key,graph_id FROM jobs WHERE run_id=?', (run,)))
    assert graphs['legacyholder'] is graphs['legacy'] is graphs['legacybackground'] is None
    assert graphs['other'] == graphs['background'] and graphs['other']
    assert graphs['holder'] and graphs['holder'] != graphs['other']
    siblings = graphs.keys() - {'holder', 'other', 'background', 'legacyholder', 'legacy', 'legacybackground'}
    assert all(graphs[k] == graphs['holder'] for k in siblings)
    return path, siblings


def exercise(directory, admin, db):
    db.execute('PRAGMA foreign_keys=ON')
    path, siblings = prepare(db, admin)
    config = directory / 'fixture.toml'

    def jobs():
        return {j['job_key']: j for j in api(path, token=admin)['items']}

    initial = jobs()
    holder = initial['holder']
    receipts = {}

    def assignments(job):
        url = 'jobs/' + job['id'] + '/attempts'
        data = api(url, token=admin)
        assert data == dict(job_id=job['id'], run_id=job['run_id'], state_version=job['state_version'],
                            attempts=job['attempts'], items=data['items'])
        if url in receipts:
            assert receipts[url] == data
        return data['items']

    # The synthetic in-flight rows have no historical claim snapshot. In
    # particular, the current worker name cannot fill in an earlier attempt.
    assert assignments(holder) == assignments(initial['legacyholder']) == []

    def artifacts(key):
        return api(f"jobs/{initial[key]['id']}/artifacts", token=admin)

    full = dict(items=[], workflow_usage=dict(running=1, parallel_limit=1))
    assert artifacts('manual') == full
    assert artifacts('other') == dict(items=[], workflow_usage=dict(running=0, parallel_limit=1))
    assert artifacts('legacyholder') == dict(items=[])
    assert holder['state'] == initial['legacyholder']['state'] == 'running'
    assert all(initial[k]['state'] == 'queued' and initial[k]['attempts'] == 0 for k in siblings)

    def audit(job):
        return db.execute("""SELECT json_extract(event,'$.attempt'),json_extract(event,'$.state_version')
                             FROM audit_log WHERE json_extract(event,'$.kind')='job.execute'
                             AND json_extract(event,'$.job_id')=?""", (job['id'],)).fetchall()

    def check_attempt(current, manual):
        before = initial[current['job_key']]
        assert current['id'] == before['id'] and current['runner_server_id'] == 'worker'
        assert current['state'] == 'failed' and current['attempts'] == 1
        assert current['state_version'] == before['state_version'] + 2  # claim and finish
        row, = assignments(current)
        key = current['job_key']
        expected = dict(attempt=1, server_id='worker', name='fixture', role='worker', state='failed',
                        claimed_at=row['claimed_at'], ended_at=row['ended_at'])
        if key not in ('other', 'omitted'):
            expected['cross_region'] = key in ('background', 'legacybackground', 'manual') or key.startswith('wait')
            assert row['cross_region'] is expected['cross_region']
        assert row == expected
        assert type(row['claimed_at']) is type(row['ended_at']) is int and 0 < row['claimed_at'] <= row['ended_at']
        url = 'jobs/' + current['id'] + '/attempts'
        receipts[url] = api(url, token=admin)
        assert receipts[url]['items'] == [row]
        if manual:
            assert current['error'] == 'manual execution interrupted'
            assert audit(current) == [(1, before['state_version'] + 1)]
        else:
            assert 'JEWEL_SSH_PRIVATE_KEY' in current['error'] and not audit(current)

    def execute(key, *, blocked=False, token=admin):
        before = initial[key]
        url = 'jobs/' + before['id']
        request = dict(expected_version=before['state_version'], argv=['true'])
        response = api(url + '/execute', request, token, 409 if blocked else 502)
        current = api(url, token=admin)
        if blocked:
            assert response['code'] == response['error'] == 'job_not_claimable'
            assert current == before, (key, current['state'], current['attempts'], current['state_version'])
            assert not audit(before), key
            assert assignments(current) == []
        else:
            assert response['code'] == 'job_execution_interrupted'
            check_attempt(current, manual=True)

    def wait_for_scheduler(keys):
        deadline = time.monotonic() + 15
        while True:
            rows = jobs()
            for key in keys:
                if rows[key]['state'] == 'failed':
                    check_attempt(rows[key], manual=False)
                    return rows
            if time.monotonic() >= deadline:
                raise TimeoutError({k: (rows[k]['state'], rows[k]['attempts']) for k in keys})
            time.sleep(.1)

    execute('manual', blocked=True)
    execute('other')
    with db:
        db.execute("""INSERT INTO servers(id,name,host,port,user,role,region)
                      VALUES('target','deployment','127.0.0.1',2222,'runner','deploy',' TeST ')""")
        db.execute("INSERT INTO run_releases(run_id,server_id,config_digest,phase) VALUES(?,'target','fixture','finished')",
                   (holder['run_id'],))

    def region(value):
        with db:
            assert db.execute("UPDATE servers SET region=? WHERE id='target'", (value,)).rowcount == 1

    execute('legacy')
    execute('manual', blocked=True, token=fixture['STATIC'])
    region('elsewhere')
    release(db)
    wait_for_scheduler(['background'])
    observed = wait_for_scheduler(['legacybackground'])
    assert observed['holder'] == holder and observed['legacyholder'] == initial['legacyholder']
    for key in siblings:
        assert observed[key] == initial[key], key
    print('Limit 1: manual 409, unchanged queue, independent same-name batch and NULL graph claims OK')

    reserve(db)
    for key, text in [('omitted', BASE), ('zero', ZERO)]:
        region('   ' if key == 'omitted' else 'TEST')
        config.write_text(text, encoding='utf8')
        fixture['Provider'].restart()
        assert jobs()['holder'] == holder
        assert artifacts('manual') == dict(items=[])
        execute(key)
    region('elsewhere')
    restart_with_env_limit()  # overrides zero in TOML
    assert jobs()['holder'] == holder
    execute('manual', blocked=True)
    assert artifacts('manual') == full
    stopped = api('jobs/' + holder['id'] + '/cancel', dict(expected_version=holder['state_version']), admin)
    assert stopped['state'] == 'cancelled' and stopped['state_version'] == holder['state_version'] + 1
    assert artifacts('manual') == dict(items=[], workflow_usage=dict(running=0, parallel_limit=1))
    execute('manual')  # exact same request and version as the rejected claims
    release(db)
    observed = wait_for_scheduler([k for k in siblings if k.startswith('wait')])
    assert observed['holder'] == stopped and observed['legacyholder'] == initial['legacyholder']
    assert not db.execute('PRAGMA foreign_key_check').fetchall()
    print('Default, explicit zero, environment override, cancellation, manual and scheduler resumption OK (no SSH)')
    return receipts


if __name__ == '__main__':
    with (patch.dict(os.environ, NO_PROXY='127.0.0.1', no_proxy='127.0.0.1'),
          fixture['instance'](config_text=LIMIT) as (directory, admin, _)):
        with closing(sqlite3.connect(directory / 'jewel.db', timeout=10)) as db:
            receipts = exercise(directory, admin, db)
        restored = fixture['Provider'].restore_fresh()
        with closing(sqlite3.connect(restored / 'jewel.db', timeout=10)) as db:
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            with db:
                assert db.execute("UPDATE servers SET name='renamed',region='elsewhere' WHERE id='worker'").rowcount == 1
        assert receipts and all(api(path, token=admin) == data for path, data in receipts.items())
        print('Job assignments: manual and scheduler, no claim on 409, offline restore, rename and claim-time regions OK')
    assert not directory.exists()
