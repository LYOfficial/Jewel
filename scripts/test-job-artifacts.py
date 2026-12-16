# SPDX-License-Identifier: GPL-3.0-or-later
"""Check disk admission and metadata against the disposable SSH worker."""
import base64
import hashlib
import json
import os
import re
import subprocess
import sys
from urllib.error import HTTPError
from urllib.request import Request, urlopen


def exercise(job):
    if not re.fullmatch(r'jewel-e2e-[a-f0-9]{20}', os.environ['COMPOSE_PROJECT_NAME']):
        raise SystemExit('Only run against the disposable project')

    def worker(script):
        subprocess.run(['docker', 'compose', 'exec', '-T', '--user', 'jewel', 'sshd-worker',
                        'python3', '-I', '-c', 'from pathlib import Path\n'
                        'p = Path("/home/jewel/.jewel/artifacts/quota-test")\n' + script],
                       check=True, timeout=15)

    def api(body=None, expected=200, suffix=''):
        req = Request(job + '/artifacts' + suffix, None if body is None else json.dumps(body).encode(),
                      {'Authorization': 'Bearer ' + os.environ['JEWEL_API_TOKEN'], 'Content-Type': 'application/json'})
        try:
            response = urlopen(req, timeout=20)
        except HTTPError as error:
            response = error
        with response:
            assert response.status == expected, (response.status, expected)
            return json.load(response)

    data = b'presubmit report\n'
    digest = hashlib.sha256(data).hexdigest()
    upload = dict(digest=digest, name='report.txt', total_size=len(data), media_type='text/plain',
                  retention_days=7, data=base64.b64encode(data).decode(), complete=True)
    worker('p.parent.mkdir(exist_ok=True)\nwith p.open("xb") as f: f.truncate(8 << 30)')
    try:
        assert api(dict(upload, retention_days=3650), 507)['error'] == 'artifact_storage_full'
        assert not api()['items']
    finally:
        worker('p.unlink()')
    first = api(dict(upload, complete=False, data=base64.b64encode(data[:4]).decode()))
    assert first['transfer']['received'] == 4 and not api()['items']
    result = api(dict(upload, offset=4, data=base64.b64encode(data[4:]).decode()))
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
    print('Job artifacts: HTTP 507, retry, verified binding, immutable size and retention, download OK')


if __name__ == '__main__':
    exercise(sys.argv[1])
