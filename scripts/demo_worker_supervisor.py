# SPDX-License-Identifier: GPL-3.0-or-later
"""On a disposable Linux runner, own and reap the worker suite's entire process tree."""
from contextlib import suppress
import ctypes
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


PR_SET_CHILD_SUBREAPER = 36
CHILDREN = Path('/proc/thread-self/children')


def drain(grace=2, limit=7):
    # Orphans (including helpers in new sessions) become our direct children.
    # ECHILD, not an empty /proc snapshot, proves the tree has disappeared.
    start = time.monotonic()
    forced = False
    while True:
        try:
            pid, _ = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return not forced
        if pid:
            continue
        elapsed = time.monotonic() - start
        if elapsed >= limit:
            return False
        if elapsed >= grace:
            forced = True
            # Single-threaded, SIGCHLD default. Until the next waitpid even
            # children which exit during this snapshot cannot have PIDs reused.
            for item in CHILDREN.read_bytes().split():
                child = int(item)
                if child <= 1:
                    raise RuntimeError('Invalid child PID')
                with suppress(ProcessLookupError):
                    os.kill(child, signal.SIGKILL)
        time.sleep(.05)


def supervise(command):
    if sys.platform != 'linux' or not command or CHILDREN.read_bytes().strip():
        raise RuntimeError('Expected a new Linux supervisor')
    signal.signal(signal.SIGCHLD, signal.SIG_DFL)
    if ctypes.CDLL(None).prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) != 0:
        raise RuntimeError('Could not take ownership of orphaned processes')
    interrupted = False

    def cancel(*_):
        nonlocal interrupted
        interrupted = True

    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, cancel)
    child = subprocess.Popen(command, stdin=subprocess.DEVNULL)
    try:
        while not interrupted:
            try:
                child.wait(timeout=.5)
                break
            except subprocess.TimeoutExpired:
                pass
    finally:
        if child.poll() is None:
            child.terminate()
            try:
                child.wait(timeout=4)
            except subprocess.TimeoutExpired:
                child.kill()
        clean = drain()
    return clean and child.returncode == 0 and not interrupted


if __name__ == '__main__':
    try:
        success = supervise(sys.argv[1:])
    except Exception:
        success = False
    if not success:
        sys.exit('Worker supervision failed: command failure, interruption or incomplete shutdown')
    print('Worker supervision: all descendants exited without forced cleanup')
