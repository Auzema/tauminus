// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use rusqlite::{Connection, ErrorCode};
use tauminus_app::state::contract::Fixture;
use tauminus_app::state::{StateError, StateStore, TabRecord, WorkspaceRecord};

use super::files::{self, Cause};
use super::schema;
use super::{SqliteStateStore, StateOpened};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let mut suffix = [0u8; 8];
        rand::TryRng::try_fill_bytes(&mut rand::rngs::SysRng, &mut suffix).unwrap();
        let suffix = suffix.iter().fold(String::new(), |mut out, b| {
            let _ = std::fmt::Write::write_fmt(&mut out, format_args!("{b:02x}"));
            out
        });
        Self(std::env::temp_dir().join(format!("tauminus-state-{name}-{suffix}")))
    }

    fn db(&self) -> PathBuf {
        self.0.join("state.db")
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.0)
            .map(|entries| {
                entries
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

const NOW: u64 = 1_796_083_200; // 2026-12-01T00:00:00Z
const STAMP: &str = "20261201T000000Z";

fn make() -> Fixture {
    let dir = Dir::new("contract");
    let opened = SqliteStateStore::open(&dir.0).unwrap();
    (Arc::new(opened.store), Box::new(dir))
}

mod contract {
    use super::*;

    tauminus_app::state_store_contract_tests!(make);
}

fn workspace(id: &str) -> WorkspaceRecord {
    WorkspaceRecord {
        id: id.into(),
        name: id.into(),
        position: 0,
        active_tab: None,
    }
}

fn tab(id: &str, workspace_id: &str) -> TabRecord {
    TabRecord {
        id: id.into(),
        workspace_id: workspace_id.into(),
        position: 0,
        host_id: Some("h".into()),
        project_id: None,
        folder: None,
        title: id.into(),
        session_id: None,
    }
}

fn open(dir: &Dir) -> StateOpened {
    SqliteStateStore::open_at(&dir.0, NOW).unwrap()
}

fn open_err(dir: &Dir) -> StateError {
    SqliteStateStore::open_at(&dir.0, NOW).unwrap_err()
}

/// A healthy file at the current version, closed, with one workspace.
fn seeded(dir: &Dir) {
    let opened = open(dir);
    futures_block(opened.store.put_workspace(workspace("w1"))).unwrap();
}

fn futures_block<T>(future: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

fn set_version(dir: &Dir, version: i64) {
    let conn = Connection::open(dir.db()).unwrap();
    conn.pragma_update(None, "user_version", version).unwrap();
}

/// Writes a quarantine record as the store does, for restart tests.
fn write_record(dir: &Dir, phase: u8, paths: &[String]) {
    let json = serde_json::json!({ "phase": phase, "time": STAMP, "paths": paths });
    fs::write(dir.0.join("state.db.quarantine"), json.to_string()).unwrap();
}

fn preserved(dir: &Dir, suffix: &str) -> String {
    dir.0
        .join(format!("state.db.broken-{STAMP}{suffix}"))
        .display()
        .to_string()
}

fn garbage() -> Vec<u8> {
    vec![b'x'; 4096]
}

#[test]
fn data_survives_a_reopen() {
    let dir = Dir::new("reopen");
    seeded(&dir);
    let opened = open(&dir);
    assert!(opened.notice.is_none());
    let found = futures_block(opened.store.workspaces()).unwrap();
    assert_eq!(found, [workspace("w1")]);
    let conn = Connection::open(dir.db()).unwrap();
    let mode: String = conn
        .query_row("PRAGMA journal_mode", [], |r| r.get(0))
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(schema::version(&conn).unwrap(), schema::latest());
}

#[test]
fn a_newer_version_is_refused_in_place_and_start_empty_quarantines_it() {
    let dir = Dir::new("newer");
    seeded(&dir);
    set_version(&dir, 99);
    let before = fs::read(dir.db()).unwrap();

    let error = open_err(&dir);
    assert_eq!(
        error,
        StateError::NewerVersion {
            found: 99,
            supported: schema::latest()
        }
    );
    assert!(error.to_string().contains("99"), "{error}");
    assert_eq!(
        fs::read(dir.db()).unwrap(),
        before,
        "the main file is untouched"
    );
    assert!(
        dir.names()
            .iter()
            .all(|n| !n.contains("broken") && !n.contains("quarantine")),
        "{:?}",
        dir.names()
    );
    // A second start refuses again; the refusal changes nothing.
    assert!(matches!(open_err(&dir), StateError::NewerVersion { .. }));
    assert_eq!(fs::read(dir.db()).unwrap(), before);

    let opened = SqliteStateStore::start_empty(&dir.0, NOW).unwrap();
    let notice = opened.notice.unwrap();
    assert!(notice.files.contains(&format!("state.db.broken-{STAMP}")));
    assert_eq!(futures_block(opened.store.workspaces()).unwrap().len(), 0);
    let preserved = Connection::open(dir.0.join(format!("state.db.broken-{STAMP}"))).unwrap();
    assert_eq!(schema::version(&preserved).unwrap(), 99);
}

#[test]
fn a_corrupt_file_is_renamed_with_its_sidecars_and_the_notice_is_reported_until_it_is_dismissed() {
    let dir = Dir::new("corrupt");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.db(), garbage()).unwrap();
    fs::write(dir.0.join("state.db-wal"), b"wal bytes").unwrap();
    fs::write(dir.0.join("state.db-shm"), b"shm bytes").unwrap();

    let opened = open(&dir);
    let notice = opened.notice.clone().expect("the quarantine is reported");
    assert_eq!(
        notice.files,
        [
            format!("state.db.broken-{STAMP}"),
            format!("state.db.broken-{STAMP}-wal"),
            format!("state.db.broken-{STAMP}-shm"),
        ]
    );
    assert_eq!(notice.folder, dir.0.display().to_string());
    assert_eq!(
        fs::read(dir.0.join(format!("state.db.broken-{STAMP}"))).unwrap(),
        garbage()
    );
    assert_eq!(
        fs::read(dir.0.join(format!("state.db.broken-{STAMP}-wal"))).unwrap(),
        b"wal bytes"
    );
    // SQLite rebuilds the shm file when it looks at a WAL, so only its
    // move is checked, not its bytes.
    assert!(dir.0.join(format!("state.db.broken-{STAMP}-shm")).exists());
    assert!(
        dir.0.join("state.db.quarantine").exists(),
        "the record stays until the notice is dismissed"
    );
    assert_eq!(futures_block(opened.store.workspaces()).unwrap().len(), 0);
    assert_eq!(
        futures_block(opened.store.pending_notice()).unwrap(),
        Some(notice.clone())
    );
    drop(opened);

    // Every start reports the notice until it is dismissed.
    let again = open(&dir);
    assert_eq!(again.notice.as_ref(), Some(&notice));
    assert_eq!(
        futures_block(again.store.pending_notice()).unwrap(),
        Some(notice)
    );
    futures_block(again.store.dismiss_notice()).unwrap();
    assert!(!dir.0.join("state.db.quarantine").exists());
    drop(again);
    let last = open(&dir);
    assert!(last.notice.is_none());
    assert_eq!(futures_block(last.store.pending_notice()).unwrap(), None);
}

#[test]
fn a_second_quarantine_in_the_same_second_gets_its_own_name() {
    let dir = Dir::new("twice");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.db(), garbage()).unwrap();
    drop(open(&dir));
    fs::remove_file(dir.db()).unwrap();
    let _ = fs::remove_file(dir.0.join("state.db-wal"));
    let _ = fs::remove_file(dir.0.join("state.db-shm"));
    fs::write(dir.db(), garbage()).unwrap();
    let opened = open(&dir);
    let notice = opened.notice.unwrap();
    // The first notice was never dismissed, so both quarantines are listed.
    assert_eq!(
        notice.files,
        [
            format!("state.db.broken-{STAMP}"),
            "state.db.broken-20261201T000001Z".to_string()
        ]
    );
    assert!(dir.0.join(format!("state.db.broken-{STAMP}")).exists());
}

#[test]
fn a_file_that_fails_the_integrity_check_is_quarantined() {
    let dir = Dir::new("integrity");
    {
        let opened = open(&dir);
        futures_block(async {
            opened.store.put_workspace(workspace("w1")).await.unwrap();
            for i in 0..300 {
                let mut t = tab(&format!("t{i}"), "w1");
                t.title = "x".repeat(500);
                opened.store.put_tab(t).await.unwrap();
            }
        });
    }
    let mut bytes = fs::read(dir.db()).unwrap();
    assert!(bytes.len() > 4096 * 8, "{}", bytes.len());
    for byte in &mut bytes[4096 * 3..4096 * 6] {
        *byte = 0xff;
    }
    fs::write(dir.db(), bytes).unwrap();
    let _ = fs::remove_file(dir.0.join("state.db-wal"));
    let _ = fs::remove_file(dir.0.join("state.db-shm"));

    let opened = open(&dir);
    assert!(
        opened.notice.is_some(),
        "damaged pages are confirmed corruption"
    );
    assert_eq!(futures_block(opened.store.all_tabs()).unwrap().len(), 0);
    assert!(dir.0.join(format!("state.db.broken-{STAMP}")).exists());
}

#[test]
fn an_interrupted_quarantine_resumes_and_creates_no_fresh_file_before_it_ends() {
    let dir = Dir::new("resume");
    fs::create_dir_all(&dir.0).unwrap();
    // The record, the main file already moved, the WAL still in place.
    write_record(&dir, 1, &[]);
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}")), garbage()).unwrap();
    fs::write(dir.0.join("state.db-wal"), b"wal bytes").unwrap();

    // The WAL's target is taken: the resume cannot finish, so the store
    // stays closed and no state.db appears beside the half-moved files.
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}-wal")), b"other").unwrap();
    assert!(matches!(open_err(&dir), StateError::Quarantine(_)));
    assert!(
        !dir.db().exists(),
        "no fresh database while the record exists"
    );
    assert!(dir.0.join("state.db.quarantine").exists());
    assert_eq!(fs::read(dir.0.join("state.db-wal")).unwrap(), b"wal bytes");

    // With the target free, the resume finishes the remaining rename.
    fs::remove_file(dir.0.join(format!("state.db.broken-{STAMP}-wal"))).unwrap();
    let opened = open(&dir);
    let notice = opened.notice.expect("the resumed quarantine is reported");
    assert_eq!(
        notice.files,
        [
            format!("state.db.broken-{STAMP}"),
            format!("state.db.broken-{STAMP}-wal")
        ]
    );
    assert_eq!(
        fs::read(dir.0.join(format!("state.db.broken-{STAMP}-wal"))).unwrap(),
        b"wal bytes"
    );
    assert!(dir.db().exists());
    assert_eq!(
        futures_block(opened.store.pending_notice())
            .unwrap()
            .unwrap()
            .files,
        notice.files
    );
}

