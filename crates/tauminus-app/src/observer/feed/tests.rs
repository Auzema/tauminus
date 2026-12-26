// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use tauminus_domain::osc_status::{StatusChange, StatusState};
use tauminus_domain::{HostRef, SessionId, SessionKind, SessionMeta};

use super::{Feed, FeedQueues, Lifecycle, MAX_SUBMITS, Observed, PaneFeed, Paste};
use crate::observer::engine::Evidence;
use crate::observer::{DetectorClaim, ObservationHub, Observations, ObserverMode};
use crate::ports::{ObserverCapability, ProbeRoot, UnsupportedReason};

const ROOT: ProbeRoot = ProbeRoot::new(7);

fn hub(mode: ObserverMode) -> Arc<ObservationHub> {
    let hub = Arc::new(ObservationHub::new(mode));
    hub.register_backend(HostRef::Local, ObserverCapability::Supported);
    hub
}

fn passive(capacity: usize) -> (Arc<ObservationHub>, Feed, FeedQueues) {
    let hub = hub(ObserverMode::Passive);
    let (feed, queues) = Feed::with_capacity(Arc::clone(&hub), capacity);
    (hub, feed, queues)
}

fn session(raw: u64) -> SessionId {
    SessionId::new(raw.into())
}

/// A pane the observer owns, its tracking taken off the queue.
fn pane(feed: &Feed, queues: &mut FeedQueues, raw: u64) -> Arc<PaneFeed> {
    let pane = feed
        .attach(session(raw), &SessionMeta::local(), Some(ROOT))
        .expect("the observer owns a local pane with a root");
    assert!(matches!(
        queues.lifecycle.try_recv(),
        Ok(Lifecycle::Track { session: s, root: ROOT, .. }) if s == session(raw)
    ));
    pane
}

/// The evidence queued so far, without times; a resync as `None` with
/// its interactive state.
fn drain(queues: &mut FeedQueues) -> Vec<Result<Evidence, bool>> {
    let mut out = Vec::new();
    while let Ok(item) = queues.evidence.try_recv() {
        out.push(match item {
            Observed::Evidence { evidence, .. } => Ok(evidence),
            Observed::Resync { interactive, .. } => Err(interactive),
            Observed::Status { .. } => continue,
        });
    }
    out
}

const FRESH: Evidence = Evidence::ModeEdge { fresh: true };
const INHERITED: Evidence = Evidence::ModeEdge { fresh: false };

#[test]
fn claims_only_a_local_pane_with_a_root() {
    let (hub, feed, mut queues) = passive(8);
    // Managed, with no root (a WSL shell), and another transport.
    let managed = SessionMeta {
        agent: true,
        ..SessionMeta::local()
    };
    assert!(feed.attach(session(1), &managed, Some(ROOT)).is_none());
    assert_eq!(hub.detector(session(1)), Some(DetectorClaim::Managed));
    assert!(
        feed.attach(session(2), &SessionMeta::local(), None)
            .is_none()
    );
    assert_eq!(
        hub.detector(session(2)),
        Some(DetectorClaim::Legacy(UnsupportedReason::Remote))
    );
    assert!(
        feed.attach(session(3), &SessionMeta::of(SessionKind::Ssh), Some(ROOT))
            .is_none()
    );
    assert_eq!(hub.detector(session(3)), None, "not claimed");
    assert!(queues.lifecycle.try_recv().is_err(), "nothing to track");

    pane(&feed, &mut queues, 4);
    assert!(matches!(
        hub.detector(session(4)),
        Some(DetectorClaim::Observer { .. })
    ));

    // Every local session's end goes to the observer, which releases its
    // claim whatever it was; another transport's has none.
    for raw in 1..=4 {
        feed.ended(session(raw), SessionKind::Local);
    }
    feed.ended(session(3), SessionKind::Ssh);
    let mut ended = Vec::new();
    while let Ok(item) = queues.lifecycle.try_recv() {
        ended.push(item);
    }
    assert_eq!(
        ended,
        (1..=4)
            .map(|raw| Lifecycle::Ended {
                session: session(raw)
            })
            .collect::<Vec<_>>()
    );
}

#[test]
fn with_the_switch_off_no_pane_is_fed() {
    let hub = hub(ObserverMode::Legacy);
    let (feed, mut queues) = Feed::new(Arc::clone(&hub));
    assert!(
        feed.attach(session(1), &SessionMeta::local(), Some(ROOT))
            .is_none()
    );
    assert!(queues.lifecycle.try_recv().is_err());
}

