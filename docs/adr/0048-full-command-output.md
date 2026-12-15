# ADR 0048: Full command output, kept with history

- Status: accepted
- Date: 2026-12-13

## Context

The history ([ADR 0008](0008-history.md)) keeps 64 KiB of each command's
output, redacted, as the text the view read from the screen. That is enough
to find a command, not to read what a long build or a log dump printed. Output
that scrolled out of the pane's scrollback is gone. Users want the whole of
it, linked from the command's block and from its history entry.

That output holds whatever the host printed, secrets included, so it needs
the care recordings get ([ADR 0019](0019-session-recording.md)). It must not
cost the terminal pump anything a user can feel, and the view must never
wait on the disk. It is part of the history, not another kind of log: a
command the history does not record keeps no full output, and forgetting a
command forgets its output.

## Decision

### Captured by the backend, between a command's C and D marks

The pump gets a third tap, `TapKind::Outputs`, beside the recording and agent
taps. It hears the batches the view gets, resizes, and the session's end, as
they do. The pump loop is unchanged. Every pane that may keep full output gets
its tap as its session attaches, before the pump starts (`TapMaker`), so the
tap counts commands from the session's first byte, as the view does. Watching
a pane only turns keeping on and off: its commands keep their numbers.

The tap reads OSC 133 marks with `MarkScanner` (`tauminus-domain`
`shell_marks`), which follows xterm.js 6.0.0's parser: OSC and ST in their
7-bit and C1 forms, any ESC ending an OSC, CAN and SUB abandoning one, C0
controls dropped from the payload, and DCS, SOS, PM and APC skipped. The ST
right after the ESC that ends a mark belongs to the mark, not the output. It finds
alternate-screen switches (`CSI ? 47/1047/1049 h|l`, and RIS). A run of text
costs one `memchr2` for ESC and the C1 lead byte. `CommandCounter` numbers
commands by the rules the view's blocks follow: a prompt (A, not a
continuation) lets a B follow, a B lets one C follow, each such C starts the
next command, and its D, or the next prompt, ends it. The view runs the same
counter (`MarkCounter` in `shell-marks.ts`); shared cases in
`crates/tauminus-domain/tests/shell_marks/vectors.json` keep the two in step,
and the view's test plays each case into xterm.js itself.

A command's output is the bytes between its C and its D, as the view got
them. Output on the alternate screen, a full-screen program's, is left out and
counted. Past 63 MiB, only the last 1 MiB is kept, and the file says how much
was cut between them. The 64 MiB counts output only: records' headers and
records other than output take at most 64 KiB besides. Each batch's output
goes as a record of its own while that leaves room for sizes and notes; past
that, small batches are joined into whole 64 KiB records, so a file never
outgrows the bound its reader sets, however the output came. A size or note
with no room left goes at the end.

