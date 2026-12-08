// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The app's way to its sync targets: a folder, a git remote or a bucket, and this
//! device's state for it in one folder of its own, `state` and `git`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use tauminus_app::ports::{
    BoxFuture, Secret, SyncConnector, SyncData, SyncError, SyncKeyBytes, SyncRemote, SyncTarget,
};
use zeroize::Zeroizing;

use crate::engine::{Remote, create, join};
use crate::git::Git;
use crate::s3::{S3, S3Config};
use crate::seal::{Kdf, SyncKey};
use crate::target::{Folder, Target};

/// Each library generation has its own Git checkout. Its pending changes
/// and a previous process's refresh therefore cannot share a worktree.
/// Keeps the target last opened: a git remote remembers the tip it
/// refused, and its clone, from one sync to the next.
pub struct Connector {
    dir: PathBuf,
    kdf: Kdf,
    open: Mutex<Option<(SyncTarget, Arc<dyn Target>)>>,
}

impl std::fmt::Debug for Connector {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connector")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

fn target_error(error: &std::io::Error) -> SyncError {
    SyncError::Target(error.to_string())
}

impl Connector {
    /// This device's sync state goes in `dir`, which nothing else uses.
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            kdf: Kdf::DEFAULT,
            open: Mutex::new(None),
        }
    }

    /// Cheaper Argon2id, for tests.
    #[must_use]
    pub fn with_kdf(mut self, kdf: Kdf) -> Self {
        self.kdf = kdf;
        self
    }

    fn target(&self, spec: &SyncTarget) -> Result<Arc<dyn Target>, SyncError> {
        if let SyncTarget::Folder(name) = spec {
            let path = std::path::Path::new(name);
            if !path.is_absolute() || path.is_file() {
                return Err(SyncError::Target(format!(
                    "{} is not a folder here",
                    path.display()
                )));
            }
            if !path.is_dir() {
                return Err(SyncError::Offline(format!(
                    "{} is not available here",
                    path.display()
                )));
            }
        }
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((kept, target)) = open.as_ref()
            && kept == spec
        {
            return Ok(Arc::clone(target));
        }
        let target: Arc<dyn Target> = match spec {
            SyncTarget::Folder(path) => Arc::new(Folder::new(PathBuf::from(path))),
            SyncTarget::S3(s3) => Arc::new(
                S3::new(&S3Config {
                    endpoint: s3.endpoint.clone(),
                    region: s3.region.clone(),
                    bucket: s3.bucket.clone(),
                    prefix: s3.prefix.clone(),
                    key_id: s3.key_id.clone(),
                    secret: s3.secret.clone(),
                })
                .map_err(|e| target_error(&e))?,
            ),
            SyncTarget::Git(url) => Arc::new(
                Git::new(url, self.dir.join("git-snippets-v2")).map_err(|e| target_error(&e))?,
            ),
        };
        *open = Some((spec.clone(), Arc::clone(&target)));
        Ok(target)
    }

    /// Runs `work` with `spec`'s target on a blocking thread: Argon2id and
    /// the network.
    async fn blocking<T: Send + 'static>(
        &self,
        spec: &SyncTarget,
        work: impl FnOnce(&dyn Target) -> Result<T, SyncError> + Send + 'static,
    ) -> Result<T, SyncError> {
        let target = self.target(spec)?;
        tokio::task::spawn_blocking(move || work(&*target))
            .await
            .map_err(|e| SyncError::Target(e.to_string()))?
    }
}

fn key_bytes(key: &SyncKey) -> SyncKeyBytes {
    Zeroizing::new(*key.bytes())
}

impl SyncConnector for Connector {
    fn create<'a>(
        &'a self,
        target: &'a SyncTarget,
        passphrase: &'a Secret,
    ) -> BoxFuture<'a, Result<SyncKeyBytes, SyncError>> {
        let passphrase = passphrase.clone();
        let kdf = self.kdf;
        Box::pin(self.blocking(target, move |target| {
            create(target, &passphrase, kdf).map(|key| key_bytes(&key))
        }))
    }

    fn join<'a>(
        &'a self,
        target: &'a SyncTarget,
        passphrase: &'a Secret,
    ) -> BoxFuture<'a, Result<SyncKeyBytes, SyncError>> {
        let passphrase = passphrase.clone();
        Box::pin(self.blocking(target, move |target| {
            join(target, &passphrase).map(|key| key_bytes(&key))
        }))
    }

    fn history(
        &self,
        key: &SyncKeyBytes,
        local: SyncData,
    ) -> BoxFuture<'_, Result<tauminus_app::ports::SyncHistory, SyncError>> {
        let path = Remote::profile_path(&self.dir.join("state"));
        let key = SyncKey::from_bytes(**key);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || Remote::local_history(&path, &key, Some(&local)))
                .await
                .map_err(|e| SyncError::Target(e.to_string()))?
        })
    }

    fn open(
        &self,
        target: &SyncTarget,
        key: &SyncKeyBytes,
    ) -> Result<Arc<dyn SyncRemote>, SyncError> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.dir).map_err(|e| target_error(&e))?;
        Ok(Arc::new(Remote::with_library(
            self.target(target)?,
            SyncKey::from_bytes(**key),
            self.dir.join("state"),
            self.dir
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .to_owned(),
        )))
    }

    fn close(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    fn wipe(&self) -> BoxFuture<'_, Result<(), SyncError>> {
        self.close();
        let dir = self.dir.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || match std::fs::remove_dir_all(&dir) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(target_error(&e)),
                _ => Ok(()),
            })
            .await
            .map_err(|e| SyncError::Target(e.to_string()))?
        })
    }
}

#[cfg(test)]
mod tests;
