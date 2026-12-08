// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashSet;

use super::*;

fn machine(n: usize) -> (Machine, Vec<u64>) {
    let mut m = Machine::new();
    let ids = (0..n).map(|_| m.add().unwrap()).collect();
    (m, ids)
}

/// Acknowledges every finished item, as a view that handled them all.
fn ack_all(m: &mut Machine) {
    let acks: Vec<(u64, u64)> = m.list().iter().map(|s| (s.id, s.revision)).collect();
    m.acknowledge(&acks);
}

fn none() -> HashSet<u64> {
    HashSet::new()
}

fn status(m: &Machine, id: u64) -> TransferStatus {
    m.snapshot(id).unwrap().status
}

/// Starts what the limit allows and returns it.
fn fill(m: &mut Machine, limit: usize) -> Vec<u64> {
    std::iter::from_fn(|| m.start_next(limit)).collect()
}

#[test]
fn a_conflict_releases_its_worker_but_survives_history_and_needs_a_choice() {
    let (mut m, ids) = machine(2);
    let [first, second] = ids[..] else {
        unreachable!()
    };
    assert_eq!(m.start_next(1), Some(first));
    assert_eq!(
        m.finish(first, Outcome::Conflict("Name taken".into())),
        Ok(TransferStatus::Conflict)
    );
    assert_eq!(m.start_next(1), Some(second));
    assert!(m.retry(first).is_err());
    assert!(m.resume(first).is_err());
    assert_eq!(m.clear_history_except(&none()), Vec::<u64>::new());
    assert_eq!(status(&m, first), TransferStatus::Conflict);
    m.skip_conflict(first).unwrap();
    assert_eq!(status(&m, first), TransferStatus::Skipped);
    m.finish(second, Outcome::Conflict("Name taken".into()))
        .unwrap();
    m.resolve_conflict(second).unwrap();
    assert_eq!(m.start_next(1), Some(second));
}

#[test]
fn five_jobs_at_limit_two_run_two_at_a_time_in_order() {
    let (mut m, ids) = machine(5);
    let mut started = fill(&mut m, 2);
    assert_eq!(started, ids[..2]);
    assert_eq!(m.running(), 2);
    let mut most = 2;
    for done in 0..5 {
        // Whichever ends first frees one slot, and the next in line takes it.
        let id = started.remove(0);
        m.finish(id, Outcome::Done).unwrap();
        assert_eq!(status(&m, id), TransferStatus::Completed);
        started.extend(fill(&mut m, 2));
        most = most.max(m.running());
        assert!(m.running() <= 2, "after {done} finished");
    }
    assert_eq!(most, 2);
    assert_eq!(m.running(), 0);
    assert!(
        m.list()
            .iter()
            .all(|s| s.status == TransferStatus::Completed)
    );
}

#[test]
fn a_raised_limit_promotes_at_once_and_a_lowered_one_stops_nothing() {
    let (mut m, ids) = machine(6);
    assert_eq!(fill(&mut m, 2).len(), 2);
    assert_eq!(fill(&mut m, 5).len(), 3, "raising it starts three more");
    assert_eq!(m.running(), 5);
    assert!(m.start_next(1).is_none(), "lowered: none starts");
    for id in &ids[..4] {
        m.finish(*id, Outcome::Done).unwrap();
    }
    assert_eq!(m.running(), 1);
    assert!(m.start_next(1).is_none(), "one still runs at limit one");
    m.finish(ids[4], Outcome::Done).unwrap();
    assert_eq!(m.start_next(1), Some(ids[5]));
}

#[test]
fn pause_keeps_the_place_of_a_queued_item() {
    let (mut m, ids) = machine(3);
    assert_eq!(m.pause(ids[1]).unwrap(), Effect::None);
    assert_eq!(status(&m, ids[1]), TransferStatus::Paused);
    assert_eq!(m.queued(), vec![ids[0], ids[2]]);
    m.resume(ids[1]).unwrap();
    assert_eq!(m.queued(), ids);
}

