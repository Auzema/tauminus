use std::cmp::Ordering;
use std::collections::VecDeque;
use std::ops::{Index, IndexMut, Range};
use std::sync::Arc;

use crate::anchor::{Anchor, Mark};
use crate::cell::Cell;
use crate::line::{CellBudget, Line, Reflow};
use crate::pen::Pen;

#[derive(Debug)]
pub(crate) struct Buffer {
    lines: VecDeque<Line>,
    budget: Option<Arc<CellBudget>>,
    edited: Option<usize>,
    pub cols: usize,
    pub rows: usize,
    scrollback_limit: Option<usize>,
    // Rows above the screen, kept here or not, that a saved cursor counts.
    counted: usize,
    // How many of them were evicted.
    gone: usize,
    trim_needed: bool,
    // Rows a resize took off the top before it reflowed the rest.
    trimmed: VecDeque<Line>,
    // The first retained row continues the last evicted row's logical line.
    front_wrapped: bool,
    // Evicted dense rows, reused by the next scroll instead of allocating.
    spare: Vec<Line>,
    // The last blank row used, copied over rows being cleared. Copying a row
    // is several times faster than filling it cell by cell.
    blank: Vec<Cell>,
}

// Ordinary output scrolls one row at a time. More would keep the memory of a
// burst for the life of the terminal.
const SPARE_ROWS: usize = 4;

pub(crate) enum EraseMode {
    NextChars(usize),
    FromCursorToEndOfView,
    FromStartOfViewToCursor,
    WholeView,
    FromCursorToEndOfLine,
    FromStartOfLineToCursor,
    WholeLine,
}

type VisualPosition = (usize, usize);

impl Buffer {
    #[cfg(test)]
    pub fn new(cols: usize, rows: usize, scrollback_limit: Option<usize>, pen: Pen) -> Self {
        Self::with_budget(cols, rows, scrollback_limit, pen, None)
    }

    pub fn with_budget(
        cols: usize,
        rows: usize,
        scrollback_limit: Option<usize>,
        pen: Pen,
        budget: Option<Arc<CellBudget>>,
    ) -> Self {
        let mut blank = Line::blank(cols, pen);
        if let Some(budget) = &budget {
            blank.pack(budget);
        }
        let mut lines = VecDeque::with_capacity(rows);
        lines.extend(std::iter::repeat_n(blank, rows));
        lines.reserve(scrollback_limit.map_or(1000, |limit| limit.min(10_000)));
        Buffer {
            lines,
            budget,
            edited: None,
            cols,
            rows,
            scrollback_limit,
            counted: 0,
            gone: 0,
            trim_needed: false,
            trimmed: VecDeque::new(),
            front_wrapped: false,
            spare: Vec::new(),
            blank: Vec::new(),
        }
    }

    pub fn pack(&mut self, budget: &Arc<CellBudget>) {
        for line in &mut self.lines {
            if !budget.available() {
                break;
            }
            line.pack(budget);
        }
        self.budget = Some(budget.clone());
    }

    pub fn unpack(&mut self) {
        self.edited = None;
        self.budget = None;
        for line in self.trimmed.iter_mut().chain(&mut self.lines) {
            line.unpack();
        }
    }

    fn finish_edit(&mut self) {
        if let (Some(index), Some(budget)) = (self.edited.take(), &self.budget) {
            self.lines[index].pack(budget);
        }
    }

    fn blank_line(&self, cols: usize, pen: Pen) -> Line {
        let mut line = Line::blank(cols, pen);
        if let Some(budget) = &self.budget {
            line.pack(budget);
        }
        line
    }

    pub fn text(&self) -> Vec<String> {
        let mut text = Vec::new();
        let mut current = String::new();

        for line in self.lines() {
            current.extend(line.chars());

            if !line.wrapped {
                text.push(current.trim_end().to_owned());
                current.clear();
            }
        }

        text
    }

    pub fn print(&mut self, (col, row): VisualPosition, ch: char, pen: Pen) -> Option<usize> {
        self[row].print(col, ch, pen)
    }

    pub fn wrap_to_next_row(&mut self, row: usize) {
        let marks = self.wrap(row);
        self[row + 1].marks.extend(marks);
    }

    /// Ends the line at `row`: the next row no longer continues it.
    pub fn unwrap_row(&mut self, row: usize) {
        let offset = self.view_offset();
        self.lines[offset + row].wrapped = false;
    }

    pub fn wrap_and_scroll_up(&mut self, range: Range<usize>, pen: &Pen) {
        let row = range.end - 1;
        // The row below the margins still continues whatever is above it.
        let below = range.end < self.rows && self[row].wrapped;
        let marks = self.wrap(row);
        self.scroll_up_preserving_bottom_wrap(range, 1, pen);
        self[row].wrapped = below;
        self[row].marks.extend(marks);
    }

