// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

/// Lets spawned tasks run until they wait on something.
async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

fn guarded(revision: u64) -> GuardRead {
    GuardRead {
        label: "prod-db".into(),
        confirm_name: Some("prod-db".into()),
        revision,
    }
}

fn outcome_of(status: &StatusView) -> Outcome {
    status
        .outcome
        .as_ref()
        .expect("an ended install")
        .outcome
        .clone()
}

impl Rig {
    fn spawn(
        &self,
        id: &str,
        typed: Option<&str>,
    ) -> tokio::task::JoinHandle<Result<StatusView, Refused>> {
        let installs = Arc::clone(&self.installs);
        let events = Arc::clone(&self.events);
        let web = self.web.clone();
        let id = id.to_owned();
        let typed = typed.map(str::to_owned);
        tokio::spawn(async move { installs.run(&web, &id, typed.as_deref(), &*events).await })
    }
}

#[tokio::test]
async fn a_guarded_host_runs_only_with_its_own_name_typed_and_a_wrong_name_burns_nothing() {
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.guard.read) = Ok(guarded(1));
    let plan = r.plan().await.unwrap();
    assert_eq!(plan.confirm_name.as_deref(), Some("prod-db"));
    for typed in [
        None,
        Some(""),
        Some("prod"),
        Some("PROD-DB"),
        Some("prod-db2"),
    ] {
        let refused = r
            .installs
            .run(&r.web, &plan.id, typed, &*r.events)
            .await
            .unwrap_err();
        assert_eq!(refused, Refusal::NameMismatch, "{typed:?}");
    }
    assert_eq!(r.host.steps_run().len(), 0);
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Offered);
    r.host.set_runtimes(Ok(TMUX_34));
    let status = r
        .installs
        .run(&r.web, &plan.id, Some(" prod-db "), &*r.events)
        .await
        .unwrap();
    assert!(status.ready);
}

#[tokio::test(start_paused = true)]
async fn a_guard_that_fails_or_times_out_denies() {
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.guard.read) = Err(());
    assert_eq!(
        r.plan().await.unwrap_err().refusal,
        Refusal::GuardUnavailable
    );
    r.guard.hang.store(true, Ordering::SeqCst);
    assert_eq!(
        r.plan().await.unwrap_err().refusal,
        Refusal::GuardUnavailable
    );
    assert_eq!(r.host.steps_run().len(), 0);
    assert_eq!(
        r.host.probes_run(),
        8,
        "only the seeding check ran, never the facts read"
    );
    // The guard fails after the plan: the claim recomputes and runs nothing.
    r.guard.hang.store(false, Ordering::SeqCst);
    *locked(&r.guard.read) = Ok(guard_off());
    let plan = r.plan().await.unwrap();
    *locked(&r.guard.read) = Err(());
    let refused = r.run(&plan.id).await.unwrap_err();
    assert_eq!(refused, Refusal::GuardUnavailable);
    assert_eq!(r.host.steps_run().len(), 0);
}

#[tokio::test]
async fn an_approval_is_claimed_once_even_from_two_windows_at_once() {
    let r = rig(FACTS_APT_USER).checked().await;
    let gate = Arc::new(Notify::new());
    let held = Arc::clone(&gate);
    r.host.on_step(move |_| Reply::Gate(Arc::clone(&held)));
    let plan = r.plan().await.unwrap();
    let first = r.spawn(&plan.id, None);
    let second = r.spawn(&plan.id, None);
    settle().await;
    assert_eq!(second.await.unwrap().unwrap_err(), Refusal::PlanGone);
    for _ in 0..3 {
        gate.notify_one();
        settle().await;
    }
    r.host.set_runtimes(Ok(TMUX_34));
    assert!(first.await.unwrap().is_ok());
    // Every command ran once: the sudo check and two apt commands.
    assert_eq!(r.host.steps_run().len(), 3);
    // A claimed plan is never reopened, whatever the outcome.
    assert_eq!(r.run(&plan.id).await.unwrap_err(), Refusal::PlanGone);
}

