// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The preview listener of ADR 0046: a second listener for a local rule's
//! destination, on 127.0.0.1 and a port the OS picks, that judges each
//! HTTP/1.1 request head before any byte of it reaches the host.
//!
//! It is not the tunnel's listener. Checking Host there would break every
//! other client of the tunnel, so a preview opens its own, and closing the
//! view closes only it. The head rules live in `tauminus_domain`
//! ([`HeadGate`]); this module binds, accepts, limits and relays. The reply
//! direction is the ordinary [`pipe`](crate::pipe) with its byte budget.
//!
//! Per connection: one head buffer of at most 16 KiB and one 64 KiB read
//! buffer. At most 64 connections, so 5 MiB. The upstream is opened only
//! after the first head passed, so a refused request never touches the
//! host.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use tauminus_app::ports::{BoxFuture, TunnelError};
use tauminus_app::{PreviewListener, PreviewStarter, PreviewStatus};
use tauminus_domain::{
    Destination, HeadGate, HeadPolicy, Piece, PreviewFailure, RefusalClass, Stop,
};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tracing::debug;

use crate::connection::Connection;
use crate::pipe::{Activity, HEAD_TIMEOUT, Hooks, Ledger, REFUSED_LINGER, pipe_with, tcp_halves};
use crate::tunnel::{bind_error, bind_one};

/// Connections one preview carries at once (a tunnel allows 256).
pub(crate) const MAX_OPEN: usize = 64;
/// How long a page waits for its upstream to open. Only the wait ends
/// then: the open itself is kept until the SSH library answers.
const OPEN_DEADLINE: Duration = Duration::from_secs(15);
/// How long an open may stay unanswered before the preview's listener is
/// torn down, since a peer that never answers holds a slot of the cap.
const OPEN_UPPER: Duration = Duration::from_secs(120);
/// Upstream opens in flight at once per SSH connection, answered or not,
/// shared by every preview listener on it. Past it a connection fails at
/// once.
pub(crate) const MAX_PENDING_OPENS: usize = 16;
/// Service probes in flight at once per SSH connection.
pub(crate) const MAX_PROBES: usize = 4;

/// The limits of one listener, apart from its connection cap.
#[derive(Clone, Copy)]
struct Tuning {
    linger: Duration,
    open_deadline: Duration,
    open_upper: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            linger: REFUSED_LINGER,
            open_deadline: OPEN_DEADLINE,
            open_upper: OPEN_UPPER,
        }
    }
}

/// The far end of one connection of a preview.
pub(crate) enum Remote {
    Channel(russh::Channel<russh::client::Msg>),
    Tcp(TcpStream),
    /// A test stand-in that counts its closes.
    #[cfg(test)]
    Probe(Arc<std::sync::atomic::AtomicUsize>),
}

impl Remote {
    /// Ends a connection nobody will use.
    async fn close(self) {
        match self {
            Self::Channel(channel) => {
                let _ = channel.close().await;
            }
            Self::Tcp(stream) => drop(stream),
            #[cfg(test)]
            Self::Probe(closes) => {
                closes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
        }
    }
}

/// Where a preview's bytes go. The destination comes from the rule, never
/// from a request. The SSH adapter opens a `direct-tcpip` channel, and a
/// local connector opens a TCP connection to a loopback destination.
pub(crate) trait Upstream: Send + Sync + 'static {
    /// One connection to the destination, or why it failed as the view
    /// names it.
    fn open(&self, peer: SocketAddr) -> BoxFuture<'_, Result<Remote, PreviewFailure>>;
}

/// A `direct-tcpip` channel on the host's shared connection.
struct SshUpstream {
    connection: Arc<Connection>,
    to: Destination,
}

impl Upstream for SshUpstream {
    fn open(&self, peer: SocketAddr) -> BoxFuture<'_, Result<Remote, PreviewFailure>> {
        Box::pin(async move {
            let opening = self.connection.last().channel_open_direct_tcpip(
                self.to.host.as_str(),
                u32::from(self.to.port()),
                peer.ip().to_string(),
                u32::from(peer.port()),
            );
            // No timeout here: dropping the SSH library's open future would
            // leave a channel the server confirms later with no one to close
            // it. The caller's worker owns this future until it answers.
            match opening.await {
                Ok(channel) => Ok(Remote::Channel(channel)),
                Err(error) => Err(classify_open(&error)),
            }
        })
    }
}

