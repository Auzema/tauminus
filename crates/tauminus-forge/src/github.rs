// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `https://github.com/<owner>.png` over HTTPS.
//!
//! The request names the owner and nothing else. The client keeps no
//! cookies (reqwest is built without a cookie store), sends no referrer,
//! reads no proxy from the environment, and follows at most 3 redirects,
//! each only to `https` on github.com or the avatar host. The whole call
//! ends after 20 s. The body is read in chunks and dropped once it passes
//! 512 KiB, and it must start with a PNG, JPEG or WebP signature.

use std::sync::Arc;
use std::time::Duration;

use reqwest::{Client, StatusCode, Url, header, redirect};
use rustls::ClientConfig;
use rustls_platform_verifier::BuilderVerifierExt;
use tauminus_app::avatars::{AvatarFetchError, AvatarSource};
use tauminus_app::ports::BoxFuture;
use tauminus_domain::forge::{GithubOwner, ImageKind, MAX_AVATAR_BYTES};

/// Where github.com sends an avatar request.
pub const AVATAR_HOST: &str = "avatars.githubusercontent.com";
const FORGE_HOST: &str = "github.com";
/// The whole request, redirects and body included.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_REDIRECTS: usize = 3;
/// The tree draws avatars at 16 px; 64 covers a 4x screen.
const SIZE: u32 = 64;

/// The avatar URL of `owner`. The owner is a checked login, so it adds no
/// path segment, query or host.
#[must_use]
pub fn avatar_url(owner: &GithubOwner) -> String {
    format!("https://{FORGE_HOST}/{owner}.png?size={SIZE}")
}

/// Whether a redirect to `url` may be followed: `https` on the default port
/// to github.com or the avatar host, with no user or password.
#[must_use]
pub fn redirect_allowed(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && matches!(url.host_str(), Some(FORGE_HOST | AVATAR_HOST))
}

/// The avatar source over HTTPS.
#[derive(Debug)]
pub struct GithubAvatars {
    client: Result<Client, String>,
}

impl Default for GithubAvatars {
    fn default() -> Self {
        Self::new()
    }
}

impl GithubAvatars {
    /// A client that cannot be built makes every fetch fail; the tree then
    /// shows its icons.
    #[must_use]
    pub fn new() -> Self {
        Self { client: client() }
    }

    async fn get(&self, owner: &GithubOwner) -> Result<Vec<u8>, AvatarFetchError> {
        let client = self.client.as_ref().map_err(|e| failed(e.clone()))?;
        let mut response = client
            .get(avatar_url(owner))
            .header(header::ACCEPT, "image/png, image/jpeg, image/webp")
            .send()
            .await
            .map_err(|e| request_failed(&e))?;
        // The redirect policy already refused any other place; checked
        // again on the URL the body comes from.
        if !redirect_allowed(response.url()) {
            return Err(failed("redirected away from GitHub"));
        }
        if response.status() != StatusCode::OK {
            return Err(failed(format!("status {}", response.status().as_u16())));
        }
        check_type(
            response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
        )?;
        let mut body = Capped::new(MAX_AVATAR_BYTES);
        body.expect(response.content_length())?;
        while let Some(chunk) = response.chunk().await.map_err(|e| request_failed(&e))? {
            body.push(&chunk)?;
        }
        body.finish()
    }
}

impl AvatarSource for GithubAvatars {
    fn fetch<'a>(
        &'a self,
        owner: &'a GithubOwner,
    ) -> BoxFuture<'a, Result<Vec<u8>, AvatarFetchError>> {
        Box::pin(async move {
            tokio::time::timeout(FETCH_TIMEOUT, self.get(owner))
                .await
                .unwrap_or_else(|_| Err(failed("timed out")))
        })
    }
}

fn failed(why: impl Into<String>) -> AvatarFetchError {
    AvatarFetchError::Failed(why.into())
}

/// A transport error without its URL.
fn request_failed(e: &reqwest::Error) -> AvatarFetchError {
    let what = if e.is_timeout() {
        "timed out"
    } else if e.is_connect() {
        "could not connect"
    } else if e.is_redirect() {
        "too many redirects"
    } else {
        "the request failed"
    };
    failed(what)
}

/// A declared type other than the three formats is refused. A missing one
/// is left to the bytes, which decide in every case.
fn check_type(content_type: Option<&str>) -> Result<(), AvatarFetchError> {
    let Some(value) = content_type else {
        return Ok(());
    };
    let essence = value
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if matches!(essence.as_str(), "image/png" | "image/jpeg" | "image/webp") {
        Ok(())
    } else {
        Err(AvatarFetchError::NotAnImage)
    }
}

/// A body read in chunks that stops at `limit` bytes.
#[derive(Debug)]
struct Capped {
    out: Vec<u8>,
    limit: usize,
}

impl Capped {
    fn new(limit: usize) -> Self {
        Self {
            out: Vec::new(),
            limit,
        }
    }

    /// A declared length over the limit is refused before any byte is read.
    fn expect(&mut self, length: Option<u64>) -> Result<(), AvatarFetchError> {
        match length.map(usize::try_from) {
            Some(Ok(n)) if n <= self.limit => {
                self.out.reserve_exact(n);
                Ok(())
            }
            Some(_) => Err(AvatarFetchError::TooLarge),
            None => Ok(()),
        }
    }

