// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reporting what a guarded host has of the guard helper, and installing it
//! on the user's yes (ADR 0045, "Installing and checking the version", ADR 0043).
//!
//! Two parts:
//!
//! - [`Install`] is the install as a sequence of decisions with no I/O. The
//!   executor in [`HelperInstaller::install`] carries out each [`Step`] and
//!   reports what happened as an [`Event`], so every ordering of results is a
//!   function call, and the model in `tests/model.rs` runs all of them.
//! - [`HelperInstaller`] reads a host (`status`, read-only, safe in the
//!   background) and writes to it (`install`, only for a click).
//!
//! What the install holds to:
//!
//! 1. Nothing is written to the host until the consent record is stored. The
//!    record names the host, the version, the SHA-256 of the bundled helper, the
//!    account, the path and the steps shown. The steps shown are the ones the
//!    install takes, built by [`steps`] from the words and the constants the
//!    executor uses and the actions the file adapter says its staged write
//!    runs: each with its transport (SFTP or SSH exec), its request or command
//!    and path, and the case it runs in. They are in the offer's digest, so a
//!    change to them voids a confirmation.
//! 2. A background caller never writes: [`Install::new`] with
//!    [`Origin::Background`] ends at once.
//! 3. The file goes to `tauminus-guard.partial-<16 random hex>`, mode 0700 and
//!    created exclusively. It is read back and its SHA-256 compared with the
//!    bundled digest. A difference removes it and nothing is published.
//! 4. The verified partial is run once (`<partial> version`) before it is
//!    published: a home folder mounted `noexec` ends the install there, with
//!    nothing left on the host.
//! 5. The helper is published with `hardlink@openssh.com`, one `link(2)`
//!    that the server refuses while anything is at the target, so a file that
//!    arrives at any moment before it is never replaced; then the staged name
//!    is removed. Nothing at the helper's path is ever moved, replaced or
//!    removed: a file there, whatever it is, refuses the install before
//!    anything is written ([`Rejected::TargetChanged`]), and the status names
//!    the path for the user to remove by hand. A server without the extension
//!    is said before any install is offered
//!    ([`Unavailable::PublishUnsupported`]), and an install that meets one
//!    ends with that cause ([`InstallOutcome::PublishUnsupported`]). Every
//!    folder from the home down is checked with `lstat` (a link, another owner
//!    or a group or other write bit refuses the install), and is created only
//!    when missing. No link is followed.
//! 6. An older version's folder is never touched: a new version is a new
//!    folder, so **Update helper** creates a file as **Install helper** does.
//! 7. The helper is bundled with the app: nothing is downloaded on the host.
//! 8. One look at the host and one install each hold one open, authorized
//!    connection ([`InstallLink`]): every read, write and command goes over it,
//!    never over a connection looked up again by the host's id. Before each
//!    step that reaches the host, the host must still resolve to the login the
//!    offer was for.
//! 9. Before each step that reaches the host, the first write after the
//!    consent record included, the host's guard is read again (the policy and
//!    the name in one read): a revision other than the one the user confirmed
//!    under, or a typed name the guard asks for now and the confirmation did
//!    not carry, ends the install with nothing more written.
//!
//! One deviation from the ADR text: a folder this install creates gets the
//! host's default mode (the filesystem port has no `chmod` for a folder), and is
//! accepted when no group or other write bit is set, the rule `HelperLocator`
//! applies to every folder it trusts. The file itself is 0700.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tauminus_domain::agent_journal::{HELPER_FILE, HELPER_FOLDER, HELPER_PROTOCOL};
use tauminus_domain::agent_launch::is_plain_path;
use tauminus_domain::{HostId, HostRef, OsFamily};

use super::Unavailable;
use super::ports::{
    Bundled, ConsentRecord, ExpectedHelper, GuardRecords, HelperSource, InstallLink, InstallLinks,
    RunOutcome, Target, Unsupported, expected, hex,
};
use crate::host_install::InstallGuard;
use crate::ports::{
    BoxFuture, Clock, EntryKind, ExecError, ExecRequest, FsError, FsStat, HelperLocator,
    HostAction, ProjectFs, ProjectStage, QueueFence, Transport, Withheld,
};

/// The mode of the helper file.
const FILE_MODE: u32 = 0o700;
/// The mode of a folder this install makes.
const DIR_MODE: u32 = 0o700;
/// A partial file this old is the leftover of an install that did not end.
const PARTIAL_AGE_SECS: u64 = 3600;
/// Most entries of the version folder looked at by the sweep.
const SWEEP_LOOK: usize = 256;
/// Read-back chunk.
const CHUNK: u64 = 256 << 10;
/// A command on the host: `uname`, `id`, `<path> version`.
const COMMAND: Duration = Duration::from_secs(15);
const COMMAND_OUTPUT: usize = 1024;
/// Versions listed in a guard folder, at most.
const MAX_VERSIONS: usize = 64;
/// The command that reads the host's system and machine.
const UNAME: [&str; 2] = ["uname", "-sm"];
/// The command that reads the account's user id.
const ID: [&str; 2] = ["id", "-u"];
/// How the steps shown name this install's partial file, whose 16 random hex
/// digits are picked when it runs.
const NEW_PARTIAL: &str = "<16 random hex>";
/// How the steps shown name a partial file an earlier install left.
const OLD_PARTIAL: &str = "<16 hex>";
/// The random lower-case hex digits that end a partial file's name: one
/// random `u64`. The generator and the sweep's matcher use it.
const PARTIAL_DIGITS: usize = 16;
const _: () = assert!(PARTIAL_DIGITS == 2 * size_of::<u64>());
/// The SFTP extension the helper is published with.
pub const HARDLINK: &str = "hardlink@openssh.com";

/// `<path> version`: asks a helper file what it is.
const fn version_argv(path: &str) -> [&str; 2] {
    [path, "version"]
}

/// `rm -f -- <path>`: removes a partial file an earlier install left.
const fn sweep_argv(path: &str) -> [&str; 4] {
    ["rm", "-f", "--", path]
}

/// The name of a partial file with these 16 hex digits.
fn partial_name(digits: &str) -> String {
    format!("tauminus-guard.partial-{digits}")
}

/// A new partial file's name: [`partial_name`] of [`PARTIAL_DIGITS`] random
/// lower-case hex digits.
#[must_use]
pub(crate) fn new_partial_name(nonce: u64) -> String {
    partial_name(&format!("{nonce:016x}"))
}

/// Whether `name` is exactly a name [`new_partial_name`] makes: the partial
/// prefix, then [`PARTIAL_DIGITS`] lower-case hex digits, and nothing else.
/// The sweep removes only such files. O(length of the name).
#[must_use]
pub(crate) fn is_partial_name(name: &str) -> bool {
    name.strip_prefix(partial_name("").as_str())
        .is_some_and(|digits| {
            digits.len() == PARTIAL_DIGITS
                && digits
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        })
}

/// The command that removes the file at `path` by hand, as the status shows
/// it: `path` is a plain path ([`is_plain_path`]), so the quotes hold it whole.
#[must_use]
pub fn remove_command(path: &str) -> String {
    format!("rm '{path}'")
}

/// Who asked for the install.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// A click on **Install helper** or **Update helper**.
    User,
    /// A connection, a reconnect, a launch or a status read.
    Background,
}

/// What an install is about, fixed before the first write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub host: HostId,
    pub account: String,
    pub version: String,
    pub sha256: String,
    pub size: u64,
    pub home: String,
    /// The folders below the home, outermost first: the last is the version's.
    pub folders: Vec<String>,
    pub path: String,
    pub partial: String,
    /// The login the host resolved to when this was read: its destination,
    /// account and route, as the app admits them. An offer is for this one, and
    /// a host whose address was changed after it is another host.
    pub binding: String,
}

/// What the executor does next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Store the consent record.
    Consent,
    /// Check this folder with `lstat`, create it when missing.
    Folder(String),
    /// Remove the partial files an earlier install left, when they are old.
    Sweep,
    /// Write the partial file and read it back.
    Upload,
    /// Run `<partial> version`.
    Exec,
    /// Link the partial to the target, only while nothing is there.
    Publish,
    /// Remove the partial.
    Discard,
    /// Run `<path> version`.
    Final,
    Done(InstallOutcome),
}

/// What happened, for the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Start,
    Consented(bool),
    FolderOk,
    FolderUnsafe,
    FolderFailed,
    /// The sweep of old partial files is over, whatever it found.
    Swept,
    /// The partial was written and read back: its SHA-256.
    Uploaded(String),
    /// The upload failed. `left`: the write's own cleanup failed too, so the
    /// staged file may remain at its path and no stage is held to remove it.
    UploadFailed {
        left: bool,
    },
    Exec(ExecVerdict),
    Published(Published),
    /// The partial was removed (`true`) or could not be.
    Discarded(bool),
    Final(ExecVerdict),
}

