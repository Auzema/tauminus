// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(target_os = "linux")]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use nix::sys::socket::{getsockopt, sockopt::PeerPidfd};
use rustix::net::{self, AddressFamily, SocketAddrUnix, SocketFlags, SocketType};
use rustix::process::geteuid;
use tauminus_domain::agent_journal::HELPER_FILE;
use tauminus_domain::agent_orchestration::request::{
    RUN_CHANNEL_HELLO, RUN_RECEIVER_READY, RUN_SOCKET_FD,
};

const HELPER: &str = env!("CARGO_BIN_EXE_tauminus-guard");
const NAME: &str = "the_original_launch_accepts_its_child_and_refuses_a_separate_run";
const ROLE: &str = "TAUMINUS_TEST_RUN_CHANNEL_ROLE";
const INSTALL: &str = "TAUMINUS_TEST_RUN_INSTALL";
const INHERITED_PATH: &str = "/bin:/usr/bin:/bin";
const TICKET: [u8; 16] = [17; 16];
// SHA-256 of the fixed ticket sent by the desktop fixture.
const COMMITMENT: &str = "b8f12ea8c9a95d4b4641b03d9fa5a71ad30b44ed6cd4bf793bbe1a5801b986d4";
const WAIT: Duration = Duration::from_secs(8);

// The desktop returns only a status byte. The client builds its recovery message locally.
const REQUESTS: &[(&str, &[u8], i32, &str)] = &[
    ("worker codex supervised", b"1", 0, ""),
    ("worktree demo skip-setup", b"1", 0, ""),
    ("worker codex full-access", b"0", 2, "request was refused"),
    (
        "worktree partial setup",
        b"2",
        3,
        "task/partial was created. Setup did not finish",
    ),
    (
        "worktree index skip-setup",
        b"4",
        3,
        "registered task/index",
    ),
    (
        "worker codex supervised",
        b"3",
        4,
        "project's agent sessions before retrying",
    ),
    // A worktree-only reply cannot confirm anything about this worker.
    (
        "worker codex supervised",
        b"2",
        4,
        "worker start is unconfirmed",
    ),
    // The desktop closes its write half after reading this request.
    (
        "worktree lost setup",
        b"",
        4,
        "`git branch --list task/lost` and `git worktree list` before retrying",
    ),
];

struct Fixture(Child, PathBuf);

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        let _ = fs::remove_file(self.1.join(HELPER_FILE));
        let _ = fs::remove_dir(&self.1);
    }
}

