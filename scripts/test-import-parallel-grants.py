# SPDX-License-Identifier: GPL-3.0-or-later
"""I2: shared Gitee grants, concurrent 401s and interruption before publication."""
import base64
from contextlib import closing
from pathlib import Path
import runpy
import sqlite3
import ssl
import threading
import time
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener


imports = runpy.run_path(str(Path(__file__).with_name('test-import.py')))
oauth, api, git = imports['oauth'], imports['api'], imports['git']
SOURCES = ('writer/one', 'team/two')
CONFIG = '[data]\nreserve_mib=32\n[import]\nparallelism=2\n'
markers = [oauth['STATIC'], imports['PAT']]


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


class Batch:
    def __init__(self, mode, old):
        self.mode, self.old = mode, old
        self.lock = threading.Lock()
        self.ready = threading.Event()
        self.release = threading.Event()
        self.timed_out = threading.Event()
        self.waiting = set()
        self.uploads = set()
        self.retried = set()
        self.refresh_requests = 0

    def hold(self, source):
        # Both distinct TLS requests must still be in flight when the test acts.
        with self.lock:
            assert source in SOURCES and source not in self.waiting
            self.waiting.add(source)
            if len(self.waiting) == 2:
                self.ready.set()
        if not self.release.wait(8):  # Jewel's provider request timeout is 10s.
            self.timed_out.set()
            self.ready.set()  # Let the main thread report a serial worker promptly.
            return False
        return True


class Forge(imports['Forge']):
    batch = None
    bearer = None
    basic = None

    def do_CONNECT(self):
        # The shared provider indexes its dictionaries by secret. A bad token
        # must not end up in a ThreadingHTTPServer traceback on a regression.
        try:
            super().do_CONNECT()
        except KeyError:
            raise AssertionError('Unknown fixture credential or request field') from None

    def reply(self, value, status=200):
        if self.path == '/oauth/token' and 'refresh_token' in value:
            token = value['access_token']
            Forge.bearer = 'Bearer ' + token
            Forge.basic = 'Basic ' + base64.b64encode(('oauth2:' + token).encode()).decode()
            markers.append(Forge.basic.removeprefix('Basic '))
        super().reply(value, status)

    def do_POST(self):
        batch = self.batch
        if batch and self.path == '/oauth/token':
            # Count attempts, including a duplicate using an already spent refresh
            # token, which the base fixture's successful refresh counter misses.
            with batch.lock:
                batch.refresh_requests += 1
                duplicate = batch.refresh_requests > 1
            if duplicate:
                return self.reply({}, 400)
        super().do_POST()

    def smart(self, post):
        auth = self.headers.get('Authorization')
        if auth:
            assert auth == self.basic
            if post:
                source = self.path.removeprefix('/').removesuffix('.git/git-upload-pack')
                assert source in SOURCES
                with self.batch.lock:
                    self.batch.uploads.add(source)
        super().smart(post)

    def do_GET(self):
        batch = self.batch
        if not batch or not self.path.startswith('/api/v5/repos/'):
            return super().do_GET()
        path = urlsplit(self.path).path.removeprefix('/api/v5/repos/')
        bearer = self.headers.get('Authorization')
        if batch.mode == 'rotate' and path.endswith('/pulls'):
            source = path.removesuffix('/pulls')
            if bearer == batch.old:
                return self.reply({}, 401 if batch.hold(source) else 500)
            assert bearer == self.bearer and bearer != batch.old
            with batch.lock:
                batch.retried.add(source)
        elif batch.mode != 'rotate' and path in SOURCES:
            # The same endpoint is used by submission, initial checks and final
            # verification. Only stop after each authenticated Git upload-pack.
            with batch.lock:
                fetched = path in batch.uploads
            if fetched:
                assert bearer == batch.old
                if not batch.hold(path):
                    return self.reply({}, 500)
                try:
                    return super().do_GET()
                except (ConnectionError, ssl.SSLEOFError):
                    # A cancelled worker can close its in-flight request first.
                    return
        super().do_GET()


