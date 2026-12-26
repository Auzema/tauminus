// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The native EPIC restart gate: two projects, their tabs (one of them saved by
//! v0.1.0) and a host setting survive quit. The
//! fixture never opens a connection.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauminus_app::HostBook;
use tauminus_app::ports::ProjectStore;
use tauminus_app::settings::{SettingsBook, SettingsStore};
use tauminus_app::workspaces::Workspaces;
use tauminus_domain::settings::{Registry, Scope, Value, ValueSource};
use tauminus_domain::workspace::{
    PaneLaunch, PaneTree, ProjectSelection, SavedTab, TabKind, Transport, WorkspaceDoc,
};
use tauminus_domain::{
    Host, HostId, HostName, HostPath, HostRef, Label, OsFamily, ProjectId, ProjectOrigin,
};
use tauminus_store::state::SqliteStateStore;
use tauminus_store::{JsonHostStore, JsonPaneTrees, JsonProjectStore, JsonSettingsStore};

/// A split as v0.1.0 wrote it: a session pane, an agent's pane with its
/// conversation, and a plain SSH pane.
const OLD_SPLIT: &str = r#"{"version":1,"tree":{"split":{"direction":"row","sizes":[25.0,25.0,50.0],"children":[{"pane":{"kind":"session","host":"dev-box","instance":"old:1","runtimeId":"$0","witness":42,"detached":true}},{"pane":{"kind":"session","host":"dev-box","instance":"old:1","runtimeId":"$3","witness":43,"conversation":{"cli":"codex","id":"conversation-17","hostId":"dev-box"}}},{"pane":{"kind":"host","host":"dev-box","transport":"ssh"}}]}}}"#;
const SCROLLBACK: &str = "terminal.scrollback";

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Device {
    hosts: Arc<HostBook>,
    projects: JsonProjectStore,
    workspace: Workspaces,
    settings: SettingsBook,
}

impl Device {
    async fn open(path: &Path) -> Self {
        let hosts = Arc::new(
            HostBook::open(Arc::new(JsonHostStore::new(path.join("hosts.json"))))
                .await
                .unwrap(),
        );
        let opened = SqliteStateStore::open(path).unwrap();
        assert!(opened.notice.is_none());
        let state = Arc::new(opened.store);
        let workspace =
            Workspaces::new(state.clone(), Arc::new(JsonPaneTrees), Some(hosts.clone()));
        let settings = SettingsBook::open(
            Registry::builtin(),
            Arc::new(JsonSettingsStore::new(path.join("settings.json"))),
            state,
        )
        .await
        .unwrap();
        Self {
            hosts,
            projects: JsonProjectStore::new(path.join("projects.json")),
            workspace,
            settings,
        }
    }
}

fn ssh_pane(host: &HostId) -> PaneLaunch {
    PaneLaunch::Host {
        host: host.to_string(),
        transport: Transport::Ssh,
        folder: None,
    }
}

