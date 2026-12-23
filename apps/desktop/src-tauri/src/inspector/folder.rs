// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A folder outside its project, shown read-only in the Files tree while the
//! focused shell is in it.
//!
//! Rules (1 is tested below and in `tauminus_pty::share_links`; 2 is `ProjectFiles`'
//! own confinement, tested by `project_files::tests::symlink_escape_is_refused`
//! and its neighbours):
//!
//!   1. The folder is an absolute path in the project host's path family.
//!      A relative path, `..`, a control character or a path of the other
//!      family is refused before anything is read. On This computer a
//!      network share is refused too, including a local folder that is or
//!      lies below a link to one: the folder comes from what a shell
//!      printed, and opening `\\server\share` would send the user's
//!      Windows credentials to that server.
//!   2. Every listed or read path stays inside that folder, symbolic links
//!      included: the same confinement a project root has. A link opens
//!      only when its target is inside the folder too.
//!   3. Only listing and reading: nothing here writes, renames, deletes or
//!      runs a command. Editing needs a project.
//!   4. Each call resolves the project and its connection again and checks
//!      the scope the tree was opened in (host and connection context), so
//!      a deleted project, a changed host or a dropped connection fails the
//!      call instead of reaching a stale target.

use super::{
    InspectorRange, InspectorReadScope, LinkTargetView, RECONNECT_TO_PREVIEW, ResolvedPreview,
    resolve_preview, unavailable,
};
use crate::fs;
use crate::ipc::{CommandError, ErrorCode, OutputChunk};
use tauminus_app::ports::FsError;
use tauminus_app::{ProjectFilesError, ProjectScope};
use tauminus_domain::{HostPath, HostRef, OsFamily};
use tauminus_pty::share_links::{DiskLinks, reaches_network};
use tauri::ipc::Channel;

const NETWORK_REFUSED: &str = "A network share is not shown from a shell's folder.";

/// Rule 2's refusal. The folder is the root here, and it is not the project.
const OUTSIDE_FOLDER: &str = "the path leads outside this folder";

/// Whether `error` is rule 2's refusal of a path that leaves the folder.
fn escapes(error: &ProjectFilesError) -> bool {
    match error {
        ProjectFilesError::EscapesRoot | ProjectFilesError::Fs(FsError::EscapesRoot) => true,
        ProjectFilesError::CleanupFailed { primary, .. } => escapes(primary),
        _ => false,
    }
}

/// A file error for the folder: as for a project, but a path that leaves
/// the folder is named for the folder.
fn folder_error(error: ProjectFilesError) -> CommandError {
    if escapes(&error) {
        CommandError::new(ErrorCode::InvalidArgument, OUTSIDE_FOLDER)
    } else {
        fs::fs_error(error)
    }
}

/// Why a link in the folder cannot be followed, named for the folder.
fn link_reason(error: &ProjectFilesError) -> String {
    if escapes(error) {
        OUTSIDE_FOLDER.to_owned()
    } else {
        error.to_string()
    }
}

/// Rules 1 and 4: the folder `requested` names as a root on the project's
/// host, once its host and connection context still match the project's.
pub(super) fn folder_scope(
    project: &ProjectScope,
    context: &str,
    requested: &InspectorReadScope,
) -> Result<ProjectScope, CommandError> {
    let host = match &project.host {
        HostRef::Local => None,
        HostRef::Saved(id) => Some(id.as_str()),
    };
    if requested.host.as_deref() != host || requested.context != context {
        return Err(unavailable("The preview scope changed. Reopen the folder."));
    }
    let family = project.root.family();
    let folder = HostPath::parse(family, &requested.root).map_err(|error| {
        CommandError::new(
            ErrorCode::InvalidArgument,
            format!("The folder is not a path on this host: {error}"),
        )
    })?;
    if project.host == HostRef::Local && folder.is_network() {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            NETWORK_REFUSED,
        ));
    }
    Ok(ProjectScope {
        host: project.host.clone(),
        root: folder,
    })
}

/// Whether `path` below a local Windows `root` reaches a network share
/// through a link, checked before anything opens it. Other hosts and
/// families are `false`. The walk covers `path` as well as the root, since
/// confining a path below the root resolves its links first.
async fn local_share(root: &ProjectScope, path: &str) -> Result<bool, CommandError> {
    if root.host != HostRef::Local || root.root.family() != OsFamily::Windows {
        return Ok(false);
    }
    // The same path the file calls resolve; one they refuse is not opened,
    // so the root alone is walked for it.
    let path = tauminus_domain::project_files::resolve_lexical(&root.root, path)
        .unwrap_or_else(|_| root.root.clone())
        .as_str()
        .to_owned();
    tauri::async_runtime::spawn_blocking(move || reaches_network(&path, &DiskLinks))
        .await
        .map_err(unavailable)?
        .map_err(|error| {
            // The walk refuses a name it cannot find, so a missing folder
            // fails here, before the open, as the open would.
            let code = if error.kind() == std::io::ErrorKind::NotFound {
                ErrorCode::NotFound
            } else {
                ErrorCode::InvalidArgument
            };
            CommandError::new(code, format!("The folder could not be checked: {error}"))
        })
}

