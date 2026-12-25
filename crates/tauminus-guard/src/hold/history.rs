// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Lines that left the screen and the model's own scrollback, as the escape
//! sequences that paint them again.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

/// Lines kept for each [`BYTES`] of the limit, whatever their length.
pub(super) const LINES: usize = 10_000;
/// Bytes kept, unless a setting raises it.
pub(super) const BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy)]
struct Entry {
    len: u32,
    /// The output that pushed the line off the screen ends here.
    left: u64,
    wrapped: bool,
    bare: bool,
}

/// A history without its text and lines, for the holder's next release.
/// Fields are only ever added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct HistoryState {
    limit: usize,
    added: u64,
    forgot: Option<u64>,
}

/// One line as [`History::save`] writes it: its length, where it left the
/// screen, and two flags.
const LINE: usize = 13;

/// One line and where it belongs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Kept {
    pub(super) bytes: Vec<u8>,
    /// The next line continues this one.
    pub(super) wrapped: bool,
    /// Writing it does not start with a glyph.
    pub(super) bare: bool,
}

#[derive(Debug)]
pub(super) struct History {
    text: VecDeque<u8>,
    lines: VecDeque<Entry>,
    limit: usize,
    /// Lines ever added since the last clear.
    added: u64,
    /// The `left` of the newest line this forgot.
    forgot: Option<u64>,
}

/// The most lines a history of `limit` bytes has.
fn most_lines(limit: usize) -> usize {
    LINES * limit.div_ceil(BYTES).max(1)
}

impl History {
    pub(super) fn new(limit: usize) -> Self {
        Self {
            text: VecDeque::new(),
            lines: VecDeque::new(),
            limit,
            added: 0,
            forgot: None,
        }
    }

    /// The rest, the text and the lines.
    pub(super) fn save(&self) -> (HistoryState, Vec<u8>, Vec<u8>) {
        let state = HistoryState {
            limit: self.limit,
            added: self.added,
            forgot: self.forgot,
        };
        let mut lines = Vec::with_capacity(self.lines.len() * LINE);
        for line in &self.lines {
            lines.extend_from_slice(&line.len.to_be_bytes());
            lines.extend_from_slice(&line.left.to_be_bytes());
            lines.push(u8::from(line.wrapped) | u8::from(line.bare) << 1);
        }
        (state, self.text.iter().copied().collect(), lines)
    }

    /// `None` when the parts do not belong together.
    pub(super) fn load(state: &HistoryState, text: Vec<u8>, lines: &[u8]) -> Option<Self> {
        let (lines, rest) = lines.as_chunks::<LINE>();
        let mut total = 0_usize;
        let lines: VecDeque<Entry> = lines
            .iter()
            .map(|line| {
                let (len, rest) = line.split_first_chunk::<4>()?;
                let (left, flags) = rest.split_first_chunk::<8>()?;
                let len = u32::from_be_bytes(*len);
                total = total.checked_add(len as usize)?;
                Some(Entry {
                    len,
                    left: u64::from_be_bytes(*left),
                    wrapped: flags[0] & 1 != 0,
                    bare: flags[0] & 2 != 0,
                })
            })
            .collect::<Option<_>>()?;
        let whole = rest.is_empty()
            && total == text.len()
            && text.len() <= state.limit
            && lines.len() <= most_lines(state.limit)
            && lines.len() as u64 <= state.added;
        whole.then(|| Self {
            text: text.into(),
            lines,
            limit: state.limit,
            added: state.added,
            forgot: state.forgot,
        })
    }

    /// The number of the next line. Numbers start at zero after a clear.
    pub(super) fn end(&self) -> u64 {
        self.added
    }

    /// The number of the oldest line kept.
    pub(super) fn start(&self) -> u64 {
        self.added - self.lines.len() as u64
    }

    pub(super) fn push(&mut self, line: &str, wrapped: bool, bare: bool, left: u64) {
        self.added += 1;
        let Ok(len) = u32::try_from(line.len()) else {
            self.forget_all(left);
            return;
        };
        if line.len() > self.limit {
            self.forget_all(left);
            return;
        }
        let most = most_lines(self.limit);
        while self.lines.len() >= most || self.text.len() + line.len() > self.limit {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            self.text.drain(..old.len as usize);
            self.forgot = Some(old.left);
        }
        let need = self.text.len() + line.len();
        if need > self.text.capacity() {
            let target = need.next_power_of_two().min(self.limit);
            self.text.reserve_exact(target - self.text.len());
        }
        if self.lines.len() == self.lines.capacity() {
            let target = (2 * self.lines.len()).clamp(16, most);
            self.lines.reserve_exact(target - self.lines.len());
        }
        self.text.extend(line.as_bytes());
        self.lines.push_back(Entry {
            len,
            left,
            wrapped,
            bare,
        });
    }

    fn forget_all(&mut self, left: u64) {
        self.lines.clear();
        self.text.clear();
        self.forgot = Some(left);
    }

    pub(super) fn clear(&mut self) {
        // Give the memory back: the next program may never need it.
        *self = Self::new(self.limit);
    }

