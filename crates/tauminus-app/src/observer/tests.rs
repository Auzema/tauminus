// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tauminus_domain::agent_status::{Activity, InputKind, Source, TurnResult};
use tauminus_domain::osc_status::{OscScanner, OscSignal, StatusReport, StatusState};
use tauminus_domain::{HostId, HostRef, SessionId};

use super::fake::{
    FakeConsumer, FakeProbe, FakeProducer, SCENARIO_PIDS, identity, in_pane, local, scenarios,
    status,
};
use super::*;
use crate::ports::{
    Candidate, CliId, ConnectionInstance, ExitWatchError, ForegroundProbe, ForegroundRead,
    ObserverCapability, PaneBinding, ProbeRoot, ReadFailure, RunGeneration, StablePane,
    Unavailable, UnsupportedReason,
};

fn sid(n: u64) -> SessionId {
    SessionId::new(n.into())
}

fn drain(stream: &mut ObservationStream) -> Vec<StreamItem> {
    std::iter::from_fn(|| stream.try_next()).collect()
}

fn changes(stream: &mut ObservationStream) -> Vec<ObservationChange> {
    drain(stream)
        .into_iter()
        .map(|item| match item {
            StreamItem::Change(change) => change,
            StreamItem::Gap => panic!("unexpected gap"),
        })
        .collect()
}

fn remote() -> HostRef {
    HostRef::Saved(HostId::parse("0190a8c4-1d2e-7f00-8000-000000000001").unwrap())
}

/// An SSH session on a saved host: its adapter mints no probe root.
fn ssh(session: u64) -> PaneAttach {
    PaneAttach {
        binding: PaneBinding {
            host: remote(),
            instance: ConnectionInstance::new(9),
            session: sid(session),
            pane: Some(StablePane::new(4)),
        },
        root: None,
        managed: false,
    }
}

/// A local session launched as a managed agent.
fn managed(session: u64) -> PaneAttach {
    PaneAttach {
        managed: true,
        ..local(session)
    }
}

#[test]
fn cli_ids_have_a_fixed_shape() {
    for good in ["claude-code", "codex", "gemini-cli", "omp", "a1", "x"] {
        assert_eq!(
            CliId::new(good).map(|id| id.as_str().to_owned()),
            Some(good.into())
        );
    }
    let long = "a".repeat(CliId::MAX_LEN + 1);
    for bad in [
        "",
        "Claude",
        "-codex",
        "codex-",
        "co--dex",
        "1codex",
        "/usr/bin/codex",
        "C:\\codex.exe",
        "codex --yolo",
        "KEY=value",
        "codex.exe",
        long.as_str(),
    ] {
        assert_eq!(CliId::new(bad), None, "{bad:?}");
    }
}

/// An adapter builds a `CliId` from the catalog id of the product it verified, so every
/// catalog id must have the stricter `CliId` shape.
#[test]
fn every_catalog_id_is_a_cli_id() {
    use tauminus_domain::agent_product::AgentProduct;
    for product in AgentProduct::ALL {
        assert_eq!(
            CliId::new(product.id()).map(|id| id.as_str().to_owned()),
            Some(product.id().to_owned()),
            "{product:?}"
        );
    }
}

#[test]
fn a_process_identity_never_shows_its_numbers() {
    let process = ProcessIdentity::new(48_213, 133_000_000_123);
    assert_eq!(format!("{process:?}"), "ProcessIdentity(..)");
    assert_eq!(
        (process.pid(), process.started()),
        (48_213, 133_000_000_123)
    );
    let read = ForegroundRead::Candidate(Candidate {
        cli: CliId::new("codex").unwrap(),
        process,
    });
    let shown = format!("{read:?}");
    assert!(
        !shown.contains("48213") && !shown.contains("133000000123"),
        "{shown}"
    );
}

#[test]
fn the_switch_off_gives_every_pane_to_the_legacy_path() {
    let hub = ObservationHub::new(ObserverMode::Legacy);
    assert!(hub.register_backend(HostRef::Local, ObserverCapability::Supported));
    assert_eq!(
        hub.capability(&HostRef::Local),
        ObserverCapability::Unsupported(UnsupportedReason::Disabled)
    );
    hub.batch(|b| b.mark_managed(sid(2)));
    for session in [1, 2] {
        assert_eq!(
            hub.claim(local(session)),
            DetectorClaim::Legacy(UnsupportedReason::Disabled)
        );
    }
    let result =
        hub.batch(|b| b.report(sid(1), RunGeneration::new(1), identity(7), status("codex")));
    assert_eq!(result, Err(Rejected::UnknownSession));
    for session in [1, 99] {
        assert_eq!(
            hub.detector(sid(session)),
            Some(DetectorClaim::Legacy(UnsupportedReason::Disabled)),
            "attached or not, every session is the legacy path's"
        );
    }
    assert_eq!(hub.snapshot().rows, []);
    assert_eq!(hub.snapshot().watermark, 0);
    assert_eq!(hub.sizes(), [0; 6], "nothing is kept with the switch off");
}

#[test]
fn an_unsupported_backend_says_why_and_never_holds_a_row() {
    let hub = ObservationHub::new(ObserverMode::Passive);
    assert_eq!(
        hub.capability(&HostRef::Local),
        ObserverCapability::Unsupported(UnsupportedReason::Platform)
    );
    assert_eq!(
        hub.capability(&remote()),
        ObserverCapability::Unsupported(UnsupportedReason::Remote)
    );
    assert_eq!(
        hub.claim(ssh(3)),
        DetectorClaim::Legacy(UnsupportedReason::Remote)
    );
    assert_eq!(
        hub.claim(local(1)),
        DetectorClaim::Legacy(UnsupportedReason::Platform)
    );
    let result =
        hub.batch(|b| b.report(sid(3), RunGeneration::new(1), identity(7), status("codex")));
    assert_eq!(result, Err(Rejected::UnknownSession));
    assert_eq!(hub.snapshot().rows, []);

    // A backend registered later takes no pane that the legacy path holds.
    assert!(hub.register_backend(HostRef::Local, ObserverCapability::Supported));
    assert_eq!(
        hub.claim(local(1)),
        DetectorClaim::Legacy(UnsupportedReason::Platform)
    );
    assert!(matches!(
        hub.claim(local(2)),
        DetectorClaim::Observer { .. }
    ));
    // A capability is constant for the probe's life.
    assert!(!hub.register_backend(
        HostRef::Local,
        ObserverCapability::Unsupported(UnsupportedReason::Platform)
    ));
    assert_eq!(
        hub.capability(&HostRef::Local),
        ObserverCapability::Supported
    );
    hub.release(sid(1));
    assert_eq!(hub.detector(sid(1)), None);
}

#[test]
fn only_the_switch_reports_disabled() {
    let hub = ObservationHub::new(ObserverMode::Passive);
    assert!(!hub.register_backend(
        HostRef::Local,
        ObserverCapability::Unsupported(UnsupportedReason::Disabled)
    ));
    assert_eq!(
        hub.capability(&HostRef::Local),
        ObserverCapability::Unsupported(UnsupportedReason::Platform)
    );
}

#[test]
fn a_stream_without_a_probe_root_stays_on_the_legacy_path() {
    // A WSL shell, a serial line or SSH behind a local PTY: the host is
    // supported, but the stream's adapter minted no root.
    let p = FakeProducer::new();
    let wsl = PaneAttach {
        root: None,
        ..local(1)
    };
    assert_eq!(
        p.hub.claim(wsl),
        DetectorClaim::Legacy(UnsupportedReason::Remote)
    );
    assert_eq!(
        p.found(1, RunGeneration::new(1), "codex", 10),
        Err(Rejected::UnknownSession)
    );
    assert_eq!(p.hub.snapshot().rows, []);
}

