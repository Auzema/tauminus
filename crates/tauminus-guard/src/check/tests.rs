// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![allow(
    clippy::assert_is_empty,
    reason = "assert_eq! on bytes needs a typed empty slice; is_empty reads better"
)]

use std::fs;
use std::io::Cursor;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::sync::mpsc::Receiver;

use super::*;
use crate::testdir::TestDir;
use crate::wire::FrameError;

const AGENT: &str = "0123456789abcdef0123456789abcdef";
const SESSION: &str = "fedcba9876543210fedcba9876543210";

struct Setup {
    dir: TestDir,
    args: Args,
}

impl Setup {
    fn new() -> Self {
        let dir = TestDir::new();
        let folder = dir.path().join("guard");
        sys::create_private_dir(&folder).unwrap();
        let args = Args {
            revision: None,
            socket: folder.join("00-11.sock"),
            spool: dir.path().join("spool/00-11.jsonl"),
            probe: false,
        };
        Self { dir, args }
    }

    /// A broker stand-in that answers one connection with `reply`, or closes
    /// it unanswered when `reply` is `None`, and hands back what it read.
    fn broker(&self, reply: Option<Reply>) -> Receiver<Result<Request, FrameError>> {
        self.broker_with_sync(reply, crate::spool::persist_stage)
    }

    fn broker_with_sync(
        &self,
        reply: Option<Reply>,
        sync_candidate: impl FnMut(wire::ReceiptStage, &mut fs::File, u64) -> io::Result<()>
        + Send
        + 'static,
    ) -> Receiver<Result<Request, FrameError>> {
        let listener = sys::with_umask(0o177, || UnixListener::bind(&self.args.socket)).unwrap();
        let (send, receive) = mpsc::channel();
        let spool = Spool::new(&self.args.spool).unwrap();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let request = wire::read_frame(&mut &stream, SOCKET_FRAME)
                .and_then(|body| wire::parse::<Request>(&body));
            if let Some(reply) = reply {
                wire::write_frame(&mut &stream, &reply, SOCKET_FRAME).unwrap();
                if reply == Reply::allow()
                    && let Ok(Request::Check {
                        agent,
                        session,
                        request,
                        ..
                    }) = &request
                {
                    crate::broker::confirm_allow(
                        &stream,
                        &spool,
                        agent,
                        session.as_ref(),
                        (request, None),
                        sync_candidate,
                    );
                }
            }
            send.send(request).unwrap();
        });
        receive
    }

    fn run(&self, input: &str, env: &Env) -> Outcome {
        run(&self.args, Cursor::new(input.as_bytes().to_vec()), env)
    }

    fn spooled(&self) -> Vec<String> {
        fs::read_to_string(&self.args.spool)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn env() -> Env {
    Env {
        agent: Some(AGENT.to_owned()),
        session: Session::Set(SESSION.to_owned()),
    }
}

fn input(command: &str) -> String {
    serde_json::json!({
        "session_id": "x",
        "cwd": "/srv/app",
        "tool_name": "Bash",
        "tool_input": {"command": command, "description": "d"},
    })
    .to_string()
}

#[test]
fn no_socket_denies_within_two_seconds_and_spools() {
    let setup = Setup::new();
    let start = Instant::now();
    let outcome = setup.run(&input("ls"), &env());
    assert_eq!(outcome, Outcome::Deny(Reason::NoBroker));
    assert!(start.elapsed() < Duration::from_secs(2));
    assert!(Reason::NoBroker.sentence().contains("policy unavailable"));
    let lines = setup.spooled();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].contains("\"r\":\"no-broker\""));
    assert!(lines[0].contains(AGENT));
}

#[test]
fn a_stalled_spool_write_delays_the_denial_by_the_write_budget_at_most() {
    let setup = Setup::new();
    let (_hold, stuck) = mpsc::channel::<()>();
    let started = Instant::now();
    let outcome = run_with(
        &setup.args,
        Cursor::new(input("ls").into_bytes()),
        &env(),
        lookup,
        move |_, _| {
            // A hung folder: it returns after 4 s, long after the budget.
            let _ = stuck.recv_timeout(Duration::from_secs(4));
        },
    );
    let waited = started.elapsed();
    assert_eq!(outcome, Outcome::Deny(Reason::NoBroker));
    assert!(waited >= SPOOL_WRITE, "{waited:?}");
    assert!(
        waited < SPOOL_WRITE + Duration::from_millis(700),
        "{waited:?}"
    );
    assert!(waited < Duration::from_secs(2));
}

