// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn parses_conflicted_diffs_with_or_without_numstat() {
    for patch in [
        b"* Unmerged path c.txt\n".as_slice(),
        b"diff --cc c.txt\n@@@ -1 -1 +1 @@@\n",
        b"diff --combined c.txt\n@@@ -1 -1 +1 @@@\n",
    ] {
        for diff in [
            parse_unified_diff("c.txt", patch),
            parse_diff_with_numstat("c.txt", patch, false),
            parse_diff_with_numstat("c.txt", &[b"0\t0\tc.txt\n\n", patch].concat(), false),
        ] {
            assert_eq!(diff.unwrap().content, DiffContent::Conflicted);
        }
    }
}

#[test]
fn porcelain_preserves_renames_conflicts_and_literal_paths() {
    let status = parse_status(
        b"# branch.oid (initial)\0# branch.head topic\0# branch.upstream origin/topic\0# branch.ab +2 -3\0\
          2 RM N... 100644 100644 100644 a b R100 new name\nhere\0old name\nhere\0\
          u UU N... 100644 100644 100644 100644 a b c conflict\0? untracked name\0\
          1 MD N... 100644 100644 100644 a b both\0! ignored\0",
        false,
    ).unwrap();
    assert_eq!(status.branch.name.as_deref(), Some("topic"));
    assert_eq!((status.branch.ahead, status.branch.behind), (2, 3));
    assert_eq!(status.branch.oid, None);
    assert_eq!(
        status
            .entries
            .iter()
            .map(|e| (e.path.as_str(), e.orig_path.as_deref(), e.state, e.staged))
            .collect::<Vec<_>>(),
        [
            (
                "new name\nhere",
                Some("old name\nhere"),
                GitFileState::Renamed,
                true
            ),
            ("new name\nhere", None, GitFileState::Modified, false),
            ("conflict", None, GitFileState::Conflicted, false),
            ("untracked name", None, GitFileState::Untracked, false),
            ("both", None, GitFileState::Modified, true),
            ("both", None, GitFileState::Deleted, false),
        ]
    );
}

#[test]
fn porcelain_caps_entries_and_drops_incomplete_records() {
    let entries = b"1 MM N... 100644 100644 100644 a b both\0".repeat(10_001);
    let status = parse_status(&entries, false).unwrap();
    assert_eq!(status.entries.len(), 20_000);
    assert!(status.truncated);
    let partial = b"? keep\0\
        2 R. N... 100644 100644 100644 a b R100 new\0partial";
    assert!(parse_status(partial, false).is_err());
    assert_eq!(parse_status(partial, true).unwrap().entries.len(), 1);

    let mut bytes = b"? keep\0? ".to_vec();
    bytes.resize(8 * 1024 * 1024 + 2, b'x');
    bytes.push(0);
    let status = parse_status(&bytes, false).unwrap();
    assert_eq!(status.entries.len(), 1);
    assert!(status.truncated);
}

#[test]
fn patch_tracks_hunk_coordinates_and_final_newline_marker() {
    let diff = parse_unified_diff("new", b"rename from \"old\\012name\"\n@@ -3,2 +4,2 @@ title\n unchanged\n---text\n+++text\n\\ No newline at end of file\n").unwrap();
    assert_eq!(diff.orig_path.as_deref(), Some("old\nname"));
    let DiffContent::Patch { hunks, stats } = diff.content else {
        panic!("expected patch")
    };
    assert_eq!(
        stats,
        DiffStats {
            additions: 1,
            deletions: 1,
            binary: false
        }
    );
    assert_eq!(hunks[0].lines[0].old_line, Some(3));
    assert_eq!(hunks[0].lines[1].old_line, Some(4));
    assert_eq!(hunks[0].lines[2].new_line, Some(5));
    assert!(hunks[0].lines[2].no_newline);
}

