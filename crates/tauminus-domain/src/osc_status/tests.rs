// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::agent_status::{Activity, AgentState, HostTime, Source};

fn status(state: StatusState) -> OscSignal {
    OscSignal::Status(StatusReport {
        state,
        question: None,
        app: None,
        id: None,
    })
}

fn report(pairs: &str) -> Option<OscSignal> {
    parse_osc(format!("7501;{pairs}").as_bytes())
}

fn scan(bytes: &[u8]) -> Vec<OscSignal> {
    OscScanner::new().feed(bytes)
}

#[test]
fn osc_7501_states_and_kinds_parse() {
    let states = [
        ("idle", StatusState::Idle),
        ("working", StatusState::Working),
        ("done", StatusState::Done),
        ("blocked", StatusState::Blocked(None)),
        ("error", StatusState::Error),
        ("clear", StatusState::Clear),
    ];
    for (text, state) in states {
        assert_eq!(
            report(&format!("state={text}")),
            Some(status(state)),
            "{text}"
        );
    }
    let kinds = [
        ("permission", InputKind::Permission),
        ("question", InputKind::Question),
        ("auth", InputKind::SignIn),
    ];
    for (text, kind) in kinds {
        assert_eq!(
            report(&format!("state=blocked:kind={text}")),
            Some(status(StatusState::Blocked(Some(kind)))),
            "{text}"
        );
    }
}

#[test]
fn a_kind_counts_only_with_blocked_and_only_when_known() {
    assert_eq!(
        report("state=working:kind=permission"),
        Some(status(StatusState::Working))
    );
    assert_eq!(
        report("state=blocked:kind=sudo"),
        Some(status(StatusState::Blocked(None)))
    );
    assert_eq!(
        report("kind=question:state=blocked"),
        Some(status(StatusState::Blocked(Some(InputKind::Question))))
    );
}

#[test]
fn pairs_follow_the_protocol() {
    // Whitespace around keys and values is removed.
    assert_eq!(
        report(" state = blocked : kind = auth "),
        Some(status(StatusState::Blocked(Some(InputKind::SignIn))))
    );
    // The last of a repeated key wins.
    assert_eq!(
        report("state=working:state=idle"),
        Some(status(StatusState::Idle))
    );
    // Unknown keys, a malformed pair and a known key with a bad value are
    // skipped; the rest applies.
    assert_eq!(
        report("future=1:junk:Upper=x:state=done:progress=50:kind=a b"),
        Some(status(StatusState::Done))
    );
    assert_eq!(
        report("state=done:state=bad value"),
        Some(status(StatusState::Done))
    );
    // app and id are kept; an app outside its set is none.
    assert_eq!(
        report("state=working:app=claude-code:id=main/sub_1"),
        Some(OscSignal::Status(StatusReport {
            state: StatusState::Working,
            question: None,
            app: Some("claude-code".to_owned()),
            id: Some("main/sub_1".to_owned()),
        }))
    );
    assert_eq!(
        report(&format!("state=idle:app={}", "a".repeat(33))),
        Some(status(StatusState::Idle))
    );
    assert_eq!(
        report("state=idle:app=a,b"),
        Some(status(StatusState::Idle))
    );
    // An empty id is the root record.
    assert_eq!(report("state=clear:id="), Some(status(StatusState::Clear)));
    // title and msg are base64 of UTF-8, padded or not, and are dropped.
    assert_eq!(
        report("state=blocked:title=SGk=:msg=Q2FuIEkgcnVuIGxzPw"),
        Some(status(StatusState::Blocked(None)))
    );
}

#[test]
fn malformed_osc_7501_parses_to_nothing() {
    let cases = [
        "",
        "kind=permission",
        "state",
        "state=",
        "state=Idle",
        "state=IDLE",
        "state=paused",
        "state=idle!",
        "?:states=idle,working",
        // A key over 16 bytes discards the report.
        "state=idle:abcdefghijklmnopq=1",
        // An id over its bounds or with a bad byte.
        &format!("state=idle:id={}", "a".repeat(129)),
        &format!("state=idle:id={}", ["a"; 9].join("/")),
        &format!("state=idle:id={}", "a".repeat(33)),
        "state=idle:id=a b",
        "state=idle:id=a;b",
        // title and msg that are not base64, too long, or hold a control.
        "state=idle:msg=@@@",
        "state=idle:msg=S",
        &format!("state=idle:title={}", "A".repeat(260)),
        // "a\nb" in base64.
        "state=idle:msg=YQpi",
        // Invalid UTF-8 (0xff) in base64.
        "state=idle:title=/w==",
    ];
    for case in cases {
        assert_eq!(report(case), None, "{case:?}");
    }
    // Other command numbers and shapes.
    for payload in [
        &b"7501"[..],
        b"07501;state=idle",
        b"75010;state=idle",
        b" 7501;state=idle",
        b"0;title",
        b"52;c;aGk=",
    ] {
        assert_eq!(parse_osc(payload), None, "{payload:?}");
    }
    let oversize = format!("7501;state=idle:x={}", "a".repeat(MAX_OSC_PAYLOAD));
    assert_eq!(parse_osc(oversize.as_bytes()), None);
}

