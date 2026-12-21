# SPDX-License-Identifier: GPL-3.0-or-later
"""Run inside the disposable worker as its unprivileged SSH user."""
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import signal
import socket
import subprocess
import tempfile
import time


@contextmanager
def sandbox_node(**env):
    home = Path.home()
    assert os.getuid() != 0 and home == Path('/home/jewel')
    node = home / '.jewel/bin/jewel-node'
    with subprocess.Popen([node], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          env=dict(os.environ, JEWEL_FIXTURE_MARKER='host-only', **env)) as process:
        def call(method, reject=False, **params):
            process.stdin.write(json.dumps(dict(id=1, method=method, params=params)) + '\n')
            process.stdin.flush()
            reply = json.loads(process.stdout.readline())
            assert ('error' in reply) == reject, (method, reply.get('error'))
            return reply.get('result')

        def poll(session, finished):
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                result = call('exec.poll', **session)
                if result['status'] is not None or (result['stdout'] and not finished):
                    return result
                time.sleep(.02)
            raise TimeoutError('sandbox command did not respond')

        yield process, call, poll


def exercise(shared_budget=False, quota=None):
    home = Path.home()
    with sandbox_node() as (process, call, poll):
        if shared_budget:
            for invalid in (0, -1, 360 * 60000 + 1, '300', True):
                call('sandbox.open', reject=True, job_id='sandbox-acceptance', attempt=2, budget_ms=invalid)
        opened = call('sandbox.open', job_id='sandbox-acceptance', attempt=2,
                      **({'budget_ms': 3000} if shared_budget else {}))
        assert opened['job_deadline'] == opened['job_env_pipe'] == 1
        assert 'workspace_limit_bytes' not in opened, opened
        root = opened['path']
        assert Path(root).parent == home / '.jewel/jobs'
        call('exec.start', reject=True, argv=['true'])
        call('sandbox.start', reject=True, argv=['true'], cwd=str(home))
        if quota:
            # No physical disk pressure: each sparse file is below RLIMIT_FSIZE.
            setup = 'mkdir nested; ln -s / nested/link; truncate -s 240M a b c d nested/e'
            assert poll(call('sandbox.start', cwd=root, argv=['sh', '-ec', setup]), True)['status'] == 0
            fill = 'truncate -s 240M f g h nested/i; echo written'
            if quota == 'running':
                fill += '; sleep 30 & wait'
            session = call('sandbox.start', cwd=root, argv=['sh', '-ec', fill])
            out = poll(session, True)
            assert out['status'] == -2 and out['stdout'] == 'written\n', out
            call('sandbox.start', reject=True, cwd=root, argv=['true'])
            process.stdin.close()
            assert process.wait(timeout=7) == 0 and not Path(root).exists()
            return
        if not shared_budget:
            marker = '--bind $HOME "测试";\n' + os.urandom(32).hex()
            secret = marker.encode()
            call('sandbox.start', reject=True, cwd=root, argv=['true'], env={'DATA': marker + '\0--bind'})
            code = ('import os,sys,hashlib,time; assert sys.stdin.read()==""; '
                    'assert os.environ["EMPTY"]=="" and len(os.environ["LONG"])==65536; '
                    'print(hashlib.sha256(os.environb[b"DATA"]).hexdigest(),flush=True); time.sleep(30)')
            session = call('sandbox.start', cwd=root, argv=['python3', '-I', '-c', code],
                           env={'DATA': marker, 'EMPTY': '', 'LONG': 'x'*65536})
            out = poll(session, False)
            assert out['stdout'].strip() == hashlib.sha256(secret).hexdigest() and out['status'] is None
            argv = []
            for file in Path('/proc').glob('[0-9]*/cmdline'):
                try:
                    argv.append(file.read_bytes())
                except (FileNotFoundError, ProcessLookupError):
                    continue  # Other processes (including health probes) can exit mid-scan.
            assert any(b'/usr/bin/bwrap' in a for a in argv) and not any(secret in a for a in argv)
            assert call('exec.cancel', **session)['stopped']
            clean = poll(call('sandbox.start', cwd=root, argv=['sh', '-ec', 'test -z "${DATA+x}"']), True)
            assert clean['status'] == 0
            print('Environment pipe: literal values, empty stdin, large input, clean argv and next step OK')
        if shared_budget:
            assert poll(call('sandbox.start', cwd=root, argv=['sleep', '1']), True)['status'] == 0
            session = call('sandbox.start', cwd=root, argv=['sleep', '30'], timeout_ms=60000)
            assert poll(session, True)['status'] == -1
            call('sandbox.start', reject=True, cwd=root, argv=['true'])
            process.stdin.close()
            assert process.wait(timeout=7) == 0
        for case in (() if shared_budget else ('timeout', 'cancel', 'disconnect')):
            session = call('sandbox.start', cwd=root, env={'JEWEL_JOB_ATTEMPT': 'wrong'},
                           argv=['sh', '-ec', 'test -z "${JEWEL_FIXTURE_MARKER:-}"; test "$JEWEL_JOB_ATTEMPT" = 2; '
                                 'test "$PWD" = /work; echo ready; sleep 30 & wait'],
                           timeout_ms=750 if case == 'timeout' else 60000)
            call('exec.poll', reject=True, session_id='wrong')
            call('sandbox.start', reject=True, cwd=root, argv=['true'])
            out = poll(session, case == 'timeout')
            assert out['stdout'] == 'ready\n' and not out['stderr'], out
            if case == 'timeout':
                assert out['status'] == -1
            elif case == 'cancel':
                assert out['status'] is None and call('exec.cancel', **session)['stopped']
            else:
                assert out['status'] is None
                process.stdin.close()
                assert process.wait(timeout=7) == 0
    assert not Path(root).exists()


