# ADR 0037: Agent status from events

- Status: accepted
- Date: 2026-11-30

## Context

The Agents list, the tab marks and the Needs input count only help if they are
true. A terminal shows bytes; it does not say whether an agent is working,
waiting for an answer or done. Guessing from silence or from a spinner in the
output gives wrong states: an agent thinking for two minutes looks idle, and a
closed tab looks finished.

Agent CLIs expose real signals, with different coverage:

| Source | What it carries |
|---|---|
| Claude Code hooks: `SessionStart`, `UserPromptSubmit`, `PreToolUse`, `Notification`, `Stop`, `SessionEnd` | JSON on the hook command's stdin |
| Codex `notify` program (`agent-turn-complete`), `codex exec --json`, approval requests from its app server | JSON |
| OSC 9 and OSC 777 notifications, BEL | An escape sequence the agent writes |
| Process exit | An exit status |

## Decision

### States change only on events

`AgentStatus` has nine states: Starting, Working, Needs input, Idle,
Completed, Cancelling, Cancelled, Failed, Unknown. A pure state machine in
`tauminus-domain`, `apply(status, event) -> status`, changes state only when an
event arrives. No timer and no silence moves it. `Unknown` is the default.
`Cancelled` follows only a confirmation event; `Cancelling` falls back to the
previous state, with the reason, when no confirmation comes. Each status keeps
its source, so a weak source (an OSC 9 notification) is shown as such.

Connection state (connected, reconnecting, disconnected) and freshness are
separate fields. A lost connection marks the last status stale; it does not
change it.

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
reconnect it continues from the offset, so events written while the laptop
slept arrive in order. No daemon is needed.

### Where the code lives

- `tauminus-domain`: the state machine and a pure OSC 9 and OSC 777 extractor,
  next to `password_prompt.rs`.
- `tauminus-app`: the `AgentEventSource` port, a bounded channel of
  `AgentEvent` (ADR 0003), and the `AgentSessions` use case.
- `tauminus-agents` (new adapter): per-agent launch argv, the settings file,
  and the parsers for hook and notify JSON.

## Consequences

- Each agent has a capability matrix. An agent with no event source shows
  Unknown for its whole run, and the UI says why.
- The JSONL file is user data on the host. It is listed in the session info
  and removed with the session.
- Tests feed recorded event streams through the state machine, including a
  silent agent (stays at its last state or Unknown) and a dropped connection
  (stale, not finished).