/// A lookup on a slow folder that ends with no socket.
#[expect(
    clippy::disallowed_methods,
    reason = "a thread that stands in for a slow folder"
)]
fn slow_and_missing(_: &Path, _: u32) -> Result<(), Reason> {
    thread::sleep(Duration::from_millis(1500));
    Err(Reason::NoBroker)
}

/// A lookup that does not return within the test.
#[expect(
    clippy::disallowed_methods,
    reason = "a thread that stands in for a stuck folder"
)]
#[expect(clippy::unnecessary_wraps, reason = "the type of a lookup")]
fn stuck(_: &Path, _: u32) -> Result<(), Reason> {
    thread::sleep(Duration::from_secs(6));
    Ok(())
}

/// The whole check, input read to exit, with a spool write that never ends.
fn timed(find: Lookup) -> (Outcome, Duration) {
    let setup = Setup::new();
    let (_hold, busy) = mpsc::channel::<()>();
    let started = Instant::now();
    let outcome = run_with(
        &setup.args,
        Cursor::new(input("ls").into_bytes()),
        &env(),
        find,
        move |_, _| {
            let _ = busy.recv_timeout(Duration::from_secs(8));
        },
    );
    (outcome, started.elapsed())
}

#[test]
fn a_slow_missing_socket_lookup_and_a_busy_spool_still_end_by_two_seconds() {
    let (outcome, total) = timed(slow_and_missing);
    assert_eq!(outcome, Outcome::Deny(Reason::NoBroker));
    // The lookup used 1.5 s. The spool gets what is left of the 1.8 s
    // window, not a fresh second, so the denial is out with 200 ms to spare
    // for printing and exit. The 100 ms of tolerance here is the thread
    // hand-offs.
    assert!(total >= Duration::from_millis(1500), "{total:?}");
    assert!(total < Duration::from_millis(1900), "{total:?}");
}

#[test]
fn a_lookup_that_never_returns_is_cut_at_the_connect_deadline() {
    let (outcome, total) = timed(stuck);
    assert_eq!(outcome, Outcome::Deny(Reason::ConnectTimeout));
    assert!(
        total >= CONNECT.checked_sub(EXIT_MARGIN).unwrap(),
        "{total:?}"
    );
    assert!(total < Duration::from_millis(1900), "{total:?}");
}

/// A broker stand-in that reads the request, waits `delay`, then answers
/// with `reply`, or closes unanswered.
#[expect(
    clippy::disallowed_methods,
    reason = "a thread that stands in for a slow broker"
)]
fn late_broker(setup: &Setup, delay: Duration, reply: Option<Reply>) {
    let listener = sys::with_umask(0o177, || UnixListener::bind(&setup.args.socket)).unwrap();
    thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        let _ = wire::read_frame(&mut &stream, SOCKET_FRAME);
        thread::sleep(delay);
        if let Some(reply) = reply {
            let _ = wire::write_frame(&mut &stream, &reply, SOCKET_FRAME);
        }
    });
}

#[test]
fn a_broker_full_that_arrives_after_the_connect_window_is_still_spooled() {
    let setup = Setup::new();
    late_broker(
        &setup,
        CONNECT + Duration::from_millis(300),
        Some(Reply::deny(Reason::BrokerFull)),
    );
    let outcome = setup.run(&input("ls"), &env());
    assert_eq!(outcome, Outcome::Deny(Reason::BrokerFull));
    // The lock is free: the record must be there.
    let lines = setup.spooled();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("\"r\":\"broker-full\""));
}

#[test]
fn a_bad_request_that_arrives_after_the_connect_window_is_still_spooled() {
    let setup = Setup::new();
    late_broker(
        &setup,
        CONNECT + Duration::from_millis(300),
        Some(Reply::deny(Reason::BadRequest)),
    );
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::BadRequest)
    );
    assert_eq!(setup.spooled().len(), 1);
}

#[test]
fn no_verdict_after_the_connect_window_is_still_spooled() {
    let setup = Setup::new();
    late_broker(&setup, CONNECT + Duration::from_millis(300), None);
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::NoVerdict)
    );
    let lines = setup.spooled();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("\"r\":\"no-verdict\""));
}

