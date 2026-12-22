# SPDX-License-Identifier: GPL-3.0-or-later
"""Independent checks over the disposable Ubuntu guest's pinned admin channel."""
import re
from textwrap import indent

from demo_worker_vms import _PREPARED


_RELEASES = {'native-jammy': ('22.04', 'jammy', 10), 'native-noble': ('24.04', 'noble', 12)}
_BOOT = re.compile('[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}')
_POLICY_STAGES = (
    'rpc-policy', 'rpc-affinity', 'rpc-trace-setup', 'rpc-reply', 'rpc-trace-count', 'rpc-trace-exec',
    'rpc-trace-fork', 'rpc-trace-threads', 'rpc-trace-launch', 'rpc-trace-child', 'rpc-trace-cleanup',
    'rpc-audit', 'rpc-transition', 'rpc-capability',
    'reproduce-policy', 'reproduce-affinity', 'reproduce-exit', 'reproduce-pid', 'reproduce-audit',
    'reproduce-transition', 'reproduce-capability', 'reproduce-stderr', 'reproduce-mismatch',
)

# All child diagnostics, RPCs and kernel records stay on the guest. The only
# stdout records are the boot ID and fixed outcome, or a single failure stage.
_COMMON = r'''from pathlib import Path
import os, platform, stat, sys

if not __debug__:
    raise SystemExit(1)
with open(os.devnull, 'wb') as null:
    os.dup2(null.fileno(), 2)
assert os.getuid() == os.geteuid() == 0 and platform.machine() == 'x86_64'
release = platform.freedesktop_os_release()
assert (release['ID'], release['VERSION_ID'], release['VERSION_CODENAME']) == ('ubuntu', version, codename)
assert sys.version_info[:2] == (3, minor)
boot = Path('/proc/sys/kernel/random/boot_id')
home = Path('/var/lib/jewel-worker')
admin = Path('/root/.jewel')
node = admin / 'bin/jewel-node'
bwrap = Path('/usr/bin/bwrap')

def protected(path, kind):
    meta = path.lstat()
    assert kind(meta.st_mode) and meta.st_uid == 0 and not meta.st_mode & 0o6022

for parent in ('/root', '/etc', '/var', '/var/lib', '/usr', '/usr/bin'):
    protected(Path(parent), stat.S_ISDIR)
for tool in ('/usr/bin/git', '/usr/bin/prlimit'):
    protected(Path(tool), stat.S_ISREG)
    assert os.access(tool, os.X_OK)

def listener_affinity(before, after):
    # Only on the disposable Noble guest. New SSH sessions inherit the
    # listener's affinity. Reserve two CPUs for separate per-CPU audit caches.
    import subprocess
    pid = int(subprocess.check_output(['/usr/bin/systemctl', 'show', '-p', 'MainPID', '--value', 'ssh.service'], timeout=3))
    assert pid > 1 and os.path.samefile(f'/proc/{pid}/exe', '/usr/sbin/sshd')
    assert os.sched_getaffinity(pid) == before
    os.sched_setaffinity(pid, after)
    assert os.sched_getaffinity(pid) == after
'''

_BASELINE = r'''import grp, pwd, shutil

for lookup in (pwd.getpwnam, grp.getgrnam):
    try:
        lookup('jewel-worker')
    except KeyError:
        continue
    raise SystemExit(1)
assert shutil.which('bwrap') is None
assert not any(os.path.lexists(p) for p in (bwrap, home, '/etc/jewel-worker-v1', admin))
if codename == 'noble':
    listener_affinity({0, 1, 2}, {0})
print(boot.read_text().strip())
'''

_BEFORE = r'''assert boot.read_text().strip() == expected
if codename == 'noble':
    listener_affinity({0}, {0, 1, 2})
    assert os.sched_getaffinity(0) == {0}
    os.sched_setaffinity(0, {0, 1, 2})
    assert os.sched_getaffinity(0) == {0, 1, 2}
stage = 'identity'
protected(admin, stat.S_ISDIR)
protected(node.parent, stat.S_ISDIR)
protected(node, stat.S_ISREG)
protected(bwrap, stat.S_ISREG)
assert stat.S_ISDIR(home.lstat().st_mode)
'''

