# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline PAT imports: hold real Smart HTTP transfers at the loopback TLS forge."""
import base64
from contextlib import closing
from pathlib import Path
import runpy
import secrets
import sqlite3
import threading
import time
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener

imports = runpy.run_path(str(Path(__file__).with_name('test-import.py')))
oauth = imports['oauth']
git = imports['git']
PAT = imports['PAT']
BASIC = base64.b64encode(('oauth2:' + PAT).encode()).decode()
ACCESS = dict(provider='github', pat=PAT)
SOURCES = ('/writer/one', '/team/two')
CONFIG = '[data]\nreserve_mib=32\n[import]\nbatch_mib=1\n'
PAYLOAD = 600 * 1024


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


def remaining(seconds):
    left = deadline - time.monotonic()
    if left <= 0:
        raise TimeoutError('parallel import test exceeded its deadline')
    return min(left, seconds)


def api(*args, **kwargs):
    remaining(15)
    value = imports['api'](*args, **kwargs)
    assert PAT not in str(value) and BASIC not in str(value), 'import response leaked credentials'
    return value


class Forge(imports['Forge']):
    timeout = 30

    def smart(self, post):
        batch = self.batch
        index = SOURCES.index(self.path.split('.git/', 1)[0])
        self.src = self.sources[index]
        if batch.case == 'default' and index == 1 and not batch.targets[0].is_dir():
            batch.overlap.set()
        batch.requests[index] += 1
        if self.headers.get('Authorization'):
            assert self.headers['Authorization'] == 'Basic ' + BASIC
        if post and self.headers.get('Authorization'):
            batch.packs[index] += 1
            batch.arrived[index].set()
            if not batch.release[index].wait(remaining(30)):
                batch.expired.set()
                return self.reply({}, 504)
            if batch.case == 'failure' and index == 0:
                self.rfile.read(int(self.headers['Content-Length']))
                return self.reply({'message': PAT}, 403)
        return super().smart(post)

    def do_GET(self):
        if '.git/' not in self.path:
            assert self.headers.get('Authorization') == 'Bearer ' + PAT
            assert PAT not in self.path
        # Stop before spawning Git for item zero. A restart here can prove that
        # neither source is fetched twice, including the out-of-order success.
        if self.path.startswith('/repos/writer/one/pulls?') and self.batch.pause:
            self.send_response(429)
            # The retry deadline now survives restart. Keep it inside the 20s test budget.
            self.send_header('Retry-After', '4')
            self.end_headers()
            self.batch.limited.set()
            return
        if self.path.startswith('/repos/'):
            self.src = self.sources[int(self.path.startswith('/repos/team/two'))]
        return super().do_GET()