    fn wrap(&mut self, row: usize) -> Vec<Mark> {
        self[row].wrapped = true;
        let cols = self.cols;

        self[row].split_marks(cols)
    }

    pub fn anchor_at(&mut self, col: usize, row: isize) -> Option<Anchor> {
        let index = self.scrollback_len().checked_add_signed(row)?;
        let line = match index.checked_sub(self.trimmed.len()) {
            Some(index) => self.lines.get_mut(index)?,
            None => &mut self.trimmed[index],
        };

        if col > line.len() {
            return None;
        }

        line.marks.retain(Mark::live);
        let anchor = Anchor(Arc::new(()));

        line.marks.push(Mark {
            token: Arc::downgrade(&anchor.0),
            col,
        });

        Some(anchor)
    }

    pub fn resolve(&self, anchor: &Anchor) -> Option<(usize, isize)> {
        for (row, line) in self.lines().enumerate() {
            if let Some(col) = line.anchor_column(anchor) {
                return Some((col, row as isize - self.scrollback_len() as isize));
            }
        }

        None
    }

    pub fn shift_right(&mut self, (col, row): VisualPosition, mut n: usize, pen: Pen) {
        n = n.min(self.cols - col);
        self[row].shift_right(col, n, pen);
    }

    pub fn delete(&mut self, (col, row): VisualPosition, mut n: usize, pen: &Pen) {
        n = n.min(self.cols - col);
        self[row].delete(col, n, pen);
    }

    /// Whether the row at `row` continues the one above it.
    pub fn incoming_wrap(&self, row: usize) -> bool {
        match (self.view_offset() + row).checked_sub(1) {
            Some(above) => self.lines[above].wrapped,
            None => self.front_wrapped,
        }
    }

    pub fn set_incoming_wrap(&mut self, row: usize, continues: bool) {
        match (self.view_offset() + row).checked_sub(1) {
            Some(above) => self.lines[above].wrapped = continues,
            None => self.front_wrapped = continues,
        }
    }

    pub fn disconnect_incoming_wrap(&mut self, row: usize) {
        self.set_incoming_wrap(row, false);
    }

    pub fn erase(&mut self, (col, row): VisualPosition, mode: EraseMode, pen: &Pen) {
        use EraseMode::*;

        match mode {
            NextChars(mut n) => {
                n = n.min(self.cols - col);
                let end = col + n;
                // ECH replaces cells without changing xterm's soft line break.
                self[row].clear(col..end, pen);
            }

            FromCursorToEndOfView => {
                if col == 0 {
                    self.disconnect_incoming_wrap(row);
                }
                let range = col..self.cols;
                let line = &mut self[row];
                line.wrapped = false;
                line.clear(range, pen);
                self.clear((row + 1)..self.rows, pen);
            }

            FromStartOfViewToCursor => {
                self.disconnect_incoming_wrap(0);
                self.disconnect_incoming_wrap(row);
                if col + 1 >= self.cols {
                    self[row].wrapped = false;
                }
                let range = 0..(col + 1).min(self.cols);
                self[row].clear(range, pen);
                self.clear(0..row, pen);
            }

            WholeView => {
                self.disconnect_incoming_wrap(0);
                self.clear(0..self.rows, pen);
            }

            FromCursorToEndOfLine => {
                if col == 0 {
                    self.disconnect_incoming_wrap(row);
                }
                let end = self.cols;
                self[row].clear(col..end, pen);
            }

            FromStartOfLineToCursor => {
                let range = 0..(col + 1).min(self.cols);
                self[row].clear(range, pen);
            }

            WholeLine => {
                self.disconnect_incoming_wrap(row);
                let end = self.cols;
                self[row].clear(0..end, pen);
            }
        }
    }

    pub fn scroll_up(&mut self, range: Range<usize>, n: usize, pen: &Pen) {
        if range.start > 0 {
            self.delete_rows(range, n, pen);
            return;
        }
        if range.end == self.rows {
            self.scroll_up_preserving_bottom_wrap(range, n, pen);
            return;
        }
        let last = range.end - 1;
        let below = std::mem::take(&mut self[last].wrapped);
        self.scroll_up_preserving_bottom_wrap(range, n, pen);
        self[last].wrapped |= below;
    }

    /// Moves the rows of `range` up by `n` without keeping the ones that
    /// leave, even at the top of the screen.
    pub fn delete_rows(&mut self, range: Range<usize>, n: usize, pen: &Pen) {
        let (start, end) = (range.start, range.end);
        let n = n.min(end - start);
        if n == 0 {
            return;
        }
        let below = end < self.rows && self[end - 1].wrapped;
        self.rotate_up(range, n, pen);
        if n < end - start {
            self[end - n - 1].wrapped = false;
        }
        self[end - 1].wrapped = below;
    }

