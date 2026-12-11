# ADR 0023: Completing the command being typed

- Status: accepted, amended 2026-11-30 (history suggestions), 2026-12-01 (send gate), 2026-12-09 (project path suggestions), and 2026-12-11 (the prod guard is deferred to #814)
- Date: 2026-10-23

## Context

v0.4 completes commands from forked Fig specs on bash and zsh hosts. The
withfig/autocomplete specs (MIT, 715 commands) are TypeScript modules.
Many hold generators that run commands on the host, custom JavaScript,
and file templates. Fig ended in 2024 and the repository has not moved
since May 2025. A panel of two (architecture, and an advocate with
measurements) weighed the spec format, where matching runs, where the
typed line comes from, and the keys.

## Decisions

### Static specs, converted by hand, committed

`scripts/fig-to-json.mjs` converts 50 specs, the commands server work
reaches for, from a pinned commit (`specs/UPSTREAM`) into JSON. The JSON
keeps names, descriptions, subcommands, options and fixed values, and
nothing that runs: generators, custom functions, scripts and template
values go. The output is reviewed and committed, so no build runs
upstream code, and nothing is ever run on a host to complete a word. The
specs keep their MIT license (`REUSE.toml`, `LICENSES/MIT.txt`): 900 KB,
157 KB gzip, one lazily loaded chunk per command.

### Matching in the pane

The pane splits the line before the cursor into words, starting over
after `;`, `&&`, `|` and `$(`, and walks the command's spec. Commands
that run another (`sudo`) start over at it. It offers subcommands,
options not yet used, and an option's fixed values. A word that needs
quoting gets nothing, and so does a name that would need quoting. The
walk is O(w·f) for w words and a fan-out f below a few hundred: about
4 µs.

### Only where the shell says where the line starts

The line comes from the screen, from where the shell's OSC 133 B mark
put the cursor, to the cursor. Reading keys would miss what history,
Ctrl+R and the shell's own completion put on the line. Completion is
offered only while the shell waits at a marked prompt, on the normal
screen, not at a password prompt, and with nothing after the cursor.
A shell that marks no prompt gets none: guessing where a prompt ends
would complete the wrong word. So "bash and zsh hosts" means hosts whose
shell has OSC 133 integration. The marks are kept by the pane
(`ShellMarks`), with or without the history, which also fixes the AI
assistant's prompt check (ADR 0022) when the history is off. A B mark
counts only after a prompt's A, and Enter ends the prompt for a shell
that sends no C mark. Marks are a hint the host writes: a program can
print them, so they gate convenience, never a secret.

### The shell keeps its keys

The list opens only on a shortcut, Ctrl+Shift+Space. It takes no Tab,
arrow or Right key from a closed list. Ctrl+Space sends NUL, which Emacs
keys bind, and Right accepts zsh-autosuggestions' own suggestion. While
the list shows, Up and Down move in it, Enter or Tab take an entry, and
Esc closes it. Any other key closes it and reaches the shell as it would.
Taking an entry types the rest of the word and a space, without Enter,
as typed keys, broadcast like the rest of the word: the prod guard reads
the line at Enter as for any other. It types nothing if the line changed
since the list opened.

## Consequences

- No branch, pod, unit or file names: those need the host. The shell's
  own Tab still completes them.
- Hosts without OSC 133 get no completion until their shell is set up
  for it. Nor does a zsh with a right prompt or autosuggestions, which put
  text after the cursor.
- Combined short flags (`tar -xzf`) are not split, and an option's value
  after `=` is not offered.
- Upstream's `find` spec has BSD flags only.
- Some ops commands have no upstream spec (`journalctl`, `ip`, `ss`,
  `dnf`); adding one means writing its JSON.
- Updating the specs means running the converter on a newer pinned
  commit and reviewing the diff.

## Amendment: suggestions from history

Amended 2026-11-30. The Haven mockup shows a suggestion in dim text after the
cursor, taken from the host's history, in the style of fish and
zsh-autosuggestions. Those shells already draw their own; a second one from
Tauminus would sit on top of theirs, and writing it into the terminal would
change characters the shell rendered (spec 24). The rest of this ADR stands.

### Only where the shell has none

A suggestion shows only when every condition of completion above holds (a
marked OSC 133 prompt, the normal screen, not a password prompt, nothing after
the cursor) and the shell is bash or sh, which draw no suggestion of their
own. fish draws its own, zsh users get them from zsh-autosuggestions, and
PowerShell 7.2 and later shows PSReadLine predictions by default; Tauminus
cannot tell from the screen whether a zsh loaded the plugin, so those shells
get none from Tauminus and the two never take turns. The shell is the one the
pane started (the default shell per host, spec 22), not a guess from the
prompt.

### Drawn over the pane, never typed

The suggestion is an xterm.js decoration at the cursor, in the dim colour. It
is not written to the terminal buffer, so it never reaches scrollback, a
recording, the output ring (ADR 0022) or the prod guard's reading of the line.
Typing a character that does not match removes it.

### From the host's own history

Suggestions come from that host's history (ADR 0008), newest first, then the
host's snippets. History of one host never suggests on another. Nothing typed
at a password prompt is in the history, so it is never suggested. While the
vault is locked the sealed history cannot be read, and there are no
suggestions. A setting turns them off, per host or for the app.

### Keys

- Right and End at the end of the line accept the whole suggestion, and
  Ctrl+Right (⌥→ on macOS) accepts one word. At the end of a line these keys
  do nothing in bash, so taking them loses no shell key. Where the shell has
  its own suggestions Tauminus shows none and takes no key.
- Tab, Up, Down and Ctrl+R stay the shell's: its completion and its history.
- Before accepting, verify the host, prompt and typed prefix still match.
  Accepting types the rest like a completion entry, without Enter. It uses
  the current broadcast group and skips ineligible targets under ADR 0012
  and spec 15. The prod guard checks the resulting line at Enter (ADR 0006).

### Consequences

- Bash users get fish-style suggestions; fish, zsh and PowerShell users keep
  their shell's own. A shell started inside the pane (typing `zsh` in a bash
  pane) keeps the pane's setting until the next prompt mark from it; the
  integration marks tell the two apart only by their prompt, so a nested shell
  is a known gap.
