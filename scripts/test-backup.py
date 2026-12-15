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
import tomllib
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
    config = root / 'instance.toml'
    config.write_text(f'[data]\ndir = {json.dumps(str(data))}\n[http]\nport = 1\n'
                      '[import]\nmax_mib = 32\n[bench]\nmax_cents = 7\n', encoding='utf8')
    env = {k: v for k, v in os.environ.items() if not k.startswith('JEWEL_')}
    env.update(JEWEL_CONFIG=str(config), JEWEL_API_TOKEN=token, JEWEL_MASTER_KEY=key,
               JEWEL_HTTP_PORT='2', JEWEL__HTTP__PORT=str(port), JEWEL_PROXY_ENABLED='0',
               JEWEL_IMPORT_MAX_MIB='64', JEWEL__IMPORT__READONLY='false',
               JEWEL_PROXY_GLOBAL_RPS='300', JEWEL__PROXY__DOMAIN_RPS='40', JEWEL__PROXY__HSTS_SECONDS='0')
    model_secret = secrets.token_hex(32)

    def doctor(failed=None, **overrides):
        result = subprocess.run([jewel, 'doctor'], env=dict(env, **overrides), capture_output=True,
                                encoding='utf8', timeout=30)
        for value in (token, key, model_secret, overrides.get('JEWEL_MASTER_KEY')):
            if value:
                assert value not in result.stdout + result.stderr
        assert bool(result.returncode) == bool(failed), (result.stdout, result.stderr)
        assert [line for line in result.stdout.splitlines() if line.endswith(': failed')] == (
            [failed + ': failed'] if failed else [])

    def cli(*args, error=None):
        p = subprocess.run([jewel, *args], env=env, capture_output=True, encoding='utf8', timeout=30)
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
    for invalid in [dict(JEWEL__HTTP__PORT='invalid'), dict(JEWEL__HTTP__PORT='0'),
                    dict(JEWEL_CONFIG=str(root / 'missing')), dict(JEWEL__UNKNOWN__FIELD=key)]:
        result = subprocess.run([jewel, 'doctor'], env=dict(env, **invalid), capture_output=True,
                                encoding='utf8', timeout=30)
        assert result.returncode and key not in result.stderr and not result.stdout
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
    manifest = json.loads((backup / 'manifest.json').read_text())
    assert manifest['format'] == 3
    snapshot = 'jewel.restored.toml'
    settings = tomllib.loads((backup / snapshot).read_text(encoding='utf8'))
    assert settings['http']['port'] == port and settings['bench']['max_cents'] == 7
    assert settings['import']['max_mib'] == 64 and not settings['import']['readonly']
    assert not settings['proxy']['enabled'] and Path(settings['data']['dir']) == data
    assert settings['proxy']['global_rps'] == 300 and settings['proxy']['domain_rps'] == 40
    assert settings['proxy']['hsts_seconds'] == 0
    assert not (backup / 'bootstrap-admin.txt').exists()
    for file in backup.rglob('*'):
        if file.is_file():
            assert all(v.encode() not in file.read_bytes() for v in (token, key, model_secret))
    if os.name == 'nt':
        for file in (repo / 'objects').rglob('*'):
            if file.is_file():
                file.chmod(0o600)
    shutil.rmtree(data)
    for file in [backup / 'jewel.db', backup / repo.relative_to(data) / 'HEAD', backup / snapshot]:
        original = file.read_bytes()
        file.write_bytes(original + b'corrupt')
        cli('restore', '--input', backup, error='checksum mismatch')
        assert not repo.exists() and not (data / 'jewel.db').exists() and not (data / snapshot).exists()
        file.write_bytes(original)
    cli('restore', '--input', backup)
    assert (data / snapshot).read_bytes() == (backup / snapshot).read_bytes()
    assert not (data / 'jewel.toml').exists()
    print('TOML, flat and nested overrides, invalid fields, verified inactive configuration restore OK')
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
    del manifest['sha256'][snapshot]
    (backup / snapshot).unlink()
    for version in (2, 1):
        manifest['format'] = version
        if version == 1:
            del manifest['sha256']
        (backup / 'manifest.json').write_text(json.dumps(manifest), encoding='utf8')
        target = root / f'legacy-{version}'
        env.update(JEWEL_DATA_DIR=str(target))
        cli('restore', '--input', backup)
        assert (target / 'jewel.db').is_file() and not (target / snapshot).exists()
    print('Legacy v1 and v2 restores OK')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        exercise(Path(temp))
