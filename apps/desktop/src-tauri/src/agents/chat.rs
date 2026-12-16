// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Handoff between a local foreground agent and its structured conversation.
use std::collections::HashMap;
#[cfg(target_os = "linux")]
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use specta::Type;
use tauminus_app::agents::{AgentError, RawTurnGuard, StartRequest};
use tauminus_app::ports::BoxFuture;
use tauminus_app::{LocalShells, SessionManager};
use tauminus_domain::agent_launch::{AgentCli, AgentMode};
use tauminus_domain::{
    AgentRef, HostRef, LocalShell, ProjectId, SessionId, SessionKey, SessionMeta, TerminalSize,
};
use tauri::ipc::Channel;
use tauri::{AppHandle, Runtime, State};
use tokio::sync::{Mutex as AsyncMutex, watch};

use super::plain::{Foreground, PlainAgentOpened};
use super::{AgentKeyView, AgentsState};
use crate::ipc::{CommandError, ErrorCode, GridSize, SessionExit, TerminalFrame};
use crate::projects::ProjectsState;

mod delivery;
mod evidence;
#[cfg(target_os = "linux")]
mod opencode;
#[cfg(target_os = "linux")]
mod stop;

pub(super) struct RawProof {
    input: Arc<tauminus_app::ChatInput>,
    /// Claude Code's launch-scoped Stop hook. `OpenCode` verifies its own turn.
    #[cfg(target_os = "linux")]
    stop: Option<stop::Stop>,
    #[cfg(target_os = "linux")]
    baseline: Option<evidence::Baseline>,
}

impl RawProof {
    pub(super) fn install(
        raw: &mut LocalShell,
        context: &Prepared,
        id: Option<&AgentRef>,
        size: TerminalSize,
    ) -> Option<Arc<Self>> {
        #[cfg(target_os = "linux")]
        {
            if context.opencode.is_some() {
                return Some(Arc::new(Self {
                    input: Arc::new(tauminus_app::ChatInput::externally_verified()),
                    stop: None,
                    baseline: None,
                }));
            }
            let id = id?.as_str();
            let baseline = evidence::Baseline::capture(context, id);
            let input = Arc::new(tauminus_app::ChatInput::new(size));
            Some(Arc::new(Self {
                stop: Some(stop::Stop::install(raw, Arc::clone(&input), id.to_owned())?),
                input,
                baseline,
            }))
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (raw, context, id, size);
            None
        }
    }
    fn can_switch(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            (self.stop.is_none() || self.baseline.is_some())
                && !self.input.permanently_unavailable()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    pub(super) fn input(&self) -> Arc<tauminus_app::ChatInput> {
        Arc::clone(&self.input)
    }
}
mod peer;
/// Maximum text in one legal formatted diff-note batch (200 notes, 4096 bytes each).
pub(crate) const MAX_INPUT_BYTES: usize = 2_463_598;
#[cfg(all(test, target_os = "linux"))]
mod tests;
use peer::Peer;

const UNAVAILABLE: &str = "Chat needs a supported local Linux foreground agent started with its default options in this project.";
const INPUT_REQUIREMENT: &str = "Switching to chat requires completed ordinary prompts, with each reply finished before the next prompt starts. You can continue in the raw CLI.";
const OPENCODE_UNSUPPORTED: &str =
    "This OpenCode executable does not advertise ACP and exact session resume.";

fn refused(reason: &'static str) -> CommandError {
    CommandError::new(ErrorCode::NotAllowed, reason)
}

pub(super) struct Prepared {
    #[cfg(target_os = "linux")]
    config: Option<evidence::Config>,
    #[cfg(target_os = "linux")]
    history: Mutex<Option<evidence::Index>>,
    #[cfg(target_os = "linux")]
    opencode: Option<opencode::Bridge>,
    request: StartRequest,
    project: ProjectId,
    folder: PathBuf,
    #[cfg(target_os = "linux")]
    program_file: File,
    #[cfg(target_os = "linux")]
    project_directory: File,
    compatible: tokio::sync::OnceCell<()>,
}

impl Prepared {
    #[cfg(target_os = "linux")]
    pub(super) fn capture(
        request: &StartRequest,
        raw: &mut LocalShell,
        id: Option<&AgentRef>,
    ) -> Option<Arc<Self>> {
        use std::os::unix::fs::OpenOptionsExt as _;
        if request.host != HostRef::Local
            || request.mode != AgentMode::Supervised
            || request.executable.is_some()
        {
            return None;
        }
        let (config, opencode) = match request.cli {
            AgentCli::ClaudeCode => {
                let conversation = id?.as_str();
                if !tauminus_agents::launch::is_conversation_uuid(conversation) {
                    return None;
                }
                let selector = match request.args.as_slice() {
                    [] => "--session-id",
                    [flag, id] if flag == "--resume" && id == conversation => "--resume",
                    _ => return None,
                };
                if raw.args != ["--permission-mode", "default", selector, conversation] {
                    return None;
                }
                (Some(evidence::Config::capture(raw)?), None)
            }
            AgentCli::OpenCode
                if raw.args == request.args
                    && (raw.args.is_empty()
                        || matches!(raw.args.as_slice(), [flag, id] if flag == "--session" && opencode::id(id, "ses_"))) =>
            {
                (None, Some(opencode::Bridge::new(raw)?))
            }
            _ => return None,
        };
        let executable = PathBuf::from(raw.program.as_ref()?);
        let folder = raw.cwd.clone()?;
        if !executable.is_absolute() || !folder.is_absolute() {
            return None;
        }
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
        let project = request.project.clone()?;
        if let Some(bridge) = &opencode {
            bridge.attach(raw);
        }
        Some(Arc::new(Self {
            config,
            history: Mutex::default(),
            opencode,
            request: request.clone(),
            project,
            folder,
            program_file,
            project_directory,
            compatible: tokio::sync::OnceCell::new(),
        }))
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn capture(
        _: &StartRequest,
        _: &mut LocalShell,
        _: Option<&AgentRef>,
    ) -> Option<Arc<Self>> {
        None
    }

    fn check(&self, projects: &ProjectsState) -> Result<(), CommandError> {
        #[cfg(target_os = "linux")]
        if self
            .config
            .as_ref()
            .is_some_and(|config| !config.unchanged())
        {
            return Err(refused("The Claude Code configuration directory changed."));
        }
        let current = projects.projects()?.find(&self.project)?;
        if current.host != HostRef::Local || Path::new(current.path.as_str()) != self.folder {
            return Err(refused("The project folder changed."));
        }
        #[cfg(target_os = "linux")]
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

    #[cfg_attr(
        not(target_os = "linux"),
        expect(
            clippy::unused_self,
            reason = "only Linux can capture a prepared executable"
        )
    )]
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

