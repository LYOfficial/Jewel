# SPDX-License-Identifier: GPL-3.0-or-later
"""No external network: local TLS, real Smart HTTP, signed Git history and SQLite."""
import base64
import os
from pathlib import Path
import runpy
import secrets
import sqlite3
import subprocess
import time
from urllib.parse import urlsplit
from urllib.error import HTTPError
from urllib.request import Request, urlopen

oauth = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api = oauth['api']
PAT = secrets.token_urlsafe(32)
WHEN = '2023-06-09T01:02:03Z'
WRITER = dict(id=31, login='writer')
OTHER = dict(id=99, login='visitor')


def git(directory, *args, data=None):
    return subprocess.run(['git', '-C', directory, *args], check=True, input=data, timeout=30,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE).stdout


def fixture(directory):
    src = directory / 'fixture'
    src.mkdir()
    git(src, 'init', '-b', 'trunk')
    git(src, 'config', 'user.name', 'Writer')
    git(src, 'config', 'user.email', 'writer@example.org')
    git(src, 'config', 'gpg.format', 'ssh')
    git(src, 'config', 'user.signingkey', str(directory / 'signing'))
    subprocess.run(['ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-f', directory / 'signing'],
                   check=True, timeout=15, stdin=subprocess.DEVNULL)
    (src / '.gitattributes').write_text('*.bin filter=lfs diff=lfs merge=lfs -text\n')
    (src / 'README.md').write_text('seed\n')
    git(src, 'add', '.')
    git(src, 'commit', '-S', '-m', 'signed\n\nCo-authored-by: Guest <guest@example.org>')
    git(src, 'tag', '-a', 'v1', '-m', 'annotated')
    git(src, 'switch', '-c', 'dev')
    git(src, 'commit', '--allow-empty', '--author=Visitor <unverified@example.org>', '-m', 'visitor')
    git(src, 'switch', 'trunk')
    git(src, 'commit', '--allow-empty', '--author=Alias <31+writer@users.noreply.github.com>', '-m', 'alias')
    git(src, 'merge', '--no-ff', 'dev', '-m', 'merge')
    git(src, 'update-ref', 'refs/pull/8/head', 'dev')
    return src


