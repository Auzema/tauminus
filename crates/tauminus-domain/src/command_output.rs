// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The full output of one command, kept with its history entry (ADR 0048):
//! the bytes the shell printed between its `C` and `D` marks, as the view
//! drew them, escapes and all, with the terminal's size and anything left
//! out said where it was left out.
//!
//! A kept output is a run of records, each `tag (1) | length (u32 LE) |
//! payload`: a [`OutputRecord::Begin`] first, an [`OutputRecord::End`]
//! last, and output, resizes and omissions between. [`RecordDecoder`] reads
//! them as untrusted input: every length is bounded, and so is the whole.
//! [`plain_text`] turns output into text without its escapes, for saving
//! as text. [`keeps_full_output`] says which panes keep their output.

use std::fmt;

use thiserror::Error;

use crate::recording::Utf8Carry;
use crate::session::{SessionKind, SessionMeta};
use crate::terminal::TerminalSize;

/// Most output kept per command, in bytes as the shell printed them. Past
/// it the first [`OUTPUT_HEAD`] and the last [`OUTPUT_TAIL`] are kept.
pub const MAX_COMMAND_OUTPUT: u64 = 64 << 20;
/// The end of a command's output kept past the cap.
pub const OUTPUT_TAIL: u64 = 1 << 20;
/// The start of a command's output kept past the cap.
pub const OUTPUT_HEAD: u64 = MAX_COMMAND_OUTPUT - OUTPUT_TAIL;
/// Most output in one record; more is split.
pub const MAX_RECORD: usize = 64 * 1024;
/// Most bytes a kept output's records take, headers included: the output
/// cap and room for the records around it.
pub const MAX_OUTPUT_FILE: u64 = MAX_COMMAND_OUTPUT + 64 * 1024;

/// The record format's version, in [`OutputRecord::Begin`].
const FORMAT: u8 = 1;
const HEADER: usize = 5;
const TAG_BEGIN: u8 = 1;
const TAG_BYTES: u8 = 2;
const TAG_RESIZE: u8 = 3;
const TAG_OMITTED: u8 = 4;
const TAG_END: u8 = 5;

/// Names one kept output: 32 lower-case hex digits, from 16 random bytes,
/// so an id from the view can name a file and nothing else.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct OutputId(String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("not an output id")]
pub struct OutputIdError;

impl OutputId {
    pub fn parse(text: &str) -> Result<Self, OutputIdError> {
        let valid = text.len() == 32
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(OutputIdError)
        }
    }

    /// The id of 16 random bytes.
    pub fn from_random(random: [u8; 16]) -> Self {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(32);
        for byte in random {
            text.push(char::from(HEX[usize::from(byte >> 4)]));
            text.push(char::from(HEX[usize::from(byte & 0xf)]));
        }
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for OutputId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for OutputId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "OutputId({})", self.0)
    }
}

/// A history entry's kept output: which, how many bytes of output it
/// holds, and whether some were left out for size or because the disk
/// fell behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FullOutput {
    pub id: OutputId,
    pub bytes: u64,
    pub cut: bool,
}

/// Why output was left out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Omitted {
    /// It was on the alternate screen: a full-screen program's.
    AltScreen,
    /// It was past [`OUTPUT_HEAD`] and before the last [`OUTPUT_TAIL`].
    Cap,
    /// The disk could not keep up; nothing after it was kept.
    Behind,
}

impl Omitted {
    const fn code(self) -> u8 {
        match self {
            Self::AltScreen => 1,
            Self::Cap => 2,
            Self::Behind => 3,
        }
    }

    const fn of(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::AltScreen),
            2 => Some(Self::Cap),
            3 => Some(Self::Behind),
            _ => None,
        }
    }
}

/// One record of a kept output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputRecord {
    /// The command's output started, with the terminal this size.
    Begin {
        at_ms: i64,
        size: TerminalSize,
    },
    /// Output, as the view got it.
    Bytes(Vec<u8>),
    Resize(TerminalSize),
    /// `bytes` of output left out here.
    Omitted {
        why: Omitted,
        bytes: u64,
    },
    /// The command ended, with the status its `D` carried; `cut` when
    /// output was left out for size or because the disk fell behind.
    End {
        at_ms: i64,
        exit: Option<i32>,
        cut: bool,
    },
}

