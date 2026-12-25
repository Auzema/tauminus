// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use rustls::pki_types::pem::PemObject as _;
use tauminus_app::SessionConfig;
use tauminus_app::ports::{
    OutputSink, SinkClosed, TerminalEvent, TerminalInput, TerminalStream, Terminator,
};
use tauminus_domain::SessionMeta;
use tokio::{net::TcpListener, sync::mpsc, task::JoinHandle};
use tokio_rustls::rustls;

mod dense;
mod identities;
use identities::{CA, HOST, HOST_KEY, PHONE, PHONE_KEY, TABLET, TABLET_KEY};

fn cert(pem: &str) -> CertificateDer<'static> {
    CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()
}
fn key(pem: &str) -> PrivateKeyDer<'static> {
    PrivateKeyDer::from_pem_slice(pem.as_bytes()).unwrap()
}
fn roots() -> RootCertStore {
    let mut roots = RootCertStore::empty();
    roots.add(cert(CA)).unwrap();
    roots
}

struct Noop;
impl Terminator for Noop {
    fn terminate(&self) {}
}
struct Sink(mpsc::UnboundedSender<Vec<u8>>);
impl OutputSink for Sink {
    fn send_output(&self, _: u64, data: Vec<u8>) -> Result<(), SinkClosed> {
        self.0.send(data).map_err(|_| SinkClosed)
    }
    fn send_exit(&self, _: Option<u32>) {}
}

struct Running {
    id: SessionId,
    events: mpsc::Sender<TerminalEvent>,
    input: mpsc::Receiver<TerminalInput>,
    desktop: mpsc::UnboundedReceiver<Vec<u8>>,
}

fn session(sessions: &SessionManager) -> Running {
    let (events, events_rx) = mpsc::channel(8);
    let (input_tx, input) = mpsc::channel(8);
    let (sink, desktop) = mpsc::unbounded_channel();
    let id = sessions.attach(
        sessions.reserve().unwrap(),
        TerminalStream {
            events: events_rx,
            input: input_tx,
            terminator: Box::new(Noop),
        },
        Sink(sink),
        SessionMeta::local(),
    );
    Running {
        id,
        events,
        input,
        desktop,
    }
}

impl Running {
    async fn emit(&mut self, bytes: &[u8]) {
        self.events
            .send(TerminalEvent::Output(bytes.to_vec()))
            .await
            .unwrap();
        assert_eq!(self.desktop.recv().await.unwrap(), bytes);
    }
}

#[derive(Clone)]
struct Host {
    service: WatchHost,
    listener: Arc<TcpListener>,
}

impl Host {
    async fn peer(
        &self,
        name: &str,
        pem: &str,
        secret: &str,
        target: WatchTarget,
    ) -> (
        io::Result<(Vec<u8>, WatchOutput)>,
        JoinHandle<io::Result<()>>,
    ) {
        let listener = Arc::clone(&self.listener);
        let service = self.service.clone();
        let server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await?;
            service.serve(socket).await
        });
        let socket = TcpStream::connect(self.listener.local_addr().unwrap())
            .await
            .unwrap();
        let view = WatchOutput::connect(
            socket,
            ServerName::try_from(name.to_owned()).unwrap(),
            roots(),
            vec![cert(pem)],
            key(secret),
            target,
        )
        .await;
        (view, server)
    }
}

