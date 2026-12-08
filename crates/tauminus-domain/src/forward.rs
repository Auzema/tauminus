// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Port forwarding rules saved with a host: local (`ssh -L`), remote
//! (`ssh -R`), and dynamic (`ssh -D`, a SOCKS proxy).

use std::net::{IpAddr, Ipv4Addr};

use thiserror::Error;

use crate::hosts::{ForwardId, HostId, Label, MAX_LABEL};
use crate::project::ProjectId;
use crate::ssh::HostName;

/// Most rules one host keeps.
pub const MAX_FORWARDS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ForwardError {
    #[error("at most {MAX_FORWARDS} forwarding rules per host")]
    TooMany,
    #[error("forwarding rule {0} is listed twice")]
    Duplicate(String),
    #[error("the destination port must be between 1 and 65535")]
    DestinationPort,
    #[error("invalid forwarding destination {0:?}")]
    DestinationHost(String),
    #[error("bind address {0:?} is not an IP address, `loopback` or `any`")]
    BindAddress(String),
    #[error("no forwarding rule {0}")]
    NoSuchRule(String),
}

/// Who can reach a listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exposure {
    /// Only this machine, or for a remote rule only the server itself.
    ThisDevice,
    /// Other machines can connect. The view marks it.
    Network,
}

/// Where a listener binds. Anything but loopback opens the tunnel to the
/// network, as OpenSSH's `GatewayPorts` does, so it is a choice the rule
/// states rather than a default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BindAddress {
    /// 127.0.0.1 and `::1` on this machine; `localhost` on the server.
    Loopback,
    /// Every interface: `0.0.0.0` and `::` here, `""` on the server
    /// (RFC 4254 section 7.1).
    Any,
    Ip(IpAddr),
}

impl BindAddress {
    /// The bind a rule states. Nothing stated is loopback, so a wider bind
    /// is always something the user typed or picked: `any`, or an IP
    /// literal that is not loopback. A host name is refused, so no
    /// resolver decides what is exposed. O(n) in the text.
    ///
    /// # Errors
    /// [`ForwardError::BindAddress`] for anything else.
    pub fn parse(text: &str) -> Result<Self, ForwardError> {
        match text.trim() {
            "" | "loopback" | "localhost" => Ok(Self::Loopback),
            "any" => Ok(Self::Any),
            ip => ip
                .parse::<IpAddr>()
                .map(Self::Ip)
                .map_err(|_| ForwardError::BindAddress(ip.to_owned())),
        }
    }

    /// Who can connect to a listener bound here. Every interface, and any
    /// address that is not loopback, is [`Exposure::Network`].
    pub fn exposure(self) -> Exposure {
        if self.is_loopback() {
            Exposure::ThisDevice
        } else {
            Exposure::Network
        }
    }

    /// True when only this machine (or, for a remote rule, only the
    /// server) can reach the listener.
    pub fn is_loopback(self) -> bool {
        match self {
            Self::Loopback => true,
            Self::Any => false,
            // `::ffff:127.0.0.1` is loopback too.
            Self::Ip(ip) => ip.to_canonical().is_loopback(),
        }
    }

    /// The address a remote rule asks the server to bind, as
    /// `tcpip-forward` spells it.
    pub fn remote_spelling(self) -> String {
        match self {
            Self::Loopback => "localhost".to_owned(),
            Self::Any => String::new(),
            Self::Ip(ip) => ip.to_canonical().to_string(),
        }
    }

