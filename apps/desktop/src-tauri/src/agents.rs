// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The agent CLIs and their sessions over IPC: the capability matrix the
//! launcher and Settings show (spec 9.1-R5), and the Agents list of every
//! host with open, cancel and seen (9.1, 9.2, ADR 0037, ADR 0038).

use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_agents::{Capabilities, Support, matrix};
use tauminus_app::agents::{
    AgentChange, AgentError, AgentRow, AgentSessions, ListEvent, StartRequest,
};
use tauminus_app::ports::{
    AgentInventory, AgentRuntimeError, BoxFuture, FoundAgent, HelperLocator, InventoryError,
    ScreenModel,
};
use tauminus_app::preflight::Preflight;
use tauminus_domain::agent_launch::{AgentCli, AgentMode, LaunchToken};
use tauminus_domain::agent_status::{Activity, HostTime, InputKind, Source, TurnResult};
use tauminus_domain::preflight::{CheckStatus, HostInventory};
use tauminus_domain::{
    HostId, HostRef, OsFamily, ProjectId, RuntimeId, RuntimeInstance, SessionKey,
};
use tauri::State;
use tauri::ipc::Channel;

use crate::ipc::{CommandError, ErrorCode, SessionHandle};

mod consent;
use consent::DenyAgentConsent;
pub(crate) use consent::{AgentConsent, DialogAgentConsent};
mod explanation;
pub(crate) mod plain;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::runtime::{Opened, Quiet, app_with_test_agents, open_agent};

/// Whether a capability can be used, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum SupportView {
    Available,
    /// Available on some hosts only; the reason names which.
    Limited {
        reason: String,
    },
    /// Needs the user's yes first.
    NeedsConsent {
        reason: String,
    },
    Unavailable {
        reason: String,
    },
}

impl From<Support> for SupportView {
    fn from(support: Support) -> Self {
        match support {
            Support::Available => Self::Available,
            Support::Limited(reason) => Self::Limited {
                reason: reason.to_owned(),
            },
            Support::NeedsConsent(reason) => Self::NeedsConsent {
                reason: reason.to_owned(),
            },
            Support::Unavailable(reason) => Self::Unavailable {
                reason: reason.to_owned(),
            },
        }
    }
}

/// The strongest status source a launch has. With `process` alone the
/// status stays Unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StatusSourceView {
    Hook,
    Osc7501,
    Screen,
    Process,
}

impl From<Source> for StatusSourceView {
    fn from(source: Source) -> Self {
        match source {
            Source::Hook => Self::Hook,
            Source::Osc7501 => Self::Osc7501,
            Source::Screen => Self::Screen,
            // Weak evidence never holds a status, so it is never a launch's
            // source; it says as little as the process.
            Source::Weak | Source::Process => Self::Process,
        }
    }
}

/// One agent CLI's row of the matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentCapabilitiesView {
    /// `claude-code`, `codex`, `opencode`, `gemini-cli` or `custom`.
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) launch: SupportView,
    pub(crate) status: StatusSourceView,
    /// What limits the status source.
    pub(crate) status_note: Option<String>,
    pub(crate) structured: SupportView,
    pub(crate) resume: SupportView,
    pub(crate) pre_tool_hook: SupportView,
}

impl AgentCapabilitiesView {
    fn from_capabilities(caps: Capabilities) -> Self {
        Self {
            id: caps.cli.id().to_owned(),
            name: caps.cli.name().to_owned(),
            launch: caps.launch.into(),
            status: caps.status.into(),
            status_note: caps.status_note.map(str::to_owned),
            structured: caps.structured.into(),
            resume: caps.resume.into(),
            pre_tool_hook: caps.pre_tool_hook.into(),
        }
    }
}

/// The OS of the host an agent would run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HostFamilyView {
    Posix,
    Windows,
}

impl From<HostFamilyView> for OsFamily {
    fn from(family: HostFamilyView) -> Self {
        match family {
            HostFamilyView::Posix => Self::Posix,
            HostFamilyView::Windows => Self::Windows,
        }
    }
}

