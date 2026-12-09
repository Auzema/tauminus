// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Handoff between a local foreground agent and its structured conversation.
use std::collections::HashMap;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use specta::Type;
use tauminus_app::agents::{AgentError, StartRequest};
use tauminus_app::ports::BoxFuture;
use tauminus_app::{LocalShells, SessionManager};
use tauminus_domain::agent_launch::AgentMode;
use tauminus_domain::{
    AgentRef, HostRef, LocalShell, ProjectId, SessionId, SessionKey, SessionMeta, TerminalSize,
};
use tauri::ipc::Channel;
use tauri::{AppHandle, Runtime, State};
use tokio::sync::{Mutex as AsyncMutex, watch};

use super::plain::{Foreground, PlainAgentOpened};
use super::{AgentKeyView, AgentsState};
use crate::ipc::{CommandError, ErrorCode, GridSize, OutputChunk, SessionExit};
use crate::projects::ProjectsState;

mod evidence;
mod peer;
/// Maximum text in one legal formatted diff-note batch (200 notes, 4096 bytes each).
pub(crate) const MAX_INPUT_BYTES: usize = 2_463_598;
#[cfg(all(test, target_os = "linux"))]
mod tests;
use peer::Peer;

const UNAVAILABLE: &str = "Chat needs a local Linux foreground Claude Code session started in its project folder with default supervised options, safe mode and message replay.";
fn refused(reason: &'static str) -> CommandError {
    CommandError::new(ErrorCode::NotAllowed, reason)
}

pub(super) struct Prepared {
    #[cfg(target_os = "linux")]
    config: evidence::Config,
    request: StartRequest,
    project: ProjectId,
    folder: PathBuf,
    program_file: File,
    project_directory: File,
    compatible: tokio::sync::OnceCell<bool>,
}

impl Prepared {
    #[cfg(target_os = "linux")]
    pub(super) fn capture(
        request: &StartRequest,
        raw: &LocalShell,
        id: Option<&AgentRef>,
    ) -> Option<Arc<Self>> {
        use tauminus_domain::agent_launch::AgentCli;
        if request.host != HostRef::Local
            || request.cli != AgentCli::ClaudeCode
            || request.mode != AgentMode::Supervised
            || request.executable.is_some()
        {
            return None;
        }
        let conversation = id?.as_str();
        if !tauminus_agents::launch::is_conversation_uuid(conversation) {
            return None;
        }
        let selector = match request.args.as_slice() {
            [] => "--session-id",
            [flag, id] if flag == "--resume" && id == conversation => "--resume",
            _ => return None,
        };
        let executable = PathBuf::from(raw.program.as_ref()?);
        let folder = raw.cwd.clone()?;
        if !executable.is_absolute()
            || !folder.is_absolute()
            || raw.args != ["--permission-mode", "default", selector, conversation]
        {
            return None;
        }
        use std::os::unix::fs::OpenOptionsExt as _;
        let program_file = File::options()
            .read(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(&executable)
            .ok()?;
        let project_directory = File::options()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY)
            .open(&folder)
            .ok()?;
        if !program_file.metadata().ok()?.is_file() || !project_directory.metadata().ok()?.is_dir()
        {
            return None;
        }
        Some(Arc::new(Self {
            config: evidence::Config::capture(raw)?,
            request: request.clone(),
            project: request.project.clone()?,
            folder,
            program_file,
            project_directory,
            compatible: tokio::sync::OnceCell::new(),
        }))
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn capture(
        _: &StartRequest,
        _: &LocalShell,
        _: Option<&AgentRef>,
    ) -> Option<Arc<Self>> {
        None
    }

    fn check(&self, projects: &ProjectsState) -> Result<(), CommandError> {
        #[cfg(target_os = "linux")]
        if !self.config.unchanged() {
            return Err(refused("The Claude Code configuration directory changed."));
        }
        let current = projects.projects()?.find(&self.project)?;
        if current.host != HostRef::Local || Path::new(current.path.as_str()) != self.folder {
            return Err(refused("The project folder changed."));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let same = |held: &File, path: &Path| {
                held.metadata()
                    .ok()
                    .zip(std::fs::metadata(path).ok())
                    .is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino())
            };
            if !same(&self.project_directory, &self.folder) {
                return Err(refused("The project directory was replaced."));
            }
        }
        Ok(())
    }

