// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex, OnceLock, PoisonError};

use tauminus_domain::{
    EnvVar, Forward, ForwardError, ForwardId, ForwardRule, Group, GroupId, Hop, Host, HostId,
    HostMoveTarget, HostName, HostsError, IdentityAgent, IdentityId, Inventory, Label,
    LinkSettings, MAX_GROUP_DEPTH, MAX_GROUPS, MAX_HOSTS, Policy, PolicyRevision, Route, Settings,
    SnippetId, SshTarget, TelnetTarget, TriggerSetId, UserName, env_list,
};
use thiserror::Error;
use tokio::sync::{Mutex, watch};

use crate::link_settings::LinkSettingsSource;
use crate::ports::{
    ConfigHost, HostStore, ImportDeadline, ImportExpired, ImportPublicationUncertain,
    SshConfigSource, StoreError, StoreLock, StoreVersion,
};

/// A change to one saved forwarding rule. Each edit reads the owning host while the book is locked.
#[derive(Debug)]
pub enum ForwardEdit {
    Add(ForwardRule),
    Replace(ForwardRule),
    Port(ForwardId, u16),
    Delete(ForwardId),
}

#[derive(Debug, Error)]
pub enum HostBookError {
    #[error(transparent)]
    Hosts(#[from] HostsError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("could not read {what}: {error}")]
    Config { what: String, error: std::io::Error },
    /// The deadline passed before the save started: nothing was written.
    #[error("took longer than it allows: nothing was saved")]
    TimedOut,
}

/// A rule copied, and the inventory before and after the save.
#[derive(Debug, Clone)]
pub struct Duplicated {
    pub rule: ForwardRule,
    pub before: Inventory,
    pub after: Inventory,
}

/// What an import added and what it left out, with the reason.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub added: Vec<HostId>,
    pub skipped: Vec<(String, String)>,
    /// The host list is visible, but its replacement was not confirmed durable.
    pub durability_warning: Option<String>,
}

impl ImportReport {
    fn finish(mut self, edit: HostEdit) -> (Self, Inventory) {
        self.durability_warning = edit.durability_warning;
        for (id, label) in edit.unconfirmed {
            if let Some(at) = self.added.iter().position(|added| *added == id) {
                self.added.remove(at);
                self.skipped.push((label, UNCONFIRMED.to_owned()));
            }
        }
        (self, edit.after)
    }
}

/// A list in force and the revision it was held at: each list the book
/// holds gets a higher one.
#[derive(Debug, Clone)]
pub struct Revised {
    pub inventory: Arc<Inventory>,
    pub revision: u64,
    labels: Arc<HashMap<HostId, Label>>,
}

impl Revised {
    fn new(inventory: &Inventory, revision: u64) -> Self {
        Self {
            inventory: Arc::new(inventory.clone()),
            revision,
            labels: Arc::new(
                inventory
                    .hosts()
                    .map(|host| (host.id.clone(), host.label.clone()))
                    .collect(),
            ),
        }
    }
}

struct HostEdit {
    before: Inventory,
    after: Inventory,
    durability_warning: Option<String>,
    /// Hosts an unconfirmed write changed that the reloaded list does not
    /// show as changed, with their labels. Empty after a confirmed save.
    unconfirmed: Vec<(HostId, String)>,
}

/// Why a change an uncertain import write made is left out of its report.
pub(crate) const UNCONFIRMED: &str =
    "changed elsewhere before the import's write was confirmed: import it again";

/// What the reloaded list shows of an import whose write was not confirmed.
#[derive(Debug, Default)]
struct Witness {
    /// Hosts the import added, changed or removed that hold its change.
    confirmed: usize,
    /// The others, with their labels: another edit changed them first.
    unconfirmed: Vec<(HostId, String)>,
}

/// Reads the whole change from `before` to `intended` back from `loaded`,
/// as deltas: an added host must be there with every field the import
/// wrote; a changed host must hold every change the import made; a removed
/// host must be gone. A host whose group the import set also needs that
/// group chain. What another edit changed and the import did not is never
/// compared (see [`fields_held`]). O(H + G): each group's chain is judged
/// once, and hosts in a judged group reuse its verdict.
fn witness(before: &Inventory, intended: &Inventory, loaded: &Inventory) -> Witness {
    let mut out = Witness::default();
    let mut group_verdicts = HashMap::new();
    for host in intended.hosts() {
        let held = match before.host(&host.id) {
            None => loaded.host(&host.id).is_some_and(|now| {
                // A new host's label and address are always written; every
                // other field is compared to a bare host, so one the
                // import left at its default is not the import's.
                let bare = Host::new(host.id.clone(), host.label.clone(), host.address.clone());
                now.label == host.label
                    && now.address == host.address
                    && fields_held(&bare, host, now)
                    && groups_held(intended, loaded, host, &mut group_verdicts)
            }),
            Some(old) if old == host => continue,
            Some(old) => loaded.host(&host.id).is_some_and(|now| {
                fields_held(old, host, now)
                    && (old.group == host.group
                        || groups_held(intended, loaded, host, &mut group_verdicts))
            }),
        };
        if held {
            out.confirmed += 1;
        } else {
            out.unconfirmed
                .push((host.id.clone(), host.label.as_str().to_owned()));
        }
    }
    for old in before.hosts().filter(|h| intended.host(&h.id).is_none()) {
        if loaded.host(&old.id).is_none() {
            out.confirmed += 1;
        } else {
            out.unconfirmed
                .push((old.id.clone(), old.label.as_str().to_owned()));
        }
    }
    out
}

/// A field `intended` changed from `old` holds its new value in `now`. A
/// field the change left alone is never compared.
fn held<T: PartialEq + ?Sized>(old: &T, intended: &T, now: &T) -> bool {
    old == intended || now == intended
}

/// A set-like field holds the change from `old` to `intended` in `now`:
/// each member added is present and each member removed is absent. Other
/// members, added or removed by another edit, are not the import's.
/// O(n²) for n at most [`tauminus_domain::MAX_FORWARDS`], the largest such
/// list.
fn members_held<T: PartialEq>(old: &[T], intended: &[T], now: &[T]) -> bool {
    intended
        .iter()
        .filter(|member| !old.contains(member))
        .all(|member| now.contains(member))
        && old
            .iter()
            .filter(|member| !intended.contains(member))
            .all(|member| !now.contains(member))
}

/// Every change `intended` made to `old` holds in `now`. Scalar fields and
/// ordered lists, whose order is part of the value (jump hosts, auth
/// methods, identity files, trigger sets, startup snippets), compare the
/// value written. Sets (tags, forwards, env, guard patterns) compare the
/// members added and removed.
fn fields_held(old: &Host, intended: &Host, now: &Host) -> bool {
    held(&old.label, &intended.label, &now.label)
        && held(&old.address, &intended.address, &now.address)
        && held(&old.origin, &intended.origin, &now.origin)
        && held(&old.group, &intended.group, &now.group)
        && members_held(old.tags(), intended.tags(), now.tags())
        && settings_held(&old.settings, &intended.settings, &now.settings)
        && members_held(&old.forwards, &intended.forwards, &now.forwards)
        && held(&old.startup, &intended.startup, &now.startup)
        && held(&old.protocol, &intended.protocol, &now.protocol)
}

/// As [`fields_held`], per setting. The pattern names every field, so a
/// new setting must choose how it is compared before this compiles.
fn settings_held(old: &Settings, intended: &Settings, now: &Settings) -> bool {
    let Settings {
        user,
        port,
        jumps,
        route,
        methods,
        identity_files,
        identities_only,
        identity_agent,
        guard,
        forward_agent,
        env,
        identity,
        history,
        encoding,
        triggers,
    } = intended;
    held(&old.user, user, &now.user)
        && held(&old.port, port, &now.port)
        && held(&old.jumps, jumps, &now.jumps)
        && held(&old.route, route, &now.route)
        && held(&old.methods, methods, &now.methods)
        && held(&old.identity_files, identity_files, &now.identity_files)
        && held(&old.identities_only, identities_only, &now.identities_only)
        && held(&old.identity_agent, identity_agent, &now.identity_agent)
        && held(&old.guard.enabled, &guard.enabled, &now.guard.enabled)
        && members_held(old.guard.allow(), guard.allow(), now.guard.allow())
        && members_held(old.guard.deny(), guard.deny(), now.guard.deny())
        && held(&old.forward_agent, forward_agent, &now.forward_agent)
        && members_held(&old.env, env, &now.env)
        && held(&old.identity, identity, &now.identity)
        && held(&old.history, history, &now.history)
        && held(&old.encoding, encoding, &now.encoding)
        && held(&old.triggers, triggers, &now.triggers)
}