- Matching is a prefix scan of at most the 5 000 newest commands per host,
  O(n) with n ≤ 5 000, under a millisecond.
- On a production host a suggestion can fill a dangerous command; the guard
  still reads it at Enter, the same as a typed one.

## Amendment: accepting goes through the send gate, and paths stay out

Amended 2026-12-01. Plan decisions D41 and D44 of
[the workspace rebuild](../plan/epic.md). Spec requirements:
[15-R4 and R5](../spec.md#15-snippets-autocomplete-broadcast). The decisions
above and the history amendment of 2026-11-30 stand, except where this section
says otherwise.

### The accept rule

Taking a completion entry and accepting a history suggestion are the same act
for the rules below. Each types text into the pane the list or the suggestion
belongs to, and into the other members of the broadcast group when one is on.

1. **Before anything is typed**, the pane checks again that the host, the
   prompt and the typed prefix are what they were when the list or the
   suggestion appeared. A line that changed in between types nothing. This is
   the rule of the original decision, now also for suggestions.
2. **Every target goes through the send gate**
   ([ADR 0012](0012-broadcast-input.md)), the source pane included. The gate
   reads each target's status at that moment and skips a target that is an
   agent session in Needs input, Unknown or stale. A skipped target is named in
   a notice, and the others receive the text. A gate that cannot answer skips
   the target. A skipped source types nothing and shows the list or
   suggestion as it was.
3. **The text goes in as typed keys**, through the pane's
   `TerminalController.type`, without Enter. Broadcast members receive the
   same keys and the authentication-prompt checks of ADR 0012 apply to each.
4. **The guard reads the line at Enter** ([ADR 0006](0006-prod-guard.md)), as
   for any typed line. Accepting never presses Enter, so a suggestion or an
   entry cannot run a command by itself.
5. **A confirmation does not apply.** A target skipped by the gate is not
   offered Confirm and send for an accept, since the text is a fragment of a
   line the user has not finished. The user types in that pane.

This changes one sentence of the history amendment. It said accepting "uses
the current broadcast group and skips ineligible targets under ADR 0012 and
spec 15". Ineligible now includes a target the gate refuses, and the source is
checked too.

Right, End and Ctrl+Right take a suggestion only while one shows. The
shortcut registry ([ADR 0040](0040-shortcuts-leave-shell-keys.md)) lists them
as keys of the suggestion: fixed, not rebindable, and passed to the terminal
the rest of the time. Opening the completion list stays Ctrl+Shift+Space, a
registry action.

### Paths stay out of completion

Completion offers no file or directory path, on any host and on This computer.
The sources are the committed static specs, the host's history and its
snippets, and nothing else. Nothing runs on a host to complete a word, and the
app does not read a file system to do it: a path needs the host's current
directory and its files, and a shell that sends OSC 133 marks does not send
its directory. The shell's own Tab completes paths.

- A history suggestion may contain a path, as the text of a past command. It
  is not a completion of the word being typed.
- An option's fixed values come from the spec only. A value that names a file
  gets nothing.
- Spec 15-R4 listed "paths" among the sources. The spec line and
  `docs/plan/requirements.md` are amended with this ADR to read "commands,
  arguments, history and snippets" and to say that no path is completed
  ([spec 15](../spec.md#15-snippets-autocomplete-broadcast)). The spec and
  this ADR agree.
- Branch, pod and unit names stay out for the same reason, as in the
  consequences above.

### Failure and restart

Both lists and suggestions are state of the pane. Nothing is stored, so a
restart, a crash or a webview remount leaves nothing to repair, and the pane
shows none until the next marked prompt. A history that cannot be read (the
vault is locked, the sealed file fails to open) gives no suggestion. A static
spec that fails to load gives no entries for its command. Neither stops the
shell's own keys.

### Consequences

- An accept into a broadcast group of 16 costs 16 gate reads, O(n) in
  targets, and 16 `type` calls. The list walk of O(w·f) and the history scan of
  at most 5 000 commands are unchanged.
- A user typing at an agent pane in Needs input is not offered a completion
  there (it is not at a marked shell prompt) and cannot have text pushed into
  that pane by a broadcast accept elsewhere.
- Users who expected file names in the list use the shell's Tab.

## Project file and directory suggestions

Amended 2026-12-09 after the owner approved project path suggestions in
[#693](https://github.com/KKloudTarus/tauminus/issues/693). This supersedes
the December 1 exclusion of file and directory names. Ctrl+Shift+Space reads
one directory inside the active pane's local or saved SSH project. The lookup
uses the passive project filesystem API and its entry and name-byte limits.
SSH uses a live connection. No completion runs a host program or opens a file.

The shell must send an OSC 7 file URI before the OSC 133 B input mark for
each prompt. The report belongs to the new prompt, after command completion
or the current prompt's A mark. A named URI identifies the SSH destination,
localhost on This computer, or the login shell's machine name from its first
marked prompt before input. An attached tmux control pane uses the saved SSH
destination and its own project. An anonymous URI cannot identify the host.
The pane still selects the project and transport. A missing report, a different host, a directory outside
the project, or a failed listing leaves the static suggestions available.
The app never substitutes the project's launch directory after a shell changes
directory. It offers ordinary unquoted argument words, excluding links,
parent traversal and names needing shell quoting. Literal punctuation such as the plus signs in
`libstdc++.so` is supported. Hidden entries need a dot prefix.

On a slow connection, the newest shortcut can reuse the same folder listing
when the shell echoes the rest of that argument. A fresh prompt or a different
project or folder invalidates the result. The menu holds at most 50 entries
including the static results. Accepting a
directory adds a slash so the user can complete the next component. Accepting
a file adds a space. Both use the typed-input send gate without Enter and
recheck the session, prompt, line, current directory and project. With the
menu closed, Tab still reaches the shell.

## Amendment: the prod guard is deferred to #814

Amended 2026-12-11 for issue #815. No guard reads the line at Enter until
[#814](https://github.com/KKloudTarus/tauminus/issues/814) brings the prod
guard back. Accepting a suggestion still never presses Enter, and the text
still goes in as typed keys through `TerminalController.type`.