    /// xterm.js marks the row that continues, this buffer the row that is
    /// continued, so the mark of the row that comes to `range.start` moves to
    /// the row above.
    fn rotate_up(&mut self, range: Range<usize>, n: usize, pen: &Pen) {
        let (start, end) = (range.start, range.end);
        let continues = n < end - start && self[start + n - 1].wrapped;
        self.visible_rows_mut(range).rotate_left(n);
        self.clear(end - n..end, pen);
        self.set_incoming_wrap(start, continues);
    }

    // Callers decide whether the old bottom row continues into the newly exposed row.
    fn scroll_up_preserving_bottom_wrap(&mut self, range: Range<usize>, mut n: usize, pen: &Pen) {
        n = n.min(range.end - range.start);
        self.finish_edit();

        if range.start == 0 {
            if range.end == self.rows {
                self.extend(n, self.cols, pen);
            } else {
                let index = self.lines.len() - self.rows + range.end;

                for _ in 0..n {
                    let line = self.spare_line(pen);
                    self.lines.insert(index, line);
                }
            }
        } else {
            self.rotate_up(range, n, pen);
        }

        self.trim_needed = true;
    }

    /// Counts visible rows through the last occupied row or soft-wrap terminator.
    /// `previous_wrapped` indicates a continuation entering the first visible row.
    pub fn occupied_prefix_len(&self, mut previous_wrapped: bool) -> usize {
        let mut end = 0;

        for (row, line) in self.view().enumerate() {
            if previous_wrapped || line.wrapped || !line.is_blank() {
                end = row + 1;
            }

            previous_wrapped = line.wrapped;
        }

        end
    }

    /// Moves the occupied screen prefix into history, including blank rows that
    /// finish a soft-wrapped line. Trailing ordinary blank rows stay on screen.
    pub fn scroll_out(&mut self, pen: &Pen) {
        let end = self.occupied_prefix_len(self.incoming_wrap(0));

        if end > 0 {
            self.scroll_up(0..self.rows, end, pen);
        }
    }

    pub fn scroll_down(&mut self, range: Range<usize>, mut n: usize, pen: &Pen) {
        let (start, end) = (range.start, range.end);
        n = n.min(end - start);
        if n == 0 {
            return;
        }
        // The row at `start` keeps the mark that it continues, as in `rotate_up`.
        let continues = n < end - start && self.incoming_wrap(start);
        let below = end < self.rows && self[end - 1].wrapped;
        self.visible_rows_mut(range).rotate_right(n);
        self.clear(start..start + n, pen);
        self.set_incoming_wrap(start, false);
        self[start + n - 1].wrapped = continues;
        self[end - 1].wrapped = below;
    }

    pub fn resize(
        &mut self,
        new_cols: usize,
        new_rows: usize,
        mut cursor: VisualPosition,
        saved_row: &mut usize,
        reflow_enabled: bool,
    ) -> VisualPosition {
        debug_assert!(cursor.0 <= self.cols && cursor.1 < self.rows);

        // The order and the odd cases follow xterm.js, whose screen a client
        // shows: a cursor report from this model must name the cell the user
        // sees the cursor in.
        self.finish_edit();
        self.gone = self.gone();
        let old_cols = self.cols;
        let old_rows = self.rows;
        cursor.0 = cursor.0.min(new_cols - 1);

        match new_rows.cmp(&old_rows) {
            Ordering::Less => {
                let height_delta = old_rows - new_rows;
                let below_cursor = old_rows - 1 - cursor.1;
                let excess = height_delta.min(below_cursor);

                if excess > 0 {
                    self.lines.truncate(self.lines.len() - excess);
                    self.lines.back_mut().unwrap().wrapped = false;
                }

                cursor.1 -= height_delta - excess;

                // History shrinks before the reflow, not after it: rows that
                // join would otherwise make room for some of it.
                let above = self.gone + self.lines.len() - new_rows;
                self.trim_history(new_rows);
                self.gone = self.gone_above(new_rows);
                let base = self.gone + self.kept(self.lines.len() - new_rows);
                *saved_row = saved_row.saturating_sub(above - base);
            }

            Ordering::Greater => {
                let height_delta = new_rows - old_rows;
                // Rows below the cursor mean the screen is not full, so
                // history stays where it is.
                let pulled = if cursor.1 == old_rows - 1 {
                    (self.lines.len() - old_rows).min(height_delta)
                } else {
                    0
                };
                cursor.1 += pulled;

                if height_delta > pulled {
                    self.extend(height_delta - pulled, old_cols, &Pen::default());
                }
            }

            Ordering::Equal => (),
        }

        if new_cols != old_cols && reflow_enabled {
            // The rows that are not kept cannot be wrapped again. A saved row
            // among them stays where it was.
            let gone = self.gone;
            let above = *saved_row < gone;
            let mut row = saved_row.saturating_sub(gone);
            let done = self.reflow(new_cols, new_rows, cursor.1, &mut row);
            if !above {
                *saved_row = gone + row;
            }
            match done {
                Some(row) => cursor.1 = row,
                None => {
                    *saved_row = 0;
                    return (0, 0);
                }
            }
        } else if new_cols != old_cols {
            for line in &mut self.lines {
                line.unpack();
                line.resize(new_cols);
                if let Some(budget) = &self.budget {
                    line.pack(budget);
                }
            }
        }

        for line in &mut self.lines {
            line.mark_all_used();
        }

        self.spare.clear();
        self.cols = new_cols;
        self.rows = new_rows;
        self.trim_needed = true;

        cursor
    }