/// Appends `record` to `out`. Output longer than [`MAX_RECORD`] becomes
/// several records. O(n).
pub fn encode_record(record: &OutputRecord, out: &mut Vec<u8>) {
    match record {
        OutputRecord::Begin { at_ms, size } => {
            header(out, TAG_BEGIN, 13);
            out.push(FORMAT);
            out.extend_from_slice(&at_ms.to_le_bytes());
            push_size(out, *size);
        }
        OutputRecord::Bytes(bytes) => encode_output(bytes, out),
        OutputRecord::Resize(size) => {
            header(out, TAG_RESIZE, 4);
            push_size(out, *size);
        }
        OutputRecord::Omitted { why, bytes } => {
            header(out, TAG_OMITTED, 9);
            out.push(why.code());
            out.extend_from_slice(&bytes.to_le_bytes());
        }
        OutputRecord::End { at_ms, exit, cut } => {
            header(out, TAG_END, 14);
            out.extend_from_slice(&at_ms.to_le_bytes());
            out.push(u8::from(exit.is_some()));
            out.extend_from_slice(&exit.unwrap_or(0).to_le_bytes());
            out.push(u8::from(*cut));
        }
    }
}

/// Appends `bytes` of output as records of at most [`MAX_RECORD`]. O(n).
pub fn encode_output(bytes: &[u8], out: &mut Vec<u8>) {
    for piece in bytes.chunks(MAX_RECORD) {
        header(out, TAG_BYTES, piece.len());
        out.extend_from_slice(piece);
    }
}

/// The encoded length of `bytes` of output. O(1).
pub const fn encoded_output_len(bytes: usize) -> usize {
    bytes + bytes.div_ceil(MAX_RECORD) * HEADER
}

fn header(out: &mut Vec<u8>, tag: u8, len: usize) {
    out.push(tag);
    // Every record is at most MAX_RECORD long.
    out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_le_bytes());
}

fn push_size(out: &mut Vec<u8>, size: TerminalSize) {
    out.extend_from_slice(&size.cols().to_le_bytes());
    out.extend_from_slice(&size.rows().to_le_bytes());
}

/// Why a kept output would not read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum DecodeError {
    #[error("the kept output does not start as one")]
    NotOutput,
    #[error("the kept output has a record it cannot read")]
    Malformed,
    #[error("the kept output is larger than any the app keeps")]
    TooLarge,
    #[error("the kept output goes on after its end")]
    AfterEnd,
}

/// Reads records from a kept output as it arrives in pieces. Holds at most
/// one record; the whole may be at most [`MAX_OUTPUT_FILE`] bytes.
#[derive(Debug, Default)]
pub struct RecordDecoder {
    held: Vec<u8>,
    read: u64,
    begun: bool,
    ended: bool,
}

impl RecordDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends the records `data` completes to `out`. O(n).
    pub fn push(&mut self, data: &[u8], out: &mut Vec<OutputRecord>) -> Result<(), DecodeError> {
        self.read = self.read.saturating_add(data.len() as u64);
        if self.read > MAX_OUTPUT_FILE {
            return Err(DecodeError::TooLarge);
        }
        let mut rest = data;
        while !rest.is_empty() {
            // Whole records straight from `data`, without copying.
            if self.held.is_empty()
                && let Some(len) = record_len(rest)?
                && rest.len() >= HEADER + len
            {
                let (record, after) = rest.split_at(HEADER + len);
                out.push(self.record(record[0], &record[HEADER..])?);
                rest = after;
                continue;
            }
            // A record cut across pieces: held until it is whole.
            let want = match record_len(&self.held)? {
                Some(len) => HEADER + len,
                None => HEADER,
            };
            let take = want.saturating_sub(self.held.len()).min(rest.len());
            self.held.extend_from_slice(&rest[..take]);
            rest = &rest[take..];
            if let Some(len) = record_len(&self.held)?
                && self.held.len() == HEADER + len
            {
                let record = std::mem::take(&mut self.held);
                out.push(self.record(record[0], &record[HEADER..])?);
            }
        }
        Ok(())
    }

    /// Whether the output's end was read: `false` for a file cut short,
    /// as by a crash, whose records so far are whole.
    pub fn ended(&self) -> bool {
        self.ended && self.held.is_empty()
    }

    fn record(&mut self, tag: u8, payload: &[u8]) -> Result<OutputRecord, DecodeError> {
        if self.ended {
            return Err(DecodeError::AfterEnd);
        }
        if !self.begun {
            if tag != TAG_BEGIN {
                return Err(DecodeError::NotOutput);
            }
            self.begun = true;
            let [FORMAT, at @ .., c0, c1, r0, r1] = payload else {
                return Err(DecodeError::NotOutput);
            };
            return Ok(OutputRecord::Begin {
                at_ms: i64::from_le_bytes(at.try_into().map_err(|_| DecodeError::NotOutput)?),
                size: size(*c0, *c1, *r0, *r1)?,
            });
        }
        match (tag, payload) {
            // An empty one is never written; a file of them is forged.
            (TAG_BYTES, []) => Err(DecodeError::Malformed),
            (TAG_BYTES, bytes) => Ok(OutputRecord::Bytes(bytes.to_vec())),
            (TAG_RESIZE, &[c0, c1, r0, r1]) => Ok(OutputRecord::Resize(size(c0, c1, r0, r1)?)),
            (TAG_OMITTED, [why, bytes @ ..]) => Ok(OutputRecord::Omitted {
                why: Omitted::of(*why).ok_or(DecodeError::Malformed)?,
                bytes: u64::from_le_bytes(bytes.try_into().map_err(|_| DecodeError::Malformed)?),
            }),
            (TAG_END, [at @ .., has, e0, e1, e2, e3, cut]) => {
                let at: [u8; 8] = at.try_into().map_err(|_| DecodeError::Malformed)?;
                if *has > 1 || *cut > 1 {
                    return Err(DecodeError::Malformed);
                }
                self.ended = true;
                Ok(OutputRecord::End {
                    at_ms: i64::from_le_bytes(at),
                    exit: (*has == 1).then(|| i32::from_le_bytes([*e0, *e1, *e2, *e3])),
                    cut: *cut == 1,
                })
            }
            _ => Err(DecodeError::Malformed),
        }
    }
}

