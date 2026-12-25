# ADR 0017: Reconnecting, and tmux

- Status: accepted, amended 2026-11-30 (timings from spec 4.6, persistent-session reconnect from spec 10), amended 2026-12-01 (a backend link per host), amended 2026-12-01 (named-session shortcut removed by ADR 0044), amended 2026-12-14 (the prod guard is deferred to #814); amended 2026-12-22 by [ADR 0052](0052-remove-tmux-and-herdr.md) (no session outlives its connection; the reconnect to a runtime session is removed); amended 2026-12-24 by [ADR 0053](0053-session-holders.md) (on a host with the guard helper a session outlives its connection and is resumed, not replaced)
- Date: 2026-10-23

## Context

A laptop sleeps, or its Wi-Fi changes, and every SSH session in it is
dead. TCP does not say so: a link that drops packets looks idle until a
write times out, which takes minutes. A user wants the pane to notice,
connect again on its own, and find their work where it was.

## Decisions

### A lost link is told apart from an ended session

An SSH channel that closes after an exit status, an exit signal, or a
close from the server ended. One that closes for any other reason (the
transport failed, a keepalive or a probe went unanswered) was lost. The
session reports `Lost` for the second, and the webview sees `lost: true`
on the exit. Telnet reports a read error as lost. A local shell and a
serial line never reconnect: there is nothing to connect to again.

### Noticing: rare keepalives, and a probe on waking

The 15 s keepalive is replaced by the heartbeat of the second amendment, which
the host link now owns (third amendment). The probe on waking stays, now run
by the host link.

Each keepalive wakes the radio, so a quiet link is checked every 15 s and
given up after about a minute (replaced 2026-12-01 by the heartbeat). The
moment that matters is a wake or a network change, and the app hears of it:
the `online` event, or focus coming back after 15 s or more away (a quick look
away is no sleep). Replaced 2026-12-01: the host link, not each running pane,
then probes its link. The probe goes around the input queue, which a dead link
may have filled; the SSH bridge pings the last hop and reports the link lost
if nothing arrives within 5 s. Output counts as an answer, since the answer
may wait behind it: a busy pane that has not read its output for a while is
not lost for it.

### The pane reconnects, the backend does not

Replaced 2026-12-01 by the third amendment below. The numbers and the per-pane
rules in this section no longer hold; the rules on host keys, the vault, the
stored-password mark and what the terminal shows still do.

The controller connects again after 1, 2, 5, 10, 15, then every 30 s,
each give or take a quarter so panes do not knock in step, for 25 tries
(about ten minutes). A session that drops within a minute of connecting
keeps counting, so a flapping host is given up on; so is one lost more
than ten times in half an hour, however long each session lasted. A wake
tries at once without using up a try.

At most six panes of one host connect at a time, under sshd's default
`MaxStartups` of 10; the others wait in line and each takes the slot the
moment one frees. A try that cannot reach the host (DNS, refused, a
timeout, the link dropping before or during sign-in) waits for the next.
A server that closes the connection itself during sign-in, as OpenSSH
does past `MaxAuthTries`, refused: another try would spend more of the
account's tries. One that is refused (authentication, a host key, the
vault, a server goodbye) stops, and
for a minute stops the host's other panes too without asking again.
Declining a question stops only the pane it was asked in. The user can
reconnect now or stop; stopping withdraws a question the try raised.

A stored password a server turns down is not sent again, by any pane or
to any host, for that user name until the app quits; the user is asked
instead. Sign-ins that would spend the same stored password take turns,
each waiting for the one before to hear the server's verdict, so a wake
after a password change on a directory server costs the account one
failed try, not one per pane. A goodbye right after the password counts
as turning it down; a link that only went away, or a later factor (a
one-time code) failing, does not. The password typed at the prompt and
taken, if it is the stored one, clears the mark. Only a keyed hash is
kept, under a key made at start and wiped on exit.

Host key checks, the vault, and prompts run as on any connect, so a
reconnect is never less checked than the first. The terminal keeps what
it showed and marks the gap with `[connection lost]` and
`[connected again]`. What the old session left open is closed first: a
control string, a link, the alternate screen, mouse reports, application
cursor keys, paste brackets. A prod guard question about to run in the
lost session is withdrawn, and keys typed while it is gone are dropped,
since they were meant for it. A broadcast secret latched to the pane is
forgotten.

### Input while a saved host first connects

On both desktop and phone, the pane discards keys typed before the saved
host session opens. The first input a user sends must go to a session that
is ready to receive it. Resizing between layouts does not change that
rule. A peer that is still opening also misses broadcast input. A terminal
device query is separate from typing: the emulator may answer a query that
arrived from that opening session, and the reply goes to that session.

### tmux keeps the work

Superseded 2026-12-01 by [ADR 0044](0044-runtimes-and-herdr.md) (see the last
amendment). The text below describes the removed behaviour.

