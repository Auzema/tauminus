// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::support::{AGENT, OTHER, key};
use crate::guard_broker::wire::{
    Choice, DESKTOP_FRAME, Decoder, FromBroker, ToBroker, WireError, encode, hello, parse,
};

const GOLDEN: &str = include_str!("../../../../tauminus-guard/tests/golden/desktop-link.jsonl");

fn lines(direction: &str) -> Vec<&'static str> {
    GOLDEN
        .lines()
        .filter_map(|line| line.strip_prefix(direction))
        .map(str::trim_start)
        .collect()
}

fn body(frame: &[u8]) -> &str {
    std::str::from_utf8(&frame[4..]).unwrap()
}

#[test]
fn the_frames_the_desktop_writes_are_the_golden_ones() {
    let written = [
        hello(),
        ToBroker::Policy {
            revision: 3,
            active: true,
            allow: vec!["ls *".into()],
            deny: vec!["rm -rf *".into()],
        },
        ToBroker::Heartbeat {
            seq: 4,
            revision: 3,
        },
        ToBroker::Register {
            agent: key(AGENT),
            session: None,
            name: "Claude Code".into(),
        },
        ToBroker::Register {
            agent: key(AGENT),
            session: Some(key(OTHER)),
            name: "Claude Code".into(),
        },
        ToBroker::Unregister { agent: key(AGENT) },
        ToBroker::Answer {
            id: 7,
            revision: 3,
            decision: Choice::Allow,
        },
        ToBroker::Answer {
            id: 8,
            revision: 3,
            decision: Choice::Deny,
        },
    ];
    let golden = lines("to-broker");
    assert_eq!(golden.len(), written.len());
    for (frame, line) in written.iter().zip(golden) {
        let bytes = encode(frame, DESKTOP_FRAME).unwrap();
        assert_eq!(body(&bytes), line);
        assert_eq!(
            u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize,
            line.len()
        );
    }
}

#[test]
fn the_frames_the_broker_writes_all_parse() {
    let golden = lines("from-broker");
    assert_eq!(golden.len(), 12);
    let frames: Vec<FromBroker> = golden
        .iter()
        .map(|line| parse(line.as_bytes()).unwrap())
        .collect();
    assert!(matches!(frames[0], FromBroker::Hello { .. }));
    assert!(matches!(frames[6], FromBroker::Held(_)));
    assert!(matches!(frames[8], FromBroker::Call { .. }));
    assert!(matches!(frames[11], FromBroker::Error { .. }));
}

#[test]
fn a_frame_is_read_whole_however_it_arrives() {
    let frame = {
        let line = lines("from-broker")[2];
        let mut bytes = u32::try_from(line.len()).unwrap().to_be_bytes().to_vec();
        bytes.extend_from_slice(line.as_bytes());
        bytes
    };
    // One byte at a time.
    let mut decoder = Decoder::new();
    for (i, byte) in frame.iter().enumerate() {
        decoder.push(&[*byte]);
        let got = decoder.frame().unwrap();
        assert_eq!(got.is_some(), i + 1 == frame.len());
        if let Some(got) = got {
            assert!(matches!(got, FromBroker::Applied { .. }));
        }
    }
    assert_eq!(decoder.pending(), 0);
    // Two frames in one chunk.
    let mut both = frame.clone();
    both.extend_from_slice(&frame);
    decoder.push(&both);
    assert!(decoder.frame().unwrap().is_some());
    assert!(decoder.frame().unwrap().is_some());
    assert!(decoder.frame().unwrap().is_none());
}

#[test]
fn a_length_over_the_limit_is_refused_before_the_body_arrives() {
    let mut decoder = Decoder::new();
    decoder.push(&u32::try_from(DESKTOP_FRAME + 1).unwrap().to_be_bytes());
    assert_eq!(decoder.frame().unwrap_err(), WireError::TooLong);
    assert_eq!(decoder.pending(), 4);
    // Exactly the limit is waited for, not refused.
    let mut decoder = Decoder::new();
    decoder.push(&u32::try_from(DESKTOP_FRAME).unwrap().to_be_bytes());
    assert!(decoder.frame().unwrap().is_none());
}

