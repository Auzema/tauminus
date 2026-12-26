// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The screen as the program's output left it: what a terminal that missed
//! output is given, and what the replies to the program's queries come from.
//!
//! What this returns is meant to be written to a terminal as it is.
//!
//! The model also reads what the program says with OSC 7501, from the raw
//! bytes, since `avt` keeps only 1,024 bytes of an OSC. It answers the status
//! query among its other replies, once for each piece of output that asks,
//! keeps the records, and ends the screen it gives with them (#1181). A
//! return to the shell's prompt, OSC 133 `D` or a primary `A`, withdraws
//! them.

use std::cell::Cell;
use std::collections::VecDeque;
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};

use avt::{Line, Observation, Observer, Operation, Pen, ScreenKind, Sequence, Terminal};
use tauminus_domain::TerminalSize;
use tauminus_domain::agent_status::HostTime;
use tauminus_domain::hold::Profile;
use tauminus_domain::osc_status::{
    OscScanner, OscSignal, QUERY_ANSWER, StatusRecords, StatusReport, StatusState,
};
use tauminus_domain::shell_marks::{Mark, MarkScanner, ScanEvent};

use super::history::{History, HistoryState, Kept};
use super::modes::{Facts, Modes};

/// Rows kept above the screen, so a taller window shows them again as the
/// user's terminal does.
const ABOVE: usize = 64;
const ABOVE_BYTES: usize = 1024 * 1024;
/// Above this a grid keeps packed rows, as the app's model does.
const DENSE_BYTES: usize = 4 * 1024 * 1024;
const PACKED_BYTES: usize = 6 * 1024 * 1024;
/// Replies waiting for the program to read them.
const REPLIES: usize = 4 * 1024;
/// A glyph waits for at most this many characters that may join it.
const JOINED: usize = 9;
/// The largest screen sent. A grid of the largest size with a style on every
/// cell can need more, and then only the raw output is left.
const SCREEN: usize = 32 * 1024 * 1024;

/// Returns the colours to the user's own. No reset does.
const COLOURS: &str = "\x1b]104\x1b\\\x1b]110\x1b\\\x1b]111\x1b\\\x1b]112\x1b\\";

/// What the parser's observer reads and changes.
#[derive(Debug)]
struct State {
    profile: Profile,
    size: TerminalSize,
    modes: Modes,
    replies: String,
    history: History,
    /// For each row above the screen, the end of the output that moved it
    /// there.
    left: VecDeque<u64>,
    /// Changes when the program clears the scrollback.
    clears: u64,
    margins: (usize, usize),
    alternate: bool,
    row: String,
}

struct Watch<'a> {
    state: &'a mut State,
    /// The end of the character being read.
    at: &'a Cell<u64>,
}

impl Watch<'_> {
    fn look(&mut self, terminal: &Terminal) {
        self.state.margins = terminal.margins();
        self.state.alternate = terminal.active_screen_kind() == ScreenKind::Alternate;
    }
}

impl Observer for Watch<'_> {
    type Output = ();

    fn begin(&mut self, context: &mut Observation<'_>) {
        self.look(context.terminal());
    }

    fn sequence(&mut self, cursor: avt::Cursor, sequence: &Sequence<'_>) {
        let state = &mut *self.state;
        let clears = match sequence {
            Sequence::Esc {
                intermediate: None,
                action: 'c',
            } => true,
            Sequence::Csi {
                intermediate: None,
                params,
                action: 'J',
                ..
            } => !state.alternate && params.first().is_some_and(|p| p.as_u16() == 3),
            _ => false,
        };
        if clears {
            state.history.clear();
            state.left.clear();
            state.clears += 1;
        }
        let before = state.replies.len();
        let facts = Facts {
            profile: &state.profile,
            size: state.size,
            cursor: (cursor.col, cursor.row),
            margins: state.margins,
            alternate: state.alternate,
        };
        state.modes.sequence(sequence, facts, &mut state.replies);
        if state.replies.len() > REPLIES {
            // The program does not read them. Half a reply would be typed text.
            state.replies.truncate(before);
        }
    }

    fn after(&mut self, context: &mut Observation<'_>, operation: &Operation) {
        let terminal = context.terminal();
        let above = terminal.scrollback_len();
        let left = &mut self.state.left;
        if matches!(operation, Operation::Resize { .. }) {
            // Rows moved both ways. A client from before a resize gets
            // everything, so none of these counts as missed.
            left.clear();
        }
        if above != left.len() {
            left.resize(above, self.at.get());
        }
        self.look(terminal);
    }

    fn evicted(&mut self, _: &mut Observation<'_>, line: &Line) {
        let left = self.state.left.pop_front().unwrap_or(self.at.get());
        let state = &mut *self.state;
        state.row.clear();
        let mut pen = Pen::default();
        line.dump_into(&mut state.row, &mut pen);
        if pen != Pen::default() {
            state.row.push_str("\x1b[m");
        }
        state
            .history
            .push(&state.row, line.is_wrapped(), bare(line), left);
    }

    fn end(&mut self, _: &mut Observation<'_>) {}
}

/// The row as text and attributes that start and end with none.
pub(super) fn paint(line: &Line) -> String {
    let mut out = String::new();
    let mut pen = Pen::default();
    line.dump_into(&mut out, &mut pen);
    if pen != Pen::default() {
        out.push_str("\x1b[m");
    }
    out
}

/// Whether the row starts with nothing that would move a terminal on to it
/// from a full row above.
fn bare(line: &Line) -> bool {
    line.text_len() == 0 || avt::is_combining(line.cell_at(0).char())
}

