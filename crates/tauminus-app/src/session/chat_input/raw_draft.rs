// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use icu_properties::props::{
    EastAsianWidth, ExtendedPictographic, GraphemeClusterBreak, IndicConjunctBreak,
};
use icu_properties::{CodePointMapData, CodePointSetData};
use tauminus_domain::TerminalSize;
use unicode_segmentation::UnicodeSegmentation;

const DRAFT_WINDOW: usize = 8192;
const PROMPT_COLUMNS: u16 = 4;
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";
const INLINE_LIMIT: usize = 800;

#[derive(Clone, Default)]
struct Paste {
    length: usize,
    breaks: usize,
    after_cr: bool,
    collapsed: bool,
}

fn has_text(symbols: &str) -> bool {
    !symbols
        .trim_matches([' ', '\n', '\u{feff}', '\u{3000}'])
        .is_empty()
}

#[derive(Clone)]
struct ClippedPrefix {
    nonblank: bool,
    line_columns: Option<usize>,
}

impl ClippedPrefix {
    fn extend(&mut self, symbols: &str) {
        self.nonblank |= has_text(symbols);
        let (prior, tail) = match symbols.rsplit_once('\n') {
            Some((_, tail)) => (Some(0), tail),
            None => (self.line_columns, symbols),
        };
        self.line_columns = prior
            .filter(|_| tail.is_ascii())
            .and_then(|cols| cols.checked_add(tail.len()));
    }
}

// Keep editing boundaries and literal backslashes without storing the user's text.
// Representatives have the same Unicode grapheme-break properties as the input.
fn edit_symbol(ch: char) -> char {
    use EastAsianWidth as W;
    use GraphemeClusterBreak as G;
    use IndicConjunctBreak as I;
    match ch {
        '\\' | '\n' | ' ' | '\u{feff}' => return ch,
        _ if ch.is_whitespace() => return '\u{3000}',
        _ if ch.is_ascii() => return 'x',
        _ => {}
    }
    let indic = CodePointMapData::<I>::new().get(ch);
    match CodePointMapData::<G>::new().get(ch) {
        G::Other if indic == I::Consonant => 'क',
        G::Other => {
            let width = CodePointMapData::<W>::new().get(ch);
            let pictograph = CodePointSetData::new::<ExtendedPictographic>().contains(ch);
            match (width, pictograph) {
                (W::Wide | W::Fullwidth, true) => '😀',
                (W::Wide | W::Fullwidth, false) => '中',
                (_, true) => '©',
                (W::Narrow | W::Halfwidth, false) => 'x',
                _ => 'é',
            }
        }
        G::Extend if indic == I::Linker => '\u{94d}',
        G::Extend if indic == I::Extend => '\u{301}',
        G::Extend => '\u{200c}',
        G::ZWJ => '\u{200d}',
        G::SpacingMark => '\u{903}',
        G::Prepend => '\u{600}',
        G::RegionalIndicator => '🇦',
        G::L => '\u{1100}',
        G::V => '\u{1161}',
        G::T => '\u{11a8}',
        G::LV => '가',
        G::LVT => '각',
        _ => '\u{80}',
    }
}

// The fewest and most cells a representative glyph can take. An ambiguous
// glyph takes one cell or two. Compound clusters have no exact measure.
fn glyph_cells(glyph: &str) -> Option<(usize, usize)> {
    match glyph {
        "中" | "😀" | "가" | "각" => Some((2, 2)),
        _ if glyph.is_ascii() => Some((1, 1)),
        "é" | "©" => Some((1, 2)),
        _ => None,
    }
}

fn symbol_cells(symbol: char) -> Option<(usize, usize)> {
    let mut buffer = [0; 4];
    glyph_cells(symbol.encode_utf8(&mut buffer))
}

// A place in a wrapped line: the row and the cells used on it. Row 0 at full
// width is the empty line, so the first glyph starts row 1.
type Place = (usize, usize);

fn advance((rows, used): Place, cells: usize, width: usize) -> Place {
    if used + cells > width {
        (rows + 1, cells)
    } else {
        (rows, used + cells)
    }
}

// At most this many ways a line can be after edits whose effect depends on
// glyph widths, and this many places they remember. Past either, the draft
// falls back to a lost position.
const TAIL_LINES: usize = 1024;
const TAIL_STEPS: usize = 1 << 16;

// A place a line reaches after some glyph, and the places one glyph earlier
// that lead to it with some width of that glyph. Every path back to the
// first step, the empty line, is a real choice of widths.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Step {
    end: Place,
    before: Vec<usize>,
}

// One way the cursor's line can be: its glyphs, as byte ranges of the
// symbols in order, and the step it ends at.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Line {
    parts: Vec<std::ops::Range<usize>>,
    step: usize,
}

impl Line {
    fn glyphs<'a>(&'a self, symbols: &'a str) -> impl DoubleEndedIterator<Item = char> + 'a {
        self.parts
            .iter()
            .flat_map(move |part| symbols[part.clone()].chars())
    }

    // Takes the last glyph off. Every glyph here is one measured char.
    fn pop(&mut self, symbols: &str) {
        let Some(part) = self.parts.last_mut() else {
            return;
        };
        if let Some(symbol) = symbols[part.clone()].chars().next_back() {
            part.end -= symbol.len_utf8();
        }
        if part.end == part.start {
            self.parts.pop();
        }
    }
}

fn blank_symbol(symbol: char) -> bool {
    matches!(symbol, ' ' | '\n' | '\u{feff}' | '\u{3000}')
}

// The cursor's line after a Ctrl+U whose row start depends on glyph widths.
// The cursor is at the end of that line, which starts at `start` and is one
// of `lines`. Each remembers the places its glyphs can reach with widths
// that lead to its end, so Backspace and Ctrl+U step back only along real
// widths. Typing appends to the symbols, so they keep every glyph some line
// still has.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Tail {
    width: usize,
    start: usize,
    // Step 0 is the empty line.
    steps: Vec<Step>,
    lines: Vec<Line>,
}

// The cursor's line when tracking every way is too costly. The line ends no
// later than `end`, which puts every glyph at its widest: greedy wrapping
// never ends later with narrower glyphs or fewer of them. The line ends with
// `typed`, glyphs not erased since the bound began, each with the bound
// before it when that is known.
#[derive(Clone, Debug, Eq, PartialEq)]
struct Bound {
    width: usize,
    start: usize,
    end: Place,
    typed: Vec<(char, Option<Place>)>,
}

// The lines an edit leaves. Lines with the same glyphs and end are one way,
// reached through any of their steps' earlier places.
struct Ways {
    seen: std::collections::HashMap<(Vec<std::ops::Range<usize>>, Place), usize>,
    lines: Vec<Line>,
}

impl Ways {
    fn new() -> Self {
        Self {
            seen: std::collections::HashMap::new(),
            lines: Vec::new(),
        }
    }

