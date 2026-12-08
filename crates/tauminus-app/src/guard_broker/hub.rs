// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The registry of the broker runs of every host, the approvals they
//! delivered and the subscribers to them.
//!
//! One std mutex guards all of it. Nothing is awaited under it and nothing is
//! spawned under it. Every entry carries the identity of the task that made it
//! (`task`) and of the channel run it belongs to (`run`), and an update from a
//! task that is no longer the entry's is dropped under the same lock before it
//! is applied. The link incarnation of `HostLinks` orders registrations: a
//! smaller one is a no-op, a larger one replaces the entry.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use tauminus_domain::{HostId, HostRef, agent_launch::LaunchToken};
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::task::AbortHandle;

use super::Unavailable;
use super::core::{Approval, ApprovalId, ReplyRefusal, Why};
use super::wire::{Choice, Key};

/// Hosts with a slot at once.
pub(super) const MAX_HOSTS: usize = 256;
/// Subscribers to the approval stream at once.
pub(crate) const MAX_SUBSCRIBERS: usize = 16;
/// Events one subscriber may fall behind before it is dropped and must
/// subscribe again, which gives it the pending approvals once more.
pub(super) const SUBSCRIBER_QUEUE: usize = 64;
/// Commands waiting for one host's task.
pub(super) const COMMANDS: usize = 64;

/// What a view is told: a call that waits for the user, and the end of one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalEvent {
    Request {
        host: HostId,
        approval: Approval,
    },
    Withdrawn {
        host: HostId,
        id: ApprovalId,
        why: Why,
    },
}

/// The approvals pending when the subscription began, then each event once.
#[derive(Debug)]
pub struct ApprovalStream {
    first: VecDeque<ApprovalEvent>,
    rx: mpsc::Receiver<ApprovalEvent>,
}

impl ApprovalStream {
    /// The next event if one is ready, without waiting.
    #[cfg(test)]
    pub(super) fn try_next(&mut self) -> Option<ApprovalEvent> {
        self.first.pop_front().or_else(|| self.rx.try_recv().ok())
    }

    /// The next event; `None` when the hub dropped this subscriber (it fell
    /// behind) or is gone. A caller that gets `None` subscribes again.
    pub async fn next(&mut self) -> Option<ApprovalEvent> {
        if let Some(first) = self.first.pop_front() {
            return Some(first);
        }
        self.rx.recv().await
    }
}

/// Where a broker is, as the launcher needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrokerState {
    Starting,
    Live(LiveInfo),
    /// The channel ended; the next try is after a wait.
    Waiting(&'static str),
    /// A retry cannot cure it.
    NeedsAttention(&'static str),
    /// The host cannot run a broker until the user acts, or at all.
    Blocked(Unavailable),
}

/// What a live broker gives a launch: the hook is written with these.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveInfo {
    /// The channel run. Approvals of an older run name nothing.
    pub run: u64,
    pub socket: String,
    pub spool: String,
}

/// Whether the check on `host` can answer: fail-closed, so anything but
/// [`Availability::Live`] denies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Availability {
    Live(LiveInfo),
    Unavailable(Unavailable),
}

/// A command for the task of a host.
pub(super) enum Cmd {
    Reply {
        run: u64,
        id: u64,
        revision: u64,
        choice: Choice,
        confirm: Option<String>,
        /// When the replier stops waiting.
        deadline: tokio::time::Instant,
        respond: oneshot::Sender<Result<(), ReplyRefusal>>,
        claim: Arc<Claim>,
    },
    Register {
        run: u64,
        agent: Key,
        session: Option<Key>,
        name: String,
        scope: Option<super::run::Scope>,
        respond: oneshot::Sender<bool>,
    },
    Unregister {
        run: u64,
        agent: Key,
    },
    /// The host's policy may have changed: read it again.
    PolicyChanged,
}

/// Who owns a reply once its caller's wait runs out: the caller, which then
/// reports that nothing was written, or the host's task, which writes it. Each
/// side takes it with one compare-and-swap, so a reply is never reported as
/// unwritten after it was written.
#[derive(Debug, Default)]
pub(super) struct Claim(AtomicU8);

impl Claim {
    const OPEN: u8 = 0;
    const TASK: u8 = 1;
    const CALLER: u8 = 2;
    /// The task wrote the answer and waits for the helper's record.
    const WRITTEN: u8 = 3;
    /// The task answered the caller without writing.
    const ANSWERED: u8 = 4;

