// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    FileAttributes, RawError, RemoteCopyDirectory, Sftp, SftpError, SftpPort, StatusCode,
    server_error,
};
use russh_sftp::protocol::OpenFlags;
use tauminus_app::ports::{DirectoryIdentity, SftpDirectoryPhase, SftpDirectoryProof};
use tauminus_domain::remote_join;

#[cfg(all(test, unix))]
#[path = "directory_recovery_tests.rs"]
mod recovery_tests;

fn parent(path: &str) -> Result<&str, SftpError> {
    let (dir, name) = path.rsplit_once('/').ok_or(SftpError::Changed)?;
    if name.is_empty() || matches!(name, "." | "..") || !path.starts_with('/') {
        return Err(SftpError::Changed);
    }
    Ok(if dir.is_empty() { "/" } else { dir })
}

fn attrs(mode: u32) -> FileAttributes {
    FileAttributes {
        permissions: Some(mode),
        ..FileAttributes::default()
    }
}

fn matches_directory_metadata(actual: &FileAttributes, expected: &FileAttributes) -> bool {
    actual.is_dir()
        && actual.permissions.map(|mode| mode & 0o777) == expected.permissions
        && expected.mtime.is_none_or(|time| actual.mtime == Some(time))
}

impl Sftp {
    // Each entry is protected by the directory already verified above it.
    async fn protected_sftp_base(&self, base: &str, uid: u32) -> Result<(), SftpError> {
        let mut path = String::new();
        for part in std::iter::once("").chain(base.split('/').filter(|p| !p.is_empty())) {
            if matches!(part, "." | "..") {
                return Err(SftpError::Changed);
            }
            path = remote_join(&path, part);
            if path.is_empty() {
                path.push('/');
            }
            let s = self.raw.lstat(&path).await.map_err(server_error)?.attrs;
            let mode = s.permissions.ok_or(SftpError::Changed)?;
            if !s.is_dir() {
                return Err(SftpError::Changed);
            }
            let trusted = s.uid.is_some_and(|owner| owner == 0 || owner == uid)
                && (mode & 0o022 == 0 || mode & 0o1000 != 0);
            if !trusted
                && !self
                    .raw
                    .statvfs(&path)
                    .await
                    .is_ok_and(|fs| fs.flags & 1 != 0)
            {
                return Err(SftpError::Changed);
            }
        }
        Ok(())
    }

