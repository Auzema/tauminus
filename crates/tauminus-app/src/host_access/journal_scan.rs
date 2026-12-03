// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use serde::Deserialize;

use crate::host_links::JournalCursor;
use crate::ports::{
    BoxFuture, EntryKind, ExecError, RemoteMetadata, RemoteRead, SftpError, SftpPort,
};

use super::SnapshotEnv;

const LINE_LIMIT: u32 = 4096;

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Header {
    generation: u64,
    created_ms: u64,
}

pub(super) async fn scan_journal(
    sftp: &dyn SftpPort,
    env: &SnapshotEnv,
) -> Result<Option<JournalCursor>, ExecError> {
    let directory = format!(
        "{}/.local/state/tauminus/agents",
        env.home.trim_end_matches('/')
    );
    let path = format!("{directory}/events.jsonl");
    let Some(meta) = sftp
        .snapshot_metadata(&path)
        .await
        .map_err(|error| sftp_error(&error))?
    else {
        for artifact in [
            format!("{path}.new"),
            format!("{path}.1"),
            format!("{directory}/journal.lock"),
        ] {
            if sftp
                .snapshot_metadata(&artifact)
                .await
                .map_err(|error| sftp_error(&error))?
                .is_some()
            {
                return Err(unavailable(
                    "The agent journal is missing with rotation artifacts present",
                ));
            }
        }
        return if sftp
            .snapshot_metadata(&path)
            .await
            .map_err(|error| sftp_error(&error))?
            .is_none()
        {
            Ok(None)
        } else {
            Err(journal_changed())
        };
    };
    let path_len = private_len(&meta, env.uid)?;

    let (header, len, offset) = with_journal(sftp, &path, env.uid, move |file, len| {
        Box::pin(async move {
            if len < path_len {
                return Err(journal_changed());
            }
            let prefix = read_window(file.as_ref(), 0, len).await?;
            let header = decode_header(&prefix)?;
            let tail_start = len.saturating_sub(u64::from(LINE_LIMIT));
            let tail = if tail_start == 0 {
                prefix
            } else {
                read_window(file.as_ref(), tail_start, len).await?
            };
            let newline = tail
                .iter()
                .rposition(|&byte| byte == b'\n')
                .ok_or_else(|| unavailable("The agent journal ends with an oversized line"))?;
            Ok((header, len, tail_start + newline as u64 + 1))
        })
    })
    .await?;

    // The old handle can survive a rename while the path serves another generation.
    let current = sftp
        .snapshot_metadata(&path)
        .await
        .map_err(|error| sftp_error(&error))?
        .ok_or_else(journal_changed)?;
    if private_len(&current, env.uid)? < len {
        return Err(journal_changed());
    }
    with_journal(sftp, &path, env.uid, move |file, current_len| {
        Box::pin(async move {
            let current_header = decode_header(&read_window(file.as_ref(), 0, current_len).await?)?;
            if current_len < len || current_header != header {
                return Err(journal_changed());
            }
            Ok(())
        })
    })
    .await?;

    Ok(Some(JournalCursor {
        generation: header.generation,
        created_ms: header.created_ms,
        offset,
    }))
}

async fn with_journal<T>(
    sftp: &dyn SftpPort,
    path: &str,
    uid: u32,
    read: impl FnOnce(Arc<dyn RemoteRead>, u64) -> BoxFuture<'static, Result<T, ExecError>> + Send,
) -> Result<T, ExecError> {
    let mut opened = OpenFile(Some(
        sftp.open_read(path)
            .await
            .map_err(|error| sftp_error(&error))?,
    ));
    let file = opened.0.as_ref().expect("opened above");
    let result = async {
        let len = private_len(
            &file
                .snapshot_metadata()
                .await
                .map_err(|error| sftp_error(&error))?,
            uid,
        )?;
        let value = read(Arc::clone(file), len).await?;
        if private_len(
            &file
                .snapshot_metadata()
                .await
                .map_err(|error| sftp_error(&error))?,
            uid,
        )? < len
        {
            return Err(journal_changed());
        }
        Ok(value)
    }
    .await;
    file.close().await;
    opened.0 = None;
    result
}

struct OpenFile(Option<Arc<dyn RemoteRead>>);

impl Drop for OpenFile {
    fn drop(&mut self) {
        if let Some(file) = self.0.take() {
            tokio::spawn(async move { file.close().await });
        }
    }
}

fn private_len(meta: &RemoteMetadata, uid: u32) -> Result<u64, ExecError> {
    if meta.kind != EntryKind::File
        || meta.owner != Some(uid)
        || meta.mode.map(|mode| mode & 0o177_777) != Some(0o100_600)
    {
        return Err(unavailable(
            "The agent journal must be a regular mode 0600 file owned by the login user",
        ));
    }
    meta.len
        .ok_or_else(|| unavailable("The host did not report the agent journal length"))
}

async fn read_window(file: &dyn RemoteRead, start: u64, end: u64) -> Result<Vec<u8>, ExecError> {
    let len = u32::try_from(end - start)
        .unwrap_or(LINE_LIMIT)
        .min(LINE_LIMIT);
    let chunk = file.chunk();
    if chunk == 0 {
        return Err(unavailable(
            "The host reported an invalid journal read limit",
        ));
    }
    let mut bytes = Vec::with_capacity(len as usize);
    let mut read = 0;
    while read < len {
        let count = (len - read).min(chunk);
        let data = file
            .read(start + u64::from(read), count)
            .await
            .map_err(|error| sftp_error(&error))?;
        if data.len() != count as usize {
            return Err(journal_changed());
        }
        bytes.extend_from_slice(&data);
        read += count;
    }
    Ok(bytes)
}

fn decode_header(bytes: &[u8]) -> Result<Header, ExecError> {
    let invalid = || unavailable("The agent journal header is missing or invalid");
    let newline = bytes
        .iter()
        .position(|&byte| byte == b'\n')
        .ok_or_else(invalid)?;
    let header: Header = serde_json::from_slice(&bytes[..newline]).map_err(|_| invalid())?;
    if header.generation == 0 {
        return Err(invalid());
    }
    Ok(header)
}

fn unavailable(reason: &str) -> ExecError {
    ExecError::Unreachable(reason.into())
}

fn journal_changed() -> ExecError {
    unavailable("The agent journal changed during the snapshot")
}

fn sftp_error(error: &SftpError) -> ExecError {
    ExecError::Unreachable(format!("Could not read the agent journal: {error}"))
}

#[cfg(test)]
mod tests;
