#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Run once, as root in a disposable cloud-init guest, from the staged source tree.
set +x
set -euo pipefail

if [[ $# != 2 || ! $1 =~ ^(jammy|noble|bookworm)$ || ! $2 =~ ^[0-9a-f]{40}$ ]]; then
  echo 'usage: bash scripts/guest-install.sh jammy|noble|bookworm <40-hex-commit>' >&2
  exit 2
fi

# One deadline for the entire process group, including the test pipelines.
# Start with no caller credentials, Docker/Compose overrides or Python flags.
if [[ $0 == "${BASH_SOURCE[0]}" ]]; then
  exec /usr/bin/env -i HOME=/root PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C.UTF-8 \
    /usr/bin/timeout --kill-after=120s 40m /bin/bash -c 'source scripts/guest-install.sh' guest-install "$@" </dev/null
fi

suite=$1
sha=$2
ulimit -c 0
umask 022
tag=jewel:verified-$sha
archive=/var/tmp/verified/image.tar.gz
leases=$HOME/.local/state/jewel/acceptance
profile=scripts/demo-worker.apparmor
phase=preflight
SECONDS=0
trap 'printf "Guest failure: phase=%s line=%s status=%s\n" "$phase" "$LINENO" "$?" >&2' ERR

fail() {
  echo "Guest failure ($phase): $1" >&2
  exit 1
}

[[ $EUID == 0 && -d /run/cloud-init ]] || fail 'expected root on a cloud-init guest'
virt=$(systemd-detect-virt) || fail 'expected a virtual machine'
[[ $virt == kvm || $virt == qemu ]] || fail 'expected KVM or QEMU, outside containers'
# shellcheck source=/dev/null
source /etc/os-release
case "$suite:$ID:$VERSION_CODENAME:$VERSION_ID" in
  jammy:ubuntu:jammy:22.04|noble:ubuntu:noble:24.04|bookworm:debian:bookworm:12) ;;
  *) fail 'guest distribution or version mismatch' ;;
esac
[[ $(dpkg --print-architecture) == amd64 ]] || fail 'expected an amd64 guest'
printf 'Guest: %s %s (%s) amd64 kernel=%s virt=%s commit=%s UTC=%s\n' \
  "$ID" "$VERSION_ID" "$suite" "$(uname -r)" "$virt" "$sha" "$(date -u +%FT%TZ)"
for file in docker-compose.yml scripts/load-runtime.sh scripts/test-compose-install.py scripts/e2e-demo.sh "$profile" \
            "$archive" /var/tmp/verified/image.id; do
  [[ -f $file && ! -L $file && -s $file ]] || fail "missing or invalid input: $file"
done
image_id=$(< /var/tmp/verified/image.id)
[[ $image_id =~ ^sha256:[0-9a-f]{64}$ ]] || fail 'invalid image.id'
grep -q JEWEL_E2E_RUNTIME_ID scripts/e2e-demo.sh || fail 'demo requires borrowed runtime support'
for cmd in docker dockerd containerd runc; do
  if command -v "$cmd" >/dev/null; then fail "already installed: $cmd"; fi
done
for path in /run/docker.sock /var/lib/docker /var/lib/containerd /etc/docker/daemon.json \
            /etc/apt/keyrings/docker.asc /etc/apt/sources.list.d/docker.{list,sources} "$HOME/.docker" "$leases"; do
  [[ ! -e $path && ! -L $path ]] || fail "guest is not clean: $path"
done
echo 'Preflight: no existing Docker engine, data or acceptance state'

export DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=l APT_LISTCHANGES_FRONTEND=none
export GIT_TERMINAL_PROMPT=0 PYTHONUNBUFFERED=1 PYTHONDONTWRITEBYTECODE=1
packages() {
  timeout --foreground -k 15s 8m apt-get -q -y \
    -o DPkg::Lock::Timeout=90 -o Acquire::Retries=3 -o Acquire::http::Timeout=30 \
    -o APT::Update::Error-Mode=any -o Dpkg::Options::=--force-confold \
    -o APT::Install-Recommends=false -o APT::Get::Remove=false "$@" >/dev/null
}

