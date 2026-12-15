// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A workspace saved by the build before the runtime tabs holds a pane that
//! joined a tmux session by name. Upgrading must keep the tab, its siblings
//! and its split ratios, attach nothing, and leave saving on.
use std::path::PathBuf;
use std::sync::Arc;

use tauminus_app::state::StateStore;
use tauminus_app::workspaces::{TMUX_FROM_EARLIER, Workspaces};
use tauminus_domain::workspace::{
    Direction, PaneLaunch, PaneTree, SavedTab, TabKind, UnavailableReason, WorkspaceDoc,
};
use tauminus_domain::{HostRef, ProjectId};
use tauminus_store::JsonPaneTrees;
use tauminus_store::state::SqliteStateStore;

struct Directory(PathBuf);
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const OLD_BYTES: &str = r#"{"version":1,"tree":{"split":{"direction":"row","sizes":[30.0,70.0],"children":[
    {"pane":{"kind":"local","folder":"/srv/api"}},
    {"pane":{"kind":"host","host":"web","transport":"tmux"}}]}}}"#;

#[tokio::test]
async fn an_upgraded_split_with_the_old_tmux_leaf_loads_whole_and_saves() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let directory = Directory(std::env::temp_dir().join(format!(
        "tauminus-legacy-tmux-{}-{unique}",
        std::process::id()
    )));
    let state: Arc<dyn StateStore> = Arc::new(SqliteStateStore::open(&directory.0).unwrap().store);
    let workspaces = Workspaces::new(state.clone(), Arc::new(JsonPaneTrees), None);
    let tab = SavedTab {
        window_ratios: std::collections::BTreeMap::new(),
        id: "t1".into(),
        title: "Old".into(),
        host: HostRef::Local,
        project: ProjectId::parse("home").unwrap(),
        kind: TabKind::Terminal,
        folder: None,
        tree: PaneTree::pane(PaneLaunch::Local { folder: None }),
    };
    workspaces
        .save(WorkspaceDoc {
            tabs: vec![tab],
            ..WorkspaceDoc::default()
        })
        .unwrap();
    workspaces.flush().await.unwrap();
    // The previous build's bytes replace the tree, as an upgrade finds them.
    state
        .put_pane_tree("t1".into(), OLD_BYTES.into())
        .await
        .unwrap();

    let loaded = workspaces.load().await.unwrap();
    assert!(
        loaded.unreadable_tabs.is_empty(),
        "{:?}",
        loaded.unreadable_tabs
    );
    assert_eq!(loaded.failed_tabs.len(), 0);
    let expected = PaneTree::Split {
        desktop_sizes: Vec::new(),
        phone_sizes: Vec::new(),
        focused_child: 0,
        direction: Direction::Row,
        sizes: vec![30.0, 70.0],
        children: vec![
            PaneTree::pane(PaneLaunch::Local {
                folder: Some("/srv/api".into()),
            }),
            PaneTree::pane(PaneLaunch::Unavailable {
                label: TMUX_FROM_EARLIER.into(),
                reason: UnavailableReason::NotRestorable,
                conversation: None,
            }),
        ],
    };
    assert_eq!(loaded.doc.tabs[0].tree, expected);

    // Saving works and keeps the same tree, with no session name written.
    let mut doc = loaded.doc.clone();
    doc.tabs[0].title = "Renamed".into();
    workspaces.save(doc).unwrap();
    workspaces.flush().await.unwrap();
    let again = workspaces.load().await.unwrap();
    assert_eq!(again.doc.tabs[0].title, "Renamed");
    assert_eq!(again.doc.tabs[0].tree, expected);
    let text = state.pane_tree("t1".into()).await.unwrap().unwrap();
    assert!(!text.contains(r#""transport":"tmux""#), "{text}");
}
