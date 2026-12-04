// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Project file operations over a unified host filesystem port (ADR 0041,
//! ADR 0010, spec 11).
//!
//! One use case serves both This computer (`LocalProjectFs`) and saved SSH
//! hosts (`SftpProjectFs`). Every path is confined inside the project's
//! canonical root before any I/O; file tree operations include create, rename,
//! move and copy, and deliberately expose no delete operation (`11-R4`).

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use sha2::{Digest, Sha256};
use tauminus_domain::project_files::{
    BINARY_WINDOW, EntryNameError, FileEncoding, LineEnding, MAX_EDIT_BYTES, MAX_READ_ONLY_BYTES,
    RANGE_BYTES, SizeClass, classify_size, compare_entries, detect_and_normalize_line_endings,
    is_binary_prefix, is_binary_whole, is_private_key, preserve_mode, resolve_lexical,
    restore_line_endings, sanitize_display_name, staged_file_name, validate_entry_name,
};
use tauminus_domain::{HostPath, HostRef, OsFamily, PathError};
use thiserror::Error;
use zeroize::Zeroize as _;

use crate::ports::{
    EntryKind, FileCodec, FsError, FsStat, HostFs, ProjectFs, ProjectReadHandle, ProjectStage,
    PublishTarget, RemoteEntry,
};

/// Identifies the project root and host that confines a file operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectScope {
    pub host: HostRef,
    pub root: HostPath,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ProjectFilesError {
    #[error("path escapes the project root")]
    EscapesRoot,
    #[error("invalid path: {0}")]
    InvalidPath(#[from] PathError),
    #[error("invalid name: {0}")]
    InvalidName(#[from] EntryNameError),
    #[error("encoding error: {0}")]
    Encoding(String),
    #[error("file exceeds the 10 MiB editing limit")]
    TooLargeToEdit,
    #[error("file exceeds the 100 MiB reading limit")]
    TooLargeToRead,
    #[error("cannot open a private key in the editor")]
    PrivateKey,
    #[error("cannot read binary file as text")]
    BinaryFile,
    #[error("cannot replace a directory or merge into an existing directory")]
    IsADirectory,
    #[error(transparent)]
    Fs(FsError),
    #[error("{primary}; staged file may remain at {staged_path}: {cleanup}")]
    CleanupFailed {
        #[source]
        primary: Box<Self>,
        staged_path: String,
        cleanup: FsError,
    },
}

impl From<FsError> for ProjectFilesError {
    fn from(error: FsError) -> Self {
        match error {
            FsError::EscapesRoot => Self::EscapesRoot,
            error => Self::Fs(error),
        }
    }
}

/// One directory entry prepared for the view.
///
/// `display_name` is sanitized of control and bidi characters; `raw_name` is
/// the exact host component used only to address entries on that host (never
/// as a local path component without `tauminus_domain::local_name`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsEntry {
    pub raw_name: String,
    pub display_name: String,
    pub kind: EntryKind,
    pub size: u64,
    pub modified: Option<u64>,
    pub mode: Option<u32>,
    pub uid: Option<u32>,
    pub gid: Option<u32>,
    pub owner: Option<String>,
    pub group: Option<String>,
    pub size_class: Option<SizeClass>,
}

impl FsEntry {
    fn from_remote(entry: RemoteEntry) -> Self {
        let display_name = sanitize_display_name(&entry.name);
        let size_class = (entry.kind == EntryKind::File).then(|| classify_size(entry.size));
        Self {
            raw_name: entry.name,
            display_name,
            kind: entry.kind,
            size: entry.size,
            modified: entry.modified,
            mode: entry.mode,
            uid: entry.uid,
            gid: entry.gid,
            owner: entry.owner,
            group: entry.group,
            size_class,
        }
    }
}

/// Directory listing confined to a project root, sorted folders-first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectListing {
    pub path: String,
    pub entries: Vec<FsEntry>,
}

/// Why a file returned metadata only instead of text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataReason {
    TooLarge,
    Binary,
    PrivateKey,
    NotRegularFile,
}

/// Result of [`ProjectFiles::read`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOutcome {
    /// Editable text up to 10 MiB, normalized to LF for the editor.
    Text {
        entry: FsEntry,
        /// UTF-8 bytes of the LF-normalized text, sent over a raw IPC Channel.
        bytes: Vec<u8>,
        encoding: FileEncoding,
        bom: bool,
        line_ending: LineEnding,
        mixed_line_endings: bool,
        /// SHA-256 hex digest of the raw bytes as stored on the host.
        sha256: String,
    },
    /// Over 10 MiB and up to 100 MiB: open read-only by 1 MiB ranges.
    ReadOnlyRange { entry: FsEntry, range_size: u64 },
    /// Over 100 MiB, binary, private key, or non-regular file: metadata only.
    MetadataOnly {
        entry: FsEntry,
        reason: MetadataReason,
    },
}

/// Result of [`ProjectFiles::read_range`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RangeOutcome {
    pub entry: FsEntry,
    pub offset: u64,
    pub bytes: Vec<u8>,
    pub eof: bool,
}

