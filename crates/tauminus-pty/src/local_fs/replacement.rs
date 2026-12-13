// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use tauminus_app::{FileVersion, ports::SftpError};

#[cfg(windows)]
#[path = "replacement/windows.rs"]
mod windows;

struct DownloadStage<F> {
    path: tempfile::TempPath,
    after_capture: F,
}

impl<F> tauminus_app::project_files::LocalDownloadStage for DownloadStage<F>
where
    F: Fn(&Path, Option<&Path>) + Send,
{
    fn path(&self) -> &Path {
        &self.path
    }

    fn disarm(&mut self) {
        self.path.disable_cleanup(true);
    }

    fn persist_new(self: Box<Self>, destination: &Path) -> std::io::Result<()> {
        self.path
            .persist_noclobber(destination)
            .map_err(|error| error.error)
    }

    fn replace(
        &mut self,
        staged: &std::fs::Metadata,
        destination: &Path,
        approval: FileVersion,
        baseline: &std::fs::Metadata,
        recovery: Option<&Path>,
    ) -> Result<Option<String>, SftpError> {
        let after_capture = &self.after_capture;
        publish_local_replacement_with(
            (&mut self.path, staged),
            destination,
            approval,
            baseline,
            recovery,
            || after_capture(destination, recovery),
        )
    }
}

/// Creates the private download file next to the selected destination.
///
/// # Errors
/// Returns the filesystem error when the directory cannot hold a new stage.
pub fn create_download_stage(
    parent: &Path,
) -> std::io::Result<tauminus_app::project_files::StagedDownload> {
    create_download_stage_with(parent, |_, _| {})
}

pub(super) fn create_download_stage_with(
    parent: &Path,
    after_capture: impl Fn(&Path, Option<&Path>) + Send + 'static,
) -> std::io::Result<tauminus_app::project_files::StagedDownload> {
    let (file, path) = tempfile::NamedTempFile::new_in(parent)?.into_parts();
    Ok((
        file,
        Box::new(DownloadStage {
            path,
            after_capture,
        }),
    ))
}

/// Publishes a name without overwriting an existing entry, leaving the source
/// available on failure. The platform adapter uses exclusive rename when available.
///
/// # Errors
/// The destination is occupied or the filesystem refused publication.
pub fn move_local_exclusive(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt as _;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

        let wide = |path: &Path| -> std::io::Result<Vec<u16>> {
            let mut units: Vec<_> = path.as_os_str().encode_wide().collect();
            if units.contains(&0) {
                return Err(std::io::ErrorKind::InvalidInput.into());
            }
            units.push(0);
            Ok(units)
        };
        let from = wide(from)?;
        let to = wide(to)?;
        // TempPath::persist_noclobber normalizes Windows attributes even
        // when the move fails. A captured original must retain its attributes.
        #[allow(
            unsafe_code,
            reason = "Win32 exclusive rename preserves the source attributes"
        )]
        // SAFETY: both buffers are live, NUL-terminated Windows paths.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let mut source = tempfile::TempPath::try_from_path(from)?;
        source.disable_cleanup(true);
        source.persist_noclobber(to).map_err(|error| error.error)
    }
}

/// Checks the local volume with disposable files in the destination directory.
#[must_use]
pub fn local_replacement_supported(parent: &Path) -> bool {
    let probe = || -> std::io::Result<()> {
        let dir = tempfile::Builder::new()
            .prefix(".tauminus-probe-")
            .tempdir_in(parent)?;
        let source = dir.path().join("source");
        std::fs::File::create_new(&source)?;
        move_local_exclusive(&source, &dir.path().join("published"))
    };
    probe().is_ok()
}

/// Publishes a free name on volumes without exclusive rename or hard links.
/// The exclusive-create fallback writes only to the handle it opened. A failed
/// copy retains the stage and reports the possibly incomplete visible name.
///
/// # Errors
/// The name is occupied, the staging file changed, or the volume refused a write.
pub fn publish_new_local_file(
    stage: &Path,
    destination: &Path,
    staged: &std::fs::Metadata,
    mode: Option<u32>,
    stopped: &dyn Fn() -> bool,
) -> Result<bool, SftpError> {
    publish_new_local_with(
        stage,
        destination,
        staged,
        mode,
        stopped,
        move_local_exclusive,
    )
}