#[tokio::test]
async fn one_install_runs_per_host_and_a_second_plan_is_refused() {
    let r = rig(FACTS_APT_USER).checked().await;
    let gate = Arc::new(Notify::new());
    let held = Arc::clone(&gate);
    r.host.on_step(move |_| Reply::Gate(Arc::clone(&held)));
    let plan = r.plan().await.unwrap();
    let run = r.spawn(&plan.id, None);
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Running);
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::InProgress);
    assert_eq!(r.installs.dismiss(&r.web).unwrap_err(), Refusal::NotEnded);
    // Another host has its own slot.
    let other = HostRef::Saved(HostId::parse("db").unwrap());
    assert_eq!(r.installs.status(&other).phase, PhaseName::Idle);
    for _ in 0..3 {
        gate.notify_one();
        settle().await;
    }
    run.await.unwrap().unwrap();
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Ended);
}

#[tokio::test]
async fn a_newer_plan_replaces_an_older_one_and_the_older_id_runs_nothing() {
    let r = rig(FACTS_APT_USER).checked().await;
    let old = r.plan().await.unwrap();
    let new = r.plan().await.unwrap();
    assert_ne!(old.id, new.id);
    assert_eq!(r.run(&old.id).await.unwrap_err(), Refusal::PlanGone);
    assert_eq!(r.host.steps_run().len(), 0);
    assert!(r.run(&new.id).await.is_ok());
    assert_eq!(r.run("not a plan").await.unwrap_err(), Refusal::PlanGone);
}

#[tokio::test]
async fn a_plan_older_than_five_minutes_is_never_run() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    r.clock.0.fetch_add(PLAN_TTL_MS + 1, Ordering::SeqCst);
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(outcome_of(&status), Outcome::Rejected(Difference::Expired));
    assert_eq!(r.host.steps_run().len(), 0);
    assert!(status.outcome.unwrap().retry);
}

#[tokio::test]
async fn whatever_the_approval_stood_on_changes_the_claim_runs_nothing() {
    type Change = fn(&Rig);
    const OTHER_ACCOUNT: &str =
        "uid\t0\t\nuser\troot\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\nsudo\tnone\t\n";
    const OTHER_MANAGER: &str =
        "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tdnf\t/usr/bin/dnf\nsudo\tyes\t\n";
    let changes: [(&str, Change, Difference); 6] = [
        (
            "account",
            |r| r.host.set_facts(OTHER_ACCOUNT),
            Difference::Account,
        ),
        (
            "guard policy",
            |r| {
                *locked(&r.guard.read) = Ok(GuardRead {
                    revision: 2,
                    ..guard_off()
                });
            },
            Difference::GuardPolicy,
        ),
        // A rescan between the plan and the claim moves the inventory revision.
        ("inventory", |_| {}, Difference::Inventory),
        (
            "manager",
            |r| r.host.set_facts(OTHER_MANAGER),
            Difference::Manager,
        ),
        (
            "binding",
            |r| *locked(&r.leases.binding) = Some("b2".into()),
            Difference::Binding,
        ),
        (
            "link",
            |r| r.leases.live.store(false, Ordering::SeqCst),
            Difference::Link,
        ),
    ];
    for (name, change, expected) in changes {
        let r = rig(FACTS_APT_USER).checked().await;
        let plan = r.plan().await.unwrap();
        if name == "inventory" {
            // A rescan between the plan and the claim.
            r.clock.0.fetch_add(1000, Ordering::SeqCst);
            r.rescan().await;
        } else {
            change(&r);
        }
        let status = r.run(&plan.id).await.unwrap();
        assert_eq!(outcome_of(&status), Outcome::Rejected(expected), "{name}");
        assert_eq!(r.host.steps_run().len(), 0, "{name}");
        assert!(!status.ready);
    }
}