    /// Wraps every line again at the new width, except the one the cursor is
    /// in: the program redraws that one itself. Returns the cursor's row, or
    /// `None` when the packed budget ran out and the buffer was replaced.
    fn reflow(
        &mut self,
        cols: usize,
        rows: usize,
        mut row: usize,
        saved_row: &mut usize,
    ) -> Option<usize> {
        struct Row {
            line: Line,
            continues: bool,
            added: bool,
        }

        let budget = self.budget.clone();
        let counted = self.counted;
        let mut base = self.lines.len() - rows;
        let narrower = cols < self.cols;
        // Rows of the finished buffer, last first.
        let mut done: Vec<Row> = Vec::with_capacity(self.lines.len());
        // Rows gone from the end of the screen to make room for new ones.
        let mut dropped = 0;
        let mut removed = 0;

        // From the bottom, as xterm.js does: rows added below move the
        // cursor before the lines above it are looked at.
        while !self.lines.is_empty() {
            let end = self.lines.len();
            let mut start = end - 1;
            while start > 0 && self.lines[start - 1].wrapped {
                start -= 1;
            }
            let mut group = self.lines.split_off(start);
            let count = group.len();
            let first = done.len();
            let has_cursor = (start..end).contains(&(base + row));
            if count == 1 {
                group[0].unpack();
            }
            let fits = count == 1 && group[0].text_len() <= cols;
            let rows_of_group: &mut dyn Iterator<Item = Line> = if has_cursor || fits {
                &mut group.into_iter().map(|mut line| {
                    line.unpack();
                    if has_cursor {
                        line.resize(cols);
                    } else {
                        line.fit(cols);
                    }
                    line
                })
            } else {
                // A wider screen loses the rows without text at the end.
                while !narrower && group.len() > 1 && group.back().unwrap().text_len() == 0 {
                    group.pop_back();
                }
                &mut Reflow::new(group, cols)
            };
            for (i, mut line) in rows_of_group.enumerate() {
                line.clip_marks();
                if let Some(budget) = &budget {
                    // Narrowing wrapped text can produce many more physical
                    // rows than either viewport before scrollback eviction.
                    if done.len() >= 2 * self.rows.max(rows) + dropped {
                        budget.exhaust();
                    }
                    line.pack(budget);
                    if !budget.available() {
                        *self = Self::with_budget(
                            cols,
                            rows,
                            Some(0),
                            Pen::default(),
                            Some(budget.clone()),
                        );
                        self.counted = counted;
                        return None;
                    }
                }
                done.push(Row {
                    line,
                    continues: i > 0,
                    added: i >= count,
                });
            }
            let now = done.len() - first;
            done[first..].reverse();
            removed += count.saturating_sub(now);
            for _ in count..now {
                if base == 0 && row < rows - 1 {
                    row += 1;
                    dropped += 1;
                } else if self.kept(base + 1) > base {
                    // With the history full, xterm.js does not count further.
                    base += 1;
                }
            }
            if narrower && !has_cursor && !fits {
                *saved_row =
                    (*saved_row + now.saturating_sub(count)).min(self.kept(base) + rows - 1);
            }
        }

        // The rows that make room are the last ones from before the resize,
        // even when that takes them out of the middle of a line.
        let mut below_continues = false;
        for mut row in done {
            if dropped > 0 && !row.added {
                dropped -= 1;
                continue;
            }
            row.line.wrapped = below_continues;
            below_continues = row.continues;
            self.lines.push_front(row.line);
        }
        if !narrower {
            *saved_row = saved_row.saturating_sub(removed);
            row = row.saturating_sub(removed.saturating_sub(base));
        }
        if self.lines.len() < rows {
            self.extend(rows - self.lines.len(), cols, &Pen::default());
        }
        Some(row)
    }

    pub fn view(&self) -> impl ExactSizeIterator<Item = &Line> {
        self.lines.iter().skip(self.view_offset())
    }

    pub fn lines(&self) -> impl Iterator<Item = &Line> {
        self.trimmed.iter().chain(&self.lines)
    }

    fn view_offset(&self) -> usize {
        self.lines.len() - self.rows
    }

