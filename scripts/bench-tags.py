# SPDX-License-Identifier: GPL-3.0-or-later
"""Check tag pagination and print HTTP timings on a throwaway Jewel instance."""
from pathlib import Path
import runpy
import subprocess
from time import monotonic


def exercise():
    fixture = runpy.run_path(str(Path(__file__).with_name('test-oauth.py')))
    api = fixture['api']
    with fixture['instance']() as (root, admin, _):
        api('repositories', dict(owner='admin', name='demo'), admin, 201)
        repo = root / 'repos/admin/demo.git'
        path = 'repositories/admin/demo/'
        change = dict(path='v', content='1', create_only=True)
        seed = dict(branch='main', initialize=True, expected_head='', message='seed', changes=[change])
        head = api(path + 'commit', seed, admin, 201)['commit_id']

        def git(*args, data=None):
            return subprocess.check_output(['git', '-C', repo, *args], input=data, timeout=30)

        def check(query, expected, more):
            start = monotonic()
            page = api(path + 'tags' + query, token=admin)
            ms = round((monotonic() - start) * 1000)
            assert [(r['name'], r['object_id'], r['commit_id']) for r in page['items']] == expected
            assert page['more'] == more
            print(f'{query or "first"}: {len(expected)} tags, more={more}, {ms} ms')

        # Populate only this fresh fixture, avoiding 50,000 loose files.
        tags = [(f'release/v{i:05d}', head, head) for i in range(50_000)]
        packed = repo / 'packed-refs'
        with packed.open('xb') as out:
            for name, oid, _ in tags:
                out.write(f'{oid} refs/tags/{name}\n'.encode())
        git('symbolic-ref', 'refs/tags/0-hidden', 'refs/tags/release/v00000')
        check('', tags[:25], True)
        check('?offset=49975', tags[-25:], False)
        check('?q=ASE/V4999', tags[-10:], False)
        check('?q=missing', [], False)
        check('?limit=500', tags[:100], True)

        # A different large result set must still use Git's original order
        # beyond the distinct-object bound. Keep the two workloads separate.
        git('symbolic-ref', '--delete', 'refs/tags/0-hidden')
        packed.unlink()
        commands = ''.join(f'commit refs/heads/topic\ncommitter Demo <test@example.org> {1700000000+i} +0000\n'
                           f'data 1\nx\n\nreset refs/tags/build/{i:03d}\nfrom refs/heads/topic\n\n'
                           for i in range(520))
        git('fast-import', '--quiet', data=commands.encode())
        rows = git('for-each-ref', '--sort=refname', '--sort=-creatordate',
                   '--format=%(refname:strip=2) %(objectname)', 'refs/tags/').decode().splitlines()
        unique = [(n, oid, oid) for n, oid in (row.split() for row in rows)]
        assert len({oid for _, oid, _ in unique}) == 520
        check('?offset=510', unique[510:], False)
        check('?q=build/51', unique[:10], False)


if __name__ == '__main__':
    exercise()
