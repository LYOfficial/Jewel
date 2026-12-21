# SPDX-License-Identifier: GPL-3.0-or-later
"""Publish the first verified linux merge job's binary fixture exactly once."""
from base64 import b64encode
from datetime import datetime, timedelta
from hashlib import sha256
import re

from demo_worker_verify import ID, OTHER_ORIGINS, require, same_json


CHUNK = 1 << 20
BLOCKS = 32
TAIL = b'\x00\xffEND'
MEDIA_TYPE = 'application/octet-stream'


def _chunks(revision):
    for index in range(BLOCKS):
        line = f'{revision}:{index:02d}\n'.encode('ascii')
        yield (line * ((CHUNK + len(line) - 1) // len(line)))[:CHUNK]
    yield TAIL


def _timestamp(value):
    parsed = datetime.fromisoformat(value)
    require(len(value) == 19 and parsed.isoformat(' ') == value, 'invalid artifact timestamp')
    return parsed


def _receipt(reply, metadata, received, complete, previous):
    row = reply['artifact']
    created = _timestamp(row['created_at'])
    expires = _timestamp(row['retention_until'])
    # SQLite keeps the first creation time and extends retention on each upsert.
    if previous is None:
        require(expires - created == timedelta(days=1), 'wrong initial artifact retention')
    else:
        require(row['created_at'] == previous['created_at'] and row['retention_until'] >= previous['retention_until'],
                'artifact creation or retention changed unexpectedly')
    artifact = dict(metadata, created_at=row['created_at'], retention_until=row['retention_until'])
    transfer = dict(digest=metadata['digest'], received=received, complete=complete)
    require(same_json(reply, dict(artifact=artifact, transfer=transfer)), 'wrong artifact receipt')
    return artifact


def _check_list(api, path, expected):
    try:
        page = api(path)
        matches = isinstance(page, dict) and isinstance(page.get('items'), list) and same_json(page, dict(items=expected))
    except Exception:
        raise RuntimeError('Worker artifact: list unavailable') from None
    require(matches, 'unexpected artifact list')


def publish(api, job, revision) -> dict:
    """Upload only after verify() has established the job's history and ordinary worker assignment."""
    require(isinstance(job, dict) and all(isinstance(job.get(key), str) and ID.fullmatch(job[key])
                                         for key in ('id', 'run_id', 'runner_server_id'))
            and isinstance(job.get('job_key'), str) and re.fullmatch(ID.pattern + ':linux', job['job_key'])
            and isinstance(revision, str) and re.fullmatch('[0-9a-f]{40}', revision) and job.get('merge_oid') == revision
            and job.get('state') == 'succeeded' and job.get('error') is None and job.get('trust_level') == 'postsubmit'
            and job.keys().isdisjoint(OTHER_ORIGINS)
            and type(job.get('state_version')) is int and job['state_version'] == 2
            and type(job.get('attempts')) is int and job['attempts'] == 1, 'invalid linux merge job for artifact')
    path = f"jobs/{job['id']}/artifacts"
    _check_list(api, path, [])

    # Compute the full digest before the first write without retaining the entire file.
    digest = sha256()
    for chunk in _chunks(revision):
        digest.update(chunk)
    total = BLOCKS * CHUNK + len(TAIL)
    metadata = dict(digest=digest.hexdigest(), size=total, media_type=MEDIA_TYPE)
    previous = None
    offset = 0
    for chunk in _chunks(revision):
        end = offset + len(chunk)
        complete = end == total
        body = dict(name='merge.bin', media_type=MEDIA_TYPE, retention_days=1, encoding='identity',
                    digest=metadata['digest'], total_size=total, offset=offset, complete=complete,
                    data=b64encode(chunk).decode('ascii'))
        try:
            artifact = _receipt(api(path, body), metadata, end, complete, previous)
        except Exception:
            # Even a lost final reply can follow a committed binding. Read once and stop.
            artifact = None
        _check_list(api, path, [artifact] if complete and artifact is not None else [])
        require(artifact is not None, 'missing or invalid artifact upload receipt')
        previous = artifact
        offset = end
    require(offset == total and previous is not None, 'incomplete artifact upload')
    return previous
