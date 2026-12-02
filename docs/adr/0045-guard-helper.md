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
mechanism. This ADR sets the processes, socket, wire messages, deadlines,
limits, failures, packaging and updates.

Two inputs come from [ADR 0037](0037-agent-status-from-events.md) as amended
on 2026-12-02 by the `M5-01` spike, sections
[One journal per host](0037-agent-status-from-events.md#one-journal-per-host)
and [Codex hooks and the trust flag](0037-agent-status-from-events.md#codex-hooks-and-the-trust-flag):

- Each agent launch gets a key in `TAUMINUS_AGENT`, 32 lower-case hex digits, set in the
  environment of the agent's command only. `TAUMINUS_SESSION`
  ([ADR 0044](0044-runtimes-and-herdr.md#the-tmux-commands)) names the
  runtime session and is set on a tmux session.
- Claude Code `PreToolUse` exit 2 blocked a tool call, also under
  `bypassPermissions`. On a guarded host Tauminus never passes the Codex hook
  trust flag, so Codex runs no hook there.

## Decisions

### One binary, two modes

`tauminus-guard` is one binary built from `tauminus-domain`. It has two modes:

- `tauminus-guard broker`: started by the desktop, one per device and guarded
  host. It reads frames from the desktop on stdin, writes frames to the
  desktop on stdout, and serves checks on a unix socket.
- `tauminus-guard check --socket <path> --spool <path>`: run by an agent's
  pre-tool hook, once per tool call. It reads the hook input on stdin, sends
  one request to the socket, waits for the verdict and exits. With `--probe`
  it sends a probe in place of a command (see "What the helper does not
  deny").

A third mode, `tauminus-guard version`, prints one line: the helper version and
the wire protocol number. It reads no file and opens no socket.

The helper writes no command text, working directory or pattern to stderr, to
a file or to syslog (G4). Its stderr carries only the fixed deny reasons of
the failure table below. The spool holds a digest of a command, never its
text.

### When a broker runs

`GuardBroker` in the desktop backend (`M6-05`) opens one SSH exec channel per
host, with no PTY, when both hold:

- the host's effective guard setting is on. ADR 0006 sets it: the nearest of
  the host and its groups that sets **Prod guard** wins, and the `prod` tag
  turns it on when none does. A `prod` host set **Off** is not guarded.
- this desktop launched an agent on the host and the agent still runs, or the
  user starts a launch there.

It runs the helper by absolute path through `HostExec`
([ADR 0043](0043-host-installs.md)) as the argv
`<install path> broker --socket <path>`. It closes the channel when the last
such agent ends or the host link closes.

A launch on a guarded host waits until the broker has answered `hello`,
acknowledged the first `policy` frame with `applied` and reported its bound
socket with `bound`, and the agent is registered. Until then the launcher
shows "Starting the guard on <host>" and starts nothing. A broker that does
not get there within 20 s (16 s lock wait plus 4 s) refuses the launch with
the broker's reason.

The broker lives as long as its stdin. End of file on stdin, a broken stdout,
a full outbound queue or 15 s with no frame from the desktop ends it. It then
denies every held call, removes its socket and exits. A call made after that
finds no socket and is denied. Nothing a broker denied is replayed when a new
broker starts (S5).

A broker that exits while its agents run and the link is up is restarted by
the desktop after 1 s, doubling to 60 s, with 25% jitter. Three reasons stop
the retries, with the host's guard set to Needs attention and the reason
shown: `folder-unsafe`, `socket-path-too-long` and a version or
protocol mismatch. A click on **Retry guard** or a new link starts again.

A host whose effective guard turns off keeps its broker while agents run, and
the desktop sends a policy with `active` false. `Policy::check` then returns
no finding, so the check allows and the CLI's own supervised approval stays.

### The socket and its folder

Base: `$XDG_RUNTIME_DIR` when the broker's environment sets it to an absolute
path, otherwise `~/.local/state`. The broker's folder is
`<base>/tauminus/guard/`. The broker creates `tauminus` and `guard` with mode
0700 when they are missing. It checks only `guard`: a symbolic link, another
owner, or any group or other permission bit makes it exit with
`folder-unsafe` before it binds. The folder `tauminus` is shared with the
journal of ADR 0037, and the broker does not change its mode.

- Names: `<device>-<host>.sock` and `<device>-<host>.lock`. `<device>` is the
  first 16 lower-case hex digits of SHA-256 of this device's id (the sync
  device id of [ADR 0030](0030-sync.md)). `<host>` is the same for the saved
  host's id. Two devices, or two saved hosts that reach one machine as one
  account, get separate brokers and sockets.
- The desktop passes the socket path to the broker, and the broker reports
  the bound absolute path in its `bound` frame. The desktop writes that path
  into the hook command with `--socket`. The check computes nothing from its
  own environment, so a tmux server started with another environment still
  reaches the broker.
- Lock: the broker answers the desktop's `hello` first. It then takes
  `flock(2)` exclusive on its `.lock`, retrying for up to 16 s. The wait
  covers an old broker of the same device and host, which ends at most 15 s
  after its desktop stopped sending. During the wait the broker keeps reading
  frames: it answers `heartbeat`, applies `policy` and answers `register`, so
  the desktop's 15 s loss timer does not fire. Holding the lock proves no
  other broker uses this name, so the broker then removes a leftover `.sock`,
  binds a new one and sends `bound`. A lock still held after 16 s makes the
  broker exit with `broker-busy`.
- Socket: bound under umask 0177, so it has mode 0600 from creation. A path
  longer than the platform's `sun_path` allows (107 bytes on Linux, 103 on
  macOS) makes the broker exit with `socket-path-too-long`.
- Peer check on the broker: each accepted connection's peer uid is read with
  `SO_PEERCRED` on Linux and `getpeereid` on macOS. A uid other than the
  broker's own closes the connection unread.
- Owner check on the client: the check takes the `--socket` path, calls
  `lstat` on its folder and on the socket, and applies the folder rule above.
  A file that is not a socket, is owned by another uid, or has a mode other
  than 0600 is not connected to.
- macOS may ignore a socket file's mode on `connect`. There the folder's mode
  0700 and the peer check carry the protection.

The socket is reachable by processes of the same OS user only. The threat
review of `M11-07` revisits hosts where several people share one account.

### Agents are registered with the broker

The desktop registers each agent before it launches it, with its
`TAUMINUS_AGENT` key, its `TAUMINUS_SESSION` token when the runtime has one,
and the agent's name. A check names its agent key. A key the broker does not
hold is denied. A session token that differs from the registered one is
denied. This routes a held call to the right session row.

The broker holds at most 256 agents. A 257th `register` gets
`register-refused` and the broker keeps running; the launcher refuses that
agent with the reason.

After a reconnect the new broker holds no registration. The desktop registers
again every agent its session records say still runs on the host. Calls made
before that are denied.

### Wire framing

Both links use the same framing: a 4-byte unsigned big-endian length, then
that many bytes of one UTF-8 JSON object. The reader compares the length with
the limit of its link before it reads the body. Every object has a `type`
field. JSON fields not listed for a type are a protocol error, as are a
missing field, a wrong field type and invalid UTF-8.

| Link | Most bytes in one frame | On a frame over the limit or a protocol error |
|---|---|---|
| Desktop and broker (exec channel stdio) | 1 MiB | The receiver ends the link. A broker denies every held call and exits. A desktop closes the channel, which ends the broker. |
| Check and broker (socket) | 512 KiB | The receiver denies the call and closes the connection. |

Every writer emits raw UTF-8 JSON. It escapes only `"`, `\` and the control
characters U+0000 to U+001F, and never writes a `\u` escape for any other
character. A reader refuses a `\u` escape outside that set as a protocol
error. Field limits, in bytes of UTF-8 before JSON escaping:

| Field | Limit | Why |
|---|---|---|
| `command` | 64 KiB | `MAX_LINE` of ADR 0006. A longer command is denied by the check before it connects. |
| `cwd` | 4 KiB | `PATH_MAX` on Linux |
| `agent`, `session` | exactly 32 lower-case hex digits | The desktop generates them in that form (ADR 0037, ADR 0044). Any other character, upper case included, is refused. |
| `name` (agent name) | 64 | shown in the dialog |
| `reason` | 512 | one line the agent prints |
| `allow`, `deny` | 401 patterns in all, each at most 256 characters (at most 1024 bytes) with no control character | The pattern rules of ADR 0006. `Policy::check` flags every line unread when a host gathers more than 400 patterns, so the desktop sends at most 401 and patterns past that change no verdict. |
| `findings` | 64 entries, each a rule id of at most 32 bytes and a text of at most 200 characters (at most 800 bytes) | `MAX_FINDINGS` and `MAX_SHOWN` of ADR 0006 |

`MAX_PATTERN` and `MAX_SHOWN` count characters (`chars()`), and a character
is at most 4 bytes of UTF-8. Escaping grows a control character to 6 bytes
(`\u00XX`) and `"` or `\` to 2 bytes; every other character keeps its UTF-8
length. The worst cases, field names and punctuation included:

- `check`: a 64 KiB command of control characters (384 KiB) and a 4 KiB
  `cwd` of them (24 KiB). Under 410 KiB, which fits 512 KiB.
- `policy`: 401 patterns of 256 four-byte characters, 1024 bytes each, or of
  256 escaped `"`, 512 bytes each. Under 410 KiB, which fits 1 MiB.
- `held` and `call`: the `check` worst case plus 64 findings of 200 control
  characters (1200 bytes and a rule id each, under 80 KiB). Under 500 KiB,
  which fits 1 MiB.

Numbers on the wire are unsigned integers below 2^53, so a JSON reader of
any language reads them exactly.

### Messages from the desktop to the broker

| `type` | Fields | Broker action |
|---|---|---|
| `hello` | `protocol` (1) | Must be the first frame and come once. The broker answers `hello` at once, before it takes the lock. A second `hello` or another protocol number is a protocol error. |
| `policy` | `revision`, `active`, `allow`, `deny` | Replaces the snapshot and answers `applied`. `revision` is at least 1 and must be above the current one, or it is a protocol error. Every held call is denied with `policy-changed` and reported as `cancelled`. |
| `heartbeat` | `seq`, `revision` | Answers `heartbeat` with the same `seq`. `revision` is that of the last `policy` frame the desktop wrote on this channel, or 0 before the first. |
| `register` | `agent`, `session` (or `null`), `name` | Adds the agent and answers `registered`, or `register-refused` past 256 agents. |
| `unregister` | `agent` | Removes the agent and denies its held calls with `agent-ended`. |
| `answer` | `id`, `revision`, `decision` (`allow` or `deny`) | See "Held calls". An `id` the broker does not hold is dropped, since the call may have ended already. |
| `spool-ack` | `epoch`, `upto` | The desktop recorded spool records of this epoch up to this sequence number; the broker removes them. An ack whose `epoch` is not the spool's current one is dropped. |

`revision` is the host's `PolicyRevision` of `M6-02`. It changes whenever the
host's effective policy changes, from any source: an edit of the host or of a
group above it, a move to another group, the `prod` tag, a sync that applies
another device's edit, and an import. For each change the desktop sends a
`policy` frame and waits up to 5 s for `applied` with that revision. A write
that fails, or no `applied` in 5 s, closes the channel, so every call on that
host is denied until a new broker holds the new policy. The save then reports
"Saved. Not applied on <host>: agent calls there are denied until the guard
reconnects."

### Messages from the broker to the desktop

| `type` | Fields | Meaning |
|---|---|---|
| `hello` | `protocol`, `version`, `os`, `arch`, `spool`, `helper` | The helper's protocol, version, target, the absolute path of the spool, and the inode, mtime and SHA-256 of its own binary. Sent before the lock wait. The desktop closes the channel when `protocol` or `version` differs from the helper it bundles. |
| `bound` | `socket` | The broker holds the lock and has bound this absolute socket path. Sent once. |
| `applied` | `revision` | The snapshot now holds this revision. |
| `registered`, `register-refused` | `agent`, and `reason` for a refusal | Answer to `register`. |
| `heartbeat` | `seq` | Answer to the desktop's heartbeat. |
| `held` | `id`, `revision`, `agent`, `session`, `cwd`, `command`, `findings` | A call that needs the user. The desktop shows it (`M6-10`). |
| `cancelled` | `id`, `reason` | A held call ended without an answer: policy change, deadline, agent ended, client gone. The desktop closes its dialog with the reason. |
| `call` | `id`, `revision`, `agent`, `session`, `cwd`, `command`, `findings`, `outcome` (`allowed` or `denied`), `reason` | One record per finished call, for the sealed event of ADR 0038 (`M6-09`). |
| `probe` | `agent` | The agent's `SessionStart` hook reached the broker. |
| `spooled` | `epoch`, `records` (at most 1024), `dropped`, `upto` | Denials the check wrote to the spool while no broker answered. See "The spool of denials made without a broker". |
| `error` | `code`: `broker-busy`, `folder-unsafe`, `socket-path-too-long`, `protocol-error`, `heartbeat-lost`, `queue-full` or `helper-changed` | Sent once before the broker exits on a failure it can name. |

`id` counts up from 1 for each broker run. An answer travels on the same
channel as the `held` frame it answers, and that channel dies with its broker,
so an answer cannot reach a later broker whose ids start at 1 again. When the
channel closes, the desktop drops every dialog of that host with the reason
"guard link lost".

Frames to the desktop wait in one queue of at most 64 frames and 4 MiB. A
frame that does not fit ends the broker with `queue-full`, as a lost link
does.

### Messages from the check to the broker

One request and one reply per connection. The broker closes the connection
after the reply.

| `type` | Fields | Sent by |
|---|---|---|
| `check` | `protocol` (1), `agent`, `session` (or `null`), `cwd`, `command` | the check |
| `probe` | `protocol` (1), `agent`, `session` (or `null`) | the check with `--probe` |
| `verdict` | `decision` (`allow` or `deny`), `reason` (empty on allow) | the broker |

A `probe` gets a `verdict` too. The broker allows it when the agent key is
registered and the session token matches, and then sends `probe` to the
desktop. Otherwise it denies with `unknown-agent` and sends nothing. A probe
needs no policy and is never held. The check with `--probe` exits 0 on allow.
On a deny it prints the reason and exits 2, which a `SessionStart` hook cannot
use to stop the agent; the missing `probe` frame is what the desktop acts on.
A probe writes nothing to the spool.

### The check

The check reads the CLI's hook input from stdin, at most 1 MiB, and takes the
shell command and working directory from it. For Claude Code these are
`tool_input.command` and `cwd` of the `PreToolUse` input. It reads
`TAUMINUS_AGENT` and `TAUMINUS_SESSION` from its environment. It exits 0 and
prints nothing to allow. It prints one line with the reason to stderr and
exits 2 to deny.

The launch registers the check for the CLI's shell tool only. For Claude
Code that is the `PreToolUse` matcher `Bash`. A file edit, a read, a search or
any other tool never runs the check, so it never meets `bad-input`. Those
tools stay under the CLI's own supervised approval (ADR 0038).

Claude Code blocks a tool call on exit 2 (ADR 0037 spike). Per its hook
documentation, any other non-zero exit is a non-blocking error and the call
goes on. The launch therefore registers the hook as the shell line
`'<install path>' check --socket '<socket>' --spool '<spool>' || exit 2`.
Each of the three paths is absolute: `~` inside single quotes does not
expand. The desktop takes the install path from SFTP `realpath` at install,
the socket path from the broker's `bound` and the spool path from its
`hello`. A `'` in a path is written as `'\''`. A missing binary (exit 127), a
binary that cannot run (126) and a check killed by a signal (128 plus the
signal) all become exit 2. `M6-06` tests each of
the three. Allow prints nothing, so the CLI's own supervised approval still
runs after it (ADR 0038).

### The spool of denials made without a broker

A denial the broker never saw cannot reach the desktop as a `call` record.
The check writes each such denial to its spool. The `--spool` path names the
data file, `~/.local/state/tauminus/guard-spool/<device>-<host>.jsonl`.
Beside it sit the counter file `<device>-<host>.seq` and the lock file
`<device>-<host>.lock`. The broker creates the folder with mode 0700 at
start, and the check creates the files with mode 0600. The check writes
nothing to a folder or file that fails the folder rule of "The socket and its
folder". The spool survives a reboot, which `XDG_RUNTIME_DIR` does not.

- Record: one JSON line with the spool's epoch, a sequence number, the agent
  key, the host time in milliseconds, the reason code and the SHA-256 of the
  command in hex. No command text, working directory or pattern, so G4
  holds. The values take at most 181 bytes (32, 16, 32, 13, 24 and 64), and
  with one-letter field names a record is under 256 bytes. The digest lets
  the user match a denial with a command they know; for a short command it
  is no secret, because anyone can hash guesses.
- Lock: every reader and writer of the three files takes `flock(2)`
  exclusive on `.lock`, which is never renamed, for at most 1 s. On a
  timeout, a full disk or any write error the denial still stands, and the
  record is lost uncounted.
- Counter: `.seq` holds `epoch` (32 random lower-case hex digits), `next`
  (the next sequence number, from 1), `low` (every record numbered below it
  was acknowledged or dropped) and `dropped` (records removed before an
  acknowledgement in this epoch). It is rewritten whole: written to a
  temporary file, then renamed over `.seq`. Nothing lowers `next` within an
  epoch. A `.seq` that is missing or does not parse is replaced with a new
  epoch, `next` and `low` at 1 and `dropped` at 0. Records of the old epoch
  keep their epoch in the file, so no number of the new epoch collides with
  them.
- Append: under the lock the check writes `.seq` with `next` one higher, and
  only then appends the record with the old `next`. A crash between the two
  leaves an unused number and loses that one record uncounted. A number is
  never used twice.
- Trim: an append that would pass 4096 records (1 MiB at 256 bytes each)
  trims first. The check writes the newest 2048 records to
  `<device>-<host>.jsonl.new`, adds the removed records numbered at or above
  `low` to `dropped`, sets `low` to the first kept number, writes `.seq`, and
  then renames `.new` over the data file. A crash after `.seq` is written and
  before the rename leaves records below `low` in the file. Every reader
  skips them, and the next trim or removal drops them without counting them
  again. A leftover `.new` is overwritten by the next trim.
- Drain: the broker drains after it sends `bound`, after each `spool-ack`
  while records remain, and at every 12th heartbeat it receives (every 60 s).
  It reads under the lock the records of the current epoch numbered at or
  above `low` and any records of an older epoch, at most 1024, and sends them
  in one `spooled` frame with the current `epoch`, `dropped` and `upto`, the
  highest number sent in the current epoch. It sends no other `spooled` frame
  before the `spool-ack` of that one. On `spool-ack` it sets `low` to
  `upto + 1`, writes `.seq`, and then rewrites the data file without the
  acknowledged records and the older-epoch records that frame carried,
  through `.new` and a rename as a trim does. A lock wait that times out
  skips the drain until the next trigger.
- Desktop: it records each record as a sealed denial event (`M6-09`) unless
  its number is at or below the highest number it recorded for that host and
  the record's own epoch. It keeps that mark for the 4 most recent epochs of
  each host in `state.db`
  ([ADR 0042](0042-device-state.md#amendment-guard-helper-records)).
  `dropped` is the epoch's running total, and the desktop records one event
  for each increase. A record sent twice, by a broker that ended before its
  `spool-ack` or by an old and a new broker of one name, is therefore
  recorded once.

### The broker's evaluation

- The broker holds one snapshot: `Policy` and its revision, 0 before the
  first `policy` frame. Until that frame it denies every check with
  `policy-unavailable`.
- The broker checks the agent key, the session token and the policy before
  it queues a request, so an unknown key costs no evaluation.
- Each agent key has at most 4 requests queued or being evaluated. A 5th is
  denied at once with `agent-busy`. The queue serves agent keys round robin,
  so one agent delays another agent's call by at most 4 evaluations (0.4 s
  at the budget below). Several agents that flood together can still push a
  call past 3 s, and that call is denied with `check-timeout`. This is
  accepted, since it fails closed.
- Evaluations run one at a time on one worker thread. `Policy::check` costs
  O(n·d) for n bytes and depth d ≤ 8 under the budget of ADR 0006 (8 × 64 KiB
  lexed, 64 Mi comparisons). ADR 0006 measured its slowest adversarial line
  under 0.1 s in a release build. In the broker that figure is a budget that
  `M6-04` tests.
- Each verdict is tagged with the revision of the snapshot it used. When a
  `policy` frame arrives before the verdict is sent or the `held` frame is
  written, the broker evaluates the command again against the new snapshot,
  inside the same 3 s deadline. Once the `held` frame is written, a `policy`
  frame ends the call with `policy-changed` (see "Held calls").
- A verdict with `incomplete` set is denied with `incomplete`. The command
  ends inside a quote, a heredoc or a continued line, so the shell would read
  part of it as something else.
- A verdict with no finding allows at once, with no round trip to the desktop.
  The broker then sends the `call` record.
- A verdict with a finding, an unread part or an opaque part becomes a held
  call. Whether the dialog asks for the typed host name is the desktop's
  choice under the amended [ADR 0006](0006-prod-guard.md#amendment-high-impact-and-the-typed-host-name).
- A heartbeat's `revision` names the last `policy` frame the desktop wrote
  before it on the same channel. The broker reads frames in order, so its
  snapshot already holds that revision. A different value means a `policy`
  frame was lost or skipped. The broker treats it as a protocol error and
  exits.

A rule saved on the desktop reaches the broker one channel trip later. A
check whose verdict was sent inside that trip used the previous revision, as
an Enter pressed in that time does in a pane.

### Held calls

- At most 16 calls are held per broker. A 17th call that needs the user is
  denied at once with `too-many-held`, while the 16 keep waiting. A call with
  no finding is never held and never counts.
- A held call ends on the first of:
  - an `answer` with its `id` and the current `revision`: `allow` allows and
    `deny` denies with `denied-by-user`;
  - an `answer` with its `id` and another `revision`: denied with
    `policy-changed`;
  - a new `policy` frame: denied with `policy-changed`, so an approval from an
    older revision needs a new check (27-R5);
  - 300 s after its `held` frame was written, with no answer: denied with
    `no-answer`;
  - `unregister` of its agent: denied with `agent-ended`;
  - the check's connection closing: the call is dropped and `cancelled` is
    sent;
  - the broker ending: the check sees the connection close and denies with
    `no-verdict`.
- Each end except an allow sends `cancelled` to the desktop when the channel
  still works.

The approval binds to the request `id` and the policy `revision`. The answer
needs no separate signature: the desktop writes to the channel's stdin through
SSH, and the SSH transport authenticates it. A process of the same OS user
on the host is outside this guarantee (see "What the helper does not deny").

### Deadlines

All deadlines use the monotonic clock.

| Deadline | Value | Who enforces it | On expiry |
|---|---|---|---|
| Connect | 2 s | check: from the hook input read to the request written, including the folder and owner checks | deny `connect-timeout` |
| Request read | 2 s | broker: from accept to the full request read | close; the check denies `no-verdict` |
| Evaluation | 3 s | broker: from the request read to the verdict sent or the `held` frame written, queue time and a second evaluation included | deny `check-timeout` |
| Hold | 300 s | broker: from the `held` frame written | deny `no-answer` |
| Check total | 310 s | check: from start to the verdict read | deny `no-verdict` |
| Spool write | 1 s | check: from the deny decision to the record written, the lock wait included | the record is lost uncounted; the check still exits 2 |
| CLI hook timeout | 330 s | the agent CLI, set by the launch where the CLI takes one | per CLI, see "Still open" |
| Heartbeat | 5 s | desktop sends `heartbeat` every 5 s | none on its own |
| Loss | 15 s | broker: no frame from the desktop; desktop: no frame from the broker | broker denies every held call and exits; desktop closes the channel |
| Policy applied | 5 s | desktop: from the `policy` frame written to `applied` | desktop closes the channel |
| Spool lock in a drain | 1 s | broker | the drain waits for its next trigger |
| Lock wait | 16 s | broker: from `hello` sent to `bound` sent; heartbeats are answered meanwhile | exit `broker-busy` |
| Broker ready | 20 s | desktop: from the exec to `bound`, `applied` for the first policy and `registered` for the launching agent | launch refused |

The 2 s connect, the 3 s evaluation and the 300 s hold add up to 305 s,
inside the check's 310 s. A denial at 310 s spends at most 1 s more on the
spool, so the check exits by 311 s, inside the CLI's 330 s, and before the
CLI gives up on the hook. The 16 s lock wait is longer than the 15 s loss, so
a new broker outlasts an old one of the same name. The new broker sends
`hello` before its lock wait and answers heartbeats during it, so its own
desktop's 15 s loss timer runs on live frames, and the 20 s ready deadline
covers the 16 s wait.

The evaluation deadline equals the 3 s after which the pane marks a check
`unchecked` (ADR 0006). The pane then asks; the agent path denies (D34).

### Limits

| Item | Limit | Past it |
|---|---|---|
| Open check connections per broker | 32, held ones included | The broker writes a `verdict` deny `broker-full` to the 33rd without reading it, then closes it. |
| Held calls per broker | 16 | denied `too-many-held` |
| Requests queued or evaluated per agent key | 4 | denied `agent-busy` |
| Registered agents per broker | 256 | `register-refused`; the launch is refused |
| Outbound queue to the desktop | 64 frames and 4 MiB | broker exits `queue-full` |
| Hook input on stdin | 1 MiB | denied `bad-input` |
| Spool | 4096 records, under 1 MiB | trimmed to the newest 2048; the removed ones are counted in `dropped` |

Memory budget of a broker, which `M6-04` tests: 32 connections × 512 KiB
(16 MiB), one inbound frame (1 MiB), the outbound queue (4 MiB), the
snapshot (under 1 MiB), one evaluation's working memory (4 MiB) and one
drain (256 KiB). The sum is under 27 MiB. An evaluation lexes at most
`MAX_WORK`, 8 × 64 KiB characters or 2 MiB of UTF-8, and only one runs at a
time; the 4 MiB covers that text and the words and commands built from it,
and `M6-04` measures it. A drain holds at most 1024 records of 256 bytes, and
its rewrite of the data file streams it line by line. The `spooled` frame it
builds waits in the outbound queue counted above.

### Every failure the helper can see denies

Each row denies the call or refuses the launch. "Agent prints" is the reason
code followed by a sentence in English, which the agent shows in its
terminal. Rows marked "spool" are written to the spool and reach the desktop
as a sealed denial event at the broker's next drain. The first two rows leave
no spool record and no `call` record, so no sealed event records them (see
"Disagreements with other documents").

| Failure | Seen by | Agent prints | The user sees |
|---|---|---|---|
| The helper binary is missing or cannot run | hook shell, exit 127 or 126, turned into exit 2 | the shell's message | the agent's output, with no sealed event; the host's guard shows Needs attention at the next broker start, which fails the `lstat` check |
| The check is killed by a signal | hook shell, exit 128 plus the signal, turned into exit 2 | the shell's message | the agent's output, with no sealed event |
| Hook input over 1 MiB, not JSON, or without a command | check (spool) | `bad-input` | the agent's output; the spooled event |
| `command` over 64 KiB or `cwd` over 4 KiB | check (spool) | `too-long` | the agent's output; the spooled event |
| `TAUMINUS_AGENT` unset or not 32 lower-case hex digits | check (spool) | `no-agent` | the agent's output; the spooled event |
| `TAUMINUS_SESSION` set and not 32 lower-case hex digits | check (spool) | `bad-session` | the agent's output; the spooled event |
| `--socket` folder missing, a symbolic link, owned by another uid, or open to group or other | check (spool) | `folder-unsafe` | the agent's output; the spooled event |
| No socket file: no broker runs (desktop away, channel closed, broker exited) | check (spool) | `no-broker` | the agent's output; the host's guard shows Not connected; the spooled event |
| Socket file present, connect refused (a broker that was killed) | check (spool) | `broker-gone` | the agent's output; the desktop restarts the broker; the spooled event |
| Socket that is not a socket, owned by another uid, or not mode 0600 | check (spool) | `wrong-socket-owner` | the agent's output; the spooled event |
| Connect and send not done in 2 s | check (spool) | `connect-timeout` | the agent's output; the spooled event |
| Connection closed with no verdict, or a reply that does not parse | check (spool) | `no-verdict` | the agent's output; the spooled event |
| No verdict in 310 s | check (spool) | `no-verdict` | the agent's output; the spooled event |
| Peer uid differs from the broker's | broker closes unread; check (spool) | `no-verdict` | the agent's output; the spooled event when the check can write its spool. A check of another uid fails the owner check first and denies `wrong-socket-owner`. |
| 32 connections already open | broker writes `verdict` deny `broker-full` unread, then closes; check (spool) | `broker-full` | the agent's output; the spooled event |
| Request not read in 2 s, over 512 KiB, or not parsing | broker | `bad-request` | the agent's output; a `call` record |
| Request `protocol` other than the broker's | broker | `protocol-mismatch` | the agent's output; a `call` record |
| Agent key not registered, or session token not the registered one | broker | `unknown-agent` | the agent's output; a `call` record |
| No `policy` frame received yet | broker | `policy-unavailable` | the agent's output; a `call` record |
| Evaluation over 3 s, or the evaluation panics | broker | `check-timeout` or `check-failed` | the agent's output; a `call` record |
| A held call would be the 17th | broker | `too-many-held` | the agent's output; a `call` record |
| The agent already has 4 requests queued or evaluated | broker | `agent-busy` | the agent's output; a `call` record |
| The command is incomplete (open quote, heredoc or continued line) | broker | `incomplete` | the agent's output; a `call` record |
| A new `policy` frame, or an answer with another revision, while held | broker | `policy-changed` | the dialog closes with "policy changed"; the agent's output |
| No answer in 300 s | broker | `no-answer` | the dialog closes with "no answer in 5 minutes"; the agent's output |
| The user denies | broker | `denied-by-user` | the agent's output |
| The agent is unregistered while held | broker | `agent-ended` | the dialog closes with "agent ended" |
| Writing a frame to the desktop fails, or the outbound queue is full | broker, which then exits | `no-verdict` for held calls, then `broker-gone` or `no-broker` | dialogs close with "guard link lost"; the broker restarts by the backoff |
| 15 s with no frame from the desktop | broker, which then exits | `no-verdict`, then `no-broker` | the host's guard shows Not connected |
| End of file on stdin, a frame from the desktop over 1 MiB, not parsing, or a heartbeat revision that differs | broker, which then exits | `no-verdict`, then `no-broker` | dialogs close with "guard link lost"; the broker restarts by the backoff |
| The broker crashes | held checks see the connection close | `no-verdict`, then `broker-gone` | dialogs close with "guard link lost"; the broker restarts by the backoff |
| The broker's lock is held after 16 s | broker exits `broker-busy` | `no-broker` | the launch is refused, or the restart backoff runs, with the reason |
| `guard` folder unsafe, or the socket path too long | broker exits before it binds | `no-broker` | the host's guard shows Needs attention with the path and the reason; no retry until **Retry guard** |
| Helper version or protocol differs from the bundled one | desktop closes the channel | `no-broker` | Needs attention with "this app needs guard helper V; the host has U" and **Update helper**; no retry |
| The helper binary changed while the broker runs, outside an install run of this desktop | broker exits `helper-changed` | `no-verdict`, then `no-broker` | Needs attention with "the guard helper on <host> changed"; no retry. A successful install run restarts the broker and clears it. |
| A frame from the broker over 1 MiB, not parsing, or 15 s with none | desktop closes the channel | `no-broker` | the host's guard shows Not connected; the broker restarts by the backoff |
| No `applied` within 5 s of a `policy` frame, or the frame cannot be written | desktop closes the channel | `no-broker` | the save says "Not applied on <host>"; the broker restarts by the backoff |
| The broker is not ready within 20 s of a launch | desktop | none, the agent does not start | the launcher refuses with the broker's reason |
| `register-refused` | desktop | none, the agent does not start | the launcher refuses with "256 agents already run on <host>" |
| Host OS or architecture with no helper | desktop | none, the agent does not start | the launcher shows agents as unavailable on that host with the reason |

### What the helper does not deny

In these cases no check runs, or its deny never reaches the CLI, so no
failure row above applies. Each is listed with how Tauminus detects it.

| Case | What happens | Detection |
|---|---|---|
| (a) An agent runs with no working hook: a settings layer of the user or the project removes it, the CLI ignores the per-run override, or the agent started before its host became guarded | Its shell calls run with no check | The launch also registers a `SessionStart` hook that runs `check --probe`. The broker reports `probe` per agent key. An agent counts as guarded only after its probe. The desktop stores the probe state of each agent key (`pending` with the launch time, `seen` or `missing`) in the agent's session record in `state.db` ([ADR 0042](0042-device-state.md#amendment-guard-helper-records)), so a desktop restart keeps it. The 30 s timer runs only for a launch this desktop made. With no probe 30 s after that launch, the state becomes `missing` and the agent's session shows Needs attention with "This agent is not guarded" and offers **End process**. A `pending` state older than 30 s found at start becomes `missing` the same way. An agent with no probe state in this device's records gets no such mark. Nothing ends by itself (N1). The 30 s is a budget `M6-06` measures. A hook removed after the probe, by an edit of a settings layer that the CLI reads during the session, is not seen. |
| (b) The helper binary on the host is replaced or edited | A replaced check can allow without asking the broker | The broker records its binary's inode, mtime and SHA-256 at start and reports them in `hello`. It compares inode and mtime at every heartbeat, and a change ends it with `helper-changed`. The desktop compares the reported SHA-256 with the bundled digest. A replacement made and undone between two heartbeats is not seen. |
| (c) An agent's shell command writes to the guard, install or spool folders, or to the CLI's settings files | It can remove the hook or replace the helper for later calls | The built-in rule `guard-tamper` (`M6-02`, [ADR 0006](0006-prod-guard.md#the-guard-tamper-rule)) flags a command with a word or redirect target that names these places after quotes are removed and `.` and `..` are resolved, whatever comes before the name: `~`, `$HOME`, `"$HOME"`, an absolute path or a relative one. On a `prod` host it asks for the typed host name. A file edit tool goes through the CLI's own supervised approval. The rule does not see: a `cd` followed by a relative path (`cd ~/.local && rm -rf share/tauminus`), since it tracks no working directory; a path built from a variable or a command's output (`$D/tauminus`); a symbolic link made by an earlier command; a script run by file name; and a program that writes there without the path on its command line. Detection (a) and (b) catch part of what the rule misses. |
| (d) Another process of the same OS user attacks the broker: `ptrace`, a write to its stdin through `/proc/<pid>/fd/0` when sshd gives it a pipe, or a forged frame on the socket | It can forge an answer or a policy | Not detected in this EPIC. The guard does not defend against the user's own account. `M11-07` reviews this path. |
| (e) The hook's shell itself is killed (the OOM killer, `SIGKILL` from another process) before it can turn the check's status into exit 2 | The CLI sees a hook that died by a signal. The CLI treats any exit other than 2 as a non-blocking error (see "The check"), so the tool call goes on unchecked | Not detected in this EPIC. No spool record and no `call` record exist. |
| (f) The hook runs past the CLI's hook timeout | The CLI stops waiting. If it treats that as a non-blocking error, the call goes on unchecked | The check exits by 311 s and the launch sets 330 s, so this needs a CLI that ignores the setting or a host stalled for 19 s past the check's own deadline. How each CLI treats a timeout is in "Still open". |

### Where the helper comes from

- Targets: `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`,
  `x86_64-apple-darwin` and `aarch64-apple-darwin`. The Linux builds are
  static. The macOS builds link only `libSystem`, which macOS ships and which
  Apple does not offer as a static library. Each binary has a size budget of
  3 MiB that `M6-04` tests.
- The four binaries ship inside the app bundle with their SHA-256 digests.
  The helper version is the app version.
- No Windows helper exists. A guarded Windows host gets no broker, and the
  launcher shows agents as unavailable there with the reason (H6). FreeBSD
  and any other architecture are treated the same way.
- The desktop picks the target from `uname -s` and `uname -m`, read through
  `HostExec`.

### Installing and checking the version

The install follows the plan rules of
[ADR 0043](0043-host-installs.md#one-action-one-confirmation-one-list-of-commands):

- It starts only from an **Install helper** or **Update helper** click, in
  the host's settings or in the launcher's reason for an unavailable agent.
- The backend builds a single-use plan: host id, the effective account
  (`id -u`), the host's policy revision, the target, the helper version, the
  bundled SHA-256 and the destination path. The dialog shows the host, the
  account, the path, the size and the digest. On a `prod` host it also asks
  for the typed host name.
- The run claims the plan with one atomic change from `open` to `claimed`. A
  second claim runs nothing. A plan expires 5 minutes after it was built.
- Before the first write the backend recomputes the account, the policy
  revision, the target and the digest. Any difference rejects the run and
  offers **Review again**.
- The run writes an `install_runs` row ([ADR 0042](0042-device-state.md#amendment-install-runs))
  before the first write, with `runtime` set to `guard-helper`. No helper
  file is written without that row (N1, spec 25 rule 7). The run has SFTP
  steps and no shell argv, so `argv` holds the step list the dialog shows:
  `mkdir <folder>`, `put <partial> <size> sha256:<digest>`,
  `rename <partial> <path>` and `<path> version`. `argv_digest` is the
  SHA-256 of that list, computed as for any other run
  ([ADR 0042](0042-device-state.md#amendment-guard-helper-records)).

The run:

1. Path: `~/.local/share/tauminus/guard/<version>/tauminus-guard`. The
   folders get mode 0700.
2. Upload over SFTP to `tauminus-guard.partial-<16 random hex>` in the
   version folder, mode 0700. The random name keeps two runs, from two
   devices, from writing one file.
3. Read the file back over SFTP and compare its SHA-256 with the bundled
   digest.
4. Rename it to `tauminus-guard` with the `posix-rename@openssh.com` SFTP
   extension, which replaces a file in one step. A server without the
   extension gets a plain SFTP rename, which fails when the target exists.
5. Run `<path> version` through `HostExec`. Its version and protocol must
   equal the bundled ones. Only then does the host show the helper as
   installed.
6. Restart the host's broker when one runs. A rename onto the running
   version's path gives the file a new inode, so the old broker ends with
   `helper-changed` at its next heartbeat. From step 4 to the restart the
   desktop treats `helper-changed` from that host as expected, closes the
   channel and starts a new broker with no backoff. A successful run clears
   Needs attention from an earlier `helper-changed` on that host. Calls in
   the gap are denied with `no-verdict` or `no-broker`. When step 5 fails,
   the new broker's `hello` fails the version check and the host shows Needs
   attention as the failure table says.

No download runs on the host. The host runs no `curl`, `wget`, package manager
or other fetch for the helper; every byte comes from the app bundle over
SFTP.

| Install failure | What the user sees |
|---|---|
| Plan expired, claimed twice, or the recompute differs | The dialog shows what differs and **Review again**. Nothing is written. |
| Upload fails or the link drops | The run ends Unknown with "install interrupted at HH:MM". The partial file stays until the next run of that version removes partial files older than 1 hour. |
| Digest of the read-back differs | The partial file is removed and the dialog says the upload was corrupted. |
| Rename fails (no extension and the target exists, or a server error) | The partial file is removed and the dialog shows the server's message. The existing `tauminus-guard`, if any, stays. |
| `version` fails or prints another version or protocol | The dialog shows the output. The helper shows as Check failed, and agents stay unavailable. |

Before each broker start, the desktop checks by SFTP `lstat` that the binary
is a regular file owned by the user, with no group or other write bit, and of
the bundled size. The `hello` frame then carries the helper's version,
protocol and digest, which must equal the bundled ones.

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
  **Remove** action. **Remove** first lists the running agents whose hook
  names that version, and their next calls are denied with the shell's
  message once it is gone.
- Agents that run across an app update keep their hook path. The new app
  starts no broker until **Update helper** succeeds, so their calls are
  denied with `no-broker` until then. After the update, a hook with the old
  version reaches the new broker when the protocol numbers match. When they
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
- Plan 3.6 puts one socket at a fixed path. This ADR names the socket per
  device and saved host and passes it with `--socket`, so two devices on one
  account each keep their own broker.
- Codex. The amended ADR 0037 says Codex on a guarded
  host runs no hook and "Its guard stays the approval policy of ADR 0038".
  The approval policy alone asks the user in the terminal and never runs
  `Policy`, so 27-R4 fails. This ADR supersedes that sentence: Codex is
  unavailable on guarded hosts until a route reaches this check. `M6-07` owns
  finding the route, starting with the approval requests of the Codex app
  server, which ADR 0038 lists as a caller. `M6-07` also says "command hook",
  which the amended ADR 0037 rules out on a guarded host.
- [ADR 0043](0043-host-installs.md#versions-and-sessions-that-are-running)
  says Tauminus does not push a package from this computer over SFTP. The
  helper is the one exception. It is Tauminus's own binary, built and signed
  in its release, and no distribution packages it, so Tauminus is its
  distributor in any case. Every other rule of ADR 0043 applies to its
  install.
- Spec 27 and rule A5 want every denial recorded as a sealed event. The spool
  records denials made without a broker, but a denial still leaves no sealed
  event when:
  - the spool is trimmed before a drain (counted in `dropped`);
  - its lock, its 1 s deadline or a write fails, or the check crashes between
    the counter and the record (uncounted);
  - a `call` record is in flight as the channel dies;
  - the hook's shell turns exit 127 (helper binary missing), 126 (cannot
    run) or 128 plus a signal (check killed) into exit 2. No check code runs
    or finishes, so neither the spool nor a `call` record holds it.

  `M6-09` owns closing or accepting these losses.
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
  `no-broker` (`M6` exit criterion 2).
- The broker uses one exec channel per guarded host for its whole life. With
  the channels [ADR 0010](0010-connections-and-forwarding.md) counts, a
  connection to a guarded host with agents running holds: the broker, the
  journal reader of ADR 0037, the project-files SFTP session, the SFTP page's
  browse session when open, and one `HostExec` call at a time (`uname`,
  `id -u`, `version`, Git status). That is 5 of OpenSSH's default
  `MaxSessions` of 10, so panes and transfers share the other 5. An install
  run opens one more SFTP channel while it runs, and its `version` call takes
  the `HostExec` slot. The "about 6 for transfers" of ADR 0010 becomes about 5
  on such a host. A refused channel open is reported as ADR 0044 and ADR 0010
  describe.
- After a held call is allowed on the desktop, the CLI's supervised mode may
  ask again in the terminal. The guard and the CLI's approval are separate
  rules.
- An agent the user starts by typing its command in a pane has no hook. The
  pane guard checks the line that starts it, never its tool calls.

## Still open

- How each CLI treats a hook that runs past the CLI's own hook timeout. The
  check's exit by 311 s sits under the 330 s the launch sets, but a CLI that
  takes no timeout setting needs its default measured in `M6-06` and `M6-07`.
- The route by which Codex reaches the check (`M6-07`).
- Whether the guard rules also flag a command that writes to `/proc/*/fd/*`
  or attaches to a process, as a partial defence for case (d) (`M11-07`).