impl Event {
    /// The step consumed the stage and could not remove the staged file: it
    /// may remain at the partial path, and no stage is left for `settle` to
    /// remove. Whatever ends the install next has to name the file.
    #[must_use]
    pub const fn left_partial(&self) -> bool {
        match self {
            Self::UploadFailed { left } => *left,
            Self::Published(published) => published.left(),
            Self::Discarded(removed) => !*removed,
            _ => false,
        }
    }
}

/// How publishing the partial file came out. `left`, where it is: the
/// adapter's own cleanup failed too, so the staged file may remain at its path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Published {
    Done,
    /// Something was at the target when the link ran, and it was left.
    Taken {
        left: bool,
    },
    /// The server does not have [`HARDLINK`]: no link was sent.
    Unsupported {
        left: bool,
    },
    /// It failed otherwise.
    Failed {
        left: bool,
    },
}

impl Published {
    #[must_use]
    pub const fn left(self) -> bool {
        match self {
            Self::Done => false,
            Self::Taken { left } | Self::Unsupported { left } | Self::Failed { left } => left,
        }
    }
}

/// What running `<path> version` came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecVerdict {
    Ok,
    /// The system refused to run the file.
    NoExec,
    /// It ran and said something else, or did not run.
    Bad,
}

/// Why an install was refused before it wrote anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rejected {
    /// What the user confirmed is not what this app would install now.
    Differs,
    /// The typed host name is not the host's.
    Name,
    /// Another install of the host is running.
    Busy,
    /// The install was not asked for by a click.
    NotAsked,
    /// The host's guard policy changed after the user confirmed.
    PolicyChanged,
    /// Something is at the helper's path: it was there when the install
    /// began, before anything was written, or it arrived before the link and
    /// the server refused the link. It was left as it is.
    TargetChanged,
    Unavailable(Unavailable),
}

/// Where an install failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailedAt {
    Record,
    Folder,
    Upload,
    Publish,
}

/// How an install ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed {
        path: String,
        version: String,
        /// The install's record was closed. A record left open reads as an
        /// install that did not end.
        recorded: bool,
    },
    Rejected(Rejected),
    /// The partial file could not be removed and may remain at `path`. `cause`
    /// is why the install ended.
    Left {
        path: String,
        cause: Box<InstallOutcome>,
    },
    /// The host's SFTP server does not have `extension`, which the helper is
    /// published with: nothing was put at the helper's path.
    PublishUnsupported {
        extension: &'static str,
    },
    /// The read-back differs from the bundled bytes: the partial was removed.
    Corrupted,
    /// The home folder does not allow running programs.
    NoExec,
    /// It was written and does not report this app's version and protocol.
    CheckFailed,
    /// A folder or the target is a link, another account's or open to others.
    Unsafe,
    Failed(FailedAt),
}

impl InstallOutcome {
    /// Fixed text for the dialog.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::Installed {
                version, recorded, ..
            } => {
                let mut text = format!("Guard helper {version} is installed.");
                if !recorded {
                    text.push_str(" The install record could not be closed.");
                }
                text
            }
            Self::Left { path, cause } => format!(
                "{} The partial file could not be removed and may remain at {path}.",
                cause.reason()
            ),
            Self::Rejected(Rejected::Differs) => {
                "What you confirmed no longer matches. Review the install again.".to_owned()
            }
            Self::Rejected(Rejected::Name) => "The host name you typed does not match.".to_owned(),
            Self::Rejected(Rejected::Busy) => {
                "An install is already running on this host.".to_owned()
            }
            Self::Rejected(Rejected::NotAsked) => {
                "The helper is installed only when you ask for it.".to_owned()
            }
            Self::Rejected(Rejected::PolicyChanged) => {
                "The guard policy of this host changed after you confirmed. Review the install again."
                    .to_owned()
            }
            Self::Rejected(Rejected::TargetChanged) => {
                "A file is at the helper's path, and it was left as it is. Check the helper again \
                 to see how to remove it."
                    .to_owned()
            }
            Self::Rejected(Rejected::Unavailable(why)) => why.message(),
            Self::Corrupted => format!("{} It was removed.", self.reason()),
            Self::NoExec => Unavailable::NoExec.message(),
            Self::CheckFailed => Unavailable::CheckFailed.message(),
            Self::Unsafe => Unavailable::UnsafeFolder.message(),
            Self::Failed(FailedAt::Record) => {
                "The install was not recorded, so nothing was written to the host.".to_owned()
            }
            Self::Failed(FailedAt::Folder) => {
                "A folder for the helper could not be made.".to_owned()
            }
            Self::Failed(FailedAt::Upload) => "The upload failed.".to_owned(),
            Self::Failed(FailedAt::Publish) | Self::PublishUnsupported { .. } => {
                format!("{} The partial file was removed.", self.reason())
            }
        }
    }

    /// Why the install ended, without a word about the partial file.
    fn reason(&self) -> String {
        match self {
            Self::Corrupted => {
                "The upload was corrupted: the file on the host differs from the helper in this app."
                    .to_owned()
            }
            Self::Failed(FailedAt::Publish) => "The helper could not be put in place.".to_owned(),
            Self::PublishUnsupported { extension } => format!(
                "The helper could not be put in place: the SFTP server of this host does not \
                 support {extension}, which puts the helper in place without replacing a file. \
                 OpenSSH 5.7 and later support it."
            ),
            other => other.message(),
        }
    }

    /// The helper is in place, whatever else is said.
    #[must_use]
    pub fn installed(&self) -> bool {
        matches!(self, Self::Installed { .. })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Stage {
    New,
    Consenting,
    Folders(usize),
    Sweeping,
    Uploading,
    Running,
    Publishing,
    /// The partial is being removed, then the install ends with this.
    Discarding(Box<InstallOutcome>),
    Finishing,
    Over,
}

/// The decisions of an install. O(folders) in all.
#[derive(Debug, Clone)]
pub struct Install {
    plan: Plan,
    origin: Origin,
    stage: Stage,
}

impl Install {
    #[must_use]
    pub const fn new(plan: Plan, origin: Origin) -> Self {
        Self {
            plan,
            origin,
            stage: Stage::New,
        }
    }

    fn end(&mut self, outcome: InstallOutcome) -> Step {
        self.stage = Stage::Over;
        Step::Done(outcome)
    }

    /// `outcome`, naming the partial when `left`.
    fn partial_left(&self, left: bool, outcome: InstallOutcome) -> InstallOutcome {
        if left {
            InstallOutcome::Left {
                path: self.plan.partial.clone(),
                cause: Box::new(outcome),
            }
        } else {
            outcome
        }
    }

    /// Discards the partial and then ends with `outcome`.
    fn discard_then(&mut self, outcome: InstallOutcome) -> Step {
        self.stage = Stage::Discarding(Box::new(outcome));
        Step::Discard
    }

    fn folder_step(&mut self, index: usize) -> Step {
        if let Some(folder) = self.plan.folders.get(index) {
            self.stage = Stage::Folders(index);
            Step::Folder(folder.clone())
        } else {
            self.stage = Stage::Sweeping;
            Step::Sweep
        }
    }

    /// The next step for `event`. An event that does not belong to the step
    /// in flight ends the install as failed: a driver that reports out of
    /// order never gets a write out of it.
    pub fn next(&mut self, event: Event) -> Step {
        let stage = std::mem::replace(&mut self.stage, Stage::Over);
        match (stage, event) {
            (Stage::New, Event::Start) => {
                if self.origin == Origin::Background {
                    return self.end(InstallOutcome::Rejected(Rejected::NotAsked));
                }
                self.stage = Stage::Consenting;
                Step::Consent
            }
            (Stage::Consenting, Event::Consented(true)) => self.folder_step(0),
            (Stage::Consenting, Event::Consented(false)) => {
                self.end(InstallOutcome::Failed(FailedAt::Record))
            }
            (Stage::Folders(index), Event::FolderOk) => self.folder_step(index + 1),
            (Stage::Folders(_), Event::FolderUnsafe) => self.end(InstallOutcome::Unsafe),
            (Stage::Folders(_), Event::FolderFailed) => {
                self.end(InstallOutcome::Failed(FailedAt::Folder))
            }
            (Stage::Sweeping, Event::Swept) => {
                self.stage = Stage::Uploading;
                Step::Upload
            }
            (Stage::Uploading, Event::Uploaded(digest)) => {
                if digest == self.plan.sha256 {
                    self.stage = Stage::Running;
                    Step::Exec
                } else {
                    self.discard_then(InstallOutcome::Corrupted)
                }
            }
            (Stage::Uploading, Event::UploadFailed { left }) => {
                let failed = self.partial_left(left, InstallOutcome::Failed(FailedAt::Upload));
                self.end(failed)
            }
            // Only a link, which the server refuses while anything is at the
            // target, ever puts a file there.
            (Stage::Running, Event::Exec(ExecVerdict::Ok)) => {
                self.stage = Stage::Publishing;
                Step::Publish
            }
            (Stage::Running, Event::Exec(ExecVerdict::NoExec)) => {
                self.discard_then(InstallOutcome::NoExec)
            }
            (Stage::Running, Event::Exec(ExecVerdict::Bad)) => {
                self.discard_then(InstallOutcome::CheckFailed)
            }
            (Stage::Publishing, Event::Published(published)) => {
                // A publish that did not happen removes the staged file itself
                // and leaves the target untouched (`ProjectStage::publish_*`),
                // unless that removal failed too: then the file is named.
                let outcome = match published {
                    Published::Done => {
                        self.stage = Stage::Finishing;
                        return Step::Final;
                    }
                    // Another install, or anyone, put a file there first: it stays.
                    Published::Taken { .. } => InstallOutcome::Rejected(Rejected::TargetChanged),
                    Published::Unsupported { .. } => InstallOutcome::PublishUnsupported {
                        extension: HARDLINK,
                    },
                    Published::Failed { .. } => InstallOutcome::Failed(FailedAt::Publish),
                };
                let outcome = self.partial_left(published.left(), outcome);
                self.end(outcome)
            }
            (Stage::Discarding(outcome), Event::Discarded(true)) => self.end(*outcome),
            (Stage::Discarding(outcome), Event::Discarded(false)) => {
                self.end(InstallOutcome::Left {
                    path: self.plan.partial.clone(),
                    cause: outcome,
                })
            }
            (Stage::Finishing, Event::Final(ExecVerdict::Ok)) => {
                self.end(InstallOutcome::Installed {
                    path: self.plan.path.clone(),
                    version: self.plan.version.clone(),
                    recorded: true,
                })
            }
            (Stage::Finishing, Event::Final(_)) => self.end(InstallOutcome::CheckFailed),
            // Out of order: end without another write. A partial that may
            // exist is removed by the executor's guard.
            (_, _) => self.end(InstallOutcome::Failed(FailedAt::Upload)),
        }
    }
}

/// What `<path> version` printed, as the app expects it.
#[must_use]
pub fn expected_version_line(version: &str) -> String {
    format!("tauminus-guard {version} protocol {HELPER_PROTOCOL}\n")
}

/// Whether the output of `<path> version` is the helper of this app. O(n).
#[must_use]
pub fn exec_verdict(version: &str, code: Option<i32>, stdout: &[u8], stderr: &[u8]) -> ExecVerdict {
    if code == Some(0) && stdout == expected_version_line(version).as_bytes() {
        return ExecVerdict::Ok;
    }
    let refused = |text: &[u8]| {
        let text = String::from_utf8_lossy(text).to_lowercase();
        text.contains("permission denied")
            || text.contains("operation not permitted")
            || text.contains("noexec")
    };
    // A file still open for writing is busy, not forbidden.
    if String::from_utf8_lossy(stderr)
        .to_lowercase()
        .contains("text file busy")
    {
        return ExecVerdict::Bad;
    }
    // 126 is the shell's "found, cannot execute".
    if code == Some(126) || refused(stderr) {
        return ExecVerdict::NoExec;
    }
    ExecVerdict::Bad
}

/// A version as three numbers, `None` for anything else: a folder name on a
/// host is hostile input, and only a parsed version is ever shown. O(n).
#[must_use]
pub fn parse_version(name: &str) -> Option<(u64, u64, u64)> {
    let mut parts = name.split('.');
    let mut next = || -> Option<u64> {
        let part = parts.next()?;
        (!part.is_empty() && part.len() <= 9 && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse().ok())
            .flatten()
    };
    let version = (next()?, next()?, next()?);
    parts.next().is_none().then_some(version)
}

/// What the version folders in the guard folder say, against `current`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Versions {
    /// No folder names a version.
    None,
    /// The newest older version.
    Older((u64, u64, u64)),
    /// Only versions that are not older than `current`, and none is it.
    Newer,
}

