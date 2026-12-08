// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `GuardBroker` against a helper played by the test: deterministic, with the
//! clock paused and every wait on a channel or a predicate, never a sleep.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tauminus_domain::HostId;

use super::fakes::{Channels, Helper, Peer, Policy};
use super::support::{AGENT, OTHER, SHA, SOCKET, SPOOL, snapshot};
use crate::guard_broker::core::{ApprovalId, Why};
use crate::guard_broker::run::StartResult as Started;
use crate::guard_broker::wire::Choice;
use crate::guard_broker::{
    ApprovalEvent, ApprovalStream, Availability, GuardBroker, GuardDeps, PolicyError,
    RegisterError, ReplyError, Unavailable, backoff,
};
use crate::ports::TerminalEvent;

fn host() -> HostId {
    HostId::parse("web").unwrap()
}

struct Rig {
    broker: Arc<GuardBroker>,
    channels: Arc<Channels>,
    policy: Arc<Policy>,
    helper: Arc<Helper>,
}

fn rig() -> Rig {
    rig_with_audit(Arc::new(super::super::audit::MemoryAudit))
}

fn rig_with_audit(audit: Arc<dyn super::super::audit::GuardAudit>) -> Rig {
    let channels = Channels::new();
    let policy = Policy::at(1);
    let helper = Helper::ok();
    let broker = GuardBroker::new(
        GuardDeps {
            audit,
            transport: Arc::clone(&channels) as _,
            policy: Arc::clone(&policy) as _,
            helper: Arc::clone(&helper) as _,
            jitter: Arc::new(|| 0.5),
            stable: Duration::from_secs(10),
        },
        0,
    );
    Rig {
        broker,
        channels,
        policy,
        helper,
    }
}

