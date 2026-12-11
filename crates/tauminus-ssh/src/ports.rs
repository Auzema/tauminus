// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! This machine's ports, for the tunnels: which process holds a busy
//! port, whether a port can be bound, and the plain connect a remote
//! rule's probe makes (ADR 0010).
//!
//! The owner lookup runs once per conflict and only for a listener on
//! this machine. It is bounded at [`LOOKUP_LIMIT`], and the name it finds
//! is cleaned by the caller, since a process chooses it. A process the
//! lookup cannot read gives `None`, which the view shows as unknown. On
//! Linux that is a process of another user. On Windows the query asks for
//! limited rights only, so the OS may name a process of another user (as
//! `netstat -b` would for an administrator); no token comparison is made.

use std::net::IpAddr;
use std::time::Duration;

use tauminus_app::ports::{BoxFuture, LocalPorts};
use tauminus_domain::{BindAddress, Destination, ProcessName};

use crate::tunnel::{bind_socket, no_ipv6};

/// How surely a listener blocks a bind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", windows)),
    allow(dead_code, reason = "only the platform lookups use it")
)]
enum Hold {
    /// The same address, or a wildcard of the wanted address's family.
    Definite,
    /// A `::` listener against an IPv4 want. If it is dual-stack it holds
    /// the port, if it is IPv6-only it does not, and the tables do not say.
    Ambiguous,
}

/// Whether a listener bound at `listener` blocks a bind of `wanted`. A
/// wanted wildcard is blocked by any listener of its family. O(1).
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", windows)),
    allow(dead_code, reason = "only the platform lookups call it")
)]
fn holds(listener: IpAddr, wanted: IpAddr) -> Option<Hold> {
    let (l, w) = (listener.to_canonical(), wanted.to_canonical());
    if l == w
        || (l.is_unspecified() && l.is_ipv4() == w.is_ipv4())
        || (w.is_unspecified() && l.is_ipv4() == w.is_ipv4())
    {
        Some(Hold::Definite)
    } else if l.is_unspecified() && l.is_ipv6() && w.is_ipv4() {
        Some(Hold::Ambiguous)
    } else {
        None
    }
}

/// [`holds`] with a definite answer only. A lookup names a process only for
/// these; when nothing but an ambiguous listener matches, the owner is
/// unknown.
#[cfg_attr(
    not(any(target_os = "linux", target_os = "macos", windows)),
    allow(dead_code, reason = "only the platform lookups call it")
)]
fn definite(listener: IpAddr, wanted: IpAddr) -> bool {
    holds(listener, wanted) == Some(Hold::Definite)
}

/// The longest an owner lookup may take.
const LOOKUP_LIMIT: Duration = Duration::from_secs(2);
/// The most output read from a lookup tool.
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "only macOS runs lsof; its parser is tested everywhere"
    )
)]
const OUTPUT_CAP: u64 = 64 * 1024;

/// The real ports of this machine.
#[derive(Debug, Clone, Copy, Default)]
pub struct OsPorts;

impl OsPorts {
    /// Check the IPv4 loopback endpoint without retaining the socket or returning owner data.
    ///
    /// # Errors
    /// Returns the socket error when occupancy could not be established.
    pub async fn loopback_port_in_use(port: std::num::NonZeroU16) -> std::io::Result<bool> {
        let address = std::net::SocketAddr::from(([127, 0, 0, 1], port.get()));
        match bind_socket(address) {
            Ok(_) => Ok(false),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => Ok(true),
            // Windows also uses WSAEACCES for an exclusive listener. A reserved
            // port alone is insufficient evidence of a conflict with another service.
            Err(error) if cfg!(windows) && error.kind() == std::io::ErrorKind::PermissionDenied => {
                if Self.owner(address.ip(), port.get()).await.is_some() {
                    Ok(true)
                } else {
                    Err(error)
                }
            }
            Err(error) => Err(error),
        }
    }
}

