# SPDX-License-Identifier: GPL-3.0-or-later
"""Independent HTTP receipts for the disposable three-worker merge demo."""
from calendar import timegm
import hmac
import json
import re
import sys
import time


WORKFLOW = '.github/workflows/ci.yml'
LABELS = {'linux': 'linux', 'secondary': 'secondary', 'report': 'linux'}
WORKERS = {'linux': 'worker-a', 'secondary': 'worker-d', 'report': 'trusted-c'}
ID = re.compile('[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}')
MASK_CANARY = 'jewel-mask-probe'

# Keep the injected value out of Git's environment, argv, files and both streams.
# Only the public step variable exercises the controller's streaming redactor.
PROBE = r'''set -eu
python3 -I - LABEL 2>/dev/null <<'PY'
import hmac, os, re, resource, socket, subprocess, sys, time
from pathlib import Path

def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()

label = sys.argv[1]
key = os.environ.pop('REPORT_KEY', None)
canary = os.environ.pop('MASK_CANARY', None)
if label == 'report':
    assert key and re.fullmatch('[0-9a-fA-F]{64}', key) and canary == 'CANARY_VALUE'
else:
    assert key is None and canary is None
assert set(os.environ) <= {'PATH', 'PWD', 'OLDPWD', 'HOME', 'LANG', 'LC_CTYPE', 'SHLVL', '_', 'JEWEL_JOB_ATTEMPT'}
assert os.getuid() == os.geteuid() == os.getgid() == os.getegid() == 65534
assert os.environ['HOME'] == '/tmp' and os.environ['JEWEL_JOB_ATTEMPT'] == '1'
assert os.getcwd() == os.environ['PWD'] == git('rev-parse', '--show-toplevel') == '/work/repo'
assert resource.getrlimit(resource.RLIMIT_NPROC) == (256, 256)
assert [name for _, name in socket.if_nameindex()] == ['lo']
assert not any(os.path.lexists(p) for p in ('/home', '/run', '/proc', '/tmp/.git-credentials',
                                           '/tmp/.config/git/credentials', '/tmp/.netrc', '/tmp/.ssh'))
assert git('remote') == 'origin'
assert re.fullmatch(r'http://[a-zA-Z0-9.-]+:[0-9]+/git/acme/e2e-api\.git', git('remote', 'get-url', '--all', 'origin'))
assert not re.search('credential|extraheader|pushurl|askpass', git('config', '--name-only', '--list'), re.I)
assert git('rev-parse', '--abbrev-ref', 'HEAD') == 'HEAD'
head = git('rev-parse', 'HEAD')
base, source = git('show', '-s', '--format=%P', 'HEAD').split()
assert base != source and git('rev-parse', 'HEAD^{tree}') == git('rev-parse', source + '^{tree}')
assert head == git('rev-parse', 'refs/remotes/origin/main') and not git('status', '--porcelain')
assert git('diff', '--name-status', base, head) == 'A\thealth.md'
assert git('ls-files', '--', 'health.py', 'health.md').splitlines() == ['health.md', 'health.py']
assert all(p.is_file() and not p.is_symlink() for p in map(Path, ('health.py', 'health.md')))
assert b'/healthz' in Path('health.py').read_bytes() and Path('health.md').read_bytes() == b'GET /healthz returns JSON.\n'
proof = f'worker-sandbox-ok {label} {base} {head}'
print(proof)
if label == 'report':
    print('injected', hmac.digest(key.encode(), proof.encode(), 'sha256').hex())
    print('mask', canary[:6], end='', flush=True)
    time.sleep(.7)
    print(canary[6:])
PY
'''


def script(label) -> str:
    if label not in LABELS:
        raise ValueError('Unknown worker job')
    return PROBE.replace('LABEL', label).replace('CANARY_VALUE', MASK_CANARY)


def require(ok, reason):
    if not ok:
        raise RuntimeError('Worker verification: ' + reason)


def wait_jobs(api, path):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        result = api(path)
        discovery, rows = result.get('post_merge_discovery'), result['items']
        require(discovery in ('pending', 'matched'), 'merge discovery failed')
        for job in rows:
            if job['state'] in ('failed', 'skipped', 'cancelled') or job['error'] is not None:
                label = job['job_key'].partition(':')[2]
                if label in LABELS:
                    print('Worker job failed:', label, file=sys.stderr)
        require(all(j['state'] in ('queued', 'running', 'succeeded') and j['error'] is None for j in rows),
                'job failed, skipped or retried')
        if discovery == 'matched':
            require(len(rows) == 3 and len({j['id'] for j in rows}) == 3, 'expected three distinct jobs')
            if all(j['state'] == 'succeeded' for j in rows):
                return result
        time.sleep(1)
    raise TimeoutError('Worker verification: merge jobs timed out')


