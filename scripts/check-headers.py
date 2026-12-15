# SPDX-License-Identifier: GPL-3.0-or-later
"""Require a license notice in tracked, human-authored source files."""
import os
from pathlib import Path
import subprocess

root = Path(__file__).resolve().parents[1]
files = subprocess.check_output(['git', 'ls-files', '-z', '--', '*.rs', '*.py', '*.ts', '*.tsx',
                                 '*.mjs', '*.js', ':!web/dist/**', ':!web/next-env.d.ts'], cwd=root)
paths = [root / os.fsdecode(name) for name in files.split(b'\0') if name]
missing = []
for path in paths:
    with path.open('rb') as source:
        line = source.readline()
        if line.startswith(b'#!'):
            line = source.readline()
        prefix = b'#' if path.suffix == '.py' else b'//'
        notice = b'SPDX-License-Identifier: GPL-3.0-or-later'
        if line.strip() not in (prefix + b' ' + notice, b'/* ' + notice + b' */'):
            missing.append(str(path.relative_to(root)))
if missing or not paths:
    raise SystemExit('Missing SPDX headers: ' + ', '.join(missing))
print(f'Checked SPDX headers in {len(paths)} source files')
