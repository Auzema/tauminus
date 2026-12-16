// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Limit the native stream before Wry collects it or Tauri constructs a JSON tree.
//! The decoded validator remains authoritative for escapes, types and field sizes.

use std::io::{self, Read};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use tauri::http::{header::CONTENT_TYPE, request::Builder};

use super::{
    MAX_ARRAY_ITEMS, MAX_JSON_DEPTH, RAW_NOTE_FRAME_BYTES, RAW_NOTE_METADATA_BYTES, max_raw_bytes,
    max_string_bytes, max_total_string_bytes,
};

const CHUNK: usize = 8192;
const SEGMENT_COST: usize = CHUNK + 3 * size_of::<Vec<u8>>();

// One largest recording can grow its 32 MiB buffer to 64 MiB, and one largest
// JSON request can hold both segments and a contiguous copy. Eight small
// requests can still use 64 KiB each while the general pool is occupied.
static BUDGET: LazyLock<Arc<Budget>> =
    LazyLock::new(|| Arc::new(Budget::new(32, 128 * 1024 * 1024, 8, 64 * 1024)));

#[derive(Debug, Default)]
struct Used {
    requests: usize,
    controls: usize,
    bytes: usize,
    control_bytes: usize,
}

#[derive(Debug)]
struct Budget {
    requests: usize,
    bytes: usize,
    control_slots: usize,
    small_bytes: usize,
    used: Mutex<Used>,
}

impl Budget {
    fn new(requests: usize, bytes: usize, control_slots: usize, small_bytes: usize) -> Self {
        Self {
            requests,
            bytes,
            control_slots,
            small_bytes,
            used: Mutex::default(),
        }
    }

    fn admit(
        self: &Arc<Self>,
        known_size: Option<usize>,
        control_command: bool,
    ) -> io::Result<Receipt> {
        let bytes = known_size.unwrap_or(0);
        let mut used = self.used.lock().unwrap_or_else(PoisonError::into_inner);
        // Only protocol controls may use the reserved lane, including unknown-size GTK streams.
        let control = control_command
            && bytes <= self.small_bytes
            && used.controls < self.control_slots
            && used.control_bytes + bytes <= self.control_slots * self.small_bytes;
        if control {
            used.controls += 1;
            used.control_bytes += bytes;
        } else {
            self.reserve_general(&mut used, bytes, true)?;
        }
        Ok(Receipt {
            budget: self.clone(),
            bytes,
            control,
            reading: true,
        })
    }

    fn reserve_general(
        &self,
        used: &mut Used,
        additional: usize,
        new_request: bool,
    ) -> io::Result<()> {
        let bytes = used.bytes.checked_add(additional).ok_or_else(refused)?;
        if bytes > self.bytes - self.control_slots * self.small_bytes
            || (new_request && used.requests == self.requests - self.control_slots)
        {
            return Err(refused());
        }
        used.requests += usize::from(new_request);
        used.bytes = bytes;
        Ok(())
    }
}

/// A reader owns its slot and peak bytes through parsing. Its payload can outlive the reader.
#[derive(Debug)]
pub(super) struct Receipt {
    budget: Arc<Budget>,
    bytes: usize,
    control: bool,
    reading: bool,
}

impl Receipt {
    fn ensure(&mut self, bytes: usize) -> io::Result<()> {
        if bytes <= self.bytes {
            return Ok(());
        }
        let mut used = self
            .budget
            .used
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let additional = bytes - self.bytes;
        if self.control
            && bytes <= self.budget.small_bytes
            && used.control_bytes + additional
                <= self.budget.control_slots * self.budget.small_bytes
        {
            used.control_bytes += additional;
        } else {
            self.budget.reserve_general(
                &mut used,
                if self.control { bytes } else { additional },
                self.control,
            )?;
            if self.control {
                used.controls -= 1;
                used.control_bytes -= self.bytes;
                self.control = false;
            }
        }
        self.bytes = bytes;
        Ok(())
    }

    fn split(mut self, payload_bytes: usize) -> wry::protocol_body::Receipt {
        // Both debits already belong to the collector. Transfer only the bytes that
        // Tauri can keep in InvokeMessage after the HTTP request parts are dropped.
        self.bytes -= payload_bytes;
        let payload = Self {
            budget: Arc::clone(&self.budget),
            bytes: payload_bytes,
            control: self.control,
            reading: false,
        };
        wry::protocol_body::Receipt {
            parsing: Arc::new(self),
            payload: Arc::new(payload),
        }
    }
}

