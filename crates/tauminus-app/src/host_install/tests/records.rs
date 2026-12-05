// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The durable record of a run: written before the first command, updated when the run is held
//! or ends, and read at the next start so that an interrupted install is not forgotten.

use super::*;
use crate::host_install::run::CONFIRM_BOUND;

async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// A new process over the same record, the same host and the same checks: what a restart is.
fn restarted(r: &Rig) -> Arc<HostInstalls> {
    let installs = Arc::new(HostInstalls::new(
        Arc::clone(&r.leases) as Arc<dyn InstallLeases>,
        Arc::clone(&r.guard) as Arc<dyn InstallGuard>,
        Arc::clone(&r.preflight),
        Arc::clone(&r.clock) as Arc<dyn Clock>,
        Arc::clone(&r.runs) as Arc<dyn InstallRuns>,
    ));
    installs.observe_checks();
    installs
}

/// Starts a run whose install command never ends, and returns once it is running.
async fn running(r: &Rig) -> tokio::task::JoinHandle<Result<StatusView, Refused>> {
    r.host.on_step(|_| Reply::Hang);
    let plan = r.plan().await.unwrap();
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let run = tokio::spawn(async move { installs.run(&web, &plan.id, None, &*events).await });
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Running);
    run
}

#[tokio::test]
async fn the_run_is_written_before_the_first_command_and_updated_when_it_ends() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    // What the store holds at the moment the first command is sent.
    let at_first_command = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&at_first_command);
    let runs = Arc::clone(&r.runs);
    r.host.on_step(move |_| {
        let mut slot = locked(&seen);
        if slot.is_none() {
            *slot = Some(runs.rows());
        }
        Reply::Exit(0, "")
    });
    r.host.set_runtimes(Ok(TMUX_34));
    let status = r.run(&plan.id).await.unwrap();
    assert!(status.ready);
    let before = locked(&at_first_command).clone().expect("a command ran");
    let [row] = &before[..] else {
        panic!("one run was recorded: {before:?}");
    };
    assert_eq!(row.phase, RunPhase::Running);
    assert_eq!(row.record.argv, plan.commands);
    assert_eq!(row.record.account, "deploy (uid 1000)");
    assert_eq!(row.record.binding.as_deref(), Some("b1"));
    assert!(row.record.root);
    assert_eq!(row.record.started_ms, 1_000_000);
    assert_eq!(row.outcome, None);
    assert_eq!(row.ended_ms, None);
    // At the end the same row is ended with its outcome.
    let rows = r.runs.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].phase, RunPhase::Ended);
    assert_eq!(rows[0].outcome, Some(StoredOutcome::Succeeded));
    assert!(rows[0].ended_ms.is_some());
}

#[tokio::test]
async fn a_store_that_refuses_the_first_write_stops_the_run_before_any_command() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    r.runs.fail_puts.store(true, Ordering::SeqCst);
    let status = r.run(&plan.id).await.unwrap();
    let outcome = status.outcome.unwrap();
    assert_eq!(outcome.outcome, Outcome::Rejected(Difference::Record));
    assert_eq!(r.host.steps_run().len(), 0, "a command ran with no record");
    assert!(!status.ready);
    assert_eq!(r.runs.rows().len(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_stop_is_held_in_the_record_until_the_installer_is_gone() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(&r).await;
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    assert_eq!(r.runs.rows()[0].phase, RunPhase::Held);
    r.host.answer_idle(&[]);
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    // The installer is gone, but the host has not been checked: the row stays open.
    let rows = r.runs.rows();
    assert_eq!(rows[0].phase, RunPhase::AwaitingCheck);
    assert_eq!(rows[0].outcome, Some(StoredOutcome::Interrupted));
    assert_eq!(rows[0].why, Some(Interruption::Cancelled));
}

#[tokio::test(start_paused = true)]
async fn a_restart_mid_run_shows_the_interrupted_run_and_keeps_the_host_locked() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    let old = running(&r).await;
    let started = r.runs.rows()[0].record.started_ms;
    // The app stops: the first process is gone, and its record is all that is left.
    old.abort();
    r.clock.0.store(started + 90_000, Ordering::SeqCst);
    let second = restarted(&r);
    // Before the record is read, a new process knows of no run.
    assert_eq!(second.status(&r.web).phase, PhaseName::Idle);
    second.recover().await;
    // After it, and before any fresh check, the host shows the interrupted run with the time it
    // started, not the cached state from before the install.
    let status = second.status(&r.web);
    assert_eq!(status.phase, PhaseName::Held);
    assert_eq!(status.since_ms, Some(started));
    assert_eq!(status.note, Some(UNCONFIRMED_NOTE));
    assert!(!status.ready);
    assert_eq!(
        r.tmux_in_inventory(),
        None,
        "the cached inventory is untouched"
    );
    assert_eq!(
        second
            .plan(&r.web, InstallRuntime::Tmux)
            .await
            .unwrap_err()
            .refusal,
        Refusal::InProgress
    );
    assert_eq!(r.runs.rows()[0].phase, RunPhase::Held);
    // A busy host, and an idle answer from another endpoint, keep it locked.
    settle().await;
    tokio::time::advance(CONFIRM_BOUND).await;
    settle().await;
    assert_eq!(second.status(&r.web).phase, PhaseName::Held);
    r.host.answer_idle(&["idle"; 1000]);
    *locked(&r.leases.binding) = Some("b2".into());
    *locked(&r.bind.0) = Some("b2".into());
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    assert_eq!(second.status(&r.web).phase, PhaseName::Held);
    // Back on the recorded endpoint, a fresh check that reads idle ends it, as interrupted by
    // the close, and frees the host.
    *locked(&r.leases.binding) = Some("b1".into());
    *locked(&r.bind.0) = Some("b1".into());
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    let freed = second.status(&r.web);
    assert_eq!(freed.phase, PhaseName::Ended);
    let outcome = freed.outcome.unwrap();
    assert_eq!(
        outcome.outcome,
        Outcome::Interrupted(Interruption::AppClosed)
    );
    assert!(
        outcome
            .message
            .starts_with("Tauminus was closed during the install.")
    );
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    assert_eq!(r.runs.rows()[0].why, Some(Interruption::AppClosed));
    second.dismiss(&r.web).unwrap();
    assert!(second.plan(&r.web, InstallRuntime::Tmux).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_recovered_run_is_judged_by_the_privilege_it_ran_with() {
    // Every install runs as root or through sudo, so root's processes must be in view.
    let root = rig(FACTS_APT_USER).checked().await;
    root.host.answer_idle(&["busy"; 1000]);
    let old = running(&root).await;
    old.abort();
    let again = restarted(&root);
    again.recover().await;
    settle().await;
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    let asked: Vec<String> = locked(&root.host.requests)
        .iter()
        .filter_map(carried_script)
        .collect();
    assert!(asked.contains(&crate::preflight::payload(&facts::idle_script(true))));
    assert!(!asked.contains(&crate::preflight::payload(&facts::idle_script(false))));
}

#[tokio::test]
async fn a_record_that_cannot_be_read_at_start_locks_every_install() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.runs.fail_open.store(true, Ordering::SeqCst);
    let second = restarted(&r);
    second.recover().await;
    for runtime in [InstallRuntime::Tmux] {
        assert_eq!(
            second.plan(&r.web, runtime).await.unwrap_err().refusal,
            Refusal::RecordUnavailable
        );
    }
    assert_eq!(r.host.steps_run().len(), 0);
}

#[tokio::test]
async fn an_ended_run_is_not_recovered_as_interrupted() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.set_runtimes(Ok(TMUX_34));
    r.install().await;
    let second = restarted(&r);
    second.recover().await;
    assert_eq!(second.status(&r.web).phase, PhaseName::Idle);
}

/// The ends of one interrupted run, as the store sees them: how many times its row was written as
/// ended.
fn ended_writes(r: &Rig) -> usize {
    locked(&r.runs.seen)
        .iter()
        .filter(|row| row.phase == RunPhase::Ended)
        .count()
}

#[tokio::test(start_paused = true)]
async fn two_restarts_without_a_check_keep_the_interruption_until_a_successful_check_closes_it() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    let old = running(&r).await;
    let started = r.runs.rows()[0].record.started_ms;
    old.abort();
    // First restart: held, then the installer is gone. The row is not closed by that.
    let first = restarted(&r);
    first.recover().await;
    settle().await;
    r.host.answer_idle(&["idle"; 1000]);
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    assert_eq!(ended_writes(&r), 0);
    // Second and third restarts, still with no check: the interruption and its original time are
    // rebuilt from the row each time, over the cached result.
    for restart in 0..2 {
        let next = restarted(&r);
        next.recover().await;
        let status = next.status(&r.web);
        assert_eq!(status.phase, PhaseName::Ended, "restart {restart}");
        assert_eq!(status.since_ms, Some(started), "restart {restart}");
        let outcome = status.outcome.unwrap();
        assert_eq!(
            outcome.outcome,
            Outcome::Interrupted(Interruption::AppClosed),
            "restart {restart}"
        );
        assert!(!status.ready);
        assert_eq!(
            r.tmux_in_inventory(),
            None,
            "the cached result is untouched"
        );
        assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    }
    // A check that fails to read the runtimes closes nothing.
    r.host
        .set_runtimes(Err(ExecError::Unreachable("gone".into())));
    let last = restarted(&r);
    last.recover().await;
    r.rescan().await;
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    assert_eq!(last.status(&r.web).since_ms, Some(started));
    // A check on another endpoint closes nothing either.
    *locked(&r.bind.0) = Some("b2".into());
    *locked(&r.leases.binding) = Some("b2".into());
    r.host.set_runtimes(Ok(""));
    r.preflight
        .run_with(&r.web, OsFamily::Posix, 5, Some("b2".into()), &*r.host)
        .await
        .unwrap();
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    *locked(&r.bind.0) = Some("b1".into());
    *locked(&r.leases.binding) = Some("b1".into());
    // A successful fresh check of the runtimes on the recorded endpoint closes it, once.
    r.rescan().await;
    assert_eq!(r.runs.rows()[0].phase, RunPhase::Ended);
    assert_eq!(r.runs.rows()[0].outcome, Some(StoredOutcome::Interrupted));
    assert_eq!(ended_writes(&r), 1);
    assert_eq!(last.status(&r.web).since_ms, None);
    r.rescan().await;
    assert_eq!(
        ended_writes(&r),
        1,
        "a second check does not write it again"
    );
    // And a restart after the check finds nothing to recover.
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Idle);
}

