// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What the Connections settings say about one host's next connect: whether
//! a dropped link is retried, the connect limit, the keepalive, a default
//! jump host and a default identity (spec 22.1-R3).
//!
//! A connect reads these once, when it starts, so a change applies to the
//! next connect and never to a link already up (settings apply mode
//! "after reconnecting").
//!
//! Complexity: O(h) for h hops in the default jump list, at most
//! [`SshTarget::MAX_JUMPS`].

use std::time::Duration;

use crate::hosts::{Hop, HostsError, IdentityId};
use crate::settings::Value;
use crate::ssh::{Endpoint, LinkTuning, Route, SshTarget, UserName};

/// The setting ids this module reads.
pub const AUTO_RECONNECT: &str = "connections.autoReconnect";
pub const TIMEOUT: &str = "connections.timeout";
pub const KEEPALIVE: &str = "connections.keepalive";
pub const JUMP: &str = "connections.jump";
pub const IDENTITY: &str = "connections.identity";

/// The setting ids [`LinkSettings::from_settings`] reads: the registered
/// readers of the Connections group (EPIC decision D9). A test fails for a
/// definition of the group that is missing here, or an id here that is not
/// defined.
pub const READS: [&str; 5] = [AUTO_RECONNECT, TIMEOUT, KEEPALIVE, JUMP, IDENTITY];

/// Settings of the Connections group that only label a host in the UI (its
/// tag and the tag's colour) and never reach a connect, so no reader here.
pub const LABELS: [&str; 2] = ["connections.tag", "connections.tagColor"];

/// The Connections settings as they resolve for one host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkSettings {
    /// Whether a link that dropped is retried by itself.
    pub auto_reconnect: bool,
    pub tuning: LinkTuning,
    /// Jump hosts for a host that sets no path of its own, nor do its groups.
    pub jumps: Vec<Hop>,
    /// The vault identity for a host with none of its own.
    pub identity: Option<IdentityId>,
}

impl Default for LinkSettings {
    fn default() -> Self {
        Self {
            auto_reconnect: true,
            tuning: LinkTuning::default(),
            jumps: Vec::new(),
            identity: None,
        }
    }
}

impl LinkSettings {
    /// The reader of the five settings. `get` answers with a setting's
    /// value for the host. A number outside its range is clamped, and a value
    /// of another type or a text that no longer decodes reads as the default.
    #[must_use]
    pub fn from_settings(get: impl Fn(&str) -> Option<Value>) -> Self {
        let defaults = Self::default();
        let seconds = |id: &str, min: i64, max: i64, default: u64| match get(id) {
            Some(Value::Int(n)) => u64::try_from(n.clamp(min, max)).unwrap_or(default),
            _ => default,
        };
        let text = |id: &str| match get(id) {
            Some(Value::Text(t)) => Some(t),
            _ => None,
        };
        let keepalive = seconds(KEEPALIVE, 0, 300, 15);
        Self {
            auto_reconnect: match get(AUTO_RECONNECT) {
                Some(Value::Bool(on)) => on,
                _ => defaults.auto_reconnect,
            },
            tuning: LinkTuning {
                connect_timeout: Duration::from_secs(seconds(TIMEOUT, 5, 120, 15)),
                keepalive: (keepalive > 0).then(|| Duration::from_secs(keepalive)),
            },
            jumps: text(JUMP)
                .and_then(|t| Hop::parse_list(&t).ok())
                .filter(|hops| hops.len() <= SshTarget::MAX_JUMPS)
                .unwrap_or_default(),
            identity: text(IDENTITY).and_then(|t| IdentityId::parse(&t).ok()),
        }
    }