    pub(super) async fn prepare_sftp_directory(
        &self,
        destination: &str,
        mode: u32,
        modified: Option<u64>,
    ) -> Result<RemoteCopyDirectory, SftpError> {
        match self.raw.lstat(destination).await {
            Ok(_) => return Err(SftpError::Exists(destination.into())),
            Err(RawError::Status(s)) if s.status_code == StatusCode::NoSuchFile => {}
            Err(e) => return Err(server_error(e)),
        }
        let parent = self.canonicalize(parent(destination)?).await?;
        let mut first_error = None;
        for requested in [parent.as_str(), "."] {
            let candidate = if requested == "." {
                match self.canonicalize(".").await {
                    Ok(home) if home != parent => home,
                    Ok(_) => break,
                    Err(error) => return Err(first_error.unwrap_or(error)),
                }
            } else {
                parent.clone()
            };
            match self
                .prepare_in_sftp_base(&candidate, &parent, destination, mode, modified)
                .await
            {
                Ok(Some(stage)) => return Ok(stage),
                Ok(None) => {}
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        Err(first_error.unwrap_or_else(|| {
            SftpError::Server("No protected SFTP staging directory is available".into())
        }))
    }

    async fn prepare_in_sftp_base(
        &self,
        candidate: &str,
        parent: &str,
        destination: &str,
        mode: u32,
        modified: Option<u64>,
    ) -> Result<Option<RemoteCopyDirectory>, SftpError> {
        if candidate != parent
            && let (Ok(target), Ok(base)) = (
                self.raw.statvfs(parent).await,
                self.raw.statvfs(candidate).await,
            )
            && base.fs_id != target.fs_id
        {
            return Ok(None);
        }
        // The server may start this account at a root-owned chroot or another
        // user's directory. Use this candidate's owner only to preflight the
        // path. FSTAT on our exclusively created seal identifies the account,
        // and the entire path is checked again before it can receive children.
        let attrs_reply = self.raw.lstat(candidate).await.map_err(server_error)?;
        let Some(owner) = attrs_reply.attrs.uid else {
            return Ok(None);
        };
        if self.protected_sftp_base(candidate, owner).await.is_err() {
            return Ok(None);
        }
        let nonce = data_encoding::HEXLOWER.encode(&rand::random::<[u8; 20]>());
        let holder = remote_join(candidate, &format!(".tauminus-copy-{nonce}"));
        self.raw
            .mkdir(&holder, attrs(0o700))
            .await
            .map_err(server_error)?;
        let seal = remote_join(&holder, &nonce);
        let handle = self
            .raw
            .open(
                &seal,
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                attrs(0o600),
            )
            .await
            .map_err(server_error)?
            .handle;
        let created = self.raw.fstat(&handle).await;
        self.raw.close(&handle).await.map_err(server_error)?;
        let uid = created
            .map_err(server_error)?
            .attrs
            .uid
            .ok_or(SftpError::Changed)?;
        self.protected_sftp_base(candidate, uid).await?;
        let metadata = self.raw.lstat(&holder).await.map_err(server_error)?.attrs;
        if !metadata.is_dir()
            || metadata.uid != Some(uid)
            || metadata.permissions.map(|p| p & 0o777) != Some(0o700)
        {
            return Err(SftpError::Changed);
        }
        // A same-parent rename works even after removing owner-write permission.
        // Where another account can modify the final parent, keep the work in
        // the protected home and finalize through an open directory handle.
        let work_path = if candidate == parent && mode & 0o022 == 0 {
            format!("{holder}.contents")
        } else {
            remote_join(&holder, "contents")
        };
        if let Err(error) = self.raw.mkdir(&work_path, attrs(0o700)).await {
            self.raw.remove(&seal).await.map_err(server_error)?;
            self.raw.rmdir(&holder).await.map_err(server_error)?;
            return Err(server_error(error));
        }
        Ok(Some(RemoteCopyDirectory {
            interactive: false,
            destination: destination.into(),
            work_path,
            mode,
            modified,
            identity: DirectoryIdentity::Sftp {
                uid,
                nonce,
                proof: std::sync::Arc::new(SftpDirectoryProof {
                    marker: format!(
                        ".tauminus-proof-{}",
                        data_encoding::HEXLOWER.encode(&rand::random::<[u8; 24]>())
                    ),
                    phase: tokio::sync::Mutex::new(SftpDirectoryPhase::Preparing),
                }),
            },
        }))
    }

    async fn sftp_holder<'a>(
        &self,
        dir: &'a RemoteCopyDirectory,
    ) -> Result<(&'a str, String), SftpError> {
        let DirectoryIdentity::Sftp { uid, nonce, .. } = &dir.identity else {
            return Err(SftpError::Changed);
        };
        let holder = match dir.work_path.strip_suffix(".contents") {
            Some(sibling) => sibling,
            None => parent(&dir.work_path)?,
        };
        self.protected_sftp_base(holder, *uid).await?;
        let seal = remote_join(holder, nonce);
        let attrs = self.raw.lstat(&seal).await.map_err(server_error)?.attrs;
        if !attrs.is_regular() || attrs.uid != Some(*uid) {
            return Err(SftpError::Changed);
        }
        Ok((holder, seal))
    }

    async fn copy_lstat(&self, path: &str) -> Result<Option<FileAttributes>, SftpError> {
        match self.raw.lstat(path).await {
            Ok(reply) => Ok(Some(reply.attrs)),
            Err(RawError::Status(s)) if s.status_code == StatusCode::NoSuchFile => Ok(None),
            Err(error) => Err(server_error(error)),
        }
    }

    // A new handle opened through the secret child and its parent refers to
    // the marked directory itself. A different directory at the public name
    // cannot supply that path. Keep the root owner-private until retirement.
    async fn open_marked_directory(
        &self,
        dir: &RemoteCopyDirectory,
        marker: &str,
        uid: u32,
    ) -> Result<String, SftpError> {
        let named = self
            .copy_lstat(&dir.destination)
            .await?
            .ok_or(SftpError::Changed)?;
        if !named.is_dir()
            || named.uid != Some(uid)
            || named.permissions.map(|m| m & 0o777) != Some(0o700)
        {
            return Err(SftpError::Changed);
        }
        let child = remote_join(&dir.destination, marker);
        let mark = self.copy_lstat(&child).await?.ok_or(SftpError::Changed)?;
        if !mark.is_dir()
            || mark.uid != Some(uid)
            || mark.permissions.map(|m| m & 0o777) != Some(0o700)
        {
            return Err(SftpError::Changed);
        }
        let capability = remote_join(&child, "..");
        if self.canonicalize(&capability).await? != self.canonicalize(&dir.destination).await? {
            return Err(SftpError::Changed);
        }
        Ok(self
            .raw
            .open(&capability, OpenFlags::READ, FileAttributes::default())
            .await
            .map_err(server_error)?
            .handle)
    }

    async fn finalize_marked_directory(
        &self,
        dir: &RemoteCopyDirectory,
        handle: &str,
        marker: &str,
        phase: &mut SftpDirectoryPhase,
        metadata: FileAttributes,
    ) -> Result<(), SftpError> {
        // This first metadata round trip can fail after rename. The marker is
        // still in place, so a fresh session can reopen the original directory.
        self.raw
            .fsetstat(
                handle,
                FileAttributes {
                    atime: metadata.atime,
                    mtime: metadata.mtime,
                    ..attrs(0o700)
                },
            )
            .await
            .map_err(server_error)?;
        *phase = SftpDirectoryPhase::RetiringProof;
        self.raw
            .rmdir(remote_join(&dir.destination, marker))
            .await
            .map_err(server_error)?;
        // Removing the child changes the folder's mtime. Only the proven,
        // already-open handle may receive the final permissions and timestamp.
        self.raw
            .fsetstat(handle, metadata.clone())
            .await
            .map_err(server_error)?;
        let final_attrs = self.raw.fstat(handle).await.map_err(server_error)?.attrs;
        if !matches_directory_metadata(&final_attrs, &metadata)
            || !self.copy_lstat(&dir.destination).await?.is_some_and(|a| {
                matches_directory_metadata(&a, &metadata) && a.uid == final_attrs.uid
            })
        {
            return Err(SftpError::Changed);
        }
        *phase = SftpDirectoryPhase::MetadataApplied;
        Ok(())
    }

    async fn begin_publication(
        &self,
        dir: &RemoteCopyDirectory,
        marker: &str,
        phase: &mut SftpDirectoryPhase,
        metadata: FileAttributes,
        stop: Option<&tokio::sync::watch::Receiver<()>>,
    ) -> Result<(), SftpError> {
        if self.copy_lstat(&dir.destination).await?.is_some() {
            return Err(SftpError::Exists(dir.destination.clone()));
        }
        let handle = match self
            .raw
            .open(&dir.work_path, OpenFlags::READ, FileAttributes::default())
            .await
        {
            Ok(reply) => match self.raw.fsetstat(&reply.handle, attrs(0o700)).await {
                Ok(_) => Ok(reply.handle),
                Err(error) => {
                    let _ = self.raw.close(reply.handle).await;
                    Err(error)
                }
            },
            Err(error) => Err(error),
        };
        let stage_marker = remote_join(&dir.work_path, marker);
        let handle = match handle {
            Ok(handle) => handle,
            Err(RawError::Status(_))
                if dir.work_path.ends_with(".contents")
                    && self.copy_lstat(&stage_marker).await?.is_none() =>
            {
                // Some servers allow SETSTAT on directories but reject file
                // handles for them. Preserve the supported same-parent copy.
                self.raw
                    .setstat(&dir.work_path, metadata.clone())
                    .await
                    .map_err(server_error)?;
                // A server may acknowledge SETSTAT but ignore unsupported fields.
                // Check the protected staging path while it is still ours. A successful
                // RENAME then publishes the verified mode and timestamp in one step.
                let actual = self
                    .copy_lstat(&dir.work_path)
                    .await?
                    .ok_or(SftpError::Changed)?;
                if !matches_directory_metadata(&actual, &metadata) {
                    return Err(SftpError::Server(
                        "The server did not apply the staged directory permissions or timestamp"
                            .into(),
                    ));
                }
                if stop.is_some_and(|rx| rx.has_changed().unwrap_or(true)) {
                    return Err(SftpError::Cancelled);
                }
                *phase = SftpDirectoryPhase::PublishingWithoutProof;
                self.raw
                    .rename(&dir.work_path, &dir.destination)
                    .await
                    .map_err(server_error)?;
                *phase = SftpDirectoryPhase::MetadataApplied;
                return Ok(());
            }
            Err(error) => return Err(server_error(error)),
        };
        let result = async {
            if self.copy_lstat(&stage_marker).await?.is_none() {
                self.raw
                    .mkdir(&stage_marker, attrs(0o700))
                    .await
                    .map_err(server_error)?;
            }
            if stop.is_some_and(|rx| rx.has_changed().unwrap_or(true)) {
                return Err(SftpError::Cancelled);
            }
            *phase = SftpDirectoryPhase::Publishing;
            self.raw
                .rename(&dir.work_path, &dir.destination)
                .await
                .map_err(server_error)?;
            self.finalize_marked_directory(dir, &handle, marker, phase, metadata)
                .await
        }
        .await;
        let _ = self.raw.close(handle).await;
        result
    }

    async fn resume_publication(
        &self,
        dir: &RemoteCopyDirectory,
        marker: &str,
        uid: u32,
        phase: &mut SftpDirectoryPhase,
        metadata: FileAttributes,
    ) -> Result<(), SftpError> {
        if *phase == SftpDirectoryPhase::Preparing {
            return Err(SftpError::Changed);
        }
        if *phase == SftpDirectoryPhase::PublishingWithoutProof {
            return Err(SftpError::Server("The staged directory metadata was verified, but the server did not confirm its rename. Retry cannot identify the destination. Restart the group in a new folder to copy the original items again.".into()));
        }
        if self
            .copy_lstat(&remote_join(&dir.destination, marker))
            .await?
            .is_none()
        {
            let reason = if *phase == SftpDirectoryPhase::RetiringProof {
                "The directory proof was retired before its final metadata was confirmed. Restart the group in a new folder to copy the original items again."
            } else {
                "The server could not identify the published directory. Restart the group in a new folder to copy the original items again."
            };
            return Err(SftpError::Server(reason.into()));
        }
        let handle = self.open_marked_directory(dir, marker, uid).await?;
        let result = self
            .finalize_marked_directory(dir, &handle, marker, phase, metadata)
            .await;
        let _ = self.raw.close(handle).await;
        result
    }

    pub(super) async fn publish_sftp_directory(
        &self,
        dir: &RemoteCopyDirectory,
        stop: Option<&tokio::sync::watch::Receiver<()>>,
    ) -> Result<(), SftpError> {
        if dir.interactive {
            return Err(SftpError::Server(
                "This server cannot publish a folder without replacing an existing name. Choose a destination that supports exclusive directory moves.".into(),
            ));
        }
        let DirectoryIdentity::Sftp { uid, nonce, proof } = &dir.identity else {
            return Err(SftpError::Changed);
        };
        let mut phase = proof.phase.lock().await;
        if *phase == SftpDirectoryPhase::Complete {
            return Ok(());
        }
        if *phase != SftpDirectoryPhase::MetadataApplied {
            self.sftp_holder(dir).await?;
            let time = dir.modified.map(u32::try_from).transpose().map_err(|_| {
                SftpError::Server("Directory timestamp exceeds SFTP v3 range".into())
            })?;
            let metadata = FileAttributes {
                atime: time,
                mtime: time,
                ..attrs(dir.mode & 0o777)
            };
            if let Some(work) = self.copy_lstat(&dir.work_path).await? {
                if !work.is_dir() || work.uid != Some(*uid) {
                    return Err(SftpError::Changed);
                }
                self.begin_publication(dir, &proof.marker, &mut phase, metadata, stop)
                    .await?;
            } else {
                self.resume_publication(dir, &proof.marker, *uid, &mut phase, metadata)
                    .await?;
            }
        }
        let holder = match dir.work_path.strip_suffix(".contents") {
            Some(sibling) => sibling,
            None => parent(&dir.work_path)?,
        };
        self.protected_sftp_base(parent(holder)?, *uid).await?;
        if self.copy_lstat(holder).await?.is_some() {
            let seal = remote_join(holder, nonce);
            if self.copy_lstat(&seal).await?.is_some() {
                self.raw.remove(&seal).await.map_err(server_error)?;
            }
            self.raw.rmdir(holder).await.map_err(server_error)?;
        }
        *phase = SftpDirectoryPhase::Complete;
        Ok(())
    }
    pub(super) async fn discard_sftp_directory(
        &self,
        dir: &RemoteCopyDirectory,
    ) -> Result<(), SftpError> {
        let DirectoryIdentity::Sftp { proof, .. } = &dir.identity else {
            return Err(SftpError::Changed);
        };
        let _phase = proof.phase.lock().await;
        let (holder, seal) = self.sftp_holder(dir).await?;
        let marker = remote_join(&dir.work_path, &proof.marker);
        if self.copy_lstat(&marker).await?.is_some() {
            self.raw.rmdir(&marker).await.map_err(server_error)?;
        }
        self.raw.rmdir(&dir.work_path).await.map_err(server_error)?;
        self.raw.remove(&seal).await.map_err(server_error)?;
        self.raw.rmdir(holder).await.map_err(server_error)?;
        Ok(())
    }
}

#[cfg(test)]
mod prepare_tests {
    use super::*;
    use russh_sftp::protocol::{Attrs, File, Name, Status};
    use russh_sftp::server::{Handler, StatusReply};
    use std::sync::{Arc, Mutex};

