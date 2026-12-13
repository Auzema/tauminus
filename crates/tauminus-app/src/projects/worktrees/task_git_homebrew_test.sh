#!/bin/sh
# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later
set -eu
PATH=/usr/bin:/bin
export PATH
cd "$1"
scratch=$(pwd -P)
prefix="$scratch/Homebrew prefix"
keg="$prefix/Cellar/git/2.54.0"
project="$scratch/project"
task="$scratch/project-task-one"
mkdir -p "$keg/bin" "$prefix/.git" "$prefix/opt" "$prefix/bin" "$project/.git" "$task/.git"
touch "$keg/INSTALL_RECEIPT.json"
printf '%s\n' '#!/bin/sh' 'exit 0' > "$keg/bin/git"
cp "$keg/bin/git" "$task/git"
chmod 755 "$keg/bin/git" "$task/git"
ln -s ../Cellar/git/2.54.0 "$prefix/opt/git"
ln -s ../Cellar/git/2.54.0/bin/git "$prefix/bin/git"
ln -s "$task/git" "$scratch/fallback"
# Keep the real resolver and filesystem links. Relocate its system prefix and supply
# BSD stat replies for a standard macOS admin-owned, group-writable prefix.
probe=$(printf '%s\n' "$2" | sed 's|^brew=/opt/homebrew$|brew=$prefix|')
select_git() (
    stat() {
        test "$1" = -f && test "$2" = '%u:%g:%Lp' || return 1
        case "$3" in
            "$prefix"|"$prefix/Cellar") printf '0:%s:%s\n' "$fixture_group" "$fixture_mode";;
            *) printf '0:0:755\n';;
        esac
    }
    uname() { printf '%s\n' "$system"; }
    TAUMINUS_OLDPATH="$prefix/bin"
    set -- "$1" "$2" "$scratch/fallback"
    eval "$probe"
)
refuses() {
    if output=$(select_git "$1" "$2"); then
        printf 'unexpected Git for %s: %s\n' "$3" "$output" >&2
        exit 1
    fi
    test -z "$output"
}
system=Darwin fixture_group=80 fixture_mode=775
selected=$(select_git "$project" "$task")
test "$selected" = "$keg/bin/git"
refuses "$prefix" "$task" 'selected project in Homebrew'
refuses "$project" "$keg" 'selected task in Homebrew'
fixture_group=20
refuses "$project" "$task" 'non-admin group'
fixture_group=80 fixture_mode=777
refuses "$project" "$task" 'world-writable prefix'
fixture_mode=775 system=Linux
refuses "$project" "$task" 'group 80 on a different OS'
system=Darwin
mv "$keg/INSTALL_RECEIPT.json" "$keg/saved-receipt"
refuses "$project" "$task" 'missing receipt and fallback alias into task'
mv "$keg/saved-receipt" "$keg/INSTALL_RECEIPT.json"
mv "$prefix/opt/git" "$prefix/opt/saved"
refuses "$project" "$task" 'inactive keg'
