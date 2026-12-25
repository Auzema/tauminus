// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::TerminalSize;

fn size(cols: u16, rows: u16) -> TerminalSize {
    TerminalSize::new(cols, rows).unwrap()
}

fn profile() -> Profile {
    Profile {
        primary: vec![62, 22],
        secondary: vec![0, 276, 0],
        version: "xterm.js(6.0.0)".into(),
        foreground: Some(Rgb(1, 2, 3)),
        background: Some(Rgb(4, 5, 6)),
        cursor: None,
        palette: (0..=255).map(|n| Rgb(n, 0, 255 - n)).collect(),
        modes: vec![1, 2004, 65_535],
        cell: Some((9, 18)),
    }
}

#[expect(clippy::too_many_lines, reason = "one sample of every frame type")]
fn frames() -> Vec<Frame> {
    let session = HeldId::from_bytes([0xab; 16]);
    vec![
        Frame::Hello(Hello {
            versions: VERSIONS,
            features: vec![feature::UPGRADE.into()],
            nonce: [5; 32],
        }),
        Frame::Proof {
            role: Role::Control,
            mac: [6; 32],
        },
        Frame::InfoRequest,
        Frame::Info(Info {
            session,
            state: SessionState::Exited,
            holder: "0.0.7".into(),
            details: None,
        }),
        Frame::Info(Info {
            session,
            state: SessionState::Running,
            holder: "0.0.7".into(),
            details: Some(Details {
                pid: 42,
                size: size(200, 50),
                started: 1_700_000_000_000,
                full_access: true,
                offset: 1 << 40,
                note: vec![7; Launch::MAX_NOTE],
            }),
        }),
        Frame::Attach(Attach {
            client: [9; 16],
            control: true,
            size: Some(size(80, 24)),
            resume: Some(77),
            window: WINDOW,
            all: true,
            screen_first: true,
            shared: true,
            profile: Some(profile()),
        }),
        Frame::Attached(Attached {
            resume: Resume::CatchUp,
            control: true,
            size: size(80, 24),
            pid: 42,
            input: 3,
            failure: Some(StartFailure::Folder),
        }),
        Frame::History {
            last: true,
            skipped: 12,
            bytes: b"line\r\n".to_vec(),
        },
        Frame::Snapshot {
            last: false,
            restart: true,
            offset: 99,
            size: size(80, 24),
            bytes: vec![b'x'; MAX_CHUNK],
        },
        Frame::Data {
            offset: u64::MAX,
            bytes: (0..=255).collect(),
        },
        Frame::Resized {
            offset: 7,
            size: size(1, 2000),
        },
        Frame::Ack { offset: 7, bulk: 8 },
        Frame::Input {
            seq: 1,
            bytes: vec![0; MAX_CHUNK],
        },
        Frame::InputAck { seq: 1 },
        Frame::Resize(size(100, 30)),
        Frame::Control(Control::Take),
        Frame::Control(Control::Release),
        Frame::Control(Control::Yours),
        Frame::Control(Control::NotYours),
        Frame::Profile(profile()),
        Frame::Signal(Signal::HangUp),
        Frame::Signal(Signal::Interrupt),
        Frame::Signal(Signal::Terminate),
        Frame::Signal(Signal::Kill),
        Frame::Exit(Exit {
            code: Some(-1),
            signal: None,
            offset: 5,
            at: 6,
        }),
        Frame::Exit(Exit {
            code: None,
            signal: Some(9),
            offset: 5,
            at: 6,
        }),
        Frame::ExitAck,
        Frame::Kill,
        Frame::GoAway {
            retry: true,
            input: 4,
        },
        Frame::Upgrade(Upgrade {
            version: "0.0.8".into(),
            sha256: [1; 32],
        }),
        Frame::UpgradeFailed("the file is missing".into()),
    ]
}

