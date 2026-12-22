# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise a separate, networkless Docker Engine over deployment SSH."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import Request, urlopen

from demo_receipts import CONTAINER_HISTORY_OK
from remote_contract import ENGINE, RemoteContract


def compose(*args, data=None):
    return subprocess.check_output(['docker', 'compose', *args], input=data, timeout=45).decode().strip()


def docker(*args):
    return compose('exec', '-T', 'demo-engine', 'docker', *args)


def preview_in_browser(base, deploy, session, old, app, item):
    from playwright.sync_api import expect, sync_playwright

    assert urlsplit(base).hostname in ('127.0.0.1', 'localhost', '::1')
    m = json.loads((Path(__file__).resolve().parents[1] / 'web/src/i18n/zh-CN.json').read_text(encoding='utf8'))
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=os.getenv('JEWEL_E2E_BROWSER_CHANNEL'))
        try:
            page = browser.new_page(locale='zh-CN', viewport=dict(width=390, height=844))
            page.goto(base)
            page.locator('[autocomplete=current-password]').wait_for()
            page.evaluate("token => localStorage.setItem('jewel_token',token)", session)
            page.reload()
            page.locator('aside nav').wait_for(state='attached')
            page.goto(base + '/#/servers/' + deploy + '/engine')
            expect(page.get_by_text(m['engineStorageScope'], exact=True)).to_be_visible(timeout=25000)
            page.get_by_role('button', name=m['containers'], exact=True).click()
            page.get_by_role('button', name=m['viewNamed'].format('health'), exact=True).click(timeout=20000)
            dialog = page.get_by_role('dialog')
            expect(dialog.locator('pre')).to_contain_text('service started', timeout=20000)
            path = f'{base}/api/v1/servers/{deploy}/containers/{app}/stats-history'
            for selector in ('[data-container-history-tab]', '[data-container-history-refresh]'):
                with page.expect_response(path, timeout=15000) as response:
                    dialog.locator(selector).click()
                assert response.value.status == 200 and response.value.json()['items'] == [item]
                row = dialog.locator('[data-container-sample]')
                expect(row).to_have_count(1)
                expect(row.locator('time')).to_have_text(item['sampled_at'] + ' UTC')
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            dialog.get_by_role('button', name=m['close'], exact=True).click()
            expect(dialog).to_have_count(0)
            print('Container metrics Chromium: restarted container and refreshed sample matched Engine OK')
            page.get_by_role('button', name=m['portAudit'], exact=True).click()
            expect(page.get_by_text(m['listenerScope'], exact=True)).to_be_visible(timeout=20000)
            expect(page.locator('code').filter(has_text='0.0.0.0:22')).to_be_visible()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            page.get_by_role('button', name=m['images'], exact=True).click()
            page.get_by_role('spinbutton').fill('1')
            preview = page.get_by_role('button', name=m['previewCleanup'], exact=True)
            preview.click()
            expect(page.get_by_text(m['desktopCleanup'])).to_be_visible(timeout=20000)
            expect(page.get_by_role('status').filter(has_text=old)).to_be_visible()
            confirm = page.get_by_role('button', name=m['confirmCleanup'])
            expect(confirm).to_be_hidden()
            assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
            page.set_viewport_size(dict(width=1440, height=900))
            page.get_by_role('spinbutton').fill('2')
            expect(confirm).to_be_hidden()
            page.get_by_role('spinbutton').fill('1')
            preview.click()
            expect(confirm).to_be_visible(timeout=20000)
            confirm.click()
            expect(page.get_by_text(m['removedImages'].format(1), exact=True)).to_be_visible(timeout=20000)
            print('Chromium: real Docker storage, mobile dry run and desktop cleanup OK')
        finally:
            browser.close()