#[test]
fn a_record_with_nothing_left_to_move_still_ends_in_a_fresh_file() {
    let dir = Dir::new("resume-done");
    fs::create_dir_all(&dir.0).unwrap();
    write_record(&dir, 1, &[]);
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}")), garbage()).unwrap();
    let opened = open(&dir);
    assert!(opened.notice.is_some());
    assert!(dir.db().exists());
}

#[test]
fn a_record_that_holds_no_time_keeps_the_store_closed() {
    let dir = Dir::new("bad-record");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.0.join("state.db.quarantine"), "../../etc/passwd").unwrap();
    assert!(matches!(open_err(&dir), StateError::Quarantine(_)));
    assert!(!dir.db().exists());
}

#[test]
fn a_wal_without_its_main_file_is_set_aside_with_a_notice() {
    let dir = Dir::new("orphan-wal");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.0.join("state.db-wal"), b"committed?").unwrap();
    let opened = open(&dir);
    let notice = opened.notice.unwrap();
    assert_eq!(notice.files, [format!("state.db.broken-{STAMP}-wal")]);
}

#[test]
fn a_migration_failure_on_a_healthy_file_leaves_it_in_place_and_is_not_quarantined() {
    let dir = Dir::new("migration-fails");
    fs::create_dir_all(&dir.0).unwrap();
    {
        // A healthy version 0 file whose `workspaces` table blocks the
        // first migration: CREATE TABLE fails mid-transaction.
        let conn = Connection::open(dir.db()).unwrap();
        conn.execute_batch(
            "CREATE TABLE workspaces (x TEXT); INSERT INTO workspaces VALUES ('keep');",
        )
        .unwrap();
    }
    let error = open_err(&dir);
    assert!(matches!(error, StateError::Migration(_)), "{error:?}");
    assert_eq!(
        dir.names()
            .iter()
            .filter(|n| n.starts_with("state.db"))
            .count(),
        dir.names()
            .iter()
            .filter(|n| *n == "state.db" || *n == "state.db-wal" || *n == "state.db-shm")
            .count(),
        "nothing was renamed: {:?}",
        dir.names()
    );
    {
        let conn = Connection::open(dir.db()).unwrap();
        assert_eq!(
            schema::version(&conn).unwrap(),
            0,
            "the version did not move"
        );
        let kept: String = conn
            .query_row("SELECT x FROM workspaces", [], |r| r.get(0))
            .unwrap();
        assert_eq!(kept, "keep");
        let tables: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tables, 1, "the rolled-back migration left no table behind");
    }
    // The next start retries, and succeeds once the cause is gone.
    Connection::open(dir.db())
        .unwrap()
        .execute_batch("DROP TABLE workspaces")
        .unwrap();
    let opened = open(&dir);
    assert!(opened.notice.is_none());
}

