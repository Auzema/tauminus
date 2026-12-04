// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A stopped install holds its host's slot until the installer is confirmed gone.

use super::*;
use crate::host_install::run::CONFIRM_BOUND;

async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

/// A run that sits in its first command until the test cancels it.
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

#[tokio::test(start_paused = true)]
async fn a_cancelled_install_holds_the_slot_until_the_installer_is_confirmed_gone() {
    let r = rig(FACTS_APT_USER).checked().await;
    // The installer is still there for the first two checks, and gone at the third.
    r.host.answer_idle(&["busy", "busy", "idle"]);
    let run = running(&r).await;
    r.installs.cancel(&r.web).unwrap();
    settle().await;
    let held = r.installs.status(&r.web);
    assert_eq!(held.phase, PhaseName::Stopping);
    assert_eq!(held.note, Some(Refusal::Stopping.message()));
    assert!(!held.ready);
    // No retry and no second install while it may still be alive.
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::InProgress);
    assert_eq!(r.installs.cancel(&r.web).unwrap_err(), Refusal::Stopping);
    assert_eq!(r.installs.dismiss(&r.web).unwrap_err(), Refusal::NotEnded);
    assert!(r.host.idle_checks() < 3, "not freed before the third check");
    let status = run.await.unwrap().unwrap();
    assert_eq!(r.host.idle_checks(), 3);
    assert_eq!(status.phase, PhaseName::Ended);
    assert_eq!(
        status.outcome.map(|o| o.outcome),
        Some(Outcome::Interrupted(Interruption::Cancelled))
    );
    assert!(
        r.plan().await.is_ok(),
        "the slot is free after the confirmation"
    );
}

#[tokio::test(start_paused = true)]
async fn an_installer_that_never_ends_leaves_the_slot_held_with_a_fixed_message() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(&r).await;
    r.installs.cancel(&r.web).unwrap();
    let status = run.await.unwrap().unwrap();
    // The bound passed without a confirmation: held, with the sentence, never success.
    assert_eq!(status.phase, PhaseName::Held);
    assert_eq!(status.note, Some(UNCONFIRMED_NOTE));
    assert!(!status.ready && status.outcome.is_none());
    assert!(r.host.idle_checks() >= 2);
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::InProgress);
    assert_eq!(r.installs.dismiss(&r.web).unwrap_err(), Refusal::NotEnded);
    assert_eq!(r.installs.cancel(&r.web).unwrap_err(), Refusal::Stopping);
    // Still held a long time later while the installer runs.
    tokio::time::advance(CONFIRM_BOUND * 3).await;
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    // The installer ends: the watcher frees the slot with the interrupted result.
    r.host.answer_idle(&[]);
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
    let freed = r.installs.status(&r.web);
    assert_eq!(freed.phase, PhaseName::Ended);
    assert_eq!(
        freed.outcome.map(|o| o.outcome),
        Some(Outcome::Interrupted(Interruption::Cancelled))
    );
    assert!(r.plan().await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_lost_link_and_a_deadline_hold_the_slot_the_same_way() {
    for (reply, why) in [
        (Reply::Lost, Interruption::LinkLost),
        (Reply::ClosedWithoutExit, Interruption::LinkLost),
        (Reply::Hang, Interruption::Deadline),
    ] {
        let r = rig(FACTS_APT_USER).checked().await;
        r.host.answer_idle(&["busy"; 1000]);
        let step = reply.clone();
        r.host.on_step(move |_| step.clone());
        let plan = r.plan().await.unwrap();
        let status = r.run(&plan.id).await.unwrap();
        assert_eq!(status.phase, PhaseName::Held, "{why:?}");
        assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::InProgress);
        // Let the watcher start its wait, then let the installer end.
        settle().await;
        r.host.answer_idle(&[]);
        tokio::time::advance(Duration::from_secs(30)).await;
        settle().await;
        assert_eq!(
            r.installs.status(&r.web).outcome.map(|o| o.outcome),
            Some(Outcome::Interrupted(why)),
            "{why:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_check_that_cannot_run_never_frees_the_slot() {
    let r = rig(FACTS_APT_USER).checked().await;
    let run = running(&r).await;
    // The link is gone, so the installer cannot be checked.
    r.leases.live.store(false, Ordering::SeqCst);
    r.installs.cancel(&r.web).unwrap();
    let status = run.await.unwrap().unwrap();
    assert_eq!(status.phase, PhaseName::Held);
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::InProgress);
}

#[tokio::test(start_paused = true)]
async fn a_listing_that_cannot_see_the_privileged_process_never_frees_the_slot() {
    let r = rig(FACTS_APT_USER).checked().await;
    // The check reads unknown, as under hidepid=2: a root-owned manager may be running.
    r.host.answer_idle(&["unknown"; 1000]);
    let run = running(&r).await;
    r.installs.cancel(&r.web).unwrap();
    let status = run.await.unwrap().unwrap();
    assert_eq!(status.phase, PhaseName::Held);
    settle().await;
    tokio::time::advance(CONFIRM_BOUND * 3).await;
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::InProgress);
}

