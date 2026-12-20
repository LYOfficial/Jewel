# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise deployment B via independent SSH channels inside the demo project."""
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import traceback
from urllib.parse import urlsplit


SSH = ['ssh', '-T', '-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes',
       '-o', 'UserKnownHostsFile=/data/demo_known_hosts', '-i', '/data/demo_ed25519',
       'jewel@sshd-deploy', '.jewel/bin/jewel-node']


class RecoveryDiagnostic:
    def __init__(self):
        self.begin('setup')

    def begin(self, case):
        self.case = case
        self.journal = {}

    def report(self, error):
        def field(value, allowed):
            return value if value in allowed.split() else 'unknown'

        line = next((f.lineno for f in reversed(traceback.extract_tb(error.__traceback__)) if f.filename == __file__), 0)
        case = field(self.case, 'setup command disconnect cancel renew rollback_health interrupted unstable deadline '
                                'ports-incomplete ports-local ports-warn ports-block')
        journal = self.journal if isinstance(self.journal, dict) else {}
        state = field(journal.get('state'), 'running cancelling rolling_back rolled_back succeeded failed '
                                            'rollback_failed interrupted lease_expired cancelled')
        failure = field(journal.get('failure_phase'), 'preflight deploy verify')
        detail = str(journal.get('last_error') or '')
        if isinstance(error, subprocess.TimeoutExpired):
            reason = 'timeout'
        elif isinstance(error, json.JSONDecodeError):
            reason = 'json'
        elif isinstance(error, AssertionError):
            reason = next((code for text, code in (
                ('rollback: health:', 'rollback_health'), ('lease expired', 'lease_expired'),
                ('cancelled', 'cancelled'), ('timed out', 'deadline'), ('health', 'health'),
                ('port_exposed', 'port_exposed'), ('interrupted', 'interrupted'),
            ) if text in detail), 'assertion')
        else:
            reason = 'other'
        print(f'Recovery diagnostic: case={case} line={line} state={state} failure={failure} reason={reason}',
              file=sys.stderr, flush=True)


diagnostic = RecoveryDiagnostic()


def compose(service, *args, data=None, expected=0):
    result = subprocess.run(['docker', 'compose', 'exec', '-T', service, *args],
                            input=data, text=True, stdout=subprocess.PIPE, timeout=25)
    assert result.returncode in (expected if isinstance(expected, tuple) else (expected,)), (result.returncode, result.stdout)
    return result.stdout


def request_line(method, params):
    return json.dumps(dict(id=1, method='deploy.' + method, params=params)) + '\n'


def rpc(method, params, interrupted=False, broken_engine=False):
    command = SSH.copy()
    if broken_engine:
        command[-1] = 'JEWEL_DOCKER_SOCKET=/dev/null .jewel/bin/jewel-node'
    # An SSH login shell may exec the node directly (signal) or report 128+9.
    output = compose('jewel', *command, data=request_line(method, params), expected=(137, 255) if interrupted else 0)
    if interrupted:
        assert not output
        return
    response = json.loads(output)
    assert response['id'] == 1 and isinstance(response.get('result'), dict), response
    diagnostic.journal = response['result']
    return response['result']


# Only the first line goes to SSH. The second is a control message for its
# parent in the controller container, not for docker compose or the node.
DISCONNECT = '''IFS= read -r request
(exec "$@" <<EOF
$request
EOF
) &
client=$!
action=abort
IFS= read -r action || action=abort
kill -KILL "$client"
status=0
wait "$client" 2>/dev/null || status=$?
test "$action" = disconnect && test "$status" = 137'''

# A pending action is only intent. Wait for the actual command on the target,
# then read its atomic journal. Reconcile would fence a not-yet-delivered plan.
WAIT_VERIFY = '''import json, pathlib, sys, time
root = pathlib.Path('/home/jewel/.jewel')
case = sys.argv[1]
started = root / (case + '-actions.started')
path = root / 'deploys' / (case + '.json')
deadline = time.monotonic() + 15
while True:
    ready = started.exists() and started.read_text() == 'started\\n'
    journal = json.loads(path.read_bytes()) if path.exists() else {}
    if ready or journal.get('state', 'running') != 'running' or time.monotonic() >= deadline:
        print(json.dumps([ready, journal, (root / 'current').read_text()]))
        break
    time.sleep(.05)'''


