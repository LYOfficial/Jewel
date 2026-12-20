# SPDX-License-Identifier: GPL-3.0-or-later
"""Check label-based dispatch in the disposable Compose demo, over HTTP only."""
from contextlib import closing
from http.client import HTTPConnection, HTTPException
import json
import os
import re
import sys
from textwrap import indent
import time


NAME = 'Demo worker placement'
ID = re.compile('[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}')
HEAD = 'repositories/acme/e2e-api/commits?ref_name=main&limit=1'
PROBE = '''set -eu
python3 -I - LABEL 2>/dev/null <<'PY'
import os, socket, subprocess, sys

def git(*args):
    return subprocess.check_output(['git', *args], text=True).strip()

assert os.geteuid() == os.getegid() == 65534
assert os.getcwd() == os.environ['PWD'] == git('rev-parse', '--show-toplevel') == '/work/repo'
assert os.environ['HOME'] == '/tmp' and os.environ['JEWEL_JOB_ATTEMPT'] == '1'
assert not any(os.path.lexists(p) for p in ('/home', '/run', '/proc', '/tmp/.git-credentials',
                                           '/tmp/.config/git/credentials', '/tmp/.netrc', '/tmp/.ssh'))
assert [name for _, name in socket.if_nameindex()] == ['lo']
# No workflow bindings, API tokens, Git overrides or SSH agent in this step.
assert set(os.environ) <= {'PATH', 'PWD', 'OLDPWD', 'HOME', 'LANG', 'LC_CTYPE', 'SHLVL', '_', 'JEWEL_JOB_ATTEMPT'}
assert git('remote') == 'origin'
assert git('remote', 'get-url', '--all', 'origin') == 'http://jewel:3000/git/acme/e2e-api.git'
keys = git('config', '--name-only', '--list').lower()
assert not any(k in keys for k in ('credential', 'extraheader', 'pushurl', 'askpass'))
assert git('symbolic-ref', 'HEAD') == 'refs/heads/main'
head = git('rev-parse', 'HEAD')
assert git('rev-parse', 'refs/remotes/origin/main') == head
assert os.path.isfile('health.py') and not git('status', '--porcelain')
print('worker-sandbox-ok', sys.argv[1], head)
PY
'''


def probe(label):
    return PROBE.replace('LABEL', label)


def workflow(labels):
    return f'name: {NAME}\njobs:\n' + ''.join(f'''  {label}:
    runs-on: {label}
    steps:
      - uses: actions/checkout@v7
        with:
          ref: main
      - run: |
{indent(probe(label), ' ' * 10)}''' for label in labels)


def require(condition, reason):
    if not condition:
        raise SystemExit('Worker jobs: ' + reason)


def check_secrets(text):
    for name in ('JEWEL_API_TOKEN', 'DEMO_REPORT_KEY', 'JEWEL_MASTER_KEY', 'DEMO_WORKER_PASSWORD',
                 'DEMO_SECONDARY_PASSWORD', 'DEMO_KEY_PHRASE'):
        value = os.getenv(name)
        require(not value or value not in text, 'credential in response')


def client(base):
    # e2e-demo.sh verifies the published Compose port before enrolling the worker.
    match = re.fullmatch(r'http://127\.0\.0\.1:([1-9][0-9]{0,4})', base)
    require(match and int(match[1]) <= 65535 and base == 'http://' + os.environ['JEWEL_HTTP_BIND']
            and re.fullmatch('jewel-e2e-[0-9a-f]{20}', os.environ['COMPOSE_PROJECT_NAME']), 'invalid demo endpoint')
    token = os.environ['JEWEL_API_TOKEN']
    require(re.fullmatch('[0-9a-f]{64}', token), 'invalid demo token')
    headers = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'}

    def api(path, body=None, status=200):
        # Direct connection, no proxies, redirects or retries (even after a lost 201).
        payload = None if body is None else json.dumps(body).encode()
        with closing(HTTPConnection('127.0.0.1', int(match[1]), timeout=10)) as http:
            http.request('GET' if body is None else 'POST', '/api/v1/' + path, payload, headers)
            with http.getresponse() as response:
                require(response.status == status, f'unexpected HTTP {response.status}, expected {status}')
                require(response.headers.get_content_type() == 'application/json', 'expected JSON')
                raw = response.read(1048577)
                require(len(raw) <= 1048576 and response.length in (0, None), 'invalid response length')
                data = json.loads(raw)
                require(isinstance(data, dict), 'invalid response')
                check_secrets(json.dumps(data))
                return data

    return api