/// Classifies folder names. O(n).
#[must_use]
pub fn classify_versions<'a>(
    names: impl IntoIterator<Item = &'a str>,
    current: (u64, u64, u64),
) -> Versions {
    let mut older = None;
    let mut newer = false;
    for version in names.into_iter().filter_map(parse_version) {
        if version < current {
            older = older.max(Some(version));
        } else if version > current {
            newer = true;
        }
    }
    match older {
        Some(version) => Versions::Older(version),
        None if newer => Versions::Newer,
        None => Versions::None,
    }
}

fn show(version: (u64, u64, u64)) -> String {
    format!("{}.{}.{}", version.0, version.1, version.2)
}

/// What a click on **Install helper** shows and confirms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallOffer {
    pub host: HostId,
    pub version: String,
    pub sha256: String,
    pub size: u64,
    pub account: String,
    pub path: String,
    /// What the install does on the host, in the order it does it: every
    /// request that changes the host and every command, with the case each
    /// runs in.
    pub steps: Vec<HostAction>,
    /// The read-only lookups, before the offer and during the install, said
    /// in summary.
    pub lookups: Vec<HostAction>,
    /// The guard is on for the host: the install asks for its typed name. The
    /// name is not in the offer, so a caller has nothing to echo back; the
    /// backend compares what was typed with the host's own name.
    pub confirm_required: bool,
    /// SHA-256 of the offer's facts (host, version, bundled digest, size,
    /// account, path, folders, the host's policy revision and the steps), which the install recomputes and compares before it writes anything.
    pub digest: String,
    /// An older version is on the host: the action is **Update helper**.
    pub update: bool,
}

/// What the user confirmed: the digest of the offer as it was shown, and the
/// host name typed when the offer asks for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallRequest {
    pub host: HostId,
    pub digest: String,
    pub confirm_name: Option<String>,
}

/// The digest of what an install would do on `plan.host` under policy
/// `revision`, taking `steps`.
/// The random name of the partial file is not in it (the steps name it by
/// [`NEW_PARTIAL`]), so two reads of the same host give the same digest.
/// O(folders + length of the steps).
#[must_use]
pub fn offer_digest(plan: &Plan, revision: u64, steps: &[HostAction]) -> String {
    let mut text = String::from("tauminus-guard-install-offer-4");
    for part in [
        plan.host.as_str(),
        &plan.version,
        &plan.sha256,
        &plan.size.to_string(),
        &plan.account,
        &plan.path,
        &plan.binding,
        &revision.to_string(),
    ]
    .into_iter()
    .chain(plan.folders.iter().map(String::as_str))
    {
        text.push('\n');
        text.push_str(part);
    }
    for step in steps {
        text.push('\n');
        text.push_str(&step.line());
    }
    hex(&Sha256::digest(text.as_bytes()))
}

/// What a host has of the helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HelperStatus {
    /// A verified helper of this app's version and protocol is installed.
    Installed { path: String, version: String },
    /// Not usable, with why and what the user can do: the offer, when the
    /// install is possible, or the path of what stands at the helper's path,
    /// which only the user removes ([`remove_command`]): no install is offered
    /// over it.
    Unavailable {
        why: Unavailable,
        offer: Option<Box<InstallOffer>>,
        remove: Option<String>,
    },
}

/// The login a status was read under, or the one a host resolves to now: its
/// binding (`preflight::login_binding`, the one the offer digest holds), its
/// `user@host:port` after the identity's user name replaced the saved one, and
/// each jump host in order. The binding hashes the whole resolved target
/// (every hop, the route, the destination with its effective user and port)
/// and the identity, so two servers reached through different jump hosts
/// differ even at one address. A view shows a status only while its binding is
/// the host's current one, and names this endpoint and route in a manual step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedLogin {
    pub binding: String,
    pub endpoint: String,
    pub via: Vec<String>,
}

impl CheckedLogin {
    /// What `login` is named by. O(J) in its jump hosts.
    pub fn of(login: &crate::Login) -> Self {
        let name =
            |hop: &tauminus_domain::Endpoint| format!("{}@{}:{}", hop.user, hop.host, hop.port);
        Self {
            binding: crate::preflight::login_binding(login),
            endpoint: name(&login.target.destination),
            via: login.target.jumps.iter().map(name).collect(),
        }
    }
}

/// A status and the login it was read under, `None` when no lease was taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckedStatus {
    pub login: Option<CheckedLogin>,
    pub status: HelperStatus,
}

