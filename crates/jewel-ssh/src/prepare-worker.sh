# SPDX-License-Identifier: GPL-3.0-or-later
# Fixed SSH command. Neither arguments, the login environment nor stdin supply
# any part of the privileged program. Keep all diagnostics off the SSH channel.
exec 2>/dev/null </dev/null
set -eu
cd /
body=$(/bin/cat <<'JEWEL_PREPARE'
set -eu
umask 077
test "$(id -u)" = 0 || exit 81
test "$(uname -s)" = Linux || exit 82
release=$(awk -F= '
    $1 == "ID" || $1 == "VERSION_ID" {
        if (NF != 2 || ++seen[$1] != 1) exit 1
        if ($2 ~ /^"[a-z0-9.]+"$/) $2 = substr($2, 2, length($2)-2)
        value[$1] = $2
    }
    END {print value["ID"] ":" value["VERSION_ID"]}
' /etc/os-release) || exit 82
case "$release" in ubuntu:22.04|ubuntu:24.04|debian:12) ;; *) exit 82 ;; esac

protected() {
    test ! -L "$1" && test -d "$1" || return 1
    case $(stat -c '%u:%a' "$1") in 0:7[0145][0145]) ;; *) return 1 ;; esac
}
protected /run || exit 1
lock=/run/jewel-prepare-worker
mkdir -m 700 "$lock" || test -d "$lock"
protected "$lock" && test "$(stat -c %a "$lock")" = 700 || exit 1
exec 9<"$lock"
flock -n -E 85 9 || exit "$?"

name=jewel-worker
home=/var/lib/jewel-worker
marker=/etc/jewel-worker-v1
absent() { test ! -e "$1" && test ! -L "$1"; }
unused() {
    if getent "$1" "$name"; then return 1; else test "$?" = 2; fi
}
identity() {
    uid=$(id -u "$name") && gid=$(id -g "$name") || return 1
    for number in "$uid" "$gid"; do
        case "$number" in [1-9][0-9][0-9]) ;; *) return 1 ;; esac
    done
    test "$(id -G "$name")" = "$gid" &&
        test "$(getent passwd "$name")" = "$name:x:$uid:$gid::$home:/usr/sbin/nologin" &&
        test "$(getent group "$name")" = "$name:x:$gid:" &&
        test "$(id -un "$uid")" = "$name" && test "$(id -gn "$uid")" = "$name" &&
        awk -F: -v n="$name" -v u="$uid" -v g="$gid" '
            $1 == n || $3 == u || $4 == g {if ($1 != n || $3 != u || $4 != g) exit 1; count++}
            END {if (count != 1) exit 1}' /etc/passwd &&
        awk -F: -v n="$name" -v g="$gid" '
            $1 == n || $3 == g {if ($1 != n || $3 != g || $4 != "") exit 1; count++}
            END {if (count != 1) exit 1}' /etc/group &&
        awk -F: -v n="$name" '$1 == n {if ($2 !~ /^!/) exit 1; count++}
            END {if (count != 1) exit 1}' /etc/shadow
}
valid_home() {
    test ! -L "$home" && test -d "$home" && test "$(stat -c '%u:%g:%a' "$home")" = "$uid:$gid:700"
}
account_state() {
    protected /etc && protected /var && protected /var/lib && test -x /usr/sbin/nologin || return 1
    if absent "$marker"; then
        absent "$home" && unused passwd && unused group || return 1
        state=new
    else
        test ! -L "$marker" && test -f "$marker" &&
            test "$(stat -c '%u:%g:%a:%h' "$marker")" = 0:0:644:1 &&
            identity && valid_home || return 1
        printf '%s:%s\n' "$uid" "$gid" | cmp -s - "$marker" || return 1
        state=owned
    fi
}
if test "$1" = root; then account_state || exit 84; fi

available() { test -f "$1" && test -x "$1"; }
packages() {
    set --
    available /usr/bin/bwrap || set -- "$@" bubblewrap
    available /usr/bin/prlimit || set -- "$@" util-linux
    available /usr/bin/git || set -- "$@" git
    test "$#" -gt 0 || return 0
    # --no-upgrade only covers named packages. Check APT's actual v2 plan
    # under its package lock, including dependencies, before dpkg can run.
    guard=$(cat <<'APT_GUARD'
/usr/bin/awk '
    NR == 1 {if ($0 != "VERSION 2") exit 1; next}
    !actions {if ($0 == "") actions=1; next}
    NF != 5 || $2 != "-" || $3 != "<" || $4 == "-" {exit 1}
    $5 ~ /^\/.*\.deb$/ {install++; next}
    $5 != "**CONFIGURE**" {exit 1}
    END {if (!install) exit 1}'
APT_GUARD
    ) || return 1
    apt-get -o Acquire::Retries=1 -o APT::Update::Error-Mode=any update 9>&- || return 1
    apt-get -y --no-install-recommends --no-upgrade --no-remove \
        -o DPkg::Lock::Timeout=10 -o DPkg::Use-Pty=0 \
        -o DPkg::Tools::Options::/usr/bin/awk::Version=2 \
        -o "DPkg::Pre-Install-Pkgs::=$guard" install "$@" 9>&- || return 1
    available /usr/bin/bwrap && available /usr/bin/prlimit && available /usr/bin/git
}
packages || exit 83
test "$1" = root || exit 0
previous=$state
account_state && test "$state" = "$previous" || exit 84
test "$state" = new || exit 0

# Never adopt or repair an unmarked account, even after an interrupted run.
useradd --system --user-group --no-create-home --home-dir "$home" \
    --shell /usr/sbin/nologin "$name" || exit 84
identity && mkdir -m 700 "$home" && chown -h "$uid:$gid" "$home" && valid_home || exit 84
tmp=$(mktemp /etc/.jewel-worker-v1.XXXXXXXXXX)
trap 'rm -f -- "$tmp"' EXIT
printf '%s:%s\n' "$uid" "$gid" >"$tmp"
chown 0:0 "$tmp"
chmod 0644 "$tmp"
mv -nT "$tmp" "$marker" || exit 84
absent "$tmp" || exit 84
trap - EXIT
JEWEL_PREPARE
) || exit 1

login=$(/usr/bin/id -u) || exit 1
case "$login" in
    0) set -- root ;;
    ''|*[!0-9]*) exit 1 ;;
    *) set -- packages ;;
esac
set -- /usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin LC_ALL=C HOME=/root \
    DEBIAN_FRONTEND=noninteractive NEEDRESTART_MODE=l /bin/sh -c "$body" sh "$1"
if test "$login" != 0; then set -- /usr/bin/sudo -n -- "$@"; fi
if /usr/bin/timeout -k 5 240 "$@" >/dev/null; then
    printf 'ready\n'
else
    status=$?
    case "$status" in
        81|82|83|84|85) exit "$status" ;;
        124|137) exit 1 ;;
        *) if test "$login" != 0; then exit 81; fi; exit 1 ;;
    esac
fi
