// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Real holders, started as the app starts them, with real programs.
#![cfg(unix)]
#![expect(
    clippy::disallowed_methods,
    reason = "the tests wait for other processes on their own threads"
)]

use std::io::{ErrorKind, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use tauminus_domain::TerminalSize;
use tauminus_domain::hold::{
    Attach, Attached, Control, Decoder, Exit, Frame, Greeting, HeldId, Hello, Launch, Launched,
    Profile, Resume, Role, Secret, SessionState, Side, Signal, StartFailure, VERSIONS,
};

#[path = "hold/upgrade.rs"]
mod upgrade;

const GUARD: &str = env!("CARGO_BIN_EXE_tauminus-guard");
const SOON: Duration = Duration::from_secs(20);

fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    let mut source = std::fs::File::open("/dev/urandom").unwrap();
    source.read_exact(&mut bytes).unwrap();
    bytes
}

fn size(cols: u16, rows: u16) -> TerminalSize {
    TerminalSize::new(cols, rows).unwrap()
}

/// Waits until `check` gives something.
fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let until = Instant::now() + SOON;
    loop {
        if let Some(found) = check() {
            return found;
        }
        assert!(Instant::now() < until, "{what} did not happen");
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn alive(pid: u32) -> bool {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
    nix::sys::signal::kill(pid, None).is_ok() && !is_zombie(pid.as_raw())
}

/// In a container without a real init, nobody collects what a dead holder
/// left.
fn is_zombie(pid: i32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .is_ok_and(|stat| stat.rsplit(") ").next().is_some_and(|s| s.starts_with('Z')))
}

fn signal(pid: u32, signal: nix::sys::signal::Signal) {
    let pid = nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap());
    nix::sys::signal::kill(pid, signal).unwrap();
}

/// A folder of holders. What a failed test left running ends with it.
struct Place {
    root: PathBuf,
    pids: std::cell::RefCell<Vec<u32>>,
}

impl Place {
    fn new() -> Self {
        let name = u64::from_be_bytes(random());
        let root = PathBuf::from("/tmp").join(format!("th-{name:016x}"));
        std::fs::create_dir(&root).unwrap();
        Self {
            root: root.canonicalize().unwrap(),
            pids: std::cell::RefCell::default(),
        }
    }

    fn folder(&self) -> PathBuf {
        self.root.join("hold")
    }

    fn launch(&self, argv: &[&str]) -> Launch {
        let env = |name: &str, value: &str| (name.as_bytes().to_vec(), value.as_bytes().to_vec());
        Launch {
            session: HeldId::from_bytes(random()),
            secret: Secret::from_bytes(random()),
            argv: argv.iter().map(|arg| arg.as_bytes().to_vec()).collect(),
            arg0: None,
            cwd: self.root.as_os_str().as_bytes().to_vec(),
            account: false,
            env: vec![
                env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
                env("TERM", "xterm-256color"),
            ],
            size: size(80, 24),
            folder: self.folder().as_os_str().as_bytes().to_vec(),
            profile: Profile {
                primary: vec![62, 22],
                ..Profile::default()
            },
            full_access: false,
            history: Launch::HISTORY,
            note: b"a note".to_vec(),
        }
    }

    fn sh(&self, script: &str) -> Launch {
        self.launch(&["/bin/sh", "-c", script])
    }

    fn start(&self, launch: &Launch) -> Result<Held, String> {
        self.start_in(launch, &[])
    }

    fn start_in(&self, launch: &Launch, env: &[(&str, &str)]) -> Result<Held, String> {
        self.start_from(Path::new(GUARD), launch, env)
    }

    fn start_from(
        &self,
        guard: &Path,
        launch: &Launch,
        env: &[(&str, &str)],
    ) -> Result<Held, String> {
        let mut child = Command::new(guard)
            .arg("hold")
            .envs(env.iter().copied())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(&launch.encode())
            .unwrap();
        let mut answer = Vec::new();
        // Ends only when the holder has left its streams.
        child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut answer)
            .unwrap();
        assert!(child.wait().unwrap().success());
        match Launched::decode(&answer[4..]).unwrap() {
            Launched::Ready { pid, socket } => {
                self.pids.borrow_mut().push(pid);
                Ok(Held {
                    pid,
                    socket: PathBuf::from(std::ffi::OsStr::from_bytes(&socket)),
                    session: launch.session,
                    secret: launch.secret.clone(),
                })
            }
            Launched::Refused(reason) => Err(reason),
        }
    }

    fn list(&self) -> Vec<(String, String)> {
        let out = Command::new(GUARD)
            .args(["hold-list", "--folder"])
            .arg(self.folder())
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .filter_map(|line| {
                let entry: serde_json::Value = serde_json::from_str(line).unwrap();
                let text = |name: &str| Some(entry[name].as_str()?.to_owned());
                Some((text("id")?, text("state")?))
            })
            .collect()
    }

    /// What is written down of a session.
    fn record(&self, held: &Held) -> String {
        std::fs::read_to_string(self.folder().join(format!("{}.json", held.session))).unwrap()
    }

    fn state(&self, held: &Held) -> Option<String> {
        let id = held.session.to_string();
        let found = self.list().into_iter().find(|(other, _)| *other == id);
        found.map(|(_, state)| state)
    }

    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.folder())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        for &pid in self.pids.borrow().iter() {
            if alive(pid) {
                let _ = nix::sys::signal::kill(
                    nix::unistd::Pid::from_raw(i32::try_from(pid).unwrap()),
                    nix::sys::signal::Signal::SIGTERM,
                );
            }
        }
        // A holder that ends still writes its record there.
        let until = Instant::now() + Duration::from_secs(5);
        while self.pids.borrow().iter().any(|&pid| alive(pid)) && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct Held {
    pid: u32,
    socket: PathBuf,
    session: HeldId,
    secret: Secret,
}

impl Held {
    fn connect(&self) -> Client {
        Client::on(UnixStream::connect(&self.socket).unwrap(), self.pid)
    }

    fn proven(&self, role: Role) -> Client {
        let mut client = self.connect();
        client.prove(self.session, &self.secret.key(role), role);
        client
    }

    /// Connects as the app does.
    fn attach(&self) -> (Client, Attached) {
        let mut client = self.proven(Role::Control);
        client.send(&Frame::Attach(asks(1)));
        let attached = client.attached();
        (client, attached)
    }

    fn gone(&self) {
        eventually("the end of the holder", || (!alive(self.pid)).then_some(()));
        assert!(!self.socket.exists());
    }
}

fn asks(device: u8) -> Attach {
    Attach {
        client: [device; 16],
        control: true,
        size: Some(size(80, 24)),
        resume: None,
        window: 256 * 1024,
        all: false,
        screen_first: false,
        shared: false,
        profile: None,
    }
}