#[test]
fn a_managed_launch_is_claimed_managed_before_any_read() {
    let p = FakeProducer::new();
    let mut stream = p.hub.subscribe();
    assert_eq!(p.hub.claim(managed(1)), DetectorClaim::Managed);
    assert_eq!(p.hub.detector(sid(1)), Some(DetectorClaim::Managed));
    assert_eq!(
        p.found(1, RunGeneration::new(1), "claude-code", 10),
        Err(Rejected::Managed)
    );
    assert_eq!(drain(&mut stream), [], "no row comes and goes");
    p.hub.release(sid(1));
    assert_eq!(p.hub.sizes(), [0; 6]);
}

#[test]
fn the_view_reads_the_claim_the_attach_path_made() {
    let p = FakeProducer::new();
    assert_eq!(p.hub.detector(sid(1)), None);
    let g = p.attach(1);
    assert_eq!(
        p.hub.detector(sid(1)),
        Some(DetectorClaim::Observer { generation: g })
    );
    p.hub.claim(managed(2));
    assert_eq!(p.hub.detector(sid(2)), Some(DetectorClaim::Managed));
    p.hub.claim(ssh(3));
    assert_eq!(
        p.hub.detector(sid(3)),
        Some(DetectorClaim::Legacy(UnsupportedReason::Remote))
    );
    for session in [1, 2, 3] {
        p.hub.release(sid(session));
        assert_eq!(p.hub.detector(sid(session)), None);
    }
}

#[test]
fn a_claim_is_fixed_for_the_session_and_released_at_its_end() {
    let p = FakeProducer::new();
    let first = p.attach(1);
    assert_eq!(
        p.hub.claim(local(1)),
        DetectorClaim::Observer { generation: first }
    );
    let other = p.attach(2);
    assert!(other > first, "generations only grow");
    p.found(1, first, "codex", 10).unwrap();
    p.hub.release(sid(1));
    assert_eq!(p.hub.snapshot().rows, []);
    assert_eq!(
        p.found(1, first, "codex", 10),
        Err(Rejected::UnknownSession),
        "a late read after the session ended"
    );
    let again = p.attach(1);
    assert!(
        again > other,
        "a released session never gets its old generation back"
    );
}

#[test]
fn changes_are_numbered_without_holes_and_match_the_snapshot() {
    let p = FakeProducer::new();
    let mut stream = p.hub.subscribe();
    let g1 = p.attach(1);
    let g2 = p.attach(2);
    let a = p.found(1, g1, "claude-code", 10).unwrap();
    let b = p.found(2, g2, "codex", 11).unwrap();
    p.stale(1, g1).unwrap();
    let got = changes(&mut stream);
    assert_eq!(
        got.iter().map(|c| c.seq).collect::<Vec<_>>(),
        [1, 2, 3],
        "a claim alone changes no row"
    );
    let snapshot = p.hub.snapshot();
    assert_eq!(snapshot.watermark, 3);
    assert_eq!(
        snapshot
            .rows
            .iter()
            .map(|row| (row.id, row.revision, row.status.stale))
            .collect::<Vec<_>>(),
        [(a, 2, true), (b, 1, false)]
    );
    assert_ne!(a, b);
}

#[test]
fn a_batch_is_coalesced_before_it_is_numbered() {
    let p = FakeProducer::new();
    let g = p.attach(1);
    let mut stream = p.hub.subscribe();
    let id = p
        .hub
        .batch(|b| {
            let id = b.report(sid(1), g, identity(10), status("codex"))?;
            b.mark_stale(sid(1), g)?;
            b.report(sid(1), g, identity(10), status("codex"))?;
            Ok::<_, Rejected>(id)
        })
        .unwrap();
    let got = changes(&mut stream);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].seq, 1);
    let ChangeKind::Upsert(row) = &got[0].kind else {
        panic!("an upsert")
    };
    assert_eq!((row.id, row.revision, row.status.stale), (id, 1, false));

    // A report that changes nothing publishes nothing.
    p.found(1, g, "codex", 10).unwrap();
    assert_eq!(drain(&mut stream), []);

    // A run that starts and ends in one batch never shows.
    let g2 = p.attach(2);
    p.hub.batch(|b| {
        b.report(sid(2), g2, identity(20), status("codex")).unwrap();
        b.advance(sid(2), g2).unwrap();
    });
    assert_eq!(drain(&mut stream), []);
}

#[test]
fn a_replacement_in_one_batch_removes_before_it_adds() {
    let p = FakeProducer::new();
    let g = p.attach(1);
    let old = p.found(1, g, "claude-code", 10).unwrap();
    let mut stream = p.hub.subscribe();
    let new = p.hub.batch(|b| {
        let next = b.exited(sid(1), g, identity(10)).unwrap();
        b.report(sid(1), next, identity(11), status("codex"))
            .unwrap()
    });
    let got = changes(&mut stream);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].kind, ChangeKind::Removed(old));
    let ChangeKind::Upsert(row) = &got[1].kind else {
        panic!("an upsert")
    };
    assert_eq!((row.id, row.revision), (new, 1));
    assert!(row.generation > g);
    assert_eq!(got[1].seq, got[0].seq + 1);
}

#[test]
fn stale_generations_and_out_of_order_reads_are_dropped() {
    let p = FakeProducer::new();
    let g1 = p.attach(1);
    p.found(1, g1, "claude-code", 10).unwrap();
    // A reset: what the pane had ends.
    let g2 = p.hub.batch(|b| b.advance(sid(1), g1)).unwrap();
    assert!(g2 > g1);
    assert_eq!(p.hub.snapshot().rows, []);
    // A read issued before the reset resolves after it.
    assert_eq!(
        p.found(1, g1, "claude-code", 10),
        Err(Rejected::StaleGeneration)
    );
    assert_eq!(p.stale(1, g1), Err(Rejected::StaleGeneration));
    // An exit callback for the old run arrives late.
    assert_eq!(p.exited(1, g1, 10), Err(Rejected::StaleGeneration));
    // A prompt return read under the old generation arrives late.
    assert_eq!(
        p.hub.batch(|b| b.advance(sid(1), g1)),
        Err(Rejected::StaleGeneration)
    );
    // The new generation's run is untouched by any of it.
    let id = p.found(1, g2, "codex", 11).unwrap();
    assert_eq!(p.exited(1, g2, 10), Err(Rejected::IdentityChanged));
    let rows = p.hub.snapshot().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].id, rows[0].generation), (id, g2));
}

#[test]
fn an_exit_before_binding_fences_the_reads_issued_before_it() {
    // A candidate is being confirmed; it exits while a second read of it is
    // in flight. That read must not bind the dead process.
    let p = FakeProducer::new();
    let g = p.attach(1);
    let next = p.exited(1, g, 10).unwrap();
    assert!(next > g);
    assert_eq!(p.found(1, g, "codex", 10), Err(Rejected::StaleGeneration));
    assert_eq!(p.hub.snapshot().rows, []);
    assert_eq!(
        p.hub.claim(local(1)),
        DetectorClaim::Observer { generation: next }
    );
}

#[test]
fn another_process_in_the_same_generation_is_refused() {
    let p = FakeProducer::new();
    let g = p.attach(1);
    p.found(1, g, "claude-code", 10).unwrap();
    assert_eq!(
        p.found(1, g, "claude-code", 99),
        Err(Rejected::IdentityChanged),
        "a reused name or id is not the same run"
    );
}

