// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The guard helper that is already on a saved host: verified, then its hook
//! journal streamed (ADR 0037, ADR 0045).
//!
//! Installing the helper is a user action of its own (ADR 0045, "Installing
//! and checking the version") and is not here: it is
//! `guard_broker::HelperInstaller`. This module only uses a helper
//! that an install put in the one place the ADR names, and only after it
//! checked it:
//!
//! - **Where.** `<home>/.local/share/tauminus/guard/<version>/tauminus`,
//!   with `<home>` read by SFTP `realpath` and `<version>` the helper version
//!   this app is built with. Nothing is looked up on a `PATH` (`command -v`
//!   would find what a project folder puts there), and `~` is never expanded:
//!   the path is absolute and passes [`is_plain_path`], or no helper is known.
//! - **What it is.** An SFTP `lstat` of each folder from the home down to the
//!   helper's own (six) says a real directory of the account with no group or
//!   other write bit, since whoever could write into one could replace what is
//!   below it. An `lstat` of the file says a regular file of the account, not
//!   empty, with an owner execute bit, no group or other write bit and a
//!   modification time. Then `<path> version` is run on the same authorized
//!   link, and its one line must be `tauminus-guard <version> protocol <n>` with
//!   both equal to this app's. Anything else, a missing file, a link, another
//!   owner, another version or protocol, means no helper: it is neither run nor
//!   planned. (A home that is group-writable therefore has none.)
//! - **When.** Over the link the saved host already has open and authorized.
//!   Nothing here logs in or prompts ([`SshHosts::agent_link`]).
//!
//! The verdict is kept per host with the connection it was made over and the
//! host's admission epoch, so a reconnect or an edit of the host asks again. A
//! helper found is trusted for [`RECHECK_AFTER`] (30 s): after that its
//! folders and file are looked at again by `lstat`, including the size and the
//! modification time, and a difference forgets the verdict and asks again. A
//! journal open looks at once, right before it runs the file. "None" is asked
//! again after a wait that grows ([`NO_HELPER_TTL`] doubling), since an install
//! may have happened. A probe that could not finish (an SFTP or exec error, or
//! the timeout) says nothing about the host and is not kept: the next ask
//! probes again. One probe runs per host at a time, bounded by
//! [`PROBE_TIMEOUT`] and a 1 KiB output cap.
//!
//! The trust root is the Unix account of the host: the checks keep other
//! accounts, and a path that a folder or a link could redirect, from standing in
//! for the helper, and they cannot keep out a program that runs as the account
//! itself, which can replace the file between a look and a run. What the helper's
//! journal says is advisory for the same reason (ADR 0038).
//!
//! The journal stream is `<path> journal [--generation <n> --offset <n>]` on
//! one exec channel with no PTY, whose stdin stays open: the helper stops when
//! it closes. One stream per host. It reads only when the reader asks for the
//! next bytes, so a full channel holds back the exec channel and never a hook.
//! It ends when the link is lost, the host is disabled or its sign-in changes.

use super::{
    AgentLink, ExecError, ExecRequest, HostId, Instant, OpenClass, PROBE_TIMEOUT, SshHosts,
    run_exec_command, snapshot_env,
};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tauminus_domain::HostRef;
use tauminus_domain::agent_journal::{
    HELPER_FILE, HELPER_FOLDER, HELPER_PROTOCOL, HELPER_VERSION, Position,
};
use tauminus_domain::agent_launch::is_plain_path;

use crate::ports::{
    AgentEventSource, BoxFuture, EntryKind, EventSourceError, HelperLocator, JournalStream,
    Located, RemoteMetadata, SshConnection, TerminalEvent, TerminalStream,
};

/// How long "no usable helper" holds before the host is asked again, the first
/// time. Each "none" in a row doubles it up to [`NO_HELPER_TTL_MAX`] (1 min, 2,
/// 4, 8, then 10 min), so a host that has no helper is not probed every minute
/// for good; a helper found starts it again.
const NO_HELPER_TTL: Duration = Duration::from_secs(60);
const NO_HELPER_TTL_MAX: Duration = Duration::from_secs(600);
/// The version line is short.
const VERSION_OUTPUT: usize = 1024;

