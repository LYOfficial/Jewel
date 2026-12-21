# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline contracts for archive verification and first-install admission."""
from contextlib import redirect_stderr, redirect_stdout
from hashlib import sha256
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch
import zipfile

import install_runtime

if sys.platform == 'linux':
    import fcntl


SHA = '0123456789abcdefabcd' * 2
IMAGE = 'jewel:verified-' + SHA
CONFIG = b'{"architecture":"amd64", "os":"linux"}\n'
HEX = sha256(CONFIG).hexdigest()
IMAGE_ID = 'sha256:' + HEX
BLOB = 'blobs/sha256/' + HEX
ENTRY = {'Config': BLOB, 'RepoTags': [IMAGE], 'Layers': []}
MANIFEST = ('manifest.json', json.dumps([ENTRY]).encode())
PROJECT = 'jewel'
PORT = 3000
SECRET = 'private-install-canary'


class Fixture(unittest.TestCase):
    def setUp(self):
        processes = patch('subprocess.Popen', side_effect=AssertionError('Unexpected subprocess'))
        self.process = processes.start()
        self.addCleanup(processes.stop)
        self.addCleanup(self.process.assert_not_called)
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve()
        self.archive = self.base / 'archive'
        self.archive.mkdir()
        self.image = self.archive / 'image.tar.gz'
        self.identity = self.archive / 'image.id'
        self.identity.write_bytes((IMAGE_ID + '\n').encode())
        self.pack((BLOB, CONFIG), MANIFEST)

    def pack(self, *members):
        with tarfile.open(self.image, 'w:gz') as tar:
            for name, data in members:
                member = tarfile.TarInfo(name)
                if isinstance(data, str):
                    member.type = tarfile.SYMTYPE
                    member.linkname = data
                    tar.addfile(member)
                else:
                    member.size = len(data)
                    tar.addfile(member, io.BytesIO(data))
        # Even an invalid manifest must reach the inner checks with a valid digest.
        self.digest = sha256(self.image.read_bytes()).hexdigest()

    def download(self):
        path = self.base / 'release.zip'
        with zipfile.ZipFile(path, 'x', compression=zipfile.ZIP_DEFLATED) as package:
            for member in (self.identity, self.image):
                package.write(member, member.name)
        return path, sha256(path.read_bytes()).hexdigest()

    def symlink(self, link, target):
        try:
            link.symlink_to(target, target_is_directory=target.is_dir())
        except OSError as error:
            if sys.platform != 'win32':
                raise
            self.skipTest(f'Symlink creation unavailable: {error}')

    def reject(self, function, *args, error=ValueError):
        out, err = io.StringIO(), io.StringIO()
        with redirect_stdout(out), redirect_stderr(err), self.assertRaises(error) as failure:
            function(*args)
        self.assertNotIn(SECRET, out.getvalue() + err.getvalue() + str(failure.exception))


class Command(Fixture):
    def invoke(self, git, prepare, port='3300', package=None):
        args = ['install_runtime.py', str(package[0] if package else self.archive), str(self.base / 'live'),
                '--commit', SHA, '--sha256', self.digest, '--port', port]
        if package:
            args.extend(['--zip-sha256', package[1]])
        with patch.object(sys, 'argv', args), patch.object(sys, 'platform', 'linux'), \
                patch.object(sys, 'flags', Mock(isolated=True)), patch.object(os, 'umask'), \
                patch.object(subprocess, 'run', side_effect=git), patch.object(install_runtime, 'prepare', prepare):
            install_runtime.main()

    def test_commit_and_clean_checkout_before_install(self):
        for head, status in [('0' * 40, ''), (SHA, ' M docker-compose.yml'), (SHA, '?? ' + SECRET)]:
            prepare = Mock()
            self.reject(self.invoke, [Mock(stdout=head.encode()), Mock(stdout=status.encode())], prepare,
                        error=SystemExit)
            prepare.assert_not_called()

    def test_command_uses_verified_commit_and_custom_port(self):
        prepare = Mock(side_effect=lambda *args, **kwargs: args[-1](1, 2, 3))
        with redirect_stdout(io.StringIO()) as output:
            self.invoke([Mock(stdout=SHA.encode() + b'\n'), Mock(stdout=b'')], prepare)
        prepare.assert_called_once()
        self.assertEqual(prepare.call_args.args[:-1], (self.base / 'live', 'jewel', 3300, self.archive, SHA, self.digest))
        self.assertIn('http://127.0.0.1:3300/', output.getvalue())
        self.assertNotIn('JEWEL_MASTER_KEY=', output.getvalue())

    def test_zip_cli_keeps_two_independent_digests(self):
        package = self.download()
        prepare = Mock(side_effect=lambda *args, **kwargs: args[-1](1, 2, 3))
        with redirect_stdout(io.StringIO()):
            self.invoke([Mock(stdout=SHA.encode()), Mock(stdout=b'')], prepare, package=package)
        prepare.assert_called_once()
        self.assertEqual(prepare.call_args.args[3:6], (package[0], SHA, self.digest))
        self.assertEqual(prepare.call_args.kwargs, {'zip_digest': package[1]})

    def test_load_once_then_verify_engine_platform_and_id(self):
        for result in (IMAGE_ID + ' linux/amd64', IMAGE_ID + ' linux/arm64', 'sha256:' + '0' * 64 + ' linux/amd64'):
            with patch.object(subprocess, 'run', side_effect=[Mock(stdout=SECRET), Mock(stdout=result.encode())]) as run, \
                    redirect_stdout(io.StringIO()) as output:
                if result == IMAGE_ID + ' linux/amd64':
                    self.assertGreater(install_runtime.load_image(self.archive, IMAGE, IMAGE_ID), 0)
                    self.assertIn('Verified runtime: ' + IMAGE, output.getvalue())
                else:
                    self.reject(install_runtime.load_image, self.archive, IMAGE, IMAGE_ID, error=RuntimeError)
                    self.assertEqual(output.getvalue(), '')
                self.assertNotIn(SECRET, output.getvalue())
                self.assertEqual(len(run.call_args_list), 2)
                load, inspect = run.call_args_list
                self.assertEqual(load.args[0][-2:], [SHA, self.archive])
                self.assertEqual(inspect.args[0][-1], IMAGE)
                for call in (load, inspect):
                    self.assertTrue(call.kwargs['check'] and call.kwargs['capture_output'])
                    self.assertEqual(call.kwargs['env']['DOCKER_HOST'], 'unix:///var/run/docker.sock')


