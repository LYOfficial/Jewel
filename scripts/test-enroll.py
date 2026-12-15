# SPDX-License-Identifier: GPL-3.0-or-later
"""Use disposable Compose accounts and verify the independent SSH key hand-off."""
import json
import os
import subprocess
import sys
from urllib.error import HTTPError
from urllib.request import Request, urlopen


def main(base, role, name, fingerprint):
    assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')
    token = sys.stdin.readline().strip()
    host = 'sshd-' + role

    def compose(service, *args, data=None):
        return subprocess.check_output(['docker', 'compose', 'exec', '-T', service, *args],
                                       input=data, text=True, timeout=20)

    def post(path, body, expected, auth=token):
        request = Request(base + '/api/v1/servers' + path, json.dumps(body).encode(),
                          {'Content-Type': 'application/json', 'Authorization': 'Bearer ' + auth})
        try:
            response = urlopen(request, timeout=45)
        except HTTPError as error:
            response = error
        with response:
            result = json.load(response)
            assert response.status == expected, (role, response.status, result.get('error'))
            assert 'login' not in result and 'password' not in result and 'private_key' not in result
            return result

    address = dict(host=host, port=22)
    post('/identity', address, 403, os.environ['JEWEL_API_TOKEN'])
    assert post('/identity', address, 200) == {'fingerprint': fingerprint}
    if role == 'worker':
        password = os.environ['DEMO_WORKER_PASSWORD']
        compose(host, 'chpasswd', data='jewel:' + password + '\n')
        login = dict(method='password', password=password)
    else:
        login = dict(method='private_key', private_key=compose('jewel', 'cat', '/data/demo_ed25519'))
    request = dict(**address, name=name, user='jewel', role=role, capacity=2, region='local', labels=['linux'],
                   host_key_fingerprint=fingerprint, host_key_confirmed=True, login=login)
    path = '/home/jewel/.ssh/authorized_keys'
    before = compose(host, 'cat', path)
    post('', dict(request, host_key_confirmed=False), 400)
    post('', dict(request, host_key_fingerprint='SHA256:mismatch'), 409)
    assert compose(host, 'cat', path) == before
    result = post('', request, 201)
    keys = compose(host, 'cat', path)
    assert keys.startswith(before) and keys.count(' jewel-') == 1 and ' jewel-' + result['id'] in keys
    post('', request, 400)
    assert compose(host, 'cat', path).split() == keys.split()
    if role == 'worker':
        compose(host, 'passwd', '-d', 'jewel')
    print(json.dumps(result))


if __name__ == '__main__':
    main(*sys.argv[1:])
