// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! ADB supplies online candidates. Each capture comes from the selected
//! emulator process's own loopback control socket and launch registration.

use super::*;
use std::collections::{HashMap, HashSet};

mod auth;
mod control;
mod lifetime;
#[cfg(target_os = "linux")]
mod registration_history;
mod tls;

const ANDROID: LocalDeviceViewPlatform = LocalDeviceViewPlatform::Android;
const AD_LIMIT: u64 = 64 * 1024;

pub(super) fn discovery_dirs() -> Vec<PathBuf> {
    discovery_dirs_with(|key| std::env::var_os(key).map(PathBuf::from))
}

fn discovery_dirs_with(lookup: impl Fn(&str) -> Option<PathBuf>) -> Vec<PathBuf> {
    let var = |key: &str| lookup(key).filter(|p| p.is_absolute());
    #[cfg(windows)]
    let roots = [var("LOCALAPPDATA").map(|p| p.join("Temp"))];
    #[cfg(target_os = "macos")]
    let roots = [var("HOME").map(|p| p.join("Library/Caches/TemporaryItems"))];
    #[cfg(target_os = "linux")]
    let roots = [
        var("ANDROID_EMULATOR_DISCOVERY_DIR"),
        var("XDG_RUNTIME_DIR"),
    ];
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    let roots: [Option<PathBuf>; 0] = [];

    let mut dirs = Vec::new();
    for root in roots.into_iter().flatten() {
        let dir = root.join("avd/running");
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    if !dirs.is_empty() {
        return dirs;
    }
    #[cfg(target_os = "linux")]
    let runtime = {
        use std::os::unix::fs::MetadataExt as _;
        std::fs::metadata("/proc/self")
            .ok()
            .map(|m| PathBuf::from(format!("/run/user/{}", m.uid())))
            .filter(|p| p.is_dir())
    };
    #[cfg(not(target_os = "linux"))]
    let runtime: Option<PathBuf> = None;
    let fallback = runtime
        .or_else(|| var("ANDROID_EMULATOR_HOME"))
        .or_else(|| {
            var("ANDROID_PREFS_ROOT")
                .or_else(|| var("ANDROID_SDK_HOME"))
                .map(|p| {
                    let subdir = p.join(".android");
                    if subdir.is_dir() { subdir } else { p }
                })
        })
        .or_else(|| var("HOME").map(|p| p.join(".android")));
    fallback
        .into_iter()
        .map(|root| root.join("avd/running"))
        .collect()
}

struct Advertisement {
    port: u16,
    pid: u32,
    launch: String,
    grpc_port: u16,
    server_cert: Option<PathBuf>,
    auth: auth::Mode,
}

struct Instance {
    transport: u64,
    ad: Advertisement,
}

impl Instance {
    fn id(&self) -> String {
        format!(
            "{}.{}.{}.{}",
            self.ad.port, self.transport, self.ad.pid, self.ad.launch
        )
    }
}

fn candidates(bytes: &[u8]) -> Result<Vec<(u16, u64)>, CommandError> {
    let mut rows = std::str::from_utf8(bytes)
        .map_err(|_| unavailable())?
        .lines();
    if rows.next() != Some("List of devices attached") {
        return Err(unavailable());
    }
    let mut seen_ports = HashSet::new();
    let mut seen_ids = HashSet::new();
    let mut duplicate_ports = HashSet::new();
    let mut duplicate_ids = HashSet::new();
    let mut online = Vec::new();
    for row in rows {
        let mut fields = row.split_ascii_whitespace();
        let serial = fields.next().unwrap_or("");
        let state = fields.next();
        let port = serial
            .strip_prefix("emulator-")
            .and_then(|p| p.parse::<u16>().ok());
        if let Some(port) = port
            && !seen_ports.insert(port)
        {
            duplicate_ports.insert(port);
        }
        let mut usb = false;
        let mut ids = Vec::new();
        for field in fields {
            usb |= field.starts_with("usb:");
            if let Some(id) = field.strip_prefix("transport_id:") {
                let id = id.parse::<u64>().unwrap_or(0);
                if !seen_ids.insert(id) {
                    duplicate_ids.insert(id);
                }
                ids.push(id);
            }
        }
        if let (Some(port), [id]) = (port, ids.as_slice())
            && port != 0
            && *id != 0
            && !usb
            && state == Some("device")
            && serial == format!("emulator-{port}")
        {
            online.push((port, *id));
        }
    }
    online.retain(|(port, id)| !duplicate_ports.contains(port) && !duplicate_ids.contains(id));
    Ok(online)
}

// The per-launch registration identifies the instance in either auth mode.
async fn advertisement(path: &Path) -> Option<Advertisement> {
    let filename = path.file_name()?.to_str()?;
    let pid = filename
        .strip_prefix("pid_")?
        .strip_suffix(".ini")?
        .parse::<u32>()
        .ok()?;
    if pid == 0 || filename != format!("pid_{pid}.ini") {
        return None;
    }
    let mut contents = String::new();
    let mut file = tokio::fs::File::open(path).await.ok()?;
    let metadata = file.metadata().await.ok()?;
    let modified = metadata.modified().ok()?;
    (&mut file)
        .take(AD_LIMIT + 1)
        .read_to_string(&mut contents)
        .await
        .ok()?;
    if contents.len() as u64 > AD_LIMIT {
        return None;
    }
    let value = |key: &str| {
        let mut it = contents
            .lines()
            .filter_map(|line| line.split_once('='))
            .filter(|(k, _)| *k == key);
        let value = it.next().map(|(_, v)| v);
        it.next().is_none().then_some(value)
    };
    let port = value("port.serial")??.parse::<u16>().ok()?;
    // grpc.ca_root configures mandatory client certificates, which this
    // picker has no credentials for. Never retry such a registration in clear.
    if value("grpc.ca_root")?.is_some() {
        return None;
    }
    let server_cert = match value("grpc.server_cert")? {
        Some("") => return None,
        Some(path) => Some(PathBuf::from(path)),
        None => None,
    };
    let auth = match (
        value("grpc.token")?,
        value("grpc.jwks")?,
        value("grpc.jwk_active")?,
    ) {
        (Some(token), _, _) if !token.is_empty() => auth::Mode::Token(token.to_owned()),
        (None, Some(keys), Some(active)) => {
            let dir = Path::new(keys);
            if !udid(dir.file_name()?.to_str()?)
                || dir.parent()? != path.parent()?.join(pid.to_string()).join("jwks")
                || Path::new(active) != dir.join("active.jwk")
            {
                return None;
            }
            auth::Mode::Jwt {
                root: path.parent()?.to_owned(),
                dir: dir.to_owned(),
            }
        }
        // With explicit -grpc and no authentication flags, QEMU publishes
        // grpc.port and omits all three credentials. A partial record must
        // never cause an unauthenticated retry.
        (None, None, None) => {
            let process = lifetime::read(pid).await?;
            let current = process.latest_start <= modified && modified <= lifetime::wall_time();
            #[cfg(target_os = "linux")]
            let current = registration_history::check(
                pid,
                process.birth,
                &contents,
                file,
                &metadata,
                current,
            )
            .await?;
            if !current {
                return None;
            }
            auth::Mode::Open {
                birth: process.birth,
            }
        }
        _ => return None,
    };
    let grpc_port = value("grpc.port")??.parse::<u16>().ok()?;
    if grpc_port == 0 {
        return None;
    }
    let launch = auth::launch_id(contents.as_bytes(), &auth);
    Some(Advertisement {
        port,
        pid,
        launch,
        grpc_port,
        server_cert,
        auth,
    })
}

async fn inventory(dirs: &[PathBuf], bytes: &[u8]) -> Result<Vec<Instance>, CommandError> {
    let rows = candidates(bytes)?;
    if rows.is_empty() {
        return Ok(vec![]);
    }
    let mut ads = HashMap::new();
    let mut visited = HashSet::new();
    for dir in dirs {
        let canonical = match tokio::fs::canonicalize(dir).await {
            Ok(path) => path,
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(_) => return Err(unavailable()),
        };
        let mut entries = tokio::fs::read_dir(dir).await.map_err(|_| unavailable())?;
        while let Some(entry) = entries.next_entry().await.map_err(|_| unavailable())? {
            if entry.file_type().await.is_ok_and(|t| t.is_file())
                && let Some(ad) = advertisement(&entry.path()).await
                && visited.insert(canonical.join(entry.file_name()))
            {
                ads.entry(ad.port)
                    .and_modify(|v| *v = None)
                    .or_insert(Some(ad));
            }
        }
    }
    Ok(rows
        .into_iter()
        .filter_map(|(port, transport)| {
            Some(Instance {
                transport,
                ad: ads.remove(&port)??,
            })
        })
        .collect())
}

pub(super) async fn list(
    bytes: &[u8],
    dirs: &[PathBuf],
) -> Result<Vec<LocalDeviceViewTarget>, CommandError> {
    let instances = inventory(dirs, bytes).await?;
    let mut devices = Vec::new();
    // Bound concurrent control queries and time spent on old registrations.
    let mut pending = instances.into_iter().enumerate();
    let mut probes = tokio::task::JoinSet::new();
    let deadline = tokio::time::Instant::now() + TOOL_TIMEOUT;
    loop {
        while probes.len() < 4
            && let Some((index, instance)) = pending.next()
        {
            probes.spawn(async move {
                control::query(&instance, false).await.ok()?;
                Some((
                    index,
                    LocalDeviceViewTarget {
                        platform: ANDROID,
                        id: instance.id(),
                        name: format!("emulator-{}", instance.ad.port),
                    },
                ))
            });
        }
        match tokio::time::timeout_at(deadline, probes.join_next()).await {
            Ok(Some(Ok(Some(target)))) => devices.push(target),
            Ok(Some(_)) => {}
            _ => break,
        }
    }
    devices.sort_by_key(|(index, _)| *index);
    Ok(devices.into_iter().map(|(_, target)| target).collect())
}

pub(super) async fn capture(
    path: &Path,
    id: &str,
    dirs: &[PathBuf],
) -> Result<Vec<u8>, CommandError> {
    let mut cmd = command(ANDROID, path);
    cmd.args(["devices", "-l"]);
    let rows = output(cmd, LIST_LIMIT, TOOL_TIMEOUT).await?;
    capture_listed(&rows, id, dirs).await
}

async fn capture_listed(rows: &[u8], id: &str, dirs: &[PathBuf]) -> Result<Vec<u8>, CommandError> {
    let instance = inventory(dirs, rows)
        .await?
        .into_iter()
        .find(|i| i.id() == id)
        .ok_or_else(missing)?;
    let bytes = control::query(&instance, true).await?;
    // Recheck all roots after the RPC. A newly conflicting registration in
    // the other root makes this selection ambiguous as well.
    if !inventory(dirs, rows)
        .await?
        .into_iter()
        .any(|current| current.id() == id && current.ad.grpc_port == instance.ad.grpc_port)
    {
        return Err(missing());
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adb_candidates_require_a_unique_online_emulator_port_and_transport() {
        let listing = super::super::tests::ANDROID;
        assert_eq!(candidates(listing.as_bytes()).unwrap(), [(5554, 3)]);
        for extra in [
            "emulator-5554 offline transport_id:9",
            "192.0.2.1:5555 device transport_id:3",
            "emulator-5554 device usb:1 transport_id:12",
        ] {
            assert!(
                candidates(format!("{listing}{extra}\n").as_bytes())
                    .unwrap()
                    .is_empty()
            );
        }
        assert!(candidates(b"invalid header").is_err());
    }
}

#[cfg(test)]
mod receiver_tests;

#[cfg(test)]
mod tls_receiver_tests;
