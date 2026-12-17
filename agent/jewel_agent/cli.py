# SPDX-License-Identifier: GPL-3.0-or-later
"""NDJSON command line entry point for the native Jewel Agent."""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

from .checkpoint import redact, write_checkpoint
from .events import AgentEvent, EventKind
from .loop import HttpModel, LoopMetrics, MockModel, run_loop
from .policy import ToolPolicy
from .tools import GIT_VIEWS, WorkspaceTools
from .codec import Codec
from .harness import pinned_profile


def _schemas(names: list[str]) -> list[dict[str, Any]]:
    properties: dict[str, dict[str, Any]] = {
        "read": {"path": {"type": "string"}},
        "write": {"path": {"type": "string"}, "content": {"type": "string"}},
        "edit": {"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"}},
        "glob": {"pattern": {"type": "string"}},
        "search": {"pattern": {"type": "string"}},
        "git": {"args": {"type": "array", "minItems": 1, "maxItems": 1,
                         "description": 'Read-only view. Use ["status"] for short status, ["diff"] for stats. No flags or paths.',
                         "items": {"type": "string", "enum": list(GIT_VIEWS)}}},
        "delegate": {"role": {"type": "string", "enum": ["coder", "tester"]},
                     "brief": {"type": "string"}, "files_hint": {"type": "array", "items": {"type": "string"}}},
        "report": {"summary": {"type": "string"}, "risks": {"type": "array", "items": {"type": "string"}},
                   "tests": {"type": "array", "items": {"type": "string"}}},
    }
    return [{"type": "function", "function": {"name": name, "parameters": {"type": "object", "properties": properties[name], "required": list(properties[name]), "additionalProperties": False}}} for name in names]


def main() -> int:
    parser = argparse.ArgumentParser(prog="jewel-agent")
    parser.add_argument("run", choices=["run"])
    parser.add_argument("--task-file", required=True, type=Path)
    args = parser.parse_args()
    task = json.load(sys.stdin.buffer) if str(args.task_file) == '-' else json.loads(args.task_file.read_text(encoding="utf-8"))
    run_id = str(task.get("run_id", ""))
    tools = WorkspaceTools(Path(str(task.get("workspace", "."))).resolve())
    mapping = tools.as_mapping()
    allowed = [name for name in task.get("allowed_tools", list(mapping)) if name in mapping]
    if task.get("role") in {"reviewer", "explorer", "planner"} or task.get("mode") == "ask":
        allowed = [name for name in allowed if name in {"read", "glob", "search"}]
    policy = ToolPolicy.from_names(allowed, int(task.get("max_tool_calls", 16)))
    token = str(task.get("gateway_token", ""))
    tokens = [token, *task.get('child_tokens', {}).values()]
    prompt = str(task.get("prompt", task.get("task", "")))
    transcript = []

    def emit(event: AgentEvent) -> None:
        line = json.dumps(redact(event.to_dict()), separators=(",", ":"))
        for secret in tokens:
            if secret:
                line = line.replace(secret, "[REDACTED]")
        transcript.append(json.loads(line))
        print(line, flush=True)

    try:
        harness = task.get('harness', 'jewel-native@1')
        codec = Codec(pinned_profile(harness), _schemas(allowed))
        model: Any = MockModel(task["mock_responses"]) if task.get("mock_responses") is not None else HttpModel(
            str(task["model_url"]), str(task.get("model", "")), gateway_token=token, run_id=run_id,
        )
        plan = prompt
        if task.get('mode') == 'group':
            from .group import run_group
            plan = run_group(task, tools.root, model, _schemas, emit)
        else:
            metrics = LoopMetrics()

            def forward(event):
                if event.kind != EventKind.RUN_FINISHED:
                    emit(event)

            try:
                events = run_loop(run_id, model, policy, mapping, prompt, int(task.get("max_steps", 16)),
                                  max_seconds=task.get("max_seconds"), max_tokens=task.get("max_tokens"),
                                  codec=codec, on_event=forward, metrics=metrics)
            finally:
                if metrics.steps:
                    emit(AgentEvent(EventKind.HARNESS_METRICS, run_id, metrics.telemetry('coder', harness)))
            emit(events[-1])
        if task.get("checkpoint_dir"):
            write_checkpoint(task["checkpoint_dir"], {
                "transcript": transcript, "tools": [e for e in transcript if e["kind"].startswith("tool.")],
                "plan": plan, "usage": transcript[-1]["data"]["usage"],
                "manifest": {"run_id": run_id, "role": task.get("role", "coder"), "harness": harness,
                             "planner_harness": task.get('planner_harness'),
                             "tester_harness": task.get('tester_harness')},
            })
    except Exception as error:
        emit(AgentEvent(EventKind.ERROR, run_id, {"error": type(error).__name__}))
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
