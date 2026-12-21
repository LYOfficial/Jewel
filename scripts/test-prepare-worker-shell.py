# SPDX-License-Identifier: GPL-3.0-or-later
"""Exercise the fixed command with a synthetic filesystem, NSS and apt plan."""
from pathlib import Path
import shutil
import subprocess
import tempfile


SCRIPT = Path(__file__).resolve().parents[1] / 'crates/jewel-ssh/src/prepare-worker.sh'
SH = shutil.which('dash') or 'sh'

# The test never needs root, apt, sudo, a real account, or a Linux host.
FAKES = r'''
uname() { echo Linux; }
flock() { test ! -f busy || return 85; }
stat() {
    case "$2" in
        %u:%a) echo 0:700 ;;
        %a) echo 700 ;;
        %u:%g:%a) echo 998:997:700 ;;
        %u:%g:%a:%h) if test -f badmode; then echo 1:1:666:1; else echo 0:0:644:1; fi ;;
        *) return 1 ;;
    esac
}
id() {
    if test "$#" = 1; then echo 0; return; fi
    test -f account || return 1
    case "$1" in
        -u) echo 998 ;; -g) echo 997 ;; -un|-gn) echo jewel-worker ;;
        -G) if test -f extra; then echo '997 27'; else echo 997; fi ;;
        *) return 1 ;;
    esac
}
getent() {
    case "$1" in
        passwd) test -f account || return 2; cat ./etc/passwd ;;
        group) test -f group || return 2; echo 'jewel-worker:x:997:' ;;
        *) return 1 ;;
    esac
}
fake_useradd() {
    test "$*" = '--system --user-group --no-create-home --home-dir ./var/lib/jewel-worker --shell ./usr/sbin/nologin jewel-worker' || return 1
    test ! -e account && test ! -e group || return 1
    echo 'jewel-worker:x:998:997::./var/lib/jewel-worker:./usr/sbin/nologin' > ./etc/passwd
    echo 'jewel-worker:x:997:' > ./etc/group
    echo 'jewel-worker:!:20000::::::' > ./etc/shadow
    touch account group
}
fake_chown() { :; }
fake_apt() {
    echo PRIVATE
    echo PRIVATE >&2
    test "$DEBIAN_FRONTEND" = noninteractive && test -z "${APT_CONFIG-}" || return 1
    if read -r input; then return 1; fi
    echo call >> calls
    for arg do
        case "$arg" in
            update) return 0 ;;
            DPkg::Pre-Install-Pkgs::=*) guard=${arg#*=} ;;
            install) break ;;
        esac
        shift
    done
    echo "$*" > request
    /bin/sh -c "$guard" < plan || return 1
    test ! -f broken || return 0
    for pkg do
        case "$pkg" in
            bubblewrap) cp tool ./usr/bin/bwrap ;;
            util-linux) cp tool ./usr/bin/prlimit ;;
            git) cp tool ./usr/bin/git ;;
            install) ;;
            *) return 1 ;;
        esac
    done
}
'''


def diagnostics(root):
    script = SCRIPT.with_name('worker-checks.sh').read_text()
    for name in ('bwrap', 'git', 'prlimit', 'python3'):
        script = script.replace(f' /usr/bin/{name}', f' ./{name}')
    script = script.replace('uid=$(id -u)', 'uid=0')
    assert '/etc/os-release' in script
    script = script.replace('/etc/os-release', './os-release')
    bwrap = root / 'bwrap'

    def check(flag, release=b'0', prefix=''):
        result = subprocess.run([SH, '-c', prefix + script], cwd=root, capture_output=True, timeout=6)
        expected = b'1' + flag + b'000' + release + b'\n'
        assert (result.returncode, result.stdout, result.stderr) == (0, expected, b''), (expected, result)

    check(b'0')
    common = 'usage: /usr/bin/bwrap [OPTIONS...] [--] COMMAND [ARGS...]\n    --args FD\n    --tmpfs DEST\n'
    end = '\n    --chmod OCTAL PATH\n'
    for text, code, flag in [('', 0, b'1'), ('--size BYTES', 0, b'1'), (common, 0, b'1'),
                             (common + end, 0, b'2'), (common + '  --size-limit BYTES\n  note --size' + end, 0, b'2'),
                             (common + '  --size' + end, 0, b'1'), (common + '  --size BYTES' + end, 0, b'3'),
                             (common + end + 'OK', 1, b'1'), (common + end, 124, b'1')]:
        bwrap.write_bytes(f'''#!/bin/sh
test "$*" = --help || exit 1
echo PRIVATE >&2
echo '{text}
PRIVATE'
exit {code}
'''.encode())
        bwrap.chmod(0o755)
        check(flag)
    print('Worker checks: missing, inconclusive, unsupported and supported --size; no raw output OK')

    bwrap.unlink()
    release = root / 'os-release'
    ubuntu = b'ID=ubuntu\nVERSION_ID="22.04"\n'
    for data, code in [
        (ubuntu, b'1'),
        (b'VERSION_ID=24.04\nID_LIKE=debian\nID="ubuntu"\n', b'2'),
        (b'ID=debian\nVERSION_ID="12"\n', b'3'),
        (b'# ID=ubuntu\nNAME="$(touch executed)"\nID=debian\nVERSION_ID=12\n', b'3'),
    ]:
        release.write_bytes(data)
        check(b'0', code)
    for data in [
        b'', b'ID=ubuntu\n', b'VERSION_ID=22.04\n',
        b'ID=ubuntu\nVERSION_ID=12\n', b'ID=debian\nVERSION_ID=24.04\n',
        b'ID=ubuntu\nVERSION_ID=26.04\n', b'ID=other\nID_LIKE=ubuntu\nVERSION_ID=22.04\n',
        b'ID=debian\nVERSION_ID=12.0\n', b'ID=ubuntu\nVERSION_ID=22x04\n',
        b'ID="ubuntu\nVERSION_ID=22.04\n', b'ID=ubuntu\nVERSION_ID="22.04" PRIVATE\n',
        b'ID=$(touch executed)\nVERSION_ID=22.04\n', b'ID=ubuntu\nVERSION_ID=22.04\r\n',
        ubuntu + b'ID=ubuntu\n', ubuntu + b'VERSION_ID=24.04\n',
        ubuntu + b'ID=bad=PRIVATE\n', ubuntu + b' VERSION_ID =22.04\n',
    ]:
        release.write_bytes(data)
        check(b'0')
    assert not (root / 'executed').exists()
    release.write_bytes(ubuntu)
    check(b'0', prefix='timeout() { echo 1; echo PRIVATE >&2; return 124; }\n')
    check(b'0', prefix='timeout() { echo PRIVATE; }\n')
    print('Worker checks: exact Ubuntu 22.04/24.04 and Debian 12; unverified releases omitted OK')


