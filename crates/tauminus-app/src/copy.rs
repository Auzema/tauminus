// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A copy from one server to another, through this machine (spec 13.1-R2).
//!
//! A reader on the source feeds a writer on the destination. Nothing goes
//! to disk here: the bytes live in memory from the moment a read returns
//! until the write that carries them is acknowledged, and a byte budget of
//! [`BUDGET`] (8 MiB) bounds what is in memory at once. A read takes its
//! length from the budget before it is sent and the write that carries it
//! gives it back when the destination acknowledges it, so a slow
//! destination stops the reads instead of growing a queue.
//!
//! The destination writes a part file beside the target, with a record in
//! the local state folder: a copy that stops resumes from the end of the
//! prefix that was acknowledged in order, after the last
//! [`tauminus_domain::TAIL_CHECK`] bytes match on both servers.
//!
//! Complexity: n bytes in chunks of c take ceil(n / c) reads and as many
//! writes, each O(1) bookkeeping in the queues; no byte is copied, the
//! buffers move. Time is O(n / c) requests, bound by the slower link.
//! Memory is O([`BUDGET`]) whatever n is: at most [`MAX_REQUESTS`] reads and
//! as many writes are in flight, and together they hold at most the budget.

use std::collections::VecDeque;
use std::sync::Arc;

use tauminus_domain::tail_start;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};
use tokio::task::JoinHandle;

use crate::ports::{
    CopyMeta, HostCopy, RemoteRead, RemoteWrite, SftpError, SftpPort, TransferProgress,
};

/// Most bytes of file data in memory at once, per copy.
pub const BUDGET: usize = 8 * 1024 * 1024;

/// Bytes between saves of the acknowledged prefix.
const SAVE_EVERY: u64 = 32 * 1024 * 1024;

/// Most reads, and most writes, in flight at once.
const MAX_REQUESTS: usize = 64;

/// A task that stops when it is dropped, so a cancelled copy leaves no
/// request running on a handle it is about to close.
struct Task<T>(JoinHandle<T>);

impl<T> Drop for Task<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Copies `job.from` on `from` to `job.to` on `to`. Returns the bytes moved
/// this time. A cancel (the sender dropped) stops it with
/// [`SftpError::Cancelled`] and leaves the part file for a resume or a
/// discard.
///
/// # Errors
/// Whatever either server or the check of the source after the copy says.
pub async fn copy(
    from: &dyn SftpPort,
    to: &dyn SftpPort,
    job: &HostCopy,
    progress: watch::Sender<TransferProgress>,
    mut cancel: watch::Receiver<()>,
) -> Result<u64, SftpError> {
    let reader = from.open_read(&job.from).await?;
    let entry = reader.entry().clone();
    let writer = match to.open_write(job, &entry).await {
        Ok(writer) => writer,
        Err(error) => {
            reader.close().await;
            return Err(error);
        }
    };
    let outcome = tokio::select! {
        outcome = run(&reader, &writer, &progress) => outcome,
        _ = cancel.changed() => Err(SftpError::Cancelled),
    };
    let outcome = match outcome {
        Ok(moved) => finish(from, &*reader, &*writer, &job.from)
            .await
            .map(|()| moved),
        Err(error) => Err(error),
    };
    reader.close().await;
    if outcome.is_err() {
        writer.abort(job.resume).await;
    }
    outcome
}

/// The source must be the file that was copied, and the destination takes
/// the metadata both ends can keep.
async fn finish(
    from: &dyn SftpPort,
    reader: &dyn RemoteRead,
    writer: &dyn RemoteWrite,
    path: &str,
) -> Result<(), SftpError> {
    let entry = reader.entry();
    let after = from.stat(path).await?;
    if after.size != entry.size || after.modified != entry.modified {
        return Err(SftpError::Changed);
    }
    writer
        .finish(CopyMeta {
            mode: entry.mode,
            modified: entry.modified,
        })
        .await
}

