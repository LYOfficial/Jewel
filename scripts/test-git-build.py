# SPDX-License-Identifier: GPL-3.0-or-later
"""Check the installed deployment node with a separate disposable cache."""
import base64
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import time


def digest(data):
    return hashlib.sha256(data).hexdigest()


def client(node, state):
    def rpc(method, reject=False, **params):
        method = method if '.' in method else 'git.' + method
        request = json.dumps(dict(id=1, method=method, params=params)) + '\n'
        result = json.loads(subprocess.check_output([node], input=request, text=True, timeout=15,
                            env=dict(os.environ, JEWEL_NODE_STATE_DIR=str(state))))
        assert ('error' in result) == reject, result
        return result['error'] if reject else result['result']
    return rpc


def job_copies(node, state):
    rpc = client(node, state)
    data = b'job and deployment archive'
    sha = digest(data)
    archive = state / 'artifacts' / sha
    job = archive.with_name('job-' + sha)
    marker, part = job.with_suffix('.lock'), job.with_suffix('.part')
    full = dict(digest=sha, total_size=len(data), offset=0, data=base64.b64encode(data).decode(), complete=True)
    start = dict(full, complete=False, data=base64.b64encode(data[:3]).decode())
    a, b, c = ('1' * 32, '2' * 32, '3' * 32)
    assert rpc('artifact.put_chunk', **full)['complete']
    assert rpc('job_artifact.put_chunk', receipt=a, **start)['transfer']['received'] == 3
    rpc('job_artifact.get_chunk', reject=True, digest=sha, offset=0)
    assert part.read_bytes() == data[:3] and not job.exists()
    for path in (marker, part):
        os.utime(path, (1, 1))
    other = dict(digest=digest(b'another'), total_size=7, chunks=[digest(b'another')])
    rpc('artifact.prepare', **other)
    assert not part.exists() and not marker.exists() and archive.read_bytes() == data
    assert rpc('job_artifact.put_chunk', receipt=b, **full)['transfer']['complete']
    assert not rpc('job_artifact.abandon', digest=sha, receipt=a)['removed']
    assert job.read_bytes() == data and marker.read_bytes().endswith(b.encode())
    assert rpc('job_artifact.put_chunk', receipt=c, **start)['receipt'] == c
    for path in (marker, part, job):
        os.utime(path, (1, 1))
    rpc('artifact.prepare', **other)
    assert not part.exists() and marker.read_bytes().endswith(c.encode())
    assert base64.b64decode(rpc('job_artifact.get_chunk', digest=sha, offset=0)['data']) == data
    rpc('job_artifact.remove', reject=True, digest=sha, receipt=b)
    if os.name == 'posix':
        part.symlink_to(archive)
        rpc('job_artifact.remove', reject=True, digest=sha, receipt=c)
        rpc('job_artifact.put_chunk', reject=True, receipt=a, **start)
        part.unlink()
    assert job.read_bytes() == archive.read_bytes() == data
    assert rpc('job_artifact.remove', digest=sha, receipt=c)['removed']
    assert not rpc('job_artifact.remove', digest=sha, receipt=c)['removed']
    # Drop the successful final reply. An earlier cleanup cannot remove it,
    # and replaying the matching cleanup after losing its reply is harmless.
    now = int(time.time()) * 1000
    a = f'{now:012x}70008' + 'a' * 15
    rpc('job_artifact.upload', reject=True, receipt=f'{now - 86400000:012x}' + a[12:], **full)
    assert not any(job.parent.glob(job.name + '*'))
    bad = dict(full, data=base64.b64encode(b'x' * len(data)).decode())
    rpc('job_artifact.upload', reject=True, receipt=a, **bad)
    assert not job.exists() and part.is_file() and marker.read_bytes().endswith(a.encode())
    assert rpc('job_artifact.abandon', digest=sha, receipt=a)['removed']
    assert not any(job.parent.glob(job.name + '*'))
    rpc('job_artifact.upload', receipt=a, **full)
    rpc('job_artifact.upload', reject=True, receipt=a[:-1] + '9', **start)
    assert not part.exists() and marker.read_bytes().endswith(a.encode())
    assert not rpc('job_artifact.abandon', digest=sha, receipt=c)['removed']
    marker.write_bytes(b'torn')
    rpc('job_artifact.abandon', reject=True, digest=sha, receipt=a)
    assert job.read_bytes() == data
    marker.write_bytes(b'jewel-job-v1:' + a.encode())
    assert rpc('job_artifact.abandon', digest=sha, receipt=a)['removed']
    assert not rpc('job_artifact.abandon', digest=sha, receipt=a)['removed']
    assert not any(job.parent.glob(job.name + '*')) and archive.read_bytes() == data
    print('Job copies: partial expiry, published receipt, stale remove, replay and deployment isolation OK')


