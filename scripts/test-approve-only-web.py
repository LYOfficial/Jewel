# SPDX-License-Identifier: GPL-3.0-or-later
"""W16: Chrome, Playwright, Git, OpenSSL and an embedded-Web JEWEL_TEST_BINARY.

Only the scheduler's publication and held auto queue are seeded in SQLite.
The 403, changed preflight identity and damaged/lost receipts are browser fault injections. The stale
branch, revoked session and persisted approvals exercise the local Rust server.
Set JEWEL_UI_SCREENSHOTS to save views of the disposable repository.
"""

import io
import json
import os
import re
import runpy
import secrets
import sqlite3
import subprocess
import sys
import traceback
from contextlib import closing, contextmanager, redirect_stdout
from pathlib import Path
from urllib.request import ProxyHandler, build_opener, install_opener
from uuid import UUID

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
checkpoints = runpy.run_path(str(ROOT / 'scripts/test-checkpoint-pages-web.py'))
fixture, api = checkpoints['fixture'], checkpoints['api']  # test-oauth.py, including its real login and log checks
activate, real, commit = checkpoints['activate'], checkpoints['real'], checkpoints['commit']
CASES = checkpoints['CASES']
FAULTS = ('denied', 'lost', 'stale', 'malformed', 'missing', 'revoked')
PREFLIGHT = {'en': 'agent', 'zh-CN': 'denied', 'zh-TW': 'stale'}
MARKER = 'untrusted-approve-only-response'
DRAFT = 'Draft only · 这是总评草稿'


