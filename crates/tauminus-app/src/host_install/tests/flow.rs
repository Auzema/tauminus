// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::host_install::commands::tmux_steps;

fn words(text: &[&str]) -> Vec<String> {
    text.iter().map(|w| (*w).to_owned()).collect()
}

fn ended(status: &StatusView) -> &Outcome {
    &status.outcome.as_ref().expect("an ended install").outcome
}

#[tokio::test]
async fn no_install_command_runs_from_preflight_rescan_or_reconnect() {
    let r = rig(FACTS_APT_USER).checked().await;
    // A rescan, a second rescan, a lease taken as a reconnect takes it, a status read, and a
    // plan that is never claimed: the host sees only read-only probes.
    r.rescan().await;
    r.leases.lease(&r.web).await.unwrap();
    let _ = r.installs.status(&r.web);
    let _ = r.preflight.inventory_get(&r.web).await.unwrap();
    r.plan().await.unwrap();
    assert_eq!(r.host.steps_run().len(), 0);
    // The one thing a plan runs besides the reads is the no-op check of its recovery, which
    // starts nothing and stops nothing.
    assert_eq!(r.host.idle_checks(), 0);
    let seen = locked(&r.host.seen).clone();
    assert!(
        seen.iter()
            .all(|s| matches!(s, Seen::Probe(_) | Seen::Facts | Seen::Dry))
    );
    // No argv of any request holds a word of an install command of any manager.
    let install_words: Vec<String> = PackageManager::ALL
        .iter()
        .flat_map(|m| tmux_steps(*m, "/x/pm", true))
        .flat_map(|s| s.words)
        .filter(|w| {
            matches!(
                w.as_str(),
                "install" | "add" | "update" | "-y" | "--noconfirm"
            )
        })
        .collect();
    for request in locked(&r.host.requests).iter() {
        assert!(
            request
                .argv
                .iter()
                .filter(|w| **w != facts::script())
                .skip(3)
                .all(|w| !install_words.contains(w)),
            "{:?}",
            request.argv
        );
    }
}

#[test]
fn the_other_features_have_no_path_to_the_install_code() {
    // Structural: the sources of preflight, the link supervisor, connections and the host
    // book never name the install module.
    for (name, source) in [
        ("preflight.rs", include_str!("../../preflight.rs")),
        (
            "preflight/scripts.rs",
            include_str!("../../preflight/scripts.rs"),
        ),
        ("host_links.rs", include_str!("../../host_links.rs")),
        ("connections.rs", include_str!("../../connections.rs")),
        ("hosts.rs", include_str!("../../hosts.rs")),
        ("tmux.rs", include_str!("../../tmux.rs")),
    ] {
        for word in ["host_install", "HostInstalls", "tmux_steps"] {
            assert!(!source.contains(word), "{name} names {word}");
        }
    }
}

#[tokio::test]
async fn success_appends_the_runtime_with_the_rechecked_version() {
    let r = rig(FACTS_APT_USER).checked().await;
    assert_eq!(r.tmux_in_inventory(), None);
    let plan = r.plan().await.unwrap();
    // The host has tmux 3.4 only once the install ran: the check reads it fresh.
    r.host.on_step(|_| Reply::Exit(0, "Setting up tmux\n"));
    r.host.set_runtimes(Ok(TMUX_34));
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(
        ended(&status),
        &Outcome::Succeeded {
            version: "3.4".into()
        }
    );
    assert!(status.ready);
    assert_eq!(r.tmux_in_inventory().as_deref(), Some("3.4"));
    assert_eq!(r.host.steps_run().len(), 3);
    assert!(status.log.contains("Setting up tmux"));
    assert_eq!(status.step, Some((3, 3)));
}

#[tokio::test]
async fn an_old_tmux_is_installed_but_is_not_success() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.set_runtimes(Ok(
        "found\ttmux\t/usr/bin/tmux\ttmux 3.0a\u{1f}0\u{1f}\tunknown\tno\n",
    ));
    let status = r.install().await;
    assert!(matches!(ended(&status), Outcome::TooOld { version } if version == "3.0a"));
    assert!(!status.ready);
}

#[tokio::test]
async fn exit_zero_is_not_trusted_without_a_fresh_probe_that_finds_tmux() {
    for (runtimes, expected) in [
        (
            Ok(""),
            Outcome::Failed {
                cause: FailCause::NotFoundAfter,
                exit: Some(0),
            },
        ),
        (Err(ExecError::TimedOut), Outcome::CheckFailed),
    ] {
        let r = rig(FACTS_APT_USER).checked().await;
        r.host.set_runtimes(runtimes);
        let status = r.install().await;
        assert_eq!(ended(&status), &expected);
        assert!(!status.ready);
    }
}

