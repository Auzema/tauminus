// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The frames: one type byte, a 32-bit length, and the payload.

use thiserror::Error;

use super::fields::{Malformed, Reader, Writer, array, bool_of, text_of, u16_of, u32_of, u64_of};
use super::launch::{size_bytes, size_of};
use super::{HeldId, Nonce, Profile, Role};
use crate::TerminalSize;

/// The largest payload of any frame.
pub const MAX_PAYLOAD: usize = 64 * 1024;
/// The most program output, input or paint one frame carries.
pub const MAX_CHUNK: usize = MAX_PAYLOAD - 32;

const HEAD: usize = 5;
const MAX_FEATURES: usize = 32;

/// The first frame of each side.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    /// The oldest and newest framing this side speaks.
    pub versions: (u16, u16),
    pub features: Vec<String>,
    pub nonce: Nonce,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionState {
    /// The program starts when the first controller attaches.
    Waiting,
    Running,
    Exited,
}

/// What a holder says about its session. A client that has not proven itself
/// learns only the first three.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Info {
    pub session: HeldId,
    pub state: SessionState,
    pub holder: String,
    pub details: Option<Details>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Details {
    pub pid: u32,
    pub size: TerminalSize,
    /// Milliseconds since 1970.
    pub started: u64,
    pub full_access: bool,
    /// Where the output ends.
    pub offset: u64,
    /// What the app that started it said about it.
    pub note: Vec<u8>,
}

#[expect(clippy::struct_excessive_bools, reason = "each is a field on the wire")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attach {
    /// The same for every connection of one running app, so a reconnect gets
    /// its own control back from a connection that has not ended yet.
    pub client: [u8; 16],
    /// Ask to type and resize. Needs the control role.
    pub control: bool,
    /// `None` leaves the terminal as it is, for a client with no window yet.
    pub size: Option<TerminalSize>,
    /// The end of what the client has already shown.
    pub resume: Option<u64>,
    /// Send the scrollback and the screen again all the same. What follows
    /// `resume` still comes as `DATA`, before the screen that shows it.
    pub all: bool,
    /// Bytes the client takes before it acknowledges any.
    pub window: u32,
    /// Paint the screen before the scrollback, for a slow link.
    pub screen_first: bool,
    /// The link carries other sessions too: keep little on its way, so that
    /// their keys do not wait behind this one's output.
    pub shared: bool,
    pub profile: Option<Profile>,
}

