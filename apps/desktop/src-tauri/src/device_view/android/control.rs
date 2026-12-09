// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use prost::Message as _;
use prost::bytes::{Buf as _, Bytes};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use tauri::http::header::{AUTHORIZATION, CONTENT_TYPE};
use tokio::net::TcpStream;

pub(super) const STATUS: &str = "/android.emulation.control.EmulatorController/getStatus";
pub(super) const SCREEN: &str = "/android.emulation.control.EmulatorController/getScreenshot";

// emulator_controller.proto: PNG is ImageFormat's default (enum value zero).
// The screenshot is Image.image, field 4. Prost skips the metadata fields.
#[derive(prost::Message)]
pub(super) struct Image {
    #[prost(bytes = "bytes", tag = "4")]
    pub(super) image: Bytes,
}

pub(super) async fn query(instance: &Instance, capture: bool) -> Result<Vec<u8>, CommandError> {
    tokio::time::timeout(TOOL_TIMEOUT, async {
        let stream = verified_stream(&instance.ad).await?;
        let address = stream.peer_addr().map_err(|_| missing())?;
        if let Some(cert) = &instance.ad.server_cert {
            let secured = tls::connect(stream, instance.ad.pid, cert).await?;
            rpc(instance, capture, "https", address, secured).await
        } else {
            rpc(instance, capture, "http", address, stream).await
        }
    })
    .await
    .map_err(|_| CommandError::new(ErrorCode::TimedOut, "The local emulator tool timed out."))?
}

async fn rpc(
    instance: &Instance,
    capture: bool,
    scheme: &str,
    address: SocketAddr,
    stream: impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
) -> Result<Vec<u8>, CommandError> {
    let (mut client, connection) = h2::client::handshake(stream)
        .await
        .map_err(|_| unavailable())?;
    // Dropping the request (including timeout) also cancels its driver.
    let mut drivers = tokio::task::JoinSet::new();
    drivers.spawn(connection);
    let method = if capture { SCREEN } else { STATUS };
    let credential = auth::credential(&instance.ad.auth, method).await?;
    let mut request = tauri::http::Request::post(format!("{scheme}://{address}{method}"))
        .header(CONTENT_TYPE, "application/grpc")
        .header("te", "trailers");
    if let Some(credential) = &credential {
        request = request.header(AUTHORIZATION, credential.header.clone());
    }
    // Both unary requests are a single empty protobuf message, uncompressed.
    let request = request.body(()).map_err(|_| unavailable())?;
    let (response, mut send) = client
        .send_request(request, false)
        .map_err(|_| unavailable())?;
    send.send_data(Bytes::from_static(&[0; 5]), true)
        .map_err(|_| unavailable())?;
    let response = response.await.map_err(|_| unavailable())?;
    if response.status() != tauri::http::StatusCode::OK
        || !response.headers().get(CONTENT_TYPE).is_some_and(|v| {
            matches!(
                v.as_bytes(),
                b"application/grpc" | b"application/grpc+proto"
            )
        })
    {
        return Err(unavailable());
    }
    let (headers, mut body) = response.into_parts();
    let limit = if capture {
        PNG_LIMIT + 64 * 1024
    } else {
        LIST_LIMIT
    };
    let mut wire = Vec::new();
    while let Some(chunk) = body.data().await {
        let chunk = chunk.map_err(|_| unavailable())?;
        if chunk.len() > limit.saturating_sub(wire.len()) {
            return Err(CommandError::new(
                ErrorCode::LimitReached,
                "Emulator output exceeded the size limit.",
            ));
        }
        wire.extend_from_slice(&chunk);
        body.flow_control()
            .release_capacity(chunk.len())
            .map_err(|_| unavailable())?;
    }
    let trailers = body.trailers().await.map_err(|_| unavailable())?;
    let status = trailers
        .as_ref()
        .and_then(|h| h.get("grpc-status"))
        .or_else(|| headers.headers.get("grpc-status"));
    if status.is_none_or(|s| s != "0") || wire.len() < 5 || wire[0] != 0 {
        return Err(unavailable());
    }
    let mut message = Bytes::from(wire);
    message.advance(1);
    if message.get_u32() as usize != message.len() {
        return Err(unavailable());
    }
    if !capture {
        return Ok(Vec::new());
    }
    let image = Image::decode(message).map_err(|_| unavailable())?.image;
    if image.len() > PNG_LIMIT {
        return Err(unavailable());
    }
    Ok(image.to_vec())
}

