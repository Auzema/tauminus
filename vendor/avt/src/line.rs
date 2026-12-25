use crate::anchor::{Anchor, Mark};
use crate::cell::{Cell, Combined, Occupancy, Overflow};
use crate::engine::{as_u16, to_sgr, to_sgr_diff};
use crate::parser::{self, ElScope, Function};
use crate::pen::Pen;
use std::borrow::Cow;
use std::collections::{HashMap, hash_map::Entry};
use std::mem::size_of_val;
use std::ops::{Index, Range, RangeFull};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

mod glyphs;
mod reflow;
use glyphs::GlyphSpan;
pub(crate) use reflow::Reflow;

// Shared by both zero-scrollback checkpoint buffers. Cells outside the stored
// span have exactly the same glyph, occupancy and pen as the fill cell.
#[derive(Debug)]
pub(crate) struct CellBudget {
    limit: usize,
    used: AtomicUsize,
    exhausted: AtomicBool,
}

impl CellBudget {
    pub fn new(limit: usize) -> Arc<Self> {
        Arc::new(Self {
            limit,
            used: AtomicUsize::new(0),
            exhausted: AtomicBool::new(false),
        })
    }

    pub fn limit(&self) -> usize {
        self.limit
    }

    pub fn available(&self) -> bool {
        !self.exhausted.load(Ordering::Relaxed)
    }

    pub fn exhaust(&self) {
        self.exhausted.store(true, Ordering::Relaxed);
    }
}

// Repeated cells in a dense row often differ only by one glyph. A small
// row-local palette preserves the full Cell, including its pen and wide tail.
// A fixed palette limit bounds the search on every row edit.
enum PackedSpan {
    Direct(Box<[Cell]>),
    Indexed {
        palette: Box<[Cell]>,
        indices: Box<[u8]>,
    },
    Glyphs(Box<GlyphSpan>),
}

impl PackedSpan {
    fn from_cells(cells: &[Cell]) -> Self {
        // Short sparse spans cost less to copy. A byte index limits the
        // temporary lookup to at most 256 complete cells, even on a 2000-column row.
        if cells.len() < 16 {
            return Self::Direct(cells.into());
        }
        let mut lookup = HashMap::new();
        let mut palette = Vec::new();
        let mut indices = Vec::with_capacity(cells.len());
        for cell in cells {
            let index = match lookup.entry(*cell) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let Ok(index) = u8::try_from(palette.len()) else {
                        return GlyphSpan::pack(cells).map_or_else(
                            || Self::Direct(cells.into()),
                            |span| Self::Glyphs(Box::new(span)),
                        );
                    };
                    palette.push(*cell);
                    *entry.insert(index)
                }
            };
            indices.push(index);
        }
        if size_of_val(palette.as_slice()) + indices.len() >= size_of_val(cells) {
            return Self::Direct(cells.into());
        }
        Self::Indexed {
            palette: palette.into_boxed_slice(),
            indices: indices.into_boxed_slice(),
        }
    }

    fn bytes(&self) -> usize {
        match self {
            Self::Direct(cells) => size_of_val(&**cells),
            Self::Indexed { palette, indices } => size_of_val(&**palette) + indices.len(),
            Self::Glyphs(span) => span.bytes(),
        }
    }

    fn restore(&self, target: &mut [Cell]) {
        match self {
            Self::Direct(cells) => target[..cells.len()].copy_from_slice(cells),
            Self::Indexed { palette, indices } => {
                for (cell, &i) in target.iter_mut().zip(indices.iter()) {
                    *cell = palette[usize::from(i)];
                }
            }
            Self::Glyphs(span) => span.restore(target),
        }
    }

    fn is_blank(&self) -> bool {
        match self {
            Self::Direct(cells) => cells.iter().all(Cell::is_default),
            Self::Indexed { palette, .. } => palette.iter().all(Cell::is_default),
            // This representation is considered only after 256 distinct cells.
            Self::Glyphs(_) => false,
        }
    }
}