/// Every agent CLI's capabilities on a host of `family`, in the order the
/// launcher lists them. Without a family (the host's OS is not known yet),
/// a capability that depends on it is `limited` with the condition.
#[tauri::command]
#[specta::specta]
pub(crate) fn agent_capabilities(family: Option<HostFamilyView>) -> Vec<AgentCapabilitiesView> {
    let family = family.map(Into::into);
    matrix(family)
        .into_iter()
        .map(AgentCapabilitiesView::from_capabilities)
        .collect()
}

/// The agent sessions of every host, and the subscriptions to their list.
pub(crate) struct AgentsState {
    pub(crate) sessions: Arc<AgentSessions>,
    /// Native confirmations for launch privileges.
    pub(crate) consent: Arc<dyn AgentConsent>,
    /// Per-device `state.db` store for reading host default launch modes.
    pub(crate) state_store: Option<Arc<dyn tauminus_app::state::StateStore>>,
    /// The screen model of agent panes: what a pane shows becomes status.
    screens: Arc<dyn ScreenModel>,
    streams: Mutex<Vec<tauri::async_runtime::JoinHandle<()>>>,
    /// Where the guard helper is on a host, for a launch that needs it.
    helper: Arc<dyn HelperLocator>,
}

/// List subscriptions at once: one per window is the norm.
const MAX_LIST_STREAMS: usize = 16;

/// The locator of a build without the saved hosts: no helper is known on any
/// host. Where the saved hosts exist, they are the locator: they look for a
/// helper an install of ADR 0045 put on the host and verify it.
pub(crate) struct NoHelperKnown;

impl HelperLocator for NoHelperKnown {
    fn path<'a>(&'a self, _host: &'a HostRef) -> BoxFuture<'a, Option<String>> {
        Box::pin(async { None })
    }
}

/// The helper for this machine that the app carries, and the digest this
/// build was made with.
#[cfg(unix)]
pub(crate) fn native_helper(
    resources: &std::path::Path,
) -> Option<(std::path::PathBuf, &'static str)> {
    const NATIVE_HELPER: Option<(&str, &str)> =
        include!(concat!(env!("OUT_DIR"), "/native-helper.rs"));
    let (name, digest) = NATIVE_HELPER?;
    Some((resources.join(crate::guard::BUNDLE_DIR).join(name), digest))
}

/// Saved hosts use their verified install. The local PTY runs the native
/// release resource in place, with its digest pinned into this desktop build.
#[cfg(any(unix, windows))]
pub(crate) struct AgentHelpers {
    pub(crate) saved: Arc<dyn HelperLocator>,
    pub(crate) resources: Option<std::path::PathBuf>,
    #[cfg(windows)]
    pub(crate) native_image: std::sync::OnceLock<tauminus_guard::windows_image::PinnedImage>,
}

#[cfg(any(unix, windows))]
impl HelperLocator for AgentHelpers {
    fn path<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Option<String>> {
        #[cfg(windows)]
        return self.saved.path(host);
        #[cfg(unix)]
        if host != &HostRef::Local {
            return self.saved.path(host);
        }
        #[cfg(unix)]
        Box::pin(async move {
            let (path, digest) = native_helper(self.resources.as_ref()?)?;
            tauminus_pty::verified_bundled_helper(path, digest).await
        })
    }

    fn locate<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, tauminus_app::ports::Located> {
        use tauminus_app::ports::Located;
        if host != &HostRef::Local {
            return self.saved.locate(host);
        }
        #[cfg(unix)]
        return Box::pin(async move {
            self.path(host)
                .await
                .map_or(Located::Inconclusive, Located::Verified)
        });
        #[cfg(windows)]
        Box::pin(async move {
            self.windows_helper()
                .await
                .map_or(Located::Inconclusive, Located::Verified)
        })
    }

    fn forget(&self, host: &HostRef) {
        if host != &HostRef::Local {
            self.saved.forget(host);
        }
    }
}

