# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline ACP v1 editor → Jewel → Responses. Set JEWEL_TEST_BINARY or build jewel-server in debug."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing, contextmanager
from http.client import HTTPConnection
from importlib.util import module_from_spec, spec_from_file_location
import json
import os
from pathlib import Path
import secrets
import subprocess
import sys


spec = spec_from_file_location('responses_gateway', Path(__file__).with_name('test-responses-gateway.py'))
gateway = module_from_spec(spec)
spec.loader.exec_module(gateway)
LIMIT = 256


def check_private(raw, provider):
    assert not any(s.encode() in raw for s in [gateway.KEY, *provider.credentials]), 'private data in output'


@contextmanager
def editor(env, provider, remaining):
    # Winsock cannot initialize without SystemRoot. Inherit no client settings or credentials.
    if os.name == 'nt':
        env = dict(env, SYSTEMROOT=os.environ['SYSTEMROOT'])
    command = [sys.executable, '-B', '-S', '-m', 'jewel_agent.acp']
    with subprocess.Popen(command, cwd=gateway.ROOT / 'agent', env=env, stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc, ThreadPoolExecutor(2) as io:
        # Read both pipes independently on Windows and Unix. Never echo a child's output to CI.
        stderr = io.submit(proc.stderr.read)
        sequence = 0

        def rpc(method, params, *, reject=False, answer=None):
            nonlocal sequence
            sequence += 1
            request = dict(jsonrpc='2.0', id=sequence, method=method, params=params)
            proc.stdin.write(json.dumps(request, ensure_ascii=False).encode() + b'\n')
            proc.stdin.flush()
            chunks = []
            while True:
                line = io.submit(proc.stdout.readline, 65536).result(timeout=remaining(15))
                assert line.endswith(b'\n'), ('missing ACP frame', sequence, method)
                check_private(line, provider)
                frame = json.loads(line.decode('utf8'))
                assert frame['jsonrpc'] == '2.0'
                if 'method' not in frame:
                    break
                assert answer is not None and frame['method'] == 'session/update'
                assert not {'id', 'result', 'error'}.intersection(frame)
                assert frame['params']['sessionId'] == params['sessionId']
                update = frame['params']['update']
                assert update['sessionUpdate'] == 'agent_message_chunk'
                content = update['content']
                assert content['type'] == 'text' and isinstance(content['text'], str)
                chunks.append(content['text'])
            assert type(frame['id']) is int and frame['id'] == sequence
            if reject:
                assert 'result' not in frame and 'error' in frame, ('expected rejection', sequence, method)
                error = frame['error']
                assert type(error['code']) is int and isinstance(error['message'], str)
                return
            assert 'error' not in frame and isinstance(frame['result'], dict), ('ACP request failed', sequence, method)
            if answer is not None:
                assert ''.join(chunks) == answer and frame['result']['stopReason'] == 'end_turn'
            return frame['result']

        try:
            yield rpc
            proc.stdin.close()
            assert not io.submit(proc.stdout.read, 1).result(timeout=remaining(5)), 'unexpected trailing ACP output'
            assert proc.wait(timeout=remaining(5)) == 0
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=5)
            check_private(stderr.result(timeout=5), provider)


def text(value):
    return dict(type='text', text=value)


def open_session(rpc, work, uri):
    hello = rpc('initialize', dict(protocolVersion=1, clientCapabilities={}))
    assert type(hello['protocolVersion']) is int and hello['protocolVersion'] == 1
    caps = hello.get('agentCapabilities', {})
    for key in ('audio', 'image', 'embeddedContext'):
        assert caps.get('promptCapabilities', {}).get(key, False) is False
    for key in ('http', 'sse'):
        assert caps.get('mcpCapabilities', {}).get(key, False) is False
    mcp = dict(type='http', name='blocked', url=uri, headers=[])
    rpc('session/new', dict(cwd=str(work), mcpServers=[mcp]), reject=True)
    stdio = dict(name='blocked', command=str(work / 'mcp'), args=[], env=[])
    rpc('session/new', dict(cwd=str(work), mcpServers=[stdio]), reject=True)
    session = rpc('session/new', dict(cwd=str(work), mcpServers=[]))['sessionId']
    assert isinstance(session, str) and session
    rpc('session/prompt', dict(sessionId=session + '-unknown', prompt=[text('wrong session')]), reject=True)
    for block in [dict(type='resource', resource=dict(uri=uri, text='embedded context')),
                  dict(type='image', data='AA==', mimeType='image/png'),
                  dict(type='audio', data='AA==', mimeType='audio/wav')]:
        rpc('session/prompt', dict(sessionId=session, prompt=[text('reject the whole prompt'), block]), reject=True)
    return session