fn publish_new_local_with(
    stage: &Path,
    destination: &Path,
    staged: &std::fs::Metadata,
    mode: Option<u32>,
    stopped: &dyn Fn() -> bool,
    exclusive: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<bool, SftpError> {
    use std::{fs, io};
    match exclusive(stage, destination) {
        Ok(()) => return Ok(true),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(SftpError::Exists(destination.display().to_string()));
        }
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::Unsupported
                    | io::ErrorKind::PermissionDenied
                    | io::ErrorKind::InvalidInput
            ) => {}
        Err(e) => return Err(e.into()),
    }
    let mut input = crate::open_regular_transfer_file(stage)?;
    if !FileVersion::same_local_file(staged, &input.metadata()?) {
        return Err(SftpError::Changed);
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    if stopped() {
        return Err(SftpError::Cancelled);
    }
    let mut output = options.open(destination).map_err(|e| {
        if e.kind() == io::ErrorKind::AlreadyExists {
            SftpError::Exists(destination.display().to_string())
        } else {
            e.into()
        }
    })?;
    let mut copy = || -> io::Result<()> {
        use std::io::{Read as _, Write as _};
        let mut count = 0;
        let mut bytes = vec![0; 64 * 1024];
        loop {
            if stopped() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let read = input.read(&mut bytes)?;
            if read == 0 {
                break;
            }
            output.write_all(&bytes[..read])?;
            count += read as u64;
        }
        if count != staged.len() || !FileVersion::same_local_file(staged, &input.metadata()?) {
            return Err(io::Error::other(
                "The staged file changed during publication",
            ));
        }
        output.set_modified(staged.modified()?)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            output.set_permissions(fs::Permissions::from_mode(
                mode.unwrap_or_else(|| staged.permissions().mode()) & 0o777,
            ))?;
        }
        #[cfg(not(unix))]
        let _ = mode;
        output.sync_all()
    };
    copy().map_err(|error| SftpError::PublicationIncomplete(format!(
        "Could not finish {} ({error}). The destination may be incomplete; the staged file is at {}",
        destination.display(), stage.display()
    )))?;
    drop(input);
    if FileVersion::same_local_file(staged, &fs::symlink_metadata(stage)?) {
        fs::remove_file(stage)?;
    }
    Ok(false)
}

/// Publishes a staged local file after checking the object actually moved
/// out of the destination. Both publication and restoration preserve an entry
/// that appears at the destination while the original is held for verification.
///
/// # Errors
/// The approved file changed, or the filesystem refused the swap. If the
/// original could not be restored, the error names its recovery path.
pub fn publish_local_replacement(
    stage: (&mut tempfile::TempPath, &std::fs::Metadata),
    destination: &Path,
    approval: FileVersion,
    baseline: &std::fs::Metadata,
) -> Result<Option<String>, SftpError> {
    publish_recorded_local_replacement(stage, destination, approval, baseline, None)
}

/// Journal an approved transfer before moving the original out of its public name.
pub fn publish_recorded_local_replacement(
    stage: (&mut tempfile::TempPath, &std::fs::Metadata),
    destination: &Path,
    approval: FileVersion,
    baseline: &std::fs::Metadata,
    recovery: Option<&Path>,
) -> Result<Option<String>, SftpError> {
    publish_local_replacement_with(stage, destination, approval, baseline, recovery, || {})
}

/// Publishes a resumable download whose partial path is owned by its transfer record.
///
/// # Errors
/// Returns a conflict or the native filesystem error if publication fails.
pub fn publish_download_replacement(
    stage: &Path,
    staged: &std::fs::Metadata,
    destination: &Path,
    approval: FileVersion,
    baseline: &std::fs::Metadata,
    recovery: Option<&Path>,
) -> Result<Option<String>, SftpError> {
    let mut path = tempfile::TempPath::try_from_path(stage)?;
    path.disable_cleanup(true);
    publish_recorded_local_replacement(
        (&mut path, staged),
        destination,
        approval,
        baseline,
        recovery,
    )
}

