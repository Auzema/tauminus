// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Mode, ModeScanner, Modes, Switch};

const ALT: Mode = Mode::AltScreen;
const PASTE: Mode = Mode::BracketedPaste;
const KEYS: Mode = Mode::Keyboard;

fn on(mode: Mode) -> Switch {
    Switch { mode, on: true }
}

fn off(mode: Mode) -> Switch {
    Switch { mode, on: false }
}

fn scan(bytes: &[u8]) -> Vec<Switch> {
    let mut scanner = ModeScanner::new();
    let mut out = Vec::new();
    scanner.scan(bytes, &mut out);
    out.into_iter().map(|(_, switch)| switch).collect()
}

/// Feeds `chunks` one after another; the switches with their offsets.
fn scan_chunks(chunks: &[&[u8]]) -> Vec<(usize, Switch)> {
    let mut scanner = ModeScanner::new();
    let mut all = Vec::new();
    for chunk in chunks {
        let mut out = Vec::new();
        scanner.scan(chunk, &mut out);
        all.extend(out);
    }
    all
}

/// The same bytes cut at every place, and byte by byte, find the same
/// switches as whole.
fn scan_split(bytes: &[u8]) -> Vec<Switch> {
    let whole = scan(bytes);
    for cut in 0..=bytes.len() {
        let mut scanner = ModeScanner::new();
        let mut out = Vec::new();
        scanner.scan(&bytes[..cut], &mut out);
        scanner.scan(&bytes[cut..], &mut out);
        let out: Vec<_> = out.into_iter().map(|(_, switch)| switch).collect();
        assert_eq!(out, whole, "cut at {cut} of {bytes:?}");
    }
    let mut scanner = ModeScanner::new();
    let mut out = Vec::new();
    for byte in bytes {
        scanner.scan(std::slice::from_ref(byte), &mut out);
    }
    let out: Vec<_> = out.into_iter().map(|(_, switch)| switch).collect();
    assert_eq!(out, whole, "byte by byte: {bytes:?}");
    whole
}

#[test]
fn reads_the_alternate_screen_and_bracketed_paste() {
    assert_eq!(scan_split(b"\x1b[?1049h"), [on(ALT)]);
    assert_eq!(scan_split(b"\x1b[?1049l"), [off(ALT)]);
    assert_eq!(scan_split(b"\x1b[?47h\x1b[?1047l"), [on(ALT), off(ALT)]);
    assert_eq!(scan_split(b"text\x1b[?2004htext"), [on(PASTE)]);
    assert_eq!(scan_split(b"\x1b[?2004l"), [off(PASTE)]);
    // Several modes in one sequence, in their order.
    assert_eq!(scan_split(b"\x1b[?1;2004;1049h"), [on(PASTE), on(ALT)]);
    // A sub-parameter does not change its parameter.
    assert_eq!(scan_split(b"\x1b[?2004:7h"), [on(PASTE)]);
}

#[test]
fn reads_keyboard_protocols() {
    // kitty: push, set, pop.
    assert_eq!(scan_split(b"\x1b[>1u"), [on(KEYS)]);
    assert_eq!(scan_split(b"\x1b[>0u"), [off(KEYS)]);
    assert_eq!(scan_split(b"\x1b[=5u"), [on(KEYS)]);
    assert_eq!(scan_split(b"\x1b[=0;1u"), [off(KEYS)]);
    assert_eq!(scan_split(b"\x1b[=1;2u"), [on(KEYS)]);
    // Adding no flags, or clearing some, says nothing.
    assert_eq!(scan_split(b"\x1b[=0;2u\x1b[=1;3u"), []);
    assert_eq!(scan_split(b"\x1b[<u"), [off(KEYS)]);
    // modifyOtherKeys, as the agent CLIs send it.
    assert_eq!(scan_split(b"\x1b[>4;2m"), [on(KEYS)]);
    assert_eq!(scan_split(b"\x1b[>4;0m"), [off(KEYS)]);
    assert_eq!(scan_split(b"\x1b[>4m"), [off(KEYS)]);
}

#[test]
fn leaves_modes_a_shell_may_turn_on_at_its_prompt() {
    // Focus reporting, mouse, synchronized output, cursor, application
    // keypad, a kitty query and SGR.
    for bytes in [
        &b"\x1b[?1004h"[..],
        b"\x1b[?1000h\x1b[?1006h",
        b"\x1b[?2026h\x1b[?2026l",
        b"\x1b[?25l\x1b[?1h\x1b=",
        b"\x1b[?u",
        b"\x1b[>5m\x1b[1;31m",
        b"\x1b[2004h",
        b"\x1b[>c",
    ] {
        assert_eq!(scan_split(bytes), [], "{bytes:?}");
    }
}

