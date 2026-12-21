# SPDX-License-Identifier: GPL-3.0-or-later
"""Site-wide Git import quota, using a disposable Jewel, loopback TLS and real upload-pack."""
import base64
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
import json
from pathlib import Path
import runpy
import secrets
import sqlite3
import threading
import time
from urllib.error import HTTPError
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener, install_opener, urlopen

imports = runpy.run_path(str(Path(__file__).with_name('test-import.py')))
oauth = imports['oauth']
git = imports['git']
BaseForge = imports['Forge']
PAT = imports['PAT']
BASIC = base64.b64encode(('oauth2:' + PAT).encode()).decode()
ACCESS = dict(provider='github', pat=PAT)
JOBS = 'import-jobs'
GRANTS = 'import-authorizations'
EXCEEDED = 'import_quota_exceeded'
UNKNOWN = 'import_quota_unknown'
KIB = 1024
LIMIT = 1024 * KIB
CONFIG = '[data]\nreserve_mib=32\n'


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


def remaining(seconds):
    left = deadline - time.monotonic()
    if left <= 0:
        raise TimeoutError('Import quota fixture reached its shutdown deadline')
    return min(seconds, left)


class Forge(BaseForge):
    sizes = {'writer/one': 640, 'team/two': 384}
    gate = None
    retry_after = 4  # Exercise the persisted wait and still see a retry within 20s.
    pause = True
    fetches = []
    limited = threading.Event()
    team_arrived = threading.Event()
    release_team = threading.Event()

    def do_GET(self):
        result = super().do_GET()
        if '/pulls?' in self.path and (self.pause or (self.pause_team and '/team/two/' in self.path)):
            self.limited.set()
        return result

    def reply(self, value, status=200):
        if isinstance(value, dict) and value.get('full_name') in self.sizes:
            value = dict(value, size=self.sizes[value['full_name']])
            # Both submitters must be inside provider validation before either
            # can enqueue. The barrier clears itself before the worker returns.
            if gate := self.gate:
                gate.wait()
        return super().reply(value, status)

    def smart(self, post):
        if post and self.headers.get('Authorization'):
            self.fetches.append(self.path)
            if self.path.startswith('/team/two.git/'):
                self.team_arrived.set()
                if not self.release_team.wait(remaining(35)):
                    return self.reply({}, 504)
        return super().smart(post)


def api(*args, **kwargs):
    remaining(15)
    value = oauth['api'](*args, **kwargs)
    assert PAT not in str(value) and BASIC not in str(value)
    return value


def quota(admin, used, reserved=0):
    actual = api('admin/storage', token=admin)['import_quota']
    assert actual == dict(limit_bytes=LIMIT, used_bytes=used, reserved_bytes=reserved), actual
    assert all(n is None or type(n) is int for n in actual.values())


def selection(owner, name, source='writer/one'):
    return dict(source='https://github.com/' + source, owner=owner, name=name)


def confirm(token, repositories, estimate, *, history=False, access=ACCESS, collision='fail', **options):
    plan = dict(access=access, repositories=repositories, history=history, collision=collision, **options)
    preview = api(JOBS + '/preview', plan, token)
    assert preview['size_kib'] == estimate and preview['visibility'] == 'private'
    return dict(plan, confirmation=preview['confirmation'])


def submit(token, body):
    ticket = api(JOBS, body, token, 202)
    assert ticket['confirmation'] == body['confirmation']
    return JOBS + '/' + ticket['id']


def refused(token, body, code):
    before = api(JOBS, token=token)
    assert api(JOBS, body, token, 507)['code'] == code
    assert api(JOBS, token=token) == before


def wait(path, token, state, *items):
    end = time.monotonic() + remaining(35)
    while time.monotonic() < end:
        report = api(path, token=token)
        job = report['job']
        states = tuple(row['item']['state'] for row in report['items'])
        if job['state'] not in ('queued', 'running') or (state == 'running' and states == items):
            assert job['state'] == state, (path, job['state'], state)
            return report['items']
        time.sleep(.1)
    raise TimeoutError((path, state))


def resume(path, token, *states):
    # The stored cursor can still describe the interrupted process. Wait for
    # a new request to reach the local forge before inspecting the reservation.
    Forge.limited.clear()
    Forge.restart()
    assert Forge.limited.wait(remaining(20)), 'history did not resume'
    return wait(path, token, 'running', *states)


