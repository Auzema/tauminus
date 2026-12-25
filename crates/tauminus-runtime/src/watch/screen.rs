// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! v3 sends a checkpoint first and again after receiver lag. Each item is
//! independently typed; bytes and physical grid changes retain their order.
use super::*;
use tauminus_app::{DeviceSessionError, ScreenFrame, ScreenSnapshot};
use tauminus_domain::TerminalSize;
use tokio::sync::broadcast::error::RecvError;

const SNAPSHOT: u8 = 1;
const BYTES: u8 = 2;
const GRID: u8 = 3;
// Terminal frame: an authorized view cannot obtain a faithful checkpoint.
// No payload follows. An unauthorized connection receives no frame.
const UNAVAILABLE: u8 = 4;

#[derive(Debug)]
pub struct CheckpointUnavailable;

impl std::fmt::Display for CheckpointUnavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("screen checkpoint unavailable")
    }
}

impl std::error::Error for CheckpointUnavailable {}

fn unavailable() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, CheckpointUnavailable)
}

async fn subscription_error(
    out: &mut (impl AsyncWrite + Unpin),
    deadline: Duration,
    error: DeviceSessionError,
) -> io::Result<()> {
    match error {
        DeviceSessionError::Session(tauminus_app::SessionError::ScreenCheckpointUnavailable) => {
            timeout(deadline, async {
                out.write_u8(UNAVAILABLE).await?;
                out.flush().await
            })
            .await??;
            Err(unavailable())
        }
        _ => Err(denied()),
    }
}
// Bound allocations even with a malicious or damaged authenticated server.
const MAX_DUMP: usize = ScreenSnapshot::MAX_BYTES;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid watch screen frame")
}

pub(super) async fn serve(
    sessions: &Arc<SessionManager>,
    connection: u64,
    session: SessionId,
    mut out: impl AsyncWrite + Unpin,
    deadline: Duration,
) -> io::Result<()> {
    let (initial, mut view) = match sessions.attach_device_screen(connection, session) {
        Ok(subscription) => subscription,
        Err(error) => return subscription_error(&mut out, deadline, error).await,
    };
    timeout(deadline, snapshot(&mut out, &initial)).await??;
    loop {
        match timeout(deadline, view.next_frame()).await? {
            Ok(ScreenFrame::Bytes(bytes)) => {
                for chunk in bytes.chunks(RECENT_OUTPUT) {
                    timeout(deadline, async {
                        out.write_u8(BYTES).await?;
                        frame(&mut out, chunk).await
                    })
                    .await??;
                }
            }
            Ok(ScreenFrame::Grid(size)) => {
                timeout(deadline, async {
                    out.write_u8(GRID).await?;
                    write_size(&mut out, size).await?;
                    out.flush().await
                })
                .await??;
            }
            Err(DeviceSessionError::Output(RecvError::Lagged(_))) => {
                let current = match view.recover() {
                    Ok(snapshot) => snapshot,
                    Err(error) => return subscription_error(&mut out, deadline, error).await,
                };
                timeout(deadline, snapshot(&mut out, &current)).await??;
            }
            Err(DeviceSessionError::NotAuthorized) => return Err(denied()),
            Err(e) => return Err(io::Error::other(e)),
        }
    }
}

async fn write_size(out: &mut (impl AsyncWrite + Unpin), size: TerminalSize) -> io::Result<()> {
    out.write_u16(size.cols()).await?;
    out.write_u16(size.rows()).await
}

async fn read_size(input: &mut (impl AsyncRead + Unpin)) -> io::Result<TerminalSize> {
    TerminalSize::new(input.read_u16().await?, input.read_u16().await?).map_err(|_| invalid())
}

async fn snapshot(out: &mut (impl AsyncWrite + Unpin), screen: &ScreenSnapshot) -> io::Result<()> {
    if screen.contents.len() > MAX_DUMP || screen.utf8_prefix.len() > 3 {
        return Err(invalid());
    }
    out.write_u8(SNAPSHOT).await?;
    write_size(out, screen.size).await?;
    out.write_u8(u8::try_from(screen.utf8_prefix.len()).map_err(|_| invalid())?)
        .await?;
    out.write_all(&screen.utf8_prefix).await?;
    frame(out, screen.contents.as_bytes()).await
}

#[derive(Debug)]
pub enum WatchScreenFrame {
    /// Replace both buffers and the decoder's incomplete scalar.
    Snapshot(ScreenSnapshot),
    Bytes(Vec<u8>),
    Grid(TerminalSize),
}

/// A large checkpoint may take several idle intervals to arrive. Re-arm the
/// same timer each time the transport actually supplies bytes.
struct ProgressReader<'a, R> {
    input: &'a mut R,
    idle: std::pin::Pin<&'a mut tokio::time::Sleep>,
}

impl<R: AsyncRead + Unpin> AsyncRead for ProgressReader<'_, R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        use std::future::Future as _;
        use std::task::Poll;
        let this = self.get_mut();
        let before = buf.filled().len();
        match std::pin::Pin::new(&mut *this.input).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                if buf.filled().len() > before {
                    this.idle
                        .as_mut()
                        .reset(tokio::time::Instant::now() + IDLE_TIMEOUT);
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => this
                .idle
                .as_mut()
                .poll(cx)
                .map(|()| Err(io::ErrorKind::TimedOut.into())),
        }
    }
}

