// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use curve25519_dalek::montgomery::MontgomeryPoint;

use super::*;

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir =
            std::env::temp_dir().join(format!("tauminus-recordings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn keys() -> ([u8; 32], [u8; 32]) {
    let secret = [7u8; 32];
    (secret, MontgomeryPoint::mul_base_clamped(secret).to_bytes())
}

fn meta(store: &FileRecordingStore, started_ms: i64) -> RecordingMeta {
    RecordingMeta {
        id: store.new_id(),
        title: "db".into(),
        host: Some("db".into()),
        project: None,
        session: None,
        started_ms,
        duration_ms: 0,
        bytes: 0,
        truncated: false,
        complete: false,
    }
}

fn text(store: &FileRecordingStore, id: &str, secret: &[u8; 32]) -> (String, bool) {
    let mut out = Vec::new();
    let complete = store
        .read(id, secret, &mut |bytes| {
            out.extend_from_slice(bytes);
            true
        })
        .unwrap();
    (String::from_utf8(out).unwrap(), complete)
}

#[test]
fn a_recording_is_listed_while_written_and_reads_back_sealed() {
    let dir = Dir::new("roundtrip");
    let store = FileRecordingStore::new(dir.0.clone());
    let (secret, public) = keys();
    let older = meta(&store, 1_000);
    store
        .create(&older, &public)
        .unwrap()
        .finish(&older)
        .unwrap();
    let mut begun = meta(&store, 2_000);
    begun.project = Some("project-1".into());
    begun.session = Some("runtime-session-1".into());
    let mut sink = store.create(&begun, &public).unwrap();
    sink.write(b"{\"version\":2}\n[0.1, \"o\", \"secret output\"]\n")
        .unwrap();
    sink.flush().unwrap();
    // Listed while it records, newest first, as not complete.
    let listed = store.list().unwrap();
    assert_eq!(
        listed.iter().map(|m| m.id.clone()).collect::<Vec<_>>(),
        [begun.id.clone(), older.id.clone()]
    );
    assert!(!listed[0].complete);
    assert_eq!(listed[0].project, begun.project);
    assert_eq!(listed[0].session, begun.session);
    assert!(listed[1].project.is_none() && listed[1].session.is_none());
    let (so_far, complete) = text(&store, &begun.id, &secret);
    assert!(so_far.contains("secret output") && !complete);
    let mut done = begun.clone();
    done.complete = true;
    done.duration_ms = 1234;
    done.bytes = 13;
    sink.finish(&done).unwrap();
    assert_eq!(store.list().unwrap()[0], done);
    let (all, complete) = text(&store, &begun.id, &secret);
    assert!(complete);
    assert!(all.ends_with("\"secret output\"]\n"));
    // Nothing on disk shows the output.
    for entry in std::fs::read_dir(&dir.0).unwrap().flatten() {
        let bytes = std::fs::read(entry.path()).unwrap();
        assert!(
            !bytes.windows(13).any(|w| w == b"secret output"),
            "{:?}",
            entry.path()
        );
    }
}

#[test]
fn checkpoints_and_bookmarks_seal_too_and_go_with_the_recording() {
    let dir = Dir::new("extras");
    let store = FileRecordingStore::new(dir.0.clone());
    let (secret, public) = keys();
    let m = meta(&store, 1);
    store.create(&m, &public).unwrap().finish(&m).unwrap();
    assert_eq!(store.checkpoints(&m.id, &secret).unwrap(), None);
    store.save_checkpoints(&m.id, &public, b"first").unwrap();
    store.save_checkpoints(&m.id, &public, b"second").unwrap();
    assert_eq!(
        store.checkpoints(&m.id, &secret).unwrap(),
        Some(b"second".to_vec())
    );
    let marks = vec![Bookmark {
        at_ms: 5000,
        label: "deploy".into(),
        comment: "the restart that failed".into(),
    }];
    store.save_bookmarks(&m.id, &public, &marks).unwrap();
    assert_eq!(store.bookmarks(&m.id, &secret).unwrap(), marks);
    store.save_bookmarks(&m.id, &public, &[]).unwrap();
    assert_eq!(store.bookmarks(&m.id, &secret).unwrap(), []);
    assert!(store.delete(&m.id).unwrap());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    assert!(dir.0.join(".recordings.lock").is_file());
    assert!(!store.delete(&m.id).unwrap());
}

#[test]
fn an_id_from_outside_never_names_a_file_outside_the_folder() {
    let dir = Dir::new("ids");
    let store = FileRecordingStore::new(dir.0.clone());
    let (secret, _) = keys();
    for bad in [
        "../hosts",
        "..",
        "",
        "ABCDEF00ABCDEF00ABCDEF00ABCDEF00",
        "a/b",
    ] {
        assert!(store.read(bad, &secret, &mut |_| true).is_err(), "{bad}");
        assert!(store.delete(bad).is_err(), "{bad}");
    }
    assert!(valid_id(&store.new_id()));
}

#[test]
fn scoped_deletion_reaches_beyond_the_display_list_after_reopen() {
    let dir = Dir::new("scope-cap");
    let store = FileRecordingStore::new(dir.0.clone());
    let (secret, public) = keys();
    let marks = [Bookmark {
        at_ms: 1,
        label: "retained".into(),
        comment: String::new(),
    }];
    let recorded = |host: Option<&str>, session: &str| {
        let mut m = meta(&store, 0);
        m.host = host.map(str::to_owned);
        m.session = Some(session.to_owned());
        store.create(&m, &public).unwrap().finish(&m).unwrap();
        store.save_bookmarks(&m.id, &public, &marks).unwrap();
        store
            .save_checkpoints(&m.id, &public, b"checkpoint")
            .unwrap();
        m.id
    };
    let first = recorded(Some("db"), "one");
    let second = recorded(None, "two");
    let database = recorded(Some("db"), "other");
    let local = recorded(None, "other");
    let survivor = recorded(Some("db-copy"), "other");
    let mut active = meta(&store, 0);
    active.host = Some("db".into());
    let writer = store.create(&active, &public).unwrap();
    let mut filler = meta(&store, 1);
    filler.host = Some("filler".into());
    let bytes = serde_json::to_vec(&MetaRecord::of(&filler)).unwrap();
    for i in 0..MAX_LISTED {
        std::fs::write(dir.0.join(format!("{i:032x}.json")), &bytes).unwrap();
    }

    let reopened = FileRecordingStore::new(dir.0.clone());
    let displayed = reopened.list().unwrap();
    assert_eq!(displayed.len(), MAX_LISTED);
    assert!(displayed.iter().all(|m| m.started_ms > 0));
    let remove = |scope, deleted, active| {
        assert_eq!(
            reopened.delete_scope(&scope).unwrap(),
            RecordingDeletion {
                deleted,
                active,
                unclassified: 0
            }
        );
    };
    let gone = |id| {
        for suffix in RECORDING_FILES {
            assert!(!reopened.path(id, suffix).unwrap().exists(), "{id}{suffix}");
        }
    };
    remove(
        RecordingScope::Sessions(["one".into(), "two".into()].into()),
        2,
        0,
    );
    gone(&first);
    gone(&second);
    remove(RecordingScope::Host(None), 1, 0);
    gone(&local);
    remove(RecordingScope::Host(Some("db".into())), 1, 1);
    gone(&database);
    assert_eq!(reopened.bookmarks(&survivor, &secret).unwrap(), marks);
    assert_eq!(
        reopened.checkpoints(&survivor, &secret).unwrap().unwrap(),
        b"checkpoint"
    );
    remove(RecordingScope::All, MAX_LISTED + 1, 1);
    gone(&survivor);
    writer.finish(&active).unwrap();
    assert_eq!(reopened.list().unwrap(), [active.clone()]);
    remove(RecordingScope::All, 1, 0);
    gone(&active.id);
}

#[test]
fn interrupted_recording_creation_does_not_block_scoped_deletion() {
    let dir = Dir::new("scope-orphan");
    let store = FileRecordingStore::new(dir.0.clone());
    let (_, public) = keys();
    let recording = |host: Option<&str>, session: &str| {
        let mut m = meta(&store, 0);
        m.host = host.map(str::to_owned);
        m.session = Some(session.into());
        store.create(&m, &public).unwrap().finish(&m).unwrap();
        m.id
    };
    let remote = recording(Some("server"), "other");
    let tab = recording(Some("another"), "tab");
    let local = recording(None, "other");
    let kept = recording(Some("unrelated"), "other");
    let orphan = recording(Some("server"), "tab");
    for suffix in [
        ".bookmarks.sealed",
        ".checkpoints.sealed",
        ".writer.lock",
        ".json.0123456789abcdef.tmp",
    ] {
        std::fs::write(store.path(&orphan, suffix).unwrap(), []).unwrap();
    }
    std::fs::remove_file(store.path(&orphan, ".json").unwrap()).unwrap();
    let live = meta(&store, 0);
    let unrelated = dir.0.join(format!("{orphan}.json.not-a-nonce.tmp"));
    std::fs::write(&unrelated, b"unrelated").unwrap();
    let writer = store.create(&live, &public).unwrap();
    std::fs::remove_file(store.path(&live.id, ".json").unwrap()).unwrap();
    let reopened = FileRecordingStore::new(dir.0.clone());
    for (scope, id) in [
        (RecordingScope::Host(Some("server".into())), remote),
        (RecordingScope::Sessions(["tab".into()].into()), tab),
        (RecordingScope::Host(None), local),
    ] {
        let result = reopened.delete_scope(&scope).unwrap();
        assert_eq!((result.deleted, result.unclassified), (1, 2));
        assert!(!store.path(&id, ".cast.sealed").unwrap().exists());
        assert!(store.path(&kept, ".cast.sealed").unwrap().exists());
        assert!(store.path(&orphan, ".bookmarks.sealed").unwrap().exists());
        assert!(store.path(&live.id, ".cast.sealed").unwrap().exists());
    }
    let result = reopened.delete_scope(&RecordingScope::All).unwrap();
    assert_eq!((result.deleted, result.active), (2, 1));
    assert!(!store.path(&kept, ".cast.sealed").unwrap().exists());
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"unrelated");
    assert!(std::fs::read_dir(&dir.0).unwrap().all(|e| {
        let entry = e.unwrap();
        entry.path() == unrelated || !entry.file_name().to_string_lossy().starts_with(&orphan)
    }));
    writer.finish(&live).unwrap();
    assert_eq!(reopened.list().unwrap(), [live]);
}