#[tokio::test]
async fn cancelling_a_running_install_never_reads_as_success_and_its_late_result_is_ignored() {
    let r = rig(FACTS_APT_USER).checked().await;
    let gate = Arc::new(Notify::new());
    let held = Arc::clone(&gate);
    r.host.on_step(move |_| Reply::Gate(Arc::clone(&held)));
    r.host.set_runtimes(Ok(TMUX_34));
    let plan = r.plan().await.unwrap();
    let run = r.spawn(&plan.id, None);
    settle().await;
    r.installs.cancel(&r.web).unwrap();
    let status = run.await.unwrap().unwrap();
    assert_eq!(
        outcome_of(&status),
        Outcome::Interrupted(Interruption::Cancelled)
    );
    assert!(!status.ready);
    // The host's installer finishing afterwards changes nothing.
    gate.notify_waiters();
    settle().await;
    assert!(!r.installs.status(&r.web).ready);
    assert_eq!(r.tmux_in_inventory(), None);
    assert_eq!(
        r.installs.cancel(&r.web).unwrap_err(),
        Refusal::NothingToCancel
    );
}

#[tokio::test]
async fn a_lost_link_is_interrupted_and_leaves_the_inventory_alone() {
    let r = rig(FACTS_APT_USER).checked().await;
    let before = locked(&r.store.inventory).clone();
    r.host.on_step(|w| {
        if w.iter().any(|x| x == "update") {
            Reply::Lost
        } else {
            Reply::Exit(0, "")
        }
    });
    r.host.set_runtimes(Ok(TMUX_34));
    let probes = r.host.probes_run();
    let status = r.install().await;
    assert_eq!(
        outcome_of(&status),
        Outcome::Interrupted(Interruption::LinkLost)
    );
    assert_eq!(r.host.probes_run(), probes, "no check runs on a dead link");
    assert_eq!(*locked(&r.store.inventory), before);
    assert!(
        status
            .outcome
            .unwrap()
            .message
            .contains("unknown until the next check")
    );
}

#[tokio::test]
async fn a_command_that_cannot_start_fails_without_a_claim_of_success() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.on_step(|_| Reply::SpawnFails);
    let status = r.install().await;
    assert_eq!(
        outcome_of(&status),
        Outcome::Failed {
            cause: FailCause::CommandFailed,
            exit: None
        }
    );
    assert!(!status.ready);
}

#[tokio::test(start_paused = true)]
async fn the_whole_run_has_a_ten_minute_deadline() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.on_step(|w| {
        if w.iter().any(|x| x == "update") {
            Reply::Hang
        } else {
            Reply::Exit(0, "")
        }
    });
    let started = tokio::time::Instant::now();
    let status = r.install().await;
    assert_eq!(
        outcome_of(&status),
        Outcome::Interrupted(Interruption::Deadline)
    );
    assert!(started.elapsed() >= RUN_DEADLINE);
    assert!(started.elapsed() < RUN_DEADLINE + Duration::from_secs(1));
    assert!(!status.ready);
}

#[tokio::test]
async fn an_edit_of_the_host_during_the_install_never_applies_the_result_to_the_new_binding() {
    let r = rig(FACTS_APT_USER).checked().await;
    let before = locked(&r.store.inventory).clone();
    let bind = Arc::clone(&r.bind);
    // The saved host is edited while the last command runs.
    r.host.on_step(move |w| {
        if w.last().map(String::as_str) == Some("tmux") {
            *locked(&bind.0) = Some("b2".into());
        }
        Reply::Exit(0, "")
    });
    r.host.set_runtimes(Ok(TMUX_34));
    let status = r.install().await;
    assert_eq!(
        outcome_of(&status),
        Outcome::Interrupted(Interruption::HostChanged)
    );
    assert!(!status.ready);
    assert_eq!(
        *locked(&r.store.inventory),
        before,
        "the check for the old binding wrote nothing"
    );
}