/// A run that was cancelled, and whose installer then read gone: the host is unknown and waits for
/// a check.
async fn awaiting_a_check(r: &Rig) {
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(r).await;
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    r.host.answer_idle(&["idle"; 1000]);
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
}

#[tokio::test(start_paused = true)]
async fn a_check_that_began_before_the_stop_was_confirmed_cannot_end_the_unknown_state() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(&r).await;
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    // A check begins to sample the host while the installer may still run, and stops in the
    // middle of reading the runtimes.
    let gate = Arc::new(Notify::new());
    *locked(&r.host.probe_gate) = Some(Arc::clone(&gate));
    let preflight = Arc::clone(&r.preflight);
    let host = Arc::clone(&r.host);
    let web = r.web.clone();
    let check = tokio::spawn(async move {
        preflight
            .run_with(&web, OsFamily::Posix, 7, Some("b1".into()), &*host)
            .await
            .unwrap();
    });
    r.host.probing.notified().await;
    // The installer is confirmed gone while that check is still sampling.
    r.host.answer_idle(&["idle"; 1000]);
    // The watcher looks every 10 s, inside the 15 s a probe may take.
    tokio::time::advance(Duration::from_secs(11)).await;
    settle().await;
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    // The check finishes and stores its inventory: it began before the confirmation, so it does
    // not end the unknown state.
    *locked(&r.host.probe_gate) = None;
    gate.notify_one();
    check.await.unwrap();
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    assert!(r.installs.status(&r.web).unknown_since_ms.is_some());
    // A check that begins after the confirmation does.
    r.rescan().await;
    assert_eq!(r.runs.rows()[0].phase, RunPhase::Ended);
    assert!(r.installs.status(&r.web).unknown_since_ms.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_retry_that_succeeds_never_brings_the_old_interruption_back_at_a_restart() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    let old = r.runs.rows()[0].record.id.clone();
    // Retry: the result is dismissed, a new plan is built and run, and it succeeds.
    r.installs.dismiss(&r.web).unwrap();
    r.host.on_step(|_| Reply::Exit(0, ""));
    r.host.set_runtimes(Ok(TMUX_34));
    let status = r.install().await;
    assert!(status.ready);
    // The new run's first write closed the old row with it, in one atomic write.
    let batches = locked(&r.runs.batches).clone();
    // The first run was written alone; the retry's first write carried both rows.
    let batch = batches.last().expect("a retry wrote");
    assert_eq!(batches.len(), 2, "{batches:?}");
    assert_eq!(batch.len(), 2);
    assert_eq!(batch[0].1, RunPhase::Running);
    assert_eq!(batch[1], (old, RunPhase::Ended));
    // Nothing is open, so a restart finds nothing to bring back.
    assert!(r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended));
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Idle);
    assert!(after.status(&r.web).unknown_since_ms.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_retry_that_cannot_be_recorded_leaves_the_old_interruption_for_the_next_start() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    let started = r.runs.rows()[0].record.started_ms;
    r.installs.dismiss(&r.web).unwrap();
    let plan = r.plan().await.unwrap();
    r.runs.fail_puts.store(true, Ordering::SeqCst);
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(
        status.outcome.unwrap().outcome,
        Outcome::Rejected(Difference::Record)
    );
    // The old run is neither closed nor lost, in this process or after a restart.
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    assert_eq!(r.installs.status(&r.web).unknown_since_ms, Some(started));
    r.runs.fail_puts.store(false, Ordering::SeqCst);
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).unknown_since_ms, Some(started));
}

#[tokio::test(start_paused = true)]
async fn dismissing_the_result_never_hides_a_pending_check() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    let started = r.runs.rows()[0].record.started_ms;
    assert_eq!(r.installs.status(&r.web).unknown_since_ms, Some(started));
    // The result is closed, an offer is built and withdrawn: the host is still unknown.
    r.installs.dismiss(&r.web).unwrap();
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle);
    assert_eq!(r.installs.status(&r.web).unknown_since_ms, Some(started));
    r.plan().await.unwrap();
    assert_eq!(r.installs.status(&r.web).unknown_since_ms, Some(started));
    r.installs.cancel(&r.web).unwrap();
    assert_eq!(r.installs.status(&r.web).unknown_since_ms, Some(started));
    // Only a check that read the runtimes ends it.
    r.rescan().await;
    assert!(r.installs.status(&r.web).unknown_since_ms.is_none());
}

/// What a restart shows of the host after a retry that ended without writing a record of its own:
/// the earlier interruption, still open, with the time it started.
async fn still_unknown_after_a_restart(r: &Rig, started: u64, what: &str) {
    assert_eq!(r.runs.rows().len(), 1, "{what}: no row was added");
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck, "{what}");
    assert_eq!(
        r.installs.status(&r.web).unknown_since_ms,
        Some(started),
        "{what}"
    );
    let after = restarted(r);
    after.recover().await;
    let status = after.status(&r.web);
    assert_eq!(
        status.unknown_since_ms,
        Some(started),
        "{what}: after a restart"
    );
    assert_eq!(
        status.outcome.map(|o| o.outcome),
        Some(Outcome::Interrupted(Interruption::Cancelled)),
        "{what}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_retry_that_ends_before_its_first_write_never_closes_the_earlier_interruption() {
    // An expired plan and a rejected one: neither wrote a record, so neither may write the row of
    // the run before.
    type Retry = fn(&Rig);
    let cases: [(&str, Retry); 2] = [
        ("expired", |r| {
            r.clock.0.fetch_add(PLAN_TTL_MS + 1, Ordering::SeqCst);
        }),
        ("rejected", |r| {
            *locked(&r.guard.read) = Ok(GuardRead {
                label: "web".into(),
                confirm_name: None,
                revision: 99,
            });
        }),
    ];
    for (what, spoil) in cases {
        let r = rig(FACTS_APT_USER).checked().await;
        awaiting_a_check(&r).await;
        let started = r.runs.rows()[0].record.started_ms;
        r.installs.dismiss(&r.web).unwrap();
        let plan = r.plan().await.unwrap();
        spoil(&r);
        let status = r.run(&plan.id).await.unwrap();
        // The retry ended, and the earlier interruption is exactly where it was.
        assert!(status.outcome.is_some(), "{what}");
        assert!(!status.ready, "{what}");
        still_unknown_after_a_restart(&r, started, what).await;
    }
}

#[tokio::test(start_paused = true)]
async fn an_offer_withdrawn_before_a_claim_leaves_the_earlier_interruption_open() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    let started = r.runs.rows()[0].record.started_ms;
    r.installs.dismiss(&r.web).unwrap();
    r.plan().await.unwrap();
    r.installs.cancel(&r.web).unwrap();
    still_unknown_after_a_restart(&r, started, "withdrawn offer").await;
}

#[tokio::test(start_paused = true)]
async fn a_retry_cancelled_after_its_first_write_carries_the_unknown_state_on_its_own_row() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.installs.dismiss(&r.web).unwrap();
    let plan = r.plan().await.unwrap();
    // The cancel lands while the claim reads the host: the run has written its row by then, so
    // that row replaces the older one in the same write and is itself pending.
    let installs = Arc::clone(&r.installs);
    let web = r.web.clone();
    r.host.during_facts(move || {
        installs.cancel(&web).unwrap();
    });
    r.run(&plan.id).await.unwrap();
    let rows = r.runs.rows();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows.iter()
            .filter(|row| row.phase != RunPhase::Ended)
            .count(),
        1
    );
    let open = rows
        .iter()
        .find(|row| row.phase != RunPhase::Ended)
        .unwrap();
    assert_eq!(open.phase, RunPhase::AwaitingCheck);
    assert_eq!(open.record.id, plan.id);
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(
        after.status(&r.web).unknown_since_ms,
        Some(open.record.started_ms)
    );
}

