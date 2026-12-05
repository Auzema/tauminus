// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Pure rules for project file browsing, reading and staged writes
//! (ADR 0041, ADR 0010, spec 11).
//!
//! No I/O and no runtime live here: path confinement checks, size tiers,
//! binary and private-key guards, line-ending detection and restoration,
//! display-name sanitization, listing order, and staged-file naming all
//! run purely over values.

use std::cmp::Ordering;

use thiserror::Error;

use crate::project::{HostPath, OsFamily, PathError};

/// Largest file opened whole for editing: 10 MiB (ADR 0041).
pub const MAX_EDIT_BYTES: u64 = 10 * 1024 * 1024;
/// Largest file opened read-only by ranges: 100 MiB (ADR 0041).
pub const MAX_READ_ONLY_BYTES: u64 = 100 * 1024 * 1024;
/// Size of one on-demand range read: 1 MiB (ADR 0041).
pub const RANGE_BYTES: u64 = 1024 * 1024;
/// Prefix checked for NUL bytes on range reads: 8 KiB (ADR 0041).
pub const BINARY_WINDOW: usize = 8 * 1024;
/// Most directory entries kept in one listing (ADR 0010).
pub const LIST_MAX_ENTRIES: usize = 100_000;
/// Most total bytes of entry names kept in one listing (ADR 0010).
pub const LIST_MAX_NAME_BYTES: usize = 32 * 1024 * 1024;
/// Target name budget before `.` + `.tauminus-save-` + 16 hex digits (32 bytes)
/// so the staged name fits 255 UTF-8 bytes and 255 UTF-16 code units (ADR 0041).
pub const STAGED_PREFIX_MAX: usize = 223;
/// Marker inside staged save/copy filenames.
pub const STAGED_MARKER: &str = ".tauminus-save-";
/// Longest single file name component accepted for create/rename/copy.
pub const MAX_ENTRY_NAME: usize = 255;

/// How a regular file opens, decided by its size (ADR 0041).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeClass {
    /// Up to 10 MiB: read whole for editing.
    Editable,
    /// Over 10 MiB and up to 100 MiB: read-only, streamed by ranges.
    ReadOnlyRange,
    /// Over 100 MiB: metadata only.
    MetadataOnly,
}

/// Classifies a regular file's byte length into its ADR 0041 tier. O(1).
#[must_use]
pub const fn classify_size(size: u64) -> SizeClass {
    if size <= MAX_EDIT_BYTES {
        SizeClass::Editable
    } else if size <= MAX_READ_ONLY_BYTES {
        SizeClass::ReadOnlyRange
    } else {
        SizeClass::MetadataOnly
    }
}

/// Character encodings supported for reading and saving project files (ADR 0041).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum FileEncoding {
    #[default]
    Utf8,
    Utf16Le,
    Utf16Be,
    Windows1252,
    Windows1251,
    Koi8R,
    Iso8859_2,
    ShiftJis,
    EucJp,
    Gb18030,
    Big5,
    EucKr,
}

impl FileEncoding {
    pub const ALL: [Self; 12] = [
        Self::Utf8,
        Self::Utf16Le,
        Self::Utf16Be,
        Self::Windows1252,
        Self::Windows1251,
        Self::Koi8R,
        Self::Iso8859_2,
        Self::ShiftJis,
        Self::EucJp,
        Self::Gb18030,
        Self::Big5,
        Self::EucKr,
    ];

    /// Canonical WHATWG label shown in the status bar and exchanged over IPC.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Utf8 => "UTF-8",
            Self::Utf16Le => "UTF-16LE",
            Self::Utf16Be => "UTF-16BE",
            Self::Windows1252 => "windows-1252",
            Self::Windows1251 => "windows-1251",
            Self::Koi8R => "KOI8-R",
            Self::Iso8859_2 => "ISO-8859-2",
            Self::ShiftJis => "Shift_JIS",
            Self::EucJp => "EUC-JP",
            Self::Gb18030 => "gb18030",
            Self::Big5 => "Big5",
            Self::EucKr => "EUC-KR",
        }
    }

    /// Parses one of [`Self::label`], ignoring case and surrounding space. O(1).
    #[must_use]
    pub fn parse(label: &str) -> Option<Self> {
        let trimmed = label.trim();
        Self::ALL
            .into_iter()
            .find(|enc| enc.label().eq_ignore_ascii_case(trimmed))
    }

    /// The byte order mark for encodings that define one.
    #[must_use]
    pub const fn bom(self) -> Option<&'static [u8]> {
        match self {
            Self::Utf8 => Some(&[0xEF, 0xBB, 0xBF]),
            Self::Utf16Le => Some(&[0xFF, 0xFE]),
            Self::Utf16Be => Some(&[0xFE, 0xFF]),
            _ => None,
        }
    }
}

