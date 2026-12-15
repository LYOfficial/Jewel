# SPDX-License-Identifier: GPL-3.0-or-later
"""Use stock Git and OpenSSH with ephemeral, pinned keys and an isolated Jewel."""
import gzip
import os
from contextlib import closing
from pathlib import Path
import runpy
import secrets
import sqlite3
import subprocess
import tempfile
from urllib.error import HTTPError
from urllib.request import Request, urlopen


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
        # Exercise a real chunked HTTP push beyond the old API body limit.
        extra = secrets.token_bytes(3 * 1024 * 1024)
        (root / 'next.bin').write_bytes(extra)
        git('add', 'next.bin')
        git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '-qm', 'large')
        git('-c', 'http.postBuffer=65536', 'push', http, 'HEAD:refs/heads/large')
        git('-C', 'via-http', 'fetch', 'origin', 'large')
        assert git('-C', 'via-http', 'show', 'FETCH_HEAD:next.bin') == extra

        def rpc(data, encoding, status, endpoint='git-upload-pack'):
            headers = {'Authorization': 'Bearer ' + admin, 'Content-Encoding': encoding,
                       'Content-Type': f'application/x-{endpoint}-request', 'Git-Protocol': 'version=2'}
            try:
                reply = urlopen(Request(http + '/' + endpoint, data, headers), timeout=30)
            except HTTPError as error:
                reply = error
            with reply:
                assert reply.status == status, (reply.status, status)
                return reply.read()

        query = gzip.compress(b'0014command=ls-refs\n00010000')
        refs = rpc(iter((query[:9], query[9:])), 'gzip', 200)
        assert sha + b' refs/heads/trunk' in refs and b'refs/jewel' not in refs
        rpc(query, 'deflate', 415)
        rpc(query[:-2], 'gzip', 400)
        rpc(gzip.compress(bytes(64 * 1024 * 1024 + 1), compresslevel=1), 'gzip', 413)
        # A corrupted trailer must be rejected before receive-pack can delete a ref.
        old = git('rev-parse', 'HEAD').strip()
        delete = old + b' ' + b'0' * 40 + b' refs/heads/large\0report-status\n'
        body = gzip.compress(f'{len(delete)+4:04x}'.encode() + delete + b'0000')
        rpc(body[:-1], 'gzip', 400, 'git-receive-pack')
        assert git('-C', bare, 'rev-parse', 'refs/heads/large').strip() == old
        print('Chunked 3 MiB HTTP push and fetch, gzip ls-refs, size limit and corrupt trailer rejection OK')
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
