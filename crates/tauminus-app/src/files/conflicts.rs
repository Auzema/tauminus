// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    Discarded, Files, FilesError, Inner, Item, LocalOs, OpenTransferFile, ProjectTransfer,
    Prompter, QueuedTarget, SftpError, SftpPort, State, Target, TransferJob, TransferLocalPath,
    TransferProgress, TransferStatus, TransferTransitionError, ValidateName, check_source,
    checked_component, discard_and_report, discard_directory, discard_target, local_name, pump,
    release_key, remote_join, remote_key, signal, supersede, take_for_discard, target_key,
};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use tauminus_domain::remote_parent;
use tokio::sync::watch;

/// What to do with the destination of a waiting file transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictChoice {
    Replace,
    Skip,
    KeepBoth,
}

/// The regular destination file whose replacement the user approved.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileVersion {
    pub size: u64,
    pub modified: Option<u64>,
    pub mode: Option<u32>,
    pub digest: [u8; 32],
}

impl FileVersion {
    /// Read the contents of the regular file for an interactive replacement.
    /// The handle and path must still describe the inspected file after reading.
    ///
    /// # Errors
    /// The file's contents or metadata could not be read.
    #[cfg(any(test, feature = "testing"))]
    pub fn read_local(path: &Path) -> Result<Option<Self>, SftpError> {
        Self::read_local_with(path, |path| std::fs::File::open(path))
    }

    /// Fingerprint through the caller's regular-file opener. Native transfer
    /// callers supply the adapter's no-follow open on the held parent.
    pub fn read_local_with(
        path: &Path,
        open: fn(&Path) -> std::io::Result<std::fs::File>,
    ) -> Result<Option<Self>, SftpError> {
        Self::read_local_until(path, || false, open)
    }

    fn read_local_until(
        path: &Path,
        stopped: impl Fn() -> bool,
        open: OpenTransferFile,
    ) -> Result<Option<Self>, SftpError> {
        use sha2::{Digest as _, Sha256};
        use std::io::Read as _;
        let inspected = match std::fs::symlink_metadata(path) {
            Ok(metadata) if metadata.is_file() => metadata,
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut file = open(path)?;
        if !Self::same_local_file(&file.metadata()?, &inspected) {
            return Ok(None);
        }
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            if stopped() {
                return Err(SftpError::Cancelled);
            }
            let count = file.read(&mut buf)?;
            if count == 0 {
                break;
            }
            hash.update(&buf[..count]);
        }
        if !Self::same_local_file(&file.metadata()?, &inspected)
            || !Self::same_local_file(&std::fs::symlink_metadata(path)?, &inspected)
        {
            return Ok(None);
        }
        Ok(Self::local(&inspected, hash.finalize().into()))
    }

    /// Fingerprint a regular file in bounded reads over its SFTP connection.
    ///
    /// # Errors
    /// The server could not read the file's contents or metadata.
    pub async fn remote(session: &dyn SftpPort, path: &str) -> Result<Option<Self>, SftpError> {
        let (_sender, mut stop) = watch::channel(());
        Self::remote_until(session, path, &mut stop).await
    }