    /// The task takes the reply before its step. `false`: the caller gave up.
    pub(super) fn take(&self) -> bool {
        self.0
            .compare_exchange(Self::OPEN, Self::TASK, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    /// The caller gives up. `false`: the task holds the reply.
    pub(super) fn give_up(&self) -> bool {
        self.0
            .compare_exchange(
                Self::OPEN,
                Self::CALLER,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    pub(super) fn set_written(&self) {
        self.0.store(Self::WRITTEN, Ordering::Release);
    }

    pub(super) fn set_answered(&self) {
        self.0.store(Self::ANSWERED, Ordering::Release);
    }

    /// The task is inside its step: it ends without an await.
    pub(super) fn in_step(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::TASK
    }

    pub(super) fn written(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::WRITTEN
    }
}

pub(super) struct Slot {
    pub(super) incarnation: u64,
    pub(super) task: u64,
    pub(super) run: u64,
    pub(super) state: BrokerState,
    pub(super) cmd: mpsc::Sender<Cmd>,
    pub(super) abort: Option<AbortHandle>,
    /// Wakes a task parked on a reason a retry cures or waits for.
    pub(super) retry: Arc<Notify>,
}

struct Sub {
    tx: mpsc::Sender<ApprovalEvent>,
}

#[derive(Default)]
struct State {
    slots: HashMap<HostId, Slot>,
    pending: BTreeMap<ApprovalId, (HostId, Approval, u128)>,
    arrivals: u128,
    subs: Vec<Sub>,
    changed: tokio::sync::watch::Sender<()>,
    run_changes: tokio::sync::watch::Sender<()>,
}

#[derive(Default)]
pub(super) struct Hub {
    state: Mutex<State>,
}

/// What a request to start a host's broker comes to, from the entry there is
/// and the link incarnation asked for. Pure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Start {
    /// An entry of a later incarnation exists: the caller read the link before
    /// the host was removed and restored, and changes nothing.
    Stale,
    /// A live task of this incarnation holds the host's one channel.
    Running,
    /// There is none, or one of an earlier incarnation or one that ended.
    Make,
}

/// `existing` is the incarnation of the entry and whether its task still runs
/// (or has not started yet). O(1).
pub(super) const fn decide_start(existing: Option<(u64, bool)>, incarnation: u64) -> Start {
    match existing {
        Some((have, _)) if have > incarnation => Start::Stale,
        Some((have, true)) if have == incarnation => Start::Running,
        _ => Start::Make,
    }
}

/// A task that was reserved and is to be spawned.
pub(super) struct Reserved {
    pub(super) commands: mpsc::Receiver<Cmd>,
    pub(super) retry: Arc<Notify>,
    /// The task a request replaced, to be aborted outside the lock.
    pub(super) replaced: Option<AbortHandle>,
}

/// A slot that was removed, with its task when it had one yet.
pub(super) struct Removed {
    pub(super) abort: Option<AbortHandle>,
}

pub(super) enum Reservation {
    Stale,
    Running,
    TooMany,
    Made(Reserved),
}

impl Hub {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reserves the slot of `host` for a task. Decided and made under one
    /// lock; the task is spawned by the caller after it. An entry this
    /// replaces has its approvals withdrawn here, under the lock, before the
    /// new entry can deliver any.
    pub(super) fn reserve(&self, host: &HostId, incarnation: u64, task: u64) -> Reservation {
        let mut state = self.lock();
        let existing = state.slots.get(host).map(|slot| {
            (
                slot.incarnation,
                slot.abort.as_ref().is_none_or(|abort| !abort.is_finished()),
            )
        });
        match decide_start(existing, incarnation) {
            Start::Stale => return Reservation::Stale,
            Start::Running => return Reservation::Running,
            Start::Make => {}
        }
        if existing.is_none() && state.slots.len() >= MAX_HOSTS {
            return Reservation::TooMany;
        }
        let replaced = state.slots.remove(host).and_then(|slot| slot.abort);
        withdraw_host(&mut state, host, Why::GuardLinkLost);
        let (cmd, commands) = mpsc::channel(COMMANDS);
        let retry = Arc::new(Notify::new());
        state.slots.insert(
            host.clone(),
            Slot {
                incarnation,
                task,
                run: 0,
                state: BrokerState::Starting,
                cmd,
                abort: None,
                retry: Arc::clone(&retry),
            },
        );
        Reservation::Made(Reserved {
            commands,
            retry,
            replaced,
        })
    }

    /// Keeps the abort handle of the spawned task, if its reservation is
    /// still the slot's. `false`: it was replaced meanwhile, and the caller
    /// aborts the task.
    pub(super) fn attach(&self, host: &HostId, task: u64, abort: AbortHandle) -> bool {
        let mut state = self.lock();
        match state.slots.get_mut(host) {
            Some(slot) if slot.task == task => {
                slot.abort = Some(abort);
                true
            }
            _ => false,
        }
    }

    /// Records the channel run and state of `task`, unless `task` is no longer
    /// the host's.
    pub(super) fn set_state(&self, host: &HostId, task: u64, run: u64, state: BrokerState) {
        let mut guard = self.lock();
        if let Some(slot) = guard.slots.get_mut(host)
            && slot.task == task
        {
            slot.run = run;
            slot.state = state;
        }
    }

    /// Delivers an approval of `run`, unless the task or the run is not the
    /// slot's any more: what a replaced producer made is dropped here, under
    /// the lock, before it can reach a view.
    pub(super) fn deliver(&self, host: &HostId, task: u64, approval: Approval) {
        let mut state = self.lock();
        let current = state
            .slots
            .get(host)
            .is_some_and(|slot| slot.task == task && slot.run == approval.id.run);
        if !current {
            return;
        }
        state.arrivals += 1;
        let arrival = state.arrivals;
        state
            .pending
            .insert(approval.id, (host.clone(), approval.clone(), arrival));
        broadcast(
            &mut state,
            &ApprovalEvent::Request {
                host: host.clone(),
                approval,
            },
        );
    }

    /// An approval ended. Dropped like [`Self::deliver`] when `task` is not the host's.
    pub(super) fn withdraw(&self, host: &HostId, task: u64, id: ApprovalId, why: Why) {
        let mut state = self.lock();
        let current = state
            .slots
            .get(host)
            .is_some_and(|slot| slot.task == task && slot.run == id.run);
        if !current || state.pending.remove(&id).is_none() {
            return;
        }
        broadcast(
            &mut state,
            &ApprovalEvent::Withdrawn {
                host: host.clone(),
                id,
                why,
            },
        );
    }

    /// The channel of `task` ended: its approvals are withdrawn and its run
    /// is no longer the slot's, so no reply of that run finds a call.
    pub(super) fn run_ended(&self, host: &HostId, task: u64) {
        let mut state = self.lock();
        if state.slots.get(host).is_none_or(|slot| slot.task != task) {
            return;
        }
        withdraw_host(&mut state, host, Why::GuardLinkLost);
        if let Some(slot) = state.slots.get_mut(host) {
            slot.run = 0;
        }
    }

    /// The end of `task`: removes its slot if the slot is still its own, and
    /// withdraws what it delivered. Synchronous and idempotent: it is the drop
    /// guard of the task, so it runs the same when the task ended, was
    /// aborted or never started.
    pub(super) fn end_task(&self, host: &HostId, task: u64) {
        let mut state = self.lock();
        if state.slots.get(host).is_none_or(|slot| slot.task != task) {
            return;
        }
        state.slots.remove(host);
        withdraw_host(&mut state, host, Why::GuardLinkLost);
    }

    /// Removes the slot of `host` when `incarnation` is not older than its
    /// own (a caller that read an older link than the one registered changes
    /// nothing). `None` incarnation removes whatever is there: the host was
    /// deleted. Returns what was removed.
    pub(super) fn remove(&self, host: &HostId, incarnation: Option<u64>) -> Option<Removed> {
        let mut state = self.lock();
        if let Some(incarnation) = incarnation
            && state
                .slots
                .get(host)
                .is_none_or(|slot| slot.incarnation > incarnation)
        {
            return None;
        }
        let slot = state.slots.remove(host)?;
        withdraw_host(&mut state, host, Why::GuardLinkLost);
        Some(Removed { abort: slot.abort })
    }

    /// The sender of `host`'s commands and the notify of its parked task, if
    /// a slot is in `run` (0 matches any run).
    pub(super) fn route(&self, host: &HostId, run: u64) -> Option<mpsc::Sender<Cmd>> {
        let state = self.lock();
        let slot = state.slots.get(host)?;
        (run == 0 || slot.run == run).then(|| slot.cmd.clone())
    }

    pub(super) fn is_current(&self, host: &HostId, task: u64, run: u64) -> bool {
        self.lock()
            .slots
            .get(host)
            .is_some_and(|slot| slot.task == task && slot.run == run)
    }

    pub(super) fn retry_handle(&self, host: &HostId) -> Option<Arc<Notify>> {
        self.lock()
            .slots
            .get(host)
            .map(|slot| Arc::clone(&slot.retry))
    }

    pub(super) fn hosts(&self) -> Vec<HostId> {
        self.lock().slots.keys().cloned().collect()
    }

    pub(super) fn state_of(&self, host: &HostId) -> Option<BrokerState> {
        self.lock().slots.get(host).map(|slot| slot.state.clone())
    }

    pub(super) fn incarnation_of(&self, host: &HostId) -> Option<u64> {
        self.lock().slots.get(host).map(|slot| slot.incarnation)
    }

    pub(super) fn live_run(&self, host: &HostId, incarnation: u64, run: u64) -> bool {
        self.lock().slots.get(host).is_some_and(|slot| {
            slot.incarnation == incarnation
                && slot.run == run
                && matches!(&slot.state, BrokerState::Live(info) if info.run == run)
        })
    }

    pub(super) fn run_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.lock().run_changes.subscribe()
    }

    /// The pending approvals and a stream of every later event, made under one
    /// lock so none is delivered twice or missed.
    pub(super) fn permission_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.lock().changed.subscribe()
    }

    pub(super) fn permission_agents(&self) -> HashSet<(HostRef, LaunchToken)> {
        self.lock()
            .pending
            .values()
            .filter_map(|(host, call, _)| {
                LaunchToken::parse(call.agent.as_str())
                    .ok()
                    .map(|token| (HostRef::Saved(host.clone()), token))
            })
            .collect()
    }

    pub(super) fn subscribe(&self) -> ApprovalStream {
        let mut state = self.lock();
        state.subs.retain(|sub| !sub.tx.is_closed());
        // A view that reloads leaves its old subscription behind, and nothing
        // on this side learns it is gone until the next event. At the limit the
        // oldest goes, so the newest viewer is always the one served.
        while state.subs.len() >= MAX_SUBSCRIBERS {
            state.subs.remove(0);
        }
        let (tx, rx) = mpsc::channel(SUBSCRIBER_QUEUE);
        let mut pending: Vec<_> = state.pending.values().collect();
        pending.sort_unstable_by_key(|(_, _, arrival)| *arrival);
        let first = pending
            .into_iter()
            .map(|(host, approval, _)| ApprovalEvent::Request {
                host: host.clone(),
                approval: approval.clone(),
            })
            .collect();
        state.subs.push(Sub { tx });
        ApprovalStream { first, rx }
    }

    #[cfg(test)]
    pub(super) fn pending_count(&self) -> usize {
        self.lock().pending.len()
    }

    #[cfg(test)]
    pub(super) fn subscriber_count(&self) -> usize {
        self.lock().subs.len()
    }

    #[cfg(test)]
    pub(super) fn slot_count(&self) -> usize {
        self.lock().slots.len()
    }
}

/// Withdraws every pending approval of `host`.
fn withdraw_host(state: &mut State, host: &HostId, why: Why) {
    // A replaced or closed broker also invalidates acknowledged registrations
    // when the host had no pending approvals to withdraw.
    state.run_changes.send_replace(());
    let ids: Vec<ApprovalId> = state
        .pending
        .iter()
        .filter(|(_, (owner, _, _))| owner == host)
        .map(|(id, _)| *id)
        .collect();
    for id in ids {
        state.pending.remove(&id);
        broadcast(
            state,
            &ApprovalEvent::Withdrawn {
                host: host.clone(),
                id,
                why,
            },
        );
    }
}

/// Sends `event` to every subscriber without waiting. A subscriber whose
/// queue is full or that is gone is dropped: it subscribes again and reads
/// the pending approvals from the start.
fn broadcast(state: &mut State, event: &ApprovalEvent) {
    state.changed.send_replace(());
    state
        .subs
        .retain(|sub| sub.tx.try_send(event.clone()).is_ok());
}

/// The drop guard of a host task: ends its slot, identity-checked.
pub(super) struct TaskEnd {
    pub(super) hub: Weak<Hub>,
    pub(super) host: HostId,
    pub(super) task: u64,
}

impl Drop for TaskEnd {
    fn drop(&mut self) {
        if let Some(hub) = self.hub.upgrade() {
            hub.end_task(&self.host, self.task);
        }
    }
}
