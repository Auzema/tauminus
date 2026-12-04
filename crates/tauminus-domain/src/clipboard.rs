// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Clipboard access policy and OSC 52 payload handling (spec 8-R5).
//!
//! By default no session may write to or read from the system clipboard.
//! A policy is stored per host in settings (`terminal.clipboard`) and
//! per session in memory only. OSC 52 payloads are capped at 1 MiB before
//! base64 decode so a hostile host cannot force a large allocation.

use thiserror::Error;

/// Setting id for the per-host (and App default) OSC 52 clipboard policy.
pub const CLIPBOARD_SETTING_ID: &str = "terminal.clipboard";

/// Longest OSC 52 base64 payload accepted before decode, in bytes (1 MiB).
pub const MAX_OSC52_PAYLOAD: usize = 1024 * 1024;

/// What a session or host is allowed to do with the system clipboard over OSC 52.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ClipboardPolicy {
    /// Neither read nor write is allowed.
    #[default]
    Deny,
    /// OSC 52 writes are allowed; OSC 52 reads remain refused.
    Write,
    /// Both OSC 52 reads and writes are allowed.
    Both,
}

/// One kind of OSC 52 clipboard operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardAccess {
    Write,
    Read,
}

impl ClipboardPolicy {
    /// Decodes the stored setting text; any unknown value fails closed to [`Self::Deny`].
    #[must_use]
    pub fn parse(text: &str) -> Self {
        match text {
            "write" => Self::Write,
            "both" => Self::Both,
            _ => Self::Deny,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Deny => "deny",
            Self::Write => "write",
            Self::Both => "both",
        }
    }

    #[must_use]
    pub const fn allows_write(self) -> bool {
        matches!(self, Self::Write | Self::Both)
    }

    #[must_use]
    pub const fn allows_read(self) -> bool {
        matches!(self, Self::Both)
    }

    #[must_use]
    pub const fn allows(self, access: ClipboardAccess) -> bool {
        match access {
            ClipboardAccess::Write => self.allows_write(),
            ClipboardAccess::Read => self.allows_read(),
        }
    }

    /// Widens this policy to allow `access`.
    #[must_use]
    pub const fn grant(self, access: ClipboardAccess) -> Self {
        match (self, access) {
            (Self::Both, _) | (_, ClipboardAccess::Read) => Self::Both,
            (Self::Deny | Self::Write, ClipboardAccess::Write) => Self::Write,
        }
    }

