# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline black-box tests for the outer Actions artifact, before image verification."""
from contextlib import redirect_stderr, redirect_stdout
from hashlib import sha256
import io
import os
from pathlib import Path
import stat
import struct
import tempfile
import unittest
from unittest.mock import patch
import warnings
import zipfile

import install_zip


SECRET = 'private-zip-canary'
ID = ('image.id', b'sha256:' + b'a' * 64 + b'\n')
TAR = ('image.tar.gz', b'\x1f\x8b\x00\xff\r\n' + SECRET.encode())
MIB = 1024 * 1024


class Stream(io.BytesIO):
    # Actions can stream entries with a data descriptor after each payload.
    def seek(self, *args):
        raise io.UnsupportedOperation('not seekable')


def pack(*members, compression=zipfile.ZIP_STORED, stream=False):
    buffer = Stream() if stream else io.BytesIO()
    with zipfile.ZipFile(buffer, 'w', compression=compression) as archive, warnings.catch_warnings():
        warnings.filterwarnings('ignore', 'Duplicate name:', UserWarning)
        for name, payload in members:
            archive.writestr(name, payload)
    return buffer.getvalue()


def headers(data, fmt, value, *, local=None, central=None):
    """Edit a field of the first entry at ZIP local/central header offsets."""
    raw = bytearray(data)
    if local is not None:
        struct.pack_into(fmt, raw, local, value)
    if central is not None:
        struct.pack_into(fmt, raw, raw.index(b'PK\x01\x02') + central, value)
    return bytes(raw)


