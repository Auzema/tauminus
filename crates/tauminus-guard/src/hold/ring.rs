// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The newest output of the program, addressed by its offset since the
//! start, and the sizes the terminal had along it.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use tauminus_domain::TerminalSize;

/// Resizes kept. A reader that is behind an older one gets a snapshot.
const MARKS: usize = 64;
/// What a quiet shell gets. The ring doubles from here.
const FIRST: usize = 4 * 1024;

/// A resize, and how many came before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Mark {
    pub(super) number: u64,
    pub(super) offset: u64,
    pub(super) size: TerminalSize,
}

/// Where a reader is: the bytes and the resizes it has taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Position {
    pub(super) offset: u64,
    pub(super) mark: u64,
}

/// What comes next at a [`Position`].
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Next {
    Nothing,
    Bytes(Vec<u8>),
    Resized(TerminalSize),
    /// The ring no longer holds it.
    Lost,
}

/// A ring without its bytes, for the holder's next release. Fields are only
/// ever added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct RingState {
    pub(super) end: u64,
    first: (u16, u16),
    /// Offset, columns and rows, for the newest resizes.
    marks: Vec<(u64, u16, u16)>,
    marked: u64,
}

#[derive(Debug)]
pub(super) struct Ring {
    bytes: VecDeque<u8>,
    limit: usize,
    /// The offset after the last byte.
    end: u64,
    /// The size before the first resize.
    first: TerminalSize,
    marks: VecDeque<Mark>,
    /// Resizes ever made.
    marked: u64,
}

impl Ring {
    pub(super) fn new(limit: usize, first: TerminalSize) -> Self {
        Self {
            first,
            bytes: VecDeque::new(),
            limit,
            end: 0,
            marks: VecDeque::new(),
            marked: 0,
        }
    }

    pub(super) fn save(&self) -> (RingState, Vec<u8>) {
        let state = RingState {
            end: self.end,
            first: (self.first.cols(), self.first.rows()),
            marks: self
                .marks
                .iter()
                .map(|m| (m.offset, m.size.cols(), m.size.rows()))
                .collect(),
            marked: self.marked,
        };
        (state, self.bytes.iter().copied().collect())
    }

    /// `None` when the parts do not belong together.
    pub(super) fn load(state: &RingState, bytes: Vec<u8>, limit: usize) -> Option<Self> {
        let known = state.marks.len();
        let oldest = state.marked.checked_sub(known as u64)?;
        let in_order = state.marks.is_sorted_by_key(|m| m.0);
        let last = state.marks.last().map_or(0, |m| m.0);
        if bytes.len() > limit
            || bytes.len() as u64 > state.end
            || known > MARKS
            || !in_order
            || last > state.end
        {
            return None;
        }
        let marks = (oldest..)
            .zip(&state.marks)
            .map(|(number, &(offset, cols, rows))| {
                let size = TerminalSize::new(cols, rows).ok()?;
                Some(Mark {
                    number,
                    offset,
                    size,
                })
            })
            .collect::<Option<_>>()?;
        Some(Self {
            bytes: bytes.into(),
            limit,
            end: state.end,
            first: TerminalSize::new(state.first.0, state.first.1).ok()?,
            marks,
            marked: state.marked,
        })
    }

    /// An empty ring for the output from `end` on.
    pub(super) fn from(end: u64, limit: usize, size: TerminalSize) -> Self {
        Self {
            end,
            ..Self::new(limit, size)
        }
    }

    pub(super) fn end(&self) -> u64 {
        self.end
    }

    pub(super) fn start(&self) -> u64 {
        self.end - self.bytes.len() as u64
    }

    /// The position after everything.
    pub(super) fn tail(&self) -> Position {
        Position {
            offset: self.end,
            mark: self.marked,
        }
    }

    /// The position of the oldest byte kept.
    pub(super) fn head(&self) -> Position {
        let start = self.start();
        let later = self.marks.iter().filter(|m| m.offset > start).count();
        Position {
            offset: start,
            mark: self.marked - later as u64,
        }
    }

    /// The position of a reader that has taken every byte before `offset`
    /// and the resize there. `None` if that is not in the ring, a resize
    /// after `offset` is no longer known, or there were several at `offset`:
    /// the reader may have left between them.
    pub(super) fn at(&self, offset: u64) -> Option<Position> {
        if offset < self.start() || offset > self.end {
            return None;
        }
        let later = self
            .marks
            .iter()
            .rev()
            .take_while(|m| m.offset > offset)
            .count();
        let here = self.marks.iter().filter(|m| m.offset == offset).count();
        if here > 1 {
            return None;
        }
        // With every known resize after `offset`, a forgotten one may be too.
        if later == self.marks.len() && self.marked > later as u64 {
            return None;
        }
        Some(Position {
            offset,
            mark: self.marked - later as u64,
        })
    }