    fn launch_mode(&self) -> Option<AgentMode> {
        (self.request.cli == AgentCli::ClaudeCode).then_some(AgentMode::Supervised)
    }

    fn command(&self) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(self.program());
        command
            .current_dir(self.directory())
            .env_remove("SSH_AUTH_SOCK")
            .env_remove("SSH_AGENT_PID");
        command
    }

    fn resume_shell(&self, conversation: String, token: String) -> LocalShell {
        let args = if self.request.cli == AgentCli::OpenCode {
            vec!["--session".into(), conversation]
        } else {
            vec![
                "--permission-mode".into(),
                "default".into(),
                "--resume".into(),
                conversation,
            ]
        };
        LocalShell {
            program: Some(self.program().to_string_lossy().into_owned()),
            args,
            cwd: Some(self.directory()),
            env: vec![
                ("TAUMINUS_AGENT".into(), token),
                ("SSH_AUTH_SOCK".into(), String::new()),
                ("SSH_AGENT_PID".into(), String::new()),
            ],
            integration: false,
        }
    }

    #[cfg(target_os = "linux")]
    fn attach_resume_bridge(
        &self,
        process: &mut LocalShell,
        chat: Option<&OpenCodeChat>,
    ) -> Result<Option<(&opencode::Bridge, opencode::Turn)>, CommandError> {
        let Some(bridge) = &self.opencode else {
            return Ok(None);
        };
        let chat = chat.ok_or_else(|| refused(opencode::UNCONFIRMED))?;
        bridge.attach(process);
        Ok(Some((bridge, chat.completed.borrow().clone())))
    }