/// What a holder of the first release sends and understands. One may still run
/// when this fails, so a change here strands it: add a field or a type instead.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one sample of every frame that matters"
)]
fn the_first_release_is_still_understood() {
    let session = HeldId::from_bytes([0xab; 16]);
    let frames = [
        (
            Frame::Hello(Hello {
                versions: (1, 1),
                features: vec!["upgrade".into()],
                nonce: [5; 32],
            }),
            "010000003f010000000200010200000002000103000000200505050505050505050505050505050505050505050505050505050505050505040000000775706772616465",
        ),
        (
            Frame::Proof {
                role: Role::Control,
                mac: [6; 32],
            },
            "0200000021020606060606060606060606060606060606060606060606060606060606060606",
        ),
        (
            Frame::Info(Info {
                session,
                state: SessionState::Running,
                holder: "0.0.7".into(),
                details: Some(Details {
                    pid: 42,
                    size: size(200, 50),
                    started: 1_700_000_000_000,
                    full_access: true,
                    offset: 1 << 40,
                    note: b"{}".to_vec(),
                }),
            }),
            "030000005e0100000010abababababababababababababababab0200000001010300000005302e302e3704000000040000002a050000000400c8003206000000080000018bcfe5680007000000010109000000027b7d08000000080000010000000000",
        ),
        (
            Frame::Attach(Attach {
                client: [9; 16],
                control: true,
                size: Some(size(80, 24)),
                resume: Some(77),
                window: 65_536,
                all: true,
                screen_first: true,
                shared: true,
                profile: Some(Profile {
                    primary: vec![1, 2],
                    palette: vec![Rgb(1, 2, 3)],
                    modes: vec![2004],
                    cell: Some((9, 18)),
                    ..Profile::default()
                }),
            }),
            "040000007c0100000010090909090909090909090909090909090200000001010500000004000100000600000001010800000001010900000001010300000004005000180400000008000000000000004d070000002b010000000400010002020000000003000000000700000003010203080000000207d4090000000400090012",
        ),
        (
            Frame::Attached(Attached {
                resume: Resume::CatchUp,
                control: true,
                size: size(80, 24),
                pid: 42,
                input: 3,
                failure: Some(StartFailure::Folder),
            }),
            "050000003101000000010102000000010103000000040050001804000000040000002a05000000080000000000000003060000000103",
        ),
        (
            Frame::Input {
                seq: 1,
                bytes: b"ls\r".to_vec(),
            },
            "0b0000000b00000000000000016c730d",
        ),
        (
            Frame::Exit(Exit {
                code: Some(-1),
                signal: Some(9),
                offset: 5,
                at: 6,
            }),
            "110000002c0100000004ffffffff0200000004000000090300000008000000000000000504000000080000000000000006",
        ),
        (Frame::InfoRequest, "0300000000"),
        (
            Frame::History {
                last: true,
                skipped: 3,
                bytes: b"a\r\n".to_vec(),
            },
            "060000000c010000000000000003610d0a",
        ),
        (
            Frame::Snapshot {
                last: true,
                restart: true,
                offset: 9,
                size: size(80, 24),
                bytes: b"b".to_vec(),
            },
            "070000000e0300000000000000090050001862",
        ),
        (
            Frame::Data {
                offset: 9,
                bytes: b"c".to_vec(),
            },
            "0800000009000000000000000963",
        ),
        (
            Frame::Resized {
                offset: 9,
                size: size(100, 30),
            },
            "090000000c00000000000000090064001e",
        ),
        (
            Frame::Ack { offset: 9, bulk: 7 },
            "0a0000001000000000000000090000000000000007",
        ),
        (Frame::InputAck { seq: 1 }, "0c000000080000000000000001"),
        (Frame::Resize(size(100, 30)), "0d000000040064001e"),
        (Frame::Control(Control::Take), "0e0000000101"),
        (Frame::Control(Control::NotYours), "0e0000000104"),
        (
            Frame::Profile(Profile::default()),
            "0f0000001901000000000200000000030000000007000000000800000000",
        ),
        (Frame::Signal(Signal::Terminate), "10000000010f"),
        (
            Frame::GoAway {
                retry: true,
                input: 4,
            },
            "140000001301000000010102000000080000000000000004",
        ),
        (Frame::ExitAck, "1200000000"),
        (Frame::Kill, "1300000000"),
        (
            Frame::Upgrade(Upgrade {
                version: "0.0.8".into(),
                sha256: [1; 32],
            }),
            "150000002f0100000005302e302e3802000000200101010101010101010101010101010101010101010101010101010101010101",
        ),
        (
            Frame::UpgradeFailed("missing".into()),
            "160000000c01000000076d697373696e67",
        ),
    ];
    for (frame, bytes) in frames {
        let sent = data_encoding::HEXLOWER.encode(&frame.encode());
        assert_eq!(sent, bytes, "{frame:?}");
        let mut decoder = Decoder::default();
        decoder.push(&data_encoding::HEXLOWER.decode(bytes.as_bytes()).unwrap());
        assert_eq!(decoder.next_frame(), Ok(Some(frame)));
    }
}