#[tokio::test]
async fn the_ids_of_plans_are_distinct_and_long() {
    let r = rig(FACTS_APT_USER).checked().await;
    let mut ids = std::collections::HashSet::new();
    for _ in 0..50 {
        let id = r.plan().await.unwrap().id;
        assert_eq!(id.len(), 32);
        assert!(ids.insert(id));
    }
}

#[tokio::test]
async fn a_host_marked_production_while_the_facts_are_read_runs_nothing_without_its_name() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    assert_eq!(plan.confirm_name, None);
    // The policy is edited while the claim reads the host.
    let guard = Arc::clone(&r.guard);
    r.host
        .during_facts(move || *locked(&guard.read) = Ok(guarded(2)));
    // The unguarded confirmation: no name typed.
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(
        outcome_of(&status),
        Outcome::Rejected(Difference::GuardPolicy)
    );
    assert_eq!(r.host.steps_run().len(), 0);
    // A new plan now asks for the name, and nothing runs without it.
    let again = r.plan().await.unwrap();
    assert_eq!(again.confirm_name.as_deref(), Some("prod-db"));
    assert_eq!(r.run(&again.id).await.unwrap_err(), Refusal::NameMismatch);
    assert_eq!(r.host.steps_run().len(), 0);
}

#[tokio::test]
async fn a_policy_or_binding_edit_between_two_commands_stops_the_next_one() {
    for name in ["guard", "binding"] {
        let r = rig(FACTS_APT_USER).checked().await;
        let plan = r.plan().await.unwrap();
        // The edit lands while the first command (the sudo check) runs.
        let guard = Arc::clone(&r.guard);
        let bind = Arc::clone(&r.bind);
        let applied = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&applied);
        r.host.on_step(move |_| {
            if !flag.swap(true, Ordering::SeqCst) {
                if name == "guard" {
                    *locked(&guard.read) = Ok(guarded(2));
                } else {
                    *locked(&bind.0) = Some("b2".into());
                }
            }
            Reply::Exit(0, "")
        });
        let status = r.run(&plan.id).await.unwrap();
        assert_eq!(
            outcome_of(&status),
            Outcome::Interrupted(Interruption::PolicyChanged),
            "{name}"
        );
        assert_eq!(
            r.host.steps_run().len(),
            1,
            "{name}: only the first command ran"
        );
        assert!(!status.ready);
    }
}

#[tokio::test]
async fn a_cancel_while_the_claim_reads_the_host_runs_nothing() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    // An adapter that starts the command before it looks at the stop request: only the check
    // right before the send keeps the command from starting.
    r.host.spawn_first.store(true, Ordering::SeqCst);
    let installs = Arc::clone(&r.installs);
    let web = r.web.clone();
    r.host.during_facts(move || {
        installs.cancel(&web).unwrap();
    });
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(outcome_of(&status), Outcome::Rejected(Difference::Stopped));
    assert_eq!(r.host.steps_run().len(), 0);
    nothing_changed(&r).await;
}

/// A run that sent no command changed nothing: the host is not unknown, no interruption is
/// pending and no row stays open, in the status and after a restart.
async fn nothing_changed(r: &Rig) {
    let status = r.installs.status_now(&r.web).await;
    assert_eq!(status.unknown_since_ms, None);
    assert_eq!(status.interrupted, Vec::new());
    assert!(
        status
            .outcome
            .is_none_or(|o| !o.message.contains("unknown")),
        "the result says the host is unknown"
    );
    assert!(r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended));
    let after = HostInstalls::new(
        Arc::clone(&r.leases) as Arc<dyn InstallLeases>,
        Arc::clone(&r.guard) as Arc<dyn InstallGuard>,
        Arc::clone(&r.preflight),
        Arc::clone(&r.clock) as Arc<dyn Clock>,
        Arc::clone(&r.runs) as Arc<dyn InstallRuns>,
    );
    let after = Arc::new(after);
    after.recover().await;
    let again = after.status(&r.web);
    assert_eq!(again.phase, PhaseName::Idle);
    assert_eq!(again.unknown_since_ms, None);
}