/// A retry of an interrupted run, started a minute later and ended in `how` after it wrote its own
/// row. Returns when the retry has ended.
async fn retry_ending(r: &Rig, how: &str) {
    r.clock.0.fetch_add(60_000, Ordering::SeqCst);
    r.installs.dismiss(&r.web).unwrap();
    let plan = r.plan().await.unwrap();
    match how {
        // The retry has written its row and waits for its channel; the host changes, or the
        // person cancels, before any command is sent.
        "guard" | "binding" | "cancel before the first command" => {
            let open = Arc::new(Notify::new());
            *locked(&r.host.open_gate) = Some(Arc::clone(&open));
            let installs = Arc::clone(&r.installs);
            let events = Arc::clone(&r.events);
            let web = r.web.clone();
            let id = plan.id.clone();
            let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
            r.host.opening.notified().await;
            match how {
                "guard" => {
                    *locked(&r.guard.read) = Ok(GuardRead {
                        label: "web".into(),
                        confirm_name: None,
                        revision: 99,
                    });
                }
                "binding" => *locked(&r.bind.0) = Some("b2".into()),
                _ => r.installs.cancel(&r.web).unwrap(),
            }
            *locked(&r.host.open_gate) = None;
            open.notify_one();
            run.await.unwrap().unwrap();
            // The binding was edited back so that later checks on the recorded endpoint count.
            *locked(&r.bind.0) = Some("b1".into());
        }
        "link drop before the first command" => {
            r.host.on_step(|_| Reply::Lost);
            r.run(&plan.id).await.unwrap();
        }
        "cancel after a command was sent" => {
            r.host.on_step(|_| Reply::Hang);
            let installs = Arc::clone(&r.installs);
            let events = Arc::clone(&r.events);
            let web = r.web.clone();
            let id = plan.id.clone();
            let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
            settle().await;
            r.installs.cancel(&r.web).unwrap();
            run.await.unwrap().unwrap();
        }
        "its check could not read the host" => {
            r.host.on_step(|_| Reply::Exit(0, ""));
            r.host
                .set_runtimes(Err(ExecError::Unreachable("gone".into())));
            r.run(&plan.id).await.unwrap();
        }
        other => panic!("{other}"),
    }
    // Idle reads from here on, so a stop that needed the host to be quiet is confirmed gone.
    r.host.answer_idle(&["idle"; 1000]);
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn a_retry_that_ends_after_its_first_write_hands_the_interruption_to_its_own_row() {
    let endings = [
        "guard",
        "binding",
        "cancel before the first command",
        "link drop before the first command",
        "cancel after a command was sent",
        "its check could not read the host",
    ];
    for how in endings {
        let r = rig(FACTS_APT_USER).checked().await;
        awaiting_a_check(&r).await;
        let original = r.runs.rows()[0].record.started_ms;
        retry_ending(&r, how).await;
        // The retry's row carries the original time and awaits a check; the older row is closed,
        // and exactly one row is open.
        let rows = r.runs.rows();
        let open: Vec<_> = rows
            .iter()
            .filter(|row| row.phase != RunPhase::Ended)
            .collect();
        assert_eq!(open.len(), 1, "{how}: {rows:?}");
        assert_eq!(open[0].phase, RunPhase::AwaitingCheck, "{how}");
        assert_eq!(open[0].record.inherits_since_ms, Some(original), "{how}");
        assert_ne!(
            open[0].record.started_ms, original,
            "{how}: a row of its own"
        );
        assert_eq!(
            r.installs.status(&r.web).unknown_since_ms,
            Some(original),
            "{how}"
        );
        // After a restart the warning and the original time are still there.
        let after = restarted(&r);
        after.recover().await;
        assert_eq!(
            after.status(&r.web).unknown_since_ms,
            Some(original),
            "{how}: after a restart"
        );
        // Only a qualifying check ends it, whichever row carries it, and then it is gone for good.
        r.host.set_runtimes(Ok(""));
        r.rescan().await;
        assert!(
            r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended),
            "{how}"
        );
        let later = restarted(&r);
        later.recover().await;
        assert!(later.status(&r.web).unknown_since_ms.is_none(), "{how}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_retry_that_succeeds_is_ended_by_its_own_fresh_check_and_nothing_is_left_unknown() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.clock.0.fetch_add(60_000, Ordering::SeqCst);
    r.installs.dismiss(&r.web).unwrap();
    r.host.on_step(|_| Reply::Exit(0, ""));
    r.host.set_runtimes(Ok(TMUX_34));
    let status = r.install().await;
    assert!(status.ready);
    assert!(status.unknown_since_ms.is_none());
    assert!(r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended));
    let after = restarted(&r);
    after.recover().await;
    assert!(after.status(&r.web).unknown_since_ms.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_check_that_resolves_the_interruption_while_the_retry_rereads_the_host_closes_it_for_good()
 {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.installs.dismiss(&r.web).unwrap();
    let plan = r.plan().await.unwrap();
    // The retry is confirmed and is reading the host again when a check reads the runtimes.
    let gate = Arc::new(Notify::new());
    *locked(&r.host.facts_gate) = Some(Arc::clone(&gate));
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    r.host.reading_facts.notified().await;
    r.rescan().await;
    // The interruption is resolved: its row is closed, and the slot no longer holds it.
    assert!(r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended));
    assert!(r.installs.status(&r.web).unknown_since_ms.is_none());
    // The retry goes on and succeeds. Nothing of the closed row is written again.
    *locked(&r.host.facts_gate) = None;
    gate.notify_one();
    r.host.on_step(|_| Reply::Exit(0, ""));
    r.host.set_runtimes(Ok(TMUX_34));
    run.await.unwrap().unwrap();
    assert!(
        r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended),
        "{:?}",
        r.runs.rows()
    );
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Idle);
    assert!(after.status(&r.web).unknown_since_ms.is_none());
}

#[tokio::test(start_paused = true)]
async fn a_run_on_another_endpoint_does_not_inherit_and_only_a_check_of_the_first_endpoint_ends_it()
{
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    let original = r.runs.rows()[0].record.started_ms;
    let old_id = r.runs.rows()[0].record.id.clone();
    // The saved host now points at another endpoint, and a check of that endpoint is made.
    let on = |binding: &str| {
        *locked(&r.leases.binding) = Some(binding.into());
        *locked(&r.bind.0) = Some(binding.into());
    };
    on("b2");
    r.clock.0.fetch_add(60_000, Ordering::SeqCst);
    r.preflight
        .run_with(&r.web, OsFamily::Posix, 9, Some("b2".into()), &*r.host)
        .await
        .unwrap();
    // A check of the other endpoint does not end the interruption of the first.
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
    r.installs.dismiss(&r.web).unwrap();
    r.host.on_step(|_| Reply::Exit(0, ""));
    r.host.set_runtimes(Ok(TMUX_34));
    let status = r.install().await;
    assert!(status.ready);
    // The new run, on the new endpoint, did not inherit: it has its own row, closed, and the
    // older row is untouched and still pending on its own binding.
    let rows = r.runs.rows();
    let old = rows.iter().find(|row| row.record.id == old_id).unwrap();
    assert_eq!(old.phase, RunPhase::AwaitingCheck);
    let new = rows.iter().find(|row| row.record.id != old_id).unwrap();
    assert_eq!(new.record.inherits_since_ms, None);
    assert_eq!(new.record.binding.as_deref(), Some("b2"));
    assert_eq!(new.phase, RunPhase::Ended);
    // The host stays unknown since the original time, also after the new run's own check and a
    // restart.
    assert_eq!(r.installs.status(&r.web).unknown_since_ms, Some(original));
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).unknown_since_ms, Some(original));
    // Back on the first endpoint, a check of it ends the interruption, and then it is gone.
    on("b1");
    r.rescan().await;
    assert!(r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended));
    // The restarted process is the one that observes checks now.
    assert!(after.status(&r.web).unknown_since_ms.is_none());
    let later = restarted(&r);
    later.recover().await;
    assert!(later.status(&r.web).unknown_since_ms.is_none());
}

/// A row as the store holds it for a run on `binding`.
fn stored(r: &Rig, id: &str, binding: &str, started_ms: u64, phase: RunPhase) -> StoredRun {
    let awaiting = phase == RunPhase::AwaitingCheck;
    StoredRun {
        record: RunRecord {
            id: id.into(),
            host: r.web.clone(),
            runtime: InstallRuntime::Tmux,
            account: "deploy (uid 1000)".into(),
            argv: vec!["sudo -n true".into()],
            digest: "d".into(),
            binding: Some(binding.into()),
            root: true,
            started_ms,
            inherits_since_ms: None,
            endpoint: format!("ops@{binding}.example:22"),
            programs: String::new(),
            recovery: Recovery::usual(true).encode(),
            step_token: String::new(),
            step_sent_ms: None,
            dispatched_ms: None,
        },
        phase,
        outcome: awaiting.then_some(StoredOutcome::Interrupted),
        ended_ms: awaiting.then_some(started_ms + 1),
        why: awaiting.then_some(Interruption::AppClosed),
    }
}

#[tokio::test(start_paused = true)]
async fn a_recovered_interruption_never_replaces_a_run_on_another_endpoint_whatever_the_order() {
    // Endpoint B has a run that may still be going, endpoint A only awaits a check. The rows come
    // in either order and the clock of one run is later or earlier than the other's: the slot is
    // held for B every time, and A stays pending on its own row.
    for a_first in [true, false] {
        for a_started_later in [true, false] {
            let r = rig(FACTS_APT_USER).checked().await;
            let (a_at, b_at) = if a_started_later {
                (9_000, 1_000)
            } else {
                (1_000, 9_000)
            };
            let a = stored(&r, "run-a", "b1", a_at, RunPhase::AwaitingCheck);
            let b = stored(&r, "run-b", "b2", b_at, RunPhase::Running);
            *locked(&r.runs.rows) = if a_first { vec![a, b] } else { vec![b, a] };
            let after = restarted(&r);
            after.recover().await;
            let label = format!("a_first={a_first} a_started_later={a_started_later}");
            {
                let slots = locked(&after.slots);
                let slot = slots.get(&r.web).expect("a slot");
                assert!(
                    matches!(&slot.phase, Phase::Unconfirmed { plan, .. } if plan.as_str() == "run-b"),
                    "{label}: {:?}",
                    slot.phase
                );
                assert_eq!(slot.record.as_ref().map(|x| x.id.as_str()), Some("run-b"));
                assert!(slot.pending.iter().any(|p| p.run == "run-a"), "{label}");
            }
            assert_eq!(after.status(&r.web).phase, PhaseName::Held, "{label}");
            assert_eq!(
                after.plan(&r.web, InstallRuntime::Tmux).await.unwrap_err(),
                Refusal::InProgress,
                "{label}"
            );
            // A check of A's endpoint ends A's interruption and leaves B's run held.
            r.rescan().await;
            let rows = r.runs.rows();
            let phase = |id: &str| rows.iter().find(|x| x.record.id == id).unwrap().phase;
            assert_eq!(phase("run-a"), RunPhase::Ended, "{label}");
            assert_eq!(phase("run-b"), RunPhase::Held, "{label}");
            assert_eq!(after.status(&r.web).phase, PhaseName::Held, "{label}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_check_that_resolves_the_interruption_before_its_row_lands_is_not_undone_by_that_row() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(&r).await;
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    // The installer is confirmed gone: the slot publishes the interruption as pending and queues
    // its row, which the store is slow to take.
    r.runs.hold_awaiting.store(true, Ordering::SeqCst);
    r.host.answer_idle(&["idle"; 1000]);
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    assert!(r.installs.status(&r.web).unknown_since_ms.is_some());
    // A check that began after the confirmation resolves it while that row is still on its way.
    let preflight = Arc::clone(&r.preflight);
    let host = Arc::clone(&r.host);
    let web = r.web.clone();
    let check = tokio::spawn(async move {
        preflight
            .run_with(&web, OsFamily::Posix, 9, Some("b1".into()), &*host)
            .await
            .unwrap();
    });
    settle().await;
    // The close is not durable yet: the host stays unknown until the store has it.
    assert!(r.installs.status(&r.web).unknown_since_ms.is_some());
    // The slow row lands now. The close was queued behind it, so it is the last word.
    r.runs.release.notify_one();
    check.await.unwrap();
    settle().await;
    assert!(
        r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended),
        "{:?}",
        r.runs.rows()
    );
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Idle);
    assert!(after.status(&r.web).unknown_since_ms.is_none());
}

#[tokio::test(start_paused = true)]
async fn an_interruption_on_another_endpoint_is_named_and_leaves_this_endpoints_state_alone() {
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.runs.rows) = vec![stored(&r, "run-a", "b1", 5_000, RunPhase::AwaitingCheck)];
    let after = restarted(&r);
    after.recover().await;
    let a = InterruptedView {
        endpoint: "ops@b1.example:22".into(),
        since_ms: 5_000,
        current: true,
    };
    // The host still points at endpoint A: its state is unknown since the interrupted run.
    let status = after.status_now(&r.web).await;
    assert_eq!(status.unknown_since_ms, Some(5_000));
    assert_eq!(status.interrupted, vec![a.clone()]);
    // The saved host now points at endpoint B, whose own check is verified: A's interruption is
    // named with its endpoint and B's result is not unknown.
    *locked(&r.bind.0) = Some("b2".into());
    let status = after.status_now(&r.web).await;
    assert_eq!(status.unknown_since_ms, None);
    assert_eq!(
        status.interrupted,
        vec![InterruptedView {
            current: false,
            ..a
        }]
    );
    // The row of A stays open for a check of A's own endpoint.
    assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
}

