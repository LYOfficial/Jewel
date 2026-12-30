# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline tests for scripts/prepare_nodes.py."""
import gzip
import hashlib
import io
import os
from pathlib import Path
import stat
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import prepare_nodes as nodes

REV = 'a' * 40
X86 = 'x86_64'
ARM = 'aarch64'


def binary(arch):
    return b'\x7fELF\x02\x01\x01' + bytes(11) + nodes.ARCHES[arch].to_bytes(2, 'little') + bytes(44)


class Bundle(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.output = self.root / 'nodes'
        self.digests = {}
        for arch in nodes.ARCHES:
            self.package(arch)

    def package(self, arch=ARM, *, revision=REV, data=None, extra=None, skip=None):
        prefix = f'jewel-{arch}-unknown-linux-musl-{REV[:12]}'
        raw = io.BytesIO()
        with tarfile.open(fileobj=raw, mode='w') as tar:
            for name, content in [('REVISION', (revision + '\n').encode()), ('jewel', b'irrelevant'),
                                  ('jewel-node', data if data is not None else binary(arch))]:
                if name != skip:
                    member = tarfile.TarInfo(prefix + '/' + name)
                    member.size = len(content)
                    tar.addfile(member, io.BytesIO(content))
            if extra:
                name, kind = extra
                item = tarfile.TarInfo(prefix + '/' + name)
                item.type = kind
                tar.addfile(item)
        path = self.root / (prefix + '.tar.gz')
        blob = gzip.compress(raw.getvalue())
        self.digests[arch] = hashlib.sha256(blob).hexdigest()
        path.write_bytes(blob)
        return path

    def prepare(self):
        return nodes.prepare(self.root, self.output, REV, self.digests)

    def test_only_fixed_files_manifest_and_no_overwrite(self):
        result = self.prepare()
        expected = {f'jewel-node-{arch}': binary(arch) for arch in nodes.ARCHES}
        expected['REVISION'] = (REV + '\n').encode()
        self.assertEqual(result, ''.join(f'{hashlib.sha256(b).hexdigest()}  {k}\n' for k, b in expected.items()))
        expected['SHA256SUMS'] = result.encode()
        with self.assertRaises(FileExistsError):
            self.prepare()
        self.assertEqual({p.name: p.read_bytes() for p in self.output.iterdir()}, expected)
        if os.name == 'posix':
            self.assertEqual(stat.S_IMODE(self.output.stat().st_mode), 0o700)
            self.assertTrue(all(stat.S_IMODE(p.stat().st_mode) == 0o644 for p in self.output.iterdir()))

    def test_rejects_wrong_digest_short_revision_and_same_prefix_wrong_commit(self):
        for bad in [REV[:12], REV.upper(), REV + '\n', '../' + REV]:
            with self.assertRaises(ValueError):
                nodes.prepare(self.root, self.output, bad, self.digests)
        for digest in ['f' * 64, '0' * 63, self.digests[X86]]:
            with self.subTest(digest=digest), self.assertRaises(ValueError):
                nodes.prepare(self.root, self.output, REV, dict(self.digests, aarch64=digest))
        self.package(revision=REV[:-1] + 'b')
        with self.assertRaisesRegex(ValueError, 'commit'):
            self.prepare()
        self.assertFalse(self.output.exists())

    def test_rejects_corrupt_oversize_wrong_elf_duplicate_paths_and_links(self):
        for change in [dict(data=b''), dict(data=b'not an ELF'), dict(data=binary(X86)),
                       dict(skip='jewel-node'), dict(skip='REVISION'), dict(extra=('REVISION', tarfile.REGTYPE)),
                       dict(extra=('jewel-node', tarfile.REGTYPE)), dict(extra=('../escape', tarfile.REGTYPE)),
                       dict(extra=('sub\\file', tarfile.REGTYPE)), dict(extra=('alias', tarfile.SYMTYPE)),
                       dict(extra=('alias', tarfile.LNKTYPE)), dict(extra=('device', tarfile.FIFOTYPE))]:
            self.package(**change)
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.prepare()
        path = self.package()
        for limit in ['MAX_NODE', 'MAX_ARCHIVE', 'MAX_CONTENTS']:
            with self.subTest(limit=limit), patch.object(nodes, limit, 63), self.assertRaises(ValueError):
                self.prepare()
        blob = path.read_bytes()[:-4]
        path.write_bytes(blob)
        self.digests[ARM] = hashlib.sha256(blob).hexdigest()
        with self.assertRaises(EOFError):
            self.prepare()
        self.assertFalse(self.output.exists())

    @unittest.skipUnless(os.name == 'posix', 'Linux file type checks')
    def test_refuses_symlink_fifo_and_existing_output_link(self):
        path = self.package()
        copy = path.rename(self.root / 'copy')
        path.symlink_to(copy)
        with self.assertRaises(ValueError):
            self.prepare()
        path.unlink()
        os.mkfifo(path)
        with self.assertRaises(ValueError):
            self.prepare()
        path.unlink()
        copy.rename(path)
        self.output.symlink_to(self.root)
        with self.assertRaises(FileExistsError):
            self.prepare()
        self.assertFalse((self.root / 'jewel-node-aarch64').exists())


if __name__ == '__main__':
    unittest.main()
