# SPDX-License-Identifier: GPL-3.0-or-later
import json
import subprocess

import pytest

from jewel_agent.cli import _schemas
from jewel_agent.codec import Codec
from jewel_agent.harness import pinned_profile
from jewel_agent.loop import MockModel, run_loop
from jewel_agent.policy import ToolPolicy
from jewel_agent.tools import WorkspaceTools


def drive(root, profile, replies, names=('read', 'edit')):
    return run_loop('test', MockModel(replies), ToolPolicy.from_names(names),
                    WorkspaceTools(root).as_mapping(), 'fix a',
                    codec=Codec(pinned_profile(profile + '@1'), _schemas(list(names))))


@pytest.mark.parametrize('profile,call', [
    ('jewel-native', dict(tool='edit', args=dict(path='a', old='old', new='new'))),
    ('edit-str-replace', dict(tool='str_replace', args=dict(path='a', old='old', new='new'))),
    ('edit-apply-patch', dict(tool='apply_patch', args=dict(patch='*** Begin Patch\n*** Update File: a\n@@\n-old\n+new\n*** End Patch'))),
    ('edit-unified-diff', dict(tool='unified_diff', args=dict(patch='--- a/a\n+++ b/a\n@@ -2 +2 @@\n-old\n+new'))),
    ('minimal', dict(text=json.dumps(dict(tool='edit', args=dict(path='a', old='old', new='new'))))),
])
def test_dialects_produce_the_same_workspace_and_events(tmp_path, profile, call):
    (tmp_path / 'a').write_text('first\nold\nlast')
    events = drive(tmp_path, profile, [call, dict(text='{"final":"done"}')])
    assert (tmp_path / 'a').read_text() == 'first\nnew\nlast'
    assert [e.kind.value for e in events] == ['run.started', 'tool.requested', 'tool.result', 'message', 'run.finished']
    assert events[1].data['name'] == events[2].data['name'] == 'edit'
    assert events[1].data['call_id'] == events[2].data['call_id']
    assert 'patch' not in events[1].data['args']


def test_recovery_charges_invalid_calls_and_has_a_bound(tmp_path):
    (tmp_path / 'a').write_text('old')
    bad = dict(malformed=True, usage={'prompt_tokens': 4})
    stale = dict(tool='edit', args=dict(path='a', old='missing', new='new'))
    fixed = dict(tool='edit', args=dict(path='a', old='old', new='new'))
    events = drive(tmp_path, 'jewel-native', [bad, stale, fixed])
    assert 'error' in events[2].data['result']
    assert (tmp_path / 'a').read_text() == 'new'
    assert events[-1].data['usage']['input_tokens'] == 4
    with pytest.raises(ValueError):
        drive(tmp_path, 'jewel-native', [bad] * 3)
    with pytest.raises(RuntimeError, match='repeated'):
        drive(tmp_path, 'jewel-native', [dict(tool='read', args=dict(path='a'))] * 3)


def test_git_short_status_followed_by_real_edit(tmp_path):
    subprocess.run(['git', 'init', '-q', str(tmp_path)], check=True)
    (tmp_path / 'pending.txt').write_text('pending')
    events = drive(tmp_path, 'jewel-native', [
        dict(tool='git', args=dict(args=['status', '--short'])),
        dict(tool='write', args=dict(path='sum.py', content='def add(a, b): return a + b\n')),
        dict(text='done'),
    ], ('git', 'write'))
    assert events[2].data['result'].strip() == '?? pending.txt'
    assert events[-1].kind.value == 'run.finished' and (tmp_path / 'sum.py').is_file()
    for args in ([], [[]], ['status', '--short', '.'], ['status', '--ignored'], ['branch', 'new'], ['add']):
        with pytest.raises(PermissionError):
            WorkspaceTools(tmp_path).git(args)


def test_ambiguous_patch_and_undeclared_edits_never_write(tmp_path):
    (tmp_path / 'a').write_text('old\nold\n')
    patch = dict(tool='unified_diff', args=dict(patch='--- a/a\n+++ b/a\n@@ -1 +1 @@\n-old\n+new'))
    with pytest.raises(ValueError, match='ambiguous'):
        drive(tmp_path, 'edit-unified-diff', [patch] * 3)
    with pytest.raises(PermissionError):
        drive(tmp_path, 'edit-unified-diff', [patch], ('read',))
    with pytest.raises(ValueError, match='unknown'):
        pinned_profile('minimal@2')
    assert (tmp_path / 'a').read_text() == 'old\nold\n'