class Repository:
    def __init__(self, directory, admin):
        self.admin = admin
        self.db = directory / 'jewel.db'
        self.repo = directory / 'repos/writer/approval.git'
        repo = api('repositories', dict(owner='writer', name='approval', visibility='private'), admin, 201)['repository']
        assert repo['visibility'] == 'private' and repo['default_branch'] == 'main'
        self.git('fast-import', '--quiet', data=commit('refs/heads/main', 0, 'Base', {'limit.txt': 'before\n'}))
        self.target = self.git('rev-parse', 'refs/heads/main')

    def git(self, *args, data=''):
        env = {k: v for k, v in os.environ.items() if not k.upper().startswith('GIT_')}
        env.update(GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)
        return subprocess.check_output(['git', *args], cwd=self.repo, env=env, input=data.encode(),
                                       timeout=20, stderr=subprocess.PIPE).decode().strip()

    def pull(self, title, kind='manual'):
        project = dict(owner='writer', repository='approval', title=title)
        run = None
        if kind in ('manual', 'auto'):
            task = api('tasks', dict(project, merge_policy='auto' if kind == 'auto' else 'human_required'),
                       self.admin, 201)['id']
            run = api(f'tasks/{task}/runs', {}, self.admin, 201)['id']
        branch = 'agent/' + run if run else kind
        ref = 'refs/heads/' + branch
        self.git('fast-import', '--quiet', data=commit(ref, 1, title, {'limit.txt': title + '\n'}, self.target))
        source = self.git('rev-parse', ref)
        if run:
            files = checkpoints['bundle'](run, source, 1)
            bundle = dict(business_commit=source, files=[dict(path=k, content=v) for k, v in files.items()])
            checkpoint = api(f'runs/{run}/checkpoints', bundle, self.admin, 201)['commit_id']
            assert self.git('rev-parse', 'refs/jewel/runs/' + run) == checkpoint
        pr = api('pull-requests', dict(project, source_branch=branch, target_branch='main'), self.admin, 201)['id']
        path = 'pull-requests/' + pr
        assert 'publication' not in api(path, token=self.admin)
        if run:
            event = json.dumps(dict(kind='agent.published', pull_request_id=pr, source_oid=source))
            with closing(sqlite3.connect(self.db)) as db, db:
                db.execute('PRAGMA foreign_keys=ON')
                db.execute("INSERT INTO agent_dispatch(run_id,pr_id,phase) VALUES(?,?,'review')", (run, pr))
                db.execute("UPDATE runs SET state='Reviewing' WHERE id=?", (run,))
                db.execute("INSERT INTO run_events(run_id,sequence,state,message) SELECT ?,max(sequence)+1,'PrCreated',? "
                           "FROM run_events WHERE run_id=?", (run, event, run))
                if kind == 'auto':
                    db.execute('INSERT INTO merge_pool(run_id,command,held) VALUES(?,?,1)', (run, '["true"]'))
        detail = api(path, token=self.admin)
        assert detail['state'] == 'open' and detail['source_branch'] == branch and detail['target_branch'] == 'main'
        if run:
            assert detail['publication'] == dict(run_id=run, source_oid=source, checkpoint=checkpoint)
        pool = dict(pr_id=pr, run_id=None, candidate=None)
        if kind == 'auto':
            pool.update(run_id=run, state='Reviewing', held=True)
        assert api(path + '/merge-pool', token=self.admin) == pool
        diff = api(path + '/diff', token=self.admin)
        assert diff['pr_id'] == pr and diff['edit_revision'] == detail['edit_revision']
        assert diff['source_oid'] == source and diff['target_oid'] == self.target and '+' + title in diff['patch']
        return dict(path=path, detail=detail, pool=pool, diff=diff)

    @contextmanager
    def rework(self, pull):
        # Move only this run's ref. Restore by compare-and-swap before the next read.
        old = pull['diff']['source_oid']
        ref = 'refs/heads/' + pull['diff']['source_branch']
        self.git('fast-import', '--quiet', data=commit(ref, 2, 'Rework', {'limit.txt': 'rework\n'}, old))
        moved = self.git('rev-parse', ref)
        assert moved != old
        try:
            yield moved
        finally:
            self.git('update-ref', ref, old, moved)

    def verify(self, pull, actor, reviews):
        path, detail, diff = pull['path'], pull['detail'], pull['diff']
        pr = detail['id']
        assert api(path, token=self.admin) == detail
        assert api(path + '/merge-pool', token=self.admin) == pull['pool']
        assert api(path + '/reviews', token=self.admin) == dict(items=reviews)
        assert self.git('rev-parse', 'refs/heads/main', 'refs/heads/' + detail['source_branch']).splitlines() == [
            self.target, diff['source_oid']]
        publication = detail.get('publication')
        if publication:
            assert self.git('rev-parse', 'refs/jewel/runs/' + publication['run_id']) == publication['checkpoint']
        with closing(sqlite3.connect(self.db)) as db:
            events = [json.loads(text) for text, in db.execute('SELECT event FROM audit_log WHERE event LIKE ? ORDER BY id',
                                                               ('%' + pr + '%',))]
            assert not db.execute('SELECT 1 FROM merge_intents WHERE pr_id=?', (pr,)).fetchone()
            rows = db.execute('SELECT r.id,v.reviewer_id,v.source_oid,v.target_oid,r.edit_revision,r.decision '
                              'FROM reviews r JOIN review_revisions v ON v.review_id=r.id WHERE r.pull_request_id=?',
                              (pr,)).fetchall()
        assert not any(e['event'] == 'pull_request.merged' for e in events)
        decisions = [e for e in events if e['event'] == 'pull_request.reviewed']
        assert len(decisions) == len(rows) == len(reviews) <= 1
        if reviews:
            item, = reviews
            audit, = decisions
            assert rows == [(item['id'], actor, diff['source_oid'], self.target, diff['edit_revision'], 'approve')]
            assert audit['actor'] == actor and audit['review_id'] == item['id'] and audit['inline'] is False
            assert all(audit[key] == item[key] for key in ('pull_request_id', 'source_oid', 'target_oid',
                                                           'edit_revision', 'decision'))
            assert item['body'] not in json.dumps(events, ensure_ascii=False) and 'body' not in audit