phase=dependencies
echo 'Installing guest dependencies'
packages update
packages install ca-certificates curl gpg git python3 util-linux iproute2 kmod apparmor tar gzip
if [[ -e .git ]]; then
  [[ $(git rev-parse HEAD) == "$sha" ]] || fail 'checkout commit mismatch'
fi
if ! modprobe sch_netem 2>/dev/null; then
  [[ $ID == ubuntu ]] || fail 'running kernel lacks sch_netem'
  packages install "linux-modules-extra-$(uname -r)"
  modprobe sch_netem
fi
git --version
python3 --version
tc -V
echo 'sch_netem available'

phase=docker-apt
repo=https://download.docker.com/linux/$ID
key=/etc/apt/keyrings/docker.asc
install -d -m 0755 /etc/apt/keyrings
curl -qfsS --proto '=https' --retry 3 --connect-timeout 10 --max-time 60 "$repo/gpg" -o "$key"
chmod 0644 "$key"
# Require exactly the Docker Release (CE deb) primary key; exclude subkeys.
fingerprint=$(gpg --batch --show-keys --with-colons "$key" | awk -F: '$1=="pub" {primary=1} $1=="fpr" && primary {print $10; primary=0}')
[[ $fingerprint == 9DC858229FC7DD38854AE2D88D81803C0EBFCD88 ]] || fail 'unexpected Docker apt signing key'
printf 'Docker apt: %s %s stable key=%s\n' "$repo" "$suite" "$fingerprint"
cat >/etc/apt/sources.list.d/docker.sources <<EOF
Types: deb
URIs: $repo
Suites: $suite
Components: stable
Architectures: amd64
Signed-By: $key
EOF
packages update
# Match the scanned archive's config-digest IDs. Fresh CE 29+ otherwise
# defaults to the containerd store, whose image IDs are manifest digests.
install -d -m 0755 /etc/docker
echo '{"features":{"containerd-snapshotter":false}}' >/etc/docker/daemon.json
packages install docker-ce docker-ce-cli containerd.io docker-compose-plugin docker-buildx-plugin
systemctl start docker
docker info --format 'Docker CE {{.ServerVersion}} storage={{.Driver}} cgroup={{.CgroupVersion}}'
docker compose version
docker buildx version

# A failed inventory query is not evidence of an empty daemon. Shared fixture
# images are allowed after the demo, never on entry.
empty() {
  local kind=$1 rows
  shift
  if ! rows=$(timeout -k 2s 10s "$@"); then
    echo "Could not inspect $kind" >&2
    return 1
  fi
  if [[ -n $rows ]]; then
    echo "Unexpected guest resources: $kind" >&2
    return 1
  fi
}

audit() {
  local failed=0
  empty containers docker ps -aq || failed=1
  empty networks docker network ls -q --filter type=custom || failed=1
  empty volumes docker volume ls -q || failed=1
  empty tags docker image ls -aq --filter 'reference=jewel:*' || failed=1
  empty images docker image ls -aq --filter label=io.jewel.acceptance || failed=1
  # Plain {{.Name}} also emits one line per node, even for the default builder.
  if ! timeout -k 2s 10s docker buildx ls --format json | python3 -c '
import json, sys
sys.exit([json.loads(line)["Name"] for line in sys.stdin] != ["default"])'; then
    echo 'Expected only the default Buildx builder' >&2
    failed=1
  fi
  if [[ -L $leases || ( -e $leases && ! -d $leases ) ]]; then
    echo 'Invalid acceptance state directory' >&2
    failed=1
  elif [[ -e $leases ]]; then
    empty leases ls -A -- "$leases" || failed=1
  fi
  return "$failed"
}