/// The destination group of `host` and its parents are in `loaded` as
/// `intended` has them. `verdicts` keeps each group's outcome, held or
/// not, once its whole ancestry is checked, so every host in a group gets
/// the same verdict and each group is compared once: O(G) over a witness.
fn groups_held<'a>(
    intended: &'a Inventory,
    loaded: &Inventory,
    host: &'a Host,
    verdicts: &mut HashMap<&'a GroupId, bool>,
) -> bool {
    let mut path = Vec::new();
    let mut at = host.group.as_ref();
    // A group's verdict is its ancestry's: the first group that differs, or
    // one already judged, decides it for every group below it on the path.
    let verdict = loop {
        let Some(id) = at else { break true };
        if let Some(&known) = verdicts.get(id) {
            break known;
        }
        path.push(id);
        if path.len() > MAX_GROUP_DEPTH {
            break false;
        }
        // A destination is its name and place. Its settings are not the
        // import's to witness: a new group gets none.
        let Some(Group {
            id: _,
            name,
            parent,
            settings: _,
        }) = intended.group(id)
        else {
            break false;
        };
        match loaded.group(id) {
            Some(now) if now.name == *name && now.parent == *parent => at = parent.as_ref(),
            _ => break false,
        }
    };
    for id in path {
        verdicts.insert(id, verdict);
    }
    verdict
}

/// Name of the group that hosts imported from `~/.ssh/config` go into.
pub const IMPORT_GROUP: &str = "SSH config";

/// What importing one config entry would do, as the hosts are saved now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigState {
    /// No saved host repeats it: an import adds it.
    New,
    /// The name of the saved host it repeats: one named as its alias, or
    /// one at its address. An import skips it.
    Added(String),
    /// Why it cannot be saved. An import skips it with this reason.
    Problem(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct FileImportPath {
    jumps: Vec<Hop>,
    transport: Option<Route>,
}

impl FileImportPath {
    fn resolve(path: Option<&Settings>, defaults: &[Hop]) -> Self {
        Self {
            jumps: path
                .map_or(defaults, |s| s.jumps.as_deref().unwrap_or_default())
                .to_vec(),
            transport: path
                .and_then(|s| s.route.as_ref())
                .filter(|r| **r != Route::Direct)
                .cloned(),
        }
    }
}

/// Host settings and import outcome for one mapped file record.
#[derive(Clone, Debug)]
pub struct FileImportRow {
    pub state: ConfigState,
    pub user: Option<UserName>,
    pub port: u16,
    pub identity: Option<IdentityId>,
    pub folder_available: bool,
    path: FileImportPath,
    check_path: bool,
    identity_sources: Option<[crate::connections::SignInSource; 2]>,
}

impl FileImportRow {
    /// Ordered jump hosts after applying host, group and Connections settings.
    #[must_use]
    pub fn jumps(&self) -> &[Hop] {
        &self.path.jumps
    }

    /// Credential-free description of the transport to the first hop or destination.
    #[must_use]
    pub fn transport_label(&self) -> Option<String> {
        let (kind, host, port) = match self.path.transport.as_ref()? {
            Route::Direct => return None,
            Route::ProxyCommand(_) => return Some("Proxy command".into()),
            Route::Socks5 { host, port } => ("SOCKS5", host, port),
            Route::HttpConnect { host, port } => ("HTTP CONNECT", host, port),
        };
        Some(if host.as_str().contains(':') {
            format!("{kind} [{host}]:{port}")
        } else {
            format!("{kind} {host}:{port}")
        })
    }

    /// Retain the effective path as a condition of saving this reviewed row.
    pub fn require_reviewed_path(&mut self) {
        self.check_path = true;
    }

    #[must_use]
    pub fn reviewed_path_changed(&self, current: &Self) -> bool {
        self.check_path && self.path != current.path
    }

    /// Keep the reviewed vault identity revision without reading its credentials.
    pub fn watch_identity(&mut self, vault: &crate::vault::Vault) {
        self.identity_sources = self.identity.as_ref().map(|id| {
            vault
                .identity_changes(id)
                .map(crate::connections::SignInSource::approval)
        });
    }

    #[must_use]
    pub fn identity_changed(&self) -> bool {
        self.identity_sources
            .as_ref()
            .is_some_and(|sources| crate::connections::sign_in_guards(sources).is_err())
    }

    /// Checks the reviewed login and reports whether it depends on the Connections default.
    fn check_login(
        &self,
        inventory: &Inventory,
        host: &Host,
        fallback: Option<&IdentityId>,
    ) -> Result<bool, HostsError> {
        let (user, port) = inventory.login_for(host);
        let configured = inventory.effective_identity_for(host, None);
        if self.user != user
            || self.port != port
            || self.identity.as_ref() != configured.as_ref().or(fallback)
            || self.identity_changed()
        {
            return Err(HostsError::Target(format!(
                "the SSH login for {} changed; refresh the preview and select the host again",
                host.label.as_str()
            )));
        }
        Ok(configured.is_none())
    }
}

/// What importing each of `entries` would do to `inventory`, in their order
/// (spec 4.4-R2): the checks [`HostBook::import_entries`] makes. O(H + n).
pub fn config_states_in(inventory: &Inventory, entries: &[ConfigHost]) -> Vec<ConfigState> {
    let saved = Saved::of(inventory);
    let labels: std::collections::HashSet<&str> =
        inventory.hosts().map(|h| h.label.as_str()).collect();
    // An entry is only read here; the id it would get is made on import.
    let placeholder = HostId::parse("preview");
    entries
        .iter()
        .map(|entry| {
            if let Some(problem) = &entry.problem {
                return ConfigState::Problem(problem.clone());
            }
            match placeholder
                .clone()
                .and_then(|id| host_from_config(id, entry.clone()))
            {
                Err(reason) => ConfigState::Problem(reason.to_string()),
                Ok(host) if labels.contains(host.label.as_str()) => {
                    ConfigState::Added(host.label.as_str().to_owned())
                }
                Ok(host) => saved.find(&host).map_or(ConfigState::New, |label| {
                    ConfigState::Added(label.to_owned())
                }),
            }
        })
        .collect()
}

/// Which saved hosts an imported entry repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Repeats {
    /// One with its name: another client's file (ADR 0029).
    Name,
    /// One with its name, or one at its address (spec 4.4-R2): an alias of
    /// `~/.ssh/config`.
    NameOrAddress,
}

/// The saved hosts by address in lower case, each with the name of the
/// first one there. Entries of one import never repeat each other this
/// way: aliases sharing an address stay apart.
struct Saved {
    by_address: HashMap<String, String>,
}

impl Saved {
    /// O(H).
    fn of(inventory: &Inventory) -> Self {
        let mut by_address = HashMap::new();
        for host in inventory.hosts() {
            by_address
                .entry(host.address.as_str().to_ascii_lowercase())
                .or_insert_with(|| host.label.as_str().to_owned());
        }
        Self { by_address }
    }

    /// The name of a saved host at `host`'s address, whatever its user,
    /// port or route. O(1).
    fn find(&self, host: &Host) -> Option<&str> {
        self.by_address
            .get(&host.address.as_str().to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// A book's contents, read under its lock, never written through.
pub struct Reading<'a, T>(tokio::sync::MutexGuard<'a, T>);

impl<'a, T> Reading<'a, T> {
    pub(crate) fn new(guard: tokio::sync::MutexGuard<'a, T>) -> Self {
        Self(guard)
    }
}

impl<T> std::fmt::Debug for Reading<'_, T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Reading").finish_non_exhaustive()
    }
}

impl<T> std::ops::Deref for Reading<'_, T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

/// Each saved host's policy revision as of the list last published, read
/// without awaiting and without the list's lock. The last word of an
/// automatic save asks it, as nothing may be awaited between that word and
/// the rename. A change is visible from the moment it is published.
#[derive(Clone, Default)]
pub struct PolicyMarks(Arc<StdMutex<HashMap<HostId, PolicyRevision>>>);

impl std::fmt::Debug for PolicyMarks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PolicyMarks").finish_non_exhaustive()
    }
}

impl PolicyMarks {
    fn of(inventory: &Inventory) -> HashMap<HostId, PolicyRevision> {
        inventory
            .hosts()
            .filter_map(|host| {
                let revision = inventory.policy_revision(&host.id).ok()?;
                Some((host.id.clone(), revision))
            })
            .collect()
    }

    fn set(&self, inventory: &Inventory) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Self::of(inventory);
    }

    /// The revision of the host's policy, or `None` for a host not saved.
    /// O(1).
    pub fn revision(&self, id: &HostId) -> Option<PolicyRevision> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(id)
            .copied()
    }
}

/// See [`HostBook::policy_fence`].
struct PolicyFence {
    order: Arc<StdMutex<()>>,
    marks: PolicyMarks,
    id: HostId,
    revision: u64,
}

impl crate::ports::QueueFence for PolicyFence {
    fn hold(&self, queue: &mut dyn FnMut()) -> Result<(), crate::ports::Withheld> {
        // The order lock, then the marks' lock: the order a change publishes in.
        let _order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
        if self.marks.revision(&self.id).map(PolicyRevision::get) != Some(self.revision) {
            return Err(crate::ports::Withheld::Stale);
        }
        queue();
        Ok(())
    }
}

