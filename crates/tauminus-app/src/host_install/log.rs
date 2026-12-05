// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The log of one install run: bounded, sanitized, and never raw.
//!
//! Output reaches [`LogRing`] chunk by chunk. Nothing is held beyond one pending line of
//! [`PENDING`] bytes before it is cut into a sanitized line, and the lines kept never exceed
//! [`LOG_CAP`] bytes in all, whatever the exit status and however much the host prints. Only
//! sanitized text exists: escape sequences, control characters and bidirectional or
//! zero-width marks never survive, and no line is longer than [`LINE_CAP`] characters.

use super::locked;
use std::collections::VecDeque;
use std::sync::Arc;

/// The log a run keeps, in bytes of sanitized text (ADR 0043: the last 1 MiB).
pub const LOG_CAP: usize = 1024 * 1024;
/// Characters of one line.
pub const LINE_CAP: usize = 1000;
/// Bytes of an unfinished line held while waiting for its end. A longer line is cut here.
const PENDING: usize = 4096;
/// What the status view carries of the log: the tail of it.
pub const VIEW_CAP: usize = 64 * 1024;

/// A step prints `tauminus-marker TOKEN PID` first, from its own shell, where TOKEN is the token
/// this run gave that step and PID is the shell's. A login banner may come before it, so the first
/// few lines are looked at, and only the line with this step's own token is the marker: a line
/// that has the shape of one but not the token (anything the connection printed before the step
/// could know the token) is log text. The marker line is taken out of the log. Seeing it says the
/// step started; nothing is decided by the pid.
#[derive(Debug)]
pub(super) struct StepMarker {
    token: String,
    /// The exact line that is the marker, without its newline.
    line: Vec<u8>,
    head: Vec<u8>,
    done: bool,
    started: bool,
    /// Complete lines passed on so far.
    seen: usize,
}

/// The longest partial line held back: the word, the token, a space and ten digits fit well inside.
const MARKER_CAP: usize = 96;
/// The most lines looked at.
const MARKER_LINES: usize = 16;

impl StepMarker {
    /// A marker for the step named by `token`.
    pub(super) fn new(token: &str) -> Self {
        Self {
            token: token.to_owned(),
            line: format!("tauminus-marker {token} ").into_bytes(),
            head: Vec::new(),
            done: false,
            started: false,
            seen: 0,
        }
    }

    /// What `bytes` leaves for the log. Complete lines go on as they come, the marker line aside;
    /// only the end of an unfinished line waits for its newline.
    pub(super) fn feed(&mut self, bytes: &[u8]) -> Vec<u8> {
        if self.done {
            return bytes.to_vec();
        }
        self.head.extend_from_slice(bytes);
        let mut shown = Vec::new();
        while let Some(at) = self.head.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.head.drain(..=at).collect();
            let is_marker = line[..line.len() - 1]
                .strip_prefix(self.line.as_slice())
                .is_some_and(|n| {
                    !n.is_empty() && n.len() <= 10 && n.iter().all(u8::is_ascii_digit)
                });
            if is_marker {
                self.started = true;
                self.done = true;
                shown.append(&mut self.head);
                return shown;
            }
            shown.extend_from_slice(&line);
            self.seen += 1;
            if self.seen >= MARKER_LINES {
                // Not announced in the first lines: it is not coming.
                self.done = true;
                shown.append(&mut self.head);
                return shown;
            }
        }
        if self.head.len() >= MARKER_CAP {
            shown.append(&mut self.head);
        }
        shown
    }

    /// What is still held at the end of the step.
    pub(super) fn flush(&mut self) -> Vec<u8> {
        self.done = true;
        std::mem::take(&mut self.head)
    }

    /// The token of the step this marker belongs to.
    pub(super) fn token(&self) -> &str {
        &self.token
    }

    /// Whether the step's own marker arrived, once.
    pub(super) fn take_started(&mut self) -> bool {
        std::mem::take(&mut self.started)
    }
}

/// Longest text one log event carries to the view.
pub const BATCH_CAP: usize = 64 * 1024;
/// How long lines wait to travel together.
pub const BATCH_EVERY_MS: u64 = 50;

/// Lines that go to the view together. A hostile host can print a hundred thousand short lines a
/// second, and one message and one render per line would flood the view: lines are held and sent
/// as one text, one line to a row, when 50 ms passed since the first of them or 64 KiB
/// gathered, and at the end of each step. Pure: the caller says what time it is.
#[derive(Debug, Default)]
pub struct LogBatcher {
    text: String,
    first_ms: u64,
}

