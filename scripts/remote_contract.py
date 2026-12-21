# SPDX-License-Identifier: GPL-3.0-or-later
"""Verify real Compose SSH and Engine exchanges without logging their payloads."""
import json
import os
import sys
from urllib.request import Request, urlopen


# The standalone API fixture checks denials for these routes. Only an actual
# SSH worker and a deployment Engine can supply their success receipts.
SSH = {'probe', 'install-node', 'node-update', 'key-rotation', 'revoke'}
ENGINE = {'docker'}
# The isolated KVM guest exercises privileged package installation. Compose
# does not have to grant sudo to any of its ordinary SSH accounts.
REMOTE = SSH | ENGINE | {'prepare-worker'}
ARTIFACTS = {'upload': ('/api/v1/jobs/{id}/artifacts', 'post'),
             'download': ('/api/v1/jobs/{id}/artifacts/{digest}', 'get')}
EXECUTION = {'execute': ('/api/v1/jobs/{id}/execute', 'post')}
WORKSPACE = {name: ('/api/v1/runs/{id}/takeover/' + name, 'post') for name in ('list', 'file', 'commit')}
HARNESS = {'adapt': ('/api/v1/models/{id}/adapt', 'post'),
           'cancel-trial': ('/api/v1/models/{id}/adapt/{report}/cancel', 'post')}
PROXY = {'approve-proxy': ('/api/v1/proxy', 'post'), 'change-proxy': ('/api/v1/proxy/{host}', 'post'),
         'expose': ('/api/v1/deployments/{id}/expose', 'get')}
SITES = {'sites': ('/api/v1/deployments/{id}/sites', 'get')}
DEPLOYMENT = {'deploy-' + op: ('/api/v1/deployments/{id}/' + op, 'post') for op in ('execute', 'status', 'cancel', 'renew')}
ROUTES = {name: ('/api/v1/servers/{id}/' + name, 'post') for name in REMOTE} | ARTIFACTS | EXECUTION | WORKSPACE | HARNESS | PROXY | DEPLOYMENT | SITES


class RemoteContract:
    def __init__(self, base, token):
        self.enabled = os.getenv('JEWEL_E2E_OPENAPI') == '1'
        if not self.enabled:
            return
        from jsonschema import Draft202012Validator
        req = Request(base + '/api/v1/openapi.json', headers={'Authorization': 'Bearer ' + token})
        with urlopen(req, timeout=10) as response:
            spec = json.load(response)
        self.validator = Draft202012Validator(spec)
        self.operations = {name: spec['paths'][path][verb] for name, (path, verb) in ROUTES.items()}
        self.operations['proxy-settings'] = spec['paths']['/api/v1/proxy']['get']
        self.successes = set()

    def check(self, name, body, status, result):
        if not self.enabled or name not in self.operations:
            return
        op = self.operations[name]

        def validate(part, data):
            schema = part['content']['application/json']['schema']
            issue = next(self.validator.evolve(schema=schema).iter_errors(data), None)
            if issue:
                raise AssertionError((name, status, list(issue.path), list(issue.schema_path)))

        if status >= 400:
            # Invalid requests are intentional in denial and extractor tests.
            validate(op['responses'].get(str(status), op['responses']['default']), result)
            assert result['details']['http_status'] == status
        elif status in (200, 202):
            if 'requestBody' in op:
                validate(op['requestBody'], body)
            validate(op['responses'][str(status)], result)
            if status == 200 or name == 'adapt' or result['status'] == 200:
                self.successes.add((name, status))

    def require(self, names, streamed=False):
        if self.enabled:
            accepted = {'adapt'} | ({'install-node', 'node-update'} if streamed else set())
            required = {(name, 202 if name in accepted else 200) for name in names}
            assert required <= self.successes, required - self.successes
            print('OpenAPI live receipts:', sorted(self.successes), file=sys.stderr)
