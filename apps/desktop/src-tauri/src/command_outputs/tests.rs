// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn gathered(format: OutputFormatSpec, records: &[OutputRecord]) -> Vec<u8> {
    let mut gather = Gather::new(format);
    for record in records {
        gather.push(record);
    }
    gather.finish()
}

fn records() -> Vec<OutputRecord> {
    vec![
        OutputRecord::Begin {
            at_ms: 1,
            size: TerminalSize::new(80, 24).unwrap(),
        },
        OutputRecord::Bytes(b"\x1b[31mred\x1b[0m\r\nline\xc2".to_vec()),
        OutputRecord::Bytes(b"\xa0two\r\n".to_vec()),
        OutputRecord::Omitted {
            why: Omitted::Cap,
            bytes: 3 << 20,
        },
        OutputRecord::Bytes(b"tail\r\n".to_vec()),
        OutputRecord::End {
            at_ms: 2,
            exit: Some(1),
            cut: true,
        },
    ]
}

#[test]
fn text_has_no_escapes_and_says_what_was_left_out() {
    let text = String::from_utf8(gathered(OutputFormatSpec::Text, &records())).unwrap();
    assert_eq!(
        text,
        "red\nline\u{a0}two\n\n[3.0 MiB not kept: output past 64 MiB keeps its last 1 MiB]\ntail\n"
    );
}

#[test]
fn raw_keeps_the_escapes_in_order() {
    let raw = gathered(OutputFormatSpec::Raw, &records());
    let expected = [
        &b"\x1b[31mred\x1b[0m\r\nline\xc2\xa0two\r\n"[..],
        b"\x1b[0m\r\n[3.0 MiB not kept: output past 64 MiB keeps its last 1 MiB]\r\n",
        b"tail\r\n",
    ]
    .concat();
    assert_eq!(raw, expected);
}

#[test]
fn records_read_back_as_they_were() {
    let encoded = gathered(OutputFormatSpec::Records, &records());
    let mut decoder = tauminus_domain::command_output::RecordDecoder::new();
    let mut out = Vec::new();
    decoder.push(&encoded, &mut out).unwrap();
    assert!(decoder.ended());
    assert_eq!(out, records());
}

#[test]
fn sizes_read_plainly() {
    assert_eq!(size_text(512), "512 B");
    assert_eq!(size_text(1536), "1.5 KiB");
    assert_eq!(size_text(5 << 20), "5.0 MiB");
    assert_eq!(
        left_out(Omitted::AltScreen, 2048),
        "[2.0 KiB of full-screen output not kept]"
    );
    assert_eq!(
        left_out(Omitted::Behind, 10),
        "[10 B not kept: the disk fell behind]"
    );
}
