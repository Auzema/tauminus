// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The decisions of one broker run, one case each.

use super::support::{
    AGENT, OTHER, SHA, SOCKET, SPOOL, applied, approvals, bound, cancelled, expected, frame,
    heartbeat, held, held_json, hello, hello_json, key, live_core, registered, snapshot, writes,
};
use crate::guard_broker::core::{
    APPLIED, ApprovalId, Close, Core, HEARTBEAT_EVERY, HOLD, In, LOSS, Out, READY, REGISTER,
    ReplyRefusal, Why,
};
use crate::guard_broker::held::MAX_HELD;
use crate::guard_broker::wire::{Choice, ToBroker};

fn closes(outs: &[Out]) -> Option<&Close> {
    outs.iter().find_map(|out| match out {
        Out::Close(why) => Some(why),
        _ => None,
    })
}

fn replied(outs: &[Out]) -> Option<Result<(), ReplyRefusal>> {
    outs.iter().find_map(|out| match out {
        Out::Replied(result) => Some(*result),
        _ => None,
    })
}

fn reply(id: u64, revision: u64, choice: Choice) -> In {
    In::Reply {
        id,
        revision,
        choice,
        confirm: None,
        wait_until: u64::MAX,
    }
}

#[test]
fn a_run_starts_with_hello_and_the_first_policy() {
    let (core, outs) = Core::start(9, expected(), snapshot(5), 0);
    assert_eq!(
        writes(&outs),
        vec![
            crate::guard_broker::wire::hello(),
            ToBroker::Policy {
                revision: 5,
                active: true,
                allow: vec!["ls *".into()],
                deny: Vec::new(),
            }
        ]
    );
    assert!(!core.live());
    assert_eq!(core.revision(), 5);
}

#[test]
fn a_run_is_live_only_after_hello_bound_and_applied() {
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    assert!(core.step(hello(), 1).is_empty(), "nothing is written");
    assert!(!core.live());
    assert!(core.step(bound(), 1).is_empty(), "expected nothing");
    assert!(!core.live());
    let outs = core.step(applied(1), 1);
    assert!(core.live());
    assert_eq!(
        outs,
        vec![Out::Ready(crate::guard_broker::core::Ready {
            socket: SOCKET.to_owned(),
            spool: SPOOL.to_owned(),
        })]
    );
    // The other order of the same three frames.
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    core.step(hello(), 1);
    core.step(applied(1), 1);
    assert!(!core.live());
    core.step(bound(), 1);
    assert!(core.live());
}

#[test]
fn a_helper_that_is_not_the_bundled_one_ends_the_run_as_fatal() {
    let bad = [
        (hello_json(&"c".repeat(64)), "helper binary differs"),
        (
            hello_json(SHA).replace(tauminus_domain::agent_journal::HELPER_VERSION, "9.9.9"),
            "helper version differs",
        ),
        (
            hello_json(SHA).replace(
                &format!(
                    "\"protocol\":{}",
                    tauminus_domain::agent_journal::HELPER_PROTOCOL
                ),
                "\"protocol\":0",
            ),
            "helper protocol differs",
        ),
        (
            hello_json(SHA).replace("x86_64", "aarch64"),
            "helper target differs",
        ),
    ];
    for (json, what) in bad {
        let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
        let outs = core.step(frame(&json), 1);
        let why = closes(&outs).unwrap().clone();
        assert_eq!(why, Close::HelperMismatch(what));
        assert!(why.fatal());
        assert!(core.closed());
    }
}

#[test]
fn frames_out_of_order_end_the_run() {
    for first in [bound(), applied(1), heartbeat(1), held(1, 1, AGENT)] {
        let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
        let outs = core.step(first, 1);
        assert!(matches!(closes(&outs), Some(Close::Protocol(_))));
    }
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    core.step(hello(), 1);
    assert!(matches!(
        closes(&core.step(hello(), 1)),
        Some(Close::Protocol(_))
    ));
    // `applied` for a revision the desktop never wrote.
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    core.step(hello(), 1);
    assert!(matches!(
        closes(&core.step(applied(2), 1)),
        Some(Close::Protocol(_))
    ));
    // A second `bound`.
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    core.step(hello(), 1);
    core.step(bound(), 1);
    assert!(matches!(
        closes(&core.step(bound(), 1)),
        Some(Close::Protocol(_))
    ));
    // A frame the decoder refused.
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    assert!(matches!(
        closes(&core.step(In::Violation, 1)),
        Some(Close::Protocol(_))
    ));
}