class Batch:
    def __init__(self, directory, admin, case):
        self.directory = directory
        self.admin = admin
        self.case = case
        self.pause = case == 'restart'
        self.requests = [0, 0]
        self.packs = [0, 0]
        self.arrived = [threading.Event(), threading.Event()]
        self.release = [threading.Event(), threading.Event()]
        if case == 'limit':
            self.release[1] = self.release[0]  # Both pack responses race from the same gate.
        self.expired = threading.Event()
        self.overlap = threading.Event()
        self.limited = threading.Event()
        self.selected = [dict(source='https://github.com' + source, owner='admin', name=f'{case}-{i}')
                         for i, source in enumerate(SOURCES)]
        self.targets = [directory / 'repos' / 'admin' / (s['name'] + '.git') for s in self.selected]

    def submit(self):
        Forge.batch = self
        plan = dict(access=ACCESS, repositories=self.selected, history=self.pause, collision='fail')
        preview = api('import-jobs/preview', plan, self.admin)
        assert [item['size_kib'] for item in preview['items']] == [5, 5]
        assert preview['size_kib'] == 10 and preview['visibility'] == 'private'
        ticket = api('import-jobs', dict(plan, confirmation=preview['confirmation']), self.admin, 202)
        assert ticket['confirmation'] == preview['confirmation']
        self.path = 'import-jobs/' + ticket['id']

    def report(self):
        report = api(self.path, token=self.admin)
        assert set(report) == {'job', 'items', 'excluded'} and 'Secrets' in str(report['excluded'])
        for index, row in enumerate(report['items']):
            if report['job']['state'] == 'failed' and row['item']['state'] == 'failed':
                assert row['retry'] == dict(history=self.case == 'restart', remote_id=str(11 + index), job_id=None)
            else:
                assert set(row) == {'item', 'summary'}
        items = [row['item'] for row in report['items']]
        assert [dict(source=i['source_url'], owner=i['target_owner'], name=i['target_name'])
                for i in items] == self.selected, self.case
        assert all(i['job_id'] == report['job']['id'] for i in items)
        assert not self.expired.is_set(), self.case
        return report

    def wait(self, *states):
        until = time.monotonic() + remaining(20)
        while time.monotonic() < until:
            report = self.report()
            actual = tuple(row['item']['state'] for row in report['items'])
            if report['job']['state'] not in ('running', 'queued'):
                assert not states, (self.case, 'premature completion', actual)
                return report
            if states and actual == states:
                assert report['job']['state'] == 'running'
                return report
            time.sleep(.1)
        raise TimeoutError((self.case, states or 'completion'))

    def rendezvous(self):
        assert self.arrived[0].wait(remaining(20)), (self.case, 'first Git POST')
        if self.case == 'default':
            self.wait('running', 'queued')
            assert self.requests[1] == 0
            self.release[0].set()
            assert self.arrived[1].wait(remaining(20)), 'second serial Git POST'
            assert not self.overlap.is_set(), 'second Git request preceded the first publication'
            self.wait('succeeded', 'running')
            assert self.targets[0].is_dir()
            return

        assert self.arrived[1].wait(remaining(20)), (self.case, 'concurrent Git POST')
        both = self.wait('running', 'running')
        for row, target in zip(both['items'], self.targets, strict=True):
            item = row['item']
            assert (self.directory / 'imports' / item['job_id'] / item['id'] / 'repo').is_dir()
            assert not target.exists()
        if self.case == 'parallel':
            self.release[1].set()
            self.wait('running', 'succeeded')
            assert not self.targets[0].exists()
            assert git(self.targets[1], 'rev-parse', 'HEAD') == git(Forge.sources[1], 'rev-parse', 'HEAD')
        elif self.case == 'failure':
            self.release[0].set()
            self.wait('failed', 'running')
            assert not self.targets[0].exists()

    def restart(self):
        self.release[1].set()
        assert self.limited.wait(remaining(20)), 'first source did not request history'
        partial = self.wait('running', 'succeeded')
        published = partial['items'][1]
        assert published['summary']['bytes'] > 512 * 1024
        assert self.requests[0] == 0 and self.packs == [0, 1]
        assert self.targets[1].is_dir() and not self.targets[0].exists()
        with closing(sqlite3.connect(self.directory / 'jewel.db', timeout=5)) as db:
            assert db.execute('SELECT job_id FROM import_queue').fetchall() == [(partial['job']['id'],)]
            assert db.execute('SELECT 1 FROM import_pages').fetchone()
        for path in self.directory.glob('jewel.db*'):
            data = path.read_bytes()
            assert PAT.encode() not in data and BASIC.encode() not in data, path.name
        before = self.requests[1]
        self.pause = False
        self.release[0].set()
        Forge.restart()
        return published, before

    def check(self, result):
        assert self.packs == [1, 1], (self.case, self.packs)
        job = result['job']
        failed = int(self.case in ('failure', 'limit', 'restart'))
        assert job['state'] == ('failed' if failed else 'succeeded'), self.case
        assert (job['imported'], job['failed'], job['skipped']) == (2 - failed, failed, 0)
        states = [row['item']['state'] for row in result['items']]
        assert states.count('failed') == failed and states.count('succeeded') == 2 - failed
        if self.case in ('failure', 'restart'):
            assert states == ['failed', 'succeeded']
        assert not any((self.directory / 'imports').glob('*'))
        with closing(sqlite3.connect(self.directory / 'jewel.db', timeout=5)) as db:
            for table in ('import_queue', 'import_installs', 'import_pages', 'import_grants'):
                assert not db.execute('SELECT 1 FROM ' + table).fetchone(), table
            for index, (row, target) in enumerate(zip(result['items'], self.targets, strict=True)):
                item, summary = row['item'], row['summary']
                repo = db.execute('SELECT id,visibility FROM repositories WHERE owner=? AND name=?',
                                  (item['target_owner'], item['target_name'])).fetchall()
                if item['state'] == 'failed':
                    assert item['error'] and summary is None and not repo and not target.exists()
                    if self.case != 'failure':
                        assert item['error'] == 'import_size_limit', self.case
                    continue
                assert repo == [(item['id'], 'private')] and item['error'] is None
                assert not (target / 'jewel-import-id').exists()
                assert b'remote ' not in (target / 'config').read_bytes()
                assert git(target, 'rev-parse', 'HEAD') == git(Forge.sources[index], 'rev-parse', 'HEAD')
                if self.case in ('limit', 'restart'):
                    assert 512 * 1024 < summary['bytes'] <= 1024 * 1024
                    assert int(git(target, 'cat-file', '-s', 'HEAD:payload.dat')) == PAYLOAD
        print(self.case, 'ordered items:', *states, 'one Git transfer per source, cleanup OK')

    def run(self):
        try:
            self.submit()
            if self.case == 'restart':
                published, before = self.restart()
            else:
                self.rendezvous()
        finally:
            for event in self.release:
                event.set()
        result = self.wait()
        if self.case == 'restart':
            assert result['items'][1] == published and self.requests[1] == before
        self.check(result)


def exercise(directory, admin):
    Forge.sources = []
    for index in range(2):
        root = directory / f'source-{index}'
        root.mkdir()
        src = imports['fixture'](root)
        git(src, 'commit', '--allow-empty', '-m', f'source {index}')
        Forge.sources.append(src)
    Batch(directory, admin, 'default').run()
    (directory / 'fixture.toml').write_text(CONFIG + 'parallelism=2\n', encoding='utf8')
    Forge.restart()
    Batch(directory, admin, 'parallel').run()
    Batch(directory, admin, 'failure').run()
    for src in Forge.sources:
        # The signed fixture tracks *.bin with LFS. These bytes must be in Git.
        (src / 'payload.dat').write_bytes(secrets.token_bytes(PAYLOAD))
        git(src, 'add', 'payload.dat')
        git(src, 'commit', '-m', 'under-reported payload')
        assert int(git(src, 'cat-file', '-s', 'HEAD:payload.dat')) == PAYLOAD
    Batch(directory, admin, 'limit').run()
    Batch(directory, admin, 'restart').run()
    for file in directory.rglob('*'):
        if file.is_file() and file != directory / '.jewel.lock':
            data = file.read_bytes()
            assert PAT.encode() not in data and BASIC.encode() not in data, file.name


if __name__ == '__main__':
    deadline = time.monotonic() + 135  # Leave room for HTTP timeout and fixture shutdown.
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    with oauth['instance'](Forge, config_text=CONFIG, extra_secrets=(PAT, BASIC)) as (directory, admin, _):
        exercise(directory, admin)