class Session:
    def __init__(self, page, base, case, username, password, sensitive):
        self.page = page
        lang, width, height = case
        self.lang, self.width = lang, width
        m = self.m = json.loads((ROOT / 'web/src/i18n' / f'{lang}.json').read_text(encoding='utf8'))
        assert m['approveOnly'] != m['approveAndMerge']
        if lang == 'en':
            assert m['approveOnly'] == 'Approve without merging'
        self.root = base + '/api/v1/'
        self.base = base
        self.writes, self.errors, self.held = [], [], []
        self.allowed = None
        page.set_default_timeout(12000)
        page.on('pageerror', lambda _: self.errors.append('page error'))

        def observe(request):
            if not request.url.startswith(base + '/') or any(s in request.url for s in sensitive):
                self.errors.append('unexpected origin or private data in URL')
            if request.method != 'GET':
                self.writes.append((request.method, request.url))

        page.on('request', observe)
        page.goto(base)
        page.locator('[autocomplete=username]').fill(username)
        page.locator('[autocomplete=current-password]').fill(password)
        with page.expect_response(self.root + 'auth/login') as login:
            activate(page.locator('form button[type=submit]'))
        assert login.value.status == 200 and login.value.request.method == 'POST'
        self.token = login.value.json()['token']
        assert self.token and self.token not in sensitive
        sensitive.append(self.token)
        self.identity = api('auth/me', token=self.token)['identity']
        assert self.identity['user']['username'] == username and self.identity['user']['kind'] == 'human'
        assert self.identity['is_superadmin'] is (username == 'admin')
        page.locator('aside nav').wait_for(state='attached')
        expect(page.locator('html')).to_have_attribute('lang', lang)
        assert page.evaluate('[innerWidth, innerHeight]') == [width, height]
        if width == 390:
            assert page.evaluate('navigator.maxTouchPoints > 0')
        assert self.writes == [('POST', self.root + 'auth/login')]
        self.writes.clear()
        page.route(self.root + '**', self.guard)
        self.only = page.locator('[data-approve-only]')
        self.combined = page.get_by_role('button', name=m['approveAndMerge'], exact=True)
        self.direct = page.locator('button[data-merge-approved]')
        self.merge = self.combined.or_(self.direct)
        self.changes = page.get_by_role('button', name=m['requestChanges'], exact=True)
        self.editor = page.get_by_role('textbox', name=m['reviews'], exact=True)
        self.status = page.get_by_role('status').filter(has_text=m['approvedCurrentVersion'])

    def guard(self, route):
        request = route.request
        private = request.url.startswith(self.root + 'pull-requests/') or request.url == self.root + 'auth/me'
        if private and request.headers.get('authorization') != 'Bearer ' + self.token:
            self.errors.append('wrong browser session')
        if request.method == 'GET':
            return route.continue_()
        if request.method == 'POST' and request.url == self.allowed:
            self.allowed = None
            self.held.append(route)
            return
        self.errors.append('unexpected write')
        route.abort()

    def open(self, pull, items=(), *, reload=False):
        page = self.page
        url = self.root + pull['path']
        location = self.base + '/#/pr/' + pull['detail']['id']
        with (page.expect_response(url) as detail, page.expect_response(url + '/reviews') as history,
              page.expect_response(url + '/merge-pool') as pool, page.expect_response(url + '/diff') as diff):
            if reload:
                assert page.url == location
                page.reload()
            else:
                page.goto(location)
        assert real(detail.value) == pull['detail'] and real(pool.value) == pull['pool']
        assert real(history.value) == dict(items=list(items)) and real(diff.value) == pull['diff']
        expect(page.locator('.j-diff')).to_contain_text(pull['detail']['title'])
        expect(page.locator('[data-summary-draft]')).to_have_attribute('data-summary-draft', 'none')
        expect(self.changes).to_be_enabled()
        if publication := pull['detail'].get('publication'):
            link = f"#/run/{publication['run_id']}?checkpoint={publication['checkpoint']}"
            expect(page.locator(f'a[href="{link}"]')).to_be_visible()
        assert not self.errors

    def inspect(self, phase, anchor):
        page = self.page
        anchor.evaluate("el => el.scrollIntoView({block:'center'})")
        assert page.evaluate('''marker => document.documentElement.scrollWidth <= innerWidth &&
            !document.body.innerHTML.includes(marker) && !JSON.stringify([localStorage, sessionStorage]).includes(marker)
        ''', MARKER)
        for button in (self.only, self.merge, self.changes):
            expect(button).to_be_visible()
            assert button.evaluate('''el => {
                const b = el.getBoundingClientRect();
                return b.left >= -1 && b.right <= innerWidth + 1 && el.scrollWidth <= el.clientWidth + 1 &&
                    (innerWidth > 390 || Math.min(b.width,b.height) >= 44);
            }''')
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            page.screenshot(path=Path(folder) / f'approve-only-{self.lang}-{self.width}-{phase}.png',
                            animations='disabled', mask=[page.locator('input,textarea')])

    def draft(self):
        page = self.page
        expect(self.only).to_be_enabled()
        for text in ('/hold', ' /unhold ', '/retest'):
            self.editor.fill(text)
            expect(self.only).to_be_disabled()
        self.editor.fill(DRAFT)
        activate(page.get_by_test_id('summary-draft-save'))
        expect(self.editor).to_have_value('')
        activate(page.get_by_test_id('summary-draft-restore'))
        expect(page.locator('[data-summary-draft]')).to_have_attribute('data-summary-draft', 'restored')
        expect(self.editor).to_have_value(DRAFT)
        expect(page.get_by_role('button', name=self.m['comment'], exact=True)).to_be_enabled()
        for button in (self.only, self.merge, self.changes):
            expect(button).to_be_disabled()
        activate(page.get_by_test_id('summary-draft-discard'))
        expect(self.editor).to_have_value('')
        expect(self.only).to_be_enabled()
        assert not self.writes

    def press(self):
        expect(self.only).to_have_accessible_name(self.m['approveOnly'])
        expect(self.only).to_be_enabled()
        expect(self.merge).to_be_enabled()
        if self.width == 390:
            activate(self.only)
        else:
            self.changes.focus()
            self.page.keyboard.press('Shift+Tab')
            expect(self.only).to_be_focused()
            assert self.only.evaluate("el => el.matches(':focus-visible') && getComputedStyle(el).outlineStyle !== 'none'")
            self.page.keyboard.press('Space')

    def start(self, pull, text):
        page = self.page
        url = self.root + pull['path']
        self.editor.fill(text)
        self.allowed = url + '/reviews'
        before = len(self.writes)
        with (page.expect_response(url) as detail, page.expect_response(url + '/reviews') as history,
              page.expect_response(url + '/merge-pool') as pool, page.expect_response(url + '/diff') as diff,
              page.expect_response(self.root + 'auth/me') as me,
              page.expect_request(lambda r: r.method == 'POST' and r.url == url + '/reviews') as sent):
            self.press()
        assert real(detail.value) == pull['detail'] and real(pool.value) == pull['pool']
        assert real(history.value) == dict(items=[]) and real(diff.value) == pull['diff']
        assert me.value.request.method == 'GET' and me.value.status == 200 and me.value.json()['identity'] == self.identity
        for button in (self.only, self.merge, self.changes, self.editor):
            expect(button).to_be_disabled()
        # Attempt a second activation while the first request is held at the network boundary.
        self.only.evaluate('el => el.click()')
        pins = pull['diff']
        assert sent.value.post_data_json == dict(decision='approve', body=text, expected_revision=pins['edit_revision'],
                                                 source_oid=pins['source_oid'], target_oid=pins['target_oid'])
        assert type(sent.value.post_data_json['expected_revision']) is int
        assert self.writes[before:] == [('POST', url + '/reviews')] and not self.errors
        route, = self.held
        self.held.clear()
        return route

    def approved(self, receipt):
        expect(self.status).to_have_text(self.m['approvedCurrentVersion'])
        expect(self.only).to_be_disabled()
        expect(self.combined).to_have_count(0)
        expect(self.direct).to_be_enabled()
        expect(self.direct).to_have_accessible_name(self.m['mergeApproved'])
        expect(self.editor).to_have_value('')
        row = self.page.locator('[data-review-id]')
        expect(row).to_have_count(1)
        expect(row).to_have_attribute('data-review-id', receipt['id'])
        expect(row).to_have_attribute('data-current', 'true')
        expect(row).to_have_attribute('data-decision', 'approve')
        expect(row.get_by_text(receipt['body'], exact=True)).to_be_visible()
        expect(row.locator('b')).to_have_text('admin · ' + self.m['terms']['approve'])
        self.only.evaluate('el => el.click()')

    def preflight(self, repo, pull, fault):
        """A stale screen must not even issue the review POST."""
        page = self.page
        url = self.root + pull['path']
        if fault == 'stale':
            with repo.rework(pull) as moved, page.expect_response(url + '/diff') as changed:
                self.press()
            assert real(changed.value)['source_oid'] == moved
            message = self.m['branchesChangedReviewTheDiffAndApprovals']
        else:
            # A non-human identity is not issued by the login form. Change only
            # the identity probe, leaving the private PR and all its reads real.
            identity = dict(self.identity, is_superadmin=False) if fault == 'denied' else dict(
                self.identity, user=dict(self.identity['user'], kind='agent'))
            me = self.root + 'auth/me'
            page.route(me, lambda r: r.fulfill(json=dict(identity=identity)), times=1)
            with page.expect_response(me) as changed:
                self.press()
            assert changed.value.request.method == 'GET' and changed.value.json()['identity'] == identity
            message = self.m['accessDenied']
        alert = page.get_by_role('alert').filter(has_text=message)
        expect(alert).to_be_visible()
        expect(self.only).to_be_disabled()
        expect(self.merge).to_be_disabled()
        assert not self.writes and not self.errors
        self.open(pull, reload=True)
        expect(self.only).to_be_enabled()

    def exercise(self, repo, pull, fault=None):
        page, m = self.page, self.m
        self.open(pull)
        expect(self.status).to_have_count(0)
        if not fault:
            self.draft()
            if self.width == 1440:
                self.preflight(repo, pull, PREFLIGHT[self.lang])
            self.inspect('ready', self.only)
        text = 'Reviewed · ' + pull['detail']['title']
        route = self.start(pull, text)
        url = route.request.url
        diff = pull['diff']
        actor = self.identity['user']['id']
        if fault == 'revoked':
            api('auth/logout', {}, self.token, 204)
            with page.expect_response(url) as rejected:
                route.continue_()
            assert rejected.value.status == 401 and rejected.value.json()['code'] == 'authentication_required'
            expect(page.locator('[autocomplete=current-password]')).to_be_visible()
            expect(self.only).to_have_count(0)
            assert page.evaluate("!localStorage.getItem('jewel_token')")
            repo.verify(pull, actor, [])
            return

        expected = []
        with page.expect_response(lambda r: r.url == url and r.request.method == 'GET') as reread:
            if fault == 'denied':
                # Simulate authorization lost after preflight, while the read session remains valid.
                message = m['errors']['forbidden']
                route.fulfill(status=403, json=dict(error=MARKER, message=MARKER, code='forbidden', details=dict(http_status=403)))
            elif fault == 'stale':
                # A concurrent agent commit between preflight and the real POST must yield a Rust 409.
                with repo.rework(pull), page.expect_response(url) as conflict:
                    route.continue_()
                assert conflict.value.status == 409 and conflict.value.json()['code'] == 'reference_changed'
                message = m['errors'][conflict.value.json()['error']]
            elif fault == 'missing':
                # Simulate a plausible 201 with no corresponding review in the real readback.
                message = m['pullUnconfirmed']
                route.fulfill(status=201, json=dict(id=pull['detail']['id'], pull_request_id=pull['detail']['id'],
                              submitted_at='2026-12-21 00:00:00', reviewer='admin', decision='approve', body=text,
                              source_oid=diff['source_oid'], target_oid=diff['target_oid'], edit_revision=diff['edit_revision']))
            else:
                if fault:
                    # Commit once, then lose the response or corrupt only the receipt seen by Chrome.
                    result = route.fetch(timeout=15000, max_redirects=0, max_retries=0)
                    message = m['pullUnconfirmed']
                    if fault == 'lost':
                        route.abort('failed')
                    else:
                        assert fault == 'malformed'
                        route.fulfill(status=201, json=dict(result.json(), target_oid=diff['source_oid'], body=MARKER))
                else:
                    with page.expect_response(url) as created:
                        route.continue_()
                    result = created.value
                    assert result.request.method == 'POST'
                assert result.status == 201 and result.headers['cache-control'] == 'private, no-store'
                item = result.json()
                assert str(UUID(item['id'])) == item['id'] and item['submitted_at']
                assert item == dict(id=item['id'], submitted_at=item['submitted_at'], reviewer='admin',
                                    pull_request_id=diff['pr_id'], decision='approve', body=text,
                                    source_oid=diff['source_oid'], target_oid=diff['target_oid'], edit_revision=diff['edit_revision'])
                expected.append(item)
        assert real(reread.value) == dict(items=expected)
        if fault:
            alert = page.get_by_role('alert').filter(has_text=message)
            expect(alert).to_be_visible()
            expect(self.status).to_have_count(0)
            expect(self.editor).to_have_value(text)
            for button in (self.only, self.merge, self.changes):
                expect(button).to_be_disabled()
            self.inspect(fault, alert)
            with page.expect_response(url) as refreshed:
                activate(alert.get_by_role('button', name=m['refresh'], exact=True))
            assert real(refreshed.value) == dict(items=expected)
            expect(alert).to_have_count(0)
            expect(self.editor).to_have_value(text)
            expect(self.changes).to_be_enabled()
            if expected:
                expect(self.status).to_be_visible()
                expect(self.only).to_be_disabled()
                expect(self.direct).to_be_disabled()  # Unsent text still in editor.
            else:
                expect(self.only).to_be_enabled()
        else:
            self.approved(expected[0])
            self.inspect('approved', self.status)
        self.open(pull, expected, reload=True)
        if expected:
            self.approved(expected[0])
            if not fault:
                self.inspect('reload', self.status)
        else:
            expect(self.only).to_be_enabled()
            expect(self.status).to_have_count(0)
        repo.verify(pull, actor, expected)


