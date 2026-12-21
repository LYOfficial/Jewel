# SPDX-License-Identifier: GPL-3.0-or-later
"""V4 HTTP acceptance. Requires Git, OpenSSL and an already built JEWEL_TEST_BINARY.

Use the disposable server's private bare repository. Only the terminal release
records are fixtures; no deployment node, agent, browser or Git checkout is used.
"""
import json
import os
from pathlib import Path
import runpy
import secrets
import shlex
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from contextlib import ExitStack, closing, contextmanager
from urllib.error import HTTPError
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener, install_opener, urlopen
from uuid import uuid4


fixture = runpy.run_path(str(Path(__file__).resolve().with_name('test-oauth.py')))
api = fixture['api']
REASON = 'fixture-only failed health diagnostic'
CONTENT = 'private-blob-' + secrets.token_hex(12)
CHANGED = {'deleted.txt', 'added.txt', 'src/health.py', 'old name.txt', '新 名.txt', 'asset.bin'}
LONG = ('界' * 80 + '/') * 4 + 'é' * 30
INVALID = [b'bad\\name', b'bad\nname', b'bad\tname', b'bad\x7f', b'bad\xff', b'/file', b'dir/',
           b'a//b', b'./file', b'dir/../file', (LONG + 'x').encode(),
           *(('bad' + c + 'file').encode() for c in '\x85\u061c\u200e\u200f\u2028\u2029\u202e\u2066\u2069')]


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected Jewel redirect')


class History:
    def __init__(self, bare):
        self.bare = bare
        self.env = {k: v for k, v in os.environ.items() if not k.startswith('GIT_')}
        self.env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)
        assert self.git('rev-parse', '--is-bare-repository') == 'true'
        self.blob = self.git('hash-object', '-w', '--stdin', data=CONTENT.encode())
        old = self.git('hash-object', '-w', '--stdin', data=b'200\n')
        binary = self.git('hash-object', '-w', '--stdin', data=b'\0old')
        changed = self.git('hash-object', '-w', '--stdin', data=b'\0new')
        before = {'unchanged': old, 'deleted.txt': old, 'src/health.py': old,
                  'old name.txt': self.blob, 'asset.bin': binary}
        after = {'unchanged': old, 'added.txt': changed, 'src/health.py': self.blob,
                 '新 名.txt': self.blob, 'asset.bin': changed}
        self.base = self.commit(self.tree(before))
        # The immediate parent has already deleted the file. Comparing with
        # HEAD, the first parent, or only the last patch all give wrong answers.
        parent = self.commit(self.tree({p: v for p, v in before.items() if p != 'deleted.txt'}), self.base)
        self.failed = self.commit(self.tree(after), parent)
        self.tip = self.commit(self.tree({**after, 'only-on-main': old}), self.failed)
        self.git('update-ref', 'refs/heads/main', self.tip)
        self.empty = self.commit(self.tree({}))
        self.git('update-ref', 'refs/heads/empty', self.empty)

    def git(self, *args, data=b''):
        return subprocess.check_output(['git', '-C', self.bare, '-c', 'user.name=Fixture',
                                        '-c', 'user.email=test@example.invalid', *args],
                                       env=self.env, input=data, timeout=10).decode('ascii').strip()

    def tree(self, files):
        entries, folders = [], {}
        for path, oid in files.items():
            name, slash, rest = path.partition('/')
            if slash:
                folders.setdefault(name, {})[rest] = oid
            else:
                entries.append(f'100644 blob {oid}\t{name}\0')
        for name, children in folders.items():
            entries.append(f'040000 tree {self.tree(children)}\t{name}\0')
        return self.git('mktree', '-z', data=''.join(entries).encode())

    def commit(self, tree, parent=None):
        return self.git('commit-tree', tree, *(['-p', parent] if parent else []), '-m', 'fixture')

    def candidate(self, tree):
        oid = self.commit(tree, self.empty)
        self.git('update-ref', 'refs/heads/candidate', oid)
        return oid

    def malformed(self, name):
        # Even paths rejected by the index can occur in imported raw trees.
        # Include a safe sibling: silently dropping a bad name must not pass.
        raw = b''.join(b'100644 ' + path + b'\0' + bytes.fromhex(self.blob)
                       for path in sorted([b'a-safe', name]))
        return self.candidate(self.git('hash-object', '--literally', '-t', 'tree', '-w', '--stdin', data=raw))


