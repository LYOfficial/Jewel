# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline tests for the mobile worker demo's one-shot browser writes."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import redirect_stderr, redirect_stdout
from io import StringIO
import json
import unittest
from unittest import mock

from demo_worker_decision import (ApprovalGuard, BindGuard, CheckGuard, DecisionGuard, DispatchGuard,
                                  InvestigationGuard, MergeGuard, SignatureGuard, TaskGuard)
from demo_worker_merge import DESCRIPTION, TITLE
from demo_worker_release import DIGEST


BASE = 'http://127.0.0.1:18432'
DEPLOYMENT, RUN, SERVER, OTHER = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(4))
REVISION = 'ab' * 20
STAMP = '2026-12-21 00:00:01'
HELD = dict(id=DEPLOYMENT, run_id=RUN, server_id=SERVER, revision=REVISION, state='awaiting_approval',
            release_phase='awaiting_approval', health='pending', transport='relay', rollback_revision=None,
            created_at=STAMP, updated_at=STAMP, transfer=None, retry=None, port_audit=None)
BODY = dict(server_id=SERVER, decision='approve', confirm=True, revision=REVISION)
URL = f'{BASE}/api/v1/deployments/{DEPLOYMENT}/decision'
JSON = 'application/json'
DATA = json.dumps(BODY).encode()
REQUEST = ('POST', URL, DATA, JSON)
CANARY = 'private-decision-probe-239a'
PENDING = dict(deployment_id=DEPLOYMENT, run_id=RUN, server_id=SERVER, task_id=OTHER,
               revision=REVISION, rollback_revision='fe' * 20, result='RolledBack',
               repository_owner='acme', repository_name='e2e-api', investigation_run_id=None)
FOLLOW_URL = f'{BASE}/api/v1/deployments/{DEPLOYMENT}/follow-up'
FOLLOW_BODY = dict(confirm=True, task_id=OTHER, revision=REVISION, run_id=RUN, server_id=SERVER)
FOLLOW_DATA = json.dumps(FOLLOW_BODY, separators=(',', ':')).encode()
FOLLOW = ('POST', FOLLOW_URL, FOLLOW_DATA, JSON)
PINS = dict(source_oid=REVISION, target_oid='cd' * 20, expected_revision=1)
CHECK_URL = f'{BASE}/api/v1/pull-requests/{OTHER}/checks'
INITIAL_CHECK = dict(path='.github/workflows/rework.yml', source_oid=REVISION, target_oid=PINS['target_oid'])
CHECK_BODY = dict(INITIAL_CHECK, expected_revision=1)
CHECK_DATA = json.dumps(CHECK_BODY, separators=(',', ':')).encode()
CHECK = ('POST', CHECK_URL, CHECK_DATA, JSON)
REVIEW_BODY = dict(PINS, decision='approve', body='Verified health.md against health.py.')
REVIEW_URL = f'{BASE}/api/v1/pull-requests/{OTHER}/reviews'
REVIEW_DATA = json.dumps(REVIEW_BODY).encode()
REVIEW = ('POST', REVIEW_URL, REVIEW_DATA, JSON)
MERGE_BODY = dict(PINS, method='merge')
MERGE_URL = f'{BASE}/api/v1/pull-requests/{OTHER}/merge'
MERGE_DATA = json.dumps(MERGE_BODY).encode()
MERGE = ('POST', MERGE_URL, MERGE_DATA, JSON)
TASK_URL = f'{BASE}/api/v1/task-runs'
REQUEST_ID = '0123456789abcdef' * 2
REPOSITORY, CODER, REVIEWER = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(4, 7))
MODELS = [dict(role='coder', model_id=CODER, model='mock-agent', protocol='openai_compatible', harness='minimal@1'),
          dict(role='reviewer', model_id=REVIEWER, model='mock-reviewer', protocol='openai_compatible',
               harness='jewel-native@1')]
TASK = dict(owner='acme', repository='e2e-api', title=TITLE, description=DESCRIPTION,
            mode='single', merge_policy='agent_plus_human', max_rework=1)
PREVIEW = dict(repository_id=REPOSITORY, default_branch='main', models=MODELS, tester_harness=None)
TASK_BODY = dict(request_id=REQUEST_ID, task=TASK, preview=PREVIEW)
TASK_DATA = json.dumps(TASK_BODY, separators=(',', ':')).encode()
CREATE = ('POST', TASK_URL, TASK_DATA, JSON)
SECRET_VERSION = 'abcd1234-5678-7abc-8000-0123456789ab'
BINDING = dict(job='report', env='REPORT_KEY', name='REPORT_KEY', kind='secret',
               scope='repository:' + REPOSITORY, revision=SECRET_VERSION)
GRANT = dict(branch='main', revision=REVISION, path='.github/workflows/ci.yml', bindings=[BINDING])
DISPATCH_URL = f'{BASE}/api/v1/runs/{RUN}/dispatch'
DISPATCH_BODY = dict(auto_checks=False, post_merge_checks=True, workflow_grant=GRANT)
DISPATCH_DATA = json.dumps(DISPATCH_BODY, separators=(',', ':')).encode()
DISPATCH = ('POST', DISPATCH_URL, DISPATCH_DATA, JSON)
PIN = dict(server_id=SERVER, branch='main', revision=REVISION, config_digest=DIGEST)
BIND_URL = f'{BASE}/api/v1/runs/{RUN}/release'
BIND_BODY = dict(server_id=SERVER, expected=PIN, require_approval=True)
BIND = ('POST', BIND_URL, json.dumps(BIND_BODY, separators=(',', ':')).encode(), JSON)
RELAY_BODY = dict(server_id=SERVER, transport='relay')
RELAY = ('POST', BIND_URL + '/preview', json.dumps(RELAY_BODY).encode(), JSON)