#[tokio::test(start_paused = true)]
async fn an_adapter_that_confirmed_the_exit_frees_the_slot_without_asking_the_host() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.confirm_stops.store(true, Ordering::SeqCst);
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(&r).await;
    r.installs.cancel(&r.web).unwrap();
    let status = run.await.unwrap().unwrap();
    assert_eq!(status.phase, PhaseName::Ended);
    assert_eq!(r.host.idle_checks(), 0);
}

/// Points the saved host at another endpoint: its lease and its current binding both change.
fn repoint(r: &Rig, binding: &str) {
    *locked(&r.leases.binding) = Some(binding.into());
    *locked(&r.bind.0) = Some(binding.into());
}

/// Cancels a run and leaves its slot held, with the host answering `idle` to every check.
async fn held_after_a_cancel(r: &Rig, repointed_to: Option<&str>) {
    r.host.answer_idle(&["idle"; 1000]);
    let run = running(r).await;
    if let Some(binding) = repointed_to {
        repoint(r, binding);
    }
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
}

/// Lets the watcher run once more.
async fn watch_once() {
    tokio::time::advance(Duration::from_secs(30)).await;
    settle().await;
}

#[tokio::test(start_paused = true)]
async fn an_idle_answer_from_another_endpoint_never_frees_a_held_slot() {
    let r = rig(FACTS_APT_USER).checked().await;
    // The saved host is edited to point at B and connected: B reports idle to every check.
    held_after_a_cancel(&r, Some("b2")).await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    tokio::time::advance(CONFIRM_BOUND * 3).await;
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    assert_eq!(r.plan().await.unwrap_err().refusal, Refusal::InProgress);
    // Restored to A, which reads idle: the slot frees with the interrupted result.
    repoint(&r, "b1");
    watch_once().await;
    let freed = r.installs.status(&r.web);
    assert_eq!(freed.phase, PhaseName::Ended);
    assert_eq!(
        freed.outcome.map(|o| o.outcome),
        Some(Outcome::Interrupted(Interruption::Cancelled))
    );
    assert!(r.plan().await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn a_lease_that_cannot_be_taken_never_frees_a_held_slot() {
    let r = rig(FACTS_APT_USER).checked().await;
    // The host reads idle, but no lease can be taken once the run is cancelled.
    r.host.answer_idle(&["idle"; 1000]);
    let run = running(&r).await;
    r.leases.live.store(false, Ordering::SeqCst);
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    tokio::time::advance(CONFIRM_BOUND * 3).await;
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    r.leases.live.store(true, Ordering::SeqCst);
    watch_once().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Ended);
}

#[tokio::test(start_paused = true)]
async fn a_repoint_while_the_idle_check_runs_never_frees_a_held_slot() {
    let r = rig(FACTS_APT_USER).checked().await;
    // The host reads idle through A's lease, and the saved host moves to B during that check.
    let armed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&armed);
    let bind = Arc::clone(&r.bind);
    r.host.during_idle(move || {
        if flag.swap(false, Ordering::SeqCst) {
            *locked(&bind.0) = Some("b2".into());
        }
    });
    r.host.answer_idle(&["busy"; 1000]);
    let run = running(&r).await;
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    // The next check answers idle; the repoint lands inside it.
    r.host.answer_idle(&["idle"; 1000]);
    armed.store(true, Ordering::SeqCst);
    watch_once().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    // Back on A, the next check frees it.
    *locked(&r.bind.0) = Some("b1".into());
    watch_once().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Ended);
}

#[tokio::test(start_paused = true)]
async fn a_lease_bound_to_another_endpoint_never_frees_a_held_slot_whatever_the_host_book_says() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["idle"; 1000]);
    let run = running(&r).await;
    // Only the lease changes: the connection the link hands out is another endpoint's.
    *locked(&r.leases.binding) = Some("b2".into());
    r.installs.cancel(&r.web).unwrap();
    run.await.unwrap().unwrap();
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    tokio::time::advance(CONFIRM_BOUND * 3).await;
    settle().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Held);
    *locked(&r.leases.binding) = Some("b1".into());
    watch_once().await;
    assert_eq!(r.installs.status(&r.web).phase, PhaseName::Ended);
}

#[tokio::test(start_paused = true)]
async fn the_stop_check_carries_the_pid_the_installer_announced_and_the_log_never_shows_it() {
    let r = rig(FACTS_APT_USER).checked().await;
    r.host.answer_idle(&["busy"; 1000]);
    r.host
        .on_step(|_| Reply::SayThenHang("tauminus-pid 4242\nreading package lists\n"));
    let plan = r.plan().await.unwrap();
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
    // The check that decides the stop names the pid, as its own word.
    let asked: Vec<Vec<String>> = locked(&r.host.requests)
        .iter()
        .filter(|req| {
            let script = req.argv.get(2).map_or("", String::as_str);
            script == facts::idle_script(true) || script == facts::idle_script(false)
        })
        .map(|req| req.argv.clone())
        .collect();
    assert_ne!(asked.len(), 0);
    assert!(
        asked
            .iter()
            .all(|argv| argv.get(5).map(String::as_str) == Some("4242"))
    );
    // The line is not log text, and the manager's output is.
    let log = r.installs.status(&r.web).log;
    assert!(log.contains("reading package lists"), "{log}");
    assert!(!log.contains("tauminus-pid"), "{log}");
}