/// Options for [`ProjectFiles::write`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOptions {
    pub encoding: FileEncoding,
    pub bom: bool,
    pub line_ending: LineEnding,
    /// `true` replaces an existing target atomically (or returns
    /// `FsError::CannotReplace`); `false` refuses to overwrite (Save as).
    pub replace: bool,
}

impl Default for WriteOptions {
    fn default() -> Self {
        Self {
            encoding: FileEncoding::Utf8,
            bom: false,
            line_ending: LineEnding::Lf,
            replace: true,
        }
    }
}

/// Result of [`ProjectFiles::write`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteOutcome {
    pub entry: FsEntry,
    pub sha256: String,
    pub bytes_written: u64,
}

/// Kind of entry to create in [`ProjectFiles::create`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CreateKind {
    File,
    Dir,
}

/// Unified project file use case for local and remote hosts.
pub struct ProjectFiles {
    hosts: Arc<dyn HostFs>,
    codec: Arc<dyn FileCodec>,
    nonce: AtomicU64,
}

impl std::fmt::Debug for ProjectFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectFiles").finish_non_exhaustive()
    }
}

/// A separate capability for passive readers; writes are not exposed by its IPC consumer.
struct LiveFiles(Arc<dyn HostFs>);
impl HostFs for LiveFiles {
    fn open<'a>(
        &'a self,
        host: &'a HostRef,
    ) -> crate::ports::BoxFuture<'a, Result<Arc<dyn ProjectFs>, FsError>> {
        self.0.open_live(host)
    }
}

impl ProjectFiles {
    #[must_use]
    pub fn new(hosts: Arc<dyn HostFs>, codec: Arc<dyn FileCodec>) -> Self {
        Self {
            hosts,
            codec,
            nonce: AtomicU64::new(0),
        }
    }

    /// Passive Inspector reads cannot authenticate or create a saved-host connection.
    #[must_use]
    pub fn live_only(&self) -> Self {
        Self::new(
            Arc::new(LiveFiles(Arc::clone(&self.hosts))),
            Arc::clone(&self.codec),
        )
    }

    /// A local Reveal selects the entry itself (including a symlink), after
    /// verifying its parent through the anchored project capability. Never follows
    /// the final component and never returns a remote path for the OS opener.
    pub async fn reveal_path(
        &self,
        scope: &ProjectScope,
        path: &str,
    ) -> Result<HostPath, ProjectFilesError> {
        if scope.host != HostRef::Local {
            return Err(FsError::Unsupported("Reveal works on This computer only".into()).into());
        }
        let fs = self.open_root(scope).await?;
        let (root, lexical) = prepare_root_and_lexical(fs.as_ref(), &scope.root, path).await?;
        if lexical == root {
            fs.lstat(root.as_str()).await?;
            return Ok(root);
        }
        let (parent, name) = split_parent_and_name(&lexical)?;
        let parent = parse_host_path(fs.family(), &fs.canonicalize(&parent).await?)?;
        if !parent.within(&root) {
            return Err(ProjectFilesError::EscapesRoot);
        }
        let path = parse_host_path(fs.family(), &join_child(&parent, name))?;
        fs.lstat(path.as_str()).await?;
        Ok(path)
    }

