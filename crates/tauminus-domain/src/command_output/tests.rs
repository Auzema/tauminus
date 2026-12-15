// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

use crate::hosts::HostId;
use crate::session::SavedHost;
use crate::ssh::{Endpoint, HostName, UserName};

fn size(cols: u16, rows: u16) -> TerminalSize {
    TerminalSize::new(cols, rows).unwrap()
}

fn sample() -> Vec<OutputRecord> {
    vec![
        OutputRecord::Begin {
            at_ms: 1_700_000_000_123,
            size: size(80, 24),
        },
        OutputRecord::Bytes(b"\x1b[31mred\x1b[0m\r\n".to_vec()),
        OutputRecord::Resize(size(132, 40)),
        OutputRecord::Omitted {
            why: Omitted::AltScreen,
            bytes: 4096,
        },
        OutputRecord::Bytes("xin chào\r\n".as_bytes().to_vec()),
        OutputRecord::End {
            at_ms: 1_700_000_001_000,
            exit: Some(-2),
            cut: false,
        },
    ]
}

fn encode(records: &[OutputRecord]) -> Vec<u8> {
    let mut out = Vec::new();
    for record in records {
        encode_record(record, &mut out);
    }
    out
}

fn decode(pieces: &[&[u8]]) -> Result<(Vec<OutputRecord>, bool), DecodeError> {
    let mut decoder = RecordDecoder::new();
    let mut out = Vec::new();
    for piece in pieces {
        decoder.push(piece, &mut out)?;
    }
    Ok((out, decoder.ended()))
}

#[test]
fn output_ids_are_32_lower_case_hex_digits() {
    let id = OutputId::from_random([0xab; 16]);
    assert_eq!(id.as_str(), "abababababababababababababababab");
    assert_eq!(OutputId::parse(id.as_str()), Ok(id));
    for bad in [
        "",
        "ABABABABABABABABABABABABABABABAB",
        "abababababababababababababababa",
        "ababababababababababababababababa",
        "../ababababababababababababababab",
        "ababababababababababababababab/.",
        "gbababababababababababababababab",
    ] {
        assert_eq!(OutputId::parse(bad), Err(OutputIdError), "{bad}");
    }
}

#[test]
fn records_read_back_however_they_are_cut() {
    let records = sample();
    let bytes = encode(&records);
    assert_eq!(decode(&[&bytes]).unwrap(), (records.clone(), true));
    for cut in 0..=bytes.len() {
        let (head, tail) = bytes.split_at(cut);
        assert_eq!(
            decode(&[head, tail]).unwrap(),
            (records.clone(), true),
            "cut at {cut}"
        );
    }
    let singles: Vec<&[u8]> = bytes.chunks(1).collect();
    assert_eq!(decode(&singles).unwrap(), (records, true));
}

#[test]
fn long_output_is_split_into_records() {
    let long = vec![b'x'; MAX_RECORD * 2 + 10];
    let mut bytes = Vec::new();
    encode_output(&long, &mut bytes);
    assert_eq!(bytes.len(), encoded_output_len(long.len()));
    let mut decoder = RecordDecoder::new();
    let mut out = Vec::new();
    let mut begin = Vec::new();
    encode_record(&sample()[0], &mut begin);
    decoder.push(&begin, &mut out).unwrap();
    decoder.push(&bytes, &mut out).unwrap();
    let sizes: Vec<usize> = out
        .iter()
        .filter_map(|r| match r {
            OutputRecord::Bytes(b) => Some(b.len()),
            _ => None,
        })
        .collect();
    assert_eq!(sizes, [MAX_RECORD, MAX_RECORD, 10]);
    assert!(!decoder.ended());
    assert_eq!(encoded_output_len(0), 0);
}

#[test]
fn a_file_cut_short_reads_as_far_as_it_goes() {
    let records = sample();
    let bytes = encode(&records);
    let (read, ended) = decode(&[&bytes[..bytes.len() - 3]]).unwrap();
    assert!(!ended);
    assert_eq!(read, records[..records.len() - 1]);
}

