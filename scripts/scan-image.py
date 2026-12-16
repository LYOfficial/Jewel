# SPDX-License-Identifier: GPL-3.0-or-later
"""Gate a Docker save archive on a fresh, complete Trivy runtime scan."""
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile


def verify(report, image_id, db):
    # Go emits RFC3339 nanoseconds, which Python 3.10 cannot parse directly.
    stamp = re.sub(r'\.\d+Z$', 'Z', db['UpdatedAt'])
    updated = datetime.fromisoformat(stamp.replace('Z', '+00:00'))
    age = datetime.now(timezone.utc) - updated
    if db['Version'] != 2 or not -timedelta(minutes=5) <= age <= timedelta(hours=48):
        raise ValueError('Missing or stale vulnerability database')
    meta = report['Metadata']
    if not re.fullmatch(r'sha256:[0-9a-f]{64}', image_id) or meta['ImageID'] != image_id:
        raise ValueError('Scan does not match the tested image')
    os = meta['OS']
    # Trivy 0.77 treats unknown releases as supported. Require an audited
    # runtime series and enforce its lifetime independently of that fallback.
    if (os['Family'] != 'alpine' or not re.fullmatch(r'3\.25(?:\.\d+)?', os['Name'])
            or os.get('EOSL') or datetime.now(timezone.utc) >= datetime(2028, 11, 1, tzinfo=timezone.utc)):
        raise ValueError('Unsupported operating system')
    system, = [r for r in report['Results'] if r['Class'] == 'os-pkgs']
    packages = {p['Name'] for p in system['Packages']}
    required = {'git', 'curl', 'ca-certificates', 'tini', 'openssh-client-default', 'musl', 'busybox'}
    if system['Type'] != os['Family'] or not required <= packages:
        raise ValueError('Incomplete runtime package inventory')
    findings = [v for r in report['Results'] for v in r.get('Vulnerabilities', [])]
    print(f"{image_id} {os['Family']} {os['Name']}: {len(packages)} OS packages, "
          f"database {updated.isoformat()}, {len(findings)} HIGH/CRITICAL findings")
    for v in findings:
        print(v['Severity'], v['VulnerabilityID'], v['PkgName'], v['InstalledVersion'],
              'fixed in:', v.get('FixedVersion') or 'unavailable')
    if findings:
        raise SystemExit('Release blocked by vulnerability scan')


def scan(tool, archive, output):
    # No project-local config, implicit exclusions, shared DB or Docker socket.
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        result = subprocess.run([
            tool, 'image', '--input', archive / 'image.tar.gz', '--cache-dir', root,
            '--db-repository', 'ghcr.io/aquasecurity/trivy-db:2', '--no-progress',
            '--disable-telemetry', '--skip-version-check', '--scanners', 'vuln',
            '--severity', 'HIGH,CRITICAL', '--exit-code', '2', '--exit-on-eol', '3',
            '--list-all-pkgs', '--format', 'json', '--output', output,
        ], cwd=root, timeout=420)
        if result.returncode not in (0, 2, 3):
            result.check_returncode()
        verify(json.loads(output.read_bytes()), (archive / 'image.id').read_text().strip(),
               json.loads((root / 'db/metadata.json').read_bytes()))
        result.check_returncode()


if __name__ == '__main__':
    scan(*(Path(arg).resolve() for arg in sys.argv[1:]))