/// Line ending style stored on disk; the editor always holds LF (ADR 0041).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum LineEnding {
    #[default]
    Lf,
    Crlf,
    Cr,
}

impl LineEnding {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
            Self::Cr => "\r",
        }
    }
}

/// Result of detecting line endings in a decoded file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineEndingInfo {
    /// Dominant ending to restore on save (ties default to LF).
    pub ending: LineEnding,
    /// True when more than one line-ending style appeared in the file.
    pub mixed: bool,
}

/// Detects line endings by majority (ties go to LF) and converts the text to
/// LF for the editor without adding or removing a trailing newline. O(n).
#[must_use]
pub fn detect_and_normalize_line_endings(text: &str) -> (String, LineEndingInfo) {
    let bytes = text.as_bytes();
    let mut crlf = 0usize;
    let mut lf = 0usize;
    let mut cr = 0usize;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' => {
                if bytes.get(i + 1) == Some(&b'\n') {
                    crlf += 1;
                    i += 2;
                } else {
                    cr += 1;
                    i += 1;
                }
            }
            b'\n' => {
                lf += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let kinds = usize::from(crlf > 0) + usize::from(lf > 0) + usize::from(cr > 0);
    let mixed = kinds > 1;
    let ending = if crlf > lf && crlf > cr {
        LineEnding::Crlf
    } else if cr > lf && cr > crlf {
        LineEnding::Cr
    } else {
        LineEnding::Lf
    };

    if crlf == 0 && cr == 0 {
        return (text.to_owned(), LineEndingInfo { ending, mixed });
    }

    let mut normalized = String::with_capacity(text.len());
    let mut start = 0;
    let mut idx = 0;
    while idx < bytes.len() {
        if bytes[idx] == b'\r' {
            normalized.push_str(&text[start..idx]);
            normalized.push('\n');
            if bytes.get(idx + 1) == Some(&b'\n') {
                idx += 2;
            } else {
                idx += 1;
            }
            start = idx;
        } else {
            idx += 1;
        }
    }
    normalized.push_str(&text[start..]);
    (normalized, LineEndingInfo { ending, mixed })
}

/// Restores `ending` from LF-normalized editor text without adding or removing
/// a final newline. O(n).
#[must_use]
pub fn restore_line_endings(lf_text: &str, ending: LineEnding) -> String {
    match ending {
        LineEnding::Lf => lf_text.to_owned(),
        LineEnding::Crlf => lf_text.replace('\n', "\r\n"),
        LineEnding::Cr => lf_text.replace('\n', "\r"),
    }
}

/// True when `bytes` starts with a UTF-16 byte order mark (LE or BE).
#[must_use]
pub fn has_utf16_bom(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF])
}

/// True when `bytes` (a full file up to 10 MiB) should be treated as binary.
///
/// A NUL byte anywhere marks a file binary unless it starts with a UTF-16 BOM
/// (ADR 0041). O(n).
#[must_use]
pub fn is_binary_whole(bytes: &[u8]) -> bool {
    !has_utf16_bom(bytes) && memchr::memchr(0, bytes).is_some()
}

/// True when a file prefix (first [`BINARY_WINDOW`] bytes) marks the file as
/// binary (ADR 0041). O(min(n, 8192)).
#[must_use]
pub fn is_binary_prefix(bytes: &[u8]) -> bool {
    let window = &bytes[..bytes.len().min(BINARY_WINDOW)];
    !has_utf16_bom(window) && memchr::memchr(0, window).is_some()
}

/// True when the file's name or bounded header marks a private key whose bytes
/// must never leave the backend (ADR 0041). Checks at most 512 bytes.
#[must_use]
pub fn is_private_key(name: &str, head: &[u8]) -> bool {
    if is_private_key_name(name) {
        return true;
    }
    let header = decode_key_header(&head[..head.len().min(512)]);
    // A header can follow blank lines or comments, such as those from age-keygen.
    let first = header
        .split(['\r', '\n'])
        .map(str::trim)
        .find(|line| !line.is_empty() && !line.starts_with('#'))
        .unwrap_or_default();
    (first.starts_with("-----BEGIN ") && first.contains("PRIVATE KEY"))
        || first.starts_with("PuTTY-User-Key-File-")
        || first.starts_with("AGE-SECRET-KEY-")
}

