// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Small generated tmux topologies, rendered through the three listings in
//! the real format, read back. A window can be linked into several sessions
//! and at several indices of one, and a pane is listed once per membership of
//! its window. The scan must return exactly the topology, whatever the order
//! of the lines inside a listing.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use tauminus_app::inventory::{SessionRecord, SessionScanner};
use tauminus_app::ports::ExecOutput;
use tauminus_domain::{HostId, HostRef, OsFamily};
use tauminus_runtime::TmuxScanner;

/// A deterministic source of numbers; no crate is needed for a test.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, below: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from((self.0 >> 33) % u64::try_from(below).unwrap()).unwrap()
    }

    fn shuffle<T>(&mut self, list: &mut [T]) {
        for i in (1..list.len()).rev() {
            list.swap(i, self.next(i + 1));
        }
    }
}

/// A window of the server: its panes, and every (session, index) it is in.
struct Window {
    id: usize,
    panes: Vec<usize>,
    memberships: Vec<(usize, u32)>,
}

struct Topology {
    sessions: Vec<usize>,
    windows: Vec<Window>,
}

/// 1 to 3 sessions, 1 to 3 windows, each window in 1 to 3 memberships (a
/// session at most at 2 indices of its own), 1 to 3 panes per window with
/// ids unique on the server.
fn generate(rng: &mut Lcg) -> Topology {
    let sessions: Vec<usize> = (0..=rng.next(3)).collect();
    let mut taken: Vec<(usize, u32)> = Vec::new();
    let mut next_pane = 0;
    let mut windows = Vec::new();
    for id in 0..=rng.next(3) {
        let panes: Vec<usize> = (0..=rng.next(3))
            .map(|_| {
                next_pane += 1;
                next_pane - 1
            })
            .collect();
        let mut memberships = Vec::new();
        for _ in 0..=rng.next(3) {
            let session = sessions[rng.next(sessions.len())];
            let index = u32::try_from(rng.next(4)).unwrap();
            if !taken.contains(&(session, index)) {
                taken.push((session, index));
                memberships.push((session, index));
            }
        }
        if !memberships.is_empty() {
            windows.push(Window {
                id,
                panes,
                memberships,
            });
        }
    }
    Topology { sessions, windows }
}

/// A session needs a window, since tmux ends a session with none.
fn viable(t: &Topology) -> bool {
    t.sessions.iter().all(|s| {
        t.windows
            .iter()
            .any(|w| w.memberships.iter().any(|m| m.0 == *s))
    })
}

/// The listing lines of each section, in the order tmux writes them.
fn render(t: &Topology) -> [Vec<String>; 3] {
    let mut sessions = Vec::new();
    for s in &t.sessions {
        let count: usize = t
            .windows
            .iter()
            .map(|w| w.memberships.iter().filter(|m| m.0 == *s).count())
            .sum();
        sessions.push(format!("S 10 20 ${s} {} {count} 0 session {s}", 100 + s));
        sessions.push(format!("D ${s} /session/{s}"));
    }
    let (mut windows, mut panes) = (Vec::new(), Vec::new());
    for w in &t.windows {
        for (s, index) in &w.memberships {
            windows.push(format!(
                "W ${s} @{} {index} {} win{}",
                w.id,
                w.panes.len(),
                w.id
            ));
            for (pane_index, p) in w.panes.iter().enumerate() {
                panes.push(format!(
                    "P ${s} @{} {index} {pane_index} %{p} {} 0 /w{}/p{p}/cur",
                    w.id,
                    1000 + p,
                    w.id
                ));
                panes.push(format!("Q %{p} /w{}/p{p}", w.id));
            }
        }
    }
    [sessions, windows, panes]
}

fn output(sections: &[Vec<String>; 3]) -> ExecOutput {
    let mut text = String::from("#version\ttmux 3.4\n");
    for (i, section) in sections.iter().enumerate() {
        if i > 0 {
            writeln!(text, "={}=", if i == 1 { 'W' } else { 'P' }).unwrap();
        }
        for line in section {
            writeln!(text, "{line}").unwrap();
        }
    }
    text.push_str("#end\t0\tok\n");
    ExecOutput {
        post_pin_error: None,
        code: Some(0),
        stdout: text.into_bytes(),
        stderr: Vec::new(),
        stopped_at_cap: false,
        truncated: false,
    }
}

