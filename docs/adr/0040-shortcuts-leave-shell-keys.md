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
- On macOS, `⌘K` clears the scrollback in terminals in general.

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

## Amendment: the default table, one registry, and the editor and settings keys

Date: 2026-12-01. Plan decisions D6 and D7 of [the workspace rebuild](../plan/epic.md).

### One registry

`features/keymap/keymap.ts` is the only table of app actions and their
defaults. Labels in menus, tooltips and the command palette, the matching of a
key press, and the Settings editor all read it, so the three never disagree. A
test fails when a listed action has no handler (plan issue `M2-12`). The two
older tables (8 ids and 14 ids) are merged into it.

### Defaults

| Action | Windows and Linux | macOS | Applies |
|---|---|---|---|
| Command palette | Ctrl+Shift+P | ⌘⇧P | everywhere |
| New local terminal | Ctrl+Shift+T | ⌘T | everywhere |
| Quick connect | Ctrl+Shift+O | ⌘⇧O | everywhere |
| Close tab | Ctrl+Shift+W | ⌘W | everywhere |
| Split right | Ctrl+Shift+D | ⌘D | a pane has focus |
| Split down | Ctrl+Shift+E | ⌘⇧D | a pane has focus |
| Maximise pane | Ctrl+Shift+Enter | ⌘⇧Enter | a pane has focus |
| Close pane | Ctrl+Shift+X | ⌘⇧X | a pane has focus |
| Next and previous tab | Ctrl+Tab, Ctrl+Shift+Tab (also Ctrl+PageDown, Ctrl+PageUp) | ⌘⇧], ⌘⇧[ (also Ctrl+Tab, Ctrl+Shift+Tab) | everywhere |
| Focus the pane left, right, up, down | Alt+Arrow | ⌘⌥Arrow | a pane has focus |
| Move the pane left, right, up, down (swap with its neighbour) | Alt+Shift+Arrow | ⌘⌥⇧Arrow | a pane has focus |
| Pane layout: split a single pane, else the next layout | Ctrl+Shift+\ | ⌘\ | a pane has focus |
| Equalize pane sizes | unbound | unbound | a pane has focus |
| Copy and paste in the terminal | Ctrl+Shift+C, Ctrl+Shift+V | ⌘C, ⌘V | a terminal has focus |
| Move tab left and right | Ctrl+Shift+PageUp, Ctrl+Shift+PageDown | ⌘⇧←, ⌘⇧→ | everywhere |
| Toggle the sidebar (tree and icon rail) | Ctrl+Shift+H | ⌘⇧H | everywhere |
| Clear the scrollback | Ctrl+Shift+K | ⌘K | a terminal has focus |
| Go to the previous and next command | Ctrl+Up, Ctrl+Down | ⌘↑, ⌘↓ | a shell pane with finished commands, on its normal screen; else the key goes to the terminal |
| Search history | Ctrl+Shift+R | ⌘⇧R | anywhere in the window outside a dialog |
| Fill the saved password | Ctrl+Shift+L | ⌘⇧L | a terminal has focus |
| Command completion | Ctrl+Shift+Space | Ctrl+Shift+Space | a terminal has focus |
| Save the open file | Ctrl+S | ⌘S | the editor has focus only |
| Settings | Ctrl+, | ⌘, | everywhere |

Three rules sit behind the table:

- **Save applies only while the editor has focus.** A terminal never loses
  Ctrl+S, which a shell uses to stop output (XOFF). The binding is a property of
  the editor, not of the window.
- **Pane layout** uses `Ctrl+Shift+\` on Windows and Linux and `⌘\` on macOS.
  It splits a single pane or cycles through layouts when the tab has multiple panes.
  Plain `Ctrl+\` passes through to the terminal and can send SIGQUIT on Unix.
  Split right stays Ctrl+Shift+D and split down Ctrl+Shift+E.
- **Moving between commands** takes Ctrl+Up and Ctrl+Down, which readline,
  zle, fish and PSReadLine leave unbound by default, as VS Code's terminal does. Only
  while the pane has finished commands on its normal screen: a full-screen
  program, or a shell that marks no commands, still gets the key.
- **Settings is the one allowed exception to the Ctrl+Shift rule.** Ctrl+, has no
  encoding in the terminal protocol Tauminus uses today (a classic terminal
  cannot send a comma with Ctrl held), so the shell loses nothing. Extended
  keyboard protocols such as xterm's modified keys can encode Ctrl+punctuation.
  If Tauminus turns one on for a session, Settings warns that the terminal
  would receive this key, as it does for any bound key. On macOS it is ⌘, as in
  every app there.

### Keys passed to the terminal

Interrupt (Ctrl+C), clear screen (Ctrl+L) and reverse search (Ctrl+R) are listed
in the registry as "passed to the terminal". They are not the app action
**Clear the scrollback**: Ctrl+L asks the shell to redraw its screen, while the
app action empties the terminal's scrollback buffer. They show in the Settings editor,
they cannot be rebound, and no app action takes them.

Every action of the current registry that the table does not name has no default
binding and is reachable from the command palette or Settings. The AI actions
(`ai.ask`, `ai.explain`, `ai.settings`) leave with the assistant (plan issue
`M1-04`).

### Consequences

- The Settings editor shows one list. A user rebinding an action sees a clash
  with another action, and a warning when the key would be taken from the
  terminal.
- Moving the old tables into one registry and adding the missing handlers
  (close tab, maximise, the terminal rows) is plan issue `M2-12`. The editor for
  bindings is `M9-08`.
