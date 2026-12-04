// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Strict encoding detection, decoding and encoding for the in-app editor
//! (ADR 0041).
//!
//! Unlike [`crate::decode_file`] (lossy) and [`crate::Transcoder`] (terminal
//! replacement with `_`), editor files are decoded and encoded without silent
//! data loss:
//! - Auto-detection checks BOM (UTF-8, UTF-16 LE, UTF-16 BE), then strict
//!   UTF-8, then Windows-1252 (which maps all 256 byte values round-trip).
//! - Explicit legacy encodings fail on invalid byte sequences instead of
//!   inserting U+FFFD.
//! - Encoding fails on the first unmappable character (never HTML numeric
//!   references) and writes UTF-16 with `str::encode_utf16` rather than
//!   `encoding_rs`'s UTF-8 output.

use std::fmt;

use encoding_rs::EncoderResult;
use tauminus_domain::project_files::FileEncoding;

/// Decoded editor text alongside the encoding and BOM presence detected on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedText {
    pub text: String,
    pub encoding: FileEncoding,
    pub bom: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileCodecError {
    InvalidSequence {
        encoding: &'static str,
    },
    Unmappable {
        encoding: &'static str,
        ch: char,
        code: u32,
    },
}

impl fmt::Display for FileCodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSequence { encoding } => write!(f, "the file is not valid {encoding}"),
            Self::Unmappable { encoding, ch, code } => {
                write!(
                    f,
                    "cannot encode character {ch:?} (U+{code:04X}) in {encoding}"
                )
            }
        }
    }
}

impl std::error::Error for FileCodecError {}

/// Detects the encoding (or uses `forced`) and decodes `bytes` strictly. O(n).
pub fn decode_editor_bytes(
    bytes: &[u8],
    forced: Option<FileEncoding>,
) -> Result<DecodedText, FileCodecError> {
    match forced {
        Some(encoding) => decode_with(bytes, encoding),
        None => detect_and_decode(bytes),
    }
}

/// Encodes `text` strictly in `encoding`, prefixing the BOM when `bom` is true.
/// O(n).
pub fn encode_editor_text(
    text: &str,
    encoding: FileEncoding,
    bom: bool,
) -> Result<Vec<u8>, FileCodecError> {
    let mut out = Vec::new();
    if bom && let Some(prefix) = encoding.bom() {
        out.extend_from_slice(prefix);
    }
    match encoding {
        FileEncoding::Utf8 => {
            out.extend_from_slice(text.as_bytes());
        }
        FileEncoding::Utf16Le => {
            out.reserve(text.len() * 2);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_le_bytes());
            }
        }
        FileEncoding::Utf16Be => {
            out.reserve(text.len() * 2);
            for unit in text.encode_utf16() {
                out.extend_from_slice(&unit.to_be_bytes());
            }
        }
        legacy => {
            let codec = encoding_rs_codec(legacy);
            let mut encoder = codec.new_encoder();
            let mut input = text;
            out.reserve(
                encoder
                    .max_buffer_length_from_utf8_without_replacement(text.len())
                    .unwrap_or(text.len() * 4),
            );
            loop {
                let (result, read) =
                    encoder.encode_from_utf8_to_vec_without_replacement(input, &mut out, true);
                input = &input[read..];
                match result {
                    EncoderResult::InputEmpty => break,
                    EncoderResult::OutputFull => out.reserve(input.len() * 4 + 16),
                    EncoderResult::Unmappable(ch) => {
                        return Err(FileCodecError::Unmappable {
                            encoding: legacy.label(),
                            ch,
                            code: u32::from(ch),
                        });
                    }
                }
            }
        }
    }
    Ok(out)
}

