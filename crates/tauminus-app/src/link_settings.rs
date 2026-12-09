// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Where a connect reads the Connections settings (spec 22.1-R3).

use tauminus_domain::link::LinkSettings;
use tauminus_domain::{HostId, IdentityId, settings::Value};

use crate::settings::SettingsBook;

/// The Connections settings for one host. Reading never waits and never
/// fails: a setting the book cannot give reads as its default, so a damaged
/// settings file never stops a connect.
pub trait LinkSettingsSource: Send + Sync + 'static {
    fn link_settings(&self, host: &HostId) -> LinkSettings;

    /// The Connections identity before a new host has an id or any overrides.
    fn new_host_identity(&self) -> Option<IdentityId> {
        None
    }
}

impl LinkSettingsSource for SettingsBook {
    fn new_host_identity(&self) -> Option<IdentityId> {
        let (Value::Text(id), _) = self.get(tauminus_domain::link::IDENTITY, None).ok()? else {
            return None;
        };
        IdentityId::parse(&id).ok()
    }

    /// The values for `host`: its override, else the App value, else the
    /// default. O(1) per setting.
    fn link_settings(&self, host: &HostId) -> LinkSettings {
        LinkSettings::from_settings(|id| {
            self.get(id, Some(host))
                .ok()
                .map(|(value, _): (Value, _)| value)
        })
    }
}
