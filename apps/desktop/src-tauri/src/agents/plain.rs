// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Write as _;
use std::sync::Arc;

use serde::Serialize;
use specta::Type;
use tauminus_agents::{LaunchError, LaunchPlan, LaunchRequest, Launcher};
use tauminus_app::agents::{AgentError, StartRequest};
use tauminus_app::ports::Terminator;
use tauminus_app::{LocalShells, PlainStaging, SessionManager};
use tauminus_domain::agent_launch::{AgentCli, AgentMode};
use tauminus_domain::{HostRef, LocalShell, OsFamily, SessionKind, SessionMeta, TerminalSize};
use tauri::ipc::Channel;
use tauri::{Manager as _, State};

use super::{AgentKeyView, AgentStartView, AgentsState, PreflightInventory};
use crate::ipc::{
    ChannelSink, CommandError, ErrorCode, GridSize, OutputChunk, SessionExit, SessionHandle,
};

mod windows;

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlainAgentOpened {
    pub(super) session: SessionHandle,
    key: AgentKeyView,
    conversation: Option<String>,
}

/// What starts the agent: a local process with the pipe its script takes a
/// stop on, if any, or the exec request of a saved host with the launch data
/// it reads, when that goes first.
enum Start {
    Local(LocalShell, Option<String>),
    Remote(String, Option<PlainStaging>),
}

fn launch_error(error: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::LaunchFailed, error.to_string())
}

fn posix_literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// The exec request of a POSIX host, which carries the whole launch.
fn posix_command(plan: &LaunchPlan, folder: Option<&str>) -> String {
    let mut script = String::new();
    if let Some(folder) = folder {
        writeln!(script, "cd -- {} || exit 1", posix_literal(folder)).expect("String");
    }
    script.push_str("exec env --");
    for (name, value) in &plan.env {
        write!(script, " {}", posix_literal(&format!("{name}={value}"))).expect("String");
    }
    for arg in &plan.argv {
        write!(script, " {}", posix_literal(arg)).expect("String");
    }
    let mut bytes = String::new();
    for byte in script.bytes() {
        write!(bytes, "\\0{byte:03o}").expect("String");
    }
    format!("sh -c 'eval \"$(printf %b \"$1\")\"' sh '{bytes}'")
}

/// What starts `plan` on `host`, with every size limit checked. O(n) in the
/// plan.
fn start_of(
    plan: LaunchPlan,
    host: &HostRef,
    family: OsFamily,
    folder: Option<&str>,
) -> Result<Start, CommandError> {
    let HostRef::Local = host else {
        return Ok(if family == OsFamily::Windows {
            let (command, staging) =
                windows::remote_launch(&plan, folder, &windows::launch_pipe())?;
            Start::Remote(command, Some(staging))
        } else {
            Start::Remote(posix_command(&plan, folder), None)
        });
    };
    let mut env: Vec<_> = plan
        .env
        .iter()
        .map(|(name, value)| ((*name).to_owned(), value.clone()))
        .collect();
    env.push(("SSH_AUTH_SOCK".into(), String::new()));
    env.push(("SSH_AGENT_PID".into(), String::new()));
    let mut stop = None;
    let mut argv = if family == OsFamily::Windows {
        // The words travel in the environment, so the command line holds
        // only the fixed script whatever their size.
        env.extend(windows::local_env(&plan, folder)?);
        let (pipe, variable) = windows::local_stop();
        env.push(variable);
        stop = Some(pipe);
        vec![
            "powershell.exe".into(),
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-EncodedCommand".into(),
            windows::local_command(),
        ]
        .into_iter()
    } else {
        plan.argv.into_iter()
    };
    Ok(Start::Local(
        LocalShell {
            program: argv.next(),
            args: argv.collect(),
            cwd: folder.map(Into::into),
            env,
            integration: false,
        },
        stop,
    ))
}

