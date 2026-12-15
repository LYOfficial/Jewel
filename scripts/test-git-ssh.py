# SPDX-License-Identifier: GPL-3.0-or-later
"""Use stock Git and OpenSSH with ephemeral, pinned keys and an isolated Jewel."""
import os
from contextlib import closing
from pathlib import Path
import runpy
import secrets
import sqlite3
import subprocess
import tempfile


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']


def exercise(root):
    host = root / 'host'
    key = root / 'client'
    known = root / 'known_hosts'
    for path in [host, key]:
        subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', path], check=True)
    os.environ.update(JEWEL_GIT_SSH_BIND='127.0.0.1:0', JEWEL_GIT_SSH_HOST_KEY=str(host))
    os.environ.pop('JEWEL_GIT_SSH_PUBLIC_PORT', None)
    with fixture['instance']() as (data, admin, _):
        endpoint = api('status', token=admin)['git_ssh']
        port = endpoint['port']
        assert endpoint['fingerprint'] == subprocess.check_output(['ssh-keygen', '-lf', host]).decode().split()[1]
        known.write_text(f'[127.0.0.1]:{port} ' + host.with_suffix('.pub').read_text())
        ssh = f'ssh -F none -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile="{known.as_posix()}" -i "{key.as_posix()}"'
        env = dict(os.environ, GIT_SSH_COMMAND=ssh, GIT_SSH_VARIANT='ssh', GIT_TERMINAL_PROMPT='0',
                   GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.extraHeader', GIT_CONFIG_VALUE_0='Authorization: Bearer ' + admin)

        def git(*args, fail=False):
            p = subprocess.run(['git', *args], cwd=root, env=env, timeout=30, capture_output=True)
            assert fail == bool(p.returncode), (args, p.returncode, p.stderr[:500])
            return p.stdout

        remote = f'ssh://git@127.0.0.1:{port}/admin/demo.git'
        http = api.__globals__['base'] + '/git/admin/demo.git'
        api('repositories', dict(owner='admin', name='demo', default_branch='trunk'), admin, 201)
        git('ls-remote', remote, fail=True)
        body = dict(title='demo', public_key=key.with_suffix('.pub').read_text())
        api('git-keys', body, fixture['STATIC'], 403)
        api('git-keys', dict(body, public_key='invalid'), admin, 400)
        api('git-keys', body, admin, 201)
        api('git-keys', body, admin, 409)
        item, = api('git-keys', token=admin)['items']
        assert item['fingerprint'] == subprocess.check_output(['ssh-keygen', '-lf', key]).decode().split()[1]
        fixture['Provider'].restart()
        port = api('status', token=admin)['git_ssh']['port']
        remote = f'ssh://git@127.0.0.1:{port}/admin/demo.git'
        known.write_text(f'[127.0.0.1]:{port} ' + host.with_suffix('.pub').read_text())
        git('init', '-qb', 'trunk')
        payload = secrets.token_bytes(3 * 1024 * 1024)
        (root / 'payload.bin').write_bytes(payload)
        git('add', 'payload.bin')
        git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '-qm', 'seed')
        git('push', remote, 'trunk')
        sha = git('rev-parse', 'HEAD').strip()
        bare = data / 'repos/admin/demo.git'
        git('-C', bare, 'update-ref', 'refs/jewel/runs/hidden', sha.decode())
        git('clone', '-q', remote, 'via-ssh')
        git('clone', '-q', http, 'via-http')
        for clone in ('via-ssh', 'via-http'):
            assert (root / clone / 'payload.bin').read_bytes() == payload
        git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '--allow-empty', '-qm', 'change')
        for i, url in enumerate([remote, http]):
            git('push', url, f'HEAD:refs/heads/topic{i}')
            git('push', '--force', url, 'HEAD:refs/heads/trunk', fail=True)
            git('push', url, 'HEAD:refs/heads/main', fail=True)
            git('push', url, 'HEAD:refs/jewel/runs/private', fail=True)
            refs = git('ls-remote', url)
            assert b'refs/jewel' not in refs and sha + b'\trefs/heads/trunk' in refs
        api('repositories/admin/demo/commit', dict(branch='trunk', expected_head=sha.decode(), message='change',
            author_email='demo@example.org', changes=[dict(path='demo.txt', content='hello')]), admin, 403)
        api(f"git-keys/{item['id']}/remove", {}, admin, 204)
        git('ls-remote', remote, fail=True)
        assert not api('git-keys', token=admin)['items']
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            assert db.execute("SELECT count(*) FROM audit_log WHERE event LIKE '%git.key.%'").fetchone()[0] == 2
        print('Git SSH and HTTP: pinned host, key lifecycle, 3 MiB push, clones, protected branches and hidden refs OK')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        exercise(Path(tmp))
