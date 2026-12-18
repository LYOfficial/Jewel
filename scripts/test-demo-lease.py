# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise actual Compose and Buildx crash recovery on a disposable runner."""
import os
import secrets
import socket
import subprocess
import sys

import demo_endpoint
import demo_lease as lease


def check_endpoint():
    with socket.socket() as installed:
        installed.bind(('127.0.0.1', 0))
        installed.listen()
        busy = '127.0.0.1:' + str(installed.getsockname()[1])
        selected = demo_endpoint.binding()
        assert selected != busy and selected.startswith('127.0.0.1:')
        assert demo_endpoint.binding('', 'http://' + selected) == selected
        for bind, url in [(busy, ''), (selected, 'http://' + busy), ('0.0.0.0:3000', ''),
                          ('', 'http://example.invalid'), ('', 'http://'), ('', 'http://' + selected + '/other')]:
            try:
                demo_endpoint.binding(bind, url)
            except SystemExit:
                continue
            raise AssertionError('Unsafe demo endpoint accepted')
    print('Demo endpoint: occupied, public and mismatched destinations rejected OK')


def exercise():
    path = lease.begin('e2e')
    project = path.name
    tag = 'jewel:node-' + project.rsplit('-', 1)[1]
    daemon = lease.engine()
    docker = lease.docker
    with subprocess.Popen([sys.executable, '-c', '''
import fcntl, os, sys
fd = os.open(sys.argv[1], os.O_DIRECTORY)
fcntl.flock(fd, fcntl.LOCK_EX)
print('locked', flush=True)
sys.stdin.read()
''', str(path)], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as holder:
        try:
            assert holder.stdout.readline() == b'locked\n'
            docker('buildx', 'create', '--driver', 'docker-container', '--name', project)
            docker('compose', '-f', 'docker-compose.yml', '-p', project, 'create', '--no-build',
                   '--pull', 'never', 'jewel')
            ident = docker('ps', '-aq', '--filter', 'label=com.docker.compose.project=' + project)
            assert ident and '\n' not in ident
            docker('commit', '--change', 'LABEL ' + lease.LABEL + '=' + project, ident, tag)
            volume = project + '_demo-docker'
            docker('volume', 'create', '--label', 'com.docker.compose.project=' + project, volume)
            args = ['-d', '--network', 'none', '--pull', 'never', '--read-only',
                    '--entrypoint', 'sleep', os.environ['JEWEL_IMAGE'], '300']
            helper = docker(*lease.helper(project)[1:], '-v', volume + ':/data', *args)
            other = 'jewel-e2e-' + secrets.token_hex(10)
            unrelated = docker(*lease.helper(other)[1:], '--tmpfs', '/data', *args)
            os.utime(path / 'owner', (1, 1))
            lease.sweep(daemon)
            assert path.is_dir() and docker('inspect', '--format', '{{.Id}}', ident).startswith(ident)
            assert docker('inspect', '--format', '{{.State.Running}}', helper) == 'true'
        finally:
            holder.kill()
            holder.wait(timeout=5)
    try:
        lease.sweep(('different-engine', daemon[1]))
        assert path.is_dir()
        original = docker('inspect', '--format', '{{.Name}}', helper).lstrip('/')
        docker('rename', helper, original + '-changed')
        try:
            lease.sweep(daemon)
        except RuntimeError as error:
            assert str(error) == 'Unexpected helper for ' + project
        else:
            raise AssertionError('replaced helper was not detected')
        assert (path / 'owner').is_file() and docker('inspect', '--format', '{{.State.Running}}', helper) == 'true'
        docker('rename', helper, original)
        lease.sweep(daemon)
        assert docker('inspect', '--format', '{{.State.Running}}', unrelated) == 'true'
        assert not docker('ps', '-aq', '--filter', 'label=' + lease.HELPER + '=' + project)
        assert volume not in docker('volume', 'ls', '-q').splitlines()
    finally:
        docker('rm', '-fv', unrelated)
    assert not path.exists()
    assert not docker('ps', '-aq', '--filter', 'label=com.docker.compose.project=' + project)
    assert not docker('image', 'ls', '-q', tag)
    assert docker('image', 'inspect', '--format', '{{.Id}}', os.environ['JEWEL_IMAGE']).startswith('sha256:')
    print('Demo recovery: live lock, SIGKILL, engine mismatch, Buildx, Compose and exact image cleanup OK')
    print('Demo helpers: replaced name rejected, retry released the volume, unrelated project preserved OK')


if __name__ == '__main__':
    if os.getenv('GITHUB_ACTIONS') != 'true' or os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted':
        raise SystemExit('Only run on a disposable GitHub-hosted runner')
    check_endpoint()
    exercise()