    fn add(&mut self, steps: &mut Vec<Step>, line: Line) {
        let key = (line.parts.clone(), steps[line.step].end);
        let Some(&at) = self.seen.get(&key) else {
            self.seen.insert(key, self.lines.len());
            self.lines.push(line);
            return;
        };
        let known = self.lines[at].step;
        if known == line.step {
            return;
        }
        let mut before = steps[known].before.clone();
        before.extend_from_slice(&steps[line.step].before);
        before.sort_unstable();
        before.dedup();
        steps.push(Step { end: key.1, before });
        self.lines[at].step = steps.len() - 1;
    }
}

impl Tail {
    // Keeps only the steps the lines can reach, renumbered.
    fn compact(&mut self) {
        let mut map = vec![usize::MAX; self.steps.len()];
        let mut kept = Vec::new();
        map[0] = 0;
        kept.push(0);
        let mut pending: Vec<usize> = self.lines.iter().map(|line| line.step).collect();
        while let Some(step) = pending.pop() {
            if map[step] != usize::MAX {
                continue;
            }
            map[step] = kept.len();
            kept.push(step);
            pending.extend_from_slice(&self.steps[step].before);
        }
        let steps = kept
            .iter()
            .map(|&old| Step {
                end: self.steps[old].end,
                before: self.steps[old].before.iter().map(|&at| map[at]).collect(),
            })
            .collect();
        self.steps = steps;
        for line in &mut self.lines {
            line.step = map[line.step];
        }
    }
}

// Scan at most DRAFT_WINDOW bytes. Include the glyph under the cursor: a wide
// glyph can wrap with one free cell. At line end there is no next glyph to
// start a new row. Keep every row start the possible glyph widths allow,
// each with its range of used columns. The row is known only when all of
// them agree.
fn wrapped_row_start(line: &str, cursor: usize, width: usize) -> Option<usize> {
    // (row start, fewest used columns, most used columns)
    let mut rows: Vec<(usize, usize, usize)> = vec![(0, 0, 0)];
    for (at, glyph) in line.grapheme_indices(true) {
        if at > cursor {
            break;
        }
        let (least, most) = glyph_cells(glyph)?;
        if most > width {
            return None;
        }
        // Every row keeps at least one path, so the fullest row decides
        // whether some width starts a new row at this glyph. Its narrowest
        // such width is the one that leaves too few cells on that row.
        let fullest = rows.iter().map(|row| row.2).max().unwrap_or(0);
        rows.retain_mut(|(_, fewest, used)| {
            *fewest += least;
            *used = (*used + most).min(width);
            *fewest <= width
        });
        if fullest + most > width {
            rows.push((at, least.max(width + 1 - fullest), most));
        }
    }
    match rows.as_slice() {
        [(row, _, _)] => Some(*row),
        _ => None,
    }
}

#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum CursorState {
    #[default]
    Exact,
    // After an unresolved Ctrl+A, cursor identifies only the logical line.
    LineAnchor,
    // With no hard breaks or clipped edges, arrows cannot leave that line.
    SingleLineAnchor,
}

#[derive(Clone, Default)]
pub(super) struct RawDraft {
    symbols: String,
    cursor: usize,
    cursor_state: CursorState,
    left_edge: Option<ClippedPrefix>,
    right_nonblank: Option<bool>,
    tail: Option<Tail>,
    bound: Option<Bound>,
    size: TerminalSize,
    submissions: u64,
    application_cursor: bool,
    marker: usize,
    paste: Option<Paste>,
}

