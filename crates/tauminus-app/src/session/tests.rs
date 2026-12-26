// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::VecDeque;
use std::sync::atomic::AtomicBool;

use tauminus_domain::LocalShell;
use tokio::sync::mpsc::error::TrySendError;

use super::*;
use crate::LocalShells;
use crate::ports::{OutputTap, PtyLauncher, SinkClosed};
use tauminus_domain::osc_status::{StatusChange, StatusState};

mod views;

/// The far end of a fake stream, held by the test.
struct Remote {
    events: mpsc::Sender<TerminalEvent>,
    input: mpsc::Receiver<TerminalInput>,
    terminated: Arc<AtomicUsize>,
    killed: Arc<AtomicUsize>,
    replays: Arc<AtomicUsize>,
}

impl Remote {
    async fn expect_inputs(&mut self, expected: &[TerminalInput]) {
        for input in expected {
            let admitted = self.input.recv().await.unwrap().at_writer().unwrap().0;
            assert_eq!(admitted, *input);
            if let TerminalInput::Resize(size) = admitted {
                self.events
                    .send(TerminalEvent::Resized(size))
                    .await
                    .unwrap();
                settle().await;
            }
        }
    }

    fn terminations(&self) -> usize {
        self.terminated.load(Ordering::Relaxed)
    }

    fn kills(&self) -> usize {
        self.killed.load(Ordering::Relaxed)
    }
}

#[derive(Default)]
struct CountingTerminator {
    terminated: Arc<AtomicUsize>,
    killed: Arc<AtomicUsize>,
    replays: Arc<AtomicUsize>,
}

impl Terminator for CountingTerminator {
    fn terminate(&self) {
        self.terminated.fetch_add(1, Ordering::Relaxed);
    }

    fn kill(&self) {
        self.killed.fetch_add(1, Ordering::Relaxed);
    }

    fn replay(&self) {
        self.replays.fetch_add(1, Ordering::Relaxed);
    }
}

#[derive(Clone, Default)]
struct FakeLauncher {
    remotes: Arc<Mutex<VecDeque<Remote>>>,
    fail_next: Arc<AtomicBool>,
    event_capacity: Arc<AtomicUsize>,
    launches: Arc<AtomicUsize>,
}

impl FakeLauncher {
    fn with_event_capacity(capacity: usize) -> Self {
        let launcher = Self::default();
        launcher.event_capacity.store(capacity, Ordering::Relaxed);
        launcher
    }

    fn take_remote(&self) -> Remote {
        lock(&self.remotes)
            .pop_front()
            .expect("a stream was launched")
    }
}

impl PtyLauncher for FakeLauncher {
    fn launch(
        &self,
        _shell: &LocalShell,
        _size: TerminalSize,
    ) -> Result<TerminalStream, LaunchError> {
        self.launches.fetch_add(1, Ordering::Relaxed);
        if self.fail_next.swap(false, Ordering::Relaxed) {
            return Err(LaunchError::Spawn {
                program: "fake-shell".into(),
                source: std::io::Error::from(std::io::ErrorKind::NotFound),
            });
        }
        let capacity = match self.event_capacity.load(Ordering::Relaxed) {
            0 => 64,
            n => n,
        };
        let (events_tx, events_rx) = mpsc::channel(capacity);
        let (input_tx, input_rx) = mpsc::channel(64);
        let terminated = Arc::new(AtomicUsize::new(0));
        let killed = Arc::new(AtomicUsize::new(0));
        let replays = Arc::new(AtomicUsize::new(0));
        lock(&self.remotes).push_back(Remote {
            events: events_tx,
            input: input_rx,
            terminated: Arc::clone(&terminated),
            killed: Arc::clone(&killed),
            replays: Arc::clone(&replays),
        });
        Ok(TerminalStream {
            input: input_tx,
            events: events_rx,
            terminator: Box::new(CountingTerminator {
                terminated,
                killed,
                replays,
            }),
        })
    }
}

#[derive(Clone, Default)]
struct RecordingSink {
    grids: Arc<Mutex<Vec<(usize, TerminalSize)>>>,
    gaps: Arc<AtomicUsize>,
    screens: Arc<Mutex<Vec<ScreenSnapshot>>>,
    batches: Arc<Mutex<Vec<Vec<u8>>>>,
    /// The offset each batch and each screen came with.
    offsets: Arc<Mutex<Vec<u64>>>,
    screens_at: Arc<Mutex<Vec<u64>>>,
    exits: Arc<Mutex<Vec<Option<u32>>>>,
    lost: Arc<AtomicUsize>,
    closed: Arc<AtomicBool>,
}

impl RecordingSink {
    fn batches(&self) -> Vec<Vec<u8>> {
        lock(&self.batches).clone()
    }

    fn output(&self) -> Vec<u8> {
        self.batches().concat()
    }

    fn exits(&self) -> Vec<Option<u32>> {
        lock(&self.exits).clone()
    }
}

impl OutputSink for RecordingSink {
    fn send_screen(&self, at: u64, snapshot: ScreenSnapshot) -> bool {
        if self.closed.load(Ordering::Relaxed) {
            return false;
        }
        lock(&self.screens).push(snapshot);
        lock(&self.screens_at).push(at);
        true
    }

    fn send_gap(&self) {
        self.gaps.fetch_add(1, Ordering::Relaxed);
    }

    fn send_grid(&self, size: TerminalSize) {
        lock(&self.grids).push((self.output().len(), size));
    }

    fn send_output(&self, at: u64, batch: Vec<u8>) -> Result<(), SinkClosed> {
        if self.closed.load(Ordering::Relaxed) {
            return Err(SinkClosed);
        }
        lock(&self.offsets).push(at);
        lock(&self.batches).push(batch);
        Ok(())
    }

    fn send_exit(&self, code: Option<u32>) {
        lock(&self.exits).push(code);
    }

    fn send_lost(&self) {
        self.lost.fetch_add(1, Ordering::Relaxed);
    }
}

fn config() -> SessionConfig {
    SessionConfig {
        max_sessions: 8,
        flush_bytes: 1024,
        flush_interval: Duration::from_millis(8),
        watermarks: Watermarks::default(),
        close_grace: Duration::from_secs(2),
    }
}

struct Harness {
    launcher: FakeLauncher,
    sessions: Arc<SessionManager>,
    shells: LocalShells,
    sink: RecordingSink,
}

impl Harness {
    fn new(config: SessionConfig) -> Self {
        Self::with_launcher(FakeLauncher::default(), config)
    }

    fn with_launcher(launcher: FakeLauncher, config: SessionConfig) -> Self {
        let sessions = Arc::new(SessionManager::new(config));
        let shells = LocalShells::new(Arc::new(launcher.clone()), Arc::clone(&sessions));
        Self {
            launcher,
            sessions,
            shells,
            sink: RecordingSink::default(),
        }
    }

    fn open(&self) -> Result<SessionId, SessionError> {
        self.shells.open(
            &LocalShell::default(),
            TerminalSize::default(),
            self.sink.clone(),
        )
    }

    fn open_ok(&self) -> (SessionId, Remote) {
        let id = self.open().expect("session opens");
        (id, self.launcher.take_remote())
    }
}

/// Lets spawned tasks run. With the paused test clock, a sleep advances time
/// only once every task is idle, so this is deterministic.
async fn settle() {
    tokio::time::sleep(Duration::from_micros(1)).await;
}

async fn output(remote: &Remote, bytes: &[u8]) {
    remote
        .events
        .send(TerminalEvent::Output(bytes.to_vec()))
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn open_assigns_unique_ids() {
    let h = Harness::new(config());
    let (a, _ra) = h.open_ok();
    let (b, _rb) = h.open_ok();
    assert_ne!(a, b);
    assert_eq!(h.sessions.open_count(), 2);
    assert_eq!(h.sessions.meta(a).unwrap(), SessionMeta::local());
}

#[tokio::test(start_paused = true)]
async fn echo_after_quiet_period_is_sent_without_waiting() {
    let h = Harness::new(config());
    let (_, remote) = h.open_ok();

    output(&remote, b"a").await;
    tokio::task::yield_now().await;
    assert_eq!(
        h.sink.batches(),
        vec![b"a".to_vec()],
        "first output is immediate"
    );

    tokio::time::sleep(Duration::from_millis(20)).await;
    output(&remote, b"b").await;
    tokio::task::yield_now().await;
    assert_eq!(
        h.sink.output(),
        b"ab",
        "echo after a quiet period is immediate"
    );
}

#[tokio::test(start_paused = true)]
async fn sustained_output_is_coalesced_until_the_interval() {
    let h = Harness::new(config());
    let (_, remote) = h.open_ok();

    output(&remote, b"1").await;
    tokio::task::yield_now().await;
    // Within the interval of the last flush: held and coalesced.
    for chunk in [&b"2"[..], b"3", b"4"] {
        output(&remote, chunk).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(h.sink.batches(), vec![b"1".to_vec()]);

    tokio::time::sleep(Duration::from_millis(9)).await;
    assert_eq!(h.sink.batches(), vec![b"1".to_vec(), b"234".to_vec()]);
}

#[tokio::test(start_paused = true)]
async fn queued_reads_become_one_batch() {
    let h = Harness::new(config());
    let (_, remote) = h.open_ok();
    // Queue several reads before the pump runs; it drains them in one pass.
    for chunk in [&b"he"[..], b"ll", b"o"] {
        remote
            .events
            .try_send(TerminalEvent::Output(chunk.to_vec()))
            .unwrap();
    }
    settle().await;
    assert_eq!(h.sink.batches(), vec![b"hello".to_vec()]);
}

#[tokio::test(start_paused = true)]
async fn output_reaching_flush_size_is_sent_without_waiting() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 4,
        ..config()
    });
    let (_, remote) = h.open_ok();
    output(&remote, b"x").await;
    tokio::task::yield_now().await;
    output(&remote, b"ab").await;
    output(&remote, b"cd").await;
    tokio::task::yield_now().await;
    assert_eq!(h.sink.batches(), vec![b"x".to_vec(), b"abcd".to_vec()]);
}

#[tokio::test(start_paused = true)]
async fn output_order_is_preserved_across_batches() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 5,
        ..config()
    });
    let (_, remote) = h.open_ok();
    let expected: Vec<u8> = (0..=255).cycle().take(1000).collect();
    for chunk in expected.chunks(7) {
        output(&remote, chunk).await;
    }
    remote
        .events
        .send(TerminalEvent::Exited { code: Some(0) })
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.sink.output(), expected);
}

#[tokio::test(start_paused = true)]
async fn exit_flushes_pending_output_then_reports_code() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    output(&remote, b"by").await;
    output(&remote, b"e").await;
    remote
        .events
        .send(TerminalEvent::Exited { code: Some(3) })
        .await
        .unwrap();
    settle().await;

    assert_eq!(h.sink.output(), b"bye");
    assert_eq!(h.sink.exits(), vec![Some(3)]);
    assert_eq!(h.sessions.open_count(), 0);
    assert!(matches!(
        h.sessions.write(id, b"x".to_vec()).await,
        Err(SessionError::NotFound(found)) if found == id
    ));
}

#[tokio::test(start_paused = true)]
async fn stream_dropping_without_exit_reports_unknown_code() {
    let h = Harness::new(config());
    let (_, remote) = h.open_ok();
    drop(remote);
    settle().await;
    assert_eq!(h.sink.exits(), vec![None]);
    assert_eq!(h.sessions.open_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn write_and_resize_reach_stream_in_order() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    let size = TerminalSize::new(132, 40).unwrap();
    h.sessions.write(id, b"ls\r".to_vec()).await.unwrap();
    h.sessions.resize(id, size).await.unwrap();
    h.sessions.write(id, b"\x03".to_vec()).await.unwrap();

    for expected in [
        TerminalInput::Data(b"ls\r".to_vec()),
        TerminalInput::Resize(size),
        TerminalInput::Data(b"\x03".to_vec()),
    ] {
        assert_eq!(
            remote.input.recv().await.unwrap().at_writer().unwrap().0,
            expected
        );
    }
}

#[tokio::test(start_paused = true)]
async fn delayed_desktop_output_keeps_each_committed_resize_between_its_bytes() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 4,
        watermarks: Watermarks::new(8, 4).unwrap(),
        ..config()
    });
    let (id, remote) = h.open_ok();
    let (_tail, _watch) = h.sessions.reattach_local_output(id).unwrap();
    output(&remote, b"0123456789ab").await;
    settle().await;
    let narrow = TerminalSize::new(80, 40).unwrap();
    let wide = TerminalSize::new(120, 40).unwrap();
    for event in [
        TerminalEvent::Output(b"A".to_vec()),
        TerminalEvent::Resized(narrow),
        TerminalEvent::Resized(wide),
        TerminalEvent::Output(b"B".to_vec()),
        TerminalEvent::Resized(narrow),
        TerminalEvent::Output(b"C".to_vec()),
    ] {
        remote.events.send(event).await.unwrap();
    }
    settle().await;
    assert_eq!(h.sink.output(), b"0123456789ab");
    assert!(lock(&h.sink.grids).is_empty());
    h.sessions.acknowledge(id, FIRST_VIEW, 12).unwrap();
    settle().await;
    assert_eq!(h.sink.output(), b"0123456789abABC");
    assert_eq!(
        *lock(&h.sink.grids),
        [(13, narrow), (13, wide), (14, narrow)]
    );
}

#[tokio::test(start_paused = true)]
async fn grid_only_backlog_resumes_in_order_or_reports_one_gap_at_capacity() {
    for overflow in [false, true] {
        let h = Harness::new(SessionConfig {
            flush_bytes: 4,
            watermarks: Watermarks::new(8, 4).unwrap(),
            ..config()
        });
        let (id, remote) = h.open_ok();
        let (_tail, mut live) = h.sessions.reattach_local_output(id).unwrap();
        output(&remote, b"0123456789ab").await;
        assert_eq!(&*live.recv().await.unwrap(), b"0123456789ab");
        let mut expected = Vec::new();
        let count = MAX_DESKTOP_MARKS + usize::from(overflow);
        for index in 0..count {
            let size = TerminalSize::new(if index % 2 == 0 { 80 } else { 120 }, 40).unwrap();
            remote
                .events
                .send(TerminalEvent::Resized(size))
                .await
                .unwrap();
            expected.push((12, size));
        }
        settle().await;
        assert!(lock(&h.sink.grids).is_empty());
        h.sessions.acknowledge(id, FIRST_VIEW, 12).unwrap();
        settle().await;
        output(&remote, b"live").await;
        assert_eq!(&*live.recv().await.unwrap(), b"live");
        settle().await;
        assert_eq!(h.sink.gaps.load(Ordering::Relaxed), usize::from(overflow));
        assert_eq!(h.sink.lost.load(Ordering::Relaxed), 0);
        if overflow {
            assert!(lock(&h.sink.grids).is_empty());
            assert_eq!(h.sink.output(), b"0123456789ab");
        } else {
            assert_eq!(*lock(&h.sink.grids), expected);
            assert_eq!(h.sink.output(), b"0123456789ablive");
        }
        assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
        assert_eq!(remote.terminations(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn reverse_wrap_restores_the_desktop_and_the_returning_view_on_the_same_session() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 1,
        ..config()
    });
    let (id, remote) = h.open_ok();
    let (_, mut live) = h.sessions.subscribe_screen(id).unwrap();
    output(&remote, b"\x1b[?45h").await;
    output(&remote, &[b'X'; 80]).await;
    output(&remote, b"Y\r").await;
    settle().await;
    h.sessions.recover_local_screen(id).await.unwrap();
    let (before, _) = h.sessions.subscribe_screen(id).unwrap();
    assert_eq!(lock(&h.sink.screens)[0].contents, before.contents);
    output(&remote, b"\x08!").await;
    settle().await;
    assert!(h.sink.output().ends_with(b"XY\r\x08!"));
    while !matches!(live.try_recv().unwrap(), ScreenFrame::Bytes(data) if &*data == b"\x08!") {}
    let (after, mut returning) = h.sessions.subscribe_screen(id).unwrap();
    let mut replay = avt::Terminal::new(80, 24).unwrap();
    replay.feed(after.contents.as_str());
    assert!(replay.screen().line(0).unwrap().text().ends_with('!'));
    assert_eq!(replay.cursor().position(), Some((80, 0)));
    output(&remote, b"next").await;
    assert!(
        matches!(returning.recv().await.unwrap(), ScreenFrame::Bytes(data) if &*data == b"next")
    );
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
    assert_eq!(remote.terminations(), 0);
}

#[tokio::test(start_paused = true)]
async fn oversized_screen_keeps_the_original_desktop_stream_and_input() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 4,
        watermarks: Watermarks::new(8, 4).unwrap(),
        ..config()
    });
    let (id, mut remote) = h.open_ok();
    let (_, mut phone) = h.sessions.subscribe_screen(id).unwrap();
    output(&remote, b"0123456789ab").await;
    output(&remote, b"held").await;
    let max = TerminalSize::new(2000, 2000).unwrap();
    remote
        .events
        .send(TerminalEvent::Resized(max))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.sink.output(), b"0123456789abheld");
    assert_eq!(*lock(&h.sink.grids), [(16, max)]);
    let (checkpoint, mut returning) = h.sessions.subscribe_screen(id).unwrap();
    assert_eq!(checkpoint.size, max);
    assert!(checkpoint.contents.contains("0123456789abheld"));
    h.sessions.acknowledge(id, FIRST_VIEW, 16).unwrap();
    output(&remote, b"NEXT").await;
    settle().await;
    assert!(h.sink.output().ends_with(b"NEXT"));
    assert!(
        matches!(returning.recv().await.unwrap(), ScreenFrame::Bytes(bytes) if &*bytes == b"NEXT")
    );
    assert_eq!(h.sink.gaps.load(Ordering::Relaxed), 0);
    while !matches!(phone.try_recv().unwrap(), ScreenFrame::Bytes(bytes) if &*bytes == b"NEXT") {}
    h.sessions.write(id, b"ok\r".to_vec()).await.unwrap();
    assert_eq!(
        remote.input.recv().await.unwrap().at_writer().unwrap().0,
        TerminalInput::Data(b"ok\r".to_vec())
    );
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
    assert_eq!(remote.terminations(), 0);
}

#[tokio::test(start_paused = true)]
async fn gapped_desktop_receives_its_previous_screen_before_an_oversized_grid() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 4,
        watermarks: Watermarks::new(8, 4).unwrap(),
        ..config()
    });
    let (id, remote) = h.open_ok();
    let (_, _phone) = h.sessions.subscribe_screen(id).unwrap();
    output(&remote, b"PRIMARY\x1b[?1049h\x1b[HOLD-ALT").await;
    output(&remote, &b"\x1b[2;1H.".repeat(4000)).await;
    settle().await;
    assert_eq!(h.sink.gaps.load(Ordering::Relaxed), 1);
    let max = TerminalSize::new(2000, 2000).unwrap();
    remote
        .events
        .send(TerminalEvent::Resized(max))
        .await
        .unwrap();
    settle().await;
    let snapshot = lock(&h.sink.screens)[0].clone();
    let mut restored = avt::Terminal::new(80, 24).unwrap();
    restored.feed(snapshot.contents.as_str());
    assert_eq!(restored.active_screen_kind(), avt::ScreenKind::Alternate);
    assert!(
        restored
            .screen()
            .line(0)
            .unwrap()
            .text()
            .starts_with("OLD-ALT")
    );
    assert!(
        restored
            .primary_screen()
            .line(0)
            .unwrap()
            .text()
            .starts_with("PRIMARY")
    );
    assert_eq!(lock(&h.sink.grids).last().unwrap().1, max);
    h.sessions
        .acknowledge(id, FIRST_VIEW, h.sink.output().len())
        .unwrap();
    output(&remote, b"NEXT").await;
    settle().await;
    assert!(h.sink.output().ends_with(b"NEXT"));
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
    assert_eq!(remote.terminations(), 0);
}

