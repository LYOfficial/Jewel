# SPDX-License-Identifier: GPL-3.0-or-later
"""Touch-save the first merge's linux artifact in an isolated mobile Chrome session."""
from collections import deque
from contextlib import contextmanager
import re
import signal
from threading import current_thread, main_thread
from time import monotonic

from playwright.sync_api import expect

from demo_worker_release import receipt_json
from demo_worker_verify import ID, OTHER_ORIGINS, WORKFLOW, require, same_json


BLOCK = 256 * 1024
SIZE = 33554437

# Install before login, including on reload. Never capture the native picker or
# use the suggested name as a path. Only the test can arm a single new OPFS file.
PICKER = r'''(() => {
    let root, name, file, stream, opening, closing, armed = false;
    let picks = 0, opens = 0, closes = 0, commits = 0, aborts = 0;
    const writes = [];
    async function pick({suggestedName}) {
        if (++picks !== 1 || !armed || suggestedName !== armed || !navigator.userActivation.isActive)
            throw new DOMException('', 'NotAllowedError');
        armed = false;
        return {async createWritable(options) {
            if (++opens !== 1 || options?.keepExistingData !== false) throw Error('unexpected writer');
            opening = file.createWritable(options);
            stream = await opening;
            return {
                async write(bytes) {
                    await stream.write(bytes);
                    writes.push(bytes.byteLength);
                },
                async close() {
                    closes++;
                    closing = stream.close();
                    await closing;
                    commits++;
                },
                async abort() {
                    aborts++;
                    closing = stream.abort();
                    await closing;
                },
            };
        }};
    }
    Object.defineProperty(window, 'showSaveFilePicker', {get: () => pick, configurable: false});
    Object.defineProperty(window, 'workerSave', {value: Object.freeze({
        idle() {
            return window.showSaveFilePicker === pick && !picks && !root && isSecureContext && !!crypto.subtle;
        },
        async prepare(digest) {
            if (!this.idle()) return false;
            root = await navigator.storage.getDirectory();
            name = crypto.randomUUID() + '.bin';
            try {
                await root.getFileHandle(name);
                return false;
            } catch (error) {
                if (error.name !== 'NotFoundError') throw error;
            }
            file = await root.getFileHandle(name, {create: true});
            armed = `jewel-${digest}.bin`;
            return true;
        },
        async verify({size, digest, lengths}) {
            const saved = await file.getFile();
            if (saved.size !== size) return false;
            const hash = new Uint8Array(await crypto.subtle.digest('SHA-256', await saved.arrayBuffer()));
            return Array.from(hash, b => b.toString(16).padStart(2, '0')).join('') === digest &&
                picks === 1 && opens === 1 && closes === 1 && commits === 1 && aborts === 0 &&
                writes.length === lengths.length && writes.every((n, i) => n === lengths[i]);
        },
        async remove() {
            armed = false;
            if (!file) return true;
            try {
                if (closing) await closing;
                else if (opening) await (await opening).abort();
            } finally {
                await root.removeEntry(name);
            }
            try { await root.getFileHandle(name); }
            catch (error) { return error.name === 'NotFoundError'; }
            return false;
        },
    })});
})();'''


@contextmanager
def _budget():
    # On the Linux controller, also bound calls such as response.body() and
    # page.evaluate() that do not take a Playwright timeout.
    deadline = monotonic() + 180
    if (not hasattr(signal, 'SIGALRM') or current_thread() is not main_thread()
            or signal.getitimer(signal.ITIMER_REAL) != (0, 0)):
        yield deadline
        return

    def expired(*_):
        raise TimeoutError('mobile artifact download timed out')

    previous = signal.signal(signal.SIGALRM, expired)
    try:
        signal.setitimer(signal.ITIMER_REAL, 180)
        yield deadline
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


def _remaining(deadline):
    ms = int((deadline - monotonic()) * 1000)
    require(ms > 0, 'mobile artifact download timed out')
    return ms


