# SPDX-License-Identifier: GPL-3.0-or-later
"""Workflow artifact admission through a disposable Jewel HTTP server and SQLite.

The pinned loopback SSH peer checks uploaded bytes in memory and simulates only
job_artifact.upload. It never executes the requested SSH command or a job.
"""
import base64
from contextlib import closing, contextmanager
import hashlib
import json
import logging
from pathlib import Path
import runpy
import secrets
import socket
import sqlite3
import threading
from urllib.request import ProxyHandler, build_opener, install_opener

from registry_fixture import RegistryPeer


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']
provider = fixture['Provider']
CONFIG = '[probes]\ninterval_seconds=0\n[jobs]\nartifact_mib_per_workflow=1\n'
MIB = 1 << 20
QUOTA = 'workflow_artifact_quota_exceeded'


def digest(data):
    return hashlib.sha256(data).hexdigest()


class Worker(RegistryPeer):
    def __init__(self, sock, extra):
        super().__init__(sock, extra)
        self.parts = {}
        self.expected = []

    def handle(self, channel, stream):
        line = stream.readline(2 * MIB)
        if not line:  # The controller may open SSH before checking the quota.
            return
        request = json.loads(line)
        assert request['method'] == 'job_artifact.upload'
        p = request['params']
        sha, total, offset = p['digest'], p['total_size'], p['offset']
        self.calls.append((sha, total, offset))
        assert p['receipt'] and p.get('encoding') in (None, 'identity')
        chunk = base64.b64decode(p['data'], validate=True)
        content = self.parts.get(sha, b'')
        assert offset == len(content)
        content += chunk
        assert len(content) <= total and p['complete'] == (len(content) == total)
        if p['complete']:
            assert digest(content) == sha
        if self.mode == 'full':
            response = dict(error=dict(code=-32011, message='STORAGE_FULL'))
        else:
            if p['complete']:
                self.parts.pop(sha, None)
            else:
                self.parts[sha] = content
            if self.mode == 'disconnect':
                return  # Received and verified the bytes; lose the receipt.
            transfer = dict(digest=sha, received=len(content), complete=p['complete'])
            response = dict(result=dict(receipt=p['receipt'], transfer=transfer))
        channel.sendall((json.dumps(dict(id=request['id'], **response)) + '\n').encode())
        assert not stream.readline(1)


@contextmanager
def worker(db, admin, extra):
    api('repositories', dict(owner='admin', name='jobs'), admin, 201)
    task = api('tasks', dict(owner='admin', repository='jobs', title='Artifacts'), admin, 201)['id']
    run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
    jobs = {}
    for keys in [('first', 'sibling'), ('other', 'last')]:
        workflow = 'name: SameName\njobs:\n' + ''.join(
            f'  {key}:\n    steps: [{{run: echo fixture}}]\n' for key in keys)
        rows = api(f'runs/{run}/jobs', dict(workflow=workflow), admin, 201)['items']
        assert {j['job_key'] for j in rows} == set(keys)
        jobs.update((j['job_key'], j['id']) for j in rows)
    graphs = dict(db.execute('SELECT job_key,graph_id FROM jobs WHERE run_id=?', (run,)))
    assert graphs['first'] == graphs['sibling'] and graphs['first']
    assert graphs['other'] == graphs['last'] and graphs['other'] != graphs['first'] and graphs['other']

    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        sock.listen(4)
        sock.settimeout(.2)
        peer = Worker(sock, extra)
        # No worker exists while jobs are queued. Publish the worker and terminal
        # jobs in one transaction so there is never any work to dispatch to it.
        with db:
            db.execute("""INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
                          VALUES(?, 'fixture','127.0.0.1',?,'deploy','worker','local','ready',1,?)""",
                       (peer.server_id, sock.getsockname()[1], peer.host.fingerprint))
            db.execute('INSERT INTO server_keys VALUES(?,?)',
                       (peer.server_id, provider.seal_server_key(peer.server_id, peer.key)))
            updated = db.execute("""UPDATE jobs SET runner_server_id=?,state='succeeded',attempts=1,
                                    started_at=CURRENT_TIMESTAMP,finished_at=CURRENT_TIMESTAMP
                                    WHERE run_id=? AND state='queued'""", (peer.server_id, run))
            assert updated.rowcount == len(jobs)
        thread = threading.Thread(target=peer.serve, daemon=True)
        thread.start()
        try:
            yield peer, jobs
        finally:
            peer.stop.set()
            thread.join(timeout=8)
            assert not thread.is_alive() and not peer.errors, peer.errors
            assert peer.calls == peer.expected


