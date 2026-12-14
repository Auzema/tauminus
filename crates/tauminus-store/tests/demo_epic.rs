// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The native EPIC restart gate uses M4's captured tmux inventory, M2's disk
//! workspace and M9's host settings. The fixture never opens a connection.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauminus_app::HostBook;
use tauminus_app::inventory::{SessionRecord, SessionScanner};
use tauminus_app::ports::{ExecOutput, ProjectStore};
use tauminus_app::settings::SettingsBook;
use tauminus_app::workspaces::Workspaces;
use tauminus_domain::settings::{Registry, Scope, Value, ValueSource};
use tauminus_domain::workspace::{
    PaneLaunch, PaneTree, ProjectSelection, SavedTab, TabKind, WorkspaceDoc,
};
use tauminus_domain::{
    Host, HostId, HostName, HostPath, HostRef, Label, OsFamily, Placement, ProjectId,
    ProjectOrigin, RuntimeId, RuntimeInstance, SessionKey, place,
};
use tauminus_runtime::TmuxScanner;
use tauminus_store::state::SqliteStateStore;
use tauminus_store::{JsonHostStore, JsonPaneTrees, JsonProjectStore, JsonSettingsStore};

const CAPTURE: &[u8] = include_bytes!("../../tauminus-runtime/tests/fixtures/tmux-3.5.txt");
const SCROLLBACK: &str = "terminal.scrollback";

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn scan(host: &HostRef) -> Vec<SessionRecord> {
    let output = ExecOutput {
        stdout: CAPTURE.to_vec(),
        stderr: vec![],
        code: Some(0),
        post_pin_error: None,
        stopped_at_cap: false,
        truncated: false,
    };
    let facts = TmuxScanner.parse(host, OsFamily::Posix, &output).unwrap();
    assert_eq!(facts.skipped, 0);
    assert_eq!(facts.sessions.len(), 2);
    facts.sessions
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
    for record in scan(&target) {
        let Placement::Project { id, .. } = place(&record.session, &projects, &BTreeMap::new())
        else {
            panic!("{} has no matching project", record.session.name);
        };
        let tab_id = format!("tab-{id}");
        let key = record.session.key;
        doc.selections.push(ProjectSelection {
            project: id.to_string(),
            tab: tab_id.clone(),
        });
        doc.tabs.push(SavedTab {
            window_ratios: BTreeMap::new(),
            id: tab_id,
            title: record.session.name,
            host: key.host,
            project: id,
            kind: TabKind::Terminal,
            folder: None,
            tree: PaneTree::pane(PaneLaunch::Session {
                host: host.to_string(),
                instance: key.instance.to_string(),
                runtime_id: key.runtime_id.to_string(),
                witness: record.witness,
                detached: true,
                conversation: None,
            }),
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
    let sessions = scan(&HostRef::Saved(host.clone()));
    for (name, id) in [("build", "api"), ("notes and logs", "notes")] {
        let session = sessions.iter().find(|r| r.session.name == name).unwrap();
        let tab = loaded.doc.tabs.iter().find(|t| t.title == name).unwrap();
        assert_eq!(tab.id, format!("tab-{id}"));
        assert_eq!(tab.project.as_str(), id);
        assert_eq!(tab.host, session.session.key.host);
        assert_eq!(
            place(&session.session, &projects, &BTreeMap::new()),
            Placement::Project {
                id: tab.project.clone(),
                confirmed: false
            }
        );
        assert!(loaded.doc.selections.contains(&ProjectSelection {
            project: id.into(),
            tab: tab.id.clone()
        }));
        let PaneTree::Pane {
            launch:
                PaneLaunch::Session {
                    host: stored_host,
                    instance,
                    runtime_id,
                    witness,
                    detached: true,
                    ..
                },
            ..
        } = &tab.tree
        else {
            panic!("{name} did not reopen as a detached persistent session");
        };
        let key = SessionKey::new(
            HostRef::Saved(HostId::parse(stored_host).unwrap()),
            RuntimeInstance::parse(instance).unwrap(),
            RuntimeId::parse(runtime_id).unwrap(),
        );
        assert_eq!((&key, *witness), (&session.session.key, session.witness));
    }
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
fn both_project_sessions_and_the_host_setting_survive_quit() {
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