class Archive(Fixture):
    def test_download_requires_both_digests_and_matching_commit(self):
        path, outer = self.download()
        for commit, inner, zip_digest in [(SHA, self.digest, None), (SHA, self.digest, ''),
                                          (SHA, self.digest, self.digest), (SHA, outer, outer),
                                          ('0' * 40, self.digest, outer)]:
            with self.subTest(commit=commit, inner=inner, zip_digest=zip_digest), tempfile.TemporaryDirectory() as root:
                self.reject(install_runtime._stage_archive, path, Path(root), commit, inner, zip_digest)
        with tempfile.TemporaryDirectory() as root:
            stage = Path(root)
            self.assertEqual(install_runtime._stage_archive(path, stage, SHA, self.digest, outer), IMAGE_ID)
            self.assertEqual((stage / 'image.tar.gz').read_bytes(), self.image.read_bytes())
        self.assertEqual(sha256(path.read_bytes()).hexdigest(), outer)

    def invalid(self):
        self.reject(install_runtime.verify_archive, self.archive, SHA, self.digest)

    def test_config_before_or_after_manifest_and_optional_lf(self):
        for members in (((BLOB, CONFIG), MANIFEST), (MANIFEST, (BLOB, CONFIG))):
            self.pack(*members)
            for ending in ('', '\n'):
                self.identity.write_bytes((IMAGE_ID + ending).encode())
                self.assertEqual(install_runtime.verify_archive(self.archive, SHA, self.digest), IMAGE_ID)

    def test_digest_is_independent_and_canonical(self):
        (self.archive / 'image.tar.gz.sha256').write_text(self.digest, encoding='ascii')
        for digest in ('', '0' * 64, self.digest.upper(), self.digest[:-1], self.digest + '\n',
                       'sha256:' + self.digest, 'g' * 64):
            with self.subTest(digest=digest):
                self.reject(install_runtime.verify_archive, self.archive, SHA, digest)

    def test_commit_must_be_canonical_even_if_tag_agrees(self):
        for sha in ('', SHA.upper(), SHA[:-1], SHA + '0', SHA + '\n', 'g' * 40):
            with self.subTest(sha=sha):
                entry = dict(ENTRY, RepoTags=['jewel:verified-' + sha])
                self.pack((BLOB, CONFIG), ('manifest.json', json.dumps([entry]).encode()))
                self.reject(install_runtime.verify_archive, self.archive, sha, self.digest)

    def test_image_id_is_exact_bytes(self):
        for value in ('', HEX, 'sha256:' + HEX.upper(), IMAGE_ID[:-1], IMAGE_ID + '0',
                      ' ' + IMAGE_ID, IMAGE_ID + ' ', IMAGE_ID + '\r\n', IMAGE_ID + '\n\n',
                      IMAGE_ID + '\n' + SECRET, 'sha256:' + '0' * 64):
            with self.subTest(value=value):
                self.identity.write_bytes(value.encode())
                self.invalid()

    def test_exactly_one_image_tag_and_config_path(self):
        for manifest in ([], [ENTRY, ENTRY], [dict(ENTRY, RepoTags=[])],
                         [dict(ENTRY, RepoTags=[IMAGE, SECRET])], [dict(ENTRY, RepoTags=IMAGE)],
                         [dict(ENTRY, RepoTags=['jewel:verified-' + '0' * 40])],
                         [dict(ENTRY, Config=HEX + '.json')], [dict(ENTRY, Config='./' + BLOB)]):
            with self.subTest(manifest=manifest):
                self.pack((BLOB, CONFIG), ('manifest.json', json.dumps(manifest).encode()))
                self.invalid()

    def test_duplicate_json_keys_even_when_last_value_matches(self):
        for key in ('RepoTags', 'Config'):
            with self.subTest(key=key):
                duplicate = ('[' + json.dumps({key: SECRET})[:-1] + ',' + json.dumps(ENTRY)[1:] + ']').encode()
                self.pack((BLOB, CONFIG), ('manifest.json', duplicate))
                self.invalid()

    def test_missing_duplicate_linked_or_modified_members(self):
        blob = (BLOB, CONFIG)
        for members in ((blob,), (MANIFEST,), (MANIFEST, MANIFEST, blob), (blob, MANIFEST, blob),
                        (MANIFEST, blob, ('other', b'a'), ('other', b'b')),
                        (MANIFEST, blob, ('../outside', b'x')), (MANIFEST, blob, ('/absolute', b'x')),
                        (MANIFEST, (BLOB, CONFIG.rstrip())), (MANIFEST, blob, ('alias', BLOB)),
                        (MANIFEST, ('other', CONFIG), (BLOB, 'other')),
                        (blob, ('other', MANIFEST[1]), ('manifest.json', 'other'))):
            with self.subTest(members=members):
                self.pack(*members)
                self.invalid()

    def test_archive_files_must_exist(self):
        for path in (self.identity, self.image):
            with self.subTest(path=path.name):
                original = path.rename(self.base / path.name)
                self.invalid()
                original.rename(path)

    def test_archive_directory_and_files_cannot_be_symlinks(self):
        for path in (self.identity, self.image, self.archive):
            original = path.rename(self.base / 'original')
            self.symlink(path, original)
            self.invalid()
            path.unlink()
            original.rename(path)

    def test_invalid_project_and_port(self):
        # Argument validation precedes the Linux-only installation step.
        root = self.base / 'install'
        root.mkdir(mode=0o700)
        for project, port in (('', PORT), ('-p', PORT), ('../other', PORT), ('x\n' + SECRET, PORT),
                              ('other', PORT), ('jewel-install-' + 'a' * 15, PORT),
                              (PROJECT, 0), (PROJECT, 1023), (PROJECT, 65536), (PROJECT, 3000.0)):
            with self.subTest(project=project, port=port), patch('install_compose.install') as install:
                self.reject(install_runtime.prepare, root, project, port, self.archive, SHA, self.digest, Mock())
                install.assert_not_called()


