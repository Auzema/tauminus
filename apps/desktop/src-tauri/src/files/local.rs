// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::sync::Arc;

use tauminus_app::{Files, ProjectFiles, ProjectScope};
use tauminus_domain::{HostPath, HostRef, OsFamily};
use tauri::State;
use tauri_plugin_dialog::DialogExt;

use super::{
    ChangeSpec, checked,
    grants::{TransferGrants, TransferPlan},
    invalid,
};
use crate::ipc::{CommandError, ErrorCode};

/// Local changes initiated in a file pane. Removing a directory requires it to be empty.
#[tauri::command]
#[specta::specta]
pub(crate) async fn local_change(
    grants: State<'_, TransferGrants>,
    files: State<'_, Arc<Files>>,
    change: ChangeSpec,
    plan: u32,
    operation: Option<u32>,
) -> Result<Option<super::DirectoryWork>, CommandError> {
    let grants = grants.plan(plan)?;
    grants.begin_change(&change, operation)?;
    let result = change_local(&grants, &files, change).await;
    grants.finish_change(operation, result)
}

async fn change_local(
    grants: &TransferPlan,
    files: &Arc<Files>,
    change: ChangeSpec,
) -> Result<Option<super::DirectoryWork>, CommandError> {
    if let ChangeSpec::SealDirectory { id, children } = change {
        // Existing clients send their plan. Native admission recorded the dependencies.
        drop(children);
        grants.seal(files, id)?;
        return Ok(None);
    }
    let sources: Vec<_> = match &change {
        ChangeSpec::TransferMkdir {
            source_sessions, ..
        } => source_sessions.iter().copied().map(u64::from).collect(),
        _ => Vec::new(),
    };
    // Resolve the parent against native authority before creating the private
    // stage or touching an ordinary entry. Keep all anchors until I/O returns.
    let mut held = Vec::new();
    let mut change = change;
    let bind = |path: &mut String,
                held: &mut Vec<tauminus_app::ports::TransferLocalPath>|
     -> Result<(), CommandError> {
        let p = Path::new(checked(path)?);
        let parent = p
            .parent()
            .and_then(Path::to_str)
            .ok_or_else(|| invalid("Missing parent folder"))?;
        let name = p
            .file_name()
            .and_then(|part| part.to_str())
            .ok_or_else(|| invalid("Missing file name"))?;
        tauminus_domain::native_transfer_name(name, tauminus_domain::LocalOs::current())
            .map_err(invalid)?;
        let folder = grants.folder(files, parent)?.0;
        let child = folder.child(name);
        child
            .to_str()
            .ok_or_else(|| invalid("Invalid local path"))?
            .clone_into(path);
        held.push(child);
        Ok(())
    };
    let mut published = None;
    let mut parent_stage = None;
    match &mut change {
        ChangeSpec::TransferMkdir { parent, name, .. } => {
            checked(name)?;
            let (folder, directory, stage) = grants.folder(files, checked(parent)?)?;
            parent_stage = stage;
            published = Some((folder.child(name), directory));
            folder
                .to_str()
                .ok_or_else(|| invalid("Invalid local path"))?
                .clone_into(parent);
            held.push(folder);
        }
        ChangeSpec::Mkdir { path }
        | ChangeSpec::Chmod { path, .. }
        | ChangeSpec::RemoveFile { path }
        | ChangeSpec::RemoveDir { path } => bind(path, &mut held)?,
        ChangeSpec::Rename { from, to } => {
            checked(from)?;
            checked(to)?;
            let from_path = Path::new(from);
            let parent = from_path
                .parent()
                .and_then(Path::to_str)
                .ok_or_else(|| invalid("Missing source folder"))?;
            let (_, folder, _) = grants.folder(files, parent)?;
            return folder
                .rename_child(from_path, Path::new(to))
                .map(|()| None)
                .map_err(invalid);
        }
        ChangeSpec::SealDirectory { .. } => unreachable!("queue handles sealed directories"),
    }
    match apply_change_at(change, published).await? {
        Some((path, name, handle)) => {
            let work_path = tauminus_app::ports::CopyDirectory::unpublished(handle.as_ref())
                .ok_or_else(|| invalid("Missing private work path"))?
                .to_owned();
            let directory = Arc::clone(&handle.directory);
            let handle: Arc<dyn tauminus_app::ports::CopyDirectory> = handle;
            let id = match files.for_destination_stage(parent_stage).directory(
                0,
                &sources,
                &path,
                &name,
                Arc::clone(&handle),
            ) {
                Ok(id) => id,
                Err(error) => {
                    handle.discard_empty().await.map_err(super::sftp_failed)?;
                    return Err(error.into());
                }
            };
            grants
                .directory_work(files, id, work_path, Some(&directory))
                .map(Some)
        }
        None => Ok(None),
    }
}

