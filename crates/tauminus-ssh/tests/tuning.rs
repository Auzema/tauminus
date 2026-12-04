// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The connect limit and the keepalive a target carries (settings group
//! Connections). A listener that accepts and never speaks stands in for a
//! host that stalls, so no sshd is needed.

#![cfg(unix)]

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use support::{Scratch, ScriptedPrompter};
use tauminus_app::ports::{ConnectError, Prompter, SshConnector};
use tauminus_domain::{
    AuthOptions, Endpoint, HostName, LinkTuning, Route, SshTarget, TerminalSize, UserName,
};
use tauminus_ssh::{AgentSource, HostKeyStore, RusshConnector};

fn target(port: u16, connect_timeout: Duration) -> SshTarget {
    let destination = Endpoint::new(
        UserName::parse("me").unwrap(),
        HostName::parse("127.0.0.1").unwrap(),
        port,
    )
    .unwrap();
    let mut target =
        SshTarget::new(destination, vec![], Route::Direct, AuthOptions::default()).unwrap();
    target.tuning = LinkTuning {
        connect_timeout,
        keepalive: None,
    };
    target
}

/// How long a connect to a silent host took and what it said.
async fn stall(connector: &RusshConnector, port: u16, limit: Duration) -> (Duration, ConnectError) {
    let prompter: Arc<dyn Prompter> = ScriptedPrompter::new(vec![]);
    let size = TerminalSize::new(80, 24).unwrap();
    let started = Instant::now();
    let error = connector
        .connect(&target(port, limit), size, prompter)
        .await
        .map(|_| ())
        .unwrap_err();
    (started.elapsed(), error)
}

#[tokio::test]
async fn each_connect_uses_the_limit_its_target_carries() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    // Accepts and holds the sockets open without ever answering.
    let held = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            open.push(socket);
        }
    });
    let scratch = Scratch::new("tuning");
    let store = HostKeyStore::new(vec![], scratch.path("known_hosts"));
    let connector = RusshConnector::new(store, None, AgentSource::None);

    // The table covers both sides of the limit: the same connector times out
    // after 1 s for one target and after 2 s for the next.
    for seconds in [1_u64, 2] {
        let (took, error) = stall(&connector, port, Duration::from_secs(seconds)).await;
        assert!(
            matches!(error, ConnectError::Timeout { seconds: s, .. } if s == seconds),
            "{error:?}"
        );
        assert!(took >= Duration::from_secs(seconds), "{took:?}");
        assert!(took < Duration::from_secs(seconds + 3), "{took:?}");
    }
    held.abort();
}
