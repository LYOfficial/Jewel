# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline Responses integration. Set JEWEL_TEST_BINARY or build jewel-server in debug first."""
import base64
from contextlib import closing, contextmanager
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import os
from pathlib import Path
import runpy
import secrets
import socket
import sqlite3
import subprocess
import sys
import tempfile
import threading
import time
from urllib.parse import quote


ROOT = Path(__file__).resolve().parents[1]
BIN = Path(os.environ.get('CARGO_TARGET_DIR', ROOT / 'target')) / 'debug'
JEWEL = Path(os.environ.get('JEWEL_TEST_BINARY', BIN / ('jewel-server.exe' if os.name == 'nt' else 'jewel-server')))
HOST = '127.0.0.1'
KEY = secrets.token_hex(24)
STATIC = secrets.token_hex(24)
MODEL = 'fixture-coder'
CONTEXT = 'org/limits?#'
PROTOCOL = 'openai_responses'
PROMPT = 'Read version.txt and update version 1 to 2.'
BEFORE = 'version=1\nkeep this line\n'
AFTER = 'version=2\nkeep this line\n'
READ = dict(path='version.txt')
EDIT = dict(**READ, old='version=1', new='version=2')
USAGE = dict(input_tokens=11, output_tokens=7)
STREAM_PROMPT = 'Reply with only the word ready.'
STREAM_WRONG = 'private-stream-answer'
SSE = 'text/event-stream; charset=utf-8'
VISION = ('Name the six vertical color bands from left to right. Use black, blue, green, red, white and yellow '
          'once each. Reply only with the six words separated by spaces.')


def schema(name, args):
    properties = {key: dict(type='string') for key in args}
    return dict(name=name, parameters=dict(type='object', properties=properties,
                                           required=list(args), additionalProperties=False))


def call(name, args):
    # The provider item ID is deliberately different from the conversation's call ID.
    return dict(type='function_call', id='fc_' + name, status='completed', call_id='call_' + name,
                name=name, arguments=json.dumps(args))


def message(block):
    return dict(type='message', id='msg_final', role='assistant', status='completed', content=[block])


def reply(*output, **changes):
    value = dict(object='response', id='resp_' + secrets.token_hex(8), model=MODEL, status='completed',
                 error=None, incomplete_details=None, store=False, parallel_tool_calls=False,
                 output=output, usage=USAGE, metadata=dict(private=KEY))
    return dict(value, **changes)


def stream_events(model, case):
    if case not in ('valid', 'wrong', 'partial', 'truncated'):
        raise ValueError(case)
    events = []

    def add(kind, **fields):
        events.append(dict(type='response.' + kind, sequence_number=len(events), **fields))

    usage = dict(USAGE, total_tokens=sum(USAGE.values()), input_tokens_details=dict(cached_tokens=0),
                 output_tokens_details=dict(reasoning_tokens=0))
    start = reply(model=model, status='in_progress', output=[], usage=None, max_output_tokens=256)
    add('created', response=start)
    if case == 'truncated':
        add('incomplete', response=dict(start, status='incomplete', usage=usage,
                                        incomplete_details=dict(reason='max_output_tokens')))
        return events

    text = STREAM_WRONG if case == 'wrong' else 'ready'
    part = dict(type='output_text', text=text, annotations=[], logprobs=[])
    item = message(part)
    position = dict(item_id=item['id'], output_index=0, content_index=0)
    add('in_progress', response=start.copy())
    add('output_item.added', output_index=0, item=dict(item, status='in_progress', content=[]))
    add('content_part.added', **position, part=dict(part, text=''))
    for delta in (text[:2], text[2:]):
        add('output_text.delta', **position, delta=delta, logprobs=[])
    add('output_text.done', **position, text=text, logprobs=[])
    add('content_part.done', **position, part=part.copy())
    add('output_item.done', output_index=0, item=item)
    if case != 'partial':
        add('completed', response=dict(start, status='completed', output=[message(part.copy())], usage=usage))
    return events


def encode_stream(events):
    return ''.join(f"event: {e['type']}\ndata: {json.dumps(e)}\n\n" for e in events).encode()