impl Start {
    async fn open(
        self,
        shells: &LocalShells,
        preflight: &crate::preflight::PreflightState,
        host: &HostRef,
        link: Option<&tauminus_app::ports::AgentLink>,
        checkout: Option<tauminus_app::ports::TaskAgentPin>,
        size: TerminalSize,
    ) -> Result<(tauminus_app::ports::TerminalStream, SessionMeta), CommandError> {
        if link.is_some_and(tauminus_app::ports::AgentLink::retired) {
            return Err(launch_error("the saved host link was removed"));
        }
        Ok(match self {
            Self::Local(process, stop) => {
                let local = shells.clone();
                let mut stream = tauri::async_runtime::spawn_blocking(move || {
                    #[cfg(windows)]
                    let (process, admission) = if let Some(pin) = checkout {
                        let mut process = process;
                        let folder = process
                            .cwd
                            .as_deref()
                            .ok_or_else(|| launch_error("Missing task folder."))?;
                        let (cwd, guards) = tauminus_pty::hold_task_agent_directory(folder, &pin)
                            .map_err(launch_error)?;
                        process.cwd = Some(cwd);
                        let receipt = windows::task_start_receipt(&mut process, &pin)?;
                        (process, Some((guards, receipt, pin)))
                    } else {
                        (process, None)
                    };
                    #[cfg(not(windows))]
                    let _ = checkout;
                    let stream = local
                        .launch_agent(&process, size)
                        .map_err(CommandError::from)?;
                    #[cfg(windows)]
                    if let Some((_guards, receipt, pin)) = admission {
                        return tauri::async_runtime::block_on(windows::confirm_task_start(
                            receipt, stream, &pin,
                        ));
                    }
                    Ok::<_, CommandError>(stream)
                })
                .await
                .map_err(launch_error)??;
                if let Some(pipe) = stop {
                    stream.terminator = Box::new(windows::StopFirst::new(pipe, stream.terminator));
                }
                (stream, SessionMeta::local())
            }
            Self::Remote(command, staging) => {
                let access = preflight
                    .1
                    .as_ref()
                    .ok_or_else(|| launch_error("saved host access is unavailable"))?;
                let stream = access
                    .open_plain_agent(host, link, size, &command, staging.as_ref())
                    .await
                    .map_err(AgentError::Runtime)?;
                (stream, SessionMeta::of(SessionKind::Ssh))
            }
        })
    }
}

