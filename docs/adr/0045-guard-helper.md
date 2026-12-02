# ADR 0045: The guard helper reaches the desktop through a broker per host

- Status: accepted
- Date: 2026-12-02

## Context

[ADR 0038](0038-agents-on-guarded-hosts.md#the-guard-checks-agent-tool-calls)
puts a helper on each guarded host. An agent's pre-tool hook calls it before a
tool call runs a shell command. The helper checks the command with the
`tauminus-domain` lexer and `Policy` of [ADR 0006](0006-prod-guard.md), and a
flagged command waits for the user. The helper fails closed. The desktop
backend that opened the session owns the policy and its revision.

ADR 0038 does not say how a hook on the host reaches the desktop. No daemon
runs on the host in this EPIC. [Spec 27](../spec.md#27-agent-modes-and-safety)
requirements 27-R4, 27-R5 and 27-R6 and
[spec 25](../spec.md#25-rules-that-apply-everywhere) rule 4 set what the path
must do. Plan decisions D31, D32, D33 and D34
([plan 2.2](../plan/epic.md#22-spec-against-adrs-and-missing-designs)) and
[plan 3.6](../plan/epic.md#36-guard-on-agent-tool-calls) sketch the
mechanism. This ADR fixes it: processes, socket, wire messages, deadlines,
limits, failures, packaging and updates.

Two inputs come from [ADR 0037](0037-agent-status-from-events.md) as amended
by the `M5-01` spike in open pull request #274, section "One journal per
host" and section "Codex hooks and the trust flag":

- Each agent launch gets a key in `TAUMINUS_AGENT`, 32 hex digits, set in the
  environment of the agent's command only. `TAUMINUS_SESSION`
  ([ADR 0044](0044-runtimes-and-herdr.md#the-tmux-commands)) names the
  runtime session and is set on a tmux session.
- Claude Code `PreToolUse` exit 2 blocked a tool call, also under
  `bypassPermissions`. On a guarded host Tauminus never passes the Codex hook
  trust flag, so Codex runs no hook there.

## Decisions

### One binary, two modes

`tauminus-guard` is one binary built from `tauminus-domain`. It has two modes:

- `tauminus-guard broker`: started by the desktop, one per guarded host. It
  reads frames from the desktop on stdin, writes frames to the desktop on
  stdout, and serves checks on a unix socket.
- `tauminus-guard check`: run by an agent's pre-tool hook, once per tool call.
  It reads the hook input on stdin, sends one request to the socket, waits for
  the verdict and exits.

A third mode, `tauminus-guard version`, prints one line: the helper version and
the wire protocol number. It reads no file and opens no socket.

The helper writes no command text, working directory or pattern to stderr, to
a file or to syslog (G4). Its stderr carries only the fixed deny reasons of
the failure table below.

### The broker runs on one exec channel per guarded host

`GuardBroker` in the desktop backend (`M6-05`) opens one SSH exec channel per
host, with no PTY, when both hold:

- the host is guarded (the `prod` tag, or the **Prod guard** setting **On**),
- this desktop launched an agent on the host and the agent still runs.

It runs the helper by absolute path through `HostExec`
([ADR 0043](0043-host-installs.md)) as the argv `<install path> broker`. It
closes the channel when the last such agent ends or the host link closes.

The broker lives as long as its stdin. End of file on stdin, a broken stdout,
or 15 s with no frame from the desktop ends it. It then denies every held
call, removes its socket and exits. A call made after that finds no socket and
is denied. Nothing a broker denied is replayed when a new broker starts (S5).

A host that stops being guarded keeps its broker while agents run, and the
desktop sends a policy with `active` false. `Policy::check` then returns no
finding, so the check allows and the CLI's own supervised approval stays.

### The socket

Folder: `$XDG_RUNTIME_DIR/tauminus/` when `XDG_RUNTIME_DIR` is set to an
absolute path of a folder owned by the user with mode 0700. Otherwise
`~/.local/state/tauminus/`. The broker and the check compute the folder with
the same rule from their own environment. When the two environments differ,
the check finds no socket and denies.

- The broker creates the `tauminus` folder with mode 0700. An existing folder
  that is a symbolic link, is owned by another user, or has any group or
  other permission bit makes the broker exit with `folder-unsafe` before it
  binds.
- Lock: the broker takes `flock(2)` exclusive and non-blocking on
  `guard.lock` in that folder and holds it until it exits. The lock proves no
  other broker runs for this OS user, so the broker then removes a leftover
  `guard.sock` and binds a new one. A held lock makes the broker exit with
  `broker-busy`, and the desktop shows the reason on the host.
- Socket: `guard.sock`, bound under umask 0177, so it has mode 0600 from
  creation. A path longer than the platform's `sun_path` allows (107 bytes on
  Linux, 103 on macOS) makes the broker exit with `socket-path-too-long`.
- Peer check on the broker: each accepted connection's peer uid is read with
  `SO_PEERCRED` on Linux and `getpeereid` on macOS. A uid other than the
  broker's own closes the connection unread.
- Owner check on the client: before it connects, the check calls `lstat` on
  the folder and on the socket. A folder that fails the broker's folder rule
  is not entered. A file that is not a socket, is owned by another uid, or has
  a mode other than 0600 is not connected to.
- macOS may ignore a socket file's mode on `connect`. There the folder's mode
  0700 and the peer check carry the protection.

The socket is reachable by processes of the same OS user only. The threat
review of `M11-07` revisits hosts where several people share one account.

### Agents are registered with the broker

The desktop registers each agent it launched on the host with its
`TAUMINUS_AGENT` key, its `TAUMINUS_SESSION` token when the runtime has one,
and the agent's name. A check names its agent key. A key the broker does not
hold is denied. A session token that differs from the registered one is
denied. This routes a held call to the right session row and keeps the check
of one desktop from answering an agent another desktop started.

The desktop registers an agent before it launches it. After a reconnect the
new broker holds no registration. The desktop registers
again every agent its session records say still runs on the host. Calls made
before that are denied.

### Wire framing

Both links use the same framing: a 4-byte unsigned big-endian length, then
that many bytes of one UTF-8 JSON object. The reader compares the length with
the limit of its link before it reads the body. Every object has a `type` field.
JSON fields not listed for a type are a protocol error, as are a missing
field, a wrong field type and invalid UTF-8.

| Link | Most bytes in one frame | On a frame over the limit or a protocol error |
|---|---|---|
| Desktop and broker (exec channel stdio) | 1 MiB | The receiver ends the link. A broker denies every held call and exits. A desktop closes the channel, which ends the broker. |
| Check and broker (socket) | 512 KiB | The receiver denies the call and closes the connection. |

Field limits, in bytes of UTF-8 before JSON escaping:

| Field | Limit | Why |
|---|---|---|
| `command` | 64 KiB | `MAX_LINE` of ADR 0006. A longer command is denied by the check before it connects. |
| `cwd` | 4 KiB | `PATH_MAX` on Linux |
| `agent`, `session` | 32 hex digits, lower case | ADR 0037 and ADR 0044 |
| `name` (agent name) | 64 | shown in the dialog |
| `reason` | 512 | one line the agent prints |
| `allow`, `deny` | 401 patterns in all, each at most 256 characters with no control character | The pattern rules of ADR 0006. `Policy::check` flags every line unread when a host gathers more than 400 patterns, so the desktop sends at most 401 and patterns past that change no verdict. |
| `findings` | 64 entries, each a rule id and at most 200 characters | `MAX_FINDINGS` and `MAX_SHOWN` of ADR 0006 |

JSON escaping grows a byte to at most 6 bytes (`\u00XX`), so a `check`
request with both limits full stays under 410 KiB and fits 512 KiB. A
`policy` frame with 401 full patterns stays under 620 KiB and fits 1 MiB.

Numbers on the wire are unsigned integers below 2^53, so a JSON reader of
any language reads them exactly.

### Messages from the desktop to the broker

| `type` | Fields | Broker action |
|---|---|---|
| `hello` | `protocol` (1) | Must be the first frame and come once. The broker answers `hello`. A second `hello` or another protocol number is a protocol error. |
| `policy` | `revision`, `active`, `allow`, `deny` | Replaces the snapshot. `revision` must be above the current one, or it is a protocol error. Every held call is denied with `policy-changed` and reported as `cancelled`. |
| `heartbeat` | `seq` | Answers `heartbeat` with the same `seq`. |
| `register` | `agent`, `session` (or `null`), `name` | Adds the agent. At most 256 agents are held; the 257th is a protocol error. |
| `unregister` | `agent` | Removes the agent and denies its held calls with `agent-ended`. |
| `answer` | `id`, `revision`, `decision` (`allow` or `deny`) | See "Held calls". An `id` the broker does not hold is dropped, since the call may have ended already. |

`revision` is the host's `PolicyRevision` of `M6-02`. The desktop increments
it on every change to the host's or a group's guard settings or the `prod`
tag. It sends the new `policy` frame to the broker before the save reports
done.

### Messages from the broker to the desktop

| `type` | Fields | Meaning |
|---|---|---|
| `hello` | `protocol`, `version`, `os`, `arch` | The helper's protocol, version, and target. The desktop closes the channel when `protocol` or `version` differs from the helper it bundles. |
| `heartbeat` | `seq` | Answer to the desktop's heartbeat. |
| `held` | `id`, `revision`, `agent`, `session`, `cwd`, `command`, `findings` | A call that needs the user. The desktop shows it (`M6-10`). |
| `cancelled` | `id`, `reason` | A held call ended without an answer: policy change, deadline, agent ended, client gone. The desktop closes its dialog with the reason. |
| `call` | `id`, `revision`, `agent`, `session`, `cwd`, `command`, `findings`, `outcome` (`allowed` or `denied`), `reason` | One record per finished call, for the sealed event of ADR 0038 (`M6-09`). |
| `error` | `code`: `broker-busy`, `folder-unsafe`, `socket-path-too-long`, `protocol-error` or `heartbeat-lost` | Sent once before the broker exits on a failure it can name. |

`id` counts up from 1 for each broker run. An answer travels on the same
channel as the `held` frame it answers, and that channel dies with its broker,
so an answer cannot reach a later broker whose ids start at 1 again. When the
channel closes, the desktop drops every dialog of that host with the reason
"guard link lost".

### Messages from the check to the broker

One request and one reply per connection. The broker closes the connection
after the reply.

| `type` | Fields | Sent by |
|---|---|---|
| `check` | `protocol` (1), `agent`, `session` (or `null`), `cwd`, `command` | the check |
| `verdict` | `decision` (`allow` or `deny`), `reason` (empty on allow) | the broker |

### The check

The check reads the CLI's hook input from stdin, at most 1 MiB, and takes the
shell command and working directory from it. For Claude Code these are
`tool_input.command` and `cwd` of the `PreToolUse` input. It reads `TAUMINUS_AGENT` and
`TAUMINUS_SESSION` from its environment. It exits 0 and prints nothing to
allow. It prints one line with the reason to stderr and exits 2 to deny.

Claude Code blocks a tool call on exit 2 (ADR 0037 spike). Per its hook
documentation, any other non-zero exit is a non-blocking error and the call
goes on. The launch therefore registers the hook as the shell line
`'<install path>' check || exit 2`. A missing binary (exit 127), a binary that
cannot run (126) and a check killed by a signal (128 plus the signal) all
become exit 2. `M6-06` tests each of the three. Allow prints nothing, so the
CLI's own supervised approval still runs after it (ADR 0038).

### The broker's evaluation

- The broker holds one snapshot: `Policy` and its revision. Before the first
  `policy` frame it denies every check with `policy-unavailable`.
- Evaluations run one at a time on one worker thread. `Policy::check` costs
  O(n·d) for n bytes and depth d ≤ 8 under the budget of ADR 0006 (8 × 64 KiB
  lexed, 64 Mi comparisons). Its slowest adversarial line takes under 0.1 s in
  a release build.
- A verdict with no finding allows at once, with no round trip to the desktop.
  The broker then sends the `call` record.
- A verdict with a finding, an unread part or an opaque part becomes a held
  call. Whether the dialog asks for the typed host name is the desktop's
  choice under the amended [ADR 0006](0006-prod-guard.md#amendment-high-impact-and-the-typed-host-name).

The snapshot is current while heartbeats arrive. A rule saved on the desktop
reaches the broker one channel trip later. A check evaluated inside that trip
uses the previous revision, as an Enter pressed in that time does in a pane.

### Held calls

- At most 16 calls are held per broker, so per host. A 17th call that needs
  the user is denied at once with `too-many-held`, while the 16 keep waiting.
  A call with no finding is never held and never counts.
- A held call ends on the first of:
  - an `answer` with its `id` and the current `revision`: `allow` allows and
    `deny` denies with `denied-by-user`;
  - an `answer` with its `id` and another `revision`: denied with
    `policy-changed`;
  - a new `policy` frame: denied with `policy-changed`, so an approval from an
    older revision needs a new check (27-R5);
  - 300 s with no answer: denied with `no-answer`;
  - `unregister` of its agent: denied with `agent-ended`;
  - the check's connection closing: the call is dropped and `cancelled` is
    sent;
  - the broker ending: denied with `policy-unavailable`.
- Each end except an allow sends `cancelled` to the desktop when the channel
  still works.

The approval binds to the request `id` and the policy `revision`. The answer
needs no separate signature: the desktop writes to the channel's stdin through
SSH, and the SSH transport authenticates it. A process of the same OS user
on the host is outside this guarantee (see "Consequences"). Plan 3.6 and `M6-04` say "signed answer";
this ADR reads that as the binding above.

### Deadlines

All deadlines use the monotonic clock.

| Deadline | Value | Who enforces it | On expiry |
|---|---|---|---|
| Connect | 2 s | check: from the hook input read to the request written, including the folder and owner checks | deny `connect-timeout` |
| Request read | 2 s | broker: from accept to the full request read | close; the check denies |
| Evaluation | 3 s | broker: from the request read to the verdict, queue time included | deny `check-timeout` |
| Heartbeat | 5 s | desktop sends `heartbeat` every 5 s | none on its own |
| Loss | 15 s | broker: no frame from the desktop; desktop: no frame from the broker | broker denies every held call and exits; desktop closes the channel |
| Hold | 300 s | broker | deny `no-answer` |
| Check total | 310 s | check: from start to the verdict read | deny `no-verdict` |
| CLI hook timeout | 330 s | the agent CLI, set by the launch where the CLI takes one | per CLI, see "Still open" |

The evaluation deadline equals the 3 s after which the pane marks a check
`unchecked` (ADR 0006). The pane then asks; the agent path denies (D34).

Each deadline is shorter than the one that contains it. The 2 s connect, the
3 s evaluation and the 300 s hold add up to 305 s, inside the check's 310 s.
The check's 310 s sits inside the CLI's 330 s, so the check exits before the
CLI gives up on the hook.

### Limits

| Item | Limit | Past it |
|---|---|---|
| Open check connections per broker | 32, held ones included | The 33rd is closed at accept; the check denies `broker-full`. |
| Held calls per broker | 16 | denied `too-many-held` |
| Registered agents per broker | 256 | protocol error from the desktop |
| Hook input on stdin | 1 MiB | denied `bad-input` |

Memory of a broker is bounded by 32 connections × 512 KiB plus one 1 MiB
frame from the desktop and the snapshot: under 18 MiB.

### Every failure denies

Each row denies the call. The reason code is what the agent prints, followed
by a sentence in English.

| Failure | Where it is seen | Reason |
|---|---|---|
| The helper binary is missing or cannot run | hook shell, exit 127 or 126 | the shell's own message |
| The check is killed by a signal | hook shell, exit 128 plus the signal | the shell's own message |
| Hook input over 1 MiB, not JSON, or without a command | check | `bad-input` |
| `command` over 64 KiB or `cwd` over 4 KiB | check | `too-long` |
| `TAUMINUS_AGENT` unset or not 32 hex digits | check | `no-agent` |
| `TAUMINUS_SESSION` set and not 32 hex digits | check | `bad-session` |
| Socket folder missing, a symbolic link, owned by another uid, or open to group or other | check | `policy-unavailable` |
| No socket: no broker runs (desktop away, channel closed, broker exited) | check | `policy-unavailable` |
| Socket that is not a socket, owned by another uid, or not mode 0600 | check | `wrong-socket-owner` |
| Connect refused (a socket left by a killed broker) | check | `policy-unavailable` |
| Connect and send not done in 2 s | check | `connect-timeout` |
| Connection closed with no verdict, or a reply that does not parse | check | `no-verdict` |
| No verdict in 310 s | check | `no-verdict` |
| Peer uid differs from the broker's | broker closes unread | `no-verdict` at the check |
| 32 connections already open | broker closes at accept | `broker-full` at the check |
| Request not read in 2 s, over 512 KiB, or not parsing | broker | `bad-request` |
| Request `protocol` other than the broker's | broker | `protocol-mismatch` |
| Agent key not registered, or session token not the registered one | broker | `unknown-agent` |
| No `policy` frame received yet | broker | `policy-unavailable` |
| Evaluation over 3 s, or the evaluation panics | broker | `check-timeout` or `check-failed` |
| A held call would be the 17th | broker | `too-many-held` |
| Writing the `held` frame to the desktop fails | broker, which then exits | `policy-unavailable` |
| A new `policy` frame, or an answer with another revision, while held | broker | `policy-changed` |
| No answer in 300 s | broker | `no-answer` |
| The user denies | broker | `denied-by-user` |
| The agent is unregistered while held | broker | `agent-ended` |
| 15 s with no frame from the desktop | broker, which then exits | `policy-unavailable` |
| End of file on stdin, or a frame from the desktop over 1 MiB or not parsing | broker, which then exits | `policy-unavailable` |
| The broker crashes | held checks see the connection close | `no-verdict` |
| Another broker holds `guard.lock` | broker exits with `broker-busy`; later checks find another broker that does not know the agent | `unknown-agent`, or `policy-unavailable` when that broker ends |
| Socket path too long, or the folder fails its checks | broker exits before it binds | `policy-unavailable` at the check |
| Helper version or protocol differs from the bundled one | desktop closes the channel | `policy-unavailable` at the check |
| A frame from the broker over 1 MiB, not parsing, or 15 s with none | desktop closes the channel | `policy-unavailable` at the check |
| Host OS or architecture with no helper | desktop starts no broker, and the launcher refuses the agent | the launcher's reason |

### Where the helper comes from

- Targets: `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`,
  `x86_64-apple-darwin` and `aarch64-apple-darwin`. The Linux builds are
  static. The macOS builds link only `libSystem`, which macOS ships and which
  Apple does not offer as a static library. Each binary is under 3 MiB
  (`M6-04`).
- The four binaries ship inside the app bundle with their SHA-256 digests.
  The helper version is the app version.
- No Windows helper exists. A guarded Windows host gets no broker, and the
  launcher shows agents as unavailable there with the reason (H6). FreeBSD
  and any other architecture are treated the same way.
- The desktop picks the target from `uname -s` and `uname -m`, read through
  `HostExec`.

### Installing and checking the version

- Path: `~/.local/share/tauminus/guard/<version>/tauminus-guard`. The folders
  get mode 0700 and the binary mode 0700.
- The install starts only from an **Install helper** click, in the host's
  settings or in the launcher's reason for an unavailable agent. A dialog
  names the host, the path, the size and the digest, and the user confirms.
  The confirmation is stored as a consent record in `state.db`
  ([ADR 0042](0042-device-state.md)). No helper file is written without one
  (N1, spec 25 rule 7).
- The desktop uploads the binary over SFTP to `tauminus-guard.partial` in the
  version folder. It reads the file back over SFTP, compares its SHA-256 with
  the bundled digest, and renames it to `tauminus-guard`. A mismatch removes
  the partial file and reports the failure.
- No download runs on the host. The host runs no `curl`, `wget`, package
  manager or other fetch for the helper; every byte comes from the app bundle
  over SFTP.
- Before each broker start, the desktop checks by SFTP `lstat` that the
  binary is a regular file owned by the user, with no group or other write
  bit, and of the bundled size. The `hello` frame then carries the helper's
  version and protocol, which must equal the bundled ones.

### Updates

- An app update brings a new helper version. The installed one is then
  older, and agents on that guarded host are unavailable with the reason
  "this app needs guard helper V; the host has U" and an **Update helper**
  action.
- An older helper is replaced only by the user's **Update helper** click. A
  background connection, a reconnect or a launch never installs or updates
  it.
- **Update helper** installs the new version folder beside the old one. It
  removes nothing. The host's settings list each installed version with a
  **Remove** action.
- An agent launched with the old version keeps the old path in its hook. Its
  check reaches the new broker when the protocol numbers match. When they
  differ, its calls are denied with `protocol-mismatch` until the agent is
  started again.

## Disagreements with other documents

Where the plan or the spec and an ADR disagree, the ADR records the decision.

- Plan 3.6 and `M6-04` say the broker waits for a "signed answer". This ADR
  binds the answer to the request id and the revision over the authenticated
  channel and adds no signature (see "Held calls").
- `M6-04` says the check exits "non-zero" to deny. This ADR fixes exit 2,
  because Claude Code lets the call go on for any other non-zero exit.
- Plan 3.6 sends `TAUMINUS_SESSION` with each check. The amended ADR 0037
  gives each launch its own `TAUMINUS_AGENT` key. This ADR keys a check by
  `TAUMINUS_AGENT` and carries `TAUMINUS_SESSION` when the runtime sets one,
  which a plain terminal does not.
- `M6-07` gives Codex "its approval policy and command hook". The amended
  ADR 0037 passes no hook trust flag to Codex on a guarded host, so Codex
  runs no hook there. ADR 0038 makes a CLI without a pre-tool hook
  unavailable on a guarded host. Until `M6-07` names another route to this
  check, Codex is unavailable on guarded hosts. Pull request #274 is not
  merged yet; this item follows it if it changes.
- `M6-04` asks for a static macOS build. macOS binaries link `libSystem`
  dynamically, so the macOS helper is static in every library except that
  one.
- ADR 0038 ends with "the helper ... updates with the agent integration".
  This ADR makes every install and update of the helper a user action (D33).
- ADR 0038 allows a host-side backend that serves checks while the desktop is
  offline. The broker is not that backend: it ends with its channel. The
  daemon is owed by a later epic (D45).

## Consequences

- Guarded agents need the desktop connected. With the desktop away every
  shell call of an agent on a guarded host is denied, and the agent prints
  `policy-unavailable` (`M6` exit criterion 2).
- The broker uses one exec channel per guarded host, beside the journal reader
  of ADR 0037. With 10 channels per connection as the common server limit,
  panes keep 8.
- A process of the same OS user can reach the broker's socket. It can also
  attach to the broker with `ptrace` where the host allows it. On Linux, when
  sshd connects the broker's stdin through a pipe, it can open
  `/proc/<pid>/fd/0` and write a frame. An agent runs as that user, so a
  command the rules do not flag could forge an answer or a policy. The guard
  does not defend against the user's own account; `M11-07` reviews this
  path.
- A clean call allowed by the broker can lose its `call` record when the
  channel dies between the verdict and the frame. A call denied because no
  broker runs is never reported to the desktop.
- After a held call is allowed on the desktop, the CLI's supervised mode may
  ask again in the terminal. Both questions come from separate rules: the
  guard and the CLI's approval.
- An agent the user starts by typing its command in a pane has no hook. The
  pane guard checks the line that starts it, never its tool calls.

## Still open

- Two devices on one host as the same OS user. The second device's broker
  finds `guard.lock` held and exits with `broker-busy`, so its agents on that
  host are denied. Whether brokers become per device needs a decision before
  that case ships.
- An agent started on a host before it became guarded has no hook, and its
  calls are not checked. What the desktop does with such an agent (mark it,
  offer **End process**) is decided in `M6-08`.
- How each CLI treats a hook that runs past the CLI's own hook timeout. The
  check's 310 s total sits under the 330 s the launch sets, but a CLI that
  takes no timeout setting needs its default measured in `M6-06` and `M6-07`.
- Whether Codex reaches the check through approval requests of its app
  server, which ADR 0038 lists as a caller (`M6-07`).
- Whether the check writes a denial made with no broker to a file on the host,
  so the desktop records it later (`M6-09`).
- Whether the guard rules flag a command that writes to `/proc/*/fd/*` or
  attaches to a process, as a partial defence for the path above (`M11-07`).
