# ADR 0036: A workspace for coding agents across hosts

- Status: accepted, amended 2026-12-14 (shipped as release 0.1.0; the prod guard is deferred to #814); amended 2026-12-22 by [ADR 0052](0052-remove-tmux-and-herdr.md) (tmux and Herdr runtimes and the runtime axis of host status are removed); amended 2026-12-24 by [ADR 0053](0053-session-holders.md) (agents go on without the app on macOS, Linux and hosts with the helper)
- Date: 2026-11-30

## Context

Tauminus v0.1 to v0.5 built an SSH client: transports, authentication, the
vault, the prod guard, history, recording, SFTP, forwarding, sync. The roadmap
then pointed at the Hub for teams.

Coding agents changed what developers run in a terminal. Claude Code, Codex,
OpenCode, Gemini CLI and others now run for minutes or hours, ask for input,
edit files and run commands. Apps that manage them commonly offer:

- Any CLI agent, a git worktree per task or workspace, many agents at once, a
  chat view or the raw CLI, diff review with line notes sent back to the
  agent, and notifications.
- SSH hosts, a remote server mode or a relay, a cloud VM per worktree, phone
  and tablet access, and supervised and full-access modes over the user's own
  agent subscriptions.
- An in-app browser with a design mode, GitHub and Linear tasks, CI failures
  and PR comments sent to the agent, Slack, Linear and GitHub bots, schedules
  and automations, `@skill`, and a CLI agents use to create worktrees.
- Herdr (Apache 2.0): an agent multiplexer whose server runs on the remote
  machine, a local client, a desktop app on herdr-core.

The team spec for the new product (Host, Project, Tab, Pane; agent status;
Herdr and tmux sessions; preflight) is kept in the design repository and drawn
in the Haven mockup.

## Decision

Tauminus becomes a workspace for coding agents across many hosts. It covers
every capability listed above, and builds on what Tauminus already has:

- SSH depth: ProxyJump chains, ProxyCommand, proxies, certificate authorities,
  `@revoked`, FIDO2 keys, ssh-agent and Pageant, Mosh, Telnet, Serial.
- The prod guard, extended to commands an agent runs (ADR 0038).
- The vault and password-manager references, so agent and forge credentials
  stay out of config files.
- tmux and Herdr sessions that keep agents running on the host while the
  laptop sleeps.
- Encrypted history and recordings, which become the record of what an agent
  did on which host.
- End-to-end encrypted sync, a native Rust and Tauri app, GPL-3.0-or-later.

Positioning: the workspace for agents that run on the machines you SSH into,
safe on production and persistent across disconnects.

### Model

`tauminus-domain` gains pure types, with no serde (ADR 0003):

- `Project { host, path, origin }`: a working context on one host. `origin`
  is added by hand, discovered through Herdr, or created from a path in Assign
  session.
- `Worktree { project, branch, path, base }`, with pure rules for names and a
  parser for `git worktree list --porcelain` and `git status --porcelain=v2`.
- `Runtime`: plain, tmux (server, session, window, pane) or Herdr (session).
  A session is identified by host, runtime instance and runtime id (ADR 0037),
  so a renamed session is not a new one, a reinstalled runtime is not mistaken
  for the old one, and reattaching never reruns a task.
- A tab is a terminal, a coding agent, a web preview or a file diff. A diff
  opens as a new tab in its project and keeps the tab the user was on.
- `AgentSession` and `AgentStatus`, driven by ranked evidence (ADR 0037).

Host state has three independent axes: connection (connecting, connected,
reconnecting with attempts and next try, needs attention with a reason,
unreachable since when and why, disabled), runtime on the host (running with
version, not running, needs update, check failed) and freshness (live, or
cached with the time last known). Needs attention is an error the user must
fix before connecting (authentication, host key, unsupported platform, missing
permission); a passing network fault is reconnecting. A runtime issue that
blocks opening a terminal is shown alongside an established connection.

Projects live in a backend store and sync under ADR 0030. They do not live in
webview storage as ADR 0013 workspaces do, because the phone, sync and Restore
session all read them.

### Names

ADR 0013 already uses Workspace for a saved tab layout, and ADR 0020 uses
triggers for regex rules on output. The new types are `Project` and
`Worktree`. Event-driven bots (GitHub, Linear, Slack, schedules, webhooks) are
automations.

### Agent views

The raw CLI in a terminal pane stays the default, through `SessionManager`
like any other stream. A chat view is a second process over the same
conversation: structured events from the agent (Claude Code `stream-json`,
Codex `exec --json` or its app server, OpenCode server events). Structured
events may enter React state, capped, with large tool output kept in the
backend behind handles. Switching view stops one process and resumes the
conversation in the other. An agent without a structured mode and resume is
CLI only, and the UI says so. Chat is never built by parsing a TUI's output.

### Remote execution

Agents first run in tmux or Herdr over the existing SSH stack, with no new
listener on the host. A Tauminus daemon on the host comes with the first
feature that needs a process while no client is attached (schedules, the agent
CLI, fan-out). It listens on a unix socket only, reached through SSH
`direct-streamlocal`, and updates under ADR 0033.

### Order

The roadmap ships this in versions v0.6 to v1.0, each usable alone: agents on
every host, the task loop, always on with phones, chat and the browser, then
teams and automations. The Hub team server moves after the agent work, since
its protocol is done (ADR 0034) and no agent feature before v1.0 needs it.
ADR 0039 covers which parts run as optional hosted services.

## Consequences

- Each new boundary gets its own ADR when its version starts: the daemon, the
  preview webview, forge integrations, automations, the mobile composition
  root.
- The domain grows, but every new type is pure and tested like the guard.
- Agent CLIs change often. Each one has a capability matrix (launch, status
  source, structured mode, resume, pre-tool hook). Missing capabilities show as
  unavailable, never as faked.
- Herdr's license and protocol decide whether it is an adapter or a
  dependency on herdr-core. Until that is checked, Herdr is an adapter.
- Agents on This computer stop when the laptop sleeps. Only remote runtimes
  keep running.

## Amendment: release 0.1.0

Amended 2026-12-14. The rebuild shipped as release 0.1.0 on 2026-12-13,
not under the v0.6 to v1.0 labels of "Order". Issue #815 (PR #818) took
the prod guard out of that release, with its extension to commands an
agent runs, and [#814](https://github.com/KKloudTarus/tauminus/issues/814)
brings it back. Until then the positioning "safe on production" does not
hold: a host tagged `prod` is a visual cue only, and agents on
every saved host run supervised (ADR 0038 amendment). The parts of
"Order" still to come are tracked by the issues listed in
[plan/epic.md](../plan/epic.md#release-v010-scope).

Clarification (2026-12-26, #1038). The supervised default above no longer
applies. Interactive starts on saved hosts use the CLI's approval settings.
Full access remains local to This computer.