/// Yields until `ready`, so the tasks run to where they wait.
async fn until(ready: impl Fn() -> bool) {
    for _ in 0..10_000 {
        if ready() {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("never became true");
}

async fn live(rig: &Rig) -> Peer {
    let mut peer = rig.channels.add(16);
    assert_eq!(rig.broker.start(&host(), 1), Started::Started);
    peer.handshake(1).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    peer
}

async fn register(rig: &Rig, peer: &mut Peer, agent: &str) {
    let broker = Arc::clone(&rig.broker);
    let agent_key = agent.to_owned();
    let task = tokio::spawn(async move {
        broker
            .register(&host(), &agent_key, None, "Claude Code")
            .await
    });
    let frame = peer.recv().await;
    assert_eq!(frame["type"], "register");
    assert_eq!(frame["agent"], agent);
    peer.send(&format!(r#"{{"type":"registered","agent":"{agent}"}}"#))
        .await;
    task.await.unwrap().unwrap();
}

/// The helper waits for durable recording, writes the verdict to the check,
/// then confirms that delivery to the desktop.
async fn finish_call(peer: &mut Peer, id: u64, revision: u64, outcome: &str, reason: &str) {
    peer.send(&super::support::call_json(id, revision, outcome, reason))
        .await;
    let ack = peer.recv().await;
    assert_eq!(
        ack,
        serde_json::json!({"type":"call-ack","id":id,"revision":revision,"outcome":outcome,"status":"recorded"})
    );
    peer.send(&serde_json::json!({"type":"call-finished","id":id,"request":format!("{id:032x}"),"revision":revision,"agent":AGENT,"session":null,"outcome":outcome,"reason":reason}).to_string()).await;
}

/// Replies and plays the helper as `tauminus-guard` does: it reads the answer
/// and ends the call, which for a Deny writes `cancelled` with the user's
/// reason before the record of the call. The reply result and the frame the
/// helper read.
async fn confirmed(
    rig: &Rig,
    peer: &mut Peer,
    id: ApprovalId,
    revision: u64,
    choice: Choice,
    confirm: Option<&str>,
) -> (serde_json::Value, Result<(), ReplyError>) {
    let broker = Arc::clone(&rig.broker);
    let confirm = confirm.map(str::to_owned);
    let task = tokio::spawn(async move {
        broker
            .reply(&host(), id, revision, choice, confirm.as_deref())
            .await
    });
    let frame = peer.recv().await;
    let outcome = if choice == Choice::Allow {
        "allowed"
    } else {
        peer.send(&format!(
            r#"{{"type":"cancelled","id":{},"reason":"denied-by-user"}}"#,
            id.id
        ))
        .await;
        "denied"
    };
    finish_call(
        peer,
        id.id,
        revision,
        outcome,
        if choice == Choice::Deny {
            "denied-by-user"
        } else {
            ""
        },
    )
    .await;
    (frame, task.await.unwrap())
}

fn held_json(id: u64, revision: u64, agent: &str) -> String {
    super::support::held_json(id, revision, agent)
}

async fn next(stream: &mut ApprovalStream) -> ApprovalEvent {
    stream.next().await.expect("the stream ended")
}

fn id_of(event: &ApprovalEvent) -> ApprovalId {
    match event {
        ApprovalEvent::Request { approval, .. } => approval.id,
        ApprovalEvent::Withdrawn { id, .. } => *id,
    }
}

#[test]
fn the_wait_before_a_retry_doubles_to_a_minute_and_is_spread_by_a_quarter() {
    assert_eq!(backoff(0, 0.5), Duration::from_secs(1));
    assert_eq!(backoff(1, 0.5), Duration::from_secs(2));
    assert_eq!(backoff(5, 0.5), Duration::from_secs(32));
    assert_eq!(backoff(6, 0.5), Duration::from_secs(60));
    assert_eq!(backoff(40, 0.5), Duration::from_secs(60));
    assert_eq!(backoff(0, 0.0), Duration::from_millis(750));
    assert_eq!(backoff(0, 1.0), Duration::from_millis(1250));
    assert_eq!(backoff(6, 0.0), Duration::from_secs(45));
}

#[tokio::test(start_paused = true)]
async fn a_host_is_live_only_after_the_helper_answered_and_reports_its_hook_paths() {
    let rig = rig();
    let mut peer = rig.channels.add(16);
    // Nothing runs before `start`.
    assert_eq!(
        rig.broker.availability(&host()),
        Availability::Unavailable(Unavailable::NoLink)
    );
    rig.broker.start(&host(), 1);
    assert_eq!(
        rig.broker.availability(&host()),
        Availability::Unavailable(Unavailable::Starting)
    );
    let hello = peer.recv().await;
    assert_eq!(
        hello,
        serde_json::json!({"type": "hello", "protocol": tauminus_domain::agent_journal::HELPER_PROTOCOL})
    );
    let policy = peer.recv().await;
    assert_eq!(policy["revision"], 1);
    assert_eq!(policy["active"], true);
    // hello and bound are not enough.
    peer.send(&super::support::hello_json(SHA)).await;
    peer.send(&format!(r#"{{"type":"bound","socket":"{SOCKET}"}}"#))
        .await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 1).await;
    tokio::task::yield_now().await;
    assert!(matches!(
        rig.broker.availability(&host()),
        Availability::Unavailable(Unavailable::Starting)
    ));
    peer.send(r#"{"type":"applied","revision":1}"#).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    let Availability::Live(info) = rig.broker.availability(&host()) else {
        unreachable!()
    };
    assert_eq!(info.socket, SOCKET);
    assert_eq!(info.spool, SPOOL);
}

#[tokio::test(start_paused = true)]
async fn one_exec_channel_per_host_and_a_smaller_incarnation_is_a_no_op() {
    let rig = rig();
    let _peer = live(&rig).await;
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
    // The same link again, and an older link: nothing opens, nothing changes.
    assert_eq!(rig.broker.start(&host(), 1), Started::Running);
    assert_eq!(rig.broker.start(&host(), 1), Started::Running);
    assert_eq!(rig.broker.incarnation(&host()), Some(1));
    let _second = rig.channels.add(16);
    // A newer link is a different incarnation, so it replaces.
    assert_eq!(rig.broker.start(&host(), 3), Started::Started);
    assert_eq!(rig.broker.incarnation(&host()), Some(3));
    // The link read before the host was removed and restored is behind now.
    assert_eq!(rig.broker.start(&host(), 2), Started::Stale);
    assert_eq!(rig.broker.start(&host(), 1), Started::Stale);
    assert_eq!(rig.broker.incarnation(&host()), Some(3));
    assert!(
        !rig.broker.stop(&host(), Some(2)),
        "a stop of an older link"
    );
    assert_eq!(rig.broker.incarnation(&host()), Some(3));
}

#[tokio::test(start_paused = true)]
async fn a_replaced_run_ends_its_channel_and_withdraws_what_it_showed() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut old = live(&rig).await;
    register(&rig, &mut old, AGENT).await;
    old.send(&held_json(1, 1, AGENT)).await;
    let shown = next(&mut stream).await;
    let old_id = id_of(&shown);
    // The host is removed and restored: a newer link takes over.
    let mut fresh = rig.channels.add(16);
    assert_eq!(rig.broker.start(&host(), 2), Started::Started);
    let gone = next(&mut stream).await;
    assert!(matches!(
        gone,
        ApprovalEvent::Withdrawn {
            why: Why::GuardLinkLost,
            ..
        }
    ));
    assert_eq!(id_of(&gone), old_id);
    until(|| old.terminated()).await;
    // The new run starts from nothing.
    fresh.handshake(1).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    assert_eq!(
        rig.broker
            .reply(&host(), old_id, 1, Choice::Allow, None)
            .await
            .unwrap_err(),
        ReplyError::Unknown
    );
}

#[tokio::test(start_paused = true)]
async fn closing_the_channel_denies_everything_and_nothing_replays_on_reconnect() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut first = live(&rig).await;
    register(&rig, &mut first, AGENT).await;
    first.send(&held_json(1, 1, AGENT)).await;
    let shown = next(&mut stream).await;
    let old_id = id_of(&shown);

    // The channel ends: the helper's stdin closes, so every call there is denied.
    let mut second = rig.channels.add(16);
    first.events.send(TerminalEvent::Lost).await.unwrap();
    let ended = next(&mut stream).await;
    assert!(matches!(
        ended,
        ApprovalEvent::Withdrawn {
            why: Why::GuardLinkLost,
            ..
        }
    ));
    assert_eq!(id_of(&ended), old_id);
    until(|| first.terminated()).await;
    // The check on the host is denied from now on: not live.
    assert!(matches!(
        rig.broker.availability(&host()),
        Availability::Unavailable(Unavailable::BrokerLost(_))
    ));
    assert_eq!(
        rig.broker
            .reply(&host(), old_id, 1, Choice::Allow, None)
            .await
            .unwrap_err(),
        ReplyError::Unknown
    );
    assert!(first.try_recv().is_none(), "nothing was answered");
    // Nothing reconnects before the wait.
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_millis(999)).await;
    tokio::task::yield_now().await;
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
    tokio::time::advance(Duration::from_millis(2)).await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 2).await;
    // The new run begins with hello and the first policy and has no agent.
    second.handshake(1).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    // The call of the old run is not shown again, and the old id names nothing.
    second.send(&held_json(1, 1, AGENT)).await;
    tokio::task::yield_now().await;
    tokio::task::yield_now().await;
    assert!(
        tokio::time::timeout(Duration::from_millis(1), stream.next())
            .await
            .is_err(),
        "an approval of an unregistered agent was shown"
    );
    assert_eq!(
        rig.broker
            .reply(&host(), old_id, 1, Choice::Allow, None)
            .await
            .unwrap_err(),
        ReplyError::Unknown
    );
    assert!(second.try_recv().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_policy_change_while_a_call_is_held_denies_it_and_the_agent_is_told_to_ask_again() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);

    rig.policy.set(Ok(snapshot(2)));
    rig.broker.policy_changed(&host());
    // The desktop withdraws the call, with the sentence the dialog shows...
    let withdrawn = next(&mut stream).await;
    assert_eq!(id_of(&withdrawn), id);
    let ApprovalEvent::Withdrawn { why, .. } = withdrawn else {
        panic!("not withdrawn");
    };
    assert_eq!(why, Why::PolicyChanged);
    assert_eq!(why.text(), "policy changed, ask again");
    // ...and writes the new policy, which makes the broker deny the call with
    // `policy-changed` ("policy changed, ask again" in the helper's words).
    let frame = peer.recv().await;
    assert_eq!(frame["type"], "policy");
    assert_eq!(frame["revision"], 2);
    // A reply to it is refused while the policy is not applied, and nothing is
    // answered.
    assert_eq!(
        rig.broker
            .reply(&host(), id, 1, Choice::Allow, None)
            .await
            .unwrap_err(),
        ReplyError::NotLive
    );
    assert!(peer.try_recv().is_none());
    peer.send(r#"{"type":"applied","revision":2}"#).await;
    // The same after it is applied: the call is gone.
    let refusal = loop {
        let refusal = rig
            .broker
            .reply(&host(), id, 1, Choice::Allow, None)
            .await
            .unwrap_err();
        if refusal != ReplyError::NotLive {
            break refusal;
        }
        tokio::task::yield_now().await;
    };
    assert_eq!(refusal, ReplyError::Unknown);
    assert!(peer.try_recv().is_none());
    // A call the broker had already put on the wire under revision 1 is not shown.
    peer.send(&held_json(2, 1, AGENT)).await;
    peer.send(&held_json(3, 2, AGENT)).await;
    let fresh = next(&mut stream).await;
    assert_eq!(id_of(&fresh).id, 3);
    // The answer to the new call carries the new revision.
    let (answer, result) = confirmed(&rig, &mut peer, id_of(&fresh), 2, Choice::Allow, None).await;
    result.unwrap();
    assert_eq!(answer["type"], "answer");
    assert_eq!(answer["id"], 3);
    assert_eq!(answer["revision"], 2);
}

#[tokio::test(start_paused = true)]
async fn the_approval_stream_delivers_a_request_once_and_a_reply_for_an_unknown_id_is_refused() {
    let rig = rig();
    let mut first = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let event = next(&mut first).await;
    let id = id_of(&event);
    assert!(matches!(event, ApprovalEvent::Request { .. }));
    // A window that opens later is told what waits, once, then the news.
    let mut second = rig.broker.subscribe();
    assert_eq!(next(&mut second).await, event);
    peer.send(&held_json(2, 1, AGENT)).await;
    let later = next(&mut first).await;
    assert_eq!(id_of(&later).id, 2);
    assert_eq!(next(&mut second).await, later);
    // No request came twice to either.
    for stream in [&mut first, &mut second] {
        assert!(
            tokio::time::timeout(Duration::from_millis(1), stream.next())
                .await
                .is_err()
        );
    }
    // Ids that name nothing are refused and write nothing.
    for unknown in [
        ApprovalId {
            run: id.run,
            id: 77,
        },
        ApprovalId {
            run: id.run + 1,
            id: 1,
        },
        ApprovalId { run: 0, id: 1 },
    ] {
        assert_eq!(
            rig.broker
                .reply(&host(), unknown, 1, Choice::Allow, None)
                .await
                .unwrap_err(),
            ReplyError::Unknown
        );
    }
    let other = HostId::parse("db").unwrap();
    assert_eq!(
        rig.broker
            .reply(&other, id, 1, Choice::Allow, None)
            .await
            .unwrap_err(),
        ReplyError::Unknown
    );
    assert!(peer.try_recv().is_none());
    // A wrong revision is refused and the call stays.
    assert_eq!(
        rig.broker
            .reply(&host(), id, 2, Choice::Allow, None)
            .await
            .unwrap_err(),
        ReplyError::Revision
    );
    assert!(peer.try_recv().is_none());
    // The right one is written once; a second is refused.
    let (frame, result) = confirmed(&rig, &mut peer, id, 1, Choice::Deny, None).await;
    result.unwrap();
    assert_eq!(frame["type"], "answer");
    assert_eq!(frame["decision"], "deny");
    assert_eq!(
        rig.broker
            .reply(&host(), id, 1, Choice::Allow, None)
            .await
            .unwrap_err(),
        ReplyError::Unknown
    );
    assert!(peer.try_recv().is_none());
    // The other window's dialog is closed.
    let closed = next(&mut second).await;
    assert!(matches!(
        closed,
        ApprovalEvent::Withdrawn {
            why: Why::Answered,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn a_reason_a_retry_cannot_cure_parks_the_host_until_the_user_retries() {
    let rig = rig();
    let mut first = rig.channels.add(16);
    rig.broker.start(&host(), 1);
    first.recv().await;
    first.recv().await;
    first.send(&super::support::hello_json(SHA)).await;
    first
        .send(r#"{"type":"error","code":"folder-unsafe"}"#)
        .await;
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::NeedsAttention(_))
        )
    })
    .await;
    // Minutes pass and nothing opens again.
    tokio::time::advance(Duration::from_secs(600)).await;
    tokio::task::yield_now().await;
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
    // **Retry guard** starts again.
    let _second = rig.channels.add(16);
    rig.broker.retry(&host());
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 2).await;
}

#[tokio::test(start_paused = true)]
async fn a_helper_that_is_not_the_bundled_one_is_refused_and_parked() {
    let rig = rig();
    let mut peer = rig.channels.add(16);
    rig.broker.start(&host(), 1);
    peer.recv().await;
    peer.recv().await;
    peer.send(&super::support::hello_json(&"c".repeat(64)))
        .await;
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::NeedsAttention("helper binary differs"))
        )
    })
    .await;
    until(|| peer.terminated()).await;
    tokio::time::advance(Duration::from_secs(300)).await;
    tokio::task::yield_now().await;
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_failing_start_waits_longer_each_time_and_a_run_that_stayed_live_resets_it() {
    let rig = rig();
    rig.channels
        .add_error(crate::guard_broker::OpenError::Failed("down"));
    rig.channels
        .add_error(crate::guard_broker::OpenError::Failed("down"));
    rig.broker.start(&host(), 1);
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 1).await;
    tokio::time::advance(Duration::from_millis(1_001)).await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 2).await;
    // The second wait is 2 s.
    tokio::time::advance(Duration::from_millis(1_999)).await;
    tokio::task::yield_now().await;
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 2);
    let mut peer = rig.channels.add(16);
    tokio::time::advance(Duration::from_millis(2)).await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 3).await;
    peer.handshake(1).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    // It stayed live long enough to count as a working run (10 s in this
    // rig), then it ends, and the wait starts from 1 s again.
    tokio::time::advance(Duration::from_secs(11)).await;
    peer.events.send(TerminalEvent::Lost).await.unwrap();
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::BrokerLost(_))
        )
    })
    .await;
    let _next = rig.channels.add(16);
    tokio::time::advance(Duration::from_millis(1_001)).await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 4).await;
}