#[tokio::test(start_paused = true)]
async fn returning_phone_follows_the_large_editor_on_the_original_process() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 4,
        watermarks: Watermarks::new(8, 4).unwrap(),
        ..config()
    });
    let (id, remote) = h.open_ok();
    let (_, _phone) = h.sessions.subscribe_screen(id).unwrap();
    output(&remote, b"before resize\r").await;
    output(&remote, &b"\x1b[H.".repeat(5000)).await;
    settle().await;
    assert_eq!(h.sink.gaps.load(Ordering::Relaxed), 1);
    let grid = TerminalSize::new(400, 300).unwrap();
    remote
        .events
        .send(TerminalEvent::Resized(grid))
        .await
        .unwrap();
    settle().await;
    assert_eq!(lock(&h.sink.screens).len(), 1);
    assert_eq!(lock(&h.sink.grids).last().unwrap().1, grid);
    assert_eq!(h.sessions.subscribe_screen(id).unwrap().0.size, grid);
    h.sessions
        .acknowledge(id, FIRST_VIEW, h.sink.output().len())
        .unwrap();
    output(&remote, b"\x1b[?1049halt\r").await;
    settle().await;
    assert!(h.sink.output().ends_with(b"\x1b[?1049halt\r"));
    let (snapshot, mut returning) = h.sessions.subscribe_screen(id).unwrap();
    assert_eq!(snapshot.size, grid);
    assert!(snapshot.contents.contains("alt"));
    h.sessions.recover_local_screen(id).await.unwrap();
    assert_eq!(
        lock(&h.sink.screens).last().unwrap().contents,
        snapshot.contents
    );
    h.sessions
        .acknowledge(id, FIRST_VIEW, h.sink.output().len())
        .unwrap();
    output(&remote, b"NEXT").await;
    settle().await;
    assert!(
        matches!(returning.recv().await.unwrap(), ScreenFrame::Bytes(bytes) if &*bytes == b"NEXT")
    );
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
    assert_eq!(remote.terminations(), 0);
}

#[tokio::test(start_paused = true)]
async fn desktop_recovers_after_overflow_and_follows_the_original_pty() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 4,
        watermarks: Watermarks::new(8, 4).unwrap(),
        ..config()
    });
    let (id, remote) = h.open_ok();
    let (_checkpoint, mut phone) = h.sessions.subscribe_screen(id).unwrap();
    let wide = TerminalSize::new(120, 40).unwrap();
    let narrow = TerminalSize::new(80, 40).unwrap();
    remote
        .events
        .send(TerminalEvent::Resized(wide))
        .await
        .unwrap();
    output(&remote, b"PRIMARY\x1b[?1049h\x1b[HOLD-ALT").await;
    // The first two strings remain on screen but both disappear from the recent byte ring.
    let noise = b"\x1b[2;1H.".repeat(5000);
    output(&remote, &noise).await;
    output(&remote, b"\x1b[3;110H").await;
    remote
        .events
        .send(TerminalEvent::Resized(narrow))
        .await
        .unwrap();
    remote
        .events
        .send(TerminalEvent::Resized(wide))
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.sink.gaps.load(Ordering::Relaxed), 1);
    assert!(lock(&h.sink.screens).is_empty());
    h.sessions.recover_local_screen(id).await.unwrap();
    settle().await;
    let checkpoint = lock(&h.sink.screens)[0].clone();
    let (later, _) = h.sessions.subscribe_screen(id).unwrap();
    assert_eq!(later.contents, checkpoint.contents);
    let mut restored = avt::Terminal::new(120, 40).unwrap();
    restored.feed(checkpoint.contents.as_str());
    assert_eq!(checkpoint.size, wide);
    assert!(checkpoint.contents.contains("PRIMARY"));
    assert!(checkpoint.contents.contains("OLD-ALT"));
    assert_eq!(restored.active_screen_kind(), avt::ScreenKind::Alternate);
    assert_eq!(restored.cursor().position(), Some((79, 2)));
    h.sessions
        .acknowledge(id, FIRST_VIEW, h.sink.output().len())
        .unwrap();
    output(&remote, b"NEXT").await;
    settle().await;
    assert!(h.sink.output().ends_with(b"NEXT"));
    while !matches!(phone.try_recv().unwrap(), ScreenFrame::Bytes(bytes) if &*bytes == b"NEXT") {}
    assert_eq!(remote.terminations(), 0);
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
#[expect(clippy::too_many_lines, reason = "one handover scenario, step by step")]
async fn peer_control_follows_the_session_at_its_input_and_resize_receiver() {
    let h = Harness::new(config());
    let initial = TerminalSize::new(117, 37).unwrap();
    let id = h
        .shells
        .open(&LocalShell::default(), initial, h.sink.clone())
        .unwrap();
    let mut remote = h.launcher.take_remote();
    let (other, mut other_remote) = h.open_ok();
    let size = TerminalSize::new(101, 39).unwrap();

    for result in [
        h.sessions
            .write_from_peer(id, None, b"watch".to_vec())
            .await,
        h.sessions.resize_from_peer(id, None, size).await,
    ] {
        assert!(matches!(result, Err(SessionError::Watching)));
    }
    let mut state = h.sessions.watch_local_control(id).unwrap();
    assert_eq!(*state.borrow_and_update(), (true, 0, initial));
    let first = h.sessions.take_control(id).unwrap();
    assert_eq!(*state.borrow_and_update(), (false, 1, initial));
    let other_grant = h.sessions.take_control(other).unwrap();
    for result in [
        h.sessions.write_text(id, "desktop".into()).await,
        h.sessions.resize(id, size).await,
        h.sessions
            .write_from_peer(other, Some(&first), b"wrong pane".to_vec())
            .await,
    ] {
        assert!(matches!(result, Err(SessionError::Watching)));
    }
    assert!(matches!(
        h.sessions.try_reserve_input(id),
        Err(SessionError::Watching)
    ));
    assert!(matches!(remote.input.try_recv(), Err(TryRecvError::Empty)));
    assert!(matches!(
        other_remote.input.try_recv(),
        Err(TryRecvError::Empty)
    ));
    assert!(matches!(
        h.sessions.resize_from_peer(other, Some(&first), size).await,
        Err(SessionError::Watching)
    ));
    assert!(matches!(
        other_remote.input.try_recv(),
        Err(TryRecvError::Empty)
    ));
    h.sessions
        .write_from_peer(other, Some(&other_grant), b"other".to_vec())
        .await
        .unwrap();
    h.sessions
        .resize_from_peer(other, Some(&other_grant), size)
        .await
        .unwrap();
    other_remote
        .expect_inputs(&[
            TerminalInput::Data(b"other".to_vec()),
            TerminalInput::Resize(size),
        ])
        .await;

    h.sessions
        .write_from_peer(id, Some(&first), b"first".to_vec())
        .await
        .unwrap();
    let (bytes, pending) = remote.input.recv().await.unwrap().at_writer().unwrap();
    assert_eq!(bytes, TerminalInput::Data(b"first".to_vec()));
    // Transport still owns the admitted write, even after it left the channel.
    assert!(matches!(
        h.sessions.take_control(id),
        Err(SessionError::ControlBusy)
    ));
    drop(pending);

    let next = h.sessions.take_control(id).unwrap();
    assert!(matches!(
        h.sessions.write_from_peer(id, Some(&first), vec![1]).await,
        Err(SessionError::Watching)
    ));
    assert!(matches!(
        h.sessions.resize_from_peer(id, Some(&first), size).await,
        Err(SessionError::Watching)
    ));
    h.sessions
        .resize_from_peer(id, Some(&next), size)
        .await
        .unwrap();
    assert_eq!(
        remote.input.recv().await.unwrap().at_writer().unwrap().0,
        TerminalInput::Resize(size)
    );
    remote
        .events
        .send(TerminalEvent::Resized(size))
        .await
        .unwrap();
    settle().await;
    assert!(matches!(
        h.sessions.take_local_control_at(id, 1),
        Err(SessionError::ControlChanged)
    ));
    assert_eq!(*state.borrow_and_update(), (false, 2, size));
    h.sessions.take_local_control_at(id, 2).unwrap();
    assert_eq!(*state.borrow_and_update(), (true, 3, size));
    assert!(matches!(
        h.sessions.resize_from_peer(id, Some(&next), size).await,
        Err(SessionError::Watching)
    ));
    assert!(matches!(
        h.sessions.write_from_peer(id, Some(&next), vec![1]).await,
        Err(SessionError::Watching)
    ));
    h.sessions.write(id, b"local".to_vec()).await.unwrap();
    assert_eq!(
        remote.input.recv().await.unwrap().at_writer().unwrap().0,
        TerminalInput::Data(b"local".to_vec())
    );
    h.sessions.resize(id, size).await.unwrap();
    assert_eq!(
        remote.input.recv().await.unwrap().at_writer().unwrap().0,
        TerminalInput::Resize(size)
    );
    assert!(matches!(remote.input.try_recv(), Err(TryRecvError::Empty)));
    other_remote
        .events
        .send(TerminalEvent::Resized(size))
        .await
        .unwrap();
    settle().await;
    let other_state = h.sessions.watch_local_control(other).unwrap();
    assert_eq!(*other_state.borrow(), (false, 1, size));
}

#[tokio::test(start_paused = true)]
async fn a_desktop_permit_reserved_before_handoff_cannot_admit_input_after_it() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    let permit = h.sessions.try_reserve_input(id).unwrap().unwrap();
    let _peer = h.sessions.take_control(id).unwrap();
    h.sessions.take_local_control(id).unwrap();
    let result = h.sessions.admit_text(
        id,
        permit,
        "old".into(),
        (
            Box::new(|_| panic!("revoked input reached writer")),
            Box::new(|_| {}),
        ),
        None,
    );
    assert!(matches!(result, Err(SessionError::Watching)));
    h.sessions.write(id, b"new".to_vec()).await.unwrap();
    assert_eq!(
        remote.input.recv().await.unwrap().at_writer().unwrap().0,
        TerminalInput::Data(b"new".to_vec())
    );
    assert!(matches!(remote.input.try_recv(), Err(TryRecvError::Empty)));
}

