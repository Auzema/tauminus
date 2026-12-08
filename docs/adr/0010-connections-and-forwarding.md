# ADR 0010: Shared SSH connections, port forwarding, and SFTP

- Status: accepted, amended 2026-12-01 (the transfer queue and the tunnel model;
  file access for the editor and the tree)
- Date: 2026-10-23

## Context

v0.3 adds SFTP and port forwarding. Both open channels on an SSH
connection, and so does a shell. Until now a shell owned its connection:
the bridge held every hop and disconnected them when the shell ended.
Opening SFTP for a host with a second login would ask for a password and a
one-time code again, and a forward would die with the tab that started it.

The workload is small. A user keeps a few connections open, tens at most.
A forward carries up to a few hundred TCP connections at a time (a browser
behind a SOCKS proxy opens about 50). SFTP must move 1 GB at the speed of
the link, which over 50 ms of round trip needs many reads in flight.

An architecture and a security review of the first draft shaped the
decisions below.

## Decisions

### A connection is shared through leases

`tauminus-ssh` keeps the hops of one login in a `Connection`. A shell, an
SFTP session, and each running forward hold an `Arc` to it. When the last
one drops, `Drop` spawns the innermost-first disconnect on the runtime the
connection was opened on, so there is one teardown path. A `watch` fires
when the session ends for any reason: the handler of every hop flips it
when russh drops it. Forwards and SFTP select on it and report the loss.

A shell still opens its own connection, as before, and never shares it:
two tabs to one host are two logins, and SFTP and forwards for a saved
host share a connection of their own, reused while it lives. The next
section says why a shell cannot be part of it.

The app layer keeps the registry in a `Connections` use case: saved host
id to a weak reference and the target it was opened for. A connection is
reused only while it is open and the host resolves to the same target and
identity. Resolving needs the vault open when the host uses an identity,
so a locked vault stops reuse as it stops a new login. SFTP and forwards
never ask for agent forwarding, so the agent stays reachable only through
the shell that asked for it. Ad hoc targets from the connect dialog are
never reused. Two acquires for one host at once share one login: the
second waits on a per-host lock and then finds the first one's
connection. A lookup is a hash map probe, O(1).

The port is a coarse trait, `SshConnection`: open a shell, start a
forward, open SFTP, and wait for the end. Byte streams and listeners stay
in the adapter. App code depends on tokio `sync` only.

### One channel never stalls the others

russh gives a channel's window back to the server when data arrives, not
when it is consumed, and its session loop waits while a channel's queue is
full. One reader that falls behind therefore paces every channel on the
connection, SFTP and keepalives included. Measured on this branch: a shell
printing `cat /dev/zero` at the speed its view renders slowed a forward on
the same connection about 70 times.

Two ways out were weighed by a panel. Patching russh so the window
follows consumption, as OpenSSH does, fixes the cause, but upstream closed
exactly that change (russh PR 730, "incorrect library use"), so it would
be a fork carried forever over a crate with 19 security advisories in six
months, and cargo-deny cannot check a vendored crate against them. The
choice is to keep every reader on a shared connection one that never
waits:

- Shells keep their own connections, where a slow view slows only itself.
- SFTP's client reads replies as they come and limits data by requests
  in flight, so it never stalls its connection.
- Every forwarded channel is read at once into a buffer of its own, at
  most 4 MiB, drawn from a budget of 64 MiB per connection. A peer that
  falls 4 MiB behind, or takes nothing for 30 s, is reset with a TCP RST,
  so it cannot take what it got for the whole stream. When the budget
  runs out, the channel holding the most of it goes, not the one that
  asked last, and each queued packet counts at least 128 bytes. One task
  per channel reads the server and writes the peer, whichever is ready,
  with vectored writes; the dialog counts the connections reset this way.

The costs: SFTP or a forward opened while only a shell is connected logs
in once more, which on a host with one-time codes means a second prompt;
and a local client that pauses a large download behind the SOCKS proxy
loses that connection, where OpenSSH would hold it. If russh ever grants
the window on consumption, both go away and shells can share again.

A remote rule connects to its destination before it accepts the channel,
so the server sends nothing while that connect is slow, and a stop ends a
SOCKS handshake or channel open still under way.

Handler callbacks never wait on I/O. Every channel kind the server may
open is rejected except agent channels for the shell that asked and
`forwarded-tcpip` for a running rule; russh's defaults accept them all.