def archive_receipts(rpc, artifacts):
    data = b'relay archive published under a lease'
    sha = digest(data)
    path = artifacts / sha
    part = path.with_suffix('.part')
    first, second = ('1' * 12 + '70008' + '0' * 14 + n for n in ('1', '2'))
    full = dict(digest=sha, offset=0, total_size=len(data), complete=True, data=base64.b64encode(data).decode())
    manifest = dict(digest=sha, total_size=len(data), chunks=[sha])

    def remove(receipt, reject=False):
        reply = rpc('release_archive.remove', reject=reject, digest=sha, receipt=receipt)
        if not reject:
            assert reply['receipt'] == receipt and reply['digest'] == sha
            return reply['outcome']

    assert rpc('artifact.put_chunk', archive_receipt=first, **full)['complete']
    assert rpc('artifact.prepare', archive_receipt=second, **manifest)['complete']
    rpc('artifact.prepare', reject=True, archive_receipt=None, **manifest)
    rpc('artifact.remove', reject=True, digest=sha)
    backup = path.with_suffix('.orig')
    path.rename(backup)
    path.write_bytes(data)
    os.setxattr(path, 'user.jewel.archive_v1', os.getxattr(backup, 'user.jewel.archive_v1'))
    remove(second, True)
    assert path.read_bytes() == data
    backup.replace(path)
    assert remove(first) == 'superseded'
    rpc('artifact.put_chunk', reject=True, archive_receipt=first, **full)
    assert remove(first) == 'superseded' and path.read_bytes() == data
    link = artifacts / 'other-link'
    link.hardlink_to(path)
    remove(second, True)
    link.unlink()
    path.write_bytes(b'wrong')
    remove(second, True)
    path.write_bytes(data)
    part.write_bytes(b'keep partial')
    assert remove(second) == 'removed' and remove(second) == 'absent'
    assert not path.exists() and part.read_bytes() == b'keep partial'
    part.write_bytes(data)
    assert rpc('artifact.prepare', archive_receipt=second, **manifest)['complete']
    assert remove(second) == 'removed'
    assert rpc('artifact.put_chunk', archive_receipt=first, **full)['complete']
    assert rpc('artifact.prepare', **manifest)['complete']
    assert remove(first) == 'unowned'
    assert rpc('artifact.prepare', archive_receipt=second, **manifest)['complete']
    assert remove(second) == 'unowned' and path.read_bytes() == data
    os.setxattr(path, 'user.jewel.archive_v1', b'bad')
    remove(second, True)
    assert path.read_bytes() == data
    print('Relay archive: delayed receipt, partial, hardlink, corruption and legacy ownership protected OK')


