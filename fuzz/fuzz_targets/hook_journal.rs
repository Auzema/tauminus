// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![no_main]

use libfuzzer_sys::fuzz_target;
use tauminus_agents::journal::{Decoder, Watched};
use tauminus_domain::HostRef;
use tauminus_domain::agent_launch::LaunchToken;

fuzz_target!(|data: &[u8]| {
    let watched = Watched::default();
    if let Ok(token) = LaunchToken::parse("00000000000000000000000000000001") {
        watched.watch(token);
    }
    let mut decoder = Decoder::new(HostRef::Local, watched.clone(), None);
    let mut out = Vec::new();
    decoder.feed(b"{\"generation\":1}\n", &mut out);
    decoder.feed(data, &mut out);

    out.clear();
    let mut chunked = Decoder::new(HostRef::Local, watched, None);
    for chunk in data.chunks(17) {
        chunked.feed(chunk, &mut out);
    }
});
