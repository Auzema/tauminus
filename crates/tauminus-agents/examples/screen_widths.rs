// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Emit the locked crate's width and the actual agent cell advance for
//! each Unicode scalar. Consumed by `ci/agent-widths.mjs`.
use std::io::{self, Write as _};
use unicode_width::UnicodeWidthChar as _;

#[path = "../src/screen/width.rs"]
mod width;

fn main() -> io::Result<()> {
    let mut output = io::BufWriter::new(io::stdout().lock());
    for c in (0..=u32::from(char::MAX)).filter_map(char::from_u32) {
        let raw = c.width().unwrap_or(0);
        let raw = u8::try_from(raw).expect("Unicode cell width fits in one byte");
        let actual = u8::try_from(width::cell_width(c)).expect("agent cell width fits in one byte");
        output.write_all(&[raw, actual])?;
    }
    output.flush()
}
