// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The desktop side of the broker link of ADR 0045, "Wire framing".
//!
//! A frame is a 4-byte big-endian length and that many bytes of one UTF-8
//! JSON object. The helper has its own copy of the other side in
//! `tauminus-guard` (an adapter, which this crate does not depend on), and the
//! golden frames in `tests/golden.rs` are the contract both sides run against.
//!
//! What comes from the host is untrusted input. The decoder compares a frame's
//! length with the 1 MiB limit before it keeps any of its body, refuses an
//! unknown, missing or mistyped field, a number at or past 2^53, a `\u` escape
//! of anything but a control character and invalid UTF-8, and checks every
//! field against its limit while it parses. An error carries no text of the
//! frame: serde quotes values, and a command may be in one.

use serde::de::{Deserializer, Error as _};
use serde::{Deserialize, Serialize};
use tauminus_domain::agent_journal::HELPER_PROTOCOL;

/// Most bytes in one frame between the desktop and the broker.
pub const DESKTOP_FRAME: usize = 1 << 20;
/// Longest command, in bytes: `MAX_LINE` of ADR 0006.
pub const MAX_COMMAND: usize = tauminus_domain::MAX_LINE;
/// Longest working directory, in bytes.
pub const MAX_CWD: usize = 4096;
/// Longest agent name, in bytes.
pub const MAX_NAME: usize = 64;
/// Longest reason text, in bytes.
pub const MAX_REASON: usize = 512;
/// Longest absolute path the broker reports (`hello.spool`, `bound.socket`).
pub const MAX_PATH: usize = 4096;
/// Most findings in one `held` frame (`MAX_FINDINGS` of ADR 0006).
pub const MAX_FINDINGS: usize = 64;
/// Most patterns in one `policy` frame, allow and deny together. Past
/// `MAX_POLICY_PATTERNS` every line is unread, so one more changes nothing.
pub const MAX_WIRE_PATTERNS: usize = tauminus_domain::MAX_POLICY_PATTERNS + 1;
/// Most records one `spooled` frame holds.
pub const MAX_SPOOLED: usize = 1024;
/// Largest number on the wire, so any JSON reader reads it exactly.
pub const MAX_NUMBER: u64 = (1 << 53) - 1;

/// Why a frame could not be written or read. None of them carries frame text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// The length prefix is over the limit, or a frame to write would be.
    TooLong,
    /// The body is not a valid message.
    Invalid,
}

/// An agent key or a session token: exactly 32 lower-case hex digits.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Key(String);

impl Key {
    /// `None` unless `text` is exactly 32 lower-case hex digits.
    #[must_use]
    pub fn new(text: &str) -> Option<Self> {
        (text.len() == 32
            && text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .then(|| Self(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for Key {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::new(&text).ok_or_else(|| D::Error::custom("not a key"))
    }
}

impl Serialize for Key {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

/// A string of at most `MAX` bytes with no control character.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line<const MAX: usize>(String);

impl<const MAX: usize> Line<MAX> {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl<'de, const MAX: usize> Deserialize<'de> for Line<MAX> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() > MAX || text.chars().any(char::is_control) {
            return Err(D::Error::custom("not a line"));
        }
        Ok(Self(text))
    }
}

/// A string of at most `MAX` bytes. Control characters are allowed: a command
/// holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text<const MAX: usize>(String);

impl<const MAX: usize> Text<MAX> {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

impl<'de, const MAX: usize> Deserialize<'de> for Text<MAX> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() > MAX {
            return Err(D::Error::custom("too long"));
        }
        Ok(Self(text))
    }
}

/// An absolute path without a control character, at most [`MAX_PATH`] bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsPath(String);

impl AbsPath {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl<'de> Deserialize<'de> for AbsPath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        if text.len() > MAX_PATH || !text.starts_with('/') || text.chars().any(char::is_control) {
            return Err(D::Error::custom("not an absolute path"));
        }
        Ok(Self(text))
    }
}

/// An unsigned integer below 2^53.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
pub struct Num(pub u64);

impl<'de> Deserialize<'de> for Num {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = u64::deserialize(deserializer)?;
        if value > MAX_NUMBER {
            return Err(D::Error::custom("number past 2^53"));
        }
        Ok(Self(value))
    }
}

/// A field that must be present and may be `null`: serde reads a missing
/// `Option` field as `None`, and with `deserialize_with` it is an error.
fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    Option::<T>::deserialize(deserializer)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Choice {
    Allow,
    Deny,
}

/// A frame from the desktop to the broker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ToBroker {
    Hello {
        protocol: u64,
    },
    Policy {
        revision: u64,
        active: bool,
        allow: Vec<String>,
        deny: Vec<String>,
    },
    Heartbeat {
        seq: u64,
        revision: u64,
    },
    Register {
        agent: Key,
        session: Option<Key>,
        name: String,
    },
    Unregister {
        agent: Key,
    },
    CallAck {
        id: u64,
        revision: u64,
        outcome: Outcome,
        status: RecordStatus,
    },
    SpoolAck {
        epoch: Key,
        upto: u64,
    },
    Answer {
        id: u64,
        revision: u64,
        decision: Choice,
    },
}

