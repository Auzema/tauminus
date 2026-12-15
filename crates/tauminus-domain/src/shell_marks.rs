// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A shell's own marks in its output (OSC 133: `A` prompt, `B` input, `C`
//! output, `D;n` done), read from the bytes as the view's terminal reads
//! them, so the backend counts the same commands the view does (ADR 0048).
//!
//! [`MarkScanner`] follows xterm.js 6.0.0's parser where it decides what an
//! OSC is: an OSC starts with `ESC ]` or the C1 control U+009D (bytes `C2
//! 9D`), and ends with BEL, any ESC, or U+009C (`C2 9C`); CAN and SUB
//! abandon it, and so does any other C1 control. C0 controls inside it are
//! dropped, as xterm.js drops them. DCS, SOS, PM and APC strings are
//! skipped as xterm.js skips them, so a mark inside one is not a mark. It
//! also finds where the alternate screen is switched on and off (`CSI ? 47`,
//! `1047` or `1049` with `h` or `l`, and RIS), which a command's kept output
//! leaves out.
//!
//! An OSC 133 payload longer than [`MAX_MARK_PAYLOAD`] is not buffered; the
//! scanner reports it as [`Mark::Unreadable`], since the view may still read
//! it, and the counts can no longer be trusted to agree. Other OSCs are not
//! buffered at all. The carried state is one mode and at most
//! [`MAX_MARK_PAYLOAD`] bytes.
//!
//! [`CommandCounter`] turns marks into numbered commands by the rules the
//! view's blocks follow (`command-blocks.ts`), and `shell-marks.ts` has the
//! same counter in TypeScript. Both are tested against
//! `tests/shell_marks/vectors.json`, which the TypeScript test also plays
//! into xterm.js itself.

use memchr::memchr2;

/// Longest OSC 133 payload read, after `133;`, in bytes. Real marks are a
/// few bytes; the bound matches [`crate::osc_status::MAX_OSC_PAYLOAD`].
pub const MAX_MARK_PAYLOAD: usize = 4096 - 4;

const BEL: u8 = 0x07;
const CAN: u8 = 0x18;
const SUB: u8 = 0x1a;
const ESC: u8 = 0x1b;
const DEL: u8 = 0x7f;
/// The first byte of U+0080 to U+00BF in UTF-8: with a second byte from
/// 0x80 to 0x9F, a C1 control.
const C1_LEAD: u8 = 0xc2;
/// xterm.js keeps at most this many parameters of a CSI sequence.
const MAX_PARAMS: u8 = 32;
/// The OSC number of shell integration marks.
const MARK_OSC: u32 = 133;

/// One OSC 133 mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// `A`. A secondary prompt (`k=s`, a continuation line) goes on with
    /// the same command.
    Prompt { secondary: bool },
    /// `B`: the command is typed from here.
    Input,
    /// `C`: the command's output starts.
    Output,
    /// `D`, with the exit status when it carries one.
    Done { exit: Option<i32> },
    /// An OSC 133 too long to read: what the view made of it is unknown.
    Unreadable,
}

/// What the scanner found, with where it is in the chunk: `start` is the
/// first byte of the sequence, or 0 when it began in an earlier chunk;
/// `end` is the byte after it. An OSC ended by ESC ends before the ESC,
/// which starts the next sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanEvent {
    Mark {
        mark: Mark,
        start: usize,
        end: usize,
    },
    /// The alternate screen was switched on or off.
    AltScreen { on: bool, start: usize, end: usize },
}

/// What became of the bytes the chunk before left undecided (see
/// [`MarkScanner::undecided`]), as [`MarkScanner::scan`] tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carry {
    /// The chunk before left nothing undecided.
    Nothing,
    /// They begin this chunk's first event, whose `start` is 0.
    Event,
    /// With this chunk's bytes before `end`, they are the ST of the mark
    /// the chunk before ended with an ESC: neither output nor a mark.
    St { end: usize },
    /// They are no mark or switch: output, before this chunk's first byte.
    Output,
    /// This chunk did not decide them either: it is undecided as a whole.
    Pending,
}