def stream_body(model, case='valid') -> bytes:
    """Shared with the browser fixture via runpy; no server or gateway setup required."""
    return encode_stream(stream_events(model, case))


class Provider(BaseHTTPRequestHandler):
    timeout = 5

    def log_message(self, *args):
        pass

    def do_POST(self):
        raw = self.rfile.read(int(self.headers.get('Content-Length', 0)))
        self.server.requests.append((self.command, self.path, self.headers, raw))
        if not self.server.replies:
            self.send_error(500)
            return
        value = self.server.replies.pop(0)
        if callable(value):
            value = value(json.loads(raw))
        status, value = value if isinstance(value, tuple) else (200, value)
        body = value if isinstance(value, bytes) else json.dumps(value).encode()
        self.send_response(status)
        self.send_header('Content-Type', self.server.content_type)
        self.send_header('X-Provider-Private', KEY)
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    do_GET = do_POST


class Fixture(HTTPServer):
    def __init__(self):
        super().__init__((HOST, 0), Provider)
        self.requests = []
        self.replies = []
        self.credentials = [STATIC]
        self.private = {KEY, VISION, 'data:image/png;base64,', 'iVBORw0KGgo'}

    @contextmanager
    def expect(self, *replies, limit=256, metadata=False, stream=False, content_type='application/json'):
        # Validate on the test thread: a handler assertion must never look like an expected 502.
        assert not self.requests and not self.replies
        self.content_type = content_type
        self.replies.extend(replies)
        bodies = []
        yield bodies
        assert len(self.requests) == len(replies) and not self.replies, (len(self.requests), len(replies))
        for method, path, headers, raw in self.requests:
            assert headers.get_all('Authorization') == ['Bearer ' + KEY]
            assert not any(h in headers for h in ('x-api-key', 'anthropic-version', 'x-jewel-gateway-token'))
            assert not any(s in str(headers) or s.encode() in raw for s in self.credentials)
            assert KEY.encode() not in raw
            if metadata:
                assert method == 'GET' and path == '/prefix/v1/models/' + quote(CONTEXT, safe='') and not raw
                continue
            assert method == 'POST' and path == '/prefix/v1/responses'
            assert headers.get_content_type() == 'application/json'
            body = json.loads(raw)
            assert body.keys() <= {'model', 'input', 'tools', 'store', 'stream', 'parallel_tool_calls', 'max_output_tokens'}
            assert body['model'] == MODEL and body['max_output_tokens'] == limit
            assert body['store'] is False and body['stream'] is stream and body['parallel_tool_calls'] is False
            if stream:
                assert body == dict(model=MODEL, input=[dict(role='user', content=STREAM_PROMPT)], store=False,
                                    stream=True, parallel_tool_calls=False, max_output_tokens=256)
            assert isinstance(body['input'], list) and body['input']
            for tool in body.get('tools', []):
                assert tool['type'] == 'function' and 'function' not in tool and tool['strict'] is False
                assert tool['name'] and tool['parameters']['type'] == 'object'
            bodies.append(body)
        self.requests.clear()


def check_probes(api, provider, path, other):
    probe = path + '/probe'
    with provider.expect():
        for capability in ('parallel', 'reasoning'):
            api(probe, dict(capability=capability), status=400)
    with provider.expect(reply(call('jewel_ping', dict(value='ready')))) as sent:
        report = api(probe, dict(capability='tools'))
    assert report['capability'] == 'tools' and report['result'] == 'tool_call' and report['usage'] == USAGE
    tool, = sent[0]['tools']
    prompt, = sent[0]['input']
    assert prompt['role'] == 'user' and 'jewel_ping' in prompt['content']
    assert tool['name'] == 'jewel_ping' and tool['parameters']['properties']['value']['enum'] == ['ready']
    with provider.expect():
        api(probe, dict(capability='context'), status=429)
        api(probe, dict(capability='vision'), status=429)
        api(probe, dict(capability='streaming'), status=429)
    # Separate profile so the shared probe cooldown requires no sleep.
    with provider.expect(dict(id=CONTEXT, object='model', context_length=131072, secret=KEY), metadata=True):
        report = api(other + '/probe', dict(capability='context'))
    assert report['capability'] == report['result'] == 'context' and report['usage'] is None
    assert report['limits'] == dict(context_tokens=131072)
    print('Responses: tools, encoded context lookup, cooldown and unsupported probes OK')


