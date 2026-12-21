# SPDX-License-Identifier: GPL-3.0-or-later
"""Set up the disposable read-only team and verify its independent PR signature."""
import re

from demo_worker_verify import ID, require, same_json


POLICY = 'repositories/acme/e2e-api/path-approvals'
RULE = 'health.md @acme/reviewers'
PENDING = dict(pattern='health.md', username='acme/reviewers', platform=True, approved=False)
EVENT = 'path_approval.signed'
PATCH = re.compile(
    r'diff --git a/health\.md b/health\.md\nnew file mode 100644\n'
    r'(?:index 0{7,40}\.\.[0-9a-f]{7,40}\n)?'
    r'--- /dev/null\n\+\+\+ b/health\.md\n@@ -0,0 \+1 @@\n\+GET /healthz returns JSON\.\n'
)


def _configure(api, org, repo, user):
    members = f'admin/organizations/{org}/members'
    teams = f'admin/organizations/{org}/teams'
    signer = dict(user_id=user, username='signer')
    roster = api(members)
    require([row for row in roster['items'] if row['user_id'] == user] == [dict(signer, role=None)],
            'expected an unassigned signer')
    saved = api(members, dict(user_id=user, role='team_only', expected_revision=roster['revision']))
    require(saved['revision'] != roster['revision'] and same_json(api(members), saved)
            and [row for row in saved['items'] if row['user_id'] == user] == [dict(signer, role='team_only')],
            'unexpected signer role')

    roster = api(teams)
    require(roster['items'] == [] and signer in roster['members']
            and dict(id=repo, name='e2e-api') in roster['repositories'], 'unexpected initial team roster')
    team = dict(name='reviewers', user_ids=[user], grants=[dict(repository_id=repo, role='read')])
    saved = api(teams, dict(team, team_id=None, expected_revision=roster['revision']), method='PUT')
    require(len(saved['items']) == 1, 'expected a single reviewers team')
    team_id = saved['items'][0]['id']
    require(ID.fullmatch(team_id) and saved['revision'] != roster['revision'] and same_json(api(teams), saved)
            and same_json(saved, dict(roster, revision=saved['revision'], items=[dict(team, id=team_id)])),
            'unexpected reviewers membership or repository access')

    saved = api(POLICY, dict(revision=0, rules=RULE), method='PUT')
    require(same_json(saved, dict(revision=1, rules=RULE)) and same_json(api(POLICY), saved),
            'unexpected team path policy')


def _audit(api):
    # The search cursor can advance even when a page contains no matches.
    query = dict(q=EVENT)
    events = []
    while True:
        page = api('admin/audit/search', query)
        events.extend(page['items'])
        require(len(events) <= 1, 'multiple team signatures')
        cursor = page['next']
        if cursor is None:
            return events
        require(re.fullmatch('[1-9][0-9]{0,18}', cursor)
                and ('before' not in query or int(cursor) < int(query['before'])), 'invalid audit cursor')
        query = dict(q=EVENT, before=cursor)


def _check_diff(api, pr, pending, *, signed):
    source, target = pending['source_oid'], pending['target_oid']
    branch = pending['source_branch']
    revision = pending['edit_revision']
    require(pr == 'pull-requests/' + pending['pr_id'] and ID.fullmatch(pending['pr_id'])
            and branch.startswith('agent/') and ID.fullmatch(branch.removeprefix('agent/'))
            and type(revision) is int and revision >= 0 and source != target
            and all(re.fullmatch('[0-9a-f]{40}', oid) for oid in (source, target))
            and re.fullmatch('[0-9a-f]{64}', pending['assignment_revision'])
            and PATCH.fullmatch(pending['patch']), 'invalid team review snapshot')
    diff = dict(pr_id=pending['pr_id'], edit_revision=revision, source_branch=branch, target_branch='main',
                source_oid=source, target_oid=target, patch=pending['patch'],
                files=[dict(path='health.md', start=0, additions=1, deletions=0, binary=False)])
    require(same_json(pending, dict(diff, items=[PENDING], policy_revision=1,
                                    assignment_revision=pending['assignment_revision'])),
            'expected one unsigned team requirement for health.md')
    item = dict(PENDING, approved=True, signed_by='signer') if signed else PENDING
    require(same_json(api(pr + '/diff'), dict(diff, path_approvals=dict(items=[item]))),
            'administrator diff or team approval differs from the reviewed snapshot')


def prepare(api, member, org, repo, user, pr, pins) -> dict:
    """Return the complete unsigned member GET receipt for the mobile reviewer."""
    require(pr.startswith('pull-requests/') and ID.fullmatch(pr.removeprefix('pull-requests/'))
            and pins.keys() == {'expected_revision', 'source_oid', 'target_oid'}, 'unexpected team review inputs')
    detail = api(pr)
    publication = detail['publication']
    require(detail['id'] == pr.removeprefix('pull-requests/') and detail['state'] == 'open'
            and detail['repository_owner'] == 'acme' and detail['repository_name'] == 'e2e-api'
            and detail['repository_id'] == repo and detail['source_branch'] == 'agent/' + publication['run_id']
            and detail['target_branch'] == 'main' and publication['source_oid'] == pins['source_oid']
            and same_json(detail['edit_revision'], pins['expected_revision']), 'unexpected worker publication')
    _configure(api, org, repo, user)
    for path in (pr, pr + '/diff', pr + '/reviews'):
        member(path, status=403)
    member(pr + '/reviews', dict(pins, decision='approve'), 403)
    member(pr + '/merge', pins, 403)

    endpoint = pr + '/team-approval'
    pending = member(endpoint)
    require(pending['source_branch'] == detail['source_branch'] and same_json(pins, dict(
        expected_revision=pending['edit_revision'], source_oid=pending['source_oid'], target_oid=pending['target_oid'])),
        'team review differs from the pinned publication')
    _check_diff(api, pr, pending, signed=False)
    api(endpoint, status=403)
    api(endpoint, dict(pins, policy_revision=pending['policy_revision'],
                       assignment_revision=pending['assignment_revision']), 403)
    require(not _audit(api), 'unexpected prior team signature')
    return pending


def verify(api, user, pr, pending) -> bool:
    """Reconcile the original unsigned snapshot with the admin view and audit trail."""
    require(same_json(api(POLICY), dict(revision=1, rules=RULE)), 'team path policy changed')
    _check_diff(api, pr, pending, signed=True)
    events = _audit(api)
    require(len(events) == 1 and events[0]['event'] == EVENT and events[0]['actor'] == user
            and events[0]['resource_id'] == pending['pr_id'], 'missing or mismatched team signature audit')
    return True
