// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use tauminus_domain::hold::{Profile, WINDOW};

use super::super::place::{self, boot};
use super::super::testing::{User, size};
use super::*;
use crate::testdir::TestDir;

const DEVICE: [u8; 16] = [7; 16];

fn record() -> Record {
    Record {
        holder: 1,
        pid: Some(2),
        holder_start: None,
        pid_start: None,
        started: 3,
        boot: boot(),
        version: "0.0.7".into(),
        full_access: false,
        exit: None,
        stopped: false,
        fault: None,
        lost: None,
    }
}

fn holder(dir: &TestDir) -> Holder {
    let id = HeldId::from_bytes([1; 16]);
    let secret = Secret::from_bytes([2; 32]);
    Holder {
        session: id,
        keys: (secret.key(Role::Watch), secret.key(Role::Control)),
        record: record(),
        note: Vec::new(),
        place: place::claim(&dir.path().join("hold"), id).unwrap(),
        signals: Signals::new().unwrap(),
        clients: Vec::new(),
        controller: None,
        output: Output::new(size(80, 24), Profile::default(), 1024),
        more: false,
        input: Input::default(),
        size: None,
        program: Program::Ended(Exit {
            code: Some(0),
            signal: None,
            offset: 0,
            at: 0,
        }),
        deadline: None,
        waits: Waits::default(),
        core: 0,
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
}

fn client(since: Instant, stage: Stage) -> (Client, UnixStream) {
    let (stream, other) = UnixStream::pair().unwrap();
    stream.set_nonblocking(true).unwrap();
    let client = Client {
        stream,
        since,
        stage,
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
    };
    (client, other)
}

#[test]
fn an_end_nobody_saw_is_kept_for_a_week_and_its_record_longer() {
    let dir = TestDir::new();
    let mut holder = holder(&dir);
    let start = Instant::now();
    holder.deadline = Some(start + holder.waits.keep);
    let week = Duration::from_hours(7 * 24);
    holder.time(start + Duration::from_secs(7 * 24 * 60 * 60 - 1));
    assert_eq!(holder.done, None);
    holder.time(start + week);
    assert_eq!(holder.done, Some(Done::Unread));
}

#[test]
fn whoever_does_not_prove_itself_goes_after_ten_seconds() {
    let dir = TestDir::new();
    let mut holder = holder(&dir);
    let start = Instant::now();
    let met = Stage::Met {
        client: Nonce::default(),
        holder: Nonce::default(),
    };
    let stages = [Stage::New, met, Stage::Proven(Role::Watch)];
    let (clients, _others): (Vec<_>, Vec<_>) =
        stages.into_iter().map(|stage| client(start, stage)).unzip();
    holder.clients = clients;
    holder.time(start + Duration::from_millis(9999));
    assert_eq!(holder.clients.len(), 3);
    holder.time(start + GREETING);
    assert_eq!(holder.clients.len(), 1);
    assert!(holder.clients[0].role().is_some());
}

#[test]
fn a_client_that_asks_and_does_not_read_is_dropped() {
    let (mut client, _other) = client(Instant::now(), Stage::Proven(Role::Watch));
    for _ in 0..OWED {
        client.owe(Frame::Control(Control::Yours));
    }
    assert!(!client.gone);
    client.owe(Frame::Control(Control::Yours));
    assert!(client.gone);
    assert_eq!(client.owed.len(), OWED);
}

#[test]
fn a_device_queues_only_so_much_and_takes_nothing_from_another() {
    let mut input = Input::default();
    let bytes = vec![b'x'; 64 * 1024 - input_cost(0)];
    let fit = INPUT_QUEUE / (64 * 1024);
    for number in 1..=fit as u64 {
        assert!(input.push(DEVICE, number, bytes.clone()));
    }
    let next = fit as u64 + 1;
    assert!(!input.push(DEVICE, next, b"y".to_vec()));
    assert!(!input.push(DEVICE, next, Vec::new()), "an empty one counts");
    assert!(input.push([8; 16], 1, b"y".to_vec()));
    // Sent again after a lost connection: taken, and not queued twice.
    assert!(input.push(DEVICE, 1, bytes));
    assert_eq!(input.queue.len(), fit + 1);
    input.clear();
    assert!(input.push(DEVICE, next, b"y".to_vec()));
}

/// What a holder writes down for the next release, with something in all of
/// its parts. `full_screen`: a program shows its own screen over the shell's.
fn written_down(full_screen: bool) -> Vec<u8> {
    let mut output = Output::new(size(20, 8), Profile::default(), 1024 * 1024);
    let mut push = |text: &str| {
        output.push(text.as_bytes());
        while output.step().0 {}
    };
    push("\x1b]2;the title\x07\x1b[?2004h");
    for n in 1..=300 {
        push(&format!("\x1b[3{}mrow {n}\x1b[m \u{4e2d}\r\n", n % 8));
    }
    // It stops inside a sequence.
    push("$ ");
    if full_screen {
        push("\x1b[?1049h\x1b[HFILE");
    }
    push("\x1b[3");
    // The program took a part of one input, and was not told something yet.
    let mut input = Input::default();
    assert!(input.push(DEVICE, 4, b"half".to_vec()));
    let (device, number, bytes) = input.queue.pop_front().unwrap();
    (input.current, input.at, input.number) = (bytes, 2, Some((device, number)));
    input.replies = "\x1b[0n".into();
    assert!(input.push(DEVICE, 5, b"first".to_vec()));
    assert!(input.push(DEVICE, 6, b"second".to_vec()));
    let core = Core::new(
        &Session {
            id: HeldId::from_bytes([1; 16]),
            folder: "/home/someone/.tauminus/hold".into(),
            keys: (Secret::from_bytes([3; 32]), Secret::from_bytes([4; 32])),
            note: b"a note".to_vec(),
            size: output.size(),
            controller: Some(DEVICE),
            done: vec![(DEVICE, 3)],
        },
        Record {
            boot: "a start".into(),
            ..record()
        },
        (2, 0),
        (output.end(), output.history()),
    );
    let mut parts = Parts::default();
    parts.put_json("core", &core).unwrap();
    let state = State {
        needs: Vec::new(),
        output: output.save(&mut parts).unwrap(),
        input: input.save(&mut parts),
        size: Some((30, 9)),
    };
    parts.put_json("state", &state).unwrap();
    parts.encode()
}

/// Checks that this release can go on from `whole`.
fn goes_on(whole: &[u8], full_screen: bool) {
    try_load(whole).unwrap();
    let mut parts = Parts::decode(whole).unwrap();
    let core: Core = parts.json("core").unwrap();
    let session = core.session().unwrap();
    assert_eq!(session.id, HeldId::from_bytes([1; 16]));
    assert_eq!(
        session.folder.to_str(),
        Some("/home/someone/.tauminus/hold")
    );
    assert_eq!(session.keys.1.as_bytes(), &[4; 32]);
    assert_eq!(session.note, b"a note");
    assert_eq!(session.controller, Some(DEVICE));
    assert_eq!(session.done, [(DEVICE, 3)]);
    assert_eq!((core.record.version.as_str(), core.program), ("0.0.7", 2));

    let (mut output, input, wanted) = read_parts(parts, core.history).unwrap();
    assert_eq!(wanted, Some(size(30, 9)));
    let sender = input.sender(DEVICE).unwrap();
    assert_eq!((sender.taken, sender.done), (6, 0));
    assert_eq!(sender.queued, "halffirstsecond".len() + 3 * input_cost(0));
    assert_eq!((&input.current[..], input.at), (b"half".as_slice(), 2));
    assert_eq!(input.number, Some((DEVICE, 4)));
    assert_eq!(input.replies, "\x1b[0n");
    let queued: Vec<&[u8]> = input.queue.iter().map(|(.., bytes)| &bytes[..]).collect();
    assert_eq!(queued, [b"first".as_slice(), b"second"]);

    // The sequence it stopped in goes on, and a new view sees all of it.
    output.push(b"1mred");
    if full_screen {
        output.push(b"\x1b[?1049l\x1b[31mred");
    }
    while output.step().0 {}
    let now = Instant::now();
    let mut view = View::new(None, WINDOW, false, now);
    let mut user = User(super::super::testing::blank(20, 8));
    while let Some(sent) = view.next(&output, now) {
        if let Sent::Frame(
            Frame::History { bytes, .. }
            | Frame::Snapshot { bytes, .. }
            | Frame::Data { bytes, .. },
        ) = sent
        {
            user.write(bytes);
        }
        view.acknowledge(u64::MAX, u64::MAX, now);
    }
    // This lets the last letter go, which waited for a mark to join it.
    let (.., modes) = user.screen();
    assert!(modes.contains("2004"), "{modes:?}");
    let lines = user.lines();
    for (n, line) in lines[..300].iter().enumerate() {
        assert!(line.contains(&format!("row {}", n + 1)), "{line}");
        assert!(line.contains('\u{4e2d}'), "{line}");
    }
    let last = &lines[300];
    assert!(last.contains("$ ") && last.ends_with("red"), "{last}");
    assert!(
        !last.contains("1mred") && !last.contains("redred"),
        "{last}"
    );
}

/// A terminal that was started by a release that is long gone goes on in this
/// one. The file was written by 0.0.7 and is never written again: when this
/// fails, users lose their screens in an update. A release that writes
/// something new gets a file of its own beside it.
#[test]
fn what_0_0_7_wrote_down_can_be_read() {
    let shell = include_bytes!("../../../tests/fixtures/session-0.0.7.state");
    goes_on(shell, false);
    let full = include_bytes!("../../../tests/fixtures/full-screen-0.0.7.state");
    goes_on(full, true);
}

#[test]
fn what_this_release_writes_down_can_be_read() {
    let full = written_down(true);
    goes_on(&full, true);
    let whole = written_down(false);
    goes_on(&whole, false);
    if let Some(folder) = std::env::var_os("TAUMINUS_WRITE_STATE") {
        let folder = std::path::Path::new(&folder);
        std::fs::write(folder.join("session-0.0.7.state"), &whole).unwrap();
        std::fs::write(folder.join("full-screen-0.0.7.state"), &full).unwrap();
    }
    // Something a later release needs understood is not passed over.
    let mut parts = Parts::decode(&whole).unwrap();
    let mut state: serde_json::Value = parts.json("state").unwrap();
    state["needs"] = serde_json::json!(["something new"]);
    parts.put_json("state", &state).unwrap();
    assert!(try_load(&parts.encode()).is_err());
    // What it only adds is.
    let mut parts = Parts::decode(&whole).unwrap();
    let mut state: serde_json::Value = parts.json("state").unwrap();
    state["added"] = serde_json::json!(1);
    parts.put_json("state", &state).unwrap();
    parts.put("added", vec![1]);
    goes_on(&parts.encode(), false);
}
