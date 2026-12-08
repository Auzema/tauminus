// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![no_main]

use libfuzzer_sys::fuzz_target;
use tauminus_domain::osc_status::OscScanner;

fuzz_target!(|data: &[u8]| {
    let mut whole = OscScanner::new();
    let _ = whole.feed(data);

    let mut split = OscScanner::new();
    for chunk in data.chunks(7) {
        let _ = split.feed(chunk);
    }
});
