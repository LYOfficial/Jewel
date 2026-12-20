# SPDX-License-Identifier: GPL-3.0-or-later
"""Real Git, admission and cumulative counters after an offline restore."""
from contextlib import closing
from pathlib import Path
import runpy
import sqlite3
import tomllib
from urllib.request import ProxyHandler, build_opener, install_opener


imports = runpy.run_path(str(Path(__file__).with_name('test-import.py')))
oauth, api, git = imports['oauth'], imports['api'], imports['git']
config = '[data]\nreserve_mib=32\n[import]\n'


class Forge(imports['Forge']):
    estimate = 5

    def reply(self, value, status=200):
        if isinstance(value, dict) and 'full_name' in value:
            value = dict(value, size=self.estimate)
        return super().reply(value, status)


def ticket(admin, name):
    selection = dict(source='https://github.com/writer/one', owner='admin', name=name)
    body = dict(access=dict(provider='github', pat=imports['PAT']), repositories=[selection],
                history=False, collision='fail')
    preview = api('import-jobs/preview', body, admin)
    assert preview['size_kib'] == Forge.estimate
    return dict(body, confirmation=preview['confirmation'])


def exercise(directory, admin):
    Forge.src = imports['fixture'](directory)
    assert 'import_quota' not in api('admin/storage', token=admin)
    job = api('import-jobs', ticket(admin, 'before'), admin, 202)['id']
    path = 'import-jobs/' + job
    report = imports['wait'](path, admin, lambda j: j['state'] not in ('queued', 'running'))
    assert report['job']['state'] == 'succeeded'
    used = report['items'][0]['summary']['bytes']
    assert 0 < used < 1 << 20
    (directory / 'fixture.toml').write_text(config + 'total_mib=1\n', encoding='utf8')
    Forge.restart()
    quota = dict(limit_bytes=1 << 20, used_bytes=used, reserved_bytes=0)
    assert api('admin/storage', token=admin)['import_quota'] == quota
    restored = Forge.restore_fresh()
    snapshot = tomllib.loads((restored / 'jewel.restored.toml').read_text(encoding='utf8'))
    assert snapshot['import']['total_mib'] == 1
    assert api(path, token=admin) == report
    assert api('admin/storage', token=admin)['import_quota'] == quota
    assert git(restored / 'repos/admin/before.git', 'rev-parse', 'HEAD') == git(Forge.src, 'rev-parse', 'HEAD')
    Forge.estimate = 1024
    assert api('import-jobs', ticket(admin, 'over'), admin, 507)['code'] == 'import_quota_exceeded'
    assert not (restored / 'repos/admin/over.git').exists()
    with closing(sqlite3.connect(restored / 'jewel.db')) as db:
        assert db.execute('SELECT count(*) FROM import_jobs').fetchone() == (1,)
        assert not db.execute('SELECT 1 FROM import_queue').fetchall()
        assert db.execute('PRAGMA integrity_check').fetchall() == [('ok',)]
        assert not db.execute('PRAGMA foreign_key_check').fetchall()
    for folder in (restored, directory / 'offline-snapshot'):
        for file in folder.glob('jewel.db*'):
            data = file.read_bytes()
            assert imports['PAT'].encode() not in data and admin.encode() not in data
    print('Import quota: previously unmetered Git preserved, fresh restore, receipt, refusal and SQLite/FK OK')


if __name__ == '__main__':
    install_opener(build_opener(ProxyHandler({})))
    with oauth['instance'](Forge, config_text=config, extra_secrets=(imports['PAT'],)) as (root, token, _):
        exercise(root, token)
    assert not root.exists()