/// Checks a resume point, then moves `[offset, size)`.
async fn run(
    reader: &Arc<dyn RemoteRead>,
    writer: &Arc<dyn RemoteWrite>,
    progress: &watch::Sender<TransferProgress>,
) -> Result<u64, SftpError> {
    let size = reader.entry().size;
    let mut offset = writer.offset();
    if offset > 0 {
        let from = tail_start(offset);
        let here = reader
            .read(from, u32::try_from(offset - from).unwrap_or(0))
            .await;
        let there = writer.tail(from, offset).await;
        if here.ok().as_ref() != there.as_ref() || there.is_none() {
            writer.restart().await?;
            offset = 0;
        }
    }
    progress.send_replace(TransferProgress {
        done: offset,
        total: size,
        resumed_from: offset,
    });
    pipe(reader, writer, offset, size, progress).await
}

/// One read that came back: where, its bytes, and the budget it holds.
struct Chunk {
    at: u64,
    want: usize,
    data: Vec<u8>,
    held: OwnedSemaphorePermit,
}

type Read = Task<Result<Chunk, SftpError>>;
type Write = Task<Result<u64, SftpError>>;

/// Moves `[offset, size)`: reads in order, writes in order of issue,
/// acknowledgements taken oldest first so each one extends the prefix that
/// is known whole.
async fn pipe(
    reader: &Arc<dyn RemoteRead>,
    writer: &Arc<dyn RemoteWrite>,
    offset: u64,
    size: u64,
    progress: &watch::Sender<TransferProgress>,
) -> Result<u64, SftpError> {
    let chunk = u64::from(reader.chunk().min(writer.chunk()).max(1));
    let budget = Arc::new(Semaphore::new(BUDGET));
    let mut asking: VecDeque<Read> = VecDeque::new();
    let mut waiting: VecDeque<Chunk> = VecDeque::new();
    let mut sending: VecDeque<Write> = VecDeque::new();
    let mut next = offset;
    let mut done = offset;
    let mut saved = offset;
    loop {
        while next < size && asking.len() < MAX_REQUESTS {
            let len = (size - next).min(chunk);
            let Ok(held) =
                Arc::clone(&budget).try_acquire_many_owned(u32::try_from(len).unwrap_or(u32::MAX))
            else {
                // The writes in flight give it back.
                break;
            };
            let (reader, at) = (Arc::clone(reader), next);
            let len = u32::try_from(len).unwrap_or(u32::MAX);
            asking.push_back(Task(tokio::spawn(async move {
                let data = reader.read(at, len).await?;
                Ok(Chunk {
                    at,
                    want: len as usize,
                    data,
                    held,
                })
            })));
            next += u64::from(len);
        }
        while sending.len() < MAX_REQUESTS
            && let Some(Chunk { at, data, held, .. }) = waiting.pop_front()
        {
            let writer = Arc::clone(writer);
            sending.push_back(Task(tokio::spawn(async move {
                let len = data.len() as u64;
                writer.write(at, data).await?;
                // Acknowledged: the bytes are gone and the budget is back.
                drop(held);
                Ok(len)
            })));
        }
        if asking.is_empty() && waiting.is_empty() && sending.is_empty() {
            return Ok(done - offset);
        }
        tokio::select! {
            read = front(&mut asking) => {
                asking.pop_front();
                let chunk = read?;
                // A reader gives what was asked or fails; a short answer
                // would leave a hole in the copy.
                if chunk.data.len() != chunk.want {
                    return Err(SftpError::Changed);
                }
                waiting.push_back(chunk);
            }
            write = front(&mut sending) => {
                sending.pop_front();
                let len = write?;
                done += len;
                writer.acked(done);
                progress.send_modify(|p| p.done = done);
                if done - saved >= SAVE_EVERY {
                    writer.checkpoint().await;
                    saved = done;
                }
            }
        }
    }
}

/// The oldest task of `queue`, or never when it is empty. Cancel-safe:
/// the task stays at the front until it is taken.
async fn front<T>(queue: &mut VecDeque<Task<Result<T, SftpError>>>) -> Result<T, SftpError> {
    match queue.front_mut() {
        Some(task) => (&mut task.0).await.map_err(|_| SftpError::Closed)?,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