def git_gate(folder):
    """On CI revoke the admin after the real diff, before Git closes stdout."""
    git = shlex.quote(shutil.which('git'))
    gate = folder / 'git'
    demote = '''import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    assert db.execute("UPDATE users SET is_superadmin=0 WHERE username='admin'").rowcount == 1'''
    gate.write_text(f'''#!/bin/sh
set -eu
flag={shlex.quote(str(folder / 'armed'))}
case " $* " in
  *" diff "*) if test -f "$flag"; then
    {git} "$@"
    {shlex.quote(sys.executable)} -c {shlex.quote(demote)} "$(cat "$flag")"
    rm "$flag"
    exit 0
  fi;;
esac
exec {git} "$@"
''', encoding='utf8')
    gate.chmod(0o700)


class RollbackChanges(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        stack = ExitStack()
        cls.addClassCleanup(stack.close)
        install_opener(build_opener(ProxyHandler({}), NoRedirect()))
        private = [CONTENT, fixture['STATIC']]
        path = os.environ['PATH']
        if os.name == 'posix':
            folder = Path(stack.enter_context(tempfile.TemporaryDirectory()))
            git_gate(folder)
            cls.flag = folder / 'armed'
            os.environ['PATH'] = str(folder) + os.pathsep + path
        try:
            directory, cls.admin, admin_password = stack.enter_context(fixture['instance'](
                extra_secrets=private, config_text='[probes]\ninterval_seconds=0\n'))
        finally:
            os.environ['PATH'] = path
        cls.database = directory / 'jewel.db'
        cls.db = stack.enter_context(closing(sqlite3.connect(cls.database)))
        cls.db.execute('PRAGMA foreign_keys=ON')
        cls.revoked = api('auth/login', dict(username='admin', password=admin_password))['token']
        private.append(cls.revoked)
        api('auth/logout', {}, cls.revoked, 204)
        initial = api('admin/members', dict(username='operator'), cls.admin, 201)['initial_password']
        cls.member = api('auth/login', dict(username='operator', password=initial))['token']
        password = secrets.token_hex(24)
        private.extend([initial, cls.member, password])
        api('auth/change-password', dict(username='operator', password=password), cls.member)
        actor = api('auth/me', token=cls.member)['identity']['user']['id']
        repo, cls.other_repo = [api('repositories', dict(owner='admin', name=name, visibility='private'),
                                    cls.admin, 201)['repository']['id'] for name in ('delivery', 'neighbor')]
        cls.history = h = History(directory / 'repos/admin/delivery.git')
        cls.server, cls.other_server, cls.follow_up = (str(uuid4()) for _ in range(3))
        with cls.db as db:
            db.executemany('''INSERT INTO servers(id,name,host,port,user,role,region)
                              VALUES(?,?,'unused.invalid',22,'fixture','deploy','test')''',
                           [(cls.server, 'delivery'), (cls.other_server, 'neighbor')])
            db.execute('INSERT INTO server_grants VALUES(?,?,0,1,0,0)', (cls.server, actor))

            def release(minute, revision, repository=repo, server=cls.server, rollback=None):
                task, run, deployment = (str(uuid4()) for _ in range(3))
                at = f'2026-01-01 00:{minute:02}:00'
                db.execute('''INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                              VALUES(?,?,'Publish','','single','human_required',2)''', (task, repository))
                db.execute('INSERT INTO runs(id,task_id,state,created_at,updated_at) VALUES(?,?,?,?,?)',
                           (run, task, 'RolledBack' if rollback else 'Succeeded', at, at))
                db.execute('''INSERT INTO deployments(id,run_id,server_id,revision,state,health,rollback_revision,
                              created_at,updated_at) VALUES(?,?,?,?,?,?,?,?,?)''',
                           (deployment, run, server, revision, 'rolled_back' if rollback else 'succeeded',
                            'failed' if rollback else 'healthy', rollback, at, at))
                if rollback:
                    cls.description = dict(deployment_id=deployment, run_id=run, server_id=server,
                                           revision=revision, rollback_revision=rollback, result='RolledBack',
                                           reason=REASON, checkpoint_ref='refs/jewel/runs/' + run)
                    db.execute('''INSERT INTO tasks(id,repository_id,title,description,mode,merge_policy,max_rework)
                                  VALUES(?,?,'Investigate failed deployment',?,'single','human_required',2)''',
                               (cls.follow_up, repository, json.dumps(cls.description)))
                db.execute('''INSERT INTO run_releases(run_id,server_id,config_digest,deployment_id,phase,follow_up_task_id)
                              VALUES(?,?,?,?,'finished',?)''',
                           (run, server, secrets.token_hex(32), deployment, cls.follow_up if rollback else None))
                return deployment, run, task

            cls.previous, cls.previous_run, cls.previous_task = release(1, h.base)
            release(2, h.base, server=cls.other_server)
            release(3, h.base, repository=cls.other_repo)
            cls.current, cls.run_id, _ = release(4, h.failed, rollback=h.base)
            release(5, h.base)  # A newer success cannot justify an earlier rollback.
        cls.endpoint = 'deployments/' + cls.current
        assert api(cls.endpoint, token=cls.member)['run_id'] is None
        linked = api(cls.endpoint + '/follow-up', token=cls.admin)
        assert linked['task_id'] == cls.follow_up and linked['investigation_run_id'] is None

    def snapshot(self):
        tables = ('tasks', 'runs', 'run_events', 'deployments', 'run_releases', 'release_transfers',
                  'agent_dispatch', 'jobs', 'audit_log')
        return {name: self.db.execute(f'SELECT * FROM {name} ORDER BY rowid').fetchall() for name in tables}

    def get(self, token, status=200, *, deployment=None, query=''):
        url = api.__globals__['base'] + f'/api/v1/deployments/{deployment or self.current}/rollback-changes' + query
        before = self.snapshot()
        try:
            response = urlopen(Request(url, headers={'Authorization': 'Bearer ' + token} if token else {}), timeout=15)
        except HTTPError as exc:
            response = exc
        with response:
            self.assertEqual(response.status, status)
            self.assertEqual(response.geturl(), url)
            self.assertEqual(response.headers.get('Cache-Control'), 'private, no-store')
            self.assertEqual(response.headers.get_content_type(), 'application/json')
            body = json.load(response)
        self.assertTrue(self.snapshot() == before, 'comparison modified release or investigation state')
        private = [CONTENT, REASON, self.follow_up, 'refs/jewel/', str(self.database.parent)]
        if status != 200:
            self.assertEqual(body['details'], dict(http_status=status))
            self.assertNotIn('paths', body)
            private.extend([*CHANGED, self.run_id, self.server, self.previous, self.history.failed, self.history.base])
        text = json.dumps(body, ensure_ascii=False)
        self.assertFalse(any(value in text for value in private), 'private comparison data disclosed')
        return body

    def expect(self, paths=CHANGED, *, base=None, failed=None):
        body = self.get(self.admin)
        names = body.pop('paths')
        self.assertEqual(body, dict(deployment_id=self.current, run_id=self.run_id, server_id=self.server,
                                    revision=failed or self.history.failed, rollback_revision=base or self.history.base,
                                    previous_deployment_id=self.previous))
        self.assertIsInstance(names, list)
        self.assertCountEqual(names, paths)

    @contextmanager
    def change(self, table, key, **fields):
        where = 'deployment_id' if table == 'run_releases' else 'id'
        columns = ','.join(fields)
        original, = self.db.execute(f'SELECT {columns} FROM {table} WHERE {where}=?', (key,))

        def update(values):
            with self.db:
                changes = ','.join(f'{field}=?' for field in fields)
                self.db.execute(f'UPDATE {table} SET {changes} WHERE {where}=?', (*values, key))
        update(fields.values())
        try:
            yield
        finally:
            update(original)

    @contextmanager
    def revisions(self, base, failed):
        # Align all three pins so object/path rejection cannot pass because of a stale task.
        pins = dict(rollback_revision=base, revision=failed)
        with (self.change('deployments', self.previous, revision=base),
              self.change('deployments', self.current, **pins),
              self.change('tasks', self.follow_up, description=json.dumps(dict(self.description, **pins)))):
            yield

    def test_pinned_paths_and_read_only(self):
        h = self.history
        refs = h.git('show-ref')
        self.expect()
        h.git('update-ref', 'refs/heads/main', h.failed, h.tip)
        try:
            self.expect()
            self.assertEqual(h.git('rev-parse', 'refs/heads/main'), h.failed)
        finally:
            h.git('update-ref', 'refs/heads/main', h.tip, h.failed)
        self.expect()
        self.assertEqual(h.git('show-ref'), refs)
        self.assertIsNone(api(self.endpoint + '/follow-up', token=self.admin)['investigation_run_id'])

    def test_access_and_query(self):
        for token, status in ((None, 401), (self.revoked, 401), (self.member, 403), (fixture['STATIC'], 403)):
            self.get(token, status)
            self.get(token, status, deployment='missing')
        for query in ('?revision=' + self.history.tip, '?rollback_revision=main', '?paths=x', '?unknown='):
            self.get(self.admin, 400, query=query)
        for key in ('missing', self.previous):
            self.get(self.admin, 404, deployment=key)
        with self.change('run_releases', self.current, follow_up_task_id=None):
            self.get(self.admin, 404)
        self.expect()
        with self.change('users', api('auth/me', token=self.admin)['identity']['user']['id'], is_superadmin=0):
            self.get(self.admin, 403)
        self.expect()

    @unittest.skipUnless(os.name == 'posix', 'requires a POSIX Git wrapper')
    def test_revoked_during_git(self):
        self.flag.write_text(str(self.database), encoding='utf8')
        try:
            self.get(self.admin, 403)
            self.assertFalse(self.flag.exists(), 'real diff was not intercepted')
        finally:
            self.flag.unlink(missing_ok=True)
            with self.db:
                self.db.execute("UPDATE users SET is_superadmin=1 WHERE username='admin'")
        self.expect()

    def test_inconsistent_links(self):
        for table, key, fields in [
            ('tasks', self.follow_up, dict(repository_id=self.other_repo)),
            ('tasks', self.follow_up, dict(description=json.dumps(dict(self.description, revision=self.history.tip)))),
            ('tasks', self.follow_up, dict(description=json.dumps(dict(self.description, rollback_revision=self.history.tip)))),
            ('run_releases', self.current, dict(server_id=self.other_server)),
            ('run_releases', self.previous, dict(server_id=self.other_server)),
            ('run_releases', self.previous, dict(phase='inspection')),
            ('runs', self.previous_run, dict(state='NeedsHuman')),
            ('tasks', self.previous_task, dict(repository_id=self.other_repo)),
            ('deployments', self.previous, dict(health='failed')),
            ('deployments', self.previous, dict(revision=self.history.tip)),
            ('deployments', self.previous, dict(updated_at='2026-01-01 00:06:00')),
        ]:
            with self.subTest(table=table, fields=fields, key=key), self.change(table, key, **fields):
                self.get(self.admin, 409)
        with (self.change('deployments', self.previous, server_id=self.other_server),
              self.change('run_releases', self.previous, server_id=self.other_server)):
            self.get(self.admin, 409)
        self.expect()

    def test_commit_identity(self):
        h = self.history
        hidden = h.commit(h.tree({'checkpoint': h.blob}))
        h.git('update-ref', 'refs/jewel/runs/' + self.run_id, hidden)
        h.git('tag', '-a', 'release', '-m', 'fixture', h.failed)
        missing = 'f' * len(h.base)
        for wrong in (missing, h.failed[:12], 'main', h.base, h.blob, hidden,
                      h.git('rev-parse', 'refs/tags/release'), h.git('rev-parse', h.failed + '^{tree}')):
            with self.subTest(failed=wrong), self.revisions(h.base, wrong):
                self.get(self.admin, 409)
        with self.revisions(missing, h.failed):
            self.get(self.admin, 409)
        self.expect()

    def test_path_limits(self):
        h = self.history
        identical = h.candidate(h.tree({}))
        with self.revisions(h.empty, identical):
            self.expect([], base=h.empty, failed=identical)
        self.assertEqual(len(LONG.encode()), 1024)
        paths = {f'p-{i:03}' for i in range(199)} | {LONG}
        oid = h.candidate(h.tree(dict.fromkeys(paths, h.blob)))
        with self.revisions(h.empty, oid):
            self.expect(paths, base=h.empty, failed=oid)
        oid = h.candidate(h.tree(dict.fromkeys(paths | {'overflow'}, h.blob)))
        with self.revisions(h.empty, oid):
            self.get(self.admin, 409)

    def test_unsafe_paths(self):
        h = self.history
        for name in [*INVALID, b'a-safe']:  # The last tree has a duplicate entry.
            with self.subTest(name=name[:24]), self.revisions(h.empty, h.malformed(name)):
                self.get(self.admin, 409)


if __name__ == '__main__':
    unittest.main(verbosity=2)
