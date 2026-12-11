// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::import::{io, putty_entries};

async fn preview(dir: &Path, import: &CsvImport, book: &HostBook, limit: usize) -> CsvPreview {
    let sessions = dir.join("sessions");
    fixed_preview(import, book, Source::Putty, None, move || {
        let entries = std::fs::read_dir(sessions).map_err(|e| io(&e))?;
        putty_entries(entries, limit).map(session_rows)
    })
    .await
    .unwrap()
}

#[test]
fn local_directory_scan_counts_every_entry_and_stops_after_one_lookahead() {
    let dir = scratch("putty-scan-limit");
    std::fs::write(dir.join("Default%20Settings"), "HostName=template.example").unwrap();
    std::fs::create_dir(dir.join("directory")).unwrap();
    std::fs::write(dir.join("web"), "HostName=web.example").unwrap();
    let (hosts, omitted) = putty_entries(std::fs::read_dir(&dir).unwrap(), 3).unwrap();
    assert_eq!(hosts.len(), 1);
    assert_eq!(omitted, 0);

    let mut entries = std::fs::read_dir(&dir)
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    entries.sort_by_key(std::fs::DirEntry::file_name);
    let entries = entries
        .into_iter()
        .map(Ok)
        .chain(std::iter::once_with(|| panic!("read past the lookahead")));
    let (hosts, omitted) = putty_entries(entries, 2).unwrap();
    assert!(
        hosts.is_empty(),
        "the template and subdirectory consumed the two scan slots"
    );
    assert_eq!(omitted, 1);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn local_sessions_wait_for_confirmation_and_report_the_chosen_duplicate() {
    let dir = scratch("putty-review");
    let sessions = dir.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    for (name, text) in [
        ("Default%20Settings", "HostName=template.example"),
        ("web", "HostName=first.example"),
        (
            "%77eb",
            "HostName=ops@second.example\nPortNumber=2200\nPublicKeyFile=test.ppk\nProxyMethod=6\nProxyHost=relay.example\nProxyPassword=fixture-unused-value",
        ),
        ("db", "HostName=db.example"),
        ("legacy", "Protocol=serial"),
        ("other", "HostName=other.example"),
    ] {
        std::fs::write(sessions.join(name), text).unwrap();
    }
    let book = book_in(&dir).await;
    let import = CsvImport::default();
    let first = preview(&dir, &import, &book, 20).await;
    assert_eq!(first.rows.len(), 5);
    assert_eq!(first.omitted_rows, 0);
    import.0.lock().await.discard(first.token);
    assert!(apply(&import, &book, first.token, vec![0]).await.is_err());
    assert!(!dir.join("hosts.json").exists());

    let next = preview(&dir, &import, &book, 20).await;
    assert!(next.columns.is_empty());
    assert_eq!(next.rows.len(), 5);
    assert_eq!(next.omitted_rows, 0);
    let index = |name: &str, address: &str| {
        u32::try_from(
            next.rows
                .iter()
                .position(|r| r.name == name && r.address == address)
                .unwrap(),
        )
        .unwrap()
    };
    let web = index("web", "first.example");
    let chosen = index("web", "second.example");
    let db = index("db", "db.example");
    let legacy = index("legacy", "");
    assert!(next.rows[chosen as usize].key_omitted);
    assert_eq!(next.rows[chosen as usize].user.as_deref(), Some("ops"));
    assert_eq!(next.rows[chosen as usize].port, 2200);
    assert_eq!(
        next.rows[legacy as usize].problem.as_deref(),
        Some("a serial session, not SSH")
    );
    assert!(
        !serde_json::to_string(&next)
            .unwrap()
            .contains("fixture-unused-value")
    );
    for invalid in [vec![web, chosen], vec![legacy], vec![99]] {
        assert!(apply(&import, &book, next.token, invalid).await.is_err());
    }
    assert!(!dir.join("hosts.json").exists());

    // A source edit must not change the reviewed host; another inventory writer still wins.
    std::fs::write(sessions.join("%77eb"), "HostName=changed.example").unwrap();
    let other = Parsed::new(
        "Other",
        "fixture".into(),
        csv::hosts("Name,Host\ndb,existing.example\n"),
    );
    book_in(&dir).await.import(&other).await.unwrap();
    let done = apply(&import, &book, next.token, vec![chosen, db])
        .await
        .unwrap();
    assert_eq!(done.result.added, 1);
    assert_eq!(done.result.skipped_count, 4);
    for (at, reason) in [
        (web, "duplicate name"),
        (db, "already saved"),
        (legacy, "a serial session, not SSH"),
        (index("other", "other.example"), "not selected"),
    ] {
        assert!(
            done.result
                .skipped
                .iter()
                .any(|r| r.reason == format!("item {}: {reason}", at + 1))
        );
    }
    assert_eq!(
        done.ignored_fields,
        [format!("private key for item {} (web)", chosen + 1)]
    );
    assert!(
        apply(&import, &book, next.token, vec![chosen])
            .await
            .is_err()
    );
    let saved = book_in(&dir).await.snapshot().await;
    assert_eq!(saved.hosts().count(), 2);
    let host = saved.hosts().find(|h| h.label.as_str() == "web").unwrap();
    assert_eq!(host.address.as_str(), "second.example");
    assert_eq!(host.settings.user.as_ref().unwrap().as_str(), "ops");
    assert_eq!(host.settings.port, Some(2200));
    assert_eq!(
        host.settings.jumps.as_ref().unwrap()[0].to_string(),
        "relay.example"
    );
    assert_eq!(
        saved
            .group(host.group.as_ref().unwrap())
            .unwrap()
            .name
            .as_str(),
        "PuTTY"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn local_sessions_recheck_inherited_settings_and_report_omitted_rows() {
    let dir = scratch("putty-recheck");
    let sessions = dir.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    std::fs::write(sessions.join("inherited"), "HostName=inherited.example").unwrap();
    std::fs::write(
        sessions.join("explicit"),
        "HostName=explicit.example\nPortNumber=2244",
    )
    .unwrap();
    let book = book_in(&dir).await;
    book.edit(|inv| inv.put_group(group("p", "PuTTY", None, Some(2222))))
        .await
        .unwrap();
    let import = CsvImport::default();
    let review = preview(&dir, &import, &book, 20).await;
    assert_eq!(
        review
            .rows
            .iter()
            .find(|r| r.name == "inherited")
            .unwrap()
            .port,
        2222
    );
    book_in(&dir)
        .await
        .edit(|inv| inv.put_group(group("p", "PuTTY", None, Some(3333))))
        .await
        .unwrap();
    let done = apply(&import, &book, review.token, vec![0, 1])
        .await
        .unwrap();
    assert_eq!(done.result.added, 1);
    assert_eq!(done.result.skipped_count, 1);
    assert_eq!(done.result.skipped[0].alias, "inherited");
    assert!(
        done.result.skipped[0]
            .reason
            .contains("SSH user or port changed since preview")
    );
    let saved = book_in(&dir).await.snapshot().await;
    assert_eq!(saved.hosts().next().unwrap().label.as_str(), "explicit");

    let empty = scratch("putty-limit");
    let limited_book = book_in(&empty).await;
    let limited = preview(&dir, &import, &limited_book, 1).await;
    assert_eq!(limited.rows.len(), 1);
    assert_eq!(limited.omitted_rows, 1);
    let done = apply(&import, &limited_book, limited.token, vec![0])
        .await
        .unwrap();
    assert_eq!(done.result.added, 1);
    assert_eq!(done.omitted_rows, 1);
    std::fs::remove_dir_all(empty).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn local_sessions_cannot_be_saved_through_the_old_direct_ipc_command() {
    use serde_json::json;
    use tauri::test::{mock_builder, mock_context, noop_assets};

    // With an unavailable book even a regression cannot reach the user's session store.
    let app = mock_builder()
        .manage(Hosts::Unavailable("fixture inventory".into()))
        .manage(Home(None))
        .manage(Choosing::default())
        .invoke_handler(crate::invoke_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    let refused =
        crate::ipc_tests::call(&app, "hosts_import_from", json!({"kind":"putty"})).unwrap_err();
    assert_eq!(refused["code"], "invalid_argument");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("preview the local PuTTY sessions")
    );
}

#[cfg(windows)]
#[tokio::test]
async fn both_local_registry_stores_feed_one_review() {
    // Every registry path for this test is beneath its own temporary key.
    let root = format!(
        r"Software\Tauminus-local-import-test-{}",
        std::process::id()
    );
    let primary = format!(r"{root}\PuTTY\Sessions");
    let kitty = format!(r"{root}\KiTTY\Sessions");
    let run = async |args: &[&str]| {
        let result = tokio::process::Command::new("reg.exe")
            .args(args)
            .output()
            .await
            .unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
    };
    for (parent, value) in [(&primary, "first.example"), (&kitty, "second.example")] {
        run(&[
            "add",
            &format!(r"HKCU\{parent}\db"),
            "/v",
            "HostName",
            "/d",
            value,
            "/f",
        ])
        .await;
    }
    let dir = scratch("putty-registry");
    let book = book_in(&dir).await;
    let import = CsvImport::default();
    // The template counts towards the scan budget without becoming a candidate.
    run(&["add", &format!(r"HKCU\{primary}\Default%20Settings"), "/f"]).await;
    let paths = [primary.as_str(), kitty.as_str()];
    let (sessions, omitted) = tauminus_import::putty::read_registries(&paths, 3).unwrap();
    assert_eq!(omitted, 0);
    let (at_limit, has_more) = tauminus_import::putty::read_registries(&paths, 2).unwrap();
    assert_eq!(at_limit.len(), 1);
    assert_eq!(at_limit[0].hostname, "first.example");
    assert_eq!(has_more, 1);
    let (none, lower_bound) = tauminus_import::putty::read_registries(&paths, 0).unwrap();
    assert!(none.is_empty());
    assert_eq!(
        lower_bound, 1,
        "three source entries only need one lookahead"
    );
    run(&["delete", &format!(r"HKCU\{root}"), "/f"]).await;
    let preview = fixed_preview(&import, &book, Source::Putty, None, move || {
        Ok(session_rows((sessions, omitted)))
    })
    .await
    .unwrap();
    assert_eq!(preview.rows.len(), 2);
    assert_eq!(preview.rows[0].address, "first.example");
    assert_eq!(preview.rows[1].address, "second.example");
    assert!(
        preview
            .rows
            .iter()
            .all(|row| row.name == "db" && row.problem.is_none())
    );
    assert!(!dir.join("hosts.json").exists());
    let done = apply(&import, &book, preview.token, vec![1]).await.unwrap();
    assert_eq!(done.result.added, 1);
    assert_eq!(done.result.skipped_count, 1);
    assert_eq!(done.result.skipped[0].reason, "item 1: duplicate name");
    let saved = book_in(&dir).await.snapshot().await;
    assert_eq!(
        saved.hosts().next().unwrap().address.as_str(),
        "second.example"
    );
    std::fs::remove_dir_all(dir).unwrap();
}
