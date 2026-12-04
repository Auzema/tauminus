// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::sync::Arc;
use std::thread;

use super::*;
use crate::testdir::TestDir;

const AGENT: &str = "0123456789abcdef0123456789abcdef";
const SESSION: &str = "fedcba9876543210fedcba9876543210";

fn env(dir: &TestDir) -> Env {
    Env {
        agent: Some(AGENT.into()),
        session: Some(SESSION.into()),
        home: Some(dir.path().to_path_buf()),
    }
}

fn hook(env: &Env, input: &str) -> Written {
    run(env, input.as_bytes(), sys::euid(), || 1000)
}

fn journal(dir: &TestDir) -> Journal {
    Journal::new(dir.path(), sys::euid())
}

fn lines(dir: &TestDir) -> Vec<String> {
    fs::read_to_string(journal(dir).current())
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect()
}

#[test]
fn each_event_appends_one_line_with_the_next_number_and_nothing_secret() {
    let dir = TestDir::new();
    let env = env(&dir);
    let input = r#"{"session_id":"s","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"echo hunter2"},"cwd":"/srv"}"#;
    assert_eq!(hook(&env, input), Written::Line { seq: 1 });
    assert_eq!(
        hook(
            &env,
            r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash"}"#
        ),
        Written::Line { seq: 2 }
    );
    assert_eq!(
        hook(
            &env,
            r#"{"hook_event_name":"Notification","notification_type":"permission_prompt","message":"Claude needs your permission"}"#
        ),
        Written::Line { seq: 3 }
    );
    assert_eq!(
        lines(&dir),
        [
            r#"{"generation":1,"created_ms":1000}"#.to_owned(),
            format!(
                r#"{{"agent":"{AGENT}","seq":1,"ms":1000,"event":"PreToolUse","tool":"Bash"}}"#
            ),
            format!(
                r#"{{"agent":"{AGENT}","seq":2,"ms":1000,"event":"PermissionRequest","kind":"permission","tool":"Bash"}}"#
            ),
            format!(
                r#"{{"agent":"{AGENT}","seq":3,"ms":1000,"event":"Notification","kind":"permission"}}"#
            ),
        ]
    );
    let meta = fs::metadata(journal(&dir).current()).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
}

#[test]
fn without_a_launch_key_or_session_nothing_is_written() {
    let input = r#"{"hook_event_name":"Stop"}"#;
    for (agent, session) in [
        (Some(AGENT), None),
        (None, Some(SESSION)),
        (Some("0123"), Some(SESSION)),
        (Some(AGENT), Some("FEDCBA9876543210FEDCBA9876543210")),
    ] {
        let dir = TestDir::new();
        let env = Env {
            agent: agent.map(str::to_owned),
            session: session.map(str::to_owned),
            home: Some(dir.path().to_path_buf()),
        };
        assert_eq!(hook(&env, input), Written::Skipped(Skip::NoLaunch));
        // Not even the folder is created.
        assert!(!journal(&dir).folder().exists(), "{agent:?} {session:?}");
    }
}

