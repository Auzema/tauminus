// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{fs, ipc::CommandError, projects::ProjectsState};
use serde::Serialize;
use specta::Type;
use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use tauminus_app::ports::HostExec;
use tauminus_domain::{HostRef, OsFamily};
use tauri::State;

#[derive(Serialize, Type)]
pub(crate) struct ListeningService {
    pub(crate) address: String,
    pub(crate) port: u16,
    pub(crate) process: Option<String>,
}

fn listeners(output: &[u8]) -> Vec<ListeningService> {
    let mut rows = BTreeMap::new();
    let mut process = None;
    let mut wildcard = "*";
    for line in String::from_utf8_lossy(output).lines() {
        if line.starts_with('p') {
            process = None;
            wildcard = "*";
        } else if let Some(name) = line.strip_prefix('c') {
            process = Some(
                name.chars()
                    .filter(|c| !c.is_control())
                    .take(128)
                    .collect::<String>(),
            )
            .filter(|name| !name.is_empty());
        } else if let Some(kind) = line.strip_prefix('t') {
            wildcard = if kind == "IPv6" { "::" } else { "0.0.0.0" };
        } else if let Some(endpoint) = line.strip_prefix('n') {
            let Some((address, port)) = endpoint.rsplit_once(':') else {
                continue;
            };
            let Ok(port) = port.parse::<u16>() else {
                continue;
            };
            if port == 0 {
                continue;
            }
            let address = if address == "*" {
                wildcard.to_owned()
            } else if let Ok(socket) = endpoint.parse::<SocketAddr>() {
                match socket {
                    SocketAddr::V6(v6) if v6.scope_id() != 0 => {
                        format!("{}%{}", v6.ip(), v6.scope_id())
                    }
                    _ => socket.ip().to_string(),
                }
            } else if address.contains('%') {
                let raw = address
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .unwrap_or(address);
                let Ok(host) = tauminus_domain::ForwardHost::parse(raw) else {
                    continue;
                };
                host.to_string()
            } else if let Ok(ip) = address.parse::<IpAddr>() {
                ip.to_string()
            } else {
                continue;
            };
            let row = rows
                .entry((port, address.clone()))
                .or_insert_with(|| ListeningService {
                    address,
                    port,
                    process: None,
                });
            if row.process.is_none() {
                row.process.clone_from(&process);
            }
        }
    }
    rows.into_values().collect()
}

