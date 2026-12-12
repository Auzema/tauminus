# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Read by a login shell only. See zshenv.zsh.

if (( ${+__tauminus_user_zdotdir} )); then ZDOTDIR=$__tauminus_user_zdotdir; else unset ZDOTDIR; fi
[[ -r ${ZDOTDIR:-$HOME}/.zprofile ]] && builtin source "${ZDOTDIR:-$HOME}/.zprofile"
if (( ${+ZDOTDIR} )); then __tauminus_user_zdotdir=$ZDOTDIR; else unset __tauminus_user_zdotdir; fi
ZDOTDIR=$__tauminus_zdotdir
