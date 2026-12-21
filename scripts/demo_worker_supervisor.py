# SPDX-License-Identifier: GPL-3.0-or-later
"""On a disposable Linux runner, own and reap the worker suite's entire process tree."""
from contextlib import suppress
import ctypes
from enum import Enum
import os
from pathlib import Path
import signal
import subprocess
import sys
import time


PR_SET_CHILD_SUBREAPER = 36
CHILDREN = Path('/proc/thread-self/children')
# Reserved for boot-install-vm.sh: the suite failed, but waitpid proved ECHILD.
FAILED_DRAINED = 10


class Outcome(Enum):
    SUCCESS = 'command succeeded'
    FAILURE = 'command failed'
    INTERRUPTED = 'interrupted'
    ERROR = 'supervisor error'


class Shutdown(Enum):
    CLEAN = 'all descendants exited'
    FORCED = 'all descendants exited after forced cleanup'
    UNKNOWN = 'descendant shutdown unconfirmed'


def drain(grace=2, limit=7, *, forced=False):
    # Orphans (including helpers in new sessions) become our direct children.
    # ECHILD, not an empty /proc snapshot, proves the tree has disappeared.
    start = time.monotonic()
    while True:
        try:
            pid, _ = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return Shutdown.FORCED if forced else Shutdown.CLEAN
        if pid:
            continue
        elapsed = time.monotonic() - start
        if elapsed >= limit:
            return Shutdown.UNKNOWN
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
    forced = False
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
                forced = True
        shutdown = drain(forced=forced)
    if interrupted:
        return Outcome.INTERRUPTED, shutdown
    if child.returncode != 0:
        return Outcome.FAILURE, shutdown
    return Outcome.SUCCESS, shutdown


def main(command):
    try:
        outcome, shutdown = supervise(command)
    except Exception:
        outcome, shutdown = Outcome.ERROR, Shutdown.UNKNOWN
    if outcome is not Outcome.SUCCESS or shutdown is not Shutdown.CLEAN:
        print(f'Worker supervision failed: {outcome.value}; {shutdown.value}', file=sys.stderr)
        return 1 if shutdown is Shutdown.UNKNOWN else FAILED_DRAINED
    print('Worker supervision: all descendants exited without forced cleanup')
    return 0


if __name__ == '__main__':
    sys.exit(main(sys.argv[1:]))
