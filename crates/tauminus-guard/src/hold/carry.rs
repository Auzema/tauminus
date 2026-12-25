// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a holder gives to the release that takes its place.
//!
//! A holder of one release writes this and a holder of a later one reads it,
//! so parts and fields are only ever added. A reader leaves alone what it
//! does not know. What it must know to go on is named in [`State::needs`].

use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tauminus_domain::TerminalSize;
use tauminus_domain::hold::{HeldId, Secret};

use super::place::Record;
use super::stream::OutputState;
use crate::sys;

/// The most that is read: the largest screen and scrollback, and all input.
pub(super) const MOST: usize = 64 * 1024 * 1024;
/// What [`State::needs`] may name so far.
const KNOWN: [&str; 0] = [];

/// Named pieces, in any order.
#[derive(Debug, Default)]
pub(super) struct Parts(Vec<(String, Vec<u8>)>);

impl Parts {
    pub(super) fn put(&mut self, name: &str, bytes: Vec<u8>) {
        self.0.push((name.into(), bytes));
    }

    pub(super) fn put_json(&mut self, name: &str, value: &impl Serialize) -> Option<()> {
        self.put(name, serde_json::to_vec(value).ok()?);
        Some(())
    }

    pub(super) fn take(&mut self, name: &str) -> Option<Vec<u8>> {
        let index = self.0.iter().position(|(known, _)| known == name)?;
        Some(self.0.swap_remove(index).1)
    }

    pub(super) fn json<T: DeserializeOwned>(&mut self, name: &str) -> Option<T> {
        serde_json::from_slice(&self.take(name)?).ok()
    }

    pub(super) fn encode(&self) -> Vec<u8> {
        let size: usize = self.0.iter().map(|(n, b)| 9 + n.len() + b.len()).sum();
        let mut out = Vec::with_capacity(size);
        for (name, bytes) in &self.0 {
            out.push(u8::try_from(name.len()).unwrap_or(0));
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(&(bytes.len() as u64).to_be_bytes());
            out.extend_from_slice(bytes);
        }
        out
    }

    pub(super) fn decode(mut bytes: &[u8]) -> Option<Self> {
        let mut parts = Self::default();
        while let Some((&len, rest)) = bytes.split_first() {
            let (name, rest) = rest.split_at_checked(usize::from(len))?;
            let (size, rest) = rest.split_first_chunk::<8>()?;
            let size = usize::try_from(u64::from_be_bytes(*size)).ok()?;
            let (value, rest) = rest.split_at_checked(size)?;
            parts.put(std::str::from_utf8(name).ok()?, value.to_vec());
            bytes = rest;
        }
        Some(parts)
    }
}

/// Without this there is no session: who may connect, and what runs. It goes
/// with the descriptors, so it is there also when the rest is not.
#[derive(Serialize, Deserialize)]
pub(super) struct Core {
    session: String,
    folder: String,
    keys: [String; 2],
    pub(super) record: Record,
    note: String,
    /// The program.
    pub(super) program: u32,
    /// Its limit for core files.
    pub(super) dumps: u64,
    size: (u16, u16),
    /// Where its output ends.
    pub(super) end: u64,
    pub(super) history: usize,
    #[serde(default)]
    controller: Option<String>,
    /// For each device, the last input the program's terminal took.
    #[serde(default)]
    done: Vec<(String, u64)>,
}

/// [`Core`] as the holder uses it.
pub(super) struct Session {
    pub(super) id: HeldId,
    pub(super) folder: PathBuf,
    pub(super) keys: (Secret, Secret),
    pub(super) note: Vec<u8>,
    pub(super) size: TerminalSize,
    pub(super) controller: Option<[u8; 16]>,
    pub(super) done: Vec<([u8; 16], u64)>,
}

impl Core {
    pub(super) fn new(
        session: &Session,
        record: Record,
        (program, dumps): (u32, u64),
        (end, history): (u64, usize),
    ) -> Self {
        use std::os::unix::ffi::OsStrExt as _;
        let key = |key: &Secret| sys::hex(key.as_bytes());
        Self {
            session: session.id.to_string(),
            folder: sys::hex(session.folder.as_os_str().as_bytes()),
            keys: [key(&session.keys.0), key(&session.keys.1)],
            record,
            note: sys::hex(&session.note),
            program,
            dumps,
            size: (session.size.cols(), session.size.rows()),
            end,
            history,
            controller: session.controller.map(name),
            done: session.done.iter().map(|&(d, n)| (name(d), n)).collect(),
        }
    }

