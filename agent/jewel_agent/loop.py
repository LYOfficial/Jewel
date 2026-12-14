# SPDX-License-Identifier: GPL-3.0-or-later
"""Small, protocol-neutral Agent loop.

The mock model remains useful for deterministic tests, while ``HttpModel``
speaks to a Jewel gateway or any OpenAI-compatible endpoint without adding a
third-party Python dependency.
"""
from collections.abc import Callable, Mapping
import json
import time
from typing import Any
from urllib import request as urlrequest
from .events import AgentEvent, EventKind
from .policy import ToolPolicy
class MockModel:
    def __init__(self, responses: list[Mapping[str, Any]]): self.responses = list(responses)
    def next(self, _messages: list[dict[str, Any]], _tools: list[dict[str, Any]] | None = None) -> Mapping[str, Any]: return self.responses.pop(0) if self.responses else {"text": "done", "done": True}


class HttpModel:
    """Synchronous OpenAI-compatible model client for the worker process."""

    def __init__(self, base_url: str, model: str, api_key: str = "", timeout: float = 120.0, gateway_token: str = "") -> None:
        self.base_url = base_url.rstrip("/")
        self.model = model
        self.api_key = api_key
        self.timeout = timeout
        self.gateway_token = gateway_token

    def next(self, messages: list[dict[str, Any]], tools: list[dict[str, Any]] | None = None) -> Mapping[str, Any]:
        body: dict[str, Any] = {"model": self.model, "messages": messages, "stream": False}
        if self.gateway_token:
            body["gateway_token"] = self.gateway_token
        if tools:
            body["tools"] = tools
        payload = json.dumps(body).encode()
        headers = {"content-type": "application/json"}
        if self.api_key:
            headers["authorization"] = f"Bearer {self.api_key}"
        if self.gateway_token:
            headers["x-jewel-gateway-token"] = self.gateway_token
        endpoint = self.base_url if self.base_url.endswith("/chat") else f"{self.base_url}/v1/chat/completions"
        request = urlrequest.Request(
            endpoint, payload, headers, method="POST"
        )
        with urlrequest.urlopen(request, timeout=self.timeout) as response:
            value = json.load(response)
        choice = value.get("choices", [{}])[0].get("message", {})
        calls = choice.get("tool_calls") or []
        if calls:
            call = calls[0]
            function = call.get("function", {})
            arguments = function.get("arguments", {})
            if isinstance(arguments, str):
                arguments = json.loads(arguments)
            return {"tool": function.get("name", ""), "args": arguments, "call_id": call.get("id")}
        content = choice.get("content", "")
        return {"text": content or "", "done": True, "usage": value.get("usage", {})}


def run_loop(
    run_id: str,
    model: Any,
    policy: ToolPolicy,
    tools: Mapping[str, Callable[..., Any]],
    prompt: str,
    max_steps: int = 16,
    cancelled: Callable[[], bool] | None = None,
    max_seconds: float | None = None,
    tool_schemas: list[dict[str, Any]] | None = None,
) -> list[AgentEvent]:
    events = [AgentEvent(EventKind.RUN_STARTED, run_id, {"prompt": prompt})]; messages = [{"role": "user", "content": prompt}]
    started = time.monotonic()
    for count in range(max_steps):
        if cancelled is not None and cancelled():
            events.append(AgentEvent(EventKind.ERROR, run_id, {"error": "cancelled"}))
            return events
        if max_seconds is not None and time.monotonic() - started >= max_seconds:
            raise RuntimeError("agent wall-clock budget exhausted")
        response = model.next(messages, tool_schemas)
        if "tool" in response:
            name = str(response["tool"]); policy.check(name, count)
            if name not in tools: raise LookupError(name)
            args = response.get("args", {})
            if not isinstance(args, dict): raise TypeError("tool args must be an object")
            call_id = response.get("call_id")
            events.append(AgentEvent(EventKind.TOOL_REQUESTED, run_id, {"name": name, "args": args, "call_id": call_id})); result = tools[name](**args)
            events.append(AgentEvent(EventKind.TOOL_RESULT, run_id, {"name": name, "result": result, "call_id": call_id}));
            if call_id:
                messages.append({"role": "assistant", "tool_calls": [{"id": call_id, "type": "function", "function": {"name": name, "arguments": json.dumps(args)}}]})
            messages.append({"role": "tool", "tool_call_id": call_id, "content": json.dumps(result, default=str)}); continue
        events.append(AgentEvent(EventKind.MESSAGE, run_id, {"text": str(response.get("text", ""))}))
        if response.get("done", True): events.append(AgentEvent(EventKind.RUN_FINISHED, run_id, {"steps": count + 1})); return events
    raise RuntimeError("agent loop step budget exhausted")
