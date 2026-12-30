#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Verify a Jewel checkpoint copy offline. Only --output writes plaintext."""
import argparse
import getpass
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import warnings

from cryptography.exceptions import InvalidTag
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

MAGIC = b'Jewel checkpoint v1\n'
NAMES = ('plan.md', 'manifest.json', 'usage.json', 'tools.ndjson', 'transcript.ndjson')
HEADER = len(MAGIC) + 16 + 12
LIMIT = HEADER + 32 * 1024**2 + 16
OID = re.compile(r'(?:[a-f0-9]{40}|[a-f0-9]{64})')


def unique(pairs):
    value = dict(pairs)
    if len(value) != len(pairs):
        raise ValueError('Duplicate JSON field')
    return value


def record(data):
    obj = json.loads(data, object_pairs_hook=unique)
    if not isinstance(obj, dict):
        raise ValueError('Expected an object')
    return obj


def check_replay(value):
    if set(value) != {'run_id', 'commit', 'files'}:
        raise ValueError('Invalid checkpoint fields')
    run, commit, files = value['run_id'], value['commit'], value['files']
    if (not isinstance(run, str) or not re.fullmatch('[a-zA-Z0-9_-]{1,128}', run)
            or not isinstance(commit, str) or not OID.fullmatch(commit)
            or not isinstance(files, dict) or set(files) != set(NAMES)
            or any(not isinstance(f, str) or len(f.encode()) > 4 * 1024**2 for f in files.values())):
        raise ValueError('Invalid checkpoint identity or files')
    manifest = record(files['manifest.json'])
    business = manifest.get('business_commit')
    if (manifest.get('run_id') != run or manifest.get('role') not in ('coder', 'tester', 'committer')
            or not isinstance(business, str) or len(business) != len(commit) or not OID.fullmatch(business)
            or type(manifest.get('redactions')) is not int or not 0 <= manifest['redactions'] < 2**53):
        raise ValueError('Invalid checkpoint manifest')
    usage = record(files['usage.json'])
    for key in ('input_tokens', 'output_tokens'):
        if type(usage.get(key)) is not int or not 0 <= usage[key] < 2**53:
            raise ValueError('Invalid checkpoint usage')
    transcript = files['transcript.ndjson']
    if not transcript.endswith('\n'):
        raise ValueError('Incomplete transcript')
    lines = transcript[:-1].split('\n')
    position = 0
    for index, line in enumerate(lines):
        event = record(line)
        kind = event.get('kind')
        if (event.get('run_id') != run or not isinstance(kind, str) or not kind
                or (kind == 'run.started') != (index == 0) or (kind == 'run.finished') != (index == len(lines) - 1)):
            raise ValueError('Mismatched transcript')
        if kind in ('tool.requested', 'tool.result'):
            if not files['tools.ndjson'].startswith(line + '\n', position):
                raise ValueError('Mismatched tool transcript')
            position += len(line) + 1
        if kind == 'run.finished':
            data = event.get('data')
            if not isinstance(data, dict) or data.get('usage') != usage:
                raise ValueError('Mismatched usage')
    if position != len(files['tools.ndjson']):
        raise ValueError('Unexpected tool records')
    return business


def open_copy(blob, passphrase):
    if not HEADER + 16 < len(blob) <= LIMIT or not blob.startswith(MAGIC):
        raise ValueError('Unknown checkpoint format or length')
    # Header = magic || 16-byte salt || 12-byte IV. Authenticate the full
    # header as AAD. The final 16 bytes of the body are the GCM tag.
    header = blob[:HEADER]
    key = hashlib.pbkdf2_hmac('sha256', passphrase.encode('utf-8'), header[-28:-12], 600000, 32)
    plain = AESGCM(key).decrypt(header[-12:], blob[HEADER:], header)
    replay = record(plain.decode('utf-8'))
    business = check_replay(replay)
    return replay, business


def read_copy(path):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError('Expected a regular file')
    with path.open('rb') as stream:
        blob = stream.read(LIMIT + 1)
    if len(blob) > LIMIT:
        raise ValueError('Checkpoint copy too large')
    return blob


def write_files(output, files):
    # Use a trusted private parent. Older Windows Python versions may
    # inherit directory ACLs rather than applying the requested mode.
    output.mkdir(mode=0o700)
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | getattr(os, 'O_BINARY', 0)
    for name in NAMES:
        with os.fdopen(os.open(output / name, flags, 0o600), 'wb') as stream:
            stream.write(files[name].encode('utf-8'))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path)
    parser.add_argument('--run', help='expected run ID')
    parser.add_argument('--commit', help='expected full checkpoint commit')
    parser.add_argument('--output', type=Path, help='write the five plaintext files to a new directory under a private parent')
    args = parser.parse_args()
    try:
        blob = read_copy(args.archive)
        with warnings.catch_warnings():
            warnings.simplefilter('error', getpass.GetPassWarning)
            password = getpass.getpass('Checkpoint passphrase: ')
        value, business = open_copy(blob, password)
        if ((args.run is not None and args.run != value['run_id'])
                or (args.commit is not None and args.commit != value['commit'])):
            sys.exit('This copy belongs to another run or checkpoint. No files written.')
        if args.output:
            write_files(args.output, value['files'])
        checksums = {name: hashlib.sha256(value['files'][name].encode()).hexdigest() for name in NAMES}
        print(json.dumps(dict(run_id=value['run_id'], commit=value['commit'], business_commit=business,
                              sha256=checksums), indent=2))
    except (EOFError, getpass.GetPassWarning):
        sys.exit('Use an interactive terminal with hidden input.')
    except InvalidTag:
        sys.exit('Incorrect passphrase or damaged checkpoint copy.')
    except (ValueError, RecursionError):
        sys.exit('Invalid or inconsistent checkpoint copy.')
    except OSError:
        sys.exit('Cannot read or write the requested files. Use a new output directory and discard partial output.')


if __name__ == '__main__':
    main()
