# SPDX-License-Identifier: GPL-3.0-or-later
"""Search a disposable Jewel's deployment history in Chrome.

Use JEWEL_TEST_BINARY built with the current UI. Set JEWEL_UI_SCREENSHOTS to
save the second page of results and the corresponding deployment detail.
"""
import os
import runpy
import secrets
import sqlite3
from contextlib import closing
from pathlib import Path
from urllib.parse import parse_qsl, urlsplit
from uuid import uuid4

from playwright.sync_api import expect, sync_playwright


feedback = runpy.run_path(str(Path(__file__).resolve().with_name('test-web-feedback.py')))
fixture, messages = feedback['fixture'], feedback['messages']
api = fixture['api']
OUTCOMES = ('failed', 'rolled_back', 'succeeded')


def seed(db, admin, credentials):
    repo = 'deployment-search'
    api('repositories', dict(owner='admin', name=repo), admin, 201)

    def run(title):
        task = api('tasks', dict(owner='admin', repository=repo, title=title, mode='single'), admin, 201)
        return api(f"tasks/{task['id']}/runs", {}, admin, 201)['id']

    common, unique = run('Release history'), run('Earlier failure')
    invite = api('admin/members', dict(username='operator'), admin, 201)
    member = api('auth/login', dict(username='operator', password=invite['initial_password']))['token']
    password = secrets.token_hex(20)
    credentials.extend((member, password, invite['initial_password']))
    api('auth/change-password', dict(username='operator', password=password), member)
    actor = api('auth/me', token=member)['identity']['user']['id']
    target, private = str(uuid4()), str(uuid4())
    rows = []

    def add(state, revision, rollback=None, server=target, source=common):
        time = f'2026-01-12 12:00:{59 - len(rows):02d}'
        health = {'queued': 'pending', 'succeeded': 'healthy'}.get(state, 'failed')
        rows.append(dict(id=str(uuid4()), run_id=source, server_id=server, revision=revision, state=state,
                         health=health, rollback_revision=rollback, created_at=time, updated_at=time))

    # Newest first. The decoys catch substring, SQL wildcard and OR matches.
    add('failed', 'Private-release', server=private)
    add('queued', 'Release_%pending')
    add('succeeded', 'Release_%green')
    add('failed', 'ReleaseXY-decoy', 'Base_%earlier')
    add('rolled_back', 'old-Release_%copy', 'BaseXY-decoy')
    for i in range(27):
        add('failed', f'Release_%{i:02d}-red', source=unique if i == 26 else common)
        add('rolled_back', f'Release_%{i:02d}-blue', f'Base_%{i:02d}-stable')
    with db:
        db.execute('PRAGMA foreign_keys=ON')
        db.executemany('''INSERT INTO servers(id,name,host,port,user,role,region)
                          VALUES(?,?,'unused.invalid',22,'demo','deploy','test')''',
                       [(target, 'delivery'), (private, 'restricted')])
        db.execute('INSERT INTO server_grants VALUES(?,?,0,1,0,0)', (target, actor))
        db.executemany('''INSERT INTO deployments(id,run_id,server_id,revision,state,health,rollback_revision,
                                                  created_at,updated_at)
                          VALUES(:id,:run_id,:server_id,:revision,:state,:health,:rollback_revision,
                                 :created_at,:updated_at)''', rows)
    return rows, member


def counts(rows):
    return dict(total=len(rows), finished=sum(r['state'] in OUTCOMES for r in rows),
                succeeded=sum(r['state'] == 'succeeded' for r in rows))


