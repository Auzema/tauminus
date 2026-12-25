// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the tests of the holder share: random terminal output, and a user's
//! terminal to compare.

use std::fmt::Write as _;

use avt::Line;
use tauminus_domain::TerminalSize;
use tauminus_domain::hold::Profile;

use super::model::{Model, paint};

/// A small generator, so a failure names its seed.
pub(super) struct Random(u64);

impl Random {
    pub(super) fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    pub(super) fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33).unwrap() % n
    }

    /// Anything a program can write, with much of what starts a sequence.
    pub(super) fn rubbish(&mut self) -> Vec<u8> {
        const STARTS: [&[u8]; 10] = [
            b"\x1b[",
            b"\x1b]",
            b"\x1bP",
            b"\x1b",
            b"\x9b",
            b"\x1b[?",
            b"\x1b[99999;",
            b"\xe4\xb8",
            b"\xf0\x9f\x98\x80",
            b"\x1b\\",
        ];
        let mut out = STARTS[self.below(STARTS.len())].to_vec();
        for _ in 0..self.below(12) {
            out.push(match self.below(4) {
                0 => u8::try_from(self.below(256)).unwrap(),
                1 => b"0123456789;:"[self.below(12)],
                _ => u8::try_from(0x20 + self.below(0x5f)).unwrap(),
            });
        }
        out
    }

    /// One piece of what programs write.
    pub(super) fn piece(&mut self) -> String {
        let n = self.below(12) + 1;
        match self.below(34) {
            0..=6 => "word ".repeat(n % 5 + 1),
            7 => "\u{4e2d}\u{6587}".repeat(n),
            8 => "e\u{301}a\u{308}".into(),
            9 => "o\u{302}".into(),
            10..=16 => "\r\n".into(),
            17 => "\n".repeat(n),
            18 => "\r".into(),
            19 => "\t".into(),
            20 => format!("\x1b[{n};{}H", self.below(20) + 1),
            21 => format!("\x1b[3{}m", n % 8),
            22 => format!("\x1b[4{}m", n % 8),
            23 => "\x1b[m".into(),
            24 => format!("\x1b[{}J", n % 3),
            25 => format!("\x1b[{}K", n % 3),
            26 => format!("\x1b[{};{}r", n % 4 + 1, n % 4 + 4),
            27 => "\x1b[r".into(),
            28 => ["\x1b[?1049h", "\x1b[?1049l"][n % 2].into(),
            29 => format!(
                "\x1b[{}{}",
                n % 4,
                ['A', 'B', 'C', 'D', 'L', 'M', 'P', '@'][n % 8]
            ),
            30 => [
                "\x1b[?6h", "\x1b[?6l", "\x1b[?7l", "\x1b[?7h", "\x1b[4h", "\x1b[4l",
            ][n % 6]
                .into(),
            31 => "\x1b]2;a title\x07".into(),
            32 => ["\x1b7", "\x1b8", "\x1bM", "\x1b(0", "\x1b(B"][n % 5].into(),
            _ => "\x1b[38;2;1;2;3m\u{1f600}\x1b[0m".into(),
        }
    }
}

pub(super) fn size(cols: u16, rows: u16) -> TerminalSize {
    TerminalSize::new(cols, rows).unwrap()
}

pub(super) fn blank(cols: u16, rows: u16) -> Model {
    Model::new(
        size(cols, rows),
        Profile::default(),
        super::history::BYTES,
        0,
    )
}

/// A row as the user sees it: spaces at its end look like empty cells.
fn seen(line: &Line) -> String {
    plain_end(&paint(line))
}

/// What the row looks like: text, colours, and nothing of how it was made.
fn plain_end(row: &str) -> String {
    let mut terminal = avt::Terminal::new(64, 1).unwrap();
    terminal.feed(row);
    let mut out = String::new();
    let mut last = (None, None);
    for cell in terminal.screen().line(0).unwrap().cells() {
        let text: String = cell.chars().collect();
        let blank = text.trim().is_empty();
        let pen = cell.pen();
        let style = (
            if blank { last.0 } else { pen.foreground() },
            pen.background(),
        );
        if style != last {
            write!(out, "{style:?}").unwrap();
            last = style;
        }
        out.push_str(if blank { " " } else { &text });
    }
    out.trim_end().into()
}

/// A user's terminal, for which the bytes are decoded as they come.
pub(super) struct User(pub(super) Model);

impl User {
    pub(super) fn write(&mut self, bytes: impl AsRef<[u8]>) {
        self.0.feed(bytes.as_ref());
    }

    pub(super) fn lines(&self) -> Vec<String> {
        let mut all: Vec<String> = Vec::new();
        for kept in self.0.history().read(0, usize::MAX) {
            all.push(plain_end(&String::from_utf8(kept.bytes).unwrap()));
        }
        let terminal = self.0.terminal();
        all.extend(terminal.primary_screen().all_lines().map(seen));
        all
    }

    pub(super) fn screen(&mut self) -> (Vec<String>, (usize, usize), String) {
        self.0.finish();
        let terminal = self.0.terminal();
        let modes = self.0.restored_modes();
        let cursor = terminal.cursor();
        (
            terminal.screen().visible_lines().map(seen).collect(),
            (cursor.col, cursor.row),
            modes,
        )
    }

    pub(super) fn resize(&mut self, size: TerminalSize) {
        self.0.resize(size);
    }

    /// The scrollback alone.
    pub(super) fn above(&self) -> Vec<String> {
        let mut lines = self.lines();
        lines.truncate(lines.len() - usize::from(self.0.size().rows()));
        lines
    }
}