def exercise(db, admin, peer, jobs, extra):
    paths = {key: f'jobs/{job}/artifacts' for key, job in jobs.items()}

    def items(key):
        return api(paths[key], token=admin)['items']

    def usage(key, size):
        page = api(paths[key], token=admin)
        assert page['workflow_usage'] == dict(artifact_bytes=size, artifact_limit_bytes=MIB)
        assert api(paths[key], token=fixture['STATIC']) == dict(items=page['items'])

    def published():
        return [db.execute(f'SELECT * FROM {table} ORDER BY rowid').fetchall() for table in
                ('artifacts', 'artifact_copies', 'artifact_sources', 'job_artifacts')]

    def pending():
        return db.execute('SELECT job_id,digest,server_id,receipt FROM artifact_uploads').fetchall()

    def upload(key, data, *, name='report', start=0, end=None, upper=False, mode='ok'):
        sha = digest(data)
        end = len(data) if end is None else end
        body = dict(digest=sha.upper() if upper else sha, name=name, total_size=len(data),
                    offset=start, data=base64.b64encode(data[start:end]).decode(), complete=end == len(data),
                    retention_days=7 if mode == 'ok' else 3650)
        before = len(peer.calls)
        records, intents = published(), pending()
        peer.mode = mode
        if mode == 'quota':
            rejected = api(paths[key], body, admin, 507)
            assert rejected['code'] == rejected['error'] == QUOTA
            assert published() == records and pending() == intents
            api(paths[key] + '/' + sha, token=admin, status=404)
            assert len(peer.calls) == before
            return
        status = {'ok': 200, 'full': 507, 'disconnect': 502}[mode]
        peer.expected.append((sha, len(data), start))
        result = api(paths[key], body, admin, status)
        assert peer.calls == peer.expected
        if mode == 'ok':
            assert result['transfer'] == dict(digest=sha, received=end, complete=body['complete'])
            assert result['artifact']['digest'] == sha and result['artifact']['size'] == len(data)
            assert pending() == intents
        elif mode == 'full':
            assert result['code'] == result['error'] == 'artifact_storage_full'
            assert published() == records and pending() == intents
        else:
            assert result['code'] == 'artifact_relay_failed' and published() == records
            intent, = pending()
            assert intent[:3] == (jobs[key], sha, peer.server_id) and intent[3]

    # Even a one-byte first chunk reserves the whole declared size. A sibling
    # would cross the limit by exactly one byte before the copy is downloadable.
    blob = b'a' * (MIB // 2 + 1)
    upload('first', blob, end=1)
    usage('sibling', len(blob))
    assert not items('first')
    api(paths['first'] + '/' + digest(blob), token=admin, status=404)
    upload('sibling', b'b' * (MIB // 2), mode='quota')
    upload('first', blob, start=1)
    upload('first', blob)  # same name and digest
    upload('first', blob, name='alias')
    upload('sibling', blob, upper=True)
    usage('first', len(blob))
    assert len(items('first')) == 1 and items('first') == items('sibling')
    assert set(db.execute('SELECT job_id,name FROM job_artifacts')) == {
        (jobs['first'], 'report'), (jobs['first'], 'alias'), (jobs['sibling'], 'report')}
    upload('first', b'c' * (MIB - len(blob)), name='balance')  # exactly 1 MiB
    upload('sibling', b'!', mode='quota')
    upload('other', b'!')  # same run, same workflow name, different graph
    usage('sibling', MIB)
    usage('last', 1)
    saved, = items('other')
    upload('sibling', b'!', mode='quota')  # existing copy: no binding or retention extension
    assert items('other') == [saved] and [a['digest'] for a in items('sibling')] == [digest(blob)]

    initial = api('admin/members', dict(username='outsider'), admin, 201)['initial_password']
    outsider = api('auth/login', dict(username='outsider', password=initial))['token']
    password = secrets.token_hex(24)
    extra.extend([initial, outsider, password])
    api('auth/change-password', dict(username='outsider', password=password), outsider)
    before = len(peer.calls)
    api(paths['first'], dict(digest=digest(b'!'), name='denied', total_size=1, data='IQ==', complete=True),
        outsider, 403)
    api(paths['first'] + '/' + digest(blob), token=outsider, status=403)
    api(paths['first'], token=outsider, status=403)
    # A member with valid job access may read the list, but must not learn
    # about other jobs in the batch or the configured limits.
    user = api('auth/me', token=outsider)['identity']['user']['id']
    project = dict(owner='outsider', name='own')
    api('repositories', project, outsider, 201)
    task = api('tasks', dict(owner='outsider', repository='own', title='Own'), outsider, 201)['id']
    run = api(f'tasks/{task}/runs', {}, outsider, 201)['id']
    with db:
        db.execute('INSERT INTO server_grants VALUES(?,?,0,0,1,0)', (peer.server_id, user))
        db.execute("""INSERT INTO jobs(id,run_id,workflow_name,graph_id,job_key,trust_level,state,
                      runner_server_id,delegated_by) VALUES('own',?,'Build','member-batch','check',
                      'presubmit','succeeded',?,?)""", (run, peer.server_id, user))
    own = 'jobs/own/artifacts'
    assert api(own, token=admin)['workflow_usage'] == dict(artifact_bytes=0, artifact_limit_bytes=MIB)
    assert api(own, token=outsider) == dict(items=[])
    with db:
        db.execute('DELETE FROM server_grants WHERE server_id=? AND user_id=?', (peer.server_id, user))
    api(own, token=outsider, status=403)
    assert len(peer.calls) == before
    print('Workflow quota: total size, chunk/name/job deduplication, exact limit, permissions and graph isolation OK')

    # Use distinct digests so a leaked reservation cannot pass as a retry.
    upload('other', b'd' * (MIB - 1), mode='full')
    usage('last', 1)
    lost = b'e' * (MIB - 1)
    upload('other', lost, mode='disconnect')
    intent = pending()
    provider.restart()
    assert pending() == intent and items('other') == [saved]
    usage('last', MIB)
    api(paths['other'] + '/' + digest(lost), token=admin, status=404)
    upload('last', b'?', mode='quota')
    assert not items('last') and not peer.parts and not db.execute('PRAGMA foreign_key_check').fetchall()
    print('Worker STORAGE_FULL released space; lost receipt still reserves space without download rights after restart')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    install_opener(build_opener(ProxyHandler({})))  # Never proxy loopback credentials.
    logging.getLogger('paramiko').addHandler(logging.NullHandler())
    extra = ['-----BEGIN OPENSSH PRIVATE KEY-----']
    with (fixture['instance'](config_text=CONFIG, extra_secrets=extra) as (directory, admin, _),
          closing(sqlite3.connect(directory / 'jewel.db', timeout=10)) as db):
        db.execute('PRAGMA foreign_keys=ON')
        with worker(db, admin, extra) as (peer, jobs):
            exercise(db, admin, peer, jobs, extra)
