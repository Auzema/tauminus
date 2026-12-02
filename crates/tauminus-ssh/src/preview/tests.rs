// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The preview listener against a counting server on loopback: what a
//! refused request does to the host's connection count, and what a request
//! that passes gets back.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use tauminus_domain::{RefusalClass, reply_for};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::*;

/// What the fixture host does with a connection.
#[derive(Clone, Copy)]
enum Mode {
    /// Answers every request head with a fixed 200 response.
    Http,
    /// Answers a WebSocket upgrade with 101 and then echoes bytes.
    WebSocket,
    /// Answers with the first bytes of a TLS alert, as a TLS-only server
    /// does to a plain request.
    Tls,
    /// Reads and never answers or closes.
    Quiet,
}

struct Host {
    port: u16,
    connections: Arc<AtomicUsize>,
    /// Bytes of requests the host received.
    received: Arc<Mutex<Vec<u8>>>,
}

const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello";

async fn host(mode: Mode) -> Host {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connections = Arc::new(AtomicUsize::new(0));
    let received = Arc::new(Mutex::new(Vec::new()));
    let (count, seen) = (Arc::clone(&connections), Arc::clone(&received));
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            count.fetch_add(1, Ordering::SeqCst);
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let mut buffer = [0u8; 4096];
                let mut upgraded = false;
                loop {
                    let Ok(n) = socket.read(&mut buffer).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    seen.lock().unwrap().extend_from_slice(&buffer[..n]);
                    let reply: &[u8] = match mode {
                        Mode::Tls => b"\x15\x03\x01\x00\x02\x02\x28",
                        Mode::Quiet => continue,
                        Mode::WebSocket if !upgraded => {
                            upgraded = true;
                            b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n"
                        }
                        Mode::WebSocket => &buffer[..n],
                        Mode::Http => OK,
                    };
                    if socket.write_all(reply).await.is_err() {
                        return;
                    }
                }
            });
        }
    });
    Host {
        port,
        connections,
        received,
    }
}

struct Preview {
    listener: PreviewListener,
    /// Keeps the connection "open" for the listener.
    closed: watch::Sender<bool>,
}

fn preview_of(upstream: Arc<dyn Upstream>, read_only: bool) -> Preview {
    let (closed, closed_rx) = watch::channel(false);
    let ledger = Arc::new(Ledger::new(crate::pipe::BUDGET, crate::pipe::STALL));
    let listener = start(upstream, ledger, closed_rx, read_only).unwrap();
    Preview { listener, closed }
}

fn preview(host: &Host, read_only: bool) -> Preview {
    preview_of(
        Arc::new(TcpUpstream {
            host: "127.0.0.1".into(),
            port: host.port,
        }),
        read_only,
    )
}

impl Preview {
    async fn connect(&self) -> TcpStream {
        TcpStream::connect((Ipv4Addr::LOCALHOST, self.listener.port()))
            .await
            .unwrap()
    }

    fn own(&self) -> String {
        format!("127.0.0.1:{}", self.listener.port())
    }

    fn get(&self, path: &str) -> Vec<u8> {
        format!("GET {path} HTTP/1.1\r\nHost: {}\r\n\r\n", self.own()).into_bytes()
    }

    /// Everything until the connection ends, within 5 s.
    async fn read_all(socket: &mut TcpStream) -> Vec<u8> {
        let mut out = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), socket.read_to_end(&mut out))
            .await
            .expect("the connection ends")
            .ok();
        out
    }
}

/// Lets a spawned task run to the point a counter can be trusted.
async fn settle() {
    tokio::time::sleep(Duration::from_millis(150)).await;
}

#[tokio::test]
async fn a_request_for_another_host_is_421_and_never_reaches_the_host() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let mut socket = preview.connect().await;
    socket
        .write_all(b"GET / HTTP/1.1\r\nHost: internal.example\r\n\r\n")
        .await
        .unwrap();
    let reply = Preview::read_all(&mut socket).await;
    assert_eq!(reply, reply_for(421));
    settle().await;
    assert_eq!(host.connections.load(Ordering::SeqCst), 0, "no connection");
    assert!(host.received.lock().unwrap().is_empty(), "no byte");
    let status = preview.listener.status();
    assert_eq!(status.refused(RefusalClass::Host), 1);
    assert_eq!(status.last_host.as_deref(), Some("internal.example"));
}

