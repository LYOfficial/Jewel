# SPDX-License-Identifier: GPL-3.0-or-later
"""Run the exact SSH command against a disposable Linux home only."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile


def exercise(script, home):
    env = dict(os.environ, HOME=str(home))
    target = home / '.ssh/authorized_keys'
    original = b'# operator\ncommand="echo hello world" ssh-ed25519 untouched\r\n# last'
    prefix = 'no-agent-forwarding,no-X11-forwarding,no-pty ssh-ed25519 '
    old, new = [prefix + x * 68 + ' jewel-example' for x in 'AB']

    def run(action, key=new, previous=old, expected=0):
        proc = subprocess.run(['sh', '-c', script], input=f'{action}\n{key}\n{previous}\n'.encode(),
                              env=env, timeout=12, capture_output=True)
        assert proc.returncode == expected and not proc.stdout, (action, proc.returncode, proc.stderr)

    run('install', old, '')
    assert target.read_bytes() == (old + '\n').encode() and target.stat().st_mode & 0o777 == 0o600
    run('undo', old, '')
    assert not target.read_bytes()
    target.write_bytes(original)
    run('install', old, '')
    before = target.read_bytes()
    assert before == original + b'\n' + old.encode() + b'\n'
    run('retire', expected=79)
    assert target.read_bytes() == before
    for extra in [old, old.replace('no-pty', 'restrict'), new + ' changed']:
        modified = before + (extra + '\n').encode()
        target.write_bytes(modified)
        run('stage', expected=79)
        assert target.read_bytes() == modified
    target.write_bytes(before)
    other = home / 'keep'
    os.link(target, other)
    run('stage', expected=79)
    target.unlink()
    target.symlink_to(other)
    run('stage', expected=79)
    assert other.read_bytes() == before
    target.unlink()
    other.rename(target)
    target.chmod(0o666)
    run('stage', expected=79)
    target.chmod(0o600)
    run('stage')
    staged = before + (new + '\n').encode()
    run('stage')
    assert target.read_bytes() == staged
    target.write_bytes(staged + b'# concurrent edit')
    run('retire')
    run('retire')
    run('stage', expected=79)
    assert target.read_bytes() == original + b'\n' + (new + '\n').encode() + b'# concurrent edit'
    # A non-cooperating edit before the final identity check must win.
    shim = home / 'sync'
    shim.write_text('#!/bin/sh\nprintf "\\n# external" >> authorized_keys\n')
    shim.chmod(0o700)
    env['PATH'] = str(home) + ':' + env['PATH']
    before = target.read_bytes()
    run('stage', old, new, expected=79)
    assert target.read_bytes() == before + b'\n# external'
    assert list(target.parent.iterdir()) == [target]
    print('SSH keys: enrollment, replay, duplicate, permissions, link, stale stage and concurrent edit OK')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        exercise(Path(sys.argv[1]).read_text(), Path(tmp))