    /// As [`at`](Self::at), for a reader that may be told of the last resizes
    /// before `offset` once more.
    pub(super) fn near(&self, offset: u64) -> Option<Position> {
        self.at(offset).or_else(|| {
            let from = self.marks.iter().filter(|m| m.offset >= offset).count();
            let known = offset >= self.start() && offset <= self.end;
            (known && from < self.marks.len()).then(|| Position {
                offset,
                mark: self.marked - from as u64,
            })
        })
    }

    /// The size a reader at `position` has the terminal in, if that resize
    /// is still known.
    pub(super) fn size_at(&self, position: Position) -> Option<TerminalSize> {
        let Some(last) = position.mark.checked_sub(1) else {
            return Some(self.first);
        };
        self.marks.iter().find(|m| m.number == last).map(|m| m.size)
    }

    /// Appends output, dropping the oldest. O(n) amortised.
    pub(super) fn push(&mut self, bytes: &[u8]) {
        self.end += bytes.len() as u64;
        let bytes = &bytes[bytes.len().saturating_sub(self.limit)..];
        let need = self.bytes.len() + bytes.len();
        if need > self.bytes.capacity() {
            // `VecDeque` would round up past the limit.
            let target = need.next_power_of_two().max(FIRST).min(self.limit);
            self.bytes
                .reserve_exact(target.saturating_sub(self.bytes.len()));
        }
        let excess = need.saturating_sub(self.limit);
        self.bytes.drain(..excess);
        self.bytes.extend(bytes);
    }

    /// Records that the terminal has `size` from here on.
    pub(super) fn resize(&mut self, size: TerminalSize) {
        if self.marks.len() == MARKS {
            self.marks.pop_front();
        }
        self.marks.push_back(Mark {
            number: self.marked,
            offset: self.end,
            size,
        });
        self.marked += 1;
    }

    /// What follows `position`, at most `max` bytes, never across a resize.
    pub(super) fn next(&self, position: Position, max: usize) -> Next {
        if position.offset < self.start() {
            return Next::Lost;
        }
        let mark = if position.mark < self.marked {
            let oldest = self.marked - self.marks.len() as u64;
            let Some(index) = position.mark.checked_sub(oldest) else {
                return Next::Lost;
            };
            #[expect(clippy::cast_possible_truncation, reason = "below MARKS")]
            Some(self.marks[index as usize])
        } else {
            None
        };
        if let Some(mark) = mark
            && mark.offset <= position.offset
        {
            return Next::Resized(mark.size);
        }
        let until = mark.map_or(self.end, |m| m.offset);
        let bytes = self.copy(position.offset, until, max);
        if bytes.is_empty() {
            Next::Nothing
        } else {
            Next::Bytes(bytes)
        }
    }

    fn copy(&self, from: u64, until: u64, max: usize) -> Vec<u8> {
        #[expect(clippy::cast_possible_truncation, reason = "both are in the ring")]
        let (skip, take) = (
            (from - self.start()) as usize,
            ((until - from) as usize).min(max),
        );
        let (a, b) = self.bytes.as_slices();
        let mut out = Vec::with_capacity(take);
        if skip < a.len() {
            out.extend_from_slice(&a[skip..a.len().min(skip + take)]);
        }
        let rest = take - out.len();
        let skip = skip.saturating_sub(a.len());
        out.extend_from_slice(&b[skip..skip + rest]);
        out
    }

    /// Everything from `offset` on, `None` when some of it is gone.
    pub(super) fn since(&self, offset: u64) -> Option<Vec<u8>> {
        let known = (self.start()..=self.end).contains(&offset);
        known.then(|| self.copy(offset, self.end, usize::MAX))
    }

    /// Keeps only what a client that is almost done still needs.
    pub(super) fn shrink(&mut self) {
        let excess = self.bytes.len().saturating_sub(FIRST);
        self.bytes.drain(..excess);
        self.bytes.shrink_to_fit();
    }