/// One finding of a held call, as the dialog shows it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    pub rule: Line<32>,
    /// A command, so it may hold control characters.
    pub command: Text<800>,
}

/// The helper binary as the broker found it at start. Decimal strings: an
/// inode or a time in nanoseconds may pass 2^53.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelperId {
    pub inode: Line<32>,
    pub mtime: Line<32>,
    pub sha256: Line<64>,
}

/// A call as `held` and `call` frames carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallFields {
    pub id: Num,
    pub request: Key,
    pub revision: Num,
    pub agent: Key,
    pub session: Option<Key>,
    pub cwd: Text<MAX_CWD>,
    pub command: Text<MAX_COMMAND>,
    pub findings: Vec<Finding>,
}

/// The compact offline denial from ADR 0045. No command text is present.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpoolRecord {
    /// Old spool lines predate per-hook correlation and session tokens.
    pub q: Option<Key>,
    pub s: Option<Key>,
    pub e: Key,
    pub n: Num,
    #[serde(deserialize_with = "nullable")]
    pub a: Option<Key>,
    pub t: Num,
    pub r: Line<64>,
    #[serde(deserialize_with = "nullable")]
    pub d: Option<Line<64>>,
}

/// Only the hook's receipt confirms delivery. A release is preserved when
/// delivery was interrupted or its confirmation was lost.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AllowReceipt {
    Released,
    Received,
}