/// A host's helper: status for any caller, install for a click.
pub struct HelperInstaller {
    new_nonce: fn() -> u64,
    version: String,
    links: Arc<dyn InstallLinks>,
    source: Arc<dyn HelperSource>,
    locator: Arc<dyn HelperLocator>,
    records: Arc<dyn GuardRecords>,
    guard: Arc<dyn InstallGuard>,
    clock: Arc<dyn Clock>,
    bindings: Arc<dyn crate::preflight::HostBindings>,
    busy: Arc<Mutex<HashSet<HostId>>>,
}

impl std::fmt::Debug for HelperInstaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HelperInstaller").finish_non_exhaustive()
    }
}

/// What `HelperInstaller` is built from.
pub struct InstallerDeps {
    /// Fresh random bits for a host staging name or consent record.
    pub new_nonce: fn() -> u64,
    /// The helper version of this app: the workspace version. A parameter so a
    /// test can name an older one; the app passes `HELPER_VERSION`.
    pub version: String,
    /// The host's open connection, which every step of a look or an install
    /// goes over.
    pub links: Arc<dyn InstallLinks>,
    pub source: Arc<dyn HelperSource>,
    pub locator: Arc<dyn HelperLocator>,
    pub records: Arc<dyn GuardRecords>,
    pub guard: Arc<dyn InstallGuard>,
    pub clock: Arc<dyn Clock>,
    /// The login a saved host resolves to now.
    pub bindings: Arc<dyn crate::preflight::HostBindings>,
}

impl std::fmt::Debug for InstallerDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallerDeps").finish_non_exhaustive()
    }
}

/// The one install of a host, held until it ends.
struct BusyGuard {
    busy: Arc<Mutex<HashSet<HostId>>>,
    host: HostId,
}

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.busy
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.host);
    }
}

/// Forgets the locator's verdict of a host when an install ends, by any
/// return, a panic or the caller dropping it. Whatever ended the install, it
/// saw or changed the host after any verdict the locator kept: a helper
/// verified before a noexec run here, or "no helper" before this install, or
/// another desktop's, put one at the path. The next look asks the host.
struct ForgetOnEnd {
    locator: Arc<dyn HelperLocator>,
    host: HostRef,
}

impl Drop for ForgetOnEnd {
    fn drop(&mut self) {
        self.locator.forget(&self.host);
    }
}

/// What the user confirmed an install under: the login the host resolved
/// to, the guard's revision and the host name typed. Checked again before each
/// step that reaches the host.
struct Confirmed {
    host: HostId,
    binding: String,
    revision: u64,
    typed: Option<String>,
}

/// A host seen over its live link: what the steps work on, and the one
/// connection they go over.
struct Seen {
    target: Target,
    bundled: Bundled,
    link: Arc<dyn InstallLink>,
    fs: Arc<dyn ProjectFs>,
    /// What every change `fs` and `link` make to the host goes out under.
    fence: Arc<ConsentFence>,
    plan: Plan,
}

/// The fence every change of one install goes out under: the guard's fence
/// over the revision the user confirmed under, once the install is confirmed.
/// Until then, and for a look that never installs, it withholds every change.
/// It remembers that it withheld one, so the install ends as a policy change
/// and not as the failure of the step.
#[derive(Default)]
struct ConsentFence {
    confirmed: OnceLock<Arc<dyn QueueFence>>,
    withheld: AtomicBool,
}

impl ConsentFence {
    /// Lets changes go out under `fence` from now on.
    fn confirm(&self, fence: Arc<dyn QueueFence>) {
        let _ = self.confirmed.set(fence);
    }

    /// Whether a change was withheld: the policy moved after the confirmation.
    fn withheld(&self) -> bool {
        self.withheld.load(Ordering::SeqCst)
    }
}

impl QueueFence for ConsentFence {
    fn hold(&self, queue: &mut dyn FnMut()) -> Result<(), Withheld> {
        let held = match self.confirmed.get() {
            Some(fence) => fence.hold(queue),
            None => Err(Withheld::Stale),
        };
        if held.is_err() {
            self.withheld.store(true, Ordering::SeqCst);
        }
        held
    }
}

impl HelperInstaller {
    #[must_use]
    pub fn new(deps: InstallerDeps) -> Self {
        Self {
            new_nonce: deps.new_nonce,
            version: deps.version,
            links: deps.links,
            source: deps.source,
            locator: deps.locator,
            records: deps.records,
            guard: deps.guard,
            clock: deps.clock,
            bindings: deps.bindings,
            busy: Arc::default(),
        }
    }

    /// Runs `argv` over `link`, never over a connection looked up again.
    async fn run(
        link: &dyn InstallLink,
        argv: &[&str],
    ) -> Result<crate::ports::ExecOutput, ExecError> {
        let mut request = ExecRequest::new(argv.iter().map(|word| (*word).to_owned()).collect())
            .limited(COMMAND_OUTPUT, COMMAND)
            .with_stderr(COMMAND_OUTPUT);
        request.live_only = true;
        link.run(request).await
    }

    /// Runs `argv`, a command that changes the host or runs a file the install
    /// put there, over the install's link, queued under its fence.
    async fn run_fenced(seen: &Seen, argv: &[&str]) -> Result<crate::ports::ExecOutput, ExecError> {
        let mut request = ExecRequest::new(argv.iter().map(|word| (*word).to_owned()).collect())
            .limited(COMMAND_OUTPUT, COMMAND)
            .with_stderr(COMMAND_OUTPUT);
        request.live_only = true;
        seen.link
            .run_fenced(request, Arc::clone(&seen.fence) as Arc<dyn QueueFence>)
            .await
    }

    /// Whether `host` still resolves to the login the offer was for. A host
    /// that cannot be resolved does not.
    async fn on_target(&self, host: &HostId, binding: &str) -> bool {
        matches!(
            self.bindings.current(&HostRef::Saved(host.clone())).await,
            Ok(Some(now)) if now == binding
        )
    }

    /// Whether what the user confirmed still holds: the host resolves to the
    /// same login, and its guard (policy and name, one read) is at the same
    /// revision and asks for no typed name other than the one given. A guard
    /// that cannot be read refuses. O(1) reads.
    async fn still_confirmed(&self, confirmed: &Confirmed) -> Result<(), Rejected> {
        if !self.on_target(&confirmed.host, &confirmed.binding).await {
            return Err(Rejected::Differs);
        }
        let read = self
            .guard
            .read(&HostRef::Saved(confirmed.host.clone()))
            .await
            .map_err(|()| Rejected::Unavailable(Unavailable::NoPolicy))?;
        if read.revision != confirmed.revision {
            return Err(Rejected::PolicyChanged);
        }
        match &read.confirm_name {
            Some(name) if confirmed.typed.as_ref() != Some(name) => Err(Rejected::Name),
            _ => Ok(()),
        }
    }

