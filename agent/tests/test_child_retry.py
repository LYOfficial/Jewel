# SPDX-License-Identifier: GPL-3.0-or-later
"""A role can spend its own remaining turns only after an unambiguous read-only exit."""
import json

import pytest

from jewel_agent.cli import _schemas
from jewel_agent.group import ROLES, git, run_group
from jewel_agent.loop import MockModel, ModelOutputFiltered


def call(name, **args):
    return dict(tool=name, args=args, usage=dict(input_tokens=1, output_tokens=2))


def change(role):
    return call('write', path=role, content=role + '\n')


def report():
    return call('report', summary='done', risks=[], tests=[])


def final():
    return dict(text='private conclusion', usage=dict(input_tokens=1, output_tokens=2))


class Group:
    def __init__(self, parent, monkeypatch, harness='jewel-native@1'):
        self.root = parent / 'checkout'
        self.root.mkdir()
        git(self.root, 'init', '-b', 'main')
        git(self.root, 'commit', '--allow-empty', '-m', 'base')
        self.base = git(self.root, 'rev-parse', 'HEAD')
        self.events = []
        self.requests = {r: [] for r in ROLES}
        self.script = {r: [[change(r), report()]] for r in ROLES}
        self.task = dict(prompt='private parent', model_url='local', model='fixture', run_id='r',
                         gateway_token='planner', child_tokens={r: r for r in ROLES},
                         harness=harness, tester_harness=harness, planner_harness='jewel-native@1')
        self.planner = MockModel([call('delegate', role=r, brief=f'only {r}', files_hint=[r]) for r in ROLES])

        def model(*args, gateway_token, run_id, **kwargs):
            assert run_id == 'r'
            role = gateway_token
            turns = []
            self.requests[role].append(turns)
            script = iter(self.script[role].pop(0))
            group = self

            class Child:
                def next(self, messages, tools):
                    turns.append(messages[1]['content'])
                    assert (tools is None) == (harness == 'text-tools@1')
                    assert 'private parent' not in str(messages)
                    if len(group.requests[role]) == 2:
                        peer = next(r for r in ROLES if r != role)
                        assert 'private conclusion' not in str(messages) and 'only ' + peer not in str(messages)
                        if len(turns) == 1:
                            assert len(messages) == 2 and 'previous attempt' in turns[0]
                            assert not (parent / f'child-{role}' / peer).exists()
                            assert git(group.root, 'rev-parse', 'HEAD') == group.base
                    step = next(script)
                    if isinstance(step, Exception):
                        raise step
                    if tools:
                        return step
                    data = (dict(tool=step['tool'], args=step['args']) if 'tool' in step else dict(final=step['text']))
                    return dict(text=json.dumps(data), usage=step['usage'])

            return Child()

        monkeypatch.setattr('jewel_agent.group.HttpModel', model)

    def execute(self, observer=None):
        def emit(event):
            self.events.append(event)
            if observer:
                observer(event)
        run_group(self.task, self.root, self.planner, _schemas, emit)

    def records(self, kind):
        return [event.data for event in self.events if event.kind.value == kind]

    def unchanged(self):
        assert git(self.root, 'rev-parse', 'HEAD') == self.base
        assert git(self.root, 'status', '--porcelain') == ''
        assert len(git(self.root, 'worktree', 'list').splitlines()) == 1
        assert not self.records('run.finished')