/// What a failed channel open over SSH means. The SSH library drops the
/// server's reason text, so a refusal is an unknown remote cause, never DNS.
/// Any other error is the link, named by its own text.
fn classify_open(error: &russh::Error) -> PreviewFailure {
    match error {
        russh::Error::ChannelOpenFailure(_) => PreviewFailure::RemoteUnknown,
        other => PreviewFailure::from_connect(&other.to_string()),
    }
}

/// A TCP connection from this machine, named as the resolver and the
/// network word its failures.
struct TcpUpstream {
    host: String,
    port: u16,
}

impl Upstream for TcpUpstream {
    fn open(&self, _peer: SocketAddr) -> BoxFuture<'_, Result<Remote, PreviewFailure>> {
        Box::pin(async move {
            match TcpStream::connect((self.host.as_str(), self.port)).await {
                Ok(stream) => {
                    let _ = stream.set_nodelay(true);
                    Ok(Remote::Tcp(stream))
                }
                Err(error) => Err(PreviewFailure::from_connect(&error.to_string())),
            }
        })
    }
}

/// The way to open a preview listener for a local rule's destination, over
/// the rule's own connection. `rule_stop` is the stop signal of this rule
/// instance, the one its tunnel listener watches: the preview ends with it,
/// so a rule that is stopped, replaced by Apply or removed takes its previews
/// with it while the shared connection stays open. A start on an instance
/// that is already stopped is refused.
pub(crate) fn starter(
    connection: Arc<Connection>,
    to: Destination,
    rule_stop: watch::Receiver<()>,
) -> PreviewStarter {
    let closed = connection.closed_watch();
    let ledger = Arc::clone(&connection.ledger);
    let opens = Arc::clone(&connection.preview_opens);
    let upstream: Arc<dyn Upstream> = Arc::new(SshUpstream { connection, to });
    PreviewStarter::new(move |read_only| {
        let (upstream, ledger, closed, opens, rule_stop) = (
            Arc::clone(&upstream),
            Arc::clone(&ledger),
            closed.clone(),
            Arc::clone(&opens),
            rule_stop.clone(),
        );
        Box::pin(async move {
            start_with(
                upstream,
                ledger,
                closed,
                read_only,
                opens,
                Some(rule_stop),
                Tuning::default(),
            )
        })
    })
}

/// A preview listener for a destination on this machine, for a project
/// that runs here and has no SSH connection. Only a loopback destination
/// (127.0.0.0/8, `::1`, `localhost`) is accepted.
///
/// # Errors
///
/// [`TunnelError`] when the destination is not loopback or the listener
/// cannot bind.
pub async fn start_local_preview(
    to: &Destination,
    read_only: bool,
) -> Result<PreviewListener, TunnelError> {
    let host = to.host.as_str();
    let loopback = host.eq_ignore_ascii_case("localhost")
        || host
            .trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback());
    if !loopback {
        return Err(TunnelError::BindPermission {
            address: format!("{host}: a preview on this machine reaches loopback only"),
        });
    }
    let upstream = Arc::new(TcpUpstream {
        host: host.trim_matches(['[', ']']).to_owned(),
        port: to.port(),
    });
    // Held by the listener's tasks, so it never reports a closed connection.
    let (closed_tx, closed) = watch::channel(false);
    let listener = start_with(
        upstream,
        Arc::new(Ledger::new(crate::pipe::BUDGET, crate::pipe::STALL)),
        closed,
        read_only,
        Arc::new(Semaphore::new(MAX_PENDING_OPENS)),
        None,
        Tuning::default(),
    )?;
    tokio::spawn({
        let mut status = listener.watch();
        async move {
            // Keeps the sender alive as long as the status can still change.
            while status.changed().await.is_ok() {}
            drop(closed_tx);
        }
    });
    Ok(listener)
}

struct Shared {
    upstream: Arc<dyn Upstream>,
    port: u16,
    read_only: bool,
    tuning: Tuning,
    /// Opens in flight. A permit is held until the open has answered and
    /// what it opened is closed or handed to a connection.
    opens: Arc<Semaphore>,
    /// Set when an open stayed unanswered past the upper bound: the
    /// listener closes.
    dead: watch::Sender<bool>,
    ledger: Arc<Ledger>,
    slots: Arc<Semaphore>,
    status: Arc<watch::Sender<PreviewStatus>>,
    stop: watch::Receiver<()>,
    closed: watch::Receiver<bool>,
    /// Held by every task; `finished` closes with the last, so the port is
    /// free.
    _finished: Arc<watch::Sender<()>>,
}

struct Slot {
    _permit: OwnedSemaphorePermit,
    status: Arc<watch::Sender<PreviewStatus>>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.status.send_modify(|s| s.open -= 1);
    }
}