struct PackedCells {
    width: usize,
    start: usize,
    fill: Cell,
    span: PackedSpan,
    budget: Arc<CellBudget>,
    charged: usize,
    // Borrowing a dense slice or indexing a glyph-packed cell by reference
    // caches the expanded row. Host cell reads and repaint avoid this cache.
    inspection: OnceLock<Vec<Cell>>,
}

impl PackedCells {
    fn expand(&self) -> Vec<Cell> {
        let mut cells = vec![self.fill; self.width];
        self.span.restore(&mut cells[self.start..]);
        cells
    }

    fn cell(&self, col: usize) -> &Cell {
        assert!(col < self.width);
        let Some(i) = col.checked_sub(self.start) else {
            return &self.fill;
        };
        match &self.span {
            PackedSpan::Direct(cells) => cells.get(i).unwrap_or(&self.fill),
            PackedSpan::Indexed { palette, indices } => indices
                .get(i)
                .map_or(&self.fill, |&n| &palette[usize::from(n)]),
            PackedSpan::Glyphs(span) if i < span.len() => {
                &self.inspection.get_or_init(|| self.expand())[col]
            }
            PackedSpan::Glyphs(_) => &self.fill,
        }
    }
}

impl Drop for PackedCells {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(self.charged, Ordering::Relaxed);
    }
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum CharWidth {
    Single,
    Double,
}

impl CharWidth {
    fn as_usize(self) -> usize {
        match self {
            CharWidth::Single => 1,
            CharWidth::Double => 2,
        }
    }
}

pub struct Line {
    cells: Vec<Cell>,
    // Every cell from here to the end is the same blank cell, so clearing the
    // row again touches only what was written. A dense row never written
    // past column 10 costs 10 cells to reuse, whatever its width.
    used: usize,
    packed: Option<Arc<PackedCells>>,
    pub(crate) wrapped: bool,
    pub(crate) marks: Vec<Mark>,
}

// Frames and evicted-line copies are visual values, not tracking registrations.
impl Clone for Line {
    fn clone(&self) -> Self {
        Self {
            cells: self.cells.clone(),
            used: self.used,
            packed: self.packed.clone(),
            wrapped: self.wrapped,
            marks: Vec::new(),
        }
    }
}

impl PartialEq for Line {
    fn eq(&self, other: &Self) -> bool {
        self.cells() == other.cells() && self.wrapped == other.wrapped
    }
}

impl Line {
    pub(crate) fn blank(cols: usize, pen: Pen) -> Self {
        Line {
            cells: vec![Cell::blank(pen); cols],
            used: 0,
            packed: None,
            wrapped: false,
            marks: Vec::new(),
        }
    }

    pub(crate) fn pack(&mut self, budget: &Arc<CellBudget>) {
        if self.packed.is_some() {
            return;
        }
        let width = self.cells.len();
        let head = self.cells.first().copied().unwrap_or_default();
        let tail = self.cells.last().copied().unwrap_or_default();
        let leading = self.cells.iter().take_while(|cell| **cell == head).count();
        let trailing = self
            .cells
            .iter()
            .rev()
            .take_while(|cell| **cell == tail)
            .count();
        let (fill, start, end) = if head == tail {
            (head, leading, width.saturating_sub(trailing).max(leading))
        } else if leading >= trailing {
            (head, leading, width)
        } else {
            (tail, 0, width - trailing)
        };
        let span = PackedSpan::from_cells(&self.cells[start..end]);
        let bytes = size_of::<PackedCells>() + 2 * size_of::<usize>() + span.bytes();
        let (fill, span, charged) = if bytes
            <= budget
                .limit
                .saturating_sub(budget.used.load(Ordering::Relaxed))
        {
            budget.used.fetch_add(bytes, Ordering::Relaxed);
            (fill, span, bytes)
        } else {
            // The entire model is now unavailable. Keep a compact blank row
            // so finishing a bulk operation cannot expand a grid.
            budget.exhaust();
            (Cell::default(), PackedSpan::Direct(Box::default()), 0)
        };
        self.cells = Vec::new();
        self.packed = Some(Arc::new(PackedCells {
            width,
            start,
            fill,
            span,
            budget: budget.clone(),
            charged,
            inspection: OnceLock::new(),
        }));
    }

