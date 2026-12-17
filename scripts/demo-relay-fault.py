# SPDX-License-Identifier: GPL-3.0-or-later
"""Drop successful upload, transfer and switch replies on disposable SSH nodes."""
import json
from pathlib import Path
import subprocess
import sys
import time


def main():
    binary = Path(__file__).with_name('jewel-node.real')
    home = Path.home() / '.jewel'
    with subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as node:
        for line in sys.stdin.buffer:
            request = json.loads(line)
            method = request['method']
            if method in ('deploy.plan', 'deploy.reconcile', 'deploy.proxy_plan', 'deploy.proxy_result'):
                with (home / 'release-calls').open('a') as log:
                    print(method, file=log)
                if method == 'deploy.reconcile' and not (home / 'allow-reconcile').exists():
                    break
            node.stdin.write(line)
            node.stdin.flush()
            reply = node.stdout.readline()
            if not reply:
                break
            if method == 'deploy.proxy_result' and (json.loads(reply).get('result') or {}).get('proxy_verified'):
                (home / 'dropped-verdict').touch()
                break
            if method in ('job_artifact.upload', 'job_artifact.get_chunk') and (home / 'hold-artifact').exists():
                assert json.loads(reply)['result']
                (home / 'artifact-ready').touch(exist_ok=False)
                deadline = time.monotonic() + 12
                while (home / 'hold-artifact').exists():
                    assert time.monotonic() < deadline
                    time.sleep(.05)
            elif method == 'job_artifact.get_chunk' and (home / 'corrupt-artifact').exists():
                envelope = json.loads(reply)
                chunk = envelope['result']['data']
                envelope['result']['data'] = ('B' if chunk.startswith('A') else 'A') + chunk[1:]
                reply = json.dumps(envelope).encode() + b'\n'
            elif method == 'job_artifact.upload' and 'receipt' in (json.loads(reply).get('result') or {}):
                (home / 'dropped-upload').touch()
                break
            if method == 'deploy.plan' and (json.loads(reply).get('result') or {}).get('state') == 'succeeded':
                (home / 'dropped-plan').touch()
                break
            if method in ('artifact.put_chunk', 'git.pull') and 'received' in (json.loads(reply).get('result') or {}):
                stage = 'git' if method == 'git.pull' else ('complete' if request['params']['complete'] else 'prefix')
                marker = home / ('dropped-' + stage)
                try:
                    marker.touch(exist_ok=False)
                except FileExistsError:
                    pass
                else:
                    break
            sys.stdout.buffer.write(reply)
            sys.stdout.buffer.flush()


if __name__ == '__main__':
    main()
