// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only, rate-paced loopback SFTP server for mixed-load benchmarks.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use russh::keys::{PrivateKey, PublicKey, decode_secret_key};
use russh::server::{self, Auth, ChannelOpenHandle, Msg, Session};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use russh_sftp::protocol::{
    Attrs, Data, File, FileAttributes, Handle, Name, OpenFlags, Status, StatusCode, Version,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};
use tokio::net::TcpListener;
use tokio::time::Instant;

const MAX_READ_LEN: usize = 65_536;

struct Args {
    host_key: PathBuf,
    authorized_key: PathBuf,
    user: String,
    root: PathBuf,
    rate_kib: u64,
    ready_file: PathBuf,
}

fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Args, String> {
    let mut host_key = None;
    let mut authorized_key = None;
    let mut user = None;
    let mut root = None;
    let mut rate_kib = None;
    let mut ready_file = None;

    let mut iter = args.into_iter();
    while let Some(flag) = iter.next() {
        let value = iter
            .next()
            .ok_or_else(|| format!("missing value for {flag}"))?;
        match flag.as_str() {
            "--host-key" => host_key = Some(PathBuf::from(value)),
            "--authorized-key" => authorized_key = Some(PathBuf::from(value)),
            "--user" => user = Some(value),
            "--root" => root = Some(PathBuf::from(value)),
            "--rate-kib" => {
                let parsed = value
                    .parse::<u64>()
                    .map_err(|err| format!("invalid --rate-kib `{value}`: {err}"))?;
                rate_kib = Some(parsed);
            }
            "--ready-file" => ready_file = Some(PathBuf::from(value)),
            other => return Err(format!("unknown argument `{other}`")),
        }
    }

    let rate_kib = rate_kib.ok_or("missing --rate-kib")?;
    if rate_kib == 0 {
        return Err("--rate-kib must be greater than zero".to_owned());
    }

    Ok(Args {
        host_key: host_key.ok_or("missing --host-key")?,
        authorized_key: authorized_key.ok_or("missing --authorized-key")?,
        user: user.ok_or("missing --user")?,
        root: root.ok_or("missing --root")?,
        rate_kib,
        ready_file: ready_file.ok_or("missing --ready-file")?,
    })
}

fn write_ready_file(ready_file: &Path, port: u16) -> Result<(), std::io::Error> {
    let file_name = ready_file
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("ready");
    let tmp_path = ready_file.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
    let payload = format!("{{\"port\":{port},\"pid\":{}}}\n", std::process::id());
    std::fs::write(&tmp_path, payload)?;
    std::fs::rename(&tmp_path, ready_file)?;
    Ok(())
}

struct SshHandler {
    user: String,
    authorized: PublicKey,
    root: Arc<PathBuf>,
    bytes_per_sec: u64,
    channels: HashMap<ChannelId, Channel<Msg>>,
}

impl SshHandler {
    fn new(user: String, authorized: PublicKey, root: Arc<PathBuf>, bytes_per_sec: u64) -> Self {
        Self {
            user,
            authorized,
            root,
            bytes_per_sec,
            channels: HashMap::new(),
        }
    }
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "russh::server::Handler methods are async; this handler replies immediately"
)]
impl server::Handler for SshHandler {
    type Error = russh::Error;

    async fn auth_publickey(
        &mut self,
        user: &str,
        key: server::VerifiedPublicKey<'_>,
    ) -> Result<Auth, Self::Error> {
        Ok(
            if user == self.user && key.public_key.key_data() == self.authorized.key_data() {
                Auth::Accept
            } else {
                Auth::Reject {
                    proceed_with_methods: None,
                    partial_success: false,
                }
            },
        )
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: ChannelOpenHandle,
        _session: &mut Session,
    ) -> Result<(), Self::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn channel_eof(
        &mut self,
        channel: ChannelId,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        session.close(channel)?;
        Ok(())
    }

    async fn subsystem_request(
        &mut self,
        channel_id: ChannelId,
        name: &str,
        session: &mut Session,
    ) -> Result<(), Self::Error> {
        if name == "sftp"
            && let Some(channel) = self.channels.remove(&channel_id)
        {
            session.channel_success(channel_id)?;
            let sftp = PacedSftp::new(Arc::clone(&self.root), self.bytes_per_sec);
            tokio::spawn(russh_sftp::server::run(channel.into_stream(), sftp));
        } else {
            session.channel_failure(channel_id)?;
        }
        Ok(())
    }
}