#[tokio::test]
async fn a_head_above_16_kib_is_refused_and_one_of_exactly_16_kib_passes() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let head = |total: usize| {
        let mut head = format!("GET / HTTP/1.1\r\nHost: {}\r\nX: ", preview.own()).into_bytes();
        head.resize(total - 4, b'a');
        head.extend_from_slice(b"\r\n\r\n");
        head
    };

    let mut over = preview.connect().await;
    over.write_all(&head(16_385)).await.ok();
    assert_eq!(Preview::read_all(&mut over).await, reply_for(431));
    settle().await;
    assert_eq!(host.connections.load(Ordering::SeqCst), 0);
    assert_eq!(preview.listener.status().refused(RefusalClass::TooLarge), 1);

    let mut at_limit = preview.connect().await;
    at_limit.write_all(&head(16_384)).await.unwrap();
    let mut reply = vec![0; OK.len()];
    at_limit.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply, OK);
    assert_eq!(host.received.lock().unwrap().len(), 16_384);
}

#[tokio::test]
async fn a_request_that_names_the_preview_reaches_the_host_unchanged_and_is_answered() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let mut socket = preview.connect().await;
    let request = preview.get("/index.html?x=1");
    for _ in 0..3 {
        socket.write_all(&request).await.unwrap();
        let mut reply = vec![0; OK.len()];
        socket.read_exact(&mut reply).await.unwrap();
        assert_eq!(reply, OK);
    }
    // One kept-alive connection: one connection to the host, three heads,
    // and the Host header it received is the preview's, not rewritten.
    assert_eq!(host.connections.load(Ordering::SeqCst), 1);
    assert_eq!(*host.received.lock().unwrap(), request.repeat(3));
    assert_eq!(preview.listener.status().open, 1);
    drop(socket);
    settle().await;
    assert_eq!(preview.listener.status().open, 0);
}

#[tokio::test]
async fn a_second_pipelined_request_with_a_bad_host_closes_with_no_reply() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let mut socket = preview.connect().await;
    let mut both = preview.get("/a");
    both.extend_from_slice(b"GET /b HTTP/1.1\r\nHost: internal.example\r\n\r\n");
    socket.write_all(&both).await.unwrap();
    let reply = Preview::read_all(&mut socket).await;
    assert_eq!(reply, OK, "the first answer only, no 421 inserted");
    assert_eq!(*host.received.lock().unwrap(), preview.get("/a"));
}

#[tokio::test]
async fn bytes_that_are_not_http_close_the_connection_without_a_reply() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    for bytes in [
        &b"\x16\x03\x01\x00\xa5\x01\x00\x00\xa1\x03\x03\x00"[..],
        b"\x05\x01\x00",
    ] {
        let mut socket = preview.connect().await;
        socket.write_all(bytes).await.unwrap();
        assert_eq!(Preview::read_all(&mut socket).await, b"");
    }
    settle().await;
    assert_eq!(host.connections.load(Ordering::SeqCst), 0);
    assert_eq!(preview.listener.status().refused(RefusalClass::NotHttp), 2);
}

