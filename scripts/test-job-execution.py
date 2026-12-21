# SPDX-License-Identifier: GPL-3.0-or-later
"""Verify one-off command receipts, logout and HTTP disconnect on the demo worker."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from http.client import HTTPConnection
import json
import os
import re
import subprocess
import sys
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from demo_lease import helper
from remote_contract import EXECUTION, RemoteContract


def scheduler(project, action):
    # Reserve only the disposable jobs scheduler so it cannot take our new
    # inline jobs first. The normal claim still checks the live SSH worker.
    volume = project + '_jewel-data'
    labels = json.loads(subprocess.check_output(['docker', 'volume', 'inspect', volume], timeout=10))[0]['Labels']
    assert labels['com.docker.compose.project'] == project and labels['com.docker.compose.volume'] == 'jewel-data'
    subprocess.run([*helper(project), '--network', 'none', '--pull', 'never', '--read-only',
                    '--user', '10001:10001', '--mount', f'type=volume,src={volume},dst=/data',
                    os.environ['JEWEL_DEMO_PYTHON'], 'python3', '-I', '-c', '''
import sqlite3, sys
with sqlite3.connect('file:/data/jewel.db?mode=rw', uri=True, timeout=10) as db:
    if sys.argv[1] == 'reserve':
        db.execute("INSERT OR REPLACE INTO scheduler_leases VALUES('jobs','manual-test',datetime('now','+2 minutes'))")
    else:
        assert db.execute("DELETE FROM scheduler_leases WHERE name='jobs' AND holder='manual-test'").rowcount == 1
''', action], check=True, timeout=20)


def exercise(base, run):
    project = os.environ['COMPOSE_PROJECT_NAME']
    if not re.fullmatch(r'jewel-e2e-[a-f0-9]{20}', project):
        raise SystemExit('Only run against the disposable project')
    server = urlsplit(base)
    assert server.scheme == 'http' and server.hostname in ('localhost', '127.0.0.1')
    static = os.environ['JEWEL_API_TOKEN']
    contract = RemoteContract(base, static)

    def headers(token):
        return {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'}

    def api(path, body=None, status=200, token=static):
        req = Request(base + '/api/v1/' + path, None if body is None else json.dumps(body).encode(), headers(token))
        try:
            response = urlopen(req, timeout=25)
        except HTTPError as error:
            response = error
        with response:
            assert response.status == status, (path, response.status, status)
            if status == 204:
                return
            value = json.load(response)
            if path.endswith('/execute'):
                contract.check('execute', body, status, value)
                if status == 200:
                    assert response.headers['Cache-Control'] == 'private, no-store'
            return value

    def wait(path, state):
        deadline = time.monotonic() + 15
        while time.monotonic() < deadline:
            current = api(path)
            if current['state'] == state:
                assert current['attempts'] == 1
                return
            assert current['state'] in ('queued', 'running'), current['state']
            time.sleep(.1)
        raise AssertionError('missing manual job state ' + state)

    account = json.loads(sys.stdin.readline())
    admin = api('auth/login', account)['token']
    scheduler(project, 'reserve')
    try:
        plan = 'name: ManualReceipt\njobs:\n' + ''.join(
            f'  {name}:\n    steps: [{{run: echo wrong-plan}}]\n' for name in ('receipt', 'logout', 'disconnect', 'budget'))
        jobs = api('runs/' + run + '/jobs', dict(workflow=plan), 201)['items']
        assert len(jobs) == 4 and all(j['state'] == 'queued' for j in jobs)
        check = 'set -eu; test "$PWD" = /work; test "$JEWEL_JOB_ATTEMPT" = 1; test -z "${FORGED:-}"; '
        for job in jobs:
            path = 'jobs/' + job['id']
            url = path + '/execute'
            key = job['job_key']
            if key == 'budget':
                # This fits the default node ceiling and the batch but exceeds one slot by a byte.
                size = (193 << 20) // 3 + 1
                body = dict(expected_version=job['state_version'], argv=['sh', '-c', check + f'truncate -s {size} output; echo stored'])
                result = api(url, body)
                failed = result['job']
                assert failed == api(path) and failed['state'] == 'failed' and failed['error'] == 'workspace limit'
                assert failed['attempts'] == 1 < failed['max_attempts']
                assert result['result'] == dict(status=-2, stdout='stored\n', stderr='')
                continue
            script = check + ('echo verified; echo diagnostic >&2' if key == 'receipt' else 'sleep 3; echo finished')
            body = dict(expected_version=job['state_version'], argv=['sh', '-c', script],
                        env={'FORGED': 'first'}, step_env=[{'FORGED': 'second'}])
            if key == 'receipt':
                result = api(url, body)
                assert result['job'] == api(path) and result['job']['state'] == 'succeeded'
                assert result['result'] == dict(status=0, stdout='verified\n', stderr='diagnostic\n')
                api(url, body, 409)
                continue
            if key == 'logout':
                with ThreadPoolExecutor(max_workers=1) as pool:
                    pending = pool.submit(api, url, body, 403, admin)
                    wait(path, 'running')
                    api('auth/logout', {}, 204, admin)
                    rejected = pending.result(timeout=25)
                    assert set(rejected) == {'error', 'code', 'message', 'details'} and rejected['code'] == 'server_access_denied'
            else:
                assert key == 'disconnect'
                with closing(HTTPConnection(server.hostname, server.port, timeout=10)) as client:
                    client.request('POST', '/api/v1/' + url, json.dumps(body), headers(static))
                    wait(path, 'running')
            wait(path, 'succeeded')
            assert ''.join(row['content'] for row in api(path+'/logs')['items']) == 'finished\n'
        contract.require(EXECUTION)
    finally:
        scheduler(project, 'release')
    print('Manual jobs: sandbox, ignored env, stale claim, logout during execution and disconnected client OK')


if __name__ == '__main__':
    exercise(*sys.argv[1:])
