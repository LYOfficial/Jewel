# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise deployment B via independent SSH channels inside the demo project."""
import json
import subprocess
import sys
import time


def compose(service, *args, data=None, expected=0):
    result = subprocess.run(['docker', 'compose', 'exec', '-T', service, *args],
                            input=data, text=True, stdout=subprocess.PIPE, timeout=25)
    assert result.returncode == expected, (result.returncode, result.stdout)
    return result.stdout


def rpc(method, params, disconnect=False):
    command = ['ssh', '-T', '-o', 'BatchMode=yes', '-o', 'StrictHostKeyChecking=yes',
               '-o', 'UserKnownHostsFile=/tmp/demo_known_hosts', '-i', '/data/demo_ed25519',
               'jewel@sshd-deploy', '.jewel/bin/jewel-node']
    if disconnect:
        command = ['timeout', '2', *command]
    line = json.dumps(dict(id=1, method='deploy.' + method, params=params)) + '\n'
    output = compose('jewel', *command, data=line, expected=124 if disconnect else 0)
    if not disconnect:
        response = json.loads(output)
        assert response['id'] == 1 and 'result' in response, response
        return response['result']


def main(good, broken):
    key = compose('sshd-deploy', 'cat', '/etc/ssh/ssh_host_ed25519_key.pub')
    compose('jewel', 'sh', '-ec', 'umask 077; cat > /tmp/demo_known_hosts', data='sshd-deploy ' + key)
    restore = ['python3', '/usr/local/bin/demo-release', 'restore']
    healthy = dict(kind='http', host='127.0.0.1', port=8080, path='/healthz', timeout_ms=2000)
    for case in ('command', 'disconnect', 'cancel', 'renew', 'rollback_health'):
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
            # Leave verification pending longer than both the SSH channel and lease.
            if case == 'renew':
                switch['environment']['JEWEL_ROLLBACK_REVISION'] = good
                identity['revision'] = plan['revision'] = good
            plan['health_check'] = dict(kind='command', command=['sh', '-ec',
                'sleep 7; curl -fsS http://127.0.0.1:8080/healthz; echo verified >> ' + marker], timeout_ms=12000)
        params = dict(deployment_id=case, plan=plan, lease_seconds=5)
        result = rpc('plan', params, disconnect=active)
        if active:
            result = rpc('reconcile', identity)
            assert result['state'] == 'running' and result['completed_steps'] == ['switch'], result
            assert compose('sshd-deploy', 'cat', '/home/jewel/.jewel/current') == identity['revision']
            if case == 'cancel':
                result = rpc('cancel', dict(deployment_id=case))
                assert result['state'] == 'cancelling', result
            if case == 'renew':
                renewed = rpc('renew', dict(deployment_id=case, lease_seconds=15))
                assert renewed['lease_expires_at'] > result['lease_expires_at'], renewed
            deadline = time.monotonic() + 10
            while result['state'] in ('running', 'cancelling', 'rolling_back') and time.monotonic() < deadline:
                time.sleep(.3)
                result = rpc('reconcile', identity)
            if case != 'renew':
                reason = 'cancelled' if case == 'cancel' else 'lease expired'
                assert result['failure_phase'] == 'verify' and reason in result['last_error'], result
        else:
            assert result['failure_phase'] == 'deploy' and 'status 7' in result['last_error'], result
            assert 'private-diagnostic' not in str(result)
        expected = {'renew': 'succeeded', 'rollback_health': 'rollback_failed'}.get(case, 'rolled_back')
        assert result['state'] == expected and result['lease_expires_at'] is None, result
        if case == 'rollback_health':
            assert 'rollback: health:' in result['last_error'], result
        assert rpc('plan', params) == rpc('reconcile', identity) == result
        assert compose('sshd-deploy', 'cat', '/home/jewel/.jewel/current') == good
        action = 'verified' if case == 'renew' else 'rollback'
        assert compose('sshd-deploy', 'cat', '/home/jewel/' + marker) == action + '\n'
        print(case, expected, 'and journal replay OK')
    # After the original checks would have finished, no late verification may have run.
    for case in ('cancel', 'disconnect'):
        assert compose('sshd-deploy', 'cat', f'/home/jewel/.jewel/{case}-actions') == 'rollback\n'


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
    result = rpc('plan', dict(deployment_id='compose-safe', plan=plan, lease_seconds=20))
    assert result['state'] == 'succeeded', result
    network = compose('demo-engine', 'docker', 'inspect', '--format', '{{.HostConfig.NetworkMode}}', 'preflight-web-1')
    assert network.strip() == 'none', network
    compose('demo-engine', 'docker', 'rm', '-f', 'preflight-web-1')
    print('Compose preflight: implicit, interpolated, profiled, host and merged ports blocked; validated snapshot applied')


if __name__ == '__main__':
    if sys.argv[1] == 'compose':
        check_compose(sys.argv[2])
    else:
        main(*sys.argv[1:])