async fn save(path: &Path, host: &HostId) {
    let device = Device::open(path).await;
    let saved = Host::new(
        host.clone(),
        Label::parse("Demo host").unwrap(),
        HostName::parse("127.0.0.1").unwrap(),
    );
    device
        .hosts
        .edit(|book| book.put_host(saved))
        .await
        .unwrap();
    let target = HostRef::Saved(host.clone());
    let mut projects = device.projects.load().await.unwrap();
    for (id, root) in [("api", "/srv/api"), ("notes", "/home/ops/notes")] {
        projects
            .add(
                ProjectId::parse(id).unwrap(),
                target.clone(),
                HostPath::parse(OsFamily::Posix, root).unwrap(),
                Label::parse(id).unwrap(),
                ProjectOrigin::Manual,
            )
            .unwrap();
    }
    device.projects.save(&projects).await.unwrap();

    let mut doc = WorkspaceDoc::default();
    for (project, title) in [("api", "build"), ("notes", "notes and logs")] {
        let tab = format!("tab-{project}");
        doc.selections.push(ProjectSelection {
            project: project.into(),
            tab: tab.clone(),
        });
        doc.tabs.push(SavedTab {
            id: tab,
            title: title.into(),
            host: target.clone(),
            project: ProjectId::parse(project).unwrap(),
            kind: TabKind::Terminal,
            folder: None,
            tree: PaneTree::pane(ssh_pane(host)),
        });
    }
    doc.active_tab = Some("tab-notes".into());
    device.workspace.save(doc).unwrap();
    device
        .settings
        .write(&Scope::Host(host.clone()), SCROLLBACK, Value::Int(25_000))
        .await
        .unwrap();
    device.workspace.flush().await.unwrap();
    drop(device);
    let settings = JsonSettingsStore::new(path.join("settings.json"));
    let mut doc = settings.load().await.unwrap();
    doc.app
        .insert("files.confirmDuplicate".into(), Value::Bool(false));
    settings.save(&doc).await.unwrap();
    // The old version's bytes replace one tree, as an upgrade finds them.
    let db = rusqlite::Connection::open(path.join("state.db")).unwrap();
    assert_eq!(
        db.execute(
            "UPDATE pane_trees SET tree=?1 WHERE tab_id='tab-notes'",
            [OLD_SPLIT]
        )
        .unwrap(),
        1
    );
}

async fn verify_restart(path: &Path, host: &HostId) {
    let device = Device::open(path).await;
    assert!(
        device
            .settings
            .entries(None)
            .iter()
            .all(|entry| entry.def.id != "files.confirmDuplicate")
    );
    let loaded = device.workspace.load().await.unwrap();
    assert_eq!(loaded.unreadable_tabs, Vec::<String>::new());
    assert_eq!(loaded.missing_hosts, Vec::<String>::new());
    assert_eq!(loaded.failed_tabs.len(), 0, "{:?}", loaded.failed_tabs);
    assert_eq!(loaded.doc.active_tab.as_deref(), Some("tab-notes"));
    assert_eq!(loaded.doc.tabs.len(), 2);
    assert_eq!(loaded.doc.selections.len(), 2);
    let hosts = device.hosts.snapshot().await;
    assert_eq!(hosts.host(host).unwrap().label.as_str(), "Demo host");
    let projects = device.projects.load().await.unwrap();
    for (title, id) in [("build", "api"), ("notes and logs", "notes")] {
        let tab = loaded.doc.tabs.iter().find(|t| t.title == title).unwrap();
        assert_eq!(tab.id, format!("tab-{id}"));
        assert_eq!(tab.project.as_str(), id);
        assert_eq!(tab.host, HostRef::Saved(host.clone()));
        assert!(projects.get(&tab.project).is_some());
        assert!(loaded.doc.selections.contains(&ProjectSelection {
            project: id.into(),
            tab: tab.id.clone()
        }));
    }
    assert_eq!(loaded.doc.tabs[0].tree, PaneTree::pane(ssh_pane(host)));
    let PaneTree::Split {
        children, sizes, ..
    } = &loaded.doc.tabs[1].tree
    else {
        panic!("the old split did not load whole");
    };
    assert_eq!(sizes, &[25.0, 25.0, 50.0]);
    let terminal = PaneTree::pane(ssh_pane(host));
    assert_eq!(*children, vec![terminal; 3]);
    assert_eq!(
        device.settings.get(SCROLLBACK, Some(host)).unwrap(),
        (Value::Int(25_000), ValueSource::Host)
    );
    assert_eq!(
        device.settings.get(SCROLLBACK, None).unwrap().1,
        ValueSource::Default
    );
}

#[test]
fn both_projects_old_panes_and_the_host_setting_survive_quit() {
    let host = HostId::parse("dev-box").unwrap();
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = Directory(std::env::temp_dir().join(format!(
        "tauminus-demo-epic-{}-{unique}",
        std::process::id()
    )));
    std::fs::create_dir(&directory.0).unwrap();
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    // Dropping the first runtime also drops the sleeping workspace autosaver and its SQLite handle.
    runtime().block_on(save(&directory.0, &host));
    runtime().block_on(verify_restart(&directory.0, &host));
}
