# SPDX-License-Identifier: GPL-3.0-or-later
"""W17: merge an already approved agent PR in Chrome, entirely on loopback.

Requires Playwright, Chrome, Git, OpenSSL and an embedded-Web JEWEL_TEST_BINARY.
W16 seeds scheduler publication and the held queue in the disposable instance.
We also seed nonzero edit revisions there. Approval, member signatures, merge
and readback use Rust HTTP. Faults affect individual browser responses or the
temporary Git ref/session. Set JEWEL_UI_SCREENSHOTS to retain masked views.
"""

import io
import json
import os
import re
import runpy
import secrets
import sqlite3
import sys
import traceback
from contextlib import closing, contextmanager, redirect_stdout
from pathlib import Path
from urllib.request import HTTPRedirectHandler, ProxyHandler, build_opener, install_opener
from uuid import UUID, uuid4

from playwright.sync_api import expect, sync_playwright


ROOT = Path(__file__).resolve().parents[1]
w16 = runpy.run_path(str(ROOT / 'scripts/test-approve-only-web.py'))
fixture, api, activate, real = (w16[key] for key in ('fixture', 'api', 'activate', 'real'))
PENDING = dict(pattern='limit.txt', username='writer/reviewers', platform=True, approved=False)
SIGNED = dict(PENDING, approved=True, signed_by='signer')
MARKER = 'untrusted-merge-receipt'
DRAFT = 'Keep this draft · 总评草稿'
PROBES = ('source', 'permission', 'approval', 'pool', 'signature', 'conflict')
FAULTS = ('stale', 'lost', 'denied', 'malformed', 'missing', 'revoked')


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args):
        raise AssertionError('Unexpected redirect')


def pins(pull):
    diff = pull['diff']
    return dict(expected_revision=diff['edit_revision'], source_oid=diff['source_oid'], target_oid=diff['target_oid'])


def strict_object(pairs):
    obj = dict(pairs)
    assert len(obj) == len(pairs)
    return obj


