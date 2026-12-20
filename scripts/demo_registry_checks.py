# SPDX-License-Identifier: GPL-3.0-or-later
"""Black-box credential and digest-pull checks for the disposable Compose demo."""
from contextlib import closing
from http.client import HTTPConnection, HTTPException
import json
import os
import re
import subprocess
from uuid import uuid4


CATALOG = 'admin/registries'
PULLS = 'admin/registry-pulls'
HEX = re.compile('[0-9a-f]{64}')


def _require(condition, reason):
    if not condition:
        raise RuntimeError('Registry demo: ' + reason)


def _compose(*args):
    try:
        result = subprocess.run(['docker', 'compose', *args], stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=15, check=True)
        return result.stdout.decode().strip()
    except (OSError, subprocess.SubprocessError, UnicodeError):
        raise RuntimeError('Registry demo: Compose command failed') from None


def _image(*args):
    return _compose('exec', '-T', 'demo-engine', 'docker', 'image', *args)


def _inventory():
    # A failed Engine connection must never count as evidence of a cache miss.
    rows = _image('ls', '--all', '--digests', '--no-trunc', '--format',
                  '{{.ID}} {{.Repository}} {{.Digest}} {{.Tag}}').splitlines()
    result = sorted(tuple(row.split()) for row in rows)
    _require(result and all(len(row) == 4 and re.fullmatch('sha256:[0-9a-f]{64}', row[0])
                            for row in result), 'invalid demo Engine inventory')
    return result


def _remove(reference, image_id, before):
    # Only an untagged, previously absent image with this one exact reference
    # may be removed. Never remove by ID, force removal or prune parents.
    current = _inventory()
    _require([row for row in current if row[0] != image_id] == before and len(current) == len(before) + 1,
             'refusing cleanup after an unexpected inventory change')
    try:
        item, = json.loads(_image('inspect', reference))
        matches = (item['Id'] == image_id and item['RepoDigests'] == [reference]
                   and item['RepoTags'] in ([], None))
    except (ValueError, KeyError, TypeError):
        raise RuntimeError('Registry demo: invalid image inspection') from None
    _require(matches, 'refusing to remove a mismatched or shared image')
    _image('rm', '--no-prune', reference)
    _require(_inventory() == before, 'image cleanup did not restore the original inventory')


