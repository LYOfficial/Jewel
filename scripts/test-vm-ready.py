# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline stream contracts for the stock Compose guest and its SSH relay."""
from contextlib import redirect_stderr, redirect_stdout
import io
import unittest

import guest_install_receipts
import vm_ready


PROJECT = 'jewel-install-0123456789abcdef'
HEAD = 'abcde01234' * 4
KEY = 'Key generation through first verified /readyz: 6.31s\n'
LOCAL = 'Local archive load through first verified /readyz: 8.12s (600s target: met)\n'
LOCAL_MISSED = 'Local archive load through first verified /readyz: 600.00s (600s target: missed)\n'
VM = 'VM start through first verified /readyz: '
READY = 'ready, embedded UI, non-root, read-only root and doctor OK'
INSTALL = [
    f'Verified runtime: jewel:verified-{HEAD} sha256:{"a" * 64} linux/amd64 load=1660ms\n',
    KEY, LOCAL,
    'Archive setup: persisted private configuration, pinned image and loopback readiness OK\n',
    f'{PROJECT}: {READY} (5.23s)\n',
    f'Private push verified: main {HEAD}\n',
    f'{PROJECT}-restore: {READY} (5.09s)\n',
    f'Restored {PROJECT}_jewel-data -> {PROJECT}-restore_jewel-data: main {HEAD}, Paused with 3 events\n',
    'Fresh Compose install, private push, offline backup, second-volume restore, migration, login, Git and Run replay OK\n',
]
PREP = 'Guest preparation: 39s (before local archive load)\n'
TAIL = [
    'E2E demo passed (16/16)\n',
    'Demo: 16/16 netem=1 elapsed=218s\n',
    'Cleanup OK: zero guest worker profiles, Jewel tags, containers, custom networks, volumes, '
    'acceptance images, custom builders and leases\n',
    f'Guest result: suite=noble commit={HEAD} phase=complete status=0 elapsed=284s\n',
]
SECRET = 'private-diagnostic-canary'
START_NS = 9_007_199_254_740_993


class Transcript(io.StringIO):
    visible = ''

    def flush(self):
        super().flush()
        self.visible = self.getvalue()


class GuestInstall(unittest.TestCase):
    def test_failure_only_discloses_known_script_locations(self):
        trace = 'Archive installation failed: test-compose-install.py:50 install_runtime.py:139 install_zip.py:152\n'
        for line in (trace, trace.rstrip() + ' ' + SECRET + '\n', trace.replace('install_runtime', SECRET)):
            with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()) as errors:
                self.assertFalse(guest_install_receipts.relay([*INSTALL, line]))
                self.assertEqual(errors.getvalue(), trace if line == trace else '')

    def test_only_stock_receipts_are_flushed_as_they_arrive(self):
        output = Transcript()
        errors = io.StringIO()

        def raw():
            yield f'JEWEL_MASTER_KEY={SECRET}\n'
            yield f'{{"token":"{SECRET}"}}\n'
            yield VM + '1.23s (600s target: met)\n'
            for index, line in enumerate(INSTALL, 1):
                yield line
                self.assertEqual(output.visible, ''.join(INSTALL[:index]))
                yield f'Container {PROJECT}-jewel-1 Started\n'
            yield f'Authorization: Bearer {SECRET}\n'

        with redirect_stdout(output), redirect_stderr(errors):
            self.assertIs(guest_install_receipts.relay(raw()), True)
        self.assertEqual(output.getvalue(), ''.join(INSTALL))
        self.assertEqual(errors.getvalue(), '')

    def reject(self, lines):
        output, errors = io.StringIO(), io.StringIO()
        drained = False

        def raw():
            nonlocal drained
            yield from lines
            yield f'cleanup: {SECRET}\n'
            drained = True

        with redirect_stdout(output), redirect_stderr(errors):
            self.assertIs(guest_install_receipts.relay(raw()), False)
        self.assertTrue(drained)
        self.assertNotIn(SECRET, errors.getvalue())
        for line in output.getvalue().splitlines(keepends=True):
            self.assertIn(line, INSTALL)

    def test_each_receipt_is_required_once_and_in_order(self):
        for i, line in enumerate(INSTALL):
            with self.subTest(missing=i):
                self.reject(INSTALL[:i] + INSTALL[i + 1:])
            with self.subTest(duplicate=i):
                self.reject(INSTALL[:i] + [line] + INSTALL[i:])
            if i:
                with self.subTest(swapped=i):
                    self.reject(INSTALL[:i - 1] + [line, INSTALL[i - 1]] + INSTALL[i + 1:])

    def test_prefix_matches_cannot_publish_diagnostics(self):
        for i, line in enumerate(INSTALL):
            with self.subTest(receipt=i):
                forged = line.rstrip('\n') + ' ' + SECRET + '\n'
                self.reject(INSTALL[:i] + [forged] + INSTALL[i + 1:])

    def test_forged_fields(self):
        for i, old, new in (
            (0, HEAD, HEAD.upper()), (0, 'amd64', 'arm64'), (3, 'OK', SECRET),
            (1, '6.31', '6x31'), (2, '8.12', '8.1'), (2, 'met', SECRET),
            (4, '5.23', SECRET), (5, HEAD, HEAD[:-1]), (6, '-restore', ''),
            (7, '_jewel-data', '_' + SECRET), (7, '3 events', SECRET + ' events'),
        ):
            with self.subTest(receipt=i, field=old):
                self.reject(INSTALL[:i] + [INSTALL[i].replace(old, new)] + INSTALL[i + 1:])

    def test_guest_missed_is_still_a_receipt(self):
        lines = [INSTALL[0], KEY, LOCAL_MISSED, *INSTALL[3:]]
        with redirect_stdout(io.StringIO()) as output:
            self.assertIs(guest_install_receipts.relay(iter(lines)), True)
        self.assertEqual(output.getvalue(), ''.join(lines))


