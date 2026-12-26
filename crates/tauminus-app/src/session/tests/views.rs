// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A session outlives its view: views come, go and replace each other while
//! the stream runs on.

use std::collections::HashSet;

use tauminus_domain::shell_marks::Mark;

use super::super::view::View as AppView;
use super::*;
use crate::ports::StreamFollower;

fn grid(cols: u16, rows: u16) -> TerminalSize {
    TerminalSize::new(cols, rows).unwrap()
}

/// What a real view shows: the last checkpoint, then the output after it.
fn screen_of(sink: &RecordingSink) -> avt::Terminal {
    let screens = lock(&sink.screens);
    let snapshot = screens.last().expect("the view got a checkpoint");
    let at = *lock(&sink.screens_at).last().unwrap();
    let mut shown = avt::Terminal::new(
        usize::from(snapshot.size.cols()),
        usize::from(snapshot.size.rows()),
    )
    .unwrap();
    shown.feed(snapshot.contents.as_str());
    let mut bytes = snapshot.utf8_prefix.clone();
    let mut next = at;
    for (from, batch) in lock(&sink.offsets).iter().zip(lock(&sink.batches).iter()) {
        assert_eq!(*from, next, "no gap and no byte twice");
        next += batch.len() as u64;
        bytes.extend_from_slice(batch);
    }
    shown.feed(std::str::from_utf8(&bytes).unwrap());
    shown
}

fn assert_same_screen(shown: &avt::Terminal, expected: &avt::Terminal) {
    assert_eq!(shown.dump(), expected.dump());
}

/// Lets the last batch out: it waits for the flush interval.
async fn flushed() {
    tokio::time::sleep(Duration::from_millis(20)).await;
}

/// Reads as a view does, acknowledging what it got, until it has everything
/// the stream printed.
async fn catch_up(sessions: &SessionManager, id: SessionId, number: u32, sink: &RecordingSink) {
    let mut acked = 0;
    loop {
        flushed().await;
        let shown = sink.output().len();
        if shown == acked {
            return;
        }
        sessions.acknowledge(id, number, shown - acked).unwrap();
        acked = shown;
    }
}

fn ids(sessions: &SessionManager) -> Vec<SessionId> {
    sessions.list().into_iter().map(|one| one.id).collect()
}

/// A sink of a page, as the app's channels are.
struct PageSink(RecordingSink, u64);

impl OutputSink for PageSink {
    fn send_output(&self, at: u64, batch: Vec<u8>) -> Result<(), SinkClosed> {
        self.0.send_output(at, batch)
    }
    fn send_exit(&self, code: Option<u32>) {
        self.0.send_exit(code);
    }
    fn send_screen(&self, at: u64, snapshot: ScreenSnapshot) -> bool {
        self.0.send_screen(at, snapshot)
    }
    fn page(&self) -> Option<u64> {
        Some(self.1)
    }
}

#[test]
fn ids_are_random_over_all_128_bits_in_every_thread() {
    let threads: Vec<_> = (0..4)
        .map(|_| std::thread::spawn(|| (0..500).map(|_| new_id()).collect::<Vec<_>>()))
        .collect();
    let all: Vec<_> = threads
        .into_iter()
        .flat_map(|thread| thread.join().unwrap())
        .collect();
    assert_eq!(all.iter().collect::<HashSet<_>>().len(), 2000);
    // Every bit takes both values: none is a constant or a small counter.
    let (ones, zeros) = all.iter().fold((0, 0), |(ones, zeros), id| {
        (ones | id.get(), zeros | !id.get())
    });
    assert_eq!((ones, zeros), (u128::MAX, u128::MAX));
}

#[tokio::test(start_paused = true)]
async fn a_view_that_fails_while_output_floods_leaves_the_session_running() {
    let h = Harness::new(SessionConfig {
        watermarks: Watermarks::new(4096, 1024).unwrap(),
        ..config()
    });
    let (id, remote) = h.open_ok();
    let mut expected = avt::Terminal::new(80, 24).unwrap();
    let line = |i: usize| format!("line {i} {}\r\n", "x".repeat(60));
    // The view acknowledges nothing, so the program is held back.
    let mut printed = 0;
    loop {
        let text = line(printed);
        let event = TerminalEvent::Output(text.clone().into());
        if remote.events.try_send(event).is_err() {
            break;
        }
        expected.feed(text.as_str());
        printed += 1;
        settle().await;
    }
    // Then its channel fails, which shows at the next batch sent.
    h.sink.closed.store(true, Ordering::Relaxed);
    let sent = h.sink.output().len();
    h.sessions.acknowledge(id, FIRST_VIEW, sent).unwrap();
    for i in printed..printed + 500 {
        output(&remote, line(i).as_bytes()).await;
        expected.feed(line(i).as_str());
    }
    settle().await;
    assert_eq!((remote.terminations(), remote.kills()), (0, 0));
    assert_eq!(h.sessions.open_count(), 1);
    let view = RecordingSink::default();
    let attached = h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert_eq!(attached.end, None);
    assert_eq!(attached.at, h.sessions.received(id).unwrap());
    assert_same_screen(&screen_of(&view), &expected);
}

