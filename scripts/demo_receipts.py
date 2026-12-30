# SPDX-License-Identifier: GPL-3.0-or-later
"""Publish bounded evidence from the disposable deployment, never API or journal bodies."""
from contextlib import suppress
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from threading import Timer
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
NODE_CREATE_OK = 'SSH first install: interrupted at 262161, no executable, reused 262144, published and cleaned OK'
NODE_RESUME_OK = 'SSH node resume: interrupted at 262161, old node intact, read-only check matched 262144, reused 262144, published and cleaned OK'
NODE_OFFLINE_OK = 'SSH node offline: private copy, under 1 MiB received, backup, reprobe, replay refusal and cleanup OK'
TMPFS_OK = 'Job tmpfs: 64 MiB cumulative ENOSPC, concurrent isolation, reuse and cleanup OK'
SLOT_OK = 'Workspace slot budget: exact byte receipt, shared steps, live stop, final scan and scoped cleanup OK'
REGION_OK = 'Worker regions: both cross-region assignments matched the retry logs and bound target OK'
CONTAINER_HISTORY_OK = 'Container metrics Engine: private sample survived restart, container isolation and read-only history OK'
WORKSPACE_OK = 'Workflow workspace budget: 193 MiB across three slots, automatic and manual stops, logs and cleanup OK'
ARTIFACT_QUOTA_OK = 'Workflow artifact quota: full size reserved, HTTP 507 and no worker files OK'
CHECK_PREVIEW_OK = 'Check preview: successful sandbox page matched the pre-merge job, attempt and both Git revisions OK'
REGISTRY_OK = ('Private registry: untrusted CA, anonymous and bad login rejected; '
               'SSH digest pull, Engine ID, audit, revocation, redaction and cleanup OK')
DIGEST_OK = ('Offline Compose: missing cache and identity mismatch blocked; '
             'switch, health rollback, replay, image IDs and cleanup OK')
RECOVERY_OK = ('Recovery OK: SSH dropped during verification, expiry, cancellation, renewal past original lease, '
               'replay and no late actions')
PROXY_OK = 'Proxy verification: forwarded-only 503 rolled back; HTTPS passed and lost verdict reconciled without a second switch OK'
SITES_OK = 'Deployment sites: previous and rolled-back versions withheld, verified HTTPS release matched Git and Run OK'
WORKERS_OK = 'Worker proof: two ordinary SSH sandboxes, dedicated trusted report, distinct pins and cleanup OK'
FIXTURE_SOURCE = re.compile(
    r'Fixture source: (?:(?:mock-llm|demo-engine|registry) (?:public\.ecr\.aws|mirror\.gcr\.io|docker\.io)|pebble ghcr\.io)'
)
RECOVERY_ERROR = re.compile(
    r'Recovery diagnostic: case=(?:setup|command|disconnect|cancel|renew|rollback_health|interrupted|unstable|deadline|'
    r'ports-incomplete|ports-local|ports-warn|ports-block|unknown) line=[0-9]{1,6} '
    r'state=(?:running|cancelling|rolling_back|rolled_back|succeeded|failed|rollback_failed|interrupted|lease_expired|cancelled|unknown) '
    r'failure=(?:preflight|deploy|verify|unknown) '
    r'reason=(?:timeout|json|rollback_health|lease_expired|cancelled|deadline|health|port_exposed|interrupted|assertion|other)'
)
ID = r'[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}'
ENGINE_EXITS = ('0', '1', '2', '125', '126', '127', '137', '139', '143')
ENGINE_REASONS = {
    'config_missing': (b'daemon.json: no such file or directory', b'daemon.json not found'),
    'config': (b'unable to configure', b'unknown flag', b'invalid configuration', b'daemon.json'),
    'entrypoint': (b'dind: not found', b'docker-init: not found', b'dockerd: not found', b'exec format error'),
    'disk': (b'no space left on device', b'disk quota exceeded'),
    'cgroup': (b'/sys/fs/cgroup', b'cgroup mountpoint', b'failed to create cgroup'),
    'socket': (b'failed to load listeners', b'failed to create unix socket', b'address already in use'),
    'storage': (b'graphdriver', b'storage driver', b'storage-driver'),
    'network': (b'failed to create nat chain', b'network controller', b'bridge network', b'iptables failed'),
    'permission': (b'permission denied', b'operation not permitted', b'read-only file system'),
    'containerd': (b'failed to start containerd', b'failed to dial containerd'),
    'daemon': (b'failed to start daemon',),
}
ENGINE_ERROR = re.compile(
    'Demo engine diagnostic: exit=(?:' + '|'.join(ENGINE_EXITS) + '|other|unknown) '
    'reason=(?:' + '|'.join(ENGINE_REASONS) + '|running|unknown|unavailable)'
)


