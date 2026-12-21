# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline checks for the fourth guest, including a Linux loopback release and restore."""
from contextlib import redirect_stdout
from hashlib import sha256
from io import BytesIO, StringIO
import json
import os
from pathlib import Path
import runpy
import socket
import stat
import subprocess
import sys
import tarfile
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

import demo_worker_vms as vms


SCRIPTS = Path(__file__).resolve().parent
REVISION = 'a' * 40
MERGED = 'b' * 40
BOOT = '12345678-1234-1234-1234-123456789abc'
LISTENER = b'LISTEN 0 5 127.0.0.1:8080 0.0.0.0:* users:(("python3",pid=123,fd=3))\n'
SOURCE = (SCRIPTS / 'demo-service/health.py').read_bytes()
FAILED = SOURCE.replace(b'send_response(200)', b'send_response(503)')
DOCUMENT = b'GET /healthz returns JSON.\n'


@unittest.skipUnless(sys.platform == 'linux', 'requires Linux pidfds, /proc and ss')
class Loopback(unittest.TestCase):
    def test_publish_failure_and_restore(self):
        # The release command detaches each service into a new session. Keep the
        # subreaper outside the timed command, even if it dies before writing a PID.
        with TemporaryDirectory() as directory:
            # Use the guest's interpreter path without inheriting runner library paths.
            command = ['/usr/bin/python3', '-IBS', SCRIPTS / 'demo_worker_supervisor.py',
                       'timeout', '-k', '3s', '60s', '/usr/bin/python3', '-BS', Path(__file__).resolve(), '--loopback']
            env = dict(PATH='/usr/bin:/bin', HOME=directory, TMPDIR=directory)
            with subprocess.Popen(command, cwd=directory, env=env) as supervisor:
                try:
                    status = supervisor.wait()
                except BaseException:
                    # Let the supervisor drain its own tree even on Ctrl-C.
                    supervisor.terminate()
                    supervisor.wait()
                    raise
                self.assertEqual(status, 0)