def assert_verifying(journal, identity):
    assert all(journal[key] == value for key, value in identity.items()), journal
    assert journal['state'] == 'running' and journal['completed_steps'] == ['switch'], journal
    assert journal.get('pending_action') == dict(phase='verify'), journal
    assert isinstance(journal['lease_expires_at'], int) and journal['lease_expires_at'] > time.time(), journal


def disconnect_plan(params, identity):
    assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')
    command = ['docker', 'compose', 'exec', '-T', 'jewel', 'sh', '-ec', DISCONNECT, 'drop-client', *SSH]
    with subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE) as channel:
        action = b'abort\n'
        try:
            channel.stdin.write(request_line('plan', params).encode())
            channel.stdin.flush()
            ready, journal, current = json.loads(compose('sshd-deploy', 'python3', '-I', '-c', WAIT_VERIFY,
                                                         identity['deployment_id']))
            diagnostic.journal = journal
            assert ready and current == identity['revision'], journal
            assert_verifying(journal, identity)
            assert channel.poll() is None
            action = b'disconnect\n'
        finally:
            try:
                output, _ = channel.communicate(action, timeout=10)
            except subprocess.TimeoutExpired:
                channel.kill()
                raise
        assert channel.returncode == 0 and not output, (channel.returncode, output)
    result = rpc('reconcile', identity)
    assert_verifying(result, identity)
    assert result == journal, result
    return result


def check_disconnect(params, identity, marker):
    case = identity['deployment_id']
    result = disconnect_plan(params, identity)
    assert compose('sshd-deploy', 'cat', '/home/jewel/.jewel/current') == identity['revision']
    old_expiry = result['lease_expires_at']
    release = '/home/jewel/' + marker + '.release'
    if case == 'cancel':
        result = rpc('cancel', dict(deployment_id=case))
        assert result['state'] == 'cancelling', result
    elif case == 'renew':
        renewed = rpc('renew', dict(deployment_id=case, lease_seconds=30))
        assert_verifying(renewed, identity)
        assert renewed['lease_expires_at'] > old_expiry, renewed
        # The guest and its containers share CLOCK_REALTIME. Keep the probe
        # blocked past the original epoch expiry and the node's 200ms tick.
        delay = old_expiry + 1 - time.time()
        assert delay <= params['lease_seconds'] + 1, delay
        time.sleep(max(0, delay))
        assert time.time() > old_expiry
        result = rpc('reconcile', identity)
        assert_verifying(result, identity)
        assert result == renewed, result
        compose('sshd-deploy', 'touch', release)
    deadline = time.monotonic() + 20
    while result['state'] in ('running', 'cancelling', 'rolling_back') and time.monotonic() < deadline:
        time.sleep(.3)
        result = rpc('reconcile', identity)
    if case != 'renew':
        reason = 'cancelled' if case == 'cancel' else 'lease expired'
        assert result['failure_phase'] == 'verify' and reason in result['last_error'], result
        if case == 'disconnect':
            assert time.time() >= old_expiry
        # Give a leaked verifier a chance to leave evidence even if curl fails.
        assert result['state'] == 'rolled_back', result
        compose('sshd-deploy', 'touch', release)
    return result