#[test]
fn what_is_not_a_kept_output_does_not_read() {
    let begin = encode(&sample()[..1]);
    // Not starting with a begin record, or one of another version.
    assert_eq!(
        decode(&[&encode(&sample()[1..])]),
        Err(DecodeError::NotOutput)
    );
    let mut other = begin.clone();
    other[HEADER] = FORMAT + 1;
    assert_eq!(decode(&[&other]), Err(DecodeError::NotOutput));
    // An unknown tag, empty output, a length past a record's, a size no
    // terminal has, an unknown omission, a flag that is not one.
    for record in [
        vec![9, 0, 0, 0, 0],
        vec![TAG_BYTES, 0, 0, 0, 0],
        vec![TAG_BYTES, 0xff, 0xff, 0xff, 0xff],
        vec![TAG_RESIZE, 4, 0, 0, 0, 0, 0, 24, 0],
        vec![TAG_RESIZE, 3, 0, 0, 0, 80, 0, 24],
        vec![TAG_OMITTED, 9, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0],
        vec![
            TAG_END, 14, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0,
        ],
    ] {
        let mut bytes = begin.clone();
        bytes.extend_from_slice(&record);
        assert_eq!(decode(&[&bytes]), Err(DecodeError::Malformed), "{record:?}");
    }
    // Anything after the end.
    let mut bytes = encode(&sample());
    bytes.extend(encode(&[OutputRecord::Resize(size(1, 1))]));
    assert_eq!(decode(&[&bytes]), Err(DecodeError::AfterEnd));
}

#[test]
fn a_file_larger_than_any_kept_does_not_read() {
    let mut decoder = RecordDecoder::new();
    let mut out = Vec::new();
    decoder.push(&encode(&sample()[..1]), &mut out).unwrap();
    let mut piece = Vec::new();
    encode_output(&vec![b'y'; MAX_RECORD], &mut piece);
    let mut result = Ok(());
    let mut read = 0u64;
    while result.is_ok() && read <= MAX_OUTPUT_FILE {
        result = decoder.push(&piece, &mut out);
        read += piece.len() as u64;
        out.clear();
    }
    assert_eq!(result, Err(DecodeError::TooLarge));
}

#[test]
fn the_cap_keeps_room_for_head_tail_and_records() {
    assert_eq!(OUTPUT_HEAD + OUTPUT_TAIL, MAX_COMMAND_OUTPUT);
    let records = encoded_output_len(usize::try_from(MAX_COMMAND_OUTPUT).unwrap()) as u64;
    assert!(records + 1024 < MAX_OUTPUT_FILE);
}

fn plain(pieces: &[&[u8]]) -> String {
    let mut carry = PlainCarry::new();
    let mut out = String::new();
    for piece in pieces {
        out.push_str(&plain_text(piece, &mut carry));
    }
    out.push_str(&carry.finish());
    out
}

#[test]
fn plain_text_drops_escapes_and_controls() {
    let output = b"\x1b]0;title\x07\x1b[1;31mred\x1b[0m\tok\r\n\
\x1bP1$r0m\x1b\\after dcs\x1b_apc\x1b\\\r\n\
50%\r\x1b[K100%\x07\x08\r\r\n\
\xc2\x9b2Kc1 csi \xc2\x9d8;;x\xc2\x9clink\x1b(B\x1b=done";
    let expected = "red\tok\nafter dcs\n50%\n100%\nc1 csi linkdone";
    assert_eq!(plain(&[output]), expected);
    for cut in 0..=output.len() {
        let (head, tail) = output.split_at(cut);
        assert_eq!(plain(&[head, tail]), expected, "cut at {cut}");
    }
}

#[test]
fn plain_text_keeps_characters_cut_across_pieces() {
    let text = "đăng nhập “ok” 😀";
    let bytes = text.as_bytes();
    for cut in 0..=bytes.len() {
        let (head, tail) = bytes.split_at(cut);
        assert_eq!(plain(&[head, tail]), text, "cut at {cut}");
    }
    // Bytes that are not UTF-8 go, and a C2 at the very end is not text.
    assert_eq!(plain(&[b"ol\xe9 x", b"\xc2"]), "ol x");
    assert_eq!(plain(&[b"line\r"]), "line\n");
}