def loopback(home):
    from demo_worker_release import CONFIG

    state = home / '.jewel'
    artifacts = state / 'artifacts'
    artifacts.mkdir(parents=True)
    env = dict(PATH='/usr/bin:/bin', HOME=str(home), TMPDIR=str(home))
    with socket.socket() as sock:
        sock.bind(('127.0.0.1', 0))
        port = str(sock.getsockname()[1])
    address = b'("127.0.0.1", 8080)'
    assert SOURCE.count(address) == SOURCE.count(b'8080') == 1 and port != '8080'
    source = SOURCE.replace(address, address.replace(b'8080', port.encode()))
    failed = source.replace(b'send_response(200)', b'send_response(503)')

    # Build real commit archives without an index, a checkout or any user Git configuration.
    repo = home / 'fixture.git'
    repo.mkdir()
    git_env = dict(env, GIT_CONFIG_NOSYSTEM='1', GIT_CONFIG_GLOBAL=os.devnull)

    def git(*args, data=b''):
        return subprocess.check_output(['git', '-c', 'user.name=Fixture', '-c', 'user.email=test@example.invalid', *args],
                                       input=data, cwd=repo, timeout=5, env=git_env)

    def blob(content):
        return git('hash-object', '-w', '--stdin', data=content).strip()

    git('init', '--bare', '--template=', '--object-format=sha1', '-q')
    config = blob(CONFIG.replace('port: 8080', 'port: ' + port).encode())
    settings = git('mktree', data=b'100644 blob ' + config + b'\tjewel.yml\n').strip()
    doc = blob(DOCUMENT)

    def archive(content, *parents):
        tree = git('mktree', data=b'040000 tree ' + settings + b'\t.jewel\n100644 blob ' + doc +
                   b'\thealth.md\n100644 blob ' + blob(content) + b'\thealth.py\n').strip()
        revision = git('commit-tree', tree, *parents, '-m', 'fixture').decode().strip()
        raw = git('archive', '--format=tar', revision)
        digest = sha256(raw).hexdigest()
        (artifacts / digest).write_bytes(raw)
        return dict(env, JEWEL_REVISION=revision, JEWEL_ARCHIVE_SHA256=digest)

    release = SCRIPTS / 'demo-release.py'
    stop = runpy.run_path(str(release))['stop']
    assert vms._DEPLOY.count("Path('/home/jewel/.jewel')") == vms._DEPLOY.count('response.status == 200') == 1
    assert vms._DEPLOY.count('8080') == 3
    probe = vms._DEPLOY.replace("Path('/home/jewel/.jewel')", "Path.home() / '.jewel'").replace('8080', port)
    boot = Path('/proc/sys/kernel/random/boot_id').read_bytes()
    pids = set()

    def check(action, transfer, revision, content, status, merged=None):
        subprocess.run([sys.executable, '-I', release, action], cwd=home, env=transfer, check=True, timeout=10)
        # Use the guest's ss, /proc, archive and HTTP assertions for all three
        # processes. Only the deliberately broken publication should return 503.
        script = probe.replace('response.status == 200', f'response.status == {status}')
        script %= (revision, sha256(content).hexdigest(), merged)
        result = subprocess.check_output([sys.executable, '-IS', '-'], input=script.encode(),
                                         cwd=home, env=env, timeout=10)
        assert result == boot
        pid = (state / 'health.pid').read_text()
        assert pid not in pids
        pids.add(pid)

    try:
        first = archive(source)
        previous = first['JEWEL_REVISION']
        check('publish', first, previous, source, 200)
        second = archive(failed, '-p', previous)
        merged = second['JEWEL_REVISION']
        check('publish', second, merged, failed, 503)
        check('restore', dict(second, JEWEL_ROLLBACK_REVISION=previous), previous, source, 200, merged)
        assert {p.name for p in artifacts.iterdir()} == {first['JEWEL_ARCHIVE_SHA256'], second['JEWEL_ARCHIVE_SHA256']}
    finally:
        # The production stop checks the exact interpreter and private release
        # path before signalling through a pidfd. The supervisor reaps all exits.
        stop(state / 'health.pid', state / 'releases')