_CHECKS = r'''import hashlib, re, signal, time

def worker_path(path, mode):
    meta = path.lstat()
    assert (meta.st_uid, meta.st_gid, meta.st_mode) == (uid, gid, mode)

def clean():
    worker_path(home, 0o40700)
    worker_path(state, 0o40700)
    for name in ('jobs', 'job-leases'):
        assert not os.path.lexists(admin / name)
        directory = state / name
        if os.path.lexists(directory):
            worker_path(directory, 0o40700)
            assert not any(directory.iterdir())
    assert not any(p.is_symlink() or p.name.startswith('.tmp') for p in state.iterdir())

stage = 'sandbox'
clean()
help_text = subprocess.check_output([bwrap, '--help'], timeout=3, env={'LC_ALL': 'C'})
options = {line.split()[0] for line in help_text.splitlines() if line.strip()}
assert {b'--args', b'--tmpfs'} <= options
assert (b'--size' in options) == (codename == 'noble')

def timeout(*_):
    raise TimeoutError

signal.signal(signal.SIGALRM, timeout)

def rpc(method, reject=False, *, until=None, **params):
    global sequence
    sequence += 1
    remaining = 5 if until is None else until - time.monotonic()
    assert remaining > 0
    signal.setitimer(signal.ITIMER_REAL, remaining)
    try:
        worker.stdin.write(json.dumps(dict(id=sequence, method=method, params=params)) + '\n')
        worker.stdin.flush()
        line = worker.stdout.readline(16384)
        assert line.endswith('\n')
        reply = json.loads(line)
    except TimeoutError:
        worker.kill()
        raise
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
    assert type(reply['id']) is int and reply['id'] == sequence
    if reject:
        assert type(reply['error']['code']) is int
        assert reply == dict(id=sequence, error=dict(code=-32602, message='job sandbox unavailable'))
        return
    assert set(reply) == {'id', 'result'}
    return reply['result']
'''

