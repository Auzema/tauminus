# ADR 0053: One process holds each session

- Status: proposed. It becomes accepted when the pull request that adds it is merged.
- Date: 2026-12-23

## Context

[ADR 0052](0052-remove-tmux-and-herdr.md) removed the external programs that
kept a session alive. Since then a terminal ends when the app quits, crashes or
updates, and an SSH terminal also ends when its connection does. An agent that
works for an hour is lost to a closed laptop lid.

What replaces them has to keep the program running, show the same screen after
the app comes back, lose no output and no key, and survive its own updates. It
must not become a second program that users install, configure or have to know.

## Decision

The guard helper ([ADR 0045](0045-guard-helper.md)) gets a mode that owns one
terminal session: a **holder**. Each session has a holder of its own, and the
holder ends with the session. There is no central daemon.

One process per session is the deciding point. A fault, a full memory or a
stuck lock costs one session. Each holder can be updated on its own, and
nothing is left over when the last session ends.

### What a holder does

- It owns the terminal and is the parent of the program. It keeps the last
  512 KiB of output, a model of the screen, and up to 10,000 lines or 1 MiB of
  scrollback.
- It answers what the program asks its terminal (cursor position, colours,
  modes), from what the app said about its terminals. A program that asks while
  no app is there gets an answer.
- It starts the program only when an app attaches for the first time, and
  records that it did before it does. The program waits for that record: if the
  holder is killed first, it never runs. A program that may have started is never
  started twice. This matters for agents, which would otherwise repeat work.
- It reads no further ahead than the app that controls the session, for at most
  2 seconds without progress. Other viewers never slow the program.
- It keeps the end of the program, with the last screen, until the app has seen
  it, for at most 7 days.

A folder has no holder quota. `hold-list` includes every ID with a lock or
socket, even when there are more than 512. Other records fill the remaining
space up to 512. The helper reports `more` only when it omitted records.
The remote reader allows 64 KiB per line and 15 seconds for the whole list.
Without the final marker it rejects the list so a live session cannot look lost.

### Where it is found

`~/.tauminus/hold`, with a folder for each machine below it on Linux, where home
folders are shared. A session has three files: a lock the holder keeps for its
whole life, a socket, and a record. The record says when the program started and
how it ended. It names both processes by number and start time, so that a number
the system has given to another process is never taken for one of them, and never
killed. It holds no secret and nothing the terminal showed. Terminal
content is never written to a disk.

The folder and its files are for their owner only, and a holder accepts only
connections of the same user.

### Who may connect

Each session has a secret, derived from a key of the user that stays in the
keychain of the device. Both sides prove that they know it over fresh random
numbers and the process number of the holder, so a process between them learns
nothing it could use. There are two roles. Whoever only watches gets a key from
which the other one cannot be derived.

On this computer each side asks the system which process is at the other end and
compares it with the number in the proof. Over SSH the app cannot see that and
takes the number it is told. A program of the same user on the host that put its
own socket in place of the holder's could then pass everything on, and read it.

This protects a session from other accounts and, on this computer, from a program
that listens in its place. It does not protect it from another program of the same user: that one
can read the user's memory and files in any case.

### Coming back

The app says how much output it has shown.

1. If that is still in the holder's memory, the holder sends the rest. The
   screen and scrollback in the app stay as they are.
2. If the lines in between are still in the scrollback, it sends those and
   paints the screen.
3. Otherwise it sends the scrollback and paints the screen.

The app's own model of a session has no scrollback. It hands these lines to the
view, and a view that comes later, such as a page that loaded again, has the
holder send them once more. The user sets how much a new session keeps: 1 MiB
and 10,000 lines by default, up to eight times that. Where older lines are gone,
a line in the terminal says how many.

A page that loads again asks for this on the connection that is open. The
output goes on meanwhile, and the app drops what it has already seen. The holder
answers once its model has read everything the app was sent, or the lines between
the two would be in neither the scrollback nor the screen. The app takes no more
scrollback and no larger screen than a holder can keep, and breaks a connection
that sends more.

The design would have sent the screen before the scrollback. It is not done: with
the default amount the whole comes in a few milliseconds.

What is typed in a tab of this computer before its session is shown waits, and
goes to that session once it is, or to the new shell if there is no session any
more. It is dropped if the app cannot tell. A tab of a host takes no keys until
then.

Keys are numbered by each device. The app sends again what the holder did not
confirm, and the holder drops what it already has. A password that the app typed
is the exception. After 5 seconds without a confirmation it is not sent again,
because what asked for it may be gone and a shell may read it instead. The same
holds for one that was typed while the connection was broken, once the break
lasted that long. The app offers to fill no password once it knows that the host
is out of reach, which takes half a second after a break is noticed.

### When something is wrong

The app says that a session is over only when it knows. These are different:

- **The holder does not answer.** The session stays, its input is locked, and the
  app tries again. If this happens while a session starts, the app ends the
  silent holder before it opens an ordinary terminal instead. On a host, which
  may not answer just then either, it opens the terminal at once and ends the
  silent holder as soon as it can. An agent is not started again at all, and the
  user is asked to try again.