struct OpenFile {
    file: tokio::fs::File,
    meta: std::fs::Metadata,
}

struct PacedSftp {
    root: Arc<PathBuf>,
    bytes_per_sec: u64,
    next_handle: u64,
    handles: HashMap<String, OpenFile>,
    started: Option<Instant>,
    total_bytes: u64,
}

impl PacedSftp {
    fn new(root: Arc<PathBuf>, bytes_per_sec: u64) -> Self {
        Self {
            root,
            bytes_per_sec,
            next_handle: 0,
            handles: HashMap::new(),
            started: None,
            total_bytes: 0,
        }
    }
}

fn normalize_virtual_path(path: &str) -> Result<String, StatusCode> {
    if path.contains(['\0', '\\', ':']) {
        return Err(StatusCode::PermissionDenied);
    }
    let mut segments: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if segments.pop().is_none() {
                    return Err(StatusCode::PermissionDenied);
                }
            }
            other => segments.push(other),
        }
    }
    if segments.is_empty() {
        Ok("/".to_owned())
    } else {
        Ok(format!("/{}", segments.join("/")))
    }
}

fn map_io_error(err: &std::io::Error) -> StatusCode {
    match err.kind() {
        std::io::ErrorKind::NotFound => StatusCode::NoSuchFile,
        std::io::ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn join_virtual_path(root: &Path, virtual_path: &str) -> PathBuf {
    let relative = virtual_path.trim_start_matches('/');
    let mut path = root.to_path_buf();
    for segment in relative.split('/').filter(|s| !s.is_empty()) {
        path.push(segment);
    }
    path
}

fn resolve_confined_path(root: &Path, path: &str) -> Result<(String, PathBuf), StatusCode> {
    let virtual_path = normalize_virtual_path(path)?;
    let candidate = join_virtual_path(root, &virtual_path);
    let canonical = std::fs::canonicalize(&candidate).map_err(|err| map_io_error(&err))?;
    if !canonical.starts_with(root) {
        return Err(StatusCode::PermissionDenied);
    }
    Ok((virtual_path, canonical))
}

fn mtime_secs(meta: &std::fs::Metadata) -> Option<u32> {
    let secs = meta
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs();
    u32::try_from(secs).ok()
}

fn build_attrs(meta: &std::fs::Metadata) -> FileAttributes {
    FileAttributes {
        size: Some(meta.len()),
        permissions: Some(if meta.is_dir() { 0o040_555 } else { 0o100_444 }),
        mtime: mtime_secs(meta),
        ..FileAttributes::default()
    }
}

fn is_read_only_open(pflags: OpenFlags) -> bool {
    !pflags.intersects(
        OpenFlags::WRITE
            | OpenFlags::APPEND
            | OpenFlags::CREATE
            | OpenFlags::TRUNCATE
            | OpenFlags::EXCLUDE,
    )
}

fn pacing_duration(total_bytes: u64, bytes_per_sec: u64) -> Duration {
    let nanos = (u128::from(total_bytes) * 1_000_000_000) / u128::from(bytes_per_sec.max(1));
    let secs = u64::try_from(nanos / 1_000_000_000).unwrap_or(u64::MAX);
    let subsec_nanos = u32::try_from(nanos % 1_000_000_000).unwrap_or(0);
    Duration::new(secs, subsec_nanos)
}

#[expect(
    clippy::unused_async_trait_impl,
    reason = "russh_sftp::server::Handler methods are async; most handlers here are synchronous"
)]
impl russh_sftp::server::Handler for PacedSftp {
    type Error = StatusCode;

    fn unimplemented(&self) -> Self::Error {
        StatusCode::OpUnsupported
    }

    async fn init(
        &mut self,
        _version: u32,
        _extensions: HashMap<String, String>,
    ) -> Result<Version, Self::Error> {
        Ok(Version::new())
    }

    async fn realpath(&mut self, id: u32, path: String) -> Result<Name, Self::Error> {
        let (virtual_path, _) = resolve_confined_path(&self.root, &path)?;
        Ok(Name {
            id,
            files: vec![File::dummy(virtual_path)],
        })
    }

