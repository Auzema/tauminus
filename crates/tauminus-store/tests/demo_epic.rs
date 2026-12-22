// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The native EPIC restart gate: two projects, their tabs (one of them saved by
//! v0.1.0 with tmux and Herdr panes) and a host setting survive quit. The
//! fixture never opens a connection.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauminus_app::HostBook;
use tauminus_app::ports::ProjectStore;
use tauminus_app::settings::SettingsBook;
use tauminus_app::state::StateStore;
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

/// A split as v0.1.0 wrote it: a tmux pane, a Herdr pane, an agent's pane with
/// its conversation, and a plain SSH pane.
const OLD_SPLIT: &str = r#"{"version":1,"tree":{"split":{"direction":"row","sizes":[25.0,25.0,25.0,25.0],"children":[{"pane":{"kind":"session","host":"dev-box","instance":"tmux:4242:1700000000","runtimeId":"$0","witness":1700000005}},{"pane":{"kind":"session","host":"dev-box","instance":"herdr:core-1","runtimeId":"t7","witness":42,"detached":true}},{"pane":{"kind":"session","host":"dev-box","instance":"tmux:4242:1700000000","runtimeId":"$3","witness":1700000009,"conversation":{"cli":"codex","id":"conversation-17","hostId":"dev-box"}}},{"pane":{"kind":"host","host":"dev-box","transport":"ssh"}}]}}}"#;
const SCROLLBACK: &str = "terminal.scrollback";

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Device {
    hosts: Arc<HostBook>,
    state: Arc<SqliteStateStore>,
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
            state.clone(),
        )
        .await
        .unwrap();
        Self {
            hosts,
            state,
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
    // The old version's bytes replace one tree, as an upgrade finds them.
    device
        .state
        .put_pane_tree("tab-notes".into(), OLD_SPLIT.into())
        .await
        .unwrap();
}

async fn verify_restart(path: &Path, host: &HostId) {
    let device = Device::open(path).await;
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
    let PaneTree::Split { children, .. } = &loaded.doc.tabs[1].tree else {
        panic!("the old split did not load whole");
    };
    let kept: Vec<_> = children
        .iter()
        .map(|child| match child {
            PaneTree::Pane {
                launch:
                    PaneLaunch::Session {
                        instance,
                        conversation,
                        ..
                    },
                ..
            } => (
                instance.as_str(),
                conversation.as_ref().map(|c| c.id.as_str()),
            ),
            other => {
                assert_eq!(*other, PaneTree::pane(ssh_pane(host)));
                ("ssh", None)
            }
        })
        .collect();
    assert_eq!(
        kept,
        [
            ("tmux:4242:1700000000", None),
            ("herdr:core-1", None),
            ("tmux:4242:1700000000", Some("conversation-17")),
            ("ssh", None),
        ]
    );
    // An unrelated change writes the old split back as it was.
    let mut doc = loaded.doc;
    doc.active_tab = Some("tab-api".into());
    device.workspace.save(doc).unwrap();
    device.workspace.flush().await.unwrap();
    assert_eq!(
        device.state.pane_tree("tab-notes".into()).await.unwrap(),
        Some(OLD_SPLIT.to_owned())
    );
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