    async fn supports_chat(&self) -> bool {
        self.compatible
            .get_or_try_init(|| async {
                use std::process::Stdio;
                use tokio::io::AsyncReadExt as _;
                let mut command = self.command();
                command
                    .arg("--help")
                    .current_dir(self.directory())
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .env("NO_COLOR", "1")
                    .kill_on_drop(true);
                let Ok(mut child) = command.spawn() else {
                    return Err(());
                };
                let mut stdout = child.stdout.take().expect("piped help").take(65_537);
                let mut stderr = child.stderr.take().expect("piped diagnostics").take(65_537);
                let (mut bytes, mut diagnostics) = (Vec::new(), Vec::new());
                let inspected = tokio::time::timeout(Duration::from_secs(8), async {
                    tokio::try_join!(
                        stdout.read_to_end(&mut bytes),
                        stderr.read_to_end(&mut diagnostics)
                    )?;
                    if bytes.len() > 65_536 || diagnostics.len() > 65_536 {
                        return Ok(false);
                    }
                    Ok::<bool, std::io::Error>(child.wait().await?.success())
                })
                .await;
                if !matches!(inspected, Ok(Ok(true))) {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return Err(());
                }
                if self.request.cli == AgentCli::OpenCode {
                    bytes.push(b'\n');
                    bytes.extend(diagnostics);
                }
                let help = String::from_utf8_lossy(&bytes);
                if self.request.cli == AgentCli::OpenCode {
                    let supported = help
                        .lines()
                        .any(|line| line.split_whitespace().take(2).eq(["opencode", "acp"]))
                        && help.split_whitespace().any(|arg| arg == "--session");
                    return supported.then_some(()).ok_or(());
                }
                let supported = [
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
                });
                supported.then_some(()).ok_or(())
            })
            .await
            .is_ok()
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

enum Verified {
    Claude(String),
    #[cfg(target_os = "linux")]
    OpenCode(Box<peer::acp::Loaded>),
}

#[cfg(target_os = "linux")]
struct OpenCodeChat {
    completed: watch::Receiver<opencode::Turn>,
    events: Channel<ChatEvent>,
}

#[cfg(target_os = "linux")]
impl OpenCodeChat {
    async fn restore(
        &mut self,
        slot: &Slot,
        projects: &ProjectsState,
        generation: &str,
    ) -> Result<Peer, CommandError> {
        raw_stopped(slot).await?;
        slot.check_owner(projects)?;
        let turn = self.completed.borrow().clone();
        let loaded = peer::acp::Loaded::load(&slot.context, &turn)
            .await
            .map_err(refused)?;
        opencode::verify_restore(&slot.context, &turn.session)
            .await
            .map_err(refused)?;
        slot.check_owner(projects)?;
        self.completed = loaded.turn.subscribe();
        let events = self.events.clone();
        events
            .send(ChatEvent::new(
                generation,
                EventKind::Restored,
                String::new(),
            ))
            .map_err(|_| refused("The chat event channel has closed."))?;
        Ok(
            loaded.start(generation.to_owned(), slot.live.clone(), move |event| {
                events.send(event).is_ok()
            }),
        )
    }
}

enum View {
    Raw,
    Chat {
        generation: String,
        conversation: String,
        #[cfg(target_os = "linux")]
        opencode: Option<OpenCodeChat>,
        peer: Option<Peer>,
    },
}

struct Slot {
    #[cfg(test)]
    before_raw_recheck: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    proof: Arc<RawProof>,
    child: Arc<dyn tauminus_app::ports::HandoffChild>,
    context: Arc<Prepared>,
    session: SessionId,
    raw_exit: Mutex<watch::Receiver<bool>>,
    view: AsyncMutex<View>,
    raw_return: AsyncMutex<()>,
    live: watch::Receiver<()>,
}

impl Slot {
    fn raw_live(&self) -> bool {
        !*self
            .raw_exit
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .borrow()
            && self.live.has_changed().is_ok()
    }

    fn registered_turn(&self, conversation: &str) -> Option<u64> {
        let mut epoch = None;
        let verified = self.child.inspect(&mut |pid| {
            epoch = evidence::registered_turn(pid, &self.context, &self.proof, conversation);
            epoch.is_some()
        });
        verified.then_some(epoch).flatten()
    }

    fn check_owner(&self, projects: &ProjectsState) -> Result<(), CommandError> {
        self.context.check(projects)?;
        self.live
            .has_changed()
            .map(|_| ())
            .map_err(|_| refused("The chat was closed."))
    }
}

type Entries = HashMap<SessionKey, (Arc<Slot>, watch::Sender<()>)>;

pub(super) struct RawSession {
    pub(super) session: SessionId,
    pub(super) context: Arc<Prepared>,
    pub(super) exit: watch::Receiver<bool>,
    pub(super) child: Arc<dyn tauminus_app::ports::HandoffChild>,
    pub(super) proof: Arc<RawProof>,
}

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
        from_chat: Option<&SessionKey>,
        raw: RawSession,
    ) -> bool {
        let (owner, live) = watch::channel(());
        let raw_exit = raw.exit;
        let slot = Arc::new(Slot {
            #[cfg(test)]
            before_raw_recheck: Mutex::new(None),
            proof: raw.proof,
            child: raw.child,
            context: raw.context,
            session: raw.session,
            raw_exit: Mutex::new(raw_exit.clone()),
            view: AsyncMutex::new(View::Raw),
            raw_return: AsyncMutex::new(()),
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
                let mut entries = entries.lock().unwrap_or_else(PoisonError::into_inner);
                if entries
                    .get(&key)
                    .is_some_and(|(current, _)| Arc::ptr_eq(current, &slot))
                {
                    entries.remove(&key);
                }
            }
        });
        true
    }

    pub(super) fn release_to_raw(&self, key: &SessionKey) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key)
            .is_some()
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
    retryable: bool,
    reason: Option<String>,
}
#[derive(Serialize, Type)]
pub(crate) struct ChatLine {
    user: bool,
    text: String,
}
#[derive(Serialize, Type)]
pub(crate) struct ChatOpened {
    cli: String,
    history: Option<Vec<ChatLine>>,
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
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "Only Linux emits this shared IPC event")
    )]
    Restored,
}
#[derive(Serialize, Type)]
pub(crate) struct ChatEvent {
    generation: String,
    kind: EventKind,
    text: String,
}

