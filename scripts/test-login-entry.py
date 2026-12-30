# SPDX-License-Identifier: GPL-3.0-or-later
"""Check anonymous entry and session restoration in Chrome on a disposable Jewel server."""
import gzip
import json
import os
import re
import runpy
from pathlib import Path
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
fixture = runpy.run_path(str(ROOT / 'scripts/test-oauth.py'))
messages = {lang: json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
            for lang in ('en', 'zh-TW', 'zh-CN')}
MARKER = 'fixture-unsaved-token-8352'
LOGIN = '/api/v1/auth/login'
BOOTSTRAP = '/api/v1/bootstrap'
LOADING = '[data-session-loading]'
CATALOG_ERROR = '[data-workspace-catalog-error]'
SHELL = 'aside, nav, [role=navigation], #view, .j-new-task'


def workspace_catalog():
    # Individual views also reference these keys. Only the packed catalog
    # contains all three together with most of the source message names.
    dist = ROOT / 'web/dist'
    keys = [key.encode() for key in messages['en'] if key not in ('terms', 'errors')]
    markers = (b'taskStatusOrRunId', b'needsAttention', b'inboxPosition')
    matches = {}
    for file in (dist / '_next/static/chunks').rglob('*.js'):
        content = file.read_bytes()
        if all(marker in content for marker in markers):
            count = sum(key in content for key in keys)
            if count > len(keys) // 2:
                matches[file] = count
    assert len(matches) == 1, ('Expected one workspace catalog chunk', matches)
    file, count = next(iter(matches.items()))
    assert file.name not in (dist / 'index.html').read_text(encoding='utf8'), 'Catalog in initial HTML'
    print(f'Workspace catalog: {file.name}, {count}/{len(keys)} message keys, absent from initial HTML')
    return '/' + file.relative_to(dist).as_posix()


def capture(page, lang, state):
    assert page.evaluate('document.documentElement.scrollWidth <= innerWidth'), (state, lang, page.viewport_size)
    if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
        width = page.viewport_size['width']
        page.screenshot(path=Path(folder) / f'login-entry-{state}-{width}-{lang}.png',
                        mask=[page.locator('input:visible, textarea:visible')])


def check_dialog(page, lang, touch):
    m = messages[lang]
    opener = page.get_by_role('button', name=m['useADeploymentToken'], exact=True)
    dialog = page.locator('dialog[open]')
    field = dialog.locator('input[type=password]')
    close = dialog.get_by_role('button', name=m['close'], exact=True)
    cancel = dialog.get_by_role('button', name=m['cancel'], exact=True)
    save = dialog.get_by_role('button', name=m['saveAndConnect'], exact=True)

    def activate(button):
        if touch:
            button.tap()
        else:
            button.press('Enter')

    def cycle(*buttons):
        # Start and finish on the password input, crossing both dialog boundaries.
        for key, targets in [('Tab', buttons), ('Shift+Tab', reversed(buttons))]:
            for target in (*targets, field):
                page.keyboard.press(key)
                expect(target).to_be_focused()

    # The final empty reopen also verifies disposal after using the close icon.
    for action in ('escape', 'cancel', 'close', 'reopen'):
        activate(opener)
        expect(dialog).to_be_visible()
        assert dialog.evaluate("el => el.matches(':modal') && el.scrollWidth <= el.clientWidth")
        expect(dialog).to_have_accessible_name(m['connectToJewelApi'])
        expect(field).to_have_accessible_name(m['deploymentToken'])
        expect(field).to_be_focused()
        expect(field).to_have_value('')
        expect(save).to_be_disabled()
        if action == 'escape':
            box = close.bounding_box()
            assert box and min(box['width'], box['height']) >= 44, box
            expect(close).to_be_in_viewport(ratio=1)
            capture(page, lang, 'dialog')
            cycle(cancel, close)
        if action != 'reopen':
            field.fill(MARKER)
            expect(save).to_be_enabled()
        if action == 'escape':
            cycle(cancel, save, close)
        if action in ('escape', 'reopen'):
            page.keyboard.press('Escape')
        else:
            activate(cancel if action == 'cancel' else close)
        expect(dialog).to_have_count(0)
        expect(opener).to_be_focused()
        assert page.evaluate('''marker => !localStorage.getItem('jewel_token') &&
            !JSON.stringify([localStorage, sessionStorage]).includes(marker)''', MARKER)


