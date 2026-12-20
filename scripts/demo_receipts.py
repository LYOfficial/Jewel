# SPDX-License-Identifier: GPL-3.0-or-later
"""Publish bounded evidence from the disposable deployment, never API or journal bodies."""
from contextlib import suppress
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time
from urllib.request import Request, urlopen


REASONS = (
    ('server_access_denied', 'authorization'), ('deployment config changed', 'config'),
    ('node.info failed', 'node_info'), ('upgrade jewel-node: git-build', 'git_capability'),
    ('upgrade jewel-node:', 'capability'), ('deployment staging quota', 'quota'),
    ('Git deployment node unavailable', 'git_base'), ('Git snapshot', 'git_bundle'),
    ('git archive failed', 'archive'), ('target rejected Git manifest', 'git_manifest'),
    ('invalid Git resume offset', 'git_offset'), ('invalid SSH link probe reply', 'link'),
    ('target rejected Git chunk', 'git_chunk'), ('invalid Git acknowledgement', 'git_ack'),
    ('target rejected Git snapshot', 'git_archive'), ('target Git archive mismatch', 'git_digest'),
    ('missing verified Git archive', 'git_receipt'), ('record already exists', 'conflict'),
    ('database error:', 'database'), ('deadline has elapsed', 'deadline'), ('node ', 'execution'),
    ('HTTP health check', 'http'), ('proxy health check', 'proxy'),
    ('step publish exited with status 21', 'stop'), ('step publish exited with status 22', 'listen'),
    ('step publish exited with status', 'stage'), ('deployment lease expired', 'expired'),
)

FIELDS = {
    'expected': 'Succeeded|RolledBack|NeedsHuman',
    'actual': 'Succeeded|RolledBack|NeedsHuman|Merged|Deploying|Verifying|RollingBack|stalled',
    'phase': 'bound|queued|awaiting_approval|transferring|executing|inspection|finished',
    'deployment': 'queued|awaiting_approval|deploying|failed|rolled_back|succeeded|rejected',
    'health': 'pending|failed|healthy|not_checked', 'outcome': 'Failed|RolledBack|RollbackFailed',
    'journal': 'absent|running|failed|interrupted|succeeded|rolled_back|rolling_back|rollback_failed|lease_expired|cancelled',
    'failure': 'preflight|deploy|verify', 'dropped_git': '0|1',
    'reason': '|'.join(['other', *(code for _, code in REASONS)]),
    **{k: '[0-9]{1,10}' for k in ('manifests', 'confirmed', 'total', 'resumed_at', 'wait_ms')},
}
PREFIX = 'Release diagnostic: '
REGISTRY_OK = ('Private registry: untrusted CA, anonymous and bad login rejected; '
               'SSH digest pull, Engine ID, audit, revocation, redaction and cleanup OK')
DIGEST_OK = ('Offline Compose: missing cache and identity mismatch blocked; '
             'switch, health rollback, replay, image IDs and cleanup OK')
RECOVERY_OK = ('Recovery OK: SSH dropped during verification, expiry, cancellation, renewal past original lease, '
               'replay and no late actions')
PROXY_OK = 'Proxy verification: forwarded-only 503 rolled back; HTTPS passed and lost verdict reconciled without a second switch OK'
RECOVERY_ERROR = re.compile(
    r'Recovery diagnostic: case=(?:setup|command|disconnect|cancel|renew|rollback_health|interrupted|unstable|deadline|'
    r'ports-incomplete|ports-local|ports-warn|ports-block|unknown) line=[0-9]{1,6} '
    r'state=(?:running|cancelling|rolling_back|rolled_back|succeeded|failed|rollback_failed|interrupted|lease_expired|cancelled|unknown) '
    r'failure=(?:preflight|deploy|verify|unknown) '
    r'reason=(?:timeout|json|rollback_health|lease_expired|cancelled|deadline|health|port_exposed|interrupted|assertion|other)'
)
ID = r'[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}'


