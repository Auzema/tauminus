// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The authorization server authenticates the signed-in user. Mutual TLS authenticates
//! the device leaf independently. The signed team log joins these two identities.

use super::LIMIT;
use crate::member_auth::{Error, SignedIn};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, Url, redirect};
use ring::digest;
use rustls_platform_verifier::BuilderVerifierExt as _;
use serde::Deserialize;
use std::{
    path::PathBuf,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        ClientConfig, RootCertStore, ServerConfig,
        crypto::ring::default_provider,
        pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject as _},
        server::WebPkiClientVerifier,
        version::TLS13,
    },
};

type Setup = Box<dyn std::error::Error>;
const MAX_RESPONSE: usize = 16 * 1024;

fn setting(name: &str) -> Result<String, Setup> {
    std::env::var(format!("TAUMINUS_HUB_{name}"))
        .ok()
        .filter(|s| !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control))
        .ok_or_else(|| format!("set TAUMINUS_HUB_{name}").into())
}

fn certificates(path: PathBuf) -> Result<Vec<CertificateDer<'static>>, Setup> {
    let chain = CertificateDer::pem_file_iter(path)?.collect::<Result<Vec<_>, _>>()?;
    if chain.is_empty() {
        return Err("expected at least one PEM certificate".into());
    }
    Ok(chain)
}
fn trust(path: PathBuf) -> Result<RootCertStore, Setup> {
    let mut store = RootCertStore::empty();
    for cert in certificates(path)? {
        store.add(cert)?;
    }
    Ok(store)
}

pub(super) fn tls() -> Result<TlsAcceptor, Setup> {
    let provider = Arc::new(default_provider());
    let verifier = WebPkiClientVerifier::builder_with_provider(
        Arc::new(trust(setting("DEVICE_CA")?.into())?),
        Arc::clone(&provider),
    )
    .build()?;
    let mut cfg = ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&TLS13])?
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            certificates(setting("SERVER_CERT")?.into())?,
            PrivateKeyDer::from_pem_file(setting("SERVER_KEY")?)?,
        )?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    cfg.send_tls13_tickets = 0;
    Ok(TlsAcceptor::from(Arc::new(cfg)))
}

pub(super) struct Authority {
    client: Client,
    endpoint: Url,
    issuer: String,
    audience: String,
    sign_in: Option<SignInPolicy>,
    encoded_client_id: String,
    encoded_secret: String,
}

struct SignInPolicy {
    acr: String,
    amr: String,
}

impl SignInPolicy {
    fn load() -> Result<Option<Self>, Setup> {
        if std::env::var_os("TAUMINUS_HUB_REQUIRED_ACR").is_none()
            && std::env::var_os("TAUMINUS_HUB_REQUIRED_AMR").is_none()
        {
            return Ok(None);
        }
        let acr = setting("REQUIRED_ACR")?;
        let amr = setting("REQUIRED_AMR")?;
        if acr.chars().chain(amr.chars()).any(char::is_whitespace) {
            return Err("required acr and amr must each be one value without whitespace".into());
        }
        Ok(Some(Self { acr, amr }))
    }

    fn accepts(&self, response: &[u8]) -> bool {
        // Parse these issuer extensions only when required, preserving ordinary introspection.
        #[derive(Deserialize)]
        struct Assurance {
            acr: String,
            amr: Vec<String>,
        }

        serde_json::from_slice::<Assurance>(response)
            .is_ok_and(|claims| claims.acr == self.acr && claims.amr.contains(&self.amr))
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}
impl Audience {
    fn includes(&self, wanted: &str) -> bool {
        match self {
            Self::One(s) => s == wanted,
            Self::Many(a) => a.iter().any(|s| s == wanted),
        }
    }
}

#[derive(Deserialize)]
struct Introspection {
    active: bool,
    iss: Option<String>,
    aud: Option<Audience>,
    sub: Option<String>,
    exp: Option<i64>,
    nbf: Option<i64>,
    scope: Option<String>,
    token_type: Option<String>,
    #[serde(default, deserialize_with = "present_confirmation")]
    cnf: Option<serde_json::Value>,
}

// A missing confirmation is valid for an ordinary bearer token. Any supplied
// confirmation, including null or an unknown method, must match the TLS proof.
fn present_confirmation<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(input).map(Some)
}

