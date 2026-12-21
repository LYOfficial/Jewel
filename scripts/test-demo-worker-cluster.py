# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise worker-suite archive and enrollment gates without Docker or KVM."""
from contextlib import redirect_stderr, redirect_stdout
import gzip
import hmac
import io
import json
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, call, patch

import demo_worker_jobs as compose
import demo_worker_vms as vms
from demo_worker_cluster import digest, enroll, finish_session, runtime
from demo_worker_merge import workflow
from demo_worker_verify import MASK_CANARY, check_logs, read_attempts


SHA = 'a' * 40
ELF = b'\x7fELF\x02\x01' + bytes(12) + b'\x3e\x00'


def pack(files):
    stream = io.BytesIO()
    with tarfile.open(fileobj=stream, mode='w') as tar:
        for name, content in files:
            entry = tarfile.TarInfo(name)
            entry.size = len(content)
            tar.addfile(entry, io.BytesIO(content))
    return stream.getvalue()


def archive(path, fault):
    layers = [pack([('usr/local/bin/jewel', ELF + b'server'), ('../outside', b'skip')]),
              pack([('usr/local/bin/jewel-node', (b'bad' if fault == 'elf' else ELF) + b'node')])]
    if fault == 'duplicate':
        layers.append(pack([('usr/local/bin/jewel-node', ELF + b'other')]))
    if fault == 'missing':
        layers.pop()
    ids = ['sha256:' + digest(layer) for layer in layers]
    if fault == 'diff':
        ids.reverse()
    config = json.dumps(dict(architecture='arm64' if fault == 'platform' else 'amd64', os='linux',
                             rootfs=dict(diff_ids=ids))).encode()
    files = []

    def blob(data):
        name = 'blobs/sha256/' + digest(data)
        files.append((name, data))
        return name

    layers[0] = gzip.compress(layers[0])
    entry = dict(Config=blob(config), RepoTags=['jewel:verified-' + ('0' * 40 if fault == 'tag' else SHA)],
                 Layers=[blob(data) for data in layers])
    if fault == 'blob':
        files[1] = (files[1][0], b'changed')
    files.append(('manifest.json', json.dumps([entry]).encode()))
    (path / 'image.tar.gz').write_bytes(gzip.compress(pack(files)))
    (path / 'image.id').write_text('sha256:' + ('0' * 64 if fault == 'id' else digest(config)))


