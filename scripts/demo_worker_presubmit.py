# SPDX-License-Identifier: GPL-3.0-or-later
"""Check the reviewed rework in an ordinary sandbox before human approval."""
from calendar import timegm
from copy import deepcopy
from hashlib import sha256
import json
import re
from textwrap import indent
import time

from demo_worker_verify import ID, WORKFLOW, read_attempts, require, same_json


PATH = '.github/workflows/rework.yml'
SCRIPT = r'''set -eu
python3 -I - 2>/dev/null <<'PY'
import os, re, resource, socket, subprocess
from pathlib import Path

def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()

assert set(os.environ) <= {'PATH', 'PWD', 'OLDPWD', 'HOME', 'LANG', 'LC_CTYPE', 'SHLVL', '_', 'JEWEL_JOB_ATTEMPT'}
assert os.environ['HOME'] == '/tmp' and os.environ['JEWEL_JOB_ATTEMPT'] == '1'
assert os.getuid() == os.geteuid() == os.getgid() == os.getegid() == 65534
assert resource.getrlimit(resource.RLIMIT_NPROC) == (256, 256)
assert [name for _, name in socket.if_nameindex()] == ['lo']
assert not os.access('/', os.W_OK)
assert not any(os.path.lexists(p) for p in ('/home', '/run', '/proc', '/tmp/.git-credentials',
                                           '/tmp/.config/git/credentials', '/tmp/.netrc', '/tmp/.ssh'))
assert os.getcwd() == os.environ['PWD'] == git('rev-parse', '--show-toplevel') == '/work/repo'
assert git('remote') == 'origin'
assert re.fullmatch(r'http://10\.0\.2\.2:[0-9]+/git/acme/e2e-api\.git', git('remote', 'get-url', '--all', 'origin'))
assert not re.search('credential|extraheader|pushurl|askpass', git('config', '--name-only', '--list'), re.I)
assert git('rev-parse', '--abbrev-ref', 'HEAD') == 'HEAD' and not git('status', '--porcelain')
source = git('rev-parse', 'HEAD')
ref, = git('for-each-ref', '--format=%(refname)', 'refs/remotes/origin/agent/').splitlines()
assert re.fullmatch(r'refs/remotes/origin/agent/[0-9a-f-]{36}', ref) and git('rev-parse', ref) == source
first, = git('show', '-s', '--format=%P', source).split()
base, = git('show', '-s', '--format=%P', first).split()
assert not git('show', '-s', '--format=%P', base)
assert all(re.fullmatch('[0-9a-f]{40}', oid) for oid in (base, first, source))
assert git('diff', '--name-status', base, first) == 'A\thealth.md'
assert git('diff', '--name-status', first, source) == 'M\thealth.md'
assert all(p.is_file() and not p.is_symlink() for p in map(Path, ('health.py', 'health.md')))
service = Path('health.py').read_bytes()
assert b'/healthz' in service and b'application/json' in service
assert all(git('ls-tree', oid, '--', 'health.md').startswith('100644 blob ') for oid in (first, source))
assert subprocess.check_output(['git', 'show', first + ':health.md']) == b'GET /healthz returns data.\n'
doc = Path('health.md').read_bytes()
assert doc == subprocess.check_output(['git', 'show', source + ':health.md']) == b'GET /healthz returns JSON.\n'
print('worker-presubmit-ok', base, first, source)
print(f'JEWEL_PREVIEW_HTML <main><h1>Health</h1><p>{doc.decode().strip()}</p><code>{source}</code></main>')
PY
'''


def workflow() -> str:
    return '''name: Check reworked health documentation
on: pull_request
jobs:
  rework:
    runs-on: linux
    steps:
      - uses: actions/checkout@v7
      - run: |
''' + indent(SCRIPT, ' ' * 10)


def _seconds(value):
    # SQLite CURRENT_TIMESTAMP is UTC. Never include an invalid response value in an error.
    try:
        return timegm(time.strptime(value, '%Y-%m-%d %H:%M:%S'))
    except (TypeError, ValueError, OverflowError):
        raise RuntimeError('Invalid presubmit timestamp') from None