impl SpoolRecord {
    pub(super) fn allow_receipt(&self) -> Option<AllowReceipt> {
        match self.r.as_str() {
            "allow-released" => Some(AllowReceipt::Released),
            "allow-received" => Some(AllowReceipt::Received),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RecordStatus {
    Recorded,
    RecordingFailed,
    RecordingBacklog,
}

/// The actual verdict the helper delivered to the hook.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinishedCall {
    pub id: Num,
    pub request: Key,
    pub revision: Num,
    pub agent: Key,
    pub session: Option<Key>,
    pub outcome: Outcome,
    pub reason: Line<64>,
}

/// A frame from the broker to the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FromBroker {
    Hello {
        protocol: Num,
        version: Line<64>,
        os: Line<32>,
        arch: Line<32>,
        spool: AbsPath,
        helper: HelperId,
    },
    Bound {
        socket: AbsPath,
    },
    Applied {
        revision: Num,
    },
    Registered {
        agent: Key,
    },
    RegisterRefused {
        agent: Key,
        reason: Line<64>,
    },
    Heartbeat {
        seq: Num,
    },
    Held(CallFields),
    Cancelled {
        id: Num,
        reason: Line<64>,
    },
    /// A decision which requires a durable record before the helper may allow it.
    Call {
        call: CallFields,
        outcome: Outcome,
        reason: Line<64>,
    },
    CallFinished(FinishedCall),
    Probe {
        agent: Key,
    },
    /// Offline denials replayed together in one durable transaction.
    Spooled {
        epoch: Key,
        records: Vec<SpoolRecord>,
        dropped: Option<Num>,
        upto: Num,
    },
    Error {
        code: Line<64>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    Allowed,
    Denied,
}

// The frames are read through flat mirrors so that `deny_unknown_fields`
// works: serde refuses it together with `flatten` and with a tag on a
// borrowed enum that holds a shared struct.

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case", deny_unknown_fields)]
enum Raw {
    Hello {
        protocol: Num,
        version: Line<64>,
        os: Line<32>,
        arch: Line<32>,
        spool: AbsPath,
        helper: HelperId,
    },
    Bound {
        socket: AbsPath,
    },
    Applied {
        revision: Num,
    },
    Registered {
        agent: Key,
    },
    RegisterRefused {
        agent: Key,
        reason: Line<64>,
    },
    Heartbeat {
        seq: Num,
    },
    Held {
        id: Num,
        request: Key,
        revision: Num,
        agent: Key,
        #[serde(deserialize_with = "nullable")]
        session: Option<Key>,
        cwd: Text<MAX_CWD>,
        command: Text<MAX_COMMAND>,
        findings: Vec<Finding>,
    },
    Cancelled {
        id: Num,
        reason: Line<64>,
    },
    Call {
        id: Num,
        request: Key,
        revision: Num,
        agent: Key,
        #[serde(deserialize_with = "nullable")]
        session: Option<Key>,
        cwd: Text<MAX_CWD>,
        command: Text<MAX_COMMAND>,
        findings: Vec<Finding>,
        outcome: Outcome,
        reason: Line<64>,
    },
    CallFinished {
        id: Num,
        request: Key,
        revision: Num,
        agent: Key,
        #[serde(deserialize_with = "nullable")]
        session: Option<Key>,
        outcome: Outcome,
        reason: Line<64>,
    },
    Probe {
        agent: Key,
    },
    Spooled {
        epoch: Key,
        records: Vec<SpoolRecord>,
        #[serde(deserialize_with = "nullable")]
        dropped: Option<Num>,
        upto: Num,
    },
    Error {
        code: Line<64>,
    },
}

impl TryFrom<Raw> for FromBroker {
    type Error = WireError;

    fn try_from(raw: Raw) -> Result<Self, WireError> {
        let call = |id, request, revision, agent, session, cwd, command, findings: Vec<Finding>| {
            (findings.len() <= MAX_FINDINGS).then_some(CallFields {
                id,
                request,
                revision,
                agent,
                session,
                cwd,
                command,
                findings,
            })
        };
        Ok(match raw {
            Raw::Hello {
                protocol,
                version,
                os,
                arch,
                spool,
                helper,
            } => Self::Hello {
                protocol,
                version,
                os,
                arch,
                spool,
                helper,
            },
            Raw::Bound { socket } => Self::Bound { socket },
            Raw::Applied { revision } => Self::Applied { revision },
            Raw::Registered { agent } => Self::Registered { agent },
            Raw::RegisterRefused { agent, reason } => Self::RegisterRefused { agent, reason },
            Raw::Heartbeat { seq } => Self::Heartbeat { seq },
            Raw::Held {
                id,
                request,
                revision,
                agent,
                session,
                cwd,
                command,
                findings,
            } => Self::Held(
                call(
                    id, request, revision, agent, session, cwd, command, findings,
                )
                .ok_or(WireError::Invalid)?,
            ),
            Raw::Cancelled { id, reason } => Self::Cancelled { id, reason },
            Raw::Call {
                id,
                request,
                revision,
                agent,
                session,
                cwd,
                command,
                findings,
                outcome,
                reason,
            } => Self::Call {
                call: call(
                    id, request, revision, agent, session, cwd, command, findings,
                )
                .ok_or(WireError::Invalid)?,
                outcome,
                reason,
            },
            Raw::CallFinished {
                id,
                request,
                revision,
                agent,
                session,
                outcome,
                reason,
            } => Self::CallFinished(FinishedCall {
                id,
                request,
                revision,
                agent,
                session,
                outcome,
                reason,
            }),
            Raw::Probe { agent } => Self::Probe { agent },
            Raw::Spooled {
                epoch,
                records,
                dropped,
                upto,
            } => return Self::spooled(epoch, records, dropped, upto),
            Raw::Error { code } => Self::Error { code },
        })
    }
}

impl FromBroker {
    fn spooled(
        epoch: Key,
        records: Vec<SpoolRecord>,
        dropped: Option<Num>,
        upto: Num,
    ) -> Result<Self, WireError> {
        if !valid_spool(&epoch, &records, upto.0) {
            return Err(WireError::Invalid);
        }
        Ok(Self::Spooled {
            epoch,
            records,
            dropped,
            upto,
        })
    }
}

fn valid_spool(epoch: &Key, records: &[SpoolRecord], upto: u64) -> bool {
    let mut previous = 0;
    records.len() <= MAX_SPOOLED
        && records.iter().all(|record| {
            let valid = (record.allow_receipt().is_none()
                || (record.q.is_some() && record.a.is_some() && record.d.is_none()))
                && &record.e == epoch
                && record.n.0 > previous
                && record.d.as_ref().is_none_or(|digest| {
                    let value = digest.as_str().as_bytes();
                    value.len() == 64
                        && value
                            .iter()
                            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(b))
                });
            previous = record.n.0;
            valid
        })
        && previous == upto
}

/// Encodes `message` as one frame: prefix and body in one buffer, so it is
/// written with one call. `Err` when the body would pass `limit`. O(n).
///
/// # Errors
/// [`WireError::TooLong`] for a body over `limit`, [`WireError::Invalid`] for
/// a value that does not serialize.
pub fn encode(message: &impl Serialize, limit: usize) -> Result<Vec<u8>, WireError> {
    let mut frame = vec![0_u8; 4];
    serde_json::to_writer(&mut frame, message).map_err(|_| WireError::Invalid)?;
    let length = frame.len() - 4;
    if length > limit {
        return Err(WireError::TooLong);
    }
    let prefix = u32::try_from(length)
        .map_err(|_| WireError::TooLong)?
        .to_be_bytes();
    frame[..4].copy_from_slice(&prefix);
    Ok(frame)
}

/// The `hello` frame of this app.
#[must_use]
pub const fn hello() -> ToBroker {
    ToBroker::Hello {
        protocol: HELPER_PROTOCOL,
    }
}

/// Whether every `\u` escape in `text` names a control character U+0000 to
/// U+001F, the only ones a writer may escape that way. O(n) in one pass: a
/// backslash and the byte after it are consumed together, so `\\u0041` is an
/// escaped backslash and a `u`.
fn escapes_are_controls(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            i += 1;
            continue;
        }
        match bytes.get(i + 1) {
            Some(b'u') => {
                let Some(hex) = bytes.get(i + 2..i + 6) else {
                    return false;
                };
                if !hex.iter().all(u8::is_ascii_hexdigit) {
                    return false;
                }
                let Some(value) = std::str::from_utf8(hex)
                    .ok()
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                else {
                    return false;
                };
                if value > 0x1f {
                    return false;
                }
                i += 6;
            }
            Some(_) => i += 2,
            None => return false,
        }
    }
    true
}

