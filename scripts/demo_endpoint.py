# SPDX-License-Identifier: GPL-3.0-or-later
"""Keep every acceptance request on the temporary project's loopback port."""
import os
import re
import socket
import subprocess
import sys


def binding(bind='', url=''):
    port = 0
    if bind or url:
        bind = bind or url.removeprefix('http://')
        match = re.fullmatch(r'127\.0\.0\.1:([1-9][0-9]{0,4})', bind)
        if not match or int(match[1]) > 65535 or (url and url != 'http://' + bind):
            raise SystemExit('Expected matching JEWEL_HTTP_BIND=127.0.0.1:PORT and JEWEL_E2E_URL=http://127.0.0.1:PORT')
        port = int(match[1])
    # The controller is stopped and recreated during fault injection. Keep
    # one port for the whole run, including requests using saved API URLs.
    with socket.socket() as sock:
        try:
            sock.bind(('127.0.0.1', port))
        except OSError:
            raise SystemExit('Demo loopback port unavailable; omit both overrides to select a free port') from None
        return f'127.0.0.1:{sock.getsockname()[1]}'


def local_engine():
    endpoint = os.getenv('DOCKER_HOST')
    if not endpoint or os.getenv('DOCKER_CONTEXT'):
        endpoint = subprocess.check_output([
            'docker', 'context', 'inspect', '--format', '{{.Endpoints.docker.Host}}',
        ], text=True, timeout=10).strip()
    if not endpoint.startswith('unix:///'):
        raise SystemExit('Acceptance requires a local Docker Engine on a Unix socket')


def verify():
    # A free port at preflight is not a reservation. Check the actual Engine
    # mapping before sending even the first automation or login credential.
    project = os.environ['COMPOSE_PROJECT_NAME']
    if not re.fullmatch(r'jewel-e2e-[0-9a-f]{20}', project):
        raise SystemExit('Invalid demo project')
    actual = subprocess.check_output(['docker', 'compose', 'port', 'jewel', '3000'],
                                     text=True, timeout=15).strip()
    if actual != os.environ['JEWEL_HTTP_BIND']:
        raise SystemExit('Demo controller did not publish the selected loopback port')


if __name__ == '__main__':
    if sys.argv[1:] == ['select']:
        selected = binding(os.getenv('JEWEL_HTTP_BIND', ''), os.getenv('JEWEL_E2E_URL', ''))
        local_engine()
        print(selected)
    elif sys.argv[1:] == ['verify']:
        verify()
    else:
        raise SystemExit('usage: demo_endpoint.py select|verify')
