// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The holder's one loop. It waits in `poll` for the program, its clients
//! and signals, and wakes for nothing else unless something has a deadline.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::net::UnixStream;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::{Duration, Instant};

use nix::errno::Errno;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::Signal as Kill;
use tauminus_domain::TerminalSize;
use tauminus_domain::hold::{
    Attach, Attached, Control, Decoder, Details, Exit, Frame, Greeting, HeldId, Hello, INPUT_QUEUE,
    Info, Launch, Nonce, Resume, Role, Secret, SessionState, Side, Signal, StartFailure, Upgrade,
    VERSIONS, feature, input_cost,
};

use super::carry::{
    self, Core, InputId, InputState, Parts, QueuedState, SenderState, Session, State,
};
use super::place::{Ending, Files, Place, Record, now_ms};
use super::pty::{Pty, reap};
use super::signals::{self, Came, Signals};
use super::start::last_fault;
use super::stream::{Output, READ, Sent, View};
use super::upgrade::{self, Given, Hands};
use crate::sys;

/// Connections at once. The app has one, and a view of a few more.
const CLIENTS: usize = 16;
/// How long a connection may take to prove itself.
const GREETING: Duration = Duration::from_secs(10);
/// How long a new holder waits for the app that started it.
const UNUSED: Duration = Duration::from_secs(10);
/// How long the program's last output is read after it ended. Something it
/// left behind may keep the terminal open for ever.
const DRAIN: Duration = Duration::from_millis(50);
/// The same while there is still something to read at every look.
const LONGEST_DRAIN: Duration = Duration::from_secs(1);
/// How long to leave new connections alone when there is no room for one.
const NO_ROOM: Duration = Duration::from_secs(1);
/// Connections that did not prove themselves yet. More than this replace the
/// oldest, so they cannot keep the app out.
const UNPROVEN: usize = 8;
/// How long a program may take to end when it is told to.
const GRACE: Duration = Duration::from_secs(1);
/// How long the last screen waits for the user.
const KEEP: Duration = Duration::from_hours(7 * 24);
/// How long the output stays as it is once the program ended and nobody
/// looks: a client whose connection broke comes back for the rest of it.
const LINGER: Duration = Duration::from_secs(30);
/// How long the program waits for the app after an update of this. Its output
/// would otherwise push out what the app still needs.
const RETURN: Duration = Duration::from_secs(2);
/// The most a client is told of an update that failed.
const REASON: usize = 256;
/// Frames a client can be owed besides output. One that asks and does not
/// read is dropped.
const OWED: usize = 64;

/// A test starts one with shorter waits.
#[derive(Debug, Clone, Copy)]
pub(super) struct Waits {
    pub(super) unused: Duration,
    pub(super) keep: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            unused: UNUSED,
            keep: KEEP,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    /// Nothing came yet.
    New,
    /// `HELLO` was exchanged with these nonces.
    Met {
        client: Nonce,
        holder: Nonce,
    },
    Proven(Role),
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "separate facts, true in any combination"
)]
struct Client {
    stream: UnixStream,
    since: Instant,
    stage: Stage,
    incoming: Decoder,
    /// The frame on its way, and how much of it is gone.
    out: Vec<u8>,
    out_at: usize,
    owed: VecDeque<Frame>,
    view: Option<View>,
    /// The device, once attached.
    device: Option<[u8; 16]>,
    told_exit: bool,
    /// The release it wants this holder to become.
    wants: Option<Upgrade>,
    /// It waits to hear that this failed.
    asked: bool,
    /// Closes when what it is owed is written.
    leaving: bool,
    /// It reads nothing more. What it sent before may still be here.
    deaf: bool,
    gone: bool,
}

impl Client {
    fn owe(&mut self, frame: Frame) {
        if self.deaf {
            return;
        }
        if self.owed.len() >= OWED {
            self.gone = true;
        } else {
            self.owed.push_back(frame);
        }
    }

    /// Says that this end goes, after what it is owed. Does not wait for it.
    fn say_goodbye(&mut self, retry: bool, input: &Input) {
        let input = input.taken(self.device);
        self.owe(Frame::GoAway { retry, input });
        while !self.flush() {
            let Some(frame) = self.owed.pop_front() else {
                break;
            };
            self.out = frame.encode();
        }
    }

    fn role(&self) -> Option<Role> {
        match self.stage {
            Stage::Proven(role) => Some(role),
            _ => None,
        }
    }

    /// Writes until the socket is full. Returns whether anything was left to
    /// write.
    fn flush(&mut self) -> bool {
        while self.out_at < self.out.len() && !self.deaf {
            match self.stream.write(&self.out[self.out_at..]) {
                Ok(0) => self.deaf = true,
                Ok(n) => self.out_at += n,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return true,
                Err(_) => self.deaf = true,
            }
        }
        self.out.clear();
        self.out_at = 0;
        false
    }
}

/// The input of one device. Each numbers its own, so one that takes control
/// need not know what another sent.
#[derive(Debug)]
struct Sender {
    device: [u8; 16],
    /// The last number taken into the queue.
    taken: u64,
    /// The last one the program's terminal took.
    done: u64,
    queued: usize,
}

/// Keys for the program, in the order they came.
#[derive(Debug, Default)]
struct Input {
    /// What is being written now, without anything between its parts.
    current: Vec<u8>,
    at: usize,
    /// The input `current` completes, if it came from a client.
    number: Option<([u8; 16], u64)>,
    /// Replies to the program's own questions go before keys.
    replies: String,
    queue: VecDeque<([u8; 16], u64, Vec<u8>)>,
    /// The newest last.
    senders: Vec<Sender>,
}

