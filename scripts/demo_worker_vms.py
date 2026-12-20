# SPDX-License-Identifier: GPL-3.0-or-later
"""Three disposable Bookworm workers on a credential-free, KVM-enabled runner."""
from collections.abc import Iterator
from contextlib import ExitStack, contextmanager, suppress
from dataclasses import dataclass, field
import json
import os
from pathlib import Path
import re
import signal
import stat
import subprocess
import sys
from tempfile import TemporaryDirectory
import time


# The pinned Bookworm sudo (1.9.13p3) returns success when root lists a
# user's privileges, even for an empty list. Require its explicit denial.
_NO_SUDO = '''host=$(hostname -s)
test -n "$host"
report=$(LC_ALL=C sudo -n -l -U jewel 2>&1)
test "$report" = "User jewel is not allowed to run sudo on $host."
'''

# Run this in cloud-final so all three guests install packages concurrently.
_PROVISION = r'''set -eu
phase() { echo "$1" > /run/jewel-worker-phase; }
phase platform
. /etc/os-release
test "$ID:$VERSION_ID" = debian:12
phase disk
test "$(blockdev --getsize64 /dev/vda)" = 9663676416
test "$(df -B1 --output=size / | tail -1)" -ge 7516192768
export DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=l
packages() {
    apt-get -qy --no-install-recommends -o DPkg::Lock::Timeout=90 \
        -o Acquire::Retries=3 -o Acquire::http::Timeout=30 \
        -o APT::Update::Error-Mode=any -o APT::Get::Remove=false "$@"
}
phase apt-update
packages update
phase apt-install
packages install ca-certificates curl git python3 bubblewrap util-linux iproute2
phase account
useradd -m -U -s /bin/sh jewel
test "$(id -Gn jewel)" = jewel
phase sudo-policy
''' + _NO_SUDO + '''phase bootstrap-key
install -d -o jewel -g jewel -m 700 /home/jewel/.ssh
install -o jewel -g jewel -m 600 /root/bootstrap.pub /home/jewel/.ssh/authorized_keys
phase sshd
/usr/sbin/sshd -t
systemctl reload ssh
phase complete
'''

_SSHD = '''HostKey /etc/ssh/ssh_host_ed25519_key
HostKeyAlgorithms ssh-ed25519
PermitRootLogin prohibit-password
PasswordAuthentication no
KbdInteractiveAuthentication no
AllowUsers root jewel
AllowAgentForwarding no
AllowTcpForwarding yes
GatewayPorts no
PermitOpen 127.0.0.1:*
PermitListen 127.0.0.1:*
'''

_PROBE = '''set -eu
test "$(id -u)" -ne 0
test "$(id -Gn)" = jewel
test "$HOME" = /home/jewel
test ! -e "$HOME/.jewel/bin/jewel-node"
git --version >/dev/null
test -x /usr/bin/prlimit
command -v flock >/dev/null
python3 -I -c 'import sys; sys.exit(sys.version_info < (3, 11))'
bwrap --unshare-user --unshare-net --ro-bind /usr /usr --ro-bind /lib /lib --ro-bind /lib64 /lib64 --chdir / /usr/bin/true
cat /proc/sys/kernel/random/boot_id
'''

_CLEAN = '''from pathlib import Path
import time
root = Path('/home/jewel/.jewel')
paths = [root / name for name in ('jobs', 'job-leases')]
deadline = time.monotonic() + 8
while True:
    if root.is_symlink() or any(p.is_symlink() for p in paths):
        raise SystemExit(1)
    if not any(any(p.iterdir()) for p in paths):
        break
    if time.monotonic() >= deadline:
        raise SystemExit(1)
    time.sleep(.1)
print(Path('/proc/sys/kernel/random/boot_id').read_text().strip())
'''


def _env(folder):
    return dict(PATH='/usr/sbin:/usr/bin:/sbin:/bin', LC_ALL='C', HOME=str(folder), TMPDIR=str(folder),
                RUNNER_TRACKING_ID=os.environ.get('RUNNER_TRACKING_ID', ''))