    /// What the host is and what an install would write, read-only: the link
    /// must be up, and nothing is changed on the host.
    async fn see(&self, host: &HostId) -> Result<Seen, Unavailable> {
        // One connection for everything below, and for the install's steps.
        let link = self.links.link(host).await?;
        if link.family() == OsFamily::Windows {
            return Err(Unavailable::WindowsHost);
        }
        let uname = Self::run(link.as_ref(), &UNAME)
            .await
            .map_err(|_| failed(link.as_ref()))?;
        let text = String::from_utf8_lossy(&uname.stdout).into_owned();
        let mut words = text.split_whitespace();
        // Unsupported only for a system and machine the host named; a run
        // that failed or printed something else names nothing.
        let target = match (words.next(), words.next(), words.next(), uname.code) {
            (Some(system), Some(machine), None, Some(0)) => {
                Target::from_uname(system, machine).ok_or(Unavailable::UnsupportedTarget)?
            }
            _ => return Err(Unavailable::Unchecked),
        };
        let bundled = self
            .source
            .helper(target)
            .await
            .filter(|bundled| bundled.version() == self.version)
            .ok_or(Unavailable::NoBundledHelper)?;
        let id = Self::run(link.as_ref(), &ID)
            .await
            .map_err(|_| failed(link.as_ref()))?;
        let account = String::from_utf8_lossy(&id.stdout).trim().to_owned();
        if id.code != Some(0) || account.is_empty() || !account.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(failed(link.as_ref()));
        }
        // The login the connection was authorized for: the offer and the
        // install are for it, and the install checks before each step that the
        // host still resolves to it.
        let binding = link.binding().to_owned();
        let home = link
            .home()
            .await
            .map_err(|error| map_open(link.as_ref(), &error))?;
        // Every change made through this session goes out under the fence,
        // which withholds them all until an install is confirmed.
        let fence = Arc::new(ConsentFence::default());
        let fs = link
            .files(Arc::clone(&fence) as Arc<dyn QueueFence>)
            .await
            .map_err(|error| map_open(link.as_ref(), &error))?;
        let fs = Arc::clone(&fs)
            .bind_root(home.as_str())
            .await
            .map_err(|error| map_open(link.as_ref(), &error))?;
        let home = fs
            .canonicalize(home.as_str())
            .await
            .map_err(|error| map_open(link.as_ref(), &error))?;
        let home = home.trim_end_matches('/').to_owned();
        let guard = format!("{home}/{HELPER_FOLDER}");
        let version = format!("{guard}/{}", self.version);
        let path = format!("{version}/{HELPER_FILE}");
        if !is_plain_path(&path) {
            return Err(Unavailable::PathNotPlain);
        }
        let mut chain = Vec::new();
        let mut at_path = home.clone();
        for part in HELPER_FOLDER.split('/').chain([self.version.as_str()]) {
            at_path = format!("{at_path}/{part}");
            chain.push(at_path.clone());
        }
        let partial = format!("{version}/{}", new_partial_name((self.new_nonce)()));
        let size = bundled.bytes().len() as u64;
        Ok(Seen {
            target,
            plan: Plan {
                host: host.clone(),
                account,
                version: self.version.clone(),
                sha256: bundled.sha256().to_owned(),
                size,
                home,
                folders: chain,
                path,
                partial,
                binding,
            },
            bundled,
            link,
            fs,
            fence,
        })
    }

    /// What the host has. Read-only, so a background caller may ask: it opens
    /// no channel to write, makes no folder and puts no file.
    pub async fn status(&self, host: &HostId) -> HelperStatus {
        self.checked_status(host).await.status
    }

    /// The login `host` resolves to now, read without connecting: a view
    /// compares it with the login of the status it shows and drops that
    /// status when they differ.
    pub async fn current_login(&self, host: &HostId) -> Option<CheckedLogin> {
        self.links.login(host).await
    }

    /// [`Self::status`] with the login it was read under. The host's saved
    /// login is read again last, after every look and run: when it is no
    /// longer the lease's, the host was retargeted meanwhile and the verdict
    /// is [`Unavailable::Unchecked`] with no offer and no removal, so advice
    /// about one server is never shown for another.
    pub async fn checked_status(&self, host: &HostId) -> CheckedStatus {
        let seen = match self.see(host).await {
            Ok(seen) => seen,
            Err(why) => {
                return CheckedStatus {
                    login: None,
                    status: HelperStatus::Unavailable {
                        why,
                        offer: None,
                        remove: None,
                    },
                };
            }
        };
        let status = match self.diagnose(&seen).await {
            Ok(path) => HelperStatus::Installed {
                path,
                version: seen.plan.version.clone(),
            },
            Err((why, cure)) => {
                let (offer, remove) = match cure {
                    Cure::Install { update } => {
                        (self.offer(&seen, update).await.map(Box::new), None)
                    }
                    Cure::Remove => (None, Some(seen.plan.path.clone())),
                    Cure::Nothing => (None, None),
                };
                HelperStatus::Unavailable { why, offer, remove }
            }
        };
        let status = if self.on_target(host, &seen.plan.binding).await {
            status
        } else {
            HelperStatus::Unavailable {
                why: Unavailable::Unchecked,
                offer: None,
                remove: None,
            }
        };
        CheckedStatus {
            login: Some(CheckedLogin {
                binding: seen.plan.binding.clone(),
                endpoint: seen.link.endpoint().to_owned(),
                via: seen.link.via().to_vec(),
            }),
            status,
        }
    }

    /// Whether the file at the helper's path is this app's helper, by its
    /// `version` run over the lease: `Some(false)` only for a run that ended
    /// with another line or a non-zero exit, `None` for a run that did not
    /// finish, had no exit status or printed more than a version line.
    async fn version_on_lease(&self, seen: &Seen) -> Option<bool> {
        match Self::run(seen.link.as_ref(), &version_argv(&seen.plan.path)).await {
            Ok(output) if !output.truncated => output.code.map(|code| {
                code == 0 && output.stdout == expected_version_line(&self.version).as_bytes()
            }),
            Ok(_) | Err(_) => None,
        }
    }

    /// The one diagnosis of a seen host, shared by `status` and the launch gate
    /// so both say the same: the verified helper's path, or why there is none
    /// and what the user can do about it. Read-only.
    ///
    /// Every read and run below goes over the lease `seen` holds, the one
    /// connection [`Self::see`] took: a host retargeted meanwhile is never
    /// asked, and no verdict mixes two servers. Nothing here resolves the host
    /// again.
    ///
    /// Each verdict against the host rests on facts the server reported; an
    /// attribute it left out, a look that failed and a run with no exit status
    /// are [`Unavailable::Unchecked`], with Check again. A file at the helper's
    /// path is the user's to remove ([`Cure::Remove`]) only when its reported
    /// attributes rule it out, or its `version` run ended with another line or
    /// a non-zero exit, and a second look shows the same file by every
    /// attribute that tells it. A file whose attributes all fit is run; one
    /// with an attribute left out is never run. Where the path is empty, a
    /// server without [`HARDLINK`] gets no offer, since no install could
    /// publish there. The noexec mark is honoured, for a missing helper and
    /// for a fitting file whose run failed, only for the login, account,
    /// version and path it was observed with.
    async fn diagnose(&self, seen: &Seen) -> Result<String, (Unavailable, Cure)> {
        let plan = &seen.plan;
        let marked = || async {
            self.records
                .unsupported(&plan.host)
                .await
                .is_some_and(|mark| mark == noexec_mark(plan))
        };
        match self.why_not(seen).await {
            Look::Shown(why) => Err((why, Cure::Nothing)),
            Look::Occupied { fact, seen: first } => {
                match fact {
                    Fact::Unknown => return Err((Unavailable::Unchecked, Cure::Nothing)),
                    Fact::Fails => {}
                    Fact::Holds => match self.version_on_lease(seen).await {
                        Some(true) => return Ok(plan.path.clone()),
                        Some(false) => {}
                        None => return Err((Unavailable::Unchecked, Cure::Nothing)),
                    },
                }
                // The file was ruled out. It was this file only if the path
                // still shows it, by every attribute that tells it.
                let again = seen.fs.lstat(&plan.path).await.ok();
                if !same_file(Some(&first), again.as_ref()) {
                    return Err((Unavailable::Unchecked, Cure::Nothing));
                }
                // The account's own fitting file on a home the last install
                // found noexec: the mount is the cause, and removing the file
                // cures nothing.
                if fact == Fact::Holds && marked().await {
                    Err((Unavailable::NoExec, Cure::Nothing))
                } else {
                    Err((Unavailable::CheckFailed, Cure::Remove))
                }
            }
            Look::Missing(why, update) => {
                if !seen.fs.publishes_linked() {
                    Err((
                        Unavailable::PublishUnsupported {
                            extension: HARDLINK,
                        },
                        Cure::Nothing,
                    ))
                } else if marked().await {
                    // A noexec home stays offered: running it again is the retry.
                    Err((Unavailable::NoExec, Cure::Install { update: false }))
                } else {
                    Err((why, Cure::Install { update }))
                }
            }
        }
    }

    /// The host is gone: what was kept of it goes too. The install records stay
    /// (ADR 0042, "guard helper records"); the noexec mark is a verdict about a
    /// host that no longer exists. Best effort: a failure is logged.
    pub async fn host_removed(&self, host: &HostId) {
        if self.records.clear_unsupported(host).await.is_err() {
            tracing::warn!("the noexec mark of a removed host could not be cleared");
        }
    }

    /// Why no verified helper is there, read-only. Only "no such file" from
    /// the server is absence: any other error of a look is
    /// [`Unavailable::Unchecked`], never "not installed" or "cannot be used".
    async fn why_not(&self, seen: &Seen) -> Look {
        let plan = &seen.plan;
        let mut parent_exists = true;
        for folder in std::iter::once(&plan.home).chain(&plan.folders) {
            match seen.fs.lstat(folder).await {
                Ok(stat) => match folder_fact(&stat, &plan.account) {
                    Fact::Holds => {}
                    Fact::Fails => return Look::Shown(Unavailable::UnsafeFolder),
                    Fact::Unknown => return Look::Shown(Unavailable::Unchecked),
                },
                Err(FsError::NotFound(_)) => {
                    parent_exists = false;
                    break;
                }
                Err(_) => return Look::Shown(Unavailable::Unchecked),
            }
        }
        if parent_exists {
            match seen.fs.lstat(&plan.path).await {
                Ok(stat) => {
                    return Look::Occupied {
                        fact: file_fact(&stat, &plan.account),
                        seen: stat,
                    };
                }
                Err(FsError::NotFound(_)) => {}
                Err(_) => return Look::Shown(Unavailable::Unchecked),
            }
        }
        let guard = plan
            .folders
            .get(HELPER_FOLDER.split('/').count() - 1)
            .cloned()
            .unwrap_or_default();
        let current = parse_version(&self.version).unwrap_or((0, 0, 0));
        let listed = match seen.fs.list(&guard).await {
            Ok(entries) => entries
                .into_iter()
                .filter(|entry| entry.kind == EntryKind::Dir)
                .take(MAX_VERSIONS)
                .map(|entry| entry.name)
                .collect::<Vec<_>>(),
            Err(FsError::NotFound(_)) => Vec::new(),
            Err(_) => return Look::Shown(Unavailable::Unchecked),
        };
        match classify_versions(listed.iter().map(String::as_str), current) {
            Versions::Older(have) => Look::Missing(
                Unavailable::TooOld {
                    have: show(have),
                    need: show(current),
                },
                true,
            ),
            Versions::None | Versions::Newer => Look::Missing(Unavailable::NotInstalled, false),
        }
    }

    async fn offer(&self, seen: &Seen, update: bool) -> Option<InstallOffer> {
        let plan = &seen.plan;
        let read = self
            .guard
            .read(&HostRef::Saved(plan.host.clone()))
            .await
            .ok()?;
        let steps = steps(seen);
        Some(InstallOffer {
            host: plan.host.clone(),
            version: plan.version.clone(),
            sha256: plan.sha256.clone(),
            size: plan.size,
            account: plan.account.clone(),
            path: plan.path.clone(),
            confirm_required: read.confirm_name.is_some(),
            digest: offer_digest(plan, read.revision, &steps),
            steps,
            lookups: lookups(plan),
            update,
        })
    }

    /// Installs the helper on `host`, for a click. Re-reads the host and
    /// compares it with what the user confirmed before the first write.
    ///
    /// Every end forgets the locator's verdict of the host, in one place: a
    /// guard dropped after the install's last step, so no return, including
    /// one added later, can leave a verdict from before the install.
    pub async fn install(&self, request: InstallRequest, origin: Origin) -> InstallOutcome {
        let _forget = ForgetOnEnd {
            locator: Arc::clone(&self.locator),
            host: HostRef::Saved(request.host.clone()),
        };
        self.install_steps(request, origin).await
    }

    async fn install_steps(&self, request: InstallRequest, origin: Origin) -> InstallOutcome {
        let seen = match self.see(&request.host).await {
            Ok(seen) => seen,
            Err(why) => return InstallOutcome::Rejected(Rejected::Unavailable(why)),
        };
        // Anything at the helper's path stays as it is, and nothing is
        // written: the status names it for the user to remove.
        match seen.fs.lstat(&seen.plan.path).await {
            Err(FsError::NotFound(_)) => {}
            Ok(_) => return InstallOutcome::Rejected(Rejected::TargetChanged),
            Err(_) => {
                return InstallOutcome::Rejected(Rejected::Unavailable(Unavailable::Unchecked));
            }
        }
        let at = HostRef::Saved(request.host.clone());
        let Ok(read) = self.guard.read(&at).await else {
            return InstallOutcome::Rejected(Rejected::Unavailable(Unavailable::NoPolicy));
        };
        let plan = seen.plan.clone();
        // What this install will do, as the offer showed it: the digest holds
        // it, and the consent record keeps it.
        let shown = steps(&seen);
        if request.digest != offer_digest(&plan, read.revision, &shown) {
            return InstallOutcome::Rejected(Rejected::Differs);
        }
        if let Some(name) = &read.confirm_name
            && request.confirm_name.as_ref() != Some(name)
        {
            return InstallOutcome::Rejected(Rejected::Name);
        }
        let confirmed = Confirmed {
            host: request.host.clone(),
            binding: plan.binding.clone(),
            revision: read.revision,
            typed: request.confirm_name.clone(),
        };
        // The connection was taken for this login; a host that resolves to
        // another one since gets no consent record.
        if let Err(why) = self.still_confirmed(&confirmed).await {
            return InstallOutcome::Rejected(why);
        }
        // From here every change the install makes is queued only while the
        // policy is at the confirmed revision, checked under the lock a policy
        // save moves the revision under: a save during a step's read withholds
        // the step's change instead of letting it out under the old consent.
        seen.fence
            .confirm(self.guard.fence(&request.host, confirmed.revision));
        let mut machine = Install::new(plan.clone(), origin);
        // One install per host.
        let _busy = {
            let mut busy = self.busy.lock().unwrap_or_else(PoisonError::into_inner);
            if !busy.insert(request.host.clone()) {
                return InstallOutcome::Rejected(Rejected::Busy);
            }
            BusyGuard {
                busy: Arc::clone(&self.busy),
                host: request.host.clone(),
            }
        };
        let mut stage: Option<Box<dyn ProjectStage>> = None;
        let mut record: Option<String> = None;
        let mut step = machine.next(Event::Start);
        let outcome = loop {
            // Every step goes over the connection `see` took. Before each one
            // that reaches the host, the host still resolves to the login the
            // offer was for and its guard is the one the user confirmed under:
            // a host retargeted meanwhile, or a policy saved while the consent
            // record was being stored, is refused, and nothing more is written.
            // Removing this install's own partial is not refused: it goes over
            // the same connection to the same host. Nor is the final run: the
            // helper is published by then, and the run writes nothing.
            let reaches_host = !matches!(
                step,
                Step::Done(_) | Step::Consent | Step::Discard | Step::Final
            );
            if reaches_host && let Err(why) = self.still_confirmed(&confirmed).await {
                break InstallOutcome::Rejected(why);
            }
            let event = match step {
                Step::Done(outcome) => break outcome,
                Step::Consent => Event::Consented(self.consent(&plan, &shown, &mut record).await),
                Step::Folder(folder) => self.folder(&seen, &folder).await,
                Step::Sweep => {
                    self.sweep(&seen, &confirmed).await;
                    Event::Swept
                }
                Step::Upload => self.upload(&seen, &mut stage).await,
                Step::Exec => Event::Exec(self.verdict(&seen, &plan.partial, true).await),
                Step::Publish => Event::Published(Self::publish(&seen, &mut stage).await),
                Step::Discard => {
                    let removed = match stage.take() {
                        Some(stage) => stage.discard().await.is_ok(),
                        None => true,
                    };
                    Event::Discarded(removed)
                }
                Step::Final => Event::Final(self.verdict(&seen, &plan.path, false).await),
            };
            // A change the fence withheld: the policy was saved during the
            // step, and the withheld change did not reach the host. A step
            // that consumed the stage and could not take the file back still
            // says so: the policy change is the cause, and the file is named.
            if seen.fence.withheld() {
                break left_behind(
                    &event,
                    &plan.partial,
                    InstallOutcome::Rejected(Rejected::PolicyChanged),
                );
            }
            step = machine.next(event);
        };
        self.settle(&plan, stage, record, outcome).await
    }

    /// After the steps: removes a partial still held, closes the consent
    /// record, and keeps or clears what is known of the host.
    async fn settle(
        &self,
        plan: &Plan,
        mut stage: Option<Box<dyn ProjectStage>>,
        record: Option<String>,
        mut outcome: InstallOutcome,
    ) -> InstallOutcome {
        let host = &plan.host;
        // Whatever ended the install, a partial still held is removed, and a
        // removal that fails is said.
        if let Some(stage) = stage.take()
            && stage.discard().await.is_err()
            && !outcome.installed()
            && !matches!(outcome, InstallOutcome::Left { .. })
        {
            outcome = InstallOutcome::Left {
                path: plan.partial.clone(),
                cause: Box::new(outcome),
            };
        }
        if let Some(id) = record {
            let run = if outcome.installed() {
                RunOutcome::Succeeded
            } else {
                RunOutcome::Failed
            };
            if self.records.finish(host, &id, run).await.is_err() {
                // The row stays open and reads as an install that did not end.
                tracing::warn!("a guard helper install record could not be closed");
                if let InstallOutcome::Installed { recorded, .. } = &mut outcome {
                    *recorded = false;
                }
            }
        }
        if outcome.installed() {
            // A noexec home observed before is stale now.
            let _ = self.records.clear_unsupported(host).await;
        } else if (matches!(&outcome, InstallOutcome::NoExec)
            || matches!(&outcome, InstallOutcome::Left { cause, .. } if **cause == InstallOutcome::NoExec))
            && self
                .records
                .mark_unsupported(host, noexec_mark(plan))
                .await
                .is_err()
        {
            tracing::warn!("a noexec home could not be recorded");
        }
        // The locator's verdict is forgotten by `install` once this returns,
        // after what was seen is recorded: a look that began before is not
        // kept, so the next look asks the host and the record decides.
        outcome
    }

    async fn consent(
        &self,
        plan: &Plan,
        shown: &[HostAction],
        record: &mut Option<String>,
    ) -> bool {
        let steps: Vec<String> = shown.iter().map(HostAction::line).collect();
        let id = format!("{:016x}", (self.new_nonce)());
        let consent = ConsentRecord {
            id: id.clone(),
            host: plan.host.clone(),
            account: plan.account.clone(),
            version: plan.version.clone(),
            sha256: plan.sha256.clone(),
            path: plan.path.clone(),
            steps_digest: hex(&Sha256::digest(steps.join("\n").as_bytes())),
            steps,
            started_ms: self.clock.unix_ms(),
        };
        if self.records.begin(consent).await.is_ok() {
            *record = Some(id);
            true
        } else {
            false
        }
    }

    async fn folder(&self, seen: &Seen, folder: &str) -> Event {
        let plan = &seen.plan;
        // The home is checked too: everything below is only as safe as it.
        // Unsafe only by what the server reported; an attribute it left out
        // fails the step, which is retried.
        let event = |stat: &FsStat| match folder_fact(stat, &plan.account) {
            Fact::Holds => Event::FolderOk,
            Fact::Fails => Event::FolderUnsafe,
            Fact::Unknown => Event::FolderFailed,
        };
        match seen.fs.lstat(&plan.home).await.as_ref().map(event) {
            Ok(Event::FolderOk) => {}
            Ok(other) => return other,
            Err(_) => return Event::FolderFailed,
        }
        match seen.fs.lstat(folder).await {
            Ok(stat) => event(&stat),
            Err(FsError::NotFound(_)) => match seen.fs.mkdir_with_mode(folder, DIR_MODE).await {
                // Made, or another install made it first: look at what is there.
                Ok(()) | Err(FsError::AlreadyExists(_)) => match seen.fs.lstat(folder).await {
                    Ok(stat) => event(&stat),
                    Err(_) => Event::FolderFailed,
                },
                Err(_) => Event::FolderFailed,
            },
            Err(_) => Event::FolderFailed,
        }
    }

    /// Writes the partial (exclusive, 0700) and reads it back, hashing as it
    /// reads. The size is checked before and while: a read-back longer than
    /// the bundled bytes stops at one byte past them.
    async fn upload(&self, seen: &Seen, stage: &mut Option<Box<dyn ProjectStage>>) -> Event {
        let bytes = seen.bundled.bytes();
        if bytes.is_empty() || bytes.len() > super::ports::MAX_HELPER_BYTES {
            return Event::UploadFailed { left: false };
        }
        let written = match seen
            .fs
            .write_staged(&seen.plan.partial, bytes, Some(FILE_MODE))
            .await
        {
            Ok(written) => written,
            // The adapter says in its error when it could not remove what it
            // staged, and where it is.
            Err(error) => {
                return Event::UploadFailed {
                    left: may_remain(&error),
                };
            }
        };
        *stage = Some(written);
        // The stage is private until its permissions are applied, and a file
        // without an execute bit cannot be run to ask its version.
        if let Some(held) = stage.as_mut()
            && held.apply_permissions().await.is_err()
        {
            return Event::UploadFailed { left: false };
        }
        // And a file open for writing cannot be run (`ETXTBSY` on Linux): the
        // writer is flushed and closed before anything runs the file. A deferred
        // write failure the close reports is the upload's failure.
        if let Some(held) = stage.as_mut()
            && held.finish_writing().await.is_err()
        {
            return Event::UploadFailed { left: false };
        }
        let Ok(handle) = seen.fs.open_read(&seen.plan.partial).await else {
            return Event::UploadFailed { left: false };
        };
        let want = bytes.len() as u64;
        let mut hasher = Sha256::new();
        let mut offset = 0_u64;
        let read = async {
            while offset <= want {
                let chunk = handle
                    .read_at(offset, CHUNK.min(want + 1 - offset))
                    .await
                    .ok()?;
                if chunk.is_empty() {
                    break;
                }
                hasher.update(&chunk);
                offset += chunk.len() as u64;
            }
            Some(())
        }
        .await;
        let _ = handle.close().await;
        if read.is_none() {
            return Event::UploadFailed { left: false };
        }
        // A length that differs is a different digest: the machine compares.
        let digest = if offset == want {
            hex(&hasher.finalize())
        } else {
            format!("length {offset}")
        };
        Event::Uploaded(digest)
    }

    /// Removes the partial files of earlier installs that are over an hour
    /// old, in the version folder: regular files of the account whose name is
    /// exactly a partial name ([`is_partial_name`]), each looked at with
    /// `lstat` first and never followed. A failure leaves the file for the
    /// next install. Best effort.
    async fn sweep(&self, seen: &Seen, confirmed: &Confirmed) {
        let plan = &seen.plan;
        let Some(version_dir) = plan.folders.last() else {
            return;
        };
        let Ok(entries) = seen.fs.list(version_dir).await else {
            return;
        };
        let now = self.clock.unix_ms() / 1000;
        for entry in entries.into_iter().take(SWEEP_LOOK) {
            // Only a name an install makes: no other file of the folder,
            // whatever it starts with.
            if !is_partial_name(&entry.name) {
                continue;
            }
            let path = format!("{version_dir}/{}", entry.name);
            if !is_plain_path(&path) || path == plan.partial {
                continue;
            }
            let Ok(stat) = seen.fs.lstat(&path).await else {
                continue;
            };
            // A time ahead of now is never old.
            let old = stat
                .entry
                .modified
                .is_some_and(|since| now.saturating_sub(since) >= PARTIAL_AGE_SECS);
            // The removal goes over the connection the file was looked at on,
            // and only while what the user confirmed holds: the same login and
            // the same guard.
            if stat.entry.kind == EntryKind::File && file_owned(&stat, &plan.account) && old {
                if self.still_confirmed(confirmed).await.is_err() {
                    return;
                }
                let _ = Self::run_fenced(seen, &sweep_argv(&path)).await;
            }
        }
    }

    /// Runs `path version`. The staged file's run goes under the fence; the
    /// final run of the published helper writes nothing and does not.
    async fn verdict(&self, seen: &Seen, path: &str, fenced: bool) -> ExecVerdict {
        let ran = if fenced {
            Self::run_fenced(seen, &version_argv(path)).await
        } else {
            Self::run(seen.link.as_ref(), &version_argv(path)).await
        };
        match ran {
            Ok(output) if !output.truncated => {
                exec_verdict(&self.version, output.code, &output.stdout, &output.stderr)
            }
            Err(ExecError::Spawn(text)) => exec_verdict(&self.version, None, b"", text.as_bytes()),
            Ok(_) | Err(_) => ExecVerdict::Bad,
        }
    }

    /// Links the partial to the target, which the server refuses while
    /// anything is there. A server without [`HARDLINK`] is said as such, the
    /// cause the adapter's error carries through its own cleanup. O(1)
    /// requests.
    async fn publish(seen: &Seen, stage: &mut Option<Box<dyn ProjectStage>>) -> Published {
        let Some(held) = stage.take() else {
            return Published::Failed { left: false };
        };
        match held.publish_linked(&seen.plan.path).await {
            Ok(removed) => {
                if !removed {
                    // A second name of the published helper: a later sweep
                    // removes it once it is old.
                    tracing::warn!("the staged name of a published guard helper remains");
                }
                Published::Done
            }
            // The adapter says in its error when it could not remove the
            // staged file, and where it is.
            Err(error) => {
                let left = may_remain(&error);
                match error {
                    FsError::AlreadyExists(_) => Published::Taken { left },
                    FsError::Unsupported(_) => Published::Unsupported { left },
                    _ => Published::Failed { left },
                }
            }
        }
    }
}