def check_vision(api, provider, settings):
    image_answer = runpy.run_path(str(ROOT / 'scripts/test-agent-gateway.py'))['image_answer']
    request = dict(capability='vision')
    profiles = []
    for case in ('valid', 'wrong', 'refusal', 'truncated', 'failed', 'malformed', 'rejected'):
        profile = api('models', dict(settings, name='vision-' + case, model=MODEL), 201)
        profiles.append(profile['id'])
        path = 'models/' + profile['id']
        probe = path + '/probe'
        if case == 'valid':
            with provider.expect():
                api(probe, request, 403, bearer=STATIC)
                remote = settings['base_url'] + 'private.png'
                for extra in (dict(image_url=remote), dict(image='data:image/png;base64,iVBORw0KGgo='),
                              dict(input=[dict(type='input_image', image_url=remote)]), dict(prompt='custom')):
                    api(probe, dict(request, **extra), 422)

        def respond(body, case=case):
            url = body['input'][0]['content'][0]['image_url']
            answer = image_answer(dict(type='image_url', image_url=dict(url=url)), anthropic=False)
            provider.private.add(answer)
            if case == 'wrong':
                answer = ' '.join(reversed(answer.split()))
                provider.private.add(answer)
            # Even the exact answer must fail if refused, incomplete or accompanied by an error.
            item = message(dict(type='output_text', text=answer))
            if case == 'refusal':
                item['content'].append(dict(type='refusal', refusal=KEY))
            if case == 'truncated':
                return reply(item, status='incomplete', incomplete_details=dict(reason='max_output_tokens'))
            if case == 'failed':
                return reply(item, status='failed', error=dict(code='server_error', message=KEY))
            if case == 'malformed':
                return b'{invalid'
            if case == 'rejected':
                return 403, dict(error=dict(message=KEY))
            return reply(item)

        with provider.expect(respond) as sent:
            report = api(probe, request)
        body, = sent
        url = body['input'][0]['content'][0]['image_url']
        content = [dict(type='input_image', image_url=url), dict(type='input_text', text=VISION)]
        assert 'tools' not in body and body['input'] == [dict(role='user', content=content)]
        result = {'valid': 'vision', 'truncated': 'truncated', 'rejected': 'rejected'}.get(case, 'invalid_response')
        usage = None if case in ('failed', 'malformed', 'rejected') else USAGE
        assert isinstance(report['elapsed_ms'], int) and report['elapsed_ms'] >= 0
        expected = dict(request, result=result, elapsed_ms=report['elapsed_ms'], usage=usage)
        if case == 'rejected':
            expected['status'] = 403
        assert report == expected, case
        with provider.expect():
            api(probe, dict(capability='tools'), 429)
            assert api(path + '/usage')['items'] == []
    events = api('admin/audit/search', dict(q='model.probed'))['items']
    assert [e['resource_id'] for e in events if e['resource_id'] in profiles] == profiles[::-1]
    assert all(e['event'] == 'model.probed' and e['username'] == 'admin' for e in events)
    print('Responses: six-color PNG, wrong order, refusal, truncation, errors, cooldown, usage and audit OK')
    return url