/// Opens a foreground agent on its own PTY. Its process belongs to this
/// stream; no detached terminal or persistent runtime identity is created.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Tauri injects separate services and terminal channels, and the open checks each before the launch"
)]
pub(crate) async fn agent_open_plain<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    agents: State<'_, AgentsState>,
    sessions: State<'_, Arc<SessionManager>>,
    preflight: State<'_, crate::preflight::PreflightState>,
    hosts: State<'_, crate::hosts::Hosts>,
    links: State<'_, Arc<crate::host_links::SavedLinks>>,
    request: AgentStartView,
    size: GridSize,
    on_output: Channel<OutputChunk>,
    on_exit: Channel<SessionExit>,
) -> Result<PlainAgentOpened, CommandError> {
    let shells = app.state::<LocalShells>();
    let selection = request.task_checkout.clone();
    let mut request: StartRequest = request.try_into()?;
    if request.orchestration.is_some() {
        return Err(CommandError::new(
            ErrorCode::NotAllowed,
            "Orchestration requires a tmux session that can confirm the parent process and checkout.",
        ));
    }
    let host = request.host.clone();
    let mut link = super::launch_link(&hosts, &links, &host).await?;
    let size = TerminalSize::try_from(size)?;
    request.mode = super::resolved_host_mode(agents.state_store.as_ref(), &host).await;
    let (preflight_book, folders) = preflight
        .0
        .as_ref()
        .ok_or_else(|| launch_error("host inventory is unavailable"))?;
    let family = folders.family_live(&host).await.map_err(launch_error)?;
    if let Some(folder) = &request.folder {
        tauminus_domain::HostPath::parse(family, folder).map_err(launch_error)?;
    }
    let token = tauminus_agents::runtime::plain_launch_token().map_err(AgentError::Runtime)?;
    let (key, agent_slot) = agents.sessions.reserve_plain(&host, &token)?;
    let conversation = tauminus_agents::runtime::plain_conversation(request.cli, &request.args)
        .map_err(launch_error)?;
    let plan = Launcher::new(Arc::new(PreflightInventory(Arc::clone(preflight_book))))
        .with_helper(Arc::clone(&agents.sources.helper))
        .plan(
            &host,
            match &host {
                HostRef::Saved(id) => id.as_str(),
                HostRef::Local => "This computer",
            },
            &LaunchRequest {
                cli: request.cli,
                mode: request.mode,
                args: request.args.clone(),
                agent: token.clone(),
                session: None,
                hook: None,
                family,
                executable: request.executable.clone(),
                conversation: conversation.new_id(),
            },
        )
        .await
        .map_err(|error| {
            if host == HostRef::Local
                && family == OsFamily::Windows
                && request.cli == AgentCli::Codex
                && request.mode == AgentMode::Supervised
                && matches!(
                    error,
                    LaunchError::UnsupportedCodexApproval(_) | LaunchError::NotPosixSupervisedCodex
                )
            {
                CommandError::new(ErrorCode::UnsupportedCodexApproval, error.to_string())
            } else {
                launch_error(error)
            }
        })?;
    // Every size limit is checked before a session slot is taken.
    let launch_mode = plan.mode;
    let selected = if let Some(selection) = selection {
        Some(
            selection
                .agent_target(&app.state::<crate::projects::ProjectsState>(), &request)
                .await?,
        )
    } else {
        None
    };
    let pin = selected.as_ref().map(|(_, pin)| pin.clone());
    if let Some(link) = &mut link {
        link.1.clone_from(&pin);
    }
    let mut plan = plan;
    if let Some(pin) = &pin
        && family == OsFamily::Posix
    {
        plan.argv = pin.posix_argv(&plan.argv);
    }
    if pin.is_some() && family == OsFamily::Windows && host != HostRef::Local {
        return Err(launch_error("Remote Windows task agents are unavailable."));
    }
    // Local command planning uses the selected folder to classify network batch
    // launchers. The wrapper inherits the cwd opened under the registration handles.
    let mut launch = start_of(plan, &host, family, request.folder.as_deref())?;
    let conversation = conversation.reference();
    let prepared = match &launch {
        Start::Local(process, None) if pin.is_none() => {
            super::chat::Prepared::capture(&request, process, conversation.as_ref())
        }
        _ => None,
    };
    let proof = match (&mut launch, &prepared, &conversation) {
        (Start::Local(raw, None), Some(context), Some(id)) => {
            super::chat::RawProof::install(raw, context, id, size)
        }
        _ => None,
    };
    let session_slot = sessions.reserve()?;
    let (stream, meta) = launch
        .open(&shells, &preflight, &host, link.as_ref(), pin, size)
        .await?;
    drop(selected);
    Foreground {
        session_slot,
        agent_slot,
        request,
        key,
        token,
        conversation,
        launch_mode,
        size,
        prepared,
        from_chat: None,
        proof,
    }
    .attach(
        &agents,
        &sessions,
        stream,
        meta,
        ChannelSink {
            output: on_output,
            exit: on_exit,
        },
    )
}

pub(super) struct Foreground {
    pub(super) session_slot: tauminus_app::SessionSlot,
    pub(super) agent_slot: tauminus_app::agents::AttachSlot,
    pub(super) request: StartRequest,
    pub(super) key: tauminus_domain::SessionKey,
    pub(super) token: tauminus_domain::agent_launch::LaunchToken,
    pub(super) conversation: Option<tauminus_domain::AgentRef>,
    pub(super) launch_mode: Option<tauminus_domain::agent_launch::AgentMode>,
    pub(super) size: TerminalSize,
    pub(super) prepared: Option<Arc<super::chat::Prepared>>,
    pub(super) from_chat: Option<tauminus_domain::SessionKey>,
    pub(super) proof: Option<Arc<super::chat::RawProof>>,
}

