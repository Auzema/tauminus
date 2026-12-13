// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Output streaming and graceful stopping for preflight commands on this computer.

use std::{process::Stdio, sync::Arc, time::Duration};
use tauminus_app::ports::{Dispatch, ExecError, ExecOutput, ExecRequest, StopSignal};
use tauminus_domain::HostRef;
use tokio::{
    io::AsyncReadExt,
    process::{Child, Command},
};

use super::{DRAIN, LocalHost, REMOTE, forward_path, removes, take};

/// Chunks a streaming call may have queued for its reader before the program waits.
pub(super) const STREAM_CHUNKS: usize = 64;

/// After a kill, how long the program may take to be gone.
#[cfg(unix)]
const KILL_WAIT: Duration = Duration::from_secs(5);
/// After the program ended, how long its process group may take to empty.
#[cfg(unix)]
const GROUP_WAIT: Duration = Duration::from_secs(2);

/// How a program is ended. A zero grace is the immediate kill of every call that cannot be
/// stopped on request.
#[derive(Debug, Clone, Copy)]
pub(super) struct Ending {
    #[cfg_attr(
        not(unix),
        expect(
            dead_code,
            reason = "only Unix asks a process group to stop; elsewhere a stop kills at once"
        )
    )]
    pub(super) grace: Duration,
    /// Kill the group when the grace runs out. Never for a program started through `sudo`:
    /// a killed `sudo` cannot forward a signal to the root-owned program behind it.
    pub(super) escalate: bool,
}

const KILL_NOW: Ending = Ending {
    grace: Duration::ZERO,
    escalate: true,
};

/// What a call that may be stopped hands back.
pub(super) enum Ended {
    Done(ExecOutput),
    Stopped(bool),
    /// The caller's last check said no: nothing was started.
    NotSent,
}

impl LocalHost {
    /// One call. With a `stream`, output goes to it chunk by chunk and nothing is capped here;
    /// a closed stream (the caller left) stops the program.
    pub(super) async fn run_with(
        &self,
        host: &HostRef,
        request: ExecRequest,
        stream: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
        stop: Option<(StopSignal, Ending)>,
        dispatch: Option<Dispatch>,
    ) -> Result<Ended, ExecError> {
        if *host != HostRef::Local {
            return Err(ExecError::Unreachable(REMOTE.to_owned()));
        }
        let deadline = tokio::time::Instant::now() + request.timeout;
        // Cancellation while queued never schedules a command later, and a stop request that
        // comes while the call waits for a permit ends it there: nothing was started.
        let queued = tokio::time::timeout_at(deadline, Arc::clone(&self.slots).acquire_owned());
        let slot = match stop.as_ref().map(|(signal, _)| signal.clone()) {
            Some(mut signal) => {
                tokio::select! {
                    biased;
                    () = signal_asked(&mut signal) => return Ok(Ended::Stopped(true)),
                    got = queued => got,
                }
            }
            None => queued.await,
        }
        .map_err(|_| ExecError::TimedOut)?
        .map_err(|e| ExecError::Spawn(e.to_string()))?;
        let (alive, mut cancelled) = tokio::sync::oneshot::channel::<()>();
        let _alive = alive;
        tokio::spawn(async move {
            let _slot = slot;
            if matches!(
                cancelled.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Closed)
            ) {
                return Err(ExecError::Spawn("command cancelled before start".into()));
            }
            // Once started, the task owns the process-group cleanup deadline
            // even when the caller's 15-second guard drops its await.
            run_local(request, deadline, stream, stop, dispatch).await
        })
        .await
        .map_err(|e| ExecError::Spawn(e.to_string()))?
    }
}

/// Spawns the program in its own process group, keeps at most `max_output`
/// bytes of stdout and stops the program once more would come. stdin and
/// stderr are closed: a program that waits for input gets end of file.
///
/// A deadline kills the whole group (on Windows a job object would be
/// needed; that is not done, and is unverified). A program that exits while
/// a grandchild still holds the output pipe returns what it wrote, after
/// [`DRAIN`].
async fn run_local(
    mut request: ExecRequest,
    deadline: tokio::time::Instant,
    stream: Option<tokio::sync::mpsc::Sender<Vec<u8>>>,
    stop: Option<(StopSignal, Ending)>,
    dispatch: Option<Dispatch>,
) -> Result<Ended, ExecError> {
    let ending = stop.as_ref().map_or(KILL_NOW, |(_, ending)| *ending);
    forward_path(&mut request);
    let Some((program, args)) = request.argv.split_first() else {
        return Err(ExecError::Spawn("no command".to_owned()));
    };
    // The caller's last check, then the last look at a stop request, then the spawn: a request
    // or a policy change that came while the call waited for the task or for a permit never
    // spawns the program. Nothing is awaited after the check; the command is built and
    // spawned with no await in between.
    if let Some(dispatch) = &dispatch
        && !dispatch().await
    {
        return Ok(Ended::NotSent);
    }
    if stop.as_ref().is_some_and(|(signal, _)| *signal.borrow()) {
        return Ok(Ended::Stopped(true));
    }
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // A program that may sit behind `sudo` is never killed by the drop of its handle.
        .kill_on_drop(ending.escalate);
    for name in std::env::vars_os().map(|(name, _)| name) {
        let name = name.to_string_lossy();
        if request.env_remove.iter().any(|r| removes(r, &name)) {
            command.env_remove(&*name);
        }
    }
    command.envs(request.env.iter().map(|(k, v)| (k, v)));
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command
        .spawn()
        .map_err(|e| ExecError::Spawn(format!("{program}: {e}")))?;
    let pid = child.id();
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ExecError::Spawn("no output pipe".to_owned()))?;
    let watch = Watch {
        stream: stream.as_ref(),
        stop,
    };
    let work = collect(&mut child, stdout, request.max_output, watch);
    if let Ok(result) = tokio::time::timeout_at(deadline, work).await {
        return result;
    }
    terminate(&mut child, pid, &ending).await;
    Err(ExecError::TimedOut)
}