#[tokio::test]
async fn a_websocket_relays_frames_both_ways_and_nothing_may_follow_the_upgrade_head() {
    let host = host(Mode::WebSocket).await;
    let preview = preview(&host, false);
    let upgrade = |extra: &str| {
        format!(
            "GET /ws HTTP/1.1\r\nHost: {}\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n{extra}\r\n",
            preview.own()
        )
        .into_bytes()
    };

    let mut socket = preview.connect().await;
    socket.write_all(&upgrade("")).await.unwrap();
    let mut head = vec![0; 56];
    socket.read_exact(&mut head).await.unwrap();
    assert!(head.starts_with(b"HTTP/1.1 101"));
    socket.write_all(b"\x81\x05hello").await.unwrap();
    let mut echoed = [0u8; 7];
    socket.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"\x81\x05hello");
    socket.write_all(b"\x81\x03abc").await.unwrap();
    let mut echoed = [0u8; 5];
    socket.read_exact(&mut echoed).await.unwrap();
    assert_eq!(&echoed, b"\x81\x03abc");

    // A request pipelined behind the upgrade head closes the connection.
    let mut pipelined = upgrade("");
    pipelined.extend(preview.get("/second"));
    let mut socket = preview.connect().await;
    socket.write_all(&pipelined).await.unwrap();
    // The host finishes its answer to the upgrade head and the connection
    // ends: no frame and no second request passes.
    let answer = Preview::read_all(&mut socket).await;
    assert!(answer.starts_with(b"HTTP/1.1 101"), "{answer:?}");
    assert!(
        !host
            .received
            .lock()
            .unwrap()
            .windows(7)
            .any(|w| w == b"/second"),
        "the second request never reached the host"
    );
}

#[tokio::test]
async fn a_prod_host_without_writes_passes_reads_and_refuses_writes_and_sockets() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, true);

    let mut reader = preview.connect().await;
    reader.write_all(&preview.get("/")).await.unwrap();
    let mut reply = vec![0; OK.len()];
    reader.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply, OK);
    assert_eq!(host.connections.load(Ordering::SeqCst), 1);

    for request in [
        format!(
            "POST /x HTTP/1.1\r\nHost: {}\r\nContent-Length: 1\r\n\r\nx",
            preview.own()
        ),
        format!(
            "GET /ws HTTP/1.1\r\nHost: {}\r\nUpgrade: websocket\r\n\r\n",
            preview.own()
        ),
    ] {
        let mut socket = preview.connect().await;
        socket.write_all(request.as_bytes()).await.unwrap();
        assert_eq!(Preview::read_all(&mut socket).await, reply_for(405));
    }
    settle().await;
    assert_eq!(host.connections.load(Ordering::SeqCst), 1, "only the read");
    assert_eq!(preview.listener.status().refused(RefusalClass::ReadOnly), 2);
}

#[tokio::test]
async fn a_tls_answer_to_a_plain_request_is_dropped_and_named() {
    let host = host(Mode::Tls).await;
    let preview = preview(&host, false);
    let mut socket = preview.connect().await;
    socket.write_all(&preview.get("/")).await.unwrap();
    assert_eq!(
        Preview::read_all(&mut socket).await,
        b"",
        "the alert is not relayed"
    );
    settle().await;
    assert_eq!(
        preview.listener.status().failure,
        Some(PreviewFailure::TlsError)
    );
}

#[tokio::test]
async fn a_refused_connection_to_the_service_reads_as_not_responding() {
    // A port nothing listens on.
    let port = {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let preview = preview_of(
        Arc::new(TcpUpstream {
            host: "127.0.0.1".into(),
            port,
        }),
        false,
    );
    let mut socket = preview.connect().await;
    socket.write_all(&preview.get("/")).await.unwrap();
    assert_eq!(Preview::read_all(&mut socket).await, b"");
    settle().await;
    assert!(
        matches!(
            preview.listener.status().failure,
            Some(PreviewFailure::ServiceNotResponding(_))
        ),
        "{:?}",
        preview.listener.status().failure
    );
}

#[tokio::test]
async fn a_name_that_does_not_resolve_reads_as_a_dns_error() {
    // `.invalid` never resolves (RFC 6761).
    let preview = preview_of(
        Arc::new(TcpUpstream {
            host: "no-such-host.invalid".into(),
            port: 80,
        }),
        false,
    );
    let mut socket = preview.connect().await;
    socket.write_all(&preview.get("/")).await.unwrap();
    assert_eq!(Preview::read_all(&mut socket).await, b"");
    settle().await;
    assert_eq!(
        preview.listener.status().failure,
        Some(PreviewFailure::DnsError)
    );
}

#[tokio::test]
async fn a_dropped_connection_reads_as_tunnel_not_running_and_closes_the_listener() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let port = preview.listener.port();
    preview.closed.send(true).unwrap();
    settle().await;
    assert_eq!(
        preview.listener.status().failure,
        Some(PreviewFailure::TunnelNotRunning)
    );
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn closing_the_listener_frees_its_port_and_ends_its_connections() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let port = preview.listener.port();
    let mut socket = preview.connect().await;
    socket.write_all(&preview.get("/")).await.unwrap();
    let mut reply = vec![0; OK.len()];
    socket.read_exact(&mut reply).await.unwrap();
    preview.listener.stop(Duration::from_secs(2)).await;
    assert_eq!(
        Preview::read_all(&mut socket).await,
        b"",
        "the connection ended"
    );
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
    );
    // The service itself is untouched by the close.
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, host.port))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn the_65th_connection_is_closed_at_once() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let mut held = Vec::new();
    for _ in 0..MAX_OPEN {
        held.push(preview.connect().await);
    }
    settle().await;
    assert_eq!(preview.listener.status().open, MAX_OPEN);
    let mut extra = preview.connect().await;
    assert_eq!(Preview::read_all(&mut extra).await, b"");
}

