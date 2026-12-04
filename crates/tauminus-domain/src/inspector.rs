// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Inspector's width on one device (spec 7.5, ADR 0042).
//!
//! The width is saved per device and class like the sidebar's. A width out
//! of range, from an old or edited layout, is clamped instead of refused:
//! losing a width closes nothing, and the Inspector must still show.

use crate::sidebar::clamp_px;

/// Narrowest Inspector in CSS px.
pub const MIN_WIDTH: u16 = 200;
/// Widest Inspector in CSS px.
pub const MAX_WIDTH: u16 = 460;
/// The Inspector's width on a device that saved none.
pub const DEFAULT_WIDTH: u16 = 320;

/// The Inspector of one device: its width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inspector {
    width: u16,
}

impl Default for Inspector {
    /// [`DEFAULT_WIDTH`] wide.
    fn default() -> Self {
        Self {
            width: DEFAULT_WIDTH,
        }
    }
}

impl Inspector {
    /// `width` rounded and clamped to [`MIN_WIDTH`, `MAX_WIDTH`]; a width
    /// that is not a number takes [`DEFAULT_WIDTH`]. O(1).
    #[must_use]
    pub fn new(width: f64) -> Self {
        Self {
            width: clamp_px(width, MIN_WIDTH, MAX_WIDTH, DEFAULT_WIDTH),
        }
    }

    /// The width in CSS px.
    #[must_use]
    pub fn width(&self) -> u16 {
        self.width
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_is_the_default_width() {
        assert_eq!(Inspector::default().width(), DEFAULT_WIDTH);
    }

    #[test]
    fn a_width_in_range_is_kept_rounded() {
        assert_eq!(Inspector::new(300.4).width(), 300);
        assert_eq!(Inspector::new(300.6).width(), 301);
        assert_eq!(Inspector::new(200.0).width(), MIN_WIDTH);
        assert_eq!(Inspector::new(460.0).width(), MAX_WIDTH);
    }

    #[test]
    fn a_width_out_of_range_is_clamped_to_200_and_460() {
        assert_eq!(Inspector::new(199.0).width(), 200);
        assert_eq!(Inspector::new(-5.0).width(), 200);
        assert_eq!(Inspector::new(461.0).width(), 460);
        assert_eq!(Inspector::new(1e300).width(), 460);
    }

    #[test]
    fn a_width_that_is_not_a_number_takes_the_default() {
        for width in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(Inspector::new(width).width(), DEFAULT_WIDTH);
        }
    }
}