class Cluster(unittest.TestCase):
    def test_cleanup_continues_after_failure(self):
        for failed in (True, False):
            guests = [Mock() for _ in range(4)]
            guests[0].check_clean.side_effect = TimeoutError('private error')
            api = Mock()
            with patch('demo_worker_cluster.capacity') as capacity, redirect_stderr(io.StringIO()) as errors:
                if failed:
                    finish_session(api, guests, None, True)
                    capacity.assert_not_called()
                else:
                    with self.assertRaises(RuntimeError):
                        finish_session(api, guests, {}, False)
                    capacity.assert_called_once_with(api, {})
            self.assertNotIn('private error', errors.getvalue())
            for guest in guests[:-1]:
                guest.check_clean.assert_called_once_with()
            guests[-1].check_clean.assert_not_called()
            api.assert_called_once_with('auth/logout', {}, 204)

    def test_worker_policy(self):
        shell = shutil.which('dash') or '/bin/sh'
        subprocess.run([shell, '-n'], input=vms._PROVISION.encode(), check=True, timeout=5)
        self.assertIn(vms._NO_SUDO, vms._PROVISION)
        check = '''set -eu
hostname() { echo jewel-ordinary1; }
sudo() {
    test "$LC_ALL:$*" = 'C:-n -l -U jewel' || return 2
    printf '%s\\n' "$report_text"
    return "$status"
}
report_text=$1
status=$2
''' + vms._NO_SUDO
        denial = 'User jewel is not allowed to run sudo on jewel-ordinary1.'
        grant = 'User jewel may run the following commands on jewel-ordinary1:\n    (ALL) ALL'
        for text, status in ((denial, 0), (grant, 0), ('', 0), ('warning\n' + denial, 0),
                             (denial + '\n' + grant, 0), (denial, 1), ('policy error', 1)):
            with self.subTest(report=text, status=status):
                result = subprocess.run([shell, '-c', check, 'test', text, str(status)],
                                        capture_output=True, timeout=5)
                self.assertEqual(result.returncode == 0, text == denial and status == 0)
                self.assertFalse(result.stdout or result.stderr)

    def test_cloud_init_gate(self):
        for phase, expected in [('failed:sudo-policy', 'sudo-policy'), ('disk', 'disk'),
                                ('failed:complete', 'cloud-init'), ('failed:private', 'cloud-init'),
                                ('missing', 'cloud-init'), ('complete\nprivate', 'cloud-init')]:
            with self.subTest(phase=phase), patch.object(vms, '_ssh', return_value=phase) as ssh, \
                    redirect_stderr(io.StringIO()) as log, self.assertRaises(RuntimeError):
                vms._ready(Path('ordinary1'), '127.0.0.2', 2222, 'pin', 0)
            self.assertEqual(log.getvalue(), f'Worker setup failed: ordinary1 phase={expected}\n')
            ssh.assert_called_once()
        with patch.object(vms, '_ssh', side_effect=['complete', '256 wrong']) as ssh, \
                self.assertRaisesRegex(RuntimeError, 'host key'):
            vms._ready(Path('ordinary1'), '127.0.0.2', 2222, 'pin', 0)
        self.assertEqual(ssh.call_count, 2)

    def test_report_only(self):
        ordinary, report = workflow().split('\n  report:\n')
        self.assertNotIn('      - env:', ordinary)
        self.assertNotIn('    secrets:', ordinary)
        self.assertEqual(report.count('          MASK_CANARY: ' + MASK_CANARY + '\n'), 1)
        self.assertEqual(report.count('      REPORT_KEY: ${{ secrets.REPORT_KEY }}\n'), 1)

        secret = 'e' * 64
        revision = 'b' * 40
        proof = f'worker-sandbox-ok report {SHA} {revision}'
        mac = hmac.digest(secret.encode(), proof.encode(), 'sha256').hex()
        output = f'{proof}\ninjected {mac}\nmask [REDACTED]\n'
        for fault in (None, 'mac', 'mask', 'fragment', 'order', 'attempt'):
            with self.subTest(fault=fault):
                content = output.replace(mac, '0' * 64) if fault == 'mac' else output
                if fault == 'mask':
                    content = content.replace('[REDACTED]', MASK_CANARY)
                rows = [dict(job_id='id', sequence=i, stream='stdout', content=part, attempt=1)
                        for i, part in enumerate((content[:-5], content[-5:]))]
                if fault == 'fragment':
                    rows.append(dict(job_id='id', sequence=2, stream='stderr', content=secret[:14], attempt=1))
                if fault == 'order':
                    rows.reverse()
                if fault == 'attempt':
                    rows[-1]['attempt'] = True
                if fault is None:
                    check_logs(rows, 'id', 'report', SHA, revision, secret, 1)
                else:
                    with self.assertRaises(RuntimeError):
                        check_logs(rows, 'id', 'report', SHA, revision, secret, 1)

    def test_log_attempts(self):
        job = dict(id='id', run_id='run', attempts=1, state_version=2, runner_server_id='worker',
                   started_at='2026-01-01 00:00:00', finished_at='2026-01-01 00:00:01')
        assignment = dict(attempt=1, server_id='worker', name='worker-a', role='worker',
                          claimed_at=1767225600, ended_at=1767225601, state='succeeded', cross_region=False)
        request = Mock(return_value=dict(job_id='id', run_id='run', attempts=1, state_version=2, items=[assignment]))
        receipt = read_attempts(request, {'linux': job})
        request.assert_called_once_with('jobs/id/attempts')
        attempt = receipt['linux']['items'][0]['attempt']
        revision = 'b' * 40
        for cluster in (True, False):
            proof = f'worker-sandbox-ok linux {SHA} {revision}\n' if cluster else f'worker-sandbox-ok linux {revision}\n'
            rows = [dict(job_id='id', sequence=i, attempt=1, stream=stream, content=content)
                    for i, (stream, content) in enumerate((('stdout', proof[:10]), ('stderr', 'checkout\n'),
                                                           ('stdout', proof[10:])))]
            if cluster:
                check_logs(rows, 'id', 'linux', SHA, revision, 'e' * 64, attempt)
            else:
                api = Mock(return_value=dict(items=rows))
                compose.check_logs(api, 'id', 'linux', revision, job['attempts'])
                self.assertEqual(api.call_args_list, [call('jobs/id/logs')] * 2)
            for index in range(len(rows)):
                for value in ('missing', None, True, False, 1.0, '1', 0, -1, 2):
                    with self.subTest(cluster=cluster, index=index, value=value):
                        bad = [row.copy() for row in rows]
                        if value == 'missing':
                            del bad[index]['attempt']
                        else:
                            bad[index]['attempt'] = value
                        if cluster:
                            with self.assertRaisesRegex(RuntimeError, 'invalid log attempt'):
                                check_logs(bad, 'id', 'linux', SHA, revision, 'e' * 64, attempt)
                        else:
                            for pages in ([bad, rows], [rows, bad]):
                                api = Mock(side_effect=[dict(items=page) for page in pages])
                                with self.assertRaisesRegex(SystemExit, 'invalid log attempt'):
                                    compose.check_logs(api, 'id', 'linux', revision, job['attempts'])

    def test_release_inputs(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            root = path / 'runtime'
            root.mkdir()
            for fault in ('tag', 'id', 'platform', 'blob', 'diff', 'elf', 'duplicate', 'missing'):
                with self.subTest(fault=fault):
                    archive(path, fault)
                    with self.assertRaises(AssertionError):
                        runtime(SHA, path, root)
                    self.assertFalse(list(root.iterdir()))
            archive(path, None)
            with redirect_stdout(io.StringIO()):
                self.assertEqual(runtime(SHA, path, root), digest(ELF + b'node'))
            self.assertEqual((root / 'jewel').read_bytes(), ELF + b'server')
            self.assertFalse((path / 'outside').exists())

    def test_guest_identity_before_login(self):
        for fault in ('host', 'pin', 'boot_id', 'key', 'identity'):
            with self.subTest(fault=fault):
                guests = [SimpleNamespace(host='127.0.0.' + str(i), port=2000 + i, boot_id=str(i),
                                          key='bootstrap-' + str(i), pin='SHA256:' + str(i) * 43) for i in (2, 3, 4, 5)]
                requested = []

                def api(path, body, requested=requested, guests=guests):
                    requested.append(path)
                    self.assertNotIn('login', body)
                    return dict(fingerprint=guests[1].pin)

                if fault != 'identity':
                    setattr(guests[-1], fault, getattr(guests[0], fault))
                with self.assertRaises(AssertionError):
                    enroll(api, guests, 'b' * 64)
                self.assertEqual(requested, ['servers/identity'] if fault == 'identity' else [])


if __name__ == '__main__':
    unittest.main()
