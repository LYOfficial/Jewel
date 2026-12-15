#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
set -euo pipefail
cd "$(dirname "$0")/.."
target=${1:?expected native Rust musl target}
case "$target" in
    x86_64-unknown-linux-musl|aarch64-unknown-linux-musl) ;;
    *) echo 'Unsupported Linux target' >&2; exit 1 ;;
esac
test "$(uname -m)-unknown-linux-musl" = "$target"
revision=$(git rev-parse --verify HEAD)
name="jewel-$target-${revision:0:12}"
stage=$(mktemp -d)
trap 'rm -rf -- "$stage"' EXIT
mkdir -p "$stage/$name" "$stage/out" "$stage/check"
install -m 755 "target/$target/release/jewel-server" "$stage/$name/jewel"
install -m 755 "target/$target/release/jewel-node" "$stage/$name/"
install -m 644 LICENSE "$stage/$name/"
install -Dm 644 docs/OPERATIONS.md "$stage/$name/docs/OPERATIONS.md"
install -m 644 -t "$stage/$name/deploy" -D deploy/jewel.service deploy/jewel.example.toml deploy/Caddyfile deploy/nginx.conf
printf '%s\n' "$revision" > "$stage/$name/REVISION"
install -m 644 target/dependencies.spdx.json "$stage/$name/dependencies.spdx.json"
cp "$stage/$name/dependencies.spdx.json" "$stage/out/$name.spdx.json"
tar --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$(git log -1 --format=%ct)" \
    -czf "$stage/out/$name.tar.gz" -C "$stage" "$name"
(
    cd "$stage/out"
    sha256sum "$name.tar.gz" "$name.spdx.json" > "$name.sha256"
    sha256sum -c "$name.sha256"
    tar xzf "$name.tar.gz" -C ../check
    cmp "$name.spdx.json" "../check/$name/dependencies.spdx.json"
)
python3 scripts/test-package.py "$stage/check/$name" "$target"
JEWEL_TEST_BINARY="$stage/check/$name/jewel" python3 scripts/test-backup.py
mkdir -p target/packages
cp "$stage/out/"* target/packages/
