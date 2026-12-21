# SPDX-License-Identifier: GPL-3.0-or-later
"""Independent HTTP receipts for the disposable three-worker merge demo."""
from calendar import timegm
import hmac
import json
import re
import sys
import time


WORKFLOW = '.github/workflows/ci.yml'
REWORK = '.github/workflows/rework.yml'
LABELS = {'linux': 'linux', 'secondary': 'secondary', 'report': 'linux'}
WORKERS = {'linux': 'worker-a', 'secondary': 'worker-d', 'report': 'trusted-c'}
ID = re.compile('[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}')
OTHER_ORIGINS = ('trusted', 'dispatch_oid', 'run_oid', 'schedule_oid', 'scheduled_at', 'push_oid', 'push_branch',
                 'check_pr_id', 'check_source_oid', 'check_target_oid')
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
first, = git('show', '-s', '--format=%P', source).split()
assert git('show', '-s', '--format=%P', first) == base
assert git('diff', '--name-status', base, first) == 'A\thealth.md'
assert git('diff', '--name-status', first, source) == 'M\thealth.md'
assert subprocess.check_output(['git', 'show', first + ':health.md']) == b'GET /healthz returns data.\n'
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


def same_json(left, right):
    # Python equality treats true, 1 and 1.0 as interchangeable.
    return json.dumps(left, sort_keys=True) == json.dumps(right, sort_keys=True)


def check_presubmit(job, run, base, merge, runner):
    batch, _, key = job['job_key'].partition(':')
    require(ID.fullmatch(job['id']) and job['run_id'] == run and job['workflow_name'] == REWORK
            and ID.fullmatch(batch) and key == 'rework'
            and job['trust_level'] == 'presubmit' and job['runner_server_id'] == runner
            and job['state'] == 'succeeded' and job['error'] is None
            and type(job['attempts']) is int and job['attempts'] == 1
            and type(job['state_version']) is int and job['state_version'] == 2
            and job.keys().isdisjoint((*OTHER_ORIGINS, 'merge_oid'))
            and json.loads(job['required_labels']) == ['linux'], 'unexpected presubmit receipt')
    # JobRecord omits the PR association; its detached checkout pins the approved source.
    commands = json.loads(job['commands'])
    require(len(commands) == 3 and commands[0] == ['__jewel_checkout__', 'agent/' + run, '', 'pinned']
            and len(commands[1]) == 4 and commands[1][:3] == ['git', 'checkout', '--detach']
            and re.fullmatch('[0-9a-f]{40}', commands[1][3]) and commands[1][3] not in (base, merge),
            'unexpected presubmit checkout')
    return commands[1][3]


def wait_jobs(api, path, presubmit):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        result = api(path)
        discovery, items = result.get('post_merge_discovery'), result['items']
        require(result.keys() == {'items', 'post_merge_discovery'} and discovery in ('pending', 'matched'),
                'merge discovery failed')
        by_id = {j['id']: j for j in items}
        require(len(items) == len(by_id) <= 4, 'duplicate or extra jobs')
        saved = by_id.pop(presubmit['id'], None)
        require(same_json(saved, presubmit), 'presubmit changed or missing')
        rows = list(by_id.values())
        require(all(j['trust_level'] == 'postsubmit' for j in rows), 'unexpected additional job')
        for job in rows:
            if job['state'] in ('failed', 'skipped', 'cancelled') or job['error'] is not None:
                label = job['job_key'].partition(':')[2]
                if label in LABELS:
                    print('Worker job failed:', label, file=sys.stderr)
        require(all(j['state'] in ('queued', 'running', 'succeeded') and j['error'] is None for j in rows),
                'job failed, skipped or retried')
        if discovery == 'matched':
            require(len(rows) == 3, 'expected three distinct merge jobs')
            if all(j['state'] == 'succeeded' for j in rows):
                if time.monotonic() >= deadline:
                    break
                return result, rows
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
                and job.keys().isdisjoint(OTHER_ORIGINS)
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