    fn visible_rows_mut(&mut self, range: Range<usize>) -> &mut [Line] {
        self.finish_edit();
        let offset = self.view_offset();

        &mut self.lines.make_contiguous()[offset + range.start..offset + range.end]
    }

    pub fn scrollback_len(&self) -> usize {
        self.trimmed.len() + self.view_offset()
    }

    /// How many of `rows` rows of scrollback stay once the excess is evicted.
    fn kept(&self, rows: usize) -> usize {
        self.scrollback_limit.map_or(rows, |limit| rows.min(limit))
    }

    /// Where the screen starts for a saved cursor, whose row counts from the
    /// top of the scrollback.
    pub fn saved_row_base(&self) -> usize {
        self.gone() + self.kept(self.view_offset())
    }

    pub fn counted(&self) -> usize {
        self.counted
    }

    /// How many counted rows are not kept. Under a higher limit rows are kept
    /// again, and then fewer of these count.
    pub fn gone(&self) -> usize {
        self.gone_above(self.rows)
    }

    /// The same for a screen of `rows`.
    fn gone_above(&self, rows: usize) -> usize {
        let kept = self.kept(self.lines.len() - rows);
        self.gone.min(self.counted.saturating_sub(kept))
    }

    pub fn set_gone(&mut self, rows: usize) {
        self.gone = rows.min(self.counted);
    }

    /// Counts up to `rows` rows above the screen for a saved cursor, though
    /// fewer are kept.
    pub fn count_scrollback(&mut self, rows: usize) {
        self.counted = rows;
    }

    /// Forgets the rows above the screen; `pop_evicted` never returns them.
    pub fn clear_scrollback(&mut self) {
        self.finish_edit();
        if let Some(last) = self.lines.drain(..self.view_offset()).next_back() {
            self.front_wrapped = last.wrapped;
        }
        self.gone = 0;
    }

    /// The rows over a lower limit stay until `pop_evicted` takes them.
    /// Returns how many rows count no more, which moves a saved row.
    pub fn set_scrollback_limit(&mut self, limit: usize) -> usize {
        self.gone = self.gone();
        let base = self.saved_row_base();
        self.scrollback_limit = Some(limit);
        self.trim_needed = true;
        self.trim_history(self.rows);
        base.saturating_sub(self.saved_row_base())
    }

    /// Takes the rows over the limit off a screen of `rows`, for
    /// `pop_evicted` to return first.
    fn trim_history(&mut self, rows: usize) {
        let Some(limit) = self.scrollback_limit else {
            return;
        };
        let over = self.lines.len().saturating_sub(rows.saturating_add(limit));
        if over > 0 {
            // The edited row is known by its index, which is about to change.
            self.finish_edit();
            self.front_wrapped = self.lines[over - 1].wrapped;
            self.trimmed.extend(self.lines.drain(..over));
            self.gone += over.min(self.counted.saturating_sub(self.gone + limit));
        }
    }

    pub fn pop_evicted(&mut self) -> Option<Line> {
        if self.trim_needed {
            if let Some(line) = self.trimmed.pop_front() {
                return Some(line);
            }

            if self
                .scrollback_limit
                .is_some_and(|limit| self.lines.len() - self.rows > limit)
            {
                self.finish_edit();
                let line = self.lines.pop_front()?;
                self.front_wrapped = line.wrapped;
                if self.saved_row_base() < self.counted {
                    self.gone += 1;
                }

                return Some(line);
            }

            self.trim_needed = false;
        }

        None
    }

    fn clear(&mut self, range: Range<usize>, pen: &Pen) {
        if self.budget.is_some() {
            self.finish_edit();
            let blank = self.blank_line(self.cols, *pen);
            let offset = self.view_offset();
            for line in self
                .lines
                .range_mut(offset + range.start..offset + range.end)
            {
                *line = blank.clone();
            }
            return;
        }
        let offset = self.view_offset();
        self.prepare_blank(pen);

        for line in self
            .lines
            .range_mut(offset + range.start..offset + range.end)
        {
            line.reset(&self.blank);
        }
    }

    fn prepare_blank(&mut self, pen: &Pen) {
        let cell = Cell::blank(*pen);
        if self.blank.len() != self.cols || self.blank.first() != Some(&cell) {
            self.blank.clear();
            self.blank.resize(self.cols, cell);
        }
    }

    /// Takes back a row `pop_evicted` returned.
    pub fn recycle(&mut self, mut line: Line) {
        // An anchor in an evicted row is gone now, not when the row is reused.
        line.marks.clear();
        if self.budget.is_none() && self.spare.len() < SPARE_ROWS && line.len() == self.cols {
            self.spare.push(line);
        }
    }