class Unpack(unittest.TestCase):
    def invoke(self, data, *, digest=None, expected=None, existing=None, reported_size=None):
        with tempfile.TemporaryDirectory(prefix=SECRET) as folder:
            root = Path(folder).resolve()
            path, stage = root / (SECRET + '.zip'), root / 'stage'
            path.write_bytes(data)
            stage.mkdir(mode=0o700)
            if existing:
                (stage / existing).write_bytes(b'original')
            actual = sha256(data).hexdigest()
            if digest is None:
                digest = actual
            output = io.StringIO()
            with redirect_stdout(output), redirect_stderr(output):
                if expected is not None:
                    self.assertIsNone(install_zip.unpack(path, digest, stage))
                else:
                    with self.assertRaises(ValueError) as error:
                        if reported_size is None:
                            install_zip.unpack(path, digest, stage)
                        else:
                            self.unpack_with_size(path, digest, stage, reported_size)
                    message = str(error.exception) + output.getvalue()
                    for token in (SECRET, actual, digest, ID[1].strip().decode()):
                        if token:
                            self.assertNotIn(token, message)

            self.assertEqual(set(root.iterdir()), {path, stage})
            self.assertEqual(path.read_bytes(), data)
            if existing:
                self.assertEqual((stage / existing).read_bytes(), b'original')
            if expected is not None:
                self.assertEqual({p.name for p in stage.iterdir()}, set(expected))
                for name, payload in expected.items():
                    target = stage / name
                    self.assertTrue(stat.S_ISREG(target.lstat().st_mode))
                    self.assertEqual(target.read_bytes(), payload)
            # On failure the caller owns any partial output and cleans up stage.

    @staticmethod
    def unpack_with_size(path, digest, stage, size):
        # Simulate an oversized input at the filesystem boundary without allocating it.
        source = path.stat()

        def resize(original):
            def stat_file(*args, **kwargs):
                info = original(*args, **kwargs)
                if not os.path.samestat(info, source):
                    return info
                fields = list(info)
                fields[stat.ST_SIZE] = size
                return os.stat_result(fields)
            return stat_file

        # Older pathlib versions retain their own reference to os.stat.
        with (patch.object(Path, 'stat', resize(Path.stat)), patch('os.stat', resize(os.stat)),
              patch('os.lstat', resize(os.lstat)), patch('os.fstat', resize(os.fstat))):
            install_zip.unpack(path, digest, stage)

    def test_stored_and_deflated_in_either_order(self):
        for method in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED):
            for members in ((ID, TAR), (TAR, ID)):
                for stream in (False, True):
                    with self.subTest(method=method, first=members[0][0], stream=stream):
                        self.invoke(pack(*members, compression=method, stream=stream), expected=dict(members))

    def test_regular_permissions_only_and_absent_mode(self):
        for system, attrs in ((0, 0), (0, 0x20), (3, 0), (3, 0o644 << 16), (3, (stat.S_IFREG | 0o644) << 16)):
            with self.subTest(system=system, attrs=attrs):
                data = headers(pack(ID, TAR), '<B', system, central=5)
                data = headers(data, '<I', attrs, central=38)
                self.invoke(data, expected=dict((ID, TAR)))

    def test_mixed_methods_preserve_large_binary_payload_and_tail(self):
        identity = zipfile.ZipInfo(ID[0])  # Stored, even with a deflated archive default.
        payload = bytes(range(256)) * 4096 + b'\xff\x00\r\n'
        data = pack((identity, ID[1]), (TAR[0], payload), compression=zipfile.ZIP_DEFLATED)
        self.invoke(data, expected={ID[0]: ID[1], TAR[0]: payload})

    def test_opaque_payloads_at_minimum_and_id_limit(self):
        for identity in (b'\xff', b'\x00' * 72):
            with self.subTest(size=len(identity)):
                members = ((ID[0], identity), (TAR[0], b'\x00'))
                self.invoke(pack(*members), expected=dict(members))

    def test_external_digest_is_canonical_and_covers_entire_zip(self):
        data = pack(ID, TAR)
        digest = sha256(data).hexdigest()
        for value in ('', '0' * 64, 'g' * 64, digest.upper(), digest[:-1], digest + '0',
                      'sha256:' + digest, digest + '\n', ' ' + digest, SECRET, sha256(TAR[1]).hexdigest()):
            with self.subTest(value=value):
                self.invoke(data, digest=value)
        # A different, internally valid ZIP cannot reuse the original digest.
        self.invoke(pack(ID, (TAR[0], TAR[1] + b'!')), digest=digest)

    def test_crc_of_each_member_even_with_matching_external_digest(self):
        data = pack(ID, TAR)
        for name, payload in (ID, TAR):
            with self.subTest(name=name):
                self.invoke(data.replace(payload, b'!' + payload[1:], 1))

    def test_invalid_container_or_compressed_data(self):
        data = pack(ID, TAR, compression=zipfile.ZIP_DEFLATED)
        start = 30 + len(ID[0])
        # Reserved DEFLATE block type, unsupported method, and mismatched local name.
        for damaged in (b'', SECRET.encode(), data[:-22], data[:start] + b'\x07' + data[start + 1:],
                        headers(data, '<H', 255, local=8, central=10), data.replace(b'image.id', b'image.xx', 1)):
            with self.subTest(data=damaged[:50]):
                self.invoke(damaged)

    def test_exactly_two_distinct_required_members(self):
        for members in ((), (ID,), (TAR,), (ID, ID), (TAR, TAR), (ID, TAR, ID), (TAR, ID, TAR),
                        (ID, TAR, (SECRET, b'x')), (ID, TAR, (SECRET + '/', b''))):
            with self.subTest(names=[name for name, _ in members]):
                self.invoke(pack(*members))

    def test_reject_paths_aliases_and_nul_suffix_before_normalization(self):
        for name in (b'./image.id', b'folder/image.id', b'../image.id', b'..\\image.id',
                     b'folder/../image.id', b'folder\\image.id', b'IMAGE.ID', b'image.id ',
                     b'image.id\x00suffix', b'image.id/', b'image.id:stream'):
            with self.subTest(name=name):
                # Avoid ZipInfo normalizing backslashes or truncating NUL on the test host.
                marker = 'x' * len(name)
                self.invoke(pack((marker, ID[1]), TAR).replace(marker.encode(), name))

    def test_absolute_name_cannot_write_outside_stage(self):
        with tempfile.TemporaryDirectory(prefix=SECRET) as directory:
            outside = Path(directory).resolve() / ID[0]
            self.invoke(pack((outside.as_posix(), ID[1]), TAR))
            self.assertEqual(list(outside.parent.iterdir()), [])

    def test_no_overwrite_even_if_conflict_is_last(self):
        for first, last in ((ID, TAR), (TAR, ID)):
            with self.subTest(existing=last[0]):
                self.invoke(pack(first, last), existing=last[0])

    def test_reject_non_regular_members_even_without_trailing_slash(self):
        for kind in (stat.S_IFLNK, stat.S_IFDIR, stat.S_IFIFO, stat.S_IFSOCK, stat.S_IFCHR, stat.S_IFBLK):
            for member, other in ((ID, TAR), (TAR, ID)):
                with self.subTest(kind=kind, name=member[0]):
                    data = pack((member[0], b'../outside'), other)
                    data = headers(data, '<B', 3, central=5)  # Unix creator, including on Windows.
                    self.invoke(headers(data, '<I', (kind | 0o600) << 16, central=38))

    def test_reject_dos_directory_attribute(self):
        data = headers(pack(ID, TAR), '<B', 0, central=5)
        self.invoke(headers(data, '<I', 0x10, central=38))

    def test_reject_encryption_flags(self):
        for member, other in ((ID, TAR), (TAR, ID)):
            with self.subTest(name=member[0]):
                self.invoke(headers(pack(member, other), '<H', 1, local=6, central=8))

    def test_reject_empty_members_and_oversized_id(self):
        for members in (((ID[0], b''), TAR), (ID, (TAR[0], b'')), ((ID[0], ID[1] + b'x'), TAR)):
            with self.subTest(sizes=[len(payload) for _, payload in members]):
                self.invoke(pack(*members))

    def test_reject_oversized_declared_tar_with_small_compressed_payload(self):
        data = pack(TAR, ID, compression=zipfile.ZIP_DEFLATED)
        self.invoke(headers(data, '<I', 256 * MIB + 1, local=22, central=24))

    def test_reject_oversized_zip(self):
        self.invoke(pack(ID, TAR), reported_size=257 * MIB + 1)


if __name__ == '__main__':
    unittest.main()