def main(good, broken):
    diagnostic.begin('setup')
    key = compose('sshd-deploy', 'cat', '/etc/ssh/ssh_host_ed25519_key.pub')
    # Pin once in the disposable project volume: the controller restarts before Compose checks.
    compose('jewel', 'sh', '-ec', 'umask 077; cat > /data/demo_known_hosts', data='sshd-deploy ' + key)
    restore = ['python3', '/usr/local/bin/demo-release', 'restore']
    # Match scripts/demo-service/.jewel/jewel.yml, including startup retries.
    healthy = dict(kind='http', host='127.0.0.1', port=8080, path='/healthz', timeout_ms=2000,
                   attempts=6, consecutive_successes=2, interval_ms=200)
    for case in ('command', 'disconnect', 'cancel', 'renew', 'rollback_health'):
        diagnostic.begin(case)
        active = case in ('disconnect', 'cancel', 'renew')
        identity = dict(deployment_id=case, revision=broken, plan_id='release-' + case)
        marker = '.jewel/' + case + '-actions'
        switch = dict(id='switch', command=restore, environment={'JEWEL_ROLLBACK_REVISION': broken})
        rollback = dict(id='restore', command=restore, environment={'JEWEL_ROLLBACK_REVISION': good})
        record = dict(id='record', command=['sh', '-ec', 'echo rollback >> ' + marker])
        plan = dict(plan_id=identity['plan_id'], revision=broken, steps=[switch],
                    rollback_steps=[rollback, record], rollback_health_check=healthy)
        if not active:
            plan['steps'].append(dict(id='fail', command=['sh', '-c', 'echo private-diagnostic >&2; exit 7']))
            if case == 'rollback_health':
                plan['rollback_health_check'] = dict(kind='command', command=['false'], timeout_ms=1000)
        else:
            if case == 'renew':
                switch['environment']['JEWEL_ROLLBACK_REVISION'] = good
                identity['revision'] = plan['revision'] = good
            probe = '''echo started >> "$1.started"
while ! test -f "$1.release"; do sleep .05; done
echo released >> "$1.started"
curl -fsS http://127.0.0.1:8080/healthz
echo verified >> "$1"'''
            plan['health_check'] = dict(kind='command', command=['sh', '-ec', probe, 'verify', marker],
                                        attempts=1, timeout_ms=45000)
        params = dict(deployment_id=case, plan=plan, lease_seconds=10)
        if active:
            result = check_disconnect(params, identity, marker)
        else:
            result = rpc('plan', params)
            assert result['failure_phase'] == 'deploy' and 'status 7' in result['last_error'], result
            assert 'private-diagnostic' not in str(result)
        expected = {'renew': 'succeeded', 'rollback_health': 'rollback_failed'}.get(case, 'rolled_back')
        assert result['state'] == expected and result['lease_expires_at'] is None, result
        assert 'pending_action' not in result, result
        assert result.get('completed_rollback_steps', []) == ([] if case == 'renew' else ['restore', 'record']), result
        if case == 'rollback_health':
            assert 'rollback: health:' in result['last_error'], result
        assert rpc('plan', params) == rpc('reconcile', identity) == result
        assert compose('sshd-deploy', 'cat', '/home/jewel/.jewel/current') == good
        action = 'verified' if case == 'renew' else 'rollback'
        assert compose('sshd-deploy', 'cat', '/home/jewel/' + marker) == action + '\n'
        if active:
            progress = 'started\nreleased\n' if case == 'renew' else 'started\n'
            assert compose('sshd-deploy', 'cat', '/home/jewel/' + marker + '.started') == progress
        print(case, expected, 'and journal replay OK', flush=True)
    # Both gates have been open for the entire renewal and rollback-health cases.
    for case in ('cancel', 'disconnect'):
        diagnostic.begin(case)
        assert compose('sshd-deploy', 'cat', f'/home/jewel/.jewel/{case}-actions') == 'rollback\n'
        assert compose('sshd-deploy', 'cat', f'/home/jewel/.jewel/{case}-actions.started') == 'started\n'
    diagnostic.begin('interrupted')
    check_interrupted_rollback(good)
    check_health_policy(good)
    check_ports(good)
    print('Recovery OK: SSH dropped during verification, expiry, cancellation, renewal past original lease, replay and no late actions', flush=True)


