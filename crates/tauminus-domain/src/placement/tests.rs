// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::hosts::{HostId, Label};
use crate::project::{HostRef, ProjectOrigin};
use crate::runtime::{RuntimeId, RuntimeInstance};

fn saved(id: &str) -> HostRef {
    HostRef::Saved(HostId::parse(id).unwrap())
}

fn pid(id: &str) -> ProjectId {
    ProjectId::parse(id).unwrap()
}

fn list(os: OsFamily, host: &HostRef, roots: &[(&str, &str)]) -> ProjectList {
    let mut l = ProjectList::default();
    for (id, path) in roots {
        l.add(
            pid(id),
            host.clone(),
            HostPath::parse(os, path).unwrap(),
            Label::parse(id).unwrap(),
            ProjectOrigin::Manual,
        )
        .unwrap();
    }
    l
}

fn key(host: &HostRef, instance: u64, id: &str) -> SessionKey {
    SessionKey::new(
        host.clone(),
        RuntimeInstance::tmux(1, instance),
        RuntimeId::parse(id).unwrap(),
    )
}

fn window(index: u32, start: Option<&str>) -> Window {
    Window {
        index,
        id: Some(index),
        name: format!("w{index}"),
        start_dir: start.map(str::to_owned),
        current_dir: None,
    }
}

fn session(host: &HostRef, os: OsFamily, dirs: &[Option<&str>]) -> DiscoveredSession {
    DiscoveredSession {
        key: key(host, 1, "$1"),
        name: "build".to_owned(),
        os,
        home: None,
        windows: (0u32..).zip(dirs).map(|(i, d)| window(i, *d)).collect(),
    }
}

fn nobody() -> BTreeMap<SessionKey, ProjectId> {
    BTreeMap::new()
}

fn one(os: OsFamily, roots: &[(&str, &str)], dir: &str) -> Placement {
    let host = saved("h1");
    place(
        &session(&host, os, &[Some(dir)]),
        &list(os, &host, roots),
        &nobody(),
    )
}

fn suggested(id: &str) -> Placement {
    Placement::Project {
        id: pid(id),
        confirmed: false,
    }
}

fn reason(p: &Placement) -> String {
    match p {
        Placement::Unassigned { reason } => reason.to_string(),
        Placement::Project { .. } | Placement::Space { .. } => {
            panic!("expected Unassigned, got {p:?}")
        }
    }
}

#[test]
fn directory_boundaries_not_string_prefixes() {
    let roots = [("api", "/srv/api")];
    assert_eq!(one(OsFamily::Posix, &roots, "/srv/api"), suggested("api"));
    assert_eq!(
        one(OsFamily::Posix, &roots, "/srv/api/src"),
        suggested("api")
    );
    assert_eq!(one(OsFamily::Posix, &roots, "/srv/api/"), suggested("api"));
    assert_eq!(
        reason(&one(OsFamily::Posix, &roots, "/srv/api-v2")),
        "Window 0 is outside every project"
    );
    assert_eq!(
        reason(&one(OsFamily::Posix, &roots, "/srv/ap")),
        "Window 0 is outside every project"
    );
    assert_eq!(
        reason(&one(OsFamily::Posix, &roots, "/srv")),
        "Window 0 is outside every project"
    );
}

#[test]
fn linux_is_case_sensitive_and_windows_is_not() {
    assert!(matches!(
        one(OsFamily::Posix, &[("a", "/srv/Api")], "/srv/api"),
        Placement::Unassigned { .. }
    ));
    let roots = [("w", r"C:\Work\Api")];
    assert_eq!(
        one(OsFamily::Windows, &roots, "c:/work/api/src"),
        suggested("w")
    );
    assert_eq!(
        one(OsFamily::Windows, &roots, r"C:\WORK\API"),
        suggested("w")
    );
    assert!(matches!(
        one(OsFamily::Windows, &roots, r"C:\Work\Api2"),
        Placement::Unassigned { .. }
    ));
    assert!(matches!(
        one(OsFamily::Windows, &roots, r"D:\Work\Api"),
        Placement::Unassigned { .. }
    ));
}