def engine_logs(ident):
    # dockerd writes to stderr. Bound even a single oversized line, without a log file.
    with subprocess.Popen(['docker', 'logs', '--tail', '40', ident], stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as proc:
        timer = Timer(5, proc.kill)
        timer.start()
        try:
            data = proc.stdout.read(65536)
            return data if len(data) == 65536 or proc.wait() == 0 else b''
        finally:
            timer.cancel()
            proc.kill()


def engine_reason(logs, default):
    for line in reversed(logs.lower().splitlines()):
        for reason, markers in ENGINE_REASONS.items():
            if any(marker in line for marker in markers):
                return reason
    return default


def engine_diagnostic():
    project = os.environ.get('COMPOSE_PROJECT_NAME', '')
    code, reason = 'unknown', 'unavailable'

    def read(*args):
        return subprocess.check_output(['docker', *args], stdin=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL, timeout=5).decode('ascii').strip()

    # Use the lease's exact Compose labels, then pin both reads to one full ID.
    if re.fullmatch('jewel-e2e-[0-9a-f]{20}', project):
        with suppress(OSError, subprocess.SubprocessError, ValueError):
            ident = read('ps', '-aq', '--no-trunc', '--filter', 'label=com.docker.compose.project=' + project,
                         '--filter', 'label=com.docker.compose.service=demo-engine')
            if re.fullmatch('[0-9a-f]{64}', ident):
                state = read('inspect', '--type', 'container', '--format', '{{.State.Status}} {{.State.ExitCode}}', ident)
                if re.fullmatch(r'exited [0-9]{1,3}', state):
                    value = state.split()[1]
                    code = value if value in ENGINE_EXITS else 'other'
                reason = 'running' if state == 'running 0' else 'unknown'
                reason = engine_reason(engine_logs(ident), reason)
    print(f'Demo engine diagnostic: exit={code} reason={reason}')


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
    node_created = node_resumed = offline = tmpfs = False
    sources = set()
    slot = artifact_quota = preview = region = workspace = history = sites = workers = False
    verified = passed = resumed = recovered = replayed = pulled = switched = proxied = failed = False
    pattern = ' '.join(f'{k}=(?:{v}|unknown)' for k, v in FIELDS.items())
    for raw in sys.stdin.buffer:
        line = raw.rstrip(b'\r\n').decode(errors='replace')
        if step < len(steps) and line == steps[step]:
            step += 1
        elif FIXTURE_SOURCE.fullmatch(line):
            service = line.split()[2]
            if step != 1 or service in sources:
                failed = True
            sources.add(service)
        elif line == 'Verified controller image: ' + image:
            verified = True
        elif line == NODE_CREATE_OK:
            if node_created or step != 3 or slot:
                failed = True
            node_created = True
        elif line == NODE_RESUME_OK:
            if node_resumed or step != 3 or not node_created or slot:
                failed = True
            node_resumed = True
        elif line == NODE_OFFLINE_OK:
            if offline or step != 3 or not node_resumed or tmpfs:
                failed = True
            offline = True
        elif line == TMPFS_OK:
            if tmpfs or step != 3 or not offline or slot:
                failed = True
            tmpfs = True
        elif line == SLOT_OK:
            if slot or step != 3 or not tmpfs:
                failed = True
            slot = True
        elif line == REGION_OK:
            if region or step != 9:
                failed = True
            region = True
        elif line == WORKSPACE_OK:
            if workspace or step != 12:
                failed = True
            workspace = True
        elif line == ARTIFACT_QUOTA_OK:
            if artifact_quota or step != 7:
                failed = True
            artifact_quota = True
        elif line == CHECK_PREVIEW_OK:
            if preview or step != 7 or not artifact_quota:
                failed = True
            preview = True
        elif line == 'Deployment target: SSH, Git build and link OK' and step == 10:
            probes += 1
        elif re.fullmatch(r'Git bundle resumed at 524288; bytes, estimated ms, observed ms: [0-9]+ [0-9]+ [0-9]+', line):
            resumed = step == 10
        elif re.fullmatch(r'HTTP 503 triggered rollback to [a-f0-9]{40}; follow-up task ' + ID, line):
            recovered = step == 10 and resumed and probes == 2
        elif line == RECOVERY_OK:
            replayed = step == 13 and recovered
        elif line == CONTAINER_HISTORY_OK:
            if history or step != 14 or not replayed or pulled:
                failed = True
            history = True
        elif line == REGISTRY_OK:
            if not history:
                failed = True
            pulled = step == 14 and replayed
        elif line == DIGEST_OK:
            switched = step == 14 and pulled
        elif line == PROXY_OK:
            if proxied or workers:
                failed = True
            proxied = step == 16 and switched
        elif line == SITES_OK:
            if sites or step != 16 or not proxied or workers:
                failed = True
            sites = True
        elif line == WORKERS_OK:
            if workers or step != 16 or not sites:
                failed = True
            workers = True
        elif line == 'E2E demo passed (16/16)':
            if passed or step != 16 or not proxied or not workers:
                failed = True
            passed = True
        elif re.fullmatch(r'::error file=scripts/e2e-demo\.sh,line=[0-9]+::Compose acceptance (assertion failed|exited with status [0-9]+)', line):
            failed = True
        elif re.fullmatch(r'No plaintext demo keys: [0-9]+ API responses, [0-9]+ log rows, [0-9]+ checkpoints, service logs, SQLite/WAL and worker/trusted/deploy state OK', line):
            pass
        elif line.startswith('qdisc netem ') and 'delay 200ms loss 2% rate 2Mbit' in line:
            line = 'qdisc netem delay 200ms loss 2% rate 2Mbit'
        elif (re.fullmatch(r'Registry diagnostic: module=(?:main|checks|seed|digest) line=[0-9]{1,5}', line)
              or ENGINE_ERROR.fullmatch(line) or RECOVERY_ERROR.fullmatch(line) or re.fullmatch(PREFIX + pattern, line)):
            failed = True
        else:
            continue
        print(line, flush=True)
    if failed or len(sources) != 4 or not (step == len(steps) == 16 and verified and slot and preview and region
                                          and recovered and workspace and history and passed):
        raise SystemExit('Incomplete guest demo receipts')


if __name__ == '__main__':
    if sys.argv[1] == 'release':
        diagnostic(*sys.argv[2:])
    elif sys.argv[1:] == ['engine']:
        engine_diagnostic()
    else:
        guest(sys.argv[1])