def unpublished(directory, token, row):
    item = row['item']
    target = item['target_owner'] + '/' + item['target_name']
    assert item['state'] in ('cancelled', 'failed') and row['summary'] is None
    assert not (directory / 'repos' / (target + '.git')).exists()
    assert not (directory / 'imports' / item['job_id']).exists()
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        assert not db.execute('SELECT 1 FROM repositories WHERE owner=? AND name=?',
                              (item['target_owner'], item['target_name'])).fetchone()
    # A member must pass Git access checks before the repository can be looked up.
    expected = 404 if item['target_owner'] == 'admin' else 403
    api(f'repositories/{target}/branches', token=token, status=expected)


def published(directory, token, row):
    item = row['item']
    target = item['target_owner'] + '/' + item['target_name']
    assert item['state'] == 'succeeded' and item['error'] is None
    folder = directory / 'repos' / (target + '.git')
    # The item can be visible in a running job just before the worker removes
    # its private installation marker. Browsing is fenced until that point.
    end = time.monotonic() + remaining(5)
    while (folder / 'jewel-import-id').exists():
        assert time.monotonic() < end, 'installation marker retained'
        time.sleep(.05)
    assert git(folder, 'rev-parse', 'HEAD') == git(Forge.src, 'rev-parse', 'HEAD')
    assert not git(folder, 'remote')
    branches = api(f'repositories/{target}/branches', token=token)['items']
    assert {b['name'] for b in branches} == {'dev', 'trunk'}
    size = row['summary']['bytes']
    assert 290 * KIB < size < 330 * KIB, size
    return size