impl Input {
    /// The devices remembered. An older one starts again from 0.
    const SENDERS: usize = 16;

    fn is_empty(&self) -> bool {
        self.at == self.current.len() && self.replies.is_empty() && self.queue.is_empty()
    }

    fn sender(&self, device: [u8; 16]) -> Option<&Sender> {
        self.senders.iter().find(|sender| sender.device == device)
    }

    fn taken(&self, device: Option<[u8; 16]>) -> u64 {
        device
            .and_then(|device| self.sender(device))
            .map_or(0, |sender| sender.taken)
    }

    /// False when this device sent more than it may before the program took
    /// it.
    fn push(&mut self, device: [u8; 16], number: u64, bytes: Vec<u8>) -> bool {
        let known = self.senders.iter().position(|s| s.device == device);
        let index = known.unwrap_or_else(|| {
            if self.senders.len() >= Self::SENDERS {
                let idle = self.senders.iter().position(|s| s.queued == 0);
                self.senders.remove(idle.unwrap_or(0));
            }
            self.senders.push(Sender {
                device,
                taken: 0,
                done: 0,
                queued: 0,
            });
            self.senders.len() - 1
        });
        let sender = &mut self.senders[index];
        // One it sends again after a lost connection was taken.
        if number <= sender.taken {
            return true;
        }
        let cost = input_cost(bytes.len());
        if sender.queued + cost > INPUT_QUEUE {
            return false;
        }
        sender.taken = number;
        sender.queued += cost;
        self.queue.push_back((device, number, bytes));
        true
    }

    /// Writes to the program until it stops reading. Returns whether it took
    /// an input whole.
    fn write(&mut self, pty: &Pty) -> bool {
        let mut done = false;
        loop {
            if self.at == self.current.len() {
                if let Some((device, number)) = self.number.take()
                    && let Some(sender) = self.senders.iter_mut().find(|s| s.device == device)
                {
                    sender.done = number;
                    sender.queued = sender.queued.saturating_sub(input_cost(self.current.len()));
                    done = true;
                }
                self.at = 0;
                if !self.replies.is_empty() {
                    self.current = std::mem::take(&mut self.replies).into_bytes();
                } else if let Some((device, number, bytes)) = self.queue.pop_front() {
                    self.current = bytes;
                    self.number = Some((device, number));
                } else {
                    self.current = Vec::new();
                    return done;
                }
                continue;
            }
            match pty.write(&self.current[self.at..]) {
                Ok(0) => return done,
                Ok(n) => self.at += n,
                Err(_) => {
                    // Nobody reads this terminal any more.
                    self.at = self.current.len();
                }
            }
        }
    }

    /// Puts the bytes of this in `parts`.
    fn save(&self, parts: &mut Parts) -> InputState {
        let mut bytes = self.current.clone();
        for (.., input) in &self.queue {
            bytes.extend_from_slice(input);
        }
        parts.put("input", bytes);
        InputState {
            current: self.current.len(),
            written: self.at,
            from: self.number.map(InputId::new),
            replies: self.replies.clone(),
            queue: self
                .queue
                .iter()
                .map(|(d, n, bytes)| QueuedState {
                    id: InputId::new((*d, *n)),
                    len: bytes.len(),
                })
                .collect(),
            senders: self
                .senders
                .iter()
                .map(|s| SenderState {
                    device: carry::name(s.device),
                    taken: s.taken,
                    done: s.done,
                    queued: s.queued,
                })
                .collect(),
        }
    }

    /// `None` when the parts do not belong together.
    fn load(state: InputState, parts: &mut Parts) -> Option<Self> {
        let bytes = parts.take("input")?;
        let (len, at) = (state.current, state.written);
        let (current, mut rest) = bytes.split_at_checked(len)?;
        let mut queue = VecDeque::new();
        for one in state.queue {
            let (input, after) = rest.split_at_checked(one.len)?;
            let (device, number) = one.id.read()?;
            queue.push_back((device, number, input.to_vec()));
            rest = after;
        }
        let senders = state
            .senders
            .into_iter()
            .map(|sender| {
                Some(Sender {
                    device: carry::device(&sender.device)?,
                    taken: sender.taken,
                    done: sender.done,
                    queued: sender.queued,
                })
            })
            .collect::<Option<_>>()?;
        let number = match state.from {
            Some(id) => Some(id.read()?),
            None => None,
        };
        (at <= len && rest.is_empty()).then(|| Self {
            current: current.to_vec(),
            at,
            number,
            replies: state.replies,
            queue,
            senders,
        })
    }

    /// What is known without the rest: the app sends again what the program
    /// did not take.
    fn after(done: &[([u8; 16], u64)]) -> Self {
        let senders = done.iter().map(|&(device, done)| Sender {
            device,
            taken: done,
            done,
            queued: 0,
        });
        Self {
            senders: senders.collect(),
            ..Self::default()
        }
    }

    /// Nobody will read what is left.
    fn clear(&mut self) {
        *self = Self {
            senders: std::mem::take(&mut self.senders),
            ..Self::default()
        };
        for sender in &mut self.senders {
            sender.queued = 0;
        }
    }
}

