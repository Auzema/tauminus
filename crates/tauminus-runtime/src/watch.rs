// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only session transport for a host that has provisioned peer certificates.
//! The host owns its listener and assigns grants locally. TLS authenticates both
//! ends. The client's only request is the host-issued runtime instance followed
//! by its big-endian 128-bit session id. The response is a length-prefixed tail
//! and live chunks in v4. In v5, a checkpoint precedes ordered bytes and grid
//! changes. v2 and v3 were the same with a 64-bit id.
//! A quiet or blocked subscription expires; its grant can reconnect.

use std::{
    collections::HashMap,
    io,
    sync::{Arc, Mutex},
    time::Duration,
};
use tauminus_app::{DeviceAccess, DeviceAuthorizer, RECENT_OUTPUT, SessionManager};
use tauminus_domain::SessionId;
use tokio::{
    io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _},
    net::TcpStream,
    sync::{Semaphore, watch},
    time::timeout,
};
use tokio_rustls::{
    TlsAcceptor, TlsConnector,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::ring,
        pki_types::{CertificateDer, PrivateKeyDer, ServerName},
        server::WebPkiClientVerifier,
        version::TLS13,
    },
};

mod screen;
pub use screen::{CheckpointUnavailable, WatchScreen, WatchScreenFrame};

const SCREEN_PROTOCOL: &[u8] = b"tauminus.watch.v5";
const PROTOCOL: &[u8] = b"tauminus.watch.v4";
const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_PEER_WATCHES: usize = 4;

/// Issued by the trusted host when it grants access. Keep both fields when
/// reconnecting: a grant ends with the run of the app that gave it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WatchTarget {
    pub instance: [u8; 16],
    pub session: SessionId,
}

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "watch unavailable")
}

type Grants = HashMap<SessionId, Arc<watch::Sender<bool>>>;

#[derive(Debug)]
struct Active {
    peer: Vec<u8>,
    session: SessionId,
    revoked: Arc<watch::Sender<bool>>,
}

#[derive(Debug, Default)]
struct Registry {
    peers: HashMap<Vec<u8>, Grants>,
    bindings: HashMap<u64, Active>,
    next: u64,
}

#[derive(Debug, Default)]
struct Rights(Mutex<Registry>);

impl Rights {
    fn lock(&self) -> std::sync::MutexGuard<'_, Registry> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn bind(self: &Arc<Self>, peer: &[u8], session: SessionId) -> io::Result<Binding> {
        let mut registry = self.lock();
        let grant = registry
            .peers
            .get(peer)
            .and_then(|s| s.get(&session))
            .cloned()
            .ok_or_else(denied)?;
        if registry
            .bindings
            .values()
            .filter(|b| b.peer == peer)
            .count()
            >= MAX_PEER_WATCHES
        {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "device watch capacity reached",
            ));
        }
        let id = registry.next.checked_add(1).ok_or_else(denied)?;
        registry.next = id;
        let revoked = grant.subscribe();
        registry.bindings.insert(
            id,
            Active {
                peer: peer.to_vec(),
                session,
                revoked: grant,
            },
        );
        Ok(Binding {
            rights: Arc::clone(self),
            id,
            revoked,
        })
    }
}

impl DeviceAuthorizer for Rights {
    fn with_access(
        &self,
        connection: u64,
        session: SessionId,
        visit: &mut dyn FnMut(DeviceAccess),
    ) {
        let registry = self.lock();
        if let Some(binding) = registry.bindings.get(&connection)
            && binding.session == session
            && !*binding.revoked.borrow()
        {
            visit(DeviceAccess::Watch);
        }
    }

    fn session_ended(&self, session: SessionId) {
        self.lock().forget(session);
    }
}

impl Registry {
    /// Drop every device's grant for an ended session. Bindings keep their own
    /// handle, so open sockets end with the session's stream as before.
    fn forget(&mut self, session: SessionId) {
        self.peers.retain(|_, grants| {
            grants.remove(&session);
            !grants.is_empty()
        });
    }
}

struct Binding {
    rights: Arc<Rights>,
    id: u64,
    revoked: watch::Receiver<bool>,
}

impl Drop for Binding {
    fn drop(&mut self) {
        self.rights.lock().bindings.remove(&self.id);
    }
}

/// Opt-in acceptor. The caller supplies a private trust store for client
/// certificates and its own TLS identity, then serves already accepted sockets.
#[derive(Clone)]
pub struct WatchHost {
    tls: TlsAcceptor,
    rights: Arc<Rights>,
    sessions: Arc<SessionManager>,
    capacity: Arc<Semaphore>,
    instance: [u8; 16],
    idle_timeout: Duration,
}

