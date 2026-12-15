# SPDX-License-Identifier: GPL-3.0-or-later
"""Install one reviewed service file from the received Git tar and switch releases."""
import hashlib
import os
from pathlib import Path
import re
import signal
import subprocess
import sys
import tarfile
import time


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
    pidfile = state / 'health.pid'
    if pidfile.exists():
        pid = int(pidfile.read_text())
        cmd = Path(f'/proc/{pid}/cmdline')
        if cmd.exists() and str(releases).encode() in cmd.read_bytes():
            os.kill(pid, signal.SIGTERM)
            for _ in range(100):
                if not cmd.exists() or not cmd.read_bytes():
                    break
                time.sleep(.01)
    with (state / 'health.log').open('ab') as log:
        child = subprocess.Popen([sys.executable, '-I', service], start_new_session=True,
                                 stdin=subprocess.DEVNULL, stdout=log, stderr=log)
    pidfile.write_text(str(child.pid))
    (state / 'current').write_text(revision)


if __name__ == '__main__':
    main(sys.argv[1])
