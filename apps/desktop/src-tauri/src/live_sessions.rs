// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sessions that outlive the page that opened them: the list of those there
//! are, and attaching a new view to one by its id. Neither starts anything.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::agents::AgentRow;
use tauminus_app::{
    SessionEnd, SessionError, SessionManager, SessionSummary, ShellMark, ShellState,
};
use tauminus_domain::shell_marks::Mark;
use tauminus_domain::{HostId, SessionId, SessionKind, TerminalSize};
use tauri::State;
use tauri::ipc::Channel;

use crate::agents::{AgentKeyView, AgentsState};
use crate::ipc::{
    ChannelSink, CommandError, ErrorCode, GridSize, SessionExit, SessionHandle, TerminalFrame,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SessionKindView {
    Local,
    Ssh,
    Telnet,
    Serial,
    Mosh,
}

impl From<SessionKind> for SessionKindView {
    fn from(kind: SessionKind) -> Self {
        match kind {
            SessionKind::Local => Self::Local,
            SessionKind::Ssh => Self::Ssh,
            SessionKind::Telnet => Self::Telnet,
            SessionKind::Serial => Self::Serial,
            SessionKind::Mosh => Self::Mosh,
        }
    }
}

impl From<SessionKindView> for SessionKind {
    fn from(kind: SessionKindView) -> Self {
        match kind {
            SessionKindView::Local => Self::Local,
            SessionKindView::Ssh => Self::Ssh,
            SessionKindView::Telnet => Self::Telnet,
            SessionKindView::Serial => Self::Serial,
            SessionKindView::Mosh => Self::Mosh,
        }
    }
}

/// How a session's stream ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionEndView {
    /// `null` when the process ended without an exit status.
    exit_code: Option<u32>,
    /// The connection went away before the remote side ended.
    lost: bool,
}

impl From<SessionEnd> for SessionEndView {
    fn from(end: SessionEnd) -> Self {
        Self {
            exit_code: end.code,
            lost: end.lost,
        }
    }
}

/// The agent a session runs, as the Agents list knows it.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LiveAgentView {
    key: AgentKeyView,
    cli: Option<String>,
    project: Option<String>,
    conversation: Option<String>,
}

/// One session a tab may attach to.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LiveSessionView {
    id: SessionHandle,
    kind: SessionKindView,
    /// The saved host it was opened from.
    host_id: Option<String>,
    /// It goes on when the app ends.
    outlives: bool,
    /// It runs an agent CLI, whether or not the list still knows it.
    runs_agent: bool,
    agent: Option<LiveAgentView>,
    /// How its stream ended; `null` while it runs.
    end: Option<SessionEndView>,
    /// A view has shown that end, so no tab but its own has to.
    seen: bool,
}

/// Whether terminals on a saved host go on when the app ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HostTerminalsView {
    outlive: bool,
    /// Why they do not.
    reason: Option<String>,
}

/// What the last terminal on `host` showed of it, `null` before the first in
/// this run of the app.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "a Tauri command takes its arguments by value"
)]
pub(crate) fn host_terminals_outlive(
    host: String,
    kept: State<'_, Arc<crate::held::Kept>>,
) -> Option<HostTerminalsView> {
    let host = HostId::parse(&host).ok()?;
    let said = kept.on_hosts()?.outlive(&host)?;
    Some(HostTerminalsView {
        outlive: said.is_ok(),
        reason: said.err(),
    })
}

/// One OSC 133 mark from before the checkpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShellMarkView {
    /// The payload after `133;`.
    data: String,
    /// The folder reported between the mark before and this one, as written.
    folder: Option<String>,
    /// Row and column on the shell's own screen; `null` once that cell is gone.
    at: Option<(u16, u16)>,
    #[specta(type = u32)]
    age_ms: u64,
}

impl ShellMarkView {
    /// `None` for a mark too long to read: the page could not read it either.
    fn of(mark: ShellMark) -> Option<Self> {
        Some(Self {
            data: match mark.mark {
                Mark::Prompt { secondary: false } => "A".to_owned(),
                Mark::Prompt { secondary: true } => "A;k=s".to_owned(),
                Mark::Input => "B".to_owned(),
                Mark::Output => "C".to_owned(),
                Mark::Done { exit: None } => "D".to_owned(),
                Mark::Done { exit: Some(code) } => format!("D;{code}"),
                Mark::Unreadable => return None,
            },
            folder: mark.folder,
            at: mark.at,
            age_ms: u64::try_from(mark.age.as_millis()).unwrap_or(u64::MAX),
        })
    }
}

/// What the output said that a checkpoint of the screen does not show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ShellStateView {
    title: Option<String>,
    /// The last folder reported that no mark has followed yet.
    folder: Option<String>,
    /// The last `ShellIntegrationVersion=` report (OSC 1337).
    program: Option<String>,
    /// The folder at the first prompt, if nothing was typed before it.
    first_folder: Option<String>,
    /// The shell marked a prompt at least once.
    prompted: bool,
    /// Commands numbered before the first of `marks`.
    numbered: u32,
    /// The latest marks, oldest first.
    marks: Vec<ShellMarkView>,
}

