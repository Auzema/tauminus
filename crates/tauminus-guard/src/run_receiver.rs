// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Linux transport for the two run operations. No command is executed from a request.
//! The original pane authenticates the desktop before it execs its reviewed program.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, IoSliceMut, Read, Write};
use std::os::fd::{AsFd, AsRawFd, OwnedFd, RawFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use nix::poll::{PollFd, PollFlags, poll};
use nix::sys::socket::{
    ControlMessageOwned, MsgFlags, UnixCredentials, getsockopt, recvmsg,
    sockopt::{PeerCredentials, PeerPidfd},
};
use rustix::net::{
    self, AddressFamily, RecvFlags, SendFlags, SocketAddrUnix, SocketFlags, SocketType, sockopt,
};
use rustix::process::{Pid, PidfdFlags, geteuid, getpid, getppid, pidfd_open};
use sha2::{Digest, Sha256};
use tauminus_domain::agent_journal::HELPER_FILE;
use tauminus_domain::agent_orchestration::request::{
    MAX_RUN_REQUEST, RUN_CHANNEL_HELLO, RUN_RECEIVER_READY, RUN_SOCKET_FD, RunOperation, RunOutcome,
};

const START: Duration = Duration::from_secs(15);
const FRAME: Duration = Duration::from_secs(2);
const INCOMPLETE: u8 = 3;
const UNCONFIRMED: u8 = 4;

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "no authenticated run channel",
    )
}

// Linux returns zero when the session leader is outside the caller's PID namespace.
fn session_id(process: Option<Pid>) -> io::Result<Pid> {
    use nix::unistd::{Pid as NixPid, getsid};
    let process = process.map(|pid| NixPid::from_raw(pid.as_raw_nonzero().get()));
    let session = getsid(process)?;
    visible_pid(session.as_raw())
}

fn visible_pid(raw: i32) -> io::Result<Pid> {
    Pid::from_raw(raw.max(0)).ok_or_else(refused)
}

// SO_PEERCRED can report PID zero for peers outside this PID namespace.
fn peer_credentials(socket: &impl AsFd) -> io::Result<(Pid, UnixCredentials)> {
    let peer = getsockopt(socket, PeerCredentials)?;
    if peer.uid() != geteuid().as_raw() {
        return Err(refused());
    }
    Ok((visible_pid(peer.pid())?, peer))
}

fn ready(fd: &impl AsFd, timeout: Duration) -> io::Result<bool> {
    let mut fds = [PollFd::new(fd.as_fd(), PollFlags::POLLIN)];
    let milliseconds = u16::try_from(timeout.as_millis()).unwrap_or(u16::MAX);
    Ok(poll(&mut fds, milliseconds)? != 0)
}

fn living(pidfd: &OwnedFd) -> io::Result<bool> {
    ready(pidfd, Duration::ZERO).map(|ended| !ended)
}

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("control"));
        let _ = fs::remove_dir(&self.0);
    }
}

/// Pin the filesystem socket inode while the pane still owns it. A self-connect
/// checks which listener the pinned inode reaches, even if the pathname changed.
fn listener() -> io::Result<(UnixListener, OwnedFd)> {
    let path = Path::new("/tmp").join(format!("tauminus-run-{}", crate::sys::random_hex(16)?));
    crate::sys::with_umask(0o077, || fs::create_dir(&path))?;
    let dir = Directory(path);
    let path = dir.0.join("control");
    let listener = crate::sys::with_umask(0o177, || UnixListener::bind(&path))?;
    let inode = rustix::fs::open(
        &path,
        rustix::fs::OFlags::PATH | rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::CLOEXEC,
        rustix::fs::Mode::empty(),
    )?;
    let anchor = rustix::io::fcntl_dupfd_cloexec(&inode, RUN_SOCKET_FD)?;
    if anchor.as_raw_fd() != RUN_SOCKET_FD {
        return Err(refused());
    }
    let probe = UnixStream::connect(format!("/proc/self/fd/{RUN_SOCKET_FD}"))?;
    let (server, _) = peer_credentials(&probe)?;
    if server != getpid() {
        return Err(refused());
    }
    // The probe is queued now. A foreign peer that arrived first cancels registration.
    listener.set_nonblocking(true)?;
    let (probe_peer, _) = listener.accept()?;
    let (peer, _) = peer_credentials(&probe_peer)?;
    if peer != getpid() {
        return Err(refused());
    }
    Ok((listener, anchor))
}