#[test]
fn a_paused_item_that_ran_goes_back_before_later_ones() {
    let (mut m, ids) = machine(3);
    assert_eq!(m.start_next(1), Some(ids[0]));
    assert_eq!(m.pause(ids[0]).unwrap(), Effect::Signal);
    // Still Transferring and holding its slot until the worker ends.
    assert_eq!(status(&m, ids[0]), TransferStatus::Transferring);
    assert!(m.snapshot(ids[0]).unwrap().stopping);
    assert!(m.start_next(1).is_none());
    assert_eq!(
        m.finish(ids[0], Outcome::Stopped).unwrap(),
        TransferStatus::Paused
    );
    assert_eq!(m.running(), 0);
    m.resume(ids[0]).unwrap();
    assert_eq!(m.queued(), ids);
    assert_eq!(m.start_next(1), Some(ids[0]));
}

#[test]
fn a_resume_of_a_paused_item_still_in_the_fifo_does_not_duplicate_it() {
    let (mut m, ids) = machine(2);
    m.pause(ids[0]).unwrap();
    m.resume(ids[0]).unwrap();
    m.pause(ids[0]).unwrap();
    m.resume(ids[0]).unwrap();
    assert_eq!(m.queued(), ids);
    assert_eq!(fill(&mut m, 8), ids);
}

#[test]
fn cancel_of_a_queued_paused_or_failed_item_discards_its_part_files() {
    let (mut m, ids) = machine(3);
    m.pause(ids[1]).unwrap();
    m.fail_queued(ids[2], "login refused").unwrap();
    for id in &ids[..3] {
        assert_eq!(m.cancel(*id).unwrap(), Effect::Discard);
        assert_eq!(status(&m, *id), TransferStatus::Cancelled);
    }
    assert!(m.start_next(8).is_none(), "cancelled items never start");
    assert_eq!(m.live(), 0);
}

#[test]
fn cancel_of_a_running_item_signals_and_ends_cancelled() {
    let (mut m, ids) = machine(1);
    m.start_next(1).unwrap();
    assert_eq!(m.cancel(ids[0]).unwrap(), Effect::Signal);
    assert_eq!(m.cancel(ids[0]).unwrap(), Effect::None, "asked once");
    assert_eq!(m.pause(ids[0]).unwrap(), Effect::None, "a cancel wins");
    assert_eq!(
        m.finish(ids[0], Outcome::Stopped).unwrap(),
        TransferStatus::Cancelled
    );
}

#[test]
fn a_cancel_replaces_a_pause_in_flight() {
    let (mut m, ids) = machine(1);
    m.start_next(1).unwrap();
    m.pause(ids[0]).unwrap();
    assert_eq!(m.cancel(ids[0]).unwrap(), Effect::None);
    assert_eq!(
        m.finish(ids[0], Outcome::Stopped).unwrap(),
        TransferStatus::Cancelled
    );
}

#[test]
fn bytes_that_all_arrived_make_it_completed_whatever_stop_was_asked() {
    let (mut m, ids) = machine(1);
    m.start_next(1).unwrap();
    m.cancel(ids[0]).unwrap();
    assert_eq!(
        m.finish(ids[0], Outcome::Done).unwrap(),
        TransferStatus::Completed
    );
}

#[test]
fn an_error_is_failed_with_its_cause_and_never_completed() {
    let (mut m, ids) = machine(1);
    m.start_next(1).unwrap();
    let status = m
        .finish(ids[0], Outcome::Failed("the connection closed".into()))
        .unwrap();
    assert_eq!(status, TransferStatus::Failed);
    let shown = m.snapshot(ids[0]).unwrap();
    assert_eq!(shown.cause.as_deref(), Some("the connection closed"));
    // An error after a pause was asked is still a failure.
    let (mut m, ids) = machine(1);
    m.start_next(1).unwrap();
    m.pause(ids[0]).unwrap();
    let status = m.finish(ids[0], Outcome::Failed("closed".into())).unwrap();
    assert_eq!(status, TransferStatus::Failed);
}

#[test]
fn a_stop_nobody_asked_for_is_a_failure() {
    let (mut m, ids) = machine(1);
    m.start_next(1).unwrap();
    assert_eq!(
        m.finish(ids[0], Outcome::Stopped).unwrap(),
        TransferStatus::Failed
    );
}

#[test]
fn retry_puts_a_failed_item_back_at_its_place() {
    let (mut m, ids) = machine(3);
    assert_eq!(m.start_next(1), Some(ids[0]));
    m.finish(ids[0], Outcome::Failed("x".into())).unwrap();
    m.retry(ids[0]).unwrap();
    assert_eq!(m.snapshot(ids[0]).unwrap().cause, None);
    assert_eq!(m.queued(), ids);
    assert_eq!(m.live(), 3);
    // It leaves the history it was in.
    assert_eq!(m.clear_history(), Vec::<u64>::new());
}