    /// A blank row of the current width, from an evicted one if there is any.
    fn spare_line(&mut self, pen: &Pen) -> Line {
        while let Some(mut line) = self.spare.pop() {
            if line.len() == self.cols && self.budget.is_none() {
                self.prepare_blank(pen);
                line.reset(&self.blank);
                return line;
            }
        }
        self.blank_line(self.cols, *pen)
    }

    /// Appends blank rows. `cols` can differ from the current width while
    /// resizing, when no spare row fits.
    fn extend(&mut self, n: usize, cols: usize, pen: &Pen) {
        if cols != self.cols || self.budget.is_some() {
            let line = self.blank_line(cols, *pen);
            self.lines.extend(std::iter::repeat_n(line, n));
            return;
        }
        for _ in 0..n {
            let line = self.spare_line(pen);
            self.lines.push_back(line);
        }
    }

    #[cfg(test)]
    pub(crate) fn assert_execution_equivalent(&self, other: &Self) {
        assert_eq!((self.cols, self.rows), (other.cols, other.rows));
        assert_eq!(self.scrollback_limit, other.scrollback_limit);
        assert_eq!(self.front_wrapped, other.front_wrapped);
        // Line equality excludes tracking registrations. Allocation layout and
        // the trim optimization flag are not part of execution equivalence.
        assert_eq!(self.lines, other.lines);
    }

    #[cfg(test)]
    pub fn add_scrollback(&mut self, n: usize) {
        let mut line = Line::blank(self.cols, Pen::default());

        for col in 0..self.cols {
            line.print(col, 's', Pen::default());
        }

        for _ in 0..n {
            self.lines.insert(0, line.clone());
        }
    }
}

impl Index<usize> for Buffer {
    type Output = Line;

    fn index(&self, index: usize) -> &Self::Output {
        &self.lines[self.view_offset() + index]
    }
}

impl Index<VisualPosition> for Buffer {
    type Output = Cell;

    fn index(&self, (col, row): VisualPosition) -> &Self::Output {
        &self.lines[self.view_offset() + row][col]
    }
}

impl IndexMut<usize> for Buffer {
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        let idx = self.view_offset() + index;
        if self.budget.is_some() && self.edited != Some(idx) {
            self.finish_edit();
            self.lines[idx].unpack();
            self.edited = Some(idx);
        }
        &mut self.lines[idx]
    }
}

#[cfg(test)]
mod tests {
    use super::{Buffer, VisualPosition};
    use crate::line::Line;
    use crate::pen::Pen;
    use pretty_assertions::assert_eq;

    #[test]
    fn text() {
        let mut buffer = Buffer::new(10, 5, None, Pen::default());

        assert_eq!(buffer.text(), vec!["", "", "", "", ""]);

        buffer.print((0, 0), 'x', Pen::default());
        buffer.print((1, 1), 'x', Pen::default());
        buffer.print((2, 2), 'x', Pen::default());
        buffer.print((3, 3), 'x', Pen::default());
        buffer.print((4, 4), 'x', Pen::default());
        assert_eq!(buffer.text(), vec!["x", " x", "  x", "   x", "    x"]);

        buffer.wrap(0);
        buffer.wrap(3);
        assert_eq!(
            buffer.text(),
            vec!["x          x", "  x", "   x          x"]
        );
    }