    pub(crate) fn unpack(&mut self) {
        if let Some(packed) = self.packed.take() {
            self.cells = packed.expand();
            self.used = self.cells.len();
        }
    }

    pub(crate) fn expanded(&self) -> Cow<'_, Self> {
        if self.packed.is_none() {
            Cow::Borrowed(self)
        } else {
            let mut line = self.clone();
            line.unpack();
            Cow::Owned(line)
        }
    }

    /// Makes the row a copy of `blank`, a row of the same width.
    pub(crate) fn reset(&mut self, blank: &[Cell]) {
        self.marks.clear();
        let width = self.cells.len();
        let end = if self.used < width && self.cells.last() == blank.last() {
            self.used
        } else {
            width
        };
        self.cells[..end].copy_from_slice(&blank[..end]);
        self.used = 0;
        self.wrapped = false;
    }

    pub(crate) fn clear(&mut self, range: Range<usize>, pen: &Pen) {
        if range.start == self.len() {
            return;
        }

        let width = self.len();

        let start =
            if range.start < width && self.cells[range.start].occupancy() == Occupancy::WideTail {
                range.start - 1
            } else {
                range.start
            };

        let end = if range.end < width && self.cells[range.end].occupancy() == Occupancy::WideTail {
            range.end + 1
        } else {
            range.end
        };

        self.marks
            .retain(|mark| mark.live() && !(start <= mark.col && (mark.col < end || end == width)));

        self.cells[start..end].fill(Cell::blank(*pen));
        self.used = if end == width {
            start
        } else {
            self.used.max(end)
        };
    }

    /// Adds a combining mark to the cell at `col`.
    pub(crate) fn combine(&mut self, col: usize, ch: char, overflow: &mut Overflow) -> Combined {
        self.used = self.used.max(col + 1);
        self.cells[col].combine(ch, overflow)
    }

    /// Overwrites whole cells. The caller keeps wide pairs intact.
    pub(crate) fn fill(&mut self, range: Range<usize>, cell: Cell) {
        self.used = self.used.max(range.end);
        self.cells[range].fill(cell);
    }

    /// The cells of a dense row; none for a packed one.
    pub(crate) fn dense_cells(&self) -> &[Cell] {
        &self.cells
    }

    #[cfg(test)]
    pub(crate) fn assert_unused_tail(&self) {
        if let Some(last) = self.cells.last() {
            assert!(self.used <= self.cells.len());
            assert!(
                self.cells[self.used..]
                    .iter()
                    .all(|cell| cell == last && cell.is_empty()),
                "a cell past the used prefix was written"
            );
        }
    }

    pub(crate) fn print(&mut self, col: usize, ch: char, pen: Pen) -> Option<usize> {
        // A wide glyph can also repair the cell after its tail.
        self.used = self.used.max((col + 3).min(self.cells.len()));
        let cell_occupancy = self.cells[col].occupancy();
        let char_width = self.char_display_width(ch);
        let remaining_cols = self.len() as isize - 1 - col as isize;

        match (cell_occupancy, char_width, remaining_cols) {
            (Occupancy::Single, CharWidth::Single, _) => {
                self.cells[col].set(ch, Occupancy::Single, pen);
            }

            (Occupancy::Single, CharWidth::Double, 0) => {
                return None;
            }

            (Occupancy::Single, CharWidth::Double, 1) => {
                debug_assert_eq!(self.cells[col + 1].occupancy(), Occupancy::Single);

                self.cells[col].set(ch, Occupancy::WideHead, pen);
                self.cells[col + 1].set(' ', Occupancy::WideTail, pen);
            }

            (Occupancy::Single, CharWidth::Double, _right) => {
                self.cells[col].set(ch, Occupancy::WideHead, pen);

                if self.cells[col + 1].occupancy() == Occupancy::WideHead {
                    self.cells[col + 2] = Cell::blank(pen);
                }

                self.cells[col + 1].set(' ', Occupancy::WideTail, pen);
            }

            (Occupancy::WideHead, CharWidth::Single, right) => {
                debug_assert!(right >= 1);
                debug_assert_eq!(self.cells[col + 1].occupancy(), Occupancy::WideTail);

                self.cells[col].set(ch, Occupancy::Single, pen);
                self.cells[col + 1] = Cell::blank(pen);
            }

            (Occupancy::WideHead, CharWidth::Double, right) => {
                debug_assert!(right >= 1);
                debug_assert_eq!(self.cells[col + 1].occupancy(), Occupancy::WideTail);

                self.cells[col].set(ch, Occupancy::WideHead, pen);
                self.cells[col + 1].set(' ', Occupancy::WideTail, pen);
            }

            (Occupancy::WideTail, CharWidth::Single, _right) => {
                debug_assert!(col > 0);
                debug_assert_eq!(self.cells[col - 1].occupancy(), Occupancy::WideHead);

                self.cells[col - 1] = Cell::blank(pen);
                self.cells[col].set(ch, Occupancy::Single, pen);
            }

            (Occupancy::WideTail, CharWidth::Double, 0) => {
                debug_assert!(col > 0);
                debug_assert_eq!(self.cells[col - 1].occupancy(), Occupancy::WideHead);

                return None;
            }

            (Occupancy::WideTail, CharWidth::Double, 1) => {
                debug_assert!(col > 0);
                debug_assert_eq!(self.cells[col - 1].occupancy(), Occupancy::WideHead);

                self.cells[col - 1] = Cell::blank(pen);
                self.cells[col].set(ch, Occupancy::WideHead, pen);
                self.cells[col + 1].set(' ', Occupancy::WideTail, pen);
            }

            (Occupancy::WideTail, CharWidth::Double, _right) => {
                debug_assert!(col > 0);
                debug_assert_eq!(self.cells[col - 1].occupancy(), Occupancy::WideHead);

                self.cells[col - 1] = Cell::blank(pen);
                self.cells[col].set(ch, Occupancy::WideHead, pen);

                if self.cells[col + 1].occupancy() == Occupancy::WideHead {
                    self.cells[col + 2] = Cell::blank(pen);
                }

                self.cells[col + 1].set(' ', Occupancy::WideTail, pen);
            }
        }

        Some(char_width.as_usize())
    }

    pub(crate) fn shift_right(&mut self, col: usize, n: usize, pen: Pen) {
        self.used = self.cells.len();
        let col = col.min(self.len() - 1);
        let width = self.len();

        self.marks.retain_mut(|mark| {
            if mark.col > col {
                mark.col += n;

                if mark.col >= width {
                    return false;
                }
            }

            mark.live()
        });

        let cur_cell = &mut self.cells[col];

        if cur_cell.occupancy() == Occupancy::WideTail {
            self.marks.retain(|mark| mark.col != col - 1);
            *cur_cell = Cell::blank(pen);
            self.cells[col - 1] = Cell::blank(pen);
        }

        self.cells[col..].rotate_right(n);

        let cur_cell = &mut self.cells[col];

        if cur_cell.occupancy() == Occupancy::WideTail {
            self.marks.retain(|mark| mark.col != width - 1);
            *cur_cell = Cell::blank(pen);

            *self.cells.last_mut().unwrap() = Cell::blank(pen);
        }
    }

    pub(crate) fn delete(&mut self, col: usize, n: usize, pen: &Pen) {
        self.used = self.cells.len();
        self.marks.retain_mut(|mark| {
            if (col..col + n).contains(&mark.col) {
                return false;
            }

            if mark.col >= col + n {
                mark.col -= n;
            }

            mark.live()
        });

        if self.cells[col].occupancy() == Occupancy::WideTail {
            self.marks.retain(|mark| mark.col != col - 1);
            self.cells[col - 1] = Cell::blank(*pen);
        }

        self.cells[col..].rotate_left(n);

        let cur_cell = &mut self.cells[col];

        if cur_cell.occupancy() == Occupancy::WideTail {
            self.marks.retain(|mark| mark.col != col);
            *cur_cell = Cell::blank(*pen);
        }

        let fill_start = self.cells.len() - n;
        self.cells[fill_start..].fill(Cell::blank(*pen));
    }

    /// Resizes a row without reflow, preserving its soft-wrap relationship.
    pub(crate) fn resize(&mut self, len: usize) {
        debug_assert!(len > 0);

        if len < self.len() {
            let pen = *self.cells[len - 1].pen();
            self.clear(len..self.len(), &pen);
            self.cells.truncate(len);
        } else {
            self.expand(len);
        }
    }

    /// Counts every cell as written, after an operation that moved cells
    /// between rows.
    pub(crate) fn mark_all_used(&mut self) {
        self.used = self.cells.len();
    }

    fn expand(&mut self, len: usize) {
        let filler = std::iter::repeat_n(Cell::blank(Pen::default()), len - self.len());
        self.cells.extend(filler);
    }

    /// Resizes a row whose text fits in `len` columns.
    pub(crate) fn fit(&mut self, len: usize) {
        self.cells.truncate(len);
        self.expand(len);
    }

    pub fn len(&self) -> usize {
        self.packed.as_ref().map_or(self.cells.len(), |p| p.width)
    }

    pub(crate) fn anchor_column(&self, anchor: &Anchor) -> Option<usize> {
        self.marks
            .iter()
            .find(|mark| mark.matches(anchor))
            .map(|mark| mark.col)
    }

    pub(crate) fn split_marks(&mut self, col: usize) -> Vec<Mark> {
        let mut rest = Vec::new();

        self.marks.retain_mut(|mark| {
            if !mark.live() {
                return false;
            }

            if mark.col >= col {
                rest.push(Mark {
                    token: mark.token.clone(),
                    col: mark.col - col,
                });

                false
            } else {
                true
            }
        });

        rest
    }

    pub(crate) fn clip_marks(&mut self) {
        let width = self.len();
        self.marks.retain(|mark| mark.live() && mark.col <= width);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Read one cell by value without materializing a packed row's dense slice.
    pub fn cell_at(&self, col: usize) -> Cell {
        if let Some(packed) = &self.packed
            && let PackedSpan::Glyphs(span) = &packed.span
        {
            assert!(col < packed.width);
            return col
                .checked_sub(packed.start)
                .and_then(|i| span.get(i))
                .unwrap_or(packed.fill);
        }
        self[col]
    }

    pub fn cells(&self) -> &[Cell] {
        self.packed
            .as_ref()
            .map_or(&self.cells, |p| p.inspection.get_or_init(|| p.expand()))
    }

    /// Whether this row continues onto the next row through a soft wrap.
    pub fn is_wrapped(&self) -> bool {
        self.wrapped
    }

    pub fn chunks<'a>(
        &'a self,
        predicate: impl Fn(&Cell, &Cell) -> bool + 'a,
    ) -> impl Iterator<Item = Vec<Cell>> + 'a {
        self.chunks_to(self.len(), predicate)
    }

    pub(crate) fn dump_chunks(&self) -> impl Iterator<Item = Vec<Cell>> + '_ {
        self.chunks_to(self.dump_len(), |a, b| a.pen() != b.pen())
    }

    pub(crate) fn dump_len(&self) -> usize {
        if self.wrapped {
            self.len()
        } else {
            self.len() - self.trailers()
        }
    }

    fn chunks_to<'a>(
        &'a self,
        end: usize,
        predicate: impl Fn(&Cell, &Cell) -> bool + 'a,
    ) -> impl Iterator<Item = Vec<Cell>> + 'a {
        let i = self.cells()[..end]
            .iter()
            .filter(|c| c.occupancy() != Occupancy::WideTail);

        Chunks::new(i, predicate)
    }

    pub fn chars(&self) -> impl Iterator<Item = char> + '_ {
        self.cells()
            .iter()
            .filter(|c| c.occupancy() != Occupancy::WideTail)
            .flat_map(Cell::chars)
    }

    pub fn text(&self) -> String {
        self.chars().collect()
    }

    /// The part of the row that belongs to a text joined from several rows. A
    /// row that continues on the next one can end in cells nothing was printed
    /// in: a wide glyph did not fit, or a wider screen left the row as it was.
    pub(crate) fn joined_cells(&self) -> &[Cell] {
        let len = if self.wrapped {
            self.text_len()
        } else {
            self.len()
        };
        &self.cells()[..len]
    }

    /// Appends the row for a reader whose cursor is at its first column,
    /// starting from `pen`, which ends as the pen the reader is left with.
    ///
    /// Glyphs are written as text, empty cells between them as spaces. A row
    /// that continues on the next one is written to its full width, so that
    /// the next glyph wraps. In any other row the cells after the last glyph
    /// are erased and not written, or a narrower screen would wrap them. A
    /// cell left empty because a wide glyph did not fit becomes a space, which
    /// a reader that gets wider keeps; [`crate::Terminal::dump`] erases it.
    ///
    /// No line break is written. Reset the pen before one: a terminal fills a
    /// row it scrolls in with the pen's background. If the row continues the
    /// one above and has no glyph ([`Line::text_len`] is 0) or starts with a
    /// mark on its own, nothing here makes the reader wrap; write a space
    /// without attributes, CR and `ESC [ X` first.
    pub fn dump_into(&self, out: &mut String, pen: &mut Pen) {
        let line = self.expanded();
        let end = if line.wrapped {
            line.cells.len()
        } else {
            line.text_len()
        };

        for cell in &line.cells[..end] {
            if cell.occupancy() == Occupancy::WideTail {
                continue;
            }
            if crate::is_combining(cell.char()) {
                // A mark on its own. The sequence keeps it off the glyph before.
                parser::dump_function(out, &to_sgr(cell.pen()));
            } else if let Some(change) = to_sgr_diff(pen, cell.pen()) {
                parser::dump_function(out, &change);
            }
            *pen = *cell.pen();
            out.extend(cell.chars());
        }

        let mut erased = &line.cells[end..];
        // A default tail paints nothing.
        if line.used >= end && line.cells.get(line.used).is_some_and(Cell::is_default) {
            erased = &line.cells[end..line.used];
        }
        if erased.is_empty() {
            return;
        }
        if end > 0 && line.cells[0].pen().background().is_some() {
            // If the first glyph wrapped onto a row it scrolled in, its
            // background is in the whole row.
            *pen = Pen::default();
            parser::dump_function(out, &to_sgr(pen));
            parser::dump_function(out, &Function::El(ElScope::ToRight));
        }
        let mut gap = 0;
        for run in erased.chunk_by(|a, b| a.pen() == b.pen()) {
            if run[0].is_default() {
                gap += run.len();
                continue;
            }
            if gap > 0 {
                parser::dump_function(out, &Function::Cuf(as_u16(gap)));
            }
            if let Some(change) = to_sgr_diff(pen, run[0].pen()) {
                parser::dump_function(out, &change);
            }
            *pen = *run[0].pen();
            parser::dump_function(out, &Function::Ech(as_u16(run.len())));
            // Erasing leaves the cursor at the start of the run.
            gap = run.len();
        }
    }

    /// The width up to the last cell with a glyph. Erased cells do not
    /// count, whatever their background.
    pub fn text_len(&self) -> usize {
        let width = |cells: &[Cell]| {
            let last = cells.iter().rposition(|cell| !cell.is_empty());
            last.map_or(0, |last| last + 1)
        };
        match &self.packed {
            // From `used` on every cell is the same.
            None => match self.cells.get(self.used) {
                Some(cell) if cell.is_empty() => width(&self.cells[..self.used]),
                _ => width(&self.cells),
            },
            // `cells` would keep the unpacked copy.
            Some(packed) => match packed.inspection.get() {
                Some(cells) => width(cells),
                None => width(&packed.expand()),
            },
        }
    }

    fn trailers(&self) -> usize {
        self.cells
            .iter()
            .rev()
            .take_while(|cell| cell.is_default())
            .count()
    }

    pub(crate) fn is_blank(&self) -> bool {
        self.packed.as_ref().map_or_else(
            || self.cells.iter().all(Cell::is_default),
            |p| p.fill.is_default() && p.span.is_blank(),
        )
    }

    fn char_display_width(&self, ch: char) -> CharWidth {
        if crate::cell_width(ch) != 2 {
            CharWidth::Single
        } else {
            CharWidth::Double
        }
    }
}