/// Lists TCP listeners owned by the current account after the user requests a scan.
#[tauri::command]
#[specta::specta]
pub(crate) async fn inspector_scan_ports(
    project_id: String,
    projects: State<'_, ProjectsState>,
    access: State<'_, crate::projects::ProjectLogins>,
) -> Result<Vec<ListeningService>, CommandError> {
    let scope = fs::resolve_scope(&projects, &project_id)?;
    let host = &scope.host;
    let local;
    let remote;
    let (exec, family): (&dyn HostExec, OsFamily) = match host {
        HostRef::Local => {
            local = tauminus_pty::LocalHost::new();
            (&local, scope.root.family())
        }
        HostRef::Saved(_) => {
            remote = access
                .0
                .as_ref()
                .ok_or_else(|| super::unavailable("SSH is unavailable"))?
                .install_lease(host)
                .await
                .map_err(|err| super::unavailable(err.reason.message()))?;
            (&remote, remote.family)
        }
    };
    let request = tauminus_app::listeners::request(host, family);
    let result = exec.run(host, request).await.map_err(super::unavailable)?;
    if result.truncated || result.stopped_at_cap {
        return Err(super::unavailable("The listener list exceeded 1 MiB"));
    }
    if result.code != Some(0) || !result.stderr.is_empty() {
        let reason = String::from_utf8_lossy(&result.stderr);
        return Err(super::unavailable(if reason.trim().is_empty() {
            "Could not read listening ports"
        } else {
            reason.trim()
        }));
    }
    if fs::resolve_scope(&projects, &project_id)? != scope {
        return Err(super::unavailable(
            "The selected project changed during the scan",
        ));
    }
    Ok(listeners(&result.stdout))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lsof_fields_keep_ipv6_family_and_report_processes_only_when_available() {
        let rows = listeners(b"p9\ncserver\nu501\ntIPv6\nn*:3030\ntIPv4\nn*:3030\np10\nn[::1]:3000\np11\nninvalid:80\nn127.0.0.1:0\np12\ncworker\nn[::1]:3000\n");
        assert_eq!(rows.len(), 3);
        assert_eq!(
            (&*rows[0].address, rows[0].port, rows[0].process.as_deref()),
            ("::1", 3000, Some("worker"))
        );
        assert_eq!((&*rows[1].address, rows[1].port), ("0.0.0.0", 3030));
        assert_eq!((&*rows[2].address, rows[2].port), ("::", 3030));
    }

    async fn scan_local() -> Vec<ListeningService> {
        let family = if cfg!(windows) {
            OsFamily::Windows
        } else {
            OsFamily::Posix
        };
        let request = tauminus_app::listeners::request(&HostRef::Local, family);
        assert!(request.live_only);
        assert_eq!(request.max_output, 1024 * 1024);
        let output = tauminus_pty::LocalHost::new()
            .run(&HostRef::Local, request)
            .await
            .unwrap();
        assert_eq!(
            output.code,
            Some(0),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!output.truncated && output.stderr.is_empty());
        listeners(&output.stdout)
    }

    #[tokio::test]
    async fn local_scan_finds_the_current_users_listening_socket() {
        let socket = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = socket.local_addr().unwrap().port();
        let rows = scan_local().await;
        let own = rows
            .iter()
            .find(|row| row.address == "127.0.0.1" && row.port == port)
            .unwrap();
        #[cfg(target_os = "linux")]
        {
            let name = std::fs::read_to_string("/proc/self/comm").unwrap();
            assert_eq!(own.process.as_deref(), Some(name.trim()));
        }
        #[cfg(not(target_os = "linux"))]
        assert_eq!(own.port, port);
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_scan_keeps_the_interface_of_a_link_local_socket() {
        use std::net::{Ipv6Addr, SocketAddrV6, TcpListener};
        let interfaces = std::fs::read_to_string("/proc/net/if_inet6").unwrap_or_default();
        let Some((ip, index, name)) = interfaces.lines().find_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let ip = Ipv6Addr::from(u128::from_str_radix(fields.next()?, 16).ok()?);
            let index = u32::from_str_radix(fields.next()?, 16).ok()?;
            let name = fields.last()?;
            ip.is_unicast_link_local().then_some((ip, index, name))
        }) else {
            return;
        };
        let socket = TcpListener::bind(SocketAddrV6::new(ip, 0, 0, index)).unwrap();
        let port = socket.local_addr().unwrap().port();
        let expected = if name.bytes().all(|byte| byte.is_ascii_digit())
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
        {
            ip.to_string()
        } else {
            format!("{ip}%{name}")
        };
        assert!(
            scan_local()
                .await
                .iter()
                .any(|row| row.port == port && row.address == expected)
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    #[ignore = "requires permission to start a fixture as UID 65534 and Python 3"]
    async fn scan_excludes_another_accounts_listener() {
        use std::io::{BufRead as _, BufReader};
        use std::os::unix::process::CommandExt as _;
        use std::process::{Command, Stdio};

        let own = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let mut child = Command::new("python3")
            .args(["-c", "import socket,sys; s=socket.socket(); s.bind(('127.0.0.1',0)); s.listen(); print(s.getsockname()[1],flush=True); sys.stdin.read()"])
            .uid(65534)
            .gid(65534)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let other: u16 = line.trim().parse().unwrap();
        let rows = scan_local().await;
        drop(child.stdin.take());
        assert!(child.wait().unwrap().success());
        let port = own.local_addr().unwrap().port();
        let name = std::fs::read_to_string("/proc/self/comm").unwrap();
        assert!(
            rows.iter()
                .any(|row| row.port == port && row.process.as_deref() == Some(name.trim()))
        );
        assert!(rows.iter().all(|row| row.port != other));
    }
}
