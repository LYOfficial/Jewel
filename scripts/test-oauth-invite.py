# SPDX-License-Identifier: GPL-3.0-or-later
"""O1: invitation-only registration against the loopback GitHub and Gitee TLS fixture."""
from contextlib import closing
from pathlib import Path
import runpy
import secrets
import sqlite3
import time
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener


oauth = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
api, configure = oauth['api'], oauth['configure']
START, FINISH = 'oauth/start', 'oauth/finish'
GITHUB = dict(provider='github', intent='register')
GITEE = dict(provider='gitee', intent='register')
BOTH = ['github', 'gitee']
markers = [oauth['STATIC']]


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


class Forge(oauth['Provider']):
    on_profile = None

    def do_GET(self):
        # Rotate the application after token exchange, before the account write.
        if self.path.endswith('/user') and Forge.on_profile:
            callback, Forge.on_profile = Forge.on_profile, None
            callback()
        super().do_GET()


def invitation(provider, account, username, expires):
    return (f'[[oauth.invitations]]\nprovider="{provider}"\nexternal_id="{account}"\n'
            f'username="{username}"\nexpires_at={expires}\n')


def check_config(path, expires):
    original = path.read_text(encoding='utf8')
    entries = [invitation('github', i, f'invited-{i}', expires) for i in range(1, 130)]
    try:
        # Config is parsed before doctor runs its independent environment checks.
        path.write_text(''.join(entries[:128]), encoding='utf8')
        assert b'SQLite database:' in Forge.doctor().stdout
        for invalid in (''.join(entries), entries[0] + 'is_superadmin=true\n',
                        entries[0] + invitation('github', 1, 'another', expires),
                        entries[0] + invitation('gitee', 2, 'invited-1', expires),
                        invitation('github', '0123', 'alias', expires)):
            path.write_text(invalid, encoding='utf8')
            rejected = Forge.doctor()
            assert rejected.returncode != 0 and b'SQLite database:' not in rejected.stdout
    finally:
        path.write_text(original, encoding='utf8')


def providers(items, registration=None):
    expected = dict(items=items)
    if registration:
        expected['registration'] = registration
    # Exact public shape: no client details, usernames, stable IDs or invitation counts.
    assert api('oauth/providers') == expected


def flow(provider, account, login='writer', *, intent='register', token=None):
    body = dict(provider=provider, intent=intent)
    if intent == 'import':
        body['history'] = False
    start = api(START, body, token)
    assert set(start) == {'browser', 'url'}
    # authorize parses the URL locally, checks exact scopes, S256 and redirect URI.
    callback = oauth['authorize'](start['url'], account, login, history=body.get('history'))
    assert callback['provider'] == provider
    markers.extend([start['browser'], callback['state'], callback['code']])
    return dict(callback, browser=start['browser'])


def session(callback):
    result = api(FINISH, callback)
    assert set(result) == {'token'} and isinstance(result['token'], str) and result['token']
    token = result['token']
    assert token not in markers and callback['code'] not in Forge.codes
    markers.append(token)
    api(FINISH, callback, status=400)
    return token


def logout(token):
    api('auth/logout', {}, token, 204)
    api('auth/me', token=token, status=401)


def identity(token, username, pending):
    who = api('auth/me', token=token)['identity']
    assert who['is_superadmin'] is False and who['must_change_password'] is pending
    user = who['user']
    assert user['kind'] == 'human' and user['username'] == username
    return user['id']


def snapshot(db):
    tables = ('users', 'auth_accounts', 'auth_sessions', 'oauth_links', 'oauth_link_versions',
              'oauth_registrations', 'contributor_aliases', 'import_grants', 'organization_memberships')
    rows = {table: db.execute(f'SELECT * FROM {table} ORDER BY rowid').fetchall() for table in tables}
    rows['audit'] = db.execute("SELECT event FROM audit_log WHERE json_extract(event,'$.kind') IN "
                               "('oauth.register','oauth.resume','oauth.link','oauth.login') ORDER BY id").fetchall()
    return rows


def denied(db, callback, status, *, code=None):
    before = snapshot(db)
    error = api(FINISH, callback, status=status)
    assert set(error) == {'code', 'message', 'error', 'details'}
    if code:
        assert error['code'] == code
    api(FINISH, callback, status=400)
    assert snapshot(db) == before


def fail_audit(db, callback, kind):
    assert kind in ('oauth.register', 'oauth.resume')
    db.execute(f"""CREATE TRIGGER reject_invitation BEFORE INSERT ON audit_log
        WHEN json_extract(NEW.event,'$.kind')='{kind}' BEGIN SELECT RAISE(ABORT,'fixture'); END""")
    try:
        denied(db, callback, 500)
    finally:
        db.execute('DROP TRIGGER reject_invitation')


