// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Local shell sessions over the platform pseudo-terminal: openpty on Unix,
//! `ConPTY` on Windows.
//!
//! PTY reads and writes block, so each session runs three OS threads:
//! - the reader moves output into a bounded channel and blocks when the
//!   session pump stops reading, which is how backpressure reaches the shell;
//! - the writer applies input and resizes in arrival order;
//! - the waiter blocks until the shell exits and reports the exit code.
//!
//! The session ends when the shell exits, as in a terminal emulator, not when
//! the PTY reaches EOF: a background job started with `nohup` can keep the PTY
//! open long after the shell is gone. The reader then lingers until that job
//! writes or closes the terminal, which is the same lifetime a terminal window
//! would give it.
//!
//! Termination bypasses the input queue. [`PtyTerminator`] signals the process
//! groups directly, so a writer stuck on a full PTY input buffer cannot delay
//! it. See [`process`] for why those signals can never hit a reused pid.

#[cfg(unix)]
mod bundled_helper;
mod foreground;
mod integration;
mod local_fs;
#[cfg(unix)]
pub use bundled_helper::verified_bundled_helper;
mod local_host;
mod process;
mod shells;

use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex, PoisonError, mpsc as std_mpsc};
use std::task::Poll;
use std::thread;
use std::time::Duration;

use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use tauminus_app::ports::{
    Foreground, InputDelivery, LaunchError, PtyLauncher, TerminalEvent, TerminalInput,
    TerminalStream, Terminator,
};
use tauminus_domain::{LocalShell, TerminalSize};
use tokio::sync::mpsc;
use tracing::{debug, warn};

/// Read buffer per session. Matches the default output batch so one read can
/// fill one IPC message.
const READ_BUFFER_BYTES: usize = 64 * 1024;
/// Queued output chunks per session: at most 4 x 64 KiB = 256 KiB buffered
/// before the reader blocks. A small queue keeps Ctrl-C responsive during a
/// flood, because less old output stands in front of the prompt.
const EVENT_QUEUE: usize = 4;
/// Queued input messages per session before writers wait.
const INPUT_QUEUE: usize = 64;
/// After the shell exits, how long the waiter lets the reader drain output
/// still in the PTY before reporting the exit.
const EXIT_DRAIN: Duration = Duration::from_millis(200);

pub use integration::ShellIntegration;
pub use local_fs::{
    LocalCopyStage, LocalProjectFs, TransferDirectory, create_download_stage,
    local_replacement_supported, move_local_exclusive, publish_download_replacement,
    publish_local_replacement, publish_new_local_file, publish_recorded_local_replacement,
    transfer_recovery,
};
#[cfg(windows)]
pub use local_host::hold_task_agent_directory;
pub use local_host::{
    LocalHost, open_pinned_file, open_regular_transfer_file, open_single_link_file_for_update,
};
pub use shells::NativeShellFinder;

/// Launches local shells with the operating system's PTY.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativePtyLauncher;

impl PtyLauncher for NativePtyLauncher {
    fn launch(
        &self,
        shell: &LocalShell,
        size: TerminalSize,
    ) -> Result<TerminalStream, LaunchError> {
        spawn(command_for(shell), shell, size, |_| Ok(()))
    }
}

impl NativePtyLauncher {
    /// Inject a writer startup check after the real candidate has started.
    #[cfg(any(test, feature = "testing"))]
    #[allow(
        clippy::unused_self,
        reason = "mirrors the launcher's normal test entry point"
    )]
    pub fn launch_with_writer_check(
        &self,
        shell: &LocalShell,
        size: TerminalSize,
        check: impl FnOnce(Option<u32>) -> io::Result<()>,
    ) -> Result<TerminalStream, LaunchError> {
        spawn(command_for(shell), shell, size, |child| {
            check(child.process_id())
        })
    }
}