class TaskTest(unittest.TestCase):
    def refused(self, method='POST', url=TASK_URL, data=TASK_DATA, content_type=JSON):
        guard = TaskGuard(BASE, REPOSITORY, MODELS)
        guard.arm()
        self.assertIs(guard.accept(method, url, data, content_type), False)
        self.assertIs(guard.accept(*CREATE), False)
        self.assertIsNone(guard.request_id)
        with self.assertRaises(RuntimeError):
            guard.check()
        with self.assertRaises(RuntimeError):
            guard.arm()

    def test_frozen_bindings_and_read_only_request_id(self):
        models = [m.copy() for m in MODELS]
        guard = TaskGuard(BASE, REPOSITORY, models)
        models[0].clear()
        models[1]['model_id'] = OTHER
        models.clear()
        self.assertEqual(guard.url, TASK_URL)
        self.assertIsNone(guard.request_id)
        guard.arm()
        self.assertIs(guard.accept(*CREATE), True)
        guard.check()
        with self.assertRaises(AttributeError):
            guard.request_id = 'f' * 32
        self.assertEqual(guard.request_id, REQUEST_ID)
        self.assertIs(guard.accept(*CREATE), False)
        self.assertEqual(guard.request_id, REQUEST_ID)
        with self.assertRaises(RuntimeError):
            guard.check()

    def test_strict_constructor(self):
        class Text(str):
            pass

        class Mapping(dict):
            pass

        class Rows(list):
            pass

        for base in (BASE + '/', Text(BASE), 'http://localhost:18432'):
            with self.subTest(base=base), self.assertRaises(RuntimeError):
                TaskGuard(base, REPOSITORY, MODELS)
        for value in (None, False, [], Text(REPOSITORY), REPOSITORY.upper(), REPOSITORY + '\n', CODER, REVIEWER,
                      REPOSITORY.replace('-', ''), '00000000-0000-0000-0000-000000000000'):
            with self.subTest(value=value), self.assertRaises(RuntimeError):
                TaskGuard(BASE, value, MODELS)
        for models in (None, tuple(MODELS), Rows(MODELS), [Mapping(MODELS[0]), MODELS[1]],
                       [{Text(k): v for k, v in MODELS[0].items()}, MODELS[1]],
                       [dict(MODELS[0], role=Text('coder')), MODELS[1]],
                       [MODELS[0], dict(MODELS[1], model_id=Text(REVIEWER))]):
            with self.subTest(models=models), self.assertRaises(RuntimeError):
                TaskGuard(BASE, REPOSITORY, models)

    def test_wrong_bindings_in_context_and_preview(self):
        invalid = [None, {}, [], MODELS[:1], MODELS * 2, MODELS[::-1], [MODELS[0]] * 2]
        for i, model in enumerate(MODELS):
            missing = [{k: v for k, v in model.items() if k != omit} for omit in model]
            for row in (None, [], *missing, dict(model, role='planner'), dict(model, model='other'),
                        dict(model, protocol='openai_responses'), dict(model, harness=MODELS[1-i]['harness']),
                        dict(model, api_key=CANARY), dict(model, model_id=MODELS[1-i]['model_id']),
                        dict(model, model_id=REPOSITORY), dict(model, model_id=model['model_id'].upper()),
                        dict(model, model_id='00000000-0000-0000-0000-000000000000'), dict(model, model_id=True)):
                changed = MODELS.copy()
                changed[i] = row
                invalid.append(changed)
        for models in invalid:
            with self.subTest(models=models):
                with self.assertRaises(RuntimeError) as error:
                    TaskGuard(BASE, REPOSITORY, models)
                self.assertNotIn(CANARY, str(error.exception))
                self.refused(data=json.dumps(dict(TASK_BODY, preview=dict(PREVIEW, models=models))).encode())
        for models in ([dict(MODELS[0], model_id=OTHER), MODELS[1]],
                       [dict(MODELS[0], model_id=REVIEWER), dict(MODELS[1], model_id=CODER)]):
            self.refused(data=json.dumps(dict(TASK_BODY, preview=dict(PREVIEW, models=models))).encode())

    def test_exact_task_and_preview(self):
        for key, section in ((None, TASK_BODY), ('task', TASK), ('preview', PREVIEW)):
            missing = [{k: v for k, v in section.items() if k != omit} for omit in section]
            for value in (None, [], *missing, dict(section, extra=None)):
                with self.subTest(key=key, value=value):
                    body = value if key is None else dict(TASK_BODY, **{key: value})
                    self.refused(data=json.dumps(body).encode())
        for request_id in (None, 1, [], REQUEST_ID.upper(), 'g' * 32, REQUEST_ID[:-1], REQUEST_ID + '0',
                           REQUEST_ID + '\n', REPOSITORY):
            self.refused(data=json.dumps(dict(TASK_BODY, request_id=request_id)).encode())
        for patch in (dict(owner='Acme'), dict(repository='other'), dict(title=TITLE + ' '),
                      dict(description=DESCRIPTION + '\n'), dict(mode='group'), dict(merge_policy='auto'),
                      dict(max_rework=True), dict(max_rework=1.0), dict(max_rework='1'), dict(max_rework=2)):
            self.refused(data=json.dumps(dict(TASK_BODY, task=dict(TASK, **patch))).encode())
        for patch in (dict(repository_id=OTHER), dict(default_branch='dev'), dict(tester_harness=False),
                      dict(tester_harness='minimal@1'), dict(issue=None), dict(coder_choice=None), dict(role_harnesses={})):
            self.refused(data=json.dumps(dict(TASK_BODY, preview=dict(PREVIEW, **patch))).encode())

    def test_duplicate_keys_at_every_depth_and_malformed_json(self):
        for key in (b'request_id', b'max_rework', b'tester_harness', b'model_id', b'harness'):
            field = b'"' + key + b'":'
            self.refused(data=TASK_DATA.replace(field, field + b'null,' + field))
        self.refused(data=TASK_DATA.replace(b'"role":', b'"r\\u006fle":"planner","role":'))
        for data in (None, bytearray(TASK_DATA), b'\xff', TASK_DATA[:-1], TASK_DATA * 2, TASK_DATA.ljust(16385)):
            self.refused(data=data)

    def test_only_exact_armed_post(self):
        for url in (TASK_URL + '/', TASK_URL + '?', TASK_URL + '#', TASK_URL.replace('18432', '18433'),
                    TASK_URL.replace('task-runs', 'tasks'), TASK_URL.replace('task-runs', 'task%2Druns')):
            self.refused(url=url)
        for method in ('post', 'PUT', 'GET'):
            self.refused(method=method)
        self.refused(content_type='application/json; charset=utf-8')
        guard = TaskGuard(BASE, REPOSITORY, MODELS)
        self.assertIs(guard.accept(*CREATE), False)
        self.assertIsNone(guard.request_id)
        with self.assertRaises(RuntimeError):
            guard.arm()
        missing = TaskGuard(BASE, REPOSITORY, MODELS)
        missing.arm()
        with self.assertRaises(RuntimeError):
            missing.check()
        self.assertIs(missing.accept(*CREATE), False)

    def test_concurrent_replay_cannot_replace_accepted_id(self):
        guard = TaskGuard(BASE, REPOSITORY, MODELS)
        guard.arm()

        def submit(i):
            request_id = f'{i:032x}'
            data = json.dumps(dict(TASK_BODY, request_id=request_id), sort_keys=True).encode()
            return request_id if guard.accept('POST', TASK_URL, data, JSON) else None

        with ThreadPoolExecutor(max_workers=4) as pool:
            accepted = [value for value in pool.map(submit, range(1, 9)) if value]
        self.assertEqual(accepted, [guard.request_id])
        with self.assertRaises(RuntimeError):
            guard.check()


