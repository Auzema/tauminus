// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `tauminus-guard check`: what an agent's pre-tool hook runs, once per tool
//! call (ADR 0045, "The check"). It sends one request to the broker and
//! allows only on a verdict that says so. Every other path denies: no
//! socket, a socket or folder of another user, a broker of another user, a
//! deadline, a reply that does not parse.
//!
//! The command never reaches a shell, an argument list, a log or the
//! spool: it travels as a JSON string to the broker and nowhere else. The
//! spool keeps its SHA-256.

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::reason::Reason;
use crate::spool::Spool;
use crate::sys::{self, Unsafe};
use crate::wire::{
    self, Choice, Key, MAX_COMMAND, MAX_CWD, Num, PROTOCOL, Reply, Request, SOCKET_FRAME, Text,
};

/// Most bytes of hook input read from stdin.
pub(crate) const MAX_INPUT: usize = 1 << 20;
/// From the hook input read to the request written.
pub(crate) const CONNECT: Duration = Duration::from_secs(2);
/// From start to the verdict read.
pub(crate) const TOTAL: Duration = Duration::from_secs(310);
/// From the deny decision to the spool record written.
pub(crate) const SPOOL_WRITE: Duration = Duration::from_secs(1);
/// What the check keeps back from the `CONNECT` window for printing its
/// denial and exiting, so the process has exited by `CONNECT` after the
/// input was read.
pub(crate) const EXIT_MARGIN: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Args {
    pub(crate) socket: PathBuf,
    pub(crate) spool: PathBuf,
    pub(crate) probe: bool,
    pub(crate) revision: Option<Num>,
}

/// What the check read from its environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Env {
    /// `TAUMINUS_AGENT`, `None` when unset or not UTF-8.
    pub(crate) agent: Option<String>,
    pub(crate) session: Session,
}

/// `TAUMINUS_SESSION`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Session {
    #[default]
    Unset,
    Set(String),
    /// Set to bytes that are not UTF-8.
    NotText,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Outcome {
    Allow,
    AllowAt(u64),
    Deny(Reason),
}

/// The fields a `PreToolUse` input carries for a shell tool. Other fields
/// are ignored; a repeated one is an error.
#[derive(Deserialize)]
struct HookInput {
    cwd: String,
    tool_input: ToolInput,
}

#[derive(Deserialize)]
struct ToolInput {
    command: String,
}

/// Runs the check. A deny the broker never recorded goes to the spool.
pub(crate) fn run(args: &Args, stdin: impl Read + Send + 'static, env: &Env) -> Outcome {
    run_with(args, stdin, env, lookup, |spool, record| {
        // A failed write loses the record; the denial stands either way.
        let _ = spool.append(
            record.agent.as_ref(),
            record.session.as_ref(),
            record.request.as_ref(),
            record.reason,
            record.command.as_deref(),
            record.deadline,
        );
    })
}

/// A denial for the spool.
pub(crate) struct Record {
    pub(crate) session: Option<Key>,
    pub(crate) request: Option<Key>,
    pub(crate) agent: Option<Key>,
    pub(crate) reason: Reason,
    pub(crate) command: Option<String>,
    /// When the write gives up its lock wait, and the check stops waiting
    /// for it.
    pub(crate) deadline: Instant,
}

/// How the check finds the socket: the folder and the socket in it. A test
/// passes a slow one.
type Lookup = fn(&Path, u32) -> Result<(), Reason>;

