// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the guard broker and the helper install need from the outside.

use std::fmt;
use std::sync::Arc;

use sha2::{Digest, Sha256};
use tauminus_domain::{HostId, OsFamily};

use super::core::{Expected, Snapshot};
use crate::ports::{
    BoxFuture, ExecError, ExecOutput, ExecRequest, FsError, ProjectFs, QueueFence, TerminalStream,
};

/// The largest helper a host gets (ADR 0045, "Where the helper comes from").
pub const MAX_HELPER_BYTES: usize = 3 << 20;

/// A host's operating system and architecture, as the helper is built for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    LinuxX86_64,
    LinuxAarch64,
    MacX86_64,
    MacAarch64,
}

impl Target {
    /// The target for `uname -s` and `uname -m`, `None` for any other. O(1).
    #[must_use]
    pub fn from_uname(system: &str, machine: &str) -> Option<Self> {
        match (system, machine) {
            ("Linux", "x86_64" | "amd64") => Some(Self::LinuxX86_64),
            ("Linux", "aarch64" | "arm64") => Some(Self::LinuxAarch64),
            ("Darwin", "x86_64") => Some(Self::MacX86_64),
            ("Darwin", "arm64" | "aarch64") => Some(Self::MacAarch64),
            _ => None,
        }
    }

    /// The Rust target triple of the helper build.
    #[must_use]
    pub const fn triple(self) -> &'static str {
        match self {
            Self::LinuxX86_64 => "x86_64-unknown-linux-musl",
            Self::LinuxAarch64 => "aarch64-unknown-linux-musl",
            Self::MacX86_64 => "x86_64-apple-darwin",
            Self::MacAarch64 => "aarch64-apple-darwin",
        }
    }

    /// `std::env::consts::OS` of the helper, which its `hello` reports.
    #[must_use]
    pub const fn os(self) -> &'static str {
        match self {
            Self::LinuxX86_64 | Self::LinuxAarch64 => "linux",
            Self::MacX86_64 | Self::MacAarch64 => "macos",
        }
    }

    /// `std::env::consts::ARCH` of the helper, which its `hello` reports.
    #[must_use]
    pub const fn arch(self) -> &'static str {
        match self {
            Self::LinuxX86_64 | Self::MacX86_64 => "x86_64",
            Self::LinuxAarch64 | Self::MacAarch64 => "aarch64",
        }
    }
}

/// The helper this app ships for one target: its bytes and their SHA-256.
/// The digest is taken here, from the bytes that will be written, so the
/// checksum is of what this app holds and never of anything the host says.
#[derive(Clone)]
pub struct Bundled {
    version: String,
    bytes: Arc<[u8]>,
    sha256: String,
}

impl fmt::Debug for Bundled {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Bundled")
            .field("version", &self.version)
            .field("len", &self.bytes.len())
            .field("sha256", &self.sha256)
            .finish()
    }
}

/// Why bytes are not a helper this app may upload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundleError {
    Empty,
    /// Over [`MAX_HELPER_BYTES`].
    TooLarge,
}

impl Bundled {
    /// O(n) for the digest.
    ///
    /// # Errors
    /// [`BundleError`] for no bytes or more than [`MAX_HELPER_BYTES`].
    pub fn new(version: &str, bytes: Vec<u8>) -> Result<Self, BundleError> {
        if bytes.is_empty() {
            return Err(BundleError::Empty);
        }
        if bytes.len() > MAX_HELPER_BYTES {
            return Err(BundleError::TooLarge);
        }
        Ok(Self {
            version: version.to_owned(),
            sha256: hex(&Sha256::digest(&bytes)),
            bytes: bytes.into(),
        })
    }

    #[must_use]
    pub fn version(&self) -> &str {
        &self.version
    }

    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    #[must_use]
    pub fn sha256(&self) -> &str {
        &self.sha256
    }
}

/// Lower-case hex of `bytes`. O(n).
#[must_use]
pub fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Where the helper binaries come from: the app bundle in production, a fixed
/// set in tests. Reading it never touches a host.
pub trait HelperSource: Send + Sync + 'static {
    /// The helper for `target`, `None` when this build has none (no cross
    /// build was bundled) or it could not be read. Async because the bytes are
    /// read from disk, and that must not hold a worker.
    fn helper(&self, target: Target) -> BoxFuture<'_, Option<Bundled>>;
}

/// Why a broker channel could not be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenError {
    /// The host's link is not up.
    NoLink,
    /// No verified helper of this app's version and protocol is on the host.
    NoHelper,
    /// A helper file is there and cannot be used: it is not this app's version
    /// or protocol, or it is not one the account may run.
    Unusable,
    /// The channel, or the look at the helper, failed now and may not later,
    /// with a fixed reason: the caller tries again after a wait.
    Failed(&'static str),
}

/// An open broker channel and the socket path it was asked to bind.
#[derive(Debug)]
pub struct Opened {
    pub stream: TerminalStream,
    /// The absolute path passed as `--socket`: `bound` must name it.
    pub socket: String,
}

/// Opens the exec channel of a broker: the verified helper's
/// `broker --socket <path>` on one channel with no PTY, stdin left open. The
/// adapter checks the helper again right before it runs it (ADR 0045,
/// "Installing and checking the version") and computes the socket path.
pub trait BrokerTransport: Send + Sync + 'static {
    fn open<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Opened, OpenError>>;
}

/// Why a policy could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyError {
    /// The host is not in the saved hosts: it was removed.
    NoSuchHost,
    Unavailable,
}

/// The host's effective guard policy as it is now (ADR 0006), cut to what one
/// `policy` frame carries.
pub trait PolicySource: Send + Sync + 'static {
    fn snapshot<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Snapshot, PolicyError>>;
}

