# ADR 0040: App shortcuts leave the shell's keys alone

- Status: accepted
- Date: 2026-11-30

## Context

The team spec proposes `Ctrl+K` for the command palette and `Ctrl+T` for a new
local terminal on Windows and Linux. In a terminal those keys already belong to
the program running in it:

- `Ctrl+K` kills to the end of the line in bash, zsh and fish (readline and
  zle), and in Emacs-style editors.
- `Ctrl+T` transposes characters in bash and zsh, and fzf binds it to file
  search.
- On macOS, `⌘K` clears the scrollback in Terminal.app and iTerm2.

An app shortcut on these keys is never sent to the shell, so a user loses an
editing key they rely on many times a day. v0.1 already chose `Ctrl+Shift+P`
for the palette on Windows and Linux for this reason (roadmap v0.1).

## Decision

- On Windows and Linux, app shortcuts that work while a terminal has focus use
  `Ctrl+Shift` (palette `Ctrl+Shift+P`, new local terminal `Ctrl+Shift+T`,
  quick connect `Ctrl+Shift+O`) or a function key. A plain `Ctrl+letter` is
  left to the terminal.
- On macOS, app shortcuts use `⌘`, which terminals do not receive. The
  palette is `⌘⇧P`, keeping `⌘K` for clearing the scrollback as other macOS
  terminals do; a new local terminal is `⌘T`.
- Every binding can be changed in Settings, which names a clash with another
  command and marks keys that would be taken from the terminal.
- Labels are generated from the binding in effect, so what the UI shows always
  matches the key that works.

## Consequences

- The spec's `Ctrl+K` and `Ctrl+T` become `Ctrl+Shift+P` and `Ctrl+Shift+T` on
  Windows and Linux, and `⌘K` becomes `⌘⇧P` on macOS. These are the defaults
  in `features/keymap/keymap.ts` today.
- A user who prefers `Ctrl+K` can bind it, and Settings warns that the shell
  will no longer receive it.
