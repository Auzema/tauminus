// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The guard broker and the helper install over IPC (ADR 0045, ADR 0043,
//! ADR 0038): what a guarded host has of the helper, the install the user asks
//! for, the stream of calls that wait for the user, and the reply to one.
//!
//! The commands are `guard_helper_status`, `guard_helper_install` and
//! `guard_reply`. The stream of approvals is `guard_approvals`: a Tauri channel
//! is opened by a command, so the stream has one of its own beside the three the
//! issue names. `guard_helper_login` gives the login a host resolves to now, so
//! a view shows a status only under the login it was read for. Nothing here starts a broker: `M6-06` does that when it wires
//! the guard into the launch plan, and until then agents stay refused on a
//! guarded host (`GuardedHostGate`).

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::HostBook;
use tauminus_app::guard_broker::ApprovalId;
use tauminus_app::guard_broker::wire::Choice;
use tauminus_app::guard_broker::{
    Action, Approval, ApprovalEvent, BrokerState, Bundled, CheckedLogin, GuardBroker,
    HelperInstaller, HelperSource, HelperStatus, InstallOffer, InstallOutcome, InstallRequest,
    MAX_HELPER_BYTES, Origin, PolicyError, PolicySource, ReplyError, Snapshot, Target, Why,
    remove_command,
};
use tauminus_app::ports::{BoxFuture, HostAction, Transport};
use tauminus_app::state::StateStore;
use tauminus_domain::agent_journal::HELPER_VERSION;
use tauminus_domain::{HostId, HostsError};
use tauri::State;
use tauri::ipc::Channel;

use crate::ipc::{CommandError, ErrorCode};

/// The guard broker and the helper install, once the saved hosts and the state
/// database are there.
pub(crate) struct GuardState(pub(crate) Option<Arc<Guard>>);

pub(crate) struct Guard {
    pub(crate) broker: Arc<GuardBroker>,
    pub(crate) installer: Arc<HelperInstaller>,
    streams: Mutex<Vec<tauri::async_runtime::JoinHandle<()>>>,
}

impl Guard {
    pub(crate) fn new(broker: Arc<GuardBroker>, installer: Arc<HelperInstaller>) -> Self {
        Self {
            broker,
            installer,
            streams: Mutex::default(),
        }
    }
}

impl GuardState {
    fn ready(&self) -> Result<&Arc<Guard>, CommandError> {
        self.0
            .as_ref()
            .ok_or_else(|| CommandError::new(ErrorCode::StoreFailed, "the guard is unavailable"))
    }
}

/// Subscriptions to the approval stream at once: one per window is the norm.
const MAX_STREAMS: usize = 8;

// -- ports of the desktop --

/// The guard policy of the saved hosts, as the host book has it now.
pub(crate) struct BookPolicy(pub(crate) Arc<HostBook>);

impl PolicySource for BookPolicy {
    fn snapshot<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Snapshot, PolicyError>> {
        Box::pin(async move {
            // One read of the host book: the name and the policy are of the same
            // saved list, and a rename of a `prod` host is a new revision.
            match self.0.guard_policy_named(host).await {
                Ok((policy, label)) => {
                    let mut snapshot = Snapshot::from_policy(&policy);
                    // On a `prod` host every finding is high impact (ADR 0006),
                    // and an Allow needs the typed host name, checked on the reply.
                    if policy.prod {
                        snapshot.confirm_name = Some(label);
                    }
                    Ok(snapshot)
                }
                Err(HostsError::NoSuchHost(_)) => Err(PolicyError::NoSuchHost),
                Err(_) => Err(PolicyError::Unavailable),
            }
        })
    }
}

/// Only Codex (`0.172.0`) carries a guarded launch plan; every other CLI is
/// refused on guarded hosts (ADR 0045).
pub(crate) const fn hook_in_plan(cli: tauminus_domain::agent_launch::AgentCli) -> bool {
    matches!(cli, tauminus_domain::agent_launch::AgentCli::Codex)
}

/// The folder of the resource directory the helper binaries are read from.
/// `tauri.conf.json` bundles the files of the folder of this name
/// (`bundle.resources`), and a test holds the two together.
pub(crate) const BUNDLE_DIR: &str = "guard-helper";

/// The name of the helper file for `target` in [`BUNDLE_DIR`], as
/// `cargo xtask guard-helper` names its output.
fn bundled_name(target: Target) -> String {
    format!("tauminus-guard-{}", target.triple())
}

