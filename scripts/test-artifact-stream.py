# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline Chrome acceptance for large artifact saves with an already built JEWEL_TEST_BINARY.

Use real Jewel login, Run and revocation, synthetic job history and artifact reads.
The picker is replaced before any application script runs. Its only destination is
a disposable origin-private file, including when Chrome has a native picker.
"""
import _thread
import base64
from collections import deque
from contextlib import closing, contextmanager
import hashlib
import json
import re
import runpy
import signal
import sys
import threading
import time
import traceback
from pathlib import Path
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
api = fixture['api']
MESSAGES = {lang: json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
            for lang in ('en', 'zh-CN', 'zh-TW')}
BLOCK = 256 * 1024
LIMIT = 32 * 1024 * 1024
TAIL = b'\x00\xff\x80\r\n'
SIZE = LIMIT + len(TAIL)
SMALL = b'\x00small\xff'
STAMP = '2026-12-01 00:00:00'
PRIVATE = {'cache-control': 'private, no-store'}


def content(offset):
    # Make reordering or replaying even two adjacent chunks detectable.
    if offset == LIMIT:
        return TAIL
    n = offset // BLOCK
    return bytes((n + i) % 256 for i in range(256)) * (BLOCK // 256)


def item(size, digest):
    return dict(size=size, digest=digest, media_type='application/octet-stream',
                created_at=STAMP, retention_until='2027-01-01 00:00:00')


def large_item():
    sha = hashlib.sha256()
    for offset in range(0, SIZE, BLOCK):
        sha.update(content(offset))
    return item(SIZE, sha.hexdigest())


LARGE = large_item()
TINY = item(len(SMALL), hashlib.sha256(SMALL).hexdigest())
BOUNDARY = item(LIMIT, 'b' * 64)
MAXIMUM = item(2**32, 'c' * 64)

# Keep the original file observable throughout the transaction. Count calls
# separately from completed writes, aborts and commits. Never retain the native picker.
PICKER = r'''(() => {
    let handle, directory, enabled = false;
    const original = 'existing file: do not replace';
    const name = 'artifact-stream-test.bin';
    const probe = window.probe = {
        async init() {
            directory = await navigator.storage.getDirectory();
            handle = await directory.getFileHandle(name, {create: true});
            const writer = await handle.createWritable();
            await writer.write(original);
            await writer.close();
        },
        async reopen() {
            directory = await navigator.storage.getDirectory();
            handle = await directory.getFileHandle(name);
            return await this.unchanged() && this.enable(true);
        },
        enable(value) {
            enabled = value;
            return window.showSaveFilePicker === (value ? pick : undefined);
        },
        begin(mode) {
            if (this.pending || this.release) throw Error('unfinished transaction');
            this.mode = mode;
            this.stats = {picks: 0, opens: 0, writes: [], closes: 0, commits: 0, aborts: 0, discarded: 0};
        },
        async unchanged() { return await (await handle.getFile()).text() === original; },
        async verify({block, limit, tail, digest}) {
            const file = await handle.getFile();
            if (file.size !== limit + tail.length) return false;
            const bytes = new Uint8Array(await file.arrayBuffer());
            for (let i = 0; i < limit; ++i)
                if (bytes[i] !== ((Math.floor(i / block) + i) & 255)) return false;
            if (!tail.every((n, i) => bytes[limit + i] === n)) return false;
            const sha = new Uint8Array(await crypto.subtle.digest('SHA-256', bytes));
            return Array.from(sha, b => b.toString(16).padStart(2, '0')).join('') === digest;
        },
        async remove() {
            if (this.pending || this.release) throw Error('unreleased writer');
            await directory.removeEntry(name);
            for await (const key of directory.keys()) if (key === name) return false;
            return true;
        },
    };
    function hold() {
        return new Promise(resolve => { probe.release = () => { delete probe.release; resolve(); }; });
    }
    async function pick({suggestedName}) {
        const {stats, mode} = probe;
        stats.picks++;
        stats.name = suggestedName;
        stats.gesture = navigator.userActivation.isActive;
        if (mode === 'dismiss') throw new DOMException('', 'AbortError');
        if (mode === 'denied') throw new DOMException('', 'NotAllowedError');
        return {async createWritable(options) {
            stats.opens++;
            if (mode === 'readonly') throw new DOMException('', 'NotAllowedError');
            const stream = await handle.createWritable(options);
            probe.pending = true;
            if (mode === 'opening') await hold();
            return {
                async write(bytes) {
                    if (mode === 'full' && stats.writes.length) throw new DOMException('', 'QuotaExceededError');
                    await stream.write(bytes);
                    stats.writes.push(bytes.byteLength);
                    if (mode === 'writing') await hold();
                },
                async close() {
                    stats.closes++;
                    if (mode === 'close-error') throw new DOMException('', 'NotAllowedError');
                    if (mode === 'success') await hold();
                    await stream.close();
                    stats.commits++;
                    probe.pending = false;
                },
                async abort() {
                    stats.aborts++;
                    await stream.abort();
                    stats.discarded++;
                    probe.pending = false;
                },
            };
        }};
    }
    Object.defineProperty(window, 'showSaveFilePicker', {get: () => enabled ? pick : undefined, configurable: false});
})();'''


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect')


@contextmanager
def deadline():
    if hasattr(signal, 'SIGALRM'):
        def expired(*_):
            raise TimeoutError('Chrome acceptance exceeded 180 seconds')

        previous = signal.signal(signal.SIGALRM, expired)
        try:
            signal.alarm(180)
            yield
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, previous)
    else:
        timer = threading.Timer(180, _thread.interrupt_main)
        timer.daemon = True
        timer.start()
        try:
            yield
        finally:
            timer.cancel()


class Reads:
    """Allow only explicitly planned authenticated chunk GETs, in order, once each."""

    def __init__(self, page, base, run, secrets):
        self.base = base
        self.secrets = secrets
        self.login = base + '/api/v1/auth/login'
        self.jobs = base + f'/api/v1/runs/{run}/jobs'
        self.files = base + '/api/v1/jobs/inspect/artifacts'
        self.job = dict(id='inspect', job_key='inspect', workflow_name='Checks', run_id=run,
                        state='succeeded', trust_level='presubmit', state_version=2, runner_server_id='local',
                        attempts=1, max_attempts=1, timeout_minutes=5, workflow_deadline=None, attempt_deadline=None,
                        needs='[]', matrix='{}', error=None, created_at=STAMP, started_at=STAMP, finished_at=STAMP,
                        scheduled_at=None, merge_oid=None, dispatch_oid=None, run_oid=None, schedule_oid=None)
        self.token = None
        self.can_login = True
        self.errors = []
        self.requests = deque()
        self.downloads = []
        page.context.route('**/*', self.route)
        page.context.route_web_socket('**/*', lambda ws: (self.errors.append('socket'), ws.close()))
        page.context.on('weberror', lambda _: self.errors.append('JavaScript'))
        page.context.on('dialog', lambda dialog: (self.errors.append('dialog'), dialog.dismiss()))
        page.on('popup', lambda _: self.errors.append('popup'))
        page.on('download', lambda download: self.downloads.append(download))
        page.on('console', lambda msg: self.errors.append('console') if any(s in msg.text for s in secrets) else None)

    def clean(self):
        assert not self.errors and not self.requests and not self.downloads

    def plan(self, *steps):
        self.clean()
        self.requests.extend(steps)

    def block(self, route):
        self.errors.append('unexpected request')
        route.abort()

    def route(self, route):
        req = route.request
        url = req.url
        if not url.startswith(self.base + '/') or any(secret in url for secret in self.secrets):
            return self.block(route)
        if self.can_login and url == self.login and req.method == 'POST':
            self.can_login = False
            return route.continue_()
        if req.method != 'GET' or req.post_data_buffer is not None:
            return self.block(route)
        if '/jobs/' not in url and not url.startswith(self.jobs):
            return route.continue_()
        if not self.token or req.headers.get('authorization') != 'Bearer ' + self.token:
            return self.block(route)
        if url in (self.jobs + '?limit=25', self.jobs + '?limit=25&focus=inspect'):
            return route.fulfill(headers=PRIVATE, json=dict(items=[self.job], workers=['local'], queued=False,
                                 newer=False, older=False, missing=False, counts=dict(presubmit=1)))
        if url == self.base + '/api/v1/jobs/inspect/logs/stream':
            return route.fulfill(content_type='text/event-stream', body=': keepalive\n\n')
        if url == self.files:
            return route.fulfill(headers=PRIVATE, json=dict(items=[LARGE, TINY, BOUNDARY, MAXIMUM]))
        if not self.requests:
            return self.block(route)
        offset, action = self.requests.popleft()
        target = TINY if action == 'small' else LARGE
        size, digest = target['size'], target['digest']
        length = min(BLOCK, size - offset)
        if url != self.files + f'/{digest}?offset={offset}&length={length}':
            return self.block(route)
        if action == 'reset':
            return route.abort('connectionreset')
        if action == 'unavailable':
            return route.fulfill(status=503, headers=PRIVATE, json={'error': 'unavailable'})
        if action == 'revoked':
            # Revoke only once Resume has reached the network, so a periodic
            # Run refresh cannot consume the denial before the user action.
            api('auth/logout', {}, self.token, 204)
            return route.continue_()
        if action == 'forbidden':
            return route.fulfill(status=403, headers=PRIVATE, json={'error': 'forbidden'})
        data = SMALL if action == 'small' else content(offset)
        if action == 'corrupt':
            data = data[:-1] + bytes([data[-1] ^ 1])
        chunk = dict(digest=digest, total_size=size, offset=offset, complete=offset + length == size,
                     data=base64.b64encode(data).decode('ascii'))
        if isinstance(action, dict):
            chunk.update(action)
        route.fulfill(headers=PRIVATE, json=chunk)


def activate(control):
    page = control.page
    expect(control).to_be_enabled()
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    if page.viewport_size['width'] == 390:
        # Separate deliberate actions on buttons which replace one another at
        # the same coordinates. Chrome can group fast taps into a double-click.
        page.wait_for_function('() => !probe.lastTap || performance.now() - probe.lastTap >= 550')
        box = control.bounding_box()
        assert min(box['width'], box['height']) >= 44
        control.tap()
        page.evaluate('probe.lastTap = performance.now()')
    else:
        control.focus()
        expect(control).to_be_focused()
        page.keyboard.press('Enter')


def check_locale(page, reads, lang, messages, heavy):
    page.locator('select:has(option[value="zh-TW"])').first.select_option(lang)
    expect(page.locator('html')).to_have_attribute('lang', lang)
    toggle = page.locator('button[aria-expanded]').filter(has=page.get_by_text('inspect', exact=True))
    panel = page.get_by_role('region', name=messages['artifacts'], exact=True)

    def row(target):
        return panel.get_by_role('listitem').filter(has=page.locator(f'code[title="{target["digest"]}"]'))

    large = row(LARGE)

    def button(key, target=large):
        return target.get_by_role('button', name=messages[key], exact=True)

    start = button('artifactSaveLarge')
    retry = button('retry')
    resume = button('resume')
    restore = button('artifactRestore')
    forget = button('artifactForget')
    remember = large.get_by_role('checkbox', name=messages['artifactRemember'], exact=True)
    cancel = button('cancel')
    small = button('artifactDownload', row(TINY))
    bar = large.get_by_role('progressbar', name=messages['artifactSaveLarge'], exact=True)
    verified = large.get_by_text(messages['artifactVerified'], exact=True)
    alert = large.get_by_role('alert')

    def layout():
        reads.clean()
        assert panel.evaluate('''el => document.documentElement.scrollWidth <= innerWidth &&
            [el, ...el.querySelectorAll('li, button, p, progress')].every(node => {
                const box = node.getBoundingClientRect();
                return box.left >= -1 && box.right <= innerWidth + 1 && node.scrollWidth <= node.clientWidth + 1;
            })''')

    def inspect(writes=(), *, opens=1, aborted=False, closes=0, committed=False):
        if aborted:
            page.wait_for_function('() => probe.stats.discarded === 1')
        stats = page.evaluate('probe.stats')
        assert stats == dict(picks=1, name=f'jewel-{LARGE["digest"]}.bin', gesture=True, opens=opens,
                             writes=list(writes), closes=closes, commits=int(committed),
                             aborts=int(aborted), discarded=int(aborted))
        if not committed:
            expect(verified).to_have_count(0)
            assert page.evaluate('probe.unchanged()')
        reads.clean()

    def begin(mode, *steps, control=start):
        reads.plan(*steps)
        page.evaluate('mode => probe.begin(mode)', mode)
        activate(control)
        page.wait_for_function('() => probe.stats.picks === 1')

    def failed(key, timeout=6000):
        expect(alert).to_have_text(messages[key], timeout=timeout)
        expect(retry).to_be_enabled()
        expect(resume).to_have_count(0)
        expect(bar).to_have_count(0)
        expect(small).to_be_enabled()

    def idle():
        expect(start).to_be_enabled()
        expect(large.locator('progress, [role=alert], [role=status]')).to_have_count(0)
        expect(small).to_be_enabled()

    def interrupted(offset):
        expect(alert).to_have_text(messages['artifactInterrupted'], timeout=45000 if offset == LIMIT else 6000)
        expect(bar).to_have_attribute('value', str(offset))
        expect(bar).to_have_attribute('max', str(SIZE))
        expect(large).to_contain_text(f'{100 * offset // SIZE}%')
        expect(resume).to_be_enabled()
        expect(cancel).to_be_enabled()
        expect(small).to_be_disabled()
        expect(button('artifactSaveLarge', row(MAXIMUM))).to_be_disabled()
        inspect([BLOCK] * (offset // BLOCK))
        layout()

    def reopen():
        # The previous native writer must be discarded. A reload gets a new
        # handle only after a fresh user gesture and must not auto-fetch bytes.
        reads.clean()
        page.reload()
        assert page.evaluate('probe.reopen()')
        expect(toggle).to_have_attribute('aria-expanded', 'false')
        activate(toggle)
        expect(restore).to_be_enabled()
        expect(forget).to_be_enabled()
        expect(start).to_have_count(0)
        assert page.evaluate('probe.unchanged()')
        layout()

    # Open from scratch with and without the capability in every locale and viewport.
    assert page.evaluate('probe.enable(false)')
    activate(toggle)
    for target in (large, row(MAXIMUM)):
        expect(target.get_by_text(messages['artifactLimit'], exact=True)).to_be_visible()
        expect(target.get_by_role('button')).to_have_count(0)
    expect(small).to_be_enabled()
    expect(button('artifactDownload', row(BOUNDARY))).to_be_enabled()
    layout()
    activate(toggle)
    expect(panel).to_have_count(0)
    assert page.evaluate('probe.enable(true)')
    activate(toggle)
    expect(large.get_by_text(messages['artifactSaveHint'], exact=True)).to_be_visible()
    expect(button('artifactSaveLarge', row(MAXIMUM))).to_be_enabled()
    expect(remember).not_to_be_checked()
    expect(row(BOUNDARY).get_by_role('checkbox')).to_have_count(0)
    expect(button('artifactDownload', row(BOUNDARY))).to_be_enabled()
    idle()
    layout()

    begin('pause', (0, 'ok'), (BLOCK, 'reset'))
    interrupted(BLOCK)
    reads.plan((BLOCK, 'ok'), (2 * BLOCK, 'unavailable'))
    activate(resume)
    expect(bar).to_have_attribute('value', str(2 * BLOCK))
    interrupted(2 * BLOCK)
    activate(cancel)
    idle()
    inspect([BLOCK, BLOCK], aborted=True)
    begin('denied')
    failed('artifactSaveFailed')
    inspect(opens=0)
    layout()
    begin('invalid', (0, 'ok'), (BLOCK, {'offset': 0}), control=retry)
    failed('artifactInvalid')
    inspect([BLOCK], aborted=True)
    begin('dismiss', control=retry)
    idle()
    inspect(opens=0)

    if lang == 'zh-CN':
        # A valid cursor alone grants no permission to copy the old prefix.
        remember.check()
        begin('pause', (0, 'ok'), (BLOCK, 'reset'))
        interrupted(BLOCK)
        expect(large.get_by_text(messages['artifactCaching'], exact=True)).to_be_visible()
        reopen()
        begin('forbidden', (BLOCK, 'forbidden'), control=restore)
        failed('couldNotLoadDataTryAgain')
        inspect(aborted=True)
        expect(restore).to_have_count(0)
        expect(remember).not_to_be_checked()
        print('F2 Chrome: fresh authorization denied after reload, no local writes and cursor removed', flush=True)

    if not heavy and lang == 'en':
        remember.check()
        begin('pause', (0, 'ok'), (BLOCK, 'reset'))
        interrupted(BLOCK)
        reopen()
        activate(forget)
        idle()
        expect(remember).not_to_be_checked()
        expect(restore).to_have_count(0)

    if heavy:
        reads.plan((0, 'small'))
        with page.expect_download() as download:
            activate(small)
        try:
            expect(row(TINY).get_by_text(messages['artifactVerified'], exact=True)).to_be_visible()
            assert len(reads.downloads) == 1
            assert download.value.suggested_filename == f'jewel-{TINY["digest"]}.bin'
            assert download.value.path().read_bytes() == SMALL
        finally:
            download.value.delete()
        reads.downloads.clear()
        inspect(opens=0)

        # Cancel before createWritable resolves and before a write acknowledges its bytes.
        for mode, steps, writes in [('opening', [], []), ('writing', [(0, 'ok')], [BLOCK])]:
            begin(mode, *steps)
            page.wait_for_function('() => !!probe.release')
            expect(bar).to_have_attribute('value', '0')
            activate(cancel)
            idle()
            page.evaluate('probe.release()')
            inspect(writes, aborted=True)
            idle()

        # A normal Run refresh must discard even a paused writer on job version change.
        begin('version', (0, 'ok'), (BLOCK, 'reset'))
        interrupted(BLOCK)
        with page.expect_response(reads.files, timeout=18000):
            reads.job['state_version'] += 1
        idle()
        inspect([BLOCK], aborted=True)

        begin('readonly')
        failed('artifactSaveFailed')
        inspect()
        begin('full', (0, 'ok'), (BLOCK, 'ok'), control=retry)
        failed('artifactSaveFailed')
        inspect([BLOCK], aborted=True)
        begin('permission', (0, 'ok'), (BLOCK, 'forbidden'), control=retry)
        failed('couldNotLoadDataTryAgain')
        inspect([BLOCK], aborted=True)
        for bad in [{'digest': 'f' * 64}, {'total_size': SIZE + 1}, {'complete': True}, {'data': 'AAAA'},
                    {'data': '!' * (4 * ((BLOCK + 2) // 3))}]:
            begin('invalid', (0, bad), control=retry)
            failed('artifactInvalid')
            inspect(aborted=True)

        # Only this desktop case sends complete large payloads. Keep the last chunk
        # well-formed even when its bytes invalidate the end-to-end SHA-256.
        print('F2 Chrome: full digest mismatch, close failure and manual tail resume', flush=True)
        prefix = [(offset, 'ok') for offset in range(0, LIMIT, BLOCK)]
        lengths = [BLOCK] * len(prefix) + [len(TAIL)]
        begin('digest', *prefix, (LIMIT, 'corrupt'), control=retry)
        failed('artifactInvalid', timeout=45000)
        inspect(lengths, aborted=True)
        begin('close-error', *prefix, (LIMIT, 'ok'), control=retry)
        failed('artifactSaveFailed', timeout=45000)
        inspect(lengths, closes=1, aborted=True)
        remember.check()
        begin('pause', *prefix, (LIMIT, 'reset'), control=retry)
        interrupted(LIMIT)
        expect(large.get_by_text(messages['artifactCaching'], exact=True)).to_be_visible()
        reopen()
        begin('dismiss', control=restore)
        expect(restore).to_be_enabled()
        inspect(opens=0)
        begin('success', (LIMIT, 'unavailable'), control=restore)
        interrupted(0)
        reads.plan((LIMIT, 'ok'))
        activate(resume)
        page.wait_for_function('() => !!probe.release', timeout=45000)
        inspect(lengths, closes=1)  # No success or replacement while close is unresolved.
        page.evaluate('probe.release()')
        expect(verified).to_be_visible()
        expect(alert).to_have_count(0)
        expect(start).to_be_enabled()
        expect(bar).to_have_count(0)
        assert page.evaluate('args => probe.verify(args)', dict(block=BLOCK, limit=LIMIT, tail=list(TAIL),
                                                                 digest=LARGE['digest']))
        inspect(lengths, closes=1, committed=True)
        expect(remember).not_to_be_checked()
        expect(restore).to_have_count(0)
        print('F2 Chrome: 32 MiB encrypted prefix after reload, fresh tail read, full file verified and committed', flush=True)
        layout()
        assert page.evaluate('probe.remove()')
        page.evaluate('probe.init()')

    if lang == 'zh-TW':
        begin('leave', (0, 'ok'), (BLOCK, 'reset'))
        interrupted(BLOCK)
        if page.viewport_size['width'] == 390:
            reads.plan((BLOCK, 'revoked'))
            with page.expect_response(lambda r: r.url.startswith(reads.files + '/')) as denied:
                activate(resume)
            assert denied.value.status == 401
            expect(page.locator('[autocomplete=current-password]')).to_be_visible()
            assert page.evaluate("localStorage.getItem('jewel_token') === null")
        else:
            activate(toggle)
        expect(panel).to_have_count(0)
        inspect([BLOCK], aborted=True)
    else:
        activate(toggle)
        expect(panel).to_have_count(0)
    reads.clean()


def exercise(page, base, run, password, secrets, width, height):
    page.set_default_timeout(10000)
    reads = Reads(page, base, run, secrets)
    page.goto(base)
    assert page.evaluate('isSecureContext && probe.enable(false)')
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    with page.expect_response(reads.login) as signed_in:
        login.press('Enter')
    assert signed_in.value.status == 200
    reads.token = signed_in.value.json()['token']
    secrets.append(reads.token)
    page.locator('aside nav').wait_for(state='attached')
    page.goto(base + '/#/run/' + run)
    assert page.evaluate('[innerWidth, innerHeight]') == [width, height]
    if width == 390:
        assert page.evaluate('navigator.maxTouchPoints > 0 && matchMedia("(pointer: coarse)").matches')
    else:
        assert page.evaluate('matchMedia("(pointer: fine)").matches')
    page.evaluate('probe.init()')
    for lang, messages in MESSAGES.items():
        print(f'F2 Chrome {lang} {width}x{height}', flush=True)
        check_locale(page, reads, lang, messages, heavy=width == 1440 and lang == 'en')
    assert page.evaluate('probe.remove()')
    if width == 1440:
        api('auth/logout', {}, reads.token, 204)
    api('auth/me', token=reads.token, status=401)
    reads.clean()


def main():
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    secrets = [fixture['STATIC']]
    with (fixture['instance'](config_text='[probes]\ninterval_seconds=0\n', extra_secrets=secrets) as (_, admin, password),
          sync_playwright() as pw):
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        secrets.extend([admin, password])
        api('repositories', dict(owner='admin', name='jobs'), admin, 201)
        task = api('tasks', dict(owner='admin', repository='jobs', title='Artifact stream'), admin, 201)['id']
        run = api(f'tasks/{task}/runs', {}, admin, 201)['id']
        with closing(pw.chromium.launch(channel='chrome', timeout=20000, args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])) as browser:
            for width, height in [(1440, 900), (390, 844)]:
                with closing(browser.new_context(viewport=dict(width=width, height=height), is_mobile=width == 390,
                                                 has_touch=width == 390, service_workers='block')) as context:
                    context.add_init_script(script=PICKER)
                    exercise(context.new_page(), base, run, password, secrets, width, height)


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    start = time.monotonic()
    try:
        with deadline():
            main()
    except (Exception, KeyboardInterrupt) as error:
        # Playwright call logs can include credentials, request headers or raw responses.
        lines = [f.lineno for f in traceback.extract_tb(error.__traceback__) if Path(f.filename).name == Path(__file__).name]
        print(f'F2 Chrome failed: {type(error).__name__}, script lines {lines}', file=sys.stderr)
        sys.exit(1)
    print(f'F2 Chrome OK in {time.monotonic() - start:.1f}s: real local login, simulated job and chunk reads, OPFS')