#[test]
fn a_transient_failure_keeps_the_run_stale_and_a_good_read_freshens_it() {
    let p = FakeProducer::new();
    let g = p.attach(1);
    let id = p.found(1, g, "claude-code", 10).unwrap();
    p.stale(1, g).unwrap();
    let rows = p.hub.snapshot().rows;
    assert_eq!((rows[0].id, rows[0].status.stale), (id, true));
    p.found(1, g, "claude-code", 10).unwrap();
    let rows = p.hub.snapshot().rows;
    assert_eq!(
        (rows[0].id, rows[0].status.stale, rows[0].revision),
        (id, false, 3)
    );
    // Without a run, a failure changes nothing.
    let g2 = p.attach(2);
    let mut stream = p.hub.subscribe();
    p.stale(2, g2).unwrap();
    assert_eq!(drain(&mut stream), []);
}

/// What a producer does with a read that binds nothing new, as the port
/// says: a prompt ends the run and starts a new generation; anything
/// transient keeps the run, stale, under the same generation.
fn apply_read(
    p: &FakeProducer,
    session: u64,
    generation: RunGeneration,
    read: &ForegroundRead,
) -> RunGeneration {
    match read {
        ForegroundRead::NoForeground => p
            .hub
            .batch(|b| b.advance(sid(session), generation))
            .unwrap(),
        ForegroundRead::Unavailable(_) | ForegroundRead::Failed(_) => {
            p.stale(session, generation).unwrap();
            generation
        }
        ForegroundRead::OtherProcess
        | ForegroundRead::Candidate(_)
        | ForegroundRead::OneShot(_) => {
            unreachable!("these tests bind through FakeProducer::found")
        }
    }
}

#[test]
fn a_stopped_job_keeps_its_run_through_fg_and_a_real_exit_still_ends_it() {
    let p = FakeProducer::new();
    let g = p.attach(1);
    let id = p.found(1, g, "claude-code", 10).unwrap();
    // Ctrl+Z: the shell is back at its prompt and the agent is stopped.
    let g = apply_read(
        &p,
        1,
        g,
        &ForegroundRead::Unavailable(Unavailable::Suspended),
    );
    let rows = p.hub.snapshot().rows;
    assert_eq!(
        (rows.len(), rows[0].id, rows[0].status.stale),
        (1, id, true)
    );
    // fg: the same process is in front again, under the same id.
    assert_eq!(p.found(1, g, "claude-code", 10), Ok(id));
    let rows = p.hub.snapshot().rows;
    assert_eq!((rows[0].id, rows[0].status.stale), (id, false));
    // Stopped again, then a real exit: the exit wait still ends the run.
    let g = apply_read(
        &p,
        1,
        g,
        &ForegroundRead::Unavailable(Unavailable::Suspended),
    );
    p.exited(1, g, 10).unwrap();
    assert_eq!(p.hub.snapshot().rows, []);
}

#[test]
fn a_prompt_without_a_stopped_job_ends_the_run() {
    let p = FakeProducer::new();
    let g = p.attach(1);
    let id = p.found(1, g, "codex", 11).unwrap();
    let next = apply_read(&p, 1, g, &ForegroundRead::NoForeground);
    assert_eq!(p.hub.snapshot().rows, []);
    // Starting the agent again is a new run, never the old one: the hub
    // takes it, under a new id.
    let again = p.found(1, next, "codex", 11).unwrap();
    assert_ne!(again, id);
}

#[test]
fn a_rebind_to_the_same_stable_pane_keeps_the_run_stale_under_a_new_session() {
    let p = FakeProducer::new();
    let g = p.attach_as(in_pane(4, 1));
    let id = p.found(4, g, "claude-code", 10).unwrap();
    let rebound = p.rebind_to(4, in_pane(5, 1)).unwrap();
    assert!(rebound > g);
    let rows = p.hub.snapshot().rows;
    assert_eq!(
        (
            rows[0].id,
            rows[0].session,
            rows[0].generation,
            rows[0].status.stale
        ),
        (id, sid(5), rebound, true)
    );
    assert_eq!(
        p.found(4, g, "claude-code", 10),
        Err(Rejected::UnknownSession)
    );
    assert_eq!(
        p.found(5, g, "claude-code", 10),
        Err(Rejected::StaleGeneration)
    );
    assert_eq!(p.found(5, rebound, "claude-code", 10), Ok(id));
    assert!(!p.hub.snapshot().rows[0].status.stale);
    assert_eq!(
        p.hub.claim(local(5)),
        DetectorClaim::Observer {
            generation: rebound
        }
    );
    // A rebind onto a session that is claimed already is refused, also by
    // the legacy path.
    p.attach(6);
    assert_eq!(p.rebind_to(5, in_pane(6, 1)), Err(Rejected::SessionTaken));
    p.hub.claim(PaneAttach {
        root: None,
        ..in_pane(7, 1)
    });
    assert_eq!(p.rebind_to(5, in_pane(7, 1)), Err(Rejected::SessionTaken));
    assert_eq!(p.rebind(40, 41), Err(Rejected::UnknownSession));
}

#[test]
fn a_rebind_reaching_another_shell_keeps_no_run() {
    let p = FakeProducer::new();
    // Two plain PTY sessions share the local instance but no shell.
    let g = p.attach(1);
    let id = p.found(1, g, "claude-code", 10).unwrap();
    let mut stream = p.hub.subscribe();
    p.rebind(1, 2).unwrap();
    assert_eq!(changes(&mut stream)[0].kind, ChangeKind::Removed(id));
    // Another stable pane of the same server is another shell too.
    let g = p.attach_as(in_pane(3, 1));
    p.found(3, g, "claude-code", 11).unwrap();
    p.rebind_to(3, in_pane(4, 2)).unwrap();
    assert_eq!(p.hub.snapshot().rows, []);
}

#[test]
fn a_reconnect_after_release_falls_back_to_a_claim() {
    let p = FakeProducer::new();
    let g = p.attach_as(in_pane(1, 1));
    p.found(1, g, "claude-code", 10).unwrap();
    // The reconnect window passed: the end path released the old session.
    p.hub.release(sid(1));
    assert_eq!(p.rebind_to(1, in_pane(2, 1)), Err(Rejected::UnknownSession));
    // The attach path claims the new session instead, with no run.
    let fresh = p.attach_as(in_pane(2, 1));
    assert!(fresh > g);
    assert_eq!(p.hub.snapshot().rows, []);
    // A new session with no probe root is refused and claimed as legacy.
    let g = p.attach_as(in_pane(3, 1));
    let unobservable = PaneAttach {
        root: None,
        ..in_pane(4, 1)
    };
    assert_eq!(
        p.rebind_to(3, unobservable.clone()),
        Err(Rejected::Unobservable)
    );
    assert_eq!(
        p.hub.claim(unobservable),
        DetectorClaim::Legacy(UnsupportedReason::Remote)
    );
    assert_eq!(
        p.hub.claim(in_pane(3, 1)),
        DetectorClaim::Observer { generation: g },
        "a refused rebind changes nothing"
    );
}