/// How long a helper found is trusted before its file and its folders are
/// looked at again: a verdict is not good for the life of a connection. The
/// hook of a launch is planned from a verdict at most this old, so the helper
/// can change on the host for up to this long, and a journal open looks again at
/// once.
const RECHECK_AFTER: Duration = Duration::from_secs(30);

/// A helper found on a host: where it is, and the file as it was checked. The
/// size and the modification time are what tell a file that was replaced (SFTP
/// v3 has no inode). A server that leaves the modification time out still gets
/// its helper verified by a `version` run, but the verdict is not kept: with no
/// time to tell a replaced file by, each look runs `version` again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    home: String,
    path: String,
    uid: u32,
    mode: u32,
    len: u64,
    mtime: Option<u64>,
}

/// A verdict that still holds: the helper found, or "none" that is not stale.
struct Known(Option<Found>);

/// What the kept verdict of a host says now.
enum Lookup {
    /// Good: the connection and the epoch are the same and it is not old.
    Fresh(Known),
    /// A helper found, past [`RECHECK_AFTER`]: look at its file again.
    Recheck(Found),
    Miss,
}

/// What one probe of a host said, and what it was made over.
struct Verdict {
    connection: Weak<dyn SshConnection>,
    epoch: u64,
    at: Instant,
    /// When the file of a helper found was last looked at.
    checked: Instant,
    found: Option<Found>,
    /// "None" verdicts in a row on this connection, this one included.
    misses: u32,
}

/// How long the `misses`-th "no helper" in a row holds. O(1).
fn no_helper_wait(misses: u32) -> Duration {
    NO_HELPER_TTL
        .saturating_mul(1_u32 << misses.saturating_sub(1).min(10))
        .min(NO_HELPER_TTL_MAX)
}

/// The helper state of the saved hosts: verdicts, the probe gate of each host
/// and the hosts that have a journal stream open.
#[derive(Default)]
pub(super) struct Helpers {
    verdicts: Mutex<HashMap<HostId, Verdict>>,
    /// How many times each host's verdict was forgotten. A look stores its
    /// verdict only if no forget came since it began, so a look that started
    /// before an install recorded what it saw never puts back a verdict from
    /// before it. Locked inside `verdicts`, never alone around it.
    forgets: Mutex<HashMap<HostId, u64>>,
    gates: Mutex<HashMap<HostId, Arc<tokio::sync::Mutex<()>>>>,
    streams: Arc<Mutex<HashSet<HostId>>>,
}

impl Helpers {
    fn gate(&self, host: &HostId) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(
            self.gates
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(host.clone())
                .or_default(),
        )
    }

    /// What the verdict kept for this connection and epoch says, if there is one.
    fn current(&self, host: &HostId, connection: &Arc<dyn SshConnection>, epoch: u64) -> Lookup {
        let verdicts = self.verdicts.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(verdict) = verdicts.get(host) else {
            return Lookup::Miss;
        };
        let same = verdict
            .connection
            .upgrade()
            .is_some_and(|known| super::same_connection(&known, connection));
        if !same || verdict.epoch != epoch {
            return Lookup::Miss;
        }
        match &verdict.found {
            Some(found) if verdict.checked.elapsed() >= RECHECK_AFTER => {
                Lookup::Recheck(found.clone())
            }
            Some(_) => Lookup::Fresh(Known(verdict.found.clone())),
            None if verdict.at.elapsed() < no_helper_wait(verdict.misses) => {
                Lookup::Fresh(Known(None))
            }
            None => Lookup::Miss,
        }
    }

    /// The file of the helper found was looked at again and is the same.
    fn touch(&self, host: &HostId) {
        if let Some(verdict) = self
            .verdicts
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_mut(host)
        {
            verdict.checked = Instant::now();
        }
    }

    /// The forgets of `host` so far: what a look keeps to store its verdict.
    fn generation(&self, host: &HostId) -> u64 {
        self.forgets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(host)
            .copied()
            .unwrap_or(0)
    }

    /// Keeps the verdict of a look that began at `generation`, unless the host's
    /// verdict was forgotten since: then the look's answer was for its caller
    /// only, and the next look asks the host again.
    fn store(
        &self,
        host: &HostId,
        connection: &Arc<dyn SshConnection>,
        (epoch, generation): (u64, u64),
        found: Option<Found>,
    ) {
        let mut verdicts = self.verdicts.lock().unwrap_or_else(PoisonError::into_inner);
        if self.generation(host) != generation {
            return;
        }
        // "None" in a row on the same connection and epoch count up; a helper
        // found, or another connection, starts again.
        let misses = match (&found, verdicts.get(host)) {
            (None, Some(before))
                if before.found.is_none()
                    && before.epoch == epoch
                    && before
                        .connection
                        .upgrade()
                        .is_some_and(|known| super::same_connection(&known, connection)) =>
            {
                before.misses.saturating_add(1)
            }
            (None, _) => 1,
            (Some(_), _) => 0,
        };
        verdicts.insert(
            host.clone(),
            Verdict {
                connection: Arc::downgrade(connection),
                epoch,
                at: Instant::now(),
                checked: Instant::now(),
                found,
                misses,
            },
        );
    }

    fn forget(&self, host: &HostId) {
        let mut verdicts = self.verdicts.lock().unwrap_or_else(PoisonError::into_inner);
        verdicts.remove(host);
        *self
            .forgets
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(host.clone())
            .or_default() += 1;
    }
}