/// Only a commitment is part of the original tmux command. The ticket is
/// disclosed once, over the socket opened through the pinned pane descriptor.
fn desktop(listener: &UnixListener, commitment: &str) -> io::Result<UnixStream> {
    let deadline = Instant::now() + START;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || !ready(listener, remaining)? {
            return Err(refused());
        }
        let (mut stream, _) = listener.accept()?;
        if let Ok(ticket) = read_ticket(&mut stream, deadline.min(Instant::now() + FRAME))
            && crate::sys::hex(&Sha256::digest(ticket)) == commitment
        {
            return Ok(stream);
        }
    }
}

fn read_ticket(stream: &mut UnixStream, deadline: Instant) -> io::Result<[u8; 16]> {
    let mut ticket = [0; 16];
    let mut pending = ticket.as_mut_slice();
    while !pending.is_empty() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(refused());
        }
        stream.set_read_timeout(Some(remaining))?;
        match stream.read(pending) {
            Ok(0) => return Err(refused()),
            Ok(count) => pending = &mut pending[count..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(ticket)
}

/// The launch stays the session leader. The sidecar receives a connected
/// Unix stream on stdin, which it can neither reopen nor replace by pathname.
pub(crate) fn parent(commitment: &str, executable: &Path, args: &[OsString]) -> io::Result<()> {
    if geteuid().is_root()
        || getpid() != session_id(None)?
        || !executable.is_absolute()
        || commitment.len() != 64
        || !commitment
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(refused());
    }
    let installed = std::env::current_exe()?;
    if installed.file_name() != Some(OsStr::new(HELPER_FILE)) {
        return Err(refused());
    }
    let folder = installed.parent().ok_or_else(refused)?;
    let inherited = std::env::var_os("PATH").unwrap_or_else(|| OsString::from("/usr/bin:/bin"));
    let search = std::env::join_paths(
        std::iter::once(folder.to_owned()).chain(std::env::split_paths(&inherited)),
    )
    .map_err(|_| refused())?;
    let (listener, _anchor) = listener()?;
    let name = std::ffi::CString::new(RUN_RECEIVER_READY).map_err(|_| refused())?;
    nix::sys::prctl::set_name(&name)?;
    let control = desktop(&listener, commitment)?;
    // The original executable image identifies this sidecar even if its
    // installed pathname changes between checking the parent and spawning.
    let descriptor = OwnedFd::from(control);
    let mut child = Command::new("/proc/self/exe")
        .arg("run-receiver")
        .stdin(Stdio::from(descriptor))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let error = Command::new(executable)
        .args(args)
        .env("PATH", search)
        .env("TAUMINUS_RUN_EXEC", commitment)
        .exec();
    let _ = child.kill();
    let _ = child.wait();
    Err(error)
}

fn address(root: Pid) -> io::Result<SocketAddrUnix> {
    let name = format!(
        "tauminus-run-v2-{}-{}",
        geteuid().as_raw(),
        root.as_raw_nonzero()
    );
    Ok(SocketAddrUnix::new_abstract_name(name.as_bytes())?)
}

fn packet_socket(flags: SocketFlags) -> io::Result<OwnedFd> {
    Ok(net::socket_with(
        AddressFamily::UNIX,
        SocketType::SEQPACKET,
        flags | SocketFlags::CLOEXEC,
        None,
    )?)
}

enum RunPacket {
    Request(Vec<u8>),
    TruncatedControl,
}

fn receive(
    sender: &OwnedFd,
    root: Pid,
    rootfd: &OwnedFd,
    space: &mut [u8],
) -> io::Result<RunPacket> {
    let (pid, peer) = peer_credentials(sender)?;
    let peerfd = getsockopt(sender, PeerPidfd)?;
    // The pidfds still identify the same processes after looking up the
    // numeric session ID. Check again after the packet supplies its writer.
    let in_run = || -> io::Result<bool> {
        Ok(session_id(Some(pid))? == root && living(&peerfd)? && living(rootfd)?)
    };
    if !in_run()? || !ready(sender, FRAME)? {
        return Err(refused());
    }
    let packet = read_packet(sender, peer, space)?;
    if matches!(&packet, RunPacket::Request(_)) && !in_run()? {
        return Err(refused());
    }
    Ok(packet)
}