def diagnostic(base, expected, actual, started):
    wait_ms = (time.monotonic_ns() - int(started)) // 1_000_000
    release = json.load(sys.stdin)
    deployment = release.get('deployment_id') or ''

    def read(kind, key):
        if not re.fullmatch(ID, key):
            return {}
        request = Request(f'{base}/api/v1/{kind}/{key}', headers={'Authorization': 'Bearer ' + os.environ['JEWEL_API_TOKEN']})
        try:
            with urlopen(request, timeout=5) as response:
                return json.load(response)
        except (OSError, ValueError):
            return {}

    detail = read('deployments', deployment)
    task = read('tasks', release.get('follow_up_task_id') or '')
    try:
        follow = json.loads(task.get('description', '{}'))
    except (TypeError, ValueError):
        follow = {}
    node = {}
    if re.fullmatch(ID, deployment):
        # Read only this deployment's journal, even when SSH itself is unavailable.
        with suppress(OSError, subprocess.SubprocessError, ValueError):
            node = json.loads(subprocess.check_output([
                'docker', 'compose', 'exec', '-T', 'sshd-deploy', 'python3', '-I', '-c', '''
import json, pathlib, sys
root = pathlib.Path('/home/jewel/.jewel')
path = root / 'deploys' / (sys.argv[1] + '.json')
j = json.loads(path.read_bytes()) if path.exists() else {'state': 'absent'}
print(json.dumps(dict(journal=j.get('state'), failure=j.get('failure_phase'),
                      dropped_git=int((root / 'dropped-git').exists()))))''', deployment,
            ], timeout=8, stderr=subprocess.DEVNULL))
    values = dict(detail.get('transfer') or {})
    values.update(node, expected=expected, actual=actual, phase=release.get('phase'), deployment=detail.get('state'),
                  health=detail.get('health'), outcome=follow.get('result'), wait_ms=wait_ms)
    text = str(follow.get('reason') or '')
    values['reason'] = next((code for prefix, code in REASONS if text.startswith(prefix)), 'other' if text else 'unknown')
    fields = []
    for key, pattern in FIELDS.items():
        value = str(values.get(key))
        fields.append(key + '=' + (value if re.fullmatch(pattern, value) else 'unknown'))
    print(PREFIX + ' '.join(fields))


def guest(image):
    steps = re.findall(r'^echo "(\[[0-9]+/16\] [^"]+)"$', Path(__file__).with_name('e2e-demo.sh').read_text(), re.M)
    step = probes = 0
    verified = passed = resumed = recovered = replayed = pulled = switched = proxied = failed = False
    pattern = ' '.join(f'{k}=(?:{v}|unknown)' for k, v in FIELDS.items())
    for raw in sys.stdin.buffer:
        line = raw.rstrip(b'\r\n').decode(errors='replace')
        if step < len(steps) and line == steps[step]:
            step += 1
        elif line == 'Verified controller image: ' + image:
            verified = True
        elif line == 'Deployment target: SSH, Git build and link OK' and step == 10:
            probes += 1
        elif re.fullmatch(r'Git bundle resumed at 524288; bytes, estimated ms, observed ms: [0-9]+ [0-9]+ [0-9]+', line):
            resumed = step == 10
        elif re.fullmatch(r'HTTP 503 triggered rollback to [a-f0-9]{40}; follow-up task ' + ID, line):
            recovered = step == 10 and resumed and probes == 2
        elif line == RECOVERY_OK:
            replayed = step == 13 and recovered
        elif line == REGISTRY_OK:
            pulled = step == 14 and replayed
        elif line == DIGEST_OK:
            switched = step == 14 and pulled
        elif line == PROXY_OK:
            proxied = step == 16 and switched
        elif line == 'E2E demo passed (16/16)':
            passed = step == 16 and proxied
        elif re.fullmatch(r'::error file=scripts/e2e-demo\.sh,line=[0-9]+::Compose acceptance (assertion failed|exited with status [0-9]+)', line):
            failed = True
        elif re.fullmatch(r'No plaintext demo keys: [0-9]+ API responses, [0-9]+ log rows, [0-9]+ checkpoints, service logs, SQLite/WAL and worker/trusted/deploy state OK', line):
            pass
        elif line.startswith('qdisc netem ') and 'delay 200ms loss 2% rate 2Mbit' in line:
            line = 'qdisc netem delay 200ms loss 2% rate 2Mbit'
        elif (re.fullmatch(r'Registry diagnostic: module=(?:main|checks|seed|digest) line=[0-9]{1,5}', line)
              or RECOVERY_ERROR.fullmatch(line) or re.fullmatch(PREFIX + pattern, line)):
            failed = True
        else:
            continue
        print(line, flush=True)
    if failed or not (step == len(steps) == 16 and verified and recovered and passed):
        raise SystemExit('Incomplete guest demo receipts')


if __name__ == '__main__':
    if sys.argv[1] == 'release':
        diagnostic(*sys.argv[2:])
    else:
        guest(sys.argv[1])