#[test]
fn moves_the_table_does_not_list_are_refused() {
    let (mut m, ids) = machine(2);
    let id = ids[0];
    assert!(matches!(
        m.resume(id),
        Err(TransitionError::Illegal {
            from: TransferStatus::Queued,
            ..
        })
    ));
    assert!(m.retry(id).is_err());
    assert!(m.finish(id, Outcome::Done).is_err(), "not running");
    m.start_next(1).unwrap();
    assert!(m.fail_queued(id, "x").is_err());
    m.finish(id, Outcome::Done).unwrap();
    for result in [m.pause(id), m.cancel(id)] {
        assert!(result.is_err(), "{result:?}");
    }
    assert!(m.resume(id).is_err());
    assert_eq!(m.pause(99), Err(TransitionError::Unknown));
}

#[test]
fn the_queue_is_bounded() {
    let mut m = Machine::new();
    for _ in 0..MAX_LIVE {
        m.add().unwrap();
    }
    assert_eq!(m.add(), Err(TransitionError::Full));
    // History does not count.
    let id = m.start_next(1).unwrap();
    m.finish(id, Outcome::Done).unwrap();
    assert!(m.add().is_ok());
}

#[test]
fn clearing_history_drops_finished_rows_and_keeps_live_ones() {
    let (mut m, ids) = machine(5);
    m.start_next(2).unwrap();
    m.start_next(2).unwrap();
    m.finish(ids[0], Outcome::Done).unwrap();
    m.finish(ids[1], Outcome::Failed("x".into())).unwrap();
    m.cancel(ids[2]).unwrap();
    m.pause(ids[3]).unwrap();
    let mut gone = m.clear_history();
    gone.sort_unstable();
    assert_eq!(gone, ids[..3]);
    let left: Vec<_> = m.list().iter().map(|s| s.id).collect();
    assert_eq!(left, ids[3..]);
    assert_eq!(m.live(), 2);
}

#[test]
fn history_keeps_the_newest_finished_items() {
    let (mut m, ids) = machine(5);
    for id in &ids {
        assert_eq!(m.start_next(1), Some(*id));
        m.finish(*id, Outcome::Done).unwrap();
    }
    ack_all(&mut m);
    assert_eq!(m.prune_history(2, &none()), ids[..3]);
    assert_eq!(m.list().len(), 2);
    assert_eq!(m.prune_history(2, &none()), Vec::<u64>::new());
    assert_eq!(m.prune_history(0, &none()).len(), 2);
}

#[test]
fn a_finished_item_is_kept_until_a_reader_has_been_given_it() {
    let (mut m, ids) = machine(3);
    for id in &ids {
        assert_eq!(m.start_next(1), Some(*id));
        m.finish(*id, Outcome::Done).unwrap();
    }
    // With nothing kept, unread outcomes still stay.
    assert_eq!(m.prune_history(0, &none()), Vec::<u64>::new());
    assert_eq!(m.list().len(), 3);
    ack_all(&mut m);
    assert_eq!(m.prune_history(0, &none()), ids);
    assert_eq!(m.list(), Vec::new());
}

#[test]
fn an_acknowledgement_for_a_stale_or_unfinished_id_is_ignored_and_repeats_are_harmless() {
    let (mut m, ids) = machine(2);
    assert_eq!(m.start_next(1), Some(ids[0]));
    m.finish(ids[0], Outcome::Done).unwrap();
    // An unknown id, a queued one and the finished one, twice.
    let rev = |m: &Machine, id: u64| m.snapshot(id).unwrap().revision;
    let (r0, r1) = (rev(&m, ids[0]), rev(&m, ids[1]));
    m.acknowledge(&[(999, 1), (ids[1], r1), (ids[0], r0), (ids[0], r0)]);
    m.acknowledge(&[(ids[0], r0)]);
    assert_eq!(m.prune_history(0, &none()), vec![ids[0]]);
    // The queued item is untouched, and an id that was pruned is ignored.
    m.acknowledge(&[(ids[0], r0), (ids[1], r1)]);
    assert_eq!(m.list().len(), 1);
    assert_eq!(m.start_next(1), Some(ids[1]));
    m.finish(ids[1], Outcome::Done).unwrap();
    assert_eq!(
        m.prune_history(0, &none()),
        Vec::<u64>::new(),
        "its outcome is unread"
    );
}