#[tokio::test(start_paused = true)]
async fn a_retry_whose_first_write_fails_while_a_check_resolves_the_interruption_leaves_nothing_open()
 {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.installs.dismiss(&r.web).unwrap();
    let sent = r.host.steps_run().len();
    let plan = r.plan().await.unwrap();
    // The retry's first write (the handoff of the interruption) is in flight and will fail.
    r.runs.hold_batches.store(true, Ordering::SeqCst);
    *locked(&r.runs.fail_at) = Some(r.runs.calls.load(Ordering::SeqCst) + 1);
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    settle().await;
    // A check that began after the installer was gone resolves the interruption meanwhile.
    let preflight = Arc::clone(&r.preflight);
    let host = Arc::clone(&r.host);
    let web = r.web.clone();
    let check = tokio::spawn(async move {
        preflight
            .run_with(&web, OsFamily::Posix, 9, Some("b1".into()), &*host)
            .await
            .unwrap();
    });
    settle().await;
    r.runs.release_batch.notify_one();
    let status = run.await.unwrap().unwrap();
    check.await.unwrap();
    settle().await;
    // The retry never started, sent nothing, and left no row. The original row is closed.
    assert_eq!(r.host.steps_run().len(), sent);
    assert_ne!(status.phase, PhaseName::Running);
    let rows = r.runs.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(
        rows.iter().all(|row| row.phase == RunPhase::Ended),
        "{rows:?}"
    );
    // A restart finds nothing open and the host can plan.
    r.runs.hold_batches.store(false, Ordering::SeqCst);
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Idle);
    assert!(after.status(&r.web).unknown_since_ms.is_none());
    assert!(after.plan(&r.web, InstallRuntime::Tmux).await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_retry_whose_first_write_fails_leaves_the_interruption_with_its_own_row() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.installs.dismiss(&r.web).unwrap();
    let sent = r.host.steps_run().len();
    let plan = r.plan().await.unwrap();
    *locked(&r.runs.fail_at) = Some(r.runs.calls.load(Ordering::SeqCst) + 1);
    let status = r.run(&plan.id).await.unwrap();
    assert_ne!(status.phase, PhaseName::Running);
    assert_eq!(r.host.steps_run().len(), sent);
    // The interruption is still pending, on the original row, with its original time.
    let rows = r.runs.rows();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].phase, RunPhase::AwaitingCheck);
    assert!(status.unknown_since_ms.is_some());
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(
        after.status(&r.web).unknown_since_ms,
        status.unknown_since_ms
    );
    // And a check of its endpoint still resolves it.
    r.rescan().await;
    assert!(after.status(&r.web).unknown_since_ms.is_none());
    assert_eq!(r.runs.rows()[0].phase, RunPhase::Ended);
}

/// Points the saved host at `binding`, with no check.
fn repointed(r: &Rig, binding: &str) {
    *locked(&r.leases.binding) = Some(binding.into());
    *locked(&r.bind.0) = Some(binding.into());
}

/// Points the saved host at `binding` and checks it there: tmux absent, verified.
async fn pointed_at(r: &Rig, binding: &str) {
    repointed(r, binding);
    r.preflight
        .run_with(&r.web, OsFamily::Posix, 9, Some(binding.into()), &*r.host)
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_result_is_shown_only_for_the_endpoint_it_happened_on() {
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.runs.rows) = vec![stored(&r, "run-a", "b1", 5_000, RunPhase::AwaitingCheck)];
    let after = restarted(&r);
    after.recover().await;
    // On endpoint A the result is A's, with its retry.
    let on_a = after.status_now(&r.web).await;
    assert_eq!(on_a.phase, PhaseName::Ended);
    assert!(on_a.outcome.as_ref().is_some_and(|o| o.retry));
    // Pointed at B, checked and verified: B has no result of its own. A is named in the list and
    // is neither B's result nor a Retry for B.
    pointed_at(&r, "b2").await;
    let on_b = after.status_now(&r.web).await;
    assert_eq!(on_b.phase, PhaseName::Idle);
    assert!(on_b.outcome.is_none() && on_b.plan.is_none() && !on_b.ready);
    assert_eq!(on_b.unknown_since_ms, None);
    assert_eq!(
        on_b.interrupted,
        vec![InterruptedView {
            endpoint: "ops@b1.example:22".into(),
            since_ms: 5_000,
            current: false
        }]
    );
    // Back at A, with no check yet, A's result is there again with its retry.
    repointed(&r, "b1");
    let again = after.status_now(&r.web).await;
    assert_eq!(again.phase, PhaseName::Ended);
    assert!(again.outcome.as_ref().is_some_and(|o| o.retry));
}

#[tokio::test(start_paused = true)]
async fn an_install_on_another_endpoint_has_its_own_result_beside_the_interruption() {
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.runs.rows) = vec![stored(&r, "run-a", "b1", 5_000, RunPhase::AwaitingCheck)];
    let after = restarted(&r);
    after.recover().await;
    pointed_at(&r, "b2").await;
    r.host.on_step(|_| Reply::Exit(0, ""));
    r.host.set_runtimes(Ok(TMUX_34));
    let plan = after
        .plan(&r.web, InstallRuntime::Tmux)
        .await
        .expect("B plans while A awaits a check");
    let status = after.run(&r.web, &plan.id, None, &*r.events).await.unwrap();
    // B's own result, and A's interruption is still only in the list.
    assert_eq!(status.phase, PhaseName::Ended);
    assert!(status.ready);
    assert_eq!(status.unknown_since_ms, None);
    assert_eq!(status.interrupted.len(), 1);
    assert!(!status.interrupted[0].current);
    // At A, B's result is not A's: A shows its warning and no result.
    repointed(&r, "b1");
    let on_a = after.status_now(&r.web).await;
    assert_eq!(on_a.phase, PhaseName::Idle);
    assert!(!on_a.ready);
    assert!(on_a.unknown_since_ms.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_close_the_store_refused_is_retried_by_the_next_qualifying_check() {
    for refused in [1, 2] {
        let r = rig(FACTS_APT_USER).checked().await;
        awaiting_a_check(&r).await;
        // The store refuses the close of the interruption `refused` times.
        r.runs.fail_closes.store(refused, Ordering::SeqCst);
        for attempt in 0..refused {
            r.rescan().await;
            // The close is not durable: the host is still unknown, in memory and in its row.
            assert!(
                r.installs.status(&r.web).unknown_since_ms.is_some(),
                "{refused} {attempt}"
            );
            assert_eq!(r.runs.rows()[0].phase, RunPhase::AwaitingCheck);
        }
        // A restart between the refusals still shows the interruption.
        let after = restarted(&r);
        after.recover().await;
        assert!(after.status(&r.web).unknown_since_ms.is_some());
        // The next check closes it, and nothing comes back.
        r.rescan().await;
        assert!(after.status(&r.web).unknown_since_ms.is_none());
        assert_eq!(r.runs.rows()[0].phase, RunPhase::Ended);
        let again = restarted(&r);
        again.recover().await;
        assert_eq!(again.status(&r.web).phase, PhaseName::Idle);
        assert!(again.status(&r.web).unknown_since_ms.is_none());
    }
}

#[tokio::test(start_paused = true)]
async fn a_qualifying_check_clears_the_unknown_result_it_closed_with_no_second_restart() {
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.runs.rows) = vec![stored(&r, "run-a", "b1", 5_000, RunPhase::AwaitingCheck)];
    let after = restarted(&r);
    after.recover().await;
    // Before the check: the result and the warning.
    let before = after.status_now(&r.web).await;
    assert_eq!(before.phase, PhaseName::Ended);
    assert!(before.outcome.is_some() && before.unknown_since_ms.is_some());
    // A check of the same endpoint reads the runtimes.
    r.rescan().await;
    // Right after it, with no other restart: nothing says the host is unknown, and there is no
    // result to retry. The record of the interruption is only in its row.
    let now = after.status_now(&r.web).await;
    assert_eq!(now.phase, PhaseName::Idle);
    assert!(now.outcome.is_none() && !now.ready && now.plan.is_none());
    assert_eq!(now.unknown_since_ms, None);
    assert_eq!(now.interrupted, Vec::new());
    assert_eq!(r.runs.rows()[0].phase, RunPhase::Ended);
    // And after a restart again.
    let again = restarted(&r);
    again.recover().await;
    let last = again.status_now(&r.web).await;
    assert_eq!(last.phase, PhaseName::Idle);
    assert_eq!(last.unknown_since_ms, None);
}

