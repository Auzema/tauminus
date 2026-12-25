// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Signals as something `poll` can wait for.

use std::io;
use std::os::fd::BorrowedFd;

use nix::sys::signal::{SigSet, Signal};

/// The signals that came since the last look.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Came {
    /// A child ended.
    pub(super) child: bool,
    /// Someone wants the holder to end.
    pub(super) terminate: bool,
}

impl Came {
    fn add(&mut self, signal: i32) {
        self.child |= signal == Signal::SIGCHLD as i32;
        self.terminate |= signal == Signal::SIGTERM as i32;
    }
}

/// `SIGHUP` and `SIGINT` are blocked too, and mean nothing: the terminal or
/// the connection that started the holder went away.
fn set() -> SigSet {
    [
        Signal::SIGCHLD,
        Signal::SIGTERM,
        Signal::SIGHUP,
        Signal::SIGINT,
        Signal::SIGQUIT,
    ]
    .into_iter()
    .collect()
}

/// What came before this process was this release, and still waits.
#[cfg(target_os = "linux")]
pub(super) fn waiting() -> Came {
    // A `signalfd` tells of them. Only the end of a child may not have been
    // told: its signal is dropped when another one waits.
    Came {
        child: true,
        terminate: false,
    }
}

/// What came before this process was this release, and still waits. The queue
/// tells only of what comes after it was made.
#[cfg(not(target_os = "linux"))]
pub(super) fn waiting() -> Came {
    let mut came = Came {
        child: true,
        terminate: false,
    };
    // Only one that surely waits makes this return at once. The lowest number
    // comes first, so it is `SIGTERM` if that waits.
    let last = Signal::SIGUSR2;
    let ours: SigSet = [Signal::SIGTERM, last].into_iter().collect();
    if ours.thread_block().is_ok() && nix::sys::signal::raise(last).is_ok() {
        while let Ok(signal) = ours.wait() {
            came.add(signal as i32);
            if signal == last {
                break;
            }
        }
    }
    came
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
pub(super) struct Signals(nix::sys::signalfd::SignalFd);

#[cfg(target_os = "linux")]
impl Signals {
    pub(super) fn new() -> io::Result<Self> {
        use nix::sys::signalfd::{SfdFlags, SignalFd};
        let set = set();
        set.thread_block()?;
        let flags = SfdFlags::SFD_NONBLOCK | SfdFlags::SFD_CLOEXEC;
        Ok(Self(SignalFd::with_flags(&set, flags)?))
    }

    pub(super) fn fd(&self) -> BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.0.as_fd()
    }

    pub(super) fn take(&mut self) -> Came {
        let mut came = Came::default();
        while let Ok(Some(info)) = self.0.read_signal() {
            came.add(info.ssi_signo.cast_signed());
        }
        came
    }
}

#[cfg(not(target_os = "linux"))]
#[derive(Debug)]
pub(super) struct Signals(nix::sys::event::Kqueue);

#[cfg(not(target_os = "linux"))]
impl Signals {
    pub(super) fn new() -> io::Result<Self> {
        use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent, Kqueue};
        // The queue sees a signal while it is blocked. Without the block,
        // the default would end the holder.
        set().thread_block()?;
        let queue = Kqueue::new()?;
        let watch = [Signal::SIGCHLD, Signal::SIGTERM].map(|signal| {
            KEvent::new(
                signal as usize,
                EventFilter::EVFILT_SIGNAL,
                EvFlags::EV_ADD,
                FilterFlag::empty(),
                0,
                0,
            )
        });
        queue.kevent(&watch, &mut [], None)?;
        Ok(Self(queue))
    }

    pub(super) fn fd(&self) -> BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.0.as_fd()
    }

    pub(super) fn take(&mut self) -> Came {
        use nix::sys::event::{EvFlags, EventFilter, FilterFlag, KEvent};
        let none = KEvent::new(
            0,
            EventFilter::EVFILT_SIGNAL,
            EvFlags::empty(),
            FilterFlag::empty(),
            0,
            0,
        );
        let mut events = [none; 4];
        let at_once = nix::libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let mut came = Came::default();
        let count = self.0.kevent(&[], &mut events, Some(at_once)).unwrap_or(0);
        for event in &events[..count] {
            came.add(i32::try_from(event.ident()).unwrap_or(0));
        }
        came
    }
}