/// The helper binaries of the app bundle: one file per target in `dir`, named
/// `tauminus-guard-<target triple>`, as `cargo xtask guard-helper` writes them.
/// A build that bundled none has none, and the guard says so: agents stay
/// unavailable on its guarded hosts.
///
/// A file is read once, off the async workers. "No such file" is kept, since
/// it is a fact about the build; a read that failed is not, so a transient
/// error is not remembered until the next start.
pub(crate) struct BundledHelpers {
    dir: Option<PathBuf>,
    read: Mutex<HashMap<&'static str, Option<Bundled>>>,
}

/// What reading one bundled file came to.
enum Loaded {
    Found(Option<Bundled>),
    /// The folder or the file is not there: a fact about this build.
    Missing,
    /// An error that may not come again.
    Failed,
}

impl BundledHelpers {
    pub(crate) fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            read: Mutex::default(),
        }
    }

    fn load(dir: &std::path::Path, target: Target) -> Loaded {
        use std::io::Read as _;
        let file = match std::fs::File::open(dir.join(bundled_name(target))) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Loaded::Missing;
            }
            Err(_) => return Loaded::Failed,
        };
        // One byte past the cap tells a file that is too large.
        let mut bytes = Vec::new();
        match file
            .take(MAX_HELPER_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
        {
            Ok(_) => Loaded::Found(Bundled::new(HELPER_VERSION, bytes).ok()),
            Err(_) => Loaded::Failed,
        }
    }
}

impl HelperSource for BundledHelpers {
    fn helper(&self, target: Target) -> BoxFuture<'_, Option<Bundled>> {
        Box::pin(async move {
            let dir = self.dir.clone()?;
            if let Some(known) = self
                .read
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(target.triple())
            {
                return known.clone();
            }
            let loaded = tauri::async_runtime::spawn_blocking(move || Self::load(&dir, target))
                .await
                .unwrap_or(Loaded::Failed);
            let found = match loaded {
                Loaded::Found(found) => found,
                Loaded::Missing => None,
                Loaded::Failed => return None,
            };
            self.read
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(target.triple(), found.clone());
            found
        })
    }
}

/// The id of this desktop for the guard: 16 random bytes in hex, made on first
/// use and kept in `state.db`. Only its digest reaches a host, in the name of
/// the broker's socket. The sync device id has no accessor, so the guard keeps
/// its own: all the ADR needs is an id that is stable here and differs between
/// devices.
pub(crate) async fn device_id(state: &Arc<dyn StateStore>) -> Option<String> {
    const KEY: &str = "guard.device";
    if let Ok(Some(id)) = state.setting(KEY.to_owned()).await {
        return Some(id);
    }
    let fresh = random_hex();
    match state
        .swap_setting(KEY.to_owned(), None, fresh.clone())
        .await
    {
        Ok(true) => Some(fresh),
        // Another writer made one first.
        Ok(false) => state.setting(KEY.to_owned()).await.ok().flatten(),
        Err(_) => None,
    }
}

/// 32 hex digits from the OS clock and the process: unique per call, which is all a
/// device id and a run seed need. Not a secret.
fn random_hex() -> String {
    use std::hash::{BuildHasher as _, Hasher as _};
    let state = std::collections::hash_map::RandomState::new();
    let mut parts = [0_u64; 2];
    for (n, part) in parts.iter_mut().enumerate() {
        let mut hasher = state.build_hasher();
        hasher.write_u64(n as u64);
        hasher.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        *part = hasher.finish();
    }
    format!("{:016x}{:016x}", parts[0], parts[1])
}

/// A number in `[0, 1)` for the retry jitter.
pub(crate) fn jitter() -> f64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    f64::from(nanos % 1_000_000) / 1_000_000.0
}

/// Where run numbers start: so a view that outlives a restart cannot name a run
/// of the new process. Below 2^51, so every id stays an exact JSON number.
pub(crate) fn run_seed() -> u64 {
    let micros = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_micros()).unwrap_or(0));
    (micros & 0x7fff_ffff) << 20
}

// -- views --

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GuardActionView {
    Install,
    Update,
    Retry,
}

impl From<Action> for GuardActionView {
    fn from(action: Action) -> Self {
        match action {
            Action::Install => Self::Install,
            Action::Update => Self::Update,
            Action::Retry => Self::Retry,
        }
    }
}