def check_logs(api, job_id, label, revision, attempt):
    path = f'jobs/{job_id}/logs'

    def read_logs():
        rows = api(path)['items']
        require(all(isinstance(row, dict) and type(row.get('attempt')) is int and row['attempt'] == attempt
                    for row in rows),
                'invalid log attempt for ' + label)
        return rows

    rows = read_logs()
    require(all(row['job_id'] == job_id and row['sequence'] == i and row['stream'] in ('stdout', 'stderr')
                for i, row in enumerate(rows)), 'invalid log sequence')
    stdout = ''.join(row['content'] for row in rows if row['stream'] == 'stdout')
    stderr = ''.join(row['content'] for row in rows if row['stream'] == 'stderr')
    check_secrets(stdout + stderr)
    require(not re.search(r'(?i)authorization:|bearer |\[REDACTED\]|https?://[^/\s]+@', stdout + stderr),
            'credential marker in job output')
    proof = [line for line in stdout.splitlines() if line.startswith('worker-sandbox-ok ')]
    require(proof == [f'worker-sandbox-ok {label} {revision}'], 'missing or mismatched sandbox evidence')
    require(read_logs() == rows, 'log readback changed')


def main(base, run, worker, secondary, trusted, revision):
    ids = (run, worker, secondary, trusted)
    require(len(set(ids)) == 4 and all(ID.fullmatch(i) for i in ids)
            and re.fullmatch('[0-9a-f]{40}', revision), 'invalid demo identifiers')
    api = client(base)
    detail = api('runs/' + run)
    require(detail['id'] == run and ID.fullmatch(detail['task_id']), 'wrong run')
    task = api('tasks/' + detail['task_id'])
    repo, = [r for r in api('repositories')['items'] if r['id'] == task['repository_id']]
    require(task['id'] == detail['task_id'] and repo['owner'] == 'acme' and repo['name'] == 'e2e-api'
            and repo['visibility'] == 'private' and repo['default_branch'] == 'main'
            and api(HEAD)['head'] == revision, 'wrong private demo repository or main revision')

    path = f'runs/{run}/jobs'
    before = api(path)['items']
    # An unknown server also gives 404. Require the earlier merged run's runner.
    require(any(j.get('merge_oid') and j['run_id'] == run and j['runner_server_id'] == trusted and j['state'] == 'succeeded'
                for j in before), 'missing previous merged job on trusted runner')
    require(all(j['workflow_name'] != NAME for j in before), 'demo workflow already submitted')
    prior = {j['id'] for j in before}
    rejected = api(path, dict(workflow='jobs:\n  denied:\n    steps: [{run: "true"}]\n',
                              runner_server_id=trusted), 404)
    require(rejected['code'] == 'record_not_found' and rejected['details'] == {'http_status': 404}
            and {j['id'] for j in api(path)['items']} == prior, 'trusted runner rejection failed')

    runners = {'linux': worker, 'secondary': secondary}
    receipt = api(path, dict(workflow=workflow(runners)), 201)
    rows = receipt['items']
    require(receipt['workflow'] == NAME and len(rows) == 2 and {j['job_key'] for j in rows} == runners.keys()
            and len({j['id'] for j in rows} - prior) == 2, 'expected exactly two new jobs')
    finished = {}
    deadline = time.monotonic() + 90
    for queued in rows:
        job_id, label = queued['id'], queued['job_key']
        require(ID.fullmatch(job_id) and queued['run_id'] == run and queued['workflow_name'] == NAME
                and queued['state'] == 'queued' and queued['runner_server_id'] is None and queued['attempts'] == 0
                and queued['trust_level'] == 'presubmit' and json.loads(queued['required_labels']) == [label]
                and json.loads(queued['needs']) == [] and json.loads(queued['env']) == {}
                and json.loads(queued['step_env']) == [{}, {}]
                and json.loads(queued['commands']) == [['__jewel_checkout__', 'main', ''], ['sh', '-c', probe(label)]],
                'unexpected job plan')
        while True:
            job = api('jobs/' + job_id)
            if job['state'] == 'succeeded':
                break
            require(job['state'] in ('queued', 'running') and time.monotonic() < deadline, label + ' job failed or timed out')
            time.sleep(1)
        require(all(job[k] == queued[k] for k in ('id', 'run_id', 'workflow_name', 'job_key', 'trust_level',
                                                  'required_labels', 'needs', 'commands', 'env', 'step_env'))
                and job['runner_server_id'] == runners[label] and type(job['attempts']) is int and job['attempts'] == 1
                and job['started_at'] and job['finished_at'] and job['error'] is None, 'unexpected runner or result')
        check_logs(api, job_id, label, revision, job['attempts'])
        page = api(f'{path}?focus={job_id}&limit=1')
        summary, = page['items']
        require(page['missing'] is False and 'trusted' not in summary
                and all(summary[k] == job[k] for k in ('id', 'run_id', 'runner_server_id', 'state', 'state_version')),
                'unexpected job history or trusted binding')
        finished[job_id] = job

    saved = api(path)['items']
    require(len(saved) == len(prior) + 2 and {j['id'] for j in saved} == prior | finished.keys()
            and {j['id']: j for j in saved if j['workflow_name'] == NAME} == finished
            and api(HEAD)['head'] == revision, 'batch or main changed on readback')
    print('Worker jobs: trusted runner refused, two label-selected offline sandboxes verified on the same private main OK')


if __name__ == '__main__':
    try:
        main(*sys.argv[1:])
    except (OSError, HTTPException, ValueError, TypeError, KeyError, IndexError, RecursionError):
        raise SystemExit('Worker jobs: invalid input or missing HTTP receipt; no resubmission') from None
