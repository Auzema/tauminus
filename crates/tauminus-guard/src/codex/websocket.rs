// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The RFC 6455 transport used by the local Codex TUI. No extensions are negotiated.

use super::UnixStream;
use std::io::{self, BufRead, BufReader, Read, Write};

pub(super) const MAX_MESSAGE: usize = 4 * 1024 * 1024;
const MAX_HEADERS: usize = 8192;

pub(super) enum Message {
    Text(Vec<u8>),
    Ping(Vec<u8>),
    Pong,
    Close(Vec<u8>),
}

pub(super) struct Reader {
    stream: BufReader<UnixStream>,
    fragment: Option<Vec<u8>>,
}

impl Reader {
    pub(super) fn handshake(stream: UnixStream) -> io::Result<Self> {
        let mut stream = BufReader::new(stream);
        let mut headers = (&mut stream).take(MAX_HEADERS as u64);
        let mut line = String::new();
        if headers.read_line(&mut line)? == 0 || !line.ends_with("\r\n") {
            return Err(invalid());
        }
        let mut request = line.split_ascii_whitespace();
        if request.next() != Some("GET")
            || !request.next().is_some_and(|path| path.starts_with('/'))
            || request.next() != Some("HTTP/1.1")
            || request.next().is_some()
        {
            return Err(invalid());
        }
        let (mut key, mut upgrade, mut connection, mut version) = (None, false, false, false);
        loop {
            line.clear();
            if headers.read_line(&mut line)? == 0 {
                return Err(invalid());
            }
            let line = line.strip_suffix("\r\n").ok_or_else(invalid)?;
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').ok_or_else(invalid)?;
            let value = value.trim();
            match name.to_ascii_lowercase().as_str() {
                "sec-websocket-key" if key.is_none() && valid_key(value) => {
                    key = Some(value.to_owned());
                }
                "sec-websocket-key" => return Err(invalid()),
                "sec-websocket-version" => version = value == "13",
                "upgrade" => upgrade = value.eq_ignore_ascii_case("websocket"),
                "connection" => {
                    connection = value
                        .split(',')
                        .any(|part| part.trim().eq_ignore_ascii_case("upgrade"));
                }
                _ => {}
            }
        }
        let key = key
            .filter(|_| upgrade && connection && version)
            .ok_or_else(invalid)?;
        write!(
            stream.get_mut(),
            "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Accept: {}\r\n\r\n",
            accept(&key)
        )?;
        // A duplicated Winsock socket can retain its own timeout. Startup is
        // bounded, but waiting for the human at the TUI has no deadline.
        stream.get_ref().set_read_timeout(None)?;
        Ok(Self {
            stream,
            fragment: None,
        })
    }

    pub(super) fn read(&mut self) -> io::Result<Message> {
        loop {
            let mut head = [0_u8; 2];
            self.stream.read_exact(&mut head)?;
            let done = head[0] & 0x80 != 0;
            let opcode = head[0] & 15;
            let control = opcode >= 8;
            let short = head[1] & 127;
            if head[0] & 0x70 != 0 || head[1] & 0x80 == 0 || (control && (!done || short > 125)) {
                return Err(invalid());
            }
            let length = match short {
                126 => {
                    let mut bytes = [0; 2];
                    self.stream.read_exact(&mut bytes)?;
                    u64::from(u16::from_be_bytes(bytes))
                }
                127 => {
                    let mut bytes = [0; 8];
                    self.stream.read_exact(&mut bytes)?;
                    u64::from_be_bytes(bytes)
                }
                value => u64::from(value),
            };
            let length = usize::try_from(length).map_err(|_| invalid())?;
            if length > MAX_MESSAGE
                || (short == 126 && length < 126)
                || (short == 127 && u16::try_from(length).is_ok())
            {
                return Err(invalid());
            }
            let mut mask = [0; 4];
            self.stream.read_exact(&mut mask)?;
            let mut data = vec![0; length];
            self.stream.read_exact(&mut data)?;
            for (i, byte) in data.iter_mut().enumerate() {
                *byte ^= mask[i % 4];
            }
            match opcode {
                0 => {
                    let fragment = self.fragment.as_mut().ok_or_else(invalid)?;
                    if fragment.len() + data.len() > MAX_MESSAGE {
                        return Err(invalid());
                    }
                    fragment.extend(data);
                    if done {
                        return text(self.fragment.take().ok_or_else(invalid)?);
                    }
                }
                1 if self.fragment.is_none() && done => return text(data),
                1 if self.fragment.is_none() => self.fragment = Some(data),
                8 if length != 1 => return Ok(Message::Close(data)),
                9 => return Ok(Message::Ping(data)),
                10 => return Ok(Message::Pong),
                _ => return Err(invalid()),
            }
        }
    }
}