/// The payload length the header at the start of `bytes` says, once the
/// header is whole.
fn record_len(bytes: &[u8]) -> Result<Option<usize>, DecodeError> {
    let Some(header) = bytes.get(..HEADER) else {
        return Ok(None);
    };
    let len = u32::from_le_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > MAX_RECORD {
        return Err(DecodeError::Malformed);
    }
    Ok(Some(len))
}

fn size(c0: u8, c1: u8, r0: u8, r1: u8) -> Result<TerminalSize, DecodeError> {
    TerminalSize::new(u16::from_le_bytes([c0, c1]), u16::from_le_bytes([r0, r1]))
        .map_err(|_| DecodeError::Malformed)
}

/// Where [`plain_text`] stands between pieces of output.
#[derive(Debug, Default)]
pub struct PlainCarry {
    mode: PlainMode,
    /// The last byte was `C2`, which with the next may be a C1 control.
    c1_lead: bool,
    /// A CR not yet followed by anything: a line ends there.
    cr: bool,
    text: Utf8Carry,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum PlainMode {
    #[default]
    Text,
    Escape,
    EscIntermediate,
    Csi,
    /// OSC, DCS, SOS, PM or APC, to its end.
    Str,
    StrEscape,
}

/// The text in `bytes` of output, without escape sequences or control
/// characters: line feeds and tabs stay, and carriage returns not before a
/// line feed end a line too. What a program drew by moving the cursor reads as printed, in
/// order. Bytes that are not UTF-8 are dropped. O(n).
pub fn plain_text(bytes: &[u8], carry: &mut PlainCarry) -> String {
    let mut text = Vec::with_capacity(bytes.len());
    let mut at = 0;
    if carry.c1_lead {
        carry.c1_lead = false;
        match bytes.first() {
            None => {
                carry.c1_lead = true;
                return String::new();
            }
            Some(&code @ 0x80..=0x9f) => {
                carry.c1(code);
                at = 1;
            }
            Some(_) => carry.byte(0xc2, &mut text),
        }
    }
    while at < bytes.len() {
        let byte = bytes[at];
        if byte == 0xc2 {
            match bytes.get(at + 1) {
                None => {
                    carry.c1_lead = true;
                    break;
                }
                Some(&code @ 0x80..=0x9f) => {
                    carry.c1(code);
                    at += 2;
                    continue;
                }
                Some(_) => {}
            }
        }
        carry.byte(byte, &mut text);
        at += 1;
    }
    carry.text.push(&text)
}

impl PlainCarry {
    pub fn new() -> Self {
        Self::default()
    }

    /// What is left at the end of the output.
    pub fn finish(&mut self) -> String {
        let mut text = Vec::new();
        if self.c1_lead {
            self.c1_lead = false;
            self.byte(0xc2, &mut text);
        }
        if std::mem::take(&mut self.cr) {
            text.push(b'\n');
        }
        let mut out = self.text.push(&text);
        out.push_str(&self.text.finish());
        out
    }