#[derive(Default)]
struct LoginRevision {
    transport: watch::Sender<u64>,
    session: watch::Sender<u64>,
}

type LoginRevisions = HashMap<(HostId, Option<UserName>), LoginRevision>;

type PublicationObserver = Box<dyn Fn(&Inventory, &Inventory) + Send + Sync>;

/// The saved hosts. Every change is saved before it becomes visible, so a
/// failed write leaves the list as it was. Changes are serialized; each
/// costs O(H + G) to copy and save, H ≤ 10 000.
///
/// The book holds the list with the store version it was loaded from or
/// saved as, and every save checks against that version. Both change
/// together, under the list's lock, and only once a save or a reload
/// has finished: the version the book saves against never moves past
/// the list it holds, so a save that would replace a file the book has
/// not taken in conflicts.
pub struct HostBook {
    store: Arc<dyn HostStore>,
    inventory: Mutex<Inventory>,
    /// The version `inventory` came from. Read and written only while
    /// `inventory`'s lock is held.
    version: StdMutex<StoreVersion>,
    revision: watch::Sender<u64>,
    /// The list in force and its revision, set in the same step that
    /// moves `revision`: replies read it without waiting for the list's
    /// lock, which a slow save can hold.
    shown: StdMutex<Revised>,
    /// Held while a change becomes the list in force and the revision moves,
    /// and by an agent start from its check of the revision to the queueing
    /// of its command ([`crate::ports::AdmissionFence`]).
    order: Arc<StdMutex<()>>,
    marks: PolicyMarks,
    login_revisions: StdMutex<LoginRevisions>,
    observer: OnceLock<PublicationObserver>,
    /// Where the Connections settings are read; the defaults until set.
    link_settings: OnceLock<Arc<dyn LinkSettingsSource>>,
}

impl std::fmt::Debug for HostBook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostBook").finish_non_exhaustive()
    }
}

impl HostBook {
    pub async fn open(store: Arc<dyn HostStore>) -> Result<Self, StoreError> {
        let (inventory, version) = store.load().await?;
        let marks = PolicyMarks::default();
        marks.set(&inventory);
        let shown = StdMutex::new(Revised::new(&inventory, 0));
        Ok(Self {
            store,
            marks,
            inventory: Mutex::new(inventory),
            version: StdMutex::new(version),
            revision: watch::Sender::new(0),
            shown,
            order: Arc::default(),
            login_revisions: StdMutex::default(),
            observer: OnceLock::new(),
            link_settings: OnceLock::new(),
        })
    }

    /// The version the list came from. Call with the list's lock held.
    fn version(&self) -> StoreVersion {
        *self.version.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes `inventory` as the list at `version`, and returns the list
    /// it replaces. Call with the list's lock held, with the list it
    /// guards.
    fn hold(
        &self,
        current: &mut Inventory,
        inventory: Inventory,
        version: StoreVersion,
    ) -> Inventory {
        // The list becomes the one in force and the revision moves in one step
        // relative to an agent start's check and queueing (see the fence).
        let before = {
            let _order = self.order.lock().unwrap_or_else(PoisonError::into_inner);
            let before = std::mem::replace(current, inventory);
            *self.version.lock().unwrap_or_else(PoisonError::into_inner) = version;
            // O(H): a list is copied whole to change, so this costs no more.
            self.marks.set(current);
            self.revision.send_modify(|revision| *revision += 1);
            *self.shown.lock().unwrap_or_else(PoisonError::into_inner) =
                Revised::new(current, *self.revision.borrow());
            before
        };
        self.publish(&before, current);
        before
    }

    /// Takes the other window's list after a save lost to it, so the next
    /// try builds on it. A revision the file holds above this window's
    /// stays, and one this window must add goes on from the ones it handed
    /// out; it is saved before it is published, so the other window
    /// cannot hand it out for another policy.
    ///
    /// The list and its version change only at the end, together. A load,
    /// reconciliation or save that fails leaves both as they were, so the
    /// next save conflicts again and runs this again: no edit saves until
    /// a reload has been reconciled and saved. O(H + G) plus the
    /// reconciliation's cost.
    async fn reload(&self, current: &mut Inventory) -> Result<(), HostBookError> {
        let (loaded, version) = self.store.load().await?;
        self.adopt_loaded(current, loaded, version, None).await
    }

    /// Takes `loaded` in as [`HostBook::reload`] does. The repair save it
    /// may need goes by `deadline` when an import gives one: the store
    /// admits its rename only before the deadline, so past it the repair
    /// is never written and this fails with [`HostBookError::TimedOut`].
    async fn adopt_loaded(
        &self,
        current: &mut Inventory,
        mut loaded: Inventory,
        mut version: StoreVersion,
        deadline: Option<&ImportDeadline>,
    ) -> Result<(), HostBookError> {
        let as_read = loaded.clone();
        loaded.adopt_policy_revisions(current)?;
        if loaded != as_read {
            version = match deadline {
                None => self.store.save(&loaded, version).await?,
                Some(deadline) => self
                    .store
                    .save_by(&loaded, version, deadline.clone())
                    .await
                    .map_err(|error| match error {
                        StoreError::Io(error) if ImportExpired::matches(&error) => {
                            HostBookError::TimedOut
                        }
                        StoreError::Io(error) if ImportPublicationUncertain::matches(&error) => {
                            StoreError::Io(std::io::Error::other(format!(
                                "the host list was reloaded, and the save of its reconciled policy revisions may have landed: {error}"
                            )))
                            .into()
                        }
                        other => other.into(),
                    })?,
            };
        }
        self.hold(current, loaded, version);
        Ok(())
    }

    /// [`HostBook::reload`] for a timed import: the load is cut off at the
    /// deadline, which is safe as it writes nothing, and a repair save
    /// goes through the store's rename admission (see
    /// [`HostBook::adopt_loaded`]), never cut off once admitted.
    async fn reload_by(
        &self,
        current: &mut Inventory,
        deadline: Option<&ImportDeadline>,
    ) -> Result<(), HostBookError> {
        let Some(deadline) = deadline else {
            return self.reload(current).await;
        };
        let (loaded, version) = tokio::time::timeout_at(deadline.at, self.store.load())
            .await
            .map_err(|_| HostBookError::TimedOut)??;
        self.adopt_loaded(current, loaded, version, Some(deadline))
            .await
    }

    pub async fn snapshot(&self) -> Inventory {
        self.inventory.lock().await.clone()
    }

    /// The list in force and its revision, without waiting for the list's
    /// lock. A later revision is a later list, so a view built from it can
    /// be ordered against another reply's. O(1).
    pub fn revised(&self) -> Revised {
        self.shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// One saved host label from the last published inventory. Expected O(1).
    pub fn label(&self, id: &HostId) -> Option<Label> {
        self.shown
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .labels
            .get(id)
            .cloned()
    }

    /// The list as it is now, without a copy, read-only. Holds the list's
    /// lock until dropped: take the snippets' after it, never before.
    pub async fn reading(&self) -> Reading<'_, Inventory> {
        Reading::new(self.inventory.lock().await)
    }

    /// Reads and publishes the persisted inventory, then holds both writer locks
    /// through a change that depends on the reviewed assignments.
    ///
    /// # Errors
    /// Returns a store error when the inventory cannot be locked or refreshed.
    pub async fn reading_saved(
        &self,
    ) -> Result<(Reading<'_, Inventory>, StoreLock), HostBookError> {
        let mut current = self.inventory.lock().await;
        for _ in 0..3 {
            let writers = self.store.hold_writers().await?;
            let (loaded, version) = self.store.load().await?;
            if version == self.version() {
                return Ok((Reading::new(current), writers));
            }
            // Reconciliation may itself save policy revisions. Release the file
            // lock for that version-checked save, then verify under the lock again.
            drop(writers);
            self.adopt_loaded(&mut current, loaded, version, None)
                .await?;
        }
        Err(StoreError::Conflict.into())
    }

    /// The decision whether an agent may start on `host` (ADR 0006, ADR 0038):
    /// not where the prod guard is on, nor where its state cannot be read. The
    /// fence is the list's revision read under the same lock as the guard: an
    /// edit after it, a guard edit among them, bumps the revision and the
    /// decision is stale, so a guard turned on while a start is under way is
    /// seen before the start is sent. The fence also carries the lock a change
    /// is published under (`order`), so the check at the moment the command
    /// is queued and the publication of a change are ordered, not racing.
    ///
    /// Remove with the guard that is not yet part of the launch plan (M6-06).
    async fn admit_agent(&self, host: &HostId) -> Result<crate::ports::AdmissionFence, String> {
        let reading = self.reading().await;
        let guarded = reading.guarded(host).map_err(|error| error.to_string())?;
        let mut revision = self.changes();
        revision.borrow_and_update();
        drop(reading);
        if guarded {
            Err("agents wait for the guard on guarded hosts".to_owned())
        } else {
            Ok(crate::ports::AdmissionFence::new(
                revision,
                Arc::clone(&self.order),
            ))
        }
    }

    /// A read of the list that does not wait: `None` while another task holds it.
    pub(crate) fn try_reading(&self) -> Option<Reading<'_, Inventory>> {
        self.inventory.try_lock().ok().map(Reading::new)
    }