#[tokio::test]
async fn a_preview_listens_on_loopback_only_and_on_one_address() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let socket = preview.connect().await;
    assert_eq!(
        socket.peer_addr().unwrap().ip(),
        std::net::IpAddr::V4(Ipv4Addr::LOCALHOST)
    );
    if let Ok(six) = TcpStream::connect(("::1", preview.listener.port())).await {
        panic!("::1 answered: {:?}", six.peer_addr());
    }
}

#[tokio::test]
async fn a_local_preview_reaches_loopback_destinations_only() {
    let host = host(Mode::Http).await;
    let to = |name: &str, port| {
        Destination::new(tauminus_domain::HostName::parse(name).unwrap(), port).unwrap()
    };
    for name in ["internal.example", "10.0.0.5", "0.0.0.0"] {
        assert!(
            start_local_preview(&to(name, host.port), false)
                .await
                .is_err(),
            "{name}"
        );
    }
    let listener = start_local_preview(&to("127.0.0.1", host.port), false)
        .await
        .unwrap();
    let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, listener.port()))
        .await
        .unwrap();
    socket
        .write_all(
            format!(
                "GET / HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n",
                listener.port()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    let mut reply = vec![0; OK.len()];
    socket.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply, OK);
}

fn lingering(host: &Host, linger: Duration) -> Preview {
    let (closed, closed_rx) = watch::channel(false);
    let ledger = Arc::new(Ledger::new(crate::pipe::BUDGET, crate::pipe::STALL));
    let upstream = Arc::new(TcpUpstream {
        host: "127.0.0.1".into(),
        port: host.port,
    });
    let listener = start_with(
        upstream,
        ledger,
        closed_rx,
        false,
        Arc::new(Semaphore::new(MAX_PENDING_OPENS)),
        None,
        Tuning {
            linger,
            ..Tuning::default()
        },
    )
    .unwrap();
    Preview { listener, closed }
}

#[tokio::test]
async fn a_refused_request_does_not_leave_the_relay_waiting_on_a_quiet_host() {
    let host = host(Mode::Quiet).await;
    let preview = lingering(&host, Duration::from_millis(200));
    let mut socket = preview.connect().await;
    let mut both = preview.get("/a");
    both.extend_from_slice(b"GET /b HTTP/1.1\r\nHost: internal.example\r\n\r\n");
    socket.write_all(&both).await.unwrap();
    // The host never answers and never closes: the drain deadline ends it.
    let started = tokio::time::Instant::now();
    assert_eq!(Preview::read_all(&mut socket).await, b"");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(preview.listener.status().refused(RefusalClass::Host), 1);
    settle().await;
    assert_eq!(preview.listener.status().open, 0);
}