#[tokio::test(start_paused = true)]
async fn a_run_that_ended_interrupted_here_loses_its_unknown_result_to_a_qualifying_check() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Ended);
    r.rescan().await;
    let status = r.installs.status_now(&r.web).await;
    assert_eq!(status.phase, PhaseName::Idle);
    assert!(status.outcome.is_none());
    assert_eq!(status.unknown_since_ms, None);
}

#[tokio::test(start_paused = true)]
async fn another_endpoint_sees_idle_while_a_run_goes_and_after_it_ends() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(&r).await;
    // The saved host is pointed at B and checked there while A's run goes.
    pointed_at(&r, "b2").await;
    let on_b = r.installs.status_now(&r.web).await;
    assert_eq!(on_b.phase, PhaseName::Idle, "Running on A is not B's");
    assert!(on_b.plan.is_none() && on_b.outcome.is_none());
    // The slot is still busy for any endpoint: B cannot install while A's installer may run.
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::InProgress);
    // At A the run is there, with its Cancel.
    repointed(&r, "b1");
    assert_eq!(
        r.installs.status_now(&r.web).await.phase,
        PhaseName::Running
    );
    // A cancel moves it to Stopping: still not B's.
    r.installs.cancel(&r.web).unwrap();
    repointed(&r, "b2");
    assert_eq!(r.installs.status_now(&r.web).await.phase, PhaseName::Idle);
    // A's run ends and is confirmed gone: B is idle, with A's interruption only in the list.
    r.host.answer_idle(&["idle"; 1000]);
    run.await.unwrap().unwrap();
    let on_b = r.installs.status_now(&r.web).await;
    assert_eq!(on_b.phase, PhaseName::Idle);
    assert_eq!(on_b.unknown_since_ms, None);
    assert_eq!(on_b.interrupted.len(), 1);
    assert!(!on_b.interrupted[0].current);
}

#[tokio::test(start_paused = true)]
async fn two_open_runs_on_one_host_both_settle_in_either_order() {
    for first_is_a in [true, false] {
        let r = rig(FACTS_APT_USER).checked().await;
        let a = stored(&r, "run-a", "b1", 1_000, RunPhase::Running);
        let b = stored(&r, "run-b", "b1", 2_000, RunPhase::Held);
        *locked(&r.runs.rows) = if first_is_a { vec![a, b] } else { vec![b, a] };
        r.host.answer_idle(&["busy"; 1000]);
        let after = restarted(&r);
        after.recover().await;
        settle().await;
        assert_eq!(after.status(&r.web).phase, PhaseName::Held, "{first_is_a}");
        // Both installers exit: the one the slot shows and the one it displaced.
        r.host.answer_idle(&["idle"; 1000]);
        tokio::time::advance(Duration::from_secs(25)).await;
        settle().await;
        let rows = r.runs.rows();
        assert!(
            rows.iter().all(|row| row.phase == RunPhase::AwaitingCheck),
            "{first_is_a}: {:?}",
            rows.iter()
                .map(|x| (x.record.id.clone(), x.phase))
                .collect::<Vec<_>>()
        );
        assert_eq!(after.status(&r.web).phase, PhaseName::Ended, "{first_is_a}");
        // A check that began after that ends both interruptions for good.
        r.rescan().await;
        assert!(
            r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended),
            "{first_is_a}"
        );
        assert_eq!(after.status(&r.web).unknown_since_ms, None, "{first_is_a}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_check_that_began_while_a_retry_ran_never_ends_the_interruption_its_stop_renewed() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    // A retry inherits the interruption, sends its command and runs.
    r.installs.dismiss(&r.web).unwrap();
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(&r).await;
    // A check begins sampling the host while the installer runs.
    let gate = Arc::new(Notify::new());
    *locked(&r.host.probe_gate) = Some(Arc::clone(&gate));
    let preflight = Arc::clone(&r.preflight);
    let host = Arc::clone(&r.host);
    let web = r.web.clone();
    let check = tokio::spawn(async move {
        preflight
            .run_with(&web, OsFamily::Posix, 7, Some("b1".into()), &*host)
            .await
            .unwrap();
    });
    r.host.probing.notified().await;
    // The retry is cancelled and its installer is confirmed gone at once, while the check still
    // samples (no time passes, so the probe does not time out).
    r.host.answer_idle(&["idle"; 1000]);
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Ended);
    // The check completes after the confirmation. It began while the installer ran, so it may
    // have read tmux mid-install: the interruption stays.
    *locked(&r.host.probe_gate) = None;
    gate.notify_waiters();
    check.await.unwrap();
    assert!(r.installs.status(&r.web).unknown_since_ms.is_some());
    assert!(
        r.runs
            .rows()
            .iter()
            .any(|row| row.phase == RunPhase::AwaitingCheck)
    );
    // A check that begins after it does end it.
    r.rescan().await;
    assert_eq!(r.installs.status(&r.web).unknown_since_ms, None);
}

#[tokio::test(start_paused = true)]
async fn a_retry_never_takes_an_entry_whose_close_is_still_in_the_queue() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    // A qualifying check closes the interruption, and the store is slow to take the close.
    r.runs.hold_closes.store(true, Ordering::SeqCst);
    let preflight = Arc::clone(&r.preflight);
    let host = Arc::clone(&r.host);
    let web = r.web.clone();
    let check = tokio::spawn(async move {
        preflight
            .run_with(&web, OsFamily::Posix, 9, Some("b1".into()), &*host)
            .await
            .unwrap();
    });
    settle().await;
    // While the close waits, the person retries. The retry's first write is behind the close.
    let plan = r.plan().await.unwrap();
    r.host.on_step(|_| Reply::Hang);
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    settle().await;
    r.runs.hold_closes.store(false, Ordering::SeqCst);
    r.runs.release_close.notify_one();
    check.await.unwrap();
    settle().await;
    // The retry began with nothing to inherit: its first write carried one row, and its row does
    // not claim the interruption the check just closed.
    let batches = locked(&r.runs.batches).clone();
    assert_eq!(batches.last().map(Vec::len), Some(1), "{batches:?}");
    let rows = r.runs.rows();
    let open: Vec<_> = rows
        .iter()
        .filter(|row| row.phase != RunPhase::Ended)
        .collect();
    assert_eq!(open.len(), 1, "{rows:?}");
    assert_eq!(open[0].record.inherits_since_ms, None);
    assert_eq!(r.installs.status(&r.web).unknown_since_ms, None);
    run.abort();
}

#[tokio::test(start_paused = true)]
async fn a_deleted_host_keeps_no_row_and_recovery_builds_no_slot_for_it() {
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.runs.rows) = vec![
        stored(&r, "run-held", "b1", 5_000, RunPhase::Held),
        stored(&r, "run-open", "b1", 6_000, RunPhase::AwaitingCheck),
    ];
    let before = restarted(&r);
    before.recover().await;
    assert_eq!(before.status(&r.web).phase, PhaseName::Held);
    // The host is deleted.
    before.forget(&r.web).await;
    assert_eq!(before.status(&r.web).phase, PhaseName::Idle);
    assert_eq!(r.runs.rows(), Vec::new());
    // After a restart there is nothing to recover for it, and the host name can be used again.
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Idle);
    assert!(after.slots_of(&r.web).is_none());
}

#[tokio::test(start_paused = true)]
async fn a_success_is_not_ready_while_the_close_of_the_interruption_it_inherited_is_refused() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.installs.dismiss(&r.web).unwrap();
    r.host.on_step(|_| Reply::Exit(0, ""));
    r.host.set_runtimes(Ok(TMUX_34));
    // The retry installs and its own check reads tmux, which ends the inherited interruption,
    // and the store refuses that close.
    r.runs.fail_closes.store(1, Ordering::SeqCst);
    let status = r.install().await;
    assert_eq!(status.phase, PhaseName::Ended);
    assert!(status.unknown_since_ms.is_some());
    assert!(!status.ready, "ready beside an unknown host");
    // The next check closes it, and the success reads as ready again.
    r.rescan().await;
    let after = r.installs.status_now(&r.web).await;
    assert_eq!(after.unknown_since_ms, None);
    assert!(after.ready);
}

/// Against slots that hold something (an offer, a held run, an interruption that waits for a
/// check), a link that drops and comes back, a rescan and a read of the inventory never send an
/// install command: only reads reach the host.
#[tokio::test(start_paused = true)]
async fn a_dropped_and_restored_link_and_a_rescan_send_no_command_to_a_populated_slot() {
    async fn quiet(r: &Rig, what: &str, steps_before: usize) {
        // The link drops and comes back, the host is checked, and the slot is read.
        r.leases.live.store(false, Ordering::SeqCst);
        assert!(r.leases.lease(&r.web).await.is_err(), "{what}");
        r.leases.live.store(true, Ordering::SeqCst);
        r.rescan().await;
        let _ = r.preflight.inventory_get(&r.web).await.unwrap();
        let _ = r.installs.status_now(&r.web).await;
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        tokio::time::advance(Duration::from_secs(30)).await;
        for _ in 0..64 {
            tokio::task::yield_now().await;
        }
        assert_eq!(r.host.steps_run().len(), steps_before, "{what}");
    }
    // An offer that nobody claimed.
    let r = rig(FACTS_APT_USER).checked().await;
    r.plan().await.unwrap();
    quiet(&r, "offer", 0).await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Offered);
    // A run that was cancelled and whose installer still runs: the watcher reads, never writes.
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    r.host.on_step(|_| Reply::Hang);
    let plan = r.plan().await.unwrap();
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
    let sent = r.host.steps_run().len();
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    quiet(&r, "held", sent).await;
    // An interruption waiting for a check, after a restart.
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.runs.rows) = vec![stored(&r, "run-a", "b1", 5_000, RunPhase::AwaitingCheck)];
    let after = restarted(&r);
    after.recover().await;
    quiet(&r, "awaiting", 0).await;
}

