# ADR 0052: Remove the tmux and Herdr runtimes

- Status: accepted by the product owner on 2026-12-22. The removal itself is decided in [#1078](https://github.com/KKloudTarus/tauminus/issues/1078).
- Date: 2026-12-22

## Context

Release 0.1.0 finds tmux and Herdr sessions on a host, attaches to them,
starts agents in them and installs either program
([ADR 0024](0024-tmux-tabs.md), [ADR 0043](0043-host-installs.md),
[ADR 0044](0044-runtimes-and-herdr.md)).

[#1078](https://github.com/KKloudTarus/tauminus/issues/1078) measured the cost
at `bb012958`:

- The files named after the two integrations hold about 38,000 lines, tests
  included, and 322 source files mention one of them.
- Every connection to a saved host ran a tmux scan and a Herdr scan before the
  host showed as connected.
- Both are external programs whose versions Tauminus does not control. Their
  formats and behaviour differ between versions, and each difference needs its
  own path and tests.

## Decision

Remove both integrations in one pass, before a replacement exists. Tauminus
opens local shells and SSH sessions directly and manages no other session. No
placeholder, setting or feature flag stands in for a future runtime.

**Hosts stay as they are.** Tauminus ends no session on a host and removes no
program or file there. The host helper of
[ADR 0045](0045-guard-helper.md) does not change.

**Old data stays readable.** Profiles written by earlier versions load, and
what Tauminus no longer uses is ignored or written back unchanged:

- A pane saved with a tmux or Herdr session stays in its tab as a legacy record
  and is saved back unchanged. It says: "This pane showed a {runtime} session
  on {host}. Tauminus no longer attaches to it, but it may still be running
  there. Open a terminal on the host to attach to it." `{runtime}` is tmux or
  Herdr, as the saved record says, and `{host}` is the saved host's name. The pane offers **New terminal** on that host. With an agent
  conversation it shows the same message and no **Resume conversation**, so an
  agent that may still run on the host is not started a second time.
- Projects with the origin *Discovered via Herdr* or *Created from Assign
  session* load, keep their record and look like projects added manually.
- The tmux fields of `hosts.json`, the stored default runtime and the runtime
  install notifications are accepted and ignored.

**Still in force from ADR 0044.** **Send path**, **Paste path** and **Send
notes** write nothing unless the receiving agent pane has bracketed paste on.
An unknown mode counts as off.

## Consequences

- An SSH terminal or a remote agent ends with its connection. A lost network, a
  quit or a restart of the app ends it too. A remote process that stays behind
  is unverified, and Tauminus cannot attach to it again.
- Orchestration is unavailable: fan-out, workers and worktrees that an agent
  creates need a runtime that can confirm the parent session. Task worktrees
  that the user creates stay.
- Agents already running in tmux or Herdr on a host are no longer shown. They
  keep running, and `tmux attach` in a terminal still reaches a tmux session.
- tmux that the user starts inside a terminal keeps working as an ordinary
  program.
- Connecting to a host waits for no session scan. Host status has two axes,
  connection and freshness.
- A later runtime needs its own ADR. Requirements that wait for one are marked
  "Deferred until a runtime exists" in
  [requirements.md](../plan/requirements.md); the others are marked withdrawn.

## Alternatives rejected

- **Keep tmux only.** The scan on every connection, the attach paths per tmux
  version and the dependency on an external program all stay.
- **Hide both behind a setting.** All of the code and its tests stay, and the
  setting adds a second behaviour to every path that opens, closes or restores
  a session.
- **Wait for the replacement.** The replacement would have to be built beside
  both integrations and take over their sessions, and the cost above continues
  until it ships.
