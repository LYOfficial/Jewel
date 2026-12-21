# SPDX-License-Identifier: GPL-3.0-or-later
"""Authenticate and unpack the two files in a Jewel Actions artifact."""
import hashlib
import io
import os
from pathlib import Path
import re
import stat
import struct
import zipfile
import zlib


LIMITS = {'image.id': 72, 'image.tar.gz': 256 * 1024**2}
ZIP_LIMIT = LIMITS['image.tar.gz'] + 1024**2
CHUNK = 64 * 1024


def _snapshot(path, digest):
    if not re.fullmatch('[0-9a-f]{64}', digest):
        raise ValueError
    info = path.lstat()
    if not stat.S_ISREG(info.st_mode) or not 0 < info.st_size <= ZIP_LIMIT:
        raise ValueError
    flags = getattr(os, 'O_NOFOLLOW', 0) | getattr(os, 'O_NONBLOCK', 0)
    with open(path, 'rb', opener=lambda name, mode: os.open(name, mode | flags)) as stream:
        opened = os.fstat(stream.fileno())
        if not stat.S_ISREG(opened.st_mode) or not os.path.samestat(info, opened):
            raise ValueError
        data = stream.read(info.st_size + 1)
    if len(data) != info.st_size or hashlib.sha256(data).hexdigest() != digest:
        raise ValueError
    return data


def _directory(data):
    # Bound the central directory before ZipFile allocates a ZipInfo per record.
    end = data.rfind(b'PK\x05\x06', max(0, len(data) - 22 - 65535))
    if end < 0:
        raise ValueError
    disk, start, count, total, size, offset, comment = struct.unpack_from('<4H2IH', data, end + 4)
    if disk or start or end + 22 + comment != len(data):
        raise ValueError
    if end >= 20 and data[end - 20:end - 16] == b'PK\x06\x07':
        # Single-disk ZIP64 with the standard fixed-size end record.
        end -= 76
        if end < 0 or struct.unpack_from('<IQI', data, end + 60) != (0, end, 1):
            raise ValueError
        sig, length, disk, start, count, total, size, offset = struct.unpack_from('<4sQ4xII4Q', data, end)
        if sig != b'PK\x06\x06' or length != 44 or disk or start:
            raise ValueError
    if count != 2 or total != 2 or offset + size != end:
        raise ValueError
    pos = offset
    for _ in range(2):
        name, extra, comment = struct.unpack_from('<3H', data, pos + 28)
        pos += 46 + name + extra + comment
    if pos != end:
        raise ValueError
    return offset


def _extra(fields):
    # Allow only ZIP64, timestamps and UID/GID metadata. Unix link extensions
    # and alternate Unicode path records have no place in this artifact.
    zip64 = None
    while fields:
        tag, length = struct.unpack_from('<HH', fields)
        if length + 4 > len(fields) or tag not in (1, 0x000a, 0x5455, 0x7875):
            raise ValueError
        if tag == 1:
            if zip64 is not None:
                raise ValueError
            zip64 = fields[4:4 + length]
        fields = fields[4 + length:]
    return zip64


def _payload(data, info, boundary):
    name = info.orig_filename
    # Permit only deflate options, a data descriptor, and UTF-8 names.
    if (info.filename != name or info.volume or info.create_system not in (0, 3)
            or info.flag_bits & ~0x080e or info.compress_type not in (zipfile.ZIP_STORED, zipfile.ZIP_DEFLATED)
            or stat.S_IFMT(info.external_attr >> 16) not in (0, stat.S_IFREG)
            or info.external_attr & 0x458  # DOS volume, directory, device or reparse point
            or not 0 < info.file_size <= LIMITS[name] or not 0 < info.compress_size <= ZIP_LIMIT):
        raise ValueError
    _extra(info.extra)
    pos = info.header_offset
    sig, flags, method, crc, packed, size, n, extra = struct.unpack_from('<4s2xHH4xIIIHH', data, pos)
    pos += 30
    if (sig != b'PK\x03\x04' or flags != info.flag_bits or method != info.compress_type
            or data[pos:pos + n] != name.encode('ascii')):
        raise ValueError
    pos += n
    zip64 = _extra(data[pos:pos + extra])
    pos += extra
    end = pos + info.compress_size
    expected = (info.CRC, info.compress_size, info.file_size)
    if size == packed == 0xffffffff and zip64 is not None:
        size, packed = struct.unpack('<QQ', zip64)
    if flags & 8:
        # Streaming writers may leave placeholders in the local header.
        if (crc not in (0, info.CRC) or packed not in (0, 0xffffffff, info.compress_size)
                or size not in (0, 0xffffffff, info.file_size)):
            raise ValueError
        # Data descriptors may omit the signature and use 32- or 64-bit sizes.
        length = boundary - end
        if length not in (12, 16, 20, 24):
            raise ValueError
        desc = data[end:boundary]
        if length in (16, 24):
            if not desc.startswith(b'PK\x07\x08'):
                raise ValueError
            desc = desc[4:]
        if struct.unpack('<III' if len(desc) == 12 else '<IQQ', desc) != expected:
            raise ValueError
    elif end != boundary or (crc, packed, size) != expected:
        raise ValueError
    return memoryview(data)[pos:end]


def _write(path, info, payload):
    # ZipExtFile can silently truncate output at the declared file size.
    # Enforce the actual stream length, including the end of the deflate stream.
    decoder = zlib.decompressobj(-15) if info.compress_type == zipfile.ZIP_DEFLATED else None
    remaining, crc = info.file_size, 0
    with path.open('xb') as out:
        while payload:
            block, payload = payload[:CHUNK], payload[CHUNK:]
            while block:
                if decoder:
                    chunk = decoder.decompress(block, min(CHUNK, remaining + 1))
                    if decoder.unused_data:
                        raise ValueError
                    block = decoder.unconsumed_tail
                else:
                    chunk, block = block, b''
                remaining -= len(chunk)
                if remaining < 0:
                    raise ValueError
                crc = zlib.crc32(chunk, crc)
                out.write(chunk)
    if remaining or crc != info.CRC or (decoder and not decoder.eof):
        raise ValueError


def unpack(path: Path, digest: str, stage: Path) -> None:
    """Use an empty private stage; the caller removes it even on failure."""
    try:
        data = _snapshot(path, digest)
        directory = _directory(data)
        with zipfile.ZipFile(io.BytesIO(data)) as archive:
            entries = sorted(archive.infolist(), key=lambda entry: entry.header_offset)
        if (len(entries) != 2 or {entry.orig_filename for entry in entries} != LIMITS.keys()
                or entries[0].header_offset or not stat.S_ISDIR(stage.lstat().st_mode) or any(stage.iterdir())):
            raise ValueError
        first, second = entries
        payloads = (_payload(data, first, second.header_offset), _payload(data, second, directory))
        for info, payload in zip(entries, payloads, strict=True):
            _write(stage / info.orig_filename, info, payload)
    except Exception:
        raise ValueError('Invalid or unavailable Actions ZIP artifact') from None
