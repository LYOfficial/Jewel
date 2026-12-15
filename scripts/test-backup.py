# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise a real offline backup after abrupt shutdown, then restore from scratch."""
import base64
import json
import os
from pathlib import Path
import runpy
import secrets
import shutil
import socket
import subprocess
import tempfile
import time
from urllib.error import URLError
from urllib.request import urlopen


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api, jewel = fixture['api'], fixture['JEWEL']


def exercise(root):
    data, backup = root / 'data', root / 'snapshot'
    repo = data / 'repos' / 'admin' / 'demo.git'
    token = secrets.token_hex(32)
    key = base64.b64encode(secrets.token_bytes(32)).decode()
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    base = f'http://127.0.0.1:{port}'
    api.__globals__['base'] = base
    env = dict(os.environ, JEWEL_DATA_DIR=str(data), JEWEL_API_TOKEN=token, JEWEL_MASTER_KEY=key,
               JEWEL_HTTP_HOST='127.0.0.1', JEWEL_HTTP_PORT=str(port), JEWEL_PROXY_ENABLED='0')
    model_secret = secrets.token_hex(32)

    def doctor(failed=None, **overrides):
        result = subprocess.run([jewel, 'doctor'], env=dict(env, **overrides), capture_output=True,
                                text=True, timeout=30)
        for value in (token, key, model_secret, overrides.get('JEWEL_MASTER_KEY')):
            if value:
                assert value not in result.stdout + result.stderr
        assert bool(result.returncode) == bool(failed), (result.stdout, result.stderr)
        assert [line for line in result.stdout.splitlines() if line.endswith(': failed')] == (
            [failed + ': failed'] if failed else [])

    def cli(*args, error=None):
        p = subprocess.run([jewel, *args], env=env, capture_output=True, text=True, timeout=30)
        if error:
            assert p.returncode and error in p.stderr, (p.stdout, p.stderr)
        else:
            assert not p.returncode, (p.stdout, p.stderr)

    def serve():
        server = subprocess.Popen([jewel, 'serve'], env=env, stdout=subprocess.DEVNULL)
        try:
            for _ in range(200):
                try:
                    with urlopen(base + '/readyz', timeout=1):
                        return server
                except URLError:
                    assert server.poll() is None
                    time.sleep(.05)
            raise TimeoutError('startup')
        except BaseException:
            server.kill()
            server.wait(timeout=10)
            raise

    def git(*args, cwd=repo):
        return subprocess.check_output(['git', '-C', cwd, *args])

    doctor()
    assert not list(data.iterdir())
    master_check = 'master key (JEWEL_MASTER_KEY)'
    doctor(master_check, JEWEL_MASTER_KEY='')
    doctor(master_check, JEWEL_MASTER_KEY='malformed-secret')
    doctor('http port available or ready', JEWEL_HTTP_PORT='invalid')
    marker = data / '.restore-in-progress'
    marker.touch()
    doctor('restore complete')
    marker.unlink()
    broken = data / 'jewel.db'
    broken.write_bytes(b'broken SQLite file')
    doctor('SQLite database')
    assert broken.read_bytes() == b'broken SQLite file'
    broken.unlink()
    server = serve()
    try:
        cli('backup', '--output', backup, error='data directory in use')
        cli('migrate', error='data directory in use')
        api('models', dict(name='offline', model='demo', base_url='https://fixture.invalid/v1',
                           api_key=model_secret), token, 201)
        doctor()
        wrong = base64.b64encode(secrets.token_bytes(32)).decode()
        doctor(master_check, JEWEL_MASTER_KEY=wrong)
        api('repositories', dict(owner='admin', name='demo'), token, 201)
        api('repositories', dict(owner='admin', name='empty'), token, 201)
        work = root / 'work'
        work.mkdir()
        git('init', '-qb', 'main', cwd=work)
        (work / 'hello.txt').write_text('original\n')
        git('add', '.', cwd=work)
        git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '-qm', 'seed', cwd=work)
        git('push', '-q', str(repo), 'main', 'HEAD:refs/tags/v1', 'HEAD:refs/jewel/runs/saved', cwd=work)
        refs = git('show-ref')
        task = api('tasks', dict(owner='admin', repository='demo', title='恢复验证'), token, 201)
        run = api(f"tasks/{task['id']}/runs", {}, token, 201)['id']
        api(f'runs/{run}/transition', dict(state='Paused', message='待恢复'), token)
        history = api(f'runs/{run}/events', token=token)
        assert history['items'][-1]['message'] == '待恢复'
    finally:
        server.kill()
        server.wait(timeout=10)
    assert (data / 'jewel.db-wal').stat().st_size > 0
    cli('backup', '--output', backup)
    cli('backup', '--output', backup, error='already exists')
    cli('restore', '--input', backup, error='empty data directory')
    assert json.loads((backup / 'manifest.json').read_text())['format'] == 2
    assert not (backup / 'bootstrap-admin.txt').exists()
    for file in backup.rglob('*'):
        if file.is_file():
            assert all(v.encode() not in file.read_bytes() for v in (token, key, model_secret))
    if os.name == 'nt':
        for file in (repo / 'objects').rglob('*'):
            if file.is_file():
                file.chmod(0o600)
    shutil.rmtree(data)
    for file in [backup / 'jewel.db', backup / repo.relative_to(data) / 'HEAD']:
        original = file.read_bytes()
        file.write_bytes(original + b'corrupt')
        cli('restore', '--input', backup, error='checksum mismatch')
        assert not repo.exists() and not (data / 'jewel.db').exists()
        file.write_bytes(original)
    cli('restore', '--input', backup)
    doctor(master_check, JEWEL_MASTER_KEY=wrong)
    doctor()
    print('Doctor: fresh, running, corrupt and restored databases, interrupted restore and key mismatch OK')
    cli('migrate')
    assert git('show-ref') == refs
    assert git('show', 'main:hello.txt').strip() == b'original'
    server = serve()
    try:
        assert api(f'runs/{run}/events', token=token) == history
        assert api(f'runs/{run}', token=token)['state'] == 'Paused'
        assert len(api('repositories', token=token)['items']) == 2
    finally:
        server.terminate()
        server.wait(timeout=10)
    print('Offline lock, WAL snapshot, checksum rejection, fresh restore, migration, Git refs and Run replay OK')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        exercise(Path(temp))
