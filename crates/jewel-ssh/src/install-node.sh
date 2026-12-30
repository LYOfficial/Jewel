# SPDX-License-Identifier: GPL-3.0-or-later
# Sent as a fixed SSH command. Headers, optional resume choice and program use stdin.
set -eu
umask 077
unset CDPATH
test "$(uname -s)" = Linux
IFS= read -r digest
IFS= read -r expected
IFS= read -r size
test "$size" -gt 0 && test "$size" -le 67108864 || exit 74
uid=$(id -u)
offline_dirs() {
    test "$(pwd -P)" = "$HOME/.jewel/bin" || return 1
    unsafe=$(find "$HOME" "$HOME/.jewel" "$HOME/.jewel/bin" -maxdepth 0 \
        \( ! -type d -o ! -uid "$uid" -o -perm /022 \) -printf x -quit) || return 1
    test -z "$unsafe" && test "$HOME/.jewel/bin" -ef .
}
offline=0
case "$expected" in
    offline-v1:*)
        offline=1
        cd "$HOME/.jewel/bin" && offline_dirs && test -r . && test -w . || exit 86
        ;;
    *)
        cd "$HOME"
        test ! -L .jewel && test ! -L .jewel/bin || exit 1
        mkdir -p .jewel/bin
        cd .jewel/bin
        ;;
esac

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
    # Require a clean exit as well as a complete reply. Pass neither the lock
    # nor the offline source to the program or any of its children.
    reply=$(printf '%s\n' '{"id":1,"method":"node.health","params":{}}' |
        timeout -k 2 10 "$1" 8<&- 9>&-) || return 1
    case "$reply" in *'
'*) return 1 ;; esac
    printf '%s\n' "$reply" | grep -Exq '\{"id":1,"result":\{("pid":[1-9][0-9]*,"status":"ok"|"status":"ok","pid":[1-9][0-9]*)\}\}'
}

exec 9<.
flock -n 9 || exit 75
resume=0
offset=0
case "$expected" in
    create-v1)
        case "$digest" in *[!0123456789abcdef]*) exit 74 ;; esac
        case "$size" in 0*|*[!0123456789]*) exit 74 ;; esac
        test "${#digest}" -eq 64 || exit 74
        # A resumable first install has no prior executable. Never turn
        # an existing file (including a dangling link) into an update.
        expected=
        resume=1
        ;;
    resume-v1:*|offline-v1:*)
        expected=${expected#*:}
        case "$digest$expected" in *[!0123456789abcdef]*) exit 74 ;; esac
        case "$size" in 0*|*[!0123456789]*) exit 74 ;; esac
        test "${#digest}" -eq 64 && test "${#expected}" -eq 64 && test "$expected" != "$digest" || exit 74
        matches jewel-node "$expected" || exit 75
        if test "$offline" = 0; then resume=1; fi
        ;;
esac
target_unchanged() {
    if test -z "$expected"; then
        test ! -e jewel-node && test ! -L jewel-node
    else
        matches jewel-node "$expected"
    fi
}
# One upload slot per locked bin directory. Pin the candidate outside the
# slot before accepting any bytes. A later installer can reclaim it even
# after SIGKILL, without guessing ownership from a name or timestamp.
dir=./.jewel-node.stage-v1
stage=$dir/candidate
pin=./.jewel-upload-v1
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
    # Checking stale publication operands can take another full hash. Recheck
    # the pre-positioned source before touching the previous slot.
    if test "${1-}" = reclaim && test "$offline" = 1; then
        matches jewel-node "$expected" || exit 75
        offline_pinned || exit 86
    fi
    owned && rm -f "$stage.new" "$stage.old" && rm "$stage" "$pin" && rmdir "$dir"
}
upload_slot() {
    owned && test ! -e "$stage.old" && test ! -e "$stage.new" &&
        ! test jewel-node -ef "$pin" && test "$(stat -c '%u:%a:%h' "$pin")" = "$uid:600:2"
}
partial() {
    bytes=$(stat -c %s "$pin") || return 1
    test "$bytes" -ge 262144 && test "$bytes" -lt "$1"
}
negotiate() {
    # Keep the old inode read-only, even if a name changes during negotiation.
    exec 8<"$stage"
    test "$stage" -ef /proc/self/fd/8 && upload_slot && partial "$size" || exit 78
    offset=$((bytes / 262144 * 262144))
    # A POSIX pipeline only reports its last command. Send a success marker
    # outside the hash stream before closing the pipe to sha256sum.
    prefix=$(timeout -k 2 5 sh -ec '
        exec 6>&1
        { head -c "$1" /proc/self/fd/8 && printf ok 5>&1 >&6; } | sha256sum
    ' sh "$offset") || exit 80
    case "$prefix" in ok*) prefix=${prefix#ok} ;; *) exit 80 ;; esac
    prefix=${prefix%% *}
    case "$prefix" in *[!0123456789abcdef]*) exit 80 ;; esac
    test "${#prefix}" -eq 64 && test "$(stat -Lc %s /proc/self/fd/8)" = "$bytes" || exit 80
    test "$stage" -ef /proc/self/fd/8 && upload_slot || exit 78
    printf 'resume %s %s\n' "$offset" "$prefix"
    choice=$(timeout --foreground -k 2 10 sh -ec '
        IFS= read -r choice
        case "$choice" in 0|"$1") printf "%s" "$choice" ;; *) exit 1 ;; esac
    ' sh "$offset") || exit 80
    if ! target_unchanged; then
        if test -z "$expected"; then exit 73; fi
        exit 75
    fi
    if test "$choice" = 0; then
        offset=0
    else
        # The source remains allocated on fd 8 after unlink. Check room for
        # the full new copy plus the free-space floor before losing the slot.
        reserve "$size" || exit 76
    fi
    test "$stage" -ef /proc/self/fd/8 && upload_slot && test "$(stat -c %s "$pin")" = "$bytes" || exit 78
    if test "$offset" = 0; then exec 8<&-; fi
}
offline_pinned() {
    offline_dirs && test ! -L "$source" && test -f "$source" &&
        test "$source" -ef /proc/self/fd/8 &&
        test "$(stat -Lc '%u:%a:%h:%s:%d:%i:%z' /proc/self/fd/8)" = "$stamp"
}
pin_offline() {
    # A failed open on the function call is recoverable even in a POSIX shell.
    # Reopen the pinned inode for hashing so the copy still starts at byte zero.
    exec 8<&6
    offline_pinned && printf '%s  /proc/self/fd/8\n' "$digest" |
        timeout -k 2 10 sha256sum -c - >/dev/null
}
if test "$offline" = 1; then
    # od makes even a single NUL or newline visible to command substitution.
    extra=$(timeout --foreground -k 2 10 od -An -N1 -tu1) || exit 80
    test -z "$extra" || exit 80
    source=./jewel-node.offline
    test ! -L "$source" && test -f "$source" || exit 86
    stamp=$(stat -c '%u:%a:%h:%s:%d:%i:%z' "$source") || exit 86
    case "$stamp" in "$uid:600:1:$size:"*) ;; *) exit 86 ;; esac
    test ! -L "$source" && test -f "$source" && pin_offline 6<"$source" || exit 86
    # No existing evidence may be reclaimed until the entire copy fits.
    reserve "$size" || exit 76