def _valid(page, response, authorization):
    request = response.request
    return (request.frame == page.main_frame and request.method == 'GET' and request.post_data_buffer is None
            and request.headers.get('authorization') == authorization and request.redirected_from is None
            and request.redirected_to is None and response.status == 200 and not response.from_service_worker
            and response.headers.get('cache-control') == 'private, no-store'
            and response.headers.get('content-type', '').partition(';')[0] == 'application/json')


@contextmanager
def _observe(page, authorization):
    # Observe the application's real reads. Keep only the current request and
    # expected URLs; never ask Playwright for a chunk body or retry a failed GET.
    expected = deque()
    pending = None
    failed = False

    def sent(request):
        nonlocal pending, failed
        if '/artifacts' in request.url:
            if pending is not None or not expected or request.url != expected.popleft():
                failed = True
            pending = request

    def received(response):
        nonlocal pending, failed
        if '/artifacts' in response.url:
            try:
                if response.request != pending or response.url != pending.url or not _valid(page, response, authorization):
                    failed = True
            except Exception:
                failed = True
            pending = None

    def reject(_):
        nonlocal failed
        failed = True

    def plan(urls=()):
        require(not failed and not expected and pending is None, 'unexpected mobile artifact traffic')
        expected.extend(urls)

    def request_failed(request):
        if '/artifacts' in request.url:
            reject(request)

    listeners = [('request', sent), ('response', received), ('requestfailed', request_failed), ('download', reject)]
    for event, callback in listeners:
        page.on(event, callback)
    try:
        yield plan
        plan()
    finally:
        for event, callback in listeners:
            page.remove_listener(event, callback)


def _focused(history, job):
    # The focus cursor starts with linux and may also include older jobs.
    summary = {k: v for k, v in job.items() if k not in ('commands', 'env', 'step_env', 'required_labels')}
    summary.update(dispatch_oid=None, run_oid=None, schedule_oid=None, scheduled_at=None)
    rows = history['items']
    require(history['post_merge_discovery'] == 'matched' and same_json(history['counts'], dict(presubmit=1, postsubmit=3))
            and all(history[key] is False for key in ('queued', 'missing', 'older'))
            and history['newer'] is (len(rows) < 4) and 1 <= len(rows) <= 4 and same_json(rows[0], summary)
            and len({row['id'] for row in rows}) == len(rows) and all(row['run_id'] == job['run_id'] for row in rows)
            and all(not row['job_key'].endswith(':linux') for row in rows[1:]), 'wrong focused merge job')


def _panel(page, job, artifact):
    toggle = page.locator('button[aria-expanded=true]:has(b[title])')
    expect(toggle).to_be_visible()
    expect(toggle.locator('b')).to_have_attribute('title', job['job_key'])
    expect(toggle.locator('b')).to_have_text('linux')
    expect(toggle.locator('small')).to_contain_text(WORKFLOW)
    expect(toggle.locator('small')).to_contain_text('Post-submit')
    expect(toggle.locator('.j-chip')).to_have_text('Succeeded')
    parent = toggle.locator('xpath=..')
    revision = parent.locator(':scope > p > code')
    expect(revision).to_be_visible()
    expect(revision).to_have_text(job['merge_oid'])
    panel = parent.get_by_role('region', name='Artifacts', exact=True)
    row = panel.get_by_role('listitem')
    expect(row).to_have_count(1)
    expect(row.locator('code')).to_have_attribute('title', artifact['digest'])
    expect(row.locator('code')).to_have_text(artifact['digest'][:12] + '…')
    expect(row).to_contain_text(artifact['media_type'])
    expect(row).to_contain_text('32769 KiB · Retained until')
    expect(panel.locator('progress, [role=alert], li [role=status]')).to_have_count(0)
    save = row.get_by_role('button', name='Save large file', exact=True)
    expect(save).to_be_enabled()
    save.scroll_into_view_if_needed()
    expect(save).to_be_in_viewport()
    require(save.evaluate('''el => workerSave.idle() && innerWidth === 390 && innerHeight === 844 &&
        navigator.maxTouchPoints > 0 && matchMedia('(pointer: coarse)').matches &&
        el.offsetWidth >= 44 && el.offsetHeight >= 44'''), 'unexpected mobile save control')
    return row, save


