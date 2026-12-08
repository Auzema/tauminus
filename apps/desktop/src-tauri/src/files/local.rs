// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};
use std::sync::Arc;

use tauminus_app::{Files, ProjectFiles, ProjectScope};
use tauminus_domain::{HostPath, HostRef, OsFamily};
use tauri::State;
use tauri_plugin_dialog::DialogExt;

use super::{ChangeSpec, checked, invalid};
use crate::ipc::{CommandError, ErrorCode};

/// Local changes initiated in a file pane. Removing a directory requires it to be empty.
#[tauri::command]
#[specta::specta]
pub(crate) async fn local_change(
    files: State<'_, Arc<Files>>,
    change: ChangeSpec,
) -> Result<Option<super::DirectoryWork>, CommandError> {
    if let ChangeSpec::SealDirectory { id, children } = change {
        files.seal_directory(u64::from(id), children.into_iter().map(u64::from).collect())?;
        return Ok(None);
    }
    let sources: Vec<_> = match &change {
        ChangeSpec::TransferMkdir {
            source_sessions, ..
        } => source_sessions.iter().copied().map(u64::from).collect(),
        _ => Vec::new(),
    };
    match apply_change(change).await? {
        Some((path, name, handle)) => {
            let work_path = handle
                .unpublished()
                .ok_or_else(|| invalid("Missing private work path"))?
                .to_owned();
            let id = match files.directory(0, &sources, &path, &name, Arc::clone(&handle)) {
                Ok(id) => id,
                Err(error) => {
                    handle.discard_empty().await.map_err(super::sftp_failed)?;
                    return Err(error.into());
                }
            };
            Ok(Some(super::DirectoryWork {
                id: u32::try_from(id).map_err(invalid)?,
                work_path,
            }))
        }
        None => Ok(None),
    }
}

type PreparedDirectory = (String, String, Arc<dyn tauminus_app::ports::CopyDirectory>);
pub(super) async fn apply_change(
    change: ChangeSpec,
) -> Result<Option<PreparedDirectory>, CommandError> {
    if let ChangeSpec::Rename { from, to } = &change {
        use tauminus_app::ports::ProjectFs as _;
        let parent = Path::new(checked(from)?)
            .parent()
            .and_then(Path::to_str)
            .ok_or_else(|| invalid("Missing source folder"))?;
        let fs = Arc::new(tauminus_pty::LocalProjectFs::new())
            .bind_root(parent)
            .await
            .map_err(invalid)?;
        return fs
            .rename_no_replace(from, checked(to)?)
            .await
            .map(|()| None)
            .map_err(invalid);
    }
    tauri::async_runtime::spawn_blocking(move || {
        let result = match change {
            ChangeSpec::TransferMkdir {
                parent,
                name,
                local_source,
                mode,
                modified,
                ..
            } => {
                if local_source {
                    if Path::new(checked(&name)?).file_name() != Some(name.as_ref()) {
                        return Err(invalid("Expected a single native file name"));
                    }
                } else {
                    tauminus_domain::local_name(&name, tauminus_domain::LocalOs::current())
                        .map_err(invalid)?;
                }
                let path = Path::new(checked(&parent)?).join(&name);
                let stage = tauminus_pty::LocalCopyStage::create(Path::new(&parent), name.as_ref())
                    .map_err(invalid)?;
                let work = stage
                    .path()
                    .to_str()
                    .ok_or_else(|| invalid("Invalid staging path"))?
                    .to_owned();
                return Ok(Some((
                    path.to_string_lossy().into_owned(),
                    name,
                    Arc::new(LocalDirectory {
                        stage,
                        published: std::sync::Mutex::new(false),
                        work,
                        target: path,
                        mode,
                        modified,
                    }) as Arc<dyn tauminus_app::ports::CopyDirectory>,
                )));
            }
            ChangeSpec::SealDirectory { .. } => unreachable!("handled by transfer queue"),
            ChangeSpec::Mkdir { path } => std::fs::create_dir(checked(&path)?),
            ChangeSpec::RemoveFile { path } => std::fs::remove_file(checked(&path)?),
            ChangeSpec::RemoveDir { path } => std::fs::remove_dir(checked(&path)?),
            ChangeSpec::Rename { .. } => unreachable!("rename handled above"),
            ChangeSpec::Chmod { path, mode } => {
                if mode > 0o7777 {
                    return Err(invalid("Invalid permissions"));
                }
                #[cfg(unix)]
                {
                    use nix::sys::stat::{FchmodatFlags, Mode, fchmodat};
                    fchmodat(
                        None,
                        Path::new(checked(&path)?),
                        Mode::from_bits_truncate(mode.try_into().map_err(invalid)?),
                        FchmodatFlags::NoFollowSymlink,
                    )
                    .map_err(std::io::Error::from)
                }
                #[cfg(not(unix))]
                {
                    let _ = path;
                    return Err(invalid("Unix permissions are unavailable on this computer"));
                }
            }
        };
        result.map(|()| None).map_err(invalid)
    })
    .await
    .map_err(invalid)?
}

