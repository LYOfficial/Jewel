# SPDX-License-Identifier: GPL-3.0-or-later
"""Linux loopback benchmark. Launch a separate Jewel on empty SQLite for each sample."""
import base64
from concurrent.futures import ThreadPoolExecutor
import hashlib
import http.client
import json
import os
from pathlib import Path
import secrets
import socket
import subprocess
import tempfile
import threading
from time import monotonic, sleep
from urllib.error import URLError
from urllib.request import Request, urlopen


def elapsed(start):
    return round((monotonic() - start) * 1000, 1)


def parallel(count, work):
    barrier = threading.Barrier(count, timeout=30)

    def timed(i):
        barrier.wait()
        start = monotonic()
        result = work(i)
        return elapsed(start), result

    with ThreadPoolExecutor(count) as pool:
        samples = list(pool.map(timed, range(count)))
    times = sorted(sample[0] for sample in samples)
    print(f'{work.__name__}: {count}/{count} p50={times[count // 2 - 1]} ms '
          f'p95={times[count * 95 // 100 - 1]} ms max={times[-1]} ms', flush=True)
    return [sample[1] for sample in samples]


def exercise(root, base, port):
    credentials = dict(line.split('=', 1) for line in (root / 'bootstrap-admin.txt').read_text().splitlines())
    headers = {'Content-Type': 'application/json'}

    def api(path, data=None, method=None):
        request = Request(base + '/api/v1/' + path, None if data is None else json.dumps(data).encode(),
                          headers, method=method)
        with urlopen(request, timeout=30) as response:
            return json.loads(response.read() or b'null')

    token = api('auth/login', credentials)['token']
    headers['Authorization'] = 'Bearer ' + token
    api('auth/change-password', dict(username='admin', password=secrets.token_hex(24)))
    api('repositories', dict(owner='admin', name='bench'))
    url = base + '/git/admin/bench.git'
    git_env = dict(os.environ, GIT_TERMINAL_PROMPT='0', GIT_CONFIG_COUNT='1',
                   GIT_CONFIG_KEY_0='http.extraHeader', GIT_CONFIG_VALUE_0='Authorization: Bearer ' + token)

    def git(*args):
        return subprocess.check_output(['git', *args], cwd=root, env=git_env, timeout=90)

    git('init', '-qb', 'main', 'source')
    payload = hashlib.shake_256(b'Jewel clone benchmark').digest(256 * 1024)
    (root / 'source/payload').write_bytes(payload)
    git('-C', 'source', 'add', 'payload')
    git('-C', 'source', '-c', 'user.name=Bench', '-c', 'user.email=bench@example.org', 'commit', '-qm', 'seed')
    git('-C', 'source', 'push', '-q', url, 'main')

    def clone(i):
        name = f'clone{i}'
        git('clone', '-q', url, name)
        assert (root / name / 'payload').read_bytes() == payload

    parallel(100, clone)
    model = api('models', dict(name='offline', model='offline', base_url='http://127.0.0.1:1'))
    api('repositories/admin/bench/models', dict(coder=model['id']), method='PUT')
    task = api('tasks', dict(owner='admin', repository='bench', title='Queue only'))

    def enqueue(_):
        run = api(f"tasks/{task['id']}/runs", {})['id']
        api(f'runs/{run}/dispatch', {})
        return run

    queued = parallel(20, enqueue)
    assert len(set(queued)) == 20
    assert {r['id']: r['state'] for r in api('runs')['items']} == dict.fromkeys(queued, 'Queued')
    # No worker is registered. Produce a separate history through the actual
    # transition endpoint, including its transaction and audit write each time.
    run = api(f"tasks/{task['id']}/runs", {})['id']
    path = f'/api/v1/runs/{run}'
    initial = api(f'runs/{run}/events')['items']
    assert initial[0]['sequence'] == 0 and initial[0]['state'] == 'Created'
    assert len(initial) == 2 and json.loads(initial[1]['message'])['kind'] == 'models.selected'
    client = http.client.HTTPConnection('127.0.0.1', port, timeout=30)
    try:
        for i in range(len(initial), 10_000):
            state = 'Queued' if i % 2 else 'Paused'
            body = json.dumps(dict(state=state, message=f'event {i}'))
            client.request('POST', path + '/transition', body, headers)
            result = client.getresponse()
            assert result.status == 200 and json.load(result)['state'] == state
    finally:
        client.close()
    start = monotonic()
    rows = api(f'runs/{run}/events')['items']
    json_ms = elapsed(start)
    assert len(rows) == 10_000 and rows[:len(initial)] == initial
    assert all(row['sequence'] == i and row['message'] == f'event {i}'
               for i, row in enumerate(rows) if i >= len(initial))
    start = monotonic()
    with urlopen(Request(base + path + '/events/stream', headers=headers), timeout=30) as stream:
        for i, row in enumerate(rows):
            fields = {}
            while True:
                line = stream.readline()
                assert line, 'SSE ended prematurely'
                if not line.strip() and 'data' in fields:
                    break
                key, _, value = line.decode().partition(':')
                fields[key] = value.strip()
            assert int(fields['id']) == i and json.loads(fields['data']) == row
        print(f'10,000 persisted events: JSON={json_ms} ms SSE={elapsed(start)} ms, ordered and identical')


def benchmark(root, proxy):
    binary = os.environ.get('JEWEL_TEST_BINARY', 'target/release/jewel-server')
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = sock.getsockname()[1]
    base = f'http://127.0.0.1:{port}'
    env = {k: v for k, v in os.environ.items() if not k.startswith('JEWEL_')}
    config = root / 'fixture.toml'
    config.write_text('')
    env.update(JEWEL_CONFIG=str(config), JEWEL_DATA_DIR=str(root), JEWEL_HTTP_HOST='127.0.0.1', JEWEL_HTTP_PORT=str(port),
               JEWEL_MASTER_KEY=base64.b64encode(secrets.token_bytes(32)).decode(), JEWEL_PUBLIC_BASE_URL=base,
               JEWEL_PROXY_ENABLED=str(int(proxy)), JEWEL_PROXY_SUFFIXES='app.test',
               JEWEL_PROXY_HTTP='127.0.0.1:0', JEWEL_PROXY_HTTPS='127.0.0.1:0')
    start = monotonic()
    server = subprocess.Popen([binary, 'serve'], env=env, stdout=subprocess.DEVNULL)
    try:
        while True:
            try:
                with urlopen(base + '/readyz', timeout=1) as response:
                    assert json.load(response)['status'] == 'ready'
                    break
            except URLError as exc:
                if server.poll() is not None or elapsed(start) > 15_000:
                    raise RuntimeError('Startup failed') from exc
                sleep(.01)
        startup = elapsed(start)
        sleep(3)  # Include scheduler initialization in the idle RSS sample.
        rss = int(next(line.split()[1] for line in Path(f'/proc/{server.pid}/status').read_text().splitlines()
                       if line.startswith('VmRSS:'))) * 1024
        print(f'proxy={proxy} fresh start={startup} ms idle RSS={rss / 1e6:.2f} MB', flush=True)
        if not proxy:
            exercise(root, base, port)
        assert startup < 3000 and rss < 150_000_000, 'Resource target missed'
    finally:
        server.terminate()
        server.wait(timeout=10)


if __name__ == '__main__':
    for enabled in (True, False):
        with tempfile.TemporaryDirectory() as directory:
            benchmark(Path(directory), enabled)