class Guests(unittest.TestCase):
    def test_deploy_only_seed(self):
        release = (SCRIPTS / 'demo-release.py').read_bytes()
        for name in ('ordinary1', 'ordinary2', 'trusted', 'deploy'):
            with self.subTest(name=name), TemporaryDirectory() as directory:
                folder = Path(directory) / name
                folder.mkdir()
                for key in ('host', 'host.pub', 'admin.pub', 'bootstrap.pub', 'bootstrap'):
                    (folder / key).write_text('fixture-' + key)
                pin = 'SHA256:' + 'a' * 43
                with patch.object(vms, '_run', return_value='256 ' + pin):
                    self.assertEqual(vms._seed(folder, 'image'), pin)
                config = json.loads((folder / 'user-data').read_text().split('\n', 1)[1])
                files = [f for f in config['write_files'] if f['path'] == '/usr/local/bin/demo-release']
                with patch.object(vms, '_ssh', side_effect=['complete', '256 ' + pin, BOOT]) as ssh:
                    vms._ready(folder, 'host', 22, pin, 0)
                probe = ssh.call_args.kwargs['data']
                self.assertEqual(' bubblewrap ' in config['runcmd'][0], name != 'trusted')
                self.assertEqual('test ! -e /usr/bin/bwrap' in probe, name == 'trusted')
                self.assertEqual('restrict fixture-bootstrap.pub' in config['ssh_authorized_keys'], name == 'trusted')
                self.assertEqual(vms._BWRAP in probe, name != 'trusted')
                if name == 'deploy':
                    file, = files
                    self.assertEqual((file['owner'], file['permissions']), ('root:root', '0644'))
                    self.assertEqual(file['content'].encode(), release)
                    self.assertIn(sha256(release).hexdigest(), probe)
                    self.assertIn('test ! -w /usr/local/bin/demo-release', probe)
                else:
                    self.assertFalse(files)
                    self.assertNotIn('demo-release', probe)

    def test_order_identity_and_teardown(self):
        for duplicate in (None, 'pin', 'boot_id', 'key'):
            with self.subTest(duplicate=duplicate), TemporaryDirectory() as directory:
                root = Mock(spec=Path)
                root.lstat.return_value = os.stat_result((stat.S_IFDIR | 0o700, 0, 0, 0, 123, 0, 0, 0, 0, 0))
                root.iterdir.return_value = iter(())
                root.resolve.return_value = Path(directory)
                machines = [Mock() for _ in range(4)]
                for machine in machines:
                    machine.poll.return_value = None

                def ready(folder, host, port, pin, deadline, duplicate=duplicate):
                    fields = dict(pin=pin, boot_id=folder.name, key=folder.name)
                    if folder.name == 'deploy' and duplicate:
                        fields[duplicate] = 'ordinary1'
                    return vms.Worker(host, port, _folder=folder, **fields)

                with patch.object(vms, 'os') as system, patch.object(vms, 'signal'), \
                        patch.object(vms, 'Path', side_effect=lambda p: Mock() if p == '/dev/kvm' else Path(p)), \
                        patch.object(vms, '_seed', side_effect=lambda folder, image: folder.name), \
                        patch.object(vms, '_boot', side_effect=machines), patch.object(vms, '_port', return_value=22), \
                        patch.object(vms, '_wait_ssh'), patch.object(vms, '_ready', side_effect=ready):
                    system.geteuid.return_value = 123
                    with self.assertRaisesRegex(RuntimeError, 'Duplicate worker identity' if duplicate else 'stop'), \
                            vms.workers(SCRIPTS / 'demo-release.py', root) as guests:
                        self.assertEqual([w.host for w in guests], [f'127.0.0.{i}' for i in range(2, 6)])
                        self.assertEqual([w._folder.name for w in guests], ['ordinary1', 'ordinary2', 'trusted', 'deploy'])
                        raise RuntimeError('stop')
                for machine in machines:
                    machine.terminate.assert_called_once()
                self.assertFalse(list(Path(directory).iterdir()))


