# SPDX-License-Identifier: GPL-3.0-or-later
"""I4: time real history retries through the offline TLS forge and Smart HTTP."""
import base64
from contextlib import contextmanager, suppress
import json
import os
from pathlib import Path
import runpy
import secrets
import ssl
import threading
import time
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener, install_opener, urlopen
from uuid import UUID


imports = runpy.run_path(str(Path(__file__).with_name('test-import.py')))
oauth, git, PAT = imports['oauth'], imports['git'], imports['PAT']
CONFIG = '[data]\nreserve_mib=32\n[import]\nparallelism=2\n'
ONE, TWO = '/repos/writer/one', '/repos/team/two'
BODY = secrets.token_hex(24)
MARKERS = [PAT, base64.b64encode(('oauth2:' + PAT).encode()).decode(), BODY, oauth['STATIC'], oauth['ACCESS']]


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


def remaining(seconds):
    left = deadline - time.monotonic()
    if left <= 0:
        raise TimeoutError('Import rate test exceeded its time budget')
    return min(seconds, left)


def clean(data):
    assert not any(s.encode() in data for s in MARKERS), 'Credential or provider error body disclosed'


def api(*args, **kwargs):
    remaining(15)
    value = imports['api'](*args, **kwargs)
    clean(str(value).encode())
    return value


class Forge(imports['Forge']):
    batch = None

    def do_CONNECT(self):
        try:
            super().do_CONNECT()  # Only terminates TLS locally, never forwards.
        except KeyError:
            raise AssertionError('Unexpected fixture credential or field') from None

    def smart(self, post):
        # Include even anonymous ls-remote probes, before the Basic challenge.
        path = urlsplit(self.path).path
        self.batch.record(path)
        if post and self.headers.get('Authorization'):
            with self.batch.lock:
                self.batch.packs.append(path)
        return super().smart(post)

    def do_GET(self):
        batch = self.batch
        if not batch or '.git/' in self.path:
            return super().do_GET()
        path = urlsplit(self.path).path.removeprefix('/api/v5')
        attempt = batch.record(path)
        if batch.case == 'metadata' and path == ONE and attempt == 3:
            # Preview and confirmation succeeded. Throttle the worker's source
            # check, before any historical page is requested.
            self.send_response(429)
            self.send_header('Retry-After', '45')
            self.end_headers()
            return
        if not path.endswith('/pulls'):
            return super().do_GET()
        source = path.removesuffix('/pulls')
        if attempt == 1:
            # Record the second wait first, opposite to the selection order.
            if batch.case == 'parallel' and source == ONE and not batch.first.wait(remaining(8)):
                return self.reply({}, 504)
            status, seconds = batch.faults[source]
            now = time.time()
            self.send_response(status)
            if status == 429 or batch.case == 'revoke':  # 403 with only Retry-After also signals throttling.
                self.send_header('Retry-After', str(seconds))
                batch.earliest[source] = now + seconds
            else:
                reset = int(now) + (seconds or 60)
                self.send_header('X-RateLimit-Remaining', '0' if seconds else '5')
                self.send_header('X-RateLimit-Reset', str(reset))
                if seconds:
                    batch.earliest[source] = reset
            body = json.dumps(dict(message=BODY, token=PAT)).encode()
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            # A client can discard the response as soon as it sees the headers.
            with suppress(ConnectionError, ssl.SSLEOFError):
                self.wfile.write(body)
            return
        if source == ONE and batch.case in ('parallel', 'reset'):
            # Observe the expired wait on a still-running item, before Git starts.
            batch.retry.set()
            if not batch.resume.wait(remaining(8)):
                return self.reply({}, 504)
        # Suppress the shared fixture's automatic first-page 429. This script
        # owns the failures, and delegates all successful history to it.
        self.attempts.setdefault((self.headers['Host'], path), 1)
        return super().do_GET()


def limits(job, since):
    if 'rate_limits' not in job:
        return []
    values = job['rate_limits']
    assert job['state'] == 'running' and isinstance(values, list) and values
    for value in values:
        assert set(value) == {'item_id', 'retry_at'}
        assert str(UUID(value['item_id'])) == value['item_id']
        assert type(value['retry_at']) is int and value['retry_at'] > since
    return values


@contextmanager
def stream(path, token, after=0):
    base = oauth['api'].__globals__['base']
    headers = {'Authorization': 'Bearer ' + token, 'Last-Event-ID': str(after)}
    request = Request(base + '/api/v1/' + path + '/events', headers=headers)
    with urlopen(request, timeout=remaining(5)) as response:
        assert response.headers.get_content_type() == 'text/event-stream'
        assert 'private, no-store' in response.headers['Cache-Control']
        yield response