#[test]
fn the_deepest_root_wins_in_any_list_order() {
    for roots in [
        [
            ("outer", "/srv"),
            ("inner", "/srv/api/v2"),
            ("mid", "/srv/api"),
        ],
        [
            ("inner", "/srv/api/v2"),
            ("mid", "/srv/api"),
            ("outer", "/srv"),
        ],
    ] {
        assert_eq!(
            one(OsFamily::Posix, &roots, "/srv/api/v2/src"),
            suggested("inner")
        );
        assert_eq!(one(OsFamily::Posix, &roots, "/srv/api/x"), suggested("mid"));
        assert_eq!(one(OsFamily::Posix, &roots, "/srv/web"), suggested("outer"));
    }
}

#[test]
fn a_root_directory_project_holds_everything_on_its_host() {
    assert_eq!(
        one(OsFamily::Posix, &[("root", "/"), ("a", "/a")], "/b/c"),
        suggested("root")
    );
    assert_eq!(
        one(OsFamily::Windows, &[("c", r"C:\")], r"c:/x"),
        suggested("c")
    );
}

#[test]
fn tilde_resolves_to_the_hosts_home() {
    let host = saved("h1");
    let projects = list(OsFamily::Posix, &host, &[("app", "/home/dev/app")]);
    let mut s = session(&host, OsFamily::Posix, &[Some("~/app/src"), Some("~/app")]);
    s.home = Some(HostPath::parse(OsFamily::Posix, "/home/dev").unwrap());
    assert_eq!(place(&s, &projects, &nobody()), suggested("app"));

    // `~` alone is the home folder, which is not inside the project.
    s.windows = vec![window(0, Some("~"))];
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Window 0 is outside every project"
    );

    // `~user` names another account: it is no path to resolve.
    s.windows = vec![window(0, Some("~dev/app"))];
    assert!(
        reason(&place(&s, &projects, &nobody())).starts_with("Window 0 has an unusable directory")
    );

    // No home known.
    s.home = None;
    s.windows = vec![window(0, Some("~/app"))];
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Window 0 starts in ~ and the home folder is unknown"
    );
}

#[test]
fn tilde_on_windows_accepts_both_separators() {
    let host = saved("h1");
    let projects = list(OsFamily::Windows, &host, &[("p", r"C:\Users\Dev\proj")]);
    let mut s = session(
        &host,
        OsFamily::Windows,
        &[Some("~/proj"), Some(r"~\proj\src")],
    );
    s.home = Some(HostPath::parse(OsFamily::Windows, r"c:\users\dev").unwrap());
    assert_eq!(place(&s, &projects, &nobody()), suggested("p"));
}

#[test]
fn windows_spanning_two_projects_are_unassigned() {
    let host = saved("h1");
    let projects = list(OsFamily::Posix, &host, &[("a", "/srv/a"), ("b", "/srv/b")]);
    let s = session(
        &host,
        OsFamily::Posix,
        &[Some("/srv/a"), Some("/srv/b/x"), Some("/srv/a/y")],
    );
    let p = place(&s, &projects, &nobody());
    assert_eq!(reason(&p), "Windows span 2 projects");
    assert_eq!(
        p,
        Placement::Unassigned {
            reason: UnassignedReason::Span { projects: 2 }
        }
    );
    // Three windows in one project are one project.
    let s = session(
        &host,
        OsFamily::Posix,
        &[Some("/srv/a"), Some("/srv/a/x"), Some("/srv/a/y")],
    );
    assert_eq!(place(&s, &projects, &nobody()), suggested("a"));
}

#[test]
fn nested_roots_in_one_session_span_when_windows_pick_different_depths() {
    let host = saved("h1");
    let projects = list(
        OsFamily::Posix,
        &host,
        &[("outer", "/srv"), ("inner", "/srv/api")],
    );
    let s = session(
        &host,
        OsFamily::Posix,
        &[Some("/srv/api/x"), Some("/srv/web")],
    );
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Windows span 2 projects"
    );
}