def check_plan(rows, run, merge, runners):
    batch = rows[0]['job_key'].partition(':')[0]
    jobs = {j['job_key'].partition(':')[2]: j for j in rows}
    require(ID.fullmatch(batch) and jobs.keys() == LABELS.keys(), 'unexpected job keys')
    for label, job in jobs.items():
        report = label == 'report'
        needs = [batch + ':linux', batch + ':secondary'] if report else []
        commands = [['__jewel_checkout__', 'main', '', 'pinned'], ['git', 'checkout', '--detach', merge],
                    ['sh', '-c', script(label)]]
        require(ID.fullmatch(job['id']) and job['run_id'] == run and job['workflow_name'] == WORKFLOW
                and job['job_key'] == batch + ':' + label and job['merge_oid'] == merge
                and job.keys().isdisjoint(('trusted', 'dispatch_oid', 'run_oid', 'schedule_oid', 'scheduled_at',
                                           'push_oid', 'push_branch'))
                and job['trust_level'] == 'postsubmit' and json.loads(job['matrix']) == {}
                and json.loads(job['needs']) == needs and json.loads(job['required_labels']) == [LABELS[label]]
                and json.loads(job['commands']) == commands and json.loads(job['env']) == {}
                and json.loads(job['step_env']) == [{}, {}, {'MASK_CANARY': MASK_CANARY} if report else {}],
                'unexpected pinned plan for ' + label)
        require(job['runner_server_id'] == runners[label]
                and type(job['attempts']) is int and job['attempts'] == 1
                and type(job['state_version']) is int and job['state_version'] == 2
                and job['created_at'] and job['created_at'] <= job['started_at'] <= job['finished_at']
                and (report or job['finished_at'] <= jobs['report']['started_at']), 'unexpected execution for ' + label)
    return jobs


def check_history(page, jobs, base, runners):
    # Only compact history carries the actual grant and trusted job membership.
    require(page['post_merge_discovery'] == 'matched' and page['workflow_grant'] == dict(
        branch='main', revision=base, path=WORKFLOW, attached=True, revoked=False), 'wrong merge grant')
    require(page['counts'] == {'postsubmit': 3} and page['workers'] == sorted(runners.values())
            and all(page[k] is False for k in ('missing', 'older', 'newer', 'queued')), 'incomplete job history')
    expected = {}
    for label, job in jobs.items():
        summary = {k: v for k, v in job.items() if k not in ('commands', 'env', 'step_env', 'required_labels')}
        summary.update(dispatch_oid=None, run_oid=None, schedule_oid=None, scheduled_at=None)
        if label == 'report':
            summary['trusted'] = True
        expected[job['id']] = summary
    require(len(page['items']) == 3 and {j['id']: j for j in page['items']} == expected
            and [j['id'] for j in page['items'] if j.get('trusted') is True] == [jobs['report']['id']],
            'history differs from saved jobs or trusted membership')


def read_attempts(request, jobs):
    receipts = {}
    for label, job in jobs.items():
        page = request('jobs/' + job['id'] + '/attempts')
        rows = page.get('items')
        require(isinstance(rows, list) and len(rows) == 1 and isinstance(rows[0], dict),
                'expected one assignment for ' + label)
        row = rows[0]
        claimed, ended = row.get('claimed_at'), row.get('ended_at')
        # SQLite CURRENT_TIMESTAMP is UTC. Adjacent statements can straddle a second boundary.
        started, finished = (timegm(time.strptime(job[key], '%Y-%m-%d %H:%M:%S'))
                             for key in ('started_at', 'finished_at'))
        require(all(type(n) is int for n in (page.get('state_version'), page.get('attempts'),
                                             row.get('attempt'), claimed, ended))
                and claimed <= ended and abs(claimed - started) <= 1 and abs(ended - finished) <= 1,
                'invalid assignment numbers or times for ' + label)
        expected = dict(attempt=1, server_id=job['runner_server_id'], name=WORKERS[label],
                        role='trusted' if label == 'report' else 'worker', claimed_at=claimed,
                        ended_at=ended, state='succeeded')
        require(page == dict(job_id=job['id'], run_id=job['run_id'], state_version=job['state_version'],
                             attempts=job['attempts'], items=[expected]), 'unexpected assignment for ' + label)
        receipts[label] = page
    return receipts


