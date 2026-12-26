// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::atomic::{AtomicU8, Ordering};

use tauminus_domain::agent_status::{Activity, HookReport, InputKind, ScreenReport, Stamp};
use tauminus_domain::osc_status::StatusState;
use tauminus_domain::{HostId, RuntimeId, RuntimeInstance, SessionKind, SessionMeta};
use tokio::sync::mpsc;

use super::*;
use crate::SessionConfig;
use crate::ports::{OutputSink, SinkClosed, TerminalEvent, TerminalStream, Terminator};

fn host(name: &str) -> HostRef {
    HostRef::Saved(HostId::parse(name).unwrap())
}

fn key_on(host: &HostRef, n: u8) -> SessionKey {
    SessionKey::new(
        host.clone(),
        RuntimeInstance::plain_agent(&token(n)),
        RuntimeId::parse("pty").unwrap(),
    )
}

fn token(n: u8) -> LaunchToken {
    LaunchToken::from_bytes([n; 16])
}

fn project() -> ProjectId {
    ProjectId::parse("web").unwrap()
}

fn request(on: &HostRef) -> StartRequest {
    StartRequest {
        host: on.clone(),
        cli: AgentCli::ClaudeCode,
        mode: AgentMode::Required,
        args: Vec::new(),
        project: Some(project()),
        folder: Some("/srv/web".into()),
        executable: None,
    }
}

struct World {
    agents: Arc<AgentSessions>,
    sessions: Arc<SessionManager>,
    /// Launch keys count up from 1.
    launches: AtomicU8,
}

fn world() -> World {
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    World {
        agents: Arc::new(AgentSessions::new(Arc::clone(&sessions), || HostTime(7))),
        sessions,
        launches: AtomicU8::new(0),
    }
}

fn row(agents: &AgentSessions, key: &SessionKey) -> AgentRow {
    agents.row(key).unwrap()
}

/// A recorded agent whose stream is not attached yet.
fn start(world: &World, on: &HostRef) -> (SessionKey, AttachSlot) {
    let launch = token(world.launches.fetch_add(1, Ordering::Relaxed) + 1);
    let (key, slot) = world.agents.reserve_plain(on, &launch).unwrap();
    let key = world
        .agents
        .record_plain(request(on), key, launch, None, None)
        .unwrap();
    (key, slot)
}

/// A recorded agent attached to the made-up stream `id`.
fn started(world: &World, on: &HostRef, id: u128) -> SessionKey {
    let (key, slot) = start(world, on);
    world.agents.attach(slot, SessionId::new(id)).unwrap();
    key
}

/// An agent attached to stream `id` that reported itself idle.
fn idle_agent(world: &World, on: &HostRef, id: u128) -> SessionKey {
    let key = started(world, on, id);
    reports(world, id, 1, StatusState::Idle);
    key
}

fn evidence(world: &World, id: u128, evidence: Evidence) {
    let signal = PaneSignal::Evidence {
        evidence,
        rule: None,
    };
    world.agents.pane(SessionId::new(id), &signal).unwrap();
}

fn stamp(seq: u64) -> Stamp {
    Stamp {
        seq,
        at: HostTime(seq),
    }
}

/// A screen rule matched in stream `id`.
fn shows(world: &World, id: u128, seq: u64, report: ScreenReport) {
    evidence(world, id, Evidence::Screen(stamp(seq), report));
}

/// The program in stream `id` reported its state through OSC 7501.
fn reports(world: &World, id: u128, seq: u64, state: StatusState) {
    evidence(world, id, Evidence::Osc7501(stamp(seq), state));
}

/// Output of stream `id` was dropped before the screen model read it.
fn lost_output(world: &World, id: u128) {
    world
        .agents
        .pane(SessionId::new(id), &PaneSignal::Gap)
        .unwrap();
}

#[test]
fn two_starts_in_one_project_are_two_records_and_a_known_launch_is_refused() {
    let world = world();
    let web = host("web");
    let first = started(&world, &web, 1);
    let second = started(&world, &web, 2);
    assert_ne!(first, second);
    assert_eq!(row(&world.agents, &first).agent, Some(token(1)));
    assert_eq!(row(&world.agents, &second).agent, Some(token(2)));

    // A report of one stream changes its own record only.
    shows(&world, 1, 1, ScreenReport::Working);
    assert_eq!(
        row(&world.agents, &first).state.activity(),
        Activity::Working
    );
    assert_eq!(
        row(&world.agents, &second).state.activity(),
        Activity::Starting
    );

    let again = world
        .agents
        .record_plain(request(&web), first, token(1), None, None);
    assert!(matches!(again, Err(AgentError::Duplicate)));
    assert_eq!(world.agents.rows().len(), 2);
}

#[test]
fn a_row_tracks_the_screen_while_its_stream_is_attached_and_names_what_is_not_read() {
    let world = world();
    let web = host("web");
    let key = started(&world, &web, 7);
    let attached = row(&world.agents, &key).tracking;
    assert!(attached.screens);
    assert_eq!(
        attached.describe(),
        "The agent's terminal is read; hook events and process exits are not read"
    );

    world.agents.stream_lost(SessionId::new(7));
    let detached = row(&world.agents, &key).tracking;
    assert!(!detached.screens);
    assert_eq!(
        detached.describe(),
        "Status is read only while the agent's terminal is open; hook events and process exits are not read"
    );
}

#[test]
fn the_row_carries_the_mode_the_agent_was_started_with() {
    let world = world();
    let web = host("web");
    let (key, _slot) = world.agents.reserve_plain(&web, &token(1)).unwrap();
    let key = world
        .agents
        .record_plain(request(&web), key, token(1), None, Some(AgentMode::Yolo))
        .unwrap();
    assert_eq!(row(&world.agents, &key).launch_mode, Some(AgentMode::Yolo));
}

fn open_gate_stream(world: &World, agent: bool) -> (SessionId, mpsc::Sender<TerminalEvent>) {
    let (id, events, _) = gate_stream_with_input(world, agent);
    (id, events)
}

fn gate_stream_with_input(
    world: &World,
    agent: bool,
) -> (
    SessionId,
    mpsc::Sender<TerminalEvent>,
    mpsc::Receiver<crate::ports::TerminalInput>,
) {
    gate_stream_of(
        world,
        SessionMeta {
            agent,
            ..SessionMeta::of(SessionKind::Ssh)
        },
    )
}

fn gate_stream_of(
    world: &World,
    meta: SessionMeta,
) -> (
    SessionId,
    mpsc::Sender<TerminalEvent>,
    mpsc::Receiver<crate::ports::TerminalInput>,
) {
    struct Quiet;
    impl OutputSink for Quiet {
        fn send_output(&self, _: u64, _batch: Vec<u8>) -> Result<(), SinkClosed> {
            Ok(())
        }
        fn send_exit(&self, _code: Option<u32>) {}
    }
    struct Nothing;
    impl Terminator for Nothing {
        fn terminate(&self) {}
    }
    let (input, drain) = mpsc::channel(8);
    let (keep, events) = mpsc::channel(8);
    let stream = TerminalStream {
        input,
        events,
        terminator: Box::new(Nothing),
    };
    let id = world
        .sessions
        .attach(world.sessions.reserve().unwrap(), stream, Quiet, meta);
    (id, keep, drain)
}

