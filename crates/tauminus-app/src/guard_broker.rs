// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The guard broker of a guarded host and the install of its helper
//! (ADR 0045, ADR 0043, ADR 0038; spec 27-R4, 27-R5, 4.5-R6, 25.7).
//!
//! # What is here
//!
//! - [`GuardBroker`] runs one exec channel per guarded host, holds the helper's
//!   broker on it, writes the policy snapshot and heartbeats, writes a new
//!   snapshot when the policy revision changes (which ends every held call),
//!   and turns the broker's `held` frames into a stream of [`Approval`]s for
//!   the view. A reply carries the request id and the revision.
//! - The broker submits each proposed decision and each offline denial batch
//!   to the shared sealed writer. The helper waits for the durable receipt
//!   before allowing a call. Only its subsequent socket-delivery confirmation
//!   can settle an approval in the view. Replay cursors and denial rows are
//!   committed together before the desktop acknowledges a spool batch.
//! - [`HelperInstaller`] reports what the host has (`status`) and, only on the
//!   user's yes, uploads the helper over SFTP (`install`).
//!
//! # State of one host
//!
//! ```text
//! helper:   no helper -> (user yes, consent recorded) installing -> installed
//!           no helper | installed (older version) -> helper too old
//!           installing --checksum differs--> no helper (partial removed, reported)
//!           installing --cannot run--> unsupported (noexec), partial removed
//!           Windows, other target, no bundled build -> unsupported
//! broker:   none -> starting -> live -> channel closed -> (backoff) -> starting
//!           live --policy revision up--> live (held calls denied)
//!           starting | live --helper mismatch, folder-unsafe--> needs attention
//!           any --stop | host removed | newer link incarnation--> none
//! ```
//!
//! Inputs and what each does:
//!
//! | Event | Effect |
//! |---|---|
//! | user consent | the record is written, then the upload may start |
//! | upload done | read back and compared with the bundled SHA-256 |
//! | checksum mismatch | the partial file is removed, nothing is renamed, the user is told |
//! | helper replaced on the host | the helper reports its own SHA-256 in `hello`; one that differs from the bundled digest closes the run. The helper vouches for itself, so this catches a stale or wrong file and not a hostile one: the trust root is the account |
//! | link up | `start(host, incarnation)` opens a channel |
//! | link down | the channel ends; every held call is withdrawn, the table is empty |
//! | host removed, restored under the same id | the older incarnation is a no-op; the newer one replaces the run |
//! | guard turned on or off | a policy with `active` set accordingly, at the next revision |
//! | policy revision | a `policy` frame; held calls are withdrawn first |
//! | reply | written only if its id and revision match a held call of this run |
//! | heartbeat timeout | no frame in 15 s closes the run |
//!
//! # Invariants
//!
//! 1. A held approval is never honoured after a policy change or a channel
//!    close (`core::Core`, invariants 1 to 3).
//! 2. A reply is applied only if its id and revision match. An id names a run
//!    (`ApprovalId`), and a run number is never reused.
//! 3. A decision never survives a reconnect: a new channel starts with an empty
//!    table, the first policy and no registered agent, and nothing is replayed.
//! 4. Nothing is written to a host without a consent record, and nothing is
//!    written by a background path: only `HelperInstaller::install`, called for a
//!    click, writes (`install::Install`).
//! 5. The check is fail-closed: a host with no live broker is
//!    [`Availability::Unavailable`], and a run that ends at any step denies.
//! 6. Registries are keyed by the link incarnation of `HostLinks`: a smaller
//!    number is a no-op, a larger one replaces the run, and a task's end clears
//!    its entry only if it still is the entry's task (`hub::TaskEnd`).
//!
//! # Concurrency
//!
//! One std mutex ([`hub::Hub`]) guards the slots, the delivered approvals and
//! the subscribers. Nothing is awaited under it and nothing is spawned under
//! it: a task is reserved under the lock, spawned after it, and its abort handle
//! is attached under the lock again if the reservation is still current.
//! Items a replaced run produced are dropped under the same lock before they
//! are applied (`Hub::deliver` checks the slot's task and run).
//!
//! # What `M6-06` and `M6-07` use
//!
//! - [`GuardBroker::availability`] answers "is a verified helper and a live
//!   broker available for this guarded host". `Live` carries the run, the socket
//!   and the spool path the hook is written with (`--socket`, `--spool`).
//!   Anything else denies the launch with its reason.
//! - [`GuardBroker::start`] opens the channel for a link incarnation;
//!   [`GuardBroker::stop`] ends it when the last agent ended or the host was
//!   deleted (`None` as the incarnation ends whatever is there). A host that
//!   is deleted also ends its own task at the next change of the saved hosts,
//!   but a caller that knows it should stop it.
//! - [`GuardBroker::register`] and [`GuardBroker::unregister`] put an agent
//!   key with the broker before its launch and after its end.
//! - [`GuardBroker::subscribe`] is the stream of approvals;
//!   [`GuardBroker::reply`] answers one.
//!
//! [`LaunchGuard`] is what the launch path calls: it asks for the broker
//! ([`LaunchGuard::admit`]), registers the agent after the start
//! ([`LaunchGuard::launched`]) and stops the broker with the last session
//! ([`LaunchGuard::session_ended`]). It admits nothing until the launch plan
//! carries the hook (`M6-06`), so agents stay refused on a guarded host.

