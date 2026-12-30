# SPDX-License-Identifier: GPL-3.0-or-later
import json
import subprocess
import threading

import pytest

from jewel_agent.cli import _schemas
from jewel_agent.codec import Codec
from jewel_agent.group import git, run_group
from jewel_agent.harness import pinned_profile
from jewel_agent.loop import InvalidReport, LoopMetrics, MockModel, ModelOutputTruncated, run_loop
from jewel_agent.policy import ToolPolicy


def call(tool, **args):
    return dict(tool=tool, args=args, usage={'input_tokens': 1, 'output_tokens': 2})


@pytest.mark.parametrize(('conflict', 'planner_harness'), [(False, None), (True, None), (False, 'text-tools@1')])
def test_group_combines_only_complete_parallel_patches(tmp_path, monkeypatch, conflict, planner_harness):
    root = tmp_path / 'checkout'
    root.mkdir()
    git(root, 'init', '-b', 'main')
    (root / 'a').write_text('base\n')
    git(root, 'add', 'a')
    git(root, 'commit', '-m', 'base')
    base = git(root, 'rev-parse', 'HEAD')
    barrier = threading.Barrier(2, timeout=5)
    paths = {'coder': 'a', 'tester': 'a' if conflict else 'b'}
    task = dict(prompt='private parent context', model_url='local', model='model', run_id='run',
                gateway_token='planner', child_tokens={r: r for r in paths},
                harness='jewel-native@1', tester_harness='jewel-native@1')
    events = []
    calls = [call('delegate', role=role, brief=role, files_hint=[path]) for role, path in paths.items()]
    if planner_harness:
        task['planner_harness'] = planner_harness
        calls = [dict(text=json.dumps(dict(tool=c['tool'], args=c['args'])), usage=c['usage']) for c in calls]
    planner = MockModel(calls)

    class Model:
        def __init__(self, *_args, gateway_token, **_kwargs):
            self.role = gateway_token

        def next(self, messages, _tools):
            assert any(s['function']['name'] == 'write' for s in _tools)
            if len(messages) == 2:
                assert task['prompt'] not in str(messages) and self.role in messages[1]['content']
                return call('write', path=paths[self.role], content=self.role + '\n')
            barrier.wait()
            assert git(root, 'rev-parse', 'HEAD') == base
            for role, path in paths.items():
                assert (tmp_path / ('child-' + role) / path).read_text() == role + '\n'
            return call('report', summary='done', risks=[], tests=[])

    monkeypatch.setattr('jewel_agent.group.HttpModel', Model)
    if conflict:
        with pytest.raises(subprocess.CalledProcessError):
            run_group(task, root, planner, _schemas, events.append)
        assert git(root, 'rev-parse', 'HEAD') == base and (root / 'a').read_text() == 'base\n'
        assert events[-1].kind.value == 'group.conflict' and events[-1].data['paths'] == ['a']
    else:
        run_group(task, root, planner, _schemas, events.append)
        assert git(root, 'rev-list', '--count', base + '..HEAD') == '2'
        assert git(root, 'show', 'HEAD:a') == 'coder' and git(root, 'show', 'HEAD:b') == 'tester'
        assert events[-1].data['usage'] == dict(input_tokens=6, output_tokens=12)
    metrics = {e.data['role']: e.data['harness'] for e in events if e.kind.value == 'harness.metrics'}
    assert metrics == dict(planner=planner_harness or task['harness'], coder=task['harness'], tester=task['tester_harness'])
    assert git(root, 'status', '--porcelain') == ''
    assert len(git(root, 'worktree', 'list').splitlines()) == 1
    assert not list(tmp_path.glob('child-*'))