#[cfg(unix)]
#[test]
fn a_read_only_file_is_a_retryable_error_and_stays_in_place() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = Dir::new("read-only");
    fs::create_dir_all(&dir.0).unwrap();
    {
        let conn = Connection::open(dir.db()).unwrap();
        conn.execute_batch("CREATE TABLE keep (x TEXT); INSERT INTO keep VALUES ('data');")
            .unwrap();
    }
    fs::set_permissions(dir.db(), fs::Permissions::from_mode(0o444)).unwrap();
    if fs::OpenOptions::new().write(true).open(dir.db()).is_ok() {
        return; // running as root: permissions do not apply
    }
    let error = open_err(&dir);
    assert!(
        matches!(error, StateError::Migration(_) | StateError::Unavailable(_)),
        "{error:?}"
    );
    assert!(dir.db().exists());
    assert!(
        dir.names().iter().all(|n| !n.contains("broken")),
        "{:?}",
        dir.names()
    );
    fs::set_permissions(dir.db(), fs::Permissions::from_mode(0o644)).unwrap();
    let conn = Connection::open(dir.db()).unwrap();
    let kept: String = conn
        .query_row("SELECT x FROM keep", [], |r| r.get(0))
        .unwrap();
    assert_eq!(kept, "data");
}

#[test]
fn only_corruption_codes_lead_to_quarantine() {
    for code in [ErrorCode::NotADatabase, ErrorCode::DatabaseCorrupt] {
        assert_eq!(files::classify(code), Cause::Corrupt, "{code:?}");
    }
    for code in [
        ErrorCode::DatabaseBusy,
        ErrorCode::DatabaseLocked,
        ErrorCode::DiskFull,
        ErrorCode::ReadOnly,
        ErrorCode::CannotOpen,
        ErrorCode::PermissionDenied,
        ErrorCode::SystemIoFailure,
        ErrorCode::OutOfMemory,
    ] {
        assert_eq!(files::classify(code), Cause::Retryable, "{code:?}");
    }
    for code in [
        ErrorCode::ConstraintViolation,
        ErrorCode::Unknown,
        ErrorCode::TooBig,
    ] {
        assert_eq!(files::classify(code), Cause::Other, "{code:?}");
    }
}

