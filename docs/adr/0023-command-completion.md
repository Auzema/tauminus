# ADR 0023: Completing the command being typed

- Status: accepted, amended 2026-11-30 (history suggestions)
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