    /// Lays the settings over a resolved target: the limit and the keepalive
    /// always, the default jump hosts when `path_set` says neither the host
    /// nor a group chose a way to reach the server. A hop without a user is
    /// the local user and one without a port is 22, as for `ssh -J`.
    ///
    /// # Errors
    /// [`HostsError::Target`] when a default hop is not a valid endpoint.
    pub fn apply<'a, D>(
        &self,
        target: &mut SshTarget<D>,
        path_set: bool,
        local_user: impl Into<Option<&'a UserName>>,
    ) -> Result<(), HostsError> {
        target.tuning = self.tuning;
        if path_set || self.jumps.is_empty() || target.route != Route::Direct {
            return Ok(());
        }
        let local_user = local_user.into();
        target.jumps = self
            .jumps
            .iter()
            .map(|hop| {
                let user = hop
                    .user
                    .as_ref()
                    .or(local_user)
                    .ok_or(HostsError::MissingLocalUser)?
                    .clone();
                Endpoint::new(user, hop.host.clone(), hop.port.unwrap_or(22))
                    .map_err(|e| HostsError::Target(e.to_string()))
            })
            .collect::<Result<_, _>>()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ssh::AuthOptions;
    use crate::ssh::HostName;

    fn read(values: &[(&str, Value)]) -> LinkSettings {
        LinkSettings::from_settings(|id| {
            values
                .iter()
                .find(|(k, _)| *k == id)
                .map(|(_, v)| v.clone())
        })
    }

    fn target() -> SshTarget {
        let user = UserName::parse("me").unwrap();
        let destination = Endpoint::new(user, HostName::parse("srv.example").unwrap(), 22).unwrap();
        SshTarget::new(destination, vec![], Route::Direct, AuthOptions::default()).unwrap()
    }

    #[test]
    fn every_definition_of_the_group_has_a_reader_and_each_reader_changes_the_result() {
        use crate::settings::{READERS, Registry};
        let registry = Registry::builtin();
        let mut defined: Vec<&str> = registry
            .definitions()
            .filter(|d| d.group == "connections" && !LABELS.contains(&d.id))
            .map(|d| d.id)
            .collect();
        defined.sort_unstable();
        let mut readers = READS.to_vec();
        readers.sort_unstable();
        assert_eq!(defined, readers);
        assert!(READS.iter().all(|id| READERS.contains(id)));
        assert!(
            LABELS
                .iter()
                .all(|id| registry.definitions().any(|d| d.id == *id))
        );
        // Each id, set to a value other than its default, changes what a connect gets.
        let other: [(&str, Value); 5] = [
            (AUTO_RECONNECT, Value::Bool(false)),
            (TIMEOUT, Value::Int(60)),
            (KEEPALIVE, Value::Int(0)),
            (JUMP, Value::Text("gate".into())),
            (IDENTITY, Value::Text("work".into())),
        ];
        for (id, value) in other {
            assert_ne!(read(&[(id, value)]), LinkSettings::default(), "{id}");
        }
    }

    #[test]
    fn nothing_set_reads_the_defaults_a_connect_always_had() {
        let s = read(&[]);
        assert_eq!(s, LinkSettings::default());
        assert!(s.auto_reconnect);
        assert_eq!(s.tuning.connect_timeout, Duration::from_secs(15));
        assert_eq!(s.tuning.keepalive, Some(Duration::from_secs(15)));
    }

    #[test]
    fn numbers_are_clamped_to_their_range_and_zero_turns_the_keepalive_off() {
        let table: &[(&str, i64, u64)] = &[
            (TIMEOUT, i64::MIN, 5),
            (TIMEOUT, 4, 5),
            (TIMEOUT, 5, 5),
            (TIMEOUT, 120, 120),
            (TIMEOUT, 121, 120),
            (TIMEOUT, i64::MAX, 120),
        ];
        for (id, n, secs) in table {
            let s = read(&[(id, Value::Int(*n))]);
            assert_eq!(
                s.tuning.connect_timeout,
                Duration::from_secs(*secs),
                "{id} {n}"
            );
        }
        let keep: &[(i64, Option<u64>)] = &[
            (-1, None),
            (0, None),
            (1, Some(1)),
            (300, Some(300)),
            (301, Some(300)),
        ];
        for (n, secs) in keep {
            let s = read(&[(KEEPALIVE, Value::Int(*n))]);
            assert_eq!(s.tuning.keepalive, secs.map(Duration::from_secs), "{n}");
        }
    }

    #[test]
    fn a_value_of_the_wrong_type_or_a_text_that_does_not_decode_reads_as_the_default() {
        let s = read(&[
            (AUTO_RECONNECT, Value::Text("no".into())),
            (TIMEOUT, Value::Bool(true)),
            (JUMP, Value::Text("ba stion".into())),
            (IDENTITY, Value::Text("a b".into())),
        ]);
        assert_eq!(s, LinkSettings::default());
        let off = read(&[(AUTO_RECONNECT, Value::Bool(false))]);
        assert!(!off.auto_reconnect);
    }

    #[test]
    fn the_default_jump_hosts_apply_only_when_nothing_else_chose_the_path() {
        let me = UserName::parse("me").unwrap();
        let s = read(&[(JUMP, Value::Text("ops@gate:2200, inner".into()))]);
        let mut open = target();
        s.apply(&mut open, false, &me).unwrap();
        let hops: Vec<String> = open.jumps.iter().map(ToString::to_string).collect();
        assert_eq!(hops, ["ops@gate:2200", "me@inner"]);
        // The host or a group chose a path, even an empty one: left alone.
        let mut chosen = target();
        s.apply(&mut chosen, true, &me).unwrap();
        assert_eq!(chosen.jumps.len(), 0);
        // A ProxyCommand route is a path too.
        let mut routed = target();
        routed.route = Route::ProxyCommand("nc %h %p".into());
        s.apply(&mut routed, false, &me).unwrap();
        assert_eq!(routed.jumps.len(), 0);
    }

    #[test]
    fn the_tuning_is_laid_over_every_target() {
        let me = UserName::parse("me").unwrap();
        let s = read(&[(TIMEOUT, Value::Int(60)), (KEEPALIVE, Value::Int(0))]);
        for path_set in [false, true] {
            let mut t = target();
            s.apply(&mut t, path_set, &me).unwrap();
            assert_eq!(t.tuning.connect_timeout, Duration::from_secs(60));
            assert_eq!(t.tuning.keepalive, None);
        }
    }

    #[test]
    fn eight_default_hops_are_the_most() {
        let eight = ["h"; SshTarget::MAX_JUMPS].join(",");
        assert_eq!(
            read(&[(JUMP, Value::Text(eight))]).jumps.len(),
            SshTarget::MAX_JUMPS
        );
        let nine = ["h"; SshTarget::MAX_JUMPS + 1].join(",");
        assert_eq!(read(&[(JUMP, Value::Text(nine))]).jumps.len(), 0);
    }
}
