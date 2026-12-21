# SPDX-License-Identifier: GPL-3.0-or-later
"""Run the scanned binaries with three KVM workers and an isolated deployment target."""
import base64
from contextlib import closing, contextmanager
from copy import deepcopy
import gzip
import hashlib
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import signal
import sqlite3
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import traceback

from demo_endpoint import binding
from demo_worker_enroll import check_probe


SCRIPTS = Path(__file__).resolve().parent
HOSTS = [('linux', 'worker-a'), ('secondary', 'worker-d'), ('report', 'trusted-c')]


def digest(data):
    return hashlib.sha256(data).hexdigest()


def runtime(sha, verified, root):
    # download-artifact checked the outer digest. Read only the two static
    # executables, never unpack arbitrary paths, links or metadata on the host.
    assert re.fullmatch('[a-f0-9]{40}', sha)
    image = (verified / 'image.id').read_text().strip()
    assert re.fullmatch('sha256:[a-f0-9]{64}', image)
    archive = (verified / 'image.tar.gz').read_bytes()
    limit = 192 * 1024**2
    binaries = {}
    with tarfile.open(fileobj=io.BytesIO(archive), mode='r:gz') as tar:
        files = {}
        for item in tar:
            if item.isfile():
                assert item.name not in files and item.size < limit
                files[item.name] = item

        def blob(name):
            data = tar.extractfile(files[name]).read()
            assert name == 'blobs/sha256/' + digest(data)
            return data

        entry, = json.load(tar.extractfile(files['manifest.json']))
        assert entry['RepoTags'] == ['jewel:verified-' + sha] and entry['Config'] == 'blobs/sha256/' + image[7:]
        config = json.loads(blob(entry['Config']))
        assert config['os'] == 'linux' and config['architecture'] == 'amd64'
        for name, expected in zip(entry['Layers'], config['rootfs']['diff_ids'], strict=True):
            raw = blob(name)
            if raw.startswith(b'\x1f\x8b'):
                with gzip.GzipFile(fileobj=io.BytesIO(raw)) as packed:
                    raw = packed.read(limit)
            assert len(raw) < limit and 'sha256:' + digest(raw) == expected
            with tarfile.open(fileobj=io.BytesIO(raw), mode='r:') as layer:
                for member in layer:
                    path = member.name.removeprefix('./')
                    if path in ('usr/local/bin/jewel', 'usr/local/bin/jewel-node'):
                        assert member.isfile() and path not in binaries
                        data = layer.extractfile(member).read()
                        assert data.startswith(b'\x7fELF\x02\x01') and data[18:20] == b'\x3e\x00'
                        binaries[path] = data
    assert len(binaries) == 2
    for path, data in binaries.items():
        dest = root / Path(path).name
        with dest.open('xb') as out:
            out.write(data)
        dest.chmod(0o700)
    print(f'Worker runtime: {sha} {image} {digest(archive)}')
    return digest(binaries['usr/local/bin/jewel-node'])


class Provider(runpy.run_path(str(SCRIPTS / 'demo-model.py'))['Provider']):
    def log_message(self, *args):
        pass


class Fixture(ThreadingHTTPServer):
    def handle_error(self, *args):
        print('Worker model: unexpected fixture request', file=sys.stderr)


def session_client(port, login, canaries):
    from demo_worker_release import receipt_json

    session = None

    def api(path, body=None, status=200, *, method=None):
        headers = {'Content-Type': 'application/json'}
        if path.endswith('/prepare-worker') and status == 202:
            headers['X-Jewel-Node-Receipt'] = '1'
        if session:
            headers['Authorization'] = 'Bearer ' + session
        timeout = 360 if 'X-Jewel-Node-Receipt' in headers else 60
        with closing(HTTPConnection('127.0.0.1', port, timeout=timeout)) as conn:
            conn.request(method or ('GET' if body is None else 'POST'), '/api/v1/' + path,
                         None if body is None else json.dumps(body).encode(), headers)
            with conn.getresponse() as response:
                if response.status != status:
                    print(f'Worker API: HTTP {response.status} expected {status}', file=sys.stderr)
                    raise AssertionError
                raw = response.read()
                if 'X-Jewel-Node-Receipt' in headers:
                    assert response.getheader('Cache-Control') == 'private, no-store, no-transform'
                    assert response.getheader('X-Accel-Buffering') == 'no'
                assert not any(value in raw for value in canaries)
                if path.endswith(('/artifacts', '/follow-up', '/release', '/release/preview')):
                    assert response.getheader('Cache-Control') == 'private, no-store'
                return receipt_json(raw) if raw else None

    session = api('auth/login', login)['token']
    password = secrets.token_hex(24)
    canaries.extend([session.encode(), password.encode()])
    try:
        api('auth/change-password', dict(username=login['username'], password=password))
    except BaseException:
        api('auth/logout', {}, 204)
        raise
    return api, password


