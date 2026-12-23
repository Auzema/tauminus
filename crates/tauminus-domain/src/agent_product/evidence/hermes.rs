// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// HermesAgent's adapter evidence (#1061). No process adapter verifies its runs
// yet: a slot with a `Presence` and its cases makes it observed.

pub(super) static EVIDENCE: Evidence = Evidence {
    product: AgentProduct::HermesAgent,
    presence: None,
    results: &[Outcome {
        os: Platform::Windows,
        os_version: "11 Pro 10.0.26300",
        version: "1.0.8 (2026.9.24, stable)",
        inventory: Verdict::Native("found by the app's host scan (#1099)"),
        presence: Verdict::Unsupported(
            "no verified adapter yet: its foreground key shows a badge, never a run",
        ),
        activity: Verdict::Blocked("activity evidence is #1049's; Unknown until then"),
    }],
};
