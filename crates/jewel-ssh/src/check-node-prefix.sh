# SPDX-License-Identifier: GPL-3.0-or-later
# Fixed, read-only SSH command. The caller supplies no data, including no size.
set -eu
exec </dev/null 2>/dev/null
unset CDPATH
export LC_ALL=C
cd "$HOME" || exit 75
test ! -L .jewel && test ! -L .jewel/bin || exit 75
if test ! -e .jewel || { test -d .jewel && test -x .jewel && test ! -e .jewel/bin; }; then exit 127; fi
cd .jewel/bin || exit 75
if test -x . && test ! -e jewel-node && test ! -L jewel-node; then exit 127; fi
test ! -L jewel-node && test -f jewel-node && test -x jewel-node || exit 75
test "$(stat -c %s jewel-node)" -le 67108864 || exit 75
installed=$(stat -c '%d:%i:%s:%z' jewel-node) || exit 75
digest=$(sha256sum jewel-node) || exit 75
test ! -L jewel-node && test "$(stat -c '%d:%i:%s:%z' jewel-node)" = "$installed" || exit 75
printf '%s\n' "$digest"

# Bound the whole optional check, including opens. A busy installer, missing
# tools, or any change to the evidence leaves the installed digest usable.
if offer=$(timeout -k 1 5 sh -ec '
    exec 9<.
    flock -n 9
    installed=$1
    uid=$(id -u)
    dir=./.jewel-node.stage-v1
    stage=$dir/candidate
    pin=./.jewel-upload-v1
    slot() {
        test ! -L "$HOME" && test ! -L "$HOME/.jewel" && test ! -L "$HOME/.jewel/bin" &&
            test "$HOME/.jewel/bin" -ef . && test ! -L jewel-node &&
            test "$(stat -c "%d:%i:%s:%z" jewel-node)" = "$installed" || exit 1
        test ! -L "$dir" && test -d "$dir" && test "$(stat -c "%u:%a" "$dir")" = "$uid:700" &&
            test ! -L "$pin" && test -f "$pin" && test ! -L "$stage" && test "$stage" -ef "$pin" &&
            ! test jewel-node -ef "$pin" && test "$(stat -c "%u:%a:%h" "$pin")" = "$uid:600:2" || exit 1
        extra=$(find "$dir" -mindepth 1 -maxdepth 1 ! -name candidate -printf x -quit)
        test -z "$extra"
    }
    pinned() {
        test "$stage" -ef /proc/self/fd/8 && test "$pin" -ef /proc/self/fd/8 &&
            test "$(stat -Lc "%s:%d:%i:%z" /proc/self/fd/8)" = "$stamp" || exit 1
    }
    slot
    directory=$(stat -c "%d:%i:%z" "$dir")
    stamp=$(stat -c "%s:%d:%i:%z" "$pin")
    bytes=${stamp%%:*}
    test "$bytes" -ge 262144 && test "$bytes" -lt 67108864 || exit 1
    exec 8<"$stage"
    pinned
    test "$(stat -Lc "%u:%a:%h" /proc/self/fd/8)" = "$uid:600:2"
    offset=$((bytes / 262144 * 262144))
    # Require both pipeline stages to succeed. Keep the marker out of the hash.
    prefix=$(
        exec 6>&1
        { head -c "$offset" <&8 && printf ok 5>&1 >&6; } | sha256sum
    )
    case "$prefix" in ok*) prefix=${prefix#ok} ;; *) exit 1 ;; esac
    prefix=${prefix%  -}
    case "$prefix" in *[!0123456789abcdef]*) exit 1 ;; esac
    test "${#prefix}" -eq 64
    # head can exit successfully on short EOF. Check the shared read position.
    grep -Eq "^pos:[[:space:]]+$offset$" /proc/self/fdinfo/8
    slot
    test "$(stat -c "%d:%i:%z" "$dir")" = "$directory"
    pinned
    printf "resume %s %s %s\n" "$offset" "$prefix" "$bytes"
' sh "$installed"); then
    printf '%s\n' "$offer"
fi
