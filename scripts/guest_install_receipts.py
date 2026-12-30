# SPDX-License-Identifier: GPL-3.0-or-later
"""Relay only the ordered, consistent receipts from test-compose-install.py."""
from collections.abc import Iterable
import re
import sys


SECONDS = r'(?:0|[1-9][0-9]{0,3})\.[0-9]{2}s'
PROJECT = r'(?P<project>jewel-install-[0-9a-f]{16})'
HEAD = r'(?P<head>[0-9a-f]{40})'
READY = rf': ready, embedded UI, non-root, read-only root and doctor OK \({SECONDS}\)'
SUCCESS = ('Fresh Compose install, private push, offline backup, second-volume restore, '
           'migration, login, Git and Run replay OK')
RECEIPTS = (
    re.compile(r'Verified runtime: jewel:verified-[0-9a-f]{40} sha256:[0-9a-f]{64} linux/amd64 load=[0-9]{1,6}ms'),
    re.compile(rf'Key generation through first verified /readyz: {SECONDS}'),
    re.compile(rf'Local archive load through first verified /readyz: {SECONDS} \(600s target: (?:met|missed)\)'),
    re.compile('Archive setup: persisted private configuration, pinned image and loopback readiness OK'),
    re.compile(PROJECT + READY),
    re.compile('Private push verified: main ' + HEAD),
    re.compile(PROJECT + '-restore' + READY),
    re.compile(rf'Restored {PROJECT}_jewel-data -> (?P=project)-restore_jewel-data: main {HEAD}, '
               r'Paused with [1-9][0-9]{0,9} events'),
    re.compile(re.escape(SUCCESS)),
)
PREFIXES = ('Verified runtime:', 'Archive setup:', 'Key generation through ', 'Local archive load through ', 'jewel-install-',
            'Private push verified:', 'Restored jewel-install-', 'Fresh Compose install,')


def relay(lines: Iterable[str]) -> bool:
    step = 0
    seen = {}
    failed = False
    for raw in lines:
        # Drain even on failure so the producer can finish its Compose cleanup.
        if raw.startswith('Archive installation failed:'):
            failed = True
            if re.fullmatch(r'Archive installation failed:(?: (?:test-compose-install|install_runtime|install_zip|install_compose)'
                            r'\.py:[1-9][0-9]{0,4}){1,5}\r?\n', raw):
                print(raw.rstrip(), file=sys.stderr, flush=True)
            continue
        if failed or not raw.startswith(PREFIXES):
            continue
        line = raw.removesuffix('\r\n' if raw.endswith('\r\n') else '\n')
        match = RECEIPTS[step].fullmatch(line) if step < len(RECEIPTS) else None
        if not match or any(key in seen and seen[key] != value for key, value in match.groupdict().items()):
            failed = True
            continue
        seen.update(match.groupdict())
        step += 1
        print(line, flush=True)
    return not failed and step == len(RECEIPTS)


if __name__ == '__main__':
    # A bare carriage return inside a diagnostic must not start another receipt.
    sys.stdin.reconfigure(encoding='ascii', errors='replace', newline='\n')
    sys.exit(0 if relay(sys.stdin) else 1)