impl std::fmt::Debug for Line {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = self.text();

        if self.wrapped {
            s.push('⏎');
        }

        write!(f, "{:?}", s)
    }
}

struct Chunks<'a, I, F>
where
    I: Iterator<Item = &'a Cell>,
    F: Fn(&Cell, &Cell) -> bool,
{
    iter: I,
    predicate: F,
    cells: Vec<Cell>,
}

impl<'a, I: Iterator<Item = &'a Cell>, F: Fn(&Cell, &Cell) -> bool> Chunks<'a, I, F> {
    fn new(iter: I, predicate: F) -> Self {
        Self {
            iter,
            predicate,
            cells: Vec::new(),
        }
    }
}

impl<'a, I: Iterator<Item = &'a Cell>, F: Fn(&Cell, &Cell) -> bool> Iterator for Chunks<'a, I, F> {
    type Item = Vec<Cell>;

    fn next(&mut self) -> Option<Self::Item> {
        for cell in self.iter.by_ref() {
            if self.cells.is_empty() {
                self.cells.push(*cell);
                continue;
            }

            if (self.predicate)(self.cells.last().unwrap(), cell) {
                let cells = std::mem::take(&mut self.cells);
                self.cells.push(*cell);
                return Some(cells);
            } else {
                self.cells.push(*cell);
            }
        }

        if self.cells.is_empty() {
            None
        } else {
            Some(std::mem::take(&mut self.cells))
        }
    }
}