class DispatchTest(unittest.TestCase):
    def refused(self, method='POST', url=DISPATCH_URL, data=DISPATCH_DATA, content_type=JSON):
        guard = DispatchGuard(BASE, RUN, GRANT)
        guard.arm()
        self.assertIs(guard.accept(method, url, data, content_type), False)
        self.assertIs(guard.accept(*DISPATCH), False)
        with self.assertRaises(RuntimeError):
            guard.check()
        with self.assertRaises(RuntimeError):
            guard.arm()

    def test_frozen_approval_and_one_dispatch(self):
        approval = dict(GRANT, bindings=[BINDING.copy()])
        guard = DispatchGuard(BASE, RUN, approval)
        approval['bindings'][0]['revision'] = OTHER
        approval['bindings'].clear()
        approval.clear()
        self.assertEqual(guard.url, DISPATCH_URL)
        guard.arm()
        data = json.dumps(DISPATCH_BODY, sort_keys=True).encode()
        self.assertIs(guard.accept('POST', DISPATCH_URL, data, JSON), True)
        guard.check()
        self.assertIs(guard.accept(*DISPATCH), False)
        with self.assertRaises(RuntimeError):
            guard.check()

    def test_strict_context(self):
        class Text(str):
            pass

        class Mapping(dict):
            pass

        class Rows(list):
            pass

        for base in (BASE + '/', 'http://localhost:18432', Text(BASE)):
            with self.subTest(base=base), self.assertRaises(RuntimeError):
                DispatchGuard(base, RUN, GRANT)
        for run in (None, [], Text(RUN), RUN.upper(), RUN + '/..', RUN.replace('-', ''), REPOSITORY, SECRET_VERSION,
                    '00000000-0000-0000-0000-000000000000'):
            with self.subTest(run=run), self.assertRaises(RuntimeError):
                DispatchGuard(BASE, run, GRANT)
        for approval in (Mapping(GRANT), {Text(k): v for k, v in GRANT.items()}, dict(GRANT, revision=Text(REVISION)),
                         dict(GRANT, branch=Text('main')), dict(GRANT, bindings=Rows([BINDING])),
                         dict(GRANT, bindings=(BINDING,)), dict(GRANT, bindings=[Mapping(BINDING)]),
                         dict(GRANT, bindings=[{Text(k): v for k, v in BINDING.items()}]),
                         dict(GRANT, bindings=[dict(BINDING, scope=Text(BINDING['scope']))]),
                         dict(GRANT, bindings=[dict(BINDING, revision=Text(SECRET_VERSION))])):
            with self.subTest(approval=approval), self.assertRaises(RuntimeError):
                DispatchGuard(BASE, RUN, approval)

    def test_exact_grant_in_context_and_request(self):
        grants = [None, [], {}, dict(GRANT, branch='dev'), dict(GRANT, path='.github/workflows/other.yml'),
                  dict(GRANT, extra=CANARY)]
        grants.extend({k: v for k, v in GRANT.items() if k != omit} for omit in GRANT)
        grants.extend(dict(GRANT, revision=value) for value in
                      (None, True, [], '0' * 40, 'g' * 40, REVISION.upper(), REVISION[:-1], REVISION + '0', REVISION + '\n'))
        grants.extend(dict(GRANT, bindings=rows) for rows in (None, BINDING, [], [None], [[]], [BINDING] * 2))
        rows = [dict(BINDING, job='linux'), dict(BINDING, env='OTHER'), dict(BINDING, name='OTHER'),
                dict(BINDING, kind='variable'), dict(BINDING, value=CANARY), dict(BINDING, scope=REPOSITORY),
                dict(BINDING, scope='organization:' + REPOSITORY), dict(BINDING, scope=None),
                dict(BINDING, scope='repository:' + SECRET_VERSION), dict(BINDING, revision=REPOSITORY),
                dict(BINDING, revision=[])]
        rows.extend({k: v for k, v in BINDING.items() if k != omit} for omit in BINDING)
        for invalid in (RUN, '00000000-0000-0000-0000-000000000000', OTHER.upper(), OTHER.replace('-', ''), OTHER + '\n'):
            rows.extend([dict(BINDING, scope='repository:' + invalid), dict(BINDING, revision=invalid)])
        grants.extend(dict(GRANT, bindings=[row]) for row in rows)
        for grant in grants:
            with self.subTest(grant=grant):
                with self.assertRaises(RuntimeError) as error:
                    DispatchGuard(BASE, RUN, grant)
                self.assertNotIn(CANARY, str(error.exception))
                self.refused(data=json.dumps(dict(DISPATCH_BODY, workflow_grant=grant)).encode())

    def test_exact_pins_and_boolean_flags(self):
        for grant in (dict(GRANT, revision='c' * 40), dict(GRANT, bindings=[dict(BINDING, revision=OTHER)]),
                      dict(GRANT, bindings=[dict(BINDING, scope='repository:' + OTHER)])):
            self.refused(data=json.dumps(dict(DISPATCH_BODY, workflow_grant=grant)).encode())
        missing = [{k: v for k, v in DISPATCH_BODY.items() if k != omit} for omit in DISPATCH_BODY]
        for body in (None, [DISPATCH_BODY], *missing, dict(DISPATCH_BODY, extra=None)):
            self.refused(data=json.dumps(body).encode())
        for key, values in (('auto_checks', (True, 0, 0.0, 'false', None)),
                            ('post_merge_checks', (False, 1, 1.0, 'true', None))):
            for value in values:
                self.refused(data=json.dumps(dict(DISPATCH_BODY, **{key: value})).encode())

    def test_duplicate_keys_and_malformed_json(self):
        for key in (b'auto_checks', b'workflow_grant', b'branch', b'bindings', b'scope', b'revision'):
            field = b'"' + key + b'":'
            self.refused(data=DISPATCH_DATA.replace(field, field + b'null,' + field))
        self.refused(data=DISPATCH_DATA.replace(b'"job":', b'"j\\u006fb":"report","job":'))
        for data in (None, bytearray(DISPATCH_DATA), b'\xff', DISPATCH_DATA[:-1], DISPATCH_DATA * 2,
                     DISPATCH_DATA.ljust(16385)):
            self.refused(data=data)

    def test_only_exact_armed_post(self):
        for url in (DISPATCH_URL + '/', DISPATCH_URL + '?', DISPATCH_URL + '#', DISPATCH_URL.replace(RUN, OTHER),
                    DISPATCH_URL.replace('18432', '18433'), DISPATCH_URL.replace('dispatch', '%64ispatch'), TASK_URL):
            self.refused(url=url)
        for method in ('post', 'PUT', 'GET', None):
            self.refused(method=method)
        for content_type in (None, 'text/plain', 'application/json; charset=utf-8'):
            self.refused(content_type=content_type)
        early = DispatchGuard(BASE, RUN, GRANT)
        self.assertIs(early.accept(*DISPATCH), False)
        with self.assertRaises(RuntimeError):
            early.arm()
        missing = DispatchGuard(BASE, RUN, GRANT)
        missing.arm()
        with self.assertRaises(RuntimeError):
            missing.check()
        self.assertIs(missing.accept(*DISPATCH), False)

    def test_concurrent_replay(self):
        guard = DispatchGuard(BASE, RUN, GRANT)
        guard.arm()
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(lambda _: guard.accept(*DISPATCH), range(8)))
        self.assertEqual(results.count(True), 1)
        with self.assertRaises(RuntimeError):
            guard.check()