impl LogBatcher {
    /// Adds a line at `now_ms`. Returns the text to send when the batch is due.
    pub fn push(&mut self, line: &str, now_ms: u64) -> Option<String> {
        if self.text.is_empty() {
            self.first_ms = now_ms;
        } else {
            self.text.push('\n');
        }
        self.text.push_str(line);
        let due =
            self.text.len() >= BATCH_CAP || now_ms.saturating_sub(self.first_ms) >= BATCH_EVERY_MS;
        due.then(|| std::mem::take(&mut self.text))
    }

    /// Nothing is held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Whatever is held, at the end of a step or of the run.
    pub fn take(&mut self) -> Option<String> {
        (!self.text.is_empty()).then(|| std::mem::take(&mut self.text))
    }
}

/// A [`LogBatcher`] with its own clock and a timer: lines go to `send` as batches, and a line
/// that is alone in its batch goes out when the deadline passes, not when the next line arrives,
/// so a command that prints one line and then runs silently still shows it live.
impl std::fmt::Debug for LogFlusher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LogFlusher").finish_non_exhaustive()
    }
}

pub struct LogFlusher {
    batch: std::sync::Mutex<LogBatcher>,
    send: Box<dyn Fn(String) + Send + Sync>,
    start: tokio::time::Instant,
    /// Test only: runs between taking a batch and sending it.
    #[cfg(test)]
    between: std::sync::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl LogFlusher {
    pub fn new(send: impl Fn(String) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            batch: std::sync::Mutex::default(),
            send: Box::new(send),
            start: tokio::time::Instant::now(),
            #[cfg(test)]
            between: std::sync::Mutex::new(None),
        })
    }

    /// Hands a batch to the channel. The caller holds the batch lock, so a batch taken first is
    /// sent first: nothing newer can be taken, or sent, while this one is on its way.
    fn deliver(&self, text: String) {
        #[cfg(test)]
        {
            let hook = locked(&self.between).clone();
            if let Some(hook) = hook {
                hook();
            }
        }
        (self.send)(text);
    }

    /// Adds a line. A batch that fills or ages out goes at once, and the first line of a new
    /// batch arms a timer for the deadline. Call it inside a runtime.
    pub fn line(self: &Arc<Self>, line: &str) {
        let now_ms = u64::try_from(self.start.elapsed().as_millis()).unwrap_or(u64::MAX);
        let armed = {
            let mut batch = locked(&self.batch);
            let was_empty = batch.is_empty();
            match batch.push(line, now_ms) {
                Some(text) => {
                    self.deliver(text);
                    false
                }
                None => was_empty,
            }
        };
        if armed {
            let me = Arc::clone(self);
            tokio::spawn(async move {
                tokio::time::sleep(std::time::Duration::from_millis(BATCH_EVERY_MS)).await;
                me.flush();
            });
        }
    }

    /// Sends whatever is held: at the end of a step, of a run, and when the timer runs out.
    pub fn flush(&self) {
        let mut batch = locked(&self.batch);
        if let Some(text) = batch.take() {
            self.deliver(text);
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct LogRing {
    lines: VecDeque<String>,
    bytes: usize,
    pending: Vec<u8>,
    cut: bool,
}

/// Characters that reorder, hide or fake text: bidirectional controls, zero-width and invisible
/// marks, the line and paragraph separators, the soft hyphen, the interlinear annotation marks,
/// the tag characters and the filler characters that draw as blanks.
pub(super) fn hides_text(c: char) -> bool {
    matches!(
        c,
        '\u{00ad}'
            | '\u{061c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180e}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}'
    )
}

/// One line as text a view may show. A carriage return overwrites what came before it, as in a
/// terminal, so a progress bar leaves its last state.
fn sanitize(raw: &[u8]) -> String {
    let raw = raw.strip_suffix(b"\n").unwrap_or(raw);
    let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
    let text = String::from_utf8_lossy(raw);
    let shown = text
        .rsplit('\r')
        .find(|part| !part.is_empty())
        .unwrap_or("");
    let mut out = String::new();
    let mut count = 0;
    let mut chars = shown.chars().peekable();
    while let Some(c) = chars.next() {
        let kept = match c {
            '\u{1b}' => {
                skip_escape(&mut chars);
                None
            }
            '\t' => Some(' '),
            c if c.is_control() || hides_text(c) => None,
            c => Some(c),
        };
        if let Some(c) = kept {
            if count == LINE_CAP {
                out.push_str("...");
                break;
            }
            out.push(c);
            count += 1;
        }
    }
    out
}

/// Drops the rest of an escape sequence: CSI up to its final byte, OSC up to BEL or ST, and
/// any other two-character sequence.
fn skip_escape(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    match chars.next() {
        Some('[') => {
            for c in chars.by_ref() {
                if ('\u{40}'..='\u{7e}').contains(&c) {
                    break;
                }
            }
        }
        Some(']') => {
            while let Some(c) = chars.next() {
                if c == '\u{7}' {
                    break;
                }
                if c == '\u{1b}' {
                    chars.next();
                    break;
                }
            }
        }
        _ => {}
    }
}

impl LogRing {
    /// Takes output as it arrives and returns the lines it completed, sanitized.
    pub(super) fn push(&mut self, mut bytes: &[u8]) -> Vec<String> {
        let mut done = Vec::new();
        while !bytes.is_empty() {
            let room = PENDING - self.pending.len();
            let end = bytes
                .iter()
                .take(room)
                .position(|b| *b == b'\n')
                .map_or(room.min(bytes.len()), |i| i + 1);
            let (head, rest) = bytes.split_at(end);
            self.pending.extend_from_slice(head);
            bytes = rest;
            if self.pending.last() == Some(&b'\n') || self.pending.len() >= PENDING {
                let line = sanitize(&std::mem::take(&mut self.pending));
                self.keep(line.clone());
                done.push(line);
            }
        }
        done
    }

    /// Ends the last, unfinished line.
    pub(super) fn finish(&mut self) -> Option<String> {
        if self.pending.is_empty() {
            return None;
        }
        let line = sanitize(&std::mem::take(&mut self.pending));
        self.keep(line.clone());
        Some(line)
    }

    /// A line written by the app itself (a step header), sanitized like any other.
    pub(super) fn note(&mut self, text: &str) -> String {
        let line = sanitize(text.as_bytes());
        self.keep(line.clone());
        line
    }

    fn keep(&mut self, line: String) {
        self.bytes += line.len() + 1;
        self.lines.push_back(line);
        while self.bytes > LOG_CAP {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            self.bytes -= old.len() + 1;
            self.cut = true;
        }
    }

    /// Bytes of sanitized text held.
    #[cfg(test)]
    #[must_use]
    pub(super) fn len(&self) -> usize {
        self.bytes
    }

    /// Whether the start of the log was dropped to stay in the cap.
    #[cfg(test)]
    #[must_use]
    pub(super) fn cut(&self) -> bool {
        self.cut
    }

    /// The tail of the log, at most `cap` bytes, from a line start.
    #[must_use]
    pub(super) fn tail(&self, cap: usize) -> (String, bool) {
        let mut taken = 0;
        let mut first = self.lines.len();
        for (i, line) in self.lines.iter().enumerate().rev() {
            if taken + line.len() + 1 > cap {
                break;
            }
            taken += line.len() + 1;
            first = i;
        }
        let mut text = String::with_capacity(taken);
        for line in self.lines.iter().skip(first) {
            text.push_str(line);
            text.push('\n');
        }
        (text, self.cut || first > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(ring: &LogRing) -> Vec<String> {
        ring.tail(usize::MAX).0.lines().map(str::to_owned).collect()
    }

    #[test]
    fn escape_sequences_controls_and_bidi_marks_never_survive() {
        let mut ring = LogRing::default();
        let hostile =
            "\u{1b}[31mred\u{1b}[0m \u{1b}]0;title\u{7}ok \u{202e}evil\u{200b}\u{7} \u{0}x\ty\n";
        let done = ring.push(hostile.as_bytes());
        assert_eq!(done, vec!["red ok evil x y".to_owned()]);
        assert!(
            lines(&ring)
                .iter()
                .all(|l| !l.chars().any(char::is_control))
        );
    }

    #[test]
    fn a_carriage_return_keeps_the_last_state_of_a_progress_line() {
        let mut ring = LogRing::default();
        let done = ring.push(b"10%\r50%\r100%\r\n");
        assert_eq!(done, vec!["100%".to_owned()]);
        let done = ring.push(b"plain\r\n");
        assert_eq!(done, vec!["plain".to_owned()]);
    }

    #[test]
    fn a_ten_kilobyte_line_is_cut_before_it_exists_in_memory() {
        let mut ring = LogRing::default();
        let long = vec![b'a'; 10 * 1024];
        let done = ring.push(&long);
        // Cut into pieces of at most PENDING bytes, each shown at most LINE_CAP characters.
        assert!(done.len() >= 2);
        assert!(done.iter().all(|l| l.chars().count() <= LINE_CAP + 3));
        assert!(ring.pending.len() <= PENDING);
    }

    #[test]
    fn invalid_utf8_becomes_replacement_characters() {
        let mut ring = LogRing::default();
        let done = ring.push(b"ok \xff\xfe end\n");
        assert_eq!(done, vec!["ok \u{fffd}\u{fffd} end".to_owned()]);
    }

    #[test]
    fn the_log_keeps_the_last_mebibyte_and_marks_the_cut() {
        let mut ring = LogRing::default();
        let chunk = format!("{}\n", "x".repeat(99));
        let total = 3 * LOG_CAP / chunk.len();
        for i in 0..total {
            ring.push(chunk.as_bytes());
            assert!(ring.len() <= LOG_CAP, "grew past the cap at line {i}");
        }
        ring.push(b"the last line\n");
        assert!(ring.cut());
        assert!(ring.len() <= LOG_CAP);
        assert_eq!(
            lines(&ring).last().map(String::as_str),
            Some("the last line")
        );
        let (view, cut) = ring.tail(VIEW_CAP);
        assert!(view.len() <= VIEW_CAP && cut);
    }

    #[test]
    fn the_tail_starts_at_a_line_and_an_unfinished_line_ends_at_finish() {
        let mut ring = LogRing::default();
        ring.push(b"one\ntwo\nthree");
        assert_eq!(lines(&ring), ["one", "two"]);
        assert_eq!(ring.finish().as_deref(), Some("three"));
        assert_eq!(ring.tail(6), ("three\n".to_owned(), true));
        assert_eq!(ring.finish(), None);
    }

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    fn marker_line(pid: &str) -> String {
        format!("tauminus-marker {TOKEN} {pid}\n")
    }

    #[test]
    fn the_marker_line_is_taken_out_of_the_log_and_the_step_is_known_started() {
        let mut marker = StepMarker::new(TOKEN);
        assert_eq!(
            marker.feed(format!("tauminus-marker {TOKEN} 42").as_bytes()),
            b""
        );
        assert_eq!(marker.feed(b"42\nhello\n"), b"hello\n");
        assert!(marker.take_started());
        assert!(!marker.take_started());
        // Once found it is log text: nothing is looked for again.
        assert_eq!(
            marker.feed(marker_line("7").as_bytes()),
            marker_line("7").as_bytes()
        );
        assert!(!marker.take_started());
    }

    #[test]
    fn a_banner_before_the_marker_is_log_text_and_the_marker_is_still_found() {
        let mut marker = StepMarker::new(TOKEN);
        let input = format!(
            "Welcome to host\nLast login: now\n{}reading lists\n",
            marker_line("99")
        );
        assert_eq!(
            marker.feed(input.as_bytes()),
            b"Welcome to host\nLast login: now\nreading lists\n"
        );
        assert!(marker.take_started());
        // Lines go on as they come, with the marker aside, even in pieces.
        let mut marker = StepMarker::new(TOKEN);
        assert_eq!(marker.feed(b"banner\ntauminus"), b"banner\n");
        assert_eq!(
            marker.feed(format!("-marker {TOKEN} 5\nout\n").as_bytes()),
            b"out\n"
        );
        assert!(marker.take_started());
    }

    #[test]
    fn a_marker_shaped_line_without_this_steps_token_is_log_text_and_never_the_marker() {
        // What the connection printed before the step could know its token: a forged marker, a
        // marker of another token, the old pid form, a token with something after it.
        let other = "f".repeat(32);
        for forged in [
            format!("tauminus-marker {other} 4242\n"),
            "tauminus-pid 4242\n".to_owned(),
            "tauminus-marker 4242\n".to_owned(),
            format!("tauminus-marker {TOKEN}\n"),
            format!("tauminus-marker {TOKEN} 4242 x\n"),
            format!("tauminus-marker {TOKEN} x\n"),
            format!("tauminus-marker {TOKEN}  4242\n"),
            format!(" tauminus-marker {TOKEN} 4242\n"),
        ] {
            let mut marker = StepMarker::new(TOKEN);
            assert_eq!(
                marker.feed(forged.as_bytes()),
                forged.as_bytes(),
                "{forged:?}"
            );
            assert!(!marker.take_started(), "{forged:?}");
        }
        // The forged line first and the real marker after it: only the real one counts.
        let mut marker = StepMarker::new(TOKEN);
        let input = format!("tauminus-marker {other} 1\n{}out\n", marker_line("2"));
        assert_eq!(
            marker.feed(input.as_bytes()),
            format!("tauminus-marker {other} 1\nout\n").as_bytes()
        );
        assert!(marker.take_started());
    }

    #[test]
    fn a_marker_that_does_not_come_in_the_first_lines_is_not_looked_for() {
        let mut marker = StepMarker::new(TOKEN);
        let noise: Vec<u8> = (0..20)
            .flat_map(|n| format!("line {n}\n").into_bytes())
            .collect();
        assert_eq!(marker.feed(&noise), noise);
        assert!(!marker.take_started());
        // After the lines that are looked at, a marker is log text.
        assert_eq!(
            marker.feed(marker_line("7").as_bytes()),
            marker_line("7").as_bytes()
        );
        assert!(!marker.take_started());
        // A long unfinished line is released, and a step that said less than a line gives it back.
        let mut marker = StepMarker::new(TOKEN);
        let long = vec![b'a'; 128];
        assert_eq!(marker.feed(&long), long);
        let mut marker = StepMarker::new(TOKEN);
        assert_eq!(marker.feed(b"done"), b"");
        assert_eq!(marker.flush(), b"done");
    }

    #[test]
    fn invisible_and_separator_characters_never_survive() {
        for hidden in [
            '\u{2028}',
            '\u{2029}',
            '\u{e0041}',
            '\u{e007f}',
            '\u{00ad}',
            '\u{3164}',
            '\u{2800}',
            '\u{fff9}',
            '\u{fffa}',
            '\u{fffb}',
            '\u{180e}',
            '\u{ffa0}',
            '\u{2064}',
        ] {
            let mut ring = LogRing::default();
            let done = ring.push(format!("a{hidden}b\n").as_bytes());
            assert_eq!(done, vec!["ab".to_owned()], "{:04x}", u32::from(hidden));
        }
    }

    #[test]
    fn a_flood_of_short_lines_travels_in_a_bounded_number_of_messages() {
        let mut batcher = LogBatcher::default();
        let mut messages = Vec::new();
        // A hundred thousand lines inside one second.
        for n in 0..100_000_u64 {
            if let Some(text) = batcher.push("x", n / 100) {
                messages.push(text);
            }
        }
        messages.extend(batcher.take());
        // 1 s is 20 windows of 50 ms; the 64 KiB cap never matters for short lines.
        assert!(messages.len() <= 21, "{} messages", messages.len());
        assert_eq!(
            messages
                .iter()
                .map(|m| m.split('\n').count())
                .sum::<usize>(),
            100_000
        );
        // A message is never much over the cap.
        let mut batcher = LogBatcher::default();
        let long = "y".repeat(1000);
        let big: Vec<_> = (0..500).filter_map(|_| batcher.push(&long, 0)).collect();
        assert!(big.iter().all(|m| m.len() < BATCH_CAP + 1100));
        assert_eq!(big.len(), 7);
    }

    /// A timer flush and a step flush overlap: the batch taken first is delivered first. The hook
    /// runs between the take and the send of the first, and starts the second on another thread.
    #[tokio::test(start_paused = true)]
    #[expect(
        clippy::disallowed_methods,
        reason = "the hook runs on a plain thread and must give the other one real time to race"
    )]
    async fn a_batch_taken_first_is_delivered_first_when_two_flushes_overlap() {
        let delivered = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let into = Arc::clone(&delivered);
        let flusher = LogFlusher::new(move |text| locked(&into).push(text));
        flusher.line("older");
        let handle = tokio::runtime::Handle::current();
        let second = Arc::clone(&flusher);
        let racing = Arc::new(std::sync::Mutex::new(None));
        let started = Arc::clone(&racing);
        let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
        *locked(&flusher.between) = Some(Arc::new(move || {
            // Only the first batch is held up; the thread's own flushes pass straight through.
            if fired.swap(true, std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            let second = Arc::clone(&second);
            let handle = handle.clone();
            *locked(&started) = Some(std::thread::spawn(move || {
                let _entered = handle.enter();
                second.line("newer");
                second.flush();
            }));
            // Give the other thread every chance to deliver first.
            std::thread::sleep(std::time::Duration::from_millis(150));
        }));
        flusher.flush();
        let thread = locked(&racing).take();
        thread.expect("the second flush ran").join().unwrap();
        assert_eq!(
            locked(&delivered).clone(),
            vec!["older".to_owned(), "newer".to_owned()]
        );
    }
}