#[test]
fn oversized_patch_without_numstat_has_no_counts_and_binary_never_has_lines() {
    let mut bytes = b"@@ -0,0 +1 @@\n+".to_vec();
    bytes.resize(2 * 1024 * 1024 + 1, b'x');
    assert!(matches!(
        parse_unified_diff("large", &bytes).unwrap().content,
        DiffContent::TooLarge {
            limit_bytes: 2_097_152,
            stats: None
        }
    ));
    for bytes in [
        b"Binary files a/f and b/f differ\n".as_slice(),
        b"metadata\0raw",
        b"GIT binary patch\nliteral",
    ] {
        assert!(matches!(
            parse_unified_diff("binary", bytes).unwrap().content,
            DiffContent::Binary {
                stats: DiffStats { binary: true, .. }
            }
        ));
    }
    assert_eq!(
        parse_numstat_z(b"8\t3\t\0old name\0new name\0")
            .unwrap()
            .unwrap()
            .deletions,
        3
    );
    assert!(parse_numstat_z(b"-\t-\tfile\0").unwrap().unwrap().binary);
}

#[test]
fn bounds_reject_ambiguous_paths_and_cap_lossy_stderr() {
    for path in [
        "",
        ".",
        "../out",
        "nested\\..\\out",
        "/absolute",
        "\\absolute",
        "C:drive",
        "bad\0path",
    ] {
        assert!(
            validate_repo_path(OsFamily::Windows, path).is_err(),
            "{path:?}"
        );
    }
    assert!(validate_repo_path(OsFamily::Posix, "- leading \n' \"").is_ok());
    assert!(validate_commit_message("  \n").is_err());
    assert!(validate_commit_message("bad\0message").is_err());
    assert!(validate_commit_message("subject\n\nbody").is_ok());
    assert_eq!(cap_stderr(&[0xff; 4096]).len(), 4095);
    let stderr = "a".repeat(4095) + "é";
    assert!(cap_stderr(stderr.as_bytes()).len() <= 4096);
}

#[test]
fn trailing_debounce_merges_events_and_manual_waits_for_in_flight() {
    let mut schedule = RefreshSchedule::default();
    assert_eq!(
        schedule.trigger(RefreshTrigger::OpenChanges, 0),
        RefreshDirective::WaitUntil(500)
    );
    assert_eq!(
        schedule.trigger(RefreshTrigger::EditorSaved, 400),
        RefreshDirective::WaitUntil(900)
    );
    assert_eq!(schedule.poll(899), RefreshDirective::WaitUntil(900));
    assert_eq!(schedule.poll(900), RefreshDirective::RunNow);
    assert_eq!(
        schedule.trigger(RefreshTrigger::CommandEnded, 901),
        RefreshDirective::Idle
    );
    assert_eq!(
        schedule.trigger(RefreshTrigger::AgentTurnEnded, 902),
        RefreshDirective::Idle
    );
    assert_eq!(
        schedule.trigger(RefreshTrigger::Manual, 903),
        RefreshDirective::Idle
    );
    assert_eq!(schedule.finish(905), RefreshDirective::RunNow);
    assert_eq!(schedule.finish(906), RefreshDirective::Idle);
}

#[test]
fn crlf_metadata_preserves_rename_and_hunk_content() {
    let patch = b"diff --git a/old b/new\r\nrename from old\r\nrename to new\r\n\
                  @@ -1,2 +1,2 @@\r\n same\r\n-old\r\n+new\r\n\\ No newline at end of file\r\n";
    let diff = parse_unified_diff("new", patch).unwrap();
    assert_eq!(diff.orig_path.as_deref(), Some("old"));
    let DiffContent::Patch { hunks, stats } = diff.content else {
        panic!("expected a patch");
    };
    let hunk = &hunks[0];
    assert_eq!(hunk.header, "@@ -1,2 +1,2 @@");
    assert_eq!(hunk.lines[0].text, "same\r");
    assert_eq!(hunk.lines[1].old_line, Some(2));
    assert_eq!(hunk.lines[1].text, "old\r");
    assert_eq!(hunk.lines[2].new_line, Some(2));
    assert_eq!(hunk.lines[2].text, "new\r");
    assert!(hunk.lines[2].no_newline);
    assert_eq!(stats.additions, 1);
}