#[test]
fn a_rebind_to_a_new_server_or_another_host_keeps_no_run() {
    let p = FakeProducer::new();
    let g = p.attach_as(in_pane(1, 1));
    let id = p.found(1, g, "claude-code", 10).unwrap();
    let mut stream = p.hub.subscribe();
    let mut other_server = in_pane(2, 1);
    other_server.binding.instance = ConnectionInstance::new(7);
    let rebound = p.hub.batch(|b| b.rebind(sid(1), other_server)).unwrap();
    assert!(!rebound.kept);
    let rebound = rebound.generation;
    assert!(rebound > g);
    assert_eq!(changes(&mut stream)[0].kind, ChangeKind::Removed(id));
    assert_eq!(p.hub.snapshot().rows, []);
    assert_eq!(
        p.hub.claim(local(2)),
        DetectorClaim::Observer {
            generation: rebound
        }
    );
    assert_eq!(
        p.hub.batch(|b| b.rebind(sid(2), ssh(3))),
        Err(Rejected::OtherHost)
    );
}

#[test]
fn a_batch_that_panics_still_publishes_what_it_changed() {
    let p = FakeProducer::new();
    let g = p.attach(1);
    let id = p.found(1, g, "codex", 10).unwrap();
    let mut consumer = FakeConsumer::connect(&p.hub);
    let hub = &p.hub;
    let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        hub.batch(|b| {
            b.advance(sid(1), g).unwrap();
            panic!("the producer failed mid-batch");
        });
    }));
    assert!(caught.is_err());
    consumer.pump(&p.hub);
    assert_eq!(
        p.hub.snapshot().rows,
        [],
        "the removed run is not left behind"
    );
    assert_eq!(consumer.mirror().rows().count(), 0);
    assert_eq!(p.found(1, g, "codex", 10), Err(Rejected::StaleGeneration));
    let _ = id;
}

#[test]
fn formatting_the_hub_inside_a_batch_does_not_wait_for_the_lock() {
    let p = FakeProducer::new();
    let shown = p.hub.batch(|_| format!("{:?}", p.hub));
    assert_eq!(shown, "ObservationHub { mode: Passive, .. }");
}

#[test]
fn a_managed_match_wins_atomically_and_for_good() {
    let p = FakeProducer::new();
    let g = p.attach(3);
    let id = p.found(3, g, "claude-code", 10).unwrap();
    let mut stream = p.hub.subscribe();
    p.managed(3);
    let got = changes(&mut stream);
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].kind, ChangeKind::Removed(id));
    assert_eq!(p.found(3, g, "claude-code", 10), Err(Rejected::Managed));
    assert_eq!(
        p.hub.batch(|b| b.advance(sid(3), g)),
        Err(Rejected::Managed)
    );
    assert_eq!(p.hub.claim(local(3)), DetectorClaim::Managed);
    assert_eq!(p.rebind(3, 9), Err(Rejected::Managed));

    // A session managed from its launch is never the observer's.
    assert_eq!(p.hub.claim(managed(7)), DetectorClaim::Managed);
    assert_eq!(p.hub.claim(local(7)), DetectorClaim::Managed);
    // Nor can a rebind move a run onto it.
    let g8 = p.attach(8);
    p.found(8, g8, "codex", 11).unwrap();
    assert_eq!(p.rebind(8, 7), Err(Rejected::Managed));

    // A mark for a session with no claim is ignored, so none outlives it.
    p.managed(70);
    assert_eq!(p.hub.detector(sid(70)), None);
    // The mark goes with the session.
    p.hub.release(sid(7));
    assert!(matches!(
        p.hub.claim(local(7)),
        DetectorClaim::Observer { .. }
    ));
}

#[test]
fn a_consumer_that_falls_behind_gets_a_gap_and_catches_up() {
    let hub = ObservationHub::with_capacity(ObserverMode::Passive, 4);
    hub.register_backend(HostRef::Local, ObserverCapability::Supported);
    let mut consumer = FakeConsumer::connect(&hub);
    let mut generations = Vec::new();
    for session in 1..=10 {
        let DetectorClaim::Observer { generation } = hub.claim(local(session)) else {
            panic!("claimed")
        };
        generations.push(generation);
        hub.batch(|b| b.report(sid(session), generation, identity(100), status("codex")))
            .unwrap();
    }
    consumer.pump(&hub);
    assert_eq!(consumer.snapshots(), 2, "one gap, one new snapshot");
    let snapshot = hub.snapshot();
    assert_eq!(
        consumer.mirror().rows().cloned().collect::<Vec<_>>(),
        snapshot.rows
    );
    assert_eq!(consumer.mirror().watermark(), Some(snapshot.watermark));
    // And it follows the stream again from there.
    hub.batch(|b| b.mark_stale(sid(1), generations[0])).unwrap();
    consumer.pump(&hub);
    assert_eq!(consumer.snapshots(), 2);
    assert_eq!(
        consumer.mirror().rows().cloned().collect::<Vec<_>>(),
        hub.snapshot().rows
    );
}

#[test]
fn only_subscribing_before_the_snapshot_sees_every_change() {
    let p = FakeProducer::new();
    let g = p.attach(1);
    // Wrong order: a change between the snapshot and the subscription is lost.
    let mut late = ObservationMirror::default();
    late.load(p.hub.snapshot());
    let id = p.found(1, g, "codex", 10).unwrap();
    let mut late_stream = p.hub.subscribe();
    assert_eq!(late_stream.try_next(), None);
    assert_eq!(late.rows().count(), 0, "the run is missing for good");
    // Right order: subscribe, then snapshot, then drain.
    let mut consumer = FakeConsumer::connect(&p.hub);
    p.stale(1, g).unwrap();
    consumer.pump(&p.hub);
    assert_eq!(consumer.snapshots(), 1);
    let rows: Vec<_> = consumer
        .mirror()
        .rows()
        .map(|r| (r.id, r.status.stale))
        .collect();
    assert_eq!(rows, [(id, true)]);
}

#[test]
fn the_mirror_ignores_duplicates_and_asks_for_a_snapshot_on_a_hole() {
    let p = FakeProducer::new();
    let mut stream = p.hub.subscribe();
    let g = p.attach(1);
    p.found(1, g, "codex", 10).unwrap();
    p.stale(1, g).unwrap();
    p.found(1, g, "codex", 10).unwrap();
    let got = changes(&mut stream);
    assert_eq!(got.len(), 3);

    let mut mirror = ObservationMirror::default();
    assert_eq!(
        mirror.apply(StreamItem::Change(got[0].clone())),
        Applied::NeedsSnapshot,
        "nothing applies before a snapshot"
    );
    mirror.load(ObservationSnapshot {
        watermark: 0,
        rows: Vec::new(),
        badges: Vec::new(),
    });
    assert_eq!(
        mirror.apply(StreamItem::Change(got[0].clone())),
        Applied::Applied
    );
    assert_eq!(
        mirror.apply(StreamItem::Change(got[0].clone())),
        Applied::Ignored
    );
    assert_eq!(
        mirror.apply(StreamItem::Change(got[2].clone())),
        Applied::NeedsSnapshot,
        "change 2 is missing"
    );
    assert_eq!(mirror.watermark(), None);
    mirror.load(p.hub.snapshot());
    assert_eq!(
        mirror.apply(StreamItem::Change(got[1].clone())),
        Applied::Ignored
    );
    assert_eq!(mirror.apply(StreamItem::Gap), Applied::NeedsSnapshot);

    // An older revision under a newer number is ignored.
    let mut mirror = ObservationMirror::default();
    mirror.load(p.hub.snapshot());
    let mut older = got[0].clone();
    older.seq = 4;
    assert_eq!(mirror.apply(StreamItem::Change(older)), Applied::Ignored);
    assert_eq!(mirror.watermark(), Some(4));
}

