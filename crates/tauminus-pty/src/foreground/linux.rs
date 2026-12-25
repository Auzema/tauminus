// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `/proc` and pidfds for the Linux adapter (ADR 0051, #1051): the
//! [`ProcFs`] that `super::group` reads through.
//!
//! An exit wait opens a pidfd, which pins the process, then checks that the
//! process still has the verified start time. A thread of its own polls the
//! pidfd and the read end of a pipe; dropping the watch closes the write
//! end and joins the thread, so no callback runs once the drop returns.
//! Without pidfds (Linux before 5.3, or a seccomp filter that refuses
//! `pidfd_open`), the wait's thread looks at the process's own `/proc`
//! entry every [`FALLBACK`] instead, until it is gone, has another start
//! time or is a zombie (#1125). That costs one thread and two small reads a
//! second for each bound agent run, never anything for an idle prompt, and
//! the drop stops it as it stops a pidfd wait. A look that is refused (a
//! `/proc` mounted with `hidepid`) proves nothing and the wait goes on.

use std::fs::{self, File};
use std::io::{self, Read as _};
use std::os::fd::{AsFd as _, OwnedFd};
use std::thread::JoinHandle;
use std::time::Duration;

use nix::errno::Errno;
use nix::fcntl::OFlag;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use rustix::process::{Pid, PidfdFlags, pidfd_open};
use tauminus_app::ports::{ExitCallback, ExitWatch, ExitWatchError, ProcessIdentity, ReadFailure};

use super::group::{ProcFs, Refused, Stat};

/// The most of a command line read: enough for the program, a script
/// path and the options before a command.
const MAX_ARGUMENTS: u64 = 64 * 1024;

/// The most open files looked at: a run opens its own early, in low slots.
const MAX_FILES: usize = 256;

/// How often a wait without a pidfd looks at its process.
pub(crate) const FALLBACK: Duration = Duration::from_millis(500);

/// This machine's `/proc`.
#[derive(Debug, Default)]
pub(crate) struct Procfs;

impl ProcFs for Procfs {
    fn processes(&self) -> Option<Vec<Stat>> {
        let entries = fs::read_dir("/proc").ok()?;
        Some(
            entries
                .filter_map(|entry| {
                    let pid = entry.ok()?.file_name().to_str()?.parse().ok()?;
                    read_stat(pid).ok()
                })
                .collect(),
        )
    }

    fn stat(&self, pid: u32) -> Result<Stat, Refused> {
        read_stat(pid)
    }

    fn executable(&self, pid: u32) -> Result<String, Refused> {
        let path = fs::read_link(format!("/proc/{pid}/exe")).map_err(|e| refused(&e))?;
        let path = path
            .into_os_string()
            .into_string()
            .map_err(|_| Refused::Failed)?;
        // A binary replaced while it runs, as an update does, keeps its path.
        Ok(match path.strip_suffix(" (deleted)") {
            Some(kept) => kept.to_owned(),
            None => path,
        })
    }

    fn arguments(&self, pid: u32) -> Result<Vec<String>, Refused> {
        let file = File::open(format!("/proc/{pid}/cmdline")).map_err(|e| refused(&e))?;
        let mut bytes = Vec::new();
        file.take(MAX_ARGUMENTS)
            .read_to_end(&mut bytes)
            .map_err(|e| refused(&e))?;
        Ok(split_arguments(&bytes))
    }

    fn resolve(&self, pid: u32, path: &str) -> Option<String> {
        let path = if path.starts_with('/') {
            std::path::PathBuf::from(path)
        } else {
            std::path::Path::new(&format!("/proc/{pid}/cwd")).join(path)
        };
        fs::canonicalize(path)
            .ok()?
            .into_os_string()
            .into_string()
            .ok()
    }

    fn open_files(&self, pid: u32) -> Result<Vec<String>, Refused> {
        Ok(fs::read_dir(format!("/proc/{pid}/fd"))
            .map_err(|e| refused(&e))?
            .take(MAX_FILES)
            .filter_map(|entry| {
                fs::read_link(entry.ok()?.path())
                    .ok()?
                    .into_os_string()
                    .into_string()
                    .ok()
            })
            .collect())
    }

