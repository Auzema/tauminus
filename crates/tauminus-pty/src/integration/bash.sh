# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Tauminus shell integration for bash, read with --init-file in place of
# ~/.bashrc. It reads the user's own startup files first, then marks each
# prompt and command (OSC 133) and reports the folder (OSC 7), which the
# app's command blocks read.

__tauminus_login=${TAUMINUS_SHELL_LOGIN-}
unset TAUMINUS_SHELL_LOGIN
if [ -n "$__tauminus_login" ]; then
    # A login shell's files, as bash reads them without --init-file, and
    # the logout files when it ends. A trap of the user's own replaces this.
    # bash has read its system bashrc already, as it does for any shell
    # that is not a login shell, and login_shell stays off.
    trap '[ -r /etc/bash.bash_logout ] && . /etc/bash.bash_logout; [ -r ~/.bash_logout ] && . ~/.bash_logout' EXIT
    if [ -r /etc/profile ]; then . /etc/profile; fi
    if [ -r ~/.bash_profile ]; then . ~/.bash_profile
    elif [ -r ~/.bash_login ]; then . ~/.bash_login
    elif [ -r ~/.profile ]; then . ~/.profile
    fi
elif [ -r ~/.bashrc ]; then
    # bash has read its system bashrc (/etc/bash.bashrc) itself.
    . ~/.bashrc
fi
unset __tauminus_login

if [[ $- == *i* && -z ${__tauminus_marks-} ]]; then
    __tauminus_marks=1
    __tauminus_ran=
    __tauminus_status=0
    __tauminus_end='\[\e]133;B\a\]'

    # The folder's report (OSC 7) as prompt text: file://host/path, each
    # byte outside a safe set percent-encoded, so that neither the prompt's
    # escapes nor promptvars can read anything into it. On Windows (Git
    # Bash, MSYS2, Cygwin) the folder goes by its Windows name, C:/x for /c/x
    # and for /tmp, asked of cygpath once per folder; one with none (a
    # network share) is not reported.
    __tauminus_folder() {
        local LC_ALL=C path=$PWD out= ch n i host=${HOSTNAME-}
        __tauminus_here=
        if [[ ${OSTYPE-} == msys* || ${OSTYPE-} == cygwin* ]]; then
            if [[ $PWD != "${__tauminus_pwd-}" ]]; then
                __tauminus_pwd=$PWD
                __tauminus_win=$(cygpath -m -- "$PWD" 2>/dev/null) || __tauminus_win=
            fi
            [[ $__tauminus_win == [A-Za-z]:/* ]] || return 0
            path=/$__tauminus_win
        fi
        for ((i = 0; i < ${#path}; i++)); do
            ch=${path:i:1}
            case $ch in
                [-/._~:A-Za-z0-9]) out+=$ch ;;
                *)
                    printf -v n '%d' "'$ch"
                    printf -v ch '%%%02X' $((n & 255))
                    out+=$ch
                    ;;
            esac
        done
        if [[ $host == *[!-A-Za-z0-9.]* ]]; then host=; fi
        __tauminus_here='\[\e]7;file://'$host$out'\a\]'
    }

    # First in PROMPT_COMMAND, after the status is kept and a user's ERR
    # trap set aside: returns the status, so the user's own prompt commands
    # still see it in $?. Not under set -e, where a failed status would end
    # the shell.
    __tauminus_pass() {
        [[ $- != *e* ]] || return 0
        return $__tauminus_status
    }

    # Last in PROMPT_COMMAND, after a theme has set PS1: ends the command,
    # and marks where the prompt and the input start with the folder's
    # report between them, where the app takes it even after a line that ran
    # nothing. Every mark and report already in PS1 comes off first,
    # wherever a tool such as a virtualenv put its own text, and whatever
    # copy of PS1 it put back. A tool may export PS1 again, so it is kept to
    # this shell again. Then it puts back the user's ERR trap. Bash gives PS1
    # the command's $? itself.
    __tauminus_prompt() {
        local status=$__tauminus_status head='\[\e]133;A\a\]' rest report
        if [[ -n $__tauminus_ran ]]; then
            printf '\e]133;D;%s\a' "$status"
            __tauminus_ran=
        fi
        __tauminus_folder
        # Each pass goes by what the cut took. nocasematch changes [[ ]] but
        # not the cut, so a test with [[ ]] could match a mark the cut never
        # takes off, and loop for ever.
        while rest=${PS1#*"$head"}; [[ $rest != "$PS1" ]]; do
            # A report is percent-encoded, so its first BEL ends it. A user's
            # own, ended otherwise, has other text before that BEL and stays.
            report=${rest%%'\a\]'*}
            if [[ $rest == '\[\e]7;'* && $report != *'\['*'\['* ]]; then
                rest=${rest#*'\a\]'}
            fi
            PS1=${PS1%%"$head"*}$rest
        done
        # Under nocasematch ${PS1//...} would also take text that is the
        # end mark but for its case; the cut never does.
        while rest=${PS1#*"$__tauminus_end"}; [[ $rest != "$PS1" ]]; do
            PS1=${PS1%%"$__tauminus_end"*}$rest
        done
        PS1=$head$__tauminus_here$PS1$__tauminus_end
        export -n PS1
        if [[ -n ${__tauminus_err-} ]]; then
            eval "$__tauminus_err"
            __tauminus_err=
        fi
    }

    # PS0 (bash 4.4) prints when a command starts. Its array index sets
    # __tauminus_ran in this shell and prints nothing; without promptvars it
    # would print as it is written.
    if ((BASH_VERSINFO[0] > 4 || (BASH_VERSINFO[0] == 4 && BASH_VERSINFO[1] >= 4))) && shopt -q promptvars; then
        PS0='${__tauminus_none[__tauminus_ran=1]-}\e]133;C\a'${PS0-}
    fi

    # The shell's name, for the app's completions.
    printf '\e]1337;ShellIntegrationVersion=1;shell=bash\a'

    # Kept to this shell: a bash started from it would inherit the hooks'
    # names and marks, but not the hooks.
    export -n PROMPT_COMMAND PS0 PS1

    # A user's ERR trap has fired for a failed command already: it is set
    # aside until the prompt is drawn, so that the status passed on does not
    # fire it again. Bash shows the trap here, but not inside a function.
    __tauminus_first=('__tauminus_status=$?'
        '((__tauminus_status)) && __tauminus_err=$(trap -p ERR) && trap - ERR'
        __tauminus_pass)
    if [[ $(declare -p PROMPT_COMMAND 2>/dev/null) == "declare -a"* ]]; then
        PROMPT_COMMAND=("${__tauminus_first[@]}" "${PROMPT_COMMAND[@]}" __tauminus_prompt)
    else
        printf -v PROMPT_COMMAND '%s\n' "${__tauminus_first[@]}" "${PROMPT_COMMAND-}"
        PROMPT_COMMAND+=__tauminus_prompt
    fi
    unset __tauminus_first
fi
