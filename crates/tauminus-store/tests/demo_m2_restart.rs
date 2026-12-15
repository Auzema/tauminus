// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! M2's disk restart gate. No connector or terminal launcher is constructed:
//! loading saved projects/layout describes work and never starts host processes.
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tauminus_app::layout::DeviceLayouts;
use tauminus_app::ports::{
    BoxFuture, ExecError, ExecOutput, ExecRequest, FolderProblem, FolderScan, HostExec, HostFolders,
};
use tauminus_app::state::{DeviceClass, StateStore};
use tauminus_app::workspaces::Workspaces;
use tauminus_app::{HostBook, Projects};
use tauminus_domain::sidebar::{Sidebar, SidebarForm};
use tauminus_domain::tree::{OpenBranches, TreeNode};
use tauminus_domain::workspace::{
    Conversation, Direction, PaneLaunch, PaneTree, ProjectSelection, SavedTab, TabKind,
    UnavailableReason, WorkspaceDoc,
};
use tauminus_domain::{HostPath, HostRef, OsFamily, ProjectOrigin};
use tauminus_store::state::SqliteStateStore;
use tauminus_store::{JsonHostStore, JsonLayouts, JsonPaneTrees, JsonProjectStore};

struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Local fixture filesystem only. Every port use is counted so reopening must
/// prove it did not probe folders, run git, or otherwise start work on a host.
struct LocalFiles(AtomicUsize);
impl HostFolders for LocalFiles {
    fn family<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<OsFamily, FolderProblem>> {
        assert_eq!(*host, HostRef::Local);
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Ok(if cfg!(windows) {
                OsFamily::Windows
            } else {
                OsFamily::Posix
            })
        })
    }
    fn probe<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a HostPath,
    ) -> BoxFuture<'a, Result<(), FolderProblem>> {
        assert_eq!(*host, HostRef::Local);
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            std::fs::read_dir(path.as_str())
                .map(drop)
                .map_err(|e| FolderProblem::Unreadable(e.to_string()))
        })
    }
    fn home<'a>(&'a self, _: &'a HostRef) -> BoxFuture<'a, Result<HostPath, FolderProblem>> {
        panic!("restore must not discover a home folder")
    }
    fn list<'a>(
        &'a self,
        _: &'a HostRef,
        _: &'a HostPath,
    ) -> BoxFuture<'a, Result<FolderScan, FolderProblem>> {
        panic!("restore must not scan folders")
    }
}
impl HostExec for LocalFiles {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        _: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        assert_eq!(*host, HostRef::Local);
        self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Err(ExecError::Spawn(
                "Git metadata is not part of this fixture".into(),
            ))
        })
    }
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
}

#[test]
fn m2_projects_tabs_selection_tree_and_ratio_survive_a_real_disk_restart() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = Directory(
        std::env::temp_dir().join(format!("tauminus-demo-m2-{}-{unique}", std::process::id())),
    );
    let config = directory.0.join("config");
    let first_path = directory.0.join("demo");
    let other_path = directory.0.join("second");
    std::fs::create_dir_all(&first_path).unwrap();
    std::fs::create_dir_all(&other_path).unwrap();
    let ports = Arc::new(LocalFiles(AtomicUsize::new(0)));
    let expected = runtime().block_on(save_demo(&config, &first_path, &other_path, &ports));
    // The first runtime and every adapter/SQLite handle are gone before this open.
    assert!(config.join("state.db").is_file());
    assert!(config.join("projects.json").is_file());
    ports.0.store(0, Ordering::SeqCst);
    runtime().block_on(check_restored(&config, &ports, &expected));
    assert_eq!(
        ports.0.load(Ordering::SeqCst),
        0,
        "restoring metadata never probes or starts host processes"
    );
}

type SavedDemo = (
    Vec<tauminus_app::ProjectEntry>,
    WorkspaceDoc,
    OpenBranches,
    Sidebar,
);

async fn save_demo(
    config: &std::path::Path,
    first_path: &std::path::Path,
    other_path: &std::path::Path,
    ports: &Arc<LocalFiles>,
) -> SavedDemo {
    let opened = SqliteStateStore::open(config).unwrap();
    assert!(opened.notice.is_none());
    let state: Arc<dyn StateStore> = Arc::new(opened.store);
    let hosts = Arc::new(
        HostBook::open(Arc::new(JsonHostStore::new(config.join("hosts.json"))))
            .await
            .unwrap(),
    );
    let projects = Projects::open(
        Arc::new(JsonProjectStore::new(config.join("projects.json"))),
        ports.clone(),
        ports.clone(),
        hosts.clone(),
        None,
    )
    .await
    .unwrap();
    let first = projects
        .add(
            HostRef::Local,
            first_path.to_str().unwrap(),
            Some("M2 demo"),
            ProjectOrigin::Manual,
        )
        .await
        .unwrap()
        .project;
    let second = projects
        .add(
            HostRef::Local,
            other_path.to_str().unwrap(),
            Some("Second project"),
            ProjectOrigin::Manual,
        )
        .await
        .unwrap()
        .project;
    let workspaces = Workspaces::new(state.clone(), Arc::new(JsonPaneTrees), Some(hosts));
    assert!(
        workspaces.load().await.unwrap().doc.tabs.is_empty(),
        "adding projects creates zero tabs"
    );
    projects.move_to(&first.id, 1).await.unwrap();
    assert_eq!(
        projects
            .list()
            .await
            .iter()
            .map(|entry| entry.project.id.clone())
            .collect::<Vec<_>>(),
        [second.id.clone(), first.id.clone()]
    );
    let doc = demo_workspace(&first);
    workspaces.save(doc.clone()).unwrap();
    workspaces.flush().await.unwrap();
    let tree = OpenBranches::new(true, false, vec![TreeNode::Project(first.id.clone())]).unwrap();
    let sidebar = Sidebar::new(SidebarForm::Tree, 312.0);
    let layouts = DeviceLayouts::new(state.clone(), Arc::new(JsonLayouts));
    for (class, tab, sizes) in [
        (DeviceClass::Desktop, "build", [40.0, 60.0]),
        (DeviceClass::Phone, "build", [70.0, 30.0]),
        (DeviceClass::Desktop, "review", [25.0, 75.0]),
    ] {
        layouts
            .save_pane_ratios(
                class,
                tab,
                &[("root:row(p,p)".into(), sizes.to_vec())].into(),
            )
            .await
            .unwrap();
    }
    layouts
        .save_inspector(
            DeviceClass::Desktop,
            &tauminus_domain::inspector::Inspector::new(350.0),
        )
        .await
        .unwrap();

    layouts
        .save_open_branches(DeviceClass::Desktop, &tree)
        .await
        .unwrap();
    layouts
        .save_sidebar(DeviceClass::Desktop, &sidebar)
        .await
        .unwrap();
    state.make_durable().await.unwrap();
    (projects.list().await, doc, tree, sidebar)
}