    async fn stat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let (_, resolved) = resolve_confined_path(&self.root, &path)?;
        let meta = std::fs::metadata(&resolved).map_err(|err| map_io_error(&err))?;
        Ok(Attrs {
            id,
            attrs: build_attrs(&meta),
        })
    }

    async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, Self::Error> {
        let (_, resolved) = resolve_confined_path(&self.root, &path)?;
        let meta = std::fs::symlink_metadata(&resolved).map_err(|err| map_io_error(&err))?;
        Ok(Attrs {
            id,
            attrs: build_attrs(&meta),
        })
    }

    async fn fstat(&mut self, id: u32, handle: String) -> Result<Attrs, Self::Error> {
        let open = self.handles.get(&handle).ok_or(StatusCode::Failure)?;
        Ok(Attrs {
            id,
            attrs: build_attrs(&open.meta),
        })
    }

    async fn open(
        &mut self,
        id: u32,
        filename: String,
        pflags: OpenFlags,
        _attrs: FileAttributes,
    ) -> Result<Handle, Self::Error> {
        if !is_read_only_open(pflags) {
            return Err(StatusCode::PermissionDenied);
        }
        let (_, resolved) = resolve_confined_path(&self.root, &filename)?;
        let meta = std::fs::metadata(&resolved).map_err(|err| map_io_error(&err))?;
        if !meta.is_file() {
            return Err(StatusCode::PermissionDenied);
        }
        let file = tokio::fs::File::open(&resolved)
            .await
            .map_err(|err| map_io_error(&err))?;
        self.next_handle += 1;
        let handle = self.next_handle.to_string();
        self.handles.insert(handle.clone(), OpenFile { file, meta });
        Ok(Handle { id, handle })
    }

    async fn read(
        &mut self,
        id: u32,
        handle: String,
        offset: u64,
        len: u32,
    ) -> Result<Data, Self::Error> {
        let open = self.handles.get_mut(&handle).ok_or(StatusCode::Failure)?;
        let to_read = usize::try_from(len)
            .unwrap_or(MAX_READ_LEN)
            .min(MAX_READ_LEN);
        open.file
            .seek(SeekFrom::Start(offset))
            .await
            .map_err(|err| map_io_error(&err))?;
        let mut buf = vec![0_u8; to_read];
        let n = open
            .file
            .read(&mut buf)
            .await
            .map_err(|err| map_io_error(&err))?;
        if n == 0 {
            return Err(StatusCode::Eof);
        }
        buf.truncate(n);

        let started = *self.started.get_or_insert_with(Instant::now);
        self.total_bytes = self
            .total_bytes
            .saturating_add(u64::try_from(n).unwrap_or(u64::MAX));
        let delay = pacing_duration(self.total_bytes, self.bytes_per_sec);
        let target = started + delay;
        if target > Instant::now() {
            tokio::time::sleep_until(target).await;
        }

        Ok(Data { id, data: buf })
    }

    async fn close(&mut self, id: u32, handle: String) -> Result<Status, Self::Error> {
        if self.handles.remove(&handle).is_none() {
            return Err(StatusCode::Failure);
        }
        Ok(Status {
            id,
            status_code: StatusCode::Ok,
            error_message: "Ok".into(),
            language_tag: "en-US".into(),
        })
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = parse_args(std::env::args().skip(1))?;
    let root = Arc::new(std::fs::canonicalize(&args.root)?);
    if !root.is_dir() {
        return Err("root must be a directory".into());
    }

    let host_key: PrivateKey = decode_secret_key(&std::fs::read_to_string(&args.host_key)?, None)?;
    let authorized = PublicKey::from_openssh(&std::fs::read_to_string(&args.authorized_key)?)?;
    let bytes_per_sec = args.rate_kib.saturating_mul(1024);

    let config = Arc::new(server::Config {
        methods: MethodSet::from(&[MethodKind::PublicKey][..]),
        auth_rejection_time: Duration::ZERO,
        auth_rejection_time_initial: Some(Duration::ZERO),
        keys: vec![host_key],
        ..server::Config::default()
    });

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    write_ready_file(&args.ready_file, port)?;

    loop {
        let (socket, _) = listener.accept().await?;
        let config = Arc::clone(&config);
        let handler = SshHandler::new(
            args.user.clone(),
            authorized.clone(),
            Arc::clone(&root),
            bytes_per_sec,
        );
        tokio::spawn(async move {
            if let Ok(session) = server::run_stream(config, socket, handler).await {
                let _ = session.await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use russh_sftp::protocol::{OpenFlags, StatusCode};

    use super::{
        is_read_only_open, join_virtual_path, normalize_virtual_path, pacing_duration,
        resolve_confined_path,
    };

    #[test]
    fn normalize_virtual_path_accepts_confined_paths_and_rejects_escapes() {
        assert_eq!(normalize_virtual_path("."), Ok("/".to_owned()));
        assert_eq!(normalize_virtual_path("/"), Ok("/".to_owned()));
        assert_eq!(
            normalize_virtual_path("/source/payload.bin"),
            Ok("/source/payload.bin".to_owned())
        );
        assert_eq!(
            normalize_virtual_path("source/payload.bin"),
            Ok("/source/payload.bin".to_owned())
        );

        assert_eq!(
            normalize_virtual_path("../outside"),
            Err(StatusCode::PermissionDenied)
        );
        assert_eq!(
            normalize_virtual_path("/a/../../b"),
            Err(StatusCode::PermissionDenied)
        );
        assert_eq!(
            normalize_virtual_path("source\\payload.bin"),
            Err(StatusCode::PermissionDenied)
        );
        assert_eq!(
            normalize_virtual_path("C:/source/payload.bin"),
            Err(StatusCode::PermissionDenied)
        );
        assert_eq!(
            normalize_virtual_path("a\0b"),
            Err(StatusCode::PermissionDenied)
        );
    }

    #[test]
    fn is_read_only_open_rejects_mutating_flags() {
        assert!(is_read_only_open(OpenFlags::READ));
        assert!(is_read_only_open(OpenFlags::empty()));

        for flag in [
            OpenFlags::WRITE,
            OpenFlags::APPEND,
            OpenFlags::CREATE,
            OpenFlags::TRUNCATE,
            OpenFlags::EXCLUDE,
        ] {
            assert!(!is_read_only_open(flag), "{flag:?} must be rejected");
        }
    }

    #[test]
    fn pacing_duration_computes_exact_elapsed_target() {
        assert_eq!(
            pacing_duration(256 * 1024, 256 * 1024),
            Duration::from_secs(1)
        );
        assert_eq!(
            pacing_duration(128 * 1024, 256 * 1024),
            Duration::from_millis(500)
        );
    }

    #[test]
    fn join_virtual_path_pushes_segments_individually() {
        let root = Path::new("/root");
        assert_eq!(join_virtual_path(root, "/"), PathBuf::from("/root"));
        assert_eq!(
            join_virtual_path(root, "/source/payload.bin"),
            root.join("source").join("payload.bin")
        );
        assert_eq!(
            join_virtual_path(root, "source/payload.bin"),
            root.join("source").join("payload.bin")
        );
        let joined = join_virtual_path(root, "/source/payload.bin");
        let segments: Vec<_> = joined
            .strip_prefix(root)
            .expect("joined path must start with root")
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        assert_eq!(segments, vec!["source", "payload.bin"]);
    }

    #[test]
    fn resolve_confined_path_accepts_nested_paths_and_rejects_escapes() {
        struct TempDirGuard(PathBuf);
        impl Drop for TempDirGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let temp_root = std::env::temp_dir().join(format!(
            "tauminus-paced-sftp-test-{}-{nanos}",
            std::process::id()
        ));
        let _guard = TempDirGuard(temp_root.clone());

        let source_dir = temp_root.join("source");
        std::fs::create_dir_all(&source_dir).expect("create temp source dir");
        std::fs::write(source_dir.join("payload.bin"), b"ok").expect("write temp payload");

        let canonical_root = std::fs::canonicalize(&temp_root).expect("canonicalize temp root");
        let expected_payload = canonical_root.join("source").join("payload.bin");

        assert_eq!(
            resolve_confined_path(&canonical_root, "/source/payload.bin"),
            Ok(("/source/payload.bin".to_owned(), expected_payload.clone()))
        );
        assert_eq!(
            resolve_confined_path(&canonical_root, "source/payload.bin"),
            Ok(("/source/payload.bin".to_owned(), expected_payload))
        );

        assert_eq!(
            resolve_confined_path(&canonical_root, "../outside"),
            Err(StatusCode::PermissionDenied)
        );
        assert_eq!(
            resolve_confined_path(&canonical_root, "/a/../../b"),
            Err(StatusCode::PermissionDenied)
        );
        assert_eq!(
            resolve_confined_path(&canonical_root, "source\\payload.bin"),
            Err(StatusCode::PermissionDenied)
        );
        assert_eq!(
            resolve_confined_path(&canonical_root, "C:/source/payload.bin"),
            Err(StatusCode::PermissionDenied)
        );
        assert_eq!(
            resolve_confined_path(&canonical_root, "a\0b"),
            Err(StatusCode::PermissionDenied)
        );
    }
}
