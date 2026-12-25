// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Materialize both terminal buffers, including parser state, for a late view.
//! Short sessions retain their ordered input until a checkpoint is needed.

use super::shell::{ShellState, ShellTracker};
use super::{RECENT_OUTPUT, SessionError};
use std::{fmt, sync::Arc, time::Instant};
use tauminus_domain::TerminalSize;
use tokio::sync::broadcast;

// Reserve space for both buffers, including the rows of a tall, narrow grid.
// A resize may expand columns before discarding rows.
const MODEL_BUDGET: usize = 8 * 1024 * 1024;
// Above this a grid keeps packed rows, which for ordinary screens take far
// less than a cell each.
const DENSE_BUDGET: usize = 4 * 1024 * 1024;

fn fits_dense(cols: u16, rows: u16) -> bool {
    let row = usize::from(cols) * size_of::<avt::Cell>() + size_of::<avt::Line>();
    2 * usize::from(rows) * row <= DENSE_BUDGET
}

/// Rows the model keeps above the screen: a taller window shows them again, as
/// the view's terminal does, instead of empty rows below.
const ABOVE: usize = 64;
const ABOVE_BYTES: usize = 1024 * 1024;

fn above(size: TerminalSize) -> usize {
    if fits_dense(size.cols(), size.rows()) {
        (ABOVE_BYTES / (usize::from(size.cols()) * size_of::<avt::Cell>())).min(ABOVE)
    } else {
        0
    }
}

/// The end of `rows` that fills what the model keeps above a screen of `size`.
/// It is found by the line feeds, of which the last screen of them only moves
/// the rows away.
fn last_rows(rows: &[u8], size: TerminalSize) -> &[u8] {
    let feeds = above(size) + usize::from(size.rows());
    let mut ends = rows.iter().enumerate().rev().filter(|&(_, &b)| b == b'\n');
    ends.nth(feeds).map_or(rows, |(at, _)| &rows[at + 1..])
}

// Reserve space for the old/new row deques during streaming reflow and for
// the two writable rows and row-sized scratch. Packed spans and their headers
// in both buffers share the remainder.
const MAX_SIDE: usize = TerminalSize::MAX_DIMENSION as usize;
const PACKED_BYTES: usize =
    MODEL_BUDGET - 8 * MAX_SIDE * size_of::<avt::Line>() - 8 * MAX_SIDE * size_of::<avt::Cell>();

/// Ordered host screen state at one boundary in the live stream.
#[derive(Clone, Debug)]
pub struct ScreenSnapshot {
    pub size: TerminalSize,
    pub contents: String,
    /// A Unicode scalar split between this checkpoint and the live stream.
    pub utf8_prefix: Vec<u8>,
    /// What scrolled off above it, where that is known.
    pub above: Option<ScreenAbove>,
}

/// Scrollback, as what a terminal reads before the screen itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScreenAbove {
    /// It is all there is. Otherwise it goes on from what the view has.
    pub fresh: bool,
    pub rows: String,
    /// Set when the view missed nothing: this only adds the scrollback to
    /// what it shows. Then it says where the shell's marks are now.
    pub shell: Option<ShellState>,
}

/// A picture that is not whole yet.
struct Painting {
    /// It replaces everything.
    fresh: bool,
    rows: Vec<u8>,
    /// How much of `rows` prepares the terminal for them.
    first: usize,
    screen: Vec<u8>,
}

impl ScreenAbove {
    fn new(fresh: bool, rows: Vec<u8>, shell: Option<ShellState>) -> Self {
        let mut rows = String::from_utf8(rows)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned());
        if !rows.is_empty() {
            rows.push_str(DRAW);
        }
        if !fresh {
            rows.push_str(PLAIN);
        }
        Self { fresh, rows, shell }
    }
}

/// The modes a checkpoint only ever sets, for a terminal that was not reset
/// before it. What writes the rows resets the others.
const PLAIN: &str = "\x1b[?45;1004;2004l\x1b>\x1b[0 q";
/// Has a view keep what it draws until the screen is there: thousands of rows
/// would run through it otherwise.
const HOLD: &[u8] = b"\x1b[?2026h";
/// What moved the rows off the screen left the cursor at the bottom, and the
/// screen that follows is written from the top.
const DRAW: &str = "\x1b[H\x1b[?2026l";

impl ScreenSnapshot {
    /// Maximum serialized paint accepted by the watch transport.
    pub const MAX_BYTES: usize = 64 * 1024 * 1024;
}

/// Frames following the checkpoint, in the same order as the PTY.
#[derive(Clone, Debug)]
pub enum ScreenFrame {
    Bytes(Arc<[u8]>),
    Grid(TerminalSize),
}

pub(super) struct ScreenHistory {
    initial: TerminalSize,
    size: TerminalSize,
    /// Each with when it came and whether a line had been sent before it.
    journal: Vec<(ScreenFrame, Instant, bool)>,
    bytes: usize,
    shell: ShellTracker,
    /// No line was sent to the session yet.
    untouched: bool,
    emulator: Option<avt::Terminal>,
    prefix: Vec<u8>,
    // The next live scalar may combine with this glyph. Replay it after the
    // dump's cursor and mode restoration so xterm retains its join state.
    last_glyph: String,
    /// The rows of the last repaint, until a view has them or there is newer
    /// output.
    above: Option<Vec<u8>>,
    painting: Option<Painting>,
    /// Something was shown that a later view has not seen.
    begun: bool,
    live: Option<broadcast::Sender<ScreenFrame>>,
}