#[tokio::test]
async fn project_notes_reach_a_fake_agent_in_one_paste_without_enter() {
    use crate::diff_notes::{DiffNotes, SaveDiffNote};
    use crate::ports::TerminalInput;
    use crate::state::{DiffNoteSideRecord, MemoryStateStore};

    let world = world();
    let web = host("web");
    let (id, _stream, mut receiver) = gate_stream_with_input(&world, true);
    idle_agent(&world, &web, id.get());
    let notes = DiffNotes::new(Arc::new(MemoryStateStore::new()));
    let draft = |path: &str, line, body: &str| SaveDiffNote {
        id: None,
        project_id: "project".into(),
        path: path.into(),
        side: DiffNoteSideRecord::New,
        start_line: line,
        end_line: line,
        quoted: "quoted\x1b[201~\r\nsecond\u{009b}line".into(),
        body: body.into(),
    };
    let first = notes
        .save(draft("src/z.rs", 9, "Review this\r\n"))
        .await
        .unwrap();
    let first_text = "src/z.rs:L9\n> quoted[201~\n> secondline\nReview this";
    let second_text = "src/a.rs:L10\n> quoted[201~\n> secondline\nSecond";
    let third_text = "src/a.rs:L2\n> quoted[201~\n> secondline\nThird";
    for phase in 0..3 {
        let expected = match phase {
            0 => first_text.to_owned(),
            1 => {
                let second = notes.save(draft("src/a.rs", 10, "Second")).await.unwrap();
                let third = notes.save(draft("src/a.rs", 2, "Third")).await.unwrap();
                assert_ne!(first.id, second.id);
                assert_ne!(second.id, third.id);
                format!("{third_text}\n\n{second_text}\n\n{first_text}")
            }
            _ => {
                assert!(
                    notes
                        .delete("project".into(), first.id.clone())
                        .await
                        .unwrap()
                );
                format!("{third_text}\n\n{second_text}")
            }
        };
        let text = notes
            .prepare_send("project")
            .await
            .unwrap()
            .unwrap()
            .payload;
        let writing =
            world
                .agents
                .write_user_send(id, format!("\x1b[200~{text}\x1b[201~"), Vec::new());
        tokio::pin!(writing);
        let message = tokio::select! {
            biased;
            result = &mut writing => panic!("returned before handoff: {result:?}"),
            message = receiver.recv() => message.unwrap(),
        };
        let (message, delivery) = message.split_delivery();
        let delivery = delivery.unwrap();
        assert_eq!(
            delivery.poll_start(|| std::task::Poll::Ready(()), |()| true),
            std::task::Poll::Ready(Some(()))
        );
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(writing.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        delivery.finished();
        assert_eq!(
            message,
            TerminalInput::Text(format!("\x1b[200~{expected}\x1b[201~"))
        );
        writing.await.unwrap().unwrap();
        assert!(receiver.try_recv().is_err());
    }
}

#[tokio::test]
async fn user_send_keeps_diff_notes_when_the_tail_fails() {
    use crate::diff_notes::{DiffNotes, SaveDiffNote};
    use crate::state::{DiffNoteSideRecord, MemoryStateStore};
    use std::task::Poll;

    let world = world();
    let web = host("web");
    let (id, _stream, mut receiver) = gate_stream_with_input(&world, true);
    idle_agent(&world, &web, id.get());
    let notes = DiffNotes::new(Arc::new(MemoryStateStore::new()));
    let saved = notes
        .save(SaveDiffNote {
            id: None,
            project_id: "project".into(),
            path: "src/lib.rs".into(),
            side: DiffNoteSideRecord::New,
            start_line: 1,
            end_line: 1,
            quoted: String::new(),
            body: "Review this".into(),
        })
        .await
        .unwrap();
    let prepared = notes.prepare_send("project").await.unwrap().unwrap();
    let send = async {
        let result = world
            .agents
            .write_user_send(id, prepared.payload, Vec::new())
            .await
            .unwrap();
        if result.is_ok() {
            notes.consume_sent("project", prepared.notes).await.unwrap();
        }
        result
    };
    tokio::pin!(send);
    let message = tokio::select! {
        biased;
        result = &mut send => panic!("returned before handoff: {result:?}"),
        message = receiver.recv() => message.unwrap(),
    };
    let (_, delivery) = message.split_delivery();
    let delivery = delivery.unwrap();
    assert_eq!(
        delivery.poll_start(|| Poll::Ready(1), |count| *count > 0),
        Poll::Ready(Some(1))
    );
    assert!(
        std::future::poll_fn(|cx| Poll::Ready(send.as_mut().poll(cx)))
            .await
            .is_pending()
    );

    delivery.failed_tail();
    let refused = send.await.unwrap_err();
    assert_eq!(refused.skip.refusal, Refusal::PartialWrite);
    assert_eq!(notes.list("project".into()).await.unwrap(), [saved]);
    assert!(receiver.try_recv().is_err());
}

#[tokio::test]
async fn user_send_refuses_unknown_and_waiting_with_no_ticket_or_queued_bytes() {
    let world = world();
    let web = host("web");
    let (id, _stream, mut receiver) = gate_stream_with_input(&world, true);
    for reason in [Refusal::Unknown, Refusal::NeedsInput] {
        if reason == Refusal::NeedsInput {
            idle_agent(&world, &web, id.get());
            reports(
                &world,
                id.get(),
                2,
                StatusState::Blocked(Some(InputKind::Permission)),
            );
        }
        let gated = world.agents.gate_user_send(id).unwrap_err();
        let write = world
            .agents
            .write_user_send(id, "note".into(), Vec::new())
            .await
            .unwrap()
            .unwrap_err();
        assert_eq!(gated.skip.refusal, reason);
        assert_eq!(write, gated);
        assert!(write.confirmation.is_none());
        assert!(receiver.try_recv().is_err());
    }
}

#[tokio::test(start_paused = true)]
async fn context_paste_checks_the_confirmed_session_and_waits_for_the_receiver() {
    use crate::ports::TerminalInput;
    use std::task::Poll;
    let world = world();
    let web = host("web");
    let (id, _stream, mut receiver) = gate_stream_with_input(&world, true);
    let (other, _other_stream, mut other_receiver) = gate_stream_with_input(&world, true);
    idle_agent(&world, &web, id.get());
    idle_agent(&world, &web, other.get());
    reports(
        &world,
        id.get(),
        2,
        StatusState::Blocked(Some(InputKind::Permission)),
    );
    let ticket = world
        .agents
        .gate_context_send(id)
        .unwrap_err()
        .confirmation
        .unwrap();
    let rejected = world
        .agents
        .write_confirmed_user_send(other, "file.txt".into(), &ticket, Vec::new())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(rejected.skip.refusal, Refusal::Changed);
    assert!(other_receiver.try_recv().is_err());

    let (late, ()) = tokio::join!(
        world
            .agents
            .write_confirmed_user_send(id, "file.txt".into(), &ticket, Vec::new()),
        async {
            let (_, delivery) = receiver.recv().await.unwrap().split_delivery();
            tokio::time::advance(HANDOFF + Duration::from_millis(1)).await;
            assert_eq!(
                delivery.unwrap().poll_start::<()>(
                    || panic!("an expired handoff wrote the selected path"),
                    |()| true,
                ),
                Poll::Ready(None),
            );
        },
    );
    assert_eq!(late.unwrap().unwrap_err().skip.refusal, Refusal::Busy);

    let writing =
        world
            .agents
            .write_confirmed_user_send(id, "file.txt".into(), &ticket, Vec::new());
    tokio::pin!(writing);
    let message = tokio::select! {
        biased;
        result = &mut writing => panic!("returned before handoff: {result:?}"),
        message = receiver.recv() => message.unwrap(),
    };
    let (content, delivery) = message.split_delivery();
    assert_eq!(content, TerminalInput::Text("file.txt".into()));
    let delivery = delivery.unwrap();
    assert_eq!(
        delivery.poll_start(|| Poll::Ready(()), |()| true),
        Poll::Ready(Some(()))
    );
    delivery.finished();
    writing.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_user_send_refuses_a_prompt_that_arrives_before_the_writer() {
    let world = world();
    let web = host("web");
    let (id, _stream, mut receiver) = gate_stream_with_input(&world, true);
    idle_agent(&world, &web, id.get());
    let writing = world.agents.write_user_send(id, "note".into(), Vec::new());
    tokio::pin!(writing);
    let message = tokio::select! {
        biased;
        result = &mut writing => panic!("returned before handoff: {result:?}"),
        message = receiver.recv() => message.unwrap(),
    };
    reports(
        &world,
        id.get(),
        2,
        StatusState::Blocked(Some(InputKind::Permission)),
    );
    let (_, delivery) = message.split_delivery();
    assert_eq!(
        delivery
            .unwrap()
            .poll_start::<()>(|| panic!("a user send reached the prompt"), |()| true),
        std::task::Poll::Ready(None)
    );
    let refused = writing.await.unwrap().unwrap_err();
    assert_eq!(refused.skip.refusal, Refusal::NeedsInput);
    assert!(refused.confirmation.is_none());
}

#[tokio::test]
async fn the_gate_refuses_a_needs_input_target_and_returns_it_in_the_skipped_list() {
    let world = world();
    let web = host("web");
    let (id1, _one) = open_gate_stream(&world, true);
    let (id2, _two) = open_gate_stream(&world, true);
    let idle = idle_agent(&world, &web, id1.get());
    let waiting = idle_agent(&world, &web, id2.get());
    reports(
        &world,
        id2.get(),
        2,
        StatusState::Blocked(Some(InputKind::Permission)),
    );
    // A stream that shows no agent is no business of the gate.
    let (plain, _keep) = open_gate_stream(&world, false);

    let gated = world.agents.gate(&[id1, id2, plain]);

    assert_eq!(gated.allowed, [plain]);
    assert_eq!(
        gated.skipped,
        [
            GateSkip {
                id: id1,
                key: Some(idle.clone()),
                refusal: Refusal::Advisory
            },
            GateSkip {
                id: id2,
                key: Some(waiting),
                refusal: Refusal::NeedsInput,
            }
        ]
    );
    assert_eq!(row(&world.agents, &idle).state.activity(), Activity::Idle);
}

#[tokio::test]
async fn the_gate_refuses_unknown_and_stale_targets_with_distinct_reasons() {
    let world = world();
    let (web, bare) = (host("web"), host("bare"));
    let (id1, _one) = open_gate_stream(&world, true);
    let (id2, _two) = open_gate_stream(&world, true);
    let (id3, _three) = open_gate_stream(&world, true);
    let fresh = idle_agent(&world, &web, id1.get());
    let stale = idle_agent(&world, &web, id2.get());
    lost_output(&world, id2.get());
    let unknown = started(&world, &bare, id3.get());
    reports(&world, id3.get(), 1, StatusState::Working);
    // The program withdrew its status.
    reports(&world, id3.get(), 2, StatusState::Clear);

    let gated = world.agents.gate(&[id1, id2, id3]);

    assert_eq!(gated.allowed, Vec::<SessionId>::new());
    let reasons: Vec<_> = gated
        .skipped
        .iter()
        .map(|skip| (skip.key.clone().unwrap(), skip.refusal))
        .collect();
    assert_eq!(
        reasons,
        [
            (fresh, Refusal::Advisory),
            (stale, Refusal::Stale),
            (unknown, Refusal::Unknown)
        ]
    );
    assert_ne!(Refusal::Stale.reason(), Refusal::Unknown.reason());

    // A lost connection leaves the pane no agent to write to.
    world.agents.stream_lost(id1);
    let gated = world.agents.gate(&[id1]);
    assert_eq!(gated.skipped[0].refusal, Refusal::Unknown);
}

#[tokio::test]
async fn an_agent_pane_with_no_record_is_refused_as_unknown() {
    let world = world();
    let (agent_pane, _keep_agent) = open_gate_stream(&world, true);
    let (plain, _keep_plain) = open_gate_stream(&world, false);

    let gated = world.agents.gate(&[agent_pane, plain]);

    assert_eq!(gated.allowed, [plain]);
    assert_eq!(
        gated.skipped,
        [GateSkip {
            id: agent_pane,
            key: None,
            refusal: Refusal::Unknown,
        }]
    );
}

#[tokio::test]
async fn an_automatic_interrupt_never_waits_for_queue_space() {
    let world = world();
    let (id, _keep, mut receiver) = gate_stream_with_input(&world, false);
    world
        .sessions
        .write_text(id, "in flight".into())
        .await
        .unwrap();
    let active = receiver.recv().await.unwrap().at_writer().unwrap();
    assert_eq!(
        world
            .agents
            .write_input(id, "\u{3}".into(), None, Vec::new())
            .await
            .unwrap()
            .unwrap_err()
            .skip
            .refusal,
        Refusal::Busy
    );
    world
        .sessions
        .write_text(id, "queued".into())
        .await
        .unwrap();
    drop(active);
    assert_eq!(
        world
            .agents
            .write_input(id, "\u{3}".into(), None, Vec::new())
            .await
            .unwrap()
            .unwrap_err()
            .skip
            .refusal,
        Refusal::Busy
    );
    drop(receiver.recv().await.unwrap().at_writer().unwrap());
    for _ in 0..receiver.capacity() {
        world
            .sessions
            .write_text(id, "manual".into())
            .await
            .unwrap();
    }
    let skipped = world
        .agents
        .write_input(id, "\u{3}".into(), None, Vec::new())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(skipped.skip.refusal, Refusal::Busy);
    while let Ok(input) = receiver.try_recv() {
        assert!(
            matches!(input.at_writer().unwrap().0, crate::ports::TerminalInput::Text(s) if s == "manual")
        );
    }
    let (result, input) = tokio::join!(
        world
            .agents
            .write_input(id, "\u{3}".into(), None, Vec::new()),
        async { receiver.recv().await.unwrap().at_writer().unwrap().0 }
    );
    assert_eq!(result.unwrap(), Ok(()));
    assert!(matches!(input, crate::ports::TerminalInput::Text(s) if s == "\u{3}"));
}

#[tokio::test]
async fn a_fresh_same_kind_prompt_after_a_gap_refuses_the_old_confirmation() {
    let world = world();
    let web = host("web");
    let (id, _stream, mut input) = gate_stream_with_input(&world, true);
    started(&world, &web, id.get());
    shows(&world, id.get(), 1, ScreenReport::Idle);
    let prompt = ScreenReport::NeedsInput(Some(InputKind::Permission));
    shows(&world, id.get(), 2, prompt);
    let old = world
        .agents
        .gate_input(id, None)
        .unwrap_err()
        .confirmation
        .unwrap();
    lost_output(&world, id.get());
    shows(&world, id.get(), 4, prompt);
    let refused = world.agents.gate_input(id, Some(&old)).unwrap_err();
    assert_eq!(refused.skip.refusal, Refusal::Changed);
    assert_ne!(refused.confirmation.unwrap(), old);
    assert!(input.try_recv().is_err());
}

#[tokio::test]
async fn a_confirmed_answer_refuses_a_new_prompt_at_the_writer() {
    let world = world();
    let web = host("web");
    let (id, _stream, mut input) = gate_stream_with_input(&world, true);
    idle_agent(&world, &web, id.get());
    let prompt = StatusState::Blocked(Some(InputKind::Permission));
    reports(&world, id.get(), 2, prompt);
    let offer = offered(&world, id);
    let writing = world
        .agents
        .write_input(id, "old answer".into(), Some(&offer), Vec::new());
    tokio::pin!(writing);
    let answer = tokio::select! {
        biased;
        result = &mut writing => panic!("returned before handoff: {result:?}"),
        message = input.recv() => message.unwrap(),
    };
    let (_, delivery) = answer.split_delivery();
    let delivery = delivery.unwrap();
    // The prompt changes after admission and before the writer's handoff,
    // which decides under the record lock.
    reports(&world, id.get(), 3, StatusState::Working);
    reports(&world, id.get(), 4, prompt);
    assert_eq!(
        delivery.poll_start::<()>(|| panic!("old answer reached the writer"), |()| true),
        std::task::Poll::Ready(None)
    );
    assert_eq!(
        writing.await.unwrap().unwrap_err().skip.refusal,
        Refusal::Changed
    );
    assert!(input.try_recv().is_err());
}

#[tokio::test]
async fn a_write_its_transport_cannot_take_at_once_is_busy_and_never_sent_later() {
    let world = world();
    let (id, _keep, mut receiver) = gate_stream_with_input(&world, false);
    let writing = world
        .agents
        .write_input(id, "make deploy\r".into(), None, Vec::new());
    tokio::pin!(writing);
    let message = tokio::select! {
        biased;
        result = &mut writing => panic!("returned before handoff: {result:?}"),
        message = receiver.recv() => message.unwrap(),
    };
    let (_, delivery) = message.split_delivery();
    let delivery = delivery.unwrap();
    assert_eq!(
        delivery.poll_start(|| std::task::Poll::<()>::Pending, |()| false),
        std::task::Poll::Ready(None)
    );
    assert_eq!(
        writing.await.unwrap().unwrap_err().skip.refusal,
        Refusal::Busy
    );
    // The transport becomes ready: the write was refused and stays so.
    assert_eq!(
        delivery.poll_start::<()>(|| panic!("a busy write reached the writer"), |()| true),
        std::task::Poll::Ready(None)
    );
    assert!(!delivery.begin());
}

/// Waits until the session's kept output ends with `text`.
async fn shown(world: &World, id: SessionId, text: &[u8]) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !world.sessions.tail(id).unwrap().0.ends_with(text) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the output reached the session tail");
}

/// A write admitted while `prompt` comes in on its way to the writer.
async fn write_while_shown(prompt: &'static [u8]) -> (Result<(), Refusal>, bool) {
    let world = world();
    let (id, output, mut receiver) = gate_stream_with_input(&world, false);
    let (result, written) = tokio::join!(
        world
            .agents
            .write_input(id, "ls\r".into(), None, Vec::new()),
        async {
            let message = receiver.recv().await.unwrap();
            output
                .send(TerminalEvent::Output(prompt.to_vec()))
                .await
                .unwrap();
            shown(&world, id, prompt).await;
            // Dropped after the first write when it is let out: reported sent.
            message.at_writer().is_some()
        }
    );
    (
        result.unwrap().map_err(|refused| refused.skip.refusal),
        written,
    )
}

#[tokio::test]
async fn a_secret_prompt_that_arrives_before_the_writer_decides_refuses_the_write() {
    for prompt in [
        &b"$ sudo -v\r\n[sudo] password for ops: "[..],
        b"$ su -\r\nPassword: ",
        b"login: ops\r\nPassword:",
        b"$ mysql -u root -p\r\nEnter password: ",
        b"Enter passphrase for key '/home/ops/.ssh/id_ed25519': ",
    ] {
        assert_eq!(
            write_while_shown(prompt).await,
            (Err(Refusal::SecretPrompt), false),
            "{}",
            String::from_utf8_lossy(prompt)
        );
    }
}

#[tokio::test]
async fn an_active_file_offer_reports_why_an_automatic_interrupt_was_skipped() {
    #[derive(Debug, Default)]
    struct Offers(tokio::sync::Notify);

    impl crate::ports::TransferHost for Offers {
        fn offered(
            &self,
            _: SessionId,
            _: u64,
            _: tauminus_domain::Wants,
            _: crate::ports::TransferKind,
        ) {
            self.0.notify_one();
        }
        fn event(&self, _: SessionId, _: crate::ports::TransferEvent) {}
    }

    let world = world();
    let offers = Arc::new(Offers::default());
    world.sessions.set_transfer_host(offers.clone());
    let (id, output, mut input) = gate_stream_of(
        &world,
        SessionMeta {
            transfers: true,
            ..SessionMeta::of(SessionKind::Ssh)
        },
    );
    output
        .send(TerminalEvent::Output(
            b"rz\r**\x18B00000000000000\r\x8a\x11".to_vec(),
        ))
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(2), offers.0.notified())
        .await
        .unwrap();
    let offer = world.sessions.waiting_offer(id).unwrap().unwrap();
    let refused = world
        .agents
        .write_input(id, "\u{3}".into(), None, vec![])
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.skip.refusal, Refusal::Transferring);
    assert!(input.try_recv().is_err());
    assert_eq!(world.sessions.waiting_offer(id).unwrap(), Some(offer));
}

