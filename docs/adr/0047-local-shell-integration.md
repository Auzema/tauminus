# ADR 0047: Local shells get the app's shell integration script

- Status: accepted
- Date: 2026-12-12

## Context

[Spec 7.1](../spec.md#71-tabs-and-panes) shows command blocks only when a
shell marks its prompts with OSC 133. Until now the app waited for the shell
to do that on its own. Most shells do not: bash, zsh, fish before 4.0 and
PowerShell mark nothing unless the user installs an integration script. PowerShell is the default shell on Windows, so blocks
never appeared there.

A terminal can get these marks without asking the user to install anything:
it starts the shell with a script of its own that reads the user's startup
files and then adds prompt and command hooks. Fish 4 sends OSC 133 itself.

## Decision

A local terminal the user types in starts with integration when the App value
of Shell integration (`terminal.shellIntegration`) is on, its default.
`LocalShell::integration` carries that request. Agents, Mosh and every other
caller of the PTY launcher leave it off.

`tauminus-pty` holds the scripts and decides per shell, by the program's file
name, how to load them:

| Shell | Start | Startup files |
|---|---|---|
| bash | `--init-file <script>`, with `TAUMINUS_SHELL_LOGIN` set to `1` for a login shell and empty otherwise | bash reads its system bashrc itself. The script reads `/etc/profile` and the first of `~/.bash_profile`, `~/.bash_login`, `~/.profile` for a login shell, and the logout files when it ends; `~/.bashrc` otherwise |
| zsh | `ZDOTDIR=<folder>`, with the user's own `ZDOTDIR`, or nothing, in `TAUMINUS_USER_ZDOTDIR` | Each file of the folder reads the user's file of the same name, and the last one zsh reads restores `ZDOTDIR`. A history file a system file put in the folder goes back under the user's `ZDOTDIR` |
| fish | `--init-command 'source <script>'` | Fish reads its own configuration first. The script adds marks on fish 3 only |
| PowerShell | `-NoExit -Command ". ([scriptblock]::Create([IO.File]::ReadAllText('<script>')))"`, and `-Login` first for pwsh as the Unix login shell | PowerShell runs the profile first. The script is read as text, so the execution policy, which governs script files, does not block it. It leaves a session in constrained language alone |

Each script then marks the prompt start (A), the input start (B), the command
start (C) and its end with the status (D;n), reports the folder (OSC 7), and
names the shell once (OSC 1337 `ShellIntegrationVersion`). The user's prompt
still sees the command's status. The folder is reported between A and B, as
part of the prompt: the app takes a report only after D or A, so that one a
running program prints is not taken for the shell's, and a line that ran
nothing, or a bash without PS0, sends no D. bash and zsh put the report in
`PS1` as text, percent-encoded so that the prompt's own expansions find
nothing in it, with a host name the app would not take left out. Before
the next prompt they take every mark and report off again, wherever a tool
such as a virtualenv put its own text and whatever copy of `PS1` it put
back, and keep `PS1` from the environment again, since such a tool exports
it. fish reports the folder from its prompt event too when the user
defines a prompt after the script, which then has no marks.

A shell started with arguments the app does not give (a command, a script,
`--rcfile`) starts exactly as asked. So do WSL's `bash.exe`, `sh`, `cmd.exe`
and any other shell.

The scripts are written under the app's local data folder, in
`shell-integration/`, before a shell needs them, and rewritten whenever a file
differs from the build's or is not a file of the user's own. On Unix the
folders are created with mode 0700; a folder there already must be the user's
own and not a link, and is closed again if others could write to it. On
Windows the folder keeps the permissions of the user's local app data. If a
folder cannot be trusted or a file cannot be written, the shell starts
without integration.

The scripts keep the user's shell working as it did:

- bash's first prompt hook hands the command's status on to the user's
  prompt commands, but not under `set -e`, where a failed status would end
  the shell. A user's `ERR` trap is set aside while the prompt is drawn, so
  it fires once per failed command, as without the script. zsh gives each
  hook the status itself, so its hooks return none, and `ZERR` fires once.
- The prompt variables are not exported: a shell started from the pane
  would inherit the hooks' names and marks without the hooks.
- PowerShell reports a native program's exit code even when it repeats the
  last one, and 1 for a failed cmdlet.
- The zsh files work under `nounset` and `shwordsplit`; the PowerShell script
  under a profile's strict mode.
- Git Bash, MSYS2 and Cygwin report a folder by its Windows name, which
  `cygpath` gives once per folder.

A Windows build of bash, zsh or fish found by the shell check starts with
`-l`, as other terminals start Git Bash: its `/etc/profile` is what puts
`/usr/bin` on `PATH`. It gets `CHERE_INVOKING=1`, so MSYS2's and Cygwin's
profile stay in the folder the pane opened in.

## Consequences

- PowerShell, bash, zsh and fish 3 show command blocks with no setup. The
  pane stays a plain terminal: commands are typed at the shell's own prompt.
- SSH hosts are out of scope. Their shells mark prompts only when the user
  sets that up on the host.
- Turning Shell integration off stops both the scripts for new shells and the
  pane's reading of marks.
- A user's own integration script (iTerm2, kitty) may also send marks. The
  pane already ignores a B without an A before it.
- A bash login shell is emulated: `login_shell` stays off, and bash has read
  its system bashrc before `/etc/profile` reads it again. bash before 4.4
  (macOS `/bin/bash`) has no PS0, and PowerShell without PSReadLine reads the
  line itself: both get marked prompts but no command blocks.
- The execution policy does not apply to the PowerShell script, as it does
  not to a profile's own dot-sourced text. Only a program running as the user
  can change the file, and such a program can change the profile as well.
- Clearing the screen drops the blocks it blanked, including the command that
  cleared it: `clear && make` shows `make`'s output without a block.
- PowerShell does not say which part of a failed command failed, so its exit
  code is a guess from `$LASTEXITCODE` and the error records. Two rare cases
  are wrong: a cmdlet failing with `-ErrorAction Ignore` after a program
  failed shows that program's code, and `Get-Item x; cmd /c exit 5` after the
  same program failed with 5 shows 1.
- A child shell no longer inherits a `PS1` or `PROMPT_COMMAND` the user
  exported, and a failing entry of the user's own `PROMPT_COMMAND` does not
  fire their `ERR` trap right after a failed command. Both are the cost of
  keeping the hooks to the pane's own shell.