#[test]
fn a_spool_write_that_finishes_ends_the_wait_at_once() {
    let setup = Setup::new();
    let started = Instant::now();
    let outcome = run_with(
        &setup.args,
        Cursor::new(input("ls").into_bytes()),
        &env(),
        lookup,
        |_, _| {},
    );
    assert_eq!(outcome, Outcome::Deny(Reason::NoBroker));
    assert!(started.elapsed() < Duration::from_millis(500));
}

#[test]
fn a_stalled_candidate_sync_times_out_without_a_replayable_allow() {
    let setup = Setup::new();
    let (wrote, staged) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let read = setup.broker_with_sync(Some(Reply::allow()), move |stage, file, offset| {
        if stage == wire::ReceiptStage::Candidate {
            wrote.send(()).unwrap();
            paused.recv().unwrap();
        }
        crate::spool::persist_stage(stage, file, offset)
    });
    let args = setup.args.clone();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let out = run(
            &args,
            Cursor::new(input("echo staged-canary").into_bytes()),
            &env(),
        );
        done.send(out).unwrap();
    });
    staged.recv_timeout(Duration::from_secs(5)).unwrap();
    let candidate = fs::read_to_string(&setup.args.spool).unwrap();
    assert!(candidate.contains(crate::spool::ALLOW_RECEIVED));
    assert!(!candidate.contains("staged-canary"));
    assert!(
        candidate
            .lines()
            .all(|line| serde_json::from_str::<crate::spool::Record>(line).is_err())
    );
    let denied = result.recv_timeout(SPOOL_WRITE + Duration::from_millis(350));
    resume.send(()).unwrap();
    assert_eq!(denied.unwrap(), Outcome::Deny(Reason::RecordingFailed));
    read.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
    let spool = Spool::new(&setup.args.spool).unwrap();
    assert!(spool.drain(Instant::now() + SPOOL_WRITE).is_none_or(|b| {
        b.records
            .iter()
            .all(|r| r.r != crate::spool::ALLOW_RECEIVED)
    }));
    // A later healthy call can still publish and replay its own receipt.
    fs::remove_file(&setup.args.socket).unwrap();
    let _read = setup.broker(Some(Reply::allow()));
    assert_eq!(setup.run(&input("echo healthy"), &env()), Outcome::Allow);
    let rows = spool.drain(Instant::now() + SPOOL_WRITE).unwrap().records;
    assert_eq!(
        rows.iter()
            .filter(|r| r.r == crate::spool::ALLOW_RECEIVED)
            .count(),
        1
    );
}

#[test]
fn a_failed_activation_after_readiness_denies_and_leaves_no_delivery() {
    let setup = Setup::new();
    let (activated, attempted) = mpsc::channel();
    let read = setup.broker_with_sync(Some(Reply::allow()), move |stage, file, marker| {
        if stage == wire::ReceiptStage::Release {
            activated.send(()).unwrap();
            return Err(io::Error::other("fixture activation write failed"));
        }
        crate::spool::persist_stage(stage, file, marker)
    });
    assert_eq!(
        setup.run(&input("echo activation-error"), &env()),
        Outcome::Deny(Reason::RecordingFailed)
    );
    attempted.try_recv().unwrap();
    read.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
    let spool = Spool::new(&setup.args.spool).unwrap();
    assert!(spool.drain(Instant::now() + SPOOL_WRITE).is_none_or(|b| {
        b.records
            .iter()
            .all(|r| r.r != crate::spool::ALLOW_RECEIVED)
    }));
}