#[derive(Debug)]
struct Paired {
    shared: SessionId,
    own: SessionId,
}
impl DeviceAuthorizer for Paired {
    fn with_access(&self, connection: u64, id: SessionId, visit: &mut dyn FnMut(DeviceAccess)) {
        if let Some(access) = match connection {
            11 | 12 if id == self.shared => Some(DeviceAccess::MayTakeControl),
            12 if id == self.own => Some(DeviceAccess::MayTakeControl),
            13 if id == self.shared => Some(DeviceAccess::Watch),
            _ => None,
        } {
            visit(access);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn disconnect_during_attachment_withholds_the_snapshot_and_subscription() {
    #[derive(Debug)]
    struct Connection {
        connected: Mutex<bool>,
        checked: std::sync::mpsc::SyncSender<()>,
    }

    impl DeviceAuthorizer for Connection {
        fn with_access(&self, _: u64, _: SessionId, visit: &mut dyn FnMut(DeviceAccess)) {
            if *lock(&self.connected) {
                visit(DeviceAccess::Watch);
            }
            let _ = self.checked.try_send(());
        }
    }

    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    output(&remote, b"session before attachment").await;
    settle().await;

    let (checked, first_check) = std::sync::mpsc::sync_channel(1);
    let connection = Arc::new(Connection {
        connected: Mutex::new(true),
        checked,
    });
    h.sessions
        .set_device_authorizer(connection.clone())
        .unwrap();
    let control = h.sessions.control(id).unwrap();
    let result = std::thread::scope(|scope| {
        // Hold the history while the connection passes its admission check.
        let history = lock(&control.recent);
        let attach = scope.spawn(|| h.sessions.attach_authorized_device(11, id));
        first_check.recv_timeout(Duration::from_secs(5)).unwrap();
        *lock(&connection.connected) = false;
        drop(history);
        attach.join().unwrap()
    });
    assert!(matches!(result, Err(DeviceSessionError::NotAuthorized)));
    assert_eq!(control.device_output.get().unwrap().receiver_count(), 0);

    *lock(&connection.connected) = true;
    let (tail, mut view) = h.sessions.attach_authorized_device(12, id).unwrap();
    assert_eq!(tail, b"session before attachment");
    output(&remote, b"live").await;
    assert_eq!(&*view.next_output().await.unwrap(), b"live");
}

#[tokio::test(start_paused = true)]
async fn active_device_receives_output_after_primary_stalls_or_disconnects() {
    for disconnected in [false, true] {
        let h = Harness::new(SessionConfig {
            flush_bytes: 4,
            watermarks: Watermarks::new(8, 4).unwrap(),
            ..config()
        });
        let (id, remote) = h.open_ok();
        h.sessions
            .set_device_authorizer(Arc::new(Paired {
                shared: id,
                own: id,
            }))
            .unwrap();
        for _ in 0..3 {
            output(&remote, b"abcd").await;
            settle().await;
        }
        assert_eq!(h.sink.batches().len(), 3);
        if disconnected {
            h.sessions.acknowledge(id, FIRST_VIEW, 12).unwrap();
            h.sink.closed.store(true, Ordering::Relaxed);
            settle().await;
        }
        let (tail, mut device) = h.sessions.attach_authorized_device(11, id).unwrap();
        assert_eq!(tail, b"abcdabcdabcd");
        for _ in 0..4 {
            output(&remote, b"next").await;
            assert_eq!(&*device.next_output().await.unwrap(), b"next");
        }
        assert_eq!(remote.terminations(), 0);
        assert_eq!(h.sessions.open_count(), 1);
        assert_eq!(h.sink.batches().len(), 3);
        assert_eq!(h.sink.lost.load(Ordering::Relaxed), 0);
        if !disconnected {
            h.sessions.acknowledge(id, FIRST_VIEW, 12).unwrap();
            settle().await;
            assert_eq!(h.sink.output(), b"abcdabcdabcdnextnextnextnext");
            h.sessions.acknowledge(id, FIRST_VIEW, 16).unwrap();
            settle().await;
            output(&remote, b"both").await;
            assert_eq!(&*device.next_output().await.unwrap(), b"both");
            settle().await;
            assert_eq!(h.sink.output(), b"abcdabcdabcdnextnextnextnextboth");
            assert_eq!(h.sink.lost.load(Ordering::Relaxed), 0);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn desktop_backlog_overflow_reports_a_gap_and_reattaches_to_the_same_process() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 4,
        watermarks: Watermarks::new(8, 4).unwrap(),
        ..config()
    });
    let (id, remote) = h.open_ok();
    h.sessions
        .set_device_authorizer(Arc::new(Paired {
            shared: id,
            own: id,
        }))
        .unwrap();
    let (_, mut device) = h.sessions.attach_authorized_device(11, id).unwrap();
    output(&remote, b"abcdefghijkl").await;
    assert_eq!(&*device.next_output().await.unwrap(), b"abcdefghijkl");
    let backlog = vec![b'x'; RECENT_OUTPUT];
    output(&remote, &backlog).await;
    assert_eq!(&*device.next_output().await.unwrap(), &backlog[..]);
    output(&remote, b"overflow").await;
    assert_eq!(&*device.next_output().await.unwrap(), b"overflow");
    settle().await;
    assert_eq!(h.sink.gaps.load(Ordering::Relaxed), 1);
    assert_eq!(h.sink.lost.load(Ordering::Relaxed), 0);
    assert_eq!(h.sink.output(), b"abcdefghijkl");
    let (tail, mut desktop) = h.sessions.reattach_local_output(id).unwrap();
    assert_eq!(tail.len(), RECENT_OUTPUT);
    assert!(tail.ends_with(b"overflow"));
    output(&remote, b"recovered").await;
    assert_eq!(&*desktop.recv().await.unwrap(), b"recovered");
    assert_eq!(&*device.next_output().await.unwrap(), b"recovered");
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
    assert_eq!(remote.terminations(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_lagging_view_can_reattach_to_the_latest_tail() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    h.sessions
        .set_device_authorizer(Arc::new(Paired {
            shared: id,
            own: id,
        }))
        .unwrap();
    let (_, mut slow) = h.sessions.attach_authorized_device(13, id).unwrap();
    let (_, mut fast) = h.sessions.attach_authorized_device(11, id).unwrap();
    for byte in 0..70u8 {
        output(&remote, &[byte]).await;
        assert_eq!(&*fast.next_output().await.unwrap(), &[byte]);
    }
    assert!(matches!(
        slow.next_output().await,
        Err(DeviceSessionError::Output(
            broadcast::error::RecvError::Lagged(_)
        ))
    ));
    drop(slow);
    let (tail, mut resumed) = h.sessions.attach_authorized_device(13, id).unwrap();
    assert_eq!(tail, (0..70u8).collect::<Vec<_>>());
    output(&remote, b"new").await;
    assert_eq!(&*resumed.next_output().await.unwrap(), b"new");
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
async fn a_lagging_device_recovers_output_without_changing_the_controller() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    h.sessions
        .set_device_authorizer(Arc::new(Paired {
            shared: id,
            own: id,
        }))
        .unwrap();
    let (_, mut phone) = h.sessions.attach_authorized_device(11, id).unwrap();
    let (_, mut tablet) = h.sessions.attach_authorized_device(12, id).unwrap();
    phone.take_control().unwrap();

    for byte in 0..70u8 {
        output(&remote, &[byte]).await;
        assert_eq!(&*tablet.next_output().await.unwrap(), &[byte]);
    }
    assert!(matches!(
        phone.next_output().await,
        Err(DeviceSessionError::Output(
            broadcast::error::RecvError::Lagged(_)
        ))
    ));
    assert_eq!(
        phone.recover_output().unwrap(),
        (0..70u8).collect::<Vec<_>>()
    );
    output(&remote, b"live").await;
    assert_eq!(&*phone.next_output().await.unwrap(), b"live");
    assert_eq!(&*tablet.next_output().await.unwrap(), b"live");

    // Recovery of a watcher must leave the current controller's grant intact.
    assert!(tablet.recover_output().unwrap().ends_with(b"live"));
    assert!(matches!(
        tablet.resize(TerminalSize::default()).await,
        Err(DeviceSessionError::Session(SessionError::Watching))
    ));
    let size = TerminalSize::new(79, 23).unwrap();
    phone.write(b"after gap".to_vec()).await.unwrap();
    phone.resize(size).await.unwrap();
    for operation in [
        TerminalInput::Data(b"after gap".to_vec()),
        TerminalInput::Resize(size),
    ] {
        assert_eq!(
            remote.input.recv().await.unwrap().at_writer().unwrap().0,
            operation
        );
    }
    tablet.take_control().unwrap();
    // A superseded grant cannot become valid by recovering its output.
    phone.recover_output().unwrap();
    assert!(matches!(
        phone.write(b"old".to_vec()).await,
        Err(DeviceSessionError::Session(SessionError::Watching))
    ));
    assert!(matches!(remote.input.try_recv(), Err(TryRecvError::Empty)));
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
}

fn assert_watching(result: Result<(), DeviceSessionError>) {
    assert!(matches!(
        result.unwrap_err(),
        DeviceSessionError::Session(SessionError::Watching)
    ));
}

#[tokio::test(start_paused = true)]
async fn two_device_views_observe_one_process_and_only_the_holder_drives_it() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    assert!(matches!(
        h.sessions.attach_authorized_device(11, id),
        Err(DeviceSessionError::NotAuthorized)
    ));
    let (other_id, other_remote) = h.open_ok();
    h.sessions
        .set_device_authorizer(Arc::new(Paired {
            shared: id,
            own: other_id,
        }))
        .unwrap();
    assert!(matches!(
        h.sessions.attach_authorized_device(14, id),
        Err(DeviceSessionError::NotAuthorized)
    ));
    assert!(matches!(
        h.sessions.attach_authorized_device(11, other_id),
        Err(DeviceSessionError::NotAuthorized)
    ));
    let (_, mut observer) = h.sessions.attach_authorized_device(13, id).unwrap();
    assert!(matches!(
        observer.take_control(),
        Err(DeviceSessionError::NotAuthorized)
    ));

    output(&remote, b"before").await;
    settle().await;
    assert_eq!(&*observer.next_output().await.unwrap(), b"before");
    let (snapshot, mut phone) = h.sessions.attach_authorized_device(11, id).unwrap();
    assert_eq!(snapshot, b"before");
    output(&remote, b" between").await;
    assert_eq!(&*phone.next_output().await.unwrap(), b" between");
    let (snapshot, mut tablet) = h.sessions.attach_authorized_device(12, id).unwrap();
    assert_eq!(snapshot, b"before between");
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 2);
    assert_eq!(h.sessions.open_count(), 2);
    let size = TerminalSize::new(100, 40).unwrap();
    assert_watching(phone.write(vec![1]).await);
    assert_watching(tablet.resize(size).await);

    phone.take_control().unwrap();
    phone.write(b"phone".to_vec()).await.unwrap();
    phone.resize(size).await.unwrap();
    remote
        .expect_inputs(&[
            TerminalInput::Data(b"phone".to_vec()),
            TerminalInput::Resize(size),
        ])
        .await;

    // A view on another session belongs only to its own handle. Opening it
    // neither redirects this tablet's subscription nor claims this phone's input.
    let (_, mut other_view) = h.sessions.attach_authorized_device(12, other_id).unwrap();
    output(&other_remote, b"other").await;
    output(&remote, b" shared").await;
    assert_eq!(&*other_view.next_output().await.unwrap(), b"other");
    assert_eq!(&*phone.next_output().await.unwrap(), b" shared");
    assert_eq!(&*tablet.next_output().await.unwrap(), b" shared");

    tablet.take_control().unwrap();
    assert_watching(phone.write(vec![2]).await);
    assert_watching(phone.resize(size).await);
    let next_size = TerminalSize::new(80, 25).unwrap();
    tablet.write(b"tablet".to_vec()).await.unwrap();
    tablet.resize(next_size).await.unwrap();
    remote
        .expect_inputs(&[
            TerminalInput::Data(b"tablet".to_vec()),
            TerminalInput::Resize(next_size),
        ])
        .await;
    assert!(matches!(remote.input.try_recv(), Err(TryRecvError::Empty)));
    drop(tablet);
    let (_, mut reconnected) = h.sessions.attach_authorized_device(12, id).unwrap();
    assert_watching(reconnected.resize(size).await);
    reconnected.take_control().unwrap();
    reconnected.write(b"again".to_vec()).await.unwrap();
    assert_eq!(
        remote.input.recv().await.unwrap().at_writer().unwrap().0,
        TerminalInput::Data(b"again".to_vec())
    );
    // The transport cancels a pending read on disconnect. Starting another
    // read must still deliver the first subsequently published frame.
    assert!(
        tokio::time::timeout(Duration::from_millis(1), phone.next_output())
            .await
            .is_err()
    );
    output(&remote, b" still running").await;
    assert_eq!(&*phone.next_output().await.unwrap(), b" still running");
    drop(remote);
    assert!(matches!(
        phone.next_output().await,
        Err(DeviceSessionError::Output(
            broadcast::error::RecvError::Closed
        ))
    ));
}

// The transport would own these connection IDs and their authenticated
// bindings. This fixture drives only the host's session receiver.
#[derive(Debug, Default)]
struct Connections(Mutex<HashMap<(u64, SessionId), DeviceAccess>>);
impl DeviceAuthorizer for Connections {
    fn with_access(&self, connection: u64, id: SessionId, visit: &mut dyn FnMut(DeviceAccess)) {
        if let Some(&access) = lock(&self.0).get(&(connection, id)) {
            visit(access);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn device_disconnect_reconnect_takeover_and_revocation_reach_the_stream_once() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    let bindings = Arc::new(Connections::default());
    h.sessions.set_device_authorizer(bindings.clone()).unwrap();
    let first_connection = 11;
    let second_connection = 12;
    let reconnected = 13;
    let size = TerminalSize::new(101, 39).unwrap();
    let next_size = TerminalSize::new(79, 23).unwrap();
    lock(&bindings.0).insert((first_connection, id), DeviceAccess::MayTakeControl);
    lock(&bindings.0).insert((second_connection, id), DeviceAccess::MayTakeControl);
    let (_, mut phone) = h
        .sessions
        .attach_authorized_device(first_connection, id)
        .unwrap();
    let (_, mut tablet) = h
        .sessions
        .attach_authorized_device(second_connection, id)
        .unwrap();

    phone.take_control().unwrap();
    phone.write(b"phone".to_vec()).await.unwrap();
    phone.resize(size).await.unwrap();
    remote
        .expect_inputs(&[
            TerminalInput::Data(b"phone".to_vec()),
            TerminalInput::Resize(size),
        ])
        .await;
    assert!(matches!(remote.input.try_recv(), Err(TryRecvError::Empty)));

    tablet.take_control().unwrap();
    assert!(matches!(
        phone.write(b"still watching".to_vec()).await,
        Err(DeviceSessionError::Session(SessionError::Watching))
    ));
    assert!(matches!(
        phone.resize(size).await,
        Err(DeviceSessionError::Session(SessionError::Watching))
    ));
    lock(&bindings.0).remove(&(first_connection, id));
    assert!(matches!(
        phone.take_control(),
        Err(DeviceSessionError::NotAuthorized)
    ));
    drop(phone);

    lock(&bindings.0).insert((reconnected, id), DeviceAccess::MayTakeControl);
    let (_, mut phone) = h
        .sessions
        .attach_authorized_device(reconnected, id)
        .unwrap();
    assert!(matches!(
        phone.resize(size).await,
        Err(DeviceSessionError::Session(SessionError::Watching))
    ));
    assert!(matches!(remote.input.try_recv(), Err(TryRecvError::Empty)));
    phone.take_control().unwrap();
    assert!(matches!(
        tablet.write(b"old".to_vec()).await,
        Err(DeviceSessionError::Session(SessionError::Watching))
    ));
    assert!(matches!(
        tablet.resize(size).await,
        Err(DeviceSessionError::Session(SessionError::Watching))
    ));
    phone.write(b"reconnected".to_vec()).await.unwrap();
    phone.resize(next_size).await.unwrap();
    remote
        .expect_inputs(&[
            TerminalInput::Data(b"reconnected".to_vec()),
            TerminalInput::Resize(next_size),
        ])
        .await;

    lock(&bindings.0).remove(&(reconnected, id));
    assert!(matches!(
        phone.recover_output(),
        Err(DeviceSessionError::NotAuthorized)
    ));
    assert!(matches!(
        phone.write(b"closed".to_vec()).await,
        Err(DeviceSessionError::NotAuthorized)
    ));
    assert!(matches!(
        phone.resize(size).await,
        Err(DeviceSessionError::NotAuthorized)
    ));
    assert!(matches!(
        h.sessions.attach_authorized_device(reconnected, id),
        Err(DeviceSessionError::NotAuthorized)
    ));
    assert!(matches!(remote.input.try_recv(), Err(TryRecvError::Empty)));
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
async fn queued_device_input_and_resize_need_control_when_the_writer_resumes() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    let bindings = Arc::new(Connections::default());
    h.sessions.set_device_authorizer(bindings.clone()).unwrap();
    lock(&bindings.0).insert((11, id), DeviceAccess::MayTakeControl);
    lock(&bindings.0).insert((12, id), DeviceAccess::Watch);
    let (_, mut phone) = h.sessions.attach_authorized_device(11, id).unwrap();
    let (_, mut viewer) = h.sessions.attach_authorized_device(12, id).unwrap();
    let tap = tap_on(&h, id, TapKind::Recording);
    phone.take_control().unwrap();
    phone.write(b"queued".to_vec()).await.unwrap();
    phone
        .resize(TerminalSize::new(101, 39).unwrap())
        .await
        .unwrap();
    lock(&bindings.0).remove(&(11, id));
    assert!(remote.input.recv().await.unwrap().at_writer().is_none());
    // A transport can still hold this resize while waiting for a reply that will never come.
    let unanswered_resize = remote.input.recv().await.unwrap();
    assert!(unanswered_resize.clone().at_writer().is_none());
    assert!(lock(&tap.sizes).is_empty());
    h.sessions.take_local_control(id).unwrap();
    drop(unanswered_resize);
    let local_size = TerminalSize::new(79, 23).unwrap();
    h.sessions.write(id, b"local".to_vec()).await.unwrap();
    h.sessions.resize(id, local_size).await.unwrap();
    remote
        .expect_inputs(&[
            TerminalInput::Data(b"local".to_vec()),
            TerminalInput::Resize(local_size),
        ])
        .await;
    assert_eq!(*lock(&tap.sizes), [local_size]);
    output(&remote, b"still here").await;
    assert_eq!(&*viewer.next_output().await.unwrap(), b"still here");
    assert!(matches!(
        viewer.take_control(),
        Err(DeviceSessionError::NotAuthorized)
    ));
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn pending_first_write_rechecks_the_device_and_session_on_takeover() {
    use std::task::Poll;
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    let rights = Arc::new(Connections::default());
    h.sessions.set_device_authorizer(rights.clone()).unwrap();
    lock(&rights.0).insert((11, id), DeviceAccess::MayTakeControl);
    let (_, mut phone) = h.sessions.attach_authorized_device(11, id).unwrap();
    phone.take_control().unwrap();
    phone.write(b"old".to_vec()).await.unwrap();
    let (_, guard) = remote.input.recv().await.unwrap().split_delivery();
    let guard = guard.unwrap();
    assert_eq!(
        guard.poll_start(|| Poll::<usize>::Pending, |n| *n > 0),
        Poll::Pending
    );
    lock(&rights.0).remove(&(11, id));
    h.sessions.take_local_control(id).unwrap();
    assert_eq!(
        guard.poll_start(|| panic!("revoked write"), |_: &usize| true),
        Poll::Ready(None)
    );
    h.sessions.write(id, b"local".to_vec()).await.unwrap();
    remote
        .expect_inputs(&[TerminalInput::Data(b"local".to_vec())])
        .await;
}

#[tokio::test]
async fn a_dropped_device_view_cannot_deliver_its_queued_resize() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    let rights = Arc::new(Connections::default());
    h.sessions.set_device_authorizer(rights.clone()).unwrap();
    lock(&rights.0).insert((11, id), DeviceAccess::MayTakeControl);
    let (_, mut view) = h.sessions.attach_authorized_device(11, id).unwrap();
    view.take_control().unwrap();
    view.resize(TerminalSize::default()).await.unwrap();
    drop(view);
    assert!(remote.input.recv().await.unwrap().at_writer().is_none());
    h.sessions.take_local_control(id).unwrap();
}

#[tokio::test]
async fn a_partially_written_device_command_keeps_its_handoff_until_the_tail_finishes() {
    use std::task::Poll;
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    let rights = Arc::new(Connections::default());
    h.sessions.set_device_authorizer(rights.clone()).unwrap();
    lock(&rights.0).insert((11, id), DeviceAccess::MayTakeControl);
    let (_, mut device) = h.sessions.attach_authorized_device(11, id).unwrap();
    device.take_control().unwrap();
    device.write(b"ab".to_vec()).await.unwrap();
    let (_, guard) = remote.input.recv().await.unwrap().split_delivery();
    let guard = guard.unwrap();
    assert_eq!(
        guard.poll_start(|| Poll::Ready(1), |n| *n == 1),
        Poll::Ready(Some(1))
    );
    lock(&rights.0).remove(&(11, id));
    assert!(matches!(
        h.sessions.take_local_control(id),
        Err(SessionError::ControlBusy)
    ));
    assert_eq!(
        guard.poll_start(|| Poll::Ready(1), |n| *n == 1),
        Poll::Ready(Some(1))
    );
    drop(guard);
    h.sessions.take_local_control(id).unwrap();
}

#[tokio::test(start_paused = true)]
async fn operations_on_unknown_session_return_not_found() {
    let h = Harness::new(config());
    let ghost = SessionId::new(999);
    assert!(matches!(
        h.sessions.write(ghost, vec![1]).await,
        Err(SessionError::NotFound(_))
    ));
    assert!(matches!(
        h.sessions.resize(ghost, TerminalSize::default()).await,
        Err(SessionError::NotFound(_))
    ));
    assert!(matches!(
        h.sessions.acknowledge(ghost, FIRST_VIEW, 1),
        Err(SessionError::NotFound(_))
    ));
    assert!(matches!(
        h.sessions.close(ghost),
        Err(SessionError::NotFound(_))
    ));
    assert!(matches!(
        h.sessions.meta(ghost),
        Err(SessionError::NotFound(_))
    ));
}

#[tokio::test(start_paused = true)]
async fn the_sixty_fifth_session_is_refused_with_a_reason() {
    let h = Harness::new(SessionConfig::default());
    let remotes: Vec<_> = (0..64).map(|_| h.open_ok()).collect();
    let refused = h.open().expect_err("the 65th open is refused");
    assert_eq!(refused.to_string(), "cannot open more than 64 sessions");
    drop(remotes);
}

#[tokio::test(start_paused = true)]
async fn session_limit_is_enforced_until_a_session_ends() {
    let h = Harness::new(SessionConfig {
        max_sessions: 1,
        ..config()
    });
    let (_, remote) = h.open_ok();
    assert!(matches!(
        h.open(),
        Err(SessionError::LimitReached { max: 1 })
    ));
    assert_eq!(
        h.launcher.launches.load(Ordering::Relaxed),
        1,
        "a full table must not start a process"
    );

    remote
        .events
        .send(TerminalEvent::Exited { code: Some(0) })
        .await
        .unwrap();
    settle().await;
    h.open_ok();
}

#[tokio::test(start_paused = true)]
async fn failed_launch_reports_error_and_frees_the_slot() {
    let h = Harness::new(SessionConfig {
        max_sessions: 1,
        ..config()
    });
    h.launcher.fail_next.store(true, Ordering::Relaxed);
    assert!(matches!(
        h.open(),
        Err(SessionError::Launch(LaunchError::Spawn { .. }))
    ));
    h.open_ok();
}

#[tokio::test(start_paused = true)]
async fn unacknowledged_output_pauses_reading_until_view_catches_up() {
    // 4-byte batches; pause once more than 8 bytes are in flight.
    let h = Harness::with_launcher(
        FakeLauncher::with_event_capacity(2),
        SessionConfig {
            flush_bytes: 4,
            watermarks: Watermarks::new(8, 4).unwrap(),
            ..config()
        },
    );
    let (id, remote) = h.open_ok();

    for _ in 0..3 {
        output(&remote, &[b'x'; 4]).await;
        settle().await;
    }
    assert_eq!(
        h.sink.batches().len(),
        3,
        "12 bytes in flight > high watermark of 8"
    );

    remote
        .events
        .try_send(TerminalEvent::Output(vec![b'y'; 4]))
        .unwrap();
    remote
        .events
        .try_send(TerminalEvent::Output(vec![b'y'; 4]))
        .unwrap();
    assert!(matches!(
        remote.events.try_send(TerminalEvent::Output(vec![b'z'; 4])),
        Err(TrySendError::Full(_))
    ));
    settle().await;
    assert_eq!(h.sink.batches().len(), 3, "nothing delivered while paused");

    // 12 - 9 = 3 bytes in flight, below the low watermark of 4.
    h.sessions.acknowledge(id, FIRST_VIEW, 9).unwrap();
    settle().await;
    assert_eq!(
        h.sink.output().len(),
        20,
        "queued output drains after resume"
    );
}

#[tokio::test(start_paused = true)]
async fn closing_a_paused_session_terminates_it_and_frees_the_slot() {
    let h = Harness::with_launcher(
        FakeLauncher::with_event_capacity(2),
        SessionConfig {
            max_sessions: 1,
            flush_bytes: 4,
            watermarks: Watermarks::new(8, 4).unwrap(),
            ..config()
        },
    );
    let (id, remote) = h.open_ok();
    for _ in 0..3 {
        output(&remote, &[b'x'; 4]).await;
        settle().await;
    }
    remote
        .events
        .try_send(TerminalEvent::Output(vec![b'y'; 4]))
        .unwrap();
    remote
        .events
        .try_send(TerminalEvent::Output(vec![b'y'; 4]))
        .unwrap();
    settle().await;

    h.sessions.close(id).unwrap();
    settle().await;
    assert_eq!(remote.terminations(), 1, "close reaches a paused stream");

    // The closing pump drains the stream even though nothing acknowledges.
    remote
        .events
        .send(TerminalEvent::Output(vec![b'z'; 4]))
        .await
        .unwrap();
    remote
        .events
        .send(TerminalEvent::Exited { code: None })
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.sink.exits(), vec![None]);
    h.open_ok();
}

#[tokio::test(start_paused = true)]
async fn a_closed_view_leaves_the_stream_running() {
    let h = Harness::new(SessionConfig {
        flush_bytes: 1,
        ..config()
    });
    h.sink.closed.store(true, Ordering::Relaxed);
    let (id, remote) = h.open_ok();
    output(&remote, b"x").await;
    settle().await;
    assert_eq!((remote.terminations(), h.sessions.open_count()), (0, 1));
    h.sessions.close(id).unwrap();
    settle().await;
    assert_eq!((remote.terminations(), h.sessions.open_count()), (1, 0));
}

#[tokio::test(start_paused = true)]
async fn close_terminates_and_still_delivers_the_exit() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    h.sessions.close(id).unwrap();
    settle().await;
    assert_eq!(remote.terminations(), 1);
    assert!(matches!(
        h.sessions.close(id),
        Err(SessionError::NotFound(_))
    ));

    remote
        .events
        .send(TerminalEvent::Exited { code: None })
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.sink.exits(), vec![None]);
}

#[tokio::test(start_paused = true)]
async fn closed_stream_that_never_exits_is_released_after_the_grace_period() {
    let h = Harness::new(SessionConfig {
        max_sessions: 1,
        ..config()
    });
    let (id, remote) = h.open_ok();
    h.sessions.close(id).unwrap();
    settle().await;
    assert!(
        matches!(h.open(), Err(SessionError::LimitReached { .. })),
        "still within grace"
    );

    assert_eq!(remote.kills(), 0, "kill waits for the grace period");

    tokio::time::sleep(Duration::from_millis(2100)).await;
    assert_eq!(
        remote.kills(),
        1,
        "a stream that ignores termination is killed"
    );
    assert_eq!(h.sink.exits(), vec![None]);
    h.open_ok();
    drop(remote);
}

#[tokio::test(start_paused = true)]
async fn closing_while_behind_discards_output_instead_of_flooding_the_view() {
    let h = Harness::with_launcher(
        FakeLauncher::with_event_capacity(64),
        SessionConfig {
            flush_bytes: 4,
            watermarks: Watermarks::new(8, 4).unwrap(),
            ..config()
        },
    );
    let (id, remote) = h.open_ok();
    for _ in 0..3 {
        output(&remote, &[b'x'; 4]).await;
        settle().await;
    }
    let delivered_before_close = h.sink.output().len();
    h.sessions.close(id).unwrap();
    settle().await;

    // A process that ignores hang-up keeps writing; none of it reaches the view.
    for _ in 0..40 {
        output(&remote, &[b'y'; 4]).await;
    }
    remote
        .events
        .send(TerminalEvent::Exited { code: None })
        .await
        .unwrap();
    settle().await;
    assert_eq!(h.sink.output().len(), delivered_before_close);
    assert_eq!(h.sink.exits(), vec![None]);
}

#[tokio::test(start_paused = true)]
async fn in_flight_bytes_stay_within_high_watermark_plus_two_batches() {
    // H = 8, F = 4, chunks of up to C = 6: in flight must not exceed H + F + C = 18.
    let h = Harness::with_launcher(
        FakeLauncher::with_event_capacity(64),
        SessionConfig {
            flush_bytes: 4,
            watermarks: Watermarks::new(8, 4).unwrap(),
            ..config()
        },
    );
    let (_, remote) = h.open_ok();
    for len in [3, 6, 1, 6, 2, 5, 6, 6, 6, 6] {
        remote
            .events
            .try_send(TerminalEvent::Output(vec![b'z'; len]))
            .unwrap();
    }
    settle().await;
    let in_flight = h.sink.output().len();
    assert!(in_flight > 8, "paused only after crossing H");
    assert!(in_flight <= 18, "in flight {in_flight} > H + F + C");
}

#[tokio::test(start_paused = true)]
async fn a_lost_link_reaches_the_sink_and_retires_the_session() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    output(&remote, b"last words").await;
    remote.events.send(TerminalEvent::Lost).await.unwrap();
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // What came before the loss is shown first, then the loss, not an exit.
    assert_eq!(h.sink.output(), b"last words");
    assert_eq!(h.sink.lost.load(Ordering::Relaxed), 1);
    assert_eq!(h.sink.exits(), Vec::<Option<u32>>::new());
    assert_eq!(h.sessions.open_count(), 0);
    // Its last screen is kept until its tab closes.
    h.sessions.close(id).unwrap();
    assert!(matches!(
        h.sessions.close(id),
        Err(SessionError::NotFound(_))
    ));
}

#[derive(Debug, Default)]
struct RecordingTap {
    output: Mutex<Vec<u8>>,
    sizes: Mutex<Vec<TerminalSize>>,
    ended: AtomicUsize,
}

impl OutputTap for RecordingTap {
    fn output(&self, bytes: &[u8]) {
        lock(&self.output).extend_from_slice(bytes);
    }

    fn resize(&self, size: TerminalSize) {
        lock(&self.sizes).push(size);
    }