def check_ports(revision):
    # Only inside the disposable SSH target (no host port mappings). The
    # process exits on a marker or a short deadline, even on test failure.
    diagnostic.begin('ports-incomplete')
    assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')
    plan = dict(plan_id='release-ports-incomplete', revision=revision,
                steps=[dict(id='switch', command=['touch', '.jewel/unexpected-switch'])],
                rollback_steps=[dict(id='restore', command=['touch', '.jewel/unexpected-restore'])])
    request = dict(deployment_id='ports-incomplete', plan=plan, lease_seconds=20, port_policy=dict(block=True, declared=[]))
    failed = rpc('plan', request, broken_engine=True)
    assert failed['state'] == 'failed' and failed['failure_phase'] == 'preflight', failed
    assert failed['port_audit'] == dict(block=True, complete=False, port_exposed=[]), failed
    assert rpc('plan', request) == failed
    for action in ('switch', 'restore'):
        compose('sshd-deploy', 'test', '!', '-e', '/home/jewel/.jewel/unexpected-' + action)
    for case, block, host in [('local', True, '127.0.0.1'), ('warn', False, '0.0.0.0'), ('block', True, '0.0.0.0')]:
        name = 'ports-' + case
        diagnostic.begin(name)
        marker = '.jewel/' + name
        launch = '''import os, socket, time, pathlib, sys
s = socket.socket()
s.bind((sys.argv[1], 0))
s.listen()
with open(sys.argv[2]+'.actions', 'a') as f: print('switch', file=f)
if os.fork(): os._exit(0)
os.setsid()
os.close(1)
os.close(2)
pathlib.Path(sys.argv[2]).write_text(str(s.getsockname()[1]))
for _ in range(300):
    if pathlib.Path(sys.argv[2]+'.stop').exists(): break
    time.sleep(.1)'''
        plan = dict(plan_id='release-' + name, revision=revision,
                    steps=[dict(id='switch', command=['python3', '-I', '-c', launch, host, marker])],
                    health_check=dict(kind='command', command=['test', '-s', marker], attempts=10, interval_ms=100),
                    rollback_steps=[dict(id='restore', command=['sh', '-ec',
                        f'echo restore >> {marker}.actions; touch {marker}.stop'])])
        request = dict(deployment_id=name, plan=plan, lease_seconds=20, port_policy=dict(block=block, declared=[8080]))
        try:
            result = rpc('plan', request)
            audit = result['port_audit']
            assert audit['complete'] and audit['block'] == block, result
            port = compose('sshd-deploy', 'cat', '/home/jewel/' + marker)
            findings = audit['port_exposed']
            assert [i['address'] for i in findings] == ([] if case == 'local' else ['0.0.0.0:' + port]), result
            if case == 'block':
                assert result['state'] == 'rolled_back' and result['last_error'] == 'port_exposed', result
                assert result['completed_rollback_steps'] == ['restore'], result
            else:
                assert result['state'] == 'succeeded', result
            assert rpc('reconcile', dict(deployment_id=name, plan_id=plan['plan_id'], revision=revision)) == result == rpc('plan', request)
            expected = 'switch\nrestore\n' if case == 'block' else 'switch\n'
            assert compose('sshd-deploy', 'cat', '/home/jewel/' + marker + '.actions') == expected
        finally:
            compose('sshd-deploy', 'touch', '/home/jewel/' + marker + '.stop')
    print('Port audit: loopback accepted, new listener warned or rolled back, replay preserved the receipt')