#[test]
fn a_window_without_a_directory_is_unassigned_with_its_reason() {
    let host = saved("h1");
    let projects = list(OsFamily::Posix, &host, &[("a", "/srv/a")]);
    let s = session(&host, OsFamily::Posix, &[Some("/srv/a"), None]);
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Window 1 has no working directory"
    );
    let s = session(&host, OsFamily::Posix, &[Some("")]);
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Window 0 has no working directory"
    );
    // The current directory is no substitute for a missing start directory.
    let mut s = session(&host, OsFamily::Posix, &[None]);
    s.windows[0].current_dir = Some("/srv/a".to_owned());
    assert!(matches!(
        place(&s, &projects, &nobody()),
        Placement::Unassigned {
            reason: UnassignedReason::NoDirectory { window: 0 }
        }
    ));
}

#[test]
fn a_session_without_windows_or_with_a_bad_path_is_unassigned() {
    let host = saved("h1");
    let projects = list(OsFamily::Posix, &host, &[("a", "/srv/a")]);
    let s = session(&host, OsFamily::Posix, &[]);
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "The session has no windows"
    );
    for bad in ["relative/dir", "/srv/a/../b", "/srv/a\u{0}"] {
        let s = session(&host, OsFamily::Posix, &[Some(bad)]);
        assert!(
            matches!(
                place(&s, &projects, &nobody()),
                Placement::Unassigned {
                    reason: UnassignedReason::BadDirectory { window: 0, .. }
                }
            ),
            "{bad:?}"
        );
    }
}

#[test]
fn start_directory_decides_not_the_current_one() {
    let host = saved("h1");
    let projects = list(OsFamily::Posix, &host, &[("a", "/srv/a"), ("b", "/srv/b")]);
    let mut s = session(&host, OsFamily::Posix, &[Some("/srv/a")]);
    s.windows[0].current_dir = Some("/srv/b".to_owned());
    assert_eq!(place(&s, &projects, &nobody()), suggested("a"));
}

#[test]
fn matching_stays_on_the_sessions_host() {
    let (h1, h2) = (saved("h1"), saved("h2"));
    let mut projects = list(OsFamily::Posix, &h2, &[("far", "/srv/a")]);
    projects
        .add(
            pid("near"),
            h1.clone(),
            HostPath::parse(OsFamily::Posix, "/other").unwrap(),
            Label::parse("near").unwrap(),
            ProjectOrigin::Manual,
        )
        .unwrap();
    let s = session(&h1, OsFamily::Posix, &[Some("/srv/a")]);
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Window 0 is outside every project"
    );
    // This computer is a host of its own.
    let s = session(&HostRef::Local, OsFamily::Posix, &[Some("/srv/a")]);
    assert!(matches!(
        place(&s, &projects, &nobody()),
        Placement::Unassigned { .. }
    ));
}

#[test]
fn a_confirmed_mapping_wins_even_when_the_directory_moved() {
    let host = saved("h1");
    let projects = list(OsFamily::Posix, &host, &[("a", "/srv/a"), ("b", "/srv/b")]);
    let mut s = session(&host, OsFamily::Posix, &[Some("/srv/a")]);
    let mut confirmed = nobody();
    confirmed.insert(s.key.clone(), pid("a"));
    assert_eq!(
        place(&s, &projects, &confirmed),
        Placement::Project {
            id: pid("a"),
            confirmed: true
        }
    );
    // The window moved into b, left every project, or lost its directory.
    for dir in [Some("/srv/b"), Some("/tmp"), None] {
        s.windows = vec![window(0, dir)];
        assert_eq!(
            place(&s, &projects, &confirmed),
            Placement::Project {
                id: pid("a"),
                confirmed: true
            },
            "{dir:?}"
        );
    }
    // Windows that span projects, and no windows at all.
    s.windows = vec![window(0, Some("/srv/a")), window(1, Some("/srv/b"))];
    assert!(matches!(
        place(&s, &projects, &confirmed),
        Placement::Project {
            confirmed: true,
            ..
        }
    ));
    s.windows.clear();
    assert!(matches!(
        place(&s, &projects, &confirmed),
        Placement::Project {
            confirmed: true,
            ..
        }
    ));
}

