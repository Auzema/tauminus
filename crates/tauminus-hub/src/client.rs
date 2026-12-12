// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Share opaque item versions and team recordings through the member API.
//! The caller supplies a pinned, verified membership log and refreshes it
//! when membership changes.
//! Keep credentials in separate [`KeyKind::Secrets`] items.

use crate::MAX_ENTRY;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{Client, Response, StatusCode, Url, redirect};
use ring::digest::{SHA256, digest};
use rustls_platform_verifier::BuilderVerifierExt as _;
use serde_json::{Value, json};
use std::{fmt, fmt::Write as _, sync::Arc, time::Duration};
use tauminus_team::{
    DeviceKeys, Hash, KeyKind, Keyring, Log, SealedItem, TeamError, open_item, seal_item,
    seal_team_log,
};
use tokio_rustls::rustls::{
    ClientConfig, RootCertStore,
    crypto::ring::default_provider,
    pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _},
    version::TLS13,
};
use zeroize::Zeroizing;

/// Borrow credentials from the caller, who owns and clears their backing buffers.
#[derive(Clone, Copy)]
pub struct HubConfig<'a> {
    /// Trusted HTTPS origin, including the port when needed.
    pub base_url: &'a str,
    pub audience: &'a str,
    pub bearer: &'a str,
    /// PEM certificate chain (leaf first) and its private key.
    pub identity_pem: &'a [u8],
    /// Public DER of the enrolled TLS leaf.
    pub leaf_der: &'a [u8],
}

impl fmt::Debug for HubConfig<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HubConfig").finish_non_exhaustive()
    }
}

/// Only local errors and HTTP status codes cross the transport boundary.
#[derive(Debug, PartialEq, Eq)]
pub enum ClientError {
    Configuration,
    Team(TeamError),
    TooLarge,
    Transport,
    Status(u16),
    InvalidResponse,
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Configuration => f.write_str("invalid Hub client configuration"),
            Self::Team(error) => write!(f, "{error}"),
            Self::TooLarge => f.write_str("the sealed item exceeds the Hub size limit"),
            Self::Transport => f.write_str("the Hub request could not be confirmed"),
            Self::Status(code) => write!(f, "unexpected Hub status (HTTP {code})"),
            Self::InvalidResponse => {
                f.write_str("the Hub did not return the requested item version")
            }
        }
    }
}
impl std::error::Error for ClientError {}

impl HubConfig<'_> {
    fn origin(self) -> Result<Url, ClientError> {
        // Reject paths and user information before URL normalization can erase them.
        let (scheme, authority) = self
            .base_url
            .split_once("://")
            .ok_or(ClientError::Configuration)?;
        let authority = authority.strip_suffix('/').unwrap_or(authority);
        if !scheme.eq_ignore_ascii_case("https")
            || authority.is_empty()
            || authority.contains(['/', '\\', '@', '?', '#'])
            || authority
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
            || self.audience.is_empty()
            || self.audience.len() > 4096
            || self.audience.trim() != self.audience
            || self.audience.chars().any(char::is_control)
            || self.bearer.is_empty()
            || self.bearer.len() > 8192
            || !self.bearer.bytes().all(|b| b.is_ascii_graphic())
        {
            return Err(ClientError::Configuration);
        }
        Url::parse(self.base_url).map_err(|_| ClientError::Configuration)
    }

    fn transport(self, root_der: Option<&[u8]>) -> Result<Client, ClientError> {
        let chain = CertificateDer::pem_slice_iter(self.identity_pem)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| ClientError::Configuration)?;
        if self.leaf_der.is_empty()
            || self.leaf_der.len() > 16384
            || chain.first().map(AsRef::as_ref) != Some(self.leaf_der)
        {
            return Err(ClientError::Configuration);
        }
        let builder = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_protocol_versions(&[&TLS13])
            .map_err(|_| ClientError::Configuration)?;
        let verifier = if let Some(root) = root_der {
            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from(root))
                .map_err(|_| ClientError::Configuration)?;
            builder.with_root_certificates(roots)
        } else {
            builder
                .with_platform_verifier()
                .map_err(|_| ClientError::Configuration)?
        };
        let key = PrivateKeyDer::from_pem_slice(self.identity_pem)
            .map_err(|_| ClientError::Configuration)?;
        let tls = verifier
            .with_client_auth_cert(chain, key)
            .map_err(|_| ClientError::Configuration)?;
        Client::builder()
            .tls_backend_preconfigured(tls)
            .https_only(true)
            .no_proxy()
            .redirect(redirect::Policy::none())
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|_| ClientError::Configuration)
    }
}