impl RawDraft {
    pub(super) fn new(size: TerminalSize) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }

    pub(super) fn resize(&mut self, size: TerminalSize) {
        if size.cols() != self.size.cols() {
            self.drop_tail();
        }
        self.size = size;
    }

    pub(super) fn forget_prefix(&mut self) {
        self.lose_position(true);
    }

    fn nonblank(&self) -> bool {
        let prior = match (&self.tail, &self.bound) {
            (Some(tail), _) => tail.start,
            (None, Some(bound)) => bound.start,
            (None, None) => self.symbols.len(),
        };
        self.left_edge.as_ref().is_some_and(|edge| edge.nonblank)
            || self.right_nonblank == Some(true)
            || has_text(&self.symbols[..prior])
            // The symbols since the start keep every glyph the line can have.
            || (self.bound.is_some() && has_text(&self.symbols[prior..]))
            || self.tail.as_ref().is_some_and(|tail| {
                tail.lines.iter().any(|line| {
                    line.glyphs(&self.symbols)
                        .any(|symbol| !blank_symbol(symbol))
                })
            })
    }

    fn lose_position(&mut self, nonblank: bool) {
        self.symbols.clear();
        self.cursor = 0;
        self.cursor_state = CursorState::Exact;
        self.left_edge = Some(ClippedPrefix {
            nonblank,
            line_columns: None,
        });
        self.right_nonblank = Some(nonblank);
        self.tail = None;
        self.bound = None;
        self.application_cursor = false;
    }

    // Typing at the end, Backspace, row deletions, Ctrl+E and Enter keep the
    // possible lines. Other edits fall back to a lost position, nonblank if
    // any of them has text.
    fn drop_tail(&mut self) {
        if self.tail.is_some() || self.bound.is_some() {
            self.lose_position(self.nonblank());
        }
    }

    // Takes the lines an edit leaves. Once every way has the same glyphs, the
    // line is known exactly and later edits need no widths. Too many ways
    // fall back to the bound of their latest end.
    fn settle(&mut self, mut tail: Tail, lines: Vec<Line>) {
        let Some(first) = lines.first() else {
            self.lose_position(true);
            return;
        };
        if lines
            .iter()
            .all(|line| line.glyphs(&self.symbols).eq(first.glyphs(&self.symbols)))
        {
            let text: String = first.glyphs(&self.symbols).collect();
            self.symbols.truncate(tail.start);
            self.symbols.push_str(&text);
            self.cursor = self.symbols.len();
            return;
        }
        tail.lines = lines;
        if tail.steps.len() > TAIL_STEPS {
            tail.compact();
        }
        if tail.lines.len() > TAIL_LINES || tail.steps.len() > TAIL_STEPS {
            let bound = self.bound_of(&tail);
            self.settle_bound(bound);
            return;
        }
        self.tail = Some(tail);
    }

    // The latest end of any way the line can be, and the glyphs every way
    // ends with.
    fn bound_of(&self, tail: &Tail) -> Bound {
        let end = tail
            .lines
            .iter()
            .map(|line| tail.steps[line.step].end)
            .max()
            .unwrap_or((0, tail.width));
        let mut ways: Vec<_> = tail
            .lines
            .iter()
            .map(|line| line.glyphs(&self.symbols).rev())
            .collect();
        let mut typed = Vec::new();
        'common: loop {
            let mut shared = None;
            for glyphs in &mut ways {
                match (glyphs.next(), shared) {
                    (Some(symbol), None) => shared = Some(symbol),
                    (Some(symbol), Some(other)) if symbol == other => {}
                    _ => break 'common,
                }
            }
            match shared {
                Some(symbol) => typed.push((symbol, None)),
                None => break,
            }
        }
        Bound {
            width: tail.width,
            start: tail.start,
            end,
            typed: typed.into_iter().rev().collect(),
        }
    }

    // A bound that reaches row 0 proves the line empty.
    fn settle_bound(&mut self, bound: Bound) {
        if bound.end.0 == 0 {
            self.symbols.truncate(bound.start);
            self.cursor = self.symbols.len();
        } else {
            self.bound = Some(bound);
        }
    }

    // Ctrl+U deletes the last row, so the line ends at most on the row
    // before, which can be full. What was typed may be gone.
    fn delete_bound_row(&mut self) {
        let Some(mut bound) = self.bound.take() else {
            return;
        };
        bound.end = (bound.end.0.saturating_sub(1), bound.width);
        bound.typed.clear();
        self.settle_bound(bound);
    }

    // Typing moves the bound by the glyph's widest measure.
    fn type_at_bound(&mut self, symbol: char) -> bool {
        let Some(bound) = &mut self.bound else {
            return false;
        };
        let Some((_, most)) = symbol_cells(symbol) else {
            return false;
        };
        if symbol == '\n'
            || most > bound.width
            || self.symbols.len() + symbol.len_utf8() > DRAFT_WINDOW
        {
            return false;
        }
        self.symbols.push(symbol);
        self.cursor = self.symbols.len();
        bound.typed.push((symbol, Some(bound.end)));
        bound.end = advance(bound.end, most, bound.width);
        true
    }

    // Backspace over a glyph typed at the bound restores the bound before it,
    // across a wrap too. Otherwise it frees at least one cell of the last
    // row, or ends the row before. An empty later line would join the line
    // before instead, so without typed text that needs the first line.
    fn erase_at_bound(&mut self) -> bool {
        let Some(mut bound) = self.bound.take() else {
            return false;
        };
        let erased = bound.typed.pop();
        if erased.is_none() && (self.left_edge.is_some() || bound.start != 0) {
            self.bound = Some(bound);
            return false;
        }
        if let Some((symbol, Some(_))) = erased
            && self.symbols.ends_with(symbol)
        {
            self.symbols.pop();
            self.cursor = self.symbols.len();
        }
        let (rows, used) = bound.end;
        bound.end = match erased {
            Some((_, Some(before))) => before,
            _ if used > 1 => (rows, used - 1),
            _ => (rows.saturating_sub(1), bound.width),
        };
        self.settle_bound(bound);
        true
    }

    // Enter after a bound: only typed text shows how the line ends.
    fn enter_at_bound(&mut self) {
        let Some(bound) = &self.bound else {
            return;
        };
        if bound
            .typed
            .last()
            .is_some_and(|&(symbol, _)| symbol == '\\')
        {
            // A typed backslash continues the draft on a new line.
            self.symbols.pop();
            let nonblank = self.left_edge.as_ref().is_some_and(|edge| edge.nonblank)
                || has_text(&self.symbols);
            self.symbols.clear();
            self.cursor = 0;
            self.left_edge = Some(ClippedPrefix {
                nonblank,
                line_columns: Some(0),
            });
            self.bound = None;
        } else if self.nonblank() {
            self.submissions += 1;
            self.symbols.clear();
            self.cursor = 0;
            self.left_edge = None;
            self.right_nonblank = None;
            self.bound = None;
        }
    }

    // Ctrl+U at the end of the line deletes its last row. Walking back from
    // the end along real widths, the row starts after the first place on the
    // row before.
    fn delete_tail_row(&mut self) {
        let Some(mut tail) = self.tail.take() else {
            return;
        };
        let mut ways = Ways::new();
        for line in std::mem::take(&mut tail.lines) {
            let rows = tail.steps[line.step].end.0;
            if rows <= 1 {
                let empty = Line {
                    parts: Vec::new(),
                    step: 0,
                };
                ways.add(&mut tail.steps, empty);
                continue;
            }
            // Each step is one glyph after the step before it, so the steps
            // reached at one depth all leave the same glyphs.
            let mut level = vec![line.step];
            let mut rest = line;
            while !level.is_empty() {
                rest.pop(&self.symbols);
                let mut next = Vec::new();
                for &step in &level {
                    for before in tail.steps[step].before.clone() {
                        if tail.steps[before].end.0 == rows {
                            next.push(before);
                        } else {
                            let parts = rest.parts.clone();
                            ways.add(
                                &mut tail.steps,
                                Line {
                                    parts,
                                    step: before,
                                },
                            );
                        }
                    }
                }
                next.sort_unstable();
                next.dedup();
                level = next;
            }
        }
        self.settle(tail, ways.lines);
    }

    // Typing after the line appends the glyph to every way it can be.
    // Representatives that can be measured never join an earlier cluster.
    fn type_at_tail(&mut self, symbol: char) -> bool {
        let Some(tail) = &self.tail else {
            return false;
        };
        let Some((least, most)) = symbol_cells(symbol) else {
            return false;
        };
        let at = self.symbols.len();
        let after = at + symbol.len_utf8();
        if symbol == '\n' || most > tail.width || after > DRAFT_WINDOW {
            return false;
        }
        let Some(mut tail) = self.tail.take() else {
            return false;
        };
        self.symbols.push(symbol);
        self.cursor = self.symbols.len();
        let mut ways = Ways::new();
        for line in std::mem::take(&mut tail.lines) {
            let mut parts = line.parts;
            match parts.last_mut() {
                Some(part) if part.end == at => part.end = after,
                _ => parts.push(at..after),
            }
            for cells in least..=most {
                let end = advance(tail.steps[line.step].end, cells, tail.width);
                tail.steps.push(Step {
                    end,
                    before: vec![line.step],
                });
                let step = tail.steps.len() - 1;
                let parts = parts.clone();
                ways.add(&mut tail.steps, Line { parts, step });
            }
        }
        self.settle(tail, ways.lines);
        true
    }

    // Backspace removes the last glyph of each way the line can be, back to
    // the places its widths came from. An empty first line stays empty. An
    // empty later line would join the line before instead.
    fn erase_at_tail(&mut self) -> bool {
        let Some(tail) = &self.tail else {
            return false;
        };
        let first = self.left_edge.is_none() && tail.start == 0;
        if !first && tail.lines.iter().any(|line| line.parts.is_empty()) {
            return false;
        }
        let Some(mut tail) = self.tail.take() else {
            return false;
        };
        let mut ways = Ways::new();
        for mut line in std::mem::take(&mut tail.lines) {
            if line.parts.is_empty() {
                ways.add(&mut tail.steps, line);
                continue;
            }
            line.pop(&self.symbols);
            for before in tail.steps[line.step].before.clone() {
                let parts = line.parts.clone();
                ways.add(
                    &mut tail.steps,
                    Line {
                        parts,
                        step: before,
                    },
                );
            }
        }
        self.settle(tail, ways.lines);
        true
    }

    // Enter submits a line with text unless a backslash ends it, which
    // continues the draft on a new line instead.
    fn enter_at_tail(&mut self) {
        let Some(tail) = &self.tail else {
            return;
        };
        let prior = self.left_edge.as_ref().is_some_and(|edge| edge.nonblank)
            || has_text(&self.symbols[..tail.start]);
        let (mut submits, mut continues, mut stays) = (false, false, false);
        let mut continued_text = prior;
        for line in &tail.lines {
            let mut glyphs = line.glyphs(&self.symbols);
            if glyphs.next_back() == Some('\\') {
                continues = true;
                continued_text |= glyphs.any(|symbol| !blank_symbol(symbol));
            } else if prior
                || line
                    .glyphs(&self.symbols)
                    .any(|symbol| !blank_symbol(symbol))
            {
                submits = true;
            } else {
                stays = true;
            }
        }
        if submits {
            self.submissions += 1;
            self.symbols.clear();
            self.cursor = 0;
            self.left_edge = None;
            self.right_nonblank = None;
            self.tail = None;
        } else if continues && !stays {
            // Keep the earlier text only as a flag before the new line,
            // whose start is then known.
            self.symbols.clear();
            self.cursor = 0;
            self.left_edge = Some(ClippedPrefix {
                nonblank: continued_text,
                line_columns: Some(0),
            });
            self.tail = None;
        } else if continues {
            // Either a blank line stays or the draft continues.
            self.lose_position(true);
        }
    }

    // Ctrl+U at the end of a line whose last row start depends on glyph
    // widths: start from every place the whole line can end.
    fn enter_tail(&mut self) -> bool {
        if self.cursor != self.symbols.len() || self.right_nonblank.is_some() {
            return false;
        }
        let start = match self.symbols.rfind('\n') {
            Some(at) => at + 1,
            None if self
                .left_edge
                .as_ref()
                .is_none_or(|edge| edge.line_columns == Some(0)) =>
            {
                0
            }
            None => return false,
        };
        let Some(width) = self.row_width() else {
            return false;
        };
        let mut widest = (0, width);
        for symbol in self.symbols[start..].chars() {
            let Some((_, most)) = symbol_cells(symbol).filter(|cells| cells.1 <= width) else {
                return false;
            };
            widest = advance(widest, most, width);
        }
        let mut steps = vec![Step {
            end: (0, width),
            before: Vec::new(),
        }];
        let mut level = vec![0];
        for symbol in self.symbols[start..].chars() {
            let Some((least, most)) = symbol_cells(symbol) else {
                return false;
            };
            let mut next: std::collections::BTreeMap<Place, Vec<usize>> =
                std::collections::BTreeMap::new();
            for &step in &level {
                for cells in least..=most {
                    let end = advance(steps[step].end, cells, width);
                    next.entry(end).or_default().push(step);
                }
            }
            if next.len() > TAIL_LINES || steps.len() + next.len() > TAIL_STEPS {
                self.bound = Some(Bound {
                    width,
                    start,
                    end: widest,
                    typed: Vec::new(),
                });
                self.delete_bound_row();
                return true;
            }
            level.clear();
            for (end, mut before) in next {
                before.dedup();
                level.push(steps.len());
                steps.push(Step { end, before });
            }
        }
        let whole = start..self.symbols.len();
        let lines = level
            .into_iter()
            .map(|step| Line {
                parts: if whole.is_empty() {
                    Vec::new()
                } else {
                    vec![whole.clone()]
                },
                step,
            })
            .collect();
        self.tail = Some(Tail {
            width,
            start,
            steps,
            lines,
        });
        self.delete_tail_row();
        true
    }

    fn row_width(&self) -> Option<usize> {
        self.size
            .cols()
            .checked_sub(PROMPT_COLUMNS)
            .map(usize::from)
            .filter(|&width| width != 0)
    }

    fn discard_unresolved_home(&mut self) {
        if self.cursor_state != CursorState::Exact {
            self.lose_position(self.nonblank());
        }
    }

    fn insert(&mut self, ch: char) {
        let symbol = edit_symbol(ch);
        if self.type_at_tail(symbol) || self.type_at_bound(symbol) {
            return;
        }
        self.drop_tail();
        self.discard_unresolved_home();
        if self.symbols.len() + symbol.len_utf8() > DRAFT_WINDOW {
            // Drop distant whole graphemes on either side. Leave room for new
            // input without losing the edit immediately next to the cursor.
            let radius = DRAFT_WINDOW / 4;
            let start = self.symbols[..self.cursor]
                .grapheme_indices(true)
                .rev()
                .take_while(|(at, _)| self.cursor - at <= radius)
                .last()
                .map_or(self.cursor, |(at, _)| at);
            let retained = self.symbols[self.cursor..]
                .grapheme_indices(true)
                .map(|(at, cluster)| at + cluster.len())
                .take_while(|end| *end <= radius)
                .last()
                .unwrap_or(0);
            let end = self.cursor + retained;
            if start != 0 {
                self.left_edge
                    .get_or_insert(ClippedPrefix {
                        nonblank: false,
                        line_columns: Some(0),
                    })
                    .extend(&self.symbols[..start]);
            }
            if end < self.symbols.len() {
                *self.right_nonblank.get_or_insert(false) |= has_text(&self.symbols[end..]);
            }
            self.symbols.truncate(end);
            self.symbols.drain(..start);
            self.cursor -= start;
        }
        self.symbols.insert(self.cursor, symbol);
        self.cursor += symbol.len_utf8();
    }

    fn arrow(&mut self, action: char) {
        match action {
            'C' | 'D' if self.cursor_state == CursorState::SingleLineAnchor => {}
            'D' => self.left(false),
            'C' => self.right(),
            _ => self.forget_prefix(),
        }
    }

    fn left(&mut self, erase: bool) {
        if erase && (self.erase_at_tail() || self.erase_at_bound()) {
            return;
        }
        self.drop_tail();
        self.discard_unresolved_home();
        if let Some((at, _)) = self.symbols[..self.cursor]
            .grapheme_indices(true)
            .next_back()
        {
            if erase {
                self.symbols.drain(at..self.cursor);
            }
            self.cursor = at;
        } else if self.left_edge.is_some() {
            self.lose_position(self.nonblank());
        }
    }

    fn right(&mut self) {
        self.drop_tail();
        self.discard_unresolved_home();
        if let Some(next) = self.symbols[self.cursor..].graphemes(true).next() {
            self.cursor += next.len();
        } else if self.right_nonblank.is_some() {
            self.lose_position(self.nonblank());
        }
    }

    fn edit_target(&self, end: bool) -> Option<usize> {
        let limit = match self.symbols[self.cursor..].find('\n') {
            Some(offset) => self.cursor + offset,
            None if self.right_nonblank.is_some() => return None,
            None => self.symbols.len(),
        };
        // Ctrl+E crosses soft wraps. A known line end needs no estimate of
        // glyph widths or of the columns clipped off the left edge.
        if end {
            return Some(limit);
        }
        // Ctrl+A and Ctrl+U depend on the current visual row.
        let width = self.row_width()?;
        let (start, clipped) = if let Some(at) = self.symbols[..self.cursor].rfind('\n') {
            (at + 1, 0)
        } else {
            let columns = self
                .left_edge
                .as_ref()
                .map_or(Some(0), |edge| edge.line_columns)?;
            (0, columns)
        };
        let line = &self.symbols[start..limit];
        if !line.is_ascii() {
            if clipped != 0 {
                return None;
            }
            let upper: usize = line.chars().map(|ch| 1 + usize::from(!ch.is_ascii())).sum();
            if upper <= width {
                return Some(start);
            }
            return wrapped_row_start(line, self.cursor - start, width).map(|at| start + at);
        }
        let offset = clipped.checked_add(self.cursor - start)?;
        let column = if self.cursor == limit && offset != 0 {
            (offset - 1) % width + 1
        } else {
            offset % width
        };
        self.cursor.checked_sub(column)
    }

    fn edit_row(&mut self, byte: u8) {
        let Some(target) = self.edit_target(byte == 0x05) else {
            if byte == 0x01 && self.edit_target(true).is_some() {
                // Classify once. Only Ctrl+E restores an exact cursor position.
                self.cursor_state = if self.left_edge.is_none()
                    && self.right_nonblank.is_none()
                    && !self.symbols.contains('\n')
                {
                    CursorState::SingleLineAnchor
                } else {
                    CursorState::LineAnchor
                };
            } else if byte != 0x15 || !self.enter_tail() {
                self.lose_position(self.nonblank());
            }
            return;
        };
        if byte == 0x15 {
            self.symbols.drain(target..self.cursor);
        }
        self.cursor = target;
    }

    pub(super) fn pasting(&self) -> bool {
        self.paste.is_some()
    }

    pub(super) fn keys(&mut self, parser: &mut vte::Parser, mut bytes: &[u8]) -> u64 {
        // Match the exact delimiters across writes. Keep only a prefix length,
        // replaying non-paste escapes to the ordinary key parser unchanged.
        while let Some(&byte) = bytes.first() {
            if self.marker == 0 && byte != 0x1b {
                let end = bytes.iter().position(|&b| b == 0x1b).unwrap_or(bytes.len());
                // At most three UTF-8 bytes per inline UTF-16 unit, even
                // allowing for CRLF. Skip oversized bodies up to the next ESC.
                if let Some(paste) = &mut self.paste
                    && end > INLINE_LIMIT * 3
                {
                    paste.collapsed = true;
                    self.forget_prefix();
                } else if !self.paste.as_ref().is_some_and(|paste| paste.collapsed) {
                    parser.advance(self, &bytes[..end]);
                }
                bytes = &bytes[end..];
                continue;
            }
            let marker = if self.pasting() {
                PASTE_END
            } else {
                PASTE_START
            };
            if byte != marker[self.marker] {
                let prefix = std::mem::take(&mut self.marker);
                // Defused paste bodies cannot contain an unrelated escape.
                if self.paste.take().is_some() {
                    self.forget_prefix();
                }
                parser.advance(self, &marker[..prefix]);
                continue;
            }
            self.marker += 1;
            bytes = &bytes[1..];
            if self.marker == marker.len() {
                self.marker = 0;
                self.application_cursor = false;
                *parser = vte::Parser::default();
                self.paste = (!self.pasting()).then(Paste::default);
            }
        }
        std::mem::take(&mut self.submissions)
    }

    pub(super) fn paste(&mut self, body: &[u8]) {
        let Ok(text) = std::str::from_utf8(body) else {
            self.forget_prefix();
            return;
        };
        // A guarded write can be refused. Keep any manual frame fenced until
        // the writer decides whether to restore the draft snapshot.
        let previous = self.paste.replace(Paste::default());
        self.marker = 0;
        self.application_cursor = false;
        for ch in text.chars() {
            self.paste_char(ch);
            if self.paste.as_ref().is_some_and(|paste| paste.collapsed) {
                break;
            }
        }
        self.paste = previous;
    }

    // Keep the same normalized inline limits across all fragments. Once the
    // editor collapses a paste, even a trailing backslash belongs to the body.
    fn paste_char(&mut self, ch: char) -> bool {
        let Some(paste) = &mut self.paste else {
            return false;
        };
        if paste.collapsed {
            return true;
        }
        let after_cr = std::mem::replace(&mut paste.after_cr, ch == '\r');
        if after_cr && ch == '\n' {
            return true;
        }
        let ch = if ch == '\r' { '\n' } else { ch };
        paste.breaks += usize::from(ch == '\n');
        paste.length += if ch == '\t' { 4 } else { ch.len_utf16() };
        let max_breaks = usize::from(self.size.rows().saturating_sub(10).min(2));
        if paste.length > INLINE_LIMIT || paste.breaks > max_breaks {
            paste.collapsed = true;
            self.forget_prefix();
            return true;
        }
        match ch {
            '\t' => (0..4).for_each(|_| self.insert(' ')),
            '\n' => self.insert(ch),
            _ if ch.is_control() => self.forget_prefix(),
            _ => self.insert(ch),
        }
        true
    }
}