#[tokio::test]
async fn a_serial_line_under_xon_xoff_takes_no_automatic_input() {
    // The device can send XOFF with nothing queued and show a sign-in
    // prompt before XON: a write taken then would land there.
    let world = world();
    let (paced, _keep, mut input) = gate_stream_of(
        &world,
        SessionMeta {
            software_flow: true,
            ..SessionMeta::of(SessionKind::Serial)
        },
    );
    let (plain, _plain_keep, _plain_input) =
        gate_stream_of(&world, SessionMeta::of(SessionKind::Serial));
    let gated = world.agents.gate(&[paced, plain]);
    assert_eq!(gated.allowed, [plain]);
    assert_eq!(
        gated.skipped.iter().map(|s| s.refusal).collect::<Vec<_>>(),
        [Refusal::SoftwareFlow]
    );
    let refused = world
        .agents
        .write_input(paced, "ls\r".into(), None, Vec::new())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.skip.refusal, Refusal::SoftwareFlow);
    assert!(input.try_recv().is_err(), "nothing reached the writer");
}

fn guard(session: SessionId, epoch: u64, seen: Option<u64>) -> InputGuard {
    InputGuard {
        session,
        epoch,
        seen,
    }
}

/// A broadcast write to `peer`, decided at the epochs given and at the
/// source output `seen`, whose writer becomes ready after `change` runs.
async fn write_after(
    world: &World,
    peer: SessionId,
    receiver: &mut mpsc::Receiver<crate::ports::TerminalInput>,
    guards: Vec<InputGuard>,
    change: impl AsyncFnOnce(),
) -> (Result<(), Refusal>, bool) {
    let writing = world
        .agents
        .write_input(peer, "eckout ".into(), None, guards);
    tokio::pin!(writing);
    let message = tokio::select! {
        biased;
        result = &mut writing => panic!("returned before handoff: {result:?}"),
        message = receiver.recv() => message.unwrap(),
    };
    change().await;
    let (_, delivery) = message.split_delivery();
    let sent = delivery
        .unwrap()
        .poll_start::<()>(|| std::task::Poll::Ready(()), |()| true)
        == std::task::Poll::Ready(Some(()));
    (
        writing
            .await
            .unwrap()
            .map_err(|refused| refused.skip.refusal),
        sent,
    )
}

#[tokio::test]
async fn a_pane_that_leaves_the_broadcast_before_its_writer_is_ready_takes_nothing() {
    let world = world();
    let (source, _source_output, _source_input) = gate_stream_with_input(&world, false);
    let (peer, _peer_output, mut receiver) = gate_stream_with_input(&world, false);
    world.agents.input_changed(peer, 1);
    world.agents.input_changed(source, 4);
    let guards = vec![guard(peer, 1, None), guard(source, 4, None)];
    // The peer leaves after the view asked and before its writer is ready.
    let left = write_after(&world, peer, &mut receiver, guards.clone(), async || {
        world.agents.input_changed(peer, 2);
    })
    .await;
    assert_eq!(left, (Err(Refusal::Retargeted), false));
    // So does the source's own change.
    let guards = vec![guard(peer, 2, None), guard(source, 4, None)];
    let source_changed = write_after(&world, peer, &mut receiver, guards, async || {
        world.agents.input_changed(source, 5);
    })
    .await;
    assert_eq!(source_changed, (Err(Refusal::Retargeted), false));
    // A late report of an older epoch changes nothing.
    world.agents.input_changed(peer, 1);
    let guards = vec![guard(peer, 2, None), guard(source, 5, None)];
    assert_eq!(
        write_after(&world, peer, &mut receiver, guards, async || {}).await,
        (Ok(()), true)
    );
}

#[tokio::test]
async fn a_write_carries_its_epoch_ahead_of_the_view_report() {
    let world = world();
    let (peer, _keep, mut receiver) = gate_stream_with_input(&world, false);
    // The view changed to epoch 3 and decided there; its report is late.
    assert_eq!(
        write_after(
            &world,
            peer,
            &mut receiver,
            vec![guard(peer, 3, None)],
            async || {}
        )
        .await,
        (Ok(()), true)
    );
    // A write decided before that change now finds it.
    let refused = world
        .agents
        .write_input(peer, "ls\r".into(), None, vec![guard(peer, 2, None)])
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(refused.skip.refusal, Refusal::Retargeted);
    assert!(receiver.try_recv().is_err(), "nothing reached the writer");
}

