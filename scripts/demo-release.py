# SPDX-License-Identifier: GPL-3.0-or-later
"""Install one reviewed service file from the received Git tar and switch releases."""
import hashlib
import os
from pathlib import Path
import re
import select
import signal
import subprocess
import sys
import tarfile


def stop(pidfile, releases):
    if not pidfile.exists():
        return
    pid = int(pidfile.read_text())
    try:
        handle = os.pidfd_open(pid)
    except ProcessLookupError:
        return
    try:
        # The target is also restarted in the proxy scenario. A stale PID
        # must never terminate a different process, even if reused mid-check.
        args = Path(f'/proc/{pid}/cmdline').read_bytes().split(b'\0')
        if len(args) != 4 or args[:2] != [os.fsencode(sys.executable), b'-I'] or not re.fullmatch(
                re.escape(os.fsencode(releases)) + rb'/[a-f0-9]{40}\.py', args[2]):
            return
        exited = select.poll()
        exited.register(handle, select.POLLIN)
        signal.pidfd_send_signal(handle, signal.SIGTERM)
        if not exited.poll(2000):
            raise TimeoutError('previous service did not exit')
    except (FileNotFoundError, ProcessLookupError):
        # Exit can race the /proc read as well as signalling.
        return
    finally:
        os.close(handle)


def start(service, state, revision):
    read, write = os.pipe()
    with os.fdopen(read, 'rb') as ready:
        with os.fdopen(write, 'wb'), (state / 'health.log').open('ab') as log:
            child = subprocess.Popen([sys.executable, '-I', service], start_new_session=True,
                                     stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                                     env=dict(os.environ, DEMO_LISTEN_FD=str(write)), pass_fds=(write,))
        try:
            if not select.select([ready], [], [], 3)[0] or ready.read(1) != b'1' or child.poll() is not None:
                raise RuntimeError('new service did not listen')
            (state / 'health.pid').write_text(str(child.pid))
            (state / 'current').write_text(revision)
        except BaseException:
            child.kill()
            child.wait(timeout=2)
            raise


def main(action):
    state = Path.home() / '.jewel'
    releases = state / 'releases'
    releases.mkdir(exist_ok=True)
    revision = os.environ['JEWEL_REVISION' if action == 'publish' else 'JEWEL_ROLLBACK_REVISION']
    if not re.fullmatch('[a-f0-9]{40}', revision):
        raise ValueError('missing release revision')
    service = releases / (revision + '.py')
    if action == 'publish':
        digest = os.environ['JEWEL_ARCHIVE_SHA256']
        archive = state / 'artifacts' / digest
        if hashlib.sha256(archive.read_bytes()).hexdigest() != digest:
            raise ValueError('archive mismatch')
        with tarfile.open(archive) as tar:
            member = tar.getmember('health.py')
            if tar.pax_headers.get('comment') != revision or not member.isfile():
                raise ValueError('wrong release')
            service.write_bytes(tar.extractfile(member).read())
        # The isolated acceptance test can interrupt its own executor after
        # staging the file, before the active service is touched.
        if (state / 'test-interrupt').exists():
            parent = os.getppid()
            assert Path(f'/proc/{parent}/exe').resolve() == state / 'bin/jewel-node'
            with (state / 'staged').open('a') as log:
                print(revision, file=log)
            os.kill(parent, signal.SIGKILL)
            return
    if not service.is_file():
        raise ValueError('missing release')
    # Distinct statuses reach the node journal even when stderr is withheld.
    try:
        stop(state / 'health.pid', releases)
    except Exception as error:
        raise SystemExit(21) from error
    try:
        start(service, state, revision)
    except Exception as error:
        raise SystemExit(22) from error


if __name__ == '__main__':
    main(sys.argv[1])
