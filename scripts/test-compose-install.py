# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the stock Compose service in two disposable projects, without the demo overlay."""
import base64
import fcntl
import json
import os
from pathlib import Path
import runpy
import secrets
import shutil
import subprocess
import time
from urllib.request import urlopen

import demo_endpoint
import demo_lease


ROOT = Path(__file__).resolve().parents[1]
api = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))['api']


def exercise(root, project):
    image = os.environ.get('JEWEL_IMAGE', 'jewel:local')
    env = {k: v for k, v in os.environ.items() if not k.startswith(('JEWEL_', 'COMPOSE_'))}
    env['JEWEL_IMAGE'] = image
    expected_id = subprocess.check_output(['docker', 'image', 'inspect', '--format', '{{.Id}}', image],
                                          env=env, text=True, timeout=15).strip()
    shutil.copyfile(ROOT / 'docker-compose.yml', root / 'docker-compose.yml')
    restored = project + '-restore'
    bind = demo_endpoint.binding()
    base = 'http://' + bind
    api.__globals__['base'] = base
    env.update(JEWEL_HTTP_BIND=bind, JEWEL_PUBLIC_BASE_URL=base)

    def compose(name, *args):
        return subprocess.check_output(['docker', 'compose', '-p', name, *args], cwd=root,
                                       env=env, text=True, timeout=120).strip()

    def run(name, *args):
        return compose(name, 'run', '--rm', '-T', '--no-deps', '--pull', 'never', *args)

    def start(name, key_started=None):
        started = time.monotonic()
        compose(name, 'up', '-d', '--no-build', '--pull', 'never', '--wait', '--wait-timeout', '60', 'jewel')
        if compose(name, 'port', 'jewel', '3000') != bind:
            raise RuntimeError('Unexpected installation endpoint')
        ident = compose(name, 'ps', '-q', 'jewel')
        record, = json.loads(subprocess.check_output(['docker', 'inspect', ident], env=env, timeout=15))
        if record['Image'] != expected_id:
            raise RuntimeError('Installation container does not match the loaded image')
        with urlopen(base + '/readyz', timeout=5) as response:
            assert json.load(response)['status'] == 'ready'
        if key_started is not None:
            ready = time.monotonic_ns()
            print(f'Key generation through first verified /readyz: {(ready-key_started)/1e9:.2f}s', flush=True)
            if 'JEWEL_INSTALL_START_NS' in os.environ:
                loading = int(os.environ['JEWEL_INSTALL_START_NS'])
                if not 0 < loading <= key_started:
                    raise ValueError('Invalid installation start on the guest monotonic clock')
                elapsed = ready - loading
                print(f'Local archive load through first verified /readyz: {elapsed/1e9:.2f}s '
                      f'(600s target: {"met" if elapsed <= 600_000_000_000 else "missed"})', flush=True)
        with urlopen(base + '/', timeout=5) as response:
            html = response.read()
            assert b'Jewel' in html and b'/manifest.webmanifest' in html
        with urlopen(base + '/sw.js', timeout=5) as response:
            worker = response.read()
            assert b'appReconnect' in worker and b'__JEWEL_' not in worker
            assert response.headers['Cache-Control'] == 'no-cache'
        with urlopen(base + '/manifest.webmanifest', timeout=5) as response:
            icons = json.load(response)['icons']
            assert {icon['sizes'] for icon in icons} == {'192x192', '512x512'}
        for icon in icons:
            assert icon['src'].startswith('/assets/')
            with urlopen(base + icon['src'], timeout=5) as response:
                assert response.headers.get_content_type() == 'image/png' and response.read(8) == b'\x89PNG\r\n\x1a\n'
        host = record['HostConfig']
        assert host['ReadonlyRootfs'] and 'ALL' in host['CapDrop']
        assert any(opt.startswith('no-new-privileges') for opt in host['SecurityOpt'])
        assert record['NetworkSettings']['Ports']['3000/tcp'] == [{'HostIp': '127.0.0.1', 'HostPort': bind.split(':')[1]}]
        data, = [m for m in record['Mounts'] if m['Destination'] == '/data']
        assert data['Type'] == 'volume' and data['RW'] and data['Name'] == name + '_jewel-data'
        assert compose(name, 'exec', '-T', 'jewel', 'id', '-u') == '10001'
        compose(name, 'exec', '-T', 'jewel', 'test', '!', '-e', '/var/run/docker.sock')
        compose(name, 'exec', '-T', 'jewel', 'jewel', 'doctor')
        print(f'{name}: ready, embedded UI, non-root, read-only root and doctor OK ({time.monotonic()-started:.2f}s)')
        return data['Name']

    def git(*args):
        return subprocess.check_output(['git', *args], cwd=root, timeout=30, text=True,
                                       env=dict(env, GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='1',
                                                GIT_CONFIG_KEY_0='http.extraHeader',
                                                GIT_CONFIG_VALUE_0='Authorization: Bearer ' + session)).strip()

    try:
        key_started = time.monotonic_ns()
        key = run(project, 'jewel', 'gen-master-key')
        assert len(base64.b64decode(key, validate=True)) == 32
        with (root / '.env').open('x') as config:
            config.write(f'JEWEL_MASTER_KEY={key}\n')
        volume = start(project, key_started)
        bootstrap = compose(project, 'exec', '-T', 'jewel', 'cat', '/data/bootstrap-admin.txt')
        session = api('auth/login', dict(line.split('=', 1) for line in bootstrap.splitlines()))['token']
        account = dict(username='admin', password=secrets.token_hex(24))
        api('auth/change-password', account, session)
        api('repositories', dict(owner='admin', name='demo', visibility='private'), session, 201)
        api('models', dict(name='offline', model='demo', base_url='https://fixture.invalid/v1',
                           api_key=secrets.token_hex(24)), session, 201)
        url = base + '/git/admin/demo.git'
        git('init', '-qb', 'main', 'seed')
        (root / 'seed/README.md').write_text('Private repository\n')
        git('-C', 'seed', 'add', 'README.md')
        git('-C', 'seed', '-c', 'user.name=Demo', '-c', 'user.email=test@localhost', 'commit', '-qm', 'seed')
        git('-C', 'seed', 'push', '-q', url, 'main')
        head = git('-C', 'seed', 'rev-parse', 'HEAD')
        assert git('ls-remote', url, 'refs/heads/main') == head + '\trefs/heads/main'
        print(f'Private push verified: main {head}', flush=True)
        task = api('tasks', dict(owner='admin', repository='demo', title='Restore'), session, 201)['id']
        path = 'runs/' + api(f'tasks/{task}/runs', {}, session, 201)['id']
        api(path + '/transition', dict(state='Paused', message='restore test'), session)
        history = api(path + '/events', token=session)
        assert history['items']
        compose(project, 'stop', 'jewel')
        run(project, 'jewel', 'backup', '--output', '/data/backups/pre-upgrade')
        # Keep the source volume, but release its network before starting the restore project.
        compose(project, 'down')
        run(restored, '-v', volume + ':/original:ro', 'jewel', 'restore', '--input', '/original/backups/pre-upgrade')
        run(restored, 'jewel', 'migrate')
        destination = start(restored)
        assert destination != volume
        session = api('auth/login', account)['token']
        assert api(path, token=session)['state'] == 'Paused' and api(path + '/events', token=session) == history
        git('clone', '-q', url, 'copy')
        assert git('-C', 'copy', 'rev-parse', 'HEAD') == head
        assert (root / 'copy/README.md').read_bytes() == (root / 'seed/README.md').read_bytes()
        print(f'Restored {volume} -> {destination}: main {head}, Paused with {len(history["items"])} events')
        print('Fresh Compose install, private push, offline backup, second-volume restore, migration, login, Git and Run replay OK')
    finally:
        try:
            compose(restored, 'down', '--volumes')
        finally:
            compose(project, 'down', '--volumes')
        (root.parent / 'owner').unlink()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Installation verification requires Python assertions')
    for key in ('NO_PROXY', 'no_proxy'):
        os.environ[key] = '127.0.0.1,localhost,' + os.environ.get(key, '')
    demo_endpoint.local_engine()
    lease = demo_lease.begin('install')
    fd = os.open(lease, os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        try:
            exercise(lease / 'work', lease.name)
        finally:
            shutil.rmtree(lease / 'work')
            if not (lease / 'owner').exists():
                lease.rmdir()
    finally:
        os.close(fd)
