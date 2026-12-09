// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The sync adapter: [`Remote`] merges the saved lists with the other
//! devices' through a [`Target`], and publishes this device's state.
//!
//! This device keeps a base (`sync-state.json`): its id, its last object
//! number, its clock, the newest object number seen from each device, and
//! the merged state of the last sync, stamped. A sync stamps what changed
//! since, reads each device's newest object it has not read, joins them,
//! and gives the result back as lists the domain checks and repairs. Each
//! list is adopted into the base once it is saved here; publishing then
//! writes one new object with the whole state, if this device added
//! stamps of its own, and removes its older ones. A sync cut short at any
//! point compares against what this device holds, and the next publishes.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tauminus_app::ports::{
    BoxFuture, Merged, SyncClash, SyncData, SyncError, SyncPart, SyncPreferences, SyncRemote,
};
use tauminus_store::interchange;

use crate::doc::{Clash, Doc, Record, clashes, keep_legacy_fields, stamp_with};
use crate::flat::{Flat, HOST_ORDER_FIELD, HOST_ORDER_KEY, HOST_ORDER_RECORD, flatten, unflatten};
use crate::identities;
use crate::seal::SyncKey;
use crate::stamp::Clock;
use crate::target::{KEY, MAX_KEY_FILE, MAX_OBJECT, Target, object_name, parse_object};

mod choices;
mod documents;
mod projects;
mod settings;
use documents::Kind;
mod snippet_profile;

const BASE_SCHEMA: u32 = 1;
/// First reader that preserves certificates paired with a shared private key.
const CERTIFICATE_SCHEMA: u32 = 2;
const SCHEMA: u32 = CERTIFICATE_SCHEMA;
/// Largest object once inflated: about 7 MB at 10 000 hosts with ten
/// fields each; the rest is room for hosts at their list limits.
const MAX_PLAIN: u64 = 512 * 1024 * 1024;
/// How long a deleted record's tombstone is kept: a device offline longer
/// than this may bring a deleted record back.
const TOMBSTONE_MS: u64 = 90 * 24 * 60 * 60 * 1000;
/// How often a device writes its object though nothing changed: others
/// take an object older than [`TOMBSTONE_MS`] for a device gone.
const KEEPALIVE_MS: u64 = 30 * 24 * 60 * 60 * 1000;
/// Object numbers that failed, by device: when last, and how often.
type Failed = BTreeMap<String, BTreeMap<u64, (u64, u32)>>;

/// Whether `seq` from `device` failed lately, so is not tried yet: an
/// hour after its first failure, doubling to 32 hours. A failure stamped
/// ahead of this clock counts as long ago.
fn failed_lately(failed: &Failed, device: &str, seq: u64, now: u64) -> bool {
    failed
        .get(device)
        .and_then(|f| f.get(&seq))
        .is_some_and(|(at, tries)| {
            let wait = RETRY_MS << tries.saturating_sub(1).min(5);
            *at <= now && now - at < wait
        })
}

/// Records a failed object read and returns how many times it has failed.
fn record_failure(failed: &mut Failed, device: &str, seq: u64, now: u64) -> u32 {
    let failure = failed
        .entry(device.to_owned())
        .or_default()
        .entry(seq)
        .or_default();
    *failure = (now, failure.1.saturating_add(1));
    failure.1
}

/// How long a base changed only by what other devices wrote waits before
/// this device writes it again: a burst of edits elsewhere costs one
/// object here, not one per edit.
const ECHO_DELAY_MS: u64 = 60 * 60 * 1000;
/// Objects that fail to read, per device and in all, before the rest wait
/// for the next sync: a target that plants many forged ones costs little.
const TRIES: usize = 3;
/// How long an object that failed waits before it is tried again: one a
/// sync tool was still copying reads whole later.
const RETRY_MS: u64 = 60 * 60 * 1000;
const TRIES_PER_SYNC: usize = 16;
/// Clashes one object carries for the others.
const MAX_CLASHES: usize = 256;
/// How far ahead of this device's clock another device's stamps may pull
/// it: a device whose clock runs a day fast does not pin every other.
const MAX_DRIFT_MS: u64 = 60 * 60 * 1000;
/// The shortest sync passphrase: it guards a key file anyone with the
/// target can try passphrases against.
pub const MIN_PASSPHRASE: usize = 12;

const HOST_KINDS: [(&str, &str); 2] = [("groups", "group"), ("hosts", "host")];
const SNIPPET_KINDS: [(&str, &str); 1] = [("snippets", "snippet")];
/// The parts a sync saves and adopts one by one: the identities, the
/// hosts, projects, snippets and shared settings.
const PARTS: usize = 5;

fn wire_schema(doc: &Doc) -> u32 {
    if doc.records.iter().any(|(id, record)| {
        id.starts_with("identity:")
            && record.alive()
            && record
                .fields
                .get("key")
                .is_some_and(|cell| cell.value.get("certificate").is_some())
    }) {
        CERTIFICATE_SCHEMA
    } else {
        BASE_SCHEMA
    }
}

/// The lowest hosts version that holds the document (ADR 0030). A clear
/// still needs the host-order version so older writers cannot delete it.
fn hosts_wire_version(doc: &Doc) -> u32 {
    if doc.records.iter().any(|(key, record)| {
        key.starts_with("host:")
            && record.alive()
            && record.fields.iter().any(|(name, cell)| {
                name.starts_with("forwards/")
                    && cell
                        .value
                        .get("rule")
                        .and_then(|r| r.get("toHost"))
                        .and_then(Value::as_str)
                        .is_some_and(|host| host.contains('%'))
            })
    }) {
        return interchange::HOSTS_WIRE_VERSION_SCOPED_FORWARD;
    }
    // A stamped clear still needs a reader that understands its field.
    if doc.records.iter().any(|(key, record)| {
        key.starts_with("host:")
            && record.alive()
            && (record.fields.contains_key("notes") || record.fields.contains_key("favourite"))
    }) {
        return interchange::HOSTS_WIRE_VERSION_METADATA;
    }
    if doc
        .records
        .get(HOST_ORDER_RECORD)
        .is_some_and(Record::alive)
    {
        return interchange::HOSTS_WIRE_VERSION_ORDER;
    }
    let has_project = doc
        .records
        .iter()
        .filter(|(key, record)| key.starts_with("host:") && record.alive())
        .flat_map(|(_, record)| record.fields.iter())
        .any(|(name, cell)| {
            name.starts_with("forwards/")
                && cell
                    .value
                    .get("rule")
                    .and_then(|rule| rule.get("project"))
                    .is_some_and(|project| !project.is_null())
        });
    if has_project {
        interchange::HOSTS_WIRE_VERSION_PROJECTS
    } else {
        interchange::HOSTS_WIRE_VERSION
    }
}

/// An empty local order omits the field on disk, but its CRDT record must
/// stay alive. A staged nonempty order may never have reached the disk.
fn carry_empty_host_order(flat: &mut Flat, base: &Doc, staged: Option<&Doc>) {
    let previously_live = base
        .records
        .get(HOST_ORDER_RECORD)
        .is_some_and(Record::alive);
    let staged_empty = staged
        .and_then(|d| d.records.get(HOST_ORDER_RECORD))
        .filter(|r| r.alive())
        .and_then(|r| r.fields.get(HOST_ORDER_FIELD))
        .is_some_and(|cell| matches!(&cell.value, Value::Array(ids) if ids.is_empty()));
    if previously_live || staged_empty {
        flat.entry(HOST_ORDER_RECORD.to_owned()).or_insert_with(|| {
            BTreeMap::from([(HOST_ORDER_FIELD.to_owned(), Value::Array(Vec::new()))])
        });
    }
}

fn scope_has(scope: SyncPreferences, key: &str) -> bool {
    match key.split_once(':').map(|(kind, _)| kind) {
        Some("host" | "group" | "order") => scope.records.hosts,
        Some("snippet") => scope.records.snippets,
        Some("identity") => scope.credentials,
        Some("project") => scope.records.projects,
        Some("setting") => scope.settings,
        _ => false,
    }
}

/// What one object holds, as written: borrowed, so the doc is not copied.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PayloadOut<'a> {
    schema: u32,
    /// The `hosts.json` and `snippets.json` versions its records follow.
    hosts_version: u32,
    snippets_version: u32,
    device: &'a str,
    seq: u64,
    /// When it was written, in wall-clock milliseconds.
    written: u64,
    doc: std::borrow::Cow<'a, Doc>,
    #[serde(skip_serializing_if = "Option::is_none")]
    documents: Option<documents::DocumentsOut<'a>>,
    clashes: &'a [Clash],
}

impl<'a> PayloadOut<'a> {
    fn of(state: &'a State, now: u64) -> Self {
        let doc = if state.preferences.records.hosts
            && state.preferences.records.snippets
            && state.preferences.credentials
        {
            std::borrow::Cow::Borrowed(&state.doc)
        } else {
            std::borrow::Cow::Owned(Doc {
                records: state
                    .doc
                    .records
                    .iter()
                    .filter(|(k, _)| scope_has(state.preferences, k))
                    .map(|(k, r)| (k.clone(), r.clone()))
                    .collect(),
            })
        };
        Self {
            schema: wire_schema(&doc),
            hosts_version: hosts_wire_version(&doc),
            snippets_version: if doc.records.iter().any(|(key, record)| {
                key.starts_with("snippet:")
                    && record.alive()
                    && record
                        .fields
                        .get("description")
                        .is_some_and(|cell| !cell.value.is_null())
            }) {
                interchange::SNIPPETS_VERSION
            } else {
                1
            },
            device: &state.device,
            seq: state.seq,
            written: now,
            doc,
            documents: documents::DocumentsOut::of(state),
            clashes: &state.untold,
        }
    }
}

/// What one object holds, past its [`Header`].
#[derive(Deserialize)]
struct Payload {
    device: String,
    seq: u64,
    #[serde(default)]
    written: u64,
    doc: Doc,
    #[serde(default)]
    documents: documents::DocumentsIn,
    /// Clashes this device settled in the sync that wrote this object,
    /// so the device whose value lost is told too.
    #[serde(default)]
    clashes: Vec<Clash>,
}