    fn c1(&mut self, code: u8) {
        self.mode = match (self.mode, code) {
            (_, 0x9b) => PlainMode::Csi,
            (_, 0x9d | 0x90 | 0x98 | 0x9e | 0x9f) => PlainMode::Str,
            _ => PlainMode::Text,
        };
    }

    fn byte(&mut self, byte: u8, text: &mut Vec<u8>) {
        const ESC: u8 = 0x1b;
        if matches!(byte, 0x18 | 0x1a) {
            self.mode = PlainMode::Text;
            return;
        }
        self.mode = match self.mode {
            PlainMode::Text => match byte {
                ESC => PlainMode::Escape,
                b'\r' => {
                    self.cr = true;
                    PlainMode::Text
                }
                b'\n' => {
                    self.cr = false;
                    text.push(b'\n');
                    PlainMode::Text
                }
                _ => {
                    if std::mem::take(&mut self.cr) {
                        text.push(b'\n');
                    }
                    if byte == b'\t' || (byte >= 0x20 && byte != 0x7f) {
                        text.push(byte);
                    }
                    PlainMode::Text
                }
            },
            // After an ESC in a string, as after any: `ESC \\` ends it, and
            // anything else starts a new sequence.
            PlainMode::Escape | PlainMode::StrEscape => match byte {
                b'[' => PlainMode::Csi,
                b']' | b'P' | b'X' | b'^' | b'_' => PlainMode::Str,
                0x20..=0x2f => PlainMode::EscIntermediate,
                0x00..=0x1f | 0x7f => PlainMode::Escape,
                _ => PlainMode::Text,
            },
            PlainMode::EscIntermediate => match byte {
                0x30..=0x7e | 0x80.. => PlainMode::Text,
                ESC => PlainMode::Escape,
                _ => PlainMode::EscIntermediate,
            },
            PlainMode::Csi => match byte {
                0x40..=0x7e | 0x80.. => PlainMode::Text,
                ESC => PlainMode::Escape,
                _ => PlainMode::Csi,
            },
            PlainMode::Str => match byte {
                0x07 => PlainMode::Text,
                ESC => PlainMode::StrEscape,
                _ => PlainMode::Str,
            },
        };
    }
}

/// What, besides the pane, decides whether a command's full output is
/// kept: the settings, and for a saved host, its history choice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeepOutput {
    /// History is on, and so is keeping full output.
    pub enabled: bool,
    /// The saved host's commands are recorded: its nearest choice, and its
    /// changes from another device are seen.
    pub host_records: bool,
    /// The saved host's own history choice, not one it inherits.
    pub host_own: Option<bool>,
    /// The saved host is tagged prod.
    pub prod: bool,
}

/// Why a pane keeps no full output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum NotKept {
    /// A serial line, Mosh, a tmux client, or an agent's pane.
    #[error("this kind of pane keeps no full output")]
    Pane,
    #[error("keeping full output is off")]
    Disabled,
    #[error("this host's history is off")]
    HostHistoryOff,
    /// A prod host keeps none unless its own history is on.
    #[error("a prod host keeps full output only when its own history is on")]
    Prod,
}

/// Whether a pane of this kind may keep its commands' full output at all:
/// a local shell, SSH or Telnet pane, not an agent's or a tmux client's.
/// O(1).
pub fn pane_keeps_output(meta: &SessionMeta) -> bool {
    matches!(
        meta.kind,
        SessionKind::Local | SessionKind::Ssh | SessionKind::Telnet
    ) && !meta.agent
        && !meta.tmux_client
}

/// Whether a pane described by `meta` keeps its commands' full output.
/// Only local shells, SSH and Telnet panes do, never an agent's pane or a
/// tmux client's; a saved host only when it records history, and one
/// tagged prod only when its own history choice is on. O(1).
pub fn keeps_full_output(meta: &SessionMeta, keep: KeepOutput) -> Result<(), NotKept> {
    if !pane_keeps_output(meta) {
        return Err(NotKept::Pane);
    }
    if !keep.enabled {
        return Err(NotKept::Disabled);
    }
    // A Telnet pane always comes from a saved host, though its session
    // does not carry it: the host's facts apply.
    if meta.host.is_some() || meta.kind == SessionKind::Telnet {
        if !keep.host_records {
            return Err(NotKept::HostHistoryOff);
        }
        if keep.prod && keep.host_own != Some(true) {
            return Err(NotKept::Prod);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