/// What the attributes of one entry on the way to the helper say.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Fit<T> {
    /// Every attribute the check needs is there, and they fit.
    Fits(T),
    /// An attribute the server reported rules the entry out.
    RuledOut,
    /// The server left out an attribute the check needs.
    Unreported,
}

/// Whether the file's attributes are those of a helper this account may run: a
/// regular file of the account, with no group or other write bit and an owner
/// execute bit, not empty. The kind rules out on its own; the owner, the mode
/// and the size must be reported to say more. The modification time is kept
/// when the server reports it, and is not needed to run `version`. O(1).
fn trusted(meta: &RemoteMetadata, uid: u32) -> Fit<Found> {
    // A type the server left out rules nothing out.
    if matches!(meta.kind, EntryKind::Unknown | EntryKind::NoAccess) {
        return Fit::Unreported;
    }
    if meta.kind != EntryKind::File {
        return Fit::RuledOut;
    }
    let (Some(owner), Some(mode), Some(len)) = (meta.owner, meta.mode, meta.len) else {
        return Fit::Unreported;
    };
    if owner == uid && mode & 0o022 == 0 && mode & 0o100 != 0 && len > 0 {
        Fit::Fits(Found {
            home: String::new(),
            path: String::new(),
            uid,
            mode,
            len,
            mtime: meta.mtime,
        })
    } else {
        Fit::RuledOut
    }
}

/// Whether a folder on the way to the helper is one only the account can
/// change: a real directory (lstat does not follow a link), owned by the
/// account, with no group or other write bit. Another party that could write
/// into it could replace what is below it. O(1).
fn trusted_dir(meta: &RemoteMetadata, uid: u32) -> Fit<()> {
    // A type the server left out rules nothing out.
    if matches!(meta.kind, EntryKind::Unknown | EntryKind::NoAccess) {
        return Fit::Unreported;
    }
    if meta.kind != EntryKind::Dir {
        return Fit::RuledOut;
    }
    let (Some(owner), Some(mode)) = (meta.owner, meta.mode) else {
        return Fit::Unreported;
    };
    if owner == uid && mode & 0o022 == 0 {
        Fit::Fits(())
    } else {
        Fit::RuledOut
    }
}

/// The folders from the home down to the helper's own: six at most.
fn folders(home: &str) -> [String; 6] {
    let home = home.trim_end_matches('/');
    let local = format!("{home}/.local");
    let share = format!("{local}/share");
    let tauminus = format!("{share}/tauminus");
    let guard = format!("{tauminus}/guard");
    let version = format!("{guard}/{HELPER_VERSION}");
    [home.to_owned(), local, share, tauminus, guard, version]
}

/// What the folders and the file of the helper's place say, by lstat.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Place {
    /// The server said no such file, for the file or a folder on the way.
    Absent,
    /// A reported attribute rules the file or a folder out.
    RuledOut,
    /// The server left out an attribute the check needs.
    Unreported,
    /// A file fit to be asked its version.
    Fits(Found),
}