#[tokio::test]
async fn a_sudo_failure_ends_with_the_cause_and_the_log_and_is_never_ready() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.on_step(|w| {
        if w.iter().any(|x| x.ends_with("/true")) {
            Reply::Exit(1, "sudo: a password is required\n")
        } else {
            Reply::Exit(0, "")
        }
    });
    let status = r.install().await;
    assert_eq!(
        ended(&status),
        &Outcome::Failed {
            cause: FailCause::NeedsRoot,
            exit: Some(1)
        }
    );
    assert!(!status.ready);
    assert!(status.log.contains("sudo: a password is required"));
    assert!(
        status
            .outcome
            .as_ref()
            .unwrap()
            .message
            .contains("sudo needs a password")
    );
    // Only the sudo check ran: no package command followed it.
    assert_eq!(
        r.host.steps_run(),
        [words(&[
            "/usr/bin/sudo",
            "-n",
            "/usr/bin/env",
            "-i",
            "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
            "/usr/bin/true"
        ])]
    );
    assert_eq!(r.tmux_in_inventory(), None);
}

#[tokio::test]
async fn a_failed_install_ends_with_exit_code_and_log_and_offers_retry() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.on_step(|w| {
        if w.iter().any(|x| x == "install") {
            Reply::Exit(100, "E: dpkg was interrupted\n")
        } else {
            Reply::Exit(0, "")
        }
    });
    let status = r.install().await;
    let outcome = status.outcome.clone().unwrap();
    assert_eq!(
        outcome.outcome,
        Outcome::Failed {
            cause: FailCause::CommandFailed,
            exit: Some(100)
        }
    );
    assert!(outcome.message.contains("Exit code 100"));
    assert!(outcome.retry);
    assert!(status.log.contains("E: dpkg was interrupted"));
    assert!(!status.ready);
    // Retry: a new plan on the same slot, and this time it works.
    r.host.on_step(|_| Reply::Exit(0, ""));
    r.host.set_runtimes(Ok(TMUX_34));
    let again = r.install().await;
    assert!(again.ready);
}

#[tokio::test]
async fn a_failed_install_checks_the_host_but_stores_nothing() {
    let r = rig(FACTS_APT_USER).checked().await;
    let before = locked(&r.store.inventory).clone();
    r.host.on_step(|_| Reply::Exit(100, "boom\n"));
    // The check after the failure cannot answer for the runtimes group.
    r.host.set_runtimes(Err(ExecError::TimedOut));
    let status = r.install().await;
    assert!(matches!(ended(&status), Outcome::Failed { .. }));
    assert_eq!(*locked(&r.store.inventory), before);
    assert!(status.log.contains("could not read the host"));
}

#[tokio::test]
async fn an_existing_manual_install_is_never_replaced() {
    let manual = format!("{FACTS_APT_USER}tmux\t/home/deploy/.local/bin/tmux\tmanual\n");
    let owned = format!("{FACTS_APT_USER}tmux\t/usr/bin/tmux\towned\n");
    let r = rig(&manual).checked().await;
    let refused = r.plan().await.unwrap_err();
    assert_eq!(refused.refusal, Refusal::ManagedOutside);
    assert_eq!(r.host.steps_run().len(), 0);
    // A packaged tmux the inventory lists is already installed.
    let r = rig(&owned).checked().await;
    r.host.set_runtimes(Ok(TMUX_34));
    r.rescan().await;
    assert_eq!(
        r.plan().await.unwrap_err().refusal,
        Refusal::AlreadyInstalled
    );
    assert_eq!(r.host.steps_run().len(), 0);
    // A packaged tmux the inventory does not list may be a half-installed package: the plan
    // is offered, says so, and runs the same command that completes it.
    let r = rig(&owned).checked().await;
    let plan = r.plan().await.unwrap();
    assert!(
        plan.changes
            .contains("completes a package that an earlier install left half done")
    );
    assert_eq!(r.host.steps_run().len(), 0);
    // A manual tmux the inventory knows and the live read no longer finds: check first.
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.set_runtimes(Ok(TMUX_34));
    r.rescan().await;
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::NeedsCheck);
    // The manual install appears after the plan: the claim sees it and runs nothing.
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    r.host.set_facts(&manual);
    let refused = r.run(&plan.id).await.unwrap_err();
    assert_eq!(refused, Refusal::ManagedOutside);
    assert!(
        refused.manual.is_some(),
        "the manual guidance comes with it"
    );
    assert_eq!(r.host.steps_run().len(), 0);
}

#[tokio::test]
async fn refusals_run_nothing_and_name_their_cause() {
    let cases: Vec<(String, Refusal, bool)> = vec![
        (
            "uid\t1000\t\nuser\tme\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\nsudo\tno\t\n".into(),
            Refusal::NeedsRoot,
            true,
        ),
        (
            "uid\t0\t\nuser\troot\t\nos\tLinux\t\nsudo\tnone\t\n".into(),
            Refusal::NoMethod,
            false,
        ),
        (
            "uid\t501\t\nuser\tme\t\nos\tDarwin\t\nmanager\tbrew\t/opt/homebrew/bin/brew\nsudo\tno\t\n".into(),
            Refusal::HomebrewManual,
            true,
        ),
        ("not records".into(), Refusal::ProbeFailed, false),
    ];
    for (facts, refusal, manual) in cases {
        let r = rig(&facts).checked().await;
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.refusal, refusal);
        assert_eq!(
            refused.manual.is_some(),
            manual || refusal == Refusal::NoMethod
        );
        assert_eq!(r.host.steps_run().len(), 0);
        assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle);
    }
}