#[test]
fn id_bounds_are_inclusive() {
    let longest_segments = vec!["a".repeat(32); 4].join("/");
    assert_eq!(longest_segments.len(), 131);
    assert_eq!(report(&format!("state=idle:id={longest_segments}")), None);
    let fits = format!("{}/{}/{}/a", "a".repeat(32), "a".repeat(32), "a".repeat(32));
    assert_eq!(fits.len(), 100);
    assert!(report(&format!("state=idle:id={fits}")).is_some());
    let eight = ["a"; 8].join("/");
    assert!(report(&format!("state=idle:id={eight}")).is_some());
}

#[test]
fn notifications_are_osc_9_and_osc_777_notify_only() {
    assert_eq!(
        parse_osc(b"9;Approve the edit?"),
        Some(OscSignal::Notification(Notifier::Osc9))
    );
    assert_eq!(
        parse_osc(b"9;"),
        Some(OscSignal::Notification(Notifier::Osc9))
    );
    assert_eq!(
        parse_osc(b"9;4 files changed"),
        Some(OscSignal::Notification(Notifier::Osc9))
    );
    // ConEmu commands: progress, working folder.
    assert_eq!(parse_osc(b"9;4;1;50"), None);
    assert_eq!(parse_osc(b"9;9;/home/ops"), None);
    assert_eq!(parse_osc(b"9;4"), None);
    assert_eq!(parse_osc(b"9"), None);

    assert_eq!(
        parse_osc(b"777;notify;Codex;Approval needed"),
        Some(OscSignal::Notification(Notifier::Osc777))
    );
    assert_eq!(
        parse_osc(b"777;notify"),
        Some(OscSignal::Notification(Notifier::Osc777))
    );
    assert_eq!(parse_osc(b"777;preexec"), None);
    assert_eq!(parse_osc(b"777;notifyx;a;b"), None);
}

#[test]
fn both_terminators_end_an_osc() {
    let expected = vec![status(StatusState::Working)];
    assert_eq!(scan(b"\x1b]7501;state=working\x07"), expected);
    assert_eq!(scan(b"\x1b]7501;state=working\x1b\\"), expected);
    // The BEL that ends an OSC is not a bell.
    assert!(!scan(b"\x1b]0;title\x07").contains(&OscSignal::Bell));
}

#[test]
fn a_bell_in_text_is_weak_evidence_and_runs_count_once() {
    assert_eq!(scan(b"done\x07"), vec![OscSignal::Bell]);
    assert_eq!(scan(b"\x07\x07\x07"), vec![OscSignal::Bell]);
    assert_eq!(
        scan(b"\x07\x1b]9;hi\x07\x07"),
        vec![
            OscSignal::Bell,
            OscSignal::Notification(Notifier::Osc9),
            OscSignal::Bell,
        ]
    );
    // A BEL inside CSI parameters runs, as in a terminal.
    assert_eq!(scan(b"\x1b[1\x07m"), vec![OscSignal::Bell]);
    assert_eq!(
        OscSignal::Bell.evidence(Stamp {
            seq: 1,
            at: HostTime(0)
        }),
        Some(Evidence::Weak(Stamp {
            seq: 1,
            at: HostTime(0)
        }))
    );
}

#[test]
fn a_sequence_split_at_any_byte_parses_once() {
    let stream: &[u8] =
        b"ab\x1b]7501;state=blocked:kind=permission:app=codex\x1b\\cd\x1b]9;hey\x07ef";
    let whole = scan(stream);
    assert_eq!(whole.len(), 2);
    for cut in 0..=stream.len() {
        let mut scanner = OscScanner::new();
        let mut found = scanner.feed(&stream[..cut]);
        found.extend(scanner.feed(&stream[cut..]));
        assert_eq!(found, whole, "cut at {cut}");
    }
    // One byte at a time.
    let mut scanner = OscScanner::new();
    let found: Vec<_> = stream
        .iter()
        .flat_map(|byte| scanner.feed(std::slice::from_ref(byte)))
        .collect();
    assert_eq!(found, whole);
}

#[test]
fn random_chunking_finds_the_same_signals() {
    let pieces: [&[u8]; 9] = [
        b"plain text ",
        b"\x07",
        b"\x1b]7501;state=working\x07",
        b"\x1b]7501;state=done\x1b\\",
        b"\x1b]9;note\x1b\\",
        b"\x1b[31mred\x1b[0m",
        b"\x1bP1$r\x07q\x1b\\",
        b"\x1b]7501;state=idle\x1b]7501;state=error\x07",
        b"\x1b]777;notify;t;b\x07",
    ];
    let mut seed = 0x0dd5_eed5_u64;
    let mut next = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        usize::try_from(seed % n as u64).unwrap_or(0)
    };
    for _ in 0..1_000 {
        let mut stream = Vec::new();
        for _ in 0..next(12) {
            stream.extend_from_slice(pieces[next(pieces.len())]);
        }
        let whole = scan(&stream);
        let mut scanner = OscScanner::new();
        let mut found = Vec::new();
        let mut at = 0;
        while at < stream.len() {
            let end = (at + 1 + next(16)).min(stream.len());
            found.extend(scanner.feed(&stream[at..end]));
            at = end;
        }
        // A run of bells split across chunks counts once per chunk.
        found.dedup_by(|a, b| *a == OscSignal::Bell && *b == OscSignal::Bell);
        assert_eq!(found, whole, "{stream:?}");
    }
}

