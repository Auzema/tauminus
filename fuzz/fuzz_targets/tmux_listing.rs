// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![no_main]

use libfuzzer_sys::fuzz_target;
use tauminus_app::inventory::SessionScanner;
use tauminus_app::ports::ExecOutput;
use tauminus_domain::{ControlParser, HostRef, OsFamily};
use tauminus_runtime::TmuxScanner;

fuzz_target!(|data: &[u8]| {
    let output = ExecOutput {
        code: Some(0),
        post_pin_error: None,
        stdout: data.to_vec(),
        stderr: Vec::new(),
        truncated: false,
        stopped_at_cap: false,
    };
    let _ = TmuxScanner.parse(&HostRef::Local, OsFamily::Posix, &output);

    let mut control = ControlParser::default();
    let _ = control.push(data);
});