#[test]
fn an_acknowledgement_for_an_older_revision_does_nothing() {
    let (mut m, ids) = machine(1);
    assert_eq!(m.start_next(1), Some(ids[0]));
    m.finish(ids[0], Outcome::Done).unwrap();
    let given = m.snapshot(ids[0]).unwrap().revision;
    // Something about the row changed after it was given: a cleanup ended.
    m.touch(ids[0]);
    let now = m.snapshot(ids[0]).unwrap().revision;
    assert_ne!(given, now);
    m.acknowledge(&[(ids[0], given)]);
    assert_eq!(
        m.prune_history(0, &none()),
        Vec::<u64>::new(),
        "the stale ack did nothing"
    );
    m.acknowledge(&[(ids[0], now)]);
    assert_eq!(m.prune_history(0, &none()), vec![ids[0]]);
}

#[test]
fn every_change_of_state_moves_the_revision_on() {
    let (mut m, ids) = machine(1);
    let rev = |m: &Machine| m.snapshot(ids[0]).unwrap().revision;
    let mut seen = vec![rev(&m)];
    assert_eq!(m.start_next(1), Some(ids[0]));
    seen.push(rev(&m));
    m.finish(ids[0], Outcome::Failed("x".into())).unwrap();
    seen.push(rev(&m));
    m.retry(ids[0]).unwrap();
    seen.push(rev(&m));
    let mut sorted = seen.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), seen.len(), "{seen:?}");
}

#[test]
fn outcomes_nobody_acknowledges_are_bounded_too() {
    let mut m = Machine::new();
    let mut ids = Vec::new();
    for _ in 0..MAX_LIVE + 7 {
        let id = m.add().unwrap();
        assert_eq!(m.start_next(1), Some(id));
        m.finish(id, Outcome::Done).unwrap();
        m.prune_history(0, &none());
        ids.push(id);
    }
    assert_eq!(m.list().len(), MAX_LIVE);
    assert_eq!(m.list()[0].id, ids[7], "the oldest unread went first");
}

#[test]
fn a_failed_item_stays_whatever_the_history_keeps_until_retried_cancelled_or_cleared() {
    let (mut m, ids) = machine(4);
    for id in &ids[..3] {
        assert_eq!(m.start_next(1), Some(*id));
        m.finish(*id, Outcome::Failed("boom".into())).unwrap();
    }
    assert_eq!(m.start_next(1), Some(ids[3]));
    m.finish(ids[3], Outcome::Done).unwrap();
    ack_all(&mut m);
    assert_eq!(
        m.prune_history(0, &none()),
        vec![ids[3]],
        "only the completed one goes"
    );
    assert_eq!(m.list().len(), 3);
    // A retry puts one back in play, a cancel makes one an ordinary row.
    m.retry(ids[0]).unwrap();
    m.cancel(ids[1]).unwrap();
    assert!(
        m.prune_history(0, &none()).is_empty(),
        "the cancel is unread"
    );
    ack_all(&mut m);
    assert_eq!(m.prune_history(0, &none()), vec![ids[1]]);
    assert_eq!(
        m.clear_history(),
        vec![ids[2]],
        "clearing drops a failed row"
    );
}

#[test]
fn what_must_stay_is_bounded_and_the_oldest_goes_first() {
    let mut m = Machine::new();
    let mut ids = Vec::new();
    for _ in 0..MAX_LIVE + 5 {
        let id = m.add().unwrap();
        assert_eq!(m.start_next(1), Some(id));
        m.finish(id, Outcome::Failed("x".into())).unwrap();
        // Items fail one by one, as the queue would, so live stays small.
        m.prune_history(0, &none());
        ids.push(id);
    }
    assert_eq!(m.list().len(), MAX_LIVE);
    assert_eq!(m.list()[0].id, ids[5], "the five oldest went");
}

