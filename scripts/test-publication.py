# SPDX-License-Identifier: GPL-3.0-or-later
"""Interrupt the actual SSH Agent handoff in the disposable Compose demo."""
import os
import subprocess
import sys
import time
import traceback
from uuid import UUID

from demo_endpoint import verify
from demo_lease import helper


def compose(*args):
    return subprocess.check_output(['docker', 'compose', *args], text=True, timeout=90).strip()


def database(code):
    # Share only the demo volume. Never install test hooks in the server image.
    program = '''
import sqlite3, sys, time, json
run = sys.argv[1]
db = sqlite3.connect('file:/data/jewel.db?mode=rw', uri=True, timeout=10)
'''
    try:
        return subprocess.check_output([
            *helper(os.environ['COMPOSE_PROJECT_NAME']), '-i', '--pull', 'never', '--network', 'none', '--read-only',
            '--user', '10001:10001', '--volumes-from', container, os.environ['JEWEL_DEMO_PYTHON'], 'python', '-', run,
        ], input=program + code, timeout=75, text=True).strip()
    except subprocess.SubprocessError:
        if os.getenv('GITHUB_ACTIONS') == 'true':
            line = traceback.extract_stack(limit=2)[0].lineno
            print(f'::error file=scripts/test-publication.py,line={line}::Publication database check failed',
                  file=sys.stderr)
        raise


def arm(number):
    database(f'number = {number}\n' + '''
with db:
    db.execute('BEGIN IMMEDIATE')
    assert db.execute('SELECT state FROM runs WHERE id=?', (run,)).fetchone() == (('Working' if number else 'Created'),)
    if number:
        db.execute('DROP TRIGGER interrupt_publication')
    db.execute("""CREATE TRIGGER interrupt_publication BEFORE INSERT ON agent_reviews
        WHEN NEW.run_id='%s' AND (SELECT count(*) FROM agent_reviews WHERE run_id=NEW.run_id)=%d
        BEGIN SELECT RAISE(ABORT,'interrupted publication'); END""" % (run, number))
''')


def interrupt(round_number):
    record = database(f'number = {round_number}\n' + '''
deadline = time.monotonic() + 60
while time.monotonic() < deadline:
    with db:
        db.execute('BEGIN IMMEDIATE')
        row = db.execute('SELECT attempt,pr_id,revision,checkpoint,previous FROM publication_intents WHERE run_id=?', (run,)).fetchone()
        if row and bool(row[4]) == bool(number):
            assert db.execute('SELECT count(*) FROM pending_checks WHERE attempt=?', (row[0],)).fetchone() == (0,)
            assert db.execute('SELECT count(*) FROM workflow_checks WHERE source_oid=?', (row[2],)).fetchone() == (0,)
            assert db.execute('SELECT count(*) FROM agent_reviews WHERE run_id=?', (run,)).fetchone() == (number,)
            assert db.execute('SELECT count(*) FROM pull_requests WHERE id=?', (row[1],)).fetchone() == (number,)
            assert db.execute('SELECT state FROM runs WHERE id=?', (run,)).fetchone() == ('Working',)
            print(*row[:4])
            break
    time.sleep(.15)
else:
    raise TimeoutError('expected interrupted publication')
''')
    attempt, pr, source, checkpoint = record.split()
    refs = ['refs/jewel/publications/' + attempt, 'refs/heads/agent/' + run, 'refs/jewel/runs/' + run]
    for _ in range(20):
        actual = compose('exec', '-T', 'jewel', 'git', '-C', repo, 'rev-parse', '--revs-only', *refs)
        if actual.splitlines() == [source, source, checkpoint]:
            break
        time.sleep(.2)
    else:
        raise AssertionError('Git publication did not complete')
    return attempt, pr, source, checkpoint