# The job has no /proc. Check the filesystem itself before creating any files.
TMPFS_PROBE = r'''
import errno
import os
from pathlib import Path
import subprocess
import sys
import time

role, host_dev, peer_dev = sys.argv[1:]
tmp = Path('/tmp')
dev = tmp.stat().st_dev
limit = 67108864
page = os.sysconf('SC_PAGE_SIZE')
fs = os.statvfs(tmp)
if not __debug__ or role not in ('A', 'B'):
    raise RuntimeError('invalid tmpfs probe')
assert os.getuid() == os.geteuid() == 65534 and os.getgid() == 65534
assert os.getcwd() == '/work' and os.environ['JEWEL_JOB_ATTEMPT'] == '1'
assert not Path('/proc').exists() and tmp.is_mount() and not tmp.is_symlink()
assert dev not in (int(host_dev), int(peer_dev), os.stat('/work').st_dev)
assert subprocess.check_output(['/usr/bin/stat', '-f', '-c', '%T', '/tmp'], timeout=2) == b'tmpfs\n'
assert fs.f_blocks * fs.f_frsize == limit and fs.f_bavail == fs.f_blocks, fs
assert not any(tmp.iterdir()) and limit % (2 * page) == 0

first, second = tmp / 'first', tmp / 'second'
block = b'x' * page
if role == 'B':
    with first.open('xb', buffering=0) as f:
        assert f.write(block) == page
    assert first.read_bytes() == block
    print(f'isolated {dev}')
else:
    chunk = b'a' * 1048576
    for path in (first, second):
        with path.open('xb', buffering=0) as f:
            for _ in range(limit // 2 // len(chunk)):
                assert f.write(chunk) == len(chunk)
        assert path.stat().st_size == limit // 2
    assert os.statvfs(tmp).f_bavail == 0
    with second.open('ab', buffering=0) as f:
        try:
            f.write(block)
        except OSError as exc:
            if exc.errno != errno.ENOSPC:
                raise
        else:
            raise AssertionError('extra page did not fail with ENOSPC')

        # Only the controller removes this barrier, after B has exited successfully.
        hold = Path('/work/hold')
        hold.touch(exist_ok=False)
        print(f'full {dev}', flush=True)
        deadline = time.monotonic() + 10
        while hold.exists():
            if time.monotonic() >= deadline:
                raise TimeoutError('waiting for job B')
            time.sleep(.02)
        assert os.statvfs(tmp).f_bavail == 0 and first.stat().st_size == second.stat().st_size == limit // 2
        first.unlink()
        assert f.write(block) == page and second.stat().st_size == limit // 2 + page
    second.unlink()
    assert os.statvfs(tmp).f_bavail == fs.f_blocks
    print('reused')
'''


