# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise cached Compose digest switches via the demo SSH node and inner Engine."""
import json
import os
from pathlib import Path
import re
import runpy
import secrets
import subprocess


# Use the recovery demo's pinned host key and wire format. Capture both streams
# here so neither Compose diagnostics nor raw RPC replies reach the demo log.
_recovery = runpy.run_path(str(Path(__file__).with_name('test-deploy-recovery.py')))
_TEMPLATE_ERROR = 'expected a single offline Compose service template'
_REJECTIONS = {
    'missing': 'Compose digest not present in the local Engine cache',
    'stale': 'Compose service identity changed or unavailable',
    'build': _TEMPLATE_ERROR,
    'extra': _TEMPLATE_ERROR,
}


def _compose(service, *args, data=''):
    try:
        result = subprocess.run(['docker', 'compose', '--profile', 'demo', 'exec', '-T', service, *args],
                                input=data, capture_output=True, text=True, timeout=50, check=True)
    except (OSError, subprocess.SubprocessError, UnicodeError):
        raise RuntimeError('Digest demo: Compose command failed') from None
    return result.stdout


def _rpc(method, params):
    line = _recovery['request_line'](method, params)
    reply = json.loads(_compose('jewel', *_recovery['SSH'], data=line))
    assert reply['id'] == 1 and isinstance(reply.get('result'), dict) and not reply.get('error')
    return reply['result']


def _deploy(*args, data=''):
    return _compose('sshd-deploy', 'runuser', '-u', 'jewel', '--', *args, data=data)


def _engine(*args):
    return _compose('demo-engine', 'docker', *args)


def _health(container, image_id, reference, log, phase, fail=False):
    # Only the intended, running version can produce the deliberate failure.
    # Record each successful inspection so replay cannot silently rerun probes.
    probe = '''format='{{.Image}} {{.Config.Image}} {{.State.Running}} {{.HostConfig.NetworkMode}}'
actual=$(docker inspect --type container --format "$format" "$1")
test "$actual" = "$2 $3 true none"
echo "$4" >> "$5"
exit "$6"'''
    return dict(kind='command', attempts=1, timeout_ms=5000,
                command=['sh', '-ec', probe, 'probe', container, image_id, reference, phase, log,
                         '42' if fail else '0'])