/// A screen for a terminal that takes the output from `offset` on after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Screen {
    pub(super) offset: u64,
    pub(super) size: TerminalSize,
    pub(super) bytes: String,
}

/// A model for the holder's next release. The screen goes as what paints it,
/// so neither release has to know how the other keeps one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Saved {
    pub(super) state: ModelState,
    pub(super) text: Vec<u8>,
    pub(super) lines: Vec<u8>,
    /// The rows above the screen, the screen and the modes.
    pub(super) paint: Vec<u8>,
}

/// The numbers of a [`Saved`]. Fields are only ever added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct ModelState {
    history: HistoryState,
    /// The output that follows the paint starts here.
    offset: u64,
    fed: u64,
    left: Vec<u64>,
    clears: u64,
    resized_at: Option<u64>,
    /// The first row of the screen goes on from the one above.
    continues: bool,
    /// The rows above the screen that a saved cursor counts and no part has.
    #[serde(default)]
    gone: usize,
}

/// Rows of the scrollback, ready to be written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Rows {
    pub(super) bytes: Vec<u8>,
    /// Lines lost before these.
    pub(super) skipped: u64,
    /// The number of the row after these.
    pub(super) next: u64,
    /// The last row goes on in the next one.
    pub(super) open: bool,
}

/// What the program said about itself.
#[derive(Default)]
struct Status {
    scanner: OscScanner,
    marks: MarkScanner,
    records: StatusRecords,
}

impl Status {
    /// Takes the next output. Returns where its first status query ends.
    /// O(n) in its length.
    fn read(&mut self, bytes: &[u8]) -> Option<usize> {
        let mut signals = Vec::new();
        self.scanner.scan(bytes, &mut signals);
        let mut marks = Vec::new();
        let _ = self.marks.scan(bytes, &mut marks);
        let returns = marks.iter().filter_map(|event| match *event {
            ScanEvent::Mark {
                mark: Mark::Done { .. } | Mark::Prompt { secondary: false },
                end,
                ..
            } => Some((end, None)),
            ScanEvent::Mark { .. } | ScanEvent::AltScreen { .. } => None,
        });
        let mut found: Vec<(usize, Option<OscSignal>)> = signals
            .into_iter()
            .map(|(end, signal)| (end, Some(signal)))
            .chain(returns)
            .collect();
        // In output order: no two of them end at the same byte.
        found.sort_by_key(|&(end, _)| end);
        let mut asked = None;
        for (end, signal) in found {
            match signal {
                Some(OscSignal::StatusQuery) => asked = asked.or(Some(end)),
                Some(OscSignal::Status(report)) => self.take(report),
                None if self.records.effective().is_some() => self.take(StatusReport {
                    state: StatusState::Clear,
                    question: None,
                    app: None,
                    id: None,
                }),
                Some(OscSignal::Notification(_) | OscSignal::Bell) | None => {}
            }
        }
        asked
    }

    fn take(&mut self, report: StatusReport) {
        // Nothing here reads the changes, only where they lead.
        if self.records.apply(report, HostTime(0)) {
            self.records.drain();
        }
    }
}

pub(super) struct Model {
    terminal: Terminal,
    state: State,
    status: Status,
    /// The output read so far.
    fed: u64,
    /// The start of a character whose other bytes have not come.
    prefix: Vec<u8>,
    /// The last glyph, not yet in `terminal`: marks may still join it.
    held: String,
    held_at: u64,
    /// Where the unfinished control sequence starts.
    sequence_at: u64,
    /// That sequence held a control character that already took effect.
    acted: bool,
    /// The output read when the size last changed.
    resized_at: Option<u64>,
    #[cfg(test)]
    poisoned: bool,
}

impl std::fmt::Debug for Model {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Model")
            .field("size", &self.state.size)
            .field("fed", &self.fed)
            .finish_non_exhaustive()
    }
}

fn fits_dense(cols: u16, rows: u16) -> bool {
    2 * usize::from(rows) * usize::from(cols) * size_of::<avt::Cell>() <= DENSE_BYTES
}

fn above(size: TerminalSize) -> usize {
    let row = usize::from(size.cols()) * size_of::<avt::Cell>();
    if fits_dense(size.cols(), size.rows()) {
        (ABOVE_BYTES / row).min(ABOVE)
    } else {
        0
    }
}

impl Model {
    /// A blank screen for the output from `fed` on.
    pub(super) fn new(size: TerminalSize, profile: Profile, history: usize, fed: u64) -> Self {
        let (cols, rows) = (usize::from(size.cols()), usize::from(size.rows()));
        let terminal = if fits_dense(size.cols(), size.rows()) {
            Terminal::with_scrollback(cols, rows, Some(above(size)))
        } else {
            Terminal::packed_screen_model(cols, rows, PACKED_BYTES)
        };
        #[expect(clippy::expect_used, reason = "a `TerminalSize` is never empty")]
        let mut terminal = terminal.expect("a size with cells");
        // The user's terminal erases the screen in place, too.
        terminal.keep_erased_screen(false);
        // And has more rows above it than this one.
        terminal.count_scrollback(tauminus_domain::hold::SCROLLBACK);
        Self {
            terminal,
            state: State {
                profile,
                size,
                modes: Modes::default(),
                replies: String::new(),
                history: History::new(history),
                left: VecDeque::new(),
                clears: 0,
                margins: (0, rows - 1),
                alternate: false,
                row: String::new(),
            },
            status: Status::default(),
            fed,
            prefix: Vec::new(),
            held: String::new(),
            held_at: fed,
            sequence_at: fed,
            acted: false,
            resized_at: None,
            #[cfg(test)]
            poisoned: false,
        }
    }