class BindTest(unittest.TestCase):
    def stage(self, steps):
        guard = BindGuard(BASE, RUN, PIN)
        for request in (RELAY, RELAY, None, BIND)[:steps]:
            if request is None:
                guard.arm()
            else:
                self.assertIs(guard.accept(*request), True)
        return guard

    def locked(self, guard, steps):
        # Try the next legal operation first: an unrelated error could itself lock the guard.
        if steps < 2:
            self.assertIs(guard.accept(*RELAY), False)
        elif steps == 2:
            with self.assertRaises(RuntimeError):
                guard.arm()
        elif steps == 3:
            self.assertIs(guard.accept(*BIND), False)
        with self.assertRaises(RuntimeError):
            guard.check()
        with self.assertRaises(RuntimeError):
            guard.arm()
        self.assertIs(guard.accept(*RELAY), False)
        self.assertIs(guard.accept(*BIND), False)

    def refused(self, steps, *request):
        guard = self.stage(steps)
        self.assertIs(guard.accept(*request), False)
        self.locked(guard, steps)

    def test_frozen_pin_and_exact_sequence(self):
        pin = PIN.copy()
        guard = BindGuard(BASE, RUN, pin)
        self.assertEqual(pin, PIN)
        pin.clear()
        self.assertEqual(guard.url, BIND_URL)
        self.assertEqual(guard.preview_url, RELAY[1])
        with self.assertRaises(AttributeError):
            guard.url = DISPATCH_URL
        with self.assertRaises(AttributeError):
            guard.preview_url = DISPATCH_URL
        self.assertIs(guard.accept(*RELAY), True)
        self.assertIs(guard.accept('POST', RELAY[1], RELAY[2].ljust(16384), JSON), True)
        guard.arm()
        self.assertIs(guard.accept('POST', BIND_URL, json.dumps(BIND_BODY, sort_keys=True).encode(), JSON), True)
        guard.check()
        guard.check()
        self.assertIs(guard.accept(*BIND), False)
        self.locked(guard, 4)

    def test_strict_constructor(self):
        class Text(str):
            pass

        class Mapping(dict):
            pass

        for base in (None, Text(BASE), BASE + '/', 'http://localhost:18432', 'http://127.0.0.1:65536'):
            with self.subTest(base=base), self.assertRaises(RuntimeError):
                BindGuard(base, RUN, PIN)
        for value in (None, [], Text(RUN), RUN.upper(), RUN + '/..', RUN.replace('-', ''),
                      '00000000-0000-0000-0000-000000000000'):
            with self.subTest(run=value), self.assertRaises(RuntimeError):
                BindGuard(BASE, value, PIN)
            with self.subTest(server=value), self.assertRaises(RuntimeError):
                BindGuard(BASE, OTHER, dict(PIN, server_id=value))
        missing = [{k: v for k, v in PIN.items() if k != omit} for omit in PIN]
        invalid = [None, [], Mapping(PIN), {Text(k): v for k, v in PIN.items()}, *missing, dict(PIN, server_id=RUN),
                   dict(PIN, transport='relay'), dict(PIN, branch='dev'), dict(PIN, config_digest=CANARY)]
        invalid.extend(dict(PIN, **{k: Text(v)}) for k, v in PIN.items())
        invalid.extend(dict(PIN, revision=r) for r in
                       (None, True, [], '0' * 40, 'g' * 40, REVISION.upper(), REVISION[:-1], REVISION + 'a', REVISION + '\n'))
        for pin in invalid:
            with self.subTest(pin=pin), self.assertRaises(RuntimeError) as error:
                BindGuard(BASE, RUN, pin)
            self.assertNotIn(CANARY, str(error.exception))

    def test_order_and_replay(self):
        for steps in range(5):
            with self.subTest(steps=steps):
                if steps != 3:
                    self.refused(steps, *BIND)
                if steps >= 2:
                    self.refused(steps, *RELAY)
                if steps != 2:
                    guard = self.stage(steps)
                    with self.assertRaises(RuntimeError):
                        guard.arm()
                    self.locked(guard, steps)
                if steps < 4:
                    guard = self.stage(steps)
                    with self.assertRaises(RuntimeError):
                        guard.check()
                    self.locked(guard, steps)

    def test_exact_preview_and_binding(self):
        for steps, request, expected in ((0, RELAY, RELAY_BODY), (1, RELAY, RELAY_BODY), (3, BIND, BIND_BODY)):
            missing = [{k: v for k, v in expected.items() if k != omit} for omit in expected]
            for body in (None, [expected], *missing, dict(expected, server_id=OTHER), dict(expected, extra=CANARY),
                         dict(expected, transport='direct'), BIND_BODY if steps < 2 else RELAY_BODY):
                with self.subTest(steps=steps, body=body):
                    self.refused(steps, 'POST', request[1], json.dumps(body).encode(), JSON)
        for value in (False, 1, 1.0, 'true', None):
            self.refused(3, 'POST', BIND_URL, json.dumps(dict(BIND_BODY, require_approval=value)).encode(), JSON)
        missing = [{k: v for k, v in PIN.items() if k != omit} for omit in PIN]
        for pin in (None, [PIN], *missing, dict(PIN, transport='relay'), dict(PIN, server_id=OTHER),
                    dict(PIN, branch='dev'), dict(PIN, revision='c' * 40), dict(PIN, config_digest='d' * 64)):
            self.refused(3, 'POST', BIND_URL, json.dumps(dict(BIND_BODY, expected=pin)).encode(), JSON)

    def test_strict_wire_and_duplicate_keys(self):
        for steps, (_, url, data, _) in ((0, RELAY), (1, RELAY), (3, BIND)):
            for target in (None, url + '?', url + '#', url + '/', url.replace(RUN, OTHER), url.replace('18432', '18433'),
                           url.replace('release', '%72elease'), BIND_URL if steps < 2 else RELAY[1]):
                self.refused(steps, 'POST', target, data, JSON)
            for method in (None, 'post', 'GET', 'PUT'):
                self.refused(steps, method, url, data, JSON)
            for content_type in (None, 'text/plain', 'application/json; charset=utf-8'):
                self.refused(steps, 'POST', url, data, content_type)
            for bad in (None, bytearray(data), data.decode(), data * 2, data[:-1], b'\xff', data.ljust(16385),
                        b'{"server_id":null,' + data[1:]):
                self.refused(steps, 'POST', url, bad, JSON)
        duplicate = BIND[2].replace(b'"revision":', b'"revi\\u0073ion":null,"revision":')
        self.refused(3, 'POST', BIND_URL, duplicate, JSON)

    def test_parser_exception_locks_each_stage(self):
        for steps, request in ((0, RELAY), (1, RELAY), (3, BIND)):
            guard = self.stage(steps)
            with mock.patch('demo_worker_decision.json.loads', side_effect=TimeoutError), self.assertRaises(TimeoutError):
                guard.accept(*request)
            self.locked(guard, steps)

    def test_concurrent_replay(self):
        for steps, request, count in ((0, RELAY, 2), (3, BIND, 1)):
            guard = self.stage(steps)
            with ThreadPoolExecutor(max_workers=4) as pool:
                results = list(pool.map(lambda _, g=guard, r=request: g.accept(*r), range(8)))
            self.assertEqual(results.count(True), count)
            self.locked(guard, steps)