type PreparedDirectory = (String, String, Arc<LocalDirectory>);
#[cfg(test)]
pub(super) async fn apply_change(
    change: ChangeSpec,
) -> Result<Option<(String, String, Arc<dyn tauminus_app::ports::CopyDirectory>)>, CommandError> {
    Ok(apply_change_at(change, None)
        .await?
        .map(|(path, name, handle)| (path, name, handle as _)))
}

async fn apply_change_at(
    change: ChangeSpec,
    published: Option<(
        tauminus_app::ports::TransferLocalPath,
        tauminus_pty::TransferDirectory,
    )>,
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
                let (path, stage) = match published {
                    Some((path, directory)) => {
                        (path, directory.stage(name.as_ref()).map_err(invalid)?)
                    }
                    None => (
                        Path::new(&parent).join(&name).into(),
                        tauminus_pty::LocalCopyStage::create(Path::new(&parent), name.as_ref())
                            .map_err(invalid)?,
                    ),
                };
                let work = stage
                    .path()
                    .to_str()
                    .ok_or_else(|| invalid("Invalid staging path"))?
                    .to_owned();
                return Ok(Some((
                    path.display().to_string(),
                    name,
                    Arc::new(LocalDirectory {
                        directory: Arc::new(stage.selection().map_err(invalid)?),
                        stage,
                        published: std::sync::Mutex::new(false),
                        work,
                        target: path,
                        mode,
                        modified,
                    }),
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
                    #[allow(
                        clippy::cast_possible_truncation,
                        reason = "the 0o7777 check fits every supported native mode_t"
                    )]
                    fchmodat(
                        None,
                        Path::new(checked(&path)?),
                        Mode::from_bits_truncate(mode as _),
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
    directory: Arc<tauminus_pty::TransferDirectory>,
    target: tauminus_app::ports::TransferLocalPath,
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
                                    || self.target.named().to_owned(),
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
        use tauri::Manager as _;
        let grants = app.state::<TransferGrants>();
        let generation = grants.picker_generation();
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
                let name = p
                    .into_path()
                    .map_err(invalid)?
                    .into_os_string()
                    .into_string()
                    .map_err(|_| invalid("The selected path cannot be represented as text"))?;
                grants.picked_at(&name, generation)?;
                Ok(name)
            })
            .collect()
    })
    .await
    .map_err(invalid)?
}

/// Queues a local file through the same anchored reader used for project downloads.
#[tauri::command(async)]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects its state and deserializes owned command arguments"
)]
pub(crate) fn transfer_local(
    grants: State<'_, TransferGrants>,
    files: State<'_, Arc<Files>>,
    project_files: State<'_, Arc<ProjectFiles>>,
    path: String,
    into: String,
    plan: u32,
    operation: Option<u32>,
) -> Result<u32, CommandError> {
    let plan = grants.plan(plan)?;
    plan.begin_enqueue(operation)?;
    let result = transfer_local_file(&files, &project_files, &plan, &path, &into, None);
    plan.finish_enqueue(operation, result)
}

pub(super) fn transfer_local_file(
    files: &Files,
    project_files: &Arc<ProjectFiles>,
    grants: &TransferPlan,
    path: &str,
    into: &str,
    choice: Option<(&str, Option<tauminus_app::FileVersion>)>,
) -> Result<u32, CommandError> {
    checked(path)?;
    checked(into)?;
    let (selected, reader) = grants.source(path)?;
    let (folder, _, stage) = grants.folder(files, into)?;
    let path = selected.named();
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
    let scope = ProjectScope {
        host: HostRef::Local,
        root,
    };
    let project_files = Arc::new(project_files.for_transfer_source(scope.clone(), reader));
    let id = files
        .for_destination_stage(stage)
        .download_project_selected(project_files, scope, name, &folder, choice)?;
    u32::try_from(id).map_err(|_| CommandError::new(ErrorCode::Internal, "Too many transfers"))
}

/// Native listings carry canonical Win32 paths. Convert only ordinary disk
/// and UNC roots; every resulting component still goes through `HostPath`.
#[cfg(any(windows, test))]
pub(crate) fn windows_transfer_root(path: &str) -> Result<HostPath, CommandError> {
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
