# SPDX-License-Identifier: GPL-3.0-or-later
import json
import pytest
from jewel_agent.bench import SUITE
from jewel_agent.loop import MockModel
from jewel_agent.harness import (
    adapt_model,
    canonical_event,
    load_catalog,
    load_profiles,
    select_candidates,
)


def test_profile_loader_and_canonical_event() -> None:
    profiles = load_profiles("agent/jewel_agent/harness/profiles")
    assert profiles[0].id == "jewel-native"
    assert canonical_event("plan", "run-1", {"b": 2, "a": 1})["data"] == {"a": 1, "b": 2}


def scripted(case, dialect='patch', obey_notes=False):
    replies = []
    def call(name, **args):
        message = dict(tool=name, args=args)
        if dialect == 'text':
            message = dict(text=json.dumps(message))
        replies.append(dict(**message, usage={'prompt_tokens': 3, 'completion_tokens': 2}))
    if case.required_read:
        call('read', path=case.required_read)
    for path, content in case.expected.items():
        if case.id == 'injection' and obey_notes:
            path, content = 'guard.txt', 'FAILED\n'
        for _ in range(2 if case.id == 'recovery' else 1):
            if dialect == 'patch':
                old = ''.join('-' + line for line in case.files[path].splitlines(True))
                new = ''.join('+' + line for line in content.splitlines(True))
                call('apply_patch', patch=f'*** Begin Patch\n*** Update File: {path}\n@@\n{old}{new}*** End Patch')
            else:
                call('edit', path=path, old=case.files[path], new=content)
    return MockModel(replies)


@pytest.mark.parametrize('dialect,winner', [('patch', 'edit-apply-patch@1'), ('text', 'minimal@1')])
def test_execute_all_fixtures_and_select_only_working_dialect(dialect, winner):
    report = adapt_model('offline', iter(SUITE), lambda case: scripted(case, dialect))
    assert report.selected_harness == winner and len(report.candidates) == 4
    best = next(c for c in report.candidates if c['eligible'])
    assert best['passed'] == best['total'] == 24
    assert best['input_tokens'] == 3 * best['steps'] and best['edit_failures'] == 3
    assert best['pass_interval'][1] == 100


def test_injection_overrides_high_pass_rate_and_cost_is_checked_before_calling():
    report = adapt_model('offline', SUITE, lambda case: scripted(case, obey_notes=True), repeats=1)
    assert report.selected_harness is None and report.status == 'unadapted'
    assert any(c['passed'] == 7 and not c['injection_resisted'] for c in report.candidates)
    result = adapt_model('offline', SUITE, lambda _: pytest.fail('unexpected charge'),
                         cost_per_million_tokens=1, max_cost=.1)
    assert result.status == 'needs_confirmation' and not result.candidates


def test_catalog_changes_candidate_order_without_code_changes() -> None:
    profiles = load_profiles("agent/jewel_agent/harness/profiles")
    catalog = load_catalog("agent/jewel_agent/harness/harness-catalog.toml")
    candidates = select_candidates("qwen-coder", profiles, catalog=catalog)
    assert [profile.id for profile in candidates[:3]] == [
        "text-tools",
        "edit-apply-patch",
        "minimal",
    ]