/// A badge is a recognized product with no run: it takes no observation id,
/// grants nothing, and a pane shows a run or a badge, never both. Every way a
/// pane leaves its generation or ends drops it, and badges come after
/// removals and before upserts in a batch.
#[test]
fn a_badge_shows_only_where_no_run_does() {
    let p = FakeProducer::new();
    let mut stream = p.hub.subscribe();
    let g = p.attach(1);
    let gemini = CliId::new("gemini-cli").unwrap();
    p.recognize(1, g, Some("gemini-cli")).unwrap();
    // The same badge again is no change.
    p.recognize(1, g, Some("gemini-cli")).unwrap();
    assert_eq!(
        changes(&mut stream)
            .into_iter()
            .map(|c| (c.seq, c.kind))
            .collect::<Vec<_>>(),
        [(
            1,
            ChangeKind::Badge {
                session: sid(1),
                cli: Some(gemini.clone())
            }
        )]
    );
    assert_eq!(p.hub.snapshot().rows, []);
    assert_eq!(
        p.hub.snapshot().badges,
        [PaneBadge {
            session: sid(1),
            cli: gemini.clone()
        }]
    );
    // A verified run replaces the badge in one batch: the badge goes first.
    let id = p.found(1, g, "claude-code", 7).unwrap();
    let got = changes(&mut stream);
    assert_eq!(
        got[0].kind,
        ChangeKind::Badge {
            session: sid(1),
            cli: None
        }
    );
    assert!(matches!(&got[1].kind, ChangeKind::Upsert(row) if row.id == id));
    assert_eq!(
        p.recognize(1, g, Some("gemini-cli")),
        Err(Rejected::HasRun),
        "a badge never sits beside a run"
    );
    // Back at the prompt the run goes; a badge can follow.
    let next = p.exited(1, g, 7).unwrap();
    p.recognize(1, next, Some("opencode")).unwrap();
    let got = changes(&mut stream);
    assert_eq!(got[0].kind, ChangeKind::Removed(id));
    assert!(
        matches!(&got[1].kind, ChangeKind::Badge { cli: Some(cli), .. } if cli.as_str() == "opencode")
    );
    // A badge under an old generation is refused, as a report is.
    assert_eq!(
        p.recognize(1, g, Some("gemini-cli")),
        Err(Rejected::StaleGeneration)
    );
    // A new generation, a managed takeover, a rebind and the end each drop it.
    let third = p.hub.batch(|b| b.advance(sid(1), next)).unwrap();
    assert_eq!(p.hub.snapshot().badges, []);
    p.recognize(1, third, Some("pi")).unwrap();
    p.managed(1);
    assert_eq!(p.hub.snapshot().badges, []);
    assert_eq!(p.recognize(1, third, Some("pi")), Err(Rejected::Managed));
    let g2 = p.attach_as(in_pane(2, 9));
    p.recognize(2, g2, Some("hermes")).unwrap();
    let rebound = p.rebind_to(2, in_pane(3, 9)).unwrap();
    assert_eq!(p.hub.snapshot().badges, []);
    p.recognize(3, rebound, Some("hermes")).unwrap();
    p.hub.release(sid(3));
    p.hub.release(sid(1));
    assert_eq!(p.hub.snapshot().badges, []);
    assert_eq!(p.hub.sizes(), [0; 6]);
}

/// The mirror ignores an upsert whose generation its pane has left, also
/// after the row's removal, and keeps one run per pane and the badges.
#[test]
fn the_mirror_ignores_older_generations_and_follows_badges() {
    let p = FakeProducer::new();
    let mut stream = p.hub.subscribe();
    let mut mirror = ObservationMirror::default();
    mirror.load(p.hub.snapshot());
    let g = p.attach(1);
    p.found(1, g, "claude-code", 7).unwrap();
    let next = p.exited(1, g, 7).unwrap();
    p.found(1, next, "codex", 8).unwrap();
    let got = changes(&mut stream);
    for change in &got {
        assert_eq!(
            mirror.apply(StreamItem::Change(change.clone())),
            Applied::Applied
        );
    }
    let ChangeKind::Upsert(old) = &got[0].kind else {
        panic!("{got:?}")
    };
    // A late upsert of the run the pane left, under a fresh number and a higher
    // revision, does not come back.
    let late = ObservationChange {
        seq: mirror.watermark().unwrap() + 1,
        kind: ChangeKind::Upsert(Observation {
            revision: 9,
            ..old.clone()
        }),
    };
    assert_eq!(mirror.apply(StreamItem::Change(late)), Applied::Ignored);
    let rows: Vec<_> = mirror.rows().map(|row| row.status.cli.as_str()).collect();
    assert_eq!(rows, ["codex"]);
    // Badges follow the stream and the snapshot. The made-up change above took a
    // number the hub has not used, so start again from a snapshot.
    mirror.load(p.hub.snapshot());
    let other = p.attach(2);
    p.recognize(2, other, Some("cursor")).unwrap();
    for item in drain(&mut stream) {
        assert_eq!(mirror.apply(item), Applied::Applied);
    }
    let badges: Vec<_> = mirror.badges().map(|(s, cli)| (s, cli.as_str())).collect();
    assert_eq!(badges, [(sid(2), "cursor")]);
    let mut fresh = ObservationMirror::default();
    fresh.load(p.hub.snapshot());
    assert_eq!(
        fresh
            .badges()
            .map(|(s, cli)| (s, cli.as_str()))
            .collect::<Vec<_>>(),
        badges
    );
}

#[test]
fn subscribing_before_the_snapshot_converges_under_a_concurrent_producer() {
    let p = Arc::new(FakeProducer::new());
    let generations: Vec<_> = (1..=8).map(|s| p.attach(s)).collect();
    let written = Arc::new(AtomicUsize::new(0));
    let producer = {
        let p = Arc::clone(&p);
        let written = Arc::clone(&written);
        std::thread::spawn(move || {
            for round in 0..200_u32 {
                for (session, &generation) in (1..=8).zip(&generations) {
                    let mut run = status("codex");
                    run.activity = if round % 2 == 0 {
                        Activity::Working
                    } else {
                        Activity::NeedsInput
                    };
                    run.input_kind = (round % 2 == 1).then_some(InputKind::Permission);
                    run.source = Some(Source::Screen);
                    p.report(session, generation, 500, run).unwrap();
                    written.fetch_add(1, Ordering::Relaxed);
                }
            }
        })
    };
    // Connect while the producer runs.
    while written.load(Ordering::Relaxed) < 100 && !producer.is_finished() {
        std::thread::yield_now();
    }
    let mut consumer = FakeConsumer::connect(&p.hub);
    while !producer.is_finished() {
        consumer.pump(&p.hub);
    }
    producer.join().unwrap();
    consumer.pump(&p.hub);
    let snapshot = p.hub.snapshot();
    assert_eq!(consumer.mirror().watermark(), Some(snapshot.watermark));
    assert_eq!(
        consumer.mirror().rows().cloned().collect::<Vec<_>>(),
        snapshot.rows
    );
}

#[tokio::test]
async fn a_cancelled_wait_loses_nothing_and_a_dropped_stream_unsubscribes() {
    let p = FakeProducer::new();
    let mut stream = p.hub.subscribe();
    let dropped = p.hub.subscribe();
    let wait = tokio::time::timeout(std::time::Duration::from_millis(5), stream.next()).await;
    assert!(wait.is_err(), "nothing to read yet");
    drop(dropped);
    let g = p.attach(1);
    p.found(1, g, "codex", 10).unwrap();
    let item = stream.next().await;
    assert!(matches!(
        item,
        Some(StreamItem::Change(ObservationChange { seq: 1, .. }))
    ));
    assert_eq!(p.hub.changes.receiver_count(), 1);
    drop(stream);
    assert_eq!(p.hub.changes.receiver_count(), 0);
    // Publishing with no subscriber is fine.
    p.stale(1, g).unwrap();
    assert_eq!(p.hub.snapshot().watermark, 2);
}