    pub(super) fn matches_child(&self, process: &dyn tauminus_app::ports::Terminator) -> bool {
        process.child_uses(&self.program_file, &self.project_directory)
    }

    fn program(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd as _;
            PathBuf::from(format!(
                "/proc/{}/fd/{}",
                std::process::id(),
                self.program_file.as_raw_fd()
            ))
        }
        #[cfg(not(target_os = "linux"))]
        {
            unreachable!("native chat requires Linux")
        }
    }

    fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(self.program());
        command
            .current_dir(self.directory())
            .env_remove("SSH_AUTH_SOCK")
            .env_remove("SSH_AGENT_PID");
        command
    }

    async fn supports_chat(&self) -> bool {
        *self
            .compatible
            .get_or_init(|| async {
                use std::process::Stdio;
                use tokio::io::AsyncReadExt as _;
                let mut command = self.command();
                command
                    .arg("--help")
                    .current_dir(self.directory())
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null())
                    .kill_on_drop(true);
                let Ok(mut child) = command.spawn() else {
                    return false;
                };
                let mut stdout = child.stdout.take().expect("piped help").take(65_537);
                let mut bytes = Vec::new();
                let inspected = tokio::time::timeout(Duration::from_secs(8), async {
                    stdout.read_to_end(&mut bytes).await?;
                    if bytes.len() > 65_536 {
                        return Ok(false);
                    }
                    Ok::<bool, std::io::Error>(child.wait().await?.success())
                })
                .await;
                if !matches!(inspected, Ok(Ok(true))) {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return false;
                }
                let help = String::from_utf8_lossy(&bytes);
                [
                    "--safe-mode",
                    "--tools",
                    "--strict-mcp-config",
                    "--disable-slash-commands",
                    "--permission-mode",
                    "--permission-prompts",
                    "--replay-user-messages",
                    "--input-format",
                    "--output-format",
                    "--resume",
                ]
                .iter()
                .all(|flag| {
                    help.split_ascii_whitespace()
                        .any(|word| word.trim_end_matches(',') == *flag)
                })
            })
            .await
    }

    fn directory(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd as _;
            PathBuf::from(format!(
                "/proc/self/fd/{}",
                self.project_directory.as_raw_fd()
            ))
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.folder.clone()
        }
    }
}

enum View {
    Raw,
    Chat {
        generation: String,
        conversation: String,
        peer: Option<Peer>,
    },
}

struct Slot {
    child: Arc<dyn tauminus_app::ports::HandoffChild>,
    context: Arc<Prepared>,
    session: SessionId,
    raw_exit: Mutex<watch::Receiver<bool>>,
    view: AsyncMutex<View>,
    live: watch::Receiver<()>,
}

type Entries = HashMap<SessionKey, (Arc<Slot>, watch::Sender<()>)>;

