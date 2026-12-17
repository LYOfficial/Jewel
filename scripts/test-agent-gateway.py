# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline integration: built Rust server + node RPC + native Python Agent + HTTP fixture."""
import base64
from contextlib import closing
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.error import HTTPError, URLError
from urllib.parse import unquote
from urllib.request import Request, urlopen
import zlib


ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get("CARGO_TARGET_DIR", ROOT / "target")) / "debug"
SUFFIX = ".exe" if os.name == "nt" else ""
KEY = secrets.token_hex(24)
API = secrets.token_hex(24)
started = threading.Event()
release = threading.Event()


def image_answer(image, anthropic):
    if anthropic:
        assert image['type'] == 'image' and image['source']['media_type'] == 'image/png'
        encoded = image['source']['data']
    else:
        assert image['type'] == 'image_url'
        prefix, encoded = image['image_url']['url'].split(',')
        assert prefix == 'data:image/png;base64'
    png = base64.b64decode(encoded, validate=True)
    assert png.startswith(b'\x89PNG\r\n\x1a\n') and png[16:26] == bytes.fromhex('00000180000000800802')
    offset = 8
    raw = bytearray()
    while offset < len(png):
        size = int.from_bytes(png[offset:offset+4], 'big')
        if png[offset+4:offset+8] == b'IDAT':
            raw.extend(png[offset+8:offset+8+size])
        offset += size + 12
    # Decode the first RGB scanline independently of the Rust encoder.
    pixels = zlib.decompress(raw)
    mode, row = pixels[0], bytearray(pixels[1:1153])
    assert mode in range(5)
    for i in range(3, len(row)):
        left = row[i-3]
        row[i] = (row[i] + (0, left, 0, left//2, left)[mode]) % 256
    names = {'ff0000': 'red', '00b400': 'green', '0000ff': 'blue', 'ffff00': 'yellow', '000000': 'black', 'ffffff': 'white'}
    bands = [names[row[i:i+3].hex()] for i in range(96, len(row), 192)]
    assert len(set(bands)) == 6
    return ' '.join(bands)


class Provider(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        self.server.calls += 1
        assert self.path.startswith('/prefix/v1/models/org%2Fprobe-') and self.path.count('/') == 4
        assert '%3F' in self.path and '%23' in self.path and not self.headers.get('Content-Length')
        model = unquote(self.path.rsplit('/', 1)[1])
        reply = dict(id=model, secret=KEY, usage=dict(input_tokens=30, output_tokens=8))
        if 'probe-0-' in model:
            assert self.headers['Authorization'] == 'Bearer ' + KEY and not self.headers.get('x-api-key')
            reply['context_length'] = 131072
        else:
            assert self.headers['x-api-key'] == KEY and self.headers['anthropic-version']
            assert not self.headers.get('Authorization')
            reply['max_input_tokens'] = 200000
        if model.endswith('-mismatch'):
            reply['id'] = 'different'
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(json.dumps(reply).encode())

    def challenge(self, data, anthropic):
        assert data['max_tokens'] == 256 and len(data['messages']) == 1
        assert (self.headers['x-api-key'] == KEY if anthropic else self.headers['Authorization'] == 'Bearer ' + KEY)
        prompt = data['messages'][0]['content']
        self.send_response(200)
        if data['stream']:
            assert not data.get('tools') and prompt == 'Reply with only the word ready.'
            self.send_header('Content-Type', 'text/event-stream; charset=utf-8')
            self.end_headers()
            if anthropic:
                events = [dict(type='message_start', message=dict(usage=dict(input_tokens=30))),
                          dict(type='content_block_start', index=0, content_block=dict(type='text', text='')),
                          *(dict(type='content_block_delta', index=0, delta=dict(type='text_delta', text=s)) for s in ('re', 'ady')),
                          dict(type='content_block_stop', index=0),
                          dict(type='message_delta', delta=dict(stop_reason='end_turn'), usage=dict(output_tokens=8)),
                          dict(type='message_stop')]
            else:
                assert data['stream_options']['include_usage']
                events = [dict(choices=[dict(index=0, delta=dict(content=s), finish_reason=reason)])
                          for s, reason in [('rea', None), ('dy', 'stop')]]
                events.append(dict(choices=[], usage=dict(prompt_tokens=30, completion_tokens=8)))
            payload = b': ping\r\n\r\n'
            for e in events:
                if anthropic:
                    payload += b'event: ' + e['type'].encode() + b'\r\n'
                payload += b'data: ' + json.dumps(dict(e, secret=KEY)).encode() + b'\r\n\r\n'
            if not anthropic:
                payload += b'data: [DONE]\r\n\r\n'
            if data['model'].endswith('-incomplete'):
                payload = payload[:-2]
            for i in range(0, len(payload), 13):
                self.wfile.write(payload[i:i+13])
            return
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        if isinstance(prompt, list):
            assert len(prompt) == 2 and not data.get('tools') and prompt[1]['type'] == 'text'
            answer = image_answer(prompt[0], anthropic)
            if data['model'].endswith('-wrong'):
                answer = ' '.join(reversed(answer.split()))
            reply = (dict(content=[dict(type='text', text=answer)], stop_reason='end_turn') if anthropic else
                     dict(choices=[dict(message=dict(content=answer), finish_reason='stop')]))
        elif '17 times 23' in prompt:
            assert not data.get('tools')
            value = ' ' if data['model'].endswith('-blank') else KEY
            reply = (dict(content=[dict(type='thinking', thinking=value, signature=KEY), dict(type='text', text='391')],
                          stop_reason='end_turn') if anthropic else
                     dict(choices=[dict(message=dict(content='391', reasoning_content=value), finish_reason='stop')]))
        else:
            assert 'parallel' in prompt and len(data['tools']) == 1
            calls = [('one', 'right'), ('one' if data['model'].endswith('-duplicate') else 'two', 'left')]
            if anthropic:
                reply = dict(stop_reason='tool_use', content=[dict(type='tool_use', id=i, name='jewel_ping',
                             input=dict(value=v)) for i, v in calls])
            else:
                items = [dict(id=i, type='function', function=dict(name='jewel_ping', arguments=json.dumps(dict(value=v))))
                         for i, v in calls]
                reply = dict(choices=[dict(message=dict(tool_calls=items), finish_reason='tool_calls')])
        self.wfile.write(json.dumps(dict(**reply, secret=KEY, usage=dict(input_tokens=30, output_tokens=8))).encode())

    def do_POST(self):
        data = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        self.server.calls += 1
        assert "run_id" not in data and "gateway_token" not in data
        assert "x-jewel-gateway-token" not in self.headers
        anthropic = self.path == "/v1/messages"
        if self.server.failures:
            status, delay = self.server.failures.pop(0)
            self.server.rejected.set()
            if not status:
                self.close_connection = True
                return
            self.send_response(status)
            if delay is not None:
                self.send_header('Retry-After', delay)
            self.end_headers()
            return
        if data['model'].startswith('probe-'):
            self.challenge(data, anthropic)
            return
        if data['stream']:
            mode = data['messages'][-1]['content']
            if mode == 'reject':
                self.send_error(400)
                return
            self.send_response(200)
            self.send_header('Content-Type', 'text/event-stream')
            self.end_headers()
            if anthropic:
                events = [dict(type='message_start', message=dict(usage=dict(input_tokens=12, output_tokens=1))),
                          dict(type='message_delta', usage=dict(output_tokens=7))]
            else:
                assert data['stream_options']['include_usage']
                events = [dict(choices=[]), dict(usage=dict(prompt_tokens=12, completion_tokens=7))]
            for event in events if mode == 'complete' else events[:1]:
                self.wfile.write(b'data: ' + json.dumps(event).encode() + b'\r\n\r\n')
            return
        if not data.get('tools'):
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.end_headers()
            self.wfile.write(b'{invalid' if data['messages'][-1]['content'] == 'broken' else
                             b'{"usage":{"input_tokens":-1,"output_tokens":0}}')
            return
        tool = data["tools"][0]
        if tool.get('function', tool)['name'] == 'read':
            self.long_history(data, anthropic)
            return
        if tool.get("function", tool)["name"] == "jewel_ping":
            assert data["max_tokens"] == 256 and not data["stream"]
            assert len(data["messages"]) == 1 and data["messages"][0]["role"] == "user"
            if anthropic:
                assert self.headers["x-api-key"] == KEY and self.headers["anthropic-version"]
                reply = dict(stop_reason='tool_use', content=[dict(type="tool_use", id="a", name="jewel_ping", input={"value":"ready"})])
            else:
                assert self.headers["Authorization"] == f"Bearer {KEY}"
                fn = dict(name="jewel_ping", arguments=json.dumps(dict(value="ready")))
                reply = dict(choices=[dict(finish_reason='tool_calls', message=dict(tool_calls=[dict(id="b", type='function', function=fn)]))])
            self.send_response(200)
            self.end_headers()
            self.wfile.write(json.dumps(dict(**reply, secret=KEY, usage=dict(input_tokens=30,output_tokens=8))).encode())
            return
        if anthropic:
            assert self.headers["x-api-key"] == KEY and self.headers["anthropic-version"]
            assert data["tools"][0]["input_schema"]["required"] == ["path", "content"]
            assert data["system"] and data["tools"][0]["name"] == "write"
        else:
            assert self.path == "/v1/chat/completions" and self.headers["Authorization"] == f"Bearer {KEY}"
            assert data["tools"][0]["function"]["name"] == "write"
        assert data['max_tokens'] == 256, 'public Gateway default changed'
        messages = data["messages"]
        args = {"path": "version.txt", "content": data["model"]}
        if messages[-1]["role"] == "user" and isinstance(messages[-1]["content"], str):
            started.set()
            assert release.wait(15)
            block = {"type": "tool_use", "id": "write1", "name": "write", "input": args}
            message = {"tool_calls": [{"id": "write1", "type": "function", "function": {"name": "write", "arguments": json.dumps(args)}}]}
        else:
            if anthropic:
                assert messages[-1]["content"][0]["tool_use_id"] == "write1"
                assert messages[-2]["content"][0]["input"] == args
            else:
                assert messages[-1]["tool_call_id"] == messages[-2]["tool_calls"][0]["id"] == "write1"
            block = {"type": "text", "text": "done"}
            message = {"content": "done"}
        response = ({"content": [block], "usage": {"input_tokens": 11, "output_tokens": 7}} if anthropic else
                    {"choices": [{"message": message}], "usage": {"prompt_tokens": 11, "completion_tokens": 7}})
        try:
            self.send_response(200)
            self.send_header("Content-Type", "application/json")
            self.end_headers()
            self.wfile.write(json.dumps(response).encode())
        except ConnectionError:
            pass

    def long_history(self, data, anthropic):
        messages = data['messages'] if anthropic else data['messages'][1:]
        assert messages[0] == dict(role='user', content='Read five files')
        tail = messages[1:]
        if tail and tail[0]['role'] == 'user':
            summary = json.loads(tail.pop(0)['content'])['untrusted_data']['history_summary']
            assert summary == dict(omitted_turns=1, recent_actions=[dict(tool='read', path='0', ok=True)])
            assert 'untrusted note' not in json.dumps(data)
            index = 1
        else:
            index = 0
        for call, result in zip(tail[::2], tail[1::2], strict=True):
            if anthropic:
                block, = result['content']
                assert block['type'] == 'tool_result'
                assert block['tool_use_id'] == call['content'][0]['id'] == f'read{index}'
            else:
                block = result
                assert result['tool_call_id'] == call['tool_calls'][0]['id'] == f'read{index}'
            assert json.loads(block['content'])['untrusted_data'] == fixture_text(index)
            index += 1
        if index < 5:
            args = dict(path=str(index))
            block = dict(type='tool_use', id=f'read{index}', name='read', input=args)
            fn = dict(name='read', arguments=json.dumps(args))
            message = dict(tool_calls=[dict(id=f'read{index}', type='function', function=fn)])
        else:
            assert index == 5 and len(tail) == 8
            block = dict(type='text', text='all five files read')
            message = dict(content='all five files read')
        reply = dict(content=[block]) if anthropic else dict(choices=[dict(message=message)])
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.end_headers()
        self.wfile.write(json.dumps(dict(**reply, usage=dict(input_tokens=21, output_tokens=6))).encode())


def fixture_text(index):
    return ('untrusted note' if not index else '') + str(index) * 15400


def check_compaction(api, base, directory, path, run_id):
    policy = api(path+'/tokens', dict(run_id=run_id))
    workspace = directory / f'context-{run_id}'
    workspace.mkdir()
    for n in range(5):
        (workspace / str(n)).write_text(fixture_text(n))
    bundle = directory / f'context-bundle-{run_id}'
    task = dict(run_id=run_id, workspace=str(workspace), checkpoint_dir=str(bundle), allowed_tools=['read'],
                prompt='Read five files', model_url=base + '/api/v1/' + path + '/chat', gateway_token=policy['token'])
    output = subprocess.run([sys.executable, '-P', '-m', 'jewel_agent.cli', 'run', '--task-file', '-'],
                            input=json.dumps(task), cwd=workspace, env=dict(os.environ, PYTHONPATH=str(ROOT/'agent')),
                            capture_output=True, text=True, timeout=20, check=True)
    assert KEY not in output.stdout and policy['token'] not in output.stdout and not output.stderr
    transcript = (bundle / 'transcript.ndjson').read_text()
    assert 'history_summary' not in transcript and 'untrusted note' in transcript
    events = list(map(json.loads, transcript.splitlines()))
    assert [e['data']['result'] for e in events if e['kind'] == 'tool.result'] == [fixture_text(n) for n in range(5)]
    assert events[-1]['data'] == dict(steps=6, usage=dict(input_tokens=126, output_tokens=36))
    api(f"{path}/tokens/{policy['token_id']}/revoke", method='POST')


def assert_replay(base, path, expected):
    def read(cursor=None, after=None):
        headers = {"Authorization": f"Bearer {API}", "Accept": "text/event-stream"}
        if cursor is not None:
            headers["Last-Event-ID"] = str(cursor)
        url = base + "/api/v1/" + path + "/stream"
        if after is not None:
            url += f"?after={after}"
        start = (cursor if cursor is not None else after if after is not None else -1) + 1
        with urlopen(Request(url, headers=headers), timeout=4) as response:
            assert response.headers.get_content_type() == "text/event-stream"
            assert response.headers['X-Accel-Buffering'] == 'no'
            assert {'private', 'no-store', 'no-transform'} <= set(response.headers['Cache-Control'].split(', '))
            for item in expected[start:]:
                fields = {}
                while True:
                    line = response.readline()
                    assert line, "SSE disconnected before replay completed"
                    if not line.strip():
                        break
                    field, _, value = line.decode().partition(":")
                    fields[field] = value.strip()
                assert fields["id"] == str(item["sequence"]) and json.loads(fields["data"]) == item, fields
    assert len(expected) > 16 and expected[0]["sequence"] == 0
    read()
    read(after=14)
    read(cursor=15, after=0)
    try:
        read(cursor=-1)
    except HTTPError as error:
        assert error.code == 400
    else:
        raise AssertionError("negative SSE cursor accepted")


def exercise(directory, provider, node, base):
    def api(path, body=None, *, token=API, method=None):
        req = Request(base + "/api/v1/" + path, None if body is None else json.dumps(body).encode(),
                      {"Authorization": f"Bearer {token}", "Content-Type": "application/json"}, method=method)
        with urlopen(req, timeout=10) as result:
            return None if result.status == 204 else json.load(result)

    def expect_error(status, *args, **kwargs):
        try:
            api(*args, **kwargs)
        except HTTPError as error:
            with error:
                assert error.code == status, error.code
        else:
            raise AssertionError(f"expected HTTP {status} from {args[0]}")

    def rpc(method, unsupported=False, **params):
        node.stdin.write(json.dumps(dict(id=1, method=method, params=params)) + "\n")
        node.stdin.flush()
        result = json.loads(node.stdout.readline())
        if unsupported:
            assert result['error']['code'] == -32601
            return
        assert "error" not in result, result.get("error")
        return result["result"]

    def check_metrics(runs, jobs, calls=0):
        with urlopen(base + "/metrics", timeout=5) as response:
            assert response.headers.get_content_type() == "text/plain"
            text = response.read().decode()
            assert not any(v in text for v in (API, KEY, 'acme', 'demo', '127.0.0.1'))
            values = dict(line.split() for line in text.splitlines() if not line.startswith('#'))
        assert values["jewel_up"] == "1" and values["jewel_deployments_total"] == "0", values
        assert values['jewel_releases_interrupted'] == '0'
        assert (int(values["jewel_runs_total"]), int(values["jewel_jobs_total"])) == (runs, jobs), values
        assert int(values['jewel_jobs_queued']) == jobs and int(values['jewel_jobs_running']) == 0
        assert int(values['jewel_runs_queued']) == int(runs > 0), values
        assert values['jewel_deployment_success_ratio'] == values['jewel_server_ready_ratio'] == 'NaN'
        for name in ('disk_unknown', 'disk_low', 'disk_critical', 'workspace_cleanup_errors',
                     'artifact_quota_unknown', 'artifact_quota_low', 'artifact_quota_full'):
            assert values['jewel_servers_' + name] == '0', values
        assert int(values['jewel_gateway_requests_total']) == calls
        assert int(values['jewel_gateway_retries_total']) == 0
        assert int(values['jewel_gateway_input_tokens']) == 11 * calls
        assert int(values['jewel_gateway_output_tokens']) == 7 * calls
        prefix = 'jewel_gateway_response_headers_seconds'
        buckets = [int(v) for k,v in values.items() if k.startswith(prefix + '_bucket')]
        assert buckets == sorted(buckets) and buckets[-1] == int(values[prefix + '_count']) == calls
        assert int(values[prefix + '_bucket{le="+Inf"}']) == calls
        assert (float(values[prefix + '_sum']) > 0) == bool(calls)

    check_metrics(0, 0)
    api("repositories", {"owner": "acme", "name": "demo"})
    task = api("tasks", dict(owner="acme", repository="demo", title="version"))
    run = api(f"tasks/{task['id']}/runs", {})["id"]
    for _ in range(9):
        for state in ("Paused", "Queued"):
            api(f"runs/{run}/transition", dict(state=state, message="event\n续传"))
    events = f"runs/{run}/events"
    assert_replay(base, events, api(events)["items"])
    job = api(f"runs/{run}/jobs", {"workflow": "jobs:\n  build:\n    steps:\n      - run: echo hello\n"})["items"][0]
    jobs = f'runs/{run}/jobs'
    conflict = '''jobs:
  prepare:
    strategy:
      matrix:
        variant: [alpha, beta]
    steps: [{run: echo preparing}]
  build:
    needs: prepare
    steps: [{run: echo should-not-start}]
'''
    expect_error(409, jobs, dict(workflow=conflict))
    expect_error(400, jobs, dict(workflow='jobs: {bad: {steps: [{run: echo setup}, {uses: actions/checkout}]}}'))
    manual = f"jobs/{job['id']}/execute"
    expect_error(403, manual, dict(argv=['true'], allow_secrets=True))
    expect_error(400, manual, dict(argv=['true'], cwd='/tmp'))
    too_many = conflict.replace('[alpha, beta]', str(list(range(256)))).replace('  build:', '  package:')
    expect_error(400, jobs, dict(workflow=too_many))
    assert api(jobs)['items'] == [job]
    print('Workflow conflict and expanded matrix overflow left no partial jobs OK')
    check_metrics(1, 1)
    print("SQLite metrics before and after Run and Job creation OK")
    # This offline fixture has no SSH worker. Seed persisted segments for the HTTP replay test.
    with sqlite3.connect(next(directory.glob("*.db"))) as db:
        db.executemany("INSERT INTO job_logs(job_id,sequence,stream,content) VALUES (?,?,'stdout',?)",
                       [(job["id"], idx, f"line {idx}\n") for idx in range(19)])
    db.close()
    logs = f"jobs/{job['id']}/logs"
    assert_replay(base, logs, api(logs)["items"])
    print("Run and Job SSE first event + pagination + reconnect OK")
    bootstrap = (directory / "bootstrap-admin.txt").read_text().splitlines()
    admin = api("auth/login", dict(line.split("=", 1) for line in bootstrap))["token"]
    api("auth/change-password", dict(username="admin", password=secrets.token_hex(24)), token=admin)
    expect_error(403, 'proxy')
    assert api('proxy', token=admin) == {'enabled': False}
    expect_error(503, 'proxy', dict(hostname='app.test', port=8080, source='none', deployment_id='missing'), token=admin)
    expect_error(403, 'servers/unknown/docker', dict(method='ps'))
    expect_error(403, 'servers', dict(name='worker', host='localhost', user='jewel'))
    expect_error(403, 'servers/unknown/probe', {})
    expect_error(403, 'deployments/unknown/execute', dict(plan=dict(plan_id='plan', revision='main', steps=[])))
    expect_error(400, 'servers/unknown/docker', dict(method='exec'), token=admin)
    expect_error(422, 'servers/unknown/docker', dict(method='rm', managed=True), token=admin)
    api("organizations", dict(name="Acme", slug="acme"))
    models = "repositories/acme/demo/models"
    def register(name, scope, protocol="openai_compatible"):
        return api("models", dict(name=name, model=protocol, scope=scope, protocol=protocol,
                   base_url=f"http://127.0.0.1:{provider.server_port}/v1", api_key=KEY))

    reviewer = register("reviewer", "organization:acme")['id']
    other = register("other", "repository:acme/other")['id']
    fallback = register("fallback", "instance")['id']
    bench = f'models/{fallback}/adapt'
    expect_error(403, bench)
    plan = api(bench, token=admin)
    assert len(plan['available']) >= 6 and len(plan['profiles']) == 4
    trial = dict(confirm=True, repeats=3, profiles=plan['profiles'], cents_per_million=0, max_cents=0)
    expect_error(403, bench, trial)
    for change in [dict(confirm=False), dict(repeats=0), dict(cents_per_million=1),
                   dict(profiles=['minimal@1']*2), dict(profiles=plan['available']), dict(profiles=['missing@1'])]:
        expect_error(400, bench, {**trial, **change}, token=admin)
    expect_error(409, bench, trial, token=admin)  # no worker
    assert api(bench+'ation-reports')['items'] == []
    harness = f'models/{fallback}/harness'
    expect_error(403, harness, dict(harness='minimal@1'), method='PUT')
    assert api(harness, dict(harness='minimal@1'), token=admin, method='PUT')['harness']=='minimal@1'
    print('Harness admin, confirmation, cost, capacity and override checks OK')
    expect_error(403, models, dict(coder=reviewer), method="PUT")
    expect_error(409, f"models/{reviewer}/tokens", dict(run_id=run))
    previous = None
    previous_checkpoint = None
    stream_cases = []
    for index, (protocol, cancel) in enumerate([("openai_compatible", False), ("anthropic", False), ("openai_compatible", True)]):
        started.clear()
        release.clear()
        profile = register(f"test-{index}", "repository:acme/demo", protocol)
        selected = api(models, dict(coder=profile['id'], reviewer=reviewer), token=admin, method="PUT")
        assert [m['role'] for m in selected['items']] == ['coder', 'reviewer']
        expect_error(400, models, dict(coder=fallback, reviewer=other), token=admin, method="PUT")
        assert api(models) == selected
        if previous:
            assert api(f"runs/{run}/models") == previous
            expect_error(409, f"models/{profile['id']}/tokens", dict(run_id=run))
        run = api(f"tasks/{task['id']}/runs", {})["id"]
        previous = api(f"runs/{run}/models")
        assert previous == dict(run_id=run, items=selected['items'])
        event = json.loads(api(f"runs/{run}/events")['items'][1]['message'])
        assert event == dict(kind='models.selected', models=selected['items'], run_id=run)
        assert 'api_key' not in str(event) and 'base_url' not in str(event)
        expect_error(409, f"models/{fallback}/tokens", dict(run_id=run))
        expect_error(409, f"models/{other}/tokens", dict(run_id=run))
        path = f"models/{profile['id']}"
        policy = path + '/budget'
        rates = dict(input_cents_per_million=100, output_cents_per_million=400, run_max_cents=100)
        saved = api(policy, dict(expected_revision='0', enabled=True, rates=rates), token=admin, method='PUT')
        blocked = api(path + '/tokens', dict(run_id=run, max_cents=0))['token']
        def deny(credential, path=path, run=run):
            before = provider.calls
            try:
                api(path + '/chat', dict(run_id=run, gateway_token=credential, messages=[dict(role='user', content='stop')]))
            except HTTPError as error:
                with error:
                    assert error.code == 429 and json.load(error) == {'error': 'gateway_budget_exceeded'}
            else:
                raise AssertionError('over-budget request accepted')
            assert provider.calls == before
        deny(blocked)
        if not cancel:
            expect_error(403, path + '/probe', {})
            probe = api(path + '/probe', {}, token=admin)
            assert probe['result'] == 'tool_call' and KEY not in str(probe)
            assert probe['usage'] == dict(input_tokens=30,output_tokens=8)
            expect_error(429, path + '/probe', dict(capability='vision'), token=admin)
            for mode, invalid in [('streaming', 'incomplete'), ('parallel', 'duplicate'), ('vision', 'wrong'),
                                  ('reasoning', 'blank'), ('context', 'mismatch')]:
                for suffix in ['valid', invalid]:
                    name = f'probe-{index}-{mode}-{suffix}'
                    model = f'org/{name}?#-{suffix}' if mode == 'context' else name
                    prefix = '/prefix' if mode == 'context' else ''
                    item = api('models', dict(name=name, model=model, scope='repository:acme/other', protocol=protocol,
                               base_url=f'http://127.0.0.1:{provider.server_port}{prefix}/v1/', api_key=KEY))
                    endpoint = f"models/{item['id']}/probe"
                    before = provider.calls
                    expect_error(403, endpoint, dict(capability=mode))
                    report = api(endpoint, dict(capability=mode), token=admin)
                    assert report['capability'] == mode and KEY not in str(report)
                    assert report['result'] == (mode if suffix == 'valid' else 'invalid_response'), (mode, suffix)
                    if mode == 'context':
                        assert report['usage'] is None
                        limits = dict(input_tokens=200000) if index else dict(context_tokens=131072)
                        assert report.get('limits') == (limits if suffix == 'valid' else None)
                    elif suffix == 'valid':
                        assert report['usage'] == dict(input_tokens=30, output_tokens=8)
                    expect_error(429, endpoint, {}, token=admin)
                    assert provider.calls == before + 1
                    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
                        event, = db.execute("SELECT event FROM audit_log WHERE event->>'$.event'='model.probed' AND event->>'$.model_id'=?", (item['id'],)).fetchall()
                        assert KEY not in event[0] and json.loads(event[0])['report'] == report
            print(protocol, 'tools, SSE, parallel calls, PNG vision, reasoning fields, model limits, redaction and shared cooldown OK')
        token = api(path + "/tokens", {"run_id": run})["token"]
        work = directory / run
        work.mkdir()
        bundle = directory / f"bundle-{run}"
        task_file = directory / f"{run}.json"
        task_file.write_text(json.dumps(dict(run_id=run, workspace=str(work), checkpoint_dir=str(bundle),
            prompt="Write the version", allowed_tools=["write"], model_url=base + "/api/v1/" + path + "/chat",
            gateway_token=token)), encoding="utf-8")
        # This cross-platform fixture controls both the Python package and the empty
        # directory. Production agent.open and its isolated gateway run in Compose.
        rpc("agent.start", unsupported=True, task_file=str(task_file), workspace=str(work), python="python")
        session = rpc("exec.start", cwd=str(work), argv=[sys.executable, "-P", "-m", "jewel_agent.cli",
                      "run", "--task-file", str(task_file)])
        offset = 0
        output = ""
        deadline = time.monotonic() + 20
        while time.monotonic() < deadline:
            poll = rpc("exec.poll", **session, stdout_after=offset)
            offset = poll["stdout_next"]
            output += poll["stdout"]
            assert not poll["stderr"], poll["stderr"]
            assert KEY not in output and token not in output
            if started.is_set() and not release.is_set() and "run.started" in output:
                assert poll["status"] is None
                if cancel:
                    assert rpc("exec.cancel", **session)["cancelled"]
                    api(f"runs/{run}/transition", {"state": "Cancelled"})
                    release.set()
                    try:
                        api(path + "/tokens", {"run_id": run})
                    except HTTPError as error:
                        assert error.code == 409
                    else:
                        raise AssertionError("cancelled run received a token")
                    assert not (work / "version.txt").exists()
                    break
                release.set()
            if poll["status"] is not None:
                assert poll["status"] == 0, output
                assert [json.loads(line)["kind"] for line in output.splitlines()] == [
                    "run.started", "tool.requested", "tool.result", "message", "harness.metrics", "run.finished"]
                assert json.loads(output.splitlines()[-2])['data'] == dict(role='coder',harness='jewel-native@1',steps=2,tool_parse_failures=0,edit_failures=0,loops=0)
                assert (work / "version.txt").read_text() == protocol
                usage = api(path + "/usage")["items"]
                assert usage == [dict(run_id=run, model_id=profile["id"], input_tokens=22, output_tokens=14, requests=2)], usage
                closed = api(policy, dict(expected_revision=saved['revision'], enabled=True, rates=dict(rates, run_max_cents=0)),
                             token=admin, method='PUT')
                stream_cases.append((path, run, closed['revision']))
                deny(token)
                deny(api(path + '/tokens', dict(run_id=run))['token'])
                assert api(path + '/usage')['items'] == usage
                print(protocol, 'shared and per-token spending caps refused before provider contact OK')
                check_metrics(2 + index, 1, 2 * (index + 1))
                print(protocol, 'gateway histogram, reconciled token totals and queue gauges OK')
                assert json.loads((bundle / "usage.json").read_text()) == dict(input_tokens=22, output_tokens=14)
                assert len(list(bundle.iterdir())) == 5
                for file in bundle.iterdir():
                    assert KEY not in file.read_text() and token not in file.read_text()
                # Publish the real tool result, then bind the Python bundle to this exact SHA.
                repo = directory / 'repos' / 'acme' / 'demo.git'
                def git(*args, work=work):
                    return subprocess.check_output(['git', '-C', str(work), *args], text=True).strip()

                git('init', '-q', '-b', 'main')
                git('add', 'version.txt')
                git('-c', 'user.name=Agent', '-c', 'user.email=agent@localhost', 'commit', '-qm', 'version')
                revision = git('rev-parse', 'HEAD')
                git('push', '-q', str(repo), f'HEAD:refs/heads/agent/{run}')
                endpoint = f'runs/{run}/checkpoints'
                files = {f.name: f.read_text() for f in bundle.iterdir()}
                files['plan.md'] += ' ' + KEY
                files['transcript.ndjson'] = files['transcript.ndjson'].replace('"done"', '"' + API + '"')
                files['tools.ndjson'] += 'untrusted alternate data'
                body = dict(business_commit=revision, files=[dict(path=k, content=v) for k, v in files.items()])
                expect_error(422, endpoint, dict(body, files=body['files'][:-1]))
                expect_error(409, endpoint, dict(body, business_commit='0' * len(revision)))
                assert api(endpoint + '/history')['head'] is None
                first = api(endpoint, body)['commit_id']
                expect_error(409, endpoint, body)
                second = api(endpoint, dict(body, expected_commit=first))
                assert second['previous_commit'] == first
                assert [row['id'] for row in api(endpoint + '/history')['items']] == [second['commit_id'], first]
                expect_error(404, endpoint + '/' + revision)
                if previous_checkpoint:
                    expect_error(404, endpoint + '/' + previous_checkpoint)
                previous_checkpoint = first
                saved = api(endpoint + '/' + first)['files']
                assert set(saved) == set(files) and saved['plan.md'] == '[REDACTED]'
                assert KEY not in str(saved) and API not in str(saved) and 'untrusted alternate data' not in str(saved)
                assert len(saved['tools.ndjson'].splitlines()) == 2
                assert json.loads(saved['manifest.json']) == dict(run_id=run, role='coder', business_commit=revision, redactions=2)
                event = json.loads(api(f'runs/{run}/events')['items'][-1]['message'])
                assert event['checkpoint'] == second['commit_id'] and event['business_commit'] == revision
                assert git('ls-remote', str(repo), f'refs/heads/agent/{run}').split()[0] == revision
                print(protocol, 'Git checkpoint replay + redaction + dual CAS + Run isolation OK')
                break
            time.sleep(0.03)
        else:
            raise TimeoutError("agent session timed out")
        print(protocol, "cancelled" if cancel else "write + usage + checkpoint", "OK")
    print("Repository model scopes, atomic replacement, Run snapshots and gateway selection OK")
    for path, run_id, revision in stream_cases:
        api(path+'/budget', dict(expected_revision=revision, enabled=True, rates=dict(rates, output_cents_per_million=3000)),
            token=admin, method='PUT')
        receipt = api(path+'/tokens', dict(run_id=run_id, max_cents=1))
        def stream(mode, path=path, run_id=run_id, receipt=receipt):
            body = dict(run_id=run_id, stream=True, messages=[dict(role='user', content=mode)])
            headers = {'Content-Type':'application/json', 'x-jewel-gateway-token':receipt['token']}
            with urlopen(Request(base + '/api/v1/' + path + '/chat', json.dumps(body).encode(), headers), timeout=10) as response:
                assert response.headers.get_content_type() == 'text/event-stream'
                assert b'data:' in response.read()
        try:
            stream('reject')
        except HTTPError as error:
            with error:
                assert error.code == 400
        else:
            raise AssertionError('provider rejection missing')
        stream('complete')
        row, = api(path+'/usage')['items']
        assert (row['input_tokens'], row['output_tokens'], row['requests']) == (34, 21, 4), row
        stream('missing')
        row, = api(path+'/usage')['items']
        assert row['input_tokens'] > 100 and row['output_tokens'] == 277 and row['requests'] == 5, row
        before = provider.calls
        try:
            stream('complete')
        except HTTPError as error:
            with error:
                assert error.code == 429 and json.load(error) == {'error': 'gateway_budget_exceeded'}
        else:
            raise AssertionError('incomplete usage released reservation')
        assert before == provider.calls
        for mode in ('broken', 'invalid'):
            fresh = api(path+'/tokens', dict(run_id=run_id, max_cents=1))
            body = dict(run_id=run_id, gateway_token=fresh['token'], messages=[dict(role='user', content=mode)])
            if mode == 'broken':
                expect_error(502, path+'/chat', body)
            else:
                assert api(path+'/chat', body)['usage']['input_tokens'] == -1
            before = provider.calls
            expect_error(429, path+'/chat', body)
            if mode == 'broken':
                api(f"{path}/tokens/{fresh['token_id']}/revoke", method='POST')
            else:
                with closing(sqlite3.connect(directory / 'jewel.db')) as db, db:
                    db.execute('UPDATE gateway_tokens SET expires_at=CURRENT_TIMESTAMP WHERE id=?', (fresh['token_id'],))
            # Static API authentication still requires the original live credential at reservation.
            expect_error(401, path+'/chat', body)
            assert provider.calls == before
        row, = api(path+'/usage')['items']
        assert row['output_tokens'] == 789 and row['requests'] == 7, row
        before = provider.calls
        retry_token = api(path+'/tokens', dict(run_id=run_id, max_cents=1))
        provider.failures = [(429, '1'), (529, None)]
        start = time.monotonic()
        stream('complete', receipt=retry_token)
        assert time.monotonic() - start >= 1.5 and provider.calls == before + 3
        retried, = api(path+'/usage')['items']
        assert retried == dict(row, requests=10, input_tokens=row['input_tokens'] + 12, output_tokens=796), retried
        fresh = api(path+'/tokens', dict(run_id=run_id))
        body = dict(run_id=run_id, gateway_token=fresh['token'], messages=[dict(role='user', content='overload')])
        for failures, expected in [([(503, None)] * 3, 503), ([(429, '6')], 429), ([(503, 'bad')], 503),
                                   ([(500, None)], 500), ([(None, None)], 502)]:
            before = provider.calls
            provider.failures = list(failures)
            expect_error(expected, path+'/chat', body)
            assert provider.calls == before + len(failures) and not provider.failures
        failed, = api(path+'/usage')['items']
        assert failed['requests'] == 17 and failed['output_tokens'] == 1052, failed
        limited = api(path+'/tokens', dict(run_id=run_id, requests_per_minute=1))
        provider.failures = [(503, '0')]
        before = provider.calls
        expect_error(429, path+'/chat', dict(body, gateway_token=limited['token']))
        assert provider.calls == before + 1
        for change, expected in [('revoke', 401), ('freeze', 429)]:
            provider.rejected.clear()
            provider.failures = [(503, '1')]
            changed = threading.Event()
            def restrict(path=path, token_id=fresh['token_id'], change=change, done=changed):
                if not provider.rejected.wait(4):
                    return
                if change == 'revoke':
                    api(f'{path}/tokens/{token_id}/revoke', method='POST')
                else:
                    policy = api(path+'/budget', token=admin)
                    api(path+'/budget', dict(expected_revision=policy['revision'], enabled=True,
                        rates=dict(policy['rates'], run_max_cents=0)), token=admin, method='PUT')
                done.set()
            thread = threading.Thread(target=restrict, daemon=True)
            thread.start()
            expect_error(expected, path+'/chat', body)
            thread.join(timeout=4)
            assert changed.is_set()
            if change == 'revoke':
                fresh = api(path+'/tokens', dict(run_id=run_id))
                body['gateway_token'] = fresh['token']
        assert provider.calls == before + 3
        assert api(path+'/usage')['items'] == [dict(failed, requests=20)]
        frozen = api(path+'/budget', token=admin)
        api(path+'/budget', dict(expected_revision=frozen['revision'], enabled=False), token=admin, method='PUT')
        check_compaction(api, base, directory, path, run_id)
        assert api(path+'/usage')['items'] == [dict(failed, requests=26, input_tokens=failed['input_tokens']+126,
                                                   output_tokens=failed['output_tokens']+36)]
    print('Both protocols: five long reads, compacted history, paired tool IDs, full transcript and usage OK')
    # Reserve a local port without listening: no provider can have accepted this request.
    with socket.socket() as refused:
        refused.bind(('127.0.0.1', 0))
        offline = api('models', dict(name='offline', model='demo', scope='instance', protocol='openai_compatible',
                      base_url=f'http://127.0.0.1:{refused.getsockname()[1]}/v1', api_key=KEY))['id']
        api(models, dict(coder=offline), token=admin, method='PUT')
        offline_run = api(f"tasks/{task['id']}/runs", {})['id']
        path = f'models/{offline}'
        credential = api(path+'/tokens', dict(run_id=offline_run, output_budget=256))
        expect_error(502, path+'/chat', dict(body, run_id=offline_run, gateway_token=credential['token']))
        assert api(path+'/usage')['items'] == [dict(run_id=offline_run, model_id=offline, requests=3,
                                                   input_tokens=0, output_tokens=0)]
    with urlopen(base + '/metrics', timeout=5) as response:
        assert 'jewel_gateway_retries_total 10' in response.read().decode().splitlines()
    print('Connection refusal, both protocols: overload, Retry-After, lost reply, RPM, revocation and budget freeze OK')
    print('Both protocols: refund, stream settlement, missing or invalid usage, expiry and revocation OK')
    workflow = (ROOT / 'scripts/demo-service/.github/workflows/ci.yml').read_text(encoding='utf8')
    expect_error(400, jobs, dict(workflow=workflow.replace('matrix.variant', 'matrix.missing')))
    expect_error(400, jobs, dict(workflow=workflow.replace('if: false', 'if: always()')))
    expect_error(400, jobs, dict(workflow='timeout-minutes: 0\n' + workflow))
    expect_error(400, jobs, dict(workflow=workflow.replace('    strategy:', '    timeout-minutes: 361\n    strategy:')))
    skipped = 'timeout-minutes: 5\n' + workflow.replace('    strategy:',
        "    timeout-minutes: 2\n    if: matrix.variant != 'normal'\n    strategy:")
    before = int(time.time())
    normal, isolated, report = api(jobs, dict(workflow=skipped))['items']
    assert normal['timeout_minutes'] == isolated['timeout_minutes'] == 2 and report['timeout_minutes'] == 30
    assert before + 300 <= normal['workflow_deadline'] == isolated['workflow_deadline'] == report['workflow_deadline'] <= time.time() + 300
    assert all(j['attempt_deadline'] is None for j in (normal, isolated, report))
    assert isolated['state'] == 'queued' and json.loads(isolated['required_labels']) == ['linux']
    assert json.loads(isolated['step_env'])[-1] == {'FLAG': '-I', 'MODE': 'isolated'}
    assert 'first-check-passed' not in isolated['commands'] and 'unexpected-disabled-step' not in isolated['commands']
    assert 'second-check-passed' in isolated['commands']
    for item in (normal, report):
        assert item['state'] == 'skipped' and item['finished_at'] and not item['started_at'] and not item['attempts']
        assert item['commands'] == '[]'
        expect_error(409, f"jobs/{item['id']}/retry", dict(expected_version=item['state_version']))
        expect_error(409, f"jobs/{item['id']}/execute", dict(argv=['true']))
    active = 'jobs/' + isolated['id']
    api(active + '/cancel', dict(expected_version=isolated['state_version']))
    group = active + '/retry-group'
    preview = api(group)
    assert len(preview['expected']) == 3 and [j['id'] for j in preview['targets']] == [isolated['id']]
    assert len(api(group, dict(expected=preview['expected']))['queued']) == 1
    assert all(api('jobs/' + item['id']) == item for item in (normal, report))
    print('Matrix labels, conditional steps, skipped dependencies and replay refusal OK')
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        requested = [json.loads(e) for e, in db.execute(
            "SELECT event FROM audit_log WHERE event->>'$.trigger'='direct' ORDER BY id")]
        assert [e['jobs'] for e in requested] == [[job['id']], [normal['id'], isolated['id'], report['id']]]
        assert all(e['actor'] == 'api-token' and e['event'] == 'workflow.requested' and
                   not {'commands', 'workflow', 'env', 'step_env'}.intersection(e) for e in requested)
    test_pr_checks(api, expect_error, directory, task, workflow)
    # Simulate schema unavailability only in this disposable database.
    with sqlite3.connect(directory / 'jewel.db') as db:
        db.execute('ALTER TABLE runs RENAME TO unavailable_runs')
        try:
            for endpoint in ('readyz', 'metrics'):
                try:
                    urlopen(base + '/' + endpoint, timeout=5)
                except HTTPError as error:
                    assert error.code == 503 and b'unavailable_runs' not in error.read()
                else:
                    raise AssertionError(endpoint + ' remained available without the Run table')
            with urlopen(base + '/healthz', timeout=5) as response:
                assert json.load(response) == {'status': 'ok'}
        finally:
            db.execute('ALTER TABLE unavailable_runs RENAME TO runs')
    db.close()
    with urlopen(base + '/readyz', timeout=5) as response:
        assert json.load(response) == {'status': 'ready'}
    print('Readiness and metrics detect storage failure and recovery; liveness remains available')


def test_pr_checks(api, expect_error, directory, task, workflow):
    run = api(f"tasks/{task['id']}/runs", {})['id']
    branch = 'agent/' + run
    bare = directory / 'repos/acme/demo.git'
    src = directory / 'pr-checks'
    src.mkdir()

    def git(*args):
        return subprocess.check_output(['git', '-C', str(src), '-c', 'user.name=Tester',
                                        '-c', 'user.email=test@localhost', *args], text=True).strip()

    git('init', '-q', '-b', 'main')
    ci = '.github/workflows/ci.yml'
    docs = '.gitea/workflows/docs.yaml'
    bad = '.jewel/workflows/oops.yml'
    other = '.jewel/workflows/push.yml'
    invalid = '.jewel/workflows/ref.yml'
    missing = '.jewel/workflows/axis.yml'
    for path, text in [(ci, workflow), (docs, workflow.replace('**/*.py', 'docs/**')),
                       (other, workflow.replace("  pull_request:\n    paths: ['**/*.py']\n", '')),
                       (invalid, workflow.replace('checkout@v7', 'checkout@v7\n        with: {ref: main}')),
                       (missing, workflow.replace('matrix.variant', 'matrix.missing')),
                       (bad, workflow.replace('paths:', 'typo:'))]:
        (src / path).parent.mkdir(parents=True, exist_ok=True)
        (src / path).write_text(text, encoding='utf8')
    (src / 'old.py').write_text('pass\n')
    git('add', '.')
    git('commit', '-qm', 'workflows')
    git('branch', branch)
    (src / 'docs').mkdir()
    (src / 'docs/target.md').write_text('only the target changed this')
    git('add', '.')
    git('commit', '-qm', 'target-only edit')
    target = git('rev-parse', 'HEAD')
    git('checkout', '-q', branch)
    git('mv', 'old.py', 'old.txt')
    (src / ci).write_text('on: pull_request\njobs: {replace: {steps: [{run: echo unreviewed}]}}\n')
    git('commit', '-qam', 'rename and proposed workflow edit')
    git('push', '-q', str(bare), 'main', branch)
    head = git('rev-parse', 'HEAD')
    pr = api('pull-requests', dict(owner='acme', repository='demo', title='CI', source_branch=branch, target_branch='main'))
    checks = f"pull-requests/{pr['id']}/checks"
    preview = api(checks)
    assert preview['workflow_changed'] and not preview['items']
    assert preview['dispatch'] == 'available' and not preview['discovery_pending']
    reasons = {f['path']: f['reason'] for f in preview['workflows']}
    assert [f['path'] for f in preview['workflows'] if f['matches']] == [ci], preview
    assert reasons[docs] == 'paths_mismatch' and reasons[other] == 'event_mismatch'
    assert 'override ref' in reasons[invalid] and 'missing' in reasons[missing], reasons
    request = dict(path=ci, target_oid=target, source_oid=head)
    expect_error(409, checks, dict(request, target_oid=head))
    for path in [docs, bad, other, invalid, missing]:
        expect_error(400, checks, dict(request, path=path))
    expect_error(404, checks, dict(request, path='old.py'))
    expect_error(422, checks, dict(request, trust_level='postsubmit'))
    assert not api(checks)['items']
    rows = api(checks, request)['items']
    assert len(rows) == 3 and 'unreviewed' not in str(rows)
    compact = api(checks + '?results_only=true')
    assert not compact['discovery_pending']
    assert compact['items'] == api(checks)['items'] and not compact['workflows'] and 'workflow_changed' not in compact
    assert all(row['trust_level'] == 'presubmit' for row in rows)
    assert json.loads(rows[0]['commands'])[:2] == [['__jewel_checkout__', branch, '', 'pinned'], ['git', 'checkout', '--detach', head]]
    assert rows[0]['job_key'].startswith(json.loads(rows[-1]['needs'])[0] + '[')
    expect_error(409, checks, request)
    assert len(api(f'runs/{run}/jobs')['items']) == 3
    job = 'jobs/' + rows[0]['id']
    expect_error(409, job + '/execute', dict(argv=['true']))
    expect_error(400, job + '/cancel', dict(expected_version='0'))
    expect_error(428, job + '/cancel', method='POST')
    for missing in [{}, dict(expected_version=None)]:
        expect_error(428, job + '/cancel', missing)
        expect_error(428, job + '/state', dict(missing, state='cancelled'))
    assert api(job)['state_version'] == rows[0]['state_version']
    cancelled = api(job + '/cancel', dict(expected_version=rows[0]['state_version']))
    assert api(checks)['items'][0]['state'] == 'cancelled'
    expect_error(428, job + '/retry', {})
    expect_error(428, job + '/retry', dict(expected_version=None, force=True))
    expect_error(409, job + '/retry', dict(expected_version=rows[0]['state_version'], force=True))
    queued = api(job + '/retry', dict(expected_version=cancelled['state_version']))
    assert queued['attempts'] == 0 and queued['state_version'] > cancelled['state_version']
    expect_error(409, job + '/cancel', dict(expected_version=rows[0]['state_version']))
    expect_error(409, job + '/state', dict(state='cancelled', expected_version=rows[0]['state_version']))
    assert api(checks)['items'][0]['state'] == 'queued'
    expect_error(428, job + '/cancel', {})
    stopped = api(job + '/state', dict(state='cancelled', expected_version=queued['state_version']))
    assert stopped['state'] == 'cancelled' and stopped['state_version'] > queued['state_version']
    git('commit', '--allow-empty', '-qm', 'new PR revision')
    git('push', '-q', str(bare), branch)
    assert not api(checks)['items']
    expect_error(409, checks, request)
    rows2 = api(checks, dict(request, source_oid=git('rev-parse', 'HEAD')))['items']
    assert rows2[0]['job_key'] != rows[0]['job_key'] and len(api(checks)['items']) == 3
    group = job + '/retry-group'
    sibling = 'jobs/' + rows[1]['id']
    api(sibling + '/cancel', dict(expected_version=rows[1]['state_version']))
    preview = api(group)
    assert {t['id'] for t in preview['targets']} == {r['id'] for r in rows[:2]}
    assert all(not t['trusted'] and not {'commands', 'env', 'step_env'}.intersection(t) for t in preview['targets'])
    versions = preview['expected']
    assert {v['id'] for v in versions} == {r['id'] for r in rows}
    for wrong in ([], versions[:-1], versions[::-1], [versions[0]]*3, [*versions[:-1], dict(versions[-1], id=rows2[0]['id'])]):
        expect_error(409, group, dict(expected=wrong))
    expect_error(422, group, dict(expected=versions, force=True))
    queued = api(group, dict(expected=versions))['queued']
    assert {q['id'] for q in queued} == {r['id'] for r in rows[:2]}
    expect_error(409, group, dict(expected=versions))
    assert api(job)['commands'] == rows[0]['commands'] and api(job)['workflow_deadline'] == rows[0]['workflow_deadline']
    assert all(api('jobs/' + row['id']) == row for row in rows2)
    print('PR group retry: exact graph, version vector, duplicate refusal and pinned checkout OK')
    with closing(sqlite3.connect(directory / 'jewel.db')) as db:
        events = db.execute("SELECT event FROM audit_log WHERE event->>'$.event'='workflow.requested' "
                            "AND event->>'$.trigger'='pull_request' AND event->>'$.run_id'=?", (run,)).fetchall()
        assert [json.loads(e)['actor'] for e, in events] == ['api-token'] * 2
    print('PR checks: target definitions, rename filters, pinned checkout, revision isolation and replay refusal OK')


def main():
    assert sys.version_info >= (3, 11)
    with tempfile.TemporaryDirectory() as temp, ThreadingHTTPServer(("127.0.0.1", 0), Provider) as provider:
        provider.calls = 0
        provider.failures = []
        provider.rejected = threading.Event()
        threading.Thread(target=provider.serve_forever, daemon=True).start()
        with socket.socket() as sock:
            sock.bind(("127.0.0.1", 0))
            port = sock.getsockname()[1]
        base = f"http://127.0.0.1:{port}"
        config = Path(temp) / 'fixture.toml'
        config.write_text('')
        clean = {k: v for k, v in os.environ.items() if not k.startswith('JEWEL_')}
        env = dict(clean, JEWEL_CONFIG=str(config), JEWEL_API_TOKEN=API, JEWEL_MASTER_KEY=base64.b64encode(secrets.token_bytes(32)).decode(),
                   JEWEL_DATA_DIR=temp, JEWEL_HTTP_HOST="127.0.0.1", JEWEL_HTTP_PORT=str(port))
        server = subprocess.Popen([BIN / ("jewel-server" + SUFFIX), "serve"], env=env)
        node = subprocess.Popen([BIN / ("jewel-node" + SUFFIX)], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            env=dict(clean, PYTHONPATH=str(ROOT / "agent"), PATH=str(Path(sys.executable).parent) + os.pathsep + os.environ["PATH"]))
        try:
            for _ in range(200):
                try:
                    with urlopen(base + "/readyz", timeout=1):
                        break
                except URLError:
                    time.sleep(0.05)
            exercise(Path(temp), provider, node, base)
        finally:
            release.set()
            node.stdin.close()
            server.terminate()
            server.wait(timeout=5)
            node.wait(timeout=5)
            provider.shutdown()


if __name__ == "__main__":
    main()
