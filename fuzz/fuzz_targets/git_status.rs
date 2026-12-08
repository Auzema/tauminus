// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![no_main]

use libfuzzer_sys::fuzz_target;
use tauminus_domain::git_status::{parse_numstat_z, parse_status, parse_unified_diff};

fuzz_target!(|data: &[u8]| {
    let _ = parse_status(data, false);
    let _ = parse_status(data, true);
    let _ = parse_numstat_z(data);
    let _ = parse_unified_diff("a/file.rs", data);
});