    async fn remote_until(
        session: &dyn SftpPort,
        path: &str,
        stop: &mut watch::Receiver<()>,
    ) -> Result<Option<Self>, SftpError> {
        use sha2::{Digest as _, Sha256};
        let attrs = tokio::select! { biased; _ = stop.changed() => return Err(SftpError::Cancelled), attrs = session.snapshot_metadata(path) => attrs?, };
        let Some(attrs) = attrs else {
            return Ok(None);
        };
        let Some(size) = attrs.len else {
            return Ok(None);
        };
        if attrs.kind != crate::ports::EntryKind::File {
            return Ok(None);
        }
        // Let an already-issued OPEN return its handle so cancellation can close it.
        // Only the bounded fingerprint worker waits for this request.
        let file = session.open_read(path).await?;
        let read = async {
            if file.snapshot_metadata().await? != attrs {
                return Ok(None);
            }
            let mut hash = Sha256::new();
            let chunk = file.chunk().clamp(1, 256 * 1024);
            // Each batch holds at most eight reads (2 MiB). The digest consumes
            // bytes in offset order even when a later response arrives first.
            let mut offset = 0;
            while offset < size {
                let mut reads = tokio::task::JoinSet::new();
                let mut batch = Vec::with_capacity(8);
                while reads.len() < 8 && offset < size {
                    let len = u32::try_from((size - offset).min(u64::from(chunk))).unwrap_or(chunk);
                    let start = offset;
                    let file = Arc::clone(&file);
                    reads.spawn(async move { (start, len, file.read(start, len).await) });
                    offset += u64::from(len);
                }
                while let Some(read) = reads.join_next().await {
                    let (start, len, bytes) = read.map_err(std::io::Error::other)?;
                    let bytes = bytes?;
                    if bytes.len() != len as usize {
                        return Ok(None);
                    }
                    batch.push((start, bytes));
                }
                batch.sort_unstable_by_key(|(start, _)| *start);
                for (_, bytes) in batch {
                    hash.update(bytes);
                }
            }
            if file.snapshot_metadata().await? != attrs
                || session.snapshot_metadata(path).await? != Some(attrs)
            {
                return Ok(None);
            }
            Ok(Some(Self {
                size,
                modified: attrs.mtime,
                mode: attrs.mode.map(|mode| mode & 0o7777),
                digest: hash.finalize().into(),
            }))
        };
        let result = tokio::select! { biased; _ = stop.changed() => Err(SftpError::Cancelled), result = read => result, };
        file.close().await;
        result
    }

    /// Checks the reported attributes before a transfer begins. Publication
    /// verifies the contents of the captured file separately.
    #[must_use]
    pub fn matches_local_metadata(self, metadata: &std::fs::Metadata) -> bool {
        Self::local(metadata, self.digest) == Some(self)
    }

    fn local(metadata: &std::fs::Metadata, digest: [u8; 32]) -> Option<Self> {
        if !metadata.is_file() {
            return None;
        }
        #[cfg(unix)]
        let mode = {
            use std::os::unix::fs::PermissionsExt as _;
            Some(metadata.permissions().mode() & 0o7777)
        };
        #[cfg(not(unix))]
        let mode = None;
        Some(Self {
            digest,
            size: metadata.len(),
            modified: metadata.modified().ok().and_then(|time| {
                time.duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .map(|time| time.as_secs())
            }),
            mode,
        })
    }

    /// Compare the identity and metadata of two local file observations.
    #[must_use]
    pub fn same_local_file(a: &std::fs::Metadata, b: &std::fs::Metadata) -> bool {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            if (a.dev(), a.ino(), a.uid(), a.gid()) != (b.dev(), b.ino(), b.uid(), b.gid()) {
                return false;
            }
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            if a.creation_time() != b.creation_time() {
                return false;
            }
        }
        a.len() == b.len()
            && a.modified().ok() == b.modified().ok()
            && a.permissions() == b.permissions()
    }
}

pub(super) async fn local_version(
    path: &TransferLocalPath,
    stop: watch::Receiver<()>,
    open: OpenTransferFile,
) -> Result<Option<FileVersion>, SftpError> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        FileVersion::read_local_until(&path, || stop.has_changed().unwrap_or(true), open)
    })
    .await
    .map_err(std::io::Error::other)?
}

pub(super) fn destination_of(target: &Target) -> String {
    match &target.job {
        TransferJob::Download(job) => job.local.display().to_string(),
        TransferJob::Upload(job) => job.remote.clone(),
        TransferJob::Copy(job) => job.to.clone(),
    }
}

pub(super) fn start_fingerprint(state: &mut State, id: u64) -> Option<(u64, watch::Receiver<()>)> {
    let row = state.machine.snapshot(id)?;
    if row.status != TransferStatus::Conflict {
        return None;
    }
    let item = state.items.get_mut(&id)?;
    let (sender, receiver) = watch::channel(());
    item.stop = Some(sender);
    Some((row.revision, receiver))
}

