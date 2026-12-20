# SPDX-License-Identifier: GPL-3.0-or-later
"""Enroll the disposable step 16 worker and return only its verified server ID."""
from contextlib import closing
from http.client import HTTPConnection
import json
import os
import re
import subprocess
import sys
import traceback
from uuid import UUID

import demo_endpoint


HOST = 'sshd-secondary'
NODE = '/home/jewel/.jewel/bin/jewel-node'


def docker(*args, data=''):
    return subprocess.run(['docker', *args], input=data, text=True, capture_output=True,
                          timeout=20, check=True).stdout.strip()


def secondary(project):
    # Keep using this exact container, including for password removal.
    ident = docker('compose', '--profile', 'demo', 'ps', '-q', HOST)
    assert re.fullmatch('[0-9a-f]{64}', ident)
    item, = json.loads(docker('inspect', '--type', 'container', ident))
    labels = item['Config']['Labels']
    assert item['Id'] == ident and item['State']['Running']
    assert labels['com.docker.compose.project'] == labels['io.jewel.acceptance'] == project
    assert labels['com.docker.compose.service'] == HOST
    assert not item['Mounts'] and not item['HostConfig']['PortBindings'] and not item['HostConfig']['Privileged']
    return ident


def check_probe(receipt, expected, arch):
    server, node, link = receipt['server'], receipt['node'], receipt['link']
    assert all(server[key] == value for key, value in expected.items())
    assert server['status'] == 'ready' and server['probed_at']
    assert server['last_probe'] == dict(node=node, link=link)
    assert node['version'] and node['os'] == 'linux' and node['arch'] == arch
    assert node['git'] is True and node['bubblewrap'] is True and node['agent_runtime'] is True
    assert node['docker'] is False and 'worker_checks' not in node
    for feature in ('git_build', 'agent_sandbox', 'job_sandbox', 'job_deadline', 'job_env_pipe',
                    'workspace_gc', 'workspace_budget', 'job_artifacts', 'artifact_recovery'):
        assert node[feature] == 1
    cleanup = node['workspace_cleanup']
    if cleanup == {'failed': True}:
        return False
    assert cleanup['errors'] == cleanup['removed'] == 0
    return link is not None and link['rtt_us'] > 0 and link['bytes_per_second'] > 0


def main(base):
    project = os.environ['COMPOSE_PROJECT_NAME']
    assert re.fullmatch('jewel-e2e-[0-9a-f]{20}', project)
    match = re.fullmatch(r'http://127\.0\.0\.1:([1-9][0-9]{0,4})', base)
    assert match and int(match[1]) <= 65535 and base == 'http://' + os.environ['JEWEL_HTTP_BIND']
    password = os.environ.pop('DEMO_SECONDARY_PASSWORD')
    assert re.fullmatch('[0-9a-f]{64}', password) and password != os.environ['DEMO_WORKER_PASSWORD']
    session = sys.stdin.readline().strip()
    assert session
    demo_endpoint.local_engine()
    demo_endpoint.verify()
    ident = secondary(project)

    def worker(*args, data=''):
        return docker('exec', '-i', ident, *args, data=data)

    def post(path, body=None, status=200):
        # Direct loopback connection, without proxy lookup or redirect handling.
        headers = {'Authorization': 'Bearer ' + session}
        payload = None
        if body is not None:
            headers['Content-Type'] = 'application/json'
            payload = json.dumps(body).encode()
        with closing(HTTPConnection('127.0.0.1', int(match[1]), timeout=60)) as client:
            client.request('POST', '/api/v1/servers' + path, payload, headers)
            with client.getresponse() as response:
                assert response.status == status and response.headers.get_content_type() == 'application/json'
                result = json.load(response)
        text = json.dumps(result)
        assert password not in text and session not in text
        assert not {'login', 'password', 'private_key'}.intersection(result)
        return result

    address = dict(name='worker-d', host=HOST, port=22)
    pin = worker('ssh-keygen', '-lf', '/etc/ssh/ssh_host_ed25519_key.pub').split()[1]
    assert re.fullmatch('SHA256:[A-Za-z0-9+/]{43}', pin)
    assert post('/identity', address) == dict(fingerprint=pin)
    config = dict(**address, user='jewel', role='worker', region='west', capacity=1,
                  host_key_fingerprint=pin, host_key_confirmed=True, labels=['secondary'])
    arch = worker('uname', '-m')
    worker('test', '!', '-e', NODE)
    try:
        worker('chpasswd', data='jewel:' + password + '\n')
        row = post('', dict(config, login=dict(method='password', password=password)), 201)
        server_id = row['id']
        assert str(UUID(server_id)) == server_id
        expected = dict(config, id=server_id, host_key_confirmed=1, labels=json.dumps(config['labels']))
        assert all(row[key] == value for key, value in expected.items())
        assert row['status'] == 'pending' and not row['last_probe']
        keys = worker('cat', '/home/jewel/.ssh/authorized_keys')
        assert keys.count(' jewel-') == 1 and ' jewel-' + server_id in keys
        installed = post(f'/{server_id}/install-node', dict(confirm=True))
    finally:
        worker('passwd', '-d', 'jewel')
        assert worker('passwd', '-S', 'jewel').split()[:2] == ['jewel', 'NP']

    check_probe(installed, expected, arch)
    assert worker('stat', '-c', '%a %U', NODE) == '700 jewel'
    digest = docker('compose', 'exec', '-T', 'jewel', 'sha256sum', '/usr/local/bin/jewel-node').split()[0]
    assert re.fullmatch('[0-9a-f]{64}', digest) and worker('sha256sum', NODE).split()[0] == digest
    # Optional link and cleanup samples have separate deadlines. Only repeat
    # a completed probe with a missing sample, never enrollment or installation.
    for _ in range(2):
        if check_probe(post(f'/{server_id}/probe'), expected, arch):
            break
    else:
        raise AssertionError('missing worker sample')
    return server_id


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    try:
        print(main(*sys.argv[1:]))
    except Exception as exc:
        line = next(f.lineno for f in reversed(traceback.extract_tb(exc.__traceback__)) if f.filename == __file__)
        raise SystemExit(f'Secondary worker enrollment failed at line {line}') from None
