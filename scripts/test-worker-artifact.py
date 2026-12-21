# SPDX-License-Identifier: GPL-3.0-or-later
"""Offline checks for the first merged linux job's one-shot artifact upload."""
from base64 import b64encode
from contextlib import contextmanager, redirect_stdout
from copy import deepcopy
from hashlib import sha256
from io import StringIO
import unittest
from unittest.mock import Mock, patch

import demo_worker_cluster as cluster
from demo_worker_artifact import publish


RUN, BATCH, LINUX, WORKER = (f'01234567-89ab-7cde-8000-{i:012x}' for i in range(4))
REVISION = '0123456789abcdef' * 2 + 'abcdef01'
JOB = dict(id=LINUX, run_id=RUN, runner_server_id=WORKER, job_key=BATCH + ':linux',
           workflow_name='.github/workflows/ci.yml', required_labels='["linux"]',
           trust_level='postsubmit', state='succeeded', state_version=2, attempts=1,
           merge_oid=REVISION, error=None)
PATH = f'jobs/{LINUX}/artifacts'
MIB, TOTAL = 1048576, 33554437
MEDIA = 'application/octet-stream'


def block(index):
    if index == 32:
        return b'\x00\xffEND'
    line = b'%s:%02d\n' % (REVISION.encode('ascii'), index)
    copies, remainder = divmod(MIB, len(line))
    return line * copies + line[:remainder]