impl ChatEvent {
    fn new(generation: &str, kind: EventKind, text: String) -> Self {
        Self {
            generation: generation.into(),
            kind,
            text,
        }
    }
}

fn raw_is_current(agents: &AgentsState, key: &SessionKey, slot: &Slot) -> bool {
    slot.raw_live()
        && agents.sessions.row(key).is_some_and(|row| {
            row.attached == Some(slot.session)
                && row.launch_cli == Some(slot.context.request.cli)
                && row.launch_mode == slot.context.launch_mode()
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
    let reason = match &agents.chats.slot(&key) {
        Err(_) => Some(UNAVAILABLE),
        Ok(slot) if !raw_is_current(&agents, &key, slot) => {
            Some("The original foreground CLI is no longer attached.")
        }
        Ok(slot) if slot.context.check(&projects).is_err() => {
            Some("The project or agent configuration directory changed.")
        }
        Ok(slot) if !slot.proof.can_switch() => Some(INPUT_REQUIREMENT),
        Ok(slot) if !slot.context.supports_chat().await => {
            Some(if slot.context.request.cli == AgentCli::OpenCode {
                OPENCODE_UNSUPPORTED
            } else {
                "This Claude Code executable did not confirm the required structured input, replay, and safe-mode flags."
            })
        }
        Ok(slot) if !raw_is_current(&agents, &key, slot) => {
            Some("The original foreground CLI exited during capability discovery.")
        }
        #[cfg(target_os = "linux")]
        Ok(slot) if let Some(bridge) = &slot.context.opencode => {
            let active = bridge
                .probe(false)
                .await
                .is_some_and(|p| p.project(&slot.context));
            let current = raw_is_current(&agents, &key, slot);
            return Ok(ChatAvailability {
                available: current && active,
                retryable: current && !active,
                reason: if !current {
                    Some("The original foreground CLI is no longer attached.".into())
                } else if !active {
                    Some(opencode::UNCONFIRMED.into())
                } else {
                    None
                },
            });
        }
        Ok(_) => None,
    };
    Ok(ChatAvailability {
        available: reason.is_none(),
        retryable: false,
        reason: reason.map(str::to_owned),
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
    fn confirm(&self, folder: String, cli: AgentCli) -> BoxFuture<'_, bool>;
}

async fn confirm_project(
    trust: &dyn ChatTrust,
    folder: &Path,
    cli: AgentCli,
) -> Result<(), CommandError> {
    let displayed = folder.display().to_string().escape_debug().to_string();
    if trust.confirm(displayed, cli).await {
        Ok(())
    } else {
        Err(CommandError::new(
            ErrorCode::Cancelled,
            "Chat was not opened.",
        ))
    }
}

pub(crate) struct NativeChatTrust<R: Runtime>(pub(crate) AppHandle<R>);

impl<R: Runtime> ChatTrust for NativeChatTrust<R> {
    fn confirm(&self, folder: String, cli: AgentCli) -> BoxFuture<'_, bool> {
        let app = self.0.clone();
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || {
        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
        let (title, message) = if cli == AgentCli::OpenCode {
            ("Open OpenCode chat?", format!("Open the saved conversation in {folder}? OpenCode loads this project's settings. Opening chat stops the raw CLI. Return to CLI for interactive permissions."))
        } else {
            ("Open Claude Code chat?", format!("Trust the project folder {folder} for this chat? Claude Code skips its workspace trust prompt in chat mode. Chat has no tools. Opening chat stops the raw CLI."))
        };
        app.dialog().message(message)
            .title(title).kind(MessageDialogKind::Warning).buttons(MessageDialogButtons::OkCancelCustom("Open chat".into(),"Cancel".into())).blocking_show()
    }).await.unwrap_or(false)
        })
    }
}