/// This device's base, kept beside `hosts.json`.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    /// A restored schema-one profile must see certificate snapshots as peer
    /// objects. Its own-object cleanup otherwise removes that newer format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    previous_publisher: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    snippet_fork: Option<snippet_profile::LibraryFork>,
    /// Earlier local publishers also receive conflicts on their original stamps.
    /// A sequence marks cleanup still owed through the last locally committed snapshot.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    publisher_history: BTreeMap<String, Option<u64>>,
    /// The installed header also protects any staged document until adoption finishes.
    #[serde(skip)]
    local_schema: u32,
    device: String,
    seq: u64,
    clock: Clock,
    /// The newest object number read from each other device: an older
    /// one offered later is a replay, and is not read.
    seen: BTreeMap<String, u64>,
    /// The merged state of the last sync, kept in a file of its own
    /// (`.doc` beside this one), read only when a sync merges.
    #[serde(skip)]
    doc: Doc,
    #[serde(skip)]
    projects: documents::LocalDocument,
    #[serde(default)]
    project_sync: documents::Metadata,
    #[serde(default)]
    preferences: SyncPreferences,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    choices: Vec<choices::Choice>,
    #[serde(default)]
    last_success: Option<u64>,
    #[serde(skip)]
    settings: documents::LocalDocument,
    #[serde(default)]
    settings_sync: documents::Metadata,
    /// Whether the target has this device's part of `doc`: false between
    /// a sync that saved edits of its own here and the publish after it.
    #[serde(default = "yes")]
    published: bool,
    /// What the lists saved here hashed to when `doc` was saved: lists
    /// that still hash to it, with nothing new on the target, need no
    /// merge.
    #[serde(default)]
    fingerprint: String,
    /// Failed reads are backed off by exact object number, so a forged one
    /// far ahead hides nothing behind it. Unlisted failures are forgotten.
    #[serde(default)]
    failed: Failed,
    /// Whether a sync was saved whole here since this state began: until
    /// then each sync is a first one.
    #[serde(default = "yes")]
    joined: bool,
    /// When this device last wrote its object.
    #[serde(default)]
    written: u64,
    /// Whether a merge's state is kept (`.staged` beside this one), from
    /// before its lists are saved until its base is: values the lists then
    /// hold are the merge's, not edits.
    #[serde(default)]
    staged: bool,
    /// Clashes not yet written to the target for the others.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    untold: Vec<Clash>,
    /// When a base that only other devices changed is written again, so
    /// no object here keeps what they deleted or replaced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    echo_due: Option<u64>,
    /// Names in this device's folder that will not go (a planted folder it
    /// cannot empty): left alone, and numbered past.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    stuck: BTreeSet<String>,
    /// Devices whose newest object is read again at the next sync,
    /// though read already: it held a change this device did not take.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    reread: BTreeSet<String>,
}

const fn yes() -> bool {
    true
}

impl State {
    fn cleanup_due(&self) -> bool {
        self.publisher_history.values().any(Option::is_some)
    }

    /// Leave retirement a read while any object under this publisher's
    /// watermark is eligible, even after the last committed snapshot is gone.
    fn peer_failure_limit(&self, device: &str, list: &[(u64, String)], now: u64) -> usize {
        let reserved = self
            .publisher_history
            .get(device)
            .copied()
            .flatten()
            .is_some_and(|through| {
                list.iter().any(|(seq, _)| {
                    *seq <= through && !failed_lately(&self.failed, device, *seq, now)
                })
            });
        TRIES - usize::from(reserved)
    }

    /// Whether this state needs nothing done: joined, published, nothing
    /// kept back, and written lately.
    fn idle(&self, now: u64) -> bool {
        self.joined
            && self.published
            && !self.cleanup_due()
            && !self.staged
            && self.reread.is_empty()
            && self.project_sync.retry.is_empty()
            && self.settings_sync.retry.is_empty()
            && self.choices.iter().all(|c| c.use_remote.is_none())
            && self.untold.is_empty()
            && self
                .echo_due
                .is_none_or(|due| now < due && due <= now.saturating_add(ECHO_DELAY_MS))
            && now.saturating_sub(self.written) < KEEPALIVE_MS
    }

    fn new() -> Result<Self, SyncError> {
        let mut id = [0u8; 16];
        rand::TryRng::try_fill_bytes(&mut rand::rngs::SysRng, &mut id)
            .map_err(|_| SyncError::Target("no randomness from the system".into()))?;
        let device = id.iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        Ok(Self {
            previous_publisher: None,
            snippet_fork: None,
            publisher_history: BTreeMap::new(),
            local_schema: BASE_SCHEMA,
            clock: Clock::new(device.clone()),
            device,
            seq: 0,
            seen: BTreeMap::new(),
            doc: Doc::default(),
            projects: documents::LocalDocument::default(),
            project_sync: documents::Metadata::default(),
            preferences: SyncPreferences::default(),
            choices: Vec::new(),
            last_success: None,
            settings: documents::LocalDocument::default(),
            settings_sync: documents::Metadata::default(),
            published: true,
            fingerprint: String::new(),
            failed: BTreeMap::new(),
            joined: false,
            written: 0,
            staged: false,
            untold: Vec::new(),
            echo_due: None,
            stuck: BTreeSet::new(),
            reread: BTreeSet::new(),
        })
    }
}

/// What a merge left to adopt and publish.
struct Pending {
    /// Both adoption and retirement compare records at this merge's retention boundary.
    merged_at: u64,
    next_choices: Vec<choices::Choice>,
    preferences: SyncPreferences,
    /// The state as saved on disk, parts adopted into it as they are
    /// saved here.
    state: State,
    /// The merged state, as this device saves it.
    base: Doc,
    projects: Option<documents::LocalDocument>,
    project_sync: documents::Metadata,
    settings: Option<documents::LocalDocument>,
    settings_sync: documents::Metadata,
    /// The clashes this sync settled, for the object it writes.
    clashes: Vec<Clash>,
    /// This device's newest object on the target.
    own_seq: u64,
    /// Whether the merge gave stamps of this device's: edits, repairs,
    /// or values a first sync brought. Only then do the others need a new
    /// object; what came from them they read from theirs.
    own: bool,
    /// The newest object read from each other device, and those that
    /// failed, kept once every part is adopted.
    seen: BTreeMap<String, u64>,
    failed: Failed,
    /// Failed peer reads in this pass also count against retirement's per-device limit.
    peer_failures: BTreeMap<String, usize>,
    /// The devices whose objects this sync read, and those to read again
    /// next time: their objects held what was declined.
    read_from: BTreeSet<String>,
    reread: BTreeSet<String>,
    /// Whether this sync set the echo: undone when what was declined
    /// leaves the base as it was.
    echo_set: bool,
    /// The identity records the others' objects held: a cell there is
    /// theirs, whatever device its stamp names.
    offered: BTreeMap<String, Record>,
    /// Names in this device's folder it did not write: removed at publish.
    forged: Vec<String>,
    /// The merged lists' fingerprint, kept likewise.
    fingerprint: String,
    /// The parts adopted so far.
    adopted: BTreeSet<&'static str>,
}

/// The other devices, through `target`, sealed with `key`.
#[derive(Debug)]
pub struct Remote {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Inner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Remote")
            .field("state", &self.state_path)
            .finish_non_exhaustive()
    }
}

struct Inner {
    max_schema: u32,
    target: Arc<dyn Target>,
    key: SyncKey,
    state_path: PathBuf,
    legacy_path: Option<PathBuf>,
    snippet_directory: Option<PathBuf>,
    pending: Mutex<Option<Pending>>,
    idle_merge: std::sync::atomic::AtomicBool,
    /// Wall-clock milliseconds; a test moves it.
    now: fn() -> u64,
}

fn target_error(error: &std::io::Error) -> SyncError {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::NetworkDown
        | ErrorKind::NetworkUnreachable
        | ErrorKind::HostUnreachable
        | ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::TimedOut
        | ErrorKind::NotConnected => SyncError::Offline(error.to_string()),
        _ => SyncError::Target(error.to_string()),
    }
}

fn read_local(
    key: &SyncKey,
    path: &Path,
    kind: &str,
) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, SyncError> {
    match std::fs::read(path) {
        Ok(bytes) => {
            if let Ok(plain) = key.open_local(kind, &bytes) {
                return Ok(Some(plain));
            }
            // Written by a build that did not seal it: taken as it is,
            // sealed at the next save, so an upgrade keeps this
            // device's id and base.
            if !crate::seal::is_sealed_local(&bytes)
                && serde_json::from_slice::<serde::de::IgnoredAny>(&bytes).is_ok()
            {
                return Ok(Some(zeroize::Zeroizing::new(bytes)));
            }
            tracing::warn!(kind, "a sync state file does not open; it is taken as lost");
            Ok(None)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(SyncError::Target(format!("the sync state: {e}"))),
    }
}

impl Remote {
    /// Syncs through `target` with `key`. On first use, fork the base at
    /// `state_path` for the independently editable v2 snippet library.
    #[must_use]
    pub fn new(target: Arc<dyn Target>, key: SyncKey, state_path: PathBuf) -> Self {
        let directory = state_path.parent().unwrap_or(Path::new(".")).to_owned();
        Self::with_library(target, key, state_path, directory)
    }

    pub(crate) fn with_library(
        target: Arc<dyn Target>,
        key: SyncKey,
        state_path: PathBuf,
        directory: PathBuf,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                max_schema: SCHEMA,
                target,
                key,
                state_path: Self::profile_path(&state_path),
                legacy_path: Some(state_path),
                snippet_directory: Some(directory),
                pending: Mutex::new(None),
                idle_merge: std::sync::atomic::AtomicBool::new(false),
                now: now_ms,
            }),
        }
    }

    pub(crate) fn profile_path(legacy: &Path) -> PathBuf {
        let mut dir = legacy.as_os_str().to_owned();
        dir.push(".snippets-v2");
        PathBuf::from(dir).join("state")
    }

    pub(crate) fn local_history(
        path: &Path,
        key: &SyncKey,
        local: Option<&SyncData>,
    ) -> Result<tauminus_app::ports::SyncHistory, SyncError> {
        let Some(plain) = read_local(key, path, "state")? else {
            return Ok(tauminus_app::ports::SyncHistory::default());
        };
        let (state, _) = Inner::decode_header(SCHEMA, Some(&plain))?;
        let mut pending = !state.published || state.staged;
        if let Some(local) = local {
            pending |= Encoded::of(local)?.print(local.preferences) != state.fingerprint;
        }
        Ok(tauminus_app::ports::SyncHistory {
            device: Some(short(&state.device).to_owned()),
            last_success: state.last_success,
            pending,
            conflicts: state
                .choices
                .iter()
                .filter(|c| !c.recovery_only && scope_has(state.preferences, &c.record))
                .map(choices::Choice::view)
                .collect(),
        })
    }

    /// Most engine tests exercise one already-selected storage generation.
    #[cfg(test)]
    fn at_profile(target: Arc<dyn Target>, key: SyncKey, state_path: PathBuf) -> Self {
        Self::with_clock(target, key, state_path, now_ms)
    }

    #[cfg(test)]
    fn with_clock(
        target: Arc<dyn Target>,
        key: SyncKey,
        state_path: PathBuf,
        now: fn() -> u64,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                max_schema: SCHEMA,
                target,
                key,
                state_path,
                legacy_path: None,
                snippet_directory: None,
                pending: Mutex::new(None),
                idle_merge: std::sync::atomic::AtomicBool::new(false),
                now,
            }),
        }
    }
}