    /// Bumped on every change to the list, a sync's included.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.revision.subscribe()
    }

    /// Where each host's policy revision is read without awaiting, from
    /// whatever holds the handle. O(1).
    pub fn policy_marks(&self) -> PolicyMarks {
        self.marks.clone()
    }

    /// A fence over the policy of `id` at `revision`: a request sent under it
    /// is queued only while the host's policy is still at `revision`, checked
    /// under the lock a saved change takes to move the revision. A host no
    /// longer saved withholds everything.
    pub fn policy_fence(&self, id: &HostId, revision: u64) -> Arc<dyn crate::ports::QueueFence> {
        Arc::new(PolicyFence {
            order: Arc::clone(&self.order),
            marks: self.marks.clone(),
            id: id.clone(),
            revision,
        })
    }

    /// Follows transport and channel settings for a saved shell or tmux open.
    pub fn login_changes<'a>(
        &self,
        id: &HostId,
        user: impl Into<Option<&'a UserName>>,
    ) -> watch::Receiver<u64> {
        self.subscribe_login(id, user.into(), |revision| &revision.session)
    }

    /// Follows the effective route, authentication, identity, and protocol.
    pub fn transport_changes<'a>(
        &self,
        id: &HostId,
        user: impl Into<Option<&'a UserName>>,
    ) -> watch::Receiver<u64> {
        self.subscribe_login(id, user.into(), |revision| &revision.transport)
    }

    fn subscribe_login(
        &self,
        id: &HostId,
        user: Option<&UserName>,
        sender: impl FnOnce(&LoginRevision) -> &watch::Sender<u64>,
    ) -> watch::Receiver<u64> {
        let mut revisions = self
            .login_revisions
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        sender(revisions.entry((id.clone(), user.cloned())).or_default()).subscribe()
    }

    /// Observes each published inventory under the book lock. The observer
    /// must be synchronous and must not re-enter this book. Only one can be
    /// installed, before callers start using the book.
    pub fn observe_publications(
        &self,
        observer: impl Fn(&Inventory, &Inventory) + Send + Sync + 'static,
    ) -> bool {
        self.observer.set(Box::new(observer)).is_ok()
    }

    fn publish(&self, before: &Inventory, inventory: &Inventory) {
        let same_groups = before.groups().eq(inventory.groups());
        self.login_revisions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(id, user), revision| {
                let transport_watched = revision.transport.receiver_count() != 0;
                let session_watched = revision.session.receiver_count() != 0;
                if !transport_watched && !session_watched {
                    return false;
                }
                let old = before.host(id);
                let new = inventory.host(id);
                if old == new && same_groups {
                    return true;
                }
                let transport_changed = old.map(|host| host.protocol)
                    != new.map(|host| host.protocol)
                    || before.saved_route(id, user.as_ref()).ok()
                        != inventory.saved_route(id, user.as_ref()).ok()
                    || before.identity(id).ok() != inventory.identity(id).ok();
                if transport_watched && transport_changed {
                    revision
                        .transport
                        .send_modify(|value| *value = value.wrapping_add(1));
                }
                if session_watched
                    && (transport_changed || before.session(id).ok() != inventory.session(id).ok())
                {
                    revision
                        .session
                        .send_modify(|value| *value = value.wrapping_add(1));
                }
                true
            });
        if let Some(observer) = self.observer.get() {
            observer(before, inventory);
        }
    }

    pub fn new_host_id(&self) -> Result<HostId, HostsError> {
        HostId::parse(&self.store.new_id())
    }

    pub fn new_group_id(&self) -> Result<GroupId, HostsError> {
        GroupId::parse(&self.store.new_id())
    }

    pub fn new_forward_id(&self) -> Result<ForwardId, HostsError> {
        ForwardId::parse(&self.store.new_id())
    }

    /// A host's forwarding rules, as saved now. O(log H + r).
    pub async fn forward_rules(&self, id: &HostId) -> Result<Vec<ForwardRule>, HostsError> {
        let inventory = self.inventory.lock().await;
        let host = inventory
            .host(id)
            .ok_or_else(|| HostsError::NoSuchHost(id.clone()))?;
        Ok(host.forwards.clone())
    }

    /// Saves a copy of one of a host's rules, under a new id and a free name
    /// (`<name> copy`), that does not start with the host. Returns the copy
    /// with the inventory before and after, so a caller can move the sync
    /// review along with the edit as any host edit does. O(log H + r²) for
    /// r ≤ 64 rules.
    pub async fn duplicate_forward(
        &self,
        host: &HostId,
        rule: &ForwardId,
    ) -> Result<Duplicated, HostBookError> {
        let id = self.new_forward_id()?;
        let mut copy = None;
        let (before, after) = self
            .edit_both(|inventory| {
                let mut edited = inventory
                    .host(host)
                    .ok_or_else(|| HostsError::NoSuchHost(host.clone()))?
                    .clone();
                let original = edited
                    .forwards
                    .iter()
                    .find(|r| r.id == *rule)
                    .ok_or_else(|| ForwardError::NoSuchRule(rule.to_string()))?;
                let duplicate = original.duplicate(id, &edited.forwards);
                edited.forwards.push(duplicate.clone());
                copy = Some(duplicate);
                inventory.put_host(edited)
            })
            .await?;
        let rule =
            copy.ok_or_else(|| HostsError::from(ForwardError::NoSuchRule(rule.to_string())))?;
        Ok(Duplicated {
            rule,
            before,
            after,
        })
    }

    /// Changes one rule without resubmitting the host or its other rules.
    pub async fn edit_forward(
        &self,
        host: &HostId,
        edit: ForwardEdit,
    ) -> Result<(Inventory, Inventory), HostBookError> {
        self.edit_both(|inventory| {
            let mut current = inventory
                .host(host)
                .ok_or_else(|| HostsError::NoSuchHost(host.clone()))?
                .clone();
            let rules = &mut current.forwards;
            let index = |id: &ForwardId| {
                rules
                    .iter()
                    .position(|r| r.id == *id)
                    .ok_or_else(|| ForwardError::NoSuchRule(id.to_string()))
            };
            match edit {
                ForwardEdit::Add(rule) => rules.push(rule),
                ForwardEdit::Replace(rule) => {
                    let at = index(&rule.id)?;
                    rules[at] = rule;
                }
                ForwardEdit::Delete(id) => {
                    let at = index(&id)?;
                    rules.remove(at);
                }
                ForwardEdit::Port(id, port) => {
                    let at = index(&id)?;
                    match &mut rules[at].forward {
                        Forward::Local { bind, .. }
                        | Forward::Remote { bind, .. }
                        | Forward::Dynamic { bind } => bind.port = port,
                    }
                }
            }
            inventory.put_host(current)
        })
        .await
    }

    /// A host's startup snippets, as saved now. O(log H + k).
    pub async fn startup(&self, id: &HostId) -> Result<Vec<SnippetId>, HostsError> {
        let inventory = self.inventory.lock().await;
        let host = inventory
            .host(id)
            .ok_or_else(|| HostsError::NoSuchHost(id.clone()))?;
        Ok(host.startup.clone())
    }

    /// The highlight and trigger sets a host names, its own then its
    /// groups'. O(log H + d·k).
    pub async fn triggers(&self, id: &HostId) -> Result<Vec<TriggerSetId>, HostsError> {
        self.inventory.lock().await.triggers(id)
    }

    /// Stops the removed host's work under the inventory lock, including after a
    /// failed directory flush when the replacement file is already visible.
    pub async fn remove_host(
        &self,
        id: &HostId,
        stop: impl FnOnce(),
    ) -> (bool, Result<(), HostBookError>) {
        let mut current = self.inventory.lock().await;
        let existed = current.host(id).is_some();
        let result = self
            .edit_locked(&mut current, None, false, |inventory, _| {
                inventory.remove_host(id).map(|_| true)
            })
            .await
            .map(drop);
        let removed = existed && current.host(id).is_none();
        if removed {
            stop();
        }
        (removed, result)
    }

    /// Applies `change` to a copy, saves it, then publishes it. Returns the
    /// new inventory. Every host whose effective guard policy the change
    /// alters takes its next policy revision in the same save.
    pub async fn edit(
        &self,
        change: impl FnOnce(&mut Inventory) -> Result<(), HostsError>,
    ) -> Result<Inventory, HostBookError> {
        Ok(self.edit_both(change).await?.1)
    }

    /// As [`HostBook::edit`], and the inventory just before the change:
    /// what this edit, and nothing else, changed.
    pub async fn edit_both(
        &self,
        change: impl FnOnce(&mut Inventory) -> Result<(), HostsError>,
    ) -> Result<(Inventory, Inventory), HostBookError> {
        self.edit_when(|inventory| change(inventory).map(|()| true))
            .await
    }

    /// Moves a host relative to an anchor in the current inventory. An
    /// unchanged order leaves the saved file and revision alone.
    pub async fn move_host(
        &self,
        id: &HostId,
        target: &HostMoveTarget,
    ) -> Result<Inventory, HostBookError> {
        Ok(self
            .move_host_with_fallback(id, target.clone(), &[])
            .await?
            .0)
    }

    /// Moves a host using the display's fallback order under the inventory lock,
    /// returning the resulting inventory and whether the order actually changed.
    pub async fn move_host_with_fallback(
        &self,
        id: &HostId,
        target: HostMoveTarget,
        fallback: &[HostId],
    ) -> Result<(Inventory, bool), HostBookError> {
        let mut moved = false;
        let (_, after) = self
            .edit_when(|inventory| {
                moved = inventory.move_host_with_fallback(id, target, fallback);
                Ok(moved)
            })
            .await?;
        Ok((after, moved))
    }

    async fn edit_when(
        &self,
        change: impl FnOnce(&mut Inventory) -> Result<bool, HostsError>,
    ) -> Result<(Inventory, Inventory), HostBookError> {
        let edit = self.edit_when_by(None, false, change).await?;
        Ok((edit.before, edit.after))
    }

    /// A deadline covers preparation, the inventory and writer locks, and
    /// preparation of the replacement file. Once its rename is admitted, wait
    /// for the outcome so the caller receives the result that landed.
    async fn edit_when_by(
        &self,
        deadline: Option<ImportDeadline>,
        verify_unchanged: bool,
        change: impl FnOnce(&mut Inventory) -> Result<bool, HostsError>,
    ) -> Result<HostEdit, HostBookError> {
        let at = deadline.as_ref().map(|d| d.at);
        let mut current = self.lock_by(at).await?;
        self.edit_locked(&mut current, deadline, verify_unchanged, |inventory, _| {
            change(inventory)
        })
        .await
    }

    async fn edit_locked(
        &self,
        current: &mut Inventory,
        deadline: Option<ImportDeadline>,
        verify_unchanged: bool,
        change: impl FnOnce(
            &mut Inventory,
            &mut Vec<crate::connections::SignInSource>,
        ) -> Result<bool, HostsError>,
    ) -> Result<HostEdit, HostBookError> {
        let at = deadline.as_ref().map(|d| d.at);
        let mut next = current.clone();
        let mut identities = Vec::new();
        if !change(&mut next, &mut identities)? {
            if verify_unchanged {
                // Duplicate and capacity decisions come from the cached inventory.
                // A read witnesses a no-op import without publishing a new file.
                let load = self.store.load();
                let (loaded, version) = match at {
                    // A load writes nothing, so cutting it off is safe.
                    Some(until) => tokio::time::timeout_at(until, load)
                        .await
                        .map_err(|_| HostBookError::TimedOut)??,
                    None => load.await?,
                };
                if version != self.version() {
                    // A repair save here is the import's write: it goes
                    // by the import's deadline, never after it.
                    self.adopt_loaded(current, loaded, version, deadline.as_ref())
                        .await?;
                    return Err(HostBookError::Store(StoreError::Conflict));
                }
            }
            return Ok(HostEdit {
                before: current.clone(),
                after: next,
                durability_warning: None,
                unconfirmed: Vec::new(),
            });
        }
        next.carry_policy_revisions(current)?;
        if at.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
            return Err(HostBookError::TimedOut);
        }
        let save = match &deadline {
            Some(until) => self.store.save_by(
                &next,
                self.version(),
                ImportDeadline {
                    identities: identities.into(),
                    ..until.clone()
                },
            ),
            None => self.store.save(&next, self.version()),
        };
        let version = match save.await {
            Ok(version) => version,
            Err(StoreError::Conflict) => {
                // Its repair save, if any, by the import's deadline.
                self.reload_by(current, deadline.as_ref()).await?;
                return Err(StoreError::Conflict.into());
            }
            Err(StoreError::Io(error)) if ImportExpired::matches(&error) => {
                return Err(HostBookError::TimedOut);
            }
            Err(StoreError::Io(error))
                if matches!(
                    error.get_ref().and_then(|cause| cause.downcast_ref()),
                    Some(crate::ports::ConnectError::LoginChanged)
                ) =>
            {
                return Err(HostsError::Target(
                    "the SSH login changed; refresh the preview and select the hosts again".into(),
                )
                .into());
            }
            Err(StoreError::Io(error))
                if at.is_some() && ImportPublicationUncertain::matches(&error) =>
            {
                // The rename or its durability flush failed after admission.
                return self
                    .settle_uncertain(
                        current,
                        next,
                        error,
                        deadline.as_ref().expect("timed import"),
                    )
                    .await;
            }
            Err(StoreError::Io(error))
                if ImportPublicationUncertain::published_version(&error).is_some() =>
            {
                // The directory flush failed after this edit replaced the file.
                // Keep the actual newest list if another process has since edited it.
                if self.reload(current).await.is_err() {
                    let version = ImportPublicationUncertain::published_version(&error)
                        .expect("known rename");
                    self.hold(current, next, version);
                }
                return Err(StoreError::Io(error).into());
            }
            Err(e) => {
                if at.is_none() {
                    self.settle_failed_save(current).await;
                }
                return Err(e.into());
            }
        };
        let before = self.hold(current, next.clone(), version);
        Ok(HostEdit {
            before,
            after: next,
            durability_warning: None,
            unconfirmed: Vec::new(),
        })
    }

    /// What a timed import's save that failed at or after its admitted
    /// rename left: the file is read again to find out. Past the deadline,
    /// its `finalizing` tells the caller to stop waiting, and the read goes
    /// on. A repair save the read needs goes by the same deadline, so none
    /// is renamed in after it.
    async fn settle_uncertain(
        &self,
        current: &mut Inventory,
        next: Inventory,
        error: std::io::Error,
        deadline: &ImportDeadline,
    ) -> Result<HostEdit, HostBookError> {
        let before = current.clone();
        let reconciled = {
            let check = async {
                let (loaded, version) = self.store.load().await?;
                self.adopt_loaded(current, loaded, version, Some(deadline))
                    .await
            };
            tokio::pin!(check);
            tokio::select! {
                biased;
                result = &mut check => result,
                () = tokio::time::sleep_until(deadline.at) => {
                    deadline.finalizing.notify_one();
                    check.await
                }
            }
        }
        .map_err(|why| match why {
            HostBookError::TimedOut => {
                "its policy revisions needed a save, which the import's deadline refused".to_owned()
            }
            other => other.to_string(),
        });
        let published = ImportPublicationUncertain::published_version(&error);
        if let Err(why) = reconciled {
            if let Some(version) = published {
                // Last witnessed publication. Its version still fences a later
                // save if another process changed the file before this read.
                self.hold(current, next.clone(), version);
                return Ok(HostEdit {
                    before,
                    after: next,
                    durability_warning: Some(format!(
                        "The import replaced the host list, but the changes may be lost after a crash ({error}). The current list could not be reloaded: {why}"
                    )),
                    unconfirmed: Vec::new(),
                });
            }
            return Err(StoreError::Io(std::io::Error::other(format!(
                "the import write failed ({error}) and its outcome could not be verified: {why}"
            )))
            .into());
        }
        // Every host the import added, changed or removed is read back. A
        // rename known to have landed, or one witnessed by at least one of
        // its changes, reports the changes the list shows; the rest were
        // changed by a later edit and are left out like a conflict.
        let seen = witness(&before, &next, current);
        if published.is_some() || seen.confirmed > 0 || seen.unconfirmed.is_empty() {
            return Ok(HostEdit {
                before,
                after: current.clone(),
                durability_warning: Some(format!(
                    "The updated host list is visible, but the changes may be lost after a crash. The write could not be confirmed: {error}"
                )),
                unconfirmed: seen.unconfirmed,
            });
        }
        Err(StoreError::Io(std::io::Error::other(format!(
            "the import write failed; the saved host list was reloaded and does not match the requested change: {error}"
        )))
        .into())
    }

    /// The list, waited for until `deadline` at most.
    async fn lock_by(
        &self,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<tokio::sync::MutexGuard<'_, Inventory>, HostBookError> {
        match deadline {
            None => Ok(self.inventory.lock().await),
            Some(deadline) => tokio::time::timeout_at(deadline, self.inventory.lock())
                .await
                .map_err(|_| HostBookError::TimedOut),
        }
    }

    /// Replaces the inventory with `next` if it is still `expected`, and
    /// saves it: a sync's merge, which must not overwrite an edit made
    /// while it ran. `false` when the inventory changed meanwhile. `next`
    /// needs no policy revisions: they carry on from the current list, and
    /// a host whose policy the merge changed takes its next one.
    pub async fn replace_if(
        &self,
        expected: &Inventory,
        mut next: Inventory,
    ) -> Result<bool, HostBookError> {
        let mut current = self.inventory.lock().await;
        if *current != *expected {
            return Ok(false);
        }
        next.carry_policy_revisions(&current)?;
        if *current != next {
            let version = match self.store.save(&next, self.version()).await {
                Ok(version) => version,
                Err(error) => {
                    if !matches!(error, StoreError::Conflict) {
                        self.settle_failed_save(&mut current).await;
                    }
                    return Err(error.into());
                }
            };
            self.hold(&mut current, next, version);
        }
        Ok(true)
    }

    /// After an untimed save failed, reads the file back so the list and
    /// its version equal what the file holds. The rename can land before
    /// the directory flush fails, and then the file holds the new list
    /// while the save reports an error. A failure before the rename leaves
    /// the file at the version the book holds, and nothing changes. A read
    /// that fails leaves the list as it was: its version then trails the
    /// file, so the next save conflicts and reloads. O(H + G).
    async fn settle_failed_save(&self, current: &mut Inventory) {
        let Ok((loaded, version)) = self.store.load().await else {
            return;
        };
        if version == self.version() {
            return;
        }
        // A failed repair save leaves the list and version as they were,
        // which the next save's conflict reloads again.
        let _ = self.adopt_loaded(current, loaded, version, None).await;
    }

    pub async fn resolve(
        &self,
        id: &HostId,
        local_user: &UserName,
    ) -> Result<SshTarget, HostsError> {
        self.inventory.lock().await.resolve(id, local_user)
    }

    /// Where a saved Telnet host connects. O(d).
    pub async fn telnet_target(&self, id: &HostId) -> Result<TelnetTarget, HostsError> {
        self.inventory.lock().await.telnet_target(id)
    }

    /// Whether a host's commands go into the history. O(d).
    pub async fn records_history(&self, id: &HostId) -> Result<bool, HostsError> {
        self.inventory.lock().await.records_history(id)
    }

    /// The address a host is saved with now. O(log H).
    pub async fn address(&self, id: &HostId) -> Option<HostName> {
        self.inventory
            .lock()
            .await
            .host(id)
            .map(|host| host.address.clone())
    }

    /// The vault identity a host logs in with, if any: its own, a group's,
    /// or the Connections default. O(d).
    pub async fn identity(&self, id: &HostId) -> Result<Option<IdentityId>, HostsError> {
        let inventory = self.inventory.lock().await;
        self.identity_in(&inventory, id)
    }

    /// Reads the Connections settings from `source` from now on. Only the
    /// first call counts; false when one was already set.
    pub fn set_link_settings(&self, source: Arc<dyn LinkSettingsSource>) -> bool {
        self.link_settings.set(source).is_ok()
    }

    /// The Connections settings for `id` as they are now: never waits, and
    /// the defaults when no source was set.
    #[must_use]
    pub fn link_settings(&self, id: &HostId) -> LinkSettings {
        self.link_settings
            .get()
            .map_or_else(LinkSettings::default, |source| {
                source.link_settings(Some(id))
            })
    }

    /// The identity of `id` in `inventory`: its own or a group's, else the
    /// Connections default. O(d).
    ///
    /// # Errors
    /// [`HostsError::NoSuchHost`] for an unknown host.
    pub(crate) fn identity_in(
        &self,
        inventory: &Inventory,
        id: &HostId,
    ) -> Result<Option<IdentityId>, HostsError> {
        inventory.effective_identity(id, self.link_settings(id).identity.as_ref())
    }

    /// Lays the Connections settings over `target`, resolved from
    /// `inventory`. O(d + h).
    ///
    /// # Errors
    /// [`HostsError`] for an unknown host or an unusable default jump hop.
    pub(crate) fn tune<'a, D>(
        &self,
        inventory: &Inventory,
        target: &mut SshTarget<D>,
        id: &HostId,
        local_user: impl Into<Option<&'a UserName>>,
    ) -> Result<(), HostsError> {
        let path_set = inventory.sets_path(id)?;
        self.link_settings(id).apply(target, path_set, local_user)
    }

    /// The prod guard for a host, read from the list as it is now, so a
    /// rule saved a moment ago applies to the next command. A snapshot: it
    /// carries the policy revision it was read at, as do its verdicts.
    /// O(d·p).
    pub async fn guard_policy(&self, id: &HostId) -> Result<Policy, HostsError> {
        self.inventory.lock().await.guard_policy(id)
    }

    /// The guard policy of a host and its label, read under one lock: both
    /// belong to the same saved list, so the label is the name a `prod`
    /// policy of that revision asks for. O(log H + d·p).
    pub async fn guard_policy_named(&self, id: &HostId) -> Result<(Policy, String), HostsError> {
        let inventory = self.inventory.lock().await;
        let policy = inventory.guard_policy(id)?;
        let label = inventory
            .host(id)
            .map(|host| host.label.as_str().to_owned())
            .ok_or_else(|| HostsError::NoSuchHost(id.clone()))?;
        Ok((policy, label))
    }

    /// The current revision of a host's guard policy, for a verdict made
    /// with an older snapshot to be told apart (`agent_decision`).
    /// O(log H).
    pub async fn policy_revision(&self, id: &HostId) -> Result<PolicyRevision, HostsError> {
        self.inventory.lock().await.policy_revision(id)
    }

    /// Adds the hosts `source` defines to its group (`source.group()`), in
    /// one save, each in groups for the folder it was kept in. A host whose
    /// name is already saved is skipped, so importing twice adds nothing;
    /// hosts at a saved address are added, as other clients' profiles often
    /// differ in key or user. O(H + G + n·d) for n entries d folders deep.
    pub async fn import(
        &self,
        source: &dyn SshConfigSource,
    ) -> Result<(ImportReport, Inventory), HostBookError> {
        let entries = source
            .hosts()
            .await
            .map_err(|error| HostBookError::Config {
                what: source.what().to_owned(),
                error,
            })?;
        self.add_entries(source.group(), entries, Repeats::Name, None, None, None)
            .await
    }

    /// As [`HostBook::import`], by `deadline`, with the rules of
    /// [`HostBook::import_entries_by`]: past it before the rename, nothing
    /// is saved and the import fails with [`HostBookError::TimedOut`].
    pub async fn import_by(
        &self,
        source: &dyn SshConfigSource,
        deadline: impl Into<ImportDeadline>,
    ) -> Result<(ImportReport, Inventory), HostBookError> {
        let deadline = deadline.into();
        let entries = tokio::time::timeout_at(deadline.at, source.hosts())
            .await
            .map_err(|_| HostBookError::TimedOut)?
            .map_err(|error| HostBookError::Config {
                what: source.what().to_owned(),
                error,
            })?;
        self.add_entries(
            source.group(),
            entries,
            Repeats::Name,
            Some(deadline),
            None,
            None,
        )
        .await
    }

    /// What importing each of `entries` would do, in their order (spec
    /// 4.4-R2): the checks [`HostBook::import_entries`] makes, against the
    /// hosts as the store holds them now (see [`HostBook::saved_now`]).
    /// Nothing is saved. O(H + G + n), the load included.
    ///
    /// # Errors
    /// The store cannot be read.
    pub async fn config_states(
        &self,
        entries: &[ConfigHost],
    ) -> Result<Vec<ConfigState>, HostBookError> {
        Ok(config_states_in(&self.saved_now().await?, entries))
    }

    /// Each file row as it would be saved. Groups that would be created have
    /// default settings and inherit from the deepest existing ancestor.
    pub async fn file_import_rows(
        &self,
        root: &str,
        entries: &[ConfigHost],
    ) -> Result<Vec<FileImportRow>, HostBookError> {
        Ok(self.versioned_file_import_rows(root, entries).await?.0)
    }

    /// Pairs file-import decisions with the exact stored inventory that produced them.
    pub async fn versioned_file_import_rows<'a>(
        &self,
        root: &str,
        entries: impl IntoIterator<Item = &'a ConfigHost>,
    ) -> Result<(Vec<FileImportRow>, StoreVersion), HostBookError> {
        let (inventory, version) = self.saved_with_version().await?;
        // Saving takes the first matching group in inventory order, even when names repeat.
        let mut groups = HashMap::new();
        for group in inventory.groups() {
            groups
                .entry((group.parent.as_ref(), group.name.as_str()))
                .or_insert(group);
        }
        let labels: std::collections::HashSet<_> =
            inventory.hosts().map(|h| h.label.as_str()).collect();
        let free = MAX_GROUPS.saturating_sub(inventory.groups().count());
        let defaults = self
            .link_settings
            .get()
            .map_or_else(LinkSettings::default, |source| source.link_settings(None));
        let root = groups.get(&(None, root)).copied();
        let rows = entries
            .into_iter()
            .map(|entry| {
                let mut group = root;
                let mut missing = usize::from(root.is_none());
                let mut fits = true;
                for part in &entry.folder {
                    let Ok(label) = Label::parse(part) else {
                        fits = false;
                        break;
                    };
                    if missing == 0
                        && let Some(child) = groups.get(&(group.map(|g| &g.id), label.as_str()))
                    {
                        group = Some(*child);
                        continue;
                    }
                    missing += 1;
                }
                let checked = entry.problem.clone().map_or_else(
                    || {
                        HostId::parse("preview")
                            .and_then(|id| host_from_config(id, entry.clone()))
                            .map_err(|e| e.to_string())
                    },
                    Err,
                );
                match checked {
                    Ok(mut host) => {
                        host.group = group.map(|g| g.id.clone());
                        let (user, port) = inventory.login_for(&host);
                        let state = if labels.contains(host.label.as_str()) {
                            ConfigState::Added(host.label.as_str().to_owned())
                        } else if root.is_none() && free == 0 {
                            ConfigState::Problem("the group list is full".to_owned())
                        } else {
                            ConfigState::New
                        };
                        FileImportRow {
                            state,
                            user,
                            port,
                            path: FileImportPath::resolve(
                                inventory.path_settings_for(&host),
                                &defaults.jumps,
                            ),
                            check_path: false,
                            identity: inventory
                                .effective_identity_for(&host, defaults.identity.as_ref()),
                            folder_available: fits && missing <= free,
                            identity_sources: None,
                        }
                    }
                    Err(reason) => FileImportRow {
                        state: ConfigState::Problem(reason),
                        user: None,
                        port: entry.port.unwrap_or(22),
                        path: FileImportPath::default(),
                        check_path: false,
                        identity: None,
                        identity_sources: None,
                        folder_available: fits && missing <= free,
                    },
                }
            })
            .collect();
        Ok((rows, version))
    }

    /// The list as the store holds it now, for a preview: the file is
    /// loaded again and nothing is saved. When another window saved since
    /// and its list needs no repair, the book takes it in, in memory, as a
    /// reload would. When it would need one (policy revisions this window
    /// handed out above the file's), the book keeps its own list and
    /// version, and the next edit reloads and repairs as it does after a
    /// conflict. O(H + G) for the load and the comparison.
    ///
    /// # Errors
    /// The store cannot be read; the book is left as it was.
    pub async fn saved_now(&self) -> Result<Inventory, HostBookError> {
        Ok(self.saved_with_version().await?.0)
    }

    async fn saved_with_version(&self) -> Result<(Inventory, StoreVersion), HostBookError> {
        let mut current = self.inventory.lock().await;
        let (loaded, version) = self.store.load().await?;
        if version != self.version() {
            let mut adopted = loaded.clone();
            let clean = adopted
                .adopt_policy_revisions(&current)
                .is_ok_and(|_| adopted == loaded);
            if clean {
                self.hold(&mut current, adopted, version);
            }
        }
        Ok((loaded, version))
    }

    /// Adds `entries`, aliases of `~/.ssh/config`, to the group named
    /// `group`, in one save. An entry is skipped when its alias is already a
    /// saved name, so importing twice adds nothing, or when a host saved
    /// before is at its address (spec 4.4-R2), whatever its user, port or
    /// jump host. Aliases of one import sharing an address stay apart.
    /// O(H + G + n·d) for n entries d folders deep.
    pub async fn import_entries(
        &self,
        group: &str,
        entries: Vec<ConfigHost>,
    ) -> Result<(ImportReport, Inventory), HostBookError> {
        self.add_entries(group, entries, Repeats::NameOrAddress, None, None, None)
            .await
    }

    /// As [`HostBook::import_entries`], by `deadline`: past it before the
    /// save starts, nothing is saved and the import fails with
    /// [`HostBookError::TimedOut`]. A save that has started ends, and the
    /// import with it.
    pub async fn import_entries_by(
        &self,
        group: &str,
        entries: Vec<ConfigHost>,
        deadline: impl Into<ImportDeadline>,
    ) -> Result<(ImportReport, Inventory), HostBookError> {
        self.add_entries(
            group,
            entries,
            Repeats::NameOrAddress,
            Some(deadline.into()),
            None,
            None,
        )
        .await
    }

    /// Saves selected file records only if their effective login still matches the preview.
    /// A changed login aborts the edit. A supplied version also guards a preceding row-by-row check.
    pub async fn import_file_rows_by(
        &self,
        group: &str,
        rows: Vec<(ConfigHost, FileImportRow)>,
        checked_version: Option<StoreVersion>,
        deadline: impl Into<ImportDeadline>,
    ) -> Result<(ImportReport, Inventory), HostBookError> {
        let (entries, expected): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        self.add_entries(
            group,
            entries,
            Repeats::Name,
            Some(deadline.into()),
            Some(&expected),
            checked_version,
        )
        .await
    }

    async fn import_ids(
        &self,
        entries: &[ConfigHost],
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(Vec<HostId>, Vec<GroupId>), HostBookError> {
        let mut ids = Vec::with_capacity(entries.len() + 1);
        for _ in 0..=entries.len() {
            ids.push(self.new_host_id()?);
        }
        // One id for the import's group and each folder it might make, no
        // more than the group list has room for.
        let free_groups = MAX_GROUPS.saturating_sub(self.lock_by(deadline).await?.groups().count());
        let folders: usize = entries
            .iter()
            .map(|e| e.folder.len().min(MAX_FOLDERS))
            .sum::<usize>()
            .min(free_groups);
        let mut group_ids = Vec::with_capacity(folders + 1);
        for _ in 0..=folders {
            group_ids.push(self.new_group_id()?);
        }
        Ok((ids, group_ids))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "main's import admission, from the folder checks to the saved inventory"
    )]
    async fn add_entries(
        &self,
        group: &str,
        entries: Vec<ConfigHost>,
        repeats: Repeats,
        deadline: Option<ImportDeadline>,
        expected: Option<&[FileImportRow]>,
        checked_version: Option<StoreVersion>,
    ) -> Result<(ImportReport, Inventory), HostBookError> {
        let lock_deadline = deadline.as_ref().map(|d| d.at);
        let (ids, group_ids) = self.import_ids(&entries, lock_deadline).await?;
        let name = group.to_owned();
        let mut report = ImportReport::default();
        let mut current = self.lock_by(lock_deadline).await?;
        if checked_version.is_some_and(|version| version != self.version()) {
            // A preview can read a file whose policy revisions still require reconciliation.
            self.reload_by(&mut current, deadline.as_ref()).await?;
            return Err(StoreError::Conflict.into());
        }
        let edit = self
            .edit_locked(&mut current, deadline, true, |inventory, identities| {
                let mut reviewed = std::collections::HashSet::new();
                // Subscribe before reading any default that the selected rows resolve through.
                let mut default_identity = expected
                    .and(self.link_settings.get())
                    .and_then(|source| source.default_identity_changes())
                    .map(crate::connections::SignInSource::approval);
                let mut default_jumps = expected
                    .filter(|rows| rows.iter().any(|row| row.check_path))
                    .and(self.link_settings.get())
                    .and_then(|source| source.default_jump_changes())
                    .map(crate::connections::SignInSource::approval);
                let mut fresh = group_ids.into_iter();
                let name = Label::parse(&name)?;
                // The import's own group is a top-level one: a folder of the
                // same name, inside another import's group, is not it.
                let mut root: Option<GroupId> = inventory
                    .groups()
                    .find(|g| g.parent.is_none() && g.name == name)
                    .map(|g| g.id.clone());
                let mut made: HashMap<Vec<String>, GroupId> = HashMap::new();
                let mut labels: std::collections::HashSet<String> = inventory
                    .hosts()
                    .map(|h| h.label.as_str().to_owned())
                    .collect();
                let saved = (repeats == Repeats::NameOrAddress).then(|| Saved::of(inventory));
                for (at, (mut entry, id)) in entries.into_iter().zip(ids).enumerate() {
                    let alias = entry.alias.clone();
                    let folder = std::mem::take(&mut entry.folder);
                    let mut host = match host_to_import(id, entry, &labels, saved.as_ref()) {
                        Ok(host) => host,
                        Err(reason) => {
                            report.skipped.push((alias, reason));
                            continue;
                        }
                    };
                    labels.insert(host.label.as_str().to_owned());
                    // Groups are made for a host that is saved, not before.
                    if inventory.hosts().count() >= MAX_HOSTS {
                        report.skipped.push((alias, "the host list is full".into()));
                        continue;
                    }
                    let top = match &root {
                        Some(found) => found.clone(),
                        None => match child_group(inventory, None, &name, &mut fresh) {
                            Ok(id) => root.insert(id).clone(),
                            Err(HostsError::TooMany) => {
                                report
                                    .skipped
                                    .push((alias, "the group list is full".into()));
                                continue;
                            }
                            Err(e) => return Err(e),
                        },
                    };
                    host.group = Some(folder_group(
                        inventory, &top, &folder, &mut made, &mut fresh,
                    )?);
                    if let Some(rows) = expected {
                        let row = &rows[at];
                        let defaults = self.link_settings(&host.id);
                        if row.check_path {
                            let path = inventory.path_settings_for(&host);
                            if row.path != FileImportPath::resolve(path, &defaults.jumps) {
                                return Err(HostsError::Target(
                                    "the SSH jump route changed since preview; review the selected hosts again".into(),
                                ));
                            }
                            if path.is_none() && let Some(source) = default_jumps.take() {
                                identities.push(source);
                            }
                        }
                        if row.check_login(inventory, &host, defaults.identity.as_ref())?
                            && let Some(source) = default_identity.take()
                        {
                            identities.push(source);
                        }
                    }
                    let id = host.id.clone();
                    match inventory.put_host(host) {
                        Ok(()) => {
                            report.added.push(id);
                            if let Some(row) = expected.map(|rows| &rows[at])
                                && let (Some(identity), Some([availability, revision])) =
                                    (&row.identity, &row.identity_sources)
                                && reviewed.insert(identity)
                            {
                                // Every selected identity shares this vault's availability watch.
                                if reviewed.len() == 1 {
                                    identities.push(availability.clone());
                                }
                                identities.push(revision.clone());
                            }
                        }
                        // A full list keeps what fit and reports the rest.
                        Err(HostsError::TooMany) => {
                            report.skipped.push((alias, "the host list is full".into()));
                        }
                        Err(e) => return Err(e),
                    }
                }
                Ok(!report.added.is_empty())
            })
            .await?;
        Ok(report.finish(edit))
    }
}

