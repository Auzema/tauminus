// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeMap;

use tauminus_domain::{
    HostId, HostRef, Label, Project, ProjectId, ProjectList, ProjectOrigin, RuntimeId, SessionKey,
    place,
};

use super::*;
use crate::host_links::HERDR_SPACE_LABEL;

fn host(name: &str) -> HostRef {
    HostRef::Saved(HostId::parse(name).unwrap())
}

fn terminal(on: &str, address: &str, cwd: &str, space: Option<&str>) -> HerdrSession {
    HerdrSession {
        key: SessionKey::new(
            host(on),
            RuntimeInstance::herdr("core").unwrap(),
            RuntimeId::parse(address).unwrap(),
        ),
        created_ms: Some(1_700_000_000_000),
        name: Some(format!("{address} shell")),
        cwd: Some(cwd.to_owned()),
        current_dir: None,
        labels: space
            .map(|space| BTreeMap::from([(HERDR_SPACE_LABEL.to_owned(), space.to_owned())]))
            .unwrap_or_default(),
        metadata_unavailable: false,
    }
}

fn unreadable(on: &str, address: &str) -> HerdrSession {
    HerdrSession {
        created_ms: None,
        name: None,
        cwd: None,
        current_dir: None,
        labels: BTreeMap::new(),
        metadata_unavailable: true,
        ..terminal(on, address, "/", None)
    }
}

fn project(id: &str, on: &str, path: &str) -> Project {
    Project {
        id: ProjectId::parse(id).unwrap(),
        name: Label::parse(id).unwrap(),
        host: host(on),
        path: HostPath::parse(OsFamily::Posix, path).unwrap(),
        origin: ProjectOrigin::Manual,
        order: 0,
    }
}

fn placed(
    terminals: Vec<HerdrSession>,
    projects: Vec<Project>,
    confirmed: &BTreeMap<SessionKey, ProjectId>,
) -> Vec<Placement> {
    let (_, sessions) = read(HerdrScan::Running {
        version: "0.1.22".into(),
        sessions: terminals,
    });
    let sessions = sessions.unwrap();
    let projects = ProjectList::new(projects).unwrap();
    let mut placements: Vec<Placement> = sessions
        .iter()
        .map(|record| place(&record.session, &projects, confirmed))
        .collect();
    place_spaces(&sessions, &mut placements);
    placements
}

fn space(space: &str, folder: &str) -> Placement {
    Placement::Space {
        space: space.into(),
        folder: folder.into(),
    }
}

fn unassigned(reason: UnassignedReason) -> Placement {
    Placement::Unassigned { reason }
}

#[test]
fn two_spaces_on_a_host_are_two_projects_of_that_host_and_nothing_is_stored() {
    let placements = placed(
        vec![
            terminal("gpu", "t1", "/srv/train", Some("s1")),
            terminal("gpu", "t2", "/srv/train/", Some("s1")),
            terminal("gpu", "t3", "/srv/eval", Some("s2")),
        ],
        // A project of another host at the same folder takes nothing here.
        vec![project("train", "web", "/srv/train")],
        &BTreeMap::new(),
    );
    assert_eq!(
        placements,
        [
            space("s1", "/srv/train"),
            space("s1", "/srv/train"),
            space("s2", "/srv/eval"),
        ]
    );
}

#[test]
fn a_space_whose_folder_a_project_holds_goes_to_that_project() {
    let placements = placed(
        vec![
            terminal("gpu", "t1", "/srv/train", Some("s1")),
            terminal("gpu", "t2", "/srv/train", Some("s1")),
        ],
        vec![project("train", "gpu", "/srv")],
        &BTreeMap::new(),
    );
    let train = Placement::Project {
        id: ProjectId::parse("train").unwrap(),
        confirmed: false,
    };
    assert_eq!(placements, [train.clone(), train]);
}

#[test]
fn a_space_with_no_shared_folder_waits_with_the_reason() {
    let placements = placed(
        vec![
            terminal("gpu", "t1", "/srv/train", Some("s1")),
            terminal("gpu", "t2", "/srv/eval", Some("s1")),
        ],
        vec![project("train", "gpu", "/srv/train")],
        &BTreeMap::new(),
    );
    assert_eq!(
        placements,
        [
            unassigned(UnassignedReason::SpaceSplit),
            unassigned(UnassignedReason::SpaceSplit),
        ]
    );
}