#[test]
fn crlf_binary_marker_is_detected_by_parser_and_stats() {
    let bytes = b"Binary files a/x and b/x differ\r\n";
    let binary = DiffStats {
        binary: true,
        additions: 0,
        deletions: 0,
    };
    assert_eq!(
        parse_unified_diff("x", bytes).unwrap().content,
        DiffContent::Binary { stats: binary }
    );
}

#[test]
fn stderr_diagnostics_match_after_warnings_with_ascii_case_folding() {
    let outside = b"warning: ignored setting\nfatal: Not a git repository (or any of the parent directories): .git\n";
    assert!(is_not_a_repository(Some(128), outside));
    assert!(!is_not_a_repository(Some(1), outside));
    for missing in [
        b"warning: ignored setting\nfatal: Failed to resolve 'HEAD' as a valid ref.\n".as_slice(),
        b"fatal: ambiguous argument 'HEAD': unknown revision\n",
        b"hint: no commits yet\nFATAL: BAD REVISION 'Head'\n",
        b"warning: ignored setting\nfatal: Invalid reference: HEAD\n",
    ] {
        assert!(is_unborn_head(Some(128), missing));
        assert!(!is_unborn_head(Some(1), missing));
    }
    assert!(!is_unborn_head(
        Some(128),
        b"fatal: invalid reference: main\n"
    ));
}

#[test]
fn a_host_without_git_reads_as_missing_and_a_failing_git_does_not() {
    for missing in [
        b"env: 'git': No such file or directory\n".as_slice(),
        b"sh: 1: git: not found\n",
        b"bash: git: command not found\n",
        b"zsh:1: command not found: git\n",
        "env: \u{2018}git\u{2019}: No such file or directory\n".as_bytes(),
        b"env: can't execute 'git': No such file or directory\n",
    ] {
        assert!(is_git_missing(Some(127), missing));
        assert!(!is_git_missing(Some(1), missing));
        assert!(!is_git_missing(None, missing));
    }
    assert!(!is_git_missing(Some(127), b"sh: 1: hg: not found\n"));
    // A hook that calls a missing tool names `.git/` in its path.
    assert!(!is_git_missing(
        Some(127),
        b".git/hooks/pre-commit: 2: npx: not found\n"
    ));
    assert!(!is_git_missing(
        Some(127),
        b"/repo/.git/hooks/pre-commit: line 3: npx: command not found\n"
    ));
    assert!(!is_git_missing(
        Some(128),
        b"fatal: not a git repository (or any of the parent directories): .git\n"
    ));
}

#[test]
fn worktree_rename_keeps_source_and_flags_lossy_paths() {
    let status = parse_status(
        b"2 .R N... 100644 100644 100644 a b R100 new\0old\0? bad\xff.txt\0",
        false,
    )
    .unwrap();
    assert_eq!(status.entries[0].orig_path.as_deref(), Some("old"));
    assert!(status.entries[0].exact_path);
    assert!(!status.entries[1].exact_path);
}

#[test]
fn single_file_diff_rejects_multiple_headers() {
    assert!(
        parse_unified_diff("one", b"diff --git a/one b/one\ndiff --git a/two b/two\n").is_err()
    );
}

#[test]
fn literal_paths_follow_the_host_family() {
    for path in ["C:notes.txt", "dir\\file.txt", "\\lead.txt"] {
        assert!(validate_repo_path(OsFamily::Posix, path).is_ok());
    }
    for path in ["sub/", "sub//file", "./file"] {
        assert!(validate_repo_path(OsFamily::Posix, path).is_err());
    }
    assert!(validate_repo_path(OsFamily::Windows, "sub\\").is_err());
}

