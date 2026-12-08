// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The native M8 demo. Two sshds own the source and destination scratch
//! folders. The HTTP fixture serves the file delivered to the second host.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use tauminus_app::copy::copy;
use tauminus_domain::{Bind, BindAddress, Destination, Forward, HostName};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::{host_to_host::job, never, progress, setup};

const PAGE: &str = "<!doctype html><title>M8 demo</title><h1>Copied over SFTP</h1>";

async fn serve_page(listener: TcpListener, file: PathBuf) {
    // One request through preview and one through the original forward.
    for _ in 0..2 {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut lines = BufReader::new(&mut socket).lines();
        assert_eq!(
            lines.next_line().await.unwrap().as_deref(),
            Some("GET /index.html HTTP/1.1")
        );
        loop {
            let line = lines.next_line().await.unwrap().expect("complete head");
            if line.is_empty() {
                break;
            }
        }
        let body = tokio::fs::read(&file).await.unwrap();
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(head.as_bytes()).await.unwrap();
        socket.write_all(&body).await.unwrap();
        socket.shutdown().await.unwrap();
    }
}

async fn get(port: u16, host: &str) -> String {
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut socket = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        let request =
            format!("GET /index.html HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        socket.read_to_string(&mut reply).await.unwrap();
        reply
    })
    .await
    .expect("fixture request completes")
}

async fn assert_page(port: u16) {
    let reply = get(port, &format!("127.0.0.1:{port}")).await;
    let (head, body) = reply.split_once("\r\n\r\n").expect("HTTP response");
    assert_eq!(head.lines().next(), Some("HTTP/1.1 200 OK"));
    assert_eq!(body, PAGE);
}

#[tokio::test]
async fn copied_page_opens_in_preview_and_the_forward_outlives_it() {
    let (Some(source), Some(destination)) = (setup().await, setup().await) else {
        return;
    };
    std::fs::write(source.scratch.path("index.html"), PAGE).unwrap();
    copy(
        &*source.sftp,
        &*destination.sftp,
        &job(&source, &destination, "index.html", "index.html"),
        progress().0,
        never(),
    )
    .await
    .expect("copy the page over both SFTP connections");

    let http = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let to = Destination::new(
        HostName::parse("127.0.0.1").unwrap(),
        http.local_addr().unwrap().port(),
    )
    .unwrap();
    let server = tokio::spawn(serve_page(http, destination.scratch.path("index.html")));
    let forward = destination
        .connection
        .start_forward(&Forward::Local {
            bind: Bind {
                address: BindAddress::Loopback,
                port: 0,
            },
            to,
        })
        .await
        .unwrap();
    let preview = forward.preview().unwrap().start(true).await.unwrap();
    let port = preview.port();
    let refused = get(port, "other.example").await;
    assert_eq!(
        refused.lines().next(),
        Some("HTTP/1.1 421 Misdirected Request")
    );
    assert_page(port).await;

    preview.stop(Duration::from_secs(5)).await;
    assert_eq!(
        TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::ConnectionRefused
    );
    assert_page(forward.port()).await;
    server.await.unwrap();
}