struct Client {
    stream: UnixStream,
    /// The process it believes to talk to, 0 when it cannot know.
    holder: u32,
    frames: Decoder,
    /// Program output and paint, as the terminal got them.
    seen: Vec<u8>,
    offset: u64,
    bulk: u64,
    seq: u64,
    input_done: u64,
    acknowledges: bool,
}

impl Client {
    fn on(stream: UnixStream, holder: u32) -> Self {
        stream.set_read_timeout(Some(SOON)).unwrap();
        stream.set_write_timeout(Some(SOON)).unwrap();
        Self {
            stream,
            holder,
            frames: Decoder::default(),
            seen: Vec::new(),
            offset: 0,
            bulk: 0,
            seq: 0,
            input_done: 0,
            acknowledges: true,
        }
    }

    fn send(&mut self, frame: &Frame) {
        self.stream.write_all(&frame.encode()).unwrap();
    }

    /// The next frame, `None` when the holder closed.
    fn next(&mut self) -> Option<Frame> {
        let mut buffer = vec![0; 64 * 1024];
        loop {
            if let Some(frame) = self.frames.next_frame().unwrap() {
                self.note(&frame);
                return Some(frame);
            }
            match self.stream.read(&mut buffer) {
                Ok(0) => return None,
                Ok(n) => self.frames.push(&buffer[..n]),
                Err(error) if error.kind() == ErrorKind::ConnectionReset => return None,
                Err(error) => panic!(
                    "nothing came: {error}, at {}, keys {} of {}, last {:?}",
                    self.offset,
                    self.input_done,
                    self.seq,
                    String::from_utf8_lossy(&self.seen[self.seen.len().saturating_sub(80)..])
                ),
            }
        }
    }

    fn note(&mut self, frame: &Frame) {
        match frame {
            Frame::Data { offset, bytes } => {
                self.offset = offset + u64::try_from(bytes.len()).unwrap();
                self.seen.extend_from_slice(bytes);
            }
            Frame::History { bytes, .. } => {
                self.bulk += u64::try_from(bytes.len()).unwrap();
                self.seen.extend_from_slice(bytes);
            }
            Frame::Snapshot { bytes, offset, .. } => {
                self.bulk += u64::try_from(bytes.len()).unwrap();
                self.offset = *offset;
                self.seen.extend_from_slice(bytes);
            }
            Frame::InputAck { seq } => self.input_done = *seq,
            _ => return,
        }
        if self.acknowledges {
            let ack = Frame::Ack {
                offset: self.offset,
                bulk: self.bulk,
            };
            // The holder may be gone already, with its last frames still here.
            let _ = self.stream.write_all(&ack.encode());
        }
    }

    fn prove(&mut self, session: HeldId, key: &Secret, role: Role) {
        let nonce = random();
        self.send(&Frame::Hello(Hello {
            versions: VERSIONS,
            features: Vec::new(),
            nonce,
        }));
        let Some(Frame::Hello(hello)) = self.next() else {
            panic!("no hello");
        };
        let greeting = Greeting {
            session,
            client: nonce,
            holder: hello.nonce,
            process: self.holder,
        };
        let mac = key.proof(Side::Client, role, &greeting);
        self.send(&Frame::Proof { role, mac });
        let Some(Frame::Proof { mac, .. }) = self.next() else {
            panic!("refused");
        };
        assert!(key.verify(&mac, Side::Holder, role, &greeting));
    }

    fn attached(&mut self) -> Attached {
        loop {
            if let Frame::Attached(attached) = self.next().expect("attached") {
                self.seq = attached.input;
                return attached;
            }
        }
    }

    fn type_in(&mut self, text: &str) {
        self.seq += 1;
        let (seq, bytes) = (self.seq, text.as_bytes().to_vec());
        self.send(&Frame::Input { seq, bytes });
    }

    fn sees(&self, text: &str) -> bool {
        String::from_utf8_lossy(&self.seen).contains(text)
    }

    fn until(&mut self, text: &str) {
        while !self.sees(text) {
            let frame = self.next();
            assert!(
                frame.is_some(),
                "closed before {text:?}: {:?}",
                String::from_utf8_lossy(&self.seen)
            );
        }
    }

    fn exit(&mut self) -> Exit {
        loop {
            if let Frame::Exit(exit) = self.next().expect("the end of the program") {
                return exit;
            }
        }
    }

    fn wait_for(&mut self, wanted: &Frame) {
        while self.next().expect("still connected") != *wanted {}
    }

    fn closed(&mut self) {
        while self.next().is_some() {}
    }
}

fn clean(place: &Place, held: &Held) {
    held.gone();
    assert_eq!(place.files(), Vec::<String>::new());
}

#[test]
fn a_program_runs_once_someone_is_there_and_its_end_is_told() {
    let place = Place::new();
    let mark = place.root.join("ran");
    let held = place
        .start(&place.sh("touch ran; echo hello; read line; echo \"got $line\"; exit 7"))
        .unwrap();
    assert_eq!(place.state(&held).unwrap(), "waiting");
    let _watcher = held.proven(Role::Watch);
    std::thread::sleep(Duration::from_millis(200));
    assert!(!mark.exists(), "it ran before anyone could see it");
    let (mut client, attached) = held.attach();
    assert_eq!(attached.failure, None);
    assert!(attached.control);
    client.until("hello");
    assert_eq!(place.state(&held).unwrap(), "running");
    client.type_in("yes\n");
    client.until("got yes");
    let exit = client.exit();
    assert_eq!((exit.code, exit.signal), (Some(7), None));
    assert_eq!(exit.offset, client.offset);
    assert_eq!(place.state(&held).unwrap(), "exited");
    client.send(&Frame::ExitAck);
    client.closed();
    clean(&place, &held);
}

#[test]
fn the_program_has_its_own_terminal_and_only_the_given_environment() {
    let place = Place::new();
    // macOS does not always find the name while other terminals come and go.
    let mut launch = place.sh(
        "echo \"zero=$0\"; \
         for i in 1 2 3 4 5 6 7 8 9; do tty && break; sleep 0.05; done; stty size; pwd; env | sort | tr '\\n' ' '; echo; \
         ls -l /proc/self/fd 2>/dev/null | grep -c -- '->' ; \
         grep Sig /proc/self/status 2>/dev/null | tr '\\n' ' '; \
         trap 'echo interrupted; exit 3' INT; echo ready; while :; do sleep 0.05; done",
    );
    launch.size = size(91, 33);
    launch.env.push((b"ONLY".to_vec(), b"a=b \xff".to_vec()));
    let held = place.start(&launch).unwrap();
    let mut client = held.proven(Role::Control);
    client.send(&Frame::Attach(Attach {
        size: Some(size(91, 33)),
        ..asks(1)
    }));
    client.until("ready");
    let text = String::from_utf8_lossy(&client.seen).into_owned();
    assert!(text.contains("33 91"), "{text}");
    assert!(text.contains("/dev/"), "{text}");
    assert!(text.contains(place.root.to_str().unwrap()), "{text}");
    assert!(text.contains("ONLY=a=b"), "{text}");
    for hidden in ["CARGO", "HOME=", "SSH_AUTH_SOCK"] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
    if cfg!(target_os = "linux") {
        assert!(text.contains("SigBlk:\t0000000000000000"), "{text}");
    }
    // The key only becomes a signal in a controlling terminal.
    client.type_in("\x03");
    client.until("interrupted");
    assert_eq!(client.exit().code, Some(3));
}