#[tokio::test]
async fn a_sign_in_prompt_on_the_broadcast_source_refuses_the_peer_write_before_the_view_catches_up()
 {
    let world = world();
    let (source, output, _source_input) = gate_stream_with_input(&world, false);
    let (peer, _peer_output, mut receiver) = gate_stream_with_input(&world, false);
    let result = write_after(
        &world,
        peer,
        &mut receiver,
        vec![guard(peer, 1, None), guard(source, 1, None)],
        async || {
            output
                .send(TerminalEvent::Output(b"Password: ".to_vec()))
                .await
                .unwrap();
            shown(&world, source, b"Password: ").await;
        },
    )
    .await;
    assert_eq!(result, (Err(Refusal::SecretPrompt), false));
}

#[tokio::test]
async fn editing_the_completion_prefix_after_admission_refuses_the_suffix() {
    for on_source in [true, false] {
        let world = world();
        let (source, output, mut source_input) = gate_stream_with_input(&world, false);
        let (peer, _peer_output, mut peer_input) = gate_stream_with_input(&world, false);
        output
            .send(TerminalEvent::Output(b"$ git ch".to_vec()))
            .await
            .unwrap();
        shown(&world, source, b"$ git ch").await;
        let seen = world.sessions.received(source).unwrap();
        let (target, input) = if on_source {
            (source, &mut source_input)
        } else {
            (peer, &mut peer_input)
        };
        let result = write_after(
            &world,
            target,
            input,
            vec![guard(source, 0, Some(seen))],
            async || {
                output
                    .send(TerminalEvent::Output(b"x".to_vec()))
                    .await
                    .unwrap();
                shown(&world, source, b"x").await;
            },
        )
        .await;
        assert_eq!(
            result,
            (Err(Refusal::PromptMoved), false),
            "source write: {on_source}"
        );
    }
}

#[tokio::test]
async fn a_source_prompt_that_moves_on_before_the_writer_is_ready_refuses_the_write() {
    let world = world();
    let (source, output, _source_input) = gate_stream_with_input(&world, false);
    let (peer, _peer_output, mut receiver) = gate_stream_with_input(&world, false);
    output
        .send(TerminalEvent::Output(b"$ git ch".to_vec()))
        .await
        .unwrap();
    shown(&world, source, b"$ git ch").await;
    let seen = world.sessions.received(source).unwrap();
    // The echo of the accepted suffix keeps the prompt.
    let echoed = write_after(
        &world,
        peer,
        &mut receiver,
        vec![guard(source, 0, Some(seen))],
        async || {
            output
                .send(TerminalEvent::Output(b"eckout ".to_vec()))
                .await
                .unwrap();
            shown(&world, source, b"eckout ").await;
        },
    )
    .await;
    assert_eq!(echoed, (Ok(()), true));
    // Cursor visibility and color after the host echoed the suffix leave
    // the accepted line alone.
    assert_eq!(
        write_after(
            &world,
            peer,
            &mut receiver,
            vec![guard(source, 0, Some(seen))],
            async || {
                let cursor = b"\x1b[?25l\x1b[0m\x1b[?25h";
                output
                    .send(TerminalEvent::Output(cursor.to_vec()))
                    .await
                    .unwrap();
                shown(&world, source, cursor).await;
            }
        )
        .await,
        (Ok(()), true)
    );
    // A new prompt after the view asked.
    let moved = write_after(
        &world,
        peer,
        &mut receiver,
        vec![guard(source, 0, Some(seen))],
        async || {
            output
                .send(TerminalEvent::Output(b"\r\n$ ".to_vec()))
                .await
                .unwrap();
            shown(&world, source, b"\r\n$ ").await;
        },
    )
    .await;
    assert_eq!(moved, (Err(Refusal::PromptMoved), false));
}

#[tokio::test]
async fn output_that_asks_for_no_secret_lets_the_write_out() {
    assert_eq!(
        write_while_shown(b"$ echo password for ops:\r\npassword for ops:\r\n$ ").await,
        (Ok(()), true)
    );
}

#[tokio::test]
async fn a_write_that_reaches_its_writer_late_is_busy() {
    tokio::time::pause();
    let world = world();
    let (id, _keep, mut receiver) = gate_stream_with_input(&world, false);
    let (result, ()) = tokio::join!(
        world
            .agents
            .write_input(id, "ls\r".into(), None, Vec::new()),
        async {
            let message = receiver.recv().await.unwrap();
            tokio::time::advance(HANDOFF + Duration::from_millis(1)).await;
            assert!(message.at_writer().is_none(), "refused at the writer");
        }
    );
    assert_eq!(result.unwrap().unwrap_err().skip.refusal, Refusal::Busy);
}

#[tokio::test]
async fn a_busy_confirmed_answer_keeps_its_confirmation_for_one_retry() {
    let world = world();
    let web = host("web");
    let (id, _stream, mut input) = gate_stream_with_input(&world, true);
    idle_agent(&world, &web, id.get());
    reports(
        &world,
        id.get(),
        2,
        StatusState::Blocked(Some(InputKind::Permission)),
    );
    let offer = offered(&world, id);
    // A manual key is still being written: the answer does not queue
    // behind it.
    world
        .sessions
        .write_text(id, "manual".into())
        .await
        .unwrap();
    let prior = input.recv().await.unwrap().at_writer().unwrap();
    let busy = world
        .agents
        .write_input(id, "yes\r".into(), Some(&offer), Vec::new())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(busy.skip.refusal, Refusal::Busy);
    drop(prior);
    // Nor at a transport that cannot take it now.
    let (result, ()) = tokio::join!(
        world
            .agents
            .write_input(id, "yes\r".into(), Some(&offer), Vec::new()),
        async {
            let (_, delivery) = input.recv().await.unwrap().split_delivery();
            let refused = delivery
                .unwrap()
                .poll_start(|| std::task::Poll::<()>::Pending, |()| false);
            assert_eq!(refused, std::task::Poll::Ready(None));
        }
    );
    assert_eq!(result.unwrap().unwrap_err().skip.refusal, Refusal::Busy);
    assert_eq!(world.agents.gate_input(id, Some(&offer)), Ok(()));
    // A writer can be ready without sending a byte. Its error still
    // reaches the adapter and the same live prompt can be retried.
    for attempt in [Ok(0usize), Err(())] {
        let (result, first) = tokio::join!(
            world
                .agents
                .write_input(id, "yes\r".into(), Some(&offer), Vec::new()),
            async {
                let (_, delivery) = input.recv().await.unwrap().split_delivery();
                delivery.unwrap().poll_start(
                    || std::task::Poll::Ready(attempt),
                    |n| matches!(n, Ok(n) if *n > 0),
                )
            }
        );
        assert_eq!(first, std::task::Poll::Ready(Some(attempt)));
        assert_eq!(result.unwrap().unwrap_err().skip.refusal, Refusal::Failed);
        assert_eq!(world.agents.gate_input(id, Some(&offer)), Ok(()));
    }
    let (result, sent) = tokio::join!(
        world
            .agents
            .write_input(id, "yes\r".into(), Some(&offer), Vec::new()),
        async { input.recv().await.unwrap().at_writer().unwrap().0 }
    );
    assert_eq!(result.unwrap(), Ok(()));
    assert!(matches!(sent, crate::ports::TerminalInput::Text(s) if s == "yes\r"));
    assert_eq!(refusal_with(&world, id, &offer), Refusal::Changed);
}

/// The confirmation offered for `id`'s current prompt.
fn offered(world: &World, id: SessionId) -> InputConfirmation {
    world
        .agents
        .gate_input(id, None)
        .unwrap_err()
        .confirmation
        .unwrap()
}

/// Why `id` refuses input confirmed with `offer`.
fn refusal_with(world: &World, id: SessionId, offer: &InputConfirmation) -> Refusal {
    world
        .agents
        .gate_input(id, Some(offer))
        .unwrap_err()
        .skip
        .refusal
}

#[tokio::test(start_paused = true)]
async fn a_confirmation_allows_exactly_one_send_to_that_session() {
    let world = world();
    let web = host("web");
    let (first, _one, mut receiver) = gate_stream_with_input(&world, true);
    let (second, _two) = open_gate_stream(&world, true);
    let waiting = idle_agent(&world, &web, first.get());
    let _other = idle_agent(&world, &web, second.get());
    assert!(
        world
            .agents
            .gate_input(first, None)
            .unwrap_err()
            .confirmation
            .is_none()
    );
    reports(
        &world,
        first.get(),
        2,
        StatusState::Blocked(Some(InputKind::Permission)),
    );
    let offer = offered(&world, first);
    assert_eq!(offer.key, waiting);
    let blocked = world
        .agents
        .write_input(first, "unexpected".into(), None, Vec::new())
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(blocked.skip.refusal, Refusal::NeedsInput);
    assert!(receiver.try_recv().is_err());
    assert_eq!(refusal_with(&world, second, &offer), Refusal::Changed);
    assert_eq!(world.agents.gate_input(first, Some(&offer)), Ok(()));
    // Concurrent callers race the same offer; only one may enqueue.
    let (left, right, input) = tokio::join!(
        world
            .agents
            .write_input(first, "one".into(), Some(&offer), Vec::new()),
        world
            .agents
            .write_input(first, "two".into(), Some(&offer), Vec::new()),
        async { receiver.recv().await.unwrap().at_writer().unwrap().0 }
    );
    assert_ne!(left.unwrap().is_ok(), right.unwrap().is_ok());
    assert!(matches!(input, crate::ports::TerminalInput::Text(_)));
    assert!(receiver.try_recv().is_err());
    assert_eq!(refusal_with(&world, first, &offer), Refusal::Changed);
    let next = offered(&world, first);
    reports(&world, first.get(), 3, StatusState::Working);
    let changed = world.agents.gate_input(first, Some(&next)).unwrap_err();
    assert_eq!(changed.skip.refusal, Refusal::Changed);
    assert!(changed.confirmation.is_none());
    reports(&world, first.get(), 4, StatusState::Blocked(None));
    let question = offered(&world, first);
    reports(
        &world,
        first.get(),
        5,
        StatusState::Blocked(Some(InputKind::Permission)),
    );
    let changed = world
        .agents
        .write_input(first, "outdated".into(), Some(&question), Vec::new())
        .await
        .unwrap()
        .unwrap_err();
    assert!(receiver.try_recv().is_err());
    assert_eq!(changed.skip.refusal, Refusal::Changed);
    let latest = changed.confirmation.unwrap();
    lost_output(&world, first.get());
    let stale = world.agents.gate_input(first, Some(&latest)).unwrap_err();
    assert_eq!(stale.skip.refusal, Refusal::Changed);
    assert!(stale.confirmation.is_none());
    world.sessions.close(first).unwrap();
    assert_eq!(refusal_with(&world, first, &latest), Refusal::Gone);
}

