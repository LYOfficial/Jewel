# SPDX-License-Identifier: GPL-3.0-or-later
"""Start the stock Jewel service in a caller-locked, private Linux directory."""
import base64
from collections.abc import Callable
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import time


COMPOSE = 'docker-compose.yml'
SOURCE = Path(__file__).resolve().parents[1] / COMPOSE
HOST = 'unix:///var/run/docker.sock'
ENV = {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C', 'DOCKER_HOST': HOST}
LOOPBACK = '127.0.0.1'


def _docker(root: Path, *args: str, timeout: int = 15, **settings: str) -> str:
    result = subprocess.run(['docker', *args], cwd=root, env={**ENV, **settings},
                            stdin=subprocess.DEVNULL, capture_output=True, timeout=timeout,
                            text=True, encoding='utf-8')
    if result.returncode != 0:
        raise RuntimeError('Docker command failed')
    return result.stdout.removesuffix('\n')


def _preflight(root: Path, project: str, port: int, image: str) -> None:
    if root.is_symlink() or any(root.iterdir()):
        raise ValueError('Expected an empty installation directory')
    if (os.getenv('DOCKER_HOST', HOST) not in ('', HOST)
            or os.getenv('DOCKER_CONTEXT', '') not in ('', 'default')
            or _docker(root, 'context', 'inspect', '--format', '{{.Endpoints.docker.Host}}') != HOST):
        raise RuntimeError('Expected the default local Docker socket')
    label = 'label=com.docker.compose.project=' + project
    for query in (
        ('ps', '-aq', '--filter', label),
        ('ps', '-aq', '--filter', f'name=^/{project}[-_]jewel[-_][0-9]+$'),
        ('network', 'ls', '-q', '--filter', label),
        ('network', 'ls', '-q', '--filter', f'name=^{project}_default$'),
        ('volume', 'ls', '-q', '--filter', label),
        ('volume', 'ls', '-q', '--filter', f'name=^{project}_jewel-data$'),
        ('image', 'ls', '--quiet', '--no-trunc', image),
    ):
        if _docker(root, *query):
            raise RuntimeError('Existing Docker resources')
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind((LOOPBACK, port))


def _write_env(root: Path, project: str, settings: dict[str, str], key: str) -> None:
    raw = base64.b64decode(key, validate=True)
    if len(raw) != 32 or base64.b64encode(raw).decode('ascii') != key:
        raise ValueError('Invalid master key')
    fd = os.open(root / '.env', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, 'w', encoding='ascii') as config:
        os.fchmod(fd, 0o600)
        config.write(f'COMPOSE_PROJECT_NAME={project}\nCOMPOSE_FILE={COMPOSE}\n')
        for name, value in settings.items():
            config.write(f'{name}={value}\n')
        config.write(f'JEWEL_MASTER_KEY={key}\n')
        config.flush()
        os.fsync(fd)


def _check_compose(root: Path) -> None:
    # Check the installed plugin itself, including vendor builds and backports.
    for command, required in [('run', {'--pull', '--no-deps', '--rm'}),
                              ('up', {'--pull', '--no-build', '--wait', '--wait-timeout'})]:
        help_text = _docker(root, 'compose', command, '--help')
        if not required.issubset(help_text.split()):
            raise RuntimeError('Missing Compose options')


def _verify_container(root: Path, ident: str, image_id: str, port: int) -> None:
    if not re.fullmatch('[0-9a-f]{64}', ident):
        raise RuntimeError('Expected a single container ID')
    record, = json.loads(_docker(root, 'inspect', '--type', 'container', ident))
    state = record['State']
    # The image also exposes 2222/tcp, which must remain unpublished (null).
    published = {name: bindings for name, bindings in record['NetworkSettings']['Ports'].items()
                 if bindings is not None}
    if (record['Id'] != ident or record['Image'] != image_id
            or state['Running'] is not True or state['Status'] != 'running'
            or state['Health']['Status'] != 'healthy'
            or published != {'3000/tcp': [{'HostIp': LOOPBACK, 'HostPort': str(port)}]}):
        raise RuntimeError('Unexpected Jewel container')


def _get(port: int, path: str, limit: int) -> bytes:
    # Direct numeric loopback connection; do not use a proxy or follow redirects.
    connection = HTTPConnection(LOOPBACK, port, timeout=5)
    try:
        connection.request('GET', path)
        with connection.getresponse() as response:
            if response.status != 200:
                raise RuntimeError('Unexpected HTTP status')
            body = response.read(limit + 1)
            if len(body) > limit or response.length:
                raise RuntimeError('Invalid HTTP response size')
            return body
    finally:
        connection.close()


def install(root: Path, project: str, port: int, image: str, image_id: str,
            load: Callable[[], None], report: Callable[[int, int], None]) -> None:
    """Load once after preflight. Leave all created resources in place on failure."""
    if sys.platform != 'linux':
        raise RuntimeError('Installation requires Linux')
    if (not isinstance(project, str) or not re.fullmatch(r'jewel(?:-install-[0-9a-f]{16})?', project)
            or type(port) is not int or not 1024 <= port <= 65535
            or not isinstance(image, str) or not re.fullmatch('jewel:verified-[0-9a-f]{40}', image)
            or not isinstance(image_id, str) or not re.fullmatch('sha256:[0-9a-f]{64}', image_id)
            or not callable(load) or not callable(report)):
        raise ValueError('Invalid Compose installation parameters')

    bind = f'{LOOPBACK}:{port}'
    settings = {'JEWEL_HTTP_BIND': bind, 'JEWEL_PUBLIC_BASE_URL': 'http://' + bind, 'JEWEL_IMAGE': image}
    compose = ('compose', '-p', project, '-f', COMPOSE)
    stage = 'checking the installation directory, local Docker resources and port'
    try:
        _preflight(root, project, port, image)
        stage = 'checking Docker Compose run and up options'
        _check_compose(root)
        stock = SOURCE.read_bytes()
        stage = 'loading the verified image'
        load()
        stage = 'creating the Compose file'
        if any(root.iterdir()):
            raise RuntimeError('Installation directory changed')
        with (root / COMPOSE).open('xb') as target:
            target.write(stock)

        stage = 'generating and saving the master key'
        key_start_ns = time.monotonic_ns()
        _write_env(root, project, settings, _docker(
            root, *compose, 'run', '--rm', '-T', '--no-deps', '--pull', 'never', 'jewel', 'gen-master-key',
            timeout=120, **settings))
        # Subsequent commands use the saved .env, just like later operator starts.
        stage = 'starting Jewel'
        _docker(root, *compose, 'up', '-d', '--no-build', '--pull', 'never', '--wait',
                '--wait-timeout', '60', 'jewel', timeout=120)
        stage = 'checking the running container and published port'
        _verify_container(root, _docker(root, *compose, 'ps', '-q', 'jewel'), image_id, port)
        stage = 'checking /readyz'
        if json.loads(_get(port, '/readyz', 4096)) != {'status': 'ready'}:
            raise RuntimeError('Jewel is not ready')
        ready_ns = time.monotonic_ns()
        stage = 'reporting readiness'
        report(key_start_ns, ready_ns)
        stage = 'checking the Jewel homepage'
        html = _get(port, '/', 2 * 1024**2)
        if b'Jewel' not in html or b'/manifest.webmanifest' not in html:
            raise RuntimeError('Unexpected homepage')
    except (Exception, SystemExit):
        # Raise outside the handler: even the chained exception could carry
        # Docker output, HTTP data or a secret from a callback.
        failure = RuntimeError('Installation failed while ' + stage)
    else:
        return
    raise failure
