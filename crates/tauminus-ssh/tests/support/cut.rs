// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

/// Forwards TCP to `to`, and can black-hole it: while cut, nothing moves
/// either way and nothing is reset, as when a laptop sleeps or a network
/// drops; new connections are held the same way.
pub(crate) struct CuttableProxy {
    pub(crate) port: u16,
    cut: Arc<std::sync::atomic::AtomicBool>,
    task: tokio::task::JoinHandle<()>,
}

impl CuttableProxy {
    pub(crate) async fn start(to: u16) -> Self {
        use std::sync::atomic::Ordering;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let cut = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&cut);
        let task = tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let flag = Arc::clone(&flag);
                tokio::spawn(async move {
                    let Ok(server) = tokio::net::TcpStream::connect(("127.0.0.1", to)).await else {
                        return;
                    };
                    let (cr, cw) = client.into_split();
                    let (sr, sw) = server.into_split();
                    let pump =
                        |flag: Arc<std::sync::atomic::AtomicBool>| {
                            move |mut from: tokio::net::tcp::OwnedReadHalf,
                              mut to: tokio::net::tcp::OwnedWriteHalf| async move {
                            use tokio::io::{AsyncReadExt, AsyncWriteExt};
                            let mut buffer = vec![0_u8; 16 * 1024];
                            loop {
                                while flag.load(Ordering::Acquire) {
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                }
                                let Ok(n) = from.read(&mut buffer).await else { return };
                                if n == 0 {
                                    return;
                                }
                                // Read during a cut: held, as a dead link holds it.
                                while flag.load(Ordering::Acquire) {
                                    tokio::time::sleep(Duration::from_millis(50)).await;
                                }
                                if to.write_all(&buffer[..n]).await.is_err() {
                                    return;
                                }
                            }
                        }
                        };
                    let up = tokio::spawn(pump(Arc::clone(&flag))(cr, sw));
                    let down = tokio::spawn(pump(flag)(sr, cw));
                    let _ = tokio::join!(up, down);
                });
            }
        });
        Self { port, cut, task }
    }

    pub(crate) fn set_cut(&self, cut: bool) {
        self.cut.store(cut, std::sync::atomic::Ordering::Release);
    }
}

impl Drop for CuttableProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}