/// Looks at the folders and then the file of the helper under `home` by
/// lstat, one call each (seven in all), and says what the file is if all are
/// as they must be. A link, another owner or a group or other write bit anywhere
/// rules it out. `Err`: a look failed, so nothing is known.
async fn check_file(
    sftp: &dyn crate::ports::SftpPort,
    home: &str,
    path: &str,
    uid: u32,
) -> Result<Place, ()> {
    for folder in folders(home) {
        let Some(meta) = sftp.snapshot_metadata(&folder).await.map_err(drop)? else {
            return Ok(Place::Absent);
        };
        match trusted_dir(&meta, uid) {
            Fit::Fits(()) => {}
            Fit::RuledOut => return Ok(Place::RuledOut),
            Fit::Unreported => return Ok(Place::Unreported),
        }
    }
    let Some(meta) = sftp.snapshot_metadata(path).await.map_err(drop)? else {
        return Ok(Place::Absent);
    };
    Ok(match trusted(&meta, uid) {
        Fit::Fits(found) => Place::Fits(Found {
            home: home.to_owned(),
            path: path.to_owned(),
            ..found
        }),
        Fit::RuledOut => Place::RuledOut,
        Fit::Unreported => Place::Unreported,
    })
}

/// What one look for the helper of a host found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Probe {
    /// A helper in its place that runs and says this app's version.
    Found(Found),
    /// Confirmed absence: the server said no such file for the helper's file
    /// or a folder on the way. The only "none" that is kept.
    Absent,
    /// Something is there and is definitively not a helper this app runs: a
    /// reported attribute rules it out, or its `version` run ended with
    /// another line or exit status. Never kept.
    Unusable,
    /// Something is there and could not be verified: an attribute the check
    /// needs was not reported, or the path is not a plain word. Never kept.
    Inconclusive,
    /// A step of the look failed or ran out of time: nothing is known.
    Failed,
}

/// The line `tauminus-guard version` prints, as this app expects it.
fn expected_version_line() -> String {
    format!("tauminus-guard {HELPER_VERSION} protocol {HELPER_PROTOCOL}\n")
}

impl SshHosts {
    /// The verified helper on the host `link` reaches, from the verdict kept
    /// for this connection and epoch or from one probe. At most one probe runs
    /// for a host at a time: a second caller waits and reads its verdict.
    async fn verified_helper(&self, link: &AgentLink) -> Option<Found> {
        match self.look_for_helper(link).await {
            Probe::Found(found) => Some(found),
            Probe::Absent | Probe::Unusable | Probe::Inconclusive | Probe::Failed => None,
        }
    }

    /// As [`Self::verified_helper`], telling a host that has no usable helper
    /// from a look that failed. Only a helper found with a modification time
    /// and a confirmed absence are kept: an unusable or unverifiable file is
    /// looked at again by the next caller, so no verdict on a file outlives the
    /// look that made it.
    async fn look_for_helper(&self, link: &AgentLink) -> Probe {
        let epoch = *link.mode.borrow();
        let gate = self.helpers.gate(&link.host);
        let _one_probe = gate.lock().await;
        let generation = self.helpers.generation(&link.host);
        match self.helpers.current(&link.host, &link.connection, epoch) {
            Lookup::Fresh(Known(Some(found))) => return Probe::Found(found),
            Lookup::Fresh(Known(None)) => return Probe::Absent,
            // A helper trusted for [`RECHECK_AFTER`]: its folders and file are
            // looked at again, and a difference forgets it and asks again.
            Lookup::Recheck(found) => {
                if self.still_the_same(link, &found).await {
                    self.helpers.touch(&link.host);
                    return Probe::Found(found);
                }
            }
            Lookup::Miss => {}
        }
        let probe = tokio::time::timeout(PROBE_TIMEOUT, self.probe_helper(link))
            .await
            .unwrap_or(Probe::Failed);
        let found = match &probe {
            Probe::Found(found) if found.mtime.is_some() => Some(found.clone()),
            Probe::Absent => None,
            Probe::Found(_) | Probe::Unusable | Probe::Inconclusive | Probe::Failed => {
                return probe;
            }
        };
        self.helpers
            .store(&link.host, &link.connection, (epoch, generation), found);
        probe
    }

