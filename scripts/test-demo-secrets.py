# SPDX-License-Identifier: GPL-3.0-or-later
"""Check known canaries in the disposable Compose demo, without printing values."""
import base64
import io
from itertools import pairwise
import json
import os
import subprocess
import sys
import tarfile
from urllib.request import Request, urlopen


def compose(*args):
    return subprocess.check_output(['docker', 'compose', *args], timeout=60)


def main(base):
    if not os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-'):
        raise SystemExit('Only run against the temporary demo project')
    session = sys.stdin.buffer.readline().strip()
    master = os.environ['JEWEL_MASTER_KEY'].encode()
    canaries = {
        'session': session, 'instance': os.environ['JEWEL_API_TOKEN'].encode(),
        'master': master, 'binary master': base64.b64decode(master, validate=True),
        'coder': b'demo-secret', 'reviewer': b'review-fixture', 'personal': b'personal-fixture',
        'worker login': os.environ['DEMO_WORKER_PASSWORD'].encode(),
        'key passphrase': os.environ['DEMO_KEY_PHRASE'].encode(),
        'workflow key': os.environ['DEMO_REPORT_KEY'].encode(),
    }
    formats = {
        'TLS key': b'-----BEGIN PRIVATE KEY-----', 'ACME account': b'key_pkcs8',
        'SSH key': b'-----BEGIN OPENSSH PRIVATE KEY-----',
    }
    if not all(canaries.values()):
        raise SystemExit('Missing demo credentials')

    def check(source, data, *, executable=False):
        # Crypto libraries can contain the PEM format strings in their code.
        for name, marker in (canaries if executable else canaries | formats).items():
            if marker in data:
                raise SystemExit(f'Plaintext {name} in {source}')

    requests = 0

    def api(path, field='items'):
        nonlocal requests
        req = Request(base + '/api/v1/' + path, headers={'Authorization': 'Bearer ' + session.decode()})
        with urlopen(req, timeout=15) as response:
            data = response.read()
        check(path, data)
        value = json.loads(data)
        check(path, json.dumps(value, ensure_ascii=False).encode())
        requests += 1
        return value[field]

    servers = api('bootstrap', 'servers')
    assert {s['role'] for s in servers} == {'worker', 'trusted', 'deploy'}
    assert len({s['host_key_fingerprint'] for s in servers}) == 3
    for server in servers:
        history = api('servers/' + server['id'] + '/probe-history')
        assert 1 <= len(history) <= 96 and history[0]['status'] == 'ready'
        assert any(row['automatic'] and row['status'] == 'ready' and row['rtt_us'] and row['disk_available_bytes']
                   for row in history), 'missing automatic check'
        assert history[0]['disk_total_bytes'] >= history[0]['disk_available_bytes'] > 0
        if server['role'] == 'deploy':
            assert all(row['workspace_cleanup'] is None for row in history)
        else:
            assert any(row['automatic'] and row['workspace_cleanup'] and 'removed' in row['workspace_cleanup']
                       for row in history), 'missing automatic workspace cleanup sample'
        if server['role'] == 'worker':
            assert any(row['status'] == 'degraded' and row['error'] and row['rtt_us'] is None for row in history)
        assert all(row['id'] > prev['id'] for row, prev in pairwise(history))
    print('Scheduled SSH checks, ordered history and recovery after a failed node check OK')
    models = api('models')
    assert sorted(m['model'] for m in models) == ['mock-agent', 'mock-personal', 'mock-reviewer']
    assert any(route['active'] for route in api('proxy'))
    for model in models:
        api('models/' + model['id'] + '/usage')
        api('models/' + model['id'] + '/adaptation-reports')
    for endpoint in ('tasks', 'deployments', 'servers', 'pull-requests'):
        assert api(endpoint)
    checkpoints = logs = 0
    for run in api('runs'):
        prefix = 'runs/' + run['id'] + '/'
        api(prefix + 'models')
        api(prefix + 'events')
        for job in api(prefix + 'jobs'):
            rows = api('jobs/' + job['id'] + '/logs')
            check('joined job log', ''.join(row['content'] for row in rows).encode())
            logs += len(rows)
        for commit in api(prefix + 'checkpoints/history'):
            path = prefix + 'checkpoints/' + commit['id']
            for content in api(path, 'files').values():
                check(path, content.encode())
            checkpoints += 1
    assert logs and checkpoints >= 2

    output = compose('logs', '--no-color', 'jewel', 'sshd-worker', 'sshd-trusted', 'sshd-deploy', 'mock-llm')
    assert output
    check('service logs', output)
    db = compose('exec', '-T', 'jewel', 'sh', '-ec', 'cat /data/jewel.db /data/jewel.db-wal')
    assert db.startswith(b'SQLite format 3') and b'proxy_hosts' in db and b'mock-reviewer' in db
    check('SQLite and WAL', db)
    for service in ('sshd-worker', 'sshd-trusted', 'sshd-deploy'):
        # Inspect only demo user state, never host files or the SSH daemon's own keys.
        files = compose('exec', '-T', service, 'tar', '-C', '/', '-cf', '-', 'home/jewel', 'tmp')
        with tarfile.open(fileobj=io.BytesIO(files)) as archive:
            binary = 'home/jewel/.jewel/bin/jewel-node'
            assert archive.getmember(binary).isfile()
            for entry in archive:
                if entry.isfile():
                    check(service, archive.extractfile(entry).read(), executable=entry.name == binary)
        compose('exec', '-T', service, 'test', '!', '-e', '/home/jewel/.docker/config.json')
    print(f'No plaintext demo keys: {requests} API responses, {logs} log rows, '
          f'{checkpoints} checkpoints, service logs, SQLite/WAL and worker/trusted/deploy state OK')


if __name__ == '__main__':
    main(*sys.argv[1:])