#[cfg(windows)]
impl AgentHelpers {
    async fn windows_helper(&self) -> Option<String> {
        use std::process::Stdio;
        if self.native_image.get().is_none() {
            const PIN: Option<(&str, &str)> =
                include!(concat!(env!("OUT_DIR"), "/native-helper.rs"));
            let (name, digest) = PIN?;
            let path = self
                .resources
                .as_ref()?
                .join(crate::guard::BUNDLE_DIR)
                .join(name);
            // Tauri may return a verbatim drive path. Verify and later launch
            // the same ordinary drive spelling accepted by the host-path planner.
            let text = path.to_str()?;
            let path = std::path::PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text));
            let image = tokio::task::spawn_blocking(move || {
                tauminus_guard::windows_image::PinnedImage::verify(&path, digest, 32 << 20)
            })
            .await
            .ok()?
            .ok()?;
            let mut version = tokio::process::Command::new(image.path());
            version
                .arg("version")
                .env_clear()
                .current_dir(image.path().parent()?)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .kill_on_drop(true);
            let result = tokio::time::timeout(std::time::Duration::from_secs(5), version.output())
                .await
                .ok()?
                .ok()?;
            let expected = format!(
                "tauminus-guard {} protocol {}\n",
                tauminus_domain::agent_journal::HELPER_VERSION,
                tauminus_domain::agent_journal::HELPER_PROTOCOL
            );
            if !result.status.success() || result.stdout != expected.as_bytes() {
                return None;
            }
            let _ = self.native_image.set(image);
        }
        self.native_image.get()?.path().to_str().map(str::to_owned)
    }
}

impl AgentsState {
    pub(crate) fn new(
        sessions: Arc<AgentSessions>,
        screens: Arc<dyn ScreenModel>,
        helper: Arc<dyn HelperLocator>,
    ) -> Self {
        Self {
            sessions,
            consent: Arc::new(DenyAgentConsent),
            state_store: None,
            screens,
            streams: Mutex::default(),
            helper,
        }
    }

    pub(crate) fn with_consent(mut self, consent: Arc<dyn AgentConsent>) -> Self {
        self.consent = consent;
        self
    }

    pub(crate) fn with_state_store(
        mut self,
        state_store: Option<Arc<dyn tauminus_app::state::StateStore>>,
    ) -> Self {
        self.state_store = state_store;
        self
    }

    /// Ends every list subscription, as when the view reloads.
    pub(crate) fn clear_streams(&self) {
        for task in self
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
        {
            task.abort();
        }
    }
}

/// The host's own record of each agent CLI, from the host check, as the
/// launcher plans from it.
pub(crate) struct PreflightInventory(
    pub(crate) Arc<Preflight>,
    pub(crate) Option<Arc<dyn tauminus_app::state::StateStore>>,
);

impl AgentInventory for PreflightInventory {
    fn find<'a>(
        &'a self,
        host: &'a HostRef,
        cli: AgentCli,
    ) -> BoxFuture<'a, Result<Option<FoundAgent>, InventoryError>> {
        Box::pin(async move {
            let inventory = self
                .0
                .inventory_get(host)
                .await
                .map_err(|error| InventoryError(error.to_string()))?;
            found_agent(&inventory, cli)
        })
    }

    fn yolo_allowed<'a>(&'a self, cli: AgentCli, found: &'a FoundAgent) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            let Some(store) = &self.1 else { return false };
            let Ok(inventory) = self.0.inventory_get(&HostRef::Local).await else {
                return false;
            };
            if policy::verified(&inventory, cli).as_ref() != Some(found) {
                return false;
            }
            let Some(current) = self.0.local_agent_probe(cli).await else {
                return false;
            };
            // The path, version, the file this very path leads to now, the
            // program that gets the flags and the stamps of every file on
            // the way, as the grant recorded them: a retargeted shim, or a
            // file replaced or rewritten at the same path, needs a new review
            // (#1042 W7, #1136, #1144). The launch checks the stamps once
            // more and holds the files until the program has loaded.
            let binding = policy::binding(&current, cli, found).await;
            policy::verified(&current, cli).as_ref() == Some(found)
                && policy::granted(store, cli, found, binding.as_ref()).await
        })
    }

    /// Checking one agent alone is not a check the host check offers: the
    /// whole host is checked from Host tools, and its result is read here.
    fn refresh<'a>(
        &'a self,
        _host: &'a HostRef,
        _cli: AgentCli,
    ) -> BoxFuture<'a, Result<Option<FoundAgent>, InventoryError>> {
        Box::pin(async {
            Err(InventoryError(
                "an agent is checked again with the host check, from Host tools".into(),
            ))
        })
    }
}

