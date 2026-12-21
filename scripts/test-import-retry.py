# SPDX-License-Identifier: GPL-3.0-or-later
"""Retry a single failed import against the loopback TLS forge and real Git."""
import base64
from contextlib import closing
from copy import deepcopy
import os
from pathlib import Path
import runpy
import secrets
import sqlite3
from uuid import uuid4

imports = runpy.run_path(str(Path(__file__).with_name('test-import.py')))
oauth = imports['oauth']
git = imports['git']
wait = imports['wait']
BaseForge = imports['Forge']
JOBS = 'import-jobs'
PREVIEW = JOBS + '/preview'
PATS = [imports['PAT']]


class Forge(BaseForge):
    fail_team = True
    writable = False
    remote_id = 12
    size = 5
    fetches = []
    denied = []

    def reply(self, value, status=200):
        if isinstance(value, dict) and value.get('full_name') == 'team/two':
            value = dict(value, id=self.remote_id, size=self.size)
        return super().reply(value, status)

    def smart(self, post):
        if self.headers.get('Authorization'):
            if self.fail_team and self.path.startswith('/team/two.git/'):
                self.denied.append(self.path)
                return self.reply({}, 403)
            if post:
                self.fetches.append(self.path)
        return super().smart(post)


def access():
    # run_path returns a copy of the namespace. Change the PAT checked by both
    # REST and upload-pack, so reusing a previous job's credential cannot work.
    PATS.append(secrets.token_urlsafe(32))
    BaseForge.smart.__globals__['PAT'] = PATS[-1]
    return dict(provider='github', pat=PATS[-1])


def api(*args, **kwargs):
    value = oauth['api'](*args, **kwargs)
    assert all(pat not in str(value) for pat in PATS)
    return value


def report(job, token):
    return api(JOBS + '/' + job, token=token)


def complete(job, token):
    result = wait(JOBS + '/' + job, token, lambda j: j['state'] not in ('queued', 'running'))
    assert result == report(job, token)
    return result


def confirm(plan, token):
    preview = api(PREVIEW, plan, token)
    assert preview['visibility'] == 'private' and preview['confirmation']
    if 'retry_item' in plan:
        selection, = plan['repositories']
        assert preview['items'] == [dict(selection, history=plan['history'], skip=False, remote_id='12',
                                        branch='trunk', size_kib=Forge.size)]
        assert preview['size_kib'] == Forge.size
    return dict(plan, confirmation=preview['confirmation'])


def submit(body, token):
    ticket = api(JOBS, body, token, 202)
    assert ticket == dict(id=ticket['id'], confirmation=body['confirmation'])
    return ticket['id']


def rejected(plan, token, status, confirmation):
    api(PREVIEW, plan, token, status)
    api(JOBS, dict(plan, confirmation=confirmation), token, status)


def retry_plan(row, credential, readonly=False):
    item, retry = row['item'], row['retry']
    assert item['state'] == 'failed' and item['error'] and row['summary'] is None
    assert retry['remote_id'] == '12' and retry['job_id'] is None
    selection = dict(source=item['source_url'], owner=item['target_owner'], name=item['target_name'],
                     allow_readonly=readonly)
    return dict(access=credential, repositories=[selection], history=retry['history'],
                collision='fail', retry_item=item['id'])


def linked(parent, child):
    expected = deepcopy(parent)
    expected['items'][-1]['retry']['job_id'] = child
    return expected