def _queued(page, revision, run, ids):
    rows = page['items']
    require(isinstance(rows, list) and len(rows) == 1
            and same_json(page, dict(revision, workflow=PATH, items=rows)), 'wrong presubmit dispatch')
    job = rows[0]
    batch = job['job_key'].partition(':')[0]
    require(ID.fullmatch(batch) and ID.fullmatch(job['id']) and len(ids | {batch, job['id']}) == len(ids) + 2,
            'invalid presubmit job or batch')
    commands = [['__jewel_checkout__', 'agent/' + run, '', 'pinned'],
                ['git', 'checkout', '--detach', revision['source_oid']], ['sh', '-c', SCRIPT]]
    plan = dict(needs=[], matrix={}, commands=commands, env={}, step_env=[{}, {}, {}], required_labels=['linux'])
    fields = {key: job[key] for key in plan}
    require(all(isinstance(value, str) for value in fields.values())
            and same_json({k: json.loads(v) for k, v in fields.items()}, plan), 'wrong presubmit plan')
    deadline = job['workflow_deadline']
    expected = dict(fields, id=job['id'], run_id=run, job_key=batch + ':rework', workflow_name=PATH,
                    trust_level='presubmit', state='queued', state_version=0, attempts=0, max_attempts=3,
                    runner_server_id=None, error=None, timeout_minutes=30, workflow_deadline=deadline,
                    attempt_deadline=None, created_at=job['created_at'], started_at=None, finished_at=None)
    # The workflow deadline is sampled immediately before inserting the job.
    require(same_json(job, expected) and type(deadline) is int
            and 0 <= _seconds(job['created_at']) + 360 * 60 - deadline <= 1, 'unexpected initial presubmit state')
    return job


def _wait(api, queued, runner):
    deadline = time.monotonic() + 120
    expected = queued
    while time.monotonic() < deadline:
        job = api('jobs/' + queued['id'])
        if time.monotonic() >= deadline:
            break
        state = job['state']
        require(state in ('queued', 'running', 'succeeded'), 'presubmit stopped')
        if state != 'queued' and expected['state'] == 'queued':
            started = _seconds(job['started_at'])
            require(started >= _seconds(queued['created_at']), 'presubmit started before dispatch')
            limit = min(queued['workflow_deadline'], started + queued['timeout_minutes'] * 60)
            expected = dict(queued, state='running', state_version=1, attempts=1, runner_server_id=runner,
                            started_at=job['started_at'], attempt_deadline=limit)
        if state == 'succeeded':
            require(_seconds(expected['started_at']) <= _seconds(job['finished_at']) < expected['attempt_deadline'],
                    'invalid presubmit execution times')
            expected = dict(expected, state='succeeded', state_version=2, finished_at=job['finished_at'])
        require(same_json(job, expected), 'presubmit plan or assignment changed')
        if state == 'succeeded':
            return job
        time.sleep(1)
    raise TimeoutError('Presubmit timed out')


def _history(api, jobs, job, pair):
    require(same_json(api(jobs), dict(items=[job])), 'unexpected run jobs before approval')
    # Only compact history includes the PR association and trusted membership.
    summary = {k: v for k, v in job.items() if k not in ('commands', 'env', 'step_env', 'required_labels')}
    summary.update(merge_oid=None, dispatch_oid=None, run_oid=None, schedule_oid=None, scheduled_at=None,
                   check_pr_id=pair['pr_id'], check_source_oid=pair['source_oid'], check_target_oid=pair['target_oid'])
    grant = dict(branch='main', revision=pair['target_oid'], path=WORKFLOW, revoked=False, attached=False)
    expected = dict(items=[summary], counts={'presubmit': 1}, queued=False, workers=[job['runner_server_id']],
                    newer=False, older=False, missing=False, workflow_grant=grant)
    require(same_json(api(jobs + '?limit=1'), expected), 'wrong presubmit history or grant')