    /// This for the next release, or `None` if it cannot paint the screen.
    /// `oldest` is the oldest output that goes with it.
    pub(super) fn save(&self, oldest: u64) -> Option<Saved> {
        let screen = self.screen(oldest)?;
        let (history, text, lines) = self.state.history.save();
        let rows = self.rows(self.state.history.end(), false, usize::MAX);
        let mut paint = rows.bytes;
        if !paint.is_empty() || rows.next > self.state.history.end() {
            paint.extend_from_slice(self.settle(rows.open).as_bytes());
        }
        paint.extend_from_slice(screen.bytes.as_bytes());
        Some(Saved {
            state: ModelState {
                history,
                offset: screen.offset,
                fed: self.fed,
                left: self.state.left.iter().copied().collect(),
                clears: self.state.clears,
                resized_at: self.resized_at,
                continues: self.terminal.first_row_continues(),
                gone: self.terminal.evicted_scrollback(),
            },
            text,
            lines,
            paint,
        })
    }

    /// The model `saved` was. `output` gives what the program wrote from an
    /// offset on. `None` when the parts do not belong together.
    pub(super) fn load(
        saved: Saved,
        size: TerminalSize,
        profile: Profile,
        output: impl FnOnce(u64) -> Option<Vec<u8>>,
    ) -> Option<Self> {
        let Saved { state, .. } = saved;
        let history = History::load(&state.history, saved.text, &saved.lines)?;
        let mut model = Self::new(size, profile, 0, 0);
        model.terminal.set_evicted_scrollback(state.gone);
        model.feed(&saved.paint);
        model.release();
        if !model.prefix.is_empty() || !model.sees() {
            return None;
        }
        // Of a sequence that comes with the paint, the start is not in the
        // output any more.
        model.acted = !model.terminal.parser_in_ground_state();
        model.terminal.set_first_row_continues(state.continues);
        model.state.history = history;
        model.state.clears = state.clears;
        model.state.replies.clear();
        model.state.left = state.left.into();
        let above = model.terminal.scrollback_len();
        model.state.left.resize(above, state.offset);
        model.resized_at = state.resized_at;
        (model.fed, model.sequence_at) = (state.offset, state.offset);
        model.feed(&output(state.offset)?);
        model.state.replies.clear();
        (model.fed == state.fed).then_some(model)
    }

    #[cfg(test)]
    pub(super) fn fed(&self) -> u64 {
        self.fed
    }

    pub(super) fn size(&self) -> TerminalSize {
        self.state.size
    }

    pub(super) fn profile(&self) -> Profile {
        self.state.profile.clone()
    }

    pub(super) fn set_profile(&mut self, profile: Profile) {
        self.state.profile = profile;
    }

    /// Takes the replies the program is owed.
    pub(super) fn replies(&mut self) -> String {
        std::mem::take(&mut self.state.replies)
    }

    /// Changes when the program clears the scrollback.
    pub(super) fn clears(&self) -> u64 {
        self.state.clears
    }

    /// The records as text that reads them back; see
    /// [`StatusRecords::encode`].
    pub(super) fn records(&self) -> String {
        self.status.records.encode()
    }

    /// Takes back the records that [`records`](Self::records) wrote, in place
    /// of any this has.
    pub(super) fn set_records(&mut self, text: &str) {
        let mut scanner = OscScanner::new();
        self.status.records = StatusRecords::default();
        for signal in scanner.feed(text.as_bytes()) {
            if let OscSignal::Status(report) = signal {
                self.status.take(report);
            }
        }
    }

    /// Reads output that the screen does not get, for the records and a
    /// report cut in it. A query in it is not answered.
    pub(super) fn hear(&mut self, bytes: &[u8]) {
        let _ = self.status.read(bytes);
    }

    /// Keeps the records and what was half read of them from the model this
    /// one replaces.
    pub(super) fn keep_records(&mut self, from: &mut Self) {
        std::mem::swap(&mut self.status, &mut from.status);
    }