fn meta(kind: SessionKind, host: bool) -> SessionMeta {
    let mut meta = SessionMeta::of(kind);
    if host {
        meta.host = Some(SavedHost {
            id: HostId::parse("web").unwrap(),
            identity: None,
            login: Endpoint::new(
                UserName::parse("me").unwrap(),
                HostName::parse("web.example").unwrap(),
                22,
            )
            .unwrap(),
        });
    }
    meta
}

const ON: KeepOutput = KeepOutput {
    enabled: true,
    host_records: true,
    host_own: None,
    prod: false,
};

#[test]
fn only_shell_panes_keep_full_output() {
    for kind in [SessionKind::Local, SessionKind::Ssh, SessionKind::Telnet] {
        assert_eq!(
            keeps_full_output(&meta(kind, false), ON),
            Ok(()),
            "{kind:?}"
        );
    }
    for kind in [SessionKind::Serial, SessionKind::Mosh] {
        assert_eq!(
            keeps_full_output(&meta(kind, false), ON),
            Err(NotKept::Pane),
            "{kind:?}"
        );
    }
    let mut agent = meta(SessionKind::Local, false);
    agent.agent = true;
    assert_eq!(keeps_full_output(&agent, ON), Err(NotKept::Pane));
    let mut tmux = meta(SessionKind::Ssh, true);
    tmux.tmux_client = true;
    assert_eq!(keeps_full_output(&tmux, ON), Err(NotKept::Pane));
    assert!(pane_keeps_output(&meta(SessionKind::Telnet, false)));
    assert!(!pane_keeps_output(&agent));
}

#[test]
fn a_telnet_pane_answers_to_its_hosts_choices() {
    // Its session carries no saved host, but it always has one.
    let telnet = meta(SessionKind::Telnet, false);
    assert!(telnet.host.is_none());
    let unrecorded = KeepOutput {
        host_records: false,
        ..ON
    };
    assert_eq!(
        keeps_full_output(&telnet, unrecorded),
        Err(NotKept::HostHistoryOff)
    );
    let prod = KeepOutput { prod: true, ..ON };
    assert_eq!(keeps_full_output(&telnet, prod), Err(NotKept::Prod));
    assert_eq!(
        keeps_full_output(
            &telnet,
            KeepOutput {
                host_own: Some(true),
                ..prod
            }
        ),
        Ok(())
    );
}

#[test]
fn settings_and_the_host_decide_the_rest() {
    let local = meta(SessionKind::Local, false);
    let host = meta(SessionKind::Ssh, true);
    let off = KeepOutput {
        enabled: false,
        ..ON
    };
    assert_eq!(keeps_full_output(&local, off), Err(NotKept::Disabled));
    assert_eq!(keeps_full_output(&host, off), Err(NotKept::Disabled));
    // A host that records no history keeps no output; a local shell has no
    // host to ask.
    let unrecorded = KeepOutput {
        host_records: false,
        ..ON
    };
    assert_eq!(
        keeps_full_output(&host, unrecorded),
        Err(NotKept::HostHistoryOff)
    );
    assert_eq!(keeps_full_output(&local, unrecorded), Ok(()));
    // Prod: only when the host's own choice is on, not an inherited one.
    let prod = KeepOutput { prod: true, ..ON };
    assert_eq!(keeps_full_output(&host, prod), Err(NotKept::Prod));
    assert_eq!(
        keeps_full_output(
            &host,
            KeepOutput {
                host_own: Some(false),
                ..prod
            }
        ),
        Err(NotKept::Prod)
    );
    assert_eq!(
        keeps_full_output(
            &host,
            KeepOutput {
                host_own: Some(true),
                ..prod
            }
        ),
        Ok(())
    );
}