/// The acceptance case, without a webview: a program that prints without
/// pause, on either screen, and a hundred page loads at any point.
#[tokio::test(start_paused = true)]
async fn a_hundred_page_loads_lose_no_session_and_the_screen_matches() {
    for full_screen in [false, true] {
        let h = Harness::new(SessionConfig {
            flush_bytes: 512,
            watermarks: Watermarks::new(2048, 512).unwrap(),
            ..config()
        });
        let (id, remote) = h.open_ok();
        let mut expected = avt::Terminal::new(80, 24).unwrap();
        let start = if full_screen {
            "$ top\r\n\x1b[?1049h\x1b[2J"
        } else {
            "$ yes\r\n"
        };
        expected.feed(start);
        output(&remote, start.as_bytes()).await;
        // The tap hears each batch flushed after it is set.
        flushed().await;
        let tap = Arc::new(RecordingTap::default());
        h.sessions
            .set_tap(id, TapKind::Recording, Some(Arc::clone(&tap) as _))
            .unwrap();
        settle().await;
        let mut printed = Vec::new();
        let mut view = h.sink.clone();
        let mut number = FIRST_VIEW;
        for load in 0..100 {
            for i in 0..(load % 7) * 5 {
                let text = if full_screen {
                    format!(
                        "\x1b[{};{}H\x1b[3{}m❯ {load}.{i}",
                        i % 24 + 1,
                        load % 70 + 1,
                        i % 8
                    )
                } else {
                    format!("❯ {load}.{i} {}\r\n", "é".repeat(i % 50))
                };
                expected.feed(text.as_str());
                printed.extend_from_slice(text.as_bytes());
                // Cut inside a character or a sequence.
                let (first, second) = text.as_bytes().split_at(text.len().min(load % 11));
                output(&remote, first).await;
                output(&remote, second).await;
                // A slow view acknowledges now and then.
                if i % 4 == 0 {
                    h.sessions.acknowledge(id, number, 300).unwrap();
                }
            }
            if load % 3 == 0 {
                settle().await;
            }
            // Some pages go without the channel ever failing.
            view.closed.store(load % 2 == 0, Ordering::Relaxed);
            assert_eq!(h.sessions.page_gone(), 1);
            let next = RecordingSink::default();
            let attached = h.sessions.attach_view(id, next.clone()).await.unwrap();
            assert_eq!(attached.end, None);
            number = attached.view;
            catch_up(&h.sessions, id, number, &next).await;
            assert_same_screen(&screen_of(&next), &expected);
            let old = std::mem::replace(&mut view, next);
            let heard = old.batches().len();
            output(&remote, b"\x1b[m").await;
            expected.feed("\x1b[m");
            printed.extend_from_slice(b"\x1b[m");
            flushed().await;
            assert_same_screen(&screen_of(&view), &expected);
            assert_eq!(old.batches().len(), heard);
        }
        assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
        assert_eq!(ids(&h.sessions), [id]);
        assert_eq!((remote.terminations(), remote.kills()), (0, 0));
        // What records the session heard every byte once, and no checkpoint.
        assert_eq!(*lock(&tap.output), printed);
    }
}

#[tokio::test(start_paused = true)]
async fn an_exit_nobody_watched_waits_for_the_next_view() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    output(&remote, b"\x1b]2;build\x07done\r\n").await;
    settle().await;
    h.sessions.page_gone();
    output(&remote, b"last words").await;
    let ended = TerminalEvent::Exited { code: Some(3) };
    remote.events.send(ended).await.unwrap();
    settle().await;
    assert_eq!(h.sink.exits(), vec![], "nobody was there to hear it");
    let listed = h.sessions.list();
    let end = SessionEnd {
        code: Some(3),
        lost: false,
    };
    assert_eq!(listed.len(), 1);
    assert_eq!((listed[0].id, listed[0].end), (id, Some(end)));
    assert!(!listed[0].seen);

    let view = RecordingSink::default();
    let attached = h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert_eq!(attached.end, Some(end));
    assert!(
        screen_of(&view)
            .screen()
            .line(1)
            .unwrap()
            .text()
            .starts_with("last words")
    );
    assert_eq!(view.exits(), vec![Some(3)]);
    let seen: Vec<_> = h.sessions.list().iter().map(|one| one.seen).collect();
    assert_eq!(seen, [true]);
    let (_other, _remote) = h.open_ok();
    let again = RecordingSink::default();
    h.sessions.attach_view(id, again.clone()).await.unwrap();
    assert_eq!(again.exits(), vec![Some(3)]);
    // Closing its tab forgets it.
    h.sessions.close(id).unwrap();
    assert!(matches!(
        h.sessions.attach_view(id, RecordingSink::default()).await,
        Err(SessionError::NotFound(gone)) if gone == id
    ));
}

#[tokio::test(start_paused = true)]
async fn a_lost_connection_nobody_watched_is_told_as_lost() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    h.sessions.page_gone();
    remote.events.send(TerminalEvent::Lost).await.unwrap();
    settle().await;
    let view = RecordingSink::default();
    let attached = h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert!(attached.end.unwrap().lost);
    assert_eq!(view.lost.load(Ordering::Relaxed), 1);
    assert_eq!(view.exits(), vec![]);
}

