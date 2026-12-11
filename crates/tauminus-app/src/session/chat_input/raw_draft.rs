// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use icu_properties::props::{ExtendedPictographic, GraphemeClusterBreak, IndicConjunctBreak};
use icu_properties::{CodePointMapData, CodePointSetData};
use tauminus_domain::TerminalSize;
use unicode_segmentation::UnicodeSegmentation;

const DRAFT_WINDOW: usize = 8192;

fn has_text(symbols: &str) -> bool {
    !symbols.trim_matches([' ', '\n', '\u{feff}']).is_empty()
}

#[derive(Default)]
enum LeftEdge {
    #[default]
    Start,
    // Ctrl+U preserves earlier lines. If the clipped prefix then ends in a
    // newline, its boundary is also a known Ctrl+A destination.
    Clipped {
        nonblank: bool,
        through_newline: Option<bool>,
        ends_at_newline: bool,
    },
    Unknown,
}

impl LeftEdge {
    fn clip(&mut self, symbols: &str) {
        if symbols.is_empty() {
            return;
        }
        let (nonblank, mut through_newline) = match *self {
            Self::Start => (false, None),
            Self::Clipped {
                nonblank,
                through_newline,
                ..
            } => (nonblank, through_newline),
            Self::Unknown => return,
        };
        if let Some((lines, _)) = symbols.rsplit_once('\n') {
            through_newline = Some(nonblank || has_text(lines));
        }
        *self = Self::Clipped {
            nonblank: nonblank || has_text(symbols),
            through_newline,
            ends_at_newline: symbols.ends_with('\n'),
        };
    }

    fn erase_to_line_start(&mut self) {
        if let Self::Clipped {
            nonblank,
            through_newline,
            ends_at_newline,
        } = self
        {
            match *through_newline {
                Some(earlier_text) => {
                    *nonblank = earlier_text;
                    *ends_at_newline = true;
                }
                None => *self = Self::Start,
            }
        }
    }
}

// Keep editing boundaries and literal backslashes without storing the user's text.
// Representatives have the same Unicode grapheme-break properties as the input.
fn edit_symbol(ch: char) -> char {
    use GraphemeClusterBreak as G;
    use IndicConjunctBreak as I;
    match ch {
        '\\' | '\n' | ' ' | '\u{feff}' => return ch,
        _ if ch.is_whitespace() => return ' ',
        _ if ch.is_ascii() => return 'x',
        _ => {}
    }
    let indic = CodePointMapData::<I>::new().get(ch);
    match CodePointMapData::<G>::new().get(ch) {
        G::Other if indic == I::Consonant => 'क',
        G::Other if CodePointSetData::new::<ExtendedPictographic>().contains(ch) => '😀',
        G::Other => 'x',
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
        _ => '\u{0}',
    }
}

#[derive(Default)]
pub(super) struct RawDraft {
    symbols: String,
    cursor: usize,
    left_edge: LeftEdge,
    unknown_right: bool,
    size: TerminalSize,
    submissions: u64,
    application_cursor: bool,
}