def frame(response, sequence):
    fields = {}
    while True:
        remaining(5)
        line = response.readline(65536)
        assert line and len(line) < 65536, 'Missing or oversized SSE frame'
        clean(line)
        if line.strip():
            key, value = line.decode().split(':', 1)
            fields[key] = value.strip()
        elif 'data' in fields:
            job = json.loads(fields['data'])
            assert job.pop('sequence') == sequence == int(fields['id'])
            return job


class Batch:
    def __init__(self, case, token, provider, faults, grant=None):
        self.case, self.token, self.faults = case, token, faults
        self.first, self.retry, self.resume = (threading.Event() for _ in range(3))
        self.lock = threading.Lock()
        self.calls, self.packs, self.earliest = [], [], {}
        self.selected = [dict(source=f'https://{provider}.com' + s.removeprefix('/repos'),
                              owner='admin', name=f'{case}-{i}') for i, s in enumerate(faults)]
        access = dict(provider=provider, grant=grant) if grant else dict(provider=provider, pat=PAT)
        plan = dict(access=access, repositories=self.selected, history=True, collision='fail')
        Forge.batch = self
        plan['confirmation'] = api('import-jobs/preview', plan, token)['confirmation']
        self.id = api('import-jobs', plan, token, 202)['id']
        self.path = 'import-jobs/' + self.id

    def record(self, path):
        with self.lock:
            self.calls.append((time.time(), path))
            return sum(p == path for _, p in self.calls)

    def report(self):
        since = time.time()
        report = api(self.path, token=self.token)
        job, rows = report['job'], report['items']
        assert job['id'] == self.id and 'rate_limits' not in report
        items = [row['item'] for row in rows]
        assert [dict(source=i['source_url'], owner=i['target_owner'], name=i['target_name'])
                for i in items] == self.selected
        waits = limits(job, since)
        ids = [w['item_id'] for w in waits]
        assert ids == [i['id'] for i in items if i['state'] == 'running' and i['id'] in ids]
        for wait in waits:
            source, = [s for s, i in zip(self.faults, items, strict=True) if i['id'] == wait['item_id']]
            assert source in self.earliest, 'Wait exposed without a history rate limit'
            earliest = self.earliest[source]
            assert earliest <= wait['retry_at'] <= earliest + 2, 'Incorrect retry timestamp'
        return report

    def wait(self, states, waiting=(), timeout=12):
        until = time.monotonic() + remaining(timeout)
        expected = 'running' if 'running' in states else states[0]
        while time.monotonic() < until:
            report = self.report()
            job, rows = report['job'], report['items']
            actual = tuple(row['item']['state'] for row in rows)
            ids = [w['item_id'] for w in job.get('rate_limits', [])]
            if actual == states and job['state'] == expected and ids == [rows[i]['item']['id'] for i in waiting]:
                return report
            assert job['state'] in ('queued', 'running'), (self.case, 'unexpected terminal report')
            time.sleep(.08)
        raise TimeoutError((self.case, states, waiting))

    def snapshots(self, report):
        # Called at a barrier or after completion; the progress cursor may
        # change on restart, so compare the job fields of interest explicitly.
        since = time.time()
        listed = api('import-jobs', token=self.token)['items']
        current, = [j for j in listed if j['id'] == self.id]
        assert all('rate_limits' not in j for j in listed if j['id'] != self.id)
        with stream(self.path, self.token, 7) as events:
            snapshot = frame(events, 8)
        for job in (current, snapshot):
            assert job['id'] == self.id and job['state'] == report['job']['state']
            assert limits(job, since) == report['job'].get('rate_limits', [])

    def restart(self, partial):
        self.snapshots(partial)
        wait, = partial['job']['rate_limits']
        due = wait['retry_at']
        before = len(self.calls)
        Forge.restart()
        assert time.time() < due - 1, 'Insufficient time left to observe restart'
        recovered = self.report()
        assert recovered['job']['rate_limits'] == [wait] and recovered['items'] == partial['items']
        self.snapshots(recovered)
        with stream(self.path, self.token) as events:
            assert frame(events, 1)['rate_limits'] == [wait]
            assert self.retry.wait(remaining(max(0, due - time.time()) + 5)), 'History did not resume'
            # The sibling is already complete: even /user here belongs to the
            # delayed source. Record the entire interval, including startup.
            resumed = self.calls[before:]
            assert all(t >= due for t, _ in resumed), 'Provider contacted before retry_at'
            assert resumed[-1][0] <= due + 5, 'Late history retry'
            paths = [p for _, p in resumed]
            assert paths.index('/user') < paths.index(ONE) < paths.index(ONE + '/pulls')
            assert all(p == '/user' or p.startswith(ONE) for p in paths), 'Completed sibling rechecked'
            assert not any('.git/' in p for p in paths)
            active = self.report()
            assert active['items'][0]['item']['state'] == 'running' and 'rate_limits' not in active['job']
            self.snapshots(active)
            update = frame(events, 2)
            assert update['id'] == self.id and update['state'] == 'running' and 'rate_limits' not in update
        self.resume.set()

    def published(self, directory, result):
        self.snapshots(result)
        job = result['job']
        assert (job['imported'], job['failed'], job['skipped']) == (len(self.selected), 0, 0)
        repos = api('repositories', token=self.token)['items']
        pulls = api('pull-requests', token=self.token)['items']
        for source, row in zip(self.faults, result['items'], strict=True):
            item, summary = row['item'], row['summary']
            name = item['target_name']
            assert summary['history'] and (summary['issues'], summary['pulls'], summary['commits']) == (1, 2, 4)
            repo, = [r for r in repos if r['name'] == name and r['owner'] == 'admin']
            assert repo['id'] == item['id'] and repo['visibility'] == 'private'
            issue, = api(f'repositories/admin/{name}/issues', token=self.token)['items']
            assert issue['repository_id'] == item['id'] and issue['source_url'].startswith(item['source_url'] + '/')
            assert len(api('issues/' + issue['id'] + '/comments', token=self.token)['items']) == 1
            assert sorted(p['original_number'] for p in pulls if p['repository_id'] == item['id']) == ['8', '9']
            target = directory / 'repos/admin' / (name + '.git')
            assert git(target, 'rev-parse', 'HEAD', 'refs/jewel/import/pr/8/head') == git(Forge.src, 'rev-parse', 'HEAD', 'dev')
            assert not git(target, 'remote') and not (target / 'jewel-import-id').exists()
            git(target, 'fsck', '--connectivity-only')
            calls = [p for _, p in self.calls]
            assert self.packs.count(source.removeprefix('/repos') + '.git/git-upload-pack') == 1
            history = [p for p in calls if p.startswith(source + '/')]
            assert history.count(source + '/issues') == 1 and history.count(source + '/pulls') == 2
            assert len(history) == len(set(history)) + 1, 'Repeated cached history page'