def check_health_policy(revision):
    for case in ('unstable', 'deadline'):
        diagnostic.begin(case)
        marker = f'.jewel/{case}-probes'
        probe = f'echo probe >> {marker}; test "$(wc -l < {marker})" != 2'
        # A single 200-equivalent success must not promote the deployment. A
        # timeout while waiting for stability must still permit verified rollback.
        health = dict(kind='command', command=['sh', '-ec', probe], attempts=3,
                      consecutive_successes=2, interval_ms=100 if case == 'unstable' else 10000)
        rollback = dict(kind='command', command=['sh', '-ec', 'echo checked >> ' + marker],
                        attempts=2, consecutive_successes=2)
        # The budget includes preflight and durable journal writes on the guest
        # disk. Allow the first probe to start but never the second one.
        plan = dict(plan_id='release-' + case, revision=revision, timeout_seconds=5 if case == 'deadline' else 10,
                    steps=[dict(id='prepare', command=['true'])], health_check=health,
                    rollback_steps=[dict(id='restore', command=['sh', '-ec', 'echo restored >> ' + marker])],
                    rollback_health_check=rollback)
        params = dict(deployment_id=case, plan=plan, lease_seconds=30)
        result = rpc('plan', params)
        assert result['state'] == 'rolled_back' and result['failure_phase'] == 'verify', result
        assert ('timed out' if case == 'deadline' else 'status 1') in result['last_error'], result
        assert result == rpc('plan', params)
        expected = 'probe\n' * (1 if case == 'deadline' else 2) + 'restored\nchecked\nchecked\n'
        assert compose('sshd-deploy', 'cat', '/home/jewel/' + marker) == expected
    print('Unstable checks and deadline during verification: single rollback and two consecutive recovery checks OK')


def check_interrupted_rollback(revision):
    # Only this process's direct parent in the disposable target is stopped.
    assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')
    identity = dict(deployment_id='interrupted', plan_id='release-interrupted', revision=revision)
    marker = '/home/jewel/.jewel/rollback-progress'
    stop = '''import os, signal, pathlib
parent = os.getppid()
assert pathlib.Path(f'/proc/{parent}/exe').resolve() == pathlib.Path('/home/jewel/.jewel/bin/jewel-node')
with open('/home/jewel/.jewel/rollback-progress', 'a') as f: print('partial', file=f)
os.kill(parent, signal.SIGKILL)'''
    plan = dict(plan_id=identity['plan_id'], revision=revision, steps=[dict(id='fail', command=['false'])],
                rollback_steps=[dict(id='first', command=['sh', '-ec', 'echo first >> ' + marker]),
                                dict(id='second', command=['python3', '-I', '-c', stop]),
                                dict(id='third', command=['sh', '-ec', 'echo third >> ' + marker])])
    params = dict(deployment_id=identity['deployment_id'], plan=plan, lease_seconds=30)
    rpc('plan', params, interrupted=True)
    result = rpc('reconcile', identity)
    assert result['state'] == 'interrupted' and result['completed_rollback_steps'] == ['first'], result
    assert result['pending_action'] == dict(phase='rollback', step='second'), result
    assert result['failure_phase'] == 'deploy' and result['lease_expires_at'] is None
    assert rpc('plan', params) == rpc('reconcile', identity) == result
    assert compose('sshd-deploy', 'cat', marker) == 'first\npartial\n'
    print('Interrupted rollback: first receipt durable, partial step not repeated, third step not started')


