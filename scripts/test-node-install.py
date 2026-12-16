# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the exact SSH installation command in a private Linux home."""
import fcntl
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def sha(data):
    return hashlib.sha256(data).hexdigest()


def exercise(script, home):
    env = dict(os.environ, HOME=str(home), PATH=str(home) + ':' + os.environ['PATH'])
    folder = home / '.jewel/bin'
    binary = folder / 'jewel-node'
    old = b'''#!/bin/sh
read -r request
printf '%s\\n' '{"id":1,"result":{"pid":1,"status":"ok"}}'
'''
    backup = folder / ('jewel-node.backup-' + sha(old))

    def install(data, code, previous=old, *, admitted=True):
        expected = sha(previous) if previous else ''
        with subprocess.Popen(['sh', '-c', script], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
            p.stdin.write(f'{sha(data)}\n{expected}\n{len(data)}\n'.encode())
            p.stdin.flush()
            assert p.stdout.readline() == (b'ready\n' if admitted else b'')
            assert p.communicate(data if admitted else None, timeout=40)[0] == b''
            assert p.returncode == code, (p.returncode, code)
        assert not list(folder.glob('.jewel-node.*'))

    # Inject filesystem readings without filling or mounting a volume.
    stat = home / 'stat'
    stat.write_text('''#!/bin/sh
if test "$1" != -f; then exec /usr/bin/stat "$@"; fi
if test -e "$HOME/low"; then echo '262144 4096'; exit; fi
if test -e "$HOME/unknown"; then exit 1; fi
if test -e "$HOME/drop"; then
    for candidate in ./.jewel-node.*/candidate; do
        if test -s "$candidate"; then echo '262143 4096'; exit; fi
    done
fi
echo '262145 4096'
''')
    stat.chmod(0o700)
    for condition in ('unknown', 'low', 'drop'):
        flag = home / condition
        flag.touch()
        install(old, 76, None, admitted=condition == 'drop')
        assert not binary.exists()
        flag.unlink()
    install(old, 0, None)
    original = binary.stat().st_ino
    lock = os.open(folder, os.O_RDONLY)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX)
        install(old + b'# busy', 75, admitted=False)
    finally:
        os.close(lock)
    install(old + b'exit 1\n', 74)
    assert binary.stat().st_ino == original and not backup.exists()
    broken = old + b'if test "$0" = ./jewel-node; then exit 1; fi\n'
    install(broken, 77)
    assert binary.stat().st_ino == original and binary.samefile(backup) and binary.read_bytes() == old
    # A replacement by another writer, even a byte-identical copy, wins.
    changed = old + b'''if test "$0" = ./jewel-node; then
    cp "$0" replacement && mv replacement "$0"
    exit 1
fi
'''
    install(changed, 78)
    assert binary.read_bytes() == changed and backup.read_bytes() == old
    assert not binary.samefile(backup)
    damaged = b'#!/bin/sh\nexit 1\n'
    binary.write_bytes(damaged)
    install(broken, 78, damaged)
    assert binary.read_bytes() == damaged and backup.read_bytes() == old
    print('Node install: reserve before and after upload, busy lock, unhealthy exit, rollback and inode drift OK')


if __name__ == '__main__':
    command = Path(sys.argv[1]).read_text() if len(sys.argv) > 1 else sys.stdin.read()
    with tempfile.TemporaryDirectory() as root:
        exercise(command, Path(root))