/// What the last host check says of `cli`: where it is, that it is not
/// there, or why that is not known. The facts of a check that failed stand
/// for what they are, the last known ones.
fn found_agent(
    inventory: &HostInventory,
    cli: AgentCli,
) -> Result<Option<FoundAgent>, InventoryError> {
    let group = cli
        .command()
        .ok_or_else(|| InventoryError("a custom command is not part of the host check".into()))?;
    let Some(probe) = inventory.probe(group) else {
        return Err(InventoryError(
            "this host has not been checked yet: run the host check first".into(),
        ));
    };
    let last_known = || {
        probe.data.first().map(|found| FoundAgent {
            executable: found.path.clone(),
            version: found.version.clone(),
        })
    };
    match probe.status {
        CheckStatus::Found => Ok(last_known()),
        CheckStatus::NotFound => Ok(None),
        CheckStatus::Failed => last_known().map(Some).ok_or_else(|| {
            InventoryError(
                probe
                    .reason
                    .clone()
                    .unwrap_or_else(|| "the last host check failed".into()),
            )
        }),
        CheckStatus::Unsupported => {
            Err(InventoryError(probe.reason.clone().unwrap_or_else(|| {
                "this host cannot be checked for agents".into()
            })))
        }
    }
}

/// A start on a saved host whose link is not up, or that is not in the list.
fn no_link() -> AgentRuntimeError {
    AgentRuntimeError::Unavailable("The host is not connected.".into())
}

impl From<AgentError> for CommandError {
    fn from(error: AgentError) -> Self {
        let code = match &error {
            AgentError::Cap => ErrorCode::LimitReached,
            AgentError::NotFound => ErrorCode::NotFound,
            AgentError::Duplicate => ErrorCode::Internal,
            AgentError::Runtime(AgentRuntimeError::Unavailable(_)) => ErrorCode::Unsupported,
            AgentError::Runtime(AgentRuntimeError::Failed(_)) => ErrorCode::LaunchFailed,
        };
        Self::new(code, error.to_string())
    }
}

/// A session key over IPC: the host, the runtime instance and the id the
/// runtime gave the session. Opaque to the view, which compares keys whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentKeyView {
    /// The saved host; `null` for this computer.
    pub(crate) host_id: Option<String>,
    pub(crate) instance: String,
    pub(crate) runtime_id: String,
}

impl From<&SessionKey> for AgentKeyView {
    fn from(key: &SessionKey) -> Self {
        Self {
            host_id: match &key.host {
                HostRef::Local => None,
                HostRef::Saved(id) => Some(id.as_str().to_owned()),
            },
            instance: key.instance.as_str().to_owned(),
            runtime_id: key.runtime_id.as_str().to_owned(),
        }
    }
}

impl TryFrom<AgentKeyView> for SessionKey {
    type Error = CommandError;

    fn try_from(view: AgentKeyView) -> Result<Self, CommandError> {
        let invalid = |what: &str| CommandError::new(ErrorCode::InvalidArgument, what.to_owned());
        Ok(Self::new(
            host_ref(view.host_id.as_deref())?,
            match view.instance.strip_prefix("plain:") {
                Some(token) if view.runtime_id == "pty" => RuntimeInstance::plain_agent(
                    &LaunchToken::parse(token).map_err(|e| invalid(&e.to_string()))?,
                ),
                _ => return Err(invalid("invalid plain PTY identity")),
            },
            RuntimeId::parse(&view.runtime_id).map_err(|e| invalid(&e.to_string()))?,
        ))
    }
}

pub(crate) fn host_ref(id: Option<&str>) -> Result<HostRef, CommandError> {
    id.map_or(Ok(HostRef::Local), |id| {
        HostId::parse(id)
            .map(HostRef::Saved)
            .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e.to_string()))
    })
}

/// What the agent does now (spec 2.1). The same words everywhere (2.3-R9).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ActivityView {
    Starting,
    Working,
    NeedsInput,
    Idle,
    Unknown,
}

/// What Needs input waits for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum InputKindView {
    Permission,
    Question,
    SignIn,
}

/// How the last turn ended (spec 2.2); `null` is not known, never success.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TurnResultView {
    Completed,
    Failed,
    Cancelled,
    Interrupted,
    Unconfirmed,
}

/// The source of the latest report that changed or confirmed the status.
/// `weak` means a bell or a notification only suggests the Needs input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum EvidenceSourceView {
    Hook,
    Osc7501,
    Screen,
    Weak,
    Process,
}

