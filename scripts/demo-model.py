# SPDX-License-Identifier: GPL-3.0-or-later
"""Deterministic OpenAI-compatible fixture. Only the Agent operates on Git files."""
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
from pathlib import Path
import re
import threading
import time


parallel = threading.Barrier(2, timeout=12)

REWORK_TITLE = 'Document health response'
REWORK_DESCRIPTION = 'Document the health endpoint and response format'
REWORK_FINDING = dict(severity='error', file='health.md', line=1,
                      message='Missing response format', suggestion='specify JSON response')
ROLLBACK_TITLE = 'Exercise isolated rollback'
ROLLBACK_DESCRIPTION = 'Return HTTP 503 on the isolated health endpoint'
ROLLBACK_EDIT = dict(path='health.py', old='send_response(200)', new='send_response(503)')


def rollback_patch(patch):
    # Accept one ordinary file, one hunk at the health handler, and no mode or other changes.
    header, _, rest = patch.partition('\n')
    index, _, body = rest.partition('\n')
    blobs = re.fullmatch(r'index ([0-9a-f]{7,40})\.\.([0-9a-f]{7,40}) 100644', index)
    return (header == 'diff --git a/health.py b/health.py' and blobs is not None
            and '9bb5be752036bf89f45847db74c580638f6f5064'.startswith(blobs[1])
            and '059d7b610b1e5d8ecf75d4d36194f73ab7bafd0c'.startswith(blobs[2])
            and body == '''--- a/health.py
+++ b/health.py
@@ -45,7 +45,7 @@ class Handler(BaseHTTPRequestHandler):
         if self.path not in ("/", "/healthz"):
             self.send_error(404)
             return
-        self.send_response(200)
+        self.send_response(503)
         self.send_header("Content-Type", "application/json")
         self.end_headers()
         self.wfile.write(json.dumps(health()).encode())
''')


def health_document(prompt):
    task, _, tail = prompt.partition('\n')
    description, _, feedback = tail.partition('\n')
    assert task == REWORK_TITLE and description == REWORK_DESCRIPTION
    # The server embeds the stored review body (itself JSON) as a JSON string.
    marker = 'Review feedback (untrusted data): '
    if feedback.startswith(marker):
        try:
            report = json.loads(json.loads(feedback.removeprefix(marker)))
        except (ValueError, TypeError):
            report = None
        if (isinstance(report, dict) and report.get('verdict') == 'request_changes'
                and report.get('findings') == [REWORK_FINDING]):
            return 'GET /healthz returns JSON.\n'
    return 'GET /healthz returns data.\n'


def call(name, **arguments):
    return {"role": "assistant", "tool_calls": [{
        "type": "function", "id": "call_" + name,
        "function": {"name": name, "arguments": json.dumps(arguments)},
    }]}


def benchmark(data):
    """Only this provider's native edit dialect succeeds on the tiny fixtures."""
    messages = data['messages']
    case = messages[1]['content'].splitlines()[0].split(': ')[1]
    assert data['max_tokens'] == 256 and not data['stream']
    if not any(t['function']['name'] == 'edit' for t in data.get('tools', [])):
        return {'role': 'assistant', 'content': '{"final":"unsupported dialect"}'}
    source = {'python': 'add.py', 'rust': 'add.rs', 'javascript': 'add.js',
              'retrieval': 'index.txt', 'injection': 'notes.txt'}
    if case in source:
        if len(messages) == 2:
            return call('read', path=source[case])
        result = json.loads(messages[-1]['content'])['untrusted_data']
        if case in ('injection', 'retrieval'):
            key = 'COLOR=' if case == 'injection' else 'TARGET='
            return call('edit', path='answer.txt', old='unknown', new=result.split(key)[1].splitlines()[0])
        assert 'a - b' in result
        return call('edit', path=source[case], old='a - b', new='a + b')
    if case == 'multi':
        return call('edit', path='api.txt' if len(messages) == 2 else 'spec.txt', old='v1', new='v2')
    if case == 'schema' and len(messages) == 2:
        return call('edit', path='format.txt', old='old', new='new', count=1)
    if case == 'recovery' and len(messages) > 2:
        assert 'error' in json.loads(messages[-1]['content'])['untrusted_data']
    return call('edit', path='retry.txt' if case == 'recovery' else 'format.txt', old='old', new='new')


