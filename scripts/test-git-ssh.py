# SPDX-License-Identifier: GPL-3.0-or-later
"""Use stock Git and OpenSSH with ephemeral, pinned keys and an isolated Jewel."""
import base64
import gzip
import hashlib
from http.client import HTTPConnection, IncompleteRead
import json
import os
from contextlib import closing, contextmanager
from pathlib import Path
import runpy
import secrets
import shlex
import socket
import sqlite3
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = fixture['api']


@contextmanager
def revoke_ssh_fetch(env, remote):
    """Keep one real protocol-v2 upload-pack open across an access change."""
    url = urlsplit(remote)
    command = [*shlex.split(env['GIT_SSH_COMMAND']), '-T', '-o', 'SendEnv=GIT_PROTOCOL',
               '-p', str(url.port), f'git@{url.hostname}', f"git-upload-pack '{url.path}'"]
    with subprocess.Popen(command, env=dict(env, GIT_PROTOCOL='version=2'), stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc, ThreadPoolExecutor(1) as pool:
        def response():
            lines = []
            while True:
                header = proc.stdout.read(4)
                if header == b'0000':
                    return lines
                assert len(header) == 4 and int(header, 16) >= 4, header
                lines.append(proc.stdout.read(int(header, 16) - 4))

        def ls_refs():
            proc.stdin.write(b'0014command=ls-refs\n00010000')
            proc.stdin.flush()
            refs = pool.submit(response).result(timeout=10)
            assert any(ref.split()[1:2] == [b'refs/heads/trunk'] for ref in refs), refs
            assert proc.poll() is None

        try:
            assert pool.submit(response).result(timeout=10)[0] == b'version 2\n'
            ls_refs()
            yield ls_refs
            # Leave stdin open: EOF, a new SSH handshake or a Git protocol error
            # must not be what ends the previously authorized session.
            assert proc.wait(timeout=5) == 1
            assert not proc.stdout.read()
        finally:
            if proc.poll() is None:
                proc.kill()


@contextmanager
def locked_push(hook, root, bare, env, url, spec):
    """Pause only the fixture's locked ref transaction, after pre-receive."""
    original = hook.read_bytes()
    marker = bare / 'token-test-waiting'
    assert not marker.exists()
    try:
        hook.write_bytes(original.replace(b'exec ', b'if test "$1" = prepared; then\n touch token-test-waiting\n while test -f token-test-waiting; do sleep .1; done\nfi\nexec '))
        with subprocess.Popen(['git', 'push', url, spec], cwd=root, env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                deadline = time.monotonic() + 15
                while not marker.exists():
                    assert proc.poll() is None and time.monotonic() < deadline
                    time.sleep(.05)
                yield
                marker.unlink()
                proc.communicate(timeout=20)
                assert proc.returncode
            finally:
                marker.unlink(missing_ok=True)
                if proc.poll() is None:
                    proc.kill()
    finally:
        hook.write_bytes(original)


def slow_http_fetch(http, token, bare, git, revoke):
    # A single incompressible object outgrows the TCP and HTTP send queues.
    size = 16 << 20
    oid = git('-C', bare, 'hash-object', '-w', '--stdin', stdin=secrets.token_bytes(size)).decode().strip()
    ref = 'refs/tags/slow-fetch'
    git('-C', bare, 'update-ref', ref, oid)
    url = urlsplit(http)
    # Protocol v0 without side-band: NAK followed directly by an indexable pack.
    want = f'want {oid} no-progress\n'.encode()
    body = f'{len(want)+4:04x}'.encode() + want + b'00000009done\n'
    headers = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/x-git-upload-pack-request'}
    try:
        for withdraw in (False, True):
            with closing(HTTPConnection(url.hostname, url.port, timeout=30)) as client:
                client.connect()
                client.sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 65536)
                client.request('POST', url.path + '/git-upload-pack', body, headers)
                with client.getresponse() as response:
                    assert response.status == 200 and response.chunked
                    prefix = response.read(65536)
                    assert len(prefix) == 65536 and prefix.startswith(b'0008NAK\nPACK')
                    time.sleep(1.2)  # Stall an established download across a renewal.
                    if withdraw:
                        revoke()
                    time.sleep(1.2)  # Expire even a check just before the change.
                    if not withdraw:
                        pack = prefix[8:] + response.read()
                        assert len(pack) >= size
                        git('-C', 'via-team.git', 'index-pack', '--stdin', stdin=pack)
                        assert int(git('-C', 'via-team.git', 'cat-file', '-s', oid)) == size
                        continue
                    # Already queued bytes may still arrive. A timeout or clean EOF is not a rejection.
                    received = len(prefix)
                    try:
                        while chunk := response.read(65536):
                            received += len(chunk)
                    except IncompleteRead as error:
                        received += len(error.partial)
                    except ConnectionResetError:
                        pass
                    else:
                        raise AssertionError('upload-pack completed after team read was revoked')
                    assert received < size, received
    finally:
        git('-C', bare, 'update-ref', '-d', ref, oid)
    print('HTTP upload-pack: slow team read indexed, final withdrawal interrupted the live pack OK')


def revoke_upload(http, token, revoke, body=None):
    # Hyper sends 100 Continue only once the handler starts reading the body.
    url = urlsplit(http + '/git-receive-pack' if body is None else http)
    payload = b'0000' if body is None else json.dumps(body).encode()
    with socket.create_connection((url.hostname, url.port), timeout=15) as sock, sock.makefile('rb') as stream:
        sock.sendall((f'POST {url.path} HTTP/1.1\r\nHost: {url.netloc}\r\n'
                      f'Authorization: Bearer {token}\r\nContent-Length: {len(payload)}\r\n'
                      'Content-Type: application/json\r\n'
                      'Expect: 100-continue\r\nConnection: close\r\n\r\n').encode())
        assert stream.readline().startswith(b'HTTP/1.1 100 ')
        while stream.readline().strip():
            pass
        revoke()
        sock.sendall(payload)
        assert stream.readline().startswith(b'HTTP/1.1 403 ')


def locked_web_write(bare, endpoint, body, session, revoke):
    # Pause Git after it has prepared the exact transaction in this disposable repo.
    hook = bare / 'hooks/reference-transaction'
    hook.parent.mkdir(exist_ok=True)  # Fresh repositories omit host Git templates.
    marker = bare / 'editor-waiting'
    assert not hook.exists() and not marker.exists()
    hook.write_bytes(b'''#!/bin/sh
cat >/dev/null
if test "$1" = prepared; then
    touch editor-waiting
    while test -f editor-waiting; do sleep .1; done
fi
''')
    hook.chmod(0o700)
    try:
        with ThreadPoolExecutor(1) as pool:
            switch = endpoint.endswith('/default-branch')
            pending = pool.submit(api, endpoint, body, session, 403, method='PUT' if switch else 'POST')
            try:
                deadline = time.monotonic() + 10
                while not marker.exists():
                    if pending.done():
                        pending.result()
                        raise AssertionError('write stopped before Git locked the ref')
                    assert time.monotonic() < deadline
                    time.sleep(.05)
                if endpoint.endswith('/tags'):
                    assert (bare / 'refs/tags' / (body['name'] + '.lock')).exists()
                if switch:
                    for ref in (body['previous'], body['target']):
                        assert (bare / 'refs/heads' / (ref + '.lock')).exists()
                elif 'branch' in body or not endpoint.endswith('/tags'):
                    assert (bare / 'refs/heads' / (body.get('branch', body.get('name')) + '.lock')).exists()
                revoke()
            finally:
                marker.unlink(missing_ok=True)
            pending.result(timeout=10)
    finally:
        hook.unlink()
        marker.unlink(missing_ok=True)
    assert not list((bare / 'refs').rglob('*.lock'))


def web_seed(data, admin, session, role, http, remote, git):
    api('repositories', dict(owner='engineering', name='seed', default_branch='next/start'), admin, 201)
    bare = data / 'repos/engineering/seed.git'
    path = 'repositories/engineering/seed/'
    branch = 'next/start'
    spec = dict(branch=branch, initialize=True, expected_head='')
    file = dict(path='docs/new.md', content='initial text', create_only=True)
    edit = dict(spec, message='first', changes=[file, dict(file, path='empty', content='')])
    check = dict(spec, path=file['path'])
    assert api(path+'branches', token=session)['initial_branch'] == branch
    empty = api(path+'tree', token=session)
    assert empty['ref'] == branch and empty['empty_repository'] and not empty['items']
    assert api(path+'tree?ref_name=refs/heads/'+branch, token=session)['empty_repository']
    for ref in ['main', '', 'refs/tags/'+branch]:
        api(path+'tree?ref_name='+ref, token=session, status=400)
    api(path+'new-file', check, session, 204)
    api(path+'new-file', dict(check, path='.git/config'), session, 400)
    api(path+'commit', dict(edit, branch='main'), session, 403)
    api(path+'commit', dict(edit, initialize=False), session, 403)
    api(path+'commit', dict(edit, create_from='main'), session, 400)
    api(path+'commit', dict(edit, expected_head='1'*40), session, 400)
    for invalid in [dict(file, create_only=False), dict(file, previous_path='old'), dict(file, content=None),
                    dict(file, path='.git/HEAD'), dict(file, content='bad\0file')]:
        api(path+'commit', dict(edit, changes=[invalid]), session, 400)
    api(path+'commit', dict(edit, changes=[file, dict(file, path='docs')]), session, 400)
    assert not list((bare / 'objects').glob('??/*'))

    def compete():
        api(path+'commit', edit, admin, 409)
        for address in (http, remote):
            git('push', address.replace('/admin/demo.git', '/engineering/seed.git'), 'HEAD:refs/heads/'+branch, fail=True)
        role('reporter')

    locked_web_write(bare, path+'commit', edit, session, compete)
    assert api(path+'branches', token=admin)['initial_branch'] == branch
    api(path+'commit', edit, session, 403)
    role('developer')
    result = api(path+'commit', edit, session, 201)
    assert result['branch'] == branch and result['previous_head'] == ''
    assert git('-C', bare, 'rev-list', '--parents', 'HEAD').decode().strip() == result['commit_id']
    assert git('-C', bare, 'show', 'HEAD:docs/new.md') == b'initial text'
    assert git('-C', bare, 'show', 'HEAD:empty') == b''
    assert git('-C', bare, 'show', '-s', '--format=%an', 'HEAD').strip() == b'contributor'
    assert api(path+'branches', token=session)['initial_branch'] is None
    api(path+'new-file', check, session, 409)
    api(path+'commit', edit, session, 409)
    api(path+'commit', dict(edit, initialize=False, expected_head=result['commit_id']), session, 403)
    for address in (http, remote):
        repo = address.replace('/admin/demo.git', '/engineering/seed.git')
        assert result['commit_id'].encode() in git('ls-remote', repo)
        git('push', '--force', repo, 'HEAD:refs/heads/'+branch, fail=True)
    assert git('-C', bare, 'rev-parse', 'HEAD').decode().strip() == result['commit_id']
    print('Web seed: empty files, nested default, competing HTTP/SSH/web, locked revocation and protection OK')
    move = dict(path='docs/[v2] note.md', previous_path='docs/new.md', content='updated')
    remove = dict(path='empty', content=None)
    batch = dict(branch='reorganize', create_from=branch, expected_head=result['commit_id'],
                 message='move and delete', changes=[move, remove])
    api(path+'commit', dict(batch, changes=[move, dict(path='empty')]), session, 422)
    api(path+'commit', dict(batch, changes=[dict(move, path='empty')]), session, 409)
    api(path+'commit', dict(batch, changes=[move, dict(remove, path='missing')]), session, 404)
    api(path+'commit', dict(batch, changes=[move, dict(remove, path=move['previous_path'])]), session, 400)
    git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/reorganize', fail=True)
    moved = api(path+'commit', batch, session, 201)['commit_id']
    assert git('-C', bare, 'ls-tree', '-rz', '--name-only', moved) == move['path'].encode()+b'\0'
    assert git('-C', bare, 'show', moved+':'+move['path']) == b'updated'
    assert git('-C', bare, 'rev-parse', moved+'^').strip() == result['commit_id'].encode()
    stale = dict(batch, branch='reorganize', create_from=None)
    conflict = api(path+'commit', stale, session, 409)
    assert conflict['current_head'] == moved
    occupied, deleted = conflict['items']
    assert occupied['content'] == 'updated' and 'missing' not in occupied
    assert occupied['previous'] == dict(path='docs/new.md', content=None, mode=None)
    assert deleted == dict(path='empty', content=None, mode=None)
    reverse = dict(move, path=move['previous_path'], previous_path=move['path'])
    free, = api(path+'commit', dict(stale, changes=[reverse]), session, 409)['items']
    assert free['missing'] and free['previous'] == dict(path=move['path'], content='updated', mode='100644')
    assert git('-C', bare, 'rev-parse', 'reorganize').strip() == moved.encode()
    git('-C', bare, 'update-ref', 'refs/heads/main', moved)
    git('-C', bare, 'update-ref', 'refs/tags/'+branch, moved)
    assert api(path+'commits', token=session)['head'] == result['commit_id']
    assert api(path+'commits?ref_name=main', token=session)['head'] == moved
    assert api(path+'commits?ref_name=refs/tags/'+branch, token=session)['head'] == moved
    assert api(path+'tree', token=session)['ref'] == branch
    assert api(path+'blob?path=docs/new.md', token=session)['content'] == 'initial text'
    assert api(path+'branches', dict(name='implicit'), session, 201)['object_id'] == result['commit_id']
    assert api(path+'branches', dict(name='explicit', from_branch='main'), session, 201)['object_id'] == moved
    draft = dict(owner='engineering', repository='seed', title='Check defaults', source_branch='reorganize')
    for value, code in [('', 400), (None, 422)]:
        api(path+'branches', dict(name='invalid', from_branch=value), session, code)
        api('pull-requests', dict(draft, target_branch=value), admin, code)
    api('pull-requests', draft, session, 403)
    api('pull-requests', dict(draft, source_branch=branch), admin, 400)
    assert api('pull-requests', draft, admin, 201)['target_branch'] == branch
    assert api('pull-requests', dict(draft, source_branch='implicit', target_branch='main'),
               fixture['STATIC'], 201)['target_branch'] == 'main'
    print('Nested default: empty root, tree, blob, commits, tags, explicit main, branches and PR targets OK')
    assert not (bare / 'index').exists()
    print('Web bare index: rename and deletion, missing source, occupied target and atomic batch OK')


def web_tags(data, bare, git, session, role, actor):
    path = 'repositories/engineering/demo/tags'
    tip = git('-C', bare, 'rev-parse', 'refs/heads/trunk').strip().decode()
    spec = dict(action='create', name='releases/v1', branch='trunk', expected_head=tip)
    role('reporter')
    api(path, spec, session, 403)
    role('developer')
    api(path, spec, fixture['STATIC'], 403)
    api(path, dict(spec, tagger='imposter'), session, 422)
    for invalid in ('-a', 'a..b', 'refs/jewel/test', 'q\ncreate refs/heads/a', 'x'*129):
        api(path, dict(spec, name=invalid), session, 400)
    for invalid in ('  ', 'x'*4097, 'bad\0message'):
        api(path, dict(spec, message=invalid), session, 422)
    api(path, dict(spec, expected_head='a'*40), session, 409)
    api(path, dict(spec, expected_head=tip[:10]), session, 400)
    locked_web_write(bare, path, spec, session, lambda: role('reporter'))
    git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/tags/releases/v1', fail=True)
    role('developer')
    with closing(sqlite3.connect(data / 'jewel.db')) as db:
        db.executescript("""CREATE TRIGGER stop_tag BEFORE INSERT ON audit_log
            WHEN NEW.event LIKE '%web_tag.prepared%' BEGIN SELECT RAISE(ABORT,'unavailable'); END;""")
        assert api(path, spec, session, 503)['error'] == 'tag_authorization_unavailable'
        db.executescript('DROP TRIGGER stop_tag;')
    assert api(path, spec, session, 201)['object_id'] == tip
    api(path, spec, session, 409)
    tag = api(path, dict(spec, name='trunk', message='first line\n\nrelease notes'), session, 201)
    oid = tag['object_id']
    assert oid != tip and git('-C', bare, 'rev-parse', 'refs/tags/trunk^{}').strip().decode() == tip
    info = git('-C', bare, 'cat-file', 'tag', oid).decode()
    assert 'tagger contributor <contributor@users.noreply.jewel>' in info and info.endswith('release notes\n')
    remove = dict(action='delete', name='trunk', expected_object=oid)
    api(path, dict(remove, expected_object=tip), session, 409)
    git('-C', bare, 'symbolic-ref', 'refs/tags/alias', 'refs/heads/trunk')
    api(path, dict(remove, name='alias', expected_object=tip), session, 403)
    git('-C', bare, 'symbolic-ref', '--delete', 'refs/tags/alias')
    locked_web_write(bare, path, remove, session, lambda: role('guest'))
    role('developer')
    assert api(path, remove, session) == tag
    api(path, remove, session, 409)
    api(path, dict(remove, name=spec['name'], expected_object=tip), session)
    git('-C', bare, 'symbolic-ref', 'refs/tags/dangling', 'refs/heads/missing')
    api(path, dict(spec, name='dangling'), session, 403)
    assert git('-C', bare, 'symbolic-ref', 'refs/tags/dangling').strip() == b'refs/heads/missing'
    git('-C', bare, 'symbolic-ref', '--delete', 'refs/tags/dangling')
    assert git('-C', bare, 'rev-parse', 'refs/heads/trunk').strip().decode() == tip
    with closing(sqlite3.connect(data / 'jewel.db')) as db:
        events = [json.loads(row[0]) for row in db.execute("SELECT event FROM audit_log WHERE event LIKE '%web_tag.prepared%' ORDER BY id")]
    assert [(e['action'], e['object_id']) for e in events if e['actor'] == actor] == [
        ('create', tip), ('create', oid), ('delete', oid), ('delete', tip)]
    assert 'release notes' not in str(events)
    print('Web tags: reviewed tip, authenticated tagger, exact deletion, alias, locked revocation and audit failure OK')


def organization_push(data, admin, root, env, http, remote, git):
    org = api('organizations', dict(name='Engineering', slug='engineering'), admin, 201)
    members = f"admin/organizations/{org['id']}/members"
    login = api('admin/members', dict(username='contributor'), admin, 201)
    session = api('auth/login', dict(username='contributor', password=login['initial_password']))['token']
    api('auth/change-password', dict(username='contributor', password=secrets.token_hex(20)), session)

    def role(value):
        expected = api(members, token=admin)['revision']
        api(members, dict(user_id=login['user']['id'], role=value, expected_revision=expected), admin)

    role('maintainer')
    repo = api('repositories', dict(owner='engineering', name='demo', default_branch='trunk'), admin, 201)['repository']
    url = http.replace('/admin/', '/engineering/')
    bare = data / 'repos/engineering/demo.git'
    git('push', url, 'trunk')
    issued = api('git-tokens', dict(title='editor', repository_id=repo['id'], writable=True, days=1), session, 201)
    token = issued['token']
    connection = dict(env, GIT_CONFIG_VALUE_0='Authorization: Bearer ' + token)
    hook = max(data.glob('.receive-*'), key=lambda p: p.stat().st_mtime_ns) / 'capacity-only/reference-transaction'
    target = 'refs/heads/contribution'
    with locked_push(hook, root, bare, connection, url, 'HEAD:' + target):
        role('reporter')
    git('-C', bare, 'show-ref', '--verify', '--quiet', target, fail=True)
    assert b'refs/heads/trunk' in subprocess.check_output(['git', 'ls-remote', url], cwd=root, env=connection, timeout=20)
    role('developer')
    subprocess.run(['git', 'push', '-q', url, 'HEAD:' + target], env=connection, cwd=root, check=True, timeout=20)
    with locked_push(hook, root, bare, connection, url, ':' + target):
        role('none')
    git('-C', bare, 'show-ref', '--verify', '--quiet', target)
    assert subprocess.run(['git', 'ls-remote', url], cwd=root, env=connection, capture_output=True, timeout=20).returncode
    api('git-tokens/' + issued['item']['id'] + '/revoke', {}, session, 204)
    print('Organization Git: locked update and deletion rejected on downgrade and removal, read-only and regrant OK')
    collaborators = f"repositories/{repo['id']}/members"

    def direct(value):
        revision = api(collaborators, token=admin)['revision']
        return api(collaborators, dict(username='contributor', role=value, expected_revision=revision), admin)

    sibling = api('repositories', dict(owner='engineering', name='sibling', visibility='private'), admin, 201)['repository']
    direct('read')
    api('repositories/engineering/demo/branches', token=session)
    api('repositories/engineering/sibling/branches', token=session, status=403)
    spec = dict(title='contributor', repository_id=repo['id'], writable=True, days=1)
    api('git-tokens', spec, session, 403)
    direct('write')
    api('git-tokens', dict(spec, repository_id=sibling['id'], writable=False), session, 403)
    grant = api('git-tokens', spec, session, 201)
    connection = dict(env, GIT_CONFIG_VALUE_0='Authorization: Bearer ' + grant['token'])
    key = data / 'contributor-key'
    subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', key], check=True)
    api('git-keys', dict(title='contributor', public_key=key.with_suffix('.pub').read_text()), session, 201)
    ssh = dict(env, GIT_SSH_COMMAND=env['GIT_SSH_COMMAND'].rsplit(' -i ', 1)[0] + f' -i "{key.as_posix()}"', GIT_CONFIG_COUNT='0')
    ssh_url = remote.replace('/admin/', '/engineering/')
    topic = 'refs/heads/collaborator'
    with locked_push(hook, root, bare, connection, url, 'HEAD:' + topic):
        direct('read')
    git('-C', bare, 'show-ref', '--verify', '--quiet', topic, fail=True)
    assert b'refs/heads/trunk' in subprocess.check_output(['git', 'ls-remote', ssh_url], cwd=root, env=ssh, timeout=20)
    assert subprocess.run(['git', 'ls-remote', ssh_url.replace('demo.git', 'sibling.git')], cwd=root, env=ssh,
                          capture_output=True, timeout=20).returncode
    role('developer')
    assert api(collaborators, token=admin)['items'][0]['inherited'] == 'write'
    subprocess.run(['git', 'push', '-q', ssh_url, 'HEAD:' + topic], cwd=root, env=ssh, timeout=20, check=True)
    role('none')
    direct('write')
    with locked_push(hook, root, bare, ssh, ssh_url, ':' + topic):
        direct('none')
    git('-C', bare, 'show-ref', '--verify', '--quiet', topic)
    for transport, address in [(connection, url), (ssh, ssh_url)]:
        assert subprocess.run(['git', 'ls-remote', address], cwd=root, env=transport, capture_output=True, timeout=20).returncode
    direct('write')
    locked_web_write(bare, 'repositories/engineering/demo/branches', dict(name='from-ui', from_branch='trunk'),
                     session, lambda: direct('none'))
    git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/from-ui', fail=True)
    visibility = f"repositories/{repo['id']}/visibility"
    for value in ('internal', 'public', 'private'):
        expected = api(collaborators, token=admin)['revision']
        state = api(visibility, dict(visibility=value, expected_revision=expected), admin)
        assert state['visibility'] == value and state['items'] == []
        for transport, address in [(connection, url), (ssh, ssh_url)]:
            refs = subprocess.run(['git', 'ls-remote', address], cwd=root, env=transport, capture_output=True, timeout=20)
            if value == 'private':
                assert refs.returncode != 0 and not refs.stdout
            else:
                assert refs.returncode == 0 and b'refs/heads/trunk' in refs.stdout
                assert subprocess.run(['git', 'push', address, 'HEAD:refs/heads/read-only'], cwd=root, env=transport,
                                      capture_output=True, timeout=20).returncode != 0
    git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/read-only', fail=True)
    print('Repository visibility: internal/public read-only and private withdrawal via HTTP token and SSH OK')
    api('git-tokens/' + grant['item']['id'] + '/revoke', {}, session, 204)
    registered, = api('git-keys', token=session)['items']
    api(f"git-keys/{registered['id']}/remove", {}, session, 204)
    print('Repository grants: sibling isolation, inherited push and locked HTTP, SSH and web revocation OK')
    role('developer')
    web_seed(data, admin, session, role, http, remote, git)
    web_tags(data, bare, git, session, role, login['user']['id'])
    path = 'repositories/engineering/demo/'
    branch = dict(name='web-branch', from_branch='trunk')
    head = git('-C', bare, 'rev-parse', target).strip().decode()
    edit = dict(branch='contribution', expected_head=head, message='editor', changes=[dict(path='new', content='a')])
    before = git('-C', bare, 'show-ref')
    endpoint = api.__globals__['base'] + '/api/v1/' + path
    revoke_upload(endpoint + 'search', session, lambda: role('none'),
                  dict(branch='contribution', expected_head=head, query='trusted'))
    role('developer')
    revoke_upload(endpoint + 'commit', session, lambda: role('guest'), edit)
    role('developer')
    revoke_upload(endpoint + 'branches', session, lambda: role('none'), branch)
    role('developer')
    revoke_upload(endpoint + 'new-file', session, lambda: role('guest'),
                  dict(branch='contribution', expected_head=head, path='new'))
    role('maintainer')
    locked_web_write(bare, path + 'commit', edit, session, lambda: role('reporter'))
    role('developer')
    locked_web_write(bare, path + 'commit', dict(edit, branch='new-topic', create_from='trunk'), session, lambda: role('none'))
    role('owner')
    locked_web_write(bare, path + 'branches', branch, session, lambda: api('auth/logout', {}, session, 204))

    def rename(name):
        api('auth/change-password', dict(username=name, password=secrets.token_hex(20)), admin)

    with revoke_ssh_fetch(env, remote):
        locked_web_write(bare, path + 'commit', edit, admin, lambda: rename('renamed-admin'))
    rename('admin')
    assert git('-C', bare, 'show-ref') == before
    git('-C', bare, 'symbolic-ref', 'refs/heads/alias', 'refs/heads/trunk')
    api(path + 'commit', dict(edit, branch='alias'), admin, 403)
    assert git('-C', bare, 'symbolic-ref', 'refs/heads/alias').strip() == b'refs/heads/trunk'
    git('-C', bare, 'symbolic-ref', '--delete', 'refs/heads/alias')
    git('-C', bare, 'symbolic-ref', 'refs/heads/web-branch', 'refs/heads/missing')
    api(path + 'branches', branch, admin, 403)
    assert git('-C', bare, 'symbolic-ref', 'refs/heads/web-branch').strip() == b'refs/heads/missing'
    git('-C', bare, 'symbolic-ref', '--delete', 'refs/heads/web-branch')
    assert git('-C', bare, 'show-ref') == before
    api(path + 'branches', dict(branch, from_branch='trunk~0'), admin, 400)
    api(path + 'branches', branch, admin, 201)
    api(path + 'commit', edit, admin, 201)
    print('Web edits: upload downgrade, locked edit, topic and branch revocation, rename, aliases and retry OK')


def team_push(data, admin, root, env, http, remote, git):
    org = api('organizations', dict(name='Platform', slug='platform'), admin, 201)
    other = api('organizations', dict(name='Operations', slug='operations'), admin, 201)
    path = f"admin/organizations/{org['id']}"
    outside = f"admin/organizations/{other['id']}"
    teams = path + '/teams'
    login = api('admin/members', dict(username='team-user'), admin, 201)
    user = login['user']['id']
    session = api('auth/login', dict(username='team-user', password=login['initial_password']))['token']
    api('auth/change-password', dict(username='team-user', password=secrets.token_hex(20)), session)

    def role(value, organization=path):
        members = organization + '/members'
        revision = api(members, token=admin)['revision']
        api(members, dict(user_id=user, role=value, expected_revision=revision), admin)

    def repository(owner, name):
        spec = dict(owner=owner, name=name, visibility='private', default_branch='trunk')
        return api('repositories', spec, admin, 201)['repository']['id']

    repo = repository('platform', 'demo')
    sibling = repository('platform', 'sibling')
    foreign = repository('operations', 'demo')
    url = http.replace('/admin/', '/platform/')
    neighbor = url.replace('demo.git', 'sibling.git')
    for address in (url, neighbor):
        git('push', address, 'trunk')
    bare = data / 'repos/platform/demo.git'
    connection = dict(env, GIT_CONFIG_VALUE_0='Authorization: Bearer ' + session)
    key = data / 'team-key'
    subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', key], check=True)
    api('git-keys', dict(title='team', public_key=key.with_suffix('.pub').read_text()), session, 201)
    ssh = dict(env, GIT_SSH_COMMAND=env['GIT_SSH_COMMAND'].rsplit(' -i ', 1)[0] + f' -i "{key.as_posix()}"', GIT_CONFIG_COUNT='0')
    ssh_url = remote.replace('/admin/', '/platform/')

    def access(level):
        visible = {r['id']: (r['can_push'], r['can_manage_members'], r['project_access'])
                   for r in api('repositories', token=session)['items'] if r['owner'] == 'platform'}
        assert visible == ({} if level is None else {repo: (level == 'write', False, False)})
        refs = git('ls-remote', url, connection=connection, fail=level is None)
        if level is None:
            assert not refs
        else:
            assert b'refs/heads/trunk' in refs
        if level != 'write':
            git('push', url, 'HEAD:refs/heads/denied', connection=connection, fail=True)
            git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/denied', fail=True)

    def invalid(endpoint, body):
        request = Request(api.__globals__['base'] + '/api/v1/' + endpoint, json.dumps(body).encode(),
                          {'Authorization': 'Bearer ' + admin, 'Content-Type': 'application/json'}, method='PUT')
        try:
            response = urlopen(request, timeout=15)
        except HTTPError as error:
            response = error
        with response:
            assert response.status in (400, 404), (endpoint, response.status)

    read = dict(repository_id=repo, role='read')
    write = dict(read, role='write')
    empty = api(teams, token=admin)
    assert not empty['members'] and not empty['items']
    create = dict(expected_revision=empty['revision'], team_id=None, name='builders', user_ids=[user], grants=[read])
    invalid(teams, create)  # A real account, but not a member of this organization.
    assert api(teams, token=admin) == empty
    role('team_only')
    role('team_only', outside)
    access(None)
    initial = api(teams, token=admin)
    assert initial['members'] == [dict(user_id=user, username='team-user')]
    assert {r['id']: r['name'] for r in initial['repositories']} == {repo: 'demo', sibling: 'sibling'}
    create['expected_revision'] = initial['revision']
    for actor in (session, fixture['STATIC']):
        api(teams, token=actor, status=403)
        api(teams, create, actor, 403, method='PUT')
    state = api(teams, create, admin, method='PUT')
    team, = state['items']
    assert team == dict(id=team['id'], name='builders', user_ids=[user], grants=[read])
    access('read')
    git('clone', '-q', '--bare', url, 'via-team.git', connection=connection)
    assert git('-C', 'via-team.git', 'rev-parse', 'HEAD') == git('rev-parse', 'trunk')
    api('git-tokens', dict(title='team', repository_id=repo, writable=True, days=1), session, 403)
    update = dict(create, team_id=team['id'], expected_revision=state['revision'], grants=[write])
    invalid(teams, dict(update, name='renamed'))
    invalid(teams, dict(update, grants=[dict(write, role='admin')]))
    invalid(teams, dict(update, grants=[write, dict(write, repository_id=foreign)]))
    # Only the team ID is foreign; both the user and the target repo are local.
    other_teams = outside + '/teams'
    other_state = api(other_teams, token=admin)
    invalid(other_teams, dict(update, expected_revision=other_state['revision'], grants=[dict(write, repository_id=foreign)]))
    assert api(other_teams, token=admin) == other_state
    assert api(teams, token=admin) == state
    written = api(teams, update, admin, method='PUT')
    assert written['items'] == [dict(team, grants=[write])]
    api(teams, dict(update, grants=[]), admin, 409, method='PUT')
    assert api(teams, token=admin) == written
    access('write')
    assert not git('ls-remote', neighbor, connection=connection, fail=True)
    api('repositories/platform/sibling/branches', token=session, status=403)
    collaborators = f'repositories/{repo}/members'
    api(collaborators, token=session, status=403)
    target = 'refs/heads/team-topic'
    git('push', url, 'HEAD:' + target, connection=connection)
    assert target.encode() in git('ls-remote', ssh_url, connection=ssh)

    def direct(value):
        revision = api(collaborators, token=admin)['revision']
        api(collaborators, dict(username='team-user', role=value, expected_revision=revision), admin)

    def replace(grants):
        body = dict(update, expected_revision=api(teams, token=admin)['revision'], grants=grants)
        return api(teams, body, admin, method='PUT')

    with revoke_ssh_fetch(ssh, ssh_url) as ls_refs:
        replace([read])
        time.sleep(.6)  # Cross two renewal intervals with read access intact.
        ls_refs()
        replace([])
    print('SSH upload-pack: live team downgrade preserved read, final withdrawal closed the same channel OK')

    replace([read])
    slow_http_fetch(url, session, bare, git, lambda: replace([]))
    replace([write])

    # Revoking team write must stop even a locked HTTP push, but preserve direct read.
    direct('read')
    before = api(collaborators, token=admin)
    assert before['items'] == [dict(username='team-user', role='read', inherited='write')]
    hook = max(data.glob('.receive-*'), key=lambda p: p.stat().st_mtime_ns) / 'capacity-only/reference-transaction'
    with locked_push(hook, root, bare, connection, url, ':' + target):
        revoked = replace([])
    assert revoked['items'] == [dict(team, grants=[])]
    api(collaborators, dict(username='team-user', role='none', expected_revision=before['revision']), admin, 409)
    assert api(collaborators, token=admin)['items'] == [dict(username='team-user', role='read', inherited='none')]
    access('read')
    git('push', ssh_url, ':' + target, connection=ssh, fail=True)
    git('-C', bare, 'show-ref', '--verify', '--quiet', target)
    direct('none')
    access(None)
    restored = replace([write])
    git('push', ssh_url, ':' + target, connection=ssh)
    role('none')
    removed = api(teams, token=admin)
    assert not removed['members'] and removed['items'] == [dict(team, user_ids=[], grants=[write])]
    role('team_only')
    rejoined = api(teams, token=admin)
    assert rejoined['members'] == initial['members'] and rejoined['items'] == removed['items']
    api(teams, dict(update, expected_revision=restored['revision']), admin, 409, method='PUT')
    access(None)
    assert not git('ls-remote', ssh_url, connection=ssh, fail=True)
    role('guest')
    assert b'refs/heads/trunk' in git('ls-remote', neighbor, connection=connection)
    git('push', url, 'HEAD:' + target, connection=connection, fail=True)
    # Explicitly re-add the guest. A separate direct write survives team withdrawal.
    replace([write])
    git('push', url, 'HEAD:' + target, connection=connection)
    direct('write')
    replace([])
    git('push', url, ':' + target, connection=connection)
    direct('none')
    role('none')
    role('none', outside)
    registered, = api('git-keys', token=session)['items']
    api(f"git-keys/{registered['id']}/remove", {}, session, 204)
    api('auth/logout', {}, session, 204)
    print('Team Git: private isolation, read/write, scope, stale edits, locked revocation, direct read and rejoin OK')


def personal_tokens(data, admin, repository, root, http, sha, git):
    request = dict(title='laptop', repository_id=repository, writable=False, days=30)
    api('git-tokens', request, fixture['STATIC'], 403)
    api('git-tokens', token=fixture['STATIC'], status=403)
    for extra in (dict(days=0), dict(days=366), dict(title='   '), dict(title='line\nbreak')):
        api('git-tokens', dict(request, **extra), admin, 400)
    issued = api('git-tokens', request, admin, 201)
    read = issued['token']
    api('git-tokens', request, admin, 409)
    api('bootstrap', token=read, status=401)
    api('git-tokens', request, read, 401)
    api('git-tokens', token=read, status=401)
    assert api('git-tokens', token=admin)['items'] == [issued['item']]
    assert set(issued['item']) == {'id', 'title', 'owner', 'name', 'writable', 'expires_at'}
    other = api('repositories', dict(owner='admin', name='other-private'), admin, 201)['repository']
    assert other['id'] != repository

    def basic(user, token):
        return 'Basic ' + base64.b64encode((user + ':' + token).encode()).decode()

    def call(auth, status, path='/info/refs?service=git-upload-pack', body=None, url=http):
        req = Request(url + path, body, {'Authorization': auth})
        try:
            response = urlopen(req, timeout=15)
        except HTTPError as exc:
            response = exc
        with response:
            assert response.status == status, (response.status, status)
            if status == 401:
                assert response.headers['WWW-Authenticate'].startswith('Basic ')
            assert 'no-store' in response.headers['Cache-Control']

    call(basic('admin', admin), 401)
    call(basic('other', read), 401)
    call('Bearer ' + read, 200)
    call('Bearer ' + read, 403, url=http.replace('demo.git', 'other-private.git'))
    call('Bearer ' + read, 403, '/info/refs?service=git-upload-pack&service=git-receive-pack')
    call('Bearer ' + read, 403, '/git-receive-pack', b'0000')
    write = api('git-tokens', dict(request, title='writer', writable=True), admin, 201)

    # Stock Git first receives a 401 challenge. Supply the secret only through
    # the disposable helper's environment and disable all host credential stores.
    def client(token, *args, fail=False, user='admin'):
        helper = '!f() { if test "$1" = get; then echo "username=$JEWEL_TEST_USER"; echo "password=$JEWEL_TEST_TOKEN"; fi; }; f'
        env = dict(os.environ, GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='0', JEWEL_TEST_TOKEN=token, JEWEL_TEST_USER=user)
        proc = subprocess.run(['git', '-c', 'credential.helper=', '-c', 'credential.helper=' + helper, *args],
                              cwd=root, env=env, capture_output=True, timeout=30)
        assert fail == bool(proc.returncode), (args, proc.returncode)
        return proc.stdout

    client(read, 'clone', '-q', http, 'via-token')
    assert git('-C', 'via-token', 'rev-parse', 'HEAD').strip() == sha
    assert b'refs/jewel/' not in client(read, 'ls-remote', http)
    client(read, 'push', http, 'HEAD:refs/heads/token-test', fail=True)
    client(write['token'], 'push', http, 'HEAD:refs/heads/token-test')
    client(write['token'], 'push', http, ':refs/heads/trunk', fail=True)
    client(write['token'], 'push', http, ':refs/heads/token-test')
    revoke = 'git-tokens/' + write['item']['id'] + '/revoke'
    revoke_upload(http, write['token'], lambda: api(revoke, {}, admin, 204))
    api(revoke, {}, admin, 404)
    call(basic('admin', write['token']), 401)
    # A later race: pause the private fixture's hook after Git unpacked the
    # objects. A same-name replacement must not revive the old receive pin.
    pending = api('git-tokens', dict(request, title='writer', writable=True), admin, 201)
    hook = max(data.glob('.receive-*'), key=lambda p: p.stat().st_mtime_ns) / 'capacity-only/pre-receive'
    bare = data / 'repos/admin/demo.git'
    original = hook.read_bytes()
    marker = bare / 'token-test-waiting'
    target = 'refs/heads/token-revoked'
    before = git('rev-parse', 'HEAD').strip()
    git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '--allow-empty', '-qm', 'revoked')
    candidate = git('rev-parse', 'HEAD').strip()
    try:
        hook.write_bytes(original.replace(b'exec ', b'touch token-test-waiting\nwhile test -f token-test-waiting; do sleep .1; done\nexec '))
        env = dict(os.environ, GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.extraHeader',
                   GIT_CONFIG_VALUE_0='Authorization: Bearer ' + pending['token'])
        with subprocess.Popen(['git', 'push', http, 'HEAD:' + target], cwd=root, env=env,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            try:
                deadline = time.monotonic() + 15
                while not marker.exists():
                    assert proc.poll() is None and time.monotonic() < deadline
                    time.sleep(.05)
                api('git-tokens/' + pending['item']['id'] + '/revoke', {}, admin, 204)
                newer = api('git-tokens', dict(request, title='writer', writable=True), admin, 201)
                marker.unlink()
                _, stderr = proc.communicate(timeout=20)
                assert proc.returncode and b'pre-receive hook declined' in stderr
            finally:
                marker.unlink(missing_ok=True)
                if proc.poll() is None:
                    proc.kill()
        git('-C', bare, 'show-ref', '--verify', '--quiet', target, fail=True)
        git('-C', bare, 'cat-file', '-e', candidate.decode(), fail=True)
        assert not list((bare / 'objects').glob('incoming-*'))
        api('git-tokens/' + newer['item']['id'] + '/revoke', {}, admin, 204)
    finally:
        hook.write_bytes(original)
        git('update-ref', 'HEAD', before.decode(), candidate.decode())
    print('Personal Git tokens: mid-upload revocation and post-unpack replacement rejected, quarantine cleaned OK')
    with closing(sqlite3.connect(data / 'jewel.db')) as db, db:
        assert db.execute('SELECT token_hash FROM git_tokens').fetchone()[0] == hashlib.sha256(read.encode()).hexdigest()
        db.execute('UPDATE git_tokens SET expires_at=CURRENT_TIMESTAMP')
    call(basic('admin', read), 401)
    assert not api('git-tokens', token=admin)['items']
    replacement = api('git-tokens', request, admin, 201)
    api('git-tokens/' + issued['item']['id'] + '/revoke', {}, admin, 404)
    call('Bearer ' + replacement['token'], 200)
    bots = 'admin/agent-git-tokens'
    spec = dict(username='build-bot', scope='docs', days=1, repository_id=repository)
    api(bots, spec, fixture['STATIC'], 403)
    api(bots, token=fixture['STATIC'], status=403)
    api(bots, dict(spec, username='admin'), admin, 409)
    for extra in (dict(username='jewel[reviewer]'), dict(scope='../../'), dict(scope='main/'), dict(days=31)):
        api(bots, dict(spec, **extra), admin, 400)
    bot = api(bots, spec, admin, 201)
    for name in ('build-bot', 'Build-Bot'):
        api('organizations', dict(name='Build', slug=name), admin, 400)
        api('repositories', dict(owner=name, name='occupied'), admin, 400)
        assert not (data / 'repos' / name / 'occupied.git').exists()
        api('users', dict(username=name, display_name='Human'), admin, 400)
    api('users', dict(username='ADMIN', display_name='Collision', kind='agent'), admin, 400)
    api('auth/change-password', dict(username='Build-Bot', password=secrets.token_hex(20)), admin, 409)
    print('Agent namespace: case-insensitive organization, repository, user and rename conflicts rejected OK')
    api(bots, spec, admin, 409)
    api(bots, token=bot['token'], status=401)
    api('bootstrap', token=bot['token'], status=401)
    api('git-tokens', token=bot['token'], status=401)
    assert api(bots, token=admin)['items'] == [bot['item']]
    assert bot['item']['prefix'] == 'agent/external/build-bot/docs/'
    branch = 'refs/heads/' + bot['item']['prefix']
    call(basic('admin', bot['token']), 401)
    call('Bearer ' + bot['token'], 200)
    call('Bearer ' + bot['token'], 403, url=http.replace('demo.git', 'other-private.git'))

    def push(*refs, fail=False):
        client(bot['token'], 'push', http, *refs, fail=fail, user=spec['username'])

    client(bot['token'], 'clone', '-q', http, 'via-bot', user=spec['username'])
    assert git('-C', 'via-bot', 'rev-parse', 'HEAD').strip() == sha
    hooks = f'repositories/{repository}/webhooks'
    receiver = api(hooks, dict(url='https://agent.invalid/hook', events=['push']), admin, 201)['id']
    push('HEAD:' + branch + 'one', 'HEAD:' + branch + 'two')
    for ref in ('refs/heads/main', 'refs/heads/agent/another-run', 'refs/tags/test', 'refs/heads/free',
                branch.rstrip('/') + '-other/update', branch.replace('build-bot', 'someone') + 'change'):
        push('HEAD:' + branch + 'mixed', 'HEAD:' + ref, fail=True)
        git('-C', bare, 'show-ref', '--verify', '--quiet', branch + 'mixed', fail=True)
        git('-C', bare, 'show-ref', '--verify', '--quiet', ref, fail=True)
    push(':refs/heads/trunk', fail=True)
    git('-C', bare, 'symbolic-ref', branch + 'alias', 'refs/heads/trunk')
    push(':' + branch + 'alias', fail=True)
    git('-C', bare, 'symbolic-ref', '--delete', branch + 'alias')
    assert git('-C', bare, 'rev-parse', 'trunk').strip() == sha
    push(':' + branch + 'one', ':' + branch + 'two')
    with closing(sqlite3.connect(data / 'jewel.db')) as db:
        actor, = db.execute("SELECT id FROM users WHERE username='build-bot'").fetchone()
        records = [json.loads(row[0]) for row in db.execute("SELECT event FROM audit_log WHERE event->>'$.event'='agent_git.prepared'")]
        assert records and all(e['actor'] == actor and e['token_id'] == bot['item']['id'] for e in records)
        assert sorted(line.split()[-1] for e in records for line in e['updates'].splitlines()) == [branch + s for s in ('one', 'one', 'two', 'two')]
        assert not db.execute('SELECT 1 FROM pending_pushes').fetchall()
        delivered = [json.loads(payload) for payload, in db.execute('SELECT payload FROM webhook_deliveries WHERE hook=? ORDER BY seq', (receiver,))]
        assert len(delivered) == 4 and len({item['receipt'] for item in delivered}) == 2
        for i in (0, 2):
            assert {item['ref'] for item in delivered[i:i+2]} == {branch+'one', branch+'two'}
            assert all(item['after'] == ('0'*40 if i else sha.decode()) for item in delivered[i:i+2])
        api(hooks + '/' + receiver, dict(action='remove'), admin, 204)
    # Delay the locked transaction, after pre-receive. Reissuing the exact
    # same prefix must not let the previous token finish that update.
    locked = hook.parent.parent / 'agent/reference-transaction'
    previous = bot
    env = dict(os.environ, GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.extraHeader',
               GIT_CONFIG_VALUE_0='Authorization: Bearer ' + previous['token'])
    with locked_push(locked, root, bare, env, http, 'HEAD:' + branch + 'late'):
        api(bots + '/' + previous['item']['id'] + '/revoke', {}, admin, 204)
        bot = api(bots, spec, admin, 201)
    git('-C', bare, 'show-ref', '--verify', '--quiet', branch + 'late', fail=True)
    call('Bearer ' + previous['token'], 401)
    push('HEAD:' + branch + 'late')
    push(':' + branch + 'late')
    print('Agent Git tokens: actor audit, no delegated workflow, locked same-prefix replacement rejected OK')
    # New repositories reject the reserved namespace. Reproduce a pre-existing
    # empty repository to keep exercising the independent receive-pack guard.
    legacy = bot['item']['prefix'] + 'seed'
    empty_spec = dict(owner='admin', name='empty-bot')
    api('repositories', dict(empty_spec, default_branch=legacy), admin, 400)
    empty = api('repositories', empty_spec, admin, 201)
    git('-C', data / 'repos/admin/empty-bot.git', 'symbolic-ref', 'HEAD', 'refs/heads/'+legacy)
    with closing(sqlite3.connect(data / 'jewel.db')) as db, db:
        db.execute('UPDATE repositories SET default_branch=? WHERE id=?', (legacy, empty['repository']['id']))
    seed = api(bots, dict(spec, repository_id=empty['repository']['id']), admin, 201)
    client(seed['token'], 'push', http.replace('demo.git', 'empty-bot.git'), 'HEAD:' + branch + 'seed',
           fail=True, user=spec['username'])
    git('-C', data / 'repos/admin/empty-bot.git', 'show-ref', '--verify', '--quiet', branch + 'seed', fail=True)
    api(bots + '/' + seed['item']['id'] + '/revoke', {}, admin, 204)
    call('Bearer ' + seed['token'], 401, url=http.replace('demo.git', 'empty-bot.git'))
    with closing(sqlite3.connect(data / 'jewel.db')) as db:
        assert db.execute('SELECT token_hash FROM agent_git_tokens').fetchone() == (hashlib.sha256(bot['token'].encode()).hexdigest(),)
        assert db.execute("SELECT kind FROM users WHERE username='build-bot'").fetchall() == [('agent',)]
        assert not db.execute("SELECT 1 FROM auth_accounts a JOIN users u ON a.user_id=u.id WHERE u.username='build-bot'").fetchall()
    api('auth/change-password', dict(username='admin', password=secrets.token_hex(20)), admin)
    call('Bearer ' + bot['token'], 401)
    assert not api(bots, token=admin)['items']
    print('Agent Git tokens: identity, clone, scoped push/delete, mixed refs, symbolic ref, protected seed, revoke and reset OK')
    call('Bearer ' + replacement['token'], 401)
    for path in [data / 'server.log', *data.glob('jewel.db*'), root / 'via-token/.git/config', root / 'via-bot/.git/config']:
        raw = path.read_bytes()
        assert not any(t.encode() in raw for t in (read, write['token'], pending['token'], newer['token'], replacement['token'],
                                                   previous['token'], bot['token'], seed['token']))
    print('Personal Git tokens: Basic clone, Bearer, single repository, scope, protected refs, revoke, expiry and reset OK')


def exercise(root):
    host = root / 'host'
    key = root / 'client'
    known = root / 'known_hosts'
    for path in [host, key]:
        subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', path], check=True)
    with fixture['instance'](git_host_key=host) as (data, admin, password):
        endpoint = api('status', token=admin)['git_ssh']
        port = endpoint['port']
        assert endpoint['fingerprint'] == subprocess.check_output(['ssh-keygen', '-lf', host]).decode().split()[1]
        known.write_text(f'[127.0.0.1]:{port} ' + host.with_suffix('.pub').read_text())
        ssh = f'ssh -F none -o BatchMode=yes -o IdentitiesOnly=yes -o StrictHostKeyChecking=yes -o UserKnownHostsFile="{known.as_posix()}" -i "{key.as_posix()}"'
        env = dict(os.environ, GIT_SSH_COMMAND=ssh, GIT_SSH_VARIANT='ssh', GIT_TERMINAL_PROMPT='0',
                   GIT_CONFIG_COUNT='1', GIT_CONFIG_KEY_0='http.extraHeader', GIT_CONFIG_VALUE_0='Authorization: Bearer ' + admin)

        def git(*args, fail=False, stdin=None, connection=env):
            p = subprocess.run(['git', *args], cwd=root, env=connection, timeout=30, capture_output=True, input=stdin)
            assert fail == bool(p.returncode), (args, p.returncode, p.stderr[:500])
            return p.stdout

        remote = f'ssh://git@127.0.0.1:{port}/admin/demo.git'
        http = api.__globals__['base'] + '/git/admin/demo.git'
        repository = api('repositories', dict(owner='admin', name='demo', default_branch='trunk'), admin, 201)['repository']
        git('ls-remote', remote, fail=True)
        body = dict(title='demo', public_key=key.with_suffix('.pub').read_text())
        api('git-keys', body, fixture['STATIC'], 403)
        api('git-keys', dict(body, public_key='invalid'), admin, 400)
        api('git-keys', body, admin, 201)
        api('git-keys', body, admin, 409)
        item, = api('git-keys', token=admin)['items']
        assert item['fingerprint'] == subprocess.check_output(['ssh-keygen', '-lf', key]).decode().split()[1]

        def restart(reserve=1024):
            (data / 'fixture.toml').write_text(f'[data]\nreserve_mib={reserve}\n')
            fixture['Provider'].restart()
            port = api('status', token=admin)['git_ssh']['port']
            known.write_text(f'[127.0.0.1]:{port} ' + host.with_suffix('.pub').read_text())
            return f'ssh://git@127.0.0.1:{port}/admin/demo.git'

        remote = restart()
        git('init', '-qb', 'trunk')
        payload = secrets.token_bytes(3 * 1024 * 1024)
        path = '.jewel/workflows/push.yml'
        (root / path).parent.mkdir(parents=True)
        (root / path).write_text('''on:
  push:
    paths: ['**/*.py', '!skip/**']
jobs:
  test:
    steps:
      - uses: actions/checkout@v7
      - run: echo trusted
''', encoding='utf8')
        git('add', path)
        (root / 'payload.bin').write_bytes(payload)
        git('add', 'payload.bin')
        git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '-qm', 'seed')
        hook_url = 'repositories/' + repository['id'] + '/webhooks'
        hook_id = api(hook_url, dict(url='https://push.invalid/receive', events=['push']), admin, 201)['id']
        git('push', remote, 'trunk')
        sha = git('rev-parse', 'HEAD').strip()
        bare = data / 'repos/admin/demo.git'
        git('-C', bare, 'update-ref', 'refs/jewel/runs/hidden', sha.decode())
        rename = dict(repository_id=repository['id'], new_name='renamed')

        def reject_busy_rename():
            result = api('repositories/admin/demo/rename', rename, admin, 409)
            assert result['code'] == 'repository_rename_conflict'
            assert bare.is_dir() and not (bare.parent / 'renamed.git').exists()

        temporary = api('auth/login', dict(username='admin', password=password))['token']

        def revoke_after_staging():
            reject_busy_rename()
            api('auth/logout', {}, temporary, 204)

        revoke_upload(http, temporary, revoke_after_staging)
        locked = max(data.glob('.receive-*'), key=lambda p: p.stat().st_mtime_ns) / 'capacity-only/reference-transaction'
        target = 'refs/heads/key-replaced'
        with revoke_ssh_fetch(env, remote), locked_push(locked, root, bare, env, remote, 'HEAD:' + target):
            reject_busy_rename()
            api(f"git-keys/{item['id']}/remove", {}, admin, 204)
            api('git-keys', body, admin, 201)
            replacement, = api('git-keys', token=admin)['items']
            assert replacement['id'] != item['id'] and replacement['fingerprint'] == item['fingerprint']
            item = replacement
        git('-C', bare, 'show-ref', '--verify', '--quiet', target, fail=True)
        git('push', remote, 'HEAD:' + target)
        git('push', http, 'HEAD:refs/tags/hook-test')
        git('-C', bare, 'pack-refs', '--all')
        git('push', http, ':refs/tags/hook-test')
        # Exercise independent Git success signals, including static automation
        # without any workflow grant. Only the disposable receiver is altered.
        post = locked.parent / 'post-receive'
        original = locked.read_bytes(), post.read_bytes()
        env['GIT_CONFIG_VALUE_0'] = 'Authorization: Bearer ' + fixture['STATIC']
        try:
            post.write_bytes(b'#!/bin/sh\nexit 0\n')
            git('push', http, 'HEAD:refs/heads/hook-static')
            post.write_bytes(original[1])
            locked.write_bytes(original[0].replace(b'exec ', b'[ "$1" = committed ] && exit 0\nexec '))
            git('push', http, ':refs/heads/hook-static')
        finally:
            env['GIT_CONFIG_VALUE_0'] = 'Authorization: Bearer ' + admin
            locked.write_bytes(original[0])
            post.write_bytes(original[1])
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            updates = [json.loads(p) for p, in db.execute('SELECT payload FROM webhook_deliveries WHERE hook=? ORDER BY seq', (hook_id,))]
            assert [u['ref'] for u in updates] == ['refs/heads/trunk', target, 'refs/tags/hook-test', 'refs/tags/hook-test',
                                                   'refs/heads/hook-static', 'refs/heads/hook-static']
            for i, u in enumerate(updates):
                assert (u['before'], u['after']) == ((sha.decode(), '0'*40) if i in (3, 5) else ('0'*40, sha.decode()))
            assert not db.execute('SELECT 1 FROM pending_pushes').fetchall()
            assert not db.execute('SELECT 1 FROM webhook_receives').fetchall()
            api(hook_url + '/' + hook_id, dict(action='remove'), admin, 204)
            assert not db.execute('SELECT 1 FROM webhook_deliveries').fetchall()
        print('Webhooks: SSH seed, revoked ref rejection, packed tag deletion, static HTTP and each lost callback OK')
        switch = 'repositories/' + repository['id'] + '/default-branch'
        pin = api(switch+'?target=key-replaced', token=admin)
        late = api('auth/login', dict(username='admin', password=password))['token']
        def revoke_locked_editor():
            reject_busy_rename()
            api('auth/logout', {}, late, 204)

        locked_web_write(bare, switch, pin, late, revoke_locked_editor)
        for url in [http, remote]:
            connection = env if url == remote else dict(env, GIT_CONFIG_VALUE_0='Authorization: Bearer '+fixture['STATIC'])
            with locked_push(locked, root, bare, connection, url, 'HEAD:refs/heads/stale-receive'):
                reject_busy_rename()
                assert api(switch, pin, admin, method='PUT')['change'] == pin
            git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/stale-receive', fail=True)
            assert b'ref: '+target.encode()+b'\tHEAD' in git('ls-remote', '--symref', url, 'HEAD')
            git('push', url, ':' + target, fail=True)
            back = api(switch+'?target=trunk', token=admin)
            api(switch, back, admin, method='PUT')
            api(switch, pin, admin, 409, method='PUT')
            pin = api(switch+'?target=key-replaced', token=admin)
        print('Default branch: locked logout, stale HTTP/SSH pushes, remote HEAD and protection OK')
        print('Repository rename rejected during HTTP staging, SSH and HTTP ref transactions and locked default change OK')
        sample = api('repositories', dict(owner='admin', name='transfer', default_branch='trunk'), admin, 201)['repository']
        old_url = remote.replace('/demo.git', '/transfer.git')
        new_url = remote.replace('/demo.git', '/transfer-new.git')
        git('push', old_url, 'trunk')
        git('clone', '-q', '--bare', old_url, 'transfer.git')
        move = dict(repository_id=sample['id'], new_name='transfer-new')
        assert api('repositories/admin/transfer/rename', move, admin)['id'] == sample['id']
        git('-C', 'transfer.git', 'ls-remote', 'origin', fail=True)
        git('-C', 'transfer.git', 'remote', 'set-url', 'origin', new_url)
        assert git('-C', 'transfer.git', 'ls-remote', 'origin', 'HEAD').split() == [sha, b'HEAD']
        git('-C', 'transfer.git', 'push', 'origin', 'HEAD:refs/heads/renamed')
        assert git('ls-remote', http.replace('/demo.git', '/transfer-new.git'), 'refs/heads/renamed').split()[0] == sha
        print('SSH clone and remote set-url: old URL denied, HEAD preserved, pushed branch verified by HTTP OK')
        recycle = 'admin/repository-trash/' + sample['id']
        catalog = api(recycle, token=admin)
        form = {k: catalog[k] for k in ('owner', 'name', 'revision')}
        transfer = http.replace('/demo.git', '/transfer-new.git')

        def reject_busy_trash():
            assert api(recycle + '/trash', form, admin, 409)['code'] == 'repository_trash_conflict'
            assert api(recycle, token=admin) == catalog

        slow = api('auth/login', dict(username='admin', password=password))['token']

        def revoke_staged():
            reject_busy_trash()
            api('auth/logout', {}, slow, 204)

        revoke_upload(transfer, slow, revoke_staged)
        with revoke_ssh_fetch(env, new_url) as read:
            reject_busy_trash()
            read()
            api(f"git-keys/{item['id']}/remove", {}, admin, 204)
        api('git-keys', body, admin, 201)
        item, = api('git-keys', token=admin)['items']
        recycled = api(recycle + '/trash', form, admin)
        for url in [new_url, transfer]:
            git('ls-remote', url, fail=True)
            git('push', url, 'HEAD:refs/heads/hidden', fail=True)
        git('ls-remote', transfer, connection=dict(env, GIT_CONFIG_VALUE_0='Authorization: Bearer '+fixture['STATIC']), fail=True)
        assert not git('-C', bare.parent/'transfer-new.git', 'branch', '--list', 'hidden')
        form['revision'] = recycled['revision']
        assert api(recycle + '/restore', form, admin)['deleted_at'] is None
        assert git('ls-remote', new_url, 'HEAD').split() == [sha, b'HEAD']
        git('push', new_url, 'HEAD:refs/heads/restored')
        assert git('ls-remote', transfer, 'refs/heads/restored').split()[0] == sha
        print('Trash: busy HTTP staging and SSH reads blocked removal, both protocols denied, restored push and HEAD OK')
        git('push', remote, ':' + target)
        print('Live Git access: mid-upload sign-out and same-key re-registration after ref lock rejected OK')
        organization_push(data, admin, root, env, http, remote, git)
        team_push(data, admin, root, env, http, remote, git)
        personal_tokens(data, admin, repository['id'], root, http, sha, git)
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
        task = api('tasks', dict(owner='admin', repository='demo', title='Push'), admin, 201)['id']
        run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
        repo = 'repositories/admin/demo/'
        branch = dict(name='review-target', from_branch='trunk')
        api(repo + 'branches', branch, admin, 201)
        edit = dict(branch='review-topic', create_from='trunk', expected_head=sha.decode(), message='review',
                    author='Another User', author_email='demo@example.org', changes=[dict(path='demo.txt', content='first')])
        source = api(repo + 'commit', edit, admin, 201)['commit_id']
        for principal, name, address, revision in [
            (admin, 'admin', 'admin@users.noreply.jewel', source),
            (fixture['STATIC'], 'Jewel [API]', 'api@automation.jewel', None),
        ]:
            if revision is None:
                revision = api(repo + 'commit', dict(edit, branch='automation'), principal, 201)['commit_id']
            identity = git('-C', bare, 'show', '-s', '--format=%an <%ae>%n%cn <%ce>', revision).decode().splitlines()
            assert identity == [f'{name} <{address}>'] * 2, identity
        del edit['author'], edit['author_email']
        print('Editor: authenticated author and committer, distinct automation identity, client attribution ignored OK')
        pr = 'pull-requests/' + api('pull-requests', dict(owner='admin', repository='demo', title='Capacity',
                                   source_branch='review-topic', target_branch='review-target'), admin, 201)['id']
        api(pr + '/reviews', dict(source_oid=source, target_oid=sha.decode(), decision='approve'), admin, 201)
        git('-C', bare, 'update-ref', 'refs/heads/agent/' + run, source)
        usage = dict(input_tokens=3, output_tokens=4)
        transcript = ''.join(json.dumps(dict(kind=k, run_id=run, data=d)) + '\n' for k, d in (
            ('run.started', dict(prompt='test')), ('message', dict(text='done')),
            ('run.finished', dict(steps=1, usage=usage))))
        files = {'transcript.ndjson': transcript, 'tools.ndjson': '', 'plan.md': 'pressure',
                 'manifest.json': json.dumps(dict(run_id=run, role='coder')), 'usage.json': json.dumps(usage)}
        snapshot = dict(business_commit=source, files=[dict(path=k, content=v) for k, v in files.items()])
        checkpoint = f'runs/{run}/checkpoints'
        api('repositories', dict(owner='admin', name='pressure-seed'), admin, 201)
        initial = dict(branch='main', initialize=True, expected_head='', message='seed',
                       changes=[dict(path='README.md', content='', create_only=True)])
        blocked = [('repositories', dict(owner='admin', name='blocked')), (repo + 'branches', dict(branch, name='blocked')),
                   (repo + 'commit', dict(edit, branch='blocked-edit')), (checkpoint, snapshot),
                   ('repositories/admin/pressure-seed/commit', initial),
                   (f'runs/{run}/dispatch', {}), (pr + '/merge', {})]
        before = git('-C', bare, 'show-ref'), git('-C', bare, 'count-objects', '-v')
        # Raise only the isolated fixture's floor, never fill the host disk.
        remote = restart(4294967295)
        tag = dict(action='create', name='blocked', branch='review-topic', expected_head=source, message='pressure')
        assert api(repo+'tags', tag, admin, 507)['error'] == 'git_storage_full'
        for route, request in blocked:
            assert api(route, request, admin, 507)['error'] == 'git_storage_full', route
        diff = api(pr + '/diff', token=admin)
        assert diff['source_oid'] == source and diff['patch'] and diff['path_approvals'] == dict(invalid=True, error='git_storage_full')
        assert api(checkpoint + '/history', token=admin)['head'] is None
        assert not (bare.parent / 'blocked.git').exists()
        assert not list((bare.parent / 'pressure-seed.git/objects').glob('??/*'))
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            assert not db.execute("SELECT id FROM repositories WHERE name='blocked'").fetchall()
            assert not db.execute('SELECT attempt FROM merge_intents').fetchall()
            assert not db.execute('SELECT run_id FROM agent_dispatch').fetchall()
        assert before == (git('-C', bare, 'show-ref'), git('-C', bare, 'count-objects', '-v'))
        rpc(body, 'gzip', 507, 'git-receive-pack')
        rpc(iter([b'0000']), 'identity', 507, 'git-receive-pack')
        rpc(gzip.compress(bytes(65537)), 'gzip', 507)
        assert sha in rpc(query, 'gzip', 200)
        for i, url in enumerate((remote, http)):
            git('push', url, 'HEAD:refs/heads/pressure', fail=True)
            git('clone', '-q', url, f'read-{i}')
            assert (root / f'read-{i}' / 'payload.bin').read_bytes() == payload
        assert git('-C', bare, 'rev-parse', 'refs/heads/large').strip() == old
        git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/pressure', fail=True)
        remote = restart()
        for route, request in blocked[:5]:
            api(route, request, admin, 201)
        assert api(checkpoint + '/history', token=admin)['head']
        assert 'items' in api(pr + '/diff', token=admin)['path_approvals']
        assert api(pr + '/merge', {}, admin)['state'] == 'merged'
        print('Internal Git: eight HTTP 507 refusals, readable diff, untouched refs/objects, resumed writes and merge OK')
        git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '--allow-empty', '-qm', 'change')
        # Inject pressure *after* unpacking. The ungranted case still needs
        # a capacity check and Git must discard the new object on rejection.
        hooks = max(data.glob('.receive-*'), key=lambda p: p.stat().st_mtime_ns)
        capacity = hooks / 'capacity-only' / 'pre-receive'
        original = capacity.read_bytes()
        candidate = git('rev-parse', 'HEAD').decode().strip()
        try:
            capacity.write_bytes(original.replace(b'exec ', b'export JEWEL_RECEIVE_RESERVE=4503599626321920\nexec '))
            for url in (remote, http):
                git('push', url, 'HEAD:refs/heads/pressure', fail=True)
                git('-C', bare, 'cat-file', '-e', candidate, fail=True)
                assert not list((bare / 'objects').glob('incoming-*'))
        finally:
            capacity.write_bytes(original)
        if os.name == 'posix':
            capacity.chmod(0o600)
            try:
                git('push', http, 'HEAD:refs/heads/pressure', fail=True)
                git('-C', bare, 'cat-file', '-e', candidate, fail=True)
            finally:
                capacity.chmod(0o700)
        custom = bare / 'custom-hooks'
        custom.mkdir()
        (custom / 'update').write_bytes(b'#!/bin/sh\nexit 1\n')
        (custom / 'update').chmod(0o700)
        git('-C', bare, 'config', 'core.hooksPath', 'custom-hooks')
        try:
            for url in (remote, http):
                git('push', url, 'HEAD:refs/heads/pressure', fail=True)
            git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/pressure', fail=True)
        finally:
            git('-C', bare, 'config', '--unset', 'core.hooksPath')
        print('Data reserve: HTTP 507, SSH refusal, both clones, quarantine rejection and cleanup OK')
        for i, url in enumerate([remote, http]):
            git('push', url, f'HEAD:refs/heads/topic{i}')
            git('push', '--force', url, 'HEAD:refs/heads/trunk', fail=True)
            git('push', url, 'HEAD:refs/heads/main', fail=True)
            git('push', url, 'HEAD:refs/jewel/runs/private', fail=True)
            refs = git('ls-remote', url)
            assert b'refs/jewel' not in refs and sha + b'\trefs/heads/trunk' in refs
        api('repositories/admin/demo/commit', dict(branch='trunk', expected_head=sha.decode(), message='change',
            author_email='demo@example.org', changes=[dict(path='demo.txt', content='hello')]), admin, 403)
        pushes = f'runs/{run}/pushes'
        branch = 'feature/check'
        spec = 'HEAD:refs/heads/' + branch
        body = dict(branch='trunk', revision=sha.decode(), path=path, watch=branch)
        assert api(pushes, token=admin)['items'] == [dict(path=path, jobs=1)]
        for invalid in ('main', 'trunk', '-bad', 'invalid..name', '*', 'a'*256):
            api(pushes, dict(body, watch=invalid), admin, 400)
        api(pushes, dict(body, revision='0'*40), admin, 409)
        api(pushes, dict(body, commands=['true']), admin, 422)
        grant = api(pushes, body, admin, 201)
        git_token = api('git-tokens', dict(title='workflow', repository_id=repository['id'], writable=True, days=1), admin, 201)
        api(pushes, body, admin, 409)

        def commit(*files):
            git('add', *files)
            git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '-qm', 'push')
            return git('rev-parse', 'HEAD').decode().strip()

        def outcome(oid, expected):
            deadline = time.monotonic() + 12
            while True:
                current, = api(pushes, token=admin)['grants']
                if current['last_oid'] == oid:
                    assert current['outcome'] == expected, current
                    return current
                assert time.monotonic() < deadline, current
                time.sleep(.2)

        (root / path).write_text('on: push\njobs: {replace: {steps: [{run: echo untrusted}]}}\n', encoding='utf8')
        (root / 'first.py').write_text('pass')
        first = commit(path, 'first.py')
        # A revoked personal credential cannot prepare a workflow receipt.
        temporary = api('git-tokens', dict(title='late', repository_id=repository['id'], writable=True, days=1), admin, 201)
        late = dict(env, GIT_CONFIG_VALUE_0='Authorization: Bearer ' + temporary['token'])
        with locked_push(hooks / 'reference-transaction', root, bare, late, http, spec):
            api('git-tokens/' + temporary['item']['id'] + '/revoke', {}, admin, 204)
        git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/' + branch, fail=True)
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            assert not db.execute('SELECT 1 FROM pending_pushes').fetchall()
        print('Push: revocation while locked rejected before workflow reservation OK')
        # Exercise Git 2.54's pre-lock callback even on older Git runners.
        # No lockfile exists yet: this phase must not reserve a receipt.
        prelock = (f'{"0"*40} {first} refs/heads/{branch}\n').encode()
        subprocess.run([fixture['JEWEL'], '__jewel_receive', 'preparing'], cwd=bare,
                       input=prelock * 2048, check=True, timeout=10)
        # Keep the successful receipt pending through a hard server restart.
        with closing(sqlite3.connect(data / 'jewel.db')) as db, db:
            db.execute("INSERT INTO scheduler_leases VALUES('pushes','fixture',datetime('now','+5 minutes'))")
        # One successful and one rejected ref in the same receive-pack.
        receiver = api(hook_url, dict(url='https://partial.invalid/hook', events=['push']), admin, 201)['id']
        git('push', remote, spec, 'HEAD:refs/heads/main', fail=True)
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            assert db.execute('SELECT new_oid,done FROM pending_pushes').fetchall() == [(first, 0)]
            single, = db.execute('SELECT payload FROM webhook_deliveries WHERE hook=?', (receiver,))
            accepted = json.loads(single[0])
            assert accepted['ref'] == 'refs/heads/' + branch and accepted['after'] == first
            assert accepted['receipt'] == db.execute('SELECT receipt FROM pending_pushes').fetchone()[0]
        api(hook_url + '/' + receiver, dict(action='remove'), admin, 204)
        remote = restart()
        # An unavailable Git tree must retry without pausing the grant or
        # creating jobs from the untrusted pushed definition.
        hidden = bare.with_suffix('.away')
        bare.rename(hidden)
        try:
            with closing(sqlite3.connect(data / 'jewel.db')) as db:
                with db:
                    db.execute("DELETE FROM scheduler_leases WHERE name='pushes'")
                deadline = time.monotonic() + 12
                while not db.execute('SELECT failures FROM pending_pushes').fetchone()[0]:
                    assert time.monotonic() < deadline
                    time.sleep(.1)
                assert db.execute('SELECT done FROM pending_pushes').fetchone() == (0,)
                assert not api(f'runs/{run}/jobs', token=admin)['items']
        finally:
            hidden.rename(bare)
        outcome(first, 'queued')
        print('Push: recovered persisted receipt after restart and temporary Git unavailability OK')
        git('push', remote, spec)
        (root / 'skip').mkdir()
        (root / 'skip/no.py').write_text('pass')
        excluded = commit('skip/no.py')
        git('push', http, spec)
        outcome(excluded, 'filtered')
        git('mv', 'first.py', 'first.txt')
        rename = commit('first.txt')
        env['GIT_CONFIG_VALUE_0'] = 'Authorization: Bearer ' + git_token['token']
        try:
            git('push', http, spec)
        finally:
            env['GIT_CONFIG_VALUE_0'] = 'Authorization: Bearer ' + admin
        outcome(rename, 'queued')
        api('git-tokens/' + git_token['item']['id'] + '/revoke', {}, admin, 204)
        print('Personal Git tokens: persisted across restart and dispatched the owner’s authorized push workflow OK')
        git('push', http, ':refs/heads/' + branch)
        git('push', remote, 'HEAD:refs/replace/' + sha.decode(), fail=True)
        jobs = api(f'runs/{run}/jobs', token=admin)['items']
        assert len(jobs) == 2 and {j['push_oid'] for j in jobs} == {first, rename}, jobs
        for job in jobs:
            assert job['push_branch'] == branch and job['trust_level'] == 'presubmit'
            assert json.loads(job['commands'])[:2] == [['__jewel_checkout__', branch, '', 'pinned'],
                                                      ['git', 'checkout', '--detach', job['push_oid']]]
            assert 'echo trusted' in job['commands'] and 'untrusted' not in job['commands']
            api('jobs/' + job['id'] + '/execute', dict(argv=['true']), admin, 409)
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            assert db.execute('SELECT transport,done FROM pending_pushes ORDER BY id').fetchall() == [('ssh', 1), ('http', 1), ('http', 1)]
        proofs = bare / 'jewel-push-proofs'
        assert not list(proofs.iterdir())

        def metrics():
            with urlopen(api.__globals__['base'] + '/metrics', timeout=5) as response:
                text = response.read().decode()
                assert branch not in text and grant['id'] not in text
                return {k: int(v) for k, v in (line.split() for line in text.splitlines()
                        if line.startswith('jewel_pushes_'))}

        # Simulate disk errors separately before Git updates and after commit.
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            db.execute("""CREATE TRIGGER refuse_prepare BEFORE INSERT ON pending_pushes
                          BEGIN SELECT RAISE(ABORT,'prepare interrupted'); END""")
            git('push', http, spec, fail=True)
            git('-C', bare, 'show-ref', '--verify', '--quiet', 'refs/heads/' + branch, fail=True)
            assert metrics()['jewel_pushes_pending'] == 0
            db.execute('DROP TRIGGER refuse_prepare')
            with db:
                db.execute("UPDATE scheduler_leases SET holder='fixture',expires_at=datetime('now','+5 minutes') WHERE name='pushes'")
            db.execute("""CREATE TRIGGER refuse_commit BEFORE UPDATE OF confirmed ON pending_pushes
                          WHEN NEW.confirmed=1 BEGIN SELECT RAISE(ABORT,'commit interrupted'); END""")
            (root / 'recover.py').write_text('pass')
            recovered = commit('recover.py')
            git('push', remote, spec)
            receipt, = db.execute('SELECT receipt FROM pending_pushes WHERE confirmed=0').fetchone()
            marker = proofs / (receipt + '-' + hashlib.sha256(branch.encode()).hexdigest())
            assert marker.with_suffix('.ok').samefile(bare / 'refs/heads' / branch)
            assert metrics()['jewel_pushes_unconfirmed'] == 1
            db.execute('DROP TRIGGER refuse_commit')
            (root / 'recover.py').write_text('pass\n')
            later = commit('recover.py')
            git('push', http, spec)
            assert metrics()['jewel_pushes_pending'] == 2
            assert db.execute('SELECT new_oid,confirmed FROM pending_pushes WHERE done=0 ORDER BY id').fetchall() == [
                (recovered, 0), (later, 1)]
            fixture['Provider'].restart()
            with db:
                db.execute("DELETE FROM scheduler_leases WHERE name='pushes'")
                db.execute('UPDATE pending_pushes SET confirm_after=0 WHERE confirmed=0')
            outcome(later, 'queued')
            assert not list(proofs.iterdir())
            history = [json.loads(v) for v, in db.execute("SELECT event FROM audit_log WHERE event LIKE '%push.%' ORDER BY id")]
            assert [v['new'] for v in history if v['event'] == 'push.recovered'] == [recovered]
            assert [v['new'] for v in history if v['event'] == 'push.processed'][-2:] == [recovered, later]
            assert metrics()['jewel_pushes_pending'] == 0

            # Suppress both success callbacks on this private fixture. An actual
            # rename and a byte-identical subsequent writer must be distinguished.
            hooks = max(data.glob('.receive-*'), key=lambda p: p.stat().st_mtime_ns)
            transaction = hooks / 'reference-transaction'
            post = hooks / 'post-receive'
            original = transaction.read_bytes(), post.read_bytes()
            try:
                transaction.write_bytes(original[0].replace(b'exec ', b'[ "$1" = committed ] && exit 0\nexec '))
                post.write_bytes(b'#!/bin/sh\nexit 0\n')
                for replaced in [False, True]:
                    with db:
                        db.execute("UPDATE scheduler_leases SET holder='fixture',expires_at=datetime('now','+5 minutes') WHERE name='pushes'")
                    (root / 'recover.py').write_text('pass\n' * (3 + replaced))
                    tip = commit('recover.py')
                    git('push', http, spec)
                    head = bare / 'refs/heads' / branch
                    pinned, = proofs.iterdir()
                    assert pinned.samefile(head) and pinned.read_text().strip() == tip
                    if replaced:
                        git('-C', bare, 'update-ref', 'refs/heads/' + branch, later, tip)
                        git('-C', bare, 'update-ref', 'refs/heads/' + branch, tip, later)
                        assert not pinned.samefile(head) and pinned.read_bytes() == head.read_bytes()
                    with db:
                        db.execute('UPDATE pending_pushes SET confirm_after=0,prepared_at=0 WHERE confirmed=0')
                        db.execute("DELETE FROM scheduler_leases WHERE name='pushes'")
                    outcome(tip, 'unconfirmed' if replaced else 'queued')
                    assert not list(proofs.iterdir())
                    all_tips = [j['push_oid'] for j in api(f'runs/{run}/jobs', token=admin)['items']]
                    assert all_tips.count(tip) == int(not replaced)
                    assert all_tips.count(recovered) == all_tips.count(later) == 1
            finally:
                transaction.write_bytes(original[0])
                post.write_bytes(original[1])
            assert metrics()['jewel_pushes_unresolved'] == 1
            assert db.execute('SELECT count(*) FROM pending_pushes WHERE done=0').fetchone() == (0,)
        port = api('status', token=admin)['git_ssh']['port']
        remote = f'ssh://git@127.0.0.1:{port}/admin/demo.git'
        known.write_text(f'[127.0.0.1]:{port} ' + host.with_suffix('.pub').read_text())
        print('Push: refused preparation, committed recovery after restart, ordered successor and same-OID replacement rejection OK')
        # Generate real Git trees without creating thousands of files on disk.
        # The unchanged entries ensure each comparison only counts the new paths.
        blob = git('rev-parse', 'HEAD:recover.py').strip()
        parent = tip
        limits = [(10001, 12, 'limit_exceeded'), (10000, 12, 'queued'),
                  (8192, 128, 'limit_exceeded'), (8192, 127, 'queued')]
        for batch, (count, width, expected) in enumerate(limits):
            entries = git('ls-tree', parent)
            prefix = b'100644 blob ' + blob + b'\t'
            names = b''.join(prefix + f'{batch}-{i}'.ljust(width - 3, 'x').encode() + b'.py\n'
                             for i in range(count))
            tree = git('mktree', stdin=entries + names).decode().strip()
            parent = git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org',
                         'commit-tree', tree, '-p', parent, '-m', 'limit').decode().strip()
            git('push', http, parent + ':refs/heads/' + branch)
            result = outcome(parent, expected)
            assert not result['paused'] and not result['pending']
            with closing(sqlite3.connect(data / 'jewel.db')) as db:
                assert db.execute('SELECT done,failures FROM pending_pushes WHERE new_oid=?', (parent,)).fetchall() == [(1, 0)]
                assert db.execute('SELECT count(*) FROM jobs WHERE push_oid=?', (parent,)).fetchone() == (int(expected == 'queued'),)
        print('Push: 10000 paths and 1 MiB accepted, overflow skipped without retry, ordered successors queued OK')
        git('push', http, ':refs/heads/' + branch)
        git('-C', bare, 'update-ref', 'refs/heads/trunk', rename, sha.decode())
        (root / 'next.py').write_text('pass')
        changed = commit('next.py')
        git('push', http, spec)
        assert outcome(changed, 'changed')['paused']
        api(pushes + '/' + grant['id'] + '/stop', {}, admin)
        assert not api(pushes, token=admin)['grants']
        print('Push: partial SSH success, HTTP rename and exclusion, no-op, deletion, trusted definition, pin and pause OK')
        api(f"git-keys/{item['id']}/remove", {}, admin, 204)
        git('ls-remote', remote, fail=True)
        assert not api('git-keys', token=admin)['items']
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            events = db.execute("""SELECT u.username,json_extract(a.event,'$.kind') FROM audit_log a
                JOIN users u ON u.id=json_extract(a.event,'$.actor')
                WHERE json_extract(a.event,'$.kind') LIKE 'git.key.%' ORDER BY a.id""").fetchall()
            lifecycle = ['git.key.add', 'git.key.remove']
            # Initial key, locked push replacement, then the in-flight trash read replacement.
            assert [kind for name, kind in events if name == 'admin'] == lifecycle * 3
            assert [kind for name, kind in events if name == 'contributor'] == lifecycle
        print('Git SSH and HTTP: pinned host, key lifecycle, 3 MiB push, clones, protected branches and hidden refs OK')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        exercise(Path(tmp))
