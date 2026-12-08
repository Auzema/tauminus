// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Binary wrapper for `tauminus-guard`.

use std::process::ExitCode;

fn main() -> ExitCode {
    tauminus_guard::main_entry()
}
