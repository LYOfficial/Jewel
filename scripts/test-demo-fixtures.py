# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline contract tests for digest-pinned demo fixtures."""
from contextlib import redirect_stderr, redirect_stdout
import io
import json
import os
from pathlib import Path
import re
import subprocess
import traceback
import unittest
from unittest.mock import patch


SCRIPTS = Path(__file__).resolve().parent
ECR = 'public.ecr.aws/docker/library/'
MIRROR = 'mirror.gcr.io/library/'
HUB = 'docker.io/library/'
PEBBLE = 'ghcr.io/letsencrypt/pebble'
DIGEST = '@sha256:' + '0123456789abcdef' * 4
PYTHON = ECR + 'python:3.11-slim' + DIGEST
PRIMARY, SECONDARY, LAST = [prefix + 'python' + DIGEST for prefix in (ECR, MIRROR, HUB)]
DIAGNOSTIC = 'private-docker-diagnostic'


class SiteHandoff(unittest.TestCase):
    def test_site_credentials(self):
        script = (SCRIPTS / 'e2e-demo.sh').read_text(encoding='utf-8')
        start = script.index('\n{\n', script.index('echo \'Proxy verification:'))
        stop = script.index('# Keep earlier agent placement', start)
        self.assertEqual(script.count('unset account'), 1)
        self.assertNotIn('unset account', script[:start])
        # Exercise the actual pipeline under nounset without starting Compose.
        stub = '''set -eu
session=fixture-session
account='{"username":"fixture"}'
BASE_URL=base deployment_id=old rolled_deployment=rollback delivery=current
candidate=run deploy_id=target revision=head
python3() {
  test "$*" = 'scripts/test-proxy.py sites base old rollback current run target head'
  cat
}
'''
        for browser in ('0', '1'):
            with self.subTest(browser=browser):
                result = subprocess.run(['bash', '--posix', '-c', stub + script[start:stop] + 'test -z "${account+x}"'],
                                        env={**os.environ, 'JEWEL_E2E_BROWSER': browser}, capture_output=True,
                                        text=True, timeout=10, check=True)
                self.assertEqual(result.stderr, '')
                self.assertEqual(result.stdout.splitlines(), ['fixture-session'] + ['{"username":"fixture"}'] * int(browser))


