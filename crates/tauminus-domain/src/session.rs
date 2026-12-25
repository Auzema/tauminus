// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::hosts::{HostId, IdentityId};
use crate::ssh::Endpoint;
use std::fmt;
use std::path::PathBuf;

/// Identifies one terminal session, in this run of the app and in any other.
///
/// Ids are random and never reused, so a saved workspace can name its
/// sessions: an id from an earlier run finds that session or none, and a
/// late message for a closed session cannot reach a newer one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionId(u128);

impl SessionId {
    /// Hex digits of an id as text.
    const DIGITS: usize = 32;

    pub const fn new(raw: u128) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u128 {
        self.0
    }

    /// Reads the text [`Self::hex`] writes, and nothing else: one session
    /// has one spelling.
    pub fn parse(text: &str) -> Option<Self> {
        let canonical = text.len() == Self::DIGITS
            && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        canonical
            .then(|| u128::from_str_radix(text, 16).ok())
            .flatten()
            .map(Self)
    }

    /// 32 lowercase hex digits.
    pub fn hex(self) -> String {
        format!("{:032x}", self.0)
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "session-{:032x}", self.0)
    }
}

/// Which transport carries a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SessionKind {
    Local,
    Ssh,
    Telnet,
    Serial,
    Mosh,
}

/// Facts about a session that policies need, independent of its transport.
/// Recording reads this; the pump does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionMeta {
    pub kind: SessionKind,
    /// The saved host the session logs in to, when it was opened from one:
    /// what may be typed into it from the vault depends on it.
    pub host: Option<SavedHost>,
    /// The saved host it was opened from where the app logs in to none, as
    /// over Telnet. It names the host only: the vault types nothing for it.
    pub opened_from: Option<HostId>,
    /// Bytes reach the pump as the host sent them, and go back so: a file
    /// transfer can run over it (ADR 0025). SSH on a UTF-8 host; not Mosh,
    /// whose client draws a screen, nor Telnet, or a host whose
    /// character set is decoded on the way.
    pub transfers: bool,
    /// The session runs an agent CLI: no password fill, no agent forwarding
    /// and no vault secret go to it (spec 27-R8, ADR 0038).
    pub agent: bool,
    /// A serial line under XON/XOFF flow control. The device can pause it
    /// with nothing queued, and bytes taken then wait in the driver for
    /// whatever prompt shows at XON, so no automatic input goes to it.
    pub software_flow: bool,
}

/// A saved host as a session opened from it logged in: its id, the vault
/// identity, and the user and address. The host may be edited while the
/// session stays open; these say what the session is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedHost {
    pub id: HostId,
    pub identity: Option<IdentityId>,
    pub login: Endpoint,
}

impl SessionMeta {
    pub const fn local() -> Self {
        Self {
            kind: SessionKind::Local,
            host: None,
            opened_from: None,
            transfers: false,
            agent: false,
            software_flow: false,
        }
    }

    /// The saved host it was opened from, whether or not the app logged in.
    pub fn saved_host(&self) -> Option<&HostId> {
        self.host
            .as_ref()
            .map(|host| &host.id)
            .or(self.opened_from.as_ref())
    }

    /// A session of `kind` that is not a saved host's.
    pub const fn of(kind: SessionKind) -> Self {
        Self {
            kind,
            host: None,
            opened_from: None,
            transfers: false,
            agent: false,
            software_flow: false,
        }
    }
}

/// What to run for a local terminal session.
///
/// `program: None` means the user's login shell, which the PTY adapter resolves
/// per platform.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct LocalShell {
    pub program: Option<String>,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// Set on top of what the app inherited, as `mosh-client` needs its
    /// session key in `MOSH_KEY`.
    pub env: Vec<(String, String)>,
    /// Sets the shell up to mark its prompts and commands (OSC 133) and
    /// report its folder (OSC 7), where the launcher knows how. Only a
    /// terminal the user types in asks for it: an agent or a transport
    /// client never does.
    pub integration: bool,
    /// A terminal the user types in, with Shell integration on or off: the
    /// passive observer may read what runs in front of its shell (ADR 0051).
    /// An agent or a transport client is never typed in.
    pub typed: bool,
}

impl fmt::Debug for LocalShell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Values can be secrets, as Mosh's session key: names only.
        let names: Vec<&str> = self.env.iter().map(|(name, _)| name.as_str()).collect();
        f.debug_struct("LocalShell")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("cwd", &self.cwd)
            .field("env", &names)
            .field("integration", &self.integration)
            .field("typed", &self.typed)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_id_display_is_stable_for_logs() {
        assert_eq!(
            SessionId::new(42).to_string(),
            "session-0000000000000000000000000000002a"
        );
    }

    #[test]
    fn session_id_text_round_trips_and_has_one_spelling() {
        for raw in [0, 42, u128::MAX] {
            let id = SessionId::new(raw);
            assert_eq!(SessionId::parse(&id.hex()), Some(id));
        }
        let hex = SessionId::new(0xabc).hex();
        for other in [
            "",
            "7",
            "+0000000000000000000000000000abc",
            &hex.to_uppercase(),
            &hex[1..],
            &format!("0{hex}"),
        ] {
            assert_eq!(SessionId::parse(other), None, "{other:?}");
        }
    }

    #[test]
    fn default_local_shell_uses_login_shell() {
        let shell = LocalShell::default();
        assert_eq!(shell.program, None);
        assert_eq!(shell.args, Vec::<String>::new());
        assert_eq!(shell.cwd, None);
        assert!(!shell.integration);
    }
}