/// Parses one frame body. O(n): one UTF-8 pass, one escape scan, one parse.
///
/// # Errors
/// [`WireError::Invalid`] for anything the module doc lists.
pub fn parse(body: &[u8]) -> Result<FromBroker, WireError> {
    let text = std::str::from_utf8(body).map_err(|_| WireError::Invalid)?;
    if !escapes_are_controls(text) {
        return Err(WireError::Invalid);
    }
    let raw: Raw = serde_json::from_str(text).map_err(|_| WireError::Invalid)?;
    raw.try_into()
}

/// Reassembles frames from the chunks a channel delivers. It keeps at most one
/// partial frame and the chunk that was just pushed: a length over the limit
/// is refused before the body is kept.
#[derive(Debug, Default)]
pub struct Decoder {
    buffer: Vec<u8>,
}

impl Decoder {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a chunk. The caller reads frames with [`Self::frame`] until it
    /// answers `Ok(None)` before it pushes another chunk, so the buffer holds
    /// less than one frame plus one chunk. O(chunk).
    pub fn push(&mut self, chunk: &[u8]) {
        self.buffer.extend_from_slice(chunk);
    }

    /// The next whole frame, `Ok(None)` when more bytes are needed. After an
    /// error the stream cannot be read again: the caller ends the link.
    ///
    /// # Errors
    /// [`WireError::TooLong`] for a length prefix over [`DESKTOP_FRAME`],
    /// [`WireError::Invalid`] for a body that is not a message.
    pub fn frame(&mut self) -> Result<Option<FromBroker>, WireError> {
        let Some(prefix) = self.buffer.first_chunk::<4>() else {
            return Ok(None);
        };
        let length =
            usize::try_from(u32::from_be_bytes(*prefix)).map_err(|_| WireError::TooLong)?;
        if length > DESKTOP_FRAME {
            return Err(WireError::TooLong);
        }
        if self.buffer.len() < 4 + length {
            return Ok(None);
        }
        let frame = parse(&self.buffer[4..4 + length]);
        self.buffer.drain(..4 + length);
        frame.map(Some)
    }

    /// Bytes held for a frame that is not whole yet.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.buffer.len()
    }
}