#[test]
fn input_that_is_not_a_hook_event_writes_nothing() {
    let dir = TestDir::new();
    let env = env(&dir);
    for bad in [
        "",
        "not json",
        r#"{"tool_name":"Bash"}"#,
        r#"{"hook_event_name":""}"#,
        r#"{"hook_event_name":"Pre Tool"}"#,
        r#"{"hook_event_name":"Stop","hook_event_name":"Stop"}"#,
    ] {
        assert_eq!(hook(&env, bad), Written::Skipped(Skip::BadInput), "{bad}");
    }
    assert!(!journal(&dir).folder().exists());
    // A tool name with a control character, or too long, is left out.
    hook(
        &env,
        r#"{"hook_event_name":"PreToolUse","tool_name":"a\nb"}"#,
    );
    let long = "t".repeat(MAX_TOOL + 1);
    hook(
        &env,
        &format!(r#"{{"hook_event_name":"PreToolUse","tool_name":"{long}"}}"#),
    );
    assert!(lines(&dir)[1..].iter().all(|line| !line.contains("tool")));
}

#[test]
fn a_sequence_lock_timeout_leaves_a_marker_and_the_next_event_skips_a_number() {
    let dir = TestDir::new();
    let env = env(&dir);
    let input = r#"{"hook_event_name":"UserPromptSubmit"}"#;
    assert_eq!(hook(&env, input), Written::Line { seq: 1 });
    let held = sys::lock_until(
        sys::open_private(&journal(&dir).seq_lock(AGENT), false).unwrap(),
        Instant::now(),
    )
    .unwrap();
    assert_eq!(hook(&env, input), Written::Skipped(Skip::SeqBusy));
    assert!(journal(&dir).lost(AGENT).exists());
    drop(held);
    assert_eq!(hook(&env, input), Written::Line { seq: 3 });
    assert!(!journal(&dir).lost(AGENT).exists());
}

#[test]
fn a_journal_lock_timeout_spends_the_number() {
    let dir = TestDir::new();
    let env = env(&dir);
    let input = r#"{"hook_event_name":"Stop"}"#;
    assert_eq!(hook(&env, input), Written::Line { seq: 1 });
    let held = journal(&dir).lock_exclusive(Instant::now()).unwrap();
    assert_eq!(hook(&env, input), Written::Skipped(Skip::JournalBusy));
    drop(held);
    assert_eq!(hook(&env, input), Written::Line { seq: 3 });
    assert_eq!(lines(&dir).len(), 3);
}

#[test]
fn session_end_removes_the_agents_sequence_file_after_its_line() {
    let dir = TestDir::new();
    let env = env(&dir);
    hook(&env, r#"{"hook_event_name":"SessionStart"}"#);
    assert!(journal(&dir).seq(AGENT).exists());
    assert_eq!(
        hook(&env, r#"{"hook_event_name":"SessionEnd"}"#),
        Written::Line { seq: 2 }
    );
    assert!(!journal(&dir).seq(AGENT).exists());
    assert!(!journal(&dir).seq_lock(AGENT).exists());
    assert!(lines(&dir)[2].contains("SessionEnd"));
}

#[test]
fn a_journal_of_another_user_is_refused() {
    let dir = TestDir::new();
    let env = env(&dir);
    hook(&env, r#"{"hook_event_name":"SessionStart"}"#);
    let written = run(
        &env,
        &br#"{"hook_event_name":"Stop"}"#[..],
        sys::euid() + 1,
        || 1,
    );
    assert_eq!(written, Written::Skipped(Skip::Refused));
    assert_eq!(lines(&dir).len(), 2);
}

#[test]
fn concurrent_hooks_under_a_rotation_tear_no_line_and_keep_each_agents_order() {
    let dir = TestDir::new();
    let home = Arc::new(dir.path().to_path_buf());
    let agents: Vec<String> = (0..8).map(|i| format!("{i:032x}")).collect();
    let per_agent = 100;
    let writers: Vec<_> = agents
        .iter()
        .cloned()
        .map(|agent| {
            let home = Arc::clone(&home);
            thread::spawn(move || {
                let env = Env {
                    agent: Some(agent),
                    session: Some(SESSION.into()),
                    home: Some(home.as_ref().clone()),
                };
                for _ in 0..per_agent {
                    let written = run(
                        &env,
                        &br#"{"hook_event_name":"PreToolUse","tool_name":"Bash"}"#[..],
                        sys::euid(),
                        || 7,
                    );
                    assert!(matches!(written, Written::Line { .. }), "{written:?}");
                }
            })
        })
        .collect();
    // One rotation while they write.
    let journal = journal(&dir);
    while !journal.current().exists() {
        thread::yield_now();
    }
    let lock = journal.lock_exclusive(Instant::now() + LOCK_WAIT).unwrap();
    journal.rotate(8).unwrap();
    drop(lock);
    for writer in writers {
        writer.join().unwrap();
    }
    let mut seen: HashMap<String, Vec<u64>> = HashMap::new();
    for path in [journal.previous(), journal.current()] {
        let text = fs::read_to_string(path).unwrap();
        for line in text.lines().skip(1) {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            let agent = value["agent"].as_str().unwrap().to_owned();
            seen.entry(agent)
                .or_default()
                .push(value["seq"].as_u64().unwrap());
        }
    }
    for agent in &agents {
        let expected: Vec<u64> = (1..=per_agent).collect();
        assert_eq!(seen[agent], expected, "{agent}");
    }
}

#[test]
fn an_interrupted_update_keeps_the_last_number() {
    let dir = TestDir::new();
    let env = env(&dir);
    let input = r#"{"hook_event_name":"PreToolUse"}"#;
    for seq in 1..=3 {
        assert_eq!(hook(&env, input), Written::Line { seq });
    }
    // A hook stopped while writing its next number leaves a partial staging
    // file; the sequence file still holds the last number.
    let journal = journal(&dir);
    fs::write(journal.seq_next(AGENT), b"").unwrap();
    fs::set_permissions(journal.seq_next(AGENT), fs::Permissions::from_mode(0o600)).unwrap();
    assert_eq!(fs::read_to_string(journal.seq(AGENT)).unwrap(), "3");
    assert_eq!(hook(&env, input), Written::Line { seq: 4 });
    assert_eq!(fs::read_to_string(journal.seq(AGENT)).unwrap(), "4");
    assert!(!journal.seq_next(AGENT).exists());
}

#[test]
fn a_sequence_file_that_is_not_a_number_is_refused_not_restarted() {
    let dir = TestDir::new();
    let env = env(&dir);
    let input = r#"{"hook_event_name":"Stop"}"#;
    assert_eq!(hook(&env, input), Written::Line { seq: 1 });
    let journal = journal(&dir);
    for bad in [&b""[..], b"x"] {
        fs::write(journal.seq(AGENT), bad).unwrap();
        assert_eq!(
            hook(&env, input),
            Written::Skipped(Skip::Refused),
            "{bad:?}"
        );
    }
    assert_eq!(lines(&dir).len(), 2);
}