/// [`run`] with the socket lookup and the spool write passed in, so a test
/// can stall them. The write runs in a thread and the check waits for it
/// until `SPOOL_WRITE` after the deny decision: a hung home folder can stall
/// `fsync` or a rename for as long as it likes, and the denial must still be
/// printed in time. A denial made before the verdict was awaited also stops
/// waiting at the one `CONNECT` deadline that started when the input was
/// read, so a slow lookup leaves the spool only what is left of the 2 s. A
/// write left behind dies with the process.
fn run_with(
    args: &Args,
    stdin: impl Read + Send + 'static,
    env: &Env,
    find: Lookup,
    write: impl FnOnce(Spool, Record) + Send + 'static,
) -> Outcome {
    let start = Instant::now();
    let agent = env.agent.as_deref().and_then(Key::new);
    let probe_only = args.probe && args.revision.is_none();
    let request = if probe_only {
        None
    } else {
        sys::random_hex(16).ok().and_then(|value| Key::new(&value))
    };
    let mut budget = SpoolBudget::default();
    let (outcome, command) = decide(args, stdin, env, request.as_ref(), start, &mut budget, find);
    if let Outcome::Deny(reason) = outcome
        && !probe_only
        && !budget.broker_spooling
        && let Some(spool) = Spool::new(&args.spool)
    {
        let deadline = budget.write_by.map_or_else(
            || Instant::now() + SPOOL_WRITE,
            |budget| (Instant::now() + SPOOL_WRITE).min(budget),
        );
        let (finished, done) = mpsc::sync_channel::<()>(1);
        let record = Record {
            agent,
            session: match &env.session {
                Session::Set(value) => Key::new(value),
                _ => None,
            },
            request,
            reason,
            command,
            deadline,
        };
        thread::spawn(move || {
            write(spool, record);
            let _ = finished.send(());
        });
        let _ = done.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
    outcome
}

/// The queue-overflow writer owns its fallback; every other real denial is
/// spooled by the hook, including a deny with a successfully recorded proposal.
#[derive(Default)]
struct SpoolBudget {
    write_by: Option<Instant>,
    receipt_by: Option<Instant>,
    broker_spooling: bool,
}

/// Decides the outcome. `budget` is set to the end of the connect window,
/// `CONNECT` less `EXIT_MARGIN` from the input read, and cleared again when
/// the outcome comes from a verdict wait, which has its own `TOTAL`.
fn decide(
    args: &Args,
    stdin: impl Read + Send + 'static,
    env: &Env,
    request_key: Option<&Key>,
    start: Instant,
    budget: &mut SpoolBudget,
    find: Lookup,
) -> (Outcome, Option<String>) {
    let probe_only = args.probe && args.revision.is_none();
    let total = start + if args.probe { CONNECT } else { TOTAL };
    let Some(input) = read_input(stdin, total) else {
        return (Outcome::Deny(Reason::BadInput), None);
    };
    let connect = Instant::now() + CONNECT.saturating_sub(EXIT_MARGIN);
    budget.write_by = Some(connect);
    let call = if probe_only {
        None
    } else {
        match serde_json::from_slice::<HookInput>(&input) {
            Ok(hook) => Some((hook.cwd, hook.tool_input.command)),
            Err(_) => return (Outcome::Deny(Reason::BadInput), None),
        }
    };
    let command = call.as_ref().map(|(_, command)| command.clone());
    let deny = |reason| (Outcome::Deny(reason), command.clone());
    let fields = match call {
        Some((cwd, command)) => {
            if command.len() > MAX_COMMAND || cwd.len() > MAX_CWD {
                return deny(Reason::TooLong);
            }
            match (Text::new(cwd), Text::new(command)) {
                (Some(cwd), Some(command)) => Some((cwd, command)),
                _ => return deny(Reason::TooLong),
            }
        }
        None => None,
    };
    let Some(agent) = env.agent.as_deref().and_then(Key::new) else {
        return deny(Reason::NoAgent);
    };
    let session = match &env.session {
        Session::Unset => None,
        Session::Set(text) => match Key::new(text) {
            Some(key) => Some(key),
            None => return deny(Reason::BadSession),
        },
        Session::NotText => return deny(Reason::BadSession),
    };
    let request = if args.probe {
        Request::Probe {
            protocol: Num(PROTOCOL),
            agent,
            session,
            expected_revision: args.revision,
        }
    } else if let Some((cwd, command)) = fields {
        let Some(request) = request_key.cloned() else {
            return deny(Reason::RecordingFailed);
        };
        Request::Check {
            protocol: Num(PROTOCOL),
            expected_revision: args.revision,
            request,
            agent,
            session,
            cwd,
            command,
        }
    } else {
        return deny(Reason::BadInput);
    };
    let asked = ask(&args.socket, &request, connect, total, find, budget);
    // Anything that came from the verdict wait, a broker's verdict or none,
    // has the `TOTAL` for its wait and a spool budget of its own: the window
    // may be long gone when a `broker-full` or a `bad-request` arrives.
    if matches!(asked, Ok(_) | Err(Reason::NoVerdict)) {
        budget.write_by = budget.receipt_by;
    }
    let outcome = match asked {
        Ok(outcome) => outcome,
        Err(reason) => Outcome::Deny(reason),
    };
    (outcome, command)
}

/// Reads stdin in a thread, so a CLI that never closes it costs at most the
/// check's total deadline. `None` past `MAX_INPUT`, on a read error or at
/// the deadline.
fn read_input(stdin: impl Read + Send + 'static, deadline: Instant) -> Option<Vec<u8>> {
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let mut input = Vec::new();
        let result = stdin
            .take(MAX_INPUT as u64 + 1)
            .read_to_end(&mut input)
            .ok()
            .filter(|_| input.len() <= MAX_INPUT)
            .map(|_| input);
        let _ = send.send(result);
    });
    receive
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .ok()
        .flatten()
}

