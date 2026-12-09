// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Handoff, ProcessGuard};
use nix::sys::signal::{Signal, kill};
use nix::sys::wait::{Id, WaitPidFlag as Flags, WaitStatus, waitid};
use nix::unistd::Pid;
use std::process::Command;
use std::sync::Arc;
use tauminus_app::ports::HandoffChild as _;

#[test]
fn repeated_refusals_preserve_existing_stop_and_running_child() {
    let mut child = Command::new("sleep").arg("30").spawn().unwrap();
    let pid = Pid::from_raw(i32::try_from(child.id()).unwrap());
    let handoff = Handoff {
        pid: pid.as_raw(),
        guard: Arc::new(ProcessGuard::default()),
    };
    kill(pid, Signal::SIGSTOP).unwrap();
    let stopped = Flags::WSTOPPED | Flags::WNOWAIT;
    assert_eq!(
        waitid(Id::Pid(pid), stopped).unwrap(),
        WaitStatus::Stopped(pid, Signal::SIGSTOP)
    );
    for _ in 0..2 {
        assert!(!handoff.end_if(&mut |_| panic!("preexisting stop must be preserved")));
        assert_eq!(
            waitid(Id::Pid(pid), stopped | Flags::WNOHANG).unwrap(),
            WaitStatus::Stopped(pid, Signal::SIGSTOP)
        );
    }
    kill(pid, Signal::SIGCONT).unwrap();
    assert_eq!(
        waitid(Id::Pid(pid), Flags::WCONTINUED).unwrap(),
        WaitStatus::Continued(pid)
    );
    assert!(!handoff.end_if(&mut |id| {
        assert_eq!(id, child.id());
        false
    }));
    assert_eq!(
        waitid(Id::Pid(pid), Flags::WCONTINUED).unwrap(),
        WaitStatus::Continued(pid)
    );
    assert!(handoff.end_if(&mut |id| id == child.id()));
    assert!(!child.wait().unwrap().success());
}