fn read_packet(sender: &OwnedFd, peer: UnixCredentials, space: &mut [u8]) -> io::Result<RunPacket> {
    let mut buf = [0; MAX_RUN_REQUEST];
    let mut iov = [IoSliceMut::new(&mut buf)];
    let msg = recvmsg::<()>(
        sender.as_raw_fd(),
        &mut iov,
        Some(space),
        MsgFlags::MSG_CMSG_CLOEXEC | MsgFlags::MSG_DONTWAIT,
    )?;
    if msg.flags.contains(MsgFlags::MSG_CTRUNC) {
        // Linux may already have installed rights that cmsgs() cannot enumerate.
        // Retiring this sidecar closes every descriptor before accepting another request.
        return Ok(RunPacket::TruncatedControl);
    }
    let bytes = msg.bytes;
    let mut valid = bytes != 0 && !msg.flags.contains(MsgFlags::MSG_TRUNC);
    let mut writer = None;
    for control in msg.cmsgs()? {
        match control {
            ControlMessageOwned::ScmCredentials(cred) if writer.is_none() => writer = Some(cred),
            ControlMessageOwned::ScmRights(rights) => {
                valid = false;
                for fd in rights {
                    let _ = nix::unistd::close(fd);
                }
            }
            _ => valid = false,
        }
    }
    if !valid || writer != Some(peer) {
        return Err(refused());
    }
    let packet = &buf[..bytes];
    RunOperation::parse(packet).ok_or_else(refused)?;
    Ok(RunPacket::Request(packet.to_vec()))
}

/// No registration or dispatch operation is accepted on this ingress. A
/// single request fits a packet and one caller waits for its desktop reply.
pub(crate) fn receiver() -> io::Result<()> {
    let root = getppid().ok_or_else(refused)?;
    if geteuid().is_root() || root != session_id(None)? {
        return Err(refused());
    }
    // No receiver becomes ready unless this kernel can pin each request's peer.
    let (probe, _other) = UnixStream::pair()?;
    drop(getsockopt(&probe, PeerPidfd)?);
    let rootfd = pidfd_open(root, PidfdFlags::empty())?;
    // A normal CLI may exec a set-id program and lose its death signal.
    // The root pidfd remains the independent lifetime check.
    nix::sys::prctl::set_pdeathsig(nix::sys::signal::Signal::SIGTERM)?;
    if getppid() != Some(root) || !living(&rootfd)? {
        return Err(refused());
    }
    let descriptor = io::stdin().as_fd().try_clone_to_owned()?;
    let mut control = UnixStream::from(descriptor);
    control.set_read_timeout(Some(START))?;
    control.set_write_timeout(Some(FRAME))?;
    let local = packet_socket(SocketFlags::empty())?;
    sockopt::set_socket_passcred(&local, true)?;
    net::bind(&local, &address(root)?)?;
    net::listen(&local, 4)?;
    control.write_all(RUN_CHANNEL_HELLO)?;
    let mut activate = [0];
    control.read_exact(&mut activate)?;
    if activate != *b"A" || !living(&rootfd)? {
        return Err(refused());
    }
    // SCM_MAX_FD from unix(7), plus the enabled packet-writer credentials.
    let mut space = nix::cmsg_space!(UnixCredentials, [RawFd; 253]);
    loop {
        let mut fds = [
            PollFd::new(local.as_fd(), PollFlags::POLLIN),
            PollFd::new(control.as_fd(), PollFlags::POLLIN),
            PollFd::new(rootfd.as_fd(), PollFlags::POLLIN),
        ];
        poll(&mut fds, nix::poll::PollTimeout::NONE)?;
        if fds[1..]
            .iter()
            .any(|fd| !fd.revents().is_some_and(|events| events.is_empty()))
        {
            return Ok(());
        }
        let sender = net::accept_with(&local, SocketFlags::CLOEXEC)?;
        let mut packet = match receive(&sender, root, &rootfd, &mut space) {
            Ok(RunPacket::Request(packet)) => packet,
            Ok(RunPacket::TruncatedControl) => {
                send_answer(&sender, RunOutcome::Refused);
                return Ok(());
            }
            Err(_) => {
                // Consume an unread packet so closing the socket preserves the refusal.
                let _ = net::recv(&sender, &mut [0_u8; 1][..], RecvFlags::DONTWAIT);
                send_answer(&sender, RunOutcome::Refused);
                continue;
            }
        };
        packet.push(b'\n');
        if !living(&rootfd).unwrap_or(false) {
            send_answer(&sender, RunOutcome::Refused);
            return Ok(());
        }
        if let Err(error) = control.write_all(&packet) {
            // The delimiter is the last byte. An incomplete write cannot dispatch the frame.
            send_answer(&sender, RunOutcome::Refused);
            return Err(error);
        }
        let answer = desktop_answer(&mut control, &rootfd);
        send_answer(
            &sender,
            answer.as_ref().copied().unwrap_or(RunOutcome::Unconfirmed),
        );
        answer?;
    }
}