#[tokio::test]
async fn a_policy_only_edit_while_the_binding_check_is_pending_stops_the_next_command() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    // The first command runs; the policy changes while the binding of the next gate is looked up.
    let armed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&armed);
    r.host.on_step(move |_| {
        flag.store(true, Ordering::SeqCst);
        Reply::Exit(0, "")
    });
    let guard = Arc::clone(&r.guard);
    r.bind.during_lookup(move || {
        if armed.swap(false, Ordering::SeqCst) {
            // The host is marked production: only the guard changes, the binding does not.
            *locked(&guard.read) = Ok(guarded(2));
        }
    });
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(
        outcome_of(&status),
        Outcome::Interrupted(Interruption::PolicyChanged)
    );
    assert_eq!(
        r.host.steps_run().len(),
        1,
        "the second command was not sent"
    );
}

/// Starts a run whose first command waits at the adapter for its channel, and returns once the
/// adapter is waiting. Everything the first gate read is already behind it.
async fn held_at_the_channel(
    r: &Rig,
) -> (
    Arc<Notify>,
    tokio::task::JoinHandle<Result<StatusView, Refused>>,
) {
    let plan = r.plan().await.unwrap();
    let open = Arc::new(Notify::new());
    *locked(&r.host.open_gate) = Some(Arc::clone(&open));
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let run = tokio::spawn(async move { installs.run(&web, &plan.id, None, &*events).await });
    r.host.opening.notified().await;
    (open, run)
}

/// Lets the waiting call through, and every later call as well.
fn release(r: &Rig, open: &Notify) {
    *locked(&r.host.open_gate) = None;
    open.notify_one();
}

#[tokio::test]
async fn a_cancel_accepted_while_the_channel_opens_sends_no_command() {
    let r = rig(FACTS_APT_USER).checked().await;
    let (open, run) = held_at_the_channel(&r).await;
    r.installs.cancel(&r.web).unwrap();
    release(&r, &open);
    let status = run.await.unwrap().unwrap();
    assert_eq!(outcome_of(&status), Outcome::Rejected(Difference::Stopped));
    assert_eq!(r.host.steps_run().len(), 0, "the command was sent");
    assert_eq!(r.host.refused.load(Ordering::SeqCst), 1);
    nothing_changed(&r).await;
}

