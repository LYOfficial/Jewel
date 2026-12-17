# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the exact SSH installation command in a private Linux home."""
import fcntl
import hashlib
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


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
    slot = folder / '.jewel-node.stage-v1'
    stage = slot / 'candidate'
    pin = folder / '.jewel-upload-v1'

    def install(data, code, previous=old, *, admitted=True, wire=None):
        expected = sha(previous) if previous else ''
        with subprocess.Popen(['sh', '-c', script], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
            p.stdin.write(f'{sha(data)}\n{expected}\n{len(data)}\n'.encode())
            p.stdin.flush()
            assert p.stdout.readline() == (b'ready\n' if admitted else b'')
            payload = data if wire is None else wire
            replies = p.communicate(payload if admitted else None, timeout=40)[0]
            assert replies == (b'.' * min((len(data) - 1) // 262144, len(payload) // 262144) if admitted else b'')
            assert p.returncode == code, (p.returncode, code)
        if admitted or code == 76:
            assert not slot.exists() and not pin.exists()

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
echo '262400 4096'
''')
    stat.chmod(0o700)
    for condition in ('unknown', 'low', 'drop'):
        flag = home / condition
        flag.touch()
        install(old, 76, None, admitted=condition == 'drop')
        assert not binary.exists()
        flag.unlink()
    for broken in (old[:-1], old + b'x', b'x' * len(old)):
        install(old, 80, None, wire=broken)
        assert not binary.exists()
    # Verify prefix acknowledgements and exact EOF on block boundaries. Keep
    # stdin open until each response to detect a buffered/deadlocked receiver.
    for length in (262144, 262145, 524288, 524289):
        data = old + b'#' * (length - len(old))
        for broken in (data[:262143], data[:-1], data + b'x', b'x' * length):
            install(data, 80, None, wire=broken)
            assert not binary.exists()
        with subprocess.Popen(['sh', '-c', script], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
            p.stdin.write(f'{sha(data)}\n\n{length}\n'.encode())
            p.stdin.flush()
            assert p.stdout.readline() == b'ready\n'
            while len(data) > 262144:
                p.stdin.write(data[:262144])
                p.stdin.flush()
                assert p.stdout.read(1) == b'.'
                data = data[262144:]
            assert p.communicate(data, timeout=15)[0] == b'' and p.returncode == 0
        assert binary.stat().st_size == length and not slot.exists() and not pin.exists()
        binary.unlink()
    print('Node install: received block acknowledgements, exact boundaries and interrupted tails OK')
    # Shorten only the inner deadline. Leave the pipe open after a complete
    # block, both while awaiting the next block and while awaiting final EOF.
    timer = home / 'timeout'
    timer.write_text('''#!/bin/sh
if test "$1" = --foreground && test "$4" = 180; then
    shift 4
    exec /usr/bin/timeout --foreground -k 2 2 "$@"
fi
exec /usr/bin/timeout "$@"
''')
    timer.chmod(0o700)
    for length in (262145, 524289):
        with subprocess.Popen(['sh', '-c', script], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
            p.stdin.write(f'{sha(old)}\n\n{length}\n'.encode())
            p.stdin.flush()
            assert p.stdout.readline() == b'ready\n'
            p.stdin.write(b'a' * min(length, 262145))
            p.stdin.flush()
            assert p.stdout.read(1) == b'.'
            assert p.wait(timeout=10) == 80
            assert not binary.exists() and not slot.exists() and not pin.exists()
    timer.unlink()
    print('Node install: stalled next block and missing final EOF release the lock and staging slot OK')
    install(old, 0, None)
    original = binary.stat().st_ino
    install(old, 73, None, admitted=False)
    assert binary.stat().st_ino == original and not slot.exists() and not pin.exists()
    # Kill the installer during a real upload. Its writer inherits the lock
    # until the SSH input closes, even after the shell has been killed.
    data = old + b'#' * 65536
    with subprocess.Popen(['sh', '-c', script], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          start_new_session=True) as p:
        try:
            p.stdin.write(f'{sha(data)}\n{sha(old)}\n{len(data)}\n'.encode())
            p.stdin.flush()
            assert p.stdout.readline() == b'ready\n'
            p.stdin.write(data[:32768])
            p.stdin.flush()
            deadline = time.monotonic() + 5
            while stage.stat().st_size == 0:
                assert time.monotonic() < deadline
                time.sleep(.01)
            install(data, 75, admitted=False)
            assert pin.samefile(stage)
        finally:
            p.kill()
            p.wait(timeout=5)
            p.stdin.close()
    subprocess.run(['flock', '-w', '5', str(folder), 'true'], check=True)
    assert stage.samefile(pin) and 0 < stage.stat().st_size < len(data)
    # Do not clean a replaced name, a symlink, or an unmarked legacy directory.
    legacy = folder / '.jewel-node.12345678'
    legacy.mkdir()
    other = legacy / 'candidate'
    other.write_bytes(b'unrelated')
    stage.unlink()
    stage.symlink_to(other)
    install(data, 78, admitted=False)
    assert stage.is_symlink() and other.read_bytes() == b'unrelated'
    stage.unlink()
    stage.write_bytes(pin.read_bytes())
    install(data, 78, admitted=False)
    assert not stage.samefile(pin)
    stage.unlink()
    os.link(pin, stage)
    # Unexpected contents must not consume the ownership evidence. In
    # particular a failed rmdir after unlinking the pin is too late.
    for name in ('notes', '.hidden\nfile', 'candidate.old'):
        extra = slot / name
        extra.write_bytes(b'keep')
        install(data, 78, admitted=False)
        assert extra.read_bytes() == b'keep' and stage.samefile(pin)
        extra.unlink()
    for extra in (legacy / 'link', slot / 'candidate.new', slot / 'candidate.old'):
        os.link(pin, extra)
        install(data, 78, admitted=False)
        assert stage.samefile(pin) and pin.samefile(extra)
        extra.unlink()
    stage.chmod(0o644)
    install(data, 78, admitted=False)
    assert stage.samefile(pin)
    stage.chmod(0o700)
    # An interrupted replacement may still have its two rename operands.
    os.link(binary, slot / 'candidate.old')
    os.link(pin, slot / 'candidate.new')
    (home / 'low').touch()
    install(data, 76, admitted=False)
    (home / 'low').unlink()
    assert other.read_bytes() == b'unrelated' and binary.stat().st_ino == original
    print('Node install: SIGKILL cleanup before admission, live upload, symlink, inode and legacy protection OK')
    print('Node install: unknown entries, foreign hard links, unsafe modes and interrupted rename OK')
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
