// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The scoped Homebrew install of ADR 0043: the owner of the prefix runs it, never root, after a
//! dry run whose list is the approved scope.

use super::*;

const MAC: &str = "uid\t501\t\nuser\tme\t\nos\tDarwin\t\nmanager\tbrew\t/opt/homebrew/bin/brew\nbrewprefix\t/opt/homebrew\tyes\nsudo\tno\t\n";
/// Homebrew 7's own dry run: the requested formula, then the dependencies it still misses.
const DRY: &str = "==> Would install 1 formula:\ntmux 3.5a (500B)\n==> Would install 2 dependencies for tmux:\nlibevent  2.1.12\nutf8proc  2.9.0\n";

fn outcome_of(status: &StatusView) -> Outcome {
    status
        .outcome
        .as_ref()
        .map(|o| o.outcome.clone())
        .expect("an ended install")
}

fn is_dry_run(words: &[String]) -> bool {
    words.iter().any(|w| w == "--dry-run")
}

/// Answers Homebrew's reads: `dry` for the dry run, `installed` for the formulae list, and a
/// clean exit for the install.
fn brew(r: &Rig, dry: &'static str, installed: &'static str) {
    r.host.on_step(move |words| {
        if is_dry_run(words) {
            Reply::Exit(0, dry)
        } else if words.iter().any(|w| w == "list") {
            Reply::Exit(0, installed)
        } else {
            Reply::Exit(0, "")
        }
    });
}

fn installs_run(r: &Rig) -> Vec<Vec<String>> {
    r.host
        .steps_run()
        .into_iter()
        .filter(|w| !is_dry_run(w) && !w.iter().any(|x| x == "list"))
        .collect()
}

#[tokio::test]
async fn the_owner_of_the_prefix_installs_with_a_dry_run_scope_and_never_as_root() {
    let r = rig(MAC).checked().await;
    brew(&r, DRY, "git\nwget\n");
    let plan = r.plan().await.unwrap();
    // The account, the permission and the commands of the ADR: no sudo anywhere, the two
    // variables on both, the dry run first.
    assert_eq!(plan.account, "me (uid 501)");
    assert!(
        plan.permission
            .contains("owner of the Homebrew prefix, never as root")
    );
    assert_eq!(plan.commands.len(), 2);
    assert!(plan.commands.iter().all(|c| !c.contains("sudo")));
    assert!(plan.commands[0].contains("'install' '--dry-run' '--force-bottle' 'tmux'"));
    assert!(plan.commands[1].ends_with("'install' '--force-bottle' 'tmux'"));
    for command in &plan.commands {
        assert!(command.contains("HOMEBREW_NO_INSTALL_UPGRADE=1"));
        assert!(command.contains("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1"));
        assert!(command.contains("HOMEBREW_NO_AUTO_UPDATE=1"));
    }
    // Building the plan ran the dry run and the list of formulae: both with no auto-update, so
    // opening the plan changed nothing on the host.
    let planning: Vec<_> = locked(&r.host.requests)
        .iter()
        .filter(|q| q.argv.iter().any(|w| w == "brew" || w.ends_with("/brew")))
        .map(|q| q.argv.clone())
        .collect();
    assert_eq!(planning.len(), 2, "{planning:?}");
    for argv in planning {
        assert!(
            argv.iter().any(|w| w == "HOMEBREW_NO_AUTO_UPDATE=1"),
            "{argv:?}"
        );
        // And the variable that would force an update of the index anyway is removed.
        let at = argv.iter().position(|w| w == "-u").expect("env -u");
        assert_eq!(argv[at + 1], "HOMEBREW_FORCE_API_AUTO_UPDATE", "{argv:?}");
    }
    // The approved scope and the compile warning are in what the person confirms.
    assert!(
        plan.changes.contains("libevent, tmux, utf8proc"),
        "{}",
        plan.changes
    );
    assert!(plan.changes.contains("compile a formula from source"));
    assert!(plan.changes.contains("10 minute deadline"));
    r.host.set_runtimes(Ok(TMUX_34));
    let status = r.run(&plan.id).await.unwrap();
    assert!(status.ready, "{status:?}");
    let writes = installs_run(&r);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0][0], "env");
    assert!(writes[0].iter().all(|w| w != "sudo"));
}