#[tokio::test]
async fn a_host_marked_production_while_the_channel_opens_sends_no_command() {
    let r = rig(FACTS_APT_USER).checked().await;
    let (open, run) = held_at_the_channel(&r).await;
    // Only the policy changes: the binding and the claim stay as they were.
    *locked(&r.guard.read) = Ok(guarded(2));
    release(&r, &open);
    let status = run.await.unwrap().unwrap();
    assert_eq!(
        outcome_of(&status),
        Outcome::Rejected(Difference::GuardPolicy)
    );
    assert_eq!(r.host.steps_run().len(), 0, "the command was sent");
    assert_eq!(r.host.refused.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_binding_edit_while_the_channel_opens_sends_no_command() {
    let r = rig(FACTS_APT_USER).checked().await;
    let (open, run) = held_at_the_channel(&r).await;
    *locked(&r.bind.0) = Some("b2".into());
    release(&r, &open);
    let status = run.await.unwrap().unwrap();
    assert_eq!(outcome_of(&status), Outcome::Rejected(Difference::Binding));
    assert_eq!(r.host.steps_run().len(), 0, "the command was sent");
}

#[tokio::test]
async fn nothing_changed_while_the_channel_opens_sends_the_command() {
    let r = rig(FACTS_APT_USER).checked().await;
    let (open, run) = held_at_the_channel(&r).await;
    release(&r, &open);
    run.await.unwrap().unwrap();
    assert_ne!(r.host.steps_run().len(), 0);
    assert_eq!(r.host.refused.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_tmux_that_appears_during_the_index_refresh_stops_the_write_with_a_fixed_message() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    // The guard of a writing step exits with its fixed status when a manual tmux is there. An
    // admin installs one while `apt-get update` runs: the update step is clean, the next is not.
    let appeared = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&appeared);
    r.host.on_step(move |words| {
        if words.iter().any(|w| w == "update") {
            flag.store(true, Ordering::SeqCst);
            Reply::Exit(0, "")
        } else if words.iter().any(|w| w == "install") && flag.load(Ordering::SeqCst) {
            Reply::Exit(97, "tauminus-managed-outside\n")
        } else {
            Reply::Exit(0, "")
        }
    });
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(
        outcome_of(&status),
        Outcome::Failed {
            cause: FailCause::ManagedOutside,
            exit: Some(97)
        }
    );
    assert!(!status.ready);
    assert_eq!(r.tmux_in_inventory(), None);
    let shown = status.outcome.unwrap().message;
    assert!(shown.contains("no package manager owns"), "{shown}");
    // Every writing step of the plan carries the guard, so each one rechecks as it starts.
    let guarded = commands::step_script(StepRole::Install);
    let requests = locked(&r.host.requests);
    let writing: Vec<_> = requests
        .iter()
        .filter(|q| q.argv.get(2).is_some_and(|s| *s == guarded))
        .collect();
    assert_eq!(writing.len(), 2, "the update and the install");
}

/// The causes the host gives for refusing the install at the claim, as they were at plan time.
#[tokio::test]
async fn a_host_that_refuses_the_install_at_the_claim_says_why_with_its_manual_guidance() {
    const NO_METHOD: &str = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nsudo\tyes\t\n";
    // The cached authorization of `sudo -n` ran out after the plan was built.
    const SUDO_ASKS: &str = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\nsudo\tno\t\n";
    let manual = format!("{FACTS_APT_USER}tmux\t/home/deploy/.local/bin/tmux\tmanual\n");
    let cases: [(&str, String, Refusal); 3] = [
        (
            "sudo asks for a password",
            SUDO_ASKS.to_owned(),
            Refusal::NeedsRoot,
        ),
        ("a manual tmux appeared", manual, Refusal::ManagedOutside),
        ("no method", NO_METHOD.to_owned(), Refusal::NoMethod),
    ];
    for (name, facts, expected) in cases {
        let r = rig(FACTS_APT_USER).checked().await;
        let plan = r.plan().await.unwrap();
        r.host.set_facts(&facts);
        let refused = r.run(&plan.id).await.unwrap_err();
        // The cause and its manual guidance, in the shape a refused plan has.
        assert_eq!(refused, expected, "{name}");
        assert_eq!(refused.refusal.message(), expected.message(), "{name}");
        assert!(refused.manual.is_some(), "{name}: manual guidance");
        // Nothing was sent, and the slot is released with the plan withdrawn.
        assert_eq!(r.host.steps_run().len(), 0, "{name}");
        assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle, "{name}");
        assert_eq!(
            r.run(&plan.id).await.unwrap_err(),
            Refusal::PlanGone,
            "{name}"
        );
        // A new plan can be built once the host allows it again.
        r.host.set_facts(FACTS_APT_USER);
        assert!(r.plan().await.is_ok(), "{name}");
    }
}

/// A cancel that lands while the confirmation reads the host again, whatever that read then says,
/// settles the slot: nothing was dispatched, the host can plan again, and it is not held.
#[tokio::test(start_paused = true)]
async fn a_cancel_during_the_reread_settles_the_slot_whatever_the_read_says() {
    // A difference with its own message (the account is another one now) takes the other early
    // exit of the reread.
    const OTHER_ACCOUNT: &str =
        "uid\t0\t\nuser\troot\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\nsudo\tnone\t\n";
    const GARBAGE: &str = "not records";
    const SUDO_ASKS: &str = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\nsudo\tno\t\n";
    const NO_METHOD: &str = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nsudo\tyes\t\n";
    const MAC: &str =
        "uid\t501\t\nuser\tme\t\nos\tDarwin\t\nmanager\tbrew\t/opt/homebrew/bin/brew\nsudo\tno\t\n";
    let manual = format!("{FACTS_APT_USER}tmux\t/home/deploy/.local/bin/tmux\tmanual\n");
    let cases: [(&str, String); 7] = [
        ("the account changed", OTHER_ACCOUNT.to_owned()),
        ("the read fails", GARBAGE.to_owned()),
        ("sudo asks for a password", SUDO_ASKS.to_owned()),
        ("a manual tmux appeared", manual),
        ("no method", NO_METHOD.to_owned()),
        ("Homebrew is the manager", MAC.to_owned()),
        ("the read succeeds", FACTS_APT_USER.to_owned()),
    ];
    for (name, facts) in cases {
        let r = rig(FACTS_APT_USER).checked().await;
        let plan = r.plan().await.unwrap();
        // The cancel arrives while the claim reads the host; what that read returns is `facts`.
        let installs = Arc::clone(&r.installs);
        let web = r.web.clone();
        let host = Arc::clone(&r.host);
        let facts = facts.clone();
        r.host.during_facts(move || {
            installs.cancel(&web).unwrap();
            host.set_facts(&facts);
        });
        let _ = r.run(&plan.id).await;
        // Nothing was sent, and the slot is not held in any phase of a stop.
        assert_eq!(r.host.steps_run().len(), 0, "{name}");
        let phase = r.installs.status(&r.web).phase;
        assert!(
            !matches!(
                phase,
                PhaseName::Running | PhaseName::Stopping | PhaseName::Held
            ),
            "{name}: {phase:?}"
        );
        // The host can plan again once it allows it.
        *locked(&r.host.on_facts) = None;
        r.host.set_facts(FACTS_APT_USER);
        assert!(r.plan().await.is_ok(), "{name}: the host is locked");
    }
}

/// The caller has decided to withdraw a claimed run (the host no longer allows the install) and a
/// cancel lands before the transition. The decision is made by the transition from the slot it
/// finds, so the slot ends settled and the host can plan again, in every case.
#[tokio::test(start_paused = true)]
async fn a_cancel_between_the_decision_to_withdraw_and_the_withdrawal_settles_the_slot() {
    const SUDO_ASKS: &str = "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\nsudo\tno\t\n";
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    r.host.set_facts(SUDO_ASKS);
    let installs = Arc::clone(&r.installs);
    let web = r.web.clone();
    machine::BEFORE_WITHDRAW.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            installs.cancel(&web).unwrap();
        }));
    });
    let refused = r.run(&plan.id).await;
    machine::BEFORE_WITHDRAW.with(|hook| *hook.borrow_mut() = None);
    assert!(refused.is_err());
    assert_eq!(r.host.steps_run().len(), 0);
    let phase = r.installs.status(&r.web).phase;
    assert!(
        !matches!(
            phase,
            PhaseName::Running | PhaseName::Stopping | PhaseName::Held
        ),
        "{phase:?}"
    );
    r.host.set_facts(FACTS_APT_USER);
    assert!(r.plan().await.is_ok(), "the host is locked");
}

