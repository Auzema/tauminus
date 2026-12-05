// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The rules of the preview view (ADR 0046) that need no network: which
//! HTTP/1.1 request heads a preview forward lets through, where a request
//! ends, which addresses the view may load, and how a failed load is named.
//!
//! Cross-origin requests are refused: `Sec-Fetch-Site` may only be
//! `same-origin` or `none`, and an `Origin` must be this listener's own.
//! The prod read-only gate passes only bodiless `GET`, `HEAD` and `OPTIONS`
//! without method overrides. A `GET` that changes state by itself is out
//! of scope.
//!
//! The listener in the SSH adapter feeds the bytes a page sends to a
//! [`HeadGate`], which says what goes on to the host and when to stop. No
//! byte of a head reaches the host before [`judge_head`] has passed it.

use std::ops::Range;

use memchr::memmem;
use thiserror::Error;

use crate::forward::clean_text;

/// A request head, terminator included, is at most this many bytes.
pub const MAX_HEAD: usize = 16_384;
/// A chunk-size line, extension included, is at most this many bytes.
pub const MAX_CHUNK_LINE: usize = 128;
/// The longest a request method may be.
const MAX_METHOD: usize = 32;
/// The value of a refused Host header kept for the dialog, in bytes.
const MAX_HOST_KEPT: usize = 64;
/// The first bytes of the reply to a protocol upgrade that was granted.
const SWITCHING: &[u8] = b"HTTP/1.1 101";

/// What the head rules need to know about one preview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadPolicy {
    /// The port of the preview listener on 127.0.0.1. The only Host a
    /// request may name is `127.0.0.1:<port>`.
    pub port: u16,
    /// A prod host without Allow writes: only `GET`, `HEAD` and `OPTIONS`
    /// pass, and no protocol upgrade.
    pub read_only: bool,
}

impl HeadPolicy {
    fn host_matches(self, value: &[u8]) -> bool {
        let want = format!("127.0.0.1:{}", self.port);
        value.eq_ignore_ascii_case(want.as_bytes())
    }
}

/// Why a head was refused, for the counts the dialog shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum RefusalClass {
    /// The first bytes are not a request line: TLS, a SOCKS greeting,
    /// binary.
    NotHttp,
    /// No head ended within [`MAX_HEAD`] bytes.
    TooLarge,
    /// A byte or a line that RFC 9110 does not allow.
    Syntax,
    /// A version other than HTTP/1.1.
    Version,
    /// `CONNECT` or `TRACE`.
    Method,
    /// A Host header that is missing, repeated or not the preview's.
    Host,
    /// `Sec-Fetch-Site: cross-site`.
    CrossSite,
    /// Content-Length and Transfer-Encoding that two parsers could read
    /// differently.
    Framing,
    /// An upgrade other than WebSocket, or with a body.
    Upgrade,
    /// A write method or an upgrade on a prod host without Allow writes.
    ReadOnly,
    /// No complete head in time.
    Timeout,
}

impl RefusalClass {
    /// How many classes there are, for a table of counts.
    pub const COUNT: usize = 11;

    /// Every class, in index order.
    pub const ALL: [Self; Self::COUNT] = [
        Self::NotHttp,
        Self::TooLarge,
        Self::Syntax,
        Self::Version,
        Self::Method,
        Self::Host,
        Self::CrossSite,
        Self::Framing,
        Self::Upgrade,
        Self::ReadOnly,
        Self::Timeout,
    ];

    /// The class's place in a table of counts.
    pub fn index(self) -> usize {
        self as usize
    }
}

/// A refused head: the status of the fixed reply, if one is sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub class: RefusalClass,
    /// `None` closes without a reply.
    pub status: Option<u16>,
    /// The Host value that was refused, cleaned and cut to 64 bytes.
    pub host: Option<String>,
}

impl Refusal {
    fn new(class: RefusalClass, status: u16) -> Self {
        Self {
            class,
            status: Some(status),
            host: None,
        }
    }

    fn silent(class: RefusalClass) -> Self {
        Self {
            class,
            status: None,
            host: None,
        }
    }

    /// The reply for this refusal: at most 160 bytes, naming nothing of the
    /// request, then `Connection: close`.
    pub fn reply(&self) -> Option<Vec<u8>> {
        self.status.map(reply_for)
    }
}

/// The fixed reply of `status`. Every one is under 160 bytes.
pub fn reply_for(status: u16) -> Vec<u8> {
    let reason = match status {
        400 => "Bad Request",
        403 => "Forbidden",
        405 => "Method Not Allowed",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        501 => "Not Implemented",
        505 => "HTTP Version Not Supported",
        _ => "Error",
    };
    let allow = if status == 405 {
        "Allow: GET, HEAD, OPTIONS\r\n"
    } else {
        ""
    };
    format!("HTTP/1.1 {status} {reason}\r\n{allow}Content-Length: 0\r\nConnection: close\r\n\r\n")
        .into_bytes()
}