/// As a background job of a script, or below a launcher that ignores them.
#[test]
fn what_the_caller_ignores_still_works_in_the_terminal() {
    let place = Place::new();
    let launch =
        place.sh("trap 'echo interrupted; exit 3' INT; echo ready; while :; do sleep 0.05; done");
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            "trap '' INT QUIT TERM HUP CHLD PIPE TSTP; exec \"$0\" hold",
            GUARD,
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&launch.encode())
        .unwrap();
    let mut answer = Vec::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_end(&mut answer)
        .unwrap();
    child.wait().unwrap();
    let Launched::Ready { pid, socket } = Launched::decode(&answer[4..]).unwrap() else {
        panic!("no holder");
    };
    place.pids.borrow_mut().push(pid);
    let held = Held {
        pid,
        socket: PathBuf::from(std::ffi::OsStr::from_bytes(&socket)),
        session: launch.session,
        secret: launch.secret.clone(),
    };
    let (mut client, _) = held.attach();
    client.until("ready");
    client.type_in("\x03");
    client.until("interrupted");
    assert_eq!(client.exit().code, Some(3));
}

#[test]
fn a_login_shell_gets_its_name() {
    let place = Place::new();
    let mut launch = place.launch(&["/bin/sh"]);
    launch.arg0 = Some(b"-sh".to_vec());
    let held = place.start(&launch).unwrap();
    let (mut client, _) = held.attach();
    client.type_in("echo \"<$0>\"\n");
    client.until("<-sh>");
    client.send(&Frame::Kill);
    client.closed();
    clean(&place, &held);
}

#[test]
fn a_lost_connection_costs_nothing() {
    let place = Place::new();
    let held = place
        .start(
            &place.sh("echo first; read a; echo \"second $a\"; read b; echo \"third $b\"; read c"),
        )
        .unwrap();
    let (mut client, _) = held.attach();
    client.until("first");
    let (offset, pid) = (client.offset, held.pid);
    client.type_in("one\n");
    drop(client);
    // The key it sent just before still arrives.
    eventually("more output", || {
        let mut probe = held.proven(Role::Watch);
        probe.send(&Frame::InfoRequest);
        loop {
            if let Some(Frame::Info(info)) = probe.next() {
                assert_eq!(info.state, SessionState::Running);
                return (info.details.unwrap().offset > offset + 10).then_some(());
            }
        }
    });
    let mut client = held.proven(Role::Control);
    client.send(&Frame::Attach(Attach {
        resume: Some(offset),
        ..asks(1)
    }));
    let attached = client.attached();
    assert_eq!((attached.resume, attached.input), (Resume::Exact, 1));
    client.until("second one");
    assert!(!client.sees("first"), "sent twice");
    // An input it repeats is not typed again.
    client.send(&Frame::Input {
        seq: 1,
        bytes: b"one\n".to_vec(),
    });
    client.type_in("two\n");
    client.until("third two");
    assert_eq!(held.pid, pid);

    // One that never saw it gets the screen.
    let mut other = held.proven(Role::Watch);
    other.send(&Frame::Attach(Attach {
        control: false,
        ..asks(2)
    }));
    assert_eq!(other.attached().resume, Resume::Fresh);
    other.until("third two");
    assert!(other.sees("first"));
}

#[test]
fn the_end_waits_for_the_app() {
    let place = Place::new();
    let held = place.start(&place.sh("read a; echo bye; exit 4")).unwrap();
    let (mut client, _) = held.attach();
    client.type_in("\n");
    drop(client);
    eventually("the end", || {
        (place.state(&held)? == "exited").then_some(())
    });
    let (mut client, attached) = held.attach();
    assert_eq!(attached.failure, None);
    client.until("bye");
    assert_eq!(client.exit().code, Some(4));
    // Leaving again is not the same as knowing.
    drop(client);
    let (mut client, _) = held.attach();
    assert_eq!(client.exit().code, Some(4));
    client.send(&Frame::ExitAck);
    client.closed();
    clean(&place, &held);
}

#[test]
fn what_was_typed_last_arrives_also_when_the_app_dies() {
    let place = Place::new();
    for _ in 0..20 {
        // The output keeps the holder writing to an app that is gone.
        let held = place
            .start(&place.sh("(yes | head -c 300000) & read a; exit 4"))
            .unwrap();
        let (mut client, _) = held.attach();
        client.type_in("\n");
        drop(client);
        eventually("the end", || {
            (place.state(&held)? == "exited").then_some(())
        });
        let (mut client, _) = held.attach();
        assert_eq!(client.exit().code, Some(4));
        client.send(&Frame::ExitAck);
        client.closed();
    }
}

#[test]
fn the_last_wish_of_an_app_counts() {
    let place = Place::new();
    for n in 0..20 {
        let script = if n % 2 == 0 { "sleep 100" } else { "yes" };
        let held = place.start(&place.sh(script)).unwrap();
        let (mut client, _) = held.attach();
        client.send(&Frame::Kill);
        drop(client);
        held.gone();
        assert_eq!(place.state(&held), None);
    }
}

#[test]
fn who_ends_a_program_hears_how_it_ended() {
    let place = Place::new();
    let held = place
        .start(&place.sh("trap 'exit 3' HUP; echo ready; while :; do sleep 0.05; done"))
        .unwrap();
    let (mut client, _) = held.attach();
    client.until("ready");
    client.send(&Frame::Kill);
    assert_eq!(client.exit().code, Some(3));
    client.closed();
    clean(&place, &held);
}

#[test]
fn all_lines_stay_when_a_program_ends_alone() {
    let place = Place::new();
    for _ in 0..5 {
        let held = place.start(&place.sh("read a; seq 1 30000")).unwrap();
        let (mut client, _) = held.attach();
        client.type_in("\n");
        drop(client);
        eventually("the end", || {
            (place.state(&held)? == "exited").then_some(())
        });
        let (mut client, attached) = held.attach();
        assert_eq!(attached.resume, Resume::Fresh);
        client.exit();
        for line in ["25000", "29999", "30000"] {
            assert!(client.sees(line), "{line}");
        }
        client.send(&Frame::ExitAck);
        client.closed();
    }
}