#[tokio::test]
async fn a_stream_ends_when_the_hub_does() {
    let hub = ObservationHub::new(ObserverMode::Passive);
    let mut stream = hub.subscribe();
    drop(hub);
    assert_eq!(stream.next().await, None);
}

#[test]
fn the_fake_probe_reads_a_batch_in_one_pass_and_in_order() {
    let probe = FakeProbe::new(ObserverCapability::Supported);
    let (a, b, c) = (ProbeRoot::new(1), ProbeRoot::new(2), ProbeRoot::new(3));
    let claude = ForegroundRead::Candidate(Candidate {
        cli: CliId::new("claude-code").unwrap(),
        process: identity(11),
    });
    probe.set(a, claude.clone());
    probe.set(b, ForegroundRead::Failed(ReadFailure::Snapshot));
    let reads = probe.read(&[c, a, b]);
    assert_eq!(probe.batches(), 1);
    assert_eq!(
        reads,
        [
            ForegroundRead::Unavailable(Unavailable::RootUnknown),
            claude,
            ForegroundRead::Failed(ReadFailure::Snapshot),
        ]
    );
    assert_eq!(probe.capability(), ObserverCapability::Supported);
}

#[test]
fn an_exit_wait_fires_once_and_never_after_it_is_dropped() {
    let probe = FakeProbe::new(ObserverCapability::Supported);
    let run = identity(11);
    probe.set(
        ProbeRoot::new(1),
        ForegroundRead::Candidate(Candidate {
            cli: CliId::new("codex").unwrap(),
            process: run,
        }),
    );
    let fired = Arc::new(AtomicUsize::new(0));
    let count = |fired: &Arc<AtomicUsize>| {
        let fired = Arc::clone(fired);
        Box::new(move || {
            fired.fetch_add(1, Ordering::Relaxed);
        })
    };
    let kept = probe.watch_exit(run, count(&fired)).unwrap();
    let dropped = probe.watch_exit(run, count(&fired)).unwrap();
    assert_eq!(probe.waits(), 2);
    drop(dropped);
    assert_eq!(probe.waits(), 1);
    probe.exit(run);
    probe.exit(run);
    assert_eq!(fired.load(Ordering::Relaxed), 1);
    drop(kept);
    assert!(matches!(
        probe.watch_exit(identity(99), count(&fired)),
        Err(ExitWatchError::Gone)
    ));
}

#[test]
fn an_exit_between_the_read_and_the_registration_gives_gone() {
    let probe = FakeProbe::new(ObserverCapability::Supported);
    let p = FakeProducer::new();
    let root = ProbeRoot::new(1);
    let candidate = |pid| {
        ForegroundRead::Candidate(Candidate {
            cli: CliId::new("codex").unwrap(),
            process: identity(pid),
        })
    };
    let g = p.attach(1);
    probe.set(root, candidate(11));
    // The read verified the process and bound the run; it exits before its
    // wait is armed, while the probe's reads still hold it as a candidate.
    p.found(1, g, "codex", 11).unwrap();
    probe.exit(identity(11));
    assert!(matches!(
        probe.watch_exit(identity(11), Box::new(|| {})),
        Err(ExitWatchError::Gone)
    ));
    assert_eq!(probe.waits(), 0);
    // `Gone` is a verified end: the producer applies the exit.
    assert!(p.exited(1, g, 11).unwrap() > g);
    assert_eq!(p.hub.snapshot().rows, []);
    // Another process of the same pane still gets a wait.
    probe.set(root, candidate(12));
    assert!(probe.watch_exit(identity(12), Box::new(|| {})).is_ok());
}

#[test]
fn a_stopped_agent_still_gets_an_exit_wait_until_it_exits() {
    let probe = FakeProbe::new(ObserverCapability::Supported);
    let root = ProbeRoot::new(1);
    let run = identity(11);
    probe.set(
        root,
        ForegroundRead::Candidate(Candidate {
            cli: CliId::new("codex").unwrap(),
            process: run,
        }),
    );
    // Ctrl+Z: no read holds the agent as a candidate any more, but it
    // lives, so its wait is registered rather than reported `Gone`.
    probe.set(root, ForegroundRead::Unavailable(Unavailable::Suspended));
    let fired = Arc::new(AtomicUsize::new(0));
    let watch = {
        let fired = Arc::clone(&fired);
        probe.watch_exit(
            run,
            Box::new(move || {
                fired.fetch_add(1, Ordering::Relaxed);
            }),
        )
    };
    assert!(watch.is_ok(), "a stopped agent is not gone");
    assert_eq!(probe.waits(), 1);
    // Another process in front does not end it either.
    probe.set(root, ForegroundRead::OtherProcess);
    assert!(probe.watch_exit(run, Box::new(|| {})).is_ok());
    // A real exit, stopped or not, fires the wait and ends it.
    probe.exit(run);
    assert_eq!(fired.load(Ordering::Relaxed), 1);
    assert!(matches!(
        probe.watch_exit(run, Box::new(|| {})),
        Err(ExitWatchError::Gone)
    ));
    drop(watch);
}

#[test]
fn dropping_a_watch_waits_for_its_running_callback() {
    let probe = Arc::new(FakeProbe::new(ObserverCapability::Supported));
    let run = identity(11);
    probe.set(
        ProbeRoot::new(1),
        ForegroundRead::Candidate(Candidate {
            cli: CliId::new("codex").unwrap(),
            process: run,
        }),
    );
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
    let watch = probe
        .watch_exit(
            run,
            Box::new(move || {
                started_tx.send(()).unwrap();
                release_rx.recv().unwrap();
            }),
        )
        .unwrap();
    let exiting = {
        let probe = Arc::clone(&probe);
        std::thread::spawn(move || probe.exit(run))
    };
    started_rx.recv().unwrap();
    let dropping = std::thread::spawn(move || drop(watch));
    for _ in 0..1000 {
        std::thread::yield_now();
        assert!(
            !dropping.is_finished(),
            "the drop returned during the callback"
        );
    }
    release_tx.send(()).unwrap();
    exiting.join().unwrap();
    dropping.join().unwrap();
    assert_eq!(probe.waits(), 0);
}

#[test]
fn a_hundred_open_and_close_cycles_leave_nothing_behind() {
    let p = FakeProducer::new();
    for session in 1..=100 {
        p.hub.claim(ssh(session + 2000));
        p.hub.release(sid(session + 2000));
        let g = p.attach(session);
        p.found(session, g, "codex", 10).unwrap();
        if session % 3 == 0 {
            p.managed(session);
        }
        if session % 5 == 0 {
            p.rebind(session, session + 1000).ok();
            p.hub.release(sid(session + 1000));
        }
        p.hub.release(sid(session));
    }
    assert_eq!(p.hub.sizes(), [0; 6]);
    assert_eq!(p.hub.snapshot().rows, []);
}