/// A single enrolled device in one verified vault. Each use asks the Hub
/// for a fresh release, including when this device still holds older keys.
pub struct ItemClient<'a> {
    member: Member<'a>,
    origin: Url,
    bearer: &'a str,
    http: Client,
}

impl fmt::Debug for ItemClient<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ItemClient").finish_non_exhaustive()
    }
}

impl<'a> ItemClient<'a> {
    /// Authenticate the Hub using the platform trust store.
    pub fn new(
        config: HubConfig<'a>,
        log: &'a Log,
        device: &'a DeviceKeys,
        ring: &'a Keyring,
    ) -> Result<Self, ClientError> {
        Self::build(config, log, device, ring, None)
    }

    /// Trust only the supplied DER root for this self-hosted Hub.
    pub fn with_root(
        config: HubConfig<'a>,
        log: &'a Log,
        device: &'a DeviceKeys,
        ring: &'a Keyring,
        root_der: &[u8],
    ) -> Result<Self, ClientError> {
        Self::build(config, log, device, ring, Some(root_der))
    }

    fn build(
        config: HubConfig<'a>,
        log: &'a Log,
        device: &'a DeviceKeys,
        ring: &'a Keyring,
        root_der: Option<&[u8]>,
    ) -> Result<Self, ClientError> {
        let origin = config.origin()?;
        let http = config.transport(root_der)?;
        let member = Member::new(log, device, ring, config.audience, config.leaf_der)?;
        Ok(Self {
            member,
            origin,
            bearer: config.bearer,
            http,
        })
    }

    /// Publish a signed ciphertext with `tauminus.items.write`. Advance the
    /// device's write counter for each version and retain the returned digest.
    pub async fn put_item(
        &self,
        item: [u8; 16],
        kind: KeyKind,
        counter: u64,
        plain: &[u8],
    ) -> Result<Hash, ClientError> {
        self.put(item, Upload::Item(kind), counter, plain).await
    }

    /// Seal one explicitly selected team recording on this device and return
    /// its version digest once the Hub accepts the upload.
    pub async fn put_team_log(
        &self,
        id: [u8; 16],
        counter: u64,
        plain: &[u8],
    ) -> Result<Hash, ClientError> {
        self.put(id, Upload::TeamLog, counter, plain).await
    }

    async fn put(
        &self,
        id: [u8; 16],
        upload: Upload,
        counter: u64,
        plain: &[u8],
    ) -> Result<Hash, ClientError> {
        let (path, version, body) = self.member.put_request(id, upload, counter, plain)?;
        self.post(path, &body, StatusCode::NO_CONTENT).await?;
        Ok(version)
    }

    /// Request the exact version with `tauminus.items.use` and open it locally.
    pub async fn use_item(
        &self,
        item: [u8; 16],
        kind: KeyKind,
        version: Hash,
    ) -> Result<Zeroizing<Vec<u8>>, ClientError> {
        let body = self.member.use_request(kind, version)?;
        let wire = self.post("/v1/items/use", &body, StatusCode::OK).await?;
        self.member.open(item, kind, version, &wire)
    }