/// Mode requested by the native launch planner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum LaunchModeView {
    Normal,
    Yolo,
}

impl From<AgentMode> for LaunchModeView {
    fn from(mode: AgentMode) -> Self {
        match mode {
            AgentMode::Normal | AgentMode::Required => Self::Normal,
            AgentMode::Yolo => Self::Yolo,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentAnswersView {
    session: SessionHandle,
    revision: String,
    keys: Vec<(char, String)>,
}

/// One agent session of the Agents list.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentRowView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_mode: Option<LaunchModeView>,
    pub(crate) key: AgentKeyView,
    /// The agent CLI's id; `null` for a session found without a launch.
    pub(crate) cli: Option<String>,
    pub(crate) project_id: Option<String>,
    pub(crate) activity: ActivityView,
    pub(crate) input_kind: Option<InputKindView>,
    /// Display text supplied by the current request, when available.
    pub(crate) question: Option<String>,
    /// Single-key answers explicitly supplied by this question.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) answers: Option<AgentAnswersView>,
    /// When this question text first appeared, on the host's clock.
    pub(crate) asked_ms: Option<f64>,
    pub(crate) result: Option<TurnResultView>,
    /// The exact turn-end serial, encoded as decimal for JavaScript.
    pub(crate) result_serial: String,
    pub(crate) source: Option<EvidenceSourceView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) explanation: Option<explanation::AgentExplanationView>,
    /// Evidence may have been missed: a lost link, a detach or a journal
    /// gap. The status may be cached.
    pub(crate) stale: bool,
    /// When the status last changed, on the host's clock.
    pub(crate) changed_ms: f64,
    /// When the host last confirmed the status, including a repeated report.
    pub(crate) confirmed_ms: f64,
    pub(crate) attached: bool,
    /// A Completed or Failed result this device has not shown.
    pub(crate) unseen: bool,
    /// Present for a result the phone has not shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) phone_unseen: Option<bool>,
    /// Changes on fresh status evidence after a local cancel request.
    pub(crate) cancel_report: u32,
    /// The agent CLI's conversation id, to resume it; never the identity.
    pub(crate) conversation: Option<String>,
    /// What reports status on the session's host.
    pub(crate) tracked: String,
    /// Stable chronological sort key, compared lexically.
    pub(crate) start_order: String,
}

impl From<&AgentRow> for AgentRowView {
    fn from(row: &AgentRow) -> Self {
        let state = row.state;
        #[expect(
            clippy::cast_precision_loss,
            reason = "Unix milliseconds fit JavaScript Date's numeric representation"
        )]
        let (changed_ms, confirmed_ms, asked_ms) = (
            state.changed_at().0 as f64,
            state.confirmed_at().0 as f64,
            row.question.as_ref().map(|(at, _)| at.0 as f64),
        );
        Self {
            launch_mode: row.launch_mode.map(Into::into),
            agent: row.agent.as_ref().map(|token| token.as_str().to_owned()),
            key: (&row.key).into(),
            cli: row.cli.map(|cli| cli.id().to_owned()),
            project_id: row.project.as_ref().map(|id| id.as_str().to_owned()),
            activity: match state.activity() {
                Activity::Starting => ActivityView::Starting,
                Activity::Working => ActivityView::Working,
                Activity::NeedsInput => ActivityView::NeedsInput,
                Activity::Idle => ActivityView::Idle,
                Activity::Unknown => ActivityView::Unknown,
            },
            question: row.question.as_ref().map(|(_, q)| q.text.clone()),
            answers: row.question.as_ref().and_then(|(_, q)| {
                let session = row.attached?;
                (!q.keys.is_empty()).then(|| AgentAnswersView {
                    session: session.into(),
                    revision: state.prompt_revision().to_string(),
                    keys: q.keys.clone(),
                })
            }),
            asked_ms,
            input_kind: state.input_kind().map(|kind| match kind {
                InputKind::Permission => InputKindView::Permission,
                InputKind::Question => InputKindView::Question,
                InputKind::SignIn => InputKindView::SignIn,
            }),
            result_serial: state.result_serial().to_string(),
            result: state.result().map(|result| match result {
                TurnResult::Completed => TurnResultView::Completed,
                TurnResult::Failed => TurnResultView::Failed,
                TurnResult::Cancelled => TurnResultView::Cancelled,
                TurnResult::Interrupted => TurnResultView::Interrupted,
                TurnResult::Unconfirmed => TurnResultView::Unconfirmed,
            }),
            source: state.source().map(Into::into),
            explanation: explanation::AgentExplanationView::for_row(row),
            stale: state.is_stale(),
            changed_ms,
            confirmed_ms,
            attached: row.attached.is_some(),
            unseen: row.unseen,
            phone_unseen: row.phone_unseen.then_some(true),
            cancel_report: row.cancel_report,
            conversation: row.conversation.as_ref().map(|c| c.as_str().to_owned()),
            tracked: row.tracking.describe(),
            start_order: row.order.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum AgentAttentionView {
    NeedsInput,
    Failed,
    Interrupted,
    Completed,
}

impl From<tauminus_domain::notify_gate::Notice> for AgentAttentionView {
    fn from(value: tauminus_domain::notify_gate::Notice) -> Self {
        use tauminus_domain::notify_gate::Notice;
        match value {
            Notice::NeedsInput => Self::NeedsInput,
            Notice::Failed => Self::Failed,
            Notice::Interrupted => Self::Interrupted,
            Notice::Completed => Self::Completed,
        }
    }
}

/// What the list stream sends: every row first, and again after the view
/// fell behind; then one change per update.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum AgentListEventView {
    Rows {
        rows: Vec<AgentRowView>,
    },
    Row {
        row: Box<AgentRowView>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attention: Option<AgentAttentionView>,
    },
    Removed {
        key: AgentKeyView,
    },
}

impl AgentListEventView {
    fn for_list(event: ListEvent) -> Self {
        let view = AgentRowView::from;
        match event {
            ListEvent::Rows(rows) => Self::Rows {
                rows: rows.iter().map(view).collect(),
            },
            ListEvent::Change(AgentChange::Row(row, attention)) => Self::Row {
                attention: attention.map(Into::into),
                row: Box::new(view(&row)),
            },
            ListEvent::Change(AgentChange::Removed(key)) => Self::Removed { key: (&key).into() },
        }
    }
}

/// What to start.
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AgentStartView {
    #[serde(default)]
    pub(crate) task_checkout: Option<crate::projects::TaskCheckoutSelection>,
    /// The saved host; `null` for this computer.
    pub(crate) host_id: Option<String>,
    /// `claude-code`, `codex`, `opencode`, `gemini-cli` or `custom`.
    pub(crate) cli: String,
    pub(crate) args: Vec<String>,
    pub(crate) project_id: Option<String>,
    pub(crate) folder: Option<String>,
    /// The executable of a custom command.
    pub(crate) executable: Option<String>,
}

impl TryFrom<AgentStartView> for StartRequest {
    type Error = CommandError;