    /// Reads the next output. O(n) in its length plus the rows it scrolls.
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        #[cfg(test)]
        assert!(!self.poisoned, "a fault for a test");
        let Some(asked) = self.status.read(bytes) else {
            return self.show(bytes);
        };
        // The answer goes among the replies where the query was.
        self.show(&bytes[..asked]);
        if self.state.replies.len() + QUERY_ANSWER.len() <= REPLIES {
            let answer = std::str::from_utf8(QUERY_ANSWER).unwrap_or_default();
            self.state.replies.push_str(answer);
        }
        self.show(&bytes[asked..]);
    }

    fn show(&mut self, bytes: &[u8]) {
        let mut at = self.fed - self.prefix.len() as u64;
        self.fed += bytes.len() as u64;
        let joined;
        let mut rest = if self.prefix.is_empty() {
            bytes
        } else {
            self.prefix.extend_from_slice(bytes);
            joined = std::mem::take(&mut self.prefix);
            &joined
        };
        while !rest.is_empty() {
            let (valid, bad) = match std::str::from_utf8(rest) {
                Ok(text) => (text, Some(0)),
                Err(error) => {
                    let valid = std::str::from_utf8(&rest[..error.valid_up_to()]);
                    (valid.unwrap_or_default(), error.error_len())
                }
            };
            self.text(valid, at);
            at += valid.len() as u64;
            rest = &rest[valid.len()..];
            match bad {
                Some(0) => {}
                Some(len) => {
                    // One replacement for the bad bytes, as a browser decodes.
                    self.text("\u{fffd}", at);
                    at += len as u64;
                    rest = &rest[len..];
                }
                None => {
                    self.prefix.extend_from_slice(rest);
                    return;
                }
            }
        }
    }

    fn text(&mut self, text: &str, mut at: u64) {
        let mut rest = text;
        while let Some(first) = rest.chars().next() {
            let len = if self.terminal.parser_in_ground_state() {
                match rest.find(introduces) {
                    Some(0) => {
                        self.release();
                        self.sequence_at = at;
                        self.acted = false;
                        let len = whole(rest).unwrap_or(first.len_utf8());
                        self.put(&rest[..len], at);
                        len
                    }
                    plain => {
                        let len = plain.unwrap_or(rest.len());
                        self.plain(&rest[..len], at);
                        len
                    }
                }
            } else {
                self.acted |= matches!(first, '\0'..='\x06' | '\x08'..='\x17' | '\x19');
                self.put(&rest[..first.len_utf8()], at);
                first.len_utf8()
            };
            at += len as u64;
            rest = &rest[len..];
        }
    }

    /// Text with no control sequence. Its last glyph is held back.
    fn plain(&mut self, text: &str, at: u64) {
        let last = text
            .char_indices()
            .rfind(|&(_, ch)| !avt::is_combining(ch))
            .filter(|&(_, ch)| !ch.is_control());
        match last {
            Some((index, _)) => {
                self.release();
                self.put(&text[..index], at);
                self.held.push_str(&text[index..]);
                self.held_at = at + index as u64;
            }
            None if text.chars().all(avt::is_combining) => {
                if self.held.is_empty() {
                    self.held_at = at;
                }
                self.held.push_str(text);
            }
            None => {
                self.release();
                self.put(text, at);
            }
        }
        // A cell keeps only so many marks. The model notes the overflow.
        if self.held.len() > JOINED && self.held.chars().count() > JOINED {
            self.release();
        }
    }

    fn release(&mut self) {
        if !self.held.is_empty() {
            let held = std::mem::take(&mut self.held);
            self.put(&held, self.held_at);
        }
    }

    fn put(&mut self, text: &str, at: u64) {
        let end = Cell::new(at);
        let characters = text.chars().inspect(|ch| {
            end.set(end.get() + ch.len_utf8() as u64);
        });
        let watch = Watch {
            state: &mut self.state,
            at: &end,
        };
        self.terminal.feed_with(characters, watch);
    }

    /// The terminal has `size` from the output read so far on.
    pub(super) fn resize(&mut self, size: TerminalSize) {
        self.release();
        let old = self.state.size;
        let (cols, rows) = (size.cols(), size.rows());
        if !fits_dense(old.cols().max(cols), old.rows().max(rows)) {
            self.terminal.set_scrollback_limit(0);
            self.put("", self.fed);
            self.terminal.limit_cells(PACKED_BYTES);
        }
        self.state.size = size;
        self.resized_at = Some(self.fed);
        let at = Cell::new(self.fed);
        let watch = Watch {
            state: &mut self.state,
            at: &at,
        };
        self.terminal
            .resize_with(usize::from(cols), usize::from(rows), watch);
        if fits_dense(cols, rows) {
            self.terminal.restore_dense_rows();
        }
        self.terminal.set_scrollback_limit(above(size));
    }

    /// Whether this can still paint the screen.
    pub(super) fn sees(&self) -> bool {
        self.terminal.checkpoint_available()
    }

    /// The screen, or `None` if this lost track of it or it is too large.
    /// `oldest` is the oldest output that can still follow it.
    pub(super) fn screen(&self, oldest: u64) -> Option<Screen> {
        if !self.sees() {
            return None;
        }
        let mut bytes = String::from("\x1b[H");
        bytes.push_str(&self.terminal.dump_screen());
        self.state.modes.restore(&mut bytes);
        // Before a dump of an unfinished sequence, which they would break.
        bytes.push_str(&self.status.records.encode());
        // The unfinished end comes again as output, so the terminal that
        // gets this reads it whole.
        let unfinished = !self.terminal.parser_in_ground_state();
        let mut offset = if !self.held.is_empty() {
            self.held_at
        } else if unfinished {
            self.sequence_at
        } else {
            self.fed - self.prefix.len() as u64
        };
        if (unfinished && self.acted) || offset < oldest {
            bytes.push_str(&self.held);
            let screen = self.terminal.dump_screen().len();
            bytes.push_str(&self.terminal.dump()[screen..]);
            offset = self.fed - self.prefix.len() as u64;
        }
        (bytes.len() <= SCREEN).then_some(Screen {
            offset,
            size: self.state.size,
            bytes,
        })
    }

    /// The number after the newest row above the screen.
    pub(super) fn rows_end(&self) -> u64 {
        self.state.history.end() + self.terminal.scrollback_len() as u64
    }

    /// The first row a terminal that has shown the output up to `offset`
    /// does not have. `None` if some of those rows are gone, or a resize or
    /// a clear since then changed what it had.
    pub(super) fn missed(&self, offset: u64) -> Option<u64> {
        // At the resize itself, the client may not have made it yet.
        let same = self.resized_at.is_none_or(|at| offset > at);
        if !same || offset > self.fed {
            return None;
        }
        let kept = self.state.history.after(offset)?;
        if kept < self.state.history.end() {
            return Some(kept);
        }
        let left = &self.state.left;
        Some(kept + left.partition_point(|&at| at <= offset) as u64)
    }

    /// What prepares a terminal for [`rows`](Self::rows). `fresh` empties its
    /// scrollback, otherwise the rows are added there.
    pub(super) fn prepare(&self, fresh: bool) -> String {
        if fresh {
            // xterm.js keeps the new-line mode over a reset.
            return format!("\x18\x1bc\x1b[20l{COLOURS}");
        }
        // Leaves the alternate screen and every mode, then clears the screen.
        let mut out = format!(
            "\x18\x1b[?1049l\x1b[!p\x1b[?7h\x1b[?1l\x1b[20l\x1b[?1000l\x1b[?1006l\x1b]8;;\x1b\\{COLOURS}\x1b[3g"
        );
        for col in (8..self.state.size.cols()).step_by(8) {
            let _ = write!(out, "\x1b[{}G\x1bH", col + 1);
        }
        out.push_str("\x1b[H\x1b[2J");
        out
    }

    /// The rows from number `from` on, up to about `max` bytes. `open` says
    /// the row written before them goes on in the first.
    pub(super) fn rows(&self, from: u64, mut open: bool, max: usize) -> Rows {
        let history = &self.state.history;
        let first = from.max(history.start());
        let mut kept = history.read(first, max);
        if first + kept.len() as u64 >= history.end() {
            #[expect(clippy::cast_possible_truncation, reason = "at most ABOVE")]
            let skip = first.saturating_sub(history.end()) as usize;
            let mut size: usize = kept.iter().map(|k| k.bytes.len()).sum();
            let above = self.terminal.scrollback_len();
            for line in self
                .terminal
                .primary_screen()
                .all_lines()
                .take(above)
                .skip(skip)
            {
                if size >= max {
                    break;
                }
                let bytes = paint(line).into_bytes();
                size += bytes.len();
                kept.push(Kept {
                    bytes,
                    wrapped: line.is_wrapped(),
                    bare: bare(line),
                });
            }
        }
        let mut bytes = Vec::new();
        for line in &kept {
            if open && line.bare {
                // Only a character moves on to an erased row that goes on
                // from the one before.
                bytes.extend_from_slice(b" \r\x1b[X");
            }
            bytes.extend_from_slice(&line.bytes);
            open = line.wrapped;
            if !line.wrapped {
                bytes.extend_from_slice(b"\r\n");
            }
        }
        Rows {
            bytes,
            skipped: first - from.min(first),
            next: first + kept.len() as u64,
            open,
        }
    }

    /// Moves rows that were just written off the screen, whatever their
    /// number: from row `r` this scrolls exactly the `r` rows above it.
    pub(super) fn settle(&self, open: bool) -> String {
        let end = if open { "\r\n" } else { "" };
        let rows = usize::from(self.state.size.rows());
        format!("{end}{}", "\n".repeat(rows - 1))
    }

    #[cfg(test)]
    pub(super) fn terminal(&self) -> &Terminal {
        &self.terminal
    }

    /// For a test's terminal: nothing more comes to join the last glyph.
    #[cfg(test)]
    pub(super) fn finish(&mut self) {
        self.release();
    }

    /// What xterm.js does with a character that is cut off.
    #[cfg(test)]
    pub(super) fn drop_prefix(&mut self) {
        self.fed -= self.prefix.len() as u64;
        self.prefix.clear();
    }

    #[cfg(test)]
    pub(super) fn restored_modes(&self) -> String {
        let mut out = String::new();
        self.state.modes.restore(&mut out);
        out
    }

    #[cfg(test)]
    pub(super) fn history(&self) -> &History {
        &self.state.history
    }

    #[cfg(test)]
    pub(super) fn poison(&mut self) {
        self.poisoned = true;
    }
}