/// As above, for the secret of a session and what proves that a side has it.
#[test]
fn the_proofs_of_the_first_release_still_hold() {
    let secret = Secret::from_bytes([4; 32]).of_session(HeldId::from_bytes([0xab; 16]));
    let greeting = Greeting {
        session: HeldId::from_bytes([0xab; 16]),
        client: [2; 32],
        holder: [3; 32],
        process: 4,
    };
    let proof = |side, role| {
        let proof = secret.key(role).proof(side, role, &greeting);
        data_encoding::HEXLOWER.encode(&proof)
    };
    assert_eq!(
        proof(Side::Client, Role::Control),
        "b1b24294e97c491012fa2a5b7a2ca08b4498a8e41638f25a0a06225b83541a66"
    );
    assert_eq!(
        proof(Side::Holder, Role::Control),
        "3b8a97edbffbdf6dc0443cc917f61d168b15cd720e47c4fd749b21d607117139"
    );
    assert_eq!(
        proof(Side::Client, Role::Watch),
        "584221440138f0ce38ddc7142e8ac527bff05c3efa9a1e55c4336174f5d9f4d2"
    );
}

/// A small repeatable generator, so a failure names its seed.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, end: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(end).unwrap()).unwrap()
    }
}

#[test]
fn frames_survive_any_cut_of_the_stream() {
    let sent = frames();
    let stream: Vec<u8> = sent.iter().flat_map(Frame::encode).collect();
    for seed in 1..40 {
        let mut random = Random(seed);
        let mut decoder = Decoder::default();
        let mut received = Vec::new();
        let mut rest = &stream[..];
        while !rest.is_empty() {
            let max = [1, 7, 4096, 200_000][random.below(4)];
            let (now, later) = rest.split_at(random.below(max).max(1).min(rest.len()));
            // Byte by byte only through a part, or the test takes minutes.
            decoder.push(now);
            rest = later;
            while let Some(frame) = decoder.next_frame().unwrap() {
                received.push(frame);
            }
        }
        assert_eq!(received, sent, "seed {seed}");
    }
}

#[test]
fn unknown_types_and_fields_are_skipped() {
    let mut stream = vec![200, 0, 0, 0, 3, 1, 2, 3];
    // INFO with a field a newer holder added.
    let mut info = Frame::Info(Info {
        session: HeldId::from_bytes([1; 16]),
        state: SessionState::Running,
        holder: "9.9.9".into(),
        details: None,
    })
    .encode();
    info.extend_from_slice(&[250, 0, 0, 0, 1, 7]);
    let len = u32::try_from(info.len() - 5).unwrap().to_be_bytes();
    info[1..5].copy_from_slice(&len);
    stream.extend_from_slice(&info);
    let mut decoder = Decoder::default();
    decoder.push(&stream);
    assert!(matches!(
        decoder.next_frame().unwrap(),
        Some(Frame::Info(Info { holder, .. })) if holder == "9.9.9"
    ));
    assert_eq!(decoder.next_frame().unwrap(), None);
}

#[test]
fn a_long_frame_is_refused_before_its_payload_arrives() {
    for (kind, len) in [
        (8, MAX_PAYLOAD + 1),
        (10, 513),
        (1, 9000),
        // The first type that is free, which a newer release may use.
        (23, MAX_PAYLOAD + 1),
        (99, MAX_PAYLOAD + 1),
    ] {
        let mut decoder = Decoder::default();
        let mut head = vec![kind];
        head.extend_from_slice(&u32::try_from(len).unwrap().to_be_bytes());
        decoder.push(&head);
        assert_eq!(decoder.next_frame(), Err(FrameError::TooLong { kind, len }));
    }
}

#[test]
fn mangled_bytes_never_panic_and_never_grow_the_buffer() {
    let stream: Vec<u8> = frames()
        .iter()
        .filter(|frame| !matches!(frame, Frame::Input { .. } | Frame::Snapshot { .. }))
        .flat_map(Frame::encode)
        .collect();
    for seed in 1..20_000 {
        let mut random = Random(seed);
        let mut bytes = stream.clone();
        for _ in 0..=random.below(8) {
            let at = random.below(bytes.len());
            match random.below(3) {
                0 => bytes[at] = random.next().to_be_bytes()[0],
                1 => {
                    bytes.remove(at);
                }
                _ => bytes.insert(at, random.next().to_be_bytes()[0]),
            }
        }
        let mut decoder = Decoder::default();
        decoder.push(&bytes);
        while let Ok(Some(frame)) = decoder.next_frame() {
            // Whatever is accepted can be sent on.
            let mut again = Decoder::default();
            again.push(&frame.encode());
            assert_eq!(again.next_frame().unwrap(), Some(frame), "seed {seed}");
        }
        let _ = Launch::decode(&bytes);
        let _ = Launched::decode(&bytes);
    }
}