A plain SSH terminal is tied to its connection. When the link is lost, the
remote process is unverified until the host reports it. The existing
named-session shortcut lets a host or group name a tmux session. Each
connect through that shortcut runs
`exec "$SHELL" -lc 'exec tmux -u new-session -A -s NAME'` in place of the
shell, which makes the session the first time and joins it after. The
login shell sets the `PATH` that finds tmux (Homebrew's, for one); `-u`
is passed when the host's character set is UTF-8. The name is limited to
`[A-Za-z0-9_.-]{1,64}`: no quoting is needed, and `#` (a tmux format,
which can run a command) cannot appear. A host or nested group can turn a
parent group's session off. Startup snippets do not run on a host that
joins tmux, since the session may already run something, from another
pane or an earlier day. Nor do they after any automatic reconnect: no one
is watching what they would be typed into.

`hosts.json` becomes version 6 only when a tmux setting is saved.

## Consequences

- A plain SSH reconnect opens a new shell. It does not establish whether
  the old process exited.
- Telnet has no probe: a dead Telnet link is found by the next write, or
  by TCP after many minutes. A Telnet server that ends a logout with a
  reset instead of a close reads as lost, and the pane offers to connect
  again.
- Several panes on one tmux session, broadcast to together, type each key
  into it once per pane.
- With tcsh as the login shell, `-lc` may not load the login `PATH`, and
  tmux may not start.
- Mosh, which keeps a session over a changing network itself, is a
  separate transport.

## Amendment: persistent-session reconnect

Amended 2026-11-30 to follow [spec 10](../spec.md#10-session-and-app-lifecycle),
which supersedes the named-session behaviour above for tracked persistent
sessions.

- Reconnect uses an attach-only path after verifying the host, runtime
  instance and session ID. The shortcut that creates a session by name is
  for an explicit open. If a runtime restarts and reuses a name, keep the old
  tab and offer a new session. If verification is unavailable, keep the
  cached tab with the error and a retry action.

## Amendment: timings from the functional spec

Amended 2026-11-30 to follow [spec 4.6](../spec.md#46-connecting-and-watching-a-host).
These replace the timings above when v0.6 ships; the rest of this ADR stands.

- An application heartbeat runs besides SSH keepalive: after about 5 s of
  silence the app checks the link, and about 10 s without an answer counts it
  lost. The first data after a connect must arrive within about 60 s.
- Passing faults (network, DNS, timeout, proxy or jump host) retry from about
  0.5 s, growing to at most about 2 minutes, each give or take a quarter. The
  delay resets only after the connection stayed up for about 60 s. A wake
  still tries at once, and a manual reconnect skips the wait.
- The pane never gives up after a fixed number of tries; it keeps retrying at
  the longest delay and shows the attempt count and the next try.
- An authentication failure is Needs attention. Retries for it wait about 2,
  then 5, then 10 minutes, so a server does not lock the account; the user can
  retry at once. The rule that a stored password a server turned down is not
  sent again still holds.
- While disconnected, input is locked in a pane that shows old data, and the
  tabs and agents are shown as cached with the time last known.

## Amendment: a backend link per host

Amended 2026-12-01 after
[spec 4.6](../spec.md#46-connecting-and-watching-a-host) and
[spec 2.4](../spec.md#24-host-status). It replaces the per-pane numbers in "The pane
reconnects, the backend does not" (1, 2, 5, 10, 15, then 30 s; 25 tries; ten
losses in half an hour), and it replaces the 15 s keepalive of "Noticing". The
probe on waking moves from the panes to the host link. The timings and the
never-give-up rule of the second amendment stand. The host link owns them now:
the pane owns no timer and no retry.

- A backend use case, `HostLinks` in `tauminus-app`, owns one link per saved
  host and derives the host's Connection status from it. Panes and the webview
  own no timer and no retry. The pane controller loses its reconnect loop.
- **Heartbeat.** After 5 s of silence the link sends a keepalive request. No
  answer within 10 s marks the link lost. The first data after a connect must
  arrive within 60 s, or the connect fails.
- **Passing faults** (network, DNS, timeout, proxy, jump host) retry from
  0.5 s, doubling to 120 s, each delay with 25% jitter. The delay resets
  only after the link stayed up for 60 s. A link that drops sooner continues from
  its current step. The link never gives up. At 120 s it keeps trying and
  shows the attempt count and the time of the next try.
- **Authentication failure** waits 2, then 5, then 10 minutes between tries
  and stays at 10 minutes. A host key change, an unsupported platform and a
  missing permission stop the retries. The user can retry at once.
- **Wake and network change** probe the live link first. The link is replaced
  only when the probe fails. A manual **Reconnect** skips the wait.
- **At most 6 connects are in flight per host**, the same bound as before, now
  held by the link instead of by each pane.
- **No prompt, ever, from an automatic reconnect.** The link tries only
  credentials that need no answer from the user: an agent key, a key without a
  passphrase, a stored password the server has not turned down, an unlocked
  vault secret. If the next step needs a prompt (a passphrase, a one-time
  code, a host key question, a locked vault), the link stops, sets Connection
  to **Needs attention** with the reason "Sign-in needs you", and shows the
  prompt only after the user clicks **Reconnect** or opens the host. Nothing
  is answered for the user (spec 4.6, 25 rule 7). The rule on a stored
  password a server turned down still holds.
- **Panes reattach after state, not after the socket.** When the link reports
  **Connected**, it fetches the host's full state: inventory, session list and
  the journal offset. A pane reattaches only after that state is in, by the
  attach-only path of the first amendment. Until then input stays locked and
  the pane shows its old screen as Cached with the time.
- Reconnecting never changes the selected host, tab or pane. A lost link does
  not show that processes stopped (spec 2.4).
- A background connection never installs, updates, restarts or replaces a
  runtime ([ADR 0043](0043-host-installs.md)).

## Amendment: named-session shortcut removed

Amended 2026-12-01 by [ADR 0044](0044-runtimes-and-herdr.md). The section "tmux
keeps the work" described a host or group setting that ran
`new-session -A -s NAME` on every connect. That setting, the `-A` command and
the rule on startup snippets for a host that joins tmux are removed. A session
is attached by a verified key and created only on an explicit open. The rules on
login-shell `PATH` and on session names written by Tauminus carry over.

## Amendment: the prod guard is deferred to #814

Amended 2026-12-14. Issue #815 (PR #818) took the prod guard out of the
first release, and [#814](https://github.com/KKloudTarus/tauminus/issues/814) brings it back. No guard question
exists to withdraw in release 0.1.0; the other reconnect rules stand.
