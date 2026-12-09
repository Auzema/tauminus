// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub(super) const KEY_ID: &str = "fixture-228-s3-access-id";

/// A bucket in memory behind HTTP/1.1, one request per connection. With
/// `conditional` off it answers `If-None-Match` with 501, as a service
/// that does not take it. Lists two keys a page.
#[derive(Default)]
pub(super) struct Bucket {
    pub(super) objects: Mutex<BTreeMap<String, Vec<u8>>>,
    pub(super) seen: Mutex<Vec<(String, String, bool)>>,
    /// Headers as received, keyed by the raw target of each successful PUT.
    pub(super) put_headers: Mutex<BTreeMap<String, BTreeMap<String, String>>>,
    pub(super) quirk: Quirk,
    /// Keys a listing page holds; 2 when 0.
    pub(super) page: usize,
}

/// How the bucket strays from the plain service, one at a time.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub(super) enum Quirk {
    #[default]
    None,
    /// Answers `If-None-Match` with 501, as a service that does not take it.
    Unconditional,
    /// Refuses `If-None-Match` with 400 `NotImplemented`.
    Refuse400,
    /// Refuses every request with 403.
    Deny,
    /// Each page also lists the key the last one ended with.
    Duplicate,
    /// Reads a request body 8 KiB each 100 ms.
    Slow,
    /// Answers a `GET` of an object with a megabyte's length, then nothing.
    Hang,
}

/// What a request said.
struct Asked {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

/// Reads one request, the body `slow`ly if asked.
fn read_request(stream: &TcpStream, slow: bool) -> Asked {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let mut parts = line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let mut headers = BTreeMap::new();
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).unwrap();
        let header = header.trim_end();
        if header.is_empty() {
            break;
        }
        let (name, value) = header.split_once(':').unwrap();
        headers.insert(name.to_ascii_lowercase(), value.trim().to_owned());
    }
    let length: usize = headers
        .get("content-length")
        .map_or(0, |l| l.parse().unwrap());
    let mut body = vec![0; length];
    for piece in body.chunks_mut(if slow { 8 * 1024 } else { length.max(1) }) {
        reader.read_exact(piece).unwrap();
        if slow {
            std::thread::park_timeout(Duration::from_millis(100));
        }
    }
    Asked {
        method,
        target,
        headers,
        body,
    }
}

fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() + 1 {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn respond(stream: &mut TcpStream, status: &str, body: &[u8]) {
    let head = format!(
        "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes()).unwrap();
    stream.write_all(body).unwrap();
}

impl Bucket {
    pub(super) fn serve(self: Arc<Self>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { return };
                self.answer(stream);
            }
        });
        format!("http://{address}")
    }

    /// A `ListObjectsV2` page of two keys, past the token.
    fn listing(
        objects: &BTreeMap<String, Vec<u8>>,
        query: &str,
        page: usize,
        duplicate: bool,
    ) -> String {
        let query: BTreeMap<String, String> = query
            .split('&')
            .filter_map(|p| p.split_once('='))
            .map(|(k, v)| (decode(k), decode(v)))
            .collect();
        let prefix = query.get("prefix").cloned().unwrap_or_default();
        let after = query.get("continuation-token").cloned().unwrap_or_default();
        let keys: Vec<&String> = objects
            .keys()
            .filter(|k| k.starts_with(&prefix) && **k > after)
            .collect();
        let mut xml = String::from("<ListBucketResult>");
        if duplicate && !after.is_empty() {
            let _ = write!(xml, "<Contents><Key>{after}</Key></Contents>");
        }
        for k in keys.iter().take(page) {
            let _ = write!(
                xml,
                "<Contents><Key>{}</Key></Contents>",
                k.replace('&', "&amp;")
            );
        }
        if keys.len() > page {
            let _ = write!(
                xml,
                "<IsTruncated>true</IsTruncated><NextContinuationToken>{}</NextContinuationToken>",
                keys[page - 1]
            );
        } else {
            xml.push_str("<IsTruncated>false</IsTruncated>");
        }
        xml.push_str("</ListBucketResult>");
        xml
    }

    fn answer(&self, mut stream: TcpStream) {
        let Asked {
            method,
            target,
            headers,
            body,
        } = read_request(&stream, self.quirk == Quirk::Slow);
        let signed = headers
            .get("authorization")
            .is_some_and(|a| a.starts_with(&format!("AWS4-HMAC-SHA256 Credential={KEY_ID}/")));
        let (path, query) = target.split_once('?').unwrap_or((&target, ""));
        self.seen
            .lock()
            .unwrap()
            .push((method.clone(), decode(path), signed));
        if self.quirk == Quirk::Deny {
            return respond(
                &mut stream,
                "403 Forbidden",
                b"<Error><Code>AccessDenied</Code></Error>",
            );
        }
        let key = decode(path).trim_start_matches("/bucket/").to_owned();
        let mut objects = self.objects.lock().unwrap();
        match method.as_str() {
            "GET" if path == "/bucket" => {
                let xml = Self::listing(
                    &objects,
                    query,
                    if self.page == 0 { 2 } else { self.page },
                    self.quirk == Quirk::Duplicate,
                );
                respond(&mut stream, "200 OK", xml.as_bytes());
            }
            "GET" if self.quirk == Quirk::Hang => {
                let head = "HTTP/1.1 200 OK\r\ncontent-length: 1048576\r\n\r\n";
                stream.write_all(head.as_bytes()).unwrap();
                drop(objects);
                std::thread::park_timeout(Duration::from_secs(5));
            }
            "GET" | "HEAD" => match objects.get(&key) {
                Some(bytes) if method == "GET" => respond(&mut stream, "200 OK", bytes),
                Some(_) => respond(&mut stream, "200 OK", b""),
                None => respond(
                    &mut stream,
                    "404 Not Found",
                    b"<Error><Code>NoSuchKey</Code></Error>",
                ),
            },
            "PUT" => {
                if headers.contains_key("if-none-match") {
                    if self.quirk == Quirk::Refuse400 {
                        return respond(
                            &mut stream,
                            "400 Bad Request",
                            b"<Error><Code>NotImplemented</Code></Error>",
                        );
                    }
                    if self.quirk == Quirk::Unconditional {
                        return respond(
                            &mut stream,
                            "501 Not Implemented",
                            b"<Error><Code>NotImplemented</Code></Error>",
                        );
                    }
                    if objects.contains_key(&key) {
                        return respond(
                            &mut stream,
                            "412 Precondition Failed",
                            b"<Error><Code>PreconditionFailed</Code></Error>",
                        );
                    }
                }
                self.put_headers.lock().unwrap().insert(target, headers);
                objects.insert(key, body);
                respond(&mut stream, "200 OK", b"");
            }
            "DELETE" => {
                objects.remove(&key);
                respond(&mut stream, "204 No Content", b"");
            }
            _ => respond(&mut stream, "405 Method Not Allowed", b""),
        }
    }
}