#[test]
fn the_broker_error_codes_are_mapped_and_two_are_fatal() {
    for (code, fatal) in [
        ("folder-unsafe", true),
        ("socket-path-too-long", true),
        ("broker-busy", false),
        ("helper-changed", false),
        ("queue-full", false),
        ("something-new", false),
    ] {
        let (mut core, _) = live_core(1);
        let outs = core.step(frame(&format!(r#"{{"type":"error","code":"{code}"}}"#)), 4);
        let why = closes(&outs).unwrap();
        assert_eq!(why.fatal(), fatal, "{code}");
        // Nothing from the host's text reaches the reason.
        assert!(!why.code().contains("something-new"));
    }
}

#[test]
fn a_held_call_reaches_the_view_once_and_a_reply_answers_it_once() {
    let (mut core, _) = live_core(4);
    let outs = core.step(held(1, 1, AGENT), 10);
    let shown = approvals(&outs);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].id, ApprovalId { run: 4, id: 1 });
    assert_eq!(shown[0].revision, 1);
    assert_eq!(shown[0].command, "rm -rf build");
    assert_eq!(core.held(), 1);

    let outs = core.step(reply(1, 1, Choice::Allow), 11);
    assert_eq!(
        writes(&outs),
        vec![ToBroker::Answer {
            id: 1,
            revision: 1,
            decision: Choice::Allow
        }]
    );
    assert_eq!(replied(&outs), Some(Ok(())));
    assert_eq!(core.held(), 0);
    // A second reply to the same call, and a reply for an id never held.
    let again = core.step(reply(1, 1, Choice::Allow), 12);
    assert!(writes(&again).is_empty(), "expected nothing");
    assert_eq!(replied(&again), Some(Err(ReplyRefusal::Unknown)));
    let unknown = core.step(reply(99, 1, Choice::Allow), 12);
    assert!(writes(&unknown).is_empty(), "expected nothing");
    assert_eq!(replied(&unknown), Some(Err(ReplyRefusal::Unknown)));
}

#[test]
fn a_reply_under_another_revision_is_refused_and_keeps_the_call() {
    let (mut core, _) = live_core(1);
    core.step(held(1, 1, AGENT), 10);
    let outs = core.step(reply(1, 2, Choice::Allow), 11);
    assert!(writes(&outs).is_empty(), "expected nothing");
    assert_eq!(replied(&outs), Some(Err(ReplyRefusal::Revision)));
    assert_eq!(core.held(), 1);
    let outs = core.step(reply(1, 1, Choice::Deny), 12);
    assert_eq!(replied(&outs), Some(Ok(())));
}

#[test]
fn a_policy_change_while_a_call_is_held_withdraws_it_before_the_new_policy_is_written() {
    let (mut core, _) = live_core(2);
    core.step(held(1, 1, AGENT), 10);
    let outs = core.step(In::Policy(snapshot(2)), 11);
    let withdrawn = outs.iter().position(|out| {
        matches!(
            out,
            Out::Withdrawn {
                why: Why::PolicyChanged,
                ..
            }
        )
    });
    let wrote = outs
        .iter()
        .position(|out| matches!(out, Out::Write(ToBroker::Policy { revision: 2, .. })));
    assert!(withdrawn.unwrap() < wrote.unwrap());
    assert_eq!(Why::PolicyChanged.text(), "policy changed, ask again");
    assert_eq!(core.held(), 0);
    // The reply of the user, who had not seen the change yet, writes nothing,
    // whatever revision it names.
    for revision in [1, 2] {
        let outs = core.step(reply(1, revision, Choice::Allow), 12);
        assert!(writes(&outs).is_empty(), "expected nothing");
        assert!(matches!(replied(&outs), Some(Err(_))));
    }
    // The broker applies it, and a call held under the old revision that was
    // already on the wire is dropped, not shown.
    core.step(applied(2), 13);
    let late = core.step(held(2, 1, AGENT), 14);
    assert!(approvals(&late).is_empty(), "expected nothing");
    assert!(closes(&late).is_none());
    // A call under the new revision is shown, and a reply under it is written.
    let fresh = core.step(held(3, 2, AGENT), 15);
    assert_eq!(approvals(&fresh).len(), 1);
    let outs = core.step(reply(3, 2, Choice::Allow), 16);
    assert_eq!(replied(&outs), Some(Ok(())));
}

#[test]
fn no_reply_is_written_while_a_policy_waits_to_be_applied() {
    let (mut core, _) = live_core(1);
    core.step(In::Policy(snapshot(2)), 10);
    // A call under revision 2 before `applied(2)` is dropped: the broker has
    // not confirmed the policy it was held under.
    let outs = core.step(held(1, 2, AGENT), 11);
    assert!(approvals(&outs).is_empty(), "expected nothing");
    // A `held` under a revision never written is a protocol error.
    let (mut core, _) = live_core(1);
    assert!(matches!(
        closes(&core.step(held(1, 9, AGENT), 10)),
        Some(Close::Protocol(_))
    ));
}

#[test]
fn a_revision_never_goes_back() {
    let (mut core, _) = live_core(1);
    core.step(In::Policy(snapshot(3)), 10);
    assert!(
        core.step(In::Policy(snapshot(3)), 11).is_empty(),
        "expected nothing"
    );
    assert!(
        core.step(In::Policy(snapshot(2)), 12).is_empty(),
        "expected nothing"
    );
    assert_eq!(core.revision(), 3);
    // The heartbeat carries the revision last written.
    let outs = core.step(In::Tick, HEARTBEAT_EVERY + 1);
    assert!(writes(&outs).contains(&ToBroker::Heartbeat {
        seq: 1,
        revision: 3
    }));
}

#[test]
fn a_lost_channel_ends_the_run_and_nothing_is_answered_after() {
    let (mut core, _) = live_core(1);
    core.step(held(1, 1, AGENT), 10);
    let outs = core.step(In::Lost, 11);
    assert_eq!(closes(&outs), Some(&Close::ChannelLost));
    assert!(outs.iter().any(|out| matches!(
        out,
        Out::Withdrawn {
            why: Why::GuardLinkLost,
            ..
        }
    )));
    assert!(core.closed());
    assert!(!core.live());
    assert_eq!(core.held(), 0);
    for input in [
        reply(1, 1, Choice::Allow),
        In::Policy(snapshot(2)),
        held(2, 1, AGENT),
        In::Tick,
        hello(),
    ] {
        let outs = core.step(input, 12);
        assert!(writes(&outs).is_empty(), "expected nothing");
        assert!(approvals(&outs).is_empty(), "expected nothing");
        assert!(outs.iter().all(|out| !matches!(out, Out::Replied(Ok(())))));
    }
    assert_eq!(core.next_deadline(), None);
}

#[test]
fn a_request_id_is_never_taken_twice_and_ids_only_grow() {
    let (mut core, _) = live_core(1);
    core.step(held(5, 1, AGENT), 10);
    // The same id while held, and an older one.
    assert!(matches!(
        closes(&core.step(held(5, 1, AGENT), 11)),
        Some(Close::Protocol(_))
    ));
    let (mut core, _) = live_core(1);
    core.step(held(5, 1, AGENT), 10);
    core.step(reply(5, 1, Choice::Deny), 11);
    // After it ended, the same id and a lower one are refused too.
    assert!(matches!(
        closes(&core.step(held(5, 1, AGENT), 12)),
        Some(Close::Protocol(_))
    ));
    let (mut core, _) = live_core(1);
    core.step(held(5, 1, AGENT), 10);
    assert!(matches!(
        closes(&core.step(held(4, 1, AGENT), 11)),
        Some(Close::Protocol(_))
    ));
}

#[test]
fn a_call_of_an_agent_that_was_never_registered_is_dropped() {
    let (mut core, _) = live_core(1);
    let outs = core.step(held(1, 1, OTHER), 10);
    assert!(approvals(&outs).is_empty(), "expected nothing");
    assert_eq!(core.held(), 0);
    assert!(closes(&outs).is_none());
    // Its id is spent.
    assert!(closes(&core.step(held(1, 1, AGENT), 11)).is_some());
}

#[test]
fn more_calls_than_the_broker_holds_end_the_run() {
    let (mut core, _) = live_core(1);
    for id in 1..=MAX_HELD as u64 {
        core.step(held(id, 1, AGENT), 10);
    }
    assert_eq!(core.held(), MAX_HELD);
    let outs = core.step(held(MAX_HELD as u64 + 1, 1, AGENT), 11);
    assert!(matches!(closes(&outs), Some(Close::Protocol(_))));
}

#[test]
fn the_broker_cancelling_a_call_withdraws_it_with_the_reason() {
    for (reason, expected) in [
        ("policy-changed", Why::PolicyChanged),
        ("no-answer", Why::NoAnswer),
        ("agent-ended", Why::AgentEnded),
        ("client-gone", Why::ClientGone),
        ("anything", Why::Cancelled),
    ] {
        let (mut core, _) = live_core(1);
        core.step(held(1, 1, AGENT), 10);
        let outs = core.step(cancelled(1, reason), 11);
        assert_eq!(
            outs,
            vec![Out::Withdrawn {
                id: ApprovalId { run: 1, id: 1 },
                why: expected
            }]
        );
        assert_eq!(core.held(), 0);
        // A cancel for a call not held changes nothing.
        assert!(
            core.step(cancelled(1, reason), 12).is_empty(),
            "expected nothing"
        );
    }
}

#[test]
fn a_call_not_answered_is_dropped_at_its_deadline() {
    let (mut core, _) = live_core(1);
    core.step(held(1, 1, AGENT), 10);
    // The broker keeps answering heartbeats, so only the call times out.
    let mut now = 10;
    let mut seq = 0;
    while now + HEARTBEAT_EVERY < 10 + HOLD {
        now += HEARTBEAT_EVERY;
        let outs = core.step(In::Tick, now);
        assert!(closes(&outs).is_none());
        if writes(&outs)
            .iter()
            .any(|frame| matches!(frame, ToBroker::Heartbeat { .. }))
        {
            seq += 1;
            core.step(heartbeat(seq), now);
        }
        assert_eq!(core.held(), 1);
    }
    let outs = core.step(In::Tick, 10 + HOLD);
    assert!(outs.contains(&Out::Withdrawn {
        id: ApprovalId { run: 1, id: 1 },
        why: Why::NoAnswer
    }));
    assert_eq!(core.held(), 0);
}

#[test]
fn deadlines_end_a_run_that_does_not_start_or_does_not_answer() {
    // Applied, but never bound: the start deadline.
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    core.step(hello(), 1);
    core.step(applied(1), 1);
    assert_eq!(core.next_deadline(), Some(HEARTBEAT_EVERY));
    assert_eq!(
        closes(&core.step(In::Tick, READY)),
        Some(&Close::StartTimeout)
    );
    // A policy never applied within APPLIED.
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    core.step(hello(), 1);
    core.step(bound(), 1);
    assert!(closes(&core.step(In::Tick, APPLIED - 1)).is_none());
    assert_eq!(
        closes(&core.step(In::Tick, APPLIED)),
        Some(&Close::PolicyNotApplied)
    );
    // A policy written while live, never applied.
    let (mut core, _) = live_core(1);
    core.step(In::Policy(snapshot(2)), 100);
    assert_eq!(
        closes(&core.step(In::Tick, 100 + APPLIED)),
        Some(&Close::PolicyNotApplied)
    );
    // Silence for LOSS.
    let (mut core, _) = live_core(1);
    assert!(closes(&core.step(In::Tick, 3 + LOSS - 1)).is_none());
    assert_eq!(
        closes(&core.step(In::Tick, 3 + LOSS)),
        Some(&Close::HeartbeatLost)
    );
}

#[test]
fn a_heartbeat_the_desktop_never_sent_ends_the_run() {
    let (mut core, _) = live_core(1);
    assert!(matches!(
        closes(&core.step(heartbeat(1), 4)),
        Some(Close::Protocol(_))
    ));
    let (mut core, _) = live_core(1);
    core.step(In::Tick, HEARTBEAT_EVERY + 4);
    assert!(closes(&core.step(heartbeat(1), HEARTBEAT_EVERY + 5)).is_none());
    assert!(closes(&core.step(heartbeat(2), HEARTBEAT_EVERY + 6)).is_some());
}

#[test]
fn registering_waits_for_the_brokers_answer_and_is_bounded() {
    let (mut core, _) = live_core(1);
    // Already registered: answered at once, nothing written.
    let outs = core.step(
        In::Register {
            agent: key(AGENT),
            session: None,
            name: "a".into(),
        },
        4,
    );
    assert_eq!(outs, vec![Out::Registered(key(AGENT))]);
    // A new one is written and waits.
    let outs = core.step(
        In::Register {
            agent: key(OTHER),
            session: Some(key(AGENT)),
            name: "b".into(),
        },
        5,
    );
    assert_eq!(writes(&outs).len(), 1);
    assert!(!core.is_registered(&key(OTHER)));
    assert_eq!(
        core.step(registered(OTHER), 6),
        vec![Out::Registered(key(OTHER))]
    );
    assert!(core.is_registered(&key(OTHER)));
    // A `registered` nobody asked for registers nobody.
    let third = "00000000000000000000000000000001";
    assert!(
        core.step(registered(third), 7).is_empty(),
        "expected nothing"
    );
    assert!(!core.is_registered(&key(third)));
    // The broker refusing it.
    core.step(
        In::Register {
            agent: key(third),
            session: None,
            name: "c".into(),
        },
        8,
    );
    let outs = core.step(
        frame(&format!(
            r#"{{"type":"register-refused","agent":"{third}","reason":"too-many-agents"}}"#
        )),
        9,
    );
    assert_eq!(outs, vec![Out::RegisterRefused(key(third))]);
    // One that never answers is taken back at its deadline.
    core.step(
        In::Register {
            agent: key(third),
            session: None,
            name: "c".into(),
        },
        10,
    );
    let outs = core.step(In::Tick, 10 + REGISTER);
    assert!(outs.contains(&Out::RegisterRefused(key(third))));
    assert!(writes(&outs).contains(&ToBroker::Unregister { agent: key(third) }));
    // Registering needs a live run.
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    let outs = core.step(
        In::Register {
            agent: key(AGENT),
            session: None,
            name: "a".into(),
        },
        1,
    );
    assert_eq!(outs, vec![Out::RegisterRefused(key(AGENT))]);
}

#[test]
fn unregistering_withdraws_the_calls_of_the_agent() {
    let (mut core, _) = live_core(1);
    core.step(held(1, 1, AGENT), 10);
    let outs = core.step(In::Unregister { agent: key(AGENT) }, 11);
    assert!(outs.iter().any(|out| matches!(
        out,
        Out::Withdrawn {
            why: Why::AgentEnded,
            ..
        }
    )));
    assert_eq!(
        writes(&outs),
        vec![ToBroker::Unregister { agent: key(AGENT) }]
    );
    assert_eq!(core.held(), 0);
    assert!(!core.is_registered(&key(AGENT)));
    // An agent that was never registered writes nothing.
    assert!(
        core.step(In::Unregister { agent: key(OTHER) }, 12)
            .is_empty(),
        "expected nothing"
    );
}

#[test]
fn a_snapshot_carries_the_revision_the_flag_and_at_most_401_patterns() {
    use tauminus_domain::{Pattern, Policy, PolicyRevision};
    let pattern = |text: String| Pattern::parse(&text).unwrap();
    let policy = |allow: usize, deny: usize, active: bool| Policy {
        active,
        allow: (0..allow).map(|n| pattern(format!("ls dir{n}"))).collect(),
        deny: (0..deny).map(|n| pattern(format!("*rm{n}*"))).collect(),
        prod: true,
        revision: PolicyRevision::new(7).unwrap(),
    };
    let small = crate::guard_broker::Snapshot::from_policy(&policy(2, 1, false));
    assert_eq!(small.revision, 7);
    assert!(!small.active);
    assert_eq!(small.allow, ["ls dir0", "ls dir1"]);
    assert_eq!(small.deny, ["*rm0*"]);
    // Past the cap the allow patterns come first and the deny patterns fill
    // what is left: 401 in all.
    let big = crate::guard_broker::Snapshot::from_policy(&policy(300, 300, true));
    assert_eq!((big.allow.len(), big.deny.len()), (300, 101));
    let huge = crate::guard_broker::Snapshot::from_policy(&policy(500, 10, true));
    assert_eq!((huge.allow.len(), huge.deny.len()), (401, 0));
}

#[test]
fn text_from_the_host_is_made_visible_before_a_view_sees_it() {
    use crate::guard_broker::core::visible;
    // Plain text, tabs aside, is untouched, backslashes and quotes included.
    assert_eq!(
        visible("git log --format=\"%h\\n\""),
        "git log --format=\"%h\\n\""
    );
    // A control character shows as its picture, one for one.
    assert_eq!(visible("a\nb\tc\x1b[2J"), "a\u{240a}b\u{2409}c\u{241b}[2J");
    assert_eq!(visible("\x7f"), "\u{2421}");
    // A character that reorders or hides text shows as its code point.
    assert_eq!(visible("ls \u{202e}gpj.txt"), "ls ⟨U+202E⟩gpj.txt");
    assert_eq!(visible("a\u{200b}b\u{feff}"), "a⟨U+200B⟩b⟨U+FEFF⟩");
    assert_eq!(visible("x\u{85}y\u{2028}z"), "x⟨U+0085⟩y⟨U+2028⟩z");
    assert_eq!(visible("a\u{fe0f}b\u{e007f}"), "a⟨U+FE0F⟩b⟨U+E007F⟩");
    assert_eq!(visible("a\u{a0}b"), "a⟨U+00A0⟩b");
    // Control characters and their literal markers have distinct previews.
    assert_ne!(visible("rm\n-rf"), visible("rm -rf"));
    for (control, marker) in [
        ("\n", "␊"),
        ("\t", "␉"),
        ("\u{7f}", "␡"),
        ("\u{200b}", "⟨U+200B⟩"),
    ] {
        assert_ne!(visible(control), visible(marker));
    }
    assert_eq!(visible("left␊right"), "left⟨U+240A⟩right");
    assert_eq!(visible("⟨U+240A⟩"), "⟨U+27E8⟩U+240A⟩");
    // The approval a view receives carries the visible text.
    let (mut core, _) = live_core(1);
    let json = held_json(1, 1, AGENT).replace("rm -rf build", "rm \\u001b[31m x \u{202e}");
    let outs = core.step(frame(&json), 10);
    let shown = approvals(&outs);
    assert_eq!(shown[0].command, "rm \u{241b}[31m x ⟨U+202E⟩");
    assert!(!shown[0].command.chars().any(char::is_control));
}

#[test]
fn approval_text_keeps_an_invisible_filename_character_visible() {
    let (mut core, _) = live_core(1);
    for (id, label, expected) in [
        (1, "'notes.txt'", "'notes.txt'"),
        (2, "'notes\u{ad}.txt'", "'notes⟨U+00AD⟩.txt'"),
    ] {
        let json = held_json(id, 1, AGENT).replace("rm -rf build", label);
        let outs = core.step(frame(&json), 10);
        let shown = approvals(&outs);
        assert_eq!(shown[0].command, expected);
        assert_eq!(shown[0].findings[0].1, expected);
    }
}

#[test]
fn an_allow_needs_the_typed_name_when_the_policy_asks_and_a_deny_never_does() {
    let mut named = snapshot(1);
    named.confirm_name = Some("prod-1".to_owned());
    let (mut core, _) = Core::start(1, expected(), named, 0);
    for input in [hello(), bound(), applied(1)] {
        core.step(input, 1);
    }
    core.step(
        In::Register {
            agent: key(AGENT),
            session: None,
            name: "a".into(),
        },
        2,
    );
    core.step(registered(AGENT), 3);
    let shown = approvals(&core.step(held(1, 1, AGENT), 4));
    assert!(shown[0].confirm_required);
    let ask = |confirm: Option<&str>, choice| In::Reply {
        id: 1,
        revision: 1,
        choice,
        confirm: confirm.map(str::to_owned),
        wait_until: u64::MAX,
    };
    for typed in [None, Some("prod-2"), Some("Prod-1"), Some("")] {
        let outs = core.step(ask(typed, Choice::Allow), 5);
        assert_eq!(
            replied(&outs),
            Some(Err(ReplyRefusal::Confirm)),
            "{typed:?}"
        );
        assert!(writes(&outs).is_empty(), "expected nothing");
    }
    assert_eq!(core.held(), 1);
    let outs = core.step(ask(Some("prod-1"), Choice::Allow), 6);
    assert_eq!(replied(&outs), Some(Ok(())));
    // A Deny with no name at all.
    core.step(held(2, 1, AGENT), 7);
    let outs = core.step(
        In::Reply {
            id: 2,
            revision: 1,
            choice: Choice::Deny,
            confirm: None,
            wait_until: u64::MAX,
        },
        8,
    );
    assert_eq!(replied(&outs), Some(Ok(())));
    // The name follows the policy: a newer one that asks for none, or another name.
    let mut other = snapshot(2);
    other.confirm_name = Some("prod-9".to_owned());
    core.step(In::Policy(other), 9);
    core.step(applied(2), 10);
    core.step(held(3, 2, AGENT), 11);
    let outs = core.step(
        In::Reply {
            id: 3,
            revision: 2,
            choice: Choice::Allow,
            confirm: Some("prod-1".to_owned()),
            wait_until: u64::MAX,
        },
        12,
    );
    assert_eq!(replied(&outs), Some(Err(ReplyRefusal::Confirm)));
}

#[test]
fn unregistering_while_a_registration_waits_ends_the_wait() {
    let (mut core, _) = live_core(1);
    core.step(
        In::Register {
            agent: key(OTHER),
            session: None,
            name: "b".into(),
        },
        4,
    );
    let outs = core.step(In::Unregister { agent: key(OTHER) }, 5);
    assert!(outs.contains(&Out::RegisterRefused(key(OTHER))));
    // The answer that comes late registers nobody, and the agent can ask again.
    assert!(
        core.step(registered(OTHER), 6).is_empty(),
        "expected nothing"
    );
    assert!(!core.is_registered(&key(OTHER)));
    let outs = core.step(
        In::Register {
            agent: key(OTHER),
            session: None,
            name: "b".into(),
        },
        7,
    );
    assert_eq!(writes(&outs).len(), 1);
}

#[test]
fn a_run_is_live_on_the_last_policy_only_and_a_bound_names_the_socket_asked_for() {
    // A newer policy written before the first applied: not ready on the older.
    let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
    core.step(hello(), 1);
    core.step(bound(), 1);
    core.step(In::Policy(snapshot(2)), 2);
    assert!(core.step(applied(1), 3).is_empty(), "expected nothing");
    assert!(!core.live() && !core.current());
    let outs = core.step(applied(2), 4);
    assert!(matches!(outs[..], [Out::Ready(_)]));
    assert!(core.current());
    // A newer policy while live: live, not current, until applied.
    core.step(In::Policy(snapshot(3)), 5);
    assert!(core.live() && !core.current());
    core.step(applied(3), 6);
    assert!(core.current());
    // Another socket, or one a hook cannot take.
    for socket in ["/tmp/other.sock", "/tmp/has space.sock"] {
        let (mut core, _) = Core::start(1, expected(), snapshot(1), 0);
        core.step(hello(), 1);
        let outs = core.step(
            frame(&format!(r#"{{"type":"bound","socket":"{socket}"}}"#)),
            2,
        );
        assert!(
            matches!(closes(&outs), Some(Close::Protocol(_))),
            "{socket}"
        );
    }
}
