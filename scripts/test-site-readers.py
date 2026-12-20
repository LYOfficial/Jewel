# SPDX-License-Identifier: GPL-3.0-or-later
"""Black-box deployment site disclosure on a disposable Jewel with real loopback TLS.

Run python -B scripts/test-site-readers.py with JEWEL_TEST_BINARY pointing at an
existing server binary. Requires the same dependencies as test-proxy-access.py.
"""
import base64
import json
import logging
import os
import runpy
import secrets
import signal
import socket
import sqlite3
import subprocess
import sys
import tempfile
import traceback
from contextlib import ExitStack, closing, contextmanager
from pathlib import Path
from uuid import UUID, uuid4

from nacl.bindings import crypto_aead_xchacha20poly1305_ietf_encrypt

from registry_fixture import keypair


fixture = runpy.run_path(str(Path(__file__).resolve().with_name('test-proxy-access.py')))
check, Failure = fixture['check'], fixture['Failure']
TLS, OTHER, UNLOADED, HTTP = (fixture[key] for key in ('TLS', 'A', 'B', 'D'))
DETAIL = 'deployments/deployment'
SITES = DETAIL + '/sites'


def seed(directory, master, ssh_port, target, host_key, private):
    context = fixture['seed'](directory, ssh_port, target, host_key, private, master)
    # A second trusted SNI on the very same deployment catches unfiltered reads.
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
                    '-subj', f'/CN={OTHER}', '-addext', f'subjectAltName=DNS:{OTHER}',
                    '-keyout', 'other.key', '-out', 'other.pem'], cwd=directory, check=True,
                   stdin=subprocess.DEVNULL, capture_output=True, timeout=20)
    cert = (directory / 'other.pem').read_text()
    context.load_verify_locations(cadata=cert)
    nonce = secrets.token_bytes(24)
    payload = json.dumps([cert, (directory / 'other.key').read_text()]).encode()
    sealed = nonce + crypto_aead_xchacha20poly1305_ietf_encrypt(payload, f'proxy:{OTHER}'.encode(), nonce, master)
    decoy = str(uuid4())
    with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
        db.execute('PRAGMA foreign_keys = ON')
        server, = db.execute("SELECT server_id FROM deployments WHERE id='deployment'").fetchone()
        db.execute("""INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed)
                      VALUES(?,'decoy','127.0.0.1',?,'deploy','deploy','local','ready',1)""", (decoy, ssh_port))
        db.execute("""INSERT INTO deployments(rowid,id,run_id,server_id,revision,state,health)
                      VALUES(0,'older','run',?,?,'succeeded','healthy')""", (server, 'c' * 40))
        # UNLOADED has plausible metadata, but the certificate belongs to OTHER.
        db.execute("""UPDATE proxy_hosts SET source='custom',certificate=?,expires=unixepoch()+85000
                      WHERE hostname IN (?,?)""", (sealed, OTHER, UNLOADED))
        routes = {host: (generation, expires) for host, generation, expires in
                  db.execute('SELECT hostname,generation,expires FROM proxy_hosts')}
    return context, server, decoy, routes


def configure(config, addresses, *readers):
    fixture['configure'](config, addresses, fixture['REVISED'])
    with config.open('a', encoding='utf-8') as stream:
        for user, host, generation in readers:
            stream.write(f'[[proxy.site_readers]]\nuser_id = "{user}"\nhostname = "{host}"\n'
                         f'generation = "{generation}"\n')


def query(port, token, path, expected=200, data=None):
    headers = {'Content-Type': 'application/json'}
    if token:
        headers['Authorization'] = 'Bearer ' + token
    body = None if data is None else json.dumps(data).encode()
    status, cache, payload = fixture['request'](port, '/api/v1/' + path, headers, body)
    check(status == expected, f'{path}: expected {expected}, got {status}')
    check(cache == 'private, no-store', 'cacheable deployment or proxy response')
    result = json.loads(payload)
    if status != 200 or (path.startswith('deployments/') and not path.endswith('/sites')):
        text = json.dumps(result).lower()
        check(not any(host in text for host in fixture['SITES']) and 'generation' not in text,
              'route disclosed outside site list')
        if status != 200:
            check(not {'items', 'site_reader', 'deployment_id', 'server_id', 'run_id', 'revision'} & result.keys(),
                  'denied request disclosed deployment data')
    return result


def grant(port, admin, server, user, *, deploy=False, operate=False):
    rights = dict(user_id=user, manage=False, operate=operate, can_use=False, deploy=deploy)
    headers = {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + admin}
    status, _, body = fixture['request'](port, f'/api/v1/servers/{server}/permissions', headers, json.dumps(rights).encode())
    check(status == 200 and json.loads(body) == rights, f'wrong grant receipt (HTTP {status})')