    fn try_from(view: AgentStartView) -> Result<Self, CommandError> {
        let invalid = |what: String| CommandError::new(ErrorCode::InvalidArgument, what);
        Ok(Self {
            host: host_ref(view.host_id.as_deref())?,
            cli: AgentCli::from_id(&view.cli)
                .ok_or_else(|| invalid(format!("no agent CLI is called {:?}", view.cli)))?,
            mode: AgentMode::Required,
            args: view.args,
            project: view
                .project_id
                .map(|id| ProjectId::parse(&id).map_err(|e| invalid(e.to_string())))
                .transpose()?,
            folder: view.folder,
            executable: view.executable,
        })
    }
}

pub(crate) mod policy;
mod program;

/// Capture the link under the host book lock.
async fn launch_link(
    hosts: &crate::hosts::Hosts,
    links: &crate::host_links::SavedLinks,
    host: &HostRef,
) -> Result<Option<tauminus_app::ports::AgentLink>, CommandError> {
    let HostRef::Saved(id) = host else {
        return Ok(None);
    };
    let link = crate::host_links::with_ssh_host(hosts, id.as_str(), |id| {
        links
            .agent_link(&id)
            .ok_or_else(|| AgentError::Runtime(no_link()).into())
    })
    .await
    .map_err(|_| AgentError::Runtime(no_link()))?;
    Ok(Some(link))
}

/// Streams the Agents list of every host: every row, then each change.
/// A lost link marks rows stale and never removes one.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn agent_list(
    agents: State<'_, AgentsState>,
    on_event: Channel<AgentListEventView>,
) -> Result<(), CommandError> {
    let mut streams = agents
        .streams
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    streams.retain(|task| !task.inner().is_finished());
    if streams.len() >= MAX_LIST_STREAMS {
        return Err(CommandError::new(
            ErrorCode::LimitReached,
            "Too many Agents list subscriptions",
        ));
    }
    let mut list = agents.sessions.subscribe();
    streams.push(tauri::async_runtime::spawn(async move {
        while let Some(event) = list.next().await {
            if on_event.send(AgentListEventView::for_list(event)).is_err() {
                break;
            }
        }
    }));
    Ok(())
}