// Reserve the waiter before spawn. A failed thread spawn drops its entire closure.
fn start_waiter(
    guard: Arc<process::ProcessGuard>,
    reaped: tokio::sync::watch::Sender<bool>,
    reader_done: std_mpsc::Receiver<()>,
    events: mpsc::Sender<TerminalEvent>,
) -> io::Result<std_mpsc::Sender<Box<dyn portable_pty::Child + Send + Sync>>> {
    let (send, receive) = std_mpsc::channel();
    thread::Builder::new()
        .name("pty-waiter".into())
        .spawn(move || {
            if let Ok(child) = receive.recv() {
                let code = process::wait_for_exit(child, &guard, &reaped);
                let _ = reader_done.recv_timeout(EXIT_DRAIN);
                let _ = events.blocking_send(TerminalEvent::Exited { code });
            }
        })?;
    Ok(send)
}

/// Launches local shells as [`NativePtyLauncher`] does, and sets a shell
/// that asks for it up with [`ShellIntegration`]. A shell the integration
/// cannot set up starts as asked.
#[derive(Debug, Clone)]
pub struct IntegratedPtyLauncher {
    integration: Arc<ShellIntegration>,
}

impl IntegratedPtyLauncher {
    #[must_use]
    pub fn new(integration: ShellIntegration) -> Self {
        Self {
            integration: Arc::new(integration),
        }
    }
}

impl PtyLauncher for IntegratedPtyLauncher {
    fn launch(
        &self,
        shell: &LocalShell,
        size: TerminalSize,
    ) -> Result<TerminalStream, LaunchError> {
        let integrated = shell
            .integration
            .then(|| self.integration.apply(shell))
            .flatten();
        spawn(
            command_for(integrated.as_ref().unwrap_or(shell)),
            shell,
            size,
            |_| Ok(()),
        )
    }
}