### Forwarding

- Local (`-L`): a `TcpListener` on the bind address; each accepted socket
  opens a `direct-tcpip` channel (15 s to confirm) and the bytes are
  copied both ways. Loopback binds 127.0.0.1 and ::1, each IPv6 socket
  with `IPV6_V6ONLY`; the second is skipped only on a machine without
  IPv6. Anything else, such as another user already holding `[::1]` on
  that port where clients look first, fails the rule.
- Remote (`-R`): `tcpip-forward` on the server, then `cancel-tcpip-forward`
  on stop. The last hop's handler matches each `forwarded-tcpip` channel
  by the address and port the server reports (the port from its reply
  when the rule asked for 0) and hands it to the rule's task with
  `try_send`: no rule is `AdministrativelyProhibited`, a full queue is
  `ResourceShortage`. The task connects to the rule's destination, never
  to an address the channel names.
- Dynamic (`-D`): a SOCKS5 server on the bind address, `CONNECT` only,
  no authentication, IPv4, IPv6, and domain names; SOCKS4 and 4a too,
  since some tools still speak only those. Every field is read by its
  length or up to 255 bytes, names must be valid host names, and the whole
  handshake has 10 s. At most 64 handshakes run at once, and a connection
  slot is taken only after one succeeds, so clients that connect and say
  nothing cannot use up the slots.

Bind addresses are loopback (127.0.0.1 and ::1 here, `localhost` on the
server), every interface, or an IP literal; host names are not accepted,
so no resolver decides what is exposed. Anything but loopback opens the
tunnel to the network and the UI marks it. Each rule allows 256
connections at once, counted from accept; one more is accepted and closed
at once, so the client sees an error instead of hanging.

Saving a host stops any of its running rules that the edit removed or
changed, so nothing keeps listening the way the list no longer says.
Rules are saved with the host in `hosts.json`. A file with rules is
format version 2; one without stays version 1, so an older build keeps
reading it. A rule can start when the host connects. The palette lists
every rule with start and stop.

### SFTP

`russh-sftp` 3.0.1 (Apache-2.0) speaks the protocol over a channel
stream. Its `SftpSession::read_dir` gathers a whole directory with no
bound, re-collecting at every batch, and its session does not expose the
raw one, so everything goes through `RawSftpSession`: listings stop at
100 000 entries with 64 READDIR requests ahead. Transfers keep two round
trips of their rate over the last second in flight, as BBR sizes its
window: 128 KiB for the first second, shared by the transfers starting
on the session, then 32 KiB to 8 MiB, at most 256
requests, each up to the server's `limits@openssh.com` size (4 KiB to
256 KiB) and a quarter of the window when it is small. More than that
only waits in queues, where a listing on the same connection waits
behind it and a request's 30 s timer runs. Replies are taken in offset
order. Paced by its lowest round trip, a transfer gives way to a
bulk forward that fills the same connection's queue: at 2 MB/s it keeps
about 4% of the link. Browsing and keystrokes stay fast, which matters
more; a share floor that follows the smoothed round trip is the next
step if that proves too little. A read reply longer than asked is an error; a short one
is asked again for the rest; only `SSH_FX_EOF` ends a file. A listing also
stops at 32 MiB of names, skips names over 4 KiB, and gives up after 16
empty replies in a row. A rename the user asks for never replaces a file;
an upload's final rename uses `posix-rename@openssh.com` when it may
replace.

Names from the server are bytes it chose. Each one becomes a local path
component only after a check that refuses empty, `.`, `..`, separators,
NUL, control and bidirectional characters, and on Windows `:`, `*?"<>|`,
trailing dots and spaces, and device names (`CONIN$`, `CONOUT$`, and
COM and LPT with a superscript digit too). Names ending in
`.tauminus-part` or `.tauminus-part.info` are refused, so a server cannot
plant a partial copy or its record.

A download writes to `<name>.tauminus-part`, created new and private
(never through an existing file or link, and refused with a second hard
link), beside a record of the host, remote path, size, and modification
time. It stats the file again when done and reports a change instead of
keeping a mix. When the destination name is free, a download first tries
to publish the staged file with a native no-replace move or hard link.
A file that appears during an interactive transfer needs a fresh choice.
A resume continues only when the record matches the remote file now (the server
gives a time) and the last 64 KiB before the resume point agree on both
sides; otherwise it starts over.