#[tokio::test]
async fn sockets_past_the_cap_are_closed_even_when_they_arrive_in_a_burst() {
    let host = host(Mode::Http).await;
    let preview = preview(&host, false);
    let mut sockets = Vec::new();
    for _ in 0..(MAX_OPEN * 3) {
        sockets.push(preview.connect().await);
    }
    settle().await;
    assert_eq!(
        preview.listener.status().open,
        MAX_OPEN,
        "never more than the cap"
    );
    let mut closed = 0;
    for socket in &mut sockets {
        let mut byte = [0u8; 1];
        let read = tokio::time::timeout(Duration::from_millis(20), socket.read(&mut byte)).await;
        if matches!(read, Ok(Ok(0) | Err(_))) {
            closed += 1;
        }
    }
    assert_eq!(closed, MAX_OPEN * 2, "the rest were closed at accept");
}

/// An upstream that connects at once, then takes a while to say so, and
/// counts the opens that ran to their end.
struct SlowUpstream {
    to: u16,
    finished: Arc<AtomicUsize>,
}

impl Upstream for SlowUpstream {
    fn open(&self, _peer: SocketAddr) -> BoxFuture<'_, Result<Remote, PreviewFailure>> {
        Box::pin(async move {
            let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, self.to))
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(300)).await;
            self.finished.fetch_add(1, Ordering::SeqCst);
            Ok(Remote::Tcp(stream))
        })
    }
}

#[tokio::test]
async fn an_open_the_connection_gave_up_on_still_runs_to_its_end_and_is_closed() {
    let service = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let finished = Arc::new(AtomicUsize::new(0));
    let (closed, closed_rx) = watch::channel(false);
    let upstream = Arc::new(SlowUpstream {
        to: service.local_addr().unwrap().port(),
        finished: Arc::clone(&finished),
    });
    let ledger = Arc::new(Ledger::new(crate::pipe::BUDGET, crate::pipe::STALL));
    let listener = start(upstream, ledger, closed_rx, false).unwrap();
    let port = listener.port();
    let mut page = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    page.write_all(format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let (mut accepted, _) = service.accept().await.unwrap();
    // The preview closes while the open is in flight.
    drop(listener);
    let mut rest = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(3), accepted.read_to_end(&mut rest)).await;
    assert!(
        read.is_ok(),
        "what the open made was closed, not left behind"
    );
    assert_eq!(rest, b"", "and no byte reached it");
    assert_eq!(
        finished.load(Ordering::SeqCst),
        1,
        "the open ran to its end"
    );
    drop(closed);
}

/// Counts what the preview did with an open.
struct Guard(Arc<AtomicUsize>, bool);

