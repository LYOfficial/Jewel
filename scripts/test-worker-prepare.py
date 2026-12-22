# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline receipt, capacity and audit checks for native Ubuntu worker preparation."""
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
import hashlib
from io import StringIO
import json
from pathlib import Path
import re
import sqlite3
from tempfile import TemporaryDirectory
import traceback
import unittest
from unittest.mock import MagicMock, Mock, patch

import demo_worker_native
import demo_worker_prepare as m


SERVER, ADMIN, OTHER = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(3))
PIN = 'SHA256:' + 'A' * 43
JAMMY, NOBLE = 'native-jammy', 'native-noble'
FEATURES = ('job_sandbox', 'job_env_pipe', 'agent_sandbox')
MISSING_JAMMY = dict(root=True, prlimit=True, git=True, bwrap=False, python='outdated', release='ubuntu_22_04')
MISSING_NOBLE = dict(MISSING_JAMMY, python='ready', release='ubuntu_24_04')
OLD = dict(MISSING_JAMMY, bwrap=True, bwrap_size=False)
BLOCKED = dict(MISSING_NOBLE, bwrap=True, bwrap_size=True)
# Suite, initial probe, diagnostics, expected sandbox availability.
CASES = (
    (JAMMY, True, MISSING_JAMMY, False),
    (NOBLE, True, MISSING_NOBLE, False),
    (JAMMY, False, OLD, False),
    (NOBLE, False, BLOCKED, False),
    (NOBLE, False, None, True),
)


def receipt(checks, ready, **changes):
    node = dict.fromkeys(FEATURES, int(ready))
    node.update(os='linux', arch='x86_64', job_deadline=1, parallelism=1)
    if checks is not None:
        node['worker_checks'] = checks.copy()
    node.update(changes)
    server = dict(id=SERVER, user='root', role='trusted', status='ready', host_key_confirmed=1,
                  host_key_fingerprint=PIN, last_probe=dict(node=deepcopy(node)))
    return dict(server=server, node=node)


class Probe(unittest.TestCase):
    def test_initial_and_prepared(self):
        for suite, initial, checks, ready in CASES:
            with self.subTest(suite=suite, initial=initial, ready=ready):
                self.assertIs(m.check_probe(suite, receipt(checks, ready), SERVER, PIN, initial=initial), ready)

    def test_pinned_trusted_server_and_saved_probe(self):
        for change in (dict(id=OTHER), dict(user='jewel'), dict(role='worker'), dict(status='pending'),
                       dict(host_key_confirmed=0), dict(host_key_confirmed=True),
                       dict(host_key_confirmed=1.0), dict(host_key_confirmed='1'),
                       dict(host_key_fingerprint='SHA256:' + 'B' * 43),
                       dict(last_probe=dict(node=receipt(None, True, job_deadline=True)['node'])),
                       dict(last_probe=dict(node=receipt(BLOCKED, False)['node']))):
            data = receipt(None, True)
            data['server'].update(change)
            with self.subTest(change=change), self.assertRaises(AssertionError):
                m.check_probe(NOBLE, data, SERVER, PIN)

    def test_platform_and_integer_capabilities(self):
        for suite, initial, checks, ready in CASES:
            changes = [dict(os='darwin'), dict(arch='aarch64')]
            if suite == NOBLE:
                changes.extend(dict(parallelism=x) for x in (None, True, 1.0, 2, 3))
            for key in (*FEATURES, 'job_deadline'):
                expected = 1 if key == 'job_deadline' else int(ready)
                changes.extend({key: value} for value in (1 - expected, bool(expected), float(expected), str(expected)))
            for change in changes:
                data = receipt(checks, ready, **change)
                with self.subTest(suite=suite, initial=initial, ready=ready, change=change), \
                        self.assertRaises(AssertionError):
                    m.check_probe(suite, data, SERVER, PIN, initial=initial)

    def test_diagnostics(self):
        for suite, initial, checks, ready in CASES:
            if ready:
                continue
            changes = [dict(python='ready' if suite == JAMMY else 'outdated'), dict(python=True)]
            changes.extend(dict(release=v) for v in (None, 'debian_12', 'ubuntu', True,
                                                     'ubuntu_24_04' if suite == JAMMY else 'ubuntu_22_04'))
            missing = {k: v for k, v in checks.items() if k != 'release'}
            with self.assertRaises(AssertionError):
                m.check_probe(suite, receipt(missing, False), SERVER, PIN, initial=initial)
            for key, value in checks.items():
                if isinstance(value, bool):
                    changes.extend(({key: not value}, {key: int(value)}))
            if initial:
                changes.extend([dict(bwrap_size=False), dict(bwrap_size=True), dict(bwrap_size=None)])
            for change in changes:
                data = receipt(checks | change, False)
                with self.subTest(suite=suite, initial=initial, change=change), self.assertRaises(AssertionError):
                    m.check_probe(suite, data, SERVER, PIN, initial=initial)

    def test_wrong_phase_or_missing_evidence(self):
        for suite, initial, data in (
            ('unknown', False, receipt(OLD, False)),
            (JAMMY, False, receipt(dict(MISSING_JAMMY, bwrap=True), False)),
            (NOBLE, False, receipt(dict(MISSING_NOBLE, bwrap=True), False)),
            (JAMMY, False, receipt(None, True)), (NOBLE, True, receipt(None, True)),
            (NOBLE, False, receipt(BLOCKED, True)), (NOBLE, False, receipt(None, True, worker_checks=None)),
            (NOBLE, False, receipt(None, False)), (JAMMY, False, receipt(None, False)),
            (JAMMY, True, receipt(OLD, False)), (NOBLE, False, receipt(MISSING_NOBLE, False)),
        ):
            with self.subTest(suite=suite, initial=initial, node=data['node']), self.assertRaises(AssertionError):
                m.check_probe(suite, data, SERVER, PIN, initial=initial)


