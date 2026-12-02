// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Copies bytes both ways between a local socket and an SSH channel, for
//! forwarding.
//!
//! russh gives a channel's window back when data arrives, and its session
//! loop waits while the channel's queue is full. So a local peer that stops
//! reading would stall every channel on the connection: shells, SFTP, and
//! keepalives. The channel is therefore always read at once, into a buffer
//! of at most [`MAX_BUFFERED`] for this channel and a byte budget shared by
//! the whole connection. A peer that falls that far behind, or takes
//! nothing for [`STALL`], is reset; when the shared budget runs out, the
//! channel holding the most of it goes, not the one that asked last. The
//! session loop never waits on a local socket.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, watch};

/// Most bytes one forwarded connection may have waiting for its peer.
pub(crate) const MAX_BUFFERED: usize = 4 * 1024 * 1024;
/// Most bytes all forwarded connections on one SSH connection may have
/// waiting.
pub(crate) const BUDGET: usize = 64 * 1024 * 1024;
/// What one queued message costs at least, for its queue entry: without a
/// floor, a flood of tiny packets would hold memory the budget never saw.
const MESSAGE_COST: usize = 128;
/// How long a write to the peer may make no progress.
pub(crate) const STALL: Duration = Duration::from_secs(30);
/// How long a channel waits for the budget after it evicted a bigger
/// holder.
const EVICT_WAIT: Duration = Duration::from_secs(1);
/// Room kept for each read from the local peer.
const CHUNK: usize = 64 * 1024;

/// The byte budget one connection's forwarded channels share, and who
/// holds how much of it.
pub(crate) struct Ledger {
    budget: Arc<Semaphore>,
    /// How long a write to a peer may make no progress.
    stall: Duration,
    next: AtomicU64,
    holders: Mutex<Vec<Holder>>,
}

#[derive(Clone)]
struct Holder {
    id: u64,
    buffered: Arc<AtomicUsize>,
    evict: Arc<Notify>,
}

/// One channel's place in the ledger; leaving drops it from the list.
struct Member<'a> {
    ledger: &'a Ledger,
    holder: Holder,
}

impl Drop for Member<'_> {
    fn drop(&mut self) {
        self.ledger.lock().retain(|h| h.id != self.holder.id);
    }
}

