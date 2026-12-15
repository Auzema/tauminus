// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

use serde_json::Value;

/// The cases `shell-marks.test.ts` also plays into xterm.js, so the scanner
/// and counter here and the view's cannot drift apart.
const VECTORS: &str = include_str!("../../tests/shell_marks/vectors.json");

fn vectors() -> Value {
    serde_json::from_str(VECTORS).expect("vectors.json is JSON")
}

/// Each character's code point is one byte.
fn bytes(chunk: &str) -> Vec<u8> {
    chunk
        .chars()
        .map(|c| u8::try_from(u32::from(c)).expect("a byte"))
        .collect()
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .expect("an array")
        .iter()
        .map(|s| s.as_str().expect("a string").to_owned())
        .collect()
}

fn expected_segments(value: &Value) -> Vec<Segment> {
    value
        .as_array()
        .expect("an array")
        .iter()
        .map(|segment| {
            let ordinal = u32::try_from(segment[1].as_u64().expect("an ordinal")).unwrap();
            match segment[0].as_str() {
                Some("begin") => Segment::Begin { ordinal },
                Some("end") => Segment::End {
                    ordinal,
                    exit: segment[2].as_i64().map(|e| i32::try_from(e).unwrap()),
                },
                other => panic!("unknown segment {other:?}"),
            }
        })
        .collect()
}

fn count(marks: impl IntoIterator<Item = Mark>) -> Vec<Segment> {
    let mut counter = CommandCounter::new();
    marks
        .into_iter()
        .filter_map(|mark| counter.on_mark(mark))
        .collect()
}

/// Every mark in `chunks`, and whether the alternate screen shows at the
/// end.
fn scan_all(chunks: &[Vec<u8>]) -> (Vec<Mark>, bool) {
    let mut scanner = MarkScanner::new();
    let mut events = Vec::new();
    let mut marks = Vec::new();
    let mut alt = false;
    for chunk in chunks {
        events.clear();
        scanner.scan(chunk, &mut events);
        for event in &events {
            match *event {
                ScanEvent::Mark { mark, start, end } => {
                    assert!(start <= end && end <= chunk.len(), "{event:?}");
                    marks.push(mark);
                }
                ScanEvent::AltScreen { on, start, end } => {
                    assert!(start <= end && end <= chunk.len(), "{event:?}");
                    alt = on;
                }
            }
        }
    }
    (marks, alt)
}

#[test]
fn the_counter_numbers_commands_as_the_view_does() {
    let vectors = vectors();
    let cases = vectors["counter"].as_array().unwrap();
    assert!(cases.len() >= 10);
    for case in cases {
        let marks = strings(&case["marks"])
            .iter()
            .filter_map(|m| parse_mark(m.as_bytes()))
            .collect::<Vec<_>>();
        assert_eq!(
            count(marks),
            expected_segments(&case["segments"]),
            "{}",
            case["name"]
        );
    }
}

#[test]
fn the_scanner_reads_output_as_xterm_does() {
    let vectors = vectors();
    let cases = vectors["scanner"].as_array().unwrap();
    assert!(cases.len() >= 20);
    for case in cases {
        let name = &case["name"];
        let chunks: Vec<Vec<u8>> = strings(&case["chunks"]).iter().map(|c| bytes(c)).collect();
        let expected: Vec<Mark> = strings(&case["marks"])
            .iter()
            .filter_map(|m| parse_mark(m.as_bytes()))
            .collect();
        let alt = case["alt"].as_bool().unwrap();
        let segments = expected_segments(&case["segments"]);
        let (marks, shown) = scan_all(&chunks);
        assert_eq!(marks, expected, "{name}");
        assert_eq!(shown, alt, "{name}");
        assert_eq!(count(marks), segments, "{name}");

        // However the same bytes are split, the same marks.
        let whole: Vec<u8> = chunks.concat();
        for cut in 0..=whole.len() {
            let (head, tail) = whole.split_at(cut);
            assert_eq!(
                scan_all(&[head.to_vec(), tail.to_vec()]),
                (expected.clone(), alt),
                "{name} cut at {cut}"
            );
        }
        let singles: Vec<Vec<u8>> = whole.iter().map(|&b| vec![b]).collect();
        assert_eq!(
            scan_all(&singles),
            (expected.clone(), alt),
            "{name} byte by byte"
        );
    }
}