@contextmanager
def tmpfs_node(state):
    with sandbox_node(JEWEL_NODE_STATE_DIR=str(state)) as (process, call, poll):
        try:
            yield call, poll
        finally:
            process.stdin.close()
            try:
                status = process.wait(timeout=7)
            except subprocess.TimeoutExpired:
                process.kill()
                raise
            assert status == 0, status


def job_tmpfs():
    if not __debug__ or os.getuid() == 0 or Path.home() != Path('/home/jewel'):
        raise RuntimeError('requires the unprivileged disposable worker with assertions enabled')

    def expired(signum, frame):
        raise TimeoutError('tmpfs sandbox RPC deadline')

    def start(call, role, peer_dev=-1):
        opened = call('sandbox.open', job_id='tmpfs-' + role.lower(), attempt=1, budget_ms=15000)
        root = Path(opened['path'])
        assert root.parent == state / 'jobs' and root.is_dir() and not root.is_symlink()
        assert (state / 'job-leases' / root.name).is_file()
        argv = ['python3', '-I', '-B', '-S', '-c', TMPFS_PROBE, role, str(os.stat('/tmp').st_dev), str(peer_dev)]
        session = call('sandbox.start', cwd=str(root), argv=argv, timeout_ms=15000)
        return root, session

    with tempfile.TemporaryDirectory() as directory:
        state = Path(directory)
        with tmpfs_node(state) as (call_a, poll_a), tmpfs_node(state) as (call_b, poll_b):
            # Bound blocking RPC reads as well as the node's own command deadlines.
            previous = signal.signal(signal.SIGALRM, expired)
            signal.alarm(20)
            try:
                root_a, a = start(call_a, 'A')
                full = poll_a(a, False)
                assert full['status'] is None and not full['stderr'], full
                marker, dev = full['stdout'].split()
                hold = root_a / 'hold'
                assert marker == 'full' and dev.isdecimal() and hold.is_file(), full
                root_b, b = start(call_b, 'B', dev)
                assert root_a != root_b
                result = poll_b(b, True)
                assert result['status'] == 0 and not result['stderr'], result
                marker, other = result['stdout'].split()
                assert marker == 'isolated' and other.isdecimal() and other != dev, result
                assert call_a('exec.poll', **a)['status'] is None
                hold.unlink()
                result = poll_a(a, True)
                assert result['status'] == 0 and not result['stderr'], result
                assert result['stdout'] == full['stdout'] + 'reused\n', result
            finally:
                signal.alarm(0)
                signal.signal(signal.SIGALRM, previous)
        for root in (root_a, root_b):
            assert not os.path.lexists(root) and not os.path.lexists(state / 'job-leases' / root.name), root
    print('Job tmpfs: 64 MiB cumulative ENOSPC, concurrent isolation, reuse and cleanup OK')


def slot_budget(limit, quota=None):
    with tempfile.TemporaryDirectory() as state, sandbox_node(JEWEL_NODE_STATE_DIR=state) as (process, call, poll):
        jobs = Path(state) / 'jobs'
        leases = Path(state) / 'job-leases'
        params = dict(job_id='slot-budget', attempt=1)
        if limit == 1048576:
            # A rejected open must leave the same channel free for the valid minimum.
            for invalid in (None, -1, 0, 1048575, 2147483649, True, '1048576', 1048576.0, 1048576.5, [], {}):
                call('sandbox.open', reject=True, workspace_limit_bytes=invalid, **params)
                assert not any(jobs.glob('*')) and not any(leases.glob('*')), invalid
        opened = call('sandbox.open', workspace_limit_bytes=limit, **params)
        assert type(opened['workspace_limit_bytes']) is int and opened['workspace_limit_bytes'] == limit, opened
        assert opened['job_deadline'] == opened['job_env_pipe'] == 1
        root = Path(opened['path'])
        lease = leases / root.name
        assert root.parent == jobs and root.is_dir() and lease.is_file()
        sibling = jobs / 'unrelated'
        sibling.mkdir()
        sentinel = sibling / 'keep'
        sentinel.write_bytes(b'keep')

        def step(script):
            session = call('sandbox.start', cwd=str(root), argv=['sh', '-ec', script])
            return poll(session, True)

        # Only two sparse files: no directory charges, even at the exact byte boundary.
        # Keep the explicit 2 GiB success case well below the per-file size limit.
        target = min(limit, 2 * 1048576)
        first = step('truncate -s 524288 a')
        assert first['status'] == 0, first
        second = step(f'test -s a; truncate -s {target - 524288} b; echo ready')
        assert second['status'] == 0 and second['stdout'] == 'ready\n', second
        assert (root / 'a').stat().st_size + (root / 'b').stat().st_size == target
        if quota:
            # Each file still fits alone. Only the combined workspace exceeds the slot by one byte.
            assert target == limit
            fill = 'truncate -s +1 b; echo written'
            if quota == 'running':
                fill += '; sleep 30 & wait'
            out = step(fill)
            assert out['status'] == -2 and out['stdout'] == 'written\n', out
            call('sandbox.start', reject=True, cwd=str(root), argv=['true'])
        process.stdin.close()
        assert process.wait(timeout=7) == 0
        assert not root.exists() and not lease.exists() and sentinel.read_bytes() == b'keep'