@unittest.skipUnless(sys.platform == 'linux', 'Requires Linux directory permissions and flock')
class Prepare(Fixture):
    def setUp(self):
        super().setUp()
        self.root = self.base / 'install'
        self.root.mkdir(mode=0o700)
        self.report = Mock()
        compose = patch('install_compose.install', autospec=True)
        self.install = compose.start()
        self.addCleanup(compose.stop)
        loader = patch.object(install_runtime, 'load_image', return_value=100)
        self.load = loader.start()
        self.addCleanup(loader.stop)

    def prepare(self):
        return install_runtime.prepare(self.root, PROJECT, PORT, self.archive, SHA, self.digest, self.report)

    def refused(self, error=ValueError):
        self.reject(self.prepare, error=error)
        self.install.assert_not_called()
        self.load.assert_not_called()
        self.report.assert_not_called()

    def test_verified_inputs_and_exclusive_lock_through_install(self):
        def check(root, project, port, image, image_id, load, report):
            self.assertEqual((root, project, port, image, image_id), (self.root, PROJECT, PORT, IMAGE, IMAGE_ID))
            with self.assertRaises(BlockingIOError):
                fcntl.flock(probe, fcntl.LOCK_SH | fcntl.LOCK_NB)
            self.image.write_bytes(b'replaced after verification')
            self.identity.unlink()
            with self.assertRaises(RuntimeError):
                report(101, 102)
            load()
            stage, tag, ident = self.load.call_args.args
            self.assertNotEqual(stage, self.archive)
            self.assertEqual((tag, ident), (IMAGE, IMAGE_ID))
            self.assertEqual(install_runtime.verify_archive(stage, SHA, self.digest), IMAGE_ID)
            with self.assertRaises(RuntimeError):
                load()
            for key, end in ((99, 102), (101, 100)):
                with self.assertRaises(RuntimeError):
                    report(key, end)
            report(101, 102)
            with self.assertRaises(RuntimeError):
                report(101, 102)

        self.install.side_effect = check
        probe = os.open(self.root, os.O_RDONLY | os.O_DIRECTORY)
        try:
            self.assertIsNone(self.prepare())
            self.install.assert_called_once()
            self.load.assert_called_once()
            self.assertFalse(self.load.call_args.args[0].exists())
            self.report.assert_called_once_with(100, 101, 102)
            fcntl.flock(probe, fcntl.LOCK_EX | fcntl.LOCK_NB)
        finally:
            os.close(probe)

    def test_bad_digest_or_config_never_reaches_compose(self):
        self.digest = '0' * 64
        self.refused()
        self.pack(MANIFEST, (BLOB, SECRET.encode()))
        self.refused()
        self.assertEqual(list(self.root.iterdir()), [])

    def test_zip_verified_before_docker_and_temporary_files_removed(self):
        path, outer = self.download()
        stages = []
        original = install_runtime._stage_archive

        def observe(source, stage, *args):
            stages.append(stage)
            return original(source, stage, *args)

        def run(inner, digest):
            with patch.object(install_runtime, '_stage_archive', observe):
                install_runtime.prepare(self.root, PROJECT, PORT, path, SHA, inner, self.report, zip_digest=digest)

        def install(root, project, port, image, image_id, load, report):
            load()
            self.assertEqual(self.load.call_args.args, (stages[-1], IMAGE, IMAGE_ID))
            self.assertEqual(install_runtime.verify_archive(stages[-1], SHA, self.digest), IMAGE_ID)
            report(101, 102)

        self.reject(run, self.digest, '0' * 64)
        self.reject(run, '0' * 64, outer)
        self.install.assert_not_called()
        self.load.assert_not_called()
        self.install.side_effect = RuntimeError('offline')
        self.reject(run, self.digest, outer, error=RuntimeError)
        self.install.side_effect = install
        run(self.digest, outer)
        self.report.assert_called_once_with(100, 101, 102)
        self.assertEqual(len(stages), 4)
        self.assertFalse(any(p.exists() for p in stages))
        self.assertEqual(sha256(path.read_bytes()).hexdigest(), outer)
        self.assertEqual(list(self.root.iterdir()), [])

    def test_locked_directory_cannot_start_another_install(self):
        holder = os.open(self.root, os.O_RDONLY | os.O_DIRECTORY)
        try:
            fcntl.flock(holder, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self.refused(RuntimeError)
        finally:
            os.close(holder)

    def test_concurrent_install_in_different_directory_cannot_take_project(self):
        other = self.base / 'second'
        other.mkdir(mode=0o700)

        def concurrent(root, project, port, image, image_id, load, report):
            self.reject(install_runtime.prepare, other, project, port + 1, self.archive, SHA, self.digest, Mock(),
                        error=RuntimeError)
            self.assertEqual(list(other.iterdir()), [])
            load()
            report(101, 102)

        self.install.side_effect = concurrent
        self.prepare()
        self.install.assert_called_once()
        self.load.assert_called_once()

    def test_requires_existing_private_directory(self):
        self.root.chmod(0o750)
        self.refused()
        self.root.rmdir()
        self.refused()
        self.assertFalse(self.root.exists())
        other = self.base / 'private'
        other.mkdir(mode=0o700)
        self.symlink(self.root, other)
        self.refused()

    def test_nonempty_including_dangling_env_link(self):
        for name in ('.env', 'docker-compose.yml', 'unrelated'):
            with self.subTest(name=name):
                existing = self.root / name
                existing.write_bytes(SECRET.encode())
                self.refused()
                self.assertEqual(existing.read_bytes(), SECRET.encode())
                existing.unlink()
        link = self.root / '.env'
        target = self.base / 'missing'
        self.symlink(link, target)
        self.refused()
        self.assertEqual(link.readlink(), target)
        self.assertFalse(target.exists())

    def test_failed_install_keeps_private_config_and_blocks_retry(self):
        env = self.root / '.env'
        contents = 'JEWEL_MASTER_KEY=' + SECRET

        def fail(*args, **kwargs):
            env.write_text(contents, encoding='ascii')
            raise subprocess.CalledProcessError(1, ['compose', SECRET], stderr=SECRET)

        self.install.side_effect = fail
        self.reject(self.prepare, error=RuntimeError)
        self.install.assert_called_once()
        self.install.reset_mock()
        self.refused()
        self.assertEqual(env.read_text(encoding='ascii'), contents)


if __name__ == '__main__':
    unittest.main()