class CheckTest(unittest.TestCase):
    def refused(self, method='POST', url=CHECK_URL, data=CHECK_DATA, content_type=JSON):
        guard = CheckGuard(BASE, OTHER, PINS)
        guard.arm()
        self.assertIs(guard.accept(method, url, data, content_type), False)
        self.assertIs(guard.accept(*CHECK), False)
        with self.assertRaises(RuntimeError):
            guard.check()
        with self.assertRaises(RuntimeError):
            guard.arm()

    def test_frozen_pins_and_browser_revision_bounds(self):
        for revision, body in ((0, INITIAL_CHECK), (1, CHECK_BODY),
                               (2**53 - 1, dict(INITIAL_CHECK, expected_revision=2**53 - 1))):
            with self.subTest(revision=revision):
                pins = dict(PINS, expected_revision=revision)
                guard = CheckGuard(BASE, OTHER, pins)
                self.assertEqual(pins, dict(PINS, expected_revision=revision))
                pins.clear()
                self.assertEqual(guard.url, CHECK_URL)
                guard.arm()
                data = json.dumps(body, separators=(',', ':')).encode()
                self.assertIs(guard.accept('POST', CHECK_URL, data, JSON), True)
                guard.check()
                self.assertIs(guard.accept('POST', CHECK_URL, data, JSON), False)
                with self.assertRaises(RuntimeError):
                    guard.check()
                with self.assertRaises(RuntimeError):
                    guard.arm()

    def test_nonzero_pr_and_no_extra_pins(self):
        with self.assertRaises(RuntimeError):
            CheckGuard(BASE, '00000000-0000-0000-0000-000000000000', PINS)
        for pins in (CHECK_BODY, dict(PINS, run_id=RUN), dict(PINS, runner=None)):
            with self.subTest(pins=pins), self.assertRaises(RuntimeError):
                CheckGuard(BASE, OTHER, pins)

    def test_initial_revision_must_be_omitted(self):
        for revision in (0, False, 0.0, None, 1):
            with self.subTest(revision=revision):
                guard = CheckGuard(BASE, OTHER, dict(PINS, expected_revision=0))
                guard.arm()
                data = json.dumps(dict(INITIAL_CHECK, expected_revision=revision)).encode()
                self.assertIs(guard.accept('POST', CHECK_URL, data, JSON), False)
                self.assertIs(guard.accept('POST', CHECK_URL, json.dumps(INITIAL_CHECK).encode(), JSON), False)

    def test_exact_fields_and_types(self):
        missing = [{k: v for k, v in CHECK_BODY.items() if k != omit} for omit in CHECK_BODY]
        for body in (None, [CHECK_BODY], *missing, dict(CHECK_BODY, run_id=RUN), dict(CHECK_BODY, run_id=None),
                     dict(CHECK_BODY, runner='linux'), dict(CHECK_BODY, extra=None),
                     dict(CHECK_BODY, path='.github/workflows/ci.yml'), dict(CHECK_BODY, path=[CHECK_BODY['path']]),
                     dict(CHECK_BODY, source_oid='e' * 40), dict(CHECK_BODY, target_oid='f' * 40),
                     dict(CHECK_BODY, source_oid=PINS['target_oid'], target_oid=REVISION)):
            with self.subTest(body=body):
                self.refused(data=json.dumps(body).encode())
        for revision in (0, True, 1.0, '1', 2, None):
            self.refused(data=json.dumps(dict(CHECK_BODY, expected_revision=revision)).encode())

    def test_duplicate_keys_and_malformed_json(self):
        for key in CHECK_BODY:
            self.refused(data=b'{"' + key.encode() + b'":null,' + CHECK_DATA[1:])
        self.refused(data=b'{"p\\u0061th":".github/workflows/rework.yml",' + CHECK_DATA[1:])
        for data in (None, bytearray(CHECK_DATA), CHECK_DATA * 2, CHECK_DATA[:-1], b'\xff', CHECK_DATA.ljust(16385)):
            self.refused(data=data)

    def test_only_exact_armed_post(self):
        for url in (REVIEW_URL, MERGE_URL, CHECK_URL + '/watch', CHECK_URL + '/', CHECK_URL + '?', CHECK_URL + '#',
                    CHECK_URL.replace(OTHER, RUN), CHECK_URL.replace('18432', '18433'), CHECK_URL.replace('checks', '%63hecks')):
            self.refused(url=url)
        for method in ('post', 'PUT', 'GET', None):
            self.refused(method=method)
        for content_type in (None, 'text/plain', 'application/json; charset=utf-8'):
            self.refused(content_type=content_type)
        early = CheckGuard(BASE, OTHER, PINS)
        self.assertIs(early.accept(*CHECK), False)
        with self.assertRaises(RuntimeError):
            early.arm()
        missing = CheckGuard(BASE, OTHER, PINS)
        missing.arm()
        with self.assertRaises(RuntimeError):
            missing.check()
        self.assertIs(missing.accept(*CHECK), False)

    def test_concurrent_replay(self):
        guard = CheckGuard(BASE, OTHER, PINS)
        guard.arm()
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(lambda _: guard.accept(*CHECK), range(8)))
        self.assertEqual(results.count(True), 1)
        with self.assertRaises(RuntimeError):
            guard.check()


class ApprovalTest(unittest.TestCase):
    def test_frozen_review_and_safe_revision_bounds(self):
        for revision in (0, 1, 2**53 - 1):
            pins = dict(PINS, expected_revision=revision)
            guard = ApprovalGuard(BASE, OTHER, pins)
            pins.clear()
            self.assertEqual(guard.url, REVIEW_URL)
            guard.arm()
            data = json.dumps(dict(REVIEW_BODY, expected_revision=revision), sort_keys=True).encode()
            self.assertIs(guard.accept('POST', REVIEW_URL, data, JSON), True)
            guard.check()

    def test_strict_context(self):
        for guard in (ApprovalGuard, CheckGuard, MergeGuard):
            with self.subTest(guard=guard.__name__):
                self.assert_strict_context(guard)

    def assert_strict_context(self, guard):
        class Text(str):
            pass

        for base in (BASE + '/', Text(BASE), 'http://localhost:18432'):
            with self.subTest(base=base), self.assertRaises(RuntimeError):
                guard(base, OTHER, PINS)
        for pr_id in (None, Text(OTHER), OTHER.upper(), OTHER.replace('-', ''), '{' + OTHER + '}',
                      'pull-requests/' + OTHER, OTHER + '/reviews', OTHER + '/merge', OTHER + '\n'):
            with self.subTest(pr_id=pr_id), self.assertRaises(RuntimeError):
                guard(BASE, pr_id, PINS)
        missing = [{k: v for k, v in PINS.items() if k != omit} for omit in PINS]
        for pins in (None, [], *missing, REVIEW_BODY, MERGE_BODY, dict(PINS, pr_id=OTHER),
                     {Text(k): v for k, v in PINS.items()}, dict(PINS, target_oid=REVISION)):
            with self.subTest(pins=pins), self.assertRaises(RuntimeError):
                guard(BASE, OTHER, pins)
        for key in ('source_oid', 'target_oid'):
            for oid in (None, 1, Text(PINS[key]), '0' * 40, 'g' * 40, 'F' * 40, 'a' * 39, 'a' * 41, REVISION + '\n'):
                with self.subTest(key=key, oid=oid), self.assertRaises(RuntimeError):
                    guard(BASE, OTHER, dict(PINS, **{key: oid}))
        for revision in (None, False, True, '1', 1.0, -1, 2**53):
            with self.subTest(revision=revision), self.assertRaises(RuntimeError):
                guard(BASE, OTHER, dict(PINS, expected_revision=revision))

    def refused(self, method='POST', url=REVIEW_URL, data=REVIEW_DATA, content_type=JSON):
        guard = ApprovalGuard(BASE, OTHER, PINS)
        guard.arm()
        self.assertIs(guard.accept(method, url, data, content_type), False)
        self.assertIs(guard.accept(*REVIEW), False)
        with self.assertRaises(RuntimeError):
            guard.check()

    def test_only_review_route_and_exact_json(self):
        for url in (REVIEW_URL.replace(OTHER, RUN), REVIEW_URL.replace('reviews', 'merge'),
                    REVIEW_URL.replace('reviews', 'team-approval'), REVIEW_URL + '?', REVIEW_URL + '/'):
            self.refused(url=url)
        self.refused(method='PUT')
        self.refused(content_type='text/plain')
        self.refused(data=b'{"decision":"reject",' + REVIEW_DATA[1:])
        missing = [{k: v for k, v in REVIEW_BODY.items() if k != omit} for omit in REVIEW_BODY]
        for body in (*missing, PINS, dict(REVIEW_BODY, decision='reject'), dict(REVIEW_BODY, body='Verified'),
                     dict(REVIEW_BODY, source_oid='e' * 40), dict(REVIEW_BODY, target_oid='f' * 40),
                     dict(REVIEW_BODY, expected_revision=2), dict(REVIEW_BODY, expected_revision=True),
                     dict(REVIEW_BODY, expected_revision=1.0), dict(REVIEW_BODY, merge=True)):
            with self.subTest(body=body):
                self.refused(data=json.dumps(body).encode())

    def test_requires_one_armed_review(self):
        early = ApprovalGuard(BASE, OTHER, PINS)
        self.assertIs(early.accept(*REVIEW), False)
        with self.assertRaises(RuntimeError):
            early.arm()
        missing = ApprovalGuard(BASE, OTHER, PINS)
        missing.arm()
        with self.assertRaises(RuntimeError):
            missing.check()
        guard = ApprovalGuard(BASE, OTHER, PINS)
        guard.arm()
        self.assertIs(guard.accept(*REVIEW), True)
        self.assertIs(guard.accept(*REVIEW), False)
        with self.assertRaises(RuntimeError):
            guard.check()
        with self.assertRaises(RuntimeError):
            guard.arm()


