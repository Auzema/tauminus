// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Only replace ASCII protocol cells before publishing bytes. The screen
//! parser drives reporting but drops styling, combining marks and history.

use super::prompt;

const MAX_PENDING: usize = 8192;

// Distinguish text bytes from VT instructions across arbitrary PTY reads.
// Screen interprets the actual cursor movements and redraws.
#[derive(Default)]
enum Escape {
    #[default]
    Text,
    Start,
    Intermediate,
    Csi,
    Osc,
    String,
}

impl Escape {
    fn printable(&mut self, byte: u8) -> bool {
        use Escape::{Csi, Intermediate, Osc, Start, Text};
        *self = match (&*self, byte) {
            (_, 0x1b) => Start,
            (_, 0x18 | 0x1a) | (Osc, 7) => Text,
            (Text, _) => return byte.is_ascii_graphic() || !byte.is_ascii(),
            (Start, b'[') => Csi,
            (Start, b']') => Osc,
            (Start, b'P' | b'X' | b'^' | b'_') => Self::String,
            (Start | Intermediate, 0x20..=0x2f) => Intermediate,
            (Start | Intermediate, 0x30..=0x7e) | (Csi, 0x40..=0x7e) => Text,
            _ => return false,
        };
        false
    }
}

pub(super) struct ViewerOutput {
    escape: Escape,
    tokens: [Vec<u8>; 4],
    brief: Vec<u8>,
    echo: usize,
    // Original bytes of a possible prefix, and offsets of the visible
    // characters in it. Never publish a partial match between reads.
    pending: Vec<u8>,
    letters: Vec<u8>,
    positions: Vec<usize>,
}

impl ViewerOutput {
    pub(super) fn new(tag: &str) -> Self {
        let brief = prompt("", tag).bytes().filter(u8::is_ascii_graphic).collect();
        Self {
            escape: Escape::Text,
            tokens: ["RESULT", "END", "ASK", ""].map(|label| format!("{label}{tag}").into_bytes()),
            brief,
            echo: 0,
            pending: Vec::new(),
            letters: Vec::new(),
            positions: Vec::new(),
        }
    }

    pub(super) fn feed(&mut self, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(data.len());
        for &byte in data {
            if self.pending.len() == MAX_PENDING {
                self.flush(&mut out, true);
            }
            if !self.escape.printable(byte) {
                if self.pending.is_empty() {
                    out.push(byte);
                } else {
                    self.pending.push(byte);
                }
                continue;
            }

            // Follow only the exact generated brief up to "Assignment:".
            // A clipped echo must never swallow an unrelated reply.
            if self.echo != 0 {
                if self.brief.get(self.echo) == Some(&byte) {
                    self.echo += 1;
                    out.push(b' ');
                    continue;
                }
                self.echo = 0;
            }
            if self.pending.is_empty()
                && self.tokens.iter().all(|word| word[0] != byte)
                && self.brief[0] != byte
            {
                out.push(byte);
                continue;
            }
            self.positions.push(self.pending.len());
            self.letters.push(byte);
            self.pending.push(byte);
            self.resolve(&mut out);
        }
        out
    }

    fn resolve(&mut self, out: &mut Vec<u8>) {
        // Retry remaining suffixes on mismatch, e.g. "ERRORRESULT...".
        for start in 0..self.letters.len() {
            let candidate = &self.letters[start..];
            let brief = self.brief.starts_with(candidate);
            if !brief && !self.tokens.iter().any(|word| word.starts_with(candidate)) {
                continue;
            }
            let complete = if brief {
                candidate == b"YouareaTauminusworker."
            } else {
                self.tokens.iter().any(|word| word == candidate)
            };
            if complete && brief {
                self.echo = candidate.len();
            }
            if start > 0 {
                let offset = self.positions[start];
                out.extend(self.pending.drain(..offset));
                self.letters.drain(..start);
                self.positions.drain(..start);
                for position in &mut self.positions {
                    *position -= offset;
                }
            }
            if complete {
                self.flush(out, true);
            }
            return;
        }
        self.flush(out, false);
    }

    fn flush(&mut self, out: &mut Vec<u8>, mask: bool) {
        if mask {
            for &position in &self.positions {
                self.pending[position] = b' ';
            }
        }
        out.append(&mut self.pending);
        self.letters.clear();
        self.positions.clear();
    }

    pub(super) fn finish(mut self) -> Vec<u8> {
        // Keep ordinary words like "END" and "ASK" but don't reveal a
        // truncated turn code on disconnect.
        let mask = ["RESULT", "ASK", "END"].iter().any(|label| {
            self.letters.starts_with(label.as_bytes()) && self.letters.len() > label.len()
        });
        let mut out = Vec::new();
        self.flush(&mut out, mask);
        out
    }
}
