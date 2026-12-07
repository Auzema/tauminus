// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::time::Duration;

use super::*;
use crate::testdir::TestDir;

const AGENT: &str = "0123456789abcdef0123456789abcdef";

fn soon() -> Instant {
    Instant::now() + Duration::from_secs(1)
}

fn spool(dir: &TestDir) -> Spool {
    Spool::new(&dir.path().join("spool/0011-aabb.jsonl")).unwrap()
}

fn agent() -> Key {
    Key::new(AGENT).unwrap()
}

/// Writes `count` records of `epoch` numbered from `first`, and a counter.
fn seed(spool: &Spool, epoch: &Key, first: u64, count: u64, counter: &Counter) {
    sys::create_private_dir(spool.folder()).unwrap();
    let mut bytes = Vec::new();
    for n in first..first + count {
        let record = Record {
            e: epoch.clone(),
            n,
            q: None,
            s: None,
            a: None,
            t: 1,
            r: "no-broker".to_owned(),
            d: None,
        };
        bytes.extend(serde_json::to_vec(&record).unwrap());
        bytes.push(b'\n');
    }
    fs::write(spool.data(), bytes).unwrap();
    fs::write(&spool.counter, serde_json::to_vec(counter).unwrap()).unwrap();
}

#[test]
fn an_allow_receipt_survives_restart_and_trim_until_acknowledged() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    let agent = agent();
    let request = Key::new("0123456789abcdef0000000000000000").unwrap();
    spool
        .allow_received(&agent, None, &request, soon())
        .unwrap();
    let raw = fs::read_to_string(spool.data()).unwrap();
    let receipt: Record = serde_json::from_str(raw.trim_end()).unwrap();
    assert!(receipt.valid());
    assert_eq!(receipt.q.as_ref(), Some(&request));
    assert!(receipt.d.is_none());
    let mut counter = spool.read_counter().unwrap();
    counter.next = u64::try_from(MAX_RECORDS + 1).unwrap();
    seed(&spool, &counter.epoch, 1, counter.next - 1, &counter);
    let all = fs::read_to_string(spool.data()).unwrap();
    fs::write(
        spool.data(),
        format!("{raw}{}", all.split_once('\n').unwrap().1),
    )
    .unwrap();
    let reopened = Spool::new(spool.data()).unwrap();
    assert!(
        reopened
            .allow_received(&agent, None, &request, soon())
            .is_err()
    );
    let batch = reopened.drain(soon()).unwrap();
    assert_eq!(batch.records[0], receipt);
    assert_eq!(
        reopened.acknowledge(&batch.epoch, batch.upto, soon()),
        Some(true)
    );
    assert!(
        reopened
            .drain(soon())
            .unwrap()
            .records
            .iter()
            .all(|r| r.q.as_ref() != Some(&request))
    );
}

#[test]
fn a_partial_previous_append_cannot_swallow_a_positive_receipt() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    spool
        .append(None, None, None, Reason::NoBroker, None, soon())
        .unwrap();
    sys::open_private(spool.data(), true)
        .unwrap()
        .write_all(b"{\"e\":")
        .unwrap();
    spool
        .allow_received(&agent(), None, &agent(), soon())
        .unwrap();
    let rows = spool.drain(soon()).unwrap().records;
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].r, ALLOW_RECEIVED);
    assert_eq!(rows[1].q, Some(agent()));
}

#[test]
fn names_must_be_absolute_hex_stems() {
    assert!(Spool::new(Path::new("/s/ab-01.jsonl")).is_some());
    for bad in [
        "s/ab.jsonl",
        "/s/AB.jsonl",
        "/s/.jsonl",
        "/s/ab.json",
        "/s/a_b.jsonl",
    ] {
        assert!(Spool::new(Path::new(bad)).is_none(), "{bad}");
    }
}