pub mod audit;
pub mod core;
pub mod held;
pub(crate) mod hub;
pub mod install;
pub mod launch;
pub mod ports;
mod run;
pub mod wire;

#[cfg(test)]
mod tests;

pub use self::core::{Approval, ApprovalId, Expected, Snapshot, Why};
pub use self::hub::{ApprovalEvent, ApprovalStream, Availability, BrokerState, LiveInfo};
pub use self::install::{
    CheckedLogin, CheckedStatus, HARDLINK, HelperInstaller, HelperStatus, InstallOffer,
    InstallOutcome, InstallRequest, InstallerDeps, Origin, classify_versions, parse_version,
    remove_command,
};
pub use self::launch::{Admission, LaunchGuard, LinkIncarnations};
pub use self::ports::{
    BrokerTransport, Bundled, ConsentRecord, ExpectedHelper, GuardRecords, HelperSource,
    InstallLink, InstallLinks, MAX_HELPER_BYTES, OpenError, Opened, PolicyError, PolicySource,
    RecordError, RunOutcome, Target, Unsupported,
};
pub use self::run::{
    GuardBroker, GuardDeps, RegisterError, ReplyError, STABLE_RUN, StartResult, backoff,
};

/// Why agents are unavailable on a guarded host, with the action that cures it.
/// Every message is fixed text: nothing the host said is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// The host's link is not up: nothing is asked of it.
    NoLink,
    /// No helper exists for Windows (ADR 0045, "Where the helper comes from").
    WindowsHost,
    /// An operating system or architecture the helper is not built for.
    UnsupportedTarget,
    /// The home folder is mounted `noexec`: the helper cannot run there.
    NoExec,
    /// A folder on the way to the helper is a link, another account's or open
    /// to others, so nothing under it could be trusted.
    UnsafeFolder,
    /// The home folder's path has a character a command line would need to
    /// quote.
    PathNotPlain,
    /// This build holds no helper for the host's target.
    NoBundledHelper,
    /// No helper of any version: **Install helper**.
    NotInstalled,
    /// Only an older version: **Update helper**. Versions are parsed numbers.
    TooOld { have: String, need: String },
    /// Something at the helper's path fails its check: the user removes it
    /// by hand. An install never replaces it.
    CheckFailed,
    /// The host's SFTP server does not have `extension`, which the helper is
    /// published with: no install is offered.
    PublishUnsupported { extension: &'static str },
    /// The host's files could not be read to say what it has: a link that
    /// dropped or timed out, or another I/O error. Nothing is known, so the
    /// broker tries again and offers no install.
    Unchecked,
    /// The broker is starting: the launch waits.
    Starting,
    /// The channel ended and is tried again.
    BrokerLost(&'static str),
    /// A retry cannot cure it: **Retry guard**.
    NeedsAttention(&'static str),
    /// The host's policy could not be read.
    NoPolicy,
}

/// What the user can do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
    Retry,
}

impl Unavailable {
    /// A fixed id of the reason, for a view to branch on.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::NoLink => "no-link",
            Self::WindowsHost => "windows-host",
            Self::UnsupportedTarget => "unsupported-target",
            Self::NoExec => "no-exec",
            Self::UnsafeFolder => "unsafe-folder",
            Self::PathNotPlain => "path-not-plain",
            Self::NoBundledHelper => "no-bundled-helper",
            Self::NotInstalled => "not-installed",
            Self::TooOld { .. } => "too-old",
            Self::CheckFailed => "check-failed",
            Self::PublishUnsupported { .. } => "publish-unsupported",
            Self::Unchecked => "unchecked",
            Self::Starting => "starting",
            Self::BrokerLost(_) => "broker-lost",
            Self::NeedsAttention(_) => "needs-attention",
            Self::NoPolicy => "no-policy",
        }
    }

    /// The sentence the launcher shows: why, in plain words.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NoLink => "The host is not connected.".to_owned(),
            Self::WindowsHost => {
                "Agents are unavailable on a guarded Windows host: the guard helper has no Windows build."
                    .to_owned()
            }
            Self::UnsupportedTarget => {
                "Agents are unavailable on this guarded host: the guard helper is not built for its system."
                    .to_owned()
            }
            Self::NoExec => {
                "Agents are unavailable on this guarded host: its home folder does not allow running programs (noexec). A sudo-free install has nowhere else to go."
                    .to_owned()
            }
            Self::UnsafeFolder => {
                "Agents are unavailable on this guarded host: a folder on the way to the helper is a link, belongs to another account or is open to others."
                    .to_owned()
            }
            Self::PathNotPlain => {
                "Agents are unavailable on this guarded host: its home folder path has a space or a quote."
                    .to_owned()
            }
            Self::NoBundledHelper => {
                "This build of Tauminus does not include the guard helper for this host's system."
                    .to_owned()
            }
            Self::NotInstalled => {
                "The guard helper is not installed on this host. Install it to use agents here."
                    .to_owned()
            }
            Self::TooOld { have, need } => format!(
                "This app needs guard helper {need}; the host has {have}. Update the helper to use agents here."
            ),
            Self::CheckFailed => {
                "The guard helper on this host fails its check: the file at its path is not the helper this app expects. Tauminus never replaces it. Remove it by hand, then check again."
                    .to_owned()
            }
            Self::PublishUnsupported { extension } => format!(
                "Agents are unavailable on this guarded host: its SFTP server does not support {extension}, which puts the helper in place without replacing a file. OpenSSH 5.7 and later support it."
            ),
            Self::Unchecked => {
                "The guard helper on this host could not be checked. Tauminus tries again."
                    .to_owned()
            }
            Self::Starting => "Starting the guard on this host.".to_owned(),
            Self::BrokerLost(why) => {
                format!("The guard on this host stopped ({why}). Tauminus is starting it again.")
            }
            Self::NeedsAttention(why) => {
                format!("The guard on this host needs attention ({why}). Retry the guard.")
            }
            Self::NoPolicy => "The guard policy of this host could not be read.".to_owned(),
        }
    }

    /// The action that cures it, if the user has one.
    #[must_use]
    pub const fn action(&self) -> Option<Action> {
        match self {
            Self::NotInstalled => Some(Action::Install),
            Self::TooOld { .. } => Some(Action::Update),
            Self::NeedsAttention(_) => Some(Action::Retry),
            _ => None,
        }
    }
}