Bytes a batch ends with that may yet begin a mark, or the ST of a mark the
batch ended with an ESC, wait for the next batch to decide them (at most a
mark's longest payload, 4 KiB): a mark split between batches is never kept
as output, and one inside a command's output, which is output, keeps its ST
however it is split. A sequence that outgrows that goes as output, as the
view shows it.

### One writer thread, never waited on

The tap copies each batch's share of a command's output once, as records,
into a job for one writer thread (`outputs-writer`) that every pane shares.
It never waits: past 8 MiB queued for one session, 32 MiB for all of them, or
4096 jobs, the command's output stops being kept there, and its end says how
much was lost. The end of a file always gets to the writer: when the queue is
full it is set aside, and the writer takes it once the file's earlier jobs are
written. The writer seals 64 KiB at a time, flushes within a second, and
finishes the file at the command's end. Plaintext buffers are wiped; none is
grown in place, so no copy is freed unwiped.

### Sealed to the recordings key, in a file of its own

Each command's output is a sealed stream (ADR 0019) of kind `command-output`
at `outputs/<id>.out.sealed` in the app's local data folder: folder 0700,
files 0600. The id is 32 random hex digits; an id from the view is checked
before it names a path. Nothing about an output is kept in the clear but the
file's name, size and age. Keeping works with the vault locked, since writing
needs only the recordings public key; reading needs the vault open. With no
vault, or a vault whose recordings key was never made (it needs one unlock),
nothing is kept, and the pane is told why.

The records are versioned: a begin with the terminal size, output, resizes,
what was left out and why (alternate screen, the size cap, the disk falling
behind), and an end with the exit status and whether anything was cut. A read
is bounded, as for any input: a file of more than 64 MiB and 64 KiB, a record
over 64 KiB, or an empty output record, does not read. The use case decodes
the records and hands them out one at a time; it never gives out the raw
file.

### Linked from the history by the command's number and status

The backend keeps a table per pane of its last 64 finished outputs. When the
view records a command in the history, it claims the output by the command's
number and the exit status it read from the D. The id comes from the backend,
never from the view. The history entry then names the output: `history.db`
(schema version 3) gains `full_output`, `full_bytes` and `full_cut`, and
`history.pending` entries carry the same, so a command recorded while the
vault is locked keeps its link. An output not claimed within a minute, or one
whose command the history does not keep (claimed or not), is deleted.

A status that differs from the backend's means the two counts parted. The
pane then keeps no more full output for the rest of its session. An
unreadable mark, one too long to buffer, does the same: the view's count may
differ after it. A pane opened before full output was kept was not counted
from its start and keeps none.

### Which panes keep it

Local shells, SSH and Telnet panes, where the shell sends OSC 133. Not serial
lines, Mosh, tmux clients, or agent panes. Only where the history records the
command: keeping full output on, the saved host's history on, and a host
tagged prod only when its own history choice is on, not one it inherits. A
Telnet pane always comes from a saved host, though its session does not carry
it, so its host's choices apply. The caller works these out from the settings
and the hosts store, never from the view, and watches the pane again when
any of them changes.

### Retention

At most 30 days, 2 GiB and 20,000 files, oldest first; settings may lower
them, but not the age below an hour. A prune runs on a thread of its own, off
the writer: when the writer starts, after every 200 files or an eighth of the
size cap written, at least hourly while it runs, and on request. The saved
retention is given before the writer starts, so its first prune keeps to it;
settings that would not read prune nothing. Forgetting
history deletes the outputs its commands name: the deleting statement itself
returns them (`DELETE … RETURNING`), so none is missed, and they are deleted
on the forget's blocking thread, not the writer, once the writer has written
everything queued before the forget: an output that left its pane's table may
still have its file to make. After each history prune, a
file no command names and over an hour old is deleted; no such sweep runs
while a command naming an output waits in `history.pending` with the vault
open, until the next unlock imports it. "Delete all full
output" unlinks them from the history first, so a failure leaves files for
that sweep rather than entries naming nothing. The writer then deletes the
output of every command that has ended, claimed or not, once all queued before
the request is written: none it is still writing or has yet to make outlives
it. Commands still running keep theirs.

### In the desktop and the view

The desktop shell builds the keep input itself: keeping full output on
(`history.keepFullOutput`), the history on, shell integration on for the
pane's host (`terminal.shellIntegration`), and the saved host's choices,
with a host the hosts store cannot read, or one the host gate refuses,
keeping none. A Telnet session does not carry its host, so `telnet_connect`
notes it. A change to the settings or the hosts, and each unlock of the
vault, watches every watched pane again and sets the retention from the
settings, never longer than the history's; working out a pane's rules and
applying them is one step, so rules read before a change never land after
it. The view asks once per session, after it opens (`command_output_watch`);
the backend decides.

`history_record` takes the session and the mark beside the entry. It claims
only when the history keeps the entry, after checking the policy again, under
the rules as they are now, and that the pane is the entry's host: from its
session while it runs, else as it was when watched, so a claim just after the
session ended is checked the same way. Otherwise, and whenever the record
fails or drops the entry, it discards the output. The record answers
with the output it linked, which the command's block then offers. The search
says for each hit whether its output is still on disk, from one listing.

The view's counter lives in the pane's controller, outside React, and starts
again only with a new session; a view that closes and opens again goes on
counting. A recorded command claims only when its own C and end were seen,
and none when a second command was numbered while it ran. When a session
ends, its last command is recorded once xterm.js has read all its output, so
an end mark still queued is not mistaken for none.
`command_output_read` streams a kept output over a channel as its records,
as text with the escapes taken out, or as the raw bytes, each with what was
left out said in place. The search checks the files of its own hits, one
look each, not the folder. The viewer draws the records in a read-only
xterm.js at the width the command ran at, writing at most 2 MiB ahead of the
parser and resizing only once the output before a size is drawn. A long
output is drawn one part at a time, so its first lines are never pushed out
of the scrollback. Parts are measured in the rows the output draws at its
width, never fewer: the count reads control sequences as xterm.js does,
draws a character past ASCII as two columns, a repeat (`CSI n b`) as the
cells it draws (at most a screenful, as the viewer drops more, its screen
being at most 200 rows), a move along the row or to a place, or a restored
cursor, as reaching the last column, a tab as reaching the next of the
terminal's own stops until a program sets or clears any and the last column
after, and each line feed, index or scroll as a row. A part
ends at a line end after 10,000 rows or 1 MiB, and inside a line, between
characters and outside any sequence, after 40,000 rows or 2 MiB. A new width
starts a new part, so no part reflows past its rows. A part is drawn in the
terminal the parts before it leave, as it drew them all (tab stops, modes,
colours, the cursor and a saved cursor): the next part goes on from the one
shown, and any other is drawn after the parts before it are read again. The
rows before stay above the part, which starts at a marker; only the
scrollback's bound trims them, and a part never fills it. A part can write
above its marker only on the screen (a restored cursor does), so the
screen's rows above it are noted before it writes, and Find reads the part
from the highest of those it changed, or else from its marker; the rows it
left as they were stay the parts before's. Find runs in the pane's find
worker (`find-worker-core.ts`): the part shown no longer changes once
drawn, so its lines are sent once, at its first search, and an answer that
comes after another part was drawn is dropped.
Past the part's last match it goes on to the next part that has the text,
and back to the first part when no other draws it. A Find asked for while
one runs runs after it, and an answer for a query since changed applies
nothing. Find, Copy
(up to 32 MiB of text) and Save as text or terminal log work from there.
Save downloads the file as Session logs saves a recording, with no native
save dialog, so it needs no new capability.
Settings show how much is kept and delete all of it.

Not in this change: a link from the sticky header, Copy output taking the full
output when the block's top has left the scrollback, and a throughput bench
for the tap.

A session's exit can reach the view before its last output batch, on
separate channels. The exit says how many bytes the session sent (#935), and
the view records the last command, with the number and status its marks
gave, only once it has parsed them all. A tab closed with output still
unread claims no full output for its last command, failing closed.

## Consequences

- A shell without OSC 133 keeps no full output. Integration ships for local
  shells ([ADR 0047](0047-local-shell-integration.md)); an SSH host needs its
  own.
- A full output is the host's raw bytes, unredacted, as a recording is. It is
  never synced or exported (ADR 0030) and never in the clear index or logs.
- A command's last bytes that may begin a mark wait for the next batch, so
  they reach the writer a batch later.
- The view's counter must also count from the session's first byte, and
  reopening a view must not restart it. The exit check catches most slips,
  not all.
- On the alternate screen past the head, what was left out is counted with
  the size cut rather than on its own.
- Pane output under heavy load costs one extra copy per batch inside a
  command and one scan outside, on the pump task; output joined into whole
  records is copied once more.
