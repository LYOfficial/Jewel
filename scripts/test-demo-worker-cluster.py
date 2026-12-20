# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise worker-suite archive and enrollment gates without Docker or KVM."""
from contextlib import redirect_stdout
import gzip
import hmac
import io
import json
from pathlib import Path
import tarfile
import tempfile
from types import SimpleNamespace
import unittest

from demo_worker_cluster import digest, enroll, runtime
from demo_worker_merge import workflow
from demo_worker_verify import MASK_CANARY, check_logs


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
        for fault in (None, 'mac', 'mask', 'fragment', 'order'):
            with self.subTest(fault=fault):
                content = output.replace(mac, '0' * 64) if fault == 'mac' else output
                if fault == 'mask':
                    content = content.replace('[REDACTED]', MASK_CANARY)
                rows = [dict(job_id='id', sequence=i, stream='stdout', content=part)
                        for i, part in enumerate((content[:-5], content[-5:]))]
                if fault == 'fragment':
                    rows.append(dict(job_id='id', sequence=2, stream='stderr', content=secret[:14]))
                if fault == 'order':
                    rows.reverse()
                if fault is None:
                    check_logs(rows, 'id', 'report', SHA, revision, secret)
                else:
                    with self.assertRaises(RuntimeError):
                        check_logs(rows, 'id', 'report', SHA, revision, secret)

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
                                          key='bootstrap-' + str(i), pin='SHA256:' + str(i) * 43) for i in (2, 3, 4)]
                requested = []

                def api(path, body, requested=requested, guests=guests):
                    requested.append(path)
                    self.assertNotIn('login', body)
                    return dict(fingerprint=guests[1].pin)

                if fault != 'identity':
                    setattr(guests[2], fault, getattr(guests[0], fault))
                with self.assertRaises(AssertionError):
                    enroll(api, guests, 'b' * 64)
                self.assertEqual(requested, ['servers/identity'] if fault == 'identity' else [])


if __name__ == '__main__':
    unittest.main()
