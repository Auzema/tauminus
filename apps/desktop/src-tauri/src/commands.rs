// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! IPC commands. Each one decodes its arguments, calls one use case, and maps
//! the result. No session logic lives here.

use std::path::PathBuf;
use std::sync::Arc;

use serde::Serialize;
use specta::Type;
use tauminus_app::{LocalShells, ProjectsError, SessionManager, UnknownShell};
use tauminus_domain::{LocalShell, OsFamily, ProjectError, ProjectId, TerminalSize};
use tauri::ipc::Channel;
use tauri::{Manager, State};

use crate::ipc::{
    ChannelSink, CommandError, ErrorCode, GridSize, SessionExit, SessionHandle, TerminalFrame,
};
use crate::projects::{ProjectsState, invalid};

const LOCAL_FAMILY: OsFamily = if cfg!(windows) {
    OsFamily::Windows
} else {
    OsFamily::Posix
};

/// Opens a local shell in the folder of `project`, a project of This
/// computer (`home` for Home). A folder that is gone refuses the shell; it
/// never opens somewhere else. Output arrives on `on_output`, and `on_exit`
/// fires once when the shell ends. Home opens the default shell when the
/// projects cannot be read or no home folder is known.
///
/// `shell` is the path of a shell [`local_shells`] lists, for this session
/// only; absent, the default shell. Any other path is refused.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects independent state and terminal channels into the IPC command"
)]
pub(crate) async fn session_open<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    shells: State<'_, LocalShells>,
    projects: State<'_, ProjectsState>,
    project: String,
    size: GridSize,
    shell: Option<String>,
    folder: Option<String>,
    on_output: Channel<TerminalFrame>,
    on_exit: Channel<SessionExit>,
) -> Result<SessionHandle, CommandError> {
    let windows = app.state::<crate::windows_shells::WindowsShells>();
    let cache = app.state::<crate::preflight::InventoryCache>();
    let size = TerminalSize::try_from(size)?;
    let project = ProjectId::parse(&project).map_err(invalid)?;
    let mut base = match folder {
        Some(folder) => restored_local_shell(&folder).await?,
        None => local_shell(&projects, &project).await?,
    };
    base.integration = shell_integration(&app.state::<crate::settings::Settings>());
    // bench_mixed.py only sets the desktop process's PATH. portable-pty starts
    // Windows shells from the registry's login environment unless the shell env
    // carries PATH itself, so forward it to reach the benchmark's xtask.
    #[cfg(feature = "bench-mixed-profile")]
    apply_bench_pty_path(&mut base);
    let mut shell = shell;
    if cfg!(windows) {
        let profiles = windows
            .profiles(
                &cache,
                crate::windows_shells::Request::Launch(shell.as_deref()),
            )
            .await?;
        let selected = match shell.as_deref() {
            Some(path) => profiles
                .into_iter()
                .find(|s| s.path.eq_ignore_ascii_case(path))
                .ok_or_else(|| UnknownShell(path.to_owned()))?,
            None => profiles.into_iter().find(|s| s.default).ok_or_else(|| {
                CommandError::new(
                    ErrorCode::InvalidArgument,
                    "No local shell could be verified. Check the environment and try again.",
                )
            })?,
        };
        // Supplying the resolved executable also keeps the PTY launcher off PATH.
        base.program = Some(selected.path);
        base.args = selected.args;
        shell = None;
    } else if let Some(inventory) = cache.local_for_launch().await {
        match crate::preflight::local_choice(&inventory, shell.as_deref()) {
            crate::preflight::LocalChoice::Shell(selected) => {
                base.program = Some(selected.path.clone());
                base.args = selected.args.clone();
                shell = None;
            }
            crate::preflight::LocalChoice::Native => {}
            crate::preflight::LocalChoice::Refused => {
                return Err(CommandError::new(
                    ErrorCode::InvalidArgument,
                    "no valid shell; run preflight again",
                ));
            }
        }
    }
    let shells = shells.inner().clone();
    let sink = ChannelSink::new(on_output, on_exit);
    // Finding the shells reads folders and spawning a process blocks for a
    // fork and exec; keep both off the async worker threads.
    let id = tauri::async_runtime::spawn_blocking(move || {
        let shell = shells.with_shell(base, shell.as_deref())?;
        Ok::<_, CommandError>(shells.open(&shell, size, sink)?)
    })
    .await
    .map_err(|e| CommandError::new(ErrorCode::Internal, e.to_string()))??;
    SessionHandle::try_from(id)
}