@pytest.mark.parametrize('harness', ['jewel-native@1', 'text-tools@1'])
@pytest.mark.parametrize('reason', ['missing', 'invalid'])
def test_group_repairs_only_the_affected_child_report(tmp_path, monkeypatch, harness, reason):
    root = tmp_path / 'checkout'
    root.mkdir()
    git(root, 'init', '-b', 'main')
    git(root, 'commit', '--allow-empty', '-m', 'base')
    roles = ('coder', 'tester')
    task = dict(prompt='parent', model_url='local', model='model', run_id='run', gateway_token='planner',
                child_tokens={r: r for r in roles}, harness=harness, tester_harness=harness,
                planner_harness='jewel-native@1')
    planner = MockModel([call('delegate', role=r, brief=r, files_hint=[r]) for r in roles])
    turns = {role: 0 for role in roles}
    events = []

    class Model:
        def __init__(self, *_args, gateway_token, **_kwargs):
            self.role = gateway_token
            assert turns[self.role] == 0

        def next(self, messages, tools):
            turns[self.role] += 1
            n = turns[self.role]
            if n == 1:
                response = call('write', path=self.role, content='original')
            elif n == 2 and self.role == 'tester':
                if reason == 'missing':
                    answer = 'private answer'
                    return dict(text=answer if tools else json.dumps(dict(final=answer)),
                                usage=dict(input_tokens=1, output_tokens=2))
                response = call('report', summary='  ', risks=[], tests=[])
            else:
                assert n == (3 if self.role == 'tester' else 2)
                if self.role == 'tester':
                    assert 'private answer' not in str(messages)
                    assert 'report' in messages[-1]['content']
                    if tools:
                        declared = [s['function']['name'] for s in tools]
                        assert 'write' in declared and 'report' in declared
                response = call('report', summary=self.role, risks=[], tests=[])
            if tools:
                return response
            return dict(text=json.dumps(dict(tool=response['tool'], args=response['args'])), usage=response['usage'])

    monkeypatch.setattr('jewel_agent.group.HttpModel', Model)
    run_group(task, root, planner, _schemas, events.append)
    assert turns == dict(coder=2, tester=3)
    assert events[-1].data == dict(steps=7, usage=dict(input_tokens=7, output_tokens=14))
    assert 'private answer' not in str(events)
    metrics = [event.data for event in events if event.kind.value == 'harness.metrics']
    assert len(metrics) == 3
    assert {m['role']: m.get('report_retry') for m in metrics} == dict(planner=None, coder=None, tester=reason)
    for i, event in enumerate(events):
        if event.kind.value == 'tool.requested':
            assert events[i+1].kind.value == 'tool.result'
            assert events[i+1].data['call_id'] == event.data['call_id']
    assert all(git(root, 'show', 'HEAD:' + role) == 'original' for role in roles)
    assert not list(tmp_path.glob('child-*'))


@pytest.mark.parametrize(('last', 'error'), [
    (call('write', path='x', content='changed'), ValueError),
    (dict(text='finished'), ValueError),
    (dict(malformed=True), ValueError),
    (dict(truncated=True), ModelOutputTruncated),
    (call('report', summary=' ', risks=[], tests=[]), InvalidReport),
])
def test_report_retry_is_one_turn_and_cannot_repeat_edits(last, error):
    writes = []

    def report(**_kwargs):
        raise InvalidReport()

    tools = dict(write=lambda path, content: writes.append(content), report=report)
    metrics = LoopMetrics()
    model = MockModel([call('write', path='x', content='original'), dict(text='finished'), last, dict(text='unused')])
    with pytest.raises(error):
        run_loop('r', model, ToolPolicy.from_names(tools), tools, 'task', metrics=metrics,
                 complete=lambda: False, require_report=True, codec=Codec(pinned_profile('jewel-native@1'), _schemas(list(tools))))
    assert writes == ['original'] and metrics.steps == 3 and metrics.report_retry == 'missing'
    assert len(model.responses) == 1


@pytest.mark.parametrize('limit', [dict(max_steps=2), dict(max_tokens=3), dict()])
def test_report_retry_requires_edit_and_remaining_budget(limit):
    tools = dict(write=lambda **args: args, report=lambda **args: args)
    metrics = LoopMetrics()
    model = MockModel(([call('write', path='x', content='original')] if limit else []) +
                      [dict(text='finished'), dict(text='unused')])
    run_loop('r', model, ToolPolicy.from_names(tools), tools, 'task', metrics=metrics,
             complete=lambda: False, require_report=True, codec=Codec(pinned_profile('jewel-native@1'), _schemas(list(tools))),
             **limit)
    assert metrics.report_retry is None and len(model.responses) == 1


@pytest.mark.parametrize('stop', ['cancelled', 'deadline', 'gateway'])
def test_report_repair_stops_on_cancellation_deadline_or_unknown_gateway_result(monkeypatch, stop):
    tools = dict(write=lambda **args: args, report=lambda **args: args)
    metrics = LoopMetrics()
    model = MockModel([call('write', path='x', content='original'), dict(text='finished'), dict(text='unused')])
    clock = iter([0, 0, 1, 1, 2, 3])
    cancelled = iter([False, False, False, False, True])
    if stop == 'deadline':
        monkeypatch.setattr('jewel_agent.loop.time.monotonic', lambda: next(clock))
    elif stop == 'gateway':
        def next_turn(*args):
            if metrics.steps == 2:
                raise ConnectionError()
            return MockModel.next(model, *args)
        model.next = next_turn

    def run():
        return run_loop('r', model, ToolPolicy.from_names(tools), tools, 'task', metrics=metrics, max_seconds=3,
                        complete=lambda: False, require_report=True, cancelled=lambda: stop == 'cancelled' and next(cancelled),
                        codec=Codec(pinned_profile('jewel-native@1'), _schemas(list(tools))))

    if stop == 'cancelled':
        assert run()[-1].data == dict(error='cancelled')
    else:
        with pytest.raises(ConnectionError if stop == 'gateway' else RuntimeError):
            run()
    assert metrics.steps == 2 and metrics.report_retry is None
    assert len(model.responses) == (2 if stop == 'gateway' else 1)