def exercise(directory, port, provider, _clean, remaining):
    admin = None

    def api(path, body=None, status=200, *, method=None, token=None):
        headers = {'Content-Type': 'application/json'}
        if token:
            headers['x-jewel-gateway-token'] = token
        elif admin:
            headers['Authorization'] = 'Bearer ' + admin
        with closing(HTTPConnection(gateway.HOST, port, timeout=remaining(10))) as client:
            client.request(method or ('GET' if body is None else 'POST'), '/api/v1/' + path,
                           None if body is None else json.dumps(body).encode(), headers)
            with client.getresponse() as response:
                raw = response.read()
                assert response.status == status, (path, response.status, status)
                check_private(raw, provider)
                if path.endswith(('/usage', '/tokens', '/chat')):
                    assert 'no-store' in response.headers['Cache-Control']
                return json.loads(raw) if raw else None

    work = directory / 'editor'
    work.mkdir()
    origin = f'http://{gateway.HOST}:{port}'
    upstream = f'http://{gateway.HOST}:{provider.server_port}'
    # A dereference hits the same counting fixture. Also detect forwarding the URI or display metadata.
    marker = secrets.token_hex(16)
    uri = upstream + '/' + marker
    provider.credentials.append(marker)
    with provider.expect():
        bootstrap = (directory / 'bootstrap-admin.txt').read_text(encoding='utf8').splitlines()
        admin = api('auth/login', dict(line.split('=', 1) for line in bootstrap))['token']
        provider.credentials.append(admin)
        api('auth/change-password', dict(username='admin', password=secrets.token_hex(24)))
        api('repositories', dict(owner='admin', name='demo'), 201)
        model = api('models', dict(name='coder', model=gateway.MODEL, protocol=gateway.PROTOCOL,
                                   scope='repository:admin/demo', api_key=gateway.KEY,
                                   base_url=upstream + '/prefix/v1/'), 201)
        path = 'models/' + model['id']
        bindings = 'repositories/admin/demo/models'
        coder = dict(role='coder', model_id=model['id'], model=gateway.MODEL,
                     protocol=gateway.PROTOCOL, harness='jewel-native@1')
        api(bindings, dict(expected_revision=api(bindings)['revision'], items=[coder]), method='PUT')
        task = api('tasks', dict(owner='admin', repository='demo', title='Review a function'), 201)
        run = api(f"tasks/{task['id']}/runs", {}, 201)
        run_id = run['id']
        assert run['state'] == 'Created'
        assert api(f'runs/{run_id}/models') == dict(run_id=run_id, items=[coder])
        assert api(path + '/usage')['items'] == []

    def check_usage(count):
        expected = dict(model_id=model['id'], run_id=run_id, requests=count,
                        input_tokens=gateway.USAGE['input_tokens'] * count,
                        output_tokens=gateway.USAGE['output_tokens'] * count)
        assert api(path + '/usage')['items'] == [expected]

    def issue(budget):
        receipt = api(path + '/tokens', dict(run_id=run_id, ttl_seconds=120, output_budget=budget), 201)
        assert receipt['model'] == gateway.MODEL and receipt['token']
        provider.credentials.append(receipt['token'])
        env = dict(JEWEL_ACP_ORIGIN=origin, JEWEL_ACP_MODEL_ID=model['id'],
                   JEWEL_ACP_RUN_ID=run_id, JEWEL_ACP_TOKEN=receipt['token'])
        return receipt, editor(env, provider, remaining)

    def ask(rpc, session, history, question, answer, *, link=None):
        prompt = [text(question)]
        if link:
            prompt.append(dict(type='resource_link', name=link, uri=uri, description=marker))
        message = gateway.message(dict(type='output_text', text=answer, annotations=[]))
        with provider.expect(gateway.reply(message), limit=LIMIT) as sent:
            rpc('session/prompt', dict(sessionId=session, prompt=prompt), answer=answer)
        assert not sent[0].get('tools')
        items = sent[0]['input']
        if items[0]['role'] == 'system':
            items = items[1:]
        assert items[:-1] == history and items[-1]['role'] == 'user'
        content = items[-1]['content']
        assert question in content and (not link or link in content)
        history.extend([items[-1], dict(role='assistant', content=answer)])

    probe = dict(run_id=run_id, max_tokens=LIMIT, messages=[dict(role='user', content='probe')])
    # Each turn reserves 256 and settles at 7. The third fits exactly; the fourth must fail.
    limited, client = issue(LIMIT + 2 * gateway.USAGE['output_tokens'])
    with client as rpc:
        with provider.expect():
            session = open_session(rpc, work, uri)
            assert api(path + '/usage')['items'] == []
        history = []
        ask(rpc, session, history, '这段代码有什么风险？\ndef first(xs): return xs[0]', '空列表会触发 IndexError。')
        check_usage(1)
        ask(rpc, session, history, 'How should I fix it?', 'Return xs[0] if xs else None.', link='helpers.py')
        check_usage(2)
        ask(rpc, session, history, 'Which case needs a test?', 'Pass an empty list and expect None.')
        with provider.expect():
            check_usage(3)
            rpc('session/prompt', dict(sessionId=session, prompt=[text('Over budget')]), reject=True)
            api(path + '/chat', probe, 429, token=limited['token'])
            check_usage(3)

    # Revoke a different, still funded credential in a live session, independently of exhaustion.
    funded, client = issue(2 * LIMIT)
    with client as rpc:
        with provider.expect():
            session = open_session(rpc, work, uri)
        ask(rpc, session, [], 'What does len([]) return?', 'It returns 0.')
        with provider.expect():
            check_usage(4)
            api(f"{path}/tokens/{funded['token_id']}/revoke", status=204, method='POST')
            api(path + '/chat', probe, 401, token=funded['token'])
            rpc('session/prompt', dict(sessionId=session, prompt=[text('Revoked')]), reject=True)
    with provider.expect():
        check_usage(4)
        current = api(f'runs/{run_id}')
        assert current['state'] == run['state'] and current['state_version'] == run['state_version']
        api(f'runs/{run_id}/events')
        audit = api('admin/audit/search', dict(q='gateway.token.'))['items']
        assert [entry['event'] for entry in audit] == ['gateway.token.revoked', 'gateway.token.issued', 'gateway.token.issued']
        assert not any(work.iterdir())


if __name__ == '__main__':
    # Reuse the disposable server, loopback provider, deadline, targeted teardown and log checks.
    gateway.exercise = exercise
    gateway.main()
    print('ACP v1: text, links, follow-ups, Run state, usage, budget, revocation and unsupported inputs OK')