/// The length of the complete `CSI` sequence `text` starts with.
fn whole(text: &str) -> Option<usize> {
    let body = text.as_bytes().strip_prefix(b"\x1b[")?;
    let end = body.iter().position(|b| !(0x20..0x40).contains(b))?;
    (0x40..0x7f).contains(&body[end]).then_some(end + 3)
}

/// Whether `ch` starts a control sequence.
fn introduces(ch: char) -> bool {
    ch == '\x1b' || ('\u{80}'..='\u{9f}').contains(&ch)
}

#[cfg(test)]
mod tests {
    use super::super::testing::{Random, User, blank, size};
    use super::*;
    use tauminus_domain::agent_status::InputKind;

    /// Everything a new terminal is given, then what follows.
    fn attach(user: &mut User, model: &Model, from: Option<u64>, all: &[u8]) {
        let mut next = from.unwrap_or(0);
        // xterm.js drops a character that is cut off.
        user.0.drop_prefix();
        user.write(model.prepare(from.is_none()));
        let mut open = false;
        let mut wrote = false;
        while next < model.rows_end() {
            let rows = model.rows(next, open, 300);
            assert!(rows.next > next && rows.skipped == 0);
            user.write(&rows.bytes);
            (next, open, wrote) = (rows.next, rows.open, true);
        }
        if wrote {
            user.write(model.settle(open));
        }
        let screen = model.screen(0).unwrap();
        user.write(&screen.bytes);
        let offset = usize::try_from(screen.offset).unwrap();
        user.write(&all[offset..usize::try_from(model.fed()).unwrap()]);
    }

