// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use tauminus_domain::{HostPath, Label, OsFamily, Project};

use super::*;

fn entry(host: HostRef, known: bool, origin: ProjectOrigin) -> ProjectEntry {
    ProjectEntry {
        project: Project {
            id: ProjectId::parse("p1").unwrap(),
            host,
            path: HostPath::parse(OsFamily::Posix, "/srv/api").unwrap(),
            name: Label::parse("api").unwrap(),
            origin,
            order: 3,
        },
        host_known: known,
    }
}

#[test]
fn a_view_shows_the_host_by_id_and_flags_a_missing_one() {
    let local = view(&entry(HostRef::Local, true, ProjectOrigin::Manual));
    assert_eq!(local.host, None);
    assert!(local.host_known && !local.home);
    let saved = view(&entry(
        HostRef::Saved(HostId::parse("web").unwrap()),
        false,
        ProjectOrigin::herdr("team").unwrap(),
    ));
    assert_eq!(saved.host.as_deref(), Some("web"));
    assert!(!saved.host_known);
    assert_eq!(
        saved.origin,
        ProjectOriginView::Herdr {
            space: "team".into()
        }
    );
    assert_eq!(saved.order, 3);
}

#[test]
fn errors_map_to_codes_and_field_errors_name_their_field() {
    let missing: CommandError = ProjectsError::Folder(FolderProblem::Missing).into();
    assert_eq!(missing.code, ErrorCode::InvalidArgument);
    assert!(missing.message.starts_with("path: "), "{}", missing.message);
    let twice: CommandError =
        ProjectsError::Project(ProjectError::Duplicate { name: "api".into() }).into();
    assert_eq!(twice.code, ErrorCode::InvalidArgument);
    assert!(twice.message.starts_with("path: "), "{}", twice.message);
    assert!(twice.message.contains("api"));
    let full: CommandError = ProjectsError::Project(ProjectError::TooManyOnHost).into();
    assert_eq!(full.code, ErrorCode::LimitReached);
    let home: CommandError = ProjectsError::Project(ProjectError::Home).into();
    assert_eq!(home.code, ErrorCode::NotAllowed);
    let gone: CommandError =
        ProjectsError::Project(ProjectError::NoSuch(ProjectId::parse("x").unwrap())).into();
    assert_eq!(gone.code, ErrorCode::NotFound);
    let down: CommandError =
        ProjectsError::Folder(FolderProblem::Unreachable("offline".into())).into();
    assert_eq!(down.code, ErrorCode::Unavailable);
}

#[test]
fn a_problem_keeps_its_cause_in_the_message() {
    let view = problem_view(&FolderProblem::Unreadable("permission denied".into()));
    assert_eq!(view.kind, ProblemKind::Unreadable);
    assert!(view.message.contains("permission denied"));
}

#[test]
fn a_deleted_host_is_unavailable_and_carries_no_field() {
    let gone: CommandError = ProjectsError::HostGone(HostId::parse("web").unwrap()).into();
    assert_eq!(gone.code, ErrorCode::Unavailable);
    assert!(gone.message.contains("web"));
    assert!(!gone.message.starts_with("path: "));
}