/// The adapter's error says its own cleanup failed: the staged file may remain.
fn may_remain(error: &FsError) -> bool {
    error.to_string().contains(crate::ports::STAGE_MAY_REMAIN)
}

/// `outcome`, naming the partial when `event` says the step left it behind.
fn left_behind(event: &Event, partial: &str, outcome: InstallOutcome) -> InstallOutcome {
    if event.left_partial() {
        InstallOutcome::Left {
            path: partial.to_owned(),
            cause: Box::new(outcome),
        }
    } else {
        outcome
    }
}

/// The noexec mark of a plan: the login, account, version and path it holds.
fn noexec_mark(plan: &Plan) -> Unsupported {
    Unsupported {
        binding: plan.binding.clone(),
        account: plan.account.clone(),
        version: plan.version.clone(),
        path: plan.path.clone(),
    }
}

/// What the install does on the host, in the order it does it, as the dialog
/// lists it and the record keeps it: every request that changes the host and
/// every command, from the same words and constants the steps run, with the
/// staged write as the file adapter says it runs. The partial file is named by
/// [`NEW_PARTIAL`]. O(folders + length of the paths).
fn steps(seen: &Seen) -> Vec<HostAction> {
    let plan = &seen.plan;
    let version_dir = plan.folders.last().unwrap_or(&plan.home);
    let partial = format!("{version_dir}/{}", partial_name(NEW_PARTIAL));
    let old = format!("{version_dir}/{}", partial_name(OLD_PARTIAL));
    let path = &plan.path;
    let mut steps: Vec<HostAction> = plan
        .folders
        .iter()
        .map(|folder| {
            HostAction::new(
                Transport::Sftp,
                format!("mkdir {folder}, mode {DIR_MODE:04o}"),
            )
            .when("only if it is missing")
        })
        .collect();
    steps.push(
        HostAction::new(Transport::Exec, sweep_argv(&old).join(" ")).when(format!(
            "for each file an earlier install left whose name is exactly that, with \
             {PARTIAL_DIGITS} lower-case hex digits and nothing after them, at least {} minutes \
             old, a regular file of the account, never a link",
            PARTIAL_AGE_SECS / 60
        )),
    );
    steps.extend(
        seen.fs
            .staged_write_actions(&partial, plan.size, Some(FILE_MODE)),
    );
    steps.extend([
        HostAction::new(
            Transport::Sftp,
            format!("chmod {FILE_MODE:04o} {partial}, through its open handle"),
        ),
        HostAction::new(Transport::Sftp, format!("close {partial}")),
        HostAction::new(
            Transport::Sftp,
            format!(
                "read {partial} back and compare its SHA-256 with sha256:{}",
                plan.sha256
            ),
        ),
        HostAction::new(Transport::Exec, version_argv(&partial).join(" ")),
    ]);
    steps.extend([
        HostAction::new(Transport::Sftp, format!("{HARDLINK} {partial} {path}")).when(format!(
            "only if nothing is at {path}: the server refuses the link if anything is there by \
             then, and the install stops and leaves it"
        )),
        HostAction::new(Transport::Sftp, format!("remove {partial}")).when(format!(
            "right after the link, while {partial} and {path} still show the same file"
        )),
    ]);
    steps.extend([
        HostAction::new(Transport::Exec, version_argv(path).join(" ")),
        HostAction::new(Transport::Sftp, format!("remove {partial}")).when(
            "only if the install stops after the file was created and the file is still there",
        ),
    ]);
    steps
}