/// How the body after a head is framed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Body {
    None,
    Length(u64),
    Chunked,
}

/// What a head that passed asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadInfo {
    pub body: Body,
    /// A WebSocket upgrade.
    pub upgrade: bool,
}

/// The verdict on one request head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HeadVerdict {
    Pass(HeadInfo),
    Refuse(Refusal),
}

fn is_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'.'
                | b'^'
                | b'_'
                | b'`'
                | b'|'
                | b'~'
        )
}

fn is_token(bytes: &[u8]) -> bool {
    !bytes.is_empty() && bytes.iter().all(|b| is_token_byte(*b))
}

fn trim_ows(mut bytes: &[u8]) -> &[u8] {
    while let [first, rest @ ..] = bytes {
        if matches!(first, b' ' | b'\t') {
            bytes = rest;
        } else {
            break;
        }
    }
    while let [rest @ .., last] = bytes {
        if matches!(last, b' ' | b'\t') {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

/// A control byte other than tab, carriage return and line feed.
fn is_forbidden_control(b: u8) -> bool {
    (b < 0x20 && !matches!(b, b'\t' | b'\r' | b'\n')) || b == 0x7f
}

/// Judges one request head, from its first byte to its `CRLF CRLF`. Pure,
/// O(h) in the head's h bytes, h at most [`MAX_HEAD`].
pub fn judge_head(head: &[u8], policy: HeadPolicy) -> HeadVerdict {
    match judge(head, policy) {
        Ok(info) => HeadVerdict::Pass(info),
        Err(refusal) => HeadVerdict::Refuse(refusal),
    }
}

fn judge(head: &[u8], policy: HeadPolicy) -> Result<HeadInfo, Refusal> {
    use RefusalClass as C;
    if head.len() > MAX_HEAD {
        return Err(Refusal::new(C::TooLarge, 431));
    }
    let first_line_end = memmem::find(head, b"\r\n").unwrap_or(head.len());
    if !looks_like_request_line(&head[..first_line_end]) {
        return Err(Refusal::silent(C::NotHttp));
    }
    if let Some(syntax) = syntax_error(head, 0) {
        return Err(syntax);
    }
    let Some(body) = head.strip_suffix(b"\r\n\r\n") else {
        return Err(Refusal::new(C::Syntax, 400));
    };
    let mut lines = body.split(|b| *b == b'\n').map(|line| {
        // Every LF follows a CR here, which `syntax_error` checked.
        line.strip_suffix(b"\r").unwrap_or(line)
    });
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(|b| *b == b' ');
    let (Some(method), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(Refusal::new(C::Syntax, 400));
    };
    if version != b"HTTP/1.1" {
        return Err(if version.starts_with(b"HTTP/") {
            Refusal::new(C::Version, 505)
        } else {
            Refusal::new(C::Syntax, 400)
        });
    }
    if method == b"CONNECT" || method == b"TRACE" {
        return Err(Refusal::new(C::Method, 405));
    }
    // Origin form only, plus `*` for OPTIONS. Absolute and authority forms
    // would name another host than the one Host checks.
    let origin_form = target.first() == Some(&b'/');
    let asterisk = target == b"*" && method == b"OPTIONS";
    if !(origin_form || asterisk) || !target.iter().all(|b| (0x21..=0x7e).contains(b)) {
        return Err(Refusal::new(C::Syntax, 400));
    }

    let mut hosts: Vec<&[u8]> = Vec::new();
    let mut lengths: Vec<&[u8]> = Vec::new();
    let mut encodings: Vec<&[u8]> = Vec::new();
    let mut upgrades: Vec<&[u8]> = Vec::new();
    let mut fetch_sites: Vec<&[u8]> = Vec::new();
    let mut origins: Vec<&[u8]> = Vec::new();
    let mut overrides = false;
    for line in lines {
        if matches!(line.first(), Some(b' ' | b'\t')) {
            // Obsolete line folding.
            return Err(Refusal::new(C::Syntax, 400));
        }
        let Some(colon) = line.iter().position(|b| *b == b':') else {
            return Err(Refusal::new(C::Syntax, 400));
        };
        let (name, value) = (&line[..colon], trim_ows(&line[colon + 1..]));
        if !is_token(name) {
            // Also a space before the colon.
            return Err(Refusal::new(C::Syntax, 400));
        }
        match classify(name) {
            None => {}
            // Spelled with an underscore: a parser that folds `_` to `-`
            // reads it as the header it aliases, and this check would not.
            Some(known) if name.contains(&b'_') && known != Known::Override => {
                return Err(Refusal::new(C::Syntax, 400));
            }
            Some(Known::Host) => hosts.push(value),
            Some(Known::Length) => lengths.push(value),
            Some(Known::Encoding) => encodings.push(value),
            Some(Known::Upgrade) => upgrades.push(value),
            Some(Known::FetchSite) => fetch_sites.push(value),
            Some(Known::Origin) => origins.push(value),
            Some(Known::Override) => overrides = true,
        }
    }

    check_host(&hosts, policy)?;
    if !same_origin(policy.port, &fetch_sites, &origins) {
        return Err(Refusal::new(C::CrossSite, 403));
    }

    let body = framing(&lengths, &encodings)?;

    if policy.read_only && !is_plain_read(method, target, body, overrides, !upgrades.is_empty()) {
        return Err(Refusal::new(C::ReadOnly, 405));
    }
    let upgrade = match upgrades.as_slice() {
        [] => false,
        [value] if value.eq_ignore_ascii_case(b"websocket") && body == Body::None => true,
        [_] => return Err(Refusal::new(C::Upgrade, 501)),
        _ => return Err(Refusal::new(C::Syntax, 400)),
    };
    Ok(HeadInfo { body, upgrade })
}

/// The headers this module reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Known {
    Host,
    Length,
    Encoding,
    Upgrade,
    FetchSite,
    Origin,
    /// A method override header: `GET` that a framework reads as a write.
    Override,
}

/// The header names this module reads, in their folded spelling (see
/// [`fold`]).
const KNOWN: [(&[u8], Known); 6] = [
    (b"host", Known::Host),
    (b"content-length", Known::Length),
    (b"transfer-encoding", Known::Encoding),
    (b"upgrade", Known::Upgrade),
    (b"sec-fetch-site", Known::FetchSite),
    (b"origin", Known::Origin),
];

/// The method override header names, folded. The one list: the head check
/// reads it for `GET`s and nothing else spells them.
const OVERRIDE_HEADERS: [&[u8]; 3] = [
    b"x-http-method-override",
    b"x-method-override",
    b"x-http-method",
];

/// The one fold of a header name byte: `_` to `-`, ASCII lowercase. A
/// parser that maps `_` to `-` (CGI and Rack style environments) reads
/// `Content_Length` as `Content-Length`, so every check compares names
/// through this fold, and a name that needed the `_` to match is refused
/// unless it only names an override header.
const fn fold(b: u8) -> u8 {
    if b == b'_' {
        b'-'
    } else {
        b.to_ascii_lowercase()
    }
}

/// Whether `name`, folded, is `folded_want`. O(name length), no allocation.
fn folds_to(name: &[u8], folded_want: &[u8]) -> bool {
    name.len() == folded_want.len() && name.iter().zip(folded_want).all(|(a, b)| fold(*a) == *b)
}

/// Which header `name` is, by its fold. O(1): nine comparisons, each ending
/// at the first byte that differs.
fn classify(name: &[u8]) -> Option<Known> {
    KNOWN
        .iter()
        .find(|(want, _)| folds_to(name, want))
        .map(|(_, known)| *known)
        .or_else(|| {
            OVERRIDE_HEADERS
                .iter()
                .any(|want| folds_to(name, want))
                .then_some(Known::Override)
        })
}

/// Exactly one Host header, naming this listener.
fn check_host(hosts: &[&[u8]], policy: HeadPolicy) -> Result<(), Refusal> {
    let [host] = hosts else {
        return Err(Refusal::new(RefusalClass::Host, 400));
    };
    if !policy.host_matches(host) {
        let mut refusal = Refusal::new(RefusalClass::Host, 421);
        refusal.host = Some(keep_host(host));
        return Err(refusal);
    }
    Ok(())
}

/// Whether the fetch metadata and `Origin` headers say the request comes
/// from this listener's own origin or the address bar. A page of another
/// preview, or of any other origin, reaches this listener at the right
/// Host, so only `same-origin` and `none` pass, and an `Origin` must be
/// exactly ours.
fn same_origin(port: u16, fetch_sites: &[&[u8]], origins: &[&[u8]]) -> bool {
    let own = preview_origin(port);
    let fetch_ok = fetch_sites
        .iter()
        .all(|v| v.eq_ignore_ascii_case(b"same-origin") || v.eq_ignore_ascii_case(b"none"));
    let origin_ok = match origins {
        [] => true,
        [one] => one.eq_ignore_ascii_case(own.as_bytes()),
        _ => false,
    };
    fetch_ok && origin_ok
}

/// A bodiless `GET`, `HEAD` or `OPTIONS` with no upgrade, no method
/// override header and no `_method` query key. A body, an override or
/// `_method` turns a read into a write at a framework that honours them.
fn is_plain_read(method: &[u8], target: &[u8], body: Body, overrides: bool, upgrade: bool) -> bool {
    let query_override = target.iter().position(|b| *b == b'?').is_some_and(|q| {
        target[q + 1..]
            .split(|b| matches!(b, b'&' | b'#'))
            .filter_map(|pair| pair.split(|b| *b == b'=').next())
            .any(key_is_override)
    });
    matches!(method, b"GET" | b"HEAD" | b"OPTIONS")
        && !upgrade
        && body == Body::None
        && !overrides
        && !query_override
}

/// One decoding of a query key: `%XX` to its byte and `+` to a space.
/// `None` when a `%` is not followed by two hex digits.
fn percent_decode(key: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(key.len());
    let mut i = 0;
    while i < key.len() {
        match key[i] {
            b'%' => {
                let hex = key.get(i + 1..i + 3)?;
                let text = std::str::from_utf8(hex).ok()?;
                out.push(u8::from_str_radix(text, 16).ok()?);
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Some(out)
}

/// Whether a query key may be a method override on a prod host. Fails
/// closed: the key is decoded up to three times, since a framework may
/// decode more than once, and one that cannot be decoded, is not UTF-8, or
/// still holds a percent sequence after that is refused, as is any stage
/// that reads `_method` in any case.
fn key_is_override(raw: &[u8]) -> bool {
    let mut key = raw.to_vec();
    for _ in 0..3 {
        let Some(decoded) = percent_decode(&key) else {
            return true;
        };
        let Ok(text) = std::str::from_utf8(&decoded) else {
            return true;
        };
        if text.eq_ignore_ascii_case("_method") {
            return true;
        }
        if decoded == key {
            return false;
        }
        key = decoded;
    }
    // Still changing after three rounds: not a key a person typed.
    true
}

/// The body framing of a request, or why two parsers could disagree.
fn framing(lengths: &[&[u8]], encodings: &[&[u8]]) -> Result<Body, Refusal> {
    use RefusalClass as C;
    if lengths.len() > 1 || encodings.len() > 1 || (!lengths.is_empty() && !encodings.is_empty()) {
        return Err(Refusal::new(C::Framing, 400));
    }
    if let [encoding] = encodings {
        return if encoding.eq_ignore_ascii_case(b"chunked") {
            Ok(Body::Chunked)
        } else {
            Err(Refusal::new(C::Framing, 501))
        };
    }
    let Some(length) = lengths.first() else {
        return Ok(Body::None);
    };
    if length.is_empty() || !length.iter().all(u8::is_ascii_digit) {
        return Err(Refusal::new(C::Framing, 400));
    }
    // Digits only, so a parse failure is an overflow.
    let n: u64 = std::str::from_utf8(length)
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| Refusal::new(C::Framing, 400))?;
    Ok(if n == 0 { Body::None } else { Body::Length(n) })
}

fn keep_host(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw);
    let mut kept = clean_text(&text, usize::MAX);
    if kept.len() > MAX_HOST_KEPT {
        let mut end = MAX_HOST_KEPT;
        while !kept.is_char_boundary(end) {
            end -= 1;
        }
        kept.truncate(end);
    }
    kept
}

/// True when `line` starts with a method token and a space.
fn looks_like_request_line(line: &[u8]) -> bool {
    let end = line.iter().position(|b| *b == b' ').unwrap_or(line.len());
    end > 0 && end <= MAX_METHOD && end < line.len() && is_token(&line[..end])
}

/// Whether no trailer line names a header that frames or routes a request:
/// Host, Content-Length, Transfer-Encoding or Upgrade, in any spelling the
/// fold reads as one. A host that merges trailers into the headers of the
/// request would otherwise take a second Host or length from them, after
/// the head was judged. O(trailer bytes).
fn trailers_allowed(trailers: &[u8]) -> bool {
    trailers
        .split(|b| *b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter_map(|line| line.iter().position(|b| *b == b':').map(|at| &line[..at]))
        .all(|name| {
            !matches!(
                classify(trim_ows(name)),
                Some(Known::Host | Known::Length | Known::Encoding | Known::Upgrade)
            )
        })
}

#[cfg(test)]
thread_local! {
    /// Bytes `syntax_error` looked at on this thread, for a test that the
    /// trailer scan is linear.
    static SCANNED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A byte or line ending RFC 9110 does not allow in `head[from..]`.
/// Looks one byte before `from`, so a CR and LF split across two reads are
/// seen together.
fn syntax_error(head: &[u8], from: usize) -> Option<Refusal> {
    let start = from.saturating_sub(1);
    #[cfg(test)]
    SCANNED.with(|n| n.set(n.get() + head.len().saturating_sub(start)));
    for i in start..head.len() {
        let b = head[i];
        let bad = is_forbidden_control(b)
            || (b == b'\n' && (i == 0 || head[i - 1] != b'\r'))
            || (b == b'\r' && head.get(i + 1).is_some_and(|next| *next != b'\n'));
        if bad {
            return Some(Refusal::new(RefusalClass::Syntax, 400));
        }
    }
    None
}

/// Where the gate stands inside one connection.
#[derive(Debug)]
enum State {
    /// Collecting a head.
    Head,
    /// `n` more body bytes.
    Length(u64),
    Chunk(Chunk),
    /// A WebSocket upgrade went upstream; the first reply bytes decide.
    /// Client bytes now close the connection.
    Await(Vec<u8>),
    /// The upgrade was granted: both ways relay raw.
    Upgraded,
    /// Nothing more passes.
    Closed,
}

#[derive(Debug, Clone, Copy)]
enum Chunk {
    /// A size line, held in the buffer until it is complete.
    Size,
    /// `n` more bytes of this chunk.
    Data(u64),
    /// The CRLF after chunk data, with how many of its bytes were seen.
    DataEnd(u8),
    /// Trailers after the last chunk, held until they end.
    Trailers,
}

/// A piece of what a [`HeadGate::feed`] lets through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Bytes the gate held back, a head that passed.
    Held(Vec<u8>),
    /// A range of the input that was fed.
    Input(Range<usize>),
}

/// Why the connection ends, and whether the page gets a reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stop {
    /// `None` when the bytes were not a refusal of a head, such as a body
    /// that broke its framing or client bytes after an upgrade.
    pub class: Option<RefusalClass>,
    /// Sent to the page before closing. Only while no byte has gone to the
    /// host on this connection, since after that the host may be sending the
    /// answer of an earlier request and an inserted reply would corrupt it.
    pub reply: Option<Vec<u8>>,
    /// The Host value that was refused.
    pub host: Option<String>,
}

/// What one [`HeadGate::feed`] decided.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Feed {
    /// Forward these, in order, then act on `stop`.
    pub send: Vec<Piece>,
    pub stop: Option<Stop>,
}

/// What to do with the first bytes of a reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reply {
    Pass,
    /// A TLS record in answer to a plain request: drop it and close.
    Tls,
}

/// Judges every request of one connection, kept alive or pipelined, and
/// finds where each ends. Holds one head buffer of at most [`MAX_HEAD`]
/// bytes, and passes bodies as ranges of the input, so a body of any size
/// costs no memory.
#[derive(Debug)]
pub struct HeadGate {
    policy: HeadPolicy,
    state: State,
    held: Vec<u8>,
    /// Some byte has been sent to the host.
    sent: bool,
    requests: u64,
    replied: bool,
    /// How much of `held` the early syntax scan has seen.
    scanned: usize,
}

impl HeadGate {
    pub fn new(policy: HeadPolicy) -> Self {
        Self {
            policy,
            state: State::Head,
            held: Vec::new(),
            sent: false,
            requests: 0,
            replied: false,
            scanned: 0,
        }
    }

    /// Requests whose head passed.
    pub fn requests(&self) -> u64 {
        self.requests
    }

    /// True while a head is being collected, with some of it held or none
    /// yet: the time limit for a complete head runs.
    pub fn collecting_head(&self) -> bool {
        matches!(self.state, State::Head)
    }

    /// True while the head of a request is partly held.
    pub fn head_pending(&self) -> bool {
        matches!(self.state, State::Head) && !self.held.is_empty()
    }

    /// True between two requests: a head collecting with nothing held after
    /// at least one request.
    pub fn between_requests(&self) -> bool {
        matches!(self.state, State::Head) && self.held.is_empty() && self.requests > 0
    }

    /// True once both directions relay raw, after a granted upgrade.
    pub fn upgraded(&self) -> bool {
        matches!(self.state, State::Upgraded)
    }

    /// Bytes the page sent. O(n) in `input`, and O(1) memory beyond the head
    /// buffer.
    pub fn feed(&mut self, input: &[u8]) -> Feed {
        let mut out = Feed::default();
        let mut at = 0;
        while at < input.len() {
            let outcome = match self.state {
                State::Head => self.head_step(input, at, &mut out),
                State::Length(left) => {
                    let take = clamp(left, input.len() - at);
                    self.pass(&mut out, at..at + take);
                    self.state = if take as u64 == left {
                        State::Head
                    } else {
                        State::Length(left - take as u64)
                    };
                    Ok(take)
                }
                State::Chunk(chunk) => self.chunk_step(chunk, input, at, &mut out),
                State::Upgraded => {
                    self.pass(&mut out, at..input.len());
                    Ok(input.len() - at)
                }
                State::Await(_) | State::Closed => Err(self.close(None)),
            };
            match outcome {
                Ok(used) => at += used,
                Err(stop) => {
                    self.state = State::Closed;
                    out.stop = Some(stop);
                    break;
                }
            }
        }
        out
    }

    fn pass(&mut self, out: &mut Feed, range: Range<usize>) {
        if range.is_empty() {
            return;
        }
        self.sent = true;
        // Neighbouring ranges of one input merge, so a body is one piece.
        if let Some(Piece::Input(last)) = out.send.last_mut()
            && last.end == range.start
        {
            last.end = range.end;
            return;
        }
        out.send.push(Piece::Input(range));
    }

    fn pass_held(&mut self, out: &mut Feed) {
        self.sent = true;
        self.scanned = 0;
        out.send.push(Piece::Held(std::mem::take(&mut self.held)));
    }

    fn close(&self, refusal: Option<Refusal>) -> Stop {
        match refusal {
            None => Stop {
                class: None,
                reply: None,
                host: None,
            },
            Some(refusal) => Stop {
                class: Some(refusal.class),
                reply: if self.sent { None } else { refusal.reply() },
                host: refusal.host,
            },
        }
    }

    /// Collects head bytes from `input[at..]`. Returns how many it used.
    fn head_step(&mut self, input: &[u8], at: usize, out: &mut Feed) -> Result<usize, Stop> {
        let old = self.held.len();
        let take = (MAX_HEAD - old).min(input.len() - at);
        self.held.extend_from_slice(&input[at..at + take]);
        let from = old.saturating_sub(3);
        let Some(found) = memmem::find(&self.held[from..], b"\r\n\r\n") else {
            if let Some(refusal) = self.early() {
                return Err(self.close(Some(refusal)));
            }
            if self.held.len() >= MAX_HEAD {
                return Err(self.close(Some(Refusal::new(RefusalClass::TooLarge, 431))));
            }
            return Ok(take);
        };
        let end = from + found + 4;
        self.held.truncate(end);
        let used = end - old;
        match judge_head(&self.held, self.policy) {
            HeadVerdict::Refuse(refusal) => Err(self.close(Some(refusal))),
            HeadVerdict::Pass(info) => {
                self.requests += 1;
                self.pass_held(out);
                self.state = if info.upgrade {
                    State::Await(Vec::new())
                } else {
                    match info.body {
                        Body::None => State::Head,
                        Body::Length(n) => State::Length(n),
                        Body::Chunked => State::Chunk(Chunk::Size),
                    }
                };
                Ok(used)
            }
        }
    }

    /// The refusals a head that is not complete yet can already earn.
    fn early(&mut self) -> Option<Refusal> {
        if !looks_like_prefix(&self.held) {
            return Some(Refusal::silent(RefusalClass::NotHttp));
        }
        let found = syntax_error(&self.held, self.scanned);
        self.scanned = self.held.len();
        found
    }

    fn chunk_step(
        &mut self,
        chunk: Chunk,
        input: &[u8],
        at: usize,
        out: &mut Feed,
    ) -> Result<usize, Stop> {
        let broken = |gate: &Self| gate.close(None);
        match chunk {
            Chunk::Data(left) => {
                let take = clamp(left, input.len() - at);
                self.pass(out, at..at + take);
                self.state = State::Chunk(if take as u64 == left {
                    Chunk::DataEnd(0)
                } else {
                    Chunk::Data(left - take as u64)
                });
                Ok(take)
            }
            Chunk::DataEnd(seen) => {
                let want = if seen == 0 { b'\r' } else { b'\n' };
                if input[at] != want {
                    return Err(broken(self));
                }
                self.pass(out, at..at + 1);
                self.state = State::Chunk(if seen == 0 {
                    Chunk::DataEnd(1)
                } else {
                    Chunk::Size
                });
                Ok(1)
            }
            Chunk::Size => {
                let mut used = 0;
                while at + used < input.len() {
                    let b = input[at + used];
                    used += 1;
                    self.held.push(b);
                    if self.held.len() > MAX_CHUNK_LINE {
                        return Err(broken(self));
                    }
                    if b == b'\n' {
                        let Some(size) = parse_chunk_line(&self.held) else {
                            return Err(broken(self));
                        };
                        self.pass_held(out);
                        self.state = State::Chunk(if size == 0 {
                            Chunk::Trailers
                        } else {
                            Chunk::Data(size)
                        });
                        return Ok(used);
                    }
                }
                Ok(used)
            }
            Chunk::Trailers => {
                let old = self.held.len();
                let take = (MAX_HEAD - old).min(input.len() - at);
                self.held.extend_from_slice(&input[at..at + take]);
                let ended = if self.held.starts_with(b"\r\n") {
                    Some(2)
                } else {
                    let from = old.saturating_sub(3);
                    memmem::find(&self.held[from..], b"\r\n\r\n").map(|i| from + i + 4)
                };
                let Some(end) = ended else {
                    // Only the bytes this read added: O(n) over all reads.
                    let found = syntax_error(&self.held, self.scanned);
                    self.scanned = self.held.len();
                    if found.is_some() || self.held.len() >= MAX_HEAD {
                        return Err(broken(self));
                    }
                    return Ok(take);
                };
                self.held.truncate(end);
                if syntax_error(&self.held, self.scanned.min(end)).is_some()
                    || !trailers_allowed(&self.held)
                {
                    return Err(broken(self));
                }
                self.pass_held(out);
                self.state = State::Head;
                Ok(end - old)
            }
        }
    }

    /// The first bytes the host sent back on this connection, and after a
    /// WebSocket upgrade, whether the upgrade was granted. O(1).
    pub fn upstream(&mut self, bytes: &[u8]) -> Reply {
        if bytes.is_empty() {
            return Reply::Pass;
        }
        if !self.replied {
            self.replied = true;
            let tls = matches!(bytes[0], 0x15 | 0x16) && bytes.get(1).is_none_or(|b| *b == 0x03);
            if tls {
                self.state = State::Closed;
                return Reply::Tls;
            }
        }
        if let State::Await(seen) = &mut self.state {
            let room = SWITCHING.len() - seen.len();
            seen.extend_from_slice(&bytes[..room.min(bytes.len())]);
            if seen[..] != SWITCHING[..seen.len()] {
                // Not granted: relay the answer, accept nothing more.
                self.state = State::Closed;
            } else if seen.len() == SWITCHING.len() {
                self.state = State::Upgraded;
            }
        }
        Reply::Pass
    }
}

/// `n` as a usize, at most `room`.
fn clamp(n: u64, room: usize) -> usize {
    usize::try_from(n).map_or(room, |n| n.min(room))
}

/// The head so far can still become a request line: a method token and a
/// space come first.
fn looks_like_prefix(head: &[u8]) -> bool {
    for (i, b) in head.iter().enumerate() {
        if *b == b' ' {
            return i > 0;
        }
        if !is_token_byte(*b) || i >= MAX_METHOD {
            return false;
        }
    }
    true
}

/// The size in a chunk-size line `HEX [; extension] CRLF`, or `None` when
/// it is malformed.
fn parse_chunk_line(line: &[u8]) -> Option<u64> {
    let line = line.strip_suffix(b"\r\n")?;
    let digits_end = line
        .iter()
        .position(|b| !b.is_ascii_hexdigit())
        .unwrap_or(line.len());
    let (digits, rest) = line.split_at(digits_end);
    if digits.is_empty() || digits.len() > 16 {
        return None;
    }
    if !rest.is_empty() && rest[0] != b';' {
        return None;
    }
    // CR, LF and other controls cannot sit in an extension.
    if rest
        .iter()
        .any(|b| is_forbidden_control(*b) || matches!(b, b'\r' | b'\n'))
    {
        return None;
    }
    u64::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()
}

/// Why a load failed, as the view reports it (14.2-R4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewFailure {
    /// The rule is not Active, or its connection dropped.
    TunnelNotRunning,
    /// The destination's name did not resolve.
    DnsError,
    /// The service answered a plain request with TLS.
    TlsError,
    /// The destination refused, timed out, or failed a probe. Carries the
    /// cause as the network or server worded it.
    ServiceNotResponding(String),
    /// A channel to the destination was refused over SSH. The SSH library
    /// drops the server's reason text, so a name that did not resolve on
    /// the server cannot be told from a stopped service. Never reads as
    /// DNS.
    RemoteUnknown,
}

