// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncReadExt, copy, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::timeout;

/// A loopback SSH link whose original connection forwards only the granted
/// number of downstream bytes. A replacement connection runs at full speed.
pub(super) struct DownloadLink {
    listener: Arc<TcpListener>,
    sshd: u16,
    windows: mpsc::UnboundedSender<u64>,
    held: mpsc::UnboundedReceiver<()>,
    relay: JoinHandle<()>,
}

impl DownloadLink {
    pub(super) async fn start(sshd: u16) -> Self {
        let listener = Arc::new(TcpListener::bind(("127.0.0.1", 0)).await.unwrap());
        let first = Arc::clone(&listener);
        let (windows, mut grants) = mpsc::unbounded_channel();
        let (reached, held) = mpsc::unbounded_channel();
        let relay = tokio::spawn(async move {
            let (mut client, _) = first.accept().await.unwrap();
            let mut server = TcpStream::connect(("127.0.0.1", sshd)).await.unwrap();
            let (mut from_client, mut to_client) = client.split();
            let (mut from_server, mut to_server) = server.split();
            tokio::select! {
                _ = copy(&mut from_client, &mut to_server) => {}
                () = async {
                    while let Some(bytes) = grants.recv().await {
                        let sent = copy(&mut (&mut from_server).take(bytes), &mut to_client)
                            .await
                            .expect("forward original SSH replies");
                        assert_eq!(sent, bytes, "original connection closed before the gate");
                        reached.send(()).unwrap();
                    }
                } => {}
            }
        });
        Self {
            listener,
            sshd,
            windows,
            held,
            relay,
        }
    }

    pub(super) fn port(&self) -> u16 {
        self.listener.local_addr().unwrap().port()
    }

    pub(super) fn forward(&self, bytes: u64) {
        self.windows.send(bytes).unwrap();
    }

    pub(super) async fn wait_until_held(&mut self) {
        timeout(Duration::from_secs(60), self.held.recv())
            .await
            .expect("download reached the wire limit in time")
            .expect("original connection reached the wire limit");
    }

    pub(super) fn disconnect(&self) {
        self.relay.abort();
    }

    /// The failed attempt has returned by the time the queue dials again.
    /// Inspect its saved bytes before forwarding any reply to the new dial.
    pub(super) async fn reconnect<T>(&mut self, inspect: impl FnOnce() -> T) -> T {
        let (mut client, _) = timeout(Duration::from_secs(60), self.listener.accept())
            .await
            .expect("queue opened a replacement SSH connection")
            .unwrap();
        let saved = inspect();
        let mut server = TcpStream::connect(("127.0.0.1", self.sshd)).await.unwrap();
        self.relay = tokio::spawn(async move {
            let _ = copy_bidirectional(&mut client, &mut server).await;
        });
        saved
    }
}

impl Drop for DownloadLink {
    fn drop(&mut self) {
        self.relay.abort();
    }
}