/// Starts `command`, which runs `shell`, on a new PTY. `before_writer` runs
/// once the child has started, before the I/O threads; a test uses it to fail
/// that step.
#[expect(
    clippy::too_many_lines,
    reason = "one launch: open the PTY, spawn, start I/O, and reap the child on failure"
)]
fn spawn(
    command: CommandBuilder,
    shell: &LocalShell,
    size: TerminalSize,
    before_writer: impl FnOnce(&dyn portable_pty::Child) -> io::Result<()>,
) -> Result<TerminalStream, LaunchError> {
    #[cfg(windows)]
    check_cmd_working_directory(&command)?;
    #[cfg(windows)]
    let_programs_take_ctrl_c();
    let program = command.get_argv().first().map_or_else(
        || "default shell".to_owned(),
        |p| p.to_string_lossy().into_owned(),
    );
    let launch_error = |source: io::Error| LaunchError::Spawn {
        program: program.clone(),
        source,
    };

    let pty_error = |error| launch_error(io::Error::other(error));
    let pair = native_pty_system()
        .openpty(pty_size(size))
        .map_err(pty_error)?;
    let reader = pair.master.try_clone_reader().map_err(pty_error)?;
    let readiness = PtyReadiness::new(&*pair.master);
    let writer = pair.master.take_writer().map_err(pty_error)?;
    let master = Arc::new(Mutex::new(pair.master));
    let guard = Arc::new(process::ProcessGuard::default());
    let (reaped, child_reaped) = tokio::sync::watch::channel(false);
    let (events_tx, events_rx) = mpsc::channel(EVENT_QUEUE);
    let (input_tx, input_rx) = mpsc::channel(INPUT_QUEUE);
    let (reader_done_tx, reader_done_rx) = std_mpsc::channel::<()>();
    // A process can redraw as soon as the resize syscall succeeds. Keep its
    // bytes behind the geometry frame on the same display channel.
    let writer_events = Arc::new(Mutex::new(events_tx.clone()));
    let reader_events = Arc::clone(&writer_events);
    let to_waiter = start_waiter(Arc::clone(&guard), reaped, reader_done_rx, events_tx)
        .map_err(launch_error)?;

    let child = pair.slave.spawn_command(command).map_err(|error| {
        // The OS rejects a vanished cwd at spawn. Distinguish it from
        // an unavailable executable so the pane can offer a new folder.
        if let Some(path) = &shell.cwd
            && let Err(source) = std::fs::read_dir(path)
        {
            return LaunchError::FolderUnavailable {
                path: path.clone(),
                source,
            };
        }
        pty_error(error)
    })?;
    // The child holds its own copy of the slave side. Closing ours lets the
    // reader see EOF when the child exits.
    drop(pair.slave);

    #[cfg(unix)]
    let shell_pid = child.process_id().and_then(|id| i32::try_from(id).ok());
    #[cfg(windows)]
    let shell_pid = child.process_id();
    let start_io = || -> io::Result<()> {
        let read_ready = readiness.clone();
        before_writer(child.as_ref())?;
        let writer_master = Arc::clone(&master);
        thread::Builder::new()
            .name("pty-writer".into())
            .spawn(move || {
                write_loop(
                    |size| {
                        writer_master
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .resize(pty_size(size))
                    },
                    writer,
                    input_rx,
                    &readiness,
                    &writer_events,
                );
            })?;
        // Start the reader last so a thread-start failure always drops its output pipe clone.
        thread::Builder::new()
            .name("pty-reader".into())
            .spawn(move || read_loop(reader, &reader_events, reader_done_tx, &read_ready))?;
        Ok(())
    };
    let killer = Mutex::new(child.clone_killer());
    let started = match start_io() {
        Err(error) => Err((error, child)),
        Ok(()) => to_waiter.send(child).map_err(|unsent| {
            (
                io::Error::other("The PTY waiter stopped before taking the child."),
                unsent.0,
            )
        }),
    };
    if let Err((source, mut child)) = started {
        drop(input_tx);
        drop(events_rx);
        // The launcher still owns the unreaped child. No waiter can release its PID here.
        #[cfg(unix)]
        process::signal_groups(
            master
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .process_group_leader(),
            shell_pid,
            process::Ending::Kill,
        );
        return Err(match process::stop_starting_child(child.as_mut()) {
            Ok(()) => launch_error(source),
            Err(cleanup) => {
                // The waiter retains ownership of a child whose exit the OS could not confirm.
                let _ = to_waiter.send(child);
                LaunchError::Io(io::Error::other(format!(
                    "Failed to start {program}: {source}. Could not confirm child exit: {cleanup}"
                )))
            }
        });
    }
    Ok(TerminalStream {
        input: input_tx,
        events: events_rx,
        terminator: Box::new(PtyTerminator {
            guard,
            child_reaped,
            killer,
            #[cfg(any(unix, windows))]
            shell_pid,
            #[cfg(unix)]
            master,
        }),
    })
}

/// Ends the shell the way closing a terminal window does.
///
/// `terminate` sends SIGHUP to the terminal's foreground process group and to
/// the shell's group, so a running `sleep` or `vim` ends with the shell.
/// `kill` sends SIGKILL to the same groups, for shells that ignore SIGHUP. On
/// Windows both terminate the shell process, and closing the pseudo console
/// ends its clients. Both do nothing once the shell has been reaped.
///
/// Dropping the terminator terminates the shell: once the session's owner is
/// gone, nothing can read its output.
struct PtyTerminator {
    guard: Arc<process::ProcessGuard>,
    child_reaped: tokio::sync::watch::Receiver<bool>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    #[cfg(unix)]
    shell_pid: Option<i32>,
    /// The shell's process, whose descendants are what runs in front of it.
    #[cfg(windows)]
    shell_pid: Option<u32>,
    /// Read for the terminal's foreground process group, which only Unix has.
    #[cfg(unix)]
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
}

impl PtyTerminator {
    fn end(&self, ending: process::Ending) {
        // Lock order: guard, then master. The writer takes only the master and
        // the waiter only the guard, so this cannot deadlock.
        self.guard.while_alive(|| {
            #[cfg(unix)]
            {
                let foreground = self
                    .master
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .process_group_leader();
                process::signal_groups(foreground, self.shell_pid, ending);
            }
            if cfg!(windows) || ending == process::Ending::HangUp {
                process::kill_with(&self.killer);
            }
        });
    }
}

