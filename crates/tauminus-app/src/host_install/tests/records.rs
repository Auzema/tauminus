// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The durable record of a run: written before the first command, updated when the run is held
//! or ends, and read at the next start so that an interrupted install is not forgotten.

use super::*;
use crate::host_install::run::CONFIRM_BOUND;

const MAC: &str = "uid\t501\t\nuser\tme\t\nos\tDarwin\t\nmanager\tbrew\t/opt/homebrew/bin/brew\nbrewprefix\t/opt/homebrew\tyes\nsudo\tno\t\n";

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
async fn running(r: &Rig) -> tokio::task::JoinHandle<Result<StatusView, Refusal>> {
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
    // Root through sudo: root's processes must be in view.
    let root = rig(FACTS_APT_USER).checked().await;
    root.host.answer_idle(&["busy"; 1000]);
    let old = running(&root).await;
    old.abort();
    let again = restarted(&root);
    again.recover().await;
    // The owner of a Homebrew prefix: its own processes.
    let owner = rig(MAC).checked().await;
    owner.host.answer_idle(&["busy"; 1000]);
    owner.host.on_step(|words| {
        if words.iter().any(|w| w == "--dry-run") {
            Reply::Exit(0, "==> Would install 1 formula:\ntmux 3.5a\n")
        } else if words.iter().any(|w| w == "list") {
            Reply::Exit(0, "")
        } else {
            Reply::Hang
        }
    });
    let plan = owner.plan().await.unwrap();
    let installs = Arc::clone(&owner.installs);
    let events = Arc::clone(&owner.events);
    let web = owner.web.clone();
    let id = plan.id.clone();
    let task = tokio::spawn(async move { installs.run(&web, &id, None, &*events).await });
    settle().await;
    task.abort();
    let again_owner = restarted(&owner);
    again_owner.recover().await;
    settle().await;
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    let asked = |r: &Rig| -> Vec<String> {
        locked(&r.host.requests)
            .iter()
            .filter_map(|q| q.argv.get(2).cloned())
            .collect()
    };
    assert!(asked(&root).contains(&facts::idle_script(true)));
    assert!(!asked(&root).contains(&facts::idle_script(false)));
    assert!(asked(&owner).contains(&facts::idle_script(false)));
    assert!(!asked(&owner).contains(&facts::idle_script(true)));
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
