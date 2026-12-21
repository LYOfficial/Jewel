# SPDX-License-Identifier: GPL-3.0-or-later
"""Verify a managed rollback after the second worker demo merge serves HTTP 503."""
import demo_worker_release as release
from demo_worker_verify import ID, require, same_json


REASON = 'HTTP health check expected 200, got Some(503)'
OUTCOME = [('VerifyFailed', REASON), ('RollingBack', 'node attempted rollback'),
           ('RolledBack', 'rollback health check passed')]
REPOSITORY = dict(repository_owner='acme', repository_name='e2e-api')


def _source(api, original):
    task = api('tasks/' + original['task_id'])
    require(isinstance(task, dict) and task.get('id') == original['task_id'] and REPOSITORY.items() <= task.items()
            and task.get('mode') == 'single' and task.get('merge_policy') == 'agent_plus_human'
            and isinstance(task.get('repository_id'), str) and ID.fullmatch(task['repository_id'])
            and type(task.get('max_rework')) is int and 0 <= task['max_rework'] <= 20,
            'wrong rollback source task')
    return dict(REPOSITORY, repository_id=task['repository_id'], max_rework=task['max_rework'])


def _investigation(api, current, task_id, source):
    # GET only: the demo checks the automatically created task without starting an investigation Run.
    target = dict(deployment_id=current['id'], run_id=current['run_id'], server_id=current['server_id'],
                  revision=current['revision'], rollback_revision=current['rollback_revision'], result='RolledBack')
    link = api('deployments/' + current['id'] + '/follow-up')
    require(same_json(link, dict(target, **REPOSITORY, task_id=task_id, investigation_run_id=None)),
            'wrong deployment investigation link')
    task = api('tasks/' + task_id)
    require(isinstance(task, dict) and isinstance(task.get('description'), str), 'missing investigation task')
    created = task.get('created_at')
    expected = dict(source, id=task_id, title='Investigate failed deployment', mode='single',
                    merge_policy='human_required', description=task['description'], created_at=created)
    require(same_json(task, expected) and release.timestamp(current['transfer']['updated_at'])
            <= release.timestamp(created) <= release.timestamp(current['updated_at']), 'wrong investigation task')
    description = dict(target, reason=REASON, checkpoint_ref='refs/jewel/runs/' + current['run_id'])
    require(same_json(release.receipt_json(task['description']), description), 'wrong investigation evidence')


def rollback(api, bound, previous, merged, guest, ui) -> tuple[str, str]:
    """Approve only the second merge, then verify the restored guest and return both receipt IDs."""
    with release.budget() as deadline:
        actor, binding, original, held, rows = release.pending(api, bound, previous, merged, rework_count=0)
        path = 'runs/' + original['id']
        source = _source(api, original)
        require(same_json(api(path + '/jobs'), dict(items=[])), 'unexpected rollback run jobs')
        release.check_deadline(deadline)
        guest.check_deployed(previous)
        current = release.approve(api, held, deadline, rollback_revision=previous, ui=ui)
        finished = api(path + '/release')
        require(isinstance(finished, dict), 'missing rollback release')
        task_id = finished.get('follow_up_task_id')
        require(isinstance(task_id, str) and ID.fullmatch(task_id)
                and task_id not in (original['task_id'], original['id'], held['id'], held['server_id'], actor,
                                    source['repository_id'])
                and same_json(finished, dict(binding, phase='finished', follow_up_task_id=task_id)),
                'wrong rollback release or investigation ID')
        release.verify_run(api, original, actor, rows, current, OUTCOME)
        require(same_json(api(path + '/jobs'), dict(items=[])), 'rollback run jobs changed')
        _investigation(api, current, task_id, source)
        release.check_deadline(deadline)
        guest.check_rolled_back(previous, merged)
        release.check_deadline(deadline)
        return held['id'], task_id
