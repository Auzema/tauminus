// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Why a check of the agent CLIs on a host could not run, with no I/O.

/// Each refusal has a fixed message, so no text a host printed can become a reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The saved host changed while it was checked.
    HostChanged,
    /// Another check is running on this host.
    InProgress,
    /// The link is not Connected.
    NoLiveLink,
    /// The host's facts could not be read or kept.
    ProbeFailed,
}

impl Refusal {
    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::HostChanged => "The saved host changed. Check it again.",
            Self::InProgress => "A check is already running on this host.",
            Self::NoLiveLink => "The host is not connected.",
            Self::ProbeFailed => "The host could not be checked.",
        }
    }
}

/// The login binding a check runs under (`None` for This computer).
pub type Binding = Option<String>;