def plan(admin, mode):
    start = api('oauth/start', dict(provider='gitee', intent='import', history=True), admin)
    callback = dict(browser=start['browser'], **oauth['authorize'](start['url'], history=True))
    markers.extend(callback[k] for k in ('browser', 'state', 'code'))
    result = api('oauth/finish', callback, admin)
    grant = result['authorization']
    assert result['token'] is None and grant['history'] is True and grant['external_id'] == '31'
    assert api('import-authorizations', token=admin)['items'] == [grant]
    access = dict(provider='gitee', grant=grant['id'])
    catalog = api('import-jobs/discover', access, admin)['items']
    assert [r['source'] for r in catalog] == ['https://gitee.com/' + s for s in SOURCES]
    selections = [dict(source=r['source'], owner='admin', name=mode + '-' + r['name']) for r in catalog]
    body = dict(access=access, repositories=selections, history=True, collision='fail')
    body['confirmation'] = api('import-jobs/preview', body, admin)['confirmation']
    return body


def active(db, directory, admin, path, body):
    report = api(path, token=admin)
    job = report['job']
    assert job['state'] == 'running' and job['imported'] == 0
    items = [row['item'] for row in report['items']]
    assert [item['state'] for item in items] == ['running', 'running']
    assert db.execute('''SELECT q.job_id,g.id FROM import_queue q JOIN import_grants g USING(job_id)
        WHERE length(q.secret)=0 AND g.history=1 AND g.session_hash IS NULL AND length(g.secret)>0
        AND g.provider='gitee' AND g.external_id=q.account''').fetchall() == [(job['id'], body['access']['grant'])]
    ids = {item['id'] for item in items}
    assert len(ids) == 2
    assert {row[0] for row in db.execute('SELECT item_id FROM import_installs')} == ids
    assert {row[0] for row in db.execute('SELECT DISTINCT item_id FROM import_pages')} == ids
    for item in items:
        stage = directory / 'imports' / job['id'] / item['id']
        assert stage.is_dir() and not (directory / 'repos/admin' / (item['target_name'] + '.git')).exists()
        if Forge.batch.mode != 'rotate':
            assert (stage / 'repo/HEAD').is_file()


def cleaned(db, directory, job_id):
    # The cancel endpoint commits the terminal state before workers have removed
    # both private directories and resolved the corresponding install intents.
    stage = directory / 'imports' / job_id
    deadline = time.monotonic() + 8
    while stage.exists() or db.execute('SELECT 1 FROM import_installs').fetchone():
        if time.monotonic() >= deadline:
            raise TimeoutError('Import staging or install intent survived completion')
        time.sleep(.05)
    for table in ('import_queue', 'import_pages', 'import_grants'):
        assert not db.execute('SELECT 1 FROM ' + table).fetchone(), table


