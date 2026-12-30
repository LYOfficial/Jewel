# SPDX-License-Identifier: GPL-3.0-or-later
"""One read-only planner and two independently budgeted Git worktrees."""
from concurrent.futures import ThreadPoolExecutor
from itertools import pairwise
from pathlib import Path
import json
import subprocess
import threading
import time

from .codec import Codec
from .events import AgentEvent, EventKind as Kind
from .harness import pinned_profile
from .loop import HttpModel, InvalidReport, LoopMetrics, run_loop
from .policy import ToolPolicy
from .tools import WorkspaceTools


ROLES = ('coder', 'tester')
ROLE_STEPS = 16


def retryable_exit(events, steps, reported):
    # Every turn must be a known read-only operation or the final answer.
    # Don't reset a truncation or format-repair allowance in a new context.
    calls = [e.data['name'] for e in events if e.kind == Kind.TOOL_REQUESTED]
    return (events[-1].kind == Kind.RUN_FINISHED and steps == len(calls) + int(not reported)
            and steps <= ROLE_STEPS - 2 and set(calls) <= {'read', 'glob', 'search', 'git', 'report'})


def git(root: Path, *args: str) -> str:
    return subprocess.run(['git', '--literal-pathspecs', '-c', 'user.name=Jewel Agent',
                           '-c', 'user.email=agent@jewel.invalid', '-c', 'commit.gpgSign=false', *args],
                          cwd=root, capture_output=True, check=True, timeout=20).stdout.decode().rstrip('\r\n')


