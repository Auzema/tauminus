# ADR 0037: Agent status from evidence

- Status: accepted, amended 2026-11-30 (two layers, OSC 7501, screen rules), amended 2026-12-01 (herdr-core carries the OSC 7501 kind; a runtime that keeps its sessions keeps its instance), amended 2026-12-02 (spike `M5-01` results: one journal per host, Codex hook trust, OSC 7501 per agent and through tmux)
- Date: 2026-11-30

## Context

The Agents list, the tab marks and the Needs input count only help if they are
true. A terminal shows bytes; it does not say whether an agent is working,
waiting for an answer or done. Guessing from silence or from a spinner in the
output gives wrong states: an agent thinking for two minutes looks idle, and a
closed tab looks finished.

Agent CLIs and runtimes expose real signals, with different coverage:

| Source | What it carries |
|---|---|
| Claude Code hooks: `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `Notification`, `Stop`, `SessionEnd` | JSON on the hook command's stdin |
| Codex `notify` program (`agent-turn-complete`), `codex exec --json`, approval requests from its app server | JSON |
| OSC 7501, the open status protocol herdr-core reads: `idle`, `working`, `done`, `blocked`, `error` | An escape sequence the agent writes |
| OSC 9 and OSC 777 notifications, BEL | An escape sequence the agent writes |
| The visible end of the screen, matched by rules per agent | Text the CLI rendered |
| Process exit | An exit status |

The team's functional spec (Tauminus Spec, section 2) splits what an agent is
doing now from how its last turn ended, and ranks the sources. This amendment
adopts both.

## Decision

### Two layers

A session always carries two independent values, plus metadata:

- **Activity now:** Starting, Working, Needs input, Idle, Cancelling, Unknown.
  Needs input has a kind (permission, question or sign-in) when the source
  gives one.
- **Result of the last turn:** none, Completed, Failed, Cancelled,
  Interrupted, Unconfirmed.
  - No result means not known, never success.
  - Completed needs evidence of success; a turn that ended without it is
    Unconfirmed.
  - Interrupted means the agent stopped or died without anyone asking.
  - Cancelled follows only a confirmation; Cancelling falls back to the
    previous activity, with the reason, when none comes. The wait is a view
    state, amended 2026-12-02 below.
- **Unseen:** Completed and Failed stay marked unseen until the user opens the
  session, counted per device.
- **Changed at**, **confirmed at**, and **source** track the last change and
  the latest accepted report of the current status. Repeated reports update
  confirmation time, which the Agents list shows.

A pure state machine in `tauminus-domain`, `apply(state, evidence) -> state`,
changes either layer only when evidence arrives. No timer and no silence moves
it. Closing a tab is not Completed, a lost connection is not Cancelled or
Interrupted, and a live process is not Working. Sending input to an Idle
session still needs the user, since Idle only says the agent waits for a task.

Connection state and freshness are separate fields of the host (live, or
cached with the time last known). A lost connection marks the session's state
stale; it does not change it.

### Sources and their rank

1. The agent CLI's own hooks or official integration.
2. OSC 7501 reports.
3. Screen rules: a versioned rule set per agent, matched against the end of
   the terminal buffer in the backend (never the part the user scrolled to),
   updatable and overridable per host.
4. Process only: the session shows Unknown.

A live hook source wins over screen rules; when the process exits, the hook
loses its precedence. A report older than one already applied from the same
source is ignored. Screen rules may set the activity but never a Completed
result: a turn they see end is Unconfirmed. OSC 9, OSC 777 and BEL count as
weak evidence for Needs input only.

Screen rules need the rendered tail of the terminal. The raw output ring
from ADR 0022 can still contain text erased by a redraw, so the backend keeps
a headless screen model per agent pane, fed from the same bytes, and the rules
read its last rows. Terminal bytes still never enter React state. Without a
current screen or stronger evidence, show Unknown. Sending input is governed
separately by [ADR 0038](0038-agents-on-guarded-hosts.md#no-input-without-the-users-say).

**Explain status** in Session info shows the source in use, the rule that
matched and the evidence.

### Hooks without editing the user's files

Tauminus does not write into `~/.claude/settings.json` or any other user
config on the host without asking. Where the CLI accepts a per-run override,
each launch passes one: Claude Code takes a settings file or inline JSON with
`--settings`, and Codex takes `-c key=value` overrides. Amended 2026-12-02:
Codex runs `-c hooks` only with a flag that needs the user's yes, and `notify`
is dropped as evidence. An agent whose hooks can only live in its user config
gets an entry there after the user's yes in preflight, and the entry is listed in the
host's settings so it can be removed. The hook command appends one JSON line
per event to `~/.local/state/tauminus/agents/<session>.jsonl` on the host,
mode 0600. Amended 2026-12-02: one journal per host replaces the file per
session.

The desktop reads that file over an SSH exec channel from a byte offset. On
reconnect it first fetches the session's full current state, then continues
from the offset, so events written while the laptop slept arrive in order. If
events were lost, it fetches the full state again. No daemon is needed.

### Session identity

A session is identified by host, runtime instance (an id for each install or
start of tmux or herdr-core on that host; a core that keeps its terminals
across a restart keeps its instance, [ADR 0044](0044-runtimes-and-herdr.md))
and the id the runtime gives the session. A reinstalled runtime, or another runtime answering at the same
place, is reported to the user and never merged with the old sessions. The
agent CLI's own conversation reference (for `claude --resume`, `codex resume`)
is stored apart and used only to resume a conversation, never as the session's
identity.

### Where the code lives

- `tauminus-domain`: the two-layer state machine, the rank rules, and pure
  extractors for OSC 7501, OSC 9 and OSC 777, next to `password_prompt.rs`.
- `tauminus-app`: the `AgentEventSource` port, a bounded channel of evidence
  (ADR 0003), and the `AgentSessions` use case.
- `tauminus-agents` (new adapter): per-agent launch argv, the settings file,
  the parsers for hook and notify JSON, and the screen rule sets.

## Consequences

- Each agent has a capability matrix. An agent with no source above process
  shows Unknown for its whole run, and the UI says why.
- The JSONL file is user data on the host. It is listed in the session info
  and removed with the session. Amended 2026-12-02: the journal is shared by
  the host's sessions, listed in the host's settings, and a closed session's
  lines leave it at the next rotation.
- Screen rules break when a CLI changes its output. Their version is shown in
  Explain status, and a stale rule degrades to Unknown, not to a wrong state.
- The kinds of Needs input (permission, question, sign-in) are only as good as
  the source: OSC 7501 documents `blocked`. herdr-core 0.1.22 carries the kind
  (checked 2026-12-01, spec 2.3-R2, [ADR 0044](0044-runtimes-and-herdr.md)). Which
  agent CLIs send it is checked per agent in the `M5-01` spike. Amended
  2026-12-02: both measured CLIs send `kind=permission`.
- Tests feed recorded evidence streams through the state machine: a silent
  agent stays at its last state or Unknown, a dropped connection is stale and
  not finished, a turn seen only by screen rules ends Unconfirmed, and an older
  report from the same source changes nothing.

## Amendment: spike results, one journal per host, and the cancel wait

Date: 2026-12-02. Spike `M5-01` (issue #148) and plan decisions D47, D48 and
D49 of [the workspace rebuild](../plan/epic.md). The spike code and the raw
CSV stayed on the test machine; nothing of it is in the repository.

### What each CLI offers

Measured with Claude Code 2.1.332 and Codex 0.169.0.

| | Claude Code | Codex |
|---|---|---|
| Hooks per run | Yes. `--settings` with a file or inline JSON. The hooks add to the user's own hooks. | Only with `--dangerously-bypass-hook-trust`. Without it, `-c hooks.<Event>=[...]` is skipped with no message. The flag also runs untrusted hooks from the user and project layers, so it needs the user's yes in preflight. `-c notify=[...]` runs without it. |
| Hook events seen | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`, `Notification` (`permission_prompt`), `Stop`, `SubagentStop`, `SessionEnd` | `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `PermissionRequest`, `PostToolUse`, `Stop`, `Interrupt`, `SessionEnd`. No `Notification`. |
| OSC 7501 | Sent only after the terminal answers `OSC 7501 ; ? ST`. The check is a reply that starts with `?`. Keys `state`, `app=claude-code`, `id`, `kind`, `progress`, `title` and `msg` (both base64). States seen: `idle`, `working`, `blocked`, `done`, `clear`. | Sent without a query. Keys `state`, `app=codex`, `kind`. States seen: `idle`, `working`, `blocked`, `clear`. Reports `idle` at launch. |
| `kind` | `permission` seen. The CLI bundle also holds `question` and `auth`. | `permission` seen. |
| OSC 7501 through tmux 3.4, plain attach | None. The query reaches tmux, tmux does not answer, and the CLI sends no report. | None. The pane wrote 6 to 8 reports per session; the attached client received 0, in 5 of 5 sessions. |
| Pre-tool hook | `PreToolUse`. Exit 2 blocked `touch`, also under `bypassPermissions`. | `PreToolUse`. Exit 2 blocked `touch`; the TUI printed "PreToolUse Blocked". |
| Resume | `claude --resume <id>`, printed on exit | `codex resume <id>`, printed on exit; `codex exec resume <id>` |
| Turn end on cancel | No hook after Esc on a permission prompt | `Interrupt` |

A raw OSC 7501 written in a tmux pane did not reach the attached client with
`allow-passthrough` off or on. The `ESC P tmux;` wrapped form passed with
`allow-passthrough` on only. Control mode carried it in `%output`. This turns
item 7 of [ADR 0044](0044-runtimes-and-herdr.md#unverified-and-what-each-item-blocks)
into a fact for tmux 3.4: path B has hooks only.

Codex `notify` is dropped as evidence. Its `agent-turn-complete` came
mid-turn, before tool calls and while an approval waited, and twice in one turn
in some sessions. Adding it to the hooks raised wrong checkpoints for Codex
from 1 to 2 of 97.

### Delay and Unknown share

Setup: one machine, two `sshd` processes on 127.0.0.1 (OpenSSH 9.6p1), the
desktop side reaching the target through the jump host with `ProxyJump`. One
exec channel ran `tail -c +<offset> -F` (GNU coreutils 9.4) on the journal.
Each CLI ran 20 sessions in a scratch folder with the cheapest model: 15 in a
plain PTY that answered the OSC 7501 query, 5 inside tmux 3.4. Each set held
plain answers, a tool call, an accepted permission and a denied one.

The chain RTT over the exec channel was p50 0.373 ms and p95 0.458 ms
(N 200, min 0.272, max 0.649). These numbers are loopback. Over a WAN each
event adds the chain RTT on top.

Delay runs from the hook's first timestamp to the line read from the exec
channel on the desktop side. It leaves out the CLI's time to start the hook,
the interpreter start of the hook, and the app's own path to the screen.
Nearest-rank percentiles, journal on tmpfs where `tail` uses inotify:

| CLI | N events | p50 | p95 | Max |
|---|---|---|---|---|
| Claude Code | 120 | 9.148 ms | 12.650 ms | 41.405 ms |
| Codex | 158 | 8.979 ms | 13.458 ms | 42.048 ms |
| Both | 278 | 9.069 ms | 13.182 ms | 42.048 ms |

The hook itself took p50 8.465 ms and p95 12.552 ms from start to write. From
write to read the delay was p50 0.549 ms and p95 0.771 ms.

GNU `tail` polls instead of using inotify on a file system it treats as
remote, which on this machine was overlayfs. The same events then took
p50 504.459 ms and p95 961.093 ms with the default 1 s poll, and p50 64.244 ms
and p95 106.391 ms with `-s 0.1`. The reader passes `-s 0.1`.

Status was derived from hooks only and compared with the screen at fixed
checkpoints: ready, 1 s after submit, turn end, after each answer, and exit.

| CLI | Checkpoints | Unknown | Wrong | Sessions with Unknown |
|---|---|---|---|---|
| Claude Code | 88 | 0 | 4 | 0 of 20 |
| Codex | 97 | 20 | 1 | 20 of 20 |

- Codex runs `SessionStart` when the first prompt is sent. Every Codex session
  is Unknown from launch to the first prompt by hooks. Its OSC 7501 `idle`
  covers that span outside tmux.
- The Codex wrong case: `UserPromptSubmit` arrived 0.086 ms after the
  checkpoint 1 s after Enter.
- The 4 Claude Code wrong cases are the 4 denied permissions. No hook fires on
  Esc, so the hooks still say Needs input. OSC 7501 reported `blocked` and then
  `idle` in the 3 sessions outside tmux.

### One journal per host

- Path: `~/.local/state/tauminus/agents/events.jsonl`, mode 0600. One file per
  host keeps the reader at one exec channel per host (D47); a file per session
  needs a channel per session, and 10 sessions per connection is the common
  server limit. The XDG state folder survives a reboot and sits on a local
  file system in the common case.
- Each line carries the session key and a sequence number per session. The
  number lives in `agents/seq/<session>`. The hook takes an exclusive `flock`
  on that file, increments it, appends the line, and only then releases it,
  so the numbers of one session reach the journal in order. The reader drops
  a line whose number is not above the last applied for that session and
  source.
- A line is at most 4 KiB, written once with `O_APPEND`. 16 writers of 2000
  lines of 4096 bytes left 0 torn lines on overlayfs and on tmpfs.
- The reader rotates the file on connect, before it starts to tail, when the
  file is over 8 MiB. Every hook holds a shared `flock` on
  `agents/journal.lock` while it appends. Rotation takes that lock exclusive,
  writes the newest line of each session that is still open into a new file,
  renames the new file over `events.jsonl`, and keeps the old one as
  `events.jsonl.1`, replacing an older one. A line written before the lock is
  in the old file, and a line written after it is in the new one, so no line
  falls between them. The lines of closed sessions leave the journal this way.
  The spike checked the rename with `tail -F`: it followed the new file over
  the chain. Rotation under concurrent hooks is a test of `M5-04`.
- The hook exits without writing when `TAUMINUS_SESSION` is unset. Claude Code
  `-p` and `codex exec` ran the hook without it, and no journal file was
  created.

### Precedence without a timer

No timer changes status. A hook keeps precedence until evidence ends it: a
hook event, the end of the process, or the end of the session. A newer report
from a lower source does not change the status. Explain status shows it as a
disagreement, with both sources, their reports and their times (D48). A
denied permission in Claude Code is the measured case: the hook says Needs
input, OSC 7501 says `idle`, and the session shows Needs input with the
disagreement until the next hook event.

### The cancel wait

Cancelling lives in the view. The UI shows it while its own cancel request is
open. Evidence of the cancel, such as the Codex `Interrupt` hook, sets
Cancelled. After 10 s without evidence the request ends, the view returns to
the last evidenced status, and it shows the reason. The wait never writes
agent state. Claude Code sends no hook after Esc, so its cancel ends this way
unless a later event arrives. The 10 s bound ends the user's request in the
view. It never sets or clears a status, so the rule that no timer changes
status holds.

### The kind of Needs input

herdr-core carries the OSC 7501 kind ([ADR 0044](0044-runtimes-and-herdr.md)).
Both CLIs send `blocked` with `kind=permission`. All 16 sessions outside tmux
that showed a permission prompt sent it, and so did the pane capture of the 2
Codex permission sessions inside tmux. Claude Code checks only that
a query reply starts with `?`, and the herdr-core 0.1.22 reply starts with
`?:states=`, so `kinds=` in that reply is not needed (items 1 and 2 of ADR
0044). This was read from the source; it was not run with a built core.
A `PermissionRequest` hook also sets the permission kind. The kinds question
and sign-in were not seen, so they show only when a source sends them.

### Still open

- Claude Code inside tmux control mode reports only if its query is answered.
  Whether the desktop can answer a pane's query through control mode was not
  tested. Until it is, Claude Code in tmux has hooks and screen rules.
- The delay of a hook on a host where the journal sits on NFS or another
  remote file system was not measured beyond the poll bound above.