fn detect_and_decode(bytes: &[u8]) -> Result<DecodedText, FileCodecError> {
    if let Some(rest) = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let text = std::str::from_utf8(rest).map_err(|_| FileCodecError::InvalidSequence {
            encoding: FileEncoding::Utf8.label(),
        })?;
        return Ok(DecodedText {
            text: text.to_owned(),
            encoding: FileEncoding::Utf8,
            bom: true,
        });
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let text = decode_utf16(rest, true, FileEncoding::Utf16Le)?;
        return Ok(DecodedText {
            text,
            encoding: FileEncoding::Utf16Le,
            bom: true,
        });
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let text = decode_utf16(rest, false, FileEncoding::Utf16Be)?;
        return Ok(DecodedText {
            text,
            encoding: FileEncoding::Utf16Be,
            bom: true,
        });
    }
    if let Ok(text) = std::str::from_utf8(bytes) {
        return Ok(DecodedText {
            text: text.to_owned(),
            encoding: FileEncoding::Utf8,
            bom: false,
        });
    }
    // Windows-1252 maps every byte 0x00..=0xFF round-trip in encoding_rs.
    let text = decode_legacy_strict(bytes, FileEncoding::Windows1252)?;
    Ok(DecodedText {
        text,
        encoding: FileEncoding::Windows1252,
        bom: false,
    })
}

fn decode_with(bytes: &[u8], encoding: FileEncoding) -> Result<DecodedText, FileCodecError> {
    let (body, bom) = match encoding.bom() {
        Some(prefix) => match bytes.strip_prefix(prefix) {
            Some(rest) => (rest, true),
            None => (bytes, false),
        },
        None => (bytes, false),
    };
    let text = match encoding {
        FileEncoding::Utf8 => std::str::from_utf8(body).map(str::to_owned).map_err(|_| {
            FileCodecError::InvalidSequence {
                encoding: encoding.label(),
            }
        })?,
        FileEncoding::Utf16Le => decode_utf16(body, true, encoding)?,
        FileEncoding::Utf16Be => decode_utf16(body, false, encoding)?,
        legacy => decode_legacy_strict(body, legacy)?,
    };
    Ok(DecodedText {
        text,
        encoding,
        bom,
    })
}

fn decode_utf16(
    bytes: &[u8],
    little_endian: bool,
    encoding: FileEncoding,
) -> Result<String, FileCodecError> {
    if !bytes.len().is_multiple_of(2) {
        return Err(FileCodecError::InvalidSequence {
            encoding: encoding.label(),
        });
    }
    let units = bytes.as_chunks::<2>().0.iter().map(|&[a, b]| {
        if little_endian {
            u16::from_le_bytes([a, b])
        } else {
            u16::from_be_bytes([a, b])
        }
    });
    let mut out = String::with_capacity(bytes.len() / 2);
    for ch in char::decode_utf16(units) {
        let ch = ch.map_err(|_| FileCodecError::InvalidSequence {
            encoding: encoding.label(),
        })?;
        out.push(ch);
    }
    Ok(out)
}

fn decode_legacy_strict(bytes: &[u8], encoding: FileEncoding) -> Result<String, FileCodecError> {
    let codec = encoding_rs_codec(encoding);
    let mut decoder = codec.new_decoder_without_bom_handling();
    let mut out = String::with_capacity(
        decoder
            .max_utf8_buffer_length_without_replacement(bytes.len())
            .unwrap_or(bytes.len() * 3),
    );
    let mut input = bytes;
    loop {
        let (result, read) = decoder.decode_to_string_without_replacement(input, &mut out, true);
        input = &input[read..];
        match result {
            encoding_rs::DecoderResult::InputEmpty => break,
            encoding_rs::DecoderResult::OutputFull => out.reserve(input.len() * 3 + 16),
            encoding_rs::DecoderResult::Malformed(_, _) => {
                return Err(FileCodecError::InvalidSequence {
                    encoding: encoding.label(),
                });
            }
        }
    }
    Ok(out)
}