#[test]
fn every_device_numbers_its_own_keys() {
    let place = Place::new();
    let held = place
        .start(&place.sh("stty -echo; echo ready; cat"))
        .unwrap();
    let (mut first, _) = held.attach();
    first.until("ready");
    for text in ["one\n", "two\n", "three\n"] {
        first.type_in(text);
    }
    first.until("three");
    assert!(first.input_done > 0);
    let mut second = held.proven(Role::Control);
    second.send(&Frame::Attach(asks(2)));
    assert_eq!(second.attached().input, 0);
    second.type_in("four\n");
    second.until("four");
    // The first comes back and goes on where it was, whatever the other did.
    drop(first);
    let (mut first, attached) = held.attach();
    assert_eq!(attached.input, 3);
    first.seq = 3;
    first.type_in("five\n");
    first.until("five");
    first.send(&Frame::Kill);
    held.gone();
}

#[test]
fn keys_that_nobody_reads_do_not_cost_the_connection() {
    let place = Place::new();
    let held = place
        .start(&place.sh("stty raw -echo; echo ready; sleep 100"))
        .unwrap();
    let (mut client, _) = held.attach();
    client.until("ready");
    let half = "x".repeat(60_000);
    for _ in 0..15 {
        client.type_in(&half);
    }
    client.send(&Frame::InfoRequest);
    drop(client);
    // Another one's first key has a place.
    let mut other = held.proven(Role::Control);
    other.send(&Frame::Attach(asks(2)));
    other.attached();
    other.type_in("y");
    other.send(&Frame::InfoRequest);
    while !matches!(other.next(), Some(Frame::Info(_))) {}
    other.send(&Frame::Kill);
    held.gone();
}

#[test]
fn a_stopped_holder_is_not_a_lost_one() {
    let place = Place::new();
    let held = place.start(&place.sh("sleep 100")).unwrap();
    let (mut client, _) = held.attach();
    signal(held.pid, nix::sys::signal::Signal::SIGSTOP);
    let state = place.state(&held);
    signal(held.pid, nix::sys::signal::Signal::SIGCONT);
    assert_eq!(state.as_deref(), Some("unreachable"));
    assert_eq!(place.state(&held).as_deref(), Some("running"));
    client.send(&Frame::Kill);
    held.gone();
}

#[test]
fn a_shutdown_leaves_word_of_the_session() {
    let place = Place::new();
    let held = place.start(&place.sh("sleep 100")).unwrap();
    let (client, _) = held.attach();
    signal(held.pid, nix::sys::signal::Signal::SIGTERM);
    held.gone();
    drop(client);
    assert_eq!(place.state(&held).as_deref(), Some("ended"));
    let record = place.record(&held);
    assert!(record.contains("\"stopped\":true"), "{record}");
    // The same after its program ended and before anyone knew.
    let held = place.start(&place.sh("exit 9")).unwrap();
    drop(held.attach());
    eventually("the end", || {
        (place.state(&held)? == "exited").then_some(())
    });
    signal(held.pid, nix::sys::signal::Signal::SIGTERM);
    held.gone();
    let record = place.record(&held);
    assert!(record.contains("\"code\":9"), "{record}");
}

#[test]
fn the_end_of_the_output_waits_for_a_slow_app() {
    let place = Place::new();
    for _ in 0..5 {
        let held = place
            .start(&place.sh("head -c 500000 /dev/zero | tr '\\0' x; echo; echo the last line"))
            .unwrap();
        let (mut client, _) = held.attach();
        // Longer than a holder waits for a terminal nobody writes to.
        std::thread::sleep(Duration::from_millis(400));
        client.until("the last line");
        let exit = client.exit();
        assert_eq!((exit.code, exit.offset), (Some(0), client.offset));
        client.send(&Frame::ExitAck);
        client.closed();
    }
}

#[test]
fn what_the_program_leaves_behind_is_collected() {
    let place = Place::new();
    let held = place
        .start(&place.sh(
            "(trap '' HUP; for i in 1 2 3 4 5 6 7 8; do (sleep 0.1 &) ; sleep 0.1; done) & exit 0",
        ))
        .unwrap();
    let (mut client, _) = held.attach();
    client.exit();
    std::thread::sleep(Duration::from_millis(1500));
    let out = Command::new("ps")
        .args(["-A", "-o", "ppid=,stat="])
        .output();
    // The slim test image has no `ps`; there /proc says the same.
    let zombies = match out {
        Ok(out) => String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|line| line.trim().split_once(' '))
            .filter(|(parent, state)| {
                parent.parse() == Ok(held.pid) && state.trim().starts_with('Z')
            })
            .count(),
        Err(_) => std::fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| std::fs::read_to_string(entry.ok()?.path().join("stat")).ok())
            .filter(|stat| {
                let rest = stat.rsplit(") ").next().unwrap_or_default();
                rest.starts_with(&format!("Z {} ", held.pid))
            })
            .count(),
    };
    assert_eq!(zombies, 0);
    client.send(&Frame::ExitAck);
    client.closed();
}

#[test]
fn nobody_can_sit_between_the_app_and_a_session() {
    let place = Place::new();
    let held = place.start(&place.sh("sleep 100")).unwrap();
    // What the app proves names the process it sees, which is not the holder
    // when another one passes the greeting on.
    let mut passed_on = Client::on(
        UnixStream::connect(&held.socket).unwrap(),
        std::process::id(),
    );
    let nonce = random();
    passed_on.send(&Frame::Hello(Hello {
        versions: VERSIONS,
        features: Vec::new(),
        nonce,
    }));
    let Some(Frame::Hello(hello)) = passed_on.next() else {
        panic!("no hello");
    };
    let greeting = Greeting {
        session: held.session,
        client: nonce,
        holder: hello.nonce,
        process: std::process::id(),
    };
    let mac = held.secret.proof(Side::Client, Role::Control, &greeting);
    passed_on.send(&Frame::Proof {
        role: Role::Control,
        mac,
    });
    passed_on.closed();
    // From another machine nobody sees a process.
    let mut remote = Client::on(UnixStream::connect(&held.socket).unwrap(), 0);
    remote.prove(held.session, &held.secret, Role::Control);
    remote.send(&Frame::Attach(asks(1)));
    remote.attached();
    remote.send(&Frame::InfoRequest);
    let details = loop {
        if let Some(Frame::Info(info)) = remote.next() {
            break info.details.unwrap();
        }
    };
    assert_eq!(details.note, b"a note");
    let kept = std::fs::read(place.folder().join(format!("{}.json", held.session))).unwrap();
    assert!(!String::from_utf8_lossy(&kept).contains("a note"));
    remote.send(&Frame::Kill);
    held.gone();
}