#[test]
fn events_say_where_the_sequence_is() {
    let mut scanner = MarkScanner::new();
    let mut out = Vec::new();
    let chunk = b"ab\x1b]133;C\x07out\x1b]133;D;3\x1b\\\xc2\x9b?1049hx\xc2\x9d133;A\xc2\x9c";
    scanner.scan(chunk, &mut out);
    assert_eq!(
        out,
        [
            ScanEvent::Mark {
                mark: Mark::Output,
                start: 2,
                end: 10
            },
            // Ended by its ESC; the ST that ESC starts is the mark's too.
            ScanEvent::Mark {
                mark: Mark::Done { exit: Some(3) },
                start: 13,
                end: 24
            },
            ScanEvent::AltScreen {
                on: true,
                start: 24,
                end: 32
            },
            ScanEvent::Mark {
                mark: Mark::Prompt { secondary: false },
                start: 33,
                end: 42
            },
        ]
    );
    assert_eq!(&chunk[10..13], b"out");
    assert_eq!(&chunk[22..24], b"\x1b\\");
    // Only an ST right after the ESC that ended it.
    let mut out = Vec::new();
    scanner.scan(b"\x1b]133;C\x1b\x01\\x", &mut out);
    assert_eq!(
        out,
        [ScanEvent::Mark {
            mark: Mark::Output,
            start: 0,
            end: 7
        }]
    );
}

#[test]
fn a_sequence_begun_in_an_earlier_chunk_starts_at_zero() {
    let mut scanner = MarkScanner::new();
    let mut out = Vec::new();
    scanner.scan(b"text\x1b]133", &mut out);
    assert_eq!(out, []);
    assert!(!scanner.idle());
    scanner.scan(b";C\x07rest", &mut out);
    assert_eq!(
        out,
        [ScanEvent::Mark {
            mark: Mark::Output,
            start: 0,
            end: 3
        }]
    );
    assert!(scanner.idle());
}

#[test]
fn a_mark_too_long_to_read_is_unreadable_and_stops_the_count() {
    let mut scanner = MarkScanner::new();
    let mut out = Vec::new();
    let mut long = b"\x1b]133;A;".to_vec();
    long.extend(std::iter::repeat_n(b'x', MAX_MARK_PAYLOAD));
    long.push(0x07);
    scanner.scan(&long, &mut out);
    assert!(matches!(
        out.as_slice(),
        [ScanEvent::Mark {
            mark: Mark::Unreadable,
            ..
        }]
    ));
    // Nothing more was buffered than the cap.
    assert!(scanner.payload.capacity() <= MAX_MARK_PAYLOAD.max(64) * 2);

    let mut counter = CommandCounter::new();
    let marks = [
        Mark::Prompt { secondary: false },
        Mark::Input,
        Mark::Output,
        Mark::Unreadable,
        Mark::Done { exit: Some(0) },
        Mark::Prompt { secondary: false },
        Mark::Input,
        Mark::Output,
    ];
    let segments: Vec<_> = marks
        .into_iter()
        .filter_map(|m| counter.on_mark(m))
        .collect();
    assert_eq!(segments, [Segment::Begin { ordinal: 1 }, Segment::Lost]);
}

#[test]
fn the_longest_readable_mark_is_read() {
    let mut payload = b"D;9".to_vec();
    payload.resize(MAX_MARK_PAYLOAD, b';');
    let mut chunk = b"\x1b]133;".to_vec();
    chunk.extend(&payload);
    chunk.push(0x07);
    let (marks, _) = scan_all(&[chunk]);
    assert_eq!(marks, [Mark::Done { exit: Some(9) }]);
}

#[test]
fn other_oscs_are_not_buffered() {
    let mut scanner = MarkScanner::new();
    let mut out = Vec::new();
    let mut title = b"\x1b]0;".to_vec();
    title.extend(std::iter::repeat_n(b't', 100_000));
    title.push(0x07);
    scanner.scan(&title, &mut out);
    assert_eq!(out, []);
    assert_eq!(scanner.payload.capacity(), 0);
}

/// What a reader that holds each chunk's undecided bytes until the next
/// one decides them takes for output: every byte but those of the marks
/// and switches, as the full output keeps it.
fn output_of(chunks: &[&[u8]]) -> Vec<u8> {
    let mut scanner = MarkScanner::new();
    let mut events = Vec::new();
    let mut held = Vec::new();
    let mut shown = Vec::new();
    for chunk in chunks {
        events.clear();
        let mut at = 0;
        match scanner.scan(chunk, &mut events) {
            Carry::Output => shown.append(&mut held),
            // Part of the first event, or of the last chunk's mark.
            Carry::Event => held.clear(),
            Carry::St { end } => {
                held.clear();
                at = end;
            }
            Carry::Nothing | Carry::Pending => {}
        }
        for event in &events {
            let (ScanEvent::Mark { start, end, .. } | ScanEvent::AltScreen { start, end, .. }) =
                *event;
            shown.extend_from_slice(&chunk[at..start.max(at)]);
            at = end;
        }
        let until = scanner.undecided().map_or(chunk.len(), |from| from.max(at));
        shown.extend_from_slice(&chunk[at..until]);
        held.extend_from_slice(&chunk[until..]);
    }
    shown.append(&mut held);
    shown
}

