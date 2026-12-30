# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the exact SSH install and prefix check commands in a private Linux home."""
from contextlib import contextmanager
import ctypes
import errno
import fcntl
import hashlib
import os
from pathlib import Path
import runpy
import select
import struct
import subprocess
import sys
import tempfile
import time


def sha(data):
    return hashlib.sha256(data).hexdigest()


def snapshot(home):
    # Reads may change atime. Include directory timestamps to catch temporary
    # entries and ctime to catch writes or chmod followed by restoration.
    tree = {}
    for path in (home, *home.rglob('*')):
        info = path.lstat()
        content = None
        if path.is_symlink():
            content = os.readlink(path)
        elif path.is_file():
            content = sha(path.read_bytes())
        tree[path.relative_to(home)] = (info.st_dev, info.st_ino, info.st_uid, info.st_gid,
                                       info.st_mode, info.st_nlink, info.st_size,
                                       info.st_mtime_ns, info.st_ctime_ns, content)
    return tree


@contextmanager
def expect_publications(binary, count):
    # Observe each rename onto the live name and rule out an unlink, creation
    # or in-place write during publication and rollback.
    modify, opened, moved_from, moved_to, create, delete = 2, 32, 64, 128, 256, 512
    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    assert fd >= 0, ctypes.get_errno()
    try:
        # Include the health check's open so consecutive renames cannot coalesce.
        mask = modify | opened | moved_from | moved_to | create | delete
        assert libc.inotify_add_watch(fd, os.fsencode(binary.parent), mask) >= 0, ctypes.get_errno()
        yield
        events = os.read(fd, 65536)
    finally:
        os.close(fd)
    header = struct.Struct('=iIII')
    changes = []
    while events:
        _, event, _, length = header.unpack_from(events)
        end = header.size + length
        if event != opened and events[header.size:end].rstrip(b'\0') == os.fsencode(binary.name):
            changes.append(event)
        events = events[end:]
    assert changes == [moved_to] * count, changes


@contextmanager
def busy_node(node):
    # Run the copied inode with a known invocation name. A multicall binary
    # can select a different command when argv[0] is the fixture's filename.
    echo = 'while IFS= read -r line; do printf "%s\\n" "$line" || exit 1; done'
    with subprocess.Popen(['sh', '-c', echo], executable=node, bufsize=0,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            before = b'before replacement\n'
            assert child.stdin.write(before) == len(before)
            deadline = time.monotonic() + 5
            reply = b''
            while len(reply) < len(before):
                ready = select.select([child.stdout], [], [], max(0, deadline - time.monotonic()))[0]
                assert ready, 'busy fixture timed out before replacement'
                chunk = child.stdout.read(len(before) - len(reply))
                assert chunk, ('busy fixture exited before replacement', child.poll())
                reply += chunk
            assert reply == before and child.poll() is None, ('before replacement', reply, child.returncode)
            yield
            after = b'after replacement\n'
            output, errors = child.communicate(after, timeout=5)
            assert child.returncode == 0, ('after replacement', child.returncode)
            assert output == after and not errors, ('after replacement', output, len(errors))
        finally:
            if child.poll() is None:
                child.kill()
                child.communicate(timeout=5)


def exercise_busy_fixture(folder):
    simulate = runpy.run_path(str(Path(__file__).with_name('test-enroll.py')))['simulate_old_node']
    node = folder / 'jewel-node'
    source = folder / 'jewel-node.offline'
    data = Path('/bin/sh').read_bytes() + bytes(1048576)
    assert data.startswith(b'\x7fELF')

    def compose(host, *args, user):
        assert host == 'sshd-worker' and user == 'jewel' and args[:3] == ('python3', '-I', '-c')
        subprocess.run(args, check=True, capture_output=True, timeout=10)

    for offline in (False, True):
        node.write_bytes(data)
        node.chmod(0o700)
        original = node.stat().st_ino
        with node.open('rb') as held, busy_node(node):
            try:
                with node.open('ab'):
                    raise AssertionError('Expected a busy executable')
            except OSError as error:
                assert error.errno == errno.ETXTBSY
            if offline:
                source.symlink_to('missing')
                try:
                    simulate(compose, 'sshd-worker', str(node), sha(data), offline=True)
                except subprocess.CalledProcessError as error:
                    assert b'FileExistsError' in error.stderr
                else:
                    raise AssertionError('Unexpected replacement of existing offline source')
                assert source.is_symlink() and node.stat().st_ino == original
                source.unlink()
            with expect_publications(node, 1):
                simulate(compose, 'sshd-worker', str(node), sha(data), offline=offline)
            assert node.stat().st_ino != original and node.stat().st_mode & 0o7777 == 0o700
            assert node.read_bytes() == data + (b'offline-test' if offline else b'demo')
            assert os.fstat(held.fileno()).st_nlink == 0 and held.read() == data
        if offline:
            assert source.read_bytes() == data and source.stat().st_nlink == 1
            assert source.stat().st_mode & 0o7777 == 0o600
            source.unlink()
        node.unlink()
        assert not list(folder.iterdir())
    print('Node demo fixture: same process replied before and after atomic replacement, offline source protected OK')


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
# Simulate a foreign uid without needing chown in the unprivileged fixture.
if test -e "$HOME/foreign-owner" && test "$3" -ef ./jewel-node.offline; then
    case "$2" in %u*) exec /usr/bin/stat "$1" "4294967294${2#%u}" "$3" ;; esac