/// What the view says for [`PreviewFailure::RemoteUnknown`].
pub const REMOTE_UNKNOWN_TEXT: &str = "The remote host did not answer; the cause is not known over SSH, so a DNS failure cannot be told from a stopped service.";

impl PreviewFailure {
    /// A failure to reach the destination, named by its cause. A cause that
    /// matches no lookup error reads as the service not responding, never
    /// as DNS by guess.
    pub fn from_connect(cause: &str) -> Self {
        const LOOKUP: &[&str] = &[
            "name or service not known",
            "temporary failure in name resolution",
            "nodename nor servname provided",
            "no such host is known",
            "failed to lookup address information",
        ];
        let lower = cause.to_ascii_lowercase();
        if LOOKUP.iter().any(|text| lower.contains(text)) {
            Self::DnsError
        } else {
            Self::ServiceNotResponding(clean_text(cause, 200))
        }
    }
}

/// Why an address typed in the tab is not loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum NavigationError {
    #[error("outside this preview")]
    Outside,
    #[error("a path starts with one / and holds no space or control character")]
    BadPath,
}

/// Longest path the view is asked to load, in bytes.
pub const MAX_PATH: usize = 2048;

/// `http://127.0.0.1:<port>`, the only origin the view may load.
pub fn preview_origin(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// Whether the view may load `url`: `about:blank`, or the preview origin
/// with nothing but a path, query or fragment after it. Exact on the
/// scheme, the IP literal, the port and the absence of a user part, so
/// `localhost`, `[::1]`, `127.0.0.1.evil.test`, `127.0.0.1:41000@evil` and
/// `127.0.0.1:410001` all fail. Takes a normalised URL, as Tauri gives. O(n).
pub fn allow_navigation(port: u16, url: &str) -> bool {
    if url == "about:blank" {
        return true;
    }
    let origin = preview_origin(port);
    match url.strip_prefix(&origin) {
        Some(rest) => matches!(rest.bytes().next(), None | Some(b'/' | b'?' | b'#')),
        None => false,
    }
}

/// `path` as a request path: one `/` first, not `//`, within [`MAX_PATH`],
/// with no space, control, invisible or backslash character.
///
/// # Errors
///
/// [`NavigationError::BadPath`] otherwise.
pub fn check_path(path: &str) -> Result<&str, NavigationError> {
    let ok = path.starts_with('/')
        && !path.starts_with("//")
        && path.len() <= MAX_PATH
        && path.chars().all(|c| {
            !c.is_control() && !c.is_whitespace() && !crate::history::invisible(c) && c != '\\'
        });
    if ok {
        Ok(path)
    } else {
        Err(NavigationError::BadPath)
    }
}

/// An address typed in the tab, as a path of the preview. A path passes as
/// it is. An `http` address passes when its origin is the preview's or the
/// rule's destination (`dest_host:dest_port`), and only its path, query and
/// fragment are kept. Anything else is [`NavigationError::Outside`].
///
/// # Errors
///
/// [`NavigationError`] as above.
pub fn address_path(
    port: u16,
    dest_host: &str,
    dest_port: u16,
    text: &str,
) -> Result<String, NavigationError> {
    let text = text.trim();
    if text.starts_with('/') && !text.starts_with("//") {
        return check_path(text).map(str::to_owned);
    }
    let mut origins = vec![
        preview_origin(port),
        format!("http://{dest_host}:{dest_port}"),
    ];
    if dest_port == 80 {
        origins.push(format!("http://{dest_host}"));
    }
    for origin in origins {
        let Some(rest) = strip_prefix_ignore_case(text, &origin) else {
            continue;
        };
        let path = match rest.bytes().next() {
            None => "/".to_owned(),
            Some(b'/') => rest.to_owned(),
            Some(b'?' | b'#') => format!("/{rest}"),
            // `127.0.0.1:41000@evil`, `:410001` and the like.
            Some(_) => continue,
        };
        return check_path(&path).map(str::to_owned);
    }
    Err(NavigationError::Outside)
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let head = text.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &text[prefix.len()..])
}