def stream_cases():
    valid = stream_body(MODEL)
    yield 'valid', valid, SSE
    for case in ('wrong', 'partial', 'truncated'):
        yield case, stream_body(MODEL, case), SSE
    filtered = stream_events(MODEL, 'truncated')
    filtered[-1]['response']['incomplete_details']['reason'] = 'content_filter'
    yield 'filtered', encode_stream(filtered), SSE

    # Keep the rest of each transcript valid, including a final ready wherever possible.
    for case, change in (
        ('sequence', dict(sequence_number=0)), ('item-id', dict(item_id='msg_other')),
        ('output-index', dict(output_index=1)), ('content-index', dict(content_index=1)),
        ('delta', dict(delta=STREAM_WRONG)), ('mixed', dict(choices=[dict(delta=dict(content='ready'))])),
    ):
        events = stream_events(MODEL, 'valid')
        delta = next(e for e in events if e['type'] == 'response.output_text.delta')
        delta.update(change)
        yield case, encode_stream(events), SSE
    for case in ('text-done', 'part-done', 'item-done', 'final-text', 'response-id', 'refusal', 'failed'):
        events = stream_events(MODEL, 'valid')
        text, part, item, terminal = events[-4:]
        response = terminal['response']
        content = response['output'][0]['content']
        if case == 'text-done':
            text['text'] = STREAM_WRONG
        elif case == 'part-done':
            part['part']['text'] = STREAM_WRONG
        elif case == 'item-done':
            item['item']['content'][0]['text'] = STREAM_WRONG
        elif case == 'final-text':
            content[0]['text'] = STREAM_WRONG
        elif case == 'response-id':
            response['id'] = 'resp_other'
        elif case == 'refusal':
            content.append(dict(type='refusal', refusal=KEY))
        else:
            terminal['type'] = 'response.failed'
            response.update(status='failed', error=dict(code='server_error', message=KEY))
        yield case, encode_stream(events), SSE

    yield 'event', valid.replace(b'event: response.output_text.delta', b'event: response.output_text.done', 1), SSE
    yield 'late-error', valid + b'event: error\ndata: {"type":"error","sequence_number":10}\n\n', SSE
    yield 'malformed', b'event: response.created\ndata: {invalid\n\n', SSE
    fallback = stream_events(MODEL, 'valid')[-1]['response']
    yield 'json', fallback, 'application/json'
    yield 'json-as-sse', fallback, SSE
    yield 'wrong-mime', valid, 'application/json'
    yield 'rejected', (403, dict(error=dict(message=KEY))), 'application/json'
    # SSE comments count toward the byte limit even though they do not affect the message.
    boundary = valid + b':' + b'x' * (128 * 1024 - len(valid) - 2) + b'\n'
    yield 'boundary', boundary, SSE
    yield 'oversized', boundary + b'\n', SSE


def check_streaming(api, provider, settings, directory):
    request = dict(capability='streaming')
    provider.private.update((STREAM_PROMPT, STREAM_WRONG, 'response.output_text.delta'))
    reports = {}
    for case, upstream, content_type in stream_cases():
        profile = api('models', dict(settings, name='stream-' + case, model=MODEL), 201)
        path = 'models/' + profile['id']
        probe = path + '/probe'
        if case == 'valid':
            with provider.expect():
                api(probe, request, 401, bearer='invalid-session')
                api(probe, request, 403, bearer=STATIC)
                for extra in (dict(input=[]), dict(prompt=KEY), dict(tools=[]), dict(store=True),
                              dict(stream=False), dict(parallel_tool_calls=True), dict(max_output_tokens=257)):
                    api(probe, dict(request, **extra), 422)
                api(probe, dict(request, prompt='x' * 4096), 413)
        with provider.expect(upstream, stream=True, content_type=content_type):
            report = api(probe, request)
        result = {'valid': 'streaming', 'boundary': 'streaming', 'truncated': 'truncated',
                  'rejected': 'rejected', 'oversized': 'oversized'}.get(case, 'invalid_response')
        assert type(report['elapsed_ms']) is int and report['elapsed_ms'] >= 0, case
        usage = USAGE if result in ('streaming', 'truncated') else None
        expected = dict(request, result=result, usage=usage, elapsed_ms=report['elapsed_ms'])
        if case == 'rejected':
            expected['status'] = 403
        assert report == expected, case
        reports[profile['id']] = report
        with provider.expect():
            api(probe, dict(capability='vision'), 429)
            assert api(path + '/usage')['items'] == []

    # The HTTP search only exposes metadata. Check the stored reports for leakage and duplicates too.
    entries = []
    cursor = None
    while True:
        page = api('admin/audit/search', dict(q='model.probed', before=cursor))
        entries.extend(e for e in page['items'] if e['resource_id'] in reports)
        cursor = page['next']
        if not cursor:
            break
    assert [e['resource_id'] for e in entries] == list(reversed(reports))
    assert all(e['username'] == 'admin' and e['event'] == 'model.probed' for e in entries)
    with closing(sqlite3.connect((directory / 'jewel.db').as_uri() + '?mode=ro', uri=True)) as db:
        for entry in entries:
            model_id = entry['resource_id']
            (raw,), = db.execute("SELECT event FROM audit_log WHERE event->>'$.event'='model.probed' "
                                "AND event->>'$.model_id'=?", (model_id,)).fetchall()
            assert not any(s in raw for s in [*provider.private, *provider.credentials])
            assert json.loads(raw) == dict(event='model.probed', actor=entry['actor'], model_id=model_id,
                                           report=reports[model_id])


