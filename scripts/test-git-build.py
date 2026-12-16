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
        return result['error'] if reject else result['result']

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
    incoming = state / 'git-build/incoming' / digest(pack)
    # Sparse files exercise the logical quota without consuming hundreds of MiB.
    legacy = incoming.parent / digest(b'legacy')
    with legacy.open('xb') as file:
        file.truncate(256 << 20)
    assert rpc('prepare', reject=True, **manifest)['code'] == -32011
    assert not incoming.with_suffix('.part').exists() and not incoming.with_suffix('.lock').exists()
    legacy.unlink()
    interrupted = incoming.parent / digest(b'abandoned')
    assert rpc('prepare', digest=interrupted.name, total_size=9, chunks=[interrupted.name])['received'] == 0
    for ext in ('.part', '.lock'):
        os.utime(interrupted.with_suffix(ext), (1, 1))
    sentinel = root / 'unrelated'
    sentinel.write_bytes(b'keep')
    incoming.with_suffix('.part').symlink_to(sentinel)
    rpc('prepare', reject=True, **manifest)
    assert sentinel.read_bytes() == b'keep'
    incoming.with_suffix('.part').unlink()
    assert rpc('prepare', **manifest)['received'] == 0
    assert not any(interrupted.with_suffix(ext).exists() for ext in ('.part', '.lock'))
    incoming.with_suffix('.part').write_bytes(pack[:-1] + bytes([pack[-1] ^ 1]))
    assert rpc('prepare', **manifest)['received'] == 0
    assert incoming.with_suffix('.part').stat().st_size == 0
    incoming.with_suffix('.part').write_bytes(pack)
    assert rpc('prepare', **manifest)['complete']
    params = dict(repository=repo, bundle=digest(pack), revision=revision, size=len(tar))
    bad = digest(b'wrong archive')
    rpc('archive', reject=True, digest=bad, **params)
    for name in ('scratch', 'scratch-leases'):
        assert not list((state / 'git-build' / name).iterdir())
    assert not (state / 'artifacts' / bad).exists() and incoming.is_file()
    assert rpc('base', repository=repo)['base'] is None
    assert rpc('archive', digest=digest(tar), **params) == digest(tar)
    assert not incoming.exists() and (state / 'artifacts' / digest(tar)).read_bytes() == tar
    assert not incoming.with_suffix('.lock').exists()
    assert rpc('prepare', archive=digest(tar), archive_size=len(tar), **manifest)['complete']
    assert not incoming.with_suffix('.part').exists()
    assert rpc('archive', digest=digest(tar), **params) == digest(tar)
    assert rpc('base', repository=repo)['base'] == revision
    assert rpc('base', repository=digest(b'other'))['base'] is None
    cache = state / 'git-build/cache' / repo
    original = cache.read_bytes()
    other = digest(b'new-repo')
    with (cache.parent / 'reserved').open('xb') as file:
        file.truncate(512 << 20)
    (state / 'artifacts' / digest(tar)).unlink()
    assert rpc('prepare', **manifest)['received'] == 0
    incoming.with_suffix('.part').write_bytes(pack)
    assert rpc('prepare', **manifest)['complete']
    assert rpc('archive', digest=digest(tar), **dict(params, repository=other)) == digest(tar)
    assert rpc('base', repository=other)['base'] is None and cache.read_bytes() == original
    assert not incoming.exists() and not incoming.with_suffix('.lock').exists()
    for name in ('scratch', 'scratch-leases'):
        assert not list((state / 'git-build' / name).iterdir())
    print('Git storage: quota refusal, marked expiration, symlink rejection and cache-full archive delivery OK')
    cache.write_bytes(cache.read_bytes()[:-1])
    assert rpc('base', repository=repo)['base'] is None
    assert (state / 'artifacts' / digest(tar)).read_bytes() == tar
    print('Git snapshot: torn data repaired, wrong digest denied, lost receipt replayed, damaged cache ignored OK')


if __name__ == '__main__':
    assert os.getuid() != 0 and Path.home() == Path('/home/jewel')
    with tempfile.TemporaryDirectory() as tmp:
        exercise(Path(tmp), Path.home() / '.jewel/bin/jewel-node')
