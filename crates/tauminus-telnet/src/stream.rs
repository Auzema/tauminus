// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A Telnet session over TCP as a `TerminalStream`.
//!
//! Reading and writing run on separate tasks, as for SSH: a write that
//! waits on a full socket must not stop the reads that would drain it.
//! Both share the protocol state; each holds its lock only to work out
//! bytes, never across a wait.

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tauminus_app::ports::{
    BoxFuture, ConnectError, InputDelivery, TelnetConnector, TerminalEvent, TerminalInput,
    TerminalStream, Terminator,
};
use tauminus_charset::Transcoder;
use tauminus_domain::{TelnetTarget, TerminalSize};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, mpsc};
use tracing::debug;

use crate::protocol::Telnet;

/// How long a connect may take, as for SSH.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Output chunks queued toward the session pump before reading stops,
/// and TCP flow control slows the server.
const EVENT_QUEUE: usize = 4;
const INPUT_QUEUE: usize = 64;
/// Bytes queued toward the socket: typed input and negotiation replies.
const WIRE_QUEUE: usize = 64;
const READ_BUFFER: usize = 32 * 1024;

/// Connects over TCP and answers TTYPE with `terminal`.
#[derive(Debug, Clone)]
pub struct TcpTelnetConnector {
    terminal: String,
}

impl TcpTelnetConnector {
    pub fn new(terminal: &str) -> Self {
        Self {
            terminal: terminal.to_owned(),
        }
    }
}

impl Default for TcpTelnetConnector {
    fn default() -> Self {
        Self::new("xterm-256color")
    }
}

impl TelnetConnector for TcpTelnetConnector {
    fn connect<'a>(
        &'a self,
        target: &'a TelnetTarget,
        size: TerminalSize,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        Box::pin(async move {
            let socket = tcp(target).await?;
            Ok(spawn(socket, target, size, &self.terminal))
        })
    }
}

/// Resolves the host and tries each address until one connects.
async fn tcp(target: &TelnetTarget) -> Result<TcpStream, ConnectError> {
    let host = target.host.to_string();
    let port = target.port;
    let timeout = |_| ConnectError::Timeout {
        host: host.clone(),
        port,
        seconds: CONNECT_TIMEOUT.as_secs(),
    };
    let addresses: Vec<_> = tokio::time::timeout(
        CONNECT_TIMEOUT,
        tokio::net::lookup_host((target.host.as_str(), port)),
    )
    .await
    .map_err(timeout)?
    .map_err(|_| ConnectError::Resolve { host: host.clone() })?
    .collect();
    let mut last = ConnectError::Resolve { host: host.clone() };
    for address in addresses {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
            Ok(Ok(stream)) => {
                // Keystrokes are tiny packets; Nagle would delay each one.
                stream.set_nodelay(true)?;
                return Ok(stream);
            }
            Ok(Err(e)) if e.kind() == io::ErrorKind::ConnectionRefused => {
                last = ConnectError::Refused {
                    host: host.clone(),
                    port,
                };
            }
            Ok(Err(e)) => last = ConnectError::Io(e),
            Err(elapsed) => last = timeout(elapsed),
        }
    }
    Err(last)
}

struct TelnetTerminator(Arc<Notify>);

impl Terminator for TelnetTerminator {
    fn terminate(&self) {
        self.0.notify_one();
    }
}

impl Drop for TelnetTerminator {
    fn drop(&mut self) {
        self.terminate();
    }
}

fn lock(telnet: &Mutex<Telnet>) -> std::sync::MutexGuard<'_, Telnet> {
    telnet.lock().unwrap_or_else(PoisonError::into_inner)
}

fn spawn(
    socket: TcpStream,
    target: &TelnetTarget,
    size: TerminalSize,
    terminal: &str,
) -> TerminalStream {
    let (events_tx, events_rx) = mpsc::channel(EVENT_QUEUE);
    let (input_tx, input_rx) = mpsc::channel(INPUT_QUEUE);
    let close = Arc::new(Notify::new());
    let telnet = Arc::new(Mutex::new(Telnet::new(terminal, size)));
    tokio::spawn(run(
        socket,
        Arc::clone(&telnet),
        target.encoding,
        size,
        input_rx,
        events_tx,
        Arc::clone(&close),
    ));
    TerminalStream {
        input: input_tx,
        events: events_rx,
        terminator: Box::new(TelnetTerminator(close)),
    }
}