#[test]
fn failed_manifest_publication_cleans_up_only_the_files_it_created() {
    let dir = Dir::new("scope-create-failure");
    let store = FileRecordingStore::new(dir.0.clone());
    store.ensure_dir().unwrap();
    let (_, public) = keys();
    let m = meta(&store, 0);
    let blocked = store.path(&m.id, ".json").unwrap();
    std::fs::create_dir(&blocked).unwrap();
    assert!(store.create(&m, &public).is_err());
    assert!(blocked.is_dir());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    std::fs::remove_dir(&blocked).unwrap();
    store.create(&m, &public).unwrap().finish(&m).unwrap();
    assert_eq!(store.list().unwrap(), [m]);
}

#[test]
fn scoped_deletion_rejects_unreadable_metadata_before_removal() {
    let dir = Dir::new("scope-unreadable");
    let store = FileRecordingStore::new(dir.0.clone());
    let (_, public) = keys();
    let m = meta(&store, 0);
    store.create(&m, &public).unwrap().finish(&m).unwrap();
    let other = meta(&store, 0);
    let manifest = store.path(&other.id, ".json").unwrap();
    std::fs::write(store.path(&other.id, ".cast.sealed").unwrap(), []).unwrap();
    let scope = RecordingScope::Host(m.host.clone());
    for bytes in [b"bad json".to_vec(), {
        let mut record = MetaRecord::of(&other);
        record.version += 1;
        serde_json::to_vec(&record).unwrap()
    }] {
        std::fs::write(&manifest, bytes).unwrap();
        let error = store.delete_scope(&scope).unwrap_err();
        assert!(error.contains(&other.id), "{error}");
        assert!(store.path(&m.id, ".cast.sealed").unwrap().exists());
    }
}