#[test]
fn a_stalled_activation_cannot_become_positive_when_the_writer_resumes() {
    use std::io::{Seek, SeekFrom};
    let setup = Setup::new();
    let (wrote, staged) = mpsc::channel();
    let (resume, paused) = mpsc::channel();
    let read = setup.broker_with_sync(Some(Reply::allow()), move |stage, file, marker| {
        if stage == wire::ReceiptStage::Release {
            file.seek(SeekFrom::Start(marker))?;
            file.write_all(b"?")?;
            wrote.send(()).unwrap();
            paused.recv().unwrap();
            return file.sync_data();
        }
        crate::spool::persist_stage(stage, file, marker)
    });
    let args = setup.args.clone();
    let (done, result) = mpsc::channel();
    thread::spawn(move || {
        let out = run(
            &args,
            Cursor::new(input("echo delayed-release").into_bytes()),
            &env(),
        );
        done.send(out).unwrap();
    });
    staged.recv_timeout(Duration::from_secs(5)).unwrap();
    let raw = fs::read_to_string(&setup.args.spool).unwrap();
    assert!(raw.starts_with('?'));
    let denied = result.recv_timeout(SPOOL_WRITE + Duration::from_millis(350));
    resume.send(()).unwrap();
    assert_eq!(denied.unwrap(), Outcome::Deny(Reason::RecordingFailed));
    read.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
    let spool = Spool::new(&setup.args.spool).unwrap();
    let records = spool.drain(Instant::now() + SPOOL_WRITE).unwrap().records;
    assert!(records.iter().any(|r| r.r == crate::spool::ALLOW_RELEASED));
    assert!(records.iter().all(|r| r.r != crate::spool::ALLOW_RECEIVED));
}

#[test]
fn a_disconnected_hook_cannot_turn_a_durable_release_into_a_delivery() {
    let setup = Setup::new();
    let read = setup.broker(Some(Reply::allow()));
    let mut socket = UnixStream::connect(&setup.args.socket).unwrap();
    let key = Key::new(AGENT).unwrap();
    wire::write_frame(
        &mut socket,
        &Request::Check {
            expected_revision: None,
            protocol: Num(PROTOCOL),
            request: key.clone(),
            agent: key.clone(),
            session: None,
            cwd: Text::new("/".to_owned()).unwrap(),
            command: Text::new("echo lost-observation".to_owned()).unwrap(),
        },
        SOCKET_FRAME,
    )
    .unwrap();
    let verdict = wire::read_frame(&mut socket, SOCKET_FRAME).unwrap();
    assert_eq!(wire::parse::<Reply>(&verdict).unwrap(), Reply::allow());
    let candidate = wire::read_frame(&mut socket, SOCKET_FRAME).unwrap();
    assert_eq!(
        wire::parse::<wire::ReceiptReady>(&candidate).unwrap().stage,
        wire::ReceiptStage::Candidate
    );
    wire::write_frame(
        &mut socket,
        &wire::HookReceipt {
            stage: wire::ReceiptStage::Candidate,
            request: key,
            decision: Choice::Allow,
        },
        SOCKET_FRAME,
    )
    .unwrap();
    let release = wire::read_frame(&mut socket, SOCKET_FRAME).unwrap();
    let release: wire::ReceiptReady = wire::parse(&release).unwrap();
    assert!(release.ready && release.stage == wire::ReceiptStage::Release);
    drop(socket);
    read.recv_timeout(Duration::from_secs(3)).unwrap().unwrap();
    let spool = Spool::new(&setup.args.spool).unwrap();
    let records = spool.drain(Instant::now() + SPOOL_WRITE).unwrap().records;
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].r, crate::spool::ALLOW_RELEASED);
    assert!(records[0].d.is_none());
}

#[test]
fn an_allow_verdict_allows_and_the_request_carries_the_call() {
    let setup = Setup::new();
    let read = setup.broker(Some(Reply::allow()));
    assert_eq!(setup.run(&input("git status"), &env()), Outcome::Allow);
    let Ok(Request::Check {
        request,
        protocol,
        agent,
        session,
        cwd,
        command,
        expected_revision: None,
    }) = read.recv().unwrap()
    else {
        panic!("not a check");
    };
    assert_eq!(request.as_str().len(), 32);
    assert_eq!(protocol, Num(PROTOCOL));
    assert_eq!(agent, Key::new(AGENT).unwrap());
    assert_eq!(session, Key::new(SESSION));
    assert_eq!((cwd.as_str(), command.as_str()), ("/srv/app", "git status"));
    assert!(setup.spooled()[0].contains(crate::spool::ALLOW_RECEIVED));
}

#[test]
fn an_unset_session_is_sent_as_null() {
    let setup = Setup::new();
    let read = setup.broker(Some(Reply::allow()));
    let env = Env {
        session: Session::Unset,
        ..env()
    };
    assert_eq!(setup.run(&input("ls"), &env), Outcome::Allow);
    assert!(matches!(
        read.recv().unwrap(),
        Ok(Request::Check { session: None, .. })
    ));
}