/// Where the session is.
#[derive(Debug)]
enum Program {
    /// Not started: the program runs once the app is there to see it.
    Waiting(Box<Launch>),
    Running(Pty),
    /// It ended, and its last output is still read.
    Draining {
        pty: Pty,
        exit: Exit,
        /// Until then more may come.
        until: Instant,
        /// At the latest.
        end: Instant,
        /// That time is over, and what waited for the model is read once.
        last: bool,
    },
    Ended(Exit),
}

/// Why the loop ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Done {
    /// The user knows how the program ended, or wanted it gone.
    Settled,
    /// Nobody asked. The record stays for the app.
    Unread,
}

/// Whether the program is read now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reading {
    Now,
    /// The model has as much as it can keep.
    AfterModel,
    /// The controller is behind. At this time the program goes on anyway.
    Until(Instant),
}

struct Holder {
    session: HeldId,
    keys: (Secret, Secret),
    record: Record,
    note: Vec<u8>,
    place: Place,
    signals: Signals,
    clients: Vec<Client>,
    /// The device that types and sets the size.
    controller: Option<[u8; 16]>,
    output: Output,
    more: bool,
    input: Input,
    /// A size the controller asked for and the program does not have yet.
    size: Option<TerminalSize>,
    program: Program,
    deadline: Option<Instant>,
    waits: Waits,
    /// The program's limit for core files.
    core: u64,
    /// Ends the program at this time if it does not end by itself.
    killing: Option<Instant>,
    done: Option<Done>,
    /// The end of the program is the user's wish: nothing is kept of it.
    unwanted: bool,
    /// The program is not read before this, unless the controller is back.
    quiet: Option<Instant>,
    /// The listener is not looked at before this.
    full: Option<Instant>,
    /// When nobody looks any more after the program ended.
    unseen: Option<Instant>,
    /// Only the last screen and its lines are kept.
    retired: bool,
    /// Failed waits in a row.
    failures: u32,
    buffer: Vec<u8>,
}

/// Holds the session until it is over.
pub(super) fn run(
    mut launch: Launch,
    place: Place,
    signals: Signals,
    record: Record,
    core: u64,
    waits: Waits,
) {
    let keys = (
        launch.secret.key(Role::Watch),
        launch.secret.key(Role::Control),
    );
    // The program's memory never needs it.
    launch.secret = Secret::from_bytes([0; 32]);
    let history = usize::try_from(launch.history).unwrap_or(usize::MAX);
    Holder {
        session: launch.session,
        keys,
        record,
        note: std::mem::take(&mut launch.note),
        place,
        signals,
        clients: Vec::new(),
        controller: None,
        output: Output::new(launch.size, launch.profile.clone(), history),
        more: false,
        input: Input::default(),
        size: None,
        program: Program::Waiting(Box::new(launch)),
        deadline: Some(Instant::now() + waits.unused),
        waits,
        core,
        killing: None,
        done: None,
        unwanted: false,
        quiet: None,
        full: None,
        unseen: None,
        retired: false,
        failures: 0,
        buffer: Vec::new(),
    }
    .hold();
}

/// Everything in `parts` but who the session is.
fn read_parts(mut parts: Parts, history: usize) -> Option<(Output, Input, Option<TerminalSize>)> {
    let state: State = parts.json("state")?;
    if !state.is_known() {
        return None;
    }
    let output = Output::load(state.output, &mut parts, history)?;
    let input = Input::load(state.input, &mut parts)?;
    let size = state.size.and_then(|(c, r)| TerminalSize::new(c, r).ok());
    Some((output, input, size))
}

/// Whether this release can go on from `whole`.
pub(super) fn try_load(whole: &[u8]) -> Result<(), &'static str> {
    let mut parts = Parts::decode(whole).ok_or("the new version cannot read the session")?;
    let core: Core = parts
        .json("core")
        .ok_or("the new version does not know the session")?;
    core.session()
        .and_then(|_| read_parts(parts, core.history))
        .map(|_| ())
        .ok_or("the new version cannot go on with the session")
}

/// Goes on with a session the release before this one held. Without `parts`
/// the screen is lost, and the program still runs.
pub(super) fn go_on(
    hands: Hands,
    session: Session,
    files: Files,
    parts: Option<Parts>,
) -> io::Result<()> {
    let core = hands.core;
    let pty = Pty::from_parts(hands.master, hands.slave, core.program)?;
    let place = Place::from_parts(files, hands.lock, hands.listener)?;
    let signals = Signals::new()?;
    let read = || parts.and_then(|parts| read_parts(parts, core.history));
    let read = catch_unwind(AssertUnwindSafe(read)).ok().flatten();
    let (output, input, size) = read.unwrap_or_else(|| {
        let output = Output::lost(session.size, core.history, core.end);
        (output, Input::after(&session.done), None)
    });
    let mut record = core.record;
    record.version = env!("CARGO_PKG_VERSION").into();
    record.fault = last_fault();
    let _ = place.files.note_record(&record);
    let now = Instant::now();
    let mut holder = Holder {
        session: session.id,
        keys: session.keys,
        record,
        note: session.note,
        place,
        signals,
        clients: Vec::new(),
        controller: session.controller,
        output,
        more: true,
        input,
        size,
        program: Program::Running(pty),
        deadline: None,
        waits: Waits::default(),
        core: core.dumps,
        killing: None,
        done: None,
        unwanted: false,
        quiet: session.controller.map(|_| now + RETURN),
        full: None,
        unseen: None,
        retired: false,
        failures: 0,
        buffer: Vec::new(),
    };
    // The program may have ended in between, and nothing would tell.
    holder.heed(signals::waiting(), now);
    holder.hold();
    Ok(())
}