#[test]
fn a_confirmed_mapping_belongs_to_one_key() {
    let host = saved("h1");
    let projects = list(OsFamily::Posix, &host, &[("a", "/srv/a"), ("b", "/srv/b")]);
    let mut s = session(&host, OsFamily::Posix, &[Some("/srv/b")]);
    let mut confirmed = nobody();
    confirmed.insert(key(&host, 1, "$1"), pid("a"));
    // The same name and id on another instance is another session.
    s.key = key(&host, 2, "$1");
    assert_eq!(place(&s, &projects, &confirmed), suggested("b"));
}

#[test]
fn a_confirmed_mapping_to_a_missing_or_foreign_project_is_ignored() {
    let (h1, h2) = (saved("h1"), saved("h2"));
    let mut projects = list(OsFamily::Posix, &h2, &[("far", "/srv/a")]);
    projects
        .add(
            pid("a"),
            h1.clone(),
            HostPath::parse(OsFamily::Posix, "/srv/a").unwrap(),
            Label::parse("a").unwrap(),
            ProjectOrigin::Manual,
        )
        .unwrap();
    let s = session(&h1, OsFamily::Posix, &[Some("/srv/a")]);
    for stale in ["gone", "far", "home"] {
        let mut confirmed = nobody();
        confirmed.insert(s.key.clone(), pid(stale));
        assert_eq!(place(&s, &projects, &confirmed), suggested("a"), "{stale}");
    }
}

#[test]
fn home_never_matches_unless_confirmed() {
    let projects = ProjectList::default();
    let mut s = session(
        &HostRef::Local,
        OsFamily::Posix,
        &[Some("/home/dev"), Some("~")],
    );
    s.home = Some(HostPath::parse(OsFamily::Posix, "/home/dev").unwrap());
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Window 0 is outside every project"
    );
    let mut confirmed = nobody();
    confirmed.insert(s.key.clone(), ProjectId::home());
    assert_eq!(
        place(&s, &projects, &confirmed),
        Placement::Project {
            id: ProjectId::home(),
            confirmed: true
        }
    );
    // Home is of This computer only.
    let host = saved("h1");
    let s = session(&host, OsFamily::Posix, &[Some("/home/dev")]);
    let mut confirmed = nobody();
    confirmed.insert(s.key.clone(), ProjectId::home());
    assert!(matches!(
        place(&s, &projects, &confirmed),
        Placement::Unassigned { .. }
    ));
}

#[test]
fn twin_roots_resolve_to_the_lower_id() {
    // Sync may carry one folder twice.
    let host = saved("h1");
    let mk = |id: &str| Project {
        id: pid(id),
        host: host.clone(),
        path: HostPath::parse(OsFamily::Posix, "/srv/a").unwrap(),
        name: Label::parse(id).unwrap(),
        origin: ProjectOrigin::Manual,
        order: 0,
    };
    let projects = ProjectList::new(vec![mk("z"), mk("m")]).unwrap();
    let s = session(&host, OsFamily::Posix, &[Some("/srv/a/x")]);
    assert_eq!(place(&s, &projects, &nobody()), suggested("m"));
}

/// xorshift64*: a fixed seed keeps a failure reproducible without a crate.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::try_from(self.next() % n as u64).unwrap()
    }
}

fn random_path(rng: &mut Rng, max_depth: usize) -> Vec<&'static str> {
    // Short names that share prefixes, to make near misses (`a` and `ab`).
    const NAMES: [&str; 5] = ["a", "ab", "b", "a-v2", "c"];
    (0..rng.below(max_depth + 1))
        .map(|_| NAMES[rng.below(NAMES.len())])
        .collect()
}