#[tokio::test]
async fn cancel_publishes_the_first_new_confirmation_even_if_the_status_repeats() {
    let world = world();
    let web = host("web");
    let (id, _stream, mut input) = gate_stream_with_input(&world, true);
    let key = idle_agent(&world, &web, id.get());
    reports(&world, id.get(), 2, StatusState::Working);
    let mut list = world.agents.subscribe();
    assert!(matches!(list.next().await, Some(ListEvent::Rows(_))));
    let (sent, _) = tokio::join!(world.agents.cancel(&key), async {
        input.recv().await.unwrap().at_writer().unwrap().0
    });
    sent.unwrap();
    // The report from before the Cancel, again: the list hears of no fresh one.
    reports(&world, id.get(), 2, StatusState::Working);
    let Some(ListEvent::Change(AgentChange::Row(old, _))) = list.next().await else {
        panic!("expected the old report");
    };
    assert_eq!(old.cancel_report, 0);
    reports(&world, id.get(), 3, StatusState::Working);
    let Some(ListEvent::Change(AgentChange::Row(confirmed, _))) = list.next().await else {
        panic!("expected a fresh report after Cancel");
    };
    assert_eq!(confirmed.cancel_report, 1);
    assert_eq!(confirmed.state.activity(), Activity::Working);
    reports(&world, id.get(), 4, StatusState::Working);
    assert_eq!(row(&world.agents, &key).cancel_report, 1);
}

#[tokio::test]
async fn attention_edges_travel_with_the_published_row_and_never_replay_on_subscribe() {
    async fn next_edge(stream: &mut AgentList) -> Option<Notice> {
        let Some(ListEvent::Change(AgentChange::Row(_, edge))) = stream.next().await else {
            panic!("expected a live row");
        };
        edge
    }

    let world = world();
    let web = host("web");
    let key = idle_agent(&world, &web, 1);
    let mut stream = world.agents.subscribe();
    assert!(matches!(stream.next().await, Some(ListEvent::Rows(_))));

    reports(&world, 1, 2, StatusState::Working);
    assert_eq!(next_edge(&mut stream).await, None);
    reports(&world, 1, 3, StatusState::Error);
    assert_eq!(next_edge(&mut stream).await, Some(Notice::Failed));
    let mut late = world.agents.subscribe();
    let Some(ListEvent::Rows(rows)) = late.next().await else {
        panic!("expected baseline")
    };
    assert!(rows[0].unseen);

    let mut failed = rows[0].clone();
    let observation = AttentionObservation::from(&failed);
    for (desktop, phone, expected) in [
        (false, false, None),
        (true, false, Some(Notice::Failed)),
        (false, true, Some(Notice::Failed)),
    ] {
        failed.unseen = desktop;
        failed.phone_unseen = phone;
        assert_eq!(observation.edge(None, &failed), expected);
    }

    // A seen update and a working row can still carry the last failed result.
    world.agents.seen(&key).unwrap();
    assert_eq!(next_edge(&mut stream).await, None);
    reports(&world, 1, 4, StatusState::Working);
    assert_eq!(next_edge(&mut stream).await, None);
}

#[tokio::test]
async fn a_question_changed_at_the_same_host_time_has_a_new_attention_edge() {
    let world = world();
    started(&world, &host("web"), 1);
    let mut list = world.agents.subscribe();
    assert!(matches!(list.next().await, Some(ListEvent::Rows(_))));
    for (seq, text, keys) in [
        (1, "First?", vec![]),
        (2, "Second?", vec![]),
        (3, "Second?", vec![('y', "Yes".into())]),
    ] {
        let question = tauminus_domain::osc_status::AgentQuestion {
            text: text.into(),
            keys,
        };
        world
            .agents
            .pane(
                SessionId::new(1),
                &PaneSignal::Question {
                    evidence: Evidence::Osc7501(
                        Stamp {
                            seq,
                            at: HostTime(100),
                        },
                        StatusState::Blocked(Some(InputKind::Question)),
                    ),
                    question: question.clone(),
                },
            )
            .unwrap();
        let Some(ListEvent::Change(AgentChange::Row(row, edge))) = list.next().await else {
            panic!("expected question change");
        };
        assert_eq!(row.question, Some((HostTime(100), question)));
        assert_eq!(edge, Some(Notice::NeedsInput));
    }
}

#[tokio::test]
async fn the_list_streams_every_row_then_one_change_per_update() {
    let world = world();
    let web = host("web");
    let first = idle_agent(&world, &web, 1);
    let mut list = world.agents.subscribe();
    let Some(ListEvent::Rows(rows)) = list.next().await else {
        panic!("rows first");
    };
    assert_eq!(rows.len(), 1);

    reports(&world, 1, 2, StatusState::Working);
    let Some(ListEvent::Change(AgentChange::Row(row, _))) = list.next().await else {
        panic!("a change");
    };
    assert_eq!(row.key, first);
    assert_eq!(row.state.activity(), Activity::Working);

    world.agents.remove(&first).unwrap();
    assert_eq!(
        list.next().await,
        Some(ListEvent::Change(AgentChange::Removed(first)))
    );

    // A subscriber far behind gets every row again.
    let second = start(&world, &web).0;
    for _ in 0..=CHANGES {
        world.agents.seen(&second).unwrap();
    }
    let Some(ListEvent::Rows(rows)) = list.next().await else {
        panic!("rows again");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, second);
}

#[tokio::test]
async fn a_finished_turn_is_unseen_until_this_device_shows_it() {
    let world = world();
    let web = host("web");
    let key = idle_agent(&world, &web, 1);
    reports(&world, 1, 2, StatusState::Working);
    reports(&world, 1, 3, StatusState::Done);
    assert!(row(&world.agents, &key).unseen);
    let serial = row(&world.agents, &key).state.result_serial();
    assert!(
        !world
            .agents
            .seen_on(&key, crate::state::DeviceClass::Phone, Some(serial - 1))
            .unwrap()
    );
    assert!(row(&world.agents, &key).phone_unseen);
    assert!(
        world
            .agents
            .seen_on(&key, crate::state::DeviceClass::Phone, Some(serial))
            .unwrap()
    );
    assert!(!row(&world.agents, &key).phone_unseen);
    assert!(row(&world.agents, &key).unseen);
    world.agents.seen(&key).unwrap();
    assert!(!row(&world.agents, &key).unseen);
}

/// The start order is given once, when a record is made: it rises with each
/// record, a snapshot of the rows (a map, in no set order) carries it, and
/// nothing that changes a row moves it. A record made after one went takes a
/// number past every earlier one.
#[tokio::test]
async fn the_start_order_rises_with_each_record_and_never_changes() {
    let world = world();
    let web = host("web");
    let keys: Vec<_> = (1..=5).map(|id| started(&world, &web, id)).collect();
    let order_of = |key: &SessionKey| row(&world.agents, key).order;
    let made: Vec<_> = keys.iter().map(order_of).collect();
    assert!(made.windows(2).all(|pair| pair[0] < pair[1]), "{made:?}");
    // Sorting a snapshot by it gives the order the sessions started in,
    // whatever order the map hands the rows out in.
    let mut rows = world.agents.rows();
    rows.sort_by(|a, b| a.order.cmp(&b.order));
    let sorted: Vec<SessionKey> = rows.into_iter().map(|row| row.key).collect();
    assert_eq!(sorted, keys);

    // Evidence, a seen and a stale mark change the row, not its order.
    shows(&world, 2, 1, ScreenReport::Working);
    world.agents.seen(&keys[1]).unwrap();
    lost_output(&world, 4);
    let after: Vec<_> = keys.iter().map(order_of).collect();
    assert_eq!(after, made);

    // A record that goes leaves a gap; the next one is newer than every other.
    world.agents.remove(&keys[0]).unwrap();
    let next = started(&world, &web, 6);
    assert!(order_of(&next) > made[4]);
    assert_eq!(
        keys[1..].iter().map(order_of).collect::<Vec<_>>(),
        made[1..]
    );
}

#[tokio::test]
async fn cancel_requires_a_current_active_task() {
    let world = world();
    let web = host("web");
    let (id, _stream, mut input) = gate_stream_with_input(&world, true);
    let key = started(&world, &web, id.get());
    let mut cancels = async || {
        tokio::select! {
            biased;
            result = world.agents.cancel(&key) => result.is_ok(),
            Some(message) = input.recv() => message.at_writer().is_some(),
        }
    };
    assert_eq!(
        row(&world.agents, &key).state.activity(),
        Activity::Starting
    );
    assert!(cancels().await);
    shows(&world, id.get(), 1, ScreenReport::Working);
    assert!(cancels().await);
    shows(&world, id.get(), 2, ScreenReport::NeedsInput(None));
    assert!(cancels().await);
    shows(&world, id.get(), 3, ScreenReport::Idle);
    assert!(!cancels().await);
    shows(&world, id.get(), 4, ScreenReport::Working);
    world.agents.stream_lost(id);
    assert!(!cancels().await);
}

#[tokio::test]
async fn a_key_with_a_record_is_an_agent_session_and_one_without_is_not() {
    let world = world();
    let web = host("web");
    let (key, _slot) = start(&world, &web);
    assert!(world.agents.is_agent(&key));
    assert!(!world.agents.is_agent(&key_on(&web, 42)));
    world.agents.remove(&key).unwrap();
    assert!(!world.agents.is_agent(&key));
}

mod streams {
    use std::sync::Mutex;

    use super::*;
    use crate::ports::{OutputTap, PaneSignal, ScreenModel};
    use tauminus_domain::TerminalSize;

    struct Quiet;

    impl OutputSink for Quiet {
        fn send_output(&self, _: u64, _batch: Vec<u8>) -> Result<(), SinkClosed> {
            Ok(())
        }
        fn send_exit(&self, _code: Option<u32>) {}
    }

    impl Terminator for Quiet {
        fn terminate(&self) {}
    }