impl Drop for Receipt {
    fn drop(&mut self) {
        let mut used = self
            .budget
            .used
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if self.control {
            used.controls -= usize::from(self.reading);
            used.control_bytes -= self.bytes;
        } else {
            used.requests -= usize::from(self.reading);
            used.bytes -= self.bytes;
        }
    }
}

fn refused() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "IPC request exceeds its bound or is malformed",
    )
}

/// Count string bytes as they arrive, including escapes that straddle native
/// reads. Each UTF-16 surrogate pair represents four UTF-8 bytes.
#[derive(Clone, Copy, Default)]
struct Frame {
    array: bool,
    next_item: bool,
}

// Guards may follow data. Only a top-level data string starting with the paste
// marker can provisionally exceed the ordinary limits before check_user_send.
#[derive(Default)]
struct RawNote {
    prefix: [u8; 6],
    data: bool,
    frame_bytes: usize,
}

struct JsonScan {
    raw_note: Option<RawNote>,
    string: bool,
    escaped: bool,
    hex_left: u8,
    scalar: u16,
    string_bytes: usize,
    total_string_bytes: usize,
    depth: usize,
    frames: [Frame; MAX_JSON_DEPTH],
    items: usize,
    arrays: usize,
    members: usize,
    separators: usize,
}

impl Default for JsonScan {
    fn default() -> Self {
        Self {
            raw_note: None,
            string: false,
            escaped: false,
            hex_left: 0,
            scalar: 0,
            string_bytes: 0,
            total_string_bytes: 0,
            depth: 0,
            frames: [Frame::default(); MAX_JSON_DEPTH],
            items: 0,
            arrays: 0,
            members: 0,
            separators: 0,
        }
    }
}

impl JsonScan {
    fn count_string(
        &mut self,
        decoded: u8,
        added: usize,
        mut string_limit: usize,
        mut total_limit: usize,
    ) -> io::Result<()> {
        let offset = self.string_bytes;
        self.string_bytes += added;
        self.total_string_bytes += added;
        if let Some(note) = &mut self.raw_note {
            if self.depth == 1 {
                if let Some(slot) = note.prefix.get_mut(offset) {
                    *slot = decoded;
                }
                if note.data && self.string_bytes > string_limit && note.prefix == *b"\x1b[200~" {
                    string_limit = RAW_NOTE_FRAME_BYTES;
                    note.frame_bytes = self.string_bytes;
                }
            }
            if note.frame_bytes != 0 {
                total_limit = note.frame_bytes + RAW_NOTE_METADATA_BYTES;
            }
        }
        if self.string_bytes > string_limit || self.total_string_bytes > total_limit {
            return Err(refused());
        }
        Ok(())
    }

