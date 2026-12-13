// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::import::{io, putty_entries};

async fn preview(dir: &Path, import: &CsvImport, book: &HostBook, limit: usize) -> CsvPreview {
    let sessions = dir.join("sessions");
    fixed_preview(import, book, None, move || {
        let entries = std::fs::read_dir(sessions).map_err(|e| io(&e))?;
        putty_entries(entries, limit).map(|sessions| (Source::Putty, mapped_sessions(sessions)))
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
#[expect(
    clippy::too_many_lines,
    reason = "one preview, its confirmation and the report it saves"
)]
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
        [
            format!("private key for item {} (web)", chosen + 1),
            format!("ProxyPassword for item {} (web)", chosen + 1)
        ]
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
async fn malformed_local_putty_port_is_disabled_and_reported_on_retry() {
    let dir = scratch("putty-malformed-port");
    let sessions = dir.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    for (name, text) in [
        ("web", "HostName=web.example\nPortNumber=2222"),
        ("db", "HostName=db.example\nPortNumber=invalid"),
    ] {
        std::fs::write(sessions.join(name), text).unwrap();
    }
    let book = book_in(&dir).await;
    let import = CsvImport::default();
    let review = preview(&dir, &import, &book, 20).await;
    assert_eq!(review.rows.len(), 2);
    let db = review.rows.iter().find(|row| row.name == "db").unwrap();
    let reason = "PortNumber is not a valid port";
    assert_eq!(db.problem.as_deref(), Some(reason));
    let web = review
        .rows
        .iter()
        .position(|row| row.name == "web")
        .unwrap();
    assert!(review.rows[web].problem.is_none());

    assert!(
        apply(&import, &book, review.token, vec![0, 1])
            .await
            .is_err()
    );
    assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 0);

    let done = apply(
        &import,
        &book,
        review.token,
        vec![u32::try_from(web).unwrap()],
    )
    .await
    .unwrap();
    assert_eq!(done.result.added, 1);
    assert_eq!(done.result.skipped_count, 1);
    assert_eq!(done.result.skipped[0].alias, "db");
    assert_eq!(
        done.result.skipped[0].reason,
        format!("item {}: {reason}", db.source_item)
    );
    let saved = book_in(&dir).await.snapshot().await;
    assert_eq!(saved.hosts().count(), 1);
    let host = saved.hosts().next().unwrap();
    assert_eq!(host.label.as_str(), "web");
    assert_eq!(host.address.as_str(), "web.example");
    assert_eq!(host.settings.port, Some(2222));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn picked_registry_export_reports_unreadable_ports_and_retries_only_the_valid_row() {
    let dir = scratch("putty-export-port");
    let export = dir.join("sessions.reg");
    let binary = "de,ad,be,ef";
    std::fs::write(
        &export,
        format!(
            r#"Windows Registry Editor Version 5.00

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\db]
"HostName"="db.example"
"portnumber"=hex:{binary}

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\jump]
"HostName"="jump.example"
"ProxyMethod"=dword:00000006
"ProxyHost"="bastion.example"
"ProxyPort"=hex:{binary}

[HKEY_CURRENT_USER\Software\SimonTatham\PuTTY\Sessions\web]
"HostName"="web.example"
"PortNumber"=dword:000008ae
"ProxyPort"=hex:{binary}
"#
        ),
    )
    .unwrap();
    let book = book_in(&dir).await;
    let import = CsvImport::default();
    let review = fixed_preview(&import, &book, None, move || {
        session_rows(ImportKind::PuttyExport, &export, Path::new("."))
    })
    .await
    .unwrap();
    assert_eq!(review.rows.len(), 3);
    let web = review
        .rows
        .iter()
        .position(|row| row.name == "web")
        .unwrap();
    assert!(review.rows[web].problem.is_none());
    assert!(!serde_json::to_string(&review).unwrap().contains(binary));
    assert!(
        apply(&import, &book, review.token, vec![0, 1, 2])
            .await
            .is_err()
    );
    assert!(!dir.join("hosts.json").exists());

    let saved = apply(
        &import,
        &book,
        review.token,
        vec![u32::try_from(web).unwrap()],
    )
    .await
    .unwrap();
    assert_eq!(saved.result.added, 1);
    assert_eq!(saved.result.skipped_count, 2);
    for (name, field) in [("db", "PortNumber"), ("jump", "ProxyPort")] {
        let row = review.rows.iter().find(|row| row.name == name).unwrap();
        let reason = format!("{field} is not a valid port");
        assert_eq!(row.problem.as_deref(), Some(reason.as_str()));
        let skipped = saved
            .result
            .skipped
            .iter()
            .find(|item| item.alias == name)
            .unwrap();
        assert_eq!(
            skipped.reason,
            format!("item {}: {reason}", row.source_item)
        );
    }
    assert!(!serde_json::to_string(&saved).unwrap().contains(binary));
    let persisted = book_in(&dir).await.snapshot().await;
    assert_eq!(persisted.hosts().count(), 1);
    let host = persisted.hosts().next().unwrap();
    assert_eq!(host.address.as_str(), "web.example");
    assert_eq!(host.settings.port, Some(2222));
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn switching_from_local_putty_to_a_registry_export_retires_the_local_selection() {
    let dir = scratch("putty-switch-source");
    let sessions = dir.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    std::fs::write(sessions.join("db"), "HostName=local.example\n").unwrap();
    let export = dir.join("sessions.reg");
    std::fs::write(
        &export,
        "Windows Registry Editor Version 5.00\n\n[HKEY_CURRENT_USER\\Software\\SimonTatham\\PuTTY\\Sessions\\db]\n\"HostName\"=\"picked.example\"\n",
    )
    .unwrap();
    let book = book_in(&dir).await;
    let import = CsvImport::default();
    let local = preview(&dir, &import, &book, 20).await;
    assert_eq!(local.rows[0].address, "local.example");
    let picked = fixed_preview(&import, &book, None, move || {
        session_rows(ImportKind::PuttyExport, &export, Path::new("."))
    })
    .await
    .unwrap();
    assert_eq!(picked.rows[0].address, "picked.example");
    assert!(apply(&import, &book, local.token, vec![0]).await.is_err());
    assert!(!dir.join("hosts.json").exists());
    let saved = apply(&import, &book, picked.token, vec![0]).await.unwrap();
    assert_eq!(saved.result.added, 1);
    let inventory = book_in(&dir).await.snapshot().await;
    let addresses: Vec<_> = inventory
        .hosts()
        .map(|host| host.address.as_str())
        .collect();
    assert_eq!(addresses, ["picked.example"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn identical_local_sessions_show_the_route_that_will_be_saved() {
    let dir = scratch("putty-duplicate-routes");
    let sessions = dir.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    let endpoint = "HostName=db.example\nUserName=deploy\nPortNumber=2200";
    std::fs::write(sessions.join("db"), endpoint).unwrap();
    std::fs::write(
        sessions.join("%64b"),
        format!(
            "{endpoint}\nProxyMethod=6\nProxyHost=relay.example\nProxyUsername=ops\nProxyPort=2222"
        ),
    )
    .unwrap();
    let book = book_in(&dir).await;
    let import = CsvImport::default();
    let review = preview(&dir, &import, &book, 20).await;
    let wire = serde_json::to_value(&review).unwrap();
    let rows = wire["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert_eq!(row["name"], "db");
        assert_eq!(row["address"], "db.example");
        assert_eq!(row["user"], "deploy");
        assert_eq!(row["port"], 2200);
        assert_eq!(row.get("transport"), Some(&serde_json::Value::Null));
    }
    let jumped = rows
        .iter()
        .position(|row| row["jumps"] == serde_json::json!(["ops@relay.example:2222"]))
        .unwrap();
    assert_eq!(rows[1 - jumped]["jumps"], serde_json::json!([]));
    let done = apply(
        &import,
        &book,
        review.token,
        vec![u32::try_from(jumped).unwrap()],
    )
    .await
    .unwrap();
    assert_eq!(done.result.added, 1);
    let inventory = book_in(&dir).await.snapshot().await;
    let host = inventory.hosts().next().unwrap();
    assert_eq!(
        host.settings.jumps.as_ref().unwrap()[0].to_string(),
        "ops@relay.example:2222"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_changed_inherited_putty_jump_requires_a_fresh_preview_for_the_whole_selection() {
    use tauminus_domain::Hop;

    let dir = scratch("putty-route-changed");
    let sessions = dir.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    std::fs::write(sessions.join("inherited"), "HostName=inherited.example").unwrap();
    std::fs::write(
        sessions.join("fixed"),
        "HostName=fixed.example\nProxyMethod=6\nProxyHost=fixed-hop.example",
    )
    .unwrap();
    let book = book_in(&dir).await;
    let with_hop = |hop: &str| {
        let mut parent = group("putty", "PuTTY", None, None);
        parent.settings.jumps = Some(vec![Hop::parse(hop).unwrap()]);
        parent
    };
    book.edit(|inv| inv.put_group(with_hop("before.example")))
        .await
        .unwrap();
    let import = CsvImport::default();
    let first = preview(&dir, &import, &book, 20).await;
    let hops = |review: &CsvPreview, name: &str| {
        review
            .rows
            .iter()
            .find(|row| row.name == name)
            .unwrap()
            .jumps
            .clone()
    };
    assert_eq!(hops(&first, "inherited"), ["before.example"]);
    assert_eq!(hops(&first, "fixed"), ["fixed-hop.example"]);

    book_in(&dir)
        .await
        .edit(|inv| inv.put_group(with_hop("after.example")))
        .await
        .unwrap();
    let before_apply = std::fs::read(dir.join("hosts.json")).unwrap();
    let error = apply(&import, &book, first.token, vec![0, 1])
        .await
        .err()
        .unwrap();
    assert!(
        error
            .message
            .contains("SSH jump route changed since preview")
    );
    assert_eq!(std::fs::read(dir.join("hosts.json")).unwrap(), before_apply);
    assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 0);

    let fresh = preview(&dir, &import, &book, 20).await;
    assert_eq!(hops(&fresh, "inherited"), ["after.example"]);
    assert_eq!(hops(&fresh, "fixed"), ["fixed-hop.example"]);
    let saved = apply(&import, &book, fresh.token, vec![0, 1])
        .await
        .unwrap();
    assert_eq!(saved.result.added, 2);
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn inherited_putty_proxies_are_rechecked_in_full_and_shown_without_commands() {
    use tauminus_domain::{HostName, Route};

    let dir = scratch("putty-inherited-proxy");
    let sessions = dir.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    std::fs::write(sessions.join("inherited"), "HostName=inherited.example").unwrap();
    std::fs::write(
        sessions.join("fixed"),
        "HostName=fixed.example\nProxyMethod=6\nProxyHost=fixed-hop.example",
    )
    .unwrap();
    let book = book_in(&dir).await;
    let writer = book_in(&dir).await;
    let mut root = group("putty", "PuTTY", None, None);
    root.settings.route = Some(Route::Direct);
    writer
        .edit(|inv| inv.put_group(root.clone()))
        .await
        .unwrap();
    let import = CsvImport::default();
    let mut review = preview(&dir, &import, &book, 20).await;
    assert!(review.rows.iter().all(|row| row.transport.is_none()));

    for (route, label) in [
        (
            Route::Socks5 {
                host: HostName::parse("proxy.example").unwrap(),
                port: 1080,
            },
            "SOCKS5 proxy.example:1080",
        ),
        (
            Route::ProxyCommand("fixture-proxy synthetic-private-one %h %p".into()),
            "Proxy command",
        ),
        (
            Route::ProxyCommand("fixture-proxy synthetic-private-two %h %p".into()),
            "Proxy command",
        ),
    ] {
        root.settings.route = Some(route);
        writer
            .edit(|inv| inv.put_group(root.clone()))
            .await
            .unwrap();
        let before = std::fs::read(dir.join("hosts.json")).unwrap();
        let error = apply(&import, &book, review.token, vec![0, 1])
            .await
            .err()
            .unwrap();
        assert!(error.message.contains("route changed since preview"));
        assert_eq!(std::fs::read(dir.join("hosts.json")).unwrap(), before);

        review = preview(&dir, &import, &book, 20).await;
        let public = serde_json::to_value(&review).unwrap();
        let rows = public["rows"].as_array().unwrap();
        let inherited = rows.iter().find(|r| r["name"] == "inherited").unwrap();
        assert_eq!(inherited["jumps"], serde_json::json!([]));
        assert_eq!(inherited["transport"], label);
        let fixed = rows.iter().find(|r| r["name"] == "fixed").unwrap();
        assert_eq!(fixed["jumps"], serde_json::json!(["fixed-hop.example"]));
        assert_eq!(fixed.get("transport"), Some(&serde_json::Value::Null));
        assert!(!public.to_string().contains("synthetic-private"));
    }
    let done = apply(&import, &book, review.token, vec![0, 1])
        .await
        .unwrap();
    assert_eq!(done.result.added, 2);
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
fn every_session_source_requires_preview_through_the_old_direct_ipc_command() {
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
    for kind in ["putty", "puttyExport", "secureCrt", "csv", "mobaXterm"] {
        let refused =
            crate::ipc_tests::call(&app, "hosts_import_from", json!({"kind":kind})).unwrap_err();
        assert_eq!(refused["code"], "invalid_argument");
        assert!(refused["message"].as_str().unwrap().contains("preview"));
    }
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
    assert_eq!(none, Vec::<ConfigHost>::new());
    assert_eq!(
        lower_bound, 1,
        "three source entries only need one lookahead"
    );
    run(&["delete", &format!(r"HKCU\{root}"), "/f"]).await;
    let preview = fixed_preview(&import, &book, None, move || {
        Ok((Source::Putty, mapped_sessions((sessions, omitted))))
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

#[tokio::test]
async fn local_proxy_password_omission_is_reported_only_by_name_for_saved_sessions() {
    const MARKER: &str = "synthetic-saved-field-canary";
    let dir = scratch("putty-proxy-password");
    let sessions = dir.join("sessions");
    std::fs::create_dir(&sessions).unwrap();
    for (name, setting) in [
        ("kept", format!("ProxyPassword={MARKER}")),
        ("skipped", format!("ProxyPassword={MARKER}")),
        ("empty", "ProxyPassword=".into()),
        ("plain", String::new()),
    ] {
        std::fs::write(
            sessions.join(name),
            format!("HostName={name}.example\nProxyMethod=6\nProxyHost=relay.example\n{setting}\n"),
        )
        .unwrap();
    }
    let book = book_in(&dir).await;
    let import = CsvImport::default();
    let review = preview(&dir, &import, &book, 20).await;
    let public = serde_json::to_value(&review).unwrap();
    assert!(!public.to_string().contains(MARKER));
    assert!(!dir.join("hosts.json").exists());
    let mut selected = Vec::new();
    let mut expected = String::new();
    for (at, row) in review.rows.iter().enumerate() {
        assert!(!row.key_omitted);
        let configured = matches!(row.name.as_str(), "kept" | "skipped");
        assert_eq!(public["rows"][at]["proxyPasswordOmitted"], configured);
        if row.name != "skipped" {
            selected.push(u32::try_from(at).unwrap());
        }
        if row.name == "kept" {
            expected = format!("ProxyPassword for item {} (kept)", row.source_item);
        }
    }
    let done = apply(&import, &book, review.token, selected).await.unwrap();
    assert_eq!(done.result.added, 3);
    assert_eq!(done.result.skipped_count, 1);
    assert_eq!(done.ignored_fields, [expected]);
    assert!(!serde_json::to_string(&done).unwrap().contains(MARKER));
    let stored = std::fs::read_to_string(dir.join("hosts.json")).unwrap();
    assert!(!stored.contains(MARKER) && !stored.contains("ProxyPassword"));
    let saved = book_in(&dir).await.snapshot().await;
    assert_eq!(saved.hosts().count(), 3);
    assert!(
        saved
            .hosts()
            .all(|host| host.settings.jumps.as_ref().unwrap()[0].to_string() == "relay.example")
    );
    std::fs::remove_dir_all(dir).unwrap();
}
