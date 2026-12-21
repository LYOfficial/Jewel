# SPDX-License-Identifier: GPL-3.0-or-later
"""Allow one pinned write from the isolated worker demo's browser route."""
import json
import re
from threading import Lock


_BASE = re.compile(r'http://127\.0\.0\.1:([1-9][0-9]{0,4})')
_ID = re.compile('[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}')
_HELD = 'awaiting_approval'


def _matches(body, expected):
    # Python would otherwise accept both 1 and 1.0 as True.
    return (type(body) is dict and body.keys() == expected.keys()
            and all(type(body[k]) is type(v) and body[k] == v for k, v in expected.items()))


def _unique(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError('Duplicate JSON field')
    return result


class _WriteGuard:
    """Route every non-login write here, including writes before final confirmation."""

    _max_bytes = 16 * 1024

    def __init__(self, base, path, expected):
        origin = type(base) is str and _BASE.fullmatch(base)
        if not origin or int(origin[1]) > 65535:
            raise RuntimeError('Invalid browser approval context')
        self._expected = expected
        self._url = base + '/api/v1/' + path
        self._state = 'waiting'
        self._lock = Lock()

    @property
    def url(self) -> str:
        return self._url

    def arm(self) -> None:
        """Call once immediately before clicking the final confirmation button."""
        with self._lock:
            if self._state != 'waiting':
                self._state = 'failed'
                raise RuntimeError('Cannot arm browser approval')
            self._state = 'armed'

    def accept(self, method: str, url: str, post_data_buffer: bytes | None, content_type: str | None) -> bool:
        with self._lock:
            state = self._state
            self._state = 'failed'
            route = self._route(state)
            if route is None:
                return False
            target, validate, next_state = route
            if not (type(method) is str and method == 'POST'
                    and type(url) is str and url == target
                    and type(content_type) is str and content_type == 'application/json'
                    and type(post_data_buffer) is bytes and len(post_data_buffer) <= self._max_bytes):
                return False
            try:
                body = json.loads(post_data_buffer.decode('utf-8'), object_pairs_hook=_unique)
            except (ValueError, RecursionError):
                return False
            if not validate(body):
                return False
            self._state = next_state
            return True

    def _route(self, state):
        if state == 'armed':
            return self.url, self._accept_body, 'accepted'
        return None

    def _accept_body(self, body) -> bool:
        return _matches(body, self._expected)

    def check(self) -> None:
        """Require exactly one permitted write, regardless of the HTTP response."""
        with self._lock:
            if self._state != 'accepted':
                self._state = 'failed'
                raise RuntimeError('Expected exactly one browser approval')


class TaskGuard(_WriteGuard):
    """Allow one TaskDialog submission with the demo's exact repository bindings."""

    def __init__(self, base: str, repository: str, models: list[dict]):
        from demo_worker_merge import DESCRIPTION, TITLE

        if type(models) is not list:
            raise RuntimeError('Invalid task bindings')
        rows = models[:3]  # Snapshot both entries and detect any extra binding.
        if len(rows) != 2 or not all(type(item) is dict for item in rows):
            raise RuntimeError('Invalid task bindings')
        bindings = [item.copy() for item in rows]
        if not all(type(key) is str for item in bindings for key in item):
            raise RuntimeError('Invalid task bindings')
        ids = (repository, bindings[0].get('model_id'), bindings[1].get('model_id'))
        if not (all(type(i) is str and _ID.fullmatch(i) and i != '00000000-0000-0000-0000-000000000000'
                    for i in ids) and len(set(ids)) == 3):
            raise RuntimeError('Invalid task identities')
        coder = dict(role='coder', model_id=ids[1], model='mock-agent', protocol='openai_compatible', harness='minimal@1')
        reviewer = dict(role='reviewer', model_id=ids[2], model='mock-reviewer',
                        protocol='openai_compatible', harness='jewel-native@1')
        if not (_matches(bindings[0], coder) and _matches(bindings[1], reviewer)):
            raise RuntimeError('Invalid task bindings')
        task = dict(owner='acme', repository='e2e-api', title=TITLE, description=DESCRIPTION,
                    mode='single', merge_policy='agent_plus_human', max_rework=1)
        preview = dict(repository_id=repository, default_branch='main', models=bindings, tester_harness=None)
        super().__init__(base, 'task-runs', dict(task=task, preview=preview))
        self._request_id = None

    @property
    def request_id(self) -> str | None:
        with self._lock:
            return self._request_id

    def _accept_body(self, body) -> bool:
        if type(body) is not dict or body.keys() != {'request_id', 'task', 'preview'}:
            return False
        request_id = body['request_id']
        if not (type(request_id) is str and re.fullmatch('[0-9a-f]{32}', request_id)
                and _matches(body['task'], self._expected['task'])
                and _matches(body['preview'], self._expected['preview'])):
            return False
        self._request_id = request_id
        return True


class DispatchGuard(_WriteGuard):
    """Allow one post-merge dispatch pinned to the approved workflow and secret version."""

    def __init__(self, base: str, run: str, approval: dict):
        if type(approval) is not dict:
            raise RuntimeError('Invalid dispatch approval')
        grant = approval.copy()
        if not all(type(key) is str for key in grant):
            raise RuntimeError('Invalid dispatch approval')
        bindings = grant.pop('bindings', None)
        revision = grant.get('revision')
        if not (type(bindings) is list and type(revision) is str
                and re.fullmatch('[0-9a-f]{40}', revision) and revision != '0' * 40
                and _matches(grant, dict(branch='main', revision=revision, path='.github/workflows/ci.yml'))):
            raise RuntimeError('Invalid dispatch approval')

        rows = bindings[:2]  # Snapshot the single binding and detect extras.
        if len(rows) != 1 or type(rows[0]) is not dict:
            raise RuntimeError('Invalid dispatch binding')
        binding = rows[0].copy()
        if not all(type(key) is str for key in binding):
            raise RuntimeError('Invalid dispatch binding')
        scope = binding.get('scope')
        if type(scope) is not str or not scope.startswith('repository:'):
            raise RuntimeError('Invalid dispatch scope')
        ids = (run, scope.removeprefix('repository:'), binding.get('revision'))
        if not (all(type(i) is str and _ID.fullmatch(i) and i != '00000000-0000-0000-0000-000000000000'
                    for i in ids) and len(set(ids)) == 3):
            raise RuntimeError('Invalid dispatch identities')
        expected = dict(job='report', env='REPORT_KEY', name='REPORT_KEY', kind='secret', scope=scope, revision=ids[2])
        if not _matches(binding, expected):
            raise RuntimeError('Invalid dispatch binding')
        grant['bindings'] = [expected]
        body = dict(auto_checks=False, post_merge_checks=True, workflow_grant=grant)
        super().__init__(base, f'runs/{run}/dispatch', body)


class BindGuard(_WriteGuard):
    """Require two relay previews before arming one pinned release binding."""

    def __init__(self, base: str, run: str, pin: dict):
        from demo_worker_release import DIGEST

        if type(pin) is not dict:
            raise RuntimeError('Invalid release pin')
        pin = pin.copy()
        if not all(type(key) is str for key in pin):
            raise RuntimeError('Invalid release pin')
        server, revision = pin.get('server_id'), pin.get('revision')
        if not (all(type(i) is str and _ID.fullmatch(i) and i != '00000000-0000-0000-0000-000000000000'
                    for i in (run, server)) and run != server):
            raise RuntimeError('Invalid release identities')
        if not (type(revision) is str and re.fullmatch('[0-9a-f]{40}', revision) and revision != '0' * 40
                and _matches(pin, dict(server_id=server, branch='main', revision=revision, config_digest=DIGEST))):
            raise RuntimeError('Invalid release pin')
        body = dict(server_id=server, require_approval=True, expected=pin)
        super().__init__(base, f'runs/{run}/release', body)
        self._preview = dict(server_id=server, transport='relay')
        self._state = 'first_preview'

    @property
    def preview_url(self) -> str:
        return self.url + '/preview'

    def _route(self, state):
        if state == 'first_preview':
            return self.preview_url, self._accept_preview, 'second_preview'
        if state == 'second_preview':
            return self.preview_url, self._accept_preview, 'waiting'
        return super()._route(state)

    def _accept_preview(self, body) -> bool:
        return _matches(body, self._preview)


class DecisionGuard(_WriteGuard):
    def __init__(self, base: str, held: dict, body: dict):
        if type(held) is not dict:
            raise RuntimeError('Invalid browser approval context')
        deployment, server = held.get('id'), held.get('server_id')
        ids = (deployment, held.get('run_id'), server)
        revision = held.get('revision')
        if not (all(type(i) is str and _ID.fullmatch(i) for i in ids) and len(set(ids)) == 3
                and type(revision) is str and re.fullmatch('[0-9a-f]{40}', revision)
                and held.get('state') == held.get('release_phase') == _HELD):
            raise RuntimeError('Invalid held deployment')
        expected = dict(server_id=server, revision=revision, decision='approve', confirm=True)
        if not _matches(body, expected):
            raise RuntimeError('Invalid expected approval')
        super().__init__(base, f'deployments/{deployment}/decision', expected)


def _pr_pins(pr_id: str, pins: dict) -> dict:
    """Validate and snapshot the exact PR revision shared by checks, review and merge."""
    if not (type(pr_id) is str and _ID.fullmatch(pr_id) and type(pins) is dict):
        raise RuntimeError('Invalid PR context')
    pins = pins.copy()
    if not (all(type(key) is str for key in pins)
            and pins.keys() == {'source_oid', 'target_oid', 'expected_revision'}):
        raise RuntimeError('Invalid PR context')
    source, target, revision = pins['source_oid'], pins['target_oid'], pins['expected_revision']
    if not (all(type(oid) is str and re.fullmatch('[0-9a-f]{40}', oid) and oid != '0' * 40
                for oid in (source, target)) and source != target
            and type(revision) is int and 0 <= revision < 2**53):
        raise RuntimeError('Invalid PR context')
    return pins


class CheckGuard(_WriteGuard):
    """Allow one manual rework check for the pinned PR revision."""

    def __init__(self, base: str, pr_id: str, pins: dict):
        expected = _pr_pins(pr_id, pins)
        if pr_id == '00000000-0000-0000-0000-000000000000':
            raise RuntimeError('Invalid PR context')
        expected['path'] = '.github/workflows/rework.yml'
        if expected['expected_revision'] == 0:
            del expected['expected_revision']  # RepositoryChecks omits the initial revision.
        super().__init__(base, f'pull-requests/{pr_id}/checks', expected)


class ApprovalGuard(_WriteGuard):
    """Allow one human review of the pinned PR revision."""

    def __init__(self, base: str, pr_id: str, pins: dict):
        expected = dict(_pr_pins(pr_id, pins), decision='approve', body='Verified health.md against health.py.')
        super().__init__(base, f'pull-requests/{pr_id}/reviews', expected)


class MergeGuard(_WriteGuard):
    """Allow one merge of the pinned PR revision."""

    def __init__(self, base: str, pr_id: str, pins: dict):
        expected = dict(_pr_pins(pr_id, pins), method='merge')
        super().__init__(base, f'pull-requests/{pr_id}/merge', expected)


class SignatureGuard(_WriteGuard):
    def __init__(self, base, pending):
        pr = pending['pr_id']
        expected = {k: pending[k] for k in ('policy_revision', 'assignment_revision', 'source_oid', 'target_oid')}
        expected['expected_revision'] = pending['edit_revision']
        if not (_ID.fullmatch(pr) and type(expected['expected_revision']) is int and expected['expected_revision'] >= 0
                and type(expected['policy_revision']) is int and expected['policy_revision'] == 1
                and re.fullmatch('[0-9a-f]{64}', expected['assignment_revision'])
                and expected['source_oid'] != expected['target_oid']
                and all(re.fullmatch('[0-9a-f]{40}', expected[k]) for k in ('source_oid', 'target_oid'))):
            raise RuntimeError('Invalid team signature context')
        super().__init__(base, f'pull-requests/{pr}/team-approval', expected)


class InvestigationGuard(_WriteGuard):
    """Pin the first investigation to the demo's pending rollback receipt."""

    _max_bytes = 4096

    def __init__(self, base: str, pending: dict):
        if type(pending) is not dict:
            raise RuntimeError('Invalid investigation context')
        receipt = pending.copy()
        if not all(type(key) is str for key in receipt):
            raise RuntimeError('Invalid investigation context')
        ids = tuple(receipt.get(k) for k in ('deployment_id', 'run_id', 'server_id', 'task_id'))
        revisions = (receipt.get('revision'), receipt.get('rollback_revision'))
        if not (all(type(i) is str and _ID.fullmatch(i) and i != '00000000-0000-0000-0000-000000000000'
                    for i in ids) and len(set(ids)) == 4
                and all(type(r) is str and re.fullmatch('[0-9a-f]{40}', r) and r != '0' * 40 for r in revisions)
                and revisions[0] != revisions[1]):
            raise RuntimeError('Invalid investigation context')
        deployment, run, server, task = ids
        pins = dict(run_id=run, server_id=server, revision=revisions[0], task_id=task)
        if not _matches(receipt, dict(pins, deployment_id=deployment, rollback_revision=revisions[1],
                                      result='RolledBack', repository_owner='acme', repository_name='e2e-api',
                                      investigation_run_id=None)):
            raise RuntimeError('Invalid investigation context')
        super().__init__(base, f'deployments/{deployment}/follow-up', dict(pins, confirm=True))