async fn run(
    socket: TcpStream,
    telnet: Arc<Mutex<Telnet>>,
    encoding: tauminus_domain::Encoding,
    size: TerminalSize,
    input: mpsc::Receiver<TerminalInput>,
    events: mpsc::Sender<TerminalEvent>,
    close: Arc<Notify>,
) {
    let (mut reader, writer) = socket.into_split();
    let (wire_tx, wire_rx) = Wire::new();
    let first = lock(&telnet).start();
    let _ = wire_tx.send((WireData::Bytes(first), None)).await;
    let writing = tokio::spawn(write_wire(
        writer,
        wire_rx,
        Arc::clone(&wire_tx.queued),
        size,
        events.clone(),
    ));
    let typing = tokio::spawn(forward_input(
        Arc::clone(&telnet),
        input,
        wire_tx.clone(),
        Transcoder::new(encoding),
    ));
    let mut output = Transcoder::new(encoding);
    let mut buffer = vec![0_u8; READ_BUFFER];
    let mut lost = false;
    loop {
        let read = tokio::select! {
            biased;
            () = close.notified() => {
                debug!("closing telnet session");
                break;
            }
            read = reader.read(&mut buffer) => read,
        };
        let n = match read {
            Ok(0) => break,
            Err(e) => {
                debug!(error = %e, "telnet connection lost");
                lost = true;
                break;
            }
            Ok(n) => n,
        };
        let (data, reply) = WireData::receive(&telnet, &buffer[..n]);
        if let Some(reply) = reply {
            // A server that never reads fills the queue; a close must still
            // get through.
            tokio::select! {
                biased;
                () = close.notified() => break,
                sent = wire_tx.send((reply, None)) => {
                    if sent.is_err() {
                        break;
                    }
                }
            }
        }
        if data.is_empty() {
            continue;
        }
        let shown = output.decode(&data, false);
        tokio::select! {
            biased;
            () = close.notified() => break,
            sent = events.send(TerminalEvent::Output(shown)) => {
                if sent.is_err() {
                    break;
                }
            }
        }
    }
    typing.abort();
    drop(wire_tx);
    // What is queued may never leave: a peer that stopped reading would
    // hold the writer forever. Dropping it closes the socket.
    writing.abort();
    let rest = output.decode(&[], true);
    if !rest.is_empty() {
        let _ = events.send(TerminalEvent::Output(rest)).await;
    }
    // Telnet has no exit status: the connection just closes, or breaks.
    let end = if lost {
        TerminalEvent::Lost
    } else {
        TerminalEvent::Exited { code: None }
    };
    let _ = events.send(end).await;
}

enum WireData {
    Bytes(Vec<u8>),
    Resize(TerminalSize),
    Negotiation {
        reply: Vec<u8>,
        naws: Vec<(usize, bool)>,
    },
}

struct WireWindow {
    size: TerminalSize,
    enabled: bool,
}

impl WireData {
    fn receive(protocol: &Arc<Mutex<Telnet>>, input: &[u8]) -> (Vec<u8>, Option<Self>) {
        let mut naws = Vec::new();
        let out = lock(protocol).receive_with_naws(input, &mut |enabled, _, reply| {
            naws.push((reply.len(), enabled));
        });
        let reply = if naws.is_empty() {
            (!out.reply.is_empty()).then_some(Self::Bytes(out.reply))
        } else {
            Some(Self::Negotiation {
                reply: out.reply,
                naws,
            })
        };
        (out.data, reply)
    }

    fn bytes(self, window: &mut WireWindow) -> Vec<u8> {
        match self {
            Self::Bytes(bytes) => bytes,
            Self::Resize(size) => {
                let mut bytes = Vec::new();
                if window.enabled {
                    Telnet::push_size(size, &mut bytes);
                }
                bytes
            }
            Self::Negotiation { reply, naws } => {
                let mut bytes = Vec::new();
                let mut start = 0;
                for (offset, enabled) in naws {
                    bytes.extend_from_slice(&reply[start..offset]);
                    window.enabled = enabled;
                    if enabled {
                        Telnet::push_size(window.size, &mut bytes);
                    }
                    start = offset;
                }
                bytes.extend_from_slice(&reply[start..]);
                bytes
            }
        }
    }
}

type WireItem = (WireData, Option<InputDelivery>);

/// The queue toward the socket writer. `queued` counts items sent and not
/// yet finished by the writer, so an interrupt can tell an idle socket from
/// one with anything in front of it.
#[derive(Clone)]
struct Wire {
    tx: mpsc::Sender<WireItem>,
    queued: Arc<AtomicUsize>,
}

/// Takes back a count whose item never reached the queue, for a send that
/// was cancelled or failed.
struct Counted<'a>(Option<&'a AtomicUsize>);

