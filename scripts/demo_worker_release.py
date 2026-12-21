# SPDX-License-Identifier: GPL-3.0-or-later
"""Pin worker demo releases and verify approval, SSH delivery and Run history."""
from contextlib import contextmanager
from copy import deepcopy
from datetime import datetime
from hashlib import sha256
import json
import re
import signal
import time

from demo_worker_verify import ID, require, same_json


CONFIG = '''# SPDX-License-Identifier: GPL-3.0-or-later
deploy:
  strategy: script
  require_approval: true
  timeout_seconds: 30
  commands:
    - id: publish
      command: [python3, /usr/local/bin/demo-release, publish]
  rollback_commands:
    - id: restore
      command: [python3, /usr/local/bin/demo-release, restore]
  health: &check
    kind: http
    host: 127.0.0.1
    port: 8080
    path: /healthz
    timeout_ms: 2000
    attempts: 6
    consecutive_successes: 2
    interval_ms: 200
  rollback_health: *check
'''
DIGEST = sha256(CONFIG.encode()).hexdigest()
HELD = 'awaiting_approval'
PHASES = ('queued', 'transferring', 'executing', 'finished')
CHUNK = 512 * 1024
TIMEOUT = 120


def _expired(*args):
    raise TimeoutError('Worker release timed out')


def check_deadline(deadline):
    if time.monotonic() >= deadline:
        _expired()


@contextmanager
def budget():
    # The Linux cluster runs on the main thread. Interrupt even a blocked HTTP/SSH read;
    # keep a monotonic deadline for polling and offline tests on other platforms.
    deadline = time.monotonic() + TIMEOUT
    if not hasattr(signal, 'SIGALRM'):
        yield deadline
        return
    require(signal.getitimer(signal.ITIMER_REAL) == (0, 0), 'release timer already in use')
    previous = signal.signal(signal.SIGALRM, _expired)
    try:
        signal.setitimer(signal.ITIMER_REAL, TIMEOUT)
        yield deadline
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)


def timestamp(value):
    try:
        return datetime.strptime(value, '%Y-%m-%d %H:%M:%S')
    except (TypeError, ValueError):
        raise RuntimeError('Invalid release timestamp') from None


def receipt_json(message):
    """Reject ambiguous JSON in string-valued receipts without echoing the payload."""
    def unique(pairs):
        result = dict(pairs)
        require(len(result) == len(pairs), 'duplicate release receipt field')
        return result

    try:
        return json.loads(message, object_pairs_hook=unique)
    except (ValueError, RecursionError):
        raise RuntimeError('Invalid release receipt') from None


def _positive(*values):
    return all(type(n) is int and n > 0 for n in values)


def _cost(link, wire):
    # relay::Link estimates one framed request in microseconds, rounding up twice.
    require(isinstance(link, dict) and link.keys() == {'rtt_us', 'bytes_per_second'}
            and _positive(*link.values(), wire), 'invalid relay link')
    speed = link['bytes_per_second']
    micros = link['rtt_us'] + (wire * 1_000_000 + speed - 1) // speed
    return (micros + 999) // 1000, max(30000, 5000 + 4 * micros // 1000)


def _binding(run, base, server):
    require(all(isinstance(i, str) and ID.fullmatch(i) for i in (run, server)) and run != server
            and isinstance(base, str) and re.fullmatch('[0-9a-f]{40}', base), 'invalid release identifiers')
    return dict(run_id=run, server_id=server, config_digest=DIGEST, transport='relay', phase='bound',
                require_approval=True, deployment_id=None, follow_up_task_id=None)


def preview_target(api, run, base, server):
    """Validate the plan at the original main commit before choosing a binding channel."""
    bound = _binding(run, base, server)
    path = f'runs/{run}/release'
    preview = api(path + '/preview', dict(server_id=server, transport='relay'))
    # Relay is the default and omitted from ReleasePin, unlike the enclosing preview.
    pin = dict(server_id=server, branch='main', revision=base, config_digest=DIGEST)
    size, estimate = preview.get('archive_bytes'), preview.get('estimate')
    expected = dict(expected=pin, strategy='script', require_approval=True, timeout_seconds=30,
                    steps=1, rollback_steps=1, transport='relay', archive_bytes=size, estimate=estimate)
    require(same_json(preview, expected) and _positive(size) and size <= CHUNK, 'wrong release preview')
    if estimate is not None:
        require(isinstance(estimate, dict) and estimate.keys() == {'link', 'wire_bytes', 'estimate_ms', 'probed_at'},
                'invalid relay preview')
        cost, _ = _cost(estimate['link'], estimate['wire_bytes'])
        require(same_json(estimate['estimate_ms'], cost), 'wrong relay estimate')
        timestamp(estimate['probed_at'])
    return preview, bound