@pytest.mark.parametrize('role', ROLES)
@pytest.mark.parametrize('harness', ['jewel-native@1', 'text-tools@1'])
@pytest.mark.parametrize('last', [final(), report()])
def test_only_the_read_only_role_restarts_from_base(tmp_path, monkeypatch, role, harness, last):
    group = Group(tmp_path, monkeypatch, harness)
    group.script[role] = [[call('git', args=['status']), last], [change(role), report()]]
    group.execute()
    peer = next(r for r in ROLES if r != role)
    assert {r: list(map(len, requests)) for r, requests in group.requests.items()} == {role: [2, 2], peer: [2]}
    assert len(group.records('child.started')) == 2
    assert group.records('child.retry') == [dict(role=role, previous_steps=2)]
    assert [e.kind.value for e in group.events if e.kind.value in ('child.retry', 'child.finished')] == [
        'child.finished', 'child.retry', 'child.finished']
    first, second = group.records('child.finished')
    assert first['role'] == peer and second['role'] == role
    assert first['usage'] == dict(input_tokens=2, output_tokens=4)
    assert second['usage'] == dict(input_tokens=4, output_tokens=8)
    assert len(group.records('harness.metrics')) == 3
    assert {m['role']: m['steps'] for m in group.records('harness.metrics')} == {'planner': 2, role: 4, peer: 2}
    assert group.records('run.finished') == [dict(steps=8, usage=dict(input_tokens=8, output_tokens=16))]
    assert 'private conclusion' not in str(group.events)
    assert sum(e['call_id'].startswith(role + ':retry:') for e in group.records('tool.requested')) == 2
    assert git(group.root, 'rev-list', '--count', group.base + '..HEAD') == '2'
    for child in (first, second):
        assert git(group.root, 'rev-parse', child['patch_ref'] + '^') == group.base
        assert git(group.root, 'show', 'HEAD:' + child['role']) == child['role']


@pytest.mark.parametrize('failure', ['both', 'exception', 'filtered', 'attempted', 'edited', 'dirty', 'deadline',
                                     'truncated', 'malformed'])
def test_a_failed_peer_or_uncertain_exit_never_restarts(tmp_path, monkeypatch, failure):
    group = Group(tmp_path, monkeypatch)
    group.script['tester'] = [[final()]]
    if failure in ('truncated', 'malformed'):
        group.script['tester'] = [[{failure: True}, final()]]
    if failure == 'both':
        group.script['coder'] = [[report()]]
    elif failure in ('exception', 'filtered'):
        group.script['coder'] = [[ConnectionError() if failure == 'exception' else ModelOutputFiltered()]]
    elif failure == 'attempted':
        group.script['coder'] = [[call('edit', path='nonexistent', old='a', new='b'), final()]]
    elif failure == 'edited':
        group.script['coder'] = [[change('coder'), final(), final()]]

    def observe(event):
        if event.kind.value != 'child.finished':
            return
        if failure == 'dirty':
            (tmp_path / 'child-tester' / 'unexpected').write_text('do not continue')
        if failure == 'deadline':
            # Change the group clock only, not the executor or Git timeouts.
            from types import SimpleNamespace
            monkeypatch.setattr('jewel_agent.group.time', SimpleNamespace(monotonic=lambda: float('inf')))

    with pytest.raises((ValueError, RuntimeError, ConnectionError)):
        group.execute(observe)
    assert not group.records('child.retry') and len(group.records('harness.metrics')) == 3
    assert all(len(requests) == 1 for requests in group.requests.values())
    group.unchanged()


@pytest.mark.parametrize('first_steps, outcome', [(14, 'ok'), (15, 'denied'), (14, 'exhausted'), (1, 'empty')])
def test_retry_uses_remaining_turns_only_once(tmp_path, monkeypatch, first_steps, outcome):
    group = Group(tmp_path, monkeypatch)
    reads = [call('git', args=['status' if i % 2 else 'diff']) for i in range(first_steps - 1)]
    attempt = [change('tester'), report()]
    if outcome == 'empty':
        attempt = [final()]
    elif outcome == 'exhausted':
        attempt.insert(0, call('git', args=['status']))
    group.script['tester'] = [[*reads, final()], attempt]
    if outcome == 'ok':
        group.execute()
        assert group.records('run.finished') == [dict(steps=20, usage=dict(input_tokens=20, output_tokens=40))]
    else:
        with pytest.raises((ValueError, RuntimeError)):
            group.execute()
        group.unchanged()
    retries = int(outcome != 'denied')
    assert len(group.records('child.retry')) == retries
    assert len(group.requests['tester']) == retries + 1
    total = sum(map(len, group.requests['tester']))
    assert total == min(16, first_steps + retries * len(attempt))
    assert [m['steps'] for m in group.records('harness.metrics') if m['role'] == 'tester'] == [total]
