// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The newest release of an agent CLI's npm package, from
//! `https://registry.npmjs.org/-/package/<name>/dist-tags` (spec 22.3).
//!
//! The request names the package and nothing else: no cookies, no referrer,
//! no proxy from the environment, and no redirect is followed. The whole
//! call ends after 10 s. The body is read in chunks and dropped once it
//! reaches 256 KiB; only its `latest` tag is kept, and the caller keeps that
//! only when it is a plain version.

use std::time::Duration;

use reqwest::{Client, StatusCode, header, redirect};
use tauminus_app::ports::{BoxFuture, ReleaseRegistry};
use tauminus_domain::agent_release::CliPackage;

use crate::github::tls;

const REGISTRY: &str = "https://registry.npmjs.org";
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// A package's dist-tags are a few KiB; Codex's, with its many tags, about 16.
const MAX_BODY: usize = 256 * 1024;

/// The dist-tags URL of `name`. A scoped name's `/` is escaped, as npm does.
/// The names are fixed in [`tauminus_domain::agent_release`], so they add no
/// path, query or host.
#[must_use]
pub fn dist_tags_url(name: &str) -> String {
    dist_tags_at(REGISTRY, name)
}

fn dist_tags_at(base: &str, name: &str) -> String {
    format!("{base}/-/package/{}/dist-tags", name.replace('/', "%2f"))
}

/// npm's registry over HTTPS.
#[derive(Debug)]
pub struct NpmReleases {
    client: Result<Client, String>,
    /// `https://registry.npmjs.org`; a local server in tests.
    base: String,
}

impl Default for NpmReleases {
    fn default() -> Self {
        Self::new()
    }
}

impl NpmReleases {
    /// A client that cannot be built makes every read fail; the rows then
    /// say why.
    #[must_use]
    pub fn new() -> Self {
        Self {
            client: tls().and_then(|tls| {
                client(
                    Client::builder()
                        .tls_backend_preconfigured(tls)
                        .https_only(true),
                )
            }),
            base: REGISTRY.to_owned(),
        }
    }

    async fn get(&self, name: &str) -> Result<String, String> {
        let client = self.client.as_ref().map_err(Clone::clone)?;
        let mut response = client
            .get(dist_tags_at(&self.base, name))
            .header(header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| request_failed(&e))?;
        if response.status() != StatusCode::OK {
            return Err(format!("npm answered {}", response.status().as_u16()));
        }
        if response
            .content_length()
            .is_some_and(|n| n > MAX_BODY as u64)
        {
            return Err("npm's answer was too large".to_owned());
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| request_failed(&e))? {
            if chunk.len() > MAX_BODY - body.len() {
                return Err("npm's answer was too large".to_owned());
            }
            body.extend_from_slice(&chunk);
        }
        latest(&body)
    }
}

impl ReleaseRegistry for NpmReleases {
    fn latest<'a>(&'a self, package: &'a CliPackage) -> BoxFuture<'a, Result<String, String>> {
        Box::pin(async move {
            tokio::time::timeout(FETCH_TIMEOUT, self.get(package.name))
                .await
                .unwrap_or_else(|_| Err("npm timed out".to_owned()))
        })
    }
}

/// The `latest` tag of a dist-tags document.
fn latest(body: &[u8]) -> Result<String, String> {
    let unreadable = || "npm's answer was unreadable".to_owned();
    let tags: serde_json::Value = serde_json::from_slice(body).map_err(|_| unreadable())?;
    tags.get("latest")
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(unreadable)
}

/// A transport error without its URL.
fn request_failed(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "npm timed out"
    } else if e.is_connect() {
        "could not reach npm"
    } else {
        "the request to npm failed"
    }
    .to_owned()
}