#[test]
fn a_held_item_stays_even_when_read() {
    let (mut m, ids) = machine(2);
    for id in &ids {
        assert_eq!(m.start_next(1), Some(*id));
        m.finish(*id, Outcome::Done).unwrap();
    }
    ack_all(&mut m);
    let held: HashSet<u64> = [ids[0]].into_iter().collect();
    assert_eq!(m.prune_history(0, &held), vec![ids[1]]);
    // Something changed about it since: it counts as unread again.
    m.touch(ids[0]);
    assert_eq!(m.prune_history(0, &none()), Vec::<u64>::new());
    ack_all(&mut m);
    assert_eq!(m.prune_history(0, &none()), vec![ids[0]]);
}

#[test]
fn history_survives_a_retry_that_finishes_again() {
    let (mut m, ids) = machine(2);
    m.start_next(1).unwrap();
    m.finish(ids[0], Outcome::Failed("x".into())).unwrap();
    m.retry(ids[0]).unwrap();
    assert_eq!(m.start_next(1), Some(ids[0]));
    m.finish(ids[0], Outcome::Done).unwrap();
    assert_eq!(m.start_next(1), Some(ids[1]));
    m.finish(ids[1], Outcome::Done).unwrap();
    ack_all(&mut m);
    // The stale record of the first failure does not count twice.
    assert_eq!(m.prune_history(2, &none()), Vec::<u64>::new());
    assert_eq!(m.prune_history(1, &none()), vec![ids[0]]);
}

#[test]
fn scheduling_touches_each_id_a_constant_number_of_times() {
    let mut m = Machine::new();
    let ids: Vec<u64> = (0..MAX_LIVE).map(|_| m.add().unwrap()).collect();
    // Every other item is paused and resumed: still one entry each.
    for id in ids.iter().step_by(2) {
        m.pause(*id).unwrap();
        m.resume(*id).unwrap();
    }
    assert_eq!(m.order.len(), MAX_LIVE);
    let mut started = 0;
    while let Some(id) = m.start_next(8) {
        m.finish(id, Outcome::Done).unwrap();
        started += 1;
    }
    assert_eq!(started, MAX_LIVE);
}

#[test]
fn cancelling_items_behind_a_long_transfer_does_not_grow_the_fifo_or_history() {
    let mut m = Machine::new();
    let running = m.add().unwrap();
    assert_eq!(m.start_next(1), Some(running));
    for _ in 0..6_000 {
        let id = m.add().unwrap();
        m.cancel(id).unwrap();
        ack_all(&mut m);
        m.prune_history(10, &none());
    }
    assert!(m.order.len() <= 2 * MAX_LIVE + 1, "{}", m.order.len());
    assert!(m.history.len() <= 4 * MAX_LIVE + 1, "{}", m.history.len());
    // A paused item whose id was compacted away goes back at its place.
    let (mut m, ids) = machine(3);
    assert_eq!(m.start_next(1), Some(ids[0]));
    m.pause(ids[1]).unwrap();
    for _ in 0..5_000 {
        let id = m.add().unwrap();
        m.cancel(id).unwrap();
    }
    assert!(!m.queued().contains(&ids[1]));
    m.resume(ids[1]).unwrap();
    assert_eq!(&m.queued()[..2], &[ids[1], ids[2]]);
}

fn feed(meter: &mut Meter, from_ms: u64, to_ms: u64, rate: u64, base: u64) {
    let mut t = from_ms;
    while t <= to_ms {
        meter.record(t, base + rate * (t - from_ms) / 1000);
        t += 250;
    }
}

#[test]
fn speed_and_time_left_are_absent_before_three_seconds_of_samples() {
    let mut meter = Meter::default();
    assert_eq!(meter.speed(), None);
    meter.record(0, 0);
    assert_eq!(meter.speed(), None, "one sample");
    feed(&mut meter, 0, 2_750, 1000, 0);
    assert_eq!(meter.speed(), None, "2.75 s");
    assert_eq!(meter.seconds_left(10_000), None);
    meter.record(3_000, 3_000);
    assert_eq!(meter.speed(), Some(1000), "3 s");
    assert_eq!(meter.seconds_left(10_000), Some(10));
    assert_eq!(meter.seconds_left(10_001), Some(11), "rounded up");
}

