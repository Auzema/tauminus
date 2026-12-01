# ADR 0037: Agent status from evidence

- Status: accepted, amended 2026-11-30 (two layers, OSC 7501, screen rules), amended 2026-12-01 (herdr-core carries the OSC 7501 kind; a runtime that keeps its sessions keeps its instance)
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
    previous activity, with the reason, when none comes.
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
`--settings`, and Codex takes `-c key=value` overrides (whether `notify` works
as an override is checked in the v0.6 spike, since Codex documents it as a
user-level key). An agent whose hooks can only live in its user config gets an
entry there after the user's yes in preflight, and the entry is listed in the
host's settings so it can be removed. The hook command appends one JSON line
per event to `~/.local/state/tauminus/agents/<session>.jsonl` on the host,
mode 0600.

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
  and removed with the session.
- Screen rules break when a CLI changes its output. Their version is shown in
  Explain status, and a stale rule degrades to Unknown, not to a wrong state.
- The kinds of Needs input (permission, question, sign-in) are only as good as
  the source: OSC 7501 documents `blocked`. herdr-core 0.1.22 carries the kind
  (checked 2026-12-01, spec 2.3-R2, [ADR 0044](0044-runtimes-and-herdr.md)). Which
  agent CLIs send it is checked per agent in the `M5-01` spike.
- Tests feed recorded evidence streams through the state machine: a silent
  agent stays at its last state or Unknown, a dropped connection is stale and
  not finished, a turn seen only by screen rules ends Unconfirmed, and an older
  report from the same source changes nothing.