#[tokio::test(start_paused = true)]
async fn the_desktop_writes_heartbeats_and_ends_a_run_the_helper_stopped_answering() {
    let rig = rig();
    let mut peer = live(&rig).await;
    tokio::time::advance(Duration::from_secs(5)).await;
    let beat = peer.recv().await;
    assert_eq!(
        beat,
        serde_json::json!({"type": "heartbeat", "seq": 1, "revision": 1})
    );
    assert!(!peer.terminated());
    // No answer for 15 s from the last frame: the channel is closed.
    tokio::time::advance(Duration::from_secs(10)).await;
    until(|| peer.terminated()).await;
    assert!(matches!(
        rig.broker.availability(&host()),
        Availability::Unavailable(Unavailable::BrokerLost("no answer from the broker"))
    ));
}

#[tokio::test(start_paused = true)]
async fn a_channel_that_cannot_take_a_write_ends_the_run() {
    let rig = rig();
    // Room for hello and the first policy only: the heartbeat does not fit.
    let peer = rig.channels.add(2);
    rig.broker.start(&host(), 1);
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 1).await;
    // The helper answers but reads nothing.
    peer.send(&super::support::hello_json(SHA)).await;
    peer.send(&format!(r#"{{"type":"bound","socket":"{SOCKET}"}}"#))
        .await;
    peer.send(r#"{"type":"applied","revision":1}"#).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    tokio::time::advance(Duration::from_secs(5)).await;
    until(|| peer.terminated()).await;
}

#[tokio::test(start_paused = true)]
async fn stopping_closes_the_channel_and_withdraws_the_calls() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    next(&mut stream).await;
    assert!(rig.broker.stop(&host(), Some(1)));
    assert!(matches!(
        next(&mut stream).await,
        ApprovalEvent::Withdrawn {
            why: Why::GuardLinkLost,
            ..
        }
    ));
    until(|| peer.terminated()).await;
    assert!(matches!(
        rig.broker.availability(&host()),
        Availability::Unavailable(Unavailable::NoLink)
    ));
    assert!(rig.broker.hosts().is_empty(), "expected nothing");
}

#[tokio::test(start_paused = true)]
async fn a_host_that_was_removed_ends_its_task() {
    let rig = rig();
    let _peer = live(&rig).await;
    rig.policy.set(Err(PolicyError::NoSuchHost));
    rig.broker.policy_changed(&host());
    until(|| rig.broker.hosts().is_empty()).await;
}

#[tokio::test(start_paused = true)]
async fn registering_needs_a_live_run_and_the_brokers_answer() {
    let rig = rig();
    assert_eq!(
        rig.broker.register(&host(), AGENT, None, "x").await,
        Err(RegisterError::Refused)
    );
    assert_eq!(
        rig.broker.register(&host(), "nope", None, "x").await,
        Err(RegisterError::BadKey)
    );
    assert_eq!(
        rig.broker.register(&host(), AGENT, Some("zz"), "x").await,
        Err(RegisterError::BadKey)
    );
    let mut peer = live(&rig).await;
    // The helper refuses (256 agents).
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.register(&host(), OTHER, None, "x").await });
    let frame = peer.recv().await;
    assert_eq!(frame["agent"], OTHER);
    peer.send(&format!(
        r#"{{"type":"register-refused","agent":"{OTHER}","reason":"too-many-agents"}}"#
    ))
    .await;
    assert_eq!(task.await.unwrap(), Err(RegisterError::Refused));
    // One it never answers is refused at its deadline.
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.register(&host(), OTHER, None, "x").await });
    peer.recv().await;
    tokio::time::advance(Duration::from_secs(5)).await;
    assert_eq!(task.await.unwrap(), Err(RegisterError::Refused));
}

#[tokio::test(start_paused = true)]
async fn a_host_that_cannot_run_a_helper_is_blocked_and_says_why() {
    let rig = rig();
    *rig.helper.0.lock().unwrap() = Err(Unavailable::WindowsHost);
    rig.broker.start(&host(), 1);
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::WindowsHost)
        )
    })
    .await;
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 0);
}

// -- reply, registration and policy ordering --

#[tokio::test(start_paused = true)]
async fn a_reply_whose_answer_could_not_be_written_is_refused_and_the_call_ends_with_the_link() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    // The helper's side of the channel goes away: the answer cannot be written.
    let Peer {
        written,
        events: _events,
        terminated: _,
    } = peer;
    drop(written);
    let result = rig.broker.reply(&host(), id, 1, Choice::Allow, None).await;
    assert_eq!(
        result,
        Err(ReplyError::NotLive),
        "said Ok for an answer nobody got"
    );
    // The dialog is told the link was lost, never that the call was answered.
    let ended = next(&mut stream).await;
    assert!(
        matches!(
            ended,
            ApprovalEvent::Withdrawn {
                why: Why::GuardLinkLost,
                ..
            }
        ),
        "{ended:?}"
    );
    assert_ne!(
        rig.broker.availability(&host()),
        Availability::Unavailable(Unavailable::Starting)
    );
}

#[tokio::test(start_paused = true)]
async fn a_reply_the_caller_gave_up_on_is_never_written_and_a_later_deny_wins() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    // The task cannot take a command now: block it by holding its channel with a
    // reply whose caller already left.
    let tx = rig.broker.hub_route_for_test(&host(), id.run).unwrap();
    let (respond, answer) = tokio::sync::oneshot::channel();
    drop(answer);
    tx.try_send(crate::guard_broker::hub::Cmd::Reply {
        run: id.run,
        id: id.id,
        revision: 1,
        choice: Choice::Allow,
        confirm: None,
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        respond,
        claim: Arc::default(),
    })
    .unwrap();
    // The user, told "busy", denies.
    let (frame, result) = confirmed(&rig, &mut peer, id, 1, Choice::Deny, None).await;
    result.unwrap();
    assert_eq!(frame["type"], "answer");
    assert_eq!(
        frame["decision"], "deny",
        "the stale Allow was written first"
    );
    assert!(peer.try_recv().is_none());
}

