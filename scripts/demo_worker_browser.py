# SPDX-License-Identifier: GPL-3.0-or-later
"""Inspect, sign and approve in separate mobile sessions for a disposable deployment."""
from contextlib import ExitStack, closing, contextmanager, suppress
from http.client import HTTPConnection
import re

from playwright.sync_api import expect, sync_playwright

from demo_worker_decision import (ApprovalGuard, BindGuard, CheckGuard, DecisionGuard, DispatchGuard, InvestigationGuard,
                                  MergeGuard, SignatureGuard, TaskGuard)
from demo_worker_release import receipt_json
from demo_worker_verify import ID, require, same_json


@contextmanager
def _private(step):
    # Playwright exceptions can include form values, response bodies and page text.
    try:
        yield
    except Exception:
        raise RuntimeError('Worker browser: ' + step) from None


class _Mobile:
    def __init__(self, port, password, canaries, signer=None):
        self.port = port
        self.base = f'http://127.0.0.1:{port}'
        self.login = self.base + '/api/v1/auth/login'
        self.deployments = self.base + '/api/v1/deployments/'
        self.password = password
        self.signer = signer
        self.username = 'signer' if signer else 'admin'
        self.canaries = canaries
        self.token = self.guard = None
        self.unbound_release = None
        self.failed = self.signing_in = self.confirming = self.comparing = False
        self.writes = []

    def _fail(self, *_):
        self.failed = True

    def _allowed(self, request):
        url, method = request.url, request.method
        data, headers = request.post_data_buffer, request.headers
        content_type = headers.get('content-type', '')
        if method != 'GET':
            self.writes.append(url)
            if url == self.login:
                if not self.signing_in or self.writes != [self.login]:
                    return False
                self.signing_in = False
                return (method == 'POST' and content_type == 'application/json' and 'authorization' not in headers
                        and same_json(receipt_json(data), dict(username=self.username, password=self.password)))
            preview = isinstance(self.guard, BindGuard) and url == self.guard.preview_url
            return (self.guard is not None and self.guard.accept(method, url, data, content_type)
                    and (self.confirming or preview) and self.token is not None
                    and request.frame == self.page.main_frame and request.redirected_from is None
                    and headers.get('authorization') == 'Bearer ' + self.token)
        return (url.startswith(self.base + '/') and data is None and request.frame == self.page.main_frame
                and not any(value in url.encode() for value in self.canaries)
                and ('/rollback-changes' not in url or self.comparing))

    def _route(self, route):
        # Never throw from an event callback or leave an ambiguous write available for retry.
        with suppress(Exception):
            if self._allowed(route.request) and not self.failed:
                route.continue_()
                return
        self._fail()
        with suppress(Exception):
            route.abort()

    def _response(self, response):
        if isinstance(self.guard, TaskGuard) and response.url == self.guard.url:
            # The SPA can open the Run before tap() returns. Pin its first unbound
            # release lookup from the actual creation reply, never from a GET URL.
            try:
                run = self._json(response, 'POST')['id']
                self._expect_unbound(run)
            except Exception:
                self._fail()
            return
        if response.url == self.unbound_release:
            self.unbound_release = None
            # The caller also checks the private error body before leaving the run.
            req = response.request
            if (isinstance(self.guard, (BindGuard, InvestigationGuard, TaskGuard)) and response.status == 404
                    and req.method == 'GET' and req.frame == self.page.main_frame and req.redirected_from is None
                    and req.post_data_buffer is None and self.token and req.headers.get('authorization') == 'Bearer ' + self.token):
                return
            self._fail()
            return
        if (not response.url.startswith(self.base + '/') or response.request.redirected_from is not None
                or not response.ok):
            self._fail()

    def _request_failed(self, request):
        # DeploymentDetail aborts pending polls when submitting or navigating away.
        if request.method != 'GET' or request.failure != 'net::ERR_ABORTED':
            self._fail()

    def start(self, stack):
        pw = stack.enter_context(sync_playwright())
        browser = stack.enter_context(closing(pw.chromium.launch(channel='chrome', args=[
            '--disable-background-networking', '--proxy-server=http://127.0.0.1:1',
            f'--proxy-bypass-list=<-loopback>;127.0.0.1:{self.port}',
            '--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1',
        ])))
        origin = dict(origin=self.base, localStorage=[dict(name='jewel_locale', value='en')])
        context = stack.enter_context(closing(browser.new_context(
            viewport=dict(width=390, height=844), is_mobile=True, has_touch=True, service_workers='block',
            accept_downloads=False, storage_state=dict(cookies=[], origins=[origin]),
        )))
        context.set_default_timeout(9000)
        context.route('**/*', self._route)
        context.route_web_socket('**/*', lambda ws: (self._fail(), ws.close()))
        context.on('weberror', self._fail)
        context.on('dialog', lambda dialog: (self._fail(), dialog.dismiss()))
        context.on('response', self._response)
        context.on('requestfailed', self._request_failed)
        self.page = context.new_page()
        context.on('page', self._fail)
        self.page.on('crash', self._fail)
        self.page.on('console', lambda msg: self._fail() if any(v in msg.text.encode() for v in self.canaries) else None)
        self.detail = self.page.locator('.j-deployment-detail')

    def _json(self, response, method='GET'):
        created = (isinstance(self.guard, (ApprovalGuard, CheckGuard, TaskGuard))
                   and response.url == self.guard.url and method == 'POST')
        require(response.request.method == method and response.status == (201 if created else 200), 'wrong browser receipt')
        if created and isinstance(self.guard, CheckGuard):
            require(response.header_value('cache-control') == 'no-store'
                    and response.header_value('content-type').partition(';')[0] == 'application/json'
                    and response.request.frame == self.page.main_frame and response.request.redirected_from is None,
                    'invalid check receipt')
        if (created and isinstance(self.guard, ApprovalGuard)) or response.url.endswith(('/follow-up', '/merge', '/release')):
            require(response.header_value('cache-control') == 'private, no-store', 'cacheable private receipt')
        raw = response.body()
        require(not any(value in raw for value in self.canaries), 'sensitive browser receipt')
        result = receipt_json(raw)
        require(isinstance(result, dict), 'invalid browser receipt')
        return result

    def _sign_in(self, location):
        page = self.page
        require(page.goto(location).status == 200, 'initial navigation failed')
        page.locator('[autocomplete=username]').fill(self.username)
        password = page.locator('[autocomplete=current-password]')
        password.fill(self.password)
        try:
            with page.expect_response(self.login) as signed:
                self.signing_in = True
                password.press('Enter')
        finally:
            self.signing_in = False
        result = self._json(signed.value, 'POST')
        token = result['token']
        require(re.fullmatch('[A-Za-z0-9_-]{43}', token) and token.encode() not in self.canaries,
                'expected independent browser session')
        self.token = token
        self.canaries.append(token.encode())
        require(result['is_superadmin'] is (self.signer is None) and result['must_change_password'] is False
                and result['user']['username'] == self.username and result['user']['kind'] == 'human'
                and (self.signer is None or result['user']['id'] == self.signer),
                'wrong browser identity')
        expect(page.locator('aside nav')).to_be_attached()
        if page.url != location:
            page.goto(location)

    def download(self, job, artifact):
        from demo_worker_download import PICKER, verify_download

        with _private('check the merged job artifact'):
            self.page.context.add_init_script(script=PICKER)
            self._sign_in(self.base + '/')
            self.check()
            require(verify_download(self.page, self.base, job, artifact, 'Bearer ' + self.token) is True,
                    'incomplete browser download')
            self.check()
            return True

    def review(self, run, reviews, preview):
        from demo_worker_rounds import verify_rounds
        from demo_worker_snapshot import verify_snapshot

        with _private('sign in for read-only review'):
            require(ID.fullmatch(run) and preview['run_id'] == run and len(reviews) == 2
                    and all(r['pull_request_id'] == preview['pr_id'] for r in reviews)
                    and all(reviews[-1][k] == preview[k] for k in ('source_oid', 'target_oid')),
                    'review and preview mismatch')
            self._sign_in(self.base + '/')
        with _private('inspect both review rounds'):
            verify_rounds(self.page, self.base, run, reviews)
            self.check()
        with _private('inspect PR check and reopen preview'):
            verify_snapshot(self.page, self.base, preview)
            self.check()

    def _show(self, deployment, state, health, revision, rollback='—'):
        expect(self.page).to_have_url(self.base + '/#/deploys/' + deployment)
        head = self.detail.locator('.j-card-head')
        expect(head.locator('[role=status]')).to_have_text(state, timeout=9000)
        expect(head.locator('[role=status]')).to_be_visible()
        expect(head.get_by_role('heading', name='deploy-b', exact=True)).to_be_visible()
        for label, value in [('Deployment ID', deployment), ('Revision', revision),
                             ('Rollback revision', rollback), ('Health', health)]:
            field = self.detail.locator(f':scope > dl > dt:text-is("{label}") + dd')
            expect(field).to_be_visible()
            expect(field).to_have_text(value)
        expect(self.detail.get_by_role('alert')).to_have_count(0)
        require(not self.failed, 'unexpected browser activity')

    def approve(self, held: dict, body: dict) -> dict:
        with _private('sign in and check held deployment'):
            require(self.guard is None and self.signer is None, 'invalid deployment session')
            self.guard = DecisionGuard(self.base, held, body)
            self.held = held.copy()
            self.endpoint = self.deployments + held['id']
            with self.page.expect_response(self.endpoint) as detail:
                self._sign_in(self.base + '/#/deploys/' + held['id'])
            require(same_json(self._json(detail.value), self.held), 'different held deployment')
        with _private('open and cancel approval'):
            panel = self.detail.locator(':scope > aside')
            approve = panel.get_by_role('button', name='Approve deployment', exact=True)
            confirm = panel.get_by_role('button', name='Confirm and queue deployment', exact=True)
            for cancel in (True, False):
                self._show(held['id'], 'Awaiting deployment approval', 'Pending', held['revision'])
                expect(panel.get_by_text(held['revision'], exact=True)).to_be_visible()
                approve.tap()
                expect(confirm).to_be_visible()
                if cancel:
                    panel.get_by_role('button', name='Cancel', exact=True).tap()
                    expect(approve).to_be_visible()
                require(not self.failed and self.writes == [self.login], 'unexpected write before confirmation')
        with _private('confirm once and read approval receipt'):
            return self._confirm(confirm)

    def start_check(self, run, empty):
        from demo_worker_start_check import start_check

        with _private('sign in for the reworked PR check'):
            require(self.guard is None and self.signer is None and not self.writes, 'expected fresh session')
            pins = dict(source_oid=empty['source_oid'], target_oid=empty['target_oid'],
                        expected_revision=empty['edit_revision'])
            self.guard = CheckGuard(self.base, empty['pr_id'], pins)
            self._sign_in(self.base + '/')
        with _private('start one check and reload the PR'):
            receipt = start_check(self.page, self.base, run, empty, self._confirm)
            self.check()
            return receipt

    def approve_pr(self, run, reviews, pins):
        from demo_worker_approve import approve

        with _private('sign in to approve the reworked PR'):
            require(self.guard is None and self.signer is None and not self.writes, 'expected fresh session')
            self.guard = ApprovalGuard(self.base, reviews[0]['pull_request_id'], pins)
            self._sign_in(self.base + '/')
        with _private('approve without merging and reload'):
            receipt = approve(self.page, self.base, run, reviews, pins, self._confirm)
            self.check()
            return receipt

    def land(self, run, reviews, pins):
        from demo_worker_land import land

        with _private('sign in to merge the signed revision'):
            require(self.guard is None and self.signer is None and not self.writes, 'expected fresh session')
            self.guard = MergeGuard(self.base, reviews[0]['pull_request_id'], pins)
            self._sign_in(self.base + '/')
        with _private('merge approved version and reload'):
            receipt = land(self.page, self.base, run, reviews, pins, self._confirm)
            self.check()
            return receipt

    def sign(self, pending):
        from demo_worker_sign import sign

        with _private('sign in as the assigned team member'):
            require(self.guard is None and self.signer, 'invalid signature session')
            self.guard = SignatureGuard(self.base, pending)
            self._sign_in(self.base + '/')
        with _private('sign team requirement and reload'):
            sign(self.page, self.base, pending, self._confirm)
            self.check()

    def _before_confirmation(self):
        if isinstance(self.guard, BindGuard):
            return [self.login, self.guard.preview_url, self.guard.preview_url]
        return [self.login]

    def _confirm(self, button):
        require(not self.failed and self.writes == self._before_confirmation(), 'unexpected write before confirmation')
        try:
            timeout = 35000 if isinstance(self.guard, BindGuard) else 9000
            with self.page.expect_response(lambda r: r.url == self.guard.url and r.request.method == 'POST',
                                           timeout=timeout) as sent:
                self.confirming = True
                self.guard.arm()
                button.tap()
        finally:
            self.confirming = False
        response = sent.value
        if isinstance(self.guard, DispatchGuard):
            require(response.status == 202 and response.body() == b'' and response.request.frame == self.page.main_frame
                    and response.request.redirected_from is None, 'unexpected dispatch response')
            self.check()
            return response
        receipt = self._json(response, 'POST')
        self.check()
        return receipt

    def check(self):
        if self.guard is None:
            require(self.token is not None and not self.failed and self.writes == [self.login],
                    'unexpected review session activity')
            return
        self.guard.check()
        require(not self.failed and self.writes == [*self._before_confirmation(), self.guard.url],
                'unexpected browser activity')

    def verify(self, changes: dict):
        with _private('observe automatic rollback and refresh'):
            self.check()
            held = self.held
            previous, restored = changes['previous_deployment_id'], changes['rollback_revision']
            expected = dict(deployment_id=held['id'], previous_deployment_id=previous, server_id=held['server_id'],
                            run_id=held['run_id'], revision=held['revision'], rollback_revision=restored,
                            paths=['health.py'])
            require(ID.fullmatch(previous) and previous != held['id'] and re.fullmatch('[0-9a-f]{40}', restored)
                    and restored != held['revision'] and same_json(changes, expected), 'wrong rollback evidence')
            rolled = (held['id'], 'Rolled back', 'Failed', held['revision'], restored)
            self._show(*rolled)
            toggle = self.detail.locator('[data-rollback-toggle]')
            expect(toggle).to_have_attribute('aria-expanded', 'false')
            require(self.page.reload().status == 200, 'refresh failed')
            self._show(*rolled)
        with _private('inspect changed files'):
            expect(toggle).to_have_attribute('aria-expanded', 'false')
            with self.page.expect_response(self.endpoint + '/rollback-changes') as received:
                self.comparing = True
                toggle.tap()
            require(same_json(self._json(received.value), expected), 'wrong browser comparison')
            panel = self.detail.locator('[data-rollback-changes]')
            expect(toggle).to_have_attribute('aria-expanded', 'true')
            expect(panel.locator('dd')).to_have_text([restored, held['revision']])
            paths = panel.locator('[data-rollback-path]')
            expect(paths).to_have_text(['health.py'])
            expect(paths).to_be_visible()
            self.comparing = False
        with _private('open previous deployment and return'):
            link = panel.locator('[data-rollback-previous]')
            expect(link).to_have_attribute('href', '#/deploys/' + previous)
            expect(link.get_by_text(previous, exact=True)).to_be_visible()
            with self.page.expect_response(self.deployments + previous) as prior:
                link.tap()
            require(self._json(prior.value)['server_id'] == held['server_id'], 'wrong previous target')
            self._show(previous, 'Succeeded', 'Healthy', restored)
            self.page.go_back()
            self._show(*rolled)
            self.check()

    def _expect_unbound(self, run):
        self.check()
        require(isinstance(self.guard, (InvestigationGuard, TaskGuard)) and ID.fullmatch(run) and self.unbound_release is None,
                'unexpected unbound release lookup')
        self.unbound_release = self.base + '/api/v1/runs/' + run + '/release'

    def bind_target(self, run, preview, bound):
        from demo_worker_bind import bind_target

        with _private('sign in to bind the deployment target'):
            require(self.guard is None and self.signer is None and not self.writes, 'expected fresh session')
            self.guard = BindGuard(self.base, run, preview['expected'])
            self._sign_in(self.base + '/')
            require(not self.failed and self.writes == [self.login], 'unexpected binding session activity')
            self.unbound_release = self.guard.url
        with _private('preview, bind and reload the deployment target'):
            receipt = bind_target(self.page, self.base, run, preview, bound, self._confirm)
            require(self.unbound_release is None, 'missing initial release lookup')
            self.check()
            return receipt

    def dispatch_agent(self, run, approval):
        from demo_worker_dispatch import dispatch

        with _private('sign in for dispatch'):
            require(self.guard is None and self.signer is None and not self.writes, 'expected fresh session')
            self.guard = DispatchGuard(self.base, run, approval)
            self._sign_in(self.base + '/#/run/' + run)
        with _private('check trusted workflow grant and dispatch once'):
            require(dispatch(self.page, self.base, run, approval, self._confirm) is True, 'dispatch was not verified')
            self.check()
            return True

    def create_task(self, repository, models):
        from demo_worker_task import create

        with _private('sign in to create a task'):
            require(self.guard is None and self.signer is None and not self.writes, 'expected fresh session')
            self.guard = TaskGuard(self.base, repository, models)
            self._sign_in(self.base + '/')
        with _private('create task and reload first run'):
            receipt, request_id = create(self.page, self.base, repository, models, self._confirm, self._expect_unbound)
            self.check()
            require(self.guard.request_id == request_id and self.unbound_release is None, 'unconfirmed task request')
            return receipt, request_id

    def investigate(self, pending):
        from demo_worker_investigate import investigate

        with _private('sign in for the rolled-back deployment'):
            require(self.guard is None and self.signer is None and not self.writes, 'expected fresh session')
            self.guard = InvestigationGuard(self.base, pending)
            self._sign_in(self.base + '/#/deploys/' + pending['deployment_id'])
            self._show(pending['deployment_id'], 'Rolled back', 'Failed', pending['revision'],
                       pending['rollback_revision'])
        with _private('create and reopen the investigation'):
            run = investigate(self.page, self.base, pending, self._confirm, self._expect_unbound)
            require(self.unbound_release is None, 'missing investigation release lookup')
            self.check()
            return run

    def logout(self):
        if self.token is None:
            return
        headers = {'Authorization': 'Bearer ' + self.token, 'Content-Type': 'application/json'}
        with closing(HTTPConnection('127.0.0.1', self.port, timeout=9)) as conn:
            conn.request('POST', '/api/v1/auth/logout', b'{}', headers)
            with conn.getresponse() as response:
                require(response.status == 204, 'browser logout failed')