def exercise(page, base, password, lang, touch, catalog):
    m = messages[lang]
    url = base + '/#/runs'
    scripts, pending, bootstraps, errors = [], [], [], []
    anonymous_scripts = set()
    catalogs, held_catalogs, logins, documents = [], [], [], []
    cold, anonymous, refreshing = True, True, False
    catalog_mode = 'deny'

    def observe(request):
        # Count attempts even if a preload fails or precedes its route callback.
        path = urlsplit(request.url).path
        if anonymous and path.endswith('.js'):
            anonymous_scripts.add(path)
        if path == catalog:
            catalogs.append(request.method)
        elif path == LOGIN:
            logins.append(request.method)
        elif path in ('/api/v1/oauth/start', '/api/v1/oauth/finish'):
            errors.append('unexpected OAuth request')
        elif path == BOOTSTRAP:
            bootstraps.append(request.method)
        if request.is_navigation_request():
            documents.append(path)

    def intercept(route):
        request = route.request
        if not request.url.startswith(base + '/'):
            errors.append('external request')
            return route.abort()
        if (MARKER in request.url or MARKER in str(request.headers) or
                MARKER.encode() in (request.post_data_buffer or b'')):
            errors.append('unsaved token sent')
            return route.abort()
        path = urlsplit(request.url).path
        if path == catalog:
            if catalog_mode == 'deny':
                errors.append('workspace catalog requested before sign-in')
                return route.abort()
            if catalog_mode == 'hold':
                return held_catalogs.append(route)
            if catalog_mode == 'fail':
                return route.fulfill(status=404, body='')
        if path == BOOTSTRAP and refreshing:
            return pending.append(route)
        if anonymous and (path == BOOTSTRAP or request.method != 'GET' or 'authorization' in request.headers):
            errors.append('unexpected anonymous request')
            return route.abort()
        if cold and request.resource_type == 'script':
            return scripts.append(route)
        route.continue_()

    page.context.on('request', observe)
    page.context.route('**/*', intercept)
    # Playwright can deliver request and DOM events before the route callback.
    # Wait for the handler to retain the actual route before testing each hold.
    holds = {'script': scripts, 'bootstrap': pending, 'catalog': held_catalogs}
    page.expose_function('fixtureRouteHeld', lambda kind: bool(holds[kind]))
    page.on('pageerror', lambda error: errors.append(type(error).__name__))
    # Observe insertions as well as stable states: a shell flashed and removed
    # during hydration would otherwise escape an assertion on the login page.
    page.add_init_script('''
        window.shellFlashed = false;
        window.shellObserver = new MutationObserver(records => {
            const shell = '%s';
            for (const record of records) for (const node of record.addedNodes) {
                if (node.nodeType === 1 && (node.matches(shell) || node.querySelector(shell)))
                    window.shellFlashed = true;
            }
        });
        window.shellObserver.observe(document, {childList: true, subtree: true});
    ''' % SHELL)

    def location(locale=lang):
        expect(page).to_have_url(url)
        expect(page.locator('html')).to_have_attribute('lang', locale)
        assert page.evaluate("localStorage.getItem('jewel_locale')") == locale

    def no_shell():
        location()
        expect(page.locator(SHELL)).to_have_count(0)
        expect(page.get_by_role('button', name=m['newTask'], exact=True)).to_have_count(0)
        assert not page.evaluate('window.shellFlashed')
        assert not errors, errors

    def loading(state):
        expect(page.locator(LOADING)).to_be_visible()
        expect(page).to_have_title('Jewel')
        expect(page.locator(LOADING).get_by_role('progressbar')).to_be_visible()
        expect(page.locator('button, form, input, select, a[href]')).to_have_count(0)
        no_shell()
        capture(page, lang, state)

    def workspace():
        nav = page.get_by_role('navigation', name=m['navigation'], exact=True)
        runs = nav.get_by_role('link', name=m['runs'], exact=True)
        expect(runs).to_be_visible()
        expect(runs).to_have_attribute('aria-current', 'page')
        expect(page).to_have_title(m['runs'] + ' · Jewel')
        expect(page.get_by_role('textbox', name=m['filterRuns'], exact=True)).to_have_attribute(
            'placeholder', m['taskStatusOrRunId'])
        expect(page.locator(LOADING)).to_have_count(0)
        expect(page.locator(CATALOG_ERROR)).to_have_count(0)
        expect(page.locator('[autocomplete=current-password]')).to_have_count(0)
        location()
        assert logins == ['POST', 'POST'], logins  # One rejected and one accepted submission.
        assert not errors, errors

    def bootstrap_finished():
        return page.expect_request_finished(lambda request: request.url == base + BOOTSTRAP, timeout=8000)

    page.goto(url, wait_until='domcontentloaded', timeout=8000)
    page.wait_for_function("() => window.fixtureRouteHeld('script')", timeout=8000)
    assert scripts, 'No external script was intercepted'
    loading('cold')
    cold = False
    for route in scripts:
        route.continue_()
    login = page.locator('[autocomplete=current-password]')
    expect(login).to_be_visible()
    expect(page.locator(LOADING)).to_have_count(0)
    expect(page.get_by_role('heading', name=m['signInToJewel'], exact=True)).to_be_visible()
    expect(page.get_by_role('combobox', name=m['language'], exact=True)).to_have_value(lang)
    no_shell()
    capture(page, lang, 'anonymous')
    # Late route metadata must not overwrite the hydrated login title.
    page.wait_for_load_state('load')
    expect(page.locator('head title')).to_have_count(1)
    expect(page).to_have_title(m['signInToJewel'] + ' · Jewel')
    for locale in [code for code in messages if code != lang] + [lang]:
        page.get_by_role('combobox').select_option(locale)
        translated = messages[locale]
        expect(page.get_by_role('combobox', name=translated['language'], exact=True)).to_have_value(locale)
        expect(page.get_by_role('heading', name=translated['signInToJewel'], exact=True)).to_be_visible()
        expect(page).to_have_title(translated['signInToJewel'] + ' · Jewel')
        location(locale)
    sign_in = page.get_by_role('button', name=m['signIn'], exact=True)
    sign_in.click()
    expect(login).to_be_focused()
    assert login.evaluate('el => el.required && el.validity.valueMissing && !!el.validationMessage')
    page.keyboard.press('Escape')  # Dismiss Chrome's native validation bubble.
    check_dialog(page, lang, touch)
    no_shell()
    assert not bootstraps
    assert not catalogs and not logins, (catalogs, logins)

    login.fill('incorrect')
    anonymous = False
    with page.expect_response(base + LOGIN) as rejected:
        sign_in.click()
    assert rejected.value.status == 401
    expect(page.locator('form').get_by_role('alert')).to_have_text(m['errors']['invalid credentials'])
    no_shell()
    assert logins == ['POST'] and not bootstraps and not catalogs, (logins, bootstraps, catalogs)
    assert page.evaluate('!localStorage.getItem("jewel_token")')

    # Include the dynamically imported provider picker and token dialog in
    # the browser budget, even though they aren't in the static HTML.
    assert anonymous_scripts and all(re.fullmatch(r'/_next/static/chunks/[\w-]+\.js', path)
                                     for path in anonymous_scripts)
    size = sum(len(gzip.compress((ROOT / 'web/dist' / path[1:]).read_bytes(), compresslevel=6))
               for path in anonymous_scripts)
    assert size < 240_000, (size, anonymous_scripts)
    if not touch and lang == 'en':
        print(f'Anonymous browser: {len(anonymous_scripts)} scripts, {size} bytes gzip including login dialogs')

    login.fill(password)
    catalog_mode = 'hold'
    # Arm both waits before clicking: the local bootstrap can finish before
    # Playwright hands us the script route, or the script can arrive first.
    with bootstrap_finished() as snapshot, page.expect_response(base + LOGIN) as signed_in:
        sign_in.click()
    assert signed_in.value.status == 200
    assert snapshot.value.response().status == 200
    page.wait_for_function("() => window.fixtureRouteHeld('catalog')", timeout=8000)
    page.evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
    loading('catalog')
    assert documents == ['/'] and logins == ['POST', 'POST'], (documents, logins)
    assert bootstraps == ['GET'] and catalogs == ['GET'], (bootstraps, catalogs)
    held_catalog, = held_catalogs
    page.evaluate('window.shellObserver.disconnect()')
    catalog_mode = 'pass'
    held_catalog.continue_()
    workspace()
    assert bootstraps == ['GET']
    assert documents == ['/'] and catalogs == ['GET'], (documents, catalogs)

    # Fail every attempt on a fresh document with a real saved session,
    # including any preload issued before React consumes the head bootstrap.
    bootstraps.clear()
    catalogs.clear()
    catalog_mode = 'fail'
    with bootstrap_finished() as snapshot, page.expect_response(
            lambda response: urlsplit(response.url).path == catalog, timeout=8000) as missing:
        page.reload(wait_until='domcontentloaded')
    assert snapshot.value.response().status == 200 and missing.value.status == 404
    panel = page.locator(CATALOG_ERROR)
    expect(panel).to_be_visible(timeout=10000)
    expect(panel.get_by_role('alert')).to_have_text(m['workspaceCatalogFailed'])
    expect(page).to_have_title('Jewel')
    refresh = panel.get_by_role('button', name=m['refresh'], exact=True)
    expect(refresh).to_be_visible()
    expect(page.locator(LOADING)).to_have_count(0)
    expect(login).to_have_count(0)
    no_shell()
    capture(page, lang, 'catalog-failed')
    assert page.evaluate('!!localStorage.getItem("jewel_token")')
    assert documents == ['/', '/'] and logins == ['POST', 'POST'], (documents, logins)
    # Chrome may retry a failed preload when the module is actually imported.
    assert bootstraps == ['GET'] and set(catalogs) == {'GET'}, (bootstraps, catalogs)

    catalogs.clear()
    catalog_mode = 'pass'
    with bootstrap_finished() as snapshot, page.expect_response(
            lambda response: response.request.is_navigation_request(), timeout=8000) as reloaded:
        refresh.click()
    assert reloaded.value.status == 200 and snapshot.value.response().status == 200
    workspace()
    assert page.evaluate("performance.getEntriesByType('navigation')[0].type === 'reload'")
    assert documents == ['/', '/', '/'], documents
    assert bootstraps == ['GET', 'GET'] and catalogs == ['GET'], (bootstraps, catalogs)

    if lang == 'en' and not touch:
        # Use a disposable local session. Its revocation must be visible on
        # refresh before the operator can connect with the fixture API token.
        assert page.evaluate('''async () => (await fetch('/api/v1/auth/logout', {
            method:'POST', headers:{authorization:'Bearer '+localStorage.jewel_token}
        })).status''') == 204
        bootstraps.clear()
        page.reload()
        expect(login).to_be_visible()
        expect(page.locator('form').get_by_role('alert')).to_have_text(m['signInWithAnAdministratorAccountOr'])
        assert page.url == base + '/#/login' and not page.evaluate('window.shellFlashed')
        assert page.evaluate('!localStorage.getItem("jewel_token")') and bootstraps == ['GET']
        page.get_by_role('button', name=m['useADeploymentToken'], exact=True).click()
        dialog = page.locator('dialog[open]')
        dialog.locator('input').fill('  ' + fixture['STATIC'] + '  ')
        with page.expect_response(base + BOOTSTRAP) as restored:
            dialog.get_by_role('button', name=m['saveAndConnect'], exact=True).click()
        assert restored.value.status == 200 and bootstraps == ['GET', 'GET']
        expect(dialog).to_have_count(0)
        expect(page.locator('aside nav')).to_be_visible()
        assert not errors, errors
        page.goto(url)
        workspace()

    bootstraps.clear()
    catalogs.clear()
    refreshing = True
    page.reload()
    page.wait_for_function("() => window.fixtureRouteHeld('bootstrap')", timeout=8000)
    # The head script prefetches before React mounts. Wait until the app has
    # consumed the prefetch, so the assertion also covers hydrated startup.
    assert page.evaluate('''async () => {
        const end = performance.now() + 6000;
        while (Object.hasOwn(window, 'jewelBootstrap')) {
            if (performance.now() >= end) return false;
            await new Promise(requestAnimationFrame);
        }
        return true;
    }''')
    held, = pending
    response = held.fetch(timeout=5000, max_redirects=0)
    try:
        assert response.status == 200
        loading('restoring')
        assert bootstraps == ['GET']
        page.evaluate('window.shellObserver.disconnect()')
        refreshing = False
        held.fulfill(response=response)
    finally:
        response.dispose()
    workspace()
    assert bootstraps == ['GET']
    assert catalogs == ['GET'], catalogs


