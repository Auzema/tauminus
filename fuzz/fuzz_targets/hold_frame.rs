// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The frames between a session holder and the app, read by both from a peer
//! that is not trusted (ADR 0053).

#![no_main]

use libfuzzer_sys::fuzz_target;
use tauminus_domain::hold::{Decoder, Frame, Launch};

fn frames(chunks: impl Iterator<Item = Vec<u8>>) -> (Vec<Frame>, bool) {
    let mut decoder = Decoder::default();
    let mut frames = Vec::new();
    for chunk in chunks {
        decoder.push(&chunk);
        loop {
            match decoder.next_frame() {
                Ok(Some(frame)) => frames.push(frame),
                Ok(None) => break,
                Err(_) => return (frames, false),
            }
        }
    }
    (frames, true)
}

fuzz_target!(|data: &[u8]| {
    let whole = frames(std::iter::once(data.to_vec()));
    let parts = frames(data.chunks(7).map(<[u8]>::to_vec));
    assert_eq!(whole, parts, "how the bytes are cut does not matter");
    // What was understood is said again in the same way.
    for frame in whole.0 {
        let again = frames(std::iter::once(frame.encode()));
        assert_eq!(again, (vec![frame], true));
    }
    let _ = Launch::decode(data);
});
