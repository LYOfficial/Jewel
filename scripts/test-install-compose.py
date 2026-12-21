# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline acceptance tests for a fresh installation from a verified archive."""
import base64
from contextlib import nullcontext, redirect_stderr, redirect_stdout
import errno
import io
import json
import os
from pathlib import Path
import socket
import stat
import subprocess
import sys
import tempfile
import traceback
import unittest
from unittest.mock import MagicMock, patch


STOCK = Path(__file__).resolve().parents[1] / 'docker-compose.yml'
PROJECT = 'jewel-install-0123456789abcdef'
IMAGE = 'jewel:verified-' + 'abcdef0123' * 4
IMAGE_ID = 'sha256:' + '1' * 64
CONTAINER = '2' * 64
KEY = base64.b64encode(bytes(range(32))).decode()
PASSWORD = 'private-bootstrap-password-canary'
LOCAL = 'unix:///var/run/docker.sock'
INVENTORY = ('containers', 'container-name', 'volumes', 'networks', 'volume-name', 'network-name', 'image')
BLOCKED = []


def setUpModule():
    # Install the backstop before importing the installer. Even an unmocked
    # subprocess API, socket or DNS lookup must fail without reaching the host.
    global install_compose, offline
    offline = True

    def guard(event, args):
        if offline and event.startswith(('subprocess.', 'socket.', 'os.system', 'os.exec', 'os.spawn', 'os.posix_spawn')):
            BLOCKED.append(event)
            raise AssertionError('Unexpected external operation: ' + event)

    sys.addaudithook(guard)
    unittest.addModuleCleanup(stop_guard)
    import install_compose


def stop_guard():
    global offline
    offline = False