#[test]
fn reads_a_command_and_its_modes_in_output_order() {
    let (_hub, feed, mut queues) = passive(64);
    let pane = pane(&feed, &mut queues, 1);
    // The shell's line editor turns bracketed paste on before any command.
    pane.output(b"\x1b]133;A\x07$ \x1b[?2004h");
    assert_eq!(drain(&mut queues), [Ok(INHERITED)]);
    pane.submitted_lines(1);
    // The line editor lets go, the command starts and its program turns
    // its modes on; one chunk, in order, each kind once.
    pane.output(b"\x1b[?2004l\r\n\x1b]133;C\x07\x1b[?1049h\x1b[?2004h\x1b[>1u");
    assert_eq!(
        drain(&mut queues),
        [Ok(Evidence::Submit), Ok(Evidence::CommandStart), Ok(FRESH)]
    );
    // Turning a mode on that is on is no edge.
    pane.output(b"\x1b[?1049h");
    assert_eq!(drain(&mut queues), []);
    // It ends: `D` and the `A` after it are one return, and the editor's
    // switch at the prompt is inherited.
    pane.output(b"\x1b[?1049l\x1b[?2004l\x1b[<u\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b[?2004h");
    assert_eq!(
        drain(&mut queues),
        [Ok(Evidence::PromptReturn), Ok(INHERITED)]
    );
    // A continuation prompt is no return.
    pane.submitted_lines(1);
    pane.output(b"\x1b]133;A;k=s\x07> ");
    assert_eq!(drain(&mut queues), [Ok(Evidence::Submit)]);
}

