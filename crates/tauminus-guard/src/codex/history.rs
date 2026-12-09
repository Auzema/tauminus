// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Keep the vendor's history cursors and cap the amount of history in one RPC.

use std::io::{self, BufRead, BufReader, Read};

use serde::{Deserialize, de::IgnoredAny};
use serde_json::{Value, json};

use super::{invalid, websocket::MAX_MESSAGE};

pub(super) enum Packet {
    Message(Value),
    Oversized(i64),
}

pub(super) enum Request {
    Ordinary,
    History { retry: Option<Value> },
}

impl Request {
    pub(super) fn history(message: &mut Value, small_pages: bool) -> Self {
        if message["method"] == "thread/read" {
            return Self::History { retry: None };
        }
        let max = if small_pages { 1 } else { 8 };
        let params = &mut message["params"];
        let limit = match params.get("limit") {
            None | Some(Value::Null) => max,
            Some(value) => match value.as_u64() {
                Some(n) if n > 0 => n.min(max),
                _ => return Self::History { retry: None },
            },
        };
        if !params.is_object() {
            return Self::History { retry: None };
        }
        params["limit"] = json!(limit);
        let retry = (limit > 1).then(|| {
            let mut next = message.clone();
            next["params"]["limit"] = json!(1);
            next
        });
        Self::History { retry }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OversizedReply {
    id: i64,
    #[serde(rename = "result")]
    _result: IgnoredAny,
}

/// Keep the decoder on one stdio frame even when the next frame is already buffered.
struct LineTail<'a, R> {
    input: &'a mut R,
    ended: bool,
}

impl<R: BufRead> Read for LineTail<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.ended {
            return Ok(0);
        }
        let available = self.input.fill_buf()?;
        let available = &available[..out.len().min(available.len())];
        let length = available
            .iter()
            .position(|&c| c == b'\n')
            .map_or(available.len(), |n| {
                self.ended = true;
                n + 1
            });
        out[..length].copy_from_slice(&available[..length]);
        self.input.consume(length);
        Ok(length)
    }
}

pub(super) fn read_rpc(input: &mut impl BufRead) -> io::Result<Packet> {
    let mut line = Vec::new();
    (&mut *input)
        .take((MAX_MESSAGE + 1) as u64)
        .read_until(b'\n', &mut line)?;
    if line.len() <= MAX_MESSAGE {
        if line.last() != Some(&b'\n') {
            return Err(invalid());
        }
        return serde_json::from_slice(&line)
            .map(Packet::Message)
            .map_err(|_| invalid());
    }
    // A history item can exceed the wire limit. Decode only the response ID.
    // Notifications, server requests and malformed envelopes remain fatal.
    // The official TUI assigns integer request IDs. No history is buffered
    // past the regular frame cap, even while discarding an oversized result.
    let tail = LineTail {
        input,
        ended: line.last() == Some(&b'\n'),
    };
    let mut frame = line
        .as_slice()
        .chain(BufReader::new(tail))
        .take(64 * 1024 * 1024);
    let reply = OversizedReply::deserialize(&mut serde_json::Deserializer::from_reader(&mut frame))
        .map_err(|_| invalid())?;
    let mut newline = [0];
    frame.read_exact(&mut newline)?;
    if &newline != b"\n" {
        return Err(invalid());
    }
    Ok(Packet::Oversized(reply.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn a_smaller_page_reuses_the_vendor_cursor_and_sort_direction() {
        let mut request = json!({"id":42,"method":"thread/items/list","params":{
            "threadId":"t","turnId":"turn","cursor":{"itemId":"prior"},"sortDirection":"asc","limit":200
        }});
        let original = request.clone();
        let Request::History { retry: Some(retry) } = Request::history(&mut request, false) else {
            panic!("expected a smaller page")
        };
        assert_eq!(request["params"]["limit"], 8);
        let mut expected = original;
        expected["params"]["limit"] = json!(1);
        assert_eq!(retry, expected);
        assert!(matches!(
            Request::history(&mut request, true),
            Request::History { retry: None }
        ));
        assert_eq!(request, expected);
    }

    #[test]
    fn an_oversized_history_result_leaves_the_next_frame_intact() {
        let body = "a".repeat(MAX_MESSAGE);
        let input = format!("{{\"id\":19,\"result\":\"{body}\"}}\n{{\"id\":22,\"result\":true}}\n");
        let mut reader = Cursor::new(input);
        assert!(matches!(read_rpc(&mut reader), Ok(Packet::Oversized(19))));
        let Ok(Packet::Message(message)) = read_rpc(&mut reader) else {
            panic!("lost next frame")
        };
        assert_eq!(message, json!({"id":22,"result":true}));
        let notification =
            format!("{{\"method\":\"thread/settings/updated\",\"params\":\"{body}\"}}\n");
        assert!(read_rpc(&mut Cursor::new(notification)).is_err());
    }
}