def success(directory, admin, parallel):
    if parallel:
        batch = Batch('parallel', admin, 'github', {ONE: (429, 16), TWO: (403, 5)})
    else:
        batch = Batch('reset', admin, 'gitee', {ONE: (403, 7)})
    try:
        if parallel:
            second = batch.wait(('running', 'running'), (1,))
            batch.first.set()
            both = batch.wait(('running', 'running'), (0, 1))
            batch.snapshots(both)
            slow, fast = both['job']['rate_limits']
            assert [fast] == second['job']['rate_limits'] and slow['retry_at'] > fast['retry_at']
            partial = batch.wait(('running', 'succeeded'), (0,), timeout=16)
            assert partial['job']['rate_limits'] == [slow]
            assert (directory / 'repos/admin/parallel-1.git').is_dir()
            resumed = [t for t, p in batch.calls if p == TWO + '/pulls']
            assert len(resumed) == 2 and fast['retry_at'] <= resumed[1] < slow['retry_at']
        else:
            partial = batch.wait(('running',), (0,))
        assert not any('.git/' in p and p.startswith('/writer/one') for _, p in batch.calls)
        assert not (directory / 'repos/admin' / (batch.selected[0]['name'] + '.git')).exists()
        for path in (directory / 'server.log', *directory.glob('jewel.db*')):
            clean(path.read_bytes())
        batch.restart(partial)
    finally:
        batch.first.set()
        batch.resume.set()
    result = batch.wait(('succeeded',) * len(batch.selected), timeout=18)
    assert result['items'][1:] == partial['items'][1:]
    batch.published(directory, result)
    before = len(batch.calls)
    Forge.restart()
    assert batch.report() == result
    batch.published(directory, result)
    assert len(batch.calls) == before, 'Completed import contacted the provider again'
    print(batch.case, 'ordered waits, timed restart, cached pages and single publication OK')