#[derive(Default)]
pub(super) struct Registry(Arc<Mutex<Entries>>);
impl Registry {
    fn slot(&self, key: &SessionKey) -> Result<Arc<Slot>, CommandError> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(key)
            .map(|(slot, _)| Arc::clone(slot))
            .ok_or_else(|| refused(UNAVAILABLE))
    }

    pub(super) fn register(
        &self,
        key: SessionKey,
        session: SessionId,
        context: Arc<Prepared>,
        raw_exit: watch::Receiver<bool>,
        from_chat: Option<&SessionKey>,
        child: Arc<dyn tauminus_app::ports::HandoffChild>,
    ) -> bool {
        let (owner, live) = watch::channel(());
        let slot = Arc::new(Slot {
            child,
            context,
            session,
            raw_exit: Mutex::new(raw_exit.clone()),
            view: AsyncMutex::new(View::Raw),
            live,
        });
        let mut entries = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(previous) = from_chat {
            if entries.remove(previous).is_none() {
                return false;
            }
        } else if entries.len() >= 64 {
            return false;
        }
        entries.insert(key.clone(), (Arc::clone(&slot), owner));
        drop(entries);
        let weak = Arc::downgrade(&self.0);
        tokio::spawn(async move {
            let mut raw_exit = raw_exit;
            let mut live = slot.live.clone();
            tokio::select! {
                _ = live.changed() => return,
                _ = raw_exit.wait_for(|done| *done) => {}
            }
            let view = slot.view.lock().await;
            if matches!(*view, View::Raw)
                && let Some(entries) = weak.upgrade()
            {
                entries
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&key);
            }
        });
        true
    }

    pub(super) fn forget(&self, key: &SessionKey) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }
    pub(super) fn clear(&self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

#[derive(Serialize, Type)]
pub(crate) struct ChatAvailability {
    available: bool,
    reason: Option<String>,
}
#[derive(Serialize, Type)]
pub(crate) struct ChatOpened {
    generation: String,
    conversation: String,
}
#[derive(Serialize, Type, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub(crate) enum EventKind {
    Assistant,
    TurnError,
    Error,
    Closed,
}
#[derive(Serialize, Type)]
pub(crate) struct ChatEvent {
    generation: String,
    kind: EventKind,
    text: String,
}

fn raw_is_current(agents: &AgentsState, key: &SessionKey, slot: &Slot) -> bool {
    !*slot
        .raw_exit
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .borrow()
        && slot.live.has_changed().is_ok()
        && agents.sessions.row(key).is_some_and(|row| {
            row.attached == Some(slot.session)
                && row.launch_mode == Some(AgentMode::Supervised)
                && row.project.as_ref() == Some(&slot.context.project)
        })
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_chat_state(
    key: AgentKeyView,
    agents: State<'_, AgentsState>,
    projects: State<'_, ProjectsState>,
) -> Result<ChatAvailability, CommandError> {
    let key = key.try_into()?;
    let eligible = match agents.chats.slot(&key) {
        Ok(slot)
            if raw_is_current(&agents, &key, &slot) && slot.context.check(&projects).is_ok() =>
        {
            slot.context.supports_chat().await && raw_is_current(&agents, &key, &slot)
        }
        _ => false,
    };
    let available = eligible && evidence::can_confirm_active();
    Ok(ChatAvailability {
        available,
        reason: (!available).then(|| {
            if eligible {
                evidence::UNCONFIRMED.to_owned()
            } else {
                UNAVAILABLE.to_owned()
            }
        }),
    })
}

async fn raw_stopped(slot: &Slot) -> Result<(), CommandError> {
    let mut exit = slot
        .raw_exit
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    tokio::time::timeout(Duration::from_secs(8), exit.wait_for(|done| *done))
        .await
        .ok()
        .and_then(Result::ok)
        .map(|_| ())
        .ok_or_else(|| refused("The raw CLI process has not confirmed its exit."))
}

pub(crate) trait ChatTrust: Send + Sync + 'static {
    fn confirm(&self, folder: String) -> BoxFuture<'_, bool>;
}

pub(crate) struct NativeChatTrust<R: Runtime>(pub(crate) AppHandle<R>);