/// Starts sync on an empty `target`: a new sync key, wrapped under
/// `passphrase` in its key file. Runs Argon2id; blocking.
///
/// # Errors
/// The target already has a key file, or cannot be written.
pub fn create(
    target: &dyn Target,
    passphrase: &str,
    kdf: crate::seal::Kdf,
) -> Result<SyncKey, SyncError> {
    if passphrase.chars().count() < MIN_PASSPHRASE {
        return Err(SyncError::Sealed(format!(
            "the sync passphrase needs at least {MIN_PASSPHRASE} characters"
        )));
    }
    target.refresh().map_err(|e| target_error(&e))?;
    if target
        .list()
        .map_err(|e| target_error(&e))?
        .iter()
        .any(|n| n == KEY)
    {
        return Err(SyncError::Target(
            "it already holds a sync key; join it with its passphrase".into(),
        ));
    }
    let key = SyncKey::random().map_err(|e| SyncError::Sealed(e.to_string()))?;
    let file = key
        .wrap(passphrase, kdf)
        .map_err(|e| SyncError::Sealed(e.to_string()))?;
    target.put_new(KEY, &file).map_err(|e| target_error(&e))?;
    target.flush().map_err(|e| target_error(&e))?;
    Ok(key)
}

/// Joins sync on `target`: its sync key, unwrapped with `passphrase`.
/// Runs Argon2id; blocking.
///
/// # Errors
/// No key file, a wrong passphrase, or the target cannot be read.
pub fn join(target: &dyn Target, passphrase: &str) -> Result<SyncKey, SyncError> {
    target.refresh().map_err(|e| target_error(&e))?;
    let file = target
        .get(KEY, MAX_KEY_FILE)
        .map_err(|e| target_error(&e))?;
    SyncKey::unwrap(&file, passphrase).map_err(|e| SyncError::Sealed(e.to_string()))
}

impl SyncRemote for Remote {
    fn history(&self) -> BoxFuture<'_, Result<tauminus_app::ports::SyncHistory, SyncError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                Remote::local_history(&inner.state_path, &inner.key, None)
            })
            .await
            .map_err(|e| SyncError::Target(e.to_string()))?
        })
    }

    fn resolve(&self, id: String, use_remote: bool) -> BoxFuture<'_, Result<(), SyncError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || {
                let (mut state, _) = inner.load()?;
                let choice = state
                    .choices
                    .iter_mut()
                    .find(|c| {
                        !c.recovery_only && c.id() == id && scope_has(state.preferences, &c.record)
                    })
                    .ok_or_else(|| {
                        SyncError::Invalid("this conflict has changed; review it again".into())
                    })?;
                choice.use_remote = Some(use_remote);
                let (staged, lost) = inner.load_legacy(&mut state, true)?;
                if lost {
                    return Err(SyncError::Invalid(
                        "the conflict base is missing; sync again".into(),
                    ));
                }
                inner.save_state(&mut state, staged.as_ref())
            })
            .await
            .map_err(|e| SyncError::Target(e.to_string()))?
        })
    }

    fn merge(&self, local: SyncData) -> BoxFuture<'_, Result<Merged, SyncError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || inner.merge(local))
                .await
                .map_err(|e| SyncError::Target(e.to_string()))?
        })
    }

    fn adopt(&self, part: SyncPart) -> BoxFuture<'_, Result<(), SyncError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || inner.adopt(part))
                .await
                .map_err(|e| SyncError::Target(e.to_string()))?
        })
    }

    fn decline(&self, identities: Vec<String>) -> BoxFuture<'_, Result<(), SyncError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            inner.decline(&identities);
            Ok(())
        })
    }

    fn publish(&self) -> BoxFuture<'_, Result<(), SyncError>> {
        let inner = Arc::clone(&self.inner);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || inner.publish())
                .await
                .map_err(|e| SyncError::Target(e.to_string()))?
        })
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// The lists as their files hold them; the identities in a buffer wiped
/// when dropped.
struct Encoded {
    hosts: Vec<u8>,
    snippets: Vec<u8>,
    identities: zeroize::Zeroizing<Vec<u8>>,
    projects: Vec<u8>,
    settings: Vec<u8>,
}

impl Encoded {
    /// O(H + S).
    fn of(data: &SyncData) -> Result<Self, SyncError> {
        let invalid = |e: String| SyncError::Invalid(e);
        Ok(Self {
            hosts: interchange::hosts_to_json(&data.hosts).map_err(invalid)?,
            snippets: interchange::snippets_to_json(&data.snippets).map_err(invalid)?,
            identities: identities::to_json(&data.identities).map_err(invalid)?,
            settings: data
                .settings
                .as_ref()
                .filter(|_| data.preferences.settings)
                .map(settings::fingerprint_input)
                .transpose()
                .map_err(invalid)?
                .unwrap_or_default(),
            projects: if !Kind::Projects.available(data) || data.projects.synced().next().is_none()
            {
                Vec::new()
            } else {
                interchange::projects_to_json(&data.projects).map_err(invalid)?
            },
        })
    }

    /// Their hash: the same lists hash alike. O(H + S).
    fn print(&self, scope: SyncPreferences) -> String {
        use sha2::Digest as _;
        let mut hash = sha2::Sha256::new();
        if scope.records.hosts {
            hash.update(&self.hosts);
        }
        hash.update([0]);
        if scope.records.snippets {
            hash.update(&self.snippets);
        }
        hash.update([0]);
        hash.update(&*self.identities);
        hash.update([0]);
        hash.update(&self.projects);
        hash.update([0]);
        hash.update(&self.settings);
        hash.finalize()
            .iter()
            .fold(String::with_capacity(64), |mut hex, b| {
                let _ = write!(hex, "{b:02x}");
                hex
            })
    }

    /// Their flat records. O(H + S).
    fn flat(&self) -> Result<Flat, SyncError> {
        let mut flat = json_flat(&self.hosts, &HOST_KINDS)?;
        flat.extend(json_flat(&self.snippets, &SNIPPET_KINDS)?);
        flat.extend(json_flat(&self.identities, &identities::KINDS)?);
        Ok(flat)
    }
}

fn json_flat(bytes: &[u8], kinds: &[(&str, &str)]) -> Result<Flat, SyncError> {
    let file = serde_json::from_slice(bytes).map_err(|e| SyncError::Invalid(e.to_string()))?;
    Ok(flatten(&file, kinds))
}