impl vte::Perform for RawDraft {
    fn print(&mut self, ch: char) {
        if self.paste_char(ch) {
            return;
        }
        if std::mem::take(&mut self.application_cursor) {
            self.arrow(ch);
        } else if ch == '\x7f' {
            self.left(true);
        } else {
            self.insert(ch);
        }
    }

    fn execute(&mut self, byte: u8) {
        if self.paste_char(char::from(byte)) {
            return;
        }
        self.application_cursor = false;
        if self.tail.is_some() {
            match byte {
                0x15 => {
                    self.delete_tail_row();
                    return;
                }
                b'\r' => {
                    self.enter_at_tail();
                    return;
                }
                // The cursor is already at the line end.
                0x05 => return,
                0x08 if self.erase_at_tail() => return,
                _ => self.drop_tail(),
            }
        }
        if self.bound.is_some() {
            match byte {
                0x15 => {
                    self.delete_bound_row();
                    return;
                }
                b'\r' => {
                    self.enter_at_bound();
                    return;
                }
                0x05 => return,
                0x08 if self.erase_at_bound() => return,
                _ => self.drop_tail(),
            }
        }
        match byte {
            0x01 if self.cursor_state != CursorState::Exact => return,
            0x05 => self.cursor_state = CursorState::Exact,
            _ => self.discard_unresolved_home(),
        }
        match byte {
            b'\r' if self.symbols[..self.cursor].ends_with('\\') => {
                self.symbols
                    .replace_range(self.cursor - 1..self.cursor, "\n");
            }
            b'\r' => {
                // The CLI leaves an empty or whitespace-only draft in its editor.
                // A gap in our bounded window may still contain submitted text.
                // Claude also treats U+FEFF as blank. Keep its editing boundary
                // in the draft until Enter, so cursor movement still sees it.
                if self.nonblank() {
                    self.submissions += 1;
                    self.symbols.clear();
                    self.cursor = 0;
                    self.left_edge = None;
                    self.right_nonblank = None;
                }
            }
            b'\n' => self.insert('\n'),
            0x01 | 0x05 | 0x15 => self.edit_row(byte),
            0x08 => self.left(true),
            _ => self.forget_prefix(),
        }
    }

