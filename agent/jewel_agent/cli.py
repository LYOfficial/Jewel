# SPDX-License-Identifier: GPL-3.0-or-later
"""NDJSON command line entry point for the native Jewel Agent."""
from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any

from .checkpoint import write_checkpoint
from .loop import HttpModel, MockModel, run_loop
from .policy import ToolPolicy
from .tools import WorkspaceTools


def _schemas(names: list[str]) -> list[dict[str, Any]]:
    properties: dict[str, dict[str, Any]] = {
        "read": {"path": {"type": "string"}},
        "write": {"path": {"type": "string"}, "content": {"type": "string"}},
        "edit": {"path": {"type": "string"}, "old": {"type": "string"}, "new": {"type": "string"}},
        "glob": {"pattern": {"type": "string"}},
        "search": {"pattern": {"type": "string"}},
        "git": {"args": {"type": "array", "items": {"type": "string"}}},
    }
    return [{"type": "function", "function": {"name": name, "parameters": {"type": "object", "properties": properties[name]}}} for name in names]


def main() -> int:
    parser = argparse.ArgumentParser(prog="jewel-agent")
    parser.add_argument("run", choices=["run"])
    parser.add_argument("--task-file", required=True, type=Path)
    args = parser.parse_args()
    task = json.loads(args.task_file.read_text(encoding="utf-8"))
    run_id = str(task.get("run_id", ""))
    tools = WorkspaceTools(Path(str(task.get("workspace", "."))).resolve())
    mapping = tools.as_mapping()
    allowed = [name for name in task.get("allowed_tools", list(mapping)) if name in mapping]
    policy = ToolPolicy.from_names(allowed, int(task.get("max_tool_calls", 16)))
    model: Any = MockModel(task["mock_responses"]) if task.get("mock_responses") is not None else HttpModel(str(task["model_url"]), str(task.get("model", "")), gateway_token=str(task.get("gateway_token", "")))
    events = run_loop(run_id, model, policy, mapping, str(task.get("prompt", task.get("task", ""))), int(task.get("max_steps", 16)), max_seconds=task.get("max_seconds"), tool_schemas=_schemas(allowed))
    for event in events:
        print(event.to_json(), flush=True)
    if task.get("checkpoint_dir"):
        write_checkpoint(task["checkpoint_dir"], {"transcript": [event.to_dict() for event in events], "tools": [], "plan": str(task.get("prompt", "")), "usage": {}, "manifest": {"run_id": run_id}})
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
