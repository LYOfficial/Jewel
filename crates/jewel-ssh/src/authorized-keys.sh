# SPDX-License-Identifier: GPL-3.0-or-later
# Fixed SSH command. Only controller-generated public lines arrive on stdin.
set -eu
umask 077
export LC_ALL=C
IFS= read -r action
IFS= read -r key
IFS= read -r previous
case "$action" in
    install|undo) test -z "$previous" || exit 79 ;;
    stage|retire) test -n "$previous" && test "$key" != "$previous" || exit 79 ;;
    *) exit 79 ;;
esac
cd "$HOME"
test ! -L .ssh || exit 79
if test "$action" = install; then mkdir -p .ssh; fi
cd .ssh
exec 9<.
flock -w 5 9 || exit 79
uid=$(id -u)
unsafe=$(find . -maxdepth 0 -perm /022 -print) || exit 79
test "$(stat -c %u .)" = "$uid" && test -z "$unsafe" || exit 79
target=authorized_keys
identity() {
    test ! -L "$target" || return 1
    if ! test -e "$target"; then
        test "$action" = install && printf 'absent'
        return
    fi
    test -f "$target" && test "$(stat -c %u:%h "$target")" = "$uid:1" &&
        test "$(stat -c %s "$target")" -le 4194304 || return 1
    writable=$(find "$target" -maxdepth 0 -perm /022 -print) || return 1
    test -z "$writable" || return 1
    stat -c '%d:%i:%s:%y:%z' "$target"
}
before=$(identity) || exit 79
input=$target
if test "$before" = absent; then input=/dev/null; fi
# Reject duplicates and edited restrictions even when a different copy of the
# same public key would still authenticate. Never select a key by comment.
present() {
    awk -v line="$1" 'BEGIN {split(line, fields, " "); if (length(fields[3]) < 32) exit 1}
        index($0,fields[3]) {if ($0 != line || ++n > 1) exit 1}
        END {print n+0}' "$input"
}
current=$(present "$key") || exit 79
case "$action" in
    stage|retire) old=$(present "$previous") || exit 79 ;;
esac
case "$action" in
    stage) test "$old" = 1 || exit 79; if test "$current" = 1; then exit 0; fi ;;
    retire) test "$current" = 1 || exit 79; if test "$old" = 0; then exit 0; fi ;;
    install) test "$current" = 0 || exit 79 ;;
    undo) if test "$current" = 0; then exit 0; fi ;;
esac
file=$(mktemp ./.jewel-keys.XXXXXXXXXX)
trap 'rm -f -- "$file"' EXIT
case "$action" in
    install|stage)
        cat "$input" >"$file"
        if test -s "$file" && test -n "$(tail -c 1 "$file")"; then printf '\n' >>"$file"; fi
        printf '%s\n' "$key" >>"$file" ;;
    undo|retire)
        if test "$action" = undo; then previous=$key; fi
        # GNU sed preserves a missing final newline on unrelated lines.
        number=$(awk -v line="$previous" '$0 == line {print NR}' "$input")
        case "$number" in ''|*[!0-9]*) exit 79 ;; esac
        sed "${number}d" "$input" >"$file" ;;
esac
test "$(stat -c %s "$file")" -le 4194304 || exit 79
sync -d "$file"
after=$(identity) || exit 79
test "$before" = "$after" || exit 79
mv -fT "$file" "$target"
sync .