class Repository(w16['Repository']):
    def __init__(self, directory, admin, sensitive):
        # W16 uses writer/approval. Make writer an organization so the signer
        # gets only the scoped team endpoint, never general PR access.
        org = api('organizations', dict(name='Writer', slug='writer'), admin, 201)['id']
        super().__init__(directory, admin)
        self.actor = api('auth/me', token=admin)['identity']['user']['id']
        initial = api('admin/members', dict(username='signer'), admin, 201)['initial_password']
        self.member = api('auth/login', dict(username='signer', password=initial))['token']
        password = secrets.token_hex(24)
        sensitive.extend([initial, password, self.member])
        api('auth/change-password', dict(username='signer', password=password), self.member)
        who = api('auth/me', token=self.member)['identity']
        assert who['is_superadmin'] is False and who['user']['kind'] == 'human' and who['user']['username'] == 'signer'
        self.signer = who['user']['id']
        assert self.signer != self.actor
        roles = f'admin/organizations/{org}/members'
        teams = f'admin/organizations/{org}/teams'
        api(roles, dict(user_id=self.signer, role='team_only', expected_revision=api(roles, token=admin)['revision']), admin)
        self.project, = [r for r in api('repositories', token=admin)['items']
                         if r['owner'] == 'writer' and r['name'] == 'approval']
        team = dict(name='reviewers', team_id=None, user_ids=[self.signer],
                    grants=[dict(repository_id=self.project['id'], role='read')],
                    expected_revision=api(teams, token=admin)['revision'])
        self.team = api(teams, team, admin, method='PUT')['items'][0]['id']

    def require_signature(self):
        rules = 'limit.txt @writer/reviewers'
        assert api('repositories/writer/approval/path-approvals', dict(revision=0, rules=rules),
                   self.admin, method='PUT') == dict(revision=1, rules=rules)

    def approve(self, pull, revision):
        path, pr = pull['path'], pull['detail']['id']
        run = pull['detail']['publication']['run_id']
        # Agent PRs cannot be edited via PATCH. Exercise pins other than the
        # server's default zero before any real review or signature exists.
        with closing(sqlite3.connect(self.db)) as db, db:
            db.execute('PRAGMA foreign_keys=ON')
            if revision:
                assert db.execute("UPDATE pull_requests SET edit_revision=? WHERE id=? AND state='open' AND edit_revision=0",
                                  (revision, pr)).rowcount == 1
            assert not db.execute("SELECT 1 FROM run_models WHERE run_id=? AND role='reviewer'", (run,)).fetchone()
        pull['detail'] = api(path, token=self.admin)
        pull['diff'] = api(path + '/diff', token=self.admin)
        assert pull['detail']['edit_revision'] == pull['diff']['edit_revision'] == revision
        assert pull['diff']['path_approvals'] == dict(items=[PENDING])
        assert pull['diff']['source_oid'] == pull['detail']['publication']['source_oid']
        assert pull['diff']['target_oid'] == self.target and pull['pool']['run_id'] is None
        assert api('runs/' + run, token=self.admin)['state'] == 'Reviewing'
        text = 'Reviewed · ' + pull['detail']['title']
        review = api(path + '/reviews', dict(pins(pull), decision='approve', body=text), self.admin, 201)
        assert review == dict(id=str(UUID(review['id'])), pull_request_id=pr, submitted_at=review['submitted_at'],
                              reviewer='admin', decision='approve', body=text, edit_revision=revision,
                              source_oid=pull['diff']['source_oid'], target_oid=self.target)
        assert review['submitted_at']
        pull['review'] = review
        self.verify(pull, self.actor, [review])

    def sign(self, pull):
        path = pull['path'] + '/team-approval'
        pending = api(path, token=self.member)
        diff = pull['diff'].copy()
        assert diff.pop('path_approvals') == dict(items=[PENDING])
        assert pending == dict(diff, policy_revision=1, assignment_revision=pending['assignment_revision'], items=[PENDING])
        body = dict(pins(pull), policy_revision=1, assignment_revision=pending['assignment_revision'])
        assert api(path, body, self.member) == dict(pending, items=[SIGNED])
        pull['diff'] = dict(diff, path_approvals=dict(items=[SIGNED]))
        assert api(pull['path'] + '/diff', token=self.admin) == pull['diff']

    def merged(self, pull, result):
        path, before, diff = pull['path'], pull['detail'], pull['diff']
        assert result.status == 200 and result.headers['cache-control'] == 'private, no-store'
        assert result.headers['content-type'].partition(';')[0] == 'application/json'
        receipt = json.loads(result.body(), object_pairs_hook=strict_object)
        detail = api(path, token=self.admin)
        assert receipt['updated_at'] and type(receipt['edit_revision']) is int
        assert detail == dict(before, state='merged', updated_at=receipt['updated_at'])
        assert receipt == {k: v for k, v in detail.items() if k != 'publication'}
        after = dict(diff, merge_oid=self.git('rev-parse', 'refs/heads/main'), merge_method='merge')
        assert after.pop('path_approvals') == dict(items=[SIGNED])
        pull.update(detail=detail, diff=after)

    def verify_merged(self, pull):
        path, detail, diff = pull['path'], pull['detail'], pull['diff']
        pr, run = detail['id'], detail['publication']['run_id']
        source, target, merged = diff['source_oid'], diff['target_oid'], diff['merge_oid']
        assert api(path, token=self.admin) == detail and api(path + '/diff', token=self.admin) == diff
        assert api(path + '/reviews', token=self.admin) == dict(items=[pull['review']])
        assert api('runs/' + run, token=self.admin)['state'] == 'Merged'
        assert self.target == target and self.git('rev-parse', 'refs/heads/main') == merged
        tree = self.git('rev-parse', source + '^{tree}')
        assert self.git('log', '-1', '--format=%P', merged) == f'{target} {source}'
        assert self.git('rev-parse', merged + '^{tree}') == tree
        assert self.git('rev-parse', 'refs/heads/' + detail['source_branch']) == source
        assert self.git('rev-parse', 'refs/jewel/runs/' + run) == detail['publication']['checkpoint']
        with closing(sqlite3.connect(self.db.resolve().as_uri() + '?mode=ro', uri=True)) as db:
            db.execute('BEGIN')
            assert not db.execute('SELECT 1 FROM merge_intents WHERE pr_id=?', (pr,)).fetchone()
            assert db.execute('SELECT source_oid,target_oid,merge_oid,method FROM merge_revisions WHERE pr_id=?',
                              (pr,)).fetchall() == [(source, target, merged, 'merge')]
            assert db.execute('SELECT id FROM reviews WHERE pull_request_id=?', (pr,)).fetchall() == [(pull['review']['id'],)]
            assert db.execute('SELECT state FROM run_events WHERE run_id=? ORDER BY sequence DESC LIMIT 3',
                              (run,)).fetchall() == [('Merged',), ('Merging',), ('Approved',)]
            events = [json.loads(row[0], object_pairs_hook=strict_object) for row in db.execute(
                'SELECT event FROM audit_log WHERE event LIKE ? ORDER BY id', ('%' + pr + '%',))]
        reviewed, signed, landed = [e for e in events if e['event'] in (
            'pull_request.reviewed', 'path_approval.signed', 'pull_request.merged', 'pull_request.merge_aborted')]
        version = dict(source_oid=source, target_oid=target, edit_revision=diff['edit_revision'])
        assert reviewed == dict(version, event='pull_request.reviewed', actor=self.actor, pull_request_id=pr,
                                review_id=pull['review']['id'], decision='approve', inline=False, severity=None)
        assert signed == dict(version, event='path_approval.signed', actor=self.signer, pull_request_id=pr,
                              team_id=self.team, repository_id=self.project['id'], pattern='limit.txt', policy_revision=1)
        assert landed == dict(version, event='pull_request.merged', id=pr, actor=self.actor, recovered=False,
                              attempt=str(UUID(landed['attempt'])), tree_oid=tree, merge_oid=merged, method='merge',
                              path_approvals=[SIGNED], job_id=None)
        assert self.git('rev-parse', 'refs/jewel/merges/' + landed['attempt']) == merged
        self.target = merged  # Build the next PR on the real merge, never reset main.


