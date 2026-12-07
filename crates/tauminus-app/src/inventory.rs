// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The inventory of a host's persistent sessions (spec 6.1, ADR 0044).
//!
//! One scan is one `HostExec` call made by a [`SessionScanner`] (the
//! `tauminus-runtime` adapter). [`Inventory`] stores what it finds per host
//! and decides what a result may change.
//!
//! State machine of one host, with `W` the writer lock:
//!
//! ```text
//! idle --begin--> scanning --scan/failed--> idle        (Flight dropped)
//! scanning --begin--> Busy                              (single flight)
//! ```
//!
//! Invariants, each tested in `tests.rs` including an exhaustive run over
//! every order of start, finish, failure, host edit and read:
//!
//! 1. At most one scan runs per host. A second [`Inventory::begin`] answers
//!    [`InventoryError::Busy`] until the first [`Flight`] ends, also when it
//!    is dropped or its task is cancelled.
//! 2. A flight carries the login binding it was started under, taken from the
//!    lease it runs on. Under `W` the binding is compared with the host's
//!    current one right before a write. A result for a binding the host no
//!    longer has is dropped with [`InventoryError::HostChanged`] and writes
//!    nothing, so a stale result never replaces a newer one.
//! 3. A scan runs only on its lease's `HostExec`, which is pinned to that
//!    endpoint. The scanner gets no host name to look up again.
//! 4. A failed scan keeps the last sessions, runtimes and scan time and
//!    records its reason ([`HostSessions::apply_failure`]).
//! 5. A read that fails for a reason other than a damaged or newer row stops
//!    the call and writes nothing, so a transient failure never turns into an
//!    empty inventory that replaces the last good one.
//! 6. Facts stored for another binding are never returned.
//! 7. Nothing here creates, changes or removes a project: the only view of
//!    projects is [`PlacementSource`], which reads.
//!
//! Cost: a scan is one round trip. Parsing is O(L) for L output lines, at
//! most [`MAX_LINES`]. A merge is O(P + S) (see `model`). Reading is one row.

mod assignments;
pub mod herdr;
mod model;

pub use assignments::{AssignmentError, SessionAssignments};

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tauminus_domain::{
    HostRef, OsFamily, Placement, ProjectId, ProjectList, RuntimeKind, SessionKey,
    place as place_session,
};
use thiserror::Error;

use crate::host_links::HerdrScan;
use crate::ports::{BoxFuture, ExecError, ExecOutput, ExecRequest, HostExec};
use crate::preflight::HostBindings;
use crate::state::StateError;

pub use model::{
    Failure, HostSessions, MAX_LINES, MAX_NAME_CHARS, MAX_OUTPUT, MAX_PANES_PER_WINDOW, PaneRecord,
    Reason, RuntimeFact, RuntimeState, ScanFacts, SessionRecord,
};

/// The deadline of one scan, login excluded.
pub const SCAN_TIMEOUT: Duration = Duration::from_secs(15);

/// What a runtime adapter contributes to a scan: the one command to run and
/// the reading of its output. [`Inventory`] runs the command itself, so the
/// deadline, the output bound and the mapping of failures to [`Reason`] are
/// the same for every adapter. Implemented by `tauminus-runtime`.
pub trait SessionScanner: Send + Sync + 'static {
    /// The fixed argv of a scan, with no host-derived text, or `None` when
    /// this host family cannot be scanned.
    fn argv(&self, family: OsFamily) -> Option<Vec<String>>;

    /// Reads the output of [`Self::argv`]. The use case has already
    /// refused output over [`MAX_OUTPUT`] bytes or [`MAX_LINES`] lines,
    /// whatever the exit status was.
    fn parse(
        &self,
        host: &HostRef,
        family: OsFamily,
        output: &ExecOutput,
    ) -> Result<ScanFacts, Reason>;
}

/// The row of a host's sessions. A host with no row reads as empty.
pub trait SessionStore: Send + Sync + 'static {
    fn get<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<HostSessions, StateError>>;
    /// Must refuse a value its own reader cannot read back.
    fn put<'a>(
        &'a self,
        host: &'a HostRef,
        sessions: &'a HostSessions,
        at_ms: i64,
    ) -> BoxFuture<'a, Result<(), StateError>>;
}

/// What placement reads. Read-only by construction (invariant 7).
#[derive(Debug, Clone, Default)]
pub struct PlacementInput {
    pub projects: ProjectList,
    pub confirmed: std::collections::BTreeMap<SessionKey, ProjectId>,
}