/// Rules 1 and 4: the project's connection, aimed at the folder.
async fn resolve_folder<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    project_id: &str,
    requested: &InspectorReadScope,
    path: &str,
) -> Result<ResolvedPreview, CommandError> {
    let current = resolve_preview(app, project_id, RECONNECT_TO_PREVIEW).await?;
    let scope = folder_scope(&current.scope, &current.context, requested)?;
    if local_share(&scope, path).await? {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            NETWORK_REFUSED,
        ));
    }
    Ok(ResolvedPreview { scope, ..current })
}

/// The project's root with its links resolved, so a shell that reports the
/// physical path of a project added through a link stays in the project.
/// An error when it cannot be resolved (the host is not connected yet, say)
/// or when on This computer it would reach a network share (rule 1): the
/// caller keeps the stored root for now and asks again.
#[tauri::command]
#[specta::specta]
pub(crate) async fn inspector_project_root<R: tauri::Runtime>(
    project_id: String,
    app: tauri::AppHandle<R>,
) -> Result<String, CommandError> {
    // A saved host reads over the captured connection of `resolve_preview`,
    // which only reuses that authorized connection and never logs in.
    let current = resolve_preview(&app, &project_id, RECONNECT_TO_PREVIEW).await?;
    if local_share(&current.scope, "").await? {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            NETWORK_REFUSED,
        ));
    }
    canonical(&current.files, &current.scope).await
}

/// A shell folder outside the project as text, with its links resolved
/// and in the letter case the disk keeps, so the caller can tell whether
/// it is the project's own folder spelled another way (`~/work` linked to
/// `/data/work`, or `~/Work` on a case-insensitive disk). Rules 1 and 4
/// hold as for listing it: on This computer a folder that reaches a
/// network share is refused before anything opens it.
#[tauri::command]
#[specta::specta]
pub(crate) async fn inspector_folder_resolve<R: tauri::Runtime>(
    project_id: String,
    scope: InspectorReadScope,
    app: tauri::AppHandle<R>,
) -> Result<String, CommandError> {
    let folder = resolve_folder(&app, &project_id, &scope, "").await?;
    canonical(&folder.files, &folder.scope).await
}

async fn canonical(
    files: &tauminus_app::ProjectFiles,
    scope: &ProjectScope,
) -> Result<String, CommandError> {
    files
        .canonical_root(scope)
        .await
        .map(|root| root.as_str().to_owned())
        .map_err(|error| unavailable(error.to_string()))
}

/// Lists one folder below `scope.root`, a folder outside the project on its host.
#[tauri::command]
#[specta::specta]
pub(crate) async fn inspector_folder_list<R: tauri::Runtime>(
    project_id: String,
    scope: InspectorReadScope,
    path: String,
    app: tauri::AppHandle<R>,
) -> Result<fs::FsListingView, CommandError> {
    let folder = resolve_folder(&app, &project_id, &scope, &path).await?;
    let listing = folder
        .files
        .list(&folder.scope, &path)
        .await
        .map_err(folder_error)?;
    Ok(fs::FsListingView {
        path: listing.path,
        entries: listing
            .entries
            .into_iter()
            .map(fs::FsEntryView::from)
            .collect(),
    })
}

/// Reads a file below `scope.root` for the read-only preview.
#[tauri::command]
#[specta::specta]
pub(crate) async fn inspector_folder_read<R: tauri::Runtime>(
    project_id: String,
    scope: InspectorReadScope,
    path: String,
    on_data: Channel<OutputChunk>,
    app: tauri::AppHandle<R>,
) -> Result<fs::FsReadView, CommandError> {
    let folder = resolve_folder(&app, &project_id, &scope, &path).await?;
    fs::read_in_scope(
        &folder.files,
        &folder.scope,
        &path,
        None,
        &on_data,
        folder_error,
    )
    .await
}

