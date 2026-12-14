# SPDX-License-Identifier: GPL-3.0-or-later
from jewel_agent.checkpoint import checkpoint, write_checkpoint
from jewel_agent.loop import MockModel, run_loop
from jewel_agent.loop import HttpModel
from jewel_agent.tools import WorkspaceTools
from jewel_agent.policy import ToolPolicy
from jewel_agent.prompt import prompt_data
def test_loop_emits_events():
    events = run_loop("r1", MockModel([{"tool": "add", "args": {"a": 2, "b": 3}}, {"text": "ok"}]), ToolPolicy.from_names(["add"]), {"add": lambda a, b: a + b}, "task")
    assert [e.kind.value for e in events] == ["run.started", "tool.requested", "tool.result", "message", "run.finished"]
def test_boundaries():
    assert prompt_data({"task": "x", "api_token": "bad", "repo": "r"}) == {"task": "x", "repo": "r"}
    state = checkpoint({"token": "secret", "nested": {"password": "p", "ok": 1}})
    assert state["token"] == "[REDACTED]" and state["nested"]["password"] == "[REDACTED]"


def test_workspace_tools_confine_paths(tmp_path):
    tools = WorkspaceTools(tmp_path)
    tools.write("a.txt", "hello world")
    assert tools.read("a.txt") == "hello world"
    assert tools.edit("a.txt", "world", "jewel") == {"path": "a.txt", "replacements": 1}
    try:
        tools.read("../outside")
    except PermissionError:
        pass
    else:
        raise AssertionError("workspace escape was accepted")


def test_http_model_builds_openai_request():
    model = HttpModel("http://mock/", "demo", "token")
    assert model.base_url == "http://mock"


def test_checkpoint_bundle_is_redacted(tmp_path):
    root = write_checkpoint(tmp_path / "checkpoint", {"token": "secret", "transcript": [{"api_key": "x"}]})
    assert "secret" not in (root / "manifest.json").read_text()
    assert "[REDACTED]" in (root / "transcript.ndjson").read_text()