# Read only new kernel records, never the journal history or other guests'
# logs. Ubuntu may deny creation outright, or transition the caller to the
# restricted profile and deny a capability inside the new namespace.
_APPARMOR = r'''def probe_ids(parent, info):
    # Before clone failure there is no child. After clone the launcher writes
    # --info-fd before releasing its child to set up the sandbox mounts.
    assert type(parent) is int and parent > 1 and type(info) is bytes and len(info) <= 4096
    if not info:
        return parent, None
    def unique(pairs):
        assert len(dict(pairs)) == len(pairs)
        return dict(pairs)
    data = json.loads(info.decode('ascii'), object_pairs_hook=unique)
    assert type(data) is dict and 'child-pid' in data
    assert all(type(value) is int and value > 0 for value in data.values())
    pid = data['child-pid']
    assert 1 < pid < 2**31 and pid != parent
    return parent, pid

def trace_ids(trace, leader, threads, after):
    global stage
    # The instance counter orders events across CPUs. prlimit and sh exec
    # in place. Use fork records for ancestry, never adjacent PID numbers.
    stage = 'rpc-trace-count'
    (entries, written), = re.findall(rb'^# entries-in-buffer/entries-written: (\d+)/(\d+) ', trace, re.M)
    assert entries == written
    assert b'LOST' not in trace and trace.endswith(b'\n')
    rows = [row for row in trace.splitlines() if row.strip() and not row.startswith(b'#')]
    assert len(rows) == int(entries)
    events = []
    for row in rows:
        event = re.fullmatch(rb'.+?: sched_process_(fork|exec): (.+)', row)
        assert event and row.count(b' sched_process_') == 1
        events.append(event.groups())
    stage = 'rpc-trace-threads'
    assert leader in threads and threads <= after
    assert all(type(t) is int and 1 < t < 2**31 for t in after)
    stage = 'rpc-trace-exec'
    launches = []
    for kind, data in events:
        if kind == b'exec':
            launch = re.fullmatch(rb'filename=(\S+) pid=([1-9]\d*) old_pid=([1-9]\d*)', data)
            assert launch and launch[2] == launch[3]
            launches.append((launch[1], int(launch[2])))
    assert len(launches) == 3
    pid = launches[0][1]
    assert 1 < pid < 2**31 and pid not in after
    assert launches == [(exe, pid) for exe in (b'/usr/bin/prlimit', b'/bin/sh', b'/usr/bin/bwrap')]
    # sched_process_fork also reports threads. Tokio can grow its blocking
    # pool for stdio during this RPC. Require independent evidence from the
    # live worker's task directory for every such event, in creation order.
    known = set(threads)
    launched = False
    executions = 0
    child = None
    for kind, data in events:
        if kind == b'exec':
            stage = 'rpc-trace-launch'
            assert launched and child is None
            executions += 1
            continue
        stage = 'rpc-trace-fork'
        fork = re.fullmatch(rb'comm=(\S+) pid=([1-9]\d*) child_comm=(\S+) child_pid=([1-9]\d*)', data)
        assert fork and fork[1] == fork[3]
        parent, dest = int(fork[2]), int(fork[4])
        assert 1 < dest < 2**31 and dest not in known
        if dest in after:
            stage = 'rpc-trace-threads'
            assert parent in known
            known.add(dest)
        elif dest == pid:
            # The root future on the main thread spawns prlimit directly.
            stage = 'rpc-trace-launch'
            assert parent == leader and not launched
            launched = True
        else:
            stage = 'rpc-trace-child'
            assert executions == 3 and child is None and parent == pid and fork[1] == b'bwrap'
            child = dest
    stage = 'rpc-trace-threads'
    assert known == after
    return pid, child

def rpc_ids():
    global stage
    # A separate instance scoped to this guest worker's threads and children.
    # No argv, environment, application data or raw trace leaves the VM.
    stage = 'rpc-affinity'
    tasks = Path(f'/proc/{worker.pid}/task')
    threads = {int(t.name) for t in tasks.iterdir()}
    assert worker.pid in threads
    assert all(os.sched_getaffinity(t) == {1} for t in threads)
    stage = 'rpc-trace-setup'
    instance = Path('/sys/kernel/tracing/instances') / ('jewel-' + os.urandom(8).hex())
    instance.mkdir()
    try:
        switch = instance / 'tracing_on'
        switch.write_text('0\n')
        (instance / 'trace_clock').write_text('counter\n')
        (instance / 'set_event_pid').write_text(' '.join(map(str, sorted(threads))) + '\n')
        (instance / 'options/event-fork').write_text('1\n')
        for event in ('sched_process_fork', 'sched_process_exec'):
            (instance / 'events/sched' / event / 'enable').write_text('1\n')
        assert threads == {int(t.name) for t in tasks.iterdir()}
        switch.write_text('1\n')
        try:
            stage = 'rpc-reply'
            rpc('sandbox.open', reject=True, **params)
        finally:
            switch.write_text('0\n')
        stage = 'rpc-trace-threads'
        after = {int(t.name) for t in tasks.iterdir()}
        assert worker.poll() is None and all(os.sched_getaffinity(t) == {1} for t in after)
        return trace_ids((instance / 'trace').read_bytes(), worker.pid, threads, after), None
    finally:
        try:
            instance.rmdir()
        except OSError:
            stage = 'rpc-trace-cleanup'
            raise

def audit_fields(message):
    if not re.match(rb'audit: type=1400 audit\(\d+\.\d+:\d+\): ', message):
        return None
    fields = {}
    for word in message.partition(b'\n')[0].split():
        key, eq, value = word.partition(b'=')
        if eq:
            if key in fields:
                return None
            fields[key] = value
    pid = fields.get(b'pid', b'')
    if fields.get(b'comm') != b'"bwrap"' or not re.fullmatch(rb'[1-9][0-9]{0,9}', pid):
        return None
    return fields

def namespace_request(fields, parent):
    return (fields.get(b'operation') == b'"userns_create"' and fields.get(b'class') == b'"namespace"'
            and fields.get(b'profile') == b'"unconfined"' and fields.get(b'requested') == b'"userns_create"'
            and fields.get(b'target') == b'"unprivileged_userns"' and int(fields[b'pid']) == parent)

def denial_reason(message, ids):
    fields = audit_fields(message)
    if not ids or not fields or fields.get(b'apparmor') != b'"DENIED"':
        return None
    parent, child = ids
    if (child is None and namespace_request(fields, parent) and fields.get(b'denied') == b'"userns_create"'
            and fields.get(b'error') == b'-13'):
        return 'userns_create'
    if (fields.get(b'operation') == b'"capable"' and fields.get(b'class') == b'"cap"'
            and fields.get(b'profile') == b'"unprivileged_userns"' and int(fields[b'pid']) == child):
        pair = fields.get(b'capability'), fields.get(b'capname')
        return {(b'12', b'"net_admin"'): 'net_admin', (b'21', b'"sys_admin"'): 'sys_admin'}.get(pair)
    return None

def stage_matches(reason, err):
    stages = {'userns_create': rb'Creating new namespace failed',
              'net_admin': rb'loopback: Failed RTM_NEW(?:ADDR|LINK)',
              'sys_admin': rb'(?:setting up [ug]id map|Failed to make / slave|Failed to mount tmpfs)'}
    return reason in stages and re.fullmatch(b'bwrap: ' + stages[reason] + rb': (?:Permission denied|Operation not permitted)\n', err) is not None

def denial(probe):
    global stage
    phase = 'rpc' if probe is rpc_ids else 'reproduce'
    assert os.path.samefile('/proc/self/ns/pid', '/proc/1/ns/pid')
    assert Path('/sys/module/apparmor/parameters/enabled').read_text().strip() == 'Y'
    assert Path('/proc/sys/kernel/apparmor_restrict_unprivileged_userns').read_text().strip() == '1'
    fd = os.open('/dev/kmsg', os.O_RDONLY | os.O_NONBLOCK)
    try:
        os.lseek(fd, 0, os.SEEK_END)
        ids, err = probe()
        stage = phase + '-audit'
        transitioned = False
        deadline = time.monotonic() + 2
        while time.monotonic() < deadline:
            try:
                record = os.read(fd, 65536)
            except BlockingIOError:
                time.sleep(.03)
                continue
            header, _, message = record.partition(b';')
            if not re.fullmatch(rb'[0-7],\d+,\d+,-(?:,[^;]+)?', header) or not message.endswith(b'\n'):
                continue
            fields = audit_fields(message)
            if fields and fields.get(b'apparmor') == b'"AUDIT"' and namespace_request(fields, ids[0]):
                transitioned = True
                stage = phase + '-capability'
            reason = denial_reason(message, ids)
            if reason:
                stage = phase + '-transition'
                assert transitioned == (ids[1] is not None)
                if err is not None:
                    stage = 'reproduce-stderr'
                    assert stage_matches(reason, err)
                return reason
        raise SystemExit(1)
    finally:
        os.close(fd)

def reproduce():
    global stage
    stage = 'reproduce-affinity'
    os.sched_setaffinity(0, {2})
    assert os.sched_getaffinity(0) == {2}
    stage = 'reproduce-exit'
    # setpriv execs bwrap in place with the same credentials and no-new-privs.
    args = ['/usr/bin/setpriv', '--no-new-privs', '--clear-groups', '--reuid', str(uid), '--regid', str(gid),
            bwrap, '--info-fd', '1', '--unshare-user', '--uid', '65534', '--gid', '65534', '--unshare-pid',
            '--unshare-net', '--unshare-ipc', '--unshare-uts', '--cap-drop', 'ALL', '--die-with-parent',
            '--new-session', '--clearenv', '--ro-bind', '/usr', '/usr', '--ro-bind', '/lib', '/lib',
            '--ro-bind', '/lib64', '/lib64', '--chdir', '/', '--', '/usr/bin/true']
    with subprocess.Popen(args, cwd=home, env={'LC_ALL': 'C'}, stdin=subprocess.DEVNULL,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        try:
            out, err = child.communicate(timeout=4)
        except subprocess.TimeoutExpired:
            child.kill()
            raise
        assert child.returncode == 1 and err.startswith(b'bwrap: ')
        stage = 'reproduce-pid'
        return probe_ids(child.pid, out), err
'''

