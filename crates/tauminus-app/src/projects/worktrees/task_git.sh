# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# PATH in this shell is fixed by the caller. The login account's PATH is only data.
# Resolve aliases before checking ownership and keep the physical path for launch.
project=$1
checkout=$2
shift 2
brew=/opt/homebrew
uid=$(id -u) || exit 1
trusted_install() {
    test -f "$1" && test -x "$1" || return 1
    resolved=$(realpath "$1" 2>/dev/null && printf .) ||
        resolved=$(readlink -f "$1" 2>/dev/null && printf .) || return 1
    git=${resolved%??}
    case "$git" in *[[:cntrl:]]*) return 1;; /*) ;; *) return 1;; esac
    test -f "$git" && test -x "$git" || return 1
    # Homebrew's Apple Silicon prefix is itself a Git checkout. Recognize only
    # the installed Git formula's active keg, never an arbitrary file in the prefix.
    brew_prefix=
    keg=${git%/bin/git}
    rack=${keg%/*}
    if test "$git" = "$keg/bin/git" && test "$rack" = "$brew/Cellar/git" &&
        test -f "$keg/INSTALL_RECEIPT.json" && ! test -L "$keg/INSTALL_RECEIPT.json" &&
        test "$brew/opt/git" -ef "$keg"; then
        brew_prefix=$brew
    fi
    p=$git
    while :; do
        if test "$p" -ef "$project" || test "$p" -ef "$checkout"; then return 1; fi
        # BSD and GNU stat both report octal permission bits with these formats.
        attrs=$(stat -c '%u:%g:%a' "$p" 2>/dev/null) ||
            attrs=$(stat -f '%u:%g:%Lp' "$p" 2>/dev/null) || return 1
        case "${attrs%%:*}" in 0|"$uid") ;; *) return 1;; esac
        group_mode=${attrs#*:}
        mode=${attrs##*:}
        case "$mode" in
            ''|*[!0-7]*|*[2367]) return 1;;
            *[2367]?)
                # Homebrew's installer creates admin-writable directories on macOS.
                test -n "$brew_prefix" && test -d "$p" && test "${group_mode%:*}" = 80 &&
                    test "$(uname -s)" = Darwin || return 1
                case "$p" in "$brew_prefix"|"$brew_prefix"/*) ;; *) return 1;; esac
                ;;
        esac
        if test "$p" != "$brew_prefix" && { test -e "$p/.git" || test -L "$p/.git"; }; then
            return 1
        fi
        test "$p" = / && break
        p=${p%/*}
        p=${p:-/}
    done
    printf '%s\n' "$git"
}

rest=${TAUMINUS_OLDPATH-}:
while test -n "$rest"; do
    dir=${rest%%:*}
    rest=${rest#*:}
    case "$dir" in /*) trusted_install "${dir%/}/git" && exit 0;; esac
done
# A host with no eligible PATH entry can still use a verified system installation.
for candidate do
    trusted_install "$candidate" && exit 0
done
exit 1
