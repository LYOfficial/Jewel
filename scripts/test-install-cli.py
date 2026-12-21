# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the documented ZIP command on an otherwise idle disposable Linux runner."""
from hashlib import sha256
from http.client import HTTPConnection
import json
import os
from pathlib import Path
import re
import socket
import stat
import subprocess
import sys
import tempfile
import traceback


ROOT = Path(__file__).resolve().parents[1]
ENV = {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C', 'DOCKER_HOST': 'unix:///var/run/docker.sock'}
PROJECT = 'com.docker.compose.project'


def docker(*args):
    return subprocess.check_output(['docker', *args], cwd=ROOT, env=ENV, timeout=30,
                                   stderr=subprocess.PIPE, text=True).strip()


def empty(tag):
    # A clean runner is a prerequisite for temporarily using the stock project name.
    assert not docker('ps', '-aq')
    assert not docker('volume', 'ls', '-q')
    assert not docker('network', 'ls', '-q', '--filter', 'type=custom')
    assert not docker('image', 'ls', '-q', '--no-trunc', tag)


def free_port():
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        return str(sock.getsockname()[1])


def verify(root, image, port):
    files = []
    for name in ('.env', 'docker-compose.yml'):
        path = root / name
        meta = path.lstat()
        assert stat.S_ISREG(meta.st_mode) and meta.st_uid == os.getuid() and meta.st_nlink == 1
        if name == '.env':
            assert stat.S_IMODE(meta.st_mode) == 0o600
        files.append((meta.st_ino, meta.st_ctime_ns, sha256(path.read_bytes()).digest()))
    record, = json.loads(docker('inspect', '--type', 'container', 'jewel-jewel-1'))
    labels = record['Config']['Labels']
    assert labels[PROJECT] == 'jewel' and labels[PROJECT + '.working_dir'] == str(root)
    assert record['Image'] == image and record['State']['Health']['Status'] == 'healthy'
    assert record['NetworkSettings']['Ports']['3000/tcp'] == [{'HostIp': '127.0.0.1', 'HostPort': port}]
    mount, = [m for m in record['Mounts'] if m['Destination'] == '/data']
    assert mount['Type'] == 'volume' and mount['Name'] == 'jewel_jewel-data'
    for endpoint in ('/readyz', '/'):
        client = HTTPConnection('127.0.0.1', int(port), timeout=5)
        try:
            client.request('GET', endpoint)
            with client.getresponse() as response:
                assert response.status == 200
                body = response.read(2 * 1024**2)
                if endpoint == '/readyz':
                    assert json.loads(body) == {'status': 'ready'}
                else:
                    assert b'Jewel' in body and b'/manifest.webmanifest' in body
        finally:
            client.close()
    return files, record['Id'], record['State']['StartedAt'], mount['Name']


def cleanup(root, image, tag):
    # Never run this against a shared daemon. Even here require exact labels,
    # the private working directory and the original image before removing anything.
    selector = 'label=' + PROJECT + '=jewel'
    for ident in docker('ps', '-aq', '--no-trunc', '--filter', selector).splitlines():
        record, = json.loads(docker('inspect', '--type', 'container', ident))
        labels = record['Config']['Labels']
        assert record['Id'] == ident and record['Image'] == image
        assert labels[PROJECT] == 'jewel' and labels[PROJECT + '.working_dir'] == str(root)
        assert labels['com.docker.compose.service'] == 'jewel'
        docker('rm', '-f', ident)
    for kind, suffix in [('network', 'default'), ('volume', 'jewel-data')]:
        for name in docker(kind, 'ls', '--filter', selector, '--format', '{{.Name}}').splitlines():
            assert name == 'jewel_' + suffix
            resource, = json.loads(docker(kind, 'inspect', name))
            labels = resource['Labels']
            assert labels[PROJECT] == 'jewel' and labels['com.docker.compose.' + kind] == suffix
            docker(kind, 'rm', resource.get('Id') if kind == 'network' else name)
    current = docker('image', 'ls', '-q', '--no-trunc', tag)
    if current:
        assert current == image
        docker('image', 'rm', tag)
    empty(tag)


def main():
    if (not __debug__ or sys.platform != 'linux' or os.geteuid() == 0 or not sys.flags.isolated
            or os.environ.get('GITHUB_ACTIONS') != 'true' or os.environ.get('RUNNER_ENVIRONMENT') != 'github-hosted'
            or os.environ.get('GITHUB_REF') != 'refs/heads/main' or Path(os.environ['GITHUB_WORKSPACE']) != ROOT):
        raise SystemExit('Requires a disposable GitHub-hosted Linux main checkout and python3 -I')
    os.umask(0o077)
    temp = Path(os.environ['RUNNER_TEMP']).resolve(strict=True)
    package, = (temp / 'runtime-zip').iterdir()
    commit = os.environ['GITHUB_SHA']
    outer = os.environ['ZIP_SHA256'].removeprefix('sha256:')
    inner = os.environ['ARCHIVE_SHA256']
    image = (temp / 'verified/image.id').read_text().strip()
    assert re.fullmatch('[0-9a-f]{40}', commit) and re.fullmatch('sha256:[0-9a-f]{64}', image)
    assert all(re.fullmatch('[0-9a-f]{64}', digest) for digest in (outer, inner))
    tag = 'jewel:verified-' + commit
    assert docker('context', 'inspect', '--format', '{{.Endpoints.docker.Host}}') == ENV['DOCKER_HOST']
    empty(tag)
    with tempfile.TemporaryDirectory(dir=temp) as work:
        root = Path(work) / 'live'
        other = Path(work) / 'other'
        for directory in (root, other):
            directory.mkdir(mode=0o700)

        def install(directory, port, refusal=None):
            result = subprocess.run(['/usr/bin/python3', '-I', 'scripts/install_runtime.py', package, directory,
                                     '--commit', commit, '--sha256', inner, '--zip-sha256', outer, '--port', port],
                                    cwd=ROOT, env=ENV, capture_output=True, text=True, timeout=150)
            if refusal:
                assert result.returncode == 1 and result.stderr.startswith('Install stopped: ' + refusal)
                assert not result.stdout
            else:
                assert result.returncode == 0 and f'Jewel is ready at http://127.0.0.1:{port}/' in result.stdout
                assert result.stdout.count('Verified runtime: ') == 1

        port = free_port()
        try:
            install(root, port)
            first = verify(root, image, port)
            install(root, port, 'Installation requires an empty directory')
            install(other, free_port(), 'Installation failed while checking the installation directory')
            assert not any(other.iterdir()) and verify(root, image, port) == first
        finally:
            cleanup(root, image, tag)
    assert not Path(work).exists() and sha256(package.read_bytes()).hexdigest() == outer
    print(f'ZIP installation: {commit} {image} {inner} {outer} ready, repeat and second directory refused, cleanup OK')


if __name__ == '__main__':
    try:
        main()
    except Exception as error:
        frames = [str(f.lineno) for f in traceback.extract_tb(error.__traceback__) if f.filename == __file__]
        sys.exit('ZIP installation failed: ' + type(error).__name__ + ' at ' + ','.join(frames))