#[test]
fn a_migration_is_one_transaction_and_only_moves_forward() {
    let mut conn = Connection::open_in_memory().unwrap();
    let tables = |conn: &Connection| -> i64 {
        conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    schema::migrate(&mut conn, &["CREATE TABLE a (x)"]).unwrap();
    assert_eq!((schema::version(&conn).unwrap(), tables(&conn)), (1, 1));

    // The second step succeeds and the third fails: neither is kept.
    let failing = [
        "CREATE TABLE a (x)",
        "CREATE TABLE b (x)",
        "CREATE TABLE b (x)",
    ];
    assert!(schema::migrate(&mut conn, &failing).is_err());
    assert_eq!((schema::version(&conn).unwrap(), tables(&conn)), (1, 1));

    // Steps that already ran are not run again.
    schema::migrate(&mut conn, &["CREATE TABLE a (x)", "CREATE TABLE b (x)"]).unwrap();
    assert_eq!((schema::version(&conn).unwrap(), tables(&conn)), (2, 2));

    // A version above the steps runs nothing and lowers nothing.
    schema::migrate(&mut conn, &["CREATE TABLE a (x)"]).unwrap();
    assert_eq!(schema::version(&conn).unwrap(), 2);
}

#[test]
fn the_stamp_is_utc_time() {
    assert_eq!(files::format_stamp(0), "19700101T000000Z");
    assert_eq!(files::format_stamp(NOW), STAMP);
    assert_eq!(
        files::format_stamp(951_782_400 + 86_399),
        "20000229T235959Z"
    );
    assert_eq!(files::format_stamp(4_102_444_800), "21000101T000000Z");
}

/// The bound is 50 ms in a release build. A debug build runs SQLite's
/// bundled C at -O0 and Rust unoptimised, so it gets 2 s: the check there
/// guards against an accidental O(n^2), not against the budget.
#[test]
fn ten_thousand_tab_rows_load_within_the_budget() {
    let dir = Dir::new("ten-thousand");
    drop(open(&dir));
    {
        let mut conn = Connection::open(dir.db()).unwrap();
        let tx = conn.transaction().unwrap();
        tx.execute(
            "INSERT INTO workspaces (id, name, position) VALUES ('w1', 'w1', 0)",
            [],
        )
        .unwrap();
        {
            let mut insert = tx
                .prepare(
                    "INSERT INTO tabs (id, workspace_id, position, host_id, project_id, folder, title, session_id)
                     VALUES (?1, 'w1', ?2, 'host-1', 'project-1', '/srv/app/some/folder', ?3, NULL)",
                )
                .unwrap();
            for i in 0..10_000_i64 {
                insert
                    .execute(rusqlite::params![
                        format!("tab-{i:05}"),
                        i,
                        format!("Tab {i}")
                    ])
                    .unwrap();
            }
        }
        tx.commit().unwrap();
    }
    let opened = open(&dir);
    let started = Instant::now();
    let tabs = futures_block(opened.store.all_tabs()).unwrap();
    let took = started.elapsed();
    assert_eq!(tabs.len(), 10_000);
    assert_eq!(tabs[0].id, "tab-00000");
    assert_eq!(tabs[9_999].id, "tab-09999");
    let budget = if cfg!(debug_assertions) {
        std::time::Duration::from_secs(2)
    } else {
        std::time::Duration::from_millis(50)
    };
    assert!(took < budget, "{took:?} against {budget:?}");
}

#[test]
fn the_layout_class_check_rejects_an_unknown_class_in_the_file() {
    let dir = Dir::new("class");
    drop(open(&dir));
    let conn = Connection::open(dir.db()).unwrap();
    let refused = conn.execute("INSERT INTO device_layouts VALUES ('tablet', '{}')", []);
    assert!(refused.is_err());
}

#[test]
fn a_restart_right_after_the_final_rename_creates_the_fresh_database() {
    let dir = Dir::new("after-rename");
    fs::create_dir_all(&dir.0).unwrap();
    // Phase 1 record, every file already moved, no state.db yet.
    write_record(&dir, 1, &[]);
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}")), garbage()).unwrap();
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}-wal")), b"wal").unwrap();
    assert!(!dir.db().exists());

    let opened = open(&dir);
    let notice = opened.notice.clone().expect("the notice is pending");
    assert_eq!(
        notice.files,
        [
            format!("state.db.broken-{STAMP}"),
            format!("state.db.broken-{STAMP}-wal")
        ]
    );
    assert_eq!(futures_block(opened.store.workspaces()).unwrap().len(), 0);
    assert_eq!(
        fs::read(dir.0.join(format!("state.db.broken-{STAMP}"))).unwrap(),
        garbage()
    );
    let record = fs::read_to_string(dir.0.join("state.db.quarantine")).unwrap();
    assert!(record.contains("\"phase\":3"), "{record}");
    assert!(record.contains(&preserved(&dir, "-wal")), "{record}");
}

