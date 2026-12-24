// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! HTTPS transport for the managed VM protocol. The caller selects the operator
//! endpoint and reads only the credential associated with that endpoint.
use crate::managed::{ENDPOINT, Reply, Request};
use reqwest::{Client, Url, redirect::Policy};
use rustls_platform_verifier::BuilderVerifierExt;
use std::{fmt, net::IpAddr, sync::Arc, time::Duration};

/// Canonical operator URL used for both credential lookup and dispatch.
#[derive(Debug)]
pub struct Endpoint(Url);

impl Endpoint {
    /// Resolve an operator base URL to its managed protocol endpoint.
    ///
    /// # Errors
    /// The base must be HTTPS or HTTP on a literal loopback address, without credentials,
    /// a query, or a fragment.
    pub fn parse(base: &str) -> Result<Self, &'static str> {
        let mut url = Url::parse(base).map_err(|_| "Invalid managed service endpoint.")?;
        let loopback = url
            .host_str()
            .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if !url.has_host()
            || (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("Use an HTTPS operator endpoint or an HTTP loopback fixture.");
        }
        let path = format!("{}{}", url.path().trim_end_matches('/'), ENDPOINT);
        url.set_path(&path);
        Ok(Self(url))
    }

    /// Canonical base URL for restoring this exact credential route after restart.
    ///
    /// # Panics
    ///
    /// Panics if the URL lacks the protocol suffix. `parse` always appends it,
    /// so a panic means an `Endpoint` was built some other way.
    #[must_use]
    pub fn base(&self) -> &str {
        self.as_str()
            .strip_suffix(ENDPOINT)
            .expect("endpoint has protocol suffix")
    }

    /// Exact, canonical URL for the operator credential and local trust records.
    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Send one request to the validated endpoint, without redirects or a proxy.
///
/// # Errors
/// An invalid bearer, transport or HTTP failure, or an oversized or invalid reply.
pub async fn call(
    endpoint: &Endpoint,
    credential: &[u8],
    request: &Request,
) -> Result<Reply, String> {
    let token = std::str::from_utf8(credential)
        .ok()
        .filter(|s| s.len() >= 32 && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| String::from("Invalid managed account credential."))?;
    #[expect(
        deprecated,
        reason = "rustls deprecates ring for lacking post-quantum key exchange; we stay on ring until #1155"
    )]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(BuilderVerifierExt::with_platform_verifier)
        .map_err(|_| String::from("Could not configure operator TLS."))?
        .with_no_client_auth();
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .tls_backend_preconfigured(tls)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(300))
        .build()
        .map_err(|_| String::from("Could not configure the managed service client."))?;
    let mut response = client
        .post(endpoint.0.clone())
        .bearer_auth(token)
        .json(request)
        .send()
        .await
        .map_err(|_| {
            String::from(
                "The managed service did not confirm the request. Check its inventory before retrying.",
            )
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!(
            "The managed service refused or could not confirm the request (HTTP {}).",
            status.as_u16()
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| String::from("Incomplete managed service reply."))?
    {
        if chunk.len() > 32768 - bytes.len() {
            return Err(String::from("The managed service reply is too large."));
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| String::from("Unexpected managed service reply."))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_scope_matches_the_canonical_request_url() {
        for (base, expected) in [
            (
                "https://OPERATOR.example:443/tenant/",
                "https://operator.example/tenant",
            ),
            ("http://127.0.0.1:8080/", "http://127.0.0.1:8080"),
            ("http://[::1]:8080", "http://[::1]:8080"),
        ] {
            assert_eq!(
                Endpoint::parse(base).unwrap().as_str(),
                format!("{expected}{ENDPOINT}")
            );
        }
        for base in [
            "http://operator.example",
            "http://localhost",
            "https://user@operator.example",
            "https://operator.example/?q",
            "https://operator.example/#part",
        ] {
            assert!(Endpoint::parse(base).is_err(), "{base}");
        }
    }
}