impl Drop for Guard {
    fn drop(&mut self) {
        if !self.1 {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
}

/// An upstream that answers when told to, or never. `dropped` counts opens
/// that were dropped before they answered, which is what leaves a channel
/// behind.
struct Stub {
    to: Option<u16>,
    started: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
    release: Arc<std::sync::atomic::AtomicBool>,
}

impl Upstream for Stub {
    fn open(&self, _peer: SocketAddr) -> BoxFuture<'_, Result<Remote, PreviewFailure>> {
        Box::pin(async move {
            self.started.fetch_add(1, Ordering::SeqCst);
            let mut guard = Guard(Arc::clone(&self.dropped), false);
            let Some(port) = self.to else {
                std::future::pending::<()>().await;
                unreachable!();
            };
            let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .unwrap();
            while !self.release.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            guard.1 = true;
            Ok(Remote::Tcp(stream))
        })
    }
}

fn stubbed(to: Option<u16>, tuning: Tuning, cap: usize) -> (Preview, Arc<Stub>) {
    stubbed_on(to, tuning, Arc::new(Semaphore::new(cap)))
}

/// As [`stubbed`], on a budget of opens that other listeners may share.
fn stubbed_on(to: Option<u16>, tuning: Tuning, opens: Arc<Semaphore>) -> (Preview, Arc<Stub>) {
    let stub = Arc::new(Stub {
        to,
        started: Arc::default(),
        dropped: Arc::default(),
        release: Arc::default(),
    });
    let (closed, closed_rx) = watch::channel(false);
    let ledger = Arc::new(Ledger::new(crate::pipe::BUDGET, crate::pipe::STALL));
    let upstream: Arc<dyn Upstream> = Arc::clone(&stub) as Arc<dyn Upstream>;
    let listener = start_with(upstream, ledger, closed_rx, false, opens, None, tuning).unwrap();
    (Preview { listener, closed }, stub)
}

#[tokio::test]
async fn a_confirmation_after_the_user_deadline_is_closed_and_gives_its_permit_back() {
    let service = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let (preview, stub) = stubbed(
        Some(service.local_addr().unwrap().port()),
        Tuning {
            open_deadline: Duration::from_millis(100),
            ..Tuning::default()
        },
        1,
    );
    let mut first = preview.connect().await;
    first.write_all(&preview.get("/")).await.unwrap();
    let (mut accepted, _) = service.accept().await.unwrap();
    // The page gives up at the deadline, and the open is still in flight.
    assert_eq!(Preview::read_all(&mut first).await, b"");
    assert!(matches!(
        preview.listener.status().failure,
        Some(PreviewFailure::ServiceNotResponding(_))
    ));
    // Its permit is out, so a second connection fails at once, unopened.
    let mut second = preview.connect().await;
    second.write_all(&preview.get("/")).await.unwrap();
    assert_eq!(Preview::read_all(&mut second).await, b"");
    assert_eq!(stub.started.load(Ordering::SeqCst), 1, "no second open");
    // The library answers late: the worker closes what it opened.
    stub.release.store(true, Ordering::SeqCst);
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), accepted.read_to_end(&mut rest))
        .await
        .expect("the late channel was closed")
        .unwrap();
    assert_eq!(rest, b"");
    assert_eq!(
        stub.dropped.load(Ordering::SeqCst),
        0,
        "no open was dropped"
    );
    // The permit is back: a third connection opens.
    let mut third = preview.connect().await;
    third.write_all(&preview.get("/")).await.unwrap();
    let (_third_side, _) = tokio::time::timeout(Duration::from_secs(3), service.accept())
        .await
        .expect("a permit came back")
        .unwrap();
    assert_eq!(stub.started.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_peer_that_never_answers_holds_at_most_the_cap() {
    let (preview, stub) = stubbed(
        None,
        Tuning {
            open_deadline: Duration::from_millis(50),
            ..Tuning::default()
        },
        2,
    );
    let mut pages = Vec::new();
    for _ in 0..5 {
        let mut page = preview.connect().await;
        page.write_all(&preview.get("/")).await.unwrap();
        pages.push(page);
    }
    for page in &mut pages {
        assert_eq!(Preview::read_all(page).await, b"");
    }
    assert_eq!(
        stub.started.load(Ordering::SeqCst),
        2,
        "only the cap was opened"
    );
    assert_eq!(
        stub.dropped.load(Ordering::SeqCst),
        0,
        "and none was dropped"
    );
}

#[tokio::test]
async fn an_open_past_the_upper_bound_takes_the_listener_down_without_dropping_it() {
    let (preview, stub) = stubbed(
        None,
        Tuning {
            open_deadline: Duration::from_secs(30),
            open_upper: Duration::from_millis(100),
            ..Tuning::default()
        },
        MAX_PENDING_OPENS,
    );
    let port = preview.listener.port();
    let mut page = preview.connect().await;
    page.write_all(&preview.get("/")).await.unwrap();
    assert_eq!(
        Preview::read_all(&mut page).await,
        b"",
        "the connection ended"
    );
    settle().await;
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
    );
    assert!(matches!(
        preview.listener.status().failure,
        Some(PreviewFailure::ServiceNotResponding(_))
    ));
    assert_eq!(
        stub.dropped.load(Ordering::SeqCst),
        0,
        "the open is still owned"
    );
}