    fn end(&self) {
        self.ended.fetch_add(1, Ordering::Relaxed);
    }
}

#[tokio::test(start_paused = true)]
async fn a_tap_hears_what_the_view_gets_and_the_end() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    output(&remote, b"before ").await;
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let tap = Arc::new(RecordingTap::default());
    let previous = h
        .sessions
        .set_tap(
            id,
            TapKind::Recording,
            Some(Arc::clone(&tap) as Arc<dyn OutputTap>),
        )
        .unwrap();
    assert!(previous.is_none());
    output(&remote, b"one ").await;
    output(&remote, b"two").await;
    let size = TerminalSize::new(100, 30).unwrap();
    h.sessions.resize(id, size).await.unwrap();
    remote.expect_inputs(&[TerminalInput::Resize(size)]).await;
    remote
        .events
        .send(TerminalEvent::Exited { code: Some(0) })
        .await
        .unwrap();
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // What came before the tap is not its; the rest is, in order.
    assert_eq!(*lock(&tap.output), b"one two");
    assert_eq!(*lock(&tap.sizes), [size]);
    assert_eq!(tap.ended.load(Ordering::Relaxed), 1);
    assert_eq!(h.sink.output(), b"before one two");
}

#[tokio::test(start_paused = true)]
async fn a_tap_taken_off_hears_nothing_more_and_is_not_ended() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    let tap = Arc::new(RecordingTap::default());
    h.sessions
        .set_tap(
            id,
            TapKind::Recording,
            Some(Arc::clone(&tap) as Arc<dyn OutputTap>),
        )
        .unwrap();
    let off = h.sessions.set_tap(id, TapKind::Recording, None).unwrap();
    assert!(off.is_some());
    output(&remote, b"after").await;
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(lock(&tap.output).is_empty());
    drop(remote);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(tap.ended.load(Ordering::Relaxed), 0);
}

fn tap_on(h: &Harness, id: SessionId, kind: TapKind) -> Arc<RecordingTap> {
    let tap = Arc::new(RecordingTap::default());
    let previous = h
        .sessions
        .set_tap(id, kind, Some(Arc::clone(&tap) as Arc<dyn OutputTap>))
        .unwrap();
    assert!(previous.is_none());
    tap
}

#[tokio::test(start_paused = true)]
async fn a_recording_an_agent_and_an_outputs_tap_all_hear_the_session() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    let recording = tap_on(&h, id, TapKind::Recording);
    let agent = tap_on(&h, id, TapKind::Agent);
    let outputs = tap_on(&h, id, TapKind::Outputs);
    output(&remote, b"shared").await;
    let size = TerminalSize::new(120, 40).unwrap();
    h.sessions.resize(id, size).await.unwrap();
    remote.expect_inputs(&[TerminalInput::Resize(size)]).await;
    drop(remote);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    for tap in [&recording, &agent, &outputs] {
        assert_eq!(*lock(&tap.output), b"shared");
        assert_eq!(*lock(&tap.sizes), [size]);
        assert_eq!(tap.ended.load(Ordering::Relaxed), 1);
    }
}

#[tokio::test(start_paused = true)]
async fn taking_one_tap_off_leaves_the_other_kind_on() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    let recording = tap_on(&h, id, TapKind::Recording);
    let agent = tap_on(&h, id, TapKind::Agent);
    let off = h.sessions.set_tap(id, TapKind::Recording, None).unwrap();
    assert!(Arc::ptr_eq(
        &off.unwrap(),
        &(Arc::clone(&recording) as Arc<dyn OutputTap>)
    ));
    output(&remote, b"later").await;
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(lock(&recording.output).is_empty());
    assert_eq!(*lock(&agent.output), b"later");
    // Replacing the agent tap hands back the old one, still not ended.
    let second = Arc::new(RecordingTap::default());
    let replaced = h
        .sessions
        .set_tap(
            id,
            TapKind::Agent,
            Some(Arc::clone(&second) as Arc<dyn OutputTap>),
        )
        .unwrap();
    assert!(replaced.is_some());
    drop(remote);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(agent.ended.load(Ordering::Relaxed), 0);
    assert_eq!(second.ended.load(Ordering::Relaxed), 1);
    assert_eq!(recording.ended.load(Ordering::Relaxed), 0);
}

/// Gives local sessions the one tap.
#[derive(Debug)]
struct Maker {
    tap: Arc<RecordingTap>,
    asked: Mutex<Vec<SessionId>>,
}

impl TapMaker for Maker {
    fn tap(&self, session: SessionId, meta: &SessionMeta) -> Option<Arc<dyn OutputTap>> {
        lock(&self.asked).push(session);
        (meta.kind == tauminus_domain::SessionKind::Local)
            .then(|| Arc::clone(&self.tap) as Arc<dyn OutputTap>)
    }
}