impl fmt::Debug for ScreenHistory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ScreenHistory")
            .field("size", &self.size)
            .finish_non_exhaustive()
    }
}

impl Default for ScreenHistory {
    fn default() -> Self {
        Self::new(TerminalSize::default())
    }
}

impl ScreenHistory {
    pub(super) fn new(size: TerminalSize) -> Self {
        Self {
            initial: size,
            size,
            journal: Vec::new(),
            bytes: 0,
            shell: ShellTracker::new(),
            untouched: true,
            emulator: None,
            prefix: Vec::new(),
            last_glyph: String::new(),
            above: None,
            painting: None,
            begun: false,
            live: None,
        }
    }

    fn materialize(&mut self) {
        if self.emulator.is_some() {
            return;
        }
        let cols = self.initial.cols();
        let rows = self.initial.rows();
        let mut emulator = if fits_dense(cols, rows) {
            let above = Some(above(self.initial));
            avt::Terminal::with_scrollback(usize::from(cols), usize::from(rows), above)
        } else {
            avt::Terminal::packed_screen_model(usize::from(cols), usize::from(rows), PACKED_BYTES)
        }
        .expect("TerminalSize guarantees nonzero dimensions");
        // The view's terminal erases the screen in place, too.
        emulator.keep_erased_screen(false);
        // And has more rows above it than this one.
        emulator.count_scrollback(tauminus_domain::hold::SCROLLBACK);
        for (frame, came, untouched) in std::mem::take(&mut self.journal) {
            match frame {
                ScreenFrame::Grid(grid) => {
                    emulator.feed(self.last_glyph.as_str());
                    self.last_glyph.clear();
                    emulator.resize(usize::from(grid.cols()), usize::from(grid.rows()));
                    emulator.set_scrollback_limit(above(grid));
                }
                ScreenFrame::Bytes(data) => {
                    Feed {
                        emulator: &mut emulator,
                        pending: &mut self.last_glyph,
                        prefix: &mut self.prefix,
                        shell: &mut self.shell,
                    }
                    .bytes(&data, came, untouched);
                }
            }
        }
        self.emulator = Some(emulator);
        self.bytes = 0;
    }

    /// A line was sent to the session before the output from here on.
    pub(super) fn line_sent(&mut self) {
        self.untouched = false;
    }

    pub(super) fn output(&mut self, bytes: &[u8]) {
        self.begun = true;
        self.above = None;
        if self.bytes.saturating_add(bytes.len()) > 64 * 1024 || self.journal.len() >= 256 {
            self.materialize();
        }
        let frame = if self.emulator.is_none() || self.has_listeners() {
            Some(ScreenFrame::Bytes(Arc::from(bytes)))
        } else {
            None
        };
        if let Some(emulator) = &mut self.emulator {
            Feed {
                emulator,
                pending: &mut self.last_glyph,
                prefix: &mut self.prefix,
                shell: &mut self.shell,
            }
            .bytes(bytes, Instant::now(), self.untouched);
        } else if let Some(frame) = &frame {
            self.journal
                .push((frame.clone(), Instant::now(), self.untouched));
            self.bytes += bytes.len();
        }
        if let (Some(live), Some(frame)) = (&self.live, frame) {
            let _ = live.send(frame);
        }
    }

    pub(super) fn resize(&mut self, size: TerminalSize) {
        if size != self.size {
            // Those rows are cut for the old width.
            self.above = None;
        }
        // Apply every prior byte and grid before converting the existing
        // buffers. This also preserves an escape sequence split by the resize.
        if !self.fits_both_buffers(size) {
            self.materialize();
            let emulator = self.emulator.as_mut().unwrap();
            emulator.set_scrollback_limit(0);
            // Those rows go with the next that is read.
            emulator.feed("");
            emulator.limit_cells(PACKED_BYTES);
        }
        self.size = size;
        if self.journal.len() >= 256 {
            self.materialize();
        }
        let frame = ScreenFrame::Grid(size);
        if let Some(emulator) = &mut self.emulator {
            emulator.feed(self.last_glyph.as_str());
            self.last_glyph.clear();
            emulator.resize(usize::from(size.cols()), usize::from(size.rows()));
            if fits_dense(size.cols(), size.rows()) {
                emulator.restore_dense_rows();
            }
            emulator.set_scrollback_limit(above(size));
        } else {
            self.journal.push((frame.clone(), Instant::now(), false));
        }
        if let Some(live) = &self.live {
            let _ = live.send(frame);
        }
    }

    pub(super) fn fits_both_buffers(&self, size: TerminalSize) -> bool {
        fits_dense(
            self.size.cols().max(size.cols()),
            self.size.rows().max(size.rows()),
        )
    }

    pub(super) fn available(&self) -> bool {
        self.emulator
            .as_ref()
            .is_none_or(avt::Terminal::checkpoint_available)
    }

    pub(super) fn can_recover(&mut self) -> bool {
        self.materialize();
        self.available()
    }

    pub(super) fn can_buffer_desktop(&mut self) -> bool {
        // A sparse viewport can outgrow the packed cell budget as it fills.
        // Preserve lossless desktop delivery while that bound is necessary.
        self.fits_both_buffers(self.size)
            && self.can_recover()
            && self
                .emulator
                .as_ref()
                .is_some_and(|terminal| !terminal.uses_packed_rows())
    }

    pub(super) fn has_listeners(&self) -> bool {
        self.live
            .as_ref()
            .is_some_and(|sender| sender.receiver_count() != 0)
    }

