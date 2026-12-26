// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Two devices sharing a folder, each with its own saved files: v0.5's
//! exit criteria, end to end through the real stores and sealing.

use std::path::PathBuf;
use std::sync::Arc;

use tauminus_app::ports::SyncPart;
use tauminus_app::trust::{Trust, TrustError};
use tauminus_app::{HostBook, SnippetBook, Syncer};
use tauminus_domain::{Host, HostId, HostName, Label};
use tauminus_store::{JsonHostStore, JsonSnippetStore, JsonTrustStore};

use super::*;
use crate::seal::Kdf;
use crate::target::Folder;

mod demo_m9;

struct Device {
    hosts: Arc<HostBook>,
    snippets: SnippetBook,
    trust: Trust,
    remote: Remote,
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tauminus-sync-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn device(dir: &Path, target: &Arc<Folder>, key: SyncKey) -> Device {
    std::fs::create_dir_all(dir).unwrap();
    Device {
        hosts: Arc::new(
            HostBook::open(Arc::new(JsonHostStore::new(dir.join("hosts.json"))))
                .await
                .unwrap(),
        ),
        snippets: SnippetBook::open(Arc::new(JsonSnippetStore::new(dir.join("snippets.json"))))
            .await
            .unwrap(),
        trust: Trust::open(Arc::new(JsonTrustStore::new(dir.join("sync-review.json"))))
            .await
            .unwrap(),
        remote: Remote::at_profile(
            Arc::clone(target) as Arc<dyn Target>,
            key,
            dir.join("sync-state.json"),
        ),
    }
}

impl Device {
    async fn sync(&self) -> Merged {
        self.sync_with_projects(None).await
    }

    async fn sync_with_projects(&self, projects: Option<&tauminus_app::Projects>) -> Merged {
        Syncer::default()
            .run(
                &self.hosts,
                &self.snippets,
                projects,
                None,
                &self.trust,
                &self.remote,
            )
            .await
            .unwrap()
    }

    async fn host(&self, id: &str) -> Option<Host> {
        self.hosts
            .snapshot()
            .await
            .host(&HostId::parse(id).unwrap())
            .cloned()
    }
}

/// Two devices on one folder, the second joined with the passphrase.
async fn pair(name: &str) -> (Device, Device, PathBuf) {
    let root = scratch(name);
    let target = Arc::new(Folder::new(root.join("target")));
    let key = create(target.as_ref(), "correct horse", Kdf::LEAST).unwrap();
    let joined = join(target.as_ref(), "correct horse").unwrap();
    assert_eq!(joined.bytes(), key.bytes());
    let a = device(&root.join("a"), &target, key).await;
    let b = device(&root.join("b"), &target, joined).await;
    (a, b, root)
}

fn new_host(id: &str, label: &str, address: &str) -> Host {
    Host::new(
        HostId::parse(id).unwrap(),
        Label::parse(label).unwrap(),
        HostName::parse(address).unwrap(),
    )
}

fn project_data(local_id: &str) -> SyncData {
    use tauminus_domain::{HostPath, HostRef, Project, ProjectId, ProjectList, ProjectOrigin};

    let host = HostRef::Saved(HostId::parse("h1").unwrap());
    let mut data = SyncData::default();
    data.hosts
        .put_host(new_host("h1", "db", "db.internal"))
        .unwrap();
    let projects = ["alpha", "beta", "gamma", local_id]
        .into_iter()
        .zip(0..)
        .map(|(id, order)| Project {
            id: ProjectId::parse(id).unwrap(),
            host: if id == local_id {
                HostRef::Local
            } else {
                host.clone()
            },
            path: HostPath::parse_stored(&format!("/work/{id}")).unwrap(),
            name: Label::parse(id).unwrap(),
            origin: ProjectOrigin::Manual,
            order,
        })
        .collect();
    data.projects = ProjectList::new(projects).unwrap();
    data
}

async fn sync_projects(remote: &Remote, data: SyncData) -> Merged {
    let merged = remote.merge(data).await.unwrap();
    adopt_all(remote).await;
    remote.publish().await.unwrap();
    merged
}

async fn adopt_all(remote: &Remote) {
    for part in [
        SyncPart::Identities,
        SyncPart::Hosts,
        SyncPart::Projects,
        SyncPart::Settings,
        SyncPart::Snippets,
    ] {
        remote.adopt(part).await.unwrap();
    }
}

fn project_names(data: &SyncData) -> Vec<&str> {
    data.projects.synced().map(|p| p.name.as_str()).collect()
}

fn move_gamma(data: &mut SyncData) {
    data.projects
        .move_relative(
            &tauminus_domain::ProjectId::parse("gamma").unwrap(),
            &tauminus_domain::ProjectMoveTarget::Before(
                tauminus_domain::ProjectId::parse("alpha").unwrap(),
            ),
        )
        .unwrap();
}

#[tokio::test]
async fn projects_sync_in_order_without_sharing_this_computer() {
    let (a, b, _root) = pair("project-order").await;
    let mut a_data = sync_projects(&a.remote, project_data("a-local")).await.data;
    let b_data = sync_projects(&b.remote, project_data("b-local")).await.data;
    assert_eq!(project_names(&b_data), ["alpha", "beta", "gamma"]);
    move_gamma(&mut a_data);
    sync_projects(&a.remote, a_data).await;
    let local = b_data.projects.local().cloned().collect::<Vec<_>>();
    let b_data = sync_projects(&b.remote, b_data).await.data;
    assert_eq!(project_names(&b_data), ["gamma", "alpha", "beta"]);
    assert!(b_data.projects.local().eq(&local));

    let (state, _) = a.remote.inner.load().unwrap();
    let name = object_name(&state.device, state.seq);
    let wire = a.remote.inner.target.get(&name, MAX_OBJECT).unwrap();
    let plain = unpack(&a.remote.inner.key.open(&name, &wire).unwrap(), MAX_PLAIN).unwrap();
    let json: Value = serde_json::from_slice(&plain).unwrap();
    assert!(!String::from_utf8_lossy(&plain).contains("a-local"));
    assert!(json["doc"]["records"].get("project:gamma").is_none());
    assert_eq!(json["documents"]["projects"]["version"], 1);
    assert!(
        json["documents"]["projects"]["doc"]["records"]
            .get("project:gamma")
            .is_some()
    );
}

#[tokio::test]
async fn an_offline_project_rename_and_reorder_both_survive() {
    let (a, b, root) = pair("project-offline").await;
    let mut a_data = sync_projects(&a.remote, project_data("a-local")).await.data;
    let mut b_data = sync_projects(&b.remote, project_data("b-local")).await.data;
    move_gamma(&mut a_data);
    b_data
        .projects
        .rename(
            &tauminus_domain::ProjectId::parse("beta").unwrap(),
            Label::parse("renamed beta").unwrap(),
        )
        .unwrap();
    let a_data = sync_projects(&a.remote, a_data).await.data;
    let b_data = sync_projects(&b.remote, b_data).await.data;
    let a_data = sync_projects(&a.remote, a_data).await.data;
    assert_eq!(project_names(&a_data), ["gamma", "alpha", "renamed beta"]);
    assert_eq!(project_names(&a_data), project_names(&b_data));
    let target = Folder::new(root.join("target"));
    let before = target.list().unwrap();
    sync_projects(&a.remote, a_data).await;
    sync_projects(&b.remote, b_data).await;
    assert_eq!(target.list().unwrap(), before);
}

#[tokio::test]
async fn offline_project_names_clash_and_independent_paths_survive() {
    use tauminus_domain::HostPath;

    let (a, b, _) = pair("offline-project-paths").await;
    let mut left = sync_projects(&a.remote, project_data("l")).await.data;
    let mut right = sync_projects(&b.remote, project_data("r")).await.data;
    for (data, name, path_index, path) in [
        (&mut left, "Left", 0, "/left"),
        (&mut right, "Right", 1, "/right"),
    ] {
        let mut projects: Vec<_> = data.projects.synced().cloned().collect();
        projects[0].name = Label::parse(name).unwrap();
        projects[path_index].path = HostPath::parse_stored(path).unwrap();
        data.projects.replace_synced(projects).unwrap();
    }
    let left = sync_projects(&a.remote, left).await.data;
    let merged = sync_projects(&b.remote, right).await;
    assert!(merged.clashes.iter().any(|c| c.field == "name"));
    let left = sync_projects(&a.remote, left).await.data;
    let projects: Vec<_> = left.projects.synced().collect();
    assert!(
        projects
            .iter()
            .eq(merged.data.projects.synced().collect::<Vec<_>>().iter())
    );
    assert_eq!(projects[0].path, HostPath::parse_stored("/left").unwrap());
    assert_eq!(projects[1].path, HostPath::parse_stored("/right").unwrap());
    let choices = b.remote.history().await.unwrap().conflicts;
    let conflict = choices.iter().find(|c| c.field == "name").unwrap();
    b.remote.resolve(conflict.id.clone(), true).await.unwrap();
    let selected = sync_projects(&b.remote, merged.data).await.data;
    assert_eq!(project_names(&selected)[0], "Left");
    assert!(b.remote.resolve(conflict.id.clone(), false).await.is_err());
}

#[tokio::test]
async fn deleting_a_project_beats_an_offline_rename() {
    use tauminus_domain::ProjectId;
    let (a, b, _) = pair("project-delete-rename").await;
    let mut left = sync_projects(&a.remote, project_data("l")).await.data;
    let mut right = sync_projects(&b.remote, project_data("r")).await.data;
    let id = ProjectId::parse("beta").unwrap();
    left.projects.remove(&id).unwrap();
    right
        .projects
        .rename(&id, Label::parse("renamed").unwrap())
        .unwrap();
    let left = sync_projects(&a.remote, left).await.data;
    let merged = sync_projects(&b.remote, right).await;
    assert!(
        merged
            .clashes
            .iter()
            .any(|c| c.field == crate::doc::DELETED)
    );
    assert_eq!(project_names(&merged.data), ["alpha", "gamma"]);
    let left = sync_projects(&a.remote, left).await.data;
    assert_eq!(project_names(&left), ["alpha", "gamma"]);
}

#[tokio::test]
async fn settings_merge_resets_opaque_values_and_host_overrides_without_device_state() {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};

    // A pre-extension reader only understands the legacy records.
    #[derive(Deserialize)]
    struct Legacy {
        doc: Doc,
    }

    let (a, b, root) = pair("shared-settings-roundtrip").await;
    let missing = HostId::parse("waiting").unwrap();
    let mut settings = SettingsDoc::default();
    settings
        .app
        .insert("appearance.theme".into(), Setting::Text("dark".into()));
    settings
        .app
        .insert("future.null".into(), Setting::Opaque("null".into()));
    settings
        .app
        .insert("layout.sidebarOpen".into(), Setting::Bool(true));
    settings.app.insert(
        "agents.customArgs".into(),
        Setting::Text("private-agent-mode".into()),
    );
    settings
        .hosts
        .entry(missing.clone())
        .or_default()
        .insert("terminal.bell".into(), Setting::Bool(true));
    let mut left = project_data("local");
    left.settings = Some(settings);
    let mut left = sync_projects(&a.remote, left).await.data;

    let name = {
        let (state, _) = a.remote.inner.load().unwrap();
        object_name(&state.device, state.seq)
    };
    let target = Folder::new(root.join("target"));
    let (_, wire) = objects(&target, &a.remote.inner.key)
        .into_iter()
        .find(|(n, _)| n == &name)
        .unwrap();
    let records = &wire["documents"]["settings"]["doc"]["records"];
    for id in ["setting:app", "setting:host/waiting"] {
        assert!(records.get(id).is_some());
    }
    for local in [
        "layout.sidebarOpen",
        "private-agent-mode",
        "agents.customArgs",
    ] {
        assert!(!wire.to_string().contains(local));
    }
    let old: Legacy = serde_json::from_value(wire).unwrap();
    assert!(old.doc.records.contains_key("host:h1"));
    assert!(
        old.doc
            .records
            .keys()
            .all(|k| !Kind::Projects.record(k) && !Kind::Settings.record(k))
    );

    let right = SyncData {
        settings: Some(SettingsDoc::default()),
        ..Default::default()
    };
    let mut right = sync_projects(&b.remote, right).await.data;
    let received = right.settings.as_mut().unwrap();
    assert_eq!(received.app["future.null"], Setting::Opaque("null".into()));
    assert_eq!(
        received.hosts[&missing]["terminal.bell"],
        Setting::Bool(true)
    );
    assert!(!received.app.contains_key("layout.sidebarOpen"));
    received.hosts.get_mut(&missing).unwrap().clear();
    received
        .app
        .insert("future.number".into(), Setting::Opaque("1e100".into()));
    left.settings
        .as_mut()
        .unwrap()
        .app
        .remove("appearance.theme");
    let left = sync_projects(&a.remote, left).await.data;
    let right = sync_projects(&b.remote, right).await.data;
    let mut left = sync_projects(&a.remote, left).await.data;
    let local = left.settings.as_mut().unwrap();
    assert!(!local.hosts.contains_key(&missing));
    assert!(!local.app.contains_key("appearance.theme"));
    assert_eq!(local.app["future.number"], Setting::Opaque("1e100".into()));
    assert_eq!(
        local.app["agents.customArgs"],
        Setting::Text("private-agent-mode".into())
    );
    local
        .hosts
        .entry(missing.clone())
        .or_default()
        .insert("terminal.size".into(), Setting::Int(18));
    sync_projects(&a.remote, left).await;
    let right = sync_projects(&b.remote, right).await.data;
    assert_eq!(
        right.settings.unwrap().hosts[&missing]["terminal.size"],
        Setting::Int(18)
    );
}

#[tokio::test]
async fn an_absent_hosts_opaque_override_reopens_and_republishes_exactly() {
    use tauminus_app::settings::{SettingsBook, SettingsStore};
    use tauminus_domain::settings::{Registry, Value as Setting};
    use tauminus_store::JsonSettingsStore;

    let (a, b, root) = pair("opaque-waiting-host").await;
    let missing = HostId::parse("waiting").unwrap();
    let raw = r#"{ "duplicate":1, "duplicate":2, "items":[ 1.50, null ] }"#;
    let source = root.join("a/settings.json");
    std::fs::write(
        &source,
        format!(r#"{{"version":1,"hosts":{{"waiting":{{"future.setting":{raw}}}}}}}"#),
    )
    .unwrap();
    let sent = SyncData {
        settings: Some(JsonSettingsStore::new(source).load().await.unwrap()),
        ..SyncData::default()
    };
    sync_projects(&a.remote, sent).await;
    let path = root.join("b/settings.json");
    let store = JsonSettingsStore::new(path.clone());
    let mut received = sync_projects(
        &b.remote,
        SyncData {
            settings: Some(store.load().await.unwrap()),
            ..SyncData::default()
        },
    )
    .await
    .data;
    assert!(received.hosts.host(&missing).is_none());
    store
        .save(received.settings.as_ref().unwrap())
        .await
        .unwrap();
    drop(store);
    let book = SettingsBook::open_without_device(
        Registry::builtin(),
        Arc::new(JsonSettingsStore::new(path)),
        "no device settings".into(),
    )
    .await
    .unwrap();
    let reopened = book.saved_snapshot().await.unwrap();
    assert_eq!(
        reopened.hosts[&missing]["future.setting"],
        Setting::Opaque(raw.into())
    );
    received.settings = Some(reopened);
    let b = restarted(b, &root, "b");
    received
        .hosts
        .put_host(new_host("other", "another host", "db.internal"))
        .unwrap();
    sync_projects(&b.remote, received).await;
    let snapshots = objects(&Folder::new(root.join("target")), &a.remote.inner.key);
    assert_eq!(snapshots.len(), 2);
    let key = "setting:host/waiting";
    let cell = |i: usize| &snapshots[i].1["documents"]["settings"]["doc"]["records"][key][1]["future.setting"];
    assert_eq!(cell(0)[3]["raw"], raw);
    assert_eq!(cell(1), cell(0));
}

#[tokio::test]
async fn a_held_setting_waits_across_restart_and_accepts_only_the_value_reviewed() {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let (a, b, root) = pair("settings-review").await;
    let mut data = SyncData {
        settings: Some(SettingsDoc::default()),
        ..Default::default()
    };
    data.settings
        .as_mut()
        .unwrap()
        .app
        .insert("terminal.clipboard".into(), Setting::Text("both".into()));
    let data = sync_projects(&a.remote, data).await.data;
    let b_data = SyncData {
        settings: Some(SettingsDoc::default()),
        ..Default::default()
    };
    let b_data = sync_projects(&b.remote, b_data).await.data;
    let b = restarted(b, &root, "b");
    assert!(
        !b_data
            .settings
            .as_ref()
            .unwrap()
            .app
            .contains_key("terminal.clipboard")
    );
    let pending = b.remote.history().await.unwrap().conflicts;
    assert_eq!(pending.len(), 1);
    let id = &pending[0].id;
    b.remote.resolve(id.clone(), true).await.unwrap();
    let b = restarted(b, &root, "b");
    let b_data = sync_projects(&b.remote, b_data).await.data;
    assert_eq!(b_data.settings, data.settings);
    assert_eq!(b.remote.history().await.unwrap().conflicts.len(), 0);
    assert!(b.remote.resolve(id.clone(), false).await.is_err());
}

#[tokio::test]
async fn a_bad_peer_cell_and_reported_held_clashes_leave_valid_settings_available() {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};

    let (a, b, root) = pair("peer-setting-cell").await;
    let host = HostId::parse("work").unwrap();
    let mut settings = SettingsDoc::default();
    for values in [&mut settings.app, settings.hosts.entry(host).or_default()] {
        values.insert("terminal.clipboard".into(), Setting::Text("write".into()));
    }
    settings
        .app
        .insert("files.wrap".into(), Setting::Bool(true));
    let mut initial = SyncData {
        settings: Some(settings),
        ..Default::default()
    };
    let local = sync_projects(&b.remote, initial.clone()).await.data;
    initial
        .settings
        .as_mut()
        .unwrap()
        .app
        .insert("appearance.theme".into(), Setting::Text("light".into()));
    sync_projects(&a.remote, initial).await;
    let (receiver, _) = b.remote.inner.load().unwrap();
    let (sender, _) = a.remote.inner.load().unwrap();
    let target = Folder::new(root.join("target"));
    let name = object_name(&sender.device, sender.seq);
    let (_, mut peer) = objects(&target, &a.remote.inner.key)
        .into_iter()
        .find(|(n, _)| *n == name)
        .unwrap();
    let wire_doc = &mut peer["documents"]["settings"]["doc"];
    let mut doc: Doc = serde_json::from_value(wire_doc.take()).unwrap();
    let app = &mut doc.records.get_mut("setting:app").unwrap().fields;
    let mut bad = app["files.wrap"].clone();
    bad.value = serde_json::json!({"raw": "invalid JSON"});
    app.insert("future.broken".into(), bad);
    let mut clashes = Vec::new();
    for record in ["setting:app", "setting:host/work"] {
        let cell = &doc.records[record].fields["terminal.clipboard"];
        clashes.push(serde_json::json!({
            "record": record, "field": "terminal.clipboard", "kept": cell.value,
            "lost": "both", "loser": receiver.device,
            "winner": cell.at
        }));
    }
    *wire_doc = serde_json::to_value(doc).unwrap();
    peer["clashes"] = Value::Array(clashes);
    let seq = sender.seq + 1;
    peer["seq"] = seq.into();
    let name = object_name(&sender.device, seq);
    let bytes = pack(&serde_json::to_vec(&peer).unwrap()).unwrap();
    target
        .put_new(&name, &a.remote.inner.key.seal(&name, &bytes).unwrap())
        .unwrap();
    let merged = sync_projects(&b.remote, local).await;
    assert!(
        merged
            .notices
            .iter()
            .any(|notice| notice.contains("invalid settings entries"))
    );
    for record in ["setting:app", "setting:host/work"] {
        assert!(
            merged
                .clashes
                .iter()
                .any(|clash| clash.record == record && clash.field == "terminal.clipboard")
        );
    }
    let app = &merged.data.settings.as_ref().unwrap().app;
    assert_eq!(app["files.wrap"], Setting::Bool(true));
    assert_eq!(app["appearance.theme"], Setting::Text("light".into()));
    assert!(!app.contains_key("future.broken"));
    assert_eq!(b.remote.history().await.unwrap().conflicts.len(), 0);
}