#[test]
fn a_watcher_cannot_push_the_controller_out() {
    let place = Place::new();
    let held = place
        .start(&place.sh("read a; echo got $a; sleep 100"))
        .unwrap();
    let (mut client, _) = held.attach();
    let mut watcher = held.proven(Role::Watch);
    watcher.send(&Frame::Attach(asks(1)));
    watcher.closed();
    client.type_in("it\n");
    client.until("got it");
    client.send(&Frame::Kill);
    held.gone();
}

#[test]
fn a_session_can_be_stopped_without_its_secret() {
    let place = Place::new();
    let held = place
        .start(&place.sh("trap '' HUP TERM; while :; do sleep 1; done"))
        .unwrap();
    let (client, attached) = held.attach();
    drop(client);
    let stop = |id: &str| {
        Command::new(GUARD)
            .args(["hold-stop", "--folder"])
            .arg(place.folder())
            .arg(id)
            .output()
            .unwrap()
    };
    let out = stop(&held.session.to_string());
    assert!(out.status.success(), "{out:?}");
    held.gone();
    eventually("the end of the program", || {
        (!alive(attached.pid)).then_some(())
    });
    let again = stop(&held.session.to_string());
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("hold-failed"));
}

impl Place {
    fn stop(&self, held: &Held) -> bool {
        let out = Command::new(GUARD)
            .args(["hold-stop", "--folder"])
            .arg(self.folder())
            .arg(held.session.to_string())
            .output()
            .unwrap();
        out.status.success()
    }
}

#[test]
fn whatever_is_left_of_a_session_can_be_stopped() {
    let stubborn = "trap '' HUP TERM; echo up; while :; do sleep 0.2; done 2>/dev/null";
    // Its lock file was removed, so nothing but the socket says who holds it.
    let place = Place::new();
    let held = place.start(&place.sh(stubborn)).unwrap();
    let (mut client, attached) = held.attach();
    client.until("up");
    std::fs::remove_file(place.folder().join(format!("{}.lock", held.session))).unwrap();
    assert!(place.stop(&held));
    eventually("both to end", || {
        (!alive(held.pid) && !alive(attached.pid)).then_some(())
    });

    // The holder died, and its program does not mind.
    let held = place.start(&place.sh(stubborn)).unwrap();
    let (mut client, attached) = held.attach();
    client.until("up");
    signal(held.pid, nix::sys::signal::Signal::SIGKILL);
    eventually("the end of the holder", || {
        (place.state(&held)? == "orphaned").then_some(())
    });
    assert!(place.stop(&held));
    assert!(!alive(attached.pid));
    assert_eq!(place.state(&held).as_deref(), Some("lost"));

    // Nobody attached, and it stands still: there is no record of it.
    let held = place.start(&place.sh(stubborn)).unwrap();
    signal(held.pid, nix::sys::signal::Signal::SIGSTOP);
    assert!(place.stop(&held));
    eventually("the end of the holder", || (!alive(held.pid)).then_some(()));
}

/// The record is older than the process that has the number now.
#[test]
fn a_process_that_got_the_number_of_a_lost_program_is_left_alone() {
    let place = Place::new();
    let held = place.start(&place.sh("echo up; read a")).unwrap();
    let (mut client, attached) = held.attach();
    client.until("up");
    signal(held.pid, nix::sys::signal::Signal::SIGKILL);
    eventually("the end of both", || {
        (!alive(held.pid) && !alive(attached.pid)).then_some(())
    });
    // The start is known to a second where the system tells no more.
    std::thread::sleep(Duration::from_millis(2500));
    // A holder leads a session of its own, as a program does.
    let other = place.start(&place.sh("echo up; read a")).unwrap();
    let file = place.folder().join(format!("{}.json", held.session));
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    record["pid"] = other.pid.into();
    record["holder"] = other.pid.into();
    std::fs::write(&file, record.to_string()).unwrap();
    assert_eq!(place.state(&held).as_deref(), Some("lost"));
    assert!(!place.stop(&held));
    assert!(alive(other.pid));
    // Not even when someone else has the lock.
    let lock = place.folder().join(format!("{}.lock", held.session));
    let lock = std::fs::File::create(lock).unwrap();
    lock.lock().unwrap();
    assert!(!place.stop(&held));
    assert!(alive(other.pid));
}

/// The holder was killed before it noted the program's number.
#[test]
fn a_program_nobody_knows_does_not_run() {
    let place = Place::new();
    let ran = place.root.join("ran");
    let script = format!("echo > {}", ran.display());
    for goes in [false, true] {
        let pair = nix::pty::openpty(None, None).unwrap();
        let (mut holder, child) = UnixStream::pair().unwrap();
        let mut child = Command::new(GUARD)
            .args(["hold-child", "0", "sh", "/bin/sh", "-c", &script])
            .stdin(pair.slave.try_clone().unwrap())
            .stdout(pair.slave)
            .stderr(std::os::fd::OwnedFd::from(child))
            .spawn()
            .unwrap();
        // It is found by its number as the leader of its session.
        let mut ready = [0];
        holder.read_exact(&mut ready).unwrap();
        assert_eq!(ready, [1]);
        let pid = nix::unistd::Pid::from_raw(child.id().cast_signed());
        assert_eq!(nix::unistd::getsid(Some(pid)), Ok(pid));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!ran.exists());
        if goes {
            holder.write_all(&[1]).unwrap();
        }
        drop(holder);
        assert_eq!(child.wait().unwrap().success(), goes);
        assert_eq!(ran.exists(), goes);
    }
}

#[test]
fn a_file_of_another_kind_does_not_stop_the_list() {
    let place = Place::new();
    let held = place.start(&place.sh("sleep 100")).unwrap();
    let (mut client, _) = held.attach();
    let other = HeldId::from_bytes(random());
    let fifo = place.folder().join(format!("{other}.json"));
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU).unwrap();
    let begun = Instant::now();
    assert_eq!(place.state(&held).as_deref(), Some("running"));
    assert!(begun.elapsed() < Duration::from_secs(5));
    client.send(&Frame::Kill);
    held.gone();
}

#[test]
fn a_folder_that_cannot_be_read_is_not_an_empty_one() {
    use std::os::unix::fs::PermissionsExt;
    let place = Place::new();
    let list = || {
        Command::new(GUARD)
            .args(["hold-list", "--folder"])
            .arg(place.folder())
            .output()
            .unwrap()
    };
    assert!(list().status.success());
    std::fs::create_dir(place.folder()).unwrap();
    std::fs::set_permissions(place.folder(), PermissionsExt::from_mode(0o755)).unwrap();
    let out = list();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("hold-failed"));
}