fn encoding_rs_codec(encoding: FileEncoding) -> &'static encoding_rs::Encoding {
    match encoding {
        FileEncoding::Utf8 => encoding_rs::UTF_8,
        FileEncoding::Utf16Le => encoding_rs::UTF_16LE,
        FileEncoding::Utf16Be => encoding_rs::UTF_16BE,
        FileEncoding::Windows1252 => encoding_rs::WINDOWS_1252,
        FileEncoding::Windows1251 => encoding_rs::WINDOWS_1251,
        FileEncoding::Koi8R => encoding_rs::KOI8_R,
        FileEncoding::Iso8859_2 => encoding_rs::ISO_8859_2,
        FileEncoding::ShiftJis => encoding_rs::SHIFT_JIS,
        FileEncoding::EucJp => encoding_rs::EUC_JP,
        FileEncoding::Gb18030 => encoding_rs::GB18030,
        FileEncoding::Big5 => encoding_rs::BIG5,
        FileEncoding::EucKr => encoding_rs::EUC_KR,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_bom_utf8_and_windows_1252_in_order() {
        let utf8 = decode_editor_bytes("xin chào".as_bytes(), None).unwrap();
        assert_eq!(utf8.encoding, FileEncoding::Utf8);
        assert!(!utf8.bom);
        assert_eq!(utf8.text, "xin chào");

        let mut utf8_bom = vec![0xEF, 0xBB, 0xBF];
        utf8_bom.extend_from_slice("hello".as_bytes());
        let decoded = decode_editor_bytes(&utf8_bom, None).unwrap();
        assert_eq!(decoded.encoding, FileEncoding::Utf8);
        assert!(decoded.bom);
        assert_eq!(decoded.text, "hello");

        let mut le = vec![0xFF, 0xFE];
        for u in "tiếng".encode_utf16() {
            le.extend_from_slice(&u.to_le_bytes());
        }
        let decoded = decode_editor_bytes(&le, None).unwrap();
        assert_eq!(decoded.encoding, FileEncoding::Utf16Le);
        assert!(decoded.bom);
        assert_eq!(decoded.text, "tiếng");

        let mut be = vec![0xFE, 0xFF];
        for u in "tiếng".encode_utf16() {
            be.extend_from_slice(&u.to_be_bytes());
        }
        let decoded = decode_editor_bytes(&be, None).unwrap();
        assert_eq!(decoded.encoding, FileEncoding::Utf16Be);
        assert!(decoded.bom);
        assert_eq!(decoded.text, "tiếng");

        // Invalid UTF-8 falls back to Windows-1252 losslessly.
        let win = decode_editor_bytes(b"na\xEFve", None).unwrap();
        assert_eq!(win.encoding, FileEncoding::Windows1252);
        assert!(!win.bom);
        assert_eq!(win.text, "naïve");
        assert_eq!(
            encode_editor_text(&win.text, win.encoding, win.bom).unwrap(),
            b"na\xEFve"
        );
    }

    #[test]
    fn windows_1252_round_trips_all_256_bytes() {
        let all: Vec<u8> = (0u8..=255).collect();
        let decoded = decode_editor_bytes(&all, Some(FileEncoding::Windows1252)).unwrap();
        let encoded = encode_editor_text(&decoded.text, FileEncoding::Windows1252, false).unwrap();
        assert_eq!(encoded, all);
    }

    #[test]
    fn rejects_invalid_sequences_and_unmappable_characters_strictly() {
        // Invalid Shift_JIS sequence must error instead of producing U+FFFD.
        assert!(matches!(
            decode_editor_bytes(&[0x81], Some(FileEncoding::ShiftJis)),
            Err(FileCodecError::InvalidSequence { .. })
        ));
        // Unpaired UTF-16 surrogate must error.
        assert!(matches!(
            decode_editor_bytes(&[0xFF, 0xFE, 0x00, 0xD8], None),
            Err(FileCodecError::InvalidSequence { .. })
        ));
        // Unmappable character in Windows-1252 errors instead of HTML entity.
        assert!(matches!(
            encode_editor_text("ok ✓", FileEncoding::Windows1252, false),
            Err(FileCodecError::Unmappable { ch: '✓', .. })
        ));
    }

    #[test]
    fn utf16_encode_writes_real_utf16_with_optional_bom() {
        let le = encode_editor_text("ab", FileEncoding::Utf16Le, true).unwrap();
        assert_eq!(le, [0xFF, 0xFE, b'a', 0, b'b', 0]);
        let be = encode_editor_text("ab", FileEncoding::Utf16Be, true).unwrap();
        assert_eq!(be, [0xFE, 0xFF, 0, b'a', 0, b'b']);
    }
}