impl std::fmt::Debug for WatchHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchHost").finish_non_exhaustive()
    }
}

impl WatchHost {
    pub fn install(
        sessions: Arc<SessionManager>,
        client_roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
    ) -> io::Result<Self> {
        #[expect(
            deprecated,
            reason = "rustls deprecates ring for lacking post-quantum key exchange; we stay on ring until #1155"
        )]
        let crypto = Arc::new(ring::default_provider());
        // TLS authenticates a host across restarts. This fresh identifier binds
        // grants to this installation of the live session manager on that host.
        let mut instance = [0; 16];
        crypto
            .secure_random
            .fill(&mut instance)
            .map_err(|_| io::Error::other("runtime identity unavailable"))?;
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(client_roots),
            Arc::clone(&crypto),
        )
        .build()
        .map_err(io::Error::other)?;
        let mut tls = ServerConfig::builder_with_provider(crypto)
            .with_protocol_versions(&[&TLS13])
            .map_err(io::Error::other)?
            .with_client_cert_verifier(verifier)
            .with_single_cert(chain, key)
            .map_err(io::Error::other)?;
        tls.alpn_protocols = vec![SCREEN_PROTOCOL.to_vec(), PROTOCOL.to_vec()];
        tls.send_tls13_tickets = 0;
        let rights = Arc::new(Rights::default());
        sessions
            .set_device_authorizer(rights.clone())
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "session authorizer already installed",
                )
            })?;
        Ok(Self {
            tls: TlsAcceptor::from(Arc::new(tls)),
            rights,
            sessions,
            capacity: Arc::new(Semaphore::new(32)),
            instance,
            idle_timeout: IDLE_TIMEOUT,
        })
    }

    /// A trusted host action permits this exact leaf to watch one live session.
    pub fn allow(&self, peer: &CertificateDer<'_>, session: SessionId) -> io::Result<WatchTarget> {
        self.sessions.meta(session).map_err(|_| denied())?;
        self.rights
            .lock()
            .peers
            .entry(peer.as_ref().to_vec())
            .or_default()
            .entry(session)
            .or_insert_with(|| Arc::new(watch::channel(false).0));
        // The manager reports an end only after removing the session. A session
        // still listed here will report it later; one gone already will not.
        if self.sessions.meta(session).is_err() {
            self.rights.lock().forget(session);
            return Err(denied());
        }
        Ok(WatchTarget {
            instance: self.instance,
            session,
        })
    }

    /// Remove every grant for this device. Returning means the old subscriptions
    /// and their sockets are dropped, including a view waiting on a quiet session.
    pub async fn revoke(&self, peer: &CertificateDer<'_>) {
        let grants: Vec<_> = {
            let mut registry = self.rights.lock();
            registry.peers.remove(peer.as_ref());
            // Include bindings a concurrent revoke has already signalled: every
            // caller waits for the old sockets to drop, even on a repeated revoke.
            registry
                .bindings
                .values()
                .filter(|b| b.peer == peer.as_ref())
                .map(|b| {
                    b.revoked.send_replace(true);
                    Arc::clone(&b.revoked)
                })
                .collect()
        };
        for grant in grants {
            grant.closed().await;
        }
    }

    pub async fn serve(&self, socket: TcpStream) -> io::Result<()> {
        let _slot = self
            .capacity
            .try_acquire()
            .map_err(|_| io::Error::new(io::ErrorKind::WouldBlock, "watch capacity reached"))?;
        let (socket, session, screen) = timeout(HELLO_TIMEOUT, async {
            let mut socket = self.tls.accept(socket).await?;
            let screen = match socket.get_ref().1.alpn_protocol() {
                Some(SCREEN_PROTOCOL) => true,
                Some(PROTOCOL) => false,
                _ => return Err(denied()),
            };
            let mut instance = [0; 16];
            socket.read_exact(&mut instance).await?;
            if instance != self.instance {
                return Err(denied());
            }
            let session = SessionId::new(socket.read_u128().await?);
            Ok((socket, session, screen))
        })
        .await??;
        let peer = socket
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certs| certs.first())
            .ok_or_else(denied)?;
        let mut binding = self.rights.bind(peer.as_ref(), session)?;
        // Drop the socket before the binding's revocation receiver, including
        // on external task cancellation and on a denied or failed attachment.
        let mut socket = socket;
        let (mut input, output) = tokio::io::split(&mut socket);
        let mut output = GrantedWriter {
            output,
            rights: &self.rights,
            connection: binding.id,
            session,
        };
        let mut unexpected = [0];
        tokio::select! {
            biased;
            _ = binding.revoked.changed() => Err(denied()),
            received = input.read(&mut unexpected) => match received? {
                0 => Ok(()),
                _ => Err(io::Error::new(io::ErrorKind::InvalidData, "watch accepts no further requests")),
            },
            result = async {
                if screen {
                    return screen::serve(&self.sessions, binding.id, session, output, self.idle_timeout).await;
                }
                let (tail, mut view) = self.sessions.attach_authorized_device(binding.id, session).map_err(|_| denied())?;
                timeout(self.idle_timeout, frame(&mut output, &tail)).await??;
                loop {
                    let bytes = timeout(self.idle_timeout, view.next_output()).await?.map_err(io::Error::other)?;
                    for chunk in bytes.chunks(RECENT_OUTPUT) {
                        timeout(self.idle_timeout, frame(&mut output, chunk)).await??;
                    }
                }
            } => result,
        }
    }
}