    /// A chunk that takes the body past the limit ends the read: a server
    /// that lies about the length or sends none is cut off here.
    fn push(&mut self, chunk: &[u8]) -> Result<(), AvatarFetchError> {
        if chunk.len() > self.limit - self.out.len() {
            return Err(AvatarFetchError::TooLarge);
        }
        self.out.extend_from_slice(chunk);
        Ok(())
    }

    fn finish(self) -> Result<Vec<u8>, AvatarFetchError> {
        ImageKind::sniff(&self.out).ok_or(AvatarFetchError::NotAnImage)?;
        Ok(self.out)
    }
}

/// HTTPS with the OS's certificates, no proxy, no cookies, no referrer, and
/// the redirect rule above.
fn client() -> Result<Client, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .and_then(BuilderVerifierExt::with_platform_verifier)
        .map_err(|e| format!("TLS: {e}"))?
        .with_no_client_auth();
    Client::builder()
        .tls_backend_preconfigured(tls)
        .redirect(redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                attempt.error("too many redirects")
            } else if redirect_allowed(attempt.url()) {
                attempt.follow()
            } else {
                attempt.stop()
            }
        }))
        .referer(false)
        .no_proxy()
        .https_only(true)
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(FETCH_TIMEOUT)
        .user_agent("Tauminus")
        .build()
        .map_err(|e| format!("avatar client: {}", e.without_url()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

    fn url(text: &str) -> Url {
        Url::parse(text).unwrap()
    }

    #[test]
    fn the_request_names_the_owner_and_nothing_else() {
        let owner = GithubOwner::parse("KKloudTarus").unwrap();
        assert_eq!(
            avatar_url(&owner),
            "https://github.com/kkloudtarus.png?size=64"
        );
        let parsed = url(&avatar_url(&owner));
        assert_eq!(parsed.host_str(), Some("github.com"));
        assert_eq!(parsed.path(), "/kkloudtarus.png");
    }

    #[test]
    fn only_https_redirects_to_github_and_its_avatar_host_are_followed() {
        for ok in [
            "https://avatars.githubusercontent.com/u/1?v=4&size=64",
            "https://github.com/octo.png?size=64",
        ] {
            assert!(redirect_allowed(&url(ok)), "{ok}");
        }
        for refused in [
            "http://avatars.githubusercontent.com/u/1",
            "https://avatars.githubusercontent.com:8443/u/1",
            "https://user@avatars.githubusercontent.com/u/1",
            "https://evil.example/u/1",
            "https://avatars.githubusercontent.com.evil.example/u/1",
            "https://127.0.0.1/u/1",
            "file:///etc/passwd",
            "data:image/png;base64,AAAA",
        ] {
            assert!(!redirect_allowed(&url(refused)), "{refused}");
        }
    }

    #[test]
    fn a_declared_type_other_than_the_three_formats_is_refused() {
        for ok in [
            None,
            Some("image/png"),
            Some("image/jpeg"),
            Some("IMAGE/WEBP; q=1"),
        ] {
            assert_eq!(check_type(ok), Ok(()), "{ok:?}");
        }
        for bad in ["image/gif", "image/svg+xml", "text/html", ""] {
            assert_eq!(check_type(Some(bad)), Err(AvatarFetchError::NotAnImage));
        }
    }

    #[test]
    fn the_size_cap_holds_while_streaming() {
        // A declared length over the cap is refused before reading.
        let mut body = Capped::new(MAX_AVATAR_BYTES);
        assert_eq!(
            body.expect(Some(MAX_AVATAR_BYTES as u64 + 1)),
            Err(AvatarFetchError::TooLarge)
        );
        // No length, or a lying one: the chunk that crosses the cap stops it.
        let mut body = Capped::new(MAX_AVATAR_BYTES);
        body.expect(Some(10)).unwrap();
        body.push(PNG).unwrap();
        let chunk = vec![0; 64 * 1024];
        let mut pushed = PNG.len();
        let refused = loop {
            match body.push(&chunk) {
                Ok(()) => pushed += chunk.len(),
                Err(e) => break e,
            }
        };
        assert_eq!(refused, AvatarFetchError::TooLarge);
        assert!(pushed <= MAX_AVATAR_BYTES);
        assert!(body.out.len() <= MAX_AVATAR_BYTES);
        // Exactly at the cap is fine.
        let mut body = Capped::new(16);
        body.push(PNG).unwrap();
        body.push(&[0; 8]).unwrap();
        assert_eq!(body.finish().unwrap().len(), 16);
    }

    #[test]
    fn a_body_is_accepted_only_with_an_image_signature() {
        for (bytes, ok) in [
            (PNG.to_vec(), true),
            (vec![0xff, 0xd8, 0xff, 0xe0], true),
            (b"RIFF\0\0\0\0WEBPVP8 ".to_vec(), true),
            (b"GIF89a".to_vec(), false),
            (b"<html>".to_vec(), false),
            (Vec::new(), false),
        ] {
            let mut body = Capped::new(MAX_AVATAR_BYTES);
            body.push(&bytes).unwrap();
            assert_eq!(body.finish().is_ok(), ok);
        }
    }

    #[test]
    fn the_client_builds() {
        assert!(GithubAvatars::new().client.is_ok());
    }
}