pub(super) fn publish_local_replacement_with(
    (stage, staged): (&mut tempfile::TempPath, &std::fs::Metadata),
    destination: &Path,
    approval: FileVersion,
    baseline: &std::fs::Metadata,
    recovery: Option<&Path>,
    after_capture: impl FnOnce(),
) -> Result<Option<String>, SftpError> {
    use std::{fs, io::ErrorKind};

    let exists = || SftpError::Exists(destination.display().to_string());
    let current = replacement_metadata(destination, destination)?;
    if !approved_replacement(&current, baseline, approval) {
        return Err(exists());
    }
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut builder = tempfile::Builder::new();
    builder.prefix(".tauminus-replace-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    let name = destination
        .file_name()
        .ok_or_else(|| std::io::Error::from(ErrorKind::InvalidInput))?;
    let workspace = builder.tempdir_in(parent)?;
    let backup = workspace.path().join("original");
    fs::create_dir(&backup)?;
    let workspace = workspace.keep();
    // Keep the original basename in the backup even if the process stops
    // before it can report where the file was moved.
    let original = backup.join(name);
    let replacement = workspace.join("replacement");
    let mut captured = false;
    let mut journal = None;
    let publish = || -> Result<(), SftpError> {
        move_local_exclusive(stage, &replacement)?;
        captured = true;
        let staged_link = replacement_metadata(&replacement, destination)?;
        if !staged_link.is_file() || !FileVersion::same_local_file(&staged_link, staged) {
            return Err(SftpError::Changed);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TEMPORARY;
            if staged_link.file_attributes() & FILE_ATTRIBUTE_TEMPORARY != 0 {
                let mut path = tempfile::TempPath::try_from_path(&replacement)?;
                path.disable_cleanup(true);
                path.keep().map_err(|error| error.error)?;
            }
        }
        journal = recovery
            .map(|dir| crate::transfer_recovery::LocalJournal::begin(dir, destination, &original))
            .transpose()?;
        fs::rename(destination, &original).map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                exists()
            } else {
                error.into()
            }
        })?;
        after_capture();
        publish_captured_original(
            &original,
            &replacement,
            destination,
            &staged_link,
            approval,
            baseline,
        )
    };
    let Err(error) = publish() else {
        stage.disable_cleanup(true);
        return Ok(
            finish_published(destination, parent, &original, &backup, &workspace, journal).err(),
        );
    };
    // A retry may reuse the partial file. Restore it exclusively on failure.
    // If its former name was taken, its old cleanup guard no longer owns it.
    let error = if captured {
        match move_local_exclusive(&replacement, stage) {
            Ok(()) => error,
            Err(restore) => {
                stage.disable_cleanup(true);
                std::io::Error::other(format!(
                    "{error}; could not restore the staged file ({restore}), kept at {}",
                    replacement.display()
                ))
                .into()
            }
        }
    } else {
        error
    };
    if let Some(journal) = journal
        && matches!(fs::symlink_metadata(&original), Err(ref error) if error.kind() == ErrorKind::NotFound)
    {
        // Keep the publication error (including a conflict) even if retiring
        // a settled record fails. Recovery ignores records with no original.
        let _ = crate::transfer_recovery::sync_directory(parent).and_then(|()| journal.clear());
    }
    let _ = fs::remove_dir(&backup);
    let _ = fs::remove_dir(&workspace);
    Err(error)
}

fn replacement_metadata(path: &Path, destination: &Path) -> Result<std::fs::Metadata, SftpError> {
    std::fs::symlink_metadata(path).map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            SftpError::Exists(destination.display().to_string())
        } else {
            error.into()
        }
    })
}

