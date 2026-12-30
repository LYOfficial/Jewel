# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline reader contract. Chrome also verifies copies from the shipped web client."""
import contextlib
import copy
import hashlib
import io
import json
import os
from pathlib import Path
import stat
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from cryptography.exceptions import InvalidTag
from cryptography.hazmat.primitives.ciphers.aead import AESGCM

import read_checkpoint as reader


PHRASE = 'offline copy · 保留 🍊'
RUN = '01800000-1111-7000-b111-111111111111'
COMMIT = 'a' * 40
BUSINESS = 'b' * 40


def replay():
    usage = dict(input_tokens=12, output_tokens=3)
    events = [('run.started', dict(prompt='hello')), ('tool.requested', dict(name='read')),
              ('tool.result', dict(name='read', result='hello')), ('run.finished', dict(usage=usage))]
    lines = [json.dumps(dict(kind=kind, data=data, run_id=RUN)) + '\n' for kind, data in events]
    files = {'manifest.json': json.dumps(dict(run_id=RUN, role='coder', business_commit=BUSINESS, redactions=2)),
             'transcript.ndjson': ''.join(lines), 'tools.ndjson': ''.join(lines[1:3]), 'plan.md': '保留记录\r\n',
             'usage.json': json.dumps(usage)}
    return dict(run_id=RUN, commit=COMMIT, files=files)


def encrypt(value):
    salt = os.urandom(16)
    iv = os.urandom(12)
    key = hashlib.pbkdf2_hmac('sha256', PHRASE.encode(), salt, 600000, 32)
    header = b'Jewel checkpoint v1\n' + salt + iv
    return header + AESGCM(key).encrypt(iv, json.dumps(value, ensure_ascii=False).encode(), header)


class CheckpointCopy(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.blob = encrypt(replay())

    def test_authentication_and_exact_bytes(self):
        self.assertEqual(reader.open_copy(self.blob, PHRASE), (replay(), BUSINESS))
        self.assertNotIn(RUN.encode(), self.blob)
        with self.assertRaises(InvalidTag):
            reader.open_copy(self.blob, 'wrong')
        with self.assertRaises(ValueError):
            reader.open_copy(b'old' + self.blob, PHRASE)
        for index in (reader.HEADER - 14, reader.HEADER - 1, reader.HEADER, len(self.blob) - 1):
            tampered = bytearray(self.blob)
            tampered[index] ^= 1
            with self.assertRaises(InvalidTag):
                reader.open_copy(bytes(tampered), PHRASE)

    def test_untrusted_replay_cannot_select_paths_or_mix_runs(self):
        good = replay()
        files = good['files']
        for mutation in [{'../README.md': 'bad'}, {'usage.json': '[]'}, {'tools.ndjson': ''},
                         {'tools.ndjson': files['tools.ndjson'] + '{}\n'},
                         {'transcript.ndjson': files['transcript.ndjson'][:-1]},
                         {'transcript.ndjson': files['transcript.ndjson'].replace(RUN, 'other')},
                         {'usage.json': '{"input_tokens":13,"output_tokens":3}'},
                         {'manifest.json': files['manifest.json'].replace(BUSINESS, 'no')},
                         {'manifest.json': files['manifest.json'].replace(RUN, 'elsewhere')}]:
            with self.assertRaises(ValueError):
                reader.check_replay(dict(good, files=dict(files, **mutation)))
        with self.assertRaises(ValueError):
            reader.record('{"id":1,"id":2}')
        value = copy.deepcopy(good)
        value['files'].pop('plan.md')
        with self.assertRaises(ValueError):
            reader.check_replay(value)

    def test_cli_inspection_and_new_directory_only(self):
        def invoke(*args):
            output = io.StringIO()
            with (patch.object(sys, 'argv', ['reader', str(path), *map(str, args)]),
                  patch('getpass.getpass', return_value=PHRASE), contextlib.redirect_stdout(output)):
                reader.main()
            raw = output.getvalue()
            self.assertNotIn('hello', raw)
            self.assertNotIn(PHRASE, raw)
            return json.loads(raw)

        with TemporaryDirectory() as temp:
            root = Path(temp)
            path = root / 'copy.jcp'
            path.write_bytes(self.blob)
            target = root / 'out'
            notice = invoke()
            self.assertEqual(list(root.iterdir()), [path])
            with self.assertRaises(SystemExit):
                invoke('--commit', BUSINESS, '--output', target)
            self.assertFalse(target.exists())
            self.assertEqual(invoke('--run', RUN, '--commit', COMMIT, '--output', target), notice)
            with self.assertRaises(SystemExit):
                invoke('--output', target)
            self.assertEqual(set(p.name for p in target.iterdir()), set(reader.NAMES))
            for name, value in replay()['files'].items():
                self.assertEqual((target / name).read_bytes(), value.encode())
                self.assertEqual(notice['sha256'][name], hashlib.sha256(value.encode()).hexdigest())
                if os.name == 'posix':
                    self.assertEqual(stat.S_IMODE((target / name).stat().st_mode), 0o600)
            if os.name == 'posix':
                self.assertEqual(stat.S_IMODE(target.stat().st_mode), 0o700)


if __name__ == '__main__':
    unittest.main()