    /// Looks for the helper in the one place the ADR names and checks it. Reads
    /// the host and runs only `<path> version`. A file that is not a trusted
    /// helper, or a run that exits with another status or line, is
    /// [`Probe::Unusable`]; a file whose attributes were not all reported is
    /// [`Probe::Inconclusive`]; a step that fails is [`Probe::Failed`]. Only the
    /// server's "no such file" is [`Probe::Absent`].
    async fn probe_helper(&self, link: &AgentLink) -> Probe {
        let channels = self.exec_channels(&link.host, &link.connection);
        let Ok((sftp, env)) = snapshot_env(&channels, &link.connection).await else {
            return Probe::Failed;
        };
        // The home folder as the server's own `realpath` gives it, which is also
        // how an install found the path to put the helper at (ADR 0045), and not
        // what `$HOME` says: a link in it is resolved, so the path names a real
        // folder of the account. `$HOME` is used for the uid only.
        let Ok(home) = sftp.canonicalize(".").await else {
            return Probe::Failed;
        };
        // A home that is no plain path: no helper is run from it, and nothing
        // was looked at, so it is no verdict on any file.
        let Some(path) = helper_path(&home) else {
            return Probe::Inconclusive;
        };
        let found = match check_file(sftp.as_ref(), &home, &path, env.uid).await {
            Ok(Place::Fits(found)) => found,
            Ok(Place::Absent) => return Probe::Absent,
            Ok(Place::RuledOut) => return Probe::Unusable,
            Ok(Place::Unreported) => return Probe::Inconclusive,
            Err(()) => return Probe::Failed,
        };
        let mut request =
            ExecRequest::new(vec![path, "version".into()]).limited(VERSION_OUTPUT, PROBE_TIMEOUT);
        let Ok(command) = super::remote_command(&request) else {
            return Probe::Inconclusive;
        };
        let Ok(output) = run_exec_command(
            &channels,
            OpenClass::Regular,
            &link.connection,
            &command,
            &mut request,
            None,
            None,
        )
        .await
        else {
            return Probe::Failed;
        };
        // A run the server reported no exit status for (a signal, or a channel
        // that closed first) says nothing about the file: it is not a verdict
        // that the file fails its check, which would have the user remove it.
        let Some(code) = output.code else {
            return Probe::Failed;
        };
        if code == 0 && !output.truncated && output.stdout == expected_version_line().as_bytes() {
            Probe::Found(found)
        } else {
            Probe::Unusable
        }
    }

    /// Whether a file stands where the helper belongs, by one `lstat` over SFTP,
    /// for a caller that found no verified helper and must tell a host that has
    /// none from a probe that failed.
    async fn helper_presence(&self, link: &AgentLink) -> Presence {
        let channels = self.exec_channels(&link.host, &link.connection);
        let look = async {
            let sftp = super::open_sftp(&channels.opens, OpenClass::Regular, &link.connection)
                .await
                .ok()?;
            let home = sftp.canonicalize(".").await.ok()?;
            // A home that is no plain path has no helper: none is run from it.
            let Some(path) = helper_path(&home) else {
                return Some(Ok(None));
            };
            Some(sftp.snapshot_metadata(&path).await)
        };
        match tokio::time::timeout(PROBE_TIMEOUT, look).await {
            Ok(Some(Ok(None))) => Presence::Absent,
            Ok(Some(Ok(Some(_)))) => Presence::Present,
            _ => Presence::Unknown,
        }
    }

    /// Checks again, right before it is run, that the file is the one that was
    /// verified: the same owner, mode and size. The host may have changed it
    /// since the version was read. A difference forgets the verdict.
    async fn still_the_same(&self, link: &AgentLink, found: &Found) -> bool {
        let channels = self.exec_channels(&link.host, &link.connection);
        let same = async {
            let sftp = super::open_sftp(&channels.opens, OpenClass::Regular, &link.connection)
                .await
                .ok()?;
            let now = check_file(sftp.as_ref(), &found.home, &found.path, found.uid)
                .await
                .ok()?;
            Some(now == Place::Fits(found.clone()))
        };
        let same = tokio::time::timeout(PROBE_TIMEOUT, same)
            .await
            .ok()
            .flatten()
            .unwrap_or(false);
        if !same {
            self.helpers.forget(&link.host);
        }
        same
    }