/// How the client continues after `ATTACHED`. A client that fell too far
/// behind gets another one on the same connection and starts over from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Resume {
    /// Nothing was missed that is not coming as `DATA` from `resume`.
    Exact,
    /// Keep the scrollback. `HISTORY` holds the lines that were missed, or
    /// the newest of them, then `SNAPSHOT` replaces the screen.
    CatchUp,
    /// `HISTORY` and `SNAPSHOT` replace everything.
    Fresh,
    /// The screen cannot be rebuilt. `DATA` starts at the oldest byte kept.
    Raw,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartFailure {
    NotFound,
    PermissionDenied,
    Folder,
    /// Nothing could be written down, so it could run twice later.
    Storage,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attached {
    pub resume: Resume,
    pub control: bool,
    /// The terminal's size where the output goes on.
    pub size: TerminalSize,
    pub pid: u32,
    /// The last input the holder has. The controller resends what follows it
    /// and numbers new input from there. `INPUT_ACK` says when the program's
    /// terminal took one.
    pub input: u64,
    /// Why the program did not start. The holder ends after this.
    pub failure: Option<StartFailure>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// From a client: give me control, or take it back from me.
    Take,
    Release,
    /// From the holder: who controls changed.
    Yours,
    NotYours,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Signal {
    HangUp,
    Interrupt,
    Terminate,
    Kill,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Exit {
    /// `None` when a signal ended the program.
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// Where the output ends.
    pub offset: u64,
    /// Milliseconds since 1970.
    pub at: u64,
}

/// Which holder release to become. Never a path: the holder looks in its own
/// install folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upgrade {
    pub version: String,
    pub sha256: [u8; 32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    Hello(Hello),
    Proof {
        role: Role,
        mac: [u8; 32],
    },
    /// A client asks; it carries nothing.
    InfoRequest,
    Info(Info),
    Attach(Attach),
    Attached(Attached),
    /// Lines that left the screen, oldest first. `skipped` counts the lines
    /// lost before the first one.
    History {
        last: bool,
        skipped: u64,
        bytes: Vec<u8>,
    },
    /// The screen as escape sequences, for output that continues at `offset`.
    /// A `restart` replaces the scrollback too.
    Snapshot {
        last: bool,
        restart: bool,
        offset: u64,
        size: TerminalSize,
        bytes: Vec<u8>,
    },
    Data {
        offset: u64,
        bytes: Vec<u8>,
    },
    Resized {
        offset: u64,
        size: TerminalSize,
    },
    /// `offset` is the end of the output shown; `bulk` counts the bytes taken
    /// since the last `ATTACH` that `offset` does not say: `HISTORY`,
    /// `SNAPSHOT`, and the `DATA` before a screen.
    Ack {
        offset: u64,
        bulk: u64,
    },
    Input {
        seq: u64,
        bytes: Vec<u8>,
    },
    InputAck {
        seq: u64,
    },
    Resize(TerminalSize),
    Control(Control),
    Profile(Profile),
    Signal(Signal),
    Exit(Exit),
    ExitAck,
    /// End the program and the holder.
    Kill,
    /// The holder closes this connection. `retry` when it comes back.
    GoAway {
        retry: bool,
        input: u64,
    },
    Upgrade(Upgrade),
    /// From the holder: the upgrade did not happen, and why.
    UpgradeFailed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum FrameError {
    /// The connection cannot continue: the framing itself is lost.
    #[error("a frame of type {kind} is {len} bytes long, over its limit")]
    TooLong { kind: u8, len: usize },
    #[error("a frame of type {0} is malformed")]
    Malformed(u8),
}

/// The largest payload of a frame type, checked before any of it is kept.
fn limit(kind: u8) -> usize {
    match kind {
        // Unknown types stay skippable.
        6..=8 | 11 | 23.. => MAX_PAYLOAD,
        1 | 3 | 4 | 5 | 15 => 8 * 1024,
        _ => 512,
    }
}

impl Frame {
    /// The frame's bytes. Callers keep byte payloads within [`MAX_CHUNK`].
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        self.encode_into(&mut out);
        out
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one arm per frame type reads best in one place"
    )]
    pub fn encode_into(&self, out: &mut Vec<u8>) {
        let mut fields = Writer::default();
        let (kind, head, bytes): (u8, Vec<u8>, &[u8]) = match self {
            Self::Hello(hello) => {
                fields
                    .put(1, &hello.versions.0.to_be_bytes())
                    .put(2, &hello.versions.1.to_be_bytes())
                    .put(3, &hello.nonce);
                for feature in &hello.features {
                    fields.put(4, feature.as_bytes());
                }
                (1, fields.finish(), &[])
            }
            Self::Proof { role, mac } => (2, [&[role_byte(*role)][..], mac].concat(), &[]),
            Self::InfoRequest => (3, Vec::new(), &[]),
            Self::Info(info) => {
                let state = match info.state {
                    SessionState::Waiting => 0,
                    SessionState::Running => 1,
                    SessionState::Exited => 2,
                };
                fields
                    .put(1, info.session.as_bytes())
                    .put(2, &[state])
                    .put(3, info.holder.as_bytes());
                if let Some(details) = &info.details {
                    fields
                        .put(4, &details.pid.to_be_bytes())
                        .put(5, &size_bytes(details.size))
                        .put(6, &details.started.to_be_bytes())
                        .put(7, &[u8::from(details.full_access)])
                        .put(9, &details.note)
                        .put(8, &details.offset.to_be_bytes());
                }
                (3, fields.finish(), &[])
            }
            Self::Attach(attach) => {
                fields
                    .put(1, &attach.client)
                    .put(2, &[u8::from(attach.control)])
                    .put(5, &attach.window.to_be_bytes())
                    .put(6, &[u8::from(attach.screen_first)])
                    .put(8, &[u8::from(attach.shared)])
                    .put(9, &[u8::from(attach.all)]);
                if let Some(size) = attach.size {
                    fields.put(3, &size_bytes(size));
                }
                if let Some(offset) = attach.resume {
                    fields.put(4, &offset.to_be_bytes());
                }
                if let Some(profile) = &attach.profile {
                    fields.put(7, &profile.encode());
                }
                (4, fields.finish(), &[])
            }
            Self::Attached(attached) => {
                let resume = match attached.resume {
                    Resume::Exact => 0,
                    Resume::CatchUp => 1,
                    Resume::Fresh => 2,
                    Resume::Raw => 3,
                };
                fields
                    .put(1, &[resume])
                    .put(2, &[u8::from(attached.control)])
                    .put(3, &size_bytes(attached.size))
                    .put(4, &attached.pid.to_be_bytes())
                    .put(5, &attached.input.to_be_bytes());
                if let Some(failure) = attached.failure {
                    let failure = match failure {
                        StartFailure::NotFound => 1,
                        StartFailure::PermissionDenied => 2,
                        StartFailure::Folder => 3,
                        StartFailure::Storage => 4,
                        StartFailure::Other => 0,
                    };
                    fields.put(6, &[failure]);
                }
                (5, fields.finish(), &[])
            }
            Self::History {
                last,
                skipped,
                bytes,
            } => (
                6,
                [&[u8::from(*last)][..], &skipped.to_be_bytes()].concat(),
                bytes,
            ),
            Self::Snapshot {
                last,
                restart,
                offset,
                size,
                bytes,
            } => (
                7,
                [
                    &[u8::from(*last) | u8::from(*restart) << 1][..],
                    &offset.to_be_bytes(),
                    &size_bytes(*size),
                ]
                .concat(),
                bytes,
            ),
            Self::Data { offset, bytes } => (8, offset.to_be_bytes().to_vec(), bytes),
            Self::Resized { offset, size } => (
                9,
                [&offset.to_be_bytes()[..], &size_bytes(*size)].concat(),
                &[],
            ),
            Self::Ack { offset, bulk } => {
                (10, [offset.to_be_bytes(), bulk.to_be_bytes()].concat(), &[])
            }
            Self::Input { seq, bytes } => (11, seq.to_be_bytes().to_vec(), bytes),
            Self::InputAck { seq } => (12, seq.to_be_bytes().to_vec(), &[]),
            Self::Resize(size) => (13, size_bytes(*size).to_vec(), &[]),
            Self::Control(control) => {
                let control = match control {
                    Control::Take => 1,
                    Control::Release => 2,
                    Control::Yours => 3,
                    Control::NotYours => 4,
                };
                (14, vec![control], &[])
            }
            Self::Profile(profile) => (15, profile.encode(), &[]),
            Self::Signal(signal) => {
                let signal = match signal {
                    Signal::HangUp => 1,
                    Signal::Interrupt => 2,
                    Signal::Terminate => 15,
                    Signal::Kill => 9,
                };
                (16, vec![signal], &[])
            }
            Self::Exit(exit) => {
                if let Some(code) = exit.code {
                    fields.put(1, &code.to_be_bytes());
                }
                if let Some(signal) = exit.signal {
                    fields.put(2, &signal.to_be_bytes());
                }
                fields
                    .put(3, &exit.offset.to_be_bytes())
                    .put(4, &exit.at.to_be_bytes());
                (17, fields.finish(), &[])
            }
            Self::ExitAck => (18, Vec::new(), &[]),
            Self::Kill => (19, Vec::new(), &[]),
            Self::GoAway { retry, input } => {
                fields
                    .put(1, &[u8::from(*retry)])
                    .put(2, &input.to_be_bytes());
                (20, fields.finish(), &[])
            }
            Self::Upgrade(upgrade) => {
                fields
                    .put(1, upgrade.version.as_bytes())
                    .put(2, &upgrade.sha256);
                (21, fields.finish(), &[])
            }
            Self::UpgradeFailed(reason) => {
                fields.put(1, reason.as_bytes());
                (22, fields.finish(), &[])
            }
        };
        let len = head.len() + bytes.len();
        debug_assert!(len <= limit(kind), "frame {kind} of {len} bytes");
        out.reserve(HEAD + len);
        out.push(kind);
        out.extend_from_slice(&u32::try_from(len).unwrap_or(u32::MAX).to_be_bytes());
        out.extend_from_slice(&head);
        out.extend_from_slice(bytes);
    }

    /// `None` for a type this build does not know.
    #[expect(
        clippy::too_many_lines,
        reason = "one arm per frame type reads best in one place"
    )]
    fn decode(kind: u8, payload: &[u8]) -> Result<Option<Self>, Malformed> {
        Ok(Some(match kind {
            1 => Self::Hello(hello(payload)?),
            2 => {
                let (&role, mac) = payload.split_first().ok_or(Malformed)?;
                let role = match role {
                    1 => Role::Watch,
                    2 => Role::Control,
                    _ => return Err(Malformed),
                };
                Self::Proof {
                    role,
                    mac: array(mac)?,
                }
            }
            3 if payload.is_empty() => Self::InfoRequest,
            3 => Self::Info(info(payload)?),
            4 => Self::Attach(attach(payload)?),
            5 => Self::Attached(attached(payload)?),
            6 => {
                let (&[last, ref skipped @ ..], bytes) =
                    payload.split_first_chunk::<9>().ok_or(Malformed)?;
                Self::History {
                    last: bool_of(&[last])?,
                    skipped: u64_of(skipped)?,
                    bytes: bytes.to_vec(),
                }
            }
            7 => {
                let (head, bytes) = payload.split_first_chunk::<13>().ok_or(Malformed)?;
                if head[0] > 3 {
                    return Err(Malformed);
                }
                Self::Snapshot {
                    last: head[0] & 1 != 0,
                    restart: head[0] & 2 != 0,
                    offset: u64_of(&head[1..9])?,
                    size: size_of(&head[9..])?,
                    bytes: bytes.to_vec(),
                }
            }
            8 => {
                let (offset, bytes) = numbered(payload)?;
                Self::Data { offset, bytes }
            }
            9 => {
                let (offset, size) = payload.split_first_chunk::<8>().ok_or(Malformed)?;
                Self::Resized {
                    offset: u64::from_be_bytes(*offset),
                    size: size_of(size)?,
                }
            }
            10 => {
                let (offset, bulk) = payload.split_first_chunk::<8>().ok_or(Malformed)?;
                Self::Ack {
                    offset: u64::from_be_bytes(*offset),
                    bulk: u64_of(bulk)?,
                }
            }
            11 => {
                let (seq, bytes) = numbered(payload)?;
                Self::Input { seq, bytes }
            }
            12 => Self::InputAck {
                seq: u64_of(payload)?,
            },
            13 => Self::Resize(size_of(payload)?),
            14 => Self::Control(match payload {
                [1] => Control::Take,
                [2] => Control::Release,
                [3] => Control::Yours,
                [4] => Control::NotYours,
                _ => return Err(Malformed),
            }),
            15 => Self::Profile(Profile::decode(payload)?),
            16 => Self::Signal(match payload {
                [1] => Signal::HangUp,
                [2] => Signal::Interrupt,
                [9] => Signal::Kill,
                [15] => Signal::Terminate,
                _ => return Err(Malformed),
            }),
            17 => Self::Exit(exit(payload)?),
            18 => Self::ExitAck,
            19 => Self::Kill,
            20 => {
                let (mut retry, mut input) = (false, 0);
                for field in Reader(payload) {
                    match field? {
                        (1, value) => retry = bool_of(value)?,
                        (2, value) => input = u64_of(value)?,
                        _ => {}
                    }
                }
                Self::GoAway { retry, input }
            }
            21 => {
                let (mut version, mut sha256) = (None, None);
                for field in Reader(payload) {
                    match field? {
                        (1, value) => version = Some(text_of(value, 64)?),
                        (2, value) => sha256 = Some(array(value)?),
                        _ => {}
                    }
                }
                Self::Upgrade(Upgrade {
                    version: version.ok_or(Malformed)?,
                    sha256: sha256.ok_or(Malformed)?,
                })
            }
            22 => {
                let mut reason = String::new();
                for field in Reader(payload) {
                    if let (1, value) = field? {
                        reason = text_of(value, 256)?;
                    }
                }
                Self::UpgradeFailed(reason)
            }
            _ => return Ok(None),
        }))
    }
}