- **The app cannot tell which sessions there are.** It looks three times, or once
  if the list takes longer than a few seconds, and never waits longer than 20
  seconds for it. The tabs then ask once more, all of them together. If that fails
  too, a tab says that its session may still run, and
  offers to look again. A tab of this computer also offers a new shell. None
  opens by itself, and an agent's conversation is not offered to resume. A later
  look takes up only what this run does not have. Closing such a tab does not end
  its program, which comes back in a tab of its own once the list can be read.
  Sessions that no tab names are shown as soon as one of these tabs gets an
  answer. Where no tab asks, the app says that they could not be listed. A
  Telnet, Mosh or serial tab never ran without the app, so it opens anew.
- **The record of one session on a host cannot be read.** The app goes on without
  it, and its tab opens a new shell. The session goes on on the host, where
  `tauminus-guard hold-list` finds it.
- **The holder is gone and its program is not.** The tab says so, with the number
  of the process. If the tab was being closed, the program is ended.
- **The app starts while a local holder is silent.** Its tab shows the session as
  ended in this run of the app. The next start finds it again.
- **The same host name leads to another machine, or the home folder is not
  mounted.** The app compares the folder and the socket with its record. The
  session counts as out of reach.
- **The keychain cannot be read.** The tab says that the session may still run.
- **A saved host is deleted.** The question before that also counts the kept
  terminals that have no tab. The app connects to the host, deletes it, and only
  then ends its sessions, so a host that could not be deleted keeps them. That
  takes at most 10 seconds, three at a time. What cannot be reached by then goes
  on on the host, where `tauminus-guard hold-list` and `hold-stop` find it. A host
  that sync removes, since it was deleted on another device, keeps its sessions
  running.

### At launch and when a tab closes

- With **New local terminal** chosen, a launch opens one new terminal. The
  sessions that the last workspace was saved with stay with it: the app says how
  many run, and **Restore session** shows them. A session that no saved tab names
  gets a tab at once. A page that loads again in the same run of the app is not a
  launch and shows its tabs.
- Closing a tab ends its shell or agent. The holder sends the program and its
  group in front `SIGHUP`, and `SIGKILL` if the program stays. A job in it that
  ignores `SIGHUP`, as one started with `nohup` does, goes on after the shell is
  gone. Any terminal does the same.
- A tab that closes while it still looks for its session ends it too. If the
  session cannot be reached by then, the app says that its process may still run,
  and it gets a tab again once the window reloads.
- "Quit and end terminals" ends the terminals that the question names, and waits
  for that 10 seconds at most before the app is gone. One that a tab could not
  show, or that waits behind **Restore session**, was not named and goes on. What
  cannot be reached in time is written down, and ended once its host is connected
  again.

### On a Linux desktop

A desktop may start the app in a unit of the user's service manager. Stopping
that unit, or running out of memory in it, ends every process there. So the
holder starts in a scope of its own then (`systemd-run --user --scope`). It starts
beside the app if there is no such unit, no `systemd-run`, or no holder in a scope
within 3 s. An app that belongs to the sign-in itself keeps its holders there, since a
scope of the service manager would end when the user signs out.

### On SSH hosts

The holder runs on the host, so a session goes on without a network and with the
device asleep. The app reaches its socket through a forwarded stream
(`direct-streamlocal`). Where a host forbids that, `hold-connect` carries the
same bytes over a command. Each of those takes one of the sessions that
`MaxSessions` allows a connection (10 by default in OpenSSH), as an ordinary
terminal does. A forwarded stream takes none.

A host that ends a user's processes at sign-out (`KillUserProcesses` in logind)
is recognised. With lingering on, the holder starts in a scope of the user's
service manager. With lingering off, the terminal is an ordinary one, and the
host's page says why.

An app that was updated may have a newer helper than the host. Each session's
record on the device names the release that started it, and the app reaches the
session with that one until the new one is installed. An install never removes
an older release.

Sessions on one connection share its bandwidth. The holder keeps less on its way
the slower the link is: the measured speed times the shortest round trip plus
30 ms, between 16 KiB and 256 KiB. The design said 50 ms of data, which is less
than one round trip on a distant host and would have kept its link half empty.
On a link of 1 MB/s with one session flooding, the echo of a key in another one
went from a median of 442 ms to 26 ms, for 6 % less throughput.
Of 500 keys, 99 % came back within 40 ms at 1 MB/s and within 30 ms at 10 MB/s.

The tests of this pass on OpenSSH 7.4, 8.0 and 10, and on Dropbear 2025.89. The
rule for signing out was tried on Debian 13 with every combination of
`KillUserProcesses` and lingering.

### Updates

An update of the app does not touch the holders. "Updates & dependencies" shows
which releases keep the terminals of this computer or of a host. A running holder
becomes another release when the user asks for it, one after another:

1. The app names a version and a SHA-256, never a path. The holder looks in the
   folder it was installed in, opens the file once without following a link,
   checks its owner, its mode and its hash, and refuses an older version.