/// Where the scanner stands between bytes; the states of xterm.js's parser
/// that matter here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Ground,
    Escape,
    EscIntermediate,
    CsiEntry,
    /// After `CSI ?`.
    CsiPrivate(Private),
    /// Any other CSI, read to its final byte.
    CsiOther,
    /// The OSC number; `None` before its first digit.
    OscId(Option<u32>),
    /// The payload; `mark` when it is OSC 133's.
    OscPayload {
        mark: bool,
    },
    /// An OSC xterm.js aborted: read to its end, never dispatched.
    OscAborted,
    DcsEntry,
    DcsParam,
    DcsIntermediate,
    /// A DCS string's body, or one xterm.js ignores: only ESC, CAN, SUB or a
    /// C1 control ends it.
    DcsBody,
    /// SOS, PM or APC.
    Sos,
}

impl Mode {
    /// Whether the sequence being read may still turn out a mark or a
    /// switch of the alternate screen.
    fn open(self) -> bool {
        matches!(
            self,
            Self::Escape
                | Self::CsiEntry
                | Self::CsiPrivate(_)
                | Self::OscId(_)
                | Self::OscPayload { mark: true }
        )
    }
}

/// The parameters of a `CSI ?` sequence, as far as they are read: the
/// parameter being read, its index, whether a sub-parameter is being read,
/// and whether an alternate screen mode was among those before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Private {
    value: u32,
    index: u8,
    sub: bool,
    alt: bool,
}

impl Private {
    /// Whether the parameter read so far sets the alternate screen. One
    /// past the 32nd is dropped, as xterm.js drops it; a sub-parameter
    /// leaves its parameter's value as it was.
    fn alt(self) -> bool {
        self.alt || (self.index < MAX_PARAMS && matches!(self.value, 47 | 1047 | 1049))
    }
}

/// Finds OSC 133 marks and alternate screen switches in terminal output,
/// across chunk boundaries.
///
/// [`MarkScanner::scan`] reads each byte once: text runs are skipped with
/// `memchr` for ESC and the C1 lead byte, so a chunk of plain text costs one
/// pass. O(n) in the chunk; memory is bounded by [`MAX_MARK_PAYLOAD`].
#[derive(Debug, Clone)]
pub struct MarkScanner {
    mode: Mode,
    /// The last byte of the previous chunk was `C2`, which with the next
    /// byte may be a C1 control.
    c1_lead: bool,
    payload: Vec<u8>,
    /// The OSC 133 payload went past [`MAX_MARK_PAYLOAD`].
    overflow: bool,
    /// Where the last chunk's undecided bytes start: see
    /// [`MarkScanner::undecided`].
    undecided: Option<usize>,
    /// The last code read was an ESC that ended a mark: its ST may follow.
    mark_esc: bool,
}

impl Default for MarkScanner {
    fn default() -> Self {
        Self::new()
    }
}

/// One byte, or one C1 control read from two.
#[derive(Debug, Clone, Copy)]
enum Code {
    Byte(u8),
    C1(u8),
}

impl MarkScanner {
    pub const fn new() -> Self {
        Self {
            mode: Mode::Ground,
            c1_lead: false,
            payload: Vec::new(),
            overflow: false,
            undecided: None,
            mark_esc: false,
        }
    }

    /// Whether the scanner is between sequences, as at the start.
    pub fn idle(&self) -> bool {
        self.mode == Mode::Ground && !self.c1_lead
    }

    /// Where, in the chunk last scanned, the bytes start that only what
    /// follows decides: a sequence still being read that may yet be a mark
    /// or a switch of the alternate screen, or the ESC that ended a mark,
    /// which may start the mark's ST. 0 when they began in an earlier
    /// chunk; `None` when every byte is decided. The next
    /// [`Self::scan`] says what they were.
    pub fn undecided(&self) -> Option<usize> {
        self.undecided
    }