def check_guards(plan, token, admin, change_role, original, limit):
    good, bad = original['items']
    selection, = plan['repositories']
    fresh = confirm(plan, token)
    digest = fresh['confirmation']

    def deny(status, **changes):
        rejected(dict(plan, **changes), token, status, digest)

    api(JOBS, plan, token, 409)
    ordinary = dict(plan)
    del ordinary['retry_item']
    ordinary_digest = confirm(ordinary, token)['confirmation']
    assert ordinary_digest != digest
    api(JOBS, dict(plan, confirmation=ordinary_digest), token, 409)
    api(JOBS, dict(ordinary, confirmation=digest), token, 409)
    deny(400, repositories=[])
    deny(400, repositories=[selection, dict(selection, source=good['item']['source_url'], name='extra')])
    for collision in ('rename', 'skip'):
        deny(400, collision=collision)
    deny(404, retry_item=str(uuid4()))
    rejected(plan, admin, 404, digest)
    rejected(plan, oauth['STATIC'], 403, digest)
    successful = good['item']
    deny(409, retry_item=successful['id'], repositories=[dict(source=successful['source_url'],
         owner=successful['target_owner'], name=successful['target_name'], allow_readonly=False)])
    deny(409, history=False)
    deny(409, access=dict(plan['access'], provider='gitee'))
    for change in (dict(owner='importer'), dict(name='another'), dict(source=good['item']['source_url'])):
        deny(409, repositories=[dict(selection, **change)])
    deny(400, repositories=[dict(selection, allow_readonly=False)])
    # Revoke after the initial permission check, before the enqueue transaction.
    BaseForge.on_account = lambda: change_role('reporter')
    api(JOBS, fresh, token, 403)
    assert BaseForge.on_account is None
    deny(403)
    change_role('owner')
    # A login or URL can be reused by a different provider account or repository.
    Forge.account = dict(imports['WRITER'], id=99)
    deny(409)
    Forge.account = dict(imports['WRITER'], login='renamed')
    Forge.remote_id = 912
    deny(409)
    Forge.remote_id = 12
    Forge.size = limit * 1024 + 1
    deny(400)
    Forge.size = 6
    api(JOBS, fresh, token, 409)
    updated = confirm(plan, token)
    assert updated['confirmation'] != digest
    assert report(bad['item']['job_id'], token) == original
    return updated


def audit(db):
    return db.execute("""SELECT event->>'$.actor',event->>'$.job',event->>'$.item',event->>'$.parent_job'
                         FROM audit_log WHERE event->>'$.event'='import.retry' ORDER BY id""").fetchall()


def check_rollback(database, body, token, original):
    with closing(sqlite3.connect(database)) as db:
        def snapshot():
            tables = db.execute("SELECT name FROM sqlite_master WHERE type='table' AND name GLOB 'import_*'")
            counts = {name: db.execute(f'SELECT count(*) FROM "{name}"').fetchone()[0] for name, in tables}
            events = db.execute("SELECT event FROM audit_log WHERE event->>'$.event' GLOB 'import.*' ORDER BY id")
            return counts, events.fetchall()

        before = snapshot()
        db.executescript("""CREATE TRIGGER refuse_retry BEFORE INSERT ON audit_log
            WHEN NEW.event->>'$.event'='import.retry' BEGIN SELECT RAISE(ABORT,'fixture'); END;""")
        try:
            api(JOBS, body, token, 500)
            assert snapshot() == before and not audit(db)
            assert report(original['job']['id'], token) == original
            assert api(JOBS, token=token)['items'] == [original['job']]
        finally:
            db.execute('DROP TRIGGER refuse_retry')


def verify_git(folder, history):
    for args in [('symbolic-ref', 'HEAD'), ('for-each-ref', '--format=%(objectname) %(refname)', 'refs/heads', 'refs/tags'),
                 ('cat-file', 'commit', 'v1^{commit}'), ('cat-file', 'tag', 'v1')]:
        assert git(folder, *args) == git(Forge.src, *args)
    assert not git(folder, 'for-each-ref', 'refs/pull', 'refs/remotes')
    if history:
        for number in (8, 9):
            assert git(folder, 'rev-parse', f'refs/jewel/import/pr/{number}/head') == git(Forge.src, 'rev-parse', 'dev')
    else:
        assert not git(folder, 'for-each-ref', 'refs/jewel/import')
    assert not git(folder, 'remote')
    git(folder, 'fsck', '--connectivity-only')