def exercise(base: str, session: str, server_id: str, repository: str, digest: str,
             image_id: str, username: str, secret: str, *, offline=()) -> tuple[dict, ...]:
    project = os.environ.get('COMPOSE_PROJECT_NAME', '')
    _require(re.fullmatch('jewel-e2e-[0-9a-f]{20}', project), 'invalid disposable project')
    match = re.fullmatch(r'http://127\.0\.0\.1:([1-9][0-9]{0,4})', base)
    _require(match and int(match[1]) <= 65535, 'expected an explicit loopback port')
    port = int(match[1])
    bind = f'127.0.0.1:{port}'
    _require(os.getenv('JEWEL_HTTP_BIND', bind) == bind == _compose('port', 'jewel', '3000'),
             'controller port mismatch')
    _require(re.fullmatch(r'[a-z0-9][a-z0-9.-]*\.[a-z0-9-]+(?:/[a-z0-9]+(?:[._-][a-z0-9]+)*){2,}', repository)
             and len(repository) <= 255, 'invalid repository')
    _require(digest != image_id and all(re.fullmatch('sha256:[0-9a-f]{64}', value)
                                        for value in (digest, image_id)), 'invalid fixture digests')
    _require(session and username and secret, 'missing credentials')
    reference = repository + '@' + digest
    before = _inventory()
    _require(all(ident != image_id and (repo, manifest) != (repository, digest)
                 for ident, repo, manifest, _ in before), 'fixture already cached')

    def api(path, body=None, status=200):
        # Direct connection: never honor proxy settings or follow redirects.
        headers = {'Authorization': 'Bearer ' + session, 'Content-Type': 'application/json'}
        payload = None if body is None else json.dumps(body).encode()
        timeout = 45 if body is not None and path.startswith(PULLS) else 10
        try:
            with closing(HTTPConnection('127.0.0.1', port, timeout=timeout)) as http:
                http.request('GET' if body is None else 'POST', '/api/v1/' + path, payload, headers)
                with http.getresponse() as response:
                    _require(response.headers.get_content_type() == 'application/json', 'non-JSON response')
                    if path.startswith((CATALOG, PULLS)):
                        _require(response.getheader('Cache-Control') == 'private, no-store', 'cacheable receipt')
                    data = response.read(262145)
                    _require(len(data) <= 262144 and response.length in (0, None), 'invalid response length')
                    result = json.loads(data)
                    _require(isinstance(result, dict), 'invalid response object')
                    text = json.dumps(result)
                    _require(not any(json.dumps(value)[1:-1] in text for value in (username, secret, session)),
                             'credential in response')
                    _require(response.status == status, f'unexpected HTTP status {response.status}, expected {status}')
                    if status != 200:
                        code = {404: 'record_not_found', 409: 'registry_pull_changed'}[status]
                        _require(result.get('code') == code and result.get('details') == {'http_status': status},
                                 'incorrect rejection receipt')
                    return result
        except (OSError, HTTPException, ValueError, RecursionError):
            raise RuntimeError('Registry demo: HTTP receipt unavailable') from None

    def write(path, body, read_path, status=200, read_status=200):
        # Even a broken HTTP reply may follow a commit. Always read back first;
        # fail closed on uncertainty, before any deliberate replay test.
        try:
            reply = api(path, body, status)
        finally:
            observed = api(read_path, status=read_status)
        if status == 200:
            _require(reply == observed, 'write and durable receipt disagree')
        return observed

    identity = api('auth/me').get('identity')
    _require(identity and identity.get('is_superadmin') is True and identity.get('must_change_password') is False,
             'expected the original administrator session')
    actor = identity['user']['id']
    initial = api(CATALOG)
    _require(initial == dict(revision=initial['revision'], last_operation=None, items=[])
             and HEX.fullmatch(initial['revision']), 'expected a fresh credential catalog')
    _require(api(PULLS) == dict(targets=[], items=[]), 'unexpected existing pulls or targets')

    def change(previous, password=None):
        operation = str(uuid4())
        body = dict(action='remove' if password is None else 'save', repository=repository,
                    operation_id=operation, expected_revision=previous['revision'])
        if password is not None:
            body.update(username=username, secret=password)
        catalog = write(CATALOG, body, CATALOG)
        _require(set(catalog) == {'last_operation', 'revision', 'items'} and catalog['last_operation'] == operation
                 and HEX.fullmatch(catalog['revision']) and catalog['revision'] != previous['revision'],
                 'credential change was not committed')
        if password is None:
            _require(catalog['items'] == [], 'credential still present')
        else:
            item, = catalog['items']
            _require(set(item) == {'repository', 'version', 'updated_at'} and item['repository'] == repository
                     and HEX.fullmatch(item['version']) and item['updated_at'], 'invalid credential metadata')
        return catalog

    def reject(catalog, version):
        operation = str(uuid4())
        body = dict(operation_id=operation, server_id=server_id, repository=repository, digest=digest,
                    version=version, revision=catalog['revision'], confirm=True)
        write(PULLS, body, PULLS + '/' + operation, 409, 404)

    cleanup_started = False

    def pull(catalog, state, manifest=digest, config=image_id, *, retain=False):
        nonlocal cleanup_started
        targets = api(PULLS)['targets']
        _require(len(targets) == 1 and targets[0]['server_id'] == server_id
                 and targets[0]['repository'] == repository, 'wrong authorized deployment target')
        operation = str(uuid4())
        detail = PULLS + '/' + operation
        pin = dict(operation_id=operation, server_id=server_id, repository=repository,
                   digest=manifest, version=catalog['items'][0]['version'])
        body = dict(pin, revision=catalog['revision'], confirm=True)
        receipt = write(PULLS, body, detail)
        created = receipt['created_at']
        if receipt.get('state') == 'pending':
            _require(receipt == dict(pin, state='pending', image_id=None, created_at=created),
                     'pending pull identity mismatch')
            receipt = write(detail + '/check', {}, detail)
        expected = dict(pin, state=state, image_id=config if state == 'verified' else None, created_at=created)
        _require(created and receipt == expected, 'expected a ' + state + ' pull with exact evidence')
        if retain:
            _require(state == 'verified', 'unverified offline image')
            item, = json.loads(_image('inspect', repository + '@' + manifest))
            _require(item['Id'] == config and item['RepoDigests'] == [repository + '@' + manifest],
                     'offline cache identity mismatch')
            return receipt
        if state == 'verified':
            # Evict before replay: an unintended second pull cannot hide behind a cache hit.
            cleanup_started = True
            _remove(reference, image_id, before)
        else:
            _require(_inventory() == before, 'failed pull populated the cache')
        _require(write(detail + '/check', {}, detail) == receipt, 'terminal check changed the receipt')
        _require(write(PULLS, body, detail, 409) == receipt, 'replay changed the receipt')
        _require(api(CATALOG) == catalog and _inventory() == before, 'replay changed catalog or cache')
        return receipt

    try:
        wrong = change(initial, 'wrong-' + secret)
        failed = pull(wrong, 'failed')
        correct = change(wrong, secret)
        version = correct['items'][0]['version']
        _require(version != failed['version'], 'rotation reused the credential version')
        reject(correct, failed['version'])
        _require(_inventory() == before, 'old version populated the cache')
        verified = pull(correct, 'verified')
        retained = []
        snapshots = [before]
        for manifest, config in offline:
            _require(all(row[0] != config for row in snapshots[-1]), 'offline image already present')
            retained.append(pull(correct, 'verified', manifest, config, retain=True))
            snapshots.append(_inventory())
            _require([row for row in snapshots[-1] if row[0] != config] == snapshots[-2]
                     and len(snapshots[-1]) == len(snapshots[-2]) + 1, 'unexpected offline inventory')
        removed = change(correct)
        reject(removed, version)
        history = [*reversed(retained), verified, failed]
        _require(api(CATALOG) == removed and api(PULLS) == dict(targets=[], items=history),
                 'revocation changed history or left a target')
        for receipt in history:
            detail = PULLS + '/' + receipt['operation_id']
            _require(api(detail) == receipt and write(detail + '/check', {}, detail) == receipt,
                     'historical receipt changed after revocation')

        events = api('admin/audit/search', dict(q='registry.'))['items']
        _require(len(events) == 7 + 2 * len(retained), 'missing or duplicate registry audit events')
        key = events[0]['resource_id']
        good, bad = verified['operation_id'], failed['operation_id']
        expected = [('removed', key), ('pull_verified', good), ('pull_admitted', good), ('rotated', key),
                    ('pull_failed', bad), ('pull_admitted', bad), ('created', key)]
        for receipt in retained:
            expected[1:1] = [(event, receipt['operation_id']) for event in ('pull_verified', 'pull_admitted')]
        _require(key and len({key, good, bad}) == 3 and
                 [(e['event'], e['resource_id'], e['actor']) for e in events] ==
                 [('registry.' + name, ident, actor) for name, ident in expected], 'audit trail mismatch')
        _require(_inventory() == snapshots[-1], 'unexpected cache change after revocation')
        return failed, verified, *retained
    finally:
        # The enclosing lease owns recovery after an uncertain removal. Never
        # repeat a destructive command, even if the first invocation timed out.
        if not cleanup_started and _inventory() != before:
            _remove(reference, image_id, before)