/// The lists a doc holds, repaired where the merge broke them.
/// Cuts each group's and host's lists a merge grew past what one may
/// hold, keeping the first by key (tags, variables) or by place (rules),
/// as every device does: the union of two devices' tags can pass 32.
fn cut_to_limits(lists: &mut Map<String, Value>) -> Vec<String> {
    let mut cut = Vec::new();
    let max = tauminus_domain::MAX_HOSTS;
    if let Some(Value::Array(order)) = lists.get_mut(HOST_ORDER_KEY)
        && order.len() > max
    {
        order.truncate(max);
        cut.push(format!("Host order: kept the first {max} entries"));
    }
    for list in ["groups", "hosts"] {
        for record in lists
            .get_mut(list)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let name = record
                .get("label")
                .or_else(|| record.get("name"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let mut trim = |value: Option<&mut Value>, max: usize, what: &str| {
                if let Some(items) = value.and_then(Value::as_array_mut)
                    && items.len() > max
                {
                    items.truncate(max);
                    cut.push(format!(
                        "{name}: kept the first {max} {what} of both devices'"
                    ));
                }
            };
            trim(record.get_mut("tags"), tauminus_domain::MAX_TAGS, "tags");
            trim(
                record.get_mut("forwards"),
                tauminus_domain::MAX_FORWARDS,
                "forwarding rules",
            );
            trim(
                record.get_mut("settings").and_then(|s| s.get_mut("env")),
                tauminus_domain::MAX_ENV,
                "variables",
            );
        }
    }
    cut
}

/// The identity records `doc` holds.
fn identity_records(doc: Doc) -> BTreeMap<String, Record> {
    doc.records
        .into_iter()
        .filter(|(key, _)| key.starts_with("identity:"))
        .collect()
}

fn lists_of(doc: &Doc) -> Result<(SyncData, Vec<tauminus_domain::Repair>, Vec<String>), SyncError> {
    let flat: Flat = doc
        .records
        .iter()
        .filter(|(_, r)| r.alive())
        .map(|(k, r)| (k.clone(), r.values()))
        .collect();
    let file = |version: u32, lists: Map<String, Value>| {
        let mut file = lists;
        file.insert("version".into(), Value::from(version));
        serde_json::to_vec(&Value::Object(file)).map_err(|e| SyncError::Invalid(e.to_string()))
    };
    let mut host_lists = unflatten(&flat, &HOST_KINDS);
    let cut = cut_to_limits(&mut host_lists);
    let hosts = file(interchange::HOSTS_VERSION, host_lists)?;
    let snippets = file(
        interchange::SNIPPETS_VERSION,
        unflatten(&flat, &SNIPPET_KINDS),
    )?;
    let (hosts, repairs) = interchange::hosts_from_json(&hosts).map_err(SyncError::Invalid)?;
    let snippets = interchange::snippets_from_json(&snippets).map_err(SyncError::Invalid)?;
    let (identities, unread) = identities::from_lists(&unflatten(&flat, &identities::KINDS));
    let mut cut = cut;
    cut.extend(unread);
    Ok((
        SyncData {
            hosts,
            snippets,
            identities,
            ..SyncData::default()
        },
        repairs,
        cut,
    ))
}

/// The listing and local publisher objects observed before reading peer state.
struct ListedObjects {
    names: Vec<String>,
    own_seq: u64,
    forged: Vec<String>,
}

struct LegacyMerge {
    base: Doc,
    data: SyncData,
    repairs: Vec<tauminus_domain::Repair>,
    found: Vec<Clash>,
    edited: bool,
}

fn merge_scoped_records(
    state: &mut State,
    read: &mut Read,
    encoded: &Encoded,
    staged: Option<&Doc>,
    local: SyncData,
    now: u64,
    notices: &mut Vec<String>,
) -> Result<LegacyMerge, SyncError> {
    let preferences = local.preferences;
    let mut parked = BTreeMap::new();
    if !preferences.records.hosts || !preferences.records.snippets || !preferences.credentials {
        parked.extend(
            state
                .doc
                .records
                .extract_if(.., |k, _| !scope_has(preferences, k)),
        );
        read.theirs.records.retain(|k, _| scope_has(preferences, k));
    }
    let mut merged = merge_legacy(
        state,
        preferences,
        &read.theirs,
        encoded,
        staged,
        now,
        notices,
    )?;
    state.doc.records.extend(parked.clone());
    merged.base.records.extend(parked);
    merged.data.preferences = preferences;
    if !preferences.records.hosts {
        merged.data.hosts = local.hosts;
    }
    if !preferences.records.snippets {
        merged.data.snippets = local.snippets;
    }
    if !preferences.credentials {
        merged.data.identities = local.identities;
    }
    merged.data.projects_unavailable = local.projects_unavailable;
    merged.data.projects = local.projects;
    merged.data.settings = local.settings;
    Ok(merged)
}

struct ReviewedClashes {
    shown: Vec<SyncClash>,
    next_choices: Vec<choices::Choice>,
    resolved: Vec<String>,
}

fn review_clashes(
    state: &State,
    base: &Doc,
    projects: Option<&documents::LocalDocument>,
    settings: &mut documents::Prepared,
    told: &[Clash],
    peer: &[Clash],
) -> ReviewedClashes {
    let doc_for = |key: &str| {
        if Kind::Settings.record(key) {
            &settings.saved.as_ref().unwrap_or(&state.settings).doc
        } else if Kind::Projects.record(key) {
            &projects.unwrap_or(&state.projects).doc
        } else {
            base
        }
    };
    let shown = told
        .iter()
        .chain(peer)
        .map(|clash| sync_clash(doc_for(&clash.record), clash))
        .collect();
    let mut choices: BTreeMap<_, _> = state
        .choices
        .iter()
        .filter(|c| c.current(doc_for(&c.record)))
        .map(|c| ((c.record.clone(), c.field.clone()), c.clone()))
        .collect();
    for clash in told.iter().chain(peer) {
        if let Some(choice) = choices::Choice::from_clash(state, doc_for(&clash.record), clash) {
            choices
                .entry((choice.record.clone(), choice.field.clone()))
                .or_insert(choice);
        }
    }
    for choice in std::mem::take(&mut settings.held) {
        choices.insert((choice.record.clone(), choice.field.clone()), choice);
    }
    let resolved = state
        .choices
        .iter()
        .filter(|c| !Kind::Settings.record(&c.record))
        .filter_map(|c| {
            let expected = if c.use_remote? { &c.remote } else { &c.local };
            let cell = doc_for(&c.record)
                .records
                .get(&c.record)?
                .fields
                .get(&c.field)?;
            (cell.value == *expected && cell.at != c.at && cell.at.device == state.device)
                .then(|| c.id())
        })
        .chain(std::mem::take(&mut settings.resolved))
        .collect();
    let next_choices = choices.into_values().collect();
    ReviewedClashes {
        shown,
        next_choices,
        resolved,
    }
}

fn merge_legacy(
    state: &mut State,
    scope: SyncPreferences,
    theirs: &Doc,
    encoded: &Encoded,
    staged: Option<&Doc>,
    now: u64,
    notices: &mut Vec<String>,
) -> Result<LegacyMerge, SyncError> {
    let mut flat = encoded.flat()?;
    flat.retain(|k, _| scope_has(scope, k));
    let deleted = state
        .snippet_fork
        .as_ref()
        .filter(|_| scope.records.snippets)
        .map(|fork| fork.reconcile(&mut flat, &state.doc, staged))
        .transpose()?
        .unwrap_or_default();
    let stamp_base = if state.joined { &state.doc } else { theirs };
    keep_legacy_fields(&mut flat, stamp_base);
    if scope.records.hosts {
        carry_empty_host_order(&mut flat, &state.doc, staged);
    }
    let (mut merged, found, mut edited) = join_docs(
        JoinInput {
            base: &state.doc,
            ancestor: state
                .snippet_fork
                .as_ref()
                .and_then(|fork| fork.seed.as_ref()),
            theirs,
            flat: &flat,
            staged,
            first: !state.joined,
        },
        &state.device,
        &mut state.clock,
        now,
        notices,
    );
    for key in deleted {
        let record = merged.records.entry(key).or_default();
        if record.alive() {
            record.fields.clear();
            record.gone = Some(state.clock.tick(now));
            edited = true;
        }
    }
    edited |= choices::apply(&state.choices, &mut merged, &mut state.clock, now);
    let (data, repairs, cut) = lists_of(&merged)?;
    notices.extend(cut);
    // Changes made by legacy list validation and repair also travel to peers.
    let mut saved = Encoded::of(&data)?.flat()?;
    keep_legacy_fields(&mut saved, &merged);
    carry_empty_host_order(&mut saved, &merged, None);
    saved.retain(|k, _| scope_has(scope, k));
    let (base, normalized) = stamp_with(merged, None, &saved, &mut state.clock, now, true);
    Ok(LegacyMerge {
        base,
        data,
        repairs,
        found,
        edited: edited || !normalized.is_empty(),
    })
}

/// A record's name for the user: a host's label, else its name, else its
/// id.
fn record_name(doc: &Doc, key: &str) -> String {
    if key == HOST_ORDER_RECORD {
        return "Host order".to_owned();
    }
    let values = doc.records.get(key).map(Record::values);
    values
        .as_ref()
        .and_then(|v| v.get("label").or_else(|| v.get("name")))
        .and_then(Value::as_str)
        .map_or_else(|| key.to_owned(), str::to_owned)
}

/// A device id as the user sees it: its first eight digits.
fn short(device: &str) -> &str {
    device.get(..8).unwrap_or(device)
}

fn next_sequence(seq: u64) -> Result<u64, SyncError> {
    seq.checked_add(1)
        .ok_or_else(|| SyncError::Invalid("this device's object number ran out".into()))
}

fn shown(value: &Value) -> String {
    match value {
        Value::Null => "(none)".into(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

impl Inner {
    fn doc_path(&self) -> PathBuf {
        self.state_path.with_extension("doc")
    }

    fn staged_path(&self) -> PathBuf {
        self.state_path.with_extension("staged")
    }

    /// The state without its doc, and whether it was on disk. A state
    /// that does not open under this key (another key's, from before the
    /// state was sealed, or damaged) counts as none: this device syncs
    /// again as a first sync.
    fn load(&self) -> Result<(State, bool), SyncError> {
        self.prepare_snippet_profile()?;
        let header = self.read_local(&self.state_path, "state")?;
        let (state, present) =
            Self::decode_header(self.max_schema, header.as_deref().map(Vec::as_slice))?;
        if let (Some(directory), Some(generation)) = (
            self.snippet_directory.as_deref(),
            state
                .snippet_fork
                .as_ref()
                .and_then(|fork| fork.generation.as_deref()),
        ) {
            tauminus_store::JsonSnippetStore::finish_fork(directory, generation)
                .map_err(|error| SyncError::Target(error.to_string()))?;
        }
        Ok((state, present))
    }

    fn decode_header(max_schema: u32, header: Option<&[u8]>) -> Result<(State, bool), SyncError> {
        match header {
            Some(plain) => {
                #[derive(Deserialize)]
                struct LocalHeader {
                    schema: Option<u32>,
                }
                let invalid = |e| SyncError::Invalid(format!("the sync state: {e}"));
                let header: LocalHeader = serde_json::from_slice(plain).map_err(invalid)?;
                let mut state = if let Some(schema) = header.schema {
                    if schema > max_schema {
                        return Err(SyncError::Newer(format!("local sync format {schema}")));
                    }
                    let mut saved: VersionedState<State> =
                        serde_json::from_slice(plain).map_err(invalid)?;
                    saved.state.local_schema = schema;
                    // Earlier certificate builds recorded only the immediate
                    // predecessor. Its observed watermark is an upper bound;
                    // retirement still checks the authenticated document.
                    if let Some(id) = &saved.state.previous_publisher {
                        saved
                            .state
                            .publisher_history
                            .entry(id.clone())
                            .or_insert_with(|| saved.state.seen.get(id).copied());
                    }
                    saved.state
                } else {
                    serde_json::from_slice(plain).map_err(invalid)?
                };
                // Older headers can contain ordinary choices for fields that require local review.
                state
                    .choices
                    .retain(|c| c.held || choices::allows_clash(&c.record, &c.field));
                Ok((state, true))
            }
            None => Ok((State::new()?, false)),
        }
    }

    /// The doc at `path`, sealed as `kind`; `None` when it is not there or
    /// does not open.
    fn load_doc(&self, path: &Path, kind: &str) -> Result<Option<Doc>, SyncError> {
        match self.read_local(path, kind)? {
            Some(plain) => serde_json::from_slice(&plain)
                .map(Some)
                .map_err(|e| SyncError::Invalid(format!("the sync state: {e}"))),
            None => Ok(None),
        }
    }

    fn load_legacy(
        &self,
        state: &mut State,
        on_disk: bool,
    ) -> Result<(Option<Doc>, bool), SyncError> {
        if !on_disk {
            return Ok((None, false));
        }
        let base = self.load_doc(&self.doc_path(), "doc")?;
        let lost_base = base.is_none() && state.joined;
        // A backup that kept only the state header joins again as a first sync.
        state.joined &= !lost_base;
        state.doc = base.unwrap_or_default();
        let staged = if state.staged {
            self.load_doc(&self.staged_path(), "staged")?
        } else {
            None
        };
        Ok((staged, lost_base))
    }

    /// A local state file's plaintext, `None` when it is missing or does
    /// not open under this key.
    fn read_local(
        &self,
        path: &Path,
        kind: &str,
    ) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>, SyncError> {
        read_local(&self.key, path, kind)
    }

    // A downgraded client may have already seen every remote object and rely
    // solely on its local base. It must fail to deserialize its state before
    // merging or publishing, including while a certificate is only staged.
    fn save_state(&self, state: &mut State, staged: Option<&Doc>) -> Result<(), SyncError> {
        let mut schema = wire_schema(&state.doc).max(staged.map_or(BASE_SCHEMA, wire_schema));
        if state.staged {
            schema = schema.max(state.local_schema);
        }
        state.local_schema = schema;
        if schema == BASE_SCHEMA {
            state.previous_publisher = None;
        }
        self.save_header(state)
    }

    fn save_header(&self, state: &State) -> Result<(), SyncError> {
        let schema = state.local_schema;
        if schema > BASE_SCHEMA {
            self.save_local(&self.state_path, "state", &VersionedState { schema, state })
        } else {
            self.save_local(&self.state_path, "state", state)
        }
    }

    /// Writes `value` as local state file `kind`, sealed under this key.
    fn save_local<T: Serialize>(
        &self,
        path: &Path,
        kind: &str,
        value: &T,
    ) -> Result<(), SyncError> {
        let plain = zeroize::Zeroizing::new(
            serde_json::to_vec(value).map_err(|e| SyncError::Invalid(e.to_string()))?,
        );
        let sealed = self
            .key
            .seal_local(kind, &plain)
            .map_err(|e| SyncError::Sealed(e.to_string()))?;
        write_file(path, &sealed)
    }

    /// This device's newest object on the target, and the names in its
    /// folder it did not write. A number past the state's is one a sync
    /// cut short wrote, or a state restored from a backup knows nothing
    /// of: it counts if it opens under the key and names this device.
    /// Anything else the target planted. O(n), plus a read for each name
    /// past the state's.
    fn own_objects(
        &self,
        state: &State,
        names: &[String],
    ) -> Result<(u64, Vec<String>), SyncError> {
        let mut own_seq = 0;
        let mut past: Vec<(u64, &String)> = Vec::new();
        for (name, (device, seq)) in names.iter().filter_map(|n| Some((n, parse_object(n)?))) {
            if device != state.device {
                continue;
            }
            // Left alone, but numbered past: a state restored from a backup
            // may hold a name since taken by this device's own object.
            if state.stuck.contains(name) {
                if seq > state.seq && seq - state.seq <= 1 << 32 {
                    own_seq = own_seq.max(seq);
                }
                continue;
            }
            if seq <= state.seq {
                own_seq = own_seq.max(seq);
            } else {
                past.push((seq, name));
            }
        }
        // Newest first: the first that opens is this device's last, and
        // every other past the state goes. At most so many are read: a
        // sync cut short leaves one or two; many more were planted.
        past.sort_unstable_by_key(|(seq, _)| std::cmp::Reverse(*seq));
        let mut forged = Vec::new();
        let mut found = false;
        for (n, (seq, name)) in past.into_iter().enumerate() {
            if found {
                forged.push(name.clone());
                continue;
            }
            // Unread, it may be this device's: numbering starts past it,
            // if it is within the numbers a device could have used.
            if n >= TRIES_PER_SYNC {
                if seq - state.seq <= 1 << 32 {
                    own_seq = own_seq.max(seq);
                }
                forged.push(name.clone());
                continue;
            }
            match self.read_object(&state.device, seq, name) {
                Ok(_) => {
                    own_seq = own_seq.max(seq);
                    found = true;
                }
                Err(
                    error @ (SyncError::Target(_) | SyncError::Newer(_) | SyncError::Offline(_)),
                ) => return Err(error),
                Err(_) => forged.push(name.clone()),
            }
        }
        Ok((own_seq, forged))
    }

    fn merge(&self, local: SyncData) -> Result<Merged, SyncError> {
        self.idle_merge
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let (mut state, on_disk) = self.load()?;
        let now = (self.now)();
        self.target.refresh().map_err(|e| target_error(&e))?;
        let names = self.target.list().map_err(|e| target_error(&e))?;
        state.stuck.retain(|n| names.contains(n));
        let (own_seq, forged) = self.own_objects(&state, &names)?;
        let preferences = local.preferences;
        let scope_changed = preferences != state.preferences;
        let encoded = Encoded::of(&local)?;
        // Nothing edited here since the last sync, nothing new from the
        // others, this device's state on the target and fresh: the lists
        // stand, and the doc is not read.
        if forged.is_empty()
            && own_seq == state.seq
            && !scope_changed
            && state.idle(now)
            && state.project_sync.enabled == Kind::Projects.available(&local)
            && state.settings_sync.enabled == Kind::Settings.available(&local)
            && encoded.print(preferences) == state.fingerprint
            && local
                .settings
                .as_ref()
                .filter(|_| preferences.settings)
                .is_none_or(|doc| settings::held_values_match(doc, &state.choices))
            && nothing_new(&state, &names, now)
        {
            *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = None;
            self.idle_merge
                .store(true, std::sync::atomic::Ordering::Relaxed);
            return Ok(Merged {
                resolved: Vec::new(),
                data: local,
                repairs: Vec::new(),
                clashes: Vec::new(),
                notices: Vec::new(),
            });
        }
        self.merge_changes(
            state,
            on_disk,
            ListedObjects {
                names,
                own_seq,
                forged,
            },
            local,
            &encoded,
            now,
        )
    }

    fn merge_changes(
        &self,
        mut state: State,
        on_disk: bool,
        objects: ListedObjects,
        local: SyncData,
        encoded: &Encoded,
        now: u64,
    ) -> Result<Merged, SyncError> {
        let ListedObjects {
            names,
            own_seq,
            forged,
        } = objects;
        let preferences = local.preferences;
        let scope_changed = preferences != state.preferences;
        let (staged, lost_base) = self.load_legacy(&mut state, on_disk)?;
        let projects = Kind::Projects.load(self, &mut state, on_disk, &local)?;
        let settings = Kind::Settings.load(self, &mut state, on_disk, &local)?;
        let mut read = self.read_others(
            &state,
            &names,
            now,
            scope_changed,
            (Kind::Projects.available(&local) && (!state.project_sync.enabled || projects.first))
                || (Kind::Settings.available(&local)
                    && (!state.settings_sync.enabled || settings.first)),
        )?;
        let mut notices = read.take_notices(lost_base);
        let LegacyMerge {
            base,
            mut data,
            repairs,
            mut found,
            edited,
        } = merge_scoped_records(
            &mut state,
            &mut read,
            encoded,
            staged.as_ref(),
            local,
            now,
            &mut notices,
        )?;
        let mut pass = documents::MergePass {
            inner: self,
            state: &mut state,
            read: &mut read,
            local: &mut data,
            now,
        };
        let mut settings = pass.prepare(Kind::Settings, &settings, &encoded.settings)?;
        let projects = pass.prepare(Kind::Projects, &projects, &encoded.projects)?;
        notices.extend(projects.notices);
        found.extend(projects.clashes);
        notices.append(&mut settings.notices);
        found.append(&mut settings.clashes);
        let own =
            scope_changed || edited || projects.edited || settings.edited || !found.is_empty();
        let mut told = with_untold(&state.untold, found.into_iter().map(masked).collect());
        told.retain(|c| scope_has(preferences, &c.record));
        read.told.retain(|c| scope_has(preferences, &c.record));
        let ReviewedClashes {
            shown: shown_clashes,
            next_choices,
            resolved,
        } = review_clashes(
            &state,
            &base,
            projects.saved.as_ref(),
            &mut settings,
            &told,
            &read.told,
        );
        let pending = Pending {
            merged_at: now,
            next_choices,
            preferences,
            state,
            base,
            projects: projects.saved,
            project_sync: projects.metadata,
            settings: settings.saved,
            settings_sync: settings.metadata,
            clashes: told,
            own_seq,
            own,
            seen: read.seen,
            failed: read.failed,
            peer_failures: read.failure_counts,
            read_from: read.from,
            echo_set: false,
            offered: identity_records(read.theirs),
            reread: BTreeSet::new(),
            forged,
            fingerprint: Encoded::of(&data)?.print(preferences),
            adopted: BTreeSet::new(),
        };
        self.stage(pending, now)?;
        Ok(Merged {
            resolved,
            data,
            repairs,
            clashes: shown_clashes,
            notices,
        })
    }

    fn stage(&self, mut pending: Pending, now: u64) -> Result<(), SyncError> {
        let legacy_changed = pending.base != pending.state.doc;
        let project_changed = pending
            .projects
            .as_ref()
            .is_some_and(|doc| doc.doc != pending.state.projects.doc);
        let settings_changed = pending
            .settings
            .as_ref()
            .is_some_and(|doc| doc.doc != pending.state.settings.doc);
        // A base changed only by the other devices goes out after edits settle.
        pending.echo_set = !pending.own
            && (legacy_changed || project_changed || settings_changed)
            && pending.state.echo_due.is_none();
        if pending.echo_set {
            pending.state.echo_due = Some(now.saturating_add(ECHO_DELAY_MS));
        }
        // A crash between saving a held settings base and its header must
        // still recognize the earlier effective value on disk as intentional.
        let visible: BTreeSet<_> = pending
            .next_choices
            .iter()
            .filter(|c| c.held && !c.recovery_only)
            .map(choices::Choice::id)
            .collect();
        let mut held = BTreeSet::new();
        for choice in pending.state.choices.iter_mut().filter(|c| c.held) {
            let id = choice.id();
            choice.recovery_only = !visible.contains(&id);
            held.insert(id);
        }
        let new: Vec<_> = pending
            .next_choices
            .iter()
            .filter(|c| c.held && !held.contains(&c.id()))
            .cloned()
            .collect();
        pending.state.choices.extend(new);
        // Keep incoming stamps ahead of the list saves so a restart can recover them.
        if legacy_changed {
            self.save_local(&self.staged_path(), "staged", &pending.base)?;
            pending.state.staged = true;
        }
        // A base saved without the header after it remains owed a publish.
        if pending.own {
            pending.state.published = false;
        }
        self.save_state(&mut pending.state, Some(&pending.base))?;
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(pending);
        Ok(())
    }

    /// Each other device's newest readable object, joined; what they told
    /// this device it lost; and what the user should know.
    fn read_others(
        &self,
        state: &State,
        names: &[String],
        now: u64,
        scope_changed: bool,
        reread_documents: bool,
    ) -> Result<Read, SyncError> {
        let mut objects = others_objects(&state.device, names);
        let mut read = Read::from_listing(state, &objects);
        let mut failures: Vec<(String, usize, SyncError)> = Vec::new();
        // Devices read before are outside the budget: ids a target
        // invents cannot crowd them out.
        let (mut budget, mut untried) = (TRIES_PER_SYNC, 0);
        for (device, list) in &mut objects {
            list.sort_unstable_by_key(|(seq, _)| std::cmp::Reverse(*seq));
            let seen = state.seen.get(device).copied();
            let known = seen.is_some();
            let limit = state.peer_failure_limit(device, list, now);
            let (mut failed, mut last_error) = (0, None);
            for (seq, name) in list.iter() {
                // Read before: what it held is in the base already.
                let legacy = scope_changed || seen != Some(*seq) || state.reread.contains(device);
                if !legacy
                    && !reread_documents
                    && !state.project_sync.retry.contains(device)
                    && !state.settings_sync.retry.contains(device)
                {
                    break;
                }
                // An older object than one read before is a rollback.
                if seen.is_some_and(|seen| *seq < seen) {
                    read.notices.push(format!(
                        "device {}'s newest object is older than one read before",
                        short(device)
                    ));
                    break;
                }
                if failed_lately(&read.failed, device, *seq, now) {
                    continue;
                }
                if !known && budget == 0 {
                    untried += 1;
                    break;
                }
                if failed == limit {
                    break;
                }
                match self.read_object(device, *seq, name) {
                    // An object not written for longer than a tombstone
                    // lives is a device gone: it may hold what was
                    // deleted since, and its older ones more so.
                    Ok(payload) if now.saturating_sub(payload.written) >= TOMBSTONE_MS => {
                        read.notices.push(format!(
                            "device {} has not synced for 90 days; its object is not read",
                            short(device)
                        ));
                        break;
                    }
                    Ok(payload) => {
                        read.accept(payload, device, state, legacy);
                        break;
                    }
                    Err(error @ (SyncError::Newer(_) | SyncError::Offline(_))) => {
                        return Err(error);
                    }
                    // The target could not be read: tried again next time.
                    Err(error @ SyncError::Target(_)) => {
                        failed += 1;
                        last_error = Some(error);
                        break;
                    }
                    // A damaged or forged object: not tried again, and the
                    // device's next older one is read instead.
                    // Said the first time only.
                    Err(error) => {
                        let tries = record_failure(&mut read.failed, device, *seq, now);
                        failed += 1;
                        if !known {
                            budget -= 1;
                        }
                        if tries > 1 {
                            continue;
                        }
                        last_error = Some(error);
                    }
                }
            }
            if failed > 0 {
                read.failure_counts.insert(device.clone(), failed);
            }
            if let Some(error) = last_error {
                failures.push((device.clone(), failed, error));
            }
        }
        read.notices.extend(failure_notices(failures));
        if untried > 0 {
            read.notices.push(format!(
                "{untried} device(s) new to this one were not read this time"
            ));
        }
        Ok(read)
    }

    /// The payload one object holds, checked: sealed with this key under
    /// its name, of a version this build reads, naming itself.
    fn read_object(&self, device: &str, seq: u64, name: &str) -> Result<Payload, SyncError> {
        // A file too large, or not a plain file, is a damaged object; the
        // target failing to send one is not.
        let sealed = self.target.get(name, MAX_OBJECT).map_err(|e| {
            if matches!(
                e.kind(),
                std::io::ErrorKind::InvalidData | std::io::ErrorKind::PermissionDenied
            ) {
                SyncError::Invalid(format!("{name}: {e}"))
            } else {
                target_error(&e)
            }
        })?;
        let packed = self
            .key
            .open(name, &sealed)
            .map_err(|e| SyncError::Sealed(e.to_string()))?;
        let plain = unpack(&packed, MAX_PLAIN)?;
        let invalid = |e: serde_json::Error| {
            SyncError::Invalid(format!("an object from another device: {e}"))
        };
        // The versions first: a newer format's doc may not parse here.
        let header: Header = serde_json::from_slice(&plain).map_err(invalid)?;
        if header.schema > self.max_schema
            || header.hosts_version > interchange::HOSTS_VERSION
            || header.snippets_version > interchange::SNIPPETS_VERSION
        {
            return Err(SyncError::Newer(format!(
                "format {}, hosts {}",
                header.schema, header.hosts_version
            )));
        }
        let mut payload: Payload = serde_json::from_slice(&plain).map_err(invalid)?;
        if payload.device != device || payload.seq != seq {
            return Err(SyncError::Sealed(format!("{name} names another object")));
        }
        payload
            .doc
            .records
            .retain(|key, _| !Kind::Projects.record(key) && !Kind::Settings.record(key));
        Ok(payload)
    }

    /// Keeps, for identities not taken here, what the base held of the
    /// other devices' values in place of the merge's, with this device's
    /// own edits; and reads again at the next sync every object this one
    /// read, whichever carried what was not taken: it is offered until
    /// taken. O(k·(f + log R)).
    fn decline(&self, identities: &[String]) {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pending) = pending.as_mut() else {
            return;
        };
        if identities.is_empty() {
            return;
        }
        let own = pending.state.device.clone();
        for id in identities {
            let key = format!("identity:{id}");
            let ours = pending.state.doc.records.get(&key).cloned();
            let mut record = pending.base.records.remove(&key).unwrap_or_default();
            let offered = pending.offered.get(&key);
            // Theirs out, what was here back. A cell is this device's
            // only if it stamped it and no other object held it: stamps
            // are the writer's to choose.
            record.fields.retain(|field, cell| {
                cell.at.device == own && offered.and_then(|o| o.fields.get(field)) != Some(cell)
            });
            if let Some(ours) = &ours {
                for (field, cell) in &ours.fields {
                    record
                        .fields
                        .entry(field.clone())
                        .or_insert_with(|| cell.clone());
                }
            }
            let theirs_gone = record.gone.as_ref().is_some_and(|gone| {
                gone.device != own || offered.and_then(|o| o.gone.as_ref()) == Some(gone)
            });
            if theirs_gone || record.gone.is_none() {
                record.gone = ours.as_ref().and_then(|o| o.gone.clone());
            }
            if record.alive() && record.fields.is_empty() && ours.is_none() {
                continue;
            }
            if !record.alive() {
                record.fields.clear();
            }
            pending.base.records.insert(key, record);
        }
        pending.reread.extend(pending.read_from.iter().cloned());
        // Nothing of theirs taken: no echo of it to write.
        if pending.echo_set
            && pending.base == pending.state.doc
            && pending
                .projects
                .as_ref()
                .is_none_or(|doc| doc.doc == pending.state.projects.doc)
            && pending
                .settings
                .as_ref()
                .is_none_or(|doc| doc.doc == pending.state.settings.doc)
        {
            pending.state.echo_due = None;
        }
    }

    /// Takes `part` of the merged state into the base on disk: it is what
    /// this device now holds.
    fn adopt(&self, part: SyncPart) -> Result<(), SyncError> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pending) = pending.as_mut() else {
            return Ok(());
        };
        let (name, kinds): (&'static str, &[&str]) = match part {
            SyncPart::Hosts => ("hosts", &["group:", "host:", "order:"]),
            SyncPart::Projects => ("projects", &[]),
            SyncPart::Settings => ("settings", &[]),
            SyncPart::Snippets => ("snippets", &["snippet:"]),
            SyncPart::Identities => ("identities", &["identity:"]),
        };
        if part == SyncPart::Snippets && pending.preferences.records.snippets {
            pending.state.snippet_fork = None;
        }
        let of_part = |key: &String| kinds.iter().any(|k| key.starts_with(k));
        pending.adopted.insert(name);
        let whole = pending.adopted.len() == PARTS;
        match part {
            SyncPart::Projects => {
                Kind::Projects.adopt(self, pending.projects.as_ref(), &mut pending.state)?;
            }
            SyncPart::Settings => {
                Kind::Settings.adopt(self, pending.settings.as_ref(), &mut pending.state)?;
            }
            _ => {}
        }
        // Compared in place, O(R), no copy.
        let mut doc_changed = !pending
            .state
            .doc
            .records
            .iter()
            .filter(|(k, _)| of_part(k))
            .eq(pending.base.records.iter().filter(|(k, _)| of_part(k)));
        if whole {
            // The other part is in already: the base, whole, is the doc.
            doc_changed = doc_changed || pending.state.doc != pending.base;
            if doc_changed {
                pending.state.doc = std::mem::take(&mut pending.base);
            }
        } else if doc_changed {
            pending.state.doc.records.retain(|k, _| !of_part(k));
            let records: Vec<_> = pending
                .base
                .records
                .iter()
                .filter(|(k, _)| of_part(k))
                .map(|(k, r)| (k.clone(), r.clone()))
                .collect();
            pending.state.doc.records.extend(records);
        }
        if pending.own {
            pending.state.published = false;
        }
        pending.state.untold.clone_from(&pending.clashes);
        // What was read counts as read once all of it is saved here.
        if whole {
            pending.state.seen.clone_from(&pending.seen);
            pending.state.failed.clone_from(&pending.failed);
            pending.state.fingerprint.clone_from(&pending.fingerprint);
            pending.state.joined = true;
            pending.state.preferences = pending.preferences;
            pending.state.choices = std::mem::take(&mut pending.next_choices);
            pending.state.project_sync = std::mem::take(&mut pending.project_sync);
            pending.state.settings_sync = std::mem::take(&mut pending.settings_sync);
            pending.state.staged = false;
            // Those owed a read that this sync could not do stay owed.
            let mut reread = std::mem::take(&mut pending.reread);
            reread.extend(
                pending
                    .state
                    .reread
                    .iter()
                    .filter(|d| !pending.read_from.contains(*d) && pending.seen.contains_key(*d))
                    .cloned(),
            );
            pending.state.reread = reread;
        }
        // A joined state always has its doc beside it, an empty one
        // included: a doc missing there means a state cut short.
        if doc_changed || (whole && !self.doc_path().is_file()) {
            self.save_local(&self.doc_path(), "doc", &pending.state.doc)?;
        }
        self.save_state(&mut pending.state, Some(&pending.base))?;
        if whole {
            let _ = std::fs::remove_file(self.staged_path());
            if pending.projects.is_some() {
                let _ = std::fs::remove_file(Kind::Projects.path(self, "staged"));
            }
            if pending.settings.is_some() {
                let _ = std::fs::remove_file(Kind::Settings.path(self, "staged"));
            }
        }
        Ok(())
    }

    fn switch_publisher(&self, state: &mut State) -> Result<(), SyncError> {
        // A restored profile must see this as a peer, even when it is the
        // only copy. Persist the successor before sending its first object.
        let successor = State::new()?.device;
        let previous = std::mem::replace(&mut state.device, successor.clone());
        state.clock.change_device(successor);
        // A restored copy can have published a later sequence. It belongs
        // to the normal peer merge and must survive this handoff.
        state.seen.insert(previous.clone(), state.seq);
        state
            .publisher_history
            .insert(previous.clone(), Some(state.seq));
        state.seq = 0;
        state.stuck.clear();
        state.previous_publisher = Some(previous);
        state.published = false;
        self.save_state(state, None)
    }

    fn publish(&self) -> Result<(), SyncError> {
        let Some(Pending {
            merged_at,
            mut state,
            mut own_seq,
            peer_failures,
            adopted,
            mut forged,
            ..
        }) = self
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
        else {
            // A failed merge also leaves no pending work. Only a successful idle
            // merge may advance the last-sync time without an adopted list.
            if !self
                .idle_merge
                .swap(false, std::sync::atomic::Ordering::Relaxed)
            {
                return Ok(());
            }
            let (mut state, exists) = self.load()?;
            if exists {
                state.last_success = Some((self.now)());
                self.save_header(&state)?;
            }
            return Ok(());
        };
        // Only a sync saved whole publishes.
        if adopted.len() < PARTS {
            return Ok(());
        }
        let now = (self.now)();
        // A sync with nothing new to write, this device's state on the
        // target already and fresh, writes nothing.
        if state.published
            && own_seq == state.seq
            && state.untold.is_empty()
            && forged.is_empty()
            && state
                .echo_due
                .is_none_or(|due| now < due && due <= now.saturating_add(ECHO_DELAY_MS))
            && now.saturating_sub(state.written) < KEEPALIVE_MS
        {
            // A pending echo may cover a predecessor only in the local merge.
            // Wait until those records have reached the published successor.
            if state.cleanup_due() && state.echo_due.is_none() {
                self.retire_predecessors(&mut state, merged_at, &peer_failures)?;
            }
            state.last_success = Some(now);
            return self.save_state(&mut state, None);
        }
        if wire_schema(&state.doc) == CERTIFICATE_SCHEMA && state.previous_publisher.is_none() {
            self.switch_publisher(&mut state)?;
            own_seq = 0;
            forged.clear();
        }
        // What the target planted goes first: it may hold the next name.
        // One that will not go (a folder it cannot empty) is stepped past.
        for name in &forged {
            if let Err(error) = self.target.remove(name) {
                tracing::warn!(%error, "a file planted on the sync target stays");
                if state.stuck.len() < TRIES_PER_SYNC {
                    state.stuck.insert(name.clone());
                }
            }
        }
        let forged: BTreeSet<String> = forged.into_iter().collect();
        // Past any object a sync cut short left behind.
        state.seq = next_sequence(state.seq.max(own_seq))?;
        // Past numbers the target held forged ones at: another device may
        // have found one failed, and would not read it again soon.
        while {
            let name = object_name(&state.device, state.seq);
            forged.contains(&name) || state.stuck.contains(&name)
        } {
            state.seq = next_sequence(state.seq)?;
        }
        // Only those ahead need keeping: numbering passes the rest anyway.
        let seq = state.seq;
        state
            .stuck
            .retain(|n| parse_object(n).is_some_and(|(_, s)| s > seq));
        self.put_new_snapshot(&mut state, now)?;
        let older: BTreeSet<String> = self
            .target
            .list()
            .map_err(|e| target_error(&e))?
            .into_iter()
            .filter(|n| parse_object(n).is_some_and(|(d, s)| d == state.device && s != state.seq))
            .collect();
        // The new object is out; one older that will not go is left.
        for old in &older {
            if let Err(error) = self.target.remove(old) {
                tracing::warn!(%error, "an older object stays on the sync target");
            }
        }
        self.target.flush().map_err(|e| target_error(&e))?;
        // The successor is durable, including on Git targets, before any
        // credential snapshot under a predecessor's name can be retired.
        self.retire_predecessors(&mut state, merged_at, &peer_failures)?;
        state.published = true;
        state.written = now;
        state.last_success = Some(now);
        state.untold.clear();
        state.echo_due = None;
        self.save_state(&mut state, None)
    }

    fn put_new_snapshot(&self, state: &mut State, now: u64) -> Result<(), SyncError> {
        // A name taken by something no listing shows (a folder planted
        // there) is skipped, a few times.
        let mut taken = 0;
        loop {
            let name = object_name(&state.device, state.seq);
            let plain = zeroize::Zeroizing::new(
                serde_json::to_vec(&PayloadOut::of(state, now))
                    .map_err(|e| SyncError::Invalid(e.to_string()))?,
            );
            let sealed = self
                .key
                .seal(&name, &pack(&plain)?)
                .map_err(|e| SyncError::Sealed(e.to_string()))?;
            if sealed.len() as u64 > MAX_OBJECT {
                return Err(SyncError::Invalid(
                    "the sealed sync object exceeds 64 MiB".into(),
                ));
            }
            match self.target.put_new(&name, &sealed) {
                Ok(()) => break,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists && taken < 3 => {
                    taken += 1;
                    state.seq = next_sequence(state.seq)?;
                }
                Err(e) => return Err(target_error(&e)),
            }
        }
        Ok(())
    }

    fn retire_predecessors(
        &self,
        state: &mut State,
        now: u64,
        peer_failures: &BTreeMap<String, usize>,
    ) -> Result<(), SyncError> {
        if !state.cleanup_due() {
            return Ok(());
        }
        let names = self.target.list().map_err(|e| target_error(&e))?;
        let mut objects = others_objects(&state.device, &names);
        let mut completed = Vec::new();
        for (device, watermark) in &state.publisher_history {
            let Some(through) = *watermark else { continue };
            let mut candidates = objects.remove(device).unwrap_or_default();
            candidates.retain(|(seq, _)| *seq <= through);
            // The last local publication may still hold a deleted credential.
            // Break ties in its favor, but let less-tried objects go first once
            // it fails. A slow sync may find every backoff expired each time.
            let failures = state.failed.get(device);
            candidates.sort_unstable_by_key(|(seq, _)| {
                let tries = failures
                    .and_then(|f| f.get(seq))
                    .map_or(0, |(_, tries)| *tries);
                (tries, *seq != through, std::cmp::Reverse(*seq))
            });
            let mut failed = peer_failures.get(device).copied().unwrap_or_default();
            let mut pending = false;
            for (seq, name) in candidates {
                if failed >= TRIES {
                    pending = true;
                    break;
                }
                if failed_lately(&state.failed, device, seq, now) {
                    pending = true;
                    continue;
                }
                let payload = match self.read_object(device, seq, &name) {
                    Ok(payload) => payload,
                    Err(error @ (SyncError::Target(_) | SyncError::Offline(_))) => {
                        return Err(error);
                    }
                    Err(_) => {
                        record_failure(&mut state.failed, device, seq, now);
                        failed += 1;
                        pending = true;
                        continue;
                    }
                };
                if let Some(failures) = state.failed.get_mut(device) {
                    failures.remove(&seq);
                    if failures.is_empty() {
                        state.failed.remove(device);
                    }
                }
                if payload.covered_by(state, now) {
                    self.target.remove(&name).map_err(|e| target_error(&e))?;
                } else {
                    pending = true;
                }
            }
            if !pending {
                completed.push(device.clone());
            }
        }
        self.target.flush().map_err(|e| target_error(&e))?;
        for device in completed {
            state.publisher_history.insert(device, None);
        }
        Ok(())
    }
}

impl Payload {
    /// A restored profile may write under an old publisher. Even a valid
    /// object within the watermark must contribute nothing to the successor.
    fn covered_by(mut self, state: &State, now: u64) -> bool {
        // Peer import ignores a snapshot that is itself past the retention
        // horizon, even when some of its records are still marked live.
        if now.saturating_sub(self.written) >= TOMBSTONE_MS {
            return true;
        }
        self.doc.expire(now, TOMBSTONE_MS);
        self.doc.merge(&state.doc);
        if self.doc != state.doc {
            return false;
        }
        let mut read = Read::default();
        read.merge_documents(&self.device, self.documents);
        if !read.notices.is_empty() {
            return false;
        }
        [
            (read.projects.doc, &state.projects.doc),
            (read.settings.doc, &state.settings.doc),
        ]
        .into_iter()
        .all(|(mut doc, base)| {
            doc.expire(now, TOMBSTONE_MS);
            doc.merge(base);
            doc == *base
        })
    }
}

#[derive(Serialize, Deserialize)]
struct VersionedState<T> {
    schema: u32,
    state: T,
}

/// The versions an object says it holds, read ahead of the rest.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    schema: u32,
    hosts_version: u32,
    snippets_version: u32,
}