def bind(api, run, base, server) -> dict:
    """Bind the second, intentionally unhealthy release through the controller."""
    preview, bound = preview_target(api, run, base, server)
    path = f'runs/{run}/release'
    body = dict(server_id=server, expected=preview['expected'], require_approval=True)
    require(same_json(api(path, body), bound) and same_json(api(path), bound), 'wrong release binding')
    return bound


def _events(api, path):
    page = api(path + '/events')
    require(isinstance(page, dict), 'missing release history')
    rows = page.get('items')
    require(isinstance(rows, list) and rows and page.keys() == {'items'}
            and all(isinstance(row, dict) and row.keys() == {'sequence', 'state', 'message', 'created_at'}
                    and type(row['sequence']) is int and row['sequence'] == i and isinstance(row['state'], str)
                    and isinstance(row['message'], str) for i, row in enumerate(rows)), 'invalid release history')
    times = [timestamp(row['created_at']) for row in rows]
    require(times == sorted(times), 'invalid release event order')
    return rows


def pending(api, bound, base, merged, *, rework_count):
    """Check the caller and freeze the held deployment and its pre-approval evidence."""
    require(isinstance(bound, dict), 'missing release binding')
    run_id, server = bound.get('run_id'), bound.get('server_id')
    require(same_json(bound, _binding(run_id, base, server)) and isinstance(merged, str)
            and re.fullmatch('[0-9a-f]{40}', merged) and merged != base, 'invalid release pins')
    me = api('auth/me')
    actor = me.get('identity') if isinstance(me, dict) else None
    require(isinstance(actor, dict) and actor.get('is_superadmin') is True and actor.get('must_change_password') is False
            and isinstance(actor.get('user'), dict), 'expected an active administrator session')
    user = actor['user']
    require(user.get('kind') == 'human' and isinstance(user.get('id'), str) and ID.fullmatch(user['id']),
            'expected a human administrator')
    path = 'runs/' + run_id
    release = api(path + '/release')
    require(isinstance(release, dict), 'missing held release')
    deployment = release.get('deployment_id')
    require(isinstance(deployment, str) and ID.fullmatch(deployment)
            and deployment not in (bound['run_id'], bound['server_id'])
            and same_json(release, dict(bound, phase=HELD, deployment_id=deployment)), 'expected held release')
    run = api(path)
    require(isinstance(run, dict) and run.get('id') == run_id and run.get('state') == 'Merged' and run.get('can_control') is False
            and isinstance(run.get('task_id'), str) and ID.fullmatch(run['task_id']) and _positive(run.get('state_version'))
            and run['task_id'] not in (run_id, server, deployment)
            and same_json(run.get('rework_count'), rework_count), 'expected merged run awaiting approval')
    detail = api('deployments/' + deployment)
    require(isinstance(detail, dict), 'missing held deployment')
    created = detail.get('created_at')
    expected = dict(id=deployment, run_id=run['id'], server_id=bound['server_id'], revision=merged,
                    state=HELD, release_phase=HELD, health='pending', transport='relay', rollback_revision=None,
                    created_at=created, updated_at=created, transfer=None, retry=None, port_audit=None)
    require(same_json(detail, expected) and timestamp(run.get('created_at')) <= timestamp(run.get('updated_at'))
            <= timestamp(created), 'wrong held deployment')
    rows = _events(api, path)
    blocked = {'Merged', 'Deploying', 'DeployFailed', 'Verifying', 'VerifyFailed', 'RollingBack', 'RolledBack',
               'Succeeded', 'NeedsHuman', 'Cancelled'}
    if not rework_count:
        blocked.add('Rework')
    require(rows[-1]['state'] == 'Merged' and rows[-1]['message'] == f'merged {merged}; deployment {deployment} {HELD}'
            and timestamp(run['updated_at']) <= timestamp(rows[-1]['created_at']) <= timestamp(created)
            and all(row['state'] not in blocked for row in rows[:-1]),
            'wrong release order before approval')
    return deepcopy((user['id'], release, run, detail, rows))