class GuestResponses(unittest.TestCase):
    def test_job_release_after_inspection(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        state = Path(folder.name)
        root = state / 'jobs/native-1-2'
        root.mkdir(parents=True)
        hold = root / 'hold'
        request = dict(path=str(root), job_deadline=1, job_env_pipe=1)
        secret = '--bind $HOME "literal";\n' + '0' * 64
        output = hashlib.sha256(secret.encode()).hexdigest() + '\n'
        frame = dict(session_id='1', stdout=output, stderr='')

        def path(name):
            if name == '/proc/self/mountinfo':
                return Mock(read_text=lambda: '1 2 0:3 / /')
            self.assertEqual(name, str(root))
            return root

        def check(item, perms):
            if item == hold:
                self.assertEqual(perms, 0o100600)
                item.lstat()

        for mode in ('delayed', 'early-exit', 'missing', 'wrong-argv'):
            with self.subTest(mode=mode):
                hold.unlink(missing_ok=True)
                if mode != 'missing':
                    hold.touch()
                os, clock, rpc, inspect = Mock(), Mock(), Mock(), Mock()
                os.major.return_value, os.minor.return_value = 0, 3
                os.urandom.return_value = bytes(32)
                clock.monotonic.side_effect = [0, 3, 4]
                rpc.side_effect = [dict(session_id='1'), dict(frame, status=0 if mode == 'early-exit' else None),
                                   dict(frame, status=0)]
                inspect.side_effect = AssertionError if mode == 'wrong-argv' else lambda *_: self.assertTrue(hold.is_file())
                scope = dict(os=os, time=clock, re=re, rpc=rpc, hashlib=hashlib, state=state,
                             Path=path, worker_path=check, job='example')
                exec(demo_worker_native._READY, scope)
                scope['check_argv'] = inspect
                if mode == 'delayed':
                    scope['execute'](request)
                    inspect.assert_called_once_with(secret.encode(), root)
                    self.assertFalse(hold.exists())
                else:
                    with self.assertRaises(FileNotFoundError if mode == 'missing' else AssertionError):
                        scope['execute'](request)
                    self.assertEqual(hold.exists(), mode != 'missing')

    def test_failure_stages_and_redaction(self):
        class Text(str):
            pass

        native = demo_worker_native
        self.assertTrue(issubclass(native.GuestFailure, RuntimeError))
        # Keep the expected stages independent of the guest's own allowlists.
        common = ('baseline', 'identity', 'sandbox', 'cleanup')
        all_stages = (*common, 'rpc-policy', 'rpc-affinity', 'rpc-trace-setup', 'rpc-reply', 'rpc-trace-count',
                      'rpc-trace-exec', 'rpc-trace-fork', 'rpc-trace-threads', 'rpc-trace-launch', 'rpc-trace-child',
                      'rpc-trace-cleanup', 'rpc-audit', 'rpc-transition',
                      'rpc-capability', 'reproduce-policy', 'reproduce-affinity', 'reproduce-exit', 'reproduce-pid',
                      'reproduce-audit', 'reproduce-transition', 'reproduce-capability', 'reproduce-stderr',
                      'reproduce-mismatch')
        for suite, ready, outcome, stages in (
            (JAMMY, None, SERVER, ('baseline',)),
            (NOBLE, None, SERVER, ('baseline',)),
            (JAMMY, False, 'size-missing', common),
            (NOBLE, False, 'apparmor-denied', all_stages),
            (NOBLE, True, 'ready', common),
        ):
            def run(reply, suite=suite, ready=ready):
                ssh = Mock(side_effect=[reply])
                if ready is None:
                    return native.baseline(suite, ssh)
                return native.verify(suite, ssh, SERVER, ready)

            success = SERVER if ready is None else f'{SERVER}\n{outcome}'
            with self.subTest(suite=suite, ready=ready, success=True):
                self.assertEqual(run(success), outcome)
            for stage in stages:
                with self.subTest(suite=suite, ready=ready, stage=stage):
                    with self.assertRaises(native.GuestFailure) as raised:
                        run('failed:' + stage)
                    self.assertEqual(raised.exception.stage, stage)

            failure = 'failed:' + stages[-1]
            secret = 'private-guest-output'
            outcomes = ('ready', 'size-missing', 'apparmor-denied')
            for reply in (
                *(f'{SERVER}\n{other}' for other in outcomes if other != outcome),
                f'{OTHER}\n{outcome}', secret,
                *('failed:' + stage for stage in all_stages if stage not in stages), 'failed:' + secret,
                ' ' + failure, failure + '\n', failure + ':' + secret, secret + '\n' + failure,
                SERVER + '\n' + failure, failure + '\n' + failure, failure + '\n' + success,
                success + '\n' + secret, success + '\n' + failure,
                None, failure.encode(), Text(failure), Text(success), OSError(secret), RuntimeError(failure),
                native.GuestFailure(stages[-1]),
            ):
                with self.subTest(suite=suite, ready=ready, reply=reply):
                    output = StringIO()
                    with redirect_stdout(output), redirect_stderr(output), self.assertRaises(RuntimeError) as raised:
                        run(reply)
                    error = raised.exception
                    self.assertNotIsInstance(error, native.GuestFailure)
                    self.assertIsNone(getattr(error, 'stage', None))
                    visible = output.getvalue() + ''.join(traceback.format_exception(error))
                    for raw in (secret, 'failed:', SERVER, OTHER, *all_stages):
                        self.assertNotIn(raw, visible)


class AppArmor(unittest.TestCase):
    def setUp(self):
        scope = dict(re=re, json=json)
        exec(demo_worker_native._APPARMOR, scope)
        self.scope = scope
        self.probe_ids = scope['probe_ids']
        self.denial_reason = scope['denial_reason']
        self.trace_ids = scope['trace_ids']
        self.stage_matches = scope['stage_matches']

    def test_bwrap_info_fd(self):
        self.assertEqual(self.probe_ids(123, b''), (123, None))
        for info in (b'{"child-pid":1234}', b'{\n  "userns": 4026533000,\n  "child-pid": 1234\n}\n'):
            with self.subTest(info=info):
                self.assertEqual(self.probe_ids(123, info), (123, 1234))
        for info in (b' ', b'[]', b'{"userns":1234}', b'{"child-pid":true}', b'{"child-pid":123}',
                     b'{"child-pid":0}', b'{"child-pid":-1}', b'{"child-pid":1234.0}', b'{"child-pid":"1234"}',
                     b'{"child-pid":1234,"child-pid":5678}', b'{"child-pid":1234}\n{}', b'{"child-pid":1234}x'):
            with self.subTest(info=info), self.assertRaises((AssertionError, ValueError)):
                self.probe_ids(123, info)

    def test_denial_attribution(self):
        prefix = b'audit: type=1400 audit(123.123:4): apparmor="DENIED" '
        create = (prefix + b'operation="userns_create" class="namespace" error=-13 profile="unconfined" '
                  b'pid=123 comm="bwrap" requested="userns_create" denied="userns_create" target="unprivileged_userns"')
        capable = (prefix + b'operation="capable" class="cap" profile="unprivileged_userns" pid=1234 comm="bwrap" ')
        net = capable + b'capability=12 capname="net_admin"'
        sys = capable + b'capability=21 capname="sys_admin"'
        parent, pair = (123, None), (123, 1234)
        for message, ids, pid, reason in ((create, parent, 123, 'userns_create'),
                                          (net, pair, 1234, 'net_admin'), (sys, pair, 1234, 'sys_admin')):
            for actual in (123, 1234, 12345):
                record = message.replace(b'pid=%d' % pid, b'pid=%d' % actual)
                for probe in (parent, pair):
                    with self.subTest(record=record, probe=probe):
                        expected = reason if probe == ids and actual == pid else None
                        self.assertEqual(self.denial_reason(record, probe), expected)
            for field in message.split():
                key, sep, _ = field.partition(b'=')
                if not sep:
                    continue
                for replacement in (b'', key + b'="other"'):
                    with self.subTest(reason=reason, field=field, replacement=replacement):
                        self.assertIsNone(self.denial_reason(message.replace(field, replacement), ids))
            for invalid in (message.replace(b'pid=', b'ppid='), message + b' pid=999',
                            message.replace(b'DENIED', b'ALLOWED'), message.replace(b'type=1400', b'type=1300')):
                with self.subTest(invalid=invalid):
                    self.assertIsNone(self.denial_reason(invalid, ids))
        self.assertIsNone(self.denial_reason(create.replace(b'error=-13', b'error=-1'), parent))
        for invalid in (net.replace(b'capability=12', b'capability=21'), sys.replace(b'capability=21', b'capability=12'),
                        capable + b'capability=13 capname="net_raw"'):
            with self.subTest(invalid=invalid):
                self.assertIsNone(self.denial_reason(invalid, pair))

    @staticmethod
    def trace_parts():
        fork = b'  task-42 [001] ...: sched_process_fork: comm=jewel-node pid=42 child_comm=jewel-node child_pid=123\n'
        launch = b''.join(b'  task-123 [000] ...: sched_process_exec: filename=' + exe + b' pid=123 old_pid=123\n'
                          for exe in (b'/usr/bin/prlimit', b'/bin/sh', b'/usr/bin/bwrap'))
        child = b'  bwrap-123 [001] ...: sched_process_fork: comm=bwrap pid=123 child_comm=bwrap child_pid=1234\n'
        return fork, launch, child

    def parse_trace(self, lines, after=None, leader=42):
        count = len(lines.splitlines())
        header = f'# entries-in-buffer/entries-written: {count}/{count}   #P:3\n'.encode()
        return self.trace_ids(header + lines, leader, {41, 42}, {41, 42} if after is None else after)

    def test_trace_ids(self):
        fork, launch, child = self.trace_parts()
        trace = fork + launch + child
        self.assertEqual(self.parse_trace(fork + launch), (123, None))
        self.assertEqual(self.parse_trace(trace), (123, 1234))
        self.assertEqual(self.parse_trace(trace.replace(b'1234', b'9')), (123, 9))
        self.assertEqual(self.parse_trace(trace.replace(b'...:', b'.....          101:')), (123, 1234))
        with self.assertRaises(AssertionError):
            self.parse_trace(trace, leader=41)
        self.assertEqual(self.scope['stage'], 'rpc-trace-launch')
        header = b'# entries-in-buffer/entries-written: 5/5   #P:3\n'
        for invalid in (header.replace(b'5/5', b'5/6') + trace, header + fork + launch, header * 2 + trace,
                        header + trace + b'CPU: 1 [LOST 1 EVENTS]\n', header + trace[:-1]):
            with self.subTest(trace=invalid), self.assertRaises((AssertionError, ValueError)):
                self.trace_ids(invalid, 42, {41, 42}, {41, 42})
            self.assertEqual(self.scope['stage'], 'rpc-trace-count')
        for invalid in (b'', launch + child, fork + child, trace.replace(b'/usr/bin/bwrap', b'/tmp/bwrap'),
                        trace.replace(b'/usr/bin/prlimit', b'/bin/sh'), trace.replace(b'/bin/sh', b'/bin/other'),
                        trace.replace(b'old_pid=123', b'old_pid=124'), trace.replace(b'child_pid=1234', b'child_pid=123'),
                        fork + trace, fork + launch + launch + child, trace + child, child + fork + launch,
                        launch + fork + child, fork + child + launch, trace + fork.replace(b'123', b'987'),
                        trace + child.replace(b'child_pid=1234', b'child_pid=5678'),
                        trace + (fork + launch).replace(b'123', b'456'), trace.replace(b'pid=42', b'pid=99 pid=42'),
                        trace.replace(b'1234', b'2147483648'), trace.replace(b'123', b'2147483648'),
                        trace.replace(b'1234', b'42'), trace.replace(b'1234', b'1'), trace.replace(b'1234', b'01234'),
                        fork + launch + b'  task-123 [001] ...: sched_process_exec: incomplete\n',
                        trace + b'  task-123 [001] ...: unknown: extra\n', trace.replace(b'123', b'0123')):
            with self.subTest(trace=invalid), self.assertRaises((AssertionError, ValueError)):
                self.parse_trace(invalid)

    def test_worker_threads_require_both_creation_and_membership(self):
        fork, launch, child = self.trace_parts()
        trace = fork + launch + child
        thread = fork.replace(b'123', b'987')
        after = {41, 42, 987}
        events = trace.splitlines(keepends=True)
        for i in range(len(events) + 1):
            recorded = b''.join(events[:i] + [thread] + events[i:])
            with self.subTest(position=i):
                self.assertEqual(self.parse_trace(recorded, after), (123, 1234))
                with self.assertRaises(AssertionError):
                    self.parse_trace(recorded)
        other = thread.replace(b'987', b'678').replace(b'pid=42', b'pid=987')
        self.assertEqual(self.parse_trace(thread + other + fork + launch, after | {678}), (123, None))
        for invalid, snapshot in (
            (trace, after), (trace, {42}), (trace, {41, 42, 123}), (trace, {41, 42, 1234}),
            (thread + trace, {41, 42, 678}), (thread * 2 + trace, after), (other + thread + trace, after | {678}),
            (thread + trace.replace(b'pid=42', b'pid=987'), after), (trace + thread.replace(b'pid=42', b'pid=123'), after),
            (thread + trace + launch.replace(b'123', b'987'), after), (thread + trace + child, after),
            (thread + trace + fork.replace(b'123', b'678'), after), (thread + fork + child + launch, after),
        ):
            with self.subTest(trace=invalid, snapshot=snapshot), self.assertRaises(AssertionError):
                self.parse_trace(invalid, snapshot)

    def test_stage_matches(self):
        errors = {
            'userns_create': b'bwrap: Creating new namespace failed: Permission denied\n',
            'net_admin': b'bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n',
            'sys_admin': b'bwrap: Failed to make / slave: Permission denied\n',
        }
        for reason in errors:
            for stage, err in errors.items():
                with self.subTest(reason=reason, stage=stage):
                    self.assertIs(self.stage_matches(reason, err), reason == stage)
            for err in (b'', b'bwrap: Permission denied\n', b'bwrap: unrelated: Operation not permitted\n'):
                with self.subTest(reason=reason, err=err):
                    self.assertIs(self.stage_matches(reason, err), False)

    def test_fresh_kernel_evidence(self):
        header = b'5,201,1250334,-,caller=T77;audit: type=1400 audit(123.123:4): '
        create = (header + b'apparmor="AUDIT" operation="userns_create" class="namespace" '
                  b'info="Userns create - transitioning profile" profile="unconfined" pid=123 comm="bwrap" '
                  b'requested="userns_create" target="unprivileged_userns"\n')
        denied = (header + b'apparmor="DENIED" operation="capable" class="cap" profile="unprivileged_userns" '
                  b'pid=1234 comm="bwrap" capability=12  capname="net_admin"\n')
        noise = denied.replace(b'12  capname="net_admin"', b'8  capname="setpcap"')
        err = b'bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n'

        def check(records, stderr=err):
            os, clock, path = Mock(), Mock(), Mock()
            os.O_RDONLY, os.O_NONBLOCK, os.SEEK_END = 0, 2048, 2
            os.open.return_value = 7
            os.read.side_effect = records
            path.return_value.read_text.side_effect = ['Y', '1']
            clock.monotonic.side_effect = [0] * (1 + len(records)) + [3]
            self.scope.update(os=os, time=clock, Path=path)

            def probe():
                os.lseek.assert_called_once_with(7, 0, 2)
                os.read.assert_not_called()
                return (123, 1234), stderr

            try:
                return self.scope['denial'](probe)
            finally:
                os.close.assert_called_once_with(7)

        self.assertEqual(check([create, noise, denied]), 'net_admin')
        self.assertEqual(check([create, denied], None), 'net_admin')
        for records in ([], [denied], [create], [create, noise], [create.replace(b'pid=123 ', b'pid=999 '), denied],
                        [create, b'13' + denied[1:]], [create, denied[:-1]], [create, denied.replace(b',-,', b',c,')],
                        [create, denied.replace(b'capability=', b'\n capability=')]):
            with self.subTest(records=records), self.assertRaises((SystemExit, AssertionError)):
                check(records)
        with self.assertRaises(AssertionError):
            check([create, denied], b'bwrap: unrelated: Operation not permitted\n')
        self.assertEqual(self.scope['stage'], 'reproduce-stderr')
        for records, failure in (([], 'audit'), ([create, noise], 'capability'), ([denied], 'transition')):
            with self.assertRaises((SystemExit, AssertionError)):
                check(records)
            self.assertEqual(self.scope['stage'], 'reproduce-' + failure)

    def test_listener_affinity(self):
        all_cpus = {0, 1, 2}
        for pid, correct_exe, current, target, accepted in (
            (47, True, all_cpus, {0}, True), (47, True, {0}, all_cpus, True),
            (1, True, all_cpus, {0}, False), (47, False, all_cpus, {0}, False),
            (47, True, {0, 1}, {0}, False), (47, True, all_cpus, {0, 1}, False),
        ):
            expected = all_cpus if target != all_cpus else {0}
            after = {0} if expected == all_cpus else all_cpus
            os = Mock()
            os.path.samefile.return_value = correct_exe
            os.sched_getaffinity.side_effect = [current, target]
            scope = dict(os=os)
            source = demo_worker_native._COMMON
            exec(source[source.index('def listener_affinity'):], scope)
            with self.subTest(pid=pid, current=current, target=target), patch('subprocess.check_output', return_value=str(pid)):
                if accepted:
                    scope['listener_affinity'](expected, after)
                    os.sched_setaffinity.assert_called_once_with(pid, after)
                else:
                    with self.assertRaises(AssertionError):
                        scope['listener_affinity'](expected, after)
                    if not correct_exe or pid <= 1 or current != expected:
                        os.sched_setaffinity.assert_not_called()

    def test_disjoint_probe_cpus_and_matching_reasons(self):
        for mismatch, affinity in ((False, {1}), (True, {1}), (False, {0, 1})):
            os, clock, path, child = Mock(), Mock(), Mock(), Mock()
            child.wait.return_value = 0
            child.stdout.read.return_value = ''
            os.sched_getaffinity.return_value = affinity
            path.return_value.read_text.return_value = '5\n'
            popen = MagicMock()
            popen.return_value.__enter__.return_value = child
            reproduction = MagicMock()
            bwrap = reproduction.Popen.return_value.__enter__.return_value
            bwrap.pid, bwrap.returncode = 124, 1
            bwrap.communicate.return_value = b'{"child-pid":125}', b'bwrap: loopback: Failed RTM_NEWADDR: Operation not permitted\n'
            self.scope.update(os=os, subprocess=reproduction, home='/home', bwrap='/usr/bin/bwrap', uid=100, gid=101)
            boot = Mock()
            boot.read_text.return_value = 'boot\n'
            seen = []

            def denial(probe, mismatch=mismatch, seen=seen, os=os):
                if probe is self.scope['rpc_ids']:
                    os.sched_setaffinity.assert_called_once_with(0, {1})
                    seen.append('rpc')
                    return 'net_admin'
                self.assertIs(probe, self.scope['reproduce'])
                os.sched_getaffinity.return_value = {2}
                ids, err = probe()
                self.assertEqual(ids, (124, 125))
                self.assertTrue(self.stage_matches('net_admin', err))
                os.sched_setaffinity.assert_called_with(0, {2})
                seen.append('reproduce')
                return 'sys_admin' if mismatch else 'net_admin'

            scope = dict(self.scope, os=os, time=clock, Path=path, subprocess=Mock(Popen=popen), ready=False,
                         node='node', rpc=Mock(return_value={'unprivileged': True}), denial=denial,
                         codename='noble', clean=Mock(), boot=boot, expected='boot', print=Mock())
            with self.subTest(mismatch=mismatch, affinity=affinity):
                if affinity != {1} or mismatch:
                    with self.assertRaises(AssertionError):
                        exec(demo_worker_native._VERIFY, scope)
                    self.assertEqual(scope['stage'], 'reproduce-mismatch' if mismatch else 'rpc-affinity')
                    scope['print'].assert_not_called()
                else:
                    exec(demo_worker_native._VERIFY, scope)
                    scope['print'].assert_called_once_with('apparmor-denied')
                self.assertEqual(seen, ['rpc', 'reproduce'] if affinity == {1} else [])
                waits = 2 if affinity == {1} else 1
                self.assertEqual([c.args for c in clock.sleep.call_args_list], [(5.25,)] * waits)
                if affinity == {1}:
                    command, = reproduction.Popen.call_args.args
                    self.assertEqual(command[command.index('--unshare-user'):command.index('--ro-bind')], [
                        '--unshare-user', '--uid', '65534', '--gid', '65534', '--unshare-pid', '--unshare-net',
                        '--unshare-ipc', '--unshare-uts', '--cap-drop', 'ALL', '--die-with-parent', '--new-session', '--clearenv'])


def capacity(ready):
    item = dict(id=SERVER, name='ubuntu-worker', role='trusted', reason='ready' if ready else 'sandbox',
                free_slots=int(ready))
    return dict(workers=0, trusted=int(ready), items=[item])


class Capacity(unittest.TestCase):
    def test_one_trusted_worker(self):
        for ready in (False, True):
            with self.subTest(ready=ready):
                data = capacity(ready)
                m.check_capacity(data, SERVER, ready)
                data['items'][0]['extra'] = 'future diagnostic'
                m.check_capacity(data, SERVER, ready)

    def test_wrong_worker_counts_or_reason(self):
        for ready in (False, True):
            data = capacity(ready)
            item, = data['items']
            changes = [dict(items=[]), dict(items=[item, item]), dict(items=None), dict(items=(item,)),
                       dict(workers=1), dict(trusted=int(not ready))]
            rows = [dict(id=OTHER), dict(name='other'), dict(role='worker'), dict(free_slots=int(not ready)),
                    dict(reason='sandbox' if ready else 'ready')]
            for convert in (bool, float, str):
                changes.extend([dict(workers=convert(0)), dict(trusted=convert(int(ready)))])
                rows.append(dict(free_slots=convert(int(ready))))
            changes.extend(dict(items=[item | row]) for row in rows)
            for change in changes:
                with self.subTest(ready=ready, change=change), self.assertRaises(AssertionError):
                    m.check_capacity(data | change, SERVER, ready)


class Audit(unittest.TestCase):
    def setUp(self):
        folder = TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.path = Path(folder.name) / 'prepare #1.sqlite'
        self.db = sqlite3.connect(self.path, isolation_level=None)
        self.addCleanup(self.db.close)
        self.db.executescript('''
            CREATE TABLE auth_sessions(user_id TEXT);
            CREATE TABLE audit_log(id INTEGER PRIMARY KEY, event TEXT);
        ''')

    def seed(self, ready):
        self.db.execute('DELETE FROM auth_sessions')
        self.db.execute('INSERT INTO auth_sessions VALUES(?)', (ADMIN,))
        self.db.execute('DELETE FROM audit_log')
        stages = ['checking_platform', 'started', 'prepared' if ready else 'sandbox_unavailable']
        events = [dict(event='server.prepare_worker', server_id=SERVER, actor=ADMIN, outcome=s) for s in stages]
        events.insert(1, dict(event='server.probed', server_id=SERVER))
        self.db.executemany('INSERT INTO audit_log(event) VALUES(?)', [(json.dumps(e),) for e in events])

    def test_read_only_audit_for_both_outcomes(self):
        for ready in (False, True):
            with self.subTest(ready=ready):
                self.seed(ready)
                with patch.object(sqlite3, 'connect', wraps=sqlite3.connect) as reader:
                    m.check_audit(self.path, SERVER, ready)
                    reader.assert_called_once_with(self.path.resolve().as_uri() + '?mode=ro', uri=True, timeout=3)
                with self.assertRaises(AssertionError):
                    m.check_audit(self.path, SERVER, not ready)

    def test_order_cardinality_and_identity(self):
        for sql, args in (
            ('DELETE FROM audit_log WHERE id=3', ()),
            ('INSERT INTO audit_log(event) SELECT event FROM audit_log WHERE id=4', ()),
            ('UPDATE audit_log SET id=0 WHERE id=3', ()),
            ("UPDATE audit_log SET event=json_set(event,'$.actor',?) WHERE id=1", (OTHER,)),
            ("UPDATE audit_log SET event=json_set(event,'$.server_id',?) WHERE id=4", (OTHER,)),
            ("UPDATE audit_log SET event=json_set(event,'$.outcome',1) WHERE id=3", ()),
            ('UPDATE auth_sessions SET user_id=?', (OTHER,)),
            ('DELETE FROM auth_sessions', ()),
            ('INSERT INTO auth_sessions VALUES(?)', (OTHER,)),
        ):
            with self.subTest(sql=sql):
                self.seed(True)
                self.db.execute(sql, args)
                with self.assertRaises(AssertionError):
                    m.check_audit(self.path, SERVER, True)


class Flow(unittest.TestCase):
    def test_confirmation_and_repeat_denial_only_when_ready(self):
        for suite, _, checks, ready in CASES[2:]:
            initial = MISSING_JAMMY if suite == JAMMY else MISSING_NOBLE
            final = receipt(checks, ready)
            prefix = 'servers/' + SERVER
            steps = [
                ('servers/identity', 200, dict(fingerprint=PIN)),
                ('servers', 201, dict(id=SERVER, status='pending')),
                (prefix + '/key-rotation', 200, dict(phase='ready', previous=PIN, next=None)),
                (prefix + '/install-node', 200, receipt(initial, False)),
                ('servers/worker-readiness', 200, capacity(False)),
                (prefix + '/prepare-worker', 202, dict(status=200, body=final)),
                (prefix + '/probe', 200, final),
                (prefix + '/node-update', 200, dict(arch='x86_64', installed_sha256='a', bundled_sha256='a')),
            ]
            if ready:
                steps.append((prefix + '/prepare-worker', 409, dict(error='worker_prepare_unavailable')))
            steps.append(('servers/worker-readiness', 200, capacity(ready)))

            def api(path, body=None, status=200, *, steps=steps):
                route, code, response = steps.pop(0)
                self.assertEqual((path, status), (route, code))
                if path.endswith(('/prepare-worker', '/install-node')):
                    self.assertEqual(body, dict(confirm=True))
                return response

            with (self.subTest(suite=suite, ready=ready), patch.object(Path, 'read_text', return_value='test'),
                  patch.object(m, 'check_audit') as audit, patch('builtins.print')):
                self.assertIs(m.prepare(api, suite, Path('demo'), 1234, PIN, 'a'), ready)
                audit.assert_called_once_with(Path('demo/data/jewel.db'), SERVER, ready)
                self.assertFalse(steps)


if __name__ == '__main__':
    unittest.main()
