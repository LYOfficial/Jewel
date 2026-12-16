# SPDX-License-Identifier: GPL-3.0-or-later
"""Age only two real transfer receipts in the disposable Compose acceptance project."""
import json
import os
import re
import subprocess
import sys

from demo_lease import helper


def main(live, failed, verify=False):
    project = os.environ['COMPOSE_PROJECT_NAME']
    if not __debug__ or not re.fullmatch(r'jewel-e2e-[a-f0-9]{20}', project):
        raise SystemExit('Only run against a disposable acceptance project')
    volume = project + '_jewel-data'
    labels = json.loads(subprocess.check_output(['docker', 'volume', 'inspect', volume], timeout=10))[0]['Labels']
    assert labels['com.docker.compose.project'] == project and labels['com.docker.compose.volume'] == 'jewel-data'
    rows = json.loads(subprocess.check_output([
        *helper(project), '--network', 'none', '--pull', 'never', '--read-only',
        '--user', '10001:10001', '--mount', f'type=volume,src={volume},dst=/data',
        os.environ['JEWEL_DEMO_PYTHON'], 'python3', '-I', '-c', '''
import json, sqlite3, sys
live, failed, verify = sys.argv[1:]
with sqlite3.connect('file:/data/jewel.db?mode=rw', uri=True, timeout=10) as db:
    rows = db.execute("""SELECT d.id,d.state,b.transport,t.digest,g.archive_digest,a.digest,a.receipt,a.executed
        FROM deployments d JOIN run_releases b ON b.deployment_id=d.id
        JOIN release_transfers t ON t.deployment_id=d.id AND t.confirmed=t.total
        LEFT JOIN release_git_sources g ON g.deployment_id=d.id
        LEFT JOIN release_archives a ON a.deployment_id=d.id
        WHERE d.id IN (?,?) AND b.phase='finished' ORDER BY d.rowid""",(live,failed)).fetchall()
    good, bad = rows
    assert good[:3] == (live,'succeeded','relay') and good[3] == good[5] and good[7] == 1
    assert bad[:3] == (failed,'rolled_back','git-build') and bad[3] != bad[4] != good[3]
    if verify == 'True':
        assert bad[5:] == (bad[4],None,1)
        assert db.execute("""SELECT count(*) FROM audit_log WHERE json_extract(event,'$.event')='release.archive_retired'
            AND json_extract(event,'$.deployment_id')=? AND json_extract(event,'$.outcome')='removed'""",(failed,)).fetchone()==(1,)
    else:
        assert bad[4] == bad[5] and bad[7] == 1
    print(json.dumps(rows))
''', live, failed, str(verify)], timeout=25))
    good, bad = rows
    for sha in (good[3], bad[4]):
        assert re.fullmatch('[0-9a-f]{64}', sha)
    subprocess.run(['docker', 'compose', 'exec', '-T', '--user', 'jewel', 'sshd-deploy', 'python3', '-I', '-c', '''
from pathlib import Path
import hashlib, os, struct, sys
root = Path('/home/jewel/.jewel/artifacts')
for name, receipt in zip(sys.argv[1::2], sys.argv[2::2]):
    path = root / name
    if receipt:
        assert hashlib.sha256(path.read_bytes()).hexdigest() == name
        meta = path.stat()
        assert os.getxattr(path,'user.jewel.archive_v1') == receipt.encode() + struct.pack('<QQ',meta.st_dev,meta.st_ino)
    else:
        assert not path.exists()
''', good[3], good[6], bad[4], bad[6] or ''], check=True, timeout=15)
    if verify:
        print('Expired Git tar collected; live relay tar, rollback target and Git history retained OK')
    else:
        # Only expose the two receipts to the collector after checking both inodes.
        subprocess.run([*helper(project), '--network', 'none', '--pull', 'never', '--read-only',
                        '--user', '10001:10001', '--mount', f'type=volume,src={volume},dst=/data',
                        os.environ['JEWEL_DEMO_PYTHON'], 'python3', '-I', '-c', '''
import sqlite3, sys
with sqlite3.connect('file:/data/jewel.db?mode=rw', uri=True, timeout=10) as db:
    assert db.execute("""UPDATE deployments SET updated_at=datetime('now','-31 days')
        WHERE (id, (SELECT receipt FROM release_archives WHERE deployment_id=id)) IN ((?,?),(?,?))""",
        sys.argv[1:]).rowcount == 2
''', live, good[6], failed, bad[6]], check=True, timeout=25)


if __name__ == '__main__':
    main(sys.argv[1], sys.argv[2], sys.argv[3:] == ['--verify'])