fn approved_replacement(
    metadata: &std::fs::Metadata,
    baseline: &std::fs::Metadata,
    approval: FileVersion,
) -> bool {
    approval.matches_local_metadata(metadata) && FileVersion::same_local_file(metadata, baseline)
}

/// Install the staged file after verifying the captured original, restoring it on failure.
fn publish_captured_original(
    original: &Path,
    replacement: &Path,
    destination: &Path,
    staged_link: &std::fs::Metadata,
    approval: FileVersion,
    baseline: &std::fs::Metadata,
) -> Result<(), SftpError> {
    #[cfg(unix)]
    use std::fs;
    use std::io::ErrorKind;
    #[cfg(not(unix))]
    let _ = staged_link;
    let exists = || SftpError::Exists(destination.display().to_string());
    let result = (|| {
        let moved = replacement_metadata(original, destination)?;
        if !approved_replacement(&moved, baseline, approval)
            || FileVersion::read_local_with(original, crate::open_regular_transfer_file)?
                != Some(approval)
        {
            return Err(exists());
        }
        #[cfg(windows)]
        windows::preserve_dacl(original, replacement)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
            if staged_link.uid() != moved.uid() {
                return Err(std::io::Error::other("The staged file has a different owner").into());
            }
            let mode = staged_link.mode() & moved.mode() & 0o777;
            let mode = if staged_link.gid() == moved.gid() {
                mode
            } else {
                mode & !0o070
            };
            fs::set_permissions(replacement, fs::Permissions::from_mode(mode))?;
        }
        move_local_exclusive(replacement, destination).map_err(|error| {
            if error.kind() == ErrorKind::AlreadyExists {
                exists()
            } else {
                error.into()
            }
        })
    })();
    if let Err(error) = result {
        move_local_exclusive(original, destination).map_err(|restore| {
            SftpError::Local(std::io::Error::other(format!(
                "{error}; could not restore the original ({restore}), kept at {}",
                original.display()
            )))
        })?;
        return Err(error);
    }
    Ok(())
}

