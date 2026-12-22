// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use tauminus_app::state::MemoryStateStore;
use tauminus_domain::{Group, GroupId, Host, HostId, HostName, Label, Settings};

use super::*;

/// A read of `reported` as the first report (generation 1), for the words.
async fn show(
    store: &dyn StateStore,
    inventory: &Inventory,
    reported: Vec<TmuxLeftover>,
) -> Result<Option<String>, CommandError> {
    let report = (!reported.is_empty()).then_some(TmuxReport {
        identity: "a".into(),
        generation: 1,
        items: reported,
    });
    show_report(store, inventory, report.as_ref())
        .await
        .map(|s| s.text)
}

fn token(generation: u64, identity: &str) -> Token {
    Token {
        generation,
        identity: identity.to_owned(),
    }
}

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
    // It says how to reach them, and not through the sidebar.
    assert!(
        text.ends_with("Open a terminal on the host to attach to one."),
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
    dismiss(&store, Some(token(1, "a"))).await.unwrap();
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
async fn a_dismissal_is_for_the_report_that_was_shown_and_is_durable() {
    let store = MemoryStateStore::new();
    let first = TmuxReport {
        identity: "a".into(),
        generation: 1,
        items: vec![left(false, "web", Some("work"))],
    };
    show_report(&store, &inventory(), Some(&first))
        .await
        .unwrap();
    // A newer report replaces the row before the person dismisses what they saw.
    let second = TmuxReport {
        identity: "b".into(),
        generation: 2,
        items: vec![left(false, "web", Some("later"))],
    };
    let text = show_report(&store, &inventory(), Some(&second))
        .await
        .unwrap()
        .text
        .expect("the newer notice");
    assert!(text.contains("later"), "{text}");
    dismiss(&store, Some(token(1, "a"))).await.unwrap();
    let still = show_report(&store, &inventory(), None).await.unwrap().text;
    assert_eq!(
        still.as_deref(),
        Some(text.as_str()),
        "the unseen one stays"
    );
    // Nothing shown, nothing dismissed.
    dismiss(&store, None).await.unwrap();
    assert!(
        show_report(&store, &inventory(), None)
            .await
            .unwrap()
            .text
            .is_some()
    );
    // The row it names is dismissed, and only once that is durable.
    store.fail_make_durable(true);
    assert!(dismiss(&store, Some(token(2, "b"))).await.is_err());
    store.fail_make_durable(false);
    dismiss(&store, Some(token(2, "b"))).await.unwrap();
    assert_eq!(
        show_report(&store, &inventory(), None).await.unwrap().text,
        None
    );
}

#[tokio::test]
async fn a_report_from_a_later_reload_of_the_hosts_file_is_surfaced() {
    use tauminus_app::ports::HostStore as _;
    let folder = Folder::new();
    std::fs::write(folder.0.join("hosts.json"), OLD_HOSTS).unwrap();
    let (store, pending, _, _) = start(&folder).await;
    let first = pending.peek().expect("the start's report");
    // Another process writes an older file again, with other values; this one
    // reloads it.
    std::fs::write(
        folder.0.join("hosts.json"),
        OLD_HOSTS.replace("\"ops\"", "\"later\""),
    )
    .unwrap();
    store.load().await.unwrap();
    let again = pending.peek().expect("the later report");
    assert!(again.generation > first.generation);
    assert!(
        again
            .items
            .iter()
            .any(|i| i.session.as_deref() == Some("later"))
    );
}

/// One window's turn: it reads the notice and, when it shows words, the
/// person dismisses them.
async fn read_and_dismiss(
    db: &MemoryStateStore,
    inventory: &Inventory,
    pending: &Pending,
) -> Option<String> {
    let shown = read(db, inventory, pending).await.unwrap();
    if let Some(notice) = &shown {
        dismiss(db, Some(notice.reference().token().unwrap()))
            .await
            .unwrap();
    }
    shown.map(|n| n.text)
}

#[tokio::test]
async fn a_dismissed_notice_stays_dismissed_when_the_same_old_file_is_read_again() {
    let folder = Folder::new();
    std::fs::write(folder.0.join("hosts.json"), OLD_HOSTS).unwrap();
    let db = MemoryStateStore::new();
    let (_, pending, inventory, _) = start(&folder).await;
    assert!(read_and_dismiss(&db, &inventory, &pending).await.is_some());
    // Quit without saving the host file, and open again, three times, each
    // process with a later clock than the one before.
    for _ in 0..3 {
        tokio::time::sleep(std::time::Duration::from_millis(3)).await;
        let (_, again, inventory, _) = start(&folder).await;
        assert_eq!(read(&db, &inventory, &again).await.unwrap(), None);
        // The report is let go: nothing waits beside the file for it.
        assert_eq!(again.peek(), None);
    }
}

#[tokio::test]
async fn another_state_of_the_old_file_after_a_dismissal_is_shown() {
    let folder = Folder::new();
    std::fs::write(folder.0.join("hosts.json"), OLD_HOSTS).unwrap();
    let db = MemoryStateStore::new();
    let (_, pending, inventory, _) = start(&folder).await;
    assert!(read_and_dismiss(&db, &inventory, &pending).await.is_some());
    // Another host was edited before the save: its value differs.
    std::fs::write(
        folder.0.join("hosts.json"),
        OLD_HOSTS.replace("\"ops\"", "\"later\""),
    )
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    let (_, changed, inventory, _) = start(&folder).await;
    let notice = read(&db, &inventory, &changed)
        .await
        .unwrap()
        .expect("shown");
    assert!(notice.text.contains("later"), "{}", notice.text);
    // And that one, dismissed, stays dismissed for its own state.
    dismiss(&db, Some(notice.reference().token().unwrap()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    let (_, third, inventory, _) = start(&folder).await;
    assert_eq!(read(&db, &inventory, &third).await.unwrap(), None);
}

#[tokio::test]
async fn two_processes_that_read_the_same_old_file_share_one_dismissal() {
    let folder = Folder::new();
    std::fs::write(folder.0.join("hosts.json"), OLD_HOSTS).unwrap();
    let db = MemoryStateStore::new();
    let (_, first, first_inventory, _) = start(&folder).await;
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    let (_, second, second_inventory, _) = start(&folder).await;
    // The second process read the file later, so its generation is newer.
    assert!(second.peek().unwrap().generation > first.peek().unwrap().generation);
    assert_eq!(
        second.peek().unwrap().identity,
        first.peek().unwrap().identity
    );
    assert!(
        read_and_dismiss(&db, &first_inventory, &first)
            .await
            .is_some()
    );
    assert_eq!(read(&db, &second_inventory, &second).await.unwrap(), None);
    assert_eq!(second.peek(), None);
    // The other order: the later reader dismisses, the earlier one stays quiet.
    let db = MemoryStateStore::new();
    let (_, a, a_inventory, _) = start(&folder).await;
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    let (_, b, b_inventory, _) = start(&folder).await;
    assert!(read_and_dismiss(&db, &b_inventory, &b).await.is_some());
    assert_eq!(read(&db, &a_inventory, &a).await.unwrap(), None);
}

fn report(identity: &str, generation: u64, session: &str) -> TmuxReport {
    TmuxReport {
        identity: identity.into(),
        generation,
        items: vec![left(false, "web", Some(session))],
    }
}

#[tokio::test]
async fn a_dismissal_never_overwrites_a_report_stored_between_its_read_and_its_write() {
    let db = MemoryStateStore::new();
    let a = report("a", 1, "work");
    let seen = show_report(&db, &inventory(), Some(&a)).await.unwrap();
    assert!(seen.text.is_some());
    // Report B is stored by another reload after the dismissal read the row
    // and before it writes.
    let b = row_of(&report("b", 2, "later"));
    db.after_next_setting_read(move |settings| {
        settings.insert(ROW.to_owned(), encode(&b));
    });
    dismiss(&db, seen.row.clone()).await.unwrap();
    // B is still there, pending, and shows.
    let row: Row =
        serde_json::from_str(&db.setting(ROW.to_owned()).await.unwrap().unwrap()).unwrap();
    assert_eq!((row.identity.as_str(), row.state), ("b", RowState::Pending));
    let text = show_report(&db, &inventory(), None).await.unwrap().text;
    assert!(text.is_some_and(|t| t.contains("later")));
}

#[tokio::test]
async fn a_replacement_never_overwrites_a_dismissal_made_between_its_read_and_its_write() {
    let db = MemoryStateStore::new();
    let a = report("a", 1, "work");
    let seen = show_report(&db, &inventory(), Some(&a)).await.unwrap();
    // The person dismisses A after a reload read the row and before it
    // writes B: B must still end up stored, and A's dismissal must not be
    // taken for B's.
    let mut dismissed = row_of(&a);
    dismissed.state = RowState::Dismissed;
    db.after_next_setting_read(move |settings| {
        settings.insert(ROW.to_owned(), encode(&dismissed));
    });
    let b = report("b", 2, "later");
    let shown = show_report(&db, &inventory(), Some(&b)).await.unwrap();
    assert!(shown.text.is_some_and(|t| t.contains("later")), "B shows");
    // The dismissal of A, made now, is for A only.
    dismiss(&db, seen.row).await.unwrap();
    let row: Row =
        serde_json::from_str(&db.setting(ROW.to_owned()).await.unwrap().unwrap()).unwrap();
    assert_eq!((row.identity.as_str(), row.state), ("b", RowState::Pending));
}

#[derive(Clone, Copy, Debug)]
enum Move {
    ReadA,
    ReadB,
    /// State A read again later: same identity, newer generation.
    ReadAAgain,
    /// The backend stores B, and its reply never reaches the window that
    /// shows A: no window saw B.
    StoreBUnseen,
    DismissA,
    DismissB,
    /// A dismissal of what A's window saw, with B stored between its read and
    /// its write.
    DismissAWhileBIsStored,
}

const MOVES: [Move; 7] = [
    Move::ReadA,
    Move::ReadB,
    Move::ReadAAgain,
    Move::StoreBUnseen,
    Move::DismissA,
    Move::DismissB,
    Move::DismissAWhileBIsStored,
];

/// The rule, written apart from the code: what the row holds after a move.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Model {
    row: Option<(String, u64, bool)>,
}

impl Model {
    fn read(&mut self, identity: &str, generation: u64) {
        self.row = match self.row.take() {
            None => Some((identity.to_owned(), generation, false)),
            Some(row) if row.0 == identity => Some(row),
            Some(row) if generation > row.1 => Some((identity.to_owned(), generation, false)),
            row => row,
        };
    }

    fn dismiss(&mut self, seen: Option<&(String, u64)>) {
        if let (Some(row), Some(seen)) = (&mut self.row, seen)
            && row.0 == seen.0
            && row.1 == seen.1
        {
            row.2 = true;
        }
    }
}

async fn run_moves(moves: &[Move]) {
    let db = MemoryStateStore::new();
    let mut model = Model { row: None };
    // What each window last saw shown, as the row it saw.
    let mut seen_a: Option<Token> = None;
    let mut seen_b: Option<Token> = None;
    let label = format!("{moves:?}");
    let as_pair = |t: &Option<Token>| t.as_ref().map(|t| (t.identity.clone(), t.generation));
    for mv in moves {
        match mv {
            Move::ReadA | Move::ReadAAgain | Move::ReadB => {
                let (identity, generation, session) = match mv {
                    Move::ReadA => ("a", 1, "work"),
                    Move::ReadAAgain => ("a", 3, "work"),
                    _ => ("b", 2, "later"),
                };
                let reported = report(identity, generation, session);
                let shown = show_report(&db, &inventory(), Some(&reported))
                    .await
                    .unwrap();
                model.read(identity, generation);
                if shown.text.is_some() {
                    if identity == "a" {
                        seen_a = shown.row;
                    } else {
                        seen_b = shown.row;
                    }
                }
            }
            Move::StoreBUnseen => {
                // The row changes, and the window that shows A is not told.
                let b = report("b", 2, "later");
                show_report(&db, &inventory(), Some(&b)).await.unwrap();
                model.read("b", 2);
            }
            Move::DismissA => {
                dismiss(&db, seen_a.clone()).await.unwrap();
                model.dismiss(as_pair(&seen_a).as_ref());
            }
            Move::DismissB => {
                dismiss(&db, seen_b.clone()).await.unwrap();
                model.dismiss(as_pair(&seen_b).as_ref());
            }
            Move::DismissAWhileBIsStored => {
                // Another reload stores B in the gap, as a replacement does:
                // only over an older row of another state.
                // A window that saw nothing dismisses nothing and reads nothing,
                // so there is no gap to store into.
                let stored =
                    seen_a.is_some() && model.row.as_ref().is_none_or(|r| r.0 != "b" && 2 > r.1);
                let b = row_of(&report("b", 2, "later"));
                db.after_next_setting_read(move |settings| {
                    if stored {
                        settings.insert(ROW.to_owned(), encode(&b));
                    }
                });
                dismiss(&db, seen_a.clone()).await.unwrap();
                if stored {
                    model.row = Some(("b".to_owned(), 2, false));
                } else {
                    model.dismiss(as_pair(&seen_a).as_ref());
                }
            }
        }
        let row = db
            .setting(ROW.to_owned())
            .await
            .unwrap()
            .and_then(|t| serde_json::from_str::<Row>(&t).ok())
            .map(|r| (r.identity, r.generation, r.state == RowState::Dismissed));
        assert_eq!(row, model.row, "{label}: after {mv:?}");
    }
}

#[tokio::test]
async fn every_sequence_of_five_reads_dismissals_and_stores_matches_the_rule() {
    let mut frontier: Vec<Vec<Move>> = vec![vec![]];
    let mut checked = 0_usize;
    for _length in 1..=5 {
        let mut next = Vec::new();
        for prefix in &frontier {
            for mv in MOVES {
                let mut sequence = prefix.clone();
                sequence.push(mv);
                // oxlint-disable-next-line no-await-in-loop -- one sequence at a time
                run_moves(&sequence).await;
                checked += 1;
                next.push(sequence);
            }
        }
        frontier = next;
    }
    assert_eq!(checked, (1..=5).map(|n| 7_usize.pow(n)).sum::<usize>());
}

#[tokio::test]
async fn dismissing_the_notice_on_screen_never_dismisses_one_stored_after_it() {
    let folder = Folder::new();
    std::fs::write(folder.0.join("hosts.json"), OLD_HOSTS).unwrap();
    let db = MemoryStateStore::new();
    let (store, pending, inventory, _) = start(&folder).await;
    // The view shows A.
    let a = read(&db, &inventory, &pending).await.unwrap().expect("A");
    // A host reload stores B, and B's reply is still on its way: no window
    // has it, and the backend keeps nothing that says which notice was shown.
    std::fs::write(
        folder.0.join("hosts.json"),
        OLD_HOSTS.replace("\"ops\"", "\"later\""),
    )
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
    {
        use tauminus_app::ports::HostStore as _;
        store.load().await.unwrap();
    }
    let b = read(&db, &inventory, &pending)
        .await
        .unwrap()
        .expect("B stored");
    assert!(b.text.contains("later"));
    // The person dismisses the A they see, with A's identity.
    dismiss(&db, Some(a.reference().token().unwrap()))
        .await
        .unwrap();
    // B stays pending, and the next read shows it, and after a restart too.
    let again = read(&db, &inventory, &pending)
        .await
        .unwrap()
        .expect("B shows next");
    assert_eq!(again.identity, b.identity);
    let (_, restarted, inventory, _) = start(&folder).await;
    let after = read(&db, &inventory, &restarted)
        .await
        .unwrap()
        .expect("still B");
    assert_eq!(after.identity, b.identity);
    // The notice on screen, dismissed with its own identity, goes.
    dismiss(&db, Some(again.reference().token().unwrap()))
        .await
        .unwrap();
    assert_eq!(read(&db, &inventory, &restarted).await.unwrap(), None);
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
    dismiss(&store, Some(token(1, "a"))).await.unwrap();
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
    pending.set(store.take_tmux_report());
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
    assert_eq!(held.as_ref().map(|r| r.items.len()), Some(2));
    // The write is not durable: the read fails, and the report stays.
    assert!(
        show_report(&state, &inventory, pending.peek().as_ref())
            .await
            .is_err()
    );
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
    let text = show_report(&state, &inventory, restarted.peek().as_ref())
        .await
        .unwrap()
        .text
        .expect("the notice");
    assert!(
        text.contains("(session work)") && text.contains("(session ops)"),
        "{text}"
    );
    restarted.stored(held.as_ref().unwrap().generation);
    // Stored for good: the next restart finds nothing to report.
    let (_, after, _, _) = start(&folder).await;
    assert_eq!(after.peek(), None);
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
    assert!(text.is_some_and(|t| t.text.contains("(session ops)")));
    assert_eq!(pending.peek(), None);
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
    assert_eq!(pending.peek().map(|r| r.items.len()), Some(2));
    assert_eq!(read(&state, &inventory, &pending).await.unwrap(), None);
    // Released, with a row that says nothing and stays out of the way.
    assert_eq!(pending.peek(), None);
    let row: Row =
        serde_json::from_str(&state.setting(ROW.to_owned()).await.unwrap().unwrap()).unwrap();
    assert_eq!((row.items.len(), row.more), (0, 0));
    // The same old file read again at the next start: the row is there, so
    // nothing changes, and the report is released again.
    let (_, after, inventory, _) = start(&folder).await;
    assert_eq!(read(&state, &inventory, &after).await.unwrap(), None);
    assert_eq!(after.peek(), None);
}

/// One app process: its store, the report it took at start, and what it
/// loaded of the host file.
struct Process {
    store: Arc<JsonHostStore>,
    pending: Pending,
    inventory: Inventory,
    version: tauminus_app::ports::StoreVersion,
}

impl Process {
    async fn start(folder: &Folder, clock: &'static std::sync::atomic::AtomicU64) -> Self {
        use tauminus_app::ports::HostStore as _;
        let store = Arc::new(
            JsonHostStore::new(folder.0.join("hosts.json"))
                .with_clock(move || clock.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1),
        );
        let (inventory, version) = store.load().await.unwrap();
        let pending = Pending::new(Arc::clone(&store));
        pending.set(store.take_tmux_report());
        Self {
            store,
            pending,
            inventory,
            version,
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Step {
    SaveA,
    SaveAFailsAfterTheSidecar,
    ReloadA,
    PersistA,
    SaveB,
    SaveBFailsAfterTheSidecar,
    /// B dies and a new process starts in its place: what it held in memory
    /// is gone, and what it left beside the file is all there is.
    RestartB,
    DatabaseUp,
}

const STEPS: [Step; 8] = [
    Step::SaveA,
    Step::SaveAFailsAfterTheSidecar,
    Step::ReloadA,
    Step::PersistA,
    Step::SaveB,
    Step::SaveBFailsAfterTheSidecar,
    Step::RestartB,
    Step::DatabaseUp,
];

/// A sequence of steps over two processes and a notice database, checked
/// against the rule that decides ownership: the newest generation's report is
/// never lost, and never let go before a row of at least its generation is
/// durable.
#[expect(
    clippy::too_many_lines,
    reason = "one table of steps and the rule after each"
)]
async fn run_sequence(steps: &[Step], clock: &'static std::sync::atomic::AtomicU64) {
    use tauminus_app::ports::HostStore as _;
    let folder = Folder::new();
    let path = folder.0.join("hosts.json");
    let legacy = |name: &str| {
        format!(
            r#"{{"version": 15, "groups": [], "hosts": [{{"id": "h", "label": "h", "address": "h.test", "settings": {{"tmux": "{name}"}}}}]}}"#
        )
    };
    // Process A read the older file; the file then changed to newer values and
    // process B read those: B holds the newest generation.
    std::fs::write(&path, legacy("older")).unwrap();
    let mut a = Process::start(&folder, clock).await;
    std::fs::write(&path, legacy("newer")).unwrap();
    let mut b = Process::start(&folder, clock).await;
    let newest = b.pending.peek().expect("b read the newer file").generation;
    assert!(a.pending.peek().unwrap().generation < newest);
    // The database is down until a step brings it up.
    let db = MemoryStateStore::new();
    db.fail_make_durable(true);
    let mut up = false;
    let label = format!("{steps:?}");
    for step in steps {
        match step {
            Step::SaveA => {
                if let Ok(next) = a.store.save(&a.inventory, a.version).await {
                    a.version = next;
                }
            }
            Step::SaveAFailsAfterTheSidecar => {
                a.store.fail_host_write_after_sidecar(true);
                let _ = a.store.save(&a.inventory, a.version).await;
                a.store.fail_host_write_after_sidecar(false);
            }
            Step::ReloadA => {
                let (inventory, version) = a.store.load().await.unwrap();
                (a.inventory, a.version) = (inventory, version);
            }
            Step::SaveB => {
                if let Ok(next) = b.store.save(&b.inventory, b.version).await {
                    b.version = next;
                }
            }
            Step::SaveBFailsAfterTheSidecar => {
                b.store.fail_host_write_after_sidecar(true);
                let _ = b.store.save(&b.inventory, b.version).await;
                b.store.fail_host_write_after_sidecar(false);
            }
            Step::RestartB => b = Process::start(&folder, clock).await,
            Step::PersistA => {
                let who = &a;
                let held = who.pending.peek();
                let result = read(&db, &who.inventory, &who.pending).await;
                if let (Ok(_), Some(held)) = (&result, held) {
                    // Let go only against a durable row of at least that generation.
                    let row: Row = serde_json::from_str(
                        &db.setting(ROW.to_owned()).await.unwrap().expect("a row"),
                    )
                    .unwrap();
                    assert!(
                        row.generation >= held.generation,
                        "{label}: acknowledged generation {} against a row of {}",
                        held.generation,
                        row.generation
                    );
                    assert!(up, "{label}: a read passed with the database down");
                }
            }
            Step::DatabaseUp => {
                db.fail_make_durable(false);
                up = true;
            }
        }
        // The newest report is somewhere: in the row, beside the file, or in
        // a process that holds it. It is never nowhere.
        let row_generation = db
            .setting(ROW.to_owned())
            .await
            .unwrap()
            .and_then(|text| serde_json::from_str::<Row>(&text).ok())
            .map(|row| row.generation);
        let held = row_generation.is_some_and(|g| g >= newest)
            || a.store.sidecar_generation().is_some_and(|g| g >= newest)
            || a.store.unstored_generation().is_some_and(|g| g >= newest)
            || b.store.unstored_generation().is_some_and(|g| g >= newest);
        // Until some process saves the host file, the old file itself still
        // holds the settings, and any process that reads it makes a newer report.
        let file_still_old = std::fs::read_to_string(&path).is_ok_and(|t| t.contains("\"tmux\""));
        assert!(
            held || file_still_old,
            "{label}: the newest report is lost after {step:?}"
        );
    }
    // A restart with the notice database unavailable finds the newest report,
    // or the row already holds it.
    let restarted = Process::start(&folder, clock).await;
    let row_generation = db
        .setting(ROW.to_owned())
        .await
        .unwrap()
        .and_then(|text| serde_json::from_str::<Row>(&text).ok())
        .map(|row| row.generation);
    let found = restarted.pending.peek().map(|r| r.generation);
    let covered = row_generation.is_some_and(|g| g >= newest)
        || found.is_some_and(|g| g >= newest)
        || a.store.unstored_generation().is_some_and(|g| g >= newest)
        || b.store.unstored_generation().is_some_and(|g| g >= newest);
    assert!(
        covered,
        "{label}: a restart finds neither the newest report nor a row for it"
    );
}

#[tokio::test]
async fn every_sequence_of_five_steps_keeps_the_newest_report_and_acknowledges_it_only_when_durable()
 {
    use std::sync::atomic::AtomicU64;
    static CLOCK: AtomicU64 = AtomicU64::new(100);
    // All sequences of one to five steps over the eight steps.
    let mut frontier: Vec<Vec<Step>> = vec![vec![]];
    let mut checked = 0_usize;
    // Five by default; a shorter run for a quick look.
    let depth: u32 = std::env::var("TAUMINUS_MODEL_DEPTH")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
    for _length in 1..=depth {
        let mut next = Vec::new();
        for prefix in &frontier {
            for step in STEPS {
                let mut sequence = prefix.clone();
                sequence.push(step);
                // oxlint-disable-next-line no-await-in-loop -- one sequence at a time
                run_sequence(&sequence, &CLOCK).await;
                checked += 1;
                next.push(sequence);
            }
        }
        frontier = next;
    }
    assert_eq!(checked, (1..=depth).map(|n| 8_usize.pow(n)).sum::<usize>());
}
