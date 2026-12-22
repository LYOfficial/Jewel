# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline Chrome acceptance for preparing a worker from the server card.

Requires JEWEL_TEST_BINARY with the current Web UI, OpenSSL, Playwright and
Chrome. Only disposable probe data and node/worker operations are simulated.
JEWEL_UI_SCREENSHOTS optionally saves masked server cards.
"""
import json
import os
import re
import runpy
import secrets
import select
import socket
import sqlite3
import threading
from contextlib import closing
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
SERVER = str(uuid4())
PIN = 'SHA256:' + 'D' * 42 + 'A'
NAME = 'local-runner'
PREPARE = '[data-prepare-worker]'
OFFLINE = '[data-node-offline]'
PACKAGES = 'worker_prepare_packages'
INTERRUPTIONS = ('node_transfer_interrupted', 'node_upload_incomplete')
LANGUAGES = ('zh-CN', 'zh-TW', 'en')
SIZES = ((1440, 900), (390, 844))
RELEASES = {'ubuntu_22_04': 'Ubuntu 22.04', 'ubuntu_24_04': 'Ubuntu 24.04', 'debian_12': 'Debian 12'}


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect from loopback Jewel')


class Receipt(BaseHTTPRequestHandler):
    """Flush admission first. The test releases the final JSON only after checking busy controls."""

    def log_message(self, *args):
        pass

    def do_POST(self):
        pending = self.server.pending.pop(self.path, None)
        if not pending or 'Authorization' in self.headers or 'Cookie' in self.headers:
            return self.send_error(400)
        release, envelope = pending
        self.rfile.read(int(self.headers['Content-Length']))
        self.send_response(202)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Cache-Control', 'private, no-store, no-transform')
        self.send_header('X-Accel-Buffering', 'no')
        self.send_header('Content-Encoding', 'identity')
        self.send_header('Access-Control-Allow-Origin', '*')
        self.end_headers()
        self.wfile.write(b'\n\n')
        self.wfile.flush()
        if release.wait(20):
            self.wfile.write(json.dumps(envelope).encode())


def sample(stage, distro=None):
    installed, ready = stage not in ('missing', 'unknown-sandbox'), stage == 'ready'
    node = dict(version='1.0.0', os='linux', arch='x86_64', hostname=NAME, parallelism=2,
                git=True, docker=False, podman=False, bubblewrap=installed, agent_sandbox=0,
                job_deadline=1, job_sandbox=int(ready), job_env_pipe=int(ready))
    if not ready:
        node['worker_checks'] = dict(root=True, bwrap=installed, prlimit=True, git=True, python='ready')
        if distro is not None:
            node['worker_checks']['release'] = distro
        if stage in ('blocked', 'size-supported', 'pipe-only'):
            node['worker_checks']['bwrap_size'] = stage == 'size-supported'
        if stage == 'pipe-only':
            node['job_sandbox'] = 1
        elif stage == 'unknown-sandbox':
            del node['job_sandbox']
    return dict(node=node, link=None)


def publish(db, stage, minute=0, distro=None):
    # Keep the sample times distinct even when all reads occur within one second.
    with db:
        db.execute('INSERT OR REPLACE INTO server_probes(server_id,last_probe,probed_at) VALUES(?,?,?)',
                   (SERVER, json.dumps(sample(stage, distro)), f'2026-01-01 12:{minute:02d}:00'))


def activate(control):
    expect(control).to_be_visible()
    expect(control).to_be_enabled()
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    page = control.page
    if page.viewport_size['width'] == 390:
        box = control.bounding_box()
        assert min(box['width'], box['height']) >= 44, box
        control.tap()
    else:
        assert control.evaluate('el => el.tabIndex >= 0')
        control.focus()
        expect(control).to_be_focused()
        page.keyboard.press('Enter')


def layout(card, lang, phase, *, capture=True):
    width = card.page.viewport_size['width']
    assert card.evaluate('''(el, width) => innerWidth === width && document.documentElement.scrollWidth <= width &&
        !document.body.innerText.includes(localStorage.jewel_token) &&
        [el, ...el.querySelectorAll('[data-prepare-worker], [data-node-resume], [data-node-offline], ' +
            'li, p:not(.truncate), [role=alert]')].every(node => {
            const box = node.getBoundingClientRect();
            return box.left >= -1 && box.right <= width + 1 && node.scrollWidth <= node.clientWidth + 1;
        })''', width), (lang, width, phase)
    if capture and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
        card.screenshot(path=Path(folder) / f'prepare-worker-{lang}-{width}-{phase}.png', animations='disabled',
                        mask=[card.locator('p').filter(has_text=PIN), card.get_by_text('root@127.0.0.1:')])


def exercise(page, db, sink, token, lang, *, manager=False, interruption=None):
    m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
    base = api.__globals__['base']
    bootstrap, pool = base + '/api/v1/bootstrap', base + '/api/v1/servers'
    endpoint = f'{pool}/{SERVER}/prepare-worker'
    update = f'{pool}/{SERVER}/node-update'
    hashes = dict(installed_sha256='a' * 64, bundled_sha256='b' * 64)
    comparison = dict(arch='x86_64', **hashes)
    width, height = page.viewport_size['width'], page.viewport_size['height']
    errors, posts, dialogs, reads, held = [], [], [], [], []
    calls = []
    destination = None
    accept = hold_read = False

    def guard(route):
        nonlocal destination
        req = route.request
        if req.method == 'GET' and req.url.startswith(base + '/'):
            if req.url == bootstrap:
                reads.append(req.method)
                if hold_read:
                    return held.append(route)
            return route.continue_()
        if req.method == 'POST' and req.url == endpoint:
            posts.append(req.method)
            if (destination and req.headers.get('authorization') == 'Bearer ' + token and
                    req.headers.get('x-jewel-node-receipt') == '1' and
                    req.headers.get('content-type') == 'application/json' and
                    re.fullmatch(r'\s*\{\s*"confirm"\s*:\s*true\s*\}\s*', req.post_data or '')):
                # Only a single admitted request can consume this URL. Never send credentials to the sink.
                url, destination = destination, None
                return route.continue_(url=url, headers={'content-type': 'text/plain'})
        errors.append('unexpected destination, write, duplicate or invalid request')
        route.abort()

    def confirm(dialog):
        dialogs.append((dialog.type, dialog.message))
        if accept:
            dialog.accept()
        else:
            dialog.dismiss()

    page.context.route('**/*', guard)
    page.context.route_web_socket('**/*', lambda ws: ws.close())
    page.on('pageerror', lambda _: errors.append('JavaScript error'))
    page.on('dialog', confirm)
    card = page.locator('#view .j-card').filter(has=page.get_by_role('heading', name=NAME, exact=True))
    prepare = card.locator(PREPARE)
    alert = card.get_by_role('alert')

    def button(key):
        return card.get_by_role('button', name=m[key], exact=True)

    check, apply, detect = map(button, ('checkNodeUpdate', 'applyNodeUpdate', 'checkCapabilities'))
    offline = card.locator(OFFLINE)

    def no_offline():
        expect(page.locator(OFFLINE)).to_have_count(0)
        expect(button('applyOfflineNode')).to_have_count(0)
        expect(card.get_by_text(m['offlineNodeHint'], exact=True)).to_have_count(0)

    def send(control, url, body, result, status=200, *, stream=None):
        # Each gesture authorizes one exact request. All retries and other writes hit guard().
        before = len(dialogs)

        def respond(route):
            req = route.request
            receipt = '1' if body.get('action') in ('apply', 'offline') else None
            if (req.method != 'POST' or req.headers.get('authorization') != 'Bearer ' + token or
                    (receipt and (not accept or len(dialogs) != before + 1)) or
                    req.headers.get('content-type') != 'application/json' or
                    json.dumps(req.post_data_json, sort_keys=True) != json.dumps(body, sort_keys=True) or
                    req.headers.get('x-jewel-node-receipt') != receipt):
                return route.fallback()
            calls.append(body.get('action', 'probe'))
            if stream:
                return route.continue_(url=stream, headers={'content-type': 'text/plain'})
            route.fulfill(status=status, json=result)

        page.route(url, respond, times=1)
        with page.expect_response(lambda r: r.request.method == 'POST') as response:
            activate(control)
        assert response.value.status == status
        return response.value

    def expand():
        expect(button('details')).to_be_enabled()
        expect(page.locator(PREPARE)).to_have_count(0)
        activate(button('details'))
        expect(card.get_by_text(m['noProbes'], exact=True)).to_be_visible()
        expect(button('checkCapabilities')).to_be_enabled()

    def refresh_probe(stage, minute, distro=None):
        publish(db, stage, minute, distro)
        with page.expect_response(pool) as current:
            page.evaluate("window.dispatchEvent(new Event('online'))")
        assert current.value.status == 200 and current.value.request.method == 'GET'
        updated, = current.value.json()['items']
        assert updated['last_probe'] == sample(stage, distro)
        return updated

    def check_release(stage, distro):
        jammy = card.get_by_text(m['nodeJammyPackageHint'], exact=True)
        if distro == 'ubuntu_22_04' and stage in ('missing', 'blocked'):
            expect(jammy).to_be_visible()
            expect(jammy).to_contain_text('0.6.1')
            expect(jammy).to_contain_text('--size')
        else:
            expect(jammy).to_have_count(0)
            expect(card.get_by_text('0.6.1')).to_have_count(0)
        # The warning also names Ubuntu 22.04. Require the localized host label independently.
        for code, label in RELEASES.items():
            name = card.get_by_text(m['nodeWorkerRelease'].format(label), exact=True)
            if code == distro:
                expect(name).to_be_visible()
            else:
                expect(name).to_have_count(0)
        if distro is None:
            expect(card.get_by_text(re.compile('Ubuntu|Debian'))).to_have_count(0)
        expect(card.get_by_text(re.compile('|'.join(RELEASES)))).to_have_count(0)

    def capabilities(stage, distro=None, *, locked=False):
        node = sample(stage, distro)['node']
        for label, flag in (('Bubblewrap', 'bubblewrap'), (m['nodeSandbox'], 'job_sandbox'),
                            (m['nodeDeadline'], 'job_deadline'), (m['nodeEnvPipe'], 'job_env_pipe')):
            badge = m['nodeDetected' if node.get(flag) else 'nodeNotDetected']
            expect(card.get_by_text(f'{label} · {badge}', exact=True)).to_be_visible()
        blocked = stage != 'ready'
        for key in ('nodeJobsBlocked', 'nodeRootHint'):
            expect(card.get_by_text(m[key], exact=True)).to_have_count(int(blocked))
        pipe_hint = card.get_by_text(m['nodePipeSandboxHint'], exact=True)
        expect(pipe_hint).to_have_count(int(blocked and stage != 'pipe-only'))
        expect(card.get_by_text(m['nodeRefreshHint'], exact=True)).to_have_count(int(stage == 'unknown-sandbox'))
        missing = m['nodeProgramHint'].format('/usr/bin/bwrap', 'Bubblewrap')
        expect(card.get_by_text(missing, exact=True)).to_have_count(int(stage in ('missing', 'unknown-sandbox')))
        size_hint = card.get_by_text(m['nodeBwrapSizeHint'], exact=True)
        policy_hint = card.get_by_text(m['nodePolicyHint'], exact=True)
        package_hint = card.get_by_text(m['nodeBwrapPackageHint'], exact=True)
        expect(package_hint).to_have_count(int(stage == 'blocked' and distro != 'ubuntu_22_04'))
        if stage == 'blocked':
            expect(size_hint).to_be_visible()
            expect(size_hint).to_contain_text('--size')
            expect(policy_hint).to_have_count(0)
        elif stage in ('size-supported', 'legacy'):
            expect(policy_hint).to_be_visible()
            expect(size_hint).to_have_count(0)
        else:
            expect(size_hint).to_have_count(0)
            expect(policy_hint).to_have_count(0)
        check_release(stage, distro)
        if blocked:
            expect(prepare).to_have_attribute('data-prepare-worker', SERVER)
            expect(prepare).to_have_accessible_name(m['prepareWorker'])
            if locked:
                expect(prepare).to_be_disabled()
            else:
                expect(prepare).to_be_enabled()
                expect(card.get_by_text(m['prepareWorkerHint'], exact=True)).to_be_visible()
        else:
            expect(prepare).to_have_count(0)

    def busy():
        expect(prepare).to_have_accessible_name(m['preparingWorker'])
        for control in (prepare, button('checkCapabilities'), button('checkNodeUpdate'), button('editServer')):
            expect(control).to_be_disabled()
        expect(alert).to_have_count(0)
        for key in ('workerPrepared', 'workerStillBlocked'):
            expect(card.get_by_text(m[key], exact=True)).to_have_count(0)

    publish(db, 'missing')
    with page.expect_response(bootstrap) as initial:
        page.goto(base + '/#/servers')
    snapshot = initial.value.json()
    identity = snapshot['identity']
    assert identity['user']['kind'] == 'human' and identity['is_superadmin'] is (not manager)
    row, = snapshot['servers']
    assert row['id'] == SERVER and row['host_key_fingerprint'] == PIN and row['host_key_confirmed'] == 1
    assert row['status'] == 'ready' and row['user'] == 'root' and row['last_probe'] == sample('missing')
    expect(page.locator('html')).to_have_attribute('lang', lang)
    expand()
    no_offline()
    if manager:
        assert row['role'] == 'worker' and row['permissions']['manage']
        expect(button('editServer')).to_be_enabled()
        expect(button('checkNodeUpdate')).to_be_enabled()
        expect(page.locator(PREPARE)).to_have_count(0)
        expect(card.get_by_text(m['prepareWorkerHint'], exact=True)).to_have_count(0)
        refresh_probe('missing', 1, 'ubuntu_22_04')
        check_release('missing', 'ubuntu_22_04')
        expect(page.locator(PREPARE)).to_have_count(0)
        expect(card.get_by_text(m['prepareWorkerHint'], exact=True)).to_have_count(0)
        layout(card, lang, 'worker-manager-jammy')
        assert not posts and not dialogs and not errors, errors
        print(f'{lang} {width}x{height}: worker manager can edit, preparation hidden, 0 POST')
        if lang == 'en' and width == 1440:
            send(check, update, dict(action='check'), comparison)
            for digest in hashes.values():
                expect(card.get_by_text(digest, exact=True)).to_be_visible()
            expect(apply).to_be_enabled()
            no_offline()
            expect(page.locator(PREPARE)).to_have_count(0)
            assert calls == ['check'] and not dialogs and not posts and not errors, errors
        return

    assert row['role'] == 'trusted'
    host = f"root@127.0.0.1:{row['port']}"
    prompt = m['confirmPrepareWorker'].format(host, PIN) + '\n\n' + m['prepareWorkerHint']
    assert all(word in prompt.lower() for word in (host, PIN.lower(), 'bubblewrap', 'util-linux', 'git', 'jewel-worker'))
    capabilities('missing')
    if interruption:
        probe = f'{pool}/{SERVER}/probe'
        prefix = dict(verified_bytes=262144, total_bytes=10452592)
        maximum = dict(verified_bytes=255 * 262144, total_bytes=67108864)
        verified = interruption == 'node_transfer_interrupted'
        confirmation = ('confirm', m['confirmNodeUpdate'].format(host))

        def resume_hint(info=None):
            expect(page.locator('[data-node-resume]')).to_have_count(int(info is not None))
            if info:
                hint = card.locator('[data-node-resume]')
                expect(hint).to_be_visible()
                expect(hint).to_have_text(m['nodeResumeVerified'].format(info['verified_bytes'], info['total_bytes']))
            # Require raw decimal bytes exactly once, and catch stale text outside the marked element.
            text = page.locator('body').inner_text()
            for value in (*prefix.values(), *maximum.values()):
                assert text.count(str(value)) == int(info is not None and value in info.values()), (lang, width, value)

        def locked(hint='prepareWorkerUpdate', *, expected_dialogs=None):
            expect(check).to_be_enabled()
            expect(detect).to_be_enabled()
            expect(apply).to_have_count(0)
            no_offline()
            resume_hint()
            expect(prepare).to_be_disabled()
            expect(card.get_by_text(m[hint], exact=True)).to_be_visible()
            expect(card.get_by_text(m['prepareWorkerHint'], exact=True)).to_have_count(0)
            if width == 1440:
                button('editServer').focus()
                page.keyboard.press('Tab')
                expect(check).to_be_focused()
            else:
                prepare.evaluate("el => el.scrollIntoView({block:'center'})")
                box = prepare.bounding_box()
                page.touchscreen.tap(box['x'] + box['width'] / 2, box['y'] + box['height'] / 2)
            assert dialogs == ([confirmation] * 2 if expected_dialogs is None else expected_dialogs)
            assert not posts and not errors, errors

        def manual_probe(stage):
            data = sample(stage)
            with page.expect_response(bootstrap) as refreshed:
                send(detect, probe, {}, dict(server=dict(row, last_probe=data), **data))
            assert refreshed.value.json()['servers'][0]['last_probe'] == sample('missing')
            expect(detect).to_be_enabled()
            expect(alert).to_have_count(0)
            resume_hint()

        def watch_lock():
            # Catch brief unlocks between the streamed receipt, bootstrap refresh and subsequent actions.
            return card.evaluate_handle('''(card, selector) => {
                let unlocked = false;
                const observer = new MutationObserver(() => {
                    if (card.querySelector(selector + ':enabled')) unlocked = true;
                });
                observer.observe(card, {subtree: true, childList: true, attributeFilter: ['disabled']});
                return () => { observer.disconnect(); return !unlocked; };
            }''', PREPARE)

        def stream_update(control, body, envelope, expected_dialogs, *, revisit=False):
            nonlocal accept
            release = threading.Event()
            path = '/' + str(uuid4())
            sink.pending[path] = release, envelope
            before = len(reads)
            try:
                accept = True
                admitted = send(control, update, body, envelope, 202, stream=f'http://127.0.0.1:{sink.server_port}{path}')
                accept = False
                assert admitted.headers['x-accel-buffering'] == 'no' and dialogs == expected_dialogs
                if revisit:
                    page.evaluate("location.hash = '#/runs'")
                    expect(card).to_have_count(0)
                    page.evaluate("location.hash = '#/servers'")
                    expect(button('editServer')).to_be_disabled()
                    activate(button('details'))
                expect(button('nodeUpdating')).to_be_disabled()
                expect(detect).to_be_disabled()
                expect(prepare).to_be_disabled()
                expect(apply).to_have_count(0)
                no_offline()
                resume_hint()
                assert len(reads) == before and not errors and not posts, errors
                with page.expect_response(bootstrap) as refreshed:
                    release.set()
                assert admitted.json() == envelope and refreshed.value.status == 200
            finally:
                accept = False
                release.set()
                sink.pending.pop(path, None)

        resume_hint()
        send(check, update, dict(action='check'), dict(comparison, resume=prefix) if verified else comparison)
        for digest in hashes.values():
            expect(card.get_by_text(digest, exact=True)).to_be_visible()
        resume_hint(prefix if verified else None)
        if verified:
            layout(card, lang, 'node-resume')
        expect(prepare).to_be_disabled()
        expect(card.get_by_text(m['prepareWorkerUpdate'], exact=True)).to_be_visible()
        lock = watch_lock()
        activate(apply)  # Cancel; the comparison remains usable, but consent is never retained.
        expect(apply).to_be_enabled()
        resume_hint(prefix if verified else None)
        if width == 1440:
            expect(apply).to_be_focused()
        assert dialogs == [confirmation] and calls == ['check'] and not errors and not posts, errors

        envelope = dict(status=502, body=dict(error=interruption))
        assert reads == ['GET']
        stream_update(apply, dict(action='apply', confirm=True, **hashes), envelope, [confirmation] * 2)
        assert calls == ['check', 'apply'] and reads == ['GET'] * 2 and not errors, errors
        expect(alert).to_have_text(m['errors'][interruption])
        locked()
        with page.expect_response(pool) as online:
            page.evaluate("window.dispatchEvent(new Event('online'))")
        assert online.value.status == 200 and online.value.request.method == 'GET'
        locked()
        layout(card, lang, interruption)
        manual_probe('blocked')
        capabilities('blocked', locked=True)
        locked()
        send(check, update, dict(action='check'), dict(error='node_binary_unavailable'), 503)
        expect(alert).to_have_text(m['errors']['node_binary_unavailable'])
        locked()
        send(check, update, dict(action='check'), dict(comparison, installed_sha256=hashes['bundled_sha256']))
        expect(card.get_by_text(m['nodeMatches'], exact=True)).to_be_visible()
        expect(alert).to_have_count(0)
        locked('prepareWorkerProbe')
        assert lock.evaluate('finish => finish()'), 'Preparation enabled before the post-comparison probe'
        lock.dispose()
        manual_probe('size-supported')
        capabilities('size-supported')
        expect(apply).to_have_count(0)
        if width == 1440:
            button('editServer').focus()
            page.keyboard.press('Tab')
            expect(prepare).to_be_focused()
        activate(prepare)  # Recovery still requires fresh explicit confirmation; dismiss it.
        expect(prepare).to_be_enabled()
        assert dialogs == [confirmation] * 2 + [('confirm', prompt)]
        assert calls == ['check', 'apply', 'probe', 'check', 'check', 'probe'] and reads == ['GET'] * 4
        assert not posts and not errors and not sink.pending, errors
        if not verified:
            # Reuse the recovered, still blocked Linux card. A fresh comparison must authorize each retry.
            calls.clear()
            dialogs.clear()
            reads.clear()
            no_offline()
            source = '~/.jewel/bin/jewel-node.offline'
            hint = m['offlineNodeHint']
            assert source in hint and '0600' in hint

            def compare_offline(pair, info=None):
                result = dict(arch='x86_64', **pair)
                if info:
                    result['resume'] = info
                send(check, update, dict(action='check'), result)
                for digest in pair.values():
                    expect(card.get_by_text(digest, exact=True)).to_be_visible()
                expect(offline).to_have_attribute('data-node-offline', SERVER)
                expect(offline).to_have_accessible_name(m['applyOfflineNode'])
                expect(offline).to_have_accessible_description(hint)
                expect(card.get_by_text(hint, exact=True)).to_be_visible()
                expect(offline).to_be_enabled()
                expect(apply).to_be_enabled()
                expect(prepare).to_be_disabled()
                expect(alert).to_have_count(0)
                resume_hint(info)
                args = host, PIN, pair['installed_sha256'], pair['bundled_sha256']
                message = m['confirmOfflineNode'].format(*args)
                assert all(value in message for value in args)
                return 'confirm', message

            first = compare_offline(hashes, prefix)
            lock = watch_lock()
            if width == 1440:
                apply.focus()
                page.keyboard.press('Tab')
                expect(offline).to_be_focused()
            activate(offline)  # Dismiss without arming a route: even one attempted write fails the guard.
            expect(offline).to_be_enabled()
            for digest in hashes.values():
                expect(card.get_by_text(digest, exact=True)).to_be_visible()
            if width == 1440:
                expect(offline).to_be_focused()
            resume_hint(prefix)
            layout(card, lang, 'node-offline')
            assert dialogs == [first] and calls == ['check'] and not reads and not posts and not errors, errors

            refused = dict(status=409, body=dict(error='node_offline_source'))
            stream_update(offline, dict(action='offline', confirm=True, **hashes), refused, [first] * 2)
            expect(alert).to_have_text(m['errors']['node_offline_source'])
            locked(expected_dialogs=[first] * 2)
            layout(card, lang, 'node_offline_source', capture=False)
            # Wait for a visibly newer sample before checking that a pool refresh cannot rearm the action.
            refresh_probe('blocked', 1)
            expect(card.get_by_text(m['nodeBwrapSizeHint'], exact=True)).to_be_visible()
            locked(expected_dialogs=[first] * 2)
            assert calls == ['check', 'offline'] and reads == ['GET'] and not sink.pending

            # Refusal before admission also requires the receipt header, and consumes the comparison.
            second_pair = dict(installed_sha256='c' * 64, bundled_sha256='d' * 64)
            second = compare_offline(second_pair)
            accept = True
            with page.expect_response(bootstrap) as refreshed:
                send(offline, update, dict(action='offline', confirm=True, **second_pair),
                     dict(error='node_offline_unavailable'), 409)
            accept = False
            assert refreshed.value.status == 200
            expect(alert).to_have_text(m['errors']['node_offline_unavailable'])
            locked(expected_dialogs=[first, first, second])
            layout(card, lang, 'node_offline_unavailable', capture=False)
            fresh = dict(installed_sha256='e' * 64, bundled_sha256='f' * 64)
            third = compare_offline(fresh)
            assert lock.evaluate('finish => finish()'), 'Preparation enabled before the offline update succeeded'
            lock.dispose()
            assert dialogs == [first, first, second] and calls == ['check', 'offline'] * 2 + ['check']
            assert reads == ['GET'] * 2 and not posts and not errors and not sink.pending, errors
            if lang == 'en' and width == 1440:
                data = sample('ready')
                success = dict(status=200, body=dict(server=dict(row, last_probe=data), **data))
                stream_update(offline, dict(action='offline', confirm=True, **fresh), success,
                              [first, first, second, third])
                expect(card.get_by_text(m['nodeMatches'], exact=True)).to_be_visible()
                expect(card.get_by_text(fresh['bundled_sha256'], exact=True)).to_be_visible()
                expect(apply).to_have_count(0)
                expect(alert).to_have_count(0)
                no_offline()
                capabilities('ready')
                # The same superadmin may still use normal updates on a ready host.
                send(check, update, dict(action='check'), comparison)
                expect(apply).to_be_enabled()
                no_offline()
                assert calls == ['check', 'offline'] * 3 + ['check'] and reads == ['GET'] * 3
                assert dialogs == [first, first, second, third] and not posts and not errors and not sink.pending, errors
            elif lang == 'en' and width == 390:
                stream_update(offline, dict(action='offline', confirm=True, **fresh), refused,
                              [first, first, second, third], revisit=True)
                locked(expected_dialogs=[first, first, second, third])
                assert calls == ['check', 'offline'] * 3 and reads == ['GET'] * 3 and not sink.pending
            return

        # Reuse the recovered card. No new browser contexts or permissions for background writes.
        calls.clear()
        dialogs.clear()
        reads.clear()

        def check_prefix(info):
            send(check, update, dict(action='check'), dict(comparison, resume=info))
            expect(apply).to_be_enabled()
            expect(alert).to_have_count(0)
            resume_hint(info)

        check_prefix(maximum)
        manual_probe('blocked')
        expect(apply).to_have_count(0)
        expect(prepare).to_be_disabled()
        check_prefix(prefix)
        invalid = [dict(comparison, resume=None)]
        # Exercise the remaining malformed replies once, on an existing desktop page.
        if lang == 'en' and width == 1440:
            invalid.extend(dict(comparison, resume=value) for value in (
                False, [], '262144', {}, dict(verified_bytes=262144), dict(total_bytes=10452592),
                dict(prefix, extra=True), dict(prefix, verified_bytes=None), dict(prefix, total_bytes=None),
                *(dict(prefix, verified_bytes=n) for n in (True, '262144', -262144, 0, 1, 262144.5, 262145)),
                *(dict(prefix, total_bytes=n) for n in (True, '10452592', 262143, 262144, 10452592.5, 67108865, 2**53)),
            ))
            invalid.extend((dict(comparison, extra=True), dict(comparison, resume=prefix, extra=True),
                            dict(comparison, installed_sha256=hashes['bundled_sha256'], resume=prefix)))
        for reply in invalid:
            send(check, update, dict(action='check'), reply)
            expect(check).to_be_enabled()
            expect(alert).to_have_text(m['errors']['node_check_invalid'])
            expect(apply).to_have_count(0)
            no_offline()
            expect(prepare).to_be_disabled()
            expect(card.get_by_text(m['nodeMatches'], exact=True)).to_have_count(0)
            resume_hint()
        assert calls == ['check', 'probe', 'check'] + ['check'] * len(invalid) and reads == ['GET']
        assert not dialogs and not posts and not errors, errors
        if lang == 'en' and width == 1440:
            calls.clear()
            check_prefix(prefix)
            send(check, update, dict(action='check'), comparison)
            resume_hint()
            expect(check).to_be_enabled()
            expect(apply).to_be_enabled()
            expect(alert).to_have_count(0)
            check_prefix(maximum)
            with page.expect_response(bootstrap) as reloaded:
                page.reload()
            assert reloaded.value.status == 200
            expand()
            expect(apply).to_have_count(0)
            no_offline()
            resume_hint()
            check_prefix(prefix)
            data = sample('ready')
            success = dict(status=200, body=dict(server=dict(row, last_probe=data), **data))
            accept = True
            with page.expect_response(bootstrap) as refreshed:
                send(apply, update, dict(action='apply', confirm=True, **hashes), success, 202)
            accept = False
            assert refreshed.value.status == 200
            expect(card.get_by_text(m['nodeMatches'], exact=True)).to_be_visible()
            expect(apply).to_have_count(0)
            expect(alert).to_have_count(0)
            resume_hint()
            assert dialogs == [confirmation] and reads == ['GET'] * 3
            assert calls == ['check'] * 4 + ['apply']
            assert not posts and not errors and not sink.pending, errors
        return

    layout(card, lang, 'missing')
    if width == 1440:
        button('editServer').focus()
        page.keyboard.press('Tab')
        expect(prepare).to_be_focused()
    activate(prepare)
    expect(prepare).to_be_enabled()
    assert dialogs == [('confirm', prompt)] and not posts and reads == ['GET'] and not errors, errors

    for count, stage in enumerate(('failure', 'blocked', 'ready'), 1):
        before = len(reads)
        if stage == 'failure':
            envelope = dict(status=502, body=dict(error=PACKAGES))
        else:
            probe = sample(stage)
            envelope = dict(status=200, body=dict(server=dict(row, last_probe=probe), **probe))
        release = threading.Event()
        path = '/' + str(uuid4())
        sink.pending[path] = release, envelope
        destination = f'http://127.0.0.1:{sink.server_port}{path}'
        accept = True
        try:
            with page.expect_response(lambda r: r.request.method == 'POST') as admitted:
                activate(prepare)
            accept = False
            assert admitted.value.status == 202 and admitted.value.headers['x-accel-buffering'] == 'no'
            assert dialogs == [('confirm', prompt)] * (count + 1) and posts == ['POST'] * count
            busy()
            if width == 390:
                prepare.evaluate("el => el.scrollIntoView({block:'center'})")
                box = prepare.bounding_box()
                page.touchscreen.tap(box['x'] + box['width'] / 2, box['y'] + box['height'] / 2)
            else:
                page.keyboard.press('Enter')
            busy()
            assert len(reads) == before and not errors, errors
            # Hold the automatic readback as well: a final receipt must not enable a second write early.
            hold_read = True
            with page.expect_request(bootstrap) as read:
                release.set()
            assert read.value.method == 'GET' and admitted.value.json() == envelope
            busy()
            assert len(held) == 1 and len(reads) == before + 1
            hold_read = False
            if stage == 'ready':
                publish(db, stage, 4)
            with page.expect_response(bootstrap) as refreshed:
                held.pop().continue_()
            assert refreshed.value.status == 200
            row, = refreshed.value.json()['servers']
            assert row['last_probe'] == sample('ready' if stage == 'ready' else 'missing')
        finally:
            release.set()
        if stage == 'failure':
            expect(alert).to_have_text(m['errors'][PACKAGES])
            capabilities('missing')
        else:
            expect(alert).to_have_count(0)
            key = 'workerPrepared' if stage == 'ready' else 'workerStillBlocked'
            expect(card.get_by_role('status').filter(has_text=m[key])).to_be_visible()
            capabilities(stage)
            if stage == 'blocked':
                # The stale bootstrap forces the UI to use the receipt. Alternate hints so a stale
                # render cannot pass either policy check when the pool publishes newer probes.
                layout(card, lang, 'bwrap-size')
                for minute, probe_stage in enumerate(('size-supported', 'blocked', 'legacy'), 1):
                    row = refresh_probe(probe_stage, minute)
                    capabilities(probe_stage)
                    expect(card.get_by_role('status').filter(has_text=m['workerStillBlocked'])).to_be_visible()
        layout(card, lang, stage)
        assert posts == ['POST'] * count and len(dialogs) == count + 1 and not errors, errors
        assert len(reads) == before + 1

    with page.expect_response(bootstrap) as reloaded:
        page.reload()
    assert reloaded.value.json()['servers'][0]['last_probe'] == sample('ready')
    expand()
    capabilities('ready')
    expect(card.get_by_text(m['workerPrepared'], exact=True)).to_have_count(0)
    expect(alert).to_have_count(0)
    assert len(posts) == 3 and len(reads) == 5 and len(dialogs) == 4 and not errors and not sink.pending, errors

    # Only replace stored diagnostics and read them back. No gesture authorizes another write.
    cases = (
        ('missing', 'ubuntu_22_04'), ('size-supported', 'ubuntu_22_04'),
        ('blocked', 'ubuntu_22_04'), ('legacy', 'ubuntu_22_04'),
        ('pipe-only', 'ubuntu_22_04'), ('unknown-sandbox', 'ubuntu_22_04'),
        ('blocked', 'ubuntu_24_04'), ('missing', 'ubuntu_24_04'),
        ('blocked', 'debian_12'), ('missing', 'debian_12'),
        ('blocked', None),
    )
    for minute, (stage, distro) in enumerate(cases, 5):
        row = refresh_probe(stage, minute, distro)
        capabilities(stage, distro)
        if (stage, distro) == ('blocked', 'ubuntu_22_04'):
            with page.expect_response(bootstrap) as persisted:
                page.reload()
            assert persisted.value.json()['servers'][0]['last_probe'] == sample(stage, distro)
            expand()
            capabilities(stage, distro)
        layout(card, lang, f'{distro or "unreported"}-{stage}')
        expect(alert).to_have_count(0)
        assert len(posts) == 3 and len(dialogs) == 4 and not errors and not sink.pending, errors
    # A malformed release must not replace the last good (legacy) card or expose the raw value.
    unknown = 'ubuntu_22_04_unlisted'
    invalid = dict(row, last_probe=sample('missing', unknown))

    def invalid_read(route):
        if route.request.method != 'GET':
            return route.fallback()
        route.fulfill(json=dict(items=[invalid]))

    page.route(pool, invalid_read, times=1)
    with page.expect_response(pool) as rejected:
        page.evaluate("window.dispatchEvent(new Event('online'))")
    assert rejected.value.request.method == 'GET' and rejected.value.status == 200
    failed = page.get_by_role('alert').filter(has_text=m['serverRefreshFailed'])
    expect(failed).to_be_visible()
    expect(page.get_by_text(unknown)).to_have_count(0)
    capabilities('blocked')
    refresh_probe('legacy', 5 + len(cases))
    expect(failed).to_have_count(0)
    capabilities('legacy')
    assert len(posts) == 3 and len(dialogs) == 4 and reads == ['GET'] * 6 and not errors and not sink.pending, errors
    print(f'{lang} {width}x{height} {"touch" if width == 390 else "keyboard"}: cancel 0 POST; '
          '3 confirmed POST, 202 -> worker_prepare_packages / blocked / ready; refresh, reload, 0 duplicates OK')
    print(f'{lang} {width}x{height}: blocked, bwrap=true; bwrap_size=false -> nodeBwrapSizeHint (--size) only; '
          'true/omitted -> nodePolicyHint only; 0 extra POST OK')


def run(browser, db, admin, listener, sink, markers):
    base = api.__globals__['base']
    assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
    password = api('admin/members', dict(username='manager'), admin, 201)['initial_password']
    member = api('auth/login', dict(username='manager', password=password))['token']
    replacement = secrets.token_hex(24)
    api('auth/change-password', dict(username='manager', password=replacement), member)
    markers.extend([password, member, replacement])
    listener.bind(('127.0.0.1', 0))
    listener.listen(4)
    db.execute('PRAGMA foreign_keys=ON')
    with db:
        db.execute('''INSERT INTO servers(id,name,host,port,user,role,region,status,host_key_confirmed,host_key_fingerprint)
                      VALUES(?,?,'127.0.0.1',?,'root','trusted','local','ready',1,?)''',
                   (SERVER, NAME, listener.getsockname()[1], PIN))
    admin_cases = [(False, admin, code) for code in (None, *INTERRUPTIONS)]
    for manager, token, interruption in [*admin_cases, (True, member, None)]:
        if manager:
            # Trusted hosts are never visible to members. Use a granted worker with the same failed checks.
            with db:
                db.execute("UPDATE servers SET role='worker' WHERE id=?", (SERVER,))
                db.execute('''INSERT INTO server_grants(server_id,user_id,manage,operate,can_use,deploy)
                              SELECT ?,id,1,1,0,0 FROM users WHERE username='manager' ''', (SERVER,))
        for lang in LANGUAGES:
            storage = [dict(name='jewel_token', value=token), dict(name='jewel_locale', value=lang)]
            for width, height in SIZES:
                page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                                        is_mobile=width == 390, has_touch=width == 390,
                                        storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
                page.set_default_timeout(12000)
                try:
                    exercise(page, db, sink, token, lang, manager=manager, interruption=interruption)
                    assert not select.select([listener], [], [], 0)[0], 'Unexpected SSH connection'
                finally:
                    page.context.close()
    print('W31: 3 locales x keyboard/touch; private offline source, cancel, refusal, recheck, success, manager hidden, 0 fallback uploads OK')
    print('W30: 3 locales x keyboard/touch; verified resume bytes, omitted and invalid checks, layout, cancel; '
          'unchanged apply, probe/update/reload clear stale bytes, 0 retries OK')
    print('W29: 3 locales x keyboard/touch; 202 -> 502 node_transfer_interrupted / node_upload_incomplete; '
          'probe and failed check stay locked; matching digests + manual probe unlock; cancel, 0 retries OK')
    print('W28: 3 locales x keyboard/touch; Ubuntu 22.04 / Ubuntu 24.04 / Debian 12; no legacy guess; '
          'Jammy sandbox failure + (missing bwrap or unsupported --size) -> nodeJammyPackageHint (0.6.1); '
          'refresh, reload, layout, 0 extra POST OK')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    markers = []
    with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=markers) as (directory, admin, _),
          closing(sqlite3.connect(directory / 'jewel.db')) as db, socket.socket() as listener,
          ThreadingHTTPServer(('127.0.0.1', fixture['browser_port']()), Receipt) as sink, sync_playwright() as pw):
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        sink.pending = {}
        threading.Thread(target=sink.serve_forever, daemon=True).start()
        try:
            run(browser, db, admin, listener, sink, markers)
        finally:
            browser.close()
            sink.shutdown()