/// No redirect, proxy, cookie or referrer.
fn client(builder: reqwest::ClientBuilder) -> Result<Client, String> {
    builder
        .redirect(redirect::Policy::none())
        .referer(false)
        .no_proxy()
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(FETCH_TIMEOUT)
        .user_agent("Tauminus")
        .build()
        .map_err(|e| format!("npm client: {}", e.without_url()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_names_the_package_and_nothing_else() {
        assert_eq!(
            dist_tags_url("@anthropic-ai/claude-code"),
            "https://registry.npmjs.org/-/package/@anthropic-ai%2fclaude-code/dist-tags"
        );
        assert_eq!(
            dist_tags_url("opencode-ai"),
            "https://registry.npmjs.org/-/package/opencode-ai/dist-tags"
        );
    }

    #[test]
    fn only_the_latest_tag_is_read() {
        assert_eq!(
            latest(br#"{"stable":"2.1.3","latest":"2.1.4","next":"2.2.0-beta"}"#),
            Ok("2.1.4".to_owned())
        );
        for bad in [&b"{}"[..], br#"{"latest":7}"#, b"<html>", b""] {
            assert!(latest(bad).is_err(), "{}", String::from_utf8_lossy(bad));
        }
    }

    #[test]
    fn the_client_builds() {
        assert!(NpmReleases::new().client.is_ok());
    }

    mod end_to_end {
        //! `get` against a local HTTP server, without TLS, as for avatars.

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        use super::*;

        /// Answers by the package in the path.
        async fn serve() -> u16 {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            tokio::spawn(async move {
                loop {
                    let Ok((mut stream, _)) = listener.accept().await else {
                        return;
                    };
                    tokio::spawn(async move {
                        let mut head = Vec::new();
                        let mut buf = [0; 1024];
                        while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                            match stream.read(&mut buf).await {
                                Ok(0) | Err(_) => return,
                                Ok(n) => head.extend_from_slice(&buf[..n]),
                            }
                        }
                        let head = String::from_utf8_lossy(&head).into_owned();
                        let path = head.split(' ').nth(1).unwrap_or_default();
                        let name = path
                            .strip_prefix("/-/package/")
                            .and_then(|p| p.strip_suffix("/dist-tags"))
                            .unwrap_or_default();
                        let json = "content-type: application/json\r\n";
                        let (status, extra, body): (&str, String, Vec<u8>) = match name {
                            "@scope%2fok" => {
                                ("200 OK", json.into(), br#"{"latest":"2.1.4"}"#.to_vec())
                            }
                            "moved" => (
                                "302 Found",
                                "location: /-/package/@scope%2fok/dist-tags\r\n".into(),
                                Vec::new(),
                            ),
                            "huge" => ("200 OK", json.into(), vec![b' '; MAX_BODY + 1]),
                            "html" => ("200 OK", String::new(), b"<html>".to_vec()),
                            _ => ("404 Not Found", String::new(), Vec::new()),
                        };
                        let _ = stream
                            .write_all(
                                format!(
                                    "HTTP/1.1 {status}\r\n{extra}content-length: {}\r\nconnection: close\r\n\r\n",
                                    body.len()
                                )
                                .as_bytes(),
                            )
                            .await;
                        let _ = stream.write_all(&body).await;
                    });
                }
            });
            port
        }

        fn local(port: u16) -> NpmReleases {
            NpmReleases {
                // The same client without `https_only`.
                client: client(Client::builder().tls_backend_preconfigured(tls().unwrap())),
                base: format!("http://127.0.0.1:{port}"),
            }
        }

        #[tokio::test]
        async fn the_latest_tag_comes_back_for_a_scoped_package() {
            let npm = local(serve().await);
            let package = CliPackage { name: "@scope/ok" };
            assert_eq!(npm.latest(&package).await, Ok("2.1.4".to_owned()));
        }

        #[tokio::test]
        async fn a_redirect_status_or_body_out_of_bounds_is_refused() {
            let npm = local(serve().await);
            for (name, why) in [
                ("moved", "npm answered 302"),
                ("missing", "npm answered 404"),
                ("huge", "npm's answer was too large"),
                ("html", "npm's answer was unreadable"),
            ] {
                assert_eq!(npm.get(name).await, Err(why.to_owned()), "{name}");
            }
        }

        #[tokio::test]
        async fn a_closed_port_is_a_failed_read_without_its_url() {
            let port = {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                listener.local_addr().unwrap().port()
            };
            let err = local(port).get("ok").await.unwrap_err();
            assert_eq!(err, "could not reach npm");
        }
    }
}
