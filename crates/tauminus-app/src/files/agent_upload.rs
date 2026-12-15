// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use tauminus_domain::HostPath;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio::sync::{OnceCell, watch};

use super::{Direction, Files, ProjectTransfer, QueuedTarget};
use crate::ports::{ProjectFs, TransferProgress};
use crate::{ProjectFiles, ProjectScope};

#[derive(Clone)]
pub(super) struct AgentUpload {
    new_nonce: fn() -> u128,
    source: Arc<std::fs::File>,
    size: u64,
    destination: HostPath,
    temp: Arc<dyn ProjectFs>,
    folder: Arc<OnceCell<Arc<dyn ProjectFs>>>,
}

fn safe_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .take(180)
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let safe = safe.trim_matches('.');
    if safe.is_empty() {
        "upload".to_owned()
    } else {
        safe.to_owned()
    }
}

impl Files {
    /// Maximum size accepted from a local file or a native document provider.
    pub const AGENT_UPLOAD_LIMIT: u64 = 100 * 1024 * 1024;

    /// Queue an opened native picker selection. The transfer list exposes the
    /// sanitized basename and the destination. The source pathname stays native.
    pub async fn upload_for_agent(
        &self,
        project: &ProjectFiles,
        scope: &ProjectScope,
        source: std::fs::File,
        basename: &str,
        temp: &str,
    ) -> Result<(u64, String), String> {
        let metadata = source.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() || metadata.len() > Self::AGENT_UPLOAD_LIMIT {
            return Err("Choose a regular file of at most 100 MiB".into());
        }
        let name = safe_name(basename);
        let (temp, root) = project
            .plan_upload_folder(&scope.host, temp, (self.inner.new_nonce)())
            .await?;
        let destination = root.join(&name).map_err(|e| e.to_string())?;
        let path = destination.as_str().to_owned();
        let upload = AgentUpload {
            new_nonce: self.inner.new_nonce,
            source: Arc::new(source),
            size: metadata.len(),
            destination,
            temp,
            folder: Arc::new(OnceCell::new()),
        };
        let id = self
            .queue(
                0,
                &[],
                Direction::Upload,
                name.clone(),
                name,
                path.clone(),
                format!("agent-upload:{:?}:{path}", scope.host),
                QueuedTarget::Project(ProjectTransfer::Upload {
                    host: scope.host.clone(),
                    handle: Some(upload),
                }),
            )
            .map_err(|e| e.to_string())?;
        Ok((id, path))
    }
}

impl AgentUpload {
    pub(super) fn connection_is_open(&self) -> bool {
        self.temp.is_open()
    }

    pub(super) async fn run(
        &self,
        progress: &watch::Sender<TransferProgress>,
        cancel: &mut watch::Receiver<()>,
    ) -> Result<(), String> {
        let mut source =
            tokio::fs::File::from_std(self.source.try_clone().map_err(|e| e.to_string())?);
        source.rewind().await.map_err(|e| e.to_string())?;
        let mut bytes = Vec::new();
        let mut limited = source.take(Files::AGENT_UPLOAD_LIMIT + 1);
        tokio::select! {
            biased;
            _ = cancel.changed() => return Err("Upload stopped".into()),
            r = limited.read_to_end(&mut bytes) => r.map_err(|e| e.to_string())?,
        };
        if bytes.len() as u64 != self.size {
            return Err("The selected file changed size".into());
        }
        let dir = self.destination.parent().unwrap();
        let folder = self
            .folder
            .get_or_try_init(|| async {
                self.temp.mkdir_with_mode(dir.as_str(), 0o700).await?;
                Arc::clone(&self.temp).bind_root(dir.as_str()).await
            })
            .await
            .map_err(|e| e.to_string())?;
        let temp = dir
            .join(&format!(".part-{:032x}", (self.new_nonce)()))
            .map_err(|e| e.to_string())?;
        let stage = folder
            .write_staged_until(temp.as_str(), &bytes, Some(0o600), cancel.clone())
            .await
            .map_err(|e| e.to_string())?;
        if cancel.has_changed().unwrap_or(true) {
            stage.discard().await.map_err(|e| e.to_string())?;
            return Err("Upload stopped".into());
        }
        stage
            .publish_no_replace(self.destination.as_str())
            .await
            .map_err(|e| e.to_string())?;
        progress.send_replace(TransferProgress {
            done: self.size,
            total: self.size,
            resumed_from: 0,
        });
        Ok(())
    }
}