    /// Whether a listener bound here and one bound at `other` on the same
    /// port would collide. Equal addresses do, and so does a wildcard
    /// against any address of its family: `0.0.0.0` covers every IPv4
    /// address and `::` every IPv6 one. This build's listeners set
    /// `IPV6_V6ONLY`, so its own `::` does not reach IPv4; another process's
    /// dual-stack `::` may, which only the OS can tell. Two specific
    /// loopback addresses such as 127.0.0.1 and 127.0.0.2 do not collide.
    /// O(1).
    pub fn overlaps(self, other: Self) -> bool {
        let covers = |a: IpAddr, b: IpAddr| {
            a == b
                || (a.is_unspecified() && a.is_ipv4() == b.is_ipv4())
                || (b.is_unspecified() && a.is_ipv4() == b.is_ipv4())
        };
        let ours = self.local_addresses();
        let theirs = other.local_addresses();
        ours.iter().any(|a| theirs.iter().any(|b| covers(*a, *b)))
    }

    /// The addresses a local listener binds, first one required. Loopback
    /// also tries `::1`, which a machine without IPv6 lacks.
    pub fn local_addresses(self) -> Vec<IpAddr> {
        match self {
            Self::Loopback => vec![
                IpAddr::V4(Ipv4Addr::LOCALHOST),
                IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
            ],
            Self::Any => vec![
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED),
            ],
            // `::ffff:a.b.c.d` binds as the IPv4 address it stands for.
            Self::Ip(ip) => vec![ip.to_canonical()],
        }
    }
}

/// A listener: address and port. Port 0 lets the OS (or the server) pick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Bind {
    pub address: BindAddress,
    pub port: u16,
}

impl Bind {
    /// Whether the two listeners would collide: the same real port and
    /// addresses that [`BindAddress::overlaps`]. Port 0 asks the OS for a
    /// free port, so it never collides. O(1).
    pub fn overlaps(self, other: Self) -> bool {
        self.port != 0 && self.port == other.port && self.address.overlaps(other.address)
    }
}

/// Where forwarded connections go.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ForwardHost(String);

