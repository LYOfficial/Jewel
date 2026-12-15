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
    for case in ('command', 'disconnect'):
        identity = dict(deployment_id=case, revision=broken, plan_id='release-' + case)
        marker = '.jewel/' + case + '-actions'
        switch = dict(id='switch', command=restore, environment={'JEWEL_ROLLBACK_REVISION': broken})
        rollback = dict(id='restore', command=restore, environment={'JEWEL_ROLLBACK_REVISION': good})
        record = dict(id='record', command=['sh', '-ec', 'echo rollback >> ' + marker])
        plan = dict(plan_id=identity['plan_id'], revision=broken, steps=[switch],
                    rollback_steps=[rollback, record], rollback_health_check=healthy)
        if case == 'command':
            plan['steps'].append(dict(id='fail', command=['sh', '-c', 'echo private-diagnostic >&2; exit 7']))
        else:
            # Leave verification pending longer than both the SSH channel and lease.
            plan['health_check'] = dict(kind='command', command=['sh', '-ec',
                'sleep 7; echo stale >> ' + marker], timeout_ms=12000)
        params = dict(deployment_id=case, plan=plan, lease_seconds=5)
        result = rpc('plan', params, disconnect=case == 'disconnect')
        if case == 'disconnect':
            result = rpc('reconcile', identity)
            assert result['state'] == 'running' and result['completed_steps'] == ['switch'], result
            assert compose('sshd-deploy', 'cat', '/home/jewel/.jewel/current') == broken
            deadline = time.monotonic() + 10
            while result['state'] in ('running', 'rolling_back') and time.monotonic() < deadline:
                time.sleep(.3)
                result = rpc('reconcile', identity)
            assert result['failure_phase'] == 'verify' and 'lease expired' in result['last_error'], result
        else:
            assert result['failure_phase'] == 'deploy' and 'status 7' in result['last_error'], result
            assert 'private-diagnostic' not in str(result)
        assert result['state'] == 'rolled_back' and result['lease_expires_at'] is None, result
        assert rpc('plan', params) == rpc('reconcile', identity) == result
        assert compose('sshd-deploy', 'cat', '/home/jewel/.jewel/current') == good
        assert compose('sshd-deploy', 'cat', '/home/jewel/' + marker) == 'rollback\n'
        print(case, 'verified rollback and journal replay OK')


if __name__ == '__main__':
    main(*sys.argv[1:])