/// Each conflict owns a cancellation channel for its original row revision.
/// Skip, cancellation, or requeue drops the sender before that row is reused.
pub(super) async fn fingerprint(
    inner: &Arc<Inner>,
    id: u64,
    revision: u64,
    mut stop: watch::Receiver<()>,
    target: PathOrRemote,
) {
    let permit = tokio::select! {
        biased;
        _ = stop.changed() => return,
        permit = Arc::clone(&inner.fingerprints).acquire_owned() => {
            let Ok(permit) = permit else { return };
            permit
        }
    };
    let generation = stop.clone();
    let result = match target {
        PathOrRemote::Local(path) => {
            let supported = inner.local_replacement_supported;
            let open = inner.fingerprint_reader();
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                if !path.parent().is_some_and(supported) {
                    return Ok(None);
                }
                FileVersion::read_local_until(&path, || stop.has_changed().unwrap_or(true), open)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .flatten()
        }
        PathOrRemote::Remote(session, path) => {
            let supported = tokio::select! {
                biased;
                _ = stop.changed() => return,
                capable = session.replacement_supported(remote_parent(&path).unwrap_or(".")) => capable,
            };
            if supported {
                FileVersion::remote_until(session.as_ref(), &path, &mut stop)
                    .await
                    .ok()
                    .flatten()
            } else {
                None
            }
        }
    };
    let mut state = inner.lock();
    if state
        .machine
        .snapshot(id)
        .is_some_and(|row| row.revision >= revision && row.status == TransferStatus::Conflict)
        && let Some(item) = state.items.get_mut(&id)
        && !item.retired
        && item
            .stop
            .as_ref()
            .is_some_and(|sender| sender.subscribe().same_channel(&generation))
    {
        item.stop = None;
        if result.is_some() {
            item.conflict_version = result;
            state.machine.touch(id);
        }
    }
}

pub(super) enum PathOrRemote {
    Local(TransferLocalPath),
    Remote(Arc<dyn SftpPort>, String),
}

impl Files {
    /// Apply a choice to a file waiting at a name conflict.
    ///
    /// # Errors
    /// The row changed, its destination is busy, or its partial copy could
    /// not be cleaned up before changing the destination or skipping it.
    pub async fn resolve_conflict(
        &self,
        id: u64,
        revision: u64,
        choice: ConflictChoice,
        prompter: Arc<dyn Prompter>,
    ) -> Result<(), FilesError> {
        let (target, hint, key, name) = {
            let mut state = self.inner.lock();
            let snapshot = state.machine.snapshot(id).ok_or(FilesError::NoTransfer)?;
            if snapshot.status != TransferStatus::Conflict
                || snapshot.revision != revision
                || state.cleaning.contains(&id)
            {
                return Err(FilesError::Transition(TransferTransitionError::Illegal {
                    from: snapshot.status,
                    action: "resolve a changed or busy conflict",
                }));
            }
            let item = state.items.get(&id).ok_or(FilesError::NoTransfer)?;
            if item.retired {
                return Err(FilesError::NoSession);
            }
            let data = (
                item.target.clone(),
                item.last.clone(),
                item.key.clone(),
                original_copy_name(item).to_owned(),
            );
            state.cleaning.insert(id);
            state.conflict_preparing.insert(id);
            state.machine.touch(id);
            data
        };
        let mut preparation = ConflictPreparation {
            inner: &self.inner,
            id,
            active: true,
        };
        let result = self
            .prepare_conflict_choice(&target, &name, choice, hint.as_ref())
            .await;
        let result = {
            let mut state = self.inner.lock();
            if preparation.finish(&mut state) {
                Err(SftpError::Cancelled.into())
            } else {
                result.and_then(|next| {
                    apply_conflict_choice(&self.inner, &mut state, id, &key, choice, next, prompter)
                })
            }
        };
        pump(&self.inner);
        result
    }

