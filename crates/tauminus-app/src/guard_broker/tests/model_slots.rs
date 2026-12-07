// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every ordering, up to depth 5, of the starts, stops and ends of the tasks of
//! one host, through the real `Hub`: a smaller link incarnation changes
//! nothing, a larger one replaces, and what a replaced task made is dropped.

use super::support::{AGENT, key};
use crate::guard_broker::hub::{Hub, Reservation};
use tauminus_domain::HostId;

// -- the slots of the hosts --

#[derive(Debug, Clone, Copy)]
enum Op {
    Start(u64),
    StopAny,
    StopSome(u64),
    EndOldestTask,
    EndNewestTask,
    DeliverNewest,
    DeliverOldest,
    Subscribe,
}

const OPS: [Op; 9] = [
    Op::Start(1),
    Op::Start(2),
    Op::Start(3),
    Op::StopAny,
    Op::StopSome(1),
    Op::StopSome(2),
    Op::EndOldestTask,
    Op::EndNewestTask,
    Op::DeliverNewest,
];

fn approval(run: u64, id: u64) -> crate::guard_broker::core::Approval {
    crate::guard_broker::core::Approval {
        id: crate::guard_broker::core::ApprovalId { run, id },
        revision: 1,
        agent: key(AGENT),
        session: None,
        cwd: "/".to_owned(),
        command: "rm -rf x".to_owned(),
        findings: Vec::new(),
        confirm_required: false,
    }
}

struct World {
    hub: Hub,
    host: HostId,
    /// (task, incarnation, run) of every reservation made, oldest first.
    tasks: Vec<(u64, u64, u64)>,
    /// The incarnation the slot should have, `None` for no slot.
    slot: Option<(u64, u64)>,
    next_task: u64,
    /// The streams subscribed, oldest first.
    streams: Vec<crate::guard_broker::ApprovalStream>,
}

impl World {
    fn apply(&mut self, op: Op) {
        match op {
            Op::Start(incarnation) => {
                self.next_task += 1;
                let task = self.next_task;
                let existing = self.slot;
                match self.hub.reserve(&self.host, incarnation, task) {
                    Reservation::Made(_) => {
                        assert!(
                            existing.is_none_or(|(have, _)| have <= incarnation),
                            "a smaller incarnation replaced a larger one"
                        );
                        // `run` is the task's own number here.
                        self.hub.set_state(
                            &self.host,
                            task,
                            task,
                            crate::guard_broker::BrokerState::Starting,
                        );
                        self.slot = Some((incarnation, task));
                        self.tasks.push((task, incarnation, task));
                    }
                    Reservation::Stale => {
                        assert!(existing.unwrap().0 > incarnation);
                    }
                    Reservation::Running => {
                        assert_eq!(existing.unwrap().0, incarnation);
                    }
                    Reservation::TooMany => unreachable!(),
                }
            }
            Op::StopAny => {
                let removed = self.hub.remove(&self.host, None).is_some();
                assert_eq!(removed, self.slot.is_some());
                self.slot = None;
            }
            Op::StopSome(incarnation) => {
                let removed = self.hub.remove(&self.host, Some(incarnation)).is_some();
                let expected = self.slot.is_some_and(|(have, _)| have <= incarnation);
                assert_eq!(
                    removed, expected,
                    "a stop from an older link removed a newer one"
                );
                if removed {
                    self.slot = None;
                }
            }
            Op::EndOldestTask | Op::EndNewestTask => {
                let Some((task, _, _)) = (if matches!(op, Op::EndOldestTask) {
                    self.tasks.first()
                } else {
                    self.tasks.last()
                })
                .copied() else {
                    return;
                };
                self.hub.end_task(&self.host, task);
                if self.slot.is_some_and(|(_, current)| current == task) {
                    self.slot = None;
                }
            }
            Op::Subscribe => {
                // Never refused: at the limit the oldest makes room, and the
                // newest is told what waits now, whatever came before.
                let mut stream = self.hub.subscribe();
                assert!(self.hub.subscriber_count() <= super::super::hub::MAX_SUBSCRIBERS);
                let waiting = self.hub.pending_count();
                for _ in 0..waiting {
                    assert!(
                        stream.try_next().is_some(),
                        "the newest subscription missed a pending approval"
                    );
                }
                assert!(stream.try_next().is_none());
                self.streams.push(stream);
            }
            Op::DeliverNewest | Op::DeliverOldest => {
                let Some((task, _, run)) = (if matches!(op, Op::DeliverOldest) {
                    self.tasks.first()
                } else {
                    self.tasks.last()
                })
                .copied() else {
                    return;
                };
                let before = self.hub.pending_count();
                self.hub
                    .deliver(&self.host, task, approval(run, before as u64 + 1));
                let current = self.slot.is_some_and(|(_, t)| t == task);
                assert_eq!(
                    self.hub.pending_count(),
                    before + usize::from(current),
                    "an approval of a replaced task was applied"
                );
            }
        }
        assert_eq!(
            self.hub.incarnation_of(&self.host),
            self.slot.map(|(i, _)| i)
        );
        if self.slot.is_none() {
            assert_eq!(self.hub.slot_count(), 0);
            assert_eq!(self.hub.pending_count(), 0, "approvals outlived their slot");
        }
    }
}

