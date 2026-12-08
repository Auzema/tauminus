// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use unicode_width::UnicodeWidthChar as _;

include!("unicode11_delta.rs");

/// Cell advance of the desktop's Unicode 11 provider. The screen keeps one
/// scalar per cell, so combining characters do not replace their base.
pub(super) fn cell_width(c: char) -> usize {
    if c.is_ascii() {
        return usize::from(!c.is_ascii_control());
    }
    let code = u32::from(c);
    let index = DELTAS.partition_point(|&(_, last, _)| last < code);
    if let Some(&(first, _, width)) = DELTAS.get(index)
        && first <= code
    {
        return usize::from(width);
    }
    c.width().filter(|&width| width <= 2).unwrap_or(0)
}