fn clipboard_hosts(count: usize) -> tauminus_domain::settings::SettingsDoc {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let mut settings = SettingsDoc::default();
    for n in 0..count {
        let host = HostId::parse(&format!("host-{n:03}")).unwrap();
        settings
            .hosts
            .entry(host)
            .or_default()
            .insert("terminal.clipboard".into(), Setting::Text("both".into()));
    }
    settings
}

fn published_settings(remote: &Remote, target: &Folder) -> Doc {
    let (state, _) = remote.inner.load().unwrap();
    let name = object_name(&state.device, state.seq);
    let (_, mut payload) = objects(target, &remote.inner.key)
        .into_iter()
        .find(|(n, _)| *n == name)
        .unwrap();
    serde_json::from_value(payload["documents"]["settings"]["doc"].take()).unwrap()
}

async fn stage_oversized_clipboard_batch(
    a: &Remote,
    b: &Remote,
    host: &HostId,
) -> (SyncData, SyncData, tauminus_domain::settings::SettingsDoc) {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let field = "terminal.clipboard";
    let mut from = project_data("source");
    let mut settings = clipboard_hosts(MAX_CLASHES + 1);
    settings
        .app
        .insert("files.wrap".into(), Setting::Bool(true));
    from.settings = Some(settings);
    let from = sync_projects(a, from).await.data;

    let mut local = SettingsDoc::default();
    local
        .hosts
        .entry(host.clone())
        .or_default()
        .insert(field.into(), Setting::Text("write".into()));
    let merged = b
        .merge(SyncData {
            settings: Some(local.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
    local.app.insert("files.wrap".into(), Setting::Bool(true));
    assert_eq!(merged.data.settings.as_ref(), Some(&local));
    assert_eq!(merged.data.projects.synced().count(), 3);
    assert!(
        merged
            .notices
            .iter()
            .any(|n| n.contains("Held settings deferred: 1."))
    );
    // The settings file was saved and adopted, but the final header was interrupted.
    b.adopt(SyncPart::Settings).await.unwrap();
    let sealed = b
        .inner
        .read_local(&Kind::Settings.path(&b.inner, "doc"), "settings.doc")
        .unwrap()
        .unwrap();
    assert!(
        serde_json::from_slice::<Doc>(&sealed).is_err(),
        "an older reader must stop before stamping held local values"
    );
    (from, merged.data, local)
}

#[tokio::test]
async fn an_oversized_held_batch_keeps_peer_stamps_and_refills_after_review() {
    use tauminus_domain::settings::Value as Setting;
    let (a, b, root) = pair("held-review-limit").await;
    let target = Folder::new(root.join("target"));
    let host = HostId::parse("host-256").unwrap();
    let record = "setting:host/host-256";
    let field = "terminal.clipboard";
    let (from, mut disk, local) =
        stage_oversized_clipboard_batch(&a.remote, &b.remote, &host).await;
    let source = published_settings(&a.remote, &target).records[record].fields[field].clone();
    let b = restarted(b, &root, "b");
    // A copy containing the remote value cannot approve it, including after a restart.
    disk.settings
        .as_mut()
        .unwrap()
        .hosts
        .get_mut(&host)
        .unwrap()
        .insert(field.into(), Setting::Text("both".into()));
    disk.settings
        .as_mut()
        .unwrap()
        .app
        .insert("appearance.theme".into(), Setting::Text("light".into()));
    let right = sync_projects(&b.remote, disk).await.data;
    assert_eq!(
        right.settings.as_ref().unwrap().hosts[&host],
        local.hosts[&host]
    );
    let rows = b.remote.history().await.unwrap().conflicts;
    assert_eq!(rows.len(), MAX_CLASHES);
    assert!(rows.iter().all(|r| r.held && r.record.as_str() < record));
    let wire = published_settings(&b.remote, &target);
    assert_eq!(wire.records[record].fields[field], source);
    let mut left = sync_projects(&a.remote, from).await.data;
    assert_eq!(
        left.settings.as_ref().unwrap().app["appearance.theme"],
        Setting::Text("light".into())
    );
    assert_eq!(
        left.settings.as_ref().unwrap().hosts[&host][field],
        Setting::Text("both".into())
    );
    assert_eq!(a.remote.history().await.unwrap().conflicts.as_slice(), &[]);

    let b = restarted(b, &root, "b");
    b.remote.resolve(rows[0].id.clone(), false).await.unwrap();
    let staged = b.remote.merge(right.clone()).await.unwrap();
    assert!(staged.resolved.contains(&rows[0].id));
    let b = restarted(b, &root, "b");
    // The first decision still needs to replay, but only the replacement
    // review is actionable in the header already visible to the UI.
    let staged_rows = b.remote.history().await.unwrap().conflicts;
    assert_eq!(staged_rows.len(), MAX_CLASHES);
    assert!(staged_rows.iter().any(|r| r.record == record));
    assert!(b.remote.resolve(rows[0].id.clone(), true).await.is_err());
    let right = sync_projects(&b.remote, right).await.data;
    assert_eq!(
        right.settings.as_ref().unwrap().hosts[&host],
        local.hosts[&host]
    );
    let rows = b.remote.history().await.unwrap().conflicts;
    assert_eq!(rows.len(), MAX_CLASHES);
    let deferred = rows.iter().find(|r| r.record == record).unwrap();
    b.remote.resolve(deferred.id.clone(), true).await.unwrap();
    // The sender changes the value after the user chooses. That approval was
    // for the old stamp even though the key only recently gained a review.
    left.settings
        .as_mut()
        .unwrap()
        .hosts
        .get_mut(&host)
        .unwrap()
        .insert(field.into(), Setting::Text("deny".into()));
    sync_projects(&a.remote, left).await;
    let changed = sync_projects(&b.remote, right).await;
    assert!(!changed.resolved.contains(&deferred.id));
    assert_eq!(
        changed.data.settings.as_ref().unwrap().hosts[&host],
        local.hosts[&host]
    );
    let rows = b.remote.history().await.unwrap().conflicts;
    let replacement = rows.iter().find(|r| r.record == record).unwrap();
    assert_ne!(replacement.id, deferred.id);
    b.remote
        .resolve(replacement.id.clone(), true)
        .await
        .unwrap();
    let right = sync_projects(&b.remote, changed.data).await.data;
    assert_eq!(
        right.settings.as_ref().unwrap().hosts[&host][field],
        Setting::Text("deny".into())
    );
}

#[tokio::test]
async fn a_deferred_local_edit_is_published_and_existing_reviews_keep_their_slots() {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let (a, b, root) = pair("held-review-slots").await;
    let target = Folder::new(root.join("target"));
    let field = "terminal.clipboard";
    let host = HostId::parse("host-256").unwrap();
    let mut left = sync_projects(
        &a.remote,
        SyncData {
            settings: Some(clipboard_hosts(MAX_CLASHES + 1)),
            ..Default::default()
        },
    )
    .await
    .data;
    let mut right = sync_projects(
        &b.remote,
        SyncData {
            settings: Some(SettingsDoc::default()),
            ..Default::default()
        },
    )
    .await
    .data;
    let ids = |rows: Vec<tauminus_app::ports::SyncChoice>| {
        rows.into_iter().map(|r| r.id).collect::<Vec<_>>()
    };
    let original = ids(b.remote.history().await.unwrap().conflicts);
    assert_eq!(original.len(), MAX_CLASHES);
    left.settings
        .as_mut()
        .unwrap()
        .app
        .insert(field.into(), Setting::Text("write".into()));
    sync_projects(&a.remote, left).await;
    let b = restarted(b, &root, "b");
    right
        .settings
        .as_mut()
        .unwrap()
        .hosts
        .entry(host)
        .or_default()
        .insert(field.into(), Setting::Text("deny".into()));
    let merged = sync_projects(&b.remote, right).await;
    assert!(
        !merged
            .data
            .settings
            .as_ref()
            .unwrap()
            .app
            .contains_key(field)
    );
    assert!(
        merged
            .notices
            .iter()
            .any(|n| n.contains("Held settings deferred: 1."))
    );
    assert_eq!(ids(b.remote.history().await.unwrap().conflicts), original);
    let wire = published_settings(&b.remote, &target);
    let edited = &wire.records["setting:host/host-256"].fields[field];
    assert_eq!(edited.value, serde_json::json!("deny"));
    assert_eq!(edited.at.device, b.remote.inner.load().unwrap().0.device);
    b.remote.resolve(original[0].clone(), false).await.unwrap();
    sync_projects(&b.remote, merged.data).await;
    let rows = b.remote.history().await.unwrap().conflicts;
    assert_eq!(rows.len(), MAX_CLASHES);
    assert!(rows.iter().any(|r| r.record == "setting:app"));
}

#[tokio::test]
async fn local_history_compares_shared_edits_with_the_last_published_snapshot_after_restart() {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let (a, _, root) = pair("pending-local-status").await;
    let mut data = SyncData {
        settings: Some(SettingsDoc::default()),
        ..project_data("local")
    };
    data.preferences.records.hosts = false;
    let mut data = sync_projects(&a.remote, data).await.data;
    let a = restarted(a, &root, "a");
    let history = |local: &SyncData| {
        Remote::local_history(&a.remote.inner.state_path, &a.remote.inner.key, Some(local)).unwrap()
    };
    assert!(!history(&data).pending);
    data.hosts
        .put_host(new_host("private", "private", "private.internal"))
        .unwrap();
    assert!(
        !history(&data).pending,
        "excluded hosts stay on this device"
    );
    data.settings
        .as_mut()
        .unwrap()
        .app
        .insert("files.wrap".into(), Setting::Bool(false));
    assert!(history(&data).pending);
    let data = sync_projects(&a.remote, data).await.data;
    assert!(!history(&data).pending);
}

#[tokio::test]
async fn a_saved_ordinary_conflict_cannot_resolve_a_held_setting() {
    use serde_json::json;
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};

    let (a, _, root) = pair("ordinary-choice-upgrade").await;
    let mut saved = SettingsDoc::default();
    saved
        .app
        .insert("files.open".into(), Setting::Text("double".into()));
    let data = sync_projects(
        &a.remote,
        SyncData {
            settings: Some(saved.clone()),
            ..SyncData::default()
        },
    )
    .await
    .data;

    let (mut state, _) = a.remote.inner.load().unwrap();
    let mut ids = Vec::new();
    for record in ["setting:app", "setting:host/work"] {
        assert!(!choices::allows_clash(record, "files.open"));
        assert!(choices::allows_clash(record, "files.wrap"));
        // A previous build could save an ordinary choice for a now-held field.
        let choice = choices::Choice {
            record: record.into(),
            field: "files.open".into(),
            at: state.clock.tick(1),
            local: json!("double"),
            remote: Value::Null,
            device: "previous".into(),
            held: false,
            use_remote: None,
            recovery_only: false,
        };
        ids.push(choice.id());
        state.choices.push(choice);
    }
    a.remote.inner.save_header(&state).unwrap();
    let a = restarted(a, &root, "a");
    assert_eq!(a.remote.history().await.unwrap().conflicts.len(), 0);
    for id in ids {
        assert!(matches!(
            a.remote.resolve(id, false).await,
            Err(SyncError::Invalid(_))
        ));
    }
    assert_eq!(
        sync_projects(&a.remote, data).await.data.settings,
        Some(saved)
    );
}

#[tokio::test]
async fn a_held_reset_keeps_its_effective_value_and_review_across_restart() {
    use tauminus_app::settings::SettingsStore;
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    use tauminus_store::JsonSettingsStore;

    let (a, b, root) = pair("held-reset-replay").await;
    let mut initial = SettingsDoc::default();
    initial
        .app
        .insert("files.open".into(), Setting::Text("double".into()));
    let data = SyncData {
        settings: Some(initial.clone()),
        ..SyncData::default()
    };
    let mut left = sync_projects(&a.remote, data.clone()).await.data;
    let right = sync_projects(&b.remote, data).await.data;
    left.settings.as_mut().unwrap().app.remove("files.open");
    sync_projects(&a.remote, left).await;
    let mut right = sync_projects(&b.remote, right).await.data;
    assert_eq!(right.settings.as_ref(), Some(&initial));
    let pending = b.remote.history().await.unwrap().conflicts;
    assert_eq!(pending.len(), 1);
    let id = &pending[0].id;

    // Reopen a settings file that already contains the pending reset.
    let path = root.join("b/settings.json");
    let store = JsonSettingsStore::new(path.clone());
    let mut saved = store.load().await.unwrap();
    saved.app.insert("files.wrap".into(), Setting::Bool(false));
    store.save(&saved).await.unwrap();
    let b = restarted(b, &root, "b");
    right.settings = Some(JsonSettingsStore::new(path).load().await.unwrap());
    let right = sync_projects(&b.remote, right).await.data;
    initial
        .app
        .insert("files.wrap".into(), Setting::Bool(false));
    assert_eq!(right.settings.as_ref(), Some(&initial));
    let replay = b.remote.history().await.unwrap().conflicts;
    assert_eq!(replay.len(), 1);
    assert_eq!(&replay[0].id, id);

    b.remote.resolve(id.clone(), true).await.unwrap();
    let accepted = sync_projects(&b.remote, right).await;
    assert_eq!(accepted.data.settings, Some(saved));
    assert!(accepted.resolved.contains(id));
    assert_eq!(b.remote.history().await.unwrap().conflicts.len(), 0);
}

#[tokio::test]
async fn settings_saved_offline_are_sent_on_the_next_sync() {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let (a, b, root) = pair("settings-offline-retry").await;
    let data = SyncData {
        settings: Some(SettingsDoc::default()),
        ..Default::default()
    };
    let mut local = sync_projects(&a.remote, data.clone()).await.data;
    local
        .settings
        .as_mut()
        .unwrap()
        .app
        .insert("appearance.theme".into(), Setting::Text("light".into()));
    let target = root.join("target");
    let parked = root.join("offline");
    std::fs::rename(&target, &parked).unwrap();
    std::fs::write(&target, "unavailable").unwrap();
    assert!(a.remote.merge(local.clone()).await.is_err());
    std::fs::remove_file(&target).unwrap();
    std::fs::rename(parked, target).unwrap();
    sync_projects(&a.remote, local.clone()).await;
    let received = sync_projects(&b.remote, data).await.data;
    assert_eq!(received.settings, local.settings);
}

async fn seed_device_local_state(directory: &Path) -> Arc<tauminus_store::state::SqliteStateStore> {
    use tauminus_app::state::{DeviceClass, SessionRecord, StateStore};
    use tauminus_store::state::SqliteStateStore;

    let state = Arc::new(SqliteStateStore::open(directory).unwrap().store);
    state
        .note_seen("seen-session-canary".into(), 42)
        .await
        .unwrap();
    state
        .put_layout(
            DeviceClass::Desktop,
            r#"{"sidebar":"layout-canary"}"#.into(),
        )
        .await
        .unwrap();
    state
        .put_setting("agents.mode.local".into(), "full-access".into())
        .await
        .unwrap();
    let session = SessionRecord {
        id: "fixture-228-local-session".into(),
        host_id: "h1".into(),
        kind: "ssh".into(),
        status: Some("fixture-228-device-status".into()),
        created_ms: 1,
        updated_ms: 2,
    };
    state.put_session(session.clone()).await.unwrap();
    assert_eq!(
        state.session(session.id.clone()).await.unwrap(),
        Some(session)
    );
    assert_eq!(
        state.seen("seen-session-canary".into()).await.unwrap(),
        Some(42)
    );
    assert_eq!(
        state
            .setting("agents.mode.local".into())
            .await
            .unwrap()
            .as_deref(),
        Some("full-access")
    );
    assert!(
        state
            .layout(DeviceClass::Desktop)
            .await
            .unwrap()
            .unwrap()
            .contains("layout-canary")
    );
    state
}

#[tokio::test]
async fn device_layout_seen_marks_agent_mode_and_sessions_stay_out_of_sync() {
    use super::identity_tests::{Derive, open_vault};
    use crate::connector::Connector;
    use tauminus_app::SyncService;
    use tauminus_app::ports::{ProjectStore, Secret, SyncTarget};
    use tauminus_app::settings::SettingsBook;
    use tauminus_domain::settings::{Registry, Scope, Value as Setting};
    use tauminus_store::{JsonProjectStore, JsonSettingsStore};

    let (a, _, root) = pair("device-state-exclusion").await;
    let directory = root.join("a");
    let state = seed_device_local_state(&directory).await;
    let shared = Arc::new(JsonSettingsStore::new(directory.join("settings.json")));
    let book = SettingsBook::open(Registry::builtin(), shared, state)
        .await
        .unwrap();
    book.write(
        &Scope::App,
        "appearance.theme",
        Setting::Text("dark".into()),
    )
    .await
    .unwrap();
    let local = project_data("device-project-canary");
    a.hosts
        .edit(|hosts| {
            *hosts = local.hosts;
            Ok(())
        })
        .await
        .unwrap();
    let store = JsonProjectStore::new(directory.join("projects.json"));
    store.load().await.unwrap();
    store.save(&local.projects).await.unwrap();
    let projects = demo_m9::projects(&directory, &a).await;
    let service = SyncService::new(
        open_vault(&directory).await,
        a.hosts,
        Arc::new(a.snippets),
        Ok(Arc::new(projects)),
        Arc::new(a.trust),
        Arc::new(Connector::new(directory.join("sync"))),
        Arc::new(Derive),
    )
    .with_settings(Ok(Arc::new(book)));
    let target_dir = root.join("target");
    service
        .join(
            SyncTarget::Folder(target_dir.to_str().unwrap().into()),
            Secret::new("correct horse".into()),
        )
        .await
        .unwrap();
    service.run().await.unwrap();

    let target = Folder::new(target_dir);
    let mut saw_shared = false;
    for name in target.list().unwrap() {
        if name == KEY {
            continue;
        }
        assert!(
            parse_object(&name).is_some(),
            "unexpected sync object {name}"
        );
        let encrypted = target.get(&name, MAX_OBJECT).unwrap();
        let opened = a.remote.inner.key.open(&name, &encrypted).unwrap();
        let plain = unpack(&opened, MAX_PLAIN).unwrap();
        let wire = std::str::from_utf8(&plain).unwrap();
        saw_shared |= wire.contains("appearance.theme") && wire.contains("project:alpha");
        for marker in [
            "seen-session-canary",
            "layout-canary",
            "agents.mode.local",
            "full-access",
            "device-project-canary",
            "fixture-228-local-session",
            "fixture-228-device-status",
        ] {
            assert!(
                !wire.contains(marker),
                "{marker} escaped this device in {name}"
            );
        }
    }
    assert!(
        saw_shared,
        "expected both the shared preference and project on the target"
    );
    drop(service);
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn agent_mode_host_keys_never_enter_any_sync_document_and_are_stripped_on_receive() {
    use tauminus_domain::{
        HostRef,
        agent_launch::AgentMode,
        settings::{SettingsDoc, Value as Setting},
    };

    let (a, b, root) = pair("agent-mode-sync-exclusion").await;
    let host_id = HostId::parse("prod-1").unwrap();
    let local_key = AgentMode::host_setting_key(&HostRef::Local);
    let saved_key = AgentMode::host_setting_key(&HostRef::Saved(host_id.clone()));
    let full = Setting::Text("full-access".into());

    let mut settings = SettingsDoc::default();
    settings
        .app
        .insert("appearance.theme".into(), Setting::Text("dark".into()));
    settings.app.insert(local_key.clone(), full.clone());
    settings.app.insert(saved_key.clone(), full.clone());
    settings
        .hosts
        .entry(host_id.clone())
        .or_default()
        .insert(saved_key.clone(), full.clone());

    let mut left = project_data("agent-mode-local");
    left.settings = Some(settings);
    let left = sync_projects(&a.remote, left).await.data;

    let left_settings = left.settings.as_ref().unwrap();
    assert_eq!(left_settings.app[&local_key], full);
    assert_eq!(left_settings.app[&saved_key], full);
    assert_eq!(left_settings.hosts[&host_id][&saved_key], full);

    let target = Folder::new(root.join("target"));
    let produced = objects(&target, &a.remote.inner.key);
    assert_eq!(produced.len(), 1);
    for (name, wire) in &produced {
        let text = wire.to_string();
        for forbidden in [local_key.as_str(), saved_key.as_str(), "full-access"] {
            assert!(!text.contains(forbidden), "{name} leaked {forbidden}");
        }
    }

    // Inject both agent mode keys into a peer sync document and verify the
    // receiving engine strips them and never applies or re-emits them.
    let (sender, _) = a.remote.inner.load().unwrap();
    let (_, mut peer) = produced.into_iter().next().unwrap();
    let wire_doc = &mut peer["documents"]["settings"]["doc"];
    let mut doc: Doc = serde_json::from_value(wire_doc.take()).unwrap();
    let mut injected = doc.records["setting:app"].fields["appearance.theme"].clone();
    injected.value = serde_json::json!("full-access");
    for (record, key) in [
        ("setting:app", &local_key),
        ("setting:app", &saved_key),
        ("setting:host/prod-1", &saved_key),
    ] {
        doc.records
            .entry(record.into())
            .or_default()
            .fields
            .insert(key.clone(), injected.clone());
    }
    *wire_doc = serde_json::to_value(doc).unwrap();
    let seq = sender.seq + 1;
    peer["seq"] = seq.into();
    let injected_name = object_name(&sender.device, seq);
    let bytes = pack(&serde_json::to_vec(&peer).unwrap()).unwrap();
    target
        .put_new(
            &injected_name,
            &a.remote.inner.key.seal(&injected_name, &bytes).unwrap(),
        )
        .unwrap();

    let right = sync_projects(
        &b.remote,
        SyncData {
            settings: Some(SettingsDoc::default()),
            ..Default::default()
        },
    )
    .await
    .data;
    let received = right.settings.as_ref().unwrap();
    assert_eq!(
        received.app["appearance.theme"],
        Setting::Text("dark".into())
    );
    assert!(!received.app.contains_key(&local_key));
    assert!(!received.app.contains_key(&saved_key));
    assert!(!received.hosts.contains_key(&host_id));

    let (peer_state, _) = b.remote.inner.load().unwrap();
    let peer_name = object_name(&peer_state.device, peer_state.seq);
    let (_, peer_wire) = objects(&target, &b.remote.inner.key)
        .into_iter()
        .find(|(n, _)| n == &peer_name)
        .unwrap();
    let peer_text = peer_wire.to_string();
    for forbidden in [local_key.as_str(), saved_key.as_str(), "full-access"] {
        assert!(
            !peer_text.contains(forbidden),
            "{peer_name} re-emitted {forbidden}"
        );
    }
}

#[tokio::test]
async fn turning_scope_off_omits_values_without_tombstoning_them() {
    use tauminus_app::ports::{Secret, SyncedIdentity};
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let (a, b, root) = pair("scope-restore").await;
    let mut data = project_data("scope-device-home");
    data.settings = Some(SettingsDoc::default());
    data.settings
        .as_mut()
        .unwrap()
        .app
        .insert("appearance.theme".into(), Setting::Text("light".into()));
    data.identities.push(SyncedIdentity {
        id: "team".into(),
        name: "team".into(),
        user: None,
        password: Some(Secret::new("credential-canary".into())),
        private_key: None,
        passphrase: None,
        certificate: None,
    });
    let mut local = sync_projects(&a.remote, data.clone()).await.data;
    local.preferences.credentials = false;
    local.preferences.records.projects = false;
    local.preferences.settings = false;
    let local = sync_projects(&a.remote, local).await.data;
    let objects = objects(&Folder::new(root.join("target")), &a.remote.inner.key);
    assert_eq!(objects.len(), 1);
    let wire = &objects[0].1;
    assert!(wire["doc"]["records"].get("host:h1").is_some());
    assert!(wire["doc"]["records"].get("identity:team").is_none());
    assert!(wire.get("documents").is_none());
    let right = sync_projects(
        &b.remote,
        SyncData {
            settings: Some(SettingsDoc::default()),
            ..Default::default()
        },
    )
    .await
    .data;
    assert_eq!(right.identities.len(), 0);
    assert!(right.projects.synced().next().is_none());
    assert!(right.settings.as_ref().unwrap().app.is_empty());
    let mut local = local;
    local.preferences = SyncPreferences::default();
    sync_projects(&a.remote, local).await;
    let right = sync_projects(&b.remote, right).await.data;
    assert_eq!(right.identities, data.identities);
    assert_eq!(right.settings, data.settings);
    assert_eq!(project_names(&right), project_names(&data));
}

#[tokio::test]
async fn hosts_scope_reenabled_merges_edits_from_both_devices() {
    let (a, b, _) = pair("hosts-scope-reenabled").await;
    let hosts = |first: &str, second: &str| {
        let mut inventory = tauminus_domain::Inventory::default();
        inventory
            .put_host_first(new_host("h1", first, "one.test"))
            .unwrap();
        inventory
            .put_host_first(new_host("h2", second, "two.test"))
            .unwrap();
        inventory
    };
    let initial = SyncData {
        hosts: hosts("Original one", "Original two"),
        ..SyncData::default()
    };
    let mut left = sync_projects(&a.remote, initial).await.data;
    let mut right = sync_projects(&b.remote, SyncData::default()).await.data;
    left.preferences.records.hosts = false;
    left = sync_projects(&a.remote, left).await.data;

    left.hosts
        .put_host(new_host("h1", "Edited on A", "one.test"))
        .unwrap();
    right
        .hosts
        .put_host(new_host("h2", "Edited on B", "two.test"))
        .unwrap();
    right = sync_projects(&b.remote, right).await.data;
    assert_eq!(right.hosts, hosts("Original one", "Edited on B"));

    // Publish an enabled record while A observes B's new object with hosts off.
    left.snippets.put(snippet("s1", "pwd")).unwrap();
    left = sync_projects(&a.remote, left).await.data;
    assert_eq!(left.hosts, hosts("Edited on A", "Original two"));
    let omitted = published_scope_doc(&a);
    assert!(omitted.records.contains_key("snippet:s1"));
    assert!(!omitted.records.keys().any(|key| {
        key.starts_with("host:") || key.starts_with("group:") || key == HOST_ORDER_RECORD
    }));

    left.preferences.records.hosts = true;
    let left = sync_projects(&a.remote, left).await.data;
    let expected = hosts("Edited on A", "Edited on B");
    assert_eq!(left.hosts, expected);
    let published = lists_of(&published_scope_doc(&a)).unwrap().0;
    assert_eq!(published.hosts, expected);
    assert_eq!(published.snippets, left.snippets);
    let right = sync_projects(&b.remote, right).await.data;
    assert_eq!(right.hosts, expected);
}

#[tokio::test]
async fn snippets_scope_reenabled_merges_edits_from_both_devices() {
    let (a, b, _) = pair("snippets-scope-reenabled").await;
    let library = |first: &str, second: &str| {
        tauminus_domain::Library::new(vec![snippet("s1", first), snippet("s2", second)]).unwrap()
    };
    let initial = SyncData {
        snippets: library("echo one", "echo two"),
        ..SyncData::default()
    };
    let mut left = sync_projects(&a.remote, initial).await.data;
    let mut right = sync_projects(&b.remote, SyncData::default()).await.data;
    left.preferences.records.snippets = false;
    left = sync_projects(&a.remote, left).await.data;

    left.snippets.put(snippet("s1", "echo A")).unwrap();
    right.snippets.put(snippet("s2", "echo B")).unwrap();
    right = sync_projects(&b.remote, right).await.data;
    assert_eq!(right.snippets, library("echo one", "echo B"));

    // A has read B's edit by sequence number before it re-enables snippets.
    left.hosts
        .put_host(new_host("h1", "Published host", "one.test"))
        .unwrap();
    left = sync_projects(&a.remote, left).await.data;
    assert_eq!(left.snippets, library("echo A", "echo two"));
    let omitted = published_scope_doc(&a);
    assert!(omitted.records.contains_key("host:h1"));
    assert!(
        !omitted
            .records
            .keys()
            .any(|key| key.starts_with("snippet:"))
    );

    left.preferences.records.snippets = true;
    let left = sync_projects(&a.remote, left).await.data;
    let expected = library("echo A", "echo B");
    assert_eq!(left.snippets, expected);
    let published = lists_of(&published_scope_doc(&a)).unwrap().0;
    assert_eq!(published.snippets, expected);
    assert_eq!(published.hosts, left.hosts);
    let right = sync_projects(&b.remote, right).await.data;
    assert_eq!(right.snippets, expected);
}

fn published_scope_doc(device: &Device) -> Doc {
    let inner = &device.remote.inner;
    let (state, _) = inner.load().unwrap();
    let name = object_name(&state.device, state.seq);
    inner
        .read_object(&state.device, state.seq, &name)
        .unwrap()
        .doc
}

#[tokio::test]
async fn a_future_settings_part_skips_only_settings_and_is_reported_once() {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let (a, b, root) = pair("future-settings-part").await;
    let mut left = project_data("local-a");
    left.settings = Some(SettingsDoc::default());
    left.settings
        .as_mut()
        .unwrap()
        .app
        .insert("appearance.theme".into(), Setting::Text("dark".into()));
    let mut right = SyncData {
        settings: Some(SettingsDoc::default()),
        ..Default::default()
    };
    let target = Folder::new(root.join("target"));
    for name in ["one", "two"] {
        left.hosts
            .put_host(new_host("h1", name, "db.internal"))
            .unwrap();
        left = sync_projects(&a.remote, left).await.data;
        let (state, _) = a.remote.inner.load().unwrap();
        let object = object_name(&state.device, state.seq);
        let (_, mut wire) = objects(&target, &a.remote.inner.key)
            .into_iter()
            .find(|(n, _)| n == &object)
            .unwrap();
        wire["documents"]["settings"] = serde_json::json!({"version": 2, "doc": ["unknown"]});
        target.remove(&object).unwrap();
        let plain = serde_json::to_vec(&wire).unwrap();
        target
            .put_new(
                &object,
                &a.remote
                    .inner
                    .key
                    .seal(&object, &pack(&plain).unwrap())
                    .unwrap(),
            )
            .unwrap();
        let merged = sync_projects(&b.remote, right).await;
        assert_eq!(
            merged
                .notices
                .iter()
                .filter(|n| n.contains("newer setting format"))
                .count(),
            usize::from(name == "one")
        );
        right = merged.data;
        assert!(right.settings.as_ref().unwrap().app.is_empty());
        assert_eq!(
            right
                .hosts
                .host(&HostId::parse("h1").unwrap())
                .unwrap()
                .label
                .as_str(),
            name
        );
        assert_eq!(project_names(&right), ["alpha", "beta", "gamma"]);
    }
}

#[tokio::test]
async fn an_interrupted_settings_save_keeps_the_peers_stamp_on_restart() {
    use tauminus_domain::settings::{SettingsDoc, Value as Setting};
    let parts = [
        SyncPart::Identities,
        SyncPart::Hosts,
        SyncPart::Projects,
        SyncPart::Snippets,
        SyncPart::Settings,
    ];
    for (count, last) in parts.iter().enumerate() {
        let (a, b, root) = pair(&format!("settings-save-{count}")).await;
        let blank = SyncData {
            settings: Some(SettingsDoc::default()),
            ..Default::default()
        };
        let mut left = sync_projects(&a.remote, blank.clone()).await.data;
        let mut disk = sync_projects(&b.remote, blank).await.data;
        left.settings
            .as_mut()
            .unwrap()
            .app
            .insert("appearance.theme".into(), Setting::Text("light".into()));
        sync_projects(&a.remote, left).await;
        let merged = b.remote.merge(disk.clone()).await.unwrap();
        // The last file made it to disk, but its adoption did not.
        for part in &parts[..count] {
            b.remote.adopt(*part).await.unwrap();
        }
        if *last == SyncPart::Settings {
            disk.settings = merged.data.settings;
        }
        let b = restarted(b, &root, "b");
        let recovered = sync_projects(&b.remote, disk).await.data;
        assert_eq!(
            recovered.settings.unwrap().app["appearance.theme"],
            Setting::Text("light".into())
        );
        let saved = b
            .remote
            .inner
            .load_doc(&Kind::Settings.path(&b.remote.inner, "doc"), "settings.doc")
            .unwrap()
            .unwrap();
        assert_eq!(
            saved.records["setting:app"].fields["appearance.theme"]
                .at
                .device,
            a.remote.inner.load().unwrap().0.device
        );
    }
}

#[tokio::test]
async fn project_documents_from_old_or_newer_peers_do_not_disrupt_host_sync() {
    let (a, b, root) = pair("project-versions").await;
    let mut a_data = sync_projects(&a.remote, project_data("a-local")).await.data;
    let b_data = sync_projects(&b.remote, project_data("b-local")).await.data;
    let target = Folder::new(root.join("target"));
    let key = &a.remote.inner.key;
    let mut b_data = b_data;
    for (label, future) in [
        ("old peer", false),
        ("newer peer", true),
        ("newer again", true),
    ] {
        a_data
            .hosts
            .put_host(new_host("h1", label, "db.internal"))
            .unwrap();
        move_gamma(&mut a_data);
        a_data = sync_projects(&a.remote, a_data).await.data;
        let (state, _) = a.remote.inner.load().unwrap();
        let name = object_name(&state.device, state.seq);
        let (_, mut payload) = objects(&target, key)
            .into_iter()
            .find(|(n, _)| *n == name)
            .unwrap();
        if future {
            // A reader must be able to skip a version whose doc cannot parse as a Doc.
            payload["documents"]["projects"] = serde_json::json!({"version": interchange::PROJECTS_VERSION + 1, "doc": ["future"]});
        } else {
            payload.as_object_mut().unwrap().remove("documents");
        }
        target.remove(&name).unwrap();
        let plain = serde_json::to_vec(&payload).unwrap();
        target
            .put_new(&name, &key.seal(&name, &pack(&plain).unwrap()).unwrap())
            .unwrap();
        let result = sync_projects(&b.remote, b_data).await;
        b_data = result.data;
        assert_eq!(
            b_data
                .hosts
                .host(&HostId::parse("h1").unwrap())
                .unwrap()
                .label
                .as_str(),
            label
        );
        assert_eq!(project_names(&b_data), ["alpha", "beta", "gamma"]);
        assert_eq!(
            result
                .notices
                .iter()
                .filter(|n| n.contains("newer project format"))
                .count(),
            usize::from(label == "newer peer")
        );
    }
}

#[tokio::test]
async fn projects_are_republished_after_an_older_build_rewrites_its_own_state() {
    let (a, b, root) = pair("project-downgrade").await;
    let mut a_data = sync_projects(&a.remote, project_data("a-local")).await.data;
    let b_data = sync_projects(&b.remote, project_data("b-local")).await.data;
    move_gamma(&mut a_data);
    let a_data = sync_projects(&a.remote, a_data).await.data;
    let target = Folder::new(root.join("target"));
    let key = &a.remote.inner.key;
    let base_path = Kind::Projects.path(&a.remote.inner, "doc");
    let base = std::fs::read(&base_path).unwrap();

    // The older build writes its next object and rewrites only the legacy header.
    let (mut state, _) = a.remote.inner.load().unwrap();
    let old_name = object_name(&state.device, state.seq);
    let (_, mut payload) = objects(&target, key)
        .into_iter()
        .find(|(name, _)| *name == old_name)
        .unwrap();
    target.remove(&old_name).unwrap();
    state.seq += 1;
    let name = object_name(&state.device, state.seq);
    payload["seq"] = Value::from(state.seq);
    payload.as_object_mut().unwrap().remove("documents");
    let plain = serde_json::to_vec(&payload).unwrap();
    target
        .put_new(&name, &key.seal(&name, &pack(&plain).unwrap()).unwrap())
        .unwrap();
    let mut header = serde_json::to_value(state).unwrap();
    header.as_object_mut().unwrap().remove("projectSync");
    a.remote
        .inner
        .save_local(&a.remote.inner.state_path, "state", &header)
        .unwrap();
    let b_data = sync_projects(&b.remote, b_data).await.data;
    assert_eq!(project_names(&b_data), ["alpha", "beta", "gamma"]);

    sync_projects(&a.remote, a_data).await;
    assert_eq!(std::fs::read(base_path).unwrap(), base);
    let b_data = sync_projects(&b.remote, b_data).await.data;
    assert_eq!(project_names(&b_data), ["gamma", "alpha", "beta"]);
}

#[tokio::test]
async fn a_restart_after_saving_projects_keeps_the_staged_order_stamps() {
    let (a, b, root) = pair("project-stage").await;
    let mut a_data = sync_projects(&a.remote, project_data("a-local")).await.data;
    let b_data = sync_projects(&b.remote, project_data("b-local")).await.data;
    move_gamma(&mut a_data);
    sync_projects(&a.remote, a_data).await;

    let target = Folder::new(root.join("target"));
    let before = target.list().unwrap();
    let merged = b.remote.merge(b_data).await.unwrap();
    b.remote.adopt(SyncPart::Identities).await.unwrap();
    b.remote.adopt(SyncPart::Hosts).await.unwrap();
    // The project file was saved with the merged order, but adopt did not run.
    let b = restarted(b, &root, "b");
    let merged = sync_projects(&b.remote, merged.data).await;
    assert_eq!(project_names(&merged.data), ["gamma", "alpha", "beta"]);
    assert_eq!(target.list().unwrap(), before);
    let base = b
        .remote
        .inner
        .load_doc(&Kind::Projects.path(&b.remote.inner, "doc"), "projects.doc")
        .unwrap()
        .unwrap();
    let (a_state, _) = a.remote.inner.load().unwrap();
    assert_eq!(
        base.records["project:gamma"].fields["order"].at.device,
        a_state.device
    );
}

fn append_projects(data: &mut SyncData, prefix: &str, count: u32) {
    use tauminus_domain::{HostPath, ProjectId};

    let mut projects: Vec<_> = data.projects.synced().cloned().collect();
    let template = projects.last().unwrap().clone();
    for offset in 1..=count {
        let id = format!("{prefix}-{offset}");
        let mut project = template.clone();
        project.id = ProjectId::parse(&id).unwrap();
        project.path = HostPath::parse_stored(&format!("/work/{id}")).unwrap();
        project.name = Label::parse(&id).unwrap();
        project.order += offset;
        projects.push(project);
    }
    data.projects.replace_synced(projects).unwrap();
}

#[tokio::test]
async fn concurrent_appends_normalize_ties_without_publishing_new_order_stamps() {
    let (a, b, root) = pair("project-ties").await;
    let mut a_data = sync_projects(&a.remote, project_data("a-local")).await.data;
    let mut b_data = sync_projects(&b.remote, project_data("b-local")).await.data;
    append_projects(&mut a_data, "append-a", 1);
    append_projects(&mut b_data, "append-b", 1);
    let a_data = sync_projects(&a.remote, a_data).await.data;
    let b_data = sync_projects(&b.remote, b_data).await.data;
    let target = Folder::new(root.join("target"));
    let before = target.list().unwrap();
    let a_data = sync_projects(&a.remote, a_data).await.data;
    assert_eq!(project_names(&a_data), project_names(&b_data));
    assert_eq!(
        project_names(&a_data),
        ["alpha", "beta", "gamma", "append-a-1", "append-b-1"]
    );
    assert!(b_data.projects.synced().map(|p| p.order).eq(0..5));
    sync_projects(&a.remote, a_data).await;
    sync_projects(&b.remote, b_data).await;
    assert_eq!(target.list().unwrap(), before);
    for device in [&a, &b] {
        let base = device
            .remote
            .inner
            .load_doc(
                &Kind::Projects.path(&device.remote.inner, "doc"),
                "projects.doc",
            )
            .unwrap()
            .unwrap();
        for id in ["project:append-a-1", "project:append-b-1"] {
            assert_eq!(base.records[id].fields["order"].value.as_f64(), Some(3.0));
        }
    }
}

#[tokio::test]
async fn appending_after_a_rank_tie_does_not_undo_a_peers_reorder() {
    use tauminus_domain::ProjectId;

    let (a, b, _root) = pair("project-add-reorder").await;
    let mut a_data = project_data("a-local");
    let mut b_data = project_data("b-local");
    let alpha = a_data.projects.synced().next().unwrap().clone();
    let beta = b_data.projects.synced().nth(1).unwrap().clone();
    a_data.projects.replace_synced(vec![]).unwrap();
    b_data.projects.replace_synced(vec![]).unwrap();
    let mut a_data = sync_projects(&a.remote, a_data).await.data;
    let mut b_data = sync_projects(&b.remote, b_data).await.data;
    a_data.projects.replace_synced(vec![alpha]).unwrap();
    b_data.projects.replace_synced(vec![beta]).unwrap();
    let a_data = sync_projects(&a.remote, a_data).await.data;
    let mut b_data = sync_projects(&b.remote, b_data).await.data;
    let mut a_data = sync_projects(&a.remote, a_data).await.data;
    assert_eq!(project_names(&a_data), ["alpha", "beta"]);
    assert_eq!(project_names(&a_data), project_names(&b_data));

    // A appends while offline. B publishes its reorder before A reconnects.
    append_projects(&mut a_data, "added", 1);
    b_data
        .projects
        .move_relative(
            &ProjectId::parse("beta").unwrap(),
            &tauminus_domain::ProjectMoveTarget::StepUp,
        )
        .unwrap();
    let b_data = sync_projects(&b.remote, b_data).await.data;
    let a_data = sync_projects(&a.remote, a_data).await.data;
    let b_data = sync_projects(&b.remote, b_data).await.data;
    assert_eq!(project_names(&a_data), ["beta", "alpha", "added-1"]);
    assert_eq!(project_names(&a_data), project_names(&b_data));
}

#[tokio::test]
async fn a_project_merge_over_the_limit_keeps_the_previous_base_and_is_retried() {
    use tauminus_domain::{MAX_PROJECTS_PER_HOST, ProjectId};

    let (a, b, _root) = pair("project-limit").await;
    let mut a_data = sync_projects(&a.remote, project_data("a-local")).await.data;
    let mut b_data = sync_projects(&b.remote, project_data("b-local")).await.data;
    let base_path = Kind::Projects.path(&b.remote.inner, "doc");
    let before = std::fs::read(&base_path).unwrap();
    append_projects(
        &mut a_data,
        "append-a",
        u32::try_from(MAX_PROJECTS_PER_HOST - 3).unwrap(),
    );
    append_projects(&mut b_data, "append-b", 1);
    a_data
        .hosts
        .put_host(new_host("h1", "renamed host", "db.internal"))
        .unwrap();
    sync_projects(&a.remote, a_data).await;

    let result = sync_projects(&b.remote, b_data.clone()).await;
    assert_eq!(result.data.projects, b_data.projects);
    assert_eq!(std::fs::read(&base_path).unwrap(), before);
    assert_eq!(
        result
            .data
            .hosts
            .host(&HostId::parse("h1").unwrap())
            .unwrap()
            .label
            .as_str(),
        "renamed host"
    );
    assert!(
        result
            .notices
            .iter()
            .any(|n| n.contains("projects on one host"))
    );

    b_data = result.data;
    b_data
        .projects
        .remove(&ProjectId::parse("append-b-1").unwrap())
        .unwrap();
    let result = sync_projects(&b.remote, b_data).await;
    assert_eq!(result.notices, Vec::<String>::new());
    assert_eq!(result.data.projects.synced().count(), MAX_PROJECTS_PER_HOST);
}

#[tokio::test]
async fn two_devices_edit_one_host_offline_and_sync_without_losing_either() {
    let (a, b, root) = pair("offline").await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    assert_eq!(b.host("h1").await.unwrap().label.as_str(), "db");

    // Offline: A renames the host, B sets its port and a tag.
    a.hosts
        .edit(|i| {
            let mut host = i.host(&HostId::parse("h1").unwrap()).unwrap().clone();
            host.label = Label::parse("db-primary").unwrap();
            i.put_host(host)
        })
        .await
        .unwrap();
    b.hosts
        .edit(|i| {
            let mut host = i.host(&HostId::parse("h1").unwrap()).unwrap().clone();
            host.settings.port = Some(2222);
            host.set_tags(vec![tauminus_domain::Tag::parse("prod").unwrap()])?;
            i.put_host(host)
        })
        .await
        .unwrap();
    a.sync().await;
    let on_b = b.sync().await;
    assert!(on_b.clashes.is_empty(), "{:?}", on_b.clashes);
    a.sync().await;
    for device in [&a, &b] {
        let host = device.host("h1").await.unwrap();
        assert_eq!(host.label.as_str(), "db-primary");
        assert_eq!(host.settings.port, Some(2222));
        assert_eq!(host.tags().len(), 1);
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn the_target_holds_only_ciphertext() {
    let (a, b, root) = pair("cipher").await;
    let canary = "canary-7f3a.internal";
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "canary-label-91c", canary)))
        .await
        .unwrap();
    a.snippets
        .edit(|l| {
            l.put(tauminus_domain::Snippet::new(
                tauminus_domain::SnippetId::parse("s1").unwrap(),
                Label::parse("deploy").unwrap(),
                None,
                "echo canary-body-55e".into(),
            )?)
        })
        .await
        .unwrap();
    let mut data = project_data("private-home");
    data.hosts = a.hosts.snapshot().await;
    data.snippets = a.snippets.snapshot().await;
    data.projects
        .rename(
            &tauminus_domain::ProjectId::parse("alpha").unwrap(),
            Label::parse("project-canary-482").unwrap(),
        )
        .unwrap();
    let mut settings = tauminus_domain::settings::SettingsDoc::default();
    settings.app.insert(
        "future.label".into(),
        tauminus_domain::settings::Value::Text("setting-canary-913".into()),
    );
    data.settings = Some(settings);
    let sent = sync_projects(&a.remote, data).await.data;
    let received = sync_projects(
        &b.remote,
        SyncData {
            settings: Some(tauminus_domain::settings::SettingsDoc::default()),
            ..SyncData::default()
        },
    )
    .await
    .data;
    assert_eq!(received.settings, sent.settings);
    assert!(project_names(&received).contains(&"project-canary-482"));
    let mut files = 0;
    let mut stack = vec![root.join("target")];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            files += 1;
            let bytes = std::fs::read(&path).unwrap();
            assert!(
                bytes.starts_with(b"TMS1") || bytes.starts_with(b"TMK1"),
                "{path:?} is not sealed"
            );
            // Long enough that random ciphertext holds none by chance: a
            // two-byte id would turn up in one object in a few dozen.
            for secret in [
                canary,
                "canary-label-91c",
                "canary-body-55e",
                "project-canary-482",
                "setting-canary-913",
            ] {
                assert!(
                    !bytes.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "{secret} in {path:?}"
                );
            }
            for secret in [
                canary,
                "canary-label-91c",
                "deploy",
                "h1",
                "project-canary-482",
                "setting-canary-913",
            ] {
                assert!(
                    !path.to_string_lossy().contains(secret),
                    "{secret} in a name"
                );
            }
        }
    }
    // The key file, and one object per device: older ones are gone.
    assert_eq!(files, 3);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn the_same_field_changed_on_both_devices_keeps_the_later_and_names_the_other() {
    let (a, b, root) = pair("clash").await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    for (device, label) in [(&a, "from-a"), (&b, "from-b")] {
        device
            .hosts
            .edit(|i| {
                let mut host = i.host(&HostId::parse("h1").unwrap()).unwrap().clone();
                host.label = Label::parse(label).unwrap();
                i.put_host(host)
            })
            .await
            .unwrap();
    }
    a.sync().await;
    let on_b = b.sync().await;
    assert_eq!(on_b.clashes.len(), 1, "{:?}", on_b.clashes);
    let clash = &on_b.clashes[0];
    assert_eq!(clash.field, "label");
    assert_eq!(
        [clash.kept.as_str(), clash.lost.as_str()]
            .iter()
            .copied()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from(["from-a", "from-b"])
    );
    a.sync().await;
    assert_eq!(
        a.host("h1").await.unwrap().label,
        b.host("h1").await.unwrap().label,
        "both devices settle on one"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_delete_wins_over_a_later_edit_on_another_device() {
    let (a, b, root) = pair("delete").await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    a.hosts
        .edit(|i| i.remove_host(&HostId::parse("h1").unwrap()).map(|_| ()))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    b.hosts
        .edit(|i| {
            let mut host = i.host(&HostId::parse("h1").unwrap()).unwrap().clone();
            host.settings.port = Some(2200);
            i.put_host(host)
        })
        .await
        .unwrap();
    a.sync().await;
    let on_b = b.sync().await;
    assert_eq!(on_b.clashes.len(), 1, "{:?}", on_b.clashes);
    a.sync().await;
    assert!(a.host("h1").await.is_none());
    assert!(b.host("h1").await.is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_snapshot_is_written_at_the_hosts_version_older_peers_read() {
    // The newest hosts version a peer from before version 13 accepts.
    const OLDEST_PEER_READS: u32 = 12;
    let (a, _b, root) = pair("wire").await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    let target = Folder::new(root.join("target"));
    let key = join(&target, "correct horse").unwrap();
    let mut seen = 0;
    for name in target.list().unwrap() {
        let Ok(object) = target.get(&name, MAX_PLAIN) else {
            continue;
        };
        let Ok(packed) = key.open(&name, &object) else {
            continue;
        };
        let Ok(plain) = unpack(&packed, MAX_PLAIN) else {
            continue;
        };
        let Ok(header) = serde_json::from_slice::<Header>(&plain) else {
            continue;
        };
        // The check an older reader runs before it parses the doc.
        assert!(header.hosts_version <= OLDEST_PEER_READS, "{name}");
        assert_eq!(header.hosts_version, interchange::HOSTS_WIRE_VERSION);
        seen += 1;
    }
    assert!(seen > 0, "no object was read back");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_description_raises_the_snippet_wire_version_and_reaches_the_other_device() {
    let (a, b, root) = pair("snippet-description-wire").await;
    let target = Folder::new(root.join("target"));
    let key = join(&target, "correct horse").unwrap();
    let newest = || {
        let (published, _) = a.remote.inner.load().unwrap();
        let name = object_name(&published.device, published.seq);
        objects(&target, &key)
            .into_iter()
            .find(|(n, _)| *n == name)
            .unwrap()
            .1
    };
    a.snippets
        .edit(|lib| lib.put(snippet("s1", "pwd")))
        .await
        .unwrap();
    a.sync().await;
    assert_eq!(newest()["snippetsVersion"], 1);
    a.snippets
        .edit(|lib| {
            lib.put(snippet("s1", "pwd").with_description("Show working directory".into())?)
        })
        .await
        .unwrap();
    a.sync().await;
    assert_eq!(newest()["snippetsVersion"], 2);
    b.sync().await;
    let id = tauminus_domain::SnippetId::parse("s1").unwrap();
    assert_eq!(
        b.snippets.snapshot().await.get(&id).unwrap().description(),
        "Show working directory"
    );
    // B retains the described version while A clears it and adds a host.
    a.snippets
        .edit(|lib| lib.put(snippet("s1", "pwd")))
        .await
        .unwrap();
    a.hosts
        .edit(|hosts| hosts.put_host(new_host("extra", "Extra", "extra.example")))
        .await
        .unwrap();
    a.sync().await;
    let cleared = newest();
    assert_eq!(cleared["snippetsVersion"], 1);
    let doc: Doc = serde_json::from_value(cleared["doc"].clone()).unwrap();
    assert!(
        doc.records["snippet:s1"].fields["description"]
            .value
            .is_null()
    );
    b.snippets
        .edit(|lib| lib.put(snippet("s2", "date")))
        .await
        .unwrap();
    b.sync().await;
    assert_eq!(
        b.snippets.snapshot().await.get(&id).unwrap().description(),
        ""
    );
    assert!(b.host("extra").await.is_some());
    a.sync().await;
    assert_eq!(
        a.snippets.snapshot().await.get(&id).unwrap().description(),
        ""
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn a_schema_one_peer_keeps_shared_certificates_intact_until_it_upgrades() {
    use tauminus_app::ports::{Secret, SyncedIdentity};

    let (a, mut b, root) = pair("certificate-schema").await;
    let target = Folder::new(root.join("target"));
    let key = join(&target, "correct horse").unwrap();
    Arc::get_mut(&mut b.remote.inner).unwrap().max_schema = BASE_SCHEMA;
    let mut local = SyncData {
        identities: vec![SyncedIdentity {
            id: "shared-key".into(),
            name: "Shared key".into(),
            user: None,
            password: None,
            private_key: Some(Secret::new("key".into())),
            passphrase: None,
            certificate: None,
        }],
        ..SyncData::default()
    };
    sync_projects(&a.remote, local.clone()).await;
    let original = sync_projects(&b.remote, SyncData::default()).await.data;
    assert_eq!(original.identities, local.identities);
    assert!(
        objects(&target, &key)
            .iter()
            .all(|(_, p)| p["schema"] == BASE_SCHEMA)
    );

    local.identities[0].certificate = Some("user certificate".into());
    let staged = a.remote.merge(local.clone()).await.unwrap();
    assert_eq!(staged.data.identities, local.identities);
    let local_header = || {
        a.remote
            .inner
            .read_local(&a.remote.inner.state_path, "state")
            .unwrap()
            .unwrap()
    };
    // This is the actual schema-one local decoder. A downgrade cannot use
    // a staged or published base without first reading its metadata.
    assert!(serde_json::from_slice::<State>(&local_header()).is_err());
    for part in [
        SyncPart::Identities,
        SyncPart::Hosts,
        SyncPart::Projects,
        SyncPart::Settings,
        SyncPart::Snippets,
    ] {
        a.remote.adopt(part).await.unwrap();
    }
    a.remote.publish().await.unwrap();
    assert!(serde_json::from_slice::<State>(&local_header()).is_err());
    let before = objects(&target, &key);
    assert!(
        before
            .iter()
            .any(|(_, p)| p["schema"] == CERTIFICATE_SCHEMA)
    );
    let seen = std::fs::read(&b.remote.inner.state_path).unwrap();
    assert!(matches!(
        b.remote.merge(original.clone()).await,
        Err(SyncError::Newer(_))
    ));
    b.remote.publish().await.unwrap();
    assert_eq!(std::fs::read(&b.remote.inner.state_path).unwrap(), seen);
    assert_eq!(objects(&target, &key), before);

    Arc::get_mut(&mut b.remote.inner).unwrap().max_schema = SCHEMA;
    let restored = sync_projects(&b.remote, original).await.data;
    assert_eq!(restored.identities, local.identities);
    local.identities.clear();
    sync_projects(&a.remote, local).await;
    let (state, _) = a.remote.inner.load().unwrap();
    assert!(
        objects(&target, &key)
            .iter()
            .any(|(_, p)| p["device"] == state.device
                && p["seq"] == state.seq
                && p["schema"] == BASE_SCHEMA)
    );
    assert!(serde_json::from_slice::<State>(&local_header()).is_ok());
    let _ = std::fs::remove_dir_all(root);
}

/// Every object on the target that opens, with its name and payload JSON.
fn objects(target: &Folder, key: &SyncKey) -> Vec<(String, Value)> {
    target
        .list()
        .unwrap()
        .into_iter()
        .filter_map(|name| {
            let object = target.get(&name, MAX_PLAIN).ok()?;
            let packed = key.open(&name, &object).ok()?;
            let plain = unpack(&packed, MAX_PLAIN).ok()?;
            Some((name, serde_json::from_slice(&plain).ok()?))
        })
        .collect()
}

#[tokio::test]
async fn a_peer_s_retired_ai_output_survives_a_merge_and_a_republish_unchanged() {
    let (a, b, root) = pair("legacy").await;
    let target = Folder::new(root.join("target"));
    let key = join(&target, "correct horse").unwrap();
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    // Model an older build's object: its host record holds an explicit
    // `aiOutput: false`, which the review list's approval covers.
    // A record on the wire is `[deleted, {field: [ms, n, device, value]}]`.
    let (name, mut payload) = objects(&target, &key)
        .into_iter()
        .find(|(_, p)| p["doc"]["records"]["host:h1"].is_array())
        .expect("a's object");
    let mut cell = payload["doc"]["records"]["host:h1"][1]["label"].clone();
    cell[3] = serde_json::json!(false);
    payload["doc"]["records"]["host:h1"][1]["settings.aiOutput"] = cell.clone();
    target.remove(&name).unwrap();
    target
        .put_new(
            &name,
            &key.seal(&name, &pack(payload.to_string().as_bytes()).unwrap())
                .unwrap(),
        )
        .unwrap();
    // The new build merges, saves its local files, and republishes.
    b.sync().await;
    b.sync().await;
    assert!(b.host("h1").await.is_some());
    let local = std::fs::read_to_string(root.join("b").join("hosts.json")).unwrap();
    assert!(!local.contains("aiOutput"), "{local}");
    // What b published still holds the field, same value and same stamp, and
    // none of its objects tombstones it, so an old reader rebuilds the same
    // record and its approval still covers it.
    let mut b_objects = 0;
    for (n, p) in objects(&target, &key) {
        if p["device"] == payload["device"] {
            continue;
        }
        assert_eq!(
            p["doc"]["records"]["host:h1"][1]["settings.aiOutput"], cell,
            "{n}"
        );
        b_objects += 1;
    }
    assert!(b_objects > 0, "b published nothing");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_wrong_passphrase_and_a_newer_device_stop_the_sync() {
    let (a, b, root) = pair("refuse").await;
    let target = Folder::new(root.join("target"));
    assert!(matches!(join(&target, "wrong"), Err(SyncError::Sealed(_))));
    a.sync().await;
    // A device on a newer format writes its object.
    let key = join(&target, "correct horse").unwrap();
    let device = "ffffffffffffffffffffffffffffffff";
    let name = object_name(device, 1);
    let payload = serde_json::json!({
        "schema": SCHEMA + 1, "hostsVersion": 99, "snippetsVersion": 1,
        "device": device, "seq": 1, "doc": {"devices": [], "records": {}}
    });
    target
        .put_new(
            &name,
            &key.seal(&name, &pack(payload.to_string().as_bytes()).unwrap())
                .unwrap(),
        )
        .unwrap();
    let result = Syncer::default()
        .run(&b.hosts, &b.snippets, None, None, &b.trust, &b.remote)
        .await;
    assert!(
        matches!(
            result,
            Err(tauminus_app::SyncRunError::Sync(SyncError::Newer(_)))
        ),
        "{result:?}"
    );
    // A forged object, sealed with another key, is not read, and the sync
    // goes on with what the other devices wrote.
    target.remove(&name).unwrap();
    let forged = SyncKey::random().unwrap().seal(&name, b"{}").unwrap();
    target.put_new(&name, &forged).unwrap();
    let merged = b.sync().await;
    assert_eq!(merged.notices.len(), 1, "{:?}", merged.notices);
    assert!(
        merged.notices[0].contains("were not read"),
        "{:?}",
        merged.notices
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn an_older_object_offered_again_is_not_read() {
    let (a, b, root) = pair("replay").await;
    let target = Folder::new(root.join("target"));
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    let old_name = target
        .list()
        .unwrap()
        .into_iter()
        .find(|n| n != KEY)
        .unwrap();
    let old = target.get(&old_name, MAX_OBJECT).unwrap();
    a.hosts
        .edit(|i| i.remove_host(&HostId::parse("h1").unwrap()).map(|_| ()))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    assert!(b.host("h1").await.is_none());
    // The newer object withheld, the old one put back: B keeps what it has.
    for name in target.list().unwrap().into_iter().filter(|n| n != KEY) {
        target.remove(&name).unwrap();
    }
    target.put_new(&old_name, &old).unwrap();
    b.sync().await;
    assert!(
        b.host("h1").await.is_none(),
        "the replay brought nothing back"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_sync_that_changed_nothing_writes_nothing() {
    let (a, b, root) = pair("idle").await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    let target = Folder::new(root.join("target"));
    let before = target.list().unwrap();
    a.sync().await;
    b.sync().await;
    assert_eq!(target.list().unwrap(), before, "no new objects");
    // An edit is published again.
    a.hosts
        .edit(|i| i.put_host(new_host("h2", "web", "web.internal")))
        .await
        .unwrap();
    a.sync().await;
    assert_ne!(target.list().unwrap(), before);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_damaged_newest_object_falls_back_to_the_one_before() {
    let (a, b, root) = pair("fallback").await;
    let target = Folder::new(root.join("target"));
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    let good = target
        .list()
        .unwrap()
        .into_iter()
        .find(|n| n != KEY)
        .unwrap();
    let (device, seq) = parse_object(&good).unwrap();
    // A newer object for A, damaged: B reads A's good one instead.
    target
        .put_new(&object_name(device, seq + 1), b"TMS1 not sealed")
        .unwrap();
    let merged = b.sync().await;
    assert!(b.host("h1").await.is_some());
    assert_eq!(merged.notices.len(), 1, "{:?}", merged.notices);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_short_passphrase_is_refused() {
    let root = scratch("short");
    let target = Folder::new(root.join("target"));
    assert!(matches!(
        create(&target, "short", Kdf::LEAST),
        Err(SyncError::Sealed(_))
    ));
    let _ = std::fs::remove_dir_all(&root);
}

async fn rename(device: &Device, id: &str, label: &str) {
    device
        .hosts
        .edit(|i| {
            let mut host = i.host(&HostId::parse(id).unwrap()).unwrap().clone();
            host.label = Label::parse(label).unwrap();
            i.put_host(host)
        })
        .await
        .unwrap();
}

async fn label(device: &Device, id: &str) -> Option<String> {
    device.host(id).await.map(|h| h.label.as_str().to_owned())
}

/// Two devices that both hold host `h1`, labelled `db`.
async fn shared(name: &str) -> (Device, Device, PathBuf) {
    let (a, b, root) = pair(name).await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    (a, b, root)
}

#[tokio::test]
async fn a_sync_cut_short_after_writing_is_redone_whole() {
    let (a, b, root) = shared("redo").await;
    let state = root.join("a").join("sync-state.json");
    let saved = std::fs::read(&state).unwrap();
    rename(&a, "h1", "db-2").await;
    a.sync().await;
    // As if it stopped before saving its state: the object is out, the
    // state is the one before.
    std::fs::write(&state, &saved).unwrap();
    rename(&a, "h1", "db-3").await;
    a.sync().await;
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("db-3"));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_sync_whose_publish_failed_does_not_take_others_values_for_its_own() {
    let (a, b, root) = shared("down").await;
    rename(&b, "h1", "v1").await;
    b.sync().await;
    // A has an edit of its own to publish, takes v1 and saves both, but the
    // target is gone before it publishes.
    a.hosts
        .edit(|i| i.put_host(new_host("h2", "web", "web.internal")))
        .await
        .unwrap();
    let target = root.join("target");
    let aside = root.join("target-away");
    let local = SyncData {
        hosts: a.hosts.snapshot().await,
        snippets: a.snippets.snapshot().await,
        identities: Vec::new(),
        ..SyncData::default()
    };
    let merged = a.remote.merge(local.clone()).await.unwrap();
    assert!(
        a.hosts
            .replace_if(&local.hosts, merged.data.hosts.clone())
            .await
            .unwrap()
    );
    a.remote.adopt(SyncPart::Hosts).await.unwrap();
    a.remote.adopt(SyncPart::Projects).await.unwrap();
    a.remote.adopt(SyncPart::Settings).await.unwrap();
    a.remote.adopt(SyncPart::Snippets).await.unwrap();
    a.remote.adopt(SyncPart::Identities).await.unwrap();
    // A file where the folder was: nothing can be written there.
    std::fs::rename(&target, &aside).unwrap();
    std::fs::write(&target, b"").unwrap();
    assert!(a.remote.publish().await.is_err());
    std::fs::remove_file(&target).unwrap();
    std::fs::rename(&aside, &target).unwrap();
    // B renames again; A's next sync must not undo it.
    rename(&b, "h1", "v2").await;
    b.sync().await;
    a.sync().await;
    assert_eq!(label(&a, "h1").await.as_deref(), Some("v2"));
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("v2"));
    assert!(b.host("h2").await.is_some(), "A's edit got out after all");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn rotation_retires_a_credential_when_unrelated_tombstones_expire() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use tauminus_app::ports::{Secret, SyncedIdentity};
    use tauminus_domain::ProjectId;

    const START: u64 = 1_700_000_000_000;
    static NOW: AtomicU64 = AtomicU64::new(START);
    let root = scratch("rotation-expiry");
    let target = Arc::new(Folder::new(root.join("target")));
    let key = create(target.as_ref(), "correct horse", Kdf::LEAST).unwrap();
    let remote = Remote::with_clock(target.clone(), key, root.join("state"), || {
        NOW.load(Ordering::SeqCst)
    });
    let identity = |id: &str| SyncedIdentity {
        id: id.into(),
        name: id.into(),
        user: None,
        password: None,
        private_key: Some(Secret::new("fixture key".into())),
        passphrase: None,
        certificate: None,
    };
    let mut data = project_data("local");
    data.identities = vec![identity("retired"), identity("unrelated")];
    let mut data = sync_projects(&remote, data).await.data;
    data.identities.retain(|i| i.id == "retired");
    data.projects
        .remove(&ProjectId::parse("alpha").unwrap())
        .unwrap();
    let data = sync_projects(&remote, data).await.data;
    NOW.store(START + TOMBSTONE_MS - 1, Ordering::SeqCst);
    let mut data = sync_projects(&remote, data).await.data;
    let before = remote.inner.load().unwrap().0;
    let previous = object_name(&before.device, before.seq);
    let old = remote
        .inner
        .read_object(&before.device, before.seq, &previous)
        .unwrap();
    assert!(old.doc.records["identity:retired"].alive());
    assert!(!old.doc.records["identity:unrelated"].alive());
    let mut projects = Read::default();
    projects.merge_documents(&before.device, old.documents);
    assert!(!projects.projects.doc.records["project:alpha"].alive());

    NOW.store(START + TOMBSTONE_MS, Ordering::SeqCst);
    let mut cert = identity("certified");
    cert.certificate = Some("test certificate".into());
    data.identities = vec![cert];
    sync_projects(&remote, data).await;
    let after = remote.inner.load().unwrap().0;
    let replacement = object_name(&after.device, after.seq);
    let durable = remote
        .inner
        .read_object(&after.device, after.seq, &replacement)
        .unwrap();
    assert!(!durable.doc.records["identity:retired"].alive());
    assert!(!durable.doc.records.contains_key("identity:unrelated"));
    assert!(
        !target.list().unwrap().contains(&previous),
        "superseded credential is still on target"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn an_uncovered_predecessor_waits_for_expiry_or_a_durable_echo() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use tauminus_app::ports::{Secret, SyncedIdentity};

    const START: u64 = 1_700_000_000_000;
    static NOW: AtomicU64 = AtomicU64::new(START);
    for echo in [false, true] {
        NOW.store(START, Ordering::SeqCst);
        let root = scratch("uncovered-predecessor");
        let target = Arc::new(Folder::new(root.join("target")));
        let key = create(target.as_ref(), "correct horse", Kdf::LEAST).unwrap();
        let clock = || NOW.load(Ordering::SeqCst);
        let profile = root.join("state");
        let remote = Remote::with_clock(target.clone(), key, profile.clone(), clock);
        let mut data = project_data("local");
        sync_projects(&remote, data.clone()).await;
        let before = remote.inner.load().unwrap().0;
        let name = object_name(&before.device, before.seq);
        let key = join(&*target, "correct horse").unwrap();
        let (_, mut object) = objects(&target, &key).pop().unwrap();
        let mut doc: Doc = serde_json::from_value(object["doc"].take()).unwrap();
        let extra = doc.records["host:h1"].clone();
        doc.records.insert("host:restored-only".into(), extra);
        object["doc"] = serde_json::to_value(doc).unwrap();
        let bytes = key
            .seal(&name, &pack(&serde_json::to_vec(&object).unwrap()).unwrap())
            .unwrap();
        target.remove(&name).unwrap();
        target.put_new(&name, &bytes).unwrap();

        data.identities = vec![SyncedIdentity {
            id: "key".into(),
            name: "key".into(),
            user: None,
            password: None,
            private_key: Some(Secret::new("fixture key".into())),
            passphrase: None,
            certificate: Some("certificate".into()),
        }];
        if !echo {
            NOW.store(START + TOMBSTONE_MS - 1, Ordering::SeqCst);
        }
        let data = sync_projects(&remote, data).await.data;
        let rotated = remote.inner.load().unwrap().0;
        assert!(rotated.cleanup_due());
        assert_eq!(target.get(&name, MAX_OBJECT).unwrap(), bytes);
        drop(remote);

        let retry = Remote::with_clock(target.clone(), key, profile, clock);
        let data = sync_projects(&retry, data).await.data;
        assert_eq!(retry.inner.load().unwrap().0.seq, rotated.seq);
        assert_eq!(target.get(&name, MAX_OBJECT).unwrap(), bytes);
        if echo {
            let peer = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
            let peer_name = object_name(peer, 1);
            object["device"] = peer.into();
            object["seq"] = 1.into();
            let key = join(&*target, "correct horse").unwrap();
            let sealed = key
                .seal(
                    &peer_name,
                    &pack(&serde_json::to_vec(&object).unwrap()).unwrap(),
                )
                .unwrap();
            target.put_new(&peer_name, &sealed).unwrap();
            let data = sync_projects(&retry, data).await.data;
            let waiting = retry.inner.load().unwrap().0;
            let due = waiting.echo_due.unwrap();
            assert!(waiting.cleanup_due());
            assert_eq!(target.get(&name, MAX_OBJECT).unwrap(), bytes);
            assert_eq!(waiting.seq, rotated.seq);
            let published = object_name(&waiting.device, waiting.seq);
            assert!(
                !retry
                    .inner
                    .read_object(&waiting.device, waiting.seq, &published)
                    .unwrap()
                    .doc
                    .records
                    .contains_key("host:restored-only")
            );
            NOW.store(due, Ordering::SeqCst);
            sync_projects(&retry, data).await;
            let after = retry.inner.load().unwrap().0;
            let durable = object_name(&after.device, after.seq);
            assert!(after.seq > rotated.seq);
            assert!(
                retry
                    .inner
                    .read_object(&after.device, after.seq, &durable)
                    .unwrap()
                    .doc
                    .records
                    .contains_key("host:restored-only")
            );
        } else {
            NOW.store(START + TOMBSTONE_MS, Ordering::SeqCst);
            sync_projects(&retry, data).await;
            assert_eq!(retry.inner.load().unwrap().0.seq, rotated.seq);
        }
        assert!(!retry.inner.load().unwrap().0.cleanup_due());
        assert!(!target.list().unwrap().contains(&name));
        let _ = std::fs::remove_dir_all(root);
    }
}

#[tokio::test]
async fn rotation_retries_cleanup_after_restart_and_keeps_a_later_predecessor_write() {
    use tauminus_app::ports::{Secret, SyncedIdentity};

    let (a, _, root) = pair("rotation-retry").await;
    let target = Arc::new(Flaky::new(root.join("target")));
    let key = join(&target.folder, "correct horse").unwrap();
    let profile = a.remote.inner.state_path.clone();
    let remote = Remote::at_profile(target.clone(), key, profile.clone());
    let mut data = SyncData {
        identities: vec![SyncedIdentity {
            id: "retired".into(),
            name: "Retired".into(),
            user: None,
            password: None,
            private_key: Some(Secret::new("old key".into())),
            passphrase: None,
            certificate: None,
        }],
        ..SyncData::default()
    };
    sync_projects(&remote, data.clone()).await;
    let (before, _) = remote.inner.load().unwrap();
    let old = object_name(&before.device, before.seq);
    let key = join(&target.folder, "correct horse").unwrap();
    let (_, mut payload) = objects(&target.folder, &key).pop().unwrap();
    let seq = before.seq + 1;
    let newer = object_name(&before.device, seq);
    payload["seq"] = seq.into();
    let sealed = key
        .seal(
            &newer,
            &pack(&serde_json::to_vec(&payload).unwrap()).unwrap(),
        )
        .unwrap();
    target.put_new(&newer, &sealed).unwrap();

    data.identities[0].id = "certified".into();
    data.identities[0].certificate = Some("certificate".into());
    let data = remote.merge(data).await.unwrap().data;
    for part in [
        SyncPart::Identities,
        SyncPart::Hosts,
        SyncPart::Projects,
        SyncPart::Settings,
        SyncPart::Snippets,
    ] {
        remote.adopt(part).await.unwrap();
    }
    target.fail(Some(Operation::Read));
    assert!(remote.publish().await.is_err());
    let (rotated, _) = remote.inner.load().unwrap();
    assert_ne!(rotated.device, before.device);
    assert_eq!(rotated.seen[&before.device], before.seq);
    assert!(rotated.cleanup_due());
    assert!(target.list().unwrap().contains(&old));
    assert!(
        target
            .list()
            .unwrap()
            .contains(&object_name(&rotated.device, 1))
    );
    drop(remote);

    target.fail(None);
    let retry = Remote::at_profile(target.clone(), key, profile);
    let recovered = sync_projects(&retry, data).await;
    assert_eq!(recovered.data.identities.len(), 1);
    assert_eq!(recovered.data.identities[0].id, "certified");
    assert!(!target.list().unwrap().contains(&old));
    assert_eq!(target.get(&newer, MAX_OBJECT).unwrap(), sealed);
    let (after, _) = retry.inner.load().unwrap();
    assert_eq!(after.seen[&before.device], seq);
    assert!(!after.cleanup_due());
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[tokio::test]
async fn retirement_retries_an_unlistable_devices_directory() {
    use std::os::unix::fs::PermissionsExt as _;
    use tauminus_app::ports::{Secret, SyncedIdentity};

    let root = scratch("rotation-listing");
    let folder = Arc::new(Folder::new(root.join("target")));
    let key = create(folder.as_ref(), "correct horse", Kdf::LEAST).unwrap();
    let profile = root.join("state");
    let remote = Remote::at_profile(folder.clone(), key, profile.clone());
    let mut data = sync_projects(&remote, project_data("listing")).await.data;
    let initial = remote.inner.load().unwrap().0;
    let old = object_name(&initial.device, initial.seq);
    let bytes = folder.get(&old, MAX_OBJECT).unwrap();

    data.identities.push(SyncedIdentity {
        id: "new".into(),
        name: "New".into(),
        user: None,
        password: None,
        private_key: Some(Secret::new("fixture key".into())),
        passphrase: None,
        certificate: Some("fixture certificate".into()),
    });
    let data = remote.merge(data).await.unwrap().data;
    adopt_all(&remote).await;
    let devices = folder.root().join("devices");
    let original_permissions = std::fs::metadata(&devices).unwrap().permissions();
    std::fs::set_permissions(&devices, std::fs::Permissions::from_mode(0o300)).unwrap();
    match std::fs::read_dir(&devices) {
        Ok(_) => {
            std::fs::set_permissions(&devices, original_permissions).unwrap();
            std::fs::remove_dir_all(root).unwrap();
            return;
        }
        Err(error) => assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied),
    }
    assert!(matches!(remote.publish().await, Err(SyncError::Target(_))));
    let rotated = remote.inner.load().unwrap().0;
    assert_eq!(
        rotated.publisher_history[&initial.device],
        Some(initial.seq)
    );
    assert_eq!(folder.get(&old, MAX_OBJECT).unwrap(), bytes);
    // The retry's initial enumeration must likewise fail until listing is restored.
    assert!(matches!(
        remote.merge(data.clone()).await,
        Err(SyncError::Target(_))
    ));
    std::fs::set_permissions(&devices, original_permissions).unwrap();
    drop(remote);
    let retry = Remote::at_profile(
        folder.clone(),
        join(folder.as_ref(), "correct horse").unwrap(),
        profile,
    );
    let recovered = sync_projects(&retry, data).await;
    assert_eq!(recovered.data.identities.len(), 1);
    assert_eq!(recovered.data.identities[0].id, "new");
    assert!(!retry.inner.load().unwrap().0.cleanup_due());
    assert!(!folder.list().unwrap().contains(&old));
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn retirement_prioritizes_the_committed_snapshot_and_shares_the_peer_failure_budget() {
    use std::sync::atomic::Ordering;
    use tauminus_app::ports::{Secret, SyncedIdentity};

    let root = scratch("rotation-budget");
    let target = Arc::new(Counting {
        folder: Folder::new(root.join("target")),
        gets: 0.into(),
    });
    let key = create(&target.folder, "correct horse", Kdf::LEAST).unwrap();
    let profile = root.join("state");
    let remote = Remote::at_profile(target.clone(), key, profile.clone());
    let mut data = sync_projects(&remote, project_data("local")).await.data;
    // Keep a genuine older snapshot alongside several incomplete fixture copies.
    let last_partial = u64::try_from(2 * TRIES + 2).unwrap();
    let mut initial = remote.inner.load().unwrap().0;
    let older = object_name(&initial.device, initial.seq);
    let older_bytes = target.folder.get(&older, MAX_OBJECT).unwrap();
    initial.seq = last_partial;
    remote.inner.save_state(&mut initial, None).unwrap();
    data.hosts
        .put_host(new_host("added", "Added", "added.example"))
        .unwrap();
    let mut data = sync_projects(&remote, data).await.data;
    let before = remote.inner.load().unwrap().0;
    assert_eq!(before.seq, last_partial + 1);
    let committed = object_name(&before.device, before.seq);
    target.put_new(&older, &older_bytes).unwrap();
    for seq in 2..=last_partial {
        std::fs::write(
            target.folder.root().join(object_name(&before.device, seq)),
            b"partial",
        )
        .unwrap();
    }
    data.identities.push(SyncedIdentity {
        id: "certified".into(),
        name: "Certified".into(),
        user: None,
        password: None,
        private_key: Some(Secret::new("fixture key".into())),
        passphrase: None,
        certificate: Some("fixture certificate".into()),
    });
    let data = remote.merge(data).await.unwrap().data;
    adopt_all(&remote).await;
    target.gets.store(0, Ordering::SeqCst);
    remote.publish().await.unwrap();
    assert_eq!(target.gets.load(Ordering::SeqCst), TRIES + 1);
    assert!(!target.folder.root().join(&committed).exists());
    let rotated = remote.inner.load().unwrap().0;
    assert_eq!(rotated.failed[&before.device].len(), TRIES);
    assert!(rotated.cleanup_due());

    // A restored publisher can write above the watermark. Failures there and
    // below it consume the same allowance, including after a restart.
    for seq in before.seq + 1..=before.seq + u64::try_from(TRIES).unwrap() {
        target
            .put_new(&object_name(&before.device, seq), b"partial")
            .unwrap();
    }
    drop(remote);
    let retry = Remote::at_profile(
        target.clone(),
        join(&target.folder, "correct horse").unwrap(),
        profile,
    );
    target.gets.store(0, Ordering::SeqCst);
    let mut data = sync_projects(&retry, data).await.data;
    assert_eq!(target.gets.load(Ordering::SeqCst), TRIES);
    let after = retry.inner.load().unwrap().0;
    assert_eq!(after.failed[&before.device].len(), 2 * TRIES);
    assert!(after.cleanup_due());
    assert_eq!(after.seq, rotated.seq);
    let failed = &after.failed[&before.device];
    assert_eq!(failed.range(..=before.seq).count(), TRIES + 1);
    assert_eq!(failed.range(before.seq + 1..).count(), TRIES - 1);
    let successor = object_name(&after.device, after.seq);
    let published = target.folder.get(&successor, MAX_OBJECT).unwrap();
    for _ in 0..TRIES {
        data = sync_projects(&retry, data).await.data;
        if !target.folder.root().join(&older).exists() {
            break;
        }
    }
    assert!(!target.folder.root().join(&older).exists());
    assert_eq!(
        target.folder.get(&successor, MAX_OBJECT).unwrap(),
        published
    );
    assert_eq!(retry.inner.load().unwrap().0.seq, rotated.seq);
    for seq in before.seq + 1..=before.seq + u64::try_from(TRIES).unwrap() {
        assert_eq!(
            target
                .folder
                .get(&object_name(&before.device, seq), MAX_OBJECT)
                .unwrap(),
            b"partial"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

/// Leave real prior revisions on the folder target, with only the oldest still readable.
async fn leave_damaged_snapshots(
    remote: &Remote,
    folder: &Folder,
    mut data: SyncData,
    old: &str,
    snapshot: &[u8],
) -> (SyncData, Vec<String>) {
    let mut damaged = Vec::new();
    for label in ["second", "third", "fourth"] {
        data.hosts
            .put_host(new_host("h1", label, "db.internal"))
            .unwrap();
        data = sync_projects(remote, data).await.data;
        let state = remote.inner.load().unwrap().0;
        damaged.push(object_name(&state.device, state.seq));
    }
    folder.put_new(old, snapshot).unwrap();
    for name in &damaged {
        std::fs::write(folder.root().join(name), b"partial").unwrap();
    }
    (data, damaged)
}

#[tokio::test]
async fn a_damaged_watermark_yields_to_older_snapshots_after_backoff_expires() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use tauminus_app::ports::{Secret, SyncedIdentity};

    static NOW: AtomicU64 = AtomicU64::new(1_700_000_000_000);
    let clock = || NOW.load(Ordering::SeqCst);
    let root = scratch("rotation-slow-retry");
    let target = Arc::new(Counting {
        folder: Folder::new(root.join("target")),
        gets: 0.into(),
    });
    let key = create(&target.folder, "correct horse", Kdf::LEAST).unwrap();
    let profile = root.join("state");
    let remote = Remote::with_clock(target.clone(), key, profile.clone(), clock);
    let mut data = project_data("local");
    let credential = SyncedIdentity {
        id: "retired".into(),
        name: "Retired".into(),
        user: None,
        password: None,
        private_key: Some(Secret::new("fixture key".into())),
        passphrase: None,
        certificate: None,
    };
    data.identities = vec![credential.clone()];
    let data = sync_projects(&remote, data).await.data;
    let first = remote.inner.load().unwrap().0;
    let old = object_name(&first.device, first.seq);
    let snapshot = target.folder.get(&old, MAX_OBJECT).unwrap();
    let (mut data, damaged) =
        leave_damaged_snapshots(&remote, &target.folder, data, &old, &snapshot).await;
    let before = remote.inner.load().unwrap().0;
    data.identities = vec![SyncedIdentity {
        id: "replacement".into(),
        certificate: Some("fixture certificate".into()),
        ..credential
    }];
    let mut data = remote.merge(data).await.unwrap().data;
    adopt_all(&remote).await;
    target.gets.store(0, Ordering::SeqCst);
    remote.publish().await.unwrap();
    assert_eq!(target.gets.load(Ordering::SeqCst), TRIES);
    assert!(
        remote
            .inner
            .read_object(&before.device, first.seq, &old)
            .unwrap()
            .doc
            .records["identity:retired"]
            .alive()
    );
    let rotated = remote.inner.load().unwrap().0;
    let successor = object_name(&rotated.device, rotated.seq);
    let published = target.folder.get(&successor, MAX_OBJECT).unwrap();
    let future = [before.seq + 1, before.seq + 2].map(|n| object_name(&before.device, n));
    for name in &future {
        target.put_new(name, b"later partial").unwrap();
    }
    drop(remote);
    for _ in 0..3 {
        NOW.fetch_add(33 * RETRY_MS, Ordering::SeqCst);
        let retry = Remote::with_clock(
            target.clone(),
            join(&target.folder, "correct horse").unwrap(),
            profile.clone(),
            clock,
        );
        let prior = retry.inner.load().unwrap().0;
        let tries = |s: &State| {
            s.failed[&before.device]
                .values()
                .map(|(_, attempts)| attempts)
                .sum::<u32>()
        };
        target.gets.store(0, Ordering::SeqCst);
        data = sync_projects(&retry, data).await.data;
        let after = retry.inner.load().unwrap().0;
        assert!(tries(&after) - tries(&prior) <= u32::try_from(TRIES).unwrap());
        assert!(target.gets.load(Ordering::SeqCst) <= TRIES + 1);
        if !target.folder.root().join(&old).exists() {
            break;
        }
    }
    assert!(
        !target.folder.root().join(&old).exists(),
        "the readable older credential must retire"
    );
    assert_eq!(
        target.folder.get(&successor, MAX_OBJECT).unwrap(),
        published
    );
    for name in &future {
        assert_eq!(
            target.folder.get(name, MAX_OBJECT).unwrap(),
            b"later partial"
        );
    }
    for name in &damaged {
        assert_eq!(target.folder.get(name, MAX_OBJECT).unwrap(), b"partial");
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn unreadable_predecessors_retry_after_restart_without_republishing() {
    use std::sync::atomic::{AtomicU64, Ordering};
    use tauminus_app::ports::{Secret, SyncedIdentity};

    const START: u64 = 1_700_000_000_000;
    static NOW: AtomicU64 = AtomicU64::new(START);
    let clock = || NOW.load(Ordering::SeqCst);
    for denied in [false, true] {
        NOW.store(START, Ordering::SeqCst);
        let root = scratch("rotation-unreadable");
        let target = Arc::new(Flaky::new(root.join("target")));
        let key = create(&target.folder, "correct horse", Kdf::LEAST).unwrap();
        let joined = join(&target.folder, "correct horse").unwrap();
        let profile = root.join("state");
        let remote = Remote::with_clock(target.clone(), key, profile.clone(), clock);
        let mut data = sync_projects(&remote, project_data("local")).await.data;
        let old = remote.inner.load().unwrap().0;
        let name = object_name(&old.device, old.seq);
        let path = target.folder.root().join(&name);
        let bytes = std::fs::read(&path).unwrap();
        let permissions = std::fs::metadata(&path).unwrap().permissions();
        if denied {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
            }
            // This filesystem or user may bypass POSIX read permissions.
            match target.get(&name, MAX_OBJECT) {
                Ok(_) => {
                    std::fs::remove_dir_all(root).unwrap();
                    continue;
                }
                Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::PermissionDenied),
            }
        } else {
            std::fs::write(&path, &bytes[..bytes.len() / 2]).unwrap();
        }

        data.identities.push(SyncedIdentity {
            id: "certified".into(),
            name: "Certified".into(),
            user: None,
            password: None,
            private_key: Some(Secret::new("fixture key".into())),
            passphrase: None,
            certificate: Some("fixture certificate".into()),
        });
        let data = sync_projects(&remote, data).await.data;
        let rotated = remote.inner.load().unwrap().0;
        assert_ne!(rotated.device, old.device);
        assert_eq!(rotated.publisher_history[&old.device], Some(old.seq));
        assert_eq!(rotated.failed[&old.device][&old.seq], (START, 1));
        let successor = object_name(&rotated.device, rotated.seq);
        let published = target.get(&successor, MAX_OBJECT).unwrap();
        drop(remote);

        // A second failed read at the deadline doubles the interval on disk.
        NOW.store(START + RETRY_MS, Ordering::SeqCst);
        let retry = Remote::with_clock(target.clone(), joined, profile, clock);
        let data = sync_projects(&retry, data).await.data;
        assert_eq!(
            retry.inner.load().unwrap().0.failed[&old.device][&old.seq],
            (clock(), 2)
        );
        if denied {
            std::fs::set_permissions(&path, permissions).unwrap();
        } else {
            std::fs::write(&path, &bytes).unwrap();
        }
        NOW.store(START + 3 * RETRY_MS - 1, Ordering::SeqCst);
        let data = sync_projects(&retry, data).await.data;
        assert!(retry.inner.load().unwrap().0.cleanup_due());
        assert_eq!(target.get(&name, MAX_OBJECT).unwrap(), bytes);

        NOW.fetch_add(1, Ordering::SeqCst);
        let faults: &[Operation] = if denied {
            &[]
        } else {
            &[Operation::Remove, Operation::Flush]
        };
        for &fault in faults {
            target.fail(Some(fault));
            retry.merge(data.clone()).await.unwrap();
            adopt_all(&retry).await;
            assert!(matches!(retry.publish().await, Err(SyncError::Target(_))));
            let state = retry.inner.load().unwrap().0;
            assert_eq!(state.publisher_history[&old.device], Some(old.seq));
            assert_eq!(state.seq, rotated.seq);
            assert_eq!(path.exists(), fault == Operation::Remove);
        }
        target.fail(None);
        let data = sync_projects(&retry, data).await.data;
        let after = retry.inner.load().unwrap().0;
        assert!(!after.cleanup_due());
        assert_eq!(after.seq, rotated.seq);
        assert!(!path.exists());
        assert_eq!(target.get(&successor, MAX_OBJECT).unwrap(), published);
        assert!(!after.failed.contains_key(&old.device));
        sync_projects(&retry, data).await;
        assert_eq!(retry.inner.load().unwrap().0.seq, rotated.seq);
        std::fs::remove_dir_all(root).unwrap();
    }
}

#[tokio::test]
async fn publisher_rotation_preserves_the_losing_devices_conflict_notice() {
    use tauminus_app::ports::{Secret, SyncedIdentity};

    let (a, b, root) = shared("rotation-conflict").await;
    let mut ours = SyncData {
        hosts: a.hosts.snapshot().await,
        ..SyncData::default()
    };
    let mut theirs = SyncData {
        hosts: b.hosts.snapshot().await,
        ..SyncData::default()
    };
    ours.hosts
        .put_host(new_host("h1", "from-a", "db.internal"))
        .unwrap();
    theirs
        .hosts
        .put_host(new_host("h1", "from-b", "db.internal"))
        .unwrap();
    ours.identities.push(SyncedIdentity {
        id: "certified".into(),
        name: "Cert".into(),
        user: None,
        password: None,
        private_key: Some(Secret::new("test".into())),
        passphrase: None,
        certificate: Some("certificate".into()),
    });
    let old = a.remote.inner.load().unwrap().0.device;
    let ours = sync_projects(&a.remote, ours).await.data;
    assert_ne!(a.remote.inner.load().unwrap().0.device, old);
    let winning = sync_projects(&b.remote, theirs).await;
    assert_eq!(winning.clashes.len(), 1);
    let losing = sync_projects(&a.remote, ours).await;
    assert_eq!(losing.data.hosts, winning.data.hosts);
    assert_eq!(losing.clashes.len(), 1);
    assert_eq!(losing.clashes[0].lost, "from-a");
    assert_eq!(losing.clashes[0].kept, "from-b");
    assert_eq!(sync_projects(&a.remote, losing.data).await.clashes, []);
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test]
async fn the_device_whose_value_lost_is_told_on_its_next_sync() {
    let (a, b, root) = shared("told").await;
    rename(&b, "h1", "from-b").await;
    rename(&a, "h1", "from-a").await;
    a.sync().await;
    let on_b = b.sync().await;
    assert_eq!(on_b.clashes.len(), 1, "{:?}", on_b.clashes);
    // The device that synced last wins; A learns its value lost.
    assert_eq!(label(&b, "h1").await.as_deref(), Some("from-b"));
    let on_a = a.sync().await;
    assert_eq!(on_a.clashes.len(), 1, "{:?}", on_a.clashes);
    assert_eq!(on_a.clashes[0].lost, "from-a");
    assert_eq!(on_a.clashes[0].kept, "from-b");
    // Told once.
    assert_eq!(a.sync().await.clashes.len(), 0);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_delete_against_an_edit_is_a_clash_either_way() {
    let (a, b, root) = shared("delete-edit").await;
    rename(&b, "h1", "edited").await;
    b.sync().await;
    a.hosts
        .edit(|i| i.remove_host(&HostId::parse("h1").unwrap()).map(|_| ()))
        .await
        .unwrap();
    let on_a = a.sync().await;
    assert_eq!(on_a.clashes.len(), 1, "{:?}", on_a.clashes);
    assert_eq!(on_a.clashes[0].field, crate::doc::DELETED);
    let on_b = b.sync().await;
    assert!(
        on_b.clashes.iter().any(|c| c.field == crate::doc::DELETED),
        "B is told its edit lost: {:?}",
        on_b.clashes
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_device_that_lost_its_state_does_not_undo_newer_edits() {
    let (a, b, root) = shared("reset").await;
    b.hosts
        .edit(|i| i.put_host(new_host("h2", "web", "web.internal")))
        .await
        .unwrap();
    b.sync().await;
    a.sync().await;
    rename(&b, "h1", "renamed").await;
    b.hosts
        .edit(|i| i.remove_host(&HostId::parse("h2").unwrap()).map(|_| ()))
        .await
        .unwrap();
    b.sync().await;
    // A loses its sync state, as on a reinstall, with its old hosts.json.
    std::fs::remove_file(root.join("a").join("sync-state.json")).unwrap();
    let on_a = Syncer::default()
        .run(&a.hosts, &a.snippets, None, None, &a.trust, &a.remote)
        .await
        .unwrap();
    assert!(!on_a.clashes.is_empty(), "A is told its old values lost");
    b.sync().await;
    for device in [&a, &b] {
        assert_eq!(label(device, "h1").await.as_deref(), Some("renamed"));
    }
    assert!(b.host("h2").await.is_none(), "the delete stands");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn tags_two_devices_add_past_the_limit_are_cut_alike_and_said() {
    let (a, b, root) = shared("tags").await;
    for (device, prefix) in [(&a, "a"), (&b, "b")] {
        device
            .hosts
            .edit(|i| {
                let mut host = i.host(&HostId::parse("h1").unwrap()).unwrap().clone();
                let tags = (0..20)
                    .map(|n| tauminus_domain::Tag::parse(&format!("{prefix}{n:02}")).unwrap())
                    .collect();
                host.set_tags(tags)?;
                i.put_host(host)
            })
            .await
            .unwrap();
    }
    a.sync().await;
    let on_b = b.sync().await;
    assert_eq!(on_b.notices.len(), 1, "{:?}", on_b.notices);
    a.sync().await;
    let tags = |h: Host| h.tags().to_vec();
    assert_eq!(tags(a.host("h1").await.unwrap()).len(), 32);
    assert_eq!(
        tags(a.host("h1").await.unwrap()),
        tags(b.host("h1").await.unwrap())
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn the_same_value_on_both_devices_is_no_clash() {
    let (a, b, root) = shared("same").await;
    rename(&a, "h1", "same").await;
    rename(&b, "h1", "same").await;
    a.sync().await;
    assert_eq!(b.sync().await.clashes, []);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn an_object_naming_another_is_not_read() {
    let (a, b, root) = shared("misnamed").await;
    let target = Folder::new(root.join("target"));
    let key = join(&target, "correct horse").unwrap();
    // Sealed under its own name, but saying it is device ffff…'s seq 9.
    let device = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    let name = object_name(device, 1);
    let payload = serde_json::json!({
        "schema": SCHEMA, "hostsVersion": 1, "snippetsVersion": 1,
        "device": "ffffffffffffffffffffffffffffffff", "seq": 9, "doc": {"devices": [], "records": {}}
    });
    target
        .put_new(
            &name,
            &key.seal(&name, &pack(payload.to_string().as_bytes()).unwrap())
                .unwrap(),
        )
        .unwrap();
    let merged = b.sync().await;
    assert!(merged.notices.iter().any(|n| n.contains("were not read")));
    assert!(a.host("h1").await.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_device_keeps_one_object_on_the_target() {
    let (a, _b, root) = shared("one").await;
    rename(&a, "h1", "one").await;
    a.sync().await;
    rename(&a, "h1", "two").await;
    a.sync().await;
    let target = Folder::new(root.join("target"));
    let device = std::fs::read_dir(root.join("target").join("devices"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    for d in device {
        let own = target
            .list()
            .unwrap()
            .into_iter()
            .filter(|n| n.contains(&d))
            .count();
        assert_eq!(own, 1, "{d}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

/// A folder that counts the objects read from it.
struct Counting {
    folder: Folder,
    gets: std::sync::atomic::AtomicUsize,
}

impl Target for Counting {
    fn refresh(&self) -> std::io::Result<()> {
        self.folder.refresh()
    }
    fn list(&self) -> std::io::Result<Vec<String>> {
        self.folder.list()
    }
    fn get(&self, name: &str, limit: u64) -> std::io::Result<Vec<u8>> {
        self.gets.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.folder.get(name, limit)
    }
    fn put_new(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.folder.put_new(name, bytes)
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        self.folder.remove(name)
    }
    fn flush(&self) -> std::io::Result<()> {
        self.folder.flush()
    }
}

#[tokio::test]
async fn a_sync_with_nothing_new_anywhere_reads_no_object() {
    let (a, _b, root) = shared("nothing-new").await;
    let counting = Arc::new(Counting {
        folder: Folder::new(root.join("target")),
        gets: std::sync::atomic::AtomicUsize::new(0),
    });
    let c = device(
        &root.join("c"),
        &Arc::new(Folder::new(root.join("target"))),
        join(&counting.folder, "correct horse").unwrap(),
    )
    .await;
    let c = Device {
        remote: Remote::at_profile(
            Arc::clone(&counting) as Arc<dyn Target>,
            join(&counting.folder, "correct horse").unwrap(),
            root.join("c").join("sync-state.json"),
        ),
        ..c
    };
    c.sync().await;
    assert!(c.host("h1").await.is_some());
    let first = counting.gets.load(std::sync::atomic::Ordering::SeqCst);
    assert!(first > 0);
    c.sync().await;
    c.sync().await;
    assert_eq!(
        counting.gets.load(std::sync::atomic::Ordering::SeqCst),
        first,
        "nothing new: nothing read"
    );
    // A new object from A is read, once.
    rename(&a, "h1", "again").await;
    a.sync().await;
    c.sync().await;
    assert_eq!(label(&c, "h1").await.as_deref(), Some("again"));
    assert_eq!(
        counting.gets.load(std::sync::atomic::Ordering::SeqCst),
        first + 1
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// Every object on the target, opened, as text.
fn opened(root: &Path) -> Vec<String> {
    let target = Folder::new(root.join("target"));
    let key = join(&target, "correct horse").unwrap();
    target
        .list()
        .unwrap()
        .into_iter()
        .filter(|n| n != KEY)
        .map(|n| {
            let sealed = target.get(&n, MAX_OBJECT).unwrap();
            let packed = key.open(&n, &sealed).unwrap();
            String::from_utf8(unpack(&packed, MAX_PLAIN).unwrap().to_vec()).unwrap()
        })
        .collect()
}

/// `device` again, as after a restart: what was in memory is gone.
fn restarted(device: Device, root: &Path, dir: &str) -> Device {
    let target = Arc::new(Folder::new(root.join("target")));
    let key = join(target.as_ref(), "correct horse").unwrap();
    Device {
        remote: Remote::at_profile(target, key, root.join(dir).join("sync-state.json")),
        ..device
    }
}

fn snippet(id: &str, body: &str) -> tauminus_domain::Snippet {
    tauminus_domain::Snippet::new(
        tauminus_domain::SnippetId::parse(id).unwrap(),
        Label::parse("deploy").unwrap(),
        None,
        body.into(),
    )
    .unwrap()
}

async fn body(device: &Device, id: &str) -> String {
    device
        .snippets
        .snapshot()
        .await
        .get(&tauminus_domain::SnippetId::parse(id).unwrap())
        .unwrap()
        .body()
        .to_owned()
}

#[tokio::test]
async fn what_one_device_deletes_leaves_every_object() {
    let (a, b, root) = pair("leaves").await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "canary-deleted.internal")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    b.hosts
        .edit(|i| i.remove_host(&HostId::parse("h1").unwrap()).map(|_| ()))
        .await
        .unwrap();
    b.sync().await;
    a.sync().await;
    // A wrote nothing of its own: it writes the base the others changed a
    // little later, in one object for however many edits came meanwhile.
    let target = Arc::new(Folder::new(root.join("target")));
    let a = Device {
        remote: Remote::with_clock(
            target.clone(),
            join(target.as_ref(), "correct horse").unwrap(),
            root.join("a").join("sync-state.json"),
            sixty_one_minutes_on,
        ),
        ..a
    };
    a.sync().await;
    let objects = opened(&root);
    assert_eq!(objects.len(), 2);
    for text in objects {
        assert!(!text.contains("canary-deleted"), "{text}");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_restart_between_saving_the_lists_and_the_base_keeps_the_others_values_theirs() {
    let (a, b, root) = shared("restart").await;
    rename(&b, "h1", "v1").await;
    b.sync().await;
    // A saves v1 to its lists, then stops before its base is saved.
    let local = SyncData {
        hosts: a.hosts.snapshot().await,
        snippets: a.snippets.snapshot().await,
        identities: Vec::new(),
        ..SyncData::default()
    };
    let merged = a.remote.merge(local.clone()).await.unwrap();
    assert!(
        a.hosts
            .replace_if(&local.hosts, merged.data.hosts)
            .await
            .unwrap()
    );
    let a = restarted(a, &root, "a");
    rename(&b, "h1", "v2").await;
    b.sync().await;
    a.sync().await;
    b.sync().await;
    assert_eq!(label(&a, "h1").await.as_deref(), Some("v2"));
    assert_eq!(label(&b, "h1").await.as_deref(), Some("v2"));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_first_sync_cut_short_is_still_a_first_sync_after() {
    let (a, b, root) = shared("first-cut").await;
    a.snippets
        .edit(|l| l.put(snippet("s1", "echo old")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    b.snippets
        .edit(|l| l.put(snippet("s1", "echo new")))
        .await
        .unwrap();
    b.sync().await;
    // A loses its state, keeps its old lists, and its first sync stops
    // once the hosts are saved.
    std::fs::remove_file(root.join("a").join("sync-state.json")).unwrap();
    let a = restarted(a, &root, "a");
    let local = SyncData {
        hosts: a.hosts.snapshot().await,
        snippets: a.snippets.snapshot().await,
        identities: Vec::new(),
        ..SyncData::default()
    };
    let merged = a.remote.merge(local.clone()).await.unwrap();
    assert!(
        a.hosts
            .replace_if(&local.hosts, merged.data.hosts)
            .await
            .unwrap()
    );
    a.remote.adopt(SyncPart::Hosts).await.unwrap();
    let a = restarted(a, &root, "a");
    a.sync().await;
    b.sync().await;
    assert_eq!(body(&a, "s1").await, "echo new");
    assert_eq!(body(&b, "s1").await, "echo new");
    let _ = std::fs::remove_dir_all(&root);
}

/// Makes the target folder unwritable until `restore` is called.
fn break_target(root: &Path) {
    let target = root.join("target");
    std::fs::rename(&target, root.join("target-away")).unwrap();
    std::fs::write(&target, b"").unwrap();
}

fn restore(root: &Path) {
    let target = root.join("target");
    std::fs::remove_file(&target).unwrap();
    std::fs::rename(root.join("target-away"), &target).unwrap();
}

#[tokio::test]
async fn a_clash_whose_publish_failed_is_told_on_the_next() {
    let (a, b, root) = shared("untold").await;
    rename(&b, "h1", "from-b").await;
    b.sync().await;
    rename(&a, "h1", "from-a").await;
    let local = SyncData {
        hosts: a.hosts.snapshot().await,
        snippets: a.snippets.snapshot().await,
        identities: Vec::new(),
        ..SyncData::default()
    };
    let merged = a.remote.merge(local.clone()).await.unwrap();
    assert_eq!(merged.clashes.len(), 1);
    assert!(
        a.hosts
            .replace_if(&local.hosts, merged.data.hosts)
            .await
            .unwrap()
    );
    a.remote.adopt(SyncPart::Hosts).await.unwrap();
    a.remote.adopt(SyncPart::Projects).await.unwrap();
    a.remote.adopt(SyncPart::Settings).await.unwrap();
    a.remote.adopt(SyncPart::Snippets).await.unwrap();
    a.remote.adopt(SyncPart::Identities).await.unwrap();
    break_target(&root);
    assert!(a.remote.publish().await.is_err());
    restore(&root);
    // Nothing new: the retry still publishes, and still lists the clash.
    assert_eq!(a.sync().await.clashes.len(), 1);
    let on_b = b.sync().await;
    assert_eq!(on_b.clashes.len(), 1, "B is told its value lost");
    assert_eq!(label(&b, "h1").await.as_deref(), Some("from-a"));
    // Told once.
    assert_eq!(a.sync().await.clashes, []);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn an_edit_whose_publish_failed_gets_out_on_a_sync_with_nothing_new() {
    let (a, b, root) = shared("retry").await;
    rename(&a, "h1", "out").await;
    let local = SyncData {
        hosts: a.hosts.snapshot().await,
        snippets: a.snippets.snapshot().await,
        identities: Vec::new(),
        ..SyncData::default()
    };
    let merged = a.remote.merge(local.clone()).await.unwrap();
    assert!(
        a.hosts
            .replace_if(&local.hosts, merged.data.hosts)
            .await
            .unwrap()
    );
    a.remote.adopt(SyncPart::Hosts).await.unwrap();
    a.remote.adopt(SyncPart::Projects).await.unwrap();
    a.remote.adopt(SyncPart::Settings).await.unwrap();
    a.remote.adopt(SyncPart::Snippets).await.unwrap();
    a.remote.adopt(SyncPart::Identities).await.unwrap();
    break_target(&root);
    assert!(a.remote.publish().await.is_err());
    restore(&root);
    a.sync().await;
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("out"));
    let _ = std::fs::remove_dir_all(&root);
}

/// This device's object names on the target.
fn own_objects(root: &Path, other_than: &[&str]) -> Vec<String> {
    Folder::new(root.join("target"))
        .list()
        .unwrap()
        .into_iter()
        .filter(|n| n != KEY && !other_than.iter().any(|o| n.contains(o)))
        .collect()
}

#[tokio::test]
async fn a_device_whose_object_went_writes_it_again() {
    let (a, b, root) = shared("gone-own").await;
    let names = own_objects(&root, &[]);
    assert_eq!(names.len(), 2);
    let target = Folder::new(root.join("target"));
    for name in &names {
        target.remove(name).unwrap();
    }
    a.sync().await;
    assert_eq!(own_objects(&root, &[]).len(), 1);
    let c = restarted(
        device(
            &root.join("c"),
            &Arc::new(target),
            join(&Folder::new(root.join("target")), "correct horse").unwrap(),
        )
        .await,
        &root,
        "c",
    );
    c.sync().await;
    assert!(c.host("h1").await.is_some());
    drop(b);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn an_object_number_the_target_planted_past_this_devices_is_removed() {
    let (a, b, root) = shared("planted").await;
    let target = Folder::new(root.join("target"));
    let before = own_objects(&root, &[]);
    rename(&a, "h1", "mark").await;
    a.sync().await;
    let a_object = own_objects(&root, &[])
        .into_iter()
        .find(|n| !before.contains(n))
        .unwrap();
    let (device, _) = parse_object(&a_object).unwrap();
    let planted = object_name(device, u64::MAX);
    target.put_new(&planted, b"TMS1 planted").unwrap();
    for n in 0..2 {
        a.hosts
            .edit(|i| i.put_host(new_host(&format!("p{n}"), "web", "web.internal")))
            .await
            .unwrap();
        a.sync().await;
    }
    b.sync().await;
    assert!(b.host("p1").await.is_some());
    assert!(!target.list().unwrap().contains(&planted));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn forged_objects_are_tried_a_few_times_once_and_said_once() {
    let (_a, b, root) = shared("flood").await;
    let target = Folder::new(root.join("target"));
    let device = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
    for seq in 1..=20 {
        target
            .put_new(&object_name(device, seq), b"TMS1 forged")
            .unwrap();
    }
    let first = b.sync().await;
    assert_eq!(first.notices.len(), 1, "{:?}", first.notices);
    assert!(
        first.notices[0].starts_with("3 object(s)"),
        "{:?}",
        first.notices
    );
    // Three more each sync, one line each, until each was tried once.
    for _ in 0..6 {
        assert_eq!(b.sync().await.notices.len(), 1);
    }
    assert_eq!(b.sync().await.notices, Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_device_whose_objects_vanished_is_told_once() {
    let (a, b, root) = shared("vanished").await;
    let before = own_objects(&root, &[]);
    rename(&b, "h1", "b-mark").await;
    b.sync().await;
    let b_object = own_objects(&root, &[])
        .into_iter()
        .find(|n| !before.contains(n))
        .unwrap();
    a.sync().await;
    Folder::new(root.join("target")).remove(&b_object).unwrap();
    assert_eq!(a.sync().await.notices.len(), 1);
    assert_eq!(a.sync().await.notices, Vec::<String>::new());
    let _ = std::fs::remove_dir_all(&root);
}

fn ninety_one_days_on() -> u64 {
    now_ms() + 91 * 24 * 60 * 60 * 1000
}

#[tokio::test]
async fn an_object_not_written_for_ninety_days_is_not_read() {
    let (a, _b, root) = shared("stale").await;
    let target = Arc::new(Folder::new(root.join("target")));
    let key = join(target.as_ref(), "correct horse").unwrap();
    let later = Device {
        remote: Remote::with_clock(
            target.clone(),
            key,
            root.join("c").join("sync-state.json"),
            ninety_one_days_on,
        ),
        ..device(
            &root.join("c"),
            &target,
            join(target.as_ref(), "correct horse").unwrap(),
        )
        .await
    };
    let merged = later.sync().await;
    assert!(later.host("h1").await.is_none());
    assert!(
        merged.notices.iter().all(|n| n.contains("90 days")),
        "{:?}",
        merged.notices
    );
    assert_eq!(merged.notices.len(), 2);
    drop(a);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn variables_two_devices_add_past_the_limit_are_cut_alike() {
    let (a, b, root) = shared("env").await;
    for (device, prefix) in [(&a, "A"), (&b, "B")] {
        device
            .hosts
            .edit(|i| {
                let mut host = i.host(&HostId::parse("h1").unwrap()).unwrap().clone();
                host.settings.env = (0..20)
                    .map(|n| {
                        tauminus_domain::EnvVar::parse(&format!("{prefix}{n:02}"), "x").unwrap()
                    })
                    .collect();
                i.put_host(host)
            })
            .await
            .unwrap();
    }
    a.sync().await;
    let on_b = b.sync().await;
    assert_eq!(on_b.notices.len(), 1, "{:?}", on_b.notices);
    a.sync().await;
    let env = |h: Host| h.settings.env.len();
    assert_eq!(env(a.host("h1").await.unwrap()), 32);
    assert_eq!(
        a.host("h1").await.unwrap().settings.env,
        b.host("h1").await.unwrap().settings.env
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Read,
    Remove,
    Flush,
}

/// A real folder with a switchable failure at one target operation.
struct Flaky {
    folder: Folder,
    failed: Mutex<Option<Operation>>,
}

impl Flaky {
    fn new(path: PathBuf) -> Self {
        Self {
            folder: Folder::new(path),
            failed: Mutex::default(),
        }
    }

    fn fail(&self, operation: Option<Operation>) {
        *self.failed.lock().unwrap() = operation;
    }

    fn check(&self, operation: Operation) -> std::io::Result<()> {
        if *self.failed.lock().unwrap() == Some(operation) {
            return Err(std::io::Error::other("connection reset"));
        }
        Ok(())
    }
}

impl Target for Flaky {
    fn refresh(&self) -> std::io::Result<()> {
        self.folder.refresh()
    }
    fn list(&self) -> std::io::Result<Vec<String>> {
        self.folder.list()
    }
    fn get(&self, name: &str, limit: u64) -> std::io::Result<Vec<u8>> {
        if name != KEY {
            self.check(Operation::Read)?;
        }
        self.folder.get(name, limit)
    }
    fn put_new(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        self.folder.put_new(name, bytes)
    }
    fn remove(&self, name: &str) -> std::io::Result<()> {
        self.check(Operation::Remove)?;
        self.folder.remove(name)
    }
    fn flush(&self) -> std::io::Result<()> {
        self.check(Operation::Flush)?;
        self.folder.flush()
    }
}

#[tokio::test]
async fn an_object_the_target_failed_to_send_is_read_on_the_next_sync() {
    let (a, b, root) = shared("flaky").await;
    let flaky = Arc::new(Flaky::new(root.join("target")));
    let a = Device {
        remote: Remote::at_profile(
            Arc::clone(&flaky) as Arc<dyn Target>,
            join(&flaky.folder, "correct horse").unwrap(),
            root.join("a").join("sync-state.json"),
        ),
        ..a
    };
    rename(&b, "h1", "from-b").await;
    b.sync().await;
    flaky.fail(Some(Operation::Read));
    let merged = a.sync().await;
    assert_eq!(merged.notices.len(), 1, "{:?}", merged.notices);
    flaky.fail(None);
    a.sync().await;
    assert_eq!(label(&a, "h1").await.as_deref(), Some("from-b"));
    let _ = std::fs::remove_dir_all(&root);
}

/// A's device id, from its object on the target.
async fn device_of(a: &Device, root: &Path) -> String {
    static MARKS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let before = own_objects(root, &[]);
    let mark = MARKS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    rename(a, "h1", &format!("mark-{mark}")).await;
    a.sync().await;
    let name = own_objects(root, &[])
        .into_iter()
        .find(|n| !before.contains(n))
        .unwrap();
    parse_object(&name).unwrap().0.to_owned()
}

/// A's object number on the target.
fn seq_of(root: &Path, device: &str) -> u64 {
    own_objects(root, &[])
        .iter()
        .filter_map(|n| parse_object(n))
        .filter(|(d, _)| *d == device)
        .map(|(_, s)| s)
        .max()
        .unwrap()
}

#[tokio::test]
async fn names_the_target_planted_right_after_this_devices_do_not_stop_it() {
    let (a, b, root) = shared("planted-next").await;
    let device = device_of(&a, &root).await;
    let seq = seq_of(&root, &device);
    let target = Folder::new(root.join("target"));
    for n in 1..=4 {
        target
            .put_new(&object_name(&device, seq + n), b"TMS1 planted")
            .unwrap();
    }
    // And a folder where the one after goes: no listing shows it.
    std::fs::create_dir_all(
        root.join("target")
            .join(object_name(&device, seq + 1).replace('/', std::path::MAIN_SEPARATOR_STR)),
    )
    .ok();
    rename(&a, "h1", "through").await;
    a.sync().await;
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("through"));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_name_planted_far_ahead_hides_no_later_object() {
    let (a, b, root) = shared("far-ahead").await;
    let device = device_of(&a, &root).await;
    b.sync().await;
    Folder::new(root.join("target"))
        .put_new(&object_name(&device, u64::MAX), b"TMS1 planted")
        .unwrap();
    b.sync().await;
    rename(&a, "h1", "after").await;
    a.sync().await;
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("after"));
    let _ = std::fs::remove_dir_all(&root);
}

/// Copies `dir`'s sync state files aside, or back.
fn copy_state(root: &Path, dir: &str, aside: &str, back: bool) {
    for ext in ["json", "doc"] {
        let from = root.join(dir).join(format!("sync-state.{ext}"));
        let to = root.join(format!("{aside}.{ext}"));
        let (from, to) = if back { (to, from) } else { (from, to) };
        std::fs::copy(from, to).unwrap();
    }
}

#[tokio::test]
async fn a_state_restored_from_a_backup_still_gets_its_edits_out() {
    let (a, b, root) = shared("backup").await;
    copy_state(&root, "a", "backup", false);
    for n in 0..3 {
        rename(&a, "h1", &format!("on-{n}")).await;
        a.sync().await;
    }
    b.sync().await;
    copy_state(&root, "a", "backup", true);
    let a = restarted(a, &root, "a");
    a.hosts
        .edit(|i| i.put_host(new_host("h2", "after", "after.internal")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    assert!(b.host("h2").await.is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn an_edit_whose_saved_state_lost_its_last_write_still_gets_out() {
    let (a, b, root) = shared("lost-header").await;
    rename(&a, "h1", "mine").await;
    let local = SyncData {
        hosts: a.hosts.snapshot().await,
        snippets: a.snippets.snapshot().await,
        identities: Vec::new(),
        ..SyncData::default()
    };
    let merged = a.remote.merge(local.clone()).await.unwrap();
    assert!(
        a.hosts
            .replace_if(&local.hosts, merged.data.hosts)
            .await
            .unwrap()
    );
    let header = root.join("a").join("sync-state.json");
    let before = std::fs::read(&header).unwrap();
    a.remote.adopt(SyncPart::Hosts).await.unwrap();
    // The header written with the base is lost; the base is not.
    std::fs::write(&header, &before).unwrap();
    let a = restarted(a, &root, "a");
    a.sync().await;
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("mine"));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_base_gone_from_beside_its_state_joins_again() {
    let (a, b, root) = shared("lost-doc").await;
    rename(&b, "h1", "b-new").await;
    b.sync().await;
    // A, offline, still shows "db"; its base file is lost.
    std::fs::remove_file(root.join("a").join("sync-state.doc")).unwrap();
    let a = restarted(a, &root, "a");
    let merged = a.sync().await;
    assert!(
        merged.notices.iter().any(|n| n.contains("incomplete")),
        "{:?}",
        merged.notices
    );
    b.sync().await;
    assert_eq!(label(&a, "h1").await.as_deref(), Some("b-new"));
    assert_eq!(label(&b, "h1").await.as_deref(), Some("b-new"));
    let _ = std::fs::remove_dir_all(&root);
}

fn thirty_one_days_on() -> u64 {
    now_ms() + 31 * 24 * 60 * 60 * 1000
}

#[tokio::test]
async fn a_device_with_nothing_new_writes_its_object_again_within_thirty_days() {
    let (a, _b, root) = shared("keepalive").await;
    let device = device_of(&a, &root).await;
    let seq = seq_of(&root, &device);
    a.sync().await;
    assert_eq!(seq_of(&root, &device), seq, "nothing new: nothing written");
    let target = Arc::new(Folder::new(root.join("target")));
    let later = Device {
        remote: Remote::with_clock(
            target.clone(),
            join(target.as_ref(), "correct horse").unwrap(),
            root.join("a").join("sync-state.json"),
            thirty_one_days_on,
        ),
        ..a
    };
    later.sync().await;
    assert_eq!(seq_of(&root, &device), seq + 1, "written again");
    later.sync().await;
    assert_eq!(seq_of(&root, &device), seq + 1, "and not again");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_burst_of_edits_elsewhere_costs_one_object_here() {
    let (a, b, root) = shared("burst").await;
    let device = device_of(&a, &root).await;
    b.sync().await;
    let seq = seq_of(&root, &device);
    for n in 0..3 {
        rename(&b, "h1", &format!("burst-{n}")).await;
        b.sync().await;
        a.sync().await;
    }
    assert_eq!(label(&a, "h1").await.as_deref(), Some("burst-2"));
    assert_eq!(seq_of(&root, &device), seq, "nothing of A's own yet");
    let target = Arc::new(Folder::new(root.join("target")));
    let later = Device {
        remote: Remote::with_clock(
            target.clone(),
            join(target.as_ref(), "correct horse").unwrap(),
            root.join("a").join("sync-state.json"),
            sixty_one_minutes_on,
        ),
        ..a
    };
    later.sync().await;
    later.sync().await;
    assert_eq!(seq_of(&root, &device), seq + 1);
    let _ = std::fs::remove_dir_all(&root);
}

/// A file past [`MAX_OBJECT`] at `name`, sparse, so it costs no disk.
fn plant_oversized(root: &Path, name: &str) {
    let path = root.join("target").join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::File::create(&path)
        .unwrap()
        .set_len(MAX_OBJECT + 1)
        .unwrap();
}

#[tokio::test]
async fn an_oversized_file_planted_in_either_folder_stops_nothing() {
    let (a, b, root) = shared("oversized").await;
    let a_device = device_of(&a, &root).await;
    b.sync().await;
    let b_device = device_of(&b, &root).await;
    a.sync().await;
    let a_seq = seq_of(&root, &a_device);
    plant_oversized(&root, &object_name(&a_device, a_seq + 1));
    plant_oversized(&root, &object_name(&b_device, u64::MAX));
    rename(&a, "h1", "from-a").await;
    a.sync().await;
    rename(&b, "h1", "from-b").await;
    b.sync().await;
    a.sync().await;
    assert_eq!(label(&a, "h1").await.as_deref(), Some("from-b"));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_number_found_failed_is_not_the_one_its_owner_writes_next() {
    let (a, b, root) = shared("reused").await;
    let b_device = device_of(&b, &root).await;
    a.sync().await;
    let b_seq = seq_of(&root, &b_device);
    Folder::new(root.join("target"))
        .put_new(&object_name(&b_device, b_seq + 1), b"TMS1 forged")
        .unwrap();
    a.sync().await;
    rename(&b, "h1", "after-forged").await;
    b.sync().await;
    a.sync().await;
    assert_eq!(label(&a, "h1").await.as_deref(), Some("after-forged"));
    let _ = std::fs::remove_dir_all(&root);
}

fn sixty_one_minutes_on() -> u64 {
    now_ms() + 61 * 60 * 1000
}

#[tokio::test]
async fn an_object_read_half_copied_is_read_whole_later() {
    let (a, b, root) = shared("half").await;
    let b_device = device_of(&b, &root).await;
    let name = object_name(&b_device, seq_of(&root, &b_device));
    let path = root.join("target").join(&name);
    let whole = std::fs::read(&path).unwrap();
    // A reads it while a sync tool is still copying it.
    std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
    a.sync().await;
    assert_ne!(label(&a, "h1").await, label(&b, "h1").await);
    std::fs::write(&path, &whole).unwrap();
    let target = Arc::new(Folder::new(root.join("target")));
    let later = Device {
        remote: Remote::with_clock(
            target.clone(),
            join(target.as_ref(), "correct horse").unwrap(),
            root.join("a").join("sync-state.json"),
            sixty_one_minutes_on,
        ),
        ..a
    };
    later.sync().await;
    assert_eq!(label(&later, "h1").await, label(&b, "h1").await);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn folders_planted_at_this_devices_next_names_are_removed() {
    let (a, b, root) = shared("planted-dirs").await;
    let device = device_of(&a, &root).await;
    let seq = seq_of(&root, &device);
    for n in 1..=5 {
        std::fs::create_dir_all(root.join("target").join(object_name(&device, seq + n))).unwrap();
    }
    rename(&a, "h1", "past-folders").await;
    a.sync().await;
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("past-folders"));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn devices_a_target_invents_crowd_out_none_read_before() {
    let (a, b, root) = shared("crowd").await;
    device_of(&a, &root).await;
    b.sync().await;
    let target = Folder::new(root.join("target"));
    for d in 1..=6 {
        let device = format!("{d:032x}");
        for seq in 1..=3 {
            target
                .put_new(&object_name(&device, seq), b"TMS1 forged")
                .unwrap();
        }
    }
    rename(&a, "h1", "not-crowded").await;
    a.sync().await;
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("not-crowded"));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn links_planted_in_either_folder_stop_nothing() {
    let (a, b, root) = shared("links-planted").await;
    let a_device = device_of(&a, &root).await;
    b.sync().await;
    let b_device = device_of(&b, &root).await;
    a.sync().await;
    let a_seq = seq_of(&root, &a_device);
    let at = |name: String| root.join("target").join(name);
    std::os::unix::fs::symlink("/etc/hostname", at(object_name(&a_device, a_seq + 1))).unwrap();
    std::os::unix::fs::symlink("/nonexistent", at(object_name(&b_device, u64::MAX))).unwrap();
    rename(&a, "h1", "from-a").await;
    a.sync().await;
    rename(&b, "h1", "from-b").await;
    b.sync().await;
    a.sync().await;
    assert_eq!(label(&a, "h1").await.as_deref(), Some("from-b"));
    let _ = std::fs::remove_dir_all(&root);
}

fn a_year_on() -> u64 {
    now_ms() + 365 * 24 * 60 * 60 * 1000
}

#[tokio::test]
async fn a_failure_noted_while_the_clock_ran_fast_is_tried_again() {
    let (a, b, root) = shared("fast-failure").await;
    let b_device = device_of(&b, &root).await;
    let name = object_name(&b_device, seq_of(&root, &b_device));
    let path = root.join("target").join(&name);
    let whole = std::fs::read(&path).unwrap();
    std::fs::write(&path, &whole[..whole.len() / 2]).unwrap();
    let target = Arc::new(Folder::new(root.join("target")));
    let fast = Device {
        remote: Remote::with_clock(
            target.clone(),
            join(target.as_ref(), "correct horse").unwrap(),
            root.join("a").join("sync-state.json"),
            a_year_on,
        ),
        ..a
    };
    fast.sync().await;
    std::fs::write(&path, &whole).unwrap();
    // The clock set right: the failure is in its future, so long ago.
    let a = restarted(fast, &root, "a");
    a.sync().await;
    assert_eq!(label(&a, "h1").await, label(&b, "h1").await);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn names_planted_above_a_restored_devices_own_never_number_it_back() {
    let (a, b, root) = shared("restore-flood").await;
    copy_state(&root, "a", "backup", false);
    let device = device_of(&a, &root).await;
    for n in 0..3 {
        rename(&a, "h1", &format!("mid-{n}")).await;
        a.sync().await;
    }
    b.sync().await;
    let real = seq_of(&root, &device);
    let target = Folder::new(root.join("target"));
    for n in 1..=20 {
        target
            .put_new(&object_name(&device, real + n), b"TMS1 planted")
            .unwrap();
    }
    copy_state(&root, "a", "backup", true);
    let a = restarted(a, &root, "a");
    rename(&a, "h1", "after-restore").await;
    a.sync().await;
    assert!(seq_of(&root, &device) > real);
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("after-restore"));
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn a_planted_folder_that_will_not_go_stops_no_sync() {
    use std::os::unix::fs::PermissionsExt as _;
    let (a, b, root) = shared("stuck-folder").await;
    let device = device_of(&a, &root).await;
    let seq = seq_of(&root, &device);
    let inner = root
        .join("target")
        .join(object_name(&device, seq + 50))
        .join("inner");
    std::fs::create_dir_all(&inner).unwrap();
    std::fs::write(inner.join("f"), b"x").unwrap();
    std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o500)).unwrap();
    rename(&a, "h1", "past-stuck").await;
    a.sync().await;
    // Once more, to number past the folder that stays.
    a.sync().await;
    let written = own_objects(&root, &[]);
    // Nothing new: nothing written, though the folder stays.
    a.sync().await;
    a.sync().await;
    assert_eq!(own_objects(&root, &[]), written);
    b.sync().await;
    assert_eq!(label(&b, "h1").await.as_deref(), Some("past-stuck"));
    std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn folders_that_will_not_go_never_fill_what_is_remembered_of_them() {
    use std::os::unix::fs::PermissionsExt as _;
    let (a, _b, root) = shared("stuck-many").await;
    let device = device_of(&a, &root).await;
    let seq = seq_of(&root, &device);
    let plant = |at: u64| {
        let inner = root
            .join("target")
            .join(object_name(&device, at))
            .join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(inner.join("f"), b"x").unwrap();
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o500)).unwrap();
        inner
    };
    let mut planted: Vec<_> = (0..16).map(|n| plant(seq + 1000 + n)).collect();
    rename(&a, "h1", "first").await;
    a.sync().await;
    a.sync().await;
    planted.push(plant(seq + 2000));
    a.sync().await;
    a.sync().await;
    let written = own_objects(&root, &[]);
    a.sync().await;
    a.sync().await;
    assert_eq!(
        own_objects(&root, &[]),
        written,
        "nothing new: nothing written"
    );
    for inner in planted {
        std::fs::set_permissions(&inner, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_proxy_command_from_another_device_waits_for_the_user_here() {
    let (a, b, root) = pair("trust").await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    let id = HostId::parse("h1").unwrap();
    let Err(TrustError::NeedsReview(review)) = b
        .trust
        .check(
            &b.hosts,
            Some(&b.snippets),
            async |_| tauminus_app::trust::Prints::new(),
            &id,
        )
        .await
    else {
        panic!("a host from A is used on B unseen");
    };
    assert!(review.new);
    b.trust
        .accept(
            &b.hosts,
            Some(&b.snippets),
            &tauminus_app::trust::Prints::new(),
            &[(
                tauminus_app::trust::Subject::Host(id.clone()),
                review.fingerprint,
            )],
        )
        .await
        .unwrap();
    b.trust
        .check(
            &b.hosts,
            Some(&b.snippets),
            async |_| tauminus_app::trust::Prints::new(),
            &id,
        )
        .await
        .unwrap();
    // A's own edits are its own.
    a.trust
        .check(
            &a.hosts,
            Some(&a.snippets),
            async |_| tauminus_app::trust::Prints::new(),
            &id,
        )
        .await
        .unwrap();

    a.hosts
        .edit(|i| {
            let mut host = i.host(&id).unwrap().clone();
            host.settings.route = Some(tauminus_domain::Route::ProxyCommand("nc %h %p".into()));
            i.put_host(host)
        })
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    // Read back from disk, as after a restart.
    let reopened = Trust::open(Arc::new(JsonTrustStore::new(
        root.join("b").join("sync-review.json"),
    )))
    .await
    .unwrap();
    let Err(TrustError::NeedsReview(review)) = reopened
        .check(
            &b.hosts,
            Some(&b.snippets),
            async |_| tauminus_app::trust::Prints::new(),
            &id,
        )
        .await
    else {
        panic!("a synced ProxyCommand is used unseen");
    };
    assert!(!review.new);
    assert!(review.lines.iter().any(|l| l.value.contains("nc %h %p")));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_first_sync_with_nothing_in_it_leaves_a_whole_state() {
    let (a, _b, root) = pair("empty-first").await;
    let first = a.sync().await;
    assert!(first.notices.is_empty(), "{:?}", first.notices);
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "db", "db.internal")))
        .await
        .unwrap();
    let second = a.sync().await;
    assert!(second.notices.is_empty(), "{:?}", second.notices);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn this_device_s_sync_state_holds_only_ciphertext() {
    let (a, b, root) = pair("local-cipher").await;
    let canary = "canary-5e1d.internal";
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "canary-label-77b", canary)))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    for device in ["a", "b"] {
        let dir = root.join(device);
        let mut files = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.starts_with("sync-state") {
                continue;
            }
            files += 1;
            let bytes = std::fs::read(&path).unwrap();
            for needle in [canary.as_bytes(), b"canary-label-77b", b"h1\""] {
                assert!(
                    !bytes.windows(needle.len()).any(|w| w == needle),
                    "{name} holds plaintext"
                );
            }
        }
        assert!(files >= 2, "{device}: state and doc");
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_host_s_origin_reaches_the_other_device() {
    let (a, b, root) = pair("origin").await;
    let mut host = new_host("h1", "web", "203.0.113.7");
    host.origin = Some(tauminus_domain::Origin::parse("do:123456").unwrap());
    a.hosts.edit(|i| i.put_host(host)).await.unwrap();
    a.sync().await;
    b.sync().await;
    assert_eq!(
        b.host("h1").await.unwrap().origin.map(|o| o.to_string()),
        Some("do:123456".to_owned())
    );
    let _ = std::fs::remove_dir_all(&root);
}

fn rule(project: Option<&str>) -> tauminus_domain::ForwardRule {
    use tauminus_domain::{Bind, BindAddress, Destination, Forward, ForwardId, ForwardRule};
    ForwardRule {
        id: ForwardId::parse("pg").unwrap(),
        label: Label::parse("pg").unwrap(),
        forward: Forward::Local {
            bind: Bind {
                address: BindAddress::Loopback,
                port: 5432,
            },
            to: Destination::new(HostName::parse("db.internal").unwrap(), 5432).unwrap(),
        },
        auto_start: false,
        project: project.map(|p| tauminus_domain::ProjectId::parse(p).unwrap()),
    }
}

/// The hosts version in the newest object of the device that wrote the
/// object named first on the target.
fn newest_hosts_version(target: &Folder, key: &SyncKey, device: &str) -> u64 {
    objects(target, key)
        .into_iter()
        .filter(|(_, p)| p["device"] == device)
        .max_by_key(|(_, p)| p["seq"].as_u64())
        .map(|(_, p)| p["hostsVersion"].as_u64().unwrap())
        .expect("an object of that device")
}

fn host_order(inventory: &tauminus_domain::Inventory) -> Vec<&str> {
    inventory.host_order().iter().map(HostId::as_str).collect()
}

#[tokio::test]
async fn host_order_syncs_then_clears_and_can_be_used_again() {
    let (a, b, root) = pair("wire-host-order").await;
    let target = Folder::new(root.join("target"));
    let key = join(&target, "correct horse").unwrap();
    a.hosts
        .edit(|i| i.put_host(new_host("a", "Alpha", "a.test")))
        .await
        .unwrap();
    a.sync().await;
    let owner = objects(&target, &key)[0].1["device"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(newest_hosts_version(&target, &key, &owner), 12);
    a.hosts
        .edit(|i| i.put_host_first(new_host("b", "Beta", "b.test")))
        .await
        .unwrap();
    a.sync().await;
    assert_eq!(newest_hosts_version(&target, &key, &owner), 16);
    assert_eq!(host_order(&b.sync().await.data.hosts), ["b"]);

    a.hosts
        .edit(|i| i.remove_host(&HostId::parse("b").unwrap()).map(drop))
        .await
        .unwrap();
    a.sync().await;
    assert_eq!(newest_hosts_version(&target, &key, &owner), 16);
    assert_eq!(host_order(&b.sync().await.data.hosts), Vec::<&str>::new());

    a.hosts
        .edit(|i| i.put_host_first(new_host("c", "Charlie", "c.test")))
        .await
        .unwrap();
    a.sync().await;
    assert_eq!(host_order(&b.sync().await.data.hosts), ["c"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn concurrent_host_reorders_converge_and_show_compact_clashes() {
    use tauminus_domain::HostMoveTarget;

    let (a, b, root) = pair("order-clash").await;
    a.hosts
        .edit(|i| {
            for id in ["a", "b", "c"] {
                i.put_host(new_host(id, id, "host.test"))?;
            }
            Ok(())
        })
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    for (device, id) in [(&a, "b"), (&b, "c")] {
        device
            .hosts
            .edit(|i| {
                assert!(i.move_host(&HostId::parse(id).unwrap(), &HostMoveTarget::AfterLocal));
                Ok(())
            })
            .await
            .unwrap();
    }
    a.sync().await;
    let merged = b.sync().await;
    let a_after = a.sync().await;
    let kept = host_order(&merged.data.hosts);
    assert!(kept == ["b", "a", "c"] || kept == ["c", "a", "b"]);
    assert_eq!(host_order(&a_after.data.hosts), kept);
    let clash = &merged.clashes[0];
    assert_eq!(clash.record, "Host order");
    assert_eq!(clash.kept, "3 hosts");
    assert_eq!(clash.lost, "3 hosts");
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn host_order_adopted_before_other_parts_keeps_the_remote_stamp_after_restart() {
    let (a, b, root) = pair("order-adopt").await;
    a.hosts
        .edit(|i| i.put_host(new_host("a", "Alpha", "a.test")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    a.hosts
        .edit(|i| i.put_host_first(new_host("b", "Beta", "b.test")))
        .await
        .unwrap();
    a.sync().await;

    let local = SyncData {
        hosts: b.hosts.snapshot().await,
        snippets: b.snippets.snapshot().await,
        identities: vec![],
        ..SyncData::default()
    };
    let merged = b.remote.merge(local.clone()).await.unwrap();
    assert!(
        b.hosts
            .replace_if(&local.hosts, merged.data.hosts)
            .await
            .unwrap()
    );
    b.remote.adopt(SyncPart::Hosts).await.unwrap();
    let a_base = a
        .remote
        .inner
        .load_doc(&a.remote.inner.doc_path(), "doc")
        .unwrap()
        .unwrap();
    let b_base = b
        .remote
        .inner
        .load_doc(&b.remote.inner.doc_path(), "doc")
        .unwrap()
        .unwrap();
    let record = a_base.records.get("order:hosts").unwrap();
    assert_eq!(b_base.records.get("order:hosts"), Some(record));

    let b = restarted(b, &root, "b");
    assert_eq!(host_order(&b.sync().await.data.hosts), ["b"]);
    let b_base = b
        .remote
        .inner
        .load_doc(&b.remote.inner.doc_path(), "doc")
        .unwrap()
        .unwrap();
    assert_eq!(b_base.records.get("order:hosts"), Some(record));
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn a_staged_host_order_not_yet_saved_is_not_treated_as_a_local_clear() {
    let (a, b, root) = pair("order-staged").await;
    a.hosts
        .edit(|i| i.put_host(new_host("a", "Alpha", "a.test")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    a.hosts
        .edit(|i| i.put_host_first(new_host("b", "Beta", "b.test")))
        .await
        .unwrap();
    a.sync().await;
    let local = SyncData {
        hosts: b.hosts.snapshot().await,
        snippets: b.snippets.snapshot().await,
        identities: vec![],
        ..SyncData::default()
    };
    assert_eq!(
        host_order(&b.remote.merge(local).await.unwrap().data.hosts),
        ["b"]
    );
    let b = restarted(b, &root, "b");
    assert_eq!(host_order(&b.sync().await.data.hosts), ["b"]);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn the_hosts_wire_rises_with_the_first_rule_that_has_a_project_and_falls_back() {
    let (a, b, root) = pair("wire-project").await;
    let target = Folder::new(root.join("target"));
    let key = join(&target, "correct horse").unwrap();
    let put = |project: Option<&'static str>| {
        a.hosts.edit(move |i| {
            let mut host = new_host("h1", "db", "db.internal");
            host.forwards = vec![rule(project)];
            i.put_host(host)
        })
    };
    // No project anywhere: older devices keep syncing.
    put(None).await.unwrap();
    a.sync().await;
    let device = objects(&target, &key)[0].1["device"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(newest_hosts_version(&target, &key, &device), 12);
    // The first rule with a project raises the wire to the version that
    // holds it.
    put(Some("web-app")).await.unwrap();
    a.sync().await;
    assert_eq!(newest_hosts_version(&target, &key, &device), 14);
    // This build reads it back, project and all.
    b.sync().await;
    let on_b = b.host("h1").await.unwrap();
    assert_eq!(
        on_b.forwards[0].project.as_ref().map(ToString::to_string),
        Some("web-app".to_owned())
    );
    // Without a project the next object is back at 12.
    put(None).await.unwrap();
    a.sync().await;
    assert_eq!(newest_hosts_version(&target, &key, &device), 12);
    // Deleting the rule that has a project lowers the wire the same way.
    put(Some("web-app")).await.unwrap();
    a.sync().await;
    assert_eq!(newest_hosts_version(&target, &key, &device), 14);
    a.hosts
        .edit(|i| {
            let mut host = new_host("h1", "db", "db.internal");
            host.forwards = vec![];
            i.put_host(host)
        })
        .await
        .unwrap();
    a.sync().await;
    assert_eq!(newest_hosts_version(&target, &key, &device), 12);
    // So does deleting the host.
    put(Some("web-app")).await.unwrap();
    a.sync().await;
    assert_eq!(newest_hosts_version(&target, &key, &device), 14);
    a.hosts
        .edit(|i| i.remove_host(&HostId::parse("h1").unwrap()).map(drop))
        .await
        .unwrap();
    a.sync().await;
    assert_eq!(newest_hosts_version(&target, &key, &device), 12);
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test]
async fn host_metadata_merges_independent_edits_and_propagates_clears() {
    let (a, b, root) = pair("host-metadata").await;
    a.hosts
        .edit(|i| i.put_host(new_host("h1", "Build", "build.test")))
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    let id = HostId::parse("h1").unwrap();
    a.hosts
        .edit(|i| {
            let mut h = i.host(&id).unwrap().clone();
            h.notes = "first\nsecond".into();
            i.put_host(h)
        })
        .await
        .unwrap();
    b.hosts.edit(|i| i.set_favourite(&id, true)).await.unwrap();
    a.sync().await;
    b.sync().await;
    a.sync().await;
    for peer in [&a, &b] {
        let h = peer.host("h1").await.unwrap();
        assert_eq!(h.notes, "first\nsecond");
        assert!(h.favourite);
    }
    a.hosts
        .edit(|i| {
            let mut h = i.host(&id).unwrap().clone();
            h.notes.clear();
            h.favourite = false;
            i.put_host(h)
        })
        .await
        .unwrap();
    a.sync().await;
    b.sync().await;
    let h = b.host("h1").await.unwrap();
    assert_eq!(h.notes, "");
    assert!(!h.favourite);
    let base = b
        .remote
        .inner
        .load_doc(&b.remote.inner.doc_path(), "doc")
        .unwrap()
        .unwrap();
    assert_eq!(
        hosts_wire_version(&base),
        interchange::HOSTS_WIRE_VERSION_METADATA
    );
    let _ = std::fs::remove_dir_all(&root);
}