impl Terminator for PtyTerminator {
    #[cfg(target_os = "linux")]
    fn handoff_child(&self) -> Option<Arc<dyn tauminus_app::ports::HandoffChild>> {
        Some(Arc::new(process::Handoff {
            pid: self.shell_pid?,
            guard: Arc::clone(&self.guard),
        }))
    }

    #[cfg(target_os = "linux")]
    fn child_uses(&self, executable: &std::fs::File, folder: &std::fs::File) -> bool {
        use std::os::unix::fs::MetadataExt as _;
        let Some(pid) = self.shell_pid else {
            return false;
        };
        let matches = |file: &std::fs::File, name: &str| {
            file.metadata()
                .ok()
                .zip(std::fs::metadata(format!("/proc/{pid}/{name}")).ok())
                .is_some_and(|(wanted, actual)| {
                    (wanted.dev(), wanted.ino()) == (actual.dev(), actual.ino())
                })
        };
        let mut confirmed = false;
        self.guard.while_alive(|| {
            confirmed = matches(executable, "exe") && matches(folder, "cwd");
        });
        confirmed
    }

    fn child_reaped(&self) -> Option<tokio::sync::watch::Receiver<bool>> {
        Some(self.child_reaped.clone())
    }

    fn terminate(&self) {
        self.end(process::Ending::HangUp);
    }

    fn kill(&self) {
        self.end(process::Ending::Kill);
    }

    fn foreground(&self) -> Foreground {
        #[cfg(windows)]
        {
            self.shell_pid.map(foreground::below).unwrap_or_default()
        }
        #[cfg(target_os = "linux")]
        {
            let leader = self
                .master
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .process_group_leader();
            foreground::in_front(leader, self.shell_pid)
        }
        #[cfg(not(any(windows, target_os = "linux")))]
        {
            Foreground::Idle
        }
    }
}

impl Drop for PtyTerminator {
    fn drop(&mut self) {
        self.terminate();
    }
}

/// Variables that the `AppImage` launcher sets for the app itself. A shell that
/// inherits them loads the app's bundled libraries instead of the system's.
const APPIMAGE_VARIABLES: &[&str] = &[
    "APPDIR",
    "APPIMAGE",
    "ARGV0",
    "OWD",
    "LD_LIBRARY_PATH",
    "GDK_PIXBUF_MODULE_FILE",
    "GIO_MODULE_DIR",
    "GSETTINGS_SCHEMA_DIR",
    "GST_PLUGIN_SYSTEM_PATH",
    "GST_PLUGIN_SYSTEM_PATH_1_0",
    "GTK_PATH",
    "GTK_IM_MODULE_FILE",
    "PYTHONHOME",
    "PYTHONPATH",
];

fn command_for(shell: &LocalShell) -> CommandBuilder {
    let mut command = match &shell.program {
        Some(program) => {
            let mut command = CommandBuilder::new(program);
            command.args(&shell.args);
            command
        }
        // Unix starts the login shell as portable-pty does (`-zsh`, so the
        // profile runs); Windows starts PowerShell (spec 4.5).
        None if cfg!(windows) => CommandBuilder::new(shells::default_program()),
        None => CommandBuilder::new_default_prog(),
    };
    if let Some(cwd) = &shell.cwd {
        command.cwd(cwd);
        // MSYS2's and Cygwin's /etc/profile change to HOME unless told the
        // shell starts where it was asked; Git for Windows' stays anyway.
        if cfg!(windows) && shell.program.as_deref().is_some_and(is_posix_port) {
            command.env("CHERE_INVOKING", "1");
        }
    }
    remove_launcher_environment(&mut command);
    command.env("TERM", "xterm-256color");
    command.env("COLORTERM", "truecolor");
    for (name, value) in &shell.env {
        command.env(name, value);
    }
    command
}