#[test]
fn truncated_patch_uses_only_complete_numstat_from_the_same_output() {
    for (output, expected) in [
        (
            b"500\t40\tfile\n\ndiff --git a/file b/file\n".as_slice(),
            Some(DiffStats {
                additions: 500,
                deletions: 40,
                binary: false,
            }),
        ),
        (b"500\t40\tfi".as_slice(), None),
        (b"diff --git a/file b/file\n\n".as_slice(), None),
    ] {
        assert!(matches!(
            parse_diff_with_numstat("file", output, true).unwrap().content,
            DiffContent::TooLarge { stats, .. } if stats == expected
        ));
    }
    assert_eq!(
        parse_numstat_z(b"0\t0\ta\0\x31\t0\tb\0"),
        Err(GitParseError::MultipleFiles)
    );
    assert_eq!(
        parse_diff_with_numstat("a", b"0\t0\ta\n0\t0\tb\n\ndiff --git a/a b/a\n", false),
        Err(GitParseError::MultipleFiles)
    );
}

#[test]
fn preserves_metadata_from_a_mode_only_patch() {
    let diff = parse_diff_with_numstat(
        "a",
        b"0\t0\ta\n\ndiff --git a/a b/a\nold mode 100644\nnew mode 100755\n",
        false,
    )
    .unwrap();
    assert_eq!(diff.metadata, ["old mode 100644", "new mode 100755"]);
    assert!(matches!(diff.content, DiffContent::Patch { hunks, .. } if hunks.is_empty()));
}

#[test]
fn snapshot_headers_accept_suppressed_blank_context_and_reject_split_fallbacks() {
    let bytes = b"@@ -1,2 +1,2 @@\n\n-old\n+new\n";
    assert_eq!(
        diff_snapshot_headers(bytes, true, false),
        Some([b"\nold\n".to_vec(), b"\nnew\n".to_vec()])
    );
    let repeated = [bytes.as_slice(), bytes.as_slice()].concat();
    assert_eq!(diff_snapshot_headers(&repeated, true, false), None);
    assert_eq!(
        diff_snapshot_headers(b"@@ -1,4 +1,4 @@\n # comment\n", true, false),
        None
    );
}

#[test]
fn reject_overlapping_hunk_coordinates_on_either_side() {
    let first = "diff --git a/file b/file\n@@ -1,2 +1,2 @@\n first\n-old\n+new\n";
    for (start, expected) in [("-2 +3", false), ("-3 +2", false), ("-3 +3", true)] {
        let patch = format!("{first}@@ {start} @@\n-before\n+after\n");
        assert_eq!(
            parse_unified_diff("file", patch.as_bytes()).is_ok(),
            expected
        );
    }
}

#[test]
fn tree_changes_name_each_file_the_commit_changes() {
    let out = b"M\0b.txt\0A\0new.txt\0D\0gone.txt\0R100\0old.txt\0moved.txt\0T\0link\0C075\0src.txt\0copy.txt\0";
    let entries = parse_tree_changes(out, false).unwrap();
    let shown: Vec<_> = entries
        .iter()
        .map(|e| (e.path.as_str(), e.orig_path.as_deref(), e.state, e.staged))
        .collect();
    assert_eq!(
        shown,
        [
            ("b.txt", None, GitFileState::Modified, true),
            ("new.txt", None, GitFileState::Added, true),
            ("gone.txt", None, GitFileState::Deleted, true),
            ("moved.txt", Some("old.txt"), GitFileState::Renamed, true),
            ("link", None, GitFileState::Modified, true),
            ("copy.txt", None, GitFileState::Added, true),
        ]
    );
    assert!(entries.iter().all(|e| e.exact_path && e.stats.is_none()));
    assert_eq!(parse_tree_changes(b"", false).unwrap(), Vec::new());
    let lossy = parse_tree_changes(b"M\0caf\xe9.txt\0", false).unwrap();
    assert!(!lossy[0].exact_path);
}

#[test]
fn tree_changes_reject_partial_or_malformed_output() {
    for (out, truncated) in [
        (b"M\0a.txt\0".as_slice(), true),
        (b"M\0a.txt", false),
        (b"M\0", false),
        (b"R100\0old.txt\0", false),
        (b"Rx\0old.txt\0new.txt\0", false),
        (b"X\0a.txt\0", false),
        (b"M\0\0", false),
    ] {
        assert!(parse_tree_changes(out, truncated).is_err(), "{out:?}");
    }
}