struct LocalDirectory {
    stage: tauminus_pty::LocalCopyStage,
    published: std::sync::Mutex<bool>,
    work: String,
    target: PathBuf,
    mode: Option<u32>,
    modified: Option<u32>,
}

impl tauminus_app::ports::CopyDirectory for LocalDirectory {
    fn unpublished(&self) -> Option<&str> {
        Some(&self.work)
    }
    fn discard_empty(
        &self,
    ) -> tauminus_app::ports::BoxFuture<'_, Result<(), tauminus_app::ports::SftpError>> {
        Box::pin(async { self.stage.discard_empty().map_err(Into::into) })
    }
    fn finish(
        &self,
        stop: tokio::sync::watch::Receiver<()>,
    ) -> tauminus_app::ports::BoxFuture<'_, Result<(), tauminus_app::ports::SftpError>> {
        self.publish(None, stop)
    }
    fn finish_as(
        &self,
        name: String,
        stop: tokio::sync::watch::Receiver<()>,
    ) -> tauminus_app::ports::BoxFuture<'_, Result<(), tauminus_app::ports::SftpError>> {
        self.publish(Some(name), stop)
    }
    fn sibling_names(
        &self,
    ) -> tauminus_app::ports::BoxFuture<'_, Result<Vec<String>, tauminus_app::ports::SftpError>>
    {
        Box::pin(async {
            let parent = self
                .target
                .parent()
                .ok_or(std::io::ErrorKind::InvalidInput)
                .map_err(std::io::Error::from)?;
            let mut reader = tokio::fs::read_dir(parent).await?;
            let mut names = Vec::new();
            while let Some(entry) = reader.next_entry().await? {
                if names.len() >= super::MAX_LOCAL_ENTRIES {
                    return Err(tauminus_app::ports::SftpError::TooMany(
                        super::MAX_LOCAL_ENTRIES,
                    ));
                }
                names.push(entry.file_name().to_string_lossy().into_owned());
            }
            Ok(names)
        })
    }

    fn sibling_exists<'a>(
        &'a self,
        name: &'a str,
    ) -> tauminus_app::ports::BoxFuture<'a, Result<bool, tauminus_app::ports::SftpError>> {
        Box::pin(async move {
            match tokio::fs::symlink_metadata(self.target.with_file_name(name)).await {
                Ok(_) => Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(error) => Err(error.into()),
            }
        })
    }
}