fi
if test -e "$dir" || test -L "$dir" || test -e "$pin" || test -L "$pin"; then
    if test "$offline" = 0 && upload_slot; then
        # The size in a create-only request need not be the pending update's.
        if test -z "$expected" && { test -e jewel-node || test -L jewel-node; } && partial 67108864; then
            exit 73
        fi
        if test "$resume" = 1 && partial "$size"; then negotiate; fi
    fi
    cleanup reclaim || exit 78
elif test "$offline" = 1; then
    matches jewel-node "$expected" || exit 75
    offline_pinned || exit 86
fi
# Avoid uploading the whole executable again after a lost success receipt.
# The final hard link still arbitrates a concurrent create by another writer.
if test -z "$expected" && { test -e jewel-node || test -L jewel-node; }; then exit 73; fi
if test "$offset" = 0 && test "$offline" = 0; then reserve "$size" || exit 76; fi
mkdir -m 700 "$dir"
set -C
exec 7>"$stage"
set +C
ln -T "$stage" "$pin" || exit 78
receiving=0
writing() {
    test "$stage" -ef /proc/self/fd/7 && upload_slot
}
finish() {
    if test "$resume" = 1 || test "$offline" = 1; then
        writing || return 1
        if test "$receiving" = 1 && partial "$size" && target_unchanged; then return 0; fi
    fi
    cleanup
}
trap 'finish || exit 78' EXIT
if test "$offset" -gt 0; then
    writing || exit 78
    timeout -k 2 5 head -c "$offset" <&8 >&7 || exit 80
    exec 8<&-
    test "$(stat -Lc %s /proc/self/fd/7)" = "$offset" &&
        printf '%s  /proc/self/fd/7\n' "$prefix" | timeout -k 2 5 sha256sum -c - >/dev/null || exit 80
fi
if test "$offline" = 1; then
    writing || exit 78
    offline_pinned || exit 86
    timeout -k 2 10 head -c "$((size + 1))" <&8 >&7 || exit 86
    test "$(stat -Lc %s /proc/self/fd/7)" = "$size" &&
        printf '%s  /proc/self/fd/7\n' "$digest" | timeout -k 2 10 sha256sum -c - >/dev/null || exit 86
    offline_pinned || exit 86
else
    if test "$resume" = 1; then writing || exit 78; fi
    receiving=$resume
    printf 'ready\n'
    # Bound the entire receiver as well as each 256 KiB read. A dot acknowledges
    # bytes in the pinned file, not merely queued in the SSH or TCP send window.
    # Leave the final (possibly full) block for the EOF/overrun check below.
    timeout -k 2 1200 sh -ec '
        received=$3
        while test "$(($1 - received))" -gt 262144; do
            timeout --foreground -k 2 180 head -c 262144 >&7
            received=$((received + 262144))
            test "$(stat -c %s "$2")" = "$received"
            printf .
        done
        timeout --foreground -k 2 180 head -c "$(($1 - received + 1))" >&7
    ' sh "$size" "$stage" "$offset" || exit 80
fi
if test "$resume" = 1 || test "$offline" = 1; then
    writing || exit 78
    test "$(stat -Lc %s /proc/self/fd/7)" = "$size" || exit 80
    chmod 700 /proc/self/fd/7
else
    owned || exit 78
    test "$(stat -c %s "$stage")" = "$size" || exit 80
    chmod 700 "$stage"
fi
trap 'cleanup || exit 78' EXIT
if test "$offline" = 1; then
    test "$stage" -ef /proc/self/fd/7 && owned || exit 78
fi
exec 7>&-
matches "$stage" "$digest" || exit 80
healthy "$stage" && matches "$stage" "$digest" || exit 74
owned || exit 78
reserve 0 || exit 76
if test "$offline" = 1; then
    offline_pinned || exit 86
    exec 8<&-
fi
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
if test "$offline" = 1; then
    trap - EXIT
    cleanup || exit 78
    printf 'offline-updated\n'
fi