class Install(unittest.TestCase):
    def fixture(self, fault='', project=PROJECT, port=43017):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.root = Path(work.name)
        self.config = self.root / '.env'
        self.compose = self.root / STOCK.name
        self.project = project
        self.port = port
        self.bind = f'127.0.0.1:{port}'
        self.fault = fault
        self.events = []
        self.endpoint = LOCAL
        self.environment = {}
        self.violations = []

    def bind_port(self, address):
        self.assertEqual(address, ('127.0.0.1', self.port))
        self.events.append('bind')
        if self.fault == 'bind':
            raise OSError(errno.EADDRINUSE, 'occupied')

    def load(self):
        self.events.append('load')
        self.assertEqual(list(self.root.iterdir()), [])
        if self.fault == 'load':
            raise RuntimeError(PASSWORD)
        if self.fault == 'replace':
            self.compose.write_text(PASSWORD)

    def report(self, first, second):
        self.assertIs(type(first), int)
        self.assertIs(type(second), int)
        self.assertLessEqual(first, second)
        self.assertIn('/readyz', self.events)
        self.events.append('report')
        if self.fault == 'report':
            raise RuntimeError(PASSWORD)

    def check_files(self):
        self.assertEqual(self.compose.read_bytes(), STOCK.read_bytes())
        if os.name == 'posix':
            self.assertEqual(stat.S_IMODE(self.config.stat().st_mode), 0o600)
        lines = self.config.read_text().splitlines()
        for name, value in [('COMPOSE_PROJECT_NAME', self.project), ('COMPOSE_FILE', STOCK.name),
                            ('JEWEL_MASTER_KEY', KEY), ('JEWEL_IMAGE', IMAGE),
                            ('JEWEL_HTTP_BIND', self.bind), ('JEWEL_PUBLIC_BASE_URL', 'http://' + self.bind)]:
            self.assertEqual([line for line in lines if line.startswith(name + '=')], [name + '=' + value])
        self.assertNotIn(PASSWORD, self.config.read_text())

    def inventory(self, args):
        label = 'label=com.docker.compose.project=' + self.project
        queries = {
            ('ps', '-aq', '--filter', label): ('containers', CONTAINER),
            ('ps', '-aq', '--filter', f'name=^/{self.project}[-_]jewel[-_][0-9]+$'): ('container-name', CONTAINER),
            ('image', 'ls', '--quiet', '--no-trunc', IMAGE): ('image', IMAGE_ID),
        }
        for resource, suffix in [('network', '_default'), ('volume', '_jewel-data')]:
            prefix = (resource, 'ls', '-q', '--filter')
            name = self.project + suffix
            queries[(*prefix, label)] = (resource + 's', 'old-resource')
            queries[(*prefix, f'name=^{name}$')] = (resource + '-name', name)
        self.assertIn(tuple(args), queries)
        kind, value = queries[tuple(args)]
        return kind, value if self.fault == kind else ''

    def docker(self, args, kwargs):
        if args == ['context', 'inspect', '--format', '{{.Endpoints.docker.Host}}']:
            return 'context', self.endpoint
        if args == ['compose', 'run', '--help']:
            return 'run-help', '--rm --no-deps' if self.fault == 'run-help' else '--rm --no-deps --pull string'
        if args == ['compose', 'up', '--help']:
            text = '--no-build --wait-timeout int --pull string'
            return 'up-help', text if self.fault == 'up-help' else text + ' --wait'
        if args[0] == 'compose':
            self.assertEqual(args[:5], ['compose', '-p', self.project, '-f', STOCK.name])
            if 'gen-master-key' in args:
                self.assertEqual(args[5:], ['run', '--rm', '-T', '--no-deps', '--pull', 'never', 'jewel', 'gen-master-key'])
                self.assertEqual(kwargs['env']['JEWEL_IMAGE'], IMAGE)
                self.assertEqual(kwargs['env']['JEWEL_HTTP_BIND'], self.bind)
                self.assertEqual(self.compose.read_bytes(), STOCK.read_bytes())
                if self.fault == 'race':
                    with self.config.open('x') as other:
                        other.write(PASSWORD)
                return 'key', {'short': 'YWJj', 'malformed': KEY + '\n' + PASSWORD}.get(self.fault, KEY)
            if 'up' in args:
                self.check_files()
                self.assertIn('--pull never', ' '.join(args))
                self.assertIn('--no-build', args)
                self.assertIn('jewel', args)
                return 'up', ''
            if args[5:] == ['ps', '-q', 'jewel']:
                return 'ps', CONTAINER + '\n' + CONTAINER if self.fault == 'multiple' else CONTAINER
            self.fail('Unexpected Compose command: ' + repr(args))
        if args == ['inspect', '--type', 'container', CONTAINER]:
            binding = {'HostIp': '127.0.0.1', 'HostPort': str(self.port)}
            ports = {'3000/tcp': [binding], '2222/tcp': None}
            state = dict(Running=True, Status='running', Health={'Status': 'healthy'})
            record = dict(Id=CONTAINER, Image=IMAGE_ID, State=state, NetworkSettings=dict(Ports=ports),
                          Config=dict(Env=['JEWEL_MASTER_KEY=' + KEY]))
            if self.fault == 'wrong-image':
                record['Image'] = 'sha256:' + '3' * 64
            if self.fault == 'public':
                binding['HostIp'] = '0.0.0.0'
            if self.fault == 'port':
                binding['HostPort'] = '3001'
            if self.fault == 'extra':
                ports['2222/tcp'] = [binding]
            if self.fault == 'unhealthy':
                state['Health']['Status'] = 'unhealthy'
            return 'inspect', json.dumps([record])
        return self.inventory(args)

    def run_docker(self, command, **kwargs):
        # install() sanitizes all exceptions, including assertions from a mock.
        # Remember unexpected calls so negative tests cannot pass on those errors.
        try:
            return self.invoke(command, kwargs)
        except AssertionError as error:
            self.violations.append(str(error))
            raise

    def invoke(self, command, kwargs):
        binary, *args = map(str, command)
        self.assertEqual(Path(binary).name, 'docker')
        self.assertFalse(kwargs.get('shell'))
        self.assertTrue(kwargs['capture_output'])
        self.assertEqual(kwargs['env']['DOCKER_HOST'], LOCAL)
        self.assertEqual(kwargs['cwd'], self.root)
        self.assertGreater(kwargs['timeout'], 0)
        self.assertNotIn(KEY, repr(command))
        self.assertNotIn(PASSWORD, repr(command))
        self.assertNotIn(PASSWORD, repr(kwargs.get('env', os.environ)))
        stage, out = self.docker(args, kwargs)
        self.events.append(stage)
        failed = self.fault == 'error-' + stage
        stdout = '' if failed or not out else out + '\n'
        stderr = f'bootstrap password: {PASSWORD}\n{KEY}\n' if failed else ''
        if not (kwargs.get('text') or kwargs.get('encoding') or kwargs.get('universal_newlines')):
            stdout, stderr = stdout.encode(), stderr.encode()
        result = subprocess.CompletedProcess(command, 1 if failed else 0, stdout, stderr)
        if kwargs.get('check'):
            result.check_returncode()
        return result

    def http(self, host, port, timeout):
        self.assertEqual((host, port), ('127.0.0.1', self.port))
        self.assertGreater(timeout, 0)
        self.assertIn('inspect', self.events)
        client = MagicMock()
        client.request.side_effect = self.request
        client.getresponse.side_effect = lambda: self.response
        return client

    def request(self, method, path):
        self.assertEqual(method, 'GET')
        self.assertIn(path, ('/readyz', '/'))
        self.events.append(path)
        if path == '/readyz':
            body = b'{"status":"starting"}' if self.fault == 'ready' else b'{"status":"ready"}'
        else:
            body = PASSWORD.encode() if self.fault == 'home' else b'<title>Jewel</title><link href="/manifest.webmanifest">'
        self.response = io.BytesIO(body)
        self.response.status = 302 if self.fault == 'redirect' else 200
        self.response.length = 0

    def exercise(self, reject=False, **overrides):
        inputs = dict(root=self.root, project=self.project, port=self.port, image=IMAGE, image_id=IMAGE_ID,
                      load=self.load, report=self.report)
        inputs.update(overrides)
        log = io.StringIO()
        sock = MagicMock()
        sock.__enter__.return_value = sock
        sock.bind.side_effect = self.bind_port
        env = dict(PATH='', HOME=str(self.root), COMPOSE_FILE=PASSWORD, JEWEL_MASTER_KEY=PASSWORD, **self.environment)
        # On Windows only emulate the platform gate and unavailable fchmod.
        chmod = nullcontext() if os.name == 'posix' else patch.object(os, 'fchmod', create=True)
        with patch.dict(os.environ, env, clear=True), patch.object(subprocess, 'run', self.run_docker), \
                patch.object(os, 'open', wraps=os.open) as opened, \
                patch.object(sys, 'platform', 'linux'), chmod, patch.object(socket, 'socket', return_value=sock), \
                patch.object(install_compose, 'HTTPConnection', self.http), \
                redirect_stdout(log), redirect_stderr(log):
            if reject:
                with self.assertRaises((RuntimeError, ValueError)) as error:
                    install_compose.install(**inputs)
                traceback.print_exception(error.exception, file=log)
            else:
                self.assertIsNone(install_compose.install(**inputs))
        self.assertEqual(BLOCKED, [])
        self.assertEqual(self.violations, [])
        if 'up' in self.events or self.fault == 'race':
            creation, = [call for call in opened.call_args_list if call.args[0] == self.config]
            flags, mode = creation.args[1:]
            self.assertEqual(mode, 0o600)
            self.assertEqual(flags & (os.O_CREAT | os.O_EXCL), os.O_CREAT | os.O_EXCL)
        self.assertNotIn(KEY, log.getvalue())
        self.assertNotIn(PASSWORD, log.getvalue())

    def test_success_and_repeat(self):
        for project, port in [('jewel', 1024), (PROJECT, 65535)]:
            with self.subTest(project=project, port=port):
                self.fixture(project=project, port=port)
                self.exercise()
                self.check_files()
                before = self.events[:self.events.index('load')]
                self.assertTrue(set((*INVENTORY, 'context', 'bind', 'run-help', 'up-help')) <= set(before), before)
                self.assertEqual(self.events[len(before):], ['load', 'key', 'up', 'ps', 'inspect', '/readyz', 'report', '/'])
                self.events.clear()
                self.exercise(reject=True)
                self.assertNotIn('load', self.events)
                self.check_files()

    def test_invalid_inputs(self):
        for field, value in [('project', 'other'), ('project', PROJECT.upper()), ('project', PROJECT[:-1]),
                             ('project', PROJECT + '0'), ('port', 1023), ('port', 65536),
                             ('image', 'jewel:latest'), ('image', IMAGE[:-1]), ('image', IMAGE + 'a'),
                             ('image_id', IMAGE_ID[:-1]), ('image_id', 'sha256:' + 'g' * 64)]:
            with self.subTest(field=field, value=value):
                self.fixture()
                self.exercise(reject=True, **{field: value})
                self.assertNotIn('load', self.events)
                self.assertEqual(list(self.root.iterdir()), [])

    def test_nonempty_directory(self):
        for filename in ('.env', 'docker-compose.yml', 'unrelated'):
            with self.subTest(filename=filename):
                self.fixture()
                existing = self.root / filename
                existing.write_text(PASSWORD)
                self.exercise(reject=True)
                self.assertNotIn('load', self.events)
                self.assertEqual(list(self.root.iterdir()), [existing])
                self.assertEqual(existing.read_text(), PASSWORD)

    def test_preflight_conflicts_and_failed_queries(self):
        checks = (*INVENTORY, 'run-help', 'up-help')
        faults = [*checks, 'bind', *('error-' + stage for stage in ('context', *checks))]
        for fault in faults:
            with self.subTest(fault=fault):
                self.fixture(fault)
                self.exercise(reject=True)
                self.assertIn(fault.removeprefix('error-'), self.events)
                self.assertNotIn('load', self.events)
                self.assertEqual(list(self.root.iterdir()), [])

    def test_only_default_local_engine(self):
        for name, value in [('DOCKER_HOST', 'unix:///tmp/alt.sock'), ('DOCKER_CONTEXT', 'remote')]:
            with self.subTest(name=name):
                self.fixture()
                self.environment[name] = value
                self.exercise(reject=True)
                self.assertEqual(self.events, [])
        for endpoint in ('tcp://127.0.0.1:2375', 'ssh://remote', 'unix:///tmp/other.sock', ''):
            with self.subTest(endpoint=endpoint):
                self.fixture()
                self.endpoint = endpoint
                self.exercise(reject=True)
                self.assertIn('context', self.events)
                self.assertNotIn('load', self.events)
                self.assertEqual(list(self.root.iterdir()), [])

    def test_load_key_and_exclusive_creation_failures(self):
        for fault in ('load', 'replace', 'error-key', 'short', 'malformed', 'race'):
            with self.subTest(fault=fault):
                self.fixture(fault)
                self.exercise(reject=True)
                self.assertEqual(self.events.count('load'), 1)
                self.assertNotIn('up', self.events)
                self.assertNotIn('report', self.events)
                if fault == 'replace':
                    self.assertEqual(self.compose.read_text(), PASSWORD)
                elif fault != 'load':
                    self.assertIn('key', self.events)
                    self.assertEqual(self.compose.read_bytes(), STOCK.read_bytes())
                if fault == 'race':
                    self.assertEqual(self.config.read_text(), PASSWORD)
                else:
                    self.assertFalse(self.config.exists())

    def test_start_and_verification_failures_preserve_installation(self):
        for fault, stage in [('error-up', 'up'), ('multiple', 'ps'), ('error-ps', 'ps'), ('error-inspect', 'inspect'),
                             ('wrong-image', 'inspect'), ('public', 'inspect'), ('port', 'inspect'), ('extra', 'inspect'),
                             ('unhealthy', 'inspect'), ('ready', '/readyz'), ('redirect', '/readyz'),
                             ('report', 'report'), ('home', '/')]:
            with self.subTest(fault=fault):
                self.fixture(fault)
                self.exercise(reject=True)
                self.assertEqual(self.events[-1], stage)
                self.assertEqual(self.events.count('load'), 1)
                self.assertEqual(self.events.count('up'), 1)
                if fault not in ('home', 'report'):
                    self.assertNotIn('report', self.events)
                    self.assertNotIn('/', self.events)
                if stage not in ('/readyz', '/', 'report'):
                    self.assertNotIn('/readyz', self.events)
                self.check_files()


if __name__ == '__main__':
    unittest.main()