    /// The first line that left the screen after `offset`, or `None` if it
    /// is forgotten. Lines leave in order, so this is a binary search.
    pub(super) fn after(&self, offset: u64) -> Option<u64> {
        if self.forgot.is_some_and(|left| left > offset) {
            return None;
        }
        let index = self.lines.partition_point(|line| line.left <= offset);
        Some(self.start() + index as u64)
    }

    /// The lines from number `from`, until `max` bytes of text are full.
    /// A caller that asks for a forgotten line starts at the oldest.
    pub(super) fn read(&self, from: u64, max: usize) -> Vec<Kept> {
        #[expect(clippy::cast_possible_truncation, reason = "at most `most_lines`")]
        let skip = from.saturating_sub(self.start()) as usize;
        let mut at: usize = self.lines.iter().take(skip).map(|l| l.len as usize).sum();
        let mut out = Vec::new();
        let mut taken = 0;
        for line in self.lines.iter().skip(skip) {
            let len = line.len as usize;
            if taken > 0 && taken + len > max {
                break;
            }
            taken += len;
            out.push(Kept {
                bytes: self.text.range(at..at + len).copied().collect(),
                wrapped: line.wrapped,
                bare: line.bare,
            });
            at += len;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(kept: &[Kept]) -> Vec<String> {
        kept.iter()
            .map(|k| String::from_utf8(k.bytes.clone()).unwrap())
            .collect()
    }

    #[test]
    fn it_keeps_the_newest_lines_within_its_bytes() {
        let mut history = History::new(20);
        for n in 0..10_u64 {
            history.push(&format!("line{n}"), n == 8, false, n * 10);
        }
        assert_eq!((history.start(), history.end()), (6, 10));
        let kept = history.read(0, usize::MAX);
        assert_eq!(text(&kept), ["line6", "line7", "line8", "line9"]);
        assert!(kept[2].wrapped && !kept[3].wrapped);
        assert_eq!(text(&history.read(7, 10)), ["line7", "line8"]);
        assert_eq!(text(&history.read(10, 10)), [""; 0]);
        // A line longer than one read still goes out, on its own.
        assert_eq!(text(&history.read(7, 1)), ["line7"]);
    }

    #[test]
    fn it_comes_back_as_it_was_and_a_broken_one_not_at_all() {
        let mut history = History::new(20);
        for n in 0..10_u64 {
            history.push(&format!("line{n}"), n == 8, n == 7, n * 10);
        }
        let (state, text, lines) = history.save();
        let back = History::load(&state, text.clone(), &lines).unwrap();
        assert_eq!(back.read(0, usize::MAX), history.read(0, usize::MAX));
        assert_eq!((back.start(), back.end()), (6, 10));
        for offset in 0..100 {
            assert_eq!(back.after(offset), history.after(offset));
        }
        assert_eq!(back.save(), (state.clone(), text.clone(), lines.clone()));
        assert!(History::load(&state, text.clone(), &lines[1..]).is_none());
        assert!(History::load(&state, text.clone(), &lines[LINE..]).is_none());
        assert!(History::load(&state, text[1..].to_vec(), &lines).is_none());
        let few = HistoryState { added: 3, ..state };
        assert!(History::load(&few, text.clone(), &lines).is_none());
        let small = HistoryState { limit: 19, ..few };
        assert!(History::load(&small, text, &lines).is_none());
    }

    #[test]
    fn it_finds_what_a_reader_missed() {
        let mut history = History::new(20);
        assert_eq!(history.after(0), Some(0));
        for n in 0..10_u64 {
            history.push(&format!("line{n}"), false, false, n * 10);
        }
        // Line 5, which left at 50, is forgotten.
        assert_eq!(history.after(49), None);
        assert_eq!(history.after(50), Some(6));
        assert_eq!(history.after(75), Some(8));
        assert_eq!(history.after(90), Some(10));
    }

    #[test]
    fn a_line_over_the_limit_and_a_clear_leave_nothing() {
        let mut history = History::new(20);
        history.push("a", false, false, 1);
        history.push(&"x".repeat(21), false, false, 2);
        assert_eq!((history.start(), history.end()), (2, 2));
        assert_eq!(history.after(1), None);
        history.clear();
        assert_eq!((history.start(), history.end()), (0, 0));
        assert_eq!(history.after(0), Some(0));
    }

    #[test]
    fn the_line_count_is_bounded_too() {
        let mut history = History::new(BYTES);
        for n in 0..LINES as u64 + 5 {
            history.push("", false, false, n);
        }
        assert_eq!(history.start(), 5);
    }

    #[test]
    fn a_higher_limit_keeps_more_short_lines_also_in_the_next_release() {
        let mut history = History::new(3 * BYTES);
        for n in 0..3 * LINES as u64 + 5 {
            history.push("", false, false, n);
        }
        assert_eq!(history.start(), 5);
        let (state, text, lines) = history.save();
        let next = History::load(&state, text, &lines).unwrap();
        assert_eq!((next.start(), next.end()), (5, 3 * LINES as u64 + 5));
    }
}