def recover():
    attempt, pr, source, checkpoint = interrupt(0)
    # Crash the publication, not unrelated SSH jobs. Their 120 s orphan
    # lease outlives the demo's job wait. Keep the first abort armed even if
    # a slow worker lets the live reconciliation pass run before shutdown.
    database('''
deadline = time.monotonic() + 60
while True:
    states = db.execute('SELECT state FROM jobs WHERE run_id=? AND run_oid IS NOT NULL', (run,)).fetchall()
    assert len(states) == 3 and all(s in ('queued', 'running', 'succeeded') for s, in states), states
    if all(s == 'succeeded' for s, in states):
        break
    assert time.monotonic() < deadline, states
    time.sleep(.25)
''')
    compose('stop', '-t', '0', 'jewel')
    arm(1)
    # Check the interrupted snapshot with no network or access to the original
    # database for writes. A mismatched receipt must prevent startup.
    subprocess.run([
        *helper(os.environ['COMPOSE_PROJECT_NAME']), '--pull', 'never', '--network', 'none', '--read-only',
        '--tmpfs', '/tmp:rw,nosuid,size=128m', '--volumes-from', container + ':ro',
        '-e', 'JEWEL_MASTER_KEY', '--entrypoint', 'sh', os.environ['JEWEL_IMAGE'], '-ec', '''
        mkdir /tmp/source
        cp -R /data/jewel.db* /data/repos /tmp/source/
        JEWEL_DATA_DIR=/tmp/source jewel backup --output /tmp/backup
        export JEWEL_DATA_DIR=/tmp/restored
        jewel restore --input /tmp/backup
        cd /tmp/restored/repos/acme/e2e-api.git
        test "$(git rev-parse refs/jewel/publications/$1)" = "$2"
        test "$(git rev-parse refs/jewel/runs/$3)" = "$4"
        git update-ref refs/jewel/publications/$1 "$4" "$2"
        if timeout 10 jewel serve >/tmp/log 2>&1; then exit 1; fi
        grep -q 'reconcile interrupted agent publications' /tmp/log
        ''', 'verify', attempt, source, run, checkpoint,
    ], check=True, timeout=45)
    compose('start', 'jewel')
    verify()
    # Startup completes the first handoff; the trigger now applies only to
    # the reviewer's rework. Recover the second via the running scheduler.
    retry, same_pr, new_source, new_checkpoint = interrupt(1)
    assert same_pr == pr and retry != attempt and new_source != source and new_checkpoint != checkpoint
    database('''
with db:
    db.execute('BEGIN IMMEDIATE')
    db.execute('DROP TRIGGER interrupt_publication')
    db.execute("UPDATE publication_intents SET created_at=datetime('now','-31 seconds') WHERE run_id=?", (run,))
deadline = time.monotonic() + 30
while db.execute('SELECT count(*) FROM publication_intents WHERE run_id=?', (run,)).fetchone()[0]:
    assert time.monotonic() < deadline, 'scheduler did not reconcile rework'
    time.sleep(.15)
records = [json.loads(e) for e, in db.execute('SELECT event FROM audit_log WHERE json_valid(event) ORDER BY rowid')]
resolved = [e for e in records if e.get('kind') == 'agent.publication_resolved' and e.get('run_id') == run]
assert len(resolved) == 2 and all(e['published'] and e['recovered'] for e in resolved)
reviews = db.execute('SELECT pr_id,source_oid,checkpoint FROM agent_reviews WHERE run_id=? ORDER BY rowid', (run,)).fetchall()
assert reviews == [(e['pr_id'], e['revision'], e['checkpoint']) for e in resolved]
deadline = time.monotonic() + 45
while time.monotonic() < deadline:
    records = [json.loads(e) for e, in db.execute("SELECT event FROM audit_log WHERE event LIKE '%workflow.%'")]
    receipts = [e for e in records if e.get('event') == 'workflow.discovery'
                and e.get('trigger') == 'pull_request' and e['publication'] == resolved[1]['attempt']]
    if receipts:
        break
    time.sleep(.2)
receipt, = receipts
assert receipt['outcome'] == 'matched' and receipt['source_oid'] == reviews[1][1], receipt
actor, = db.execute('SELECT actor FROM check_subscriptions WHERE run_id=?', (run,)).fetchone()
request, = [e for e in records if e.get('event') == 'workflow.requested'
            and e.get('trigger') == 'pull_request' and e['run_id'] == run]
assert db.execute('SELECT actor,attempt,due FROM merge_check_subscriptions WHERE run_id=?', (run,)).fetchone() == (actor,None,None)
assert actor == receipt['actor'] == request['actor'] and request['check']['publication'] == receipt['publication']
baseline, = [e for e in records if e.get('trigger') == 'jewel.run' and e['run_id'] == run]
assert baseline['actor'] == actor and baseline['revision'] == receipt['target_oid']
assert len(baseline['jobs']) == 3 and set(baseline['jobs']) == {row[0] for row in db.execute(
    'SELECT id FROM jobs WHERE run_id=? AND run_oid=?', (run, baseline['revision']))}
assert request['check']['target_oid'] == receipt['target_oid'] != reviews[0][1]
assert db.execute('SELECT count(*) FROM workflow_checks WHERE pr_id=? AND source_oid=?', reviews[1][:2]).fetchone() == (3,)
''')
    print('Agent publication: two SQLite aborts after Git CAS, backup restore, bad receipt refusal, '
          'startup and scheduled recovery, one PR, two reviews and one automatic workflow OK')


if __name__ == '__main__':
    if not os.environ['COMPOSE_PROJECT_NAME'].startswith('jewel-e2e-'):
        raise SystemExit('Only run against the temporary demo project')
    action, run = sys.argv[1:]
    assert str(UUID(run)) == run
    repo = '/data/repos/acme/e2e-api.git'
    container = compose('ps', '-q', 'jewel')
    if action == 'arm':
        arm(0)
    elif action == 'recover':
        recover()
    else:
        raise SystemExit('unknown action')