/// A Windows build of a POSIX shell (Git Bash, MSYS2, Cygwin), by its file
/// name.
fn is_posix_port(program: &str) -> bool {
    let name = program
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(program)
        .to_ascii_lowercase();
    matches!(name.as_str(), "bash.exe" | "zsh.exe" | "fish.exe")
}

/// A process inherits whether its parent ignores Ctrl+C. The app's own
/// parent may ignore it (a launcher started with `CREATE_NEW_PROCESS_GROUP`
/// does), and every shell and program in a terminal would then ignore the
/// Ctrl+C its `ConPTY` raises. The app handles no console Ctrl+C of its own,
/// so it stops ignoring it before each shell starts; the call is idempotent.
#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "SetConsoleCtrlHandler has no safe binding in the dependency tree"
)]
fn let_programs_take_ctrl_c() {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
    // SAFETY: a null handler with FALSE only clears this process's
    // ignore-Ctrl+C flag; no callback is registered.
    if unsafe { SetConsoleCtrlHandler(None, 0) } == 0 {
        warn!(
            error = %io::Error::last_os_error(),
            "programs in a terminal may ignore Ctrl+C"
        );
    }
}

/// Even when `CreateProcessW` accepts a UNC cwd, cmd.exe silently changes to
/// the Windows directory. Other shells, including PowerShell, can retain it.
#[cfg(windows)]
fn check_cmd_working_directory(command: &CommandBuilder) -> Result<(), LaunchError> {
    use std::ffi::OsStr;
    use std::path::{Component, Path, Prefix};
    let Some(path) = command.get_cwd().map(Path::new) else {
        return Ok(());
    };
    if let Some(Component::Prefix(prefix)) = path.components().next()
        && matches!(prefix.kind(), Prefix::UNC(..) | Prefix::VerbatimUNC(..))
    {
        let program = command
            .get_argv()
            .first()
            .map(AsRef::as_ref)
            .or_else(|| command.get_env("ComSpec"))
            .unwrap_or(OsStr::new("cmd.exe"));
        if Path::new(program).file_name().is_some_and(|name| {
            name.eq_ignore_ascii_case("cmd.exe") || name.eq_ignore_ascii_case("cmd")
        }) {
            return Err(LaunchError::FolderUnavailable {
                path: path.to_owned(),
                source: io::Error::new(
                    io::ErrorKind::Unsupported,
                    "cmd.exe cannot start in a UNC folder",
                ),
            });
        }
    }
    Ok(())
}

fn remove_launcher_environment(command: &mut CommandBuilder) {
    if command.get_env("APPIMAGE").is_some() {
        for name in APPIMAGE_VARIABLES {
            command.env_remove(name);
        }
    }
}