/// An object's payload, deflated: JSON of hosts compresses about 20 to 1,
/// and the target sees the size either way.
pub(crate) fn pack(plain: &[u8]) -> Result<zeroize::Zeroizing<Vec<u8>>, SyncError> {
    use std::io::Write as _;
    // Room up front, so the buffer seldom moves and leaves copies behind.
    let mut encoder = flate2::write::DeflateEncoder::new(
        Vec::with_capacity(plain.len() / 4),
        flate2::Compression::fast(),
    );
    encoder
        .write_all(plain)
        .and_then(|()| encoder.finish())
        .map(zeroize::Zeroizing::new)
        .map_err(|e| SyncError::Invalid(e.to_string()))
}

/// Inflates a payload, refusing one past `limit` bytes. O(limit).
fn unpack(packed: &[u8], limit: u64) -> Result<zeroize::Zeroizing<Vec<u8>>, SyncError> {
    use std::io::Read as _;
    let mut plain = zeroize::Zeroizing::new(Vec::new());
    flate2::read::DeflateDecoder::new(packed)
        .take(limit + 1)
        .read_to_end(&mut plain)
        .map_err(|e| SyncError::Invalid(format!("an object from another device: {e}")))?;
    if plain.len() as u64 > limit {
        return Err(SyncError::Invalid(
            "an object from another device is too large".into(),
        ));
    }
    Ok(plain)
}