#[test]
fn a_failed_scoped_deletion_reports_completed_records_and_can_be_retried() {
    let dir = Dir::new("scope-partial");
    let store = FileRecordingStore::new(dir.0.clone());
    let (_, public) = keys();
    let mut m = meta(&store, 0);
    for index in 1..=2 {
        m.id = format!("{index:032x}");
        store.create(&m, &public).unwrap().finish(&m).unwrap();
    }
    let blocked = store.path(&m.id, ".bookmarks.sealed").unwrap();
    std::fs::create_dir(&blocked).unwrap();
    let error = store.delete_scope(&RecordingScope::All).unwrap_err();
    assert!(error.contains("deleted 1 recording(s)"), "{error}");
    assert_eq!(store.list().unwrap(), [m]);
    std::fs::remove_dir(&blocked).unwrap();
    assert_eq!(store.delete_scope(&RecordingScope::All).unwrap().deleted, 1);
}

#[cfg(unix)]
#[test]
fn the_folder_and_files_are_this_users_only() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new("modes");
    let store = FileRecordingStore::new(dir.0.clone());
    let (_, public) = keys();
    let m = meta(&store, 1);
    store.create(&m, &public).unwrap().finish(&m).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&dir.0), 0o700);
    for entry in std::fs::read_dir(&dir.0).unwrap().flatten() {
        assert_eq!(mode(&entry.path()), 0o600, "{:?}", entry.path());
    }
}