impl HostBook {
    /// What importing `listing` would do, as saved now (ADR 0032).
    pub async fn cloud_plan(
        &self,
        listing: &crate::cloud::Listing,
        choice: crate::cloud::Address,
    ) -> crate::cloud::Plan {
        crate::cloud::plan(&*self.inventory.lock().await, listing, choice)
    }

    /// Imports `listing`, planned again against the hosts as saved now.
    ///
    /// # Errors
    /// No ids, or the save failing.
    pub async fn import_cloud(
        &self,
        listing: &crate::cloud::Listing,
        choice: crate::cloud::Address,
    ) -> Result<(crate::cloud::CloudReport, Inventory), HostBookError> {
        self.cloud_edit(listing, choice, None).await
    }

    /// As [`HostBook::import_cloud`], with the whole save by `deadline`:
    /// past it nothing is saved and the import fails with
    /// [`HostBookError::TimedOut`]. A rename admitted before the deadline
    /// ends with its real result.
    pub async fn import_cloud_by(
        &self,
        listing: &crate::cloud::Listing,
        choice: crate::cloud::Address,
        deadline: impl Into<ImportDeadline>,
    ) -> Result<(crate::cloud::CloudReport, Inventory), HostBookError> {
        self.cloud_edit(listing, choice, Some(deadline.into()))
            .await
    }