impl Index<usize> for Line {
    type Output = Cell;

    fn index(&self, index: usize) -> &Self::Output {
        self.packed
            .as_ref()
            .map_or_else(|| &self.cells[index], |p| p.cell(index))
    }
}

impl Index<Range<usize>> for Line {
    type Output = [Cell];

    fn index(&self, range: Range<usize>) -> &Self::Output {
        &self.cells()[range]
    }
}

impl Index<RangeFull> for Line {
    type Output = [Cell];

    fn index(&self, range: RangeFull) -> &Self::Output {
        &self.cells()[range]
    }
}

#[cfg(test)]
mod tests {
    use super::{Cell, Chunks, Occupancy, Pen};

    fn chars(cells: &[Cell]) -> Vec<char> {
        cells.iter().map(|c| c.char()).collect()
    }

    #[test]
    fn chunks() {
        let pen = Pen::default();

        let cells = [
            Cell::new('0', Occupancy::Single, pen),
            Cell::new('a', Occupancy::Single, pen),
            Cell::new('b', Occupancy::Single, pen),
            Cell::new('C', Occupancy::Single, pen),
            Cell::new('D', Occupancy::Single, pen),
            Cell::new('E', Occupancy::Single, pen),
            Cell::new('1', Occupancy::Single, pen),
            Cell::new('F', Occupancy::Single, pen),
            Cell::new('g', Occupancy::Single, pen),
        ];

        let chunks: Vec<Vec<Cell>> = Chunks::new(cells.iter(), |c1, c2| {
            c1.char().is_ascii_digit()
                || c2.char().is_ascii_digit()
                || (c1.char().is_lowercase() && c2.char().is_uppercase())
                || (c1.char().is_uppercase() && c2.char().is_lowercase())
        })
        .collect();

        assert_eq!(&chars(&chunks[0]), &['0']);
        assert_eq!(&chars(&chunks[1]), &['a', 'b']);
        assert_eq!(&chars(&chunks[2]), &['C', 'D', 'E']);
        assert_eq!(&chars(&chunks[3]), &['1']);
        assert_eq!(&chars(&chunks[4]), &['F']);
        assert_eq!(&chars(&chunks[5]), &['g']);
    }
}