    /// Appends the marks and switches that end in `chunk` to `out`, in
    /// output order, and says what became of the bytes the chunk before
    /// left undecided.
    pub fn scan(&mut self, chunk: &[u8], out: &mut Vec<ScanEvent>) -> Carry {
        let mut carry = if self.undecided.take().is_some() {
            Carry::Pending
        } else {
            Carry::Nothing
        };
        let mut at = 0;
        // Where the sequence being read started in this chunk; `None` when
        // it started before it.
        let mut start = None;
        if self.c1_lead {
            self.c1_lead = false;
            match chunk.first() {
                None => {
                    self.c1_lead = true;
                    self.undecided = Some(0);
                    return carry;
                }
                Some(&next @ 0x80..=0x9f) => {
                    let events = out.len();
                    self.step(Code::C1(next), 0, 1, &mut start, out, &mut carry);
                    // The C1 began with the last byte of the chunk before.
                    start = None;
                    if carry == Carry::Pending {
                        if out.len() > events {
                            carry = Carry::Event;
                        } else if !self.mode.open() {
                            carry = Carry::Output;
                        }
                    }
                    at = 1;
                }
                Some(_) => self.advance(Code::Byte(C1_LEAD), 0, 0, &mut start, out, &mut carry),
            }
        }
        while at < chunk.len() {
            if self.mode == Mode::Ground {
                let Some(found) = memchr2(ESC, C1_LEAD, &chunk[at..]) else {
                    break;
                };
                at += found;
            }
            let byte = chunk[at];
            if byte == C1_LEAD {
                match chunk.get(at + 1) {
                    None => {
                        self.c1_lead = true;
                        break;
                    }
                    Some(&next @ 0x80..=0x9f) => {
                        self.advance(Code::C1(next), at, at + 2, &mut start, out, &mut carry);
                        at += 2;
                        continue;
                    }
                    Some(_) => {}
                }
            }
            self.advance(Code::Byte(byte), at, at + 1, &mut start, out, &mut carry);
            at += 1;
        }
        self.undecided = if self.mode.open() {
            Some(start.unwrap_or(0))
        } else if self.c1_lead {
            Some(chunk.len() - 1)
        } else {
            None
        };
        carry
    }

    /// Reads one code, and decides what the chunk before left undecided
    /// once this code does: it ends in an event, or as no mark or switch.
    fn advance(
        &mut self,
        code: Code,
        at: usize,
        next: usize,
        start: &mut Option<usize>,
        out: &mut Vec<ScanEvent>,
        carry: &mut Carry,
    ) {
        let events = out.len();
        self.step(code, at, next, start, out, carry);
        if *carry == Carry::Pending {
            if out.len() > events {
                *carry = Carry::Event;
            } else if start.is_some() || !self.mode.open() {
                *carry = Carry::Output;
            }
        }
    }

    /// Reads one code at `at..next` of the chunk.
    fn step(
        &mut self,
        code: Code,
        at: usize,
        next: usize,
        start: &mut Option<usize>,
        out: &mut Vec<ScanEvent>,
        carry: &mut Carry,
    ) {
        // Whether this code comes right after an ESC that ended a mark.
        let after_mark = std::mem::take(&mut self.mark_esc);
        let byte = match code {
            Code::C1(c1) => {
                self.c1(c1, at, next, start, out);
                return;
            }
            Code::Byte(byte) => byte,
        };
        // Rules for every state, as xterm.js's "anywhere" transitions.
        match byte {
            CAN | SUB => {
                self.mode = Mode::Ground;
                return;
            }
            ESC => {
                if let Mode::OscPayload { mark: true } = self.mode {
                    // An ESC ends an OSC as ST does, then starts what
                    // follows it.
                    let events = out.len();
                    self.dispatch(start.unwrap_or(0), at, out);
                    self.mark_esc = out.len() > events;
                }
                self.mode = Mode::Escape;
                *start = Some(at);
                return;
            }
            _ => {}
        }
        // The ST right after the ESC that ended a mark is the mark's: it
        // does nothing, and is not output. When that ESC ended the chunk
        // before, the carry says so.
        if after_mark && self.mode == Mode::Escape && byte == b'\\' {
            match out.last_mut() {
                Some(ScanEvent::Mark { end, .. }) if at > 0 => *end = next,
                _ => *carry = Carry::St { end: next },
            }
        }
        // C0 controls other than BEL run or are dropped and leave the state
        // as it is.
        let control = byte < 0x20 && byte != BEL;
        self.mode = match self.mode {
            Mode::OscId(id) => match byte {
                _ if control => Mode::OscId(id),
                b'0'..=b'9' => Mode::OscId(Some(
                    id.unwrap_or(0)
                        .saturating_mul(10)
                        .saturating_add(u32::from(byte - b'0')),
                )),
                b';' => {
                    let mark = id == Some(MARK_OSC);
                    if mark {
                        self.payload.clear();
                        self.overflow = false;
                    }
                    Mode::OscPayload { mark }
                }
                // An OSC with no payload: xterm.js hands its handler
                // nothing, which is no mark.
                BEL => Mode::Ground,
                _ => Mode::OscAborted,
            },
            Mode::OscPayload { mark } => match byte {
                BEL => {
                    if mark {
                        self.dispatch(start.unwrap_or(0), next, out);
                    }
                    Mode::Ground
                }
                _ if control => self.mode,
                _ => {
                    if mark {
                        self.put(byte);
                    }
                    self.mode
                }
            },
            Mode::OscAborted => match byte {
                BEL => Mode::Ground,
                _ => Mode::OscAborted,
            },
            mode => next_mode(mode, byte, start.unwrap_or(0), next, out),
        };
    }

