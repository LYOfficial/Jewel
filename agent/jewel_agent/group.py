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
    usage = dict(input_tokens=0, output_tokens=0)
    steps = 0

    def send(kind, **data):
        with lock:
            emit(AgentEvent(kind, run, data))

    def drive(role, model, mapping, prompt, done, harness):
        nonlocal steps
        pending = None

        def forward(event):
            nonlocal pending
            if event.kind not in (Kind.TOOL_REQUESTED, Kind.TOOL_RESULT):
                return
            event.data['call_id'] = f"{role}:{event.data['call_id']}"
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
        try:
            events = run_loop(run, model, ToolPolicy.from_names(mapping), mapping, prompt,
                              codec=Codec(pinned_profile(harness), schemas(list(mapping))), metrics=metrics,
                              max_seconds=deadline - time.monotonic(), on_event=forward, complete=done,
                              require_report=role in ROLES)
        finally:
            if metrics.steps:
                send(Kind.HARNESS_METRICS, **metrics.telemetry(role, harness))
        if not done():
            raise ValueError('missing structured result')
        final = events[-1].data
        with lock:
            steps += final['steps']
            for key in usage:
                usage[key] += final['usage'][key]
        edits = {request.data['args']['path'] for request, result in pairwise(events)
                 if request.kind == Kind.TOOL_REQUESTED and request.data['name'] in ('write', 'edit')
                 and result.kind == Kind.TOOL_RESULT and not (isinstance(result.data['result'], dict)
                                                            and 'error' in result.data['result'])}
        return final['usage'], edits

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

    def child(role):
        path = paths[role]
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
        send(Kind.CHILD_STARTED, role=role, harness=harness, base=base)
        prompt = f'Role: {role}. Implement your assignment only, then call report with summary, risks and tests ' \
                 '(use [] for tests not run). Assignment:\n' + json.dumps(plans[role], ensure_ascii=False)
        spent, edits = drive(role, model, mapping, prompt, lambda: bool(result), harness)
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
        with ThreadPoolExecutor(max_workers=2) as pool:
            jobs = [pool.submit(child, role) for role in ROLES]
            patches = [job.result() for job in jobs]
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