#[test]
fn a_terminal_with_no_space_is_placed_by_its_folder_and_never_makes_a_project() {
    let placements = placed(
        vec![
            terminal("gpu", "t1", "/srv/train", None),
            terminal("gpu", "t2", "/tmp", None),
        ],
        vec![project("train", "gpu", "/srv/train")],
        &BTreeMap::new(),
    );
    assert_eq!(
        placements,
        [
            Placement::Project {
                id: ProjectId::parse("train").unwrap(),
                confirmed: false,
            },
            unassigned(UnassignedReason::NoSpace),
        ]
    );
}

#[test]
fn metadata_that_cannot_be_read_lists_the_session_and_says_so() {
    let (fact, sessions) = read(HerdrScan::Running {
        version: "0.1.22".into(),
        sessions: vec![unreadable("gpu", "t4")],
    });
    assert_eq!(fact.state, RuntimeState::Running);
    let [record] = sessions.unwrap().try_into().unwrap();
    assert!(record.metadata_unavailable);
    // The address is what is known, and what an attach by hand needs.
    assert_eq!(record.session.name, "t4");
    assert_eq!(record.session.key.runtime_id.as_str(), "t4");
    assert_eq!(record.session.windows, []);

    let placements = placed(
        vec![unreadable("gpu", "t4")],
        vec![project("train", "gpu", "/")],
        &BTreeMap::new(),
    );
    assert_eq!(
        placements,
        [unassigned(UnassignedReason::MetadataUnavailable)]
    );
    assert_eq!(
        UnassignedReason::MetadataUnavailable.to_string(),
        "Metadata unavailable"
    );
}

#[test]
fn a_mapping_the_user_confirmed_wins_over_the_space() {
    let mine = terminal("gpu", "t1", "/srv/train", Some("s1"));
    let confirmed = BTreeMap::from([(mine.key.clone(), ProjectId::parse("ops").unwrap())]);
    let placements = placed(
        vec![
            mine,
            terminal("gpu", "t2", "/srv/train", Some("s1")),
            unreadable("gpu", "t3"),
        ],
        vec![project("ops", "gpu", "/opt")],
        &confirmed,
    );
    assert_eq!(
        placements,
        [
            Placement::Project {
                id: ProjectId::parse("ops").unwrap(),
                confirmed: true,
            },
            space("s1", "/srv/train"),
            unassigned(UnassignedReason::MetadataUnavailable),
        ]
    );
}

#[test]
fn confirming_a_member_of_a_split_space_does_not_place_its_sibling() {
    let mine = terminal("gpu", "t1", "/one", Some("s1"));
    let ops = ProjectId::parse("ops").unwrap();
    let confirmed = BTreeMap::from([(mine.key.clone(), ops.clone())]);
    let placements = placed(
        vec![mine, terminal("gpu", "t2", "/two", Some("s1"))],
        vec![project("ops", "gpu", "/opt")],
        &confirmed,
    );
    assert_eq!(
        placements,
        [
            Placement::Project {
                id: ops,
                confirmed: true
            },
            unassigned(UnassignedReason::SpaceSplit),
        ]
    );
}

#[test]
fn a_core_that_needs_an_update_keeps_the_sessions_found_before() {
    let (fact, sessions) = read(HerdrScan::NeedsUpdate {
        version: "0.1.20".into(),
    });
    assert_eq!(fact.kind, RuntimeKind::Herdr);
    assert_eq!(fact.state, RuntimeState::NeedsUpdate);
    assert_eq!(fact.version.as_deref(), Some("0.1.20"));
    assert_eq!(sessions, None);

    let (fact, sessions) = read(HerdrScan::Absent);
    assert_eq!(fact.state, RuntimeState::Absent);
    assert_eq!(sessions, Some(Vec::new()));
}

#[test]
fn text_the_core_wrote_is_kept_only_as_it_may_be_shown() {
    let mut odd = terminal("gpu", "t1", "/srv/\u{202e}evil", Some("s\u{1b}1"));
    odd.name = Some("\u{200b}\u{7}".into());
    let (_, sessions) = read(HerdrScan::Running {
        version: "0.1.22".into(),
        sessions: vec![odd],
    });
    let [record] = sessions.unwrap().try_into().unwrap();
    assert_eq!(record.session.name, "t1");
    assert_eq!(record.space, None);
    assert_eq!(record.session.windows[0].start_dir, None);
}