#[test]
fn a_restart_after_the_fresh_database_is_created_keeps_it_and_shows_the_notice() {
    let dir = Dir::new("after-create");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.db(), garbage()).unwrap();
    {
        let opened = open(&dir);
        futures_block(opened.store.put_workspace(workspace("fresh"))).unwrap();
    }
    // The process died after the fresh database was placed and before the
    // record moved to phase 3.
    write_record(&dir, 2, &[preserved(&dir, "")]);
    let opened = open(&dir);
    assert_eq!(
        opened.notice.expect("the notice is pending").files,
        [format!("state.db.broken-{STAMP}")]
    );
    assert_eq!(
        futures_block(opened.store.workspaces()).unwrap(),
        [workspace("fresh")],
        "the committed fresh database is kept"
    );
    assert!(
        fs::read_to_string(dir.0.join("state.db.quarantine"))
            .unwrap()
            .contains("\"phase\":3")
    );
}

#[test]
fn a_restart_in_phase_two_never_reuses_a_half_built_database() {
    let dir = Dir::new("half-built");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}")), garbage()).unwrap();
    write_record(&dir, 2, &[preserved(&dir, "")]);
    // Leftovers of a crashed creation, under the temporary name only.
    fs::write(dir.0.join("state.db.creating"), garbage()).unwrap();
    fs::write(dir.0.join("state.db.creating-wal"), b"half").unwrap();

    let opened = open(&dir);
    assert!(opened.notice.is_some());
    assert_eq!(futures_block(opened.store.workspaces()).unwrap().len(), 0);
    assert!(!dir.0.join("state.db.creating").exists());
    assert!(!dir.0.join("state.db.creating-wal").exists());
}