phase=clean-engine
empty images docker image ls -aq
audit
echo 'Fresh Docker: zero containers, images, volumes, custom networks, custom builders and leases'
profile_added=0
load_started=0
cleanup() {
  local status=$? failed=0 current
  trap - ERR EXIT
  trap '' HUP INT TERM
  set +e
  if (( profile_added )); then
    timeout -k 2s 10s apparmor_parser -R "$profile" || failed=1
    if ! awk '$1=="jewel-demo-worker" {exit 1}' /sys/kernel/security/apparmor/profiles; then
      echo 'Could not verify worker profile removal' >&2
      failed=1
    fi
  fi
  if (( load_started )); then
    current=$(timeout -k 2s 10s docker image ls --quiet --no-trunc "$tag") || failed=1
    if [[ $current == "$image_id" ]]; then
      timeout -k 2s 15s docker image rm "$tag" >/dev/null || failed=1
    elif [[ -n $current ]]; then
      echo 'Refusing to remove a replaced runtime tag' >&2
      failed=1
    fi
  fi
  audit || failed=1
  if (( failed )); then
    echo 'Guest cleanup incomplete' >&2
    if (( status == 0 )); then status=1; fi
  else
    echo 'Cleanup OK: zero guest worker profiles, Jewel tags, containers, custom networks, volumes, acceptance images, custom builders and leases'
  fi
  printf 'Guest result: suite=%s commit=%s phase=%s status=%d elapsed=%ds\n' "$suite" "$sha" "$phase" "$status" "$SECONDS"
  exit "$status"
}
trap cleanup EXIT
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

umask 077
if [[ $suite == noble ]]; then
  phase=apparmor
  apparmor_parser -a "$profile"
  profile_added=1
  grep -q '^jewel-demo-worker ' /sys/kernel/security/apparmor/profiles
  export JEWEL_DEMO_WORKER_PROFILE=jewel-demo-worker
  echo "AppArmor: $JEWEL_DEMO_WORKER_PROFILE loaded for demo workers"
fi
sha256sum "$archive"
printf 'Guest preparation: %ds (before local archive load)\n' "$SECONDS"

phase=load
load_started=1
start_ns=$(python3 -c 'import time; print(time.monotonic_ns())')
timeout --foreground -k 15s 5m bash scripts/load-runtime.sh "$sha" /var/tmp/verified
loaded_ns=$(python3 -c 'import time; print(time.monotonic_ns())')
actual=$(docker image inspect --format '{{.Id}} {{.Os}}/{{.Architecture}}' "$tag")
[[ $actual == "$image_id linux/amd64" ]] || fail 'loaded runtime ID or platform mismatch'
printf 'Verified runtime: %s %s load=%dms\n' "$tag" "$actual" "$(((loaded_ns - start_ns) / 1000000))"

# Test diagnostics can contain API bodies, generated credentials or logs.
# Publish only the installation receipts and demo milestones, even on failure.
phase=install-restore
JEWEL_IMAGE=$tag JEWEL_INSTALL_START_NS=$start_ns \
  timeout --foreground -k 30s 10m python3 scripts/test-compose-install.py 2>&1 |
  awk '
    /^Key generation through first verified \/readyz: / {print; fflush()}
    /^Local archive load through first verified \/readyz: / {timed=1; print; fflush()}
    /^jewel-install-[0-9a-f]+(-restore)?: ready, / {ready++; print; fflush()}
    /^Private push verified: main / {pushed=1; print; fflush()}
    /^Restored jewel-install-/ {restored=1; print; fflush()}
    /^Fresh Compose install, / {passed=1; print}
    END {if (!timed || ready != 2 || !pushed || !restored || !passed) exit 1}'

phase=demo
demo_start=$SECONDS
RUNNER_ENVIRONMENT=github-hosted JEWEL_E2E_RUNTIME_ID=$image_id JEWEL_E2E_NETEM=1 \
  GITHUB_ACTIONS=true bash --posix scripts/e2e-demo.sh 2>&1 |
  awk -v id="$image_id" '
    /^::error file=scripts\/[a-z0-9_.-]+,line=[0-9]+::/ {print $1, $2; fflush()}
    /^\[[0-9]+\/16\] / && $1 == "[" (step+1) "/16]" {step++; print; fflush()}
    $0 == "Verified controller image: " id {verified=1; print; fflush()}
    /^qdisc netem / || /^No plaintext demo keys: [0-9]+ API responses,/ {print; fflush()}
    $0 == "E2E demo passed (16/16)" {passed=1; print}
    END {if (step != 16 || !verified || !passed) exit 1}'
printf 'Demo: 16/16 netem=1 elapsed=%ds\n' "$((SECONDS - demo_start))"
phase=complete