/// A first sync's records: one the target holds already keeps the
/// target's values, and each of this device's that lost is a clash; what
/// only this device holds stays a change of its own. O(c log n).
fn take_theirs(
    ancestor: Option<&Flat>,
    theirs: &Doc,
    mine: &mut Doc,
    changed: &mut BTreeSet<(String, String)>,
    me: &str,
    found: &mut Vec<Clash>,
) {
    for (key, field) in std::mem::take(changed) {
        let cell = theirs.records.get(&key).and_then(|r| r.fields.get(&field));
        // A first sync with a known snippet ancestor can distinguish a real
        // local edit from a peer field that still holds the original value.
        if let Some(original) = ancestor.and_then(|records| records.get(&key))
            && cell.is_some_and(|old| original.get(&field) == Some(&old.value))
        {
            changed.insert((key, field));
            continue;
        }
        match (cell, mine.records.get_mut(&key)) {
            (Some(cell), Some(record)) => {
                if let Some(lost) = record.fields.insert(field.clone(), cell.clone()) {
                    found.push(Clash {
                        record: key.clone(),
                        field,
                        kept: cell.value.clone(),
                        lost: lost.value,
                        loser: me.to_owned(),
                        winner: Some(cell.at.clone()),
                    });
                }
            }
            _ => {
                changed.insert((key, field));
            }
        }
    }
}