#[test]
fn full_attribution_fits_the_spool_file_and_wire_limits() {
    let record = Record {
        e: agent(),
        n: MAX_NUMBER,
        q: Some(agent()),
        s: Some(agent()),
        a: Some(agent()),
        t: MAX_NUMBER,
        r: String::new(),
        d: Some("f".repeat(64)),
    };
    let largest = crate::reason::ALL
        .iter()
        .map(|reason| {
            let mut record = record.clone();
            record.r = reason.id().to_owned();
            serde_json::to_vec(&record).unwrap().len() + 1
        })
        .max()
        .unwrap();
    assert!(largest <= 320);
    assert!(u64::try_from(largest * MAX_RECORDS).unwrap() <= MAX_FILE);
    let dir = TestDir::new();
    let spool = spool(&dir);
    let mut counter = Counter::fresh().unwrap();
    counter.next = MAX_NUMBER;
    let mut bytes = Vec::new();
    let first = MAX_NUMBER - u64::try_from(MAX_RECORDS).unwrap();
    for n in first..MAX_NUMBER {
        let row = Record {
            e: counter.epoch.clone(),
            n,
            r: Reason::PolicyUnavailable.id().into(),
            ..record.clone()
        };
        serde_json::to_writer(&mut bytes, &row).unwrap();
        bytes.push(b'\n');
    }
    assert!(bytes.len() > 1 << 20);
    sys::create_private_dir(spool.folder()).unwrap();
    fs::write(spool.data(), bytes).unwrap();
    spool.write_counter(&counter).unwrap();
    let batch = spool.drain(soon()).unwrap();
    assert_eq!(batch.records.len(), FRAME_RECORDS);
    assert_eq!(batch.records[0].n, first);
    let message = crate::wire::ToDesktop::Spooled {
        epoch: batch.epoch,
        records: batch.records,
        dropped: batch.dropped,
        upto: batch.upto,
    };
    assert!(crate::wire::encode(&message, crate::wire::DESKTOP_FRAME).is_some());
}

#[test]
fn a_record_keeps_the_digest_and_never_the_command() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    let command = "echo canary-7f3a9 secret";
    spool
        .append(
            Some(&agent()),
            Some(&agent()),
            Some(&agent()),
            Reason::NoBroker,
            Some(command),
            soon(),
        )
        .unwrap();
    let text = fs::read_to_string(spool.data()).unwrap();
    assert!(!text.contains("canary-7f3a9"), "{text}");
    assert!(text.contains(&digest(command)));
    assert_eq!(fs::metadata(spool.data()).unwrap().mode() & 0o777, 0o600);
    assert_eq!(fs::metadata(spool.folder()).unwrap().mode() & 0o777, 0o700);
    let batch = spool.drain(soon()).unwrap();
    assert_eq!(batch.records.len(), 1);
    let record = &batch.records[0];
    assert_eq!((record.n, record.r.as_str()), (1, "no-broker"));
    assert_eq!(record.a, Some(agent()));
    assert_eq!(record.s, Some(agent()));
    assert_eq!(record.q, Some(agent()));
    assert_eq!(batch.dropped, Some(0));
    assert_eq!(batch.upto, 1);
}

#[test]
fn acknowledged_records_go_and_the_rest_drain_next() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    for _ in 0..3 {
        spool
            .append(None, None, None, Reason::BadInput, None, soon())
            .unwrap();
    }
    let batch = spool.drain(soon()).unwrap();
    assert_eq!(batch.upto, 3);
    assert_eq!(spool.acknowledge(&batch.epoch, 2, soon()), Some(true));
    let next = spool.drain(soon()).unwrap();
    assert_eq!(next.records.iter().map(|r| r.n).collect::<Vec<_>>(), [3]);
    assert_eq!(spool.acknowledge(&next.epoch, 3, soon()), Some(false));
    assert!(spool.drain(soon()).is_none());
    // Numbers keep rising after a drain.
    spool
        .append(None, None, None, Reason::BadInput, None, soon())
        .unwrap();
    assert_eq!(spool.drain(soon()).unwrap().upto, 4);
}

#[test]
fn an_acknowledgement_past_next_does_not_hide_later_records() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    spool
        .append(None, None, None, Reason::BadInput, None, soon())
        .unwrap();
    let epoch = spool.drain(soon()).unwrap().epoch;
    assert_eq!(spool.acknowledge(&epoch, 1000, soon()), Some(false));
    spool
        .append(None, None, None, Reason::BadInput, None, soon())
        .unwrap();
    assert_eq!(spool.drain(soon()).unwrap().upto, 2);
}

#[test]
fn the_4097th_record_trims_to_2048_and_counts_the_drop() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    let epoch = agent();
    let counter = Counter {
        contents: None,
        epoch: epoch.clone(),
        next: 4097,
        low: 1,
        dropped: 0,
    };
    seed(&spool, &epoch, 1, 4096, &counter);
    spool
        .append(None, None, None, Reason::NoBroker, None, soon())
        .unwrap();
    let text = fs::read_to_string(spool.data()).unwrap();
    assert_eq!(text.lines().count(), KEEP_RECORDS + 1);
    let batch = spool.drain(soon()).unwrap();
    assert_eq!(batch.dropped, Some(2048));
    assert_eq!(batch.records.first().unwrap().n, 2049);
    assert_eq!(batch.records.len(), FRAME_RECORDS);
}