    async fn post(
        &self,
        path: &str,
        body: &Value,
        expected: StatusCode,
    ) -> Result<Vec<u8>, ClientError> {
        let mut url = self.origin.clone();
        url.set_path(path);
        let response = self
            .http
            .post(url)
            .bearer_auth(self.bearer)
            .json(body)
            .send()
            .await
            .map_err(|_| ClientError::Transport)?;
        read_response(response, expected).await
    }
}

async fn read_response(
    mut response: Response,
    expected: StatusCode,
) -> Result<Vec<u8>, ClientError> {
    if response.status() != expected {
        return Err(ClientError::Status(response.status().as_u16()));
    }
    let mut wire = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| ClientError::Transport)? {
        if expected == StatusCode::NO_CONTENT && !chunk.is_empty() {
            return Err(ClientError::InvalidResponse);
        }
        if chunk.len() > MAX_ENTRY - wire.len() {
            return Err(ClientError::TooLarge);
        }
        wire.extend_from_slice(&chunk);
    }
    Ok(wire)
}

#[derive(Clone, Copy)]
enum Upload {
    Item(KeyKind),
    TeamLog,
}

struct Member<'a> {
    log: &'a Log,
    device: &'a DeviceKeys,
    ring: &'a Keyring,
    proof: Value,
}

impl<'a> Member<'a> {
    fn new(
        log: &'a Log,
        device: &'a DeviceKeys,
        ring: &'a Keyring,
        audience: &str,
        leaf: &[u8],
    ) -> Result<Self, ClientError> {
        if ring.vault() != log.vault() {
            return Err(ClientError::Configuration);
        }
        let hash = digest(&SHA256, leaf);
        let binding = device.bind_hub_certificate(
            audience,
            log.vault(),
            hash.as_ref()
                .try_into()
                .map_err(|_| ClientError::Configuration)?,
        );
        let proof = json!({
            "vault": hex(&log.vault().0),
            "device": hex(&device.id().0),
            "binding": hex(&binding),
        });
        Ok(Self {
            log,
            device,
            ring,
            proof,
        })
    }

    fn put_request(
        &self,
        id: [u8; 16],
        upload: Upload,
        counter: u64,
        plain: &[u8],
    ) -> Result<(&'static str, Hash, Value), ClientError> {
        if plain.len() > MAX_ENTRY {
            return Err(ClientError::TooLarge);
        }
        let (path, version, wire) = match upload {
            Upload::Item(kind) => {
                let sealed = seal_item(self.log, self.ring, self.device, id, kind, counter, plain)
                    .map_err(ClientError::Team)?;
                ("/v1/items/put", sealed.digest(), sealed.to_bytes())
            }
            Upload::TeamLog => {
                let sealed = seal_team_log(self.log, self.ring, self.device, id, counter, plain)
                    .map_err(ClientError::Team)?;
                ("/v1/team-logs/put", sealed.digest(), sealed.to_bytes())
            }
        };
        if wire.len() > MAX_ENTRY {
            return Err(ClientError::TooLarge);
        }
        let mut body = self.proof.clone();
        body["envelope"] = Value::String(STANDARD.encode(wire));
        Ok((path, version, body))
    }

    fn use_request(&self, kind: KeyKind, version: Hash) -> Result<Value, ClientError> {
        self.log
            .check_use(self.device.id(), kind == KeyKind::Secrets)
            .map_err(ClientError::Team)?;
        let mut body = self.proof.clone();
        body["version"] = Value::String(hex(&version));
        Ok(body)
    }

    fn open(
        &self,
        item: [u8; 16],
        kind: KeyKind,
        version: Hash,
        wire: &[u8],
    ) -> Result<Zeroizing<Vec<u8>>, ClientError> {
        let sealed = SealedItem::from_bytes(wire).map_err(|_| ClientError::InvalidResponse)?;
        if sealed.header.item != item || sealed.header.kind != kind || sealed.digest() != version {
            return Err(ClientError::InvalidResponse);
        }
        open_item(self.log, self.ring, &sealed).map_err(ClientError::Team)
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests;