    /// Opens the journal stream of the host over `link` from the stored
    /// position: the verified helper's `journal` on one exec channel, with its
    /// stdin left open. One stream per host.
    async fn open_journal(
        &self,
        link: AgentLink,
        from: Option<Position>,
    ) -> Result<Box<dyn JournalStream>, EventSourceError> {
        let found = self.verified_helper(&link).await.ok_or_else(|| {
            EventSourceError::Refused(
                "no verified guard helper on this host: it is not installed, or its version or protocol is not this app's"
                    .into(),
            )
        })?;
        if !self.still_the_same(&link, &found).await {
            return Err(EventSourceError::Refused(
                "the guard helper on this host changed since it was verified".into(),
            ));
        }
        let slot = StreamSlot::take(&self.helpers.streams, &link.host)?;
        let mut words = vec![found.path, "journal".to_owned()];
        if let Some(position) = from {
            words.extend([
                "--generation".to_owned(),
                position.generation.to_string(),
                "--offset".to_owned(),
                position.offset.to_string(),
            ]);
        }
        let command = super::remote_command(&ExecRequest::new(words))
            .map_err(|error| EventSourceError::Failed(exec_text(&error)))?;
        let stream =
            tokio::time::timeout(PROBE_TIMEOUT, link.connection.open_stdout_control(&command))
                .await
                .map_err(|_| {
                    EventSourceError::Failed("the journal stream did not open in time".into())
                })?
                .map_err(|error| EventSourceError::Failed(error.to_string()))?;
        let signed = link.sign_in.clone();
        Ok(Box::new(SshJournal {
            stream,
            revoked: Box::pin(link.revoked()),
            signed: Box::pin(async move {
                match signed {
                    Some(key) => key.sign_in_changed().await,
                    None => std::future::pending().await,
                }
            }),
            _slot: slot,
        }))
    }
}

/// What one `lstat` of the helper's place found.
enum Presence {
    /// The server said the file is not there.
    Absent,
    /// Something is there and was not verified.
    Present,
    /// The look failed or timed out: nothing is known.
    Unknown,
}

/// The helper's absolute path under `home`, or `None` when it is not plain: a
/// home with a space or a quote could not be run without quoting, and one with
/// an `=` would be read by `env` as an assignment (see [`is_plain_path`]).
fn helper_path(home: &str) -> Option<String> {
    let path = format!(
        "{}/{HELPER_FOLDER}/{HELPER_VERSION}/{HELPER_FILE}",
        home.trim_end_matches('/')
    );
    is_plain_path(&path).then_some(path)
}

fn exec_text(error: &ExecError) -> String {
    match error {
        ExecError::Unreachable(_) => "the host could not be reached".to_owned(),
        ExecError::TimedOut => "the host did not answer in time".to_owned(),
        _ => "the command could not be started on the host".to_owned(),
    }
}

/// The right to read one host's journal, held while its stream is open.
struct StreamSlot {
    open: Arc<Mutex<HashSet<HostId>>>,
    host: HostId,
}

impl StreamSlot {
    fn take(open: &Arc<Mutex<HashSet<HostId>>>, host: &HostId) -> Result<Self, EventSourceError> {
        if open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(host.clone())
        {
            Ok(Self {
                open: Arc::clone(open),
                host: host.clone(),
            })
        } else {
            Err(EventSourceError::Busy)
        }
    }
}

impl Drop for StreamSlot {
    fn drop(&mut self) {
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.host);
    }
}

/// The journal's bytes as the helper prints them. Dropping it asks the channel
/// to end, which closes the helper's stdin and stops it.
struct SshJournal {
    stream: TerminalStream,
    revoked: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>,
    signed: std::pin::Pin<Box<dyn Future<Output = ()> + Send>>,
    _slot: StreamSlot,
}

impl JournalStream for SshJournal {
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, EventSourceError>> {
        Box::pin(async move {
            loop {
                tokio::select! {
                    biased;
                    () = &mut self.revoked => {
                        return Err(EventSourceError::Failed(
                            "the host was disabled or changed".into(),
                        ));
                    }
                    () = &mut self.signed => {
                        return Err(EventSourceError::Failed(
                            "the sign-in of the host changed".into(),
                        ));
                    }
                    event = self.stream.events.recv() => match event {
                        Some(TerminalEvent::Output(bytes)) if !bytes.is_empty() => {
                            return Ok(Some(bytes));
                        }
                        Some(TerminalEvent::Output(_) | TerminalEvent::Drawn) => {}
                        // The link dropped, or the helper ended cleanly: the
                        // stream is over, and a reader opens another from its
                        // position.
                        Some(
                            TerminalEvent::Lost
                            | TerminalEvent::Closed
                            | TerminalEvent::Exited { code: Some(0) },
                        )
                        | None => return Ok(None),
                        Some(TerminalEvent::Exited { code }) => {
                            return Err(EventSourceError::Failed(format!(
                                "the guard helper's journal ended with status {}",
                                code.map_or_else(|| "unknown".to_owned(), |c| c.to_string())
                            )));
                        }
                    },
                }
            }
        })
    }
}

