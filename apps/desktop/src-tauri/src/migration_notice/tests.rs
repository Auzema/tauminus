// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use tauminus_app::state::MemoryStateStore;
use tauminus_domain::{Group, GroupId, Host, HostId, HostName, Label, Settings};

use super::*;

fn host(id: &str, label: &str, group: Option<&str>) -> Host {
    let mut host = Host::new(
        HostId::parse(id).unwrap(),
        Label::parse(label).unwrap(),
        HostName::parse("h.test").unwrap(),
    );
    host.group = group.map(|g| GroupId::parse(g).unwrap());
    host
}

fn group(id: &str, parent: Option<&str>) -> Group {
    Group {
        id: GroupId::parse(id).unwrap(),
        name: Label::parse(&format!("{id} servers")).unwrap(),
        parent: parent.map(|p| GroupId::parse(p).unwrap()),
        settings: Settings::default(),
    }
}

fn inventory() -> Inventory {
    Inventory::new(
        vec![group("ops", None), group("eu", Some("ops"))],
        vec![
            host("web", "web 1", None),
            host("db", "db 1", Some("eu")),
            host("cache", "cache 1", Some("ops")),
        ],
    )
    .unwrap()
}

fn left(group: bool, id: &str, session: Option<&str>) -> TmuxLeftover {
    TmuxLeftover {
        owner: if group {
            LeftoverOwner::Group
        } else {
            LeftoverOwner::Host
        },
        id: id.to_owned(),
        session: session.map(str::to_owned),
        tabs: None,
    }
}

#[tokio::test]
async fn nothing_reported_and_no_row_shows_nothing_and_writes_nothing() {
    let store = MemoryStateStore::new();
    assert_eq!(show(&store, &inventory(), vec![]).await.unwrap(), None);
    assert_eq!(store.setting(ROW.to_owned()).await.unwrap(), None);
}

#[tokio::test]
async fn a_report_writes_one_row_and_the_notice_names_each_host_and_group() {
    let store = MemoryStateStore::new();
    let reported = vec![
        left(false, "web", Some("work")),
        left(true, "ops", Some("main")),
        left(false, "db", Some("")),
        left(false, "gone", Some("old")),
    ];
    let text = show(&store, &inventory(), reported).await.unwrap().unwrap();
    assert!(text.contains("web 1 (session work)"), "{text}");
    // The group counts its hosts at every depth: db under eu under ops, and cache.
    assert!(
        text.contains("group ops servers, 2 hosts (session main)"),
        "{text}"
    );
    // A host that is gone is named by its id, and one whose setting was off is not listed.
    assert!(text.contains("gone (session old)"), "{text}");
    assert!(!text.contains("db 1"), "{text}");
    // It points to the action that exists, and not to the sidebar.
    assert!(
        text.contains("command palette: Attach tmux session"),
        "{text}"
    );
    assert!(!text.contains("sidebar"), "{text}");
    // The same notice again, from the row, until it is dismissed.
    assert_eq!(
        show(&store, &inventory(), vec![]).await.unwrap().as_deref(),
        Some(text.as_str())
    );
}

#[tokio::test]
async fn a_dismissed_notice_stays_dismissed_when_the_same_old_file_reports_again() {
    let store = MemoryStateStore::new();
    show(&store, &inventory(), vec![left(false, "web", Some("work"))])
        .await
        .unwrap()
        .unwrap();
    dismiss(&store).await.unwrap();
    assert_eq!(show(&store, &inventory(), vec![]).await.unwrap(), None);
    assert_eq!(
        show(
            &store,
            &inventory(),
            vec![left(false, "web", Some("other"))]
        )
        .await
        .unwrap(),
        None
    );
    // The row is kept, so the answer survives a restart.
    assert!(store.setting(ROW.to_owned()).await.unwrap().is_some());
}

#[tokio::test]
async fn only_off_settings_leave_a_row_and_no_words() {
    let store = MemoryStateStore::new();
    let reported = vec![left(false, "web", Some("")), left(false, "db", None)];
    assert_eq!(show(&store, &inventory(), reported).await.unwrap(), None);
    assert!(store.setting(ROW.to_owned()).await.unwrap().is_some());
}

#[tokio::test]
async fn a_row_this_build_cannot_read_is_left_as_it_is() {
    let store = MemoryStateStore::new();
    store
        .put_setting(ROW.to_owned(), r#"{"v":2,"surprise":1}"#.to_owned())
        .await
        .unwrap();
    let reported = vec![left(false, "web", Some("work"))];
    assert_eq!(show(&store, &inventory(), reported).await.unwrap(), None);
    dismiss(&store).await.unwrap();
    assert_eq!(
        store.setting(ROW.to_owned()).await.unwrap().as_deref(),
        Some(r#"{"v":2,"surprise":1}"#)
    );
}