#[test]
fn an_oversize_payload_is_dropped_whole_and_the_stream_goes_on() {
    let fits = format!(
        "7501;state=idle:x={}",
        "a".repeat(MAX_OSC_PAYLOAD - "7501;state=idle:x=".len())
    );
    assert_eq!(fits.len(), MAX_OSC_PAYLOAD);
    // Revision 0.4 bounds the whole sequence, introducer and ST included.
    let whole = format!("\x1b]{fits}\x1b\\");
    assert_eq!(whole.len(), 4096);
    for sequence in [whole, format!("\x1b]{fits}\x07")] {
        assert_eq!(scan(sequence.as_bytes()), vec![status(StatusState::Idle)]);
    }
    assert_eq!(parse_osc(fits.as_bytes()), Some(status(StatusState::Idle)));
    assert_eq!(parse_osc(format!("{fits}a").as_bytes()), None);

    let over = format!("{fits}a");
    for terminator in ["\x07", "\x1b\\"] {
        let stream = format!("\x1b]{over}{terminator}\x07\x1b]7501;state=done\x07");
        // The BEL after the dropped OSC is a bell; the BEL or ST that ended
        // the dropped OSC is not.
        assert_eq!(
            scan(stream.as_bytes()),
            vec![OscSignal::Bell, status(StatusState::Done)],
            "{terminator:?}"
        );
        // Split inside the oversize payload, the scanner holds no more than
        // the cap.
        let mut scanner = OscScanner::new();
        let bytes = stream.as_bytes();
        let mut found = Vec::new();
        for chunk in bytes.chunks(1000) {
            found.extend(scanner.feed(chunk));
            assert!(scanner.payload.capacity() <= MAX_OSC_PAYLOAD);
        }
        assert_eq!(found, vec![OscSignal::Bell, status(StatusState::Done)]);
    }
}

#[test]
fn an_unterminated_osc_is_dropped_by_the_next_escape() {
    // A missing terminator: the next ESC ] abandons the first OSC.
    assert_eq!(
        scan(b"\x1b]7501;state=working\x1b]7501;state=idle\x07"),
        vec![status(StatusState::Idle)]
    );
    // Any other escape abandons it as well.
    assert_eq!(
        scan(b"\x1b]7501;state=working\x1b[0m\x07"),
        vec![OscSignal::Bell]
    );
    // CAN and SUB abandon it.
    assert_eq!(
        scan(b"\x1b]7501;state=working\x18\x07"),
        vec![OscSignal::Bell]
    );
    assert_eq!(scan(b"\x1b]7501;state=working\x1a"), vec![]);
    // With no terminator at all, nothing is reported.
    let mut scanner = OscScanner::new();
    assert_eq!(scanner.feed(b"\x1b]7501;state=working"), vec![]);
    assert_eq!(scanner.feed(b" more text"), vec![]);
    // An ESC that ends a chunk inside an OSC is carried over.
    let mut scanner = OscScanner::new();
    assert_eq!(scanner.feed(b"\x1b]7501;state=done\x1b"), vec![]);
    assert_eq!(scanner.feed(b"\\"), vec![status(StatusState::Done)]);
}

#[test]
fn string_sequences_hide_their_content() {
    // A BEL inside DCS, SOS, PM or APC is not a bell.
    for intro in *b"PX^_" {
        let stream = [b"\x1b".as_slice(), &[intro], b"data\x07more\x1b\\"].concat();
        assert_eq!(scan(&stream), vec![], "{intro}");
    }
    // A DCS left open is abandoned by the next escape sequence.
    assert_eq!(
        scan(b"\x1bPq#0\x1b]7501;state=working\x07"),
        vec![status(StatusState::Working)]
    );
    // A doubled ESC abandons the DCS and the OSC inside is read, as a VT
    // parser reads it.
    assert_eq!(
        scan(b"\x1bPwrap;\x1b\x1b]7501;state=idle\x07\x1b\\"),
        vec![status(StatusState::Idle)]
    );
}

#[test]
fn eight_bit_controls_are_text() {
    // 0x9d and 0x9c are C1 OSC and ST, and UTF-8 continuation bytes.
    assert_eq!(scan(b"\x9d7501;state=idle\x9c"), vec![]);
    // "Ŝ" is C5 9C: inside an OSC 9 it does not end the sequence.
    assert_eq!(
        scan("\x1b]9;Ŝ build ok\x07".as_bytes()),
        vec![OscSignal::Notification(Notifier::Osc9)]
    );
}

#[test]
fn a_status_signal_is_osc_7501_evidence() {
    let stamp = Stamp {
        seq: 3,
        at: HostTime(9),
    };
    let signal = status(StatusState::Blocked(Some(InputKind::Permission)));
    assert_eq!(
        signal.evidence(stamp),
        Some(Evidence::Osc7501(
            stamp,
            StatusState::Blocked(Some(InputKind::Permission))
        ))
    );
    assert_eq!(
        OscSignal::Notification(Notifier::Osc777).evidence(stamp),
        Some(Evidence::Weak(stamp))
    );
    // An empty `id` is the root record.
    let root = report("state=done:id=").and_then(|signal| signal.evidence(stamp));
    assert_eq!(root, Some(Evidence::Osc7501(stamp, StatusState::Done)));
}