An upload writes to `<name>.tauminus-part-<random>` on the server,
created with `EXCL`, so a link another user planted at a guessed name is
refused. Its local record, under a hashed name, keeps that name and the
prefix acknowledged in order, since writes may land out of order; a
resume continues from there only when `lstat` finds a regular file and
`fstat` on the opened handle agrees with it. The finished file's mode is
set on the handle: the target's when it replaces one, the local file's
for a new one, always without setuid, setgid, or sticky bits, so an
upload never widens who can read a file. A resume also requires the part
to be owned by whoever owned it when it was created. A link at the target is
replaced by the file, never written through. The rules that
decide resume live in the domain, where they are tested without a
server. Transfers run one at a time per session, four at once in all. A
transfer cut off by a dropped connection logs in again after 2, 5, and
10 s and resumes from its partial copy; a login that fails waits for the
next try. One new login runs per session at a time, and one refused or
cancelled stops the retries of the whole session, so a dead password
never counts against the account once per transfer. Two downloads to one local file never run together.

On the two-pane SFTP page, Replace authorizes one version of a regular
file. The transfer moves the original aside and checks its digest before
publishing. On Windows it copies the original DACL to the staged replacement.
If a local restore cannot put the original back, the error reports its path
under `.tauminus-replace-*/original/<basename>` beside the destination.
For a remote replacement, the transfer records the target and backup paths
in its swap journal. A retry uses that record to recover an interrupted
replacement. Remote Replace needs a native no-replace move through the
Python helper so the transfer can restore the original safely.

For a free name, the transfer can use a hard link or a native no-replace
move. If the destination supports neither operation, the transfer creates
the destination exclusively and copies from the private staged file.
The new file is visible during this second copy. On SFTP, each chunk must
travel back to the client and out to the destination again. A file that
someone else creates before the exclusive open stays intact. If a server
declines to set the requested permissions or timestamp, the transfer
checks the resulting permissions and logs any metadata difference.

Editing a remote file in an external editor was part of this ADR. It is
superseded by [ADR 0041](0041-editor.md): the flow was removed in M1 and the
in-app editor replaces it in M7.

Files dropped on the window from the OS reach the view through a channel
it registers, so the window needs no permission to listen to app events.

## Consequences

- A forward and an SFTP pane survive closing any tab, and share one login
  per host between them.
- One connection carries several kinds of channel, so a broken one stops
  all of them at once. Each reports it, and the UI offers to reconnect.
- A loopback forward is open to every local user and process, as with
  OpenSSH. SOCKS authentication and Unix-socket listeners would close
  that and are left for later.
- Forwards keep running after the vault locks, as shells do.

## Amendment 2026-12-01: the transfer queue and the tunnel model (M8)