impl ForwardHost {
    /// Interface zones have meaning only on an IPv6 link-local destination.
    pub fn parse(text: &str) -> Result<Self, ForwardError> {
        if let Some((address, zone)) = text.split_once('%') {
            if address
                .parse::<std::net::Ipv6Addr>()
                .is_ok_and(|ip| ip.is_unicast_link_local())
                && !zone.is_empty()
                && zone.len() <= 63
                && zone
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                && (!zone.bytes().all(|b| b.is_ascii_digit())
                    || zone.parse::<u32>().is_ok_and(|n| n > 0))
            {
                return Ok(Self(text.to_owned()));
            }
            return Err(ForwardError::DestinationHost(text.into()));
        }
        HostName::parse(text)
            .map(Self::from)
            .map_err(|_| ForwardError::DestinationHost(text.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<HostName> for ForwardHost {
    fn from(host: HostName) -> Self {
        Self(host.to_string())
    }
}

impl std::fmt::Display for ForwardHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// An SSH forwarding destination, resolved on the side that connects to it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Destination {
    pub host: ForwardHost,
    port: u16,
}

impl Destination {
    pub fn new(host: HostName, port: u16) -> Result<Self, ForwardError> {
        Self::from_host(host.into(), port)
    }

    pub fn from_host(host: ForwardHost, port: u16) -> Result<Self, ForwardError> {
        if port == 0 {
            return Err(ForwardError::DestinationPort);
        }
        Ok(Self { host, port })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Forward {
    /// Listens here; each connection goes to `to` as the server sees it.
    Local { bind: Bind, to: Destination },
    /// The server listens; each connection comes back to `to` as this
    /// machine sees it.
    Remote { bind: Bind, to: Destination },
    /// Listens here as a SOCKS proxy; the client names each destination.
    Dynamic { bind: Bind },
}

/// The three kinds of rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ForwardKind {
    Local,
    Remote,
    Dynamic,
}

impl Forward {
    pub fn bind(&self) -> Bind {
        match self {
            Self::Local { bind, .. } | Self::Remote { bind, .. } | Self::Dynamic { bind } => *bind,
        }
    }

    pub fn kind(&self) -> ForwardKind {
        match self {
            Self::Local { .. } => ForwardKind::Local,
            Self::Remote { .. } => ForwardKind::Remote,
            Self::Dynamic { .. } => ForwardKind::Dynamic,
        }
    }

    /// The fixed destination: absent for a SOCKS proxy, whose clients name
    /// theirs, so it has no service to check.
    pub fn destination(&self) -> Option<&Destination> {
        match self {
            Self::Local { to, .. } | Self::Remote { to, .. } => Some(to),
            Self::Dynamic { .. } => None,
        }
    }

    /// Who can connect to the listener.
    pub fn exposure(&self) -> Exposure {
        self.bind().address.exposure()
    }
}

/// What the service behind a rule did when last asked. Apart from the
/// tunnel's state: a tunnel that runs can sit in front of a service that
/// does not answer, and that is not an error of the tunnel (ADR 0010).
/// Times are Unix milliseconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceState {
    /// Nothing asked since the tunnel became active.
    NotChecked,
    /// A SOCKS proxy has no fixed destination to ask.
    NotApplicable,
    Answering {
        at: u64,
    },
    NotResponding {
        cause: String,
        at: u64,
    },
}

/// Longest process name kept, in characters.
pub const MAX_PROCESS_NAME: usize = 64;

/// The name of a process that holds a port. A process chooses its own
/// name, so it is cleaned before it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessName(String);

impl ProcessName {
    /// `raw` without control and invisible (including bidirectional)
    /// characters, trimmed and cut to [`MAX_PROCESS_NAME`] characters.
    /// `None` when nothing is left, so the owner reads unknown. O(n).
    pub fn new(raw: &str) -> Option<Self> {
        let cleaned = clean_text(raw, MAX_PROCESS_NAME);
        let cut: String = cleaned.trim().chars().take(MAX_PROCESS_NAME).collect();
        let cut = cut.trim_end();
        (!cut.is_empty()).then(|| Self(cut.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// `raw` without control and invisible (including bidirectional)
/// characters, cut to `limit` characters. For text that a process or the
/// network chose and the view shows. O(n).
pub fn clean_text(raw: &str, limit: usize) -> String {
    raw.chars()
        .filter(|c| !c.is_control() && !crate::history::invisible(*c))
        .take(limit)
        .collect()
}

/// Who holds a busy port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PortOwner {
    /// The OS did not say, or the lookup could not read the holder, such
    /// as a process of another user on Linux. Shown as unknown, never
    /// guessed.
    Unknown,
    /// A process on this machine.
    Process(ProcessName),
    /// Another rule of this app, on this host.
    Rule { host: HostId, label: Label },
}

/// A listener that could not bind because the port is taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortConflict {
    pub address: BindAddress,
    pub port: u16,
    pub owner: PortOwner,
    /// The first free port among the next [`SUGGESTED_PORTS`]. Not a
    /// reservation: a start with it can still fail.
    pub suggestion: Option<u16>,
}

/// How many ports above a busy one are tried for a suggestion.
pub const SUGGESTED_PORTS: u16 = 50;
/// Lowest port suggested: below it a bind needs privileges.
const LOWEST_SUGGESTED: u32 = 1024;

/// The ports tried after `busy`: the next [`SUGGESTED_PORTS`], kept
/// within 1024 and 65535. `None` when none is left, as for a busy port
/// below 1024 (all fifty are privileged) or 65535. O(1).
pub fn suggestion_window(busy: u16) -> Option<std::ops::RangeInclusive<u16>> {
    let low = (u32::from(busy) + 1).max(LOWEST_SUGGESTED);
    let high = (u32::from(busy) + u32::from(SUGGESTED_PORTS)).min(u32::from(u16::MAX));
    if low > high {
        return None;
    }
    Some(u16::try_from(low).ok()?..=u16::try_from(high).ok()?)
}

/// The first port of [`suggestion_window`] that `is_free` accepts. At most
/// [`SUGGESTED_PORTS`] calls, one bind each; port 0 never conflicts, so
/// it has no suggestion.
pub fn suggest_port(busy: u16, mut is_free: impl FnMut(u16) -> bool) -> Option<u16> {
    if busy == 0 {
        return None;
    }
    suggestion_window(busy)?.find(|port| is_free(*port))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardRule {
    pub id: ForwardId,
    pub label: Label,
    pub forward: Forward,
    /// Start when the host connects, and again when its link returns.
    pub auto_start: bool,
    /// The project this rule belongs to, when it has one (hosts.json
    /// version 14). Whether it names a project that exists is not decided
    /// here.
    pub project: Option<ProjectId>,
}

impl ForwardRule {
    /// A copy under `id` with a free name: `<label> copy`, then `<label>
    /// copy 2`, and so on past the names `rules` already use. It does not
    /// start with the host, since a second rule on the same port would
    /// fight the first for it. O(r²) for r ≤ 64 rules.
    #[must_use]
    pub fn duplicate(&self, id: ForwardId, rules: &[ForwardRule]) -> ForwardRule {
        // Room for " copy 99" inside the longest name.
        let base: String = self.label.as_str().chars().take(MAX_LABEL - 8).collect();
        let taken = |name: &str| rules.iter().any(|r| r.label.as_str() == name);
        let mut name = format!("{base} copy");
        let mut n = 2_u32;
        while taken(&name) {
            name = format!("{base} copy {n}");
            n += 1;
        }
        ForwardRule {
            id,
            // At most MAX_LABEL characters and no control character, since
            // the original had none.
            label: Label::parse(&name).unwrap_or_else(|_| self.label.clone()),
            forward: self.forward.clone(),
            auto_start: false,
            project: self.project.clone(),
        }
    }
}

/// Checks a host's rules: at most [`MAX_FORWARDS`], ids unique. O(r²) with
/// r ≤ 64, which beats hashing at this size.
pub(crate) fn check_rules(rules: &[ForwardRule]) -> Result<(), ForwardError> {
    if rules.len() > MAX_FORWARDS {
        return Err(ForwardError::TooMany);
    }
    for (index, rule) in rules.iter().enumerate() {
        if rules[..index].iter().any(|r| r.id == rule.id) {
            return Err(ForwardError::Duplicate(rule.id.to_string()));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;

    fn rule(id: &str) -> ForwardRule {
        ForwardRule {
            id: ForwardId::parse(id).unwrap(),
            label: Label::parse("db").unwrap(),
            forward: Forward::Dynamic {
                bind: Bind {
                    address: BindAddress::Loopback,
                    port: 1080,
                },
            },
            auto_start: false,
            project: None,
        }
    }

    #[test]
    fn loopback_is_told_apart_from_the_network() {
        assert!(BindAddress::Loopback.is_loopback());
        assert!(BindAddress::Ip(IpAddr::V4(Ipv4Addr::new(127, 0, 0, 2))).is_loopback());
        assert!(BindAddress::Ip(IpAddr::V6(Ipv6Addr::LOCALHOST)).is_loopback());
        let mapped: IpAddr = "::ffff:127.0.0.1".parse().unwrap();
        assert!(BindAddress::Ip(mapped).is_loopback());
        let mapped_lan: IpAddr = "::ffff:10.0.0.1".parse().unwrap();
        assert!(!BindAddress::Ip(mapped_lan).is_loopback());
        assert!(!BindAddress::Any.is_loopback());
        assert!(!BindAddress::Ip(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 2))).is_loopback());
    }

    #[test]
    fn binds_collide_only_on_the_same_port_and_overlapping_addresses() {
        let at = |address, port| Bind { address, port };
        let ip = |text: &str| BindAddress::Ip(text.parse().unwrap());
        let loopback = BindAddress::Loopback;
        assert!(at(loopback, 80).overlaps(at(loopback, 80)));
        assert!(at(loopback, 80).overlaps(at(ip("127.0.0.1"), 80)));
        assert!(!at(loopback, 80).overlaps(at(loopback, 81)));
        // Two specific loopback addresses coexist on one port.
        assert!(!at(ip("127.0.0.1"), 80).overlaps(at(ip("127.0.0.2"), 80)));
        assert!(!at(loopback, 80).overlaps(at(ip("127.0.0.2"), 80)));
        // A wildcard covers the specific addresses of its family.
        assert!(at(BindAddress::Any, 80).overlaps(at(ip("127.0.0.2"), 80)));
        assert!(at(ip("10.0.0.5"), 80).overlaps(at(BindAddress::Any, 80)));
        assert!(at(ip("0.0.0.0"), 80).overlaps(at(ip("192.168.1.2"), 80)));
        assert!(at(ip("::"), 80).overlaps(at(ip("::1"), 80)));
        assert!(!at(ip("::"), 80).overlaps(at(ip("10.0.0.5"), 80)));
        // Port 0 takes a free port, so it collides with nothing.
        assert!(!at(loopback, 0).overlaps(at(loopback, 0)));
    }

    #[test]
    fn the_server_gets_the_rfc_spelling() {
        assert_eq!(BindAddress::Loopback.remote_spelling(), "localhost");
        assert_eq!(BindAddress::Any.remote_spelling(), "");
        let ip = BindAddress::Ip(IpAddr::V6(Ipv6Addr::LOCALHOST));
        assert_eq!(ip.remote_spelling(), "::1");
        let mapped = BindAddress::Ip("::ffff:10.0.0.1".parse().unwrap());
        assert_eq!(mapped.remote_spelling(), "10.0.0.1");
        assert_eq!(
            mapped.local_addresses(),
            ["10.0.0.1".parse::<IpAddr>().unwrap()]
        );
    }

    #[test]
    fn a_destination_needs_a_port() {
        let host = HostName::parse("db.internal").unwrap();
        assert_eq!(
            Destination::new(host.clone(), 0),
            Err(ForwardError::DestinationPort)
        );
        assert_eq!(Destination::new(host, 5432).unwrap().port(), 5432);
    }

    #[test]
    fn rules_are_bounded_and_unique() {
        assert!(check_rules(&[rule("a"), rule("b")]).is_ok());
        assert_eq!(
            check_rules(&[rule("a"), rule("a")]),
            Err(ForwardError::Duplicate("a".into()))
        );
        let many: Vec<_> = (0..=MAX_FORWARDS).map(|i| rule(&format!("r{i}"))).collect();
        assert_eq!(check_rules(&many), Err(ForwardError::TooMany));
        assert!(check_rules(&many[..MAX_FORWARDS]).is_ok());
    }

    #[test]
    fn nothing_stated_binds_loopback_and_a_wider_bind_is_named() {
        assert_eq!(BindAddress::parse("").unwrap(), BindAddress::Loopback);
        assert_eq!(
            BindAddress::parse(" localhost ").unwrap(),
            BindAddress::Loopback
        );
        assert_eq!(BindAddress::parse("any").unwrap(), BindAddress::Any);
        assert_eq!(
            BindAddress::parse("192.168.1.5").unwrap(),
            BindAddress::Ip("192.168.1.5".parse().unwrap())
        );
        assert_eq!(
            BindAddress::parse("db.internal"),
            Err(ForwardError::BindAddress("db.internal".into()))
        );
        assert_eq!(BindAddress::Loopback.exposure(), Exposure::ThisDevice);
        assert_eq!(
            BindAddress::Ip("127.0.0.9".parse().unwrap()).exposure(),
            Exposure::ThisDevice
        );
        assert_eq!(BindAddress::Any.exposure(), Exposure::Network);
        assert_eq!(
            BindAddress::parse("10.0.0.1").unwrap().exposure(),
            Exposure::Network
        );
        let mut wide = rule("w");
        wide.forward = Forward::Dynamic {
            bind: Bind {
                address: BindAddress::Any,
                port: 1080,
            },
        };
        assert_eq!(wide.forward.exposure(), Exposure::Network);
        assert_eq!(rule("l").forward.exposure(), Exposure::ThisDevice);
    }

    #[test]
    fn a_proxy_has_no_destination_to_check() {
        assert_eq!(rule("a").forward.kind(), ForwardKind::Dynamic);
        assert!(rule("a").forward.destination().is_none());
        let to = Destination::new(HostName::parse("db.internal").unwrap(), 5432).unwrap();
        let local = Forward::Local {
            bind: Bind {
                address: BindAddress::Loopback,
                port: 5432,
            },
            to: to.clone(),
        };
        assert_eq!(local.kind(), ForwardKind::Local);
        assert_eq!(local.destination(), Some(&to));
    }

    #[test]
    fn a_suggestion_looks_at_the_next_fifty_ports_and_no_more() {
        assert_eq!(suggestion_window(8080), Some(8081..=8130));
        let mut asked = Vec::new();
        assert_eq!(
            suggest_port(8080, |p| {
                asked.push(p);
                p == 8083
            }),
            Some(8083)
        );
        assert_eq!(asked, [8081, 8082, 8083]);
        let mut calls = 0;
        assert_eq!(
            suggest_port(8080, |_| {
                calls += 1;
                false
            }),
            None
        );
        assert_eq!(calls, 50);
    }

    #[test]
    fn a_suggestion_stays_between_1024_and_65535() {
        assert_eq!(suggestion_window(65535), None);
        assert_eq!(suggestion_window(65500), Some(65501..=65535));
        assert_eq!(suggestion_window(80), None);
        assert_eq!(suggestion_window(1023), Some(1024..=1073));
        let mut calls = 0;
        suggest_port(65530, |_| {
            calls += 1;
            false
        });
        assert_eq!(calls, 5);
        // Port 0 lets the OS pick, so it never conflicts.
        assert_eq!(suggest_port(0, |_| true), None);
    }

    #[test]
    fn a_process_name_is_cleaned_and_empty_reads_unknown() {
        assert_eq!(ProcessName::new("node").unwrap().as_str(), "node");
        assert_eq!(
            ProcessName::new("  a\u{202e}b\nc\u{0}d ").unwrap().as_str(),
            "abcd"
        );
        assert!(ProcessName::new("\u{202e}\u{7}  ").is_none());
        assert!(ProcessName::new("").is_none());
        let long = "x".repeat(200);
        assert_eq!(
            ProcessName::new(&long).unwrap().as_str().chars().count(),
            MAX_PROCESS_NAME
        );
    }

    #[test]
    fn a_duplicate_has_a_new_id_a_free_name_and_does_not_auto_start() {
        let mut original = rule("a");
        original.auto_start = true;
        original.project = Some(ProjectId::parse("p1").unwrap());
        let first = original.duplicate(
            ForwardId::parse("b").unwrap(),
            std::slice::from_ref(&original),
        );
        assert_eq!(first.id.as_str(), "b");
        assert_eq!(first.label.as_str(), "db copy");
        assert_eq!(first.forward, original.forward);
        assert_eq!(first.project, original.project);
        assert!(!first.auto_start);
        let second = original.duplicate(ForwardId::parse("c").unwrap(), &[original.clone(), first]);
        assert_eq!(second.label.as_str(), "db copy 2");
        let long = ForwardRule {
            label: Label::parse(&"é".repeat(MAX_LABEL)).unwrap(),
            ..original
        };
        let copy = long.duplicate(ForwardId::parse("d").unwrap(), &[]);
        assert!(copy.label.as_str().chars().count() <= MAX_LABEL);
        assert!(copy.label.as_str().ends_with(" copy"));
    }
}