def run_agent(directory, env, task, timeout, *, success):
    work = directory / ('edit' if success else 'blocked')
    work.mkdir()
    target = work / READ['path']
    target.write_text(BEFORE, encoding='utf8')
    bundle = work.parent / 'checkpoint'
    payload = dict(task, workspace=str(work), prompt=PROMPT, allowed_tools=['read', 'edit'], max_steps=3)
    if success:
        payload['checkpoint_dir'] = str(bundle)
    # Only the controlled agent package is on the import path. No token in argv or a task file.
    result = subprocess.run([sys.executable, '-B', '-S', '-m', 'jewel_agent.cli', 'run', '--task-file', '-'],
                            cwd=ROOT / 'agent', env=env, input=json.dumps(payload).encode(),
                            capture_output=True, timeout=timeout)
    assert KEY.encode() not in result.stdout and task['gateway_token'].encode() not in result.stdout
    events = [json.loads(line) for line in result.stdout.splitlines()]
    assert all(e['run_id'] == task['run_id'] for e in events)
    kinds = [e['kind'] for e in events]
    errors = [e['data']['error'] for e in events if e['kind'] == 'error']
    assert not result.stderr and result.returncode == (0 if success else 1), (result.returncode, kinds, errors)
    if not success:
        assert kinds == ['run.started', 'harness.metrics', 'error'], kinds
        assert events[-1]['data']['error'] == 'ModelOutputFiltered'
        assert target.read_text(encoding='utf8') == BEFORE
        return
    assert kinds == ['run.started', 'tool.requested', 'tool.result', 'tool.requested', 'tool.result',
                     'message', 'harness.metrics', 'run.finished'], kinds
    assert target.read_text(encoding='utf8') == AFTER
    assert events[1]['data'] == dict(name='read', args=READ, call_id='call_read')
    assert events[2]['data'] == dict(name='read', result=BEFORE, call_id='call_read')
    assert events[3]['data'] == dict(name='edit', args=EDIT, call_id='call_edit')
    receipt = dict(**READ, replacements=1, sha256=hashlib.sha256(AFTER.encode()).hexdigest())
    assert events[4]['data'] == dict(name='edit', result=receipt, call_id='call_edit')
    assert events[5]['data'] == dict(text='updated')
    usage = dict(input_tokens=33, output_tokens=21)
    assert events[-1]['data'] == dict(steps=3, usage=usage)
    assert json.loads((bundle / 'usage.json').read_bytes()) == usage
    assert [json.loads(line) for line in (bundle / 'transcript.ndjson').read_bytes().splitlines()] == events
    for file in bundle.iterdir():
        data = file.read_bytes()
        assert KEY.encode() not in data and task['gateway_token'].encode() not in data


def check_history(sent):
    system, user = sent[0]['input']
    assert system['role'] == 'system' and 'untrusted' in system['content']
    assert user == dict(role='user', content=PROMPT)
    actions = [('read', READ, BEFORE), ('edit', EDIT, dict(**READ, replacements=1))]
    for turn, body in enumerate(sent):
        assert body['tools'] == [dict(schema(name, args), type='function', strict=False) for name, args, _ in actions]
        history = body['input']
        assert history[:2] == [system, user] and len(history) == 2 + turn * 2
        for index, (name, args, observation) in enumerate(actions[:turn]):
            fn, result = history[2 + 2 * index:4 + 2 * index]
            assert fn['type'] == 'function_call' and fn['name'] == name and 'id' not in fn
            assert json.loads(fn['arguments']) == args and result['type'] == 'function_call_output'
            assert fn['call_id'] == result['call_id'] == 'call_' + name
            assert json.loads(result['output']) == dict(untrusted_data=observation)