impl Holder {
    /// Serves the session until it is over, and leaves its place.
    fn hold(mut self) {
        let done = self.serve();
        // Tell whoever is still there before the socket goes.
        for client in &mut self.clients {
            client.say_goodbye(false, &self.input);
        }
        let Place { files, lock, .. } = self.place;
        files.remove(lock, done == Done::Unread);
    }

    /// Becomes another release if a client asked for it. When this returns,
    /// that failed, and everything is as it was.
    fn upgrade(&mut self) {
        let Some(wanted) = self.clients.iter_mut().find_map(|c| c.wants.take()) else {
            return;
        };
        let mut reason = match self.try_become(&wanted) {
            Ok(never) => match never {},
            Err(reason) => reason,
        };
        reason.truncate(reason.floor_char_boundary(REASON));
        for client in &mut self.clients {
            if client.asked {
                client.asked = false;
                client.owe(Frame::UpgradeFailed(reason.clone()));
            }
        }
        // Sent without waiting for something else to happen.
        self.more = true;
    }

    fn try_become(&mut self, wanted: &Upgrade) -> Result<std::convert::Infallible, String> {
        let program = match &self.program {
            Program::Running(pty) if self.killing.is_none() && !self.unwanted => pty.pid(),
            _ => return Err("its program does not run".into()),
        };
        let next = upgrade::find(wanted)?;
        // The model reads what it is behind, at most the ring.
        loop {
            self.think();
            if !self.more {
                break;
            }
        }
        self.more = true;
        let failed = || "the session could not be written down".to_owned();
        let core = Core::new(
            &Session {
                id: self.session,
                folder: self.place.files.folder().into(),
                keys: self.keys.clone(),
                note: self.note.clone(),
                size: self.output.size(),
                controller: self.controller,
                done: self
                    .input
                    .senders
                    .iter()
                    .map(|s| (s.device, s.done))
                    .collect(),
            },
            self.record.clone(),
            (program, self.core),
            (self.output.end(), self.output.history()),
        );
        let mut core = serde_json::to_vec(&core).map_err(|_| failed())?;
        let mut parts = Parts::default();
        parts.put("core", core.clone());
        let state = State {
            needs: Vec::new(),
            output: self.output.save(&mut parts).ok_or_else(failed)?,
            input: self.input.save(&mut parts),
            size: self.size.map(|size| (size.cols(), size.rows())),
        };
        parts.put_json("state", &state).ok_or_else(failed)?;
        let mut whole = parts.encode();
        let keeper = upgrade::check(&next, &wanted.version, &whole);
        upgrade::wipe(&mut whole);
        let keeper = keeper?;
        let Program::Running(pty) = &self.program else {
            return Err(failed());
        };
        let [master, slave] = pty.ends();
        let given = Given {
            files: [master, slave, self.place.lock.as_fd()],
            listener: self.place.listener.as_fd(),
            keeper: keeper.as_fd(),
        };
        // The new release knows none of these connections. Who asked for it
        // may still have to hear that it did not start.
        for client in &mut self.clients {
            if !client.asked {
                client.say_goodbye(true, &self.input);
                client.leaving = true;
            }
        }
        let error = match upgrade::become_next(&next, &core, &given) {
            Ok(never) => match never {},
            Err(error) => error,
        };
        upgrade::wipe(&mut core);
        Err(format!("the new version did not start: {error}"))
    }

    fn serve(&mut self) -> Done {
        loop {
            let now = Instant::now();
            self.time(now);
            if let Some(done) = self.done {
                return done;
            }
            let reads = self.wait(now);
            let now = Instant::now();
            if reads.signals {
                self.signal(now);
            }
            if reads.listener {
                self.accept(now);
            }
            for index in reads.clients {
                self.receive(index, now);
            }
            self.resize();
            self.type_in();
            if reads.program {
                self.read();
            }
            self.send();
            self.think();
            // What the model just answered goes out without another wait.
            self.type_in();
            self.close();
            self.settle(now);
            self.upgrade();
        }
    }

    fn reading(&mut self, now: Instant) -> Reading {
        if !self.output.has_room() {
            return Reading::AfterModel;
        }
        // It cannot make more, so whoever is behind catches up later.
        if matches!(self.program, Program::Draining { .. }) {
            return Reading::Now;
        }
        if let Some(until) = self.quiet {
            return Reading::Until(until);
        }
        let Some(controller) = self.controller else {
            return Reading::Now;
        };
        let output = &self.output;
        self.clients
            .iter_mut()
            .filter(|c| c.device == Some(controller) && !c.gone)
            .filter_map(|c| c.view.as_mut()?.holds(output, now))
            .max()
            .map_or(Reading::Now, Reading::Until)
    }