class VMReady(unittest.TestCase):
    def check_timing(self, elapsed_ns, expected, local=LOCAL):
        output = Transcript()
        receipt = VM + expected + '\n'
        current = None
        samples = []

        def clock():
            samples.append(current)
            return START_NS + elapsed_ns

        def ssh():
            nonlocal current
            for current in [PREP, KEY, local, *INSTALL[3:], *TAIL]:
                yield current
                if current == KEY:
                    self.assertNotIn(VM, output.getvalue())
                if current == local:
                    self.assertEqual(output.visible, PREP + KEY + local + receipt)

        with redirect_stdout(output):
            self.assertIs(vm_ready.relay(ssh(), START_NS, clock), expected.endswith('target: met)'))
        self.assertEqual(samples, [local])
        self.assertEqual(output.getvalue(), ''.join([PREP, KEY, local, receipt, *INSTALL[3:], *TAIL]))

    def test_sample_on_local_receipt_before_restore_demo_and_cleanup(self):
        self.check_timing(54_210_000_000, '54.21s (600s target: met)')

    def test_local_missed_does_not_stop_the_demo(self):
        self.check_timing(646_090_000_000, '646.09s (600s target: missed)', LOCAL_MISSED)

    def test_target_uses_nanoseconds_before_rounding_and_missed_continues(self):
        for delta, verdict in ((-1, 'met'), (0, 'met'), (1, 'missed')):
            with self.subTest(delta=delta):
                self.check_timing(600_000_000_000 + delta, f'600.00s (600s target: {verdict})')

    def reject(self, timings, *, elapsed_ns=54_210_000_000, already_reported=False):
        lines = iter([PREP, *timings, *INSTALL[3:], *TAIL])
        with redirect_stdout(io.StringIO()) as output, redirect_stderr(io.StringIO()):
            self.assertIs(vm_ready.relay(lines, START_NS, lambda: START_NS + elapsed_ns), False)
        self.assertEqual(list(lines), [])
        self.assertTrue(output.getvalue().endswith(''.join(TAIL)))
        self.assertEqual(output.getvalue().count(VM), int(already_reported))

    def test_missing_reversed_separated_or_repeated_timings(self):
        for timings in ([], [KEY], [LOCAL], [LOCAL, KEY], [KEY, PREP, LOCAL], [KEY, KEY, LOCAL]):
            with self.subTest(timings=timings):
                self.reject(timings)
        for extra in ([KEY], [LOCAL], [KEY, LOCAL]):
            with self.subTest(extra=extra):
                self.reject([KEY, LOCAL, *extra], already_reported=True)

    def test_lookalikes_cannot_trigger_the_host_clock_receipt(self):
        for timings in (
            ['debug: ' + KEY, LOCAL], [KEY.replace('6.31', '6.3'), LOCAL],
            [KEY, LOCAL.replace('8.12', '8x12')], [KEY, LOCAL.replace('600s', '60s')],
            [KEY, LOCAL.replace('met', 'unknown')], [KEY, LOCAL.rstrip('\n') + ' extra\n'],
        ):
            with self.subTest(timings=timings):
                self.reject(timings)

    def test_clock_regression_still_drains_cleanup(self):
        self.reject([KEY, LOCAL], elapsed_ns=-1)


if __name__ == '__main__':
    unittest.main()