def exercise(directory, options, listener, addresses, master, static):
    config = directory / 'jewel.toml'
    port, proxy_port, https = addresses
    ssh_port = listener.getsockname()[1]
    target = next(p for p in range(8080, 8090) if p not in (*addresses, ssh_port))
    host_key = keypair()[1]
    private, client_key = keypair()
    configure(config, addresses)
    subprocess.run([fixture['JEWEL'], 'migrate'], **options, check=True, capture_output=True, timeout=30)
    context, server, decoy, routes = seed(directory, master, ssh_port, target, host_key, private)

    @contextmanager
    def serving():
        with fixture['serving'](options, port), ExitStack() as stack:
            peer = fixture['Peer'](stack, listener, host_key, client_key, target, proxy_port)
            yield peer
            peer.quiet()

    def listing(*hosts):
        return dict(deployment_id='deployment', run_id='run', server_id=server, revision='a' * 40,
                    items=[dict(hostname=host, expires=routes[host][1]) for host in sorted(hosts)])

    def member_read(allowed=False):
        detail = query(port, member, DETAIL)
        check(detail['run_id'] == 'run' and detail['server_id'] == server, 'wrong personal deployment')
        if allowed:
            check(detail.get('site_reader') is True, 'missing member site_reader')
            check(query(port, member, SITES) == listing(TLS), 'wrong member site or extra fields')
        else:
            check('site_reader' not in detail, 'ineligible detail advertised site_reader')
            query(port, member, SITES, 403)

    def admin_read(*hosts):
        check('site_reader' not in query(port, admin, DETAIL), 'admin received member hint')
        check(query(port, admin, SITES) == listing(*hosts), 'wrong administrator sites')

    def route_generation():
        rows = query(port, admin, 'proxy')['items']
        check(sorted(r['hostname'] for r in rows) == sorted(routes), 'admin missing proxy routes')
        generation, = (r['generation'] for r in rows if r['hostname'] == TLS)
        check(str(UUID(generation)) == generation, 'noncanonical route generation')
        return generation

    api = fixture['api']
    with serving() as peer:
        admin, member = fixture['sessions'](directory, port)
        user = api(port, 'auth/me', member)['identity']['user']['id']
        # Create the account first: existing repository namespaces are reserved.
        with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
            db.execute("UPDATE repositories SET owner='reader' WHERE id='repo'")
        invitation = api(port, 'admin/members', admin, dict(username='observer'), 201)
        observer = api(port, 'auth/login', data=dict(username='observer', password=invitation['initial_password']))['token']
        api(port, 'auth/change-password', observer, dict(username='observer', password=secrets.token_hex(24)))
        outsider = api(port, 'auth/me', observer)['identity']['user']['id']
        grant(port, admin, server, user, deploy=True)
        grant(port, admin, server, outsider, deploy=True, operate=True)
        grant(port, admin, decoy, user, deploy=True)
        original = route_generation()
        check(original == routes[TLS][0], 'unexpected initial generation')
        admin_read(TLS, OTHER)
        member_read()
        peer.quiet()
        peer.allowed(TLS, tls=(https, context))

    approved = (user, TLS, original)
    for invalid in [(approved, approved), ((UUID(user).hex, TLS, original),),
                    ((user, TLS, UUID(original).hex),), ((user, '*.example.test', original),)]:
        configure(config, addresses, *invalid)
        bad = subprocess.run([fixture['JEWEL'], 'serve'], **options, capture_output=True, timeout=8)
        check(bad.returncode == 1 and b'site_readers' in bad.stderr, 'missing invalid reader diagnostic')
        check(not any(value.encode() in bad.stdout + bad.stderr for row in invalid for value in row),
              'invalid configuration echoed reader fields')

    # The observer has all server rights needed here, and an exact site grant,
    # but does not own the run. The owner has no complete, loaded TLS match.
    configure(config, addresses, (outsider, TLS, original), (user, OTHER, original), (user, HTTP, routes[HTTP][0]))
    with serving():
        admin_read(TLS, OTHER)
        member_read()
        redacted = query(port, observer, DETAIL)
        check(redacted['run_id'] is None and 'site_reader' not in redacted, 'foreign run disclosed')
        query(port, observer, SITES, 403)

    configure(config, addresses, approved)
    with serving() as peer:
        # Verify both SNI certificates on loopback; only the intentional app GET
        # may reach SSH. Keep that transport warm while exercising the API.
        with socket.create_connection(('::1', https), timeout=8) as client, context.wrap_socket(
                client, server_hostname=OTHER) as tls:
            check(tls.getpeercert(), 'missing sibling TLS certificate')
        peer.allowed(TLS, tls=(https, context))
        admin_read(TLS, OTHER)
        member_read(True)
        check('site_reader' not in query(port, static, DETAIL), 'static token received member hint')
        query(port, static, SITES, 403)
        query(port, None, SITES, 401)
        query(port, member, 'deployments/missing/sites', 403)
        query(port, member, 'deployments/older/sites', 403)
        check('site_reader' not in query(port, member, 'deployments/older'), 'hint on older deployment')
        query(port, admin, 'deployments/older/sites', 404)
        query(port, member, 'proxy', 403)
        query(port, member, DETAIL + '/expose', 403)
        query(port, member, 'proxy', 403, dict(hostname=HTTP, deployment_id='deployment', port=target, source='none'))
        query(port, member, 'proxy/' + TLS, 403, dict(action='disable', generation=original))
        check(route_generation() == original, 'member changed route')

        # Keep deploy on the decoy machine throughout revocation on this one.
        grant(port, admin, server, user, operate=True)
        member_read()
        grant(port, admin, server, user)
        query(port, member, SITES, 403)
        query(port, member, DETAIL, 404)
        grant(port, admin, server, user, deploy=True)
        member_read(True)
        peer.quiet()

        query(port, admin, 'proxy/' + TLS, data=dict(action='disable', generation=original))
        disabled = route_generation()
        check(disabled != original, 'disable reused generation')
        admin_read(OTHER)
        member_read()
        query(port, admin, 'proxy/' + TLS, data=dict(action='enable', generation=disabled))
        renewed = route_generation()
        check(renewed not in (disabled, original), 'enable reused generation')
        admin_read(TLS, OTHER)
        member_read()

    with serving():
        admin_read(TLS, OTHER)
        member_read()  # Old authorization must remain stale across a restart.

    configure(config, addresses, (user, TLS, renewed))
    with serving():
        member_read(True)
        admin_read(TLS, OTHER)
        # Change only the disposable database, leaving the live TLS engine warm.
        # Neither stale stored expiry nor a superseded release can be trusted.
        with closing(sqlite3.connect(directory / 'jewel.db')) as db:
            db.execute('PRAGMA foreign_keys = ON')
            with db:
                db.execute('UPDATE proxy_hosts SET expires=unixepoch()-1 WHERE hostname=?', (TLS,))
            member_read()
            admin_read(OTHER)
            with db:
                db.execute('UPDATE proxy_hosts SET expires=? WHERE hostname=?', (routes[TLS][1], TLS))
            member_read(True)
            with db:
                db.execute("UPDATE runs SET state='NeedsHuman' WHERE id='run'")
            member_read()
            query(port, admin, SITES, 404)
            with db:
                db.execute("UPDATE runs SET state='Succeeded' WHERE id='run'")
                db.execute("UPDATE run_releases SET phase='inspection' WHERE run_id='run'")
            member_read()
            query(port, admin, SITES, 404)
            with db:
                db.execute("UPDATE run_releases SET phase='finished' WHERE run_id='run'")
            member_read(True)
            with db:
                db.execute("""INSERT INTO deployments(id,run_id,server_id,revision,state,health)
                              VALUES('newer','run',?,?,'succeeded','healthy')""", (server, 'd' * 40))
            member_read()
            query(port, admin, SITES, 404)
            query(port, member, 'deployments/newer/sites', 403)
            with db:
                db.execute("DELETE FROM deployments WHERE id='newer'")
            member_read(True)

    configure(config, addresses)
    with serving():
        admin_read(TLS, OTHER)
        member_read()

    # A nonempty blob and future stored expiry alone cannot establish loaded TLS.
    configure(config, addresses, (user, UNLOADED, routes[UNLOADED][0]))
    with serving():
        admin_read(TLS, OTHER)
        member_read()

    configure(config, addresses, (user, TLS, renewed))
    with serving():
        member_read(True)
        status, _, _ = fixture['request'](port, '/api/v1/auth/logout', {'Authorization': 'Bearer ' + member}, b'')
        check(status == 204, 'logout failed')
        query(port, member, SITES, 401)
        query(port, member, DETAIL, 401)