def check_server_recovery(page, base, password, catalog):
    """A late module must not unexpectedly replace the recovery screen."""
    url = base + '/#/servers'
    writes, reads, delayed = [], [], []

    def route_request(route):
        request = route.request
        path = urlsplit(request.url).path
        if not request.url.startswith(base + '/'):
            return route.abort()
        if request.method != 'GET':
            writes.append((request.method, path))
            if path != LOGIN:
                return route.abort()
        if path in (catalog, BOOTSTRAP):
            reads.append(path)
        if path == catalog and not delayed:
            return delayed.append(route)
        route.continue_()

    page.clock.install()
    page.route('**/*', route_request)
    page.expose_function('catalogHeld', lambda: bool(delayed))
    page.goto(url)
    field = page.locator('[autocomplete=current-password]')
    field.fill(password)
    with page.expect_request_finished(lambda r: r.url == base + BOOTSTRAP) as snapshot:
        field.press('Enter')
    assert snapshot.value.response().status == 200
    page.wait_for_function('() => window.catalogHeld()')
    expect(page.locator(LOADING)).to_be_visible()
    page.clock.fast_forward(30_100)
    panel = page.locator(CATALOG_ERROR)
    expect(panel).to_be_visible()
    with page.expect_request_finished(lambda r: r.url == base + catalog):
        delayed[0].continue_()
    page.evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
    expect(page.locator(SHELL)).to_have_count(0)
    expect(page).to_have_url(url)
    page.locator('select').select_option('zh-TW')
    m = messages['zh-TW']
    expect(panel.get_by_role('alert')).to_have_text(m['workspaceCatalogFailed'])
    panel.get_by_role('button', name=m['refresh'], exact=True).tap()
    expect(page.get_by_role('button', name=m['addServer'], exact=True)).to_be_visible()
    expect(page).to_have_url(url)
    assert writes == [('POST', LOGIN)] and reads.count(BOOTSTRAP) == reads.count(catalog) == 2
    print('Server pool: catalog timeout, late completion, language switch and manual recovery, 0 write retries OK')