#[test]
fn the_fixture_scenarios_hold_the_contract_and_carry_no_process_id() {
    let all = scenarios();
    assert_eq!(
        all.iter().map(|s| s.name).collect::<Vec<_>>(),
        [
            "replacement",
            "stale",
            "managed-takeover",
            "reconnect",
            "badge"
        ]
    );
    for scenario in &all {
        let mut mirror = ObservationMirror::default();
        mirror.load(ObservationSnapshot {
            watermark: 0,
            rows: Vec::new(),
            badges: Vec::new(),
        });
        for change in &scenario.changes {
            assert_eq!(
                mirror.apply(StreamItem::Change(change.clone())),
                Applied::Applied,
                "{}",
                scenario.name
            );
        }
        assert_eq!(
            mirror.watermark(),
            Some(scenario.end.watermark),
            "{}",
            scenario.name
        );
        assert_eq!(
            mirror.rows().cloned().collect::<Vec<_>>(),
            scenario.end.rows,
            "{}",
            scenario.name
        );
        assert_eq!(
            mirror
                .badges()
                .map(|(session, cli)| PaneBadge {
                    session,
                    cli: cli.clone()
                })
                .collect::<Vec<_>>(),
            scenario.end.badges,
            "{}",
            scenario.name
        );
        let shown = format!("{scenario:?}");
        for pid in SCENARIO_PIDS {
            assert!(!shown.contains(&pid.to_string()), "{}", scenario.name);
        }
    }
    let hub = FakeProducer::new();
    hub.attach(1);
    let shown = format!("{:?}", hub.hub);
    assert!(shown.starts_with("ObservationHub"), "{shown}");
}

/// WSL panes (#1053). This machine sees only `wsl.exe` or a distro
/// launcher, so the local adapter mints no probe root for them: each claims
/// the legacy path with `Remote`, holds no row, and never takes a run that a
/// report, a reused id or another distro's equal pid names.
#[test]
fn wsl_panes_hold_no_rows_and_never_take_another_panes_run() {
    let wsl = |session| PaneAttach {
        root: None,
        ..local(session)
    };
    let p = FakeProducer::new();
    let mut stream = p.hub.subscribe();
    // Two distros' panes and a Windows shell. Each kernel has its own pids,
    // so the same number can name a process in all three.
    let remote = DetectorClaim::Legacy(UnsupportedReason::Remote);
    assert_eq!(p.hub.claim(wsl(1)), remote);
    assert_eq!(p.hub.claim(wsl(2)), remote);
    let windows = p.attach(3);
    let run = p.found(3, windows, "codex", 42).unwrap();
    for session in [1, 2] {
        for generation in [RunGeneration::new(1), windows] {
            assert_eq!(
                p.found(session, generation, "codex", 42),
                Err(Rejected::UnknownSession)
            );
            assert_eq!(p.stale(session, generation), Err(Rejected::UnknownSession));
        }
    }
    let rows = p.hub.snapshot().rows;
    assert_eq!(
        rows.iter().map(|r| (r.id, r.session)).collect::<Vec<_>>(),
        [(run, sid(3))]
    );

    // A restart reuses the session ids: still no root, still no row, and a
    // report from before the restart is refused.
    p.hub.release(sid(1));
    p.hub.release(sid(2));
    assert_eq!(p.hub.claim(wsl(1)), remote);
    assert_eq!(p.hub.claim(wsl(2)), remote);
    assert_eq!(
        p.found(1, windows, "claude-code", 42),
        Err(Rejected::UnknownSession)
    );

    // A managed launch into WSL keeps its managed controls.
    let managed_wsl = PaneAttach {
        managed: true,
        ..wsl(4)
    };
    assert_eq!(p.hub.claim(managed_wsl), DetectorClaim::Managed);

    // Only the Windows run ever changed a row.
    let changed: Vec<_> = changes(&mut stream).iter().map(|c| c.seq).collect();
    assert_eq!(changed, [1]);
    assert_eq!(p.hub.snapshot().rows.len(), 1);
}

/// SSH panes (#1054). A shell channel carries no verified identity of what
/// runs in it and no saved host registers a backend, so every SSH pane is
/// legacy with `Remote`: equal pids on two hosts, two channels on one
/// connection, a reconnect and a late report all leave zero rows, and
/// nothing reaches the local pane that shares the pid.
#[test]
fn ssh_panes_hold_no_rows_and_focus_never_crosses_channels() {
    let host_b = HostRef::Saved(HostId::parse("0190a8c4-1d2e-7f00-8000-000000000002").unwrap());
    let channel = |session: u64, host: HostRef, instance: u64, pane: u64| PaneAttach {
        binding: PaneBinding {
            host,
            instance: ConnectionInstance::new(instance),
            session: sid(session),
            pane: Some(StablePane::new(pane)),
        },
        root: None,
        managed: false,
    };
    let p = FakeProducer::new();
    let mut stream = p.hub.subscribe();
    let remote_claim = DetectorClaim::Legacy(UnsupportedReason::Remote);
    // Two channels on one connection to host A, one on host B.
    assert_eq!(p.hub.claim(channel(1, remote(), 9, 1)), remote_claim);
    assert_eq!(p.hub.claim(channel(2, remote(), 9, 2)), remote_claim);
    assert_eq!(p.hub.claim(channel(3, host_b.clone(), 4, 1)), remote_claim);
    // The local pane runs a verified agent under the same pid.
    let local_run = p.attach(4);
    let run = p.found(4, local_run, "claude-code", 42).unwrap();
    for session in [1, 2, 3] {
        assert_eq!(
            p.found(session, local_run, "claude-code", 42),
            Err(Rejected::UnknownSession)
        );
        assert_eq!(p.stale(session, local_run), Err(Rejected::UnknownSession));
        assert_eq!(
            p.exited(session, local_run, 42),
            Err(Rejected::UnknownSession)
        );
    }
    // No SSH pane can move onto the local pane, nor the local pane onto one.
    assert_eq!(
        p.rebind_to(1, channel(5, remote(), 10, 1)),
        Err(Rejected::UnknownSession)
    );
    assert_eq!(
        p.rebind_to(4, channel(6, remote(), 9, 1)),
        Err(Rejected::OtherHost)
    );
    // A reconnect gives a new connection instance and session: still
    // legacy, and a report from before it is refused.
    p.hub.release(sid(1));
    assert_eq!(p.hub.claim(channel(7, remote(), 10, 1)), remote_claim);
    assert_eq!(
        p.found(7, RunGeneration::new(1), "codex", 42),
        Err(Rejected::UnknownSession)
    );
    // A managed agent launched over SSH keeps its managed controls.
    let managed_ssh = PaneAttach {
        managed: true,
        ..channel(8, host_b, 4, 2)
    };
    assert_eq!(p.hub.claim(managed_ssh), DetectorClaim::Managed);
    // The local run is the only row, untouched by any of it.
    let rows = p.hub.snapshot().rows;
    assert_eq!(
        rows.iter()
            .map(|r| (r.id, r.session, r.revision))
            .collect::<Vec<_>>(),
        [(run, sid(4), 1)]
    );
    assert_eq!(changes(&mut stream).len(), 1);
}

/// A root report naming `app`.
fn report(app: &str, state: StatusState) -> StatusReport {
    StatusReport {
        state,
        question: None,
        app: Some(app.to_owned()),
        id: None,
    }
}

fn row(hub: &ObservationHub) -> RunStatus {
    let rows = hub.snapshot().rows;
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows[0].status.clone()
}

