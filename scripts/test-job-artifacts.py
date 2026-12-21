# SPDX-License-Identifier: GPL-3.0-or-later
"""Check disk admission and metadata against the disposable SSH worker."""
import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from urllib.error import HTTPError
from urllib.request import Request, urlopen

from demo_lease import helper
from demo_receipts import ARTIFACT_QUOTA_OK
from remote_contract import ARTIFACTS, RemoteContract


def exercise(job, verify=False):
    project = os.environ['COMPOSE_PROJECT_NAME']
    if not re.fullmatch(r'jewel-e2e-[a-f0-9]{20}', project):
        raise SystemExit('Only run against the disposable project')
    base = job.split('/api/v1/')[0]
    contract = RemoteContract(base, os.environ['JEWEL_API_TOKEN'])

    def worker(script):
        subprocess.run(['docker', 'compose', 'exec', '-T', '--user', 'jewel', 'sshd-worker',
                        'python3', '-I', '-c', 'from pathlib import Path\n'
                        'p = Path("/home/jewel/.jewel/artifacts/quota-test")\n' + script],
                       check=True, timeout=15)

    def api(body=None, expected=200, suffix='', token=None):
        req = Request(job + '/artifacts' + suffix, None if body is None else json.dumps(body).encode(),
                      {'Authorization': 'Bearer ' + (token or os.environ['JEWEL_API_TOKEN']), 'Content-Type': 'application/json'})
        try:
            response = urlopen(req, timeout=20)
        except HTTPError as error:
            response = error
        with response:
            assert response.status == expected, (response.status, expected)
            value = json.load(response)
            if expected == 200:
                assert 'private, no-store' in response.headers['Cache-Control']
            if suffix or body is not None:
                contract.check('download' if suffix else 'upload', body, response.status, value)
            return value

    def metrics(copies, pending):
        with urlopen(job.split('/api/v1/')[0] + '/metrics', timeout=10) as response:
            values = dict(s.split() for s in response.read().decode().splitlines() if not s.startswith('#'))
        assert int(values['jewel_artifact_copies']) == copies
        assert int(values['jewel_artifact_uploads_pending']) == pending
        assert values['jewel_artifact_copies_expired'] == values['jewel_artifact_uploads_overdue'] == '0'

    data = b'presubmit report\n'
    digest = hashlib.sha256(data).hexdigest()
    lost_data = b'uploaded but never acknowledged\n'
    lost = hashlib.sha256(lost_data).hexdigest()
    revoked_data = b'session removed while awaiting response\n'
    revoked = hashlib.sha256(revoked_data).hexdigest()
    paths = f'archive = p.parent / "{digest}"\ncopy = p.parent / "job-{digest}"\n'
    paths += f'orphan = p.parent / "job-{lost}"\n'
    paths += f'revoked = p.parent / "job-{revoked}"\n'
    if verify:
        metrics(0, 0)
        assert not api()['items']
        api(expected=404, suffix='/' + digest)
        api(expected=404, suffix='/' + lost)
        worker(paths + f'assert archive.read_bytes() == {data!r}\n'
               'assert not any(copy.parent.glob(copy.name + "*"))\n'
               'assert not any(orphan.parent.glob(orphan.name + "*"))\n'
               'assert not any(revoked.parent.glob(revoked.name + "*"))')
        print('Job artifacts: expired copy and receipt collected, same-digest deployment archive retained OK')
        print('Job artifacts: lost SSH reply, orphan and intent reclaimed, metrics back to zero OK')
        return
    upload = dict(digest=digest, name='report.txt', total_size=len(data), media_type='text/plain',
                  retention_days=7, data=base64.b64encode(data).decode(), complete=True)
    account = sys.stdin.readline().strip().encode()

    def login():
        req = Request(base + '/api/v1/auth/login', account, {'Content-Type': 'application/json'})
        with urlopen(req, timeout=12) as response:
            return json.load(response)['token']

    def logout(token):
        req = Request(base + '/api/v1/auth/logout', b'', {'Authorization': 'Bearer ' + token})
        with urlopen(req, timeout=5) as response:
            assert response.status == 204

    def interrupted(body, suffix):
        token = login()
        worker('(p.parent.parent / "hold-artifact").touch(exist_ok=False)')
        with ThreadPoolExecutor(max_workers=1) as pool:
            pending = pool.submit(api, body, 403, suffix, token)
            try:
                worker('''import time
deadline = time.monotonic() + 9
while not (p.parent.parent / 'artifact-ready').exists():
    assert time.monotonic() < deadline
    time.sleep(.05)
''')
                logout(token)
            finally:
                worker('(p.parent.parent / "hold-artifact").unlink()\n'
                       '(p.parent.parent / "artifact-ready").unlink(missing_ok=True)')
            rejected = pending.result(timeout=20)
            assert set(rejected) == {'error', 'code', 'message', 'details'} and rejected['code'] == 'server_access_denied'

    worker('p.parent.mkdir(exist_ok=True)\nwith p.open("xb") as f: f.truncate(1 << 20)\n'
           'with (p.parent.parent / "artifact-quota-mib").open("x") as f: f.write("1\\n")')
    try:
        assert api(dict(upload, retention_days=3650), 507)['error'] == 'artifact_storage_full'
        assert not api()['items']
        metrics(0, 0)
    finally:
        worker('(p.parent.parent / "artifact-quota-mib").unlink()\np.unlink()')
    first = api(dict(upload, complete=False, data=base64.b64encode(data[:4]).decode()))
    assert first['transfer']['received'] == 4 and not api()['items']
    # The first four bytes reserve the entire report. A second upload that
    # would fit with only four bytes charged must never reach the worker.
    oversized = bytes((1 << 20) - 4)
    denied = hashlib.sha256(oversized).hexdigest()
    rejected = api(dict(upload, digest=denied, total_size=len(oversized), complete=False,
                        data=base64.b64encode(oversized[:4]).decode()), 507)
    assert rejected['code'] == 'workflow_artifact_quota_exceeded' and not api()['items']
    worker(f'assert not any(p.parent.glob("job-{denied}*"))')
    metrics(1, 0)
    active = login()
    assert api() == dict(items=[])
    assert api(token=active) == dict(items=[], workflow_usage=dict(
        running=0, parallel_limit=3, workspace_limit_bytes=193 << 20, workspace_per_slot_bytes=(193 << 20) // 3,
        artifact_bytes=len(data), artifact_limit_bytes=1 << 20))
    print(ARTIFACT_QUOTA_OK)
    result = api(dict(upload, offset=4, data=base64.b64encode(data[4:]).decode()), token=active)
    assert result['transfer']['complete']
    saved, = api()['items']
    assert saved == result['artifact'] and saved['digest'] == digest
    from datetime import datetime
    days = (datetime.fromisoformat(saved['retention_until']) - datetime.fromisoformat(saved['created_at'])).days
    assert days == 7
    api(dict(upload, total_size=len(data) + 1), 400)
    api(dict(upload, retention_days=1, media_type='text/html', digest=digest.upper()))
    assert api()['items'] == [saved]
    assert base64.b64decode(api(suffix='/' + digest)['data']) == data
    part = api(suffix='/' + digest.upper() + '?offset=1&length=5')
    assert part == dict(offset=1, total_size=len(data), complete=False, digest=digest,
                        data=base64.b64encode(data[1:6]).decode())
    end = api(suffix=f'/{digest}?offset={len(data)}')
    assert end['complete'] and end['data'] == ''
    api(expected=400, suffix=f'/{digest}?offset={len(data)+1}')
    contract.require(ARTIFACTS)
    worker(paths + f'assert copy.read_bytes() == {data!r}\n'
           'assert copy.with_suffix(".lock").is_file()\n'
           'with archive.open("xb") as f: f.write(copy.read_bytes())')
    metrics(1, 0)
    # Atomically install a short-lived adapter. It forwards the request to the
    # real worker before delaying, corrupting or dropping its reply.
    adapter = Path(__file__).with_name('demo-relay-fault.py').read_text(encoding='utf-8')
    worker(f'''
bin_dir = p.parent.parent / 'bin'
node = bin_dir / 'jewel-node'
real = node.with_suffix('.real')
real.hardlink_to(node)
shim = bin_dir / 'upload-fault'
shim.write_text('#!/usr/bin/python3 -I\\n' + {adapter!r})
shim.chmod(0o755)
shim.replace(node)
''')
    try:
        interrupted(None, '/' + digest)
        interrupted(dict(upload, digest=revoked, total_size=len(revoked_data),
                         data=base64.b64encode(revoked_data).decode()), '')
        assert api(token=active)['items'] == [saved]
        assert base64.b64decode(api(suffix='/' + digest, token=active)['data']) == data
        api(expected=404, suffix='/' + revoked)
        logout(active)
        worker('(p.parent.parent / "corrupt-artifact").touch(exist_ok=False)')
        assert api(expected=502, suffix='/' + digest)['code'] == 'artifact_relay_failed'
        worker('(p.parent.parent / "corrupt-artifact").unlink()')
        api(dict(upload, digest=lost, total_size=len(lost_data), data=base64.b64encode(lost_data).decode()), 502)
    finally:
        worker('node = p.parent.parent / "bin/jewel-node"\nnode.with_suffix(".real").replace(node)')
    worker(paths + f'assert orphan.read_bytes() == {lost_data!r}\n'
           f'assert revoked.read_bytes() == {revoked_data!r}\n'
           'assert orphan.with_suffix(".lock").is_file()\n'
           '(p.parent.parent / "dropped-upload").unlink()')
    assert api()['items'] == [saved]
    api(expected=404, suffix='/' + lost)
    metrics(1, 2)
    print('Job artifacts: logout during upload and download, independent session and corrupt body rejected OK')
    # Age only the fixture receipts inside the disposable volume. The rest of the demo
    # spans multiple collector cycles; check actual removal before the restart.
    volume = project + '_jewel-data'
    labels = json.loads(subprocess.check_output(['docker', 'volume', 'inspect', volume], timeout=10))[0]['Labels']
    assert labels['com.docker.compose.project'] == project and labels['com.docker.compose.volume'] == 'jewel-data'
    subprocess.run([*helper(project), '--network', 'none', '--pull', 'never', '--read-only',
                    '--user', '10001:10001', '--mount', f'type=volume,src={volume},dst=/data',
                    os.environ['JEWEL_DEMO_PYTHON'], 'python3', '-I', '-c', '''
import sqlite3, sys
with sqlite3.connect('file:/data/jewel.db?mode=rw', uri=True, timeout=10) as db:
    assert db.execute('UPDATE artifacts SET retention_until=CURRENT_TIMESTAMP WHERE digest=? '
                      'AND digest IN (SELECT digest FROM artifact_sources WHERE job_id=?)', sys.argv[1:3]).rowcount == 1
    assert db.execute('UPDATE artifact_uploads SET due=0 WHERE digest IN (?,?) AND server_id IN '
                       '(SELECT server_id FROM artifact_sources WHERE digest=? AND job_id=?)',
                      (sys.argv[3], sys.argv[4], sys.argv[1], sys.argv[2])).rowcount == 2
''', digest, job.rsplit('/', 1)[1], lost, revoked], check=True, timeout=20)
    print('Job artifacts: HTTP 507, retry, verified binding, immutable size and retention, download OK')


if __name__ == '__main__':
    exercise(sys.argv[1], sys.argv[2:] == ['--verify-cleanup'])