/// The fake host cuts every reply at the request's limit and flags it, as the adapters do, and puts
/// a login banner before the frame. The stop probe must fit.
#[tokio::test(start_paused = true)]
async fn the_stop_probe_fits_its_limit_after_a_lost_link_and_again_after_a_restart() {
    // A link lost mid-run: the installer is confirmed gone by the probe and the slot is freed.
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.on_step(|_| Reply::Lost);
    let status = r.install().await;
    assert_ne!(status.phase, PhaseName::Held, "{status:?}");
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Ended);
    // Every idle request leaves room for its frame and a banner.
    let caps: Vec<usize> = locked(&r.host.requests)
        .iter()
        .filter(|req| is_idle_request(req))
        .map(|req| req.max_output)
        .collect();
    assert_ne!(caps.len(), 0);
    assert!(caps.iter().all(|c| *c >= facts::IDLE_REPLY_CAP), "{caps:?}");
    // A restart finds the run held, and the same probe frees it.
    let r = rig(FACTS_APT_USER).checked().await;
    *locked(&r.runs.rows) = vec![stored(&r, "run-a", "b1", 5_000, RunPhase::Held)];
    r.host.answer_idle(&["busy"; 1000]);
    let after = restarted(&r);
    after.recover().await;
    settle().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Held);
    r.host.answer_idle(&["idle"; 1000]);
    tokio::time::advance(Duration::from_secs(25)).await;
    settle().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Ended);
}

#[tokio::test(start_paused = true)]
async fn a_refused_close_after_the_handoff_keeps_the_warning_on_the_retry_row_through_a_restart() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.installs.dismiss(&r.web).unwrap();
    let plan = r.plan().await.unwrap();
    // The retry's first write is in flight, and a check that began after the installer was gone
    // closes the interruption meanwhile. The handoff commits and the close is refused.
    r.runs.hold_batches.store(true, Ordering::SeqCst);
    r.runs.fail_closes.store(1, Ordering::SeqCst);
    r.host.on_step(|_| Reply::Exit(1, "boom\n"));
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    settle().await;
    let preflight = Arc::clone(&r.preflight);
    let host = Arc::clone(&r.host);
    let web = r.web.clone();
    let check = tokio::spawn(async move {
        preflight
            .run_with(&web, OsFamily::Posix, 9, Some("b1".into()), &*host)
            .await
            .unwrap();
    });
    settle().await;
    r.runs.hold_batches.store(false, Ordering::SeqCst);
    r.runs.release_batch.notify_one();
    // The retry then fails: its own end must not end the only row that carries the warning.
    run.await.unwrap().unwrap();
    check.await.unwrap();
    settle().await;
    let status = r.installs.status_now(&r.web).await;
    assert!(status.unknown_since_ms.is_some(), "{status:?}");
    // The durable record agrees: a restart still shows the interruption.
    let after = restarted(&r);
    after.recover().await;
    assert!(after.status(&r.web).unknown_since_ms.is_some());
    let open: Vec<_> = r
        .runs
        .rows()
        .into_iter()
        .filter(|row| row.phase != RunPhase::Ended)
        .collect();
    assert_eq!(open.len(), 1, "{open:?}");
}

#[tokio::test(start_paused = true)]
async fn a_held_close_that_fails_after_a_cancel_keeps_the_warning_on_the_retry_row() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.installs.dismiss(&r.web).unwrap();
    let gate = Arc::new(Notify::new());
    *locked(&r.host.open_gate) = Some(Arc::clone(&gate));
    let plan = r.plan().await.unwrap();
    // The retry's first write is in flight, and the close of the interruption will be refused.
    r.runs.hold_batches.store(true, Ordering::SeqCst);
    r.runs.hold_closes.store(true, Ordering::SeqCst);
    r.runs.fail_closes.store(1, Ordering::SeqCst);
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    settle().await;
    // A check that began after the installer was gone closes it: the close waits behind the
    // handoff, and is itself held in the store.
    let preflight = Arc::clone(&r.preflight);
    let host = Arc::clone(&r.host);
    let web = r.web.clone();
    let check = tokio::spawn(async move {
        preflight
            .run_with(&web, OsFamily::Posix, 9, Some("b1".into()), &*host)
            .await
            .unwrap();
    });
    settle().await;
    // The handoff commits and the retry reaches the channel. It is cancelled before any command,
    // and its final write is queued while the close is still held.
    r.runs.hold_batches.store(false, Ordering::SeqCst);
    r.runs.release_batch.notify_one();
    settle().await;
    r.installs.cancel(&r.web).unwrap();
    *locked(&r.host.open_gate) = None;
    gate.notify_waiters();
    settle().await;
    // The close fails now. The only durable row that carries the warning must stay open.
    r.runs.hold_closes.store(false, Ordering::SeqCst);
    r.runs.release_close.notify_one();
    settle().await;
    run.await.unwrap().unwrap();
    check.await.unwrap();
    settle().await;
    let status = r.installs.status_now(&r.web).await;
    assert!(status.unknown_since_ms.is_some(), "{status:?}");
    let open: Vec<_> = r
        .runs
        .rows()
        .into_iter()
        .filter(|row| row.phase != RunPhase::Ended)
        .collect();
    assert_eq!(open.len(), 1, "{:?}", r.runs.rows());
    assert!(open[0].record.inherits_since_ms.is_some() || open[0].phase == RunPhase::AwaitingCheck);
    let after = restarted(&r);
    after.recover().await;
    assert!(after.status(&r.web).unknown_since_ms.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_held_close_that_lands_after_a_cancel_leaves_nothing_open() {
    let r = rig(FACTS_APT_USER).checked().await;
    awaiting_a_check(&r).await;
    r.installs.dismiss(&r.web).unwrap();
    let gate = Arc::new(Notify::new());
    *locked(&r.host.open_gate) = Some(Arc::clone(&gate));
    let plan = r.plan().await.unwrap();
    r.runs.hold_batches.store(true, Ordering::SeqCst);
    r.runs.hold_closes.store(true, Ordering::SeqCst);
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    settle().await;
    let preflight = Arc::clone(&r.preflight);
    let host = Arc::clone(&r.host);
    let web = r.web.clone();
    let check = tokio::spawn(async move {
        preflight
            .run_with(&web, OsFamily::Posix, 9, Some("b1".into()), &*host)
            .await
            .unwrap();
    });
    settle().await;
    r.runs.hold_batches.store(false, Ordering::SeqCst);
    r.runs.release_batch.notify_one();
    settle().await;
    r.installs.cancel(&r.web).unwrap();
    *locked(&r.host.open_gate) = None;
    gate.notify_waiters();
    settle().await;
    r.runs.hold_closes.store(false, Ordering::SeqCst);
    r.runs.release_close.notify_one();
    settle().await;
    run.await.unwrap().unwrap();
    check.await.unwrap();
    settle().await;
    // The close landed: the interruption is resolved, and no row of the retry reopens it.
    assert_eq!(r.installs.status_now(&r.web).await.unknown_since_ms, None);
    assert!(
        r.runs.rows().iter().all(|row| row.phase == RunPhase::Ended),
        "{:?}",
        r.runs.rows()
    );
    let after = restarted(&r);
    after.recover().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Idle);
}

/// The retry's handoff is in flight and a check queues the close of the original interruption.
/// The retry then sends a command, so it changes the host, and is cancelled before the close
/// lands. Its stop is a new interruption, which the close of the first cannot end: the check may
/// have sampled the host before the command ran.
#[tokio::test(start_paused = true)]
async fn a_close_of_the_first_interruption_never_ends_the_one_a_dispatching_retry_made() {
    for refused in [false, true] {
        let r = rig(FACTS_APT_USER).checked().await;
        awaiting_a_check(&r).await;
        r.installs.dismiss(&r.web).unwrap();
        let plan = r.plan().await.unwrap();
        r.runs.hold_batches.store(true, Ordering::SeqCst);
        r.runs.hold_closes.store(true, Ordering::SeqCst);
        r.runs
            .fail_closes
            .store(usize::from(refused), Ordering::SeqCst);
        r.host.on_step(|_| Reply::Hang);
        // No marker: the only row the retry writes after its first is the one that records its step.
        r.host.marker.store(false, Ordering::SeqCst);
        let installs = Arc::clone(&r.installs);
        let events = Arc::clone(&r.events);
        let web = r.web.clone();
        let id = plan.id.clone();
        let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
        settle().await;
        // The check began after the first installer was gone: its close queues behind the handoff.
        let preflight = Arc::clone(&r.preflight);
        let host = Arc::clone(&r.host);
        let web = r.web.clone();
        let check = tokio::spawn(async move {
            preflight
                .run_with(&web, OsFamily::Posix, 9, Some("b1".into()), &*host)
                .await
                .unwrap();
        });
        settle().await;
        // The handoff commits. The record of the step queues behind the close that is held, and
        // the command goes out only when its record is acknowledged: not while the close is in
        // flight.
        r.runs.hold_batches.store(false, Ordering::SeqCst);
        r.runs.release_batch.notify_one();
        settle().await;
        assert_eq!(
            r.host.steps_run().len(),
            1,
            "{refused}: the command waits behind the held close"
        );
        // The close lands, or is refused; the step's record follows and the command is sent.
        r.runs.hold_closes.store(false, Ordering::SeqCst);
        r.runs.release_close.notify_one();
        settle().await;
        assert_eq!(
            r.host.steps_run().len(),
            2,
            "{refused}: the command was sent"
        );
        // The row of the step, decided while the close was in flight, says what the close came to:
        // it carries the interruption when the close was refused and not when it landed.
        let retry_row = r
            .runs
            .rows()
            .into_iter()
            .find(|row| row.record.id == plan.id)
            .unwrap();
        assert_eq!(
            retry_row.record.inherits_since_ms.is_some(),
            refused,
            "{refused}: {retry_row:?}"
        );
        // It is cancelled, and its installer is gone.
        r.host.answer_idle(&["idle"; 1000]);
        r.installs.cancel(&r.web).unwrap();
        settle().await;
        run.await.unwrap().unwrap();
        check.await.unwrap();
        settle().await;
        // The new interruption is there, in memory and in a row, and through a restart.
        let status = r.installs.status_now(&r.web).await;
        assert!(status.unknown_since_ms.is_some(), "{refused}: {status:?}");
        let open: Vec<_> = r
            .runs
            .rows()
            .into_iter()
            .filter(|row| row.phase != RunPhase::Ended)
            .collect();
        assert_eq!(open.len(), 1, "{refused}: {:?}", r.runs.rows());
        assert_eq!(open[0].phase, RunPhase::AwaitingCheck, "{refused}");
        let after = restarted(&r);
        after.recover().await;
        assert!(
            after.status(&r.web).unknown_since_ms.is_some(),
            "{refused}: lost at a restart"
        );
        // Only a check that began after the retry's stop ends it.
        r.rescan().await;
        assert_eq!(after.status(&r.web).unknown_since_ms, None, "{refused}");
    }
}