#[tokio::test]
async fn a_scope_with_another_formula_or_a_wider_dry_run_is_refused_with_the_manual_way() {
    let cases: [(&str, &str, &str); 3] = [
        // libevent is installed already: Homebrew would change an installed dependency.
        ("installed dependency", DRY, "libevent\n"),
        // The dry run would also upgrade something.
        (
            "upgrade",
            "==> Would install 1 formula:\ntmux 3.5a\n==> Would upgrade 1 formula:\nopenssl 1.0 -> 1.1\n",
            "",
        ),
        // tmux is not in the list at all.
        (
            "no tmux",
            "==> Would install 1 formula:\nlibevent 2.1.12\n",
            "",
        ),
    ];
    for (name, dry, installed) in cases {
        let r = rig(MAC).checked().await;
        brew(&r, dry, installed);
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.refusal, Refusal::HomebrewScope, "{name}");
        assert_eq!(
            refused.manual.as_deref(),
            Some("brew install tmux"),
            "{name}"
        );
        assert_eq!(installs_run(&r).len(), 0, "{name}");
        assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle, "{name}");
    }
    // Output this reader does not know is a failed probe, never a scope.
    let r = rig(MAC).checked().await;
    brew(
        &r,
        "Warning: tmux 3.4 is already installed and up-to-date.\n",
        "",
    );
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::ProbeFailed);
}

#[tokio::test]
async fn no_usable_homebrew_is_refused_for_a_foreign_prefix_and_for_root() {
    let foreign = MAC.replace("/opt/homebrew\tyes", "/opt/homebrew\tno");
    let root = MAC.replace("uid\t501", "uid\t0");
    for (name, facts) in [("foreign prefix", foreign), ("root", root)] {
        let r = rig(&facts).checked().await;
        brew(&r, DRY, "");
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.refusal, Refusal::NoUsableHomebrew, "{name}");
        assert!(refused.manual.is_some(), "{name}");
        assert!(
            r.host.steps_run().is_empty(),
            "{name}: not even the dry run"
        );
    }
}

#[tokio::test]
async fn a_scope_that_changes_after_the_approval_runs_no_install() {
    // The dry run is read when the plan is built, at the claim, and as the first step. A list
    // that differs at the claim, or at the step, stops the run before the install command.
    for (name, change_at) in [("claim", 2usize), ("first step", 3usize)] {
        let r = rig(MAC).checked().await;
        let reads = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&reads);
        r.host.on_step(move |words| {
            if is_dry_run(words) {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if n == change_at {
                    Reply::Exit(
                        0,
                        "==> Would install 1 formula:\ntmux 3.5a\n==> Would install 1 dependency for tmux:\nlibevent  2.1.12\n",
                    )
                } else {
                    Reply::Exit(0, DRY)
                }
            } else {
                Reply::Exit(0, "")
            }
        });
        let plan = r.plan().await.unwrap();
        let status = r.run(&plan.id).await.unwrap();
        assert_eq!(
            outcome_of(&status),
            Outcome::Rejected(Difference::Scope),
            "{name}"
        );
        assert!(
            installs_run(&r).is_empty(),
            "{name}: the install command ran"
        );
        assert!(!status.ready);
    }
}

