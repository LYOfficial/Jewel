# SPDX-License-Identifier: GPL-3.0-or-later
from collections.abc import Callable, Mapping
from typing import Any
from .events import AgentEvent, EventKind
from .policy import ToolPolicy
class MockModel:
    def __init__(self, responses: list[Mapping[str, Any]]): self.responses = list(responses)
    def next(self, _messages: list[dict[str, Any]]) -> Mapping[str, Any]: return self.responses.pop(0) if self.responses else {"text": "done", "done": True}
def run_loop(run_id: str, model: MockModel, policy: ToolPolicy, tools: Mapping[str, Callable[..., Any]], prompt: str, max_steps: int = 16) -> list[AgentEvent]:
    events = [AgentEvent(EventKind.RUN_STARTED, run_id, {"prompt": prompt})]; messages = [{"role": "user", "content": prompt}]
    for count in range(max_steps):
        response = model.next(messages)
        if "tool" in response:
            name = str(response["tool"]); policy.check(name, count)
            if name not in tools: raise LookupError(name)
            args = response.get("args", {})
            if not isinstance(args, dict): raise TypeError("tool args must be an object")
            events.append(AgentEvent(EventKind.TOOL_REQUESTED, run_id, {"name": name, "args": args})); result = tools[name](**args)
            events.append(AgentEvent(EventKind.TOOL_RESULT, run_id, {"name": name, "result": result})); messages.append({"role": "tool", "content": str(result)}); continue
        events.append(AgentEvent(EventKind.MESSAGE, run_id, {"text": str(response.get("text", ""))}))
        if response.get("done", True): events.append(AgentEvent(EventKind.RUN_FINISHED, run_id, {"steps": count + 1})); return events
    raise RuntimeError("agent loop step budget exhausted")
