# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline Chrome acceptance for retrying a failed repository from an import report.

Run with a built Jewel (JEWEL_TEST_BINARY), Playwright, Chrome, OpenSSL, Git
and ssh-keygen. JEWEL_UI_SCREENSHOTS optionally saves masked viewport images.
"""

import base64
import json
import os
import re
import runpy
import secrets
import sqlite3
from contextlib import closing
from pathlib import Path

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
imports = runpy.run_path(str(ROOT / 'scripts/test-import.py'))
Forge, api, git = imports['Forge'], imports['api'], imports['git']
SIZES = ((1440, 900), (390, 844), (360, 800))
LOCALES = ('zh-CN', 'zh-TW', 'en')
REFS = ('for-each-ref', '--format=%(objectname) %(refname)', 'refs/heads', 'refs/tags')
READ_ONLY = '只读仓库需确认复制权限，且实例策略必须允许'


def finished(admin, job):
    return imports['wait']('import-jobs/' + job, admin, lambda j: j['state'] not in ('queued', 'running'))


def batch(admin, index):
    # run_path returns a copy. Rotate the actual fixture's only accepted PAT
    # between terminal jobs, including the credential checked by upload-pack.
    Forge.smart.__globals__['PAT'] = imports['PAT']
    Forge.writable = True
    provider = 'gitee' if index % 2 else 'github'
    host = f'https://{provider}.com/'
    skip = index % 3 == 2
    first = dict(source=host + 'writer/one', owner='admin', name=f'kept-{0 if skip else index}')
    second = dict(source=host + 'team/two', owner='team', name=f'retry-{index}')
    plan = dict(access=dict(provider=provider, pat=imports['PAT']), repositories=[first, second],
                history=index % 4 < 2, collision='skip')
    preview = api('import-jobs/preview', plan, admin)
    assert [p['skip'] for p in preview['items']] == [skip, False]
    # Downgrade team/two at the first real Git transfer. With a skipped
    # sibling this exercises the worker's final permission check instead.
    Forge.on_fetch = lambda: setattr(Forge, 'writable', False)
    ticket = api('import-jobs', dict(plan, confirmation=preview['confirmation']), admin, 202)
    report = finished(admin, ticket['id'])
    sibling, failed = report['items']
    assert not Forge.writable and Forge.on_fetch is None and report['job']['state'] == 'failed'
    assert sibling['item']['state'] == ('skipped' if skip else 'succeeded') and 'retry' not in sibling
    assert failed['item']['state'] == 'failed' and failed['item']['error'] == READ_ONLY
    assert failed['retry'] == dict(remote_id='12', history=plan['history'], job_id=None)
    return report


def check_git(directory, row):
    item, summary = row['item'], row['summary']
    path = directory / 'repos' / item['target_owner'] / (item['target_name'] + '.git')
    assert git(path, *REFS) == git(Forge.src, *REFS)
    assert git(path, 'symbolic-ref', 'HEAD') == b'refs/heads/trunk\n'
    assert b'remote ' not in (path / 'config').read_bytes()
    if summary['history']:
        assert (summary['issues'], summary['pulls']) == (1, 2)
        assert git(path, 'rev-parse', 'refs/jewel/import/pr/8/head') == git(Forge.src, 'rev-parse', 'dev')
    else:
        assert not summary['issues'] and not summary['pulls'] and not git(path, 'for-each-ref', 'refs/jewel/import')


def check_storage(directory, parent, item, child):
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        for table in ('import_queue', 'import_pages', 'import_installs'):
            assert not db.execute('SELECT 1 FROM ' + table).fetchone(), table
        assert db.execute('SELECT job_id FROM import_retries WHERE item_id=?', (item,)).fetchall() == [(child,)]
        events = db.execute("""SELECT json_extract(event,'$.job'), json_extract(event,'$.parent_job'),
            json_extract(event,'$.actor') FROM audit_log WHERE json_valid(event) AND json_extract(event,'$.event')='import.retry'
            AND json_extract(event,'$.item')=?""", (item,)).fetchall()
        assert events == [(child, parent['id'], parent['user_id'])]
    for job in (parent['id'], child):
        assert not (directory / 'imports' / job).exists()


def corrupt_preview(route, index):
    response = route.fetch(max_redirects=0)
    assert response.status == 200
    preview = response.json()
    row, = preview['items']
    changes = [dict(remote_id='11'), dict(owner='admin'), dict(name='wrong'), dict(history=not row['history']),
               dict(source=row['source'].replace('team/two', 'writer/one')), dict(skip=True)]
    if index < len(changes):
        row.update(changes[index])
    elif index == 6:
        preview['confirmation'] = ''
    elif index == 7:
        preview['size_kib'] += 1
    else:
        preview['items'].append(row)
    route.fulfill(json=preview)


def corrupt_readback(route):
    response = route.fetch(max_redirects=0)
    assert response.status == 200
    report = response.json()
    assert report['items'][-1]['retry']['job_id']
    report['items'][-1]['retry']['job_id'] = report['job']['id']
    route.fulfill(json=report)


def activate(control):
    control.evaluate("el => el.scrollIntoView({block:'center'})")
    if control.page.viewport_size['width'] < 700:
        control.tap()
    else:
        control.press('Space' if control.get_attribute('type') == 'checkbox' else 'Enter')


def inspect_view(page, pats, phase):
    assert page.evaluate('''tokens => {
        const visible = [location.href, document.body.innerText,
            ...Array.from(document.querySelectorAll('input:not([type=password]),textarea'),
                el => el.value)].join(' ');
        const storage = JSON.stringify([localStorage, sessionStorage]);
        return !visible.includes(localStorage.jewel_token) &&
            tokens.every(token => !visible.includes(token) && !storage.includes(token));
    }''', pats), 'credential exposed in browser storage, URL or rendered text'
    assert page.evaluate('''() => document.documentElement.scrollWidth <= innerWidth &&
        [...document.querySelectorAll('#view section, [data-import-retry], [data-retry-job], [data-retry-submit]')]
            .every(el => {
                const box = el.getBoundingClientRect();
                return box.left >= 0 && box.right <= innerWidth && el.scrollWidth <= el.clientWidth + 1;
            })'''), (phase, page.viewport_size)
    if phase and (folder := os.getenv('JEWEL_UI_SCREENSHOTS')):
        lang = page.locator('html').get_attribute('lang')
        width = page.viewport_size['width']
        page.screenshot(path=Path(folder) / f'import-retry-{lang}-{width}-{phase}.png',
                        mask=[page.locator('input[type=password]'), page.get_by_text(re.compile(r'\S+@\S+'))],
                        animations='disabled')


def retry(page, admin, directory, original, pats, m, index, *, fail_again=False):
    parent = original['job']
    failed = original['items'][-1]
    item, history = failed['item'], failed['retry']['history']
    key = item['id']
    base = api.__globals__['base']
    root = base + '/api/v1/import-jobs'
    detail = root + '/' + parent['id']
    parent_url = base + '/#/imports/' + parent['id']
    before = api('import-jobs', token=admin)['items']
    pats.append(secrets.token_urlsafe(32))
    pat = pats[-1]
    Forge.smart.__globals__['PAT'] = pat
    selection = dict(source=item['source_url'], owner=item['target_owner'], name=item['target_name'], allow_readonly=True)
    plan = dict(access=dict(provider=parent['provider'], pat=pat), repositories=[selection], history=history,
                collision='fail', retry_item=key)
    writes = []

    def record(request):
        if request.method == 'POST' and request.url.startswith(root) and request.url != root + '/preview':
            writes.append(request)

    page.on('request', record)
    view = page.locator('#view')
    heading = view.get_by_role('heading', name=m['importReport'], exact=True)
    expand = view.locator(f'button[data-retry-item="{key}"]')
    form = view.locator(f'[data-import-retry="{key}"]')
    password = form.locator('input[type=password]')
    consent = form.get_by_role('checkbox', name=m['retryImportReadonly'], exact=True)
    show = form.locator('[data-retry-preview]')
    submit = form.locator('[data-retry-submit]')
    link = view.locator(f'a[data-retry-job="{key}"]')

    def open_form():
        expect(heading).to_be_visible()
        expect(view.locator('[data-retry-item], [data-retry-job]')).to_have_count(1)
        if len(original['items']) == 2:
            sibling = original['items'][0]['item']
            kept = view.locator('section').filter(has_text=sibling['source_url'])
            expect(kept).to_contain_text(m[sibling['state']])
            expect(kept.locator('button, [data-retry-job]')).to_have_count(0)
        expect(expand).to_have_text(m['retryImport'])
        activate(expand)
        expect(form.locator('input, select, textarea')).to_have_count(2)
        expect(password).to_have_accessible_name(m['retryImportPat'].format(m['terms'][parent['provider']]))
        expect(password).to_have_attribute('autocomplete', 'off')
        assert password.input_value() == '' and not consent.is_checked()
        expect(show).to_have_text(m['generatePreview'])
        expect(show).to_be_disabled()
        expect(submit).to_have_count(0)
        password.fill(pat)
        expect(show).to_be_enabled()

    def preview(status=200):
        expected = dict(plan, repositories=[dict(selection, allow_readonly=consent.is_checked())])
        expect(show).to_be_enabled()
        with page.expect_response(root + '/preview') as event:
            activate(show)
        response = event.value
        assert response.status == status and response.request.method == 'POST'
        assert response.request.post_data_json == expected, 'unexpected retry preview request'
        return response.json()

    open_form()
    if index == 1:
        # The same provider login under a new ID must force the form closed.
        Forge.account = dict(imports['WRITER'], id=99)
        with page.expect_response(detail) as conflict:
            preview(409)
        Forge.account = imports['WRITER']
        assert conflict.value.json() == original and not writes
        expect(form).to_have_count(0)
        expect(view.get_by_role('alert')).to_contain_text(m['importPlanChanged'])
        open_form()
    preview(400)
    expect(form.get_by_role('alert')).to_have_text(m['errors'][READ_ONLY])
    expect(submit).to_have_count(0)
    activate(consent)
    expect(consent).to_be_checked()
    page.route(root + '/preview', lambda route: corrupt_preview(route, index), times=1)
    preview()
    expect(form.get_by_role('alert')).to_have_text(m['importPlanChanged'])
    expect(submit).to_have_count(0)
    preview()
    expect(submit).to_be_enabled()
    # A changed permission, a changed PAT and a full reload must each discard confirmation.
    if index % 3 == 0:
        activate(consent)
        expect(consent).not_to_be_checked()
        expect(submit).to_have_count(0)
        activate(consent)
    elif index % 3 == 1:
        password.fill('')
        expect(submit).to_have_count(0)
        password.fill(pat)
    else:
        page.reload()
        open_form()
        activate(consent)
    expect(consent).to_be_checked()
    expect(submit).to_have_count(0)
    result = preview()
    expect(submit).to_be_enabled()
    expect(submit).to_have_text(m['confirmImport'])
    status = form.get_by_role('status')
    for text in (selection['source'], f"{selection['owner']}/{selection['name']}", 'trunk', '5 KiB',
                 m['discussionHistoryIncluded' if history else 'gitOnly'], m['readOnly'], m['privateLabel']):
        expect(status).to_contain_text(text)
    assert result['items'] == [dict(selection, remote_id=failed['retry']['remote_id'], skip=False,
                                   branch='trunk', size_kib=5, history=history)]
    assert result['visibility'] == 'private' and not writes
    status.evaluate("el => el.scrollIntoView({block:'center'})")
    inspect_view(page, pats, None if fail_again else 'preview')
    if fail_again:
        Forge.on_fetch = lambda: setattr(Forge, 'account', imports['OTHER'])

    # Only the browser loses this response. The server really accepted the POST.
    receipts = []

    def lose_receipt(route):
        response = route.fetch(max_redirects=0, max_retries=0)
        assert response.status == 202
        receipts.append(response.json())
        route.abort('failed')

    lost = index % 3 == 2
    if lost:
        page.route(root, lose_receipt, times=1)
        if index == 5:
            page.route(detail, corrupt_readback, times=1)
        with page.expect_response(detail) as readback:
            activate(submit)
        ticket, = receipts
        if index == 5:
            expect(view.get_by_text(m['couldNotLoadDataTryAgain'], exact=True)).to_be_visible()
            expect(view.locator('[data-retry-item], [data-retry-job], [data-import-retry]')).to_have_count(0)
            with page.expect_response(detail) as readback:
                activate(view.get_by_role('button', name=m['refresh'], exact=True))
        assert readback.value.status == 200 and readback.value.request.method == 'GET'
        assert readback.value.json()['items'][-1]['retry']['job_id'] == ticket['id']
        expect(page).to_have_url(parent_url)
        expect(link).to_be_visible()
    else:
        with page.expect_response(root) as accepted:
            activate(submit)
        assert accepted.value.status == 202
        ticket = accepted.value.json()
        expect(page).to_have_url(base + '/#/imports/' + ticket['id'])
    child = ticket['id']
    assert child != parent['id'] and ticket['confirmation'] == result['confirmation']
    expect(view.locator('input[type=password], [data-retry-submit]')).to_have_count(0)
    inspect_view(page, pats, None)
    child_report = finished(admin, child)
    Forge.account = imports['WRITER']
    assert child_report['job']['state'] == ('failed' if fail_again else 'succeeded')
    row, = child_report['items']
    assert all(row['item'][k] == item[k] for k in ('source_url', 'target_owner', 'target_name'))
    if fail_again:
        assert row['retry'] == failed['retry'] and Forge.on_fetch is None
        expect(view.locator(f'button[data-retry-item="{row["item"]["id"]}"]')).to_be_visible(timeout=20000)
    else:
        assert 'retry' not in row and row['summary']['history'] is history
        check_git(directory, row)
    if not lost:
        expect(heading).to_be_visible(timeout=20000)
        page.goto(parent_url)
    expect(link).to_have_attribute('href', '#/imports/' + child)
    if index == 2:
        Forge.restart()
    with page.expect_response(detail) as refreshed:
        page.reload()
    failed['retry']['job_id'] = child
    assert refreshed.value.json() == original, 'original report changed beyond its retry receipt'
    expect(link).to_contain_text(m['viewRetryImport'])
    expect(view.locator('[data-retry-item], [data-import-retry]')).to_have_count(0)
    link.evaluate("el => el.scrollIntoView({block:'center'})")
    inspect_view(page, pats, None if fail_again else 'receipt')
    activate(link)
    expect(page).to_have_url(base + '/#/imports/' + child)
    expect(heading).to_be_visible()
    if fail_again:
        expect(view.locator(f'button[data-retry-item="{row["item"]["id"]}"]')).to_be_visible()
    else:
        expect(view.locator(f'a[href="#/r/{selection["owner"]}~{selection["name"]}"]')).to_be_visible()
        expect(view.locator('[data-retry-item], [data-retry-job], [data-import-retry]')).to_have_count(0)
    inspect_view(page, pats, None)
    page.remove_listener('request', record)
    assert len(writes) == 1 and writes[0].url == root
    assert writes[0].post_data_json == dict(plan, confirmation=result['confirmation']), 'unexpected retry submission'
    assert api('import-jobs', token=admin)['items'] == [child_report['job'], *before]
    check_storage(directory, parent, key, child)
    return child_report


def exercise(browser, directory, admin, pats):
    base = api.__globals__['base']
    imports['storage'](directory, admin, 32)
    Forge.src = imports['fixture'](directory)
    api('organizations', dict(name='Team', slug='team'), admin, 201)
    errors = []

    def local_only(route):
        if not route.request.url.startswith(base + '/') or any(pat in route.request.url for pat in pats):
            errors.append('unexpected URL')
            return route.abort()
        route.continue_()

    for number, lang in enumerate(LOCALES):
        m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
        storage = [dict(name='jewel_token', value=admin), dict(name='jewel_locale', value=lang)]
        for offset, (width, height) in enumerate(SIZES):
            index = number * len(SIZES) + offset
            original = batch(admin, index)
            sibling = original['items'][0]
            kept = directory / 'repos/admin' / (sibling['item']['target_name'] + '.git')
            saved = git(kept, *REFS), kept.stat().st_ino
            # Replaying the successful sibling would now advance its default branch.
            git(Forge.src, 'commit', '--allow-empty', '-m', f'New source revision {index}')
            assert saved[0] != git(Forge.src, *REFS)
            page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                                    is_mobile=width < 700, has_touch=width < 700,
                                    storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
            page.context.route('**/*', local_only)
            page.on('pageerror', lambda error: errors.append('page error'))
            page.set_default_timeout(15000)
            try:
                page.goto(base + '/#/imports/' + original['job']['id'])
                expect(page.locator('html')).to_have_attribute('lang', lang)
                if index == 0:
                    original = retry(page, admin, directory, original, pats, m, index, fail_again=True)
                retry(page, admin, directory, original, pats, m, index)
                assert saved == (git(kept, *REFS), kept.stat().st_ino)
                assert not errors, errors
                print(f'{lang} {width}x{height}: fresh preview, single retry, report refresh and Git refs OK')
            finally:
                page.context.close()
    markers = [pat.encode() for pat in pats] + [base64.b64encode(('oauth2:' + pat).encode()) for pat in pats]
    for path in directory.rglob('*'):
        if path.is_file() and path.name != '.jewel.lock':
            data = path.read_bytes()
            assert not any(marker in data for marker in markers), path.name


if __name__ == '__main__':
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1', GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1')
    pats = [imports['PAT']]
    with imports['oauth']['instance'](Forge, extra_secrets=pats) as (directory, admin, _), sync_playwright() as pw:
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            exercise(browser, directory, admin, pats)
        finally:
            browser.close()
