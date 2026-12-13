// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::{self, OpenOptions};
use std::io::{self, Read as _, Write as _};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt as _, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::{ExecError, ExecRequest, GitReadSnapshot, PathPin, inspect_file, open_pinned_file};
use tauminus_app::ports::{MAX_GIT_INDEX_SNAPSHOT_BYTES, sha256_hex};

/// Owns the private Git directory through command exit and cancellation.
pub(super) struct GitSnapshotDir(PathBuf);

impl Drop for GitSnapshotDir {
    fn drop(&mut self) {
        #[cfg(windows)]
        make_private_files_writable(&self.0);
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl GitSnapshotDir {
    pub(super) fn prepare(
        policy: &GitReadSnapshot,
        argv: &mut [String],
    ) -> Result<Self, ExecError> {
        let temp = std::path::absolute(std::env::temp_dir()).map_err(setup_failed)?;
        Self::prepare_at(&temp, policy, argv)
    }

    pub(super) fn prepare_at(
        parent: &Path,
        policy: &GitReadSnapshot,
        argv: &mut [String],
    ) -> Result<Self, ExecError> {
        let index = policy.git_dir_argument(argv).ok_or_else(changed)?;
        let snapshot = Self::create_at(parent, "tm-git").map_err(setup_failed)?;
        let common = snapshot.0.join("common");
        fs::create_dir(&common).map_err(setup_failed)?;
        let git = if policy.git_dir == policy.common_dir {
            common.clone()
        } else {
            let worktree = snapshot.0.join("git");
            fs::create_dir(&worktree).map_err(setup_failed)?;
            write_readonly(&worktree.join("commondir"), b"../common\n")?;
            worktree
        };
        copy_policy(&policy.config, &common.join("config"), Some(b""))?;
        copy_policy(&policy.worktree_config, &git.join("config.worktree"), None)?;
        fs::create_dir(common.join("info")).map_err(setup_failed)?;
        copy_policy(
            &policy.info_attributes,
            &common.join("info/attributes"),
            Some(b"#\n"),
        )?;
        if let (Some(pin), Some(index)) =
            (&policy.excludes_file, policy.excludes_file_argument(argv))
        {
            let excludes = common.join("global-exclude");
            copy_policy(pin, &excludes, Some(b""))?;
            argv[index] = format!(
                "core.excludesFile={}",
                excludes.to_str().ok_or_else(changed)?
            );
        }
        if let (Some(pin), Some(index)) = (
            &policy.attributes_file,
            policy.attributes_file_argument(argv),
        ) {
            let attributes = common.join("global-attributes");
            copy_policy(pin, &attributes, Some(b""))?;
            argv[index] = format!(
                "core.attributesFile={}",
                attributes.to_str().ok_or_else(changed)?
            );
        }

        let source = Path::new(&policy.git_dir);
        let (head, _) = open_pinned_file(&source.join("HEAD")).map_err(|_| changed())?;
        let mut bytes = Vec::new();
        head.take(4097)
            .read_to_end(&mut bytes)
            .map_err(|_| changed())?;
        if bytes.len() > 4096 {
            return Err(changed());
        }
        write_readonly(&git.join("HEAD"), &bytes)?;
        link_directories(
            Path::new(&policy.common_dir),
            &common,
            &["objects", "refs", "modules"],
        )?;
        link_directories(source, &git, &["rebase-merge", "rebase-apply"])?;
        let mut remaining = MAX_GIT_INDEX_SNAPSHOT_BYTES;
        for (src, dst, files) in [
            (
                Path::new(&policy.common_dir),
                common.as_path(),
                &["packed-refs", "shallow", "info/exclude"][..],
            ),
            (
                source,
                git.as_path(),
                &[
                    "gitdir",
                    "MERGE_HEAD",
                    "CHERRY_PICK_HEAD",
                    "REVERT_HEAD",
                    "REBASE_HEAD",
                    "BISECT_LOG",
                ][..],
            ),
        ] {
            for name in files {
                remaining -= copy_metadata_file(
                    &src.join(name),
                    &dst.join(name),
                    remaining,
                    CopyMode::ReadOnly,
                )
                .map_err(setup_failed)?;
            }
        }
        if policy.copies_source_index(argv) {
            copy_index_snapshot(source, &git, remaining).map_err(setup_failed)?;
        }
        git.to_str()
            .ok_or_else(changed)?
            .clone_into(&mut argv[index]);
        Ok(snapshot)
    }

    pub(super) fn transport(common: &Path, sha256: bool) -> Result<Self, ExecError> {
        let snapshot =
            Self::create_at(&std::env::temp_dir(), "tm-transport").map_err(setup_failed)?;
        let bare = snapshot.path();
        fs::create_dir(bare.join("refs")).map_err(setup_failed)?;
        write_readonly(&bare.join("HEAD"), b"ref: refs/heads/unused\n")?;
        let config: &[u8] = if sha256 {
            b"[core]\nrepositoryformatversion=1\nbare=true\n[extensions]\nobjectformat=sha256\n"
        } else {
            b"[core]\nrepositoryformatversion=0\nbare=true\n"
        };
        write_readonly(&bare.join("config"), config)?;
        link_directories(common, bare, &["objects"])?;
        Ok(snapshot)
    }

    pub(super) fn create_at(parent: &Path, prefix: &str) -> io::Result<Self> {
        Self::create_private_path(parent, prefix).map(Self)
    }

    pub(super) fn create_private_path(parent: &Path, prefix: &str) -> io::Result<PathBuf> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let pid = std::process::id();
        #[cfg(unix)]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        builder.mode(0o700);
        for _ in 0..128 {
            let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = parent.join(format!("{prefix}.{pid}.{sequence}"));
            #[cfg(unix)]
            let created = builder.create(&path);
            #[cfg(windows)]
            let created = crate::local_fs::create_private_directory(&path);
            match created {
                Ok(()) => return Ok(path),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "Git snapshot names are occupied",
        ))
    }

    pub(super) fn path(&self) -> &Path {
        &self.0
    }

    pub(super) fn untracked_index_request(
        &self,
        request: &mut ExecRequest,
    ) -> Result<ExecRequest, ExecError> {
        let (command, separator) =
            GitReadSnapshot::untracked_setup(&request.argv).ok_or_else(changed)?;
        // add -N writes the empty blob. Both the object and index must stay private.
        let objects = self.0.join("count-objects");
        fs::create_dir(&objects).map_err(setup_failed)?;
        fs::create_dir(objects.join("info")).map_err(setup_failed)?;
        write_readonly(&objects.join("info/alternates"), b"../common/objects\n")?;
        for (name, value) in [
            ("GIT_INDEX_FILE", self.0.join("count-index")),
            ("GIT_OBJECT_DIRECTORY", objects),
        ] {
            request.env_remove.retain(|var| var != name);
            request.env.retain(|(var, _)| var != name);
            request
                .env
                .push((name.into(), value.to_str().ok_or_else(changed)?.into()));
        }
        let mut setup = ExecRequest::new(request.argv[..command].to_vec());
        setup
            .argv
            .extend(["add", "-N", "-f", "--"].map(str::to_owned));
        setup.argv.extend_from_slice(&request.argv[separator + 1..]);
        setup.env.clone_from(&request.env);
        setup.env_remove.clone_from(&request.env_remove);
        setup.pins.clone_from(&request.pins);
        setup.max_stderr = request.max_stderr;
        Ok(setup)
    }

    pub(super) fn comparison_index_request(
        &self,
        request: &mut ExecRequest,
    ) -> Result<ExecRequest, ExecError> {
        let comparison = request
            .git_snapshot
            .as_ref()
            .and_then(|policy| policy.blob_comparison.as_ref())
            .ok_or_else(changed)?;
        let (command, record) = comparison.index_info(&request.argv).ok_or_else(changed)?;
        let index = self.0.join("cmp-idx");
        request.env_remove.retain(|name| name != "GIT_INDEX_FILE");
        request.env.retain(|(name, _)| name != "GIT_INDEX_FILE");
        request.env.push((
            "GIT_INDEX_FILE".into(),
            index.to_str().ok_or_else(changed)?.into(),
        ));

        let mut setup = ExecRequest::new(request.argv[..command].to_vec());
        setup
            .argv
            .extend(["update-index", "-z", "--index-info"].map(str::to_owned));
        let mut input = record.into_bytes();
        input.push(0);
        setup.stdin = Some(input);
        setup.atomic_stdin = true;
        setup.max_stderr = request.max_stderr;
        setup.env.clone_from(&request.env);
        setup.env_remove.clone_from(&request.env_remove);
        setup.pins.clone_from(&request.pins);
        Ok(setup)
    }
}

pub(super) fn verify_comparison_file(request: &ExecRequest) -> Result<(), ExecError> {
    let comparison = request
        .git_snapshot
        .as_ref()
        .and_then(|policy| policy.blob_comparison.as_ref())
        .ok_or_else(changed)?;
    let file = Path::new(&comparison.worktree_file);
    let root = request
        .argv
        .windows(2)
        .find(|pair| pair[0] == "--work-tree")
        .map(|pair| Path::new(&pair[1]))
        .ok_or_else(changed)?;
    let parent = file.parent().ok_or_else(changed)?;
    let canonical_root = fs::canonicalize(root).map_err(|_| changed())?;
    for ancestor in parent.ancestors() {
        let relative = ancestor.strip_prefix(root).map_err(|_| changed())?;
        if !relative
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        {
            return Err(changed());
        }
        if fs::symlink_metadata(ancestor).is_err_and(|err| err.kind() == io::ErrorKind::NotFound) {
            continue;
        }
        if fs::canonicalize(ancestor).map_err(|_| changed())? != canonical_root.join(relative) {
            return Err(changed());
        }
        break;
    }
    match open_pinned_file(file) {
        Ok(_) => Ok(()),
        Err(err)
            if err.kind() == io::ErrorKind::NotFound
                && fs::symlink_metadata(file)
                    .is_err_and(|err| err.kind() == io::ErrorKind::NotFound) =>
        {
            Ok(())
        }
        Err(_) => Err(changed()),
    }
}

fn copy_index_snapshot(source: &Path, git: &Path, mut remaining: u64) -> io::Result<()> {
    remaining -= copy_metadata_file(
        &source.join("index"),
        &git.join("index"),
        remaining,
        CopyMode::ReadOnly,
    )?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_string_lossy().starts_with("sharedindex.") {
            remaining -= copy_metadata_file(
                &entry.path(),
                &git.join(name),
                remaining,
                CopyMode::ReadOnly,
            )?;
        }
    }
    Ok(())
}