/// What reading the other devices' objects gave.
#[derive(Default)]
struct Read {
    theirs: Doc,
    projects: documents::Incoming,
    settings: documents::Incoming,
    told: Vec<Clash>,
    notices: Vec<String>,
    seen: BTreeMap<String, u64>,
    failed: Failed,
    /// Failed object reads during this merge, shared with retirement.
    failure_counts: BTreeMap<String, usize>,
    /// The devices whose objects this sync read.
    from: BTreeSet<String>,
}

impl Read {
    fn from_listing(state: &State, objects: &BTreeMap<String, Vec<(u64, String)>>) -> Self {
        let incoming = |metadata: &documents::Metadata| documents::Incoming {
            newer: metadata
                .newer
                .iter()
                .filter(|d| objects.contains_key(*d))
                .cloned()
                .collect(),
            ..Default::default()
        };
        let mut read = Read {
            seen: state.seen.clone(),
            failed: still_listed(&state.failed, objects),
            projects: incoming(&state.project_sync),
            settings: incoming(&state.settings_sync),
            ..Read::default()
        };
        // Told once, then forgotten: its objects, should they return, are
        // read as new.
        for device in state.seen.keys() {
            if !objects.contains_key(device) {
                read.notices.push(format!(
                    "device {} has no objects on the sync target any more",
                    short(device)
                ));
                read.seen.remove(device);
            }
        }
        read
    }