class WorkerArtifact(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        digest = sha256()
        for index in range(33):
            digest.update(block(index))
        cls.digest = digest.hexdigest()

    def prepare(self, count):
        """Script exactly count writes, each followed by one independent list snapshot."""
        self.calls, self.bad_fields = [], []
        self.posts, self.pages = [], [dict(items=[])]
        for index in range(count):
            final = index == 32
            # SQLite can extend retention as later chunks arrive.
            artifact = dict(digest=self.digest, size=TOTAL, media_type=MEDIA,
                            created_at='2026-12-21 00:00:00', retention_until=f'2026-12-22 00:00:{index:02d}')
            transfer = dict(digest=self.digest, received=TOTAL if final else (index + 1) * MIB, complete=final)
            self.posts.append(dict(artifact=artifact, transfer=transfer))
            self.pages.append(dict(items=[artifact.copy()] if final else []))

    def api(self, path, body=None, status=200):
        index = len(self.calls) // 2
        self.calls.append(('GET' if body is None else 'POST', path, status))
        if body is None:
            reply = self.pages[index]
        else:
            expected = dict(name='merge.bin', media_type=MEDIA, retention_days=1, encoding='identity',
                            digest=self.digest, total_size=TOTAL, offset=index * MIB, complete=index == 32,
                            data=b64encode(block(index)).decode('ascii'))
            # Compare every canonical Base64 byte, without retaining or printing the payloads.
            if type(body) is not dict or body.keys() != expected.keys():
                self.bad_fields.append((index, 'request keys'))
            else:
                for key, value in expected.items():
                    if type(body[key]) is not type(value) or body[key] != value:
                        self.bad_fields.append((index, key))
            reply = self.posts[index]
        if isinstance(reply, Exception):
            raise reply
        return deepcopy(reply)

    def check_exchange(self):
        # Check outside assertRaises so an unexpected call cannot satisfy a rejection test.
        read, write = ('GET', PATH, 200), ('POST', PATH, 200)
        self.assertEqual(self.calls, [read] + [write, read] * len(self.posts))
        self.assertEqual(self.bad_fields, [])

    def rejected(self):
        with self.assertRaises((Exception, SystemExit)):
            publish(self.api, JOB.copy(), REVISION)
        self.check_exchange()

    def test_all_bytes_and_final_record(self):
        self.prepare(33)
        result = publish(self.api, JOB.copy(), REVISION)
        self.check_exchange()
        self.assertIs(type(result), dict)
        self.assertEqual(result, self.pages[-1]['items'][0])
        self.assertIs(type(result['size']), int)

    def reject_before_api(self, job, revision):
        api = Mock(side_effect=AssertionError('unexpected request'))
        with self.assertRaises((Exception, SystemExit)):
            publish(api, job, revision)
        api.assert_not_called()

    def test_invalid_job_before_any_request(self):
        for change in (
            dict(id='../other'), dict(id=LINUX.upper()), dict(run_id='bad'), dict(runner_server_id=None),
            dict(job_key='linux'), dict(job_key='bad:linux'), dict(job_key=BATCH + ':secondary'),
            dict(job_key=BATCH + ':report:linux'), dict(trust_level='presubmit'), dict(state='failed'),
            dict(state_version=3), dict(state_version=2.0), dict(attempts=2), dict(attempts=True),
            dict(attempts=1.0), dict(merge_oid='a' * 40), dict(merge_oid=None),
        ):
            with self.subTest(change=change):
                self.reject_before_api(dict(JOB, **change), REVISION)

    def test_invalid_revision_even_if_job_agrees(self):
        for revision in (REVISION.upper(), REVISION[:-1], REVISION + '\n', 'g' * 40, None):
            with self.subTest(revision=revision):
                self.reject_before_api(dict(JOB, merge_oid=revision), revision)

    def test_no_upload_without_empty_initial_list(self):
        for page in (None, {}, dict(items=False), dict(items=[dict(digest=self.digest)]), TimeoutError()):
            with self.subTest(page=page):
                self.prepare(0)
                self.pages[0] = page
                self.rejected()

    def test_wrong_receipt_requires_readback_then_stop(self):
        for field, change in (
            ('transfer', dict(digest='0' * 64)), ('transfer', dict(received=MIB)),
            ('transfer', dict(received=2 * MIB + 1)), ('transfer', dict(received=float(2 * MIB))),
            ('transfer', dict(received=True)), ('transfer', dict(complete=True)), ('transfer', dict(complete=0)),
            ('artifact', dict(digest='f' * 64)), ('artifact', dict(size=TOTAL - 1)),
            ('artifact', dict(size=float(TOTAL))), ('artifact', dict(media_type='text/plain')),
        ):
            with self.subTest(field=field, change=change):
                self.prepare(2)
                self.posts[-1][field].update(change)
                self.rejected()

    def test_visibility_before_tail_or_failed_read_stops_writes(self):
        for fault in ('early', 'malformed', 'lost'):
            with self.subTest(fault=fault):
                self.prepare(3)
                self.pages[-1] = {'early': dict(items=[self.posts[-1]['artifact']]),
                                  'malformed': dict(items=None), 'lost': ConnectionResetError()}[fault]
                self.rejected()

    def test_lost_reply_never_retried_even_if_committed(self):
        for count, reply in ((1, None), (2, {}), (2, AssertionError('HTTP 502')), (3, TimeoutError()),
                             (33, None), (33, ConnectionResetError())):
            with self.subTest(count=count, reply=reply):
                self.prepare(count)
                self.posts[-1] = reply
                self.rejected()

    def test_lost_reply_and_failed_verification_do_not_retry(self):
        self.prepare(1)
        self.posts[-1] = ConnectionResetError()
        self.pages[-1] = TimeoutError()
        self.rejected()

    def test_bad_final_transfer_even_if_visible(self):
        for change in (dict(complete=1), dict(complete=False), dict(received=32 * MIB)):
            with self.subTest(change=change):
                self.prepare(33)
                self.posts[-1]['transfer'].update(change)
                self.rejected()

    def test_final_list_must_match_last_receipt_exactly_once(self):
        for fault in ('missing', 'duplicate', 'digest', 'retention', 'size type'):
            with self.subTest(fault=fault):
                self.prepare(33)
                saved = self.posts[-1]['artifact']
                self.pages[-1]['items'] = {
                    'missing': [], 'duplicate': [saved, saved.copy()], 'digest': [dict(saved, digest='0' * 64)],
                    'retention': [self.posts[-2]['artifact']], 'size type': [dict(saved, size=float(TOTAL))],
                }[fault]
                self.rejected()


class ArtifactReview(unittest.TestCase):
    def exercise(self, fault=None):
        events, output = [], StringIO()
        row = dict(digest='b' * 64, size=TOTAL)

        def api(path):
            events.append(path)
            if path == PATH:
                return dict(items=[] if fault == 'missing' else [row.copy()])
            self.assertEqual(path, 'jobs/' + LINUX)
            return dict(JOB, attempts=True) if fault == 'job' else JOB.copy()

        def download(job, artifact):
            self.assertEqual((job, artifact), (JOB, row))
            events.append('download')
            job.clear()
            artifact.clear()
            return 1 if fault == 'download' else True

        @contextmanager
        def session(*_):
            try:
                yield Mock(download=download)
            finally:
                events.append('logout')
                if fault == 'logout':
                    raise RuntimeError

        def check(digest, present):
            self.assertEqual(digest, row['digest'])
            events.append('present' if present else 'absent')
            if fault == 'disk':
                raise RuntimeError

        guests = [Mock(boot_id=n, check_artifact=check) for n in range(3)]
        with redirect_stdout(output), patch.object(cluster, 'mobile', session), \
                patch('demo_worker_artifact.publish', return_value=row.copy()) as upload:
            def inspect():
                cluster.inspect_artifact(api, 1234, 'fixture', [], JOB.copy(), REVISION, guests)

            if fault:
                self.assertRaises((AssertionError, RuntimeError), inspect)
                self.assertEqual(output.getvalue(), '')
            else:
                inspect()
                self.assertEqual(output.getvalue().count('Worker artifact: Git ' + REVISION), 1)
            if fault == 'job':
                upload.assert_not_called()
            else:
                upload.assert_called_once_with(api, JOB, REVISION)
        return events

    def test_require_logout_placement_and_readback_before_success(self):
        expected = ['jobs/' + LINUX, 'download', 'logout', 'present', 'absent', 'absent', PATH, 'jobs/' + LINUX]
        self.assertEqual(self.exercise(), expected)
        for fault, count in [('job', 1), ('download', 3), ('logout', 3), ('disk', 4), ('missing', 7)]:
            with self.subTest(fault=fault):
                self.assertEqual(self.exercise(fault), expected[:count])


if __name__ == '__main__':
    unittest.main()