#[tokio::test(start_paused = true)]
async fn a_broker_that_goes_live_and_dies_at_once_is_retried_with_a_growing_wait() {
    let rig = rig();
    let mut peer = rig.channels.add(16);
    rig.broker.start(&host(), 1);
    let t0 = tokio::time::Instant::now();
    let mut gaps = Vec::new();
    for round in 0..7_usize {
        peer.handshake(1).await;
        until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
        let next = rig.channels.add(16);
        let lost = tokio::time::Instant::now();
        peer.events.send(TerminalEvent::Lost).await.unwrap();
        until(|| {
            matches!(
                rig.broker.availability(&host()),
                Availability::Unavailable(Unavailable::BrokerLost(_))
            )
        })
        .await;
        while rig.channels.opens.load(Ordering::SeqCst) != round + 2 {
            tokio::time::advance(Duration::from_millis(100)).await;
            tokio::task::yield_now().await;
        }
        gaps.push(lost.elapsed());
        peer = next;
    }
    // 1, 2, 4, 8, 16, 32, 60 seconds, within the step of the loop.
    for (gap, want) in gaps.iter().zip([1, 2, 4, 8, 16, 32, 60]) {
        let want = Duration::from_secs(want);
        assert!(
            *gap >= want && *gap < want + Duration::from_millis(300),
            "{gaps:?}"
        );
    }
    assert!(t0.elapsed() > Duration::from_secs(120));
}

#[tokio::test(start_paused = true)]
async fn a_retry_asked_for_during_a_run_does_not_cut_the_next_wait_short() {
    let rig = rig();
    let peer = live(&rig).await;
    // The user clicks Retry guard while the run is up.
    rig.broker.retry(&host());
    let _next = rig.channels.add(16);
    peer.events.send(TerminalEvent::Lost).await.unwrap();
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::BrokerLost(_))
        )
    })
    .await;
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        rig.channels.opens.load(Ordering::SeqCst),
        1,
        "the stored permit skipped the wait"
    );
    tokio::time::advance(Duration::from_millis(1_001)).await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 2).await;
}

#[tokio::test(start_paused = true)]
async fn unregistering_while_a_registration_waits_lets_the_same_agent_register_again() {
    let rig = rig();
    let mut peer = live(&rig).await;
    let broker = Arc::clone(&rig.broker);
    let first = tokio::spawn(async move { broker.register(&host(), AGENT, None, "Claude").await });
    assert_eq!(peer.recv().await["type"], "register");
    rig.broker.unregister(&host(), AGENT);
    assert_eq!(peer.recv().await["type"], "unregister");
    // The first caller is told at once, not at its deadline.
    assert_eq!(first.await.unwrap(), Err(RegisterError::Refused));
    // The same launch tries again against a healthy broker.
    let broker = Arc::clone(&rig.broker);
    let second = tokio::spawn(async move { broker.register(&host(), AGENT, None, "Claude").await });
    let frame = peer.recv().await;
    assert_eq!(frame["type"], "register");
    peer.send(&format!(r#"{{"type":"registered","agent":"{AGENT}"}}"#))
        .await;
    assert_eq!(second.await.unwrap(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn the_policy_is_read_after_the_open_so_an_edit_during_it_is_written_first() {
    let channels = Channels::new();
    let policy = Policy::at(1);
    let gate = super::fakes::GatedHelper::new();
    let broker = GuardBroker::new(
        GuardDeps {
            audit: Arc::new(super::super::audit::MemoryAudit),
            transport: Arc::clone(&channels) as _,
            policy: Arc::clone(&policy) as _,
            helper: Arc::clone(&gate) as _,
            jitter: Arc::new(|| 0.5),
            stable: Duration::from_secs(10),
        },
        0,
    );
    let mut peer = channels.add(16);
    broker.start(&host(), 1);
    until(|| gate.entered.load(Ordering::SeqCst)).await;
    // The user edits the policy while the helper is being looked at.
    policy.set(Ok(snapshot(2)));
    broker.policy_changed(&host());
    gate.go.notify_one();
    assert_eq!(peer.recv().await["type"], "hello");
    let first = peer.recv().await;
    assert_eq!(first["revision"], 2, "the stale revision went first");
    peer.handshake_frames(2).await;
    until(|| matches!(broker.availability(&host()), Availability::Live(_))).await;
}

#[tokio::test(start_paused = true)]
async fn a_run_is_live_only_on_the_policy_last_written() {
    let rig = rig();
    let mut peer = live(&rig).await;
    // A newer policy is written: until the broker applies it the host is not
    // shown as live, and once it does, it is.
    rig.policy.set(Ok(snapshot(2)));
    rig.broker.policy_changed(&host());
    assert_eq!(peer.recv().await["revision"], 2);
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::Starting)
        )
    })
    .await;
    peer.send(r#"{"type":"applied","revision":2}"#).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
}

#[tokio::test(start_paused = true)]
async fn a_parked_host_that_was_removed_gives_up_its_slot_and_task() {
    let rig = rig();
    let mut peer = rig.channels.add(16);
    rig.broker.start(&host(), 1);
    peer.recv().await;
    peer.recv().await;
    peer.send(&super::support::hello_json(SHA)).await;
    peer.send(r#"{"type":"error","code":"folder-unsafe"}"#)
        .await;
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::NeedsAttention(_))
        )
    })
    .await;
    assert_eq!(rig.broker.hosts().len(), 1);
    // The host is removed from the saved hosts; the list changed.
    rig.policy.set(Err(PolicyError::NoSuchHost));
    rig.broker.policy_changed(&host());
    until(|| rig.broker.hosts().is_empty()).await;
    // The same for a host waiting out a backoff.
    let rig = self::rig();
    rig.channels
        .add_error(crate::guard_broker::OpenError::Failed("down"));
    rig.broker.start(&host(), 1);
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 1).await;
    rig.policy.set(Err(PolicyError::NoSuchHost));
    rig.broker.policy_changed(&host());
    until(|| rig.broker.hosts().is_empty()).await;
}

#[tokio::test(start_paused = true)]
async fn a_probe_that_failed_is_retried_and_only_a_missing_file_parks_the_host() {
    use crate::guard_broker::OpenError;
    // A probe that failed: tried again after a wait.
    let rig = rig();
    rig.channels
        .add_error(OpenError::Failed("the helper could not be checked"));
    let mut peer = rig.channels.add(16);
    rig.broker.start(&host(), 1);
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 1).await;
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::BrokerLost(_))
        )
    })
    .await;
    tokio::time::advance(Duration::from_millis(1_001)).await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 2).await;
    peer.handshake(1).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    // No file: parked as not installed. A file that cannot be used: parked as
    // such. Neither is retried by itself.
    for (error, want) in [
        (OpenError::NoHelper, Unavailable::NotInstalled),
        (OpenError::Unusable, Unavailable::CheckFailed),
    ] {
        let rig = self::rig();
        rig.channels.add_error(error);
        rig.broker.start(&host(), 1);
        until(|| rig.broker.availability(&host()) == Availability::Unavailable(want.clone())).await;
        tokio::time::advance(Duration::from_secs(600)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
        assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn a_live_broker_whose_next_helper_look_fails_once_waits_and_starts_again() {
    let rig = rig();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    // The run ends, and the next look at the helper fails: the link dropped or
    // timed out, so whether the helper is there is not known.
    *rig.helper.0.lock().unwrap() = Err(Unavailable::Unchecked);
    let mut second = rig.channels.add(16);
    peer.events.send(TerminalEvent::Lost).await.unwrap();
    until(|| peer.terminated()).await;
    tokio::time::advance(Duration::from_millis(1_001)).await;
    until(|| {
        rig.broker.availability(&host())
            == Availability::Unavailable(Unavailable::BrokerLost("the helper could not be checked"))
    })
    .await;
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 1);
    // The look answers again: the host is started after the wait, not parked
    // until the user retries.
    *rig.helper.0.lock().unwrap() = Ok(super::support::expected());
    tokio::time::advance(Duration::from_millis(2_001)).await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 2).await;
    second.handshake(1).await;
    until(|| matches!(rig.broker.availability(&host()), Availability::Live(_))).await;
    register(&rig, &mut second, AGENT).await;
}