def check_history(page, jobs, base, runners, receipt, source):
    # Only compact history carries the actual grant and trusted job membership.
    grant = dict(branch='main', revision=base, path=WORKFLOW, attached=True, revoked=False)
    metadata = dict(post_merge_discovery='matched', workflow_grant=grant, counts=dict(presubmit=1, postsubmit=3),
                    workers=sorted(runners.values()), missing=False, older=False, newer=False, queued=False)
    require(same_json({k: v for k, v in page.items() if k != 'items'}, metadata), 'wrong job history or merge grant')
    presubmit = receipt['job']
    history = {j['id']: j for j in page['items']}
    require(len(page['items']) == len(history) == 4 and presubmit['id'] in history, 'expected four distinct jobs')
    pr = history[presubmit['id']].get('check_pr_id')
    require(isinstance(pr, str) and ID.fullmatch(pr), 'missing presubmit pull request')
    # The saved preview carries the PR ID missing from JobRecord. Replay belongs to recheck().
    if 'preview' in receipt:
        pair = dict(pr_id=pr, source_oid=source, target_oid=base, job_id=presubmit['id'], run_id=presubmit['run_id'])
        require(pair.items() <= receipt['preview'].items(), 'presubmit history differs from approved revision')
    expected = {}
    for label, job in dict(jobs, presubmit=presubmit).items():
        summary = {k: v for k, v in job.items() if k not in ('commands', 'env', 'step_env', 'required_labels')}
        summary.update(dispatch_oid=None, run_oid=None, schedule_oid=None, scheduled_at=None)
        if label == 'presubmit':
            summary.update(merge_oid=None, check_pr_id=pr, check_source_oid=source, check_target_oid=base)
        elif label == 'report':
            summary['trusted'] = True
        expected[job['id']] = summary
    require(same_json(history, expected)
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
        try:
            started, finished = (timegm(time.strptime(job[key], '%Y-%m-%d %H:%M:%S'))
                                 for key in ('started_at', 'finished_at'))
        except (TypeError, ValueError, OverflowError):
            raise RuntimeError('Worker verification: invalid job timestamp') from None
        require(all(type(n) is int for n in (page.get('state_version'), page.get('attempts'),
                                             row.get('attempt'), claimed, ended))
                and claimed <= ended and abs(claimed - started) <= 1 and abs(ended - finished) <= 1,
                'invalid assignment numbers or times for ' + label)
        expected = dict(attempt=1, server_id=job['runner_server_id'], name=WORKERS[label],
                        role='trusted' if label == 'report' else 'worker', claimed_at=claimed,
                        ended_at=ended, state='succeeded', cross_region=False)
        require(same_json(page, dict(job_id=job['id'], run_id=job['run_id'], state_version=job['state_version'],
                                     attempts=job['attempts'], items=[expected])), 'unexpected assignment for ' + label)
        receipts[label] = page
    return receipts


def check_logs(rows, job_id, label, base, merge, secret, attempt):
    require(all(isinstance(row, dict) and type(row.get('attempt')) is int and row['attempt'] == attempt
                for row in rows),
            'invalid log attempt for ' + label)
    require(all(row['job_id'] == job_id and type(row['sequence']) is int and row['sequence'] == i and row['content']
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


def verify(api, run, base, merge, runners, secret, receipt):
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
    require(isinstance(receipt, dict) and isinstance(receipt.get('job'), dict), 'missing presubmit receipt')
    presubmit = receipt['job']
    source = check_presubmit(presubmit, run, base, merge, runners['linux'])
    full, rows = wait_jobs(request, path, presubmit)
    jobs = check_plan(rows, run, merge, runners)
    page = request(path + '?limit=4')
    check_history(page, jobs, base, runners, receipt, source)
    require(same_json(request('jobs/' + presubmit['id']), presubmit), 'presubmit detail changed')
    detail = request('runs/' + run)
    require(detail['id'] == run and detail['state'] == 'Merged' and ID.fullmatch(detail['task_id'])
            and type(detail['rework_count']) is int and detail['rework_count'] == 1, 'wrong run or rework count')
    task = request('tasks/' + detail['task_id'])
    repo, = [r for r in request('repositories')['items'] if r['id'] == task['repository_id']]
    require(task['id'] == detail['task_id'] and task['merge_policy'] == 'agent_plus_human'
            and task['max_rework'] == 1 and repo['owner'] == 'acme' and repo['name'] == 'e2e-api'
            and repo['visibility'] == 'private' and repo['default_branch'] == 'main', 'wrong private repository')
    # The preview reads today's main (merge); the stored approval above names its first parent (base).
    # A valid pull_request workflow with no bindings is omitted from this preview.
    preview = request(f'runs/{run}/workflow-grant')
    require(len(preview['items']) == 1 and len(preview['items'][0].get('bindings', [])) == 1,
            'expected only the report binding')
    binding = preview['items'][0]['bindings'][0]
    require(ID.fullmatch(binding['revision']) and preview == dict(branch='main', revision=merge, items=[dict(
        path=WORKFLOW, bindings=[dict(job='report', env='REPORT_KEY', name='REPORT_KEY', kind='secret',
                                     scope='repository:' + repo['id'], revision=binding['revision'])])]),
        'wrong repository binding or main revision')
    logs = {}
    for label, job in jobs.items():
        endpoint = 'jobs/' + job['id']
        require(same_json(request(endpoint), job), 'job detail changed')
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
    require(denied['code'] == 'record_not_found' and same_json(denied['details'], {'http_status': 404}),
            'ordinary job could select the trusted worker')
    require(read_attempts(request, jobs) == attempts, 'job assignments changed')
    require(same_json(request(path), full) and same_json(request(path + '?limit=4'), page)
            and same_json(request('jobs/' + presubmit['id']), presubmit)
            and request(f'runs/{run}/workflow-grant') == preview, 'jobs, grant or revision changed')
    for label, job in jobs.items():
        endpoint = 'jobs/' + job['id']
        require(same_json(request(endpoint), job), 'job or log readback changed')
        readback = request(endpoint + '/logs')
        check_logs(readback['items'], job['id'], label, base, merge, secret, attempts[label]['items'][0]['attempt'])
        require(same_json(readback, logs[endpoint]), 'job or log readback changed')
    return jobs['linux']