async fn confirm_raw_handoff(
    slot: &Arc<Slot>,
    key: &SessionKey,
    agents: &AgentsState,
    sessions: &SessionManager,
    projects: &ProjectsState,
    consent: &dyn ChatTrust,
) -> Result<(String, Verified), CommandError> {
    const UNVERIFIED: &str = "The raw CLI could not confirm that all submitted prompts and completed replies are saved in its active conversation. You can continue in the raw CLI.";
    slot.context.check(projects)?;
    let claude = slot.context.request.cli == AgentCli::ClaudeCode;
    if !slot.context.supports_chat().await {
        return Err(refused(if claude {
            "This Claude Code executable does not support the required structured-chat options."
        } else {
            OPENCODE_UNSUPPORTED
        }));
    }
    if !slot.proof.can_switch() || (claude && !slot.proof.input.has_submission()) {
        return Err(refused(INPUT_REQUIREMENT));
    }
    #[cfg(target_os = "linux")]
    let initial_route = if let Some(bridge) = &slot.context.opencode {
        Some(
            bridge
                .probe(false)
                .await
                .filter(|p| p.project(&slot.context))
                .ok_or_else(|| refused(opencode::UNCONFIRMED))?,
        )
    } else {
        None
    };
    confirm_project(consent, &slot.context.folder, slot.context.request.cli).await?;
    slot.context.check(projects)?;
    if !raw_is_current(agents, key, slot) {
        return Err(refused("This raw CLI is no longer active."));
    }
    let generation = tauminus_agents::runtime::plain_launch_token()
        .map_err(AgentError::Runtime)?
        .to_string();
    let pending = sessions.chat_pending_writes(slot.session)?;
    let handoff = Arc::clone(slot);
    #[cfg(target_os = "linux")]
    let runtime = tokio::runtime::Handle::current();
    let verified = tauri::async_runtime::spawn_blocking(move || {
        let mut active = Err(UNVERIFIED);
        let ended = handoff.proof.input.end_if(&pending, |prompt, claim| {
            #[cfg(target_os = "linux")]
            if let (Some(bridge), Some(initial_route)) = (&handoff.context.opencode, &initial_route) {
                let Some(proof) = runtime
                    .block_on(bridge.probe(true))
                    .filter(|p| p.turn() == initial_route.turn())
                else {
                    active = Err("The OpenCode conversation changed before the switch. The CLI remains open.");
                    return false;
                };
                return handoff.child.end_if(&mut |pid| {
                    if !proof.held_by(pid, &handoff.context) {
                        return false;
                    }
                    active = runtime
                        .block_on(peer::acp::Loaded::load(&handoff.context, proof.turn()))
                        .map(|peer| Verified::OpenCode(Box::new(peer)));
                    active.is_ok()
                        && proof.held_by(pid, &handoff.context)
                        && handoff.live.has_changed().is_ok()
                        && claim()
                });
            }
            handoff.child.end_if(&mut |pid| {
                active = evidence::conversation(pid, &handoff.context, &handoff.proof, prompt)
                    .map(Verified::Claude)
                    .ok_or(UNVERIFIED);
                active.is_ok() && handoff.live.has_changed().is_ok() && claim()
            })
        });
        if ended {
            active
        } else {
            Err(active.err().unwrap_or(UNVERIFIED))
        }
    })
    .await
    .map_err(|_| refused(UNVERIFIED))?
    .map_err(refused)?;
    Ok((generation, verified))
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
    let (generation, mut verified) = confirm_raw_handoff(
        &slot,
        &key,
        &agents,
        &sessions,
        &projects,
        consent.inner().as_ref(),
    )
    .await?;
    #[cfg(target_os = "linux")]
    let opencode = match &verified {
        Verified::OpenCode(loaded) => Some(OpenCodeChat {
            completed: loaded.turn.subscribe(),
            events: on_event.clone(),
        }),
        Verified::Claude(_) => None,
    };
    let (conversation, history) = match &mut verified {
        Verified::Claude(id) => (id.clone(), None),
        #[cfg(target_os = "linux")]
        Verified::OpenCode(peer) => (
            peer.turn.borrow().session.clone(),
            Some(std::mem::take(&mut peer.history)),
        ),
    };
    // The verified native process has been signalled. Its natural exit can beat removal here.
    let _ = sessions.close(slot.session);
    *view = View::Chat {
        generation: generation.clone(),
        conversation: conversation.clone(),
        #[cfg(target_os = "linux")]
        opencode,
        peer: None,
    };
    let started = async {
        raw_stopped(&slot).await?;
        slot.check_owner(&projects)?;
        let channel = on_event.clone();
        #[cfg(target_os = "linux")]
        if let Verified::OpenCode(loaded) = verified {
            return Ok(
                loaded.start(generation.clone(), slot.live.clone(), move |event| {
                    channel.send(event).is_ok()
                }),
            );
        }
        Peer::start(
            Arc::clone(&slot.context),
            &conversation,
            generation.clone(),
            slot.live.clone(),
            move |event| channel.send(event).is_ok(),
        )
        .map_err(refused)
    }
    .await;
    match started {
        Ok(peer) => *current(&mut view, &generation)? = Some(peer),
        Err(error) => {
            let _ = on_event.send(ChatEvent::new(&generation, EventKind::Error, error.message));
        }
    }
    Ok(ChatOpened {
        cli: slot.context.request.cli.id().to_owned(),
        history,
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

async fn note_request(
    project: &ProjectId,
    conversation: &str,
    mut versions: Vec<crate::diff_notes::DiffNoteVersionSpec>,
    text: &str,
    paths: &crate::Paths,
    db: &crate::settings::StateDb,
) -> Result<delivery::Request, CommandError> {
    let id = peer::batch_id(project, conversation, &mut versions)?;
    let saved = crate::diff_notes::service(db)?
        .list(project.as_str().to_owned())
        .await
        .map_err(|e| crate::diff_notes::state_error_ref(&e))?;
    Ok(delivery::Request {
        directory: paths.local_data_dir.join("chat-note-deliveries"),
        batch: delivery::Batch::new(id, versions, text),
        saved: saved
            .into_iter()
            .map(|note| (note.id, note.revision))
            .collect(),
    })
}

#[derive(serde::Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawNoteTarget {
    key: AgentKeyView,
    session: crate::ipc::SessionHandle,
    project: String,
    conversation: String,
}

fn raw_note_slot(
    agents: &AgentsState,
    sessions: &SessionManager,
    paths: &crate::Paths,
    row: &tauminus_app::agents::AgentRow,
    session: SessionId,
    conversation: &str,
) -> Result<Option<Arc<Slot>>, CommandError> {
    if row.launch_cli != Some(AgentCli::ClaudeCode) || row.key.host != HostRef::Local {
        return Ok(None);
    }
    // An enrolled PTY keeps this requirement across renderer reloads and
    // registry loss. A cold, unenrolled PTY still cannot bypass a saved delivery.
    if !sessions.tracks_chat_input(session)? {
        let directory = paths.local_data_dir.join("chat-note-deliveries");
        let project = row
            .project
            .as_ref()
            .ok_or_else(|| refused("The selected note project changed."))?;
        if !delivery::has_journal(&directory, project, conversation).map_err(refused)? {
            return Ok(None);
        }
    }
    agents.chats.slot(&row.key).map(Some)
}

pub(super) fn raw_write_turn(
    agents: &AgentsState,
    sessions: &SessionManager,
    paths: &crate::Paths,
    session: SessionId,
    conversation: &str,
) -> Result<Option<Arc<RawTurnGuard>>, CommandError> {
    let changed = || refused("The selected raw conversation changed. Reopen Send notes.");
    let row = agents.sessions.attached_row(session).ok_or_else(changed)?;
    if row.attached != Some(session)
        || row
            .conversation
            .as_ref()
            .is_none_or(|id| id.as_str() != conversation)
    {
        return Err(changed());
    }
    let Some(slot) = raw_note_slot(agents, sessions, paths, &row, session, conversation)? else {
        return Ok(None);
    };
    if slot.session != session || !raw_is_current(agents, &row.key, &slot) {
        return Err(changed());
    }
    let epoch = slot.registered_turn(conversation).ok_or_else(changed)?;
    let weak = Arc::downgrade(&slot);
    Ok(Some(Arc::new(RawTurnGuard {
        key: row.key,
        project: slot.context.project.clone(),
        conversation: row.conversation.ok_or_else(changed)?,
        epoch,
        registered_turn: Box::new(move |id| {
            let slot = weak.upgrade()?;
            #[cfg(test)]
            if let Some(change) = slot.before_raw_recheck.lock().unwrap().take() {
                change();
            }
            if !matches!(*slot.view.try_lock().ok()?, View::Raw) {
                return None;
            }
            slot.registered_turn(id).filter(|_| slot.raw_live())
        }),
    })))
}

/// A renderer can restart in Raw without ever having opened the preceding Chat.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects session, project and note services"
)]
pub(crate) async fn agent_chat_raw_note_receipt(
    target: RawNoteTarget,
    text: String,
    note_versions: Vec<crate::diff_notes::DiffNoteVersionSpec>,
    paths: State<'_, crate::Paths>,
    db: State<'_, crate::settings::StateDb>,
    agents: State<'_, AgentsState>,
    sessions: State<'_, Arc<SessionManager>>,
    projects: State<'_, ProjectsState>,
) -> Result<Option<Vec<crate::diff_notes::DiffNoteVersionSpec>>, CommandError> {
    let key = target.key.try_into()?;
    let changed = || refused("The selected raw conversation changed. Reopen Send notes.");
    let check_row = || {
        agents
            .sessions
            .row(&key)
            .filter(|row| {
                row.attached == Some(target.session.into())
                    && row
                        .project
                        .as_ref()
                        .is_some_and(|id| id.as_str() == target.project)
                    && row
                        .conversation
                        .as_ref()
                        .is_some_and(|id| id.as_str() == target.conversation)
            })
            .ok_or_else(changed)
    };
    let row = check_row()?;
    let Some(slot) = raw_note_slot(
        &agents,
        &sessions,
        &paths,
        &row,
        target.session.into(),
        &target.conversation,
    )?
    else {
        return Ok(None);
    };
    let project = row.project.ok_or_else(changed)?;
    let view = slot.view.lock().await;
    let check = || {
        check_row()?;
        slot.context.check(&projects)?;
        if !matches!(*view, View::Raw)
            || !raw_is_current(&agents, &key, &slot)
            || slot.registered_turn(&target.conversation).is_none()
        {
            return Err(changed());
        }
        Ok(())
    };
    check()?;
    let directory = paths.local_data_dir.join("chat-note-deliveries");
    if !delivery::has_journal(&directory, &project, &target.conversation).map_err(refused)? {
        return Ok(None);
    }
    let request = note_request(
        &project,
        &target.conversation,
        note_versions,
        &text,
        &paths,
        &db,
    )
    .await?;
    let context = Arc::clone(&slot.context);
    let conversation = target.conversation.clone();
    let result = tokio::task::spawn_blocking(move || {
        delivery::raw_receipt(&context, &conversation, &request)
    })
    .await
    .map_err(|_| changed())?
    .map_err(refused)?;
    check()?;
    Ok(result)
}