#[tokio::test(start_paused = true)]
async fn a_socket_nobody_asked_for_or_a_path_a_hook_cannot_take_ends_the_run() {
    for (hello, bound, why) in [
        (
            super::support::hello_json(SHA),
            r#"{"type":"bound","socket":"/tmp/other.sock"}"#.to_owned(),
            "bound",
        ),
        (
            super::support::hello_json(SHA).replace(SPOOL, "/home/a b/spool"),
            format!(r#"{{"type":"bound","socket":"{SOCKET}"}}"#),
            "spool",
        ),
    ] {
        let rig = rig();
        let mut peer = rig.channels.add(16);
        rig.broker.start(&host(), 1);
        peer.recv().await;
        peer.recv().await;
        peer.send_lossy(&hello).await;
        peer.send_lossy(&bound).await;
        peer.send_lossy(r#"{"type":"applied","revision":1}"#).await;
        until(|| {
            matches!(
                rig.broker.availability(&host()),
                Availability::Unavailable(Unavailable::BrokerLost("protocol error"))
            )
        })
        .await;
        assert!(
            !matches!(rig.broker.availability(&host()), Availability::Live(_)),
            "{why}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn on_a_windows_host_availability_gives_the_reason_the_launcher_shows() {
    let rig = rig();
    *rig.helper.0.lock().unwrap() = Err(Unavailable::WindowsHost);
    rig.broker.start(&host(), 1);
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::WindowsHost)
        )
    })
    .await;
    let Availability::Unavailable(why) = rig.broker.availability(&host()) else {
        unreachable!()
    };
    let text = why.message();
    assert!(
        text.contains("unavailable") && text.contains("guarded Windows host"),
        "{text}"
    );
    assert!(text.contains("no Windows build"), "{text}");
    // Nothing for the user to click: no install exists for Windows.
    assert_eq!(why.action(), None);
    assert_eq!(rig.channels.opens.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn an_allow_on_a_prod_host_needs_the_typed_name_and_a_deny_never_does() {
    let rig = rig();
    let mut prod = snapshot(1);
    prod.confirm_name = Some("prod-db-1".to_owned());
    rig.policy.set(Ok(prod));
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let ApprovalEvent::Request { approval, .. } = next(&mut stream).await else {
        panic!("not a request");
    };
    assert!(approval.confirm_required);
    let id = approval.id;
    for typed in [
        None,
        Some(""),
        Some("prod-db-2"),
        Some("PROD-DB-1"),
        Some(" prod-db-1"),
    ] {
        assert_eq!(
            rig.broker.reply(&host(), id, 1, Choice::Allow, typed).await,
            Err(ReplyError::Confirm),
            "{typed:?}"
        );
    }
    assert!(
        peer.try_recv().is_none(),
        "an Allow without the name was written"
    );
    // The call is still held: the right name allows it.
    let (frame, result) = confirmed(&rig, &mut peer, id, 1, Choice::Allow, Some("prod-db-1")).await;
    result.unwrap();
    assert_eq!(frame["decision"], "allow");
    // A Deny needs no name.
    peer.send(&held_json(2, 1, AGENT)).await;
    let approval = loop {
        if let ApprovalEvent::Request { approval, .. } = next(&mut stream).await {
            break approval;
        }
    };
    let (frame, result) = confirmed(&rig, &mut peer, approval.id, 1, Choice::Deny, None).await;
    result.unwrap();
    assert_eq!(frame["decision"], "deny");
}

#[tokio::test(start_paused = true)]
async fn a_host_that_is_not_prod_asks_for_no_name() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let ApprovalEvent::Request { approval, .. } = next(&mut stream).await else {
        panic!("not a request");
    };
    assert!(!approval.confirm_required);
    let (frame, result) = confirmed(&rig, &mut peer, approval.id, 1, Choice::Allow, None).await;
    result.unwrap();
    assert_eq!(frame["decision"], "allow");
}

#[tokio::test(start_paused = true)]
async fn a_view_that_reloads_replaces_its_old_subscription_and_the_newest_gets_what_waits() {
    let rig = rig();
    let mut first = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let held = next(&mut first).await;
    // Reloads that leave their subscriptions behind: more than the limit,
    // with no event between them.
    let mut streams = Vec::new();
    for _ in 0..40 {
        streams.push(rig.broker.subscribe());
    }
    // The newest gets the call that waits, once.
    let newest = streams.last_mut().unwrap();
    assert_eq!(next(newest).await, held);
    // The oldest was dropped to make room: its stream ends.
    assert!(
        first.next().await.is_none(),
        "the oldest subscription was kept"
    );
    let mut last = streams.pop().unwrap();
    peer.send(&held_json(2, 1, AGENT)).await;
    let later = next(&mut last).await;
    assert_eq!(id_of(&later).id, 2);
}

#[tokio::test(start_paused = true)]
async fn an_allow_queued_before_the_policy_refresh_is_refused_and_the_old_answer_is_never_written()
{
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    // The edit committed and the notification has not been seen: the host's
    // policy is revision 2 and the driver has not been nudged.
    rig.policy.set(Ok(snapshot(2)));
    let result = rig.broker.reply(&host(), id, 1, Choice::Allow, None).await;
    assert_eq!(
        result,
        Err(ReplyError::Revision),
        "the old Allow was admitted, or refused for another reason"
    );
    // The helper got the new policy and never the old answer.
    let mut frames = Vec::new();
    while let Some(frame) = peer.try_recv() {
        frames.push(frame);
    }
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0]["type"], "policy");
    assert_eq!(frames[0]["revision"], 2);
    // The call was withdrawn with the sentence for the agent and the dialog.
    assert!(matches!(
        next(&mut stream).await,
        ApprovalEvent::Withdrawn {
            why: Why::PolicyChanged,
            ..
        }
    ));
    // A late nudge changes nothing: no answer follows.
    rig.broker.policy_changed(&host());
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert!(peer.try_recv().is_none(), "an answer was written");
}

#[tokio::test(start_paused = true)]
async fn a_reply_is_reported_only_when_the_helper_finished_the_call() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    // The answer is written, and nobody has said it was acted on yet.
    assert_eq!(peer.recv().await["type"], "answer");
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(!task.is_finished(), "told the user before the helper acted");
    assert!(
        tokio::time::timeout(Duration::from_millis(1), stream.next())
            .await
            .is_err(),
        "the call left the other windows as answered"
    );
    // The helper's record of the call: now it is answered, here and elsewhere.
    finish_call(&mut peer, 1, 1, "allowed", "").await;
    assert_eq!(task.await.unwrap(), Ok(()));
    assert!(matches!(
        next(&mut stream).await,
        ApprovalEvent::Withdrawn {
            why: Why::Answered,
            ..
        }
    ));
}

#[tokio::test(start_paused = true)]
async fn an_answer_the_writer_accepted_and_lost_afterwards_is_unconfirmed_and_ends_with_the_link() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    // The writer took the answer off the queue, and the link dies before the
    // helper acted on it.
    assert_eq!(peer.recv().await["type"], "answer");
    peer.events.send(TerminalEvent::Lost).await.unwrap();
    // Written: never "not live", which says nothing was.
    assert_eq!(task.await.unwrap(), Err(ReplyError::Unconfirmed));
    let ended = next(&mut stream).await;
    assert!(
        matches!(
            ended,
            ApprovalEvent::Withdrawn {
                why: Why::GuardLinkLost,
                ..
            }
        ),
        "{ended:?}"
    );
}

/// An Allow written, and the call ended by the helper with `reason` before it
/// read the answer: its cancellation, then its record of a denied call, cross
/// the answer. The reply result and the event the views got.
async fn allow_ended_by_the_helper(
    reason: &str,
    cancelled_first: bool,
) -> (Result<(), ReplyError>, ApprovalEvent, Peer) {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    assert_eq!(peer.recv().await["type"], "answer");
    if cancelled_first {
        peer.send(&format!(
            r#"{{"type":"cancelled","id":1,"reason":"{reason}"}}"#
        ))
        .await;
    }
    finish_call(&mut peer, 1, 1, "denied", reason).await;
    let result = task.await.unwrap();
    (result, next(&mut stream).await, peer)
}