fn send_answer(sender: &OwnedFd, outcome: RunOutcome) {
    let _ = net::send(
        sender,
        &[outcome as u8],
        SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
    );
}

/// The Git and SSH adapters own their per-operation deadlines. A reviewed sequence
/// can outlive any one command, but never the original parent or its desktop channel.
fn desktop_answer(control: &mut UnixStream, rootfd: &impl AsFd) -> io::Result<RunOutcome> {
    let mut fds = [
        PollFd::new(control.as_fd(), PollFlags::POLLIN),
        PollFd::new(rootfd.as_fd(), PollFlags::POLLIN),
    ];
    poll(&mut fds, nix::poll::PollTimeout::NONE)?;
    if !fds[1].revents().is_some_and(|events| events.is_empty()) {
        return Err(refused());
    }
    let mut answer = [0; 2];
    let count = control.read(&mut answer)?;
    RunOutcome::parse(&answer[..count]).ok_or_else(refused)
}

/// Called by a CLI child of the launched session. It has no choice of parent,
/// host, checkout or control endpoint.
fn request(packet: &[u8]) -> io::Result<(RunOperation, RunOutcome)> {
    let operation = RunOperation::parse(packet).ok_or_else(refused)?;
    let sock = packet_socket(SocketFlags::NONBLOCK)?;
    net::connect(&sock, &address(session_id(None)?)?)?;
    let (peer, _) = peer_credentials(&sock)?;
    if session_id(Some(peer))? != session_id(None)? {
        return Err(refused());
    }
    if net::send(&sock, packet, SendFlags::NOSIGNAL)? != packet.len() {
        return Err(refused());
    }
    // Once the packet has been sent, even a lost or malformed answer can follow a mutation.
    Ok((operation, receiver_answer(&sock)))
}

fn receiver_answer(sock: &OwnedFd) -> RunOutcome {
    let mut fds = [PollFd::new(sock.as_fd(), PollFlags::POLLIN)];
    let mut answer = [0; 2];
    if poll(&mut fds, nix::poll::PollTimeout::NONE).is_ok()
        && let Ok((_, count)) = net::recv(sock, &mut answer[..], RecvFlags::DONTWAIT)
        && let Some(outcome) = RunOutcome::parse(&answer[..count])
    {
        return outcome;
    }
    RunOutcome::Unconfirmed
}