/// A found run takes the pane's OSC 7501 reports through the status
/// machine: activity, the kind of a request and how a turn ended, each
/// from the report and kept apart (#1049).
#[test]
fn a_found_runs_status_reports_set_its_activity_kind_and_result() {
    let producer = FakeProducer::new();
    let generation = producer.attach(1);
    producer.found(1, generation, "codex", 7).unwrap();
    assert_eq!(row(&producer.hub).activity, Activity::Unknown);

    let blocked = |kind| StatusState::Blocked(Some(kind));
    let completed = Some(TurnResult::Completed);
    let failed = Some(TurnResult::Failed);
    let steps = [
        (StatusState::Working, Activity::Working, None, None),
        (
            blocked(InputKind::Permission),
            Activity::NeedsInput,
            Some(InputKind::Permission),
            None,
        ),
        (
            blocked(InputKind::Question),
            Activity::NeedsInput,
            Some(InputKind::Question),
            None,
        ),
        (
            blocked(InputKind::SignIn),
            Activity::NeedsInput,
            Some(InputKind::SignIn),
            None,
        ),
        (StatusState::Working, Activity::Working, None, None),
        (StatusState::Done, Activity::Idle, None, completed),
        (StatusState::Working, Activity::Working, None, completed),
        (StatusState::Error, Activity::Idle, None, failed),
        (StatusState::Clear, Activity::Unknown, None, failed),
    ];
    for (seq, (state, activity, kind, result)) in (1..).zip(steps) {
        let changed = producer.status_report(1, generation, 7, &report("codex", state), seq);
        assert_eq!(changed, Ok(true), "{state:?}");
        let status = row(&producer.hub);
        assert_eq!(
            (status.activity, status.input_kind, status.result),
            (activity, kind, result),
            "after {state:?}"
        );
        assert_eq!(status.source, Some(Source::Osc7501), "after {state:?}");
        assert_eq!(status.cli.as_str(), "codex");
    }
}

/// A repeated or older report number changes nothing and publishes nothing.
#[test]
fn a_repeated_status_report_changes_nothing() {
    let producer = FakeProducer::new();
    let generation = producer.attach(1);
    producer.found(1, generation, "claude-code", 7).unwrap();
    let mut stream = producer.hub.subscribe();
    let working = report("claude-code", StatusState::Working);
    assert_eq!(
        producer.status_report(1, generation, 7, &working, 5),
        Ok(true)
    );
    assert_eq!(changes(&mut stream).len(), 1);
    let idle = report("claude-code", StatusState::Idle);
    for seq in [5, 4] {
        assert_eq!(
            producer.status_report(1, generation, 7, &idle, seq),
            Ok(false)
        );
    }
    assert_eq!(changes(&mut stream), []);
    assert_eq!(row(&producer.hub).activity, Activity::Working);
}

/// The root record's release with no `app`, as Codex sends it on exit,
/// releases the run's activity to Unknown; a release of a child record, or
/// any other state with no `app`, does not (#1049).
#[test]
fn a_release_with_no_app_makes_the_activity_unknown() {
    let producer = FakeProducer::new();
    let generation = producer.attach(1);
    producer.found(1, generation, "codex", 7).unwrap();
    let working = report("codex", StatusState::Working);
    assert_eq!(
        producer.status_report(1, generation, 7, &working, 1),
        Ok(true)
    );
    let bare = |state| StatusReport {
        state,
        question: None,
        app: None,
        id: None,
    };
    for (seq, other) in (2..).zip([
        bare(StatusState::Idle),
        StatusReport {
            id: Some("startup/update".to_owned()),
            ..bare(StatusState::Clear)
        },
    ]) {
        assert_eq!(
            producer.status_report(1, generation, 7, &other, seq),
            Err(Rejected::Unbound),
            "{other:?}"
        );
    }
    assert_eq!(row(&producer.hub).activity, Activity::Working);
    assert_eq!(
        producer.status_report(1, generation, 7, &bare(StatusState::Clear), 4),
        Ok(true)
    );
    assert_eq!(row(&producer.hub).activity, Activity::Unknown);
}

/// A report read before the run was found, under a generation the pane has
/// left, for another process, in a managed pane, of a child record or
/// naming another app or none binds nothing.
#[test]
fn an_unbound_status_report_is_rejected() {
    let producer = FakeProducer::new();
    let generation = producer.attach(1);
    let working = report("codex", StatusState::Working);
    assert_eq!(
        producer.status_report(1, generation, 7, &working, 1),
        Err(Rejected::NoRun)
    );

    producer.found(1, generation, "codex", 7).unwrap();
    assert_eq!(
        producer.status_report(1, generation, 8, &working, 1),
        Err(Rejected::IdentityChanged)
    );
    let unbound = [
        report("claude-code", StatusState::Working),
        StatusReport {
            app: None,
            ..working.clone()
        },
        StatusReport {
            id: Some("worker.1".to_owned()),
            ..working.clone()
        },
    ];
    for other in &unbound {
        assert_eq!(
            producer.status_report(1, generation, 7, other, 1),
            Err(Rejected::Unbound),
            "{other:?}"
        );
    }
    assert_eq!(row(&producer.hub), status("codex"));

    let next = producer.exited(1, generation, 7).unwrap();
    let done = report("codex", StatusState::Done);
    assert_eq!(
        producer.status_report(1, generation, 7, &done, 2),
        Err(Rejected::StaleGeneration)
    );
    producer.found(1, next, "codex", 9).unwrap();
    assert_eq!(row(&producer.hub), status("codex"));

    let other = producer.attach(2);
    producer.managed(2);
    assert_eq!(
        producer.status_report(2, other, 7, &working, 1),
        Err(Rejected::Managed)
    );
    assert_eq!(
        producer.status_report(3, generation, 7, &working, 1),
        Err(Rejected::UnknownSession)
    );
}

/// From raw output, whole or split: a query, a child record, another app's
/// report, a malformed one, a title, OSC 9, OSC 777 and a bell give the run
/// nothing; the root report naming its product does.
#[test]
fn only_a_root_report_for_the_product_reaches_the_run_from_raw_output() {
    let noise: &[&[u8]] = &[
        b"\x1b]7501;?\x1b\\",
        b"\x1b]7501;state=working:app=codex:id=worker.1\x1b\\",
        b"\x1b]7501;state=working:app=claude-code\x1b\\",
        b"\x1b]7501;state=working:app=codex:title=\x01\x1b\\",
        b"\x1b]7501;state=busy:app=codex\x1b\\",
        b"\x1b]0;codex is working\x07",
        b"\x1b]9;Approve?\x07",
        b"\x1b]777;notify;codex;Approve?\x07",
        b"\x07",
    ];
    let genuine: &[u8] = b"\x1b]7501;state=blocked:kind=question:app=codex\x1b\\";
    for chunk in [1, 2, 5, 4096] {
        let producer = FakeProducer::new();
        let generation = producer.attach(1);
        producer.found(1, generation, "codex", 7).unwrap();
        let mut scanner = OscScanner::new();
        let mut seq = 0;
        let mut outcomes = Vec::new();
        for bytes in noise.iter().chain([&genuine]) {
            for part in bytes.chunks(chunk) {
                for signal in scanner.feed(part) {
                    if let OscSignal::Status(status) = signal {
                        seq += 1;
                        outcomes.push(producer.status_report(1, generation, 7, &status, seq));
                    }
                }
            }
        }
        assert_eq!(
            outcomes,
            [Err(Rejected::Unbound), Err(Rejected::Unbound), Ok(true)],
            "{chunk}-byte chunks"
        );
        let status = row(&producer.hub);
        assert_eq!(
            (status.activity, status.input_kind),
            (Activity::NeedsInput, Some(InputKind::Question)),
            "{chunk}-byte chunks"
        );
    }
}