def check_logs(rows, job_id, label, base, merge, secret, attempt):
    require(all(isinstance(row, dict) and type(row.get('attempt')) is int and row['attempt'] == attempt
                for row in rows),
            'invalid log attempt for ' + label)
    require(all(row['job_id'] == job_id and row['sequence'] == i and row['content']
                and row['stream'] in ('stdout', 'stderr') for i, row in enumerate(rows)), 'invalid log sequence')
    stdout = ''.join(row['content'] for row in rows if row['stream'] == 'stdout')
    stderr = ''.join(row['content'] for row in rows if row['stream'] == 'stderr')
    proof = f'worker-sandbox-ok {label} {base} {merge}'
    expected = proof + '\n'
    if label == 'report':
        mac = hmac.digest(secret.encode(), proof.encode(), 'sha256').hex()
        expected += f'injected {mac}\nmask [REDACTED]\n'
    require(hmac.compare_digest(stdout.encode(), expected.encode()), 'unexpected sandbox proof for ' + label)
    require(not re.search(r'(?i)authorization:|bearer |https?://[^/\s]+@|\[REDACTED\]|worker-sandbox-ok|REPORT_KEY', stderr),
            'unexpected diagnostic output')
    for text in (stdout + stderr, ''.join(row['content'] for row in rows)):
        require(MASK_CANARY not in text and not any(secret[i:i + 14] in text for i in range(len(secret) - 13)),
                'unmasked log data')


def verify(api, run, base, merge, runners, secret):
    """Read the merged run, then attempt exactly one forbidden runner selection."""
    ids = {run, *runners.values()}
    require(runners.keys() == LABELS.keys() and len(ids) == 4 and all(ID.fullmatch(i) for i in ids)
            and base != merge and all(re.fullmatch('[0-9a-f]{40}', oid) for oid in (base, merge))
            and re.fullmatch('[0-9a-fA-F]{64}', secret), 'invalid fixture identifiers')

    def request(path, body=None, status=200):
        result = api(path, body, status)
        require(isinstance(result, dict) and secret not in json.dumps(result), 'unsafe response')
        return result

    path = f'runs/{run}/jobs'
    full = wait_jobs(request, path)
    jobs = check_plan(full['items'], run, merge, runners)
    page = request(path + '?limit=3')
    check_history(page, jobs, base, runners)
    detail = request('runs/' + run)
    require(detail['id'] == run and detail['state'] == 'Merged' and ID.fullmatch(detail['task_id']), 'wrong run')
    task = request('tasks/' + detail['task_id'])
    repo, = [r for r in request('repositories')['items'] if r['id'] == task['repository_id']]
    require(task['id'] == detail['task_id'] and repo['owner'] == 'acme' and repo['name'] == 'e2e-api'
            and repo['visibility'] == 'private' and repo['default_branch'] == 'main', 'wrong private repository')
    # The preview reads today's main (merge); the stored approval above names its first parent (base).
    preview = request(f'runs/{run}/workflow-grant')
    binding, = preview['items'][0]['bindings']
    require(ID.fullmatch(binding['revision']) and preview == dict(branch='main', revision=merge, items=[dict(
        path=WORKFLOW, bindings=[dict(job='report', env='REPORT_KEY', name='REPORT_KEY', kind='secret',
                                     scope='repository:' + repo['id'], revision=binding['revision'])])]),
        'wrong repository binding or main revision')
    logs = {}
    for label, job in jobs.items():
        endpoint = 'jobs/' + job['id']
        require(request(endpoint) == job, 'job detail changed')
        logs[endpoint] = request(endpoint + '/logs')
        check_logs(logs[endpoint]['items'], job['id'], label, base, merge, secret, job['attempts'])

    actor = request('auth/me').get('identity')
    require(isinstance(actor, dict) and actor.get('is_superadmin') is True
            and isinstance(actor.get('user'), dict) and actor['user'].get('kind') == 'human',
            'expected a human superadministrator session')
    attempts = read_attempts(request, jobs)

    # An unknown server also returns 404. Use the ID proven by the trusted execution above.
    denied = request(path, dict(workflow='jobs:\n  denied:\n    runs-on: linux\n    steps: [{run: "true"}]\n',
                                runner_server_id=runners['report']), 404)
    require(denied['code'] == 'record_not_found' and denied['details'] == {'http_status': 404},
            'ordinary job could select the trusted worker')
    require(read_attempts(request, jobs) == attempts, 'job assignments changed')
    require(request(path) == full and request(path + '?limit=3') == page
            and request(f'runs/{run}/workflow-grant') == preview, 'jobs, grant or revision changed')
    for label, job in jobs.items():
        endpoint = 'jobs/' + job['id']
        require(request(endpoint) == job, 'job or log readback changed')
        readback = request(endpoint + '/logs')
        # Equality alone would accept true or 1.0 in place of the recorded claim number.
        check_logs(readback['items'], job['id'], label, base, merge, secret, attempts[label]['items'][0]['attempt'])
        require(readback == logs[endpoint], 'job or log readback changed')