    #[test]
    fn scroll_up() {
        let content = vec![
            ("aaaa", true),
            ("aaaa", true),
            ("aa  ", false),
            ("bb", false),
            ("cccc", true),
            ("cccc", true),
            ("cc", false),
        ];

        let pen = Pen::default();

        // whole view

        let mut buf = buffer(&content, None, 0);

        buf.scroll_up(0..content.len(), 1, &pen);

        assert_eq!(line(&buf[0]), "aaaa⏎");
        assert_eq!(line(&buf[1]), "aa  ");
        assert_eq!(line(&buf[2]), "bb  ");
        assert_eq!(line(&buf[3]), "cccc⏎");
        assert_eq!(line(&buf[4]), "cccc⏎");
        assert_eq!(line(&buf[5]), "cc  ");
        assert_eq!(line(&buf[6]), "    ");
        assert_eq!(buf.text().join("\n"), "aaaaaaaaaa\nbb\ncccccccccc\n");
        assert_eq!(buf.lines.len(), 8);
        assert!(buf.lines[0].wrapped);

        // top of the view

        let mut buf = buffer(&content, None, 0);

        buf.scroll_up(0..5, 1, &pen);

        assert_eq!(line(&buf[0]), "aaaa⏎");
        assert_eq!(line(&buf[1]), "aa  ");
        assert_eq!(line(&buf[2]), "bb  ");
        assert_eq!(line(&buf[3]), "cccc");
        assert_eq!(line(&buf[4]), "    ⏎");
        assert_eq!(line(&buf[5]), "cccc⏎");
        assert_eq!(line(&buf[6]), "cc  ");
        assert_eq!(buf.text().join("\n"), "aaaaaaaaaa\nbb\ncccc\n    cccccc");
        assert_eq!(buf.lines.len(), 8);
        assert!(buf.lines[0].wrapped);

        // bottom of the view

        let mut buf = buffer(&content, None, 0);

        buf.scroll_up(1..content.len(), 1, &pen);

        assert_eq!(line(&buf[0]), "aaaa⏎");
        assert_eq!(line(&buf[1]), "aa  ");
        assert_eq!(line(&buf[2]), "bb  ");
        assert_eq!(line(&buf[3]), "cccc⏎");
        assert_eq!(line(&buf[4]), "cccc⏎");
        assert_eq!(line(&buf[5]), "cc  ");
        assert_eq!(line(&buf[6]), "    ");
        assert_eq!(buf.text().join("\n"), "aaaaaa\nbb\ncccccccccc\n");
        assert_eq!(buf.lines.len(), 7);

        // no scrollback limit

        let mut buf = buffer(&content, None, 0);

        buf.scroll_up(0..content.len(), 5, &pen);

        assert_eq!(buf.lines.len(), 12);

        // scrollback limit of 0

        let mut buf = buffer(&content, Some(0), 0);

        buf.scroll_up(0..content.len(), 5, &pen);

        assert_eq!(buf.lines.len(), 12);

        while buf.pop_evicted().is_some() {}

        assert_eq!(buf.lines.len(), 7);

        // scrollback limit of 3

        let mut buf = buffer(&content, Some(3), 0);

        buf.scroll_up(0..content.len(), 5, &pen);

        assert_eq!(buf.lines.len(), 12);

        while buf.pop_evicted().is_some() {}

        assert_eq!(buf.lines.len(), 10);
    }

    fn line(line: &Line) -> String {
        let mut t = line.text();

        if line.wrapped {
            t.push('⏎');
        }

        t
    }

    #[test]
    fn resize_shorter() {
        let content = vec![
            ("aa  ", false),
            ("bbbb", true),
            ("bbbb", true),
            ("bb", false),
            ("cc", false),
        ];

        // cursor at the top

        for scrollback in [0, 20] {
            let (view, cursor) = resize_buffer(scrollback, content.clone(), 4, 3, (0, 0));

            assert_eq!(cursor, (0, 0));
            assert_eq!(view, vec!["aa  ", "bbbb", "bbbb"]);
        }

        // cursor at the bottom

        for scrollback in [0, 20] {
            let (view, cursor) = resize_buffer(scrollback, content.clone(), 4, 3, (0, 4));

            assert_eq!(cursor, (0, 2));
            assert_eq!(view, vec!["bbbb", "bb  ", "cc  "]);
        }

        // cursor in the middle

        for scrollback in [0, 20] {
            let (view, cursor) = resize_buffer(scrollback, content.clone(), 4, 2, (0, 3));

            assert_eq!(cursor, (0, 1));
            assert_eq!(view, vec!["bbbb", "bb  "]);
        }
    }

    #[test]
    fn resize_taller() {
        let content = vec![
            ("aa  ", false),
            ("bbbb", true),
            ("bbbb", true),
            ("bb", false),
            ("cc", false),
        ];

        // cursor at the top, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 4, 7, (0, 0));

        assert_eq!(cursor, (0, 0));
        assert_eq!(
            view,
            vec!["aa  ", "bbbb", "bbbb", "bb  ", "cc  ", "    ", "    "]
        );

        // cursor at the top, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 4, 7, (0, 0));

        assert_eq!(cursor, (0, 0));
        assert_eq!(
            view,
            vec!["aa  ", "bbbb", "bbbb", "bb  ", "cc  ", "    ", "    "]
        );

        // cursor at the bottom, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 4, 7, (0, 4));

        assert_eq!(cursor, (0, 4));
        assert_eq!(
            view,
            vec!["aa  ", "bbbb", "bbbb", "bb  ", "cc  ", "    ", "    "]
        );

        // cursor at the bottom, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 4, 7, (0, 4));

        assert_eq!(cursor, (0, 6));
        assert_eq!(
            view,
            vec!["ssss", "ssss", "aa  ", "bbbb", "bbbb", "bb  ", "cc  "]
        );

        // cursor in the middle, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 4, 7, (0, 3));

        assert_eq!(cursor, (0, 3));
        assert_eq!(
            view,
            vec!["aa  ", "bbbb", "bbbb", "bb  ", "cc  ", "    ", "    "]
        );

        // cursor in the middle, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 4, 7, (0, 3));

        assert_eq!(cursor, (0, 3));
        assert_eq!(
            view,
            vec!["aa  ", "bbbb", "bbbb", "bb  ", "cc  ", "    ", "    "]
        );
    }