fn role_byte(role: Role) -> u8 {
    match role {
        Role::Watch => 1,
        Role::Control => 2,
    }
}

fn numbered(payload: &[u8]) -> Result<(u64, Vec<u8>), Malformed> {
    let (number, bytes) = payload.split_first_chunk::<8>().ok_or(Malformed)?;
    Ok((u64::from_be_bytes(*number), bytes.to_vec()))
}

fn hello(payload: &[u8]) -> Result<Hello, Malformed> {
    let (mut oldest, mut newest, mut nonce, mut features) = (None, None, None, Vec::new());
    for field in Reader(payload) {
        match field? {
            (1, value) => oldest = Some(u16_of(value)?),
            (2, value) => newest = Some(u16_of(value)?),
            (3, value) => nonce = Some(array(value)?),
            (4, value) if features.len() < MAX_FEATURES => features.push(text_of(value, 32)?),
            _ => {}
        }
    }
    let versions = (oldest.ok_or(Malformed)?, newest.ok_or(Malformed)?);
    if versions.0 > versions.1 {
        return Err(Malformed);
    }
    Ok(Hello {
        versions,
        features,
        nonce: nonce.ok_or(Malformed)?,
    })
}

fn info(payload: &[u8]) -> Result<Info, Malformed> {
    let (mut session, mut state, mut holder) = (None, None, String::new());
    let (mut pid, mut size, mut started) = (None, None, None);
    let (mut full_access, mut offset, mut note) = (false, 0, Vec::new());
    for field in Reader(payload) {
        match field? {
            (1, value) => session = Some(HeldId::from_bytes(array(value)?)),
            (2, value) => {
                state = Some(match value {
                    [0] => SessionState::Waiting,
                    [1] => SessionState::Running,
                    [2] => SessionState::Exited,
                    _ => return Err(Malformed),
                });
            }
            (3, value) => holder = text_of(value, 64)?,
            (4, value) => pid = Some(u32_of(value)?),
            (5, value) => size = Some(size_of(value)?),
            (6, value) => started = Some(u64_of(value)?),
            (7, value) => full_access = bool_of(value)?,
            (9, value) => note = value.to_vec(),
            (8, value) => offset = u64_of(value)?,
            _ => {}
        }
    }
    let details = match (pid, size, started) {
        (Some(pid), Some(size), Some(started)) => Some(Details {
            pid,
            size,
            started,
            full_access,
            offset,
            note,
        }),
        _ => None,
    };
    Ok(Info {
        session: session.ok_or(Malformed)?,
        state: state.ok_or(Malformed)?,
        holder,
        details,
    })
}