    fn wait(&mut self, now: Instant) -> Ready {
        let reading = self.reading(now);
        let mut deadline = self.deadline;
        let mut sooner = |at: Option<Instant>| {
            deadline = match (deadline, at) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
        };
        sooner(self.killing);
        sooner(self.full);
        sooner(self.unseen.map(|since| since + LINGER));
        if let Reading::Until(at) = reading {
            sooner(Some(at));
        }
        for client in &self.clients {
            if client.role().is_none() {
                sooner(Some(client.since + GREETING));
            }
        }
        let pty = match &self.program {
            Program::Running(pty) => Some(pty),
            Program::Draining { pty, until, .. } => {
                sooner(Some(*until));
                Some(pty)
            }
            Program::Waiting(_) | Program::Ended(_) => None,
        };

        let mut fds = Vec::with_capacity(self.clients.len() + 3);
        fds.push(PollFd::new(self.signals.fd(), PollFlags::POLLIN));
        let accepting = if self.full.is_none() {
            PollFlags::POLLIN
        } else {
            PollFlags::empty()
        };
        fds.push(PollFd::new(self.place.listener.as_fd(), accepting));
        for client in &self.clients {
            let mut flags = PollFlags::empty();
            if !client.leaving {
                flags |= PollFlags::POLLIN;
            }
            if client.out_at < client.out.len() {
                flags |= PollFlags::POLLOUT;
            }
            fds.push(PollFd::new(client.stream.as_fd(), flags));
        }
        if let Some(pty) = pty {
            let mut flags = PollFlags::empty();
            if reading == Reading::Now {
                flags |= PollFlags::POLLIN;
            }
            if !self.input.is_empty() {
                flags |= PollFlags::POLLOUT;
            }
            fds.push(PollFd::new(pty.fd(), flags));
        }
        let timeout = if self.more {
            PollTimeout::ZERO
        } else {
            deadline.map_or(PollTimeout::NONE, |at| {
                // Rounded up, or the loop would spin through the last part.
                let left = at.saturating_duration_since(now).as_millis() + 1;
                PollTimeout::try_from(left.min(1 << 30)).unwrap_or(PollTimeout::MAX)
            })
        };
        match poll(&mut fds, timeout) {
            Ok(0) | Err(Errno::EINTR | Errno::EAGAIN) => return Ready::default(),
            Ok(_) => self.failures = 0,
            Err(_) => {
                // The system is out of something, most likely for a moment.
                self.failures += 1;
                if self.failures > 100 {
                    self.done = Some(Done::Unread);
                }
                #[expect(clippy::disallowed_methods, reason = "no async runtime in the helper")]
                std::thread::sleep(Duration::from_millis(50));
                return Ready::default();
            }
        }
        let some = |fd: &PollFd<'_>, wanted: PollFlags| {
            let any = wanted | PollFlags::POLLHUP | PollFlags::POLLERR | PollFlags::POLLNVAL;
            fd.revents().is_some_and(|events| events.intersects(any))
        };
        let clients = 2..2 + self.clients.len();
        Ready {
            signals: some(&fds[0], PollFlags::POLLIN),
            listener: some(&fds[1], PollFlags::POLLIN),
            clients: clients
                .clone()
                .filter(|&index| some(&fds[index], PollFlags::POLLIN))
                .map(|index| index - 2)
                .collect(),
            program: reading == Reading::Now
                && fds
                    .get(clients.end)
                    .is_some_and(|fd| some(fd, PollFlags::POLLIN)),
        }
    }

    /// Acts on the deadlines that have passed.
    fn time(&mut self, now: Instant) {
        if self.killing.is_some_and(|at| at <= now) {
            self.killing = None;
            if let Program::Running(pty) = &self.program {
                pty.signal(Kill::SIGKILL);
            }
        }
        if self.full.is_some_and(|at| at <= now) {
            self.full = None;
        }
        if self.quiet.is_some_and(|at| at <= now) {
            self.quiet = None;
        }
        if let Program::Draining {
            pty,
            until,
            end,
            last,
            ..
        } = &mut self.program
            && *until <= now
        {
            // What was read and is not in the model yet makes the rest wait.
            let over = *end <= now && self.output.has_room();
            if over && *last || !pty.has_output() {
                self.ended();
            } else {
                *last = over;
            }
        }
        for client in &mut self.clients {
            if client.role().is_none() && client.since + GREETING <= now {
                client.gone = true;
            }
        }
        if self.deadline.is_some_and(|at| at <= now) {
            self.done = Some(match self.program {
                Program::Waiting(_) => Done::Settled,
                _ => self.after(),
            });
        }
        self.close();
    }

    fn close(&mut self) {
        self.clients
            .retain(|c| !(c.gone || c.leaving && c.owed.is_empty() && c.out.is_empty()));
    }

    fn signal(&mut self, now: Instant) {
        let came = self.signals.take();
        self.heed(came, now);
    }

    fn heed(&mut self, signals: Came, now: Instant) {
        if signals.child {
            // Also what the program left behind, for as long as this lives.
            let ended = reap(match &self.program {
                Program::Running(pty) => Some(pty.pid()),
                _ => None,
            });
            if let Some(ended) = ended {
                let exit = Exit {
                    code: ended.code,
                    signal: ended.signal,
                    offset: 0,
                    at: now_ms(),
                };
                let old = std::mem::replace(&mut self.program, Program::Ended(exit));
                if let Program::Running(pty) = old {
                    self.program = Program::Draining {
                        pty,
                        exit,
                        until: now + DRAIN,
                        end: now + LONGEST_DRAIN,
                        last: false,
                    };
                }
            }
        }
        if signals.terminate {
            // The machine goes down, or someone stops this. The user is told
            // when the app comes back.
            self.record.stopped = true;
            let _ = self.place.files.write_record(&self.record);
            self.finish(now);
        }
    }

    /// Ends the program, and this with it.
    fn finish(&mut self, now: Instant) {
        match &self.program {
            Program::Running(pty) => {
                if self.killing.is_none() {
                    pty.signal(Kill::SIGHUP);
                    // A stopped program would not see it.
                    pty.signal(Kill::SIGCONT);
                    self.killing = Some(now + GRACE);
                }
                self.deadline = Some(now + 3 * GRACE);
                self.waits.keep = Duration::ZERO;
            }
            Program::Draining { .. } => self.waits.keep = Duration::ZERO,
            Program::Waiting(_) => self.done = Some(Done::Settled),
            Program::Ended(_) => self.done = Some(self.after()),
        }
    }

    /// What becomes of the record when this ends early.
    fn after(&self) -> Done {
        if self.unwanted {
            Done::Settled
        } else {
            Done::Unread
        }
    }

    fn accept(&mut self, now: Instant) {
        // Only so many at once: the program and the app have their turn.
        for _ in 0..CLIENTS {
            let stream = match self.place.listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) => {
                    let known = [io::ErrorKind::WouldBlock, io::ErrorKind::Interrupted];
                    if !known.contains(&error.kind()) {
                        self.full = Some(now + NO_ROOM);
                    }
                    return;
                }
            };
            let ours = sys::peer_uid(&stream).is_ok_and(|uid| uid == sys::euid());
            if !ours || stream.set_nonblocking(true).is_err() {
                continue;
            }
            let unproven = |c: &Client| c.role().is_none();
            if self.clients.iter().filter(|c| unproven(c)).count() >= UNPROVEN
                && let Some(oldest) = self.clients.iter().position(unproven)
            {
                self.clients.remove(oldest);
            }
            if self.clients.len() >= CLIENTS + UNPROVEN {
                continue;
            }
            self.clients.push(Client {
                stream,
                since: now,
                stage: Stage::New,
                incoming: Decoder::default(),
                out: Vec::new(),
                out_at: 0,
                owed: VecDeque::new(),
                view: None,
                device: None,
                told_exit: false,
                wants: None,
                asked: false,
                leaving: false,
                deaf: false,
                gone: false,
            });
        }
    }

    fn receive(&mut self, index: usize, now: Instant) {
        self.buffer.resize(READ, 0);
        let client = &mut self.clients[index];
        match client.stream.read(&mut self.buffer) {
            Ok(0) => {
                client.gone = true;
                return;
            }
            Ok(n) => client.incoming.push(&self.buffer[..n]),
            Err(error) => {
                client.gone |= !matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                );
                return;
            }
        }
        while !self.clients[index].gone && !self.clients[index].leaving {
            match self.clients[index].incoming.next_frame() {
                Ok(Some(frame)) => self.handle(index, frame, now),
                Ok(None) => return,
                Err(_) => self.clients[index].gone = true,
            }
        }
    }

    fn handle(&mut self, index: usize, frame: Frame, now: Instant) {
        let proven = self.clients.iter().filter(|c| c.role().is_some()).count();
        let client = &mut self.clients[index];
        match (client.stage, frame) {
            (Stage::New, Frame::Hello(hello)) => {
                let mut holder = Nonce::default();
                let meets = hello.versions.0 <= VERSIONS.1 && hello.versions.1 >= VERSIONS.0;
                if !meets || sys::random(&mut holder).is_err() {
                    client.leaving = true;
                }
                client.stage = Stage::Met {
                    client: hello.nonce,
                    holder,
                };
                client.owe(Frame::Hello(Hello {
                    versions: VERSIONS,
                    features: vec![feature::UPGRADE.into()],
                    nonce: holder,
                }));
            }
            (Stage::New, _) => client.gone = true,
            (_, Frame::InfoRequest) => {
                let info = self.info(self.clients[index].role().is_some());
                self.clients[index].owe(Frame::Info(info));
            }
            (
                Stage::Met {
                    client: theirs,
                    holder: ours,
                },
                Frame::Proof { role, mac },
            ) => {
                let key = match role {
                    Role::Watch => &self.keys.0,
                    Role::Control => &self.keys.1,
                };
                let greeting = |process| Greeting {
                    session: self.session,
                    client: theirs,
                    holder: ours,
                    process,
                };
                // Who comes from another machine cannot see which process
                // this is.
                let known = [std::process::id(), 0]
                    .map(greeting)
                    .into_iter()
                    .find(|greeting| key.verify(&mac, Side::Client, role, greeting));
                if let Some(greeting) = known
                    && proven < CLIENTS
                {
                    client.stage = Stage::Proven(role);
                    let mac = key.proof(Side::Holder, role, &greeting);
                    client.owe(Frame::Proof { role, mac });
                } else {
                    client.gone = true;
                }
            }
            (Stage::Met { .. }, _) => client.gone = true,
            (Stage::Proven(role), frame) => self.serve_client(index, role, frame, now),
        }
    }

    fn info(&self, proven: bool) -> Info {
        let (state, pid) = match &self.program {
            Program::Waiting(_) => (SessionState::Waiting, 0),
            Program::Running(pty) | Program::Draining { pty, .. } => {
                (SessionState::Running, pty.pid())
            }
            Program::Ended(_) => (SessionState::Exited, 0),
        };
        Info {
            session: self.session,
            state,
            holder: env!("CARGO_PKG_VERSION").into(),
            details: proven.then(|| Details {
                pid,
                size: self.output.size(),
                started: self.record.started,
                full_access: self.record.full_access,
                note: self.note.clone(),
                offset: self.output.end(),
            }),
        }
    }

    fn controls(&self, index: usize) -> bool {
        let device = self.clients[index].device;
        device.is_some() && device == self.controller
    }

    fn serve_client(&mut self, index: usize, role: Role, frame: Frame, now: Instant) {
        let may = role == Role::Control;
        match frame {
            Frame::Attach(attach) => self.attach(index, may, attach, now),
            Frame::Ack { offset, bulk } => {
                if let Some(view) = &mut self.clients[index].view {
                    view.acknowledge(offset, bulk, now);
                }
            }
            Frame::Input { seq, bytes } if self.controls(index) => {
                if let Some(device) = self.clients[index].device
                    && !self.input.push(device, seq, bytes)
                {
                    // It was told what the program took, and sent more.
                    self.clients[index].gone = true;
                }
            }
            Frame::Resize(size) if self.controls(index) => self.size = Some(size),
            Frame::Profile(profile) if self.controls(index) => self.output.set_profile(profile),
            Frame::Control(Control::Take) if may => {
                if let Some(device) = self.clients[index].device {
                    self.give_control(Some(device));
                }
            }
            Frame::Control(Control::Release) if self.controls(index) => self.give_control(None),
            Frame::Signal(signal) if self.controls(index) => {
                if let Program::Running(pty) = &self.program {
                    match signal {
                        Signal::HangUp => pty.signal(Kill::SIGHUP),
                        Signal::Interrupt => pty.signal_foreground(Kill::SIGINT),
                        Signal::Terminate => pty.signal_foreground(Kill::SIGTERM),
                        Signal::Kill => pty.signal(Kill::SIGKILL),
                    }
                }
            }
            Frame::Upgrade(wanted) if may => {
                let client = &mut self.clients[index];
                (client.wants, client.asked) = (Some(wanted), true);
            }
            Frame::Kill if may => {
                self.unwanted = true;
                self.finish(now);
            }
            Frame::ExitAck if may => {
                if matches!(self.program, Program::Ended(_)) {
                    self.done = Some(Done::Settled);
                }
            }
            // From a client that may not, or that just lost control.
            _ => {}
        }
    }

    /// Names the device in control and tells those it concerns.
    fn give_control(&mut self, device: Option<[u8; 16]>) {
        if self.controller == device {
            return;
        }
        let old = std::mem::replace(&mut self.controller, device);
        for client in &mut self.clients {
            if client.device.is_none() {
                continue;
            }
            if client.device == device {
                client.owe(Frame::Control(Control::Yours));
            } else if client.device == old {
                client.owe(Frame::Control(Control::NotYours));
            }
        }
    }

    fn attach(&mut self, index: usize, may: bool, attach: Attach, now: Instant) {
        // A connection that was lost may not have ended yet. Its place goes to
        // the one that replaces it.
        for (n, other) in self.clients.iter_mut().enumerate() {
            if n != index && other.device == Some(attach.client) {
                if !may && other.role() == Some(Role::Control) {
                    // Whoever only watches replaces nobody who controls.
                    self.clients[index].gone = true;
                    return;
                }
                other.gone = true;
            }
        }
        let control = attach.control && may;
        self.clients[index].device = Some(attach.client);
        if control {
            // Whoever is in control reads what comes from here on.
            self.quiet = None;
        }
        if control {
            if let Some(profile) = attach.profile {
                self.output.set_profile(profile);
            }
            if self.controller != Some(attach.client) {
                let old = self.controller.replace(attach.client);
                for client in &mut self.clients {
                    if old.is_some() && client.device == old {
                        client.owe(Frame::Control(Control::NotYours));
                    }
                }
            }
            self.size = attach.size.or(self.size);
            self.resize();
            if let Err(failure) = self.start() {
                let mut attached = self.attached(index, Resume::Exact, self.output.size());
                attached.failure = Some(failure);
                self.clients[index].owe(Frame::Attached(attached));
                self.done = Some(Done::Settled);
                return;
            }
        } else if self.controller == Some(attach.client) {
            self.controller = None;
        }
        let client = &mut self.clients[index];
        client.told_exit = false;
        let mut view = View::new(attach.resume, attach.window, attach.screen_first, now);
        if attach.shared {
            view = view.shared();
        }
        if attach.all {
            view = view.whole(client.view.as_ref());
        }
        client.view = Some(view);
    }

    fn attached(&self, index: usize, resume: Resume, size: TerminalSize) -> Attached {
        let pid = match &self.program {
            Program::Running(pty) | Program::Draining { pty, .. } => pty.pid(),
            Program::Waiting(_) | Program::Ended(_) => 0,
        };
        Attached {
            resume,
            control: self.controls(index),
            size,
            pid,
            input: self.input.taken(self.clients[index].device),
            failure: None,
        }
    }

    /// Runs the program if it does not run yet.
    fn start(&mut self) -> Result<(), StartFailure> {
        let Program::Waiting(launch) = &self.program else {
            return Ok(());
        };
        // First: with nothing written down it could run a second time.
        self.record.started = now_ms();
        self.place
            .files
            .write_record(&self.record)
            .map_err(|_| StartFailure::Storage)?;
        let (record, files) = (&mut self.record, &self.place.files);
        let pty = Pty::start(launch, self.output.size(), self.core, |pid| {
            (record.pid, record.pid_start) = (Some(pid), sys::noted_start(pid));
            files.note_record(record)
        })?;
        // This also drops the environment, which can hold keys.
        self.program = Program::Running(pty);
        self.deadline = None;
        Ok(())
    }

    fn resize(&mut self) {
        if !self.output.can_resize() {
            return;
        }
        if let Some(size) = self.size.take()
            && !matches!(self.program, Program::Ended(_))
            && self.output.resize(size)
            && let Program::Running(pty) = &self.program
        {
            pty.set_size(size);
        }
    }

    fn type_in(&mut self) {
        if self.input.is_empty() {
            return;
        }
        let Program::Running(pty) = &self.program else {
            if !matches!(self.program, Program::Waiting(_)) {
                self.input.clear();
            }
            return;
        };
        if self.input.write(pty) {
            for index in 0..self.clients.len() {
                self.owe_input(index);
            }
            // Also when the sockets had their turn already.
            self.more = true;
        }
    }

    /// Tells a client how much of its input the program's terminal took.
    fn owe_input(&mut self, index: usize) {
        let client = &mut self.clients[index];
        let sender = client.device.and_then(|device| self.input.sender(device));
        if let Some(&Sender { done: seq, .. }) = sender
            && seq > 0
        {
            // Only the newest says something.
            client
                .owed
                .retain(|frame| !matches!(frame, Frame::InputAck { .. }));
            client.owe(Frame::InputAck { seq });
        }
    }

    fn read(&mut self) {
        let (Program::Running(pty) | Program::Draining { pty, .. }) = &self.program else {
            return;
        };
        self.buffer.resize(READ, 0);
        match pty.read(&mut self.buffer) {
            Ok(n @ 1..) => {
                self.output.push(&self.buffer[..n]);
                self.more = true;
            }
            // The terminal is closed. macOS does that when the program ends,
            // and from then on calls it readable for ever.
            Ok(0) => {
                if let Program::Draining { end, .. } = &mut self.program {
                    *end = Instant::now();
                }
            }
            // None wrote.
            Err(_) => {}
        }
    }

    /// Lets the model read a slice and answer the program.
    fn think(&mut self) {
        let (more, replies) = self.output.step();
        self.more = more;
        if self.input.replies.len() + replies.len() <= 4096 {
            self.input.replies.push_str(&replies);
        }
    }

    /// The last output is in.
    fn ended(&mut self) {
        let Program::Draining { exit, .. } = &self.program else {
            return;
        };
        let exit = Exit {
            offset: self.output.end(),
            ..*exit
        };
        self.record.exit = Some(Ending {
            code: exit.code,
            signal: exit.signal,
            at: exit.at,
        });
        let _ = self.place.files.write_record(&self.record);
        self.program = Program::Ended(exit);
        self.killing = None;
        // The clients are told without waiting for one of them.
        self.more = true;
        // Also one nobody wants: whoever is there hears how it ended.
        self.deadline = Some(Instant::now() + self.waits.keep.max(GRACE));
    }

    fn send(&mut self) {
        for index in 0..self.clients.len() {
            loop {
                let client = &mut self.clients[index];
                if client.gone || client.flush() {
                    break;
                }
                if client.deaf {
                    client.owed.clear();
                    client.view = None;
                    break;
                }
                let Some(frame) = self.next_frame(index) else {
                    break;
                };
                let client = &mut self.clients[index];
                frame.encode_into(&mut client.out);
            }
        }
    }

    /// After the program: frees what nobody needs, and ends this when
    /// everyone knows and nothing is to be kept.
    fn settle(&mut self, now: Instant) {
        let Program::Ended(_) = self.program else {
            return;
        };
        if self.retired || self.clients.iter().any(|c| c.view.is_some()) {
            self.unseen = None;
        } else if now >= *self.unseen.get_or_insert(now) + LINGER {
            self.output.retire();
            self.retired = true;
            self.unseen = None;
        }
        let knows = |c: &Client| c.view.is_none() || c.told_exit && c.out.is_empty();
        if self.waits.keep.is_zero() && self.clients.iter().all(knows) {
            self.done = Some(self.after());
        }
    }

    fn next_frame(&mut self, index: usize) -> Option<Frame> {
        let client = &mut self.clients[index];
        if let Some(frame) = client.owed.pop_front() {
            return Some(frame);
        }
        let view = client.view.as_mut()?;
        // A fault in what paints the screen must not end the program.
        let output = &self.output;
        let next = catch_unwind(AssertUnwindSafe(|| view.next(output, Instant::now())));
        let Ok(next) = next else {
            self.output.renew();
            self.record.fault = last_fault();
            // Without the model this gives the raw output, which cannot fail.
            client.view = None;
            client.gone = true;
            return None;
        };
        match next {
            Some(Sent::Frame(frame)) => return Some(frame),
            Some(Sent::Announced(resume, size)) => {
                // What it sent before and did not hear of.
                self.owe_input(index);
                return Some(Frame::Attached(self.attached(index, resume, size)));
            }
            None => {}
        }
        if let Program::Ended(exit) = &self.program
            && !client.told_exit
            && view.is_done(&self.output)
        {
            client.told_exit = true;
            return Some(Frame::Exit(*exit));
        }
        None
    }
}

#[derive(Debug, Default)]
struct Ready {
    signals: bool,
    listener: bool,
    clients: Vec<usize>,
    program: bool,
}

#[cfg(test)]
mod tests;