    async fn prepare_conflict_choice(
        &self,
        target: &QueuedTarget,
        name: &str,
        choice: ConflictChoice,
        hint: Option<&Arc<dyn SftpPort>>,
    ) -> Result<Option<String>, FilesError> {
        let new_name = if choice == ConflictChoice::KeepBoth {
            Some(next_copy_name(&self.inner, target, name, hint).await?)
        } else {
            None
        };
        if choice != ConflictChoice::Replace
            && let Some(target) = target.remote()
        {
            match discard_target(&self.inner, target, hint).await {
                Discarded::Done => {}
                Discarded::Unreachable => return Err(SftpError::Closed.into()),
                Discarded::Failed(error) => return Err(SftpError::Server(error).into()),
            }
        }
        Ok(new_name)
    }
}

fn configure_remote_conflict(
    target: &mut Target,
    name: Option<&str>,
    prompter: Arc<dyn Prompter>,
    approval: Option<FileVersion>,
    overwrite: bool,
) -> (String, String) {
    if let Some(origin) = &mut target.origin {
        origin.prompter = Arc::clone(&prompter);
    }
    target.prompter = prompter;
    target.approval = approval;
    match &mut target.job {
        TransferJob::Download(job) => {
            if let Some(name) = name {
                job.local.set_file_name(name);
            }
            job.overwrite = overwrite;
            let label = job.local.display().to_string();
            (label.clone(), target_key(&label))
        }
        TransferJob::Upload(job) => {
            if let Some(name) = name {
                job.remote = remote_join(remote_parent(&job.remote).unwrap_or("."), name);
            }
            job.overwrite = overwrite;
            (job.remote.clone(), remote_key(&target.host, &job.remote))
        }
        TransferJob::Copy(job) => {
            if let Some(name) = name {
                job.to = remote_join(remote_parent(&job.to).unwrap_or("."), name);
            }
            job.overwrite = overwrite;
            (
                format!("{}:{}", target.host, job.to),
                remote_key(&target.host, &job.to),
            )
        }
    }
}

fn apply_conflict_choice(
    inner: &Arc<Inner>,
    state: &mut State,
    id: u64,
    old_key: &str,
    choice: ConflictChoice,
    name: Option<String>,
    prompter: Arc<dyn Prompter>,
) -> Result<(), FilesError> {
    if choice == ConflictChoice::Skip {
        state.machine.skip_conflict(id)?;
        signal(state, id);
        release_key(state, old_key, id);
        if let Some(Item {
            target: QueuedTarget::Directory(handle),
            ..
        }) = state.items.get_mut(&id)
            && let Some(handle) = handle.take()
        {
            state.cleaning.insert(id);
            discard_directory(inner, id, handle);
        }
        return Ok(());
    }
    let item = state.items.get(&id).ok_or(FilesError::NoTransfer)?;
    if item.retired {
        return Err(FilesError::NoSession);
    }
    let mut target = item.target.clone();
    let overwrite = choice == ConflictChoice::Replace;
    let approval = if overwrite {
        Some(item.conflict_version.ok_or_else(|| {
            SftpError::Server(
                "The destination cannot be verified for replacement. Choose Keep both or Skip."
                    .into(),
            )
        })?)
    } else {
        None
    };
    let (destination, key) = match &mut target {
        QueuedTarget::Project(ProjectTransfer::Download(project)) => {
            if let Some(name) = &name {
                project.destination.set_file_name(name);
            }
            project.approval = approval;
            let label = project.destination.display().to_string();
            (label.clone(), target_key(&label))
        }
        QueuedTarget::Remote(target) => {
            configure_remote_conflict(target, name.as_deref(), prompter, approval, overwrite)
        }
        QueuedTarget::Directory(Some(handle)) => {
            let name = name.as_ref().ok_or(FilesError::NoTransfer)?;
            let destination = if handle.destination_host().is_some() {
                remote_join(remote_parent(&item.destination).unwrap_or("."), name)
            } else {
                Path::new(&item.destination)
                    .with_file_name(name)
                    .display()
                    .to_string()
            };
            if let Some(next) = handle.with_prompter(prompter) {
                *handle = next;
            }
            let key = format!("directory/{}/{destination}", item.session);
            (destination, key)
        }
        QueuedTarget::Finished(_)
        | QueuedTarget::Project(ProjectTransfer::Upload { .. })
        | QueuedTarget::Directory(None) => {
            return Err(FilesError::NoTransfer);
        }
    };
    if key != old_key && state.writing.contains_key(&key) {
        return Err(FilesError::Busy(key));
    }
    check_source(state, Some(id), &target, &key)?;
    state.machine.resolve_conflict(id)?;
    signal(state, id);
    if let Some(target) = target.remote() {
        state.refused.retain(|r| !target.uses(&r.login));
    }
    release_key(state, old_key, id);
    state.writing.insert(key.clone(), id);
    state.take_seq += 1;
    supersede(state, &key, id);
    let item = state.items.get_mut(&id).ok_or(FilesError::NoTransfer)?;
    item.target = target;
    item.key = key;
    item.taken = state.take_seq;
    item.destination = destination;
    if let Some(name) = name {
        if matches!(item.target, QueuedTarget::Directory(_)) {
            item.directory_name = Some(name);
        } else {
            item.name = name;
        }
        item.ran = false;
        item.last = None;
        item.progress_tx.send_replace(TransferProgress::default());
    }
    item.resume = None;
    item.conflict_version = None;
    item.note = None;
    Ok(())
}