    /// A screen model that keeps what it was asked and the way to its signals.
    #[derive(Default)]
    struct Screens {
        watched: Mutex<Vec<(HostRef, String)>>,
        signals: Mutex<Vec<mpsc::Sender<PaneSignal>>>,
    }

    struct NoTap;

    impl OutputTap for NoTap {
        fn output(&self, _: &[u8]) {}
        fn resize(&self, _: TerminalSize) {}
        fn end(&self) {}
    }

    impl ScreenModel for Screens {
        fn watch(
            &self,
            host: &HostRef,
            agent: &str,
            _size: TerminalSize,
            signals: mpsc::Sender<PaneSignal>,
            _status: Arc<crate::pane_status::PaneStatus>,
        ) -> Arc<dyn OutputTap> {
            self.watched
                .lock()
                .unwrap()
                .push((host.clone(), agent.to_owned()));
            self.signals.lock().unwrap().push(signals);
            Arc::new(NoTap)
        }
    }

    fn size() -> TerminalSize {
        TerminalSize::new(100, 30).unwrap()
    }

    /// A made-up session of the manager, flagged as an agent's.
    fn open(world: &World) -> SessionId {
        let (events_tx, events) = mpsc::channel(8);
        let (input, input_rx) = mpsc::channel(8);
        let stream = TerminalStream {
            input,
            events,
            terminator: Box::new(Quiet),
        };
        let meta = SessionMeta {
            agent: true,
            ..SessionMeta::local()
        };
        // The stream stays open for the whole test: its ends are not dropped.
        std::mem::forget(events_tx);
        std::mem::forget(input_rx);
        world
            .sessions
            .attach(world.sessions.reserve().unwrap(), stream, Quiet, meta)
    }

    async fn until(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..400 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("{what}");
    }

    #[tokio::test]
    async fn a_plain_agent_starts_attached_and_leaves_when_its_pty_ends() {
        let world = world();
        let host = HostRef::Local;
        let screens = Screens::default();
        let token = LaunchToken::from_bytes([1; 16]);
        let (key, slot) = world.agents.reserve_plain(&host, &token).unwrap();
        world
            .agents
            .record_plain(
                request(&host),
                key.clone(),
                token,
                Some(AgentRef::parse("known-thread").unwrap()),
                None,
            )
            .unwrap();
        assert_eq!(
            row(&world.agents, &key).state.activity(),
            Activity::Starting
        );
        assert_eq!(
            row(&world.agents, &key).conversation.unwrap().as_str(),
            "known-thread"
        );
        let session = open(&world);
        world
            .agents
            .stream_started(slot, session, &StreamHandle::default(), &screens, size())
            .unwrap();
        assert_eq!(row(&world.agents, &key).attached, Some(session));
        world.agents.stream_ended(session);
        assert_eq!(world.agents.rows().len(), 0);
    }

    #[tokio::test]
    async fn plain_cancel_writes_escape_only_to_the_requested_pty_and_waits_for_evidence() {
        use tauminus_domain::agent_status::TurnResult;
        let world = world();
        let host = HostRef::Local;
        let screens = Screens::default();
        let token = LaunchToken::from_bytes([2; 16]);
        let (key, slot) = world.agents.reserve_plain(&host, &token).unwrap();
        world
            .agents
            .record_plain(request(&host), key.clone(), token.clone(), None, None)
            .unwrap();
        let (session, _stream, mut receiver) = gate_stream_with_input(&world, true);
        let (_, _other_stream, mut other) = gate_stream_with_input(&world, true);
        world
            .agents
            .stream_started(slot, session, &StreamHandle::default(), &screens, size())
            .unwrap();
        reports(&world, session.get(), 1, StatusState::Working);
        let (sent, input) = tokio::join!(world.agents.cancel(&key), async {
            receiver.recv().await.unwrap().at_writer().unwrap().0
        });
        sent.unwrap();
        assert_eq!(input, crate::ports::TerminalInput::Text("\u{1b}".into()));
        assert!(other.try_recv().is_err());
        assert_eq!(row(&world.agents, &key).state.activity(), Activity::Working);
        assert_eq!(row(&world.agents, &key).cancel_report, 0);
        reports(&world, session.get(), 2, StatusState::Idle);
        assert_eq!(
            row(&world.agents, &key).state.result(),
            Some(TurnResult::Unconfirmed)
        );
        assert_eq!(row(&world.agents, &key).cancel_report, 1);
    }

    fn offer_smart_question(
        world: &World,
        key: &SessionKey,
        session: SessionId,
        seq: u64,
        label: &str,
    ) -> u64 {
        use tauminus_domain::osc_status::{AgentQuestion, StatusState};

        world
            .agents
            .pane(
                session,
                &PaneSignal::Question {
                    evidence: Evidence::Osc7501(
                        Stamp {
                            seq,
                            at: HostTime(seq),
                        },
                        StatusState::Blocked(Some(InputKind::Question)),
                    ),
                    question: AgentQuestion {
                        text: "Choose".into(),
                        keys: vec![('y', label.to_owned())],
                    },
                },
            )
            .unwrap();
        row(&world.agents, key).state.prompt_revision()
    }