fn attach(payload: &[u8]) -> Result<Attach, Malformed> {
    let (mut client, mut size, mut window) = (None, None, super::WINDOW);
    let (mut control, mut screen_first, mut shared) = (false, false, false);
    let (mut resume, mut profile, mut all) = (None, None, false);
    for field in Reader(payload) {
        match field? {
            (1, value) => client = Some(array(value)?),
            (2, value) => control = bool_of(value)?,
            (3, value) => size = Some(size_of(value)?),
            (4, value) => resume = Some(u64_of(value)?),
            (5, value) => window = u32_of(value)?,
            (6, value) => screen_first = bool_of(value)?,
            (7, value) => profile = Some(Profile::decode(value)?),
            (8, value) => shared = bool_of(value)?,
            (9, value) => all = bool_of(value)?,
            _ => {}
        }
    }
    Ok(Attach {
        client: client.ok_or(Malformed)?,
        control,
        size,
        resume,
        all,
        window: window.clamp(super::MIN_WINDOW, super::WINDOW),
        screen_first,
        shared,
        profile,
    })
}

fn attached(payload: &[u8]) -> Result<Attached, Malformed> {
    let (mut resume, mut size) = (None, None);
    let (mut control, mut pid, mut input, mut failure) = (false, 0, 0, None);
    for field in Reader(payload) {
        match field? {
            (1, value) => {
                resume = Some(match value {
                    [0] => Resume::Exact,
                    [1] => Resume::CatchUp,
                    [2] => Resume::Fresh,
                    [3] => Resume::Raw,
                    _ => return Err(Malformed),
                });
            }
            (2, value) => control = bool_of(value)?,
            (3, value) => size = Some(size_of(value)?),
            (4, value) => pid = u32_of(value)?,
            (5, value) => input = u64_of(value)?,
            (6, value) => {
                // A newer holder may know more reasons.
                failure = Some(match value {
                    [1] => StartFailure::NotFound,
                    [2] => StartFailure::PermissionDenied,
                    [3] => StartFailure::Folder,
                    [4] => StartFailure::Storage,
                    _ => StartFailure::Other,
                });
            }
            _ => {}
        }
    }
    Ok(Attached {
        resume: resume.ok_or(Malformed)?,
        control,
        size: size.ok_or(Malformed)?,
        pid,
        input,
        failure,
    })
}

