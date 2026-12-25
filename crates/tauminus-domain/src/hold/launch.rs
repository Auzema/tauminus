// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the app gives a new holder on its standard input, and what the holder
//! answers. Nothing of it is ever an argument, which other accounts can read.

use super::fields::{Malformed, Reader, Writer, array, bool_of, text_of, u32_of};
use super::{HeldId, Secret};
use crate::TerminalSize;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u8, pub u8, pub u8);

/// What the controlling terminal says about itself. The holder answers the
/// program's queries from it, also while nobody watches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Profile {
    /// Parameters of the primary device attributes, as in `CSI ? 62 ; 22 c`.
    pub primary: Vec<u16>,
    /// Parameters of the secondary device attributes.
    pub secondary: Vec<u16>,
    /// The terminal's name and version: letters, digits, `.`, `-` and one
    /// space or parentheses.
    pub version: String,
    pub foreground: Option<Rgb>,
    pub background: Option<Rgb>,
    pub cursor: Option<Rgb>,
    /// The first colours of the palette, at most 256.
    pub palette: Vec<Rgb>,
    /// DEC private modes the terminal knows, for mode requests.
    pub modes: Vec<u16>,
    /// The size of a cell in pixels.
    pub cell: Option<(u16, u16)>,
}

impl Profile {
    /// The largest encoded profile a holder keeps.
    pub const MAX: usize = 4096;

    pub fn encode(&self) -> Vec<u8> {
        let words =
            |list: &[u16]| -> Vec<u8> { list.iter().flat_map(|n| n.to_be_bytes()).collect() };
        let rgb = |colour: Option<Rgb>| colour.map(|c| [c.0, c.1, c.2]);
        let mut out = Writer::default();
        out.put(1, &words(&self.primary))
            .put(2, &words(&self.secondary))
            .put(3, self.version.as_bytes())
            .put_some(4, rgb(self.foreground).as_ref().map(<[u8; 3]>::as_slice))
            .put_some(5, rgb(self.background).as_ref().map(<[u8; 3]>::as_slice))
            .put_some(6, rgb(self.cursor).as_ref().map(<[u8; 3]>::as_slice));
        let palette: Vec<u8> = self.palette.iter().flat_map(|c| [c.0, c.1, c.2]).collect();
        out.put(7, &palette).put(8, &words(&self.modes));
        if let Some((width, height)) = self.cell {
            out.put(9, &words(&[width, height]));
        }
        out.finish()
    }

    /// # Errors
    /// When the bytes are not a profile.
    pub fn decode(bytes: &[u8]) -> Result<Self, Malformed> {
        if bytes.len() > Self::MAX {
            return Err(Malformed);
        }
        let words = |value: &[u8], max: usize| -> Result<Vec<u16>, Malformed> {
            if value.len() > 2 * max || !value.len().is_multiple_of(2) {
                return Err(Malformed);
            }
            Ok(value
                .as_chunks::<2>()
                .0
                .iter()
                .map(|word| u16::from_be_bytes(*word))
                .collect())
        };
        let rgb = |value: &[u8]| array::<3>(value).map(|[r, g, b]| Rgb(r, g, b));
        let mut profile = Self::default();
        for field in Reader(bytes) {
            let (tag, value) = field?;
            match tag {
                1 => profile.primary = words(value, 16)?,
                2 => profile.secondary = words(value, 3)?,
                3 => {
                    // The holder puts this in a reply the program reads.
                    if value.iter().any(|b| {
                        !(b.is_ascii_alphanumeric()
                            || matches!(b, b'.' | b'-' | b' ' | b'(' | b')'))
                    }) {
                        return Err(Malformed);
                    }
                    profile.version = text_of(value, 64)?;
                }
                4 => profile.foreground = Some(rgb(value)?),
                5 => profile.background = Some(rgb(value)?),
                6 => profile.cursor = Some(rgb(value)?),
                7 => {
                    if value.len() > 3 * 256 || !value.len().is_multiple_of(3) {
                        return Err(Malformed);
                    }
                    profile.palette = value
                        .as_chunks::<3>()
                        .0
                        .iter()
                        .map(|&[r, g, b]| Rgb(r, g, b))
                        .collect();
                }
                8 => profile.modes = words(value, 256)?,
                9 => {
                    let [width, height] = words(value, 2)?[..] else {
                        return Err(Malformed);
                    };
                    profile.cell = Some((width, height));
                }
                _ => {}
            }
        }
        Ok(profile)
    }
}

/// Everything a holder needs to start a program. Strings are the bytes the
/// system takes, which need not be UTF-8.
#[derive(Debug, Clone)]
pub struct Launch {
    pub session: HeldId,
    pub secret: Secret,
    /// The program and its arguments, the first one an absolute path. None
    /// for the login shell of an [`account`](Self::account).
    pub argv: Vec<Vec<u8>>,
    /// The program's `argv[0]` when it differs, as for a login shell.
    pub arg0: Option<Vec<u8>>,
    /// Empty for the home folder of an [`account`](Self::account).
    pub cwd: Vec<u8>,
    /// Fills in what the app cannot know of another machine: the login shell,
    /// the home folder, and the environment the holder was started with.
    pub account: bool,
    /// The program's environment, over the account's. The holder adds only
    /// the session's name.
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    pub size: TerminalSize,
    /// The folder of the socket. Empty for the system's own folder.
    pub folder: Vec<u8>,
    pub profile: Profile,
    /// Shown when the app lists sessions it did not start in this run.
    pub full_access: bool,
    /// Bytes of scrollback to keep, at most [`MAX_HISTORY`](Self::MAX_HISTORY).
    pub history: u32,
    /// The app's own words about the session, at most
    /// [`MAX_NOTE`](Self::MAX_NOTE). The holder tells them to whoever proved
    /// the secret, and writes them nowhere.
    pub note: Vec<u8>,
}

