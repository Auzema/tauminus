// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Passive agent observation over SSH (#1054, ADR 0051). A shell channel
//! carries no verified identity of what runs in it, so an SSH stream mints
//! no probe root and the observer asks the server for nothing. An
//! in-process server records every request it gets while two shells run on
//! one connection and print what a remote agent might: a title, prompt
//! marks and a name. It must see only what opening those shells takes.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::keys::decode_secret_key;
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use support::{Scratch, ScriptedPrompter, keygen};
use tauminus_app::ports::{
    Credentials, Prompter, SshConnector, TerminalEvent, TerminalInput, TerminalStream,
};
use tauminus_domain::{
    AuthMethod, AuthOptions, Endpoint, HostName, Route, SessionOptions, SshTarget, TerminalSize,
    UserName,
};
use tauminus_ssh::{AgentSource, HostKeyStore, RusshConnector};
use tokio::net::TcpListener;

/// What a remote agent's screen could show, none of it identity: a title,
/// a shell integration prompt mark and working folder, and the name.
const SPOOF: &[u8] = b"\x1b]0;claude\x07\x1b]133;A\x07\x1b]7;file://host/work\x07claude> ";

/// Every request the server got, in order.
#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<String>>>);

impl Log {
    fn push(&self, entry: impl Into<String>) {
        self.0.lock().unwrap().push(entry.into());
    }

    fn entries(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }

    fn count(&self, kind: &str) -> usize {
        self.entries().iter().filter(|e| e.as_str() == kind).count()
    }
}

#[derive(Clone)]
struct Recorder {
    log: Log,
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "the trait is async; this test server answers at once"
)]
impl server::Handler for Recorder {
    type Error = russh::Error;