@contextmanager
def controller(root, binary, canaries):
    data = root / 'data'
    data.mkdir(mode=0o700)
    port = int(binding().split(':')[1])
    master = secrets.token_bytes(32)
    canaries.extend([master, base64.b64encode(master)])
    # QEMU user networking maps 10.0.2.2 to this host's loopback. The agent
    # uses its own SSH tunnel; only the pinned job checkout needs this URL.
    allowed = ('PATH', 'HOME', 'TMPDIR', 'SYSTEMROOT', 'TEMP', 'TMP', 'RUNNER_TRACKING_ID')
    env = {k: v for k, v in os.environ.items() if k in allowed}
    env.update(JEWEL_DATA_DIR=str(data), JEWEL_MASTER_KEY=base64.b64encode(master).decode(),
               JEWEL_HTTP_HOST='127.0.0.1', JEWEL_HTTP_PORT=str(port), JEWEL_PROBES_INTERVAL_SECONDS='0',
               JEWEL_PUBLIC_BASE_URL=f'http://10.0.2.2:{port}', GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0')
    log = root / 'server.log'
    with log.open('xb') as output:
        proc = subprocess.Popen([binary, 'serve'], cwd=data, env=env, stdin=subprocess.DEVNULL,
                                stdout=output, stderr=output)
        try:
            deadline = time.monotonic() + 25
            while proc.poll() is None and time.monotonic() < deadline:
                try:
                    with closing(HTTPConnection('127.0.0.1', port, timeout=2)) as conn:
                        conn.request('GET', '/readyz')
                        with conn.getresponse() as response:
                            if response.status == 200:
                                break
                except (ConnectionRefusedError, TimeoutError):
                    pass
                time.sleep(.1)
            else:
                raise RuntimeError('controller startup')
            login = dict(line.split('=', 1) for line in (data / 'bootstrap-admin.txt').read_text().splitlines())
            api, password = session_client(port, login, canaries)
            yield api, port, password
            assert proc.poll() is None
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=3)
            assert (data / 'jewel.db').is_file() or sys.exc_info()[0] is not None
            for file in (log, *data.glob('jewel.db*')):
                raw = file.read_bytes()
                assert not any(value in raw for value in canaries)


@contextmanager
def repository(api, port, root, canaries):
    api('organizations', dict(name='Acme', slug='acme'), 201)
    repo = api('repositories', dict(owner='acme', name='e2e-api', visibility='private', default_branch='main'), 201)
    grant = api('git-tokens', dict(title='worker-fixture', repository_id=repo['repository']['id'],
                                   writable=True, days=1), 201)
    canaries.append(grant['token'].encode())
    env = dict(os.environ, GIT_CONFIG_NOSYSTEM='1', GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='2',
               GIT_CONFIG_KEY_0='http.extraHeader', GIT_CONFIG_VALUE_0='Authorization: Bearer ' + grant['token'],
               GIT_CONFIG_KEY_1='http.followRedirects', GIT_CONFIG_VALUE_1='false')

    def git(*args):
        return subprocess.run(['git', *args], cwd=root, env=env, stdin=subprocess.DEVNULL, capture_output=True,
                              check=True, timeout=30, encoding='utf8').stdout.strip()

    try:
        root.mkdir(mode=0o700)
        git('init', '-q', '-b', 'main')
        git('config', 'user.name', 'Worker fixture')
        git('config', 'user.email', 'demo@localhost')
        git('remote', 'add', 'origin', f'http://127.0.0.1:{port}/git/acme/e2e-api.git')
        yield git
    finally:
        api('git-tokens/' + grant['item']['id'] + '/revoke', {}, 204)


def check_target(receipt, expected):
    server, node, link = receipt['server'], receipt['node'], receipt['link']
    assert all(server[key] == value for key, value in expected.items())
    assert server['status'] == 'ready' and server['probed_at']
    assert server['last_probe'] == dict(node=node, link=link)
    assert node['version'] and node['os'] == 'linux' and node['arch'] == 'x86_64'
    assert node['git_build'] == 1 and node['docker'] is False and 'workspace_cleanup' not in node
    return link is not None and link['rtt_us'] > 0 and link['bytes_per_second'] > 0