#[test]
fn a_received_denial_retains_its_actual_reason_without_storing_the_command() {
    let command = "echo deny-replay-canary";
    for reason in [
        Reason::DeniedByUser,
        Reason::PolicyUnavailable,
        Reason::CheckFailed,
    ] {
        let setup = Setup::new();
        let read = setup.broker(Some(Reply::deny(reason)));
        assert_eq!(setup.run(&input(command), &env()), Outcome::Deny(reason));
        let Ok(Request::Check { request, .. }) = read.recv().unwrap() else {
            panic!("missing check")
        };
        let records = setup.spooled();
        assert_eq!(records.len(), 1);
        let record: crate::spool::Record = serde_json::from_str(&records[0]).unwrap();
        assert_eq!(record.r, reason.id());
        assert_eq!(record.q, Some(request));
        assert_eq!(record.d, Some(crate::spool::digest(command)));
        assert!(!records[0].contains(command));
    }
}

#[test]
fn the_broker_overflow_writer_owns_its_fallback_without_a_second_hook_write() {
    let setup = Setup::new();
    let _read = setup.broker(Some(Reply::spooled_deny(Reason::CheckFailed)));
    assert_eq!(
        setup.run(&input("echo overflow-receipt"), &env()),
        Outcome::Deny(Reason::CheckFailed)
    );
    assert!(setup.spooled().is_empty());
}

#[test]
fn broker_full_is_spooled() {
    let setup = Setup::new();
    let _read = setup.broker(Some(Reply::deny(Reason::BrokerFull)));
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::BrokerFull)
    );
    assert_eq!(setup.spooled().len(), 1);
}

#[test]
fn replies_that_do_not_say_allow_deny() {
    let odd = [
        Reply::Verdict {
            revision: None,
            broker_spooling: false,
            decision: Choice::Allow,
            reason: Text::new("check-failed".to_owned()).unwrap(),
        },
        Reply::Verdict {
            revision: None,
            broker_spooling: false,
            decision: Choice::Deny,
            reason: Text::new("made-up".to_owned()).unwrap(),
        },
        // A reason only the check gives.
        Reply::deny(Reason::NoBroker),
    ];
    for reply in odd {
        let setup = Setup::new();
        let _read = setup.broker(Some(reply.clone()));
        assert_eq!(
            setup.run(&input("ls"), &env()),
            Outcome::Deny(Reason::NoVerdict),
            "{reply:?}"
        );
    }
    let setup = Setup::new();
    let _read = setup.broker(None);
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::NoVerdict)
    );
    assert_eq!(setup.spooled().len(), 1);
}

#[test]
fn a_silent_broker_denies_at_the_total_deadline() {
    let setup = Setup::new();
    let _listener = sys::with_umask(0o177, || UnixListener::bind(&setup.args.socket)).unwrap();
    let request = Request::Probe {
        protocol: Num(PROTOCOL),
        agent: Key::new(AGENT).unwrap(),
        session: None,
        expected_revision: None,
    };
    let start = Instant::now();
    let outcome = ask(
        &setup.args.socket,
        &request,
        start + CONNECT,
        start + Duration::from_millis(300),
        lookup,
        &mut SpoolBudget::default(),
    );
    assert_eq!(outcome, Err(Reason::NoVerdict));
    assert!(start.elapsed() >= Duration::from_millis(300));
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn unsafe_folders_and_sockets_are_refused_before_connecting() {
    let setup = Setup::new();
    let folder = setup.args.socket.parent().unwrap();
    let _listener = sys::with_umask(0o177, || UnixListener::bind(&setup.args.socket)).unwrap();
    fs::set_permissions(&setup.args.socket, fs::Permissions::from_mode(0o666)).unwrap();
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::WrongSocketOwner)
    );
    fs::set_permissions(&setup.args.socket, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(folder, fs::Permissions::from_mode(0o750)).unwrap();
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::FolderUnsafe)
    );
    fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(&setup.args.socket).unwrap();
    fs::write(&setup.args.socket, b"").unwrap();
    fs::set_permissions(&setup.args.socket, fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::WrongSocketOwner)
    );
    fs::remove_file(&setup.args.socket).unwrap();
    fs::remove_dir(folder).unwrap();
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::NoBroker)
    );
    let relative = Args {
        revision: None,
        socket: "guard/00-11.sock".into(),
        ..setup.args.clone()
    };
    assert_eq!(
        run(&relative, Cursor::new(input("ls").into_bytes()), &env()),
        Outcome::Deny(Reason::FolderUnsafe)
    );
}

