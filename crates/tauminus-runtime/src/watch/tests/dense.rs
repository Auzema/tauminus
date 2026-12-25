// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use tauminus_domain::TerminalSize;

#[tokio::test]
async fn dense_screen_rejoins_after_both_views_leave_and_checks_the_grant_on_return() {
    let output = "ab".repeat(125_000);
    timeout(
        Duration::from_secs(60),
        exercise_dense_screen(&output, 2000),
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn distinct_wide_glyphs_reach_both_returning_devices_under_their_own_grants() {
    let text: String = (0x4e00..0x5000)
        .filter_map(char::from_u32)
        .cycle()
        .take(125_000)
        .collect();
    timeout(Duration::from_secs(60), exercise_dense_screen(&text, 1000))
        .await
        .unwrap();
}

async fn exercise_dense_screen(output: &str, glyphs_per_row: usize) {
    let sessions = Arc::new(SessionManager::new(SessionConfig {
        flush_bytes: RECENT_OUTPUT,
        ..SessionConfig::default()
    }));
    let mut target = session(&sessions);
    let (host, grant, addr, serving) = screen_server(sessions.clone(), target.id, 5).await;
    let (_, mut initial) = connect_phone_screen(addr, grant).await.unwrap();
    // The original watcher keeps the session alive when its desktop closes.
    target.desktop.close();
    target
        .events
        .send(TerminalEvent::Output(vec![b'\r'; RECENT_OUTPUT]))
        .await
        .unwrap();
    assert!(
        matches!(initial.next_frame().await.unwrap(), WatchScreenFrame::Bytes(bytes) if bytes.len() == RECENT_OUTPUT)
    );
    host.revoke(&cert(PHONE)).await;
    assert!(initial.next_frame().await.is_err());
    assert!(connect_phone_screen(addr, grant).await.is_err());

    // Both viewers are gone while the original PTY produces its dense screen.
    let grid = TerminalSize::new(2000, 2000).unwrap();
    target
        .events
        .send(TerminalEvent::Resized(grid))
        .await
        .unwrap();
    target
        .events
        .send(TerminalEvent::Output(output.as_bytes().to_vec()))
        .await
        .unwrap();
    while sessions.received(target.id).unwrap() < (RECENT_OUTPUT + output.len()) as u64 {
        tokio::task::yield_now().await;
    }
    let renewed = host.allow(&cert(PHONE), target.id).unwrap();
    let (snapshot, mut returning) = connect_phone_screen(addr, renewed).await.unwrap();
    let tablet = host.allow(&cert(TABLET), target.id).unwrap();
    let (second, mut tablet_view) = connect_screen_as(addr, tablet, TABLET, TABLET_KEY)
        .await
        .unwrap();
    assert_eq!(second.contents, snapshot.contents);
    assert_eq!(snapshot.size, grid);
    assert_eq!(snapshot.utf8_prefix.as_slice(), b"");
    let mut replay = avt::Terminal::packed_screen_model(2000, 2000, 8 * 1024 * 1024).unwrap();
    replay.feed(snapshot.contents.as_str());
    assert_eq!(replay.cursor().position(), Some((2000, 124)));
    let last_row: String = output.chars().skip(124 * glyphs_per_row).collect();
    assert_eq!(replay.screen().line(124).unwrap().text(), last_row);
    let following = "\u{0301}Z";
    target
        .events
        .send(TerminalEvent::Output(following.as_bytes().to_vec()))
        .await
        .unwrap();
    let WatchScreenFrame::Bytes(bytes) = returning.next_frame().await.unwrap() else {
        panic!("expected the following PTY bytes");
    };
    assert_eq!(bytes, following.as_bytes());
    assert!(
        matches!(tablet_view.next_frame().await.unwrap(), WatchScreenFrame::Bytes(bytes) if bytes == following.as_bytes())
    );
    replay.feed(std::str::from_utf8(&bytes).unwrap());
    assert_eq!(replay.cursor().position(), Some((1, 125)));
    assert_eq!(replay.screen().line(125).unwrap()[0].char(), 'Z');
    host.revoke(&cert(PHONE)).await;
    assert!(returning.next_frame().await.is_err());
    assert!(connect_phone_screen(addr, renewed).await.is_err());
    target
        .events
        .send(TerminalEvent::Output(b"+".to_vec()))
        .await
        .unwrap();
    assert!(
        matches!(tablet_view.next_frame().await.unwrap(), WatchScreenFrame::Bytes(bytes) if bytes == b"+")
    );
    host.revoke(&cert(TABLET)).await;
    assert!(tablet_view.next_frame().await.is_err());
    serving.await.unwrap();

    drop(target);
    drop(host);
    drop(sessions);

    // A restarted host can keep both the certificate and a session's id. Only
    // a grant issued by its new runtime can reveal the replacement screen.
    let replacement = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut fresh = session(&replacement);
    fresh.emit(b"replacement\r").await;
    let (host, fresh_grant, addr, serving) = screen_server(replacement, fresh.id, 2).await;
    let renewed = WatchTarget {
        session: fresh.id,
        ..renewed
    };
    assert!(connect_phone_screen(addr, renewed).await.is_err());
    let (snapshot, mut viewer) = connect_phone_screen(addr, fresh_grant).await.unwrap();
    assert!(snapshot.contents.contains("replacement"));
    host.revoke(&cert(PHONE)).await;
    assert!(viewer.next_frame().await.is_err());
    serving.await.unwrap();
}
