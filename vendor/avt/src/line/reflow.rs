//! Wrapping one logical line again at another width.

use super::Line;
use crate::anchor::Mark;
use crate::cell::{Cell, Occupancy};
use crate::pen::Pen;
use std::iter::Peekable;

/// Joins the rows of one logical line and cuts them at `cols`. Rows are
/// unpacked one at a time, so a packed screen never holds a dense copy.
pub(crate) struct Reflow<I: Iterator<Item = Line>> {
    rows: Peekable<I>,
    cols: usize,
    /// Joined cells; those before `start` have been returned.
    cells: Vec<Cell>,
    start: usize,
    /// Anchors of the joined cells, counted from `start`.
    marks: Vec<Mark>,
    finished: bool,
}

impl<I: Iterator<Item = Line>> Reflow<I> {
    pub fn new(rows: impl IntoIterator<Item = Line, IntoIter = I>, cols: usize) -> Self {
        Self {
            rows: rows.into_iter().peekable(),
            cols,
            cells: Vec::new(),
            start: 0,
            marks: Vec::new(),
            finished: false,
        }
    }

    fn join(&mut self, mut row: Line) {
        row.unpack();
        let len = match self.rows.peek() {
            None => row.text_len(),
            // The cell a wide glyph left empty when it wrapped early is not
            // part of the text.
            Some(next)
                if row.len() > 1
                    && row.cells[row.len() - 1].is_empty()
                    && next.cell_at(0).occupancy() == Occupancy::WideHead =>
            {
                row.len() - 1
            }
            Some(_) => row.len(),
        };
        self.cells.drain(..std::mem::take(&mut self.start));
        let offset = self.cells.len();
        self.cells.extend_from_slice(&row.cells[..len]);
        self.marks
            .extend(row.marks.into_iter().filter(Mark::live).map(|mut mark| {
                mark.col += offset;
                mark
            }));
    }

    /// The next `len` cells as a row, with the anchors in them.
    fn cut(&mut self, len: usize) -> Line {
        let mut cells = Vec::with_capacity(self.cols);
        cells.extend_from_slice(&self.cells[self.start..self.start + len]);
        cells.resize(self.cols, Cell::blank(Pen::default()));
        self.start += len;
        let marks = if self.finished {
            std::mem::take(&mut self.marks)
        } else {
            let mut kept = Vec::new();
            for mark in std::mem::take(&mut self.marks) {
                if mark.col < len {
                    kept.push(mark);
                } else {
                    self.marks.push(Mark {
                        col: mark.col - len,
                        ..mark
                    });
                }
            }
            kept
        };
        Line {
            used: cells.len(),
            cells,
            packed: None,
            wrapped: !self.finished,
            marks,
        }
    }
}

impl<I: Iterator<Item = Line>> Iterator for Reflow<I> {
    type Item = Line;

    fn next(&mut self) -> Option<Line> {
        if self.finished {
            return None;
        }
        while self.cells.len() - self.start <= self.cols {
            match self.rows.next() {
                Some(row) => self.join(row),
                None => break,
            }
        }
        let head = self.start;
        // A wide pair cannot fit on a one-column row, even after wrapping.
        if self.cols == 1
            && let [first, second, ..] = &mut self.cells[head..]
            && first.occupancy() == Occupancy::WideHead
        {
            let blank = Cell::blank(*first.pen());
            (*first, *second) = (blank, blank);
            self.marks.retain(|mark| mark.col > 1);
        }
        let waiting = self.cells.len() - head;
        if waiting <= self.cols {
            self.finished = true;
            return Some(self.cut(waiting));
        }
        let split = self.cells[head + self.cols - 1].occupancy() == Occupancy::WideHead;
        Some(self.cut(self.cols - usize::from(split)))
    }
}