def _run(folder, *args, timeout=30, data='', retry=False):
    # Suppress tool diagnostics, including any cloud-init output. A separate
    # session lets us stop cloud-localds and its helpers together on timeout.
    proc = subprocess.Popen(args, cwd=folder, env=_env(folder), start_new_session=True,
                            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    try:
        output, _ = proc.communicate(data.encode(), timeout=timeout)
        if proc.returncode == 0:
            return output.decode('ascii', errors='replace').strip()
    except subprocess.TimeoutExpired:
        pass
    finally:
        if proc.returncode is None:
            with suppress(ProcessLookupError):
                os.killpg(proc.pid, signal.SIGKILL)
            proc.communicate()
    if not retry:
        print(f'Worker setup failed: {folder.name} {args[0]} status={proc.returncode}', file=sys.stderr)
        raise RuntimeError(f'{folder.name}: {args[0]} failed or timed out')
    return None


def _seed(folder, image):
    _run(folder, 'qemu-img', 'create', '-q', '-f', 'qcow2', '-F', 'qcow2', '-b', str(image), 'disk.qcow2', '9G')
    for name in ('host', 'admin', 'bootstrap'):
        _run(folder, 'ssh-keygen', '-q', '-t', 'ed25519', '-N', '', '-C', name, '-f', name)
    public = (folder / 'host.pub').read_text().strip()
    (folder / 'known_hosts').write_text(f'jewel-guest {public}\n')
    config = {
        'users': [], 'disable_root': False, 'ssh_pwauth': False, 'manage_etc_hosts': True,
        'allow_public_ssh_keys': False,
        'ssh_authorized_keys': ['restrict ' + (folder / 'admin.pub').read_text().strip()],
        'ssh_keys': {'ed25519_public': public, 'ed25519_private': (folder / 'host').read_text()},
        'growpart': {'mode': 'auto', 'devices': ['/']}, 'resize_rootfs': True,
        'write_files': [
            {'path': '/root/bootstrap.pub', 'content': (folder / 'bootstrap.pub').read_text()},
            {'path': '/etc/ssh/sshd_config.d/00-jewel.conf', 'content': _SSHD},
        ],
        'runcmd': [_PROVISION],
    }
    (folder / 'user-data').write_text('#cloud-config\n' + json.dumps(config) + '\n')
    (folder / 'meta-data').write_text(f'instance-id: {folder.name}\nlocal-hostname: jewel-{folder.name}\n')
    _run(folder, 'cloud-localds', 'seed.img', 'user-data', 'meta-data')
    pin = _run(folder, 'ssh-keygen', '-E', 'sha256', '-lf', 'host.pub').split()[1]
    if not re.fullmatch(r'SHA256:[A-Za-z0-9+/]{43}', pin):
        raise RuntimeError('Invalid guest host fingerprint')
    return pin


def _boot(folder, host):
    # Default SLIRP maps guest 10.0.2.2 to the runner's loopback Git listener.
    return subprocess.Popen([
        'qemu-system-x86_64', '-accel', 'kvm', '-cpu', 'host', '-smp', '1', '-m', '1152M',
        '-no-reboot', '-nodefaults', '-no-user-config', '-display', 'none', '-serial', 'null',
        '-monitor', 'none', '-device', 'virtio-rng-pci',
        '-drive', 'file=disk.qcow2,if=virtio,format=qcow2,discard=unmap',
        '-drive', 'file=seed.img,if=virtio,format=raw,readonly=on',
        '-nic', f'user,model=virtio-net-pci,ipv6=off,hostfwd=tcp:{host}:0-:22',
    ], cwd=folder, env=_env(folder), stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def _stop(vm):
    if vm.poll() is None:
        vm.terminate()
        try:
            vm.wait(timeout=2)
        except subprocess.TimeoutExpired:
            vm.kill()
            vm.wait(timeout=3)


def _port(folder, vm, host):
    deadline = time.monotonic() + 30
    while vm.poll() is None and time.monotonic() < deadline:
        # QEMU binds port 0 itself. Check every TCP listener attributed to this PID.
        lines = _run(folder, 'ss', '-H', '-4', '-ltnp', timeout=5).splitlines()
        sockets = [line.split()[3] for line in lines if f'pid={vm.pid},' in line]
        if sockets:
            if len(sockets) != 1 or not sockets[0].startswith(host + ':'):
                raise RuntimeError('Unexpected QEMU listener')
            port = int(sockets[0].split(':')[1])
            if 0 < port <= 65535:
                return port
        time.sleep(.2)
    raise RuntimeError(f'{folder.name}: missing QEMU loopback listener')


def _ssh(folder, host, port, command, *, user='root', **options):
    identity = 'admin' if user == 'root' else 'bootstrap'
    return _run(folder, 'ssh', '-F', '/dev/null', '-T', '-i', identity, '-p', str(port),
                '-oBatchMode=yes', '-oIdentitiesOnly=yes', '-oPreferredAuthentications=publickey',
                '-oIdentityAgent=none', '-oForwardAgent=no', '-oClearAllForwardings=yes',
                '-oHostKeyAlgorithms=ssh-ed25519', '-oHostKeyAlias=jewel-guest', '-oStrictHostKeyChecking=yes',
                '-oUserKnownHostsFile=known_hosts', '-oGlobalKnownHostsFile=/dev/null', '-oConnectTimeout=5',
                '-oServerAliveInterval=15', '-oServerAliveCountMax=4', f'{user}@{host}', command, **options)


@dataclass(frozen=True)
class Worker:
    host: str
    port: int
    pin: str
    key: str = field(repr=False)
    boot_id: str
    _folder: Path = field(repr=False)

    def check_clean(self) -> None:
        observed = _ssh(self._folder, self.host, self.port, 'python3 -I -S -', data=_CLEAN, timeout=20)
        if observed != self.boot_id:
            raise RuntimeError('Worker boot ID changed')


def _wait_ssh(folder, vm, host, port, deadline):
    while vm.poll() is None and time.monotonic() < deadline:
        if _ssh(folder, host, port, 'true', retry=True, timeout=10) is not None:
            return
        time.sleep(2)
    raise RuntimeError(f'{folder.name}: pinned SSH unavailable')


def _ready(folder, host, port, pin, deadline):
    # Never forward guest logs, command output or arbitrary marker contents.
    phase = _ssh(folder, host, port, 'cloud-init status --wait >/dev/null || printf "failed:"; '
                 'cat /run/jewel-worker-phase || echo missing', timeout=max(1, deadline - time.monotonic()))
    if phase != 'complete':
        stage = phase.removeprefix('failed:')
        if stage not in ('platform', 'disk', 'apt-update', 'apt-install', 'account', 'sudo-policy',
                         'bootstrap-key', 'sshd'):
            stage = 'cloud-init'
        print(f'Worker setup failed: {folder.name} phase={stage}', file=sys.stderr)
        raise RuntimeError('Worker provisioning failed')
    observed = _ssh(folder, host, port, 'ssh-keygen -E sha256 -lf /etc/ssh/ssh_host_ed25519_key.pub')
    if observed.split()[1:2] != [pin]:
        raise RuntimeError('Unexpected worker host key')
    boot_id = _ssh(folder, host, port, 'sh -s', user='jewel', data=_PROBE)
    if not re.fullmatch('[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}', boot_id):
        raise RuntimeError('Invalid worker boot ID')
    return Worker(host, port, pin, (folder / 'bootstrap').read_text(), boot_id, folder)


def _cancel(signum, frame):
    raise SystemExit(128 + signum)


@contextmanager
def workers(image: Path, root: Path) -> Iterator[list[Worker]]:
    """Use a verified base image and an empty private directory; yield ordinary1, ordinary2, trusted."""
    kvm = Path('/dev/kvm')
    if os.geteuid() == 0 or not kvm.is_char_device() or not os.access(kvm, os.R_OK | os.W_OK):
        raise RuntimeError('Expected a non-root runner with KVM access')
    meta = root.lstat()
    if (not stat.S_ISDIR(meta.st_mode) or stat.S_IMODE(meta.st_mode) != 0o700
            or meta.st_uid != os.geteuid() or any(root.iterdir())):
        raise RuntimeError('Expected an empty private worker directory')
    if image.is_symlink() or not image.is_file() or not image.stat().st_size:
        raise RuntimeError('Missing verified base image')
    image = image.resolve(strict=True)
    with ExitStack() as stack:
        for sig in (signal.SIGHUP, signal.SIGTERM):
            if signal.getsignal(sig) == signal.SIG_DFL:
                previous = signal.signal(sig, _cancel)
                stack.callback(signal.signal, sig, previous)
        work = Path(stack.enter_context(TemporaryDirectory(dir=root.resolve())))
        guests = []
        for index, name in enumerate(('ordinary1', 'ordinary2', 'trusted'), 2):
            folder = work / name
            folder.mkdir(mode=0o700)
            pin = _seed(folder, image)
            host = f'127.0.0.{index}'
            vm = _boot(folder, host)
            stack.callback(_stop, vm)
            guests.append((folder, vm, host, pin))
        start = time.monotonic()
        endpoints = []
        for folder, vm, host, pin in guests:
            port = _port(folder, vm, host)
            _wait_ssh(folder, vm, host, port, start + 180)
            endpoints.append((folder, host, port, pin))
        nodes = [_ready(*endpoint, start + 600) for endpoint in endpoints]
        if any(vm.poll() is not None for _, vm, _, _ in guests):
            raise RuntimeError('QEMU exited during provisioning')
        if len({w.boot_id for w in nodes}) != 3 or len({w.pin for w in nodes}) != 3 or len({w.key for w in nodes}) != 3:
            raise RuntimeError('Duplicate worker identity')
        yield nodes