    #[test]
    fn a_terminal_that_attaches_anywhere_ends_up_the_same() {
        for seed in 1..=600_u64 {
            let mut random = Random::new(seed);
            let mut held = blank(20, 8);
            // One that saw everything, and one that left for a while.
            let (mut always, mut back) = (User(blank(20, 8)), User(blank(20, 8)));
            let mut all = Vec::new();
            for _ in 0..random.below(150) {
                all.extend_from_slice(random.piece().as_bytes());
            }
            let cut = random.below(all.len() + 1);
            back.write(&all[..cut]);
            let mut at = 0;
            while at < all.len() {
                let to = (at + random.below(40) + 1).min(all.len());
                held.feed(&all[at..to]);
                at = to;
            }
            always.write(&all);

            let mut fresh = User(blank(20, 8));
            fresh.write("rubbish \x1b[20h\x1b[?1049h\x1b[4;5rmore \x1b[");
            attach(&mut fresh, &held, None, &all);
            assert_eq!(
                fresh.screen(),
                always.screen(),
                "seed {seed}, fresh, {:?}",
                String::from_utf8_lossy(&all[all.len().saturating_sub(60)..])
            );

            let missed = held.missed(cut as u64).unwrap();
            attach(&mut back, &held, Some(missed), &all);
            assert_eq!(back.screen(), always.screen(), "seed {seed}, cut {cut}");

            for (user, how) in [(&fresh, "fresh"), (&back, "back")] {
                let (got, want) = (user.above(), always.above());
                let at = got.iter().zip(&want).take_while(|(a, b)| a == b).count();
                let near = |rows: &[String]| {
                    rows[at.saturating_sub(2).min(rows.len())..]
                        .iter()
                        .take(4)
                        .cloned()
                        .collect::<Vec<_>>()
                };
                assert!(
                    got == want,
                    "seed {seed}, cut {cut} (first {missed}), {how}, row {at} of {} and {}:\n{:#?}\n{:#?}",
                    got.len(),
                    want.len(),
                    near(&got),
                    near(&want)
                );
            }
        }
    }

    /// The user's terminal keeps far more rows, and the saved one among them.
    #[test]
    fn a_restored_cursor_is_where_the_users_terminal_has_it() {
        let mut model = blank(20, 8);
        model.feed(b"\x1b[5;4H\x1b7");
        model.feed("\r\n".repeat(200).as_bytes());
        model.feed(b"\x1b8\x1b[6n");
        assert_eq!(model.replies(), "\x1b[1;4R");
    }

    /// xterm.js counts no further once it is full, so the screen scrolls away
    /// under the saved cursor, before and after a resize or an update.
    #[test]
    fn a_full_scrollback_stays_full_over_a_resize_and_an_update() {
        let mut all = "\r\n".repeat(10_100).into_bytes();
        let mut model = blank(20, 8);
        model.feed(&all);
        let move_on = b"\x1b[5;4H\x1b7\x1b[8;1H\r\n\r\n\r\n\x1b8\x1b[6n";
        for wide in [20, 24] {
            model.resize(TerminalSize::new(wide, 8).unwrap());
            model = handed_over(&model, &all, all.len() as u64);
            all.extend_from_slice(move_on);
            model.feed(move_on);
            assert_eq!(model.replies(), "\x1b[5;4R", "{wide} columns");
        }
    }

    /// What the next release makes of `model`.
    fn handed_over(model: &Model, all: &[u8], oldest: u64) -> Model {
        let saved = model.save(oldest).unwrap();
        let end = usize::try_from(model.fed()).unwrap();
        let output = |from: u64| Some(all[usize::try_from(from).unwrap()..end].to_vec());
        Model::load(saved, model.size(), model.profile(), output).unwrap()
    }

    #[test]
    fn the_next_release_goes_on_where_this_one_stopped() {
        let mut resized = 0;
        for seed in 1..=1500_u64 {
            let mut random = Random::new(seed);
            let mut model = blank(20, 8);
            let mut all = Vec::new();
            for _ in 0..random.below(250) {
                all.extend_from_slice(random.piece().as_bytes());
            }
            // Anywhere, also inside a sequence or a character.
            let cut = random.below(all.len() + 1);
            let early = random.below(cut + 1);
            model.feed(&all[..early]);
            if random.below(3) == 0 {
                model.resize(size(20, 11));
            }
            model.feed(&all[early..cut]);
            let _ = model.replies();
            // Only a sequence can be longer than the output that is kept.
            let long = model.held.is_empty() && random.below(2) == 0;
            let oldest = if long { cut as u64 } else { 0 };
            let mut next = handed_over(&model, &all, oldest);
            let context = |what: &str| format!("seed {seed}, cut {cut}, {what}");
            assert_eq!(next.clears(), model.clears(), "{}", context("clears"));
            assert_eq!(next.rows_end(), model.rows_end(), "{}", context("rows"));
            for offset in 0..=cut as u64 {
                let missed = (next.missed(offset), model.missed(offset));
                assert_eq!(missed.0, missed.1, "{}", context("missed"));
            }
            assert_eq!(next.replies(), "", "{}", context("old questions"));
            // The rest comes, with a question, and windows of other sizes. A
            // wide character that did not fit at the end of a row leaves a gap
            // there, which a painted row keeps when the width changes.
            let text = String::from_utf8_lossy(&all);
            let narrow = !text.contains(['\u{4e2d}', '\u{1f600}']);
            let sizes = [
                None,
                Some(size(20, 6)),
                narrow.then(|| size(13, 9)),
                narrow.then(|| size(31, 9)),
            ];
            resized += usize::from(narrow);
            let part = (all.len() - cut) / sizes.len();
            for (step, to) in sizes.into_iter().enumerate() {
                let from = cut + step * part;
                for model in [&mut model, &mut next] {
                    if let Some(size) = to {
                        model.resize(size);
                    }
                    model.feed(&all[from..from + part]);
                    model.feed(b"\x1b[6n\x1b[?25$p\x18");
                }
                let context = context(&format!("step {step}"));
                assert_eq!(next.replies(), model.replies(), "{context}");
                assert_eq!(next.rows_end(), model.rows_end(), "{context}");
            }
            let (mut next, mut model) = (User(next), User(model));
            assert_eq!(next.screen(), model.screen(), "{}", context("screen"));
            assert_eq!(next.lines(), model.lines(), "{}", context("scrollback"));
        }
        assert!(resized > 100, "{resized}");
    }