    pub(super) fn snapshot(&mut self) -> Result<ScreenSnapshot, SessionError> {
        self.materialize();
        let emulator = self
            .emulator
            .as_ref()
            .filter(|emulator| emulator.checkpoint_available())
            .ok_or(SessionError::ScreenCheckpointUnavailable)?;
        let mut contents = emulator
            .dump_with_limit(ScreenSnapshot::MAX_BYTES - self.last_glyph.len())
            .ok_or(SessionError::ScreenCheckpointUnavailable)?;
        contents.push_str(&self.last_glyph);
        Ok(ScreenSnapshot {
            size: self.size,
            contents,
            utf8_prefix: self.prefix.clone(),
            above: None,
        })
    }

    /// What follows paints what was there before.
    pub(super) fn start_repaint(&mut self, fresh: bool) {
        self.above = None;
        self.painting = Some(Painting {
            fresh,
            rows: Vec::new(),
            first: 0,
            screen: Vec::new(),
        });
    }

    pub(super) fn paint_row(&mut self, bytes: &[u8]) {
        let Some(painting) = &mut self.painting else {
            return;
        };
        // The first piece resets the terminal, and that mode with it.
        let first = painting.rows.is_empty();
        painting.rows.extend_from_slice(bytes);
        if first {
            painting.first = bytes.len();
            painting.rows.extend_from_slice(HOLD);
        }
        if !painting.fresh {
            self.output(bytes);
        }
    }

    pub(super) fn paint_screen(&mut self, bytes: &[u8]) {
        match &mut self.painting {
            Some(painting) if painting.fresh => painting.screen.extend_from_slice(bytes),
            _ => self.output(bytes),
        }
    }

    /// The screen of the picture that is whole now, with its rows. `same`: the
    /// model here had all of it and keeps what it knows. Without a view that
    /// is `watched` the rows wait for the first to come.
    pub(super) fn end_repaint(
        &mut self,
        same: bool,
        watched: bool,
    ) -> Result<ScreenSnapshot, SessionError> {
        let Some(painting) = self.painting.take() else {
            return self.snapshot();
        };
        let Painting {
            fresh,
            rows,
            first,
            screen,
        } = painting;
        let same = fresh && same && self.can_recover();
        if fresh && !same {
            // Everything, the scrollback too. The model keeps little of it, so
            // it needs only the end of that.
            self.output(b"\x1bc\x1b[3J");
            let (start, rest) = rows.split_at(first);
            let rest = rest.strip_prefix(HOLD).unwrap_or(rest);
            let rest = if self.has_listeners() {
                rest
            } else {
                last_rows(rest, self.size)
            };
            for bytes in start
                .chunks(RECENT_OUTPUT)
                .chain(rest.chunks(RECENT_OUTPUT))
                .chain(screen.chunks(RECENT_OUTPUT))
            {
                self.output(bytes);
            }
        }
        let mut snapshot = self.snapshot()?;
        if watched || !fresh {
            // For a later view the rows of a loss alone are not everything.
            let shell = same.then(|| self.shell());
            snapshot.above = Some(ScreenAbove::new(fresh, rows, shell));
        } else {
            // It may wait there for as long as the app runs.
            let mut rows = rows;
            rows.shrink_to_fit();
            self.above = Some(rows);
        }
        Ok(snapshot)
    }

    /// For a view that starts. It takes the rows along: whoever comes later
    /// asks for them again, unless the session has `ended` and nobody is left
    /// to ask.
    pub(super) fn snapshot_with_above(
        &mut self,
        ended: bool,
    ) -> Result<ScreenSnapshot, SessionError> {
        let mut snapshot = self.snapshot()?;
        let rows = if ended {
            self.above.clone()
        } else {
            self.above.take()
        };
        snapshot.above = rows.map(|rows| ScreenAbove::new(true, rows, None));
        Ok(snapshot)
    }

    /// A view that starts now misses rows nothing here has.
    pub(super) fn lacks_rows(&self) -> bool {
        self.begun && self.above.is_none()
    }

    /// The history of a session that ended, taken from its last owner. Those
    /// who listened to it hear that it is over.
    pub(super) fn take(&mut self) -> Self {
        let mut ended = std::mem::take(self);
        ended.live = None;
        ended
    }

    pub(super) fn size(&self) -> TerminalSize {
        self.size
    }

    /// What the output so far said beyond the screen.
    pub(super) fn shell(&mut self) -> ShellState {
        self.materialize();
        self.emulator
            .as_ref()
            .map(|emulator| self.shell.state(emulator))
            .unwrap_or_default()
    }

    pub(super) fn subscribe(
        &mut self,
    ) -> Result<(ScreenSnapshot, broadcast::Receiver<ScreenFrame>), SessionError> {
        let snapshot = self.snapshot()?;
        let live = self
            .live
            .get_or_insert_with(|| broadcast::channel(64).0)
            .subscribe();
        Ok((snapshot, live))
    }
}

/// The model and what it carries between chunks, borrowed for one chunk.
struct Feed<'a> {
    emulator: &'a mut avt::Terminal,
    pending: &'a mut String,
    prefix: &'a mut Vec<u8>,
    shell: &'a mut ShellTracker,
}