pub trait PlacementSource: Send + Sync + 'static {
    fn load(&self) -> BoxFuture<'_, Result<PlacementInput, String>>;
}

#[derive(Debug, Error)]
pub enum InventoryError {
    /// A scan of this host is already running.
    #[error("a scan of this host is already running")]
    Busy,
    /// The saved host changed while the scan ran; nothing was stored.
    #[error("the saved host changed while the scan ran")]
    HostChanged,
    #[error("the inventory could not be kept: {0}")]
    Store(#[from] StateError),
}

/// The host's pinned `HostExec` and the login it runs under.
pub struct ScanLease<'a> {
    pub exec: &'a dyn HostExec,
    pub family: OsFamily,
    /// The binding of the login that opened the lease. `None` for This
    /// computer.
    pub binding: Option<String>,
    /// The Herdr read on the same lease, when the host can have one.
    pub herdr: Option<&'a dyn HerdrSource>,
}

/// The Herdr read of a scan: the socket snapshot of the login's default core
/// on the lease's own connection (ADR 0044). It never starts a core.
pub trait HerdrSource: Send + Sync {
    fn read(&self) -> BoxFuture<'_, Result<HerdrScan, ExecError>>;
}

/// What came of a scan's Herdr read.
enum HerdrRead {
    /// None was asked for: a Windows login, a lease with no source, or no scan.
    NotRead,
    /// It failed or ran out of time: the Herdr sessions stay, unconfirmed.
    Failed,
    Read(HerdrScan),
}

/// What a scan left in the inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanOutcome {
    /// Candidates from this successful scan only, for agent rediscovery.
    pub agent_candidates: Vec<crate::host_links::TmuxSessionIdentity>,
    pub sessions: HostSessions,
    /// Keys the scan listed for the first time.
    pub new: u32,
}

/// A host's sessions as a reader sees them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub scanning: bool,
    pub sessions: HostSessions,
    /// Sessions placement leaves Unassigned. `None` when projects could not
    /// be read.
    pub unassigned: Option<u32>,
    /// Where placement puts each session of `sessions`, in the same order.
    /// `None` when projects could not be read: no session is placed then, and
    /// none is guessed at.
    pub placements: Option<Vec<Placement>>,
}

pub struct Inventory {
    scanner: Arc<dyn SessionScanner>,
    store: Arc<dyn SessionStore>,
    bindings: Arc<dyn HostBindings>,
    placement: Arc<dyn PlacementSource>,
    running: Mutex<HashSet<HostRef>>,
    /// Serializes reads that precede a write, and the writes.
    writer: tokio::sync::Mutex<()>,
}

/// Where each session of `sessions` goes, in its order: a project, a Herdr
/// space no project holds, or Unassigned with the reason. Pure: nothing is
/// stored, and a session the projects do not clearly take is never placed.
/// O(S x W x P) in the worst case, see `tauminus_domain::place`, then
/// O(S log G) for the Herdr spaces ([`herdr::place_spaces`]).
#[must_use]
pub fn place_all(sessions: &HostSessions, input: &PlacementInput) -> Vec<Placement> {
    let mut placements: Vec<Placement> = sessions
        .sessions
        .iter()
        .map(|record| place_session(&record.session, &input.projects, &input.confirmed))
        .collect();
    herdr::place_spaces(&sessions.sessions, &mut placements);
    placements
}

/// How many of `placements` are Unassigned. O(n).
#[must_use]
pub fn unassigned_in(placements: &[Placement]) -> u32 {
    let count = placements
        .iter()
        .filter(|p| matches!(p, Placement::Unassigned { .. }))
        .count();
    u32::try_from(count).unwrap_or(u32::MAX)
}

/// The right to scan one host. Dropping it ends the scan's claim.
pub struct Flight<'a> {
    inventory: &'a Inventory,
    host: HostRef,
}

impl Drop for Flight<'_> {
    fn drop(&mut self) {
        self.inventory
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.host);
    }
}

impl Inventory {
    pub fn new(
        scanner: Arc<dyn SessionScanner>,
        store: Arc<dyn SessionStore>,
        bindings: Arc<dyn HostBindings>,
        placement: Arc<dyn PlacementSource>,
    ) -> Self {
        Self {
            scanner,
            store,
            bindings,
            placement,
            running: Mutex::default(),
            writer: tokio::sync::Mutex::new(()),
        }
    }