def _transfer(progress, complete):
    # The small demo tree fits in one RELAY_CHUNK. Its merged tar can differ in size from the preview.
    require(isinstance(progress, dict), 'missing relay receipt')
    total, confirmed = progress.get('total'), progress.get('confirmed')
    require(_positive(total) and total <= CHUNK and type(confirmed) is int and confirmed in (0, total)
            and (not complete or confirmed == total), 'invalid relay byte count')
    updated = progress.get('updated_at')
    timestamp(updated)
    expected = dict(total=total, confirmed=confirmed, resumed_at=0, manifests=1, updated_at=updated,
                    rtt_us=None, bytes_per_second=None, estimate_ms=None, elapsed_ms=None,
                    pass_estimate_ms=None, pass_elapsed_ms=None, remaining_ms=None)
    if confirmed or progress.get('estimate_ms') is not None:
        rtt, speed, estimate = (progress.get(k) for k in ('rtt_us', 'bytes_per_second', 'estimate_ms'))
        require(_positive(rtt, speed, estimate), 'invalid relay measurement')
        expected.update(rtt_us=rtt, bytes_per_second=speed, estimate_ms=estimate,
                        pass_estimate_ms=estimate, remaining_ms=estimate)
    if confirmed:
        elapsed = progress.get('elapsed_ms')
        require(type(elapsed) is int and elapsed >= 0, 'invalid relay duration')
        expected.update(elapsed_ms=elapsed, pass_elapsed_ms=elapsed, remaining_ms=0)
    require(same_json(progress, expected), 'inconsistent relay progress')


def _phase(detail, held, previous, rollback_revision):
    require(isinstance(detail, dict), 'missing deployment detail')
    phase = detail.get('release_phase')
    prior = previous['release_phase']
    require(phase in PHASES and (prior == HELD or PHASES.index(phase) >= PHASES.index(prior)),
            'unexpected deployment phase')
    updated = detail.get('updated_at')
    require(timestamp(updated) >= timestamp(previous['updated_at']), 'invalid deployment time')
    state = 'queued' if phase == 'queued' else 'deploying'
    expected = dict(held, state=state, release_phase=phase, updated_at=updated)
    # claim_deployment selects the last successful revision when it starts transferring.
    if phase != 'queued':
        expected['rollback_revision'] = rollback_revision
    progress = detail.get('transfer')
    if phase in ('executing', 'finished') or (phase == 'transferring' and progress is not None):
        _transfer(progress, phase != 'transferring')
        expected['transfer'] = progress
    old = previous['transfer']
    if old is not None:
        require(progress and old['total'] == progress['total'] and old['updated_at'] <= progress['updated_at']
                and (old['estimate_ms'] is None or all(progress[k] == old[k] for k in
                     ('estimate_ms', 'bytes_per_second', 'rtt_us')))
                and (not old['confirmed'] or same_json(old, progress)), 'relay progress changed or regressed')
    if phase == 'finished':
        require(timestamp(held['created_at']) <= timestamp(progress['updated_at']) <= timestamp(updated),
                'invalid relay completion time')
        if rollback_revision is None:
            expected.update(state='succeeded', health='healthy', port_audit=dict(block=False, complete=True, exposed=0))
        else:
            # A failed HTTP probe starts rollback before the port audit runs.
            expected.update(state='rolled_back', health='failed')
        if prior == 'finished':
            require(same_json(previous, detail), 'completed deployment changed')
    require(same_json(detail, expected), 'wrong approved deployment')
    return deepcopy(detail)