/// The folder and socket rules of the check, on `uid`'s behalf.
fn lookup(socket: &Path, uid: u32) -> Result<(), Reason> {
    let folder = socket
        .parent()
        .filter(|_| socket.is_absolute())
        .ok_or(Reason::FolderUnsafe)?;
    // No folder means no broker ever ran here for this user.
    sys::check_folder(folder, uid).map_err(|error| match error {
        Unsafe::Missing => Reason::NoBroker,
        Unsafe::WrongType | Unsafe::WrongOwner | Unsafe::WrongMode => Reason::FolderUnsafe,
    })?;
    sys::check_socket(socket, uid).map_err(|error| match error {
        Unsafe::Missing => Reason::NoBroker,
        Unsafe::WrongType | Unsafe::WrongOwner | Unsafe::WrongMode => Reason::WrongSocketOwner,
    })
}

/// Sends `request` and reads the verdict. The lookup, the connect and the
/// write share the `connect` deadline; the verdict read ends at `total`.
fn ask(
    socket: &Path,
    request: &Request,
    connect: Instant,
    total: Instant,
    find: Lookup,
    budget: &mut SpoolBudget,
) -> Result<Outcome, Reason> {
    let uid = sys::euid();
    let stream = connect_by(socket, uid, connect, find)?;
    // Who listens, as opposed to who owns the path: nothing is written to a
    // peer of another user.
    match sys::peer_uid(&stream) {
        Ok(peer) if peer == uid => {}
        _ => return Err(Reason::WrongBroker),
    }
    let frame = wire::encode(request, SOCKET_FRAME).ok_or(Reason::TooLong)?;
    let written = Deadline::new(&stream, connect).write_all(&frame);
    if let Err(error) = written
        && matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        )
    {
        return Err(Reason::ConnectTimeout);
    }
    // A broker that refuses a call unread (`broker-full`) closes before the
    // write ends; its verdict is still in this end's buffer.
    let body = wire::read_frame(&mut Deadline::new(&stream, total), SOCKET_FRAME)
        .map_err(|_| Reason::NoVerdict)?;
    match wire::parse::<Reply>(&body).map_err(|_| Reason::NoVerdict)? {
        Reply::Verdict {
            decision: Choice::Allow,
            reason,
            broker_spooling: false,
            revision,
        } if reason.as_str().is_empty() => {
            let Request::Check {
                request,
                expected_revision,
                ..
            } = request
            else {
                if let Request::Probe {
                    expected_revision: Some(Num(expected)),
                    ..
                } = request
                {
                    let Some(Num(current)) = revision.filter(|r| r.0 != 0) else {
                        return Err(Reason::NoVerdict);
                    };
                    if *expected != current {
                        return Ok(Outcome::Deny(Reason::PolicyChanged));
                    }
                    return Ok(Outcome::AllowAt(current));
                }
                return Ok(Outcome::Allow);
            };
            if let Some(Num(expected)) = expected_revision {
                let Some(Num(current)) = revision.filter(|r| r.0 != 0) else {
                    return Err(Reason::NoVerdict);
                };
                if *expected != 0 && *expected != current {
                    return Ok(Outcome::Deny(Reason::PolicyChanged));
                }
            }
            let deadline = (Instant::now() + SPOOL_WRITE).min(total);
            budget.receipt_by = Some(deadline);
            let mut socket = Deadline::new(&stream, deadline);
            for stage in [wire::ReceiptStage::Candidate, wire::ReceiptStage::Release] {
                let ready = wire::read_frame(&mut socket, SOCKET_FRAME)
                    .and_then(|body| wire::parse::<wire::ReceiptReady>(&body));
                match ready {
                    Ok(ready)
                        if ready.request == *request
                            && ready.stage == stage
                            && ready.revision == revision =>
                    {
                        if !ready.ready {
                            budget.broker_spooling = true;
                            return Ok(Outcome::Deny(Reason::RecordingFailed));
                        }
                    }
                    _ => return Ok(Outcome::Deny(Reason::RecordingFailed)),
                }
                // The first message requests activation; only the second,
                // after the broker confirmed its sync, accepts the release.
                let receipt = wire::HookReceipt {
                    stage,
                    request: request.clone(),
                    decision: Choice::Allow,
                };
                if wire::write_frame(&mut socket, &receipt, SOCKET_FRAME).is_err() {
                    return Ok(Outcome::Deny(Reason::RecordingFailed));
                }
            }
            Ok(revision.map_or(Outcome::Allow, |Num(revision)| Outcome::AllowAt(revision)))
        }
        Reply::Verdict {
            decision: Choice::Deny,
            reason,
            broker_spooling: owned,
            ..
        } => match Reason::from_id(reason.as_str()) {
            Some(reason) if reason.broker_sends() => {
                budget.broker_spooling = owned;
                Ok(Outcome::Deny(reason))
            }
            _ => Err(Reason::NoVerdict),
        },
        Reply::Verdict { .. } => Err(Reason::NoVerdict),
    }
}