    fn watch(
        &self,
        process: ProcessIdentity,
        exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError> {
        let pid = i32::try_from(process.pid())
            .ok()
            .and_then(Pid::from_raw)
            .ok_or(ExitWatchError::Gone)?;
        let pidfd = match pidfd_open(pid, PidfdFlags::empty()) {
            Ok(fd) => Some(fd),
            Err(rustix::io::Errno::SRCH) => return Err(ExitWatchError::Gone),
            // No pidfds here: the bounded fallback.
            Err(rustix::io::Errno::NOSYS | rustix::io::Errno::PERM) => None,
            Err(_) => return Err(ExitWatchError::Failed(ReadFailure::Identity)),
        };
        watch_with(process, pidfd, exited)
    }
}

/// Registers a wait for `process`, on `pidfd` when there is one, else by
/// looking at its `/proc` entry.
pub(crate) fn watch_with(
    process: ProcessIdentity,
    pidfd: Option<OwnedFd>,
    exited: ExitCallback,
) -> Result<Box<dyn ExitWatch>, ExitWatchError> {
    // Whatever has the pid now must be the verified process, by its start
    // time; a pidfd pins it from here on.
    match read_stat(process.pid()) {
        Ok(stat) if stat.start == process.started() => {}
        Ok(_) | Err(Refused::Gone) => return Err(ExitWatchError::Gone),
        Err(Refused::Denied | Refused::Failed) => {
            return Err(ExitWatchError::Failed(ReadFailure::Identity));
        }
    }
    let (cancelled, cancel) = nix::unistd::pipe2(OFlag::O_CLOEXEC)
        .map_err(|_| ExitWatchError::Failed(ReadFailure::Identity))?;
    let thread = std::thread::Builder::new()
        .name("tauminus-exit-wait".into())
        .spawn(move || match pidfd {
            Some(pidfd) => wait(&pidfd, &cancelled, exited),
            None => look(process, &cancelled, exited),
        })
        .map_err(|_| ExitWatchError::Failed(ReadFailure::Identity))?;
    Ok(Box::new(PidfdWatch {
        cancel: Some(cancel),
        thread: Some(thread),
    }))
}

/// A registered wait: its thread, and the pipe end that stops it.
struct PidfdWatch {
    cancel: Option<OwnedFd>,
    thread: Option<JoinHandle<()>>,
}

impl ExitWatch for PidfdWatch {}

impl Drop for PidfdWatch {
    fn drop(&mut self) {
        // Closing the write end wakes the thread, which then never calls
        // back; a callback already running finishes before the join.
        drop(self.cancel.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Waits for the process's exit or the watch's drop, whichever comes first.
/// A drop seen at the same time as the exit wins: no callback after it.
fn wait(pidfd: &OwnedFd, cancelled: &OwnedFd, exited: ExitCallback) {
    loop {
        let mut fds = [
            PollFd::new(pidfd.as_fd(), PollFlags::POLLIN),
            PollFd::new(cancelled.as_fd(), PollFlags::POLLIN),
        ];
        match poll(&mut fds, PollTimeout::NONE) {
            Err(Errno::EINTR) => continue,
            // It cannot wait: the run stays until a read ends it.
            Err(_) => return,
            Ok(_) => {}
        }
        if fds[1].revents().is_some_and(|events| !events.is_empty()) {
            return;
        }
        if fds[0]
            .revents()
            .is_some_and(|events| events.intersects(PollFlags::POLLIN))
        {
            exited();
            return;
        }
    }
}

/// Waits without a pidfd: every [`FALLBACK`], unless the watch is dropped
/// first, looks whether the process is still the verified one and alive.
fn look(process: ProcessIdentity, cancelled: &OwnedFd, exited: ExitCallback) {
    let every = PollTimeout::try_from(FALLBACK).unwrap_or(PollTimeout::MAX);
    loop {
        let mut fds = [PollFd::new(cancelled.as_fd(), PollFlags::POLLIN)];
        match poll(&mut fds, every) {
            Err(Errno::EINTR) | Ok(0) => {}
            // Dropped, or it cannot wait: no callback.
            Err(_) | Ok(_) => return,
        }
        if ended(process) {
            exited();
            return;
        }
    }
}

/// Whether `process` is gone: no entry, another start time on its pid, or
/// a zombie waiting to be reaped. A refused look is not an end. A thread
/// group leader that exits before its other threads also shows as a
/// zombie; agent CLIs do not do that, and the run then ends early rather
/// than stay.
fn ended(process: ProcessIdentity) -> bool {
    let line = match fs::read_to_string(format!("/proc/{}/stat", process.pid())) {
        Ok(line) => line,
        Err(error) => return refused(&error) == Refused::Gone,
    };
    let line = line.trim_end();
    let Some(stat) = Stat::parse(line) else {
        return false;
    };
    let zombie = line
        .rsplit_once(") ")
        .and_then(|(_, rest)| rest.split_ascii_whitespace().next())
        .is_some_and(|state| matches!(state, "Z" | "X"));
    stat.start != process.started() || zombie
}

fn read_stat(pid: u32) -> Result<Stat, Refused> {
    let line = fs::read_to_string(format!("/proc/{pid}/stat")).map_err(|e| refused(&e))?;
    Stat::parse(line.trim_end()).ok_or(Refused::Failed)
}

fn refused(error: &io::Error) -> Refused {
    match error.kind() {
        io::ErrorKind::NotFound => Refused::Gone,
        io::ErrorKind::PermissionDenied => Refused::Denied,
        // A process reaped between the listing and the read.
        _ if error.raw_os_error() == Some(Errno::ESRCH as i32) => Refused::Gone,
        _ => Refused::Failed,
    }
}

/// `/proc/<pid>/cmdline`: arguments, each ended by NUL. An empty argument
/// keeps its place. A process that rewrote its title may use spaces
/// instead; then it is one argument.
pub(crate) fn split_arguments(bytes: &[u8]) -> Vec<String> {
    let bytes = bytes.strip_suffix(&[0]).unwrap_or(bytes);
    if bytes.is_empty() {
        return Vec::new();
    }
    bytes
        .split(|&b| b == 0)
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

#[cfg(test)]
mod tests;
