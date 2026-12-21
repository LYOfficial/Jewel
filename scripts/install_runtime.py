# SPDX-License-Identifier: GPL-3.0-or-later
"""Bootstrap a new local Jewel installation from an authenticated Docker save archive."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import stat
import subprocess
import sys
import tarfile
import tempfile
import time
import zlib

if sys.platform == 'linux':
    import fcntl

if __name__ == '__main__' and sys.flags.isolated:
    sys.path.insert(0, str(Path(__file__).resolve().parent))
import install_compose


ROOT = Path(__file__).resolve().parents[1]
LIMIT = 256 * 1024**2
ENV = {'PATH': '/usr/bin:/bin', 'LC_ALL': 'C', 'DOCKER_HOST': 'unix:///var/run/docker.sock'}


def unique(pairs):
    data = dict(pairs)
    if len(data) != len(pairs):
        raise ValueError('Duplicate manifest field')
    return data


def read_file(path, limit):
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError('Expected a regular archive file')
    with path.open('rb') as stream:
        data = stream.read(limit + 1)
    if not 0 < len(data) <= limit:
        raise ValueError('Unexpected archive size')
    return data


def verify_archive(archive, sha, digest):
    if not re.fullmatch('[0-9a-f]{40}', sha) or not re.fullmatch('[0-9a-f]{64}', digest):
        raise ValueError('Use the full commit and archive SHA-256 from the accepted run')
    try:
        if not stat.S_ISDIR(archive.lstat().st_mode):
            raise ValueError('Expected an extracted archive directory')
        ident = read_file(archive / 'image.id', 72)
        if not re.fullmatch(rb'sha256:[0-9a-f]{64}\n?', ident):
            raise ValueError('Invalid image ID')
        image = ident.decode().strip()
        config = 'blobs/sha256/' + image[7:]
        path = archive / 'image.tar.gz'
        if hashlib.sha256(read_file(path, LIMIT)).hexdigest() != digest:
            raise ValueError('Archive SHA-256 mismatch')
        # Read metadata only. No archive entry is extracted onto the host.
        seen = set()
        records = {}
        with tarfile.open(path, 'r|gz') as tar:
            for member in tar:
                if (member.name in seen or len(seen) >= 4096 or member.offset_data + member.size > 2 * LIMIT
                        or not (member.isdir() or member.isfile()) or member.name.startswith('/')
                        or '..' in member.name.split('/')):
                    raise ValueError('Unexpected Docker save entry')
                seen.add(member.name)
                if member.name in ('manifest.json', config):
                    if not member.isfile() or not 0 < member.size <= 1024**2:
                        raise ValueError('Invalid Docker metadata')
                    records[member.name] = tar.extractfile(member).read()
        entries = json.loads(records['manifest.json'], object_pairs_hook=unique)
        if (not isinstance(entries, list) or len(entries) != 1 or not isinstance(entries[0], dict)
                or entries[0].get('RepoTags') != ['jewel:verified-' + sha] or entries[0].get('Config') != config
                or hashlib.sha256(records[config]).hexdigest() != image[7:]):
            raise ValueError('Archive, commit and image ID do not match')
        return image
    except (OSError, tarfile.TarError, EOFError, KeyError, ValueError, RecursionError, zlib.error):
        raise ValueError('Check the archive files, digest and commit') from None


def load_image(stage, image, image_id):
    started = time.monotonic_ns()
    subprocess.run(['/bin/bash', ROOT / 'scripts/load-runtime.sh', image.split('-')[-1], stage],
                   cwd=stage, env=ENV, stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=300)
    elapsed = (time.monotonic_ns() - started) // 1_000_000
    actual = subprocess.run(['docker', 'image', 'inspect', '--format', '{{.Id}} {{.Os}}/{{.Architecture}}', image],
                            cwd=stage, env=ENV, stdin=subprocess.DEVNULL, capture_output=True, check=True, timeout=15)
    if actual.stdout.strip() != (image_id + ' linux/amd64').encode():
        raise RuntimeError('Unexpected image ID or platform')
    print(f'Verified runtime: {image} {image_id} linux/amd64 load={elapsed}ms', flush=True)
    return started


def prepare(root, project, port, archive, sha, digest, report, *, zip_digest=None):
    if (not re.fullmatch(r'jewel(?:-install-[a-f0-9]{16})?', project)
            or type(port) is not int or not 1024 <= port <= 65535):
        raise ValueError('Invalid project or port')
    if sys.platform != 'linux':
        raise RuntimeError('This installer requires Linux')
    # Two different target directories can still address the same Docker project.
    # The abstract socket is local to this network namespace and dies with the process.
    with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as guard:
        try:
            guard.bind(b'\0jewel-install:' + project.encode('ascii'))
        except OSError:
            raise RuntimeError('Could not reserve the local Compose project') from None
        _prepare_locked(root, project, port, archive, sha, digest, report, zip_digest)


def _stage_archive(archive, stage, sha, digest, zip_digest):
    if zip_digest is not None:
        from install_zip import unpack

        unpack(archive, zip_digest, stage)
    else:
        if not stat.S_ISDIR(archive.lstat().st_mode):
            raise ValueError('Use --zip-sha256 with the downloaded ZIP or provide the extracted directory')
        for name, limit in [('image.id', 72), ('image.tar.gz', LIMIT)]:
            (stage / name).write_bytes(read_file(archive / name, limit))
    return verify_archive(stage, sha, digest)


def _prepare_locked(root, project, port, archive, sha, digest, report, zip_digest):
    try:
        fd = os.open(root, os.O_DIRECTORY | os.O_NOFOLLOW)
    except OSError:
        raise ValueError('Create a new private installation directory first') from None
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        info = os.fstat(fd)
        if (info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o700 or os.listdir(fd)
                or not os.path.samestat(info, root.lstat())):
            raise ValueError('Installation requires an empty directory owned by you with mode 0700')
        # Never pass a replaceable download path to docker load after validation.
        with tempfile.TemporaryDirectory(prefix='jewel-archive-', dir='/tmp') as directory:
            stage = Path(directory)
            image_id = _stage_archive(archive, stage, sha, digest, zip_digest)
            image = 'jewel:verified-' + sha
            started = None
            reported = False

            def load():
                nonlocal started
                if started is not None:
                    raise RuntimeError('Duplicate image load')
                started = load_image(stage, image, image_id)

            def ready(key, end):
                nonlocal reported
                if reported or started is None or not started <= key <= end:
                    raise RuntimeError('Invalid readiness timing')
                reported = True
                report(started, key, end)

            install_compose.install(root, project, port, image, image_id, load, ready)
            if not reported:
                raise RuntimeError('No readiness measurement received')
    except (OSError, subprocess.SubprocessError):
        raise RuntimeError('Check directory ownership, lock, local Docker and archive availability') from None
    finally:
        os.close(fd)


def check_checkout(commit):
    def git(*cmd):
        return subprocess.run(['git', *cmd], cwd=ROOT, env=ENV, stdin=subprocess.DEVNULL,
                              capture_output=True, check=True, timeout=15).stdout.strip()

    if (not re.fullmatch('[a-f0-9]{40}', commit) or git('rev-parse', 'HEAD') != commit.encode()
            or git('status', '--porcelain', '--untracked-files=normal')):
        raise ValueError('Use a clean checkout of the accepted commit')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('archive', type=Path, help='Actions ZIP with --zip-sha256, or directory with image.tar.gz and image.id')
    parser.add_argument('directory', type=Path, help='empty, private installation directory (0700)')
    parser.add_argument('--commit', required=True, help='full accepted Git commit')
    parser.add_argument('--sha256', required=True, help='image.tar.gz digest from the same Compose run')
    parser.add_argument('--zip-sha256', help='Actions artifact SHA-256, 64 lowercase hex digits, required for ZIP input')
    parser.add_argument('--port', type=int, default=3000, help='loopback port (default: 3000)')
    args = parser.parse_args()
    if not sys.flags.isolated or sys.platform != 'linux':
        parser.error('Use python3 -I on Linux')
    os.umask(0o077)

    def report(started, key, end):
        print(f'Archive load to ready: {(end-started)/1e9:.2f}s; key generation to ready: {(end-key)/1e9:.2f}s')

    try:
        check_checkout(args.commit)
        prepare(args.directory.absolute(), 'jewel', args.port, args.archive, args.commit, args.sha256, report,
                zip_digest=args.zip_sha256)
    except (OSError, subprocess.SubprocessError, ValueError, RuntimeError) as exc:
        reason = str(exc) if type(exc) in (RuntimeError, ValueError) else 'Check Git, Docker and file permissions'
        sys.exit(f'Install stopped: {reason}. Inspect the project and preserve any .env and data before retrying.')
    print(f'Jewel is ready at http://127.0.0.1:{args.port}/')
    print('Back up .env privately. In the installation directory, read the initial credentials with:')
    print('docker compose exec jewel cat /data/bootstrap-admin.txt')


if __name__ == '__main__':
    main()