impl Launch {
    /// What a holder keeps unless a setting says otherwise.
    pub const HISTORY: u32 = 1024 * 1024;
    pub const MAX_HISTORY: u32 = 8 * 1024 * 1024;

    pub const MAX_NOTE: usize = 4096;

    /// The largest launch a holder reads, mostly environment.
    pub const MAX: usize = 1024 * 1024;

    /// A 32-bit length and the fields.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer::default();
        out.put(1, self.session.as_bytes())
            .put(2, self.secret.as_bytes())
            .put(4, &self.cwd)
            .put(6, &size_bytes(self.size))
            .put(7, &self.folder)
            .put(8, &self.profile.encode())
            .put(9, &[u8::from(self.full_access)])
            .put(11, &self.history.to_be_bytes())
            .put(12, &self.note)
            .put(13, &[u8::from(self.account)])
            .put_some(10, self.arg0.as_deref());
        for arg in &self.argv {
            out.put(3, arg);
        }
        for (name, value) in &self.env {
            let mut pair = Vec::with_capacity(name.len() + value.len() + 1);
            pair.extend_from_slice(name);
            pair.push(b'=');
            pair.extend_from_slice(value);
            out.put(5, &pair);
        }
        let fields = out.finish();
        let len = u32::try_from(fields.len()).unwrap_or(u32::MAX);
        [&len.to_be_bytes()[..], &fields].concat()
    }

    /// Reads the fields after the length.
    pub fn decode(bytes: &[u8]) -> Result<Self, Malformed> {
        if bytes.len() > Self::MAX {
            return Err(Malformed);
        }
        let (mut session, mut secret, mut cwd, mut size) = (None, None, None, None);
        let (mut argv, mut env, mut folder) = (Vec::new(), Vec::new(), Vec::new());
        let (mut profile, mut full_access, mut own_name) = (Profile::default(), false, None);
        let (mut history, mut note, mut account) = (Self::HISTORY, Vec::new(), false);
        // The system would cut a string at a NUL and run something else.
        let string = |value: &[u8]| {
            if value.contains(&0) {
                Err(Malformed)
            } else {
                Ok(value.to_vec())
            }
        };
        for field in Reader(bytes) {
            let (tag, value) = field?;
            match tag {
                1 => session = Some(HeldId::from_bytes(array(value)?)),
                2 => secret = Some(Secret::from_bytes(array(value)?)),
                3 => argv.push(string(value)?),
                4 => cwd = Some(string(value)?),
                5 => {
                    let value = string(value)?;
                    let at = value.iter().position(|&b| b == b'=').ok_or(Malformed)?;
                    if at == 0 {
                        return Err(Malformed);
                    }
                    env.push((value[..at].to_vec(), value[at + 1..].to_vec()));
                }
                6 => size = Some(size_of(value)?),
                7 => folder = string(value)?,
                8 => profile = Profile::decode(value)?,
                9 => full_access = bool_of(value)?,
                10 => own_name = Some(string(value)?),
                11 => history = u32_of(value)?.min(Self::MAX_HISTORY),
                12 if value.len() > Self::MAX_NOTE => return Err(Malformed),
                12 => note = value.to_vec(),
                13 => account = bool_of(value)?,
                _ => {}
            }
        }
        let cwd = cwd.ok_or(Malformed)?;
        if argv.first().map_or(!account, Vec::is_empty) || cwd.is_empty() && !account {
            return Err(Malformed);
        }
        Ok(Self {
            session: session.ok_or(Malformed)?,
            secret: secret.ok_or(Malformed)?,
            argv,
            arg0: own_name,
            cwd,
            account,
            env,
            size: size.ok_or(Malformed)?,
            folder,
            profile,
            full_access,
            history,
            note,
        })
    }
}

pub(super) fn size_bytes(size: TerminalSize) -> [u8; 4] {
    let ([a, b], [c, d]) = (size.cols().to_be_bytes(), size.rows().to_be_bytes());
    [a, b, c, d]
}

pub(super) fn size_of(bytes: &[u8]) -> Result<TerminalSize, Malformed> {
    let [a, b, c, d] = array(bytes)?;
    TerminalSize::new(u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])).map_err(|_| Malformed)
}

/// The holder's one answer on its standard output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Launched {
    /// It listens at this path.
    Ready { pid: u32, socket: Vec<u8> },
    /// It did not start, and nothing ran.
    Refused(String),
}

impl Launched {
    pub const MAX: usize = 4096;

    /// A 32-bit length and the fields.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Writer::default();
        match self {
            Self::Ready { pid, socket } => {
                out.put(1, &pid.to_be_bytes()).put(2, socket);
            }
            Self::Refused(reason) => {
                out.put(3, reason.as_bytes());
            }
        }
        let fields = out.finish();
        let len = u32::try_from(fields.len()).unwrap_or(u32::MAX);
        [&len.to_be_bytes()[..], &fields].concat()
    }

    /// Reads the fields after the length.
    pub fn decode(bytes: &[u8]) -> Result<Self, Malformed> {
        if bytes.len() > Self::MAX {
            return Err(Malformed);
        }
        let (mut pid, mut socket) = (None, None);
        for field in Reader(bytes) {
            let (tag, value) = field?;
            match tag {
                1 => pid = Some(u32_of(value)?),
                2 => socket = Some(value.to_vec()),
                3 => return Ok(Self::Refused(text_of(value, 1024)?)),
                _ => {}
            }
        }
        Ok(Self::Ready {
            pid: pid.ok_or(Malformed)?,
            socket: socket.ok_or(Malformed)?,
        })
    }
}