impl<R: Runtime> ChatTrust for NativeChatTrust<R> {
    fn confirm(&self, folder: String) -> BoxFuture<'_, bool> {
        let app = self.0.clone();
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
        app.dialog().message(format!("Trust the project folder {folder} for this chat? Claude Code skips its workspace trust prompt in chat mode. Chat has no tools. Opening chat stops the raw CLI."))
            .title("Open Claude Code chat?").kind(MessageDialogKind::Warning).buttons(MessageDialogButtons::OkCancelCustom("Open chat".into(),"Cancel".into())).blocking_show()
    }).await.unwrap_or(false)
        })
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_chat_open(
    consent: State<'_, Arc<dyn ChatTrust>>,
    key: AgentKeyView,
    agents: State<'_, AgentsState>,
    sessions: State<'_, Arc<SessionManager>>,
    projects: State<'_, ProjectsState>,
    on_event: Channel<ChatEvent>,
) -> Result<ChatOpened, CommandError> {
    let key = key.try_into()?;
    let slot = agents.chats.slot(&key)?;
    let mut view = slot
        .view
        .try_lock()
        .map_err(|_| refused("Another view switch is in progress."))?;
    if !matches!(*view, View::Raw) || !raw_is_current(&agents, &key, &slot) {
        return Err(refused("This raw CLI is no longer active."));
    }
    slot.context.check(&projects)?;
    if !slot.context.supports_chat().await {
        return Err(refused(
            "This Claude Code executable does not support the required structured-chat options.",
        ));
    }
    if !evidence::can_confirm_active() {
        return Err(refused(evidence::UNCONFIRMED));
    }
    let folder = slot
        .context
        .folder
        .display()
        .to_string()
        .escape_debug()
        .to_string();
    let agreed = consent.confirm(folder).await;
    if !agreed {
        return Err(CommandError::new(
            ErrorCode::Cancelled,
            "Chat was not opened.",
        ));
    }
    slot.context.check(&projects)?;
    if !raw_is_current(&agents, &key, &slot) {
        return Err(refused("This raw CLI is no longer active."));
    }
    let generation = tauminus_agents::runtime::plain_launch_token()
        .map_err(AgentError::Runtime)?
        .to_string();
    let handoff = Arc::clone(&slot);
    let conversation = tauri::async_runtime::spawn_blocking(move || {
        let mut active = None;
        let ended = handoff.child.end_if(&mut |pid| {
            active = evidence::conversation(pid, &handoff.context);
            active.is_some() && handoff.live.has_changed().is_ok()
        });
        ended.then_some(active).flatten()
    })
    .await
    .ok()
    .flatten()
    .ok_or_else(|| {
        refused("The raw CLI could not confirm its current saved conversation. It remains open.")
    })?;
    // The verified native process has been signalled. Its natural exit can beat removal here.
    let _ = sessions.close(slot.session);
    *view = View::Chat {
        generation: generation.clone(),
        conversation: conversation.clone(),
        peer: None,
    };
    let started = async {
        raw_stopped(&slot).await?;
        slot.context.check(&projects)?;
        if slot.live.has_changed().is_err() {
            return Err(refused("The chat was closed."));
        }
        let channel = on_event.clone();
        Peer::start(
            &slot.context,
            &conversation,
            generation.clone(),
            slot.live.clone(),
            move |event| channel.send(event).is_ok(),
        )
        .map_err(refused)
    }
    .await;
    match started {
        Ok(peer) => {
            *view = View::Chat {
                conversation: conversation.clone(),
                generation: generation.clone(),
                peer: Some(peer),
            }
        }
        Err(error) => {
            let _ = on_event.send(ChatEvent {
                generation: generation.clone(),
                kind: EventKind::Error,
                text: error.message,
            });
        }
    }
    Ok(ChatOpened {
        generation,
        conversation,
    })
}

fn current<'a>(view: &'a mut View, generation: &str) -> Result<&'a mut Option<Peer>, CommandError> {
    match view {
        View::Chat {
            generation: active,
            peer,
            ..
        } if active == generation => Ok(peer),
        _ => Err(refused("This chat view has been replaced.")),
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_chat_send(
    key: AgentKeyView,
    generation: String,
    text: String,
    agents: State<'_, AgentsState>,
    projects: State<'_, ProjectsState>,
) -> Result<(), CommandError> {
    if !peer::valid_input(&text) {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "This message is empty or exceeds the chat input limit.",
        ));
    }
    let slot = agents.chats.slot(&key.try_into()?)?;
    let mut view = slot.view.lock().await;
    slot.context.check(&projects)?;
    let receipt = current(&mut view, &generation)?
        .as_ref()
        .ok_or_else(|| refused("The chat is closed."))?
        .send(text)
        .map_err(refused)?;
    drop(view);
    receipt
        .await
        .map_err(|_| refused("The chat closed before confirming this message."))?
        .map_err(refused)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_chat_close(
    key: AgentKeyView,
    generation: String,
    agents: State<'_, AgentsState>,
) -> Result<(), CommandError> {
    let key = key.try_into()?;
    let Ok(slot) = agents.chats.slot(&key) else {
        return Ok(());
    };
    let mut view = slot.view.lock().await;
    let Ok(peer) = current(&mut view, &generation) else {
        return Ok(());
    };
    if let Some(peer) = peer {
        peer.stop().await.map_err(refused)?;
    }
    agents.chats.forget(&key);
    Ok(())
}