#[test]
fn reads_a_c1_csi() {
    assert_eq!(scan_split(b"\xc2\x9b?2004h"), [on(PASTE)]);
    // A printable character after C2 is text, not a control.
    assert_eq!(scan_split(b"\xc2\xa0\x1b[?1049h"), [on(ALT)]);
}

#[test]
fn abandons_what_xterm_abandons() {
    // CAN and SUB end a CSI; ESC ends it and starts the next.
    assert_eq!(scan_split(b"\x1b[?20\x1804h"), []);
    assert_eq!(scan_split(b"\x1b[?20\x1a04h"), []);
    assert_eq!(scan_split(b"\x1b[?20\x1b[?1049h"), [on(ALT)]);
    // A C0 control inside runs and the CSI goes on.
    assert_eq!(scan_split(b"\x1b[?20\n04h"), [on(PASTE)]);
    // Any other C1 control ends it.
    assert_eq!(scan_split(b"\x1b[?20\xc2\x8404h"), []);
    // A prefix after a parameter, or an intermediate, makes it another
    // sequence.
    assert_eq!(scan_split(b"\x1b[2004?h"), []);
    assert_eq!(scan_split(b"\x1b[?2004$p"), []);
    assert_eq!(scan_split(b"\x1b[?2004 h"), []);
    // A string's body is never a CSI.
    assert_eq!(scan_split(b"\x1b]0;[?1049h\x07"), []);
    assert_eq!(scan_split(b"\x1bP[?1049h\x1b\\"), []);
}

#[test]
fn a_reset_turns_every_mode_off() {
    assert_eq!(scan_split(b"\x1bc"), [off(ALT), off(PASTE), off(KEYS)]);
    // `ESC ( c` is not one.
    assert_eq!(scan_split(b"\x1b(c"), []);
    // A soft reset (DECSTR) turns bracketed paste off only.
    assert_eq!(scan_split(b"\x1b[!p"), [off(PASTE)]);
    assert_eq!(scan_split(b"\x1b[?!p\x1b[!!p\x1b[!1p\x1b[$p"), []);
}

#[test]
fn an_escape_goes_on_past_controls_and_del() {
    // As xterm.js: C0 controls run and DEL is ignored inside an escape.
    assert_eq!(scan_split(b"\x1b\x7f[?1049h"), [on(ALT)]);
    assert_eq!(scan_split(b"\x1b\r[?2004h"), [on(PASTE)]);
    assert_eq!(scan_split(b"\x1b\x7fc"), [off(ALT), off(PASTE), off(KEYS)]);
    // An ESC then a C1 CSI starts the CSI.
    assert_eq!(scan_split(b"\x1b\xc2\x9b?2004h"), [on(PASTE)]);
}

#[test]
fn drops_parameters_past_the_limit() {
    let mut bytes = b"\x1b[?".to_vec();
    for _ in 0..super::MAX_PARAMS {
        bytes.extend_from_slice(b"1;");
    }
    bytes.extend_from_slice(b"2004h");
    assert_eq!(scan_split(&bytes), []);
    // The last parameter that fits is still read.
    let mut bytes = b"\x1b[?".to_vec();
    for _ in 1..super::MAX_PARAMS {
        bytes.extend_from_slice(b"1;");
    }
    bytes.extend_from_slice(b"2004h");
    assert_eq!(scan_split(&bytes), [on(PASTE)]);
    // A huge parameter saturates and is no mode.
    assert_eq!(scan_split(b"\x1b[?99999999999999h"), []);
}

#[test]
fn modes_say_when_one_turns_on() {
    let mut modes = Modes::default();
    assert!(!modes.any());
    assert!(modes.apply(on(PASTE)));
    assert!(!modes.apply(on(PASTE)), "already on");
    assert!(modes.any());
    assert!(!modes.apply(off(PASTE)));
    assert!(modes.apply(on(PASTE)), "on again");
    assert!(modes.apply(on(ALT)));
    assert!(modes.apply(on(KEYS)));
    assert_eq!(
        modes,
        Modes {
            alt_screen: true,
            bracketed_paste: true,
            keyboard: true
        }
    );
}

#[test]
fn gives_the_offset_after_each_switch() {
    assert_eq!(
        scan_chunks(&[b"ab\x1b[?2004hcd\x1b[?1049l"]),
        [(10, on(PASTE)), (20, off(ALT))]
    );
    // A switch that began in the chunk before ends in this one.
    assert_eq!(scan_chunks(&[b"x\x1b[?20", b"04hy"]), [(3, on(PASTE))]);
    assert_eq!(scan_chunks(&[b"x\xc2", b"\x9b?2004h"]), [(7, on(PASTE))]);
    assert_eq!(
        scan_chunks(&[b"\x1bc"]),
        [(2, off(ALT)), (2, off(PASTE)), (2, off(KEYS))]
    );
}
