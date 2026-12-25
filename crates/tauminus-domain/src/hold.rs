// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The protocol between a session holder and the app (ADR 0053).
//!
//! A holder is one small process per terminal session. It owns the PTY and
//! the program, so both outlive the app. The app connects over a private
//! socket, proves it knows the session's secret, and attaches. The same
//! frames travel over a local socket and over an SSH channel.
//!
//! Everything here is pure: bytes in, values out. Holders of different
//! releases stay alive side by side, and one may run for months, so `HELLO`,
//! `PROOF`, `INFO`, `KILL`, `EXIT`, `UPGRADE` and `UPGRADE_FAILED` never change,
//! unknown frame types and unknown fields are skipped, and the version number
//! moves only when the framing does. The tests hold the bytes of the first
//! release.

mod fields;
mod frame;
mod launch;
mod proof;

pub use fields::Malformed;
pub use frame::{
    Attach, Attached, Control, Decoder, Details, Exit, Frame, FrameError, Hello, Info, MAX_CHUNK,
    MAX_PAYLOAD, Resume, SessionState, Signal, StartFailure, Upgrade,
};
pub use launch::{Launch, Launched, Profile, Rgb};
pub use proof::{Greeting, Nonce, Role, Secret, Side};

use std::fmt;
use std::str::FromStr;

/// The oldest and newest framing this build speaks. The oldest stays 1: a
/// holder that speaks no other could not even be told to update.
pub const VERSIONS: (u16, u16) = (1, 1);

/// Named abilities a peer may have. A peer uses one only after the other side
/// listed it.
pub mod feature {
    /// The holder replaces its own program on `UPGRADE`.
    pub const UPGRADE: &str = "upgrade";
}

/// Holders one account may have on one machine.
pub const MAX_HOLDERS: usize = 128;
/// The longest socket path every supported system accepts.
pub const MAX_SOCKET_PATH: usize = 100;
/// The folder of a user's holders, after the home folder. A socket's path is
/// limited to about 100 bytes, so this is short where a longer one would be
/// more usual. A folder per machine follows on Linux, for homes that several
/// share.
pub const FOLDER: &str = ".tauminus/hold";

/// The rows above its screen that a user's terminal keeps, unless the setting
/// says something else. A restored cursor depends on it.
pub const SCROLLBACK: usize = 10_000;

/// Where a machine's id is written, the best first. An image that many
/// machines start from has an empty one, or the word `uninitialized`.
pub const MACHINE_IDS: [&str; 3] = [
    "/etc/machine-id",
    "/var/lib/dbus/machine-id",
    "/proc/sys/kernel/hostname",
];

/// The first of `ids` that tells one machine from another, else nothing.
pub fn machine_id(ids: impl IntoIterator<Item = Vec<u8>>) -> Vec<u8> {
    let says = |id: &Vec<u8>| !matches!(id.trim_ascii(), b"" | b"uninitialized");
    ids.into_iter().find(says).unwrap_or_default()
}

/// The name of a machine's folder below [`FOLDER`], from the machine's `id`:
/// a digest, since the id itself is private.
pub fn machine_folder(id: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    let digest = Sha256::new()
        .chain_update(b"tauminus hold ")
        .chain_update(id.trim_ascii())
        .finalize();
    digest[..4].iter().fold(String::new(), |mut name, byte| {
        let _ = fmt::Write::write_fmt(&mut name, format_args!("{byte:02x}"));
        name
    })
}

/// Bytes a client may have received without acknowledging them.
pub const WINDOW: u32 = 256 * 1024;
/// The least window a client may ask for.
pub const MIN_WINDOW: u32 = 16 * 1024;
/// The newest output a holder keeps, for a viewer that returns shortly.
pub const RING: usize = 512 * 1024;
/// Input waiting for the program to read it, by [`input_cost`]. A holder drops
/// a client that sends more, so this is fixed for all that speak framing 1.
pub const INPUT_QUEUE: usize = 1024 * 1024;

/// What an input of `len` bytes counts there: many small ones cost memory too.
#[must_use]
pub const fn input_cost(len: usize) -> usize {
    len + 64
}

/// Names one session for its whole life, on every machine and in every run of
/// the app: 128 random bits, chosen by the app before the holder starts.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct HeldId([u8; 16]);

impl HeldId {
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for HeldId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for HeldId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for HeldId {
    type Err = Malformed;

    /// Accepts exactly what `Display` writes, so a file name maps to one id.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let digits = text.as_bytes();
        if digits.len() != 32 {
            return Err(Malformed);
        }
        let mut bytes = [0; 16];
        for (byte, pair) in bytes.iter_mut().zip(digits.as_chunks::<2>().0) {
            let digit = |d: u8| match d {
                b'0'..=b'9' => Ok(d - b'0'),
                b'a'..=b'f' => Ok(d - b'a' + 10),
                _ => Err(Malformed),
            };
            *byte = digit(pair[0])? << 4 | digit(pair[1])?;
        }
        Ok(Self(bytes))
    }
}

#[cfg(test)]
mod tests;