#[test]
fn strict_parsing_refuses_what_the_host_may_send() {
    let ok = r#"{"type":"applied","revision":3}"#;
    assert!(parse(ok.as_bytes()).is_ok());
    for bad in [
        // An unknown field, a missing one, a mistyped one, an unknown type.
        r#"{"type":"applied","revision":3,"extra":1}"#,
        r#"{"type":"applied"}"#,
        r#"{"type":"applied","revision":"3"}"#,
        r#"{"type":"applied","revision":-1}"#,
        r#"{"type":"applied","revision":1.5}"#,
        r#"{"type":"nope"}"#,
        r#"{"revision":3}"#,
        // 2^53.
        r#"{"type":"applied","revision":9007199254740992}"#,
        // A key that is not 32 lower-case hex digits.
        r#"{"type":"registered","agent":"0123456789ABCDEF0123456789ABCDEF"}"#,
        r#"{"type":"registered","agent":"0123"}"#,
        // A `\u` escape of a character that is not a control character.
        r#"{"type":"error","code":"\u0041"}"#,
        // A relative path for a socket.
        r#"{"type":"bound","socket":"sock"}"#,
        // A held call without its `session` field.
        r#"{"type":"held","id":1,"revision":1,"agent":"0123456789abcdef0123456789abcdef","cwd":"/","command":"x","findings":[]}"#,
        // Not an object.
        "[1]",
        "3",
    ] {
        assert_eq!(
            parse(bad.as_bytes()).unwrap_err(),
            WireError::Invalid,
            "{bad}"
        );
    }
    assert_eq!(parse(&[0xff, 0xfe]).unwrap_err(), WireError::Invalid);
}

#[test]
fn control_escapes_are_read_and_escaped_backslashes_are_not_escapes() {
    let held = |command: &str| {
        format!(
            r#"{{"type":"held","id":1,"revision":1,"agent":"{AGENT}","session":null,"cwd":"/","command":"{command}","findings":[]}}"#
        )
    };
    assert!(parse(held(r#"a\u0001b\n\"q\""#).as_bytes()).is_ok());
    // `\\u0041` is a backslash and the text `u0041`.
    assert!(parse(held(r"\\u0041").as_bytes()).is_ok());
    assert!(parse(held(r"\u0041").as_bytes()).is_err());
    assert!(parse(held(r"\u00").as_bytes()).is_err());
}

#[test]
fn field_limits_hold_at_their_boundary() {
    let held = |command: &str, cwd: &str, findings: &str| {
        format!(
            r#"{{"type":"held","id":1,"revision":1,"agent":"{AGENT}","session":null,"cwd":"{cwd}","command":"{command}","findings":[{findings}]}}"#
        )
    };
    let max = crate::guard_broker::wire::MAX_COMMAND;
    assert!(parse(held(&"a".repeat(max), "/", "").as_bytes()).is_ok());
    assert!(parse(held(&"a".repeat(max + 1), "/", "").as_bytes()).is_err());
    assert!(parse(held("x", &"a".repeat(4096), "").as_bytes()).is_ok());
    assert!(parse(held("x", &"a".repeat(4097), "").as_bytes()).is_err());
    let finding = r#"{"rule":"r","command":"c"}"#;
    let many = |n: usize| vec![finding; n].join(",");
    assert!(parse(held("x", "/", &many(64)).as_bytes()).is_ok());
    assert!(parse(held("x", "/", &many(65)).as_bytes()).is_err());
    let long_rule = format!(r#"{{"rule":"{}","command":"c"}}"#, "r".repeat(33));
    assert!(parse(held("x", "/", &long_rule).as_bytes()).is_err());
}

#[test]
fn a_policy_that_does_not_fit_one_frame_is_refused_by_encode() {
    let policy = ToBroker::Policy {
        revision: 1,
        active: true,
        allow: vec!["x".repeat(DESKTOP_FRAME)],
        deny: Vec::new(),
    };
    assert_eq!(
        encode(&policy, DESKTOP_FRAME).unwrap_err(),
        WireError::TooLong
    );
}

#[test]
fn spooled_records_are_counted_and_capped() {
    let spooled = |n: usize| {
        let records = vec![r#"{"e":"x","n":1}"#; n].join(",");
        format!(
            r#"{{"type":"spooled","epoch":"{AGENT}","records":[{records}],"dropped":null,"upto":1}}"#
        )
    };
    assert!(matches!(
        parse(spooled(1024).as_bytes()),
        Ok(FromBroker::Spooled { records: 1024, .. })
    ));
    assert!(parse(spooled(1025).as_bytes()).is_err());
}
