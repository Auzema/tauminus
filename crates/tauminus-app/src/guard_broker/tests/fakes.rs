// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Fakes of our own ports: an exec channel the test plays the helper on, a
//! policy source and an expected helper.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use tauminus_domain::HostId;
use tokio::sync::mpsc;

use crate::guard_broker::Unavailable;
use crate::guard_broker::core::{Expected, Snapshot};
use crate::guard_broker::ports::{
    BrokerTransport, ExpectedHelper, OpenError, Opened, PolicyError, PolicySource,
};
use crate::ports::{BoxFuture, TerminalEvent, TerminalInput, TerminalStream, Terminator};

use super::support;

struct Ended(Arc<AtomicBool>);

impl Terminator for Ended {
    fn terminate(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// The helper's side of one exec channel.
pub(super) struct Peer {
    /// What the desktop wrote.
    pub(super) written: mpsc::Receiver<TerminalInput>,
    /// What the helper sends, and the end of the channel.
    pub(super) events: mpsc::Sender<TerminalEvent>,
    pub(super) terminated: Arc<AtomicBool>,
}

impl Peer {
    /// The next frame the desktop wrote, as JSON.
    pub(super) async fn recv(&mut self) -> serde_json::Value {
        let TerminalInput::Data(bytes) = self.written.recv().await.expect("channel closed") else {
            panic!("not a data write");
        };
        let length = u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
        assert_eq!(bytes.len(), 4 + length, "one frame per write");
        serde_json::from_slice(&bytes[4..]).unwrap()
    }

    /// A frame the desktop wrote already, if any.
    pub(super) fn try_recv(&mut self) -> Option<serde_json::Value> {
        let Ok(TerminalInput::Data(bytes)) = self.written.try_recv() else {
            return None;
        };
        Some(serde_json::from_slice(&bytes[4..]).unwrap())
    }

    pub(super) async fn send(&self, json: &str) {
        let mut bytes = u32::try_from(json.len()).unwrap().to_be_bytes().to_vec();
        bytes.extend_from_slice(json.as_bytes());
        self.events
            .send(TerminalEvent::Output(bytes))
            .await
            .expect("the desktop dropped the channel");
    }

    /// As [`Self::send`], for a frame sent to a desktop that may have ended the run.
    pub(super) async fn send_lossy(&self, json: &str) {
        let mut bytes = u32::try_from(json.len()).unwrap().to_be_bytes().to_vec();
        bytes.extend_from_slice(json.as_bytes());
        let _ = self.events.send(TerminalEvent::Output(bytes)).await;
    }

    pub(super) fn terminated(&self) -> bool {
        self.terminated.load(Ordering::SeqCst)
    }

    /// The broker's side of a start: `hello`, `bound` and `applied`.
    pub(super) async fn handshake(&mut self, revision: u64) {
        let hello = self.recv().await;
        assert_eq!(hello["type"], "hello");
        let policy = self.recv().await;
        assert_eq!(policy["type"], "policy");
        assert_eq!(policy["revision"], revision);
        self.handshake_frames(revision).await;
    }

    /// The helper's answers to `hello` and the first policy.
    pub(super) async fn handshake_frames(&mut self, revision: u64) {
        self.send(&support::hello_json(support::SHA)).await;
        self.send(&format!(
            r#"{{"type":"bound","socket":"{}"}}"#,
            support::SOCKET
        ))
        .await;
        self.send(&format!(r#"{{"type":"applied","revision":{revision}}}"#))
            .await;
    }
}

/// Gives out channels, newest last, and counts the opens.
pub(super) struct Channels {
    queue: Mutex<VecDeque<Result<TerminalStream, OpenError>>>,
    pub(super) opens: AtomicUsize,
}

impl Channels {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::default(),
            opens: AtomicUsize::new(0),
        })
    }

    /// Queues a channel for the next open and returns the helper's side.
    pub(super) fn add(&self, capacity: usize) -> Peer {
        let (input, written) = mpsc::channel(capacity);
        let (events, receiver) = mpsc::channel(64);
        let terminated = Arc::new(AtomicBool::new(false));
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Ok(TerminalStream {
                input,
                events: receiver,
                terminator: Box::new(Ended(Arc::clone(&terminated))),
            }));
        Peer {
            written,
            events,
            terminated,
        }
    }

    pub(super) fn add_error(&self, error: OpenError) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(Err(error));
    }
}

impl BrokerTransport for Channels {
    fn open<'a>(&'a self, _host: &'a HostId) -> BoxFuture<'a, Result<Opened, OpenError>> {
        Box::pin(async move {
            self.opens.fetch_add(1, Ordering::SeqCst);
            self.queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .pop_front()
                .unwrap_or(Err(OpenError::NoLink))
                .map(|stream| Opened {
                    stream,
                    socket: support::SOCKET.to_owned(),
                })
        })
    }
}

/// The policy a host has now, set by the test.
/// The host's policy, and a gate a test closes to hold every read.
pub(super) struct Policy(
    pub(super) Mutex<Result<Snapshot, PolicyError>>,
    pub(super) tokio::sync::RwLock<()>,
);

impl Policy {
    pub(super) fn at(revision: u64) -> Arc<Self> {
        Arc::new(Self(
            Mutex::new(Ok(support::snapshot(revision))),
            tokio::sync::RwLock::new(()),
        ))
    }

    pub(super) fn set(&self, value: Result<Snapshot, PolicyError>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = value;
    }
}

impl PolicySource for Policy {
    fn snapshot<'a>(&'a self, _host: &'a HostId) -> BoxFuture<'a, Result<Snapshot, PolicyError>> {
        Box::pin(async move {
            let _open = self.1.read().await;
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
    }
}

/// The expected helper of every host, or an answer that it cannot be.
pub(super) struct Helper(pub(super) Mutex<Result<Expected, Unavailable>>);

impl Helper {
    pub(super) fn ok() -> Arc<Self> {
        Arc::new(Self(Mutex::new(Ok(support::expected()))))
    }
}

impl ExpectedHelper for Helper {
    fn expected<'a>(&'a self, _host: &'a HostId) -> BoxFuture<'a, Result<Expected, Unavailable>> {
        Box::pin(async move {
            self.0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone()
        })
    }
}

/// An expected helper that waits for the test to let it answer, so the policy
/// can change while the helper is being looked at.
pub(super) struct GatedHelper {
    pub(super) entered: AtomicBool,
    pub(super) go: tokio::sync::Notify,
}

impl GatedHelper {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            entered: AtomicBool::new(false),
            go: tokio::sync::Notify::new(),
        })
    }
}

impl ExpectedHelper for GatedHelper {
    fn expected<'a>(&'a self, _host: &'a HostId) -> BoxFuture<'a, Result<Expected, Unavailable>> {
        Box::pin(async move {
            self.entered.store(true, Ordering::SeqCst);
            self.go.notified().await;
            Ok(support::expected())
        })
    }
}