#[test]
fn a_child_record_report_is_no_evidence_of_the_agent_status() {
    let stamp = Stamp {
        seq: 1,
        at: HostTime(0),
    };
    for state in [
        "working",
        "blocked:kind=permission",
        "done",
        "error",
        "clear",
    ] {
        for id in ["worker", "build/test"] {
            let signal = report(&format!("state={state}:id={id}"));
            assert!(signal.is_some(), "{state} {id}");
            assert_eq!(signal.and_then(|s| s.evidence(stamp)), None, "{state} {id}");
        }
    }
}

#[test]
fn a_child_done_or_clear_leaves_the_agent_turn_alone() {
    use crate::agent_status::{Activity, AgentState};
    let feed = |state: AgentState, seq: u64, bytes: &str| {
        let stamp = Stamp {
            seq,
            at: HostTime(seq),
        };
        OscScanner::new()
            .feed(bytes.as_bytes())
            .iter()
            .filter_map(|signal| signal.evidence(stamp))
            .fold(state, AgentState::apply)
    };
    let working = feed(
        AgentState::discovered(HostTime(0)),
        1,
        "\x1b]7501;state=working\x1b\\",
    );
    let done = feed(working, 2, "\x1b]7501;state=done:id=worker\x1b\\");
    assert_eq!(done.activity(), Activity::Working);
    assert_eq!(done.result(), None);
    let cleared = feed(done, 3, "\x1b]7501;state=clear:id=worker\x1b\\");
    assert_eq!(cleared.activity(), Activity::Working);
    assert_eq!(cleared, working);
}

#[test]
fn only_a_blocked_named_root_report_carries_its_question() {
    for (fields, expected) in [
        ("app=codex:state=blocked", Some("Continue?")),
        ("app=codex:state=working", None),
        ("app=codex:state=blocked:id=child", None),
        ("state=blocked", None),
    ] {
        let Some(OscSignal::Status(report)) = report(&format!("{fields}:msg=Q29udGludWU/")) else {
            panic!("expected a status report");
        };
        assert_eq!(report.question.as_ref().map(|q| q.text.as_str()), expected);
    }
    let Some(OscSignal::Status(root)) = report("app=codex:state=blocked:title=Q29udGludWU/") else {
        panic!("expected a root report with a title");
    };
    assert_eq!(
        root.question.as_ref().map(|q| q.text.as_str()),
        Some("Continue?")
    );
}

#[test]
fn only_explicit_keys_of_a_named_root_question_are_available() {
    let parse = |pairs: &str| {
        let Some(OscSignal::Status(report)) = report(pairs) else {
            panic!("missing report")
        };
        report.question.unwrap().keys
    };
    let question = "app=codex:state=blocked:kind=question:msg=Q29udGludWU/";
    assert_eq!(
        parse(&format!("{question}:tauminuskeys=y.WWVz,n.Tm8,3.TGF0ZXI")),
        vec![
            ('y', "Yes".into()),
            ('n', "No".into()),
            ('3', "Later".into())
        ]
    );
    for keys in ["", "y.WWVz,y.Tm8", "y.WWVz,!.Tm8", "ab.WWVz", "q.Cg", "a."] {
        assert!(
            parse(&format!("{question}:tauminuskeys={keys}")).is_empty(),
            "{keys}"
        );
    }
    for label in ["Yes\u{202e}No", "A\u{2066}B", "word\u{00ad}break"] {
        let encoded = BASE64.encode(label.as_bytes());
        assert_eq!(
            parse(&format!("{question}:tauminuskeys=y.WWVz,n.{encoded}")),
            Vec::<(char, String)>::new()
        );
    }
    assert_eq!(parse(question), Vec::<(char, String)>::new());
    assert_eq!(
        parse(&question.replace("question", "auth")),
        Vec::<(char, String)>::new()
    );
}

#[test]
fn a_question_offers_nine_keys_and_discards_the_whole_list_at_ten() {
    let nine = "1.T0s,2.T0s,3.T0s,4.T0s,5.T0s,6.T0s,7.T0s,8.T0s,9.T0s";
    let parse_keys = |keys: &str| {
        let fields = format!("app=codex:state=blocked:kind=question:msg=QQ:tauminuskeys={keys}");
        let Some(OscSignal::Status(status)) = report(&fields) else {
            panic!("missing status for a named root question")
        };
        status
            .question
            .expect("the question remains available")
            .keys
    };
    let expected: Vec<_> = ('1'..='9').map(|key| (key, String::from("OK"))).collect();
    assert_eq!(parse_keys(nine), expected);
    assert_eq!(
        parse_keys(&format!("{nine},a.T0s")),
        Vec::<(char, String)>::new()
    );
}