class MergeTest(unittest.TestCase):
    def test_frozen_merge_and_safe_revision_bounds(self):
        for revision in (0, 1, 2**53 - 1):
            pins = dict(PINS, expected_revision=revision)
            guard = MergeGuard(BASE, OTHER, pins)
            pins.clear()
            self.assertEqual(guard.url, MERGE_URL)
            guard.arm()
            data = json.dumps(dict(MERGE_BODY, expected_revision=revision), sort_keys=True).encode()
            self.assertIs(guard.accept('POST', MERGE_URL, data, JSON), True)
            guard.check()

    def refused(self, method='POST', url=MERGE_URL, data=MERGE_DATA, content_type=JSON):
        guard = MergeGuard(BASE, OTHER, PINS)
        guard.arm()
        self.assertIs(guard.accept(method, url, data, content_type), False)
        self.assertIs(guard.accept(*MERGE), False)
        with self.assertRaises(RuntimeError):
            guard.check()
        with self.assertRaises(RuntimeError):
            guard.arm()

    def test_only_merge_post(self):
        self.refused(*REVIEW)
        for url in (REVIEW_URL, MERGE_URL.replace('merge', 'team-approval'), MERGE_URL.replace(OTHER, RUN),
                    MERGE_URL.replace('18432', '18433'), MERGE_URL + '?', MERGE_URL + '/', MERGE_URL + '#'):
            self.refused(url=url)
        for method in ('post', 'PUT', 'PATCH', 'GET', None):
            self.refused(method=method)
        for content_type in (None, 'text/plain', 'application/json; charset=utf-8'):
            self.refused(content_type=content_type)

    def test_exact_merge_fields_and_types(self):
        missing = [{k: v for k, v in MERGE_BODY.items() if k != omit} for omit in MERGE_BODY]
        for body in (None, [MERGE_BODY], *missing, REVIEW_BODY, dict(MERGE_BODY, decision='approve'),
                     dict(MERGE_BODY, source_oid='e' * 40), dict(MERGE_BODY, target_oid='f' * 40),
                     dict(MERGE_BODY, source_oid=PINS['target_oid'], target_oid=PINS['source_oid'])):
            with self.subTest(body=body):
                self.refused(data=json.dumps(body).encode())
        for revision in (True, 1.0, '1', 2):
            self.refused(data=json.dumps(dict(MERGE_BODY, expected_revision=revision)).encode())
        for method in ('squash', 'rebase', 'MERGE', 'merge ', 'approve', True, ['merge']):
            self.refused(data=json.dumps(dict(MERGE_BODY, method=method)).encode())

    def test_duplicate_and_malformed_json(self):
        for data in (b'{"method":"merge",' + MERGE_DATA[1:], b'{"m\\u0065thod":"squash",' + MERGE_DATA[1:],
                     b'{"expected_revision":false,' + MERGE_DATA[1:], MERGE_DATA * 2, MERGE_DATA[:-1], b'\xff'):
            self.refused(data=data)

    def test_requires_one_armed_merge(self):
        early = MergeGuard(BASE, OTHER, PINS)
        self.assertIs(early.accept(*MERGE), False)
        with self.assertRaises(RuntimeError):
            early.arm()
        missing = MergeGuard(BASE, OTHER, PINS)
        missing.arm()
        with self.assertRaises(RuntimeError):
            missing.check()
        guard = MergeGuard(BASE, OTHER, PINS)
        guard.arm()
        self.assertIs(guard.accept(*MERGE), True)
        guard.check()
        self.assertIs(guard.accept(*MERGE), False)
        with self.assertRaises(RuntimeError):
            guard.check()
        with self.assertRaises(RuntimeError):
            guard.arm()