/// The most bytes of a blocked URL that are ever shown or copied.
const MAX_REPORTED: usize = 200;
/// The most bytes of a blocked URL that are ever looked at. A longer one is
/// not shown at all.
const MAX_SCAN: usize = 8 * 1024;
/// Shown instead of a URL that cannot be shown without risking credentials.
const OMITTED: &str = "[omitted]";

/// `url` cut to at most `max` bytes at a char boundary.
fn cut(url: &str, max: usize) -> &str {
    let mut end = url.len().min(max);
    while !url.is_char_boundary(end) {
        end -= 1;
    }
    &url[..end]
}

/// A URL the view blocked, as the tab may show it: [`OMITTED`], or the text
/// up to its first `?` or `#`, cut to 200 bytes, with no control or
/// invisible character.
///
/// The invariant, and the whole of the rule: a URL cannot carry userinfo
/// without an `@`, so a text with no `@` has no credentials in its
/// authority; a text with one is not shown at all; the query and the
/// fragment, which can carry tokens, are never shown. Nothing here parses a
/// scheme, an authority, a backslash or a host, because every such rule
/// depends on how one parser spells a URL and the engine's can differ.
///
/// The text is prepared the way the engine's URL parser prepares it before
/// it parses, so that what is judged is what the engine reads: leading C0
/// control characters and spaces go, and every ASCII tab, carriage return
/// and newline is removed. At most [`MAX_SCAN`] bytes of the input are
/// looked at, and a longer input is [`OMITTED`] without a look at the rest
/// (it also covers a short text hidden behind a long run of blanks). The
/// caller passes the raw text, from the engine's `Url::as_str` or from the
/// address field, and prepares nothing. Cost: O([`MAX_SCAN`]) time, O(200)
/// copied.
pub fn report_url(raw: &str) -> String {
    let window = cut(raw, MAX_SCAN);
    if window.len() < raw.len() {
        return OMITTED.to_owned();
    }
    let text: String = window
        .trim_matches(|c: char| c <= ' ')
        .chars()
        .filter(|c| !matches!(c, '\t' | '\n' | '\r'))
        .collect();
    if text.contains('@') {
        return OMITTED.to_owned();
    }
    let shown = text.find(['?', '#']).map_or(&text[..], |at| &text[..at]);
    clean_text(cut(shown, MAX_REPORTED), MAX_REPORTED)
}

#[cfg(test)]
mod tests;