def crash_cleanup():
    node = Path.home() / '.jewel/bin/jewel-node'
    with tempfile.TemporaryDirectory() as state:
        env = dict(os.environ, JEWEL_NODE_STATE_DIR=state)

        def collect(params):
            request = dict(id=1, method='workspace.gc', params=params)
            return json.loads(subprocess.check_output([node], env=env, input=json.dumps(request)+'\n',
                                                      text=True, timeout=10))

        with subprocess.Popen([node], env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True) as worker:
            request = dict(id=1, method='sandbox.open', params=dict(job_id='crashed', attempt=1))
            worker.stdin.write(json.dumps(request)+'\n')
            worker.stdin.flush()
            path = Path(json.loads(worker.stdout.readline())['result']['path'])
            marker = Path(state) / 'job-leases' / path.name
            (path / 'data').write_bytes(b'uncommitted')
            sentinel = Path(state) / 'unrelated'
            sentinel.write_bytes(b'keep')
            (path / 'link').symlink_to(sentinel)
            os.utime(marker, (1, 1))
            assert collect({})['result']['removed'] == 0 and path.is_dir()
            worker.kill()
            worker.wait(timeout=5)
        assert path.exists() and 'error' in collect({'path': str(path)})
        assert collect({})['result']['removed'] == 1 and sentinel.read_bytes() == b'keep'
        assert not marker.exists() and not path.exists() and collect({})['result']['removed'] == 0
        # A new node process must resume past a full page of ineligible leases.
        # Use malformed records with real directories; none may be reclaimed.
        for index in range(270):
            name = f'corrupt-{index}-1-1234567890123456789'
            (path.parent / name).mkdir()
            item = marker.parent / name
            item.write_bytes(b'torn')
            os.utime(item, (1, 1))
            if index == 255:
                key = 'user.jewel.lease_scan_v1'
                for cookie in (b'torn', b'x' * 32, (2**63 - 1).to_bytes(8, 'little'), None):
                    if cookie is not None:
                        os.setxattr(marker.parent, key, cookie)
                    result = collect({})['result']
                    assert result['removed'] == 0 and result['errors'] == 256, (cookie, result)
                    assert key not in os.listxattr(marker.parent)
        for expected in (256, 14, 256):
            result = collect({})['result']
            assert result['removed'] == 0 and result['errors'] == expected, result
        assert len(list(path.parent.iterdir())) == len(list(marker.parent.iterdir())) == 270
        # Reopen an existing fallback hint in separate node processes, as on
        # mounts where getxattr reports ENODATA but setxattr is unsupported.
        os.removexattr(marker.parent, key)
        hint = marker.parent / '.jewel-lease-scan-v1'
        header = b'jewel-v1' + marker.parent.stat().st_ino.to_bytes(8, 'little')
        hint.write_bytes(header + (2**63 - 1).to_bytes(8, 'little'))
        hint.chmod(0o600)
        for expected in (256, 14, 256):
            result = collect({})['result']
            assert result['removed'] == 0 and result['errors'] == expected, result
            saved = hint.read_bytes()
            assert len(saved) == 24 and saved[:16] == header and (saved[16:] == bytes(8)) == (expected == 14)
            assert key not in os.listxattr(marker.parent)
        assert len(list(path.parent.iterdir())) == 270
    print('Workspace GC: live cross-process lock, SIGKILL, symlink isolation and repeat sweep OK')
    print('Workspace GC: exact 256-entry page, damaged cursor, cross-process resume and wraparound OK')
    print('Workspace GC: file-backed fallback, stale offset and cross-process wraparound OK')