def _history(rows, before, approval, progress, outcome):
    # record_merge, decide_release, claim_deployment, the three relay updates and finish_release_in.
    tail = rows[len(before):]
    require(same_json(rows[:len(before)], before) and [row['state'] for row in tail[:6]] ==
            ['Merged', *(['Deploying'] * 4), 'Verifying']
            and [(row['state'], row['message']) for row in tail[6:]] == outcome, 'wrong approval or deployment sequence')
    decision, claim, manifest, sending, ack, verifying = (row['message'] for row in tail[:6])
    require(same_json(receipt_json(decision), approval) and claim == 'SSH transfer: SHA-256 verified chunks'
            and verifying == 'node reported health check result',
            'wrong approval or health evidence')
    total = progress['total']
    archive = re.fullmatch(f'SSH archive ([0-9a-f]{{64}}): verified 0/{total} bytes on target', manifest)
    require(archive, 'wrong initial relay offset')
    receipt = re.fullmatch(f'SSH archive {archive[1]}: {total}/{total} bytes '
                           rf'\((zstd|identity), ([1-9][0-9]*) transmitted before base64, {progress["elapsed_ms"]} ms\)', ack)
    require(receipt and (int(receipt[2]) < total if receipt[1] == 'zstd' else int(receipt[2]) == total),
            'wrong relay acknowledgement')
    event = receipt_json(sending)
    link = {k: progress[k] for k in ('rtt_us', 'bytes_per_second')}
    require(isinstance(event, dict), 'missing relay event')
    wire = event.get('wire_bytes')
    estimate, deadline = _cost(link, wire)
    expected = dict(event='relay.sending', offset=0, link=link, wire_bytes=wire, estimate_ms=estimate,
                    remaining_ms=estimate, deadline_ms=deadline)
    require(same_json(event, expected) and estimate == progress['estimate_ms'] and wire > (int(receipt[2]) + 2) // 3 * 4,
            'inconsistent relay event')


def approve(api, held, deadline, *, rollback_revision=None, ui=None):
    """Submit the exact held pin once. Only GET may be repeated, even if the response is lost."""
    detail = 'deployments/' + held['id']
    body = dict(server_id=held['server_id'], decision='approve', confirm=True, revision=held['revision'])
    check_deadline(deadline)
    # The scheduler can claim the deployment before the decision handler reads it back.
    require((rollback_revision is None) == (ui is None), 'incorrect approval channel')
    if ui is None:
        current = _phase(api(detail + '/decision', body), held, held, rollback_revision)
    else:
        # Never fall back to an API write after the browser may have submitted.
        try:
            receipt = ui.approve(deepcopy(held), body)
            current = _phase(receipt, held, held, rollback_revision)
        except Exception:
            check_deadline(deadline)
            api(detail)
            raise
    while time.monotonic() < deadline:
        current = _phase(api(detail), held, current, rollback_revision)
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            _expired()
        if current['release_phase'] == 'finished':
            return current
        time.sleep(min(1, remaining))
    _expired()


def verify_run(api, original, actor, rows, current, outcome):
    path = 'runs/' + original['id']
    final = api(path)
    require(isinstance(final, dict), 'missing completed run')
    # Only Deploying, Verifying and the outcome transitions advance state_version.
    expected = dict(original, state=outcome[-1][0], state_version=original['state_version'] + 2 + len(outcome),
                    updated_at=final.get('updated_at'))
    require(same_json(final, expected) and timestamp(current['transfer']['updated_at']) <= timestamp(final['updated_at'])
            <= timestamp(current['updated_at']), 'wrong completed run')
    approval = dict(kind='release.approved', actor=actor, deployment_id=current['id'],
                    server_id=current['server_id'], revision=current['revision'])
    history = _events(api, path)
    _history(history, rows, approval, current['transfer'], outcome)
    require(timestamp(final['updated_at']) <= timestamp(history[-1]['created_at']) <= timestamp(current['updated_at']),
            'invalid final release event time')


def deploy(api, bound, base, merged, guest) -> str:
    """Call after verify and recheck. Never replay a decision, even if its response was lost."""
    actor, release, original, held, rows = pending(api, bound, base, merged, rework_count=1)
    path = 'runs/' + original['id']
    deployment = held['id']
    detail = 'deployments/' + deployment
    body = dict(server_id=held['server_id'], decision='approve', confirm=True)
    guest.check_unpublished()
    conflict = api(detail + '/decision', dict(body, revision=base), 409)
    require(same_json(conflict, dict(code='conflict', message='conflict', error='conflict', details={'http_status': 409})),
            'wrong stale release conflict')
    readback = api(path + '/release'), api(path), api(detail), _events(api, path)
    require(same_json(readback, (release, original, held, rows)), 'stale approval changed release')
    guest.check_unpublished()

    with budget() as deadline:
        current = approve(api, held, deadline)
        require(same_json(api(path + '/release'), dict(release, phase='finished')), 'wrong finished release')
        verify_run(api, original, actor, rows, current, [('Succeeded', 'deployment health check passed')])
        check_deadline(deadline)
        guest.check_deployed(merged)
        check_deadline(deadline)
        return deployment