def check_saved_server_bootstrap(page, base, password, catalog):
    """Delay the authenticated response body or disconnect before the prefetch gets headers."""
    assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
    url = base + '/#/servers'
    m = messages['en']
    field = page.locator('[autocomplete=current-password]')
    add = page.get_by_role('button', name=m['addServer'], exact=True)
    notice = page.locator('[role=alert]').filter(has=page.get_by_role('button', name=m['refresh'], exact=True))
    reads, writes, errors = [], [], []
    mode = 'login'
    session = None

    def intercept(route):
        nonlocal session
        request = route.request
        path = urlsplit(request.url).path
        if not request.url.startswith(base + '/'):
            errors.append('external request')
            return route.abort()
        if request.method == 'POST' and path == LOGIN and not writes and mode == 'login':
            writes.append(path)
            return route.continue_()
        if (request.method != 'GET' or path.startswith('/api/v1/auth/') or
                path in ('/api/v1/oauth/start', '/api/v1/oauth/finish')):
            errors.append('unexpected write or authentication request')
            return route.abort()
        if path == BOOTSTRAP:
            authorization = request.headers.get('authorization', '')
            if not re.fullmatch(r'Bearer \S+', authorization) or (session and authorization != session):
                errors.append('missing or changed session')
                return route.abort()
            session = authorization
            reads.append(request.method)
            if mode == 'disconnect' and len(reads) == 1:
                return route.abort('connectionreset')
        route.continue_()

    def check_session(count):
        expect(page).to_have_url(url)
        expect(field).to_have_count(0)
        expect(page.locator(CATALOG_ERROR)).to_have_count(0)
        assert page.evaluate('!!localStorage.jewel_token')
        if mode != 'login':
            assert page.evaluate('window.fixtureDeadlines') == [30_000] * count, mode
        assert reads == ['GET'] * count and writes == [LOGIN] and not errors, (mode, reads, writes, errors)

    page.context.route('**/*', intercept)
    page.on('pageerror', lambda error: errors.append(type(error).__name__))
    page.clock.install()
    page.goto(url)
    page.get_by_role('combobox').select_option('en')
    field.fill(password)
    with page.expect_response(base + LOGIN) as login, page.expect_response(base + BOOTSTRAP) as initial:
        field.press('Enter')
    assert login.value.status == initial.value.status == 200
    expect(add).to_be_visible()
    check_session(1)

    # Native AbortSignal.timeout uses real time. Drive the application's requested
    # deadlines with the page clock and inspect the signal actually passed to fetch.
    page.add_init_script('''(() => {
        const deadlines = new WeakMap();
        AbortSignal.timeout = ms => {
            const controller = new AbortController();
            deadlines.set(controller.signal, ms);
            setTimeout(() => controller.abort(new DOMException('signal timed out', 'TimeoutError')), ms);
            return controller.signal;
        };
        const fetch = window.fetch.bind(window);
        window.fixtureDeadlines = [];
        window.fetch = async (input, init) => {
            const url = new URL(input instanceof Request ? input.url : input, location.href);
            if (url.href !== location.origin + '/api/v1/bootstrap') return fetch(input, init);
            const signal = init?.signal ?? input.signal;
            window.fixtureDeadlines.push(deadlines.get(signal));
            if (window.fixtureBootstrap) return fetch(input, init);
            const test = window.fixtureBootstrap = {
                head: document.currentScript?.parentNode === document.head,
                signal
            };
            const response = await fetch(input, init);
            // Expose the real status and headers immediately. Only delivery of the
            // local response bytes is gated; abort must still reject a pending json().
            const body = new ReadableStream({start(stream) {
                signal.addEventListener('abort', () => stream.error(signal.reason), {once: true});
                test.release = async () => {
                    stream.enqueue(new Uint8Array(await response.arrayBuffer()));
                    stream.close();
                };
            }});
            return test.response = new Response(body, response);
        };
    })()''')

    for mode in ('slow', 'timeout', 'disconnect'):
        reads.clear()
        with page.expect_request_finished(lambda r: r.url == base + catalog, timeout=8000):
            page.reload(wait_until='domcontentloaded')
        # Let the catalog finish evaluating before advancing its own 30s timer.
        page.evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
        assert page.evaluate('''() => {
            const test = window.fixtureBootstrap;
            return test?.head && test.signal instanceof AbortSignal && window.fixtureDeadlines[0] === 30000;
        }'''), mode
        if mode != 'disconnect':
            page.wait_for_function('() => window.fixtureBootstrap.response?.bodyUsed', timeout=8000)
            assert page.evaluate('window.fixtureBootstrap.response.status') == 200
            page.clock.fast_forward(13_000)
            assert not page.evaluate('window.fixtureBootstrap.signal.aborted')
            expect(page.locator(LOADING)).to_be_visible()
            check_session(1)
            if mode == 'slow':
                page.evaluate('window.fixtureBootstrap.release()')
                expect(add).to_be_visible()
                expect(notice).to_have_count(0)
                check_session(1)
                continue
            page.clock.fast_forward(17_100)
            assert page.evaluate('window.fixtureBootstrap.signal.reason?.name') == 'TimeoutError'
        else:
            assert page.evaluate('!window.fixtureBootstrap.response && !window.fixtureBootstrap.signal.aborted')

        refresh = notice.get_by_role('button', name=m['refresh'], exact=True)
        expect(refresh).to_be_visible()
        reason = 'Failed to fetch' if mode == 'disconnect' else 'signal timed out'
        expect(notice.locator('span')).to_have_text(m['errors'][reason])
        expect(notice.get_by_role('button')).to_have_count(1)
        page.clock.fast_forward(31_000)
        expect(refresh).to_be_visible()
        expect(add).to_have_count(0)
        check_session(1)
        with page.expect_response(base + BOOTSTRAP, timeout=8000) as retry:
            refresh.click()
        assert retry.value.status == 200
        expect(add).to_be_visible()
        expect(notice).to_have_count(0)
        page.clock.fast_forward(2000)
        check_session(2)
    print('Saved session #/servers: bootstrap 200 with 13s body delay OK; 30s timeout and disconnect: '
          '0 automatic retries, 1 GET per manual refresh, 0 auth retries, route preserved OK')