fn read(output: &ExecOutput) -> Vec<SessionRecord> {
    let host = HostRef::Saved(HostId::parse("web").unwrap());
    let facts = TmuxScanner
        .parse(&host, OsFamily::Posix, output)
        .unwrap_or_else(|e| panic!("{e:?}\n{}", String::from_utf8_lossy(&output.stdout)));
    assert_eq!(facts.skipped, 0, "a legal topology skips nothing");
    facts.sessions
}

/// What one session must hold: window index to (name, start, current, panes
/// as (pane id, pane index, start, current)).
type Expected = BTreeMap<u32, (String, String, String, Vec<(String, String, String)>)>;

fn expected(t: &Topology, session: usize) -> Expected {
    let mut map = Expected::new();
    for w in &t.windows {
        for (s, index) in &w.memberships {
            if *s != session {
                continue;
            }
            let panes = w
                .panes
                .iter()
                .map(|p| {
                    (
                        format!("%{p}"),
                        format!("/w{}/p{p}", w.id),
                        format!("/w{}/p{p}/cur", w.id),
                    )
                })
                .collect::<Vec<_>>();
            let first = &panes[0];
            map.insert(
                *index,
                (
                    format!("win{}", w.id),
                    first.1.clone(),
                    first.2.clone(),
                    panes,
                ),
            );
        }
    }
    map
}

fn actual(record: &SessionRecord) -> Expected {
    let mut map = Expected::new();
    for w in &record.session.windows {
        let panes = record
            .panes
            .iter()
            .filter(|p| p.window == w.index)
            .map(|p| {
                (
                    p.id.clone(),
                    p.start_dir.clone().unwrap(),
                    p.current_dir.clone().unwrap(),
                )
            })
            .collect();
        let entry = (
            w.name.clone(),
            w.start_dir.clone().unwrap(),
            w.current_dir.clone().unwrap(),
            panes,
        );
        assert!(map.insert(w.index, entry).is_none(), "a membership twice");
    }
    map
}

fn check(t: &Topology, sections: &[Vec<String>; 3]) -> Vec<SessionRecord> {
    let records = read(&output(sections));
    assert_eq!(records.len(), t.sessions.len());
    for (record, session) in records.iter().zip(&t.sessions) {
        assert_eq!(
            record.session.key.runtime_id.as_str(),
            format!("${session}")
        );
        assert_eq!(actual(record), expected(t, *session), "session ${session}");
        // Every pane of a window is listed under every membership, and a
        // pane under one membership appears there once.
        let mut seen = std::collections::HashSet::new();
        assert!(
            record
                .panes
                .iter()
                .all(|p| seen.insert((p.window, p.id.clone())))
        );
    }
    records
}

#[test]
fn every_generated_topology_reads_back_exactly_in_any_line_order() {
    let mut rng = Lcg(138);
    let (mut checked, mut linked_sessions, mut linked_indices) = (0, 0, 0);
    while checked < 4000 {
        let t = generate(&mut rng);
        if !viable(&t) {
            continue;
        }
        checked += 1;
        linked_sessions += usize::from(t.windows.iter().any(|w| {
            w.memberships
                .iter()
                .map(|m| m.0)
                .collect::<std::collections::HashSet<_>>()
                .len()
                > 1
        }));
        linked_indices += usize::from(t.windows.iter().any(|w| {
            w.memberships
                .iter()
                .filter(|m| m.0 == w.memberships[0].0)
                .count()
                > 1
        }));
        let sections = render(&t);
        let baseline = check(&t, &sections);
        for _ in 0..3 {
            let mut shuffled = sections.clone();
            for section in &mut shuffled {
                rng.shuffle(section);
            }
            assert_eq!(
                check(&t, &shuffled),
                baseline,
                "line order changed the result"
            );
        }
    }
    // The generator does make both kinds of link.
    assert!(
        linked_sessions > 100 && linked_indices > 100,
        "{linked_sessions} {linked_indices}"
    );
}