    /// Whether a scan of `host` is running. O(1).
    pub fn scanning(&self, host: &HostRef) -> bool {
        self.running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(host)
    }

    /// Claims the host for one scan. Invariant 1. O(1).
    ///
    /// # Errors
    /// [`InventoryError::Busy`] while another flight of the host lives.
    pub fn begin(&self, host: &HostRef) -> Result<Flight<'_>, InventoryError> {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.contains(host) {
            return Err(InventoryError::Busy);
        }
        running.insert(host.clone());
        Ok(Flight {
            inventory: self,
            host: host.clone(),
        })
    }

    /// The stored sessions of `host` for the login it has now (invariant 6).
    ///
    /// # Errors
    /// A read failure of the store, never an empty list in its place.
    pub async fn get(&self, host: &HostRef) -> Result<Snapshot, InventoryError> {
        let stored = repairable(self.store.get(host).await)?;
        let sessions = match self.bindings.current(host).await {
            Ok(current) => bound(stored, current),
            Err(_) => HostSessions::default(),
        };
        Ok(self.snapshot(host, sessions).await)
    }

    async fn snapshot(&self, host: &HostRef, sessions: HostSessions) -> Snapshot {
        let placements = match self.placement.load().await {
            Ok(input) => Some(place_all(&sessions, &input)),
            Err(_) => None,
        };
        Snapshot {
            scanning: self.scanning(host),
            unassigned: placements.as_deref().map(unassigned_in),
            placements,
            sessions,
        }
    }

    async fn still_current(
        &self,
        host: &HostRef,
        binding: Option<&str>,
    ) -> Result<(), InventoryError> {
        match self.bindings.current(host).await {
            Ok(current) if current.as_deref() == binding => Ok(()),
            _ => Err(InventoryError::HostChanged),
        }
    }

    /// One round trip on the lease's `HostExec`, read by the scanner. The
    /// bound on the output holds before anything is parsed and whatever the
    /// exit status is; a failure of any kind is a [`Reason`], never text.
    async fn run(&self, host: &HostRef, lease: &ScanLease<'_>) -> Result<ScanFacts, Reason> {
        let argv = self.scanner.argv(lease.family).ok_or(Reason::Unsupported)?;
        // The output is read to the bound, so more than it is dropped and
        // reported as truncated before it is kept.
        let mut request = ExecRequest::new(argv).limited(MAX_OUTPUT, SCAN_TIMEOUT);
        // A scan rides the lease's open connection and never logs in.
        request.live_only = true;
        let output = tokio::time::timeout(
            SCAN_TIMEOUT + Duration::from_secs(2),
            lease.exec.run(host, request),
        )
        .await
        .map_err(|_| Reason::TimedOut)?
        .map_err(|error| match error {
            ExecError::TimedOut | ExecError::Unresolved(_) => Reason::TimedOut,
            ExecError::Unreachable(_) => Reason::Unreachable,
            ExecError::Spawn(_) | ExecError::ScopeChanged(_) | ExecError::Cancelled => {
                Reason::NotStarted
            }
        })?;
        if output.truncated || output.stdout.len() > MAX_OUTPUT || lines(&output.stdout) > MAX_LINES
        {
            return Err(Reason::Overflow);
        }
        self.scanner.parse(host, lease.family, &output)
    }

    /// Writes `result` for `binding`, or drops it when the host has another
    /// login now. The previous list is kept on a failure (invariant 4).
    /// `herdr` is the Herdr read of the same lease: what it found replaces
    /// the Herdr part only, and a failed read keeps that part as it was.
    async fn commit(
        &self,
        host: &HostRef,
        binding: Option<String>,
        result: Result<ScanFacts, Reason>,
        herdr: HerdrRead,
        now_ms: i64,
    ) -> Result<ScanOutcome, InventoryError> {
        let _writer = self.writer.lock().await;
        self.still_current(host, binding.as_deref()).await?;
        let stored = repairable(self.store.get(host).await)?;
        let before = bound(stored, binding);
        let mut next = before.clone();
        let mut agent_candidates = Vec::new();
        let mut new = match result {
            Ok(mut facts) => {
                agent_candidates = std::mem::take(&mut facts.agent_candidates);
                next.apply_success(facts, now_ms)
            }
            Err(reason) => {
                next.apply_failure(reason, now_ms);
                0
            }
        };
        match herdr {
            HerdrRead::NotRead => {}
            HerdrRead::Failed => next.apply_runtime_failure(RuntimeKind::Herdr, now_ms),
            HerdrRead::Read(scan) => {
                let (fact, sessions) = herdr::read(scan);
                let sessions = sessions.map(|sessions| {
                    sessions
                        .into_iter()
                        .filter(|record| &record.session.key.host == host)
                        .collect()
                });
                new = new.saturating_add(next.apply_runtime(fact, sessions, now_ms));
            }
        }
        match self.store.put(host, &next, now_ms).await {
            Ok(()) => Ok(ScanOutcome {
                agent_candidates,
                sessions: next,
                new,
            }),
            Err(StateError::Limit { .. } | StateError::Invalid { .. }) => {
                // Too big to keep, or a value the reader would refuse: say so and keep
                // the old list.
                let mut kept = before;
                kept.apply_failure(Reason::TooLarge, now_ms);
                self.store.put(host, &kept, now_ms).await?;
                Ok(ScanOutcome {
                    agent_candidates: Vec::new(),
                    sessions: kept,
                    new: 0,
                })
            }
            Err(error) => Err(error.into()),
        }
    }
}