#[test]
fn a_restart_before_the_notice_is_dismissed_returns_it_with_the_files_untouched() {
    let dir = Dir::new("before-dismiss");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.db(), garbage()).unwrap();
    fs::write(dir.0.join("state.db-wal"), b"wal bytes").unwrap();
    let first = open(&dir).notice.unwrap();
    {
        let opened = open(&dir);
        futures_block(opened.store.put_workspace(workspace("after"))).unwrap();
    }
    for _ in 0..2 {
        let opened = open(&dir);
        assert_eq!(opened.notice.as_ref(), Some(&first));
        assert_eq!(
            futures_block(opened.store.workspaces()).unwrap(),
            [workspace("after")]
        );
        assert_eq!(
            fs::read(dir.0.join(format!("state.db.broken-{STAMP}"))).unwrap(),
            garbage()
        );
        assert_eq!(
            fs::read(dir.0.join(format!("state.db.broken-{STAMP}-wal"))).unwrap(),
            b"wal bytes"
        );
    }
    let opened = open(&dir);
    futures_block(opened.store.dismiss_notice()).unwrap();
    drop(opened);
    assert!(open(&dir).notice.is_none());
    assert!(
        dir.names().iter().any(|n| n.contains("broken")),
        "dismissing deletes nothing"
    );
}

/// Bytes and modification time of `state.db` and its sidecars, and the
/// folder's file set.
type Snapshot = (Vec<String>, Vec<(String, Vec<u8>, std::time::SystemTime)>);

fn snapshot(dir: &Dir) -> Snapshot {
    let files = ["state.db", "state.db-wal", "state.db-shm"]
        .iter()
        .filter_map(|name| {
            let path = dir.0.join(name);
            let bytes = fs::read(&path).ok()?;
            let modified = fs::metadata(&path).ok()?.modified().ok()?;
            Some(((*name).to_string(), bytes, modified))
        })
        .collect();
    (dir.names(), files)
}

