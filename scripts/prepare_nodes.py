#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Prepare the two fixed worker binaries from verified native Linux packages."""
import argparse
import gzip
import hashlib
import io
from pathlib import Path
import re
import stat
import sys
import tarfile
import zlib

ARCHES = {'x86_64': 62, 'aarch64': 183}
MIB = 1024**2
MAX_NODE = 64 * MIB
MAX_ARCHIVE = 96 * MIB
MAX_CONTENTS = 192 * MIB


def read_node(source, revision, arch, digest):
    prefix = f'jewel-{arch}-unknown-linux-musl-{revision[:12]}'
    path = source / f'{prefix}.tar.gz'
    if not re.fullmatch('[0-9a-f]{64}', digest) or not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError(f'{arch}: expected a full package digest and a regular file')
    with path.open('rb') as stream:
        raw = stream.read(MAX_ARCHIVE + 1)
    if len(raw) > MAX_ARCHIVE or hashlib.sha256(raw).hexdigest() != digest:
        raise ValueError(f'{arch}: package size or SHA-256 mismatch')

    # Parse the bytes we verified, never a second open of the input path.
    # No archive pathname is used as an output path, even after verification.
    with gzip.GzipFile(fileobj=io.BytesIO(raw), mode='rb') as compressed:
        contents = compressed.read(MAX_CONTENTS + 1)
    if len(contents) > MAX_CONTENTS:
        raise ValueError(f'{arch}: decompressed package is too large')
    seen = set()
    files = {}
    with tarfile.open(fileobj=io.BytesIO(contents), mode='r:') as tar:
        for entry in tar:
            name = entry.name
            if (len(seen) >= 128 or name in seen or name.split('/')[0] != prefix
                    or set(name.split('/')) & {'', '.', '..'} or '\\' in name
                    or entry.type not in (tarfile.DIRTYPE, tarfile.REGTYPE, tarfile.AREGTYPE)
                    or entry.issparse() or entry.size < 0 or entry.offset_data + entry.size > len(contents)):
                raise ValueError(f'{arch}: unexpected archive entry')
            seen.add(name)
            if name not in (prefix + '/REVISION', prefix + '/jewel-node'):
                continue
            if not entry.isfile() or not 0 < entry.size <= MAX_NODE:
                raise ValueError(f'{arch}: invalid file type or length')
            files[name.split('/')[-1]] = tar.extractfile(entry).read()
    if files.get('REVISION') != (revision + '\n').encode():
        raise ValueError(f'{arch}: full commit does not match')
    node = files.get('jewel-node', b'')
    if (len(node) < 64 or node[:7] != b'\x7fELF\x02\x01\x01'
            or int.from_bytes(node[18:20], 'little') != ARCHES[arch]):
        raise ValueError(f'{arch}: missing node or wrong ELF architecture')
    return node


def prepare(source, output, revision, digests):
    if not re.fullmatch('[0-9a-f]{40}', revision) or set(digests) != set(ARCHES):
        raise ValueError('Supply one full commit and both package digests')
    if not stat.S_ISDIR(source.lstat().st_mode):
        raise ValueError('Expected a local package directory')
    nodes = {f'jewel-node-{arch}': read_node(source, revision, arch, digests[arch]) for arch in ARCHES}
    nodes['REVISION'] = (revision + '\n').encode()
    checks = ''.join(f'{hashlib.sha256(data).hexdigest()}  {name}\n' for name, data in nodes.items())

    # A new private directory only. Publish the verification file last.
    output.mkdir(mode=0o700)
    for name, data in {**nodes, 'SHA256SUMS': checks.encode()}.items():
        path = output / name
        with path.open('xb') as stream:
            stream.write(data)
        path.chmod(0o644)
    return checks


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--archives', type=Path, required=True, help='directory containing both original .tar.gz files')
    parser.add_argument('--output', type=Path, required=True, help='a new directory under a trusted parent')
    parser.add_argument('--revision', required=True, help='full controller commit')
    parser.add_argument('--x86-64-sha256', required=True, help='trusted x86_64 package SHA-256')
    parser.add_argument('--aarch64-sha256', required=True, help='trusted aarch64 package SHA-256')
    args = parser.parse_args()
    try:
        checks = prepare(args.archives, args.output, args.revision,
                         {'x86_64': args.x86_64_sha256, 'aarch64': args.aarch64_sha256})
    except (OSError, EOFError, ValueError, tarfile.TarError, zlib.error) as error:
        sys.exit(f'Cannot prepare worker nodes: {error}')
    print(checks, end='')


if __name__ == '__main__':
    main()