def check_application(db, admin):
    for token in (admin, oauth['STATIC']):
        api(START, GITHUB, token, 409)
    for history in (False, True):
        api(START, dict(GITHUB, history=history), status=400)
    for extra in (dict(username='admin'), dict(external_id='123'), dict(is_superadmin=True)):
        api(START, dict(GITHUB, **extra), status=422)

    stale = flow('github', 123)
    configure('github', admin)
    denied(db, stale, 409)
    assert stale['code'] in Forge.codes
    Forge.on_profile = lambda: configure('github', admin)
    racing = flow('github', 123)
    denied(db, racing, 409)
    assert Forge.on_profile is None and racing['code'] not in Forge.codes

    # Existing link, case-insensitive local user, organization, and repository owner.
    linked = flow('github', 201, intent='link', token=admin)
    assert api(FINISH, linked, admin) == {'token': None}
    member = api('admin/members', dict(username='Taken-user'), admin, 201)
    markers.append(member['initial_password'])
    api('organizations', dict(name='Team', slug='Taken-team'), admin, 201)
    api('repositories', dict(owner='Taken-owner', name='private', visibility='private'), admin, 201)
    for account in (201, 202, 203, 204):
        denied(db, flow('github', account), 409, code='oauth_registration_conflict')
    link, = api('external-identities', token=admin)['items']
    assert link['external_id'] == '201' and link['provider'] == 'github'
    print('Invitation gates, rotation during exchange and namespace collisions OK')


def check_stable_ids(db):
    for provider, account in [('github', 123), ('gitee', 456)]:
        denied(db, flow(provider, account, intent='login'), 403)
    # Both applications and invitations are active, but only on their own forge.
    for provider, account in [('gitee', 123), ('github', 456), ('github', 777)]:
        denied(db, flow(provider, account, 'invited-1'), 403, code='oauth_invitation_required')
    print('Invited login cannot create users; stable IDs are scoped to the provider OK')


def check_registration(db, provider, account, username):
    callback = flow(provider, account)
    api(FINISH, dict(callback, browser='another-tab'), status=400)
    api(FINISH, dict(callback, state='another-state'), status=400)
    api(FINISH, dict(callback, provider='github' if provider == 'gitee' else 'gitee'), status=400)
    api(FINISH, dict(callback, intent='login'), status=422)
    api(FINISH, callback, oauth['STATIC'], 400)
    assert callback['code'] in Forge.codes
    fail_audit(db, callback, 'oauth.register')
    before = snapshot(db)
    initial = session(flow(provider, account))
    user = identity(initial, username, True)
    created = snapshot(db)
    for table in ('users', 'auth_accounts', 'auth_sessions', 'oauth_links', 'oauth_registrations', 'audit'):
        assert len(created[table]) == len(before[table]) + 1, table
    assert created['organization_memberships'] == before['organization_memberships']
    assert not created['import_grants']
    for path in ('bootstrap', 'external-identities', 'git-tokens', 'import-authorizations', 'admin/oauth'):
        assert api(path, token=initial, status=403)['code'] == 'password_change_required'
    api(START, dict(provider=provider, intent='link'), initial, 403)
    api(START, dict(provider=provider, intent='import', history=False), initial, 403)
    credentials = dict(username=username, password=secrets.token_hex(24))
    markers.append(credentials['password'])
    api('auth/change-password', dict(credentials, username='renamed'), initial, 403)
    denied(db, flow(provider, account, intent='login'), 403)
    # The fixture returns the same login and email for an unrelated stable ID.
    for intent in ('login', 'register'):
        denied(db, flow(provider, 999, intent=intent), 403)
    logout(initial)
    fail_audit(db, flow(provider, account, 'interrupted'), 'oauth.resume')
    old = session(flow(provider, account, 'returning'))
    assert identity(old, username, True) == user
    resumed = session(flow(provider, account, 'renamed'))
    assert identity(resumed, username, True) == user
    assert api('auth/change-password', credentials, resumed)['must_change_password'] is False
    api('auth/me', token=old, status=401)
    assert identity(resumed, username, False) == user
    api('bootstrap', token=resumed)
    api('admin/oauth', token=resumed, status=403)
    api('admin/members', dict(username='another'), resumed, 403)
    api('repositories/Taken-owner/private/tree', token=resumed, status=403)
    assert not api('import-authorizations', token=resumed)['items']
    link, = api('external-identities', token=resumed)['items']
    assert (link['provider'], link['external_id'], link['login']) == (provider, str(account), 'renamed')
    assert link['aliases'] == (3 if provider == 'github' else 0)
    denied(db, flow(provider, account), 409, code='oauth_registration_conflict')
    logout(resumed)

    password_session = api('auth/login', credentials)['token']
    markers.append(password_session)
    assert identity(password_session, username, False) == user
    login = session(flow(provider, account, 'latest', intent='login'))
    assert identity(login, username, False) == user
    assert not api('import-authorizations', token=login)['items']
    grant = flow(provider, account, intent='import', token=login)
    api(FINISH, grant, password_session, 400)
    result = api(FINISH, grant, login)
    assert result['token'] is None and result['authorization']['external_id'] == str(account)
    assert api('import-authorizations', token=login)['items'] == [result['authorization']]
    assert not api('import-authorizations', token=password_session)['items']
    logout(login)
    assert not db.execute('SELECT 1 FROM import_grants').fetchall()
    link, = api('external-identities', token=password_session)['items']
    assert link['login'] == 'latest'
    api(f'external-identities/{provider}/unlink', dict(expected_revision=link['revision']), password_session)
    assert not api('external-identities', token=password_session)['items']
    denied(db, flow(provider, account), 409, code='oauth_registration_conflict')
    denied(db, flow(provider, account, intent='login'), 403)
    logout(password_session)
    local = api('auth/login', credentials)['token']
    markers.append(local)
    assert identity(local, username, False) == user
    logout(local)
    assert not db.execute('SELECT 1 FROM auth_sessions WHERE user_id=?', (user,)).fetchall()
    assert not db.execute('SELECT 1 FROM contributor_aliases WHERE provider=? AND external_id=?',
                          (provider, str(account))).fetchall()
    events = db.execute("""SELECT json_extract(event,'$.kind'),json_extract(event,'$.provider'),
        json_extract(event,'$.external_id') FROM audit_log WHERE json_extract(event,'$.actor')=?
        AND json_extract(event,'$.kind') IN ('oauth.register','oauth.resume','oauth.login') ORDER BY id""", (user,))
    assert events.fetchall() == [(kind, provider, str(account)) for kind in
                                 ('oauth.register', 'oauth.resume', 'oauth.resume', 'oauth.login')]
    print(provider, 'register, audit rollback, limited sessions, resume, password, login, import isolation and unlink OK')