fn exit(payload: &[u8]) -> Result<Exit, Malformed> {
    let (mut code, mut signal, mut offset, mut at) = (None, None, 0, 0);
    for field in Reader(payload) {
        match field? {
            (1, value) => code = Some(array(value).map(i32::from_be_bytes)?),
            (2, value) => signal = Some(array(value).map(i32::from_be_bytes)?),
            (3, value) => offset = u64_of(value)?,
            (4, value) => at = u64_of(value)?,
            _ => {}
        }
    }
    Ok(Exit {
        code,
        signal,
        offset,
        at,
    })
}

/// Cuts a byte stream into frames. It keeps at most one frame that has not
/// fully arrived, plus what the last `push` brought.
#[derive(Debug, Default)]
pub struct Decoder {
    bytes: Vec<u8>,
    /// Where the next frame starts in `bytes`.
    at: usize,
}

impl Decoder {
    pub fn push(&mut self, bytes: &[u8]) {
        if self.at > 0 {
            self.bytes.drain(..self.at);
            self.at = 0;
        }
        self.bytes.extend_from_slice(bytes);
    }

    /// The next complete frame of a known type. After an error the caller
    /// drops the connection.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, FrameError> {
        loop {
            let Some((&[kind, ref len @ ..], rest)) =
                self.bytes[self.at..].split_first_chunk::<HEAD>()
            else {
                return Ok(None);
            };
            let len = usize::try_from(u32::from_be_bytes(*len)).unwrap_or(usize::MAX);
            if len > limit(kind) {
                return Err(FrameError::TooLong { kind, len });
            }
            let Some(payload) = rest.get(..len) else {
                return Ok(None);
            };
            let frame = Frame::decode(kind, payload).map_err(|_| FrameError::Malformed(kind))?;
            self.at += HEAD + len;
            if frame.is_some() {
                return Ok(frame);
            }
        }
    }
}