    struct FullDestination(Arc<Mutex<Vec<String>>>);

    #[expect(
        clippy::unused_async_trait_impl,
        reason = "the test server answers immediately"
    )]
    impl Handler for FullDestination {
        type Error = StatusReply;
        fn unimplemented(&self) -> StatusReply {
            StatusCode::OpUnsupported.into()
        }
        async fn realpath(&mut self, id: u32, path: String) -> Result<Name, StatusReply> {
            Ok(Name {
                id,
                files: vec![File::dummy(if path == "." { "/start" } else { &path })],
            })
        }
        async fn lstat(&mut self, id: u32, path: String) -> Result<Attrs, StatusReply> {
            let (uid, mode) = match path.as_str() {
                "/" => (0, 0o755),
                "/start" => (1001, 0o555),
                "/incoming" => (1001, 0o700),
                _ => return Err(StatusCode::NoSuchFile.into()),
            };
            Ok(Attrs {
                id,
                attrs: FileAttributes {
                    uid: Some(uid),
                    gid: Some(uid),
                    ..attrs(0o040_000 | mode)
                },
            })
        }
        async fn mkdir(
            &mut self,
            _: u32,
            path: String,
            _: FileAttributes,
        ) -> Result<Status, StatusReply> {
            let dir = parent(&path).unwrap();
            self.0.lock().unwrap().push(dir.into());
            Err(if dir == "/incoming" {
                StatusReply::new(StatusCode::Failure).with_message("No space left on device")
            } else {
                StatusReply::new(StatusCode::PermissionDenied).with_message("Permission denied")
            })
        }
    }

    #[tokio::test]
    async fn a_full_destination_is_reported_after_the_start_directory_refuses_staging() {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let attempts = Arc::new(Mutex::new(Vec::new()));
        russh_sftp::server::run(server, FullDestination(attempts.clone())).await;
        let sftp = Sftp::from_stream(client, None).await.unwrap();
        let error = sftp
            .prepare_sftp_directory("/incoming/copy", 0o755, None)
            .await
            .unwrap_err();
        assert_eq!(*attempts.lock().unwrap(), ["/incoming", "/start"]);
        assert!(
            matches!(error, SftpError::Server(ref message) if message == "No space left on device"),
            "{error}"
        );
    }
}