def check_result(db, directory, admin, body, report, mode):
    assert set(report) == {'job', 'items', 'excluded'}
    job = report['job']
    state = {'rotate': 'succeeded', 'cancel': 'cancelled'}.get(mode, 'failed')
    assert job['state'] == state and job['cursor'] is None
    counts = {'succeeded': (2, 0), 'failed': (0, 2), 'cancelled': (0, 0)}
    assert (job['imported'], job['failed']) == counts[state] and job['skipped'] == 0
    cleaned(db, directory, job['id'])
    finished = db.execute('''SELECT json_extract(event,'$.state') FROM audit_log
        WHERE json_valid(event) AND json_extract(event,'$.event')='import.finished'
        AND json_extract(event,'$.job')=?''', (job['id'],)).fetchall()
    assert finished == [(state,)]
    assert api('import-authorizations', token=admin)['items'] == []
    for selection, row in zip(body['repositories'], report['items'], strict=True):
        if state == 'failed':
            assert row['retry'] == dict(history=True, remote_id='11' if selection['source'].endswith('/one') else '12',
                                        job_id=None)
        else:
            assert set(row) == {'item', 'summary'}
        item, summary = row['item'], row['summary']
        name = selection['name']
        assert (item['source_url'], item['target_owner'], item['target_name']) == (selection['source'], 'admin', name)
        assert item['job_id'] == job['id'] and item['state'] == state
        target = directory / 'repos/admin' / (name + '.git')
        rows = db.execute("SELECT id,visibility FROM repositories WHERE owner='admin' AND name=?", (name,)).fetchall()
        if state != 'succeeded':
            assert item['error'] and summary is None and not target.exists() and not rows
            api(f'repositories/admin/{name}/branches', token=admin, status=404)
            continue
        assert rows == [(item['id'], 'private')] and item['error'] is None
        assert summary['history'] is True and (summary['commits'], summary['refs']) == (4, 3)
        assert (summary['issues'], summary['pulls'], summary['comments']) == (1, 2, 2)
        assert not (target / 'jewel-import-id').exists() and b'remote ' not in (target / 'config').read_bytes()
        assert git(target, 'rev-parse', 'HEAD', 'refs/jewel/import/pr/8/head') == git(Forge.src, 'rev-parse', 'HEAD', 'dev')
        git(target, 'fsck', '--connectivity-only')
        issue, = api(f'repositories/admin/{name}/issues', token=admin)['items']
        assert issue['original_number'] == 'IA4' and issue['source_url'].startswith(selection['source'] + '/')


def exercise(db, directory, admin, mode):
    body = plan(admin, mode)
    before = oauth['Provider'].refreshed
    batch = Forge.batch = Batch(mode, Forge.bearer)
    assert batch.old in Forge.grants
    try:
        ticket = api('import-jobs', body, admin, 202)
        path = 'import-jobs/' + ticket['id']
        api('import-jobs', body, admin, 403)
        assert not api('import-authorizations', token=admin)['items']
        assert batch.ready.wait(25) and not batch.timed_out.is_set(), (mode, 'two distinct requests did not overlap')
        active(db, directory, admin, path, body)
        assert batch.refresh_requests == 0
        if mode == 'revoke':
            # Claimed grants no longer belong to a session. Rotating the Gitee
            # application revokes the job grant even while the old token works.
            oauth['configure']('gitee', admin)
            assert not db.execute('SELECT 1 FROM import_grants').fetchone()
        elif mode == 'cancel':
            api(path + '/cancel', {}, admin, 204)
        elif mode == 'expire':
            assert db.execute('UPDATE import_queue SET deadline=0 WHERE job_id=?', (ticket['id'],)).rowcount == 1
    finally:
        batch.release.set()
    assert not batch.timed_out.is_set(), (mode, 'parallel import barrier timed out')
    result = imports['wait'](path, admin, lambda j: j['state'] not in ('queued', 'running'))
    check_result(db, directory, admin, body, result, mode)
    assert batch.uploads == set(SOURCES)
    assert batch.refresh_requests == oauth['Provider'].refreshed - before == int(mode == 'rotate')
    if mode == 'rotate':
        assert batch.retried == set(SOURCES) and batch.old not in Forge.grants and Forge.bearer in Forge.grants
    Forge.batch = None
    print('Gitee parallel imports:', mode, 'two active items, one-shot grant, publication and cleanup OK')


if __name__ == '__main__':
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    with oauth['instance'](Forge, config_text=CONFIG, extra_secrets=markers) as (directory, admin, _):
        Forge.src = imports['fixture'](directory)
        oauth['configure']('gitee', admin)
        link = oauth['begin']('gitee', admin)
        markers.extend(link[k] for k in ('browser', 'state', 'code'))
        api('oauth/finish', link, admin)
        with closing(sqlite3.connect(directory / 'jewel.db', isolation_level=None)) as db:
            for mode in ('rotate', 'revoke', 'cancel', 'expire'):
                exercise(db, directory, admin, mode)
            assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