/// The read-only lookups, in summary: what the offer and the install read
/// from the host and the locator runs, none of which changes it. O(folders).
fn lookups(plan: &Plan) -> Vec<HostAction> {
    let version_dir = plan.folders.last().unwrap_or(&plan.home);
    let guard = plan
        .folders
        .get(HELPER_FOLDER.split('/').count() - 1)
        .unwrap_or(&plan.home);
    let partial = format!("{version_dir}/{}", partial_name(NEW_PARTIAL));
    let path = &plan.path;
    let again = "before this dialog, and again when the install starts";
    vec![
        HostAction::new(Transport::Exec, UNAME.join(" ")).when(again),
        HostAction::new(Transport::Exec, ID.join(" ")).when(again),
        HostAction::new(
            Transport::Sftp,
            "realpath . and realpath of the home folder",
        )
        .when(again),
        HostAction::new(
            Transport::Sftp,
            format!(
                "lstat {} and each folder down to {version_dir}, and {path}",
                plan.home
            ),
        ),
        HostAction::new(
            Transport::Sftp,
            format!(
                "list {guard} for older versions, and {version_dir} for earlier partial files, \
                 each looked at with lstat"
            ),
        ),
        HostAction::new(
            Transport::Sftp,
            format!(
                "lstat {path} again when the install starts: anything there stops it before \
                 anything is written; stat {partial} while it is written, and lstat {partial} \
                 and {path} after the link"
            ),
        ),
        HostAction::new(Transport::Exec, version_argv(path).join(" ")).when(format!(
            "before this dialog, only when a file of the account is at {path}"
        )),
    ]
}

