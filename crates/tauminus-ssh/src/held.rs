// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A channel to a session holder on the host, as plain bytes both ways
//! (ADR 0053): to its socket, or to the helper that joins the socket to its
//! standard streams where the server allows no socket.
//!
//! russh's session loop waits while a channel's queue is full, which stops
//! every other channel of the connection. So the channel is always read at
//! once. A holder sends no more than its window and one screen with its
//! history before it hears back, and [`ROOM`] is more than that: who fills
//! it is no holder, and is cut off.

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use russh::client::Msg;
use russh::{Channel, ChannelMsg};
use tauminus_app::held::Duplex;
use tauminus_app::ports::{ConnectError, SocketError};
use tokio::io::{
    AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, DuplexStream, ReadBuf,
};
use tracing::debug;

use crate::connection::Connection;
use crate::protocol;

/// Bytes that came and were not read yet.
const ROOM: usize = 4 * 1024 * 1024;
const CHUNK: usize = 32 * 1024;

/// The near end. The connection stays open while this is held.
struct Bytes {
    pipe: DuplexStream,
    _connection: Arc<Connection>,
}

impl AsyncRead for Bytes {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        into: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.pipe).poll_read(cx, into)
    }
}

impl AsyncWrite for Bytes {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.pipe).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.pipe).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.pipe).poll_shutdown(cx)
    }
}

/// Connects to the socket at `path` on the host.
pub(crate) async fn socket(
    connection: Arc<Connection>,
    path: &str,
) -> Result<Box<dyn Duplex>, SocketError> {
    match connection
        .last()
        .channel_open_direct_streamlocal(path)
        .await
    {
        Ok(channel) => Ok(carry(channel, connection)),
        Err(russh::Error::ChannelOpenFailure(_)) => Err(SocketError::Refused),
        Err(error) => Err(SocketError::Failed(protocol(error))),
    }
}

/// Runs `command`, whose standard streams are the bytes.
pub(crate) async fn command(
    connection: Arc<Connection>,
    command: &str,
) -> Result<Box<dyn Duplex>, ConnectError> {
    let channel = connection.open_session_channel().await.map_err(protocol)?;
    channel.exec(false, command).await.map_err(protocol)?;
    Ok(carry(channel, connection))
}

fn carry(channel: Channel<Msg>, connection: Arc<Connection>) -> Box<dyn Duplex> {
    let (near, far) = tokio::io::duplex(ROOM);
    tokio::spawn(copy(channel, far));
    Box::new(Bytes {
        pipe: near,
        _connection: connection,
    })
}

/// What `work` gives without waiting.
async fn at_once<T>(work: impl Future<Output = T>) -> Option<T> {
    let mut work = std::pin::pin!(work);
    std::future::poll_fn(|cx| {
        Poll::Ready(match work.as_mut().poll(cx) {
            Poll::Ready(result) => Some(result),
            Poll::Pending => None,
        })
    })
    .await
}

/// Copies until either end is over.
async fn copy(channel: Channel<Msg>, far: DuplexStream) {
    let (mut from_host, to_host) = channel.split();
    let (mut from_app, mut to_app) = tokio::io::split(far);
    let down = async {
        while let Some(message) = from_host.wait().await {
            match message {
                ChannelMsg::Data { data } => {
                    // Room is there at once or the peer is no holder. A
                    // task's own budget must not look like a full pipe.
                    let written = tokio::task::unconstrained(to_app.write_all(&data));
                    match at_once(written).await {
                        Some(Ok(())) => {}
                        Some(Err(_)) => return,
                        None => {
                            debug!("a holder's channel sent more than it may");
                            return;
                        }
                    }
                }
                ChannelMsg::ExtendedData { data, .. } => {
                    debug!(
                        text = %String::from_utf8_lossy(&data[..data.len().min(300)]).trim(),
                        "the helper complained"
                    );
                }
                ChannelMsg::Eof | ChannelMsg::Close => return,
                _ => {}
            }
        }
    };
    let up = async {
        let mut buffer = vec![0; CHUNK];
        while let Ok(n @ 1..) = from_app.read(&mut buffer).await {
            if to_host.data_bytes(buffer[..n].to_vec()).await.is_err() {
                return;
            }
        }
    };
    tokio::select! {
        () = down => {}
        () = up => {}
    }
    let _ = to_host.close().await;
}