    fn take_notices(&mut self, lost_base: bool) -> Vec<String> {
        let mut notices = std::mem::take(&mut self.notices);
        if lost_base {
            notices.push(
                "this device's sync state was incomplete; the sync target's values were kept"
                    .into(),
            );
        }
        notices
    }

    fn accept(&mut self, payload: Payload, device: &str, state: &State, legacy: bool) {
        if legacy {
            self.theirs.merge(&payload.doc);
        }
        self.merge_documents(device, payload.documents);
        // What a repeated read told was shown on its first read.
        if self.seen.insert(device.to_owned(), payload.seq) != Some(payload.seq) {
            self.told.extend(
                payload
                    .clashes
                    .into_iter()
                    .filter(|c| {
                        c.loser == state.device
                            || state.previous_publisher.as_ref() == Some(&c.loser)
                            || state.publisher_history.contains_key(&c.loser)
                    })
                    .take(MAX_CLASHES),
            );
        }
        self.from.insert(device.to_owned());
    }
}

#[derive(Clone, Copy)]
struct JoinInput<'a> {
    ancestor: Option<&'a Flat>,
    base: &'a Doc,
    theirs: &'a Doc,
    flat: &'a Flat,
    staged: Option<&'a Doc>,
    first: bool,
}

/// This device's lists stamped against its base, joined with what the
/// others hold: the merged doc, and the clashes this device's changes
/// met. A first sync joins what the target holds: a value both have keeps
/// the target's stamp, and a record only the target has is not taken for
/// one deleted here. O(n log n) for n fields.
fn join_docs(
    input: JoinInput<'_>,
    device: &str,
    clock: &mut Clock,
    now: u64,
    notices: &mut Vec<String>,
) -> (Doc, Vec<Clash>, bool) {
    let JoinInput {
        ancestor,
        base,
        theirs,
        flat,
        staged,
        first,
    } = input;
    let original = base;
    let base = if first { theirs.clone() } else { base.clone() };
    let (mut mine, mut changed) = stamp_with(base, staged, flat, clock, now, !first);
    let mut found = Vec::new();
    if first {
        take_theirs(
            ancestor,
            theirs,
            &mut mine,
            &mut changed,
            device,
            &mut found,
        );
    }
    // What clashes need of this device's side: the records it changed.
    // Each record once: `changed` holds it once per field. O(c + r·s).
    let mut keys: Vec<&String> = changed.iter().map(|(k, _)| k).collect();
    keys.dedup();
    let local_changed = Doc {
        records: keys
            .into_iter()
            .filter_map(|k| Some((k.clone(), mine.records.get(k)?.clone())))
            .collect(),
    };
    let mut merged = mine;
    merged.merge(theirs);
    if first {
        // What a first sync cut short already took in.
        merged.merge(original);
    }
    // What was deleted leaves the target in time.
    merged.expire(now, TOMBSTONE_MS);
    if let Some(latest) = merged.latest() {
        if latest.ms > now.saturating_add(MAX_DRIFT_MS) {
            notices.push(format!(
                "device {}'s clock runs ahead of this one's",
                short(&latest.device)
            ));
        } else {
            clock.observe(latest);
        }
    }
    found.extend(clashes(
        device,
        original,
        &local_changed,
        theirs,
        &merged,
        &changed,
    ));
    drop(local_changed);
    (merged, found, !changed.is_empty())
}

/// Clashes from a sync that never got out, with this one's after them,
/// each once, at most [`MAX_CLASHES`]. O(c²) for c ≤ 256.
fn with_untold(untold: &[Clash], found: Vec<Clash>) -> Vec<Clash> {
    let mut told = untold.to_vec();
    for clash in found {
        if !told.contains(&clash) {
            told.push(clash);
        }
    }
    told.truncate(MAX_CLASHES);
    told
}

/// The other devices' objects on the target, by device. O(n log n).
fn others_objects(me: &str, names: &[String]) -> BTreeMap<String, Vec<(u64, String)>> {
    let mut objects: BTreeMap<String, Vec<(u64, String)>> = BTreeMap::new();
    for name in names {
        if let Some((device, seq)) = parse_object(name)
            && device != me
        {
            objects
                .entry(device.to_owned())
                .or_default()
                .push((seq, name.clone()));
        }
    }
    objects
}

/// The failures the target still lists; the rest are forgotten.
fn still_listed(failed: &Failed, objects: &BTreeMap<String, Vec<(u64, String)>>) -> Failed {
    failed
        .iter()
        .filter_map(|(device, seqs)| {
            let list: BTreeSet<u64> = objects.get(device)?.iter().map(|(s, _)| *s).collect();
            let listed: BTreeMap<u64, (u64, u32)> = seqs
                .iter()
                .filter(|(seq, _)| list.contains(seq))
                .map(|(seq, at)| (*seq, *at))
                .collect();
            (!listed.is_empty()).then(|| (device.clone(), listed))
        })
        .collect()
}

/// One line each for a few devices whose objects were not read; one line
/// for many.
fn failure_notices(failures: Vec<(String, usize, SyncError)>) -> Vec<String> {
    if failures.len() > 4 {
        return vec![format!(
            "objects from {} devices were not read; the sync target may hold files it was not given",
            failures.len()
        )];
    }
    failures
        .into_iter()
        .map(|(device, failed, error)| {
            format!(
                "{} object(s) from device {} were not read: {error}",
                failed.max(1),
                short(&device)
            )
        })
        .collect()
}

/// Whether the target lists nothing this device has not read or found
/// failed, and still lists every device it read. O(n log d).
fn nothing_new(state: &State, names: &[String], now: u64) -> bool {
    let mut listed = BTreeSet::new();
    for (device, seq) in names.iter().filter_map(|n| parse_object(n)) {
        if device == state.device {
            continue;
        }
        listed.insert(device);
        let known = state.seen.get(device).is_some_and(|seen| seq <= *seen)
            || failed_lately(&state.failed, device, seq, now);
        if !known {
            return false;
        }
    }
    state.seen.keys().all(|d| listed.contains(d.as_str()))
}

/// Whether `clash` is over a secret field of an identity.
fn secret(clash: &Clash) -> bool {
    clash.record.starts_with("identity:")
        && identities::SECRET_FIELDS.contains(&clash.field.as_str())
}

/// Keeps pending wire clashes small and hides secret values.
/// Other devices only need to know what clashed.
fn masked(mut clash: Clash) -> Clash {
    if secret(&clash) {
        for value in [&mut clash.kept, &mut clash.lost] {
            if !value.is_null() {
                *value = Value::from("(secret)");
            }
        }
    } else if clash.record == HOST_ORDER_RECORD {
        for value in [&mut clash.kept, &mut clash.lost] {
            if let Some(order) = order_count(value) {
                *value = Value::from(order);
            }
        }
    }
    clash
}

fn order_count(value: &Value) -> Option<String> {
    let count = value.as_array()?.len();
    let noun = if count == 1 { "host" } else { "hosts" };
    Some(format!("{count} {noun}"))
}

fn sync_clash(doc: &Doc, clash: &Clash) -> SyncClash {
    // A secret's values are not for the screen, whoever sent the clash.
    let secret = secret(clash);
    let shown = |value: &Value| {
        if secret && !value.is_null() {
            "(secret)".to_owned()
        } else if clash.record == HOST_ORDER_RECORD
            && let Some(order) = order_count(value)
        {
            order
        } else {
            shown(value)
        }
    };
    SyncClash {
        record: record_name(doc, &clash.record),
        field: clash.field.clone(),
        kept: shown(&clash.kept),
        lost: shown(&clash.lost),
    }
}

/// Writes `bytes` beside the other files, readable by this user only:
/// under a fresh name, created new, then moved into place.
fn write_file(path: &Path, bytes: &[u8]) -> Result<(), SyncError> {
    use std::io::Write as _;
    let failed = |e: std::io::Error| SyncError::Target(format!("the sync state: {e}"));
    let mut suffix = [0u8; 8];
    rand::TryRng::try_fill_bytes(&mut rand::rngs::SysRng, &mut suffix)
        .map_err(|_| SyncError::Target("no randomness from the system".into()))?;
    let partial = path.with_extension(format!("partial-{}", u64::from_le_bytes(suffix)));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let written = options.open(&partial).and_then(|mut file| {
        file.write_all(bytes)?;
        file.sync_all()
    });
    if let Err(e) = written {
        let _ = std::fs::remove_file(&partial);
        return Err(failed(e));
    }
    std::fs::rename(&partial, path).map_err(|e| {
        let _ = std::fs::remove_file(&partial);
        failed(e)
    })
}

#[cfg(test)]
mod identity_tests;
#[cfg(test)]
mod tests;