fn pty_size(size: TerminalSize) -> PtySize {
    PtySize {
        rows: size.rows(),
        cols: size.cols(),
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Moves PTY output into the event queue until EOF. `_drained` is dropped
/// when the loop returns, which tells the waiter the PTY is drained.
fn read_loop(
    mut reader: Box<dyn Read + Send>,
    events: &Mutex<mpsc::Sender<TerminalEvent>>,
    _drained: std_mpsc::Sender<()>,
    readiness: &PtyReadiness,
) {
    // Linux faults in only the pages a PTY writes. Keep the full read size
    // so that a final burst can queue ahead of the child's exit in one event.
    #[cfg(target_os = "linux")]
    if let Ok(mut pages) = memmap2::MmapMut::map_anon(READ_BUFFER_BYTES) {
        return read_into(&mut *reader, events, readiness, &mut pages);
    }
    read_into(
        &mut *reader,
        events,
        readiness,
        &mut vec![0; READ_BUFFER_BYTES],
    );
}

fn read_into(
    reader: &mut dyn Read,
    events: &Mutex<mpsc::Sender<TerminalEvent>>,
    readiness: &PtyReadiness,
    buffer: &mut [u8],
) {
    loop {
        match reader.read(buffer) {
            Ok(0) => return,
            Ok(n) => {
                let bytes = buffer[..n].to_vec();
                if events
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .blocking_send(TerminalEvent::Output(bytes))
                    .is_err()
                {
                    // The session is gone; its terminator has ended the shell.
                    return;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && readiness.wait(false).is_ok() => {}
            // Linux reports EIO on the master once the slave side closes.
            Err(e) => {
                debug!(error = %e, "pty read ended");
                return;
            }
        }
    }
}

fn write_loop<E: std::fmt::Display>(
    resize: impl Fn(TerminalSize) -> Result<(), E>,
    mut writer: Box<dyn Write + Send>,
    mut input: mpsc::Receiver<TerminalInput>,
    readiness: &PtyReadiness,
    events: &Mutex<mpsc::Sender<TerminalEvent>>,
) {
    while let Some(message) = input.blocking_recv() {
        let (message, delivery) = message.split_delivery();
        let written = match message {
            TerminalInput::Pending(..) => unreachable!("delivery unwrapped at writer"),
            TerminalInput::SecretBytes(bytes) => {
                write_input(&mut writer, &bytes, delivery.as_ref(), readiness)
            }
            TerminalInput::Data(bytes) => {
                write_input(&mut writer, &bytes, delivery.as_ref(), readiness)
            }
            // A local shell speaks the system's UTF-8.
            TerminalInput::Text(text) => {
                write_input(&mut writer, text.as_bytes(), delivery.as_ref(), readiness)
            }
            // Wiped when it drops, after the write.
            TerminalInput::Secret(secret) | TerminalInput::ControlLine(secret) => {
                write_input(&mut writer, secret.as_bytes(), delivery.as_ref(), readiness)
            }
            TerminalInput::Resize(size) => {
                if delivery.as_ref().is_some_and(InputDelivery::is_conditional) {
                    continue;
                }
                let events = events.lock().unwrap_or_else(PoisonError::into_inner);
                let resized = if let Some(guard) = &delivery {
                    let Poll::Ready(Some(result)) =
                        guard.poll_start(|| Poll::Ready(resize(size)), Result::is_ok)
                    else {
                        continue;
                    };
                    result
                } else {
                    resize(size)
                };
                match resized {
                    Ok(()) => {
                        if events.blocking_send(TerminalEvent::Resized(size)).is_err() {
                            return;
                        }
                    }
                    Err(e) => warn!(error = %e, "pty resize failed"),
                }
                continue;
            }
        };
        if let Err(e) = written {
            // The agent that sent it hears that the terminal did not take it.
            if let Some(delivery) = &delivery {
                delivery.failed();
            }
            debug!(error = %e, "pty write failed; shell has exited");
            return;
        }
    }
}

/// Configure the input transport before the writer is taken. Unix shares
/// the open file description with the reader. `ConPTY` changes only the
/// input pipe's write end. Ordinary writes wait outside the gate.
#[derive(Clone, Default)]
struct PtyReadiness {
    #[cfg(unix)]
    descriptor: Option<Arc<std::os::fd::OwnedFd>>,
    #[cfg(windows)]
    immediate: bool,
}

impl PtyReadiness {
    #[cfg(unix)]
    fn new(master: &dyn MasterPty) -> Self {
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        use std::os::fd::AsRawFd as _;
        let descriptor = master.as_fd().and_then(|borrowed| {
            let file = borrowed.try_clone_to_owned().ok()?;
            let fd = file.as_raw_fd();
            let flags = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL).ok()?);
            fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK)).ok()?;
            Some(Arc::new(file))
        });
        Self { descriptor }
    }

    #[cfg(windows)]
    fn new(master: &dyn MasterPty) -> Self {
        Self {
            immediate: master.set_input_nonblocking().is_ok(),
        }
    }

    #[cfg(not(any(unix, windows)))]
    fn new(_: &dyn MasterPty) -> Self {
        Self {}
    }

    fn nonblocking(&self) -> bool {
        #[cfg(unix)]
        {
            self.descriptor.is_some()
        }
        #[cfg(windows)]
        {
            self.immediate
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    }

    #[cfg(unix)]
    fn wait(&self, writing: bool) -> io::Result<()> {
        use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
        use std::os::fd::AsFd as _;
        let file = self.descriptor.as_ref().ok_or(io::ErrorKind::WouldBlock)?;
        let mut fds = [PollFd::new(
            file.as_fd(),
            if writing {
                PollFlags::POLLOUT
            } else {
                PollFlags::POLLIN
            },
        )];
        loop {
            match poll(&mut fds, PollTimeout::NONE) {
                Err(nix::errno::Errno::EINTR) => {}
                result => return result.map(|_| ()).map_err(io::Error::from),
            }
        }
    }

    #[cfg(windows)]
    #[expect(
        clippy::disallowed_methods,
        reason = "only the pty-reader and pty-writer threads wait here, never an async worker"
    )]
    fn wait(&self, writing: bool) -> io::Result<()> {
        if writing && self.immediate {
            // A synchronous PIPE_NOWAIT write returns zero when its buffer is full.
            // Only a manual write or an already admitted tail may wait for room.
            thread::sleep(Duration::from_millis(4));
            return Ok(());
        }
        Err(io::ErrorKind::WouldBlock.into())
    }

    #[cfg(not(any(unix, windows)))]
    fn wait(&self, _writing: bool) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

