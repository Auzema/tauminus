// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `LaunchGuard` against a broker and a helper played by the test: what a
//! guarded launch asks, what it is refused with, and when the broker stops.
//! The clock is paused and every wait is on a channel or a predicate.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use tauminus_domain::agent_launch::{AgentCli, LaunchToken};
use tauminus_domain::{HostId, HostRef, RuntimeId, RuntimeInstance, SessionKey};

use super::fakes::{Channels, Helper, Peer, Policy};
use crate::guard_broker::launch::{KEEP_STARTING, LaunchGuard, LinkIncarnations, START_WAIT};
use crate::guard_broker::{Availability, GuardBroker, GuardDeps, Unavailable};
use crate::ports::{AgentRuntimeError, AgentStarted};

fn host() -> HostId {
    HostId::parse("web").unwrap()
}

struct Links(AtomicU64);

impl LinkIncarnations for Links {
    fn incarnation(&self, _host: &HostId) -> Option<u64> {
        match self.0.load(Ordering::SeqCst) {
            0 => None,
            n => Some(n),
        }
    }
}

struct Rig {
    broker: Arc<GuardBroker>,
    channels: Arc<Channels>,
    helper: Arc<Helper>,
    links: Arc<Links>,
    guard: Arc<LaunchGuard>,
}

fn rig(hook_in_plan: bool) -> Rig {
    rig_with_audit(hook_in_plan, Arc::new(super::super::audit::MemoryAudit))
}

fn rig_with_audit(hook_in_plan: bool, audit: Arc<dyn super::super::audit::GuardAudit>) -> Rig {
    let channels = Channels::new();
    let helper = Helper::ok();
    let broker = GuardBroker::new(
        GuardDeps {
            audit,
            transport: Arc::clone(&channels) as _,
            policy: Policy::at(1) as _,
            helper: Arc::clone(&helper) as _,
            jitter: Arc::new(|| 0.5),
            stable: Duration::from_secs(10),
        },
        0,
    );
    let links = Arc::new(Links(AtomicU64::new(1)));
    let guard = LaunchGuard::new(
        Arc::clone(&broker),
        Arc::clone(&links) as _,
        if hook_in_plan { |_| true } else { |_| false },
    );
    Rig {
        broker,
        channels,
        helper,
        links,
        guard,
    }
}

fn session(n: u8) -> SessionKey {
    SessionKey::new(
        HostRef::Saved(host()),
        RuntimeInstance::tmux(4242, 1_700_000_000),
        RuntimeId::parse(&format!("${n}")).unwrap(),
    )
}

fn agent(n: u8) -> String {
    LaunchToken::from_bytes([n; 16]).to_string()
}

fn started(n: u8) -> AgentStarted {
    AgentStarted {
        recovered: false,
        mode: None,
        session: None,
        key: session(n),
        agent: LaunchToken::from_bytes([n; 16]),
        conversation: None,
        pane: None,
        witness: 0,
        created_millis: 0,
    }
}