class Forge(oauth['Provider']):
    attempts = {}
    pause = False
    retry_after = 1
    pause_team = False
    account = WRITER
    writable = True
    on_fetch = None
    on_account = None
    expire_pulls = False
    expire_catalog = False

    def smart(self, post):
        auth = self.headers.get('Authorization')
        if not auth:
            self.send_response(401)
            self.send_header('WWW-Authenticate', 'Basic realm="Fixture"')
            self.end_headers()
            return
        user, token = base64.b64decode(auth.split()[1]).decode().split(':', 1)
        assert user == 'oauth2' and (token == PAT or 'Bearer '+token in self.grants)
        assert token not in self.path
        if post:
            assert self.path.endswith('/git-upload-pack')
            args = ['upload-pack', '--stateless-rpc', '.']
            body = self.rfile.read(int(self.headers['Content-Length']))
            data = git(self.src, *args, data=body)
            if Forge.on_fetch:
                callback, Forge.on_fetch = Forge.on_fetch, None
                callback()
            kind = 'result'
        else:
            assert self.path.endswith('/info/refs?service=git-upload-pack')
            data = b'001e# service=git-upload-pack\n0000' + git(self.src, 'upload-pack', '--stateless-rpc', '--advertise-refs', '.')
            kind = 'advertisement'
        self.send_response(200)
        self.send_header('Content-Type', 'application/x-git-upload-pack-' + kind)
        self.send_header('Content-Length', str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_POST(self):
        if '.git/' in self.path:
            return self.smart(True)
        super().do_POST()

    def do_GET(self):
        if '.git/' in self.path:
            return self.smart(False)
        bearer = self.headers['Authorization']
        if bearer in self.grants:
            if self.path.endswith('/user'):
                return super().do_GET()
            if Forge.expire_catalog and '/user/repos?' in self.path:
                Forge.expire_catalog = False
                return self.reply({}, 401)
            if Forge.expire_pulls and '/pulls?' in self.path:
                Forge.expire_pulls = False
                return self.reply({}, 401)
        elif bearer != 'Bearer ' + PAT:
            return super().do_GET()
        assert self.headers['User-Agent'].startswith('Jewel/')
        path = urlsplit(self.path).path.removeprefix('/api/v5')
        host = self.headers['Host']
        github = host == 'api.github.com'
        personal = dict(id=11, full_name='writer/one', owner=WRITER, size=5, default_branch='trunk', private=True)
        team = dict(id=12, full_name='team/two', owner=dict(id=71), size=5, default_branch='trunk', permissions=dict(push=self.writable))
        if path == '/user':
            if Forge.on_account:
                callback, Forge.on_account = Forge.on_account, None
                callback()
            return self.reply(self.account)
        if path == '/user/repos':
            return self.reply([personal])
        if path in ('/user/memberships/orgs', '/user/orgs'):
            return self.reply([dict(organization=dict(login=n)) if github else dict(login=n) for n in ('team', 'sso', 'restricted')])
        if path == '/orgs/team/repos':
            return self.reply([team])
        if path == '/orgs/sso/repos':
            self.send_response(403)
            self.send_header('X-GitHub-SSO', 'required')
            self.end_headers()
            return
        if path == '/orgs/restricted/repos':
            return self.reply({}, 403)
        repo = personal if path.startswith('/repos/writer/one') else team
        prefix = '/repos/' + repo['full_name']
        assert path.startswith(prefix), path
        suffix = path[len(prefix):]
        if not suffix:
            return self.reply(repo)
        key = (host, path)
        self.attempts[key] = self.attempts.get(key, 0) + 1
        row = dict(created_at=WHEN, updated_at=WHEN, body='original body', state='closed', user=WRITER)
        if suffix == '/issues':
            return self.reply([dict(row, id=202, number=4 if github else 'IA4', title='old issue'),
                               dict(row, id=203, number=8, pull_request={})])
        if suffix == '/pulls':
            if self.pause or (self.pause_team and repo is team) or self.attempts[key] == 1:
                self.send_response(429 if github else 403)
                self.send_header('Retry-After', str(self.retry_after))
                self.end_headers()
                return
            pull = dict(row, id=303, number=8, title='old PR', merged_at=WHEN,
                        head=dict(ref='deleted', sha=git(self.src, 'rev-parse', 'dev').decode().strip()),
                        base=dict(ref='trunk'))
            return self.reply([pull, dict(pull, id=304, number=9, title='historic open PR', state='open', merged_at=None)])
        if suffix.endswith('/comments'):
            return self.reply([dict(id=401, user=OTHER, body='historic comment', created_at=WHEN)])
        if suffix.endswith('/reviews'):
            return self.reply([dict(id=402, user=WRITER, body='historic review', submitted_at=WHEN, state='APPROVED')])
        raise AssertionError(path)


def wait(path, admin, predicate):
    for _ in range(300):
        report = api(path, token=admin)
        if predicate(report['job']):
            return report
        time.sleep(.1)
    raise TimeoutError(report['job'])


def storage(directory, admin, reserve, batch=4096):
    # The networkless Compose fixture has its own 256 MiB tmpfs. Exercise
    # pressure by raising the configured floor, never filling the host disk.
    (directory / 'fixture.toml').write_text(f'[data]\nreserve_mib={reserve}\n[import]\nbatch_mib={batch}\n')
    Forge.restart()
    disk = api('admin/storage', token=admin)
    assert set(disk) == {'disk_available_bytes', 'disk_total_bytes', 'reserve_bytes'}
    assert 0 < disk['disk_available_bytes'] <= disk['disk_total_bytes']
    assert disk['reserve_bytes'] == reserve << 20
    with urlopen(api.__globals__['base'] + '/metrics', timeout=5) as response:
        metrics = dict(line.split() for line in response.read().decode().splitlines() if line.startswith('jewel_data_disk_'))
    assert metrics['jewel_data_disk_unknown'] == '0'
    assert metrics['jewel_data_disk_below_reserve'] == str(int(reserve > 32))
    if reserve > 32:
        assert metrics['jewel_data_disk_low'] == '1'


def check_limits(directory, admin, plan):
    selected = [dict(s, name=s['name'] + '-budget') for s in plan['repositories']]
    request = dict(plan, repositories=selected)
    preview = api('import-jobs/preview', request, admin)
    request['confirmation'] = preview['confirmation']
    before = api('import-jobs', token=admin)
    storage(directory, admin, 4294967295)
    assert api('import-jobs', request, admin, 507)['code'] == 'import_storage_full'
    assert api('import-jobs', token=admin) == before
    storage(directory, admin, 32)
    Forge.pause = True
    job = api('import-jobs', request, admin, 202)
    path = 'import-jobs/' + job['id']
    wait(path, admin, lambda j: '限流' in (j['cursor'] or ''))
    storage(directory, admin, 4294967295)
    result = wait(path, admin, lambda j: j['state'] == 'failed')
    assert [row['item']['error'] for row in result['items']] == ['import_storage_full'] * 2
    assert not (directory / 'imports' / job['id']).exists()
    Forge.pause = False
    storage(directory, admin, 32, batch=1)
    # *.bin is tracked by LFS in this fixture. Count actual Git objects on
    # hosts with and without a globally installed LFS filter.
    (Forge.src / 'large.dat').write_bytes(secrets.token_bytes(600 * 1024))
    git(Forge.src, 'add', 'large.dat')
    git(Forge.src, 'commit', '-m', 'under-reported size')
    assert int(git(Forge.src, 'cat-file', '-s', 'HEAD:large.dat')) == 600 * 1024
    Forge.pause_team = True
    job = api('import-jobs', request, admin, 202)
    path = 'import-jobs/' + job['id']
    partial = wait(path, admin, lambda j: '限流' in (j['cursor'] or ''))
    assert partial['items'][0]['summary']['bytes'] > 512 * 1024
    Forge.pause_team = False
    Forge.restart()
    result = wait(path, admin, lambda j: j['state'] not in ('running', 'queued'))
    assert (result['job']['imported'], result['job']['failed']) == (1, 1)
    failure = result['items'][1]['item']['error']
    assert failure == 'import_size_limit', failure
    assert not (directory / 'imports' / job['id']).exists()
    for index, entry in enumerate(selected):
        target = directory / 'repos' / entry['owner'] / (entry['name'] + '.git')
        assert target.exists() == (index == 0)
    print('Data reserve: HTTP 507, restart refusal, actual batch bytes after restart and private staging cleanup OK')


def check_install(directory, admin, plan):
    def unresolved():
        with urlopen(api.__globals__['base'] + '/metrics', timeout=5) as response:
            return int(next(line.split()[1] for line in response.read().decode().splitlines()
                            if line.startswith('jewel_import_installs_unresolved ')))

    # A deferred foreign key makes SQLite fail at COMMIT, after the real
    # rename. A subsequent submission must find the destination available.
    database = directory / 'jewel.db'
    selection = dict(plan['repositories'][0], name='commit-failure')
    request = dict(plan, repositories=[selection], history=False)
    preview = api('import-jobs/preview', request, admin)
    with sqlite3.connect(database) as db:
        db.executescript('''
        CREATE TABLE fail_commit (id TEXT REFERENCES repositories(id) DEFERRABLE INITIALLY DEFERRED);
        CREATE TRIGGER inject_failure AFTER INSERT ON repositories WHEN NEW.name='commit-failure'
        BEGIN INSERT INTO fail_commit VALUES('missing'); END;
        ''')
    db.close()
    job = api('import-jobs', dict(request, confirmation=preview['confirmation']), admin, 202)
    report = wait('import-jobs/' + job['id'], admin, lambda j: j['state'] not in ('queued', 'running'))
    assert report['job']['failed'] == 1 and report['items'][0]['summary'] is None
    assert not (directory / 'imports' / job['id']).exists()
    assert api('import-jobs/preview', request, admin) == preview
    with sqlite3.connect(database) as db:
        db.executescript('DROP TRIGGER inject_failure; DROP TABLE fail_commit;')
        assert db.execute('SELECT count(*) FROM import_installs').fetchone()[0] == 0
        success = db.execute("SELECT id,job_id,target_name FROM import_items WHERE state='succeeded' AND target_owner='admin' LIMIT 1").fetchone()
    db.close()
    # Recreate both sides of the crash window in the isolated fixture. A
    # copied marker with the right contents is not a private hard-link proof.
    failed = report['items'][0]['item']
    target = directory / 'repos' / 'admin' / 'commit-failure.git'
    target.mkdir()
    git(target, 'init', '--bare')
    published = directory / 'repos' / 'admin' / (success[2] + '.git')
    head = git(published, 'rev-parse', 'HEAD')
    marker = 'jewel-import-id'
    witness = directory / 'imports' / failed['job_id'] / failed['id'] / marker
    witness.parent.mkdir(parents=True)
    nonce = secrets.token_hex(32)
    witness.write_text(nonce)
    (target / marker).write_text(nonce)
    committed = secrets.token_hex(32)
    (published / marker).write_text(committed)
    with sqlite3.connect(database) as db:
        db.executemany('INSERT INTO import_installs(item_id,nonce,prepared) VALUES(?,?,1)',
                       [(failed['id'], nonce), (success[0], committed)])
    db.close()
    Forge.restart()
    assert git(published, 'rev-parse', 'HEAD') == head and not (published / marker).exists()
    assert unresolved() == 1
    assert (target / marker).read_text() == nonce and witness.exists()
    api('repositories/admin/commit-failure/branches', token=admin, status=404)
    url = api.__globals__['base'] + '/git/admin/commit-failure.git/info/refs?service=git-upload-pack'
    try:
        with urlopen(Request(url, headers={'Authorization': 'Bearer ' + oauth['STATIC']}), timeout=5):
            raise AssertionError('unpublished repository visible')
    except HTTPError as exc:
        assert exc.code == 404
    with sqlite3.connect(database) as db:
        assert db.execute('SELECT item_id FROM import_installs').fetchall() == [(failed['id'],)]
    db.close()
    (target / marker).unlink()
    os.link(witness, target / marker)
    Forge.restart()
    assert not target.exists() and not witness.parent.parent.exists()
    assert unresolved() == 0
    assert git(published, 'rev-parse', 'HEAD') == head
    print('Import install: deferred COMMIT failure, copied marker isolation, proven rollback and committed recovery OK')


def check_grants(directory, admin, plan):
    database = directory / 'jewel.db'
    member = api('admin/members', dict(username='importer'), admin, 201)
    token = api('auth/login', dict(username='importer', password=member['initial_password']))['token']
    api('auth/change-password', dict(username='importer', password=secrets.token_hex(16)), token)
    actor = member['user']['id']
    with sqlite3.connect(database) as db:
        db.execute("INSERT INTO organizations(id,name,slug) VALUES('legacy','Legacy','importer')")
        org, = db.execute("SELECT id FROM organizations WHERE slug='team'").fetchone()
    members = f'admin/organizations/{org}/members'
    revision = api(members, token=admin)['revision']
    assigned = api(members, dict(user_id=actor, role='owner', expected_revision=revision), admin)
    assert api('import-jobs/discover', plan['access'], token)['owners'] == ['team']
    with db:
        db.execute("DELETE FROM organizations WHERE id='legacy'")
    assert set(api('import-jobs/discover', plan['access'], token)['owners']) == {'team', 'importer'}
    db.close()
    dest = directory / 'repos' / 'team' / 'grant.git'
    selection = dict(plan['repositories'][1], name='grant', allow_readonly=True)
    request = dict(plan, history=False, repositories=[selection])
    writable = api('import-jobs/preview', request, token)
    assert not writable['items'][0]['allow_readonly']

    def start(preview, history=False):
        job = api('import-jobs', dict(request, history=history, confirmation=preview['confirmation']), token, 202)
        return 'import-jobs/' + job['id']

    def refused(path, error):
        report = wait(path, token, lambda j: j['state'] not in ('queued', 'running'))
        assert report['job']['failed'] == 1 and report['items'][0]['item']['error'] == error
        assert not dest.exists() and not (directory / 'imports' / report['job']['id']).exists()
        assert Forge.on_fetch is None

    changed = '清单已变化，请重新预览并确认'
    readonly = '只读仓库需确认复制权限，且实例策略必须允许'
    Forge.on_fetch = lambda: setattr(Forge, 'account', OTHER)
    refused(start(writable), changed)
    Forge.account = WRITER
    Forge.on_fetch = lambda: setattr(Forge, 'writable', False)
    refused(start(writable), readonly)
    api('import-jobs', dict(request, confirmation=writable['confirmation']), token, 409)
    api('import-jobs/preview', dict(request, repositories=[dict(selection, allow_readonly=False)]), token, 400)
    read = api('import-jobs/preview', dict(request, history=True), token)
    assert read['items'][0]['allow_readonly']
    for mode in ('cancel', 'expired', 'legacy', 'policy', 'confirmed'):
        Forge.pause = True
        path = start(read, history=True)
        paused = wait(path, token, lambda j: '限流' in (j['cursor'] or ''))
        stage = directory / 'imports' / paused['job']['id']
        assert stage.is_dir()
        if mode == 'cancel':
            # The import owns this name even before it renames the bare repository.
            api('repositories', dict(owner='team', name='Grant'), admin, 400)
            assert not dest.exists() and not dest.with_name('Grant.git').exists()
            api(path + '/cancel', {}, token, 204)
            Forge.restart()
            assert api(path, token=token)['job']['state'] == 'cancelled'
            assert not dest.exists() and not stage.exists()
            continue
        if mode == 'expired':
            with sqlite3.connect(database) as db:
                db.execute('UPDATE import_queue SET deadline=0 WHERE job_id=?', (paused['job']['id'],))
            db.close()
            Forge.restart()
            refused(path, '任务超时或授权不可用')
            continue
        if mode == 'legacy':
            with sqlite3.connect(database) as db:
                db.execute("UPDATE import_results SET plan=json_remove(plan,'$.allow_readonly') WHERE item_id=?",
                           (paused['items'][0]['item']['id'],))
            db.close()
        policy = 'false' if mode == 'policy' else 'true'
        (directory / 'fixture.toml').write_text(f'[data]\nreserve_mib=32\n[import]\nreadonly={policy}\n')
        Forge.restart()
        Forge.pause = False
        if mode != 'confirmed':
            refused(path, readonly)
            storage(directory, admin, 32)
    assert wait(path, token, lambda j: j['state'] == 'succeeded')['job']['imported'] == 1
    assert git(dest, 'rev-parse', 'HEAD') == git(Forge.src, 'rev-parse', 'HEAD')
    Forge.writable = True
    selection['name'] = 'revoked'
    dest = dest.with_name('revoked.git')
    writable = api('import-jobs/preview', request, token)
    # Revoke after the provider checks, immediately before publish_import's
    # writer transaction. A pre-fetch permission check cannot catch this.
    with sqlite3.connect(database) as db:
        db.executescript('''CREATE TRIGGER revoke_import AFTER UPDATE OF prepared ON import_installs
            WHEN NEW.prepared=1 BEGIN UPDATE organization_memberships SET role='reporter'
            WHERE user_id=(SELECT id FROM users WHERE username='importer'); END;''')
    db.close()
    refused(start(writable), 'server_access_denied')
    api('import-jobs/preview', request, token, 400)
    api(members, dict(user_id=actor, role='developer', expected_revision=assigned['revision']), admin, 409)
    with sqlite3.connect(database) as db:
        db.execute('DROP TRIGGER revoke_import')
        assert db.execute('SELECT role FROM organization_memberships WHERE user_id=?', (actor,)).fetchone() == ('reporter',)
    db.close()
    print('Import grants: account switch, downgrade, cancel, expiry, old plan, policy, confirmed restart and last-moment revocation OK')


def check_upgrade(directory, admin):
    grants = 'import-authorizations'
    def authorize(provider, history, account=31, status=200):
        start = api('oauth/start', dict(provider=provider, intent='import', history=history), admin)
        pending = dict(browser=start['browser'], **oauth['authorize'](start['url'], account=account, history=history))
        result = api('oauth/finish', pending, admin, status)
        if status == 200:
            assert result['token'] is None and result['authorization']['history'] is history
            return dict(provider=provider, grant=result['authorization']['id'])

    def plan(access, name, history):
        source = api('import-jobs/discover', access, admin)['items'][0]['source']
        selection = dict(source=source, owner='admin', name=name)
        return dict(access=access, repositories=[selection], history=history, collision='fail')

    def queue(body):
        body['confirmation'] = api('import-jobs/preview', body, admin)['confirmation']
        job = api('import-jobs', body, admin, 202)
        api('import-jobs', body, admin, 403)
        assert not api(grants, token=admin)['items']
        return 'import-jobs/'+job['id']

    authorize('github', True, account=99, status=403)
    for scope in (None, '', 'repo', 'repo,read:org,admin:org', 'repo,repo'):
        Forge.override_scope = scope
        authorize('github', False, status=502)
    Forge.override_scope = False
    for seconds in (0, -1):
        Forge.expires_in = seconds
        authorize('gitee', False, status=502)
    Forge.expires_in = 3600
    assert not api(grants, token=admin)['items']
    stale = authorize('github', True)
    assert Forge.doctor().returncode == 0
    with sqlite3.connect(directory/'jewel.db') as db:
        db.execute('UPDATE import_grants SET history=0')
    db.close()
    diagnosis = Forge.doctor()
    assert diagnosis.returncode and b'master key (JEWEL_MASTER_KEY): failed' in diagnosis.stdout
    assert oauth['ACCESS'].encode() not in diagnosis.stdout + diagnosis.stderr
    access = authorize('github', False)
    api('import-jobs/discover', stale, admin, 403)
    api('import-jobs/discover', dict(access, pat=PAT), admin, 422)
    api('import-jobs/discover', dict(access, provider='gitee'), admin, 403)
    body = plan(access, 'upgrade-github', False)
    api('import-jobs/preview', dict(body, history=True), admin, 403)
    path = queue(body)
    result = wait(path, admin, lambda j: j['state'] == 'succeeded')
    assert result['items'][0]['summary']['history'] is False
    short = authorize('gitee', False)
    provider = oauth['Provider']
    before = provider.refreshed
    Forge.expire_catalog = True
    provider.on_refresh = lambda: api('import-jobs/discover', short, admin, 409)
    api('import-jobs/preview', plan(short, 'upgrade-gitee', True), admin, 403)
    assert provider.refreshed == before + 1 and provider.on_refresh is None
    Forge.expire_catalog = True
    provider.on_refresh = lambda: api(grants+'/'+short['grant']+'/revoke', token=admin, status=204, method='POST')
    api('import-jobs/discover', short, admin, 403)
    assert not api(grants, token=admin)['items'] and provider.refreshed == before + 2
    short = authorize('gitee', False)
    with sqlite3.connect(directory/'jewel.db') as db:
        db.execute('UPDATE import_grants SET expires=0')
    db.close()
    api('import-jobs/discover', short, admin, 403)
    for mode in ('rotate', 'wrong', 'revoke'):
        body = plan(authorize('gitee', True), 'upgrade-'+mode, True)
        before = oauth['Provider'].refreshed
        Forge.pause, Forge.expire_pulls = mode != 'wrong', mode != 'revoke'
        Forge.retry_after = 90 if mode == 'revoke' else 1
        Forge.refresh_account = 99 if mode == 'wrong' else None
        path = queue(body)
        if Forge.pause:
            wait(path, admin, lambda j: '限流' in (j['cursor'] or ''))
            assert Forge.doctor().returncode == 0
            if mode == 'revoke':
                oauth['configure']('gitee', admin)
            else:
                assert oauth['Provider'].refreshed == before + 1
                Forge.expire_pulls = True
                Forge.pause = False
                Forge.restart()
        report = wait(path, admin, lambda j: j['state'] not in ('queued', 'running'))
        assert (report['job']['state'], oauth['Provider'].refreshed-before) == {
            'rotate': ('succeeded', 2), 'wrong': ('failed', 1), 'revoke': ('failed', 0)}[mode]
        assert (directory/'repos/admin'/('upgrade-'+mode+'.git')).exists() == (mode == 'rotate')
        with sqlite3.connect(directory/'jewel.db') as db:
            assert not db.execute('SELECT 1 FROM import_grants').fetchall()
        db.close()
    # Retry the interrupted migration with a new one-shot grant. The failed
    # job's credential was removed by rotation. Its account ID remains pinned.
    Forge.pause, Forge.expire_pulls, Forge.retry_after = False, False, 1
    row, = report['items']
    assert row['retry'] == dict(remote_id='11', history=True, job_id=None)
    retry = dict(body, retry_item=row['item']['id'], access=authorize('gitee', False))
    retry.pop('confirmation')
    api('import-jobs/preview', retry, admin, 403)
    retry['access'] = authorize('gitee', True)
    ordinary = {k: v for k, v in retry.items() if k != 'retry_item'}
    plain = api('import-jobs/preview', ordinary, admin)['confirmation']
    api('import-jobs', dict(retry, confirmation=plain), admin, 409)
    fresh = api('import-jobs/preview', retry, admin)['confirmation']
    assert fresh != plain
    api('import-jobs', dict(ordinary, confirmation=fresh), admin, 409)
    child = queue(retry)
    completed = wait(child, admin, lambda j: j['state'] not in ('queued', 'running'))
    assert completed['job']['imported'] == 1 and completed['items'][0]['summary']['history']
    old = api(path, token=admin)
    assert old['job'] == report['job'] and old['items'][0]['retry']['job_id'] == completed['job']['id']
    with sqlite3.connect(directory/'jewel.db') as db:
        assert not db.execute('SELECT 1 FROM import_grants').fetchall()
    db.close()
    print('OAuth imports: account, one-shot claim, Gitee refresh, rotation, failed-item retry and cleanup OK')


def exercise(directory, admin):
    storage(directory, admin, 32)
    Forge.src = fixture(directory)
    api('organizations', dict(name='Team', slug='team'), admin, 201)
    api('import-jobs', token=oauth['STATIC'], status=403)
    reports = []
    for provider in ('github', 'gitee'):
        oauth['configure'](provider, admin)
        access = dict(provider=provider, pat=PAT)
        catalog = api('import-jobs/discover', access, admin)
        assert [r['permission'] for r in catalog['items']] == ['owner', 'write']
        assert 'SAML' in str(catalog['diagnostics']) and 'PAT' in str(catalog['diagnostics'])
        selections = [dict(source=r['source'], owner='admin' if i == 0 else 'team', name=r['name'] + '-' + provider)
                      for i, r in enumerate(catalog['items'])]
        plan = dict(access=access, repositories=selections, history=True, collision='skip')
        for bad in [dict(owner='stranger'), dict(name='../x'), dict(source='https://invalid.example/x/y')]:
            api('import-jobs/preview', dict(plan, repositories=[dict(selections[0], **bad)]), admin, 400)
        preview = api('import-jobs/preview', plan, admin)
        api('import-jobs', plan, admin, 409)
        Forge.pause = provider == 'github'
        job = api('import-jobs', dict(plan, confirmation=preview['confirmation']), admin, 202)
        path = 'import-jobs/' + job['id']
        reports.append(path)
        if Forge.pause:
            wait(path, admin, lambda j: '限流' in (j['cursor'] or ''))
            Forge.pause = False
            Forge.restart()
        result = wait(path, admin, lambda j: j['state'] not in ('running', 'queued'))
        assert result['job']['imported'] == 2 and 'Secrets' in str(result['excluded']), result
        for row in result['items']:
            item, summary = row['item'], row['summary']
            assert summary['lfs'] and summary['commits'] == 4 and summary['refs'] == 3
            assert summary['unclaimed'] == ['visitor', 'writer']
            folder = directory / 'repos' / item['target_owner'] / (item['target_name'] + '.git')
            for args in [('for-each-ref', '--format=%(objectname) %(refname)', 'refs/heads', 'refs/tags'),
                         ('symbolic-ref', 'HEAD'), ('log', '--format=fuller', '--branches', '--tags'),
                         ('cat-file', 'commit', 'v1^{commit}'), ('cat-file', 'tag', 'v1')]:
                assert git(folder, *args) == git(Forge.src, *args)
            assert b'gpgsig ' in git(folder, 'cat-file', 'commit', 'v1^{commit}')
            assert git(folder, 'rev-parse', 'refs/jewel/import/pr/8/head') == git(Forge.src, 'rev-parse', 'dev')
            assert not git(folder, 'for-each-ref', 'refs/pull')
            git(folder, 'fsck', '--connectivity-only')
            assert b'remote ' not in (folder / 'config').read_bytes()
        oauth['api']('oauth/finish', oauth['begin'](provider, admin), admin)
        session = api('oauth/finish', oauth['begin'](provider))['token']
        summary = api(path, token=session)['items'][0]['summary']
        assert summary['unclaimed'] == ['visitor']
        if provider == 'github':
            users = {c['email']: c['user'] for c in summary['contributors']}
            assert users == {'writer@example.org': 'admin', '31+writer@users.noreply.github.com': 'admin', 'unverified@example.org': None}, users
        issues = api(f'repositories/admin/one-{provider}/issues', token=admin)['items']
        assert len(issues) == 1 and issues[0]['local_author'] == 'admin' and issues[0]['created_at'] == WHEN
        assert issues[0]['original_number'] == ('4' if provider == 'github' else 'IA4')
        comments = api('issues/' + issues[0]['id'] + '/comments', token=admin)['items']
        assert len(comments) == 1 and comments[0]['original_login'] == 'visitor' and not comments[0]['local_author']
        api(f'repositories/admin/one-{provider}/issues', dict(title='x', author='another'), admin, 422)
        pulls = [p for p in api('pull-requests', token=admin)['items'] if p['source_provider'] == provider]
        assert sorted((p['original_number'], p['state']) for p in pulls) == [('8', 'merged')]*2 + [('9', 'open')]*2
        issue = issues[0]
        item = 'issues/' + issue['id']
        api(item, dict(title='Rewrite', body='', state='open', expected_revision=0), admin, 403, method='PATCH')
        for same, status in [(False, 409), (True, 200)]:
            target = next(p['id'] for p in pulls if (p['repository_id'] == issue['repository_id']) == same)
            api(item+'/links', dict(expected_revision=0, target={'pull_request': target}, linked=True), admin, status)
        local = api(item+'/comments', dict(body='Local discussion'), admin, 201)
        assert local['author'] == 'admin' and local['source_provider'] is None
        current = api(item, token=admin)
        assert current['edit_revision'] == 1 and current['pull_request_ids'] == [target] and current['comment_count'] == 2
        assert all(current[k] == issue[k] for k in ('title', 'body', 'original_number', 'original_login', 'local_author', 'source_url'))
        assert comments[0] in api(item+'/comments', token=admin)['items']
        assert api('notifications', token=admin)['total'] == 0
        for pull in pulls:
            pr = 'pull-requests/' + pull['id']
            assert api(pr, token=admin) == pull and pull['edit_revision'] == 0
            assert api(pr + '/reviews', token=admin) == dict(items=[])
            assert api(pr + '/merge-pool', token=admin) == dict(pr_id=pull['id'], run_id=None, candidate=None)
            history = api(pr + '/history', token=admin)
            assert history['pr_id'] == pull['id'] and history == api(pr + '/history', token=oauth['STATIC'])
            assert len({n['id'] for n in history['items']}) == len(history['items'])
            assert all(n['pull_request_id'] == pull['id'] and n['source_provider'] == provider and
                       n['original_number'] == pull['original_number'] for n in history['items'])
            api(pr, dict(action='close', expected_revision=0), admin, 409, method='PATCH')
            check = pr + '/checks'
            api(check, token=admin, status=409)
            api(check, dict(path='.github/workflows/ci.yml', source_oid='1'*40, target_oid='2'*40), admin, 409)
        pr = 'pull-requests/' + next(p['id'] for p in pulls if p['original_number'] == '8')
        assert len(api(pr + '/history', token=admin)['items']) == (3 if provider == 'github' else 1)
        api(pr + '/merge', {}, admin, 409)
        preview = api('import-jobs/preview', plan, admin)
        assert all(p['skip'] for p in preview['items'])
        job = api('import-jobs', dict(plan, confirmation=preview['confirmation']), admin, 202)
        wait('import-jobs/' + job['id'], admin, lambda j: j['skipped'] == 2)
        print(provider, 'personal + org, real Git refs, signatures, PR/Issue history, rate limits, attribution and idempotence OK')
    assert Forge.attempts[('api.github.com', '/repos/writer/one/issues')] == 1
    check_install(directory, admin, plan)
    check_grants(directory, admin, plan)
    check_limits(directory, admin, plan)
    with sqlite3.connect(directory / 'jewel.db') as db:
        for table in ['import_queue', 'import_pages', 'import_installs', 'tasks', 'runs', 'jobs', 'reviews', 'deployments',
                      'notification_items', 'check_subscriptions', 'pending_checks', 'workflow_checks',
                      'merge_check_subscriptions', 'merge_check_jobs', 'workflow_dispatches', 'dispatched_jobs',
                      'workflow_schedules', 'push_grants', 'pending_pushes', 'webhook_deliveries']:
            assert db.execute('SELECT COUNT(*) FROM ' + table).fetchone()[0] == 0, table
        assert db.execute("SELECT COUNT(*) FROM repositories WHERE visibility='private'").fetchone()[0] == 6
    db.close()
    check_upgrade(directory, admin)
    for file in directory.rglob('*'):
        # Windows locks the contents of the empty service coordination file.
        if file == directory / '.jewel.lock':
            assert file.stat().st_size == 0
        elif file.is_file():
            data = file.read_bytes()
            assert PAT.encode() not in data and oauth['ACCESS'].encode() not in data, file.name
    print('Crash recovery, page resume, private publication, no side effects or plaintext import credentials OK')


if __name__ == '__main__':
    with oauth['instance'](Forge) as (directory, admin, _):
        exercise(directory, admin)