    /// A C1 control, read from `C2 xx`.
    fn c1(
        &mut self,
        code: u8,
        at: usize,
        next: usize,
        start: &mut Option<usize>,
        out: &mut Vec<ScanEvent>,
    ) {
        if code == 0x9c
            && let Mode::OscPayload { mark: true } = self.mode
        {
            self.dispatch(start.unwrap_or(0), next, out);
        }
        *start = Some(at);
        self.mode = match code {
            0x9d => Mode::OscId(None),
            0x9b => Mode::CsiEntry,
            0x90 => Mode::DcsEntry,
            0x98 | 0x9e | 0x9f => Mode::Sos,
            _ => Mode::Ground,
        };
    }

    fn put(&mut self, byte: u8) {
        if self.payload.len() < MAX_MARK_PAYLOAD {
            if self.payload.capacity() == 0 {
                // A mark is a few bytes; the cap is reached only by one
                // that is not.
                self.payload.reserve(64);
            }
            self.payload.push(byte);
        } else {
            self.overflow = true;
        }
    }

    fn dispatch(&mut self, start: usize, end: usize, out: &mut Vec<ScanEvent>) {
        let mark = if self.overflow {
            Some(Mark::Unreadable)
        } else {
            parse_mark(&self.payload)
        };
        self.payload.clear();
        if self.payload.capacity() > 256 {
            self.payload.shrink_to(64);
        }
        self.overflow = false;
        if let Some(mark) = mark {
            out.push(ScanEvent::Mark { mark, start, end });
        }
    }
}

/// The state after `byte` in any state but an OSC's, which
/// [`MarkScanner::step`] reads: escape, CSI, DCS, SOS, PM and APC
/// sequences, as xterm.js reads them. In ground, everything but ESC and C1
/// controls is text. C0 controls and DEL run or are dropped and leave the
/// state as it is; a non-ASCII character ends a sequence still being
/// introduced.
fn next_mode(mode: Mode, byte: u8, start: usize, next: usize, out: &mut Vec<ScanEvent>) -> Mode {
    let high = byte >= 0x80;
    let control = byte < 0x20 || byte == DEL;
    match mode {
        Mode::Ground => Mode::Ground,
        Mode::Escape => match byte {
            _ if control => Mode::Escape,
            0x20..=0x2f => Mode::EscIntermediate,
            b'[' => Mode::CsiEntry,
            b']' => Mode::OscId(None),
            b'P' => Mode::DcsEntry,
            b'X' | b'^' | b'_' => Mode::Sos,
            b'c' => {
                // RIS: a full reset shows the normal screen.
                out.push(ScanEvent::AltScreen {
                    on: false,
                    start,
                    end: next,
                });
                Mode::Ground
            }
            _ => Mode::Ground,
        },
        Mode::EscIntermediate => match byte {
            _ if control => Mode::EscIntermediate,
            0x20..=0x2f => Mode::EscIntermediate,
            _ => Mode::Ground,
        },
        Mode::CsiEntry => match byte {
            _ if control => Mode::CsiEntry,
            b'?' => Mode::CsiPrivate(Private::default()),
            0x40..=0x7e => Mode::Ground,
            _ if high => Mode::Ground,
            _ => Mode::CsiOther,
        },
        Mode::CsiPrivate(private) => csi_private(private, byte, start, next, out),
        Mode::CsiOther => match byte {
            0x40..=0x7e => Mode::Ground,
            _ if high => Mode::Ground,
            _ => Mode::CsiOther,
        },
        Mode::DcsEntry => match byte {
            _ if high => Mode::Ground,
            0x20..=0x2f => Mode::DcsIntermediate,
            0x30..=0x3f => Mode::DcsParam,
            0x40..=0x7e => Mode::DcsBody,
            _ => Mode::DcsEntry,
        },
        Mode::DcsParam => match byte {
            _ if high => Mode::Ground,
            0x20..=0x2f => Mode::DcsIntermediate,
            0x3c..=0x7e => Mode::DcsBody,
            _ => Mode::DcsParam,
        },
        Mode::DcsIntermediate => match byte {
            _ if high => Mode::Ground,
            0x30..=0x7e => Mode::DcsBody,
            _ => Mode::DcsIntermediate,
        },
        Mode::DcsBody => Mode::DcsBody,
        Mode::Sos => {
            if high {
                Mode::Ground
            } else {
                Mode::Sos
            }
        }
        // Read in `MarkScanner::step`.
        Mode::OscId(_) | Mode::OscPayload { .. } | Mode::OscAborted => mode,
    }
}