fn confirms_leaf(claim: &serde_json::Value, leaf: &[u8]) -> bool {
    let Some(methods) = claim.as_object() else {
        return false;
    };
    let thumbprint = URL_SAFE_NO_PAD.encode(digest::digest(&digest::SHA256, leaf));
    methods.len() == 1
        && methods.get("x5t#S256").and_then(serde_json::Value::as_str) == Some(thumbprint.as_str())
}

impl Authority {
    pub(super) fn load() -> Result<Self, Setup> {
        let endpoint = Url::parse(&setting("INTROSPECTION_URL")?)?;
        if endpoint.scheme() != "https"
            || endpoint.host_str().is_none()
            || !endpoint.username().is_empty()
            || endpoint.password().is_some()
            || endpoint.fragment().is_some()
            || endpoint.query().is_some()
        {
            return Err("use an HTTPS token introspection endpoint without URL credentials, query or fragment".into());
        }
        let builder = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()?;
        let tls = if let Some(path) = std::env::var_os("TAUMINUS_HUB_ISSUER_CA") {
            builder
                .with_root_certificates(trust(path.into())?)
                .with_no_client_auth()
        } else {
            builder.with_platform_verifier()?.with_no_client_auth()
        };
        let client = Client::builder()
            .tls_backend_preconfigured(tls)
            .https_only(true)
            .redirect(redirect::Policy::none())
            .no_proxy()
            .timeout(LIMIT)
            .build()?;
        Ok(Self {
            client,
            endpoint,
            issuer: setting("ISSUER")?,
            audience: setting("AUDIENCE")?,
            sign_in: SignInPolicy::load()?,
            // RFC 6749 section 2.3.1 encodes each credential before Basic joins them.
            encoded_client_id: url::form_urlencoded::byte_serialize(
                setting("CLIENT_ID")?.as_bytes(),
            )
            .collect(),
            encoded_secret: url::form_urlencoded::byte_serialize(
                setting("CLIENT_SECRET")?.as_bytes(),
            )
            .collect(),
        })
    }
    pub(super) async fn resolve(
        &self,
        token: &str,
        leaf: Vec<u8>,
        required_scope: &str,
    ) -> Result<SignedIn, Error> {
        let form = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("token", token)
            .append_pair("token_type_hint", "access_token")
            .finish();
        let mut response = self
            .client
            .post(self.endpoint.clone())
            .basic_auth(&self.encoded_client_id, Some(&self.encoded_secret))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(form)
            .send()
            .await
            .map_err(|_| Error::Unavailable)?;
        if !response.status().is_success() {
            return Err(Error::Unavailable);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Error::Unavailable)? {
            if chunk.len() > MAX_RESPONSE - bytes.len() {
                return Err(Error::Unavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        let reply: Introspection =
            serde_json::from_slice(&bytes).map_err(|_| Error::Unavailable)?;
        let now = i64::try_from(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_err(|_| Error::Unavailable)?
                .as_secs(),
        )
        .map_err(|_| Error::Unavailable)?;
        let until = reply
            .exp
            .filter(|&exp| exp > now)
            .ok_or(Error::Unauthenticated)?;
        let subject = reply
            .sub
            .filter(|s| !s.is_empty() && s.len() <= 256 && !s.chars().any(char::is_control))
            .ok_or(Error::Unauthenticated)?;
        if !reply.active
            || reply
                .cnf
                .as_ref()
                .is_some_and(|claim| !confirms_leaf(claim, &leaf))
            || reply.iss.as_deref() != Some(self.issuer.as_str())
            || !reply.aud.is_some_and(|a| a.includes(&self.audience))
            || reply.nbf.is_some_and(|n| n > now)
            || !reply
                .token_type
                .is_some_and(|s| s.eq_ignore_ascii_case("bearer"))
            || !reply
                .scope
                .is_some_and(|s| s.split_ascii_whitespace().any(|s| s == required_scope))
            || self
                .sign_in
                .as_ref()
                .is_some_and(|policy| !policy.accepts(&bytes))
        {
            return Err(Error::Unauthenticated);
        }
        Ok(SignedIn {
            subject,
            until,
            audience: self.audience.clone(),
            leaf,
        })
    }
}