impl Feed<'_> {
    /// Feeds one chunk, stopping at the end of each command mark to note
    /// where the cursor is then. O(n).
    fn bytes(&mut self, bytes: &[u8], came: Instant, untouched: bool) {
        let mut start = 0;
        for (end, mark) in self.shell.scan(bytes) {
            self.decode(&bytes[start..end]);
            start = end;
            // The glyph held back is before the cursor the mark is at.
            self.flush();
            self.shell.mark(mark, self.emulator, came, untouched);
        }
        self.decode(&bytes[start..]);
    }

    fn feed(&mut self, text: &str) {
        self.emulator.feed_with(text, self.shell.heard());
    }

    fn flush(&mut self) {
        self.emulator
            .feed_with(self.pending.as_str(), self.shell.heard());
        self.pending.clear();
    }

    fn text(&mut self, text: &str) {
        if let Some((at, ch)) = text.char_indices().rfind(|&(_, ch)| !avt::is_combining(ch)) {
            self.flush();
            self.feed(&text[..at]);
            // A CSI final byte can change whether recovery is possible. Apply control
            // sequences at this output boundary; only a printed glyph needs replay.
            if self.emulator.parser_in_ground_state() && !ch.is_control() {
                self.pending.push_str(&text[at..]);
            } else {
                self.feed(&text[at..]);
            }
        } else {
            self.pending.push_str(text);
        }
        // Overflow is recorded by the emulator. Never accumulate an unbounded
        // string of combining marks across PTY reads.
        if self.pending.len() > 9 && self.pending.chars().count() > 9 {
            self.flush();
        }
    }

    fn decode(&mut self, bytes: &[u8]) {
        let joined;
        let mut rest = if self.prefix.is_empty() {
            bytes
        } else {
            joined = [self.prefix.as_slice(), bytes].concat();
            self.prefix.clear();
            &joined
        };
        while !rest.is_empty() {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    self.text(text);
                    return;
                }
                Err(error) => {
                    let (valid, remaining) = rest.split_at(error.valid_up_to());
                    self.text(std::str::from_utf8(valid).expect("validated UTF-8 prefix"));
                    if let Some(length) = error.error_len() {
                        self.text("\u{fffd}");
                        rest = &remaining[length..];
                    } else {
                        self.prefix.extend_from_slice(remaining);
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `base`, seven fixed marks, then `eighth` and `ninth`: nine marks, so
    /// the last two leave the cell's inline slots.
    fn nine_marks(base: char, eighth: char, ninth: char) -> String {
        let mut cluster = String::from(base);
        cluster.extend(('\u{300}'..='\u{306}').chain([eighth, ninth]));
        cluster
    }

    fn assert_recovers(history: &mut ScreenHistory, cluster: &str) {
        history.output(format!("{cluster}!").as_bytes());
        let checkpoint = history.snapshot().unwrap();
        let mut restored = avt::Terminal::new(80, 24).unwrap();
        restored.feed(checkpoint.contents.as_str());
        let line = restored.screen().line(0).unwrap();
        assert_eq!(line.cell_at(0).chars().collect::<String>(), cluster);
        assert_eq!(line.cell_at(1).char(), '!');
        assert_eq!(restored.cursor().position(), Some((2, 0)));
    }

    #[test]
    fn a_session_that_fills_its_mark_store_leaves_other_sessions_recoverable() {
        // 112 distinct eighth marks by 64 distinct ninth marks, all on screen
        // at once, need more nodes than one terminal may hold.
        let mut busy = ScreenHistory::new(TerminalSize::new(80, 120).unwrap());
        for eighth in '\u{300}'..='\u{36f}' {
            let row: String = ('\u{300}'..='\u{33f}')
                .map(|ninth| nine_marks('x', eighth, ninth))
                .collect();
            busy.output(format!("{row}\r\n").as_bytes());
        }
        assert!(matches!(
            busy.snapshot(),
            Err(SessionError::ScreenCheckpointUnavailable)
        ));

        // The same marks scrolling past a small screen leave no trace in it.
        let mut scrolling = ScreenHistory::default();
        for eighth in '\u{300}'..='\u{36f}' {
            for ninth in '\u{300}'..='\u{33f}' {
                scrolling.output(format!("{}\r\n", nine_marks('x', eighth, ninth)).as_bytes());
            }
        }
        assert!(scrolling.snapshot().is_ok());

        // A second session, while the first is still open, keeps an unseen
        // nine-mark cluster and its checkpoint.
        let mut second = ScreenHistory::default();
        assert_recovers(&mut second, &nine_marks('y', '\u{20d0}', '\u{20d1}'));

        // Closing the first session frees its marks for the next one.
        drop(busy);
        let mut third = ScreenHistory::default();
        assert_recovers(&mut third, &nine_marks('z', '\u{20d2}', '\u{20d3}'));
    }

    #[test]
    fn combining_cells_survive_a_checkpoint_and_the_following_write() {
        let mut history = ScreenHistory::default();
        history.output("e\u{301}P\x1b[?1049h\x1b[H界".as_bytes());
        history.snapshot().unwrap();
        history.output(&[0xcc]);
        history.output(&[0x81]);
        let (checkpoint, mut live) = history.subscribe().unwrap();
        let xterm_fixture: String = serde_json::from_str(include_str!(
            "../../../../ci/fixtures/terminal/combining-checkpoint.json"
        ))
        .unwrap();
        assert_eq!(checkpoint.contents, xterm_fixture);
        let mut restored = avt::Terminal::new(80, 24).unwrap();
        restored.feed(checkpoint.contents.as_str());
        history.output("X\u{300}Z".as_bytes());
        let ScreenFrame::Bytes(bytes) = live.try_recv().unwrap() else {
            panic!("expected output")
        };
        restored.feed(std::str::from_utf8(&bytes).unwrap());
        assert_eq!(restored.cursor().position(), Some((4, 0)));
        assert!(
            restored
                .screen()
                .line(0)
                .unwrap()
                .text()
                .starts_with("界\u{301}X\u{300}Z")
        );
        restored.feed("\x1b[?1049l!");
        assert!(
            restored
                .screen()
                .line(0)
                .unwrap()
                .text()
                .starts_with("e\u{301}P!")
        );
        assert_eq!(restored.cursor().position(), Some((3, 0)));
    }

    #[test]
    fn recovered_input_modes_match_the_xterm_fixture_even_at_a_split_decset() {
        #[derive(serde::Deserialize)]
        struct Fixture {
            output: String,
            checkpoint: String,
        }
        let fixture: Fixture = serde_json::from_str(include_str!(
            "../../../../ci/fixtures/terminal/input-modes-checkpoint.json"
        ))
        .unwrap();
        let mut history = ScreenHistory::default();
        for b in fixture.output.bytes() {
            history.output(&[b]);
        }
        let (checkpoint, mut live) = history.subscribe().unwrap();
        assert_eq!(checkpoint.contents, fixture.checkpoint);
        history.output(b"\x08!");
        assert!(matches!(live.try_recv(), Ok(ScreenFrame::Bytes(bytes)) if &*bytes == b"\x08!"));
        history.output(b"\x1b[?9;1016;1004;2004l");
        let reset = history.snapshot().unwrap();
        assert!(!reset.contents.contains("\x1b[?"));
    }

    #[test]
    fn split_reverse_wrap_mode_restores_the_edit_and_respects_other_checkpoint_limits() {
        let mut history = ScreenHistory::new(TerminalSize::new(6, 4).unwrap());
        for byte in b"\x1b[?45habcdefG\r" {
            history.output(&[*byte]);
        }
        assert!(history.can_recover());
        let (_, mut live) = history.subscribe().unwrap();
        history.output(b"\x08!");
        assert!(matches!(live.try_recv(), Ok(ScreenFrame::Bytes(data)) if &*data == b"\x08!"));
        let screen = history.snapshot().unwrap();
        let mut restored = avt::Terminal::new(6, 4).unwrap();
        restored.feed(screen.contents.as_str());
        assert_eq!(restored.screen().line(0).unwrap().text(), "abcde!");
        assert_eq!(restored.cursor().position(), Some((6, 0)));
        let marks = "\u{301}".repeat(avt::MAX_COMBINING_MARKS);
        history.output(format!("z{marks}").as_bytes());
        assert!(history.can_recover());
        history.output(format!("z{marks}\u{301}").as_bytes());
        assert!(
            !history.can_recover(),
            "the bounded glyph cannot represent this cluster"
        );
        history.output(b"\x1bc");
        assert!(history.can_recover());
    }

    #[test]
    fn large_editors_recover_after_history_eviction_on_initial_and_resized_grids() {
        let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
            "../../../../ci/fixtures/terminal/large-editor-checkpoints.json"
        ))
        .unwrap();
        for case in cases {
            let grid = TerminalSize::new(
                u16::try_from(case["cols"].as_u64().unwrap()).unwrap(),
                u16::try_from(case["rows"].as_u64().unwrap()).unwrap(),
            )
            .unwrap();
            for initial in [grid, TerminalSize::default()] {
                let mut history = ScreenHistory::new(initial);
                history.output(case["before"].as_str().unwrap().as_bytes());
                history.output(&vec![b'\r'; 65_537]);
                history.resize(grid);
                history.output(case["editor"].as_str().unwrap().as_bytes());
                let (snapshot, mut live) = history.subscribe().unwrap();
                assert_eq!(snapshot.size, grid);
                assert_eq!(snapshot.contents, case["checkpoint"].as_str().unwrap());
                assert!(
                    !snapshot.contents.contains("SECRET") && !snapshot.contents.contains("STALE!")
                );
                let next = case["next"].as_str().unwrap().as_bytes();
                history.output(next);
                assert!(
                    matches!(live.try_recv(), Ok(ScreenFrame::Bytes(bytes)) if &*bytes == next)
                );
                history.output(case["leave"].as_str().unwrap().as_bytes());
                assert!(!history.snapshot().unwrap().contents.contains("EDITOR"));
            }
        }
    }

    #[test]
    fn resizing_a_live_alternate_screen_keeps_both_buffers() {
        let mut history = ScreenHistory::default();
        history.output(b"shell\x1b[?1049h\x1b[Heditor\r");
        history.resize(TerminalSize::new(2000, 2000).unwrap());
        let screen = history.snapshot().unwrap();
        assert!(screen.contents.contains("shell") && screen.contents.contains("editor"));
        history.resize(TerminalSize::default());
        assert!(history.can_buffer_desktop());
        let small = history.snapshot().unwrap();
        assert!(small.contents.contains("shell") && small.contents.contains("editor"));
    }

    #[test]
    fn two_full_visible_grids_of_repeated_cells_stay_within_the_shared_budget() {
        let grid = TerminalSize::new(2000, 2000).unwrap();
        let mut history = ScreenHistory::new(grid);
        // DECALN fills every cell; an editor can paint the entire alternate screen too.
        history.output(b"\x1b#8\x1b[?1049h\x1b#8\x1b[2000;1999HX\r");
        let editor = history.snapshot().unwrap();
        assert!(editor.contents.contains('X'));
        assert!(editor.contents.len() < 128 * 1024);
        history.output(b"\x1b[?1049l\x1b[2000;2000H!");
        let shell = history.snapshot().unwrap();
        assert!(shell.contents.contains('!') && !shell.contents.contains('X'));
    }

    #[test]
    fn alternating_cells_recover_without_a_viewer_and_keep_the_pending_wrap() {
        let grid = TerminalSize::new(2000, 2000).unwrap();
        let mut history = ScreenHistory::new(grid);
        history.output(&b"ab".repeat(125_000));
        let (screen, mut updates) = history.subscribe().unwrap();
        assert_eq!(screen.size, grid);
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../ci/fixtures/terminal/dense-palette-checkpoint.json"
        ))
        .unwrap();
        let paint = fixture["pair"]
            .as_str()
            .unwrap()
            .repeat(usize::try_from(fixture["paintPairs"].as_u64().unwrap()).unwrap())
            + fixture["paintTail"].as_str().unwrap();
        assert_eq!(screen.contents.len(), paint.len());
        assert!(
            screen.contents == paint,
            "xterm and the native receiver use the same paint"
        );
        let mut returning = avt::Terminal::packed_screen_model(2000, 2000, PACKED_BYTES).unwrap();
        returning.feed(screen.contents.as_str());
        assert_eq!(returning.cursor().position(), Some((2000, 124)));
        let painted = returning.screen();
        let untouched = avt::Cell::default();
        for row in 0..2000 {
            let line = painted.line(row).unwrap();
            assert_eq!(line.is_wrapped(), row < 124, "wrap after row {row}");
            for col in 0..2000 {
                if row < 125 {
                    let expected = if col % 2 == 0 { 'a' } else { 'b' };
                    assert_eq!(line[col].char(), expected, "at {col},{row}");
                    assert_eq!(line[col].width(), 1);
                } else {
                    assert_eq!(line[col], untouched, "empty cell at {col},{row}");
                }
            }
        }
        history.output("\u{0301}Z".as_bytes());
        let ScreenFrame::Bytes(next) = updates.try_recv().unwrap() else {
            panic!("expected live output")
        };
        returning.feed(std::str::from_utf8(&next).unwrap());
        assert_eq!(returning.cursor().position(), Some((1, 125)));
        assert!(returning.screen().line(124).unwrap().is_wrapped());
        assert!(!returning.screen().line(125).unwrap().is_wrapped());
        assert_eq!(
            returning.screen().line(124).unwrap()[1999]
                .chars()
                .collect::<String>(),
            "b\u{0301}"
        );
        assert_eq!(returning.screen().line(125).unwrap()[0].char(), 'Z');
    }

    #[test]
    fn rows_at_and_above_the_byte_palette_limit_restore_every_color() {
        use std::fmt::Write as _;

        const COLS: usize = 2000;
        for (distinct, budget, recoverable) in [
            (256, 32 * 1024, true),
            (257, 2 * 1024, false),
            (257, 32 * 1024, true),
            (257, 256 * 1024, true),
        ] {
            // Equal edge sentinels leave precisely the colored cells in the span.
            // The 257th pen is the default foreground after all 256 indexed colors.
            let mut row = String::from("|");
            for col in 0..COLS - 2 {
                match u8::try_from(col % distinct) {
                    Ok(index) => write!(&mut row, "\x1b[38;5;{index}mx").unwrap(),
                    Err(_) => row.push_str("\x1b[39mx"),
                }
            }
            row.push_str("\x1b[0m|\r\n!");
            let mut model = avt::Terminal::packed_screen_model(COLS, 2, budget).unwrap();
            model.feed(row.as_str());
            assert_eq!(
                model.checkpoint_available(),
                recoverable,
                "{distinct} cells, {budget} bytes"
            );
            if recoverable {
                let mut returning = avt::Terminal::new(COLS, 2).unwrap();
                returning.feed(model.dump());
                assert_eq!(returning.cursor().position(), Some((1, 1)));
                let screen = returning.screen();
                let line = screen.line(0).unwrap();
                assert_eq!(line[0].char(), '|');
                assert_eq!(line[COLS - 1].char(), '|');
                for col in 1..COLS - 1 {
                    let index = u8::try_from((col - 1) % distinct).ok();
                    assert_eq!(line[col].char(), 'x');
                    assert_eq!(
                        line[col].pen().foreground(),
                        index.map(avt::Color::Indexed),
                        "column {col}"
                    );
                }
                assert_eq!(screen.line(1).unwrap()[0].char(), '!');
            }
        }
    }

    #[test]
    fn indexed_rows_keep_wide_cells_combining_marks_and_pens_through_edits() {
        let mut dense = avt::Terminal::new(128, 20).unwrap();
        let mut packed = avt::Terminal::packed_screen_model(128, 20, 12 * 1024).unwrap();
        let text = "\x1b[31m界\u{0301}\x1b[32mx".repeat(30);
        for row in 1..=20 {
            let line = format!("\x1b[{row};1H{text}");
            dense.feed(line.as_str());
            packed.feed(line.as_str());
        }
        let edits = "\x1b[6;2H\x1b[34mQ\x1b[12;7H\x1b[2P\x1b[20;5H!";
        dense.feed(edits);
        packed.feed(edits);
        assert!(packed.checkpoint_available());
        assert_eq!(packed.cursor().position(), dense.cursor().position());
        let original_screen = dense.screen();
        let packed_screen = packed.screen();
        for row in 0..20 {
            let original = original_screen.line(row).unwrap();
            let restored = packed_screen.line(row).unwrap();
            for col in 0..128 {
                assert_eq!(restored[col], original[col], "at {col},{row}");
            }
        }
    }

    #[test]
    fn packed_rows_keep_distinct_unicode_scalars_with_their_pens_and_combining_marks() {
        let mut text = String::new();
        for index in 0_u32..512 {
            text.push_str(if index.is_multiple_of(2) {
                "\x1b[31m"
            } else {
                "\x1b[34m"
            });
            let base = if index.is_multiple_of(3) {
                0x20000
            } else {
                0x4e00
            };
            text.push(char::from_u32(base + index).unwrap());
            if index.is_multiple_of(5) {
                text.push_str("\u{301}\u{327}");
            }
        }
        text.push_str("\r\n!");
        let mut dense = avt::Terminal::new(1050, 2).unwrap();
        let mut model = avt::Terminal::packed_screen_model(1050, 2, 16 * 1024).unwrap();
        dense.feed(text.as_str());
        model.feed(text.as_str());
        assert!(model.checkpoint_available());
        let mut replay = avt::Terminal::new(1050, 2).unwrap();
        replay.feed(model.dump());
        let original = dense.screen();
        for screen in [model.screen(), replay.screen()] {
            for (actual, expected) in screen.visible_lines().zip(original.visible_lines()) {
                for col in 0..1050 {
                    assert_eq!(actual.cell_at(col), expected[col], "at column {col}");
                }
            }
        }
    }

    #[test]
    fn alternating_styles_can_have_different_nonzero_scalar_widths() {
        let mut input = String::new();
        for index in 0_u32..325 {
            input.push_str("\x1b[31m");
            input.push(if index.is_multiple_of(2) { 'A' } else { 'B' });
            input.push_str("\x1b[34m");
            input.push(char::from_u32(0x100 + index).unwrap());
        }
        input.push_str("\r\n!");
        let mut dense = avt::Terminal::new(670, 2).unwrap();
        let mut packed = avt::Terminal::packed_screen_model(670, 2, 4 * 1024).unwrap();
        dense.feed(input.as_str());
        packed.feed(input.as_str());
        assert!(packed.checkpoint_available());
        let mut replay = avt::Terminal::new(670, 2).unwrap();
        replay.feed(packed.dump());
        let dense = dense.screen().line(0).unwrap();
        for screen in [packed.screen(), replay.screen()] {
            let actual = screen.line(0).unwrap();
            for col in 0..670 {
                assert_eq!(actual.cell_at(col), dense[col], "at column {col}");
            }
        }
    }

    #[test]
    fn both_full_wide_screens_recover_and_follow_the_original_session() {
        exercise_full_wide_screens(false);
    }

    #[test]
    fn sparse_color_edits_restore_both_screens_and_their_following_writes() {
        exercise_full_wide_screens(true);
    }

    fn exercise_full_wide_screens(recolored: bool) {
        let size = TerminalSize::new(2000, 2000).unwrap();
        let mut history = ScreenHistory::new(size);
        for first in [0x4e00, 0x5000] {
            if first == 0x5000 {
                history.output(b"\x1b[?1049h\x1b[H");
            }
            let alphabet: Vec<_> = (first..first + 512).filter_map(char::from_u32).collect();
            for row in 0..2000 {
                let text: String = alphabet
                    .iter()
                    .copied()
                    .cycle()
                    .skip(row * 1000 % 512)
                    .take(1000)
                    .collect();
                history.output(text.as_bytes());
            }
        }

        if recolored {
            for row in 0_u32..2000 {
                let glyph = char::from_u32(0x5000 + (row * 1000 + 32) % 512).unwrap();
                history.output(format!("\x1b[{};65H\x1b[31m{glyph}\x1b[0m", row + 1).as_bytes());
            }
        }
        let (snapshot, mut live) = history.subscribe().unwrap();
        assert_eq!(snapshot.size, size);
        assert!(snapshot.contents.len() <= ScreenSnapshot::MAX_BYTES);
        let mut replay = avt::Terminal::packed_screen_model(2000, 2000, PACKED_BYTES).unwrap();
        replay.feed(snapshot.contents.as_str());
        assert_eq!(replay.active_screen_kind(), avt::ScreenKind::Alternate);
        let column = if recolored { 66 } else { 2000 };
        assert_eq!(replay.cursor().position(), Some((column, 1999)));
        assert_full_wide_screen(&replay, 0x5000, recolored);

        let last = char::from_u32(0x5000 + 1_999_999 % 512).unwrap();
        let following = if recolored {
            format!("\x1b[2000;1999H{last}\u{301}Z")
        } else {
            "\u{301}Z".to_owned()
        };
        for bytes in [following.as_str(), "\x1b[?1049l"] {
            history.output(bytes.as_bytes());
            assert!(
                matches!(live.try_recv(), Ok(ScreenFrame::Bytes(data)) if &*data == bytes.as_bytes())
            );
            replay.feed(bytes);
            if bytes == following {
                assert_eq!(replay.cursor().position(), Some((1, 1999)));
                let screen = replay.screen();
                assert_eq!(
                    screen
                        .line(1998)
                        .unwrap()
                        .cell_at(1998)
                        .chars()
                        .collect::<String>(),
                    format!("{last}\u{301}")
                );
                assert_eq!(screen.line(1999).unwrap().cell_at(0).char(), 'Z');
            }
        }
        assert_eq!(replay.active_screen_kind(), avt::ScreenKind::Primary);
        assert_eq!(replay.cursor().position(), Some((1999, 1999)));
        assert_full_wide_screen(&replay, 0x4e00, false);
        history.output(b"!");
        assert!(matches!(live.try_recv(), Ok(ScreenFrame::Bytes(data)) if &*data == b"!"));
        replay.feed("!");
        assert_eq!(replay.cursor().position(), Some((2000, 1999)));
        assert_eq!(
            replay.screen().line(1999).unwrap().cell_at(1999).char(),
            '!'
        );
    }

    fn assert_full_wide_screen(terminal: &avt::Terminal, first: u32, recolored: bool) {
        let blank = avt::Cell::default();
        let mut sample = avt::Terminal::new(2, 1).unwrap();
        sample.feed("\x1b[31m界");
        let red = sample.screen().line(0).unwrap().cell_at(0);
        for (row, line) in terminal.screen().visible_lines().enumerate() {
            assert_eq!(line.is_wrapped(), row < 1999);
            for (offset, col) in (0..2000).step_by(2).enumerate() {
                let scalar = u32::try_from((row * 1000 + offset) % 512).unwrap() + first;
                let head = line.cell_at(col);
                let tail = line.cell_at(col + 1);
                assert_eq!(
                    (u32::from(head.char()), head.width(), tail.width()),
                    (scalar, 2, 0)
                );
                let pen = if recolored && col == 64 {
                    red.pen()
                } else {
                    blank.pen()
                };
                assert_eq!(head.pen(), pen);
                assert_eq!(tail.pen(), pen);
            }
        }
    }

    #[test]
    fn distinct_wide_glyphs_restore_the_original_cells_and_next_wrapped_write() {
        let grid = TerminalSize::new(2000, 2000).unwrap();
        let mut history = ScreenHistory::new(grid);
        let glyphs = (0x4e00..0x5000)
            .filter_map(char::from_u32)
            .cycle()
            .take(125_000)
            .collect::<String>();
        history.output(glyphs.as_bytes());
        let (snapshot, mut first) = history.subscribe().unwrap();
        let (second, mut updates) = history.subscribe().unwrap();
        assert_eq!(snapshot.size, grid);
        assert_eq!(snapshot.contents, second.contents);
        let mut replay = avt::Terminal::packed_screen_model(2000, 2000, PACKED_BYTES).unwrap();
        replay.feed(snapshot.contents.as_str());
        assert_eq!(replay.cursor().position(), Some((2000, 124)));
        let blank = avt::Cell::default();
        let mut expected = glyphs.chars();
        for (row, line) in replay.screen().visible_lines().enumerate() {
            assert_eq!(line.is_wrapped(), row < 124);
            for col in (0..2000).step_by(2) {
                let head = line.cell_at(col);
                let tail = line.cell_at(col + 1);
                if let Some(ch) = expected.next() {
                    assert_eq!((head.char(), head.width(), tail.width()), (ch, 2, 0));
                    assert_eq!(head.pen(), blank.pen());
                    assert_eq!(tail.pen(), blank.pen());
                } else {
                    assert_eq!((head, tail), (blank, blank));
                }
            }
        }
        let following = "\u{301}Z";
        history.output(following.as_bytes());
        for receiver in [&mut first, &mut updates] {
            assert!(
                matches!(receiver.try_recv(), Ok(ScreenFrame::Bytes(bytes)) if &*bytes == following.as_bytes())
            );
        }
        replay.feed(following);
        assert_eq!(replay.cursor().position(), Some((1, 125)));
        assert!(replay.screen().line(124).unwrap().is_wrapped());
        let previous = replay.screen().line(124).unwrap().cell_at(1998);
        assert_eq!(
            previous.chars().collect::<String>(),
            format!("{}\u{301}", glyphs.chars().next_back().unwrap())
        );
        assert_eq!(replay.screen().line(125).unwrap().cell_at(0).char(), 'Z');
    }

    #[test]
    fn checkpoint_includes_both_buffers_past_the_tail_and_the_next_scalar() {
        let wide = TerminalSize::new(120, 40).unwrap();
        let narrow = TerminalSize::new(80, 40).unwrap();
        let mut history = ScreenHistory::new(wide);
        history.output(b"PRIMARY\x1b[?1049h\x1b[1;1HOLD-ALT");
        for _ in 0..12_000 {
            history.output(b"\x1b[2;1H.");
        }
        history.output(b"\x1b[3;110H");
        history.resize(narrow);
        history.resize(wide);
        history.output(&[0xe2]);
        let (snapshot, mut live) = history.subscribe().unwrap();
        assert_eq!(snapshot.utf8_prefix, [0xe2]);
        assert_eq!(snapshot.size, wide);
        let mut replay = avt::Terminal::new(120, 40).unwrap();
        replay.feed(snapshot.contents.as_str());
        assert_eq!(replay.active_screen_kind(), avt::ScreenKind::Alternate);
        assert_eq!(replay.cursor().position(), Some((79, 2)));
        assert!(snapshot.contents.contains("PRIMARY"));
        assert!(snapshot.contents.contains("OLD-ALT"));
        history.resize(narrow);
        history.resize(wide);
        history.output(&[0x82, 0xac]);
        assert!(matches!(live.try_recv(), Ok(ScreenFrame::Grid(size)) if size == narrow));
        assert!(matches!(live.try_recv(), Ok(ScreenFrame::Grid(size)) if size == wide));
        let ScreenFrame::Bytes(continuation) = live.try_recv().unwrap() else {
            panic!("missing scalar continuation")
        };
        let mut prefix = snapshot.utf8_prefix;
        let mut pending = String::new();
        Feed {
            emulator: &mut replay,
            pending: &mut pending,
            prefix: &mut prefix,
            shell: &mut ShellTracker::new(),
        }
        .bytes(&continuation, Instant::now(), true);
        replay.feed(pending.as_str());
        assert_eq!(prefix, Vec::<u8>::new());
        assert_eq!(replay.cursor().position(), Some((80, 2)));
    }
}