/// What the helper on `host` must be for a broker to be accepted, from the
/// host's target and the bundled helper for it.
pub trait ExpectedHelper: Send + Sync + 'static {
    fn expected<'a>(
        &'a self,
        host: &'a HostId,
    ) -> BoxFuture<'a, Result<Expected, super::Unavailable>>;
}

/// The expected helper for a target, from a bundled one. O(1).
#[must_use]
pub fn expected(target: Target, bundled: &Bundled) -> Expected {
    Expected {
        version: bundled.version().to_owned(),
        protocol: tauminus_domain::agent_journal::HELPER_PROTOCOL,
        sha256: bundled.sha256().to_owned(),
        os: target.os().to_owned(),
        arch: target.arch().to_owned(),
        // The transport knows the socket it asks for, and fills this in.
        socket: String::new(),
    }
}

/// What the user's yes recorded (ADR 0042, "guard helper records"): written
/// before the first byte reaches the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsentRecord {
    /// Unique per install.
    pub id: String,
    pub host: HostId,
    /// The effective account, `id -u`.
    pub account: String,
    pub version: String,
    /// The SHA-256 of the bundled helper, lower-case hex.
    pub sha256: String,
    pub path: String,
    /// The steps the dialog showed.
    pub steps: Vec<String>,
    /// SHA-256 of the steps, joined by newlines.
    pub steps_digest: String,
    pub started_ms: u64,
}

/// How an install ended, as the record keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    Succeeded,
    Failed,
}

/// Why a record could not be written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordError;

/// One open, authorized connection of a saved host, held for one look at the
/// host or one install. Everything the install reads, writes and runs goes
/// over this connection: a host whose saved address changes meanwhile never
/// gets a step meant for the one the user agreed to.
pub trait InstallLink: Send + Sync {
    /// The login binding the connection was authorized for
    /// (`preflight::login_binding`).
    fn binding(&self) -> &str;
    /// `user@host:port` of the login the connection was made for, to name
    /// where a manual step applies. No secret is in it.
    fn endpoint(&self) -> &str;
    /// `user@host:port` of each jump host the connection went through, in
    /// order; empty for a direct one.
    fn via(&self) -> &[String];
    /// The family of the system at the other end.
    fn family(&self) -> OsFamily;
    /// Whether the SSH connection is still up. A step that failed on an open
    /// connection (a timeout, a refused or busy channel, an SFTP error) says
    /// nothing about the link.
    fn is_open(&self) -> bool;
    /// Runs a command that reads the host over this connection.
    fn run(&self, request: ExecRequest) -> BoxFuture<'_, Result<ExecOutput, ExecError>>;
    /// Runs a command that changes the host, or runs a file the install put
    /// there, over this connection: the exec is queued under `fence`
    /// ([`crate::ports::enqueue`]), and [`ExecError::ScopeChanged`] with nothing
    /// started when the fence withholds it.
    fn run_fenced(
        &self,
        request: ExecRequest,
        fence: Arc<dyn QueueFence>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>>;
    /// A file session over this connection. Every request of it that changes
    /// the host is sent under `fence` ([`crate::ports::submit`]), except the
    /// removal of its own staged file after a failure.
    fn files(
        &self,
        fence: Arc<dyn QueueFence>,
    ) -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, FsError>>;
    /// The account's home folder, absolute, as this connection's SFTP server
    /// resolves it.
    fn home(&self) -> BoxFuture<'_, Result<String, FsError>>;
}

/// Gives the open connection of a saved host. It never logs in and never
/// prompts: an install cannot start a connection by itself.
pub trait InstallLinks: Send + Sync + 'static {
    /// [`super::Unavailable::NoLink`] when the host has no open, authorized
    /// connection; [`super::Unavailable::Unchecked`] when it has one but a
    /// read made while taking it (the system family over SFTP) failed or
    /// stalled, for Check again over the same connection.
    fn link<'a>(
        &'a self,
        host: &'a HostId,
    ) -> BoxFuture<'a, Result<Arc<dyn InstallLink>, super::Unavailable>>;
    /// The login a link to `host` is made under now, resolved without
    /// connecting: the one a status read now would name. `None` when the host
    /// does not resolve to a login.
    fn login<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Option<super::CheckedLogin>>;
}

/// A home that cannot run the helper, as an install observed it: bound to the
/// login, the account, the version and the path it was tested with, so a host
/// retargeted to another login, or a different account, version or path, is
/// tested again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unsupported {
    /// The login binding the install ran under (`preflight::login_binding`).
    pub binding: String,
    pub account: String,
    pub version: String,
    pub path: String,
}

/// Where installs are recorded. A write that fails is an `Err`, and an
/// install whose first write fails never starts.
pub trait GuardRecords: Send + Sync + 'static {
    /// Writes the consent. Nothing reaches the host before it returns `Ok`.
    fn begin(&self, record: ConsentRecord) -> BoxFuture<'_, Result<(), RecordError>>;
    /// Marks the install `id` of `host` ended.
    fn finish<'a>(
        &'a self,
        host: &'a HostId,
        id: &'a str,
        outcome: RunOutcome,
    ) -> BoxFuture<'a, Result<(), RecordError>>;
    /// Keeps that `host` could not run the helper (a `noexec` home), replacing
    /// what was kept.
    fn mark_unsupported<'a>(
        &'a self,
        host: &'a HostId,
        mark: Unsupported,
    ) -> BoxFuture<'a, Result<(), RecordError>>;
    /// What was kept about `host`, `None` when nothing or when it cannot be read.
    fn unsupported<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Option<Unsupported>>;
    /// Forgets it: an install worked.
    fn clear_unsupported<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<(), RecordError>>;
}
