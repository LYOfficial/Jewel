# SPDX-License-Identifier: GPL-3.0-or-later
import json
import subprocess
import threading

import pytest

from jewel_agent.cli import _schemas
from jewel_agent.group import git, run_group
from jewel_agent.loop import MockModel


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