class Session(w16['Session']):
    def inspect(self, phase, anchor):
        anchor.evaluate("el => el.scrollIntoView({block:'center'})")
        assert self.page.evaluate('''marker => document.documentElement.scrollWidth <= innerWidth &&
            !document.body.innerHTML.includes(marker) && !JSON.stringify([localStorage,sessionStorage]).includes(marker)
        ''', MARKER)
        if folder := os.getenv('JEWEL_UI_SCREENSHOTS'):
            self.page.screenshot(path=Path(folder) / f'merge-approved-{self.lang}-{self.width}-{phase}.png',
                                 animations='disabled', mask=[self.page.locator('input,textarea')])

    def controls(self, repo):
        for kind in ('feature', 'agent/unpublished', 'auto', 'manual'):
            pull = repo.pull('Before approval ' + kind, kind)
            self.open(pull)
            expect(self.direct).to_have_count(0)
            expect(self.status).to_have_count(0)
            if kind == 'manual':
                expect(self.only).to_be_enabled()
            else:
                expect(self.only).to_have_count(0)
            if kind == 'auto':
                expect(self.combined).to_have_count(0)
                expect(self.page.get_by_text(self.m['onHoldTheQueueWillSkipThis'], exact=True)).to_be_visible()
            else:
                expect(self.combined).to_be_enabled()
            repo.verify(pull, None, [])
        assert not self.writes

    def blocked(self):
        expect(self.page.locator('button[data-merge-approved]:enabled:visible')).to_have_count(0)
        expect(self.combined).to_have_count(0)

    def alert(self, message):
        alert = self.page.get_by_role('alert').filter(has_text=message)
        expect(alert).to_be_visible()
        expect(alert.get_by_role('button', name=self.m['refresh'], exact=True)).to_be_enabled()
        self.blocked()
        return alert

    def unsigned(self, pull):
        self.open(pull, [pull['review']])
        expect(self.status).to_have_text(self.m['approvedCurrentVersion'])
        expect(self.only).to_be_disabled()
        pending = self.page.locator('li').filter(has_text='@writer/reviewers')
        expect(pending).to_contain_text(self.m['awaitingSignature'])
        self.blocked()
        self.inspect('unsigned', self.status)

    def ready(self, pull, *, reload):
        self.open(pull, [pull['review']], reload=reload)
        self.approved(pull['review'])
        expect(self.page.get_by_text(self.m['teamSignedBy'].format('signer'), exact=True)).to_be_visible()
        expect(self.page.locator('.j-review-actions button[data-merge-approved]')).to_have_count(1)
        expect(self.direct).to_have_text(self.m['mergeApproved'])
        expect(self.direct).to_be_visible()
        assert self.direct.evaluate('''el => {
            const b = el.getBoundingClientRect();
            return b.left >= -1 && b.right <= innerWidth + 1 && el.scrollWidth <= el.clientWidth + 1 &&
                   (innerWidth > 390 || Math.min(b.width, b.height) >= 44);
        }''')

    def inputs(self):
        for text in (' ', '/hold', ' /unhold ', '/retest', DRAFT):
            self.editor.fill(text)
            expect(self.direct).to_be_disabled()
            self.direct.evaluate('el => el.click()')
        activate(self.page.get_by_test_id('summary-draft-save'))
        expect(self.editor).to_have_value('')
        activate(self.page.get_by_test_id('summary-draft-restore'))
        expect(self.editor).to_have_value(DRAFT)
        expect(self.page.locator('[data-summary-draft]')).to_have_attribute('data-summary-draft', 'restored')
        for control in (self.only, self.changes, self.direct):
            expect(control).to_be_disabled()
        self.editor.fill('')
        expect(self.direct).to_be_disabled()
        activate(self.page.get_by_test_id('summary-draft-discard'))
        expect(self.direct).to_be_enabled()
        assert not self.writes and not self.errors

    def decisions(self, pull):
        # Isolate UI eligibility from the Rust gate. A later change request
        # supersedes this actor's approval or blocks another actor's merge.
        review = pull['review']
        changes = dict(review, id=str(uuid4()), decision='request_changes', body='Needs changes')
        for history, approved in (([dict(review, reviewer='another')], False), ([review, changes], False),
                                  ([review, dict(changes, reviewer='another')], True)):
            url = self.root + pull['path'] + '/reviews'
            self.page.route(url, lambda r, *, items=history: r.fulfill(
                json=dict(items=items), headers={'Cache-Control': 'private, no-store'}), times=1)
            self.open(pull, history, reload=True)
            if approved:
                expect(self.status).to_be_visible()
                expect(self.only).to_be_disabled()
                self.blocked()
            else:
                expect(self.direct).to_have_count(0)
                expect(self.status).to_have_count(0)
                expect(self.only).to_be_enabled()
                expect(self.combined).to_be_enabled()
        assert not self.writes and not self.errors

    def conflict(self, pull):
        diff = dict(pull['diff'], path_approvals=dict(conflict=True, paths=['limit.txt']))
        self.page.route(self.root + pull['path'] + '/diff', lambda r: r.fulfill(
            json=diff, headers={'Cache-Control': 'private, no-store'}), times=1)
        self.open(dict(pull, diff=diff), [pull['review']], reload=True)
        expect(self.page.get_by_role('region', name=self.m['terms']['mergeconflict'])).to_be_visible()
        expect(self.status).to_be_visible()
        expect(self.only).to_be_disabled()
        self.blocked()
        assert not self.writes and not self.errors

    def preflight(self, repo, pull, probe):
        page = self.page
        url = self.root + pull['path']
        if probe == 'source':
            with repo.rework(pull) as moved, page.expect_response(url + '/diff') as changed:
                activate(self.direct)
            assert real(changed.value)['source_oid'] == moved
        else:
            # Change only one read after displaying a genuine signed version.
            if probe in ('permission', 'agent'):
                endpoint = self.root + 'auth/me'
                actor = dict(self.identity, is_superadmin=False) if probe == 'permission' else dict(
                    self.identity, user=dict(self.identity['user'], kind='agent'))
                body = dict(identity=actor)
            elif probe == 'approval':
                endpoint, body = url + '/reviews', dict(items=[dict(pull['review'], reviewer='another')])
            elif probe == 'pool':
                endpoint = url + '/merge-pool'
                body = dict(pull['pool'], run_id=pull['detail']['publication']['run_id'], held=True, state='Reviewing')
            elif probe == 'revision':
                endpoint, body = url, dict(pull['detail'], edit_revision=pull['diff']['edit_revision'] + 1)
            else:
                gate = {'signature': dict(items=[PENDING]), 'conflict': dict(conflict=True, paths=['limit.txt']),
                        'signer': dict(items=[dict(SIGNED, signed_by='another')])}[probe]
                endpoint, body = url + '/diff', dict(pull['diff'], path_approvals=gate)
            page.route(endpoint, lambda r: r.fulfill(json=body), times=1)
            with page.expect_response(endpoint) as changed:
                activate(self.direct)
            assert changed.value.request.method == 'GET' and changed.value.json() == body
        key = 'accessDenied' if probe in ('permission', 'agent') else 'branchesChangedReviewTheDiffAndApprovals'
        self.alert(self.m[key])
        assert not self.errors and not self.writes
        self.ready(pull, reload=True)

    def start(self, pull):
        page = self.page
        url = self.root + pull['path']
        self.allowed = url + '/merge'
        before = len(self.writes)
        me = self.root + 'auth/me'
        expected = {url: pull['detail'], url + '/reviews': dict(items=[pull['review']]),
                    url + '/merge-pool': pull['pool'], url + '/diff': pull['diff'], me: dict(identity=self.identity)}
        reads = []

        def preflight(response):
            if len(self.writes) == before and response.url in expected:
                reads.append(response)

        page.on('response', preflight)
        try:
            with page.expect_request(lambda r: r.method == 'POST' and r.url == url + '/merge') as sent:
                activate(self.direct)
        finally:
            page.remove_listener('response', preflight)
        assert {r.url for r in reads} == set(expected)
        for response in reads:
            assert response.request.method == 'GET' and response.request.redirected_from is None
            assert response.status == 200 and 'no-store' in response.headers['cache-control']
            assert response.json() == expected[response.url]
        for control in (self.direct, self.only, self.changes, self.editor):
            expect(control).to_be_disabled()
        self.direct.evaluate('el => el.click()')
        body = json.loads(sent.value.post_data, object_pairs_hook=strict_object)
        assert body == dict(pins(pull), method='merge') and type(body['expected_revision']) is int
        assert sent.value.headers['content-type'] == 'application/json' and sent.value.redirected_from is None
        assert sent.value.frame == page.main_frame and sent.value.headers['authorization'] == 'Bearer ' + self.token
        assert self.writes[before:] == [('POST', url + '/merge')] and not self.errors
        route, = self.held
        self.held.clear()
        return route

    @contextmanager
    def readback(self, pull):
        url = self.root + pull['path']
        page = self.page
        with (page.expect_response(url) as detail, page.expect_response(url + '/reviews') as reviews,
              page.expect_response(url + '/merge-pool') as pool, page.expect_response(url + '/diff') as diff):
            yield
        assert real(detail.value) == pull['detail'] and real(reviews.value) == dict(items=[pull['review']])
        assert real(pool.value) == pull['pool'] and real(diff.value) == pull['diff']

    def history(self, pull, phase):
        page, diff = self.page, pull['diff']
        expect(page.locator('.j-diff')).to_contain_text(pull['detail']['title'])
        expect(page.get_by_text(self.m['thisPullRequestHasEnded'], exact=True)).to_be_visible()
        pair = diff['source_oid'] + ' → ' + diff['target_oid']
        expect(page.locator(f'p[title="{pair}"]')).to_be_visible()
        commit = page.locator(f'p[title="{diff["merge_oid"]}"]')
        expect(commit).to_have_text(self.m['mergeCommit'] + ' ' + diff['merge_oid'][:8])
        row = page.locator('[data-review-id]')
        expect(row).to_have_count(1)
        expect(row).to_have_attribute('data-review-id', pull['review']['id'])
        expect(row).to_have_attribute('data-current', 'true')
        expect(row).to_have_attribute('data-decision', 'approve')
        expect(row.get_by_text(pull['review']['body'], exact=True)).to_be_visible()
        for control in (self.only, self.direct, self.combined, self.changes, self.status):
            expect(control).to_have_count(0)
        self.inspect(phase, commit)

    def land(self, repo, pull, fault=None):
        route = self.start(pull)
        page = self.page
        url = route.request.url
        if fault == 'revoked':
            api('auth/logout', {}, self.token, 204)
            with page.expect_response(url) as rejected:
                route.continue_()
            assert rejected.value.status == 401 and rejected.value.json()['code'] == 'authentication_required'
            expect(page.locator('[autocomplete=current-password]')).to_be_visible()
            assert page.evaluate("!localStorage.getItem('jewel_token')")
            page.reload()
            expect(page.locator('[autocomplete=current-password]')).to_be_visible()
        elif fault in ('denied', 'stale', 'missing'):
            with page.expect_response(self.root + pull['path'] + '/reviews') as history:
                if fault == 'stale':
                    with repo.rework(pull), page.expect_response(url) as rejected:
                        route.continue_()
                    assert rejected.value.status == 409 and rejected.value.json()['code'] == 'pull_request_changed'
                elif fault == 'denied':
                    route.fulfill(status=403, json=dict(code='forbidden', message=MARKER, error=MARKER,
                                                        details=dict(http_status=403)))
                else:
                    # A valid-looking 200, but no change in the real readback.
                    fake = dict(pull['detail'], state='merged')
                    fake.pop('publication')
                    route.fulfill(status=200, json=fake)
            assert real(history.value) == dict(items=[pull['review']])
            message = {'denied': self.m['errors']['forbidden'], 'stale': self.m['errors']['pull_request_changed'],
                       'missing': self.m['pullUnconfirmed']}[fault]
            alert = self.alert(message)
            self.inspect(fault, alert)
            self.ready(pull, reload=True)
        else:
            with self.readback(pull):
                if fault:
                    # Let Rust commit exactly once, then lose or corrupt its receipt.
                    result = route.fetch(timeout=30000, max_redirects=0, max_retries=0)
                    assert result.status == 200
                    if fault == 'lost':
                        route.abort('failed')
                    else:
                        assert fault == 'malformed'
                        route.fulfill(status=200, json=dict(result.json(), id=MARKER))
                else:
                    with page.expect_response(url) as response:
                        route.continue_()
                    result = response.value
                    assert result.request.method == 'POST'
                repo.merged(pull, result)
            self.history(pull, fault or 'merged')
            if fault:
                self.alert(self.m['pullUnconfirmed'])
            else:
                expect(page.get_by_text(self.m['pullUnconfirmed'], exact=True)).to_have_count(0)
            with self.readback(pull):
                page.reload()
            self.history(pull, (fault or 'merged') + '-reload')
            expect(page.get_by_text(self.m['pullUnconfirmed'], exact=True)).to_have_count(0)
            repo.verify_merged(pull)
            return
        repo.verify(pull, repo.actor, [pull['review']])
        assert api('runs/' + pull['detail']['publication']['run_id'], token=repo.admin)['state'] == 'Reviewing'