impl Ledger {
    /// `budget` bytes shared, [`BUDGET`] normally; `stall` as [`STALL`].
    pub(crate) fn new(budget: usize, stall: Duration) -> Self {
        Self {
            budget: Arc::new(Semaphore::new(budget)),
            stall,
            next: AtomicU64::new(0),
            holders: Mutex::default(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Holder>> {
        self.holders.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn join(&self) -> Member<'_> {
        let holder = Holder {
            id: self.next.fetch_add(1, Ordering::Relaxed),
            buffered: Arc::new(AtomicUsize::new(0)),
            evict: Arc::new(Notify::new()),
        };
        self.lock().push(holder.clone());
        Member {
            ledger: self,
            holder,
        }
    }

    /// `cost` of the budget for `me`. When it has run out, the holder of
    /// the most is told to go, if that is someone holding more than `me`,
    /// and `me` waits a moment for what it frees. O(c) in the channels
    /// on the connection, only when the budget is out.
    async fn take(&self, me: &Holder, cost: u32) -> Result<OwnedSemaphorePermit, PipeError> {
        if let Ok(permit) = Arc::clone(&self.budget).try_acquire_many_owned(cost) {
            return Ok(permit);
        }
        let mine = me.buffered.load(Ordering::Relaxed);
        let victim = self
            .lock()
            .iter()
            .max_by_key(|h| h.buffered.load(Ordering::Relaxed))
            .filter(|h| h.id != me.id && h.buffered.load(Ordering::Relaxed) > mine)
            .map(|h| Arc::clone(&h.evict));
        let Some(victim) = victim else {
            return Err(PipeError::Budget);
        };
        victim.notify_one();
        match tokio::time::timeout(
            EVICT_WAIT,
            Arc::clone(&self.budget).acquire_many_owned(cost),
        )
        .await
        {
            Ok(Ok(permit)) => Ok(permit),
            _ => Err(PipeError::Budget),
        }
    }
}

impl PipeError {
    /// True when the peer was reset for falling behind or stalling.
    pub(crate) fn reset_peer(&self) -> bool {
        matches!(
            self,
            Self::Behind | Self::Budget | Self::Evicted | Self::Stalled
        )
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum PipeError {
    #[error("the local peer fell more than {} MiB behind", MAX_BUFFERED / (1024 * 1024))]
    Behind,
    #[error("the connection's forwards hold all the memory they may")]
    Budget,
    #[error("another connection needed the memory this one held unread")]
    Evicted,
    #[error("the local peer took nothing for too long")]
    Stalled,
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Ssh(#[from] russh::Error),
    /// The server closed the channel; not a failure, but it ends both ways.
    #[error("the channel closed")]
    Closed,
    /// A preview's head rules ended the connection.
    #[error("the request was refused")]
    Refused(tauminus_domain::Stop),
    /// The service answered a plain request with TLS.
    #[error("the service answered with TLS")]
    Tls,
}

/// The far end's side of a pipe that is read: SSH channel messages, or a
/// TCP stream's bytes as the same messages.
pub(crate) trait RemoteRead: Send {
    fn wait(&mut self) -> impl Future<Output = Option<ChannelMsg>> + Send;
}

/// The far end's side of a pipe that is written.
pub(crate) trait RemoteWrite: Send {
    fn data(&mut self, bytes: bytes::Bytes) -> impl Future<Output = Result<(), PipeError>> + Send;
    fn eof(&mut self) -> impl Future<Output = Result<(), PipeError>> + Send;
    fn close(&mut self) -> impl Future<Output = ()> + Send;
}

impl RemoteRead for russh::ChannelReadHalf {
    async fn wait(&mut self) -> Option<ChannelMsg> {
        russh::ChannelReadHalf::wait(self).await
    }
}

impl RemoteWrite for russh::ChannelWriteHalf<Msg> {
    async fn data(&mut self, bytes: bytes::Bytes) -> Result<(), PipeError> {
        Ok(self.data_bytes(bytes).await?)
    }

    async fn eof(&mut self) -> Result<(), PipeError> {
        Ok(russh::ChannelWriteHalf::eof(self).await?)
    }

    async fn close(&mut self) {
        let _ = russh::ChannelWriteHalf::close(self).await;
    }
}

/// A TCP stream read as channel messages: data, then EOF, then close.
pub(crate) struct TcpRead {
    half: tokio::net::tcp::OwnedReadHalf,
    state: u8,
}

/// A TCP stream written as a channel is.
pub(crate) struct TcpWrite(tokio::net::tcp::OwnedWriteHalf);

/// Splits a TCP stream into the two halves of a [`RemoteRead`] and
/// [`RemoteWrite`].
pub(crate) fn tcp_halves(stream: TcpStream) -> (TcpRead, TcpWrite) {
    let (read, write) = stream.into_split();
    (
        TcpRead {
            half: read,
            state: 0,
        },
        TcpWrite(write),
    )
}

impl RemoteRead for TcpRead {
    async fn wait(&mut self) -> Option<ChannelMsg> {
        match self.state {
            0 => {
                let mut buffer = bytes::BytesMut::with_capacity(CHUNK);
                match self.half.read_buf(&mut buffer).await {
                    Ok(n) if n > 0 => Some(ChannelMsg::Data {
                        data: buffer.freeze(),
                    }),
                    _ => {
                        self.state = 1;
                        Some(ChannelMsg::Eof)
                    }
                }
            }
            1 => {
                self.state = 2;
                Some(ChannelMsg::Close)
            }
            _ => None,
        }
    }
}

impl RemoteWrite for TcpWrite {
    async fn data(&mut self, bytes: bytes::Bytes) -> Result<(), PipeError> {
        Ok(self.0.write_all(&bytes).await?)
    }

    async fn eof(&mut self) -> Result<(), PipeError> {
        Ok(self.0.shutdown().await?)
    }

    async fn close(&mut self) {
        let _ = self.0.shutdown().await;
    }
}

/// How long a preview connection may go without a complete request head.
pub(crate) const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a preview connection may sit between requests with no bytes
/// in either direction.
pub(crate) const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

/// When a connection last moved bytes in either direction, in milliseconds
/// since it started.
pub(crate) struct Activity {
    started: tokio::time::Instant,
    last: AtomicU64,
}

impl Activity {
    pub(crate) fn new() -> Self {
        Self {
            started: tokio::time::Instant::now(),
            last: AtomicU64::new(0),
        }
    }

    fn touch(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last.fetch_max(ms, Ordering::Relaxed);
    }

    fn last(&self) -> tokio::time::Instant {
        self.started + Duration::from_millis(self.last.load(Ordering::Relaxed))
    }
}

/// What a preview connection adds to a pipe (ADR 0046): the head rules on
/// what the page sends, a look at the first reply, and the limits on a
/// peer that sends nothing.
pub(crate) struct Hooks {
    pub(crate) gate: Arc<Mutex<tauminus_domain::HeadGate>>,
    /// Bytes the gate already passed, to send before anything else.
    pub(crate) initial: Vec<bytes::Bytes>,
    /// What ended the connection in the same read that held the first
    /// head: refused once `initial` is sent.
    pub(crate) pending: Option<tauminus_domain::Stop>,
    pub(crate) status: Arc<watch::Sender<tauminus_app::PreviewStatus>>,
    pub(crate) activity: Arc<Activity>,
    /// How long the host may keep answering after the page's bytes were
    /// refused: [`REFUSED_LINGER`].
    pub(crate) linger: Duration,
}

impl Hooks {
    fn gate(&self) -> std::sync::MutexGuard<'_, tauminus_domain::HeadGate> {
        self.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Runs until both sides have finished, either side fails, or `stop`
/// changes or closes. Half-closes pass through: EOF from the peer becomes
/// channel EOF, and channel EOF shuts the peer's write side. A peer closed
/// for falling behind gets a reset, not a FIN, so it cannot take the bytes
/// it got for the whole stream.
pub(crate) async fn pipe(
    peer: TcpStream,
    channel: Channel<Msg>,
    ledger: Arc<Ledger>,
    stop: watch::Receiver<()>,
) -> Result<(), PipeError> {
    let (from_server, to_server) = channel.split();
    pipe_with(peer, from_server, to_server, ledger, stop, None).await
}

/// [`pipe`] over any far end, with the preview hooks when given.
pub(crate) async fn pipe_with<R: RemoteRead, W: RemoteWrite>(
    mut peer: TcpStream,
    from_server: R,
    to_server: W,
    ledger: Arc<Ledger>,
    mut stop: watch::Receiver<()>,
    hooks: Option<Hooks>,
) -> Result<(), PipeError> {
    let result = run(
        &mut peer,
        from_server,
        to_server,
        &ledger,
        &mut stop,
        hooks.as_ref(),
    )
    .await;
    if result.as_ref().is_err_and(PipeError::reset_peer) {
        let _ = peer.set_zero_linger();
    }
    result
}

async fn run<R: RemoteRead, W: RemoteWrite>(
    peer: &mut TcpStream,
    mut from_server: R,
    mut to_server: W,
    ledger: &Ledger,
    stop: &mut watch::Receiver<()>,
    hooks: Option<&Hooks>,
) -> Result<(), PipeError> {
    let member = ledger.join();
    let me = &member.holder;
    let (mut from_peer, mut to_peer) = peer.split();
    let up = up_loop(&mut from_peer, &mut to_server, hooks);
    // One task reads the channel and writes the peer, picking whichever is
    // ready: no hand-off between tasks per packet. Unbiased, so neither
    // side starves the other.
    let down = async {
        let mut queue: VecDeque<(bytes::Bytes, OwnedSemaphorePermit, usize)> = VecDeque::new();
        let mut eof = false;
        let mut closed = false;
        let stall = tokio::time::sleep(ledger.stall);
        tokio::pin!(stall);
        loop {
            if queue.is_empty() {
                if eof {
                    let _ = to_peer.shutdown().await;
                    eof = false;
                }
                if closed {
                    return Err::<(), _>(PipeError::Closed);
                }
            }
            let pending = !queue.is_empty();
            tokio::select! {
                message = from_server.wait(), if !closed => match message {
                    // Empty data carries nothing; a second EOF means nothing.
                    Some(ChannelMsg::Data { data }) if data.is_empty() => {}
                    Some(ChannelMsg::Data { data }) => {
                        if let Some(hooks) = hooks {
                            hooks.activity.touch();
                            if hooks.gate().upstream(&data) == tauminus_domain::Reply::Tls {
                                return Err(PipeError::Tls);
                            }
                            hooks.status.send_if_modified(|s| s.failure.take().is_some());
                        }
                        let cost = data.len().max(MESSAGE_COST);
                        if me.buffered.fetch_add(cost, Ordering::Relaxed) + cost > MAX_BUFFERED {
                            return Err(PipeError::Behind);
                        }
                        let permit = ledger
                            .take(me, u32::try_from(cost).unwrap_or(u32::MAX))
                            .await?;
                        if queue.is_empty() {
                            stall.as_mut().reset(tokio::time::Instant::now() + ledger.stall);
                        }
                        queue.push_back((data, permit, cost));
                    }
                    Some(ChannelMsg::Eof) => eof = true,
                    Some(ChannelMsg::Close) | None => closed = true,
                    Some(_) => {}
                },
                written = write_some(&mut to_peer, &queue), if pending => {
                    let mut written = written?;
                    if written == 0 {
                        return Err(std::io::Error::from(std::io::ErrorKind::WriteZero).into());
                    }
                    stall.as_mut().reset(tokio::time::Instant::now() + ledger.stall);
                    while written > 0 {
                        let front = queue.front_mut().expect("what was written was queued");
                        if written >= front.0.len() {
                            written -= front.0.len();
                            let (_, permit, cost) = queue.pop_front().expect("front exists");
                            me.buffered.fetch_sub(cost, Ordering::Relaxed);
                            drop(permit);
                        } else {
                            bytes::Buf::advance(&mut front.0, written);
                            written = 0;
                        }
                    }
                }
                () = &mut stall, if pending => return Err(PipeError::Stalled),
            }
        }
    };
    let result = tokio::select! {
        result = async { tokio::try_join!(up, down).map(|_| ()) } => result,
        _ = stop.changed() => Ok(()),
        () = me.evict.notified() => Err(PipeError::Evicted),
    };
    to_server.close().await;
    match result {
        Err(PipeError::Closed) => Ok(()),
        other => other,
    }
}

/// The page's bytes to the far end, through the head rules when there are
/// any.
async fn up_loop<W: RemoteWrite>(
    from_peer: &mut tokio::net::tcp::ReadHalf<'_>,
    to_server: &mut W,
    hooks: Option<&Hooks>,
) -> Result<(), PipeError> {
    if let Some(hooks) = hooks {
        for first in &hooks.initial {
            to_server.data(first.clone()).await?;
        }
        if let Some(stop) = &hooks.pending {
            return refused(hooks, to_server, stop.clone()).await;
        }
    }
    // The head limit runs from the first byte of a head, or from the
    // start of the connection while nothing was sent.
    let mut head_since = tokio::time::Instant::now();
    // Read straight into owned bytes that russh slices into packets
    // without copying them again.
    let mut buffer = bytes::BytesMut::with_capacity(CHUNK);
    loop {
        buffer.reserve(CHUNK);
        // A head that starts with these bytes starts its clock.
        let fresh = hooks.is_some_and(|h| !h.gate().head_pending());
        let read = match hooks.and_then(|h| limit(h, head_since)) {
            None => from_peer.read_buf(&mut buffer).await?,
            Some((deadline, class)) => {
                let Ok(read) =
                    tokio::time::timeout_at(deadline, from_peer.read_buf(&mut buffer)).await
                else {
                    // The other direction may have moved bytes since.
                    if class == Limit::Idle
                        && hooks.is_some_and(|h| {
                            h.activity.last() + IDLE_TIMEOUT > tokio::time::Instant::now()
                        })
                    {
                        continue;
                    }
                    let stop = timed_out();
                    count_refusal(&hooks.expect("limits come from hooks").status, &stop);
                    return Err(PipeError::Refused(stop));
                };
                read?
            }
        };
        if read == 0 {
            to_server.eof().await?;
            return Ok(());
        }
        let Some(hooks) = hooks else {
            to_server.data(buffer.split().freeze()).await?;
            continue;
        };
        hooks.activity.touch();
        let bytes = buffer.split().freeze();
        let fed = hooks.gate().feed(&bytes);
        for piece in fed.send {
            let piece = match piece {
                tauminus_domain::Piece::Held(held) => bytes::Bytes::from(held),
                tauminus_domain::Piece::Input(range) => bytes.slice(range),
            };
            to_server.data(piece).await?;
        }
        if let Some(stop) = fed.stop {
            return refused(hooks, to_server, stop).await;
        }
        if fresh {
            head_since = tokio::time::Instant::now();
        }
    }
}

/// How long the host may take to finish answering what it was sent before
/// the page's next bytes were refused.
pub(crate) const REFUSED_LINGER: Duration = Duration::from_secs(30);

/// Counts a refusal in the preview's status.
pub(crate) fn count_refusal(
    status: &watch::Sender<tauminus_app::PreviewStatus>,
    stop: &tauminus_domain::Stop,
) {
    status.send_modify(|s| {
        if let Some(class) = stop.class {
            s.refused[class.index()] += 1;
        }
        if let Some(host) = &stop.host {
            s.last_host = Some(host.clone());
        }
    });
}

/// The page sent bytes the gate refuses, after earlier bytes went to the
/// host. No reply is inserted, since the host may be answering the earlier
/// request. The host gets EOF, so it finishes that answer and closes, and
/// the connection ends with it, or after `Hooks::linger`.
async fn refused<W: RemoteWrite>(
    hooks: &Hooks,
    to_server: &mut W,
    stop: tauminus_domain::Stop,
) -> Result<(), PipeError> {
    count_refusal(&hooks.status, &stop);
    to_server.eof().await?;
    tokio::time::sleep(hooks.linger).await;
    // Ends the combined relay, which would otherwise wait on a host that
    // never answers or closes.
    Err(PipeError::Refused(stop))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Limit {
    Head,
    Idle,
}

/// The time the next read from the page may take, if the gate limits it:
/// 10 s from the first byte of a head, 120 s between requests. A body, an
/// upgraded connection and an upgrade waiting for its answer have none.
fn limit(hooks: &Hooks, head_since: tokio::time::Instant) -> Option<(tokio::time::Instant, Limit)> {
    let gate = hooks.gate();
    if !gate.collecting_head() {
        None
    } else if gate.between_requests() {
        Some((hooks.activity.last() + IDLE_TIMEOUT, Limit::Idle))
    } else {
        Some((head_since + HEAD_TIMEOUT, Limit::Head))
    }
}

fn timed_out() -> tauminus_domain::Stop {
    tauminus_domain::Stop {
        class: Some(tauminus_domain::RefusalClass::Timeout),
        reply: None,
        host: None,
    }
}

/// Writes the front of `queue`, up to 16 packets in one call.
async fn write_some(
    to_peer: &mut tokio::net::tcp::WriteHalf<'_>,
    queue: &VecDeque<(bytes::Bytes, OwnedSemaphorePermit, usize)>,
) -> std::io::Result<usize> {
    let slices: Vec<std::io::IoSlice<'_>> = queue
        .iter()
        .take(16)
        .map(|(data, ..)| std::io::IoSlice::new(data))
        .collect();
    to_peer.write_vectored(&slices).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ledger(budget: usize) -> Ledger {
        Ledger::new(budget, STALL)
    }

    #[tokio::test]
    async fn out_of_budget_the_biggest_holder_is_told_to_go_and_the_asker_waits() {
        let ledger = ledger(1000);
        let big = ledger.join();
        let small = ledger.join();
        let held = ledger.take(&big.holder, 900).await.unwrap();
        big.holder.buffered.store(900, Ordering::Relaxed);
        small.holder.buffered.store(100, Ordering::Relaxed);
        let asked = ledger.take(&small.holder, 300);
        tokio::pin!(asked);
        // Not yet: the big one has to let go first.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), &mut asked)
                .await
                .is_err()
        );
        tokio::time::timeout(Duration::from_millis(50), big.holder.evict.notified())
            .await
            .expect("the biggest holder was told");
        drop(held);
        assert!(asked.await.is_ok(), "and the asker got what it freed");
    }

    #[tokio::test]
    async fn the_biggest_holder_asking_is_refused_at_once() {
        let ledger = ledger(1000);
        let big = ledger.join();
        let small = ledger.join();
        let _held = ledger.take(&big.holder, 900).await.unwrap();
        big.holder.buffered.store(900, Ordering::Relaxed);
        small.holder.buffered.store(100, Ordering::Relaxed);
        let started = tokio::time::Instant::now();
        assert!(matches!(
            ledger.take(&big.holder, 300).await,
            Err(PipeError::Budget)
        ));
        assert!(started.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn a_holder_that_frees_nothing_fails_the_asker_after_the_wait() {
        let ledger = ledger(1000);
        let big = ledger.join();
        let small = ledger.join();
        let _held = ledger.take(&big.holder, 1000).await.unwrap();
        big.holder.buffered.store(1000, Ordering::Relaxed);
        assert!(matches!(
            ledger.take(&small.holder, 1).await,
            Err(PipeError::Budget)
        ));
    }

    #[tokio::test]
    async fn leaving_drops_a_member_from_the_list() {
        let ledger = ledger(1000);
        let first = ledger.join();
        let second = ledger.join();
        assert_eq!(ledger.lock().len(), 2);
        drop(first);
        assert_eq!(ledger.lock().len(), 1);
        drop(second);
        assert_eq!(ledger.lock().len(), 0);
    }
}