def exercise(root):
    script = SCRIPT.read_text()
    for old, new in [
        ('cd /\n', 'cd .\n'), ('/usr/bin/id -u', 'cat login'),
        ('/usr/bin/sudo -n --', 'fake_sudo -n --'), ('useradd ', 'fake_useradd '),
        ('apt-get ', 'fake_apt '), ('chown ', 'fake_chown '),
        ('/etc', './etc'), ('/run', './run'), ('/var', './var'),
        ('/usr/sbin/nologin', './usr/sbin/nologin'), ('/usr/bin/bwrap', './usr/bin/bwrap'),
        ('/usr/bin/prlimit', './usr/bin/prlimit'), ('/usr/bin/git', './usr/bin/git'),
    ]:
        assert old in script, old
        script = script.replace(old, new)
    script = script.replace('umask 077', 'umask 077\n' + FAKES)
    script = script.replace('/usr/bin/timeout -k 5 240 "$@"', 'timed "$@"')
    script = '''timed() {
        if test "$1" = fake_sudo; then test -f granted || return 1; shift 3; fi
        /usr/bin/timeout -k 2 10 "$@"
    }
    ''' + script
    for folder in ['run', 'etc', 'usr/bin', 'usr/sbin', 'var/lib']:
        (root / folder).mkdir(parents=True, exist_ok=True)
    for name in ['tool', 'usr/sbin/nologin']:
        (root / name).write_bytes(b'#!/bin/sh\nexit 1\n')
        (root / name).chmod(0o755)
    release = root / 'etc/os-release'
    marker = root / 'etc/jewel-worker-v1'
    home = root / 'var/lib/jewel-worker'
    login = root / 'login'
    plan = root / 'plan'
    valid = b'VERSION 2\nkey=value\n\ngit - < 1 /archive/git.deb\ngit - < 1 **CONFIGURE**\n'

    def run(expected=0):
        result = subprocess.run([SH, '-c', script], cwd=root, input=b'PRIVATE\n',
                                capture_output=True, timeout=15)
        assert (result.returncode, result.stdout, result.stderr) == (
            expected, b'' if expected else b'ready\n', b''), result.returncode

    login.write_bytes(b'1000\n')
    run(81)
    login.write_bytes(b'0\n')
    release.write_bytes(b'ID=ubuntu\nVERSION_ID="23.04"\n')
    run(82)
    release.write_bytes(b'ID=ubuntu\nVERSION_ID="22.04"\n')
    for name, code in [('busy', 85), ('account', 84), ('group', 84), ('var/lib/jewel-worker', 84),
                       ('etc/jewel-worker-v1', 84)]:
        (root / name).touch()
        run(code)
        (root / name).unlink()
    assert not (root / 'calls').exists()
    for action in [b'lib 1 < 2 /archive/lib.deb', b'lib 1 > - **REMOVE**', b'lib 2 > 1 /lib.deb']:
        plan.write_bytes(valid + action + b'\n')
        run(83)
    plan.write_bytes(valid)
    (root / 'broken').touch()
    run(83)
    assert not (root / 'account').exists()
    (root / 'broken').unlink()
    login.write_bytes(b'1000\n')
    (root / 'granted').touch()
    run()
    assert (root / 'request').read_text().strip() == 'install bubblewrap util-linux git'
    assert not marker.exists() and not home.exists() and not (root / 'account').exists()
    login.write_bytes(b'0\n')
    release.write_bytes(b'ID=debian\nVERSION_ID="12"\n')
    (root / 'usr/bin/git').unlink()
    run()
    assert (root / 'request').read_text().strip() == 'install git'
    assert marker.read_bytes() == b'998:997\n' and home.is_dir()
    release.write_bytes(b'ID=ubuntu\nVERSION_ID="24.04"\n')
    (root / 'calls').unlink()
    run()
    assert not (root / 'calls').exists()
    (root / 'etc/group').write_bytes(b'jewel-worker:x:997:\nalias:x:997:\n')
    run(84)
    (root / 'etc/group').write_bytes(b'jewel-worker:x:997:\n')
    for name in ['extra', 'badmode']:
        (root / name).touch()
        run(84)
        (root / name).unlink()
    for data in [b'998:997', b'998:997\n\n', b'999:997\n', b'998:997\0\n']:
        marker.write_bytes(data)
        run(84)
        assert marker.read_bytes() == data
    marker.unlink()
    run(84)
    print('prepare-worker: platform, lock, apt plan, sudo, account ownership and replay OK')


if __name__ == '__main__':
    with tempfile.TemporaryDirectory() as tmp:
        diagnostics(Path(tmp))
    with tempfile.TemporaryDirectory() as tmp:
        exercise(Path(tmp))
