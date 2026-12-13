# SPDX-FileCopyrightText: 2026 Tauminus contributors
# SPDX-License-Identifier: GPL-3.0-or-later

# Tauminus shell integration for fish, read with --init-command after the
# user's own configuration. It marks each prompt and command (OSC 133) and
# reports the folder (OSC 7), which the app's command blocks read. Fish 4 sends both itself, so it only gets the shell's name.

if status is-interactive; and not set -q __tauminus_named
    set -g __tauminus_named 1
    # The shell's name, for the app's completions.
    printf '\e]1337;ShellIntegrationVersion=1;shell=fish\a'
end

if status is-interactive; and not set -q __tauminus_marks; and string match -qr '^[0-3]\.' -- $version
    set -g __tauminus_marks 1
    set -g __tauminus_ran 0
    set -g __tauminus_status 0

    # file://host/path, each byte outside a safe set percent-encoded. On
    # Windows (MSYS2, Cygwin) the folder goes by its Windows name, asked of
    # cygpath once per folder; one with none is not reported.
    if command -q cygpath; and string match -qr '^(MSYS|MINGW|CYGWIN)' -- (uname)
        set -g __tauminus_windows 1
    end
    function __tauminus_folder
        set -l folder $PWD
        if set -q __tauminus_windows
            if test "$PWD" != "$__tauminus_pwd"
                set -g __tauminus_pwd $PWD
                set -g __tauminus_win (cygpath -m -- $PWD 2>/dev/null)
            end
            string match -qr '^[A-Za-z]:/' -- "$__tauminus_win"; or return 0
            set folder /$__tauminus_win
        end
        set -l host $hostname
        string match -qr '^[-A-Za-z0-9.]*$' -- $host; or set host ''
        printf '\e]7;file://%s%s\a' $host (string escape --style=url -- $folder)
    end

    function __tauminus_start --on-event fish_preexec
        set -g __tauminus_ran 1
        printf '\e]133;C\a'
    end

    function __tauminus_end --on-event fish_postexec
        set -g __tauminus_status $status
    end

    # Once per prompt, before it is drawn: ends the command. A redraw of the
    # same prompt does not end it again. A prompt the user defines after this
    # file, which has no marks of ours, still gets the folder's report, after
    # the command's end, where the app takes it.
    set -g __tauminus_file (status current-filename)
    function __tauminus_prompt --on-event fish_prompt
        if test $__tauminus_ran = 1
            printf '\e]133;D;%s\a' $__tauminus_status
            set -g __tauminus_ran 0
        end
        set -l where (functions --details fish_prompt)
        if test "$where" != "$__tauminus_file"
            __tauminus_folder
        end
    end

    function __tauminus_with_status
        return $argv[1]
    end

    # Marks where the prompt and the input start, around the user's prompt,
    # which still sees the command's status, and reports the folder between
    # them, where the app takes it even after a line that ran nothing.
    if functions -q fish_prompt
        functions -c fish_prompt __tauminus_user_prompt
        function fish_prompt
            set -l last $status
            printf '\e]133;A\a'
            __tauminus_folder
            __tauminus_with_status $last
            __tauminus_user_prompt
            printf '\e]133;B\a'
        end
    end
end