    async fn cloud_edit(
        &self,
        listing: &crate::cloud::Listing,
        choice: crate::cloud::Address,
        deadline: Option<ImportDeadline>,
    ) -> Result<(crate::cloud::CloudReport, Inventory), HostBookError> {
        let room = MAX_HOSTS.min(listing.instances.len());
        let mut host_ids = Vec::with_capacity(room);
        for _ in 0..room {
            host_ids.push(self.new_host_id()?);
        }
        let regions: std::collections::HashSet<&str> = listing
            .instances
            .iter()
            .map(|i| i.region.as_str())
            .collect();
        let mut group_ids = Vec::with_capacity(regions.len() + 2);
        for _ in 0..regions.len() + 2 {
            group_ids.push(self.new_group_id()?);
        }
        let mut report = None;
        let edit = self
            .edit_when_by(deadline, false, |inventory| {
                let plan = crate::cloud::plan(inventory, listing, choice);
                report = Some(crate::cloud::apply(
                    inventory,
                    listing,
                    plan,
                    host_ids.into_iter(),
                    group_ids.into_iter(),
                )?);
                Ok(true)
            })
            .await?;
        let mut report = report.unwrap_or_default();
        report.durability_warning = edit.durability_warning;
        for (id, label) in edit.unconfirmed {
            if report.forget(&id) {
                report.skipped.push((label, UNCONFIRMED.to_owned()));
            }
        }
        Ok((report, edit.after))
    }
}

