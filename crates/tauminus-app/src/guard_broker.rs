// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The install of the guard helper on a host (ADR 0045, ADR 0043; spec 25.7).
//!
//! The helper runs the agent status hook, the journal and supervised Codex.
//! [`HelperInstaller`] reports what the host has (`status`) and, only on the
//! user's yes, uploads the helper over SFTP (`install`).
//!
//! # State of one host
//!
//! ```text
//! no helper -> (user yes, consent recorded) installing -> installed
//! no helper | installed (older version) -> helper too old
//! installing --checksum differs--> no helper (partial removed, reported)
//! installing --cannot run--> unsupported (noexec), partial removed
//! Windows, other target, no bundled build -> unsupported
//! ```
//!
//! Inputs and what each does:
//!
//! | Event | Effect |
//! |---|---|
//! | user consent | the record is written, then the upload may start |
//! | upload done | read back and compared with the bundled SHA-256 |
//! | checksum mismatch | the partial file is removed, nothing is renamed, the user is told |
//!
//! # Invariants
//!
//! 1. Nothing is written to a host without a consent record, and nothing is
//!    written by a background path: only `HelperInstaller::install`, called for a
//!    click, writes (`install::Install`).
//! 2. A status read never writes: it reports what the host has and the install
//!    the user may confirm.

pub mod install;
pub mod ports;

#[cfg(test)]
mod tests;

pub use self::install::{
    CheckedLogin, CheckedStatus, HARDLINK, HelperInstaller, HelperStatus, InstallOffer,
    InstallOutcome, InstallRequest, InstallerDeps, Origin, classify_versions, parse_version,
    remove_command,
};
pub use self::ports::{
    Bundled, ConsentRecord, GuardRecords, HelperSource, InstallLink, InstallLinks,
    MAX_HELPER_BYTES, RecordError, RunOutcome, Target, Unsupported,
};

/// Why the guard helper is not usable on a host, with the action that cures it.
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
    /// dropped or timed out, or another I/O error. Nothing is known, so no
    /// install is offered until a later check reads the host.
    Unchecked,
}

/// What the user can do about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Install,
    Update,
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
        }
    }

    /// The sentence the helper status shows: why, in plain words.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NoLink => "The host is not connected.".to_owned(),
            Self::WindowsHost => {
                "The Windows helper supports supervised Codex on this computer only."
                    .to_owned()
            }
            Self::UnsupportedTarget => {
                "The guard helper is not built for this host's system."
                    .to_owned()
            }
            Self::NoExec => {
                "The guard helper cannot run on this host: its home folder does not allow running programs (noexec). A sudo-free install has nowhere else to go."
                    .to_owned()
            }
            Self::UnsafeFolder => {
                "The guard helper cannot be installed on this host: a folder on the way to it is a link, belongs to another account or is open to others."
                    .to_owned()
            }
            Self::PathNotPlain => {
                "The guard helper cannot be installed on this host: its home folder path has a space or a quote."
                    .to_owned()
            }
            Self::NoBundledHelper => {
                "This build of Tauminus does not include the guard helper for this host's system."
                    .to_owned()
            }
            Self::NotInstalled => {
                "The guard helper is not installed on this host."
                    .to_owned()
            }
            Self::TooOld { have, need } => format!(
                "This app needs guard helper {need}; the host has {have}. Update the helper."
            ),
            Self::CheckFailed => {
                "The guard helper on this host fails its check: the file at its path is not the helper this app expects. Tauminus never replaces it. Remove it by hand, then check again."
                    .to_owned()
            }
            Self::PublishUnsupported { extension } => format!(
                "The guard helper cannot be installed on this host: its SFTP server does not support {extension}, which puts the helper in place without replacing a file. OpenSSH 5.7 and later support it."
            ),
            Self::Unchecked => {
                "The guard helper on this host could not be checked. Check again."
                    .to_owned()
            }
        }
    }

    /// The action that cures it, if the user has one.
    #[must_use]
    pub const fn action(&self) -> Option<Action> {
        match self {
            Self::NotInstalled => Some(Action::Install),
            Self::TooOld { .. } => Some(Action::Update),
            _ => None,
        }
    }
}
