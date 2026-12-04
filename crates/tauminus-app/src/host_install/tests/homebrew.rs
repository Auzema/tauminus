// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A Mac whose only manager is Homebrew gets the manual way and nothing else (ADR 0043,
//! amended): Homebrew's dry run is not side-effect free, so nothing of it is run while a plan is
//! built, and nothing installs through it.

use super::*;

const MAC: &str =
    "uid\t501\t\nuser\tme\t\nos\tDarwin\t\nmanager\tbrew\t/opt/homebrew/bin/brew\nsudo\tno\t\n";

#[tokio::test]
async fn a_homebrew_host_with_no_tmux_gets_the_manual_command_and_the_host_sees_only_the_facts_read()
 {
    for (name, facts) in [
        ("the prefix owner", MAC.to_owned()),
        ("root", MAC.replace("uid\t501", "uid\t0")),
    ] {
        let r = rig(&facts).checked().await;
        // What the host has seen of the check that seeded the inventory.
        let before = locked(&r.host.seen).len();
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.refusal, Refusal::HomebrewManual, "{name}");
        assert_eq!(
            refused.manual.as_deref(),
            Some("brew install tmux"),
            "{name}"
        );
        // The reason names the owner and says it is not run through sudo.
        let message = refused.refusal.message();
        assert!(
            message.contains("owner of the Homebrew prefix"),
            "{message}"
        );
        assert!(message.contains("not through sudo"), "{message}");
        // The only thing planning sent is the read of the host: no brew command of any kind.
        let after: Vec<Seen> = locked(&r.host.seen)[before..].to_vec();
        assert_eq!(after, vec![Seen::Facts], "{name}");
        assert_eq!(r.host.steps_run().len(), 0, "{name}");
        assert!(
            locked(&r.host.requests)
                .iter()
                .all(|q| !q.argv.iter().any(|w| w.ends_with("/brew"))),
            "{name}: a brew command was sent"
        );
        // Nothing is offered or held.
        assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle, "{name}");
    }
}