/// A crash image: a database whose version 99 lives only in an uncheckpointed
/// WAL. `copy` names the files to carry into `dir`.
fn crash_image(dir: &Dir, copy: &[&str]) {
    let source = Dir::new("crash-source");
    fs::create_dir_all(&source.0).unwrap();
    let conn = Connection::open(source.db()).unwrap();
    conn.pragma_update_and_check(None, "journal_mode", "WAL", |r| r.get::<_, String>(0))
        .unwrap();
    conn.pragma_update(None, "wal_autocheckpoint", 0).unwrap();
    conn.execute_batch("CREATE TABLE t (x); INSERT INTO t VALUES (1);")
        .unwrap();
    conn.pragma_update(None, "user_version", 99).unwrap();
    fs::create_dir_all(&dir.0).unwrap();
    for name in copy {
        fs::copy(source.0.join(name), dir.0.join(name)).unwrap();
    }
    drop(conn);
}

fn refuse_and_compare(dir: &Dir) {
    let before = snapshot(dir);
    for _ in 0..2 {
        assert_eq!(
            open_err(dir),
            StateError::NewerVersion {
                found: 99,
                supported: schema::latest()
            }
        );
    }
    assert_eq!(
        snapshot(dir),
        before,
        "a refused file keeps its bytes, times and file set"
    );
}

#[test]
fn a_refused_newer_version_leaves_a_crash_image_untouched() {
    let dir = Dir::new("refuse-wal-shm");
    crash_image(&dir, &["state.db", "state.db-wal", "state.db-shm"]);
    assert!(dir.0.join("state.db-wal").exists());
    refuse_and_compare(&dir);
}

#[test]
fn a_refused_newer_version_in_a_wal_without_a_shm_creates_no_shm() {
    let dir = Dir::new("refuse-wal-only");
    crash_image(&dir, &["state.db", "state.db-wal"]);
    assert!(!dir.0.join("state.db-shm").exists());
    refuse_and_compare(&dir);
    assert!(!dir.0.join("state.db-shm").exists());
}

#[test]
fn a_refused_newer_version_in_a_checkpointed_file_creates_no_sidecar() {
    let dir = Dir::new("refuse-main-only");
    seeded(&dir);
    set_version(&dir, 99);
    assert_eq!(dir.names(), ["state.db"]);
    refuse_and_compare(&dir);
    assert_eq!(dir.names(), ["state.db"]);
}

#[test]
fn the_diagnosis_copy_is_private_and_removed() {
    let scratch = files::Scratch::new().unwrap();
    let path = scratch.0.clone();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
    fs::write(path.join("state.db"), b"x").unwrap();
    drop(scratch);
    assert!(!path.exists());
}

fn aside(dir: &Dir, stamp: &str) -> PathBuf {
    dir.0.join(format!("state.db.quarantine.broken-{stamp}"))
}

#[test]
fn an_unusable_record_names_its_path_and_start_empty_moves_it_aside() {
    for (name, content) in [
        ("garbage", "{{ not json".to_string()),
        ("empty", String::new()),
        (
            "phase",
            r#"{"phase":9,"time":"20261201T000000Z","paths":[]}"#.into(),
        ),
        ("time", r#"{"phase":1,"time":"../../x","paths":[]}"#.into()),
    ] {
        let dir = Dir::new(&format!("bad-record-{name}"));
        seeded(&dir);
        fs::write(dir.0.join("state.db.quarantine"), &content).unwrap();
        let error = open_err(&dir);
        let StateError::Quarantine(text) = &error else {
            panic!("{name}: {error:?}")
        };
        assert!(
            text.contains(&dir.0.join("state.db.quarantine").display().to_string()),
            "{name}: {text}"
        );

        let opened = SqliteStateStore::start_empty(&dir.0, NOW).unwrap();
        let notice = opened.notice.clone().expect("the notice is pending");
        assert!(
            notice
                .files
                .contains(&format!("state.db.quarantine.broken-{STAMP}")),
            "{name}: {notice:?}"
        );
        assert!(
            notice.files.contains(&format!("state.db.broken-{STAMP}")),
            "the old database is preserved too: {notice:?}"
        );
        assert_eq!(fs::read_to_string(aside(&dir, STAMP)).unwrap(), content);
        assert_eq!(futures_block(opened.store.workspaces()).unwrap().len(), 0);
        drop(opened);
        assert!(
            open(&dir).notice.is_some(),
            "the notice stays until dismissed"
        );
    }
}

#[test]
fn a_garbage_record_with_no_database_still_ends_in_a_notice() {
    let dir = Dir::new("bad-record-no-db");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.0.join("state.db.quarantine"), "garbage").unwrap();
    let opened = SqliteStateStore::start_empty(&dir.0, NOW).unwrap();
    assert_eq!(
        opened.notice.unwrap().files,
        [format!("state.db.quarantine.broken-{STAMP}")]
    );
}