    fn csi_dispatch(
        &mut self,
        params: &vte::Params,
        intermediates: &[u8],
        ignore: bool,
        action: char,
    ) {
        self.application_cursor = false;
        if ignore
            || !intermediates.is_empty()
            || params.len() != 1
            || !matches!(params.iter().next(), Some([0 | 1]))
        {
            self.forget_prefix();
            return;
        }
        self.arrow(action);
    }

    fn esc_dispatch(&mut self, intermediates: &[u8], ignore: bool, byte: u8) {
        if !ignore && intermediates.is_empty() && byte == b'O' {
            self.application_cursor = true;
        } else {
            self.forget_prefix();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_window_preserves_the_edit_beside_the_cursor() {
        for prefix in [
            DRAFT_WINDOW - 2,
            DRAFT_WINDOW - 1,
            DRAFT_WINDOW,
            DRAFT_WINDOW * 2,
        ] {
            for (keys, submissions) in [
                ("\\q\x7f\r", 0),
                ("\\q\x7f\x7f\r", 1),
                ("\\é\x1b[D\r", 0),
                ("\\q\x1b[D\x1b[C\r", 1),
            ] {
                let mut draft = RawDraft::default();
                let mut parser = vte::Parser::default();
                assert_eq!(draft.keys(&mut parser, &vec![b'x'; prefix]), 0);
                assert_eq!(
                    draft.keys(&mut parser, keys.as_bytes()),
                    submissions,
                    "{prefix}, {keys:?}"
                );
                assert!(draft.symbols.len() <= DRAFT_WINDOW);
                assert_eq!(draft.keys(&mut parser, b"next\r"), 1);
            }
        }
    }

    #[test]
    fn ctrl_u_across_clipped_input_preserves_prior_lines_and_the_suffix() {
        for length in [DRAFT_WINDOW, DRAFT_WINDOW + 1, DRAFT_WINDOW * 3] {
            for (prior, suffix, expected) in [
                ("", "", 0),
                (" \n", "", 0),
                ("x\n", "", 1),
                (" \n", "y\x1b[D", 1),
                ("", "y\x1b[D", 1),
                ("", "y\x1b[D\x15\x1b[C\x7f", 0),
            ] {
                for home in ["", "\x01"] {
                    let mut draft = RawDraft::default();
                    let mut parser = vte::Parser::default();
                    let keys = format!("{prior}{}{suffix}\x15{home}\r", " ".repeat(length));
                    assert_eq!(
                        draft.keys(&mut parser, keys.as_bytes()),
                        expected,
                        "length={length}, prior={prior:?}, suffix={suffix:?}, home={home:?}"
                    );
                    assert_eq!(draft.keys(&mut parser, b"ordinary\r"), 1);
                }
            }
        }
    }

    #[test]
    fn row_edits_preserve_only_proven_blank_or_continued_drafts() {
        for (prefix, keys, expected) in [
            ("x".repeat(117), "\x7f\x15\r", 0),
            ("x".repeat(118), "\x08\x15\r", 1),
            ("x".repeat(117), "\x01\x7f\x15\r", 1),
            ("x".repeat(117), "\x15\x15\r", 0),
            ("x".repeat(116), "\\\x01\r", 1),
            ("x".repeat(116), "\\\x05\r", 0),
            ("x".repeat(116), "\\\x01\x05\r", 0),
            ("x".repeat(115), "\\q\x15\r", 0),
            ("x".repeat(115), "\\q\x01\r", 0),
            ("x".repeat(115), "\\q\x1b[D\x1b[D\x05\r", 1),
            ("x".repeat(115), "q\\\x1b[D\x1b[D\x05\r", 0),
            ("x".repeat(115), "\\é\x1b[D\x1b[D\x05\r", 1),
            ("x".repeat(115), "é\\\x1b[D\x1b[D\x05\r", 0),
            ("x".repeat(115), "é\\\nq\x1b[D\x1b[D\x01\x05\r", 0),
            ("x".repeat(115), "\\é\n\\\x1b[D\x1b[D\x01\x05\r", 1),
            ("é".repeat(DRAFT_WINDOW / 2 + 1), "\\\x1b[D\x05\r", 0),
            (" ".repeat(116), "x\x15\r", 0),
            (" ".repeat(116), "xy\x1b[D\x15\r", 1),
            ("x".repeat(DRAFT_WINDOW + 1), "\x15\x01\r", 1),
            (" ".repeat(DRAFT_WINDOW + 1), "\x01\r", 0),
            (format!("x{}", " ".repeat(DRAFT_WINDOW)), "\x15\r", 1),
            ("界".repeat(59), "\x15\r", 1),
            ("界".repeat(58), "\x15\r", 0),
            ("界".repeat(59), "\x15\x15\r", 0),
            (format!("{}é", "界".repeat(58)), "\x15\r", 1),
            (format!("{}é", "界".repeat(58)), "\x15\x15\r", 0),
            // One cell fits the first row, two start the next one. Either
            // way, two deletions clear the draft.
            (format!("x{}é", "界".repeat(57)), "\x15\r", 1),
            (format!("x{}é", "界".repeat(57)), "\x15\x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15\x15\x15\r", 0),
            // Typing after the first deletion still fits the bounded row.
            (format!("x{}é", "界".repeat(57)), "\x15y\x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15y\r", 1),
            (format!("x{}é", "界".repeat(57)), "\x15yz\x7f\x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15yzw\x7f\x7f\x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15yzw\x7f\x08\x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15yzw\x7f\x15\r", 1),
            // Backspace before any typed text removes an unknown glyph.
            (format!("x{}é", "界".repeat(57)), "\x15y\x7f\x7f\x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15\x7f\x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15\x7f\r", 1),
            // Each Backspace into the kept text frees at least one cell.
            (format!("{}éz", "x".repeat(115)), "\x15\x7fy\x15\r", 0),
            (format!("{}éz", "x".repeat(115)), "\x15\x7f\x7fyz\x15\r", 0),
            (format!("{}éz", "x".repeat(115)), "\x15\x08y\x15\r", 0),
            (format!("{}éz", "x".repeat(115)), "\x15\x7fyz\x15\r", 1),
            (format!("{}éz", "x".repeat(115)), "\x15y\x15\r", 1),
            // Backspace removes 界 if é takes one cell, else é. Each way
            // keeps the widths that made it, so yz fits the first row.
            (format!("{}é界z", "x".repeat(113)), "\x15\x7fyz\x15\r", 0),
            (format!("{}é界z", "x".repeat(113)), "\x15\x08yz\x15\r", 0),
            (format!("{}é界z", "x".repeat(113)), "\x15\x7fyzw\x15\r", 1),
            (
                format!("{}é界z", "x".repeat(113)),
                "\x15\x7f\x7fyzw\x15\r",
                0,
            ),
            (format!("x{}é", "界".repeat(57)), "\x15yz\x15\r", 1),
            (format!("x{}é", "界".repeat(57)), "\x15 \x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15\\\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15\\\x7f\r", 1),
            (format!("x{}é", "界".repeat(57)), "\x15\x05\x15\r", 0),
            (format!("x{}é", "界".repeat(57)), "\x15\x1b[D\x15\r", 1),
            (format!("prior\n{}", "界".repeat(59)), "\x15\x15\r", 1),
            (format!(" \n{}", "界".repeat(59)), "\x15\x15\r", 0),
            ("界".repeat(117), "\x15\x15\r", 1),
            ("界".repeat(117), "\x15\x15\x15\r", 0),
            ("界".repeat(59), "\x1b[D\x15\x15\r", 1),
            ("界".repeat(59), "\x01\x05\x15\x15\r", 0),
            ("界".repeat(58), "\\\x01\r", 1),
            ("界".repeat(58), "\\\x01\x05\r", 0),
            ("x".repeat(114), "\\界\x15\r", 0),
            ("界".repeat(58), "e\u{301}\x7f\x15\r", 0),
            ("界".repeat(58), "👩‍💻\x7f\x15\r", 0),
            ("界".repeat(116), "👩‍💻\x15\x15\r", 1),
            ("界".repeat(59), "\x1b[A\x15\x15\r", 1),
            ("界".repeat(DRAFT_WINDOW), "\x15\x15\r", 1),
            ("界".repeat(59), "\x7f\x15\r", 0),
            ("😀".repeat(60), "\x15\r", 1),
            ("\u{3000}".repeat(90), "\x15\x01\r", 0),
        ] {
            let mut draft = RawDraft::new(TerminalSize::new(120, 38).unwrap());
            let mut parser = vte::Parser::default();
            assert_eq!(draft.keys(&mut parser, prefix.as_bytes()), 0);
            assert_eq!(
                draft.keys(&mut parser, keys.as_bytes()),
                expected,
                "{} {keys:?}",
                prefix.len()
            );
            assert_eq!(draft.keys(&mut parser, b"next\r"), 1);
        }
    }

    #[test]
    fn ctrl_u_keeps_whole_glyphs_when_a_wide_cell_would_straddle_the_edge() {
        for (cols, line, retained) in [
            (120, "界".repeat(57), 0),
            (120, "界".repeat(58), 0),
            (120, "界".repeat(59), 58),
            (120, "界".repeat(60), 58),
            (120, format!("{}é", "界".repeat(58)), 58),
            (120, format!("{}©", "界".repeat(58)), 58),
            (120, "Ａ".repeat(59), 58),
            (120, "😀".repeat(59), 58),
            (120, "각".repeat(59), 58),
            (120, "ｱ".repeat(117), 116),
            (119, "界".repeat(58), 57),
            (120, format!("{}界", "x".repeat(115)), 115),
            (120, format!("a{}b界", "界".repeat(57)), 59),
            (120, format!("a{}界", "界".repeat(57)), 58),
        ] {
            let mut draft = RawDraft::new(TerminalSize::new(cols, 38).unwrap());
            let mut parser = vte::Parser::default();
            for byte in line.as_bytes().chunks(1) {
                assert_eq!(draft.keys(&mut parser, byte), 0);
            }
            assert_eq!(draft.keys(&mut parser, b"\x15"), 0);
            assert_eq!(draft.symbols.graphemes(true).count(), retained, "{line}");
            assert_eq!(draft.cursor, draft.symbols.len());
            assert_eq!(draft.keys(&mut parser, b"\x15\r"), 0);
            assert_eq!(draft.keys(&mut parser, b"ordinary\r"), 1);
        }
    }

    #[test]
    fn ctrl_u_bounds_the_rows_that_ambiguous_widths_leave() {
        // At two cells each, 58 accented glyphs fill a 116-column row.
        for (line, rows) in [
            (format!("x{}é", "界".repeat(57)), 2),
            ("é".repeat(66), 2),
            ("é".repeat(117), 3),
            // Too many ways to track: the widest rows bound it instead.
            ("é".repeat(400), 7),
            (format!("first\n{}", "é".repeat(66)), 2),
        ] {
            for deletions in 1..=rows {
                let mut draft = RawDraft::new(TerminalSize::new(120, 38).unwrap());
                let mut parser = vte::Parser::default();
                assert_eq!(draft.keys(&mut parser, line.as_bytes()), 0);
                for _ in 0..deletions {
                    assert_eq!(draft.keys(&mut parser, b"\x15"), 0);
                }
                let prior = line.contains('\n');
                let submits = deletions < rows || prior;
                assert_eq!(
                    draft.keys(&mut parser, b"\r"),
                    u64::from(submits),
                    "{line} {deletions}"
                );
                if deletions == rows && !prior {
                    assert_eq!(draft.symbols, "");
                    assert_eq!(draft.tail, None);
                    assert_eq!(draft.bound, None);
                }
                assert_eq!(draft.keys(&mut parser, b"ordinary\r"), 1);
            }
        }
    }

    #[test]
    fn the_widest_rows_bound_a_line_with_too_many_ways() {
        let six = "\x15".repeat(6);
        for (keys, expected) in [
            ("\x15".repeat(7) + "\r", 0),
            ("\x15".repeat(3) + "\r", 1),
            // A typed backslash still continues the draft.
            ("\x15\\\r".to_owned(), 0),
            ("\x15\\x\r".to_owned(), 1),
            // Backspace frees a cell of the last row the bound allows.
            (six.clone() + "\x7f\x15\r", 0),
            (six.clone() + "\x08\x15\r", 0),
            (six.clone() + "\x7f\r", 1),
            // Backspace over a typed glyph restores the bound before it,
            // across the wrap the glyph caused.
            (six.clone() + "界\x7f\x15\r", 0),
            (six.clone() + "界\x08\x15\r", 0),
            (six.clone() + "界界\x7f\x7f\x15\r", 0),
            (six.clone() + "界\x7f\r", 1),
            (six + "界y\x7f\x15\r", 1),
        ] {
            let mut draft = RawDraft::new(TerminalSize::new(120, 38).unwrap());
            let mut parser = vte::Parser::default();
            assert_eq!(draft.keys(&mut parser, "é".repeat(400).as_bytes()), 0);
            assert_eq!(draft.keys(&mut parser, b"\x15"), 0);
            assert!(draft.bound.is_some());
            assert_eq!(draft.tail, None);
            assert_eq!(
                draft.keys(&mut parser, &keys.as_bytes()[1..]),
                expected,
                "{keys:?}"
            );
            assert_eq!(draft.keys(&mut parser, b"next\r"), 1);
        }
    }

    #[test]
    fn unresolved_home_only_preserves_the_unedited_logical_end() {
        for (prefix, after_arrow) in [
            ("x".repeat(115), 0),
            (format!("first\n{}", "x".repeat(115)), 1),
            ("x".repeat(DRAFT_WINDOW + 1), 1),
        ] {
            for (keys, expected) in [
                ("\x05\r", 0),
                ("\x01\x05\r", 0),
                ("\r", 1),
                ("\x15\x05\r", 1),
                ("\x7f\x05\r", 1),
                ("q\x05\r", 1),
                ("\x1b[C\x05\r", after_arrow),
                ("\x1b[D\x05\r", after_arrow),
                ("\x1bOD\x1bOC\x01\x05\x05\r", after_arrow),
                ("\x1b[D\r", 1),
                ("\x1b[Cq\x05\r", 1),
                ("\x1b[D\x7f\x05\r", 1),
                ("\x1b[D\x15\x05\r", 1),
                ("\x1b[2D\x05\r", 1),
            ] {
                let mut draft = RawDraft::new(TerminalSize::new(120, 38).unwrap());
                let mut parser = vte::Parser::default();
                let line = format!("{prefix}é\\\x01");
                assert_eq!(draft.keys(&mut parser, line.as_bytes()), 0);
                let submissions = draft.keys(&mut parser, keys.as_bytes());
                assert_eq!(submissions, expected, "{} {keys:?}", prefix.len());
                assert_eq!(draft.keys(&mut parser, b"ordinary\r"), 1);
            }
        }
    }

    #[test]
    fn repeated_arrows_keep_the_only_line_until_end_restores_the_cursor() {
        let left = "\x1b[D".repeat(120);
        let right = "\x1b[C".repeat(120);
        for (tail, at_end, before_end) in [("é\\", 0, 1), ("\\é", 1, 0)] {
            let keys = format!("{}{tail}\x01{left}\x01{right}\x1bOD\x05", "x".repeat(115));
            for (finish, expected) in [("\r", at_end), ("\x1b[D\r", before_end)] {
                let mut draft = RawDraft::new(TerminalSize::new(120, 38).unwrap());
                let mut parser = vte::Parser::default();
                for byte in keys.as_bytes().chunks(1) {
                    assert_eq!(draft.keys(&mut parser, byte), 0);
                }
                assert_eq!(draft.keys(&mut parser, finish.as_bytes()), expected);
                assert_eq!(draft.keys(&mut parser, b"ordinary\r"), 1);
            }
        }
    }

    #[test]
    fn ctrl_e_does_not_treat_a_clipped_backslash_as_the_line_end() {
        for tail in ["\\q", "\\ "] {
            let mut draft = RawDraft::new(TerminalSize::new(120, 38).unwrap());
            let mut parser = vte::Parser::default();
            let line = format!("{}{tail}", "x".repeat(DRAFT_WINDOW - 2));
            assert_eq!(draft.keys(&mut parser, line.as_bytes()), 0);
            // Inserting here leaves the backslash at the right edge of the
            // retained window. Even a clipped space is still part of the line.
            for _ in 0..=DRAFT_WINDOW / 4 {
                assert_eq!(draft.keys(&mut parser, b"\x1b[D"), 0);
            }
            assert_eq!(draft.keys(&mut parser, "é".as_bytes()), 0);
            assert!(draft.symbols.ends_with('\\'));
            let mut home = draft.clone();
            assert_eq!(home.keys(&mut parser, b"\x01\x05\r"), 1);
            assert_eq!(draft.keys(&mut parser, b"\x05\r"), 1);
            assert_eq!(draft.keys(&mut parser, b"next\r"), 1);
        }
    }

    #[test]
    fn clipped_row_deletion_keeps_the_full_wrapped_prefix() {
        let mut draft = RawDraft::new(TerminalSize::new(120, 38).unwrap());
        let mut parser = vte::Parser::default();
        for (length, retained) in [(115, 0), (116, 0), (117, 116), (8193, 8120)] {
            for _ in 0..length {
                assert_eq!(draft.keys(&mut parser, b"x"), 0);
            }
            assert_eq!(draft.keys(&mut parser, b"\x15"), 0);
            let clipped = draft
                .left_edge
                .as_ref()
                .map_or(0, |edge| edge.line_columns.unwrap());
            assert_eq!(clipped + draft.cursor, retained);
            assert_eq!(draft.keys(&mut parser, b"\r"), u64::from(retained != 0));
        }
    }

    #[test]
    fn cursor_and_grapheme_edits_classify_enter_across_packet_boundaries() {
        for (keys, submissions) in [
            ("\r\r", 0),
            ("scratch\x15\r", 0),
            ("\x01\r", 0),
            ("scratch\x01\r", 1),
            ("xy\x1b[D\x15\r", 1),
            ("one\ntwo\x15\r", 1),
            (" \n \r", 0),
            ("\u{feff}\r", 0),
            (" \u{feff} \r", 0),
            ("\u{feff}x\u{feff}\r", 1),
            ("\u{feff}\u{301}\x7f\r", 0),
            ("x\x7f\r", 0),
            ("x\x1b[D\r", 1),
            ("\x1b[A\r", 1),
            ("first\\\x05\r", 0),
            ("first\\\x1b[D\x05\r", 0),
            ("first\\\nq\x1b[D\x1b[D\x1b[D\x05\r", 0),
            ("first\\q\x1b[D\x05\r", 1),
            ("first\\q\x1b[D\r", 0),
            ("first\\q\x1b[D\x1b[C\r", 1),
            ("first\\q\x1bOD\r", 0),
            ("first\\q\x1b[1D\r", 0),
            ("first\\q\x1b[2D\r", 1),
            ("\x1b[20Xordinary\r", 1),
            ("\x1b[0200~ordinary\r", 1),
            ("\x1b[200~draft\\\x1b[201Xordinary\r", 1),
            ("\x1b[200~draft\\\x1b[Dordinary\r", 1),
            ("\x1b[200~a\rb\x1b[201~\x1b[200~c\rd\x1b[201~\r", 1),
            ("\x1b[200~a\r\nb\r\nc\\\x1b[201~\r", 0),
            ("\x1b[200~a\\👩‍💻\x1b[201~\x7f\r", 0),
            ("first\\é\x7f\r", 0),
            ("first\\e\u{301}q\x1b[D\x1b[D\r", 0),
            ("first\\e\u{301}\x7f\r", 0),
            ("first\\👩‍💻\x7f\r", 0),
            ("first\\🇫🇷\x7f\r", 0),
            ("first\\\u{301}\x7f\r", 1),
            ("first\\q\x1b[D\x7f\r", 1),
            ("first\\q\x1b[D\rp\x1b[C\r", 1),
            ("ordinary\r", 1),
        ] {
            let bytes = keys.as_bytes();
            for split in 0..=bytes.len() {
                let mut draft = RawDraft::default();
                let mut parser = vte::Parser::default();
                let first = draft.keys(&mut parser, &bytes[..split]);
                assert_eq!(
                    first + draft.keys(&mut parser, &bytes[split..]),
                    submissions,
                    "{keys:?} at {split}"
                );
            }
            let mut draft = RawDraft::default();
            let mut parser = vte::Parser::default();
            assert_eq!(
                bytes
                    .chunks(1)
                    .map(|part| draft.keys(&mut parser, part))
                    .sum::<u64>(),
                submissions,
                "{keys:?} byte by byte"
            );
        }
    }
}
