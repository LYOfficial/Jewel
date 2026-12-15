# SPDX-License-Identifier: GPL-3.0-or-later
"""Demo-only SSH stdio shim: drop two replies after the real node fsyncs them."""
import json
from pathlib import Path
import subprocess
import sys


def main():
    binary = Path(__file__).with_name('jewel-node.real')
    with subprocess.Popen([binary], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as node:
        for line in sys.stdin.buffer:
            node.stdin.write(line)
            node.stdin.flush()
            reply = node.stdout.readline()
            if not reply:
                break
            request = json.loads(line)
            if request['method'] == 'artifact.put_chunk' and 'result' in json.loads(reply):
                stage = 'complete' if request['params']['complete'] else 'prefix'
                marker = Path.home() / '.jewel' / ('dropped-' + stage)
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