#[test]
fn only_the_exact_query_payload_is_a_query() {
    assert_eq!(scan(b"\x1b]7501;?\x1b\\"), [OscSignal::StatusQuery]);
    assert_eq!(scan(b"\x1b]7501;?\x07"), [OscSignal::StatusQuery]);
    for other in [
        "7501;??",
        "7501; ?",
        "7501;? ",
        "7501;?:state=idle",
        "7501",
        "7501;",
    ] {
        assert_ne!(
            parse_osc(other.as_bytes()),
            Some(OscSignal::StatusQuery),
            "{other:?}"
        );
    }
    let stamp = Stamp {
        seq: 1,
        at: HostTime(0),
    };
    assert_eq!(OscSignal::StatusQuery.evidence(stamp), None);
}

/// The answer is one constant, and a terminal that echoes it back asks
/// nothing and reports nothing.
#[test]
fn the_answer_is_constant_and_reads_as_nothing() {
    assert_eq!(
        QUERY_ANSWER,
        b"\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth\x1b\\"
    );
    assert_eq!(scan(QUERY_ANSWER), []);
}

fn apply_pairs(records: &mut StatusRecords, pairs: &str) {
    let Some(OscSignal::Status(found)) = report(pairs) else {
        panic!("not a report: {pairs}");
    };
    records.apply(found, HostTime(7));
}

/// What a drain gives: each change's state, `None` for the gap.
fn drained(records: &mut StatusRecords) -> Vec<Option<StatusState>> {
    records
        .drain()
        .into_iter()
        .map(|change| match change {
            StatusChange::Report { report, .. } => {
                assert_eq!(report.id, None, "a change is of the root record");
                Some(report.state)
            }
            StatusChange::Gap => None,
            StatusChange::StillWorking { .. } => Some(StatusState::Working),
        })
        .collect()
}

const BLOCKED: StatusState = StatusState::Blocked(None);
const PERMISSION: StatusState = StatusState::Blocked(Some(InputKind::Permission));
const QUESTION: StatusState = StatusState::Blocked(Some(InputKind::Question));

#[test]
fn every_change_comes_in_order_and_a_repeat_is_none() {
    let mut records = StatusRecords::default();
    for pairs in [
        "app=codex:state=working",
        "app=codex:state=working",
        "app=codex:state=idle",
        "app=codex:state=done",
        "app=codex:state=done",
        "app=codex:state=blocked:kind=permission",
        "app=codex:state=blocked:kind=question",
    ] {
        apply_pairs(&mut records, pairs);
    }
    assert_eq!(
        drained(&mut records),
        [
            Some(StatusState::Working),
            Some(StatusState::Idle),
            Some(StatusState::Done),
            Some(PERMISSION),
            Some(QUESTION),
        ]
    );
    assert_eq!(drained(&mut records), []);
    assert_eq!(records.effective(), Some(QUESTION));
    // The same state after a drain is still the same state.
    apply_pairs(&mut records, "app=codex:state=blocked:kind=question");
    assert_eq!(drained(&mut records), []);
    // Another question under the same kind is a change.
    apply_pairs(
        &mut records,
        "app=codex:state=blocked:kind=question:msg=V2hpY2g/",
    );
    assert_eq!(drained(&mut records), [Some(QUESTION)]);
}

#[test]
fn a_child_counts_only_while_it_waits_and_the_root_shows_again() {
    let mut records = StatusRecords::default();
    apply_pairs(&mut records, "app=opencode:state=working");
    for pairs in [
        "app=opencode:id=a:state=working",
        "app=opencode:id=a:state=done",
        "app=opencode:id=a:state=error",
        "id=a:state=clear",
    ] {
        apply_pairs(&mut records, pairs);
    }
    assert_eq!(drained(&mut records), [Some(StatusState::Working)]);
    apply_pairs(
        &mut records,
        "app=opencode:id=a:state=blocked:kind=permission",
    );
    apply_pairs(
        &mut records,
        "app=opencode:id=b:state=blocked:kind=question",
    );
    // The first waiting child gives the kind.
    assert_eq!(drained(&mut records), [Some(PERMISSION)]);
    // A root state while a child waits is kept, not shown.
    apply_pairs(&mut records, "app=opencode:state=idle");
    apply_pairs(&mut records, "app=opencode:state=working");
    assert_eq!(drained(&mut records), []);
    apply_pairs(&mut records, "app=opencode:id=a:state=working");
    assert_eq!(drained(&mut records), [Some(QUESTION)]);
    apply_pairs(&mut records, "id=b:state=clear");
    assert_eq!(drained(&mut records), [Some(StatusState::Working)]);
    assert_eq!(records.effective(), Some(StatusState::Working));
}

/// Codex at its trust question: only a child record, withdrawn by a clear
/// that names no program.
#[test]
fn a_child_alone_leaves_nothing_behind() {
    let mut records = StatusRecords::default();
    apply_pairs(
        &mut records,
        "state=blocked:app=codex:kind=permission:id=startup/trust",
    );
    apply_pairs(&mut records, "state=clear:id=startup/trust");
    assert_eq!(
        drained(&mut records),
        [Some(PERMISSION), Some(StatusState::Clear)]
    );
    assert_eq!(records.effective(), None);
}