#[tokio::test(start_paused = true)]
async fn ended_sessions_that_were_seen_are_kept_to_a_limit() {
    let h = Harness::new(config());
    let unseen = h.sessions.reserve().unwrap();
    let pending = unseen.id();
    h.sessions.keep_ended(
        unseen,
        SessionMeta::local(),
        "unseen",
        SessionEnd {
            code: Some(0),
            lost: false,
        },
    );
    let mut all = Vec::new();
    for _ in 0..66 {
        let (id, remote) = h.open_ok();
        let ended = TerminalEvent::Exited { code: Some(0) };
        remote.events.send(ended).await.unwrap();
        settle().await;
        all.push(id);
    }
    for (n, id) in all.into_iter().enumerate() {
        let shown = h.sessions.attach_view(id, RecordingSink::default()).await;
        assert_eq!(shown.is_ok(), n >= 2, "session {n}");
    }
    let view = RecordingSink::default();
    h.sessions.attach_view(pending, view.clone()).await.unwrap();
    assert!(
        screen_of(&view)
            .screen()
            .line(0)
            .unwrap()
            .text()
            .starts_with("unseen")
    );
}

#[tokio::test(start_paused = true)]
async fn attaching_during_a_resize_gives_one_grid_and_what_follows_it() {
    let h = Harness::new(config());
    let (id, mut remote) = h.open_ok();
    output(&remote, b"before").await;
    settle().await;
    h.sessions.page_gone();
    // The new view asks for its size, and the program answers it late.
    h.sessions.resize(id, grid(100, 30)).await.unwrap();
    let view = RecordingSink::default();
    let attached = h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert_eq!(attached.size, TerminalSize::default());
    assert_eq!(lock(&view.screens)[0].size, TerminalSize::default());
    remote
        .expect_inputs(&[TerminalInput::Resize(grid(100, 30))])
        .await;
    output(&remote, b"after").await;
    flushed().await;
    assert_eq!(*lock(&view.grids), [(0, grid(100, 30))]);
    assert_eq!(view.output(), b"after");
    // One that attaches after the resize starts at the new size.
    let view = RecordingSink::default();
    let attached = h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert_eq!(attached.size, grid(100, 30));
    assert!(lock(&view.grids).is_empty());
}

#[tokio::test(start_paused = true)]
async fn of_two_views_the_newest_stays_and_the_old_hears_nothing_more() {
    let h = Harness::new(SessionConfig {
        watermarks: Watermarks::new(8, 4).unwrap(),
        ..config()
    });
    let (id, remote) = h.open_ok();
    output(&remote, b"0123456789").await;
    flushed().await;
    let (first, second) = (RecordingSink::default(), RecordingSink::default());
    // Both are on their way before the session reads either.
    let (one, two) = tokio::join!(
        h.sessions.attach_view(id, first.clone()),
        h.sessions.attach_view(id, second.clone()),
    );
    let (one, two) = (one.unwrap(), two.unwrap());
    assert!(two.view > one.view);
    output(&remote, b"next").await;
    flushed().await;
    assert_eq!(second.output(), b"next");
    assert_eq!((first.output(), h.sink.output().len()), (vec![], 10));
    // What the replaced views acknowledge does not count for the new one.
    output(&remote, b"567890").await;
    flushed().await;
    for view in [FIRST_VIEW, one.view] {
        h.sessions.acknowledge(id, view, 100).unwrap();
    }
    remote
        .events
        .send(TerminalEvent::Output(b"held".to_vec()))
        .await
        .unwrap();
    flushed().await;
    assert_eq!(second.output(), b"next567890", "the program is paused");
    h.sessions.acknowledge(id, two.view, 10).unwrap();
    flushed().await;
    assert_eq!(second.output(), b"next567890held");
    assert_eq!(*lock(&second.offsets), [10, 14, 20]);
}