#[test]
fn a_program_that_cannot_start_leaves_nothing() {
    let place = Place::new();
    std::fs::write(place.root.join("plain"), "x").unwrap();
    let plain = place.root.join("plain");
    let cases = [
        (place.launch(&["/no/such/program"]), StartFailure::NotFound),
        (
            place.launch(&[plain.to_str().unwrap()]),
            StartFailure::PermissionDenied,
        ),
        (
            Launch {
                cwd: b"/no/such/folder".to_vec(),
                ..place.sh("true")
            },
            StartFailure::Folder,
        ),
    ];
    for (launch, failure) in cases {
        let held = place.start(&launch).unwrap();
        let (mut client, attached) = held.attach();
        assert_eq!(attached.failure, Some(failure));
        client.closed();
        clean(&place, &held);
    }
}

/// As on a host, where the app knows neither the shell nor its environment.
#[test]
fn a_launch_may_leave_the_shell_to_the_account() {
    let place = Place::new();
    let home = place.root.to_str().unwrap();
    let mut launch = place.launch(&[]);
    launch.account = true;
    launch.cwd.clear();
    launch.env.retain(|(name, _)| name == b"TERM");
    let env = [
        ("HOME", home),
        ("SHELL", "/bin/sh"),
        ("LANG", "C"),
        ("SSH_CONNECTION", "over"),
        ("SSH_AUTH_SOCK", "/gone"),
    ];
    let held = place.start_in(&launch, &env).unwrap();
    let (mut client, attached) = held.attach();
    assert_eq!(attached.failure, None);
    client.type_in("echo \"[$0] [$(pwd -P)] [$LANG$TERM] [$SSH_CONNECTION$SSH_AUTH_SOCK]\"\n");
    let home = place.root.canonicalize().unwrap();
    client.until(&format!(
        "[-sh] [{}] [Cxterm-256color] []",
        home.to_str().unwrap()
    ));
}

#[test]
fn a_session_starts_once() {
    let place = Place::new();
    let launch = place.sh("echo run >> runs; read a; exit 1");
    let held = place.start(&launch).unwrap();
    assert!(place.start(&launch).is_err_and(|r| r.contains("before")));
    let (mut client, _) = held.attach();
    eventually("the program", || {
        place.root.join("runs").exists().then_some(())
    });
    assert!(place.start(&launch).is_err());
    // Its holder dies, and nobody knows how the program ended.
    signal(held.pid, nix::sys::signal::Signal::SIGKILL);
    client.closed();
    eventually("the loss", || (place.state(&held)? == "lost").then_some(()));
    assert!(place.start(&launch).is_err());
    let runs = std::fs::read_to_string(place.root.join("runs")).unwrap();
    assert_eq!(runs, "run\n");
    // The app takes note, and the name is free.
    let forget = Command::new(GUARD)
        .args(["hold-forget", &held.session.to_string(), "--folder"])
        .arg(place.folder())
        .status()
        .unwrap();
    assert!(forget.success());
    assert_eq!(place.files(), Vec::<String>::new());
}

#[test]
fn one_dead_holder_ends_one_session() {
    let place = Place::new();
    let script = "echo $$; read a; echo still here; read b";
    let held: Vec<Held> = (0..3)
        .map(|_| place.start(&place.sh(script)).unwrap())
        .collect();
    let mut clients: Vec<(Client, Attached)> = held.iter().map(Held::attach).collect();
    for (client, _) in &mut clients {
        client.until("\n");
    }
    let program = clients[1].1.pid;
    assert!(alive(program));
    signal(held[1].pid, nix::sys::signal::Signal::SIGKILL);
    eventually("the end of its program", || (!alive(program)).then_some(()));
    for n in [0, 2] {
        clients[n].0.type_in("\n");
        clients[n].0.until("still here");
    }
}

#[test]
fn only_the_secret_opens_a_session() {
    let place = Place::new();
    let held = place.start(&place.sh("read a")).unwrap();
    let (mut owner, _) = held.attach();
    let nonce = random();
    let hello = Frame::Hello(Hello {
        versions: VERSIONS,
        features: Vec::new(),
        nonce,
    });

    // A wrong key, the watch key as control, and an answer sent back.
    for wrong in [
        Secret::from_bytes(random()),
        held.secret.key(Role::Watch),
        held.secret.clone(),
    ] {
        let mut client = held.connect();
        client.send(&hello);
        let Some(Frame::Hello(theirs)) = client.next() else {
            panic!("no hello");
        };
        let side = if wrong.as_bytes() == held.secret.as_bytes() {
            Side::Holder
        } else {
            Side::Client
        };
        let greeting = Greeting {
            session: held.session,
            client: nonce,
            holder: theirs.nonce,
            process: held.pid,
        };
        let mac = wrong.proof(side, Role::Control, &greeting);
        client.send(&Frame::Proof {
            role: Role::Control,
            mac,
        });
        assert_eq!(client.next(), None);
    }

    // Everything but the state needs the proof, and nothing comes first.
    let mut client = held.connect();
    client.send(&hello);
    client.send(&Frame::InfoRequest);
    client.next();
    let Some(Frame::Info(info)) = client.next() else {
        panic!("no info");
    };
    assert_eq!((info.state, info.details), (SessionState::Running, None));
    client.send(&Frame::Attach(asks(9)));
    assert_eq!(client.next(), None);
    let mut client = held.connect();
    client.send(&Frame::Kill);
    assert_eq!(client.next(), None);
    let mut client = held.connect();
    client.stream.write_all(&[0xff; 4096]).unwrap();
    assert_eq!(client.next(), None);

    // A version from another time gets an answer and the end.
    let mut client = held.connect();
    client.send(&Frame::Hello(Hello {
        versions: (900, 901),
        features: Vec::new(),
        nonce,
    }));
    assert!(matches!(client.next(), Some(Frame::Hello(_))));
    assert_eq!(client.next(), None);

    owner.type_in("\n");
    assert_eq!(owner.exit().code, Some(0));
}

#[test]
fn a_watcher_changes_nothing() {
    let place = Place::new();
    let held = place
        .start(&place.sh("stty size; read a; echo \"got <$a>\"; stty size; read b"))
        .unwrap();
    let (mut owner, _) = held.attach();
    owner.until("24 80");
    let mut watcher = held.proven(Role::Watch);
    watcher.send(&Frame::Attach(Attach {
        size: Some(size(10, 5)),
        ..asks(2)
    }));
    assert!(!watcher.attached().control);
    watcher.send(&Frame::Control(Control::Take));
    watcher.type_in("evil\n");
    watcher.send(&Frame::Resize(size(10, 5)));
    watcher.send(&Frame::Signal(Signal::Kill));
    watcher.send(&Frame::Kill);
    watcher.send(&Frame::ExitAck);
    watcher.send(&Frame::InfoRequest);
    while !matches!(watcher.next(), Some(Frame::Info(_))) {}
    owner.type_in("good\n");
    owner.until("got <good>");
    watcher.until("got <good>");
    while String::from_utf8_lossy(&owner.seen)
        .matches("24 80")
        .count()
        < 2
    {
        owner.next().unwrap();
    }
}