def check_race(directory, token, admin, original, plan, body):
    parent = original['job']['id']
    # Let another request commit while this one is already querying /user.
    # Recover its ID from the old report before looking at the winning ticket.
    tickets = []
    Forge.pause_team, Forge.retry_after = True, 4  # Persisted across the restart below.
    BaseForge.on_account = lambda: tickets.append(submit(body, token))
    api(JOBS, body, token, 409)
    receipt = report(parent, token)
    child = receipt['items'][1]['retry']['job_id']
    assert child and child != parent and tickets == [child] and receipt == linked(original, child)
    path = JOBS + '/' + child
    paused = wait(path, token, lambda j: '限流' in (j['cursor'] or ''))
    row, = paused['items']
    assert row['item']['state'] == 'running' and 'retry' not in row
    assert row['item']['id'] != plan['retry_item'] and row['item']['job_id'] == child
    api(path, token=admin, status=404)
    rejected(plan, token, 409, body['confirmation'])
    rejected(dict(plan, retry_item=row['item']['id']), token, 409, body['confirmation'])
    event = (original['job']['user_id'], child, plan['retry_item'], parent)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        assert audit(db) == [event]
        assert db.execute('SELECT job_id FROM import_queue').fetchall() == [(child,)]
    Forge.pause_team = False
    Forge.restart()
    assert report(parent, token) == receipt
    result = complete(child, token)
    job = result['job']
    assert (job['state'], job['imported'], job['failed'], job['skipped']) == ('succeeded', 1, 0, 0)
    success, = result['items']
    assert success['item'] == dict(row['item'], state='succeeded', error=None) and 'retry' not in success
    for field in ('source_url', 'target_owner', 'target_name'):
        assert success['item'][field] == original['items'][1]['item'][field]
    summary = success['summary']
    assert summary['history'] is True and (summary['refs'], summary['commits']) == (3, 5)
    assert (summary['issues'], summary['pulls']) == (1, 2)
    assert len(api('repositories/team/two/issues', token=admin)['items']) == 1
    verify_git(directory / 'repos/team/two.git', True)
    for restart in (False, True):
        if restart:
            Forge.restart()
        assert report(parent, token) == receipt and report(child, token) == result
        rejected(plan, token, 409, body['confirmation'])
        assert api(JOBS, token=token)['items'] == [job, original['job']]
        with closing(sqlite3.connect(directory / 'jewel.db')) as db:
            assert audit(db) == [event]
            assert db.execute('SELECT count(*) FROM import_items').fetchone() == (3,)
    return event


def check_chain(directory, token, admin, selections, event):
    # Reuse the occupied first destination to produce a skipped sibling. A
    # failed retry itself gets one new chance, independent of its parent's.
    Forge.fail_team, Forge.writable = True, True
    one, two = selections
    two = dict(two, name='chain', allow_readonly=False)
    batch = dict(access=access(), repositories=[one, two], history=False, collision='skip')
    root = submit(confirm(batch, token), token)
    first = complete(root, token)
    skipped, failed = first['items']
    assert first['job']['state'] == 'failed' and first['job']['skipped'] == first['job']['failed'] == 1
    assert skipped['item']['state'] == 'skipped' and 'retry' not in skipped
    assert failed['retry']['history'] is False
    plan = retry_plan(failed, access())
    body = confirm(plan, token)
    rejected(dict(plan, retry_item=skipped['item']['id'], repositories=[one]), token, 409, body['confirmation'])
    child = submit(body, token)
    second = complete(child, token)
    assert second['job']['state'] == 'failed' and report(root, token) == linked(first, child)
    rejected(plan, token, 409, body['confirmation'])
    again = retry_plan(second['items'][0], access())
    assert again['history'] is False and again['retry_item'] != plan['retry_item']
    api(JOBS, dict(again, confirmation=body['confirmation']), token, 409)
    Forge.fail_team = False
    last = submit(confirm(again, token), token)
    result = complete(last, token)
    assert result['job']['state'] == 'succeeded' and result['items'][0]['summary']['history'] is False
    assert report(root, token) == linked(first, child) and report(child, token) == linked(second, last)
    verify_git(directory / 'repos/team/chain.git', False)

    Forge.fail_team = True
    blocked = dict(batch, access=access(), repositories=[dict(two, name='blocked')], collision='fail')
    job = submit(confirm(blocked, token), token)
    failed, = complete(job, token)['items']
    retry = retry_plan(failed, access())
    confirmation = confirm(retry, token)['confirmation']
    api('repositories', dict(owner='team', name='blocked'), admin, 201)
    rejected(retry, token, 400, confirmation)
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        actor = event[0]
        assert audit(db) == [event, (actor, child, plan['retry_item'], root), (actor, last, again['retry_item'], child)]