#[test]
fn a_socket_nobody_listens_on_is_broker_gone() {
    let setup = Setup::new();
    drop(sys::with_umask(0o177, || UnixListener::bind(&setup.args.socket)).unwrap());
    assert_eq!(
        setup.run(&input("ls"), &env()),
        Outcome::Deny(Reason::BrokerGone)
    );
}

#[test]
fn bad_input_and_environment_deny_before_any_connection() {
    let setup = Setup::new();
    let cases = [
        ("not json".to_owned(), env(), Reason::BadInput),
        (r#"{"cwd":"/"}"#.to_owned(), env(), Reason::BadInput),
        (
            r#"{"cwd":"/","tool_input":{"command":"a"},"cwd":"/x"}"#.to_owned(),
            env(),
            Reason::BadInput,
        ),
        (input(&"x".repeat(MAX_COMMAND + 1)), env(), Reason::TooLong),
        (
            input("ls").replace("/srv/app", &"d".repeat(MAX_CWD + 1)),
            env(),
            Reason::TooLong,
        ),
        (input("ls"), Env::default(), Reason::NoAgent),
        (
            input("ls"),
            Env {
                agent: Some(AGENT.to_uppercase()),
                ..env()
            },
            Reason::NoAgent,
        ),
        (
            input("ls"),
            Env {
                session: Session::Set("abc".to_owned()),
                ..env()
            },
            Reason::BadSession,
        ),
        (
            input("ls"),
            Env {
                session: Session::NotText,
                ..env()
            },
            Reason::BadSession,
        ),
    ];
    for (text, env, reason) in cases {
        assert_eq!(setup.run(&text, &env), Outcome::Deny(reason), "{reason:?}");
    }
    assert_eq!(setup.spooled().len(), 9);
}

#[test]
fn input_past_one_mib_is_bad_input() {
    let setup = Setup::new();
    let padding = " ".repeat(MAX_INPUT);
    assert_eq!(
        setup.run(&format!("{}{padding}", input("ls")), &env()),
        Outcome::Deny(Reason::BadInput)
    );
}

#[test]
fn input_that_never_ends_denies_at_the_deadline() {
    struct Endless;
    impl Read for Endless {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            thread::park();
            Ok(0)
        }
    }
    let start = Instant::now();
    assert_eq!(
        read_input(Endless, start + Duration::from_millis(200)),
        None
    );
    assert!(start.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_probe_sends_no_command_and_is_never_spooled() {
    let setup = Setup::new();
    let args = Args {
        probe: true,
        ..setup.args.clone()
    };
    assert_eq!(
        run(&args, Cursor::new(Vec::new()), &env()),
        Outcome::Deny(Reason::NoBroker)
    );
    assert!(setup.spooled().is_empty());
    let read = setup.broker(Some(Reply::allow()));
    assert_eq!(run(&args, Cursor::new(Vec::new()), &env()), Outcome::Allow);
    assert!(matches!(read.recv().unwrap(), Ok(Request::Probe { .. })));
    drop(setup.dir);
}

#[test]
fn a_revision_recheck_probe_verifies_revision_and_spools_denials() {
    let allow_setup = Setup::new();
    let allow_args = Args {
        probe: true,
        revision: Some(Num(3)),
        ..allow_setup.args.clone()
    };
    let read = allow_setup.broker(Some(Reply::allow().at_revision(Some(Num(3)))));
    assert_eq!(
        run(
            &allow_args,
            Cursor::new(input("git status").into_bytes()),
            &env()
        ),
        Outcome::AllowAt(3)
    );
    assert!(matches!(
        read.recv().unwrap(),
        Ok(Request::Probe {
            expected_revision: Some(Num(3)),
            ..
        })
    ));
    drop(allow_setup.dir);

    let deny_setup = Setup::new();
    let deny_args = Args {
        probe: true,
        revision: Some(Num(3)),
        ..deny_setup.args.clone()
    };
    let _read = deny_setup.broker(Some(Reply::deny(Reason::PolicyChanged)));
    assert_eq!(
        run(
            &deny_args,
            Cursor::new(input("git status").into_bytes()),
            &env()
        ),
        Outcome::Deny(Reason::PolicyChanged)
    );
    assert_eq!(deny_setup.spooled().len(), 1);
    drop(deny_setup.dir);
}