#[test]
fn control_moves_to_whoever_takes_it() {
    let place = Place::new();
    let held = place
        .start(&place.sh("read a; echo \"<$a>\"; read a; echo \"<$a>\"; stty size; read a"))
        .unwrap();
    let (mut first, _) = held.attach();
    let mut second = held.proven(Role::Control);
    second.send(&Frame::Attach(Attach {
        size: Some(size(100, 30)),
        ..asks(2)
    }));
    assert!(second.attached().control);
    first.wait_for(&Frame::Control(Control::NotYours));
    first.type_in("lost\n");
    second.type_in("two\n");
    second.until("<two>");
    first.until("<two>");
    first.send(&Frame::Control(Control::Take));
    first.wait_for(&Frame::Control(Control::Yours));
    second.wait_for(&Frame::Control(Control::NotYours));
    first.send(&Frame::Resize(size(70, 20)));
    first.type_in("one\n");
    first.until("<one>");
    first.until("20 70");
    assert!(!first.sees("lost"));
    // The same app again takes the place of its own old connection.
    let mut again = held.proven(Role::Control);
    again.send(&Frame::Attach(asks(1)));
    assert!(again.attached().control);
    first.closed();
}

#[test]
fn a_program_that_will_not_end_is_ended() {
    let place = Place::new();
    let held = place
        .start(&place.sh("trap '' HUP TERM INT; echo ready; while :; do sleep 0.05; done"))
        .unwrap();
    let (mut client, attached) = held.attach();
    client.until("ready");
    let start = Instant::now();
    client.send(&Frame::Kill);
    client.closed();
    clean(&place, &held);
    assert!(start.elapsed() < Duration::from_secs(5));
    assert!(!alive(attached.pid));

    // The same when the machine goes down.
    let held = place.start(&place.sh("echo ready; read a")).unwrap();
    let (mut client, attached) = held.attach();
    client.until("ready");
    signal(held.pid, nix::sys::signal::Signal::SIGHUP);
    std::thread::sleep(Duration::from_millis(100));
    assert!(alive(held.pid), "a closed terminal is not the end");
    signal(held.pid, nix::sys::signal::Signal::SIGTERM);
    client.closed();
    held.gone();
    // Nobody asked for this end, so there is word of it.
    assert_eq!(place.state(&held).as_deref(), Some("ended"));
    assert!(!alive(attached.pid));
}

#[test]
fn a_process_left_behind_does_not_hide_the_end() {
    let place = Place::new();
    let held = place
        .start(&place.sh("(trap '' HUP; sleep 30) & echo last words; exit 5"))
        .unwrap();
    let (mut client, _) = held.attach();
    let start = Instant::now();
    let exit = client.exit();
    assert_eq!(exit.code, Some(5));
    assert!(client.sees("last words"));
    assert!(start.elapsed() < Duration::from_secs(5));
}

#[test]
fn the_end_is_told_at_once() {
    let place = Place::new();
    for _ in 0..3 {
        let held = place.start(&place.sh("read -r x; echo bye")).unwrap();
        let (mut client, _) = held.attach();
        client.type_in("\n");
        let began = Instant::now();
        client.exit();
        let took = began.elapsed();
        assert!(took < Duration::from_millis(700), "{took:?}");
        assert!(client.sees("bye"));
        client.send(&Frame::ExitAck);
        clean(&place, &held);
    }
}

#[test]
fn the_last_output_is_never_lost() {
    let place = Place::new();
    for _ in 0..20 {
        let held = place
            .start(
                &place.sh("i=0; while [ $i -lt 300 ]; do echo line $i; i=$((i+1)); done; echo END"),
            )
            .unwrap();
        let (mut client, _) = held.attach();
        let exit = client.exit();
        assert!(client.sees("line 299\r\nEND\r\n"));
        assert_eq!(exit.offset, client.offset);
        client.send(&Frame::ExitAck);
        client.closed();
    }
}

#[test]
fn viewers_never_slow_the_program_and_a_stuck_app_only_for_a_moment() {
    let place = Place::new();
    // About 40 MB, far more than anything here keeps.
    let held =
        place
            .start(&place.sh(
                "read a; yes 'some words to fill a line with' | head -n 1300000; echo END; read b",
            ))
            .unwrap();
    let (mut client, _) = held.attach();
    let mut stuck = held.proven(Role::Watch);
    stuck.send(&Frame::Attach(Attach {
        control: false,
        ..asks(2)
    }));
    stuck.attached();
    client.type_in("\n");
    client.until("END");
    let resident = memory(held.pid);
    assert!(resident < 24 * 1024, "{resident} kB");

    // The one that fell behind gets the newest lines and the screen.
    stuck.until("END");
    assert!(stuck.seen.len() < 8 * 1024 * 1024);

    // Whoever only watches and reads nothing does not hold it up at all.
    let script = "read a; sleep 0.3; yes 'some words to fill a line with' | head -n 30000; \
                  touch free; read b";
    let held = place.start(&place.sh(script)).unwrap();
    let (mut client, _) = held.attach();
    let mut stuck = held.proven(Role::Watch);
    stuck.acknowledges = false;
    stuck.send(&Frame::Attach(Attach {
        control: false,
        ..asks(2)
    }));
    stuck.attached();
    client.type_in("\n");
    while client.input_done == 0 {
        client.next();
    }
    drop(client);
    let start = Instant::now();
    let free = place.root.join("free");
    eventually("the program running", || free.exists().then_some(()));
    let took = start.elapsed();
    assert!(took < Duration::from_millis(1800), "{took:?}");

    // The app is there and reads nothing: the program waits, then goes on.
    let held =
        place
            .start(&place.sh(
                "read a; yes 'some words to fill a line with' | head -n 30000; touch done; read b",
            ))
            .unwrap();
    let (mut client, _) = held.attach();
    client.acknowledges = false;
    client.type_in("\n");
    let start = Instant::now();
    let done = place.root.join("done");
    eventually("the program going on", || done.exists().then_some(()));
    let took = start.elapsed();
    assert!(took > Duration::from_millis(1500), "it was never held back");
    assert!(took < Duration::from_secs(12), "{took:?}");
}

