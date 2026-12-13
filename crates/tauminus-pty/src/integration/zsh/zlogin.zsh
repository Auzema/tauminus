# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Read by a login shell only. See zshenv.zsh.

if (( ${+__tauminus_user_zdotdir} )); then ZDOTDIR=$__tauminus_user_zdotdir; else unset ZDOTDIR; fi
[[ -r ${ZDOTDIR:-$HOME}/.zlogin ]] && builtin source "${ZDOTDIR:-$HOME}/.zlogin"
# The last file: ZDOTDIR stays where the user's files left it.
unset __tauminus_zdotdir __tauminus_user_zdotdir