def main(base, deploy, worker, revision):
    session = sys.stdin.readline().strip()
    contract = RemoteContract(base, session)

    def api(method, *, server=deploy, token=session, expected=200, **params):
        body = dict(method=method, **params)
        req = Request(f'{base}/api/v1/servers/{server}/docker', json.dumps(body).encode(),
                      {'Content-Type': 'application/json', 'Authorization': f'Bearer {token}'})
        try:
            with urlopen(req, timeout=35) as response:
                assert response.status == expected, (method, response.status)
                if method == 'listeners':
                    assert response.headers.get('Cache-Control') == 'no-store'
                if method == 'stats':
                    assert response.headers.get('Cache-Control') == 'private, no-store'
                result = json.load(response)
                contract.check('docker', body, response.status, result)
                return result['docker']
        except HTTPError as exc:
            with exc:
                assert exc.code == expected, (method, exc.code)
                contract.check('docker', body, exc.code, json.load(exc))

    for service in ('jewel', 'sshd-worker'):
        compose('exec', '-T', service, 'test', '!', '-S', '/var/run/docker.sock')
    api('ps', token=os.environ['JEWEL_API_TOKEN'], expected=403)
    api('df', token=os.environ['JEWEL_API_TOKEN'], expected=403)
    api('listeners', token=os.environ['JEWEL_API_TOKEN'], expected=403)
    api('listeners', server=worker, expected=409)
    listeners = api('listeners')
    assert listeners['complete'] and any(i['address'].endswith(':22') for i in listeners['items']), listeners
    assert all(not i['address'].endswith(':8080') for i in listeners['items'])
    assert all(set(i) == {'protocol', 'address', 'container', 'pid'} for i in listeners['items'])
    api('df', server=worker, expected=409)
    api('ps', server=worker, expected=409)
    assert api('info')['rootless'] is False
    source = 'python:3.11-slim'
    original = docker('create', '--network=none', '--name', 'external', source)
    archive = subprocess.check_output(['docker', 'compose', 'exec', '-T', 'jewel', 'git', '-C',
                                       '/data/repos/acme/e2e-api.git', 'archive', revision, 'health.py'], timeout=20)
    compose('exec', '-T', 'demo-engine', 'docker', 'cp', '-', 'external:/', data=archive)
    labels = ['managed=true', 'repo=acme/e2e-api', 'env=demo']

    def image(sha, pin=False, repo='demo'):
        flags = []
        for label in labels + ['deployment=' + sha[:10], 'revision=' + sha, 'pinned=' + str(pin).lower()]:
            flags.extend(['--change', 'LABEL io.jewel.' + label])
        return docker('commit', *flags, 'external', repo + ':' + sha)

    protected = image(revision)
    pinned = image('1' * 40, True)
    time.sleep(1.1)  # Keep old newer than the pinned fixtures, even at second resolution.
    old = image('2' * 40)
    time.sleep(1.1)  # Docker image creation timestamps have second resolution.
    live = image('3' * 40)
    rebuilt = image('3' * 40, repo='rebuilt')
    app = docker('run', '-d', '--name', 'health', '--network=none', '-e', 'DEMO_KEY=private-value', live,
                 'python', '-u', '-c', 'print("service started\\ndemo-secret\\npassword=hidden"); import runpy; runpy.run_path("/health.py",run_name="__main__")')
    hidden = docker('create', '--network=none', '--label', 'io.jewel.sandbox=true', source)
    volume = docker('volume', 'create')
    usage = api('df')
    assert set(usage) == {'image_bytes', 'unreferenced_images', 'volume_bytes', 'writable_bytes', 'build_cache'}
    assert usage['image_bytes'] > 0 and usage['unreferenced_images'] >= 3
    assert usage['volume_bytes'] == 0 and usage['writable_bytes'] >= 0
    assert usage['build_cache'] == dict(bytes=0, idle_bytes=0)
    # The nested Engine only starts in step 14. Sample it over the same SSH
    # capability path used by scheduled probes and compare with the full df.
    headers = {'Content-Type': 'application/json', 'Authorization': f'Bearer {session}'}
    endpoint = f'{base}/api/v1/servers/{deploy}/probe'
    for attempt in range(3):
        try:
            with urlopen(Request(endpoint, b'{}', headers), timeout=45) as response:
                receipt = json.load(response)
                contract.check('probe', {}, response.status, receipt)
                sample = receipt['node']
            break
        except HTTPError as exc:
            if exc.code != 429 or attempt == 2:
                raise
            time.sleep(1)
    assert sample['build_cache'] == usage['build_cache']
    with urlopen(Request(endpoint + '-history', headers=headers), timeout=10) as response:
        assert json.load(response)['items'][0]['build_cache'] == usage['build_cache']
    print('Engine: aggregate disk usage, SSH cache probe and persisted empty cache OK')
    items = {c['id']: c for c in api('ps')['items']}
    assert set(items) == {app, original} and not items[original]['owner']
    assert items[app]['owner']['repo'] == 'acme/e2e-api'
    api('inspect', resource=hidden, expected=403)
    api('rm', resource=original, confirmation='external', expected=403)
    api('rm', resource=original, confirmation='external', managed=True, expected=422)
    api('restart', resource=app, confirmation='other', expected=409)
    before = api('inspect', resource=app)
    assert 'DEMO_KEY' in before['env_names'] and 'private-value' not in str(before)
    log = api('logs', resource=app)['logs']
    assert 'service started' in log and 'hidden' not in log and 'demo-secret' not in log and log.count('[REDACTED]') == 2

    def history(container):
        url = f'{base}/api/v1/servers/{deploy}/containers/{container}/stats-history'
        with urlopen(Request(url, headers={'Authorization': f'Bearer {session}'}), timeout=10) as response:
            assert response.status == 200 and response.headers.get('Cache-Control') == 'private, no-store'
            body = json.load(response)
            assert body == dict(server_id=deploy, container_id=container, items=body['items'])
            return body['items']

    assert history(app) == []
    stats = api('stats', resource=app)
    assert stats['memory'] and stats['memory'] > 0 and stats['cpu'] is not None and stats['rx'] >= 0, stats
    api('restart', resource=app, confirmation='health')
    after = api('inspect', resource=app)
    assert before['started_at'] != after['started_at'] and after['state'] == 'running'
    item, = history(app)
    time.strptime(item['sampled_at'], '%Y-%m-%d %H:%M:%S')
    assert set(item) == {'sampled_at', 'stats'} and item['stats'] == stats
    assert history(original) == [] and history(app) == [item]
    print(CONTAINER_HISTORY_OK, flush=True)
    assert 'ok' in docker('exec', app, 'python', '-c', 'from urllib.request import urlopen;print(urlopen("http://127.0.0.1:8080/healthz").read())')
    assert not any(i['reclaimable'] for i in api('images.ls')['items'])
    # Two builds of the latest revision must not evict the preceding one.
    assert not any(i['reclaimable'] for i in api('images.prune', keep=2)['items'])
    plan = api('images.prune', keep=1)
    assert {i['id'] for i in plan['items'] if i['reclaimable']} == {old}, plan
    assert {i['id'] for i in plan['items'] if i['pinned']} == {protected, pinned}
    api('images.prune', keep=2, confirmation=plan['preview'], expected=409)
    assert docker('image', 'inspect', '--format', '{{.Id}}', old) == old
    if os.getenv('JEWEL_E2E_BROWSER') == '1':
        preview_in_browser(base, deploy, session, old, app, item)
    else:
        result = api('images.prune', keep=1, confirmation=plan['preview'])
        assert result['removed'] == [old]
    assert docker('volume', 'inspect', '--format', '{{.Name}}', volume) == volume
    docker('volume', 'rm', volume)
    ids = {i['id'] for i in api('images.ls')['items']}
    assert old not in ids and {live, rebuilt, pinned, protected} <= ids
    contract.require(ENGINE | {'probe'})
    assert docker('inspect', '--format', '{{.Id}}', original) == original
    print('Engine: masked logs, CPU/memory, restart, unmanaged rejection, stale preview and rollback pins OK', stats)


if __name__ == '__main__':
    main(*sys.argv[1:])