def enroll(api, guests, node_digest):
    assert len({g.pin for g in guests}) == len({g.boot_id for g in guests}) == len({g.key for g in guests}) == 4
    assert [g.host for g in guests] == ['127.0.0.2', '127.0.0.3', '127.0.0.4', '127.0.0.5']
    keys, runners = set(), {}
    for (label, name), guest in zip([*HOSTS, ('deploy', 'deploy-b')], guests, strict=True):
        address = dict(host=guest.host, port=guest.port, name=name)
        assert re.fullmatch('SHA256:[a-zA-Z0-9+/]{43}', guest.pin)
        assert api('servers/identity', address) == dict(fingerprint=guest.pin)
        trusted = label == 'report'
        role = 'deploy' if label == 'deploy' else 'trusted' if trusted else 'worker'
        config = dict(**address, user='root' if trusted else 'jewel', role=role, region='west', capacity=1,
                      labels=['linux' if trusted else label], host_key_confirmed=True, host_key_fingerprint=guest.pin)
        row = api('servers', dict(config, login=dict(method='private_key', private_key=guest.key)), 201)
        assert row['status'] == 'pending' and not row.get('last_probe')
        runners[label] = row['id']
        prefix = 'servers/' + row['id']
        key = api(prefix + '/key-rotation', dict(action='check'))
        assert key['phase'] == 'ready' and key['next'] is None and key['previous'].startswith('SHA256:')
        keys.add(key['previous'])
        expected = dict(config, id=row['id'], labels=json.dumps(config['labels']))
        receipt = api(prefix + '/install-node', dict(confirm=True))
        if trusted:
            node = receipt['node']
            assert receipt['server']['user'] == 'root' and receipt['server']['status'] == 'ready'
            assert node['job_sandbox'] == node['job_env_pipe'] == node['agent_sandbox'] == 0
            assert node['worker_checks']['root'] is True and node['worker_checks']['bwrap'] is False
            assert node['worker_checks']['release'] == 'debian_12' and receipt['server']['last_probe']['node'] == node
            final = api(prefix + '/prepare-worker', dict(confirm=True), 202)
            assert set(final) == {'status', 'body'} and type(final['status']) is int
            if final['status'] != 200:
                code = final['body'].get('error')
                if code in ('worker_prepare_root', 'worker_prepare_os', 'worker_prepare_packages',
                            'worker_prepare_account', 'worker_prepare_busy', 'worker_prepare_failed',
                            'worker_prepare_update', 'worker_prepare_unavailable'):
                    print('Worker preparation failed:', code, file=sys.stderr)
                raise RuntimeError('Worker preparation rejected')
            receipt = final['body']
            guest.check_prepared()
            assert api(prefix + '/prepare-worker', dict(confirm=True), 409)['error'] == 'worker_prepare_unavailable'
        if role == 'deploy':
            if not check_target(receipt, expected):
                assert check_target(api(prefix + '/probe', {}), expected)
        elif not check_probe(receipt, expected, 'x86_64'):
            assert check_probe(api(prefix + '/probe', {}), expected, 'x86_64')
        if trusted:
            assert check_probe(api(prefix + '/probe', {}), expected, 'x86_64')
        assert api(prefix + '/node-update', dict(action='check')) == dict(
            arch='x86_64', installed_sha256=node_digest, bundled_sha256=node_digest)
        capability = 'deployment link' if role == 'deploy' else 'sandbox'
        print(f'Worker enrollment: {name} pinned SSH, matching node and {capability} OK')
    assert len(keys) == len(set(runners.values())) == 4 and keys.isdisjoint(g.pin for g in guests)
    target = runners.pop('deploy')
    return runners, target


def capacity(api, runners):
    rows = [dict(id=runners[label], name=name, role='trusted' if label == 'report' else 'worker',
                 reason='ready', free_slots=1) for label, name in HOSTS]
    assert api('servers/worker-readiness') == dict(workers=2, trusted=1, items=sorted(rows, key=lambda r: r['name']))


