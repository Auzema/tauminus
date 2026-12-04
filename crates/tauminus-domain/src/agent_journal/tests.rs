// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

const fn at(generation: u64, offset: u64) -> Position {
    Position { generation, offset }
}

#[test]
fn the_same_generation_continues_at_its_offset() {
    assert_eq!(
        ReadFrom::plan(Some(at(3, 120)), 3),
        ReadFrom::Current { offset: 120 }
    );
}

#[test]
fn one_rotation_behind_reads_the_previous_file_first() {
    assert_eq!(
        ReadFrom::plan(Some(at(3, 120)), 4),
        ReadFrom::Previous { offset: 120 }
    );
}

#[test]
fn anything_else_restarts_from_both_files() {
    // Two rotations passed, the journal was recreated, or nothing is stored.
    for (stored, current) in [
        (Some(at(3, 120)), 5),
        (Some(at(3, 120)), 2),
        (None, 1),
        (Some(at(u64::MAX, 1)), 0),
    ] {
        assert_eq!(
            ReadFrom::plan(stored, current),
            ReadFrom::Restart,
            "{stored:?}"
        );
    }
}
