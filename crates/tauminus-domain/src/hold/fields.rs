// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Labelled fields: one tag byte, a 32-bit length and the value. A reader
//! skips tags it does not know, so a newer peer can add fields.

use thiserror::Error;

/// Bytes that do not follow the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("the bytes do not follow the holder protocol")]
pub struct Malformed;

#[derive(Default)]
pub(super) struct Writer(Vec<u8>);

impl Writer {
    pub(super) fn put(&mut self, tag: u8, value: &[u8]) -> &mut Self {
        // Every caller's value is bounded far below 4 GiB; a value that is
        // not would be cut here and refused by the reader.
        let len = u32::try_from(value.len()).unwrap_or(u32::MAX);
        self.0.push(tag);
        self.0.extend_from_slice(&len.to_be_bytes());
        self.0.extend_from_slice(value);
        self
    }

    pub(super) fn put_some(&mut self, tag: u8, value: Option<&[u8]>) -> &mut Self {
        if let Some(value) = value {
            self.put(tag, value);
        }
        self
    }

    pub(super) fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.0)
    }
}

/// The fields of `bytes` in order. Ends after the first malformed one.
pub(super) struct Reader<'a>(pub(super) &'a [u8]);

impl<'a> Iterator for Reader<'a> {
    type Item = Result<(u8, &'a [u8]), Malformed>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.0.is_empty() {
            return None;
        }
        let field = self.0.split_first_chunk::<5>().and_then(|(head, rest)| {
            let [tag, len @ ..] = *head;
            let len = usize::try_from(u32::from_be_bytes(len)).ok()?;
            Some((tag, rest.split_at_checked(len)?))
        });
        let Some((tag, (value, rest))) = field else {
            self.0 = &[];
            return Some(Err(Malformed));
        };
        self.0 = rest;
        Some(Ok((tag, value)))
    }
}

pub(super) fn array<const N: usize>(bytes: &[u8]) -> Result<[u8; N], Malformed> {
    bytes.try_into().map_err(|_| Malformed)
}

pub(super) fn u16_of(bytes: &[u8]) -> Result<u16, Malformed> {
    array(bytes).map(u16::from_be_bytes)
}

pub(super) fn u32_of(bytes: &[u8]) -> Result<u32, Malformed> {
    array(bytes).map(u32::from_be_bytes)
}

pub(super) fn u64_of(bytes: &[u8]) -> Result<u64, Malformed> {
    array(bytes).map(u64::from_be_bytes)
}

pub(super) fn bool_of(bytes: &[u8]) -> Result<bool, Malformed> {
    match bytes {
        [0] => Ok(false),
        [1] => Ok(true),
        _ => Err(Malformed),
    }
}

/// UTF-8 of at most `max` bytes with no control character. The peer's words
/// can reach a screen, so nothing in them may act on one.
pub(super) fn text_of(bytes: &[u8], max: usize) -> Result<String, Malformed> {
    if bytes.len() > max {
        return Err(Malformed);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| Malformed)?;
    if text.chars().any(char::is_control) {
        return Err(Malformed);
    }
    Ok(text.to_owned())
}
