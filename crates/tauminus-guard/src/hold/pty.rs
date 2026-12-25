// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The terminal of one session and the program in it.
//!
//! A program needs its own session with the terminal as its controlling one
//! before it runs. `std` cannot do that between fork and exec without unsafe
//! code, so the holder starts itself in [`child`] mode, which does it and
//! then becomes the program.

use std::ffi::{OsStr, OsString};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use nix::errno::Errno;
use nix::fcntl::{FcntlArg, FdFlag, OFlag, fcntl};
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{SigSet, Signal, killpg};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;
use rustix::termios::{Winsize, tcgetpgrp, tcsetwinsize};
use tauminus_domain::TerminalSize;
use tauminus_domain::hold::{Launch, StartFailure};

use super::account;
use super::start::set_core_limit;

/// The argument that selects [`child`].
pub(super) const CHILD: &str = "hold-child";

#[derive(Debug)]
pub(super) struct Pty {
    master: OwnedFd,
    /// Kept open: without an open end here, what the program wrote last could
    /// be gone when it exits.
    slave: OwnedFd,
    pid: Pid,
}

/// How the program ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Ended {
    pub(super) code: Option<i32>,
    pub(super) signal: Option<i32>,
}

/// The file this process runs. An update may have replaced it by name.
pub(super) fn own_program() -> io::Result<PathBuf> {
    if cfg!(target_os = "linux") {
        Ok("/proc/self/exe".into())
    } else {
        std::env::current_exe()
    }
}

pub(super) fn nonblocking(fd: impl AsFd) -> io::Result<()> {
    let flags = OFlag::from_bits_retain(fcntl(&fd, FcntlArg::F_GETFL)?);
    fcntl(&fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

/// The child leads its session and waits for the word to go on. No reason for
/// a failure starts like this: they are small numbers, highest byte first.
const READY: [u8; 1] = [1];

/// Tells the program which session it is in.
const SESSION: &str = "TAUMINUS_SESSION";

impl Pty {
    /// Starts the program once `known` has written its number down. If this
    /// process ends before that, the program never runs, however slow its
    /// start is.
    pub(super) fn start(
        launch: &Launch,
        size: TerminalSize,
        core: u64,
        known: impl FnOnce(u32) -> io::Result<()>,
    ) -> Result<Self, StartFailure> {
        let other = |_| StartFailure::Other;
        let pair = nix::pty::openpty(None, None).map_err(other)?;
        for fd in [&pair.master, &pair.slave] {
            fcntl(fd, FcntlArg::F_SETFD(FdFlag::FD_CLOEXEC)).map_err(other)?;
        }
        set_size(&pair.master, size).map_err(|_| StartFailure::Other)?;
        nonblocking(&pair.master).map_err(|_| StartFailure::Other)?;

        let ready = account::ready(launch, std::env::vars_os());
        let folder = Path::new(OsStr::from_bytes(&ready.cwd));
        let (mut status, report) = UnixStream::pair().map_err(|_| StartFailure::Other)?;
        let slave = || pair.slave.try_clone().map_err(|_| StartFailure::Other);
        let mut command = Command::new(own_program().map_err(|_| StartFailure::Other)?);
        command
            .arg(CHILD)
            .arg(core.to_string())
            .arg(OsStr::from_bytes(&ready.name))
            .args(ready.argv.iter().map(|arg| OsStr::from_bytes(arg)))
            .env_clear()
            // A name anyone may know, unlike the secret. An agent's launch
            // brings its own.
            .env(SESSION, launch.session.to_string())
            .envs(&ready.env)
            .current_dir(folder)
            .stdin(slave()?)
            .stdout(slave()?)
            .stderr(OwnedFd::from(report));
        let spawned = command.spawn();
        // Closes this side's copies, or the report below would never end.
        drop(command);
        let child = spawned.map_err(|_| match folder.metadata() {
            Ok(meta) if meta.is_dir() => StartFailure::Other,
            _ => StartFailure::Folder,
        })?;
        let pid = Pid::from_raw(i32::try_from(child.id()).map_err(|_| StartFailure::Other)?);
        // Whoever finds the number written down knows the process as the
        // leader of its session, so it must be that by then.
        let mut ready = [0];
        if status.read_exact(&mut ready).is_err() || ready != READY {
            let _ = waitpid(pid, None);
            return Err(StartFailure::Other);
        }
        // The child ends when nothing comes.
        known(child.id()).map_err(|_| StartFailure::Storage)?;
        let _ = status.write_all(&[1]);
        if let Some(errno) = read_report(&mut status) {
            let _ = waitpid(pid, None);
            return Err(match errno {
                Errno::ENOENT | Errno::ENOTDIR => StartFailure::NotFound,
                Errno::EACCES | Errno::EPERM => StartFailure::PermissionDenied,
                _ => StartFailure::Other,
            });
        }
        Ok(Self {
            master: pair.master,
            slave: pair.slave,
            pid,
        })
    }

    /// The terminal and the program of the release before this one.
    pub(super) fn from_parts(master: OwnedFd, slave: OwnedFd, pid: u32) -> io::Result<Self> {
        let pid = i32::try_from(pid).map_err(io::Error::other)?;
        // Zero and one would mean a group of others.
        if pid < 2 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            master,
            slave,
            pid: Pid::from_raw(pid),
        })
    }

    /// Both ends of the terminal.
    pub(super) fn ends(&self) -> [BorrowedFd<'_>; 2] {
        [self.master.as_fd(), self.slave.as_fd()]
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid.as_raw().unsigned_abs()
    }

    pub(super) fn fd(&self) -> BorrowedFd<'_> {
        self.master.as_fd()
    }

    pub(super) fn set_size(&self, size: TerminalSize) {
        // The program keeps its size if this fails; nothing else depends on it.
        let _ = set_size(&self.master, size);
    }

    /// Reads what the program wrote. `WouldBlock` when there is nothing.
    pub(super) fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let mut total = 0;
        // macOS gives 1 KiB at a time.
        while total < buffer.len() {
            match nix::unistd::read(&self.master, &mut buffer[total..]) {
                Ok(0) => break,
                Ok(n) => total += n,
                Err(Errno::EINTR) => {}
                Err(_) if total > 0 => break,
                // Linux says so when no program has the terminal open.
                Err(Errno::EIO) => break,
                Err(error) => return Err(error.into()),
            }
        }
        Ok(total)
    }

    /// Writes some of `bytes` to the program. Zero when it does not read.
    pub(super) fn write(&self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            match nix::unistd::write(&self.master, bytes) {
                Ok(n) => return Ok(n),
                Err(Errno::EINTR) => {}
                Err(Errno::EAGAIN) => return Ok(0),
                Err(error) => return Err(error.into()),
            }
        }
    }

    /// Signals the program and whatever runs in the terminal's foreground.
    pub(super) fn signal(&self, signal: Signal) {
        let _ = killpg(self.pid, signal);
        if let Ok(group) = tcgetpgrp(&self.master) {
            let group = Pid::from_raw(group.as_raw_nonzero().get());
            if group != self.pid {
                let _ = killpg(group, signal);
            }
        }
    }

    /// Signals only what runs in the foreground, as a key would.
    pub(super) fn signal_foreground(&self, signal: Signal) {
        match tcgetpgrp(&self.master) {
            Ok(group) => {
                let _ = killpg(Pid::from_raw(group.as_raw_nonzero().get()), signal);
            }
            Err(_) => self.signal(signal),
        }
    }

    /// Whether something the program wrote is still to be read.
    pub(super) fn has_output(&self) -> bool {
        let mut fds = [PollFd::new(self.master.as_fd(), PollFlags::POLLIN)];
        poll(&mut fds, PollTimeout::ZERO).is_ok_and(|ready| ready > 0)
            && fds[0]
                .revents()
                .is_some_and(|events| events.contains(PollFlags::POLLIN))
    }
}