/// Reads part of a large file below `scope.root` for the read-only preview.
#[tauri::command]
#[specta::specta]
pub(crate) async fn inspector_folder_read_range<R: tauri::Runtime>(
    project_id: String,
    scope: InspectorReadScope,
    path: String,
    range: InspectorRange,
    on_data: Channel<OutputChunk>,
    app: tauri::AppHandle<R>,
) -> Result<fs::FsRangeView, CommandError> {
    let folder = resolve_folder(&app, &project_id, &scope, &path).await?;
    fs::range_in_scope(
        &folder.files,
        &folder.scope,
        &path,
        range.offset,
        range.length,
        &on_data,
        folder_error,
    )
    .await
}

/// Where a link below `scope.root` leads, for the tree to open: refused
/// when its target is outside the folder (rule 2).
#[tauri::command]
#[specta::specta]
pub(crate) async fn inspector_folder_link_target<R: tauri::Runtime>(
    project_id: String,
    scope: InspectorReadScope,
    path: String,
    app: tauri::AppHandle<R>,
) -> Result<LinkTargetView, CommandError> {
    let folder = resolve_folder(&app, &project_id, &scope, &path).await?;
    let (path, directory) = folder
        .files
        .link_target(&folder.scope, &path)
        .await
        .map_err(|e| unavailable(link_reason(&e)))?;
    Ok(LinkTargetView { path, directory })
}

#[cfg(test)]
mod tests {
    use super::{folder_error, folder_scope, link_reason};
    use crate::inspector::InspectorReadScope;
    use crate::ipc::ErrorCode;
    use tauminus_app::ports::FsError;
    use tauminus_app::{ProjectFilesError, ProjectScope};
    use tauminus_domain::{HostPath, HostRef, OsFamily};

    fn at(root: &str) -> InspectorReadScope {
        InspectorReadScope {
            host: None,
            root: root.to_owned(),
            context: "ctx".to_owned(),
        }
    }

    fn project(family: OsFamily, root: &str) -> ProjectScope {
        ProjectScope {
            host: HostRef::Local,
            root: HostPath::parse(family, root).unwrap(),
        }
    }

    #[test]
    fn takes_an_absolute_folder_on_the_project_host() {
        let base = project(OsFamily::Posix, "/Users/me");
        let folder = folder_scope(&base, "ctx", &at("/Volumes/Workspace/leetcode/")).unwrap();
        assert_eq!(folder.root.as_str(), "/Volumes/Workspace/leetcode");
        assert_eq!(folder.host, base.host);
    }

    #[test]
    fn refuses_what_is_not_an_absolute_path_of_the_host_family() {
        let posix = project(OsFamily::Posix, "/home/me");
        for bad in [
            "",
            "relative/dir",
            "/srv/../etc",
            "/srv/\u{7}bell",
            "C:\\Users\\me",
        ] {
            assert!(
                folder_scope(&posix, "ctx", &at(bad)).is_err(),
                "{bad:?} was taken"
            );
        }
        let windows = project(OsFamily::Windows, "C:\\Users\\me");
        for bad in ["/home/me", "work", "C:\\work\\..\\Windows"] {
            assert!(
                folder_scope(&windows, "ctx", &at(bad)).is_err(),
                "{bad:?} was taken"
            );
        }
        assert_eq!(
            folder_scope(&windows, "ctx", &at("D:\\data"))
                .unwrap()
                .root
                .as_str(),
            "D:\\data"
        );
    }

    #[test]
    fn refuses_a_network_share_on_this_computer() {
        let windows = project(OsFamily::Windows, "C:\\Users\\me");
        for share in ["\\\\attacker.example\\share", "//attacker.example/share"] {
            assert!(
                folder_scope(&windows, "ctx", &at(share)).is_err(),
                "{share:?} was taken"
            );
        }
    }

    #[test]
    fn refuses_a_scope_from_another_host_or_connection() {
        let base = project(OsFamily::Posix, "/home/me");
        let mut other_host = at("/srv");
        other_host.host = Some("saved-host".to_owned());
        assert!(folder_scope(&base, "ctx", &other_host).is_err());
        assert!(folder_scope(&base, "reconnected", &at("/srv")).is_err());
        assert!(folder_scope(&base, "ctx", &at("/srv")).is_ok());
    }

    #[test]
    fn names_the_folder_not_the_project_for_a_path_that_leaves_it() {
        for escape in [
            ProjectFilesError::EscapesRoot,
            ProjectFilesError::Fs(FsError::EscapesRoot),
        ] {
            assert_eq!(link_reason(&escape), "the path leads outside this folder");
            let error = folder_error(escape);
            assert_eq!(error.code, ErrorCode::InvalidArgument);
            assert_eq!(error.message, "the path leads outside this folder");
        }
        let other = folder_error(ProjectFilesError::Gone);
        assert_eq!(other.code, ErrorCode::NotFound);
        assert_eq!(other.message, ProjectFilesError::Gone.to_string());
    }
}
