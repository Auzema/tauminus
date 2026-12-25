<!-- SPDX-FileCopyrightText: 2026 Tauminus contributors -->
<!-- SPDX-License-Identifier: Apache-2.0 -->

# Local changes to avt 0.19.0

The screen checkpoint uses the same Unicode 11 widths as the desktop.
A printed cell retains up to 32 combining scalars alongside its base
(`MAX_COMBINING_MARKS`). One mark sits in the cell. A cluster of two or more
is a reference to a node in its terminal's own store. Each node keeps one mark
and its predecessor, so a terminal's equal clusters share nodes; cells with a
reference compare and hash by the marks they name. A cell takes 20 bytes. A
terminal claims a slot on its first such cluster and holds at most 4096 nodes.
When its store fills, a dense terminal frees the nodes no visible cell names.
A reset or the end of the terminal frees the slot and its nodes, so one
session cannot exhaust another's. A cell copied out of its terminal must not
be read after the terminal is dropped or has executed more input. Editing,
scrolling and resizing move the whole cell. Dumps emit the original scalars
and leave untouched trailing cells empty. A mark beyond 32, or one that finds
the store full of visible clusters, is dropped and the host declines the
checkpoint until RIS. Without autowrap, a mark after a glyph in the last
column joins that glyph, as in xterm.

REP prints at most one screen more than its count needs to place the cursor:
printing one cell over a full screen again changes nothing, and `CSI 65535 b`
is eight bytes that would cost 65,535 prints. The rest of a row is filled at
once.

A row knows how far it has been written, so clearing it touches only that
part. Evicted rows are reused by the next scroll. The alternate buffer of a
dense terminal is allocated on entry.

Checkpoints restore xterm's bracketed paste, focus reporting, mouse tracking
protocol, mouse encoding and reverse wrap (DEC private mode 45). Reverse
Backspace can undo a soft wrap inside the scroll margins. Checkpoints
preserve the empty last cell left when a wide glyph wraps early.

Large checkpoint grids share one cell budget across both buffers. A row
being edited stays dense. Other rows store the exact span between repeated
edge cells, including pen, occupancy and combining scalars. Spans of 16 or
more cells use byte indices into a row-local palette when they contain at
most 256 distinct cells and the palette saves space. Higher-diversity rows
can store each cell's base Unicode scalar separately from its pen, width
and combining marks. Even and odd columns can each use a fixed scalar width
and a common style. The row records other styles at their exact columns.
When explicit style tags take less space, each scalar uses the width of
its own style. The host decodes one row at a time when painting. Resize
reflows one row at a time. An unwrapped buffer positions the cursor
at occupied runs. Exhausting the budget invalidates recovery until RIS.

## Following xterm.js

The backend answers cursor queries from this model while the user looks at
xterm.js 6, so both must have the cursor on the same cell, also after a resize.
`tests/xterm/vectors.json` holds 291 screens of xterm.js.
`crates/tauminus-app/tests/xterm_parity.rs` checks the model against them and
the desktop's `model-parity.test.ts` checks them against xterm.js, so an
upgrade that changes one is noticed. That file says how to rewrite them.

Resizing:

- The rows change first, then the columns. History comes back down only when
  the cursor is on the last row. A shorter screen drops rows below the cursor
  first. History over the limit leaves before the reflow, and still counts as
  waiting for eviction in `Observer::after`.
- Every line reflows except the cursor's own, which is cut or padded: its
  program redraws it. Reflow (`line/reflow.rs`) joins the rows of a line,
  leaves out the empty end of its last row and the cell a wide glyph left empty
  when it wrapped early, and cuts the rest at the new width. Rows it adds push
  the bottom ones off the screen where xterm.js drops them. A wider screen
  loses the rows without text at the end of a line.
- Any resize resets the margins of both screens. New columns continue the
  default tab stops from the last one.
- The saved cursor counts its row from the top of the scrollback, so leaving
  the alternate screen after a resize finds the prompt again. It keeps the
  column of a glyph that waited to wrap, for a screen that gets wider. Rows that
  were evicted count too, up to `Terminal::count_scrollback`. ED 2 does
  not move it when it puts the screen into history.

Wrapped lines:

- The mark that a row continues the one above moves with the row in SU, SD, IL,
  DL and margin scrolls. `Buffer::front_wrapped` has it for the first row.
- LF ends the wrapped line it leaves. IND and NEL do not, so IND is a function
  of its own (`Function::Ind`). DCH and EL 1 keep the mark. ED, EL 2, and
  EL 0 in the first column clear it.

Cursor and editing:

- ICH, DCH, ECH, IL, DL, IND and RI first bring a cursor that waits to wrap
  back to the last column. IL and DL work only between the margins and go to
  the first column. SU, IL and DL never put rows into the scrollback.
- DECALN homes the cursor. DECSTBM cuts a bottom margin past the screen and
  does nothing when the margins are invalid. DECSTR also turns autowrap on and
  application cursor keys off. DECRC restores no modes. In origin mode DECALN
  fills from the top margin and DECRC stays between the margins.
- VPR passes the bottom margin. RIS keeps new-line mode, which is an option in
  xterm.js.
- Insert mode shifts by the glyph's width, also for a glyph that wrapped.
  Without autowrap the cursor stays past the last column, and a wide glyph that
  does not fit is dropped.
- HT and CBT do nothing while a glyph waits to wrap. Each screen has its own
  margins and tab stops.
- Erased cells have the pen's background and nothing else.
- ED 3 on the primary screen empties the scrollback; on the alternate screen it
  does nothing. Neither it nor RIS reports those rows as evicted, so
  `Transcript` reads them before ED 3.

Input:

- REP repeats only a glyph printed directly before it. Any control or finished
  sequence, known or not, ends that, and a combining mark after it stands
  alone. A mark on its own does not wrap.
- DEL prints nothing. RI has only its 7-bit form.

Known differences, left out of the vectors:

- Half a wide glyph at a cut edge: xterm.js shows it, this model has an empty
  cell. Without autowrap, xterm.js also keeps half of a wide glyph that a
  narrow one overwrote.
- The cell left empty next to a wide glyph, where it did not fit or was
  overwritten, has only the pen's background here. xterm.js keeps the whole pen.
- A mark that stands alone: xterm.js drops it at the end of a line that
  reflows, and counts a column past the edge when it comes after a full row.
- An alternate screen that got narrower and wider again shows the cells it hid
  in xterm.js, not here.
- In origin mode xterm.js adds the top margin again on relative moves.
- DECRC restores the character set in xterm.js.
- Tab stops at or past the right edge are forgotten here.
- ED 1 at the last column clears the wrap mark of a row counted from the top of
  the scrollback in xterm.js, or fails there.
- An alternate buffer of xterm.js that was not in use while the screen got
  shorter can keep rows above it.
- Screens narrower than two columns exist only here.

## For the session holder

- `Observer::sequence` reports every finished CSI, OSC and ESC sequence, and DCS
  strings with an intermediate, with the cursor before it takes effect. That
  includes sequences this model does not act on, such as queries. A string cut
  at the parser's limit is not reported.
- A parameter past 65,535 stops there instead of wrapping to a small number.
- `Terminal::keep_erased_screen(false)` stops ED 2 from moving the screen into
  the scrollback.
- `Terminal::dump_screen` is `dump` without the unfinished sequence.
- `Terminal::first_row_continues` and its setter carry the one wrap between the
  scrollback and the screen that a dump leaves out.
  `Terminal::margins`, `Terminal::scrollback_len` and
  `Terminal::set_scrollback_limit` give and change what their names say.
- `Line::dump_into` writes one row as text and pen changes and leaves erased
  cells at its end erased, or a narrower screen would wrap them.
  A cell left empty before a wide glyph that wrapped becomes a space.
  `Line::text_len` is the width up to the last glyph.
- Dumps write RGB colors with semicolons. After `38:2:` xterm.js expects a color
  space first and showed another color.
- A dump cannot carry four things: the glyph a mark could join, a first row that
  continues a row above the screen, a saved cursor below a screen that got
  shorter or past its right edge, and a cell erased while the cursor waits to
  wrap over it. That cell comes back as a space.

## Source

The source and license come from the published `avt` 0.19.0 crate.
The width corrections are generated by `node ci/agent-widths.mjs --write`.