_JOB = r'''import errno, hashlib, os, subprocess, sys, time
if not __debug__:
    raise SystemExit(1)
assert os.getresuid() == os.getresgid() == (65534,) * 3
assert os.getcwd() == '/work' and sys.stdin.read() == ''
assert os.environ['JEWEL_JOB_ATTEMPT'] == '1' and os.environ['EMPTY'] == ''
fs = os.statvfs('/tmp')
assert fs.f_blocks == fs.f_bavail and fs.f_blocks * fs.f_frsize == 64 * 1024**2
assert subprocess.check_output(['/usr/bin/stat', '-f', '-c', '%T', '/tmp']) == b'tmpfs\n'
assert os.path.ismount('/tmp') and not os.listdir('/tmp')
device = os.stat('/tmp').st_dev
assert device != os.stat('/work').st_dev and not os.path.exists('/proc')
assert f'{os.major(device)}:{os.minor(device)}' not in os.environ['GUEST_DEVICES'].split()
# Two unlinked files, each smaller than the per-file limit. Never grow the
# writes beyond the expected filesystem capacity and one additional page.
def scratch(name):
    f = open('/tmp/' + name, 'xb', buffering=0)
    os.unlink(f.name)
    return f

chunk = b'x' * 1024**2
with scratch('second') as second:
    with scratch('first') as first:
        for target in (first, second):
            for _ in range(32):
                written = target.write(chunk)
                assert written == len(chunk)
        assert os.statvfs('/tmp').f_bavail == 0
        try:
            second.write(chunk[:fs.f_frsize])
        except OSError as error:
            assert error.errno == errno.ENOSPC
        else:
            raise AssertionError('tmpfs limit not enforced')
    written = second.write(chunk)
    assert written == len(chunk)
assert os.statvfs('/tmp').f_bavail == fs.f_blocks and not os.listdir('/tmp')
# Keep bwrap alive until the guest has inspected this invocation. The node
# also enforces the step timeout if the verifier disappears.
os.close(os.open('/work/hold', os.O_CREAT | os.O_EXCL | os.O_WRONLY, 0o600))
print(hashlib.sha256(os.environb[b'DATA']).hexdigest(), flush=True)
deadline = time.monotonic() + 6
while os.path.lexists('/work/hold'):
    assert time.monotonic() < deadline
    time.sleep(.03)
'''

