# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Validate from the root outward. A writable sticky directory protects an
# existing child owned by our account or root. An untrusted ancestor cannot
# be repaired by stricter permissions further down the path.
protected_dir() (
    case "$1/" in //* ) [ "$1" = / ] || exit 1 ;; /*) ;; *) exit 1 ;; esac
    uid=$(id -u) || exit 1
    rest=${1#/}
    dir=/
    while :; do
        [ -d "$dir" ] && [ ! -L "$dir" ] || exit 1
        attrs=$(stat -c '%u:%a' "$dir") || exit 1
        owner=${attrs%:*}; mode=${attrs#*:}
        [ "$owner" = 0 ] || [ "$owner" = "$uid" ] || exit 1
        [ "$((0$mode & 022))" -eq 0 ] || [ "$((0$mode & 01000))" -ne 0 ] || exit 1
        [ -n "$rest" ] || exit 0
        part=${rest%%/*}
        case "$part" in ''|.|..) exit 1 ;; esac
        dir=${dir%/}/$part
        if [ "$part" = "$rest" ]; then rest=; else rest=${rest#*/}; fi
    done
)

physical_dir() (
    case "$1" in /*) ;; *) exit 1 ;; esac
    # Preserve trailing newlines in the physical directory name.
    path=$(CDPATH= cd -P "$1" && pwd -P && printf .) || exit 1
    dir=${path%??}
    protected_dir "$dir" || exit 1
    printf '%s.' "$dir"
)

reader_dir() (
    path=$(physical_dir "$1") || exit 1
    dir=${path%.}
    attrs=$(stat -c '%u:%a' "$dir") || exit 1
    [ "${attrs%:*}" = "$(id -u)" ] && [ "$((0${attrs#*:} & 022))" -eq 0 ] || exit 1
    printf '%s.' "$dir"
)

verified_reader() (
    [ -f "$1" ] && [ ! -L "$1" ] && [ "$(stat -c '%u:%a' "$1")" = "$(id -u):700" ] || exit 1
    sum=$(sha256sum < "$1") && [ "${sum%% *}" = "$2" ]
)

reader_runs() (
    # All bundled readers reject missing arguments with status 1 before I/O.
    # BusyBox test -x can succeed on a noexec mount; ask the kernel to exec.
    status=0
    "$1" 2>/dev/null || status=$?
    [ "$status" = 1 ]
)

# The caller uses only this verified absolute name to execute the helper.
locate_reader() (
    digest=$1
    uid=$(id -u) || exit 1
    for dir in "${HOME:-}" "/tmp/.tauminus-pager-$uid" "/var/tmp/.tauminus-pager-$uid"; do
        checked=$(reader_dir "$dir" 2>/dev/null) || continue
        physical_dir=${checked%.}
        file=${physical_dir%/}/.tauminus-pager-$digest
        verified_reader "$file" "$digest" && reader_runs "$file" || continue
        printf '%s\n' "$file"
        exit 0
    done
    exit 1
)