#[test]
fn a_phase_one_conflict_names_both_files_and_start_empty_clears_it() {
    let dir = Dir::new("both-exist");
    fs::create_dir_all(&dir.0).unwrap();
    write_record(&dir, 1, &[]);
    fs::write(dir.db(), garbage()).unwrap();
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}")), b"older").unwrap();
    let error = open_err(&dir);
    let StateError::Quarantine(text) = &error else {
        panic!("{error:?}")
    };
    assert!(text.contains(&dir.db().display().to_string()), "{text}");
    assert!(text.contains(&format!("state.db.broken-{STAMP}")), "{text}");
    assert!(!dir.0.join("state.db.creating").exists());

    let opened = SqliteStateStore::start_empty(&dir.0, NOW).unwrap();
    let notice = opened.notice.unwrap();
    assert!(
        notice
            .files
            .contains(&"state.db.broken-20261201T000001Z".to_string())
    );
    assert!(
        notice
            .files
            .contains(&format!("state.db.quarantine.broken-{STAMP}"))
    );
    assert_eq!(
        fs::read(dir.0.join(format!("state.db.broken-{STAMP}"))).unwrap(),
        b"older"
    );
    assert_eq!(
        fs::read(dir.0.join("state.db.broken-20261201T000001Z")).unwrap(),
        garbage()
    );
}

#[test]
fn a_phase_two_record_over_a_corrupt_database_names_it_and_start_empty_clears_it() {
    let dir = Dir::new("phase-two-corrupt");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}")), b"older").unwrap();
    write_record(&dir, 2, &[preserved(&dir, "")]);
    fs::write(dir.db(), garbage()).unwrap();
    let error = open_err(&dir);
    let StateError::Quarantine(text) = &error else {
        panic!("{error:?}")
    };
    assert!(text.contains(&dir.db().display().to_string()), "{text}");

    let opened = SqliteStateStore::start_empty(&dir.0, NOW).unwrap();
    assert!(opened.notice.unwrap().files.len() >= 3);
    assert_eq!(futures_block(opened.store.workspaces()).unwrap().len(), 0);
}

#[test]
fn the_notice_lists_only_names_that_exist_in_the_folder() {
    let dir = Dir::new("notice-filter");
    fs::create_dir_all(&dir.0).unwrap();
    fs::write(dir.0.join(format!("state.db.broken-{STAMP}")), garbage()).unwrap();
    write_record(
        &dir,
        3,
        &[
            preserved(&dir, ""),
            preserved(&dir, "-wal"),
            "/etc/passwd".into(),
            "../../elsewhere/secret".into(),
        ],
    );
    drop(open(&dir));
    let opened = open(&dir);
    assert_eq!(
        opened.notice.unwrap().files,
        [format!("state.db.broken-{STAMP}")]
    );
}

#[test]
fn a_stray_creation_file_is_removed_when_no_record_exists() {
    let dir = Dir::new("stray");
    seeded(&dir);
    for suffix in ["", "-wal", "-shm"] {
        fs::write(dir.0.join(format!("state.db.creating{suffix}")), b"half").unwrap();
    }
    let opened = open(&dir);
    assert!(opened.notice.is_none());
    assert!(
        dir.names().iter().all(|n| !n.contains("creating")),
        "{:?}",
        dir.names()
    );
    assert_eq!(futures_block(opened.store.workspaces()).unwrap().len(), 1);
}
