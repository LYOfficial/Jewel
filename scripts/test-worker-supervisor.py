# SPDX-License-Identifier: GPL-3.0-or-later
"""Black-box Linux tests for the demo worker supervisor."""

import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time
import unittest


SUPERVISOR = Path(__file__).with_name("demo_worker_supervisor.py")
ARG_MARKER = "private-worker-argument"
ENV_MARKER = "private-worker-environment"


def fixture(mode, record):
    signal.alarm(20)
    pids = [os.getpid()]
    if mode in ("zombie", "leak", "killed-leak"):
        read, write = os.pipe()
        pid = os.fork()
        if not pid:
            signal.alarm(20)  # Alarms are not inherited across fork.
            if mode == "zombie":
                os._exit(0)
            os.setsid()
            signal.signal(signal.SIGTERM, signal.SIG_IGN)
            os.write(write, b"1")
            # On test failure, removing our private directory releases us safely.
            while record.parent.exists():
                time.sleep(0.05)
            os._exit(0)
        os.close(write)
        if mode == "zombie":
            os.waitid(os.P_PID, pid, os.WEXITED | os.WNOWAIT)
        elif os.read(read, 1) != b"1":
            os._exit(3)
        os.close(read)
        pids.append(pid)
    record.write_text(" ".join(map(str, pids)))
    if mode == "interrupted":
        os.kill(os.getppid(), signal.SIGTERM)
    if mode in ("killed", "killed-leak"):
        os.kill(os.getpid(), signal.SIGKILL)
    os._exit(17 if mode == "failure" else 0)


@unittest.skipUnless(sys.platform == "linux", "requires Linux process supervision")
class WorkerSupervisor(unittest.TestCase):
    def check_command(self, mode, success):
        with tempfile.TemporaryDirectory() as tmp, tempfile.TemporaryFile() as log:
            record = Path(tmp) / "pids"
            command = [sys.executable, "-IB", __file__, "--fixture", mode, record]
            # An inherited pipe could hide a leak by delaying EOF until the grandchild exits.
            result = subprocess.run(
                [sys.executable, "-B", SUPERVISOR, *command, ARG_MARKER],
                env={"WORKER_TEST_SECRET": ENV_MARKER, "LD_LIBRARY_PATH": os.getenv("LD_LIBRARY_PATH", "")},
                stdout=log,
                stderr=subprocess.STDOUT,
                start_new_session=True,
                timeout=10,
            )
            log.seek(0)
            output = log.read()
            for marker in (ARG_MARKER, ENV_MARKER):
                self.assertFalse(marker.encode() in output, "private data in output")
            self.assertTrue(record.exists(), "fixture did not reach its intended exit")
            for pid in record.read_text().split():
                self.assertFalse(Path(f"/proc/{pid}").exists(), f"unreaped PID {pid}")
            if success:
                self.assertEqual(result.returncode, 0)
            else:
                self.assertNotEqual(result.returncode, 0)

    def test_exit_status(self):
        for mode in ("success", "failure", "killed", "interrupted"):
            with self.subTest(mode=mode):
                self.check_command(mode, mode == "success")

    def test_already_exited_grandchild(self):
        self.check_command("zombie", True)

    def test_detached_leaks_and_unrelated_process(self):
        outsider = subprocess.Popen(
            [sys.executable, "-I", "-c", "import time; time.sleep(30)"],
            start_new_session=True,
        )
        try:
            for mode in ("leak", "killed-leak"):
                with self.subTest(mode=mode):
                    self.check_command(mode, False)
                    self.assertIsNone(outsider.poll(), "unrelated process terminated")
        finally:
            outsider.kill()
            outsider.wait(timeout=3)


if __name__ == "__main__":
    if sys.argv[1:2] == ["--fixture"]:
        fixture(sys.argv[2], Path(sys.argv[3]))
    else:
        unittest.main()
