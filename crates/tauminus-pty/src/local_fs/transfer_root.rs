// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Directory authority retained from a native transfer selection.
use super::{LocalProjectFs, Root};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use tauminus_app::ports::{FsError, ProjectFs};

/// A native directory selection or a directory opened beneath that selection.
#[derive(Debug, Clone)]
pub struct TransferDirectory(pub(super) Arc<Root>);

impl TransferDirectory {
    /// Capture the directory before showing or returning the native selection.
    pub fn open(path: &Path) -> Result<Self, FsError> {
        if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
            return Err(FsError::EscapesRoot);
        }
        Root::open(path.to_owned()).map(|root| Self(Arc::new(root)))
    }

    /// Pin each child relative to this grant, refusing links and reparse points.
    pub fn descend(&self, relative: &Path) -> Result<Self, FsError> {
        if relative.as_os_str().is_empty() {
            return Ok(self.clone());
        }
        if !relative
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(FsError::EscapesRoot);
        }
        self.0.descend(relative).map(|root| Self(Arc::new(root)))
    }

    /// Resolved name of the object displayed for native transfer consent.
    pub fn canonical(&self) -> &Path {
        self.0.selected_path()
    }

    /// Native path for APIs which accept a filename. Keep this grant alive
    /// through the whole operation, including publication and error cleanup.
    pub fn io_path(&self) -> Result<PathBuf, FsError> {
        self.0.transfer_io_path()
    }

    /// Rename a child exclusively, relative to the same selected parent.
    pub fn rename_child(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        if from.parent() != to.parent() {
            return Err(FsError::EscapesRoot);
        }
        self.0
            .locate(from)?
            .rename(&self.0.locate(to)?, super::RenameMode::NoReplace)
    }

    /// Stage a recursive copy under this exact directory capability.
    pub fn stage(&self, name: &std::ffi::OsStr) -> std::io::Result<super::LocalCopyStage> {
        #[cfg(windows)]
        {
            super::LocalCopyStage::in_root(Arc::clone(&self.0), name)
        }
        #[cfg(unix)]
        {
            super::LocalCopyStage::in_root(&self.0, name)
        }
    }

    /// Check that the displayed pathname still denotes this selection.
    pub fn still_named(&self, path: &Path) -> bool {
        let Ok(io) = self.io_path() else { return false };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt as _;
            let identity = |path: &Path| std::fs::metadata(path).map(|m| (m.dev(), m.ino())).ok();
            identity(&io).is_some_and(|held| Some(held) == identity(path))
        }
        #[cfg(windows)]
        {
            path.canonicalize().is_ok_and(|named| named == io)
        }
    }

    /// The editor reader can share the original directory handle with the queue.
    pub fn project_file(&self, path: PathBuf, file: std::fs::File) -> Arc<dyn ProjectFs> {
        Arc::new(LocalProjectFs {
            root: Some(Arc::clone(&self.0)),
            selected_read: Some((path, Arc::new(std::sync::Mutex::new(file)))),
            #[cfg(all(test, unix))]
            after_copy: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reopening_a_transfer_part_requires_one_regular_file_name() {
        let scratch = tempfile::tempdir().unwrap();
        let part = scratch.path().join("meeting.part");
        std::fs::write(&part, b"notes").unwrap();
        assert!(crate::open_single_link_file_for_update(&part).is_ok());
        std::fs::hard_link(&part, scratch.path().join("second")).unwrap();
        assert!(crate::open_single_link_file_for_update(&part).is_err());
        assert_eq!(std::fs::read(&part).unwrap(), b"notes");
    }

    #[test]
    fn nested_stages_publish_after_releasing_completed_descendant_receipts() {
        let scratch = tempfile::tempdir().unwrap();
        let destination = TransferDirectory::open(scratch.path()).unwrap();
        let outer = destination.stage("notes".as_ref()).unwrap();
        let work = outer.selection().unwrap();
        let inner = work.stage("meeting".as_ref()).unwrap();
        let nested = inner.selection().unwrap();
        std::fs::write(nested.io_path().unwrap().join("agenda"), b"tea").unwrap();
        inner.publish().unwrap();
        // The queue releases both the job and its selection before unblocking
        // the parent, including when a completed row remains in history.
        drop(nested);
        drop(inner);
        outer.publish().unwrap();
        drop(work);
        let notes = scratch.path().join("notes");
        assert_eq!(std::fs::read(notes.join("meeting/agenda")).unwrap(), b"tea");
        assert_eq!(std::fs::read_dir(&notes).unwrap().count(), 1);
    }

    #[test]
    fn relative_transfer_directory_addresses_the_selected_objects() {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path().join("project");
        std::fs::create_dir_all(root.join("notes")).unwrap();
        std::fs::write(root.join("notes/entry"), b"meeting").unwrap();
        let grant = TransferDirectory::open(&root).unwrap();
        let notes = grant.descend(Path::new("notes")).unwrap();
        assert_eq!(
            std::fs::read(notes.io_path().unwrap().join("entry")).unwrap(),
            b"meeting"
        );
        assert!(grant.descend(scratch.path()).is_err());
        #[cfg(unix)]
        {
            let published = scratch.path().join("archive");
            std::fs::rename(&root, &published).unwrap();
            std::fs::create_dir_all(root.join("notes")).unwrap();
            std::fs::write(notes.io_path().unwrap().join("second"), b"agenda").unwrap();
            assert_eq!(
                std::fs::read(published.join("notes/second")).unwrap(),
                b"agenda"
            );
            assert!(!root.join("notes/second").exists());
            let stage = notes.stage("inbox".as_ref()).unwrap();
            std::fs::write(stage.path().join("entry"), b"minutes").unwrap();
            stage.publish().unwrap();
            assert_eq!(
                std::fs::read(published.join("notes/inbox/entry")).unwrap(),
                b"minutes"
            );
            assert!(!root.join("notes/inbox").exists());
        }
    }
}