def check_registration_session(page, base, password):
    """Exercise the registration continuation without contacting an SSH host."""
    assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
    servers = '/api/v1/servers'
    identity = servers + '/identity'
    worker = dict(id='fixture-worker', name='session-worker', host='worker.invalid', port=22,
                  user='root', role='worker', region='', capacity=1, labels='[]', status='pending',
                  host_key_fingerprint='SHA256:' + 'A' * 43, host_key_confirmed=1)
    probe = f"{servers}/{worker['id']}/probe"
    node = dict(os='linux', arch='x86_64', version='1.0.0')
    ready = dict(worker, status='ready', last_probe=dict(node=node))
    expired = dict(code='authentication_required', error='authentication required',
                   message='authentication required', details=dict(http_status=401))
    calls, probes, errors = [], [], []

    def observe(response):
        if urlsplit(response.url).path == probe:
            probes.append(response.status)

    def intercept(route):
        request = route.request
        path = urlsplit(request.url).path
        if not request.url.startswith(base + '/'):
            errors.append('external request')
            return route.abort()
        if (request.method == 'GET' and path not in (BOOTSTRAP, identity, '/api/v1/oauth/start', '/api/v1/oauth/finish')
                and not path.startswith('/api/v1/auth/') and not path.endswith('/probe')):
            return route.continue_()
        if request.method == 'POST' and path == LOGIN and not calls:
            calls.append('login')
            return route.continue_()
        if 'authorization' not in request.headers:
            errors.append('missing session')
        if request.method == 'GET' and path == BOOTSTRAP:
            calls.append('bootstrap')
            if 'register' not in calls:
                return route.continue_()
            if failure == 'bootstrap':
                return route.fulfill(status=401, json=expired)
            # Preserve the actual local dashboard, substituting only the simulated pool.
            row = ready if 'probe' in calls else worker
            return route.fulfill(json=dict(snapshot, servers=[row]))
        if request.method == 'POST' and path == identity:
            calls.append('identity')
            return route.fulfill(json=dict(fingerprint=worker['host_key_fingerprint']))
        if request.method == 'POST' and path == servers:
            calls.append('register')
            return route.fulfill(status=201, json=worker)
        if request.method == 'POST' and path == probe:
            calls.append('probe')
            if failure == 'probe':
                return route.fulfill(status=401, json=expired)
            return route.fulfill(json=dict(server=ready, node=node))
        errors.append('unexpected write or authentication request')
        return route.abort()

    page.context.route('**/*', intercept)
    page.on('response', observe)
    page.on('pageerror', lambda error: errors.append(type(error).__name__))
    page.clock.install()
    field = page.locator('[autocomplete=current-password]')
    for failure, lang in (('bootstrap', 'en'), ('probe', 'zh-TW'), (None, 'zh-CN')):
        m = messages[lang]
        dialog = page.get_by_role('dialog', name=m['addServer'], exact=True)
        calls.clear()
        probes.clear()
        page.goto(base + '/#/servers')
        page.get_by_role('combobox').select_option(lang)
        field.fill(password)
        with page.expect_response(base + LOGIN) as login, page.expect_response(base + BOOTSTRAP) as initial:
            field.press('Enter')
        assert login.value.status == initial.value.status == 200
        snapshot = initial.value.json()
        page.get_by_role('button', name=m['addServer'], exact=True).click()
        dialog.get_by_placeholder('worker-a').fill(worker['name'])
        dialog.get_by_placeholder('10.0.0.11').fill(worker['host'])
        dialog.get_by_placeholder('jewel', exact=True).fill(worker['user'])
        dialog.get_by_role('button', name=m['readServerIdentity']).click()
        expect(dialog.locator('#server-identity')).to_be_focused()
        confirm = dialog.get_by_role('checkbox')
        # Check before Playwright can scroll the control out from under a sticky footer.
        assert confirm.evaluate('''box => {
            const dialog = box.closest('dialog'), r = box.getBoundingClientRect();
            const header = dialog.querySelector('header').getBoundingClientRect();
            const footer = dialog.querySelector('button[type=submit]').getBoundingClientRect();
            return dialog.scrollTop === 0 && dialog.scrollWidth <= dialog.clientWidth &&
                header.top >= 0 && header.bottom <= r.top && r.bottom <= footer.top && footer.bottom <= innerHeight &&
                document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2) === box;
        }''')
        if page.viewport_size['width'] < 620:
            confirm.tap()
            expect(confirm).to_be_checked()
        else:
            confirm.check()
        dialog.locator('[name=password]').fill('fixture-ssh-only')
        with page.expect_response(base + servers) as registration, page.expect_response(base + BOOTSTRAP) as refresh:
            dialog.get_by_role('button', name=m['signInAndAdd']).click()
        assert registration.value.status == 201
        payload = registration.value.request.post_data_json
        assert payload['user'] == 'root' and payload['role'] == 'worker'
        assert refresh.value.status == (401 if failure == 'bootstrap' else 200)
        expect(dialog).to_have_count(0)
        expected = ['login', 'bootstrap', 'identity', 'register', 'bootstrap']
        if failure != 'bootstrap':
            expected.append('probe')
        if failure:
            expect(page).to_have_url(base + '/#/login')
            expect(field).to_be_visible()
            page.clock.fast_forward(2000)
            expect(page.locator('form').get_by_role('alert')).to_have_text(m['signInWithAnAdministratorAccountOr'])
            expect(page.locator(SHELL)).to_have_count(0)
            assert page.evaluate('!localStorage.getItem("jewel_token")')
        else:
            expected.append('bootstrap')
            card = page.locator('.j-card').filter(has=page.get_by_role('heading', name=worker['name'], exact=True))
            expect(card.get_by_text(m['terms']['ready'], exact=True)).to_be_visible()
            page.clock.fast_forward(2000)
            expect(page).to_have_url(base + '/#/servers')
            expect(page.locator('next-route-announcer #__next-route-announcer__')).to_be_empty()
            expect(page.locator('[role=alert]:not(#__next-route-announcer__)')).to_have_count(0)
            assert page.evaluate('!!localStorage.getItem("jewel_token")')
        assert probes == {'bootstrap': [], 'probe': [401], None: [200]}[failure], (failure, probes)
        assert calls == expected and not errors, (failure, calls, errors)
    print(f"Server registration {page.viewport_size['width']}x{page.viewport_size['height']}: "
          '3 locales, fingerprint visible, 201 then bootstrap 401 -> 0 probes; probe 401 -> 0 further bootstraps; '
          'both preserve login prompt; valid session -> 1 probe, Ready; 0 extra bootstraps or auth retries OK')