def preflight():
    """Exercise the actual restricted mobile context before starting KVM."""
    from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
    from threading import Thread

    class Probe(BaseHTTPRequestHandler):
        def do_GET(self):
            self.send_response(200)
            self.send_header('Content-Type', 'text/html')
            self.end_headers()
            self.wfile.write(b'<meta name="viewport" content="width=device-width"><title>loopback</title>')

        def log_message(self, *args):
            pass

    with ThreadingHTTPServer(('127.0.0.1', 0), Probe) as server, ExitStack() as stack:
        thread = Thread(target=server.serve_forever, daemon=True)
        thread.start()
        stack.callback(thread.join, 2)
        stack.callback(server.shutdown)
        ui = _Mobile(server.server_port, '', [])
        ui.start(stack)
        require(ui.page.goto(ui.base + '/').status == 200 and ui.page.title() == 'loopback'
                and ui.page.evaluate('innerWidth === 390 && innerHeight === 844 && navigator.maxTouchPoints > 0')
                and not ui.failed and not ui.writes, 'mobile loopback check failed')
    require(not thread.is_alive(), 'mobile loopback check did not stop')


@contextmanager
def mobile(port: int, password: str, canaries: list[bytes], *, signer=None):
    require(type(port) is int and 0 < port <= 65535, 'invalid browser port')
    require(signer is None or ID.fullmatch(signer), 'invalid signer')
    ui = _Mobile(port, password, canaries, signer)
    stack = ExitStack()
    try:
        with _private('start isolated Chrome'):
            ui.start(stack)
        yield ui
    finally:
        try:
            with _private('close isolated Chrome'):
                stack.close()
        finally:
            with _private('revoke browser session'):
                ui.logout()
    with _private('final request check'):
        ui.check()