async fn until(ready: impl Fn() -> bool) {
    for _ in 0..10_000 {
        if ready() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never became true");
}

/// Answers the broker's `register` frame for the agent.
async fn accept(peer: &mut Peer, agent: &str) {
    let frame = peer.recv().await;
    assert_eq!(frame["type"], "register");
    assert_eq!(frame["agent"], agent);
    peer.send(&format!(r#"{{"type":"registered","agent":"{agent}"}}"#))
        .await;
}

/// A launch that is admitted: the helper answers the handshake.
async fn admitted(rig: &Rig, peer: &mut Peer) -> crate::guard_broker::Admission {
    let guard = Arc::clone(&rig.guard);
    let task = tokio::spawn(async move { guard.admit(&host(), AgentCli::Codex).await });
    peer.handshake(1).await;
    task.await.unwrap().expect("admitted")
}

/// A guarded launch of `n` that the broker takes: start, register, answer.
async fn launch(rig: &Rig, peer: &mut Peer, n: u8) {
    let admission = admitted(rig, peer).await;
    let guard = Arc::clone(&rig.guard);
    let id = agent(n);
    let task =
        tokio::spawn(async move { guard.launched(admission, session(n), &id, "Codex").await });
    accept(peer, &agent(n)).await;
    task.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_refusal_carries_the_reason_of_the_broker() {
    let reasons = [
        Unavailable::WindowsHost,
        Unavailable::NotInstalled,
        Unavailable::TooOld {
            have: "0.0.1".into(),
            need: "0.1.0".into(),
        },
        Unavailable::NoExec,
    ];
    for reason in reasons {
        let rig = rig(true);
        *rig.helper.0.lock().unwrap_or_else(PoisonError::into_inner) = Err(reason.clone());
        let _peer = rig.channels.add(16);
        let refused = rig
            .guard
            .admit(&host(), AgentCli::Codex)
            .await
            .expect_err("refused");
        assert_eq!(refused, reason.message(), "{reason:?}");
        // A refused launch holds nothing: no broker keeps running for it.
        assert_eq!(rig.broker.state(&host()), None, "{reason:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_live_broker_without_the_hook_refuses_and_stops() {
    let rig = rig(false);
    let mut peer = rig.channels.add(16);
    let guard = Arc::clone(&rig.guard);
    let task = tokio::spawn(async move { guard.admit(&host(), AgentCli::Codex).await });
    peer.handshake(1).await;
    let refused = task.await.unwrap().expect_err("refused");
    assert!(refused.contains("pre-tool hook"), "{refused}");
    until(|| rig.broker.state(&host()).is_none()).await;
    until(|| peer.terminated()).await;
}

#[tokio::test(start_paused = true)]
async fn claude_never_reaches_the_runtime_even_with_a_live_helper_and_hook() {
    use crate::guard_broker::launch::CLAUDE_GUARD_UNAVAILABLE;

    for (failure, expected) in [
        (None, CLAUDE_GUARD_UNAVAILABLE.to_owned()),
        (Some(Unavailable::NotInstalled), Unavailable::NotInstalled.message()),
        (Some(Unavailable::Unchecked), "The guard on this host could not start (the helper could not be checked). Start the agent again when the host is connected.".to_owned()),
        (Some(Unavailable::NoLink), "The guard on this host could not start (no link). Start the agent again when the host is connected.".to_owned()),
    ] {
        let rig = rig(true);
        let mut peer = rig.channels.add(16);
        let live = failure.is_none();
        if let Some(reason) = failure {
            *rig.helper.0.lock().unwrap() = Err(reason);
        }
        let calls = Arc::new(AtomicU64::new(0));
        let starts = Arc::clone(&calls);
        let guard = Arc::clone(&rig.guard);
        let task = tokio::spawn(async move {
            guard.start_guarded(&host(), None, AgentCli::ClaudeCode, |_| {
                starts.fetch_add(1, Ordering::Relaxed);
                async { Err(AgentRuntimeError::Failed("unexpected runtime start".into())) }
            }).await
        });
        if live {
            peer.handshake(1).await;
        }
        let error = task.await.unwrap().expect_err("Claude launch must be refused");
        assert!(matches!(error, AgentRuntimeError::Unavailable(why) if why == expected));
        assert_eq!(calls.load(Ordering::Relaxed), 0);
        assert_eq!(rig.broker.state(&host()), None);
    }
}

#[tokio::test(start_paused = true)]
async fn a_host_without_a_link_is_refused_before_anything_starts() {
    let rig = rig(true);
    let guard = LaunchGuard::new(
        Arc::clone(&rig.broker),
        Arc::new(Links(AtomicU64::new(0))),
        |_| true,
    );
    let refused = guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect_err("refused");
    assert_eq!(refused, Unavailable::NoLink.message());
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn the_last_session_to_end_stops_the_broker() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    launch(&rig, &mut peer, 1).await;
    launch_second(&rig, &mut peer, 2).await;
    assert!(matches!(
        rig.broker.availability(&host()),
        Availability::Live(_)
    ));

    rig.guard.session_ended(&session(1));
    let frame = peer.recv().await;
    assert_eq!(frame["type"], "unregister");
    assert_eq!(frame["agent"], agent(1));
    assert!(!peer.terminated(), "another session still uses the broker");

    rig.guard.session_ended(&session(2));
    until(|| rig.broker.state(&host()).is_none()).await;
    until(|| peer.terminated()).await;
}

/// A second launch on a broker that is live: no handshake.
async fn launch_second(rig: &Rig, peer: &mut Peer, n: u8) {
    let admission = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect("admitted on a live broker");
    let guard = Arc::clone(&rig.guard);
    let id = agent(n);
    let task =
        tokio::spawn(async move { guard.launched(admission, session(n), &id, "Codex").await });
    accept(peer, &agent(n)).await;
    task.await.unwrap().unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_start_in_flight_keeps_the_broker_when_an_older_session_ends() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    launch(&rig, &mut peer, 1).await;
    let pending = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect("admitted");

    rig.guard.session_ended(&session(1));
    let frame = peer.recv().await;
    assert_eq!(frame["type"], "unregister");
    assert!(!peer.terminated(), "the start in flight holds the broker");

    // That start fails: the broker has no user left.
    drop(pending);
    until(|| rig.broker.state(&host()).is_none()).await;
    until(|| peer.terminated()).await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_start_gives_the_broker_back() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    let guard = Arc::clone(&rig.guard);
    let task = tokio::spawn(async move {
        guard
            .start_guarded(&host(), None, AgentCli::Codex, |_| async {
                Err(AgentRuntimeError::Failed("tmux said no".into()))
            })
            .await
    });
    peer.handshake(1).await;
    let error = task.await.unwrap().expect_err("the start failed");
    assert!(matches!(error, AgentRuntimeError::Failed(_)), "{error:?}");
    until(|| rig.broker.state(&host()).is_none()).await;
    until(|| peer.terminated()).await;
}

#[tokio::test(start_paused = true)]
async fn start_guarded_registers_the_agent_it_started() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    let guard = Arc::clone(&rig.guard);
    let task = tokio::spawn(async move {
        guard
            .start_guarded(&host(), None, AgentCli::Codex, |info| {
                assert_eq!(info.socket, super::support::SOCKET);
                assert_eq!(info.spool, super::support::SPOOL);
                let mut start = started(7);
                start.session = Some(LaunchToken::from_bytes([42; 16]));
                async { Ok(start) }
            })
            .await
    });
    peer.handshake(1).await;
    let register = peer.recv().await;
    assert_eq!(register["type"], "register");
    assert_eq!(register["agent"], agent(7));
    assert_eq!(register["session"], agent(42));
    peer.send(&format!(
        r#"{{"type":"registered","agent":"{}"}}"#,
        agent(7)
    ))
    .await;
    let got = task.await.unwrap().expect("started");
    assert_eq!(got.key, session(7));
    assert!(
        rig.guard
            .registration_confirmed(&got.key, got.agent.as_str())
    );
    assert!(!rig.guard.registration_confirmed(&got.key, &agent(8)));
    rig.guard.session_ended(&got.key);
    assert!(
        !rig.guard
            .registration_confirmed(&got.key, got.agent.as_str())
    );
}

#[tokio::test(start_paused = true)]
async fn declined_registration_keeps_the_session_visible_without_confirmation() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    let guard = Arc::clone(&rig.guard);
    let task = tokio::spawn(async move {
        guard
            .start_guarded(&host(), None, AgentCli::Codex, |_| async { Ok(started(7)) })
            .await
    });
    peer.handshake(1).await;
    let frame = peer.recv().await;
    assert_eq!(frame["type"], "register");
    assert!(!rig.guard.registration_confirmed(&session(7), &agent(7)));
    peer.send(&format!(
        r#"{{"type":"register-refused","agent":"{}","reason":"too-many-agents"}}"#,
        agent(7)
    ))
    .await;
    let got = task.await.unwrap().expect("the process still exists");
    assert_eq!(got.key, session(7));
    assert!(
        !rig.guard
            .registration_confirmed(&got.key, got.agent.as_str())
    );
}

#[tokio::test(start_paused = true)]
async fn a_late_register_reply_cannot_confirm_the_process_reusing_the_session_key() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    let first = admitted(&rig, &mut peer).await;
    let guard = Arc::clone(&rig.guard);
    let original =
        tokio::spawn(async move { guard.launched(first, session(7), &agent(7), "Codex").await });
    assert_eq!(peer.recv().await["agent"], agent(7));
    let second = rig.guard.admit(&host(), AgentCli::Codex).await.unwrap();
    let guard = Arc::clone(&rig.guard);
    let replacement =
        tokio::spawn(async move { guard.launched(second, session(7), &agent(8), "Codex").await });
    assert_eq!(peer.recv().await["agent"], agent(8));
    peer.send(&serde_json::json!({"type":"registered", "agent":agent(7)}).to_string())
        .await;
    original.await.unwrap().unwrap();
    assert!(!rig.guard.registration_confirmed(&session(7), &agent(7)));
    assert!(!rig.guard.registration_confirmed(&session(7), &agent(8)));
    peer.send(&serde_json::json!({"type":"registered", "agent":agent(8)}).to_string())
        .await;
    replacement.await.unwrap().unwrap();
    assert!(rig.guard.registration_confirmed(&session(7), &agent(8)));
    rig.links.0.store(2, Ordering::SeqCst);
    assert!(!rig.guard.registration_confirmed(&session(7), &agent(8)));
}

#[tokio::test(start_paused = true)]
async fn losing_the_acknowledging_run_refreshes_the_same_list_row_without_attention() {
    use crate::agents::{AgentChange, ListEvent, test_sessions};
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    let sessions = test_sessions();
    let token = LaunchToken::from_bytes([7; 16]);
    launch(&rig, &mut peer, 7).await;
    sessions
        .discovered(session(7), Some(token.clone()), Some(AgentCli::Codex), None)
        .unwrap();
    let mut list = sessions.subscribe();
    let Some(ListEvent::Rows(initial)) = list.next().await else {
        panic!("initial snapshot")
    };
    assert_eq!(initial.len(), 1);
    assert_eq!(initial[0].agent.as_ref(), Some(&token));
    assert!(
        rig.guard
            .registration_confirmed(&initial[0].key, token.as_str())
    );
    let follower = tokio::spawn(
        Arc::clone(&rig.guard).follow(sessions.subscribe(), Arc::downgrade(&sessions)),
    );
    // Stop the broker directly while the process and its row still exist.
    // There were no pending approvals whose withdrawal could refresh the row.
    rig.broker.stop(&host(), Some(1));
    let Some(ListEvent::Change(AgentChange::Row(updated, attention))) =
        tokio::time::timeout(Duration::from_secs(3), list.next())
            .await
            .expect("a row refresh")
    else {
        panic!("expected the updated process row")
    };
    assert_eq!(*updated, initial[0]);
    assert!(attention.is_none());
    assert!(
        !rig.guard
            .registration_confirmed(&updated.key, token.as_str())
    );
    follower.abort();
}

#[tokio::test(start_paused = true)]
async fn a_live_broker_admits_only_the_configured_cli() {
    for cli in AgentCli::ALL {
        let mut rig = rig(true);
        rig.guard = LaunchGuard::new(
            Arc::clone(&rig.broker),
            Arc::clone(&rig.links) as _,
            |cli| cli == AgentCli::Codex,
        );
        let mut peer = rig.channels.add(16);
        let guard = Arc::clone(&rig.guard);
        let verdict = tokio::spawn(async move { guard.admit(&host(), cli).await });
        peer.handshake(1).await;
        assert_eq!(
            verdict.await.unwrap().is_ok(),
            cli == AgentCli::Codex,
            "{cli}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_removed_host_stops_its_broker_and_forgets_its_sessions() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    launch(&rig, &mut peer, 1).await;
    let changes = rig.broker.hub.run_changes();
    rig.guard.host_removed(&host());
    assert!(changes.has_changed().unwrap());
    assert!(!rig.guard.registration_confirmed(&session(1), &agent(1)));
    until(|| rig.broker.state(&host()).is_none()).await;
    until(|| peer.terminated()).await;
    // The ledger is empty: a later end of the same session is a no-op.
    rig.guard.session_ended(&session(1));
}

#[tokio::test(start_paused = true)]
async fn a_rebuilt_list_drops_only_sessions_it_showed() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    launch(&rig, &mut peer, 1).await;
    let none = HashSet::new();

    // Not shown yet: the use case may not have recorded it.
    rig.guard.reconcile(&none);
    assert!(rig.broker.state(&host()).is_some());

    let shown: HashSet<SessionKey> = [session(1)].into();
    rig.guard.reconcile(&shown);
    rig.guard.reconcile(&none);
    until(|| rig.broker.state(&host()).is_none()).await;
    until(|| peer.terminated()).await;
}

#[tokio::test(start_paused = true)]
async fn past_the_cap_a_launch_is_refused() {
    let rig = rig(true);
    let _peer = rig.channels.add(16);
    let mut held = Vec::new();
    // Each admit that is not finished holds a place; the broker never answers,
    // so these waits end by their own deadline.
    for _ in 0..crate::guard_broker::launch::MAX_TRACKED {
        let guard = Arc::clone(&rig.guard);
        held.push(tokio::spawn(async move {
            guard.admit(&host(), AgentCli::Codex).await
        }));
    }
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    let refused = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect_err("past the cap");
    assert!(refused.contains("Too many"), "{refused}");
    drop(held);
}

#[tokio::test(start_paused = true)]
async fn a_broker_slower_than_the_wait_is_kept_and_the_next_launch_is_admitted() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    let guard = Arc::clone(&rig.guard);
    let task = tokio::spawn(async move { guard.admit(&host(), AgentCli::Codex).await });
    // The helper takes longer than the wait to say hello.
    tokio::time::sleep(START_WAIT + Duration::from_millis(200)).await;
    let refused = task.await.unwrap().expect_err("still starting");
    assert_eq!(refused, Unavailable::Starting.message());
    assert!(rig.broker.state(&host()).is_some(), "the broker is kept");
    assert!(!peer.terminated());

    peer.handshake(1).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    let admission = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect("the next launch is admitted on the broker that was kept");
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
    // That launch fails to start: the keep still holds the broker.
    drop(admission);
    tokio::task::yield_now().await;
    assert!(rig.broker.state(&host()).is_some(), "the keep holds it");
    assert!(!peer.terminated());
}

#[tokio::test(start_paused = true)]
async fn a_kept_broker_that_never_goes_live_is_stopped_and_not_retried() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    let refused = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect_err("still starting");
    assert_eq!(refused, Unavailable::Starting.message());
    assert!(rig.broker.state(&host()).is_some(), "kept while it starts");
    assert!(!peer.terminated());

    // The helper says hello and never applies the policy: the broker gives
    // up on it, and the keep stops it instead of letting it retry.
    assert_eq!(peer.recv().await["type"], "hello");
    peer.send(&super::support::hello_json(super::support::SHA))
        .await;
    let mut waited = 0;
    while rig.broker.state(&host()).is_some() {
        assert!(waited < 30, "the broker was never stopped");
        tokio::time::sleep(Duration::from_secs(1)).await;
        waited += 1;
    }
    assert!(peer.terminated());
    tokio::time::sleep(KEEP_STARTING).await;
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_kept_broker_no_launch_uses_is_stopped_at_the_deadline_of_the_keep() {
    let rig = rig(true);
    let mut peer = rig.channels.add(16);
    let refused = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect_err("still starting");
    assert_eq!(refused, Unavailable::Starting.message());
    peer.handshake(1).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;

    // The helper stays well: it answers every heartbeat until past the keep.
    let stopped_at = stay_live(&rig, &mut peer, KEEP_STARTING.as_secs() + 5).await;
    // Refused at START_WAIT, kept until KEEP_STARTING after the launch.
    let keep = KEEP_STARTING
        .checked_sub(START_WAIT)
        .expect("the keep outlasts the wait")
        .as_secs();
    let stopped_at = stopped_at.expect("the keep ended");
    assert!(
        (keep..=keep + 1).contains(&stopped_at),
        "stopped {stopped_at} s after the refusal"
    );
    assert!(peer.terminated());
}

#[tokio::test(start_paused = true)]
async fn a_removed_host_ends_the_keep_of_a_broker_that_starts() {
    let rig = rig(true);
    let peer = rig.channels.add(16);
    let refused = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect_err("still starting");
    assert_eq!(refused, Unavailable::Starting.message());
    rig.guard.host_removed(&host());
    until(|| rig.broker.state(&host()).is_none()).await;
    until(|| peer.terminated()).await;
}

/// Answers every heartbeat for `seconds`, one second at a time. The second
/// the broker of the host was first seen gone, if it went.
async fn stay_live(rig: &Rig, peer: &mut Peer, seconds: u64) -> Option<u64> {
    let mut stopped_at = None;
    for second in 1..=seconds {
        tokio::time::sleep(Duration::from_secs(1)).await;
        while let Some(frame) = peer.try_recv() {
            if frame["type"] == "heartbeat" {
                let seq = frame["seq"].as_u64().unwrap();
                peer.send_lossy(&format!(r#"{{"type":"heartbeat","seq":{seq}}}"#))
                    .await;
            }
        }
        if stopped_at.is_none() && rig.broker.state(&host()).is_none() {
            stopped_at = Some(second);
        }
    }
    stopped_at
}

#[tokio::test(start_paused = true)]
async fn a_keep_ended_by_a_host_removal_never_ends_the_next_keep() {
    let rig = rig(true);
    let first = rig.channels.add(16);
    let refused = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect_err("still starting");
    assert_eq!(refused, Unavailable::Starting.message());
    // The keep is between two looks when the host goes.
    tokio::time::sleep(Duration::from_millis(120)).await;
    rig.guard.host_removed(&host());
    until(|| first.terminated()).await;

    // The host is added again and a launch keeps a new broker, which then
    // goes live. The first keep's deadline passes while it is kept.
    let mut second = rig.channels.add(16);
    let refused = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect_err("still starting");
    assert_eq!(refused, Unavailable::Starting.message());
    second.handshake(1).await;
    let stopped_at = stay_live(&rig, &mut second, KEEP_STARTING.as_secs() + 5).await;
    let keep = KEEP_STARTING
        .checked_sub(START_WAIT)
        .expect("the keep outlasts the wait")
        .as_secs();
    assert!(
        stopped_at.is_some_and(|at| at >= keep),
        "the second broker was stopped {stopped_at:?} s after its refusal"
    );
}

#[tokio::test(start_paused = true)]
async fn a_keep_of_an_older_link_stops_the_newer_broker_after_its_last_session() {
    let rig = rig(true);
    // A launch on link 1 keeps a broker slower than the wait.
    let first = rig.channels.add(16);
    let refused = rig
        .guard
        .admit(&host(), AgentCli::Codex)
        .await
        .expect_err("still starting");
    assert_eq!(refused, Unavailable::Starting.message());

    // The link reconnects, and a launch on link 2 replaces that broker,
    // runs, and ends.
    rig.links.0.store(2, Ordering::SeqCst);
    let mut second = rig.channels.add(16);
    launch(&rig, &mut second, 7).await;
    assert!(first.terminated(), "the broker of link 1 was replaced");
    rig.guard.session_ended(&session(7));
    tokio::task::yield_now().await;
    assert!(
        rig.broker.state(&host()).is_some(),
        "the keep still holds it"
    );

    // The keep ends with no other user: the broker of link 2 stops.
    let stopped_at = stay_live(&rig, &mut second, KEEP_STARTING.as_secs() + 5).await;
    assert!(stopped_at.is_some(), "a broker with no user kept running");
    assert!(second.terminated());
}

#[tokio::test(start_paused = true)]
async fn a_sealed_call_belongs_to_the_launch_project_and_runtime_session_after_teardown() {
    use super::super::audit::GuardBatch;
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(true, Arc::new(super::run::ControlledAudit(writes)));
    let mut peer = rig.channels.add(16);
    let guard = Arc::clone(&rig.guard);
    let task = tokio::spawn(async move {
        let project = tauminus_domain::ProjectId::parse("example").unwrap();
        guard
            .start_guarded(&host(), Some(&project), AgentCli::Codex, |_| async {
                Ok(started(7))
            })
            .await
    });
    peer.handshake(1).await;
    accept(&mut peer, &agent(7)).await;
    let (
        GuardBatch::RegisterScope {
            session: recorded_session,
            project,
            ..
        },
        durable,
    ) = events.recv().await.unwrap()
    else {
        panic!("expected verified mapping")
    };
    assert_eq!(recorded_session, "web/tmux:4242:1700000000/$7");
    assert_eq!(project.as_deref(), Some("example"));
    assert!(!task.is_finished());
    durable.send(true).unwrap();
    task.await.unwrap().unwrap();
    peer.send(&serde_json::json!({"type":"call","id":1,"request":"00112233445566778899aabbccddeeff","revision":1,"agent":agent(7),"session":null,"cwd":"/work",
        "command":"echo guard-fixture","findings":[],"outcome":"allowed","reason":""}).to_string()).await;
    let (GuardBatch::Call(event), done) = events.recv().await.unwrap() else {
        panic!("expected a call")
    };
    rig.guard.session_ended(&session(7));
    until(|| peer.terminated()).await;
    done.send(true).unwrap();
    super::run::authorization(&mut events, true).await;
    assert_eq!(event.project.as_deref(), Some("example"));
    assert_eq!(
        event.session.as_deref(),
        Some("web/tmux:4242:1700000000/$7")
    );
    assert_eq!(event.agent.as_deref(), Some(agent(7).as_str()));
}

#[tokio::test(start_paused = true)]
async fn replay_and_a_departing_agents_outstanding_denial_keep_their_own_sessions() {
    use super::super::audit::{GuardBatch, GuardEventPhase};
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(true, Arc::new(super::run::ControlledAudit(writes)));
    let mut peer = rig.channels.add(16);
    let mut approvals = rig.broker.subscribe();
    for (n, project) in [(1, "first"), (2, "second")] {
        let guard = rig.guard.clone();
        let launch = tokio::spawn(async move {
            let project = tauminus_domain::ProjectId::parse(project).unwrap();
            guard
                .start_guarded(&host(), Some(&project), AgentCli::Codex, |_| async {
                    Ok(started(n))
                })
                .await
        });
        if n == 1 {
            peer.handshake(1).await;
        }
        accept(&mut peer, &agent(n)).await;
        let (
            GuardBatch::RegisterScope {
                agent: registered, ..
            },
            durable,
        ) = events.recv().await.unwrap()
        else {
            panic!("expected registration")
        };
        assert_eq!(registered, agent(n));
        durable.send(true).unwrap();
        launch.await.unwrap().unwrap();
    }
    let request = "0123456789abcdef0123456789abcdef";
    let replay = "f123456789abcdef0123456789abcdef";
    let send_frame = |kind, outcome: Option<&str>| {
        let mut frame = serde_json::json!({"type": kind, "id":1,"request":request,"revision":1,"agent":agent(1),"session":null,"cwd":"/work",
            "command":"echo guard-fixture","findings":[{"rule":"policy","command":"echo guard-fixture"}]});
        if let Some(outcome) = outcome {
            frame["outcome"] = outcome.into();
            frame["reason"] = "agent-ended".into();
        }
        frame.to_string()
    };
    peer.send(&send_frame("held", None)).await;
    let _ = approvals.next().await.unwrap();
    rig.guard.session_ended(&session(1));
    assert_eq!(peer.recv().await["type"], "unregister");
    peer.send(&send_frame("call", Some("denied"))).await;
    let (GuardBatch::Call(departed), done) = events.recv().await.unwrap() else {
        panic!("expected proposal")
    };
    assert_eq!(departed.phase, GuardEventPhase::Proposal);
    assert_eq!(
        departed.session.as_deref(),
        Some("web/tmux:4242:1700000000/$1")
    );
    assert_eq!(departed.project.as_deref(), Some("first"));
    done.send(true).unwrap();
    super::run::authorization(&mut events, true).await;
    assert_eq!(peer.recv().await["status"], "recorded");
    peer.send(&serde_json::json!({"type":"call-finished","id":1,"request":request,"revision":1,"agent":agent(1),"session":null,"outcome":"denied","reason":"agent-ended"}).to_string()).await;
    let (GuardBatch::Call(finalized), done) = events.recv().await.unwrap() else {
        panic!("expected final")
    };
    assert_eq!(finalized.phase, GuardEventPhase::Final);
    assert_eq!(finalized.call_id, departed.call_id);
    assert_eq!(finalized.session, departed.session);
    assert_eq!(finalized.project, departed.project);
    done.send(true).unwrap();
    let epoch = "abcdef0123456789abcdef0123456789";
    peer.send(&serde_json::json!({"type":"spooled","epoch":epoch,"records":[{"e":epoch,"n":7,"t":11,"a":agent(2),"r":"recording-backlog","d":null,"q":replay}],"dropped":0,"upto":7}).to_string()).await;
    let (GuardBatch::Spool { records, .. }, done) = events.recv().await.unwrap() else {
        panic!("expected replay")
    };
    let (_, denial) = &records[0];
    assert_eq!(denial.call_id.as_deref(), Some(replay));
    assert_eq!(denial.phase, GuardEventPhase::Final);
    assert_eq!(
        denial.session.as_deref(),
        Some("web/tmux:4242:1700000000/$2")
    );
    assert_eq!(denial.project.as_deref(), Some("second"));
    assert!(denial.command.is_none());
    done.send(true).unwrap();
    assert_eq!(peer.recv().await["type"], "spool-ack");
    // A replay that explicitly names another hook session keeps that token.
    let original = "b0123456789abcdef0123456789abcde";
    peer.send(&serde_json::json!({"type":"spooled","epoch":epoch,"records":[{"e":epoch,"n":8,"t":12,"a":agent(2),"s":original,"r":"no-verdict","d":null}],"dropped":0,"upto":8}).to_string()).await;
    let (GuardBatch::Spool { records, .. }, done) = events.recv().await.unwrap() else {
        panic!("expected replay")
    };
    assert_eq!(records[0].1.session.as_deref(), Some(original));
    assert_eq!(records[0].1.project, None);
    done.send(true).unwrap();
    assert_eq!(peer.recv().await["upto"], 8);
}