fn join(segments: &[&str]) -> String {
    if segments.is_empty() {
        "/".to_owned()
    } else {
        segments.iter().fold(String::new(), |s, n| s + "/" + n)
    }
}

#[test]
fn property_the_result_is_the_deepest_root_or_unassigned() {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let host = saved("h1");
    let mut matched = 0;
    for round in 0..2000 {
        // A random project set: distinct folders, up to 12 roots.
        let mut roots: Vec<Vec<&str>> = Vec::new();
        for _ in 0..rng.below(13) {
            let p = random_path(&mut rng, 4);
            if !roots.contains(&p) {
                roots.push(p);
            }
        }
        let named: Vec<(String, String)> = roots
            .iter()
            .enumerate()
            .map(|(i, r)| (format!("p{i}"), join(r)))
            .collect();
        let pairs: Vec<(&str, &str)> = named
            .iter()
            .map(|(a, b)| (a.as_str(), b.as_str()))
            .collect();
        let projects = list(OsFamily::Posix, &host, &pairs);
        let dir = random_path(&mut rng, 6);
        let s = session(&host, OsFamily::Posix, &[Some(&join(&dir))]);

        // Oracle: segment-wise prefix test, longest wins. Roots are distinct,
        // so the longest is unique.
        let expected = roots
            .iter()
            .enumerate()
            .filter(|(_, r)| dir.starts_with(r))
            .max_by_key(|(_, r)| r.len())
            .map(|(i, _)| pid(&format!("p{i}")));
        match (place(&s, &projects, &nobody()), expected) {
            (
                Placement::Project {
                    id,
                    confirmed: false,
                },
                Some(want),
            ) => {
                assert_eq!(id, want, "round {round}: {dir:?} in {roots:?}");
                matched += 1;
            }
            (Placement::Unassigned { reason }, None) => {
                assert_eq!(
                    reason,
                    UnassignedReason::Outside { window: 0 },
                    "round {round}"
                );
            }
            (got, want) => panic!("round {round}: {dir:?} in {roots:?}: {got:?} vs {want:?}"),
        }
    }
    // The generator reaches both outcomes.
    assert!(matched > 300 && matched < 1900, "matched {matched}");
}

#[test]
fn placement_stays_fast_at_the_limits() {
    // 512 projects on a host and 50 windows (the issue's bound).
    let host = saved("h1");
    let named: Vec<(String, String)> = (0..512)
        .map(|i| {
            (
                format!("p{i}"),
                format!("/srv/team{}/proj{i}/deep/er", i % 7),
            )
        })
        .collect();
    let pairs: Vec<(&str, &str)> = named
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let projects = list(OsFamily::Posix, &host, &pairs);
    let dirs: Vec<String> = (0..50)
        .map(|i| format!("/srv/team0/proj{}/deep/er/x", i * 7))
        .collect();
    let refs: Vec<Option<&str>> = dirs.iter().map(|d| Some(d.as_str())).collect();
    let s = session(&host, OsFamily::Posix, &refs);
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Windows span 50 projects"
    );
}

