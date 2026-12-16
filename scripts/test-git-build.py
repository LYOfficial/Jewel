# SPDX-License-Identifier: GPL-3.0-or-later
"""Check the installed deployment node with a separate disposable cache."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile


def digest(data):
    return hashlib.sha256(data).hexdigest()


def exercise(root, node):
    def git(*args):
        return subprocess.check_output(['git', *args], cwd=root, timeout=10)

    def rpc(method, reject=False, **params):
        request = json.dumps(dict(id=1, method='git.' + method, params=params)) + '\n'
        result = json.loads(subprocess.check_output([node], input=request, text=True, timeout=15,
                            env=dict(os.environ, JEWEL_NODE_STATE_DIR=str(state))))
        assert ('error' in result) == reject, result
        return result.get('result')

    state = root / 'state'
    repo = digest(b'repo')
    assert rpc('base', repository=repo) == {'base': None}
    rpc('base', reject=True, repository='../other')
    git('init', '-q', '-b', 'release')
    (root / 'source').write_bytes(os.urandom(262144))
    git('add', 'source')
    git('-c', 'user.name=Demo', '-c', 'user.email=test@example.org', 'commit', '-qm', 'source')
    revision = git('rev-parse', 'HEAD').decode().strip()
    tar = git('archive', revision)
    git('bundle', 'create', '--version=2', 'source.bundle', 'refs/heads/release')
    pack = (root / 'source.bundle').read_bytes()
    manifest = dict(digest=digest(pack), total_size=len(pack), chunks=[digest(pack)])
    assert rpc('prepare', **manifest)['received'] == 0
    incoming = state / 'git-build/incoming' / digest(pack)
    incoming.with_suffix('.part').write_bytes(pack[:-1] + bytes([pack[-1] ^ 1]))
    assert rpc('prepare', **manifest)['received'] == 0
    assert incoming.with_suffix('.part').stat().st_size == 0
    incoming.with_suffix('.part').write_bytes(pack)
    assert rpc('prepare', **manifest)['complete']
    params = dict(repository=repo, bundle=digest(pack), revision=revision, size=len(tar))
    bad = digest(b'wrong archive')
    rpc('archive', reject=True, digest=bad, **params)
    assert not (state / 'artifacts' / bad).exists() and incoming.is_file()
    assert rpc('base', repository=repo)['base'] is None
    assert rpc('archive', digest=digest(tar), **params) == digest(tar)
    assert not incoming.exists() and (state / 'artifacts' / digest(tar)).read_bytes() == tar
    assert rpc('prepare', archive=digest(tar), archive_size=len(tar), **manifest)['complete']
    assert not incoming.with_suffix('.part').exists()
    assert rpc('archive', digest=digest(tar), **params) == digest(tar)
    assert rpc('base', repository=repo)['base'] == revision
    assert rpc('base', repository=digest(b'other'))['base'] is None
    cache = state / 'git-build/cache' / repo
    cache.write_bytes(cache.read_bytes()[:-1])
    assert rpc('base', repository=repo)['base'] is None
    assert (state / 'artifacts' / digest(tar)).read_bytes() == tar
    print('Git snapshot: torn data repaired, wrong digest denied, lost receipt replayed, damaged cache ignored OK')


if __name__ == '__main__':
    assert os.getuid() != 0 and Path.home() == Path('/home/jewel')
    with tempfile.TemporaryDirectory() as tmp:
        exercise(Path(tmp), Path.home() / '.jewel/bin/jewel-node')