/// A manager that the read reports anywhere but its fixed location is not a read to trust: the
/// path would run as root.
#[tokio::test]
async fn a_program_outside_the_fixed_locations_is_never_planned() {
    for facts in [
        "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tapt-get\t/usr/local/bin/apt-get\nsudo\tyes\t\n",
        "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tapt-get\t/home/deploy/bin/apt-get\nsudo\tyes\t\n",
    ] {
        let r = rig(facts).checked().await;
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.refusal, Refusal::ProbeFailed, "{facts}");
        assert_eq!(r.host.steps_run().len(), 0);
    }
}

/// The first write is refused and the person cancels: nothing ran and the result does not say
/// the host is unknown while the host says nothing.
#[tokio::test]
async fn a_cancel_with_a_refused_first_write_leaves_a_result_that_claims_nothing_unknown() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    *locked(&r.runs.fail_at) = Some(r.runs.calls.load(Ordering::SeqCst) + 1);
    let installs = Arc::clone(&r.installs);
    let web = r.web.clone();
    r.host.during_facts(move || {
        installs.cancel(&web).unwrap();
    });
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(r.host.steps_run().len(), 0);
    assert_eq!(outcome_of(&status), Outcome::Rejected(Difference::Stopped));
    assert_eq!(status.unknown_since_ms, None);
    assert_eq!(r.runs.rows().len(), 0, "no row for a run that never began");
}