/// One return is one event in a shell that sends `D` and `A` but never
/// `C`, even when they come in two chunks: the `D` is not dropped there.
/// A line typed ahead then runs with nothing to take the pane off the
/// prompt, so its own return is not sent (`Evidence::PromptReturn`). With
/// `C`, each typed-ahead command's return is.
#[test]
fn a_return_is_one_event_and_without_c_a_typed_ahead_return_is_not_sent() {
    let (_hub, feed, mut queues) = passive(64);
    let without_c = pane(&feed, &mut queues, 1);
    without_c.output(b"\x1b]133;A\x07$ ");
    // A second line typed ahead while the first runs.
    without_c.submitted_lines(1);
    without_c.submitted_lines(1);
    without_c.output(b"\x1b]133;D;0\x07");
    without_c.output(b"\x1b]133;A\x07$ ");
    assert_eq!(
        drain(&mut queues),
        [
            Ok(Evidence::Submit),
            Ok(Evidence::Submit),
            Ok(Evidence::PromptReturn)
        ]
    );
    // The line typed ahead returns.
    without_c.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
    assert_eq!(drain(&mut queues), []);

    let with_c = pane(&feed, &mut queues, 2);
    with_c.output(b"\x1b]133;A\x07$ ");
    with_c.submitted_lines(1);
    with_c.submitted_lines(1);
    for _ in 0..2 {
        with_c.output(b"\x1b]133;C\x07");
        with_c.output(b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");
    }
    assert_eq!(
        drain(&mut queues),
        [
            Ok(Evidence::Submit),
            Ok(Evidence::Submit),
            Ok(Evidence::CommandStart),
            Ok(Evidence::PromptReturn),
            Ok(Evidence::CommandStart),
            Ok(Evidence::PromptReturn)
        ]
    );
}

#[test]
fn a_mark_split_across_chunks_is_read_once() {
    let (_hub, feed, mut queues) = passive(64);
    let pane = pane(&feed, &mut queues, 1);
    pane.submitted_lines(1);
    for chunk in [&b"\x1b]13"[..], b"3;C\x07\x1b[?10", b"49h"] {
        pane.output(chunk);
    }
    assert_eq!(
        drain(&mut queues),
        [Ok(Evidence::Submit), Ok(Evidence::CommandStart), Ok(FRESH)]
    );
}

#[test]
fn a_shell_without_marks_makes_every_switch_after_a_submit_fresh() {
    let (_hub, feed, mut queues) = passive(64);
    let pane = pane(&feed, &mut queues, 1);
    pane.output(b"PS> \x1b[?2004h");
    pane.submitted_lines(1);
    pane.output(b"\x1b[?2004l\x1b[?2004h");
    assert_eq!(
        drain(&mut queues),
        [Ok(INHERITED), Ok(Evidence::Submit), Ok(FRESH)]
    );
}

#[test]
fn a_full_queue_drops_the_evidence_and_resyncs() {
    let (_hub, feed, mut queues) = passive(2);
    let pane = pane(&feed, &mut queues, 1);
    pane.submitted_lines(1);
    pane.output(b"\x1b]133;C\x07\x1b[?1049h");
    // The edge did not fit; nor does anything after it.
    pane.output(b"\x1b]133;D\x07");
    assert_eq!(
        drain(&mut queues),
        [Ok(Evidence::Submit), Ok(Evidence::CommandStart)]
    );
    // With room again, a resync goes first. The command it lost the edge
    // of has ended, so nothing interactive runs.
    pane.submitted_lines(1);
    assert_eq!(drain(&mut queues), [Err(false), Ok(Evidence::Submit)]);

    // A resync stands for a mode edge that was waiting for room.
    pane.output(b"\x1b]133;C\x07\x1b[?2004h");
    pane.output(b"\x1b[?1049h");
    assert_eq!(drain(&mut queues), [Ok(Evidence::CommandStart), Ok(FRESH)]);
    pane.output(b"\x1b[>1u");
    assert_eq!(drain(&mut queues), [Err(true)]);
}

#[test]
fn a_gone_observer_costs_the_session_nothing() {
    let (_hub, feed, mut queues) = passive(1);
    let pane = pane(&feed, &mut queues, 1);
    drop(queues);
    pane.submitted_lines(1);
    pane.output(b"\x1b]133;C\x07\x1b[?1049h");
    feed.ended(session(1), SessionKind::Local);
}

#[test]
fn a_line_end_submits() {
    let submits = |bytes: &[u8]| Paste::default().submits(bytes);
    assert_eq!(submits(b"claude\r"), 1);
    assert_eq!(submits(b"a\nb"), 1);
    // Each line once, a CRLF once.
    assert_eq!(submits(b"sleep 1\nsleep 1\nclaude\n"), 3);
    assert_eq!(submits(b"one\r\ntwo\r\n"), 2);
    assert_eq!(submits(b"\r\r"), 2);
    assert_eq!(submits(b"\x1b[200~one\rtwo\x1b[201~"), 0);
    assert_eq!(submits(b"\x1b[200~one\ntwo"), 0);
    assert_eq!(submits(b"\x1b[200~one\rtwo\x1b[201~\r"), 1);
    assert_eq!(submits(b"ls\r\x1b[200~one\x1b[201~"), 1);
    assert_eq!(submits(b"\x1b[200~a\n\x1b[201~\x1b[200~b\r\x1b[201~"), 0);
    assert_eq!(submits(b"claude"), 0);
    assert_eq!(submits(b"\x1b[13u"), 0);
    assert_eq!(submits(b""), 0);
    // A CR in one write and its LF in the next end one line.
    let mut paste = Paste::default();
    assert_eq!(paste.submits(b"ls\r"), 1);
    assert_eq!(paste.submits(b"\n"), 0);
    assert_eq!(paste.submits(b"\n"), 1);
}

/// A large paste reaches the PTY in several writes, and its brackets may
/// be cut anywhere: only the Enter after it submits.
#[test]
fn a_paste_over_several_writes_submits_only_after_it() {
    let bytes: &[u8] = b"\x1b[200~one\ntwo\rthree\n\x1b[201~\r";
    for cut in 0..=bytes.len() {
        for second in cut..=bytes.len() {
            let mut paste = Paste::default();
            let parts = [&bytes[..cut], &bytes[cut..second], &bytes[second..]];
            let submitted: Vec<bool> = parts.iter().map(|part| paste.submits(part) > 0).collect();
            let last = parts.iter().rposition(|part| !part.is_empty());
            for (at, submitted) in submitted.iter().enumerate() {
                assert_eq!(
                    *submitted,
                    Some(at) == last,
                    "cuts {cut} and {second}, part {at}"
                );
            }
        }
    }
}

#[test]
fn a_resync_never_counts_the_shells_own_modes() {
    let (_hub, feed, mut queues) = passive(2);
    let pane = pane(&feed, &mut queues, 1);
    pane.output(b"\x1b]133;A\x07$ \x1b[?2004h");
    pane.submitted_lines(1);
    // Full: a command runs and the prompt comes back, all lost.
    pane.output(b"\x1b[?2004l\r\n\x1b]133;C\x07hi\r\n\x1b]133;D;0\x07\x1b]133;A\x07$ \x1b[?2004h");
    assert_eq!(drain(&mut queues), [Ok(INHERITED), Ok(Evidence::Submit)]);
    // Only the line editor's bracketed paste is on: not interactive.
    pane.submitted_lines(1);
    assert_eq!(drain(&mut queues), [Err(false), Ok(Evidence::Submit)]);
}

#[test]
fn a_mode_one_command_left_on_is_fresh_for_the_next() {
    let (_hub, feed, mut queues) = passive(64);
    let pane = pane(&feed, &mut queues, 1);
    pane.submitted_lines(1);
    pane.output(b"\x1b]133;C\x07\x1b[?2004h");
    // Killed hard: bracketed paste stays on through the prompt.
    pane.output(b"\x1b]133;D;137\x07\x1b]133;A\x07$ ");
    assert_eq!(
        drain(&mut queues),
        [
            Ok(Evidence::Submit),
            Ok(Evidence::CommandStart),
            Ok(FRESH),
            Ok(Evidence::PromptReturn)
        ]
    );
    pane.submitted_lines(1);
    pane.output(b"\x1b]133;C\x07\x1b[?2004h");
    // A TUI that switches it on again as it redraws gives no more.
    pane.output(b"\x1b[?2004h\x1b[?2004h");
    assert_eq!(
        drain(&mut queues),
        [Ok(Evidence::Submit), Ok(Evidence::CommandStart), Ok(FRESH)]
    );
}

/// Real CLIs, recorded on Windows from the PowerShell prompt they were
/// typed at: the prompt gives no evidence, and each CLI turns a mode on
/// after the line that started it.
#[test]
fn recorded_clis_show_fresh_mode_edges() {
    for (name, bytes) in [
        (
            "claude-code",
            &include_bytes!(
                "../../../../tauminus-agents/tests/fixtures/claude-code/prompts-2.1.355-windows.bin"
            )[..],
        ),
        (
            "codex",
            include_bytes!(
                "../../../../tauminus-agents/tests/fixtures/codex/prompts-0.180.0-windows.bin"
            ),
        ),
    ] {
        let (_hub, feed, mut queues) = passive(4096);
        let pane = pane(&feed, &mut queues, 1);
        // The prompt and the echoed line, up to its end.
        let line = bytes
            .windows(2)
            .position(|pair| pair == b"\r\n")
            .expect("the typed line")
            + 2;
        pane.output(&bytes[..line]);
        assert_eq!(drain(&mut queues), [], "{name}: the prompt");
        pane.submitted_lines(1);
        for chunk in bytes[line..].chunks(4096) {
            pane.output(chunk);
        }
        let found = drain(&mut queues);
        assert_eq!(found[0], Ok(Evidence::Submit), "{name}");
        assert!(found.contains(&Ok(FRESH)), "{name}: {found:?}");
        assert!(!found.contains(&Ok(INHERITED)), "{name}: {found:?}");
        assert!(!found.iter().any(Result::is_err), "{name}: no resync");
    }
}

/// The reports go into the session's records, without their text, and one
/// notice says that a change waits. A query is told to the session, and it,
/// a bell and a notification are no report.
#[test]
fn reports_wait_in_the_records_without_their_text_and_a_query_is_told() {
    let bytes: &[u8] = b"\x1b]7501;?\x07\
        \x1b]7501;state=working:app=codex:id=worker.1\x1b\\\
        \x1b]9;Approve?\x07\x07\
        \x1b]7501;state=blocked:kind=question:app=codex:title=SGk=:msg=Q2FuIEkgcnVuIGxzPw\x1b\\";
    // Whole and a byte at a time.
    for chunk in [bytes.len(), 1] {
        let (_hub, feed, mut queues) = passive(64);
        let pane = pane(&feed, &mut queues, 1);
        let asked = bytes.chunks(chunk).filter(|part| pane.output(part)).count();
        assert_eq!(asked, 1, "{chunk}-byte chunks");
        let mut notices = 0;
        while let Ok(item) = queues.evidence.try_recv() {
            notices += usize::from(matches!(item, Observed::Status { .. }));
        }
        assert_eq!(notices, 1, "{chunk}-byte chunks");
        let changes = pane.status().records().drain();
        let [StatusChange::Report { report, .. }] = changes.as_slice() else {
            panic!("{changes:?}");
        };
        assert_eq!(
            report.state,
            StatusState::Blocked(Some(tauminus_domain::agent_status::InputKind::Question))
        );
        assert_eq!(report.app.as_deref(), Some("codex"));
        assert_eq!(report.question, None, "no text is kept");
    }
}
/// A notice with no room is held and sent at the next output with room.
/// The records keep the changes, so it owes no resync.
#[test]
fn a_report_with_no_room_waits_without_a_resync() {
    let (_hub, feed, mut queues) = passive(1);
    let pane = pane(&feed, &mut queues, 1);
    pane.submitted_lines(1);
    // Full with the submit.
    pane.output(b"\x1b]7501;state=working:app=codex\x1b\\");
    pane.output(b"\x1b]7501;state=blocked:app=codex\x1b\\");
    assert!(matches!(
        queues.evidence.try_recv(),
        Ok(Observed::Evidence {
            evidence: Evidence::Submit,
            ..
        })
    ));
    assert!(queues.evidence.try_recv().is_err());
    // Room again: the notice goes with the next output, alone.
    pane.output(b"text");
    assert!(matches!(
        queues.evidence.try_recv(),
        Ok(Observed::Status { .. })
    ));
    assert!(queues.evidence.try_recv().is_err(), "no resync");
    assert_eq!(pane.status().records().drain().len(), 2);
}

/// A return to the prompt ends the reports of the command that ran, in
/// output order: one after it stays.
#[test]
fn a_return_to_the_prompt_ends_the_reports_before_it() {
    let (_hub, feed, mut queues) = passive(64);
    for (mark, submitted) in [("D;0", true), ("A", true), ("D;0", false)] {
        let pane = pane(&feed, &mut queues, 1);
        if submitted {
            pane.submitted_lines(1);
        }
        pane.output(b"\x1b]7501;state=blocked:app=codex\x07");
        pane.output(format!("\x1b]133;{mark}\x07").as_bytes());
        assert_eq!(pane.status().records().effective(), None, "{mark}");
        assert!(pane.status().records().drain().is_empty(), "{mark}");
        let after = format!("\x1b]133;{mark}\x07\x1b]7501;state=working:app=codex\x07");
        pane.output(after.as_bytes());
        assert_eq!(
            pane.status().records().effective(),
            Some(StatusState::Working)
        );
    }
}
/// Marks, switches and reports in one chunk come out in the same order
/// however the chunk is split.
#[test]
fn one_chunk_of_every_kind_reads_the_same_split_anywhere() {
    let bytes: &[u8] = b"\x1b]133;C\x1b\\\x1b[?1049h\x1b]133;D;0\x07\x1b]133;A\x07\
        \x1b]7501;state=working:app=codex\x07";
    let read = |cuts: &[usize]| {
        let (_hub, feed, mut queues) = passive(64);
        let pane = pane(&feed, &mut queues, 1);
        pane.submitted_lines(1);
        let mut from = 0;
        for &cut in cuts.iter().chain([bytes.len()].iter()) {
            pane.output(&bytes[from..cut]);
            from = cut;
        }
        let mut out = Vec::new();
        while let Ok(item) = queues.evidence.try_recv() {
            out.push(match item {
                Observed::Evidence { evidence, .. } => format!("{evidence:?}"),
                Observed::Resync { interactive, .. } => format!("resync {interactive}"),
                Observed::Status { .. } => "status".to_owned(),
            });
        }
        out
    };
    let whole = read(&[]);
    assert_eq!(whole.len(), 5, "{whole:?}");
    for cut in 1..bytes.len() {
        assert_eq!(read(&[cut]), whole, "cut at {cut}");
    }
}

/// A write of several lines submits each, up to the cap, so lines typed
/// ahead are counted and a long paste without brackets fills no queue.
#[test]
fn a_write_of_several_lines_submits_each_up_to_the_cap() {
    let (_hub, feed, mut queues) = passive(64);
    let pane = pane(&feed, &mut queues, 1);
    pane.submitted_lines(3);
    assert_eq!(
        drain(&mut queues),
        [
            Ok(Evidence::Submit),
            Ok(Evidence::Submit),
            Ok(Evidence::Submit)
        ]
    );
    pane.submitted_lines(1000);
    assert_eq!(drain(&mut queues).len(), MAX_SUBMITS);
}

/// What a holder painted may be all a pane ever says: its notice goes when
/// the queue has room, with no more output.
#[tokio::test]
async fn a_repaint_notice_with_no_room_goes_when_there_is_room() {
    let (_hub, feed, mut queues) = passive(1);
    let pane = pane(&feed, &mut queues, 1);
    pane.submitted_lines(1);
    // Full with the submit.
    pane.reported();
    assert!(matches!(
        queues.evidence.recv().await,
        Some(Observed::Evidence { .. })
    ));
    let next = tokio::time::timeout(std::time::Duration::from_secs(5), queues.evidence.recv());
    assert!(matches!(next.await, Ok(Some(Observed::Status { .. }))));
}
