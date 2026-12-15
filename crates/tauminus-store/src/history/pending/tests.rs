// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn log(name: &str) -> PendingLog {
    let mut suffix = [0u8; 8];
    fill(&mut suffix).unwrap();
    let dir = std::env::temp_dir().join(format!("tauminus-pending-{name}-{suffix:02x?}"));
    PendingLog::new(dir.join("history.pending"))
}

fn entry(command: &str) -> HistoryEntry {
    HistoryEntry {
        host: Some("web".into()),
        project: None,
        session: None,
        label: "web".into(),
        at_ms: 42,
        command: command.into(),
        output: "secret output".into(),
        exit: Some(0),
        full_output: None,
    }
}

#[test]
fn sealed_entries_open_only_with_the_private_key() {
    let log = log("round");
    let keys = HistoryKeyPair::random().unwrap();
    assert!(log.append(&keys.public(), &entry("first")).unwrap());
    assert!(log.append(&keys.public(), &entry("second")).unwrap());
    let bytes = std::fs::read(log.path()).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    assert!(!text.contains("first") && !text.contains("secret output"));
    let read = log.read(&keys).unwrap();
    assert_eq!(read.unreadable, 0);
    assert_eq!(read.entries, [entry("first"), entry("second")]);
    assert_eq!(read.consumed, std::fs::metadata(log.path()).unwrap().len());
    // Another key opens nothing.
    let other = log.read(&HistoryKeyPair::random().unwrap()).unwrap();
    assert_eq!(other.entries.len(), 0);
    assert_eq!(other.unreadable, 2);
    log.clear(read.consumed).unwrap();
    assert_eq!(log.read(&keys).unwrap().entries.len(), 0);
    let _ = std::fs::remove_dir_all(log.path().parent().unwrap());
}

#[test]
fn a_frame_cut_short_or_changed_is_skipped() {
    let log = log("damage");
    let keys = HistoryKeyPair::random().unwrap();
    for n in 0..3 {
        log.append(&keys.public(), &entry(&format!("cmd{n}")))
            .unwrap();
    }
    let mut bytes = std::fs::read(log.path()).unwrap();
    // Flip a byte in the second frame's ciphertext.
    let first = 4 + u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    bytes[first + 4 + HEADER + 3] ^= 1;
    // And cut the last frame short, as a crash mid-append would.
    bytes.truncate(bytes.len() - 10);
    std::fs::write(log.path(), &bytes).unwrap();
    let read = log.read(&keys).unwrap();
    assert_eq!(read.entries, [entry("cmd0")]);
    assert_eq!(read.unreadable, 1);
    let _ = std::fs::remove_dir_all(log.path().parent().unwrap());
}

#[test]
fn the_public_key_follows_from_the_secret() {
    let keys = HistoryKeyPair::random().unwrap();
    let again = HistoryKeyPair::from_secret(keys.secret().clone());
    assert_eq!(keys.public(), again.public());
    assert!(!format!("{keys:?}").contains(&format!("{:?}", keys.secret().as_bytes())));
}

#[test]
fn a_low_order_public_key_is_refused() {
    let log = log("low");
    assert!(log.append(&[0u8; 32], &entry("x")).is_err());
}

#[test]
fn a_missing_file_is_empty() {
    let log = log("missing");
    let keys = HistoryKeyPair::random().unwrap();
    assert_eq!(log.read(&keys).unwrap().entries.len(), 0);
    log.clear(0).unwrap();
}

#[test]
fn appends_after_a_crash_mid_append_are_kept() {
    let log = log("torn");
    let keys = HistoryKeyPair::random().unwrap();
    for n in 0..3 {
        log.append(&keys.public(), &entry(&format!("a{n}")))
            .unwrap();
    }
    let len = std::fs::metadata(log.path()).unwrap().len();
    std::fs::OpenOptions::new()
        .write(true)
        .open(log.path())
        .unwrap()
        .set_len(len - 10)
        .unwrap();
    for n in 0..3 {
        log.append(&keys.public(), &entry(&format!("b{n}")))
            .unwrap();
    }
    let read = log.read(&keys).unwrap();
    let commands: Vec<_> = read.entries.iter().map(|e| e.command.as_str()).collect();
    // The torn frame is gone; nothing after it is.
    assert_eq!(commands, ["a0", "a1", "b0", "b1", "b2"]);
    assert_eq!(read.unreadable, 0);
    let _ = std::fs::remove_dir_all(log.path().parent().unwrap());
}