def check_cleanup(directory):
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        for table in ('import_queue', 'import_grants', 'import_pages', 'import_installs'):
            assert not db.execute('SELECT 1 FROM ' + table).fetchall(), table
        assert not db.execute('PRAGMA foreign_key_check').fetchall()
        for job, in db.execute('SELECT id FROM import_jobs'):
            assert not (directory / 'imports' / job).exists()
    markers = [pat.encode() for pat in PATS] + [base64.b64encode(('oauth2:' + pat).encode()) for pat in PATS]
    for path in directory.rglob('*'):
        if path.is_file() and path != directory / '.jewel.lock':
            data = path.read_bytes()
            assert not any(marker in data for marker in markers), path.name


def exercise(directory, admin):
    (directory / 'fixture.toml').write_text('[data]\nreserve_mib=32\n')
    Forge.restart()
    Forge.src = imports['fixture'](directory)
    member = api('admin/members', dict(username='importer'), admin, 201)
    token = api('auth/login', dict(username='importer', password=member['initial_password']))['token']
    api('auth/change-password', dict(username='importer', password=secrets.token_hex(16)), token)
    org = api('organizations', dict(name='Team', slug='team'), admin, 201)
    members = f"admin/organizations/{org['id']}/members"

    def change_role(role):
        revision = api(members, token=admin)['revision']
        api(members, dict(user_id=member['user']['id'], role=role, expected_revision=revision), admin)

    change_role('owner')
    credential = dict(provider='github', pat=PATS[0])
    catalog = api(JOBS + '/discover', credential, token)
    personal, team = catalog['items']
    selections = [dict(source=personal['source'], owner='importer', name='one', allow_readonly=False),
                  dict(source=team['source'], owner='team', name='two', allow_readonly=True)]
    batch = dict(access=credential, repositories=selections, history=True, collision='fail')
    parent = submit(confirm(batch, token), token)
    original = complete(parent, token)
    job = original['job']
    assert job['user_id'] == member['user']['id']
    assert (job['state'], job['imported'], job['failed'], job['skipped']) == ('failed', 1, 1, 0)
    good, bad = original['items']
    assert good['item']['state'] == 'succeeded' and good['summary']['commits'] == 4 and 'retry' not in good
    assert bad['retry'] == dict(history=True, remote_id='12', job_id=None)
    assert Forge.denied and not (directory / 'repos/team/two.git').exists()
    api(JOBS + '/' + parent, token=admin, status=404)
    folder = directory / 'repos/importer/one.git'
    verify_git(folder, True)
    refs = git(folder, 'show-ref', '--head')
    issues = api('repositories/importer/one/issues', token=admin)
    assert len(issues['items']) == 1
    check_cleanup(directory)
    Forge.restart()
    assert report(parent, token) == original
    Forge.fail_team = False
    git(Forge.src, 'commit', '--allow-empty', '-m', 'only the retry should see this')
    plan = retry_plan(bad, access(), readonly=True)
    assert plan['repositories'] == [selections[1]]
    body = check_guards(plan, token, admin, change_role, original, catalog['max_mib'])
    check_rollback(directory / 'jewel.db', body, token, original)
    event = check_race(directory, token, admin, original, plan, body)
    assert Forge.fetches == ['/writer/one.git/git-upload-pack', '/team/two.git/git-upload-pack']
    check_cleanup(directory)
    print('Mixed import, new PAT, identity and permissions, read-only consent, stale preview, audit rollback and race OK')
    check_chain(directory, token, admin, selections, event)
    assert git(folder, 'show-ref', '--head') == refs and git(folder, 'rev-parse', 'HEAD') != git(Forge.src, 'rev-parse', 'HEAD')
    assert api('repositories/importer/one/issues', token=admin) == issues
    assert Forge.fetches.count('/writer/one.git/git-upload-pack') == 1
    assert Forge.attempts['api.github.com', '/repos/writer/one/issues'] == 1
    check_cleanup(directory)
    print('Restart receipts, skipped sibling, retry chain, occupied target, original Git refs and credential cleanup OK')


if __name__ == '__main__':
    os.environ['NO_PROXY'] = os.environ['no_proxy'] = '127.0.0.1,localhost'
    with oauth['instance'](Forge, extra_secrets=PATS) as (directory, admin, _):
        exercise(directory, admin)