def cancel(admin, password):
    member = api('admin/members', dict(username='other'), admin, 201)
    other = api('auth/login', dict(username='other', password=member['initial_password']))['token']
    api('auth/change-password', dict(username='other', password=secrets.token_hex(24)), other)
    session = api('auth/login', dict(username='admin', password=password))['token']
    MARKERS.extend((other, session))
    # A reset timestamp with quota remaining is an ordinary permission denial.
    batch = Batch('cancel', admin, 'github', {ONE: (429, 40), TWO: (403, 0)})
    paused = batch.wait(('running', 'failed'), (0,))
    batch.snapshots(paused)
    before = len(batch.calls)
    with stream(batch.path, session) as events:
        assert frame(events, 1)['rate_limits'] == paused['job']['rate_limits']
        api('auth/logout', {}, session, 204)
        assert events.read(1) == b'', 'Revoked session retained its stream'
    assert api('import-jobs', token=other)['items'] == []
    for token, status in ((other, 404), (oauth['STATIC'], 403), (session, 401)):
        if token != other:
            api('import-jobs', token=token, status=status)
        for suffix in ('', '/events', '/cancel'):
            denied = api(batch.path + suffix, {} if suffix == '/cancel' else None, token, status)
            assert 'rate_limits' not in str(denied) and paused['items'][0]['item']['id'] not in str(denied)
    with stream(batch.path, admin) as events:
        assert frame(events, 1)['rate_limits'] == paused['job']['rate_limits']
        api(batch.path + '/cancel', {}, admin, 204)
        final = frame(events, 2)
        assert final['state'] == 'cancelled' and 'rate_limits' not in final and not events.read(1)
    result = batch.wait(('cancelled', 'failed'))
    batch.snapshots(result)
    Forge.restart()
    assert batch.report() == result and len(batch.calls) == before
    assert not any('.git/' in p for _, p in batch.calls)
    print('Ordinary 403, private reports, session revocation, live cancellation and restart OK')


def revoke(admin):
    Forge.batch = None
    oauth['configure']('gitee', admin)
    link = oauth['begin']('gitee', admin)
    MARKERS.extend(link[k] for k in ('browser', 'code', 'state'))
    api('oauth/finish', link, admin)
    start = api('oauth/start', dict(provider='gitee', intent='import', history=True), admin)
    callback = dict(browser=start['browser'], **oauth['authorize'](start['url'], history=True))
    MARKERS.extend(callback[k] for k in ('browser', 'code', 'state'))
    grant = api('oauth/finish', callback, admin)['authorization']
    batch = Batch('revoke', admin, 'gitee', {ONE: (403, 40)}, grant['id'])
    batch.snapshots(batch.wait(('running',), (0,)))
    before = len(batch.calls)
    oauth['configure']('gitee', admin)  # Invalidate the transferred job grant.
    assert 'rate_limits' not in batch.report()['job']
    batch.snapshots(batch.wait(('failed',), timeout=5))
    assert len(batch.calls) == before and not any('.git/' in p for _, p in batch.calls)
    print('Revoked Gitee grant clears the wait without further source access OK')


def expire(directory, admin):
    metadata = Batch('metadata', admin, 'github', {ONE: (429, 45)})
    metadata.snapshots(metadata.wait(('failed',), timeout=7))
    assert [p for _, p in metadata.calls if p != '/user'] == [ONE] * 3
    print('Source verification 429 creates no history wait OK')

    (directory / 'fixture.toml').write_text(CONFIG + 'timeout=5\n', encoding='utf8')
    Forge.restart()
    start = time.monotonic()
    batch = Batch('expire', admin, 'github', {ONE: (429, 45)})
    result = batch.wait(('failed',), timeout=9)
    assert time.monotonic() - start < 10 and result['job']['failed'] == 1
    assert sum(p == ONE + '/pulls' for _, p in batch.calls) == 1
    batch.snapshots(result)
    assert not any('.git/' in p for _, p in batch.calls)
    assert not any(r['name'].startswith(('cancel-', 'revoke-', 'metadata-', 'expire-'))
                   for r in api('repositories', token=admin)['items'])
    print('Retry-After cannot extend the configured job deadline OK')


if __name__ == '__main__':
    if not __debug__:
        raise RuntimeError('Run with Python assertions enabled')
    deadline = time.monotonic() + 90  # Reserve time for HTTP timeout and fixture shutdown.
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    os.environ.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0')
    with oauth['instance'](Forge, config_text=CONFIG, extra_secrets=MARKERS) as (directory, admin, password):
        MARKERS.append(admin)
        Forge.src = imports['fixture'](directory)
        success(directory, admin, parallel=True)
        success(directory, admin, parallel=False)
        cancel(admin, password)
        revoke(admin)
        expire(directory, admin)
        for path in directory.rglob('*'):
            if path.is_file() and path != directory / '.jewel.lock':
                clean(path.read_bytes())
