# SPDX-License-Identifier: GPL-3.0-or-later
# Sent as a fixed SSH command. Only digests, byte count and program use stdin.
set -eu
umask 077
cd "$HOME"
test "$(uname -s)" = Linux
test ! -L .jewel && test ! -L .jewel/bin || exit 1
mkdir -p .jewel/bin
cd .jewel/bin
IFS= read -r digest
IFS= read -r expected
IFS= read -r size
test "$size" -gt 0 && test "$size" -le 67108864 || exit 74

reserve() {
    need=$((1073741824 + $1))
    # Compare block counts to avoid multiplying the filesystem's full size.
    space=$(stat -f -c '%a %S' .) || return 1
    set -- $space
    test "$#" -eq 2 && test "$2" -gt 0 && test "$2" -le 1073741824 &&
        test "$1" -ge "$(((need + $2 - 1) / $2))"
}

matches() {
    test ! -L "$1" && test -f "$1" && test -x "$1" &&
        test "$(stat -c %s "$1")" -le 67108864 &&
        printf '%s  %s\n' "$2" "$1" | sha256sum -c - >/dev/null
}

healthy() {
    # Require a clean exit as well as a complete reply. Do not pass the lock
    # to the program or any of its children.
    reply=$(printf '%s\n' '{"id":1,"method":"node.health","params":{}}' |
        timeout -k 2 10 "$1" 9>&-) || return 1
    case "$reply" in *'
'*) return 1 ;; esac
    printf '%s\n' "$reply" | grep -Exq '\{"id":1,"result":\{("pid":[1-9][0-9]*,"status":"ok"|"status":"ok","pid":[1-9][0-9]*)\}\}'
}

exec 9<.
flock -n 9 || exit 75
# One upload slot per locked bin directory. Pin the candidate outside the
# slot before accepting any bytes. A later installer can reclaim it even
# after SIGKILL, without guessing ownership from a name or timestamp.
dir=./.jewel-node.stage-v1
stage=$dir/candidate
pin=./.jewel-upload-v1
uid=$(id -u)
owned() {
    test ! -L "$dir" && test -d "$dir" && test "$(stat -c '%u:%a' "$dir")" = "$uid:700" &&
        test ! -L "$pin" && test -f "$pin" && test ! -L "$stage" && test "$stage" -ef "$pin" || return 1
    # Check the entire slot before unlinking even one piece of evidence.
    extra=$(find "$dir" -mindepth 1 -maxdepth 1 ! -name candidate ! -name candidate.old \
        ! -name candidate.new -printf x -quit) || return 1
    test -z "$extra" && test ! -L "$stage.old" && test ! -L "$stage.new" || return 1
    links=2
    if test -e "$stage.new"; then
        test "$stage.new" -ef "$pin" && test -e "$stage.old" || return 1
        links=3
    elif test ! -L jewel-node && test jewel-node -ef "$pin"; then
        links=3
    fi
    case "$(stat -c '%u:%a:%h' "$pin")" in
        "$uid:600:$links"|"$uid:700:$links") ;;
        *) return 1 ;;
    esac
}
cleanup() {
    owned || return 1
    if test -e "$stage.old"; then
        test -f "$stage.old" && ! test "$stage.old" -ef "$pin" && test ! -L jewel-node || return 1
    fi
    if test -e "$stage.old" && ! test "$stage.old" -ef jewel-node; then
        # Never discard the last copy of the old executable.
        test -f "$stage.old" && test "$(stat -c %s "$stage.old")" -le 67108864 || return 1
        hash=$(sha256sum "$stage.old") || return 1
        hash=${hash%% *}
        matches "jewel-node.backup-$hash" "$hash" || return 1
    fi
    owned && rm -f "$stage.new" "$stage.old" && rm "$stage" "$pin" && rmdir "$dir"
}
if test -e "$dir" || test -L "$dir" || test -e "$pin" || test -L "$pin"; then
    cleanup || exit 78
fi
# Avoid uploading the whole executable again after a lost success receipt.
# The final hard link still arbitrates a concurrent create by another writer.
if test -z "$expected" && { test -e jewel-node || test -L jewel-node; }; then exit 73; fi
reserve "$size" || exit 76
mkdir -m 700 "$dir"
set -C
exec 7>"$stage"
set +C
ln -T "$stage" "$pin" || exit 78
trap 'cleanup || exit 78' EXIT
printf 'ready\n'
# Bound the entire receiver as well as each 256 KiB read. A dot acknowledges
# bytes in the pinned file, not merely queued in the SSH or TCP send window.
# Leave the final (possibly full) block for the EOF/overrun check below.
timeout -k 2 1200 sh -ec '
    received=0
    while test "$(($1 - received))" -gt 262144; do
        timeout --foreground -k 2 180 head -c 262144 >&7
        received=$((received + 262144))
        test "$(stat -c %s "$2")" = "$received"
        printf .
    done
    timeout --foreground -k 2 180 head -c "$(($1 - received + 1))" >&7
' sh "$size" "$stage" || exit 80
exec 7>&-
owned || exit 78
test "$(stat -c %s "$stage")" = "$size" || exit 80
chmod 700 "$stage"
matches "$stage" "$digest" || exit 80
healthy "$stage" && matches "$stage" "$digest" || exit 74
owned || exit 78
reserve 0 || exit 76
if test -z "$expected"; then
    ln -T "$stage" jewel-node || exit 73
else
    test ! -L jewel-node && test -f jewel-node && ln -T jewel-node "$stage.old" || exit 75
    matches "$stage.old" "$expected" || exit 75
    backup="jewel-node.backup-$expected"
    if ! ln -T "$stage.old" "$backup" 2>/dev/null; then
        matches "$backup" "$expected" || exit 75
    fi
    ln -T "$stage" "$stage.new"
    test ! -L jewel-node && test jewel-node -ef "$stage.old" && matches jewel-node "$expected" || exit 75
    mv -fT "$stage.new" jewel-node
    # Keep both inodes pinned until the final path itself passes health.
    if ! healthy ./jewel-node; then
        test ! -L jewel-node && test jewel-node -ef "$stage" &&
            matches jewel-node "$digest" && matches "$stage.old" "$expected" || exit 78
        mv -fT "$stage.old" jewel-node || exit 78
        matches jewel-node "$expected" && healthy ./jewel-node || exit 78
        exit 77
    fi
    test ! -L jewel-node && test jewel-node -ef "$stage" && matches jewel-node "$digest" || exit 78
fi
