# SPDX-License-Identifier: GPL-3.0-or-later
"""Check known canaries in the disposable Compose demo, without printing values."""
import base64
import io
from itertools import pairwise
import json
import os
import re
import subprocess
import sys
import tarfile
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener

from demo_endpoint import verify
from demo_receipts import WORKERS_OK


def compose(*args):
    return subprocess.check_output(['docker', 'compose', '--profile', 'demo', *args], timeout=60)


def check_hosts(servers, hosts):
    assert len(servers) == len(hosts) == len(set(hosts.values())) == 4
    assert len({s['host_key_fingerprint'] for s in servers}) == 4
    for server in servers:
        host = server['host']
        assert server['id'] == hosts[host] and server['host_key_confirmed'] == 1
        assert server['status'] == 'ready' and server['user'] == 'jewel' and server['port'] == 22
        expected = compose('exec', '-T', host, 'ssh-keygen', '-lf', '/etc/ssh/ssh_host_ed25519_key.pub')
        assert expected.split()[1].decode() == server['host_key_fingerprint']
        role = 'worker' if host == 'sshd-secondary' else host.removeprefix('sshd-')
        assert server['role'] == role
        if role == 'deploy':
            continue
        node = server['last_probe']['node']
        assert node['job_sandbox'] == node['job_deadline'] == 1 and not node['docker']
        assert json.loads(server['labels']) == (['secondary'] if host == 'sshd-secondary' else ['linux'])
        if role == 'trusted':
            assert node['job_env_pipe'] == 1
        # Inspect the actual directories after SSH EOF, not a probe sampled before dispatch.
        compose('exec', '-T', '--user', 'jewel', host, 'python3', '-I', '-c', '''
import pathlib, time
root = pathlib.Path('/home/jewel/.jewel')
deadline = time.monotonic() + 8
while any(any((root / name).iterdir()) for name in ('jobs', 'job-leases')):
    if time.monotonic() >= deadline:
        raise SystemExit('Workspace or lease still present')
    time.sleep(.1)
''')


def check_capacity(api, servers):
    # All demo jobs have finished. Cross-check the admin snapshot against
    # the enrolled nodes whose pins and sandbox cleanup we just verified.
    snapshot = api('servers/worker-readiness', None)
    assert snapshot['workers'] == 2 and snapshot['trusted'] == 1
    expected = {s['id']: s for s in servers if s['role'] != 'deploy'}
    assert len(snapshot['items']) == len(expected) == 3
    for row in snapshot['items']:
        server = expected.pop(row['id'])
        assert row == dict(id=server['id'], name=server['name'], role=server['role'],
                           free_slots=server['capacity'], reason='ready')
    assert not expected


def check_trusted(api, run, report, revision, target, trusted):
    # Focus the exact step 9 receipt. Other postsubmit jobs on the Run, and
    # later advances of main, must not substitute for that grant and merge.
    page = api(f'runs/{run}/jobs?focus={report}&limit=1', None)
    path = '.github/workflows/ci.yml'
    assert not page['missing'] and page['post_merge_discovery'] == 'matched'
    assert page['workflow_grant'] == dict(branch='main', revision=target, path=path, attached=True, revoked=False)
    job, = page['items']
    assert job['id'] == report and job['run_id'] == run and job['trusted'] is True
    assert job['workflow_name'] == path and re.fullmatch(r'[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}:report', job['job_key'])
    assert job['runner_server_id'] == trusted and job['merge_oid'] == revision
    assert job['trust_level'] == 'postsubmit' and job['state'] == 'succeeded' and job['attempts'] == 2
    output = ''.join(row['content'] for row in api('jobs/' + report + '/logs'))
    key = os.environ['DEMO_REPORT_KEY']
    assert revision in output and 'trusted-report' in output and output.count('[REDACTED]') == 3
    assert key[:14] not in output and key[14:] not in output and 'west' not in output


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def main(base, run, report, revision, target, worker, secondary, trusted, deploy):
    if not re.fullmatch(r'127\.0\.0\.1:[1-9][0-9]{0,4}', os.environ['JEWEL_HTTP_BIND']) or base != 'http://' + os.environ['JEWEL_HTTP_BIND']:
        raise SystemExit('Only run against the temporary demo project')
    verify()
    client = build_opener(ProxyHandler({}), NoRedirect())
    session = sys.stdin.buffer.readline().strip()
    master = os.environ['JEWEL_MASTER_KEY'].encode()
    canaries = {
        'session': session, 'instance': os.environ['JEWEL_API_TOKEN'].encode(),
        'master': master, 'binary master': base64.b64decode(master, validate=True),
        'coder': b'demo-secret', 'reviewer': b'review-fixture', 'personal': b'personal-fixture',
        'worker login': os.environ['DEMO_WORKER_PASSWORD'].encode(),
        'secondary login': os.environ['DEMO_SECONDARY_PASSWORD'].encode(),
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
        with client.open(req, timeout=15) as response:
            data = response.read()
        check(path, data)
        value = json.loads(data)
        check(path, json.dumps(value, ensure_ascii=False).encode())
        requests += 1
        return value[field] if field else value

    servers = api('bootstrap', 'servers')
    hosts = {'sshd-worker': worker, 'sshd-secondary': secondary, 'sshd-trusted': trusted, 'sshd-deploy': deploy}
    check_hosts(servers, hosts)
    check_capacity(api, servers)
    check_trusted(api, run, report, revision, target, trusted)
    for server in servers:
        history = api('servers/' + server['id'] + '/probe-history')
        assert 1 <= len(history) <= 96 and history[0]['status'] == 'ready'
        # The new worker just joined, possibly less than one probe interval ago.
        samples = history if server['id'] == secondary else [row for row in history if row['automatic']]
        assert any(row['status'] == 'ready' and row['rtt_us'] and row['disk_available_bytes'] for row in samples)
        assert history[0]['disk_total_bytes'] >= history[0]['disk_available_bytes'] > 0
        if server['role'] == 'deploy':
            assert all(row['workspace_cleanup'] is None for row in history)
        else:
            assert any(row['workspace_cleanup'] and 'removed' in row['workspace_cleanup'] for row in samples)
        if server['id'] == worker:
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

    output = compose('logs', '--no-color', 'jewel', *hosts, 'mock-llm')
    assert output
    check('service logs', output)
    db = compose('exec', '-T', 'jewel', 'sh', '-ec', 'cat /data/jewel.db /data/jewel.db-wal')
    assert db.startswith(b'SQLite format 3') and b'proxy_hosts' in db and b'mock-reviewer' in db
    check('SQLite and WAL', db)
    for service in hosts:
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
    print(WORKERS_OK)


if __name__ == '__main__':
    main(*sys.argv[1:])