/// The exclusive move has succeeded. A failure here must never trigger
/// rollback, a retry, or cleanup of a reused staging name.
fn finish_published(
    destination: &Path,
    parent: &Path,
    original: &Path,
    backup: &Path,
    workspace: &Path,
    mut journal: Option<crate::transfer_recovery::LocalJournal>,
) -> Result<(), String> {
    use crate::transfer_recovery::sync_directory;
    use std::fs;

    let warning = |action: &str, error: std::io::Error| {
        format!(
            "Replacement reached {}. {action} ({error}).",
            destination.display()
        )
    };
    let with_original = |action, error| {
        let note = warning(action, error);
        if matches!(fs::symlink_metadata(original), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
        {
            note
        } else {
            format!(
                "{note} Check {} for the saved original.",
                original.display()
            )
        }
    };
    if let Some(journal) = &mut journal {
        sync_directory(parent).map_err(|e| {
            with_original(
                "Could not sync the destination directory. The replacement may not survive a crash",
                e,
            )
        })?;
        journal.confirm().map_err(|e| with_original(
            "Could not confirm publication in the recovery journal. Its crash recovery status is uncertain", e
        ))?;
    }
    fs::remove_file(original)
        .map_err(|e| with_original("Could not remove the saved original", e))?;
    if let Some(journal) = journal {
        sync_directory(backup)
            .and_then(|()| sync_directory(parent))
            .map_err(|e| {
                warning(
                    "Could not sync the cleanup directories. Cleanup may not survive a crash",
                    e,
                )
            })?;
        journal
            .clear()
            .map_err(|e| warning("Could not finish clearing the recovery journal. Its removal after a crash is uncertain", e))?;
    }
    for dir in [backup, workspace] {
        fs::remove_dir(dir)
            .map_err(|e| warning(&format!("Could not remove {}", dir.display()), e))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn download_stage_releases_only_the_name_it_still_owns() {
        use std::io::Write as _;
        let dir = tempfile::tempdir().unwrap();
        let destination = dir.path().join("notes");
        fs::write(&destination, b"original").unwrap();

        let (mut file, stage) = create_download_stage(dir.path()).unwrap();
        let discarded = stage.path().to_owned();
        file.write_all(b"refused").unwrap();
        drop(file);
        let conflict = stage.persist_new(&destination).unwrap_err();
        assert_eq!(conflict.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&destination).unwrap(), b"original");
        assert!(!discarded.exists());

        let (mut file, mut stage) = create_download_stage(dir.path()).unwrap();
        file.write_all(b"incoming").unwrap();
        let staged = file.metadata().unwrap();
        drop(file);
        let approval = FileVersion::read_local(&destination).unwrap().unwrap();
        let baseline = fs::metadata(&destination).unwrap();
        let released = stage.path().to_owned();
        assert!(
            stage
                .replace(&staged, &destination, approval, &baseline, None)
                .unwrap()
                .is_none()
        );
        fs::write(&released, b"new occupant").unwrap();
        drop(stage);
        assert_eq!(fs::read(destination).unwrap(), b"incoming");
        assert_eq!(fs::read(released).unwrap(), b"new occupant");
    }

    #[test]
    fn cleanup_does_not_identify_an_occupied_recovery_path_as_the_original() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("report");
        let workspace = root.path().join(".tauminus-replace-123456");
        let backup = workspace.join("original");
        fs::create_dir_all(&backup).unwrap();
        let original = backup.join("report");
        fs::write(&original, b"original").unwrap();
        fs::write(&destination, b"incoming").unwrap();
        let recovered = root.path().join("recovered");
        fs::rename(&original, &recovered).unwrap();
        fs::create_dir(&original).unwrap();
        let note = finish_published(
            &destination,
            root.path(),
            &original,
            &backup,
            &workspace,
            None,
        )
        .unwrap_err();
        assert!(
            note.contains(&format!(
                "Check {} for the saved original",
                original.display()
            )),
            "{note}"
        );
        assert!(original.is_dir());
        assert_eq!(fs::read(recovered).unwrap(), b"original");
        assert_eq!(fs::read(destination).unwrap(), b"incoming");
    }

    #[cfg(unix)]
    #[test]
    fn a_destination_directory_sync_error_retains_the_original_and_unconfirmed_record() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("report");
        let workspace = root.path().join(".tauminus-replace-123456");
        let backup = workspace.join("original");
        fs::create_dir_all(&backup).unwrap();
        let original = backup.join("report");
        let state = root.path().join("state");
        let journal =
            crate::transfer_recovery::LocalJournal::begin(&state, &destination, &original).unwrap();
        fs::write(&original, b"original").unwrap();
        fs::write(&destination, b"incoming").unwrap();
        let note = finish_published(
            &destination,
            &root.path().join("missing"),
            &original,
            &backup,
            &workspace,
            Some(journal),
        )
        .unwrap_err();
        assert!(note.contains("may not survive a crash"), "{note}");
        assert!(note.contains(&original.display().to_string()), "{note}");
        assert_eq!(fs::read(destination).unwrap(), b"incoming");
        assert_eq!(fs::read(original).unwrap(), b"original");
        let record = fs::read_dir(state).unwrap().next().unwrap().unwrap().path();
        assert!(
            !crate::transfer_recovery::LocalSwap::read(&record)
                .unwrap()
                .published
        );
    }

    #[test]
    fn a_volume_without_exclusive_moves_publishes_free_names_and_keeps_late_arrivals() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        let target = dir.path().join("target");
        let unsupported = |_: &Path, _: &Path| Err(std::io::ErrorKind::Unsupported.into());
        fs::write(&stage, b"incoming").unwrap();
        let info = fs::metadata(&stage).unwrap();
        assert!(
            !publish_new_local_with(&stage, &target, &info, Some(0o640), &|| false, unsupported)
                .unwrap()
        );
        assert_eq!(fs::read(&target).unwrap(), b"incoming");
        assert!(!stage.exists());
        fs::write(&stage, b"next").unwrap();
        let info = fs::metadata(&stage).unwrap();
        assert!(matches!(
            publish_new_local_with(&stage, &target, &info, None, &|| false, unsupported),
            Err(SftpError::Exists(_))
        ));
        assert_eq!(fs::read(&target).unwrap(), b"incoming");
        assert_eq!(fs::read(&stage).unwrap(), b"next");
        assert!(local_replacement_supported(dir.path()));
    }

    #[test]
    fn an_interrupted_fallback_keeps_the_stage_and_a_bounded_visible_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let stage = dir.path().join("stage");
        let target = dir.path().join("target");
        let data = vec![0x52; 193_000];
        fs::write(&stage, &data).unwrap();
        let info = fs::metadata(&stage).unwrap();
        let stopped = || fs::metadata(&target).is_ok_and(|m| m.len() > 0);
        let error = publish_new_local_with(&stage, &target, &info, None, &stopped, |_, _| {
            Err(std::io::ErrorKind::Unsupported.into())
        })
        .unwrap_err();
        assert!(error.to_string().contains("may be incomplete"));
        assert_eq!(fs::read(&stage).unwrap(), data);
        assert_eq!(fs::read(&target).unwrap(), &data[..64 * 1024]);
    }

    fn stage_in(folder: &Path) -> tempfile::TempPath {
        tempfile::NamedTempFile::new_in(folder)
            .unwrap()
            .into_temp_path()
    }

    #[test]
    fn successful_replacement_leaves_a_reused_staging_name_alone() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("report.txt");
        let mut stage = stage_in(folder.path());
        let old_path = stage.to_path_buf();
        fs::write(&destination, b"old").unwrap();
        fs::write(&stage, b"new").unwrap();
        let approval = FileVersion::read_local(&destination).unwrap().unwrap();
        let baseline = fs::metadata(&destination).unwrap();
        let staged = fs::metadata(&stage).unwrap();
        publish_local_replacement_with(
            (&mut stage, &staged),
            &destination,
            approval,
            &baseline,
            None,
            || {
                fs::write(&old_path, b"next transfer").unwrap();
            },
        )
        .unwrap();
        drop(stage);
        assert_eq!(fs::read(destination).unwrap(), b"new");
        assert_eq!(fs::read(old_path).unwrap(), b"next transfer");
    }

    #[cfg(windows)]
    #[test]
    fn exclusive_move_preserves_attributes_when_the_destination_is_occupied() {
        use std::os::windows::fs::MetadataExt as _;
        let folder = tempfile::tempdir().unwrap();
        let source = folder.path().join("old");
        let target = folder.path().join("target");
        fs::write(&source, b"original").unwrap();
        fs::write(&target, b"new arrival").unwrap();
        let writable = fs::metadata(&source).unwrap().permissions();
        let mut readonly = writable.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&source, readonly).unwrap();
        let attrs = fs::metadata(&source).unwrap().file_attributes();
        assert!(move_local_exclusive(&source, &target).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"new arrival");
        assert_eq!(fs::metadata(&source).unwrap().file_attributes(), attrs);
        fs::remove_file(&target).unwrap();
        move_local_exclusive(&source, &target).unwrap();
        assert_eq!(fs::metadata(&target).unwrap().file_attributes(), attrs);
        fs::set_permissions(target, writable).unwrap();
    }

    #[test]
    fn a_restarted_reader_finds_the_interrupted_original_without_touching_a_late_file() {
        let folder = tempfile::tempdir().unwrap();
        let recovery = tempfile::tempdir().unwrap();
        let destination = folder.path().join("notes");
        let mut stage = stage_in(folder.path());
        fs::write(&destination, b"original").unwrap();
        fs::write(&stage, b"incoming").unwrap();
        let approved = FileVersion::read_local(&destination).unwrap().unwrap();
        let baseline = fs::metadata(&destination).unwrap();
        let staged = fs::metadata(&stage).unwrap();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            publish_local_replacement_with(
                (&mut stage, &staged),
                &destination,
                approved,
                &baseline,
                Some(recovery.path()),
                || {
                    assert!(!destination.exists());
                    panic!("stop after capture");
                },
            )
        }));
        assert!(result.is_err());
        let journal = fs::read_dir(recovery.path())
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        let first = crate::transfer_recovery::LocalSwap::read(&journal).unwrap();
        assert_eq!(first.destination, destination);
        assert!(!first.published);
        assert_eq!(fs::read(&first.original).unwrap(), b"original");
        fs::write(&destination, b"new arrival").unwrap();
        let again = crate::transfer_recovery::LocalSwap::read(&journal).unwrap();
        assert_eq!(fs::read(&again.original).unwrap(), b"original");
        assert_eq!(fs::read(&destination).unwrap(), b"new arrival");
    }

    #[test]
    fn a_late_entry_is_kept_and_the_original_can_be_recovered() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("report.txt");
        let mut stage = stage_in(folder.path());
        fs::write(&destination, "original").unwrap();
        fs::write(&stage, "replacement").unwrap();
        let baseline = fs::symlink_metadata(&destination).unwrap();
        let staged = fs::symlink_metadata(&stage).unwrap();
        let approval = FileVersion::read_local(&destination).unwrap().unwrap();

        let error = publish_local_replacement_with(
            (&mut stage, &staged),
            &destination,
            approval,
            &baseline,
            None,
            || fs::write(&destination, "another copy").unwrap(),
        )
        .unwrap_err();

        assert_eq!(fs::read(&destination).unwrap(), b"another copy");
        let backup = fs::read_dir(folder.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .find(|entry| entry.is_dir())
            .unwrap()
            .join("original")
            .join("report.txt");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
        assert!(error.to_string().contains(&backup.display().to_string()));
    }

    #[test]
    fn replacement_preserves_changed_bytes_with_the_same_size_time_and_mode() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("notes");
        let mut stage = stage_in(folder.path());
        fs::write(&destination, b"first").unwrap();
        fs::write(&stage, b"incoming").unwrap();
        let approval = FileVersion::read_local(&destination).unwrap().unwrap();
        let modified = fs::metadata(&destination).unwrap().modified().unwrap();
        fs::write(&destination, b"later").unwrap();
        fs::File::options()
            .write(true)
            .open(&destination)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        let baseline = fs::metadata(&destination).unwrap();
        let staged = fs::metadata(&stage).unwrap();
        assert!(matches!(
            publish_local_replacement((&mut stage, &staged), &destination, approval, &baseline),
            Err(SftpError::Exists(_))
        ));
        assert_eq!(fs::read(&destination).unwrap(), b"later");
    }

    #[test]
    fn replacement_accepts_only_the_approved_destination_and_written_stage() {
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("report.txt");
        let mut stage = stage_in(folder.path());
        fs::write(&destination, "original").unwrap();
        fs::write(&stage, "replacement").unwrap();
        let baseline = fs::symlink_metadata(&destination).unwrap();
        let staged = fs::symlink_metadata(&stage).unwrap();
        let approval = FileVersion::read_local(&destination).unwrap().unwrap();
        fs::write(&stage, "different stage").unwrap();
        assert!(matches!(
            publish_local_replacement((&mut stage, &staged), &destination, approval, &baseline),
            Err(SftpError::Changed),
        ));
        assert_eq!(fs::read(&destination).unwrap(), b"original");
        let staged = fs::symlink_metadata(&stage).unwrap();
        fs::write(&destination, "changed original").unwrap();
        assert!(matches!(
            publish_local_replacement((&mut stage, &staged), &destination, approval, &baseline),
            Err(SftpError::Exists(_)),
        ));
        let baseline = fs::symlink_metadata(&destination).unwrap();
        let approval = FileVersion::read_local(&destination).unwrap().unwrap();
        publish_local_replacement((&mut stage, &staged), &destination, approval, &baseline)
            .unwrap();
        assert_eq!(fs::read(&destination).unwrap(), b"different stage");
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }
}
