// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Fuzz entry points for `tauminus-guard` wire framing and JSON payloads.

use std::io::Cursor;

use crate::wire;

/// Parses `data` both as framed broker messages (`read_frame` + `parse`) and as
/// unframed JSON frame bodies for every broker/check wire message type.
pub fn parse_frames(data: &[u8]) {
    let mut cursor = Cursor::new(data);
    while let Ok(body) = wire::read_frame(&mut cursor, wire::DESKTOP_FRAME) {
        parse_body(&body);
    }
    if data.len() <= wire::DESKTOP_FRAME {
        parse_body(data);
    }
}

fn parse_body(body: &[u8]) {
    if let Ok(wire::FromDesktop::Policy {
        revision,
        active,
        allow,
        deny,
    }) = wire::parse::<wire::FromDesktop>(body)
    {
        let _ = wire::policy(revision, active, &allow, &deny);
    }
    let _ = wire::parse::<wire::Request>(body);
    let _ = wire::parse::<wire::ReceiptReady>(body);
    let _ = wire::parse::<wire::HookReceipt>(body);
    let _ = wire::parse::<wire::Reply>(body);
}