The decisions above stand, with three replaced. "Transfers run one at a time per
session, four at once in all" is replaced by the next section. The sentences
"a login that fails waits for the next try" and "One new login runs per session
at a time, and one refused or cancelled stops the retries of the whole session,
so a dead password never counts against the account once per transfer" are
replaced by "Login failures across transfers" below. "Saving a host
stops any of its running rules that the edit removed or changed" holds for a
host edit and for a removed rule, and no longer holds for an edit of a rule's
fields (see Apply and Restart). The queue follows
[spec 13.2](../spec.md#132-the-transfer-queue) and tunnels follow
[spec 14.1](../spec.md#141-tunnels). The preview that reads tunnel state is in
[ADR 0046](0046-preview-view.md).

### Transfers: states, concurrency and pause

**The setting.** `files.concurrent` is an integer from 1 to 8, default 3. It is a
device setting ([ADR 0042](0042-device-state.md)), since a transfer runs on the
device that started it. The queue reads it at each scheduling step. A value
outside 1 to 8 is clamped when read. A value that is not an integer reads as
3 and the Settings page reports it. Raising it promotes queued items at once.
Lowering it interrupts nothing: running transfers finish and no item starts
until fewer than the new limit run. It replaces `MAX_RUNNING = 4` in
`crates/tauminus-app/src/files.rs`.

**One transfer per session.** The text above says one at a time per session. The
code has `PER_SESSION = 4`, so the two disagree today. This amendment keeps the
text: each running transfer holds an SFTP session of its own on the host's shared
connection, and `PER_SESSION` becomes 1. The browse session of a pane stays
separate, as does the one of project files. A worker slot keeps its SFTP session
and serves the next item for the same host on it, so a folder of 1 000 small
files pays the session open (about 2 round trips) once per slot, not once per
file. An idle session closes after 30 s.

**States** ([spec 2.5](../spec.md#25-other-sets)):

| State | Meaning | Leaves by |
|---|---|---|
| Queued | Waiting for a slot, or for a session on a host that is at its limit. It has a place in the order (its sequence number). | a slot frees: Transferring. Cancel: Cancelled. Pause: Paused. A refused host login (see Login failures across transfers): Failed. |
| Transferring | Holds a slot and a session. Bytes move, or it waits for the connection (see below). | all bytes written and the size check passes: Completed. Error: Failed. Pause: Paused. Cancel: Cancelled. |
| Paused | The user stopped it. It holds no slot and no session. The part file and its record stay. | Resume: Queued at its old place. Cancel: Cancelled. |
| Completed | The finished file is in place and checked. | cleared from history |
| Failed | Stopped with a cause. The part file stays when a resume can use it. | Retry: Queued. Cancel or clear: Cancelled or removed. |
| Cancelled | Stopped by the user. Part files and records are removed. | cleared from history |

- Pause closes the file handle and ends the requests in flight. The part file,
  `.tauminus-part` or `.tauminus-part-<random>`, and its record stay. The row says
  "Paused, resumes from 412 MiB" when the record is valid. It says "Paused, will
  transfer again" when there is no record or the server gave no modification time
  (spec 13.2-R2). The rules that decide this are the resume rules above, in the
  domain.
- Resume goes through Queued and keeps the item's place, so a paused item is not
  sent to the end. Putting it back is O(q) in the queue length q, at most 1 000.
  The tail check of the resume rules runs when it becomes Transferring. A mismatch
  starts the file over and the row says why.
- A transfer cut off by a dropped connection stays Transferring and shows "Waiting
  for the connection, retry in 5 s". It holds its slot while it waits and logs in
  again after 2, 5 and 10 s as above. After the third failure of the connection itself it is Failed with
  the cause. A refused login is a different rule and fires on the first refusal
  (see Login failures across transfers). It is never Completed without the size check. Pause and Cancel work during
  the wait.
- A host-to-host copy is one item. It holds one slot, and one session channel on
  each of the two connections.
- Queued and Paused items live in memory. A quit or a crash drops them. Part files
  and records stay on disk, so adding the same file again resumes. The quit dialog
  lists running and queued transfers (spec 10).
- At most 1 000 items wait or run (`MAX_QUEUED`). Finished items are kept to 200
  (`KEEP_FINISHED`). Both stay.

**Login failures across transfers.** Each running transfer has its own session,
so the old guard "one refused login stops the whole session" no longer covers
them. `Connections` keeps a login verdict per saved host id instead:

- A drop of a live connection is retried by each affected transfer after 2, 5 and
  10 s as above. The retries of one host share one login through the per-host lock
  of `Connections`: 8 transfers cost one login attempt per round, not 8.
- The first login for a host that ends refused (a wrong password or code, a key
  the server turns down) or cancelled (the user closes the prompt) sets the
  verdict `Refused` with that error. It is set on the first refusal, not the
  third, so a dead credential is tried once.
- While the verdict stands, no session of that host tries the credential. Every
  Transferring item of the host that waits for a retry, and every Queued item of
  it, ends as Failed with the same error. Items of other hosts are not touched.
  A Failed item keeps its part file, so Retry resumes. A Paused item is not
  touched: it keeps its place and holds no session. Resume is a user action that
  clears the verdict, so it logs in again and asks as the vault or the host
  requires.
- The verdict clears on a user action: Retry or Resume on an item of the host,
  Reconnect, an edit of the host or its identity, or unlocking the vault. The next
  login then asks for a password or code as the vault or the host requires.
- The stored-password mark of [ADR 0017](0017-reconnect.md) applies as that ADR
  states it. A stored password a server turns down is not sent again, by any
  pane, transfer or host, for that user name until the app quits. The user is
  asked instead, and a typed password the server takes clears the mark.

**Sessions per connection.** A server limits session channels per connection, and
10 is the common value (plan decision D47). A connection already carries the
project-files session, the SFTP page's browse session, a journal tail and one
`HostExec` call at a time. That leaves about 6 for transfers. A setting of 7 or 8
can meet a host that refuses. A refused channel open (`ResourceShortage` or
`AdministrativelyProhibited`) does not fail the item. The item stays Queued with
the cause "this host allows N sessions". N is the number of transfers running on
that host at that moment, at least 1, and it holds for the life of that
connection. A new connection tries the full setting again. The item retries when
a channel on that host closes, and every 30 s. One open per host is in flight.

**Memory.** Each transfer keeps up to its window in flight, 8 MiB at most (see
SFTP above). That is 24 MiB at the default of 3 and 64 MiB at 8, for all
transfers together.

**Scheduling.** The queue is a FIFO ordered by sequence number. Promotion takes
the first item whose host has room: O(1) when no host is at its limit, O(q) with
q at most 1 000 when one is.

### Tunnels: three facts

Three facts are kept and shown apart
([spec 14.1-R9](../spec.md#141-tunnels)). None derives from another.

| Fact | Where it lives | Values |
|---|---|---|
| The saved rule | `hosts.json` | kind, label, bind, listen port, destination, project, auto start |
| Rule state (the tunnel) | `RuleState` in `forwards.rs`, memory only | Stopped, Starting, Active, Failed with a cause. Failed has the refinement PortInUse. |
| Service state | memory only, next to the rule state | Not checked, Answers at HH:MM, Not responding with a cause at HH:MM, Not applicable |

"Destination not responding" of spec 2.5 is shown when the rule is Active and the
service is Not responding. It is not a rule state, so it can never read as Error,
and an Error never reads as Active. A rule that is Stopped shows Saved. A Dynamic
rule has no fixed destination and its service state is Not applicable.

The `project` field is new on a rule. The revision numbers of `hosts.json` are
already in use: version 3 is startup snippets, and the writer is at 13
(`crates/tauminus-store/src/format.rs`). ADR 0044 (pull request 254) moves the
file to 14. The field lands on the next revision after the highest one in `main`
when `M8-07` merges: 14 if ADR 0044 (pull request 254) has not landed, 15 if it has. The
pull request names the number, and the second of two changes to land takes the
next one. The plan is:

- The format reader accepts every version up to its own. A file of an older
  version loads with no project on any rule.
- Every save writes the build's version, as it does today. A rule with a project
  is therefore in a file that an older build refuses by version, in place and
  without rewriting it. The strict reader rejects unknown fields, so an older
  build never loads the file and drops the field.
- On the sync wire, the writer writes the lowest version that holds its content
  (section "Wire version" of [ADR 0030](0030-sync.md)). While no rule has a
  project, the hosts wire stays at its current value (`HOSTS_WIRE_VERSION`, 12
  today), and older devices keep syncing. The first rule with a project raises
  that object to the new revision. A device that cannot read it stops syncing
  hosts and says why, which is what ADR 0030 does today for a newer hosts
  version. A user who never sets a project sees no change.
- Removing every project from the rules lowers the wire value again at the next
  sync. The local file keeps its version.
- A project id on a rule that names no project in `projects.json` shows as
  "project missing". It is never deleted by the loader.
- The rule record, not the host record, carries the field. Rule state and service
  state are never written to the file or synced.

The tests of `M8-07` cover a file of the previous version, a file one version
newer than the build, the wire value with and without a project, and the
revision number against `main` at merge.

### When the service probe runs

A probe is one attempt with a 5 s limit, and it sends no byte. For a Local rule it
opens a `direct-tcpip` channel to the destination on the rule's connection and
closes it at once. For a Remote rule it connects to the destination from this
machine and closes. A Dynamic rule has no probe. At most one probe per rule is in
flight.

It runs in exactly three cases:

1. Once, when a rule becomes Active: Start, start on connect, a restart after
   Apply, and the return after a reconnect.
2. When the user presses Check. At most one per 2 s per rule.
3. When a preview connection fails to reach the destination
   ([ADR 0046](0046-preview-view.md)). At most one per 2 s per rule.

It never runs on a timer, when a page or dialog opens, for a Stopped or Starting
rule, from preflight, or on a host the link has lost. A probe needs a running
tunnel and logs in to nothing. When the rule leaves Active, the service state
resets to Not checked, since a stopped tunnel proves nothing about the service.

A probe is a TCP connect that carries no data. Some servers count that as an
aborted connection and block a client address after enough of them. That is the
reason for the three cases, and for the 2 s floor.

### A busy port names its owner

A bind that fails with `AddrInUse` after the bind retries of `tunnel.rs` (`BIND_RETRIES = 20` tries,
`BIND_RETRY_EVERY` = 50 ms apart)
returns `PortInUse` with the address that was busy, the owner and a suggestion.
`PermissionDenied` on bind, the server's refusal of `tcpip-forward` (`Denied`) and
a closed connection are separate errors with their own text.

- **Owner.** First the app's own table: another rule of this app holds the port,
  and the error names its host and label. Otherwise one lookup per conflict, for a
  listener on this machine only:
  - Linux: the socket's inode from `/proc/net/tcp` and `/proc/net/tcp6`, matched
    against `/proc/<pid>/fd` of the processes this user may read, and the name from
    `/proc/<pid>/comm`.
  - macOS: `lsof -nP -iTCP:<port> -sTCP:LISTEN -Fpc`, run by argument vector with
    no shell and the port formatted from a `u16`.
  - Windows: `GetExtendedTcpTable` with the listener owner-pid class, and the
    image name by `QueryFullProcessImageNameW`.

  The lookup has a 2 s limit and an output cap of 64 KiB. A name is stripped of
  control and bidirectional characters and cut to 64 characters, since a process
  chooses it. A process of another user that the lookup cannot read gives
  "unknown". Unknown is shown as unknown and never guessed. A Remote rule has no
  owner lookup, because the holder is on the server.
- **Suggestion.** The first free port among the 50 above the busy one, found by
  binding each on the rule's bind address and closing it. It stays at 1024 or
  above and 65535 or below, so near the top fewer than 50 are tried. A suggestion
  is not a reservation, and the start with it can still fail. The user may type
  any other port. Port 0 never conflicts.

### Apply and Restart

A running tunnel holds the rule it started with (`Running.forward`). Editing the
saved rule does not touch it. The row shows "Changes pending" while the saved
rule differs from the running one.

- Label, project and auto start take effect at once, since they do not change
  traffic.
- Kind, bind, listen port and destination need **Apply**. Apply restarts this one
  rule with the saved values. The confirmation states how many connections it
  closes. A rule that is Starting refuses Apply until it is Active or Failed.
- **Restart** is Apply for a rule with nothing pending, such as after a refusal
  from the server.
- Apply compares the old and the new bind (address and port). If the two
  listeners can coexist, which is another port, or another specific address
  on the same port (127.0.0.1 and 127.0.0.2), Apply starts the new listener
  first and stops the old one after it is up. A failed start leaves the old
  rule running, with the failure shown beside it. A rule with port 0 gets a new
  port each time, and the row shows it.
- If the two would collide, which is the same address and port, or a
  wildcard (`0.0.0.0`, `::`) against an address of its family on the same
  port, the old listener holds what the new one needs. Apply stops the rule,
  waits up to 2 s for the old listener to let go (`RELEASE`), and starts it.
  With an identical bind, a failed start leaves the rule Failed with the
  cause. With a different bind, such as loopback to every interface, the
  old tunnel is already closed, so Apply listens again for the old rule and
  shows the failure beside it; if that fails too, the rule is Failed.
- Deleting a running rule asks first and then stops it. A host edit that changes
  the address, port, user, jump chain or identity stops the host's running rules,
  as before.
- A rule with auto start starts again when the host link returns. A rule without it
  stays Stopped, and the row says the link was lost at that time. Nothing else
  starts a rule.

### Consequences of the amendment

- A default of 3 slots and up to 24 MiB in flight replace a fixed 4. A user on a
  fast link can raise it. A server with a low session limit holds the count down
  by itself and says so.
- A transfer slot costs one session channel on its host. Together with project
  files and the journal, transfers can exhaust a server's 10 channels. The
  learned limit keeps items Queued with a cause.
- Pause and resume rest on the part files and records that exist today. No new
  on-disk format is added. A queue is not restored after a quit.
- A tunnel edit no longer ends a running tunnel, so a client that depends on a
  port keeps working until the user applies the change. The row says what is
  pending.
- Probes are rare and bounded. A service that fails between probes shows its last
  answer until the next probe, with the time of that answer.
- The owner lookup runs only on a conflict. It adds one OS-specific module per
  platform, each tested with a fake listener.
- Each item above needs tests in the changes that implement it (`M8-02` for the
  queue, `M8-07` for tunnels).

## Amendment: file access for the editor and the tree (M7)

2026-12-01, for milestone M7. The decisions above stand. M7 adds a second user of SFTP: the file tree, the
editor and Git status of a project ([ADR 0041](0041-editor.md), amended in
the same change). This section says which connection they use and what they do when
it ends.

### The shared connection

- File access for a saved host uses the host's shared connection, the entry
  `Connections` keeps for that saved host id. It does not open a login of its
  own and never borrows a shell's connection, which a shell does not share
  (above). It takes a lease on the same `Connection` that forwards and
  transfers hold, so one login serves all of them while it lives.
- `ProjectFiles` opens one SFTP session per host for browsing and editing,
  separate from the sessions of transfers. A listing or a save is then not
  queued behind a transfer's requests on its own session. The sessions still
  share the connection's window, so a bulk transfer or forward slows them, as
  this ADR already records for listings.
- That session is closed after 5 minutes without a request, and when the host
  has no project view open. The lease then drops. A later request reopens it
  through `Connections`.
- A shared connection is reusable while it is open and the host resolves to
  the same target and identity. M7 intentionally makes an exception to the
  earlier Connections rule that a locked vault stops reuse. Project files
  may reuse an already-open shared connection through its sync-gated live
  key while the vault is locked, consistent with forwards and shells staying
  open. New vault-backed logins still require an unlocked vault. Two requests
  at once share one login. A host with a shell open and no forward or transfer
  logs in once more for file access, which on a host with one-time codes
  means a second prompt.
- Project files exist for saved hosts and for This computer. An ad hoc target
  from the connect dialog is never reused (above), so it has no project and no
  file tree.
- Requests keep the 30 s timer of this ADR. A listing keeps its limits: 100 000
  entries, 32 MiB of names, names over 4 KiB skipped.

### This computer

A project on This computer reads and writes the local file system directly
from the backend. It opens no SSH connection, no loopback login and no SFTP
session, and `Connections` has no entry for it. It passes the same contract
tests as the SFTP implementation. Local paths come from the user and the
project, never from a server, so the name checks for server-chosen names do
not apply to them. The name checks do apply to names that SFTP returns.

The app layer keeps depending on tokio `sync` only. The local implementation
and the SFTP implementation of the file port sit in adapter crates, and
`cargo xtask deps` stays the check.

### When the connection ends

- The `watch` of the connection fires, every request in flight fails with the
  closed error, and the tree and the editor show the host as not connected with
  Reconnect. The tree keeps its last listing on screen, marked as not current.
- Reads and listings are retried by the user (Retry, Reconnect). Nothing is
  retried by itself.
- A write is never replayed after a loss. Transfers resume after 2, 5 and 10 s
  because a partial copy and a record let them continue safely. A save has the
  buffer as its source and the user as its trigger. A save that was in flight
  ends as Not saved, and ADR 0041 lists what can remain on the host.
- Reconnect goes through `Connections`, so it asks for a password or a code
  only when the vault or the host requires it, and a refused or cancelled
  login stops the retries of the whole host, as for transfers.

### Replacing a file

- `rename` keeps its rule: it never replaces a file. A rename the user asks for
  in the tree still never replaces unless the user answers Replace to the
  conflict question (ADR 0041).
- The editor replaces a file only with `posix-rename@openssh.com` on a staged
  file, which the server applies atomically. The session records whether the
  server advertised it when SFTP opened (`posix_rename`).
- The removal-then-rename fallback in `rename_over` stays for uploads, where a
  partial copy and a record let a failed finish be repeated. The editor does
  not call it. When the extension is missing, the file port returns
  `CannotReplace`, the staged file is removed and the original is untouched.
- The editor's staged file is `.<name>.tauminus-save-<random>`, created with
  `EXCL` and mode 0600, in the target's folder. It follows the upload rules of
  this ADR: no write through a link planted at the name, the final mode set on
  the handle, no setuid, setgid or sticky bit. A resume record does not exist
  for it, since a failed save starts again from the buffer.

### Consequences

- A project's Files tab keeps a connection alive while it is in use, up to 5
  minutes after its last request. A server with a low `MaxSessions` sees one
  more channel per host with a project open. Ten exec channels per connection
  is the common limit (plan decision D47), and Git status takes one for the
  duration of a call.
- File access and forwards share fate, as the Consequences above say. A broken
  connection stops the tree, the editor and the tunnels together, and each
  reports it.
- The editor's save is slower on a connection a bulk transfer fills. The share
  floor mentioned under SFTP is the step to take if that proves too slow.