impl Foreground {
    pub(super) fn attach(
        self,
        agents: &AgentsState,
        sessions: &SessionManager,
        stream: tauminus_app::ports::TerminalStream,
        mut meta: SessionMeta,
        sink: ChannelSink,
    ) -> Result<PlainAgentOpened, CommandError> {
        let Self {
            session_slot,
            agent_slot,
            request,
            key,
            token,
            conversation,
            launch_mode,
            size,
            prepared,
            from_chat,
            proof,
        } = self;
        let terminator = prepared.as_ref().map(|_| stream.terminator.as_ref());
        let reaped = terminator.and_then(Terminator::child_reaped);
        let child = terminator.and_then(Terminator::handoff_child);
        // Enrollment records a candidate; the stopped child must match both held
        // descriptors at the destructive handoff. Do not permanently exclude a
        // process if an early /proc observation races the startup/exit transition.
        meta.agent = true;
        let (sink, handle) = agents.sessions.sink(sink);
        let session = sessions.attach_with_chat_input(
            session_slot,
            stream,
            sink,
            meta,
            proof.as_ref().map(|p| p.input()).or_else(|| {
                // Keep notes fenced even if a resumed CLI could not install Stop.
                from_chat.as_ref().map(|_| Arc::default())
            }),
        );
        handle.set(session).expect("new stream handle");
        let opened = PlainAgentOpened {
            session: SessionHandle::try_from(session)?,
            key: (&key).into(),
            conversation: conversation.as_ref().map(|id| id.as_str().to_owned()),
        };
        if let Err(error) =
            agents
                .sessions
                .record_plain(request, key.clone(), token, conversation, launch_mode)
        {
            let _ = sessions.close(session);
            return Err(error.into());
        }
        if let Err(error) = agents.sessions.stream_started_replaying(
            agent_slot,
            session,
            &handle,
            &*agents.screens,
            size,
            None,
        ) {
            // The PTY opened and has delivered its exit (or lost link) before
            // enrolment finished. The caller needs its identity to apply that
            // event, even when the agent row has already left the list.
            if matches!(error, AgentError::NotFound) && handle.has_ended() {
                if let Some(previous) = &from_chat {
                    agents.chats.forget(previous);
                }
                return Ok(opened);
            }
            let _ = sessions.close(session);
            let _ = agents.sessions.remove(&key);
            return Err(error.into());
        }
        if let Some(previous) = &from_chat
            && reaped.as_ref().is_some_and(|exit| *exit.borrow())
        {
            agents.chats.forget(previous);
            return Ok(opened);
        }
        let admission = match (prepared, reaped, child, proof) {
            (Some(context), Some(reaped), Some(child), Some(proof)) => agents
                .chats
                .register(
                    key.clone(),
                    from_chat.as_ref(),
                    super::chat::RawSession {
                        session,
                        context,
                        exit: reaped,
                        child,
                        proof,
                    },
                )
                .then_some(())
                .ok_or("The previous chat owner closed before the returned CLI could attach."),
            (Some(_), Some(_), Some(_), None) => from_chat
                .as_ref()
                .filter(|old| agents.chats.release_to_raw(old))
                .map(|_| ())
                .ok_or("The chat owner closed before the returned CLI could attach."),
            (None, _, _, _) => {
                Err("The returned CLI did not match its held executable and project.")
            }
            (_, None, _, _) => Err("The returned CLI could not confirm process exit."),
            (_, _, None, _) => Err("The returned CLI did not provide a native process handle."),
        };
        if from_chat.is_some()
            && let Err(reason) = admission
        {
            let _ = sessions.close(session);
            let _ = agents.sessions.remove(&key);
            return Err(launch_error(reason));
        }
        Ok(opened)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use tauminus_domain::agent_status::Source;

    /// Exercise the foreground IPC command with an inert helper. Its stdout
    /// shows which executable and arguments the local PTY actually received.
    #[test]
    fn the_foreground_command_uses_the_supervised_policy_for_the_host_family() {
        use crate::ipc_tests::{app_with_builder, call};
        use tauminus_agents::LaunchError::{NotPosixSupervisedCodex, UnsupportedCodexApproval};
        use tauminus_app::ports::{BoxFuture, HelperLocator};
        use tauminus_app::preflight::InventoryStore;
        use tauminus_domain::preflight::{
            CheckStatus, Discovery, HostInventory, ProbeResult, SignIn,
        };
        use tauri::Manager as _;
        use tauri::ipc::{CallbackFn, InvokeResponseBody};

        struct Echo;
        impl HelperLocator for Echo {
            fn path<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Option<String>> {
                Box::pin(async move { (*host == HostRef::Local).then(|| "/bin/echo".into()) })
            }
        }
        let (tx, output) = std::sync::mpsc::channel();
        let builder = tauri::test::mock_builder()
            .manage(Arc::new(Echo) as Arc<dyn HelperLocator>)
            .channel_interceptor(move |_, CallbackFn(id), _, body| {
                if let (1, InvokeResponseBody::Raw(bytes)) = (id, body) {
                    tx.send(bytes.clone()).unwrap();
                }
                true
            });
        let (app, _scratch) = app_with_builder("foreground-supervised-codex", |_| {}, builder);
        let db = app.state::<crate::settings::StateDb>();
        let store = tauminus_store::preflight::StateInventory::new(db.store.clone().unwrap());
        let mut inventory = HostInventory {
            probes: vec![ProbeResult {
                group: "codex".into(),
                status: CheckStatus::Found,
                reason: None,
                checked_ms: 1,
                observed_ms: Some(1),
                data: vec![Discovery {
                    name: "codex".into(),
                    path: "/vendor/codex".into(),
                    version: Some("0.174.0".into()),
                    distro_id: None,
                    signed_in: SignIn::Unknown,
                    login: false,
                    args: vec![],
                    observed_ms: Some(1),
                }],
            }],
            ..HostInventory::default()
        };
        let open = |args: &[&str]| {
            let input = serde_json::json!({
                "request": {"hostId": null, "cli": "codex", "args": args},
                "size": {"cols": 80, "rows": 24},
                "onOutput": "__CHANNEL__:1", "onExit": "__CHANNEL__:2"
            });
            call(&app, "agent_open_plain", input)
        };
        if cfg!(windows) {
            // Exhaust the slots required by PTY open. Planning must refuse first.
            let sessions = app.state::<Arc<SessionManager>>();
            let slots: Vec<_> = std::iter::from_fn(|| sessions.reserve().ok()).collect();
            assert!(!slots.is_empty());
            let resume: &[&str] = &["resume", "00112233-4455-4677-8899-aabbccddeeff"];

            // Missing inventory is still an ordinary launch failure.
            assert_eq!(open(resume).unwrap_err()["code"], "launch_failed");

            inventory.probes[0].data[0].path = r"C:\Tools\codex.exe".into();
            let unverified = "0.177.4";
            for (stamp, version, reason) in [
                (1, "0.174.0", NotPosixSupervisedCodex),
                (2, unverified, UnsupportedCodexApproval(unverified.into())),
            ] {
                inventory.probes[0].data[0].version = Some(version.into());
                tauri::async_runtime::block_on(store.put(&HostRef::Local, &inventory, stamp))
                    .unwrap();
                for argv in [resume, &[]] {
                    let refused = open(argv).unwrap_err();
                    assert_eq!(refused["code"], "unsupported_codex_approval", "{refused}");
                    assert_eq!(refused["message"], reason.to_string(), "{version} {argv:?}");
                    assert_eq!(sessions.open_count(), 0);
                    assert!(app.state::<AgentsState>().sessions.rows().is_empty());
                    assert!(output.try_recv().is_err());
                }
            }
            return;
        }
        tauri::async_runtime::block_on(store.put(&HostRef::Local, &inventory, 1)).unwrap();
        open(&["resume", "--last"]).unwrap();
        let mut bytes = Vec::new();
        while !bytes.contains(&b'\n') {
            bytes.extend(
                output
                    .recv_timeout(std::time::Duration::from_secs(5))
                    .unwrap(),
            );
        }
        assert_eq!(
            String::from_utf8(bytes).unwrap().trim(),
            "codex-supervised --codex /vendor/codex -- resume --last"
        );
    }

    #[tokio::test]
    #[cfg_attr(
        windows,
        ignore = "requires a POSIX shell for the saved host exec request"
    )]
    async fn a_saved_posix_foreground_launch_runs_the_verified_codex_helper() {
        let found = tauminus_app::ports::FoundAgent {
            executable: "/vendor/codex".into(),
            version: Some("0.174.0".into()),
        };
        let request = LaunchRequest {
            cli: AgentCli::Codex,
            mode: AgentMode::Supervised,
            args: vec!["resume".into(), "--last".into()],
            agent: tauminus_domain::agent_launch::LaunchToken::from_bytes([1; 16]),
            session: None,
            hook: None,
            family: OsFamily::Posix,
            executable: None,
            conversation: None,
        };
        let host = HostRef::Saved(tauminus_domain::HostId::parse("web").unwrap());
        let plan =
            tauminus_agents::launch::plan_supervised_codex(&found, &request, "/bin/echo").unwrap();
        let Start::Remote(command, None) =
            start_of(plan, &host, OsFamily::Posix, Some("/")).unwrap()
        else {
            panic!("expected a POSIX SSH exec request")
        };
        let terminal = tokio::process::Command::new(
            std::env::var_os("TAUMINUS_TEST_POSIX_SH").unwrap_or_else(|| "sh".into()),
        )
        .args(["-c", &command])
        .output()
        .await
        .unwrap();
        assert!(terminal.status.success());
        assert_eq!(
            String::from_utf8(terminal.stdout).unwrap().trim(),
            "codex-supervised --codex /vendor/codex -- resume --last"
        );
    }

    /// Exercise the foreground adapter with a child that prints the words it
    /// received, both directly and through the POSIX host exec request.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_foreground_resume_delivers_the_existing_id_with_no_new_session_id() {
        let id = "11111111-1111-4111-8111-111111111111";
        let args = vec!["--resume".to_owned(), id.to_owned()];
        let cli = AgentCli::ClaudeCode;
        let conversation = tauminus_agents::runtime::plain_conversation(cli, &args).unwrap();
        let plan = tauminus_agents::launch::plan(
            "/bin/echo",
            &LaunchRequest {
                cli,
                mode: AgentMode::Supervised,
                args,
                agent: tauminus_domain::agent_launch::LaunchToken::from_bytes([1; 16]),
                session: None,
                hook: None,
                family: OsFamily::Posix,
                executable: None,
                conversation: conversation.new_id(),
            },
        )
        .unwrap();
        let remote = posix_command(&plan, Some("/"));
        let Start::Local(shell, _) =
            start_of(plan, &HostRef::Local, OsFamily::Posix, Some("/")).unwrap()
        else {
            panic!("expected a local process")
        };
        let local = tokio::process::Command::new(shell.program.unwrap())
            .args(shell.args)
            .current_dir(shell.cwd.unwrap())
            .envs(shell.env)
            .output()
            .await
            .unwrap();
        let host = tokio::process::Command::new("sh")
            .args(["-c", &remote])
            .output()
            .await
            .unwrap();
        for child in [local, host] {
            assert!(child.status.success());
            assert_eq!(
                String::from_utf8(child.stdout).unwrap(),
                format!("--permission-mode default --resume {id}\n")
            );
        }
        assert_eq!(conversation.reference().unwrap().as_str(), id);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn plain_remote_argv_and_folder_survive_shell_metacharacters() {
        let arg = "two words ' \" $(echo wrong) ; $x";
        let plan = LaunchPlan {
            cli: AgentCli::Custom,
            mode: None,
            argv: vec!["/usr/bin/printf".into(), "%s".into(), arg.into()],
            env: vec![],
            status: Source::Screen,
        };
        let result = tokio::process::Command::new("sh")
            .args(["-c", &posix_command(&plan, Some("/tmp"))])
            .output()
            .await
            .unwrap();
        assert!(result.status.success());
        assert_eq!(result.stdout, arg.as_bytes());
    }
}