def contender(entry):
    # The winning account is deliberately unspecified; the shared api helper
    # requires the caller to know the exact response status in advance.
    token, body = entry
    url = oauth['api'].__globals__['base'] + '/api/v1/' + JOBS
    request = Request(url, json.dumps(body).encode(),
                      {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
    try:
        response = urlopen(request, timeout=remaining(15))
    except HTTPError as error:
        response = error
    with response:
        assert response.headers['Cache-Control'] == 'private, no-store'
        raw = response.read()
        assert not any(v.encode() in raw for v in (token, PAT, BASIC, oauth['ACCESS'], oauth['SECRET']))
        receipt = json.loads(raw)
        if response.status == 507:
            assert receipt['code'] == EXCEEDED and receipt['details'] == dict(http_status=507)
            return None
        assert response.status == 202 and receipt['confirmation'] == body['confirmation']
        return JOBS + '/' + receipt['id']


def check_race(directory, admin, member):
    entries = [(token, confirm(token, [selection(owner, 'race')], 640, history=True))
               for owner, token in [('admin', admin), ('importer', member)]]
    Forge.gate = threading.Barrier(2, action=lambda: setattr(Forge, 'gate', None), timeout=8)
    with ThreadPoolExecutor(max_workers=2) as pool:
        paths = list(pool.map(contender, entries))
    assert Forge.gate is None and paths.count(None) == 1, paths
    loser = paths.index(None)
    winner = 1 - loser
    token, path = entries[winner][0], paths[winner]
    assert api(JOBS, token=entries[loser][0])['items'] == []
    assert Forge.limited.wait(remaining(20))
    wait(path, token, 'running', 'running')
    quota(admin, 0, 640 * KIB)
    refused(*entries[loser], EXCEEDED)
    # Fill exactly the remaining space with a second job. Both queued and
    # running items must keep their estimates across process replacement.
    other = submit(admin, confirm(admin, [selection('admin', 'boundary', 'team/two')], 384, history=True))
    quota(admin, 0, LIMIT)
    resume(path, token, 'running')
    quota(admin, 0, LIMIT)
    api(other + '/cancel', {}, admin, 204)
    quota(admin, 0, 640 * KIB)
    api(path + '/cancel', {}, token, 204)
    quota(admin, 0)
    Forge.restart()
    for job, actor in [(path, token), (other, admin)]:
        row, = wait(job, actor, 'cancelled')
        unpublished(directory, actor, row)
    assert not Forge.fetches
    print('Concurrent accounts: one 202, one 507, exact-limit reservations, restart and cancellation OK')


def check_partial(directory, admin, member):
    Forge.pause, Forge.pause_team = False, True
    Forge.sizes.update({'writer/one': 16, 'team/two': 512})
    choices = [selection('importer', 'seed'), selection('importer', 'held', 'team/two')]
    path = submit(member, confirm(member, choices, 528, history=True))
    good, pending = wait(path, member, 'running', 'succeeded', 'running')
    assert pending['item']['state'] == 'running' and good['summary']['history']
    used = published(directory, member, good)
    quota(admin, used, 512 * KIB)
    assert resume(path, member, 'succeeded', 'running')[0] == good
    quota(admin, used, 512 * KIB)
    api(path + '/cancel', {}, member, 204)
    quota(admin, used)
    Forge.pause_team = False
    Forge.restart()
    kept, cancelled = wait(path, member, 'cancelled')
    assert kept == good
    unpublished(directory, member, cancelled)
    quota(admin, used)
    print('Cancelled batch retains published Git bytes across restart and releases pending estimate OK')
    return kept, used


def check_retry(directory, admin, used):
    # The first Git tree fits on its own. Publishing it would steal the second
    # item's reservation. The second must replace its own estimate with actuals.
    first = selection('admin', 'retry')
    second = selection('admin', 'sibling', 'team/two')
    Forge.sizes['writer/one'] = 384
    refused(admin, confirm(admin, [first, second], 896), EXCEEDED)
    Forge.sizes['writer/one'] = 16
    start = len(Forge.fetches)
    parent = submit(admin, confirm(admin, [first, second], 528))
    try:
        assert Forge.team_arrived.wait(remaining(25)), 'sibling did not request a pack'
        rejected, _ = wait(parent, admin, 'running', 'failed', 'running')
        assert rejected['item']['error'] == EXCEEDED
        quota(admin, used, 512 * KIB)
    finally:
        Forge.release_team.set()
    failed, good = wait(parent, admin, 'failed')
    assert sorted(Forge.fetches[start:]) == ['/team/two.git/git-upload-pack', '/writer/one.git/git-upload-pack']
    assert failed['item']['error'] == EXCEEDED and failed['retry']['job_id'] is None
    unpublished(directory, admin, failed)
    used += published(directory, admin, good)
    quota(admin, used)

    flow = api('oauth/start', dict(provider='github', intent='import', history=False), admin)
    pending = dict(browser=flow['browser'], **oauth['authorize'](flow['url'], history=False))
    grant = api('oauth/finish', pending, admin)['authorization']
    retry = dict(access=dict(provider='github', grant=grant['id']), retry_item=failed['item']['id'])
    Forge.sizes['writer/one'] = 512
    refused(admin, confirm(admin, [first], 512, **retry), EXCEEDED)
    assert api(GRANTS, token=admin)['items'] == [grant]
    assert api(parent, token=admin)['items'] == [failed, good]
    quota(admin, used)
    Forge.sizes['writer/one'] = 340
    child = submit(admin, confirm(admin, [first], 340, **retry))
    assert not api(GRANTS, token=admin)['items']
    retried, = wait(child, admin, 'succeeded')
    used += published(directory, admin, retried)
    assert api(parent, token=admin)['items'][0]['retry']['job_id'] == retried['item']['job_id']
    quota(admin, used)
    Forge.restart()
    quota(admin, used)
    assert api(parent, token=admin)['items'][1] == good
    # Both estimates now exceed the remaining space. Skipped destinations
    # contribute neither an estimate nor another copy of the published bytes.
    skipped = submit(admin, confirm(admin, [first, second], 0, collision='skip'))
    rows = wait(skipped, admin, 'succeeded')
    assert [row['item']['state'] for row in rows] == ['skipped', 'skipped']
    quota(admin, used)
    Forge.sizes['writer/one'] = 5
    before = len(Forge.fetches)
    path = submit(admin, confirm(admin, [selection('admin', 'overflow')], 5))
    overflow, = wait(path, admin, 'failed')
    assert Forge.fetches[before:] == ['/writer/one.git/git-upload-pack']
    assert overflow['item']['error'] == EXCEEDED
    unpublished(directory, admin, overflow)
    quota(admin, used)
    print('Actual bytes protect siblings and earlier batches; rejected retry preserves the one-shot grant OK')
    return used


def check_unknown(directory, admin, seed, used):
    # Corrupt only the disposable historical evidence. Also remove it between
    # successful admission and publication, after Git has generated the pack.
    item = seed['item']['id']
    Forge.sizes['writer/one'] = 5
    database = directory / 'jewel.db'
    with closing(sqlite3.connect(database)) as db:
        original, = db.execute('SELECT summary FROM import_results WHERE item_id=?', (item,)).fetchone()
    legacy = json.loads(original)
    del legacy['bytes']

    def replace(summary):
        with closing(sqlite3.connect(database)) as db, db:
            cursor = db.execute('UPDATE import_results SET summary=? WHERE item_id=?', (summary, item))
            assert cursor.rowcount == 1

    choice = [selection('admin', 'unknown')]
    try:
        for bad in (None, '{', json.dumps(dict(legacy, bytes=-1)), json.dumps(legacy)):
            replace(bad)
            quota(admin, None, None)
            refused(admin, confirm(admin, choice, 5), UNKNOWN)
        Forge.restart()
        quota(admin, None, None)
        replace(original)
        quota(admin, used)
        BaseForge.on_fetch = lambda: replace(json.dumps(legacy))
        path = submit(admin, confirm(admin, choice, 5))
        failed, = wait(path, admin, 'failed')
        assert BaseForge.on_fetch is None and failed['item']['error'] == UNKNOWN
        unpublished(directory, admin, failed)
        quota(admin, None, None)
    finally:
        BaseForge.on_fetch = None
        replace(original)
    quota(admin, used)
    print('Missing, malformed and legacy summaries: null counters, 507 and fail-closed publication OK')


def cleanup(directory):
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        for table in ('import_queue', 'import_grants', 'import_pages', 'import_installs', 'import_rate_limits'):
            assert not db.execute('SELECT 1 FROM ' + table).fetchall(), table
        assert not db.execute('PRAGMA foreign_key_check').fetchall()
    assert not list((directory / 'imports').glob('*'))
    tokens = [PAT, *(bearer.removeprefix('Bearer ') for bearer in Forge.grants)]
    markers = [s.encode() for s in tokens] + [base64.b64encode(('oauth2:' + s).encode()) for s in tokens]
    for path in directory.rglob('*'):
        if path.is_file() and path != directory / '.jewel.lock':
            data = path.read_bytes()
            assert not any(marker in data for marker in markers), path.name


def exercise(directory, admin):
    assert 'import_quota' not in api('admin/storage', token=admin)
    (directory / 'fixture.toml').write_text(CONFIG + '[import]\ntotal_mib=1\nparallelism=2\n', encoding='utf8')
    Forge.restart()
    quota(admin, 0)
    created = api('admin/members', dict(username='importer'), admin, 201)
    member = api('auth/login', dict(username='importer', password=created['initial_password']))['token']
    api('auth/change-password', dict(username='importer', password=secrets.token_hex(16)), member)
    api('admin/storage', token=member, status=403)
    oauth['configure']('github', admin)
    api('oauth/finish', oauth['begin']('github', admin), admin)
    Forge.src = imports['fixture'](directory)
    (Forge.src / 'payload.dat').write_bytes(secrets.token_bytes(300 * KIB))
    git(Forge.src, 'add', 'payload.dat')
    git(Forge.src, 'commit', '-m', 'incompressible payload outside the LFS filter')
    assert int(git(Forge.src, 'cat-file', '-s', 'HEAD:payload.dat')) == 300 * KIB
    check_race(directory, admin, member)
    seed, used = check_partial(directory, admin, member)
    check_unknown(directory, admin, seed, used)
    used = check_retry(directory, admin, used)
    assert published(directory, member, seed) == seed['summary']['bytes']
    quota(admin, used)
    cleanup(directory)


if __name__ == '__main__':
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    finish = time.monotonic() + 210
    deadline = finish - 30  # Leave time for the shared HTTP timeout and fixture shutdown.
    with oauth['instance'](Forge, config_text=CONFIG, extra_secrets=(PAT, BASIC)) as (directory, admin, _):
        exercise(directory, admin)
    assert time.monotonic() <= finish, 'Import quota fixture exceeded 210 seconds'