#[tokio::test(start_paused = true)]
async fn an_unknown_or_closed_session_is_not_found_and_starts_nothing() {
    let h = Harness::new(config());
    let (id, _remote) = h.open_ok();
    h.sessions.close(id).unwrap();
    for gone in [id, SessionId::new(7)] {
        let view = RecordingSink::default();
        assert!(matches!(
            h.sessions.attach_view(gone, view.clone()).await,
            Err(SessionError::NotFound(asked)) if asked == gone
        ));
        assert!(lock(&view.screens).is_empty());
    }
    settle().await;
    assert_eq!(h.launcher.launches.load(Ordering::Relaxed), 1);
    assert_eq!(h.sessions.open_count(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_page_load_lets_a_paused_program_go_on() {
    let h = Harness::with_launcher(
        FakeLauncher::with_event_capacity(1),
        SessionConfig {
            flush_bytes: 4,
            watermarks: Watermarks::new(8, 4).unwrap(),
            ..config()
        },
    );
    let (id, remote) = h.open_ok();
    output(&remote, b"0123456789ab").await;
    settle().await;
    output(&remote, b"queued").await;
    settle().await;
    let full = remote.events.try_send(TerminalEvent::Output(b"x".to_vec()));
    assert!(matches!(full, Err(TrySendError::Full(_))), "paused");
    h.sessions.page_gone();
    settle().await;
    for _ in 0..50 {
        output(&remote, &[b'y'; 1000]).await;
    }
    settle().await;
    assert_eq!(h.sessions.received(id).unwrap(), 12 + 6 + 50_000);
    assert_eq!(h.sink.output().len(), 12, "the old page got nothing more");
}

#[tokio::test(start_paused = true)]
async fn a_session_whose_page_went_while_it_opened_ends_at_once() {
    let h = Harness::new(config());
    let asked = h.sessions.page();
    h.sessions.page_gone();
    let late = |page| {
        h.shells
            .open(
                &LocalShell::default(),
                TerminalSize::default(),
                PageSink(RecordingSink::default(), page),
            )
            .unwrap()
    };
    let id = late(asked);
    let remote = h.launcher.take_remote();
    settle().await;
    assert_eq!(remote.terminations(), 1);
    assert_eq!(h.sessions.list(), Vec::new());
    assert!(h.sessions.meta(id).is_err());
    // The same open for the page there is now runs.
    let id = late(h.sessions.page());
    let remote = h.launcher.take_remote();
    settle().await;
    assert_eq!((remote.terminations(), ids(&h.sessions)), (0, vec![id]));
    // Nor may the old page take a session over from the new one.
    let stale = PageSink(RecordingSink::default(), asked);
    assert!(matches!(
        h.sessions.attach_view(id, stale).await,
        Err(SessionError::ViewReplaced)
    ));
}

#[tokio::test(start_paused = true)]
async fn a_view_that_asks_just_before_the_stream_ends_gets_the_end_once() {
    for asked_first in [false, true] {
        let h = Harness::new(config());
        let (id, remote) = h.open_ok();
        h.sessions.page_gone();
        settle().await;
        output(&remote, b"bye").await;
        let ended = TerminalEvent::Exited { code: Some(1) };
        let view = RecordingSink::default();
        let attach = h.sessions.attach_view(id, view.clone());
        let end = remote.events.send(ended);
        // Whichever the pump reads first, the view gets both, once.
        if asked_first {
            let (attached, sent) = tokio::join!(attach, end);
            attached.unwrap();
            sent.unwrap();
        } else {
            let (sent, attached) = tokio::join!(end, attach);
            attached.unwrap();
            sent.unwrap();
        }
        settle().await;
        assert_eq!(view.exits(), vec![Some(1)], "{asked_first}");
        let shown = screen_of(&view);
        assert!(shown.screen().line(0).unwrap().text().starts_with("bye"));
    }
}

#[tokio::test(start_paused = true)]
async fn the_streams_end_reaches_its_follower_whoever_watches() {
    #[derive(Default)]
    struct Ends(Mutex<Vec<bool>>);
    impl StreamFollower for Ends {
        fn ended(&self, lost: bool) {
            lock(&self.0).push(lost);
        }
    }
    struct Followed(Arc<Ends>);
    impl OutputSink for Followed {
        fn send_output(&self, _: u64, _: Vec<u8>) -> Result<(), SinkClosed> {
            Err(SinkClosed)
        }
        fn send_exit(&self, _: Option<u32>) {}
        fn follower(&self) -> Option<Arc<dyn StreamFollower>> {
            Some(Arc::clone(&self.0) as _)
        }
    }
    for lost in [false, true] {
        let h = Harness::new(config());
        let ends = Arc::new(Ends::default());
        let id = h
            .shells
            .open(
                &LocalShell::default(),
                TerminalSize::default(),
                Followed(Arc::clone(&ends)),
            )
            .unwrap();
        let remote = h.launcher.take_remote();
        output(&remote, b"x").await;
        settle().await;
        // The first view failed. The stream did not end with it.
        assert!(lock(&ends.0).is_empty());
        if lost {
            let view = RecordingSink::default();
            h.sessions.attach_view(id, view).await.unwrap();
        }
        let end = if lost {
            TerminalEvent::Lost
        } else {
            TerminalEvent::Exited { code: Some(0) }
        };
        remote.events.send(end).await.unwrap();
        settle().await;
        assert_eq!(*lock(&ends.0), [lost]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_late_view_learns_the_title_folder_and_command_marks() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    output(
        &remote,
        b"\x1b]7;file://mac/work\x07\x1b]133;A\x07$ \x1b]133;B\x07",
    )
    .await;
    settle().await;
    h.sessions.write(id, b"make\r".to_vec()).await.unwrap();
    output(
        &remote,
        b"make\r\n\x1b]133;C\x07\x1b]2;making\x1b\\one\r\ntwo",
    )
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    let attached = h
        .sessions
        .attach_view(id, RecordingSink::default())
        .await
        .unwrap();
    let shell = attached.shell;
    assert_eq!(shell.title.as_deref(), Some("making"));
    // The mark after it has it.
    assert_eq!(shell.folder, None);
    assert_eq!(shell.marks[0].folder.as_deref(), Some("file://mac/work"));
    assert_eq!(shell.first_folder.as_deref(), Some("file://mac/work"));
    assert!(shell.prompted);
    let marks: Vec<_> = shell.marks.iter().map(|m| (m.mark, m.at)).collect();
    assert_eq!(
        marks,
        [
            (Mark::Prompt { secondary: false }, Some((0, 0))),
            (Mark::Input, Some((0, 2))),
            (Mark::Output, Some((1, 0))),
        ]
    );
    // The end of that command is live output for the new view, and the
    // screen it scrolls off takes its marks along.
    output(&remote, &b"\r\n".repeat(30)).await;
    settle().await;
    let attached = h
        .sessions
        .attach_view(id, RecordingSink::default())
        .await
        .unwrap();
    assert!(attached.shell.marks.iter().all(|mark| mark.at.is_none()));
}

#[tokio::test(start_paused = true)]
async fn old_marks_are_dropped_by_whole_commands_and_still_counted() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    for _ in 0..300 {
        output(
            &remote,
            b"\x1b]133;A\x07$ \x1b]133;B\x07x\r\n\x1b]133;C\x07\x1b]133;D;0\x07",
        )
        .await;
    }
    // A folder a program named after a line was typed is not the shell's own.
    settle().await;
    let attached = h
        .sessions
        .attach_view(id, RecordingSink::default())
        .await
        .unwrap();
    let shell = attached.shell;
    assert!(shell.marks.len() <= 256);
    assert_eq!(shell.marks[0].mark, Mark::Prompt { secondary: false });
    let kept = shell.marks.iter().filter(|m| m.mark == Mark::Output);
    assert_eq!(shell.numbered as usize + kept.count(), 300);
}

#[tokio::test(start_paused = true)]
async fn a_view_without_a_checkpoint_is_told_and_may_go_on() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    // More combining marks than a cell keeps: the model cannot draw this.
    let cluster = format!("z{}", "\u{301}".repeat(avt::MAX_COMBINING_MARKS + 1));
    output(&remote, cluster.as_bytes()).await;
    settle().await;
    let view = RecordingSink::default();
    h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert_eq!(view.gaps.load(Ordering::Relaxed), 1);
    assert!(lock(&view.screens).is_empty());
    assert!(matches!(
        h.sessions.recover_local_screen(id).await,
        Err(SessionError::ScreenCheckpointUnavailable)
    ));
    output(&remote, b"live").await;
    flushed().await;
    assert_eq!(view.output(), b"live");
}

#[tokio::test(start_paused = true)]
async fn a_request_the_pump_never_read_is_answered_from_the_ended_session() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    h.sessions.page_gone();
    settle().await;
    output(&remote, b"bye").await;
    let ended = TerminalEvent::Exited { code: Some(1) };
    remote.events.send(ended).await.unwrap();
    settle().await;
    let sink = RecordingSink::default();
    let (reply, attached) = tokio::sync::oneshot::channel();
    let view = AppView {
        number: 2,
        sink: Box::new(sink.clone()),
    };
    ViewRequest::Attach { view, reply }.answer_ended(id, &h.sessions.ended);
    assert_eq!(attached.await.unwrap().unwrap().end.unwrap().code, Some(1));
    assert_eq!(sink.exits(), vec![Some(1)]);
    let (reply, recovered) = tokio::sync::oneshot::channel();
    ViewRequest::Recover(reply).answer_ended(id, &h.sessions.ended);
    assert!(matches!(
        recovered.await.unwrap(),
        Err(SessionError::NotFound(_))
    ));
}

/// The page went while the pump read the last output: the exit in the same
/// burst went to a dead view, so it still waits for a live one.
#[tokio::test(start_paused = true)]
async fn an_exit_told_to_a_page_that_just_went_counts_as_unseen() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    let ended = TerminalEvent::Exited { code: Some(7) };
    remote.events.send(ended).await.unwrap();
    h.sessions.page_gone();
    // The pump has not run since. Its view is told to go only as it ends.
    let entry = Arc::clone(&lock(&h.sessions.sessions)[&id].control);
    entry.view_gone.notified().await;
    settle().await;
    let listed = h.sessions.list();
    assert_eq!((listed.len(), listed[0].seen), (1, false));
}

/// A page asked for the session as its stream ended, and went before the
/// answer: the next page still has to hear how it ended.
#[tokio::test(start_paused = true)]
async fn a_request_of_a_page_that_went_leaves_the_end_unseen() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    h.sessions.page_gone();
    settle().await;
    let asked = h.sessions.page();
    let ended = TerminalEvent::Exited { code: Some(7) };
    remote.events.send(ended).await.unwrap();
    settle().await;
    h.sessions.page_gone();
    let sink = RecordingSink::default();
    let (reply, attached) = tokio::sync::oneshot::channel();
    let view = AppView {
        number: 2,
        sink: Box::new(PageSink(sink.clone(), asked)),
    };
    ViewRequest::Attach { view, reply }.answer_ended(id, &h.sessions.ended);
    let refused = attached.await.unwrap();
    assert!(matches!(refused, Err(SessionError::ViewReplaced)));
    assert_eq!(sink.exits(), Vec::<Option<u32>>::new());
    assert!(!h.sessions.list()[0].seen);
    let now = PageSink(RecordingSink::default(), h.sessions.page());
    let shown = h.sessions.attach_view(id, now).await.unwrap();
    assert_eq!(shown.end.unwrap().code, Some(7));
    assert!(h.sessions.list()[0].seen);
}

