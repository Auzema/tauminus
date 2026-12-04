// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::os::unix::fs::PermissionsExt;

use super::*;
use crate::testdir::TestDir;

fn journal(dir: &TestDir) -> Journal {
    let journal = Journal::new(dir.path(), sys::euid());
    journal.prepare().unwrap();
    journal
}

fn mode(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().mode() & 0o777
}

#[test]
fn a_first_repair_creates_generation_one_with_mode_0600() {
    let dir = TestDir::new();
    let journal = journal(&dir);
    assert_eq!(mode(journal.folder()), 0o700);
    journal.repair(42).unwrap();
    assert_eq!(mode(&journal.current()), 0o600);
    assert_eq!(
        fs::read(journal.current()).unwrap(),
        b"{\"generation\":1,\"created_ms\":42}\n"
    );
    // A journal that exists is left as it is.
    journal.repair(99).unwrap();
    assert_eq!(
        journal.header_of(&journal.current()).unwrap(),
        Some(Header {
            generation: 1,
            created_ms: 42
        })
    );
}

#[test]
fn a_rotation_moves_the_file_aside_and_starts_the_next_generation() {
    let dir = TestDir::new();
    let journal = journal(&dir);
    journal.repair(1).unwrap();
    let mut file = journal.open_append().unwrap().unwrap();
    file.write_all(b"line\n").unwrap();
    journal.rotate(2).unwrap();
    assert_eq!(
        fs::read(journal.previous()).unwrap(),
        b"{\"generation\":1,\"created_ms\":1}\nline\n"
    );
    assert_eq!(
        fs::read(journal.current()).unwrap(),
        b"{\"generation\":2,\"created_ms\":2}\n"
    );
    assert_eq!(mode(&journal.current()), 0o600);
}

#[test]
fn a_repair_finishes_a_cut_rotation_or_follows_the_previous_generation() {
    let dir = TestDir::new();
    let journal = journal(&dir);
    journal.repair(1).unwrap();
    journal.rotate(2).unwrap();
    // Cut between the two renames: the next file waits beside `.1`.
    fs::rename(journal.current(), journal.next()).unwrap();
    journal.repair(3).unwrap();
    assert_eq!(
        journal
            .header_of(&journal.current())
            .unwrap()
            .unwrap()
            .generation,
        2
    );
    // No next file: the generation after the previous file's.
    fs::remove_file(journal.current()).unwrap();
    journal.repair(4).unwrap();
    assert_eq!(
        journal
            .header_of(&journal.current())
            .unwrap()
            .unwrap()
            .generation,
        2
    );
    assert_eq!(
        journal
            .header_of(&journal.previous())
            .unwrap()
            .unwrap()
            .generation,
        1
    );
}

#[test]
fn a_file_of_another_user_open_to_others_or_linked_is_refused() {
    let dir = TestDir::new();
    let journal = journal(&dir);
    journal.repair(1).unwrap();
    // The test cannot chown; another expected owner checks the same rule.
    let other = Journal::new(dir.path(), sys::euid() + 1);
    assert!(matches!(
        other.prepare(),
        Err(Refused::Unsafe(Unsafe::WrongOwner))
    ));
    assert!(matches!(
        other.open_append(),
        Err(Refused::Unsafe(Unsafe::WrongOwner))
    ));
    fs::set_permissions(journal.current(), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        journal.open_append(),
        Err(Refused::Unsafe(Unsafe::WrongMode))
    ));
    fs::remove_file(journal.current()).unwrap();
    let target = dir.path().join("elsewhere");
    fs::write(&target, b"").unwrap();
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600)).unwrap();
    std::os::unix::fs::symlink(&target, journal.current()).unwrap();
    assert!(journal.open_append().is_err());
    assert!(journal.open_read(&journal.current()).is_err());
}

#[test]
fn a_header_must_be_the_exact_object() {
    let dir = TestDir::new();
    let journal = journal(&dir);
    for bad in [
        &b"{\"generation\":1}\n"[..],
        b"{\"generation\":1,\"created_ms\":1,\"x\":0}\n",
        b"{\"generation\":-1,\"created_ms\":1}\n",
        b"{\"generation\":1,\"created_ms\":1}",
        b"",
    ] {
        fs::write(journal.current(), bad).unwrap();
        fs::set_permissions(journal.current(), fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            matches!(
                journal.header_of(&journal.current()),
                Err(Refused::NoHeader)
            ),
            "{bad:?}"
        );
    }
}

#[test]
fn a_refused_staging_file_keeps_its_content() {
    let dir = TestDir::new();
    let journal = journal(&dir);
    journal.repair(1).unwrap();
    fs::write(journal.next(), b"not ours to empty\n").unwrap();
    fs::set_permissions(journal.next(), fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        journal.rotate(2),
        Err(Refused::Unsafe(Unsafe::WrongMode))
    ));
    assert_eq!(fs::read(journal.next()).unwrap(), b"not ours to empty\n");
    assert_eq!(
        journal
            .header_of(&journal.current())
            .unwrap()
            .unwrap()
            .generation,
        1
    );
}