impl Drop for SshJournal {
    fn drop(&mut self) {
        self.stream.terminator.terminate();
    }
}

/// The broker's exec channel over the saved hosts (ADR 0045, "When a broker
/// runs"): the verified helper's `broker --socket <path>` on one channel with no
/// PTY, stdin left open, which the helper reads for as long as it lives.
///
/// The socket is `<base>/tauminus/guard/<device>-<host>.sock`. `<base>` is
/// `$XDG_RUNTIME_DIR` when the host's login sets it to an absolute path, else
/// `<home>/.local/state`. `<device>` and `<host>` are the first 16 hex digits of
/// the SHA-256 of this device's id and of the saved host's id, so two devices,
/// or two saved hosts that reach one account, get separate sockets.
pub struct SshBroker {
    hosts: Arc<SshHosts>,
    device: String,
}

impl SshBroker {
    /// `device` is this desktop's stable id; only its digest reaches a host.
    #[must_use]
    pub fn new(hosts: Arc<SshHosts>, device: &str) -> Self {
        Self {
            hosts,
            device: digest16(device),
        }
    }

    /// The socket path for `host`, `None` when it would not be a plain path.
    fn socket(&self, base: &str, host: &HostId) -> Option<String> {
        let socket = format!(
            "{}/tauminus/guard/{}-{}.sock",
            base.trim_end_matches('/'),
            self.device,
            digest16(host.as_str())
        );
        is_plain_path(&socket).then_some(socket)
    }
}

impl std::fmt::Debug for SshBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshBroker").finish_non_exhaustive()
    }
}