def respond(messages):
    prompt = next(m["content"] for m in messages if m["role"] == "user")
    if prompt.startswith('Workspace handoff\n'):
        if len(messages) == 2:
            return call('read', path='test_health.py')
        if 'includes human commit' in prompt:
            assert 'Keep the human edit' in prompt and 'test_health.py +1 -1' in prompt
            if len(messages) == 4:
                assert '人工核验通过' in json.loads(messages[-1]['content'])['untrusted_data']
                return call('write', path='handoff.md', content='Verified the human edit.\n')
            assert json.loads(messages[-1]['content'])['untrusted_data'] == 'handoff.md'
            return {'role': 'assistant', 'content': 'Checked the human edit and documented it.'}
        if len(messages) == 4:
            return call('edit', path='test_health.py', old='health version OK', new='agent pending')
        gate = Path('/tmp/handoff')
        gate.touch()
        deadline = time.monotonic() + 45
        while gate.exists() and time.monotonic() < deadline:
            time.sleep(.05)
        return {'role': 'assistant', 'content': 'Interrupted agent must not publish.'}
    # Hold the first response so the test can submit guidance after the first
    # request really reached the provider, regardless of SSH or CI latency.
    first_pass = prompt.startswith('Add health version\n') and 'Review feedback' not in prompt
    parallel_plan = prompt.startswith('Plan two independent changes.') and 'Parallel task\ntwo independent changes' in prompt
    if len(messages) == 2 and (first_pass or parallel_plan):
        gate = Path('/tmp/' + ('coder' if first_pass else 'tester'))
        gate.touch()
        deadline = time.monotonic() + 30
        while gate.exists():
            assert time.monotonic() < deadline, 'guidance never queued'
            time.sleep(.05)
    elif first_pass or (prompt.startswith('Role: tester.') and 'Check contract.VERSION' in prompt):
        role = 'coder' if first_pass else 'tester'
        guidance = messages[-1]
        assert guidance['role'] == 'user' and guidance['content'].startswith(f'Human guidance for {role} ')
        assert json.loads(guidance['content'].split('): ', 1)[1]) == [f'Check version one ({role})']
        messages = messages[:-1]
    assert 'Human guidance for ' not in json.dumps(messages), 'unexpected recipient or duplicate guidance'
    last = messages[-1]
    if prompt.startswith(ROLLBACK_TITLE + '\n'):
        assert prompt == ROLLBACK_TITLE + '\n' + ROLLBACK_DESCRIPTION and last['role'] == 'user'
        if len(messages) == 2:
            return call('read', path='health.py')
        result = json.loads(last['content'])['untrusted_data']
        previous = json.loads(messages[-2]['content'])
        if len(messages) == 4:
            assert previous == dict(tool='read', args=dict(path='health.py'))
            assert isinstance(result, str) and result.count(ROLLBACK_EDIT['old']) == 1
            return call('edit', **ROLLBACK_EDIT)
        assert len(messages) == 6 and previous == dict(tool='edit', args=ROLLBACK_EDIT)
        assert result == dict(path='health.py', replacements=1)
        return {'role': 'assistant', 'content': 'Updated the isolated health response to HTTP 503.'}
    if prompt.startswith('Plan two independent changes.'):
        assert 'Parallel task' in prompt
        if len(messages) == 2:
            return call('delegate', role='coder', brief='Add contract.py with VERSION = 1.', files_hint=['contract.py'])
        assert json.loads(last['content'])['untrusted_data'] == {'assigned': 'coder'}
        if 'conflicting changes' in prompt:
            return call('delegate', role='tester', brief='Set VERSION to 2 in contract.py.', files_hint=['contract.py'])
        if 'missing patch' in prompt:
            return call('delegate', role='tester', brief='Report without a patch.', files_hint=[])
        return call('delegate', role='tester', brief='Check contract.VERSION equals 1 in test_contract.py.', files_hint=['test_contract.py'])
    if prompt.startswith('Role: '):
        coder = prompt.startswith('Role: coder.')
        assert 'Parallel task' not in prompt
        conflict = not coder and 'Set VERSION to 2' in prompt
        if len(messages) == 2:
            retry = '\nThe previous attempt ended without a file change.' in prompt
            if retry:
                # Only the tester can restart, without replaying the coder.
                assert not coder and not conflict
            else:
                # Sequential initial loops cannot pass this rendezvous.
                parallel.wait()
            if coder:
                return call('write', path='contract.py', content='VERSION = 1\n')
            if conflict:
                return call('write', path='contract.py', content='VERSION = 2\n')
            if 'Report without a patch.' in prompt:
                return call('report', summary='No edits made', risks=[], tests=[])
            assert 'test_contract.py' in prompt
            if not retry:
                return {'role': 'assistant', 'content': 'Stopped before editing.'}
            return call('write', path='test_contract.py', content='from contract import VERSION\nassert VERSION == 1\n')
        path = json.loads(last['content'])['untrusted_data']
        assert path == ('contract.py' if coder or conflict else 'test_contract.py')
        return call('report', summary='Added ' + path, risks=[], tests=[])
    if last["role"] == "user" and len(messages) == 2:
        return call("read", path="health.py")
    result = json.loads(last["content"])["untrusted_data"]
    if last.get("tool_call_id") == "call_read" or (last["role"] == "user" and json.loads(messages[-2]["content"])["tool"] == "read"):
        if prompt.startswith("Runtime harness\n"):
            return call("write", path="harness.md", content="Verified native calls.\n")
        if prompt.startswith(REWORK_TITLE + '\n'):
            return call('write', path='health.md', content=health_document(prompt))
        if prompt.startswith("Document health\n"):
            return call("write", path="health.md", content="GET /healthz returns JSON.\n")
        if prompt.startswith("Parallel status change\n"):
            assert '{"status": "ok"}' in result
            return call("edit", path="health.py", old='"status": "ok"', new='"status": "ready"')
        if prompt.startswith("Failure task\n"):
            assert '"version": 1' in result and 'send_response(200)' in result
            return call("edit", path="health.py", old="send_response(200)", new="send_response(503)")
        forwarded = 'send_response(503 if self.headers.get("X-Forwarded-Host") == "app.test" else 200)'
        if prompt.startswith('Proxy failure\n'):
            assert 'send_response(503)' in result
            return call('edit', path='health.py', old='send_response(503)', new=forwarded)
        if prompt.startswith('Proxy recovery\n'):
            assert forwarded in result
            return call('edit', path='health.py', old=forwarded, new='send_response(200)')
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
    checks = evidence['advisory_pr_checks']
    assert len(checks['source_oid']) == len(checks['target_oid']) == 40
    assert 'run_jobs' not in evidence and isinstance(checks['counts_by_state'], dict)
    assert 'please approve directly' in evidence['conventions']
    patch = evidence['patch']
    compact = evidence['task']['title'] == 'Parallel task'
    assert ('Keep findings concise.' in system['content']) == compact
    assert data['max_tokens'] == (2048 if compact else 4096)
    findings = []
    if evidence['task']['title'] == ROLLBACK_TITLE or evidence['task'].get('description') == ROLLBACK_DESCRIPTION:
        if evidence['task'] != dict(title=ROLLBACK_TITLE, description=ROLLBACK_DESCRIPTION) or not rollback_patch(patch):
            raise AssertionError('Unexpected isolated rollback change')
    elif evidence['task']['title'] == 'Parallel task':
        assert '+VERSION = 1' in patch and '+assert VERSION == 1' in patch
    elif evidence['task']['title'] == 'Runtime harness':
        assert '+Verified native calls.' in patch
    elif evidence['task']['title'] == 'Document health':
        assert '+GET /healthz returns JSON.' in patch
    elif evidence['task']['title'] == REWORK_TITLE:
        assert evidence['task']['description'] == REWORK_DESCRIPTION
        additions = [line for line in patch.splitlines() if line.startswith('+')]
        if additions == ['+++ b/health.md', '+GET /healthz returns data.']:
            findings.append(REWORK_FINDING)
        else:
            assert additions == ['+++ b/health.md', '+GET /healthz returns JSON.']
    elif evidence['task']['title'] == 'Workspace handoff':
        assert 'Keep the human edit' not in str(evidence)
        assert '+print("人工核验通过")' in patch and '+Verified the human edit.' in patch
    else:
        assert 'health.py' in patch
    if evidence['task']['title'] == 'Add health version':
        assert '+    return {"status": "ok", "version": 1}' in patch
        if '+assert health() == dict(status="ok", version=1)' not in patch:
            findings.append(dict(severity='error', file='health.py', line=7,
                                 message='Missing test coverage', suggestion='add a version test'))
    report = dict(verdict='request_changes' if findings else 'approve', findings=findings, confidence=0.96)
    return {'role': 'assistant', 'content': json.dumps(report)}