#[tokio::test]
async fn authenticated_endpoints_enforce_watch_grants_and_interrupt_idle_views() {
    timeout(Duration::from_secs(15), async {
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut target = session(&sessions);
        let mut other = session(&sessions);
        let host = Host {
            service: WatchHost::install(
                Arc::clone(&sessions),
                roots(),
                vec![cert(HOST)],
                key(HOST_KEY),
            )
            .unwrap(),
            listener: Arc::new(TcpListener::bind(("127.0.0.1", 0)).await.unwrap()),
        };
        target.emit(b"target history").await;
        other.emit(b"separate session").await;
        let allowed = host.service.allow(&cert(PHONE), target.id).unwrap();
        let (foreign_peer, rejected) = host.peer("localhost", TABLET, TABLET_KEY, allowed).await;
        assert!(foreign_peer.is_err());
        assert!(rejected.await.unwrap().is_err());
        let (foreign_session, rejected) = host
            .peer(
                "localhost",
                PHONE,
                PHONE_KEY,
                WatchTarget {
                    session: other.id,
                    ..allowed
                },
            )
            .await;
        assert!(foreign_session.is_err());
        assert!(rejected.await.unwrap().is_err());
        let (wrong_server, rejected) = host.peer("wrong.example", PHONE, PHONE_KEY, allowed).await;
        assert!(wrong_server.is_err());
        assert!(rejected.await.unwrap().is_err());

        let (phone, served) = host.peer("localhost", PHONE, PHONE_KEY, allowed).await;
        let (tail, mut phone) = phone.unwrap();
        assert_eq!(tail, b"target history");
        other.emit(b"never forwarded").await;
        target.emit(b"live target").await;
        assert_eq!(phone.next_chunk().await.unwrap(), b"live target");

        // Neither transport receives a byte from the runtime while this revocation runs.
        host.service.revoke(&cert(PHONE)).await;
        assert!(served.await.unwrap().is_err());
        assert!(phone.next_chunk().await.is_err());
        let (again, rejected) = host.peer("localhost", PHONE, PHONE_KEY, allowed).await;
        assert!(again.is_err());
        assert!(rejected.await.unwrap().is_err());

        let tablet_target = host.service.allow(&cert(TABLET), other.id).unwrap();
        let (tablet, served) = host
            .peer("localhost", TABLET, TABLET_KEY, tablet_target)
            .await;
        let (tail, mut tablet) = tablet.unwrap();
        assert_eq!(tail, b"separate sessionnever forwarded");
        tablet.0.write_all(&[1]).await.unwrap();
        tablet.0.flush().await.unwrap();
        assert_eq!(
            served.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(tablet.next_chunk().await.is_err());
        assert!(matches!(
            target.input.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(matches!(
            other.input.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn reconnect_requires_the_runtime_that_issued_the_watch_target() {
    timeout(Duration::from_secs(15), async {
        let make_host = |sessions: Arc<SessionManager>| {
            WatchHost::install(sessions, roots(), vec![cert(HOST)], key(HOST_KEY)).unwrap()
        };
        let listener = Arc::new(TcpListener::bind(("127.0.0.1", 0)).await.unwrap());
        let first = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut original = session(&first);
        let original_id = original.id;
        let host = Host {
            service: make_host(first),
            listener: Arc::clone(&listener),
        };
        let old = host.service.allow(&cert(PHONE), original_id).unwrap();
        original.emit(b"original process").await;
        let (view, worker) = host.peer("localhost", PHONE, PHONE_KEY, old).await;
        let (tail, viewer) = view.unwrap();
        assert_eq!(tail, b"original process");
        drop(viewer);
        let _ = worker.await.unwrap();
        drop(host);
        drop(original);

        // The replacement serves the same address and certificate and
        // explicitly grants the same device access. The old grant is made to
        // name its session, as if the session had kept its id.
        let replacement = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut live = session(&replacement);
        let host = Host {
            service: make_host(replacement),
            listener,
        };
        let fresh = host.service.allow(&cert(PHONE), live.id).unwrap();
        let old = WatchTarget {
            session: live.id,
            ..old
        };
        live.emit(b"replacement-only history").await;
        let (stale, worker) = host.peer("localhost", PHONE, PHONE_KEY, old).await;
        assert!(stale.is_err());
        assert_eq!(
            worker.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        let (view, worker) = host.peer("localhost", PHONE, PHONE_KEY, fresh).await;
        let (tail, mut viewer) = view.unwrap();
        assert_eq!(tail, b"replacement-only history");
        live.emit(b"new output").await;
        assert_eq!(viewer.next_chunk().await.unwrap(), b"new output");
        host.service.revoke(&cert(PHONE)).await;
        assert!(worker.await.unwrap().is_err());
        assert!(viewer.next_chunk().await.is_err());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn quiet_views_expire_individually_and_preserve_other_grants() {
    timeout(Duration::from_secs(15), async {
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut quiet = session(&sessions);
        let mut live = session(&sessions);
        let mut service =
            WatchHost::install(sessions, roots(), vec![cert(HOST)], key(HOST_KEY)).unwrap();
        service.idle_timeout = Duration::from_secs(1);
        let host = Host {
            service,
            listener: Arc::new(TcpListener::bind(("127.0.0.1", 0)).await.unwrap()),
        };
        let target = host.service.allow(&cert(PHONE), quiet.id).unwrap();
        let other = host.service.allow(&cert(TABLET), live.id).unwrap();
        let same_peer_active = host.service.allow(&cert(PHONE), live.id).unwrap();
        let (active, active_worker) = host
            .peer("localhost", PHONE, PHONE_KEY, same_peer_active)
            .await;
        let (_, mut active_phone) = active.unwrap();
        quiet.emit(b"quiet history").await;
        let mut quiet_views = Vec::new();
        for _ in 1..MAX_PEER_WATCHES {
            let (result, worker) = host.peer("localhost", PHONE, PHONE_KEY, target).await;
            let (tail, viewer) = result.unwrap();
            assert_eq!(tail, b"quiet history");
            quiet_views.push((viewer, worker));
        }
        let (over_limit, worker) = host.peer("localhost", PHONE, PHONE_KEY, target).await;
        assert!(over_limit.is_err());
        assert_eq!(
            worker.await.unwrap().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        let (result, tablet_worker) = host.peer("localhost", TABLET, TABLET_KEY, other).await;
        let (_, mut tablet) = result.unwrap();
        loop {
            live.emit(b"other view still open").await;
            assert_eq!(
                active_phone.next_chunk().await.unwrap(),
                b"other view still open"
            );
            assert_eq!(tablet.next_chunk().await.unwrap(), b"other view still open");
            if quiet_views.iter().all(|(_, worker)| worker.is_finished()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        for (mut viewer, worker) in quiet_views {
            assert_eq!(
                worker.await.unwrap().unwrap_err().kind(),
                io::ErrorKind::TimedOut
            );
            assert!(viewer.next_chunk().await.is_err());
        }
        let (result, fresh_worker) = host.peer("localhost", PHONE, PHONE_KEY, target).await;
        let (tail, mut reconnect) = result.unwrap();
        assert_eq!(tail, b"quiet history");
        quiet.emit(b"reconnected").await;
        assert_eq!(reconnect.next_chunk().await.unwrap(), b"reconnected");
        // Explicit device revocation closes the reconnected view only.
        host.service.revoke(&cert(PHONE)).await;
        assert!(fresh_worker.await.unwrap().is_err());
        assert!(reconnect.next_chunk().await.is_err());
        assert!(active_worker.await.unwrap().is_err());
        assert!(active_phone.next_chunk().await.is_err());
        let (revoked, worker) = host.peer("localhost", PHONE, PHONE_KEY, target).await;
        assert!(revoked.is_err());
        assert!(worker.await.unwrap().is_err());
        live.emit(b"other device after revocation").await;
        assert_eq!(
            tablet.next_chunk().await.unwrap(),
            b"other device after revocation"
        );
        drop(tablet);
        let _ = tablet_worker.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn tls_screen_reconnect_and_lag_restore_both_buffers_cursor_and_grid() {
    timeout(Duration::from_secs(30), exercise_screen_recovery())
        .await
        .unwrap();
}

#[expect(clippy::too_many_lines, reason = "one recovery scenario, step by step")]
async fn exercise_screen_recovery() {
    use tauminus_domain::TerminalSize;
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut target = session(&sessions);
    let service = WatchHost::install(sessions, roots(), vec![cert(HOST)], key(HOST_KEY)).unwrap();
    let target_id = service.allow(&cert(PHONE), target.id).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = service.clone();
    let serving = tokio::spawn(async move {
        for _ in 0..2 {
            let (socket, _) = listener.accept().await.unwrap();
            let _ = server.serve(socket).await;
        }
    });
    let connect = || async {
        WatchScreen::connect(
            TcpStream::connect(addr).await.unwrap(),
            ServerName::try_from("localhost").unwrap(),
            roots(),
            vec![cert(PHONE)],
            key(PHONE_KEY),
            target_id,
        )
        .await
        .unwrap()
    };
    let (_, original) = connect().await;
    drop(original);
    let wide = TerminalSize::new(120, 40).unwrap();
    let narrow = TerminalSize::new(80, 40).unwrap();
    target
        .events
        .send(TerminalEvent::Resized(wide))
        .await
        .unwrap();
    target.emit(b"PRIMARY\x1b[?1049h\x1b[HOLD-ALT").await;
    target.emit(&b"\x1b[2;1H.".repeat(5000)).await;
    target.emit(b"\x1b[3;110H").await;
    target
        .events
        .send(TerminalEvent::Resized(narrow))
        .await
        .unwrap();
    target
        .events
        .send(TerminalEvent::Resized(wide))
        .await
        .unwrap();
    target.emit(&[0xe2]).await;
    let (snapshot, mut view) = connect().await;
    assert_eq!(snapshot.size, wide);
    assert_eq!(snapshot.utf8_prefix, [0xe2]);
    let mut replay = avt::Terminal::new(120, 40).unwrap();
    replay.feed(snapshot.contents.as_str());
    assert_eq!(replay.active_screen_kind(), avt::ScreenKind::Alternate);
    assert_eq!(
        replay.screen().line(0).unwrap().text().trim_end(),
        "OLD-ALT"
    );
    assert_eq!(
        replay.primary_screen().line(0).unwrap().text().trim_end(),
        "PRIMARY"
    );
    assert_eq!(replay.cursor().position(), Some((79, 2)));
    target
        .events
        .send(TerminalEvent::Resized(narrow))
        .await
        .unwrap();
    target
        .events
        .send(TerminalEvent::Resized(wide))
        .await
        .unwrap();
    target.emit(&[0x82, 0xac]).await;
    for expected in [narrow, wide] {
        let WatchScreenFrame::Grid(size) = view.next_frame().await.unwrap() else {
            panic!("missing ordered resize")
        };
        assert_eq!(size, expected);
        replay.resize(usize::from(size.cols()), usize::from(size.rows()));
    }
    let WatchScreenFrame::Bytes(bytes) = view.next_frame().await.unwrap() else {
        panic!("missing scalar continuation")
    };
    let scalar = [snapshot.utf8_prefix, bytes].concat();
    assert_eq!(std::str::from_utf8(&scalar), Ok("\u{20ac}"));
    replay.feed("\u{20ac}");
    assert_eq!(replay.cursor().position(), Some((80, 2)));

    // A single inbound event publishes >64 live chunks before the pump can
    // yield to the watch task on this current-thread runtime.
    let mut flood = b"\x1b[2;1H.".repeat(RECENT_OUTPUT * 10);
    flood.extend_from_slice(b"\x1b[4;1HAFTER-LAG");
    target
        .events
        .send(TerminalEvent::Output(flood))
        .await
        .unwrap();
    let WatchScreenFrame::Snapshot(refreshed) = view.next_frame().await.unwrap() else {
        panic!("lag must replace the screen")
    };
    assert_eq!(refreshed.size, wide);
    let mut recovered = avt::Terminal::new(120, 40).unwrap();
    recovered.feed(refreshed.contents.as_str());
    assert_eq!(recovered.active_screen_kind(), avt::ScreenKind::Alternate);
    assert_eq!(
        recovered
            .primary_screen()
            .line(0)
            .unwrap()
            .text()
            .trim_end(),
        "PRIMARY"
    );
    assert_eq!(
        recovered.screen().line(0).unwrap().text().trim_end(),
        "OLD-ALT"
    );
    assert_eq!(
        recovered.screen().line(3).unwrap().text().trim_end(),
        "AFTER-LAG"
    );
    assert_eq!(recovered.cursor().position(), Some((9, 3)));
    target
        .events
        .send(TerminalEvent::Output(b"following".to_vec()))
        .await
        .unwrap();
    assert!(
        matches!(view.next_frame().await.unwrap(), WatchScreenFrame::Bytes(b) if b == b"following")
    );
    service.revoke(&cert(PHONE)).await;
    serving.await.unwrap();
    assert!(view.next_frame().await.is_err());
}

async fn screen_server(
    sessions: Arc<SessionManager>,
    session: SessionId,
    connections: usize,
) -> (WatchHost, WatchTarget, std::net::SocketAddr, JoinHandle<()>) {
    let host = WatchHost::install(sessions, roots(), vec![cert(HOST)], key(HOST_KEY)).unwrap();
    let grant = host.allow(&cert(PHONE), session).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = host.clone();
    let serving = tokio::spawn(async move {
        let mut peers = tokio::task::JoinSet::new();
        for _ in 0..connections {
            let (socket, _) = listener.accept().await.unwrap();
            let peer = server.clone();
            peers.spawn(async move {
                let _ = peer.serve(socket).await;
            });
        }
        while let Some(peer) = peers.join_next().await {
            peer.unwrap();
        }
    });
    (host, grant, addr, serving)
}

async fn connect_phone_screen(
    addr: std::net::SocketAddr,
    grant: WatchTarget,
) -> io::Result<(tauminus_app::ScreenSnapshot, WatchScreen)> {
    connect_screen_as(addr, grant, PHONE, PHONE_KEY).await
}

async fn connect_screen_as(
    addr: std::net::SocketAddr,
    grant: WatchTarget,
    certificate: &str,
    private_key: &str,
) -> io::Result<(tauminus_app::ScreenSnapshot, WatchScreen)> {
    WatchScreen::connect(
        TcpStream::connect(addr).await?,
        ServerName::try_from("localhost").unwrap(),
        roots(),
        vec![cert(certificate)],
        key(private_key),
        grant,
    )
    .await
}

#[tokio::test]
async fn tls_reverse_wrap_checkpoints_match_xterm_and_follow_the_original_session() {
    timeout(Duration::from_secs(30), async {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../ci/fixtures/terminal/reverse-wrap-checkpoints.json"
        )).unwrap();
        let stages = fixture["stages"].as_array().unwrap();
        let grid = tauminus_domain::TerminalSize::new(
            fixture["cols"].as_u64().unwrap().try_into().unwrap(),
            fixture["rows"].as_u64().unwrap().try_into().unwrap(),
        ).unwrap();
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut target = session(&sessions);
        let (host, grant, addr, serving) = screen_server(sessions, target.id, stages.len() + 2).await;
        let connect = || connect_phone_screen(addr, grant);
        let (_, mut view) = connect().await.unwrap();
        target.events.send(TerminalEvent::Resized(grid)).await.unwrap();
        assert!(matches!(view.next_frame().await.unwrap(), WatchScreenFrame::Grid(size) if size == grid));
        for (index, stage) in stages.iter().enumerate() {
            let bytes = stage["output"].as_str().unwrap().as_bytes();
            target.emit(bytes).await;
            assert!(matches!(view.next_frame().await.unwrap(), WatchScreenFrame::Bytes(actual) if actual == bytes));
            drop(view);
            if index == 0 {
                // Evict the input that created the wrapped lines from the recent byte ring.
                target.emit(&vec![b'\r'; RECENT_OUTPUT + 1]).await;
            }
            let (snapshot, returning) = connect().await.unwrap();
            assert_eq!(snapshot.size, grid);
            assert_eq!(snapshot.utf8_prefix, Vec::<u8>::new());
            assert_eq!(snapshot.contents, stage["checkpoint"].as_str().unwrap());
            view = returning;
        }
        target.emit(b"\x08+NEXT").await;
        assert!(matches!(view.next_frame().await.unwrap(), WatchScreenFrame::Bytes(bytes) if bytes == b"\x08+NEXT"));
        host.revoke(&cert(PHONE)).await;
        assert!(view.next_frame().await.is_err());
        assert!(connect().await.is_err());
        serving.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn tls_sparse_resize_rejoins_after_the_original_bytes_have_left_history() {
    use tauminus_domain::TerminalSize;
    timeout(Duration::from_secs(30), async {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../ci/fixtures/terminal/sparse-resize-checkpoint.json"
        )).unwrap();
        let grid = TerminalSize::new(400, 300).unwrap();
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let mut target = session(&sessions);
        let (host, grant, addr, serving) = screen_server(sessions, target.id, 3).await;
        let connect = || connect_phone_screen(addr, grant);
        let (_, original) = connect().await.unwrap();
        drop(original);
        target.emit(fixture["before"].as_str().unwrap().as_bytes()).await;
        for _ in 0..5 {
            target.emit(&[b'\r'; RECENT_OUTPUT]).await;
        }
        target.emit(fixture["beforeResize"].as_str().unwrap().as_bytes()).await;
        target.events.send(TerminalEvent::Resized(grid)).await.unwrap();
        target.emit(fixture["afterResize"].as_str().unwrap().as_bytes()).await;
        let (snapshot, mut returning) = connect().await.unwrap();
        assert_eq!(snapshot.size, grid);
        assert_eq!(snapshot.contents, fixture["checkpoint"].as_str().unwrap());
        assert_eq!(snapshot.utf8_prefix, Vec::<u8>::new());
        let next = fixture["next"].as_str().unwrap().as_bytes();
        target.emit(next).await;
        assert!(matches!(returning.next_frame().await.unwrap(), WatchScreenFrame::Bytes(bytes) if bytes == next));
        host.revoke(&cert(PHONE)).await;
        assert!(returning.next_frame().await.is_err());
        assert!(connect().await.is_err());
        serving.await.unwrap();
    }).await.unwrap();
}

#[tokio::test]
async fn tls_large_editors_rejoin_the_original_target_and_observe_revocation() {
    let cases: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../../ci/fixtures/terminal/large-editor-checkpoints.json"
    ))
    .unwrap();
    for case in cases {
        timeout(Duration::from_secs(30), async {
            let grid = tauminus_domain::TerminalSize::new(
                u16::try_from(case["cols"].as_u64().unwrap()).unwrap(),
                u16::try_from(case["rows"].as_u64().unwrap()).unwrap(),
            )
            .unwrap();
            let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
            let mut target = session(&sessions);
            let (host, grant, addr, serving) = screen_server(sessions, target.id, 3).await;
            let connect = || connect_phone_screen(addr, grant);
            let (_, original) = connect().await.unwrap();
            drop(original);
            target.emit(case["before"].as_str().unwrap().as_bytes()).await;
            for _ in 0..5 {
                target.emit(&[b'\r'; RECENT_OUTPUT]).await;
            }
            target.events.send(TerminalEvent::Resized(grid)).await.unwrap();
            target.emit(case["editor"].as_str().unwrap().as_bytes()).await;
            let (snapshot, mut returning) = connect().await.unwrap();
            assert_eq!(snapshot.size, grid);
            assert_eq!(snapshot.contents, case["checkpoint"].as_str().unwrap());
            assert_eq!(snapshot.utf8_prefix, Vec::<u8>::new());
            for field in ["next", "leave"] {
                let bytes = case[field].as_str().unwrap().as_bytes();
                target.emit(bytes).await;
                assert!(matches!(returning.next_frame().await.unwrap(), WatchScreenFrame::Bytes(actual) if actual == bytes));
            }
            host.revoke(&cert(PHONE)).await;
            assert!(returning.next_frame().await.is_err());
            assert!(connect().await.is_err());
            serving.await.unwrap();
        }).await.unwrap();
    }
}

#[tokio::test]
async fn blocked_screen_write_cannot_resume_with_a_replaced_grant() {
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    let rights = Arc::new(Rights::default());
    let session = SessionId::new(42);
    let grant = Arc::new(watch::channel(false).0);
    rights
        .lock()
        .peers
        .entry(b"peer".to_vec())
        .or_default()
        .insert(session, grant.clone());
    let binding = rights.bind(b"peer", session).unwrap();
    let (output, mut receiver) = tokio::io::duplex(1);
    let mut output = GrantedWriter {
        output,
        rights: &rights,
        connection: binding.id,
        session,
    };
    output.write_all(b"A").await.unwrap();
    {
        let mut pending = std::pin::pin!(output.write_all(b"B"));
        poll_fn(|cx| {
            assert!(pending.as_mut().poll(cx).is_pending());
            Poll::Ready(())
        })
        .await;
        {
            let mut registry = rights.lock();
            grant.send_replace(true);
            registry
                .peers
                .get_mut(b"peer".as_slice())
                .unwrap()
                .insert(session, Arc::new(watch::channel(false).0));
        }
        assert_eq!(receiver.read_u8().await.unwrap(), b'A');
        assert_eq!(
            pending.await.unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
    }
    drop(output);
    assert!(receiver.read_u8().await.is_err());
}

#[tokio::test]
async fn screen_subscription_rechecks_the_grant_before_releasing_history_and_frames() {
    use tauminus_app::DeviceSessionError;

    #[derive(Debug)]
    struct Checks(Mutex<usize>);
    impl DeviceAuthorizer for Checks {
        fn with_access(&self, _: u64, _: SessionId, visit: &mut dyn FnMut(DeviceAccess)) {
            let mut left = self.0.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                visit(DeviceAccess::Watch);
            }
        }
    }

    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let access = Arc::new(Checks(Mutex::new(0)));
    sessions.set_device_authorizer(access.clone()).unwrap();
    let mut target = session(&sessions);
    target.emit(b"first history").await;
    for checks in [0, 1] {
        *access.0.lock().unwrap() = checks;
        assert!(matches!(
            sessions.attach_device_screen(1, target.id),
            Err(DeviceSessionError::NotAuthorized)
        ));
    }
    *access.0.lock().unwrap() = 2;
    let (snapshot, mut view) = sessions.attach_device_screen(1, target.id).unwrap();
    let mut restored = avt::Terminal::new(
        usize::from(snapshot.size.cols()),
        usize::from(snapshot.size.rows()),
    )
    .unwrap();
    restored.feed(snapshot.contents.as_str());
    assert_eq!(
        restored.screen().line(0).unwrap().text().trim_end(),
        "first history"
    );
    *access.0.lock().unwrap() = 1;
    assert!(matches!(
        view.recover(),
        Err(DeviceSessionError::NotAuthorized)
    ));
    target.emit(b"live history").await;
    *access.0.lock().unwrap() = 1;
    assert!(matches!(
        view.next_frame().await,
        Err(DeviceSessionError::NotAuthorized)
    ));
}

#[tokio::test]
async fn lagged_and_new_screen_viewers_recover_distinct_wide_glyphs() {
    timeout(Duration::from_secs(60), exercise_wide_reconnect())
        .await
        .unwrap();
}

async fn exercise_wide_reconnect() {
    use tauminus_domain::TerminalSize;
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut target = session(&sessions);
    let (host, grant, addr, serving) = screen_server(sessions, target.id, 3).await;
    let (_, mut original) = connect_phone_screen(addr, grant).await.unwrap();
    target.desktop.close();
    let grid = TerminalSize::new(2000, 2000).unwrap();
    target
        .events
        .send(TerminalEvent::Resized(grid))
        .await
        .unwrap();
    assert!(
        matches!(original.next_frame().await.unwrap(), WatchScreenFrame::Grid(size) if size == grid)
    );

    let count = RECENT_OUTPUT * 35;
    let glyphs: String = (0x4e00..0x5000)
        .filter_map(char::from_u32)
        .cycle()
        .take(count)
        .collect();
    target
        .events
        .send(TerminalEvent::Output(glyphs.into_bytes()))
        .await
        .unwrap();
    // The pump publishes this output in one turn. A lagging reader and a new
    // peer must receive the same paint before either starts following bytes.
    let WatchScreenFrame::Snapshot(lagged) = original.next_frame().await.unwrap() else {
        panic!("expected the replacement screen");
    };
    let (fresh, mut returning) = connect_phone_screen(addr, grant).await.unwrap();
    assert_eq!(fresh.size, grid);
    assert_eq!(lagged.size, grid);
    assert_eq!(lagged.contents, fresh.contents);
    let mut replay = avt::Terminal::packed_screen_model(2000, 2000, 8 * 1024 * 1024).unwrap();
    replay.feed(fresh.contents.as_str());
    let col = count % 1000 * 2;
    let row = count / 1000;
    assert_eq!(replay.cursor().position(), Some((col, row)));
    let next = "\u{301}Z";
    target
        .events
        .send(TerminalEvent::Output(next.as_bytes().to_vec()))
        .await
        .unwrap();
    for reader in [&mut original, &mut returning] {
        assert!(
            matches!(reader.next_frame().await.unwrap(), WatchScreenFrame::Bytes(bytes) if bytes == next.as_bytes())
        );
    }
    replay.feed(next);
    assert_eq!(replay.cursor().position(), Some((col + 1, row)));
    assert_eq!(replay.screen().line(row).unwrap().cell_at(col).char(), 'Z');
    host.revoke(&cert(PHONE)).await;
    assert!(original.next_frame().await.is_err());
    assert!(returning.next_frame().await.is_err());
    assert!(connect_phone_screen(addr, grant).await.is_err());
    serving.await.unwrap();
}

#[tokio::test]
async fn tls_unavailable_checkpoint_reports_status_only_to_the_granted_screen() {
    timeout(Duration::from_secs(30), exercise_unavailable_screen())
        .await
        .unwrap();
}

async fn exercise_unavailable_screen() {
    use tauminus_domain::TerminalSize;
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let target = session(&sessions);
    let service = WatchHost::install(sessions, roots(), vec![cert(HOST)], key(HOST_KEY)).unwrap();
    let allowed = service.allow(&cert(PHONE), target.id).unwrap();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let host = service.clone();
    let served = tokio::spawn(async move {
        let mut errors = Vec::new();
        for _ in 0..3 {
            let (socket, _) = listener.accept().await.unwrap();
            errors.push(host.serve(socket).await.unwrap_err().kind());
        }
        errors
    });
    let connect = || async {
        WatchScreen::connect(
            TcpStream::connect(addr).await.unwrap(),
            ServerName::try_from("localhost").unwrap(),
            roots(),
            vec![cert(PHONE)],
            key(PHONE_KEY),
            allowed,
        )
        .await
    };
    let (_, mut screen) = connect().await.unwrap();
    target
        .events
        .send(TerminalEvent::Resized(
            TerminalSize::new(2000, 2000).unwrap(),
        ))
        .await
        .unwrap();
    // This input exceeds the documented combining-mark limit. The following
    // frames make the connected reader request a replacement checkpoint.
    let mut output = format!("x{}!", "\u{301}".repeat(avt::MAX_COMBINING_MARKS + 1)).into_bytes();
    output.resize(RECENT_OUTPUT * 66, b'\r');
    target
        .events
        .send(TerminalEvent::Output(output))
        .await
        .unwrap();
    // Grid and following chunks were published in one pump turn. The screen
    // reader resumes after lag, when recovery can no longer make a checkpoint.
    let lost = screen.next_frame().await.unwrap_err();
    assert_eq!(lost.kind(), io::ErrorKind::Unsupported);
    assert!(lost.get_ref().unwrap().is::<CheckpointUnavailable>());
    let initial = connect().await.unwrap_err();
    assert!(initial.get_ref().unwrap().is::<CheckpointUnavailable>());
    service.revoke(&cert(PHONE)).await;
    let revoked = connect().await.unwrap_err();
    assert_ne!(revoked.kind(), io::ErrorKind::Unsupported);
    assert_eq!(
        served.await.unwrap(),
        [
            io::ErrorKind::Unsupported,
            io::ErrorKind::Unsupported,
            io::ErrorKind::PermissionDenied
        ]
    );
}

#[tokio::test]
async fn lagged_and_new_screen_viewers_recover_a_cell_with_nine_combining_marks() {
    timeout(Duration::from_secs(30), exercise_combining_reconnect())
        .await
        .unwrap();
}

async fn exercise_combining_reconnect() {
    use tauminus_domain::TerminalSize;
    let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
    let mut target = session(&sessions);
    let (host, grant, addr, serving) = screen_server(sessions, target.id, 3).await;
    let (_, mut original) = connect_phone_screen(addr, grant).await.unwrap();
    // The watcher keeps the session alive without a desktop acknowledging output.
    target.desktop.close();
    let grid = TerminalSize::new(100, 30).unwrap();
    target
        .events
        .send(TerminalEvent::Resized(grid))
        .await
        .unwrap();
    assert!(
        matches!(original.next_frame().await.unwrap(), WatchScreenFrame::Grid(size) if size == grid)
    );

    // Nine distinct marks overflow the eight a cell stores inline.
    let cluster: String = std::iter::once('x')
        .chain((0x300..0x309).filter_map(char::from_u32))
        .collect();
    assert_eq!(cluster.chars().count(), 10);
    let mut output = format!("{cluster}!").into_bytes();
    // Carriage returns leave the screen as it is and make the reader lag.
    output.resize(RECENT_OUTPUT * 66, b'\r');
    output.extend_from_slice(b"\x1b[1;3H");
    target
        .events
        .send(TerminalEvent::Output(output))
        .await
        .unwrap();
    let WatchScreenFrame::Snapshot(lagged) = original.next_frame().await.unwrap() else {
        panic!("expected the replacement screen");
    };
    let (fresh, mut returning) = connect_phone_screen(addr, grant).await.unwrap();
    assert_eq!(lagged.size, grid);
    assert_eq!(fresh.size, grid);
    assert_eq!(lagged.contents, fresh.contents);

    let mut replays = [&lagged, &fresh].map(|snapshot| {
        let mut replay = avt::Terminal::new(100, 30).unwrap();
        replay.feed(snapshot.contents.as_str());
        replay
    });
    for replay in &replays {
        let line = replay.screen().line(0).unwrap();
        assert_eq!(line.cell_at(0).chars().collect::<String>(), cluster);
        assert_eq!(line.cell_at(1).char(), '!');
        assert_eq!(replay.cursor().position(), Some((2, 0)));
    }

    let next = "Z";
    target
        .events
        .send(TerminalEvent::Output(next.as_bytes().to_vec()))
        .await
        .unwrap();
    for reader in [&mut original, &mut returning] {
        assert!(
            matches!(reader.next_frame().await.unwrap(), WatchScreenFrame::Bytes(bytes) if bytes == next.as_bytes())
        );
    }
    for replay in &mut replays {
        replay.feed(next);
        assert_eq!(replay.cursor().position(), Some((3, 0)));
        let line = replay.screen().line(0).unwrap();
        assert!(line.text().starts_with(&format!("{cluster}!Z")));
    }
    host.revoke(&cert(PHONE)).await;
    assert!(original.next_frame().await.is_err());
    assert!(returning.next_frame().await.is_err());
    assert!(connect_phone_screen(addr, grant).await.is_err());
    serving.await.unwrap();
}

#[tokio::test]
async fn ended_sessions_leave_no_watch_grants_behind() {
    timeout(Duration::from_secs(15), async {
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let host = WatchHost::install(
            Arc::clone(&sessions),
            roots(),
            vec![cert(HOST)],
            key(HOST_KEY),
        )
        .unwrap();
        let grants = || {
            host.rights
                .lock()
                .peers
                .values()
                .map(HashMap::len)
                .sum::<usize>()
        };
        let kept = session(&sessions);
        host.allow(&cert(TABLET), kept.id).unwrap();
        for _ in 0..50 {
            let shared = session(&sessions);
            let id = shared.id;
            host.allow(&cert(PHONE), id).unwrap();
            assert_eq!(grants(), 2);
            // Closing the stream ends the session and its pump.
            drop(shared);
            while grants() != 1 {
                tokio::task::yield_now().await;
            }
            assert!(sessions.meta(id).is_err());
            // An ended session cannot be granted again.
            assert!(host.allow(&cert(PHONE), id).is_err());
            assert_eq!(grants(), 1);
        }
        assert!(!host.rights.lock().peers.contains_key(cert(PHONE).as_ref()));
        // The live session keeps its grant.
        let target = host.allow(&cert(TABLET), kept.id).unwrap();
        assert_eq!(target.session, kept.id);
        assert_eq!(grants(), 1);
    })
    .await
    .unwrap();
}