impl LocalDirectory {
    fn publish(
        &self,
        name: Option<String>,
        stop: tokio::sync::watch::Receiver<()>,
    ) -> tauminus_app::ports::BoxFuture<'_, Result<(), tauminus_app::ports::SftpError>> {
        Box::pin(async move {
            if stop.has_changed().is_err() {
                return Err(tauminus_app::ports::SftpError::Cancelled);
            }
            let failed =
                |error: std::io::Error| tauminus_app::ports::SftpError::Server(error.to_string());
            let mut published = self
                .published
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !*published {
                let outcome = match &name {
                    Some(name) => self.stage.publish_as(name.as_ref()),
                    None => self.stage.publish(),
                };
                outcome.map_err(|error| {
                    if error.kind() == std::io::ErrorKind::AlreadyExists {
                        tauminus_app::ports::SftpError::Exists(
                            name.as_ref()
                                .map_or_else(
                                    || self.target.clone(),
                                    |name| self.target.with_file_name(name),
                                )
                                .display()
                                .to_string(),
                        )
                    } else {
                        failed(error)
                    }
                })?;
                *published = true;
            }
            if let Some(seconds) = self.modified {
                self.stage
                    .file()
                    .set_modified(
                        std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds.into()),
                    )
                    .map_err(failed)?;
            }
            #[cfg(unix)]
            if let Some(mode) = self.mode {
                use std::os::unix::fs::PermissionsExt as _;
                self.stage
                    .file()
                    .set_permissions(std::fs::Permissions::from_mode(mode & 0o777))
                    .map_err(failed)?;
            }
            #[cfg(not(unix))]
            let _ = self.mode;
            Ok(())
        })
    }
}

/// Opens the native multi-file or folder picker for a local transfer source.
#[tauri::command]
#[specta::specta]
pub(crate) async fn transfer_pick<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    folder: bool,
) -> Result<Vec<String>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || {
        let dialog = app.dialog().file();
        let paths = if folder {
            dialog.blocking_pick_folder().map(|path| vec![path])
        } else {
            dialog.blocking_pick_files()
        };
        paths
            .unwrap_or_default()
            .into_iter()
            .map(|p| {
                p.into_path()
                    .map_err(invalid)?
                    .into_os_string()
                    .into_string()
                    .map_err(|_| invalid("The selected path cannot be represented as text"))
            })
            .collect()
    })
    .await
    .map_err(invalid)?
}

/// Queues a local file through the same anchored reader used for project downloads.
#[tauri::command]
#[specta::specta]
pub(crate) fn transfer_local(
    files: State<'_, Arc<Files>>,
    project_files: State<'_, Arc<ProjectFiles>>,
    path: String,
    into: String,
) -> Result<u32, CommandError> {
    transfer_local_file(&files, &project_files, &path, &into, None)
}

pub(super) fn transfer_local_file(
    files: &Files,
    project_files: &Arc<ProjectFiles>,
    path: &str,
    into: &str,
    choice: Option<(&str, Option<tauminus_app::FileVersion>)>,
) -> Result<u32, CommandError> {
    let path = Path::new(checked(path)?);
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Missing source folder"))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("Missing file name"))?;
    let parent = parent.to_str().ok_or_else(|| invalid("Invalid path"))?;
    #[cfg(windows)]
    let root = windows_transfer_root(parent)?;
    #[cfg(not(windows))]
    let root = HostPath::parse(OsFamily::Posix, parent).map_err(invalid)?;
    let id = files.download_project_as(
        Arc::clone(project_files),
        ProjectScope {
            host: HostRef::Local,
            root,
        },
        name,
        &PathBuf::from(checked(into)?),
        choice,
    )?;
    u32::try_from(id).map_err(|_| CommandError::new(ErrorCode::Internal, "Too many transfers"))
}

/// Native listings carry canonical Win32 paths. Convert only ordinary disk
/// and UNC roots; every resulting component still goes through HostPath.
#[cfg(any(windows, test))]
pub(super) fn windows_transfer_root(path: &str) -> Result<HostPath, CommandError> {
    let Some(verbatim) = path.strip_prefix(r"\\?\") else {
        return HostPath::parse(OsFamily::Windows, path).map_err(invalid);
    };
    if verbatim.contains('/') || verbatim.split('\\').any(|part| matches!(part, "." | "..")) {
        return Err(invalid("Invalid verbatim transfer path"));
    }
    if let Some(unc) = verbatim.strip_prefix(r"UNC\") {
        return HostPath::parse(OsFamily::Windows, &format!(r"\\{unc}")).map_err(invalid);
    }
    if !matches!(
        verbatim.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', b'\\', ..]
    ) {
        return Err(invalid("Expected a local drive or UNC share"));
    }
    HostPath::parse(OsFamily::Windows, verbatim).map_err(invalid)
}
