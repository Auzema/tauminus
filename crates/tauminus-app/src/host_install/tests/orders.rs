// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every order of the five user actions on one host, against an independent model of the slot.

use super::*;

#[derive(Debug, Clone, Copy)]
enum Op {
    Plan,
    RunCurrent,
    RunOld,
    Cancel,
    Dismiss,
}

const OPS: [Op; 5] = [
    Op::Plan,
    Op::RunCurrent,
    Op::RunOld,
    Op::Cancel,
    Op::Dismiss,
];

/// What the slot should be, written without looking at the implementation.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Model {
    Idle,
    Offered,
    Ended,
}

/// The ids of the plans the walk has seen.
#[derive(Default)]
struct Walk {
    current: Option<String>,
    old: Option<String>,
    /// Once the install succeeded the host has a packaged tmux.
    installed: bool,
}

async fn apply(r: &Rig, op: Op, model: &mut Model, walk: &mut Walk) {
    let steps_before = r.host.steps_run().len();
    match op {
        Op::Plan if walk.installed => {
            // Repeat after success: the host has tmux, so nothing is offered.
            assert_eq!(
                r.plan().await.unwrap_err().refusal,
                Refusal::AlreadyInstalled
            );
        }
        Op::Plan => {
            let plan = r.plan().await.unwrap();
            walk.old = walk.current.replace(plan.id).or_else(|| walk.old.take());
            *model = Model::Offered;
        }
        Op::RunCurrent => {
            let result = match walk.current.clone() {
                Some(id) => r.run(&id).await,
                None => r.run("none").await,
            };
            if *model == Model::Offered {
                let status = result.expect("an offered plan runs");
                assert!(status.ready, "the scripted host installs tmux");
                *model = Model::Ended;
                walk.installed = true;
                r.host
                    .set_facts(&format!("{FACTS_APT_USER}tmux\t/usr/bin/tmux\towned\n"));
                assert_eq!(r.host.steps_run().len(), steps_before + 3);
                return;
            }
            // Idle: no plan. Ended: the plan was claimed. Either way nothing runs.
            assert_eq!(result.unwrap_err(), Refusal::PlanGone);
        }
        Op::RunOld => {
            let id = walk.old.clone().unwrap_or_else(|| "old".to_owned());
            assert_eq!(r.run(&id).await.unwrap_err(), Refusal::PlanGone);
        }
        Op::Cancel => {
            let result = r.installs.cancel(&r.web);
            match model {
                Model::Offered => {
                    assert_eq!(result, Ok(()));
                    *model = Model::Idle;
                }
                _ => assert_eq!(result, Err(Refusal::NothingToCancel)),
            }
        }
        Op::Dismiss => {
            let result = r.installs.dismiss(&r.web);
            match model {
                Model::Ended => {
                    assert_eq!(result, Ok(()));
                    *model = Model::Idle;
                }
                _ => assert_eq!(result, Err(Refusal::NotEnded)),
            }
        }
    }
    assert_eq!(
        r.host.steps_run().len(),
        steps_before,
        "{op:?} ran a command"
    );
}

fn check(r: &Rig, model: &Model) {
    let status = r.installs.status(&r.web);
    let expected = match model {
        Model::Idle => PhaseName::Idle,
        Model::Offered => PhaseName::Offered,
        Model::Ended => PhaseName::Ended,
    };
    assert_eq!(status.phase, expected);
    // Ready is a state of a verified end only, and an offer carries no outcome.
    assert_eq!(
        status.ready,
        *model == Model::Ended
            && status
                .outcome
                .as_ref()
                .is_some_and(|o| o.outcome.is_success())
    );
    assert_eq!(status.outcome.is_some(), *model == Model::Ended);
}

fn next(sequence: &mut [usize]) -> bool {
    for digit in sequence.iter_mut().rev() {
        *digit += 1;
        if *digit < OPS.len() {
            return true;
        }
        *digit = 0;
    }
    false
}

#[tokio::test]
async fn every_order_of_plan_run_cancel_and_dismiss_keeps_the_slot_consistent() {
    let mut total = 0;
    for length in 1..=5 {
        let mut sequence = vec![0usize; length];
        loop {
            let r = rig(FACTS_APT_USER).checked().await;
            r.host.set_runtimes(Ok(TMUX_34));
            let (mut model, mut walk) = (Model::Idle, Walk::default());
            for &index in &sequence {
                apply(&r, OPS[index], &mut model, &mut walk).await;
                check(&r, &model);
            }
            total += 1;
            if !next(&mut sequence) {
                break;
            }
        }
    }
    assert_eq!(total, (1..=5).map(|n| 5usize.pow(n)).sum::<usize>());
}