if __name__ == '__main__':
    catalog = workspace_catalog()
    with fixture['instance'](extra_secrets=(MARKER,)) as (_, _, password), sync_playwright() as playwright:
        base = fixture['api'].__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        browser = playwright.chromium.launch(channel='chrome')
        try:
            for width, height in [(1440, 900), (390, 844), (360, 800)]:
                touch = width < 820
                for lang in messages:
                    state = dict(cookies=[], origins=[dict(origin=base, localStorage=[dict(name='jewel_locale', value=lang)])])
                    with browser.new_context(viewport=dict(width=width, height=height), is_mobile=touch,
                                             has_touch=touch, storage_state=state, service_workers='block') as context:
                        exercise(context.new_page(), base, password, lang, touch, catalog)
                    print(f'{lang} {width}x{height}: anonymous #/runs, language switch, required password, '
                          'token dialog and login 401: 0 catalogs; login 200: 1 catalog held through bootstrap 200, '
                          'no shell flash, same document #/runs; saved session: catalog 404, localized alert and '
                          'Refresh reload to #/runs, 0 auth retries, 1 bootstrap per reload OK')
            with browser.new_context(viewport=dict(width=390, height=844), is_mobile=True,
                                     has_touch=True, service_workers='block') as context:
                check_server_recovery(context.new_page(), base, password, catalog)
            with browser.new_context(viewport=dict(width=1280, height=720), service_workers='block') as context:
                check_saved_server_bootstrap(context.new_page(), base, password, catalog)
            for width, height in [(1280, 720), (390, 844)]:
                with browser.new_context(viewport=dict(width=width, height=height), is_mobile=width < 620,
                                         has_touch=width < 620, service_workers='block') as context:
                    check_registration_session(context.new_page(), base, password)
        finally:
            browser.close()