def run(browser, repo, base, password, sensitive, case, index, probe, fault):
    lang, width, height = case
    storage = [dict(name='jewel_locale', value=lang)]
    page = browser.new_page(viewport=dict(width=width, height=height), service_workers='block',
                            is_mobile=width == 390, has_touch=width == 390,
                            storage_state=dict(cookies=[], origins=[dict(origin=base, localStorage=storage)]))
    try:
        page.context.route('**/*', lambda r: r.continue_() if r.request.url.startswith(base + '/') else r.abort())
        ui = Session(page, base, case, 'admin', password, sensitive)
        assert ui.identity['user']['id'] == repo.actor and ui.identity['must_change_password'] is False
        assert ui.m['mergeApproved'] not in ('', ui.m['approveOnly'], ui.m['approveAndMerge'])
        if lang == 'en':
            assert ui.m['mergeApproved'] == 'Merge approved version'
        if index == 1:
            ui.controls(repo)
            repo.require_signature()
        normal = repo.pull(f'{lang} {width} approved')
        repo.approve(normal, index - 1)
        ui.unsigned(normal)
        repo.sign(normal)
        if index == 1:
            ui.decisions(normal)
            ui.conflict(normal)
        ui.ready(normal, reload=True)
        ui.inputs()
        ui.preflight(repo, normal, probe)
        if probe == 'signature':
            ui.preflight(repo, normal, 'signer')
        if lang == 'en':
            ui.preflight(repo, normal, 'agent' if width == 390 else 'revision')
        ui.inspect('ready', ui.direct)
        ui.land(repo, normal)
        failed = repo.pull(f'{lang} {width} {fault}')
        repo.approve(failed, index + 10)
        repo.sign(failed)
        ui.ready(failed, reload=False)
        ui.land(repo, failed, fault)
        assert ui.writes == [('POST', ui.root + p['path'] + '/merge') for p in (normal, failed)]
        assert not ui.errors and not ui.held and ui.allowed is None
        if fault != 'revoked':
            api('auth/logout', {}, ui.token, 204)
    finally:
        page.context.close()


