# SPDX-License-Identifier: GPL-3.0-or-later
"""Verify a native Linux archive from a directory outside the build tree."""
import json
from pathlib import Path
import subprocess
import sys
import tomllib


def verify(root, target):
    arch = target.split('-')[0]
    example = tomllib.loads((root / 'deploy/jewel.example.toml').read_text())
    assert example['http']['host'] == '127.0.0.1' and not example['proxy']['enabled']
    sbom = json.loads((root / 'dependencies.spdx.json').read_bytes())
    names = {package['name'] for package in sbom['packages']}
    required = {'jewel-server', 'jewel-node', 'sqlx', 'next', 'react'}
    if not sbom['spdxVersion'].startswith('SPDX-2.') or not required <= names:
        raise ValueError(f'Incomplete build inventory: {required - names}')
    for binary in [root / 'jewel', root / 'jewel-node']:
        elf = subprocess.check_output(['readelf', '-Wld', binary], text=True)
        if 'INTERP' in elf or '(NEEDED)' in elf:
            raise ValueError(f'Unexpected dynamic dependency in {binary.name}')
        with binary.open('rb') as stream:
            header = stream.read(20)
        if header[:6] != b'\x7fELF\x02\x01' or int.from_bytes(header[18:], 'little') != {
            'x86_64': 62, 'aarch64': 183,
        }[arch]:
            raise ValueError(f'Wrong ELF architecture for {binary.name}')
    requests = ''.join(json.dumps(dict(id=i, method=method, params={})) + '\n'
                       for i, method in enumerate(['node.health', 'node.info']))
    output = subprocess.check_output([root / 'jewel-node'], cwd=root, input=requests,
                                     text=True, timeout=30)
    health, info = [json.loads(line)['result'] for line in output.splitlines()]
    if health['status'] != 'ok' or info['arch'] != arch or not info['git'] or not info['agent_runtime']:
        raise RuntimeError('Packaged node could not load Git or the embedded Agent')
    print(f'{arch}: static ELF pair, {len(names)} dependency names, node health and Agent runtime OK')


if __name__ == '__main__':
    verify(Path(sys.argv[1]).resolve(), sys.argv[2])