impl LocalPorts for OsPorts {
    fn owner(&self, address: IpAddr, port: u16) -> BoxFuture<'_, Option<ProcessName>> {
        Box::pin(async move {
            let lookup = tokio::time::timeout(LOOKUP_LIMIT, os::owner(address, port)).await;
            lookup
                .ok()
                .flatten()
                .and_then(|name| ProcessName::new(&name))
        })
    }

    fn is_free(&self, address: BindAddress, port: u16) -> bool {
        let mut addresses = address.local_addresses().into_iter();
        let Some(first) = addresses.next() else {
            return false;
        };
        // Bound and dropped at once, as the listener itself binds: the
        // first address must work, the second only where IPv6 exists.
        if bind_socket(std::net::SocketAddr::new(first, port)).is_err() {
            return false;
        }
        addresses.all(
            |ip| match bind_socket(std::net::SocketAddr::new(ip, port)) {
                Ok(_) => true,
                Err(error) => no_ipv6(&error),
            },
        )
    }

    fn connect<'a>(&'a self, to: &'a Destination) -> BoxFuture<'a, Result<(), String>> {
        Box::pin(async move {
            tokio::net::TcpStream::connect((to.host.as_str(), to.port()))
                .await
                .map(drop)
                .map_err(|error| error.to_string())
        })
    }
}

#[cfg(target_os = "linux")]
mod os {
    use super::linux;

    pub(super) async fn owner(address: std::net::IpAddr, port: u16) -> Option<String> {
        tokio::task::spawn_blocking(move || {
            linux::owner_in(
                std::path::Path::new("/proc"),
                address,
                port,
                std::time::Instant::now() + super::LOOKUP_LIMIT,
            )
        })
        .await
        .ok()
        .flatten()
    }
}

#[cfg(target_os = "macos")]
mod os {
    pub(super) async fn owner(address: std::net::IpAddr, port: u16) -> Option<String> {
        super::lsof::owner(address, port).await
    }
}

