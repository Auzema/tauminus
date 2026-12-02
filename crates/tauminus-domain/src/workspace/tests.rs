// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

fn local() -> PaneTree {
    PaneTree::Pane(PaneLaunch::Local { folder: None })
}

fn host(id: &str) -> PaneTree {
    PaneTree::Pane(PaneLaunch::Host {
        host: id.into(),
        transport: Transport::Ssh,
    })
}

fn split(children: Vec<PaneTree>) -> PaneTree {
    PaneTree::Split {
        direction: Direction::Row,
        sizes: vec![1.0; children.len()],
        children,
    }
}

fn tab(id: &str, project: Option<&str>, tree: PaneTree) -> SavedTab {
    SavedTab {
        id: id.into(),
        title: format!("Tab {id}"),
        host: None,
        project: project.map(Into::into),
        folder: None,
        tree,
    }
}

#[test]
fn a_tree_within_the_bounds_passes_unchanged() {
    let tree = split(vec![local(), split(vec![host("h1"), local()])]);
    assert_eq!(tree.clone().check().unwrap(), tree);
    assert_eq!(tree.panes(), 3);
}

#[test]
fn depth_is_refused_before_the_panes_are_counted() {
    let mut tree = local();
    for _ in 0..=MAX_SPLIT_DEPTH {
        tree = split(vec![tree]);
    }
    assert_eq!(
        tree.check(),
        Err(WorkspaceError::Limit {
            what: "nested splits",
            max: MAX_SPLIT_DEPTH
        })
    );
}

#[test]
fn a_tab_holds_at_most_sixteen_panes() {
    let fits = split((0..MAX_PANES_PER_TAB).map(|_| local()).collect());
    assert!(fits.check().is_ok());
    let over = split((0..=MAX_PANES_PER_TAB).map(|_| local()).collect());
    assert!(matches!(
        over.check(),
        Err(WorkspaceError::Limit {
            what: "panes in a tab",
            ..
        })
    ));
}

#[test]
fn unusable_sizes_become_equal_shares() {
    for sizes in [
        vec![1.0],
        vec![f64::NAN, 1.0],
        vec![0.0, 1.0],
        vec![-1.0, 2.0],
        vec![f64::INFINITY, 1.0],
    ] {
        let tree = PaneTree::Split {
            direction: Direction::Column,
            sizes,
            children: vec![local(), local()],
        };
        let PaneTree::Split { sizes, .. } = tree.check().unwrap() else {
            panic!("a split stays a split");
        };
        assert_eq!(sizes, [1.0, 1.0]);
    }
}

#[test]
fn an_empty_split_and_oversized_fields_are_refused() {
    let empty = PaneTree::Split {
        direction: Direction::Row,
        sizes: vec![],
        children: vec![],
    };
    assert!(empty.check().is_err());
    let label = PaneTree::Pane(PaneLaunch::Unavailable {
        label: "x".repeat(MAX_LABEL_BYTES + 1),
        reason: UnavailableReason::ConnectionNotSaved,
    });
    assert!(label.check().is_err());
    let folder = PaneTree::Pane(PaneLaunch::Local {
        folder: Some("/".repeat(MAX_FOLDER_BYTES + 1)),
    });
    assert!(folder.check().is_err());
    assert!(host("").check().is_err());
}

#[test]
fn a_workspace_counts_panes_across_its_tabs() {
    let tabs = (0..5)
        .map(|i| tab(&format!("t{i}"), None, split(vec![local(), local()])))
        .collect();
    let doc = WorkspaceDoc {
        tabs,
        ..WorkspaceDoc::default()
    };
    assert!(doc.clone().check(10).is_ok());
    assert_eq!(
        doc.check(9),
        Err(WorkspaceError::Limit {
            what: "panes",
            max: 9
        })
    );
}

#[test]
fn tab_ids_are_unique() {
    let doc = WorkspaceDoc {
        tabs: vec![tab("t", None, local()), tab("t", None, local())],
        ..WorkspaceDoc::default()
    };
    assert!(doc.check(MAX_PANES).is_err());
}

#[test]
fn a_selection_names_a_tab_of_its_own_project() {
    let tabs = vec![
        tab("a1", Some("alpha"), local()),
        tab("b1", Some("beta"), local()),
        tab("loose", None, local()),
    ];
    let with = |project: &str, tab: &str| WorkspaceDoc {
        tabs: tabs.clone(),
        active_tab: None,
        selections: vec![ProjectSelection {
            project: project.into(),
            tab: tab.into(),
        }],
    };
    assert!(with("alpha", "a1").check(MAX_PANES).is_ok());
    assert!(
        with("alpha", "b1").check(MAX_PANES).is_err(),
        "another project's tab"
    );
    assert!(
        with("alpha", "loose").check(MAX_PANES).is_err(),
        "a tab without a project"
    );
    assert!(
        with("alpha", "gone").check(MAX_PANES).is_err(),
        "a tab not in the workspace"
    );

    let twice = WorkspaceDoc {
        selections: vec![
            ProjectSelection {
                project: "alpha".into(),
                tab: "a1".into(),
            },
            ProjectSelection {
                project: "alpha".into(),
                tab: "a1".into(),
            },
        ],
        ..with("alpha", "a1")
    };
    assert!(twice.check(MAX_PANES).is_err());
}

#[test]
fn hosts_lists_each_saved_host_once() {
    let doc = WorkspaceDoc {
        tabs: vec![
            tab("t1", None, split(vec![host("h1"), host("h2")])),
            tab("t2", None, split(vec![host("h1"), local()])),
        ],
        ..WorkspaceDoc::default()
    };
    assert_eq!(doc.hosts(), ["h1", "h2"]);
}