fi
if test "$1" != -f; then exec /usr/bin/stat "$@"; fi
if test -e "$HOME/low"; then echo '262144 4096'; exit; fi
if test -e "$HOME/suffix-only"; then echo '262272 4096'; exit; fi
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
    block = 262144
    target = old + b'#' * (block - len(old)) + b'a' * block + b'b' * block

    def create(code, payload=b'', *, prefix=b'', choose=None, competing=False):
        header = f'{sha(target)}\ncreate-v1\n{len(target)}\n'.encode()
        with subprocess.Popen(['sh', '-c', script], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
            p.stdin.write(header)
            p.stdin.flush()
            if prefix:
                assert p.stdout.readline() == f'resume {len(prefix)} {sha(prefix)}\n'.encode()
                if competing:
                    binary.write_bytes(old)
                p.stdin.write(f'{len(prefix) if choose is None else choose}\n'.encode())
                p.stdin.flush()
            if code == 73:
                assert p.communicate(timeout=15)[0] == b''
                assert binary.is_symlink() or binary.read_bytes() == old
            else:
                assert p.stdout.readline() == b'ready\n'
                offset = len(prefix) if choose is None else choose
                assert not binary.exists() and stage.samefile(pin) and stage.read_bytes() == target[:offset]
                count = min((len(target) - offset - 1) // block, len(payload) // block)
                assert p.communicate(payload, timeout=15)[0] == b'.' * count
            assert p.returncode == code, (p.returncode, code)
        if code == 0:
            assert binary.read_bytes() == target and binary.stat().st_mode & 0o7777 == 0o700
            assert binary.stat().st_nlink == 1 and not backup.exists() and not slot.exists() and not pin.exists()
            binary.unlink()

    create(80, target[:block-1])
    assert not binary.exists() and not slot.exists() and not pin.exists()
    create(80, target[:block+17])
    assert stage.samefile(pin) and stage.stat().st_mode & 0o7777 == 0o600
    saved = stage.stat().st_ino
    binary.symlink_to('missing')
    create(73)
    assert binary.is_symlink() and stage.stat().st_ino == saved
    binary.unlink()
    create(73, prefix=target[:block], competing=True)
    assert stage.stat().st_ino == saved and stage.read_bytes() == target[:block+17]
    binary.unlink()
    create(80, target[block:2*block+9], prefix=target[:block])
    assert not binary.exists() and stage.read_bytes() == target[:2*block+9]
    create(0, target[2*block:], prefix=target[:2*block])
    create(80, b'z' * block)
    create(0, target, prefix=b'z' * block, choose=0)
    print('Node install: repeated first-install resume, mismatched prefix reset, concurrent create and symlink refusal OK')
    install(old, 0, None)
    original = binary.stat().st_ino
    install(old, 73, None, admitted=False)
    assert binary.stat().st_ino == original and not slot.exists() and not pin.exists()

    previous_digest = sha(old)

    def header(expected=previous_digest):
        return f'{sha(target)}\nresume-v1:{expected}\n{len(target)}\n'.encode()

    def unchanged():
        assert binary.stat().st_ino == original and binary.read_bytes() == old and not backup.exists()

    def offer(prefix):
        return f'resume {len(prefix)} {sha(prefix)}\n'.encode()

    def refused(request, code, reply=b''):
        result = subprocess.run(['sh', '-c', script], env=env, input=request, stdout=subprocess.PIPE, timeout=15)
        assert result.returncode == code and result.stdout == reply, (result.returncode, result.stdout)
        unchanged()

    def update(code, *, prefix=b'', wire=None):
        offset = 0
        with subprocess.Popen(['sh', '-c', script], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as p:
            p.stdin.write(header())
            p.stdin.flush()
            if prefix:
                assert p.stdout.readline() == offer(prefix)
                if sha(prefix) == sha(target[:len(prefix)]):
                    offset = len(prefix)
                p.stdin.write(f'{offset}\n'.encode())
                p.stdin.flush()
            assert p.stdout.readline() == b'ready\n'
            assert stage.samefile(pin) and stage.read_bytes() == target[:offset]
            receiving_inode = stage.stat().st_ino
            unchanged()
            payload = target[offset:] if wire is None else wire
            dots = min((len(target) - offset - 1) // block, len(payload) // block)
            assert p.communicate(payload, timeout=15)[0] == b'.' * dots
            assert p.returncode == code, (p.returncode, code)
        if code == 0:
            assert binary.read_bytes() == target and binary.stat().st_mode & 0o7777 == 0o700
            assert binary.stat().st_nlink == 1 and backup.stat().st_ino == original and backup.read_bytes() == old
            backup.replace(binary)  # Restore the same inode for the next independent update.
        unchanged()
        if code == 80 and block <= offset + len(payload) < len(target):
            assert slot.stat().st_mode & 0o7777 == 0o700 and not slot.is_symlink()
            assert not stage.is_symlink() and not pin.is_symlink() and stage.samefile(pin)
            assert stage.stat().st_ino == receiving_inode
            assert stage.stat().st_nlink == 2 and stage.stat().st_mode & 0o7777 == 0o600
            assert stage.read_bytes() == target[:offset] + payload
        else:
            assert not os.path.lexists(slot) and not os.path.lexists(pin)

    first = target[:block]

    def exercise_prefix_check():
        command = (Path(__file__).resolve().parents[1] / 'crates/jewel-ssh/src/check-node-prefix.sh').read_text()

        def check(case, prefix=b'', raw=None, installed=old):
            expected = f'{sha(installed)}  jewel-node\n'.encode()
            if prefix:
                expected += f'resume {len(prefix)} {sha(prefix)} {raw}\n'.encode()
            before = snapshot(home)
            result = subprocess.run(['sh', '-c', command], env=env, stdin=subprocess.DEVNULL,
                                    stdout=subprocess.PIPE, timeout=10)
            assert snapshot(home) == before, case
            assert result.returncode == 0 and result.stdout == expected, (case, result.returncode, result.stdout)

        check('no staging slot')
        # Leave a real, acknowledged block plus an unacknowledged tail on disk.
        update(80, wire=target[:262161])
        check('interrupted tail', first, 262161)
        lock = os.open(folder, os.O_RDONLY)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX)
            check('busy directory')
        finally:
            os.close(lock)
        two = target[:2 * block]
        update(80, prefix=first, wire=two[block:])
        check('two complete blocks', two, len(two))
        # The worker reports the actual bytes. Only the controller can compare
        # their digest with the corresponding prefix of the bundled program.
        corrupt = b'x' + first[1:]
        stage.write_bytes(corrupt + b'tail')
        check('corrupt block', corrupt, block + 4)
        stage.write_bytes(first[:-1])
        check('short block')
        stage.write_bytes(two)

        for path, mode in ((slot, 0o755), (stage, 0o644), (stage, 0o700)):
            original_mode = path.stat().st_mode & 0o7777
            path.chmod(mode)
            check(f'{path.name} mode {mode:o}')
            path.chmod(original_mode)
        extra = slot / '.hidden\nfile'
        extra.write_bytes(b'keep')
        check('unexpected entry')
        extra.unlink()
        extra = folder / 'foreign-link'
        os.link(pin, extra)
        check('third hard link')
        extra.unlink()
        for path, other in ((stage, pin), (pin, stage)):
            path.unlink()
            check(f'missing {path.name}')
            # Keep the target's link count valid even if a check follows the symlink.
            os.link(other, extra)
            path.symlink_to(other)
            check(f'symlink {path.name}')
            path.unlink()
            extra.replace(path)
        slot.rename(extra)
        slot.symlink_to(extra)
        check('symlink slot')
        slot.unlink()
        extra.rename(slot)
        # Give each inode two links and identical bytes, modes and ownership.
        stage.unlink()
        os.link(pin, extra)
        stage.write_bytes(two)
        stage.chmod(0o600)
        alias = folder / 'other-link'
        os.link(stage, alias)
        check('different candidate and pin inodes')
        alias.unlink()
        stage.unlink()
        extra.replace(stage)

        # Model a crash on either side of the installer's publication rename.
        saved = slot / 'candidate.old'
        pending = slot / 'candidate.new'
        os.link(binary, saved)
        check('old publication operand')
        stage.chmod(0o700)
        os.link(stage, pending)
        check('pending publication')
        pending.replace(binary)
        check('published candidate inode', installed=two)
        saved.replace(binary)
        stage.chmod(0o600)
        check('restored slot', two, len(two))
        update(0, prefix=two)
        print('Node prefix check: read-only 262161-byte interruption, whole blocks, busy lock and unsafe evidence OK')

    source = folder / 'jewel-node.offline'

    def offline(case, code, data=target, *, expected=previous_digest, size=None, extra=b''):
        if size is None:
            size = len(data)
        request = f'{sha(data)}\noffline-v1:{expected}\n{size}\n'.encode()
        before = snapshot(home)
        result = subprocess.run(['sh', '-c', script], env=env, input=request + extra,
                                stdout=subprocess.PIPE, timeout=15)
        assert result.returncode == code, (case, result.returncode, code)
        assert result.stdout == (b'offline-updated\n' if code == 0 else b''), (case, result.stdout)
        after = snapshot(home)
        # Refusal with an interrupted upload must leave even directory times
        # intact. A fresh staging slot changes its parent's times during cleanup.
        if slot.relative_to(home) not in before:
            del before[folder.relative_to(home)], after[folder.relative_to(home)]
        if code in (0, 77):
            assert not backup.is_symlink() and backup.stat().st_ino == original and backup.read_bytes() == old
            assert backup.stat().st_mode & 0o7777 == 0o700 and backup.stat().st_nlink == (2 if code == 77 else 1)
            del before[binary.relative_to(home)], after[binary.relative_to(home)], after[backup.relative_to(home)]
        assert after == before, case

    def exercise_offline_refusal():
        # Reuse an actual interrupted upload, including its unacknowledged tail.
        assert stage.samefile(pin) and stage.read_bytes() == first + b'wrong tail'
        other = home / source.name
        other.write_bytes(target)
        other.chmod(0o600)
        offline('wrong location', 86)
        source.symlink_to(other)
        offline('symlink', 86)
        source.unlink()
        os.mkfifo(source, 0o600)
        offline('not a regular file', 86)
        source.unlink()
        os.link(other, source)
        offline('second hard link', 86)
        other.unlink()
        for mode in (0o644, 0o700, 0o400):
            source.chmod(mode)
            offline(f'mode {mode:o}', 86)
        source.chmod(0o600)
        # Separate length from digest failures so neither check can mask the other.
        for size in (len(target) - 1, len(target) + 1):
            offline(f'wrong declared length {size}', 86, size=size)
        source.write_bytes(target[:-1] + b'x')
        offline('wrong digest at correct length', 86)
        source.write_bytes(target)
        for name, code in (('foreign-owner', 86), ('suffix-only', 76)):
            flag = home / name
            flag.touch()
            offline(name, code)
            flag.unlink()
        folder.chmod(0o770)
        offline('group-writable bin', 86)
        folder.chmod(0o700)
        offline('missing previous digest', 74, expected='')
        offline('changed installed digest', 75, expected=sha(b'stale'))
        lock = os.open(folder, os.O_RDONLY)
        try:
            fcntl.flock(lock, fcntl.LOCK_EX)
            offline('busy directory', 75)
        finally:
            os.close(lock)
        for extra in (b'\0', b'\n'):
            offline(f'unexpected body {extra!r}', 80, extra=extra)
        foreign = slot / '.foreign'
        foreign.write_bytes(b'keep')
        offline('unsafe staging slot', 78)
        foreign.unlink()
        source.unlink()

    def exercise_offline_update():
        source.write_bytes(target)
        source.chmod(0o600)
        drop = home / 'drop'
        drop.touch()
        offline('reserve after copy', 76)
        drop.unlink()
        unhealthy = old + b'exit 1\n'
        source.write_bytes(unhealthy)
        offline('unhealthy staged program', 74, unhealthy)
        broken = old + b'if test "$0" = ./jewel-node; then exit 1; fi\n'
        source.write_bytes(broken)
        with expect_publications(binary, 2):
            offline('rollback', 77, broken)
        assert binary.samefile(backup) and binary.read_bytes() == old and not binary.is_symlink()
        backup.unlink()
        source.write_bytes(target)
        with expect_publications(binary, 1):
            offline('publish', 0)
        assert binary.read_bytes() == target and not binary.is_symlink()
        assert binary.stat().st_mode & 0o7777 == 0o700 and binary.stat().st_nlink == 1
        backup.replace(binary)
        source.unlink()
        unchanged()
        print('Node offline update: private source, no upload, refusal, backup, rollback and cleanup OK')

    exercise_prefix_check()
    # Only interrupted, opted-in updates with at least one block are retained.
    install(target, 80, wire=first + b'tail')
    unchanged()
    refused(header(''), 74)
    refused(header(sha(b'stale')), 75)
    for broken in (first[:-1], target + b'x', target[:-1] + b'x'):
        update(80, wire=broken)
    update(80, wire=first + b'wrong tail')
    exercise_offline_refusal()
    # Verify ownership before disclosing a prefix. A wrong choice must never
    # advance to ready or consume the existing evidence.
    stage.chmod(0o644)
    refused(header(), 78)
    stage.chmod(0o600)
    extra = folder / 'foreign-link'
    os.link(pin, extra)
    refused(header(), 78)
    assert stage.samefile(extra) and pin.samefile(extra)
    extra.unlink()
    stage.unlink()
    stage.symlink_to(pin)
    refused(header(), 78)
    assert stage.is_symlink() and pin.read_bytes() == first + b'wrong tail'
    stage.unlink()
    os.link(pin, stage)
    # Keep an fd open to distinguish the original inode from a recreated
    # slot, even if the filesystem would immediately recycle its number.
    with stage.open('rb') as saved:
        def preserved():
            assert not stage.is_symlink() and not pin.is_symlink()
            assert stage.samefile(pin) and os.path.samefile(pin, saved.fileno())
            assert stage.stat().st_nlink == 2 and stage.stat().st_mode & 0o7777 == 0o600
            assert stage.read_bytes() == first + b'wrong tail'

        refused(header() + b'524288\n', 80, offer(first))
        preserved()
        refused(f'{sha(target)}\n\n{len(target)}\n'.encode(), 73)
        preserved()
        # The old inode remains allocated during the copy. Space for only
        # the two missing blocks above the 1 GiB floor is insufficient.
        (home / 'suffix-only').touch()
        try:
            refused(header() + f'{block}\n'.encode(), 76, offer(first))
            preserved()
        finally:
            (home / 'suffix-only').unlink()
    # Discard the partial tail twice. Only the newly received intermediate
    # block earns a dot; the last full block still waits for EOF.
    update(80, prefix=first, wire=target[block:2 * block] + b'bad tail')
    update(0, prefix=target[:2 * block])
    corrupt = b'x' + first[1:]
    update(80, wire=corrupt)
    update(0, prefix=corrupt)
    print('Node resume: interrupted tails, unsafe evidence, 73/76 slot preservation, zero restart and publication OK')
    exercise_offline_update()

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
        exercise_busy_fixture(Path(root))
        exercise(command, Path(root))