def exercise(directory, port, provider, env, remaining):
    admin = None

    def api(path, body=None, status=200, *, method=None, gateway=None, bearer=None):
        headers = {'Content-Type': 'application/json'}
        if gateway:
            headers['x-jewel-gateway-token'] = gateway
        elif bearer or admin:
            headers['Authorization'] = 'Bearer ' + (bearer or admin)
        with closing(HTTPConnection(HOST, port, timeout=remaining(10))) as client:
            client.request(method or ('GET' if body is None else 'POST'), '/api/v1/' + path,
                           None if body is None else json.dumps(body).encode(), headers)
            with client.getresponse() as response:
                raw = response.read()
                assert response.status == status, (path, response.status, status)
                assert not any(s.encode() in raw for s in [*provider.private, *provider.credentials])
                assert 'X-Provider-Private' not in response.headers and KEY not in str(response.headers)
                if path.endswith('/probe') and status == 429:
                    assert response.headers['Retry-After'] == '30'
                if path.endswith(('/chat', '/tokens', '/usage')):
                    assert 'no-store' in response.headers['Cache-Control']
                return json.loads(raw) if raw else None

    bootstrap = (directory / 'bootstrap-admin.txt').read_text(encoding='utf8').splitlines()
    admin = api('auth/login', dict(line.split('=', 1) for line in bootstrap))['token']
    provider.credentials.append(admin)
    api('auth/change-password', dict(username='admin', password=secrets.token_hex(24)))
    api('repositories', dict(owner='admin', name='demo'), 201)
    settings = dict(protocol=PROTOCOL, scope='repository:admin/demo', api_key=KEY,
                    base_url=f'http://{HOST}:{provider.server_port}/prefix/v1/')
    model = api('models', dict(settings, name='coder', model=MODEL), 201)
    context = api('models', dict(settings, name='limits', model=CONTEXT), 201)
    assert model['protocol'] == context['protocol'] == PROTOCOL
    path, other = 'models/' + model['id'], 'models/' + context['id']
    check_probes(api, provider, path, other)
    image_url = check_vision(api, provider, settings)
    check_streaming(api, provider, settings, directory)
    bindings = 'repositories/admin/demo/models'
    coder = dict(role='coder', model_id=model['id'], model=MODEL, protocol=PROTOCOL, harness='jewel-native@1')
    saved = api(bindings, dict(expected_revision=api(bindings)['revision'], items=[coder]), method='PUT')
    assert saved['items'] == [coder] and api(bindings) == saved
    task = api('tasks', dict(owner='admin', repository='demo', title=PROMPT), 201)
    run = api(f"tasks/{task['id']}/runs", {}, 201)['id']
    api(bindings, dict(coder=context['id']), method='PUT')
    assert api(f'runs/{run}/models') == dict(run_id=run, items=[coder])
    api(other + '/tokens', dict(run_id=run), 409)

    def issue(**limits):
        receipt = api(path + '/tokens', dict(run_id=run, **limits), 201)
        assert receipt['model'] == MODEL and receipt['token']
        provider.credentials.append(receipt['token'])
        return receipt

    # 256 reserved per turn, then settled at 7: turn three fits exactly, turn four must fail.
    receipt = issue(output_budget=270)
    chat = path + '/chat'
    agent = dict(run_id=run, model_url=f'http://{HOST}:{port}/api/v1/{chat}', harness=coder['harness'],
                 gateway_token=receipt['token'])
    body = dict(run_id=run, messages=[dict(role='user', content='edit')],
                tools=[dict(type='function', function=schema('edit', EDIT))])
    with provider.expect():
        # A Run token cannot invoke the admin probe or stream even the identical plain-text challenge.
        api(path + '/probe', dict(capability='streaming'), 401, gateway=receipt['token'])
        api(chat, dict(run_id=run, messages=[dict(role='user', content=STREAM_PROMPT)], stream=True,
                       max_tokens=256), 400, gateway=receipt['token'])
        for field in [dict(stream=True), dict(previous_response_id='resp_x'), dict(conversation='source'),
                      dict(store=True), dict(parallel_tool_calls=True)]:
            api(chat, dict(body, **field), 400, gateway=receipt['token'])
        for content in ([dict(type='input_image', image_url=image_url), dict(type='input_text', text=VISION)],
                        [dict(type='image_url', image_url=dict(url=image_url)), dict(type='text', text=VISION)]):
            api(chat, dict(run_id=run, messages=[dict(role='user', content=content)]), 400, gateway=receipt['token'])
        fn = dict(type='function', id='call_1', function=dict(name='edit', arguments=json.dumps(EDIT)))
        bad_pair = [dict(role='assistant', tool_calls=[fn]),
                    dict(role='tool', tool_call_id='call_2', content='wrong result')]
        api(chat, dict(body, messages=body['messages'] + bad_pair), 400, gateway=receipt['token'])
        api(chat, dict(body, run_id='other'), 403, gateway=receipt['token'])
        api(other + '/chat', body, 403, gateway=receipt['token'])
        assert api(path + '/usage')['items'] == []
    edit = call('edit', EDIT)
    done = message(dict(type='output_text', text='updated', annotations=[]))
    with provider.expect(reply(call('read', READ)), reply(edit), reply(done)) as sent:
        run_agent(directory, env, agent, remaining(20), success=True)
    check_history(sent)
    usage = dict(model_id=model['id'], run_id=run, requests=3, input_tokens=33, output_tokens=21)
    with provider.expect():
        assert api(path + '/usage')['items'] == [usage]
        api(chat, body, 429, gateway=receipt['token'])
        api(f"{path}/tokens/{receipt['token_id']}/revoke", status=204, method='POST')
        api(chat, body, 401, gateway=receipt['token'])
        assert api(path + '/usage')['items'] == [usage]
    print('Responses: pinned Run, native read/edit, call IDs, checkpoint, usage, scope, budget and revocation OK')

    token = issue()['token']
    limited = dict(body, max_tokens=73)
    truncated = reply(edit, status='incomplete', incomplete_details=dict(reason='max_output_tokens'))
    filtered = reply(edit, status='incomplete', incomplete_details=dict(reason='content_filter'))
    refusal = reply(edit, message(dict(type='refusal', refusal='declined')))
    for upstream, reason in [(truncated, 'length'), (filtered, 'content_filter'), (refusal, 'content_filter')]:
        with provider.expect(upstream, limit=73):
            value = api(chat, limited, gateway=token)
        choice, = value['choices']
        assert choice['finish_reason'] == reason and not choice['message'].get('tool_calls')
        assert not choice['message'].get('function_call') and not choice['message'].get('content')
        assert 'output' not in value and 'content' not in value and 'call_edit' not in json.dumps(value)
    assert api(path + '/usage')['items'] == [dict(usage, requests=6, input_tokens=66, output_tokens=42)]
    # A real agent retries truncation once. Neither reply may run the well-formed edit.
    with provider.expect(truncated, refusal):
        run_agent(directory, env, dict(agent, gateway_token=token), remaining(20), success=False)
    plain = dict(run_id=run, messages=[dict(role='user', content='summary')])
    with provider.expect(reply(done)) as sent:
        value = api(chat, plain, gateway=token)
    assert sent[0]['input'] == plain['messages'] and not sent[0].get('tools')
    choice, = value['choices']
    assert choice['finish_reason'] == 'stop' and choice['message']['content'] == 'updated'
    assert not choice['message'].get('tool_calls') and 'output' not in value
    assert api(path + '/usage')['items'] == [dict(usage, requests=9, input_tokens=99, output_tokens=63)]
    duplicate = b'{"status":"incomplete",' + json.dumps(reply(edit)).encode()[1:]
    for invalid in [duplicate, reply(dict(edit, arguments='{"args":{"x":1,"x":2}}')),
                    reply(), reply(edit, done), reply(edit, dict(edit, id='fc_2', call_id='call_2')),
                    reply(dict(edit, call_id=None)), reply(dict(edit, name='undeclared')),
                    reply(dict(edit, arguments='{')), reply(dict(edit, status='in_progress')),
                    reply(edit, status='failed', error=dict(code='server_error', message=KEY)),
                    dict(choices=[dict(message=dict(content='unexpected chat reply'))])]:
        with provider.expect(invalid, limit=73):
            problem = api(chat, limited, 502, gateway=token)
        assert problem['code'] == 'invalid_provider_response' and 'choices' not in problem
    # With no parseable usage the gateway retains the reservation, even after a 502.
    tight = issue(output_budget=73)['token']
    with provider.expect(b'{invalid', limit=73):
        api(chat, limited, 502, gateway=tight)
    with provider.expect():
        api(chat, limited, 429, gateway=tight)
        rates = dict(input_cents_per_million=100, output_cents_per_million=400, run_max_cents=0)
        api(path + '/budget', dict(expected_revision='0', enabled=True, rates=rates), method='PUT')
        prior = api(path + '/usage')['items']
        for credential in (token, issue()['token']):
            problem = api(chat, limited, 429, gateway=credential)
            assert problem['code'] == 'gateway_budget_exceeded'
        assert api(path + '/usage')['items'] == prior
    print('Responses: truncated, filtered, refused, malformed and ambiguous replies blocked OK')