#[test]
fn clearing_keeps_what_was_appended_after_the_read() {
    let log = log("late");
    let keys = HistoryKeyPair::random().unwrap();
    log.append(&keys.public(), &entry("read")).unwrap();
    let read = log.read(&keys).unwrap();
    // Another window appends between the read and the clear.
    log.append(&keys.public(), &entry("late")).unwrap();
    log.clear(read.consumed).unwrap();
    let left = log.read(&keys).unwrap();
    assert_eq!(left.entries, [entry("late")]);
    let _ = std::fs::remove_dir_all(log.path().parent().unwrap());
}

#[test]
fn entries_sealed_to_the_previous_pair_open_too() {
    let log = log("previous");
    let old = HistoryKeyPair::random().unwrap();
    let new = HistoryKeyPair::random().unwrap();
    assert!(log.append(&old.public(), &entry("before")).unwrap());
    assert!(log.append(&new.public(), &entry("after")).unwrap());
    let mut imported = Vec::new();
    let unreadable = log
        .import(&[&new, &old], &mut |entries| {
            imported.extend(entries.iter().map(|e| e.command.clone()));
            Ok(())
        })
        .unwrap();
    assert_eq!(unreadable, 0);
    assert_eq!(imported, ["before", "after"]);
    let _ = std::fs::remove_dir_all(log.path().parent().unwrap());
}

#[test]
fn a_damaged_length_sets_the_file_aside_and_loses_nothing() {
    let log = log("damaged");
    let keys = HistoryKeyPair::random().unwrap();
    for n in 0..3 {
        assert!(
            log.append(&keys.public(), &entry(&format!("cmd{n}")))
                .unwrap()
        );
    }
    // The second frame's length, made impossible.
    let mut bytes = std::fs::read(log.path()).unwrap();
    let first = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    bytes[4 + first..8 + first].copy_from_slice(&u32::MAX.to_le_bytes());
    std::fs::write(log.path(), &bytes).unwrap();
    // Another process appends: the damaged file is kept whole, aside.
    *log.checked() = None;
    assert!(log.append(&keys.public(), &entry("cmd3")).unwrap());
    let dir = log.path().parent().unwrap();
    let aside: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter(|p| p.to_string_lossy().ends_with(".damaged"))
        .collect();
    assert_eq!(aside.len(), 1);
    assert_eq!(std::fs::read(&aside[0]).unwrap(), bytes);
    // The whole frame before the damage stays, and the new one follows.
    let read = log.read(&keys).unwrap();
    let commands: Vec<_> = read.entries.iter().map(|e| e.command.as_str()).collect();
    assert_eq!(commands, ["cmd0", "cmd3"]);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_full_output_goes_through_the_pending_file() {
    let log = log("full");
    let keys = HistoryKeyPair::random().unwrap();
    let mut kept = entry("kept");
    kept.full_output = Some(FullOutput {
        id: OutputId::from_random([9; 16]),
        bytes: 1234,
        cut: true,
    });
    assert!(log.append(&keys.public(), &kept).unwrap());
    assert!(log.append(&keys.public(), &entry("plain")).unwrap());
    assert_eq!(log.read(&keys).unwrap().entries, [kept, entry("plain")]);
}

#[test]
fn records_from_before_full_output_still_read() {
    // As written before the field existed: no fullOutput key at all.
    let old = br#"{"host":"web","project":null,"session":null,"label":"web","atMs":42,"command":"ls","output":"secret output","exit":0}"#;
    let record: EntryRecord = serde_json::from_slice(old).unwrap();
    assert!(record.full_output.is_none());
    // And a record with no full output is written the same way.
    let plain = EntryRecord {
        full_output: None,
        ..serde_json::from_slice(old).unwrap()
    };
    assert_eq!(serde_json::to_vec(&plain).unwrap(), old);
}

#[test]
fn a_full_output_that_is_not_an_id_is_dropped() {
    for id in ["../../etc/passwd", "ABCDEF0123456789ABCDEF0123456789", ""] {
        let record = FullRecord {
            id: id.into(),
            bytes: 1,
            cut: false,
        };
        assert!(record.read().is_none(), "{id}");
    }
}