def main():
    # The fixture's urllib requests go directly to loopback even on a host with a system proxy.
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    expires = int(time.time()) + 3600
    github = invitation('github', 123, 'invited-1', expires)
    for account, name in enumerate(('already-linked', 'taken-user', 'taken-team', 'taken-owner'), 201):
        github += invitation('github', account, name, expires)
    gitee = invitation('gitee', 456, 'invited-2', expires)
    with oauth['instance'](Forge, config_text=github, extra_secrets=markers) as (directory, admin, _):
        config = directory / 'fixture.toml'
        providers([])
        api(START, GITHUB, status=404)
        configure('gitee', admin)
        providers(['gitee'])
        api(START, GITEE, status=404)
        updated = configure('github', admin)
        providers(BOTH, ['github'])
        api('admin/oauth/github', dict(enabled=False, expected_revision=updated['revision']), admin)
        providers(['gitee'])
        api(START, GITHUB, status=404)
        configure('github', admin)

        # Start before expiry, then finish after it without restarting or changing the app.
        deadline = int(time.time()) + 12
        short = invitation('gitee', 789, 'short-lived', deadline)
        config.write_text(github + short, encoding='utf8')
        Forge.restart()
        providers(BOTH, BOTH)
        expiring = flow('gitee', 789)
        with closing(sqlite3.connect(directory / 'jewel.db', isolation_level=None)) as db:
            check_config(config, expires)
            check_application(db, admin)
            time.sleep(max(0, deadline + 0.1 - time.time()))
            providers(BOTH, ['github'])
            api(START, GITEE, status=404)
            denied(db, expiring, 403, code='oauth_invitation_required')
            config.write_text(github + gitee + short, encoding='utf8')
            Forge.restart()
            providers(BOTH, BOTH)
            denied(db, flow('gitee', 789), 403, code='oauth_invitation_required')
            check_stable_ids(db)
            check_registration(db, 'github', 123, 'invited-1')
            check_registration(db, 'gitee', 456, 'invited-2')

            # A new, free local name removes the namespace collision as a possible
            # explanation for rejection. Redemption must survive unlink and restart.
            config.write_text(invitation('github', 123, 'fresh-name', expires), encoding='utf8')
            Forge.restart()
            providers(BOTH, ['github'])
            denied(db, flow('github', 123), 409, code='oauth_registration_conflict')
            assert db.execute('SELECT count(*) FROM oauth_registrations').fetchone() == (2,)
            config.write_text('', encoding='utf8')
            Forge.restart()
            providers(BOTH)
            for body in (GITHUB, GITEE):
                api(START, body, status=404)
            assert api('auth/me', token=admin)['identity']['is_superadmin']
            logout(admin)
            assert not db.execute('SELECT 1 FROM auth_sessions').fetchall()
            assert not db.execute('PRAGMA foreign_key_check').fetchall()
            assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
        print('Expiry at callback, persistent redemption, session cleanup and SQLite integrity OK')


if __name__ == '__main__':
    main()