impl Flight<'_> {
    /// Runs the scan on `lease`, then its Herdr read when it has one, and
    /// stores both. The Herdr read runs on a POSIX host only, and a Herdr
    /// read that fails or runs out of time keeps the Herdr sessions as they were
    /// and marks Herdr unconfirmed.
    ///
    /// # Errors
    /// [`InventoryError::HostChanged`] when the host's login is no longer the
    /// lease's, before or after the scan; a store failure.
    pub async fn scan(
        self,
        lease: ScanLease<'_>,
        now_ms: i64,
    ) -> Result<ScanOutcome, InventoryError> {
        let inventory = self.inventory;
        inventory
            .still_current(&self.host, lease.binding.as_deref())
            .await?;
        let result = inventory.run(&self.host, &lease).await;
        let herdr = match lease.herdr {
            Some(source) if lease.family == OsFamily::Posix => {
                match tokio::time::timeout(SCAN_TIMEOUT + Duration::from_secs(2), source.read())
                    .await
                {
                    Ok(Ok(scan)) => HerdrRead::Read(scan),
                    Ok(Err(_)) | Err(_) => HerdrRead::Failed,
                }
            }
            _ => HerdrRead::NotRead,
        };
        inventory
            .commit(&self.host, lease.binding, result, herdr, now_ms)
            .await
    }

    /// Records that no scan could start: the lease failed. `attempted` is the
    /// binding of the login the attempt resolved, or why it did not resolve.
    /// An unresolved login has no row to file the failure under, so it is
    /// returned and not stored.
    ///
    /// # Errors
    /// [`InventoryError::HostChanged`] when `attempted` is not the host's
    /// binding any more; a store failure.
    pub async fn failed(
        self,
        reason: Reason,
        attempted: Result<Option<String>, String>,
        now_ms: i64,
    ) -> Result<ScanOutcome, InventoryError> {
        if let Ok(binding) = attempted {
            self.inventory
                .commit(&self.host, binding, Err(reason), HerdrRead::NotRead, now_ms)
                .await
        } else {
            let mut sessions = HostSessions::default();
            sessions.apply_failure(reason, now_ms);
            Ok(ScanOutcome {
                agent_candidates: Vec::new(),
                sessions,
                new: 0,
            })
        }
    }
}

/// Lines of `bytes`: the newlines, and one more for a last line with none.
/// O(n).
fn lines(bytes: &[u8]) -> usize {
    let segments = bytes.split(|b| *b == b'\n').count();
    match bytes.last() {
        None => 0,
        Some(b'\n') => segments - 1,
        Some(_) => segments,
    }
}

/// The stored row, or an empty one when the row is explicitly repairable
/// (damaged, or written by a newer version). Any other failure is returned.
fn repairable(read: Result<HostSessions, StateError>) -> Result<HostSessions, StateError> {
    match read {
        Err(StateError::Corrupt(_) | StateError::NewerVersion { .. }) => {
            Ok(HostSessions::default())
        }
        other => other,
    }
}

fn bound(stored: HostSessions, current: Option<String>) -> HostSessions {
    if stored.binding == current {
        stored
    } else {
        HostSessions::empty(current)
    }
}

impl std::fmt::Debug for ScanLease<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScanLease")
            .field("family", &self.family)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Flight<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Flight")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Inventory {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inventory").finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