async fn check_restored(config: &std::path::Path, ports: &Arc<LocalFiles>, expected: &SavedDemo) {
    let (expected_projects, expected_doc, expected_tree, expected_sidebar) = expected;
    let opened = SqliteStateStore::open(config).unwrap();
    assert!(
        opened.notice.is_none(),
        "a restart reads the original database, not a recovered empty one"
    );
    let state: Arc<dyn StateStore> = Arc::new(opened.store);
    let hosts = Arc::new(
        HostBook::open(Arc::new(JsonHostStore::new(config.join("hosts.json"))))
            .await
            .unwrap(),
    );
    let projects = Projects::open(
        Arc::new(JsonProjectStore::new(config.join("projects.json"))),
        ports.clone(),
        ports.clone(),
        hosts.clone(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(projects.list().await, *expected_projects);
    let loaded = Workspaces::new(state.clone(), Arc::new(JsonPaneTrees), Some(hosts))
        .load()
        .await
        .unwrap();
    assert_eq!(loaded.doc, *expected_doc);
    assert!(
        loaded.failed_tabs.is_empty()
            && loaded.unreadable_tabs.is_empty()
            && loaded.missing_hosts.is_empty()
    );
    let layouts = DeviceLayouts::new(state, Arc::new(JsonLayouts));
    let desktop = layouts.pane_ratios(DeviceClass::Desktop).await.unwrap();
    let phone = layouts.pane_ratios(DeviceClass::Phone).await.unwrap();
    assert_eq!(desktop.len(), 2);
    assert_eq!(desktop["build"]["root:row(p,p)"], [40.0, 60.0]);
    assert_eq!(desktop["review"]["root:row(p,p)"], [25.0, 75.0]);
    assert_eq!(phone.len(), 1);
    assert_eq!(phone["build"]["root:row(p,p)"], [70.0, 30.0]);

    assert_eq!(
        layouts.open_branches(DeviceClass::Desktop).await.unwrap(),
        *expected_tree
    );
    assert_eq!(
        layouts.sidebar(DeviceClass::Desktop).await.unwrap(),
        Some(*expected_sidebar)
    );
}

fn demo_workspace(first: &tauminus_domain::Project) -> WorkspaceDoc {
    let pane = PaneTree::pane(PaneLaunch::Local {
        folder: Some(first.path.as_str().into()),
    });
    WorkspaceDoc {
        tabs: vec![
            SavedTab {
                window_ratios: std::collections::BTreeMap::new(),
                id: "build".into(),
                title: "Build".into(),
                host: HostRef::Local,
                project: first.id.clone(),
                kind: TabKind::Terminal,
                folder: Some(first.path.as_str().into()),
                tree: pane.clone(),
            },
            SavedTab {
                window_ratios: std::collections::BTreeMap::new(),
                id: "review".into(),
                title: "Review".into(),
                host: HostRef::Local,
                project: first.id.clone(),
                kind: TabKind::Terminal,
                folder: Some(first.path.as_str().into()),
                tree: PaneTree::Split {
                    desktop_sizes: Vec::new(),
                    phone_sizes: Vec::new(),
                    focused_child: 1,
                    direction: Direction::Row,
                    sizes: vec![40.0, 60.0],
                    children: vec![
                        pane,
                        PaneTree::Pane {
                            launch: PaneLaunch::Local {
                                folder: Some(first.path.as_str().into()),
                            },
                            name: Some("Review logs".into()),
                        },
                    ],
                },
            },
            SavedTab {
                window_ratios: std::collections::BTreeMap::new(),
                id: "agent".into(),
                title: "Review agent".into(),
                host: HostRef::Local,
                project: first.id.clone(),
                kind: TabKind::Agent,
                folder: Some(first.path.as_str().into()),
                tree: PaneTree::pane(PaneLaunch::Unavailable {
                    label: "Codex".into(),
                    reason: UnavailableReason::PlainAgent,
                    conversation: Some(Conversation {
                        cli: "codex".into(),
                        id: "conversation-17".into(),
                        host_id: None,
                    }),
                }),
            },
        ],
        active_tab: Some("review".into()),
        selections: vec![ProjectSelection {
            project: first.id.as_str().into(),
            tab: "review".into(),
        }],
    }
}