class Fixtures(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        # Patch before import so even a locally bound subprocess.run stays offline.
        guard = patch.object(subprocess, 'Popen', side_effect=AssertionError('Unexpected subprocess'))
        guard.start()
        cls.addClassCleanup(guard.stop)
        runner = patch.object(subprocess, 'run')
        cls.run_cli = runner.start()
        cls.addClassCleanup(runner.stop)
        import demo_fixtures
        cls.run_cli.assert_not_called()
        cls.fixtures = demo_fixtures

    def setUp(self):
        self.run_cli.reset_mock()
        self.run_cli.side_effect = AssertionError('Unexpected Docker call')

    def resolve(self, reference, hosted, steps, expected):
        # Each step specifies the entire permitted command and its exit status.
        pending = list(steps)

        def docker(args, **kwargs):
            self.assertTrue(pending, args)
            operation, image, status = pending.pop(0)
            self.assertEqual(list(args), ['docker', *operation.split(), image])
            self.assertFalse(kwargs.get('shell'))
            self.assertGreater(kwargs['timeout'], 0)
            if not kwargs.get('capture_output'):
                self.assertIn(kwargs.get('stdout'), (subprocess.DEVNULL, subprocess.PIPE))
                self.assertIn(kwargs.get('stderr'), (subprocess.DEVNULL, subprocess.PIPE, subprocess.STDOUT))
            data = DIAGNOSTIC if kwargs.get('text') or kwargs.get('encoding') else DIAGNOSTIC.encode()
            if status == 'timeout':
                raise subprocess.TimeoutExpired(args, kwargs['timeout'], output=data, stderr=data)
            if status == 'unavailable':
                raise OSError(DIAGNOSTIC)
            result = subprocess.CompletedProcess(args, status, stdout=data, stderr=data)
            if kwargs.get('check'):
                result.check_returncode()
            return result

        self.run_cli.reset_mock()
        self.run_cli.side_effect = docker
        output = io.StringIO()
        with redirect_stdout(output), redirect_stderr(output):
            if expected is None:
                with self.assertRaises(RuntimeError) as error:
                    self.fixtures.resolve(reference, hosted)
                self.assertNotIn(DIAGNOSTIC, ''.join(traceback.format_exception(error.exception)))
            else:
                self.assertEqual(self.fixtures.resolve(reference, hosted), expected)
        self.assertNotIn(DIAGNOSTIC, output.getvalue())
        self.assertEqual(self.run_cli.call_count, len(steps))
        self.assertEqual(pending, [])

    def test_repository_pins(self):
        compose = (SCRIPTS / 'compose-demo.yml').read_text(encoding='utf-8')
        registry = (SCRIPTS / 'demo_registry.py').read_text(encoding='utf-8')
        images = {
            'mock-llm': ECR + 'python:3.11-slim',
            'demo-engine': ECR + 'docker:29-dind',
            'bench-nginx': ECR + 'nginx:stable-alpine',
            'pebble': PEBBLE,
            'registry': ECR + 'registry:3',
        }
        for service, name in images.items():
            with self.subTest(service=service):
                if service == 'registry':
                    # Read the literal without importing Linux-only helpers.
                    pin, = re.findall(r'''^[A-Z_]+ = ['"](public\.ecr\.aws/[^'"]+)['"]$''', registry, re.M)
                else:
                    block, = re.findall(rf'^  {service}:\n((?:    .*\n)+)', compose, re.M)
                    image, = re.findall(r'^    image: (.+)$', block, re.M)
                    # Compose may wrap the pin in ${VARIABLE:-...}.
                    pin = image.strip("\"'")
                    if pin.startswith('${') and pin.endswith('}'):
                        pin = pin[:-1].partition(':-')[-1]
                self.assertRegex(pin, '^' + re.escape(name) + r'@sha256:[0-9a-f]{64}\Z')
                digest = pin[len(name):]
                repo = name.split(':')[0]
                for hosted in (False, True):
                    expected = [repo + digest]
                    if hosted and name != PEBBLE:
                        expected += [prefix + repo.removeprefix(ECR) + digest for prefix in (MIRROR, HUB)]
                    self.run_cli.reset_mock()
                    self.assertEqual(self.fixtures.candidates(pin, hosted), expected)
                    self.run_cli.assert_not_called()
                    steps = [('image inspect', image, 1) for image in expected]
                    steps += [('pull', expected[0], 0), ('image inspect', expected[0], 0)]
                    self.resolve(pin, hosted, steps, expected[0])

    def test_cache_hits_before_any_pull(self):
        misses = []
        for hit in (PRIMARY, SECONDARY, LAST):
            with self.subTest(hit=hit):
                self.resolve(PYTHON, True, [*misses, ('image inspect', hit, 0)], hit)
            misses.append(('image inspect', hit, 1))
        self.resolve(PYTHON, True, [('image inspect', PRIMARY, 'timeout'), ('image inspect', SECONDARY, 0)], SECONDARY)

    def test_pull_fallback_requires_verification(self):
        misses = [('image inspect', image, 1) for image in (PRIMARY, SECONDARY, LAST)]
        for failure in (1, 'timeout'):
            with self.subTest(failure=failure):
                self.resolve(PYTHON, True, [*misses, ('pull', PRIMARY, failure),
                    ('pull', SECONDARY, 0), ('image inspect', SECONDARY, 0)], SECONDARY)
                self.resolve(PYTHON, True, [*misses, ('pull', PRIMARY, 0), ('image inspect', PRIMARY, failure),
                    ('pull', SECONDARY, 1), ('pull', LAST, 0), ('image inspect', LAST, 0)], LAST)

    def test_exhaustion(self):
        for pin, hosted, sources in ((PYTHON, True, [PRIMARY, SECONDARY, LAST]), (PYTHON, False, [PRIMARY]),
                                     (PEBBLE + DIGEST, True, [PEBBLE + DIGEST])):
            with self.subTest(pin=pin, hosted=hosted):
                misses = [('image inspect', image, 'timeout') for image in sources]
                self.resolve(pin, hosted, misses + [('pull', image, 1) for image in sources], None)
                unverified = []
                for image in sources:
                    unverified.extend([('pull', image, 0), ('image inspect', image, 1)])
                self.resolve(pin, hosted, misses + unverified, None)
                self.resolve(pin, hosted, misses + [('pull', image, 'unavailable') for image in sources], None)

    def test_invalid_pins_never_invoke_docker(self):
        for pin in (None, b'', '', PRIMARY, PYTHON.split('@')[0], PYTHON[:-1], PYTHON + '0', PYTHON[:-1] + 'g',
                    PYTHON[:-1] + 'F', PYTHON.replace('sha256', 'sha512'), PYTHON + '\n', ' ' + PYTHON,
                    PYTHON.replace('3.11-slim', 'latest'), PYTHON.replace('python', 'nginx'),
                    PYTHON.replace('python', 'other'), PYTHON.replace(ECR, MIRROR), PYTHON.replace(ECR, HUB),
                    PYTHON.replace('public.ecr.aws', 'public.ecr.aws.invalid'), PEBBLE + ':latest' + DIGEST,
                    PEBBLE + '-other' + DIGEST, '--help', PYTHON + '; echo bad'):
            for hosted in (False, True):
                for function in (self.fixtures.candidates, self.fixtures.resolve):
                    with self.subTest(pin=pin, hosted=hosted, function=function.__name__), self.assertRaises(ValueError):
                        function(pin, hosted)
        self.run_cli.assert_not_called()

    def test_compose_selection_and_retries(self):
        services = {name: {'image': ref + DIGEST, 'environment': {'secret': DIAGNOSTIC}} for name, ref in (
            ('mock-llm', ECR + 'python:3.11-slim'), ('demo-engine', ECR + 'docker:29-dind'),
            ('bench-nginx', ECR + 'nginx:stable-alpine'), ('pebble', PEBBLE))}
        registry = ECR + 'registry:3' + DIGEST
        for bench in (False, True):
            attempts = []

            def resolve(ref, hosted, attempts=attempts):
                attempts.append(ref)
                if ref == PYTHON and attempts.count(ref) < 4:
                    raise RuntimeError(DIAGNOSTIC)
                return self.fixtures.candidates(ref, hosted)[-1]

            diagnostics = io.StringIO()
            with patch.object(self.fixtures, 'resolve', resolve), patch.object(self.fixtures.time, 'sleep') as delay, \
                    redirect_stderr(diagnostics):
                overlay, pin = self.fixtures.prepare(services, registry, hosted=True, bench=bench)
            expected = {'mock-llm': HUB + 'python', 'demo-engine': HUB + 'docker', 'pebble': PEBBLE}
            if bench:
                expected['bench-nginx'] = HUB + 'nginx'
            self.assertEqual(overlay, {'services': {k: {'image': v + DIGEST} for k, v in expected.items()}})
            self.assertEqual(pin, HUB + 'registry' + DIGEST)
            self.assertNotIn(DIAGNOSTIC, diagnostics.getvalue() + json.dumps(overlay))
            self.assertEqual([call.args for call in delay.call_args_list], [(10,), (30,), (60,)])
            self.assertEqual(attempts, [*(services[name]['image'] for name in expected), registry, *[PYTHON] * 3])
        with self.assertRaises(ValueError):
            self.fixtures.prepare({**services, 'demo-engine': services['mock-llm']}, registry, hosted=True, bench=False)
        with patch.object(self.fixtures, 'resolve', side_effect=RuntimeError(DIAGNOSTIC)), \
                patch.object(self.fixtures.time, 'sleep'), redirect_stderr(io.StringIO()), self.assertRaises(RuntimeError):
            self.fixtures.prepare(services, registry, hosted=False, bench=False)
        self.run_cli.assert_not_called()


if __name__ == '__main__':
    unittest.main()
