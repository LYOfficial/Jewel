# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the original SSH checkout while an actual model call is in flight."""
import hashlib
import json
import os
import subprocess
import sys
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen


assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')
session = sys.stdin.readline().strip()
static = os.environ['JEWEL_API_TOKEN']


def api(path, body=None, status=200, token=session):
    req = Request(sys.argv[1] + '/api/v1/' + path, None if body is None else json.dumps(body).encode(),
                  {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
    try:
        response = urlopen(req, timeout=15)
    except HTTPError as error:
        response = error
    with response:
        assert response.status == status, (path, response.status, status)
        if path.endswith('/file') and status == 200:
            assert response.headers['Cache-Control'] == 'private, no-store'
        raw = response.read()
        return json.loads(raw) if raw else None


def compose(service, *args):
    return subprocess.check_output(['docker', 'compose', 'exec', '-T', service, *args], text=True, timeout=40)


def wait_for(read):
    deadline = time.monotonic() + 30
    while time.monotonic() < deadline:
        value = read()
        if value:
            return value
        time.sleep(.2)
    raise AssertionError('timed out waiting for handoff: ' + str(api(run)))


task = api('tasks', dict(owner='acme', repository='e2e-api', title='Workspace handoff',
                         description='Preserve the intermediate test edit'), 201)
run = 'runs/' + api('tasks/' + task['id'] + '/runs', {}, 201)['id']
api(run + '/dispatch', {}, 202)
compose('mock-llm', 'python', '-c', '''import time,pathlib
deadline=time.monotonic()+30
while not pathlib.Path('/tmp/handoff').exists():
    assert time.monotonic()<deadline
    time.sleep(.1)''')
preview = api(run)['takeover_preview']
attempt = preview['attempt']
root = '/home/jewel/.jewel/jobs/'
directory, = [p for p in compose('sshd-worker', 'ls', root).splitlines() if p.startswith(attempt + '-')]
original = root + directory + '/repo/test_health.py'
pending = compose('sshd-worker', 'cat', original)
assert 'agent pending' in pending
lock = run + '/takeover'
lease = api(lock, dict(expected=preview), 201)['takeover']['id']
try:
    workspace = wait_for(lambda: api(lock).get('workspace'))
    assert workspace['attempt'] == attempt and workspace['takeover_id'] == lease
    assert 'workspace' not in api(lock, token=static)
    endpoint = lock + '/file'
    request = dict(takeover_id=lease, attempt=attempt, path='test_health.py')
    api(endpoint, request, 403, static)
    api(endpoint, dict(request, attempt='old'), 409)
    api(endpoint, dict(request, takeover_id='old'), 409)
    for path in ['../checkpoint', '.git/config', '.env', 'relay.txt', 'missing']:
        api(endpoint, dict(request, path=path), 422)
    file = api(endpoint, request)
    assert file['content'] == pending and file['sha256'] == hashlib.sha256(pending.encode()).hexdigest()
    edited = pending.replace('agent pending', '人工核验通过')
    save = dict(request, content=edited, expected_sha256=file['sha256'])
    api(endpoint, dict(save, content='token=private'), 422)
    saved = api(endpoint, save)
    api(endpoint, save, 409)
    assert saved['content'] == compose('sshd-worker', 'cat', original) == edited
    assert saved == api(endpoint, request)
    events = [json.loads(e['message']) for e in api(run + '/events')['items'] if e['message'].startswith('{')]
    assert [e['kind'] for e in events if e['kind'].startswith('workspace.')] == ['workspace.ready', 'workspace.saved']
    assert '人工核验通过' not in str(events)
    api(lock + '/release', dict(takeover_id=lease, reason='End test of discarded edits'))
    api(endpoint, request, 409)
    wait_for(lambda: directory not in compose('sshd-worker', 'ls', root).splitlines())
    assert api(run)['state'] == 'Paused'
    api(run + '/transition', dict(state='Cancelled', message='End workspace test'))
finally:
    compose('mock-llm', 'rm', '-f', '/tmp/handoff')
print('Stopped single Agent, edited same SSH checkout, digest conflict, lease fencing and cleanup OK')
