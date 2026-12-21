# SPDX-License-Identifier: GPL-3.0-or-later
"""Verify the controller stops at sandbox.open unless the worker confirms its exact share."""
from contextlib import closing
import json
import logging
from pathlib import Path
import runpy
import socket
import sqlite3
import threading
from urllib.request import ProxyHandler, build_opener, install_opener

from registry_fixture import RegistryPeer


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']
config = '[probes]\ninterval_seconds=0\n[jobs]\nmax_parallel_per_workflow=3\nworkspace_mib_per_workflow=5\n'
share = (5 << 20) // 3


class Worker(RegistryPeer):
    def handle(self, channel, stream):
        request = json.loads(stream.readline(32768))
        assert request['method'] == 'sandbox.open' and request['id'] == 0
        params = request['params']
        key = self.keys[params['job_id']]
        self.calls.append((key, 'open'))
        assert params.pop('attempt') == 1 and params.pop('budget_ms') > 0
        assert params.pop('workspace_limit_bytes', None) == (None if key == 'legacy' else share)
        assert set(params) == {'job_id'}
        result = dict(job_deadline=1, path='/work')
        if key not in ('legacy', 'old'):
            result['workspace_limit_bytes'] = share + int(key == 'wrong')
        body = json.dumps(dict(id=0, result=result)).encode()
        if key == 'ambiguous':
            body = body.replace(b'"path":', b'"workspace_limit_bytes":1,"path":')
        if key == 'full':
            body = b'{"id":0,"error":{"code":-32011,"message":"STORAGE_FULL"}}'
        channel.sendall(body + b'\n')
        line = stream.readline(32768)
        if not line:
            return
        self.calls.append((key, 'start'))
        start = json.loads(line)
        assert key in ('exact', 'legacy') and start['method'] == 'sandbox.start'
        assert start['params']['argv'] == ['true'] and start['params']['env'] == {}
        channel.sendall((json.dumps(dict(id=start['id'], result=dict(session_id='one'))) + '\n').encode())
        poll = json.loads(stream.readline(32768))
        assert poll['method'] == 'exec.poll' and poll['params']['session_id'] == 'one'
        response = dict(status=0, stdout='done\n', stderr='', stdout_next=5, stderr_next=0, session_id='one')
        channel.sendall((json.dumps(dict(id=poll['id'], result=response)) + '\n').encode())
        assert not stream.readline(32768)


def exercise(db, admin, peer):
    api('repositories', dict(owner='admin', name='slots'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='slots', title='Budget'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    keys = ('old', 'wrong', 'ambiguous', 'full', 'exact', 'legacy')
    workflow = 'name: Budget\njobs:\n' + ''.join(f'  {key}:\n    steps: [{{run: echo fixture}}]\n' for key in keys)
    jobs = api(f'runs/{run}/jobs', dict(workflow=workflow), admin, 201)['items']
    peer.keys = {j['id']: j['job_key'] for j in jobs}
    assert sorted(peer.keys.values()) == sorted(keys)
    # Fence a scheduler pass before enrolling the loopback peer.
    with db:
        db.execute("INSERT OR REPLACE INTO scheduler_leases VALUES('jobs','fixture',datetime('now','+3 minutes'))")
        db.execute("UPDATE jobs SET graph_id=NULL WHERE run_id=? AND job_key='legacy'", (run,))
    provider = fixture['Provider']
    provider.restart()
    with db:
        db.execute("""INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
                      VALUES(?,'fixture','127.0.0.1',?,'deploy','worker','local','ready',1,?)""",
                   (peer.server_id, peer.listener.getsockname()[1], peer.host.fingerprint))
        db.execute('INSERT INTO server_keys VALUES(?,?)', (peer.server_id, provider.seal_server_key(peer.server_id, peer.key)))
        db.execute('INSERT INTO server_probes(server_id,last_probe) VALUES(?,?)',
                   (peer.server_id, json.dumps(dict(node=dict(job_sandbox=1, job_deadline=1)))))
    expected = []
    for job in jobs:
        key = job['job_key']
        path = 'jobs/' + job['id']
        command = dict(expected_version=job['state_version'], argv=['true'])
        api(path + '/execute', dict(command, allow_secrets=True), admin, 403)
        expected.append((key, 'open'))
        valid = key in ('legacy', 'exact')
        result = api(path + '/execute', command, admin, 200 if valid or key == 'full' else 502)
        current = api(path, token=admin)
        assert current['attempts'] == 1
        if valid:
            expected.append((key, 'start'))
            assert current['state'] == 'succeeded' and result['result']['stdout'] == 'done\n'
        elif key == 'full':
            assert current['state'] == 'failed' and current['error'] == 'workspace limit'
            assert result['result']['status'] == -2 and current['max_attempts'] > 1
        else:
            assert result['code'] == 'job_execution_interrupted' and current['error'] == 'manual execution interrupted'
        assert peer.calls == expected


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    install_opener(build_opener(ProxyHandler({})))
    logging.getLogger('paramiko').addHandler(logging.NullHandler())
    extra = ['-----BEGIN OPENSSH PRIVATE KEY-----']
    with (fixture['instance'](config_text=config, extra_secrets=extra) as (directory, admin, _),
          closing(sqlite3.connect(directory / 'jewel.db', timeout=10)) as db, socket.socket() as sock):
        sock.bind(('127.0.0.1', 0))
        sock.listen(4)
        sock.settimeout(.2)
        peer = Worker(sock, extra)
        thread = threading.Thread(target=peer.serve, daemon=True)
        thread.start()
        try:
            exercise(db, admin, peer)
        finally:
            peer.stop.set()
            thread.join(timeout=8)
            assert not thread.is_alive() and not peer.errors, peer.errors
    print('Workspace SSH: old, incorrect or duplicate receipt stopped before the command; full, exact and legacy OK')