def run(browser, repo, base, case, credentials, sensitive, pulls, fault=None):
    lang, width, height = case
    storage = [dict(name='jewel_locale', value=lang)]
    page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                            is_mobile=width == 390, has_touch=width == 390,
                            storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
    try:
        session = Session(page, base, case, *credentials, sensitive)
        for pull in pulls:
            session.open(pull)
            expect(session.only).to_have_count(0)
            expect(session.status).to_have_count(0)
            if pull['pool']['run_id']:
                expect(session.merge).to_have_count(0)
                expect(page.get_by_text(session.m['onHoldTheQueueWillSkipThis'], exact=True)).to_be_visible()
            elif 'publication' not in pull['detail']:
                expect(session.merge).to_be_enabled()
        assert not session.writes
        if fault:
            normal = repo.pull(f'{lang} {width} approval')
            failed = repo.pull(f'{lang} {width} {fault}')
            session.exercise(repo, normal)
            session.exercise(repo, failed, fault)
            assert session.writes == [('POST', session.root + p['path'] + '/reviews') for p in (normal, failed)]
        assert not session.errors and not session.held
        if fault != 'revoked':
            api('auth/logout', {}, session.token, 204)
    finally:
        page.context.close()


def main():
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    install_opener(build_opener(ProxyHandler({})))
    sensitive = [fixture['STATIC'], MARKER, DRAFT]
    with fixture['instance'](extra_secrets=sensitive) as (directory, admin, password), sync_playwright() as pw:
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        initial = api('admin/members', dict(username='writer'), admin, 201)['initial_password']
        member = api('auth/login', dict(username='writer', password=initial))['token']
        secret = secrets.token_hex(24)
        api('auth/change-password', dict(username='writer', password=secret), member)
        sensitive.extend([admin, password, member, initial, secret])
        repo = Repository(directory, admin)
        ordinary = repo.pull('Ordinary change', 'feature')
        unpublished = repo.pull('Unpublished change', 'agent/unpublished')
        auto = repo.pull('Held automatic change', 'auto')
        owned = repo.pull('Member owned change')
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            run(browser, repo, base, CASES[-1], ('writer', secret), sensitive, [owned])
            for case, fault in zip(CASES, FAULTS, strict=True):
                run(browser, repo, base, case, ('admin', password), sensitive, [ordinary, unpublished, auto], fault)
            for pull in (ordinary, unpublished, auto, owned):
                repo.verify(pull, None, [])
        finally:
            browser.close()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    try:
        # The shared OAuth fixture prints a completion notice after its secret scan.
        with redirect_stdout(io.StringIO()):
            main()
    except Exception as error:
        frames = traceback.extract_tb(error.__traceback__)
        lines = [f'{Path(f.filename).name}:{f.lineno}' for f in frames if Path(f.filename).resolve().parent == ROOT / 'scripts']
        print(f'Approve only Chrome failed: {type(error).__name__}, {lines}', file=sys.stderr)
        sys.exit(1)
    print('Approve only Chrome: six locale/viewport pairs, pinned review, reload, no merge or replay OK')