#[tokio::test(start_paused = true)]
async fn an_allow_the_helper_ended_because_the_agent_left_is_refused_with_that_reason() {
    let (result, event, _peer) = allow_ended_by_the_helper("client-gone", true).await;
    assert_eq!(result, Err(ReplyError::Ended(Why::ClientGone)));
    assert!(
        matches!(
            event,
            ApprovalEvent::Withdrawn {
                why: Why::ClientGone,
                ..
            }
        ),
        "{event:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_allow_the_helper_timed_out_before_reading_is_refused_and_keeps_the_no_answer_reason() {
    let (result, event, _peer) = allow_ended_by_the_helper("no-answer", true).await;
    assert_eq!(result, Err(ReplyError::Ended(Why::NoAnswer)));
    assert!(
        matches!(
            event,
            ApprovalEvent::Withdrawn {
                why: Why::NoAnswer,
                ..
            }
        ),
        "{event:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_denied_record_alone_does_not_confirm_an_allow() {
    let (result, event, _peer) = allow_ended_by_the_helper("no-answer", false).await;
    assert_eq!(result, Err(ReplyError::Ended(Why::NoAnswer)));
    assert!(
        matches!(
            event,
            ApprovalEvent::Withdrawn {
                why: Why::NoAnswer,
                ..
            }
        ),
        "{event:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_cancellation_of_an_answered_call_refuses_the_reply_without_a_record() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Deny, None).await });
    assert_eq!(peer.recv().await["type"], "answer");
    peer.send(r#"{"type":"cancelled","id":1,"reason":"agent-ended"}"#)
        .await;
    assert_eq!(task.await.unwrap(), Err(ReplyError::Ended(Why::AgentEnded)));
    assert!(matches!(
        next(&mut stream).await,
        ApprovalEvent::Withdrawn {
            why: Why::AgentEnded,
            ..
        }
    ));
}

/// The frames `tauminus-guard` writes for a user's Deny: `cancelled` with the
/// user's reason, then the record of the denied call. The helper acted on the
/// answer, so the reply succeeds and the views see it answered.
#[tokio::test(start_paused = true)]
async fn a_user_deny_the_helper_cancels_and_records_is_delivered() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Deny, None).await });
    assert_eq!(peer.recv().await["decision"], "deny");
    peer.send(r#"{"type":"cancelled","id":1,"reason":"denied-by-user"}"#)
        .await;
    finish_call(&mut peer, 1, 1, "denied", "denied-by-user").await;
    assert_eq!(task.await.unwrap(), Ok(()));
    let event = next(&mut stream).await;
    assert!(
        matches!(
            event,
            ApprovalEvent::Withdrawn {
                why: Why::Answered,
                ..
            }
        ),
        "{event:?}"
    );
}

/// An Allow the helper ended for the user's reason is still not an allow:
/// `denied-by-user` settles only a Deny.
#[tokio::test(start_paused = true)]
async fn an_allow_cancelled_as_denied_by_the_user_is_refused_on_the_cancel() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    assert_eq!(peer.recv().await["type"], "answer");
    // No record follows: the cancel alone refuses an Allow, and the delivery
    // deadline never has to.
    peer.send(r#"{"type":"cancelled","id":1,"reason":"denied-by-user"}"#)
        .await;
    assert_eq!(task.await.unwrap(), Err(ReplyError::Ended(Why::Cancelled)));
    let event = next(&mut stream).await;
    assert!(
        matches!(
            event,
            ApprovalEvent::Withdrawn {
                why: Why::Cancelled,
                ..
            }
        ),
        "{event:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_deny_the_helper_denied_for_its_own_deadline_is_not_reported_as_the_users() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Deny, None).await });
    assert_eq!(peer.recv().await["type"], "answer");
    finish_call(&mut peer, 1, 1, "denied", "no-answer").await;
    assert_eq!(task.await.unwrap(), Err(ReplyError::Ended(Why::NoAnswer)));
}

#[tokio::test(start_paused = true)]
async fn an_answer_the_helper_never_confirms_is_reported_unconfirmed_and_leaves_the_views() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    assert_eq!(peer.recv().await["type"], "answer");
    // The helper's record never comes (spooled: its outbox was full).
    let result = task.await.unwrap();
    assert_eq!(
        result,
        Err(ReplyError::Unconfirmed),
        "Busy says nothing was written, and the Allow was"
    );
    assert!(matches!(
        next(&mut stream).await,
        ApprovalEvent::Withdrawn {
            why: Why::Unconfirmed,
            ..
        }
    ));
    // The call is no longer shown or held: a later Deny writes nothing.
    let again = rig.broker.reply(&host(), id, 1, Choice::Deny, None).await;
    assert_eq!(again, Err(ReplyError::Unknown));
    assert!(peer.try_recv().is_none());
    assert!(matches!(
        rig.broker.availability(&host()),
        Availability::Live(_)
    ));
}

#[tokio::test(start_paused = true)]
async fn an_answer_written_before_the_broker_stopped_is_unconfirmed_and_never_busy() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    assert_eq!(peer.recv().await["type"], "answer");
    // The host's broker is stopped before the helper's record comes: the
    // task ends and drops the replier's answer.
    assert!(rig.broker.stop(&host(), Some(1)));
    assert_eq!(
        task.await.unwrap(),
        Err(ReplyError::Unconfirmed),
        "Busy says nothing was sent, and the Allow was"
    );
}

#[tokio::test(start_paused = true)]
async fn an_answer_written_late_is_settled_within_the_wait_of_its_replier() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    // The fence waits 1.5 s on the policy, inside its own 2 s: the answer is
    // written 1.5 s into the replier's 5 s.
    let held = rig.policy.1.write().await;
    let asked = tokio::time::Instant::now();
    let broker = Arc::clone(&rig.broker);
    let task = tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    tokio::time::sleep(Duration::from_millis(1_500)).await;
    drop(held);
    assert_eq!(peer.recv().await["type"], "answer");
    // The helper's record never comes.
    let event = next(&mut stream).await;
    let settled = asked.elapsed();
    assert!(
        matches!(
            event,
            ApprovalEvent::Withdrawn {
                why: Why::Unconfirmed,
                ..
            }
        ),
        "{event:?}"
    );
    assert!(
        settled <= Duration::from_secs(5),
        "settled {settled:?} after the reply, past the replier's wait"
    );
    assert_eq!(task.await.unwrap(), Err(ReplyError::Unconfirmed));
}

#[tokio::test(start_paused = true)]
async fn a_policy_read_that_hangs_refuses_the_reply_as_busy_and_keeps_the_run() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    // The host book is held by a save.
    let held = rig.policy.1.write().await;
    let started = tokio::time::Instant::now();
    let result = rig.broker.reply(&host(), id, 1, Choice::Allow, None).await;
    assert_eq!(result, Err(ReplyError::Busy));
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "the fence waited past its bound"
    );
    assert!(
        peer.try_recv().is_none(),
        "a reply refused as busy was written"
    );
    drop(held);
    // The run is as it was: live, the call still shown, and answered now.
    assert!(matches!(
        rig.broker.availability(&host()),
        Availability::Live(_)
    ));
    let (frame, result) = confirmed(&rig, &mut peer, id, 1, Choice::Deny, None).await;
    result.unwrap();
    assert_eq!(frame["decision"], "deny");
}

#[tokio::test(start_paused = true)]
async fn a_reply_whose_caller_gave_up_during_the_fence_writes_no_answer_and_a_later_deny_wins() {
    let rig = rig();
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    peer.send(&held_json(1, 1, AGENT)).await;
    let id = id_of(&next(&mut stream).await);
    // The fence waits on the policy while the caller's wait runs out.
    let held = rig.policy.1.write().await;
    let tx = rig.broker.hub_route_for_test(&host(), id.run).unwrap();
    let (respond, _answer) = tokio::sync::oneshot::channel();
    let claim = Arc::new(crate::guard_broker::hub::Claim::default());
    tx.try_send(crate::guard_broker::hub::Cmd::Reply {
        run: id.run,
        id: id.id,
        revision: 1,
        choice: Choice::Allow,
        confirm: None,
        deadline: tokio::time::Instant::now() + Duration::from_secs(5),
        respond,
        claim: Arc::clone(&claim),
    })
    .unwrap();
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    // The caller's wait ran out: it takes the reply and says Busy.
    assert!(claim.give_up(), "the task took the reply before its fence");
    // The policy read resumes, with the policy unchanged.
    drop(held);
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(peer.try_recv().is_none(), "the expired Allow was written");
    let (frame, result) = confirmed(&rig, &mut peer, id, 1, Choice::Deny, None).await;
    result.unwrap();
    assert_eq!(frame["decision"], "deny");
}

/// Each write is observed at the adapter boundary and completed by the test.
pub(super) struct ControlledAudit(
    pub(super)  tokio::sync::mpsc::UnboundedSender<(
        super::super::audit::GuardBatch,
        tokio::sync::oneshot::Sender<bool>,
    )>,
);