#[test]
fn speed_is_a_moving_average_over_five_seconds() {
    let mut meter = Meter::default();
    feed(&mut meter, 0, 5_000, 100, 0);
    assert_eq!(meter.speed(), Some(100));
    // From 5 s on the link is ten times faster. The window forgets the slow
    // start after 5 s more: at 7.5 s it still blends both.
    feed(&mut meter, 5_000, 7_500, 1000, 500);
    let blended = meter.speed().unwrap();
    assert!((100..1000).contains(&blended), "{blended}");
    feed(&mut meter, 7_500, 12_500, 1000, 3000);
    assert_eq!(meter.speed(), Some(1000));
}

#[test]
fn the_window_is_bounded_and_a_stall_has_no_speed() {
    let mut meter = Meter::default();
    for t in (0..60_000).step_by(10) {
        meter.record(t, t);
    }
    assert!(meter.samples.len() <= 51, "{}", meter.samples.len());
    // Nothing for 30 s, then one sample: the window holds only that one.
    meter.record(90_000, 90_000);
    assert_eq!(meter.speed(), None);
    meter.reset();
    assert_eq!(meter.speed(), None);
}

#[test]
fn a_stopped_transfer_has_zero_speed_and_no_time_left() {
    let mut meter = Meter::default();
    feed(&mut meter, 0, 4_000, 0, 500);
    assert_eq!(meter.speed(), Some(0));
    assert_eq!(meter.seconds_left(100), None);
}

#[test]
fn the_machine_reports_a_rate_only_while_transferring() {
    let (mut m, ids) = machine(1);
    m.sample(ids[0], 0, 0);
    assert_eq!(m.rate(ids[0], 100), (None, None), "queued");
    m.start_next(1).unwrap();
    for t in (0..=4_000).step_by(250) {
        m.sample(ids[0], t, t);
    }
    assert_eq!(m.rate(ids[0], 5_000), (Some(1000), Some(5)));
    m.finish(ids[0], Outcome::Done).unwrap();
    assert_eq!(m.rate(ids[0], 0), (None, None));
    // A new run starts with no samples.
    let (mut m, ids) = machine(1);
    m.start_next(1).unwrap();
    for t in (0..=4_000).step_by(250) {
        m.sample(ids[0], t, t);
    }
    m.pause(ids[0]).unwrap();
    m.finish(ids[0], Outcome::Stopped).unwrap();
    m.resume(ids[0]).unwrap();
    m.start_next(1).unwrap();
    assert_eq!(m.rate(ids[0], 100), (None, None));
}

fn setting(id: &str, value: Value) -> impl Fn(&str) -> Option<Value> {
    let id = id.to_owned();
    move |asked: &str| (asked == id).then(|| value.clone())
}

#[test]
fn the_reader_clamps_and_defaults() {
    let read = |id: &str, v: Value| Limits::from_settings(setting(id, v));
    assert_eq!(Limits::from_settings(|_| None), Limits::default());
    assert_eq!(Limits::default().concurrent, 3);
    assert_eq!(read("files.concurrent", Value::Int(5)).concurrent, 5);
    assert_eq!(read("files.concurrent", Value::Int(0)).concurrent, 1);
    assert_eq!(read("files.concurrent", Value::Int(-4)).concurrent, 1);
    assert_eq!(read("files.concurrent", Value::Int(99)).concurrent, 8);
    assert_eq!(
        read("files.concurrent", Value::Text("x".into())).concurrent,
        3
    );
    assert_eq!(
        read("files.concurrent", Value::Opaque("[1]".into())).concurrent,
        3
    );
    assert_eq!(read("files.historyKeep", Value::Int(0)).history_keep, 0);
    assert_eq!(read("files.historyKeep", Value::Int(500)).history_keep, 200);
    assert_eq!(
        read("files.historyKeep", Value::Bool(true)).history_keep,
        200
    );
}

#[test]
fn the_reader_agrees_with_the_registry_bounds() {
    use crate::settings::{Kind, Registry};
    let registry = Registry::builtin();
    let concurrent = registry.get("files.concurrent").unwrap();
    let keep = registry.get("files.historyKeep").unwrap();
    assert_eq!(concurrent.kind, Kind::Int { min: 1, max: 8 });
    assert_eq!(keep.kind, Kind::Int { min: 0, max: 200 });
    assert_eq!(
        concurrent.default.value(),
        Value::Int(i64::try_from(DEFAULT_CONCURRENT).unwrap())
    );
    assert_eq!(
        keep.default.value(),
        Value::Int(i64::try_from(DEFAULT_HISTORY).unwrap())
    );
}
