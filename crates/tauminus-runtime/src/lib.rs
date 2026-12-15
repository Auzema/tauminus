// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Runtimes that keep a session alive on a host (ADR 0044). Today: tmux.
//!
//! [`TmuxScanner`] gives the inventory (`tauminus_app::inventory`) the one
//! command of a scan and reads its output. It never runs anything itself:
//! the use case runs the command through `HostExec` on a lease pinned to the
//! host's login, with the deadline and the output bound.

mod tmux;
pub mod watch;

pub use tmux::{
    FORMAT_PANE_STARTS, FORMAT_PANES, FORMAT_SESSION_PATHS, FORMAT_SESSIONS, FORMAT_WINDOWS,
    SCAN_SCRIPT, TmuxScanner,
};