    /// More rounds with `TAUMINUS_ROUNDS`.
    #[test]
    fn nothing_a_program_writes_stops_the_model() {
        let rounds = std::env::var("TAUMINUS_ROUNDS").map_or(400, |n| n.parse().unwrap());
        for seed in 1..=rounds {
            let mut random = Random::new(seed);
            let mut model = blank(20, 8);
            let mut all = Vec::new();
            for _ in 0..random.below(120) {
                match random.below(8) {
                    0 => {
                        let (cols, rows) = (random.below(90) + 1, random.below(40) + 1);
                        let side = |n| u16::try_from(n).unwrap();
                        model.resize(size(side(cols), side(rows)));
                    }
                    kind => {
                        let bytes = match kind {
                            1..=3 => random.piece().into_bytes(),
                            _ => random.rubbish(),
                        };
                        model.feed(&bytes);
                        all.extend_from_slice(&bytes);
                    }
                }
            }
            assert!(model.sees(), "seed {seed}");
            let mut replies = model.replies();
            replies.retain(|c| c == '\n');
            assert_eq!(replies, "", "seed {seed}: a reply that is a command");
            // A new terminal and the next release can both have it.
            let mut fresh = User(blank(20, 8));
            fresh.resize(model.size());
            fresh.write(model.prepare(true));
            let rows = model.rows(0, false, usize::MAX);
            fresh.write(&rows.bytes);
            if rows.next > 0 {
                fresh.write(model.settle(rows.open));
            }
            let screen = model.screen(0).unwrap();
            fresh.write(&screen.bytes);
            fresh.write(&all[usize::try_from(screen.offset).unwrap()..]);
            let mut next = User(handed_over(&model, &all, 0));
            // Out of every sequence, and the same from there on.
            let mut model = User(model);
            for user in [&mut next, &mut model, &mut fresh] {
                user.write("\x18\x1b[m\x1b[4;1Hafter\r\n");
            }
            assert_eq!(next.screen(), model.screen(), "seed {seed}, next");
            assert_eq!(fresh.screen().1, model.screen().1, "seed {seed}, fresh");
        }
    }

    #[test]
    fn a_model_that_was_cut_is_not_taken() {
        let mut model = blank(20, 8);
        model.feed("line\r\n".repeat(200).as_bytes());
        let good = model.save(0).unwrap();
        let load = |saved: Saved, more: &[u8]| {
            let more = more.to_vec();
            Model::load(saved, size(20, 8), Profile::default(), |_| Some(more)).is_some()
        };
        assert!(load(good.clone(), b""));
        assert!(!load(good.clone(), b"x"), "more output than it says");
        let mut cut = good.clone();
        cut.text.pop();
        assert!(!load(cut, b""));
        let mut half = good;
        half.paint.extend_from_slice(b"\xe4\xb8");
        assert!(!load(half, b""));
    }

    #[test]
    fn an_unfinished_end_comes_again_as_output() {
        for (output, offset) in [
            ("ab", 1),
            ("abe\u{301}", 2),
            ("ab\r\n", 4),
            ("ab\x1b[3", 2),
            ("ab\x1b]0;tit", 2),
            ("ab\r\x1b[31m", 8),
        ] {
            let mut model = blank(20, 8);
            model.feed(output.as_bytes());
            assert_eq!(model.screen(0).unwrap().offset, offset, "{output:?}");
        }
        // Half a character after a control, which nothing holds back.
        let mut half = blank(20, 8);
        half.feed(b"\r\xe4\xb8");
        assert_eq!(half.screen(0).unwrap().offset, 1);
        half.feed(b"\xad");
        assert_eq!(half.held, "\u{4e2d}");
        // Bytes that are never a character are each replaced once.
        half.feed(b"\xff\xe4\xb8x");
        half.release();
        let row = half.terminal().screen().line(0).unwrap().text();
        assert_eq!(row.trim_end(), "\u{4e2d}\u{fffd}\u{fffd}x");
    }

    #[test]
    fn a_sequence_older_than_the_ring_goes_with_the_screen() {
        let mut model = blank(20, 8);
        model.feed(b"ab\x1b]0;tit");
        let screen = model.screen(5).unwrap();
        assert_eq!(screen.offset, model.fed());
        let mut user = User(blank(20, 8));
        user.write(&screen.bytes);
        user.write("le\x07!");
        let (rows, _, private) = user.screen();
        assert_eq!(
            (rows[0].trim_end(), private.contains("title")),
            ("ab!", true)
        );
        // A line feed inside a sequence already took effect.
        model.feed(b"\x07\x1b[1\n");
        assert_eq!(model.screen(0).unwrap().offset, model.fed());
    }

    #[test]
    fn resizes_keep_the_scrollback_and_make_a_reader_start_over() {
        let mut model = blank(20, 4);
        for n in 0..1000 {
            model.feed(format!("line {n}\r\n").as_bytes());
        }
        let before = model.fed();
        assert_eq!(model.rows_end(), 997);
        model.resize(size(20, 10));
        assert_eq!(model.rows_end(), 991);
        assert_eq!(model.missed(before), None);
        model.feed(b"more\r\n");
        assert_eq!(model.missed(before + 1), Some(991));
        assert_eq!(model.rows_end(), 992);
        // Far too large for whole cells, then back.
        model.resize(size(2000, 2000));
        model.feed(b"wide\r\n");
        assert!(model.screen(0).is_some());
        model.resize(size(20, 4));
        let mut user = User(blank(20, 4));
        let all = vec![b' '; usize::try_from(model.fed()).unwrap()];
        attach(&mut user, &model, None, &all);
        let lines = user.lines();
        assert!(lines[0].contains("line 0"), "{}", lines[0]);
        assert!(lines.iter().any(|l| l.contains("wide")));
        assert!(lines.iter().any(|l| l.contains("line 999")));
    }