def exercise(page, db, admin, password, credentials):
    rows, member = seed(db, admin, credentials)
    restricted = [dict(r, run_id=None) for r in rows[1:]]
    for token, visible in ((admin, rows), (member, restricted)):
        assert api('deployments', token=token) == dict(items=visible)
        dashboard = api('bootstrap', token=token)
        assert dashboard['deployments'] == visible[:4] and dashboard['deploymentCounts'] == counts(visible)
    query = 'deployments?limit=25&outcome=failed&before='
    missing = api(query + 'unknown', token=member)
    assert missing['missing'] and api(query + rows[0]['id'], token=member) == missing
    base = api.__globals__['base']
    endpoint = base + '/api/v1/deployments'
    history = base + '/#/deploys'
    errors, calls = [], []

    def guard(route):
        if not route.request.url.startswith(base + '/'):
            errors.append('external request')
            return route.abort()
        route.continue_()

    def record(req):
        if req.method != 'GET':
            errors.append((req.method, urlsplit(req.url).path))
        if req.url.split('?')[0] == endpoint:
            calls.append(req.url)

    page.context.route('**/*', guard)
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.on('dialog', lambda dialog: (errors.append(dialog.message), dialog.dismiss()))
    page.goto(base)
    login = page.locator('[autocomplete=current-password]')
    login.fill(password)
    login.press('Enter')
    page.locator('aside nav').wait_for(state='attached')
    credentials.append(page.evaluate("localStorage.getItem('jewel_token')"))
    page.context.on('request', record)
    locale = page.locator('select:has(option[value="zh-TW"])').first
    view = page.locator('#view')
    form = view.get_by_role('search')
    outcome, prefix, search, clear = [form.locator(f'[data-deploy-{key}]')
                                      for key in ('outcome', 'prefix', 'search', 'clear')]
    card = view.locator('.j-card[aria-busy]')
    links = card.locator('a[href^="#/deploys/"]')
    total = card.locator('.j-card-head > span')
    detail = view.locator('.j-deployment-detail')

    def scenario(lang, width, height, state, operator=False):
        page.set_viewport_size(dict(width=width, height=height))
        locale.select_option(lang)
        m = messages[lang]
        visible = restricted if operator else rows
        mobile = width == 390

        def button(key):
            return view.get_by_role('button', name=m[key], exact=True)

        def activate(node):
            node.evaluate("el => el.scrollIntoView({block:'center'})")
            if mobile:
                node.tap()
            else:
                node.press('Enter')

        def layout(stage=None):
            expect(page.locator('html')).to_have_attribute('lang', lang)
            assert view.evaluate('''el => document.documentElement.scrollWidth <= innerWidth &&
                [el, ...el.querySelectorAll('form, label, button, select, input, .j-card, .j-card-head, h2, nav, dl'),
                 ...Array.from(el.querySelectorAll('table'), t => t.parentElement)].every(node => {
                    const box = node.getBoundingClientRect();
                    return box.left >= 0 && box.right <= innerWidth + 1 && node.scrollWidth <= node.clientWidth + 1;
                })'''), (lang, width, stage)
            if stage and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
                page.evaluate('window.scrollTo(0, 0)')
                page.screenshot(path=Path(folder) / f'deployment-search-{width}-{lang}-{stage}.png',
                                full_page=True, animations='disabled')
            assert not errors, errors

        def request(action, filters, status=200, **cursor):
            expected = dict(limit='25', **filters, **cursor)
            with page.expect_response(lambda r: r.url.split('?')[0] == endpoint) as event:
                action()
            response = event.value
            assert calls == [response.url], calls
            calls.clear()
            params = parse_qsl(urlsplit(response.url).query, keep_blank_values=True)
            assert sorted(params) == sorted(expected.items()), (params, expected)
            assert response.status == status and response.request.method == 'GET'
            assert response.headers['cache-control'] == 'private, no-store'
            return response.json()

        def check(action, matches, filters, **cursor):
            body = request(action, filters, **cursor)
            start = 25 if 'before' in cursor else 0
            items = matches[start:start + 25]
            older, newer = len(matches) > start + 25, start > 0
            assert body == dict(items=items, counts=counts(matches), older=older, newer=newer, missing=False), (
                lang, width, filters, cursor, body.get('counts'))
            expect(card).to_have_attribute('aria-busy', 'false')
            expect(total).to_have_text(f"{len(matches)} {m['records']}")
            expect(outcome).to_have_value(filters.get('outcome', ''))
            expect(prefix).to_have_value(filters.get('prefix', ''))
            applied = card.locator('.j-card-head')
            expect(applied).to_contain_text(m['terms'][filters['outcome']] if 'outcome' in filters else m['all'])
            if 'prefix' in filters:
                expect(applied).to_contain_text(filters['prefix'])
            expect(links).to_have_count(len(items))
            assert links.evaluate_all('els => els.map(a => a.hash)') == ['#/deploys/' + r['id'] for r in items]
            if not items:
                expect(card.get_by_text(m['noMatches'], exact=True)).to_be_visible()
            if older or newer:
                expect(button('inboxNext')).to_be_enabled(enabled=older)
                expect(button('inboxPrevious')).to_be_enabled(enabled=newer)
            else:
                expect(card.locator('nav')).to_have_count(0)
            layout()

        def draft(filters):
            outcome.select_option(filters.get('outcome', ''))
            if mobile:
                activate(prefix)
            prefix.fill(filters.get('prefix', ''))
            expect(search).to_be_enabled()
            assert not calls, calls

        def submit():
            activate(search if mobile else prefix)

        def find(matches, **filters):
            draft(filters)
            check(submit, matches, filters)

        def rejection_and_recovery(item):
            first = dict(outcome='failed', prefix=item['id'][:16].upper())
            find([item], **first)
            hold_next_search(page, endpoint)
            assert request(lambda: activate(button('refresh')), first)['items'] == [item]
            page.wait_for_function('() => !!window.releaseSearch')
            expect(links).to_have_count(0)
            # Same revision prefix, different outcomes; a valid page for either
            # a different prefix or a different outcome must fail closed.
            filters = dict(outcome='failed', prefix='Release_%25')
            match = rows[-4]
            draft(filters)
            denied = dict(code='forbidden', error='Forbidden', message='Forbidden', details=dict(http_status=403))
            page.route(endpoint + '?*', lambda route: route.fulfill(status=403, json=denied,
                       headers={'cache-control': 'private, no-store'}), times=1)
            assert request(submit, filters, status=403) == denied

            def rejected():
                expect(button('retry')).to_be_visible()
                expect(links).to_have_count(0)
                expect(total).to_have_count(0)
                expect(card.locator('nav')).to_have_count(0)

            def retry():
                activate(button('retry'))

            rejected()
            assert page.evaluate('window.oldSearch.aborted')
            page.evaluate('() => window.releaseSearch()')
            page.evaluate('() => new Promise(done => requestAnimationFrame(() => requestAnimationFrame(done)))')
            rejected()
            for wrong in (item, rows[-3]):
                def mismatch(route, *, other=wrong):
                    response = route.fetch(max_redirects=0, max_retries=0)
                    assert response.status == 200 and response.json()['items'] == [match]
                    route.fulfill(headers={'cache-control': response.headers['cache-control']},
                                  json=dict(response.json(), items=[other]))

                page.route(endpoint + '?*', mismatch, times=1)
                assert request(retry, filters)['items'] == [wrong]
                rejected()
                expect(card.get_by_text(m['couldNotLoadDataTryAgain'], exact=True)).to_be_visible()
            check(retry, [match], filters)
            print('Late 200, 403, wrong prefix or outcome and retry with the original filters OK')

        check(lambda: page.goto(history), visible, {})
        expect(form).to_have_accessible_name(m['deploymentHistory'])
        # Short labels in the runner's fallback fonts can leave a sub-44px target.
        # Force narrow glyph metrics even when the local font is wider.
        narrow = page.add_style_tag(content='[data-deploy-search], [data-deploy-clear] { font-size: 6px !important }')
        for node in (search, clear):
            box = node.bounding_box()
            assert box and min(box['width'], box['height']) >= 44, ('narrow labels', box)
        narrow.evaluate('node => node.remove()')
        for node, key in ((outcome, 'statusLabel'), (prefix, 'deployPrefix'), (search, 'search'), (clear, 'clear')):
            expect(node).to_have_accessible_name(m[key])
            box = node.bounding_box()
            assert box and min(box['width'], box['height']) >= 44, (key, box)
        for value in ('', *OUTCOMES):
            expect(outcome.locator(f'option[value="{value}"]')).to_have_text(m['terms'][value] if value else m['all'])

        old = rows[-2]
        run_prefix = old['run_id'][:28].upper()
        if operator:
            find([], prefix=run_prefix)
            find([], prefix=rows[0]['revision'])
            find([restricted[-2]], outcome='failed', prefix=old['id'][:16].upper())
            expect(card).not_to_contain_text(old['run_id'][:8])
            with page.expect_response(endpoint + '/' + old['id']) as opened:
                activate(links.first)
            assert opened.value.json()['run_id'] is None
            expect(detail.get_by_text(old['id'], exact=True)).to_be_visible()
            expect(detail.locator('a[href^="#/run/"]')).to_have_count(0)
            layout()
            print('Restricted operator: hidden deployment and Run prefixes return zero; visible detail omits Run OK')
            return

        if lang == 'en' and not mobile:
            prefix.fill('界' * 43)
            expect(search).to_be_disabled()
            expect(form.get_by_role('alert')).to_have_text(m['deployPrefixInvalid'])
            find([rows[2]], outcome='succeeded')
            find([old], prefix=run_prefix)
            find([], outcome='failed', prefix='Release_%2_')
            find([], outcome='succeeded', prefix=old['id'][:16])
            rejection_and_recovery(old)

        matches = rows[5::2] if state == 'failed' else rows[6::2]
        filters = dict(outcome=state, prefix='rELEASE_%' if state == 'failed' else 'bASE_%')
        find(matches, **filters)
        check(lambda: activate(button('refresh')), matches, filters)
        check(lambda: activate(button('inboxNext')), matches, filters, before=matches[24]['id'])
        check(lambda: activate(button('inboxPrevious')), matches, filters, after=matches[25]['id'])
        check(lambda: activate(button('inboxNext')), matches, filters, before=matches[24]['id'])
        check(lambda: activate(clear), rows, {})
        find(matches, **filters)
        check(lambda: activate(button('inboxNext')), matches, filters, before=matches[24]['id'])
        item = matches[-1]
        row = links.last.locator('xpath=ancestor::tr')
        expect(row.locator('.j-chip')).to_have_text([m['terms'][state], m['terms']['failed']])
        expect(row).to_contain_text(item['run_id'][:8])
        expect(links.last).to_contain_text(item['revision'][:12])
        if mobile:
            assert links.last.bounding_box()['height'] >= 44
        layout('results')
        with page.expect_response(endpoint + '/' + item['id']) as opened:
            activate(links.last)
        assert opened.value.status == 200
        received = opened.value.json()
        assert {key: received[key] for key in item} == item
        expect(page).to_have_url(history + '/' + item['id'])
        for text in (item['id'], item['revision'], item['rollback_revision'] or '—'):
            expect(detail.get_by_text(text, exact=True)).to_be_visible()
        expect(detail.locator('.j-card-head .j-chip')).to_have_text(m['terms'][state])
        expect(detail.locator('a[href^="#/run/"]')).to_have_attribute('href', '#/run/' + item['run_id'])
        layout('detail')
        page.goto(base + '/#/')
        metric = view.locator('.j-card').filter(has_text=m['deploymentSuccessRate'])
        summary = counts(rows)
        expect(metric).to_contain_text(f"{summary['succeeded'] / summary['finished']:.0%}")
        expect(metric).to_contain_text(m['deploymentCount'].format(summary['finished']))
        print(f'{lang} {width}x{height}: {state}, 25+2, refresh, previous, clear, detail and dashboard OK')

    for width, height in ((1440, 900), (390, 844)):
        for i, lang in enumerate(messages):
            scenario(lang, width, height, OUTCOMES[(i + (width == 390)) % 2])
    page.evaluate("token => localStorage.setItem('jewel_token', token)", member)
    page.reload()
    page.locator('aside nav').wait_for(state='attached')
    scenario('zh-CN', 390, 844, 'failed', operator=True)
    assert not errors and not calls, (errors, calls)
    assert api('deployments', token=admin) == dict(items=rows)
    assert api('bootstrap', token=admin)['deploymentCounts'] == counts(rows)
    assert db.execute('SELECT count(*) FROM runs').fetchone() == (2,)
    print('Read-only deployment history, original totals and Runs unchanged OK')


def hold_next_search(page, endpoint):
    # Hold a parsed 200 across a new search. Chromium may cancel an outstanding
    # route before Playwright can deliver it, so delay only the JSON promise.
    page.evaluate('''url => {
        const fetch = window.fetch;
        window.fetch = async (input, init) => {
            if (new URL(input, location.href).href.split('?')[0] !== url) return fetch(input, init);
            window.fetch = fetch;
            const response = await fetch(input, init);
            const read = response.json.bind(response);
            response.json = async () => {
                const body = await read();
                window.oldSearch = init.signal;
                await new Promise(resolve => { window.releaseSearch = resolve; });
                return body;
            };
            return response;
        };
    }''', endpoint)


if __name__ == '__main__':
    credentials = []
    with (fixture['instance'](extra_secrets=credentials, config_text='[probes]\ninterval_seconds=0\n')
          as (directory, admin, password),
          closing(sqlite3.connect(directory / 'jewel.db')) as db, sync_playwright() as playwright):
        browser = playwright.chromium.launch(channel='chrome')
        try:
            page = browser.new_page(viewport=dict(width=1440, height=900), has_touch=True, service_workers='block')
            exercise(page, db, admin, password, credentials)
        finally:
            browser.close()