fn write_input(
    writer: &mut dyn Write,
    mut bytes: &[u8],
    delivery: Option<&InputDelivery>,
    readiness: &PtyReadiness,
) -> io::Result<()> {
    if let Some(guard) = delivery.filter(|d| d.is_conditional() || d.is_controller()) {
        if !readiness.nonblocking() {
            if guard.is_conditional() {
                guard.skip_busy();
            } else {
                let _ = guard.poll_start(|| Poll::Ready(false), |sent| *sent);
            }
            return Ok(());
        }
        loop {
            match guard.poll_start(
                || match writer.write(bytes) {
                    #[cfg(windows)]
                    Ok(0) if !bytes.is_empty() => Poll::Pending,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                        ) =>
                    {
                        Poll::Pending
                    }
                    sent => Poll::Ready(sent),
                },
                |result| matches!(result, Ok(n) if *n > 0),
            ) {
                Poll::Ready(Some(Ok(0))) if !bytes.is_empty() => {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                Poll::Ready(Some(Ok(n))) => {
                    bytes = &bytes[n..];
                    break;
                }
                Poll::Ready(Some(Err(e))) => return Err(e),
                Poll::Ready(None) => return Ok(()),
                Poll::Pending if guard.is_controller() => {
                    // A full pipe might never become writable after this view closes.
                    thread::park_timeout(Duration::from_millis(4));
                }
                Poll::Pending => break,
            }
        }
    }
    let written = (|| {
        while !bytes.is_empty() {
            match writer.write(bytes) {
                #[cfg(windows)]
                Ok(0) if readiness.nonblocking() => readiness.wait(true)?,
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => bytes = &bytes[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => readiness.wait(true)?,
                Err(e) => return Err(e),
            }
        }
        writer.flush()
    })();
    if let Some(delivery) = delivery {
        if written.is_ok() {
            delivery.finished();
        } else {
            delivery.failed_tail();
        }
    }
    written
}

#[cfg(test)]
mod tests;

/// Whether a test fixture whose name is not UTF-8 was made. APFS and HFS+
/// refuse such a name with `EILSEQ`, so no local file on macOS has one and
/// the test checks the rest without it. Any other failure fails the test.
#[cfg(all(test, unix))]
fn made_non_utf8(result: io::Result<()>) -> bool {
    match result {
        Ok(()) => true,
        Err(error) if error.raw_os_error() == Some(nix::libc::EILSEQ) => false,
        Err(error) => panic!("{error}"),
    }
}