/// Sends the agent CLI's cancel key to the session: the user asked to stop
/// the turn.
#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_cancel(
    notices: State<'_, crate::notices::agents::AgentNotices>,
    agents: State<'_, AgentsState>,
    key: AgentKeyView,
) -> Result<(), CommandError> {
    let key = key.try_into()?;
    agents.sessions.cancel(&key).await?;
    notices.cancel(&key);
    Ok(())
}

/// Delivers one answer key to its exact live question.
#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_answer(
    agents: State<'_, AgentsState>,
    key: AgentKeyView,
    session: SessionHandle,
    revision: String,
    hotkey: char,
) -> Result<(), CommandError> {
    let revision = revision.parse().map_err(|_| {
        CommandError::new(
            ErrorCode::InvalidArgument,
            "Invalid question revision".to_owned(),
        )
    })?;
    Ok(agents
        .sessions
        .answer_question(key.try_into()?, session.into(), revision, hotkey)
        .await?)
}

#[derive(Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentInputConfirmationView {
    key: AgentKeyView,
    stamp: String,
}

/// What the view decided an automatic write on, for one pane's session:
/// its input epoch then, and the output it had parsed when the write
/// belongs to the line shown.
#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentInputGuardView {
    session: SessionHandle,
    epoch: u32,
    /// Bytes of output parsed; a count below 2^53.
    seen: Option<f64>,
}

type AgentInputGuardSpec = AgentInputGuardView;

impl TryFrom<AgentInputGuardView> for tauminus_app::agents::InputGuard {
    type Error = CommandError;

    fn try_from(view: AgentInputGuardView) -> Result<Self, Self::Error> {
        let seen = view
            .seen
            .map(|seen| {
                if seen.is_finite() && seen >= 0.0 && seen.fract() == 0.0 {
                    #[expect(
                        clippy::cast_possible_truncation,
                        clippy::cast_sign_loss,
                        reason = "checked whole, non-negative and finite; bytes stay far below 2^53"
                    )]
                    Ok(seen as u64)
                } else {
                    Err(CommandError::new(
                        ErrorCode::InvalidArgument,
                        "output seen is a count of bytes",
                    ))
                }
            })
            .transpose()?;
        Ok(Self {
            session: view.session.into(),
            epoch: u64::from(view.epoch),
            seen,
        })
    }
}

#[derive(Debug, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum AgentInputGateView {
    Allowed,
    Skipped {
        reason: String,
        confirmation: Option<AgentInputConfirmationView>,
        /// Only the queue or the transport stood in the way: the same write
        /// may succeed once the caller has checked its target again.
        busy: bool,
    },
}

/// Checks one automatic input operation immediately before it types.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn agent_gate_input(
    agents: State<'_, AgentsState>,
    session: SessionHandle,
    confirmed: Option<AgentInputConfirmationView>,
) -> Result<AgentInputGateView, CommandError> {
    let confirmed = input_confirmation(confirmed)?;
    Ok(input_verdict(
        agents
            .sessions
            .gate_input(session.into(), confirmed.as_ref()),
    ))
}

/// Admits one automatic write to the live session. It goes out only if its
/// transport takes it at once and its `guards` still hold there; a busy
/// refusal says so, and the caller checks its target again before it
/// retries.
#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_write_input(
    agents: State<'_, AgentsState>,
    session: SessionHandle,
    data: String,
    confirmed: Option<AgentInputConfirmationView>,
    guards: Vec<AgentInputGuardView>,
) -> Result<AgentInputGateView, CommandError> {
    let confirmed = input_confirmation(confirmed)?;
    let guards = guards
        .into_iter()
        .map(TryInto::try_into)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(input_verdict(
        agents
            .sessions
            .write_input(session.into(), data, confirmed.as_ref(), guards)
            .await?,
    ))
}