/// The idle checks the host was asked, by their words.
fn idle_asks(r: &Rig) -> Vec<Vec<String>> {
    locked(&r.host.requests)
        .iter()
        .filter(|req| is_idle_request(req))
        .map(|req| req.argv.clone())
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_restart_asks_the_stop_check_with_the_programs_and_the_step_token_of_the_runs_record() {
    let r = rig(FACTS_APT_USER).checked().await;
    let mut held = stored(&r, "run-a", "b1", 5_000, RunPhase::Held);
    held.record.programs = "dnf|dnf5|microdnf|rpm|yum|/usr/bin/dnf5".into();
    held.record.step_token = "0123456789abcdef0123456789abcdef".into();
    held.record.recovery = Recovery::usual(false).encode();
    *locked(&r.runs.rows) = vec![held];
    r.host.answer_idle(&["busy"; 1000]);
    let after = restarted(&r);
    after.recover().await;
    settle().await;
    tokio::time::advance(Duration::from_secs(25)).await;
    settle().await;
    let asked = idle_asks(&r);
    assert_ne!(asked.len(), 0);
    for argv in asked {
        let at = argv.iter().position(|w| w == "tauminus-probe").unwrap();
        assert_eq!(
            argv.get(at + 6).map(String::as_str),
            Some("dnf|dnf5|microdnf|rpm|yum|/usr/bin/dnf5"),
            "{argv:?}"
        );
        // The token goes in two halves, so that it is whole in no command line of the check.
        assert_eq!(argv[at + 7], "0123456789abcdef", "{argv:?}");
        assert_eq!(argv[at + 8], "0123456789abcdef", "{argv:?}");
        assert!(
            argv.iter()
                .all(|w| !w.contains("0123456789abcdef0123456789abcdef"))
        );
        // The check runs by absolute paths from the record, in an empty environment: `env -i`
        // first, then the shell, the loader.
        assert_eq!(
            argv[..7],
            [
                "/usr/bin/env",
                "-i",
                "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
                "/usr/bin/bash",
                "--noprofile",
                "--norc",
                "--posix"
            ],
            "{argv:?}"
        );
        assert_eq!(argv[at - 1], facts::PROBE_LOADER, "{argv:?}");
        assert_eq!(argv[at + 2], "/usr/bin/ps", "{argv:?}");
    }
    assert_eq!(after.status(&r.web).phase, PhaseName::Held);
}

/// A step is recorded and acknowledged before it is sent, with its token, and the token is the one
/// the step carries in its own command line.
#[tokio::test(start_paused = true)]
async fn a_step_is_recorded_with_its_token_before_it_is_sent() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    r.host.on_step(|words| {
        if words.iter().any(|w| w == "install") {
            Reply::Hang
        } else {
            Reply::Exit(0, "")
        }
    });
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let run = tokio::spawn(async move { installs.run(&web, &plan.id, None, &*events).await });
    settle().await;
    let tokens = r.host.step_tokens();
    assert_eq!(tokens.len(), 3, "{tokens:?}");
    let row = r.runs.rows().pop().unwrap();
    assert_eq!(row.record.step_token, tokens[2]);
    assert_eq!(row.record.step_token.len(), 32);
    assert!(row.record.step_sent_ms.is_some(), "{row:?}");
    // Its marker arrived: it was seen to start.
    assert!(row.record.dispatched_ms.is_some(), "{row:?}");
    // The token of each step is its own.
    assert_ne!(tokens[0], tokens[1]);
    assert_ne!(tokens[1], tokens[2]);
    run.abort();
}

#[tokio::test(start_paused = true)]
async fn a_step_whose_record_the_store_refuses_is_never_sent() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    // The first write of the run lands. The write of the first step is refused.
    *locked(&r.runs.fail_step) = Some(1);
    let status = r.run(&plan.id).await.unwrap();
    assert!(r.host.steps_run().is_empty(), "nothing was sent");
    assert_eq!(
        status.outcome.as_ref().map(|o| &o.outcome),
        Some(&Outcome::Rejected(Difference::Record)),
        "{status:?}"
    );
    assert_eq!(status.phase, PhaseName::Ended);
}

#[tokio::test(start_paused = true)]
async fn a_later_step_whose_record_is_refused_is_not_sent_and_the_run_is_interrupted() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    // The first step is recorded and runs; the record of the second is refused.
    *locked(&r.runs.fail_step) = Some(2);
    r.host.answer_idle(&["idle"; 1000]);
    let status = r.run(&plan.id).await.unwrap();
    assert_eq!(r.host.steps_run().len(), 1, "only the first step was sent");
    assert_eq!(
        status.outcome.as_ref().map(|o| &o.outcome),
        Some(&Outcome::Interrupted(Interruption::Unrecorded)),
        "{status:?}"
    );
    // The first step ran, so the host is unknown until a check reads it.
    assert!(status.unknown_since_ms.is_some(), "{status:?}");
}

#[tokio::test(start_paused = true)]
async fn a_step_is_not_sent_until_its_record_is_acknowledged_and_the_gate_is_read_again_after() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    // The store holds the write that records the step: the first write of the run is atomic, the
    // step's is a single row.
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    // The policy edit lands while the write is in flight: the guard now confirms by typing a name.
    r.runs.hold_steps.store(true, Ordering::SeqCst);
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    settle().await;
    assert!(
        r.host.steps_run().is_empty(),
        "not sent before the acknowledgement"
    );
    *locked(&r.guard.read) = Ok(GuardRead {
        label: "web".into(),
        confirm_name: Some("web".into()),
        revision: 2,
    });
    r.runs.hold_steps.store(false, Ordering::SeqCst);
    r.runs.release_step.notify_one();
    let status = run.await.unwrap().unwrap();
    assert!(
        r.host.steps_run().is_empty(),
        "the guard was read again after the wait"
    );
    assert_eq!(
        status.outcome.as_ref().map(|o| &o.outcome),
        Some(&Outcome::Rejected(Difference::GuardPolicy)),
        "{status:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_step_whose_record_is_never_acknowledged_is_given_up_unsent() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    r.runs.hold_steps.store(true, Ordering::SeqCst);
    let installs = Arc::clone(&r.installs);
    let events = Arc::clone(&r.events);
    let web = r.web.clone();
    let id = plan.id.clone();
    let run = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    settle().await;
    tokio::time::advance(run::RECORD_BOUND + Duration::from_secs(1)).await;
    settle().await;
    // The store answers at last: the rows queued behind the stuck write land, and the run, which
    // already gave the step up, ends.
    r.runs.release_step.notify_one();
    let status = run.await.unwrap().unwrap();
    assert!(r.host.steps_run().is_empty(), "nothing was sent");
    assert_eq!(
        status.outcome.as_ref().map(|o| &o.outcome),
        Some(&Outcome::Rejected(Difference::Record)),
        "{status:?}"
    );
}

/// The link drops after the step was sent, and the step keeps running on the host. Whatever the
/// marker said, the token process holds the slot, now and through a restart, until it ends.
#[tokio::test(start_paused = true)]
async fn a_step_whose_token_process_is_on_the_host_holds_the_slot_until_it_ends() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.survive.store(true, Ordering::SeqCst);
    r.host.on_step(|words| {
        if words.iter().any(|w| w == "install") {
            Reply::Lost
        } else {
            Reply::Exit(0, "")
        }
    });
    let status = r.install().await;
    assert_eq!(status.phase, PhaseName::Held, "{status:?}");
    assert_eq!(status.note, Some(RUNNING_NOTE));
    tokio::time::advance(Duration::from_secs(120)).await;
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    // A restart reads the token from the row and finds the same process.
    let after = restarted(&r);
    after.recover().await;
    settle().await;
    tokio::time::advance(Duration::from_secs(120)).await;
    settle().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Held);
    // The step ends: the watcher of the restarted slot releases it.
    r.host.end_steps();
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    assert_ne!(after.status(&r.web).phase, PhaseName::Held);
}

/// The same drop, and the step exited with it: no process carries the token and the view is good.
/// The step is gone even though it never said anything, and a restart reads the same.
#[tokio::test(start_paused = true)]
async fn a_step_sent_without_its_marker_is_confirmed_gone_when_no_process_carries_its_token() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.marker.store(false, Ordering::SeqCst);
    r.host.on_step(|words| {
        if words.iter().any(|w| w == "install") {
            Reply::LostUnmarked
        } else {
            Reply::Exit(0, "")
        }
    });
    let status = r.install().await;
    assert_ne!(status.phase, PhaseName::Held, "{status:?}");
    let row = r.runs.rows().pop().unwrap();
    assert_ne!(row.phase, RunPhase::Running, "{row:?}");
}

#[tokio::test(start_paused = true)]
async fn a_restart_over_a_prepared_step_that_never_ran_releases_the_slot() {
    let r = rig(FACTS_APT_USER).checked().await;
    // The adapter waits for a channel: the step is recorded and not dispatched.
    let gate = Arc::new(Notify::new());
    *locked(&r.host.open_gate) = Some(Arc::clone(&gate));
    let run = running(&r).await;
    let row = r.runs.rows().pop().unwrap();
    assert!(row.record.step_sent_ms.is_some(), "{row:?}");
    assert_eq!(row.record.dispatched_ms, None, "{row:?}");
    assert!(r.host.step_tokens().is_empty(), "nothing was sent");
    run.abort();
    let after = restarted(&r);
    after.recover().await;
    settle().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Held);
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    // No process carries the token and the view is good: released.
    assert_ne!(after.status(&r.web).phase, PhaseName::Held);
}

