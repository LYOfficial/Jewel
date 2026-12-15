# SPDX-License-Identifier: GPL-3.0-or-later
"""Run inside the disposable worker as its unprivileged SSH user."""
import json
import os
from pathlib import Path
import subprocess
import time


def exercise():
    home = Path.home()
    assert os.getuid() != 0 and home == Path('/home/jewel')
    node = home / '.jewel/bin/jewel-node'
    with subprocess.Popen([node], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          env=dict(os.environ, JEWEL_FIXTURE_MARKER='host-only')) as process:
        def call(method, reject=False, **params):
            process.stdin.write(json.dumps(dict(id=1, method=method, params=params)) + '\n')
            process.stdin.flush()
            reply = json.loads(process.stdout.readline())
            assert ('error' in reply) == reject, (method, reply.get('error'))
            return reply.get('result')

        def poll(session, finished):
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                result = call('exec.poll', **session)
                if result['status'] is not None or (result['stdout'] and not finished):
                    return result
                time.sleep(.02)
            raise TimeoutError('sandbox command did not respond')

        root = call('sandbox.open', job_id='sandbox-acceptance', attempt=2)['path']
        assert Path(root).parent == home / '.jewel/jobs'
        call('exec.start', reject=True, argv=['true'])
        call('sandbox.start', reject=True, argv=['true'], cwd=str(home))
        for case in ('timeout', 'cancel', 'disconnect'):
            session = call('sandbox.start', cwd=root, env={'JEWEL_JOB_ATTEMPT': 'wrong'},
                           argv=['sh', '-ec', 'test -z "${JEWEL_FIXTURE_MARKER:-}"; test "$JEWEL_JOB_ATTEMPT" = 2; '
                                 'test "$PWD" = /work; echo ready; sleep 30 & wait'],
                           timeout_ms=750 if case == 'timeout' else 60000)
            call('exec.poll', reject=True, session_id='wrong')
            call('sandbox.start', reject=True, cwd=root, argv=['true'])
            out = poll(session, case == 'timeout')
            assert out['stdout'] == 'ready\n' and not out['stderr'], out
            if case == 'timeout':
                assert out['status'] == -1
            elif case == 'cancel':
                assert out['status'] is None and call('exec.cancel', **session)['stopped']
            else:
                assert out['status'] is None
                process.stdin.close()
                assert process.wait(timeout=7) == 0
    assert not Path(root).exists()
    print('Offline sandbox: clean environment, scoped session, timeout, cancel, EOF and cleanup OK')


if __name__ == '__main__':
    exercise()