#[cfg(feature = "bench-mixed-profile")]
fn apply_bench_pty_path(base: &mut LocalShell) {
    apply_bench_pty_path_from(
        base,
        std::env::var_os("TAUMINUS_BENCH_PROFILE").as_deref(),
        std::env::var("PATH").ok().as_deref(),
    );
}

#[cfg(feature = "bench-mixed-profile")]
fn apply_bench_pty_path_from(
    base: &mut LocalShell,
    bench_profile: Option<&std::ffi::OsStr>,
    path: Option<&str>,
) {
    // Forward the host PATH only for benchmark runs and preserve any existing
    // case-insensitive PATH entry (such as Windows `Path`).
    if bench_profile.is_none() {
        return;
    }
    let Some(path) = path else {
        return;
    };
    if base.env.iter().any(|(k, _)| k.eq_ignore_ascii_case("PATH")) {
        return;
    }
    base.env.push(("PATH".to_owned(), path.to_owned()));
}

/// A shell This computer offers a new terminal.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LocalShellView {
    /// Where it is; what [`session_open`] takes as `shell`.
    pub(crate) path: String,
    /// The name a user knows it by, such as `zsh` or `pwsh`.
    pub(crate) name: String,
    /// The shell a terminal starts when none is picked.
    pub(crate) default: bool,
}

/// The inventory's shells, the default first. Empty when it has no usable shell facts,
/// so the caller falls back to the native discovery.
pub(crate) fn inventory_shell_views(
    inventory: &tauminus_domain::preflight::HostInventory,
) -> Vec<LocalShellView> {
    let default = match crate::preflight::local_choice(inventory, None) {
        crate::preflight::LocalChoice::Shell(shell) => Some(shell.path.as_str()),
        _ => None,
    };
    let mut views: Vec<_> = crate::preflight::usable_shells(inventory)
        .iter()
        .map(|s| LocalShellView {
            path: s.path.clone(),
            name: s.name.clone(),
            default: Some(s.path.as_str()) == default,
        })
        .collect();
    views.sort_by_key(|view| !view.default);
    views
}

/// The shells a new terminal on This computer may start, the default first
/// (spec 7.2-R2). Windows also offers native shells absent from preflight.
#[tauri::command]
#[specta::specta]
pub(crate) async fn local_shells(
    shells: State<'_, LocalShells>,
    windows: State<'_, crate::windows_shells::WindowsShells>,
    cache: State<'_, crate::preflight::InventoryCache>,
) -> Result<Vec<LocalShellView>, CommandError> {
    let found = if cfg!(windows) {
        windows
            .profiles(&cache, crate::windows_shells::Request::List)
            .await?
    } else {
        if let Some(inventory) = cache.local_for_launch().await {
            let views = inventory_shell_views(&inventory);
            if !views.is_empty() {
                return Ok(views);
            }
        }
        let shells = shells.inner().clone();
        tauri::async_runtime::spawn_blocking(move || shells.shells())
            .await
            .map_err(|e| CommandError::new(ErrorCode::Internal, e.to_string()))?
    };
    Ok(found
        .into_iter()
        .map(|shell| LocalShellView {
            path: shell.path,
            name: shell.name,
            default: shell.default,
        })
        .collect())
}

impl From<UnknownShell> for CommandError {
    fn from(error: UnknownShell) -> Self {
        Self::new(ErrorCode::InvalidArgument, error.to_string())
    }
}

/// Whether a new shell on This computer is set up to mark its prompts: the
/// App value of Shell integration. Settings that cannot be read leave it on,
/// its default, as the pane reading the marks does.
fn shell_integration(settings: &crate::settings::Settings) -> bool {
    !matches!(
        settings
            .book()
            .map(|book| book.get("terminal.shellIntegration", None)),
        Ok(Ok((tauminus_domain::settings::Value::Bool(false), _)))
    )
}