    async fn auth_publickey_offered(
        &mut self,
        _user: &str,
        _offer: server::PublicKeyOffer<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn auth_publickey(
        &mut self,
        _user: &str,
        _key: server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        _channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("session");
        reply.accept().await;
        Ok(())
    }

    async fn channel_open_x11(
        &mut self,
        _channel: Channel<Msg>,
        _address: &str,
        _port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("x11 channel");
        reply
            .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
            .await;
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        _channel: Channel<Msg>,
        _host: &str,
        _port: u32,
        _from: &str,
        _from_port: u32,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("direct-tcpip");
        reply
            .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
            .await;
        Ok(())
    }

    async fn channel_open_direct_streamlocal(
        &mut self,
        _channel: Channel<Msg>,
        _path: &str,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("direct-streamlocal");
        reply
            .reject(russh::ChannelOpenFailure::AdministrativelyProhibited)
            .await;
        Ok(())
    }

    async fn pty_request(
        &mut self,
        channel: ChannelId,
        _term: &str,
        _cols: u32,
        _rows: u32,
        _pix_width: u32,
        _pix_height: u32,
        _modes: &[(russh::Pty, u32)],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("pty");
        session.channel_success(channel)?;
        Ok(())
    }

    async fn x11_request(
        &mut self,
        channel: ChannelId,
        _single: bool,
        _protocol: &str,
        _cookie: &str,
        _screen: u32,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("x11");
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn env_request(
        &mut self,
        _channel: ChannelId,
        name: &str,
        _value: &str,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push(format!("env {name}"));
        Ok(())
    }

    async fn shell_request(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("shell");
        session.channel_success(channel)?;
        session.data(channel, SPOOF)?;
        Ok(())
    }

    async fn exec_request(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log
            .push(format!("exec {}", String::from_utf8_lossy(data)));
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push(format!("subsystem {name}"));
        session.channel_failure(channel)?;
        Ok(())
    }

    async fn window_change_request(
        &mut self,
        _channel: ChannelId,
        _cols: u32,
        _rows: u32,
        _pix_width: u32,
        _pix_height: u32,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("window-change");
        Ok(())
    }

    async fn agent_request(
        &mut self,
        _channel: ChannelId,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.log.push("agent");
        Ok(false)
    }

    async fn signal(
        &mut self,
        _channel: ChannelId,
        _signal: russh::Sig,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.log.push("signal");
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        _address: &str,
        _port: &mut u32,
        _session: &mut Session,
    ) -> Result<bool, Self::Error> {
        self.log.push("tcpip-forward");
        Ok(false)
    }

    async fn data(
        &mut self,
        channel: ChannelId,
        data: &[u8],
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        // A terminal echoes what is typed.
        session.data(channel, data.to_vec())?;
        Ok(())
    }
}

async fn start(scratch: &Scratch, log: Log) -> u16 {
    keygen(&scratch.0, &["-q", "-t", "ed25519", "-N", "", "-f", "host"]);
    keygen(
        &scratch.0,
        &["-q", "-t", "ed25519", "-N", "", "-f", "client"],
    );
    let host_key = decode_secret_key(
        &std::fs::read_to_string(scratch.path("host")).unwrap(),
        None,
    )
    .unwrap();
    let config = Arc::new(server::Config {
        methods: MethodSet::from(&[MethodKind::PublicKey][..]),
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        keys: vec![host_key],
        ..server::Config::default()
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let config = Arc::clone(&config);
            let handler = Recorder { log: log.clone() };
            tokio::spawn(async move {
                if let Ok(session) = server::run_stream(config, socket, handler).await {
                    let _ = session.await;
                }
            });
        }
    });
    port
}

fn target(scratch: &Scratch, port: u16) -> SshTarget {
    let destination = Endpoint::new(
        UserName::parse("alice").unwrap(),
        HostName::parse("127.0.0.1").unwrap(),
        port,
    )
    .unwrap();
    let auth = AuthOptions {
        methods: vec![AuthMethod::PublicKey],
        identity_files: vec![scratch.path("client")],
        identities_only: true,
        vault_key_only: false,
        identity_agent: None,
    };
    SshTarget::new(destination, vec![], Route::Direct, auth).unwrap()
}

/// Reads output until it contains `wanted`.
async fn read_until(stream: &mut TerminalStream, wanted: &str) -> String {
    let mut output = Vec::new();
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match stream.events.recv().await {
                Some(TerminalEvent::Output(chunk)) => output.extend(chunk),
                Some(TerminalEvent::Resized(_)) => {}
                other => panic!("the shell ended early: {other:?}"),
            }
            if String::from_utf8_lossy(&output).contains(wanted) {
                return;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no {wanted:?} in {:?}", String::from_utf8_lossy(&output)));
    String::from_utf8_lossy(&output).into_owned()
}

/// Waits until the server has recorded `count` entries of `kind`.
async fn recorded(log: &Log, kind: &str, count: usize) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while log.count(kind) < count {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{count} {kind}: {:?}", log.entries()));
}

#[tokio::test]
async fn shells_mint_no_root_and_the_observer_asks_the_server_for_nothing() {
    let scratch = Scratch::new("observer-requests");
    let log = Log::default();
    let port = start(&scratch, log.clone()).await;
    let connector = RusshConnector::new(
        HostKeyStore::new(vec![], scratch.path("known_hosts")),
        None,
        AgentSource::None,
    );
    let prompter = ScriptedPrompter::trust();
    let connection = connector
        .connection(
            &target(&scratch, port),
            Arc::clone(&prompter) as Arc<dyn Prompter>,
            Arc::new(Credentials::default()),
            false,
        )
        .await
        .unwrap();
    let size = TerminalSize::new(80, 24).unwrap();
    let options = SessionOptions::default();
    // Two shells on one connection, as two tabs on one host share it.
    let mut first = connection.open_shell(size, &options).await.unwrap();
    let mut second = connection.open_shell(size, &options).await.unwrap();
    for stream in [&mut first, &mut second] {
        assert_eq!(
            stream.terminator.probe_root(),
            None,
            "a shell channel carries no verified identity"
        );
        read_until(stream, "claude> ").await;
        stream
            .input
            .send(TerminalInput::Resize(TerminalSize::new(100, 30).unwrap()))
            .await
            .unwrap();
        stream
            .input
            .send(TerminalInput::Text("claude --resume\r".into()))
            .await
            .unwrap();
        read_until(stream, "claude --resume").await;
    }
    recorded(&log, "window-change", 2).await;
    // What opening two shells takes, and what the user's own typing and
    // resizing sent; nothing for observation.
    let mut entries = log.entries();
    entries.sort();
    assert_eq!(
        entries,
        [
            "pty",
            "pty",
            "session",
            "session",
            "shell",
            "shell",
            "window-change",
            "window-change"
        ],
    );
    assert!(connection.is_open());
}