/// How an install step reaches the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TransportView {
    /// A request on the SFTP channel.
    Sftp,
    /// A command on an SSH exec channel, which the account's login shell reads.
    Exec,
}

/// One action of an install on the host: how it gets there, the request or the
/// command with its path, and the case it runs in (`null`: it always runs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HostActionView {
    transport: TransportView,
    action: String,
    when: Option<String>,
}

impl From<HostAction> for HostActionView {
    fn from(step: HostAction) -> Self {
        Self {
            transport: match step.transport {
                Transport::Sftp => TransportView::Sftp,
                Transport::Exec => TransportView::Exec,
            },
            action: step.action,
            when: step.when,
        }
    }
}

/// What the dialog of **Install helper** shows and confirms.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstallOfferView {
    version: String,
    sha256: String,
    size: u32,
    account: String,
    path: String,
    /// What the install does on the host, in the order it does it, as the
    /// backend builds it from the steps it runs.
    steps: Vec<HostActionView>,
    /// The read-only lookups, in summary.
    lookups: Vec<HostActionView>,
    /// The guard is on for the host: the install asks for its typed name. The
    /// name is not here, so a caller has nothing to echo: the backend compares
    /// what was typed with the host's own name.
    confirm_required: bool,
    /// The digest of this offer (host, version, bundled digest, size, account,
    /// path, folders, the host's policy revision and the steps). The install must carry it
    /// back and the backend recomputes it, so an install is bound to the offer
    /// the user was shown.
    digest: String,
    update: bool,
}

/// A run, a request id or a revision as the view holds it: decimal digits.
fn digits(value: u64) -> String {
    value.to_string()
}

