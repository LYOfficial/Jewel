# SPDX-License-Identifier: GPL-3.0-or-later
"""Resolve pinned demo images from the local cache or approved registries."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

_ECR = 'public.ecr.aws/docker/library/'
_MIRRORS = ('mirror.gcr.io/library/', 'docker.io/library/')
_FIXTURES = {'python:3.11-slim', 'docker:29-dind', 'registry:3', 'nginx:stable-alpine'}
_PEBBLE = 'ghcr.io/letsencrypt/pebble'


def candidates(reference: str, hosted: bool) -> list[str]:
    """Validate the original fixture pin and return ordered repository digests."""
    if not isinstance(reference, str):
        raise ValueError('Invalid demo fixture reference')
    image, _, digest = reference.partition('@')
    if not re.fullmatch(r'sha256:[0-9a-f]{64}', digest):
        raise ValueError('Invalid demo fixture digest')
    if image == _PEBBLE:
        return [reference]
    tagged = image.removeprefix(_ECR)
    if not image.startswith(_ECR) or tagged not in _FIXTURES:
        raise ValueError('Invalid demo fixture image')
    repository = tagged.partition(':')[0]
    sources = (_ECR, *_MIRRORS) if hosted else (_ECR,)
    return [f'{source}{repository}@{digest}' for source in sources]


def _docker(*args: str, timeout: int) -> bool:
    try:
        result = subprocess.run(['docker', *args], stdin=subprocess.DEVNULL,
                                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
                                shell=False, timeout=timeout, check=False)
    except (OSError, subprocess.SubprocessError):
        return False
    return result.returncode == 0


def _cached(reference: str) -> bool:
    return _docker('image', 'inspect', reference, timeout=15)


def resolve(reference: str, hosted: bool) -> str:
    """Prefer any cached pin, then try each source once and verify the pull."""
    pins = candidates(reference, hosted)
    for pin in pins:
        if _cached(pin):
            return pin
    for pin in pins:
        if _docker('pull', pin, timeout=180) and _cached(pin):
            return pin
    raise RuntimeError('No approved source provided the pinned demo image')


def prepare(services, registry, *, hosted, bench):
    names = {'mock-llm': 'python:3.11-slim', 'demo-engine': 'docker:29-dind', 'pebble': _PEBBLE}
    if bench:
        names['bench-nginx'] = 'nginx:stable-alpine'
    images = {name: services[name]['image'] for name in names}
    images['registry'] = registry
    # Never allow a valid pin for a different fixture to select a service.
    for name, source in {**names, 'registry': 'registry:3'}.items():
        expected = source if source == _PEBBLE else _ECR + source
        if images[name].partition('@')[0] != expected:
            raise ValueError('Unexpected demo service image')
        candidates(images[name], hosted)

    selected = {}
    for delay in (10, 30, 60, 0):
        for name, image in images.items():
            if name in selected:
                continue
            try:
                selected[name] = resolve(image, hosted)
            except RuntimeError:
                print(f'Fixture unavailable: {name}', file=sys.stderr)
        if len(selected) == len(images):
            break
        if not delay:
            raise RuntimeError('Demo fixture sources exhausted')
        time.sleep(delay)
    overlay = {'services': {name: {'image': selected[name]} for name in names}}
    for name, pin in selected.items():
        print(f'Fixture source: {name} {pin.split("/")[0]}', file=sys.stderr)
    return overlay, selected['registry']


if __name__ == '__main__':
    try:
        destination, registry = sys.argv[1:]
        # Expanded configuration contains credentials. Only the selected image
        # references may reach the private lease file and the calling shell.
        config = subprocess.check_output(['docker', 'compose', '--profile', 'demo', 'config', '--format', 'json'],
                                         stdin=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
        overlay, pin = prepare(json.loads(config)['services'], registry,
                               hosted=os.getenv('RUNNER_ENVIRONMENT') == 'github-hosted',
                               bench=os.getenv('JEWEL_E2E_BENCH_PROXY') == '1')
        with Path(destination).open('x', encoding='utf8') as output:
            json.dump(overlay, output)
        print(pin)
    except (KeyError, ValueError, TypeError, AttributeError, RuntimeError, OSError, subprocess.SubprocessError):
        raise SystemExit('Could not prepare pinned demo fixtures') from None