#[test]
fn a_root_result_shown_before_a_child_waited_is_not_given_again() {
    let mut records = StatusRecords::default();
    apply_pairs(&mut records, "app=codex:state=done");
    apply_pairs(&mut records, "app=codex:id=a:state=blocked");
    apply_pairs(&mut records, "id=a:state=clear");
    assert_eq!(
        drained(&mut records),
        [
            Some(StatusState::Done),
            Some(BLOCKED),
            Some(StatusState::Idle)
        ]
    );
    // One that came while the child waited is shown when it leaves.
    apply_pairs(&mut records, "app=codex:state=working");
    apply_pairs(&mut records, "app=codex:id=a:state=blocked");
    apply_pairs(&mut records, "app=codex:state=error");
    apply_pairs(&mut records, "id=a:state=clear");
    assert_eq!(
        drained(&mut records),
        [
            Some(StatusState::Working),
            Some(BLOCKED),
            Some(StatusState::Error)
        ]
    );
}

#[test]
fn a_root_clear_drops_the_children() {
    let mut records = StatusRecords::default();
    apply_pairs(&mut records, "app=claude-code:state=working");
    apply_pairs(&mut records, "app=claude-code:id=a:state=blocked");
    apply_pairs(&mut records, "state=clear");
    assert_eq!(
        drained(&mut records),
        [
            Some(StatusState::Working),
            Some(BLOCKED),
            Some(StatusState::Clear)
        ]
    );
    assert_eq!(records.effective(), None);
    // The dropped child leaving later changes nothing.
    apply_pairs(&mut records, "id=a:state=clear");
    assert_eq!(drained(&mut records), []);
    // Clears nobody read yet do not fill the queue.
    for _ in 0..20 {
        apply_pairs(&mut records, "state=clear");
    }
    assert_eq!(drained(&mut records), [Some(StatusState::Clear)]);
}

#[test]
fn at_most_sixteen_children_wait() {
    let mut records = StatusRecords::default();
    for n in 0..MAX_WAITING + 4 {
        apply_pairs(&mut records, &format!("app=codex:id=c{n}:state=blocked"));
    }
    for n in 0..MAX_WAITING - 1 {
        apply_pairs(&mut records, &format!("id=c{n}:state=clear"));
    }
    assert_eq!(records.effective(), Some(BLOCKED));
    apply_pairs(
        &mut records,
        &format!("id=c{}:state=clear", MAX_WAITING - 1),
    );
    // The seventeenth and later never counted.
    assert_eq!(records.effective(), None);
}

#[test]
fn nine_changes_give_eight_a_gap_and_the_latest() {
    let mut records = StatusRecords::default();
    let states = ["working", "idle"];
    for n in 0..8 {
        apply_pairs(&mut records, &format!("app=codex:state={}", states[n % 2]));
    }
    let eight: Vec<_> = (0..8)
        .map(|n| Some([StatusState::Working, StatusState::Idle][n % 2]))
        .collect();
    assert_eq!(drained(&mut records), eight);
    for n in 0..9 {
        apply_pairs(&mut records, &format!("app=codex:state={}", states[n % 2]));
    }
    let mut nine = eight.clone();
    nine.extend([None, Some(StatusState::Working)]);
    assert_eq!(drained(&mut records), nine);
    // Far past the bound the queue stays bounded and ends at the latest.
    for n in 0..1000 {
        apply_pairs(&mut records, &format!("app=codex:state={}", states[n % 2]));
    }
    apply_pairs(&mut records, "app=codex:state=error");
    let many = drained(&mut records);
    assert_eq!(many.len(), MAX_CHANGES + 2);
    assert_eq!(many[MAX_CHANGES..], [None, Some(StatusState::Error)]);
}

#[test]
fn records_are_of_one_program() {
    let mut records = StatusRecords::default();
    // Only a withdrawal may leave the name out.
    apply_pairs(&mut records, "state=working");
    apply_pairs(&mut records, "id=a:state=blocked");
    assert_eq!(drained(&mut records), []);
    apply_pairs(&mut records, "app=codex:state=working");
    // Neither a withdrawal nor a child that does not wait starts another
    // program's records.
    apply_pairs(&mut records, "app=other:state=clear");
    apply_pairs(&mut records, "app=other:id=a:state=done");
    assert_eq!(records.app(), Some("codex"));
    assert_eq!(records.effective(), Some(StatusState::Working));
    // Another program's report replaces them.
    apply_pairs(&mut records, "app=codex:id=a:state=blocked");
    apply_pairs(&mut records, "app=claude-code:state=idle");
    assert_eq!(records.app(), Some("claude-code"));
    assert_eq!(records.effective(), Some(StatusState::Idle));
    // Once the program is known, another's reports are dropped.
    records.expect("codex");
    assert_eq!(records.effective(), None);
    apply_pairs(&mut records, "app=claude-code:state=blocked");
    assert_eq!(records.effective(), None);
    apply_pairs(&mut records, "app=codex:state=working");
    assert_eq!(records.effective(), Some(StatusState::Working));
    // Reports go.
    records.reset();
    assert_eq!(drained(&mut records), []);
    assert_eq!((records.app(), records.effective()), (None, None));
    apply_pairs(&mut records, "app=claude-code:state=working");
    assert_eq!(records.effective(), Some(StatusState::Working));
}