/// A byte after `CSI ?`. Only `h` and `l` with no intermediate byte set or
/// reset modes.
fn csi_private(
    mut private: Private,
    byte: u8,
    start: usize,
    next: usize,
    out: &mut Vec<ScanEvent>,
) -> Mode {
    match byte {
        b'0'..=b'9' => {
            if !private.sub {
                private.value = private
                    .value
                    .saturating_mul(10)
                    .saturating_add(u32::from(byte - b'0'));
            }
            Mode::CsiPrivate(private)
        }
        b';' => Mode::CsiPrivate(Private {
            value: 0,
            index: private.index.saturating_add(1),
            sub: false,
            alt: private.alt(),
        }),
        b':' => Mode::CsiPrivate(Private {
            sub: true,
            ..private
        }),
        b'h' | b'l' => {
            if private.alt() {
                out.push(ScanEvent::AltScreen {
                    on: byte == b'h',
                    start,
                    end: next,
                });
            }
            Mode::Ground
        }
        0x40..=0x7e => Mode::Ground,
        _ if byte < 0x20 || byte == DEL => Mode::CsiPrivate(private),
        _ if byte >= 0x80 => Mode::Ground,
        // Another prefix, or an intermediate byte: not a mode change.
        _ => Mode::CsiOther,
    }
}

/// Reads one OSC 133 payload (after `133;`), as the view's handlers read
/// the text xterm.js decodes: the first character says the mark, `;k=s`
/// ending a field makes a prompt secondary, and `D;` then up to nine
/// digits, with an optional `-`, is the exit status. `None` for anything
/// else. Bytes xterm.js's UTF-8 decoder drops are dropped first. O(n).
pub fn parse_mark(payload: &[u8]) -> Option<Mark> {
    let text = decoded(payload);
    match text.first()? {
        b'A' => Some(Mark::Prompt {
            secondary: secondary(&text),
        }),
        b'B' => Some(Mark::Input),
        b'C' => Some(Mark::Output),
        b'D' => Some(Mark::Done {
            exit: exit_status(&text),
        }),
        _ => None,
    }
}

/// `;k=s` followed by `;` or the end, anywhere.
fn secondary(text: &[u8]) -> bool {
    text.windows(4)
        .enumerate()
        .any(|(i, w)| w == b";k=s" && matches!(text.get(i + 4), None | Some(b';')))
}

/// `D;` then an optional `-` and the first one to nine digits.
fn exit_status(text: &[u8]) -> Option<i32> {
    let rest = text.strip_prefix(b"D;")?;
    let (negative, rest) = match rest.strip_prefix(b"-") {
        Some(rest) => (true, rest),
        None => (false, rest),
    };
    let digits = rest.iter().take(9).take_while(|b| b.is_ascii_digit());
    let mut value: i32 = 0;
    let mut any = false;
    for &digit in digits {
        any = true;
        value = value * 10 + i32::from(digit - b'0');
    }
    any.then_some(if negative { -value } else { value })
}