    async fn check_smart_answer_state(
        world: &World,
        key: &SessionKey,
        session: SessionId,
        first: u64,
        receiver: &mut mpsc::Receiver<crate::ports::TerminalInput>,
    ) {
        use tauminus_domain::osc_status::StatusState;

        let initial = row(&world.agents, key).state;
        let stamp = Stamp {
            seq: 2,
            at: HostTime(2),
        };
        let permission = initial.apply(Evidence::Osc7501(
            stamp,
            StatusState::Blocked(Some(InputKind::Permission)),
        ));
        let screen = AgentState::launched(HostTime(1)).apply(Evidence::Screen(
            stamp,
            ScreenReport::NeedsInput(Some(InputKind::Question)),
        ));
        assert_eq!(permission.input_kind(), Some(InputKind::Permission));
        assert_eq!(screen.source(), Some(Source::Screen));
        // Keep the cached offered key in place to exercise each independent writer check.
        for (reason, state, revision, observed) in [
            ("cached revision", initial, first, first + 1),
            ("live revision", initial.question_changed(), first, first),
            (
                "stale",
                initial.mark_stale(),
                initial.mark_stale().prompt_revision(),
                initial.mark_stale().prompt_revision(),
            ),
            (
                "input kind",
                permission,
                permission.prompt_revision(),
                permission.prompt_revision(),
            ),
            (
                "source",
                screen,
                screen.prompt_revision(),
                screen.prompt_revision(),
            ),
        ] {
            {
                let mut book = world.agents.book();
                let record = book.records.get_mut(key).unwrap();
                record.state = state;
                record.question.as_mut().unwrap().0 = observed;
            }
            let (answer, bytes) = tokio::join!(
                world
                    .agents
                    .answer_question(key.clone(), session, revision, 'y'),
                async { receiver.recv().await.unwrap().at_writer() },
            );
            assert!(answer.is_err() && bytes.is_none(), "{reason}");
        }
        {
            let mut book = world.agents.book();
            let record = book.records.get_mut(key).unwrap();
            record.state = initial;
            record.question.as_mut().unwrap().0 = first;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn smart_answer_rechecks_the_question_at_the_receiving_writer_and_spends_it_once() {
        let world = world();
        let host = HostRef::Local;
        let token = LaunchToken::from_bytes([3; 16]);
        let (key, slot) = world.agents.reserve_plain(&host, &token).unwrap();
        world
            .agents
            .record_plain(request(&host), key.clone(), token.clone(), None, None)
            .unwrap();
        let (session, _stream, mut receiver) = gate_stream_with_input(&world, true);
        world.agents.attach(slot, session).unwrap();
        let first = offer_smart_question(&world, &key, session, 1, "First");
        check_smart_answer_state(&world, &key, session, first, &mut receiver).await;
        let (other, _other_stream, mut other_writer) = gate_stream_with_input(&world, true);
        let (wrong_stream, bytes) = tokio::join!(
            world.agents.answer_question(key.clone(), other, first, 'y'),
            async { other_writer.recv().await.unwrap().at_writer() },
        );
        assert!(wrong_stream.is_err() && bytes.is_none());
        assert!(receiver.try_recv().is_err());
        let (late, bytes) = tokio::join!(
            world
                .agents
                .answer_question(key.clone(), session, first, 'y'),
            async {
                let pending = receiver.recv().await.unwrap();
                tokio::time::advance(HANDOFF + Duration::from_millis(1)).await;
                pending.at_writer()
            },
        );
        assert!(late.is_err() && bytes.is_none());
        {
            let mut expect_refused = async |hotkey| {
                let (answer, input) = tokio::join!(
                    world
                        .agents
                        .answer_question(key.clone(), session, first, hotkey),
                    async { receiver.recv().await.unwrap().at_writer() },
                );
                assert!(answer.is_err());
                assert!(input.is_none());
            };
            expect_refused('z').await;
        }
        let (old, next) = tokio::join!(
            world
                .agents
                .answer_question(key.clone(), session, first, 'y'),
            async {
                let pending = receiver.recv().await.unwrap();
                let next = offer_smart_question(&world, &key, session, 2, "Second");
                assert!(pending.at_writer().is_none());
                next
            }
        );
        assert!(old.is_err());
        let (sent, data) = tokio::join!(
            world
                .agents
                .answer_question(key.clone(), session, next, 'y'),
            async { receiver.recv().await.unwrap().at_writer().unwrap().0 }
        );
        sent.unwrap();
        assert_eq!(data, crate::ports::TerminalInput::Text("y".into()));
        let (duplicate, ()) = tokio::join!(
            world
                .agents
                .answer_question(key.clone(), session, next, 'y'),
            async {
                assert!(receiver.recv().await.unwrap().at_writer().is_none());
            }
        );
        assert!(duplicate.is_err());
    }

    #[tokio::test]
    async fn plain_cancel_refuses_a_stream_lost_before_its_writer_takes_the_key() {
        let world = world();
        let (session, _stream, mut writer) = gate_stream_with_input(&world, true);
        let key = started(&world, &HostRef::Local, session.get());
        let (sent, ()) = tokio::join!(world.agents.cancel(&key), async {
            let queued = writer.recv().await.unwrap();
            world.agents.stream_lost(session);
            assert!(queued.at_writer().is_none());
        });
        assert!(sent.is_err());
        assert_eq!(row(&world.agents, &key).cancel_report, 0);
    }

    /// A saved host's connection drops under a plain agent: the process may
    /// still run there, so its row stays with its last activity, marked
    /// stale. Only the end of the process removes the row.
    #[tokio::test]
    async fn a_plain_agent_whose_connection_is_lost_keeps_its_row_stale() {
        let world = world();
        let web = host("web");
        let screens = Screens::default();
        let token = LaunchToken::from_bytes([5; 16]);
        let (key, slot) = world.agents.reserve_plain(&web, &token).unwrap();
        world
            .agents
            .record_plain(request(&web), key.clone(), token, None, None)
            .unwrap();
        let session = open(&world);
        let (sink, id) = world.agents.sink(Quiet);
        id.set(session).unwrap();
        world
            .agents
            .stream_started(slot, session, &id, &screens, size())
            .unwrap();
        let signals = screens.signals.lock().unwrap()[0].clone();
        signals
            .send(PaneSignal::Evidence {
                evidence: Evidence::Screen(
                    Stamp {
                        seq: 1,
                        at: HostTime(100),
                    },
                    ScreenReport::Working,
                ),
                rule: None,
            })
            .await
            .unwrap();
        until("the status", || {
            row(&world.agents, &key).state.activity() == Activity::Working
        })
        .await;

        ended(&sink, true);

        let lost = row(&world.agents, &key);
        assert_eq!(lost.attached, None);
        assert!(lost.state.is_stale());
        assert_eq!(lost.state.activity(), Activity::Working);
        assert_eq!(world.agents.rows().len(), 1, "the row is retained");

        // A plain agent whose process exits leaves the list.
        let token = LaunchToken::from_bytes([6; 16]);
        let (done, slot) = world.agents.reserve_plain(&web, &token).unwrap();
        world
            .agents
            .record_plain(request(&web), done.clone(), token, None, None)
            .unwrap();
        let session = open(&world);
        let (sink, id) = world.agents.sink(Quiet);
        id.set(session).unwrap();
        world
            .agents
            .stream_started(slot, session, &id, &screens, size())
            .unwrap();
        ended(&sink, false);
        assert_eq!(
            world
                .agents
                .rows()
                .into_iter()
                .map(|row| row.key)
                .collect::<Vec<_>>(),
            [key]
        );
    }

    #[tokio::test]
    async fn an_attached_agent_shows_attached_and_its_screen_sets_its_status() {
        let world = world();
        let web = host("web");
        let screens = Screens::default();
        let (key, slot) = start(&world, &web);
        assert_eq!(row(&world.agents, &key).attached, None);

        let session = open(&world);
        world
            .agents
            .stream_started(slot, session, &StreamHandle::default(), &screens, size())
            .unwrap();
        // The row is attached, and the model watches the pane of that agent on
        // that host.
        assert_eq!(row(&world.agents, &key).attached, Some(session));
        assert_eq!(
            *screens.watched.lock().unwrap(),
            [(web.clone(), "claude-code".to_owned())]
        );

        // What the screen shows reaches the row: the status is not Unknown.
        let signals = screens.signals.lock().unwrap()[0].clone();
        signals
            .send(PaneSignal::Evidence {
                evidence: Evidence::Screen(
                    Stamp {
                        seq: 1,
                        at: HostTime(100),
                    },
                    ScreenReport::Working,
                ),
                rule: None,
            })
            .await
            .unwrap();
        until("the status", || {
            row(&world.agents, &key).state.activity() == Activity::Working
        })
        .await;
    }

    /// A sink whose view is gone: every output is refused.
    struct Closed;

    impl OutputSink for Closed {
        fn send_output(&self, _: u64, _batch: Vec<u8>) -> Result<(), SinkClosed> {
            Err(SinkClosed)
        }
        fn send_exit(&self, _code: Option<u32>) {}
    }

    /// The stream's end, as the session's pump tells it.
    fn ended<S: OutputSink>(sink: &StreamSink<S>, lost: bool) {
        sink.follower().unwrap().ended(lost);
    }

    /// Starts an agent whose stream goes through a sink, as the launch does.
    fn start_through<S: OutputSink>(
        world: &World,
        screens: &Screens,
        inner: S,
    ) -> (SessionKey, SessionId, StreamSink<S>) {
        let (key, slot) = start(world, &host("web"));
        let session = open(world);
        let (sink, id) = world.agents.sink(inner);
        id.set(session).unwrap();
        world
            .agents
            .stream_started(slot, session, &id, screens, size())
            .unwrap();
        (key, session, sink)
    }

    /// The end of a stream no record shows changes nothing.
    #[tokio::test]
    async fn only_the_current_stream_s_end_changes_the_row() {
        let world = world();
        let screens = Screens::default();
        let (key, session, sink) = start_through(&world, &screens, Quiet);
        world.agents.stream_ended(SessionId::new(999));
        assert_eq!(row(&world.agents, &key).attached, Some(session));
        ended(&sink, true);
        // The end of a stream that was lost does not take the kept row.
        world.agents.stream_ended(session);
        let lost = row(&world.agents, &key);
        assert_eq!(lost.attached, None);
        assert!(lost.state.is_stale());
    }

    /// The stream can end before the record shows it: after the session was
    /// made and before its id is known, or after the id and before the launch
    /// registered it. Either way no row is left attached to a stream that is
    /// gone, and its slot is free.
    #[tokio::test]
    async fn a_stream_that_ends_before_it_is_registered_leaves_no_attached_row() {
        for (id_first, lost) in [(false, false), (false, true), (true, false), (true, true)] {
            let world = world();
            let screens = Screens::default();
            let (key, slot) = start(&world, &host("web"));
            let session = open(&world);
            let (sink, id) = world.agents.sink(Quiet);
            if id_first {
                id.set(session).unwrap();
            }
            if lost {
                ended(&sink, true);
            } else {
                ended(&sink, false);
            }
            if !id_first {
                id.set(session).unwrap();
            }
            let started = world
                .agents
                .stream_started(slot, session, &id, &screens, size());
            assert!(
                matches!(started, Err(AgentError::NotFound)),
                "{id_first} {lost}: {started:?}"
            );
            let shown = world.agents.row(&key);
            assert_eq!(shown.is_some(), lost, "{id_first} {lost}");
            if let Some(shown) = shown {
                assert_eq!(shown.attached, None, "{id_first}");
                assert!(shown.state.is_stale(), "{id_first}");
            }
            assert!(screens.watched.lock().unwrap().is_empty());
            // The cap's count did not keep it: the whole cap can be attached.
            let all: Vec<_> = (0..MAX_ATTACHED)
                .map(|_| start(&world, &host("web")))
                .collect();
            assert_eq!(all.len(), MAX_ATTACHED);
        }
    }

    /// The agent goes on without its view: only the stream's end is its end.
    #[tokio::test]
    async fn an_output_the_view_refuses_keeps_the_row() {
        let world = world();
        let screens = Screens::default();
        let (key, session, sink) = start_through(&world, &screens, Closed);
        assert!(sink.send_output(0, vec![b'x']).is_err());
        assert_eq!(row(&world.agents, &key).attached, Some(session));
        ended(&sink, false);
        assert!(world.agents.row(&key).is_none());
    }

    /// A report queued before its stream was lost cannot clear the staleness.
    #[tokio::test]
    async fn a_report_of_a_lost_stream_changes_nothing() {
        let world = world();
        let screens = Screens::default();
        let (key, session, sink) = start_through(&world, &screens, Quiet);
        shows(&world, session.get(), 1, ScreenReport::Working);
        ended(&sink, true);
        let lost = row(&world.agents, &key);
        for signal in [
            PaneSignal::Evidence {
                evidence: Evidence::Screen(
                    Stamp {
                        seq: 2,
                        at: HostTime(2),
                    },
                    ScreenReport::Idle,
                ),
                rule: None,
            },
            PaneSignal::Gap,
        ] {
            assert!(matches!(
                world.agents.pane(session, &signal),
                Err(AgentError::NotFound)
            ));
        }
        assert_eq!(row(&world.agents, &key), lost);
    }

    #[tokio::test]
    async fn the_65th_attached_stream_is_refused_with_the_cap() {
        let world = world();
        let screens = Screens::default();
        let mut open: Vec<_> = (0..MAX_ATTACHED)
            .map(|_| start_through(&world, &screens, Quiet))
            .collect();
        let refused = world
            .agents
            .reserve_plain(&host("web"), &token(200))
            .unwrap_err();
        assert!(matches!(refused, AgentError::Cap));
        assert!(refused.to_string().contains("at most 64"));
        // A lost stream frees its place while its row stays.
        let (_, _, sink) = open.pop().unwrap();
        ended(&sink, true);
        let (_key, slot) = start(&world, &host("web"));
        assert_eq!(world.agents.rows().len(), MAX_ATTACHED + 1);
        // A reservation counts until it is used or dropped.
        let next = || world.agents.reserve_plain(&host("web"), &token(200));
        assert!(matches!(next(), Err(AgentError::Cap)));
        drop(slot);
        assert!(next().is_ok());
    }
}

#[tokio::test(start_paused = true)]
async fn a_first_write_that_fails_or_takes_nothing_is_reported_as_failed() {
    for first in [Err(()), Ok(0_usize)] {
        let world = world();
        let (id, _keep, mut receiver) = gate_stream_with_input(&world, false);
        let (result, ()) = tokio::join!(
            world
                .agents
                .write_input(id, "ls\r".into(), None, Vec::new()),
            async {
                let (_, delivery) = receiver.recv().await.unwrap().split_delivery();
                let delivery = delivery.unwrap();
                let handed = delivery.poll_start(
                    || std::task::Poll::Ready(first),
                    |written| matches!(written, Ok(n) if *n > 0),
                );
                assert_eq!(handed, std::task::Poll::Ready(Some(first)));
            }
        );
        assert_eq!(
            result.unwrap().unwrap_err().skip.refusal,
            Refusal::Failed,
            "{first:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_blocking_writer_that_fails_reports_failed_and_one_that_writes_reports_sent() {
    for fails in [true, false] {
        let world = world();
        let (id, _keep, mut receiver) = gate_stream_with_input(&world, false);
        let (result, ()) = tokio::join!(
            world
                .agents
                .write_input(id, "ls\r".into(), None, Vec::new()),
            async {
                let (_, delivery) = receiver.recv().await.unwrap().at_writer().unwrap();
                if fails {
                    delivery.unwrap().failed();
                }
            }
        );
        let result = result.unwrap();
        if fails {
            assert_eq!(result.unwrap_err().skip.refusal, Refusal::Failed);
        } else {
            assert_eq!(result, Ok(()));
        }
    }
}

#[tokio::test]
async fn session_info_keeps_the_rule_on_the_report_that_matched() {
    use crate::ports::RuleRef;
    let world = world();
    let web = host("web");
    let key = idle_agent(&world, &web, 42);
    reports(&world, 42, 100, StatusState::Idle);
    let signal = PaneSignal::Evidence {
        evidence: Evidence::Screen(
            Stamp {
                seq: 5,
                at: HostTime(10),
            },
            ScreenReport::Working,
        ),
        rule: Some(RuleRef {
            agent: "demo".into(),
            version: 7,
            rule: "busy".into(),
            evidence: "reading file".into(),
            overridden: false,
        }),
    };
    world.agents.pane(SessionId::new(42), &signal).unwrap();
    let observed = row(&world.agents, &key);
    assert_eq!(observed.state.source(), Some(Source::Osc7501));
    let conflict = observed.state.disagreement().unwrap();
    assert!(conflict.stamp().at < observed.state.confirmed_at());
    assert!(observed.confirmed_rule.is_none());
    assert_eq!(observed.outranked_rule.unwrap().rule, "busy");
    reports(&world, 42, 101, StatusState::Idle);
    let confirmed = row(&world.agents, &key);
    assert!(confirmed.outranked_rule.is_none());
    assert!(confirmed.state.outranked().is_none());
    assert!(confirmed.state.disagreement().is_none());
}

#[tokio::test]
async fn session_info_receives_the_last_repeat_even_when_the_reports_stop() {
    let world = world();
    let web = host("web");
    let key = idle_agent(&world, &web, 42);
    let mut list = world.agents.subscribe();
    assert!(matches!(list.next().await, Some(ListEvent::Rows(_))));
    reports(&world, 42, 100, StatusState::Working);
    assert!(matches!(list.next().await, Some(ListEvent::Change(_))));
    for seq in 101..=110 {
        reports(&world, 42, seq, StatusState::Working);
    }
    let mut repeat = None;
    for _ in 101..=110 {
        repeat = list.next().await;
    }
    let Some(ListEvent::Change(AgentChange::Row(row, edge))) = repeat else {
        panic!("missing confirmation")
    };
    assert_eq!(row.key, key);
    assert_eq!(row.state.changed_at(), HostTime(100));
    assert_eq!(row.state.confirmed_at(), HostTime(110));
    assert_eq!(edge, None);

    reports(&world, 42, 901, StatusState::Error);
    let Some(ListEvent::Change(AgentChange::Row(failed, edge))) = list.next().await else {
        panic!("missing failed turn")
    };
    assert_eq!(failed.key, key);
    assert_eq!(edge, Some(Notice::Failed));
}

#[tokio::test]
async fn session_info_explains_the_visible_prompt_until_the_screen_clears() {
    use crate::ports::RuleRef;
    let world = world();
    let web = host("web");
    let stream = SessionId::new(42);
    let key = started(&world, &web, 42);
    let working = Evidence::Osc7501(
        Stamp {
            seq: 1,
            at: HostTime(50),
        },
        StatusState::Working,
    );
    world
        .agents
        .pane(
            stream,
            &PaneSignal::Evidence {
                evidence: working,
                rule: None,
            },
        )
        .unwrap();
    let prompt = Evidence::Screen(
        Stamp {
            seq: 1,
            at: HostTime(100),
        },
        ScreenReport::NeedsInput(Some(InputKind::Permission)),
    );
    let rule = RuleRef {
        agent: "demo".into(),
        version: 7,
        rule: "permission".into(),
        evidence: "Allow edit?".into(),
        overridden: false,
    };
    world
        .agents
        .pane(
            stream,
            &PaneSignal::Evidence {
                evidence: prompt,
                rule: Some(rule.clone()),
            },
        )
        .unwrap();
    let idle = Evidence::Osc7501(
        Stamp {
            seq: 2,
            at: HostTime(200),
        },
        StatusState::Idle,
    );
    let appeared = row(&world.agents, &key);
    assert_eq!(appeared.state.activity(), Activity::NeedsInput);
    assert_eq!(appeared.state.changed_at(), HostTime(100));
    assert_eq!(appeared.state.confirmed_evidence(), Some(prompt));
    world
        .agents
        .pane(
            stream,
            &PaneSignal::Evidence {
                evidence: idle,
                rule: None,
            },
        )
        .unwrap();
    let visible = row(&world.agents, &key);
    assert_eq!(visible.state.activity(), Activity::NeedsInput);
    // OSC Idle also ends the underlying working turn, changing Last result.
    assert_ne!(visible.state.result(), appeared.state.result());
    assert_eq!(visible.state.changed_at(), HostTime(200));
    assert_eq!(visible.state.confirmed_evidence(), Some(prompt));
    assert_eq!(visible.confirmed_rule, Some(rule));
    world
        .agents
        .pane(
            stream,
            &PaneSignal::Evidence {
                evidence: Evidence::Screen(
                    Stamp {
                        seq: 2,
                        at: HostTime(300),
                    },
                    ScreenReport::Idle,
                ),
                rule: None,
            },
        )
        .unwrap();
    let cleared = row(&world.agents, &key);
    assert_eq!(cleared.state.activity(), Activity::Idle);
    assert_eq!(cleared.state.changed_at(), HostTime(300));
    assert_eq!(cleared.state.confirmed_evidence(), Some(idle));
    assert!(cleared.confirmed_rule.is_none());
}

#[tokio::test]
async fn current_question_text_and_time_follow_the_accepted_request() {
    let world = world();
    let web = host("web");
    let key = started(&world, &web, 1);
    let stream = SessionId::new(1);
    let prompt = |text: &str| tauminus_domain::osc_status::AgentQuestion {
        text: text.into(),
        keys: vec![],
    };
    let ask_with = |seq, question| {
        world
            .agents
            .pane(
                stream,
                &PaneSignal::Question {
                    evidence: Evidence::Osc7501(
                        Stamp {
                            seq,
                            at: HostTime(100 + seq),
                        },
                        StatusState::Blocked(None),
                    ),
                    question,
                },
            )
            .unwrap();
    };
    let ask = |seq, text| ask_with(seq, prompt(text));
    ask(1, "First?");
    let first = row(&world.agents, &key).state.prompt_revision();
    ask(2, "First?");
    assert_eq!(row(&world.agents, &key).state.prompt_revision(), first);
    assert_eq!(
        row(&world.agents, &key).question,
        Some((HostTime(101), prompt("First?")))
    );
    ask(3, "Second?");
    assert_ne!(row(&world.agents, &key).state.prompt_revision(), first);
    ask(1, "Old?");
    assert_eq!(
        row(&world.agents, &key).question,
        Some((HostTime(103), prompt("Second?")))
    );
    world.agents.pane(stream, &PaneSignal::Gap).unwrap();
    assert_eq!(row(&world.agents, &key).question, None);
    ask(4, "Second?");
    assert_eq!(
        row(&world.agents, &key).question,
        Some((HostTime(104), prompt("Second?")))
    );
    let revision = row(&world.agents, &key).state.prompt_revision();
    ask_with(
        5,
        tauminus_domain::osc_status::AgentQuestion {
            text: "Second?".into(),
            keys: vec![('a', "Accept".into())],
        },
    );
    let updated = row(&world.agents, &key);
    assert_ne!(updated.state.prompt_revision(), revision);
    assert_eq!(
        updated.question.unwrap().1.keys,
        vec![('a', "Accept".into())]
    );
    reports(&world, 1, 6, StatusState::Working);
    assert_eq!(row(&world.agents, &key).question, None);
}

/// The hook still says Needs input while OSC 7501 moved on (#1181): Send
/// text is refused, with no prompt to confirm, until an OSC 7501 `working`.
#[tokio::test]
async fn a_question_only_the_hook_still_holds_is_refused_with_no_confirmation() {
    let world = world();
    let (id, _events) = open_gate_stream(&world, true);
    started(&world, &host("web"), id.get());
    evidence(
        &world,
        id.get(),
        Evidence::Hook(stamp(1), HookReport::Working),
    );
    evidence(
        &world,
        id.get(),
        Evidence::Hook(
            stamp(2),
            HookReport::NeedsInput(Some(InputKind::Permission)),
        ),
    );
    reports(&world, id.get(), 1, StatusState::Idle);
    for refused in [
        world.agents.gate_user_send(id),
        world.agents.gate_context_send(id),
    ] {
        let refused = refused.unwrap_err();
        assert_eq!(refused.skip.refusal, Refusal::NeedsInput);
        assert!(refused.confirmation.is_none());
    }
    assert!(world.agents.gate_input(id, None).is_err());
    reports(&world, id.get(), 2, StatusState::Working);
    assert!(world.agents.gate_user_send(id).is_ok());
    assert!(world.agents.gate_input(id, None).is_err());
}

/// Dropped OSC 7501 changes mark the state until the next report.
#[tokio::test]
async fn lost_reports_mark_a_gap_until_the_next_report() {
    let world = world();
    let (id, _events) = open_gate_stream(&world, true);
    let key = started(&world, &host("web"), id.get());
    reports(&world, id.get(), 1, StatusState::Working);
    world.agents.pane(id, &PaneSignal::ReportsLost).unwrap();
    let state = row(&world.agents, &key).state;
    assert_eq!(state.stale_source(), Some(Source::Osc7501));
    reports(&world, id.get(), 2, StatusState::Done);
    assert!(!row(&world.agents, &key).state.is_stale());
}

/// Rule 4: a `working` that came after the hook's question releases Send
/// text, though the records showed it already. It publishes no row, starts
/// no turn and counts no result.
#[tokio::test]
async fn a_repeated_working_releases_send_text_and_publishes_no_row() {
    let world = world();
    let (id, _events) = open_gate_stream(&world, true);
    let key = started(&world, &host("web"), id.get());
    reports(&world, id.get(), 1, StatusState::Working);
    evidence(
        &world,
        id.get(),
        Evidence::Hook(
            stamp(1),
            HookReport::NeedsInput(Some(InputKind::Permission)),
        ),
    );
    let refused = world.agents.gate_user_send(id).unwrap_err();
    assert_eq!(refused.skip.refusal, Refusal::NeedsInput);
    let before = row(&world.agents, &key).state;
    let mut list = world.agents.subscribe();
    // The rows as they are now.
    assert!(matches!(list.next().await, Some(ListEvent::Rows(_))));
    let still = PaneSignal::StillWorking(Evidence::Osc7501(stamp(2), StatusState::Working));
    world.agents.pane(id, &still).unwrap();
    assert!(world.agents.gate_user_send(id).is_ok());
    let after = row(&world.agents, &key).state;
    assert_eq!(after.activity(), before.activity());
    assert_eq!(after.result_serial(), before.result_serial());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), list.next())
            .await
            .is_err(),
        "a row was published"
    );
}