/// What a failed file read of `see` says: a Windows host for an SFTP server
/// that cannot serve the read, otherwise as [`failed`].
fn map_open(link: &dyn InstallLink, error: &FsError) -> Unavailable {
    match error {
        FsError::Unsupported(_) => Unavailable::WindowsHost,
        _ => failed(link),
    }
}

/// What a failed step of `see` on `link` says: the host is not connected only
/// when the SSH connection is closed. A step that failed on an open connection
/// (a timeout, a refused or busy channel, an SFTP error, an odd answer) leaves
/// the helper unchecked, for Check again over the same connection.
fn failed(link: &dyn InstallLink) -> Unavailable {
    if link.is_open() {
        Unavailable::Unchecked
    } else {
        Unavailable::NoLink
    }
}

/// What the user can do about a host with no verified helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cure {
    /// The install of this version, or the update from an older one: both
    /// create the helper's file in a version folder of its own.
    Install {
        update: bool,
    },
    /// Remove what stands at the helper's path by hand, then check again.
    Remove,
    Nothing,
}

/// What a read-only look at the host found where no verified helper is.
enum Look {
    /// What the host shows now, said before any kept mark: an unsafe folder,
    /// a look that failed.
    Shown(Unavailable),
    /// Something is at the helper's path. `fact`: whether its reported
    /// attributes fit a helper ([`file_fact`]). `seen`: what the look saw, to
    /// tell the same file again.
    Occupied { fact: Fact, seen: FsStat },
    /// No file: why, and whether an older version is there.
    Missing(Unavailable, bool),
}

/// Whether two looks at a path show the same file. SFTP v3 has no inode, so
/// the kind, owner, mode, size and modification time tell it, and each must be
/// reported by both looks: an attribute missing on either side is unknown and
/// never equal, and a look that failed shows nothing. O(1).
fn same_file(first: Option<&FsStat>, again: Option<&FsStat>) -> bool {
    fn tells(stat: &FsStat) -> Option<(EntryKind, u32, u32, u64, u64)> {
        Some((
            reported(stat.entry.kind)?,
            stat.entry.uid?,
            stat.entry.mode?,
            stat.known_size?,
            stat.entry.modified?,
        ))
    }
    match (first.and_then(tells), again.and_then(tells)) {
        (Some(first), Some(again)) => first == again,
        _ => false,
    }
}

/// What the reported attributes of a path establish about one requirement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fact {
    /// Every attribute it needs was reported, and each fits.
    Holds,
    /// A reported attribute rules it out.
    Fails,
    /// Nothing reported rules it out, and an attribute it needs was left out.
    Unknown,
}

/// The fact from checks of reported attributes: one that fails rules it
/// out, whatever else was left out; all reported and fitting hold. O(n).
fn fact_of(checks: &[Option<bool>]) -> Fact {
    if checks.contains(&Some(false)) {
        Fact::Fails
    } else if checks.iter().all(Option::is_some) {
        Fact::Holds
    } else {
        Fact::Unknown
    }
}

/// The type the server reported, `None` when it left it out or its
/// attributes could not be read.
fn reported(kind: EntryKind) -> Option<EntryKind> {
    (!matches!(kind, EntryKind::Unknown | EntryKind::NoAccess)).then_some(kind)
}

/// Whether a folder on the way to the helper is safe: a folder, not a link,
/// of the account, with no group or other write bit. O(1).
fn folder_fact(stat: &FsStat, account: &str) -> Fact {
    fact_of(&[
        reported(stat.entry.kind).map(|kind| kind == EntryKind::Dir),
        stat.entry.uid.map(|uid| uid.to_string() == account),
        stat.entry.mode.map(|mode| mode & 0o022 == 0),
    ])
}

/// Whether the file at the helper's path may be run as the helper: a regular
/// file of the account, with no group or other write bit, executable by its
/// owner and not empty, as the locator requires. O(1).
fn file_fact(stat: &FsStat, account: &str) -> Fact {
    fact_of(&[
        reported(stat.entry.kind).map(|kind| kind == EntryKind::File),
        stat.entry.uid.map(|uid| uid.to_string() == account),
        stat.entry.mode.map(|mode| mode & 0o022 == 0),
        stat.entry.mode.map(|mode| mode & 0o100 != 0),
        stat.known_size.map(|size| size > 0),
    ])
}

/// A file of the account. O(1).
fn file_owned(stat: &FsStat, account: &str) -> bool {
    stat.entry.uid.is_some_and(|uid| uid.to_string() == account)
}

impl ExpectedHelper for HelperInstaller {
    fn expected<'a>(
        &'a self,
        host: &'a HostId,
    ) -> BoxFuture<'a, Result<super::core::Expected, Unavailable>> {
        Box::pin(async move {
            // The launch gate says what `status` says: one diagnosis.
            let seen = self.see(host).await?;
            let found = self.diagnose(&seen).await;
            if !self.on_target(host, &seen.plan.binding).await {
                return Err(Unavailable::Unchecked);
            }
            match found {
                Ok(_) => Ok(expected(seen.target, &seen.bundled)),
                Err((why, _)) => Err(why),
            }
        })
    }
}