def inspect_in_browser(base, deployment, revision=None, *, task=None, rollback=None):
    from playwright.sync_api import expect, sync_playwright

    assert urlsplit(base).hostname in ('127.0.0.1', 'localhost', '::1')
    messages = json.loads((Path(__file__).resolve().parents[1] / 'web/src/i18n/zh-CN.json').read_text(encoding='utf8'))
    account = json.loads(sys.stdin.readline())
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(channel=os.getenv('JEWEL_E2E_BROWSER_CHANNEL'))
        try:
            page = browser.new_page(locale='zh-CN', viewport={'width': 375, 'height': 812})
            page.goto(base)
            page.locator('[autocomplete=username]').fill(account['username'])
            page.locator('[autocomplete=current-password]').fill(account['password'])
            page.get_by_role('button', name=messages['signIn'], exact=True).click()
            page.locator('aside nav').wait_for(state='attached')
            if rollback:
                page.goto(base + '/#/deploys')
                page.locator('[data-deploy-outcome]').select_option('rolled_back')
                prefix = rollback[:12].upper()
                page.locator('[data-deploy-prefix]').fill(prefix)
                history = base + '/api/v1/deployments?limit=25&outcome=rolled_back&prefix=' + prefix
                with page.expect_response(history) as results:
                    page.locator('[data-deploy-search]').click()
                assert results.value.status == 200
                row, = [r for r in results.value.json()['items'] if r['id'] == deployment]
                assert row['state'] == 'rolled_back' and row['rollback_revision'] == rollback
                card = page.locator('#view .j-card[aria-busy=false]')
                expect(card.locator('.j-card-head bdi')).to_have_text(prefix)
                card.locator(f'a[href="#/deploys/{deployment}"]').click()
                print('Chromium: found the rolled-back deployment by rollback revision in history')
            else:
                page.goto(base + '/#/deploys/' + deployment)
            detail = page.locator('.j-deployment-detail')
            expect(detail.get_by_text(messages['gitTransport'])).to_be_visible()
            if rollback:
                endpoint = base + '/api/v1/deployments/' + deployment + '/follow-up'
                with page.expect_response(endpoint) as read:
                    detail.locator('[data-follow-up-toggle]').click()
                preview = read.value.json()
                assert read.value.status == 200 and preview['task_id'] == task
                assert preview['result'] == 'RolledBack' and preview['rollback_revision'] == rollback
                assert preview['investigation_run_id'] is None
                detail.locator('[data-follow-up-start]').click()
                with page.expect_response(endpoint) as created:
                    detail.locator('[data-follow-up-confirm]').click()
                assert created.value.status == 200 and created.value.request.method == 'POST'
                run = created.value.json()['investigation_run_id']
                assert run and created.value.json() == dict(preview, investigation_run_id=run)
                page.reload()
                detail.locator('[data-follow-up-toggle]').click()
                link = detail.locator('[data-follow-up-open]')
                expect(link).to_have_attribute('href', '#/run/' + run)
                with page.expect_response(base + '/api/v1/runs/' + run) as opened:
                    link.click()
                assert opened.value.json()['task_id'] == task and opened.value.json()['state'] == 'Created'
                print('Chromium: after HTTP 503 rollback, refreshed and opened one undispatched investigation Run')
                return
            if revision:
                expect(detail.get_by_text(messages['deploymentApprovalHold'])).to_be_visible()
                expect(detail.locator('aside')).to_contain_text(revision)
                detail.get_by_role('button', name=messages['approveDeployment'], exact=True).click()
                expect(detail.get_by_text(messages['approveDeploymentHint'])).to_be_visible()
                assert page.evaluate('document.documentElement.scrollWidth <= innerWidth')
                with page.expect_response(base + '/api/v1/deployments/' + deployment + '/decision') as receipt:
                    detail.get_by_role('button', name=messages['confirmDeploy']).click()
                assert receipt.value.status == 200 and receipt.value.json()['revision'] == revision
                expect(detail.get_by_text(messages['deploymentApprovalHold'])).to_have_count(0)
                print('Chromium: mobile administrator approved the exact merged revision')
                return
            expect(detail.get_by_text(messages['inspectionHold'])).to_be_visible()
            expect(detail.get_by_role('progressbar', name=messages['gitConfirmed'])).to_be_visible()
            detail.get_by_role('textbox').fill('Checked previous revision and live HTTP service')
            detail.get_by_role('checkbox').check()
            with page.expect_response(base + '/api/v1/deployments/' + deployment + '/inspection') as receipt:
                detail.get_by_role('button', name=messages['inspectionClose']).click()
            assert receipt.value.status == 200 and receipt.value.json()['state'] == 'failed'
            expect(detail.locator('form')).to_have_count(0)
            expect(detail.locator('.j-card-head')).to_contain_text(messages['terms']['failed'])
            print('Chromium: mobile administrator inspected and closed the interrupted release')
        finally:
            browser.close()


