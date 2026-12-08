// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Bracketed-paste evidence from one pane during a tmux screen capture.

#[derive(Debug, Default)]
enum State {
    #[default]
    Text,
    Escape,
    EscapeIntermediate,
    Csi,
    String {
        bell_ends: bool,
    },
    StringEscape {
        bell_ends: bool,
    },
}

/// Reads the pane's seven-bit terminal controls, including sequences split across output events.
/// A partial control or an ambiguous reset cannot establish the current mode.
#[derive(Debug, Default)]
pub struct CapturePaste {
    state: State,
    mode: Option<bool>,
    parameters: Vec<u8>,
    overflow: bool,
}

impl CapturePaste {
    /// A pane-specific value returned by tmux, before later output is applied.
    pub fn native_mode(&mut self, on: bool) {
        self.mode = Some(on);
    }

    pub fn observed(&self) -> Option<bool> {
        matches!(self.state, State::Text)
            .then_some(self.mode)
            .flatten()
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.advance(byte);
        }
    }

    fn advance(&mut self, byte: u8) {
        use State::{Csi, Escape, EscapeIntermediate, String, StringEscape, Text};

        // CAN and SUB end a pending control. A control string's payload is opaque.
        if matches!(byte, 0x18 | 0x1a) {
            self.state = Text;
            return;
        }
        match self.state {
            String { bell_ends } | StringEscape { bell_ends } => {
                self.state = if (bell_ends && byte == 7)
                    || (matches!(self.state, StringEscape { .. }) && byte == b'\\')
                {
                    Text
                } else if byte == 0x1b {
                    StringEscape { bell_ends }
                } else {
                    String { bell_ends }
                };
                return;
            }
            _ => {}
        }
        if byte == 0x1b {
            self.state = Escape;
            return;
        }
        if byte < 0x20 || byte == 0x7f {
            return;
        }
        match self.state {
            Text => {}
            Escape => {
                self.state = match byte {
                    b'[' => {
                        self.parameters.clear();
                        self.overflow = false;
                        Csi
                    }
                    b']' => String { bell_ends: true },
                    b'P' | b'X' | b'^' | b'_' => String { bell_ends: false },
                    0x20..=0x2f => EscapeIntermediate,
                    b'c' | b'8' => {
                        self.mode = None;
                        Text
                    }
                    _ => Text,
                };
            }
            EscapeIntermediate => {
                if !(0x20..=0x2f).contains(&byte) {
                    self.state = Text;
                }
            }
            Csi => match byte {
                0x20..=0x3f if self.parameters.len() < 128 => self.parameters.push(byte),
                0x20..=0x3f => self.overflow = true,
                0x40..=0x7e => {
                    self.finish_csi(byte);
                    self.state = Text;
                }
                _ => {
                    self.mode = None;
                    self.state = Text;
                }
            },
            String { .. } | StringEscape { .. } => unreachable!(),
        }
    }

    fn finish_csi(&mut self, final_byte: u8) {
        if self.overflow || (self.parameters == b"!" && final_byte == b'p') {
            self.mode = None;
            return;
        }
        let Some(private) = self.parameters.strip_prefix(b"?") else {
            return;
        };
        if !matches!(final_byte, b'h' | b'l' | b'r') {
            return;
        }
        // An intermediate or another private marker gives the entire CSI a different meaning.
        if !private
            .iter()
            .all(|b| b.is_ascii_digit() || matches!(b, b';' | b':'))
        {
            return;
        }
        for field in private.split(|&byte| byte == b';') {
            // Subparameters and intermediates are not DEC mode numbers.
            if field.is_empty() || !field.iter().all(u8::is_ascii_digit) {
                continue;
            }
            let code = field.iter().fold(0_u32, |n, b| {
                n.saturating_mul(10).saturating_add(u32::from(b - b'0'))
            });
            match (code, final_byte) {
                (2004, b'h') => self.mode = Some(true),
                (2004, b'l') => self.mode = Some(false),
                (2004, b'r') | (47 | 1047 | 1048 | 1049, _) => self.mode = None,
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::CapturePaste;

    #[test]
    fn observes_mode_changes_across_every_capture_boundary() {
        let control = b"\x1b[?25;2004h";
        for split in 1..control.len() {
            let mut pane = CapturePaste::default();
            pane.native_mode(false);
            pane.feed(&control[..split]);
            assert_eq!(pane.observed(), None);
            pane.feed(&control[split..]);
            assert_eq!(pane.observed(), Some(true));
            pane.feed(b"ready\r\n\x1b[?2004l");
            assert_eq!(pane.observed(), Some(false));
        }
    }

    #[test]
    fn terminal_titles_and_captured_text_are_not_mode_evidence() {
        let mut pane = CapturePaste::default();
        pane.feed(b"status ?2004h\r\n\x1b]0;review\x07\x1b[?2004;1$h");
        assert_eq!(pane.observed(), None);
        pane.native_mode(true);
        pane.feed(b"\x1b[32mready\x1b[0m");
        assert_eq!(pane.observed(), Some(true));
        pane.feed(b"\x1b[?1049h");
        assert_eq!(pane.observed(), None);
    }

    #[test]
    fn reset_and_partial_controls_invalidate_evidence() {
        for reset in [b"\x1bc".as_slice(), b"\x1b8", b"\x1b[!p", b"\x1b[?2004r"] {
            let mut pane = CapturePaste::default();
            pane.native_mode(true);
            pane.feed(reset);
            assert_eq!(pane.observed(), None);
        }
        let mut pane = CapturePaste::default();
        pane.feed(b"\x1b[?2004h\x1b[?20\r\n");
        assert_eq!(pane.observed(), None);
        pane.feed(b"04l");
        assert_eq!(pane.observed(), Some(false));
    }
}