def run_group(task, root, planner, schemas, emit):
    run = task['run_id']
    tokens = task['child_tokens']
    if set(tokens) != set(ROLES) or len(set([task['gateway_token'], *tokens.values()])) != 3:
        raise ValueError('separate role budgets required')
    deadline = time.monotonic() + min(task.get('max_seconds', 570), 570)
    lock = threading.Lock()
    plans = {}
    deferred = {}
    usage = dict(input_tokens=0, output_tokens=0)
    steps = 0

    def send(kind, **data):
        with lock:
            emit(AgentEvent(kind, run, data))

    def drive(role, model, mapping, prompt, done, harness, previous=None):
        nonlocal steps
        pending = None
        prefix = f'{role}:retry:' if previous else f'{role}:'

        def forward(event):
            nonlocal pending
            if event.kind not in (Kind.TOOL_REQUESTED, Kind.TOOL_RESULT):
                return
            event.data['call_id'] = prefix + str(event.data['call_id'])
            if event.kind == Kind.TOOL_REQUESTED:
                pending = event
            else:
                # Preserve adjacent pairs for the canonical stream even if both
                # independent loops finish an operation simultaneously.
                with lock:
                    emit(pending)
                    emit(event)
                pending = None

        metrics = LoopMetrics()
        defer = False
        try:
            events = run_loop(run, model, ToolPolicy.from_names(mapping), mapping, prompt,
                              codec=Codec(pinned_profile(harness), schemas(list(mapping))), metrics=metrics,
                              max_steps=ROLE_STEPS - (previous.steps if previous else 0),
                              max_seconds=deadline - time.monotonic(), on_event=forward, complete=done,
                              require_report=role in ROLES)
            # Only a normal, read-only conclusion can be retried. Reserve at
            # least one turn for a change and another for the final report.
            if (role in ROLES and previous is None and not metrics.edit_failures
                    and not metrics.tool_parse_failures and retryable_exit(events, metrics.steps, done())):
                with lock:
                    deferred[role] = metrics, harness
                defer = True
                return None
        finally:
            if previous:
                metrics.steps += previous.steps
                metrics.input_tokens += previous.input_tokens
                metrics.output_tokens += previous.output_tokens
            if metrics.steps and not defer:
                send(Kind.HARNESS_METRICS, **metrics.telemetry(role, harness))
        if not done():
            raise ValueError('missing structured result')
        spent = dict(input_tokens=metrics.input_tokens, output_tokens=metrics.output_tokens)
        with lock:
            steps += metrics.steps
            for key in usage:
                usage[key] += spent[key]
        edits = {request.data['args']['path'] for request, result in pairwise(events)
                 if request.kind == Kind.TOOL_REQUESTED and request.data['name'] in ('write', 'edit')
                 and result.kind == Kind.TOOL_RESULT and not (isinstance(result.data['result'], dict)
                                                            and 'error' in result.data['result'])}
        return spent, edits

    def delegate(role, brief, files_hint):
        if role not in ROLES or role in plans or not brief.strip() or len(brief) > 2000 or len(files_hint) > 8:
            raise ValueError('invalid assignment')
        for path in files_hint:
            if len(path) > 512:
                raise ValueError('invalid hint')
            workspace._path(path, writable=True)
        plans[role] = dict(brief=brief, files_hint=files_hint)
        return {'assigned': role}

    send(Kind.RUN_STARTED, prompt=task['prompt'])
    workspace = WorkspaceTools(root)
    tools = dict(read=workspace.read, glob=workspace.glob, search=workspace.search, delegate=delegate)
    drive('planner', planner, tools, 'Plan two independent changes. Call delegate once for coder '
          'and once for tester with separate paths, concrete briefs and a shared contract. '
          'Each must change files. Task:\n' + task['prompt'], lambda: len(plans) == 2,
          task.get('planner_harness') or task['harness'])
    send(Kind.GROUP_PLAN, **plans)
    plan = '\n'.join(f"- {role}: {plans[role]['brief']}" for role in ROLES)
    base = git(root, 'rev-parse', 'HEAD')
    paths = {}

    def child(role, *, retry=False):
        path = paths[role]
        if retry:
            if (git(path, 'rev-parse', 'HEAD') != base
                    or git(path, 'status', '--porcelain', '--untracked-files=all', '--ignored')):
                raise ValueError('child workspace changed before retry')
            if time.monotonic() >= deadline:
                raise RuntimeError('agent wall-clock budget exhausted')
        harness = task['tester_harness'] if role == 'tester' else task['harness']
        model = HttpModel(task['model_url'], task['model'], gateway_token=tokens[role], run_id=run)
        result = {}

        def report(summary, risks, tests):
            if not summary.strip() or len(summary) > 2000 or len(risks) + len(tests) > 32 or any(
                    len(item) > 512 for item in risks + tests):
                raise InvalidReport('invalid child report')
            result.update(summary=summary, risks=risks, tests=tests)
            return {'accepted': True}

        mapping = WorkspaceTools(path).as_mapping()
        mapping['report'] = report
        prompt = f'Role: {role}. Implement your assignment only, then call report with summary, risks and tests ' \
                 '(use [] for tests not run). Assignment:\n' + json.dumps(plans[role], ensure_ascii=False)
        previous = None
        if retry:
            previous, _ = deferred.pop(role)
            send(Kind.CHILD_RETRY, role=role, previous_steps=previous.steps)
            prompt += ('\nThe previous attempt ended without a file change. Re-evaluate this assignment once '
                       'from the same base. Stay within the original scope and safety policy. '
                       'Do not invent unrelated changes to produce a patch.')
        else:
            send(Kind.CHILD_STARTED, role=role, harness=harness, base=base)
        outcome = drive(role, model, mapping, prompt, lambda: bool(result), harness, previous)
        if outcome is None:
            return None
        spent, edits = outcome
        if not 1 <= len(edits) <= 16:
            raise ValueError('expected a bounded nonempty patch')
        git(path, 'add', '--', *sorted(edits))
        changed = git(path, 'diff', '--cached', '--name-only', '-z', '--no-renames').rstrip('\0').split('\0')
        if set(changed) != edits:
            raise ValueError('unexpected staged paths')
        git(path, 'commit', '-m', f'Jewel {role} contribution')
        patch = git(path, 'rev-parse', 'HEAD')
        send(Kind.CHILD_FINISHED, role=role, changed_files=changed, patch_ref=patch, usage=spent, **result)
        return patch, edits

    try:
        for role in ROLES:
            path = root.parent / f'child-{role}'
            git(root, 'worktree', 'add', '--detach', str(path), base)
            paths[role] = path
        try:
            with ThreadPoolExecutor(max_workers=2) as pool:
                jobs = [pool.submit(child, role) for role in ROLES]
                patches = [job.result() for job in jobs]
            # Both loops have stopped. Never replay an exception, a partial
            # write, both roles or the successful peer's patch.
            if len(deferred) == 2:
                raise ValueError('both children returned without changes')
            if deferred:
                role = next(iter(deferred))
                patches[ROLES.index(role)] = child(role, retry=True)
        finally:
            for role, (metrics, harness) in deferred.items():
                send(Kind.HARNESS_METRICS, **metrics.telemetry(role, harness))
        if len(set().union(*(edits for _, edits in patches))) > 16:
            raise ValueError('combined patch exceeds publication limit')
        for patch, _ in patches:
            try:
                git(root, 'cherry-pick', patch)
            except subprocess.CalledProcessError:
                conflicts = git(root, 'diff', '--name-only', '--diff-filter=U', '-z').rstrip('\0')
                git(root, 'cherry-pick', '--abort')
                git(root, 'reset', '--hard', base)
                if conflicts:
                    send(Kind.GROUP_CONFLICT, paths=conflicts.split('\0'))
                raise
    finally:
        for path in paths.values():
            git(root, 'worktree', 'remove', '--force', str(path))
    send(Kind.RUN_FINISHED, steps=steps, usage=usage)
    return plan
