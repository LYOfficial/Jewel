# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise a real offline backup after abrupt shutdown, then restore from scratch."""
import base64
import hashlib
import json
import os
from pathlib import Path
import runpy
import secrets
import shutil
import socket
import sqlite3
import subprocess
import tempfile
import time
import tomllib
import uuid
from contextlib import closing
from urllib.error import URLError
from urllib.request import urlopen


fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api, jewel = fixture['api'], fixture['JEWEL']


def exercise(root):
    data, backup = root / 'data', root / 'snapshot'
    repo = data / 'repos' / 'admin' / 'demo.git'
    token = secrets.token_hex(32)
    key = base64.b64encode(secrets.token_bytes(32)).decode()
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    base = f'http://127.0.0.1:{port}'
    api.__globals__['base'] = base
    config = root / 'instance.toml'
    config.write_text(f'[data]\ndir = {json.dumps(str(data))}\n[http]\nport = 1\n'
                      '[[oauth.invitations]]\nprovider = "github"\nexternal_id = "850123456"\n'
                      'username = "local-only-invite"\nexpires_at = 1900000000\n'
                      '[import]\nmax_mib = 32\n[bench]\nmax_cents = 7\n'
                      '[proxy]\nsuffixes = "apps.example.org"\n[[proxy.access]]\nhostname = "a.apps.example.org"\n'
                      'allow = ["192.0.2.0/24", "2001:db8::/32"]\ndeny = ["192.0.2.5/32"]\n'
                      '[[proxy.site_readers]]\nhostname = "reader.apps.example.org"\n'
                      'user_id = "e6ad6da0-51e8-49a3-985f-d2a60cdef33b"\ngeneration = "94eadca0-32a6-4d3b-988c-18d21e484aac"\n'
                      '[[acme.dns01]]\nhostname = "a.apps.example.org"\nzone_id = "0123456789abcdef0123456789abcdef"\n'
                      f'token_file = {json.dumps(str(root / "dns-credential"))}\n'
                      '[[deploy.registry_targets]]\nserver_id = "0192fe06-3509-7746-81f1-f46da83ea2b2"\n'
                      'repository = "registry.example.org/acme/site"\nfingerprint = "SHA256:' + 'A'*43 + '"\n',
                      encoding='utf8')
    env = {k: v for k, v in os.environ.items() if not k.startswith('JEWEL_')}
    env.update(JEWEL_CONFIG=str(config), JEWEL_API_TOKEN=token, JEWEL_MASTER_KEY=key,
               JEWEL_HTTP_PORT='2', JEWEL__HTTP__PORT=str(port), JEWEL_PROXY_ENABLED='0',
               JEWEL_IMPORT_MAX_MIB='64', JEWEL__IMPORT__READONLY='false', JEWEL_DATA_RESERVE_MIB='256',
               JEWEL_IMPORT_PARALLELISM='2', JEWEL__IMPORT__PARALLELISM='3',
               JEWEL_IMPORT_TOTAL_MIB='64', JEWEL__IMPORT__TOTAL_MIB='128',
               JEWEL_JOBS_LOG_RETENTION_DAYS='10', JEWEL__JOBS__LOG_RETENTION_DAYS='3650',
               JEWEL_JOBS_MAX_PARALLEL_PER_WORKFLOW='1', JEWEL__JOBS__MAX_PARALLEL_PER_WORKFLOW='3',
               JEWEL_JOBS_ARTIFACT_MIB_PER_WORKFLOW='64', JEWEL__JOBS__ARTIFACT_MIB_PER_WORKFLOW='512',
               JEWEL_JOBS_WORKSPACE_MIB_PER_WORKFLOW='8', JEWEL__JOBS__WORKSPACE_MIB_PER_WORKFLOW='10',
               JEWEL_PROXY_GLOBAL_RPS='300', JEWEL__PROXY__DOMAIN_RPS='40', JEWEL__PROXY__HSTS_SECONDS='0')
    model_secret = secrets.token_hex(32)
    workflow_secret = secrets.token_hex(32)
    registry_user, registry_secret = secrets.token_hex(16), secrets.token_hex(32)

    def doctor(failed=None, **overrides):
        result = subprocess.run([jewel, 'doctor'], env=dict(env, **overrides), capture_output=True,
                                encoding='utf8', timeout=30)
        for value in (token, key, model_secret, registry_user, registry_secret, overrides.get('JEWEL_MASTER_KEY')):
            if value:
                assert value not in result.stdout + result.stderr
        assert bool(result.returncode) == bool(failed), (result.stdout, result.stderr)
        assert [line for line in result.stdout.splitlines() if line.endswith(': failed')] == (
            [failed + ': failed'] if failed else [])

    def cli(*args, error=None):
        p = subprocess.run([jewel, *args], env=env, capture_output=True, encoding='utf8', timeout=30)
        if error:
            assert p.returncode and error in p.stderr, (p.stdout, p.stderr)
        else:
            assert not p.returncode, (p.stdout, p.stderr)

    scratch = root / 'verification scratch'
    scratch.mkdir()

    def verify(source, *, version=3, expected_repos=2, check_key=True, secret=key, error=None, work=scratch):
        def inventory():
            return {p.relative_to(source): (hashlib.sha256(p.read_bytes()).digest() if p.is_file() else None)
                    for p in source.rglob('*')}

        before = inventory()
        command = [jewel, 'verify-backup', '--input', source, '--scratch-dir', work, '--json']
        if check_key:
            command.append('--check-key')
        # Never try to load live settings or lock the instance, even while it is serving.
        scope = dict(env, JEWEL_MASTER_KEY=secret, JEWEL_CONFIG=str(root / 'no-live-config'))
        result = subprocess.run(command, env=scope, capture_output=True, encoding='utf8', timeout=30)
        assert inventory() == before and not list(scratch.iterdir())
        assert all(not v or v not in result.stdout + result.stderr
                   for v in (secret, token, key, model_secret, workflow_secret, registry_user, registry_secret))
        if error:
            assert result.returncode and not result.stdout and error in result.stderr, result.stderr
            return
        assert result.returncode == 0, result.stderr
        summary = json.loads(result.stdout)
        samples = summary.pop('master_key_samples')
        assert summary == dict(format=version, repositories=expected_repos,
                               checksums=version >= 2, settings=version >= 3)
        if not check_key:
            assert samples is None
        elif expected_repos == 0:
            assert samples == 0
        else:
            assert samples >= 3  # model, workflow and registry credentials
        assert ('no checksums' in result.stderr) == (version == 1)

    def serve():
        server = subprocess.Popen([jewel, 'serve'], env=env, stdout=subprocess.DEVNULL)
        try:
            for _ in range(200):
                try:
                    with urlopen(base + '/readyz', timeout=1):
                        return server
                except URLError:
                    assert server.poll() is None
                    time.sleep(.05)
            raise TimeoutError('startup')
        except BaseException:
            server.kill()
            server.wait(timeout=10)
            raise

    def git(*args, cwd=repo):
        return subprocess.check_output(['git', '-C', cwd, *args])

    doctor()
    assert not list(data.iterdir())
    master_check = 'master key (JEWEL_MASTER_KEY)'
    doctor(master_check, JEWEL_MASTER_KEY='')
    doctor(master_check, JEWEL_MASTER_KEY='malformed-secret')
    for invalid in [dict(JEWEL__HTTP__PORT='invalid'), dict(JEWEL__HTTP__PORT='0'),
                    dict(JEWEL__JOBS__MAX_PARALLEL_PER_WORKFLOW='257'),
                    dict(JEWEL__JOBS__ARTIFACT_MIB_PER_WORKFLOW='1048577'),
                    dict(JEWEL__JOBS__WORKSPACE_MIB_PER_WORKFLOW='6145'),
                    dict(JEWEL__JOBS__MAX_PARALLEL_PER_WORKFLOW='0'),
                    dict(JEWEL_CONFIG=str(root / 'missing')), dict(JEWEL__UNKNOWN__FIELD=key)]:
        result = subprocess.run([jewel, 'doctor'], env=dict(env, **invalid), capture_output=True,
                                encoding='utf8', timeout=30)
        assert result.returncode and key not in result.stderr and not result.stdout
    marker = data / '.restore-in-progress'
    marker.touch()
    doctor('restore complete')
    marker.unlink()
    broken = data / 'jewel.db'
    broken.write_bytes(b'broken SQLite file')
    doctor('SQLite database')
    assert broken.read_bytes() == b'broken SQLite file'
    broken.unlink()
    # Upgrade the old inline UNIQUE with real dependent views and triggers.
    # Bootstrap the remaining schema first, then substitute the original table
    # while offline. Leave one retired registration and a live one to preserve.
    cli('migrate')
    empty = root / 'fresh'
    cli('backup', '--output', empty)
    with closing(sqlite3.connect(data / 'jewel.db')) as db:
        triggers = db.execute("SELECT sql FROM sqlite_schema WHERE type='trigger' AND tbl_name='servers'").fetchall()
        assert len(triggers) == 3
        db.executescript('''DROP TABLE servers;
            CREATE TABLE servers (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, host TEXT NOT NULL,
                port INTEGER NOT NULL, user TEXT NOT NULL, role TEXT NOT NULL, region TEXT NOT NULL,
                status TEXT NOT NULL DEFAULT 'pending', host_key_confirmed INTEGER NOT NULL DEFAULT 0,
                host_key_fingerprint TEXT NOT NULL DEFAULT '', labels TEXT NOT NULL DEFAULT '[]',
                capacity INTEGER NOT NULL DEFAULT 1);
            INSERT INTO servers VALUES('retired','reuse','test.invalid',22,'runner','deploy','east','revoked',0,'pin','[]',2),
                ('live','present','other.invalid',22,'runner','worker','west','pending',0,'','["linux"]',3);
            INSERT INTO probe_history(server_id,automatic,status) VALUES('retired',0,'degraded');''')
        for (sql,) in triggers:
            db.execute(sql)
    cli('migrate')
    server = serve()
    try:
        verify(empty, expected_repos=0)
        cli('backup', '--output', backup, error='data directory in use')
        cli('migrate', error='data directory in use')
        api('models', dict(name='offline', model='demo', base_url='https://fixture.invalid/v1',
                           api_key=model_secret), token, 201)
        doctor()
        wrong = base64.b64encode(secrets.token_bytes(32)).decode()
        doctor(master_check, JEWEL_MASTER_KEY=wrong)
        repo_id = api('repositories', dict(owner='admin', name='demo'), token, 201)['repository']['id']
        empty_id = api('repositories', dict(owner='admin', name='empty'), token, 201)['repository']['id']
        work = root / 'work'
        work.mkdir()
        git('init', '-qb', 'main', cwd=work)
        (work / 'hello.txt').write_text('original\n')
        git('add', '.', cwd=work)
        git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '-qm', 'seed', cwd=work)
        git('push', '-q', str(repo), 'main', 'HEAD:refs/tags/v1', 'HEAD:refs/jewel/runs/saved', cwd=work)
        task = api('tasks', dict(owner='admin', repository='demo', title='恢复验证'), token, 201)
        run = api(f"tasks/{task['id']}/runs", {}, token, 201)['id']
        api(f'runs/{run}/transition', dict(state='Paused', message='待恢复'), token)
        history = api(f'runs/{run}/events', token=token)
        assert history['items'][-1]['message'] == '待恢复'

        credentials = dict(line.split('=', 1) for line in (data / 'bootstrap-admin.txt').read_text().splitlines())
        admin = api('auth/login', credentials)['token']
        api('auth/change-password', dict(username='admin', password=secrets.token_hex(24)), admin)
        registries = 'admin/registries'
        request = dict(action='save', repository='registry.example.org/demo/backup',
                       operation_id=str(uuid.uuid4()), expected_revision=api(registries, token=admin)['revision'],
                       username=registry_user, secret=registry_secret)
        catalog = api(registries, request, admin)
        assert catalog['last_operation'] == request['operation_id']
        # Fail only the journal cleanup, after the published directory has
        # lost its marker. Neither path can be opened until reconciliation.
        with closing(sqlite3.connect(data/'jewel.db')) as db:
            db.execute('''CREATE TRIGGER hold_rename BEFORE DELETE ON repository_rename_intents
                        BEGIN SELECT RAISE(ABORT, 'preserve receipt'); END''')
            pin = dict(repository_id=empty_id, new_name='moved')
            assert api('repositories/admin/empty/rename', pin, admin, 500)['code'] == 'repository_rename_unconfirmed'
            assert db.execute('SELECT name FROM repositories WHERE id=?', (empty_id,)).fetchone() == ('moved',)
            for name in ('empty', 'moved'):
                api(f'repositories/admin/{name}/tree', token=token, status=409)
            with urlopen(base + '/metrics', timeout=5) as response:
                assert 'jewel_repository_renames_pending 1' in response.read().decode().splitlines()
            db.execute('DROP TRIGGER hold_rename')
        server.kill()
        server.wait(timeout=10)
        cli('backup', '--output', backup, error='pending repository rename')
        assert not backup.exists()
        server = serve()
        assert api('repositories/admin/moved/tree', token=admin)['empty_repository']
        api('repositories/admin/empty/tree', token=token, status=404)
        server.kill()
        server.wait(timeout=10)
        # A copied marker must not authorize rollback of an uncommitted move.
        moved, stray = repo.parent/'moved.git', repo.parent/'stray.git'
        nonce = secrets.token_hex(32)
        witness = repo.parent/('.jewel-rename-' + nonce)
        os.link(moved/'HEAD', witness)
        cli('backup', '--output', backup, error='pending repository rename')
        assert not backup.exists() and witness.samefile(moved/'HEAD')
        with closing(sqlite3.connect(data/'jewel.db')) as db, db:
            db.execute('''INSERT INTO repository_rename_intents VALUES(?, 'admin', 'moved', 'stray', ?,
                       'fixture', 'fixture', 0)''', (empty_id, nonce))
        moved.rename(stray)
        proof = stray/'jewel-import-id'
        proof.write_bytes(witness.read_bytes())
        cli('serve', error='reconcile repository renames')
        assert not moved.exists() and witness.exists() and proof.exists()
        proof.unlink()
        os.link(witness, proof)
        server = serve()
        assert api('repositories/admin/moved/tree', token=admin)['empty_repository']
        assert not stray.exists() and not witness.exists() and not (moved/'jewel-import-id').exists()
        print('Rename: closed paths after cleanup failure, backup fences, copied proof and both restart decisions OK')
        registration = dict(name='reuse', host='test.invalid', user='runner', role='deploy', region='east')
        replacement = api('servers', registration, admin, 201)['id']
        assert replacement != 'retired'
        assert api('servers', registration, admin, 409)['error'] == 'server_name_taken'
        hooks = f'repositories/{repo_id}/webhooks'
        hook = api(hooks, dict(url='https://backup.invalid/notify', events=['run', 'pr']), admin, 201)['id']
        vault = 'admin/workflow-values/instance'
        metadata = api(vault, dict(kind='secret', name='BACKUP_CHECK', value=workflow_secret), admin)
        assert set(metadata) == {'kind', 'scope', 'name', 'revision', 'updated_at'}
        doctor()
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            with db:
                db.execute("UPDATE registry_credentials SET repository='registry.example.org/demo/other'")
            doctor(master_check)
            with db:
                db.execute('UPDATE registry_credentials SET repository=?', (request['repository'],))
            with db:
                db.execute("UPDATE webhooks SET host='wrong.invalid'")
            doctor(master_check)
            with db:
                db.execute("UPDATE webhooks SET host='backup.invalid'")
                db.execute("UPDATE workflow_values SET name='SWAPPED'")
            doctor(master_check)
            with db:
                db.execute("UPDATE workflow_values SET name='BACKUP_CHECK'")
        doctor()
        reviewed = api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']
        for state in ('Queued', 'Planning', 'Working', 'PrCreated', 'Reviewing'):
            api(f'runs/{reviewed}/transition', dict(state=state, message='prepare'), admin)
        branch = 'agent/' + reviewed
        target = git('rev-parse', 'main').decode().strip()
        (work / '.jewel').mkdir()
        (work / '.jewel/owners').write_text('* @admin\n')
        git('add', '.', cwd=work)
        git('-c', 'user.name=Demo', '-c', 'user.email=demo@example.org', 'commit', '-qm', 'policy', cwd=work)
        git('push', '-q', str(repo), 'HEAD:refs/heads/' + branch, cwd=work)
        source = git('rev-parse', branch).decode().strip()
        pr = api('pull-requests', dict(owner='admin', repository='demo', title='Merge journal',
                 source_branch=branch, target_branch='main'), admin, 201)['id']
        path = 'pull-requests/' + pr
        api(path + '/reviews', dict(source_oid=source, target_oid=target, decision='approve'), admin, 201)
        api(path + '/merge', dict(method='rebase', source_oid=source, target_oid=target), admin, 403)
        # A divergent target and two different authors require an actual replay.
        git('checkout', '-q', '--detach', target, cwd=work)
        (work / 'other.txt').write_text('target only\n')
        git('add', '.', cwd=work)
        git('-c', 'user.name=Base', '-c', 'user.email=b@example.org', 'commit', '-qm', 'target', cwd=work)
        git('push', '-q', str(repo), 'HEAD:refs/heads/stable', cwd=work)
        stable = git('rev-parse', 'stable').decode().strip()
        git('checkout', '-q', '--detach', target, cwd=work)
        for who in ('First', 'Second'):
            (work / 'hello.txt').write_text(who+'\n')
            git('-c', 'user.name='+who, '-c', 'user.email=author@example.org', 'commit', '-qam', who+'\n\nBody', cwd=work)
        git('push', '-q', str(repo), 'HEAD:refs/heads/linear', cwd=work)
        linear = git('rev-parse', 'linear').decode().strip()
        linear_pr = api('pull-requests', dict(owner='admin', repository='demo', title='Replay',
                        source_branch='linear', target_branch='stable'), admin, 201)['id']
        replay = 'pull-requests/' + linear_pr
        pins = dict(source_oid=linear, target_oid=stable)
        api(replay + '/reviews', dict(pins, decision='approve'), admin, 201)
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            actor = db.execute("SELECT id FROM users WHERE username='admin'").fetchone()[0]
            # Force SQLite to roll back after the real Git CAS, with no test hook in Jewel.
            db.execute("CREATE TRIGGER fail_merge BEFORE INSERT ON merge_revisions BEGIN SELECT RAISE(ABORT,'fail merge'); END")
            db.commit()
            api(path + '/merge', {}, admin, 500)
            api(replay + '/merge', dict(pins, method='rebase'), admin, 500)
            db.execute('DROP TRIGGER fail_merge')
            db.commit()
            attempt, merged = db.execute("SELECT attempt,merge_oid FROM merge_intents WHERE method='merge'").fetchone()
            replay_id, tip = db.execute("SELECT attempt,merge_oid FROM merge_intents WHERE method='rebase'").fetchone()
            pin = 'refs/jewel/reviewed/rebase/' + replay_id
            assert git('rev-parse', pin).strip() == linear.encode()
            assert git('rev-parse', 'stable').strip() == tip.encode()
            assert git('rev-parse', 'stable~2').strip() == stable.encode()
            assert git('show', 'stable:other.txt').strip() == b'target only'
            assert git('show', 'stable~1:hello.txt').strip() == b'First'
            assert git('show', 'stable:hello.txt').strip() == b'Second'
            for suffix in ('', '^'):
                fmt = ['show', '-s', '--format=%an %ae %at %B']
                assert git(*fmt, 'stable' + suffix) == git(*fmt, 'linear' + suffix)
            git('update-ref', '-d', 'refs/heads/linear', linear)
            assert git('rev-parse', 'main').strip() == git('rev-parse', 'refs/jewel/merges/' + attempt).strip() == merged.encode()
            assert git('show', '-s', '--format=%P', merged).decode().strip() == f'{target} {source}'
            assert api(path, token=admin)['state'] == 'open'
            assert api(f'runs/{reviewed}', token=admin)['state'] == 'Reviewing'
            api(f'runs/{reviewed}/transition', dict(state='Cancelled', message='race'), admin, 400)
            api(path + '/merge', {}, admin, 400)
        # The reviewed pair must survive later branch movement and backup.
        git('update-ref', 'refs/heads/' + branch, target, source)
        refs = git('show-ref')
    finally:
        server.kill()
        server.wait(timeout=10)
    assert (data / 'jewel.db-wal').stat().st_size > 0
    marker = repo / 'jewel-import-id'
    marker.write_text('interrupted')
    cli('backup', '--output', backup, error='pending import marker')
    assert not backup.exists() and marker.read_text() == 'interrupted'
    marker.unlink()
    stage = repo.parent / ('.jewel-create-' + secrets.token_hex(32))
    stage.mkdir()
    cli('backup', '--output', backup, error='pending repository creation')
    assert not backup.exists() and stage.is_dir()
    stage.rmdir()
    pending = repo/'jewel-default-pending'
    pending.mkdir()
    cli('backup', '--output', backup, error='pending default branch change')
    assert not backup.exists() and pending.is_dir()
    pending.rmdir()
    with closing(sqlite3.connect(data/'jewel.db')) as db:
        db.execute('''INSERT INTO default_branch_intents SELECT id,?,owner,name,default_branch,
                   'stable',?,?,?, 'fixture',0 FROM repositories WHERE name='demo' ''',
                   (secrets.token_hex(32), merged, tip, '0'*64))
        db.commit()
        cli('backup', '--output', backup, error='pending default branch change')
        assert not backup.exists() and db.execute('SELECT count(*) FROM default_branch_intents').fetchone() == (1,)
        db.execute("DELETE FROM default_branch_intents WHERE actor='fixture'")
        db.commit()
    cli('backup', '--output', backup)
    cli('backup', '--output', backup, error='already exists')
    cli('restore', '--input', backup, error='empty data directory')
    manifest = json.loads((backup / 'manifest.json').read_text())
    assert manifest['format'] == 3
    verify(backup)
    verify(backup, check_key=False, secret=wrong)
    verify(backup, secret=wrong, error='master key check failed')
    verify(backup, secret='', error='valid JEWEL_MASTER_KEY')
    verify(backup, work=backup / 'repos', error='outside the backup')
    print('Backup rehearsal: no live config, empty database, keys, scratch isolation and cleanup OK')
    snapshot = 'jewel.restored.toml'
    # Matching digests alone must not pass the rehearsal. The stored TOML
    # must parse and each database repository must still have a usable HEAD.
    raw_manifest = (backup / 'manifest.json').read_bytes()
    for relative, damaged, reason in (
        (snapshot, b'[broken', 'invalid TOML'),
        ('repos/admin/demo.git/HEAD', b'broken\n', 'repository integrity check failed'),
    ):
        file = backup / relative
        original = file.read_bytes()
        try:
            file.write_bytes(damaged)
            changed = {**manifest['sha256'], relative: hashlib.sha256(damaged).hexdigest()}
            (backup / 'manifest.json').write_text(json.dumps(dict(manifest, sha256=changed)), encoding='utf8')
            verify(backup, error=reason)
        finally:
            file.write_bytes(original)
            (backup / 'manifest.json').write_bytes(raw_manifest)
    settings = tomllib.loads((backup / snapshot).read_text(encoding='utf8'))
    assert settings['http']['port'] == port and settings['bench']['max_cents'] == 7
    assert settings['import']['max_mib'] == 64 and not settings['import']['readonly']
    assert settings['import']['parallelism'] == 3
    assert settings['jobs']['log_retention_days'] == 3650
    assert settings['jobs']['max_parallel_per_workflow'] == 3
    assert settings['jobs']['artifact_mib_per_workflow'] == 512
    assert settings['jobs']['workspace_mib_per_workflow'] == 10
    assert settings['import']['total_mib'] == 128
    assert 'oauth' not in settings
    assert 'site_readers' not in settings['proxy'] and 'reader.apps.example.org' not in str(settings)
    assert 'dns01' not in settings['acme'] and 'dns-credential' not in str(settings)
    assert 'registry_targets' not in settings['deploy']
    assert not settings['proxy']['enabled'] and Path(settings['data']['dir']) == data
    assert settings['data']['reserve_mib'] == 256
    assert settings['proxy']['global_rps'] == 300 and settings['proxy']['domain_rps'] == 40
    assert settings['proxy']['hsts_seconds'] == 0
    assert settings['proxy']['access'] == [dict(hostname='a.apps.example.org',
                                                 allow=['192.0.2.0/24', '2001:db8::/32'], deny=['192.0.2.5/32'])]
    assert not (backup / 'bootstrap-admin.txt').exists()
    for file in backup.rglob('*'):
        if file.is_file():
            payload = file.read_bytes()
            assert all(v.encode() not in payload for v in (token, key, model_secret, workflow_secret,
                                                          registry_user, registry_secret))
    if os.name == 'nt':
        for file in (repo / 'objects').rglob('*'):
            if file.is_file():
                file.chmod(0o600)
    shutil.rmtree(data)
    for file in [backup / 'jewel.db', backup / repo.relative_to(data) / 'HEAD', backup / snapshot]:
        original = file.read_bytes()
        file.write_bytes(original + b'corrupt')
        verify(backup, error='checksum mismatch')
        cli('restore', '--input', backup, error='checksum mismatch')
        assert not repo.exists() and not (data / 'jewel.db').exists() and not (data / snapshot).exists()
        file.write_bytes(original)
    cli('restore', '--input', backup)
    assert (data / snapshot).read_bytes() == (backup / snapshot).read_bytes()
    assert not (data / 'jewel.toml').exists()
    print('TOML, flat and nested overrides, invalid fields, verified inactive configuration restore OK')
    doctor(master_check, JEWEL_MASTER_KEY=wrong)
    doctor()
    print('Doctor: fresh, running, corrupt and restored databases, interrupted restore and key mismatch OK')
    cli('migrate')
    assert git('show-ref') == refs
    assert git('show', 'main:hello.txt').strip() == b'original'
    # Two unreadable Runs must not stop an unrelated rebase from recovering.
    # Reuse the real single-parent source and root commit for the publication.
    pending = secrets.token_hex(16)
    native = secrets.token_hex(16)
    native_receipt = 'refs/jewel/publications/' + native
    git('update-ref', 'refs/heads/agent/' + pending, source)
    git('update-ref', 'refs/jewel/runs/' + pending, target)
    git('update-ref', native_receipt, source)
    refs = git('show-ref')
    with closing(sqlite3.connect(data / 'jewel.db')) as db, db:
        db.execute("INSERT INTO runs(id,task_id,state) VALUES(?,?,'Working')", (pending, task['id']))
        db.execute("""INSERT INTO agent_dispatch(run_id,phase,worker,attempt,expires)
                    VALUES(?,'publishing','live',?,CURRENT_TIMESTAMP)""", (pending, native))
        db.execute("""INSERT INTO publication_intents(attempt,run_id,pr_id,target,base,revision,checkpoint,redactions)
                    VALUES(?,?,?,'main',?,?,?,0)""", (native, pending, secrets.token_hex(16), target, source, target))
        db.execute('UPDATE runs SET state=? WHERE id=?', (b'Working', pending))
        db.execute('UPDATE runs SET state=? WHERE id=?', (b'Reviewing', reviewed))
    git('update-ref', native_receipt, merged, source)
    cli('serve', error='reconcile interrupted agent publications')
    git('update-ref', native_receipt, source, merged)
    receipt = 'refs/jewel/merges/' + attempt
    git('update-ref', receipt, source, merged)
    cli('serve', error='reconcile interrupted PR merges')
    git('update-ref', receipt, merged, source)
    git('update-ref', pin, target, linear)
    cli('serve', error='reconcile interrupted PR merges')
    git('update-ref', pin, linear, target)
    server = serve()
    try:
        assert api('runs', token=admin)['omitted'] == 2
        with urlopen(base + '/metrics', timeout=5) as response:
            metrics = response.read().decode().splitlines()
            assert 'jewel_runs_unreadable 2' in metrics and 'jewel_runs_total 3' in metrics
            assert not any(pending in line or reviewed in line for line in metrics)
        assert api(replay, token=admin)['state'] == 'merged'
        assert git('show-ref') == refs
        with closing(sqlite3.connect(data / 'jewel.db')) as db:
            assert db.execute('SELECT attempt FROM merge_intents').fetchall() == [(attempt,)]
            assert db.execute('SELECT attempt,revoked FROM publication_intents').fetchall() == [(native, 1)]
            assert db.execute('SELECT worker FROM agent_slots WHERE run_id=?', (pending,)).fetchone() == ('live',)
            assert not db.execute('SELECT sequence FROM run_events WHERE run_id=?', (pending,)).fetchall()
    finally:
        server.terminate()
        server.wait(timeout=10)
    with closing(sqlite3.connect(data / 'jewel.db')) as db, db:
        db.execute("UPDATE runs SET state='Working' WHERE id=?", (pending,))
        db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (reviewed,))
    for restart in range(2):
        server = serve()
        try:
            available = {s['id']: s for s in api('servers', token=admin)['items']}
            assert set(available) == {'live', replacement} and available['live']['capacity'] == 3
            assert available[replacement]['name'] == 'reuse' and available[replacement]['last_probe'] is None
            assert api(f'servers/{replacement}/probe-history', token=admin)['items'] == []
            assert api(f'runs/{run}/events', token=token) == history
            assert api(vault, token=admin) == dict(items=[metadata])
            restored_hook, = api(hooks, token=admin)['items']
            assert restored_hook['id'] == hook and not restored_hook['pending'] and not restored_hook['recent']
            assert restored_hook['paused'] == (restart == 0)
            if restart == 0:
                api(hooks + '/' + hook, dict(action='test'), admin, 409)
                api(hooks + '/' + hook, dict(action='resume'), admin, 204)
                assert not api(hooks, token=admin)['items'][0]['paused']
            assert api(f'runs/{run}', token=token)['state'] == 'Paused'
            assert len(api('repositories', token=token)['items']) == 2
            assert api('repositories/admin/moved/tree', token=admin)['empty_repository']
            api('repositories', dict(owner='admin', name='EMPTY'), token, 400)
            assert api(path, token=admin)['state'] == 'merged'
            replayed = api(replay + '/diff', token=admin)
            assert replayed['merge_method'] == 'rebase' and replayed['merge_oid'] == tip
            assert all(replayed[k] == v for k, v in pins.items())
            assert api(f'runs/{reviewed}', token=admin)['state'] == 'Merged'
            assert api(f'runs/{pending}', token=admin)['state'] == 'Reviewing'
            with urlopen(base + '/metrics', timeout=5) as response:
                assert 'jewel_runs_unreadable 0' in response.read().decode().splitlines()
            with closing(sqlite3.connect(data / 'jewel.db')) as db:
                assert not db.execute('SELECT attempt FROM publication_intents').fetchall()
                assert not db.execute('SELECT worker FROM agent_slots WHERE run_id=?', (pending,)).fetchall()
                assert db.execute('SELECT count(*) FROM pull_requests WHERE source_branch=?',
                                  ('agent/' + pending,)).fetchone() == (1,)
                assert not db.execute('PRAGMA foreign_key_check').fetchall()
                assert db.execute("SELECT count(*) FROM sqlite_schema WHERE type='trigger' AND tbl_name='servers'").fetchone() == (3,)
                assert db.execute("SELECT name,status FROM servers WHERE id='retired'").fetchone() == ('reuse', 'revoked')
                assert db.execute('SELECT server_id FROM probe_history').fetchall() == [('retired',)]
                assert db.execute('SELECT * FROM merge_intents').fetchall() == []
                assert set(db.execute('SELECT * FROM merge_revisions')) == {
                    (pr, source, target, merged, 'merge'), (linear_pr, linear, stable, tip, 'rebase')}
                events = [json.loads(row[0]) for row in db.execute('SELECT event FROM audit_log WHERE json_valid(event)')]
                entries = [e for e in events if e.get('event') == 'pull_request.merged']
                entry, = [e for e in entries if e['method'] == 'merge']
                restored, = [e for e in entries if e['method'] == 'rebase']
                assert restored['recovered'] and restored['attempt'] == replay_id and restored['actor'] == actor
                assert entry['actor'] == actor and entry['recovered'] and entry['attempt'] == attempt
                assert entry['path_approvals'] == [dict(pattern='*', username='admin', approved=True, platform=False)]
                assert [(e['to'], e['actor']) for e in events if e.get('run_id') == reviewed and
                        e.get('to') in ('Approved', 'Merging', 'Merged')] == [(s, actor) for s in ('Approved', 'Merging', 'Merged')]
            assert git('show-ref') == refs
        finally:
            server.terminate()
            server.wait(timeout=10)
    print('Legacy server migration, same-name registration, restored views, triggers and isolated probe history OK')
    print('Corrupt publication and merge: Git receipt enforcement, startup isolation, slot retention and repair OK')
    print('Merge and rebase CAS + SQLite abort, divergent replay, deleted source, wrong pins, two restarts and actor OK')
    print('Offline lock, WAL snapshot, checksum rejection, fresh restore, migration, Git refs and Run replay OK')
    del manifest['sha256'][snapshot]
    (backup / snapshot).unlink()
    for version in (2, 1):
        manifest['format'] = version
        if version == 1:
            del manifest['sha256']
        (backup / 'manifest.json').write_text(json.dumps(manifest), encoding='utf8')
        target = root / f'legacy-{version}'
        env.update(JEWEL_DATA_DIR=str(target))
        verify(backup, version=version)
        assert not target.exists()
        cli('restore', '--input', backup)
        assert (target / 'jewel.db').is_file() and not (target / snapshot).exists()
    print('Legacy v1 and v2 restores OK')
    # Keep the v1-v3 compatibility checks independent of a v4-only volume.
    env.update(JEWEL_DATA_DIR=str(data))
    server = serve()
    try:
        assert api(registries, token=admin) == catalog
        rotated = api(registries, dict(request, expected_revision=catalog['revision'], operation_id=str(uuid.uuid4()),
                                       secret=secrets.token_hex(32)), admin)
        assert rotated['items'][0]['version'] != catalog['items'][0]['version']
        path = 'admin/repository-trash/' + empty_id
        repo_path = 'repositories/admin/moved/'
        change = dict(branch='main', initialize=True, expected_head='', message='offline',
                      changes=[dict(path='original', content='retained', create_only=True)])
        oid = api(repo_path + 'commit', change, admin, 201)['commit_id']
        entry = api(path, token=admin)
        form = {key: entry[key] for key in ('owner', 'name', 'revision')}
        receipt = api(path + '/trash', form, admin)
        api(repo_path + 'tree', token=token, status=404)
    finally:
        server.kill()
        server.wait(timeout=10)
    snapshot4 = root/'trash-snapshot'
    cli('backup', '--output', snapshot4)
    manifest4 = json.loads((snapshot4/'manifest.json').read_text())
    assert manifest4['format'] == 4 and 'repos/admin/moved.git/HEAD' in manifest4['sha256']
    volume = root/'trash-restored'
    env.update(JEWEL_DATA_DIR=str(volume))
    (snapshot4/'manifest.json').write_text(json.dumps(dict(manifest4, format=3)))
    verify(snapshot4, error='requires format 4')
    cli('restore', '--input', snapshot4, error='requires format 4')
    (snapshot4/'manifest.json').write_text(json.dumps(manifest4))
    verify(snapshot4, version=4)
    cli('restore', '--input', snapshot4)
    doctor()
    fence = volume/'.restore-in-progress'
    content = fence.read_bytes()
    fence.unlink()
    doctor('restore complete')
    cli('migrate', error='missing v4 volume receipt')
    cli('serve', error='missing v4 volume receipt')
    fence.write_bytes(content + b'corrupt')
    cli('serve', error='incomplete restore')
    fence.write_bytes(content)
    server = serve()
    try:
        assert api(path, token=admin) == receipt
        assert api(registries, token=admin) == rotated
        assert not api(registries, dict(action='remove', repository=request['repository'],
                                        expected_revision=rotated['revision'], operation_id=str(uuid.uuid4())), admin)['items']
        print('Registry: encrypted snapshot, v3 restore and rotation, v4 restore and removal OK')
        api(repo_path + 'tree', token=token, status=404)
        assert all(r['id'] != empty_id for r in api('bootstrap', token=admin)['repositories'])
        assert api(path + '/restore', dict(form, revision=receipt['revision']), admin)['deleted_at'] is None
        assert api(repo_path + 'commits', token=admin)['head'] == oid
        assert api(repo_path + 'blob?path=original', token=token)['content'] == 'retained'
    finally:
        server.kill()
        server.wait(timeout=10)
    print('Offline v4: hidden Git retained, format downgrade and missing/corrupt fences refused, original commit restored OK')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as temp:
        exercise(Path(temp))