impl super::super::audit::GuardAudit for ControlledAudit {
    fn append(
        &self,
        batch: super::super::audit::GuardBatch,
    ) -> crate::ports::BoxFuture<'_, Result<(), super::super::audit::AuditError>> {
        let (done, wait) = tokio::sync::oneshot::channel();
        self.0.send((batch, done)).unwrap();
        Box::pin(async move {
            if wait.await == Ok(true) {
                Ok(())
            } else {
                Err(super::super::audit::AuditError::Failed)
            }
        })
    }
}

pub(super) async fn authorization(
    events: &mut tokio::sync::mpsc::UnboundedReceiver<(
        super::super::audit::GuardBatch,
        tokio::sync::oneshot::Sender<bool>,
    )>,
    success: bool,
) -> super::super::audit::GuardEvent {
    let (super::super::audit::GuardBatch::Call(event), done) = events.recv().await.unwrap() else {
        panic!("expected authorization")
    };
    assert_eq!(
        event.phase,
        super::super::audit::GuardEventPhase::Authorization
    );
    done.send(success).unwrap();
    event
}

fn plain_call(id: u64, revision: u64, outcome: &str, reason: &str) -> String {
    serde_json::json!({"type":"call","id":id,"request":format!("{id:032x}"),"revision":revision,"agent":AGENT,"session":OTHER,"cwd":"/work",
        "command":"echo guard-fixture","findings":[],"outcome":outcome,"reason":reason}).to_string()
}

#[tokio::test(start_paused = true)]
async fn records_each_policy_unavailable_denial_before_ack_and_keeps_session_order() {
    use super::super::audit::GuardBatch;
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut peer = live(&rig).await;
    peer.send(&plain_call(1, 0, "denied", "policy-unavailable"))
        .await;
    peer.send(&plain_call(2, 1, "allowed", "")).await;
    let (GuardBatch::Call(first), done) = events.recv().await.unwrap() else {
        panic!("expected live call")
    };
    assert_eq!(first.reason, "policy-unavailable");
    assert_eq!(first.phase, super::super::audit::GuardEventPhase::Proposal);
    assert_eq!(first.decision, "proposed-deny");
    assert_eq!(first.host, host().as_str());
    assert_eq!(first.session.as_deref(), Some(OTHER));
    assert_eq!(first.command.as_deref(), Some("echo guard-fixture"));
    assert_eq!(first.policy_revision, Some(0));
    assert!(events.try_recv().is_err());
    assert!(peer.try_recv().is_none());
    done.send(true).unwrap();
    authorization(&mut events, true).await;
    assert_eq!(
        peer.recv().await,
        serde_json::json!({"type":"call-ack","id":1,"revision":0,"outcome":"denied","status":"recorded"})
    );
    let (GuardBatch::Call(second), done) = events.recv().await.unwrap() else {
        panic!("expected live call")
    };
    assert_eq!(second.session, first.session);
    assert_eq!(second.phase, super::super::audit::GuardEventPhase::Proposal);
    assert_eq!(second.decision, "proposed-allow");
    done.send(false).unwrap();
    assert_eq!(
        peer.recv().await,
        serde_json::json!({"type":"call-ack","id":2,"revision":1,"outcome":"allowed","status":"recording-failed"})
    );
}

#[tokio::test(start_paused = true)]
async fn spool_ack_requires_a_durable_write_and_an_interrupted_batch_replays() {
    use super::super::audit::GuardBatch;
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut peer = live(&rig).await;
    let frame = serde_json::json!({"type":"spooled","epoch":OTHER,"records":[{"e":OTHER,"n":7,"t":11,"a":null,"r":"policy-unavailable","d":null}],"dropped":2,"upto":7}).to_string();
    peer.send(&frame).await;
    let (_, done) = events.recv().await.unwrap();
    done.send(false).unwrap();
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::BrokerLost("recording failed"))
        )
    })
    .await;
    assert!(peer.try_recv().is_none());
    let mut replacement = rig.channels.add(16);
    tokio::time::advance(Duration::from_secs(2)).await;
    replacement.handshake(1).await;
    replacement.send(&frame).await;
    let (
        GuardBatch::Spool {
            records, dropped, ..
        },
        done,
    ) = events.recv().await.unwrap()
    else {
        panic!("expected spool batch")
    };
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].0, 7);
    assert_eq!(records[0].1.reason, "policy-unavailable");
    assert_eq!(records[0].1.time_ms, 11);
    assert_eq!(dropped, Some(2));
    assert!(replacement.try_recv().is_none());
    done.send(true).unwrap();
    assert_eq!(
        replacement.recv().await,
        serde_json::json!({"type":"spool-ack","epoch":OTHER,"upto":7})
    );
}

#[tokio::test(start_paused = true)]
async fn a_full_recording_queue_immediately_denies_new_calls_and_resumes_after_drain() {
    use super::super::audit::GuardBatch;
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut peer = live(&rig).await;
    // Each call queues a proposal and its authorization. Together, 128 pairs
    // contain 16 MiB of command text plus their structured metadata.
    let command = "x".repeat(super::super::wire::MAX_COMMAND);
    let mut frame: serde_json::Value =
        serde_json::from_str(&plain_call(1, 1, "allowed", "")).unwrap();
    frame["command"] = serde_json::Value::String(command);
    for id in 1..=128 {
        frame["id"] = id.into();
        peer.send(&frame.to_string()).await;
    }
    let refusal = peer.recv().await;
    assert_eq!(refusal["type"], "call-ack");
    assert_eq!(refusal["status"], "recording-backlog");
    let first_refused = refusal["id"].as_u64().unwrap();
    assert!((124..=128).contains(&first_refused));
    let mut peer_count = 0;
    for _ in 1..first_refused {
        let (GuardBatch::Call(_), done) = events.recv().await.unwrap() else {
            panic!("expected call")
        };
        done.send(true).unwrap();
        authorization(&mut events, true).await;
        loop {
            let ack = peer.recv().await;
            if ack["status"] == "recorded" {
                peer_count += 1;
                assert_eq!(ack["id"], peer_count);
                break;
            }
            assert_eq!(ack["status"], "recording-backlog");
        }
    }
    peer.send(&plain_call(129, 1, "allowed", "")).await;
    let (_, done) = events.recv().await.unwrap();
    done.send(true).unwrap();
    authorization(&mut events, true).await;
    let ack = peer.recv().await;
    assert_eq!(ack["id"], 129);
    assert_eq!(ack["status"], "recorded");
}

#[tokio::test(start_paused = true)]
async fn a_policy_edit_during_a_sealed_append_precedes_the_receipt_that_could_allow_the_call() {
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut peer = live(&rig).await;
    peer.send(&plain_call(17, 1, "allowed", "")).await;
    let (_, done) = events.recv().await.unwrap();
    rig.policy.set(Ok(snapshot(2)));
    done.send(true).unwrap();
    authorization(&mut events, true).await;
    let policy = peer.recv().await;
    assert_eq!(policy["type"], "policy");
    assert_eq!(policy["revision"], 2);
    let receipt = peer.recv().await;
    assert_eq!(receipt["type"], "call-ack");
    assert_eq!(receipt["revision"], 1);
}

#[tokio::test(start_paused = true)]
async fn a_lost_link_after_recording_and_enqueuing_its_ack_never_confirms_a_user_allow() {
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    let held = serde_json::json!({"type":"held","id":1,"request":"00000000000000000000000000000001","revision":1,"agent":AGENT,"session":OTHER,"cwd":"/work",
        "command":"echo guard-fixture","findings":[{"rule":"policy","command":"echo guard-fixture"}]});
    peer.send(&held.to_string()).await;
    let id = id_of(&next(&mut stream).await);
    let broker = rig.broker.clone();
    let answered =
        tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    assert_eq!(peer.recv().await["type"], "answer");
    peer.send(&plain_call(1, 1, "allowed", "")).await;
    let (super::super::audit::GuardBatch::Call(event), done) = events.recv().await.unwrap() else {
        panic!("expected a call")
    };
    assert_eq!(event.decided_by, "user");
    done.send(true).unwrap();
    authorization(&mut events, true).await;
    assert_eq!(peer.recv().await["status"], "recorded");
    assert!(!answered.is_finished());
    peer.events.send(TerminalEvent::Lost).await.unwrap();
    assert_eq!(answered.await.unwrap(), Err(ReplyError::Unconfirmed));
}