impl Shared {
    fn take_slot(&self) -> Option<Slot> {
        let permit = Arc::clone(&self.slots).try_acquire_owned().ok()?;
        self.status.send_modify(|s| s.open += 1);
        Some(Slot {
            _permit: permit,
            status: Arc::clone(&self.status),
        })
    }

    /// Resolves when the listener should stop: its handle dropped, or the
    /// connection ended.
    async fn ended(&self) {
        let mut stop = self.stop.clone();
        let mut closed = self.closed.clone();
        let mut dead = self.dead.subscribe();
        tokio::select! {
            _ = dead.wait_for(|dead| *dead) => {}
            _ = stop.changed() => {}
            _ = closed.wait_for(|closed| *closed) => {}
        }
    }

    fn refused(&self, stop: &Stop) {
        crate::pipe::count_refusal(&self.status, stop);
    }

    fn failed(&self, failure: PreviewFailure) {
        self.status.send_modify(|s| s.failure = Some(failure));
    }
}

/// Binds 127.0.0.1 on a port the OS picks and serves it. One address only:
/// no `::1`, so no second origin for the page.
#[cfg(test)]
fn start(
    upstream: Arc<dyn Upstream>,
    ledger: Arc<Ledger>,
    closed: watch::Receiver<bool>,
    read_only: bool,
) -> Result<PreviewListener, TunnelError> {
    let opens = Arc::new(Semaphore::new(MAX_PENDING_OPENS));
    start_with(
        upstream,
        ledger,
        closed,
        read_only,
        opens,
        None,
        Tuning::default(),
    )
}

/// Binds and serves. `opens` is the budget of upstream opens in flight, one
/// per SSH connection and so shared by every listener on it. `rule_stop` is
/// the stop signal of the rule instance the preview belongs to, when there
/// is one.
fn start_with(
    upstream: Arc<dyn Upstream>,
    ledger: Arc<Ledger>,
    closed: watch::Receiver<bool>,
    read_only: bool,
    opens: Arc<Semaphore>,
    rule_stop: Option<watch::Receiver<()>>,
    tuning: Tuning,
) -> Result<PreviewListener, TunnelError> {
    // A rule instance that already stopped has nothing to preview.
    if rule_stop
        .as_ref()
        .is_some_and(|stop| stop.has_changed().is_err())
    {
        return Err(TunnelError::Closed);
    }
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, 0));
    let listener = bind_one(address).map_err(|source| bind_error(address, source))?;
    let port = listener
        .local_addr()
        .map_err(|source| bind_error(address, source))?
        .port();
    // What the listener and its connections watch. It closes when the
    // handle is dropped or the rule instance stops, whichever is first.
    let (stop_tx, handle_stop) = watch::channel(());
    let (inner_tx, stop) = watch::channel(());
    let (status_tx, status) = watch::channel(PreviewStatus::default());
    let (finished_tx, finished) = watch::channel(());
    let shared = Arc::new(Shared {
        upstream,
        port,
        read_only,
        tuning,
        opens,
        dead: watch::Sender::new(false),
        ledger,
        slots: Arc::new(Semaphore::new(MAX_OPEN)),
        status: Arc::new(status_tx),
        stop,
        closed,
        _finished: Arc::new(finished_tx),
    });
    tokio::spawn(follow_stops(
        Arc::clone(&shared),
        handle_stop,
        rule_stop,
        inner_tx,
    ));
    tokio::spawn(accept_loop(shared, listener));
    Ok(PreviewListener::new(port, status, stop_tx, finished))
}

/// Ends the listener and every connection when its handle is dropped or its
/// rule instance stops. The rule ending is a terminal state the app retires
/// the view on, whatever opens are outstanding.
async fn follow_stops(
    shared: Arc<Shared>,
    mut handle_stop: watch::Receiver<()>,
    rule_stop: Option<watch::Receiver<()>>,
    inner: watch::Sender<()>,
) {
    let rule_ended = async {
        match rule_stop {
            // The sender is only ever dropped, never sent on.
            Some(mut rule) => while rule.changed().await.is_ok() {},
            None => std::future::pending().await,
        }
    };
    tokio::select! {
        _ = handle_stop.changed() => {}
        () = rule_ended => {
            shared.failed(PreviewFailure::TunnelNotRunning);
            shared.status.send_modify(|s| s.ended = true);
        }
    }
    drop(inner);
}

