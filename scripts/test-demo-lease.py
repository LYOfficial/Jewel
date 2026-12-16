# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise actual Compose and Buildx crash recovery on a disposable runner."""
import os
import subprocess
import sys

import demo_lease as lease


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
            os.utime(path / 'owner', (1, 1))
            lease.sweep(daemon)
            assert path.is_dir() and docker('inspect', '--format', '{{.Id}}', ident).startswith(ident)
        finally:
            holder.kill()
            holder.wait(timeout=5)
    lease.sweep(('different-engine', daemon[1]))
    assert path.is_dir()
    lease.sweep(daemon)
    assert not path.exists()
    assert not docker('ps', '-aq', '--filter', 'label=com.docker.compose.project=' + project)
    assert not docker('image', 'ls', '-q', tag)
    assert docker('image', 'inspect', '--format', '{{.Id}}', os.environ['JEWEL_IMAGE']).startswith('sha256:')
    print('Demo recovery: live lock, SIGKILL, engine mismatch, Buildx, Compose and exact image cleanup OK')


if __name__ == '__main__':
    if os.getenv('GITHUB_ACTIONS') != 'true' or os.getenv('RUNNER_ENVIRONMENT') != 'github-hosted':
        raise SystemExit('Only run on a disposable GitHub-hosted runner')
    exercise()