def exercise_rollback(api, git, runners, target, guest, run, revision, deployment, ui):
    from demo_worker_failure import merge_failure
    from demo_worker_rollback import rollback
    from demo_worker_verify import ID, same_json

    original = 'deployments/' + deployment
    healthy = api(original)
    assert healthy['id'] == deployment and healthy['run_id'] == run and healthy['server_id'] == target
    assert healthy['revision'] == revision and healthy['state'] == 'succeeded' and healthy['health'] == 'healthy'
    first_jobs = 'runs/' + run + '/jobs'
    checked = api(first_jobs)
    assert len(checked['items']) == 4 and checked['post_merge_discovery'] == 'matched'
    second, failed, bound = merge_failure(api, git, revision, target, runners)
    assert ID.fullmatch(second) and second != run and bound['run_id'] == second and bound['server_id'] == target
    assert failed != revision and re.fullmatch('[0-9a-f]{40}', failed)
    rolled, task = rollback(api, bound, revision, failed, guest, ui)
    assert ID.fullmatch(rolled) and ID.fullmatch(task) and len({deployment, rolled, run, second, task, target}) == 6
    assert same_json(api(original), healthy)
    assert api('runs/' + run)['state'] == 'Succeeded'
    assert same_json(api(first_jobs), checked)
    investigations = [item['id'] for item in api('tasks')['items'] if item['title'] == 'Investigate failed deployment']
    assert investigations == [task]
    changes = api('deployments/' + rolled + '/rollback-changes')
    assert same_json(changes, dict(deployment_id=rolled, previous_deployment_id=deployment, run_id=second,
                                   server_id=target, revision=failed, rollback_revision=revision, paths=['health.py']))
    follow = 'deployments/' + rolled + '/follow-up'
    investigation = api(follow)
    assert same_json(investigation, dict(deployment_id=rolled, run_id=second, server_id=target, revision=failed,
                                         rollback_revision=revision, result='RolledBack', repository_owner='acme',
                                         repository_name='e2e-api', task_id=task, investigation_run_id=None))
    ui.verify(changes)
    assert same_json(api(follow), investigation) and same_json(api(original), healthy)
    assert same_json(api('deployments/' + rolled + '/rollback-changes'), changes)
    assert git('ls-remote', 'origin', 'refs/heads/main').split() == [failed, 'refs/heads/main']
    print(f'Worker rollback: HTTP 503 at Git {failed}, restored {revision}, main unchanged and follow-up verified; '
          'only health.py changed')
    return investigation, healthy, checked, changes


def inspect_investigation(api, git, port, password, canaries, guest, evidence, database):
    from demo_worker_investigation import verify, verify_storage
    from demo_worker_verify import ID, same_json

    pending, healthy, checked, changes = evidence
    detail = 'deployments/' + pending['deployment_id']
    follow = detail + '/follow-up'
    assert same_json(api(follow), pending)
    original = 'runs/' + pending['run_id']
    paths = [detail, original, original + '/release', original + '/jobs', 'tasks/' + pending['task_id']]
    before = [api(path) for path in paths]
    assert before[0]['state'] == 'rolled_back' and before[1]['state'] == 'RolledBack'
    assert before[2]['follow_up_task_id'] == pending['task_id'] and same_json(before[3], dict(items=[]))
    try:
        with mobile(port, password, canaries) as ui:
            run = ui.investigate(deepcopy(pending))
        assert isinstance(run, str) and ID.fullmatch(run) and run not in (*pending.values(), healthy['run_id'])
    except Exception:
        # The server may already have created the run. Never submit a second confirmation.
        api(follow)
        raise
    assert verify(api, deepcopy(pending), run) is True
    verify_storage(database, pending, run, api('auth/me')['identity']['user']['id'])
    assert same_json([api(path) for path in paths], before)
    assert same_json(api(detail + '/rollback-changes'), changes)
    assert same_json(api('deployments/' + healthy['id']), healthy)
    assert same_json(api('runs/' + healthy['run_id'] + '/jobs'), checked)
    assert git('ls-remote', 'origin', 'refs/heads/main').split() == [pending['revision'], 'refs/heads/main']
    guest.check_rolled_back(pending['rollback_revision'], pending['revision'])
    print('Worker investigation: mobile cancel, one Created run, reload, open, logout, audit and restored service OK')


def mobile(*args, **kwargs):
    # The offline orchestration tests run without Playwright installed.
    from demo_worker_browser import mobile as browser
    return browser(*args, **kwargs)


