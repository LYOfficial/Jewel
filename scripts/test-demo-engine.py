# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline checks for the step 14 failure path and guest receipt filter."""
from contextlib import redirect_stderr, redirect_stdout
import io
import os
from pathlib import Path
import re
import subprocess
import sys
from unittest.mock import patch

import demo_receipts as receipts


PROJECT = 'jewel-e2e-' + 'a' * 20
IDENT = 'b' * 64
MISSING = 'Demo engine diagnostic: exit=1 reason=config_missing'
UNAVAILABLE = 'Demo engine diagnostic: exit=unknown reason=unavailable'


def check_engine():
    with patch.dict(os.environ, COMPOSE_PROJECT_NAME=PROJECT), \
            patch.object(subprocess, 'check_output') as read, patch.object(subprocess, 'Popen') as popen:
        proc = popen.return_value.__enter__.return_value
        proc.wait.return_value = 0

        def check(expected):
            output = io.StringIO()
            with redirect_stdout(output), redirect_stderr(output):
                receipts.engine_diagnostic()
            assert output.getvalue() == expected + '\n' and receipts.ENGINE_ERROR.fullmatch(expected)

        with patch.dict(os.environ, COMPOSE_PROJECT_NAME='production'):
            check(UNAVAILABLE)
        read.assert_not_called()
        read.side_effect = [b'', (IDENT + '\n' + IDENT).encode(), subprocess.TimeoutExpired('secret', 5)]
        for _ in range(3):
            check(UNAVAILABLE)
        popen.assert_not_called()
        read.side_effect = [IDENT.encode(), b'exited 1\n']
        proc.stdout = io.BytesIO(b'permission denied\nsecret\xff open /tmp/daemon.json: no such file or directory\n')
        check(MISSING)
        assert read.call_args_list[-2].args[0] == ['docker', 'ps', '-aq', '--no-trunc', '--filter',
            'label=com.docker.compose.project=' + PROJECT, '--filter', 'label=com.docker.compose.service=demo-engine']
        assert read.call_args.args[0] == ['docker', 'inspect', '--type', 'container', '--format',
                                         '{{.State.Status}} {{.State.ExitCode}}', IDENT]
        assert read.call_args.kwargs['stderr'] == subprocess.DEVNULL
        assert popen.call_args.args[0] == ['docker', 'logs', '--tail', '40', IDENT]
        assert popen.call_args.kwargs['stderr'] == subprocess.STDOUT
        read.side_effect = [IDENT.encode(), b'exited 42']
        proc.stdout = io.BytesIO(b'x' * 65536 + b'permission denied')
        check('Demo engine diagnostic: exit=other reason=unknown')
        assert proc.stdout.tell() == 65536
        read.side_effect = [IDENT.encode(), b'running 0', IDENT.encode(), b'exited 137']
        proc.stdout = io.BytesIO(b'secret: permission denied')
        proc.wait.return_value = 1
        check('Demo engine diagnostic: exit=unknown reason=running')
        popen.side_effect = OSError('secret')
        check('Demo engine diagnostic: exit=137 reason=unknown')


def check_guest():
    script = Path(__file__).with_name('e2e-demo.sh').read_text()
    steps = re.findall(r'^echo "(\[[0-9]+/16\] [^"]+)"$', script, re.M)
    image = 'sha256:' + 'c' * 64
    lines = [*steps[:7], receipts.ARTIFACT_QUOTA_OK, *steps[7:10], 'Verified controller image: ' + image,
             *['Deployment target: SSH, Git build and link OK'] * 2,
             'Git bundle resumed at 524288; bytes, estimated ms, observed ms: 1 2 3',
             'HTTP 503 triggered rollback to ' + 'a' * 40 + '; follow-up task 00000000-0000-0000-0000-000000000000',
             *steps[10:13], receipts.RECOVERY_OK, steps[13], receipts.REGISTRY_OK, receipts.DIGEST_OK,
             *steps[14:], receipts.PROXY_OK, 'E2E demo passed (16/16)']
    for extra, omit_quota in [('', False), (MISSING, False), ('', True)]:
        visible = [line for line in lines if not omit_quota or line != receipts.ARTIFACT_QUOTA_OK]
        data = '\n'.join([*visible, MISSING + ' secret', MISSING.replace('config_missing', 'secret'),
                          MISSING.replace('exit=1', 'exit=42'), extra])
        output = io.StringIO()
        with patch.object(sys, 'stdin', io.TextIOWrapper(io.BytesIO(data.encode()))), redirect_stdout(output):
            try:
                receipts.guest(image)
            except SystemExit as exc:
                assert (extra or omit_quota) and exc.code == 'Incomplete guest demo receipts'
            else:
                assert not extra and not omit_quota
        assert output.getvalue().splitlines() == visible + ([extra] if extra else [])


if __name__ == '__main__':
    check_engine()
    check_guest()
    print('Demo engine: scoped reads, bounded logs, redaction and guest failure OK')