/// Looks the socket up and connects in a thread. A blocking `connect` to a
/// full backlog has no timeout of its own, and a lookup on a slow folder has
/// none either, so one deadline covers both.
fn connect_by(
    socket: &Path,
    uid: u32,
    deadline: Instant,
    find: Lookup,
) -> Result<UnixStream, Reason> {
    let (send, receive) = mpsc::sync_channel(1);
    let path = socket.to_path_buf();
    thread::spawn(move || {
        let found = find(&path, uid).and_then(|()| {
            UnixStream::connect(&path).map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    Reason::NoBroker
                } else {
                    Reason::BrokerGone
                }
            })
        });
        let _ = send.send(found);
    });
    receive
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .unwrap_or(Err(Reason::ConnectTimeout))
}

/// Reads and writes on a stream that give up at one deadline for the whole
/// transfer, not per call, so a peer that trickles bytes cannot stretch it.
pub(crate) struct Deadline<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
}

impl<'a> Deadline<'a> {
    pub(crate) fn new(stream: &'a UnixStream, deadline: Instant) -> Self {
        Self { stream, deadline }
    }

    fn remaining(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            Err(io::Error::from(io::ErrorKind::TimedOut))
        } else {
            Ok(left)
        }
    }
}

impl Read for Deadline<'_> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        (&mut &*self.stream).read(buffer)
    }
}

impl Write for Deadline<'_> {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        (&mut &*self.stream).write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