async fn accept_loop(shared: Arc<Shared>, listener: tokio::net::TcpListener) {
    loop {
        let accepted = tokio::select! {
            biased;
            () = shared.ended() => {
                if *shared.closed.borrow() {
                    shared.failed(PreviewFailure::TunnelNotRunning);
                }
                // Terminal: whoever watches retires the view on this
                // listener, whatever opens are still outstanding.
                shared.status.send_modify(|s| s.ended = true);
                return;
            }
            accepted = listener.accept() => accepted,
        };
        match accepted {
            Ok((socket, peer)) => {
                // The slot is taken here, before a task exists, so sockets
                // waiting to be scheduled cannot pass the cap. At the limit
                // the socket closes at once.
                if let Some(slot) = shared.take_slot() {
                    tokio::spawn(serve(Arc::clone(&shared), socket, peer, slot));
                }
            }
            Err(error) => {
                debug!(%error, "a preview accept failed");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

/// One service probe with the same ownership as a preview's open: the open
/// runs on a task of its own, which a caller's time limit cannot drop, and
/// closes what it opened whether or not anyone still waits. The permit,
/// from `budget`, is held until the channel is closed, and a probe past
/// the budget fails at once instead of queueing.
pub(crate) async fn owned_probe<C: Send + 'static>(
    budget: Arc<Semaphore>,
    open: BoxFuture<'static, Result<C, String>>,
    close: fn(C) -> BoxFuture<'static, ()>,
) -> Result<(), String> {
    let permit = budget
        .try_acquire_owned()
        .map_err(|_| "too many probes are waiting for the service".to_owned())?;
    let (done, answer) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let result = match open.await {
            Ok(opened) => {
                close(opened).await;
                Ok(())
            }
            Err(cause) => Err(cause),
        };
        // Nobody waiting any more is fine: the channel is already closed.
        let _ = done.send(result);
        drop(permit);
    });
    answer
        .await
        .map_err(|_| "the probe ended without an answer".to_owned())?
}

/// A channel opened for a connection, and the permit of its open. It is
/// closed on drop unless taken, so a result queued for a receiver that left
/// is not left behind. The permit comes back once the channel is closed or
/// handed over by [`Guarded::take`].
struct Guarded {
    remote: Option<Remote>,
    permit: Option<OwnedSemaphorePermit>,
}

impl Guarded {
    /// Hands the channel over and releases the permit.
    fn take(mut self) -> Option<Remote> {
        self.permit.take();
        self.remote.take()
    }
}

impl Drop for Guarded {
    fn drop(&mut self) {
        let (Some(remote), permit) = (self.remote.take(), self.permit.take()) else {
            return;
        };
        let close = async move {
            remote.close().await;
            drop(permit);
        };
        // With no runtime to close on, dropping the channel is all there is.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(close);
        }
    }
}

/// Opens the upstream on a task of its own and waits for its answer. The
/// task keeps the open until the SSH library answers, whatever the waiter
/// does: an answer nobody receives is closed, and an open that stays
/// unanswered past the upper bound takes the listener down. The permit,
/// from the connection's budget, comes back only once the open has
/// answered and what it opened is closed or handed over. `None` when the
/// task panicked.
async fn open_owned(
    shared: Arc<Shared>,
    peer: SocketAddr,
    permit: OwnedSemaphorePermit,
) -> Option<Result<Remote, PreviewFailure>> {
    let (done, answer) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let upstream = Arc::clone(&shared.upstream);
        let mut open = std::pin::pin!(upstream.open(peer));
        let opened = tokio::select! {
            opened = &mut open => opened,
            () = tokio::time::sleep(shared.tuning.open_upper) => {
                // Not dropped: the library may still confirm it. The
                // listener closes, and this task waits for the answer.
                shared.failed(PreviewFailure::ServiceNotResponding(format!(
                    "an open had no answer in {} s; the preview closed",
                    shared.tuning.open_upper.as_secs()
                )));
                shared.dead.send_replace(true);
                open.await
            }
        };
        // A sent result is only queued. If its receiver is dropped before
        // it reads, dropping the queue drops the guard, which closes.
        let _ = done.send(match opened {
            Ok(remote) => Ok(Guarded {
                remote: Some(remote),
                permit: Some(permit),
            }),
            Err(failure) => {
                drop(permit);
                Err(failure)
            }
        });
    });
    match answer.await.ok()? {
        Ok(guarded) => guarded.take().map(Ok),
        Err(failure) => Some(Err(failure)),
    }
}

/// What reading the first head of a connection came to.
enum First {
    /// The head passed: send these, then relay. `stop` is set when the same
    /// read also held a byte that ends the connection.
    Pass(Vec<Bytes>, Option<Stop>),
    Refused(Stop),
    /// The page left, or sent nothing in time.
    Gone,
}