#[test]
fn undecided_bytes_are_output_only_once_they_are_no_mark() {
    // Marks ended by BEL, by ESC with its ST, and by the C1 ST; a switch of
    // the alternate screen; and an OSC that is no mark, which is output.
    let whole: &[u8] = b"$ ls\r\n\x1b]133;C\x07one\r\n\x1b]133;D;0\x1b\\\x1b]133;A\x1b\\$ x\r\n\
        \x1b]133;C\x1b\\two\xc2\x9d133;D;1\xc2\x9c\x1b[?1049hfull\x1b[?1049lend\x1b]0;t\x1b\\";
    let expected: &[u8] = b"$ ls\r\none\r\n$ x\r\ntwofullend\x1b]0;t\x1b\\";
    assert_eq!(output_of(&[whole]), expected);
    for cut in 0..=whole.len() {
        let (head, tail) = whole.split_at(cut);
        assert_eq!(output_of(&[head, tail]), expected, "cut at {cut}");
        for second in cut..=whole.len() {
            let (middle, rest) = tail.split_at(second - cut);
            assert_eq!(
                output_of(&[head, middle, rest]),
                expected,
                "cut at {cut} and {second}"
            );
        }
    }
    let singles: Vec<&[u8]> = whole.chunks(1).collect();
    assert_eq!(output_of(&singles), expected, "byte by byte");
}

#[test]
fn an_st_split_from_the_esc_that_ended_its_mark_is_the_mark_s() {
    let mut scanner = MarkScanner::new();
    let mut out = Vec::new();
    assert_eq!(scanner.scan(b"x\x1b]133;C\x1b", &mut out), Carry::Nothing);
    assert_eq!(
        out,
        [ScanEvent::Mark {
            mark: Mark::Output,
            start: 1,
            end: 8
        }]
    );
    // The ESC may start the mark's ST: only the next chunk can say.
    assert_eq!(scanner.undecided(), Some(8));
    out.clear();
    assert_eq!(scanner.scan(b"\\out", &mut out), Carry::St { end: 1 });
    assert_eq!(out, []);
    assert_eq!(scanner.undecided(), None);
    // Followed by anything else, the ESC is output.
    scanner.scan(b"\x1b]133;C\x1b", &mut out);
    out.clear();
    assert_eq!(scanner.scan(b"[1mbold", &mut out), Carry::Output);
    // A sequence that spans a chunk is undecided as a whole.
    out.clear();
    assert_eq!(scanner.scan(b"\x1b]13", &mut out), Carry::Nothing);
    assert_eq!(scanner.undecided(), Some(0));
    assert_eq!(scanner.scan(b"3;", &mut out), Carry::Pending);
    assert_eq!(scanner.undecided(), Some(0));
    assert_eq!(scanner.scan(b"D;0\x07", &mut out), Carry::Event);
    assert!(matches!(
        out[..],
        [ScanEvent::Mark {
            start: 0,
            end: 4,
            ..
        }]
    ));
}

#[test]
fn plain_text_leaves_the_scanner_idle() {
    let mut scanner = MarkScanner::new();
    let mut out = Vec::new();
    scanner.scan("plain text, with é and “quotes” and ±".as_bytes(), &mut out);
    assert_eq!(out, []);
    assert!(scanner.idle());
}

#[test]
fn exit_statuses_parse_as_the_recorder_reads_them() {
    let done = |text: &str| match parse_mark(text.as_bytes()) {
        Some(Mark::Done { exit }) => exit,
        other => panic!("{text}: {other:?}"),
    };
    assert_eq!(done("D;0"), Some(0));
    assert_eq!(done("D;-0"), Some(0));
    assert_eq!(done("D;-123456789"), Some(-123_456_789));
    assert_eq!(done("D;999999999999"), Some(999_999_999));
    assert_eq!(done("D;12;aid=3"), Some(12));
    assert_eq!(done("D"), None);
    assert_eq!(done("D;+1"), None);
    assert_eq!(parse_mark(b""), None);
    assert_eq!(parse_mark(b"a"), None);
}

#[test]
fn bytes_the_decoder_drops_leave_the_payload() {
    assert_eq!(decoded(b"plain"), b"plain");
    // A lone continuation byte, a lead byte cut short, an overlong form, a
    // surrogate, a BOM, and a code point past U+10FFFF.
    assert_eq!(decoded(b"a\x80b\xe2c\xc0\xafd"), b"abcd");
    assert_eq!(
        decoded(b"\xed\xa0\x80x\xef\xbb\xbfy\xf4\x90\x80\x80z"),
        b"xyz"
    );
    assert_eq!(decoded("é“”😀".as_bytes()), "é“”😀".as_bytes());
    // An overlong two-byte form gives its second byte back to be read.
    assert_eq!(decoded(b"\xc1A"), b"A");
}