#[test]
fn four_thousand_records_do_not_trim() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    let epoch = agent();
    let counter = Counter {
        contents: None,
        epoch: epoch.clone(),
        next: 4096,
        low: 1,
        dropped: 0,
    };
    seed(&spool, &epoch, 1, 4095, &counter);
    spool
        .append(None, None, None, Reason::NoBroker, None, soon())
        .unwrap();
    let text = fs::read_to_string(spool.data()).unwrap();
    assert_eq!(text.lines().count(), MAX_RECORDS);
    assert_eq!(spool.drain(soon()).unwrap().dropped, Some(0));
}

#[test]
fn an_older_epoch_drains_first_without_a_drop_count() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    let old = Key::new("ffffffffffffffffffffffffffffffff").unwrap();
    let current = agent();
    let counter = Counter {
        contents: None,
        epoch: current.clone(),
        next: 1,
        low: 1,
        dropped: 0,
    };
    seed(&spool, &old, 5, 3, &counter);
    spool
        .append(None, None, None, Reason::NoBroker, None, soon())
        .unwrap();
    let batch = spool.drain(soon()).unwrap();
    assert_eq!(batch.epoch, old);
    assert_eq!(batch.dropped, None);
    assert_eq!(batch.upto, 7);
    assert_eq!(spool.acknowledge(&old, 7, soon()), Some(true));
    let batch = spool.drain(soon()).unwrap();
    assert_eq!((batch.epoch, batch.upto), (current, 1));
}

#[test]
fn bad_lines_are_skipped_and_dropped_on_acknowledge() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    spool
        .append(None, None, None, Reason::NoBroker, None, soon())
        .unwrap();
    let mut file = sys::open_private(spool.data(), true).unwrap();
    file.write_all(b"{\"e\":\"x\"}\nnot json\n\xff\xfe\n")
        .unwrap();
    spool
        .append(None, None, None, Reason::NoBroker, None, soon())
        .unwrap();
    let batch = spool.drain(soon()).unwrap();
    assert_eq!(batch.records.len(), 2);
    assert_eq!(
        spool.acknowledge(&batch.epoch, batch.upto, soon()),
        Some(false)
    );
    assert_eq!(fs::read(spool.data()).unwrap(), b"");
}

#[test]
fn an_oversized_data_file_is_reset() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    sys::create_private_dir(spool.folder()).unwrap();
    let file = sys::open_private(spool.data(), false).unwrap();
    file.set_len(MAX_FILE + 1).unwrap();
    spool
        .append(None, None, None, Reason::NoBroker, None, soon())
        .unwrap();
    assert!(fs::metadata(spool.data()).unwrap().len() < 256);
}

#[test]
fn a_held_lock_makes_writes_give_up_at_the_deadline() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    spool
        .append(None, None, None, Reason::NoBroker, None, soon())
        .unwrap();
    let held = spool.lock(soon()).unwrap();
    let start = Instant::now();
    let deadline = start + Duration::from_millis(150);
    assert!(
        spool
            .append(None, None, None, Reason::NoBroker, None, deadline)
            .is_err()
    );
    assert!(spool.drain(deadline).is_none());
    assert!(start.elapsed() >= Duration::from_millis(150));
    assert!(start.elapsed() < Duration::from_secs(1));
    drop(held);
    assert_eq!(spool.drain(soon()).unwrap().upto, 1);
}

#[test]
fn links_and_open_folders_are_refused() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    sys::create_private_dir(spool.folder()).unwrap();
    let target = dir.path().join("elsewhere");
    fs::write(&target, b"").unwrap();
    symlink(&target, spool.data()).unwrap();
    assert!(
        spool
            .append(None, None, None, Reason::NoBroker, None, soon())
            .is_err()
    );
    assert_eq!(fs::read(&target).unwrap(), b"");
    fs::remove_file(spool.data()).unwrap();
    fs::set_permissions(spool.folder(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        spool
            .append(None, None, None, Reason::NoBroker, None, soon())
            .is_err()
    );
}

#[test]
fn concurrent_appends_number_every_record_once() {
    let dir = TestDir::new();
    let spool = spool(&dir);
    let round = std::sync::Arc::new(std::sync::Barrier::new(8));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let spool = spool.clone();
            let round = std::sync::Arc::clone(&round);
            std::thread::spawn(move || {
                // Every writer contends in every round. A fast writer cannot
                // retake the lock for all 25 writes while another waits.
                (0..25)
                    .map(|_| {
                        round.wait();
                        spool.append(
                            None,
                            None,
                            None,
                            Reason::NoBroker,
                            None,
                            Instant::now() + Duration::from_secs(30),
                        )
                    })
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    for thread in threads {
        for result in thread.join().unwrap() {
            result.unwrap();
        }
    }
    let batch = spool.drain(soon()).unwrap();
    let numbers: Vec<u64> = batch.records.iter().map(|r| r.n).collect();
    assert_eq!(numbers, (1..=200).collect::<Vec<_>>());
}
