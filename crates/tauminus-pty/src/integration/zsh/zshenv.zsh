# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Tauminus shell integration for zsh. ZDOTDIR points to this folder, so zsh
# reads these files. Each reads the user's own file of the same name under
# the user's ZDOTDIR, and the last file zsh reads hands that ZDOTDIR back.
# zshrc.zsh marks prompts and commands (OSC 133) and reports the folder
# (OSC 7).

__tauminus_zdotdir=$ZDOTDIR
# Empty when the user has none. Never this folder, whose files would read
# themselves.
if [[ -n ${TAUMINUS_USER_ZDOTDIR-} && $TAUMINUS_USER_ZDOTDIR != "$__tauminus_zdotdir" ]]; then
    __tauminus_user_zdotdir=$TAUMINUS_USER_ZDOTDIR
fi
unset TAUMINUS_USER_ZDOTDIR

if (( ${+__tauminus_user_zdotdir} )); then ZDOTDIR=$__tauminus_user_zdotdir; else unset ZDOTDIR; fi
[[ -r ${ZDOTDIR:-$HOME}/.zshenv ]] && builtin source "${ZDOTDIR:-$HOME}/.zshenv"
if (( ${+ZDOTDIR} )); then __tauminus_user_zdotdir=$ZDOTDIR; else unset __tauminus_user_zdotdir; fi

if [[ -o interactive ]]; then
    ZDOTDIR=$__tauminus_zdotdir
else
    # No other file follows.
    unset __tauminus_zdotdir __tauminus_user_zdotdir
fi