    /// Combines the persisted host policy and the in-memory session grant:
    /// an operation is allowed if either permits it.
    #[must_use]
    pub const fn merge(host: Self, session: Self) -> Self {
        match (host, session) {
            (Self::Both, _) | (_, Self::Both) => Self::Both,
            (Self::Write, _) | (_, Self::Write) => Self::Write,
            (Self::Deny, Self::Deny) => Self::Deny,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Osc52Error {
    #[error("OSC 52 payload is over 1 MiB")]
    PayloadTooLarge,
    #[error("OSC 52 payload is not valid base64")]
    InvalidBase64,
    #[error("OSC 52 payload is not valid UTF-8")]
    InvalidUtf8,
}

/// Checks the 1 MiB cap before decoding an OSC 52 base64 payload into UTF-8 text.
///
/// # Errors
/// [`Osc52Error::PayloadTooLarge`] when `payload.len() > MAX_OSC52_PAYLOAD`,
/// [`Osc52Error::InvalidBase64`] for malformed base64, or
/// [`Osc52Error::InvalidUtf8`] when the decoded bytes are not UTF-8.
pub fn decode_osc52_payload(payload: &str) -> Result<String, Osc52Error> {
    if payload.len() > MAX_OSC52_PAYLOAD {
        return Err(Osc52Error::PayloadTooLarge);
    }
    let bytes = decode_base64(payload.as_bytes())?;
    String::from_utf8(bytes).map_err(|_| Osc52Error::InvalidUtf8)
}

/// Encodes clipboard text as base64 for an OSC 52 reply, enforcing the 1 MiB cap.
///
/// # Errors
/// [`Osc52Error::PayloadTooLarge`] when the base64 output would exceed `MAX_OSC52_PAYLOAD`.
pub fn encode_osc52_payload(text: &str) -> Result<String, Osc52Error> {
    let encoded_len = text.len().div_ceil(3).saturating_mul(4);
    if encoded_len > MAX_OSC52_PAYLOAD {
        return Err(Osc52Error::PayloadTooLarge);
    }
    Ok(encode_base64(text.as_bytes()))
}

const B64_TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn b64_val(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_base64(input: &[u8]) -> Result<Vec<u8>, Osc52Error> {
    let mut out = Vec::with_capacity((input.len() / 4) * 3);
    let mut quad = [0u8; 4];
    let mut qlen = 0usize;
    let mut pad = 0usize;
    let mut seen_pad = false;

    for &b in input {
        if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
            continue;
        }
        if b == b'=' {
            seen_pad = true;
            pad += 1;
            if pad > 2 || qlen + pad > 4 {
                return Err(Osc52Error::InvalidBase64);
            }
            if qlen + pad == 4 {
                flush_quad(quad, qlen, pad, &mut out)?;
                qlen = 0;
                pad = 0;
            }
            continue;
        }
        if seen_pad {
            return Err(Osc52Error::InvalidBase64);
        }
        let val = b64_val(b).ok_or(Osc52Error::InvalidBase64)?;
        quad[qlen] = val;
        qlen += 1;
        if qlen == 4 {
            flush_quad(quad, 4, 0, &mut out)?;
            qlen = 0;
        }
    }

    if pad > 0 {
        return Err(Osc52Error::InvalidBase64);
    }
    if qlen == 1 {
        return Err(Osc52Error::InvalidBase64);
    }
    if qlen > 0 {
        flush_quad(quad, qlen, 4 - qlen, &mut out)?;
    }
    Ok(out)
}

fn flush_quad(quad: [u8; 4], qlen: usize, pad: usize, out: &mut Vec<u8>) -> Result<(), Osc52Error> {
    match (qlen, pad) {
        (4, 0) => {
            out.push((quad[0] << 2) | (quad[1] >> 4));
            out.push((quad[1] << 4) | (quad[2] >> 2));
            out.push((quad[2] << 6) | quad[3]);
            Ok(())
        }
        (3, 1) => {
            out.push((quad[0] << 2) | (quad[1] >> 4));
            out.push((quad[1] << 4) | (quad[2] >> 2));
            Ok(())
        }
        (2, 2) => {
            out.push((quad[0] << 2) | (quad[1] >> 4));
            Ok(())
        }
        _ => Err(Osc52Error::InvalidBase64),
    }
}

fn encode_base64(input: &[u8]) -> String {
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    let (chunks, rem) = input.as_chunks::<3>();
    for chunk in chunks {
        let n = (u32::from(chunk[0]) << 16) | (u32::from(chunk[1]) << 8) | u32::from(chunk[2]);
        out.push(B64_TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((n >> 12) & 0x3f) as usize] as char);
        out.push(B64_TABLE[((n >> 6) & 0x3f) as usize] as char);
        out.push(B64_TABLE[(n & 0x3f) as usize] as char);
    }
    match rem {
        [a] => {
            let n = u32::from(*a) << 16;
            out.push(B64_TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push('=');
            out.push('=');
        }
        [a, b] => {
            let n = (u32::from(*a) << 16) | (u32::from(*b) << 8);
            out.push(B64_TABLE[((n >> 18) & 0x3f) as usize] as char);
            out.push(B64_TABLE[((n >> 12) & 0x3f) as usize] as char);
            out.push(B64_TABLE[((n >> 6) & 0x3f) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_policy_denies_both_read_and_write() {
        let policy = ClipboardPolicy::default();
        assert_eq!(policy, ClipboardPolicy::Deny);
        assert!(!policy.allows_write());
        assert!(!policy.allows_read());
        assert_eq!(ClipboardPolicy::parse("unknown"), ClipboardPolicy::Deny);
    }

    #[test]
    fn policy_grants_and_merges_cleanly() {
        assert_eq!(
            ClipboardPolicy::Deny.grant(ClipboardAccess::Write),
            ClipboardPolicy::Write
        );
        assert_eq!(
            ClipboardPolicy::Write.grant(ClipboardAccess::Read),
            ClipboardPolicy::Both
        );
        assert_eq!(
            ClipboardPolicy::merge(ClipboardPolicy::Deny, ClipboardPolicy::Write),
            ClipboardPolicy::Write
        );
        assert_eq!(
            ClipboardPolicy::merge(ClipboardPolicy::Write, ClipboardPolicy::Deny),
            ClipboardPolicy::Write
        );
        assert_eq!(
            ClipboardPolicy::merge(ClipboardPolicy::Write, ClipboardPolicy::Both),
            ClipboardPolicy::Both
        );
    }

    #[test]
    fn osc52_payload_round_trips_and_enforces_one_mib_cap() {
        let encoded = encode_osc52_payload("hello tiếng việt").unwrap();
        assert_eq!(decode_osc52_payload(&encoded).unwrap(), "hello tiếng việt");
        assert_eq!(decode_osc52_payload("").unwrap(), "");
        // Unpadded base64 is accepted too (some terminals omit '=').
        assert_eq!(decode_osc52_payload("YQ").unwrap(), "a");
        assert_eq!(decode_osc52_payload("YWI").unwrap(), "ab");

        let exact = "A".repeat(MAX_OSC52_PAYLOAD);
        assert!(decode_osc52_payload(&exact).is_ok());

        let over = "A".repeat(MAX_OSC52_PAYLOAD + 1);
        assert_eq!(
            decode_osc52_payload(&over),
            Err(Osc52Error::PayloadTooLarge)
        );

        assert_eq!(
            decode_osc52_payload("not*base64"),
            Err(Osc52Error::InvalidBase64)
        );
        assert_eq!(decode_osc52_payload("/w=="), Err(Osc52Error::InvalidUtf8));
    }
}
