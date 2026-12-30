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
    sources = ['Fixture source: mock-llm public.ecr.aws', 'Fixture source: demo-engine mirror.gcr.io',
               'Fixture source: registry docker.io', 'Fixture source: pebble ghcr.io']
    lines = [steps[0], *sources, *steps[1:3], receipts.NODE_CREATE_OK, receipts.NODE_RESUME_OK, receipts.NODE_OFFLINE_OK,
             receipts.TMPFS_OK, receipts.SLOT_OK,
             *steps[3:7], receipts.ARTIFACT_QUOTA_OK, receipts.CHECK_PREVIEW_OK,
             *steps[7:9], receipts.REGION_OK, steps[9], 'Verified controller image: ' + image,
             *['Deployment target: SSH, Git build and link OK'] * 2,
             'Git bundle resumed at 524288; bytes, estimated ms, observed ms: 1 2 3',
             'HTTP 503 triggered rollback to ' + 'a' * 40 + '; follow-up task 00000000-0000-0000-0000-000000000000',
             *steps[10:12], receipts.WORKSPACE_OK, steps[12], receipts.RECOVERY_OK, steps[13],
             receipts.CONTAINER_HISTORY_OK, receipts.REGISTRY_OK, receipts.DIGEST_OK,
             *steps[14:], receipts.PROXY_OK, receipts.SITES_OK, receipts.WORKERS_OK, 'E2E demo passed (16/16)']

    def check(visible, *, accepted=False, obsolete=None):
        supplied = visible.copy()
        if obsolete:
            supplied.insert(supplied.index(receipts.TMPFS_OK), obsolete)
        data = '\n'.join([*supplied, MISSING + ' secret', MISSING.replace('config_missing', 'secret'),
                          MISSING.replace('exit=1', 'exit=42'), receipts.ARTIFACT_QUOTA_OK + ' secret',
                          receipts.CHECK_PREVIEW_OK + ' secret', receipts.WORKERS_OK + ' secret',
                          receipts.NODE_CREATE_OK + ' secret', receipts.NODE_RESUME_OK + ' secret', receipts.NODE_OFFLINE_OK + ' secret',
                          receipts.TMPFS_OK + ' secret', receipts.SLOT_OK + ' secret',
                          receipts.WORKSPACE_OK + ' secret', receipts.REGION_OK + ' secret',
                          receipts.CONTAINER_HISTORY_OK + ' secret', sources[0] + ' secret', 'Fixture source: pebble docker.io',
                          'Fixture source: registry docker.io.invalid', 'Fixture source: private-name ghcr.io'])
        output = io.StringIO()
        with patch.object(sys, 'stdin', io.TextIOWrapper(io.BytesIO(data.encode()))), \
                redirect_stdout(output), redirect_stderr(output):
            try:
                receipts.guest(image)
            except SystemExit as exc:
                assert not accepted and exc.code == 'Incomplete guest demo receipts'
            else:
                assert accepted, visible
        assert output.getvalue().splitlines() == visible

    check(lines, accepted=True)
    # A manually seeded prefix does not prove a failed update can resume.
    without_resume = [line for line in lines if line != receipts.NODE_RESUME_OK]
    check(without_resume, obsolete='SSH node resume: verified 262144-byte prefix before first SSH read, publication and cleanup OK')
    # The former receipt proves reuse but does not attest to the read-only comparison.
    check(without_resume, obsolete=receipts.NODE_RESUME_OK.replace('read-only check matched 262144', 'rechecked'))
    for source in sources:
        missing = [line for line in lines if line != source]
        check(missing)
        check([*missing, source])
        check([*lines[:2], source, *lines[2:]])
    check([*lines, MISSING])
    check([line for line in lines if line != receipts.PROXY_OK])
    check(lines[:-1])
    check([*lines[:-2], lines[-1], *lines[-2:]])  # A premature pass cannot be repaired.
    check([*lines[:-1], receipts.PROXY_OK, lines[-1]])
    check([*lines[:-2], receipts.PROXY_OK, *lines[-2:]])
    check([*lines, lines[-1]])
    for marker in (receipts.NODE_CREATE_OK, receipts.NODE_RESUME_OK, receipts.NODE_OFFLINE_OK, receipts.TMPFS_OK, receipts.SLOT_OK,
                   receipts.ARTIFACT_QUOTA_OK, receipts.CHECK_PREVIEW_OK,
                   receipts.REGION_OK, receipts.WORKSPACE_OK, receipts.CONTAINER_HISTORY_OK, receipts.SITES_OK, receipts.WORKERS_OK):
        missing = lines.copy()
        position = missing.index(marker)
        missing.pop(position)
        check(missing)
        # Move or duplicate each receipt at every boundary, including after the final pass.
        for i in range(len(missing) + 1):
            if i != position:
                check([*missing[:i], marker, *missing[i:]])
        for i in range(len(lines) + 1):
            check([*lines[:i], marker, *lines[i:]])


if __name__ == '__main__':
    check_engine()
    check_guest()
    print('Demo engine: scoped reads, bounded logs, redaction, guest failure and quota/worker receipt order OK')
