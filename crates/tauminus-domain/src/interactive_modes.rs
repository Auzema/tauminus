// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The interactive modes a program turns on and off in its output (ADR
//! 0051, issue #1046): the alternate screen, bracketed paste and an
//! enhanced keyboard protocol. The passive observer counts a mode turned
//! on by the command a shell is running as evidence that an interactive
//! program runs in the pane.
//!
//! An agent CLI need not switch to the alternate screen at once: Claude
//! Code 2.1.355 on Windows turns bracketed paste on as it starts and draws
//! its first screens inline, before the alternate screen
//! (`tauminus-agents/tests/fixtures/claude-code/*-2.1.355-windows.bin`),
//! and other releases push the kitty keyboard protocol. So all three kinds
//! are read. Focus reporting and mouse modes are not: a shell's line
//! editor may turn them on at its own prompt.
//!
//! [`ModeScanner`] reads control sequences as xterm.js does where it
//! matters here: a CSI starts with `ESC [` or the C1 control U+009B (bytes
//! `C2 9B`); its parameters are digits separated by `;`, with `:`
//! sub-parameters that do not change the parameter; a byte from `0x40` to
//! `0x7E` ends it; CAN and SUB abandon it, ESC abandons it and starts the
//! next sequence, and C0 controls inside it are run and skipped. An OSC,
//! DCS or other string needs no reading: an ESC or a C1 control ends it,
//! and the bytes inside one are never a CSI. RIS (`ESC c`) turns every mode
//! off, and DECSTR (`CSI ! p`) turns bracketed paste off.
//!
//! The scanner keeps no text. Its state is one CSI's first
//! [`MAX_PARAMS`] parameters and a few flags, so memory is bounded, and it
//! reads each byte once, skipping text with `memchr`.

use memchr::memchr2;

/// Parameters read in one CSI; later ones are dropped, as xterm.js drops
/// them.
pub const MAX_PARAMS: usize = 32;

const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;
const DEL: u8 = 0x7f;
/// The lead byte of a C1 control in UTF-8.
const C1_LEAD: u8 = 0xc2;
/// The C1 CSI, after [`C1_LEAD`].
const C1_CSI: u8 = 0x9b;

/// A kind of interactive mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mode {
    /// `CSI ? 47`, `1047` or `1049` with `h` or `l`.
    AltScreen,
    /// `CSI ? 2004` with `h` or `l`.
    BracketedPaste,
    /// The kitty keyboard protocol (`CSI > flags u` pushes, `CSI < u`
    /// pops, `CSI = flags u` sets) or xterm's modifyOtherKeys
    /// (`CSI > 4 ; n m`).
    Keyboard,
}

/// A mode turned on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Switch {
    pub mode: Mode,
    pub on: bool,
}

/// Which modes are on, as the output so far set them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Modes {
    pub alt_screen: bool,
    pub bracketed_paste: bool,
    pub keyboard: bool,
}

impl Modes {
    /// Applies `switch`; says whether it turned a mode on that was off.
    pub fn apply(&mut self, switch: Switch) -> bool {
        let slot = match switch.mode {
            Mode::AltScreen => &mut self.alt_screen,
            Mode::BracketedPaste => &mut self.bracketed_paste,
            Mode::Keyboard => &mut self.keyboard,
        };
        let turned_on = switch.on && !*slot;
        *slot = switch.on;
        turned_on
    }

    /// Whether any of them is on.
    pub fn any(self) -> bool {
        self.alt_screen || self.bracketed_paste || self.keyboard
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    /// Reading a CSI: its private prefix (`?`, `>`, `<` or `=`) once read,
    /// and its intermediate bytes.
    Csi {
        prefix: Option<u8>,
        intermediate: Intermediate,
    },
}

/// A CSI's intermediate bytes, as far as they matter here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Intermediate {
    None,
    /// `!` alone: DECSTR when the final byte is `p`.
    Bang,
    /// Any other: a sequence this scanner ignores.
    Other,
}

/// Where a byte's switches go: the scan's output, at the byte's end.
struct Found<'a> {
    out: &'a mut Vec<(usize, Switch)>,
    end: usize,
}

impl Found<'_> {
    fn push(&mut self, switch: Switch) {
        self.out.push((self.end, switch));
    }
}

