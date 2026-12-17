# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise both example TLS frontends with a disposable Jewel on loopback."""
from contextlib import contextmanager
from http.client import HTTPSConnection
import json
import os
from pathlib import Path
import secrets
import socket
import ssl
import subprocess
import tempfile
import time


ROOT = Path(__file__).resolve().parents[1]
HOST = 'jewel.example.org'


def docker(*args, **kwargs):
    return subprocess.check_output(['docker', *args], text=True, timeout=90, **kwargs).strip()


@contextmanager
def container(*args, **kwargs):
    ident = docker('run', '-d', *args, **kwargs)
    try:
        yield ident
    finally:
        docker('rm', '-fv', ident)


def exercise(root, proxy, proxy_args):
    token = secrets.token_hex(32)
    env = dict(os.environ, JEWEL_API_TOKEN=token)
    image = os.environ.get('JEWEL_IMAGE', 'jewel:local')
    # Share a disposable network namespace. Only the TLS listener is published.
    with container('-p', '127.0.0.1::443', '-e', 'JEWEL_API_TOKEN', '-e', 'JEWEL_HTTP_HOST=127.0.0.1',
                   image, env=env) as jewel, container('--network', 'container:' + jewel,
                   '-v', f'{root}/tls:/etc/jewel/tls:ro', *proxy_args):
        port = int(docker('port', jewel, '443/tcp').split(':')[-1])
        context = ssl.create_default_context(cafile=str(root / 'tls/fullchain.pem'))

        def request(path, data=None, status=200):
            conn = HTTPSConnection(HOST, port, context=context, timeout=5)
            conn.sock = context.wrap_socket(socket.create_connection(('127.0.0.1', port), timeout=5),
                                            server_hostname=HOST)
            conn.request('POST' if data is not None else 'GET', path, json.dumps(data) if data is not None else None,
                         {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'})
            reply = conn.getresponse()
            assert reply.status == status, (path, reply.status)
            return reply

        for _ in range(100):
            try:
                with request('/readyz') as response:
                    assert json.load(response)['status'] == 'ready'
                    break
            except (OSError, AssertionError):
                time.sleep(.1)
        else:
            raise TimeoutError(proxy + ' readiness')
        request('/metrics', status=404).close()
        request('/api/v1/repositories', dict(owner='admin', name='demo'), 201).close()
        work = root / proxy
        work.mkdir()
        url = f'https://{HOST}:{port}/git/admin/demo.git'

        def git(*args):
            return subprocess.check_output(['git', '-C', work, '-c', 'http.proxy=', '-c',
                f'http.curloptResolve={HOST}:{port}:127.0.0.1', '-c', 'http.postBuffer=65536', *args],
                env=dict(os.environ, GIT_SSL_CAINFO=str(root / 'tls/fullchain.pem'), GIT_CONFIG_COUNT='1',
                         GIT_CONFIG_KEY_0='http.extraHeader', GIT_CONFIG_VALUE_0='Authorization: Bearer ' + token,
                         GIT_TERMINAL_PROMPT='0'), timeout=30)

        git('init', '-qb', 'main')
        payload = secrets.token_bytes(3 * 1024 * 1024)
        (work / 'large').write_bytes(payload)
        git('add', 'large')
        git('-c', 'user.name=Test', '-c', 'user.email=test@localhost', 'commit', '-qm', 'seed')
        git('push', '-q', url, 'main')
        git('clone', '-q', url, 'copy')
        assert (work / 'copy/large').read_bytes() == payload
        with request('/api/v1/tasks', dict(owner='admin', repository='demo', title='SSE'), 201) as resp:
            task = json.load(resp)['id']
        with request(f'/api/v1/tasks/{task}/runs', {}, 201) as resp:
            run = json.load(resp)['id']
        with request(f'/api/v1/runs/{run}/events/stream') as stream:
            assert stream.headers.get_content_type() == 'text/event-stream'
            assert any(b'"sequence":0' in stream.readline() for _ in range(4))
        print(proxy, 'TLS, readiness, private metrics, 3 MiB chunked push, clone and live SSE OK')


def main(root):
    tls = root / 'tls'
    tls.mkdir()
    subprocess.run(['openssl', 'req', '-x509', '-newkey', 'ec', '-pkeyopt', 'ec_paramgen_curve:prime256v1',
                    '-nodes', '-days', '1', '-subj', '/CN=' + HOST, '-addext', 'subjectAltName=DNS:' + HOST,
                     '-keyout', tls / 'privkey.pem', '-out', tls / 'fullchain.pem'], check=True,
                   stdin=subprocess.DEVNULL, timeout=30)
    caddy = (ROOT / 'deploy/Caddyfile').read_text().replace(HOST + ' {', HOST + ' {\n'
            '\ttls /etc/jewel/tls/fullchain.pem /etc/jewel/tls/privkey.pem')
    (root / 'Caddyfile').write_text(caddy)
    exercise(root, 'caddy', ['-v', f'{root}/Caddyfile:/etc/caddy/Caddyfile:ro', 'caddy:2-alpine'])
    exercise(root, 'nginx', ['-v', f'{ROOT}/deploy/nginx.conf:/etc/nginx/conf.d/default.conf:ro', 'nginx:stable-alpine'])


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        main(Path(tmp))