/// Whatever the reports and wherever the gaps fall, the state the changes
/// leave is the state the records show.
#[test]
fn after_a_drain_the_shown_state_is_the_effective_one() {
    let states = ["idle", "working", "blocked", "done", "error", "clear"];
    let ids = ["", ":id=a", ":id=b"];
    let mut seed = 0x1181_u64;
    let mut next = |n: usize| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        usize::try_from((seed >> 33) % n as u64).unwrap_or(0)
    };
    for _ in 0..2000 {
        let mut records = StatusRecords::default();
        let mut state = AgentState::discovered(HostTime(0));
        let mut seq = 0;
        for _ in 0..=next(6) {
            for _ in 0..next(20) {
                apply_pairs(
                    &mut records,
                    &format!("app=codex:state={}{}", states[next(6)], ids[next(3)]),
                );
            }
            for change in records.drain() {
                seq += 1;
                let stamp = Stamp {
                    seq,
                    at: HostTime(0),
                };
                state = match change {
                    StatusChange::Report { report, .. } => {
                        state.apply(Evidence::Osc7501(stamp, report.state))
                    }
                    StatusChange::Gap => state.mark_gap(Source::Osc7501),
                    StatusChange::StillWorking { .. } => {
                        state.apply(Evidence::Osc7501(stamp, StatusState::Working))
                    }
                };
            }
            let expected = match records.effective() {
                None => Activity::Unknown,
                Some(StatusState::Working) => Activity::Working,
                Some(StatusState::Blocked(_)) => Activity::NeedsInput,
                Some(_) => Activity::Idle,
            };
            assert_eq!(state.activity(), expected);
            assert!(!state.is_stale());
        }
    }
}

/// What a scanner reads back from `text`.
fn read_back(text: &str) -> StatusRecords {
    let mut records = StatusRecords::default();
    for signal in scan(text.as_bytes()) {
        let OscSignal::Status(found) = signal else {
            panic!("{signal:?}");
        };
        records.apply(found, HostTime(0));
    }
    records
}

#[test]
fn records_written_as_text_read_back_the_same() {
    let mut records = StatusRecords::default();
    assert_eq!(records.encode(), "", "nothing ever came");
    apply_pairs(
        &mut records,
        "app=demo:state=blocked:kind=question:msg=Q29udGludWU/:tauminuskeys=y.WWVz,n.Tm8",
    );
    for n in 0..MAX_WAITING + 2 {
        apply_pairs(
            &mut records,
            &format!("app=demo:id=a/{n}:state=blocked:kind=auth"),
        );
    }
    let text = records.encode();
    assert_eq!(text.matches("\x1b]7501;").count(), MAX_WAITING + 2);
    assert!(text.len() < (MAX_WAITING + 2) * MAX_OSC_PAYLOAD);
    let back = read_back(&text);
    assert_eq!(back.app, records.app);
    assert_eq!(back.root, records.root);
    assert_eq!(back.waiting, records.waiting);
    // Every state and kind, and a root alone.
    for pairs in [
        "state=idle",
        "state=working",
        "state=done",
        "state=error",
        "state=blocked",
        "state=blocked:kind=permission",
    ] {
        let mut records = StatusRecords::default();
        apply_pairs(&mut records, &format!("app=codex:{pairs}"));
        let back = read_back(&records.encode());
        assert_eq!(back.root, records.root, "{pairs}");
    }
    // After a clear the text still says so.
    apply_pairs(&mut records, "state=clear");
    assert_eq!(records.encode(), "\x1b]7501;state=clear\x1b\\");
}

/// A holder's records take the place of the reader's: only a difference
/// shows, and no result comes twice.
#[test]
fn replacing_records_gives_only_a_difference() {
    let holder = |pairs: &[&str]| {
        let mut records = StatusRecords::default();
        for one in pairs {
            apply_pairs(&mut records, one);
        }
        read_back(&records.encode())
    };
    let done = ["app=codex:state=working", "app=codex:state=done"];
    let mut records = StatusRecords::default();
    for one in done {
        apply_pairs(&mut records, one);
    }
    drained(&mut records);
    assert!(!records.replace(holder(&done), HostTime(1)));
    assert_eq!(drained(&mut records), []);
    // A child that came and went meanwhile leaves the done as it was.
    apply_pairs(&mut records, "app=codex:id=a:state=blocked");
    drained(&mut records);
    assert!(records.replace(holder(&done), HostTime(1)));
    assert_eq!(drained(&mut records), [Some(StatusState::Idle)]);
    // What was cleared meanwhile stays cleared.
    assert!(records.replace(
        holder(&["app=codex:state=done", "state=clear"]),
        HostTime(2)
    ));
    assert_eq!(drained(&mut records), [Some(StatusState::Clear)]);
    assert_eq!(records.effective(), None);
    // A new reader takes what the holder has.
    let mut fresh = StatusRecords::default();
    let waiting = ["app=codex:state=working", "app=codex:id=a:state=blocked"];
    assert!(fresh.replace(holder(&waiting), HostTime(3)));
    assert_eq!(drained(&mut fresh), [Some(BLOCKED)]);
    assert!(!fresh.replace(holder(&waiting), HostTime(4)));
    // And the root it keeps shows when the child leaves.
    apply_pairs(&mut fresh, "id=a:state=clear");
    assert_eq!(drained(&mut fresh), [Some(StatusState::Working)]);
    // Another program's picture is not this pane's.
    fresh.expect("codex");
    assert!(!fresh.replace(holder(&["app=other:state=blocked"]), HostTime(5)));
}