struct ConflictPreparation<'a> {
    inner: &'a Arc<Inner>,
    id: u64,
    active: bool,
}

impl ConflictPreparation<'_> {
    fn finish(&mut self, state: &mut State) -> bool {
        state.cleaning.remove(&self.id);
        state.machine.touch(self.id);
        self.active = false;
        state.conflict_preparing.remove(&self.id);
        let cancelled = state.machine.status(self.id) == Some(TransferStatus::Cancelled);
        if cancelled {
            if let Some(Item {
                target: QueuedTarget::Directory(handle),
                ..
            }) = state.items.get_mut(&self.id)
                && let Some(handle) = handle.take()
            {
                state.cleaning.insert(self.id);
                discard_directory(self.inner, self.id, handle);
            }
            if let Some((target, key, hint)) = take_for_discard(state, self.id) {
                let inner = Arc::clone(self.inner);
                let id = self.id;
                tokio::spawn(async move {
                    discard_and_report(&inner, id, &target, &key, hint.as_ref()).await;
                    pump(&inner);
                });
            }
        }
        cancelled
    }
}

impl Drop for ConflictPreparation<'_> {
    fn drop(&mut self) {
        if self.active {
            let inner = self.inner;
            self.finish(&mut inner.lock());
            pump(inner);
        }
    }
}

fn original_copy_name(item: &Item) -> &str {
    match &item.target {
        QueuedTarget::Project(ProjectTransfer::Download(project)) => &project.path,
        QueuedTarget::Remote(target) => match &target.job {
            TransferJob::Download(job) => job.remote.rsplit('/').next().unwrap_or(&item.name),
            TransferJob::Upload(job) => job
                .local
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&item.name),
            TransferJob::Copy(job) => job.from.rsplit('/').next().unwrap_or(&item.name),
        },
        QueuedTarget::Finished(_)
        | QueuedTarget::Project(ProjectTransfer::Upload { .. })
        | QueuedTarget::Directory(_) => &item.name,
    }
}