impl RawDraft {
    pub(super) fn new(size: TerminalSize) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }

    pub(super) fn resize(&mut self, size: TerminalSize) {
        self.size = size;
    }

    pub(super) fn forget_prefix(&mut self) {
        self.symbols.clear();
        self.cursor = 0;
        self.left_edge = LeftEdge::Unknown;
        self.unknown_right = true;
        self.application_cursor = false;
    }

    fn insert(&mut self, ch: char) {
        let symbol = edit_symbol(ch);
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
            self.left_edge.clip(&self.symbols[..start]);
            self.unknown_right |= end < self.symbols.len();
            self.symbols.truncate(end);
            self.symbols.drain(..start);
            self.cursor -= start;
        }
        self.symbols.insert(self.cursor, symbol);
        self.cursor += symbol.len_utf8();
    }

    fn left(&mut self, erase: bool) {
        if let Some((at, _)) = self.symbols[..self.cursor]
            .grapheme_indices(true)
            .next_back()
        {
            if erase {
                self.symbols.drain(at..self.cursor);
            }
            self.cursor = at;
        } else if !matches!(self.left_edge, LeftEdge::Start) {
            self.forget_prefix();
        }
    }

    fn right(&mut self) {
        if let Some(next) = self.symbols[self.cursor..].graphemes(true).next() {
            self.cursor += next.len();
        } else if self.unknown_right {
            self.forget_prefix();
        }
    }

    pub(super) fn keys(&mut self, parser: &mut vte::Parser, bytes: &[u8]) -> u64 {
        parser.advance(self, bytes);
        std::mem::take(&mut self.submissions)
    }

    pub(super) fn paste(&mut self, body: &[u8]) {
        // Claude 2.1.286 collapses long pastes into an editable placeholder.
        // Allow only text whose normalized size fits its inline limits.
        let max_breaks = usize::from(self.size.rows().saturating_sub(10).min(2));
        let mut breaks = 0;
        let mut length = 0;
        let Ok(text) = std::str::from_utf8(body) else {
            self.forget_prefix();
            return;
        };
        let mut chars = text.chars().peekable();
        while let Some(mut ch) = chars.next() {
            if ch == '\r' {
                chars.next_if_eq(&'\n');
                ch = '\n';
            }
            breaks += usize::from(ch == '\n');
            length += if ch == '\t' { 4 } else { ch.len_utf16() };
            if length > 800 || breaks > max_breaks {
                self.forget_prefix();
                return;
            }
            match ch {
                '\t' => (0..4).for_each(|_| self.insert(' ')),
                '\n' => self.insert(ch),
                _ if ch.is_control() => self.forget_prefix(),
                _ => self.insert(ch),
            }
        }
    }
}

impl vte::Perform for RawDraft {
    fn print(&mut self, ch: char) {
        if std::mem::take(&mut self.application_cursor) {
            match ch {
                'D' => self.left(false),
                'C' => self.right(),
                _ => self.forget_prefix(),
            }
        } else if ch == '\x7f' {
            self.left(true);
        } else {
            self.insert(ch);
        }
    }

    fn execute(&mut self, byte: u8) {
        self.application_cursor = false;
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
                let left_has_text = matches!(
                    self.left_edge,
                    LeftEdge::Unknown | LeftEdge::Clipped { nonblank: true, .. }
                );
                if left_has_text || self.unknown_right || has_text(&self.symbols) {
                    self.submissions += 1;
                    self.symbols.clear();
                    self.cursor = 0;
                    self.left_edge = LeftEdge::Start;
                    self.unknown_right = false;
                }
            }
            b'\n' => self.insert('\n'),
            0x01 | 0x15 => {
                // Ctrl+A moves to the beginning of the current line. Ctrl+U
                // also removes the text between that position and the cursor.
                let start = self.symbols[..self.cursor].rfind('\n').map(|at| at + 1);
                if byte == 0x15 {
                    if start.is_none() {
                        self.left_edge.erase_to_line_start();
                    }
                    let start = start.unwrap_or(0);
                    self.symbols.drain(start..self.cursor);
                    self.cursor = start;
                } else if let Some(start) = start {
                    self.cursor = start;
                } else if matches!(
                    self.left_edge,
                    LeftEdge::Start
                        | LeftEdge::Clipped {
                            ends_at_newline: true,
                            ..
                        }
                ) {
                    self.cursor = 0;
                } else {
                    self.forget_prefix();
                }
            }
            0x05 => {
                if let Some(offset) = self.symbols[self.cursor..].find('\n') {
                    self.cursor += offset;
                } else if self.unknown_right {
                    self.forget_prefix();
                } else {
                    self.cursor = self.symbols.len();
                }
            }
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
            || !matches!(params.iter().next(), Some([0] | [1]))
        {
            self.forget_prefix();
            return;
        }
        match action {
            'D' => self.left(false),
            'C' => self.right(),
            _ => self.forget_prefix(),
        }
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
                    let keys = format!("{prior}{}{suffix}\x15{home}\r", "a".repeat(length));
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