#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects the session, note store and application paths"
)]
pub(crate) async fn agent_chat_send(
    key: AgentKeyView,
    generation: String,
    text: String,
    note_versions: Option<Vec<crate::diff_notes::DiffNoteVersionSpec>>,
    paths: State<'_, crate::Paths>,
    db: State<'_, crate::settings::StateDb>,
    agents: State<'_, AgentsState>,
    projects: State<'_, ProjectsState>,
) -> Result<Option<Vec<crate::diff_notes::DiffNoteVersionSpec>>, CommandError> {
    if !peer::valid_input(&text) {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "This message is empty or exceeds the chat input limit.",
        ));
    }
    let slot = agents.chats.slot(&key.try_into()?)?;
    let mut view = slot.view.lock().await;
    slot.context.check(&projects)?;
    let View::Chat {
        generation: active,
        conversation,
        peer,
        ..
    } = &mut *view
    else {
        return Err(refused("This chat view has been replaced."));
    };
    if active != &generation {
        return Err(refused("This chat view has been replaced."));
    }
    // Only Claude Code keeps a transcript journal. OpenCode notes stay reserved
    // as pending in the note store until the reply confirms them.
    let batch = if let Some(versions) = note_versions
        && slot.context.request.cli == AgentCli::ClaudeCode
    {
        Some(
            note_request(
                &slot.context.project,
                conversation,
                versions,
                &text,
                &paths,
                &db,
            )
            .await?,
        )
    } else {
        None
    };
    let receipt = peer
        .as_ref()
        .ok_or_else(|| refused("The chat is closed."))?
        .send(text, batch)
        .map_err(refused)?;
    drop(view);
    let unconfirmed = |reason: &str| CommandError::new(ErrorCode::Unconfirmed, reason);
    receipt
        .await
        .map_err(|_| unconfirmed("The chat closed before confirming this message."))?
        .map_err(unconfirmed)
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