async fn read_item(input: &mut (impl AsyncRead + Unpin)) -> io::Result<WatchScreenFrame> {
    let mut idle = std::pin::pin!(tokio::time::sleep(IDLE_TIMEOUT));
    let mut reader = ProgressReader {
        input,
        idle: idle.as_mut(),
    };
    let input = &mut reader;
    match input.read_u8().await? {
        SNAPSHOT => {
            let size = read_size(input).await?;
            let count = input.read_u8().await?;
            if count > 3 {
                return Err(invalid());
            }
            let mut utf8_prefix = vec![0; usize::from(count)];
            input.read_exact(&mut utf8_prefix).await?;
            if !utf8_prefix.is_empty()
                && !std::str::from_utf8(&utf8_prefix)
                    .is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
            {
                return Err(invalid());
            }
            let len = input.read_u32().await? as usize;
            if len > MAX_DUMP {
                return Err(invalid());
            }
            let mut dump = Vec::new();
            (&mut *input)
                .take(len as u64)
                .read_to_end(&mut dump)
                .await?;
            if dump.len() != len {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            let contents = String::from_utf8(dump).map_err(|_| invalid())?;
            Ok(WatchScreenFrame::Snapshot(ScreenSnapshot {
                size,
                contents,
                utf8_prefix,
                above: None,
            }))
        }
        BYTES => Ok(WatchScreenFrame::Bytes(read_frame(input).await?)),
        GRID => Ok(WatchScreenFrame::Grid(read_size(input).await?)),
        UNAVAILABLE => Err(unavailable()),
        _ => Err(invalid()),
    }
}

/// Authenticated screen stream. Drop a partially read frame and reconnect to
/// the same host-issued target for a fresh checkpoint. An unavailable checkpoint
/// produces an `Unsupported` error with a `CheckpointUnavailable` cause.
#[derive(Debug)]
pub struct WatchScreen(tokio_rustls::client::TlsStream<TcpStream>);

impl WatchScreen {
    pub async fn connect(
        socket: TcpStream,
        host: ServerName<'static>,
        host_roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        target: WatchTarget,
    ) -> io::Result<(ScreenSnapshot, Self)> {
        let (first, stream) = open_screen(connect(
            socket,
            host,
            host_roots,
            chain,
            key,
            target,
            SCREEN_PROTOCOL,
        ))
        .await?;
        Ok((first, Self(stream)))
    }

    pub async fn next_frame(&mut self) -> io::Result<WatchScreenFrame> {
        read_item(&mut self.0).await
    }
}

async fn open_screen<R: AsyncRead + Unpin>(
    handshake: impl Future<Output = io::Result<R>>,
) -> io::Result<(ScreenSnapshot, R)> {
    let mut stream = timeout(HELLO_TIMEOUT, handshake).await??;
    let WatchScreenFrame::Snapshot(first) = read_item(&mut stream).await? else {
        return Err(invalid());
    };
    Ok((first, stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Instant, sleep};

    #[tokio::test(start_paused = true)]
    async fn checkpoint_makes_progress_after_the_handshake_deadline() {
        let (mut peer, stream) = tokio::io::duplex(256);
        let started = Instant::now();
        let send = tokio::spawn(async move {
            // Snapshot at 80 x 24, empty UTF-8 prefix and a four-byte dump.
            peer.write_all(&[SNAPSHOT, 0, 80, 0, 24, 0, 0, 0, 0, 4])
                .await
                .unwrap();
            for byte in b"grid" {
                sleep(IDLE_TIMEOUT / 2).await;
                peer.write_u8(*byte).await.unwrap();
            }
        });
        let (first, _) = open_screen(std::future::ready(Ok(stream))).await.unwrap();
        assert_eq!(first.contents, "grid");
        assert_eq!(first.size, TerminalSize::default());
        assert!(Instant::now() - started > IDLE_TIMEOUT);
        assert!(Instant::now() - started > HELLO_TIMEOUT);
        send.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_checkpoint_expires_from_its_last_byte() {
        let (mut peer, stream) = tokio::io::duplex(256);
        let started = Instant::now();
        peer.write_all(&[SNAPSHOT, 0, 80, 0, 24, 0, 0, 0, 0, 4])
            .await
            .unwrap();
        let send = tokio::spawn(async move {
            sleep(IDLE_TIMEOUT / 2).await;
            peer.write_all(b"g").await.unwrap();
            peer
        });
        let error = open_screen(std::future::ready(Ok(stream)))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let elapsed = Instant::now() - started;
        assert!(elapsed >= IDLE_TIMEOUT + IDLE_TIMEOUT / 2);
        assert!(elapsed < IDLE_TIMEOUT + IDLE_TIMEOUT / 2 + Duration::from_secs(1));
        drop(send.await.unwrap());
    }
    #[tokio::test]
    async fn unavailable_is_typed_at_initial_and_replacement_checkpoints() {
        for initial in [true, false] {
            let (mut host, mut peer) = tokio::io::duplex(256);
            let error = subscription_error(
                &mut host,
                IDLE_TIMEOUT,
                DeviceSessionError::Session(
                    tauminus_app::SessionError::ScreenCheckpointUnavailable,
                ),
            )
            .await
            .unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Unsupported);
            let result = if initial {
                open_screen(std::future::ready(Ok(peer))).await.unwrap_err()
            } else {
                read_item(&mut peer).await.unwrap_err()
            };
            assert!(result.get_ref().unwrap().is::<CheckpointUnavailable>());
        }
        let (mut host, mut peer) = tokio::io::duplex(256);
        let result = subscription_error(&mut host, IDLE_TIMEOUT, DeviceSessionError::NotAuthorized)
            .await
            .unwrap_err();
        assert_eq!(result.kind(), io::ErrorKind::PermissionDenied);
        drop(host);
        assert_eq!(
            peer.read_u8().await.unwrap_err().kind(),
            io::ErrorKind::UnexpectedEof
        );
    }
}
