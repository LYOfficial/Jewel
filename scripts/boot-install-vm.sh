#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# One ephemeral GitHub-hosted ubuntu-24.04 runner per suite.
set +x
set -euo pipefail
umask 077
ulimit -c 0

if [[ ${2:-} != /* ]] || ! { [[ $# == 2 && $1 == workers ]] ||
    [[ $# == 3 && $1 =~ ^native-(jammy|noble)$ && $3 =~ ^[0-9a-f]{64}$ ]] ||
    [[ $# == 4 && $1 =~ ^(jammy|noble|bookworm)$ && $3 =~ ^[0-9a-f]{64}$ && $4 =~ ^[0-9a-f]{64}$ ]]; }; then
  echo 'usage: bash scripts/boot-install-vm.sh SUITE /absolute/path/to/verified [archive-sha256 [zip-sha256]]' >&2
  exit 2
fi

fail() {
  echo "VM preparation failed: $1" >&2
  exit 1
}

# Grant only this process tree the KVM device group. Never change /dev/kvm
# permissions, run QEMU as root or pass the job's credentials to the VM tools.
if [[ $0 == "${BASH_SOURCE[0]}" ]]; then
  cd -- "$(dirname -- "$0")/.."
  [[ $EUID != 0 && -c /dev/kvm ]] || fail 'expected a non-root runner with /dev/kvm'
  as_runner=()
  if [[ ! -r /dev/kvm || ! -w /dev/kvm ]]; then
    kvm_gid=$(stat -c %g /dev/kvm)
    [[ $kvm_gid != 0 ]] || fail 'expected a dedicated KVM device group'
    as_runner=(sudo -n /usr/bin/setpriv --reuid="$EUID" --regid="$kvm_gid" --clear-groups --no-new-privs)
  fi
  exec "${as_runner[@]}" /usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C \
    RUNNER_TRACKING_ID="${RUNNER_TRACKING_ID:-}" /usr/bin/timeout -k 15s 53m \
    /bin/bash -c 'source scripts/boot-install-vm.sh' boot-install-vm "$@"
fi

SECONDS=0
vm_start_ns=$(/usr/bin/python3 -I -c 'import time; print(time.monotonic_ns())')
suite=$1
verified=$2
[[ $EUID != 0 && -r /dev/kvm && -w /dev/kvm ]] || fail 'KVM unavailable'
payload=image.tar.gz
if [[ $# == 4 ]]; then payload=runtime.zip; fi
for name in "$payload" image.id; do
  [[ -f $verified/$name && ! -L $verified/$name && -s $verified/$name ]] || fail "invalid $name"
done
sha=$(git rev-parse --verify HEAD)
[[ $sha =~ ^[0-9a-f]{40}$ ]] || fail 'expected a full Git commit ID'

case $suite in
  jammy|native-jammy)
    base=https://cloud-images.ubuntu.com/releases/jammy/release-20261213
    image=ubuntu-22.04-server-cloudimg-amd64.img
    digest=3b788f8261b332ecda073aae2d3eed458b54a824479c045a4902bc4861932143 ;;
  noble|native-noble)
    base=https://cloud-images.ubuntu.com/releases/noble/release-20261213
    image=ubuntu-24.04-server-cloudimg-amd64.img
    digest=ce8aacfc51dca2628edf87901336f21d0443bb9961d8523e727f33d76c2c77e2 ;;
  bookworm|workers)
    base=https://cloud.debian.org/images/cloud/bookworm/20261217-2695
    image=debian-12-generic-amd64-20261217-2695.qcow2
    digest=f06282cbd7cff52406d93e1bf205ec41c0d841bbac9664fc32044b148bb96033fff736655b5dff045f887927c41973ba7a697198af8ed6a6bca4ff38872f9ef9 ;;
esac

vm=
worker_shutdown=
phase=archive
supervise_workers() {
  local status
  worker_shutdown='worker shutdown unconfirmed'
  if "$@"; then
    worker_shutdown='all worker descendants exited'
  else
    status=$?
    # Only the supervisor's FAILED_DRAINED code proves exit on failure.
    if (( status == 10 )); then worker_shutdown='all worker descendants exited'; fi
    return "$status"
  fi
}
vm_is_child() {
  # A failed QEMU may already have been reaped. Avoid signalling a reused PID.
  grep -qx "PPid:[[:space:]]*$$" "/proc/$vm/status" 2>/dev/null
}
cleanup() {
  local status=$? reaped qemu_shutdown= directory_cleanup
  trap - EXIT
  trap '' HUP INT TERM
  set +e
  if [[ -n $vm ]]; then
    if vm_is_child && kill -TERM "$vm" 2>/dev/null; then
      for _ in {1..30}; do
        kill -0 "$vm" 2>/dev/null || break
        sleep 0.1
      done
      if vm_is_child; then kill -KILL "$vm" 2>/dev/null; fi
    fi
    # A signal exit can be expected here. Check which process wait collected.
    wait -f -p reaped "$vm" 2>/dev/null
    if [[ ${reaped:-} == "$vm" ]]; then
      qemu_shutdown='QEMU exited'
    else
      qemu_shutdown='QEMU exit unconfirmed'
      if (( status == 0 )); then status=1; fi
    fi
  fi
  cd /
  if rm -rf -- "$work" 2>/dev/null && [[ ! -e $work && ! -L $work ]]; then
    directory_cleanup='temporary directory removed'
  else
    directory_cleanup='temporary directory cleanup failed'
    if (( status == 0 )); then status=1; fi
  fi
  if (( status == 0 )) && [[ $phase == complete ]]; then
    echo 'VM cleanup: no guest process or temporary directory remains'
  else
    if [[ -n $worker_shutdown ]]; then echo "VM cleanup: $worker_shutdown" >&2; fi
    if [[ -n $qemu_shutdown ]]; then echo "VM cleanup: $qemu_shutdown" >&2; fi
    echo "VM cleanup: $directory_cleanup" >&2
  fi
  printf 'VM result: suite=%s commit=%s phase=%s status=%d total=%ds\n' "$suite" "$sha" "$phase" "$status" "$SECONDS"
  exit "$status"
}
work=$(mktemp -d /tmp/jewel-install.XXXXXXXXXX)
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM
export HOME=$work TMPDIR=$work

# Only committed files, without .git, checkout credentials or local overrides.
git diff --quiet HEAD -- scripts .github/workflows/demo.yml || fail 'uncommitted acceptance changes'
git archive HEAD > "$work/source.tar"
[[ $(git get-tar-commit-id < "$work/source.tar") == "$sha" ]] || fail 'HEAD changed during export'
cd "$work"
phase=download
printf 'VM source: suite=%s commit=%s image=%s/%s\n' "$suite" "$sha" "$base" "$image"
manifest=SHA256SUMS
check=sha256sum
if [[ $suite == bookworm || $suite == workers ]]; then
  manifest=SHA512SUMS
  check=sha512sum
fi
download() {
  timeout --foreground -k 5s "$1" curl -qfsSL --proto '=https' --proto-redir '=https' \
    --connect-timeout 15 --max-time 240 --retry 3 --retry-all-errors -o "$3" "$base/$2"
}
download 60s "$manifest" sums
# Match both the filename and the pinned release digest. Never let a remote
# manifest select local paths for the checksum tool to open.
grep -Fxq -e "$digest *$image" -e "$digest  $image" sums || fail 'official checksum differs from pin'
download 7m "$image" guest.qcow2
printf '%s  guest.qcow2\n' "$digest" | "$check" --check --status || fail 'cloud image checksum mismatch'
printf 'VM image verified: %s %s elapsed=%ds\n' "$manifest" "$digest" "$SECONDS"
if [[ $suite == workers ]]; then
  # Use the runner's Chrome and keep the driver, profile and cache under $work.
  phase=worker-browser
  timeout -k 5s 15s /usr/bin/python3 -I -m venv "$work/venv"
  python="$work/venv/bin/python3"
  timeout -k 5s 60s "$python" -I -m pip --isolated --disable-pip-version-check install \
    --index-url https://pypi.org/simple --only-binary=:all: --no-cache-dir --no-input \
    --retries 2 --timeout 15 playwright==1.65.2
  mkdir source
  tar -xf source.tar -C source scripts
  cd source
  phase=workers
  # Keep the subreaper outside timeout's process group so it survives escalation.
  supervise_workers "$python" -I -B scripts/demo_worker_supervisor.py timeout -k 20s 15m "$python" -B -u \
    scripts/demo_worker_cluster.py "$sha" "$verified" "$work/guest.qcow2"
  phase=complete
  exit 0
fi
qemu-img resize -q -f qcow2 guest.qcow2 36G

phase=seed
# Pin the guest host key before first contact. Only PUBLIC login keys go into
# NoCloud; neither the seed nor the guest console is printed on failure.
ssh-keygen -q -t ed25519 -N '' -C client -f client
ssh-keygen -q -t ed25519 -N '' -C guest -f host
printf 'jewel-guest %s\n' "$(<host.pub)" > known_hosts
printf 'instance-id: %s\nlocal-hostname: jewel-%s\n' "${work##*/}" "$suite" > meta-data
cat > user-data <<EOF
#cloud-config
users: []
manage_etc_hosts: true
disable_root: false
ssh_pwauth: false
allow_public_ssh_keys: false
ssh_authorized_keys:
  - $(<client.pub)
EOF
if [[ $suite == native-* ]]; then
  # Keep management access independent of the disposable root bootstrap key.
  ssh-keygen -q -t ed25519 -N '' -C bootstrap -f bootstrap
  printf '  - restrict %s\n' "$(<bootstrap.pub)" >> user-data
fi
cat >> user-data <<EOF
ssh_keys:
  ed25519_public: $(<host.pub)
  ed25519_private: |
$(sed 's/^/    /' host)
growpart:
  mode: auto
  devices: ['/']
resize_rootfs: true
EOF
cloud-localds seed.img user-data meta-data

phase=boot
boot=$SECONDS
cpus=2
if [[ $suite == native-noble ]]; then cpus=3; fi
qemu-system-x86_64 -accel kvm -cpu host -smp "$cpus" -m 5G -no-reboot -nodefaults -no-user-config \
  -display none -serial null -monitor none -device virtio-rng-pci \
  -drive file=guest.qcow2,if=virtio,format=qcow2,discard=unmap \
  -drive file=seed.img,if=virtio,format=raw,readonly=on \
  -nic user,model=virtio-net-pci,ipv6=off,hostfwd=tcp:127.0.0.1:0-:22 \
  </dev/null >qemu.log 2>&1 &
vm=$!

# Let the kernel allocate the port at bind time; select only our QEMU PID.
port=
until [[ $port =~ ^[0-9]+$ ]]; do
  vm_is_child || fail 'QEMU exited during startup'
  (( SECONDS - boot < 30 )) || fail 'QEMU did not bind a loopback SSH port'
  sleep 0.2
  port=$(ss -H -4 -ltnp | awk -v pid="$vm" '
    $4 ~ /^127\.0\.0\.1:[0-9]+$/ && index($0, "pid=" pid ",") {sub(/.*:/, "", $4); print $4}')
done
guest=(ssh -F /dev/null -T -i "$work/client" -p "$port" -o BatchMode=yes -o IdentitiesOnly=yes
  -o PreferredAuthentications=publickey -o HostKeyAlgorithms=ssh-ed25519
  -o IdentityAgent=none -o ForwardAgent=no -o ClearAllForwardings=yes -o HostKeyAlias=jewel-guest
  -o StrictHostKeyChecking=yes -o UserKnownHostsFile="$work/known_hosts" -o GlobalKnownHostsFile=/dev/null
  -o ConnectTimeout=5 -o ServerAliveInterval=15 -o ServerAliveCountMax=4 root@127.0.0.1)
until timeout --foreground -k 2s 10s "${guest[@]}" true </dev/null >/dev/null 2>&1; do
  vm_is_child || fail 'QEMU exited before SSH was ready'
  (( SECONDS - boot < 180 )) || fail 'authenticated SSH timed out'
  sleep 2
done
phase=cloud-init
timeout --foreground -k 5s 2m "${guest[@]}" 'cloud-init status --wait >/dev/null &&
  test "$(id -u)" = 0 && test "$(blockdev --getsize64 /dev/vda)" = 38654705664 &&
  test "$(df -B1 --output=size / | tail -1)" -ge 32212254720 &&
  mkdir -m 700 /var/tmp/jewel /var/tmp/verified' </dev/null >/dev/null 2>&1 || fail 'cloud-init or disk growth failed'
printf 'VM ready: KVM %d CPUs 5 GiB RAM 36 GiB disk, cloud-init complete in %ds\n' "$cpus" "$((SECONDS - boot))"

if [[ $suite == native-* ]]; then
  # Test the stock Ubuntu guest before any install or guest-side staging.
  phase=native-prepare
  tar -xf source.tar scripts
  supervise_workers /usr/bin/python3 -I -B scripts/demo_worker_supervisor.py timeout -k 20s 10m \
    /usr/bin/python3 -B -u scripts/demo_worker_prepare.py "$suite" "$sha" "$verified" "$3" "$port"
  phase=complete
  exit 0
fi

phase=transfer
timeout --foreground -k 5s 2m "${guest[@]}" 'tar -xf - -C /var/tmp/jewel' < source.tar
tar -cf - -C "$verified" runtime.zip image.id |
  timeout --foreground -k 5s 3m "${guest[@]}" 'tar -xf - -C /var/tmp/verified'
printf 'VM preparation: %ds (archive, download, verification, boot, cloud-init and staging; excluded from guest-install)\n' "$SECONDS"
phase=guest-install
# Measure both ends on the runner. Use the same committed filter as the
# guest sources; keep pipefail so a later SSH or guest failure is fatal.
tar -xf source.tar scripts/vm_ready.py
timeout --foreground -k 10s 43m "${guest[@]}" \
  "cd /var/tmp/jewel && exec bash scripts/guest-install.sh $suite $sha $3 $4" </dev/null |
  /usr/bin/python3 -I -u scripts/vm_ready.py "$vm_start_ns"
phase=complete