def check_compose(revision):
    project = '/home/jewel/preflight'
    compose('sshd-deploy', 'install', '-d', '-o', 'jewel', '-g', 'jewel', project)
    prefix = ['docker', 'compose', '--project-directory', project, '--project-name', 'preflight']
    marker = project + '/changed'
    hook = dict(id='hook', command=['touch', marker])
    switch = dict(id='switch', command=prefix + ['up', '-d', '--remove-orphans'])
    plan = dict(plan_id='compose', revision=revision, steps=[hook, switch], rollback_steps=[hook])
    def write(name, text):
        compose('sshd-deploy', 'sh', '-ec', 'cat > "$1"; chown jewel:jewel "$1"',
                'write', project + '/' + name, data=text)

    base = 'services:\n  web:\n    image: python:3.11-slim\n    environment: {DEMO: private-preflight}\n'
    for case, extra in [('implicit', '    ports: ["8080:80"]'),
                        ('expanded', '    ports: ["${BIND:-0.0.0.0}:8080:80"]'),
                        ('hidden', '    profiles: [optional]\n    ports: ["0.0.0.0:8080:80"]'),
                        ('host', '    network_mode: host'),
                        ('override', '    ports: ["127.0.0.1:8080:80"]')]:
        write('compose.yaml', base + extra + '\n')
        if case == 'override':
            write('compose.override.yaml', 'services:\n  web:\n    ports: ["8080:80"]\n')
        request = dict(deployment_id='compose-' + case, plan=plan, lease_seconds=20)
        journal = rpc('plan', request)
        assert journal['state'] == 'failed' and journal['failure_phase'] == 'preflight', journal
        assert not journal['completed_steps'] and 'private-preflight' not in str(journal)
        assert ('network_mode' if case == 'host' else '127.0.0.1:8080:80') in journal['last_error'], journal
        assert rpc('plan', request) == journal
        compose('sshd-deploy', 'test', '!', '-e', marker)
    # A hook changes the source after validation. The checked stdin model must
    # still run as-is, with neither an extra port nor a host network.
    compose('sshd-deploy', 'rm', project + '/compose.override.yaml')
    write('compose.yaml', base + '    network_mode: none\n    pull_policy: never\n    command: ["sleep", "60"]\n')
    plan['steps'][0] = dict(id='replace', command=['rm', project + '/compose.yaml'])
    result = rpc('plan', dict(deployment_id='compose-safe', plan=plan, lease_seconds=20,
                              port_policy=dict(block=True, declared=[])))
    assert result['state'] == 'succeeded', result
    assert result['port_audit'] == dict(block=True, complete=True, port_exposed=[]), result
    network = compose('demo-engine', 'docker', 'inspect', '--format', '{{.HostConfig.NetworkMode}}', 'preflight-web-1')
    assert network.strip() == 'none', network
    compose('demo-engine', 'docker', 'rm', '-f', 'preflight-web-1')
    print('Compose preflight: implicit, interpolated, profiled, host and merged ports blocked; validated snapshot applied')


