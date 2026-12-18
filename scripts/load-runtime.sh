#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Load an already digest-verified Compose acceptance artifact on a new host.
set -euo pipefail
if [[ $# != 2 || ! $1 =~ ^[0-9a-f]{40}$ ]]; then
  echo 'Usage: bash scripts/load-runtime.sh FULL_COMMIT EXTRACTED_ARTIFACT_DIR' >&2
  exit 2
fi
tag=jewel:verified-$1
archive=$2/image.tar.gz
expected=$(cat -- "$2/image.id")
if [[ ! $expected =~ ^sha256:[0-9a-f]{64}$ ]]; then
  echo 'Invalid image.id' >&2
  exit 1
fi

# The archive is trusted via its external digest, not the adjacent ID file.
# Check the intended tag before loading so a mismatched download cannot replace it.
python3 - "$archive" "$tag" "$expected" <<'PY'
import json, sys, tarfile
path, tag, expected = sys.argv[1:]
with tarfile.open(path, mode='r|gz') as archive:
    matches = []
    for item in archive:
        if item.name == 'manifest.json' and item.isfile() and item.size < 1024**2:
            matches.append(json.load(archive.extractfile(item)))
    if len(matches) != 1 or len(matches[0]) != 1:
        raise SystemExit('Expected a single Docker image manifest')
    image = matches[0][0]
    if image['RepoTags'] != [tag] or image['Config'] != 'blobs/sha256/' + expected[7:]:
        raise SystemExit('Docker archive does not match requested commit and image.id')
PY
platform=$(docker info --format '{{.OSType}}/{{.Architecture}}')
if [[ $platform != linux/x86_64 && $platform != linux/amd64 ]]; then
  echo 'This image requires a Linux amd64 Docker Engine' >&2
  exit 1
fi
storage=$(docker info --format '{{json .DriverStatus}}')
if [[ $storage == *io.containerd.snapshotter* ]]; then
  echo 'Expected the classic image store for config-digest IDs; see the archive installation guide' >&2
  exit 1
fi
existing=$(docker image ls --quiet --no-trunc "$tag")
if [[ -n $existing ]]; then
  echo "Refusing to replace $tag" >&2
  exit 1
fi
docker load --input "$archive"
actual=$(docker image inspect --format '{{.Id}}' "$tag")
if [[ $actual != "$expected" ]]; then
  echo 'Loaded image ID mismatch; do not start the service' >&2
  exit 1
fi
echo "Verified $tag $actual"