#[tokio::test]
async fn windows_herdr_and_an_unchecked_host_are_refused_before_any_command() {
    let r = rig(FACTS_APT_USER);
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::NeedsCheck);
    let r = r.checked().await;
    let herdr = r
        .installs
        .plan(&r.web, InstallRuntime::HerdrCore)
        .await
        .unwrap_err();
    assert_eq!(herdr.refusal, Refusal::HerdrUnsupported);
    *locked(&r.leases.family) = OsFamily::Windows;
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::NoMethod);
    r.leases.live.store(false, Ordering::SeqCst);
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::NoLiveLink);
    assert_eq!(r.host.steps_run().len(), 0);
}

#[tokio::test]
async fn the_log_is_capped_at_one_mebibyte_whatever_the_exit_status() {
    for code in [0, 100] {
        let r = rig(FACTS_APT_USER).checked().await;
        r.host.on_step(move |w| {
            if w.iter().any(|x| x == "install") {
                Reply::Big(8 * LOG_CAP, code)
            } else {
                Reply::Exit(0, "")
            }
        });
        let status = r.install().await;
        assert!(status.log.len() <= VIEW_CAP);
        assert!(status.log_cut);
        let slots = locked(&r.installs.slots);
        let ring = locked(&slots.get(&r.web).unwrap().log);
        assert!(ring.len() <= LOG_CAP, "{}", ring.len());
        assert!(ring.cut());
        // The events carried lines of bounded width, none of them raw output.
        assert!(
            locked(&r.events.lines)
                .iter()
                .all(|l| l.chars().count() <= LINE_CAP + 3)
        );
    }
}

#[tokio::test]
async fn no_input_ever_reaches_the_host_and_no_secret_path_exists() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.install().await;
    for request in locked(&r.host.requests).iter() {
        // The port carries an argv and an environment: nothing a person typed.
        // The only variable is the script a loader reads, which is fixed text.
        assert!(
            request.env.iter().all(|(name, _)| matches!(
                name.as_str(),
                commands::SCRIPT_VAR | "TAUMINUS_MKFIFO" | "TAUMINUS_RM" | "TAUMINUS_ELEVATE"
            )) && request.env_remove.is_empty()
        );
        if request.argv.iter().any(|w| w == commands::LOADER)
            && request
                .argv
                .iter()
                .any(|w| w.starts_with(commands::STEP_NAME))
        {
            let text = step_words(request).join(" ");
            assert!(
                !text.contains("--stdin") && !text.contains(" -S "),
                "{text}"
            );
        }
    }
    let steps = r.host.steps_run();
    for step in steps.iter().filter(|s| s[0] == "/usr/bin/sudo") {
        assert_eq!(step[1], "-n");
    }
}

#[tokio::test]
async fn the_request_the_host_gets_carries_the_words_the_dialog_showed() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    r.run(&plan.id).await.unwrap();
    let requests = locked(&r.host.requests).clone();
    let steps: Vec<_> = requests
        .iter()
        .filter(|q| {
            carried_script(q).is_some_and(|s| {
                s == crate::preflight::payload(commands::STEP_SCRIPT)
                    || s == crate::preflight::payload(&commands::step_script(StepRole::Install))
            })
        })
        .collect();
    assert_eq!(steps.len(), plan.commands.len());
    for (request, shown) in steps.iter().zip(&plan.commands) {
        let executed = step_words(request)
            .iter()
            .map(|w| crate::host_access::sh_quote(w))
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(&executed, shown);
    }
}

#[tokio::test]
async fn herdr_core_shows_its_manual_way_whatever_runtime_the_host_has() {
    // A host with neither runtime, and a host with tmux installed and listed.
    let neither = rig(FACTS_APT_USER).checked().await;
    let with_tmux = rig(FACTS_APT_USER);
    with_tmux.host.set_runtimes(Ok(TMUX_34));
    let with_tmux = with_tmux.checked().await;
    assert!(with_tmux.tmux_in_inventory().is_some());
    assert_eq!(neither.tmux_in_inventory(), None);
    for (name, r) in [("neither", neither), ("tmux", with_tmux)] {
        let refused = r
            .installs
            .plan(&r.web, InstallRuntime::HerdrCore)
            .await
            .unwrap_err();
        assert_eq!(refused.refusal, Refusal::HerdrUnsupported, "{name}");
        let manual = refused
            .manual
            .unwrap_or_else(|| panic!("{name}: no manual"));
        for part in [
            "curl -fsSL https://releases.herdr.dev/core/install.sh | sh",
            "PowerShell",
            "a checksum is not an independently signed release manifest",
            "hc update",
        ] {
            assert!(manual.contains(part), "{name}: {part}");
        }
        assert_eq!(r.host.steps_run().len(), 0, "{name}");
    }
}
