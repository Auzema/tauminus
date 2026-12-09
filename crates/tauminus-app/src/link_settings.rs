// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where a connect reads the Connections settings (spec 22.1-R3).

use tauminus_domain::link::LinkSettings;
use tauminus_domain::{HostId, settings::Value};

use crate::settings::SettingsBook;

/// The Connections settings for one host. Reading never waits and never
/// fails: a setting the book cannot give reads as its default, so a damaged
/// settings file never stops a connect.
pub trait LinkSettingsSource: Send + Sync + 'static {
    /// An unsaved host uses the app settings without a host-specific override.
    fn link_settings(&self, host: Option<&HostId>) -> LinkSettings;
}

impl LinkSettingsSource for SettingsBook {
    /// The values for `host`: its override, else the App value, else the
    /// default. O(1) per setting.
    fn link_settings(&self, host: Option<&HostId>) -> LinkSettings {
        LinkSettings::from_settings(|id| {
            self.get(id, host).ok().map(|(value, _): (Value, _)| value)
        })
    }
}