/// The events of a run as the Tauri channel sends them: log lines in batches, with a timer.
struct Live {
    log: Arc<LogFlusher>,
}

impl InstallEvents for Live {
    fn step(&self, _: usize, _: usize, _: &str) {
        self.log.flush();
    }
    fn log(&self, line: &str) {
        self.log.line(line);
    }
    fn flush(&self) {
        self.log.flush();
    }
}

fn live() -> (Live, Arc<Mutex<Vec<String>>>) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let into = Arc::clone(&sent);
    let log = LogFlusher::new(move |text| locked(&into).push(text));
    (Live { log }, sent)
}

#[tokio::test(start_paused = true)]
async fn a_line_that_nothing_follows_is_sent_within_the_deadline() {
    let (events, sent) = live();
    events.log("one line, then the command goes quiet");
    assert_eq!(locked(&sent).len(), 0, "held for the batch");
    // The timer task starts and arms its sleep.
    tokio::task::yield_now().await;
    tokio::time::advance(Duration::from_millis(BATCH_EVERY_MS + 10)).await;
    for _ in 0..16 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        locked(&sent).clone(),
        vec!["one line, then the command goes quiet".to_owned()]
    );
}

#[tokio::test(start_paused = true)]
async fn a_flood_stays_a_bounded_number_of_messages_with_the_timer() {
    let (events, sent) = live();
    for _ in 0..100 {
        for _ in 0..1000 {
            events.log("x");
        }
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(10)).await;
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
    }
    events.flush();
    let messages = locked(&sent).clone();
    // A second of flood is at most one message per deadline, plus the ones the cap cuts.
    assert!(messages.len() <= 30, "{} messages", messages.len());
    let lines: usize = messages.iter().map(|m| m.split('\n').count()).sum();
    assert_eq!(lines, 100_000);
}

#[tokio::test(start_paused = true)]
async fn the_diagnosis_of_the_last_check_reaches_the_dialog_before_the_result() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.on_step(|_| Reply::Exit(100, "boom\n"));
    // The check after the failure reads tmux: a diagnosis line is logged after the last step.
    r.host.set_runtimes(Ok(TMUX_34));
    let plan = r.plan().await.unwrap();
    let (events, sent) = live();
    let status = r
        .installs
        .run(&r.web, &plan.id, None, &events)
        .await
        .unwrap();
    assert!(matches!(outcome_of(&status), Outcome::Failed { .. }));
    // No time has passed and no other line came: the line is already delivered.
    let all = locked(&sent).join("\n");
    assert!(
        all.contains("The check after this run found a usable tmux"),
        "{all}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_cancel_loses_no_line() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["idle"; 1000]);
    r.host
        .on_step(|_| Reply::SayThenHang("tauminus-pid 4242\nreading package lists\n"));
    let plan = r.plan().await.unwrap();
    let (events, sent) = live();
    let installs = Arc::clone(&r.installs);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &events).await });
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    let all = locked(&sent).join("\n");
    assert!(all.contains("reading package lists"), "{all}");
}
