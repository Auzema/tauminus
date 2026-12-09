// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{BufRead, BufReader, Read};

use serde::Deserialize;
use tauminus_domain::{RecordingMeta, TerminalSize, cast_header, cast_output, cast_resize};
use zeroize::Zeroizing;

use super::{MAX_BYTES, RecordingError, RecordingStore, Recordings, now_ms};

#[derive(Deserialize)]
struct Header {
    version: u8,
    width: u16,
    height: u16,
    timestamp: Option<i64>,
    title: Option<String>,
}

impl Recordings {
    /// Imports a new personal recording. Its title and terminal output stay sealed.
    pub async fn import_cast(
        &self,
        source: impl Read + Send + 'static,
    ) -> Result<RecordingMeta, RecordingError> {
        let public = self.vault.recording_keys().await?.public;
        let store = std::sync::Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || import(store.as_ref(), &public, source))
            .await
            .map_err(|e| RecordingError::Store(e.to_string()))?
    }
}

fn invalid(reason: &'static str) -> RecordingError {
    RecordingError::InvalidCast(reason)
}

// The recorder accepts a 4 MiB initial screen. A JSON escape can occupy six bytes.
const MAX_LINE: usize = 6 * super::MAX_INITIAL + 1024;

fn read_line(reader: &mut impl BufRead, line: &mut String) -> Result<usize, RecordingError> {
    let n = reader
        .take(MAX_LINE as u64 + 1)
        .read_line(line)
        .map_err(|_| invalid("unreadable asciicast line"))?;
    if n > MAX_LINE {
        return Err(invalid("asciicast line is too long"));
    }
    Ok(n)
}

// xterm needs at least two columns. cast.ts caps replay at 1000 columns and 500 rows.
fn playback_size(width: u16, height: u16) -> Option<TerminalSize> {
    ((2..=1000).contains(&width) && height <= 500)
        .then(|| TerminalSize::new(width, height).ok())
        .flatten()
}

fn import(
    store: &dyn RecordingStore,
    public: &[u8; 32],
    source: impl Read,
) -> Result<RecordingMeta, RecordingError> {
    let mut reader = BufReader::new(source.take(MAX_BYTES + 1));
    let mut line = Zeroizing::new(String::new());
    let mut consumed = read_line(&mut reader, &mut line)? as u64;
    if consumed > MAX_BYTES {
        return Err(invalid("recording exceeds the size limit"));
    }
    if !line.trim_start().starts_with('{') {
        return Err(invalid("expected an asciicast v2 header object"));
    }
    let header: Header =
        serde_json::from_str(&line).map_err(|_| invalid("expected an asciicast v2 header"))?;
    let size = playback_size(header.width, header.height)
        .ok_or_else(|| invalid("invalid terminal size"))?;
    if header.version != 2 {
        return Err(invalid("only asciicast v2 is supported"));
    }
    let started_ms = match header.timestamp {
        Some(t) => t
            .checked_mul(1000)
            .filter(|ms| ms.unsigned_abs() <= 8_640_000_000_000_000)
            .ok_or_else(|| invalid("invalid start time"))?,
        None => now_ms(),
    };
    let mut meta = RecordingMeta {
        id: store.new_id(),
        title: "Imported recording".into(),
        host: None,
        project: None,
        session: None,
        started_ms,
        duration_ms: 0,
        bytes: 0,
        truncated: false,
        complete: false,
    };
    let header = cast_header(size, started_ms, header.title.as_deref().unwrap_or(""));
    let mut sink = store
        .create_import(&meta, public)
        .map_err(RecordingError::Store)?;
    let result = (|| {
        let mut written = header.len() as u64;
        let mut last = 0;
        for chunk in header.as_bytes().chunks(64 * 1024) {
            sink.write(chunk).map_err(RecordingError::Store)?;
        }
        loop {
            line.clear();
            let n = read_line(&mut reader, &mut line)?;
            if n == 0 {
                break;
            }
            consumed += n as u64;
            if consumed > MAX_BYTES {
                return Err(invalid("recording exceeds the size limit"));
            }
            let (seconds, kind, data): (f64, String, String) =
                serde_json::from_str(&line).map_err(|_| invalid("invalid event"))?;
            let time = std::time::Duration::try_from_secs_f64(seconds)
                .ok()
                .and_then(|t| u64::try_from(t.as_micros()).ok())
                .ok_or_else(|| invalid("invalid event time"))?;
            if time < last {
                return Err(invalid("event times must be ordered"));
            }
            last = time;
            let event = match kind.as_str() {
                "m" => continue,
                "o" => {
                    meta.bytes += data.len() as u64;
                    cast_output(time, &data)
                }
                "r" => {
                    let size = data
                        .split_once('x')
                        .and_then(|(w, h)| playback_size(w.parse().ok()?, h.parse().ok()?))
                        .ok_or_else(|| invalid("invalid resize event"))?;
                    cast_resize(time, size)
                }
                _ => return Err(invalid("only output and resize events can be imported")),
            };
            meta.duration_ms = time / 1000;
            written += event.len() as u64;
            if written > MAX_BYTES {
                return Err(invalid("recording exceeds the size limit"));
            }
            for chunk in event.as_bytes().chunks(64 * 1024) {
                sink.write(chunk).map_err(RecordingError::Store)?;
            }
        }
        meta.complete = true;
        sink.finish(&meta).map_err(RecordingError::Store)
    })();
    if let Err(error) = result {
        store.delete(&meta.id).map_err(RecordingError::Store)?;
        return Err(error);
    }
    Ok(meta)
}