    #[test]
    fn clearing_the_scrollback_forgets_it() {
        for clear in ["\x1b[3J", "\x1bc"] {
            let mut model = blank(20, 4);
            model.feed("line\r\n".repeat(600).as_bytes());
            let clears = model.clears();
            model.feed(b"\x1b[?1049h\x1b[3J\x1b[?1049l");
            assert!(model.rows_end() > 500 && model.clears() == clears);
            model.feed(clear.as_bytes());
            assert_eq!(
                (model.rows_end(), model.clears()),
                (0, clears + 1),
                "{clear:?}"
            );
        }
    }

    #[test]
    fn replies_stop_at_their_bound_and_are_whole() {
        let mut model = blank(20, 4);
        model.feed("\x1b[6n".repeat(5000).as_bytes());
        let replies = model.replies();
        assert!(replies.len() <= REPLIES && replies.len() > REPLIES - 10);
        assert!(replies.ends_with("\x1b[1;1R"));
        assert_eq!(model.replies(), "");
        // The cursor is where the text before the query left it.
        model.feed("\u{4e2d}x\x1b[6n".as_bytes());
        assert_eq!(model.replies(), "\x1b[1;4R");
    }

    const ANSWER: &str =
        "\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\";

    /// The records a terminal that reads OSC 7501 takes from `text`.
    fn taken(text: &str) -> StatusRecords {
        let mut records = StatusRecords::default();
        for signal in OscScanner::new().feed(text.as_bytes()) {
            if let OscSignal::Status(report) = signal {
                records.apply(report, HostTime(0));
            }
        }
        records
    }

    #[test]
    fn a_status_query_is_answered_once_for_a_piece_of_output() {
        let mut model = blank(20, 4);
        model.feed(b"\x1b]7501;?\x1b\\text\x1b]7501;?\x07");
        assert_eq!(model.replies(), ANSWER);
        // Cut in two: one answer.
        model.feed(b"\x1b]75");
        assert_eq!(model.replies(), "");
        model.feed(b"01;?\x07");
        assert_eq!(model.replies(), ANSWER);
        // In the query's place among the other replies.
        let mut model = blank(20, 4);
        model.feed(b"ab\x1b]7501;?\x07cd\x1b[6n");
        assert_eq!(model.replies(), format!("{ANSWER}\x1b[1;5R"));
        model.feed(b"\x1b[6n\x1b]7501;?\x07");
        assert_eq!(model.replies(), format!("\x1b[1;5R{ANSWER}"));
    }

    #[test]
    fn a_query_in_replayed_output_is_not_answered_again() {
        let all = b"ab\x1b]7501;?\x07\x1b]75";
        let mut model = blank(20, 4);
        model.feed(all);
        let _ = model.replies();
        let saved = model.save(0).unwrap();
        let output = |from| Some(all[usize::try_from(from).unwrap()..].to_vec());
        let mut back = Model::load(saved, model.size(), model.profile(), output).unwrap();
        assert_eq!(back.replies(), "");
        // What was half read of the next one is still there.
        back.feed(b"01;?\x07");
        assert_eq!(back.replies(), ANSWER);
    }

    #[test]
    fn the_screen_ends_with_the_status_records() {
        let mut model = blank(20, 4);
        model.feed(b"\x1b]133;D;0\x07text");
        assert!(!model.screen(0).unwrap().bytes.contains("7501"));
        // Longer than the 1,024 bytes `avt` keeps of an OSC.
        let root = format!(
            "\x1b]7501;state=blocked:app=codex:kind=question:msg={}\x07",
            "QUFB".repeat(600)
        );
        model.feed(root.as_bytes());
        model.feed(b"\x1b]7501;state=blocked:app=codex:kind=permission:id=w\x07");
        let screen = model.screen(0).unwrap().bytes;
        assert!(!screen.contains("7501;?"), "a picture asks nothing");
        let mut records = taken(&screen);
        assert_eq!(
            records.effective(),
            Some(StatusState::Blocked(Some(InputKind::Permission)))
        );
        let child = StatusReport {
            state: StatusState::Clear,
            question: None,
            app: None,
            id: Some("w".into()),
        };
        records.apply(child, HostTime(0));
        assert_eq!(
            records.effective(),
            Some(StatusState::Blocked(Some(InputKind::Question)))
        );
        // Back at the prompt the program's status is gone, and said to be.
        model.feed(b"\x1b]133;A\x07");
        let screen = model.screen(0).unwrap().bytes;
        assert!(screen.contains("\x1b]7501;state=clear\x1b\\"));
        assert_eq!(taken(&screen).effective(), None);
    }

    /// A program that asks and never reads gets whole answers, up to the
    /// bound of the replies.
    #[test]
    fn answers_nobody_reads_stay_within_the_replies() {
        let mut model = blank(20, 4);
        for _ in 0..200 {
            model.feed(b"\x1b]7501;?\x07");
        }
        let replies = model.replies();
        assert_eq!(replies.len(), ANSWER.len() * (REPLIES / ANSWER.len()));
        assert_eq!(replies.matches(ANSWER).count(), REPLIES / ANSWER.len());
    }
}