    #[cfg(test)]
    pub(super) fn capacity(&self) -> usize {
        self.bytes.capacity()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn size(cols: u16, rows: u16) -> TerminalSize {
        TerminalSize::new(cols, rows).unwrap()
    }

    #[test]
    fn a_ring_comes_back_as_it_was_and_a_broken_one_not_at_all() {
        let mut ring = Ring::new(16, size(80, 24));
        for n in 0..100 {
            ring.push(b"abc");
            ring.resize(size(10 + n, 5));
        }
        let (state, bytes) = ring.save();
        let back = Ring::load(&state, bytes.clone(), 16).unwrap();
        assert_eq!((back.head(), back.tail()), (ring.head(), ring.tail()));
        for offset in 280..=301 {
            assert_eq!(back.at(offset), ring.at(offset), "{offset}");
        }
        let mut at = ring.head();
        while ring.next(at, 5) != Next::Nothing {
            let next = back.next(at, 5);
            assert_eq!(next, ring.next(at, 5));
            match next {
                Next::Bytes(bytes) => at.offset += bytes.len() as u64,
                _ => at.mark += 1,
            }
        }
        let broken = |change: &dyn Fn(&mut RingState)| {
            let mut state = state.clone();
            change(&mut state);
            Ring::load(&state, bytes.clone(), 16).is_none()
        };
        assert!(Ring::load(&state, vec![0; 17], 16).is_none());
        assert!(broken(&|s| s.end = 3));
        assert!(broken(&|s| s.marked = 3));
        assert!(broken(&|s| s.first = (0, 5)));
        assert!(broken(&|s| s.marks[3].1 = 0));
        assert!(broken(&|s| s.marks[3].0 = 900));
        assert!(broken(&|s| s.marks = vec![(1, 1, 1); 65]));
    }

    #[test]
    fn a_reader_gets_every_byte_and_resize_in_order() {
        let mut ring = Ring::new(16, size(80, 24));
        let start = ring.tail();
        ring.push(b"abc");
        ring.resize(size(10, 5));
        ring.resize(size(20, 5));
        ring.push(b"defg");
        let mut at = start;
        let mut seen = Vec::new();
        loop {
            match ring.next(at, 2) {
                Next::Bytes(bytes) => {
                    at.offset += bytes.len() as u64;
                    seen.push(String::from_utf8(bytes).unwrap());
                }
                Next::Resized(to) => {
                    at.mark += 1;
                    seen.push(to.cols().to_string());
                }
                Next::Nothing => break,
                Next::Lost => panic!("still in the ring"),
            }
        }
        assert_eq!(seen, ["ab", "c", "10", "20", "de", "fg"]);
        assert_eq!(at, ring.tail());
        // It may have left between the two resizes at three.
        assert_eq!(ring.at(3), None);
        assert_eq!(ring.head().mark, 0);
        assert_eq!(ring.at(2).unwrap().mark, 0);
        assert_eq!(ring.at(8), None);
        // One that left between the bytes and a resize there learns of it.
        ring.resize(size(30, 5));
        assert_eq!(ring.size_at(ring.at(7).unwrap()), Some(size(30, 5)));
        assert_eq!(ring.size_at(ring.at(2).unwrap()), Some(size(80, 24)));
    }

    #[test]
    fn it_keeps_the_newest_bytes_and_grows_only_as_needed() {
        let mut ring = Ring::new(100_000, size(80, 24));
        ring.push(b"$ ");
        assert!(ring.capacity() <= 2 * FIRST);
        let mut all = b"$ ".to_vec();
        for n in 0..5000_u32 {
            let line = format!("{n} line\r\n");
            ring.push(line.as_bytes());
            all.extend_from_slice(line.as_bytes());
        }
        assert_eq!(ring.end(), all.len() as u64);
        assert_eq!(ring.next(ring.head(), usize::MAX), Next::Bytes(all.clone()));
        ring.push(&vec![b'x'; 250_000]);
        assert_eq!(ring.end() - ring.start(), 100_000);
        assert!(ring.capacity() <= 131_072, "{}", ring.capacity());
        let at = Position { offset: 0, mark: 0 };
        assert_eq!(ring.next(at, 10), Next::Lost);
    }

    #[test]
    fn a_reader_behind_a_forgotten_resize_is_lost() {
        let mut ring = Ring::new(4096, size(80, 24));
        ring.push(b"a");
        let behind = ring.tail();
        for cols in 1..=65 {
            ring.push(b"b");
            ring.resize(size(cols, 5));
        }
        // Where in these bytes the forgotten one belongs is not known.
        assert_eq!(ring.next(behind, 1), Next::Lost);
        assert_eq!(ring.at(1), None);
        assert_eq!(ring.at(2).map(|p| p.mark), None);
        assert_eq!(ring.at(3).map(|p| p.mark), Some(2));
    }
}