#[test]
fn retry_reclaims_abandoned_imports_and_preserves_active_and_published_casts() {
    let dir = Dir::new("abandoned-import");
    let store = FileRecordingStore::new(dir.0.clone());
    let (secret, public) = keys();
    let abandoned = meta(&store, 1);
    let mut old = store.create_import(&abandoned, &public).unwrap();
    old.write(b"abandoned").unwrap();
    old.flush().unwrap();
    let active = meta(&store, 2);
    let mut live = store.create_import(&active, &public).unwrap();
    live.write(b"still active").unwrap();
    live.flush().unwrap();
    drop(old);
    let published = meta(&store, 3);
    let mut complete = store.create_import(&published, &public).unwrap();
    complete.write(b"published").unwrap();
    complete.finish(&published).unwrap();
    assert!(!store.path(&abandoned.id, ".cast.sealed").unwrap().exists());
    assert!(!store.path(&abandoned.id, IMPORT_MARKER).unwrap().exists());
    assert!(store.path(&active.id, IMPORT_MARKER).unwrap().exists());
    // Simulate exit after manifest publication and before marker removal.
    std::fs::write(store.path(&published.id, IMPORT_MARKER).unwrap(), b"").unwrap();
    let retry = FileRecordingStore::new(dir.0.clone());
    let fresh = meta(&retry, 4);
    retry
        .create_import(&fresh, &public)
        .unwrap()
        .finish(&fresh)
        .unwrap();
    assert_eq!(
        text(&retry, &published.id, &secret),
        ("published".into(), true)
    );
    assert!(!retry.path(&published.id, IMPORT_MARKER).unwrap().exists());
    live.finish(&active).unwrap();
    assert_eq!(
        text(&retry, &active.id, &secret),
        ("still active".into(), true)
    );
}