/// The first 16 lower-case hex digits of the SHA-256 of `text`. O(n).
fn digest16(text: &str) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(text.as_bytes())
        .iter()
        .take(8)
        .fold(String::new(), |mut out, byte| {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// Ends the channel when the host is disabled or its sign-in changes, and
/// when the stream is dropped: the helper's stdin closes, so its broker denies
/// every call and exits.
struct BrokerEnd {
    inner: Arc<dyn crate::ports::Terminator>,
    watcher: tokio::task::AbortHandle,
}

impl crate::ports::Terminator for BrokerEnd {
    fn terminate(&self) {
        self.inner.terminate();
    }

    fn kill(&self) {
        self.inner.kill();
    }
}

impl Drop for BrokerEnd {
    fn drop(&mut self) {
        self.watcher.abort();
        self.inner.terminate();
    }
}

impl crate::guard_broker::BrokerTransport for SshBroker {
    fn open<'a>(
        &'a self,
        host: &'a HostId,
    ) -> BoxFuture<'a, Result<crate::guard_broker::Opened, crate::guard_broker::OpenError>> {
        use crate::guard_broker::OpenError;
        Box::pin(async move {
            let at = HostRef::Saved(host.clone());
            let link = self
                .hosts
                .agent_link(&at)
                .await
                .map_err(|_| OpenError::NoLink)?;
            let found = match self.hosts.look_for_helper(&link).await {
                Probe::Found(found) => found,
                // A probe that failed, or a file it could not verify, is tried
                // again: neither is a verdict on the file.
                Probe::Failed | Probe::Inconclusive => {
                    return Err(OpenError::Failed("the helper could not be checked"));
                }
                // A look made for this call ruled the file out.
                Probe::Unusable => return Err(OpenError::Unusable),
                // No file, perhaps a verdict kept from before another desktop
                // installed one: only a host that still has no file is parked
                // as having none. A file there makes the kept verdict stale; it
                // is dropped and the next try looks afresh.
                Probe::Absent => {
                    return Err(match self.hosts.helper_presence(&link).await {
                        Presence::Absent => OpenError::NoHelper,
                        Presence::Present => {
                            self.hosts.helpers.forget(&link.host);
                            OpenError::Failed("the helper could not be checked")
                        }
                        Presence::Unknown => OpenError::Failed("the helper could not be checked"),
                    });
                }
            };
            // The file is looked at again right before it is run.
            if !self.hosts.still_the_same(&link, &found).await {
                return Err(OpenError::Failed("the helper changed while it was checked"));
            }
            let channels = self.hosts.exec_channels(&link.host, &link.connection);
            let (_sftp, env) =
                tokio::time::timeout(PROBE_TIMEOUT, snapshot_env(&channels, &link.connection))
                    .await
                    .map_err(|_| OpenError::Failed("the host did not answer in time"))?
                    .map_err(|_| OpenError::Failed("the host's state paths could not be read"))?;
            let base = match env.runtime_dir.as_deref() {
                Some(dir) if dir.starts_with('/') => dir.to_owned(),
                _ => format!("{}/.local/state", found.home.trim_end_matches('/')),
            };
            let socket = self
                .socket(&base, host)
                .ok_or(OpenError::Failed("the socket path is not a plain path"))?;
            let asked = socket.clone();
            let command = super::remote_command(&ExecRequest::new(vec![
                found.path,
                "broker".to_owned(),
                "--socket".to_owned(),
                asked,
            ]))
            .map_err(|_| OpenError::Failed("the command could not be built"))?;
            let mut stream =
                tokio::time::timeout(PROBE_TIMEOUT, link.connection.open_stdout_control(&command))
                    .await
                    .map_err(|_| OpenError::Failed("the guard channel did not open in time"))?
                    .map_err(|_| OpenError::Failed("the guard channel could not be opened"))?;
            // Raced against the host being disabled and its sign-in changing,
            // as the journal stream is.
            let inner: Arc<dyn crate::ports::Terminator> = Arc::from(stream.terminator);
            let ended = Arc::clone(&inner);
            let revoked = link.revoked();
            let signed = link.sign_in.clone();
            let watcher = tokio::spawn(async move {
                tokio::select! {
                    () = revoked => {}
                    () = async {
                        match signed {
                            Some(key) => key.sign_in_changed().await,
                            None => std::future::pending().await,
                        }
                    } => {}
                }
                ended.terminate();
            });
            stream.terminator = Box::new(BrokerEnd {
                inner,
                watcher: watcher.abort_handle(),
            });
            Ok(crate::guard_broker::Opened { stream, socket })
        })
    }
}

impl SshHosts {
    pub(super) async fn run_helper_on(
        &self,
        host: &HostId,
        original: &Arc<dyn SshConnection>,
    ) -> Option<String> {
        let link = self.agent_link(&HostRef::Saved(host.clone())).await.ok()?;
        if !Arc::ptr_eq(&link.connection, original) {
            return None;
        }
        let found = self.verified_helper(&link).await?;
        self.still_the_same(&link, &found)
            .await
            .then_some(found.path)
    }
}

impl HelperLocator for SshHosts {
    fn path<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Option<String>> {
        Box::pin(async move {
            let link = self.agent_link(host).await.ok()?;
            self.verified_helper(&link).await.map(|found| found.path)
        })
    }

    fn locate<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Located> {
        Box::pin(async move {
            let Ok(link) = self.agent_link(host).await else {
                return Located::Unknown;
            };
            match self.look_for_helper(&link).await {
                Probe::Found(found) => Located::Verified(found.path),
                Probe::Absent => Located::None,
                Probe::Unusable => Located::Unusable,
                Probe::Inconclusive => Located::Inconclusive,
                Probe::Failed => Located::Unknown,
            }
        })
    }

    fn forget(&self, host: &HostRef) {
        if let HostRef::Saved(id) = host {
            self.helpers.forget(id);
        }
    }
}

impl AgentEventSource for SshHosts {
    fn open<'a>(
        &'a self,
        host: &'a HostRef,
        from: Option<Position>,
    ) -> BoxFuture<'a, Result<Box<dyn JournalStream>, EventSourceError>> {
        Box::pin(async move {
            let link = self
                .agent_link(host)
                .await
                .map_err(|_| EventSourceError::NotConnected)?;
            self.open_journal(link, from).await
        })
    }
}

#[cfg(test)]
mod tests;