/// A program that prints faster than the pump reads: with no view nothing
/// pauses it, and the pump must still answer views and the close.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_flood_nobody_watches_cannot_keep_a_view_or_the_close_waiting() {
    let limit = Duration::from_secs(20);
    let h = Harness::with_launcher(FakeLauncher::with_event_capacity(4), config());
    let (id, remote) = h.open_ok();
    h.sessions.page_gone();
    let events = remote.events.clone();
    let sent = Arc::new(AtomicUsize::new(0));
    let printed = Arc::clone(&sent);
    let program = std::thread::spawn(move || {
        while events
            .blocking_send(TerminalEvent::Output(b"y\r\n".repeat(400)))
            .is_ok()
        {
            printed.fetch_add(1, Ordering::Relaxed);
        }
    });
    while sent.load(Ordering::Relaxed) < 200 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let view = RecordingSink::default();
    let attached = tokio::time::timeout(limit, h.sessions.attach_view(id, view.clone()))
        .await
        .expect("the attach is answered")
        .unwrap();
    assert!(attached.at > 0);
    // Watched but not acknowledged, it pauses; unwatched again, it goes on.
    h.sessions.page_gone();
    let before = sent.load(Ordering::Relaxed);
    tokio::time::timeout(limit, async {
        while sent.load(Ordering::Relaxed) < before + 200 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("nobody watches, so nothing holds the program back");
    h.sessions.close(id).unwrap();
    tokio::time::timeout(limit, async {
        while remote.terminations() == 0 {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the close reaches the program");
    drop(remote);
    // Past the grace period the pump is gone, and the program's writes fail.
    tokio::task::spawn_blocking(move || program.join().unwrap())
        .await
        .unwrap();
}

/// Output held back for a slow view while a device reads along.
fn paused_with_a_device() -> SessionConfig {
    SessionConfig {
        flush_bytes: 4,
        watermarks: Watermarks::new(8, 4).unwrap(),
        ..config()
    }
}

#[tokio::test(start_paused = true)]
async fn output_held_for_a_slow_view_goes_first_once_its_device_leaves() {
    let h = Harness::new(paused_with_a_device());
    let (id, remote) = h.open_ok();
    let device = h.sessions.reattach_local_output(id).unwrap();
    output(&remote, b"0123456789ab").await;
    settle().await;
    output(&remote, b"held").await;
    flushed().await;
    // Waits in the batcher, and leaves it once nothing may be held back.
    output(&remote, b"x").await;
    settle().await;
    assert_eq!(h.sink.output(), b"0123456789ab");
    drop(device);
    flushed().await;
    h.sessions.acknowledge(id, FIRST_VIEW, 12).unwrap();
    flushed().await;
    output(&remote, b"after").await;
    flushed().await;
    assert_eq!(h.sink.output(), b"0123456789abheldxafter");
    let mut next = 0;
    for (at, batch) in lock(&h.sink.offsets).iter().zip(h.sink.batches()) {
        assert_eq!(*at, next, "each batch names its own place");
        next += batch.len() as u64;
    }
}

#[tokio::test(start_paused = true)]
async fn a_view_that_replaces_a_slow_one_gets_what_was_held_back_once() {
    let h = Harness::new(paused_with_a_device());
    let (id, remote) = h.open_ok();
    let _device = h.sessions.reattach_local_output(id).unwrap();
    output(&remote, b"0123456789ab").await;
    settle().await;
    output(&remote, b"held").await;
    flushed().await;
    let view = RecordingSink::default();
    let attached = h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert_eq!(attached.at, 16);
    output(&remote, b"!").await;
    flushed().await;
    assert_eq!(view.output(), b"!");
    let shown = screen_of(&view);
    let line = shown.screen().line(0).unwrap().text();
    assert!(line.starts_with("0123456789abheld! "), "{line}");
    assert_eq!(h.sink.output(), b"0123456789ab");
}

struct FakeTelnet(FakeLauncher);

impl crate::ports::TelnetConnector for FakeTelnet {
    fn connect<'a>(
        &'a self,
        _target: &'a tauminus_domain::TelnetTarget,
        size: TerminalSize,
    ) -> crate::ports::BoxFuture<'a, Result<TerminalStream, crate::ports::ConnectError>> {
        let shell = LocalShell::default();
        let stream = self.0.launch(&shell, size).unwrap();
        Box::pin(async { Ok(stream) })
    }
}

/// A Telnet login has no target of its own, so the host it was opened from
/// is what puts its tab back on the right host.
#[tokio::test(start_paused = true)]
async fn a_telnet_session_is_listed_with_the_host_it_was_opened_from() {
    let sessions = Arc::new(SessionManager::new(config()));
    let connector = Arc::new(FakeTelnet(FakeLauncher::default()));
    let telnet = crate::telnet::TelnetSessions::new(connector, Arc::clone(&sessions));
    let host = tauminus_domain::HostId::parse("switch").unwrap();
    let target = tauminus_domain::TelnetTarget {
        host: tauminus_domain::HostName::parse("switch.test").unwrap(),
        port: 23,
        encoding: tauminus_domain::Encoding::default(),
    };
    let sink = RecordingSink::default();
    let id = telnet
        .open(host.clone(), &target, grid(80, 24), sink)
        .await
        .unwrap();
    let listed = sessions.list();
    assert_eq!((listed.len(), listed[0].id), (1, id));
    assert_eq!(listed[0].meta.saved_host(), Some(&host));
}

const CLEAR: &str = "\x18\x1bc";

/// What a view gets for `rows`: it draws nothing before the last of them.
fn held(rows: &str) -> String {
    format!("{CLEAR}\x1b[?2026h{rows}\x1b[H\x1b[?2026l")
}

/// What the keeper of a session sends to paint it: rows, then the screen.
async fn repaint(remote: &Remote, fresh: bool, rows: &[&str], screen: &str) {
    repaint_as(remote, fresh, false, rows, screen).await;
}

/// As [`repaint`]. `same`: the session had all of it.
async fn repaint_as(remote: &Remote, fresh: bool, same: bool, rows: &[&str], screen: &str) {
    let paint = |paint| remote.events.send(TerminalEvent::Repaint(paint));
    paint(Repaint::Start { fresh }).await.unwrap();
    paint(Repaint::Rows(CLEAR.into())).await.unwrap();
    for row in rows {
        // In pieces that may end inside a character.
        for piece in row.as_bytes().chunks(3) {
            paint(Repaint::Rows(piece.to_vec())).await.unwrap();
        }
    }
    paint(Repaint::Bytes(screen.into())).await.unwrap();
    paint(Repaint::End { same }).await.unwrap();
    flushed().await;
}

#[tokio::test(start_paused = true)]
async fn a_view_gets_the_rows_above_the_screen() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    let replays = || remote.replays.load(Ordering::Relaxed);
    let above = |sink: &RecordingSink| lock(&sink.screens).last().unwrap().above.clone();
    lock(&h.sessions.sessions)[&id]
        .control
        .views_gone
        .store(FIRST_VIEW, Ordering::Relaxed);
    repaint(&remote, true, &["m\u{1ed9}t\r\n", "hai\r\n"], "$ ").await;

    // Nobody was there. The first to come needs no second paint, and takes
    // the rows along.
    let view = RecordingSink::default();
    h.sessions.attach_view(id, view.clone()).await.unwrap();
    let all = above(&view).unwrap();
    assert_eq!((all.rows, all.fresh), (held("m\u{1ed9}t\r\nhai\r\n"), true));
    assert_eq!((lock(&view.screens).len(), replays()), (1, 0));

    // A page that loads again asks for them.
    let view = RecordingSink::default();
    h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert_eq!((above(&view), replays()), (None, 1));
    repaint(&remote, true, &["hi\r\n"], "$ ").await;
    assert_eq!(above(&view).unwrap().rows, held("hi\r\n"));

    // After a loss the view has the rest, and a later one does not.
    repaint(&remote, false, &["b\u{1ed1}n\r\n"], "$ ").await;
    let more = above(&view).unwrap();
    assert!(!more.fresh && more.rows.starts_with(&held("b\u{1ed1}n\r\n")));
    assert_eq!(replays(), 1);
    let view = RecordingSink::default();
    h.sessions.attach_view(id, view.clone()).await.unwrap();
    assert_eq!((above(&view), replays()), (None, 2));
}

/// The page has all output by then: it only lacks the scrollback, and its
/// marks stay where they are.
#[tokio::test(start_paused = true)]
async fn the_rows_alone_change_nothing_on_the_screen() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    output(&remote, b"\x1b]133;A\x07$ \x1b]133;B\x07ls").await;
    flushed().await;
    let view = RecordingSink::default();
    let first = h.sessions.attach_view(id, view.clone()).await.unwrap();
    let marks = |state: &ShellState| state.marks.iter().map(|m| m.at).collect::<Vec<_>>();
    assert_eq!(marks(&first.shell), [Some((0, 0)), Some((0, 2))]);
    let before = lock(&view.screens)[0].contents.clone();

    for _ in 0..2 {
        repaint_as(&remote, true, true, &["old\r\n"], "\x1b[Hof the holder").await;
        let shown = lock(&view.screens).last().unwrap().clone();
        assert_eq!(shown.contents, before);
        let above = shown.above.unwrap();
        assert_eq!((above.rows, above.fresh), (held("old\r\n"), true));
        assert_eq!(marks(&above.shell.unwrap()), marks(&first.shell));
    }

    // With output the session never had, the picture is what counts.
    repaint_as(&remote, true, false, &["old\r\n"], "\x1b[Hnew").await;
    let shown = lock(&view.screens).last().unwrap().clone();
    assert!(
        shown.contents.starts_with("ne") && !shown.contents.contains("ls"),
        "{shown:?}"
    );
    assert_eq!(shown.above.unwrap().shell, None);
}