#[tokio::test(start_paused = true)]
async fn a_made_tap_hears_the_first_byte() {
    let h = Harness::new(config());
    let maker = Arc::new(Maker {
        tap: Arc::new(RecordingTap::default()),
        asked: Mutex::default(),
    });
    h.sessions
        .set_outputs_tap_maker(Arc::clone(&maker) as Arc<dyn TapMaker>);
    let (events_tx, events) = mpsc::channel(64);
    let (input, _input_rx) = mpsc::channel(64);
    // Output is waiting before the pump starts.
    events_tx
        .send(TerminalEvent::Output(b"first".to_vec()))
        .await
        .unwrap();
    let id = h.sessions.attach(
        h.sessions.reserve().unwrap(),
        TerminalStream {
            input,
            events,
            terminator: Box::new(CountingTerminator::default()),
        },
        h.sink.clone(),
        SessionMeta::local(),
    );
    assert_eq!(*lock(&maker.asked), [id]);
    drop(events_tx);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(*lock(&maker.tap.output), b"first");
    assert_eq!(maker.tap.ended.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
async fn taking_the_outputs_tap_off_leaves_the_others_on() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    let recording = tap_on(&h, id, TapKind::Recording);
    let outputs = tap_on(&h, id, TapKind::Outputs);
    assert!(
        h.sessions
            .set_tap(id, TapKind::Outputs, None)
            .unwrap()
            .is_some()
    );
    output(&remote, b"later").await;
    drop(remote);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(lock(&outputs.output).is_empty());
    // Ended once, when it was taken off, not again with the session.
    assert_eq!(outputs.ended.load(Ordering::Relaxed), 1);
    assert_eq!(*lock(&recording.output), b"later");
    assert_eq!(recording.ended.load(Ordering::Relaxed), 1);
}

#[tokio::test(start_paused = true)]
async fn no_tap_of_either_kind_goes_on_an_ended_session() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    drop(remote);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    for kind in [TapKind::Recording, TapKind::Agent, TapKind::Outputs] {
        let tap = Arc::new(RecordingTap::default());
        assert!(
            h.sessions
                .set_tap(id, kind, Some(tap as Arc<dyn OutputTap>))
                .is_err()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_tail_keeps_the_last_output_across_chunks_and_counts_it_all() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    // More than the tail in one chunk, then a little: the tail rolls.
    let big = vec![b'x'; PROMPT_TAIL + 100];
    output(&remote, &big).await;
    output(&remote, b"[sudo] password for ops: ").await;
    settle().await;
    let (tail, received) = h.sessions.tail(id).unwrap();
    assert_eq!(tail.len(), PROMPT_TAIL);
    assert!(tail.ends_with(b"[sudo] password for ops: "));
    assert_eq!(received, (big.len() + 25) as u64);
    // One fill per output count.
    assert!(h.sessions.mark_filled(id, received).unwrap());
    assert!(!h.sessions.mark_filled(id, received).unwrap());
    output(&remote, b"\r\n").await;
    settle().await;
    let (_, after) = h.sessions.tail(id).unwrap();
    assert!(h.sessions.mark_filled(id, after).unwrap());
}

#[tokio::test(start_paused = true)]
async fn output_after_what_the_view_parsed_moves_the_prompt_on_only_with_a_new_line() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    output(&remote, b"$ ").await;
    settle().await;
    let seen = h.sessions.received(id).unwrap();
    assert!(!h.sessions.moved_on(id, seen).unwrap());
    // The echo of typed keys keeps the line.
    output(&remote, b"ls -l").await;
    settle().await;
    assert!(!h.sessions.moved_on(id, seen).unwrap());
    // A view ahead of the count, as after a reopen, holds nothing back.
    assert!(!h.sessions.moved_on(id, seen + 1000).unwrap());
    output(&remote, b"\r\n").await;
    settle().await;
    assert!(h.sessions.moved_on(id, seen).unwrap());
    // A prompt drawn over the line without a line feed.
    let seen = h.sessions.received(id).unwrap();
    output(&remote, b"\r\x1b[K\x1b]133;A\x07$ ").await;
    settle().await;
    assert!(h.sessions.moved_on(id, seen).unwrap());
    // A mark split at what the view parsed.
    let seen = h.sessions.received(id).unwrap();
    output(&remote, b"\x1b]13").await;
    settle().await;
    let split = h.sessions.received(id).unwrap();
    output(&remote, b"3;A\x07$ ").await;
    settle().await;
    assert!(h.sessions.moved_on(id, split).unwrap());
    assert!(h.sessions.moved_on(id, seen).unwrap());
    // More output than is kept: what came may hold a new line.
    let seen = h.sessions.received(id).unwrap();
    output(&remote, &vec![b'x'; RECENT_OUTPUT + 1]).await;
    settle().await;
    assert!(h.sessions.moved_on(id, seen).unwrap());
}

#[test]
fn recent_output_keeps_the_last_bytes_in_order_across_the_wrap() {
    let mut recent = Recent::default();
    let mut all = Vec::new();
    // Chunks of odd sizes, crossing the end of the ring many times.
    for (i, size) in [1, 700, RECENT_OUTPUT - 3, 5000, 1, RECENT_OUTPUT, 9000, 7]
        .into_iter()
        .enumerate()
    {
        let chunk: Vec<u8> = (0..size)
            .map(|j| u8::try_from((i * 31 + j) % 251).unwrap())
            .collect();
        recent.push(&chunk);
        all.extend_from_slice(&chunk);
        let keep = all.len().min(RECENT_OUTPUT);
        assert_eq!(
            recent.last(RECENT_OUTPUT),
            all[all.len() - keep..],
            "after {i}"
        );
        assert_eq!(
            recent.last(PROMPT_TAIL),
            all[all.len() - keep.min(PROMPT_TAIL)..],
            "tail after {i}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn recent_output_holds_what_the_session_showed() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    output(&remote, b"make: *** [all] Error 2\r\n").await;
    settle().await;
    assert_eq!(
        h.sessions.recent(id).unwrap(),
        b"make: *** [all] Error 2\r\n"
    );
}

mod transfers {
    //! Files a host sends with `sz`, through a session's pump.

    use tauminus_domain::SessionKind;
    use zmodem2::{Action as Wire, Event as WireEvent, FileInfo, Position, Sender};

    use super::*;
    use tauminus_domain::Wants;

    use crate::ports::{
        PartFile, ReceiveFolder, TransferAnswer, TransferEvent, TransferHost, TransferKind,
    };

    #[derive(Debug, Default)]
    pub(super) struct Host {
        pub(super) offers: AtomicUsize,
        /// Times the latest offer was told again, for a view that came late.
        told_again: AtomicUsize,
        pub(super) wants: Mutex<Option<Wants>>,
        pub(super) kind: Mutex<Option<TransferKind>>,
        events: Mutex<Vec<TransferEvent>>,
    }

    impl TransferHost for Host {
        fn offered(&self, _id: SessionId, offer: u64, wants: Wants, kind: TransferKind) {
            *lock(&self.wants) = Some(wants);
            *lock(&self.kind) = Some(kind);
            if offer == self.offers.load(Ordering::Relaxed) as u64 {
                self.told_again.fetch_add(1, Ordering::Relaxed);
                return;
            }
            let before = self.offers.fetch_add(1, Ordering::Relaxed);
            assert_eq!(offer, before as u64 + 1, "offers are numbered from 1");
        }

        fn event(&self, _id: SessionId, event: TransferEvent) {
            lock(&self.events).push(event);
        }
    }

    impl Host {
        pub(super) fn events(&self) -> Vec<TransferEvent> {
            lock(&self.events).clone()
        }
    }

    /// Files kept in memory, by name.
    #[derive(Debug, Default, Clone)]
    pub(super) struct Folder(
        pub(super) Arc<Mutex<HashMap<String, Vec<u8>>>>,
        /// Files discarded half written.
        pub(super) Arc<AtomicUsize>,
    );

    #[derive(Debug)]
    struct Part {
        name: String,
        bytes: Vec<u8>,
        into: Folder,
    }

    impl ReceiveFolder for Folder {
        fn create(&mut self, name: &str) -> std::io::Result<(String, Box<dyn PartFile>)> {
            Ok((
                name.to_owned(),
                Box::new(Part {
                    name: name.to_owned(),
                    bytes: Vec::new(),
                    into: self.clone(),
                }),
            ))
        }

        fn shown(&self) -> String {
            "Downloads".into()
        }
    }

    impl PartFile for Part {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
            self.bytes.extend_from_slice(bytes);
            Ok(())
        }

        fn finish(self: Box<Self>) -> std::io::Result<()> {
            lock(&self.into.0).insert(self.name, self.bytes);
            Ok(())
        }

        fn discard(self: Box<Self>) {
            self.into.1.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct World {
        sessions: Arc<SessionManager>,
        id: SessionId,
        events: mpsc::Sender<TerminalEvent>,
        input: mpsc::Receiver<TerminalInput>,
        host: Arc<Host>,
        sink: RecordingSink,
    }

    /// A session of a stream the caller runs.
    pub(super) struct Attached {
        pub(super) sessions: Arc<SessionManager>,
        pub(super) id: SessionId,
        pub(super) host: Arc<Host>,
        pub(super) sink: RecordingSink,
    }

    impl Attached {
        pub(super) fn with_stream(
            input_tx: mpsc::Sender<TerminalInput>,
            events: mpsc::Receiver<TerminalEvent>,
        ) -> Self {
            let sessions = Arc::new(SessionManager::new(config()));
            let host = Arc::new(Host::default());
            sessions.set_transfer_host(Arc::clone(&host) as Arc<dyn TransferHost>);
            let sink = RecordingSink::default();
            let id = attach(&sessions, input_tx, events, &sink);
            Self {
                sessions,
                id,
                host,
                sink,
            }
        }
    }

    fn attach(
        sessions: &SessionManager,
        input_tx: mpsc::Sender<TerminalInput>,
        events: mpsc::Receiver<TerminalEvent>,
        sink: &RecordingSink,
    ) -> SessionId {
        sessions.attach(
            sessions.reserve().unwrap(),
            TerminalStream {
                input: input_tx,
                events,
                terminator: Box::new(CountingTerminator::default()),
            },
            sink.clone(),
            SessionMeta {
                transfers: true,
                ..SessionMeta::of(SessionKind::Ssh)
            },
        )
    }

    fn world() -> World {
        let sessions = Arc::new(SessionManager::new(config()));
        let host = Arc::new(Host::default());
        sessions.set_transfer_host(Arc::clone(&host) as Arc<dyn TransferHost>);
        let (events_tx, events) = mpsc::channel(64);
        let (input_tx, input) = mpsc::channel(64);
        let sink = RecordingSink::default();
        let id = attach(&sessions, input_tx, events, &sink);
        World {
            sessions,
            id,
            events: events_tx,
            input,
            host,
            sink,
        }
    }

    pub(super) async fn until(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..400 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!("never: {what}");
    }

    const OFFER: &[u8] = b"rz\r**\x18B00000000000000\r\x8a\x11";

    #[tokio::test]
    async fn a_transfer_offer_before_handoff_refuses_automatic_input_until_declined() {
        let mut w = world();
        let (peer_tx, _peer_input) = mpsc::channel(8);
        let (_keep_peer, peer_events) = mpsc::channel(8);
        let peer = attach(&w.sessions, peer_tx, peer_events, &RecordingSink::default());
        let guards = [crate::agents::InputGuard {
            session: w.id,
            epoch: 0,
            seen: None,
        }];
        // A broadcast was ready for both panes before the new offer.
        let control = w.sessions.control(w.id).unwrap();
        assert!(SessionManager::gate(&control, false).unwrap());
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("transfer offer", || {
            w.host.offers.load(Ordering::Relaxed) == 1
        })
        .await;
        for target in [w.id, peer] {
            let mut calls = 0;
            let result = w.sessions.start_guarded_input(target, &guards, &[], || {
                calls += 1;
                std::task::Poll::Ready(true)
            });
            assert_eq!(result, Err(Refusal::Transferring), "write at {target:?}");
            assert_eq!(calls, 0);
        }
        assert!(w.input.try_recv().is_err());
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Decline)
            .unwrap();
        until("decline", || SessionManager::gate(&control, false).is_ok()).await;
        assert_eq!(
            w.sessions
                .start_guarded_input(peer, &guards, &[], || std::task::Poll::Ready(true)),
            Ok(())
        );
    }

    #[tokio::test]
    async fn an_offer_waits_for_the_user_and_a_decline_shows_it_as_it_came() {
        let mut w = world();
        let mut printed = b"$ cat notes\r\n".to_vec();
        printed.extend_from_slice(OFFER);
        w.events.send(TerminalEvent::Output(printed)).await.unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        // Shown up to the offer; nothing sent back; no keys in.
        until("the text before", || {
            w.sink.output() == b"$ cat notes\r\nrz\r"
        })
        .await;
        assert!(w.input.try_recv().is_err());
        assert!(matches!(
            w.sessions.write(w.id, b"ls\r".to_vec()).await,
            Err(SessionError::Transferring)
        ));
        w.events
            .send(TerminalEvent::Output(b" more".to_vec()))
            .await
            .unwrap();
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Decline)
            .unwrap();
        let mut whole = b"$ cat notes\r\n".to_vec();
        whole.extend_from_slice(OFFER);
        whole.extend_from_slice(b" more");
        until("the held output", || w.sink.output() == whole).await;
        assert!(w.input.try_recv().is_err(), "nothing went to the host");
        w.sessions.write(w.id, b"ls\r".to_vec()).await.unwrap();
        assert_eq!(w.host.events(), vec![TransferEvent::Declined]);
        // `sz` asking again at once is not offered again.
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(w.host.offers.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_view_that_comes_during_a_transfer_is_told_where_it_stands() {
        let w = world();
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        // The page that was asked is gone: the one after it is asked again.
        w.sessions.page_gone();
        w.sessions
            .attach_view(w.id, RecordingSink::default())
            .await
            .unwrap();
        assert_eq!(w.host.told_again.load(Ordering::Relaxed), 1);
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Receive(Box::new(Folder::default())),
            )
            .unwrap();
        until("the start", || !w.host.events().is_empty()).await;
        let before = w.host.events().len();
        w.sessions
            .attach_view(w.id, RecordingSink::default())
            .await
            .unwrap();
        assert_eq!(w.host.told_again.load(Ordering::Relaxed), 1);
        assert!(w.host.events().len() > before, "{:?}", w.host.events());
    }

    #[tokio::test]
    async fn after_a_stop_the_rest_of_the_files_is_dropped_and_text_shows_again() {
        let mut w = world();
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Receive(Box::new(Folder::default())),
            )
            .unwrap();
        until("the start", || !w.host.events().is_empty()).await;
        let shown = w.sink.output().len();
        w.sessions.cancel_transfer(w.id).unwrap();
        until("the stop", || {
            matches!(w.host.events().last(), Some(TransferEvent::Failed { .. }))
        })
        .await;
        // The host is told to stop: CAN, five or more.
        let mut sent = Vec::new();
        while let Ok(TerminalInput::Data(bytes)) = w.input.try_recv() {
            sent.extend(bytes);
        }
        assert!(sent.windows(5).any(|x| x == [0x18; 5]), "{sent:?}");
        // What it had sent already: data with ZDLE, and bytes that are not
        // UTF-8.
        for chunk in [&b"\x93\x18h\x01\xfe"[..], &[0xc3, 0x28, 0x00, 0xff]] {
            w.events
                .send(TerminalEvent::Output(chunk.to_vec()))
                .await
                .unwrap();
        }
        // Text of a file, cut where it holds no ZDLE: nobody typed, so it
        // is still the file's, before and after the host goes quiet.
        w.events
            .send(TerminalEvent::Output(b"db_password=hunter2\n".to_vec()))
            .await
            .unwrap();
        // Ctrl+C again, as users press it: not typing.
        w.sessions.write(w.id, b"\x03".to_vec()).await.unwrap();
        w.events
            .send(TerminalEvent::Output(b"AWS_SECRET=abc123\n".to_vec()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(w.sink.output().len(), shown, "nothing of the file shows");
        // Typed: the shell answers, and shows.
        w.sessions.write(w.id, b"\r".to_vec()).await.unwrap();
        w.events
            .send(TerminalEvent::Output(b"\r\n$ ".to_vec()))
            .await
            .unwrap();
        until("the prompt", || w.sink.output().ends_with(b"\r\n$ ")).await;
        assert_eq!(&w.sink.output()[shown..], b"\r\n$ ");
    }

    #[tokio::test]
    async fn typing_during_the_stop_still_drops_file_data() {
        let mut w = world();
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Receive(Box::new(Folder::default())),
            )
            .unwrap();
        until("the start", || !w.host.events().is_empty()).await;
        let shown = w.sink.output().len();
        w.sessions.cancel_transfer(w.id).unwrap();
        until("the stop", || {
            matches!(w.host.events().last(), Some(TransferEvent::Failed { .. }))
        })
        .await;
        while w.input.try_recv().is_ok() {}
        w.sessions.write(w.id, b"x".to_vec()).await.unwrap();
        // Typed, but this is the file's: it carries ZDLE.
        w.events
            .send(TerminalEvent::Output(b"data\x18hmore".to_vec()))
            .await
            .unwrap();
        w.events
            .send(TerminalEvent::Output(b"x".to_vec()))
            .await
            .unwrap();
        until("the echo", || w.sink.output().len() > shown).await;
        assert_eq!(&w.sink.output()[shown..], b"x");
    }

    #[tokio::test]
    async fn an_offer_cut_across_reads_is_found_and_shown_once_when_declined() {
        for cut in [4, 8, 12, 20] {
            let w = world();
            let mut printed = b"motd ".to_vec();
            printed.extend_from_slice(OFFER);
            let (first, second) = printed.split_at(cut);
            for part in [first, second] {
                w.events
                    .send(TerminalEvent::Output(part.to_vec()))
                    .await
                    .unwrap();
            }
            until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
            w.sessions
                .answer_transfer(w.id, 1, TransferAnswer::Decline)
                .unwrap();
            until("the held output", || w.sink.output() == printed).await;
        }
    }

    #[tokio::test]
    async fn an_offer_left_waiting_past_256_kib_is_declined_and_shown_whole() {
        let w = world();
        let mut whole = OFFER.to_vec();
        let mut chunks = vec![OFFER.to_vec()];
        for i in 0..40u8 {
            let chunk = vec![b'a' + i % 26; 8 << 10];
            whole.extend_from_slice(&chunk);
            chunks.push(chunk);
        }
        // Sent from a task: the session holds back while the view is behind.
        let events = w.events.clone();
        tokio::spawn(async move {
            for chunk in chunks {
                events.send(TerminalEvent::Output(chunk)).await.unwrap();
            }
        });
        // The view keeps up, acknowledging what it parsed.
        let mut acked = 0;
        until("all of it", || {
            let shown = w.sink.output().len();
            w.sessions
                .acknowledge(w.id, FIRST_VIEW, shown - acked)
                .unwrap();
            acked = shown;
            w.sink.output() == whole
        })
        .await;
        assert_eq!(w.host.events(), vec![TransferEvent::Declined]);
    }

    #[tokio::test]
    async fn a_host_that_reads_no_replies_is_stopped() {
        let w = world();
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Receive(Box::new(Folder::default())),
            )
            .unwrap();
        // Headers that each get a reply, and the test reads none of them:
        // more than the session's input queue holds.
        let header = &OFFER[3..];
        for _ in 0..120 {
            w.events
                .send(TerminalEvent::Output(header.repeat(1000)))
                .await
                .unwrap();
            if matches!(w.host.events().last(), Some(TransferEvent::Failed { .. })) {
                break;
            }
        }
        until("the stop", || {
            matches!(
                w.host.events().last(),
                Some(TransferEvent::Failed { reason }) if reason.contains("stopped reading")
            )
        })
        .await;
    }

    #[tokio::test]
    async fn ctrl_c_declines_an_offer() {
        let w = world();
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        // Typed with other keys, in one write.
        w.sessions.write_text(w.id, "q\u{3}".into()).await.unwrap();
        until("the decline", || {
            w.host.events() == vec![TransferEvent::Declined]
        })
        .await;
    }

    #[derive(Debug)]
    struct ObservedDeviceGrant {
        session: Arc<SessionControl>,
        claimed: AtomicBool,
        cancelled_offer: AtomicU64,
    }

    impl DeviceAuthorizer for ObservedDeviceGrant {
        fn with_access(&self, _: u64, _: SessionId, visit: &mut dyn FnMut(DeviceAccess)) {
            visit(DeviceAccess::MayTakeControl);
            // Sample the effects at the instant the host can next change this grant.
            let controller = self.session.controller.try_lock().unwrap();
            self.claimed
                .store(controller.holder.is_some(), Ordering::Relaxed);
            self.cancelled_offer.store(
                self.session.transfer_cancel_offer.load(Ordering::Relaxed),
                Ordering::Relaxed,
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_device_claim_and_transfer_interrupt_complete_inside_the_live_grant() {
        let w = world();
        let rights = Arc::new(ObservedDeviceGrant {
            session: w.sessions.control(w.id).unwrap(),
            claimed: false.into(),
            cancelled_offer: 0.into(),
        });
        w.sessions.set_device_authorizer(rights.clone()).unwrap();
        let (_, mut device) = w.sessions.attach_authorized_device(11, w.id).unwrap();
        device.take_control().unwrap();
        assert!(rights.claimed.load(Ordering::Relaxed));

        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("transfer offer", || {
            w.host.offers.load(Ordering::Relaxed) == 1
        })
        .await;
        let (offer, _) = w.sessions.waiting_offer(w.id).unwrap().unwrap();
        device.write(vec![3]).await.unwrap();
        assert_eq!(rights.cancelled_offer.load(Ordering::Relaxed), offer);
        until("declined", || w.host.events() == [TransferEvent::Declined]).await;
    }

    type Files = [(&'static [u8], Vec<u8>)];

    /// A host running `sz` for `files` against the session, until it is
    /// done (true) or `stop` holds (false). `waiting` runs whenever the
    /// host waits for the session.
    async fn host_sends(
        w: &mut World,
        files: &Files,
        mut waiting: impl FnMut(&World),
        stop: impl Fn(&World) -> bool,
    ) -> bool {
        let mut sender = Sender::new().unwrap();
        let size = |data: &Vec<u8>| Some(Position::new(u32::try_from(data.len()).unwrap()));
        sender
            .start_file(FileInfo::new(files[0].0, size(&files[0].1)))
            .unwrap();
        let mut index = 0;
        let mut to_sender: Vec<u8> = Vec::new();
        for _ in 0..200_000 {
            if stop(w) {
                return false;
            }
            match sender.poll() {
                Wire::WriteWire(bytes) => {
                    let n = bytes.len();
                    w.events
                        .send(TerminalEvent::Output(bytes.to_vec()))
                        .await
                        .unwrap();
                    sender.wire_written(n);
                }
                Wire::ReadFile { offset, max_len } => {
                    let data = &files[index].1;
                    let from = offset.get() as usize;
                    let to = (from + max_len).min(data.len());
                    sender.submit_file(&data[from..to]).unwrap();
                }
                Wire::Event(WireEvent::FileCompleted) => {
                    index += 1;
                    if let Some((name, data)) = files.get(index) {
                        sender.start_file(FileInfo::new(name, size(data))).unwrap();
                    } else {
                        sender.finish().unwrap();
                    }
                }
                Wire::Event(WireEvent::SessionCompleted) => return true,
                _ => {
                    waiting(w);
                    if let Ok(Some(TerminalInput::Data(reply))) =
                        tokio::time::timeout(Duration::from_millis(20), w.input.recv()).await
                    {
                        to_sender.extend(reply);
                    }
                    let taken = sender.submit_wire(&to_sender).unwrap();
                    to_sender.drain(..taken);
                }
            }
        }
        panic!("the host never finished");
    }

    fn big() -> Vec<u8> {
        (0..300_000u32).map(|i| (i * 7).to_le_bytes()[0]).collect()
    }

    /// Accepts offer 1 into `folder` once it is made.
    fn accept(folder: &Folder) -> impl FnMut(&World) + '_ {
        move |w: &World| {
            if w.host.offers.load(Ordering::Relaxed) == 1 && w.host.events().is_empty() {
                w.sessions
                    .answer_transfer(w.id, 1, TransferAnswer::Receive(Box::new(folder.clone())))
                    .unwrap();
            }
        }
    }

    fn started(w: &World) -> usize {
        w.host
            .events()
            .iter()
            .filter(|e| matches!(e, TransferEvent::Started { .. }))
            .count()
    }

    #[tokio::test]
    async fn accepted_files_are_saved_and_never_shown_or_recorded() {
        let mut w = world();
        let folder = Folder::default();
        let files = [
            (&b"a.txt"[..], b"hello\n".to_vec()),
            (&b"big.bin"[..], big()),
        ];
        // Clicked twice: every wait answers, as a double click would.
        let done = host_sends(
            &mut w,
            &files,
            |w| {
                if w.host.offers.load(Ordering::Relaxed) == 1 {
                    w.sessions
                        .answer_transfer(w.id, 1, TransferAnswer::Receive(Box::new(folder.clone())))
                        .unwrap();
                }
            },
            |_| false,
        )
        .await;
        assert!(done, "the host finished");
        w.events
            .send(TerminalEvent::Output(b"OO\r\n$ ".to_vec()))
            .await
            .unwrap();
        until("the prompt after", || w.sink.output().ends_with(b"$ ")).await;
        assert_eq!(lock(&folder.0).get("a.txt"), Some(&b"hello\n".to_vec()));
        assert!(
            lock(&folder.0)
                .get("big.bin")
                .is_some_and(|got| *got == big())
        );
        // The view saw the prompt alone: no file byte, no header, no `OO`.
        assert_eq!(w.sink.output(), b"$ ");
        assert!(
            !w.sessions
                .recent(w.id)
                .unwrap()
                .windows(6)
                .any(|x| x == b"hello\n")
        );
        assert!(matches!(
            w.host.events().last(),
            Some(TransferEvent::Finished { files, more_files: 0, .. })
                if files == &vec!["a.txt".to_owned(), "big.bin".to_owned()]
        ));
        w.sessions.write(w.id, b"ls\r".to_vec()).await.unwrap();
        while w.input.try_recv().is_ok() {}

        // A cancel with nothing to cancel, the answers left from the double
        // click, and one given ahead for the next offer, do nothing to it:
        // it waits for the user.
        w.sessions.cancel_transfer(w.id).unwrap();
        w.sessions
            .answer_transfer(w.id, 2, TransferAnswer::Receive(Box::new(folder.clone())))
            .unwrap();
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("the second offer", || {
            w.host.offers.load(Ordering::Relaxed) == 2
        })
        .await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(started(&w), 1);
        assert!(matches!(
            w.host.events().last(),
            Some(TransferEvent::Finished { .. })
        ));
        assert!(w.input.try_recv().is_err(), "nothing went to the host");
        // A cancel asked for offer 1 that reaches the pump only now: it
        // stops nothing of offer 2.
        {
            let control = w.sessions.control(w.id).unwrap();
            control.transfer_cancel_offer.store(1, Ordering::Relaxed);
            control.transfer_cancel.notify_one();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(matches!(
            w.host.events().last(),
            Some(TransferEvent::Finished { .. })
        ));
        // Its own number answers it.
        w.sessions
            .answer_transfer(w.id, 2, TransferAnswer::Decline)
            .unwrap();
        until("the decline", || {
            matches!(w.host.events().last(), Some(TransferEvent::Declined))
        })
        .await;
    }

    #[tokio::test]
    async fn a_stop_mid_file_removes_it_and_tells_the_host() {
        let mut w = world();
        let folder = Folder::default();
        let files = [(&b"big.bin"[..], big())];
        let receiving = |w: &World| {
            w.host
                .events()
                .iter()
                .any(|e| matches!(e, TransferEvent::File { .. }))
        };
        assert!(!host_sends(&mut w, &files, accept(&folder), receiving).await);
        w.sessions.cancel_transfer(w.id).unwrap();
        until("the stop", || {
            matches!(w.host.events().last(), Some(TransferEvent::Failed { .. }))
        })
        .await;
        assert_eq!(folder.1.load(Ordering::Relaxed), 1, "the part file went");
        assert!(lock(&folder.0).is_empty());
        let mut sent = Vec::new();
        while let Ok(TerminalInput::Data(bytes)) = w.input.try_recv() {
            sent.extend(bytes);
        }
        assert!(sent.windows(5).any(|x| x == [0x18; 5]));
    }

    #[tokio::test]
    async fn a_session_that_ends_mid_file_removes_it_and_says_so() {
        let mut w = world();
        let folder = Folder::default();
        let files = [(&b"big.bin"[..], big())];
        let receiving = |w: &World| {
            w.host
                .events()
                .iter()
                .any(|e| matches!(e, TransferEvent::File { .. }))
        };
        assert!(!host_sends(&mut w, &files, accept(&folder), receiving).await);
        w.events.send(TerminalEvent::Lost).await.unwrap();
        until("the end", || {
            matches!(
                w.host.events().last(),
                Some(TransferEvent::Failed { reason }) if reason == "the session ended"
            )
        })
        .await;
        assert_eq!(folder.1.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn closing_mid_file_shows_none_of_it() {
        let mut w = world();
        let folder = Folder::default();
        let files = [(&b"big.bin"[..], big())];
        let receiving = |w: &World| {
            w.host
                .events()
                .iter()
                .any(|e| matches!(e, TransferEvent::File { .. }))
        };
        assert!(!host_sends(&mut w, &files, accept(&folder), receiving).await);
        let shown = w.sink.output().len();
        w.sessions.close(w.id).unwrap();
        w.events
            .send(TerminalEvent::Output(b"secret file text".to_vec()))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(w.sink.output().len(), shown);
    }

    /// A local file in memory.
    #[derive(Debug)]
    struct MemFile(&'static str, Vec<u8>);

    impl crate::ports::OutgoingFile for MemFile {
        fn name(&self) -> &str {
            self.0
        }

        fn size(&self) -> u64 {
            self.1.len() as u64
        }

        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let from = usize::try_from(offset).unwrap().min(self.1.len());
            let n = buf.len().min(self.1.len() - from);
            buf[..n].copy_from_slice(&self.1[from..from + n]);
            Ok(n)
        }
    }

    /// Files a host got, by name, in order.
    type Got = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

    /// The ZRINIT `rz` prints as it starts.
    const RZ: &[u8] = b"rz waiting to receive.**\x18B0100000023be50\r\x8a\x11";

    /// `rz` on the host: reads the session's input, answers through its
    /// output, and keeps the files, by name, in `got`. It skips `skip`.
    fn rz(
        mut input: mpsc::Receiver<TerminalInput>,
        events: mpsc::Sender<TerminalEvent>,
        got: Got,
        skip: &'static str,
        last: &'static [u8],
    ) {
        tokio::spawn(async move {
            let mut host = zmodem2::Receiver::new().unwrap();
            host.set_manual_file_accept(true);
            while let Some(message) = input.recv().await {
                let TerminalInput::Data(bytes) = message else {
                    continue;
                };
                let mut at = 0;
                loop {
                    let mut reply = Vec::new();
                    let mut ended = false;
                    loop {
                        match host.poll() {
                            Wire::WriteWire(out) => {
                                let n = out.len();
                                reply.extend_from_slice(out);
                                host.wire_written(n);
                            }
                            Wire::Event(WireEvent::FileStarted(info)) => {
                                let name = String::from_utf8_lossy(info.name).into_owned();
                                if name == skip {
                                    host.skip_file().unwrap();
                                } else {
                                    lock(&got).push((name, Vec::new()));
                                    host.accept_file_at(0).unwrap();
                                }
                            }
                            Wire::WriteFile(data) => {
                                let n = data.len();
                                lock(&got).last_mut().unwrap().1.extend_from_slice(data);
                                host.file_written(n).unwrap();
                            }
                            // `rz` exits; the shell's prompt comes in the
                            // same read, after its last reply.
                            Wire::Event(WireEvent::SessionCompleted) => ended = true,
                            Wire::Idle => break,
                            _ => {}
                        }
                    }
                    if ended {
                        reply.extend_from_slice(last);
                    }
                    if !reply.is_empty() && events.send(TerminalEvent::Output(reply)).await.is_err()
                    {
                        return;
                    }
                    if at >= bytes.len() {
                        break;
                    }
                    match host.submit_wire(&bytes[at..]) {
                        Ok(n) => at += n,
                        Err(_) => break,
                    }
                }
            }
        });
    }

    /// A session whose host runs `rz`: the files it got.
    fn with_rz(skip: &'static str) -> (World, Got) {
        with_rz_then(skip, b"")
    }

    /// `rz` that prints `last` with its last reply.
    fn with_rz_then(skip: &'static str, last: &'static [u8]) -> (World, Got) {
        let w = world();
        let (input_tx, input) = mpsc::channel(64);
        // The test's world reads input itself; this one gives it to `rz`.
        let sessions = Arc::clone(&w.sessions);
        let host = Arc::clone(&w.host);
        let sink = w.sink.clone();
        let (events_tx, events) = mpsc::channel(64);
        let id = attach(&sessions, input_tx, events, &sink);
        let got = Arc::default();
        rz(input, events_tx.clone(), Arc::clone(&got), skip, last);
        let (_, dummy) = mpsc::channel(1);
        (
            World {
                sessions,
                id,
                events: events_tx,
                input: dummy,
                host,
                sink,
            },
            got,
        )
    }

    fn files(w: &World) -> Vec<Box<dyn crate::ports::OutgoingFile>> {
        let _ = w;
        vec![
            Box::new(MemFile("a.txt", b"hello\n".to_vec())),
            Box::new(MemFile("skip.me", vec![7; 3000])),
            Box::new(MemFile("big.bin", big())),
        ]
    }

    #[tokio::test]
    async fn files_go_to_rz_once_the_user_chose_them() {
        let (w, got) = with_rz("skip.me");
        w.events
            .send(TerminalEvent::Output(RZ.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        assert_eq!(*lock(&w.host.wants), Some(Wants::Send));
        // Shown up to the header; keys refused; the wrong kind of answer
        // does nothing.
        until("the text", || w.sink.output() == b"rz waiting to receive.").await;
        assert!(matches!(
            w.sessions.write(w.id, b"x".to_vec()).await,
            Err(SessionError::Transferring)
        ));
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Receive(Box::new(Folder::default())),
            )
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(w.host.events(), vec![]);
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Send(files(&w)))
            .unwrap();
        until("the end", || {
            matches!(
                w.host.events().last(),
                Some(TransferEvent::Finished { .. } | TransferEvent::Failed { .. })
            )
        })
        .await;
        assert!(
            matches!(
                w.host.events().last(),
                Some(TransferEvent::Finished { folder: None, files, skipped, .. })
                    if files == &["a.txt", "big.bin"] && skipped == &["skip.me"]
            ),
            "{:?}",
            w.host.events()
        );
        let got = lock(&got).clone();
        assert_eq!(got[0], ("a.txt".to_owned(), b"hello\n".to_vec()));
        assert_eq!(got[1].0, "big.bin");
        assert!(got[1].1.eq(&big()));
        // Nothing of the protocol reached the view.
        assert_eq!(w.sink.output(), b"rz waiting to receive.");
        w.sessions.write(w.id, b"ls\r".to_vec()).await.unwrap();
    }

    #[tokio::test]
    async fn a_stop_mid_send_tells_rz_and_frees_the_keys() {
        let (w, got) = with_rz("");
        w.events
            .send(TerminalEvent::Output(RZ.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        let huge: Vec<Box<dyn crate::ports::OutgoingFile>> =
            vec![Box::new(MemFile("huge.bin", vec![1; 64 << 20]))];
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Send(huge))
            .unwrap();
        until("data", || {
            lock(&got).first().is_some_and(|f| !f.1.is_empty())
        })
        .await;
        w.sessions.write(w.id, b"\x03".to_vec()).await.unwrap();
        until("the stop", || {
            matches!(w.host.events().last(), Some(TransferEvent::Failed { .. }))
        })
        .await;
        // Not all 64 MiB went: the stop came between.
        assert!(lock(&got)[0].1.len() < 64 << 20);
        w.sessions.write(w.id, b"ls\r".to_vec()).await.unwrap();
    }

    #[tokio::test]
    async fn when_rz_stops_by_itself_nothing_queued_reaches_the_host_after() {
        // `rz` as lrzsz runs it: it takes a stream (ZRINIT with no buffer
        // and CANOVIO), reads slowly, and stops after 10 KB, as on a full
        // disk. What reaches it after that is counted.
        let w = world();
        let (input_tx, mut input) = mpsc::channel(64);
        let (events_tx, events) = mpsc::channel(64);
        let id = attach(&w.sessions, input_tx, events, &w.sink);
        let after = Arc::new(AtomicUsize::new(0));
        let late = Arc::clone(&after);
        let replies = events_tx.clone();
        tokio::spawn(async move {
            let zrpos0 = b"**\x18B0900000000a87c\r\x8a\x11".to_vec();
            let (mut messages, mut read, mut stopped) = (0, 0, false);
            while let Some(TerminalInput::Data(bytes)) = input.recv().await {
                messages += 1;
                if stopped {
                    late.fetch_add(bytes.len(), Ordering::Relaxed);
                    continue;
                }
                match messages {
                    // Our ZRQINIT, then ZFILE.
                    1 => replies
                        .send(TerminalEvent::Output(RZ[22..].to_vec()))
                        .await
                        .unwrap(),
                    2 => replies
                        .send(TerminalEvent::Output(zrpos0.clone()))
                        .await
                        .unwrap(),
                    _ => {
                        tokio::time::sleep(Duration::from_millis(2)).await;
                        read += bytes.len();
                        if read > 10_000 {
                            stopped = true;
                            replies
                                .send(TerminalEvent::Output(vec![0x18; 10]))
                                .await
                                .unwrap();
                        }
                    }
                }
            }
        });
        events_tx
            .send(TerminalEvent::Output(RZ.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        let huge: Vec<Box<dyn crate::ports::OutgoingFile>> =
            vec![Box::new(MemFile("huge.bin", vec![b'x'; 64 << 20]))];
        w.sessions
            .answer_transfer(id, 1, TransferAnswer::Send(huge))
            .unwrap();
        until("the stop", || {
            matches!(w.host.events().last(), Some(TransferEvent::Failed { .. }))
        })
        .await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        // What the session's input queue held (64 writes of about 1 KiB)
        // still goes; what was queued past it does not.
        let late = after.load(Ordering::Relaxed);
        assert!(late < 80 << 10, "{late} bytes after rz stopped");
    }

    /// A file that is shorter when read than when chosen.
    #[derive(Debug)]
    struct Shrunk;

    impl crate::ports::OutgoingFile for Shrunk {
        fn name(&self) -> &'static str {
            "log.txt"
        }

        fn size(&self) -> u64 {
            100_000
        }

        fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize> {
            let left = 5000u64.saturating_sub(offset);
            let n = buf.len().min(usize::try_from(left).unwrap());
            buf[..n].fill(b'a');
            Ok(n)
        }
    }

    #[tokio::test]
    async fn a_file_that_shrank_stops_the_send() {
        let (w, _) = with_rz("");
        w.events
            .send(TerminalEvent::Output(RZ.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Send(vec![Box::new(Shrunk)]))
            .unwrap();
        until("the stop", || {
            matches!(
                w.host.events().last(),
                Some(TransferEvent::Failed { reason }) if reason.contains("changed")
            )
        })
        .await;
    }

    #[tokio::test]
    async fn files_are_not_sent_to_sz_nor_received_from_rz() {
        let w = world();
        w.events
            .send(TerminalEvent::Output(OFFER.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        assert_eq!(*lock(&w.host.wants), Some(Wants::Receive));
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Send(vec![Box::new(MemFile("a", vec![1]))]),
            )
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(w.host.events(), vec![]);
        assert_eq!(
            w.sessions.waiting_offer(w.id).unwrap(),
            Some((1, Wants::Receive))
        );
    }

    #[tokio::test]
    async fn the_prompt_in_rz_s_last_reply_is_shown() {
        let (w, _) = with_rz_then("", b"\r\n$ ");
        w.events
            .send(TerminalEvent::Output(RZ.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Send(vec![Box::new(MemFile("a", b"x".to_vec()))]),
            )
            .unwrap();
        until("the prompt", || w.sink.output().ends_with(b"$ ")).await;
        assert!(matches!(
            w.host.events().last(),
            Some(TransferEvent::Finished { .. })
        ));
    }

    #[tokio::test]
    async fn the_prompt_after_a_finished_send_is_shown() {
        let (w, _) = with_rz("");
        w.events
            .send(TerminalEvent::Output(RZ.to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Send(vec![Box::new(MemFile("a", b"x".to_vec()))]),
            )
            .unwrap();
        until("the end", || {
            matches!(w.host.events().last(), Some(TransferEvent::Finished { .. }))
        })
        .await;
        w.events
            .send(TerminalEvent::Output(b"\r\n$ ".to_vec()))
            .await
            .unwrap();
        until("the prompt", || w.sink.output().ends_with(b"$ ")).await;
    }

    #[tokio::test]
    async fn a_send_to_an_rz_that_is_gone_ends_though_the_shell_prints() {
        // `rz` gave up while the user chose; the shell prints a clock line
        // every half second, and never answers as `rz`.
        let w = world();
        w.events
            .send(TerminalEvent::Output(RZ.to_vec()))
            .await
            .unwrap();
        w.events
            .send(TerminalEvent::Output(b"rz: timed out\r\n$ ".to_vec()))
            .await
            .unwrap();
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Send(vec![Box::new(MemFile("a", vec![1; 10]))]),
            )
            .unwrap();
        let clock = w.events.clone();
        let ticking = tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                if clock
                    .send(TerminalEvent::Output(b"12:00:01 tick\r\n".to_vec()))
                    .await
                    .is_err()
                {
                    return;
                }
            }
        });
        for _ in 0..80 {
            if matches!(w.host.events().last(), Some(TransferEvent::Failed { .. })) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        ticking.abort();
        assert!(
            matches!(
                w.host.events().last(),
                Some(TransferEvent::Failed { reason }) if reason.contains("not waiting")
            ),
            "{:?}",
            w.host.events()
        );
        // What the shell printed while the user chose is shown.
        until("the held output", || {
            String::from_utf8_lossy(&w.sink.output()).contains("rz: timed out\r\n$ ")
        })
        .await;
    }

    // Files a host sends with `tsz` (ADR 0031).

    use tauminus_domain::trzsz::{decode, encode, frame};

    const TRIGGER: &[u8] = b"\x1b[s::TRZSZ:TRANSFER:S:1.2.0:1729812345600:0\r\n";

    /// The next `n` lines the terminal wrote to the host; Ctrl+C alone
    /// counts as one.
    async fn said(w: &mut World, n: usize) -> Vec<String> {
        let mut wire = Vec::new();
        loop {
            let text = String::from_utf8(wire.clone()).unwrap();
            let lines: Vec<String> = text.split_inclusive('\n').map(str::to_owned).collect();
            let whole = lines
                .iter()
                .filter(|l| l.ends_with('\n') || l.as_str() == "\x03")
                .count();
            if whole >= n {
                return lines;
            }
            let Some(TerminalInput::Data(bytes)) =
                tokio::time::timeout(Duration::from_secs(2), w.input.recv())
                    .await
                    .expect("a line from the terminal")
            else {
                continue;
            };
            wire.extend(bytes);
        }
    }

    async fn host(w: &World, bytes: Vec<u8>) {
        w.events.send(TerminalEvent::Output(bytes)).await.unwrap();
    }

    fn text(kind: &str, value: &[u8]) -> Vec<u8> {
        frame(kind, &encode(value))
    }

    async fn offered(w: &mut World) {
        let mut printed = b"$ tsz notes.txt\r\n".to_vec();
        printed.extend_from_slice(TRIGGER);
        host(w, printed).await;
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        assert_eq!(*lock(&w.host.kind), Some(TransferKind::Trzsz));
        assert_eq!(*lock(&w.host.wants), Some(Wants::Receive));
        // Shown up to the mark: the cursor it saves is the host's.
        until("the text before", || {
            w.sink.output() == b"$ tsz notes.txt\r\n\x1b[s"
        })
        .await;
    }

    #[tokio::test]
    async fn a_file_from_tsz_is_saved_and_the_host_s_message_shown() {
        let mut w = world();
        offered(&mut w).await;
        let folder = Folder::default();
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Receive(Box::new(folder.clone())))
            .unwrap();
        assert!(said(&mut w, 1).await[0].starts_with("#ACT:"));
        let body = b"line one\nline two\n".repeat(200);
        let mut lines = text("CFG", br#"{"timeout":20}"#);
        lines.extend(frame("NUM", "1"));
        lines.extend(text("NAME", b"notes.txt"));
        host(&w, lines).await;
        let lines = said(&mut w, 2).await;
        assert_eq!(lines[0], "#SUCC:1\n");
        let name = decode(&lines[1].trim_end().as_bytes()["#SUCC:".len()..], 64).unwrap();
        assert_eq!(name, b"notes.txt");
        let mut lines = frame("SIZE", &body.len().to_string());
        lines.extend(text("DATA", &body));
        host(&w, lines).await;
        let size = format!("#SUCC:{}\n", body.len());
        assert_eq!(said(&mut w, 2).await, [size.clone(), size]);
        host(&w, text("MD5", &tauminus_domain::trzsz::md5(&body))).await;
        let end = said(&mut w, 2).await;
        assert!(end[0].starts_with("#SUCC:") && end[1].starts_with("#EXIT:"));
        host(&w, b"\x1b[u\x1b[0JSaved 1 file\r\n$ ".to_vec()).await;
        until("the prompt", || w.sink.output().ends_with(b"$ ")).await;
        assert_eq!(lock(&folder.0).get("notes.txt"), Some(&body));
        assert!(matches!(
            w.host.events().last(),
            Some(TransferEvent::Finished { files, .. }) if files == &["notes.txt"]
        ));
        // The file's text never reached the view.
        let shown = w.sink.output();
        assert!(!shown.windows(8).any(|x| x == b"line one"));
        // The same trigger again is old output: shown, not offered.
        host(&w, TRIGGER.to_vec()).await;
        until("the old trigger", || w.sink.output().ends_with(b"\r\n")).await;
        assert_eq!(w.host.offers.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_decline_sends_ctrl_c_and_folders_and_windows_are_told_not_offered() {
        let mut w = world();
        offered(&mut w).await;
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Decline)
            .unwrap();
        assert_eq!(said(&mut w, 1).await, ["\x03"]);
        for (trigger, reason) in [
            (
                &b"::TRZSZ:TRANSFER:D:1.2.0:1729812345800:0\r\n"[..],
                "folders",
            ),
            (b"::TRZSZ:TRANSFER:S:1.2.0:1729812345810:0\r\n", "Windows"),
        ] {
            let mut w = world();
            host(&w, trigger.to_vec()).await;
            until("the reason", || !w.host.events().is_empty()).await;
            assert!(matches!(
                w.host.events().last(),
                Some(TransferEvent::Failed { reason: why }) if why.contains(reason)
            ));
            until("shown", || w.sink.output() == trigger).await;
            assert_eq!(w.host.offers.load(Ordering::Relaxed), 0);
            assert!(
                w.sessions.write(w.id, b"\x03".to_vec()).await.is_ok(),
                "keys go"
            );
            assert!(w.input.try_recv().is_ok());
        }
    }

    #[tokio::test]
    async fn tsz_run_again_after_a_decline_is_offered_at_once() {
        let mut w = world();
        offered(&mut w).await;
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Decline)
            .unwrap();
        assert_eq!(said(&mut w, 1).await, ["\x03"]);
        // trzsz prints its trigger once: no cooldown keeps it waiting.
        let mut again = b"Interrupted\r\n$ tsz notes.txt\r\n".to_vec();
        again.extend_from_slice(b"\x1b[s::TRZSZ:TRANSFER:S:1.2.0:1729812345700:0\r\n");
        host(&w, again).await;
        until("the second offer", || {
            w.host.offers.load(Ordering::Relaxed) == 2
        })
        .await;
    }

    #[tokio::test]
    async fn an_offer_passed_in_the_cooldown_is_never_offered_later() {
        let w = world();
        host(&w, OFFER.to_vec()).await;
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Decline)
            .unwrap();
        until("declined", || !w.host.events().is_empty()).await;
        // sz asks once more within the cooldown, then gives up after it.
        host(&w, b"\r\n**\x18B00000000000000\r\x8a\x11".to_vec()).await;
        tokio::time::sleep(transfer::COOLDOWN + Duration::from_millis(100)).await;
        host(&w, b"\r\nsz: giving up\r\n$ ".to_vec()).await;
        until("the prompt", || w.sink.output().ends_with(b"$ ")).await;
        assert_eq!(w.host.offers.load(Ordering::Relaxed), 1);
        // A trzsz trigger seen once and refused is not looked at again.
        let w = world();
        host(&w, b"::TRZSZ:TRANSFER:D:1.2.0:1729812345800:0\r\n".to_vec()).await;
        until("the reason", || w.host.events().len() == 1).await;
        host(&w, b"$ ".to_vec()).await;
        until("the prompt", || w.sink.output().ends_with(b"$ ")).await;
        assert_eq!(w.host.events().len(), 1, "told once");
    }

    #[tokio::test]
    async fn a_read_full_of_offers_is_looked_at_a_few_times_only() {
        let w = world();
        let mut log = Vec::new();
        for n in 0..40 {
            log.extend_from_slice(
                format!("::TRZSZ:TRANSFER:D:1.2.0:17298123{n:05}:0\r\n").as_bytes(),
            );
        }
        log.extend_from_slice(b"$ ");
        host(&w, log.clone()).await;
        until("shown", || w.sink.output() == log).await;
        assert_eq!(w.host.events().len(), 16, "one reason per offer looked at");
    }

    #[tokio::test]
    async fn files_go_to_trz_whole_as_base64_lines() {
        let mut w = world();
        host(
            &w,
            b"\x1b[s::TRZSZ:TRANSFER:R:1.2.0:1729812345900:0\r\n".to_vec(),
        )
        .await;
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        assert_eq!(*lock(&w.host.wants), Some(Wants::Send));
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Send(vec![
                    Box::new(MemFile("a.txt", b"hello\n".to_vec())),
                    Box::new(MemFile("big.bin", big.clone())),
                ]),
            )
            .unwrap();
        // trz: answers each line as it comes, and keeps the files.
        let mut got: Vec<(String, Vec<u8>)> = Vec::new();
        let mut exit = None;
        while exit.is_none() {
            for line in said(&mut w, 1).await {
                let line = line.trim_end_matches('\n');
                let (kind, payload) = line.split_once(':').unwrap();
                let value = || decode(payload.as_bytes(), 4 << 20).unwrap();
                let answer = match kind {
                    "#ACT" => frame("CFG", &encode(b"{}")),
                    "#NUM" | "#SIZE" | "#MD5" => frame("SUCC", payload),
                    "#NAME" => {
                        got.push((String::from_utf8(value()).unwrap(), Vec::new()));
                        frame("SUCC", payload)
                    }
                    "#DATA" => {
                        assert!(
                            payload
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
                        );
                        let bytes = value();
                        got.last_mut().unwrap().1.extend_from_slice(&bytes);
                        frame("SUCC", &bytes.len().to_string())
                    }
                    "#EXIT" => {
                        exit = Some(String::from_utf8(value()).unwrap());
                        b"\x1b[u\x1b[0JReceived 2 files\r\n$ ".to_vec()
                    }
                    other => panic!("{other}"),
                };
                host(&w, answer).await;
            }
        }
        assert_eq!(
            got,
            [
                ("a.txt".to_owned(), b"hello\n".to_vec()),
                ("big.bin".to_owned(), big)
            ]
        );
        until("the end", || {
            matches!(w.host.events().last(), Some(TransferEvent::Finished { files, .. }) if files.len() == 2)
        })
        .await;
        until("the prompt", || w.sink.output().ends_with(b"$ ")).await;
        assert!(w.sessions.write(w.id, b"ls\r".to_vec()).await.is_ok());
    }

    #[tokio::test]
    async fn three_files_go_to_trz_and_the_session_finishes_with_all_three() {
        let mut w = world();
        host(
            &w,
            b"\x1b[s::TRZSZ:TRANSFER:R:1.2.0:1729812345900:0\r\n".to_vec(),
        )
        .await;
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        assert_eq!(*lock(&w.host.wants), Some(Wants::Send));
        let big: Vec<u8> = (0..300_000u32).map(|i| (i % 253) as u8).collect();
        w.sessions
            .answer_transfer(
                w.id,
                1,
                TransferAnswer::Send(vec![
                    Box::new(MemFile("a.txt", b"hello\n".to_vec())),
                    Box::new(MemFile("big.bin", big.clone())),
                    Box::new(MemFile("c.txt", b"third\n".to_vec())),
                ]),
            )
            .unwrap();
        // trz: answers each line as it comes, and keeps the files.
        let mut got: Vec<(String, Vec<u8>)> = Vec::new();
        let mut exit = None;
        while exit.is_none() {
            for line in said(&mut w, 1).await {
                let line = line.trim_end_matches('\n');
                let (kind, payload) = line.split_once(':').unwrap();
                let value = || decode(payload.as_bytes(), 4 << 20).unwrap();
                let answer = match kind {
                    "#ACT" => frame("CFG", &encode(b"{}")),
                    "#NUM" => {
                        assert_eq!(payload, "3", "the host is told how many files come");
                        frame("SUCC", payload)
                    }
                    "#SIZE" | "#MD5" => frame("SUCC", payload),
                    "#NAME" => {
                        got.push((String::from_utf8(value()).unwrap(), Vec::new()));
                        frame("SUCC", payload)
                    }
                    "#DATA" => {
                        assert!(
                            payload
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
                        );
                        let bytes = value();
                        got.last_mut().unwrap().1.extend_from_slice(&bytes);
                        frame("SUCC", &bytes.len().to_string())
                    }
                    "#EXIT" => {
                        exit = Some(String::from_utf8(value()).unwrap());
                        b"\x1b[u\x1b[0JReceived 3 files\r\n$ ".to_vec()
                    }
                    other => panic!("{other}"),
                };
                host(&w, answer).await;
            }
        }
        assert_eq!(
            got,
            [
                ("a.txt".to_owned(), b"hello\n".to_vec()),
                ("big.bin".to_owned(), big),
                ("c.txt".to_owned(), b"third\n".to_vec())
            ]
        );
        until("the end", || {
            matches!(w.host.events().last(), Some(TransferEvent::Finished { files, .. }) if files.len() == 3)
        })
        .await;
        until("the prompt", || w.sink.output().ends_with(b"$ ")).await;
        assert!(w.sessions.write(w.id, b"ls\r".to_vec()).await.is_ok());
    }

    #[tokio::test]
    async fn a_stop_mid_file_sends_ctrl_c_drops_the_rest_and_shows_the_host_s_end() {
        let mut w = world();
        offered(&mut w).await;
        let folder = Folder::default();
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Receive(Box::new(folder.clone())))
            .unwrap();
        said(&mut w, 1).await;
        let mut lines = text("CFG", b"{}");
        lines.extend(frame("NUM", "1"));
        lines.extend(text("NAME", b"secret.env"));
        host(&w, lines).await;
        said(&mut w, 2).await;
        host(&w, frame("SIZE", "100")).await;
        said(&mut w, 1).await;
        let shown = w.sink.output().len();
        w.sessions.cancel_transfer(w.id).unwrap();
        assert_eq!(said(&mut w, 1).await, ["\x03"]);
        until("the stop", || {
            matches!(w.host.events().last(), Some(TransferEvent::Failed { .. }))
        })
        .await;
        assert_eq!(folder.1.load(Ordering::Relaxed), 1, "the part file goes");
        // A data line on its way, as text: dropped.
        host(&w, text("DATA", b"DB_PASSWORD=hunter2")).await;
        w.sessions.write(w.id, b"\r".to_vec()).await.unwrap();
        host(&w, b"#DATA:more".to_vec()).await;
        host(&w, b"\x1b[u\x1b[0JStopped\r\n$ ".to_vec()).await;
        until("the prompt", || w.sink.output().ends_with(b"$ ")).await;
        assert_eq!(&w.sink.output()[shown..], b"\x1b[u\x1b[0JStopped\r\n$ ");
    }
}

mod live_sz {
    //! lrzsz's `sz` in a container, through a session's pump. Run with a
    //! container that has lrzsz, `/tmp/a.txt`, and `/tmp/big.bin`:
    //! `TAUMINUS_SZ_CONTAINER=<id> cargo test -p tauminus-app live_sz -- --ignored`.

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::process::Command;

    use super::transfers::{Attached, Folder, until};
    use super::*;
    use crate::ports::{TransferAnswer, TransferEvent};

    fn container() -> String {
        std::env::var("TAUMINUS_SZ_CONTAINER").expect("TAUMINUS_SZ_CONTAINER names a container")
    }

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a container with lrzsz"]
    async fn files_from_lrzsz_sz_arrive_whole() {
        let id = container();
        let mut child = Command::new("docker")
            .args(["exec", "-i", &id, "sz", "/tmp/a.txt", "/tmp/big.bin"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut stdin = child.stdin.take().unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let (events_tx, events) = mpsc::channel(64);
        let (input_tx, mut input) = mpsc::channel::<TerminalInput>(64);
        tokio::spawn(async move {
            let mut buffer = vec![0; 32 << 10];
            loop {
                match stdout.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if events_tx
                            .send(TerminalEvent::Output(buffer[..n].to_vec()))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
            }
            let _ = events_tx
                .send(TerminalEvent::Exited { code: Some(0) })
                .await;
        });
        tokio::spawn(async move {
            while let Some(message) = input.recv().await {
                let TerminalInput::Data(bytes) = message else {
                    continue;
                };
                if stdin.write_all(&bytes).await.is_err() {
                    return;
                }
            }
        });
        let w = Attached::with_stream(input_tx, events);
        until("the offer", || w.host.offers.load(Ordering::Relaxed) == 1).await;
        let folder = Folder::default();
        w.sessions
            .answer_transfer(w.id, 1, TransferAnswer::Receive(Box::new(folder.clone())))
            .unwrap();
        for _ in 0..3000 {
            if matches!(w.host.events().last(), Some(TransferEvent::Finished { .. })) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(
            matches!(
                w.host.events().last(),
                Some(TransferEvent::Finished { files, .. }) if files.len() == 2
            ),
            "{:?}",
            w.host.events()
        );
        let expected = Command::new("docker")
            .args(["exec", &id, "cat", "/tmp/big.bin"])
            .output()
            .await
            .unwrap()
            .stdout;
        assert_eq!(
            lock(&folder.0).get("big.bin").map(Vec::len),
            Some(expected.len())
        );
        assert!(
            lock(&folder.0)
                .get("big.bin")
                .is_some_and(|got| *got == expected)
        );
        // `sz` ends once it heard the end, and the view saw no file bytes.
        assert!(
            tokio::time::timeout(Duration::from_secs(10), child.wait())
                .await
                .is_ok()
        );
        assert!(w.sink.output().len() < 1000, "{}", w.sink.output().len());
    }
}

/// A stream whose pump ends only `delay` after it was told to stop, as a
/// connection that takes a moment to wind down.
fn slow_ending_stream(delay: Duration) -> (TerminalStream, mpsc::Sender<TerminalEvent>) {
    struct Slow(Mutex<Option<mpsc::Sender<TerminalEvent>>>, Duration);
    impl Terminator for Slow {
        fn terminate(&self) {
            let held = lock(&self.0).take();
            let delay = self.1;
            tokio::spawn(async move {
                tokio::time::sleep(delay).await;
                drop(held);
            });
        }
    }
    let (events_tx, events_rx) = mpsc::channel(8);
    let (input, _input_rx) = mpsc::channel(8);
    let keep = events_tx.clone();
    (
        TerminalStream {
            input,
            events: events_rx,
            terminator: Box::new(Slow(Mutex::new(Some(events_tx)), delay)),
        },
        keep,
    )
}

/// A manager with all 64 permits held by sessions that end 150 ms after they
/// are closed.
fn full_of_slow_sessions() -> (
    SessionManager,
    Vec<SessionId>,
    Vec<mpsc::Sender<TerminalEvent>>,
) {
    let sessions = SessionManager::new(SessionConfig {
        max_sessions: 64,
        ..SessionConfig::default()
    });
    let mut keep = Vec::new();
    let mut ids = Vec::new();
    for _ in 0..64 {
        let (stream, held) = slow_ending_stream(Duration::from_millis(150));
        keep.push(held);
        let slot = sessions.reserve().unwrap();
        ids.push(sessions.attach(
            slot,
            stream,
            RecordingSink::default(),
            SessionMeta::of(tauminus_domain::SessionKind::Ssh),
        ));
    }
    assert!(matches!(
        sessions.reserve(),
        Err(SessionError::LimitReached { .. })
    ));
    (sessions, ids, keep)
}

#[tokio::test]
async fn a_close_that_only_signals_leaves_the_permit_held_while_the_pump_winds_down() {
    let (sessions, ids, _keep) = full_of_slow_sessions();
    sessions.close(ids[0]).unwrap();
    // The replacement meets the limit: this is the race the wait removes.
    assert!(matches!(
        sessions.reserve(),
        Err(SessionError::LimitReached { .. })
    ));
}

#[tokio::test]
async fn a_replacement_at_the_limit_reserves_once_the_close_that_waited_returns() {
    let (sessions, ids, _keep) = full_of_slow_sessions();
    sessions.close_and_wait(ids[0]).await.unwrap();
    // Its permit is back by the time the close returns, with the pump delayed.
    let held = sessions.reserve().unwrap();
    // And only one: the others are still held.
    assert!(matches!(
        sessions.reserve(),
        Err(SessionError::LimitReached { .. })
    ));
    drop(held);
}

#[tokio::test]
async fn closing_a_session_that_is_not_open_says_so() {
    let sessions = SessionManager::new(SessionConfig::default());
    assert!(matches!(
        sessions.close_and_wait(SessionId::new(9_999)).await,
        Err(SessionError::NotFound(_))
    ));
}

/// A session whose keeper goes on without the app.
struct Kept;

impl Terminator for Kept {
    fn terminate(&self) {}

    fn outlives(&self) -> bool {
        true
    }
}

#[tokio::test(start_paused = true)]
async fn only_the_last_close_waits_longer_than_the_grace_for_a_kept_session() {
    let h = Harness::new(config());
    let open = || {
        let (events_tx, events) = mpsc::channel(64);
        let (input, _) = mpsc::channel(64);
        let stream = TerminalStream {
            input,
            events,
            terminator: Box::new(Kept),
        };
        let slot = h.sessions.reserve().unwrap();
        let id = h
            .sessions
            .attach(slot, stream, h.sink.clone(), SessionMeta::local());
        (id, events_tx)
    };
    let near = |began: Instant, secs| {
        let took = began.elapsed();
        let due = Duration::from_secs(secs);
        assert!(
            took >= due && took < due + Duration::from_millis(100),
            "{took:?}"
        );
    };

    // Closing a tab does not wait for a keeper that says nothing.
    let (id, _silent) = open();
    let began = Instant::now();
    h.sessions.close_and_wait(id).await.unwrap();
    near(began, 2);

    // One that answers after the grace is waited for.
    let (id, slow) = open();
    let began = Instant::now();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        let _ = slow.send(TerminalEvent::Exited { code: Some(0) }).await;
    });
    h.sessions.close_outliving(&[id]).await;
    near(began, 5);

    // The app ends all the same if there is no answer.
    let (id, _silent) = open();
    let began = Instant::now();
    h.sessions.close_outliving(&[id]).await;
    near(began, RELEASE_WAIT.as_secs());
}

/// An agent's session made by hand: the harness opens local shells only.
fn open_agent(h: &Harness) -> (SessionId, Remote) {
    let (events_tx, events) = mpsc::channel(64);
    let (input_tx, input) = mpsc::channel(64);
    let terminated = Arc::new(AtomicUsize::new(0));
    let killed = Arc::new(AtomicUsize::new(0));
    let replays = Arc::new(AtomicUsize::new(0));
    let stream = TerminalStream {
        input: input_tx,
        events,
        terminator: Box::new(CountingTerminator {
            terminated: Arc::clone(&terminated),
            killed: Arc::clone(&killed),
            replays: Arc::clone(&replays),
        }),
    };
    let id = h.sessions.attach(
        h.sessions.reserve().unwrap(),
        stream,
        h.sink.clone(),
        SessionMeta {
            agent: true,
            ..SessionMeta::local()
        },
    );
    (
        id,
        Remote {
            events: events_tx,
            input,
            terminated,
            killed,
            replays,
        },
    )
}

/// An attach's first output is the full redraw of the pane, and the screen
/// model has to read it from its first byte. The pump of an agent's session
/// holds what arrives until the model's tap is in, so the tap hears the
/// stream from the start and the view gets the same bytes, in order.
#[tokio::test(start_paused = true)]
async fn an_agent_session_holds_its_first_output_for_the_tap_and_the_tap_hears_all_of_it() {
    let h = Harness::new(config());
    let (id, remote) = open_agent(&h);
    output(&remote, b"\x1b[2J\x1b[Hfull redraw ").await;
    output(&remote, b"and more").await;
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.sink.output(), b"", "nothing shown before the tap");

    let tap = tap_on(&h, id, TapKind::Agent);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(*lock(&tap.output), b"\x1b[2J\x1b[Hfull redraw and more");
    assert_eq!(h.sink.output(), b"\x1b[2J\x1b[Hfull redraw and more");
    // Later output goes straight through.
    output(&remote, b"!").await;
    settle().await;
    assert_eq!(*lock(&tap.output), b"\x1b[2J\x1b[Hfull redraw and more!");
}

/// The tap may be in before the pump first runs: nothing is held then.
#[tokio::test(start_paused = true)]
async fn a_tap_set_at_once_holds_nothing() {
    let h = Harness::new(config());
    let (id, remote) = open_agent(&h);
    let tap = tap_on(&h, id, TapKind::Agent);
    output(&remote, b"first").await;
    settle().await;
    assert_eq!(*lock(&tap.output), b"first");
    assert_eq!(h.sink.output(), b"first");
}

/// A session whose tap never comes is not blank for good.
#[tokio::test(start_paused = true)]
async fn an_agent_session_with_no_tap_shows_its_output_after_the_wait() {
    let h = Harness::new(config());
    let (_, remote) = open_agent(&h);
    output(&remote, b"late").await;
    settle().await;
    tokio::time::sleep(AGENT_TAP_WAIT.saturating_sub(Duration::from_millis(100))).await;
    assert_eq!(h.sink.output(), b"");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(h.sink.output(), b"late");
}

/// A close does not wait for a tap that is not coming.
#[tokio::test(start_paused = true)]
async fn closing_an_agent_session_that_waits_for_its_tap_ends_it_at_once() {
    let h = Harness::new(config());
    let (id, remote) = open_agent(&h);
    output(&remote, b"held").await;
    settle().await;
    h.sessions.close(id).unwrap();
    settle().await;
    assert_eq!(remote.terminations(), 1);
    drop(remote);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(h.sink.exits(), [None]);
}

#[tokio::test(start_paused = true)]
async fn el_recovery_first_visible_row() {
    check_el_recovery(
        "first",
        2,
        b"ABCDEFGHI\x1b[H\x1b[2K",
        b"\x1b[?45h\x1b[2;1H\x08?",
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn el_recovery_partial_line() {
    check_el_recovery(
        "partial",
        2,
        b"ABCDE\x1b[1;2H\x1b[K",
        b"\x1b[?45h\x1b[2;1H\x08?",
    )
    .await;
}

#[tokio::test(start_paused = true)]
async fn el_recovery_middle_line() {
    check_el_recovery(
        "middle",
        3,
        b"ABCDEFGHI\x1b[2;1H\x1b[2K",
        b"\x1b[?45h\x1b[3;1H\x08?",
    )
    .await;
}

/// One stage of a case in `erase-line-recovery.json`: where the viewer's
/// cursor is, and each row's wrap flag and cells.
#[derive(serde::Deserialize)]
struct View {
    cursor: [usize; 2],
    rows: Vec<(bool, Vec<String>)>,
}

async fn check_el_recovery(case: &str, rows: u16, initial: &[u8], marker: &[u8]) {
    let size = TerminalSize::new(4, rows).unwrap();
    let h = Harness::new(config());
    let id = h
        .shells
        .open(&LocalShell::default(), size, h.sink.clone())
        .unwrap();
    let remote = h.launcher.take_remote();
    let (_, mut original) = h.sessions.subscribe_screen(id).unwrap();
    output(&remote, initial).await;
    let ScreenFrame::Bytes(input) = original.recv().await.unwrap() else {
        panic!("missing original input")
    };
    assert_eq!(input.as_ref(), initial);

    let (snapshot, mut returning) = h.sessions.subscribe_screen(id).unwrap();
    assert_eq!(snapshot.size, size);
    assert_eq!(snapshot.utf8_prefix, Vec::<u8>::new());
    let mut frames = Vec::new();
    for expected in [&b"!"[..], marker] {
        output(&remote, expected).await;
        let ScreenFrame::Bytes(bytes) = returning.recv().await.unwrap() else {
            panic!("missing continuation")
        };
        assert_eq!(bytes.as_ref(), expected);
        assert!(
            matches!(original.recv().await.unwrap(), ScreenFrame::Bytes(data) if data == bytes)
        );
        frames.push(bytes.to_vec());
    }
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
    assert_eq!(remote.terminations(), 0);

    let cases: HashMap<String, Vec<View>> = serde_json::from_str(include_str!(
        "../../../../ci/fixtures/terminal/erase-line-recovery.json"
    ))
    .unwrap();
    let mut glyphs = avt::Terminal::new(95, 1).unwrap();
    glyphs.feed((b' '..=b'~').map(char::from).collect::<String>());
    let glyphs = glyphs.screen().line(0).unwrap();
    let mut viewer = avt::Terminal::new(4, rows.into()).unwrap();
    viewer.feed(snapshot.contents.as_str());
    let states = &cases[case];
    assert_eq!(states.len(), frames.len() + 1);
    for (stage, state) in states.iter().enumerate() {
        if stage > 0 {
            viewer.feed(std::str::from_utf8(&frames[stage - 1]).unwrap());
        }
        assert_eq!(viewer.active_screen_kind(), avt::ScreenKind::Primary);
        assert_eq!(
            viewer.cursor().position(),
            Some((state.cursor[0], state.cursor[1]))
        );
        assert_eq!(state.rows.len(), usize::from(rows));
        for (y, (_, cells)) in state.rows.iter().enumerate() {
            let line = viewer.primary_screen().line(y).unwrap();
            assert_eq!(
                line.is_wrapped(),
                state.rows.get(y + 1).is_some_and(|row| row.0),
                "{case} stage {stage}, outgoing wrap {y}"
            );
            assert_eq!(cells.len(), 4);
            for (x, chars) in cells.iter().enumerate() {
                let expected = match chars.as_bytes() {
                    [] => avt::Cell::default(),
                    [ch @ b' '..=b'~'] => glyphs[usize::from(*ch - b' ')],
                    _ => panic!("invalid fixture cell"),
                };
                assert_eq!(line[x], expected, "{case} stage {stage}, cell ({x},{y})");
            }
        }
    }
}

/// A terminator that says what runs in front of its shell.
#[derive(Debug)]
struct Running(Foreground);

impl Terminator for Running {
    fn terminate(&self) {}

    fn foreground(&self) -> Foreground {
        self.0
    }
}

#[tokio::test]
async fn foreground_reads_what_runs_in_the_shell_until_the_session_ends() {
    let h = Harness::new(config());
    let (events_tx, events) = mpsc::channel(64);
    let (input_tx, _input) = mpsc::channel(64);
    let stream = TerminalStream {
        input: input_tx,
        events,
        terminator: Box::new(Running(Foreground::Agent(
            crate::ports::ForegroundAgent::ClaudeCode,
        ))),
    };
    let id = h.sessions.attach(
        h.sessions.reserve().unwrap(),
        stream,
        h.sink.clone(),
        SessionMeta::local(),
    );
    assert_eq!(
        h.sessions.foreground(id).await.unwrap(),
        Foreground::Agent(crate::ports::ForegroundAgent::ClaudeCode)
    );
    events_tx
        .send(TerminalEvent::Exited { code: Some(0) })
        .await
        .unwrap();
    drop(events_tx);
    tokio::time::timeout(Duration::from_secs(5), async {
        while h.sessions.foreground(id).await.is_ok() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the session ends");
    assert!(matches!(
        h.sessions.foreground(id).await,
        Err(SessionError::NotFound(_))
    ));
}

/// A local PTY whose adapter minted a probe root.
struct Rooted;

impl Terminator for Rooted {
    fn terminate(&self) {}

    fn probe_root(&self) -> Option<crate::ports::ProbeRoot> {
        Some(crate::ports::ProbeRoot::new(3))
    }
}

/// The passive observer hears a pane it owns from the session path: the
/// output the view is shown, each accepted line, and the end (#1046).
#[tokio::test(start_paused = true)]
async fn an_observed_pane_feeds_the_observer() {
    use crate::observer::engine::Evidence;
    use crate::observer::feed::{Feed, Lifecycle, Observed};
    use crate::observer::{ObservationHub, ObserverMode};

    let h = Harness::new(config());
    let hub = Arc::new(ObservationHub::new(ObserverMode::Passive));
    hub.register_backend(
        tauminus_domain::HostRef::Local,
        crate::ports::ObserverCapability::Supported,
    );
    let (feed, mut queues) = Feed::new(Arc::clone(&hub));
    h.sessions.set_observer_feed(Arc::new(feed));
    let (events_tx, events) = mpsc::channel(64);
    let (input, mut input_rx) = mpsc::channel(64);
    let id = h.sessions.attach(
        h.sessions.reserve().unwrap(),
        TerminalStream {
            input,
            events,
            terminator: Box::new(Rooted),
        },
        h.sink.clone(),
        SessionMeta::local(),
    );
    assert!(matches!(
        queues.lifecycle.try_recv(),
        Ok(Lifecycle::Track { session, .. }) if session == id
    ));

    // A keystroke is no submit; a line of text is.
    h.sessions.write(id, b"cla".to_vec()).await.unwrap();
    h.sessions.write_text(id, "ude\r".to_owned()).await.unwrap();
    events_tx
        .send(TerminalEvent::Output(b"\x1b]133;C\x07\x1b[?2004h".to_vec()))
        .await
        .unwrap();
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    // A secret is never one.
    h.sessions
        .write_secret(id, Secret::new("hunter2\r".to_owned()))
        .await
        .unwrap();
    let mut seen = Vec::new();
    while let Ok(item) = queues.evidence.try_recv() {
        match &item {
            Observed::Evidence { session, .. }
            | Observed::Resync { session, .. }
            | Observed::Status { session, .. } => assert_eq!(*session, id),
        }
        if let Observed::Evidence { evidence, .. } = item {
            seen.push(evidence);
        }
    }
    assert_eq!(
        seen,
        [
            Evidence::Submit,
            Evidence::CommandStart,
            Evidence::ModeEdge { fresh: true }
        ]
    );
    while input_rx.try_recv().is_ok() {}

    drop(events_tx);
    settle().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(
        queues.lifecycle.try_recv(),
        Ok(Lifecycle::Ended { session: id })
    );
}

/// The kinds of terminal the query is sent through, each with what keeps it.
fn asked_on(
    manager: &SessionManager,
    kind: tauminus_domain::SessionKind,
    terminator: Box<dyn Terminator>,
    capacity: usize,
) -> (
    SessionId,
    mpsc::Sender<TerminalEvent>,
    mpsc::Receiver<TerminalInput>,
    RecordingSink,
) {
    let (events_tx, events) = mpsc::channel(16);
    let (input, input_rx) = mpsc::channel(capacity);
    let stream = TerminalStream {
        input,
        events,
        terminator,
    };
    let sink = RecordingSink::default();
    let slot = manager.reserve().unwrap();
    let id = manager.attach(slot, stream, sink.clone(), SessionMeta::of(kind));
    (id, events_tx, input_rx, sink)
}

fn answer() -> TerminalInput {
    TerminalInput::Data(QUERY_ANSWER.to_vec())
}

const QUERY: &[u8] = b"\x1b]7501;?\x1b\\";

async fn send(events: &mpsc::Sender<TerminalEvent>, event: TerminalEvent) {
    events.send(event).await.unwrap();
    // Past the flush interval, so the batch is out.
    tokio::time::sleep(Duration::from_secs(1)).await;
}

#[tokio::test(start_paused = true)]
async fn a_local_terminal_answers_the_status_query_once_for_a_batch() {
    let manager = SessionManager::new(config());
    let (_, events, mut input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(CountingTerminator::default()),
        16,
    );
    let twice = [QUERY, b"text", b"\x1b]7501;?\x07"].concat();
    send(&events, TerminalEvent::Output(twice)).await;
    assert_eq!(input.try_recv().unwrap(), answer());
    assert!(input.try_recv().is_err(), "one answer");
    // A query cut in two chunks is one query.
    send(&events, TerminalEvent::Output(QUERY[..5].to_vec())).await;
    assert!(input.try_recv().is_err(), "half a query");
    send(&events, TerminalEvent::Output(QUERY[5..].to_vec())).await;
    assert_eq!(input.try_recv().unwrap(), answer());
    assert!(input.try_recv().is_err());
}

#[tokio::test(start_paused = true)]
async fn a_repaint_and_other_kinds_of_terminal_are_not_answered() {
    use tauminus_domain::SessionKind;
    let manager = SessionManager::new(config());
    let (_, events, mut input, _) = asked_on(
        &manager,
        SessionKind::Local,
        Box::new(CountingTerminator::default()),
        16,
    );
    send(
        &events,
        TerminalEvent::Repaint(Repaint::Start { fresh: true }),
    )
    .await;
    send(
        &events,
        TerminalEvent::Repaint(Repaint::Bytes(QUERY.to_vec())),
    )
    .await;
    send(
        &events,
        TerminalEvent::Repaint(Repaint::End { same: false }),
    )
    .await;
    assert!(input.try_recv().is_err(), "replayed");
    for (kind, terminator) in [
        (
            SessionKind::Ssh,
            Box::new(CountingTerminator::default()) as Box<dyn Terminator>,
        ),
        (SessionKind::Telnet, Box::new(CountingTerminator::default())),
        (SessionKind::Serial, Box::new(CountingTerminator::default())),
        (SessionKind::Mosh, Box::new(CountingTerminator::default())),
        // Its holder answers.
        (SessionKind::Local, Box::new(Kept)),
    ] {
        let (_, events, mut input, _) = asked_on(&manager, kind, terminator, 16);
        send(&events, TerminalEvent::Output(QUERY.to_vec())).await;
        assert!(input.try_recv().is_err(), "{kind:?}");
    }
}

/// A program that does not read its input loses the answer; its output
/// still shows.
#[tokio::test(start_paused = true)]
async fn an_answer_never_waits_for_the_program() {
    let manager = SessionManager::new(config());
    let (id, events, mut input, sink) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(CountingTerminator::default()),
        1,
    );
    manager.write(id, b"typed".to_vec()).await.unwrap();
    send(&events, TerminalEvent::Output(QUERY.to_vec())).await;
    send(&events, TerminalEvent::Output(b"more".to_vec())).await;
    assert!(sink.output().ends_with(b"more"), "the pump went on");
    let typed = input.try_recv().unwrap().at_writer().unwrap().0;
    assert_eq!(typed, TerminalInput::Data(b"typed".to_vec()));
    assert!(input.try_recv().is_err(), "no answer waits behind it");
}

/// A session's records hold what its program reported, on every kind of
/// terminal.
#[tokio::test(start_paused = true)]
async fn live_output_fills_the_records_and_a_repaint_does_not_ask() {
    use tauminus_domain::osc_status::StatusState;
    let manager = SessionManager::new(config());
    let (id, events, _input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Ssh,
        Box::new(CountingTerminator::default()),
        16,
    );
    send(
        &events,
        TerminalEvent::Output(b"\x1b]7501;state=working:app=codex\x07".to_vec()),
    )
    .await;
    assert_eq!(
        manager.status(id).unwrap().records().effective(),
        Some(StatusState::Working)
    );
}

async fn paint(events: &mpsc::Sender<TerminalEvent>, bytes: &[u8]) {
    send(
        events,
        TerminalEvent::Repaint(Repaint::Start { fresh: true }),
    )
    .await;
    send(
        events,
        TerminalEvent::Repaint(Repaint::Bytes(bytes.to_vec())),
    )
    .await;
    send(events, TerminalEvent::Repaint(Repaint::End { same: false })).await;
}

/// The states of the changes that wait in a session's records.
fn waiting_changes(manager: &SessionManager, id: SessionId) -> Vec<StatusState> {
    let changes = manager.status(id).unwrap().records().drain();
    changes
        .into_iter()
        .map(|change| match change {
            StatusChange::Report { report, .. } => report.state,
            StatusChange::Gap => panic!("gap"),
            StatusChange::StillWorking { .. } => StatusState::Working,
        })
        .collect()
}

/// A holder's picture replaces the records: only a difference is a change,
/// no result comes twice, a `clear` sent meanwhile stays, and nothing in it
/// is answered.
#[tokio::test(start_paused = true)]
async fn a_repaint_replaces_the_records_with_only_a_difference() {
    let manager = SessionManager::new(config());
    let (id, events, mut input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(Kept),
        16,
    );
    let live = b"\x1b]7501;state=working:app=codex\x07\x1b]7501;state=done:app=codex\x07";
    send(&events, TerminalEvent::Output(live.to_vec())).await;
    assert_eq!(
        waiting_changes(&manager, id),
        [StatusState::Working, StatusState::Done]
    );
    paint(
        &events,
        b"screen\x1b]7501;state=clear\x1b\\\x1b]7501;state=done:app=codex\x1b\\",
    )
    .await;
    assert_eq!(waiting_changes(&manager, id), []);
    paint(
        &events,
        b"\x1b]7501;state=clear\x1b\\\x1b]7501;state=blocked:app=codex:id=w\x1b\\\
          \x1b]7501;state=working:app=codex\x1b\\\x1b]7501;?\x07",
    )
    .await;
    assert_eq!(waiting_changes(&manager, id), [StatusState::Blocked(None)]);
    // A picture that does not say what its holder has leaves them.
    paint(&events, b"screen\x1b]7501;state=idle:app=codex\x07").await;
    assert_eq!(waiting_changes(&manager, id), []);
    paint(&events, b"\x1b]7501;state=clear\x1b\\").await;
    assert_eq!(waiting_changes(&manager, id), [StatusState::Clear]);
    assert!(input.try_recv().is_err(), "a picture is never answered");
}

/// A session that is observed tells the observer of what a repaint changed,
/// and keeps no question text.
#[tokio::test(start_paused = true)]
async fn an_observed_pane_tells_the_observer_of_a_repaint() {
    use crate::observer::feed::{Feed, Observed};
    use crate::observer::{ObservationHub, ObserverMode};
    use crate::ports::{ObserverCapability, ProbeRoot};

    struct KeptShell;
    impl Terminator for KeptShell {
        fn terminate(&self) {}
        fn outlives(&self) -> bool {
            true
        }
        fn probe_root(&self) -> Option<ProbeRoot> {
            Some(ProbeRoot::new(9))
        }
    }

    let hub = Arc::new(ObservationHub::new(ObserverMode::Passive));
    hub.register_backend(
        tauminus_domain::HostRef::Local,
        ObserverCapability::Supported,
    );
    let (feed, mut queues) = Feed::new(hub);
    let manager = SessionManager::new(config());
    manager.set_observer_feed(Arc::new(feed));
    let (id, events, _input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(KeptShell),
        16,
    );
    paint(
        &events,
        b"\x1b]7501;state=clear\x1b\\\x1b]7501;state=blocked:app=codex:msg=SGk\x1b\\",
    )
    .await;
    assert!(matches!(
        queues.evidence.try_recv(),
        Ok(Observed::Status { session, .. }) if session == id
    ));
    let changes = manager.status(id).unwrap().records().drain();
    let [StatusChange::Report { report, .. }] = changes.as_slice() else {
        panic!("{changes:?}");
    };
    assert_eq!(report.question, None);
}

/// Whether a write to another pane goes out when the source, `cols` wide,
/// printed `gap` after the view asked, with `echo` sent to it.
async fn goes_out(cols: u16, before: &[u8], gap: &[u8], echo: &[u8]) -> bool {
    let manager = SessionManager::new(config());
    let open = |cols| {
        let (events_tx, events) = mpsc::channel(16);
        let (input, input_rx) = mpsc::channel(8);
        let stream = TerminalStream {
            input,
            events,
            terminator: Box::new(CountingTerminator::default()),
        };
        let size = TerminalSize::new(cols, 8).unwrap();
        let slot = manager.reserve().unwrap().with_size(size);
        let id = manager.attach(slot, stream, RecordingSink::default(), SessionMeta::local());
        (id, events_tx, input_rx)
    };
    let (source, events, _source_input) = open(cols);
    let (peer, _peer_events, _peer_input) = open(cols);
    send(&events, TerminalEvent::Output(before.to_vec())).await;
    let seen = manager.received(source).unwrap();
    send(&events, TerminalEvent::Output(gap.to_vec())).await;
    let guards = [crate::agents::InputGuard {
        session: source,
        epoch: 0,
        seen: Some(seen),
    }];
    manager.start_guarded_input(peer, &guards, echo, || std::task::Poll::Ready(true)) == Ok(())
}

/// What the shipped console host wrote for cmd.exe at `prompt $G`, measured on
/// Windows 11 at 30 by 8: the start, then each write and its echo.
const CMD_START: &[u8] = b"\x1b[1t\x1b[6n\x1b[c\x1b[?1004h\x1b[?9001h\x1b[1;1H\x1b[?7l\x1b[?7h\
    \x1b]0;C:\\Windows\\system32\\cmd.exe - prompt  $G\x1b\\\
    \x1b]0;C:\\Windows\\system32\\cmd.exe\x1b\\\r\n>";

#[tokio::test(start_paused = true)]
async fn a_completion_is_sent_on_over_the_echoes_cmd_writes() {
    let mut before = CMD_START.to_vec();
    for (typed, echoed) in [
        ("g", "\x1b[2;2Hg\x1b[2;3H"),
        ("it ch", "\x1b[2;3Hit ch\x1b[2;8H"),
        ("eckout ", "\x1b[2;8Heckout \x1b[2;15H"),
        ("0123456789", "\x1b[2;15H0123456789\x1b[2;25H"),
        // Past the last column: the next row, with no newline.
        ("abcdefghijklmnop", "\x1b[2;25Habcdefghijklmnop\x1b[3;11H"),
        ("q", "\x1b[3;11Hq\x1b[3;12H"),
        ("\u{4e2d}\u{6587}", "\x1b[3;12H\u{4e2d}\u{6587}\x1b[3;16H"),
        ("e\u{301}", "\x1b[3;16He\u{301}\x1b[3;17H"),
        ("z", "\x1b[3;17Hz\x1b[3;18H"),
        ("\u{1f600}", "\x1b[3;18H\u{1f600}\x1b[3;20H"),
    ] {
        assert!(
            goes_out(30, &before, echoed.as_bytes(), typed.as_bytes()).await,
            "{typed:?}: {echoed:?}"
        );
        // A prefix of what was sent, as far as the echo got.
        let longer = format!("{typed} and more");
        assert!(goes_out(30, &before, echoed.as_bytes(), longer.as_bytes()).await);
        before.extend_from_slice(echoed.as_bytes());
    }
}

/// PowerShell's line editor on an empty line, as measured.
#[tokio::test(start_paused = true)]
async fn a_completion_is_sent_on_over_the_first_echo_powershell_writes() {
    let start = b"\x1b[1t\x1b[6n\x1b[c\x1b[?1004h\x1b[?9001h\x1b[1;1H> ";
    let echoed = b"\x1b[?25l\x1b[1;3H\x1b[93mg\x1b[39;49m\x1b[0m\x1b[1;4H\x1b[?25h";
    assert!(goes_out(30, start, echoed, b"g").await);
    // With text on the line it draws the line again from its start: a jump
    // back, as the console host built into Windows made too.
    let typed = [&start[..], echoed].concat();
    let redrawn = b"\x1b[?25l\x1b[1;3H\x1b[93mgi\x1b[39;49m\x1b[0m\x1b[1;5H\x1b[?25h";
    assert!(!goes_out(30, &typed, redrawn, b"i").await);
}

#[tokio::test(start_paused = true)]
async fn a_completion_is_refused_when_the_prompt_moved_on() {
    // The line holds `>g`, and the cursor is at row 2, column 3.
    let before = [CMD_START, b"\x1b[2;2Hg\x1b[2;3H"].concat();
    for (what, gap) in [
        ("another row", "\x1b[3;3Hit\x1b[3;5H"),
        ("another row, no text", "\x1b[5;1H"),
        ("a jump back", "\x1b[2;2Hit\x1b[2;4H"),
        ("a jump back after the echo", "\x1b[2;3Hit\x1b[2;2H"),
        ("columns the echo did not cover", "\x1b[2;3Hit\x1b[2;9H"),
        ("columns short of the echo", "\x1b[2;3Hit\x1b[2;4H"),
        ("a position with no text", "\x1b[2;9H"),
        ("the home position", "\x1b[H"),
        ("an erase", "\x1b[2;3H\x1b[K"),
        ("a cleared screen", "\x1b[2J"),
        ("a newline", "it\r\n"),
        ("a carriage return", "it\r"),
        ("a second prompt", "\x1b[2;3Hit\r\n>"),
        ("a prompt drawn elsewhere", "\x1b[3;1H>\x1b[3;2H"),
        ("a scroll", "\x1b[S"),
        ("another form of position", "\x1b[2;3f"),
        ("text that was not sent", "\x1b[2;3Hxy\x1b[2;5H"),
    ] {
        assert!(
            !goes_out(30, &before, gap.as_bytes(), b"it").await,
            "{what}"
        );
    }
    // Nothing was sent to this pane: only a position it already has passes.
    assert!(goes_out(30, &before, b"\x1b[?25l\x1b[2;3H\x1b[?25h", b"").await);
    assert!(!goes_out(30, &before, b"\x1b[2;4H", b"").await);
}

/// Measured at 20 columns, the host writes a carriage return where the echo
/// ends on the last column.
#[tokio::test(start_paused = true)]
async fn a_completion_is_refused_over_a_wrap_written_with_a_carriage_return() {
    let before = [CMD_START, b"\x1b[2;2Habcdefghijklmnopq\x1b[2;19H"].concat();
    assert!(!goes_out(20, &before, b"\x1b[2;19Hrs \r\x1b[3;1H", b"rs ").await);
}

/// At the bottom row a wrap scrolls the screen, as measured after ten Enters.
#[tokio::test(start_paused = true)]
async fn a_completion_is_refused_over_a_scroll() {
    let mut before = CMD_START.to_vec();
    for row in 3..=8 {
        before.extend_from_slice(format!("\x1b[{};2H\r\n>", row - 1).as_bytes());
    }
    before.extend_from_slice(b"\x1b[8;2H\r\n>\x1b[8;2H\r\n>");
    assert!(goes_out(30, &before, b"\x1b[8;2Hg\x1b[8;3H", b"g").await);
    let typed = [before.as_slice(), b"\x1b[8;2Hg\x1b[8;3H"].concat();
    let sent = b"abcdefghijklmnopqrstuvwxyz0123";
    let scrolled = b"\x1b[8;3Habcdefghijklmnopqrstuvwxyz0123\x1b[8;3H";
    assert!(!goes_out(30, &typed, scrolled, sent).await);
}

/// A report cut in two by the start of a repaint is read whole: the holder
/// sends its end after the picture started.
#[tokio::test(start_paused = true)]
async fn a_report_half_read_when_a_holder_paints_is_not_lost() {
    let manager = SessionManager::new(config());
    let (id, events, _input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(Kept),
        16,
    );
    let half = b"\x1b]7501;state=working:ap".to_vec();
    send(&events, TerminalEvent::Output(half)).await;
    send(
        &events,
        TerminalEvent::Repaint(Repaint::Start { fresh: true }),
    )
    .await;
    send(&events, TerminalEvent::Output(b"p=codex\x07".to_vec())).await;
    assert_eq!(waiting_changes(&manager, id), [StatusState::Working]);
}

/// What a tap found in the session's records, at each of its calls.
#[derive(Debug, Default)]
struct StatusTap {
    status: Mutex<Option<Arc<PaneStatus>>>,
    seen: Mutex<Vec<(&'static str, Vec<StatusState>)>>,
}

impl StatusTap {
    fn take(&self, call: &'static str) {
        let held = lock(&self.status).clone().unwrap();
        let changes = held.records().drain();
        let found = changes
            .into_iter()
            .filter_map(|change| match change {
                StatusChange::Report { report, .. } => Some(report.state),
                StatusChange::Gap => None,
                StatusChange::StillWorking { .. } => Some(StatusState::Working),
            })
            .collect();
        lock(&self.seen).push((call, found));
    }
}

impl OutputTap for StatusTap {
    fn output(&self, _: &[u8]) {
        self.take("output");
    }
    fn resize(&self, _: TerminalSize) {}
    fn reported(&self) {
        self.take("repaint");
    }
    fn end(&self) {}
}

/// A tap takes a batch's status changes with the batch, so the records hold
/// them by then; a repaint that changes them says so.
#[tokio::test(start_paused = true)]
async fn a_tap_finds_the_records_as_its_batch_left_them() {
    let manager = SessionManager::new(config());
    let (id, events, _input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(Kept),
        16,
    );
    let tap = Arc::new(StatusTap::default());
    *lock(&tap.status) = Some(manager.status(id).unwrap());
    let kind = TapKind::Agent;
    manager.set_tap(id, kind, Some(tap.clone())).unwrap();
    let working = b"\x1b]7501;state=working:app=codex\x07".to_vec();
    send(&events, TerminalEvent::Output(working)).await;
    paint(
        &events,
        b"\x1b]7501;state=clear\x1b\\\x1b]7501;state=idle:app=codex\x1b\\",
    )
    .await;
    // The same picture again changes nothing.
    paint(
        &events,
        b"\x1b]7501;state=clear\x1b\\\x1b]7501;state=idle:app=codex\x1b\\",
    )
    .await;
    assert_eq!(
        *lock(&tap.seen),
        [
            ("output", vec![StatusState::Working]),
            ("repaint", vec![StatusState::Idle])
        ]
    );
}

/// The pump only borrows the program's input to answer it: closing a session
/// closes the queue though its stream has not ended yet.
#[tokio::test(start_paused = true)]
async fn closing_a_session_closes_the_programs_input() {
    let manager = SessionManager::new(config());
    let (id, _events, mut input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(CountingTerminator::default()),
        16,
    );
    manager.close(id).unwrap();
    settle().await;
    assert_eq!(input.try_recv(), Err(TryRecvError::Disconnected));
}

/// A picture the holder broke off does not finish inside the next one.
#[tokio::test(start_paused = true)]
async fn a_picture_that_broke_off_is_not_part_of_the_next() {
    let manager = SessionManager::new(config());
    let (id, events, _input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(Kept),
        16,
    );
    let working = b"\x1b]7501;state=working:app=codex\x07".to_vec();
    send(&events, TerminalEvent::Output(working)).await;
    assert_eq!(waiting_changes(&manager, id), [StatusState::Working]);
    send(
        &events,
        TerminalEvent::Repaint(Repaint::Start { fresh: true }),
    )
    .await;
    // A `clear` with half of its terminator, and the link breaks.
    let cut = b"\x1b]7501;state=clear\x1b".to_vec();
    send(&events, TerminalEvent::Repaint(Repaint::Bytes(cut))).await;
    paint(&events, b"\\screen").await;
    assert_eq!(waiting_changes(&manager, id), []);
}

/// Output still batched when a picture ends is what the picture already
/// shows: it is read first, and the picture has the last word.
#[tokio::test(start_paused = true)]
async fn output_from_before_a_picture_does_not_come_after_it() {
    let manager = SessionManager::new(config());
    let (id, events, _input, _) = asked_on(
        &manager,
        tauminus_domain::SessionKind::Local,
        Box::new(Kept),
        16,
    );
    // All in one turn of the pump, so no timer flushes in between.
    for event in [
        TerminalEvent::Repaint(Repaint::Start { fresh: true }),
        TerminalEvent::Output(b"\x1b]7501;state=working:app=codex\x07".to_vec()),
        TerminalEvent::Repaint(Repaint::Bytes(
            b"\x1b]7501;state=clear\x1b\\\x1b]7501;state=idle:app=codex\x1b\\".to_vec(),
        )),
        TerminalEvent::Repaint(Repaint::End { same: false }),
    ] {
        events.send(event).await.unwrap();
    }
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(
        waiting_changes(&manager, id),
        [StatusState::Working, StatusState::Idle]
    );
}