#[tokio::test(start_paused = true)]
async fn deletion_enqueues_cursor_cleanup_before_the_returned_future_is_polled() {
    use super::super::audit::GuardBatch;
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let peer = live(&rig).await;
    peer.send(&plain_call(1, 1, "denied", "policy-unavailable"))
        .await;
    let (GuardBatch::Call(_), old) = events.recv().await.unwrap() else {
        panic!("expected old event")
    };
    rig.broker.stop(&host(), None);
    let cleanup = rig.broker.forget_recording_host(&host());
    let mut replacement = live(&rig).await;
    replacement.send(&plain_call(2, 1, "allowed", "")).await;
    old.send(true).unwrap();
    authorization(&mut events, true).await;
    let (GuardBatch::ForgetHost(deleted), done) = events.recv().await.unwrap() else {
        panic!("expected cleanup")
    };
    assert_eq!(deleted, host().as_str());
    done.send(true).unwrap();
    let (GuardBatch::Call(_), new) = events.recv().await.unwrap() else {
        panic!("expected replacement event")
    };
    new.send(true).unwrap();
    authorization(&mut events, true).await;
    cleanup.await.unwrap();
    assert_eq!(replacement.recv().await["id"], 2);
}

#[tokio::test(start_paused = true)]
async fn a_user_answer_is_confirmed_only_by_a_durably_recorded_terminal_outcome() {
    use super::super::audit::{GuardBatch, GuardEventPhase};
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut stream = rig.broker.subscribe();
    let mut peer = live(&rig).await;
    register(&rig, &mut peer, AGENT).await;
    let request = format!("{:032x}", 1);
    let mut hold: serde_json::Value =
        serde_json::from_str(&plain_call(1, 1, "allowed", "")).unwrap();
    hold.as_object_mut().unwrap().remove("outcome");
    hold.as_object_mut().unwrap().remove("reason");
    hold["type"] = "held".into();
    peer.send(&hold.to_string()).await;
    let id = id_of(&next(&mut stream).await);
    let broker = rig.broker.clone();
    let answer =
        tokio::spawn(async move { broker.reply(&host(), id, 1, Choice::Allow, None).await });
    assert_eq!(peer.recv().await["type"], "answer");
    peer.send(&plain_call(1, 1, "allowed", "")).await;
    let (GuardBatch::Call(proposal), write) = events.recv().await.unwrap() else {
        panic!("expected proposal")
    };
    assert_eq!(proposal.phase, GuardEventPhase::Proposal);
    assert_eq!(proposal.decision, "proposed-allow");
    assert!(peer.try_recv().is_none());
    write.send(true).unwrap();
    authorization(&mut events, true).await;
    assert_eq!(peer.recv().await["status"], "recorded");
    assert!(!answer.is_finished());
    peer.send(&serde_json::json!({"type":"call-finished","id":1,"request":request,"revision":1,"agent":AGENT,"session":OTHER,"outcome":"allowed","reason":""}).to_string()).await;
    let (GuardBatch::Call(outcome), written) = events.recv().await.unwrap() else {
        panic!("expected final outcome")
    };
    assert_eq!(outcome.phase, GuardEventPhase::Final);
    assert_eq!(outcome.decision, "allowed");
    assert_eq!(outcome.call_id, proposal.call_id);
    assert!(!answer.is_finished());
    written.send(true).unwrap();
    assert_eq!(answer.await.unwrap(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_committed_proposal_and_failed_authorization_never_return_a_positive_receipt() {
    use super::super::audit::{GuardBatch, GuardEventPhase};
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut peer = live(&rig).await;
    peer.send(&plain_call(5, 1, "allowed", "")).await;
    let (GuardBatch::Call(proposal), done) = events.recv().await.unwrap() else {
        panic!("expected proposal")
    };
    assert_eq!(proposal.phase, GuardEventPhase::Proposal);
    done.send(true).unwrap();
    let (GuardBatch::Call(authorization), durable) = events.recv().await.unwrap() else {
        panic!("expected authorization")
    };
    assert_eq!(authorization.phase, GuardEventPhase::Authorization);
    assert_eq!(authorization.decision, "authorized-allow");
    assert_eq!(authorization.call_id, proposal.call_id);
    assert!(peer.try_recv().is_none());
    durable.send(false).unwrap();
    assert_eq!(peer.recv().await["status"], "recording-failed");
}

#[tokio::test(start_paused = true)]
async fn a_verified_registration_is_refused_when_its_launch_mapping_cannot_be_saved() {
    use super::super::audit::GuardBatch;
    use super::super::run::Scope;
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut peer = live(&rig).await;
    let broker = rig.broker.clone();
    let registered = tokio::spawn(async move {
        broker
            .register_scoped(
                &host(),
                AGENT,
                None,
                "example",
                Some(Scope {
                    token: None,
                    session: "web/tmux:1:2/$1".into(),
                    project: Some("project".into()),
                }),
            )
            .await
    });
    assert_eq!(peer.recv().await["type"], "register");
    peer.send(&serde_json::json!({"type":"registered","agent":AGENT}).to_string())
        .await;
    let (
        GuardBatch::RegisterScope {
            session, project, ..
        },
        durable,
    ) = events.recv().await.unwrap()
    else {
        panic!("expected verified launch mapping")
    };
    assert_eq!(session, "web/tmux:1:2/$1");
    assert_eq!(project.as_deref(), Some("project"));
    assert!(!registered.is_finished());
    durable.send(false).unwrap();
    assert_eq!(registered.await.unwrap(), Err(RegisterError::Refused));
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::BrokerLost("recording failed"))
        )
    })
    .await;
}

#[tokio::test(start_paused = true)]
async fn replay_records_a_durable_release_and_confirms_delivery_only_on_a_hook_receipt() {
    use super::super::audit::{GuardBatch, GuardEventPhase};
    let (writes, mut events) = tokio::sync::mpsc::unbounded_channel();
    let rig = rig_with_audit(Arc::new(ControlledAudit(writes)));
    let mut peer = live(&rig).await;
    let request = "00112233445566778899aabbccddeeff";
    for (seq, reason, phase, decision) in [
        (
            1,
            "allow-released",
            GuardEventPhase::Release,
            "released-allow",
        ),
        (2, "allow-received", GuardEventPhase::Final, "allowed"),
    ] {
        let frame = serde_json::json!({"type":"spooled","epoch":OTHER,"records":[{"e":OTHER,"n":seq,"t":5,"a":AGENT,"q":request,"s":OTHER,"r":reason,"d":null}],"dropped":0,"upto":seq});
        peer.send(&frame.to_string()).await;
        let (GuardBatch::Spool { records, .. }, durable) = events.recv().await.unwrap() else {
            panic!("expected replay")
        };
        assert_eq!(records.len(), 1);
        let (number, event) = &records[0];
        assert_eq!(*number, seq);
        assert_eq!(event.phase, phase);
        assert_eq!(event.decision, decision);
        assert_eq!(event.reason, reason);
        assert_eq!(event.agent.as_deref(), Some(AGENT));
        assert_eq!(event.session.as_deref(), Some(OTHER));
        assert_eq!(event.call_id.as_deref(), Some(request));
        assert!(event.command.is_none() && event.command_sha256.is_none());
        assert!(peer.try_recv().is_none());
        durable.send(true).unwrap();
        assert_eq!(
            peer.recv().await,
            serde_json::json!({"type":"spool-ack","epoch":OTHER,"upto":seq})
        );
        assert!(events.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn helper_binary_swapped_during_session_is_detected_by_checksum_at_next_start() {
    let rig = rig();
    let peer = live(&rig).await;
    // The running helper reports that the on-disk binary changed mid-session.
    peer.send(r#"{"type":"error","code":"helper-changed"}"#)
        .await;
    until(|| peer.terminated()).await;
    assert!(matches!(
        rig.broker.availability(&host()),
        Availability::Unavailable(Unavailable::BrokerLost(_))
    ));
    // At the next start after swap, the helper's new SHA-256 differs from the
    // bundled checksum, so the broker parks rather than letting calls through.
    let mut next = rig.channels.add(16);
    rig.broker.retry(&host());
    tokio::time::advance(Duration::from_millis(1_001)).await;
    until(|| rig.channels.opens.load(Ordering::SeqCst) == 2).await;
    next.recv().await;
    next.recv().await;
    next.send(&super::support::hello_json(&"d".repeat(64)))
        .await;
    until(|| {
        matches!(
            rig.broker.availability(&host()),
            Availability::Unavailable(Unavailable::NeedsAttention("helper binary differs"))
        )
    })
    .await;
    until(|| next.terminated()).await;
}