/// Folders nest at most this deep inside the import's group, which takes
/// one level of [`MAX_GROUP_DEPTH`]; deeper ones are cut there.
const MAX_FOLDERS: usize = MAX_GROUP_DEPTH - 1;

/// The group named `name` under `parent`, made from `fresh` if missing.
/// O(G).
fn child_group(
    inventory: &mut Inventory,
    parent: Option<&GroupId>,
    name: &Label,
    fresh: &mut impl Iterator<Item = GroupId>,
) -> Result<GroupId, HostsError> {
    if let Some(found) = inventory
        .groups()
        .find(|g| g.parent.as_ref() == parent && g.name == *name)
    {
        return Ok(found.id.clone());
    }
    let id = fresh.next().ok_or(HostsError::TooMany)?;
    inventory.put_group(Group {
        id: id.clone(),
        name: name.clone(),
        parent: parent.cloned(),
        settings: Settings::default(),
    })?;
    Ok(id)
}

/// The group for `folder` inside the top-level `root`, each level found or
/// made once per import, at most [`MAX_FOLDERS`] deep. A name that is not
/// a valid label, or a full group list, stops the path there: the host
/// goes into the deepest folder that is. O(d·G) for a new path.
fn folder_group(
    inventory: &mut Inventory,
    root: &GroupId,
    folder: &[String],
    made: &mut HashMap<Vec<String>, GroupId>,
    fresh: &mut impl Iterator<Item = GroupId>,
) -> Result<GroupId, HostsError> {
    let mut group = root.clone();
    for depth in 1..=folder.len().min(MAX_FOLDERS) {
        let path = &folder[..depth];
        if let Some(id) = made.get(path) {
            group = id.clone();
            continue;
        }
        let Ok(name) = Label::parse(&path[depth - 1]) else {
            break;
        };
        group = match child_group(inventory, Some(&group), &name, fresh) {
            Ok(id) => id,
            Err(HostsError::TooMany | HostsError::TooDeep) => break,
            Err(e) => return Err(e),
        };
        made.insert(path.to_vec(), group.clone());
    }
    Ok(group)
}