def check_manual(base, server, run, revision):
    from concurrent.futures import ThreadPoolExecutor
    from urllib.error import HTTPError
    from urllib.request import Request, urlopen
    from remote_contract import DEPLOYMENT, RemoteContract

    assert os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-')
    token = sys.stdin.readline().strip()
    contract = RemoteContract(base, token)
    headers = {'Authorization': 'Bearer ' + token, 'Content-Type': 'application/json'}

    def post(path, body=None, expected=(200,)):
        req = Request(base + '/api/v1/deployments' + path, None if body is None else json.dumps(body).encode(), headers, method='POST')
        try:
            response = urlopen(req, timeout=55)
        except HTTPError as error:
            response = error
        with response:
            status = response.status
            assert status in expected, (path, status)
            assert response.headers.get('Cache-Control') == 'private, no-store'
            value = json.load(response)
        contract.check('deploy-' + path.rsplit('/', 1)[-1], body, status, value)
        return value if status < 400 else None

    # Never replace the service selected for the later proxy test. Cancel a
    # harmless command and verify rollback over a second SSH connection.
    item = post('', dict(server_id=server, run_id=run, revision=revision), (201,))
    prefix = '/' + item['id'] + '/'
    plan = dict(plan_id='cancel-test', revision=revision, timeout_seconds=35,
                steps=[dict(id='wait', command=['sleep', '30'])],
                rollback_steps=[dict(id='restore', command=['true'])],
                rollback_health_check=dict(kind='http', host='127.0.0.1', port=8080, path='/healthz'))
    execute = dict(plan=plan, lease_seconds=20)
    with ThreadPoolExecutor(max_workers=1) as pool:
        future = pool.submit(post, prefix+'execute', execute)
        deadline = time.monotonic() + 12
        while True:
            if future.done():
                future.result()
                raise AssertionError('deployment ended before cancellation')
            snapshot = post(prefix+'status', expected=(200, 409, 502))
            if snapshot and snapshot['node'].get('pending_action') == dict(phase='deploy', step='wait'):
                break
            assert time.monotonic() < deadline, 'manual deployment did not start'
            time.sleep(.25)
        assert snapshot['deployment']['state'] == 'deploying' and snapshot['node']['state'] == 'running'
        post(prefix+'execute', execute, (409,))
        post(prefix+'state', dict(state='succeeded'), (409,))
        post(prefix+'state', dict(state='failed', inspected=True, plan_id=plan['plan_id']), (409,))
        renewed = post(prefix+'renew', dict(lease_seconds=60))
        assert renewed['node']['lease_expires_at'] > snapshot['node']['lease_expires_at']
        cancelled = post(prefix+'cancel')
        assert cancelled['node']['state'] == 'cancelling'
        result = future.result(timeout=40)
    assert result == post(prefix+'status')
    assert result['deployment']['state'] == result['node']['state'] == 'rolled_back'
    assert result['node']['completed_rollback_steps'] == ['restore'] and 'cancelled' in result['node']['last_error']
    post(prefix+'execute', execute, (409,))
    post(prefix+'renew', {}, (409,))
    # Lose a reply inside the disposable SSH target. The controller must keep
    # ownership until the operator supplies the matching plan and checks it.
    held = post('', dict(server_id=server, run_id=run, revision=revision), (201,))
    prefix = '/' + held['id'] + '/'
    stop = '''import os, signal, pathlib
parent = os.getppid()
assert pathlib.Path(f'/proc/{parent}/exe').resolve() == pathlib.Path('/home/jewel/.jewel/bin/jewel-node')
os.kill(parent, signal.SIGKILL)'''
    interrupted = dict(plan, plan_id='interrupt-test', steps=[dict(id='interrupt', command=['python3', '-I', '-c', stop])])
    post(prefix+'execute', dict(plan=interrupted), (502,))
    snapshot = post(prefix+'status')
    assert snapshot['deployment']['state'] == 'deploying' and 'verify target manually' in snapshot['node']['last_error']
    post(prefix+'state', dict(state='failed'), (409,))
    post(prefix+'state', dict(state='failed', inspected=True, plan_id='wrong'), (409,))
    inspection = dict(state='failed', inspected=True, plan_id=interrupted['plan_id'])
    assert post(prefix+'state', inspection)['state'] == 'failed'
    post(prefix+'state', inspection, (409,))
    post(prefix+'execute', dict(plan=interrupted), (409,))
    contract.require(DEPLOYMENT)
    print('Manual deployment: single claim, renewal, cancellation, verified rollback and interrupted executor inspection OK')


if __name__ == '__main__':
    if sys.argv[1] == 'compose':
        check_compose(sys.argv[2])
    elif sys.argv[1] == 'manual':
        check_manual(*sys.argv[2:])
    elif sys.argv[1] == 'investigate':
        inspect_in_browser(*sys.argv[2:4], task=sys.argv[4], rollback=sys.argv[5])
    elif sys.argv[1] in ('inspect', 'approve'):
        inspect_in_browser(*sys.argv[2:])
    else:
        try:
            main(*sys.argv[1:])
        except Exception as error:
            diagnostic.report(error)
            raise SystemExit(1) from None
