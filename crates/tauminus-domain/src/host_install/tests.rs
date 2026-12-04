// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn plan(n: u8) -> PlanId {
    PlanId::new(format!("p{n}"))
}

#[expect(clippy::unnecessary_wraps, reason = "the binding type of a saved host")]
fn bind(n: u8) -> Binding {
    Some(format!("b{n}"))
}

fn ok() -> Outcome {
    Outcome::Succeeded {
        version: "3.4".to_owned(),
    }
}

fn alphabet() -> Vec<Event> {
    let mut events = Vec::new();
    for p in [1, 2] {
        events.push(Event::Offer {
            plan: plan(p),
            binding: bind(1),
        });
        events.push(Event::Claim {
            plan: plan(p),
            binding: bind(1),
        });
        events.push(Event::Finish {
            plan: plan(p),
            binding: bind(1),
            outcome: ok(),
        });
        events.push(Event::Finish {
            plan: plan(p),
            binding: bind(1),
            outcome: Outcome::Failed {
                cause: FailCause::CommandFailed,
                exit: Some(100),
            },
        });
    }
    // An old endpoint binding for the first plan.
    events.push(Event::Claim {
        plan: plan(1),
        binding: bind(2),
    });
    events.push(Event::Finish {
        plan: plan(1),
        binding: bind(2),
        outcome: ok(),
    });
    events.push(Event::Cancel);
    events.push(Event::Dismiss);
    events
}

/// What an event may do to a phase, stated without the implementation.
fn check_step(before: &Phase, event: &Event, result: Result<(), Refusal>, after: &Phase) {
    // Invariant 2: Running is entered only by a claim of the offered plan under its binding.
    if let Phase::Running { plan, binding } = after
        && before != after
    {
        assert_eq!(
            (before, event),
            (
                &Phase::Offered {
                    plan: plan.clone(),
                    binding: binding.clone()
                },
                &Event::Claim {
                    plan: plan.clone(),
                    binding: binding.clone()
                }
            ),
            "Running entered from {before:?} by {event:?}"
        );
    }
    // Invariant 4: success is entered only by a verified finish of the running plan.
    if after.is_ready() && before != after {
        let Phase::Running { plan, binding } = before else {
            panic!("success from {before:?} by {event:?}");
        };
        assert_eq!(
            event,
            &Event::Finish {
                plan: plan.clone(),
                binding: binding.clone(),
                outcome: ok()
            }
        );
    }
    // Invariant 1: a running slot refuses an offer and keeps running.
    if before.is_running() && matches!(event, Event::Offer { .. }) {
        assert_eq!(result, Err(Refusal::InProgress));
        assert_eq!(before, after);
    }
    // Invariant 3: a stale finish changes nothing.
    if let (Event::Finish { plan, binding, .. }, Err(_)) = (event, result) {
        assert_eq!(before, after);
        assert!(
            !matches!(before, Phase::Running { plan: p, binding: b } if p == plan && b == binding)
        );
    }
    // An error changes nothing, except a claim under another binding, which burns the plan.
    if result.is_err() {
        if let (
            Phase::Offered { plan, binding },
            Event::Claim {
                plan: p,
                binding: b,
            },
        ) = (before, event)
            && plan == p
            && binding != b
        {
            assert_eq!(
                after,
                &Phase::Ended {
                    plan: plan.clone(),
                    outcome: Outcome::Rejected(Difference::Binding)
                }
            );
        } else {
            assert_eq!(before, after, "{event:?} failed but changed the phase");
        }
    }
    // Invariant 5: cancelling a running install ends it interrupted.
    if before.is_running() && matches!(event, Event::Cancel) {
        assert!(matches!(
            after,
            Phase::Ended {
                outcome: Outcome::Interrupted(Interruption::Cancelled),
                ..
            }
        ));
    }
}

fn walk(depth: usize, phase: &Phase, events: &[Event], visited: &mut usize) {
    if depth == 0 {
        return;
    }
    for event in events {
        let mut next = phase.clone();
        let result = next.apply(event.clone());
        check_step(phase, event, result, &next);
        *visited += 1;
        walk(depth - 1, &next, events, visited);
    }
}

#[test]
fn every_event_order_keeps_the_invariants() {
    let events = alphabet();
    let mut visited = 0;
    walk(5, &Phase::Idle, &events, &mut visited);
    let n = events.len();
    assert_eq!(visited, (1..=5).map(|d| n.pow(d)).sum::<usize>());
}