/// Whether a partial snapshot already contains everything the private-key
/// classifier can use. A partial first substantive line is not conclusive.
pub(crate) fn key_header_complete(prefix: &[u8]) -> bool {
    if prefix.len() >= 512 {
        return true;
    }
    let decoded = decode_key_header(prefix);
    decoded.rfind(['\r', '\n']).is_some_and(|end| {
        decoded[..end]
            .split(['\r', '\n'])
            .map(str::trim)
            .any(|line| !line.is_empty() && !line.starts_with('#'))
    })
}

fn decode_key_header(head: &[u8]) -> std::borrow::Cow<'_, str> {
    if let Some(rest) = head.strip_prefix(&[0xFF, 0xFE]) {
        return decode_utf16_header(rest, u16::from_le_bytes).into();
    }
    if let Some(rest) = head.strip_prefix(&[0xFE, 0xFF]) {
        return decode_utf16_header(rest, u16::from_be_bytes).into();
    }
    let slice = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    // Legacy-encoded comments can precede an ASCII key header.
    String::from_utf8_lossy(slice)
}

fn decode_utf16_header(bytes: &[u8], decode: fn([u8; 2]) -> u16) -> String {
    let units = bytes.as_chunks::<2>().0.iter().copied().map(decode);
    char::decode_utf16(units)
        .map(|unit| unit.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

fn is_private_key_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.rsplit_once('.').is_some_and(|(_, ext)| ext == "pub") {
        return false;
    }
    if matches!(
        lower.as_str(),
        "id_rsa"
            | "id_dsa"
            | "id_ecdsa"
            | "id_ed25519"
            | "id_ecdsa_sk"
            | "id_ed25519_sk"
            | "identity"
    ) {
        return true;
    }
    matches!(
        lower.rsplit_once('.').map(|(_, ext)| ext),
        Some("key" | "ppk" | "p12" | "pfx")
    )
}

/// Characters that reorder or inject line breaks in UI labels.
const fn is_direction_or_line_sep(c: char) -> bool {
    matches!(
        c,
        '\u{061C}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
    )
}

/// Sanitizes a host-supplied file name for UI display.
///
/// Strips control characters (including NUL, ESC, CR, LF, C1 controls) and
/// Unicode bidirectional/line-separator overrides so a remote host cannot
/// spoof an extension or break terminal/tree rows. Host names must still
/// never be joined onto local paths without [`crate::local_name`]. O(n).
#[must_use]
pub fn sanitize_display_name(raw: &str) -> String {
    raw.chars()
        .filter(|&c| !c.is_control() && !is_direction_or_line_sep(c))
        .collect()
}

/// Builds the staged temporary file name `.<cut>.tauminus-save-<16 hex>`
/// beside `target_name` (ADR 0041).
///
/// Cuts `target_name` on a UTF-8 char boundary to at most [`STAGED_PREFIX_MAX`]
/// bytes so the total name never exceeds 255 UTF-8 bytes or 255 UTF-16 units.
/// O(1), scanning at most 223 bytes.
#[must_use]
pub fn staged_file_name(target_name: &str, nonce: u64) -> String {
    let cut = floor_utf8_boundary(target_name, STAGED_PREFIX_MAX);
    format!(".{cut}{STAGED_MARKER}{nonce:016x}")
}

fn floor_utf8_boundary(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// Computes the permission bits for a written/copied file: target's mode when
/// replacing, else source's mode, else `default_mode`, always stripped of
/// setuid, setgid and sticky bits (ADR 0041, ADR 0010). O(1).
#[must_use]
pub const fn preserve_mode(target: Option<u32>, source: Option<u32>, default_mode: u32) -> u32 {
    let chosen = match (target, source) {
        (Some(t), _) => t,
        (None, Some(s)) => s,
        (None, None) => default_mode,
    };
    chosen & 0o777
}

/// Directory listing order: folders first, then other entries, each sorted by
/// name case-insensitively with an exact-string tie-breaker (ADR 0041). O(len).
#[must_use]
pub fn compare_entries(a_is_dir: bool, a_name: &str, b_is_dir: bool, b_name: &str) -> Ordering {
    b_is_dir
        .cmp(&a_is_dir)
        .then_with(|| cmp_ignore_case(a_name, b_name))
        .then_with(|| a_name.cmp(b_name))
}

fn cmp_ignore_case(a: &str, b: &str) -> Ordering {
    let mut ac = a.chars().flat_map(char::to_lowercase);
    let mut bc = b.chars().flat_map(char::to_lowercase);
    loop {
        match (ac.next(), bc.next()) {
            (Some(x), Some(y)) => match x.cmp(&y) {
                Ordering::Equal => {}
                ord => return ord,
            },
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
        }
    }
}

/// Errors for a user-supplied single entry name (create, rename, copy target).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EntryNameError {
    #[error("the name is empty")]
    Empty,
    #[error("{0:?} is not a file name")]
    Dots(String),
    #[error("the name cannot contain path separators")]
    Separator,
    #[error("the name cannot contain control or text-direction characters")]
    Control,
    #[error("the name is longer than {MAX_ENTRY_NAME} bytes")]
    TooLong,
}

/// Validates one entry name before creating or renaming inside a folder. O(n).
pub fn validate_entry_name(name: &str) -> Result<&str, EntryNameError> {
    if name.is_empty() {
        return Err(EntryNameError::Empty);
    }
    if name == "." || name == ".." {
        return Err(EntryNameError::Dots(name.to_owned()));
    }
    if name.len() > MAX_ENTRY_NAME {
        return Err(EntryNameError::TooLong);
    }
    if name.contains('/') || name.contains('\\') {
        return Err(EntryNameError::Separator);
    }
    if name
        .chars()
        .any(|c| c.is_control() || is_direction_or_line_sep(c))
    {
        return Err(EntryNameError::Control);
    }
    Ok(name)
}

/// Resolves a user-supplied path (either relative to `root` or absolute) into
/// a lexical [`HostPath`] guaranteed to lie within `root`.
///
/// Rejects `..`, control/bidi characters, and any absolute path outside `root`.
/// Callers must still resolve symlinks via `canonicalize` / `realpath` on the
/// host and re-check [`HostPath::within`] (ADR 0041). O(len).
pub fn resolve_lexical(root: &HostPath, input: &str) -> Result<HostPath, PathError> {
    if input.is_empty() || input == "." {
        return Ok(root.clone());
    }
    if input
        .chars()
        .any(|c| c.is_control() || is_direction_or_line_sep(c))
    {
        return Err(PathError::Control);
    }
    let candidate = if is_absolute_for_family(root.family(), input) {
        HostPath::parse(root.family(), input)?
    } else {
        let joined = join_lexical(root, input);
        HostPath::parse(root.family(), &joined)?
    };
    if !candidate.within(root) {
        return Err(PathError::Parent);
    }
    Ok(candidate)
}

fn is_absolute_for_family(family: OsFamily, path: &str) -> bool {
    match family {
        OsFamily::Posix => path.starts_with('/'),
        OsFamily::Windows => {
            let b = path.as_bytes();
            path.starts_with("\\\\")
                || path.starts_with("//")
                || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        }
    }
}

fn join_lexical(root: &HostPath, relative: &str) -> String {
    let sep = match root.family() {
        OsFamily::Posix => '/',
        OsFamily::Windows => '\\',
    };
    let base = root.as_str();
    if base.ends_with(sep) {
        format!("{base}{relative}")
    } else {
        format!("{base}{sep}{relative}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_tiers_match_exact_mib_boundaries() {
        assert_eq!(classify_size(0), SizeClass::Editable);
        assert_eq!(classify_size(MAX_EDIT_BYTES), SizeClass::Editable);
        assert_eq!(classify_size(MAX_EDIT_BYTES + 1), SizeClass::ReadOnlyRange);
        assert_eq!(classify_size(MAX_READ_ONLY_BYTES), SizeClass::ReadOnlyRange);
        assert_eq!(
            classify_size(MAX_READ_ONLY_BYTES + 1),
            SizeClass::MetadataOnly
        );
    }

    #[test]
    fn binary_detection_handles_nul_and_utf16_bom() {
        assert!(!is_binary_whole(b"hello world\n"));
        assert!(is_binary_whole(b"hello\0world"));
        // NUL past 8 KiB is binary for whole reads, not for prefix sniff.
        let mut late_nul = vec![b'a'; BINARY_WINDOW + 10];
        late_nul[BINARY_WINDOW + 5] = 0;
        assert!(is_binary_whole(&late_nul));
        assert!(!is_binary_prefix(&late_nul));
        // UTF-16 with BOM is not binary despite NUL bytes in ASCII chars.
        assert!(!is_binary_whole(b"\xFF\xFEh\x00i\x00"));
        assert!(!is_binary_whole(b"\xFE\xFF\x00h\x00i"));
        // UTF-16 without BOM is treated as binary.
        assert!(is_binary_whole(b"h\x00i\x00"));
    }

    #[test]
    fn private_keys_detected_by_name_or_first_line() {
        assert!(is_private_key("id_ed25519", b"anything"));
        assert!(is_private_key("id_rsa", b""));
        assert!(is_private_key("server.key", b""));
        assert!(is_private_key("putty.PPK", b""));
        assert!(!is_private_key("id_ed25519.pub", b"ssh-ed25519 AAAA..."));
        assert!(is_private_key(
            "secret.txt",
            b"-----BEGIN OPENSSH PRIVATE KEY-----\n..."
        ));
        assert!(is_private_key(
            "cert.pem",
            b"\xEF\xBB\xBF-----BEGIN RSA PRIVATE KEY-----\r\n..."
        ));
        assert!(!is_private_key(
            "cert.pem",
            b"-----BEGIN CERTIFICATE-----\n..."
        ));
        assert!(is_private_key(
            "key.txt",
            b"PuTTY-User-Key-File-3: ssh-rsa\n"
        ));
        assert!(is_private_key("age.txt", b"AGE-SECRET-KEY-1XYZ\n"));
        // UTF-16 LE BOM private key must also be detected.
        let mut utf16le_key = vec![0xFF, 0xFE];
        for unit in "-----BEGIN OPENSSH PRIVATE KEY-----\n".encode_utf16() {
            utf16le_key.extend_from_slice(&unit.to_le_bytes());
        }
        assert!(is_private_key("secret.txt", &utf16le_key));
        assert!(!is_private_key("README.md", b"# Hello\n"));
    }

    #[test]
    fn age_identity_is_detected_after_comments_with_or_without_bom() {
        let identity = "# created: 2026-12-01T12:00:00Z\r\n# public key: age1example\r\n\r\nAGE-SECRET-KEY-1EXAMPLE\r\n";
        assert!(is_private_key("identity.txt", identity.as_bytes()));
        let utf8_bom = [b"\xEF\xBB\xBF".as_slice(), identity.as_bytes()].concat();
        assert!(is_private_key("identity.txt", &utf8_bom));

        for (bom, encode) in [
            ([0xFF, 0xFE], u16::to_le_bytes as fn(u16) -> [u8; 2]),
            ([0xFE, 0xFF], u16::to_be_bytes),
        ] {
            let mut bytes = bom.to_vec();
            bytes.extend(identity.encode_utf16().flat_map(encode));
            assert!(is_private_key("identity.txt", &bytes));
        }
    }

    #[test]
    fn private_key_headers_are_detected_after_windows_1252_comments() {
        for marker in [
            "AGE-SECRET-KEY-1EXAMPLE",
            "-----BEGIN ENCRYPTED PRIVATE KEY-----",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "-----BEGIN PGP PRIVATE KEY BLOCK-----",
            "PuTTY-User-Key-File-3: ssh-ed25519",
        ] {
            let mut bytes = b"\r\n \t# created: caf\xe9\r\n# public key: age1example\n\n".to_vec();
            bytes.extend_from_slice(marker.as_bytes());
            assert!(is_private_key("identity.txt", &bytes), "{marker}");
        }
    }

    #[test]
    fn utf16_key_headers_are_detected_after_invalid_comment_units() {
        for (bom, encode) in [
            ([0xFF, 0xFE], u16::to_le_bytes as fn(u16) -> [u8; 2]),
            ([0xFE, 0xFF], u16::to_be_bytes),
        ] {
            let mut bytes = bom.to_vec();
            bytes.extend("# comment ".encode_utf16().flat_map(encode));
            bytes.extend(encode(0xD800));
            bytes.extend(
                "\nAGE-SECRET-KEY-1EXAMPLE\n"
                    .encode_utf16()
                    .flat_map(encode),
            );
            assert!(is_private_key("identity.txt", &bytes));
        }
    }

    #[test]
    fn age_identity_sniff_stops_at_the_first_non_comment_line_and_window() {
        assert!(!is_private_key(
            "identity.txt",
            b"# example\nOrdinary text\nAGE-SECRET-KEY-1EXAMPLE\n"
        ));
        let long_header = format!("# {}\nAGE-SECRET-KEY-1EXAMPLE\n", " ".repeat(512));
        assert!(!is_private_key("identity.txt", long_header.as_bytes()));
    }

    #[test]
    fn line_endings_detect_majority_ties_go_to_lf_and_preserve_final_newline() {
        let (norm, info) = detect_and_normalize_line_endings("a\r\nb\r\nc");
        assert_eq!(norm, "a\nb\nc");
        assert_eq!(info.ending, LineEnding::Crlf);
        assert!(!info.mixed);
        assert_eq!(restore_line_endings(&norm, info.ending), "a\r\nb\r\nc");

        // Tie between LF and CRLF goes to LF and flags mixed.
        let (norm, info) = detect_and_normalize_line_endings("a\nb\r\n");
        assert_eq!(norm, "a\nb\n");
        assert_eq!(info.ending, LineEnding::Lf);
        assert!(info.mixed);

        // Majority CR wins.
        let (norm, info) = detect_and_normalize_line_endings("a\rb\rc\nd");
        assert_eq!(norm, "a\nb\nc\nd");
        assert_eq!(info.ending, LineEnding::Cr);
        assert!(info.mixed);
        assert_eq!(restore_line_endings(&norm, LineEnding::Cr), "a\rb\rc\rd");

        // No trailing newline stays without one.
        let (norm, info) = detect_and_normalize_line_endings("single line");
        assert_eq!(norm, "single line");
        assert_eq!(info.ending, LineEnding::Lf);
        assert!(!info.mixed);
    }

    #[test]
    fn sanitize_display_name_strips_controls_and_bidi_only() {
        assert_eq!(
            sanitize_display_name("normal-file_1.rs"),
            "normal-file_1.rs"
        );
        assert_eq!(sanitize_display_name("tài-liệu.md"), "tài-liệu.md");
        assert_eq!(
            sanitize_display_name("evil\u{202E}txt.exe\x1b[31m\n\0"),
            "eviltxt.exe[31m"
        );
        assert_eq!(sanitize_display_name("a\u{200F}\u{2066}b\u{0085}c"), "abc");
    }

    #[test]
    fn staged_file_name_respects_255_byte_and_utf16_budgets() {
        assert_eq!(
            staged_file_name("app.rs", 0x0123_4567_89ab_cdef),
            ".app.rs.tauminus-save-0123456789abcdef"
        );
        // Multi-byte UTF-8 name over 223 bytes cuts on a char boundary.
        let long = "ệ".repeat(100); // 300 bytes
        let staged = staged_file_name(&long, 42);
        assert!(staged.len() <= 255);
        assert!(staged.encode_utf16().count() <= 255);
        assert!(staged.starts_with('.'));
        assert!(staged.ends_with(".tauminus-save-000000000000002a"));
    }

    #[test]
    fn compare_entries_puts_folders_first_case_insensitive() {
        let mut items = vec![
            (false, "b.txt"),
            (true, "src"),
            (false, "A.txt"),
            (true, "Docs"),
        ];
        items.sort_by(|a, b| compare_entries(a.0, a.1, b.0, b.1));
        assert_eq!(
            items,
            vec![
                (true, "Docs"),
                (true, "src"),
                (false, "A.txt"),
                (false, "b.txt"),
            ]
        );
    }

    #[test]
    fn resolve_lexical_confines_paths_to_root() {
        let root = HostPath::parse(OsFamily::Posix, "/srv/app").unwrap();
        assert_eq!(resolve_lexical(&root, "").unwrap(), root);
        assert_eq!(resolve_lexical(&root, ".").unwrap(), root);
        assert_eq!(
            resolve_lexical(&root, "src/main.rs").unwrap().as_str(),
            "/srv/app/src/main.rs"
        );
        assert_eq!(
            resolve_lexical(&root, "/srv/app/src/main.rs")
                .unwrap()
                .as_str(),
            "/srv/app/src/main.rs"
        );
        assert_eq!(
            resolve_lexical(&root, " leading.txt").unwrap().as_str(),
            "/srv/app/ leading.txt"
        );
        assert!(resolve_lexical(&root, "../secret").is_err());
        assert!(resolve_lexical(&root, "src/../../etc/passwd").is_err());
        assert!(resolve_lexical(&root, "/srv/app2/file").is_err());
        assert!(resolve_lexical(&root, "/etc/passwd").is_err());
    }

    #[test]
    fn preserve_mode_strips_special_bits() {
        assert_eq!(preserve_mode(Some(0o4755), Some(0o644), 0o600), 0o755);
        assert_eq!(preserve_mode(None, Some(0o2640), 0o600), 0o640);
        assert_eq!(preserve_mode(None, None, 0o600), 0o600);
    }
}