/// Resident memory in kB.
fn memory(pid: u32) -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    String::from_utf8(out.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[test]
fn a_question_is_answered_once_also_with_nobody_there() {
    let place = Place::new();
    let held = place
        .start(
            &place.sh("stty raw -echo; read -r x </dev/null; touch asked; \
             while [ ! -e alone ]; do sleep 0.02; done; \
             printf '\\033[c'; dd bs=1 count=9 2>/dev/null | od -An -c | tr -d ' '; \
             stty min 0 time 5; dd bs=1 count=20 2>/dev/null | wc -c | tr -d ' ' | sed 's/^/left /'; \
             touch answered; \
             stty sane; read a"),
        )
        .unwrap();
    let (client, _) = held.attach();
    let asked = place.root.join("asked");
    eventually("the program", || asked.exists().then_some(()));
    drop(client);
    std::fs::write(place.root.join("alone"), "").unwrap();
    let answered = place.root.join("answered");
    eventually("the answer", || answered.exists().then_some(()));
    let (mut client, _) = held.attach();
    client.until("033[?62;22c");
    client.until("left 0");
}

#[test]
fn many_connections_do_not_shut_the_app_out_for_long() {
    let place = Place::new();
    let held = place.start(&place.sh("read a")).unwrap();
    let (mut client, _) = held.attach();
    let idle: Vec<UnixStream> = (0..40)
        .filter_map(|_| UnixStream::connect(&held.socket).ok())
        .collect();
    client.send(&Frame::InfoRequest);
    while !matches!(client.next(), Some(Frame::Info(_))) {}
    drop(idle);
    let (_again, attached) = eventually("room again", || {
        std::panic::catch_unwind(|| held.attach()).ok()
    });
    assert!(attached.control);
}

/// `io::copy` would splice, which locks the pipe while it waits.
fn pump(from: &mut impl Read, to: &mut impl Write) {
    let mut buffer = [0; 4096];
    while let Ok(n @ 1..) = from.read(&mut buffer) {
        if to.write_all(&buffer[..n]).is_err() {
            return;
        }
    }
}

#[test]
fn a_connection_without_the_socket_works_the_same() {
    let place = Place::new();
    let held = place
        .start(&place.sh("read a; echo \"got $a\"; exit 2"))
        .unwrap();
    let mut bridge = Command::new(GUARD)
        .args(["hold-connect", "--folder"])
        .arg(place.folder())
        .arg(held.session.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    // Joins the pipes to a socket, so the same client can use them.
    let (ours, theirs) = UnixStream::pair().unwrap();
    let (mut to, mut from) = (bridge.stdin.take().unwrap(), bridge.stdout.take().unwrap());
    let mut up = theirs.try_clone().unwrap();
    std::thread::spawn(move || {
        pump(&mut up, &mut to);
    });
    std::thread::spawn(move || {
        let mut theirs = theirs;
        pump(&mut from, &mut theirs);
        let _ = theirs.shutdown(std::net::Shutdown::Both);
    });
    let mut client = Client::on(ours, held.pid);
    client.prove(held.session, &held.secret, Role::Control);
    client.send(&Frame::Attach(asks(1)));
    client.type_in("through\n");
    client.until("got through");
    assert_eq!(client.exit().code, Some(2));
    client.send(&Frame::ExitAck);
    client.closed();
    assert!(bridge.wait().unwrap().success());
    clean(&place, &held);
}

#[test]
fn a_holder_nobody_uses_ends_without_running_anything() {
    let place = Place::new();
    let held = place.start(&place.sh("touch ran")).unwrap();
    let start = Instant::now();
    clean(&place, &held);
    assert!(start.elapsed() > Duration::from_secs(5));
    assert!(!place.root.join("ran").exists());
}

#[test]
fn a_bad_launch_is_refused_in_words() {
    let place = Place::new();
    let mut launch = place.sh("true");
    launch.folder = place
        .root
        .join("x".repeat(100))
        .as_os_str()
        .as_bytes()
        .to_vec();
    assert!(place.start(&launch).is_err_and(|r| r.contains("longer")));
    let open = place.root.join("open");
    std::fs::create_dir(&open).unwrap();
    let mode = std::os::unix::fs::PermissionsExt::from_mode(0o777);
    std::fs::set_permissions(&open, mode).unwrap();
    launch.folder = open.as_os_str().as_bytes().to_vec();
    assert!(place.start(&launch).is_err_and(|r| r.contains("owner")));

    let mut child = Command::new(GUARD)
        .arg("hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(&[9; 64]).unwrap();
    let answer = child.wait_with_output().unwrap().stdout;
    assert!(matches!(
        Launched::decode(&answer[4..]).unwrap(),
        Launched::Refused(_)
    ));
}

#[cfg(target_os = "linux")]
#[test]
fn an_idle_holder_sleeps() {
    let place = Place::new();
    let held = place.start(&place.sh("echo ready; read a")).unwrap();
    let (mut client, _) = held.attach();
    client.until("ready");
    let switches = || -> u64 {
        std::fs::read_to_string(format!("/proc/{}/status", held.pid))
            .unwrap()
            .lines()
            .filter_map(|line| line.split_once("voluntary_ctxt_switches:"))
            .map(|(_, count)| count.trim().parse::<u64>().unwrap())
            .sum()
    };
    // A loop that never waits hardly switches, but it uses the processor.
    let ticks = || -> u64 {
        let stat = std::fs::read_to_string(format!("/proc/{}/stat", held.pid)).unwrap();
        let fields: Vec<&str> = stat.rsplit(") ").next().unwrap().split(' ').collect();
        fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap()
    };
    let quiet = |what: &str| {
        std::thread::sleep(Duration::from_millis(500));
        let before = (switches(), ticks());
        std::thread::sleep(Duration::from_secs(3));
        assert_eq!((switches(), ticks()), before, "{what}");
    };
    quiet("with the app there");
    drop(client);
    quiet("with nobody there");
}

#[test]
fn what_others_can_read_has_no_secret() {
    let place = Place::new();
    let mut launch = place.sh("echo private words; read a");
    launch
        .env
        .push((b"TOKEN".to_vec(), b"hidden-value".to_vec()));
    let held = place.start(&launch).unwrap();
    let (mut client, attached) = held.attach();
    client.until("private");
    for name in place.files() {
        let path: PathBuf = Path::new(&place.folder()).join(&name);
        if path.extension().is_some_and(|kind| kind == "sock") {
            continue;
        }
        let text = String::from_utf8_lossy(&std::fs::read(&path).unwrap()).into_owned();
        for hidden in ["hidden-value", "private", "read a"] {
            assert!(!text.contains(hidden), "{name}: {text}");
        }
    }
    let _ = attached;
    let out = Command::new("ps")
        .args(["-o", "args=", "-p", &held.pid.to_string()])
        .output()
        .unwrap();
    let args = String::from_utf8(out.stdout).unwrap();
    assert!(
        !args.contains("private") && !args.contains("hidden"),
        "{args}"
    );
}
