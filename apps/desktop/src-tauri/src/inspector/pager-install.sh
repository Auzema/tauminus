# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

set -eu
umask 077
digest=$1
size=$2
uid=$(id -u)
filename=".tauminus-pager-$digest"

# Read the fixed payload once, even if two preparations run concurrently.
# /tmp already holds the pager snapshot. This file contains only bundled code.
tmp=$(physical_dir /tmp) || exit 1
stage=$(mktemp -d "${tmp%.}/tauminus-install.XXXXXXXX")
trap 'rm -f "$stage/payload"; rmdir "$stage"' EXIT
trap 'exit 1' HUP INT TERM
head -c "$size" > "$stage/payload"
sum=$(sha256sum < "$stage/payload")
[ "${sum%% *}" = "$digest" ] || exit 1
locate_reader "$digest" >/dev/null && exit 0

publish() (
    checked=$(reader_dir "$1" 2>/dev/null) || exit 1
    cd -P "${checked%.}" || exit 1
    if [ -e "$filename" ] || [ -L "$filename" ]; then
        # A cached helper on a noexec mount can be safely skipped. A runnable
        # entry with unexpected contents is an error, never replace it.
        verified_reader "./$filename" "$digest" || exit 2
        reader_runs "./$filename" || exit 1
        exit 0
    fi
    own=$(mktemp -d .tauminus-pager-stage.XXXXXXXX) || exit 1
    trap 'rm -f "$own/reader"; rmdir "$own"' EXIT
    cat "$stage/payload" > "$own/reader" || exit 1
    chmod 700 "$own/reader" || exit 1
    reader_runs "./$own/reader" || exit 1
    # No replacement. The winner of a concurrent install must pass verification.
    ln -T "$own/reader" "$filename" 2>/dev/null || [ -f "$filename" ] || exit 1
    locate_reader "$digest" >/dev/null || exit 2
)

for parent in home /tmp /var/tmp; do
    if [ "$parent" = home ]; then
        dir=${HOME:-}
        case "$dir" in /*) ;; *) continue ;; esac
    else
        path=$(physical_dir "$parent") || continue
        dir="${path%.}/.tauminus-pager-$uid"
        mkdir -m 700 "$dir" 2>/dev/null || :
        [ ! -L "$dir" ] && [ -d "$dir" ] || continue
    fi
    status=0
    publish "$dir" || status=$?
    case "$status" in 0) exit 0 ;; 2) exit 1 ;; esac
done
exit 1