def agent_channel(cancel):
    home = Path.home()
    node = home / '.jewel/bin/jewel-node'
    job = 'agent-isolation-' + str(os.getpid())
    with tempfile.TemporaryDirectory(dir='/tmp') as runtime, socket.socket() as listener, subprocess.Popen(
            [node], text=True, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
            env=dict(os.environ, TMPDIR=runtime, JEWEL_FIXTURE_MARKER='host-only')) as process:
        def call(method, reject=False, **params):
            process.stdin.write(json.dumps(dict(id=1, method=method, params=params)) + '\n')
            process.stdin.flush()
            reply = json.loads(process.stdout.readline())
            assert ('error' in reply) == reject, (method, reply.get('error'))
            return reply.get('result')

        listener.bind(('127.0.0.1', 0))
        listener.listen()
        listener.settimeout(8)
        params = dict(job_id=job, attempt=1, gateway_port=listener.getsockname()[1])
        call('agent.open', reject=True, **dict(params, gateway_port=0))
        opened = call('agent.open', **params)
        assert opened == {'agent_sandbox': 1, 'planner_harness': 1}
        assert all(type(value) is int for value in opened.values())
        roots = list((home / '.jewel/jobs').glob(job + '-1-*'))
        assert len(roots) == 1
        for method in ['agent.open', 'workspace.open', 'agent.start', 'exec.start', 'exec.spawn',
                       'agent.run', 'agent.materialize', 'sandbox.open', 'agent.checkpoint']:
            call(method, reject=True, argv=['true'], **params)
        task = dict(run_id=job, gateway_token='fixture', model='fixture', profiles=['jewel-native@1'], repeats=1)
        call('bench.run', reject=True, model_url='http://localhost', **task)
        session = call('bench.run', **task)
        with listener.accept()[0] as gateway:
            private, = Path(runtime).glob('jewel-runtime-*')
            assert private.stat().st_mode & 0o777 == 0o700 and (private / 'gateway.sock').is_socket()
            gateway.settimeout(6)
            request = b''
            while b'\r\n\r\n' not in request:
                chunk = gateway.recv(8192)
                assert chunk and len(request) < 32768
                request += chunk
            assert request.startswith(b'POST /chat HTTP/1.1\r\n')
            assert b'x-jewel-gateway-token: fixture\r\n' in request.lower()
            call('exec.cancel', reject=True, session_id='other')
            call('bench.run', reject=True, **task)
            call('agent.checkout', reject=True, branch='main', token='unused', base='0'*40)
            if cancel:
                assert call('exec.cancel', **session)['stopped']
                call('workspace.attach', reject=True, takeover_id='lease', **session)
                call('bench.run', reject=True, **task)
            process.stdin.close()
            assert process.wait(timeout=7) == 0
            while gateway.recv(8192):
                pass
        assert not roots[0].exists()
        assert not private.exists()


if __name__ == '__main__':
    crash_cleanup()
    exercise()
    job_tmpfs()
    exercise(shared_budget=True)
    exercise(quota='running')
    exercise(quota='fast')
    print('Workspace budget: multiple steps, sparse files, process stop, final scan and cleanup OK')
    print('Offline sandbox: clean environment, scoped session, step and shared deadlines, cancel, EOF and cleanup OK')
    agent_channel(True)
    agent_channel(False)
    print('Agent sandbox: fixed gateway, isolated evaluation, channel restrictions, cancel, EOF and cleanup OK')
    slot_budget(1048576)
    slot_budget(2147483648)
    for case in ('running', 'fast'):
        slot_budget(4 * 1048576 // 3, quota=case)
    print('Workspace slot budget: exact byte receipt, shared steps, live stop, final scan and scoped cleanup OK')