_READY = r'''def check_argv(secret, root):
    found = False
    for path in Path('/proc').glob('[0-9]*/cmdline'):
        try:
            argv = path.read_bytes()
        except (FileNotFoundError, ProcessLookupError):
            continue
        assert secret not in argv
        args = argv.split(b'\0')
        if args[0] == b'/usr/bin/bwrap' and os.fsencode(root) in args:
            assert b'\0--args\x003\0' in argv and b'\0--size\x0067108864\0--tmpfs\0/tmp\0' in argv
            found = True
    assert found

def execute(opened):
    root = Path(opened['path'])
    assert root.parent == state / 'jobs' and re.fullmatch('native-1-[0-9]+', root.name)
    for feature in ('job_deadline', 'job_env_pipe'):
        assert type(opened[feature]) is int and opened[feature] == 1
    worker_path(root.parent, 0o40700)
    worker_path(root, 0o40700)
    worker_path(state / 'job-leases', 0o40700)
    worker_path(state / 'job-leases' / root.name, 0o100600)
    secret = '--bind $HOME "literal";\n' + os.urandom(32).hex()
    expected_output = hashlib.sha256(secret.encode()).hexdigest() + '\n'
    devices = {line.split()[2] for line in Path('/proc/self/mountinfo').read_text().splitlines()}
    tmp = os.stat('/tmp').st_dev
    assert f'{os.major(tmp)}:{os.minor(tmp)}' in devices
    session = rpc('sandbox.start', cwd=str(root), timeout_ms=8000,
                  argv=['/usr/bin/python3', '-I', '-B', '-S', '-c', job],
                  env={'DATA': secret, 'EMPTY': '', 'GUEST_DEVICES': ' '.join(sorted(devices))})
    assert set(session) == {'session_id'} and session['session_id']
    inspected = False
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        result = rpc('exec.poll', until=deadline, **session)
        assert result['session_id'] == session['session_id'] and result['stderr'] == ''
        if result['status'] is not None:
            assert type(result['status']) is int and result['status'] == 0
            assert inspected and result['stdout'] == expected_output
            return
        if not inspected and result['stdout'] == expected_output:
            hold = root / 'hold'
            worker_path(hold, 0o100600)
            check_argv(secret.encode(), root)
            hold.unlink()
            inspected = True
        time.sleep(.03)
    raise SystemExit(1)
'''