#[test]
fn tilde_joins_home_with_one_separator_at_the_byte_limit() {
    // A 4 094-byte home and `/p` make the 4 096-byte absolute spelling.
    let home_text = format!("/{}", "h".repeat(4093));
    assert_eq!(home_text.len(), 4094);
    let home = HostPath::parse(OsFamily::Posix, &home_text).unwrap();
    let host = saved("h1");
    let project = format!("{home_text}/p");
    let projects = list(
        OsFamily::Posix,
        &host,
        &[("p", &project), ("h", &home_text)],
    );
    let mut s = session(&host, OsFamily::Posix, &[Some("~/p")]);
    s.home = Some(home);
    assert_eq!(place(&s, &projects, &nobody()), suggested("p"));
    s.windows = vec![window(0, Some(&project))];
    assert_eq!(place(&s, &projects, &nobody()), suggested("p"));
    s.windows = vec![window(0, Some("~"))];
    assert_eq!(place(&s, &projects, &nobody()), suggested("h"));
    // A home of `/` and a drive root join without doubling too.
    s.home = Some(HostPath::parse(OsFamily::Posix, "/").unwrap());
    s.windows = vec![window(0, Some("~/x"))];
    let root = list(OsFamily::Posix, &host, &[("x", "/x")]);
    assert_eq!(place(&s, &root, &nobody()), suggested("x"));
    let mut w = session(&host, OsFamily::Windows, &[Some("~/x")]);
    w.home = Some(HostPath::parse(OsFamily::Windows, r"C:\").unwrap());
    let root = list(OsFamily::Windows, &host, &[("x", r"C:\x")]);
    assert_eq!(place(&w, &root, &nobody()), suggested("x"));
}

#[test]
fn nested_roots_are_tried_deepest_first() {
    // 512 nested roots, 50 windows in the deepest: each window tries one
    // root, so the work is counted, not timed.
    let host = saved("h1");
    let paths: Vec<String> = (1..=512).map(|d| "/a".repeat(d)).collect();
    let named: Vec<String> = (0..512).map(|i| format!("p{i}")).collect();
    let pairs: Vec<(&str, &str)> = named
        .iter()
        .zip(&paths)
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let projects = list(OsFamily::Posix, &host, &pairs);
    let roots = by_depth(projects.on_host(&host).collect());
    assert_eq!(roots.len(), 512);
    assert!(
        roots
            .windows(2)
            .all(|w| w[0].path.depth() > w[1].path.depth())
    );
    let deep = format!("{}/x", "/a".repeat(512));
    let path = HostPath::parse(OsFamily::Posix, &deep).unwrap();
    let (hit, tried) = deepest(&roots, &path);
    assert_eq!((hit.unwrap().id.as_str(), tried), ("p511", 1));
    // A path in no root tries them all once, and is Outside.
    let (miss, tried) = deepest(&roots, &HostPath::parse(OsFamily::Posix, "/z").unwrap());
    assert_eq!((miss.is_none(), tried), (true, 512));

    let dirs: Vec<&str> = vec![deep.as_str(); 50];
    let refs: Vec<Option<&str>> = dirs.iter().map(|d| Some(*d)).collect();
    let s = session(&host, OsFamily::Posix, &refs);
    assert_eq!(place(&s, &projects, &nobody()), suggested("p511"));
}

#[test]
fn a_home_of_another_os_family_leaves_tilde_unassigned() {
    let host = saved("h1");
    let projects = list(OsFamily::Posix, &host, &[("a", "/srv/a")]);
    let mut s = session(&host, OsFamily::Windows, &[Some("~")]);
    s.home = Some(HostPath::parse(OsFamily::Posix, "/srv/a").unwrap());
    for dir in ["~", "~/x", r"~\x"] {
        s.windows = vec![window(0, Some(dir))];
        let p = place(&s, &projects, &nobody());
        assert_eq!(
            p,
            Placement::Unassigned {
                reason: UnassignedReason::HomeOtherOs { window: 0 }
            },
            "{dir}"
        );
    }
    assert_eq!(
        reason(&place(&s, &projects, &nobody())),
        "Window 0 starts in ~ and the home folder is written for another system"
    );
    // The other way round, and the matching families still resolve.
    let mut p = session(&host, OsFamily::Posix, &[Some("~"), Some("~/x")]);
    p.home = Some(HostPath::parse(OsFamily::Windows, r"C:\Users\a").unwrap());
    assert!(matches!(
        place(&p, &projects, &nobody()),
        Placement::Unassigned {
            reason: UnassignedReason::HomeOtherOs { .. }
        }
    ));
    p.home = Some(HostPath::parse(OsFamily::Posix, "/srv/a").unwrap());
    assert_eq!(place(&p, &projects, &nobody()), suggested("a"));
}