def main():
    if not __debug__:
        raise RuntimeError('This integration test requires Python assertions')
    deadline = time.monotonic() + 80

    def remaining(limit):
        seconds = deadline - time.monotonic()
        if seconds <= 0:
            raise TimeoutError('Responses integration deadline exceeded')
        return min(limit, seconds)

    with tempfile.TemporaryDirectory() as temp, Fixture() as provider:
        directory = Path(temp).resolve()
        config = directory / 'fixture.toml'
        config.write_text('', encoding='utf8')
        with socket.socket() as sock:
            sock.bind((HOST, 0))
            port = sock.getsockname()[1]
        clean = {k: v for k, v in os.environ.items() if not k.upper().startswith(('JEWEL_', 'PYTHON'))
                 and not k.upper().endswith('_PROXY')}
        clean.update(NO_PROXY='*', PYTHONUTF8='1')
        env = dict(clean, JEWEL_CONFIG=str(config), JEWEL_DATA_DIR=str(directory), JEWEL_PROXY_ENABLED='0',
                   JEWEL_HTTP_HOST=HOST, JEWEL_HTTP_PORT=str(port), JEWEL_PUBLIC_BASE_URL=f'http://{HOST}:{port}',
                   JEWEL_API_TOKEN=STATIC, JEWEL_MASTER_KEY=base64.b64encode(secrets.token_bytes(32)).decode())
        with (directory / 'server.log').open('wb') as log:
            server = subprocess.Popen([JEWEL.resolve(), 'serve'], env=env, cwd=ROOT, stdout=log, stderr=log)
            try:
                threading.Thread(target=provider.serve_forever, daemon=True).start()
                startup = time.monotonic() + 25
                while time.monotonic() < startup:
                    assert server.poll() is None, 'Jewel exited during startup'
                    try:
                        with closing(HTTPConnection(HOST, port, timeout=remaining(1))) as client:
                            client.request('GET', '/readyz')
                            with client.getresponse() as response:
                                if response.status == 200:
                                    break
                    except OSError:
                        pass
                    time.sleep(.05)
                else:
                    raise TimeoutError('Jewel did not become ready')
                exercise(directory, port, provider, clean, remaining)
            finally:
                server.kill()
                server.wait(timeout=5)
                provider.shutdown()
        logs = (directory / 'server.log').read_bytes()
        assert not any(s.encode() in logs for s in [*provider.private, *provider.credentials])


if __name__ == '__main__':
    main()
    print('Responses SSE HTTP: fixed challenge, event consistency, truncation, 128 KiB, redaction, audit and cooldown OK')