fn host_to_import(
    id: HostId,
    entry: ConfigHost,
    labels: &std::collections::HashSet<String>,
    saved: Option<&Saved>,
) -> Result<Host, String> {
    if let Some(problem) = entry.problem {
        return Err(problem);
    }
    let host = host_from_config(id, entry).map_err(|reason| reason.to_string())?;
    if labels.contains(host.label.as_str()) {
        return Err("already saved".into());
    }
    if let Some(label) = saved.and_then(|saved| saved.find(&host)) {
        return Err(format!("already added as {label}"));
    }
    Ok(host)
}

/// A host from an entry, in no group yet.
fn host_from_config(id: HostId, entry: ConfigHost) -> Result<Host, HostsError> {
    let address = HostName::parse(&entry.hostname)
        .map_err(|e| HostsError::Target(format!("HostName {:?}: {e}", entry.hostname)))?;
    let mut host = Host::new(id, Label::parse(&entry.alias)?, address);
    let settings = &mut host.settings;
    settings.user = entry
        .user
        .as_deref()
        .map(UserName::parse)
        .transpose()
        .map_err(|e| HostsError::Target(format!("User: {e}")))?;
    settings.port = entry.port.filter(|&p| p != 22);
    settings.jumps = entry
        .proxy_jump
        .as_deref()
        .map(Hop::parse_list)
        .transpose()?;
    settings.route = entry.proxy_command.map(Route::ProxyCommand);
    if !entry.identity_files.is_empty() {
        settings.identity_files = Some(entry.identity_files);
    }
    if entry.identities_only {
        settings.identities_only = Some(true);
    }
    settings.forward_agent = entry.forward_agent;
    settings.identity_agent = entry
        .identity_agent
        .as_deref()
        .map(IdentityAgent::parse)
        .transpose()
        .map_err(|e| HostsError::Target(format!("IdentityAgent: {e}")))?;
    let vars = entry
        .set_env
        .iter()
        .map(|(name, value)| EnvVar::parse(name, value))
        .collect::<Result<Vec<_>, _>>()?;
    settings.env = env_list(vars)?;
    Ok(host)
}

impl crate::ports::AgentAdmission for HostBook {
    fn admit<'a>(
        &'a self,
        host: &'a HostId,
    ) -> crate::ports::BoxFuture<
        'a,
        Result<crate::ports::AdmissionFence, crate::ports::AgentRuntimeError>,
    > {
        Box::pin(async move {
            self.admit_agent(host)
                .await
                .map_err(crate::ports::AgentRuntimeError::Unavailable)
        })
    }
}

#[cfg(test)]
mod tests;