/// The bytes of `payload` that xterm.js's UTF-8 decoder keeps: whole,
/// valid sequences. A lead byte without its continuation bytes is dropped
/// and the next byte read again; an overlong form, a surrogate, a BOM, or
/// a code point past U+10FFFF is dropped whole. O(n).
fn decoded(payload: &[u8]) -> Vec<u8> {
    if payload.is_ascii() {
        return payload.to_vec();
    }
    let continuation = |at: usize| payload.get(at).is_some_and(|b| b & 0xc0 == 0x80);
    let mut out = Vec::with_capacity(payload.len());
    let mut at = 0;
    while at < payload.len() {
        let lead = payload[at];
        let len = match lead {
            0x00..=0x7f => 1,
            _ if lead & 0xe0 == 0xc0 => 2,
            _ if lead & 0xf0 == 0xe0 => 3,
            _ if lead & 0xf8 == 0xf0 => 4,
            // A lone continuation byte, or one that never starts a sequence.
            _ => {
                at += 1;
                continue;
            }
        };
        if len == 1 {
            out.push(lead);
            at += 1;
            continue;
        }
        // The first byte that is not a continuation is read again.
        let mut whole = 1;
        while whole < len && continuation(at + whole) {
            whole += 1;
        }
        if whole < len {
            at += whole;
            continue;
        }
        let bytes = &payload[at..at + len];
        let code = bytes[1..]
            .iter()
            .fold(u32::from(lead & (0x7f >> len)), |cp, b| {
                (cp << 6) | u32::from(b & 0x3f)
            });
        let legal = match len {
            2 => code >= 0x80,
            3 => code >= 0x800 && !(0xd800..=0xdfff).contains(&code) && code != 0xfeff,
            _ => (0x1_0000..=0x10_ffff).contains(&code),
        };
        if legal {
            out.extend_from_slice(bytes);
            at += len;
        } else if len == 2 {
            // An overlong two-byte form: its second byte is read again.
            at += 1;
        } else {
            at += len;
        }
    }
    out
}

/// A numbered command: its output starts, or it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Segment {
    /// Output of command `ordinal` starts after this mark.
    Begin { ordinal: u32 },
    /// Command `ordinal` ended before this mark, with the status its `D`
    /// carried; a prompt that ends it carries none.
    End { ordinal: u32, exit: Option<i32> },
    /// A mark was unreadable: from here the count may differ from the
    /// view's, and no command is numbered again.
    Lost,
}

/// Numbers commands from their marks. A prompt (`A`, not secondary) lets a
/// `B` follow; a `B` lets one `C` follow; each `C` so allowed starts the
/// next command, and its `D`, or the next prompt, ends it. A `B` or `C`
/// with no prompt before it is a program's output, not the shell's, and
/// counts for nothing. O(1) per mark.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CommandCounter {
    phase: Phase,
    ordinal: u32,
}

/// Where the counter is between marks.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    /// A prompt came: a `B` may follow.
    Prompted,
    /// A `B` came after a prompt: a `C` may follow.
    Input,
    /// A numbered command's output runs.
    Capturing,
    /// A mark was unreadable: nothing is numbered again.
    Lost,
}

impl CommandCounter {
    pub const fn new() -> Self {
        Self {
            phase: Phase::Idle,
            ordinal: 0,
        }
    }

    /// The last command numbered; 0 before the first.
    pub const fn ordinal(&self) -> u32 {
        self.ordinal
    }

    /// Whether a numbered command's output runs.
    pub fn capturing(&self) -> bool {
        self.phase == Phase::Capturing
    }

    pub fn on_mark(&mut self, mark: Mark) -> Option<Segment> {
        let (phase, segment) = match (self.phase, mark) {
            (Phase::Lost, _) | (_, Mark::Prompt { secondary: true }) => return None,
            (_, Mark::Unreadable) => (Phase::Lost, Some(Segment::Lost)),
            (Phase::Capturing, Mark::Prompt { secondary: false }) => {
                (Phase::Prompted, Some(self.end(None)))
            }
            (_, Mark::Prompt { secondary: false }) => (Phase::Prompted, None),
            (Phase::Prompted, Mark::Input) => (Phase::Input, None),
            (Phase::Input, Mark::Output) => {
                self.ordinal = self.ordinal.saturating_add(1);
                (
                    Phase::Capturing,
                    Some(Segment::Begin {
                        ordinal: self.ordinal,
                    }),
                )
            }
            (Phase::Capturing, Mark::Done { exit }) => (Phase::Idle, Some(self.end(exit))),
            // A done mark closes the input; a prompt still lets one follow.
            (Phase::Input, Mark::Done { .. }) => (Phase::Idle, None),
            (phase, _) => (phase, None),
        };
        self.phase = phase;
        segment
    }

    const fn end(self, exit: Option<i32>) -> Segment {
        Segment::End {
            ordinal: self.ordinal,
            exit,
        }
    }
}

#[cfg(test)]
mod tests;