fn walk_hub(ops: &[Op], depth: usize, path: &mut Vec<Op>, count: &mut u64) {
    // Re-run the path from an empty world: the hub is not cloneable.
    let mut world = World {
        hub: Hub::default(),
        host: HostId::parse("web").unwrap(),
        tasks: Vec::new(),
        slot: None,
        next_task: 0,
        streams: Vec::new(),
    };
    for op in path.iter() {
        world.apply(*op);
    }
    *count += 1;
    if depth == 0 {
        return;
    }
    for op in ops {
        path.push(*op);
        walk_hub(ops, depth - 1, path, count);
        path.pop();
    }
}

#[test]
fn every_ordering_of_the_slots_up_to_depth_5_keeps_the_newest_incarnation() {
    let mut count = 0;
    let mut ops = OPS.to_vec();
    ops.push(Op::DeliverOldest);
    ops.push(Op::Subscribe);
    walk_hub(&ops, 5, &mut Vec::new(), &mut count);
    // 11^0 + ... + 11^5.
    assert_eq!(count, 177_156);
}

/// A reservation that was replaced cannot attach its task to the newer slot:
/// the identity of the task, not the host, decides.
#[tokio::test]
async fn a_replaced_reservation_cannot_attach_its_task_to_the_newer_slot() {
    let hub = Hub::default();
    let host = HostId::parse("web").unwrap();
    let abort = || tokio::spawn(std::future::pending::<()>()).abort_handle();
    assert!(matches!(hub.reserve(&host, 1, 1), Reservation::Made(_)));
    assert!(matches!(hub.reserve(&host, 2, 2), Reservation::Made(_)));
    assert!(!hub.attach(&host, 1, abort()), "the old task attached");
    assert!(hub.attach(&host, 2, abort()));
    // A host with no slot has nothing to attach to.
    let other = HostId::parse("db").unwrap();
    assert!(!hub.attach(&other, 1, abort()));
}

#[test]
fn a_restored_subscriber_keeps_arrival_order_across_two_live_brokers() {
    use crate::guard_broker::{ApprovalEvent, BrokerState};
    let hub = Hub::default();
    let earlier = HostId::parse("earlier").unwrap();
    let later = HostId::parse("later").unwrap();
    for (host, run) in [(&earlier, 1), (&later, 2)] {
        assert!(matches!(hub.reserve(host, 1, run), Reservation::Made(_)));
        hub.set_state(host, run, run, BrokerState::Starting);
    }
    let mut live = hub.subscribe();
    for (host, run) in [(&later, 2), (&earlier, 1)] {
        let mut call = approval(run, 1);
        call.command = "pwd".into();
        hub.deliver(host, run, call);
    }
    let mut restored = hub.subscribe();
    for owner in [later, earlier] {
        let event = live.try_next().unwrap();
        assert!(matches!(&event, ApprovalEvent::Request {host,..} if host == &owner));
        assert_eq!(restored.try_next(), Some(event));
    }
}