/// The holder moves the rows off the screen with a screen of line feeds, which
/// leaves the cursor at the bottom. The picture must start at the top again:
/// it would push empty rows into the scrollback otherwise.
#[tokio::test(start_paused = true)]
async fn no_empty_rows_come_between_the_scrollback_and_the_screen() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    let view = RecordingSink::default();
    h.sessions.attach_view(id, view.clone()).await.unwrap();
    for (fresh, same) in [(true, false), (false, false), (true, true)] {
        let rows = usize::from(lock(&view.screens)[0].size.rows());
        let settle = "\n".repeat(rows - 1);
        let screen = "\x1b[H\x1b[2Jtop\r\nnext";
        repaint_as(
            &remote,
            fresh,
            same,
            &["one\r\n", "two\r\n", &settle],
            screen,
        )
        .await;

        let shown = lock(&view.screens).last().unwrap().clone();
        let cols = usize::from(shown.size.cols());
        let mut page = avt::Terminal::with_scrollback(cols, rows, None).unwrap();
        // As xterm.js: what it erases does not go into the scrollback.
        page.keep_erased_screen(false);
        page.feed(shown.above.unwrap().rows.chars());
        page.feed(shown.contents.chars());
        let all: Vec<_> = page
            .primary_screen()
            .all_lines()
            .map(avt::Line::text)
            .collect();
        let all: Vec<_> = all.iter().map(|line| line.trim_end()).collect();
        assert_eq!(all[..4], ["one", "two", "top", "next"], "{fresh} {same}");
        assert_eq!(all.len(), rows + 2, "{fresh} {same}");
    }
}

