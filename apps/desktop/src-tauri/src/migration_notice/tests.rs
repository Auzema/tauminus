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

/// A folder of this run's own, removed when it goes.
struct Folder(std::path::PathBuf);

impl Folder {
    fn new() -> Self {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!(
            "tauminus-migration-notice-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const OLD_HOSTS: &str = r#"{"version": 15,
  "groups": [{"id": "g", "name": "g", "settings": {"tmux": "work"}}],
  "hosts": [{"id": "h", "label": "h", "address": "h.test", "group": "g",
             "settings": {"tmux": "ops", "user": "root"}}]}"#;

/// What a start does: load the file, hand the report to a `Pending`.
async fn start(
    folder: &Folder,
) -> (
    Arc<JsonHostStore>,
    Pending,
    Inventory,
    tauminus_app::ports::StoreVersion,
) {
    use tauminus_app::ports::HostStore as _;
    let store = Arc::new(JsonHostStore::new(folder.0.join("hosts.json")));
    let (inventory, version) = store.load().await.unwrap();
    let pending = Pending::new(Arc::clone(&store));
    pending.set(store.take_tmux_notice());
    (store, pending, inventory, version)
}

#[tokio::test]
async fn a_failed_write_a_host_edit_and_a_restart_lose_neither_the_report_nor_the_values() {
    use tauminus_app::ports::HostStore as _;
    let folder = Folder::new();
    std::fs::write(folder.0.join("hosts.json"), OLD_HOSTS).unwrap();
    let state = MemoryStateStore::new();
    state.fail_make_durable(true);

    let (store, pending, inventory, version) = start(&folder).await;
    let held = pending.peek();
    assert_eq!(held.len(), 2);
    // The write is not durable: the read fails, and the report stays.
    assert!(show(&state, &inventory, pending.peek()).await.is_err());
    assert_eq!(pending.peek(), held);
    // A host edit saves the current format, without the old fields.
    store.save(&inventory, version).await.unwrap();
    let saved = std::fs::read_to_string(folder.0.join("hosts.json")).unwrap();
    assert!(!saved.contains("\"tmux\""), "{saved}");

    // The app restarts: the report is still there, whole.
    let (_, restarted, inventory, _) = start(&folder).await;
    assert_eq!(restarted.peek(), held);
    // The disk works again: the notice shows, with every value in it.
    state.fail_make_durable(false);
    let text = show(&state, &inventory, restarted.peek())
        .await
        .unwrap()
        .expect("the notice");
    assert!(
        text.contains("(session work)") && text.contains("(session ops)"),
        "{text}"
    );
    restarted.stored();
    // Stored for good: the next restart finds nothing to report.
    let (_, after, _, _) = start(&folder).await;
    assert_eq!(after.peek(), Vec::<TmuxLeftover>::new());
}

#[tokio::test]
async fn a_legacy_inventory_with_the_most_affected_hosts_fits_the_setting_limit() {
    use tauminus_app::state::MAX_SETTING_BYTES;
    // Every host and every group of a full inventory held a longest value.
    let session = "s".repeat(64);
    let reported: Vec<TmuxLeftover> = (0..tauminus_domain::MAX_HOSTS)
        .map(|n| {
            left(
                false,
                &format!("host-{n}-{}", "x".repeat(100)),
                Some(&session),
            )
        })
        .chain((0..tauminus_domain::MAX_GROUPS).map(|n| {
            left(
                true,
                &format!("group-{n}-{}", "y".repeat(100)),
                Some(&session),
            )
        }))
        .collect();
    let total = reported.len();
    let store = MemoryStateStore::new();
    let text = show(&store, &inventory(), reported)
        .await
        .expect("the write does not fail")
        .expect("a notice");
    let row = store.setting(ROW.to_owned()).await.unwrap().unwrap();
    assert!(row.len() <= MAX_SETTING_BYTES, "{} bytes", row.len());
    let row: Row = serde_json::from_str(&row).unwrap();
    // What does not fit is a count, and the words say so.
    assert_eq!(row.items.len() + row.more as usize, total);
    assert!(row.more > 0);
    assert!(text.contains(&format!("and {} more", row.more)), "{text}");
    // The same notice reads back from the row.
    assert_eq!(
        show(&store, &inventory(), vec![]).await.unwrap().as_deref(),
        Some(text.as_str())
    );
}

#[tokio::test]
async fn the_report_is_let_go_only_after_a_read_whose_durability_check_passed() {
    use tauminus_app::ports::HostStore as _;
    let folder = Folder::new();
    std::fs::write(folder.0.join("hosts.json"), OLD_HOSTS).unwrap();
    let sidecar = folder.0.join("hosts.json.tmux-notice.json");
    let state = MemoryStateStore::new();
    let (store, pending, inventory, version) = start(&folder).await;
    let held = pending.peek();
    // A host edit saves the current format: the sidecar now holds the report.
    store.save(&inventory, version).await.unwrap();
    assert!(sidecar.is_file());

    // The row is written but the disk cannot make it durable. The first read
    // fails; so does every later one, now that the row exists.
    state.fail_make_durable(true);
    for read_number in 1..=3 {
        assert!(
            read(&state, &inventory, &pending).await.is_err(),
            "read {read_number}"
        );
        assert_eq!(pending.peek(), held, "read {read_number}");
        assert!(sidecar.is_file(), "read {read_number}");
    }
    // The disk works: the next read passes the check and releases the report
    // once, with the sidecar.
    state.fail_make_durable(false);
    let text = read(&state, &inventory, &pending).await.unwrap();
    assert!(text.is_some_and(|t| t.contains("(session ops)")));
    assert_eq!(pending.peek(), Vec::<TmuxLeftover>::new());
    assert!(!sidecar.exists());
    // Reading again changes nothing.
    assert!(read(&state, &inventory, &pending).await.unwrap().is_some());
    assert!(!sidecar.exists());
}

#[tokio::test]
async fn entries_with_nothing_to_say_never_take_the_room_of_a_named_session() {
    use tauminus_app::state::MAX_SETTING_BYTES;
    // Groups set to off come first, thousands of them, then one host with a
    // named session.
    let mut reported: Vec<TmuxLeftover> = (0..tauminus_domain::MAX_GROUPS)
        .map(|n| left(true, &format!("group-{n}-{}", "g".repeat(100)), Some("")))
        .chain((0..9_000).map(|n| left(false, &format!("host-{n}-{}", "h".repeat(100)), None)))
        .collect();
    reported.push(left(false, "web", Some("ops")));
    let store = MemoryStateStore::new();
    let text = show(&store, &inventory(), reported)
        .await
        .unwrap()
        .expect("the named session gets its notice");
    assert!(text.contains("web 1 (session ops)"), "{text}");
    assert!(!text.contains("more"), "{text}");
    let row = store.setting(ROW.to_owned()).await.unwrap().unwrap();
    assert!(row.len() <= MAX_SETTING_BYTES, "{} bytes", row.len());
    let row: Row = serde_json::from_str(&row).unwrap();
    assert_eq!((row.items.len(), row.more), (1, 0));
}

#[tokio::test]
async fn omitted_named_sessions_after_the_budget_still_make_a_notice_with_a_count() {
    let session = "s".repeat(64);
    // Off entries first, then more named sessions than the budget holds.
    let mut reported: Vec<TmuxLeftover> = (0..500)
        .map(|n| left(true, &format!("off-{n}"), Some("")))
        .collect();
    reported.extend((0..tauminus_domain::MAX_HOSTS).map(|n| {
        left(
            false,
            &format!("host-{n}-{}", "x".repeat(100)),
            Some(&session),
        )
    }));
    let store = MemoryStateStore::new();
    let text = show(&store, &inventory(), reported)
        .await
        .unwrap()
        .expect("a notice");
    let row: Row =
        serde_json::from_str(&store.setting(ROW.to_owned()).await.unwrap().unwrap()).unwrap();
    // Every stored entry is a named session, and the count is of the named
    // ones left out: the off entries are in neither.
    assert!(row.items.iter().all(|i| i.session.is_some()));
    assert_eq!(
        row.items.len() + row.more as usize,
        tauminus_domain::MAX_HOSTS
    );
    assert!(row.more > 0);
    assert!(text.contains(&format!("and {} more", row.more)), "{text}");
}

#[tokio::test]
async fn an_inventory_with_nothing_but_off_entries_needs_no_notice_and_releases_the_report() {
    let folder = Folder::new();
    std::fs::write(
        folder.0.join("hosts.json"),
        r#"{"version": 15,
  "groups": [{"id": "g", "name": "g", "settings": {"tmux": ""}}],
  "hosts": [{"id": "h", "label": "h", "address": "h.test", "group": "g",
             "settings": {"tmuxTabs": true}}]}"#,
    )
    .unwrap();
    let state = MemoryStateStore::new();
    let (_, pending, inventory, _) = start(&folder).await;
    assert_eq!(pending.peek().len(), 2);
    assert_eq!(read(&state, &inventory, &pending).await.unwrap(), None);
    // Released, with a row that says nothing and stays out of the way.
    assert_eq!(pending.peek(), Vec::<TmuxLeftover>::new());
    let row: Row =
        serde_json::from_str(&state.setting(ROW.to_owned()).await.unwrap().unwrap()).unwrap();
    assert_eq!((row.items.len(), row.more), (0, 0));
    // The same old file read again at the next start: the row is there, so
    // nothing changes, and the report is released again.
    let (_, after, inventory, _) = start(&folder).await;
    assert_eq!(read(&state, &inventory, &after).await.unwrap(), None);
    assert_eq!(after.peek(), Vec::<TmuxLeftover>::new());
}