#[tokio::test(start_paused = true)]
async fn a_view_that_cannot_see_keeps_the_slot_held_with_its_cause_and_a_look_again_releases_it() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.survive.store(true, Ordering::SeqCst);
    r.host.blind.store(true, Ordering::SeqCst);
    r.host.on_step(|words| {
        if words.iter().any(|w| w == "install") {
            Reply::Lost
        } else {
            Reply::Exit(0, "")
        }
    });
    let status = r.install().await;
    assert_eq!(status.phase, PhaseName::Held, "{status:?}");
    assert_eq!(status.note, Some(UNSEEN_NOTE));
    // Looking again with the same view changes nothing and says the same.
    let again = r.installs.recheck(&r.web).await.unwrap();
    assert_eq!(again.phase, PhaseName::Held);
    assert_eq!(again.note, Some(UNSEEN_NOTE));
    // The process ends and the view clears: the look releases the slot at once.
    r.host.end_steps();
    r.host.blind.store(false, Ordering::SeqCst);
    let after = r.installs.recheck(&r.web).await.unwrap();
    assert_ne!(after.phase, PhaseName::Held, "{after:?}");
    // Nothing is held now.
    assert_eq!(
        r.installs.recheck(&r.web).await.unwrap_err(),
        Refusal::NotHeld
    );
}

/// The connection printed a marker-shaped line before the step could know its token: it is log
/// text, the step is not seen to start by it, and a drop after it still holds the slot.
#[tokio::test(start_paused = true)]
async fn a_marker_shaped_line_the_connection_printed_never_stands_for_the_step() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.survive.store(true, Ordering::SeqCst);
    r.host.forge.store(true, Ordering::SeqCst);
    r.host.marker.store(false, Ordering::SeqCst);
    r.host.on_step(|_| Reply::Hang);
    let run = running(&r).await;
    let row = r.runs.rows().pop().unwrap();
    assert_eq!(row.record.dispatched_ms, None, "{row:?}");
    let log = r.installs.status(&r.web).log;
    assert!(log.contains("tauminus-marker ffff"), "{log}");
    run.abort();
}

/// The facts of an account that is root: no `sudo`, the commands run as the login itself.
fn facts_root() -> String {
    FACTS_APT_USER
        .replace("uid\t1000", "uid\t0")
        .replace("user\tdeploy", "user\troot")
        .replace("sudo\tyes", "sudo\tno")
        .replace("tool\tsudo\t/usr/bin/sudo\n", "")
}

/// A run whose shell was lost and whose installer, which runs as root, is still going. Only a
/// check that goes through `sudo` sees it, and every check of a plan that ran through `sudo` does.
#[tokio::test(start_paused = true)]
async fn a_root_installer_the_account_cannot_see_holds_the_slot_and_the_check_goes_through_sudo() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.root_child.store(true, Ordering::SeqCst);
    r.host.on_step(|words| {
        if words.iter().any(|w| w == "install") {
            Reply::Lost
        } else {
            Reply::Exit(0, "")
        }
    });
    let status = r.install().await;
    assert_eq!(status.phase, PhaseName::Held, "{status:?}");
    assert_eq!(status.note, Some(RUNNING_NOTE));
    tokio::time::advance(Duration::from_secs(120)).await;
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    // Every check of the host went through the same `sudo` and `env` the steps did.
    let asked = idle_asks(&r);
    assert_ne!(asked.len(), 0);
    for argv in &asked {
        // The same `sudo` the steps went through, then the trusted `env -i` that empties the
        // environment before any shell starts, then the trusted shell and the loader.
        assert_eq!(
            argv[..11],
            [
                "/usr/bin/sudo",
                "-n",
                "/usr/bin/env",
                "-i",
                "PATH=/usr/bin:/bin:/usr/sbin:/sbin",
                "/usr/bin/bash",
                "--noprofile",
                "--norc",
                "--posix",
                "-c",
                facts::PROBE_LOADER
            ],
            "{argv:?}"
        );
        assert_eq!(argv[11], "tauminus-probe", "{argv:?}");
    }
    // After a restart the record gives the same two paths.
    let after = restarted(&r);
    after.recover().await;
    settle().await;
    tokio::time::advance(Duration::from_secs(120)).await;
    settle().await;
    assert_eq!(after.status(&r.web).phase, PhaseName::Held);
    assert!(idle_asks(&r).iter().all(|argv| argv[0] == "/usr/bin/sudo"));
    // The installer ends: the elevated check reads it gone and releases the slot.
    r.host.root_child.store(false, Ordering::SeqCst);
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    assert_ne!(after.status(&r.web).phase, PhaseName::Held);
}

#[tokio::test(start_paused = true)]
async fn a_sudo_that_asks_for_a_password_reads_unknown_and_holds_the_slot() {
    let r = rig(FACTS_APT_USER).checked().await;
    // The password is asked for after the install began: the dry check of the plan passed.
    let host = Arc::clone(&r.host);
    r.host.on_step(move |words| {
        if words.iter().any(|w| w == "install") {
            host.sudo_ok.store(false, Ordering::SeqCst);
            Reply::Lost
        } else {
            Reply::Exit(0, "")
        }
    });
    let status = r.install().await;
    assert_eq!(status.phase, PhaseName::Held, "{status:?}");
    assert_eq!(status.note, Some(UNSEEN_NOTE));
    tokio::time::advance(Duration::from_secs(120)).await;
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    // The password is no longer asked for: the next look releases the slot.
    r.host.sudo_ok.store(true, Ordering::SeqCst);
    let after = r.installs.recheck(&r.web).await.unwrap();
    assert_ne!(after.phase, PhaseName::Held, "{after:?}");
}

#[tokio::test(start_paused = true)]
async fn an_account_that_is_root_checks_without_sudo_and_a_gone_wrapper_releases_the_slot() {
    let r = rig(&facts_root()).checked().await;
    r.host.on_step(|_| Reply::Lost);
    let status = r.install().await;
    assert_ne!(status.phase, PhaseName::Held, "{status:?}");
    let asked = idle_asks(&r);
    assert_ne!(asked.len(), 0);
    for argv in &asked {
        assert_eq!(argv[0], "/usr/bin/env", "{argv:?}");
        assert_eq!(argv[1], "-i", "{argv:?}");
    }
    // An installer the check cannot see keeps the slot held for an account that is root too.
    let r = rig(&facts_root()).checked().await;
    r.host.on_step(|_| Reply::Lost);
    r.host.root_child.store(true, Ordering::SeqCst);
    let status = r.install().await;
    assert_eq!(status.phase, PhaseName::Held, "{status:?}");
}

/// The facts of the usual sudo host without one of the helper programs.
fn facts_without(name: &str) -> String {
    let drop = format!("tool\t{name}\t");
    FACTS_APT_USER
        .lines()
        .filter(|line| !line.starts_with(&drop))
        .flat_map(|line| [line, "\n"])
        .collect()
}

/// A plan whose recovery cannot run is never offered, so never dispatched: a program the check
/// needs that the read did not find with a checked chain, a `sudo` that does not run the exact
/// check for the install's account, and a program of the check that does not run.
#[tokio::test(start_paused = true)]
async fn a_plan_whose_recovery_cannot_run_is_refused_before_anything_is_sent() {
    for name in ["sh", "ps", "awk", "id", "mkfifo", "rm"] {
        let r = rig(&facts_without(name)).checked().await;
        let refused = r.plan().await.unwrap_err();
        assert_eq!(refused.refusal, Refusal::RecoveryUnavailable, "{name}");
        assert!(refused.manual.is_some(), "{name}: the manual way");
        assert_eq!(r.host.steps_run().len(), 0, "{name}");
        assert_eq!(r.installs.status(&r.web).phase, PhaseName::Idle, "{name}");
    }
    // `sudo -n` runs the install but not the check: the dry check gets no answer.
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.sudo_ok.store(false, Ordering::SeqCst);
    let refused = r.plan().await.unwrap_err();
    assert_eq!(refused.refusal, Refusal::RecoveryUnavailable);
    assert_eq!(r.host.steps_run().len(), 0);
    // A program of the check that does not run: the frame comes back unknown.
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.dry_fails.store(true, Ordering::SeqCst);
    assert_eq!(
        r.plan().await.unwrap_err().refusal,
        Refusal::RecoveryUnavailable
    );
    // The same host with everything in place plans, and the dry check was the only extra call.
    let r = rig(FACTS_APT_USER).checked().await;
    r.plan().await.unwrap();
}

/// The recovery can stop working between the plan and the claim: the claim reads it again.
#[tokio::test(start_paused = true)]
async fn a_recovery_that_stopped_working_after_the_plan_refuses_the_claim() {
    let r = rig(FACTS_APT_USER).checked().await;
    let plan = r.plan().await.unwrap();
    r.host.sudo_ok.store(false, Ordering::SeqCst);
    let refused = r.run(&plan.id).await.unwrap_err();
    assert_eq!(refused.refusal, Refusal::RecoveryUnavailable);
    assert_eq!(r.host.steps_run().len(), 0);
}

/// Every command runs under `env -i`, so a plan on a host with no trusted `env` is refused as
/// untrusted before anything is sent, whatever the manager. So is a sudo plan with no trusted
/// `true`, the program of the sudo check.
#[tokio::test(start_paused = true)]
async fn a_host_with_no_trusted_env_or_true_is_refused_before_dispatch_with_the_manual_way() {
    let facts = FACTS_APT_USER
        .replace(
            "manager\tapt-get\t/usr/bin/apt-get",
            "manager\tdnf\t/usr/bin/dnf",
        )
        .replace("tool\tenv\t/usr/bin/env\n", "");
    let r = rig(&facts).checked().await;
    let refused = r.plan().await.unwrap_err();
    assert_eq!(refused.refusal, Refusal::UntrustedProgram);
    assert!(refused.manual.is_some());
    assert_eq!(r.host.steps_run().len(), 0);
    let facts = FACTS_APT_USER.replace("tool\ttrue\t/usr/bin/true\n", "");
    let r = rig(&facts).checked().await;
    let refused = r.plan().await.unwrap_err();
    assert_eq!(refused.refusal, Refusal::UntrustedProgram);
    assert_eq!(r.host.steps_run().len(), 0);
}