#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects the desktop services and terminal channels"
)]
pub(crate) async fn agent_chat_resume_raw(
    key: AgentKeyView,
    generation: String,
    size: GridSize,
    on_output: Channel<OutputChunk>,
    on_exit: Channel<SessionExit>,
    agents: State<'_, AgentsState>,
    sessions: State<'_, Arc<SessionManager>>,
    shells: State<'_, LocalShells>,
    projects: State<'_, ProjectsState>,
) -> Result<PlainAgentOpened, CommandError> {
    let key = key.try_into()?;
    let slot = agents.chats.slot(&key)?;
    let mut view = slot.view.lock().await;
    let View::Chat {
        generation: active,
        conversation,
        peer,
    } = &mut *view
    else {
        return Err(refused("This chat view has been replaced."));
    };
    if active != &generation {
        return Err(refused("This chat view has been replaced."));
    }
    let conversation = conversation.clone();
    slot.context.check(&projects)?;
    let size = TerminalSize::try_from(size)?;
    let token = tauminus_agents::runtime::plain_launch_token().map_err(AgentError::Runtime)?;
    let (new_key, agent_slot) = agents.sessions.reserve_plain(&HostRef::Local, &token)?;
    let session_slot = sessions.reserve()?;
    raw_stopped(&slot).await?;
    if let Some(peer) = peer {
        peer.stop().await.map_err(refused)?;
    }
    slot.context.check(&projects)?;
    if slot.live.has_changed().is_err() {
        return Err(refused("The chat was closed."));
    }
    let context = &slot.context;
    let request = context.request.clone();
    let id = AgentRef::parse(&conversation)
        .map_err(|_| refused("The conversation reference is invalid."))?;
    let process = LocalShell {
        program: Some(context.program().to_string_lossy().into_owned()),
        args: vec![
            "--permission-mode".into(),
            "default".into(),
            "--resume".into(),
            conversation,
        ],
        cwd: Some(context.directory()),
        env: vec![
            ("TAUMINUS_AGENT".into(), token.to_string()),
            ("SSH_AUTH_SOCK".into(), String::new()),
            ("SSH_AGENT_PID".into(), String::new()),
        ],
    };
    let shells = shells.inner().clone();
    let stream = tauri::async_runtime::spawn_blocking(move || shells.launch_agent(&process, size))
        .await
        .map_err(|_| refused("The raw CLI could not start."))??;
    if slot.live.has_changed().is_err() {
        return Err(refused("The chat was closed."));
    }
    // If enrolment fails after the child starts, the next attempt must wait
    // for this child's receipt, even when the previous raw process is long gone.
    let Some(reaped) = stream.terminator.child_reaped() else {
        agents.chats.forget(&key);
        return Err(refused("The resumed process cannot confirm its exit."));
    };
    *slot.raw_exit.lock().unwrap_or_else(PoisonError::into_inner) = reaped;
    Foreground {
        session_slot,
        agent_slot,
        request,
        key: new_key,
        token,
        conversation: Some(id),
        launch_mode: Some(AgentMode::Supervised),
        size,
        prepared: Some(Arc::clone(context)),
        from_chat: Some(key),
    }
    .attach(
        &agents,
        &sessions,
        stream,
        SessionMeta::local(),
        crate::ipc::ChannelSink {
            output: on_output,
            exit: on_exit,
        },
    )
}
