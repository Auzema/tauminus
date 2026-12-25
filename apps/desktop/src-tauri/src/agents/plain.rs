// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Write as _;
use std::sync::Arc;

use serde::Serialize;
use specta::Type;
use tauminus_agents::{LaunchPlan, LaunchRequest, Launcher};
use tauminus_app::agents::{AgentError, StartRequest};
use tauminus_app::held_host::{HostAgent, HostShells};
use tauminus_app::ports::{HeldAgent, HeldNote};
use tauminus_app::{KeptAgent, LocalShells, PlainStaging, SessionManager};
use tauminus_domain::agent_launch::AgentMode;
use tauminus_domain::{
    HostRef, LocalShell, OsFamily, SessionId, SessionKind, SessionMeta, TerminalSize,
};
use tauri::ipc::Channel;
use tauri::{Manager as _, State};

use super::{AgentKeyView, AgentStartView, AgentsState, PreflightInventory};
use crate::ipc::{
    ChannelSink, CommandError, ErrorCode, GridSize, SessionExit, SessionHandle, TerminalFrame,
};

mod windows;

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlainAgentOpened {
    session: SessionHandle,
    key: AgentKeyView,
    conversation: Option<String>,
}

/// What starts the agent: a local process with the pipe its script takes a
/// stop on, if any, or the exec request of a saved host with the launch data
/// it reads, when that goes first, and the same launch for a holder there.
enum Start {
    Local(LocalShell, Option<String>),
    Remote(String, Option<PlainStaging>, Option<HostAgent>),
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

/// What starts `plan` on `host`, with every size limit checked. `direct`
/// starts a native program on This computer itself, with no script in
/// between, so it is loaded once the start returns (#1144). O(n) in the plan.
fn start_of(
    plan: LaunchPlan,
    host: &HostRef,
    family: OsFamily,
    folder: Option<&str>,
    direct: bool,
) -> Result<Start, CommandError> {
    let HostRef::Local = host else {
        return Ok(if family == OsFamily::Windows {
            let (command, staging) =
                windows::remote_launch(&plan, folder, &windows::launch_pipe())?;
            Start::Remote(command, Some(staging), None)
        } else {
            let command = posix_command(&plan, folder);
            let env = plan.env.into_iter();
            let agent = HostAgent {
                argv: plan.argv,
                env: env.map(|(name, value)| (name.to_owned(), value)).collect(),
                folder: folder.map(ToOwned::to_owned),
            };
            Start::Remote(command, None, Some(agent))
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
    let mut argv = if family == OsFamily::Windows && direct {
        // As the script sets it: cmd.exe, when the agent runs it, does not
        // look for a program in the project folder first.
        env.push(("NoDefaultCurrentDirectoryInExePath".into(), "1".into()));
        plan.argv.into_iter()
    } else if family == OsFamily::Windows {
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
            typed: false,
        },
        stop,
    ))
}

/// The refusal of a YOLO launch whose grant no longer holds.
fn unverified_elevation() -> CommandError {
    CommandError::new(
        ErrorCode::AgentPolicyRejected,
        tauminus_agents::LaunchError::UnverifiedElevation.to_string(),
    )
}

impl Start {
    #[expect(
        clippy::too_many_arguments,
        reason = "the open takes each check of the launch it starts"
    )]
    async fn open(
        self,
        shells: &LocalShells,
        hosts: Option<&HostShells>,
        preflight: &crate::preflight::PreflightState,
        host: &HostRef,
        link: Option<&tauminus_app::ports::AgentLink>,
        checkout: Option<tauminus_app::ports::TaskAgentPin>,
        yolo: Option<super::policy::Pinned>,
        size: TerminalSize,
        (id, note): (SessionId, HeldNote),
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
                    // The files the YOLO grant bound, read once more on this
                    // thread right before the spawn: one replaced or
                    // rewritten since the launch check refuses it (#1136).
                    // They stay open until the program has loaded, and on
                    // Windows nothing can swap them meanwhile (#1144).
                    let held = match &yolo {
                        Some(pinned) => {
                            Some(pinned.program().hold().ok_or_else(unverified_elevation)?)
                        }
                        None => None,
                    };
                    let stream = local
                        .launch_agent(id, &process, size, &note)
                        .map_err(CommandError::from)?;
                    #[cfg(windows)]
                    let mut stream = if let Some((_guards, receipt, pin)) = admission {
                        // The wrapper answers once it has started the program.
                        tauri::async_runtime::block_on(windows::confirm_task_start(
                            receipt, stream, &pin,
                        ))?
                    } else {
                        stream
                    };
                    // An interpreter opens its script at a time nobody tells:
                    // the files stay held until the session ends.
                    #[cfg(windows)]
                    if let Some(files) = held
                        && yolo.is_some_and(|pinned| pinned.program().is_script())
                    {
                        stream.terminator =
                            Box::new(windows::Holding::new(files, stream.terminator));
                    }
                    #[cfg(not(windows))]
                    drop(held);
                    Ok::<_, CommandError>(stream)
                })
                .await
                .map_err(launch_error)??;
                if let Some(pipe) = stop {
                    stream.terminator = Box::new(windows::StopFirst::new(pipe, stream.terminator));
                }
                (stream, SessionMeta::local())
            }
            Self::Remote(command, staging, agent) => {
                let access = preflight
                    .1
                    .as_ref()
                    .ok_or_else(|| launch_error("saved host access is unavailable"))?;
                let kept = hosts.zip(agent.as_ref());
                let kept = kept.map(|(shells, agent)| KeptAgent {
                    shells,
                    id,
                    note: &note,
                    agent,
                });
                let how = (&*command, staging.as_ref());
                let stream = access
                    .open_agent_kept(host, link, size, how, kept)
                    .await
                    .map_err(AgentError::Runtime)?;
                // The host only: nothing from the vault is typed into an agent.
                let mut meta = SessionMeta::of(SessionKind::Ssh);
                if let HostRef::Saved(host) = host {
                    meta.opened_from = Some(host.clone());
                }
                (stream, meta)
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
    on_output: Channel<TerminalFrame>,
    on_exit: Channel<SessionExit>,
) -> Result<PlainAgentOpened, CommandError> {
    let page = sessions.page();
    let shells = app.state::<LocalShells>();
    let selection = request.task_checkout.clone();
    let mut request: StartRequest = request.try_into()?;
    let host = request.host.clone();
    let mut link = super::launch_link(&hosts, &links, &host).await?;
    let size = TerminalSize::try_from(size)?;
    request.mode = super::policy::interactive_mode(agents.state_store.as_ref(), &request).await;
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
    let mut plan = Launcher::new(Arc::new(PreflightInventory(
        Arc::clone(preflight_book),
        agents.state_store.clone(),
    )))
    .with_helper(Arc::clone(&agents.helper))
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
            family,
            executable: request.executable.clone(),
            conversation: conversation.new_id(),
        },
    )
    .await
    .map_err(|error| match error {
        tauminus_agents::LaunchError::UnverifiedElevation => unverified_elevation(),
        other => launch_error(other),
    })?;
    // A YOLO launch runs the path its grant is for, and the files that grant
    // bound are checked once more right before the spawn (#1136).
    let yolo = if request.mode == AgentMode::Yolo {
        let pinned = match agents.state_store.as_ref() {
            Some(store) => super::policy::pinned(store, request.cli).await,
            None => None,
        };
        let pinned = pinned.ok_or_else(unverified_elevation)?;
        if plan.argv.first().map(String::as_str) != Some(pinned.path()) {
            return Err(unverified_elevation());
        }
        // That program itself, never the shim or script that finds it: the
        // flags reach only what the grant bound (#1144).
        plan.argv.splice(..1, pinned.program().argv.iter().cloned());
        plan.env.extend(pinned.env());
        Some(pinned)
    } else {
        None
    };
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
    // A task's wrapper checks its checkout, so it stays in between.
    let direct = yolo.is_some() && pin.is_none();
    let launch = start_of(plan, &host, family, request.folder.as_deref(), direct)?;
    let session_slot = sessions.reserve()?;
    let conversation = conversation.reference();
    let note = HeldNote {
        agent: Some(HeldAgent::new(
            &token,
            request.cli,
            launch_mode,
            request.project.as_ref(),
            conversation.as_ref(),
        )),
        full_access: launch_mode == Some(AgentMode::Yolo),
    };
    let kept = (session_slot.id(), note);
    let (stream, mut meta) = launch
        .open(
            &shells,
            app.state::<Arc<crate::held::Kept>>().on_hosts(),
            &preflight,
            &host,
            link.as_ref(),
            pin,
            yolo,
            size,
            kept,
        )
        .await?;
    drop(selected);
    meta.agent = true;
    let (sink, handle) = agents
        .sessions
        .sink(ChannelSink::new(on_output, on_exit, page));
    let session = sessions.attach(session_slot.with_size(size), stream, sink, meta);
    handle.set(session).expect("new stream handle");
    let opened = PlainAgentOpened {
        session: session.into(),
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
    if let Err(error) =
        agents
            .sessions
            .stream_started(agent_slot, session, &handle, &*agents.screens, size)
    {
        // The PTY opened and has delivered its exit (or lost link) before
        // enrolment finished. The caller needs its identity to apply that
        // event, even when the agent row has already left the list.
        if matches!(error, AgentError::NotFound) && handle.has_ended() {
            return Ok(opened);
        }
        let _ = sessions.close(session);
        let _ = agents.sessions.remove(&key);
        return Err(error.into());
    }
    Ok(opened)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use tauminus_domain::agent_status::Source;

    use tauminus_domain::agent_launch::{AgentCli, AgentMode};
    #[test]
    fn normal_local_codex_resumes_without_approval_flags() {
        let request = LaunchRequest {
            cli: AgentCli::Codex,
            mode: AgentMode::Normal,
            args: vec!["resume".into(), "--last".into()],
            agent: tauminus_domain::agent_launch::LaunchToken::from_bytes([1; 16]),
            session: None,
            family: OsFamily::Windows,
            executable: None,
            conversation: None,
        };
        let plan = tauminus_agents::launch::plan("codex", &request).unwrap();
        assert_eq!(plan.argv, ["codex", "resume", "--last"]);
        assert_eq!(plan.mode, Some(AgentMode::Normal));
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
            mode: AgentMode::Required,
            args: vec!["resume".into(), "--last".into()],
            agent: tauminus_domain::agent_launch::LaunchToken::from_bytes([1; 16]),
            session: None,
            family: OsFamily::Posix,
            executable: None,
            conversation: None,
        };
        let host = HostRef::Saved(tauminus_domain::HostId::parse("web").unwrap());
        let plan =
            tauminus_agents::launch::plan_supervised_codex(&found, &request, "/bin/echo").unwrap();
        let Start::Remote(command, None, Some(agent)) =
            start_of(plan, &host, OsFamily::Posix, Some("/"), false).unwrap()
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
        // A holder starts the same words, without a shell in between.
        assert_eq!(agent.argv[0], "/bin/echo");
        let words = "codex-supervised --codex /vendor/codex -- resume --last";
        assert_eq!(agent.argv[1..].join(" "), words);
        assert_eq!(agent.folder.as_deref(), Some("/"));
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
                mode: AgentMode::Required,
                args,
                agent: tauminus_domain::agent_launch::LaunchToken::from_bytes([1; 16]),
                session: None,
                family: OsFamily::Posix,
                executable: None,
                conversation: conversation.new_id(),
            },
        )
        .unwrap();
        let remote = posix_command(&plan, Some("/"));
        let Start::Local(shell, _) =
            start_of(plan, &HostRef::Local, OsFamily::Posix, Some("/"), false).unwrap()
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