/// What a call watches while it reads: the reader of its stream, and the request to stop.
struct Watch<'a> {
    stream: Option<&'a tokio::sync::mpsc::Sender<Vec<u8>>>,
    stop: Option<(StopSignal, Ending)>,
}

/// Ends the child and its process group as `ending` says, and answers whether the child and
/// everything in its group are gone. A zero grace is the immediate kill.
///
/// With a grace the group gets `SIGTERM`, the signal a terminal sends: a `sudo` in front
/// forwards it to the root-owned program behind it and ends only after that program ends. The
/// kill comes only when `escalate` is set, because a killed `sudo` forwards nothing.
async fn terminate(child: &mut Child, pid: Option<u32>, ending: &Ending) -> bool {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        let group = pid
            .and_then(|p| i32::try_from(p).ok())
            .map(nix::unistd::Pid::from_raw);
        let send = |signal: Signal| {
            if let Some(group) = group {
                let _ = killpg(group, signal);
            }
        };
        if ending.grace.is_zero() {
            send(Signal::SIGKILL);
            let _ = child.start_kill();
            let _ = child.wait().await;
            return group_gone(group, GROUP_WAIT).await;
        }
        send(Signal::SIGTERM);
        if tokio::time::timeout(ending.grace, child.wait())
            .await
            .is_err()
        {
            if !ending.escalate {
                return false;
            }
            send(Signal::SIGKILL);
            let _ = child.start_kill();
            if tokio::time::timeout(KILL_WAIT, child.wait()).await.is_err() {
                return false;
            }
        }
        group_gone(group, GROUP_WAIT).await
    }
    #[cfg(not(unix))]
    {
        let _ = (pid, ending);
        let _ = child.start_kill();
        child.wait().await.is_ok()
    }
}

/// Whether no process is left in the group, within `within`. A process the caller cannot
/// signal still counts as there.
#[cfg(unix)]
async fn group_gone(group: Option<nix::unistd::Pid>, within: Duration) -> bool {
    let Some(group) = group else {
        return true;
    };
    let empty = async {
        while nix::sys::signal::killpg(group, None) != Err(nix::errno::Errno::ESRCH) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    tokio::time::timeout(within, empty).await.is_ok()
}

/// Ends when the signal turns `true`, and never when its sender is gone.
async fn signal_asked(signal: &mut StopSignal) {
    if signal.wait_for(|asked| *asked).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Ends when a stop is asked, and never for a call that cannot be stopped.
async fn stop_asked(stop: Option<&mut (StopSignal, Ending)>) {
    let Some((signal, _)) = stop else {
        return std::future::pending().await;
    };
    if signal.wait_for(|asked| *asked).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Reads output until the child exits, then drains for [`DRAIN`] more.
async fn collect(
    child: &mut Child,
    mut stdout: tokio::process::ChildStdout,
    cap: usize,
    mut watch: Watch<'_>,
) -> Result<Ended, ExecError> {
    let pid = child.id();
    let ending = watch.stop.as_ref().map_or(KILL_NOW, |(_, ending)| *ending);
    let stream = watch.stream;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    let mut eof = false;
    let status = loop {
        tokio::select! {
            biased;
            status = child.wait() => {
                break status.map_err(|e| ExecError::Spawn(e.to_string()))?;
            }
            () = stop_asked(watch.stop.as_mut()) => {
                let confirmed = terminate(child, pid, &ending).await;
                return Ok(Ended::Stopped(confirmed));
            }
            () = reader_left(stream) => {
                // The caller of a streaming call left: end the program.
                if !terminate(child, pid, &ending).await {
                    return Ok(Ended::Stopped(false));
                }
                truncated = true;
                break child.wait().await.map_err(|e| ExecError::Spawn(e.to_string()))?;
            }
            read = stdout.read(&mut chunk), if !eof => {
                let n = read.map_err(|e| ExecError::Spawn(e.to_string()))?;
                if n == 0 {
                    eof = true;
                } else if let Some(stream) = stream {
                    if stream.send(chunk[..n].to_vec()).await.is_err() {
                        // The reader left: end the program.
                        if !terminate(child, pid, &ending).await {
                            return Ok(Ended::Stopped(false));
                        }
                        truncated = true;
                        break child.wait().await.map_err(|e| ExecError::Spawn(e.to_string()))?;
                    }
                } else if take(&mut bytes, &chunk[..n], cap) {
                    terminate(child, pid, &ending).await;
                    truncated = true;
                    break child.wait().await.map_err(|e| ExecError::Spawn(e.to_string()))?;
                }
            }
        }
    };
    if !eof && !truncated {
        let drain = async {
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if let Some(stream) = stream {
                            if stream.send(chunk[..n].to_vec()).await.is_err() {
                                break;
                            }
                        } else if take(&mut bytes, &chunk[..n], cap) {
                            truncated = true;
                            break;
                        }
                    }
                }
            }
        };
        let _ = tokio::time::timeout(DRAIN, drain).await;
    }
    Ok(Ended::Done(ExecOutput {
        code: status.code(),
        post_pin_error: None,
        stderr: Vec::new(),
        stopped_at_cap: false,
        stdout: bytes,
        truncated,
    }))
}

/// Ends when the reader of a stream is gone, and never for a call with no stream.
async fn reader_left(stream: Option<&tokio::sync::mpsc::Sender<Vec<u8>>>) {
    match stream {
        Some(stream) => stream.closed().await,
        None => std::future::pending().await,
    }
}