class DecisionTest(unittest.TestCase):
    def test_signature_frozen_pins_and_separate_routes(self):
        pending = dict(pr_id=OTHER, policy_revision=1, edit_revision=0, assignment_revision='a' * 64,
                       source_oid=REVISION, target_oid='f' * 40)
        body = dict(policy_revision=1, expected_revision=0, assignment_revision='a' * 64,
                    source_oid=REVISION, target_oid='f' * 40)
        endpoint = f'{BASE}/api/v1/pull-requests/{OTHER}/team-approval'
        data = json.dumps(body).encode()
        valid = ('POST', endpoint, data, JSON)
        bad = [REQUEST, FOLLOW, ('POST', endpoint.replace(OTHER, RUN), data, JSON),
               ('POST', endpoint, b'{"policy_revision":1,' + data[1:], JSON)]
        for change in (dict(assignment_revision='b' * 64), dict(source_oid='e' * 40), dict(target_oid=REVISION),
                       dict(expected_revision=False), dict(policy_revision=True), dict(signed_by='admin')):
            bad.append(('POST', endpoint, json.dumps(dict(body, **change)).encode(), JSON))
        for request in bad:
            guard = SignatureGuard(BASE, pending)
            guard.arm()
            self.assertFalse(guard.accept(*request))
            self.assertFalse(guard.accept(*valid))
            self.locked(guard)
        early = SignatureGuard(BASE, pending)
        self.assertFalse(early.accept(*valid))
        self.locked(early)
        guard = SignatureGuard(BASE, pending)
        pending.clear()
        guard.arm()
        self.assertTrue(guard.accept(*valid))
        guard.check()
        self.assertFalse(guard.accept(*valid))
        self.locked(guard)
        for request in (valid, FOLLOW):
            self.refused(*request)
        for request in (valid, REQUEST):
            investigation = InvestigationGuard(BASE, PENDING)
            investigation.arm()
            self.assertFalse(investigation.accept(*request))
            self.assertFalse(investigation.accept(*FOLLOW))
            self.locked(investigation)

    def locked(self, guard):
        with self.assertRaises(RuntimeError):
            guard.check()
        self.assertIs(guard.accept(*REQUEST), False)
        with self.assertRaises(RuntimeError):
            guard.arm()
        self.assertIs(guard.accept(*REQUEST), False)

    def refused(self, method='POST', url=URL, data=DATA, content_type=JSON):
        guard = DecisionGuard(BASE, HELD, BODY)
        guard.arm()
        self.assertIs(guard.accept(method, url, data, content_type), False)
        self.locked(guard)

    def test_browser_order_and_frozen_pins(self):
        held, body = HELD.copy(), BODY.copy()
        guard = DecisionGuard(BASE, held, body)
        held.update(id=OTHER, revision='c' * 40)
        body.update(server_id=OTHER, confirm=False)
        guard.arm()
        wire = dict(server_id=SERVER, revision=REVISION, decision='approve', confirm=True)
        data = json.dumps(wire, separators=(',', ':')).encode()
        self.assertIs(guard.accept('POST', URL, data, JSON), True)
        guard.check()
        guard.check()

    def test_origin(self):
        for base in (None, '', 'http://localhost:18432', 'http://127.0.0.2:18432', 'http://127.0.0.1',
                     'http://127.0.0.1:0', 'http://127.0.0.1:018432', 'http://127.0.0.1:65536',
                     'https://127.0.0.1:18432', 'http://user@127.0.0.1:18432', BASE + '@example.org',
                     BASE + '/', BASE + '?', BASE + '#', BASE + '\n', ' ' + BASE):
            with self.subTest(base=base), self.assertRaises(RuntimeError):
                DecisionGuard(base, HELD, BODY)

    def test_held_identity_and_version(self):
        for patch in (dict(id=RUN), dict(id=SERVER), dict(run_id=SERVER), dict(run_id=None),
                      dict(id=DEPLOYMENT.upper()), dict(id=DEPLOYMENT + '/..'), dict(server_id='bad'),
                      dict(revision=REVISION.upper()), dict(revision=REVISION[:7]), dict(revision=None),
                      dict(revision='z' * 40), dict(state='queued'), dict(release_phase='finished')):
            held = dict(HELD, **patch)
            body = dict(BODY, revision=held['revision'], server_id=held['server_id'])
            with self.subTest(patch=patch), self.assertRaises(RuntimeError):
                DecisionGuard(BASE, held, body)
        with self.assertRaises(RuntimeError):
            DecisionGuard(BASE, None, BODY)

    def test_expected_and_actual_body(self):
        missing = [{k: v for k, v in BODY.items() if k != omit} for omit in BODY]
        for body in (None, [], [BODY], {}, *missing, dict(BODY, revision='c' * 40), dict(BODY, server_id=OTHER),
                     dict(BODY, confirm=1), dict(BODY, confirm=1.0), dict(BODY, confirm='true'),
                     dict(BODY, confirm=False), dict(BODY, decision='reject'), dict(BODY, decision=['approve']),
                     dict(BODY, deployment_id=DEPLOYMENT), dict(BODY, extra=None)):
            with self.subTest(body=body):
                with self.assertRaises(RuntimeError):
                    DecisionGuard(BASE, HELD, body)
                self.refused(data=json.dumps(body).encode())

    def test_only_exact_request(self):
        for method in ('post', 'PUT', 'DELETE', 'PATCH', 'OPTIONS', None):
            self.refused(method=method)
        for url in (URL.replace(DEPLOYMENT, OTHER), URL.replace('18432', '18433'), URL.replace('127.0.0.1', 'localhost'),
                    URL.replace('decision', 'inspection'), URL.replace('decision', '%64ecision'),
                    URL.replace('decision', '../decision'), URL + '/', URL + '?', URL + '#', URL + '\n', None):
            self.refused(url=url)
        for content_type in (None, '', 'text/plain', 'application/json; charset=utf-8', 'application/json, text/plain'):
            self.refused(content_type=content_type)

    def test_malformed_or_ambiguous_json(self):
        for data in (None, '', DATA.decode(), bytearray(DATA), b'', DATA[:-1], DATA + DATA, b'\xff' + DATA,
                     DATA.decode().encode('utf-16'), b'\xef\xbb\xbf' + DATA, b'[' * 3000 + b']' * 3000,
                     b' ' * 16384 + DATA, b'{"decision":"reject",' + DATA[1:],
                     b'{"confirm":true,' + DATA[1:], b'{"con\\u0066irm":false,' + DATA[1:]):
            self.refused(data=data)

    def test_early_missing_and_repeated_writes(self):
        early = DecisionGuard(BASE, HELD, BODY)
        self.assertIs(early.accept(*REQUEST), False)
        with self.assertRaises(RuntimeError):
            early.arm()
        self.locked(early)
        missing = DecisionGuard(BASE, HELD, BODY)
        missing.arm()
        self.locked(missing)
        duplicate = DecisionGuard(BASE, HELD, BODY)
        duplicate.arm()
        self.assertIs(duplicate.accept(*REQUEST), True)
        duplicate.check()
        self.assertIs(duplicate.accept(*REQUEST), False)
        self.locked(duplicate)

    def test_no_retry_even_before_check(self):
        for data in (b'{', json.dumps(dict(BODY, server_id=OTHER)).encode()):
            guard = DecisionGuard(BASE, HELD, BODY)
            guard.arm()
            self.assertIs(guard.accept('POST', URL, data, JSON), False)
            self.assertIs(guard.accept(*REQUEST), False)
            self.locked(guard)

    def test_cannot_rearm(self):
        for sent in (False, True):
            guard = DecisionGuard(BASE, HELD, BODY)
            guard.arm()
            if sent:
                self.assertIs(guard.accept(*REQUEST), True)
            with self.assertRaises(RuntimeError):
                guard.arm()
            self.locked(guard)

    def test_concurrent_requests(self):
        guard = DecisionGuard(BASE, HELD, BODY)
        guard.arm()
        with ThreadPoolExecutor(max_workers=4) as pool:
            results = list(pool.map(lambda _: guard.accept(*REQUEST), range(8)))
        self.assertEqual(results.count(True), 1)
        self.locked(guard)

    def test_no_request_data_in_errors_or_output(self):
        output = StringIO()
        with redirect_stdout(output), redirect_stderr(output):
            for args in ((BASE + '?' + CANARY, HELD, BODY), (BASE, dict(HELD, id=CANARY), BODY),
                         (BASE, HELD, dict(BODY, decision=CANARY))):
                with self.assertRaises(RuntimeError) as error:
                    DecisionGuard(*args)
                self.assertNotIn(CANARY, str(error.exception))
            for url, data in ((URL + '?' + CANARY, DATA), (URL, CANARY.encode()),
                              (URL, json.dumps(dict(BODY, secret=CANARY)).encode())):
                guard = DecisionGuard(BASE, HELD, BODY)
                guard.arm()
                self.assertIs(guard.accept('POST', url, data, JSON), False)
                for operation in (guard.check, guard.arm):
                    with self.assertRaises(RuntimeError) as error:
                        operation()
                    for value in (CANARY, DEPLOYMENT, REVISION, SERVER, BASE):
                        self.assertNotIn(value, str(error.exception))
        self.assertEqual(output.getvalue(), '')