2. It writes its state to memory: the screen as the sequences that paint it, the
   numbers around it, the output it keeps, the scrollback, and the keys the
   program has not read.
3. The new release starts beside it, reads that state and keeps it in memory.
   Nothing has changed until it says that it can go on.
4. The process replaces itself with exactly the file it checked. Its number
   stays, so it is still the parent of the program. It gets the state back from
   the one that checked it.
5. The program is not read until the app is back, for at most 2 seconds.

The state holds what the terminal shows and the keys of the session. Another
program of the same user with the right to debug could read it in either process
for that moment. On Linux both forbid that to programs without special rights.
The new release does so before it asks for the state. Where the system lets
programs of one user debug each other, a very short gap stays after each start
of the new release, before it can forbid it.

If anything fails before step 4, the old release goes on and the app is told why.
If the state does not come back in step 4, the new release still has the
terminal, the program, the lock and the socket. Only the screen is lost, and it
says so.

The design wrote the state to a memory file. macOS accepts no `write` to one,
and mapping it needs `unsafe`, which this crate denies. The process that has to
check the state keeps it instead.

The state is made of named parts. Parts and fields are only added. A list in it
names what a reader must know, and one that does not refuses the update.

### What it costs

Measured on this project's macOS development machine with the release build. "Footprint" is what
macOS counts for the process.

| What | Value |
|---|---|
| Holder without output | 1.52 MiB |
| Holder of a shell on a Linux host (aarch64), 2,000 lines of output | 1.3 MiB of its own share (PSS) |
| Holder of an agent with 1 MiB of scrollback | 4.2 MiB |
| Holder with 8 MiB of scrollback | 14 MiB, 22 MiB after an update |
| 64 sessions | 255 MiB |
| The holder confirms a key, median | 0.19 ms idle, 0.05 ms while output floods |
| Coming back, 1 MiB and 8 MiB, without the app and its page | 2.4 to 3.5 ms, 19 ms |
| Start of a session | 6.4 to 7.1 ms |
| Update of a holder, 1 MiB and 8 MiB | 37 ms, 75 ms |

## Consequences

- A local terminal, a terminal on a saved host and an agent in either go on when
  the app quits, crashes or updates. Quitting asks what to do with them.
- These still end with the app: terminals on Windows and on Windows hosts
  ([#1143](https://github.com/KKloudTarus/tauminus/issues/1143)), on a
  host with agent forwarding or another charset, on a host without the helper,
  and the first one on a host that was never connected before.
- On a Linux desktop, signing out ends the sessions of that computer when
  lingering is off and logind is set to end a user's processes, or when they run
  under the user's service manager, which stops then. Restarting any computer
  ends them, and the tab says so.
  What signing out of macOS does to them was not checked.
- A kept shell on a host shows no message of the day and no "Last login" line,
  since it does not start through the SSH server.
- A session closed while its host is out of reach ends when the host is connected
  again.
- A local shell keeps `SSH_AUTH_SOCK` of the app that started it. On a host,
  `SSH_CONNECTION` and what belongs to it are removed, since they would name a
  connection that is gone.
- A version from before this decision cannot read a tab with a kept session. It
  leaves the tabs as they are stored and shows an error in their place, and the
  sessions go on unseen. The newer version finds both again. Until then
  `tauminus-guard hold-list` and `hold-stop` reach the sessions.
- A host's "Disabled" mark is kept in memory only. After a restart of the app a
  kept session connects to its host again.
- An unsigned build asks for the keychain once after each update. A locked
  keyring on Linux asks too.
- The holder does not implement the kitty keyboard protocol or `modifyOtherKeys`.
  Neither does the terminal of the app.
- `ESC 8` puts the cursor in the row that `ESC 7` saved, counted from the top of
  the scrollback, and the limit of that decides how far. The models count 10,000
  rows. With another limit for the view, or after a reload that brought back less,
  a program that saves the cursor, scrolls and restores it can be told another row
  than the one shown.
- A row that ended in front of a wide character gets a space there when it is
  painted again. It shows only if the window's width changes later.
- After a reload of the page, new output waits until the scrollback has arrived.
  On a link of 1 MB/s that is about 1 s with 1 MiB and 8.5 s with 8 MiB
  (calculated).
- **Clear scrollback** clears what the page shows. The holder keeps those lines,
  and they come back when the app starts again. A program that clears it, as
  `clear` does in most terminals, clears both.
- The app keeps up to 64 rows above each screen, for a window that grows. That is
  at most 1 MiB per session, and about 0.1 MiB at 80 columns.
- When several sessions start to flood one slow link at the same moment, a key
  can wait about 110 ms (four sessions, 1 MB/s) until their windows have shrunk.

## Alternatives rejected

- **One daemon for all sessions.** One fault ends every session, and an update
  has to move all of them at once.
- **An external multiplexer.** That is what ADR 0052 removed.
- **Keeping sessions inside the app.** They survive a reload of the page and
  nothing else.
- **Handing the connections over in an update.** The app connects again without
  losing anything, so the state that two releases must agree on stays smaller.