/// Restores an explicitly saved local directory, including for a Home tab.
/// The PTY also receives that directory, so a removal after this check fails the spawn.
async fn restored_local_shell(folder: &str) -> Result<LocalShell, CommandError> {
    let path = tauminus_domain::HostPath::parse(LOCAL_FAMILY, folder)
        .map_err(|e| CommandError::new(ErrorCode::FolderUnavailable, e.to_string()))?;
    if path.is_network() {
        return Err(CommandError::new(
            ErrorCode::FolderUnavailable,
            "Choose a folder on This computer.",
        ));
    }
    let cwd = PathBuf::from(path.as_str());
    let _directory = tokio::fs::read_dir(&cwd).await.map_err(|e| {
        CommandError::new(
            ErrorCode::FolderUnavailable,
            format!("Could not open the saved folder {}: {e}", cwd.display()),
        )
    })?;
    Ok(LocalShell {
        cwd: Some(cwd),
        ..LocalShell::default()
    })
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    #[tokio::test]
    async fn restoring_an_explicit_local_directory_never_falls_back_to_home() {
        let directory = std::env::temp_dir();
        let chosen = restored_local_shell(directory.to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(chosen.cwd.as_deref(), Some(directory.as_path()));
        let missing = directory.join(format!(
            "tauminus-missing-restore-dir-{}",
            std::process::id()
        ));
        assert!(!missing.exists());
        for path in [missing.to_str().unwrap(), "relative"] {
            assert_eq!(
                restored_local_shell(path).await.unwrap_err().code,
                ErrorCode::FolderUnavailable
            );
        }
    }
}

/// The shell for `project`: started in its folder. Home opens even when
/// the projects cannot be read or the home folder is not known: the shell
/// then starts where a shell starts by default, which is the same folder.
/// Every other project needs the store and its folder.
pub(crate) async fn local_shell(
    projects: &ProjectsState,
    project: &ProjectId,
) -> Result<LocalShell, CommandError> {
    let ready = match projects.projects() {
        Ok(ready) => ready,
        Err(_) if project.is_home() => return Ok(LocalShell::default()),
        Err(e) => return Err(e),
    };
    match ready.shell_folder(project).await {
        Ok(folder) => Ok(LocalShell {
            cwd: Some(PathBuf::from(folder.as_str())),
            ..LocalShell::default()
        }),
        Err(ProjectsError::Project(ProjectError::NoSuch(_))) if project.is_home() => {
            Ok(LocalShell::default())
        }
        Err(e) => Err(e.into()),
    }
}

/// Sends text input: keystrokes, paste, or terminal replies.
#[tauri::command]
#[specta::specta]
pub(crate) async fn session_write(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
    data: String,
) -> Result<(), CommandError> {
    Ok(sessions.write_text(id.into(), data).await?)
}

/// Sends one reply generated by the terminal emulator to a query from this session.
#[tauri::command]
#[specta::specta]
pub(crate) async fn session_write_reply(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
    data: String,
) -> Result<(), CommandError> {
    Ok(sessions.write_reply(id.into(), data).await?)
}

/// Sends bytes that are not valid UTF-8, such as legacy mouse reports.
#[tauri::command]
#[specta::specta]
pub(crate) async fn session_write_bytes(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
    data: Vec<u8>,
) -> Result<(), CommandError> {
    Ok(sessions.write(id.into(), data).await?)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn session_resize(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
    size: GridSize,
) -> Result<(), CommandError> {
    Ok(sessions.resize(id.into(), size.try_into()?).await?)
}

/// Returns current local control and its revision, then sends changes on the channel.
#[tauri::command]
#[specta::specta]
pub(crate) async fn session_watch_control(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
    on_change: Channel<(bool, u32, GridSize)>,
) -> Result<(bool, u32, GridSize), CommandError> {
    let mut changes = sessions.watch_local_control(id.into())?;
    let view = |(local, revision, size): (bool, u32, TerminalSize)| {
        (
            local,
            revision,
            GridSize {
                cols: size.cols(),
                rows: size.rows(),
            },
        )
    };
    let current = view(*changes.borrow_and_update());
    tauri::async_runtime::spawn(async move {
        while changes.changed().await.is_ok() {
            let next = view(*changes.borrow_and_update());
            if on_change.send(next).is_err() {
                break;
            }
        }
    });
    Ok(current)
}

/// Recover the screen on the original ordered output channel.
#[tauri::command]
#[specta::specta]
pub(crate) async fn session_recover_screen(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
) -> Result<(), CommandError> {
    Ok(sessions.recover_local_screen(id.into()).await?)
}

/// Takes local control of the session if the displayed grant is still current.
#[tauri::command]
#[specta::specta]
pub(crate) async fn session_take_control(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
    revision: u32,
) -> Result<(), CommandError> {
    Ok(sessions.take_local_control_at(id.into(), revision)?)
}

/// Reports bytes the terminal view has finished parsing, for flow control.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn session_acknowledge(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
    bytes: u32,
) -> Result<(), CommandError> {
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    Ok(sessions.acknowledge(id.into(), bytes)?)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn session_close(
    sessions: State<'_, Arc<SessionManager>>,
    clipboard_gate: State<'_, Arc<tauminus_app::clipboard::ClipboardGate>>,
    id: SessionHandle,
) -> Result<(), CommandError> {
    let session_id = id.into();
    clipboard_gate.forget_session(session_id);
    // Settles once the session's permit is back: a pane that takes its place
    // at the session limit reserves only after this.
    Ok(sessions.close_and_wait(session_id).await?)
}

/// The activity needed for polling and the optional badge for a known agent.
#[derive(Debug, Serialize, Type)]
pub(crate) struct ForegroundView {
    running: bool,
    agent: Option<ForegroundAgentView>,
}

/// Fixed identifiers for the agent marks a local terminal can show.
#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum ForegroundAgentView {
    ClaudeCode,
    Codex,
    #[serde(rename = "opencode")]
    OpenCode,
    GeminiCli,
    Hermes,
    Omp,
    Pi,
    Cursor,
}

impl From<tauminus_app::ports::Foreground> for ForegroundView {
    fn from(state: tauminus_app::ports::Foreground) -> Self {
        use tauminus_app::ports::{Foreground, ForegroundAgent};
        let agent = match state {
            Foreground::Idle | Foreground::Running => None,
            Foreground::Agent(agent) => Some(match agent {
                ForegroundAgent::ClaudeCode => ForegroundAgentView::ClaudeCode,
                ForegroundAgent::Codex => ForegroundAgentView::Codex,
                ForegroundAgent::OpenCode => ForegroundAgentView::OpenCode,
                ForegroundAgent::GeminiCli => ForegroundAgentView::GeminiCli,
                ForegroundAgent::Hermes => ForegroundAgentView::Hermes,
                ForegroundAgent::Omp => ForegroundAgentView::Omp,
                ForegroundAgent::Pi => ForegroundAgentView::Pi,
                ForegroundAgent::Cursor => ForegroundAgentView::Cursor,
            }),
        };
        Self {
            running: state != Foreground::Idle,
            agent,
        }
    }
}

/// Whether a local shell has foreground work and which known agent, if any, to mark.
#[tauri::command]
#[specta::specta]
pub(crate) async fn session_foreground(
    sessions: State<'_, Arc<SessionManager>>,
    id: SessionHandle,
) -> Result<ForegroundView, CommandError> {
    Ok(sessions.foreground(id.into()).await?.into())
}

#[cfg(all(test, feature = "bench-mixed-profile"))]
mod bench_path_tests {
    use std::ffi::OsStr;

    use super::*;

    #[test]
    fn appends_path_when_bench_profile_is_set() {
        let mut base = LocalShell::default();
        apply_bench_pty_path_from(
            &mut base,
            Some(OsStr::new("/tmp/tauminus-mixed-1")),
            Some("/tmp/tools"),
        );
        assert_eq!(base.env, vec![("PATH".to_owned(), "/tmp/tools".to_owned())]);
    }

    #[test]
    fn leaves_env_empty_without_bench_profile() {
        let mut base = LocalShell::default();
        apply_bench_pty_path_from(&mut base, None, Some("/tmp/tools"));
        assert!(base.env.is_empty());
    }

    #[test]
    fn does_not_duplicate_existing_case_insensitive_path() {
        let mut base = LocalShell {
            env: vec![("Path".to_owned(), "C:\\Windows".to_owned())],
            ..LocalShell::default()
        };
        apply_bench_pty_path_from(
            &mut base,
            Some(OsStr::new("/tmp/tauminus-mixed-1")),
            Some("/tmp/tools"),
        );
        assert_eq!(
            base.env,
            vec![("Path".to_owned(), "C:\\Windows".to_owned())]
        );
    }
}