async fn first_head(socket: &mut TcpStream, gate: &Mutex<HeadGate>) -> First {
    let deadline = tokio::time::Instant::now() + HEAD_TIMEOUT;
    let mut buffer = BytesMut::with_capacity(16 * 1024);
    loop {
        buffer.reserve(16 * 1024);
        let read = match tokio::time::timeout_at(deadline, socket.read_buf(&mut buffer)).await {
            Ok(Ok(n)) if n > 0 => n,
            Ok(_) => return First::Gone,
            Err(_) => {
                return First::Refused(Stop {
                    class: Some(RefusalClass::Timeout),
                    reply: None,
                    host: None,
                });
            }
        };
        debug_assert!(read > 0);
        let bytes = buffer.split().freeze();
        let fed = gate
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .feed(&bytes);
        let pieces: Vec<Bytes> = fed
            .send
            .into_iter()
            .map(|piece| match piece {
                Piece::Held(held) => Bytes::from(held),
                Piece::Input(range) => bytes.slice(range),
            })
            .collect();
        if !pieces.is_empty() {
            return First::Pass(pieces, fed.stop);
        }
        if let Some(stop) = fed.stop {
            return First::Refused(stop);
        }
    }
}

async fn serve(shared: Arc<Shared>, mut socket: TcpStream, peer: SocketAddr, _slot: Slot) {
    let _ = socket.set_nodelay(true);
    let gate = Arc::new(Mutex::new(HeadGate::new(HeadPolicy {
        port: shared.port,
        read_only: shared.read_only,
    })));
    let first = tokio::select! {
        first = first_head(&mut socket, &gate) => first,
        () = shared.ended() => return,
    };
    let (initial, pending) = match first {
        First::Pass(pieces, pending) => (pieces, pending),
        First::Gone => return,
        First::Refused(stop) => {
            shared.refused(&stop);
            if let Some(reply) = &stop.reply {
                use tokio::io::AsyncWriteExt;
                let _ = tokio::time::timeout(Duration::from_secs(2), async {
                    let _ = socket.write_all(reply).await;
                    let _ = socket.shutdown().await;
                })
                .await;
            }
            return;
        }
    };
    // Only now does the host hear of this connection.
    let Ok(permit) = Arc::clone(&shared.opens).try_acquire_owned() else {
        // Opens that never answered hold the cap: fail fast, not a queue.
        shared.failed(PreviewFailure::ServiceNotResponding(
            "too many opens are waiting for the service".to_owned(),
        ));
        return;
    };
    let answer = open_owned(Arc::clone(&shared), peer, permit);
    let opened = tokio::select! {
        opened = tokio::time::timeout(shared.tuning.open_deadline, answer) => opened,
        () = shared.ended() => return,
    };
    let remote = match opened {
        Err(_) => {
            // Only the wait ends. The worker keeps the open until it
            // answers, and closes what it opened.
            shared.failed(PreviewFailure::ServiceNotResponding(format!(
                "no answer in {} s",
                shared.tuning.open_deadline.as_secs()
            )));
            return;
        }
        Ok(None) => return,
        Ok(Some(opened)) => opened,
    };
    let remote = match remote {
        Ok(remote) => remote,
        Err(failure) => {
            debug!(?failure, "a preview connection could not reach its service");
            shared.failed(failure);
            return;
        }
    };
    let hooks = Hooks {
        gate,
        initial,
        pending,
        status: Arc::clone(&shared.status),
        activity: Arc::new(Activity::new()),
        linger: shared.tuning.linger,
    };
    let ledger = Arc::clone(&shared.ledger);
    let stop = shared.stop.clone();
    let result = match remote {
        Remote::Channel(channel) => {
            let (read, write) = channel.split();
            pipe_with(socket, read, write, ledger, stop, Some(hooks)).await
        }
        Remote::Tcp(stream) => {
            let (read, write) = tcp_halves(stream);
            pipe_with(socket, read, write, ledger, stop, Some(hooks)).await
        }
        #[cfg(test)]
        Remote::Probe(_) => return,
    };
    match result {
        Err(crate::pipe::PipeError::Tls) => shared.failed(PreviewFailure::TlsError),
        // A refusal was counted where it happened.
        Err(crate::pipe::PipeError::Refused(_)) | Ok(()) => {}
        Err(error) => debug!(%error, "a preview connection ended"),
    }
}

#[cfg(test)]
mod tests;