def main():
    signal.signal(signal.SIGTERM, fixture['interrupted'])
    logging.getLogger('paramiko').addHandler(logging.NullHandler())
    with tempfile.TemporaryDirectory(prefix='jewel-site-readers-') as tmp, socket.socket() as listener:
        directory = Path(tmp).resolve()
        master, static = secrets.token_bytes(32), secrets.token_hex(32)
        env = {k: v for k, v in os.environ.items() if k.upper() in {'PATH', 'SYSTEMROOT', 'WINDIR', 'PATHEXT', 'COMSPEC'}}
        env.update(JEWEL_CONFIG=str(directory / 'jewel.toml'), JEWEL_DATA_DIR=str(directory), JEWEL_API_TOKEN=static,
                   JEWEL_MASTER_KEY=base64.b64encode(master).decode(), HOME=tmp, USERPROFILE=tmp, TEMP=tmp, TMP=tmp, TMPDIR=tmp)
        options = dict(env=env, cwd=directory, stdin=subprocess.DEVNULL)
        listener.bind((fixture['LOCAL'], 0))
        listener.listen(4)
        listener.settimeout(6)
        exercise(directory, options, listener, fixture['ports'](), master, static)
    print('Site readers: exact personal deployment, two TLS sites, private responses, admin and member boundaries OK')
    print('Revocation, generation changes, restart, reauthorization, expiry, supersession and no extra SSH traffic OK')


if __name__ == '__main__':
    try:
        main()
    except Exception as exc:
        lines = [str(f.lineno) for f in traceback.extract_tb(exc.__traceback__) if f.filename == __file__]
        label = str(exc) if isinstance(exc, Failure) else type(exc).__name__
        sys.exit(f'Site readers failed: {label} (script lines {", ".join(lines)})')