fn text(bytes: Vec<u8>) -> io::Result<Message> {
    str::from_utf8(&bytes).map_err(|_| invalid())?;
    Ok(Message::Text(bytes))
}

pub(super) fn write(out: &mut UnixStream, opcode: u8, bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > MAX_MESSAGE {
        return Err(invalid());
    }
    let mut header = vec![0x80 | opcode];
    match bytes.len() {
        len @ 0..=125 => header.push(u8::try_from(len).map_err(|_| invalid())?),
        len => {
            if let Ok(len) = u16::try_from(len) {
                header.push(126);
                header.extend(len.to_be_bytes());
            } else {
                header.push(127);
                header.extend((len as u64).to_be_bytes());
            }
        }
    }
    out.write_all(&header)?;
    out.write_all(bytes)
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

fn valid_key(key: &str) -> bool {
    key.len() == 24
        && key.ends_with("==")
        && key.as_bytes()[..22]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
}

fn accept(key: &str) -> String {
    const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let digest = sha1(format!("{key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11").into_bytes());
    let mut out = String::with_capacity(28);
    for bytes in digest.chunks(3) {
        let a = bytes[0];
        let b = bytes.get(1).copied().unwrap_or(0);
        let c = bytes.get(2).copied().unwrap_or(0);
        for index in [
            a >> 2,
            ((a & 3) << 4) | (b >> 4),
            ((b & 15) << 2) | (c >> 6),
            c & 63,
        ]
        .into_iter()
        .take(bytes.len() + 1)
        {
            out.push(char::from(BASE64[usize::from(index)]));
        }
        if bytes.len() < 3 {
            out.push('=');
        }
    }
    out
}

/// RFC 3174, used only for the WebSocket handshake.
#[expect(
    clippy::many_single_char_names,
    reason = "RFC 3174 names its five registers A through E"
)]
fn sha1(mut bytes: Vec<u8>) -> [u8; 20] {
    let bits = (bytes.len() as u64) * 8;
    bytes.push(0x80);
    while bytes.len() % 64 != 56 {
        bytes.push(0);
    }
    bytes.extend(bits.to_be_bytes());
    let mut state = [
        0x6745_2301_u32,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    for block in bytes.as_chunks::<64>().0 {
        let mut words = [0_u32; 80];
        for (word, input) in words.iter_mut().zip(block.as_chunks::<4>().0) {
            *word = u32::from_be_bytes(*input);
        }
        for i in 16..80 {
            words[i] = (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (i, word) in words.into_iter().enumerate() {
            let (function, constant) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let next = a
                .rotate_left(5)
                .wrapping_add(function)
                .wrapping_add(e)
                .wrapping_add(constant)
                .wrapping_add(word);
            (a, b, c, d, e) = (next, a, b.rotate_left(30), c, d);
        }
        for (state, word) in state.iter_mut().zip([a, b, c, d, e]) {
            *state = state.wrapping_add(word);
        }
    }
    let mut out = [0; 20];
    for (bytes, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(state) {
        *bytes = word.to_be_bytes();
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn rfc_6455_accept_vector() {
        assert_eq!(
            super::accept("dGhlIHNhbXBsZSBub25jZQ=="),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }
}
