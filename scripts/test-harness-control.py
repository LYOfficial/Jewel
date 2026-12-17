# SPDX-License-Identifier: GPL-3.0-or-later
"""Cancel a real worker trial before the full Compose benchmark."""
import json
import sys
import time
from urllib.request import Request, urlopen
from uuid import UUID

from remote_contract import HARNESS, RemoteContract


def main(base, model):
    token = sys.stdin.readline().strip()
    contract = RemoteContract(base, token)

    def call(path, action=None, body=None):
        req = Request(f'{base}/api/v1/models/{model}/{path}', method='POST' if action else 'GET',
                      headers={'Authorization': 'Bearer '+token, 'Content-Type': 'application/json'},
                      data=json.dumps(body).encode() if body else None)
        with urlopen(req, timeout=10) as response:
            assert response.status == (202 if action == 'adapt' else 200)
            assert response.headers['Cache-Control'] == 'private, no-store'
            result = json.load(response)
            if action:
                contract.check(action, body, response.status, result)
            return result

    plan = call('adapt')
    assert plan['model_id'] == model
    body = dict(confirm=True, profiles=plan['profiles'], repeats=3, cents_per_million=0,
                max_cents=0, expected_revision=plan['revision'])
    report = call('adapt', 'adapt', body)['id']
    assert str(UUID(report)) == report
    assert call(f'adapt/{report}/cancel', 'cancel-trial') == {'status': 'cancelling'}
    deadline = time.monotonic() + 45
    while True:
        item = call('adaptation-reports')['items'][0]
        assert item['id'] == report and item['model_id'] == model
        if item['status'] == 'cancelled':
            break
        assert item['status'] == 'cancelling' and time.monotonic() < deadline
        time.sleep(0.25)
    after = call('adapt')
    assert after['harness'] == plan['harness'] and after['revision'] != plan['revision']
    contract.require(HARNESS)
    print('Worker trial cancelled, slot released and original Harness preserved')


if __name__ == '__main__':
    main(*sys.argv[1:])