def exercise(root, node):
    def git(*args):
        return subprocess.check_output(['git', *args], cwd=root, timeout=10)

    state = root / 'state'
    rpc = client(node, state)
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
    artifacts = state / 'artifacts'
    artifacts.mkdir(exist_ok=True)
    reserved = artifacts / 'reserved'
    policy = state / 'artifact-quota-mib'
    policy.write_text('1\n')
    with reserved.open('xb') as file:
        file.truncate(1 << 20)
    assert rpc('node.info')['artifact_quota'] == dict(limit_bytes=1 << 20, used_bytes=1 << 20)
    assert rpc('archive', reject=True, digest=digest(tar), **params)['code'] == -32011
    assert incoming.is_file() and not (artifacts / digest(tar)).exists()
    assert rpc('base', repository=repo)['base'] is None
    reserved.unlink()
    first, second = ('2' * 12 + '70008' + '0' * 14 + n for n in ('1', '2'))
    assert rpc('archive', digest=digest(tar), archive_receipt=first, **params) == digest(tar)
    assert not incoming.exists() and (state / 'artifacts' / digest(tar)).read_bytes() == tar
    assert not incoming.with_suffix('.lock').exists()
    assert rpc('prepare', archive=digest(tar), archive_size=len(tar), **manifest)['complete']
    assert not incoming.with_suffix('.part').exists()
    assert rpc('archive', digest=digest(tar), archive_receipt=second, **params) == digest(tar)
    assert rpc('release_archive.remove', digest=digest(tar), receipt=first)['outcome'] == 'superseded'
    assert rpc('base', repository=repo)['base'] == revision
    assert rpc('base', repository=digest(b'other'))['base'] is None
    cache = state / 'git-build/cache' / repo
    original = cache.read_bytes()
    other = digest(b'new-repo')
    with (cache.parent / 'reserved').open('xb') as file:
        file.truncate(512 << 20)
    assert rpc('release_archive.remove', digest=digest(tar), receipt=second)['outcome'] == 'removed'
    assert not (artifacts / digest(tar)).exists() and rpc('base', repository=repo)['base'] == revision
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
    data = b'job or relay'
    target = artifacts / digest(data)
    chunk = dict(digest=target.name, total_size=len(data), offset=0, data=base64.b64encode(data[:4]).decode())
    relay = dict(digest=target.name, total_size=len(data), chunks=[target.name])
    assert rpc('artifact.put_chunk', **chunk)['received'] == 4
    with reserved.open('xb') as file:
        file.truncate(8 << 30)
    assert rpc('artifact.prepare', reject=True, **relay)['code'] == -32011
    rest = dict(chunk, offset=4, data=base64.b64encode(data[4:]).decode(), complete=True)
    assert rpc('artifact.put_chunk', reject=True, **rest)['code'] == -32011
    assert target.with_suffix('.part').read_bytes() == data[:4]
    assert rpc('artifact.prepare', digest=digest(tar), total_size=len(tar), chunks=[digest(tar)])['complete']
    assert rpc('archive', digest=digest(tar), **params) == digest(tar)
    reserved.unlink()
    policy.write_text('0')
    assert rpc('artifact.put_chunk', reject=True, **rest)['code'] == -32011
    assert rpc('artifact.prepare', digest=digest(tar), total_size=len(tar), chunks=[digest(tar)])['complete']
    assert target.with_suffix('.part').read_bytes() == data[:4]
    policy.unlink()
    assert rpc('node.info')['artifact_quota'] == dict(limit_bytes=8 << 30,
                                                       used_bytes=sum(f.stat().st_size for f in artifacts.iterdir()))
    assert rpc('artifact.put_chunk', **rest)['complete'] and target.read_bytes() == data
    target.with_suffix('.part').write_bytes(b'interrupted redundant upload')
    for path in (target, target.with_suffix('.part'), target.with_suffix('.lock')):
        os.utime(path, (1, 1))
    assert rpc('artifact.prepare', **manifest)['received'] == 0
    assert target.read_bytes() == data and not target.with_suffix('.part').exists()
    assert (artifacts / digest(tar)).read_bytes() == tar
    print('Artifacts: shared quota, partial resume, replay under pressure and published tar retention OK')
    job_copies(node, state)
    archive_receipts(rpc, artifacts)


if __name__ == '__main__':
    assert os.getuid() != 0 and Path.home() == Path('/home/jewel')
    with tempfile.TemporaryDirectory() as tmp:
        exercise(Path(tmp), Path.home() / '.jewel/bin/jewel-node')