/// A socket can become writable while its grant is being revoked. Each
/// nonblocking poll and revocation must agree on which happened first.
struct GrantedWriter<'a, W> {
    output: W,
    rights: &'a Rights,
    connection: u64,
    session: SessionId,
}

impl<W: AsyncWrite + Unpin> GrantedWriter<'_, W> {
    fn poll_granted<T>(
        &mut self,
        poll: impl FnOnce(std::pin::Pin<&mut W>) -> std::task::Poll<io::Result<T>>,
    ) -> std::task::Poll<io::Result<T>> {
        let registry = self.rights.lock();
        let Some(binding) = registry.bindings.get(&self.connection) else {
            return std::task::Poll::Ready(Err(denied()));
        };
        if binding.session != self.session || *binding.revoked.borrow() {
            return std::task::Poll::Ready(Err(denied()));
        }
        poll(std::pin::Pin::new(&mut self.output))
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for GrantedWriter<'_, W> {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        self.poll_granted(|out| out.poll_write(cx, bytes))
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        self.poll_granted(|out| out.poll_flush(cx))
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        self.poll_granted(|out| out.poll_shutdown(cx))
    }
}

async fn frame(writer: &mut (impl AsyncWrite + Unpin), bytes: &[u8]) -> io::Result<()> {
    let len = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    writer.write_u32(len).await?;
    writer.write_all(bytes).await?;
    writer.flush().await
}

async fn read_frame(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<Vec<u8>> {
    let len = reader.read_u32().await? as usize;
    if len > RECENT_OUTPUT {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "oversized watch frame",
        ));
    }
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes).await?;
    Ok(bytes)
}

/// The client verifies the host certificate and DNS name and proves possession
/// of its own certificate's key. The returned connection has no input methods.
pub struct WatchOutput(tokio_rustls::client::TlsStream<TcpStream>);

impl std::fmt::Debug for WatchOutput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WatchOutput").finish_non_exhaustive()
    }
}

impl WatchOutput {
    pub async fn connect(
        socket: TcpStream,
        host: ServerName<'static>,
        host_roots: RootCertStore,
        chain: Vec<CertificateDer<'static>>,
        key: PrivateKeyDer<'static>,
        target: WatchTarget,
    ) -> io::Result<(Vec<u8>, Self)> {
        timeout(HELLO_TIMEOUT, async {
            let mut stream =
                connect(socket, host, host_roots, chain, key, target, PROTOCOL).await?;
            let tail = read_frame(&mut stream).await?;
            Ok((tail, Self(stream)))
        })
        .await?
    }

    /// Cancelling a partially read frame requires dropping and reconnecting this view.
    pub async fn next_chunk(&mut self) -> io::Result<Vec<u8>> {
        read_frame(&mut self.0).await
    }
}

async fn connect(
    socket: TcpStream,
    host: ServerName<'static>,
    host_roots: RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
    target: WatchTarget,
    protocol: &[u8],
) -> io::Result<tokio_rustls::client::TlsStream<TcpStream>> {
    #[expect(
        deprecated,
        reason = "rustls deprecates ring for lacking post-quantum key exchange; we stay on ring until #1155"
    )]
    let mut tls = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
        .with_protocol_versions(&[&TLS13])
        .map_err(io::Error::other)?
        .with_root_certificates(host_roots)
        .with_client_auth_cert(chain, key)
        .map_err(io::Error::other)?;
    tls.alpn_protocols = vec![protocol.to_vec()];
    let mut stream = TlsConnector::from(Arc::new(tls))
        .connect(host, socket)
        .await?;
    if stream.get_ref().1.alpn_protocol() != Some(protocol) {
        return Err(denied());
    }
    stream.write_all(&target.instance).await?;
    stream.write_u128(target.session.get()).await?;
    stream.flush().await?;
    Ok(stream)
}

#[cfg(test)]
mod tests;