_VERIFY = r'''sequence = 0
if codename == 'noble' and not ready:
    stage = 'rpc-policy'
    # Let the earlier parallel node.info probes leave printk's rate window.
    # Never change sysctls, replay a failed operation or reuse a past denial.
    interval = int(Path('/proc/sys/kernel/printk_ratelimit').read_text())
    assert 0 <= interval <= 10
    time.sleep(interval + .25)
    stage = 'rpc-affinity'
    os.sched_setaffinity(0, {1})
    assert os.sched_getaffinity(0) == {1}
stage = 'identity'
with subprocess.Popen([node, 'worker'], stdin=-1, stdout=-1, text=True) as worker:
    assert rpc('worker.identity')['unprivileged'] is True
    stage = 'sandbox'
    params = dict(job_id='native', attempt=1, budget_ms=15000)
    if ready:
        execute(rpc('sandbox.open', **params))
        outcome = 'ready'
    elif codename == 'jammy':
        rpc('sandbox.open', reject=True, **params)
        outcome = 'size-missing'
    else:
        stage = 'rpc-policy'
        reason = denial(rpc_ids)
        stage = 'reproduce-policy'
        time.sleep(interval + .25)
        independent = denial(reproduce)
        stage = 'reproduce-mismatch'
        assert independent == reason
        outcome = 'apparmor-denied'
    stage = 'cleanup'
    worker.stdin.close()
    assert worker.wait(timeout=6) == 0 and not worker.stdout.read(1)
clean()
assert boot.read_text().strip() == expected
print(outcome)
'''


def _source(suite):
    if type(suite) is not str or suite not in _RELEASES:
        raise ValueError('Invalid native worker suite')
    return f'version, codename, minor = {_RELEASES[suite]!r}\n' + _COMMON


class GuestFailure(RuntimeError):
    def __init__(self, stage):
        self.stage = stage
        super().__init__('Native worker check failed: ' + stage)


def _run(ssh, source, stages):
    # _PREPARED prints the boot ID before the remaining checks. Buffer the
    # success records until every check passes, including worker shutdown.
    program = '''import contextlib, io
stage = 'baseline'
try:
    with contextlib.redirect_stdout(io.StringIO()) as records:
''' + indent(source, '        ') + '''except (Exception, SystemExit):
    print('failed:' + stage)
    raise SystemExit(87) from None
print(records.getvalue(), end='')
'''
    try:
        result = ssh(program)
    except Exception:
        raise RuntimeError('Native worker check failed') from None
    if type(result) is not str:
        raise RuntimeError('Invalid native worker response')
    for stage in stages:
        if result == 'failed:' + stage:
            raise GuestFailure(stage)
    return result


def baseline(suite, ssh) -> str:
    boot_id = _run(ssh, _source(suite) + _BASELINE, ('baseline',))
    if not _BOOT.fullmatch(boot_id):
        raise RuntimeError('Invalid native worker boot ID')
    return boot_id


def verify(suite, ssh, boot_id, ready) -> str:
    source = _source(suite)
    if type(boot_id) is not str or not _BOOT.fullmatch(boot_id):
        raise ValueError('Invalid native worker boot ID')
    if type(ready) is not bool or (ready and suite == 'native-jammy'):
        raise ValueError('Unexpected native worker readiness')
    source += f'expected = {boot_id!r}\nready = {ready!r}\n' + _BEFORE + _PREPARED + _CHECKS
    stages = ('baseline', 'identity', 'sandbox', 'cleanup')
    if ready:
        source += f'job = {_JOB!r}\n' + _READY
        outcome = 'ready'
    elif suite == 'native-noble':
        source += _APPARMOR
        stages += _POLICY_STAGES
        outcome = 'apparmor-denied'
    else:
        outcome = 'size-missing'
    if _run(ssh, source + _VERIFY, stages) != f'{boot_id}\n{outcome}':
        raise RuntimeError('Unexpected native worker verification result')
    return outcome