def exercise(revision, old_reference, old_id, new_reference, new_id):
    """Run after SSH pinning, while the caller owns both cached fixture images."""
    if not __debug__ or not re.fullmatch('jewel-e2e-[0-9a-f]{20}', os.getenv('COMPOSE_PROJECT_NAME', '')):
        raise RuntimeError('Digest demo requires assertions and a disposable project')
    repository, _, old_digest = old_reference.partition('@')
    assert re.fullmatch(r'[a-z0-9][a-z0-9.-]*\.[a-z0-9-]+(?:/[a-z0-9]+(?:[._-][a-z0-9]+)*){2,}', repository)
    assert revision and new_reference.startswith(repository + '@')
    assert old_reference != new_reference and old_id != new_id
    for value in (old_digest, new_reference.partition('@')[2], old_id, new_id):
        assert re.fullmatch('sha256:[0-9a-f]{64}', value)

    project = 'digest-' + secrets.token_hex(10)
    directory = '/home/jewel/' + project
    path, log = directory + '/compose.yaml', directory + '/probes'
    container = project + '-app-1'
    prefix = ['docker', 'compose', '--project-directory', directory, '--project-name', project, '-f', path]
    switch = prefix + ['jewel-digest', 'app']
    service = (f'    image: {old_reference}\n    pull_policy: never\n    network_mode: none\n'
               '    command: ["/bin/busybox", "sleep", "600"]\n')
    template = 'services:\n  app:\n' + service
    missing = repository + '@sha256:' + secrets.token_hex(32)

    def check_cache():
        refs = _engine('image', 'ls', '--all', '--digests', '--no-trunc', '--format',
                       '{{.Repository}}@{{.Digest}} {{.ID}}').splitlines()
        assert old_reference + ' ' + old_id in refs and new_reference + ' ' + new_id in refs
        assert not any(row.startswith(missing + ' ') for row in refs)

    def containers():
        ids = _engine('ps', '-aq', '--no-trunc', '--filter', 'label=com.docker.compose.project=' + project).splitlines()
        assert all(re.fullmatch('[0-9a-f]{64}', ident) for ident in ids)
        return ids

    def inspect(reference, image_id):
        ident, = containers()
        item, = json.loads(_engine('inspect', '--type', 'container', ident))
        assert item['Id'] == ident and item['Name'] == '/' + container
        labels = item['Config']['Labels']
        assert labels['com.docker.compose.project'] == project and labels['com.docker.compose.service'] == 'app'
        assert labels['com.docker.compose.project.working_dir'] == directory
        assert item['State']['Running'] and item['Image'] == image_id and item['Config']['Image'] == reference
        assert item['HostConfig']['NetworkMode'] == 'none' and not item['HostConfig']['PortBindings']
        assert not item['NetworkSettings']['Ports']
        return ident, item['State']['StartedAt']

    def write(text):
        _deploy('sh', '-ec', 'cat > "$1"', 'write', path, data=text)

    def run(case, state, before, probes, source=template):
        deployment = project + '-' + case
        target = missing if case == 'missing' else new_reference
        plan = dict(plan_id='release-' + deployment, revision=revision,
                    steps=[dict(id='switch', command=switch + [target])],
                    rollback_steps=[dict(id='rollback', command=switch + [old_reference])],
                    health_check=_health(container, new_id, target, log, case, state == 'rolled_back'),
                    rollback_health_check=_health(container, old_id, old_reference, log, 'restore'))
        request = dict(deployment_id=deployment, plan=plan, lease_seconds=45, port_policy=dict(block=True, declared=[]))
        identity = dict(deployment_id=deployment, plan_id=plan['plan_id'], revision=revision)
        result = _rpc('plan', request)
        assert all(result[key] == value for key, value in identity.items())
        assert result['state'] == state and result['lease_expires_at'] is None and 'pending_action' not in result
        assert result['completed_steps'] == ([] if state == 'failed' else ['switch'])
        assert result.get('completed_rollback_steps', []) == (['rollback'] if state == 'rolled_back' else [])
        if state == 'succeeded':
            assert not result.get('failure_phase') and result['last_error'] is None
            assert result['port_audit'] == dict(block=True, complete=True, port_exposed=[])
        else:
            # Both preflight rejection and failed verification precede the post-switch audit.
            assert 'port_audit' not in result
            if state == 'failed':
                assert result['failure_phase'] == 'preflight' and result['last_error'] == _REJECTIONS[case]
            else:
                assert result['failure_phase'] == 'verify'
                assert result['last_error'] == 'health command exited with status 42'

        expected = (new_reference, new_id) if case in ('success', 'stale') else (old_reference, old_id)
        after = inspect(*expected)
        if state == 'failed':
            assert after == before
        else:
            assert after[0] != before[0]
        assert _deploy('cat', path) == source
        assert _rpc('plan', request) == result == _rpc('reconcile', identity)
        assert inspect(*expected) == after and _deploy('cat', log) == probes
        assert _deploy('cat', path) == source
        return after

    check_cache()
    assert not containers()
    _deploy('mkdir', '-m', '700', directory)
    try:
        write(template)
        _deploy('touch', log)
        _deploy(*prefix, 'up', '-d', '--pull', 'never', '--no-build', 'app')
        baseline = inspect(old_reference, old_id)
        run('missing', 'failed', baseline, '')
        check_cache()
        for case, extra in [('build', '    build: .\n'), ('extra', '  second:\n' + service)]:
            write(template + extra)
            run(case, 'failed', baseline, '', template + extra)
        write(template)
        restored = run('rollback', 'rolled_back', baseline, 'rollback\nrestore\n')
        probes = 'rollback\nrestore\nsuccess\n'
        current = run('success', 'succeeded', restored, probes)
        # Both images are cached and the unchanged template still names old.
        # A fresh ID forces preflight against the actual, now-new container.
        run('stale', 'failed', current, probes)
        check_cache()
    finally:
        try:
            ids = containers()
            if ids:
                _engine('rm', '-f', *ids)
            assert not containers()
        finally:
            _deploy('rm', '-f', path, log)
            _deploy('rmdir', directory)