/// As the view's terminal does. A page that loads again would lack the rows
/// that came back, and have empty ones below the prompt.
#[tokio::test(start_paused = true)]
async fn a_taller_screen_shows_the_rows_above_it_again() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    let resize = async |cols, rows| {
        let size = TerminalSize::new(cols, rows).unwrap();
        let event = TerminalEvent::Resized(size);
        remote.events.send(event).await.unwrap();
        flushed().await;
    };
    let shown = async || {
        let view = RecordingSink::default();
        h.sessions.attach_view(id, view.clone()).await.unwrap();
        let shot = lock(&view.screens).last().unwrap().clone();
        let (cols, rows) = (usize::from(shot.size.cols()), usize::from(shot.size.rows()));
        let mut page = avt::Terminal::new(cols, rows).unwrap();
        page.feed(shot.contents.chars());
        let lines = page.screen().visible_lines().map(avt::Line::text);
        lines
            .map(|line| line.trim_end().to_owned())
            .collect::<Vec<_>>()
    };
    let lines = |from, to| (from..=to).map(|n| format!("line {n}"));
    resize(80, 24).await;
    let text: String = lines(1, 50).map(|line| line + "\r\n").collect();
    output(&remote, format!("{text}$ ").as_bytes()).await;
    flushed().await;
    let bottom = |from| lines(from, 50).chain(["$".to_owned()]).collect::<Vec<_>>();
    assert_eq!(shown().await, bottom(28));
    resize(90, 38).await;
    assert_eq!(shown().await, bottom(14));

    // Also where the rows came from the keeper, while nobody looked.
    lock(&h.sessions.sessions)[&id]
        .control
        .views_gone
        .store(FIRST_VIEW, Ordering::Relaxed);
    resize(80, 24).await;
    let rows: Vec<_> = lines(1, 27).map(|line| line + "\r\n").collect();
    let mut rows: Vec<_> = rows.iter().map(String::as_str).collect();
    let settle = "\n".repeat(23);
    rows.push(&settle);
    let screen = format!("\x1b[H\x1b[2J{}", bottom(28).join("\r\n"));
    repaint_as(&remote, true, false, &rows, &screen).await;
    resize(90, 38).await;
    assert_eq!(shown().await, bottom(14));
}

#[tokio::test(start_paused = true)]
async fn a_session_that_ended_while_away_still_has_its_rows() {
    let h = Harness::new(config());
    let (id, remote) = h.open_ok();
    lock(&h.sessions.sessions)[&id]
        .control
        .views_gone
        .store(FIRST_VIEW, Ordering::Relaxed);
    repaint(&remote, true, &["one\r\n"], "last words").await;
    remote
        .events
        .send(TerminalEvent::Exited { code: Some(3) })
        .await
        .unwrap();
    flushed().await;
    // Also for a page that loads again: nobody is left to ask.
    for _ in 0..2 {
        let view = RecordingSink::default();
        let attached = h.sessions.attach_view(id, view.clone()).await.unwrap();
        assert_eq!(attached.end.unwrap().code, Some(3));
        let screens = lock(&view.screens);
        assert_eq!(screens[0].above.as_ref().unwrap().rows, held("one\r\n"));
    }
}