def verify_download(page, base, job, artifact, authorization):
    """Verify a single authorized save, remove it, and leave the reloaded list open."""
    run, key, digest = job['run_id'], job['id'], artifact['digest']
    require(re.fullmatch(r'http://127\.0\.0\.1:[0-9]+', base) and page.url == base + '/'
            and re.fullmatch('Bearer [A-Za-z0-9_-]{43}', authorization)
            and ID.fullmatch(run) and ID.fullmatch(key) and re.fullmatch(ID.pattern + ':linux', job['job_key'])
            and re.fullmatch('[0-9a-f]{40}', job['merge_oid']) and job['workflow_name'] == WORKFLOW
            and job['trust_level'] == 'postsubmit' and job.keys().isdisjoint(OTHER_ORIGINS)
            and job['state'] == 'succeeded' and job['error'] is None and ID.fullmatch(job['runner_server_id'])
            and same_json([job['attempts'], job['state_version']], [1, 2])
            and artifact.keys() == {'digest', 'size', 'media_type', 'created_at', 'retention_until'}
            and re.fullmatch('[0-9a-f]{64}', digest) and same_json(artifact['size'], SIZE)
            and artifact['media_type'] == 'application/octet-stream', 'invalid mobile artifact reference')
    location = f'{base}/#/run/{run}?job={key}'
    history_url = f'{base}/api/v1/runs/{run}/jobs?limit=25&focus={key}'
    files = f'{base}/api/v1/jobs/{key}/artifacts'
    lengths = [BLOCK] * 128 + [5]

    def open_list(refresh):
        plan([files])
        timeout = min(15000, _remaining(deadline))
        with (page.expect_response(lambda r: r.url == history_url, timeout=timeout) as jobs,
              page.expect_response(files, timeout=timeout) as listing):
            if refresh:
                require(page.reload(timeout=timeout).status == 200, 'mobile artifact reload failed')
            else:
                page.goto(location, timeout=timeout)
        require(_valid(page, jobs.value, authorization) and _valid(page, listing.value, authorization),
                'invalid mobile job or artifact response')
        history = receipt_json(jobs.value.body())
        _focused(history, job)
        require(same_json(receipt_json(listing.value.body()), dict(items=[artifact])), 'wrong mobile artifact list')
        expect(page).to_have_url(location)
        row, save = _panel(page, job, artifact)
        plan()
        return history, row, save

    with _budget() as deadline, _observe(page, authorization) as plan:
        original, row, save = open_list(refresh=False)
        try:
            require(page.evaluate('digest => workerSave.prepare(digest)', digest), 'cannot isolate mobile save')
            plan(f'{files}/{digest}?offset={i * BLOCK}&length={length}' for i, length in enumerate(lengths))
            save.tap(timeout=min(9000, _remaining(deadline)))
            result = row.locator('[role=status], [role=alert]')
            result.wait_for(state='visible', timeout=max(1, _remaining(deadline) - 2000))
            expect(result).to_have_attribute('role', 'status')
            result.scroll_into_view_if_needed()
            expect(result).to_be_in_viewport()
            expect(result).to_have_text('SHA-256 verified')
            expect(row.locator('progress')).to_have_count(0)
            expect(save).to_be_enabled()
            plan()
            require(page.evaluate('args => workerSave.verify(args)', dict(size=SIZE, digest=digest, lengths=lengths)),
                    'mobile file did not match the artifact')
        finally:
            require(page.evaluate('workerSave.remove()'), 'mobile artifact cleanup failed')
        expect(page).to_have_url(location)
        history, _, _ = open_list(refresh=True)
        require(same_json(history, original), 'mobile job changed on reload')
        # Allow effects from rendering the new list to run while still observing all reads.
        require(page.evaluate('''() => new Promise(resolve => requestAnimationFrame(() =>
            requestAnimationFrame(() => resolve(workerSave.idle()))))'''), 'automatic save on reload')
    _remaining(deadline)
    return True
