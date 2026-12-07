// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The tmux inventory scan (spec 6.1, ADR 0044).
//!
//! One exec call runs [`SCAN_SCRIPT`], a fixed script with no host-derived
//! text. It runs `tmux` once with three listings joined by separator lines:
//!
//! ```text
//! S ... / D ...        sessions and their start directories
//! =W=
//! W ...                windows
//! =P=
//! P ... / Q ...        panes: current directory and start directory
//! ```
//!
//! Free text goes last on a line (a name, a path), so no field can split a
//! record, and tmux prints a control character in a name as an escape such as
//! `\t` or `\033`. The script's own lines start with `#`: `#version` and one
//! `#end <exit status> <kind>` trailer, printed after tmux ended. The kind is
//! `ok`, `absent` (tmux is not installed), `noserver` (the documented "no
//! server running" status with its exact text) or `error`.
//!
//! The command goes through the login shell of the host as one plain word, as
//! the preflight scripts do (`tauminus_app::host_access` wire layer), so the
//! script may hold quotes, backslashes and newlines.

mod parse;

use tauminus_app::inventory::{Reason, ScanFacts, SessionScanner};
use tauminus_app::ports::ExecOutput;
use tauminus_domain::{HostRef, OsFamily};

/// The fixed script. The app's wire test includes this same file, so what it
/// sends through the lease is what runs here.
pub const SCAN_SCRIPT: &str = include_str!("tmux/scan.sh");

/// `S` (or `A` for a candidate agent): server pid, server start time, session id, created, windows,
/// attached clients, name.
pub const FORMAT_SESSIONS: &str = "#{?#{==:#{n:#{TAUMINUS_AGENT}},32},A,S} #{pid} #{start_time} #{session_id} #{session_created} #{session_windows} #{session_attached} #{session_name}";
/// `D`: session id, the directory the session started in.
pub const FORMAT_SESSION_PATHS: &str = "D #{session_id} #{session_path}";
/// `W`: session id, window id, index, panes, name.
pub const FORMAT_WINDOWS: &str =
    "W #{session_id} #{window_id} #{window_index} #{window_panes} #{window_name}";
/// `P`: session id, window id, window index, pane index, pane id, pane pid,
/// dead, current directory. One line per pane per membership of its window.
pub const FORMAT_PANES: &str = "P #{session_id} #{window_id} #{window_index} #{pane_index} #{pane_id} #{pane_pid} #{pane_dead} #{pane_current_path}";
/// `Q`: pane id, the directory the pane started in.
pub const FORMAT_PANE_STARTS: &str = "Q #{pane_id} #{pane_start_path}";

/// Scans the default tmux server of the account.
#[derive(Debug, Clone, Copy, Default)]
pub struct TmuxScanner;

impl SessionScanner for TmuxScanner {
    fn argv(&self, family: OsFamily) -> Option<Vec<String>> {
        // The script is POSIX. A Windows host's shell is unknown.
        (family == OsFamily::Posix).then(|| vec!["sh".into(), "-c".into(), SCAN_SCRIPT.into()])
    }

    fn parse(
        &self,
        host: &HostRef,
        family: OsFamily,
        output: &ExecOutput,
    ) -> Result<ScanFacts, Reason> {
        parse::parse(host, family, output)
    }
}

#[cfg(test)]
mod tests;