impl Drop for Counted<'_> {
    fn drop(&mut self) {
        if let Some(queued) = self.0 {
            queued.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Wire {
    fn new() -> (Self, mpsc::Receiver<WireItem>) {
        let (tx, rx) = mpsc::channel(WIRE_QUEUE);
        let queued = Arc::default();
        (Self { tx, queued }, rx)
    }

    async fn send(&self, item: WireItem) -> Result<(), ()> {
        self.queued.fetch_add(1, Ordering::AcqRel);
        let mut counted = Counted(Some(&self.queued));
        self.tx.send(item).await.map_err(drop)?;
        counted.0 = None;
        Ok(())
    }

    /// Queue a conditional write only when nothing is queued or being
    /// written, so it never waits behind other bytes. Otherwise it is refused
    /// as busy.
    fn send_alone(&self, item: WireItem) -> Result<(), ()> {
        if self
            .queued
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            if let Some(delivery) = &item.1 {
                delivery.skip_busy();
            }
            return Ok(());
        }
        let mut counted = Counted(Some(&self.queued));
        match self.tx.try_send(item) {
            Ok(()) => {
                counted.0 = None;
                Ok(())
            }
            Err(mpsc::error::TrySendError::Full((_, delivery))) => {
                if let Some(delivery) = delivery {
                    delivery.skip_busy();
                }
                Ok(())
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Err(()),
        }
    }
}

async fn write_wire<W: AsyncWrite + Unpin>(
    mut writer: W,
    mut wire: mpsc::Receiver<WireItem>,
    queued: Arc<AtomicUsize>,
    size: TerminalSize,
    events: mpsc::Sender<TerminalEvent>,
) {
    let mut window = WireWindow {
        size,
        enabled: false,
    };
    while let Some((data, delivery)) = wire.recv().await {
        // The item counts as queued until it has left or been dropped.
        let _done = Counted(Some(&queued));
        let resize = match &data {
            WireData::Resize(size) => Some(*size),
            _ => None,
        };
        let bytes = data.bytes(&mut window);
        let mut rest = bytes.as_slice();
        if let Some(guard) = delivery
            .as_ref()
            .filter(|d| d.is_conditional() || d.is_controller())
        {
            if rest.is_empty() {
                let accepted = guard.poll_start(
                    || {
                        if let Some(size) = resize {
                            window.size = size;
                        }
                        std::task::Poll::Ready(())
                    },
                    |()| true,
                );
                guard.finished();
                if matches!(accepted, std::task::Poll::Ready(Some(())))
                    && let Some(size) = resize
                    && events.send(TerminalEvent::Resized(size)).await.is_err()
                {
                    return;
                }
                continue;
            }
            let first = guard
                .start_when_ready(
                    |cx| {
                        std::pin::Pin::new(&mut writer)
                            .poll_write(cx, rest)
                            .map(|result| {
                                if matches!(result, Ok(n) if n > 0)
                                    && let Some(size) = resize
                                {
                                    window.size = size;
                                }
                                result
                            })
                    },
                    |written| matches!(written, Ok(n) if *n > 0),
                )
                .await;
            match first {
                None => continue,
                Some(Ok(0) | Err(_)) => return,
                Some(Ok(written)) => rest = &rest[written..],
            }
        } else if let Some(size) = resize {
            window.size = size;
        }
        if writer.write_all(rest).await.is_err() {
            if let Some(delivery) = &delivery {
                delivery.failed_tail();
            }
            return;
        }
        if let Some(delivery) = &delivery {
            delivery.finished();
        }
        if let Some(size) = resize
            && events.send(TerminalEvent::Resized(size)).await.is_err()
        {
            return;
        }
    }
    let _ = writer.shutdown().await;
}

async fn forward_input(
    telnet: Arc<Mutex<Telnet>>,
    mut input: mpsc::Receiver<TerminalInput>,
    wire: Wire,
    codec: Transcoder,
) {
    while let Some(message) = input.recv().await {
        let (message, delivery) = message.split_delivery();
        let bytes = match message {
            TerminalInput::Pending(..) => unreachable!("delivery split above"),
            TerminalInput::Text(text) => lock(&telnet).send(&codec.encode(&text)),
            // The first copy is wiped; what the link sends is its own.
            TerminalInput::Secret(secret) | TerminalInput::ControlLine(secret) => {
                lock(&telnet).send(&zeroize::Zeroizing::new(codec.encode(&secret)))
            }
            TerminalInput::Data(bytes) => lock(&telnet).send(&bytes),
            TerminalInput::SecretBytes(bytes) => lock(&telnet).send(&bytes),
            TerminalInput::Resize(size) => {
                if wire.send((WireData::Resize(size), delivery)).await.is_err() {
                    return;
                }
                continue;
            }
        };
        if bytes.is_empty() && delivery.is_none() {
            continue;
        }
        let sent = if delivery.as_ref().is_some_and(InputDelivery::is_conditional) {
            wire.send_alone((WireData::Bytes(bytes), delivery))
        } else {
            wire.send((WireData::Bytes(bytes), delivery)).await
        };
        if sent.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::task::{Context, Poll};

    use tauminus_app::ports::TestOutcome;

    use super::*;

    /// A socket that fails, takes nothing, stays full or takes everything.
    #[derive(Clone, Copy)]
    enum Socket {
        Broken,
        Zero,
        Full,
        Open,
    }

    #[tokio::test]
    async fn naws_reenable_reports_one_admitted_size_in_wire_order() {
        let initial = TerminalSize::new(80, 24).unwrap();
        let protocol = Arc::new(Mutex::new(Telnet::new("xterm", initial)));
        lock(&protocol).start();
        let (wire, rx) = Wire::new();
        let (_, enable) = WireData::receive(&protocol, &[255, 253, 31]);
        wire.send((enable.unwrap(), None)).await.unwrap();
        let (_, disable) = WireData::receive(&protocol, &[255, 254, 31]);
        wire.send((disable.unwrap(), None)).await.unwrap();
        let (_, reenable) = WireData::receive(&protocol, &[255, 253, 31]);
        let accepted = TerminalSize::new(99, 33).unwrap();
        wire.send((WireData::Resize(accepted), None)).await.unwrap();
        let revoked = InputDelivery::controller_for_test(|_| false);
        wire.send((WireData::Resize(TerminalSize::default()), Some(revoked)))
            .await
            .unwrap();
        wire.send((reenable.unwrap(), None)).await.unwrap();
        let written = Arc::new(Mutex::new(Vec::new()));
        let count = Arc::clone(&wire.queued);
        drop(wire);
        let (events, mut marks) = mpsc::channel(8);
        write_wire(
            FakeSocket(Socket::Open, Arc::clone(&written)),
            rx,
            count,
            initial,
            events,
        )
        .await;
        assert!(matches!(marks.try_recv(), Ok(TerminalEvent::Resized(size)) if size == accepted));
        assert!(marks.try_recv().is_err());
        assert_eq!(
            *written.lock().unwrap(),
            [
                255, 250, 31, 0, 80, 0, 24, 255, 240, 255, 252, 31, 255, 251, 31, 255, 250, 31, 0,
                99, 0, 33, 255, 240,
            ]
        );
    }

    #[tokio::test]
    async fn a_full_telnet_socket_rechecks_rights_before_its_first_peer_byte() {
        let (mut tx, mut reader) = tokio::io::duplex(1);
        tx.write_all(b"x").await.unwrap();
        let (wire, rx) = Wire::new();
        let live = Arc::new(Mutex::new(true));
        let checked = Arc::new(Notify::new());
        let rights = Arc::clone(&live);
        let first_poll = Arc::clone(&checked);
        let guard = InputDelivery::controller_for_test(move |effect| {
            let live = rights.lock().unwrap();
            if *live {
                effect();
                first_poll.notify_one();
            }
            *live
        });
        wire.send((WireData::Bytes(b"peer".to_vec()), Some(guard)))
            .await
            .unwrap();
        wire.send((WireData::Bytes(b"local".to_vec()), None))
            .await
            .unwrap();
        let writing = tokio::spawn(write_wire(
            tx,
            rx,
            Arc::clone(&wire.queued),
            TerminalSize::default(),
            mpsc::channel(1).0,
        ));
        drop(wire);
        checked.notified().await;
        *live.lock().unwrap() = false;
        let mut got = Vec::new();
        reader.read_to_end(&mut got).await.unwrap();
        writing.await.unwrap();
        assert_eq!(got, b"xlocal");
    }

    struct FakeSocket(Socket, Arc<Mutex<Vec<u8>>>);

    impl AsyncWrite for FakeSocket {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            match self.0 {
                Socket::Broken => Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())),
                Socket::Zero => Poll::Ready(Ok(0)),
                Socket::Full => Poll::Pending,
                Socket::Open => {
                    self.1.lock().unwrap().extend_from_slice(buf);
                    Poll::Ready(Ok(buf.len()))
                }
            }
        }

        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// Writes one conditional item to a fake socket and returns what the
    /// delivery reported and what the socket received.
    async fn write_one(
        socket: Socket,
        nonblocking: bool,
        allow: impl Fn() -> bool + Send + 'static,
    ) -> (Option<TestOutcome>, Vec<u8>) {
        let written = Arc::new(Mutex::new(Vec::new()));
        let (wire, rx) = Wire::new();
        let (delivery, outcome) = InputDelivery::for_test(nonblocking, allow);
        let writing = tokio::spawn(write_wire(
            FakeSocket(socket, Arc::clone(&written)),
            rx,
            Arc::clone(&wire.queued),
            TerminalSize::default(),
            mpsc::channel(1).0,
        ));
        wire.send_alone((WireData::Bytes(b"ls\r".to_vec()), Some(delivery)))
            .unwrap();
        drop(wire);
        let _ = writing.await;
        let seen = outcome.try_recv().ok();
        let bytes = written.lock().unwrap().clone();
        (seen, bytes)
    }

    #[tokio::test]
    async fn a_socket_error_before_the_first_byte_reports_the_target_failed() {
        let (outcome, written) = write_one(Socket::Broken, false, || true).await;
        assert_eq!(outcome, Some(TestOutcome::Failed));
        assert_eq!(written, b"");
    }

    #[tokio::test]
    async fn a_zero_byte_first_write_reports_the_target_failed() {
        let (outcome, written) = write_one(Socket::Zero, false, || true).await;
        assert_eq!(outcome, Some(TestOutcome::Failed));
        assert_eq!(written, b"");
    }

    #[tokio::test]
    async fn an_accepted_first_write_reports_sent() {
        let (outcome, written) = write_one(Socket::Open, false, || true).await;
        assert_eq!(outcome, Some(TestOutcome::Sent));
        assert_eq!(written, b"ls\r");
    }

    #[tokio::test]
    async fn a_changed_prompt_refuses_before_any_byte() {
        let (outcome, written) = write_one(Socket::Open, false, || false).await;
        assert_eq!(outcome, Some(TestOutcome::Refused));
        assert_eq!(written, b"");
    }

    #[tokio::test]
    async fn a_write_or_an_interrupt_on_a_full_socket_is_busy_at_once() {
        for nonblocking in [false, true] {
            let (outcome, written) = write_one(Socket::Full, nonblocking, || true).await;
            assert_eq!(outcome, Some(TestOutcome::Busy));
            assert_eq!(written, b"");
        }
    }

    #[tokio::test]
    async fn a_conditional_write_behind_queued_bytes_is_busy_and_never_queued() {
        let (wire, mut rx) = Wire::new();
        wire.send((WireData::Bytes(b"reply".to_vec()), None))
            .await
            .unwrap();
        let (delivery, outcome) = InputDelivery::for_test(false, || true);
        wire.send_alone((WireData::Bytes(b"ls\r".to_vec()), Some(delivery)))
            .unwrap();
        assert_eq!(outcome.try_recv(), Ok(TestOutcome::Busy));
        assert_eq!(
            rx.recv()
                .await
                .and_then(|(data, _)| if let WireData::Bytes(bytes) = data {
                    Some(bytes)
                } else {
                    None
                }),
            Some(b"reply".to_vec())
        );
        assert!(rx.try_recv().is_err(), "the interrupt was not queued");
    }

    #[tokio::test]
    async fn an_interrupt_on_an_idle_wire_is_queued() {
        let (wire, mut rx) = Wire::new();
        let (delivery, _outcome) = InputDelivery::for_test(true, || true);
        wire.send_alone((WireData::Bytes(b"\x03".to_vec()), Some(delivery)))
            .unwrap();
        assert_eq!(
            rx.recv()
                .await
                .and_then(|(data, _)| if let WireData::Bytes(bytes) = data {
                    Some(bytes)
                } else {
                    None
                }),
            Some(b"\x03".to_vec())
        );
    }

    #[tokio::test]
    async fn a_cancelled_send_gives_back_its_place() {
        let (wire, _rx) = Wire::new();
        for _ in 0..WIRE_QUEUE {
            wire.send((WireData::Bytes(b"x".to_vec()), None))
                .await
                .unwrap();
        }
        let blocked = wire.send((WireData::Bytes(b"y".to_vec()), None));
        assert!(
            tokio::time::timeout(Duration::from_millis(10), blocked)
                .await
                .is_err()
        );
        assert_eq!(wire.queued.load(Ordering::Acquire), WIRE_QUEUE);
    }
}