async fn next_copy_name(
    inner: &Arc<Inner>,
    target: &QueuedTarget,
    name: &str,
    hint: Option<&Arc<dyn SftpPort>>,
) -> Result<String, FilesError> {
    let mut remote = None;
    let (taken, validate, os): (HashSet<_>, ValidateName, _) = match target {
        QueuedTarget::Project(ProjectTransfer::Download(project)) => (
            local_names(&project.destination).await?,
            tauminus_domain::native_transfer_name,
            LocalOs::current(),
        ),
        QueuedTarget::Remote(target) => match &target.job {
            TransferJob::Download(job) => (
                local_names(&job.local).await?,
                local_name,
                LocalOs::current(),
            ),
            job @ (TransferJob::Upload(_) | TransferJob::Copy(_)) => {
                let (path, validate): (&str, ValidateName) = match job {
                    TransferJob::Upload(job) => {
                        (&job.remote, tauminus_domain::native_transfer_name)
                    }
                    TransferJob::Copy(job) => (&job.to, local_name),
                    TransferJob::Download(_) => unreachable!(),
                };
                let parent = remote_parent(path).unwrap_or(".");
                let (taken, session) = remote_names(inner, target, parent, hint).await?;
                remote = Some((parent, session));
                (taken, validate, LocalOs::Unix)
            }
        },
        QueuedTarget::Directory(Some(handle)) => {
            let local = handle.destination_host().is_none();
            (
                handle.sibling_names().await?.into_iter().collect(),
                tauminus_domain::native_transfer_name,
                if local {
                    LocalOs::current()
                } else {
                    LocalOs::Unix
                },
            )
        }
        QueuedTarget::Finished(_)
        | QueuedTarget::Project(ProjectTransfer::Upload { .. })
        | QueuedTarget::Directory(None) => {
            return Err(FilesError::NoTransfer);
        }
    };
    let lower = name.to_ascii_lowercase();
    let extension_at = if matches!(target, QueuedTarget::Directory(_)) {
        name.len()
    } else {
        [".tar.gz", ".tar.bz2", ".tar.xz", ".tar.zst"]
            .into_iter()
            .find(|extension| lower.ends_with(extension))
            .map(|extension| name.len() - extension.len())
            .or_else(|| name.rfind('.'))
            .filter(|&dot| dot != 0)
            .unwrap_or(name.len())
    };
    let (stem, extension) = name.split_at(extension_at);
    for count in 1..=100_001 {
        let candidate = format!("{stem} ({count}){extension}");
        if taken.contains(&candidate) {
            continue;
        }
        let candidate = checked_component(&candidate, validate, os)?;
        let occupied = if let Some((parent, sftp)) = &remote {
            sftp.snapshot_metadata(&remote_join(parent, &candidate))
                .await?
                .is_some()
        } else {
            match target {
                QueuedTarget::Project(ProjectTransfer::Download(project)) => {
                    local_sibling_exists(&project.destination, &candidate).await?
                }
                QueuedTarget::Remote(target) => match &target.job {
                    TransferJob::Download(job) => {
                        local_sibling_exists(&job.local, &candidate).await?
                    }
                    _ => return Err(FilesError::NoTransfer),
                },
                QueuedTarget::Directory(Some(handle)) => handle.sibling_exists(&candidate).await?,
                _ => return Err(FilesError::NoTransfer),
            }
        };
        if !occupied {
            return Ok(candidate);
        }
    }
    Err(SftpError::Server("No available copy name".into()).into())
}

async fn local_sibling_exists(path: &Path, name: &str) -> Result<bool, SftpError> {
    match tokio::fs::symlink_metadata(path.with_file_name(name)).await {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

async fn local_names(path: &Path) -> Result<HashSet<String>, SftpError> {
    let parent = path
        .parent()
        .ok_or_else(|| SftpError::Server("Missing destination folder".into()))?;
    let mut entries = tokio::fs::read_dir(parent).await?;
    let mut names = HashSet::new();
    while let Some(entry) = entries.next_entry().await? {
        if names.len() >= 100_000 {
            return Err(SftpError::TooMany(100_000));
        }
        if let Ok(name) = entry.file_name().into_string() {
            names.insert(name);
        }
    }
    Ok(names)
}

async fn remote_names(
    inner: &Arc<Inner>,
    target: &Target,
    parent: &str,
    hint: Option<&Arc<dyn SftpPort>>,
) -> Result<(HashSet<String>, Arc<dyn SftpPort>), SftpError> {
    if let Some(sftp) = hint {
        match sftp.list(parent).await {
            Ok(entries) => {
                return Ok((
                    entries.into_iter().map(|entry| entry.name).collect(),
                    Arc::clone(sftp),
                ));
            }
            Err(SftpError::Closed) => {}
            Err(error) => return Err(error),
        }
    }
    let connection = inner
        .connections
        .live(&target.login)
        .ok_or(SftpError::Closed)?;
    let sftp = connection
        .open_sftp()
        .await
        .map_err(|error| SftpError::Server(error.to_string()))?;
    let names = sftp
        .list(parent)
        .await?
        .into_iter()
        .map(|entry| entry.name)
        .collect();
    Ok((names, sftp))
}