    fn accept(&mut self, bytes: &[u8], string_limit: usize, total_limit: usize) -> io::Result<()> {
        for &byte in bytes {
            if self.string {
                // Neither a short JSON escape nor a surrogate can match the ASCII prefix.
                let mut decoded = 0;
                let added = if self.hex_left != 0 {
                    let digit = char::from(byte).to_digit(16).ok_or_else(refused)?;
                    self.scalar =
                        (self.scalar << 4) | u16::try_from(digit).map_err(|_| refused())?;
                    self.hex_left -= 1;
                    if self.hex_left != 0 {
                        0
                    } else if (0xd800..=0xdfff).contains(&self.scalar) {
                        2
                    } else {
                        decoded = u8::try_from(self.scalar).unwrap_or_default();
                        char::from_u32(u32::from(self.scalar))
                            .ok_or_else(refused)?
                            .len_utf8()
                    }
                } else if self.escaped {
                    self.escaped = false;
                    if byte == b'u' {
                        self.hex_left = 4;
                        self.scalar = 0;
                        0
                    } else {
                        1
                    }
                } else {
                    decoded = byte;
                    match byte {
                        b'"' => {
                            self.string = false;
                            0
                        }
                        b'\\' => {
                            self.escaped = true;
                            0
                        }
                        _ => 1,
                    }
                };
                self.count_string(decoded, added, string_limit, total_limit)?;
            } else {
                if let Some(frame) = self.depth.checked_sub(1).map(|i| &mut self.frames[i])
                    && frame.array
                    && frame.next_item
                    && !byte.is_ascii_whitespace()
                    && byte != b']'
                {
                    self.items += 1;
                    if self.items > MAX_ARRAY_ITEMS {
                        return Err(refused());
                    }
                    frame.next_item = false;
                }
                match byte {
                    b'"' => {
                        self.string = true;
                        self.string_bytes = 0;
                    }
                    b'{' | b'[' => {
                        self.arrays += usize::from(byte == b'[');
                        let frame = self.frames.get_mut(self.depth).ok_or_else(refused)?;
                        *frame = Frame {
                            array: byte == b'[',
                            next_item: true,
                        };
                        self.depth += 1;
                    }
                    b'}' | b']' => self.depth = self.depth.checked_sub(1).ok_or_else(refused)?,
                    // Bound object members and numeric/empty collection elements before serde
                    // allocates each Value. Commas in strings have already been handled above.
                    b',' | b':' => {
                        if self.depth == 1
                            && let Some(note) = &mut self.raw_note
                        {
                            note.data = byte == b':'
                                && self.string_bytes == 4
                                && note.prefix.starts_with(b"data");
                        }
                        self.members += usize::from(byte == b':');
                        if byte == b',' && self.depth != 0 {
                            self.frames[self.depth - 1].next_item = true;
                        }
                        self.separators += 1;
                        if self.separators > MAX_ARRAY_ITEMS * 4 {
                            return Err(refused());
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }

    fn decoded_charge(&self) -> usize {
        // Allow the parser scratch and owned strings, old and new array
        // capacities (including the initial four slots), and one map node
        // with its keys, values and links per member. Counts come from this
        // stream and are independently capped by its wire and grammar limits.
        let value = size_of::<serde_json::Value>();
        let arrays = self
            .items
            .saturating_add(4 * self.arrays)
            .saturating_mul(3 * value);
        let objects = self.members * 12 * (size_of::<String>() + value + size_of::<usize>());
        (4 * self.total_string_bytes)
            .saturating_add(arrays)
            .saturating_add(objects)
    }
}

pub(super) struct Body {
    raw: Vec<u8>,
    segments: Vec<Vec<u8>>,
    pub(super) len: usize,
    pub(super) limit: usize,
    json: bool,
    string_limit: usize,
    total_limit: usize,
    scan: JsonScan,
    receipt: Option<Receipt>,
}

impl Body {
    pub(super) fn new(request: &Builder, known_size: Option<usize>) -> io::Result<Self> {
        Self::new_in(request, known_size, &BUDGET)
    }

    fn new_in(
        request: &Builder,
        known_size: Option<usize>,
        budget: &Arc<Budget>,
    ) -> io::Result<Self> {
        let headers = request.headers_ref().ok_or_else(refused)?;
        if headers.len() > 64
            || headers
                .iter()
                .map(|(k, v)| k.as_str().len() + v.as_bytes().len())
                .sum::<usize>()
                > 48 * 1024
        {
            return Err(refused());
        }
        let uri = request.uri_ref().ok_or_else(refused)?;
        let content_type = request
            .headers_ref()
            .and_then(|headers| headers.get(CONTENT_TYPE))
            .and_then(|v| v.to_str().ok())
            .unwrap_or("application/octet-stream");
        // Only the exact packaged IPC path can select a larger command budget.
        let command = if uri.scheme_str() == Some("ipc") {
            uri.path().strip_prefix('/').unwrap_or_default()
        } else {
            ""
        };
        let json = content_type == "application/json";
        let raw_note = (command == "agent_write_user_send").then(RawNote::default);
        let total_limit = max_total_string_bytes(command);
        // JSON.stringify can expand a decoded control byte to six wire bytes.
        // Leave separate room for bounded numeric arrays, delimiters and metadata.
        let limit = if uri.scheme_str() != Some("ipc") {
            0
        } else if json {
            let wire_strings = if raw_note.is_some() {
                RAW_NOTE_FRAME_BYTES + RAW_NOTE_METADATA_BYTES
            } else {
                total_limit
            };
            wire_strings * 6 + MAX_ARRAY_ITEMS * 32
        } else if content_type == "application/octet-stream" {
            max_raw_bytes(command)
        } else {
            0
        };
        if known_size.is_some_and(|n| n > limit) {
            return Err(refused());
        }
        // Static assets share Wry's custom-protocol hook and have no IPC body.
        let control = matches!(
            command,
            "hosts_list"
                | "ssh_prompt_reply"
                | "session_write"
                | "session_write_bytes"
                | "session_acknowledge"
                | "session_close"
                | "session_resize"
                | "recording_stop"
                | "transfer_cancel"
        ) || command.split_once("__TAURI_CHANNEL__").is_some_and(
            |(plugin, action)| {
                // Custom-protocol URLs may percent-encode either separator.
                matches!(plugin, "plugin:" | "plugin%3A" | "plugin%3a")
                    && matches!(action, "|fetch" | "%7Cfetch" | "%7cfetch")
            },
        );
        let receipt = (uri.scheme_str() == Some("ipc"))
            .then(|| budget.admit(known_size, control))
            .transpose()?;
        Ok(Self {
            raw: Vec::new(),
            segments: Vec::new(),
            len: 0,
            limit,
            json,
            string_limit: max_string_bytes(command),
            total_limit,
            scan: JsonScan {
                raw_note,
                ..JsonScan::default()
            },
            receipt,
        })
    }

    pub(super) fn push(&mut self, chunk: &[u8]) -> io::Result<()> {
        let size = self
            .len
            .checked_add(chunk.len())
            .filter(|&n| n <= self.limit)
            .ok_or_else(refused)?;
        if self.json {
            self.scan
                .accept(chunk, self.string_limit, self.total_limit)?;
            if !chunk.is_empty() {
                self.reserve(size.div_ceil(CHUNK) * SEGMENT_COST)?;
            }
            // Delay the one contiguous wire allocation until every JSON token
            // has been scanned. Even a mostly valid, oversized final string
            // can only allocate fixed-size segments while being read.
            let mut remaining = chunk;
            while !remaining.is_empty() {
                if self.segments.last().is_none_or(|part| part.len() == CHUNK) {
                    // Explicit doubling bounds the old and replacement index together
                    // by three descriptors per live segment, included in SEGMENT_COST.
                    if self.segments.capacity() == self.segments.len() {
                        self.segments
                            .try_reserve_exact(self.segments.len().max(1))
                            .map_err(io::Error::other)?;
                    }
                    let mut part = Vec::new();
                    part.try_reserve_exact(CHUNK).map_err(io::Error::other)?;
                    self.segments.push(part);
                }
                let part = self.segments.last_mut().ok_or_else(refused)?;
                let (next, rest) = remaining.split_at(remaining.len().min(CHUNK - part.len()));
                part.extend_from_slice(next);
                remaining = rest;
            }
        } else {
            if size > self.raw.capacity() {
                let capacity = self
                    .raw
                    .capacity()
                    .saturating_mul(2)
                    .max(size.next_power_of_two())
                    .min(self.limit);
                // Reallocation can retain both buffers until the copy finishes.
                self.reserve(self.raw.capacity() + capacity)?;
                self.raw
                    .try_reserve_exact(capacity - self.len)
                    .map_err(io::Error::other)?;
            }
            self.raw.extend_from_slice(chunk);
        }
        self.len = size;
        Ok(())
    }

    fn reserve(&mut self, bytes: usize) -> io::Result<()> {
        if let Some(receipt) = self.receipt.as_mut() {
            receipt.ensure(bytes)?;
        }
        Ok(())
    }

    pub(super) fn finish(mut self) -> io::Result<wry::protocol_body::ReadBody> {
        let payload_bytes = if self.json {
            self.scan.decoded_charge() + size_of::<serde_json::Value>()
        } else {
            self.raw.capacity()
        };
        if self.json {
            if self.scan.depth != 0 || self.scan.string {
                return Err(refused());
            }
            // The segments overlap assembly. Afterwards the wire input
            // overlaps JSON decoding in Tauri or in the fallback receiver.
            self.reserve(
                self.len
                    .saturating_add((self.segments.len() * SEGMENT_COST).max(payload_bytes)),
            )?;
            self.raw
                .try_reserve_exact(self.len)
                .map_err(io::Error::other)?;
            for piece in self.segments {
                self.raw.extend_from_slice(&piece);
            }
        }
        Ok((
            self.raw,
            self.receipt.map(|receipt| receipt.split(payload_bytes)),
        ))
    }
}

/// Wry calls this before taking ownership of the native stream or `NSData`.
pub(crate) fn read_body(
    request: &Builder,
    reader: &mut dyn Read,
    known_size: Option<usize>,
) -> io::Result<wry::protocol_body::ReadBody> {
    read_from(Body::new(request, known_size)?, reader)
}

fn read_from(mut body: Body, reader: &mut dyn Read) -> io::Result<wry::protocol_body::ReadBody> {
    let mut buf = [0; CHUNK];
    loop {
        let want = (body.limit - body.len + 1).min(CHUNK);
        match reader.read(&mut buf[..want]) {
            Ok(0) => return body.finish(),
            Ok(n) if n <= want => body.push(&buf[..n])?,
            Ok(_) => return Err(refused()),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Read};

    use tauri::http::Request;

    use super::*;
    use crate::ipc_bounds::{MAX_CLIPBOARD_STRING_BYTES, MAX_STRING_BYTES, MAX_TOTAL_STRING_BYTES};

    struct Count<'a> {
        inner: &'a mut dyn Read,
        bytes: usize,
    }
    impl Read for Count<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes += n;
            Ok(n)
        }
    }

    fn request(cmd: &str, mime: &str) -> Builder {
        Request::builder()
            .uri(format!("ipc://localhost/{cmd}"))
            .header(CONTENT_TYPE, mime)
    }

    #[test]
    fn native_stream_and_fallback_share_admission_while_bodies_are_being_parsed() {
        let control_bytes = size_of::<serde_json::Value>();
        let budget = Arc::new(Budget::new(3, 32 + control_bytes, 1, control_bytes));
        let raw = request("fs_write", "application/octet-stream");
        let mut sample = Cursor::new([1_u8; 16]);
        let direct = read_from(Body::new_in(&raw, None, &budget).unwrap(), &mut sample).unwrap();
        let mut fallback = Body::new_in(&raw, Some(16), &budget).unwrap();
        fallback.push(&[2; 16]).unwrap();
        let fallback = fallback.finish().unwrap();

        let mut refused_stream = Cursor::new([3; 16]);
        assert!(
            Body::new_in(&raw, None, &budget)
                .and_then(|b| read_from(b, &mut refused_stream))
                .is_err()
        );
        assert_eq!(refused_stream.position(), 0);
        assert!(Body::new_in(&raw, Some(16), &budget).is_err());
        let control = request("session_close", "application/json");
        let control = Body::new_in(&control, None, &budget).unwrap();
        drop(read_from(control, &mut io::empty()).unwrap());
        drop(direct);
        assert!(Body::new_in(&raw, Some(16), &budget).is_ok());
        drop(fallback);
        let state = budget.used.lock().unwrap();
        assert_eq!((state.requests, state.controls, state.bytes), (0, 0, 0));
    }

    #[test]
    fn failed_json_assembly_releases_segments_and_the_slot() {
        let budget = Arc::new(Budget::new(1, SEGMENT_COST, 0, 0));
        let json = request("recording_start", "application/json");
        let mut body = Body::new_in(&json, None, &budget).unwrap();
        body.push(b"{}").unwrap();
        assert_eq!(budget.used.lock().unwrap().bytes, SEGMENT_COST);
        assert!(body.finish().is_err());
        assert_eq!(budget.used.lock().unwrap().bytes, 0);
        assert!(Body::new_in(&json, None, &budget).is_ok());
    }

    #[test]
    fn unknown_length_acknowledgements_and_channel_fetches_use_the_reserved_slot() {
        let small = SEGMENT_COST + 2;
        let budget = Arc::new(Budget::new(2, small * 2, 1, small));
        let ordinary = request("fs_write", "application/octet-stream");
        let _in_flight = Body::new_in(&ordinary, None, &budget).unwrap();
        assert!(Body::new_in(&ordinary, None, &budget).is_err());
        let body = |cmd| Body::new_in(&request(cmd, "application/json"), None, &budget);
        assert!(body("plugin:__TAURI_CHANNEL__|other").is_err());
        for cmd in [
            "session_acknowledge",
            "plugin:__TAURI_CHANNEL__|fetch",
            "plugin%3A__TAURI_CHANNEL__%7Cfetch",
            "plugin:__TAURI_CHANNEL__%7cfetch",
            "session_close",
            "ssh_prompt_reply",
            "session_write",
        ] {
            let (bytes, receipt) = read_from(body(cmd).unwrap(), &mut &b"{}"[..]).unwrap();
            assert_eq!(bytes, b"{}");
            assert!(body("session_resize").is_err());
            drop(receipt);
        }
    }

    #[test]
    fn thirty_two_pending_commands_release_reader_slots_on_both_transports() {
        for direct in [true, false] {
            let budget = Arc::new(Budget::new(32, 4 * 1024 * 1024, 8, 64 * 1024));
            let wire = br#"{"host":"fixture"}"#;
            let mut pending = Vec::new();
            let mut dispatch = |cmd| {
                let request = request(cmd, "application/json");
                let body =
                    Body::new_in(&request, (!direct).then_some(wire.len()), &budget).unwrap();
                let (bytes, receipt) = read_from(body, &mut &wire[..]).unwrap();
                let receipt = receipt.unwrap();
                let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(parsed["host"], "fixture");
                drop(receipt.parsing);
                pending.push((parsed, receipt.payload));
            };
            for _ in 0..32 {
                dispatch("host_connect");
            }
            for name in ["local_home", "ssh_prompt_reply", "session_write"] {
                dispatch(name);
            }
            let used = budget.used.lock().unwrap();
            assert_eq!((used.requests, used.controls), (0, 0));
            assert!(used.bytes > 0 && used.control_bytes > 0);
            drop(used);
            drop(pending);
            let used = budget.used.lock().unwrap();
            assert_eq!((used.bytes, used.control_bytes), (0, 0));
        }
    }

    #[test]
    fn compact_json_accounts_for_the_decoded_array_before_dispatch() {
        let json = request("example", "application/json");
        let items = vec![0; 160];
        let wire = serde_json::to_vec(&serde_json::json!({"items": items})).unwrap();
        let budget = Arc::new(Budget::new(1, SEGMENT_COST + wire.len(), 0, 0));
        let mut body = Body::new_in(&json, None, &budget).unwrap();
        body.push(&wire).unwrap();
        assert!(body.finish().is_err());
        assert_eq!(budget.used.lock().unwrap().bytes, 0);
    }

    #[test]
    fn raw_reallocation_charges_the_old_buffer_before_growing() {
        let budget = Arc::new(Budget::new(1, 11, 0, 0));
        let raw = request("fs_write", "application/octet-stream");
        let mut body = Body::new_in(&raw, None, &budget).unwrap();
        body.push(b"1234").unwrap();
        assert!(body.push(b"5").is_err());
        assert_eq!(body.raw.capacity(), 4);
        drop(body);
        assert_eq!(budget.used.lock().unwrap().requests, 0);
    }

    #[test]
    fn concurrent_admissions_grant_one_remaining_general_slot() {
        use std::sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        };
        let budget = Arc::new(Budget::new(2, 24, 1, 8));
        let start = Barrier::new(2);
        let hold = Barrier::new(2);
        let granted = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    let admitted = budget.admit(Some(16), false);
                    granted.fetch_add(usize::from(admitted.is_ok()), Ordering::Relaxed);
                    hold.wait();
                    drop(admitted);
                });
            }
        });
        assert_eq!(granted.into_inner(), 1);
        assert!(budget.admit(Some(16), false).is_ok());
    }

    #[test]
    fn reads_at_most_one_extra_byte_at_the_raw_boundary_and_propagates_errors() {
        struct Fail;
        impl Read for Fail {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
        }
        let mut sample = Cursor::new(b"sample");
        assert!(
            read_body(
                &request("hosts_list", "application/octet-stream"),
                &mut sample,
                None
            )
            .is_err()
        );
        assert_eq!(sample.position(), 1);
        let mut empty = io::empty();
        assert!(
            read_body(
                &request("recording_save_checkpoints", "application/octet-stream"),
                &mut empty,
                Some(crate::recordings::MAX_CHECKPOINTS + 1)
            )
            .is_err()
        );
        assert_eq!(
            read_body(
                &request("inspector_write", "application/octet-stream"),
                &mut Fail,
                None
            )
            .unwrap_err()
            .kind(),
            io::ErrorKind::BrokenPipe
        );
    }

    #[test]
    fn wire_budget_counts_escaped_clipboard_text_and_raw_checkpoints() {
        let mut body =
            Body::new(&request("clipboard_write_text", "application/json"), None).unwrap();
        body.push(br#"{"text":""#).unwrap();
        // A number of escaped control characters legitimately exceed the decoded limit on wire.
        let escaped = br"\u0000".repeat(MAX_CLIPBOARD_STRING_BYTES / 6 + 1);
        for part in escaped.chunks(8129) {
            body.push(part).unwrap();
        }
        body.push(br#""}"#).unwrap();
        let (bytes, _receipt) = body.finish().unwrap();
        let parsed: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(parsed["text"].as_str().unwrap().len(), escaped.len() / 6);
        let mut raw = Body::new(
            &request("recording_save_checkpoints", "application/octet-stream"),
            Some(crate::recordings::MAX_CHECKPOINTS),
        )
        .unwrap();
        let piece = [b'r'; CHUNK];
        for _ in 0..crate::recordings::MAX_CHECKPOINTS / CHUNK {
            raw.push(&piece).unwrap();
        }
        assert_eq!(raw.len, crate::recordings::MAX_CHECKPOINTS);
        assert!(raw.raw.capacity() <= raw.limit);
        assert!(raw.push(b"x").is_err());
    }

    #[test]
    fn every_binding_stops_reading_a_ten_mib_literal_at_its_command_limit() {
        // Reuse the parsed bindings used by the invoke-handler suite, with a lazy
        // reader so the receiver never gets a preallocated ten-MiB test string.
        let commands = crate::ipc_tests::oversized_inputs::bound_commands();
        for (cmd, keys) in commands {
            let key = keys.first().map_or("unused", String::as_str);
            let header = format!(r#"{{"{key}":""#);
            let prefix = header.as_bytes();
            let mut input = Cursor::new(prefix)
                .chain(io::repeat(b'x').take(10 * 1024 * 1024))
                .chain(Cursor::new(br#""}"#));
            let request = request(&cmd, "application/json");
            let mut counted = Count {
                inner: &mut input,
                bytes: 0,
            };
            assert!(read_body(&request, &mut counted, None).is_err(), "{cmd}");
            assert!(
                counted.bytes <= prefix.len() + max_string_bytes(&cmd) + CHUNK,
                "{cmd}"
            );
        }
    }

    #[test]
    fn only_a_top_level_paste_can_cross_the_user_send_string_limit() {
        let request = request("agent_write_user_send", "application/json");
        let text = vec![b'x'; MAX_STRING_BYTES];
        for (header, prefix_bytes) in [
            (r#"{"data":""#, 0),
            (r#"{"other":"\u001b[200~"#, 6),
            (r#"{"nested":{"data":"\u001b[200~"#, 6),
            (r#"{"data":"\u001b[201~"#, 6),
        ] {
            let mut body = Body::new(&request, None).unwrap();
            body.push(header.as_bytes()).unwrap();
            body.push(&text[prefix_bytes..]).unwrap();
            assert!(body.push(b"x").is_err(), "{header}");
        }

        let mut body = Body::new(&request, None).unwrap();
        body.push(br#"{"data":""#).unwrap();
        body.push(&text).unwrap();
        body.push(br#"","other":""#).unwrap();
        let remaining = MAX_TOTAL_STRING_BYTES - text.len() - "dataother".len();
        body.push(&text[..remaining]).unwrap();
        assert!(body.push(b"x").is_err());

        let mut body = Body::new(&request, None).unwrap();
        body.push(br#"{"d\u0061ta":"\u00"#).unwrap();
        body.push(br"1B[200~").unwrap();
        body.push(&text).unwrap();
        body.push(br#"\u001b[201~","other":""#).unwrap();
        assert!(body.push(&text[..RAW_NOTE_METADATA_BYTES]).is_err());
    }

    #[test]
    fn json_never_allocates_a_contiguous_body_for_an_oversized_string() {
        let mut body = Body::new(&request("hosts_list", "application/json"), None).unwrap();
        body.push(br#"{"sample":""#).unwrap();
        let bytes = [b'x'; CHUNK];
        for _ in 0..MAX_STRING_BYTES / CHUNK {
            body.push(&bytes).unwrap();
        }
        assert!(body.push(b"x").is_err());
        assert_eq!(body.raw.capacity(), 0);
        assert!(body.segments.iter().all(|part| part.capacity() <= CHUNK));
    }
}