/// Checks a live agent before a user-requested send.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the IPC binding keeps the fallible shape of the other agent send commands"
)]
pub(crate) fn agent_gate_user_send(
    agents: State<'_, AgentsState>,
    session: SessionHandle,
    offer_confirmation: Option<bool>,
) -> Result<AgentInputGateView, CommandError> {
    Ok(input_verdict(if offer_confirmation == Some(true) {
        agents.sessions.gate_context_send(session.into())
    } else {
        agents.sessions.gate_user_send(session.into())
    }))
}

/// Writes an explicit send only while the target and pane guards still hold.
#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_write_user_send(
    agents: State<'_, AgentsState>,
    session: SessionHandle,
    data: String,
    guards: Vec<AgentInputGuardSpec>,
    confirmed: Option<AgentInputConfirmationView>,
    offer_confirmation: Option<bool>,
) -> Result<AgentInputGateView, CommandError> {
    let confirmed = input_confirmation(confirmed)?;
    let guards = guards
        .into_iter()
        .map(TryInto::try_into)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(input_verdict(match confirmed.as_ref() {
        Some(ticket) => {
            agents
                .sessions
                .write_confirmed_user_send(session.into(), data, ticket, guards)
                .await?
        }
        None if offer_confirmation == Some(true) => {
            agents
                .sessions
                .write_context_send(session.into(), data, guards)
                .await?
        }
        None => {
            agents
                .sessions
                .write_user_send(session.into(), data, guards)
                .await?
        }
    }))
}

/// The pane of `session` left or joined a broadcast, or its sign-in state
/// changed: an automatic write the view decided before `epoch` is refused
/// where its transport takes it.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn agent_input_changed(
    agents: State<'_, AgentsState>,
    session: SessionHandle,
    epoch: u32,
) {
    agents
        .sessions
        .input_changed(session.into(), u64::from(epoch));
}

fn input_confirmation(
    confirmed: Option<AgentInputConfirmationView>,
) -> Result<Option<tauminus_app::agents::InputConfirmation>, CommandError> {
    confirmed
        .map(|view| {
            Ok::<_, CommandError>(tauminus_app::agents::InputConfirmation {
                key: view.key.try_into()?,
                stamp: view.stamp,
            })
        })
        .transpose()
}

fn input_verdict(
    result: Result<(), Box<tauminus_app::agents::InputRefused>>,
) -> AgentInputGateView {
    match result {
        Ok(()) => AgentInputGateView::Allowed,
        Err(refused) => AgentInputGateView::Skipped {
            busy: refused.skip.refusal == tauminus_domain::agent_gate::Refusal::Busy,
            reason: refused.skip.refusal.reason().into(),
            confirmation: refused
                .confirmation
                .map(|offer| AgentInputConfirmationView {
                    key: (&offer.key).into(),
                    stamp: offer.stamp,
                }),
        },
    }
}

/// This device showed the session's result to the user.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn agent_seen(
    notices: State<'_, crate::notices::agents::AgentNotices>,
    agents: State<'_, AgentsState>,
    key: AgentKeyView,
    device: Option<crate::layout::PaneLayoutClass>,
    serial: Option<String>,
) -> Result<(), CommandError> {
    let serial = serial
        .map(|text| {
            text.parse::<u64>().map_err(|_| {
                CommandError::new(
                    ErrorCode::InvalidArgument,
                    "invalid agent result serial".to_owned(),
                )
            })
        })
        .transpose()?;
    let key = key.try_into()?;
    if !agents.sessions.seen_on(
        &key,
        device
            .unwrap_or(crate::layout::PaneLayoutClass::Desktop)
            .into(),
        serial,
    )? {
        return Ok(());
    }
    notices.seen_if(&key, || {
        serial.is_none_or(|observed| {
            agents
                .sessions
                .row(&key)
                .is_some_and(|row| row.state.result_serial() == observed)
        })
    });
    Ok(())
}

/// This computer's time, for when a record starts. It never decides a
/// status. Evidence carries the host's own time, and a record's time never
/// goes back, so on a host whose clock is behind this one the row shows the
/// start time until the host's clock passes it.
pub(crate) fn now() -> HostTime {
    HostTime(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
    )
}