    /// Explicit link activation resolves only a target inside the anchored project.
    /// Returning its canonical relative path lets the tree reveal the real directory
    /// rather than recursively expanding aliases (and therefore symlink loops).
    pub async fn link_target(
        &self,
        scope: &ProjectScope,
        path: &str,
    ) -> Result<(String, bool), ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let (root, lexical) = prepare_root_and_lexical(fs.as_ref(), &scope.root, path).await?;
        let resolved = parse_host_path(fs.family(), &fs.canonicalize(lexical.as_str()).await?)?;
        if !resolved.within(&root) {
            return Err(ProjectFilesError::EscapesRoot);
        }
        let entry = fs.stat(resolved.as_str()).await?;
        let relative = resolved
            .as_str()
            .get(root.as_str().trim_end_matches('/').len()..)
            .ok_or(ProjectFilesError::EscapesRoot)?
            .trim_start_matches('/')
            .to_owned();
        Ok((relative, entry.entry.kind == EntryKind::Dir))
    }

    fn next_nonce(&self) -> u64 {
        RandomState::new().hash_one(self.nonce.fetch_add(1, Ordering::Relaxed))
    }

    async fn open_root(
        &self,
        scope: &ProjectScope,
    ) -> Result<Arc<dyn ProjectFs>, ProjectFilesError> {
        let fs = self.hosts.open(&scope.host).await?;
        Ok(fs.bind_root(scope.root.as_str()).await?)
    }

    /// Lists a folder inside the project root, sorted folders-first.
    pub async fn list(
        &self,
        scope: &ProjectScope,
        path: &str,
    ) -> Result<ProjectListing, ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let (_, resolved) = confine_existing(fs.as_ref(), &scope.root, path).await?;
        let mut entries: Vec<FsEntry> = fs
            .list(resolved.as_str())
            .await?
            .into_iter()
            .map(FsEntry::from_remote)
            .collect();
        entries.sort_by(|a, b| {
            compare_entries(
                a.kind == EntryKind::Dir,
                &a.display_name,
                b.kind == EntryKind::Dir,
                &b.display_name,
            )
        });
        Ok(ProjectListing {
            path: resolved.as_str().to_owned(),
            entries,
        })
    }

    /// Stats one path inside the project root (follows links; broken links
    /// inside the root return their own `lstat`).
    pub async fn stat(
        &self,
        scope: &ProjectScope,
        path: &str,
    ) -> Result<FsEntry, ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let (canonical_root, lexical) =
            prepare_root_and_lexical(fs.as_ref(), &scope.root, path).await?;
        match fs.canonicalize(lexical.as_str()).await {
            Ok(raw) => {
                let resolved = parse_host_path(fs.family(), &raw)?;
                if !resolved.within(&canonical_root) {
                    return Err(ProjectFilesError::EscapesRoot);
                }
                let stat = fs.stat(resolved.as_str()).await?;
                Ok(FsEntry::from_remote(stat.entry))
            }
            Err(FsError::NotFound(_)) => {
                // Broken symlink inside the project root: verify parent is inside root.
                let (parent, name) = split_parent_and_name(&lexical)?;
                let parent_canon = parse_host_path(fs.family(), &fs.canonicalize(&parent).await?)?;
                if !parent_canon.within(&canonical_root) {
                    return Err(ProjectFilesError::EscapesRoot);
                }
                let joined = join_child(&parent_canon, name);
                let lstat = fs.lstat(&joined).await?;
                Ok(FsEntry::from_remote(lstat.entry))
            }
            Err(err) => Err(err.into()),
        }
    }

    /// Backend-only exact bytes for a bounded comparison. One anchored handle
    /// prevents path replacements from redirecting reads; previews must classify
    /// the returned bytes before crossing IPC.
    /// The owner executable bit is unknown if absent or changed during the read.
    pub(crate) async fn comparison_snapshot(
        &self,
        scope: &ProjectScope,
        path: &str,
        max: usize,
        budget: &mut usize,
    ) -> Result<(Vec<u8>, Option<bool>), ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let (original, resolved) = confine_existing(fs.as_ref(), &scope.root, path).await?;
        if fs.lstat(original.as_str()).await?.entry.kind != EntryKind::File {
            return Err(FsError::NotAFile(path.into()).into());
        }
        let handle = fs.open_read(resolved.as_str()).await?;
        let result = async {
            let stat = handle.stat().await?;
            if stat.entry.kind != EntryKind::File {
                return Err(ProjectFilesError::Fs(FsError::NotAFile(path.into())));
            }
            let size = stat
                .known_size
                .ok_or_else(|| FsError::Io("Comparison size is unknown".into()))?;
            if size > u64::try_from(max).unwrap_or(u64::MAX) {
                return Err(ProjectFilesError::TooLargeToEdit);
            }
            let requested = usize::try_from(size).map_err(|_| ProjectFilesError::TooLargeToEdit)?;
            *budget = budget
                .checked_sub(requested)
                .ok_or(ProjectFilesError::TooLargeToEdit)?;
            let bytes = handle.read_at(0, size).await?;
            let after = handle.stat().await?;
            if after.known_size != Some(size) {
                return Err(ProjectFilesError::Fs(FsError::Io(
                    "File changed during comparison".into(),
                )));
            }
            if bytes.len() > max || u64::try_from(bytes.len()).unwrap_or(u64::MAX) != size {
                return Err(ProjectFilesError::Fs(FsError::Io(
                    "File changed during comparison".into(),
                )));
            }
            let executable = stat.entry.mode.map(|mode| mode & 0o100 != 0);
            let after_executable = after.entry.mode.map(|mode| mode & 0o100 != 0);
            Ok((bytes, executable.filter(|_| executable == after_executable)))
        }
        .await;
        let closed = handle.close().await;
        let bytes = result?;
        closed?;
        Ok(bytes)
    }

    /// Reads a file inside the project root according to ADR 0041's size,
    /// binary, private-key and encoding rules.
    pub async fn read(
        &self,
        scope: &ProjectScope,
        path: &str,
        forced_encoding: Option<FileEncoding>,
    ) -> Result<ReadOutcome, ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let (original, resolved) = confine_existing(fs.as_ref(), &scope.root, path).await?;
        let stat = fs.stat(resolved.as_str()).await?;
        if stat.entry.kind != EntryKind::File {
            return Ok(ReadOutcome::MetadataOnly {
                entry: FsEntry::from_remote(stat.entry),
                reason: MetadataReason::NotRegularFile,
            });
        }
        let handle = fs.open_read(resolved.as_str()).await?;
        let result = self
            .read_open(
                handle.as_ref(),
                original.file_name(),
                resolved.file_name(),
                forced_encoding,
            )
            .await;
        let closed = handle.close().await;
        result.and_then(|outcome| closed.map(|()| outcome).map_err(Into::into))
    }

    async fn read_open(
        &self,
        handle: &dyn ProjectReadHandle,
        original: Option<&str>,
        resolved: Option<&str>,
        forced_encoding: Option<FileEncoding>,
    ) -> Result<ReadOutcome, ProjectFilesError> {
        let (entry, content) = classify_open_file(handle, original, resolved).await?;
        let bytes = match content {
            OpenContent::Metadata(reason) => {
                return Ok(ReadOutcome::MetadataOnly { entry, reason });
            }
            OpenContent::Range => {
                return Ok(ReadOutcome::ReadOnlyRange {
                    entry,
                    range_size: RANGE_BYTES,
                });
            }
            OpenContent::Editable(bytes) => bytes,
        };
        let sha256 = sha256_hex(&bytes);
        let decoded = self
            .codec
            .decode(&bytes, forced_encoding)
            .map_err(ProjectFilesError::Encoding)?;
        let (normalized, endings) = detect_and_normalize_line_endings(&decoded.text);
        Ok(ReadOutcome::Text {
            entry,
            bytes: normalized.into_bytes(),
            encoding: decoded.encoding,
            bom: decoded.bom,
            line_ending: endings.ending,
            mixed_line_endings: endings.mixed,
            sha256,
        })
    }

    /// Reads one bounded range (at most 1 MiB) of a file up to 100 MiB
    /// inside the project root.
    pub async fn read_range(
        &self,
        scope: &ProjectScope,
        path: &str,
        offset: u64,
        len: u64,
    ) -> Result<RangeOutcome, ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let (original, resolved) = confine_existing(fs.as_ref(), &scope.root, path).await?;
        let pre_stat = fs.stat(resolved.as_str()).await?;
        if pre_stat.entry.kind == EntryKind::Dir {
            return Err(ProjectFilesError::IsADirectory);
        }
        if pre_stat.entry.kind != EntryKind::File {
            return Err(ProjectFilesError::Fs(FsError::NotAFile(
                resolved.as_str().to_owned(),
            )));
        }
        let handle = fs.open_read(resolved.as_str()).await?;
        let result = range_open(
            handle.as_ref(),
            original.file_name(),
            resolved.file_name(),
            offset,
            len,
        )
        .await;
        let closed = handle.close().await;
        result.and_then(|outcome| closed.map(|()| outcome).map_err(Into::into))
    }

    /// Writes text to a file inside the project root via a staged file beside
    /// the target and atomic rename-over (ADR 0041).
    pub async fn write(
        &self,
        scope: &ProjectScope,
        path: &str,
        lf_text: &str,
        options: WriteOptions,
    ) -> Result<WriteOutcome, ProjectFilesError> {
        let restored = restore_line_endings(lf_text, options.line_ending);
        let encoded = self
            .codec
            .encode(&restored, options.encoding, options.bom)
            .map_err(ProjectFilesError::Encoding)?;
        if encoded.len() as u64 > MAX_EDIT_BYTES {
            return Err(ProjectFilesError::TooLargeToEdit);
        }

        let fs = self.open_root(scope).await?;
        let mut target = confine_target(fs.as_ref(), &scope.root, path).await?;
        let original = target.file_name.clone();

        let mut existing = match fs.lstat(&target.full_path).await {
            Ok(stat) => Some(stat),
            Err(FsError::NotFound(_)) => None,
            Err(err) => return Err(err.into()),
        };

        if let Some(stat) = &existing {
            if stat.entry.kind == EntryKind::Dir {
                return Err(ProjectFilesError::IsADirectory);
            }
            if !options.replace {
                return Err(FsError::AlreadyExists(target.full_path).into());
            }
            if stat.entry.kind == EntryKind::Link {
                let (_, resolved) = confine_existing(fs.as_ref(), &scope.root, path).await?;
                let (parent, name) = split_parent_and_name(&resolved)?;
                target = ConfinedTarget {
                    parent: parse_host_path(fs.family(), &parent)?,
                    file_name: name.to_owned(),
                    full_path: resolved.as_str().to_owned(),
                };
                existing = Some(fs.lstat(&target.full_path).await?);
            }
        }

        if let Some(ref stat) = existing {
            if stat.entry.kind == EntryKind::Dir {
                return Err(ProjectFilesError::IsADirectory);
            }
            if stat.entry.kind != EntryKind::File {
                return Err(ProjectFilesError::Fs(FsError::NotAFile(
                    target.full_path.clone(),
                )));
            }
            ensure_editable_target(fs.as_ref(), &target, &original).await?;
            fs.probe_writable(&target.full_path).await?;
        }

        let mode = match (fs.family(), &scope.host, &existing) {
            (OsFamily::Windows, _, _) | (_, HostRef::Local, None) => None,
            (_, host, target) => {
                let default = if matches!(host, HostRef::Local) {
                    0o644
                } else {
                    0o600
                };
                Some(preserve_mode(
                    target.as_ref().and_then(|s| s.entry.mode),
                    None,
                    default,
                ))
            }
        };

        let staged_name = staged_file_name(&target.file_name, self.next_nonce());
        let staged_path = join_child(&target.parent, &staged_name);

        let stage = fs.write_staged(&staged_path, &encoded, mode).await?;
        if let Some(stat) = &existing {
            if let Err(primary) = ensure_editable_target(fs.as_ref(), &target, &original).await {
                return Err(discard_after_error(stage, staged_path, primary).await);
            }
            stage
                .publish_replace(&target.full_path, publish_target(stat))
                .await?;
        } else {
            stage.publish_no_replace(&target.full_path).await?;
        }

        let sha256 = sha256_hex(&encoded);
        let bytes_written = encoded.len() as u64;
        // ADR 0041 step 7: the rename already succeeded, so a failed post-stat
        // must not report the save as failed.
        let entry = match fs.stat(&target.full_path).await {
            Ok(final_stat) => FsEntry::from_remote(final_stat.entry),
            Err(_) => FsEntry::from_remote(RemoteEntry {
                name: target.file_name,
                kind: EntryKind::File,
                size: bytes_written,
                modified: None,
                mode: mode.map(|mode| mode & 0o777),
                uid: None,
                gid: None,
                owner: None,
                group: None,
            }),
        };
        Ok(WriteOutcome {
            entry,
            sha256,
            bytes_written,
        })
    }

    /// Creates a new empty file or directory inside the project root. Never
    /// overwrites an existing entry.
    pub async fn create(
        &self,
        scope: &ProjectScope,
        path: &str,
        kind: CreateKind,
    ) -> Result<FsEntry, ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let target = confine_target(fs.as_ref(), &scope.root, path).await?;
        let kind = match kind {
            CreateKind::File => {
                fs.create_empty_file(&target.full_path).await?;
                EntryKind::File
            }
            CreateKind::Dir => {
                fs.mkdir(&target.full_path).await?;
                EntryKind::Dir
            }
        };
        let entry = match fs.stat(&target.full_path).await {
            Ok(stat) => stat.entry,
            Err(_) => RemoteEntry {
                name: target.file_name,
                kind,
                size: 0,
                modified: None,
                mode: None,
                uid: None,
                gid: None,
                owner: None,
                group: None,
            },
        };
        Ok(FsEntry::from_remote(entry))
    }

    /// Renames or moves an entry inside the project root.
    ///
    /// Never replaces an existing file unless `replace` is true, and never
    /// replaces or merges into a directory (ADR 0041).
    pub async fn rename(
        &self,
        scope: &ProjectScope,
        from: &str,
        to: &str,
        replace: bool,
    ) -> Result<FsEntry, ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        // Confine `from`'s parent without dereferencing `from` itself so an
        // in-root symlink is renamed as a link rather than moving its target.
        let from_entry = confine_target(fs.as_ref(), &scope.root, from).await?;
        let target = confine_target(fs.as_ref(), &scope.root, to).await?;
        let source_stat = fs.lstat(&from_entry.full_path).await?;

        let existing_target = match fs.lstat(&target.full_path).await {
            Ok(stat) => Some(stat),
            Err(FsError::NotFound(_)) => None,
            Err(err) => return Err(err.into()),
        };

        if let Some(ref dst) = existing_target {
            if dst.entry.kind == EntryKind::Dir || source_stat.entry.kind == EntryKind::Dir {
                return Err(ProjectFilesError::IsADirectory);
            }
            if !replace {
                return Err(ProjectFilesError::Fs(FsError::AlreadyExists(
                    target.full_path.clone(),
                )));
            }
        }

        let outcome = if existing_target.is_some() {
            fs.rename_replace(&from_entry.full_path, &target.full_path)
                .await
        } else {
            fs.rename_no_replace(&from_entry.full_path, &target.full_path)
                .await
        };

        match outcome {
            Ok(()) => {}
            // Cross-filesystem move cannot atomically tie source removal to the
            // copied file, so refuse before publishing to avoid overwriting the
            // destination or deleting a concurrent save.
            Err(err) => return Err(err.into()),
        }

        let entry = match fs.lstat(&target.full_path).await {
            Ok(stat) => stat.entry,
            Err(_) => RemoteEntry {
                name: target.file_name,
                ..source_stat.entry
            },
        };
        Ok(FsEntry::from_remote(entry))
    }

    /// Copies a file or a directory without merging existing directories. The
    /// count includes only regular files successfully published. Refuse links
    /// during traversal so directory links cannot introduce cycles.
    pub async fn copy_tree(
        &self,
        scope: &ProjectScope,
        from: &str,
        to: &str,
        replace: bool,
    ) -> Result<u32, ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let source = confine_target(fs.as_ref(), &scope.root, from).await?;
        let target = confine_target(fs.as_ref(), &scope.root, to).await?;
        let source_path = parse_host_path(fs.family(), &source.full_path)?;
        let target_path = parse_host_path(fs.family(), &target.full_path)?;
        if target_path.within(&source_path) {
            return Err(FsError::Unsupported("cannot copy into the source".into()).into());
        }
        let kind = fs.lstat(&source.full_path).await?.entry.kind;
        if kind == EntryKind::File {
            self.copy(scope, from, to, replace).await?;
            return Ok(1);
        }
        if kind != EntryKind::Dir {
            return Err(
                FsError::Unsupported(format!("cannot copy link or special entry: {from}")).into(),
            );
        }
        if replace && fs.lstat(&target.full_path).await.is_ok() {
            return Err(ProjectFilesError::IsADirectory);
        }
        self.create(scope, to, CreateKind::Dir).await?;
        let mut pending = vec![(from.to_owned(), to.to_owned())];
        let mut copied = 0_u32;
        // Once the destination exists, report partial progress. In particular a
        // collision inside it must not be interpreted as a top-level conflict.
        let walk: Result<(), ProjectFilesError> = async {
            while let Some((src, dst)) = pending.pop() {
                for child in self.list(scope, &src).await?.entries {
                    validate_entry_name(&child.raw_name)?;
                    let child_src = format!("{src}/{}", child.raw_name);
                    let child_dst = format!("{dst}/{}", child.raw_name);
                    let leaf = confine_target(fs.as_ref(), &scope.root, &child_src).await?;
                    match fs.lstat(&leaf.full_path).await?.entry.kind {
                        EntryKind::Dir => {
                            self.create(scope, &child_dst, CreateKind::Dir).await?;
                            pending.push((child_src, child_dst));
                        }
                        EntryKind::File => {
                            self.copy(scope, &child_src, &child_dst, false).await?;
                            copied = copied
                                .checked_add(1)
                                .ok_or_else(|| FsError::Io("file count overflow".into()))?;
                        }
                        _ => {
                            return Err(FsError::Unsupported(format!(
                                "cannot copy link or special entry: {child_src}"
                            ))
                            .into());
                        }
                    }
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = walk {
            return Err(FsError::Io(format!(
                "copied {copied} files to {to} before stopping: {error}"
            ))
            .into());
        }
        Ok(copied)
    }

    /// Copies a regular file inside the project root by staging a 256 KiB
    /// chunked copy beside the destination and renaming into place (ADR 0041).
    pub async fn copy(
        &self,
        scope: &ProjectScope,
        from: &str,
        to: &str,
        replace: bool,
    ) -> Result<FsEntry, ProjectFilesError> {
        let fs = self.open_root(scope).await?;
        let (_, from_resolved) = confine_existing(fs.as_ref(), &scope.root, from).await?;
        let target = confine_target(fs.as_ref(), &scope.root, to).await?;

        let source_stat = fs.stat(from_resolved.as_str()).await?;
        if source_stat.entry.kind != EntryKind::File {
            return Err(ProjectFilesError::Fs(FsError::NotAFile(
                from_resolved.as_str().to_owned(),
            )));
        }

        let existing_target = match fs.lstat(&target.full_path).await {
            Ok(stat) => Some(stat),
            Err(FsError::NotFound(_)) => None,
            Err(err) => return Err(err.into()),
        };

        if let Some(ref dst) = existing_target {
            if dst.entry.kind == EntryKind::Dir {
                return Err(ProjectFilesError::IsADirectory);
            }
            if !replace {
                return Err(ProjectFilesError::Fs(FsError::AlreadyExists(
                    target.full_path.clone(),
                )));
            }
        }

        let default_mode = match scope.host {
            HostRef::Local => 0o644,
            HostRef::Saved(_) => 0o600,
        };
        let target_mode = existing_target
            .as_ref()
            .filter(|stat| stat.entry.kind == EntryKind::File)
            .and_then(|stat| stat.entry.mode);
        let mode = (fs.family() != OsFamily::Windows)
            .then(|| preserve_mode(target_mode, source_stat.entry.mode, default_mode));
        let staged_name = staged_file_name(&target.file_name, self.next_nonce());
        let staged_path = join_child(&target.parent, &staged_name);

        let stage = fs
            .copy_to_staged(from_resolved.as_str(), &staged_path, mode)
            .await?;

        let staged_entry = stage.stat().entry.clone();
        if let Some(stat) = &existing_target {
            stage
                .publish_replace(&target.full_path, publish_target(stat))
                .await?;
        } else {
            stage.publish_no_replace(&target.full_path).await?;
        }

        let entry = match fs.stat(&target.full_path).await {
            Ok(stat) => stat.entry,
            Err(_) => RemoteEntry {
                name: target.file_name,
                mode: mode.map(|mode| mode & 0o777),
                ..staged_entry
            },
        };
        Ok(FsEntry::from_remote(entry))
    }
}

fn publish_target(stat: &FsStat) -> PublishTarget {
    PublishTarget {
        kind: stat.entry.kind,
        mode: stat
            .entry
            .mode
            .filter(|_| stat.entry.kind == EntryKind::File)
            .map(|mode| mode & 0o777),
    }
}

enum OpenContent {
    Metadata(MetadataReason),
    Range,
    Editable(Vec<u8>),
}

async fn discard_after_error(
    stage: Box<dyn ProjectStage>,
    staged_path: String,
    primary: ProjectFilesError,
) -> ProjectFilesError {
    match stage.discard().await {
        Ok(()) => primary,
        Err(cleanup) => ProjectFilesError::CleanupFailed {
            primary: Box::new(primary),
            staged_path,
            cleanup,
        },
    }
}

async fn ensure_editable_target(
    fs: &dyn ProjectFs,
    target: &ConfinedTarget,
    original: &str,
) -> Result<(), ProjectFilesError> {
    if is_private_key(original, &[]) || is_private_key(&target.file_name, &[]) {
        return Err(ProjectFilesError::PrivateKey);
    }
    let handle = fs.open_read(&target.full_path).await?;
    let classified =
        classify_open_file(handle.as_ref(), Some(original), Some(&target.file_name)).await;
    let closed = handle.close().await;
    match classified?.1 {
        OpenContent::Metadata(MetadataReason::PrivateKey) => Err(ProjectFilesError::PrivateKey),
        OpenContent::Metadata(MetadataReason::Binary) => Err(ProjectFilesError::BinaryFile),
        OpenContent::Metadata(MetadataReason::TooLarge) | OpenContent::Range => {
            Err(ProjectFilesError::TooLargeToEdit)
        }
        OpenContent::Metadata(MetadataReason::NotRegularFile) => {
            Err(FsError::NotAFile(target.full_path.clone()).into())
        }
        OpenContent::Editable(_) => Ok(closed?),
    }
}

async fn classify_open_file(
    handle: &dyn ProjectReadHandle,
    original: Option<&str>,
    resolved: Option<&str>,
) -> Result<(FsEntry, OpenContent), FsError> {
    let stat = handle.stat().await?;
    let mut entry = FsEntry::from_remote(stat.entry);
    if entry.kind != EntryKind::File {
        return Ok((entry, OpenContent::Metadata(MetadataReason::NotRegularFile)));
    }
    let size = stat
        .known_size
        .ok_or_else(|| FsError::Io("file size is unknown".into()))?;
    entry.size = size;
    entry.size_class = Some(classify_size(size));
    if [original, resolved, Some(entry.raw_name.as_str())]
        .into_iter()
        .flatten()
        .any(|name| is_private_key(name, &[]))
    {
        return Ok((entry, OpenContent::Metadata(MetadataReason::PrivateKey)));
    }
    if size > MAX_READ_ONLY_BYTES {
        return Ok((entry, OpenContent::Metadata(MetadataReason::TooLarge)));
    }

    // One read covers the complete sniff window and, for editable files, the
    // whole payload plus one byte to detect growth beyond the editing limit.
    let editable = size <= MAX_EDIT_BYTES;
    let limit = if editable {
        MAX_EDIT_BYTES + 1
    } else {
        BINARY_WINDOW as u64
    };
    let mut bytes = handle.read_at(0, limit).await?;
    if is_private_key(&entry.raw_name, &bytes) {
        bytes.zeroize();
        return Ok((entry, OpenContent::Metadata(MetadataReason::PrivateKey)));
    }
    let bytes_read = bytes.len() as u64;
    let whole = editable && bytes_read <= MAX_EDIT_BYTES;
    if whole && bytes_read != size {
        return Err(FsError::Io("file size changed during read".into()));
    }
    if if whole {
        is_binary_whole(&bytes)
    } else {
        is_binary_prefix(&bytes)
    } {
        return Ok((entry, OpenContent::Metadata(MetadataReason::Binary)));
    }
    if whole {
        return Ok((entry, OpenContent::Editable(bytes)));
    }
    if editable {
        let refreshed = handle.stat().await?;
        let refreshed_size = refreshed
            .known_size
            .ok_or_else(|| FsError::Io("file size is unknown".into()))?;
        entry.size = refreshed_size.max(bytes_read);
        entry.modified = refreshed.entry.modified;
        entry.size_class = Some(classify_size(entry.size));
        if entry.size > MAX_READ_ONLY_BYTES {
            return Ok((entry, OpenContent::Metadata(MetadataReason::TooLarge)));
        }
    }
    Ok((entry, OpenContent::Range))
}

async fn range_open(
    handle: &dyn ProjectReadHandle,
    original: Option<&str>,
    resolved: Option<&str>,
    offset: u64,
    len: u64,
) -> Result<RangeOutcome, ProjectFilesError> {
    let (entry, content) = classify_open_file(handle, original, resolved).await?;
    let count = len.min(RANGE_BYTES).min(entry.size.saturating_sub(offset));
    let bytes = match content {
        OpenContent::Metadata(reason) => {
            return Err(match reason {
                MetadataReason::TooLarge => ProjectFilesError::TooLargeToRead,
                MetadataReason::PrivateKey => ProjectFilesError::PrivateKey,
                MetadataReason::Binary => ProjectFilesError::BinaryFile,
                MetadataReason::NotRegularFile => FsError::NotAFile(entry.raw_name).into(),
            });
        }
        OpenContent::Editable(data) => {
            let start = usize::try_from(offset.min(entry.size)).unwrap_or(data.len());
            let count = usize::try_from(count).unwrap_or(0);
            data[start..start + count].to_vec()
        }
        OpenContent::Range if count == 0 => Vec::new(),
        OpenContent::Range => {
            let bytes = handle.read_at(offset, count).await?;
            let after = handle.stat().await?;
            if after.known_size != Some(entry.size) || after.entry.modified != entry.modified {
                return Err(FsError::Io("file changed during range read".into()).into());
            }
            let received = bytes.len() as u64;
            if received < count
                && after
                    .known_size
                    .is_some_and(|size| offset.saturating_add(received) < size)
            {
                return Err(FsError::Io("incomplete range read".into()).into());
            }
            bytes
        }
    };
    let eof =
        offset.saturating_add(bytes.len() as u64) >= entry.size || (bytes.len() as u64) < count;
    Ok(RangeOutcome {
        entry,
        offset,
        bytes,
        eof,
    })
}

struct ConfinedTarget {
    parent: HostPath,
    file_name: String,
    full_path: String,
}

async fn prepare_root_and_lexical(
    fs: &dyn ProjectFs,
    root: &HostPath,
    input: &str,
) -> Result<(HostPath, HostPath), ProjectFilesError> {
    let lexical = resolve_lexical(root, input).map_err(|err| match err {
        PathError::Parent => ProjectFilesError::EscapesRoot,
        other => ProjectFilesError::InvalidPath(other),
    })?;
    let raw_root = fs.canonicalize(root.as_str()).await?;
    let canonical_root = parse_host_path(fs.family(), &raw_root)?;
    Ok((canonical_root, lexical))
}

async fn confine_existing(
    fs: &dyn ProjectFs,
    root: &HostPath,
    input: &str,
) -> Result<(HostPath, HostPath), ProjectFilesError> {
    let (canonical_root, lexical) = prepare_root_and_lexical(fs, root, input).await?;
    let raw = fs.canonicalize(lexical.as_str()).await?;
    let resolved = parse_host_path(fs.family(), &raw)?;
    if !resolved.within(&canonical_root) {
        return Err(ProjectFilesError::EscapesRoot);
    }
    Ok((lexical, resolved))
}

async fn confine_target(
    fs: &dyn ProjectFs,
    root: &HostPath,
    input: &str,
) -> Result<ConfinedTarget, ProjectFilesError> {
    let (canonical_root, lexical) = prepare_root_and_lexical(fs, root, input).await?;
    let (parent_lex, name) = split_parent_and_name(&lexical)?;
    validate_entry_name(name)?;
    let raw_parent = fs.canonicalize(&parent_lex).await?;
    let parent = parse_host_path(fs.family(), &raw_parent)?;
    if !parent.within(&canonical_root) {
        return Err(ProjectFilesError::EscapesRoot);
    }
    let full_path = join_child(&parent, name);
    // If the leaf itself already exists as a symlink, verify its target also
    // stays inside the project root so writes/renames cannot follow it out.
    if let Ok(stat) = fs.lstat(&full_path).await
        && stat.entry.kind == EntryKind::Link
    {
        match fs.canonicalize(&full_path).await {
            Ok(raw_leaf) if !parse_host_path(fs.family(), &raw_leaf)?.within(&canonical_root) => {
                return Err(ProjectFilesError::EscapesRoot);
            }
            Ok(_) | Err(FsError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(ConfinedTarget {
        parent,
        file_name: name.to_owned(),
        full_path,
    })
}

fn parse_host_path(family: OsFamily, raw: &str) -> Result<HostPath, ProjectFilesError> {
    // Strip Windows extended-length prefix `\\?\` returned by `std::fs::canonicalize`.
    let cleaned = if family == OsFamily::Windows {
        raw.strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_owned))
            .unwrap_or_else(|| raw.to_owned())
    } else {
        raw.to_owned()
    };
    HostPath::parse(family, &cleaned).map_err(ProjectFilesError::InvalidPath)
}

fn split_parent_and_name(path: &HostPath) -> Result<(String, &str), ProjectFilesError> {
    let name = path.file_name().ok_or(ProjectFilesError::EscapesRoot)?;
    let text = path.as_str();
    let sep = match path.family() {
        OsFamily::Posix => '/',
        OsFamily::Windows => '\\',
    };
    let parent = match text.rfind(sep) {
        Some(0) => "/".to_owned(),
        Some(idx) => {
            let prefix = &text[..idx];
            if path.family() == OsFamily::Windows && prefix.len() == 2 && prefix.ends_with(':') {
                format!("{prefix}\\")
            } else {
                prefix.to_owned()
            }
        }
        None => return Err(ProjectFilesError::EscapesRoot),
    };
    Ok((parent, name))
}

fn join_child(parent: &HostPath, child: &str) -> String {
    let sep = match parent.family() {
        OsFamily::Posix => '/',
        OsFamily::Windows => '\\',
    };
    let base = parent.as_str();
    if base.ends_with(sep) {
        format!("{base}{child}")
    } else {
        format!("{base}{sep}{child}")
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Shared contract test helpers callable against any [`ProjectFs`]
/// implementation (both `LocalProjectFs` and `SftpProjectFs`).
#[cfg(any(test, feature = "testing"))]
pub mod contract;

#[cfg(test)]
mod tests;
