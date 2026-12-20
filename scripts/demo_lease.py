# SPDX-License-Identifier: GPL-3.0-or-later
"""Recover interrupted Linux acceptance runs on the same Docker daemon."""
import fcntl
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import subprocess
import sys
import time


PROJECT = re.compile(r'jewel-(?:e2e-[0-9a-f]{20}|install-[0-9a-f]{16})')
LABEL = 'io.jewel.acceptance'
HELPER = LABEL + '.helper'
ROOT = Path.home() / '.local/state/jewel/acceptance'


def docker(*args):
    return subprocess.check_output(['docker', *args], timeout=120, text=True).strip()


def engine():
    ident = docker('info', '--format', '{{.ID}}')
    context = docker('context', 'show')
    if not ident or not context:
        raise RuntimeError('Docker daemon ID unavailable')
    return ident, context


def private(path):
    meta = path.lstat()
    if not stat.S_ISDIR(meta.st_mode) or meta.st_uid != os.getuid() or meta.st_mode & 0o077:
        raise RuntimeError('Expected a private acceptance directory')
    return meta.st_dev, meta.st_ino


def record(path, daemon):
    return json.dumps(['jewel-acceptance-v1', path.name, *private(path), *daemon]) + '\n'


def helper(name):
    if not PROJECT.fullmatch(name) or not name.startswith('jewel-e2e-'):
        raise ValueError('Invalid helper project')
    return ['docker', 'run', '--rm', '--label', HELPER + '=' + name,
            '--name', name + '-helper-' + secrets.token_hex(8)]


def remove_helpers(name):
    if not PROJECT.fullmatch(name) or not name.startswith('jewel-e2e-'):
        raise ValueError('Invalid helper project')
    # --rm runs on container exit, not on loss of the client. Stop helpers
    # before releasing any volumes and network namespaces they may share.
    def remaining():
        return docker('ps', '-a', '--no-trunc', '--filter', 'label=' + HELPER + '=' + name,
                      '--format', '{{.ID}} {{.Names}}').splitlines()

    for row in remaining():
        if not re.fullmatch(r'[0-9a-f]{64} ' + name + r'-helper-[0-9a-f]{16}', row):
            raise RuntimeError('Unexpected helper for ' + name)
        try:
            docker('rm', '-fv', row.split()[0])
        except subprocess.CalledProcessError:
            # The helper may have exited and auto-removed itself since ps.
            if row in remaining():
                raise
    if remaining():
        raise RuntimeError('Helpers still active for ' + name)


def remove_project(name):
    # Never use a checkout's current Compose overrides to remove an old volume.
    selector = 'label=com.docker.compose.project=' + name
    containers = docker('ps', '-aq', '--no-trunc', '--filter', selector).splitlines()
    for ident in containers:
        if not re.fullmatch('[0-9a-f]{64}', ident):
            raise RuntimeError('Invalid container ID')
        docker('rm', '-fv', ident)
    for kind, suffixes in [('network', ['default']), ('volume', ['jewel-data', 'demo-engine', 'demo-docker'])]:
        for resource in docker(kind, 'ls', '--filter', selector, '--format', '{{.Name}}').splitlines():
            if resource not in [name + '_' + suffix for suffix in suffixes]:
                raise RuntimeError('Unexpected Compose resource for ' + name)
            docker(kind, 'rm', resource)


def recover(name, daemon):
    if not PROJECT.fullmatch(name):
        raise ValueError('Invalid recovery project')
    if name.startswith('jewel-install-'):
        remove_project(name + '-restore')
        remove_project(name)
        return
    for line in docker('buildx', 'ls', '--format', 'json').splitlines():
        builder = json.loads(line)
        if builder['Name'] == name:
            nodes = builder['Nodes']
            endpoint = docker('context', 'inspect', daemon[1], '--format', '{{.Endpoints.docker.Host}}')
            if (builder['Driver'] != 'docker-container' or len(nodes) != 1
                    or nodes[0]['Endpoint'] not in (daemon[1], endpoint)):
                raise RuntimeError('Unexpected builder endpoint for ' + name)
            docker('buildx', 'rm', name)
    remove_helpers(name)
    remove_project(name)
    remove_images(name)


def remove_images(name):
    if not PROJECT.fullmatch(name) or not name.startswith('jewel-e2e-'):
        raise ValueError('Invalid demo project')
    tags = docker('image', 'ls', '--format', '{{.Repository}}:{{.Tag}}', 'jewel').splitlines()
    for role in ('e2e', 'node'):
        tag = f'jewel:{role}-{name.rsplit("-", 1)[1]}'
        if tag in tags:
            owner = docker('image', 'inspect', '--format', '{{index .Config.Labels "' + LABEL + '"}}', tag)
            if owner != name:
                raise RuntimeError('Refusing to remove a replaced image: ' + tag)
            docker('image', 'rm', tag)


def sweep(daemon):
    for path in ROOT.iterdir():
        if not PROJECT.fullmatch(path.name) or path.is_symlink() or not path.is_dir():
            continue
        marker = path / 'owner'
        try:
            fd = os.open(path, os.O_DIRECTORY | os.O_NOFOLLOW)
        except FileNotFoundError:
            continue
        try:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                continue
            if not path.exists() or not os.path.samestat(os.fstat(fd), path.lstat()):
                continue
            if not marker.exists() or marker.is_symlink():
                continue
            meta = marker.lstat()
            if not stat.S_ISREG(meta.st_mode) or meta.st_nlink != 1 or meta.st_size > 1024:
                continue
            # Give a disconnected client and any in-flight daemon operation time to finish.
            if time.time() - meta.st_mtime < 3600 or marker.read_bytes() != record(path, daemon).encode():
                continue
            print('Recovering interrupted acceptance:', path.name, file=sys.stderr)
            recover(path.name, daemon)
            if (path / 'work').is_symlink():
                raise RuntimeError('Refusing replaced work directory for ' + path.name)
            if (path / 'work').exists():
                shutil.rmtree(path / 'work')
            marker.unlink()
            path.rmdir()
        finally:
            os.close(fd)


def mark(path, daemon):
    with (path / 'owner').open('x') as marker:
        marker.write(record(path, daemon))
        marker.flush()
        os.fsync(marker.fileno())


def begin(kind, keep=False):
    if kind not in ('install', 'e2e'):
        raise ValueError('Invalid acceptance type')
    ROOT.mkdir(mode=0o700, parents=True, exist_ok=True)
    private(ROOT)
    daemon = engine()
    sweep(daemon)
    name = 'jewel-' + kind + '-' + secrets.token_hex(10 if kind == 'e2e' else 8)
    path = ROOT / name
    path.mkdir(mode=0o700)
    if not keep:
        mark(path, daemon)
    (path / 'work').mkdir(mode=0o700)
    return path


if __name__ == '__main__':
    if sys.argv[1:] == ['begin']:
        print(begin('e2e', os.getenv('KEEP_JEWEL_E2E') == '1'))
    elif len(sys.argv) > 2 and sys.argv[1] == 'run':
        os.execvp('docker', [*helper(os.environ['COMPOSE_PROJECT_NAME']), *sys.argv[2:]])
    elif len(sys.argv) == 3 and sys.argv[1] == 'helpers':
        remove_helpers(sys.argv[2])
    elif len(sys.argv) == 3 and sys.argv[1] == 'images':
        remove_images(sys.argv[2])
    elif sys.argv[1:] == ['recover']:
        if ROOT.exists():
            private(ROOT)
            sweep(engine())
    else:
        raise SystemExit('usage: demo_lease.py begin|recover|run ARGS...|helpers PROJECT|images PROJECT')