/// Finds mode switches in terminal output, across chunk boundaries.
#[derive(Debug, Clone)]
pub struct ModeScanner {
    state: State,
    /// The previous chunk ended with [`C1_LEAD`].
    c1_lead: bool,
    params: [u32; MAX_PARAMS],
    /// Parameters started, at most [`MAX_PARAMS`] kept. Each one's slot
    /// is zero when it starts.
    count: usize,
    /// The current parameter is past a `:`: its digits are a
    /// sub-parameter's.
    sub: bool,
    /// A byte other than the prefix, a digit or a separator came: the CSI
    /// is not a mode switch this scanner reads.
    params_ignored: bool,
}

impl Default for ModeScanner {
    fn default() -> Self {
        Self::new()
    }
}

impl ModeScanner {
    pub const fn new() -> Self {
        Self {
            state: State::Ground,
            c1_lead: false,
            params: [0; MAX_PARAMS],
            count: 0,
            sub: false,
            params_ignored: false,
        }
    }

    /// Appends the switches that end in `chunk` to `out`, in output order,
    /// each with the offset of the byte after it.
    pub fn scan(&mut self, chunk: &[u8], out: &mut Vec<(usize, Switch)>) {
        let mut at = 0;
        if self.c1_lead {
            self.c1_lead = false;
            match chunk.first() {
                None => {
                    self.c1_lead = true;
                    return;
                }
                Some(&next) if (0x80..=0x9f).contains(&next) => {
                    self.c1(next);
                    at = 1;
                }
                // The lead of a printable character.
                Some(_) => self.byte(C1_LEAD, 0, out),
            }
        }
        while at < chunk.len() {
            if self.state == State::Ground {
                match memchr2(ESC, C1_LEAD, &chunk[at..]) {
                    None => return,
                    Some(skip) => at += skip,
                }
            }
            let byte = chunk[at];
            at += 1;
            if byte == C1_LEAD {
                match chunk.get(at) {
                    None => {
                        self.c1_lead = true;
                        return;
                    }
                    Some(&next) if (0x80..=0x9f).contains(&next) => {
                        self.c1(next);
                        at += 1;
                        continue;
                    }
                    Some(_) => {}
                }
            }
            self.byte(byte, at, out);
        }
    }

    /// One byte that is not part of a C1 control.
    /// `end` is the offset after the byte.
    fn byte(&mut self, byte: u8, end: usize, out: &mut Vec<(usize, Switch)>) {
        let mut found = Found { out, end };
        match self.state {
            State::Ground => {
                if byte == ESC {
                    self.state = State::Escape;
                }
            }
            State::Escape => self.escape(byte, &mut found),
            State::Csi { .. } => self.csi_byte(byte, &mut found),
        }
    }

    /// A C1 control: a CSI starts; any other ends what was being read.
    fn c1(&mut self, code: u8) {
        if code == C1_CSI {
            self.start_csi();
        } else {
            self.state = State::Ground;
        }
    }

    fn escape(&mut self, byte: u8, out: &mut Found<'_>) {
        self.state = State::Ground;
        match byte {
            b'[' => self.start_csi(),
            ESC => self.state = State::Escape,
            // RIS: a full reset turns every mode off.
            b'c' => {
                for mode in [Mode::AltScreen, Mode::BracketedPaste, Mode::Keyboard] {
                    out.push(Switch { mode, on: false });
                }
            }
            // A C0 control inside an escape is run, and the escape goes on;
            // DEL is ignored.
            _ if (byte < 0x20 && byte != CAN && byte != SUB) || byte == DEL => {
                self.state = State::Escape;
            }
            _ => {}
        }
    }

    fn start_csi(&mut self) {
        self.state = State::Csi {
            prefix: None,
            intermediate: Intermediate::None,
        };
        self.count = 0;
        self.sub = false;
        self.params_ignored = false;
    }