async fn verified_stream(ad: &Advertisement) -> Result<TcpStream, CommandError> {
    for ip in [
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::LOCALHOST),
    ] {
        let server = SocketAddr::new(ip, ad.grpc_port);
        let Ok(stream) = TcpStream::connect(server).await else {
            continue;
        };
        let client = stream.local_addr().map_err(|_| missing())?;
        // Linux may report inode 0 until the emulator accepts. Authorize this
        // already connected socket before writing even the HTTP/2 preface.
        for _ in 0..4 {
            if owner(ad.pid, server, client).await {
                if let auth::Mode::Open { birth } = ad.auth
                    && !lifetime::read(ad.pid)
                        .await
                        .is_some_and(|p| p.birth == birth)
                {
                    return Err(missing());
                }
                return Ok(stream);
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
    Err(missing())
}

#[cfg(target_os = "linux")]
async fn owner(pid: u32, server: SocketAddr, client: SocketAddr) -> bool {
    use std::fmt::Write as _;
    fn endpoint(a: SocketAddr) -> String {
        let mut s = String::new();
        match a.ip() {
            IpAddr::V4(ip) => write!(s, "{:08X}", u32::from_ne_bytes(ip.octets())).unwrap(),
            IpAddr::V6(ip) => {
                for word in ip.octets().chunks_exact(4) {
                    write!(
                        s,
                        "{:08X}",
                        u32::from_ne_bytes(word.try_into().expect("IPv6 word"))
                    )
                    .unwrap();
                }
            }
        }
        write!(s, ":{:04X}", a.port()).unwrap();
        s
    }
    let file = if server.is_ipv4() {
        "/proc/net/tcp"
    } else {
        "/proc/net/tcp6"
    };
    let Ok(rows) = tokio::fs::read_to_string(file).await else {
        return false;
    };
    let (local, remote) = (endpoint(server), endpoint(client));
    let Some(inode) = rows.lines().find_map(|row| {
        let mut f = row.split_ascii_whitespace().skip(1);
        if f.next()? != local || f.next()? != remote || f.next()? != "01" {
            return None;
        }
        f.nth(5)
    }) else {
        return false;
    };
    if inode == "0" {
        return false;
    }
    let wanted = PathBuf::from(format!("socket:[{inode}]"));
    let Ok(mut fds) = tokio::fs::read_dir(format!("/proc/{pid}/fd")).await else {
        return false;
    };
    while let Ok(Some(fd)) = fds.next_entry().await {
        if tokio::fs::read_link(fd.path())
            .await
            .is_ok_and(|p| p == wanted)
        {
            return true;
        }
    }
    false
}

#[cfg(windows)]
async fn owner(pid: u32, server: SocketAddr, client: SocketAddr) -> bool {
    let Some(root) = std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    else {
        return false;
    };
    let mut cmd = command(ANDROID, &root.join("System32/netstat.exe"));
    cmd.args(["-ano", "-p", if server.is_ipv4() { "tcp" } else { "tcpv6" }]);
    let (local, remote) = (server.to_string(), client.to_string());
    output(cmd, LIST_LIMIT, TOOL_TIMEOUT).await.is_ok_and(|b| {
        String::from_utf8_lossy(&b).lines().any(|line| {
            let mut f = line.split_ascii_whitespace();
            f.next() == Some("TCP")
                && f.next() == Some(local.as_str())
                && f.next() == Some(remote.as_str())
                && f.nth(1).and_then(|n| n.parse().ok()) == Some(pid)
        })
    })
}

#[cfg(target_os = "macos")]
async fn owner(pid: u32, server: SocketAddr, client: SocketAddr) -> bool {
    let mut cmd = command(ANDROID, Path::new("/usr/sbin/lsof"));
    cmd.args([
        "-nP",
        "-a",
        "-p",
        &pid.to_string(),
        if server.is_ipv4() { "-i4TCP" } else { "-i6TCP" },
        "-Fn",
    ]);
    let pair = format!("n{server}->{client}");
    output(cmd, LIST_LIMIT, TOOL_TIMEOUT)
        .await
        .is_ok_and(|b| String::from_utf8_lossy(&b).lines().any(|s| s == pair))
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
async fn owner(_: u32, _: SocketAddr, _: SocketAddr) -> bool {
    false
}

#[cfg(test)]
pub(super) async fn owns_socket(pid: u32, local: SocketAddr, remote: SocketAddr) -> bool {
    owner(pid, local, remote).await
}