class InvestigationTest(unittest.TestCase):
    def locked(self, guard):
        with self.assertRaises(RuntimeError):
            guard.check()
        with self.assertRaises(RuntimeError):
            guard.arm()
        self.assertIs(guard.accept(*FOLLOW), False)

    def refused(self, method='POST', url=FOLLOW_URL, data=FOLLOW_DATA, content_type=JSON):
        guard = InvestigationGuard(BASE, PENDING)
        guard.arm()
        self.assertIs(guard.accept(method, url, data, content_type), False)
        self.assertIs(guard.accept(*FOLLOW), False)
        self.locked(guard)

    def test_exact_pending_receipt(self):
        for base in (None, BASE + '/', BASE + '?' + CANARY, 'http://localhost:18432'):
            with self.subTest(base=base), self.assertRaises(RuntimeError) as error:
                InvestigationGuard(base, PENDING)
            self.assertNotIn(CANARY, str(error.exception))
        missing = [{k: v for k, v in PENDING.items() if k != omit} for omit in PENDING]
        for pending in (None, [], [PENDING], {}, *missing, dict(PENDING, reason=CANARY),
                        dict(PENDING, repository_owner='Acme'), dict(PENDING, repository_name='other'),
                        dict(PENDING, result='Failed'), dict(PENDING, result='RollbackFailed'),
                        dict(PENDING, result='rolled_back'), dict(PENDING, investigation_run_id=RUN),
                        dict(PENDING, investigation_run_id=''), dict(PENDING, rollback_revision=REVISION)):
            with self.subTest(pending=pending), self.assertRaises(RuntimeError) as error:
                InvestigationGuard(BASE, pending)
            self.assertNotIn(CANARY, str(error.exception))
        for key in PENDING:
            for value in (False, 0, 1.0, [], {}, b'', None):
                if value is None and key == 'investigation_run_id':
                    continue
                with self.subTest(key=key, value=value), self.assertRaises(RuntimeError):
                    InvestigationGuard(BASE, dict(PENDING, **{key: value}))

    def test_distinct_ids_and_revisions(self):
        for key in ('deployment_id', 'run_id', 'server_id', 'task_id'):
            for value in (DEPLOYMENT, RUN, SERVER, OTHER, PENDING[key].upper(), PENDING[key] + '/..',
                          '00000000-0000-0000-0000-000000000000', CANARY, PENDING[key].replace('-', '')):
                if value != PENDING[key]:
                    with self.subTest(key=key, value=value), self.assertRaises(RuntimeError):
                        InvestigationGuard(BASE, dict(PENDING, **{key: value}))
        for key in ('revision', 'rollback_revision'):
            for value in ('0' * 40, 'g' * 40, 'F' * 40, 'a' * 39, 'a' * 64, REVISION + '\n'):
                with self.subTest(key=key, value=value), self.assertRaises(RuntimeError):
                    InvestigationGuard(BASE, dict(PENDING, **{key: value}))

    def test_frozen_pins_and_wire_limit(self):
        pending = PENDING.copy()
        guard = InvestigationGuard(BASE, pending)
        pending.clear()
        self.assertEqual(guard.url, FOLLOW_URL)
        guard.arm()
        self.assertIs(guard.accept('POST', FOLLOW_URL, FOLLOW_DATA.ljust(4096), JSON), True)
        guard.check()
        self.refused(data=FOLLOW_DATA.ljust(4097))
        deployment = DecisionGuard(BASE, HELD, BODY)
        deployment.arm()
        self.assertTrue(deployment.accept('POST', URL, DATA.ljust(16384), JSON))
        deployment.check()

    def test_exact_follow_up_request(self):
        for method in ('GET', 'PUT', 'post', None):
            self.refused(method=method)
        for url in (None, URL, FOLLOW_URL + '/', FOLLOW_URL + '?' + CANARY, FOLLOW_URL + '#',
                    FOLLOW_URL.replace(DEPLOYMENT, RUN), FOLLOW_URL.replace('18432', '18433'),
                    FOLLOW_URL.replace('follow-up', 'follow%2Dup')):
            self.refused(url=url)
        for content_type in (None, 'application/json; charset=utf-8', 'text/plain'):
            self.refused(content_type=content_type)
        missing = [{k: v for k, v in FOLLOW_BODY.items() if k != omit} for omit in FOLLOW_BODY]
        for body in (None, [FOLLOW_BODY], *missing, BODY, PENDING, dict(FOLLOW_BODY, task_id=RUN),
                     dict(FOLLOW_BODY, run_id=OTHER), dict(FOLLOW_BODY, server_id=DEPLOYMENT),
                     dict(FOLLOW_BODY, revision=PENDING['rollback_revision']), dict(FOLLOW_BODY, extra=CANARY),
                     dict(FOLLOW_BODY, rollback_revision=PENDING['rollback_revision']),
                     dict(FOLLOW_BODY, deployment_id=DEPLOYMENT), dict(FOLLOW_BODY, confirm=False),
                     dict(FOLLOW_BODY, confirm=1), dict(FOLLOW_BODY, confirm=1.0), dict(FOLLOW_BODY, confirm='true')):
            with self.subTest(body=body):
                self.refused(data=json.dumps(body).encode())
        for data in (None, bytearray(FOLLOW_DATA), FOLLOW_DATA.decode(), b'{', b'\xff', FOLLOW_DATA * 2,
                     b'[' * 2000 + b']' * 2000, b'{"con\\u0066irm":true,' + FOLLOW_DATA[1:]):
            self.refused(data=data)

    def test_cancel_before_confirmation_and_missing_write(self):
        # Opening and cancelling the dialog must leave the guard unarmed.
        early = InvestigationGuard(BASE, PENDING)
        self.assertIs(early.accept(*FOLLOW), False)
        with self.assertRaises(RuntimeError):
            early.arm()
        self.locked(early)
        missing = InvestigationGuard(BASE, PENDING)
        missing.arm()
        self.locked(missing)

    def test_repeated_write_rearm_and_parser_exception(self):
        guard = InvestigationGuard(BASE, PENDING)
        guard.arm()
        self.assertIs(guard.accept(*FOLLOW), True)
        guard.check()
        self.assertIs(guard.accept(*FOLLOW), False)
        self.locked(guard)
        guard = InvestigationGuard(BASE, PENDING)
        guard.arm()
        with self.assertRaises(RuntimeError):
            guard.arm()
        self.locked(guard)
        guard = InvestigationGuard(BASE, PENDING)
        guard.arm()
        with mock.patch('demo_worker_decision.json.loads', side_effect=TimeoutError), self.assertRaises(TimeoutError):
            guard.accept(*FOLLOW)
        self.assertIs(guard.accept(*FOLLOW), False)
        self.locked(guard)


if __name__ == '__main__':
    unittest.main()