impl From<ShellState> for ShellStateView {
    fn from(state: ShellState) -> Self {
        Self {
            title: state.title,
            folder: state.folder,
            program: state.program,
            first_folder: state.first_folder,
            prompted: state.prompted,
            numbered: state.numbered,
            marks: state
                .marks
                .into_iter()
                .filter_map(ShellMarkView::of)
                .collect(),
        }
    }
}

/// What a page needs to go on with a session. The checkpoint and the output
/// after it come on the output channel, and the end on the exit channel.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttachedSessionView {
    /// This view's number, for `session_acknowledge`.
    view: u32,
    kind: SessionKindView,
    size: GridSize,
    /// Bytes of output the checkpoint includes; the next output starts here.
    #[specta(type = u32)]
    at: u64,
    /// How it had ended already; `null` while it runs.
    end: Option<SessionEndView>,
    shell: ShellStateView,
    /// The input epoch the page before had reached.
    input_epoch: u32,
    agent: Option<LiveAgentView>,
}

fn grid(size: TerminalSize) -> GridSize {
    GridSize {
        cols: size.cols(),
        rows: size.rows(),
    }
}

/// The agent whose stream is `id`. O(rows).
fn agent_of(rows: &[AgentRow], id: SessionId) -> Option<LiveAgentView> {
    let row = rows.iter().find(|row| row.attached == Some(id))?;
    Some(LiveAgentView {
        key: (&row.key).into(),
        cli: row.cli.map(|cli| cli.id().to_owned()),
        project: row.project.as_ref().map(|id| id.as_str().to_owned()),
        conversation: row.conversation.as_ref().map(|id| id.as_str().to_owned()),
    })
}

/// A page that took this for no sessions would open a shell beside each one
/// that runs.
fn unlisted() -> CommandError {
    CommandError::new(
        ErrorCode::Unavailable,
        "The terminals that go on without the app could not be listed. This one may still run.",
    )
}

/// The sessions there are, so a restored workspace can match its tabs to
/// them and find those no tab knows. Fails when that is not known.
#[tauri::command]
#[specta::specta]
pub(crate) async fn session_list(
    sessions: State<'_, Arc<SessionManager>>,
    agents: State<'_, AgentsState>,
    kept: State<'_, Arc<crate::held::Kept>>,
) -> Result<Vec<LiveSessionView>, CommandError> {
    if !kept.known(None).await {
        return Err(unlisted());
    }
    let rows = agents.sessions.rows();
    let view = |one: SessionSummary| LiveSessionView {
        id: one.id.into(),
        kind: one.meta.kind.into(),
        host_id: one.meta.saved_host().map(|id| id.as_str().to_owned()),
        outlives: one.outlives,
        runs_agent: one.meta.agent,
        agent: one.meta.agent.then(|| agent_of(&rows, one.id)).flatten(),
        end: one.end.map(Into::into),
        seen: one.seen,
    };
    Ok(sessions.list().into_iter().map(view).collect())
}

/// Shows session `id` in this page. `on_output` gets a checkpoint of the
/// screen and then every byte after it; `on_exit` fires once, at once for a
/// session that ended. The view before gets nothing more. An id with no
/// session fails as `not_found`, or as `unavailable` while it is not known
/// which of its `kind` run, and never starts one. `kind` is `null` when the
/// tab does not say it.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "a command takes each state and channel by itself"
)]
pub(crate) async fn session_attach(
    sessions: State<'_, Arc<SessionManager>>,
    agents: State<'_, AgentsState>,
    hosts: State<'_, crate::hosts::Hosts>,
    links: State<'_, Arc<crate::host_links::SavedLinks>>,
    kept: State<'_, Arc<crate::held::Kept>>,
    id: SessionHandle,
    kind: Option<SessionKindView>,
    on_output: Channel<TerminalFrame>,
    on_exit: Channel<SessionExit>,
) -> Result<AttachedSessionView, CommandError> {
    let sink = ChannelSink::new(on_output, on_exit, sessions.page());
    let id = SessionId::from(id);
    let known = sessions.meta(id).is_ok() || kept.known(kind.map(Into::into)).await;
    let attached = match sessions.attach_view(id, sink).await {
        Err(SessionError::NotFound(_)) if !known => return Err(unlisted()),
        attached => attached?,
    };
    // One that is kept on its host needs the way there. It asks nothing: a
    // host that needs an answer says so in the terminal.
    if attached.end.is_none()
        && let Some(host) = attached.meta.saved_host()
    {
        // Sent only as it is awaited; what it starts goes on by itself.
        if let Some(started) = crate::host_links::start_after_open(&hosts, &links, host).await {
            started.await;
        }
    }
    Ok(AttachedSessionView {
        view: attached.view,
        kind: attached.meta.kind.into(),
        size: grid(attached.size),
        at: attached.at,
        end: attached.end.map(Into::into),
        shell: attached.shell.into(),
        input_epoch: u32::try_from(agents.sessions.input_epoch(id)).unwrap_or(u32::MAX),
        agent: attached
            .meta
            .agent
            .then(|| agent_of(&agents.sessions.rows(), id))
            .flatten(),
    })
}
