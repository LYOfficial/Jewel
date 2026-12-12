# SPDX-License-Identifier: GPL-3.0-or-later
from jewel_agent.checkpoint import checkpoint
from jewel_agent.loop import MockModel, run_loop
from jewel_agent.policy import ToolPolicy
from jewel_agent.prompt import prompt_data
def test_loop_emits_events():
    events = run_loop("r1", MockModel([{"tool": "add", "args": {"a": 2, "b": 3}}, {"text": "ok"}]), ToolPolicy.from_names(["add"]), {"add": lambda a, b: a + b}, "task")
    assert [e.kind.value for e in events] == ["run.started", "tool.requested", "tool.result", "message", "run.finished"]
def test_boundaries():
    assert prompt_data({"task": "x", "api_token": "bad", "repo": "r"}) == {"task": "x", "repo": "r"}
    state = checkpoint({"token": "secret", "nested": {"password": "p", "ok": 1}})
    assert state["token"] == "[REDACTED]" and state["nested"]["password"] == "[REDACTED]"