def create_task(api, database, port, password, canaries, repository, models):
    from demo_worker_merge import DESCRIPTION, TITLE
    from demo_worker_release import timestamp
    from demo_worker_task_audit import verify_storage
    from demo_worker_verify import ID, same_json

    identity = api('auth/me')['identity']
    admin = identity['user']['id']
    assert ID.fullmatch(admin) and identity['is_superadmin'] is True and identity['must_change_password'] is False
    assert identity['user']['kind'] == 'human' and identity['user']['username'] == 'admin'
    assert api('tasks') == api('runs') == dict(items=[])
    try:
        with mobile(port, password, canaries) as ui:
            receipt, request_id = ui.create_task(repository, deepcopy(models))
    except Exception:
        # A lost response may already have created both records. Only read back.
        api('tasks')
        api('runs')
        raise
    run, task, created = receipt['id'], receipt['task_id'], receipt['created_at']
    assert ID.fullmatch(run) and ID.fullmatch(task) and len({admin, repository, run, task}) == 4
    assert re.fullmatch('[0-9a-f]{32}', request_id)
    assert same_json(receipt, dict(id=run, task_id=task, created_at=created, updated_at=created,
                                   state='Created', state_version=0, rework_count=0))
    saved = api('tasks/' + task)
    assert timestamp(saved['created_at']) <= timestamp(created)
    assert same_json(saved, dict(id=task, repository_id=repository, repository_owner='acme', repository_name='e2e-api',
                                 title=TITLE, description=DESCRIPTION, mode='single', merge_policy='agent_plus_human',
                                 max_rework=1, created_at=saved['created_at']))
    path = 'runs/' + run
    assert same_json(api('tasks'), dict(items=[saved])) and same_json(api('runs'), dict(items=[receipt]))
    assert same_json(api(path), dict(receipt, can_control=True)) and api(path + '/jobs') == dict(items=[])
    assert same_json(api(path + '/models'), dict(run_id=run, items=models)) and api('auth/me')['identity'] == identity
    assert verify_storage(database, admin, repository, models, receipt, request_id) is True
    return run


def bind_target(api, database, port, password, canaries, run, base, server):
    from demo_worker_bind_audit import verify_storage
    from demo_worker_release import preview_target
    from demo_worker_verify import ID, same_json

    actor = api('auth/me')['identity']
    admin = actor['user']['id']
    assert ID.fullmatch(admin) and actor['is_superadmin'] is True and actor['must_change_password'] is False
    assert actor['user']['kind'] == 'human' and actor['user']['username'] == 'admin'
    path = 'runs/' + run
    release = path + '/release'
    initial = api(path)
    assert initial['id'] == run and initial['state'] == 'Created' and initial['can_control'] is True
    assert same_json(initial['state_version'], 0) and api(release, status=404)['code'] == 'record_not_found'
    preview, bound = preview_target(api, run, base, server)
    try:
        with mobile(port, password, canaries) as ui:
            receipt = ui.bind_target(run, deepcopy(preview), deepcopy(bound))
    except Exception:
        # A missing receipt or logout failure cannot justify a second bind.
        for resource in (path, release):
            try:
                api(resource)
            except Exception:
                # The original failure may have preceded the binding transaction.
                print('Worker binding: readback unavailable', file=sys.stderr)
        raise
    saved = api(release)
    assert same_json(saved, bound) and same_json(receipt, bound) and same_json(api(path), initial)
    assert same_json(api('auth/me')['identity'], actor) and api(path + '/jobs') == dict(items=[])
    assert verify_storage(database, admin, run, bound) is True
    return bound


def dispatch_agent(api, database, port, password, canaries, run, approval):
    from demo_worker_dispatch_audit import verify_storage
    from demo_worker_verify import ID, same_json

    actor = api('auth/me')['identity']
    admin = actor['user']['id']
    assert ID.fullmatch(admin) and actor['is_superadmin'] is True and actor['must_change_password'] is False
    assert actor['user']['kind'] == 'human' and actor['user']['username'] == 'admin'
    path = 'runs/' + run
    history = path + '/jobs?limit=1'
    empty = dict(items=[], counts={}, queued=False, workers=[], newer=False, older=False, missing=False)
    initial = api(path)
    assert initial['id'] == run and initial['state'] == 'Created' and initial['can_control'] is True
    assert same_json(initial['state_version'], 0) and same_json(api(history), empty)
    try:
        with mobile(port, password, canaries) as ui:
            assert ui.dispatch_agent(run, deepcopy(approval)) is True
    except Exception:
        # The dispatch transaction may already have committed. Never submit it again.
        api(path)
        api(history)
        raise
    current = api(path)
    assert current['id'] == run and current['task_id'] == initial['task_id']
    assert current['state'] in ('Queued', 'Planning', 'Working', 'PrCreated', 'Reviewing', 'Rework')
    assert type(current['state_version']) is int and current['state_version'] > 0
    pin = {k: approval[k] for k in ('branch', 'revision', 'path')}
    assert same_json(api(history), dict(empty, workflow_grant=dict(pin, revoked=False, attached=False)))
    assert same_json(api('auth/me')['identity'], actor)
    assert verify_storage(database, admin, run, approval) is True
    return True