fn launch_fixture() -> ! {
    nix::unistd::setsid().unwrap();
    let installed = PathBuf::from(std::env::var_os(INSTALL).unwrap()).join(HELPER_FILE);
    let error = Command::new(installed)
        .args(["run-parent", COMMITMENT, "--"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", NAME, "--nocapture"])
        .env(ROLE, "agent")
        .exec();
    panic!("launch fixture could not exec the helper: {error}");
}

fn run_public_cli() {
    std::io::stdin().read_exact(&mut [0]).unwrap();
    let install = PathBuf::from(std::env::var_os(INSTALL).unwrap());
    let path = std::env::var_os("PATH").unwrap();
    assert!(
        std::env::split_paths(&path)
            .eq(std::iter::once(install).chain(std::env::split_paths(INHERITED_PATH)))
    );
    assert!(
        Command::new("sh")
            .args(["-c", "exit 0"])
            .status()
            .unwrap()
            .success()
    );
    for &(request, _, code, message) in REQUESTS {
        let output = Command::new("tauminus")
            .args(request.split(' '))
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap()
            .wait_with_output()
            .unwrap();
        assert_eq!(output.status.code(), Some(code), "{request}");
        assert_eq!(output.stdout.as_slice(), b"");
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert!(stderr.len() < 256 && stderr.contains(message), "{stderr:?}");
        assert_eq!(stderr.is_empty(), code == 0);
        if code == 3 {
            assert!(stderr.contains("`git worktree list`"));
        }
    }
}

#[test]
fn the_original_launch_accepts_its_child_and_refuses_a_separate_run() {
    match std::env::var(ROLE).as_deref() {
        Ok("launch") => launch_fixture(),
        Ok("agent") => return run_public_cli(),
        _ => {}
    }

    let executable = std::env::current_exe().unwrap();
    let install = nix::unistd::mkdtemp(Path::new("/tmp/tauminus-run-test-XXXXXX")).unwrap();
    fs::copy(HELPER, install.join(HELPER_FILE)).unwrap();
    let mut fixture = Fixture(
        Command::new(&executable)
            .args(["--exact", NAME, "--nocapture"])
            .env(ROLE, "launch")
            .env(INSTALL, &install)
            .env("PATH", INHERITED_PATH)
            .stdin(Stdio::piped())
            .spawn()
            .unwrap(),
        install,
    );
    if geteuid().is_root() {
        assert!(!fixture.0.wait().unwrap().success());
        return;
    }

    let pid = fixture.0.id();
    let until = Instant::now() + WAIT;
    let path = format!("/proc/{pid}/fd/{RUN_SOCKET_FD}");
    while fs::read_to_string(format!("/proc/{pid}/comm"))
        .ok()
        .as_deref()
        .map(str::trim_end)
        != Some(RUN_RECEIVER_READY)
    {
        assert!(
            Instant::now() < until && fixture.0.try_wait().unwrap().is_none(),
            "the wrapper did not publish its control socket"
        );
        std::thread::yield_now();
    }
    let mut wrong = UnixStream::connect(&path).unwrap();
    wrong.set_read_timeout(Some(WAIT)).unwrap();
    wrong.write_all(&[0; 16]).unwrap();
    assert_eq!(wrong.read(&mut [0]).unwrap(), 0);
    let mut control = UnixStream::connect(&path).unwrap();
    control.set_read_timeout(Some(WAIT)).unwrap();
    control.write_all(&TICKET).unwrap();

    let (probe, _peer) = UnixStream::pair().unwrap();
    if getsockopt(&probe, PeerPidfd).is_err() {
        assert_eq!(control.read(&mut [0]).unwrap(), 0);
        return;
    }
    let mut hello = vec![0; RUN_CHANNEL_HELLO.len()];
    control.read_exact(&mut hello).unwrap();
    assert_eq!(hello, RUN_CHANNEL_HELLO);

    let addr = SocketAddrUnix::new_abstract_name(
        format!("tauminus-run-v2-{}-{pid}", geteuid().as_raw()).as_bytes(),
    )
    .unwrap();
    let outsider = || {
        let sock = net::socket_with(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .unwrap();
        net::connect(&sock, &addr).unwrap();
        let stream = UnixStream::from(sock);
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        stream
    };
    // The connector shares the UID but belongs to a different session. Its
    // denial comes before the receiver's two-second wait for a request frame.
    let mut idle = outsider();
    let mut with_request = outsider();
    with_request.write_all(b"worker codex supervised").unwrap();
    control.write_all(b"A").unwrap();
    for peer in [&mut idle, &mut with_request] {
        let mut denied = [0];
        peer.read_exact(&mut denied).unwrap();
        assert_eq!(denied, *b"0");
    }

    fixture.0.stdin.take().unwrap().write_all(b"1").unwrap();
    for &(request, reply, _, _) in REQUESTS {
        let frame = format!("{request}\n");
        let mut actual = vec![0; frame.len()];
        control.read_exact(&mut actual).unwrap();
        assert_eq!(actual, frame.as_bytes());
        if reply.is_empty() {
            control.shutdown(std::net::Shutdown::Write).unwrap();
        } else {
            control.write_all(reply).unwrap();
        }
    }
    assert!(fixture.0.wait().unwrap().success());
    assert_eq!(control.read(&mut [0]).unwrap(), 0);
}