async fn launch_resumed_raw(
    shells: LocalShells,
    process: LocalShell,
    size: TerminalSize,
    chats: &Registry,
    key: &SessionKey,
    slot: &Slot,
    #[cfg(target_os = "linux")] restore: Option<(&opencode::Bridge, opencode::Turn)>,
) -> Result<tauminus_app::ports::TerminalStream, CommandError> {
    let stream = tauri::async_runtime::spawn_blocking(move || shells.launch_agent(&process, size))
        .await
        .map_err(|_| {
            chats.forget(key);
            refused("The raw CLI launch did not confirm whether a process started.")
        })?
        .inspect_err(|error| {
            // An adapter I/O failure can occur after spawn, before it returns a child receipt.
            if matches!(
                error,
                tauminus_app::SessionError::Launch(tauminus_app::ports::LaunchError::Io(_))
            ) {
                chats.forget(key);
            }
        })?;
    if slot.live.has_changed().is_err() {
        stream.terminator.terminate();
        return Err(refused("The chat was closed."));
    }
    // If enrolment fails after the child starts, the next attempt must wait
    // for this child's receipt, even when the previous raw process is long gone.
    let Some(reaped) = stream.terminator.child_reaped() else {
        stream.terminator.terminate();
        chats.forget(key);
        return Err(refused("The resumed process cannot confirm its exit."));
    };
    *slot.raw_exit.lock().unwrap_or_else(PoisonError::into_inner) = reaped.clone();
    #[cfg(target_os = "linux")]
    let mut stream = stream;
    #[cfg(target_os = "linux")]
    if let Some((bridge, expected)) = restore {
        let Some(child) = stream.terminator.handoff_child() else {
            stream.terminator.terminate();
            return Err(refused(opencode::UNCONFIRMED));
        };
        if !bridge
            .resumed(&slot.context, &expected, child, reaped, &mut stream.events)
            .await
        {
            stream.terminator.terminate();
            return Err(refused(
                "The resumed OpenCode CLI could not confirm the selected conversation and completed turn.",
            ));
        }
    }
    Ok(stream)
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
    on_output: Channel<TerminalFrame>,
    on_exit: Channel<SessionExit>,
    agents: State<'_, AgentsState>,
    sessions: State<'_, Arc<SessionManager>>,
    shells: State<'_, LocalShells>,
    projects: State<'_, ProjectsState>,
) -> Result<PlainAgentOpened, CommandError> {
    let key = key.try_into()?;
    let slot = agents.chats.slot(&key)?;
    let _returning = slot
        .raw_return
        .try_lock()
        .map_err(|_| refused("Another view switch is in progress."))?;
    let mut view = slot.view.lock().await;
    let View::Chat {
        generation: active,
        conversation,
        peer,
        ..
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
    let context = &slot.context;
    let request = context.request.clone();
    let id = AgentRef::parse(&conversation)
        .map_err(|_| refused("The conversation reference is invalid."))?;
    let mut process = context.resume_shell(conversation, token.to_string());
    raw_stopped(&slot).await?;
    let finished = peer.as_ref().map(Peer::stop_for_raw);
    drop(view);
    if let Some(finished) = finished {
        finished.await.map_err(refused)?;
    }
    // Close can interrupt the turn above. Serialize the actual launch with its retirement.
    let mut view = slot.view.lock().await;
    let View::Chat {
        generation: active,
        #[cfg(target_os = "linux")]
        opencode,
        peer,
        ..
    } = &mut *view
    else {
        return Err(refused("This chat view has been replaced."));
    };
    if active != &generation {
        return Err(refused("This chat view has been replaced."));
    }
    slot.check_owner(&projects)?;
    // The finished peer has published its last completed turn.
    #[cfg(target_os = "linux")]
    let restore = context.attach_resume_bridge(&mut process, opencode.as_ref())?;
    *peer = None;
    #[cfg_attr(
        not(target_os = "linux"),
        expect(unused_mut, reason = "Only OpenCode restores Chat")
    )]
    let mut result = async {
        let proof = RawProof::install(&mut process, context, Some(&id), size);
        let stream = launch_resumed_raw(
            shells.inner().clone(),
            process,
            size,
            &agents.chats,
            &key,
            &slot,
            #[cfg(target_os = "linux")]
            restore,
        )
        .await?;
        Foreground {
            session_slot,
            agent_slot,
            request,
            key: new_key,
            token,
            conversation: Some(id),
            launch_mode: context.launch_mode(),
            size,
            prepared: Some(Arc::clone(context)),
            proof,
            from_chat: Some(key),
        }
        .attach(
            &agents,
            &sessions,
            stream,
            SessionMeta::local(),
            crate::ipc::ChannelSink::new(on_output, on_exit),
        )
    }
    .await;
    #[cfg(target_os = "linux")]
    if let (Err(error), Some(chat)) = (&mut result, opencode) {
        restore_chat(chat, &slot, &projects, &generation, peer, error).await;
    }
    result
}

/// A failed resume returns a live `OpenCode` conversation to Chat when it can.
#[cfg(target_os = "linux")]
async fn restore_chat(
    chat: &mut OpenCodeChat,
    slot: &Slot,
    projects: &ProjectsState,
    generation: &str,
    peer: &mut Option<Peer>,
    error: &mut CommandError,
) {
    if slot.live.has_changed().is_err() {
        return;
    }
    match chat.restore(slot, projects, generation).await {
        Ok(restored) => *peer = Some(restored),
        Err(failed) => {
            error.message.push_str(" Chat could not be restored. ");
            error.message.push_str(&failed.message);
        }
    }
}