/// The spelled-out ranges are the category, over every character.
#[test]
fn a_format_character_is_one_of_the_unicode_category() {
    let category = regex::Regex::new(r"\p{Cf}").unwrap();
    let mut utf8 = [0; 4];
    for ch in char::MIN..=char::MAX {
        assert_eq!(
            is_format(ch),
            category.is_match(ch.encode_utf8(&mut utf8)),
            "U+{:04X}",
            u32::from(ch)
        );
    }
}

/// The children show in the order they started to wait: one that says so
/// again keeps its place, also with another kind.
#[test]
fn a_waiting_child_that_reports_again_keeps_its_place() {
    let mut records = StatusRecords::default();
    apply_pairs(
        &mut records,
        "app=opencode:id=a:state=blocked:kind=permission",
    );
    apply_pairs(
        &mut records,
        "app=opencode:id=b:state=blocked:kind=question",
    );
    assert_eq!(drained(&mut records), [Some(PERMISSION)]);
    apply_pairs(
        &mut records,
        "app=opencode:id=a:state=blocked:kind=permission",
    );
    assert_eq!(drained(&mut records), []);
    assert_eq!(records.effective(), Some(PERMISSION));
    apply_pairs(&mut records, "app=opencode:id=a:state=blocked");
    assert_eq!(drained(&mut records), [Some(BLOCKED)]);
    // It gives up its place only by leaving.
    apply_pairs(&mut records, "app=opencode:id=a:state=working");
    apply_pairs(
        &mut records,
        "app=opencode:id=a:state=blocked:kind=permission",
    );
    assert_eq!(drained(&mut records), [Some(QUESTION)]);
}

/// A read that found nothing in front drops what was reported before it was
/// issued. What came later stays, and waits again for the next run.
#[test]
fn an_idle_read_drops_only_what_came_before_it() {
    let mut records = StatusRecords::default();
    apply_pairs(&mut records, "app=codex:state=working");
    apply_pairs(&mut records, "app=codex:id=a:state=blocked");
    let issued = records.mark();
    records.forget_until(issued);
    assert_eq!(records.effective(), None);
    assert_eq!(drained(&mut records), []);
    // Marks go on past a reset.
    records.reset();
    assert!(records.mark() >= issued);

    apply_pairs(&mut records, "app=codex:state=idle");
    apply_pairs(&mut records, "app=codex:id=a:state=blocked:kind=question");
    let issued = records.mark();
    apply_pairs(&mut records, "app=codex:state=working");
    apply_pairs(&mut records, "app=codex:id=b:state=blocked:kind=permission");
    records.forget_until(issued);
    // The child from before is gone, the root and child from after stay.
    assert_eq!(records.effective(), Some(PERMISSION));
    assert_eq!(drained(&mut records), [Some(PERMISSION)]);
    apply_pairs(&mut records, "id=b:state=clear");
    assert_eq!(drained(&mut records), [Some(StatusState::Working)]);
    // The same state said again after the read is from after it, and what
    // the run that ended was already given is given again.
    let issued = records.mark();
    apply_pairs(&mut records, "app=codex:state=working");
    records.forget_until(issued);
    assert_eq!(drained(&mut records), [Some(StatusState::Working)]);
    // The program of the run that ended is not expected any more.
    records.expect("codex");
    records.forget_until(records.mark());
    apply_pairs(&mut records, "app=claude-code:state=idle");
    assert_eq!(records.app(), Some("claude-code"));
}

/// `working` said again changes nothing that shows, but it is given once: it
/// answers what a hook still asks. A repaint of the same is not said again.
#[test]
fn a_repeated_working_is_given_and_a_repainted_one_is_not() {
    let working = "app=claude-code:state=working";
    let mut records = StatusRecords::default();
    apply_pairs(&mut records, working);
    apply_pairs(&mut records, working);
    // Still waiting to be read: the change itself says it.
    assert_eq!(drained(&mut records), [Some(StatusState::Working)]);
    apply_pairs(&mut records, working);
    apply_pairs(&mut records, working);
    assert_eq!(
        records.drain(),
        [StatusChange::StillWorking { at: HostTime(7) }]
    );
    assert_eq!(records.drain(), []);

    let mut painted = StatusRecords::default();
    apply_pairs(&mut painted, working);
    assert!(!records.replace(painted, HostTime(8)));
    assert_eq!(records.drain(), []);
    // While a child waits the agent does; other states are not said again.
    apply_pairs(&mut records, "app=claude-code:id=a:state=blocked");
    apply_pairs(&mut records, working);
    assert_eq!(drained(&mut records), [Some(BLOCKED)]);
    apply_pairs(&mut records, "id=a:state=clear");
    apply_pairs(&mut records, "app=claude-code:state=idle");
    drained(&mut records);
    apply_pairs(&mut records, "app=claude-code:state=idle");
    assert_eq!(records.drain(), []);
}