def start_check(api, database, port, password, canaries, run, empty):
    from demo_worker_check_audit import verify_storage
    from demo_worker_verify import ID, same_json

    actor = api('auth/me')['identity']
    admin = actor['user']['id']
    assert actor['is_superadmin'] is True and actor['user']['kind'] == 'human' and actor['user']['username'] == 'admin'
    assert len({admin, run, empty['pr_id']}) == 3 and all(ID.fullmatch(i) for i in (admin, run, empty['pr_id']))
    with mobile(port, password, canaries) as ui:
        receipt = ui.start_check(run, deepcopy(empty))
    assert same_json(api('auth/me')['identity'], actor)
    assert api('runs/' + run)['state'] == 'Reviewing' and api('pull-requests/' + empty['pr_id'])['state'] == 'open'
    assert verify_storage(database, admin, run, empty, receipt) is True
    return receipt


def inspect_review(port, password, canaries, run, reviews, preview):
    with mobile(port, password, canaries) as ui:
        ui.review(run, reviews, preview)
    print('Worker review: Chrome 390x844, both rounds, PR check, isolated preview, reload and logout OK')
    return True


def approve_pr(api, database, port, password, canaries, run, reviews, pins):
    from demo_worker_release import receipt_json, timestamp
    from demo_worker_verify import ID, same_json

    pr = reviews[0]['pull_request_id']
    assert ID.fullmatch(pr) and ID.fullmatch(run) and pr != run
    actor = api('auth/me')['identity']
    admin = actor['user']['id']
    assert ID.fullmatch(admin) and actor['is_superadmin'] is True
    assert actor['user']['username'] == 'admin' and actor['user']['kind'] == 'human'
    with mobile(port, password, canaries) as ui:
        human = ui.approve_pr(run, deepcopy(reviews), deepcopy(pins))
    assert ID.fullmatch(human['id']) and timestamp(human['submitted_at'])
    assert api('pull-requests/' + pr)['state'] == 'open' and api('runs/' + run)['state'] == 'Reviewing'
    event = dict(event='pull_request.reviewed', actor=admin, review_id=human['id'], pull_request_id=pr,
                 decision='approve', source_oid=pins['source_oid'], target_oid=pins['target_oid'],
                 inline=False, edit_revision=pins['expected_revision'], severity=None)
    with closing(sqlite3.connect(database.resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
        db.execute('BEGIN')
        rows = db.execute("SELECT event FROM audit_log WHERE json_extract(event,'$.event')='pull_request.reviewed' "
                          "AND json_extract(event,'$.pull_request_id')=?", (pr,)).fetchall()
        assert len(rows) == 1 and same_json(receipt_json(rows[0][0]), event)
        assert db.execute('SELECT user_id FROM auth_sessions').fetchall() == [(admin,)]
    return human


def team_approval(api, git, port, canaries, repo, pr, pins):
    from demo_worker_team import prepare, verify
    from demo_worker_verify import ID, same_json

    org, = api('organizations')['items']
    assert org['slug'] == 'acme' and ID.fullmatch(org['id'])
    invited = api('admin/members', dict(username='signer'), 201)
    user = invited['user']['id']
    assert ID.fullmatch(user) and invited['user']['username'] == 'signer'
    login = dict(username='signer', password=invited['initial_password'])
    canaries.append(login['password'].encode())
    member, password = session_client(port, login, canaries)
    try:
        identity = member('auth/me')['identity']
        assert identity['is_superadmin'] is False and identity['user']['kind'] == 'human'
        assert identity['user']['id'] == user and identity['user']['username'] == 'signer'
        pending = prepare(api, member, org['id'], repo, user, pr, pins)
        assert api(pr + '/merge', pins, 409)['error'] == 'path_approval_required'
        assert git('ls-remote', 'origin', 'refs/heads/main').split() == [pins['target_oid'], 'refs/heads/main']
        try:
            with mobile(port, password, canaries, signer=user) as ui:
                ui.sign(deepcopy(pending))
        except Exception:
            # A failed tap, response or logout may follow a committed signature. Never retry.
            member(pr + '/team-approval')
            api(pr + '/diff')
            raise
        signed = dict(pending['items'][0], approved=True, signed_by='signer')
        assert same_json(member(pr + '/team-approval'), dict(pending, items=[signed]))
        assert verify(api, user, pr, pending) is True
    finally:
        member('auth/logout', {}, 204)
    print('Worker team: missing signature blocked merge, mobile member signed health.md once, reload, audit and logout OK')
    return True


def land_pr(api, git, database, port, password, canaries, run, reviews, pins):
    from demo_worker_release import receipt_json
    from demo_worker_team import PENDING
    from demo_worker_verify import ID, same_json

    actor = api('auth/me')['identity']
    admin = actor['user']['id']
    assert ID.fullmatch(admin) and actor['is_superadmin'] is True
    assert actor['user']['username'] == 'admin' and actor['user']['kind'] == 'human'
    pr = reviews[-1]['pull_request_id']
    assert ID.fullmatch(pr) and ID.fullmatch(run) and len(reviews) == 3
    tree = git('rev-parse', pins['source_oid'] + '^{tree}')
    assert re.fullmatch('[0-9a-f]{40}', tree)
    with mobile(port, password, canaries) as ui:
        result = ui.land(run, deepcopy(reviews), deepcopy(pins))
    assert result['id'] == pr and result['state'] == 'merged'
    diff = api('pull-requests/' + pr + '/diff')
    merged = diff['merge_oid']
    assert re.fullmatch('[0-9a-f]{40}', merged) and len({merged, pins['source_oid'], pins['target_oid']}) == 3
    with closing(sqlite3.connect(database.resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
        db.execute('BEGIN')
        assert db.execute('SELECT user_id FROM auth_sessions').fetchall() == [(admin,)]
        assert not db.execute('SELECT 1 FROM merge_intents WHERE pr_id=?', (pr,)).fetchone()
        assert db.execute('SELECT source_oid,target_oid,merge_oid,method FROM merge_revisions WHERE pr_id=?',
                          (pr,)).fetchall() == [(pins['source_oid'], pins['target_oid'], merged, 'merge')]
        rows = db.execute("SELECT event FROM audit_log WHERE json_extract(event,'$.event')='pull_request.merged' "
                          "AND json_extract(event,'$.id')=?", (pr,)).fetchall()
        assert len(rows) == 1
        event = receipt_json(rows[0][0])
        assert ID.fullmatch(event['attempt'])
        assert same_json(event, dict(event='pull_request.merged', id=pr, actor=admin, attempt=event['attempt'],
                         recovered=False, edit_revision=pins['expected_revision'], source_oid=pins['source_oid'],
                         target_oid=pins['target_oid'], tree_oid=tree, merge_oid=merged, method='merge',
                         path_approvals=[dict(PENDING, approved=True, signed_by='signer')], job_id=None))
    return result


def inspect_artifact(api, port, password, canaries, job, revision, guests):
    from demo_worker_artifact import publish
    from demo_worker_verify import same_json

    assert len(guests) == 3 and len({g.boot_id for g in guests}) == 3
    path = 'jobs/' + job['id']
    assert same_json(api(path), job)
    artifact = publish(api, deepcopy(job), revision)
    with mobile(port, password, canaries) as ui:
        assert ui.download(deepcopy(job), deepcopy(artifact)) is True
    for index, guest in enumerate(guests):
        guest.check_artifact(artifact['digest'], index == 0)
    assert same_json(api(path + '/artifacts'), dict(items=[artifact])) and same_json(api(path), job)
    print(f'Worker artifact: Git {revision}, 33554437 bytes on worker-a only, 129 mobile reads, SHA-256, reload and logout OK')


def finish_session(api, guests, runners, failed):
    checks = [g.check_clean for g in guests[:-1]]
    if runners is not None:
        checks.append(lambda: capacity(api, runners))
    checks.append(lambda: api('auth/logout', {}, 204))
    complete = True
    for check in checks:
        try:
            check()
        except Exception:
            print('Worker cluster failed: cleanup check', file=sys.stderr)
            complete = False
    if not failed and not complete:
        raise RuntimeError('Worker session cleanup failed')


def exercise(root, guests, node_digest):
    from functools import partial
    from demo_worker_merge import merge
    from demo_worker_presubmit import recheck
    from demo_worker_release import deploy
    from demo_worker_verify import verify

    secret = secrets.token_hex(32)
    canaries = [b'-----BEGIN OPENSSH PRIVATE KEY-----', b'demo-secret', b'review-fixture', secret.encode()]
    with (Fixture(('127.0.0.1', 0), Provider) as provider,
          controller(root, root / 'jewel', canaries) as (api, port, password)):
        thread = threading.Thread(target=provider.serve_forever, daemon=True)
        thread.start()
        runners = None
        try:
            runners, target = enroll(api, guests, node_digest)
            database = root / 'data' / 'jewel.db'
            with closing(sqlite3.connect(database.resolve().as_uri() + '?mode=ro', uri=True, timeout=3)) as db:
                admin, = db.execute('SELECT user_id FROM auth_sessions').fetchall()
                rows = db.execute("SELECT event FROM audit_log WHERE json_extract(event,'$.event')="
                                  "'server.prepare_worker' ORDER BY id").fetchall()
                assert [json.loads(event) for event, in rows] == [
                    dict(event='server.prepare_worker', server_id=runners['report'], actor=admin[0], outcome=stage)
                    for stage in ('checking_platform', 'started', 'prepared')]
            print('Worker preparation: trusted-c root SSH, missing Bubblewrap installed, unprivileged node, environment pipe, repeat denial and audit OK')
            capacity(api, runners)
            with repository(api, port, root / 'repo', canaries) as git:
                provider_url = f'http://127.0.0.1:{provider.server_port}'
                create = partial(create_task, api, root / 'data' / 'jewel.db', port, password, canaries)
                bind = partial(bind_target, api, root / 'data' / 'jewel.db', port, password, canaries)
                dispatch = partial(dispatch_agent, api, root / 'data' / 'jewel.db', port, password, canaries)
                check = partial(start_check, api, root / 'data' / 'jewel.db', port, password, canaries)
                inspect = partial(inspect_review, port, password, canaries)
                approve = partial(approve_pr, api, root / 'data' / 'jewel.db', port, password, canaries)
                team = partial(team_approval, api, git, port, canaries)
                land = partial(land_pr, api, git, root / 'data' / 'jewel.db', port, password, canaries)
                run, base, revision, receipt, bound = merge(api, git, provider_url, secret, runners, target,
                                                          create, bind, dispatch, check, inspect, approve, team, land)
                assert re.fullmatch('[0-9a-f]{40}', revision)
                print(f'Worker merge: private agent edit, fixture rejection, rework, fixture approval, '
                      f'pinned sandbox check and preview, administrator approval and Git {revision}')
                job = verify(api, run, base, revision, runners, secret, receipt)
                inspect_artifact(api, port, password, canaries, job, revision, guests[:-1])
                recheck(api, receipt)
                assert bound['run_id'] == run and bound['server_id'] == target and target not in runners.values()
                deployment = deploy(api, bound, base, revision, guests[-1])
                assert re.fullmatch(r'[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}', deployment)
                print(f'Worker deployment: stale approval rejected, approved Git {revision}, relay and HTTP health OK')
                with mobile(port, password, canaries) as ui:
                    evidence = exercise_rollback(api, git, runners, target, guests[-1], run, revision, deployment, ui)
                print('Worker mobile: Chrome 390x844, cancel, one approval, rollback, reload, health.py, previous release, '
                      'back and logout OK')
                inspect_investigation(api, git, port, password, canaries, guests[-1], evidence,
                                      root / 'data' / 'jewel.db')
        finally:
            try:
                finish_session(api, guests, runners, sys.exc_info()[0] is not None)
            finally:
                provider.shutdown()
                thread.join(timeout=2)
                assert not thread.is_alive()


def main(sha, verified, image):
    from demo_worker_vms import workers

    assert sys.platform == 'linux' and os.geteuid() != 0 and Path('/dev/kvm').is_char_device()
    # Include the preflight browser and its detached helpers in the supervised tree.
    subprocess.run(['timeout', '-k', '5s', '25s', sys.executable, '-I', '-B', '-c',
                    'import sys; sys.path.insert(0, sys.argv[1]); from demo_worker_browser import preflight; preflight()',
                    SCRIPTS], check=True)
    with tempfile.TemporaryDirectory(prefix='cluster-') as directory:
        root = Path(directory)
        node_digest = runtime(sha, Path(verified), root)
        machines = root / 'guests'
        machines.mkdir(mode=0o700)
        with workers(Path(image), machines) as guests:
            exercise(root, guests, node_digest)
    assert not root.exists()
    print('Worker cluster: four KVM boots, preserved pre-merge check, two post-merge jobs, one trusted report, masking and cleanup OK')


def terminate(*args):
    raise InterruptedError


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Assertions required')
    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, terminate)
    try:
        main(*sys.argv[1:])
    except Exception as error:
        # Whitelist filenames and line numbers. Never emit private API, SSH or Git output.
        frames = [f'{Path(f.filename).name}:{f.lineno}' for f in traceback.extract_tb(error.__traceback__)
                  if Path(f.filename).parent == SCRIPTS]
        raise SystemExit('Worker cluster failed: ' + type(error).__name__ + ' ' + ' '.join(frames)) from None