#[tokio::test]
async fn a_guarded_host_asks_for_its_name_before_a_homebrew_install() {
    let r = rig(MAC).checked().await;
    brew(&r, DRY, "");
    *locked(&r.guard.read) = Ok(GuardRead {
        label: "mac-mini".into(),
        confirm_name: Some("mac-mini".into()),
        revision: 3,
    });
    let plan = r.plan().await.unwrap();
    assert_eq!(plan.confirm_name.as_deref(), Some("mac-mini"));
    let refused = r
        .installs
        .run(&r.web, &plan.id, Some("mac"), &*r.events)
        .await
        .unwrap_err();
    assert_eq!(refused, Refusal::NameMismatch);
    assert_eq!(installs_run(&r).len(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_homebrew_install_is_judged_by_the_accounts_own_processes() {
    let r = rig(MAC).checked().await;
    brew(&r, DRY, "");
    let plan = r.plan().await.unwrap();
    // The install hangs; a cancel asks the host whether anything is left.
    r.host.on_step(|words| {
        if is_dry_run(words) {
            Reply::Exit(0, DRY)
        } else if words.iter().any(|w| w == "list") {
            Reply::Exit(0, "")
        } else {
            Reply::Hang
        }
    });
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    let asked: Vec<_> = locked(&r.host.requests)
        .iter()
        .filter_map(|q| q.argv.get(2).cloned())
        .collect();
    assert!(
        asked.contains(&facts::idle_script(false)),
        "an own-process check"
    );
    assert!(!asked.contains(&facts::idle_script(true)), "no root check");
}

#[tokio::test]
async fn a_prefix_missing_what_the_install_check_would_create_runs_no_dry_run() {
    // Homebrew's own preflight check creates missing directories, so a dry run in this prefix
    // would change the host before approval. The refusal comes first, and nothing is run.
    let incomplete = MAC.replace("/opt/homebrew\tyes", "/opt/homebrew\tmissing");
    let r = rig(&incomplete).checked().await;
    brew(&r, DRY, "");
    let refused = r.plan().await.unwrap_err();
    assert_eq!(refused.refusal, Refusal::HomebrewPrefix);
    assert_eq!(refused.manual.as_deref(), Some("brew install tmux"));
    assert_eq!(r.host.steps_run().len(), 0, "the dry run was run");
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle);
}

#[tokio::test]
async fn every_homebrew_command_a_plan_runs_carries_the_no_cleanup_variable() {
    let r = rig(MAC).checked().await;
    brew(&r, DRY, "");
    let plan = r.plan().await.unwrap();
    r.host.set_runtimes(Ok(TMUX_34));
    r.run(&plan.id).await.unwrap();
    // The dry run and the list built the plan, then the run repeated the dry run and installed.
    let brews: Vec<Vec<String>> = locked(&r.host.requests)
        .iter()
        .filter(|q| q.argv.iter().any(|w| w.ends_with("/brew")))
        .map(|q| q.argv.clone())
        .collect();
    assert!(brews.len() >= 4, "{brews:?}");
    for argv in brews {
        for variable in [
            "HOMEBREW_NO_AUTO_UPDATE=1",
            "HOMEBREW_NO_INSTALL_CLEANUP=1",
            "HOMEBREW_NO_INSTALL_UPGRADE=1",
        ] {
            assert!(argv.iter().any(|w| w == variable), "{variable} in {argv:?}");
        }
    }
}

#[tokio::test]
async fn a_cache_without_the_package_index_runs_no_dry_run_and_a_warm_one_plans() {
    // Cold: Homebrew would download its index and write it into the cache while the plan is
    // built, before anyone approved. The refusal comes first and nothing is sent.
    let cold = MAC.replace("/opt/homebrew\tyes", "/opt/homebrew\tcold");
    let r = rig(&cold).checked().await;
    brew(&r, DRY, "");
    let refused = r.plan().await.unwrap_err();
    assert_eq!(refused.refusal, Refusal::HomebrewCache);
    assert_eq!(refused.manual.as_deref(), Some("brew install tmux"));
    assert!(
        refused.refusal.message().contains("download and write"),
        "{}",
        refused.refusal.message()
    );
    assert_eq!(r.host.steps_run().len(), 0, "a brew command was sent");
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle);
    // Warm: the index is there, and the plan is built from the dry run.
    let r = rig(MAC).checked().await;
    brew(&r, DRY, "");
    let plan = r.plan().await.unwrap();
    assert_eq!(plan.commands.len(), 2);
    assert!(plan.commands[0].contains("'-u' 'HOMEBREW_FORCE_API_AUTO_UPDATE'"));
}