def _evidence(api, job, pair, first):
    path = 'jobs/' + job['id']
    attempts = read_attempts(api, {'linux': job})['linux']
    logs = api(path + '/logs')
    rows = logs['items']
    require(isinstance(rows, list) and logs.keys() == {'items'}, 'invalid presubmit log page')
    previous, finished = _seconds(job['started_at']), _seconds(job['finished_at'])
    for i, row in enumerate(rows):
        stream, content, created = row['stream'], row['content'], row['created_at']
        expected = dict(job_id=job['id'], attempt=1, sequence=i, stream=stream, content=content, created_at=created)
        timestamp = _seconds(created)
        require(same_json(row, expected) and stream in ('stdout', 'stderr') and isinstance(content, str) and content
                and previous <= timestamp <= finished, 'invalid presubmit log segment')
        previous = timestamp
    stdout = ''.join(row['content'] for row in rows if row['stream'] == 'stdout')
    stderr = ''.join(row['content'] for row in rows if row['stream'] == 'stderr')
    source = pair['source_oid']
    proof = f"worker-presubmit-ok {pair['target_oid']} {first} {source}\n"
    html = f'<main><h1>Health</h1><p>GET /healthz returns JSON.</p><code>{source}</code></main>'
    require(stdout == proof + 'JEWEL_PREVIEW_HTML ' + html + '\n', 'unexpected presubmit proof or preview')
    require(not re.search(r'(?i)authorization|bearer |https?://|\[REDACTED\]|REPORT_KEY|jewel-mask-probe|'
                          r'worker-presubmit-ok|JEWEL_PREVIEW_HTML', stderr), 'unsafe presubmit diagnostic')
    # Git can abbreviate its detached checkout diagnostic. A conflicting head invalidates the proof.
    heads = re.findall(r'^HEAD is now at (\S+)', stderr, re.M)
    require(not heads or (len(heads) == 1 and len(heads[0]) >= 7 and source.startswith(heads[0])),
            'conflicting checkout diagnostic')
    preview = api(path + '/check-preview')
    require(same_json(preview, dict(pair, job_id=job['id'], run_id=job['run_id'], state_version=2,
                                    attempt=1, html=html)), 'wrong presubmit preview')
    return deepcopy(dict(job=job, attempts=attempts, logs=logs, preview=preview))


def check(api, run, pr, pins, first, runners, start_check):
    """Reject the stale source, dispatch the reviewed pair once and retain its receipts."""
    pr_id = pr.removeprefix('pull-requests/')
    ids = {run, pr_id, *runners.values()}
    require(pr == 'pull-requests/' + pr_id and runners.keys() == {'linux', 'secondary', 'report'}
            and len(ids) == 5 and all(ID.fullmatch(i) for i in ids), 'invalid presubmit identifiers')
    oids = {pins['source_oid'], pins['target_oid'], first}
    require(pins.keys() == {'source_oid', 'target_oid', 'expected_revision'}
            and type(pins['expected_revision']) is int and pins['expected_revision'] >= 0
            and len(oids) == 3 and all(re.fullmatch('[0-9a-f]{40}', oid) for oid in oids), 'invalid presubmit pins')
    pair = dict(pr_id=pr_id, source_oid=pins['source_oid'], target_oid=pins['target_oid'])
    revision = dict(pair, edit_revision=pins['expected_revision'])
    checks, jobs = pr + '/checks', f'runs/{run}/jobs'
    definitions = [dict(path=WORKFLOW, matches=False, reason='event_mismatch'),
                   dict(path=PATH, matches=True, reason=None, jobs=1, digest=sha256(workflow().encode()).hexdigest())]
    empty = dict(revision, dispatch='available', discovery_pending=False, workflow_changed=False,
                 workflows=definitions, items=[])
    require(same_json(api(checks), empty) and api(jobs) == {'items': []}, 'unexpected existing check or job')
    body = dict(pins, path=PATH)
    stale = api(checks, dict(body, source_oid=first), 409)
    reason = 'invalid run transition: pull request revision changed'
    require(same_json(stale, dict(code='invalid_transition', message=reason, error=reason, details={'http_status': 409})),
            'wrong stale check conflict')
    # The PR view filters out jobs for an old pair. Check the entire Run as well.
    require(api(jobs) == {'items': []} and same_json(api(checks), empty), 'stale check changed the queue')
    try:
        queued = _queued(start_check(run, deepcopy(empty)), revision, run, ids)
    except Exception:
        # The browser, logout or audit can fail after the job became durable.
        api(checks)
        api(jobs)
        raise
    job = _wait(api, queued, runners['linux'])
    result = dict(job_id=job['id'], run_id=run, path=PATH, instance='rework', state='succeeded',
                  attempts=1, finished_at=job['finished_at'])
    require(same_json(api(checks), dict(empty, items=[result])), 'wrong presubmit result')
    _history(api, jobs, job, pair)
    return _evidence(api, job, pair, first)


def recheck(api, receipt):
    """Replay the saved job endpoints after merge, independently of PR discovery."""
    job_id = receipt['job']['id']
    require(ID.fullmatch(job_id), 'invalid saved presubmit job')
    path = 'jobs/' + job_id
    current = dict(job=api(path), attempts=api(path + '/attempts'), logs=api(path + '/logs'),
                   preview=api(path + '/check-preview'))
    require(same_json(current, receipt), 'presubmit evidence changed after merge')