fn run_to_end(outcome: Outcome) -> Phase {
    let mut phase = Phase::Idle;
    phase
        .apply(Event::Offer {
            plan: plan(1),
            binding: bind(1),
        })
        .unwrap();
    phase
        .apply(Event::Claim {
            plan: plan(1),
            binding: bind(1),
        })
        .unwrap();
    phase
        .apply(Event::Finish {
            plan: plan(1),
            binding: bind(1),
            outcome,
        })
        .unwrap();
    phase
}

#[test]
fn only_a_verified_success_is_ready() {
    let outcomes = [
        (ok(), true),
        (
            Outcome::TooOld {
                version: "3.0".into(),
            },
            false,
        ),
        (Outcome::CheckFailed, false),
        (
            Outcome::Failed {
                cause: FailCause::NeedsRoot,
                exit: Some(1),
            },
            false,
        ),
        (Outcome::Interrupted(Interruption::LinkLost), false),
        (Outcome::Interrupted(Interruption::Deadline), false),
        (Outcome::Rejected(Difference::Account), false),
    ];
    for (outcome, ready) in outcomes {
        let phase = run_to_end(outcome.clone());
        assert_eq!(phase.is_ready(), ready, "{outcome:?}");
        assert_eq!(outcome.offers_retry(), !ready, "{outcome:?}");
    }
}

#[test]
fn a_cancelled_run_ignores_its_late_result_and_never_reads_as_success() {
    let mut phase = Phase::Idle;
    phase
        .apply(Event::Offer {
            plan: plan(1),
            binding: bind(1),
        })
        .unwrap();
    phase
        .apply(Event::Claim {
            plan: plan(1),
            binding: bind(1),
        })
        .unwrap();
    phase.apply(Event::Cancel).unwrap();
    let late = phase.apply(Event::Finish {
        plan: plan(1),
        binding: bind(1),
        outcome: ok(),
    });
    assert_eq!(late, Err(Refusal::PlanGone));
    assert!(!phase.is_ready());
}

#[test]
fn a_late_result_of_an_old_plan_never_applies_to_a_newer_run() {
    let mut phase = run_to_end(Outcome::Interrupted(Interruption::LinkLost));
    phase.apply(Event::Dismiss).unwrap();
    phase
        .apply(Event::Offer {
            plan: plan(2),
            binding: bind(2),
        })
        .unwrap();
    phase
        .apply(Event::Claim {
            plan: plan(2),
            binding: bind(2),
        })
        .unwrap();
    let stale = phase.apply(Event::Finish {
        plan: plan(1),
        binding: bind(1),
        outcome: ok(),
    });
    assert_eq!(stale, Err(Refusal::PlanGone));
    assert!(phase.is_running());
}

#[test]
fn a_claimed_plan_is_claimed_once() {
    let mut phase = Phase::Idle;
    phase
        .apply(Event::Offer {
            plan: plan(1),
            binding: bind(1),
        })
        .unwrap();
    let claim = Event::Claim {
        plan: plan(1),
        binding: bind(1),
    };
    assert_eq!(phase.apply(claim.clone()), Ok(()));
    assert_eq!(phase.apply(claim), Err(Refusal::PlanGone));
    assert!(phase.is_running());
}

#[test]
fn the_refusal_messages_are_fixed_and_free_of_connectors() {
    let all = [
        Refusal::NoMethod,
        Refusal::AmbiguousManager,
        Refusal::HomebrewNotOffered,
        Refusal::HerdrUnsupported,
        Refusal::NeedsRoot,
        Refusal::ManagedOutside,
        Refusal::AlreadyInstalled,
        Refusal::NeedsCheck,
        Refusal::HostChanged,
        Refusal::PlanExpired,
        Refusal::PlanGone,
        Refusal::InProgress,
        Refusal::NoLiveLink,
        Refusal::ProbeFailed,
        Refusal::GuardUnavailable,
        Refusal::NameMismatch,
        Refusal::NothingToCancel,
        Refusal::NotEnded,
    ];
    let mut ids: Vec<_> = all.iter().map(|r| r.id()).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), all.len());
    for refusal in all {
        let text = refusal.message();
        assert!(
            !text.contains(" \u{b7} ") && !text.contains('\u{2014}'),
            "{text}"
        );
    }
}