impl From<InstallOffer> for InstallOfferView {
    fn from(offer: InstallOffer) -> Self {
        Self {
            version: offer.version,
            sha256: offer.sha256,
            size: u32::try_from(offer.size).unwrap_or(u32::MAX),
            account: offer.account,
            path: offer.path,
            steps: offer.steps.into_iter().map(HostActionView::from).collect(),
            lookups: offer
                .lookups
                .into_iter()
                .map(HostActionView::from)
                .collect(),
            confirm_required: offer.confirm_required,
            digest: offer.digest,
            update: offer.update,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum HelperStateView {
    Installed {
        path: String,
        version: String,
    },
    /// Agents are unavailable on the host: `reason` says why in words and `code`
    /// is a fixed id. `action` is what the user can do, and `offer` is the
    /// install that action confirms. `remove` is the step the user takes by
    /// hand when a file that fails its check is at the helper's path: the app
    /// never replaces it.
    Unavailable {
        code: String,
        reason: String,
        action: Option<GuardActionView>,
        offer: Option<Box<InstallOfferView>>,
        remove: Option<RemoveStepView>,
    },
}

/// The manual step that clears the helper's path: the login it applies to
/// as `user@host:port` with the jump hosts it goes through, the file, and the
/// command that removes it, quoted for a POSIX shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoveStepView {
    target: String,
    /// `user@host:port` of each jump host, in order; empty for a direct login.
    via: Vec<String>,
    path: String,
    command: String,
}

/// A login: the one a status was read under, or the one a host resolves to
/// now. `binding` is opaque: equal bindings are the same route, effective
/// user and identity. A view shows a status only while its binding is the
/// host's current one. `endpoint` is the destination's `user@host:port` after
/// any identity override, and `via` the jump hosts in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckedLoginView {
    binding: String,
    endpoint: String,
    via: Vec<String>,
}

impl From<CheckedLogin> for CheckedLoginView {
    fn from(login: CheckedLogin) -> Self {
        Self {
            binding: login.binding,
            endpoint: login.endpoint,
            via: login.via,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum BrokerStateView {
    /// No broker runs for the host.
    None,
    Starting,
    Live,
    /// The channel ended; the next try is after a wait.
    Waiting {
        reason: String,
    },
    /// A retry cannot cure it.
    NeedsAttention {
        reason: String,
    },
    /// The host cannot run a broker until the user acts.
    Blocked {
        reason: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuardHelperStatusView {
    host_id: String,
    /// `null` when the host could not be reached: no advice is given then.
    login: Option<CheckedLoginView>,
    helper: HelperStateView,
    broker: BrokerStateView,
}

fn broker_view(state: Option<BrokerState>) -> BrokerStateView {
    match state {
        None => BrokerStateView::None,
        Some(BrokerState::Starting) => BrokerStateView::Starting,
        Some(BrokerState::Live(_)) => BrokerStateView::Live,
        Some(BrokerState::Waiting(why)) => BrokerStateView::Waiting {
            reason: why.to_owned(),
        },
        Some(BrokerState::NeedsAttention(why)) => BrokerStateView::NeedsAttention {
            reason: why.to_owned(),
        },
        Some(BrokerState::Blocked(why)) => BrokerStateView::Blocked {
            reason: why.message(),
        },
    }
}

/// The view of a status read under `login`. A removal is shown only with the
/// login it applies to.
fn helper_view(status: HelperStatus, login: Option<&CheckedLogin>) -> HelperStateView {
    match status {
        HelperStatus::Installed { path, version } => HelperStateView::Installed { path, version },
        HelperStatus::Unavailable { why, offer, remove } => HelperStateView::Unavailable {
            code: why.code().to_owned(),
            reason: why.message(),
            action: why.action().map(Into::into),
            offer: offer.map(|offer| Box::new((*offer).into())),
            remove: remove.zip(login).map(|(path, login)| RemoveStepView {
                target: login.endpoint.clone(),
                via: login.via.clone(),
                command: remove_command(&path),
                path,
            }),
        },
    }
}

/// What the user confirmed in the dialog: the digest of the offer as it was
/// shown, and the host name typed when the offer asks for it.
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstallRequestView {
    host_id: String,
    digest: String,
    confirm_name: Option<String>,
}

fn host_id(text: &str) -> Result<HostId, CommandError> {
    HostId::parse(text)
        .map_err(|error| CommandError::new(ErrorCode::InvalidArgument, error.to_string()))
}

/// An id or a revision the view sent: decimal digits only, at most 2^53 - 1.
fn whole(text: &str) -> Result<u64, CommandError> {
    const MAX: u64 = (1 << 53) - 1;
    text.bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| text.parse::<u64>().ok())
        .flatten()
        .filter(|value| *value <= MAX)
        .ok_or_else(|| {
            CommandError::new(
                ErrorCode::InvalidArgument,
                "a number the guard does not read",
            )
        })
}

impl TryFrom<InstallRequestView> for InstallRequest {
    type Error = CommandError;

    fn try_from(view: InstallRequestView) -> Result<Self, CommandError> {
        Ok(Self {
            host: host_id(&view.host_id)?,
            digest: view.digest,
            confirm_name: view.confirm_name,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuardInstallResultView {
    installed: bool,
    /// A fixed id: `installed`, `rejected`, `left` (the partial file may remain
    /// at the path `message` names), `corrupted`, `noExec`, `checkFailed`,
    /// `unsafe`, `publishUnsupported` (the host's SFTP server lacks the
    /// extension `message` names) or `failed`.
    kind: String,
    message: String,
}

fn install_view(outcome: &InstallOutcome) -> GuardInstallResultView {
    let kind = match outcome {
        InstallOutcome::Installed { .. } => "installed",
        InstallOutcome::Rejected(_) => "rejected",
        InstallOutcome::Left { .. } => "left",
        InstallOutcome::Corrupted => "corrupted",
        InstallOutcome::NoExec => "noExec",
        InstallOutcome::CheckFailed => "checkFailed",
        InstallOutcome::Unsafe => "unsafe",
        InstallOutcome::PublishUnsupported { .. } => "publishUnsupported",
        InstallOutcome::Failed(_) => "failed",
    };
    GuardInstallResultView {
        installed: outcome.installed(),
        kind: kind.to_owned(),
        message: outcome.message(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GuardDecisionView {
    Allow,
    Deny,
}

/// The reply of the user to one call that waits.
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuardReplyView {
    host_id: String,
    /// The run and request id the approval named, as it gave them.
    run: String,
    id: String,
    /// The policy revision the approval named.
    revision: String,
    decision: GuardDecisionView,
    /// The host name the user typed. An Allow on a host that asks for it
    /// (`ApprovalView::confirm_required`) is refused without the right one; a
    /// Deny never needs it.
    confirm_name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FindingView {
    rule: String,
    command: String,
}

/// A call that waits for the user, once.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ApprovalView {
    host_id: String,
    /// The channel run and the broker's request id: a call is named by the two,
    /// and a run number is never used twice.
    run: String,
    id: String,
    /// The policy revision the call was held under.
    revision: String,
    /// An Allow needs the typed host name; the name is not here.
    confirm_required: bool,
    agent: String,
    session: Option<String>,
    cwd: String,
    command: String,
    findings: Vec<FindingView>,
}

fn approval_view(host: &HostId, approval: Approval) -> ApprovalView {
    ApprovalView {
        host_id: host.as_str().to_owned(),
        run: digits(approval.id.run),
        id: digits(approval.id.id),
        revision: digits(approval.revision),
        confirm_required: approval.confirm_required,
        agent: approval.agent.as_str().to_owned(),
        session: approval.session.map(|key| key.as_str().to_owned()),
        cwd: approval.cwd,
        command: approval.command,
        findings: approval
            .findings
            .into_iter()
            .map(|(rule, command)| FindingView { rule, command })
            .collect(),
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum GuardApprovalEventView {
    Request {
        approval: ApprovalView,
    },
    /// A call the view showed is over, with the sentence for the dialog.
    Withdrawn {
        host_id: String,
        run: String,
        id: String,
        reason: String,
    },
    /// The subscription ended: the backend dropped it because the view fell
    /// behind, or a newer subscription took its place. Subscribing again gives
    /// the calls that wait, once more.
    Closed,
    /// Nothing happened: sent now and then so a channel whose window is gone is
    /// noticed and its subscription released.
    Alive,
}

fn event_view(event: ApprovalEvent) -> GuardApprovalEventView {
    match event {
        ApprovalEvent::Request { host, approval } => GuardApprovalEventView::Request {
            approval: approval_view(&host, approval),
        },
        ApprovalEvent::Withdrawn { host, id, why } => GuardApprovalEventView::Withdrawn {
            host_id: host.as_str().to_owned(),
            run: digits(id.run),
            id: digits(id.id),
            reason: reason_text(why).to_owned(),
        },
    }
}

fn reason_text(why: Why) -> &'static str {
    why.text()
}

fn reply_error(error: ReplyError) -> CommandError {
    match error {
        ReplyError::Unknown => CommandError::new(
            ErrorCode::NotFound,
            "That call has ended. The agent has to ask again.",
        ),
        ReplyError::Revision => CommandError::new(
            ErrorCode::NotAllowed,
            "The policy changed. The agent has to ask again.",
        ),
        ReplyError::NotLive => CommandError::new(
            ErrorCode::Unavailable,
            "The guard on this host is not running.",
        ),
        ReplyError::Confirm => CommandError::new(
            ErrorCode::NeedsConfirmation,
            "Type the host name to allow this call.",
        ),
        // The answer was written and the helper ended the call otherwise: the
        // agent did not get it.
        ReplyError::Ended(why) => CommandError::new(
            ErrorCode::NotFound,
            format!(
                "That call ended before the guard acted on your answer ({}). The agent has to ask again.",
                why.text()
            ),
        ),
        ReplyError::Unconfirmed => CommandError::new(
            ErrorCode::Busy,
            "Your answer was sent. The guard has not confirmed it.",
        ),
        ReplyError::Busy => CommandError::new(
            ErrorCode::Busy,
            "The guard did not answer in time. Nothing was sent.",
        ),
    }
}

// -- commands --

/// What the host has of the guard helper and of its broker. Reads the host and
/// changes nothing on it.
#[tauri::command]
#[specta::specta]
pub(crate) async fn guard_helper_status(
    state: State<'_, GuardState>,
    host_id: String,
) -> Result<GuardHelperStatusView, CommandError> {
    let guard = state.ready()?;
    let id = self::host_id(&host_id)?;
    let checked = guard.installer.checked_status(&id).await;
    Ok(GuardHelperStatusView {
        host_id,
        helper: helper_view(checked.status, checked.login.as_ref()),
        login: checked.login.map(Into::into),
        broker: broker_view(guard.broker.state(&id)),
    })
}

/// The login the host resolves to now, read without connecting and without
/// reading the host: what a view compares the login of a shown status with.
/// `null` when the host does not resolve to a login.
#[tauri::command]
#[specta::specta]
pub(crate) async fn guard_helper_login(
    state: State<'_, GuardState>,
    host_id: String,
) -> Result<Option<CheckedLoginView>, CommandError> {
    let guard = state.ready()?;
    let id = self::host_id(&host_id)?;
    Ok(guard.installer.current_login(&id).await.map(Into::into))
}

/// Installs the helper on the host, after the user's yes. The dialog's offer
/// comes back as the request: the host and the account are read again and the
/// install runs only if they are what the user saw.
#[tauri::command]
#[specta::specta]
pub(crate) async fn guard_helper_install(
    state: State<'_, GuardState>,
    request: InstallRequestView,
) -> Result<GuardInstallResultView, CommandError> {
    let guard = Arc::clone(state.ready()?);
    let request = InstallRequest::try_from(request)?;
    let host = request.host.clone();
    // As a start: it runs to its record even if this call is dropped, so a
    // closed window does not leave a partial file or an open record.
    let installer = Arc::clone(&guard.installer);
    let outcome =
        tauri::async_runtime::spawn(async move { installer.install(request, Origin::User).await })
            .await
            .map_err(|error| CommandError::new(ErrorCode::Internal, error.to_string()))?;
    if outcome.installed() {
        // A broker parked for want of a helper tries again now.
        guard.broker.retry(&host);
    }
    Ok(install_view(&outcome))
}

/// Answers a call that waits for the user. The reply is written only if the
/// request names a call of the live run under the revision it was held under.
#[tauri::command]
#[specta::specta]
pub(crate) async fn guard_reply(
    state: State<'_, GuardState>,
    reply: GuardReplyView,
) -> Result<(), CommandError> {
    let guard = state.ready()?;
    let host = host_id(&reply.host_id)?;
    let id = ApprovalId {
        run: whole(&reply.run)?,
        id: whole(&reply.id)?,
    };
    let choice = match reply.decision {
        GuardDecisionView::Allow => Choice::Allow,
        GuardDecisionView::Deny => Choice::Deny,
    };
    guard
        .broker
        .reply(
            &host,
            id,
            whole(&reply.revision)?,
            choice,
            reply.confirm_name.as_deref(),
        )
        .await
        .map_err(reply_error)
}

/// How often a subscription with nothing to say sends [`GuardApprovalEventView::Alive`],
/// so a channel whose window is gone is noticed and its slot released.
const ALIVE_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Notify the receiver even when a reload cancels its task before the first poll.
struct ApprovalChannel(Channel<GuardApprovalEventView>);

impl ApprovalChannel {
    fn send(&self, event: GuardApprovalEventView) -> tauri::Result<()> {
        self.0.send(event)
    }
}

impl Drop for ApprovalChannel {
    fn drop(&mut self) {
        let _ = self.send(GuardApprovalEventView::Closed);
    }
}

/// Makes room for one more subscription: finished ones go, and at the limit the
/// oldest is ended, since a view that reloads leaves its old subscription behind
/// and the new one is the viewer. O(`MAX_STREAMS`).
fn make_room(streams: &mut Vec<tauri::async_runtime::JoinHandle<()>>) {
    streams.retain(|task| !task.inner().is_finished());
    while streams.len() >= MAX_STREAMS {
        streams.remove(0).abort();
    }
}

/// Streams the calls that wait for the user: those waiting now, then each new
/// one once, and the end of each. A subscription that falls behind, or is
/// replaced by a newer one, gets a `closed` event and the view subscribes again.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn guard_approvals(
    state: State<'_, GuardState>,
    on_event: Channel<GuardApprovalEventView>,
) -> Result<(), CommandError> {
    let guard = state.ready()?;
    let mut streams = guard.streams.lock().unwrap_or_else(PoisonError::into_inner);
    make_room(&mut streams);
    // The hub makes room too: its own limit drops its oldest subscriber.
    let mut stream = guard.broker.subscribe();
    let on_event = ApprovalChannel(on_event);
    streams.push(tauri::async_runtime::spawn(async move {
        let mut alive = tokio::time::interval(ALIVE_EVERY);
        alive.tick().await;
        loop {
            tokio::select! {
                event = stream.next() => {
                    let Some(event) = event else { break };
                    if on_event.send(event_view(event)).is_err() {
                        return;
                    }
                }
                _ = alive.tick() => {
                    // A window that is gone makes this fail, and the task ends
                    // with its subscription.
                    if on_event.send(GuardApprovalEventView::Alive).is_err() {
                        return;
                    }
                }
            }
        }
    }));
    Ok(())
}

#[cfg(test)]
mod tests;