#[test]
fn a_launch_round_trips_with_bytes_that_are_not_text() {
    let launch = Launch {
        session: HeldId::from_bytes([3; 16]),
        secret: Secret::from_bytes([4; 32]),
        argv: vec![b"/bin/zsh".to_vec(), b"-l".to_vec(), vec![0xff, b'=']],
        arg0: Some(b"-zsh".to_vec()),
        cwd: b"/tmp/\xfe".to_vec(),
        account: false,
        env: vec![
            (b"A".to_vec(), b"b=c".to_vec()),
            (b"EMPTY".to_vec(), Vec::new()),
        ],
        size: size(120, 40),
        folder: Vec::new(),
        profile: profile(),
        full_access: true,
        history: 77,
        note: vec![0, 0xff],
    };
    let bytes = launch.encode();
    let len = u32::from_be_bytes(bytes[..4].try_into().unwrap());
    assert_eq!(usize::try_from(len).unwrap(), bytes.len() - 4);
    let read = Launch::decode(&bytes[4..]).unwrap();
    assert_eq!(read.secret.as_bytes(), launch.secret.as_bytes());
    assert_eq!(format!("{read:?}"), format!("{launch:?}"));

    let nul = Launch {
        argv: vec![b"/bin/true\0/bin/false".to_vec()],
        ..launch.clone()
    };
    assert!(Launch::decode(&nul.encode()[4..]).is_err());
    // Only an account has a shell and a folder to fall back to.
    let empty = Launch {
        argv: Vec::new(),
        cwd: Vec::new(),
        ..launch.clone()
    };
    assert!(Launch::decode(&empty.encode()[4..]).is_err());
    let account = Launch {
        account: true,
        ..empty
    };
    let read = Launch::decode(&account.encode()[4..]).unwrap();
    assert!(read.account && read.argv.is_empty() && read.cwd.is_empty());
    let nameless = Launch {
        argv: vec![Vec::new()],
        ..account
    };
    assert!(Launch::decode(&nameless.encode()[4..]).is_err());
}

#[test]
fn a_profile_cannot_carry_bytes_into_a_reply() {
    for version in ["x\u{1b}[c", "a;b", "é", "a\nb"] {
        let profile = Profile {
            version: version.into(),
            ..Profile::default()
        };
        assert!(Profile::decode(&profile.encode()).is_err(), "{version:?}");
    }
    assert!(profile().encode().len() <= Profile::MAX);
}

#[test]
fn launched_answers_round_trip() {
    for answer in [
        Launched::Ready {
            pid: 7,
            socket: b"/h/\xff.sock".to_vec(),
        },
        Launched::Refused("too many sessions".into()),
    ] {
        assert_eq!(Launched::decode(&answer.encode()[4..]), Ok(answer));
    }
}

#[test]
fn an_id_has_one_spelling() {
    let id = HeldId::from_bytes([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 255]);
    let text = id.to_string();
    assert_eq!(text, "000102030405060708090a0b0c0d0eff");
    assert_eq!(text.parse(), Ok(id));
    for bad in [
        "",
        "00",
        &text.to_uppercase(),
        &format!("{text}0"),
        "../../../../../etc/passwd/etc/pw",
    ] {
        assert_eq!(bad.parse::<HeldId>(), Err(Malformed), "{bad}");
    }
}

#[test]
fn machines_from_one_image_have_other_folders() {
    let id = |ids: [&str; 3]| machine_id(ids.map(|id| id.as_bytes().to_vec()));
    assert_eq!(id(["abc\n", "def", "host"]), b"abc\n");
    for empty in ["", "\n", "uninitialized\n"] {
        assert_eq!(id([empty, "def\n", "host"]), b"def\n");
        assert_eq!(id([empty, empty, "host\n"]), b"host\n");
        assert_eq!(id([empty, "", ""]), b"");
    }
    assert_eq!(machine_id([]), b"");
}

#[test]
fn a_model_counts_the_rows_a_terminal_keeps_by_default() {
    use crate::settings::{BUILTIN, DefaultValue};
    let rows = BUILTIN.iter().find(|one| one.id == "terminal.scrollback");
    let rows = rows.map(|one| &one.default);
    assert!(
        matches!(rows, Some(DefaultValue::Int(rows)) if usize::try_from(*rows) == Ok(SCROLLBACK)),
        "{rows:?}"
    );
}

#[test]
fn the_ring_outlasts_a_full_window_and_two_reads() {
    // A client that keeps up is never sent a snapshot because of its window.
    assert!(RING >= usize::try_from(WINDOW).unwrap() + 2 * MAX_PAYLOAD);
}