fn changed() -> ExecError {
    ExecError::ScopeChanged("repository directory or Git policy changed during operation".into())
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used directly as a Result::map_err callback"
)]
fn setup_failed(error: io::Error) -> ExecError {
    ExecError::Spawn(format!("could not prepare private Git directory: {error}"))
}

fn write_readonly(path: &Path, bytes: &[u8]) -> Result<(), ExecError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(setup_failed)?;
    file.write_all(bytes).map_err(setup_failed)?;
    readonly(&file).map_err(setup_failed)
}

fn readonly(file: &fs::File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o444))
    }
    #[cfg(windows)]
    {
        let mut permissions = file.metadata()?.permissions();
        permissions.set_readonly(true);
        file.set_permissions(permissions)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CopyMode {
    ReadOnly,
    Writable,
}

pub(super) fn copy_metadata_file(
    source: &Path,
    destination: &Path,
    cap: u64,
    mode: CopyMode,
) -> io::Result<u64> {
    let (file, id) = match open_pinned_file(source) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(error),
    };
    let metadata = file.metadata()?;
    if metadata.len() > cap {
        return Err(io::Error::other(
            "Git metadata exceeds the snapshot size limit",
        ));
    }
    let mut copy = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)?;
    let bytes = io::copy(&mut (&file).take(cap + 1), &mut copy)?;
    let modified = metadata.modified()?;
    let current = file.metadata()?;
    if bytes != metadata.len()
        || bytes != current.len()
        || modified != current.modified()?
        || metadata.permissions() != current.permissions()
        || open_pinned_file(source)?.1 != id
    {
        return Err(io::Error::other("Git metadata changed during the snapshot"));
    }
    copy.set_modified(modified)?;
    if mode == CopyMode::ReadOnly {
        readonly(&copy)?;
    }
    Ok(bytes)
}

