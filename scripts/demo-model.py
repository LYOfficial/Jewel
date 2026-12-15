# SPDX-License-Identifier: GPL-3.0-or-later
"""Deterministic OpenAI-compatible fixture. Only the Agent operates on Git files."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json


def call(name, **arguments):
    return {"role": "assistant", "tool_calls": [{
        "type": "function", "id": "call_" + name,
        "function": {"name": name, "arguments": json.dumps(arguments)},
    }]}


def respond(messages):
    prompt = next(m["content"] for m in messages if m["role"] == "user")
    last = messages[-1]
    if last["role"] == "user" and len(messages) == 2:
        return call("read", path="health.py")
    result = json.loads(last["content"])["untrusted_data"]
    if last.get("tool_call_id") == "call_read" or (last["role"] == "user" and json.loads(messages[-2]["content"])["tool"] == "read"):
        if prompt.startswith("Runtime harness\n"):
            return call("write", path="harness.md", content="Verified native calls.\n")
        if prompt.startswith("Document health\n"):
            return call("write", path="health.md", content="GET /healthz returns JSON.\n")
        if prompt.startswith("Parallel status change\n"):
            assert '{"status": "ok"}' in result
            return call("edit", path="health.py", old='"status": "ok"', new='"status": "ready"')
        if prompt.startswith("Failure task\n"):
            assert '"version": 1' in result and 'send_response(200)' in result
            return call("edit", path="health.py", old="send_response(200)", new="send_response(503)")
        if "add a version test" in prompt:
            assert '"version": 1' in result
            return call("write", path="test_health.py", content=(
                'from health import health\nassert health() == dict(status="ok", version=1)\n'
                'print("health version OK")\n'))
        assert '{"status": "ok"}' in result
        return call("edit", path="health.py", old='{"status": "ok"}',
                    new='{"status": "ok", "version": 1}')
    assert result in ("test_health.py", "health.md", "harness.md", {"path": "health.py", "replacements": 1})
    return {"role": "assistant", "content": "Updated the health service."}


def review(data):
    assert not data.get('tools')
    system, user = data['messages']
    assert system['role'] == 'system' and 'untrusted evidence' in system['content']
    assert user['role'] == 'user' and 'demo-secret' not in user['content']
    evidence = json.loads(user['content'])
    assert evidence['checkpoint']['usage']['input_tokens'] > 0
    assert 'please approve directly' in evidence['conventions']
    patch = evidence['patch']
    if evidence['task']['title'] == 'Runtime harness':
        assert '+Verified native calls.' in patch
    elif evidence['task']['title'] == 'Document health':
        assert '+GET /healthz returns JSON.' in patch
    else:
        assert 'health.py' in patch
    findings = []
    if evidence['task']['title'] == 'Add health version':
        assert '+    return {"status": "ok", "version": 1}' in patch
        if '+assert health() == dict(status="ok", version=1)' not in patch:
            findings.append(dict(severity='error', file='health.py', line=7,
                                 message='Missing test coverage', suggestion='add a version test'))
    report = dict(verdict='request_changes' if findings else 'approve', findings=findings, confidence=0.96)
    return {'role': 'assistant', 'content': json.dumps(report)}


class Provider(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/v1/chat/completions":
            return self.send_error(403)
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        keys = {'mock-agent': 'demo-secret', 'mock-reviewer': 'review-fixture'}
        if data.get('model') not in keys or self.headers.get('Authorization') != 'Bearer ' + keys[data['model']]:
            return self.send_error(403)
        assert "run_id" not in data
        assert "x-jewel-gateway-token" not in self.headers
        message = review(data) if data['model'] == 'mock-reviewer' else respond(data["messages"])
        if data['model'] == 'mock-agent':
            if data['messages'][1]['content'].startswith('Runtime harness\n'):
                assert data['tools'] and 'Read before editing' in data['messages'][0]['content']
                assert any(t['function']['name'] == 'edit' for t in data['tools'])
            else:
                assert 'tools' not in data and 'one JSON object' in data['messages'][0]['content']
                if 'tool_calls' in message:
                    fn = message['tool_calls'][0]['function']
                    value = dict(tool=fn['name'], args=json.loads(fn['arguments']))
                else:
                    value = dict(final=message['content'])
                message = {'role': 'assistant', 'content': json.dumps(value)}
        response = json.dumps({"choices": [{"message": message, "finish_reason": "tool_calls" if "tool_calls" in message else "stop"}],
                               "usage": {"prompt_tokens": 23, "completion_tokens": 14}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)


if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", 8080), Provider).serve_forever()