pub(crate) fn request_exit(packet: &[u8]) -> ExitCode {
    let Ok((operation, outcome)) = request(packet) else {
        return crate::run_exit(false);
    };
    match (outcome, operation) {
        (RunOutcome::Completed, _) => ExitCode::SUCCESS,
        (RunOutcome::Refused, _) => crate::run_exit(false),
        (
            RunOutcome::SetupIncomplete,
            RunOperation::CreateWorktree {
                name,
                run_setup: true,
            },
        ) => {
            crate::say(
                io::stderr(),
                format_args!(
                    "Worktree task/{name} was created. Setup did not finish. Run `git worktree list` to locate the checkout before retrying."
                ),
            );
            ExitCode::from(INCOMPLETE)
        }
        (RunOutcome::CheckoutIncomplete, RunOperation::CreateWorktree { name, .. }) => {
            crate::say(
                io::stderr(),
                format_args!(
                    "Git registered task/{name}. Checkout did not finish. Run `git worktree list` and inspect the checkout before retrying."
                ),
            );
            ExitCode::from(INCOMPLETE)
        }
        (_, RunOperation::CreateWorktree { name, .. }) => {
            crate::say(
                io::stderr(),
                format_args!(
                    "Worktree creation is unconfirmed. Run `git branch --list task/{name}` and `git worktree list` before retrying."
                ),
            );
            ExitCode::from(UNCONFIRMED)
        }
        (_, RunOperation::StartWorker { cli, .. }) => {
            crate::say(
                io::stderr(),
                format_args!(
                    "The {} worker start is unconfirmed. Check this project's agent sessions before retrying.",
                    cli.id()
                ),
            );
            ExitCode::from(UNCONFIRMED)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_truncated_credential_header_retires_the_receiver() {
        let (client, server) = UnixStream::pair().unwrap();
        sockopt::set_socket_passcred(&server, true).unwrap();
        let server = OwnedFd::from(server);
        let (_, peer) = peer_credentials(&server).unwrap();
        net::send(&client, b"worker codex supervised", SendFlags::NOSIGNAL).unwrap();
        assert!(matches!(
            read_packet(&server, peer, &mut []),
            Ok(RunPacket::TruncatedControl)
        ));
    }

    #[test]
    fn peer_process_and_session_ids_must_be_visible_in_this_namespace() {
        for raw in [0, -1] {
            assert_eq!(
                visible_pid(raw).unwrap_err().kind(),
                io::ErrorKind::PermissionDenied
            );
        }
        assert_eq!(
            visible_pid(getpid().as_raw_nonzero().get()).unwrap(),
            getpid()
        );
    }

    #[test]
    fn registration_reads_one_ticket_before_its_deadline() {
        let (mut receiver, mut sender) = UnixStream::pair().unwrap();
        let ticket = [7; 16];
        sender.write_all(&ticket).unwrap();
        assert!(read_ticket(&mut receiver, Instant::now()).is_err());
        assert_eq!(
            read_ticket(&mut receiver, Instant::now() + FRAME).unwrap(),
            ticket
        );
    }

    #[test]
    fn a_pending_desktop_answer_ends_with_its_parent_or_channel() {
        let (mut control, mut desktop) = UnixStream::pair().unwrap();
        let (parent, parent_exit) = UnixStream::pair().unwrap();
        for outcome in [
            RunOutcome::Completed,
            RunOutcome::Refused,
            RunOutcome::SetupIncomplete,
            RunOutcome::Unconfirmed,
            RunOutcome::CheckoutIncomplete,
        ] {
            desktop.write_all(&[outcome as u8]).unwrap();
            assert_eq!(desktop_answer(&mut control, &parent).unwrap(), outcome);
        }
        desktop.write_all(b"?").unwrap();
        assert!(desktop_answer(&mut control, &parent).is_err());
        desktop.write_all(b"10").unwrap();
        assert!(desktop_answer(&mut control, &parent).is_err());
        drop(parent_exit);
        assert!(desktop_answer(&mut control, &parent).is_err());

        let (live_parent, _keep_alive) = UnixStream::pair().unwrap();
        drop(desktop);
        assert!(desktop_answer(&mut control, &live_parent).is_err());
    }

    #[test]
    fn a_malformed_or_lost_receiver_reply_leaves_the_sent_request_unconfirmed() {
        let (client, mut receiver) = UnixStream::pair().unwrap();
        let client = OwnedFd::from(client);
        for malformed in [b"10".as_slice(), b"?"] {
            receiver.write_all(malformed).unwrap();
            assert_eq!(receiver_answer(&client), RunOutcome::Unconfirmed);
        }
        drop(receiver);
        assert_eq!(receiver_answer(&client), RunOutcome::Unconfirmed);
    }

    #[test]
    fn reviewed_setup_can_span_multiple_command_deadlines() {
        let (mut control, mut desktop) = UnixStream::pair().unwrap();
        let (parent, _keep_alive) = UnixStream::pair().unwrap();
        let step = Duration::from_millis(10);
        control.set_read_timeout(Some(step)).unwrap();
        std::thread::scope(|scope| {
            let (send, result) = std::sync::mpsc::channel();
            scope.spawn(move || send.send(desktop_answer(&mut control, &parent)).unwrap());
            let start = Instant::now();
            assert!(matches!(
                result.recv_timeout(step * 4),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
            assert!(start.elapsed() >= step * 4);
            desktop.write_all(b"1").unwrap();
            assert_eq!(
                result.recv_timeout(FRAME).unwrap().unwrap(),
                RunOutcome::Completed
            );
        });
    }
}