fn copy_policy(pin: &PathPin, destination: &Path, default: Option<&[u8]>) -> Result<(), ExecError> {
    match pin {
        PathPin::FileSnapshot { path, id, sha256 } => {
            let file = inspect_file(path)?.ok_or_else(changed)?;
            if &file.id != id || sha256_hex(&file.bytes) != *sha256 {
                return Err(changed());
            }
            write_readonly(destination, &file.bytes)
        }
        PathPin::Absent { path } => {
            if !fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
            {
                return Err(changed());
            }
            default.map_or(Ok(()), |bytes| write_readonly(destination, bytes))
        }
        PathPin::Dir { .. } | PathPin::RemoteGitConfig { .. } => Err(changed()),
    }
}

fn link_directories(source: &Path, destination: &Path, names: &[&str]) -> Result<(), ExecError> {
    for name in names {
        let path = source.join(name);
        match fs::symlink_metadata(&path) {
            Ok(_) => {
                if !fs::metadata(&path).map_err(setup_failed)?.is_dir() {
                    return Err(changed());
                }
                #[cfg(unix)]
                symlink(path, destination.join(name)).map_err(setup_failed)?;
                #[cfg(windows)]
                super::process_job::create_junction(&path, &destination.join(name))
                    .map_err(setup_failed)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(setup_failed(error)),
        }
    }
    Ok(())
}

#[cfg(windows)]
#[expect(
    clippy::permissions_set_readonly_false,
    reason = "Windows only, where this clears the read-only attribute on private copies"
)]
fn make_private_files_writable(directory: &Path) {
    use std::os::windows::fs::MetadataExt as _;
    if let Ok(entries) = fs::read_dir(directory) {
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(metadata) = fs::symlink_metadata(&path) {
                if metadata.file_attributes() & 0x400 != 0 {
                    // Unlink junctions without traversing their live targets.
                    let _ = if metadata.file_attributes() & 0x10 != 0 {
                        fs::remove_dir(path)
                    } else {
                        fs::remove_file(path)
                    };
                    continue;
                }
                if metadata.is_dir() {
                    make_private_files_writable(&path);
                } else if metadata.permissions().readonly() {
                    let mut permissions = metadata.permissions();
                    permissions.set_readonly(false);
                    let _ = fs::set_permissions(path, permissions);
                }
            }
        }
    }
}