/// Collects every child that ended, among them orphans of the program.
/// Returns how `program` ended, once.
pub(super) fn reap(program: Option<u32>) -> Option<Ended> {
    let program = program.and_then(|pid| i32::try_from(pid).ok());
    let mut ended = None;
    loop {
        let status = match waitpid(None, Some(WaitPidFlag::WNOHANG)) {
            Ok(status) => status,
            Err(Errno::EINTR) => continue,
            Err(_) => return ended,
        };
        let (pid, code, signal) = match status {
            WaitStatus::Exited(pid, code) => (pid, Some(code), None),
            WaitStatus::Signaled(pid, signal, _) => (pid, None, Some(signal as i32)),
            WaitStatus::StillAlive => return ended,
            _ => continue,
        };
        if Some(pid.as_raw()) == program {
            ended = Some(Ended { code, signal });
        }
    }
}

fn set_size(master: &OwnedFd, size: TerminalSize) -> io::Result<()> {
    let size = Winsize {
        ws_col: size.cols(),
        ws_row: size.rows(),
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    Ok(tcsetwinsize(master, size)?)
}

/// Waits until the program runs, which closes the socket, or for the reason it
/// does not.
fn read_report(status: &mut UnixStream) -> Option<Errno> {
    let mut report = Vec::new();
    let _ = status.take(4).read_to_end(&mut report);
    Some(Errno::from_raw(i32::from_be_bytes(report.try_into().ok()?)))
}

/// Becomes the program: `args` is its limit for core files, its `argv[0]`,
/// its path and its arguments.
/// Standard input and output are the terminal, standard error the socket that
/// takes [`READY`], brings the word to go on and takes the reason for a failure.
pub(super) fn child(args: &[OsString]) -> ExitCode {
    let Ok(report) = io::stderr().as_fd().try_clone_to_owned() else {
        return ExitCode::FAILURE;
    };
    let mut report = UnixStream::from(report);
    let error = become_program(args, &mut report);
    let errno = error.raw_os_error().unwrap_or(Errno::EINVAL as i32);
    let _ = report.write_all(&errno.to_be_bytes());
    ExitCode::FAILURE
}

fn become_program(args: &[OsString], holder: &mut UnixStream) -> io::Error {
    let [core, name, program, rest @ ..] = args else {
        return Errno::EINVAL.into();
    };
    if let Some(core) = core.to_str().and_then(|core| core.parse().ok()) {
        set_core_limit(core);
    }
    let prepare = || -> io::Result<()> {
        nix::unistd::setsid()?;
        rustix::process::ioctl_tiocsctty(io::stdin())?;
        nix::unistd::dup2_stderr(io::stdin())?;
        SigSet::empty().thread_set_mask()?;
        Ok(())
    };
    // Its holder may be gone by now. Then nobody knows this process.
    let mut wait = || {
        holder
            .write_all(&READY)
            .and_then(|()| holder.read_exact(&mut [0]))
    };
    if let Err(error) = prepare().and_then(|()| wait()) {
        return error;
    }
    Command::new(program).arg0(name).args(rest).exec()
}
