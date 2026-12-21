# SPDX-License-Identifier: GPL-3.0-or-later
# Read-only SSH diagnostic. Return flags only, never command output.
set -eu
exec </dev/null 2>/dev/null
PATH=/usr/bin:/bin
LC_ALL=C
export PATH LC_ALL
uid=$(id -u)
case "$uid" in 0) printf 1 ;; ''|*[!0-9]*) exit 1 ;; *) printf 0 ;; esac
if test -f /usr/bin/bwrap && test -x /usr/bin/bwrap; then
    # Only classify recognizable, complete help from a successful command.
    # Stream it locally and discard it. No namespaces or mounts are created.
    result=$({ timeout -k 1 1 /usr/bin/bwrap --help && printf '\nOK\n' || printf '\nFAILED\n'; } |
        awk 'NR==1 && $1=="usage:" && ($2=="/usr/bin/bwrap" || $2=="bwrap") {usage=1}
             $1=="--args" && $2=="FD" {args=1}
             $1=="--tmpfs" && $2=="DEST" {tmpfs=1}
             $1=="--size" {size=($2=="BYTES" ? 3 : 1)}
             $1=="--chmod" && $2=="OCTAL" && $3=="PATH" {tail=1}
             END {print ($0=="OK" && usage && args && tmpfs && tail) ? (size ? size : 2) : 1}') || result=1
    printf '%s' "$result"
else
    printf 0
fi
for file in /usr/bin/prlimit /usr/bin/git; do
    if test -f "$file" && test -x "$file"; then printf 1; else printf 0; fi
done
if ! test -f /usr/bin/python3 || ! test -x /usr/bin/python3; then
    echo 0
elif timeout -k 1 2 /usr/bin/python3 -I -S -B -c 'import sys; sys.exit(0 if sys.version_info >= (3,11) else 42)' >/dev/null 2>&1; then
    echo 3
elif test "$?" = 42; then
    echo 1
else
    echo 2
fi