    #[test]
    fn resize_wider() {
        let content = vec![
            ("aa  ", false),
            ("bbbb", true),
            ("bbbb", true),
            ("bb", false),
            ("cc", false),
        ];

        // cursor at the top, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 6, 5, (0, 0));

        assert_eq!(cursor, (0, 0));
        assert_eq!(view, vec!["aa    ", "bbbbbb", "bbbb  ", "cc    ", "      "]);

        // cursor at the top, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 6, 5, (0, 0));

        assert_eq!(cursor, (0, 0));
        assert_eq!(view, vec!["ssss  ", "aa    ", "bbbbbb", "bbbb  ", "cc    "]);

        // cursor at the bottom, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 6, 5, (0, 4));

        assert_eq!(cursor, (0, 3));
        assert_eq!(view, vec!["aa    ", "bbbbbb", "bbbb  ", "cc    ", "      "]);

        // cursor at the bottom, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 6, 5, (0, 4));

        assert_eq!(cursor, (0, 4));
        assert_eq!(view, vec!["ssss  ", "aa    ", "bbbbbb", "bbbb  ", "cc    "]);

        // cursor in the middle, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 6, 5, (1, 2));

        assert_eq!(cursor, (1, 2));
        assert_eq!(view, vec!["aa    ", "bbbb  ", "bbbb  ", "bb    ", "cc    "]);

        // cursor in the middle, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 6, 5, (1, 2));

        assert_eq!(cursor, (1, 2));
        assert_eq!(view, vec!["aa    ", "bbbb  ", "bbbb  ", "bb    ", "cc    "]);
    }

    #[test]
    fn resize_narrower() {
        let content = vec![
            ("aa  ", false),
            ("bbbb", true),
            ("bbbb", true),
            ("bb", false),
            ("cc", false),
        ];

        // cursor at the top, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 2, 5, (0, 0));

        assert_eq!(cursor, (0, 2));
        assert_eq!(view, vec!["aa", "bb", "bb", "bb", "bb"]);

        // cursor at the top, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 2, 5, (0, 0));

        assert_eq!(cursor, (0, 0));
        assert_eq!(view, vec!["bb", "bb", "bb", "bb", "cc"]);

        // cursor at the bottom, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 2, 5, (0, 4));

        assert_eq!(cursor, (0, 4));
        assert_eq!(view, vec!["bb", "bb", "bb", "bb", "cc"]);

        // cursor at the bottom, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 2, 5, (0, 4));

        assert_eq!(cursor, (0, 4));
        assert_eq!(view, vec!["bb", "bb", "bb", "bb", "cc"]);

        // cursor in the middle, no scrollback

        let (view, cursor) = resize_buffer(0, content.clone(), 2, 5, (1, 2));

        assert_eq!(cursor, (1, 2));
        assert_eq!(view, vec!["aa", "bb", "bb", "bb", "cc"]);

        // cursor in the middle, with scrollback

        let (view, cursor) = resize_buffer(20, content.clone(), 2, 5, (1, 2));

        assert_eq!(cursor, (1, 2));
        assert_eq!(view, vec!["aa", "bb", "bb", "bb", "cc"]);

        // cursor in the middle, no scrollback, last lines wrapped

        let (view, cursor) = resize_buffer(
            0,
            vec![
                ("aa  ", false),
                ("bbbb", true),
                ("bbb ", false),
                ("cccc", true),
                ("cc", false),
            ],
            2,
            5,
            (1, 2),
        );

        assert_eq!(cursor, (1, 4));
        assert_eq!(view, vec!["bb", "bb", "bb", "b ", "cc"]);
    }

    fn resize_buffer(
        scrollback_size: usize,
        content: Vec<(&str, bool)>,
        new_cols: usize,
        new_rows: usize,
        mut cursor: VisualPosition,
    ) -> (Vec<String>, VisualPosition) {
        let mut buffer = buffer(&content, None, scrollback_size);
        cursor = buffer.resize(new_cols, new_rows, cursor, &mut 0, true);

        let view = buffer.view().map(|line| line.text()).collect::<Vec<_>>();

        (view, cursor)
    }

    fn buffer(
        content: &[(&str, bool)],
        scrollback_limit: Option<usize>,
        scrollback_size: usize,
    ) -> Buffer {
        let cols = content[0].0.len();
        let rows = content.len();
        let mut buffer = Buffer::new(cols, rows, scrollback_limit, Pen::default());

        if !matches!(scrollback_limit, Some(0)) {
            buffer.add_scrollback(scrollback_size);
        }

        for (row, (line, wrapped)) in content.iter().enumerate() {
            // Right padding in these buffer layouts denotes untouched cells.
            for (col, ch) in line.trim_end_matches(' ').chars().enumerate() {
                buffer.print((col, row), ch, Pen::default());
            }

            if *wrapped {
                buffer.wrap(row);
            }
        }

        buffer
    }
}