    fn csi_byte(&mut self, byte: u8, out: &mut Found<'_>) {
        let State::Csi {
            prefix,
            intermediate,
        } = self.state
        else {
            return;
        };
        match byte {
            CAN | SUB => self.state = State::Ground,
            ESC => self.state = State::Escape,
            // Other C0 controls are run and skipped; DEL is ignored.
            _ if byte < 0x20 || byte == DEL => {}
            // A parameter byte after an intermediate: xterm.js ignores the
            // sequence.
            0x30..=0x3f if intermediate != Intermediate::None => self.params_ignored = true,
            b'0'..=b'9' => {
                self.start_param();
                if !self.sub && self.count <= MAX_PARAMS {
                    let slot = &mut self.params[self.count - 1];
                    *slot = slot
                        .saturating_mul(10)
                        .saturating_add(u32::from(byte - b'0'));
                }
            }
            b';' => {
                // An empty parameter before it is 0.
                self.start_param();
                self.count = self.count.saturating_add(1);
                if self.count <= MAX_PARAMS {
                    self.params[self.count - 1] = 0;
                }
                self.sub = false;
            }
            b':' => {
                self.start_param();
                self.sub = true;
            }
            b'<'..=b'?' => {
                // A private prefix counts only before any parameter.
                if prefix.is_none() && self.count == 0 {
                    self.state = State::Csi {
                        prefix: Some(byte),
                        intermediate,
                    };
                } else {
                    self.params_ignored = true;
                }
            }
            0x20..=0x2f => {
                let intermediate = match (intermediate, byte) {
                    (Intermediate::None, b'!') => Intermediate::Bang,
                    _ => Intermediate::Other,
                };
                self.state = State::Csi {
                    prefix,
                    intermediate,
                };
            }
            0x40..=0x7e => {
                self.state = State::Ground;
                if self.params_ignored {
                    return;
                }
                match intermediate {
                    Intermediate::None => self.dispatch(prefix, byte, out),
                    // DECSTR: a soft reset turns bracketed paste off, and
                    // leaves the screen and the keyboard as they are.
                    Intermediate::Bang if prefix.is_none() && byte == b'p' => out.push(Switch {
                        mode: Mode::BracketedPaste,
                        on: false,
                    }),
                    Intermediate::Bang | Intermediate::Other => {}
                }
            }
            // Bytes past DEL inside a CSI: xterm.js reads them as text and
            // leaves the CSI; nothing here is a switch.
            _ => self.state = State::Ground,
        }
    }

    /// The first byte of the first parameter starts it.
    fn start_param(&mut self) {
        if self.count == 0 {
            self.count = 1;
            self.params[0] = 0;
        }
    }

    /// The parameters read, the first [`MAX_PARAMS`] of them; an empty
    /// parameter is 0.
    fn read_params(&self) -> &[u32] {
        &self.params[..self.count.min(MAX_PARAMS)]
    }

    fn dispatch(&self, prefix: Option<u8>, last: u8, out: &mut Found<'_>) {
        let params = self.read_params();
        let first = params.first().copied().unwrap_or(0);
        match (prefix, last) {
            (Some(b'?'), b'h' | b'l') => {
                let on = last == b'h';
                for &param in params {
                    let mode = match param {
                        47 | 1047 | 1049 => Mode::AltScreen,
                        2004 => Mode::BracketedPaste,
                        _ => continue,
                    };
                    out.push(Switch { mode, on });
                }
            }
            // kitty: push flags, and pop. A push of 0 or a pop may leave
            // flags pushed before it: the stack is not followed, and the
            // switch says what the latest sequence asked for.
            (Some(b'>'), b'u') => out.push(Switch {
                mode: Mode::Keyboard,
                on: first > 0,
            }),
            // kitty: set flags (mode 1, the default) or add them (2); one
            // that clears some (3) leaves the others unknown.
            (Some(b'='), b'u') => match params.get(1).copied().unwrap_or(1) {
                1 => out.push(Switch {
                    mode: Mode::Keyboard,
                    on: first > 0,
                }),
                2 if first > 0 => out.push(Switch {
                    mode: Mode::Keyboard,
                    on: true,
                }),
                _ => {}
            },
            (Some(b'<'), b'u') => out.push(Switch {
                mode: Mode::Keyboard,
                on: false,
            }),
            // modifyOtherKeys: `CSI > 4 ; n m`, and `CSI > 4 m` resets it.
            (Some(b'>'), b'm') if first == 4 => out.push(Switch {
                mode: Mode::Keyboard,
                on: params.get(1).is_some_and(|&level| level > 0),
            }),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