def main():
    os.environ.update(NO_PROXY='127.0.0.1', no_proxy='127.0.0.1')
    install_opener(build_opener(ProxyHandler({}), NoRedirect()))
    sensitive = [fixture['STATIC'], MARKER, DRAFT]
    with fixture['instance'](extra_secrets=sensitive) as (directory, admin, password), sync_playwright() as pw:
        base = api.__globals__['base']
        assert re.fullmatch(r'http://127\.0\.0\.1:\d+', base)
        sensitive.extend([admin, password])
        repo = Repository(directory, admin, sensitive)
        browser = pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1', '--proxy-bypass-list=127.0.0.1',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])
        try:
            for index, (case, probe, fault) in enumerate(zip(w16['CASES'], PROBES, FAULTS, strict=True), 1):
                run(browser, repo, base, password, sensitive, case, index, probe, fault)
            api('auth/logout', {}, repo.member, 204)
        finally:
            browser.close()


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit('Enable Python assertions')
    try:
        with redirect_stdout(io.StringIO()):
            main()
    except Exception as error:
        frames = traceback.extract_tb(error.__traceback__)
        lines = [f'{Path(f.filename).name}:{f.lineno}' for f in frames if Path(f.filename).resolve().parent == ROOT / 'scripts']
        print(f'Merge approved Chrome failed: {type(error).__name__}, {lines}', file=sys.stderr)
        sys.exit(1)
    print('Merge approved Chrome: six locale/viewport pairs, pinned merge, Git, reload and no second review or replay OK')