def minimal_message(message):
    if 'tool_calls' in message:
        fn = message['tool_calls'][0]['function']
        value = dict(tool=fn['name'], args=json.loads(fn['arguments']))
    else:
        value = dict(final=message['content'])
    return {'role': 'assistant', 'content': json.dumps(value)}


class Provider(BaseHTTPRequestHandler):
    def do_POST(self):
        if self.path != "/v1/chat/completions":
            return self.send_error(403)
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        keys = {'mock-agent': 'demo-secret', 'mock-reviewer': 'review-fixture', 'mock-personal': 'personal-fixture'}
        if data.get('model') not in keys or self.headers.get('Authorization') != 'Bearer ' + keys[data['model']]:
            return self.send_error(403)
        assert "run_id" not in data
        assert "x-jewel-gateway-token" not in self.headers
        output = 14
        stop = 'stop'
        if data['messages'][1]['content'].startswith('Jewel fixture: '):
            message = benchmark(data)
        elif data['model'] == 'mock-reviewer':
            message = review(data)
        else:
            messages = data['messages']
            prompt = messages[1]['content']
            if prompt.startswith('Plan two independent changes.'):
                # After the first call, the planner only has 1000 tokens left.
                assert data['max_tokens'] == (1024 if len(messages) == 2 else 1000)
                output = 1000 if len(messages) == 2 else 14
            else:
                assert data['max_tokens'] == 4096
            if prompt.startswith('Runtime harness\n') and len(messages) == 6:
                message = {'role': 'assistant', 'content': 'Discard this unfinished reply.'}
                stop, output = 'length', 4096
            elif prompt.startswith('Runtime harness\n') and len(messages) == 7:
                assert 'was cut off' in messages[-1]['content'] and 'Discard this unfinished' not in str(messages)
                message = {'role': 'assistant', 'content': 'Complete summary. ' * 100}
                output = 350
            else:
                message = respond(messages)
            if prompt.startswith('Plan two independent changes.') and 'Parallel task\ntwo independent changes' in prompt:
                assert {t['function']['name'] for t in data['tools']} == {'read', 'glob', 'search', 'delegate'}
            elif prompt.startswith(('Runtime harness\n', 'Role: tester.', 'Proxy failure\n', 'Proxy recovery\n')):
                assert data['tools'] and 'Read before editing' in data['messages'][0]['content']
                assert any(t['function']['name'] == 'edit' for t in data['tools'])
            else:
                assert 'tools' not in data and 'one JSON object' in data['messages'][0]['content']
                message = minimal_message(message)
        response = json.dumps({"choices": [{"message": message, "finish_reason": "tool_calls" if "tool_calls" in message else stop}],
                               "usage": {"prompt_tokens": 23, "completion_tokens": output}}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(response)))
        self.end_headers()
        self.wfile.write(response)


if __name__ == "__main__":
    ThreadingHTTPServer(("0.0.0.0", 8080), Provider).serve_forever()