#[tokio::test]
async fn a_replacement_listener_shares_the_connections_budget_with_outstanding_opens() {
    // One budget of one open, as a connection has one for all its listeners.
    let budget = Arc::new(Semaphore::new(1));
    let tuning = Tuning {
        open_deadline: Duration::from_millis(50),
        ..Tuning::default()
    };
    let (old, old_stub) = stubbed_on(None, tuning, Arc::clone(&budget));
    let mut page = old.connect().await;
    page.write_all(&old.get("/")).await.unwrap();
    assert_eq!(Preview::read_all(&mut page).await, b"");
    assert_eq!(old_stub.started.load(Ordering::SeqCst), 1);
    // The old preview closes, its open still outstanding. The replacement
    // on the same connection meets the same budget, not a fresh one.
    drop(old);
    let (new, new_stub) = stubbed_on(None, tuning, Arc::clone(&budget));
    let mut page = new.connect().await;
    page.write_all(&new.get("/")).await.unwrap();
    assert_eq!(Preview::read_all(&mut page).await, b"");
    assert_eq!(
        new_stub.started.load(Ordering::SeqCst),
        0,
        "the outstanding open still holds the permit"
    );
    assert_eq!(budget.available_permits(), 0);
}

#[tokio::test]
async fn a_queued_channel_nobody_received_is_closed_and_frees_its_permit() {
    let closes = Arc::new(AtomicUsize::new(0));
    let budget = Arc::new(Semaphore::new(1));
    let permit = Arc::clone(&budget).try_acquire_owned().unwrap();
    // The worker's send succeeds, the receiver is dropped before it reads.
    let (tx, rx) = tokio::sync::oneshot::channel();
    assert!(
        tx.send(Guarded {
            remote: Some(Remote::Probe(Arc::clone(&closes))),
            permit: Some(permit),
        })
        .is_ok()
    );
    drop(rx);
    tokio::time::timeout(Duration::from_secs(2), async {
        while closes.load(Ordering::SeqCst) == 0 || budget.available_permits() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the queued channel was closed and the permit came back");
    assert_eq!(closes.load(Ordering::SeqCst), 1);
    // A guard that was taken hands the channel over and is not closed.
    let permit = Arc::clone(&budget).try_acquire_owned().unwrap();
    let kept = Guarded {
        remote: Some(Remote::Probe(Arc::clone(&closes))),
        permit: Some(permit),
    };
    assert!(kept.take().is_some());
    assert_eq!(
        budget.available_permits(),
        1,
        "the permit comes back when handed over"
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(closes.load(Ordering::SeqCst), 1);
}

#[test]
fn an_ssh_refused_open_is_an_unknown_remote_cause_and_never_dns() {
    for reason in [
        russh::ChannelOpenFailure::ConnectFailed,
        russh::ChannelOpenFailure::AdministrativelyProhibited,
        russh::ChannelOpenFailure::ResourceShortage,
        russh::ChannelOpenFailure::Other {
            code: 9,
            reason: "Name or service not known".into(),
        },
    ] {
        let error = russh::Error::ChannelOpenFailure(reason);
        assert_eq!(classify_open(&error), PreviewFailure::RemoteUnknown);
    }
    // A link error keeps its own text, and a name only a resolver can fail
    // on is still DNS there.
    assert!(matches!(
        classify_open(&russh::Error::Disconnect),
        PreviewFailure::ServiceNotResponding(_)
    ));
    assert!(tauminus_domain::REMOTE_UNKNOWN_TEXT.contains("DNS failure cannot be told"));
}

#[tokio::test]
async fn a_probe_on_a_peer_that_never_answers_holds_at_most_the_cap() {
    let budget = Arc::new(Semaphore::new(2));
    let started = Arc::new(AtomicUsize::new(0));
    let mut waiting = Vec::new();
    for _ in 0..5 {
        let (budget, started) = (Arc::clone(&budget), Arc::clone(&started));
        waiting.push(tokio::spawn(async move {
            // The use case's time limit around the probe.
            tokio::time::timeout(
                Duration::from_millis(100),
                owned_probe::<()>(
                    budget,
                    Box::pin(async move {
                        started.fetch_add(1, Ordering::SeqCst);
                        std::future::pending().await
                    }),
                    |()| Box::pin(async {}),
                ),
            )
            .await
        }));
    }
    let mut capped = 0;
    for task in waiting {
        match task.await.unwrap() {
            Ok(Err(why)) if why.contains("too many probes") => capped += 1,
            Err(_) => {} // timed out waiting: only the wait ended
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(started.load(Ordering::SeqCst), 2, "only the cap was opened");
    assert_eq!(capped, 3, "the rest failed at once");
    assert_eq!(
        budget.available_permits(),
        0,
        "the permits stay held, not dropped"
    );
}

#[tokio::test]
async fn a_late_probe_channel_is_closed_and_its_permit_comes_back() {
    let budget = Arc::new(Semaphore::new(1));
    let closes = Arc::new(AtomicUsize::new(0));
    let release = Arc::new(tokio::sync::Notify::new());
    let (b, c, r) = (
        Arc::clone(&budget),
        Arc::clone(&closes),
        Arc::clone(&release),
    );
    let probe = tokio::time::timeout(
        Duration::from_millis(50),
        owned_probe::<Arc<AtomicUsize>>(
            b,
            Box::pin(async move {
                r.notified().await;
                Ok(c)
            }),
            |closes| {
                Box::pin(async move {
                    closes.fetch_add(1, Ordering::SeqCst);
                })
            },
        ),
    )
    .await;
    assert!(probe.is_err(), "the caller's limit ended its wait");
    assert_eq!(budget.available_permits(), 0);
    // The server confirms after the limit: the task still closes it.
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), async {
        while closes.load(Ordering::SeqCst) == 0 || budget.available_permits() == 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("closed, and the permit is back");
    assert_eq!(closes.load(Ordering::SeqCst), 1);
}

fn tied_to(host: &Host, rule: watch::Receiver<()>) -> Result<Preview, TunnelError> {
    let (closed, closed_rx) = watch::channel(false);
    let upstream = Arc::new(TcpUpstream {
        host: "127.0.0.1".into(),
        port: host.port,
    });
    let ledger = Arc::new(Ledger::new(crate::pipe::BUDGET, crate::pipe::STALL));
    let listener = start_with(
        upstream,
        ledger,
        closed_rx,
        false,
        Arc::new(Semaphore::new(MAX_PENDING_OPENS)),
        Some(rule),
        Tuning::default(),
    )?;
    Ok(Preview { listener, closed })
}

#[tokio::test]
async fn stopping_the_rule_ends_the_preview_and_its_connections_while_the_connection_stays() {
    let host = host(Mode::Http).await;
    let (rule_tx, rule_rx) = watch::channel(());
    let preview = tied_to(&host, rule_rx).unwrap();
    let port = preview.listener.port();
    let mut socket = preview.connect().await;
    socket.write_all(&preview.get("/")).await.unwrap();
    let mut reply = vec![0; OK.len()];
    socket.read_exact(&mut reply).await.unwrap();
    assert_eq!(reply, OK);
    // Stop or Apply drops the rule instance's handle; the SSH connection
    // (`preview.closed` here) stays open.
    drop(rule_tx);
    assert_eq!(
        Preview::read_all(&mut socket).await,
        b"",
        "the connection ended"
    );
    settle().await;
    assert!(!*preview.closed.borrow(), "the connection was never closed");
    assert!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .is_err()
    );
    let status = preview.listener.status();
    assert!(
        status.ended,
        "a terminal state for the app to retire the view"
    );
    assert_eq!(status.failure, Some(PreviewFailure::TunnelNotRunning));
}

#[tokio::test]
async fn a_preview_cannot_start_on_a_rule_instance_that_already_stopped() {
    let host = host(Mode::Http).await;
    let (rule_tx, rule_rx) = watch::channel(());
    drop(rule_tx);
    let refused = tied_to(&host, rule_rx).err().expect("refused");
    assert!(matches!(refused, TunnelError::Closed), "{refused}");
    // A live instance starts, and a second one beside it is independent.
    let (live_tx, live_rx) = watch::channel(());
    let preview = tied_to(&host, live_rx).unwrap();
    let (other_tx, other_rx) = watch::channel(());
    let other = tied_to(&host, other_rx).unwrap();
    drop(other_tx);
    settle().await;
    assert!(other.listener.status().ended);
    assert!(
        !preview.listener.status().ended,
        "the other instance is untouched"
    );
    drop(live_tx);
}