class Readback(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        root = Path(temp.name)
        self.state = root / '.jewel'
        self.state.mkdir()
        self.proc = root / 'proc' / '123'
        self.proc.mkdir(parents=True)
        self.boot = root / 'boot_id'
        self.boot.write_text(BOOT + '\n')
        self.paths = {'/proc': self.proc.parent, '/home/jewel/.jewel': self.state,
                      '/proc/sys/kernel/random/boot_id': self.boot}
        self.guest = vms.Worker('127.0.0.5', 2225, 'pin', 'private-fixture', BOOT, root)
        self.listeners = b''
        self.status, self.body, self.mime = 200, b'{"status":"ok"}', 'application/json'

    def ssh(self, folder, program, *args, data, timeout):
        self.assertEqual((folder, program, timeout), (self.guest._folder, 'ssh', 20))
        self.assertIn('-oStrictHostKeyChecking=yes', args)
        self.assertIn('-oUserKnownHostsFile=known_hosts', args)
        self.assertEqual(args[-2:], ('root@127.0.0.5', '/usr/sbin/runuser -u jewel -- /usr/bin/python3 -I -S -'))
        self.assertNotIn('private-fixture', data)
        with patch('pathlib.Path', side_effect=self.paths.__getitem__), redirect_stdout(StringIO()) as output, \
                patch('subprocess.check_output', return_value=self.listeners) as ss, \
                patch('http.client.HTTPConnection') as http:
            response = http.return_value.getresponse.return_value.__enter__.return_value
            response.status = self.status
            response.headers.get_content_type.return_value = self.mime
            response.read.return_value = self.body
            try:
                exec(compile(data, '<guest>', 'exec', optimize=0), {})
            except (AssertionError, ValueError, OSError, tarfile.TarError):
                self.assertFalse(output.getvalue())
                raise RuntimeError('guest check failed') from None
            if 'jewel-job-v1:' in data:
                ss.assert_not_called()
                http.assert_not_called()
                self.assertEqual(output.getvalue(), self.boot.read_text())
                return output.getvalue().strip()
            ss.assert_called_once_with(['/usr/bin/ss', '-Hltnp', 'sport = :8080'], timeout=5)
            if self.listeners:
                http.assert_called_once_with('127.0.0.1', 8080, timeout=3)
                http.return_value.request.assert_called_once_with('GET', '/healthz')
            else:
                http.assert_not_called()
            self.assertEqual(output.getvalue(), self.boot.read_text())
            return output.getvalue().strip()

    def test_artifact_placement_and_content(self):
        block, tail = bytes(range(256)) * 4096, b'\x00\xffEND'
        h = sha256()
        for _ in range(32):
            h.update(block)
        h.update(tail)
        digest = h.hexdigest()
        file = self.state / 'artifacts' / ('job-' + digest)
        marker = file.with_suffix('.lock')
        with patch.object(vms, '_run', side_effect=self.ssh):
            def check(present):
                self.guest.check_artifact(digest, present)

            check(False)
            self.assertRaises(RuntimeError, check, True)
            self.assertRaises(ValueError, self.guest.check_artifact, digest + '\n', False)
            self.assertRaises(ValueError, self.guest.check_artifact, digest, 1)
            file.parent.mkdir()
            part = file.with_suffix('.part')
            part.touch()
            self.assertRaises(RuntimeError, check, False)
            part.unlink()
            marker.write_bytes(b'jewel-job-v1:' + b'0' * 32)
            self.assertRaises(RuntimeError, check, False)
            with file.open('wb') as stream:
                for _ in range(32):
                    stream.write(block)
                stream.write(tail)
            self.assertRaises(RuntimeError, check, True)
            marker.write_bytes(b'jewel-job-v1:0123456789ab7cde8000000000000001')
            check(True)
            self.assertRaises(RuntimeError, check, False)
            part.touch()
            self.assertRaises(RuntimeError, check, True)
            part.unlink()
            with file.open('r+b') as stream:
                stream.seek(123456)
                stream.write(b'!')
            self.assertRaises(RuntimeError, check, True)

    def archive(self, revision=REVISION, source=SOURCE, doc=DOCUMENT, duplicate=False, config=b'config'):
        blob = BytesIO()
        with tarfile.open(fileobj=blob, mode='w', pax_headers={'comment': revision}) as tar:
            directory = tarfile.TarInfo('.jewel/')
            directory.type = tarfile.DIRTYPE
            tar.addfile(directory)
            files = [('.jewel/jewel.yml', config), ('health.py', source), ('health.md', doc)]
            for name, content in files + [('health.md', doc)] * duplicate:
                entry = tarfile.TarInfo(name)
                entry.size = len(content)
                tar.addfile(entry, BytesIO(content))
        digest = sha256(blob.getvalue()).hexdigest()
        archive = self.state / 'artifacts' / digest
        archive.parent.mkdir(exist_ok=True)
        archive.write_bytes(blob.getvalue())
        return archive

    def publish(self, **options):
        self.listeners = LISTENER
        (self.state / 'current').write_bytes(REVISION.encode())
        (self.state / 'health.pid').write_bytes(b'123')
        service = self.state / 'releases' / (REVISION + '.py')
        service.parent.mkdir(exist_ok=True)
        service.write_bytes(SOURCE)
        (self.proc / 'cmdline').write_bytes(os.fsencode(sys.executable) + b'\0-I\0' + os.fsencode(service) + b'\0')
        archive = self.archive(**options)
        (self.proc / 'environ').write_bytes(
            f'PRIVATE=fixture\0JEWEL_REVISION={REVISION}\0JEWEL_ARCHIVE_SHA256={archive.name}\0'.encode())
        return archive

    def restore(self, revision=MERGED, source=FAILED, **options):
        previous = self.publish()
        attempted = self.archive(revision, source, **options)
        (self.state / 'releases' / (MERGED + '.py')).write_bytes(FAILED)
        (self.proc / 'environ').write_bytes(
            f'PRIVATE=fixture\0JEWEL_REVISION={MERGED}\0JEWEL_ROLLBACK_REVISION={REVISION}\0'
            f'JEWEL_ARCHIVE_SHA256={attempted.name}\0'.encode())
        return previous, attempted

    def test_revision_rejected_before_ssh(self):
        with patch.object(vms, '_run') as run:
            for value in (None, True, '', 'A' * 40, REVISION + '\n', '../private'):
                with self.assertRaises(ValueError):
                    self.guest.check_deployed(value)
                with self.assertRaises(ValueError):
                    self.guest.check_rolled_back(value, MERGED)
                with self.assertRaises(ValueError):
                    self.guest.check_rolled_back(REVISION, value)
            with self.assertRaises(ValueError):
                self.guest.check_rolled_back(REVISION, REVISION)
            run.assert_not_called()

    def test_restore_and_untouched_process(self):
        with patch.object(vms, '_run', side_effect=self.ssh):
            self.publish()
            self.guest.check_deployed(REVISION)
            env = self.proc / 'environ'
            original = env.read_bytes()
            previous, attempted = self.restore()
            previous.with_suffix('.lock').touch()
            attempted.with_suffix('.lock').touch()
            self.guest.check_rolled_back(REVISION, MERGED)
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_deployed(REVISION)
            self.boot.write_text('changed\n')
            with self.assertRaisesRegex(RuntimeError, 'boot ID'):
                self.guest.check_rolled_back(REVISION, MERGED)
            self.boot.write_text(BOOT + '\n')
            # Both files and archives exist, but the original process never switched.
            env.write_bytes(original)
            self.guest.check_deployed(REVISION)
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_rolled_back(REVISION, MERGED)

    def test_restore_environment(self):
        previous, attempted = self.restore()
        env = self.proc / 'environ'
        original = env.read_bytes()
        for name, value, wrong in [('JEWEL_REVISION', MERGED, REVISION),
                                   ('JEWEL_ROLLBACK_REVISION', REVISION, MERGED),
                                   ('JEWEL_ARCHIVE_SHA256', attempted.name, previous.name)]:
            field = f'{name}={value}\0'.encode()
            for replacement in (b'', f'{name}={wrong}\0'.encode(), field * 2):
                env.write_bytes(original.replace(field, replacement))
                with self.subTest(name=name, size=len(replacement)), patch.object(vms, '_run', side_effect=self.ssh), \
                        self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                    self.guest.check_rolled_back(REVISION, MERGED)

    def test_restore_requires_both_archives(self):
        with patch.object(vms, '_run', side_effect=self.ssh):
            for index in (0, 1):
                archive = self.restore()[index]
                archive.unlink()
                with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                    self.guest.check_rolled_back(REVISION, MERGED)
                archive.write_bytes(b'corrupt')
                with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                    self.guest.check_rolled_back(REVISION, MERGED)

    def test_restore_transfer_must_match_failed_release(self):
        for fault in (dict(revision=REVISION), dict(source=SOURCE), dict(doc=b'changed'),
                      dict(duplicate=True), dict(config=b'changed')):
            _, attempted = self.restore(**fault)
            with self.subTest(field=next(iter(fault))), patch.object(vms, '_run', side_effect=self.ssh), \
                    self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_rolled_back(REVISION, MERGED)
            attempted.unlink()

    def test_restore_files_and_running_service(self):
        service = self.state / 'releases' / (REVISION + '.py')
        failed = self.state / 'releases' / (MERGED + '.py')
        for path, content in ((self.state / 'current', MERGED.encode()), (self.state / 'health.pid', b'456'),
                              (self.proc / 'cmdline', os.fsencode(sys.executable) + b'\0-I\0' + os.fsencode(failed) + b'\0'),
                              (service, FAILED), (failed, SOURCE), (failed, None)):
            self.restore()
            if content is None:
                path.unlink()
            else:
                path.write_bytes(content)
            with self.subTest(path=path.name), patch.object(vms, '_run', side_effect=self.ssh), \
                    self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_rolled_back(REVISION, MERGED)
        # Even when the archive and failed file agree, no other edit is allowed.
        self.restore(source=FAILED + b'#')
        failed.write_bytes(FAILED + b'#')
        with patch.object(vms, '_run', side_effect=self.ssh), self.assertRaisesRegex(RuntimeError, 'guest check failed'):
            self.guest.check_rolled_back(REVISION, MERGED)

    def test_restore_local_health(self):
        self.restore()
        cases = [(LISTENER.replace(b'127.0.0.1', b'0.0.0.0'), 200, self.body),
                 (LISTENER.replace(b'123', b'456'), 200, self.body), (LISTENER * 2, 200, self.body),
                 (LISTENER.replace(b'fd=3)', b'fd=3),("python3",pid=456,fd=3)'), 200, self.body),
                 (LISTENER, 503, self.body), (LISTENER, 200, b'{}')]
        with patch.object(vms, '_run', side_effect=self.ssh):
            for self.listeners, self.status, self.body in cases:
                with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                    self.guest.check_rolled_back(REVISION, MERGED)
            self.body, self.mime = b'{"status":"ok"}', 'text/plain'
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_rolled_back(REVISION, MERGED)

    def test_unpublished_and_boot(self):
        with patch.object(vms, '_run', side_effect=self.ssh):
            self.guest.check_unpublished()
            self.boot.write_text('changed\n')
            with self.assertRaisesRegex(RuntimeError, 'boot ID'):
                self.guest.check_unpublished()
            self.boot.write_text(BOOT + '\n')
            self.listeners = LISTENER
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_unpublished()
            self.listeners = b''
            (self.state / 'current').touch()
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_unpublished()
            self.publish()
            self.guest.check_deployed(REVISION)
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_deployed('b' * 40)
            self.boot.write_text('changed\n')
            with self.assertRaisesRegex(RuntimeError, 'boot ID'):
                self.guest.check_deployed(REVISION)

    def test_archive_bound_to_process(self):
        with patch.object(vms, '_run', side_effect=self.ssh):
            self.publish()  # Leave a valid decoy when the selected archive is wrong.
            for fault in (dict(revision='b' * 40), dict(source=SOURCE + b'#'), dict(doc=DOCUMENT.rstrip()),
                          dict(duplicate=True)):
                self.publish(**fault)
                with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                    self.guest.check_deployed(REVISION)
            self.publish().write_bytes(b'corrupt')
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_deployed(REVISION)

    def test_running_release_and_http(self):
        with patch.object(vms, '_run', side_effect=self.ssh):
            for file in (self.state / 'current', self.state / 'releases' / (REVISION + '.py'),
                         self.proc / 'cmdline', self.proc / 'environ'):
                self.publish()
                file.write_bytes(b'wrong')
                with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                    self.guest.check_deployed(REVISION)
            self.publish()
            self.listeners = LISTENER.replace(b'123', b'456')
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_deployed(REVISION)
            self.listeners = LISTENER
            self.mime = 'text/plain'
            with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                self.guest.check_deployed(REVISION)
            self.mime = 'application/json'
            for self.status, self.body in ((503, b'{"status":"ok"}'), (200, b'{"status":"bad"}'),
                                           (200, b'{"status":"bad","status":"ok"}'), (200, b'bad')):
                with self.assertRaisesRegex(RuntimeError, 'guest check failed'):
                    self.guest.check_deployed(REVISION)


if __name__ == '__main__':
    if sys.platform == 'linux' and sys.argv[1:] == ['--loopback']:
        with TemporaryDirectory() as directory:
            loopback(Path(directory).resolve())
    else:
        unittest.main()