#[cfg(windows)]
mod os {
    pub(super) async fn owner(address: std::net::IpAddr, port: u16) -> Option<String> {
        tokio::task::spawn_blocking(move || super::windows::owner(address, port))
            .await
            .ok()
            .flatten()
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod os {
    pub(super) async fn owner(_address: std::net::IpAddr, _port: u16) -> Option<String> {
        None
    }
}

/// Linux: the socket's inode from `/proc/net/tcp` and `/proc/net/tcp6`,
/// matched against `/proc/<pid>/fd` of the processes this user may read,
/// and the name from `/proc/<pid>/comm`. Cost: one pass over both tables
/// (T lines) and one over the readable descriptors (F), once per conflict,
/// O(T + F), cut off at the deadline.
#[cfg(target_os = "linux")]
mod linux {
    use super::definite;
    use std::collections::HashSet;
    use std::io::BufRead;
    use std::net::IpAddr;
    use std::path::Path;
    use std::time::Instant;

    /// `st` of a socket in the LISTEN state in `/proc/net/tcp`.
    const LISTEN: &str = "0A";

    /// The name of the process listening on `port`, reading the process
    /// table under `proc`. `None` when none is found before `deadline` or
    /// none is readable.
    pub(super) fn owner_in(
        proc: &Path,
        address: IpAddr,
        port: u16,
        deadline: Instant,
    ) -> Option<String> {
        let inodes = listening_inodes(proc, address, port, deadline);
        if inodes.is_empty() {
            return None;
        }
        let entries = std::fs::read_dir(proc).ok()?;
        // One deadline for the whole scan, checked every few descriptors.
        let mut seen = 0_u32;
        for entry in entries.flatten() {
            if Instant::now() >= deadline {
                return None;
            }
            let name = entry.file_name();
            let Some(pid) = name
                .to_str()
                .filter(|n| n.bytes().all(|b| b.is_ascii_digit()))
            else {
                continue;
            };
            // Another user's process: no permission, so no answer from it.
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            let mut holds = false;
            for fd in fds.flatten() {
                seen += 1;
                if seen.is_multiple_of(1024) && Instant::now() >= deadline {
                    return None;
                }
                holds = std::fs::read_link(fd.path())
                    .ok()
                    .and_then(|target| socket_inode(&target.to_string_lossy()))
                    .is_some_and(|inode| inodes.contains(&inode));
                if holds {
                    break;
                }
            }
            if holds {
                // A process that ended since, or a name that is not UTF-8,
                // is not a reason to stop looking.
                let Ok(comm) = std::fs::read(proc.join(pid).join("comm")) else {
                    continue;
                };
                return Some(String::from_utf8_lossy(&comm).trim_end().to_owned());
            }
        }
        None
    }

    /// The inodes of the sockets listening on `port`, IPv4 and IPv6.
    fn listening_inodes(
        proc: &Path,
        address: IpAddr,
        port: u16,
        deadline: Instant,
    ) -> HashSet<u64> {
        let mut inodes = HashSet::new();
        for table in ["net/tcp", "net/tcp6"] {
            let Ok(file) = std::fs::File::open(proc.join(table)) else {
                continue;
            };
            for (n, line) in std::io::BufReader::new(file).lines().enumerate() {
                let Ok(line) = line else { break };
                if n % 1024 == 0 && Instant::now() >= deadline {
                    break;
                }
                if let Some(inode) = listener_inode(&line, address, port) {
                    inodes.insert(inode);
                }
            }
        }
        inodes
    }

    /// The inode in one line of `/proc/net/tcp` when it is a listener on
    /// `port`. Fields: `sl local rem st tx:rx tr:tm retrnsmt uid timeout
    /// inode ...`, with the local address as `HEXIP:HEXPORT`.
    fn listener_inode(line: &str, wanted: IpAddr, port: u16) -> Option<u64> {
        let mut fields = line.split_whitespace();
        let local = fields.nth(1)?;
        let state = fields.nth(1)?;
        if state != LISTEN {
            return None;
        }
        let (hex_address, hex_port) = local.rsplit_once(':')?;
        if u16::from_str_radix(hex_port, 16).ok()? != port {
            return None;
        }
        // A listener on another address of the port is not the holder.
        if !definite(hex_ip(hex_address)?, wanted) {
            return None;
        }
        // After `st`: tx:rx, tr:tm, retrnsmt, uid, timeout, then inode.
        let inode: u64 = fields.nth(5)?.parse().ok()?;
        (inode != 0).then_some(inode)
    }

    /// An address as the kernel prints it: each 32-bit word of it in
    /// hexadecimal, in the machine's byte order. 8 digits are IPv4, 32 IPv6.
    fn hex_ip(hex: &str) -> Option<IpAddr> {
        let word = |at: usize| -> Option<[u8; 4]> {
            Some(
                u32::from_str_radix(hex.get(at..at + 8)?, 16)
                    .ok()?
                    .to_ne_bytes(),
            )
        };
        match hex.len() {
            8 => Some(IpAddr::from(word(0)?)),
            32 => {
                let mut bytes = [0_u8; 16];
                for n in 0..4 {
                    bytes[n * 4..n * 4 + 4].copy_from_slice(&word(n * 8)?);
                }
                Some(IpAddr::from(bytes))
            }
            _ => None,
        }
    }

    /// `socket:[123]` is inode 123.
    fn socket_inode(link: &str) -> Option<u64> {
        link.strip_prefix("socket:[")?
            .strip_suffix(']')?
            .parse()
            .ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn later() -> Instant {
            Instant::now() + std::time::Duration::from_secs(5)
        }

        #[test]
        fn a_line_names_its_inode_only_for_a_listener_on_the_port() {
            let listen = "   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 55501 1 0000000000000000 100 0 0 10 0";
            let lo: IpAddr = "127.0.0.1".parse().unwrap();
            assert_eq!(listener_inode(listen, lo, 8080), Some(55501));
            assert_eq!(listener_inode(listen, lo, 8081), None);
            // Another address of the same port is not this listener.
            let other: IpAddr = "127.0.0.2".parse().unwrap();
            assert_eq!(listener_inode(listen, other, 8080), None);
            let established = "   1: 0100007F:1F90 0100007F:D2C4 01 00000000:00000000 00:00000000 00000000  1000        0 55502 1 0000000000000000 20 4 30 10 -1";
            assert_eq!(listener_inode(established, lo, 8080), None);
            let v6 = "   2: 00000000000000000000000001000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 55503 1 0000000000000000 100 0 0 10 0";
            assert_eq!(
                listener_inode(v6, "::1".parse().unwrap(), 8080),
                Some(55503)
            );
            assert_eq!(
                listener_inode("  sl  local_address rem_address   st", lo, 8080),
                None
            );
            assert_eq!(listener_inode("", lo, 8080), None);
        }

        #[test]
        fn a_socket_link_names_its_inode() {
            assert_eq!(socket_inode("socket:[42]"), Some(42));
            assert_eq!(socket_inode("pipe:[42]"), None);
            assert_eq!(socket_inode("/dev/null"), None);
            assert_eq!(socket_inode("socket:[x]"), None);
        }

        /// A process table under a temporary folder: pid 100 holds the
        /// listener, pid 200 an established socket on the same port, pid
        /// 300 is not readable.
        #[cfg(unix)]
        #[test]
        fn the_owner_is_read_from_a_process_table() {
            use std::os::unix::fs::{PermissionsExt, symlink};
            let root = std::env::temp_dir().join(format!(
                "tauminus-proc-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(root.join("net")).unwrap();
            std::fs::write(
                root.join("net/tcp"),
                "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n   0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 7001 1 0 100 0 0 10 0\n   1: 0100007F:1F90 0100007F:D2C4 01 00000000:00000000 00:00000000 00000000  1000        0 7002 1 0 20 4 30 10 -1\n   2: 0200007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 7003 1 0 100 0 0 10 0\n   3: 00000000:2382 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 7004 1 0 100 0 0 10 0\n",
            )
            .unwrap();
            std::fs::write(
                root.join("net/tcp6"),
                "  sl  local_address\n   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 7005 1 0 100 0 0 10 0\n",
            )
            .unwrap();
            for (pid, inode, name) in [
                (100, 7001, "node\n"),
                (200, 7002, "curl\n"),
                (400, 7003, "other\n"),
                (500, 7004, "wild\n"),
                (10, 7005, "six\n"),
            ] {
                let fds = root.join(pid.to_string()).join("fd");
                std::fs::create_dir_all(&fds).unwrap();
                symlink(format!("socket:[{inode}]"), fds.join("3")).unwrap();
                std::fs::write(root.join(pid.to_string()).join("comm"), name).unwrap();
            }
            let hidden = root.join("300/fd");
            std::fs::create_dir_all(&hidden).unwrap();
            std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o000)).unwrap();
            std::fs::create_dir_all(root.join("self")).unwrap();
            // A holder whose `comm` is gone (the process ended) is passed
            // over, and the next one is found.
            let gone = root.join("050/fd");
            std::fs::create_dir_all(&gone).unwrap();
            symlink("socket:[7001]", gone.join("3")).unwrap();

            let ip = |text: &str| -> IpAddr { text.parse().unwrap() };
            assert_eq!(
                owner_in(&root, ip("127.0.0.1"), 8080, later()),
                Some("node".to_owned())
            );
            // Two listeners on one port, on different addresses: each
            // address finds its own holder.
            assert_eq!(
                owner_in(&root, ip("127.0.0.2"), 8080, later()),
                Some("other".to_owned())
            );
            // Only an ambiguous `::` listener matches an unrelated IPv4
            // address on the port: the owner is unknown, not that process.
            assert_eq!(owner_in(&root, ip("10.0.0.1"), 8080, later()), None);
            // A definite IPv4 holder wins over the `::` listener.
            assert_eq!(
                owner_in(&root, ip("127.0.0.1"), 8080, later()).as_deref(),
                Some("node")
            );
            // The `::` listener is named for an IPv6 want.
            assert_eq!(
                owner_in(&root, ip("::1"), 8080, later()),
                Some("six".to_owned())
            );
            // A wildcard listener holds every address of its family.
            assert_eq!(
                owner_in(&root, ip("10.0.0.1"), 9090, later()),
                Some("wild".to_owned())
            );
            assert_eq!(owner_in(&root, ip("::1"), 9090, later()), None);
            // A wanted wildcard is blocked by any listener of its family.
            assert!(owner_in(&root, ip("0.0.0.0"), 8080, later()).is_some());
            // A name that is not UTF-8 is read lossily, not dropped.
            std::fs::write(root.join("100/comm"), b"no\xffde\n").unwrap();
            assert_eq!(
                owner_in(&root, ip("127.0.0.1"), 8080, later()),
                Some("no\u{fffd}de".to_owned())
            );
            // Nothing listens on this port.
            assert_eq!(owner_in(&root, ip("127.0.0.1"), 9191, later()), None);
            // A deadline already past finds nothing, and does not hang.
            assert_eq!(owner_in(&root, ip("127.0.0.1"), 8080, Instant::now()), None);

            std::fs::set_permissions(&hidden, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _ = std::fs::remove_dir_all(&root);
        }

        /// The real `/proc`, against a listener this test opens: the owner
        /// is this process.
        #[test]
        fn the_real_proc_names_this_process_for_a_listener_it_opened() {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let port = listener.local_addr().unwrap().port();
            let found = owner_in(
                Path::new("/proc"),
                "127.0.0.1".parse().unwrap(),
                port,
                later(),
            );
            let own = std::fs::read_to_string("/proc/self/comm").unwrap();
            assert_eq!(found.as_deref(), Some(own.trim_end()));
            // A port nobody holds has no owner.
            drop(listener);
            assert_eq!(
                owner_in(
                    Path::new("/proc"),
                    "127.0.0.1".parse().unwrap(),
                    port,
                    later()
                ),
                None
            );
        }

        /// With only a `::` listener on the port, an IPv4 bind that failed
        /// has no definite holder: the owner is unknown.
        #[cfg(unix)]
        #[test]
        fn only_an_ipv6_wildcard_listener_leaves_an_ipv4_owner_unknown() {
            use std::os::unix::fs::symlink;
            let root = std::env::temp_dir().join(format!(
                "tauminus-proc6-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(root.join("net")).unwrap();
            std::fs::write(root.join("net/tcp"), "  sl  local_address\n").unwrap();
            std::fs::write(
                root.join("net/tcp6"),
                "  sl  local_address\n   0: 00000000000000000000000000000000:1F90 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 8001 1 0 100 0 0 10 0\n",
            )
            .unwrap();
            std::fs::create_dir_all(root.join("20/fd")).unwrap();
            symlink("socket:[8001]", root.join("20/fd/3")).unwrap();
            std::fs::write(root.join("20/comm"), "six\n").unwrap();
            let ip = |text: &str| -> IpAddr { text.parse().unwrap() };
            assert_eq!(owner_in(&root, ip("127.0.0.1"), 8080, later()), None);
            assert_eq!(
                owner_in(&root, ip("::1"), 8080, later()),
                Some("six".to_owned())
            );
            let _ = std::fs::remove_dir_all(&root);
        }

        #[test]
        fn an_ipv6_listener_is_found_too() {
            let Ok(listener) = std::net::TcpListener::bind("[::1]:0") else {
                return; // a machine without IPv6
            };
            let port = listener.local_addr().unwrap().port();
            let own = std::fs::read_to_string("/proc/self/comm").unwrap();
            assert_eq!(
                owner_in(Path::new("/proc"), "::1".parse().unwrap(), port, later()).as_deref(),
                Some(own.trim_end())
            );
        }
    }
}

/// macOS: `/usr/sbin/lsof -nP -iTCP:<port> -sTCP:LISTEN -Fpcfnt`, run by
/// argument vector with no shell and an empty environment (`LC_ALL=C`), the port formatted from a `u16`. Output is read
/// to [`OUTPUT_CAP`] and the child is killed when the lookup is dropped.
#[cfg_attr(
    not(target_os = "macos"),
    allow(
        dead_code,
        reason = "only macOS runs lsof; its parser is tested everywhere"
    )
)]
mod lsof {
    #[cfg(target_os = "macos")]
    pub(super) async fn owner(address: std::net::IpAddr, port: u16) -> Option<String> {
        use std::process::Stdio;
        use tokio::io::AsyncReadExt as _;
        // The system's own lsof, in a clean environment: no PATH search, and
        // the output in the C locale.
        let mut child = tokio::process::Command::new("/usr/sbin/lsof")
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-Fpcfnt"])
            .env_clear()
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .ok()?;
        let mut out = Vec::new();
        child
            .stdout
            .take()?
            .take(super::OUTPUT_CAP)
            .read_to_end(&mut out)
            .await
            .ok()?;
        let _ = child.kill().await;
        parse(&String::from_utf8_lossy(&out), address)
    }

    /// The command of the first process in `-Fpcfnt` output whose listener
    /// definitely holds `wanted`: `p<pid>`, `c<command>`, then for each
    /// socket `f<fd>`, `t<IPv4|IPv6>` and `n<name>`, as `127.0.0.1:8080`,
    /// `*:8080` or `[::1]:8080`. A `*` is the wildcard of the socket's own
    /// type. A `::` socket against an IPv4 want is ambiguous (it may be
    /// IPv6-only), so no process is named for it.
    pub(super) fn parse(output: &str, wanted: std::net::IpAddr) -> Option<String> {
        let mut command: Option<&str> = None;
        let mut family_six = None;
        let mut name: Option<&str> = None;
        let mut found = None;
        // A socket is complete when the next `f` or `p` line, or the end,
        // arrives.
        let mut finish = |command: Option<&str>, six: Option<bool>, name: Option<&str>| {
            if found.is_none()
                && let (Some(command), Some(name)) = (command, name)
                && let Some((host, _)) = name.rsplit_once(':')
                && let Some(listener) = listener_ip(host, six)
                && super::definite(listener, wanted)
            {
                found = Some(command.to_owned());
            }
        };
        for line in output.lines() {
            if line.starts_with('p') {
                finish(command, family_six, name);
                (command, family_six, name) = (None, None, None);
            } else if line.starts_with('f') {
                finish(command, family_six, name);
                (family_six, name) = (None, None);
            } else if let Some(c) = line.strip_prefix('c') {
                command = Some(c);
            } else if let Some(t) = line.strip_prefix('t') {
                family_six = Some(t == "IPv6");
            } else if let Some(n) = line.strip_prefix('n') {
                name = Some(n);
            }
        }
        finish(command, family_six, name);
        found
    }

    /// The address a name's host part stands for. `*` is the wildcard of
    /// the socket's type, and an unknown type gives no address.
    fn listener_ip(host: &str, six: Option<bool>) -> Option<std::net::IpAddr> {
        if host == "*" {
            return Some(if six? {
                std::net::IpAddr::V6(std::net::Ipv6Addr::UNSPECIFIED)
            } else {
                std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED)
            });
        }
        host.trim_matches(['[', ']']).parse().ok()
    }

    #[cfg(test)]
    mod tests {
        use super::parse;

        fn ip(text: &str) -> std::net::IpAddr {
            text.parse().unwrap()
        }

        #[test]
        fn the_process_holding_the_wanted_address_is_taken() {
            let out = "p4242\ncnode\nf5\ntIPv4\nn127.0.0.1:8080\np99\ncother\nf6\ntIPv4\nn127.0.0.2:8080\n";
            assert_eq!(parse(out, ip("127.0.0.1")).as_deref(), Some("node"));
            assert_eq!(parse(out, ip("127.0.0.2")).as_deref(), Some("other"));
            assert_eq!(parse(out, ip("10.0.0.1")), None);
            // An IPv4 wildcard holds every IPv4 address.
            let wild = "p7\ncwild\nf3\ntIPv4\nn*:8080\n";
            assert_eq!(parse(wild, ip("10.0.0.1")).as_deref(), Some("wild"));
            assert_eq!(parse(wild, ip("::1")), None);
            let v6 = "p8\ncsix\nf3\ntIPv6\nn[::1]:8080\n";
            assert_eq!(parse(v6, ip("::1")).as_deref(), Some("six"));
            assert_eq!(parse(v6, ip("127.0.0.1")), None);
            assert_eq!(parse("p1\n", ip("127.0.0.1")), None);
            assert_eq!(parse("", ip("127.0.0.1")), None);
            // A name line with no process before it is no process.
            assert_eq!(
                parse("f1\ntIPv4\nn127.0.0.1:80\np7\ncreal\n", ip("127.0.0.1")),
                None
            );
        }

        #[test]
        fn an_ipv6_wildcard_is_ambiguous_for_an_ipv4_bind() {
            let six = "p8\ncsix\nf3\ntIPv6\nn*:8080\n";
            // It may be IPv6-only, so it is not named for an IPv4 want.
            assert_eq!(parse(six, ip("127.0.0.1")), None);
            assert_eq!(parse(six, ip("::1")).as_deref(), Some("six"));
            // A definite holder is taken whatever comes first.
            let both = format!("{six}p9\ncfour\nf4\ntIPv4\nn127.0.0.1:8080\n");
            assert_eq!(parse(&both, ip("127.0.0.1")).as_deref(), Some("four"));
        }
    }
}

/// Windows: `GetExtendedTcpTable` with the listener owner-pid class, IPv4
/// then IPv6, and the image name by `QueryFullProcessImageNameW`. The
/// table is read once per conflict, O(L) for L listeners.
#[cfg(windows)]
#[expect(unsafe_code, reason = "the IP Helper API is a C interface")]
mod windows {
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6ROW_OWNER_PID, MIB_TCP6TABLE_OWNER_PID, MIB_TCPROW_OWNER_PID,
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    /// The table, in 8-byte units so the rows are aligned: the call is made
    /// twice, the first to learn the size in bytes.
    fn table(family: u32) -> Option<Vec<u64>> {
        let mut size = 0_u32;
        // SAFETY: a null table with a size of 0 asks only for the size.
        let first = unsafe {
            GetExtendedTcpTable(
                std::ptr::null_mut(),
                &raw mut size,
                0,
                family,
                TCP_TABLE_OWNER_PID_LISTENER,
                0,
            )
        };
        if (first != ERROR_INSUFFICIENT_BUFFER && first != NO_ERROR) || size == 0 {
            return None;
        }
        // The size may grow between the calls; try a few times.
        for _ in 0..3 {
            let mut bytes = vec![0_u64; usize::try_from(size).ok()?.div_ceil(8)];
            // SAFETY: `bytes` holds at least `size` bytes, as the call is told.
            let status = unsafe {
                GetExtendedTcpTable(
                    bytes.as_mut_ptr().cast(),
                    &raw mut size,
                    0,
                    family,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            if status == NO_ERROR {
                return Some(bytes);
            }
            if size == 0 {
                return None;
            }
            if status != ERROR_INSUFFICIENT_BUFFER {
                return None;
            }
        }
        None
    }

    /// A port is stored in network byte order in the low 16 bits.
    fn port_of(raw: u32) -> u16 {
        u16::from_be((raw & 0xffff) as u16)
    }

    /// The rows of a table the call filled: `header` bytes, then `entries`
    /// rows of `T`, checked against what the buffer holds.
    ///
    /// # Safety
    /// `bytes` holds a table of rows of type `T` after a header of `header`
    /// bytes whose first `u32` is the row count.
    unsafe fn rows<T>(bytes: &[u64], header: usize) -> Option<&[T]> {
        let length = bytes.len() * 8;
        if length < header {
            return None;
        }
        let base = bytes.as_ptr().cast::<u8>();
        // SAFETY: at least `header` >= 4 bytes are there, aligned to 8.
        let entries = unsafe { bytes.as_ptr().cast::<u32>().read() } as usize;
        let needed = entries.checked_mul(size_of::<T>())?.checked_add(header)?;
        if needed > length {
            return None;
        }
        // SAFETY: `header..needed` lies inside the buffer, which is 8-byte
        // aligned, and rows are laid out from `header` on.
        Some(unsafe { std::slice::from_raw_parts(base.add(header).cast::<T>(), entries) })
    }

    /// The 4 bytes of an IPv4 address as the table stores them: the
    /// network-order bytes of the `u32`.
    fn v4(raw: u32) -> std::net::IpAddr {
        std::net::IpAddr::from(raw.to_ne_bytes())
    }

    fn pid_of(wanted: std::net::IpAddr, port: u16) -> Option<u32> {
        use super::definite;
        // The header is the row count, padded to the rows' alignment.
        let header = std::mem::offset_of!(MIB_TCPTABLE_OWNER_PID, table);
        if let Some(bytes) = table(u32::from(AF_INET))
            // SAFETY: the call filled an IPv4 listener table in `bytes`.
            && let Some(rows) = unsafe { rows::<MIB_TCPROW_OWNER_PID>(&bytes, header) }
            && let Some(row) = rows
                .iter()
                .find(|r| port_of(r.dwLocalPort) == port && definite(v4(r.dwLocalAddr), wanted))
        {
            return Some(row.dwOwningPid);
        }
        let header = std::mem::offset_of!(MIB_TCP6TABLE_OWNER_PID, table);
        let bytes = table(u32::from(AF_INET6))?;
        // SAFETY: the call filled an IPv6 listener table in `bytes`.
        let rows = unsafe { rows::<MIB_TCP6ROW_OWNER_PID>(&bytes, header) }?;
        rows.iter()
            .find(|r| {
                port_of(r.dwLocalPort) == port
                    && definite(std::net::IpAddr::from(r.ucLocalAddr), wanted)
            })
            .map(|r| r.dwOwningPid)
    }

    /// The image file name of the process listening on `address` and `port`.
    pub(super) fn owner(address: std::net::IpAddr, port: u16) -> Option<String> {
        let pid = pid_of(address, port)?;
        // SAFETY: a plain call with a pid; the handle is closed below.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            // A process of another user, or one that ended.
            return None;
        }
        let mut buffer = vec![0_u16; 1024];
        let mut length = u32::try_from(buffer.len()).ok()?;
        // SAFETY: `buffer` holds `length` UTF-16 units, and the call sets
        // `length` to the number it wrote.
        let ok =
            unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &raw mut length) };
        // SAFETY: the handle came from OpenProcess and is closed once.
        unsafe { CloseHandle(handle) };
        if ok == 0 {
            return None;
        }
        let path = String::from_utf16_lossy(&buffer[..usize::try_from(length).ok()?]);
        path.rsplit(['\\', '/']).next().map(str::to_owned)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_port_is_free_until_something_listens_on_it() {
        let ports = OsPorts;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(!ports.is_free(BindAddress::Loopback, port));
        drop(listener);
        assert!(ports.is_free(BindAddress::Loopback, port));
    }

    #[tokio::test]
    async fn the_owner_of_a_real_listener_is_this_process() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let owner = OsPorts.owner("127.0.0.1".parse().unwrap(), port).await;
        if cfg!(target_os = "linux") {
            let own = std::fs::read_to_string("/proc/self/comm").unwrap();
            assert_eq!(
                owner.map(|n| n.as_str().to_owned()),
                Some(own.trim_end().to_owned())
            );
        }
        drop(listener);
    }

    #[tokio::test]
    async fn a_connect_reaches_a_listener_and_reports_a_refusal() {
        let host = tauminus_domain::HostName::parse("127.0.0.1").unwrap();
        // On a busy machine another process may take the port a moment after
        // it is released, so a refusal is looked for on a few ports.
        let mut refused = false;
        for _ in 0..20 {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let to = Destination::new(host.clone(), port).unwrap();
            assert_eq!(OsPorts.connect(&to).await, Ok(()));
            drop(listener);
            if OsPorts.connect(&to).await.is_err() {
                refused = true;
                break;
            }
        }
        assert!(refused, "no closed port refused a connect");
    }
}
