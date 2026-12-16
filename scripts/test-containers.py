# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise a separate, networkless Docker Engine over deployment SSH."""
import json
import os
import subprocess
import sys
import time
from urllib.error import HTTPError
from urllib.request import Request, urlopen


def compose(*args, data=None):
    return subprocess.check_output(['docker', 'compose', *args], input=data, timeout=45).decode().strip()


def docker(*args):
    return compose('exec', '-T', 'demo-engine', 'docker', *args)


def main(base, deploy, worker, revision):
    session = sys.stdin.readline().strip()

    def api(method, *, server=deploy, token=session, expected=200, **params):
        req = Request(f'{base}/api/v1/servers/{server}/docker', json.dumps(dict(method=method, **params)).encode(),
                      {'Content-Type': 'application/json', 'Authorization': f'Bearer {token}'})
        try:
            with urlopen(req, timeout=35) as response:
                assert response.status == expected, (method, response.status)
                return json.load(response)['docker']
        except HTTPError as exc:
            assert exc.code == expected, (method, exc.code, exc.read()[:300])

    for service in ('jewel', 'sshd-worker'):
        compose('exec', '-T', service, 'test', '!', '-S', '/var/run/docker.sock')
    api('ps', token=os.environ['JEWEL_API_TOKEN'], expected=403)
    api('ps', server=worker, expected=409)
    assert api('info')['rootless'] is False
    source = 'python:3.11-slim'
    original = docker('create', '--network=none', '--name', 'external', source)
    archive = subprocess.check_output(['docker', 'compose', 'exec', '-T', 'jewel', 'git', '-C',
                                       '/data/repos/acme/e2e-api.git', 'archive', revision, 'health.py'], timeout=20)
    compose('exec', '-T', 'demo-engine', 'docker', 'cp', '-', 'external:/', data=archive)
    labels = ['managed=true', 'repo=acme/e2e-api', 'env=demo']

    def image(sha, pin=False, repo='demo'):
        flags = []
        for label in labels + ['deployment=' + sha[:10], 'revision=' + sha, 'pinned=' + str(pin).lower()]:
            flags.extend(['--change', 'LABEL io.jewel.' + label])
        return docker('commit', *flags, 'external', repo + ':' + sha)

    protected = image(revision)
    pinned = image('1' * 40, True)
    time.sleep(1.1)  # Keep old newer than the pinned fixtures, even at second resolution.
    old = image('2' * 40)
    time.sleep(1.1)  # Docker image creation timestamps have second resolution.
    live = image('3' * 40)
    rebuilt = image('3' * 40, repo='rebuilt')
    app = docker('run', '-d', '--name', 'health', '--network=none', '-e', 'DEMO_KEY=private-value', live,
                 'python', '-u', '-c', 'print("service started\\ndemo-secret\\npassword=hidden"); import runpy; runpy.run_path("/health.py",run_name="__main__")')
    hidden = docker('create', '--network=none', '--label', 'io.jewel.sandbox=true', source)
    items = {c['id']: c for c in api('ps')['items']}
    assert set(items) == {app, original} and not items[original]['owner']
    assert items[app]['owner']['repo'] == 'acme/e2e-api'
    api('inspect', resource=hidden, expected=403)
    api('rm', resource=original, confirmation='external', expected=403)
    api('rm', resource=original, confirmation='external', managed=True, expected=422)
    api('restart', resource=app, confirmation='other', expected=409)
    before = api('inspect', resource=app)
    assert 'DEMO_KEY' in before['env_names'] and 'private-value' not in str(before)
    log = api('logs', resource=app)['logs']
    assert 'service started' in log and 'hidden' not in log and 'demo-secret' not in log and log.count('[REDACTED]') == 2
    stats = api('stats', resource=app)
    assert stats['memory'] and stats['memory'] > 0 and stats['cpu'] is not None and stats['rx'] >= 0, stats
    api('restart', resource=app, confirmation='health')
    after = api('inspect', resource=app)
    assert before['started_at'] != after['started_at'] and after['state'] == 'running'
    assert 'ok' in docker('exec', app, 'python', '-c', 'from urllib.request import urlopen;print(urlopen("http://127.0.0.1:8080/healthz").read())')
    assert not any(i['reclaimable'] for i in api('images.ls')['items'])
    # Two builds of the latest revision must not evict the preceding one.
    assert not any(i['reclaimable'] for i in api('images.prune', keep=2)['items'])
    plan = api('images.prune', keep=1)
    assert {i['id'] for i in plan['items'] if i['reclaimable']} == {old}, plan
    assert {i['id'] for i in plan['items'] if i['pinned']} == {protected, pinned}
    api('images.prune', keep=2, confirmation=plan['preview'], expected=409)
    assert docker('image', 'inspect', '--format', '{{.Id}}', old) == old
    result = api('images.prune', keep=1, confirmation=plan['preview'])
    assert result['removed'] == [old]
    ids = {i['id'] for i in api('images.ls')['items']}
    assert old not in ids and {live, rebuilt, pinned, protected} <= ids
    assert docker('inspect', '--format', '{{.Id}}', original) == original
    print('Engine: masked logs, CPU/memory, restart, unmanaged rejection, stale preview and rollback pins OK', stats)


if __name__ == '__main__':
    main(*sys.argv[1:])