    pub(super) fn session(&self) -> Option<Session> {
        use std::os::unix::ffi::OsStringExt as _;
        let key = |text: &str| Some(Secret::from_bytes(unhex(text)?.try_into().ok()?));
        Some(Session {
            id: self.session.parse().ok()?,
            folder: std::ffi::OsString::from_vec(unhex(&self.folder)?).into(),
            keys: (key(&self.keys[0])?, key(&self.keys[1])?),
            note: unhex(&self.note)?,
            size: TerminalSize::new(self.size.0, self.size.1).ok()?,
            controller: self.controller.as_deref().and_then(device),
            done: self
                .done
                .iter()
                .filter_map(|(name, done)| Some((device(name)?, *done)))
                .collect(),
        })
    }
}

/// The numbers of everything else. The bytes are parts of their own.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct State {
    /// What a reader must know. One that does not refuses the whole.
    #[serde(default)]
    pub(super) needs: Vec<String>,
    pub(super) output: OutputState,
    pub(super) input: InputState,
    /// A size the program does not have yet.
    #[serde(default)]
    pub(super) size: Option<(u16, u16)>,
}

impl State {
    pub(super) fn is_known(&self) -> bool {
        self.needs.iter().all(|need| KNOWN.contains(&need.as_str()))
    }
}

/// The keys on their way to the program. Their bytes are one after another in
/// the part `input`.
#[derive(Debug, Default, Serialize, Deserialize)]
pub(super) struct InputState {
    /// How long the one being written is, and how much of it is.
    pub(super) current: usize,
    pub(super) written: usize,
    /// Whose it is. A reply of the terminal is nobody's.
    #[serde(default)]
    pub(super) from: Option<InputId>,
    #[serde(default)]
    pub(super) replies: String,
    #[serde(default)]
    pub(super) queue: Vec<QueuedState>,
    #[serde(default)]
    pub(super) senders: Vec<SenderState>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct InputId {
    pub(super) device: String,
    pub(super) number: u64,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct QueuedState {
    #[serde(flatten)]
    pub(super) id: InputId,
    pub(super) len: usize,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct SenderState {
    pub(super) device: String,
    /// The last input that came, and the last the program's terminal took.
    pub(super) taken: u64,
    pub(super) done: u64,
    /// What waits, in bytes.
    pub(super) queued: usize,
}

impl InputId {
    pub(super) fn new((device, number): ([u8; 16], u64)) -> Self {
        Self {
            device: name(device),
            number,
        }
    }

    pub(super) fn read(&self) -> Option<([u8; 16], u64)> {
        Some((device(&self.device)?, self.number))
    }
}

pub(super) fn name(device: [u8; 16]) -> String {
    sys::hex(&device)
}

pub(super) fn device(name: &str) -> Option<[u8; 16]> {
    unhex(name)?.try_into().ok()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    let digit = |b: u8| char::from(b).to_digit(16);
    let byte = |&[a, b]: &[u8; 2]| u8::try_from(digit(a)? * 16 + digit(b)?).ok();
    rest.is_empty()
        .then(|| pairs.iter().map(byte).collect())
        .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_come_back_and_a_cut_is_noticed() {
        let mut parts = Parts::default();
        parts.put("a", vec![1, 2, 3]);
        parts.put("empty", Vec::new());
        parts.put_json("later", &vec![7]).unwrap();
        let bytes = parts.encode();
        let mut back = Parts::decode(&bytes).unwrap();
        assert_eq!(back.json("later"), Some(vec![7]));
        assert_eq!(back.take("a"), Some(vec![1, 2, 3]));
        assert_eq!(back.take("a"), None);
        assert_eq!(back.take("empty"), Some(Vec::new()));
        for cut in 1..bytes.len() {
            let whole = Parts::decode(&bytes[..cut]).is_some();
            // Only between two parts it looks whole, with one missing.
            assert_eq!(whole, [13, 27].contains(&cut), "{cut}");
        }
        assert!(Parts::decode(&[1, b'a', 255, 255, 255, 255, 255, 255, 255, 255]).is_none());
    }

    #[test]
    fn hex_is_read_strictly() {
        assert_eq!(unhex("00fF"), Some(vec![0, 255]));
        assert_eq!(unhex(""), Some(Vec::new()));
        for bad in ["0", "0g", "+1", "\u{e9}"] {
            assert_eq!(unhex(bad), None, "{bad}");
        }
        assert_eq!(device("00"), None);
    }
}
