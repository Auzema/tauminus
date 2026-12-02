// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The two ends of a host-to-host copy: a reader on the source and the
//! partial copy on the destination, as the app's copy loop drives them.
//!
//! The destination keeps the same part file and records an upload does (a
//! `<target>.tauminus-part-<tag>` beside the target, a small record in the
//! state folder), so a stopped copy resumes. Nothing of the file's data is
//! written on this machine.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tauminus_app::ports::{
    BoxFuture, CopyMeta, EntryKind, HostCopy, RemoteEntry, RemoteRead, RemoteWrite, SftpError,
};
use tauminus_domain::{Source, Start, copy_mode, plan};

use super::{
    OpenGuard, PartRecord, Recorded, copy_hosts, copy_record_name, fresh_part, is_part_name,
    may_discard, open_resumable, owner_path, read_owner, read_part_record, read_record,
    read_remote, remove_if_file, remove_part, resumable, with_suffix, write_owner,
};
use crate::sftp::{Sftp, base_name, is_eof, server_error};

/// Opens `path` for reading, as a regular file.
pub(in crate::sftp) async fn open_read(
    sftp: Sftp,
    path: &str,
) -> Result<Arc<dyn RemoteRead>, SftpError> {
    let attrs = sftp.raw.stat(path).await.map_err(server_error)?.attrs;
    // The entry reads an unknown size as 0; a copy of "nothing" would
    // publish an empty file. Refused before the destination is touched.
    if attrs.size.is_none() {
        return Err(SftpError::Server(
            "the source host does not report the file size".into(),
        ));
    }
    let mut entry = sftp.stat_path(path).await?;
    if entry.kind != EntryKind::File {
        return Err(SftpError::Server(format!("{path} is not a file")));
    }
    base_name(path).clone_into(&mut entry.name);
    let handle = sftp
        .raw
        .open(path, OpenFlags::READ, FileAttributes::default())
        .await
        .map_err(server_error)?
        .handle;
    Ok(Arc::new(Reader {
        sftp,
        handle,
        entry,
    }))
}

struct Reader {
    sftp: Sftp,
    handle: String,
    entry: RemoteEntry,
}

impl RemoteRead for Reader {
    fn entry(&self) -> &RemoteEntry {
        &self.entry
    }

    fn chunk(&self) -> u32 {
        self.sftp.read_len
    }

    fn read(&self, offset: u64, len: u32) -> BoxFuture<'_, Result<Vec<u8>, SftpError>> {
        Box::pin(async move {
            let want = len as usize;
            let mut out: Vec<u8> = Vec::new();
            while out.len() < want {
                let rest = u32::try_from(want - out.len()).unwrap_or(len);
                let at = offset + out.len() as u64;
                match self.sftp.raw.read(self.handle.as_str(), at, rest).await {
                    // The usual reply covers the request: no second copy.
                    Ok(more) if out.is_empty() && more.data.len() == want => return Ok(more.data),
                    Ok(more) if !more.data.is_empty() && more.data.len() <= rest as usize => {
                        out.reserve_exact(want - out.len());
                        out.extend_from_slice(&more.data);
                    }
                    // The file is shorter than it was when the copy began.
                    Ok(more) if more.data.is_empty() => return Err(SftpError::Changed),
                    Ok(_) => {
                        return Err(SftpError::Server(
                            "the server sent more than was asked".into(),
                        ));
                    }
                    Err(error) if is_eof(&error) => return Err(SftpError::Changed),
                    Err(error) => return Err(server_error(error)),
                }
            }
            Ok(out)
        })
    }

    fn fstat(&self) -> BoxFuture<'_, Result<RemoteEntry, SftpError>> {
        Box::pin(async move {
            let attrs = self
                .sftp
                .raw
                .fstat(self.handle.as_str())
                .await
                .map_err(server_error)?
                .attrs;
            if attrs.size.is_none() {
                return Err(SftpError::Server(
                    "the source host does not report the file size".into(),
                ));
            }
            let mut entry = crate::sftp::entry(self.entry.name.clone(), &attrs);
            entry.kind = self.entry.kind;
            Ok(entry)
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let _ = self.sftp.raw.close(self.handle.as_str()).await;
        })
    }
}

/// The open part file.
struct Slot {
    part: String,
    handle: String,
    owner: Option<u32>,
}

struct Writer {
    sftp: Sftp,
    job: HostCopy,
    now: Source,
    record: PathBuf,
    part_record: PathBuf,
    slot: Mutex<Slot>,
    offset: AtomicU64,
    /// The prefix known whole, absolute.
    acked: AtomicU64,
    /// [`RemoteWrite::finish`] ran: nothing is left to keep or remove.
    ended: AtomicBool,
}

/// Opens the destination of `job`: the part file its record names when it
/// may continue, else a new one. Nothing is replaced until
/// [`RemoteWrite::finish`].
pub(in crate::sftp) async fn open_write(
    sftp: Sftp,
    job: &HostCopy,
    source: &RemoteEntry,
) -> Result<Arc<dyn RemoteWrite>, SftpError> {
    // `lstat`: a link at the target is replaced by the file, never written
    // through. Only a confirmed absence is an absent target.
    let existing = target_state(
        sftp.raw.lstat(job.to.as_str()).await.map(|a| a.attrs),
        job.overwrite,
    )?;
    if !job.overwrite && existing.is_some() {
        return Err(SftpError::Exists(job.to.clone()));
    }
    let now = Source {
        host: copy_hosts(job),
        path: format!("{}\n{}", job.to, job.from),
        size: source.size,
        modified: source.modified.unwrap_or(0),
    };
    tokio::fs::create_dir_all(&job.state).await?;
    let record = job.state.join(copy_record_name(&job.to_host, &job.to));
    let part_record = with_suffix(&record, ".part");
    let recorded = read_record(&record)
        .await
        .zip(read_part_record(&part_record).await);
    // Without a time from the source, a changed file cannot be told apart.
    let resumable = job.resume && source.modified.is_some();
    let kept = match &recorded {
        Some((recorded, (part, acked, owner))) if resumable && is_part_name(part, &job.to) => {
            continue_part(&sftp, recorded, &now, part, *acked, *owner).await
        }
        _ => None,
    };
    // A dropped open (a pause or a cancel) closes the handle, and removes
    // the part file only when this try made it: one it continues stays.
    let (part, handle, offset, owner, guard) = if let Some(kept) = kept {
        let guard = OpenGuard::new(&sftp, None);
        guard.set_handle(&kept.1);
        // A resumed part file is now this run's to discard. When that
        // cannot be written the handle is closed, not left open.
        if let Err(error) = write_owner(&record, job.owner).await {
            guard.disarm();
            let _ = sftp.raw.close(kept.1.as_str()).await;
            return Err(error);
        }
        (kept.0, kept.1, kept.2, kept.3, guard)
    } else {
        // The record is about to be replaced: the partial copy it names
        // goes first, or it would be left on the server with no record.
        discard_replaced(&sftp, job, recorded.as_ref(), &record).await?;
        let (part, handle, offset, owner) =
            fresh_part(&sftp, (&job.to, job.owner), &record, &part_record, &now).await?;
        let guard = OpenGuard::new(&sftp, Some(&part));
        guard.set_handle(&handle);
        (part, handle, offset, owner, guard)
    };
    guard.disarm();
    Ok(Arc::new(Writer {
        sftp,
        job: job.clone(),
        now,
        record,
        part_record,
        slot: Mutex::new(Slot {
            part,
            handle,
            owner,
        }),
        offset: AtomicU64::new(offset),
        acked: AtomicU64::new(offset),
        ended: AtomicBool::new(false),
    }))
}

/// What `lstat` of the target says: the attributes of what is there, or
/// nothing when the server says there is no such file. Every other failure
/// is the lookup's own, and something that is there with no permissions
/// reported (so not known to be anything but a regular file) cannot be
/// replaced safely: the copy could widen it.
fn target_state(
    lookup: Result<FileAttributes, russh_sftp::client::error::Error>,
    replacing: bool,
) -> Result<Option<FileAttributes>, SftpError> {
    use russh_sftp::client::error::Error as RawError;
    use russh_sftp::protocol::StatusCode;
    match lookup {
        Ok(attrs) if replacing && attrs.permissions.is_none() => Err(SftpError::Server(
            "the destination host does not report the mode of the file to replace".into(),
        )),
        Ok(attrs) => Ok(Some(attrs)),
        Err(RawError::Status(status)) if status.status_code == StatusCode::NoSuchFile => Ok(None),
        Err(error) => Err(server_error(error)),
    }
}

/// Removes the partial copy an old record names before a new record
/// replaces it. Copies keep records of their own, so the old one is of a
/// copy to this same target (maybe of another source): its partial file is
/// no use to this one and goes. A part file that a newer owner took, or
/// that cannot be removed, fails the open and keeps the old record: it is
/// never left on the server with no record. A part file whose name is not
/// one a copy gives is not trusted and is left alone.
async fn discard_replaced(
    sftp: &Sftp,
    job: &HostCopy,
    recorded: Option<&(Source, Recorded)>,
    record: &Path,
) -> Result<(), SftpError> {
    let Some((_, (part, _, _))) = recorded else {
        return Ok(());
    };
    if !is_part_name(part, &job.to) {
        return Ok(());
    }
    if !may_discard(job.owner, read_owner(record).await) {
        return Err(SftpError::Server(
            "another transfer owns the partial copy of this target; resume or cancel it first"
                .into(),
        ));
    }
    remove_part(sftp, part).await.map_err(|error| match error {
        SftpError::Closed => error,
        other => SftpError::Server(format!(
            "could not remove the earlier partial copy ({other}); it was kept"
        )),
    })
}

/// The part file of an earlier try, open to continue, when its record
/// matches the source as it is now.
async fn continue_part(
    sftp: &Sftp,
    recorded: &Source,
    now: &Source,
    part: &str,
    acked: u64,
    owner: Option<u32>,
) -> Option<(String, String, u64, Option<u32>)> {
    let size = resumable(sftp, part).await?;
    // Writes may land out of order; only the prefix acknowledged in order
    // is known whole.
    let Start::Resume { offset } = plan(Some(recorded), now, size.min(acked)) else {
        return None;
    };
    let handle = open_resumable(sftp, part, offset, owner).await?;
    Some((part.to_owned(), handle, offset, owner))
}

impl Writer {
    fn slot(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The copy is over, in place or removed: no part file or record is
    /// left to keep, and an abort has nothing to do. A copy that fails
    /// before this point keeps its part file for [`RemoteWrite::abort`]
    /// to keep or remove.
    async fn forget(&self) {
        let _ = remove_if_file(&self.record).await;
        let _ = remove_if_file(&self.part_record).await;
        let _ = remove_if_file(&owner_path(&self.record)).await;
        self.ended.store(true, Ordering::Relaxed);
    }

    /// Fails unless the open part file has no more access than `mode`,
    /// special bits included. The file's own report is the only proof: no
    /// report means no copy, and the part file stays for a resume.
    async fn verify_mode(&self, handle: &str, mode: u32) -> Result<(), SftpError> {
        let actual = match self.sftp.raw.fstat(handle).await {
            Ok(reply) => reply.attrs.permissions,
            // A lost link is not a refusal: the queue tries again.
            Err(error) => match server_error(error) {
                SftpError::Closed => return Err(SftpError::Closed),
                _ => None,
            },
        };
        check_mode(actual, mode)
    }

    /// Removes the part file and then its records. The records stay when
    /// the part file could not be removed (and was not confirmed absent), so
    /// it is never left on the server with nothing that names it.
    async fn drop_part(&self, part: &str) -> Result<(), SftpError> {
        if is_part_name(part, &self.job.to) {
            remove_part(&self.sftp, part).await?;
        }
        self.forget().await;
        Ok(())
    }

    /// The mode of the file moved aside, which the copy is judged by: its
    /// permissions, or nothing for a link (replaced, not followed). A file
    /// whose permissions are not reported is put back, and the copy fails.
    async fn judge_aside(&self, old: &str) -> Result<Option<u32>, SftpError> {
        let looked = target_state(self.sftp.raw.lstat(old).await.map(|a| a.attrs), true);
        match looked {
            Ok(Some(attrs)) if attrs.is_symlink() => Ok(None),
            Ok(Some(attrs)) => Ok(attrs.permissions),
            Ok(None) => Ok(None),
            Err(error) => Err(self.restore(old, error).await),
        }
    }

    /// Puts the file moved aside back with a rename that fails if
    /// something is at the target. Returns `error`, or one that names the
    /// file when it could not be put back.
    async fn restore(&self, old: &str, error: SftpError) -> SftpError {
        match self.sftp.raw.rename(old, self.job.to.as_str()).await {
            Ok(_) => error,
            Err(back) => {
                if matches!(error, SftpError::Closed) {
                    return error;
                }
                SftpError::Server(format!(
                    "{error}; the file that was to be replaced could not be put back \
                     ({back}) and is kept as {old}"
                ))
            }
        }
    }

    /// Sets and verifies the part file's mode and time, closes it, and
    /// moves it to the target with a rename that fails if anything is
    /// there: [`SftpError::Exists`] then.
    async fn publish(
        &self,
        part: &str,
        handle: &str,
        mode: u32,
        meta: &CopyMeta,
    ) -> Result<(), SftpError> {
        // Mode and time are set on the handle, so nothing at a path is
        // followed. A server may refuse the time (the copy goes on without
        // it) or both (the part file stays as private as it was made). The
        // mode is verified: a file is never published with more access than
        // it was meant to have.
        let time = meta.modified.and_then(|t| u32::try_from(t).ok());
        let attrs = FileAttributes {
            permissions: Some(mode),
            atime: time,
            mtime: time,
            ..FileAttributes::default()
        };
        if self.sftp.raw.fsetstat(handle, attrs).await.is_err() {
            let only_mode = FileAttributes {
                permissions: Some(mode),
                ..FileAttributes::default()
            };
            let _ = self.sftp.raw.fsetstat(handle, only_mode).await;
        }
        self.verify_mode(handle, mode).await?;
        self.sftp.raw.close(handle).await.map_err(server_error)?;
        if let Err(error) = self.sftp.raw.rename(part, self.job.to.as_str()).await {
            // The target is in the way only when it can be seen there. Any
            // other failure (a lost connection, a refusal) keeps the part
            // file and its records, so the copy resumes.
            if self.sftp.raw.lstat(self.job.to.as_str()).await.is_ok() {
                return Err(SftpError::Exists(self.job.to.clone()));
            }
            return Err(server_error(error));
        }
        Ok(())
    }

    /// The target is in the way: the partial copy goes, and the copy ends
    /// as Exists. When the part file cannot go, the records stay and the
    /// error says so.
    async fn conflict(&self, part: &str, handle: &str) -> Result<(), SftpError> {
        let _ = self.sftp.raw.close(handle).await;
        match self.drop_part(part).await {
            Ok(()) => Err(SftpError::Exists(self.job.to.clone())),
            Err(SftpError::Closed) => Err(SftpError::Closed),
            Err(error) => Err(SftpError::Server(format!(
                "{} already exists, and the partial copy could not be removed ({error}); \
                 it is kept",
                self.job.to
            ))),
        }
    }

    async fn save(&self) -> std::io::Result<()> {
        let (part, owner) = {
            let slot = self.slot();
            (slot.part.clone(), slot.owner)
        };
        PartRecord {
            path: &self.part_record,
            part: &part,
            acked: &self.acked,
            uid: owner,
        }
        .save()
        .await
    }
}

impl RemoteWrite for Writer {
    fn offset(&self) -> u64 {
        self.offset.load(Ordering::Relaxed)
    }

    fn chunk(&self) -> u32 {
        self.sftp.write_len
    }

    fn tail(&self, from: u64, to: u64) -> BoxFuture<'_, Option<Vec<u8>>> {
        let part = self.slot().part.clone();
        Box::pin(async move { read_remote(&self.sftp, &part, from, to).await })
    }

    fn restart(&self) -> BoxFuture<'_, Result<(), SftpError>> {
        Box::pin(async move {
            let (old, handle) = {
                let slot = self.slot();
                (slot.part.clone(), slot.handle.clone())
            };
            let _ = self.sftp.raw.close(handle.as_str()).await;
            // The old part file goes before its record is replaced; if it
            // cannot, the record stays and the error is the copy's.
            if is_part_name(&old, &self.job.to) {
                remove_part(&self.sftp, &old).await?;
            }
            let (part, handle, _, owner) = fresh_part(
                &self.sftp,
                (&self.job.to, self.job.owner),
                &self.record,
                &self.part_record,
                &self.now,
            )
            .await?;
            *self.slot() = Slot {
                part,
                handle,
                owner,
            };
            self.offset.store(0, Ordering::Relaxed);
            self.acked.store(0, Ordering::Relaxed);
            Ok(())
        })
    }

    fn write(&self, offset: u64, data: Vec<u8>) -> BoxFuture<'_, Result<(), SftpError>> {
        let handle = self.slot().handle.clone();
        Box::pin(async move {
            self.sftp
                .raw
                .write(handle, offset, data)
                .await
                .map(drop)
                .map_err(server_error)
        })
    }

    fn acked(&self, upto: u64) {
        self.acked.fetch_max(upto, Ordering::Relaxed);
    }

    fn checkpoint(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let _ = self.save().await;
        })
    }

    fn finish(&self, meta: CopyMeta) -> BoxFuture<'_, Result<(), SftpError>> {
        Box::pin(async move {
            let (part, handle) = {
                let slot = self.slot();
                (slot.part.clone(), slot.handle.clone())
            };
            // The target as it is now, not as it was when the copy opened.
            let current = target_state(
                self.sftp
                    .raw
                    .lstat(self.job.to.as_str())
                    .await
                    .map(|a| a.attrs),
                self.job.overwrite,
            )?;
            if !self.job.overwrite && current.is_some() {
                return self.conflict(&part, &handle).await;
            }
            // Replacing is a swap that fixes the file whose mode this
            // copy is judged by: it is moved aside under a private name
            // (a rename that fails if the name is taken), judged there, and
            // the part is then published with a rename that fails if
            // anything is at the target. SFTP has no conditional replace,
            // and a replace after a look would publish a wider file over
            // one that appeared since. The cost: while it runs the target
            // path does not exist, and a crash then leaves the old file
            // under its `.tauminus-old-` name.
            let mut aside = None;
            let mut judged_by = None;
            if self.job.overwrite && current.is_some() {
                if current.as_ref().is_some_and(FileAttributes::is_dir) {
                    return Err(SftpError::Server(format!(
                        "{} is a folder, and a copy does not replace a folder",
                        self.job.to
                    )));
                }
                plan_publish(
                    true,
                    true,
                    rename_refuses_existing(&self.sftp, &self.job.to).await?,
                )?;
                let name = format!("{}{OLD}-{:016x}", self.job.to, tag());
                match self
                    .sftp
                    .raw
                    .rename(self.job.to.as_str(), name.as_str())
                    .await
                {
                    Ok(_) => {
                        judged_by = self.judge_aside(&name).await?;
                        aside = Some(name);
                    }
                    // Gone meanwhile: nothing to replace.
                    Err(error) if is_absent(&error) => {}
                    Err(error) => return Err(server_error(error)),
                }
            }
            let mode = copy_mode(meta.mode, judged_by);
            let published = self.publish(&part, &handle, mode, &meta).await;
            match (published, aside) {
                (Ok(()), None) => {
                    self.forget().await;
                    Ok(())
                }
                (Ok(()), Some(old)) => {
                    // Best effort: the copy is in place.
                    if let Err(error) = self.sftp.raw.remove(old.as_str()).await {
                        tracing::warn!(%old, ?error, "the file a copy replaced could not be removed");
                    }
                    self.forget().await;
                    Ok(())
                }
                (Err(SftpError::Exists(_)), None) if !self.job.overwrite => {
                    self.conflict(&part, &handle).await
                }
                (Err(SftpError::Exists(_)), None) => Err(SftpError::Server(
                    "a file appeared at the target while the copy was finishing, \
                     so it was not replaced; try again"
                        .into(),
                )),
                (Err(SftpError::Exists(_)), Some(old)) => Err(SftpError::Server(format!(
                    "a file appeared at {} while the copy was finishing, so it was not \
                     replaced; the file it was to replace is kept as {old}",
                    self.job.to
                ))),
                (Err(error), Some(old)) => Err(self.restore(&old, error).await),
                (Err(error), None) => Err(error),
            }
        })
    }

    fn abort(&self, keep: bool) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            if self.ended.load(Ordering::Relaxed) {
                return;
            }
            let (part, handle) = {
                let slot = self.slot();
                (slot.part.clone(), slot.handle.clone())
            };
            let _ = self.sftp.raw.close(handle.as_str()).await;
            if keep {
                // A resume starts where every byte before is known written.
                let _ = self.save().await;
            } else {
                // Nothing will come back for it: leave no partial file. One
                // that cannot be removed keeps its records, for a later
                // discard.
                if self.drop_part(&part).await.is_err() {
                    let _ = self.save().await;
                }
            }
        })
    }
}

/// Name part of a file a copy moved aside while it replaces it.
const OLD: &str = ".tauminus-old";

fn tag() -> u64 {
    use rand::RngExt;
    rand::rng().random()
}

fn is_absent(error: &russh_sftp::client::error::Error) -> bool {
    use russh_sftp::client::error::Error as RawError;
    matches!(error, RawError::Status(s) if s.status_code == russh_sftp::protocol::StatusCode::NoSuchFile)
}

/// What a copy does with the target. An absent target is published with a
/// rename that fails if one appears. A present one is swapped aside, which
/// needs a rename that fails if its destination exists: a server whose
/// rename replaces cannot do that safely, and the file is not replaced.
fn plan_publish(
    present: bool,
    overwrite: bool,
    rename_refuses_existing: bool,
) -> Result<(), SftpError> {
    if present && overwrite && !rename_refuses_existing {
        return Err(SftpError::Server(
            "this server cannot replace a file safely; delete it first or copy to another name"
                .into(),
        ));
    }
    Ok(())
}

/// Whether this server's `rename` fails when its destination exists, tried
/// on two new files beside the target and removed again.
async fn rename_refuses_existing(sftp: &Sftp, target: &str) -> Result<bool, SftpError> {
    let tag = tag();
    let (a, b) = (
        format!("{target}.tauminus-probe-{tag:016x}-a"),
        format!("{target}.tauminus-probe-{tag:016x}-b"),
    );
    let mut made = Vec::new();
    let mut outcome = Ok(false);
    for name in [&a, &b] {
        let created = sftp
            .raw
            .open(
                name.as_str(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                FileAttributes {
                    permissions: Some(0o600),
                    ..FileAttributes::default()
                },
            )
            .await;
        match created {
            Ok(opened) => {
                let _ = sftp.raw.close(opened.handle.as_str()).await;
                made.push(name.clone());
            }
            Err(error) => {
                outcome = Err(server_error(error));
                break;
            }
        }
    }
    if outcome.is_ok() {
        outcome = Ok(sftp.raw.rename(a.as_str(), b.as_str()).await.is_err());
    }
    for name in &made {
        let _ = sftp.raw.remove(name.as_str()).await;
    }
    outcome
}

/// Whether the permission bits a server reports for the part file (all of
/// them: setuid, setgid and sticky too) are within `requested`.
fn check_mode(actual: Option<u32>, requested: u32) -> Result<(), SftpError> {
    let Some(actual) = actual.map(|p| p & 0o7777) else {
        return Err(SftpError::Server(format!(
            "the destination host did not confirm the file's mode, so the copy \
             (asked to be {requested:04o}) was not published"
        )));
    };
    if actual & !requested == 0 {
        return Ok(());
    }
    Err(SftpError::Server(format!(
        "the destination host would not set the file's mode to {requested:04o} \
         (it is {actual:04o}), so the copy was not published"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(code: russh_sftp::protocol::StatusCode) -> russh_sftp::client::error::Error {
        russh_sftp::client::error::Error::Status(russh_sftp::protocol::Status {
            id: 1,
            status_code: code,
            error_message: String::new(),
            language_tag: String::new(),
        })
    }

    #[test]
    fn a_server_whose_rename_replaces_cannot_replace_a_file_safely() {
        assert!(plan_publish(true, true, true).is_ok());
        let Err(SftpError::Server(why)) = plan_publish(true, true, false) else {
            panic!("an existing file must not be replaced");
        };
        assert!(why.contains("cannot replace a file safely"), "{why}");
        // An absent target, or no replacing, never needs it.
        assert!(plan_publish(false, true, false).is_ok());
        assert!(plan_publish(true, false, false).is_ok());
    }

    #[test]
    fn only_a_confirmed_absence_is_an_absent_target() {
        use russh_sftp::protocol::StatusCode;
        assert!(matches!(
            target_state(Err(status(StatusCode::NoSuchFile)), true),
            Ok(None)
        ));
        // Any other failed lookup is the lookup's own: nothing is replaced.
        for code in [
            StatusCode::PermissionDenied,
            StatusCode::Failure,
            StatusCode::ConnectionLost,
        ] {
            assert!(target_state(Err(status(code)), true).is_err(), "{code:?}");
            assert!(target_state(Err(status(code)), false).is_err(), "{code:?}");
        }
        let timeout = target_state(Err(russh_sftp::client::error::Error::Timeout), true);
        assert!(matches!(timeout, Err(SftpError::Closed)), "{timeout:?}");
        // What is there must say its permissions before it is replaced.
        let silent = FileAttributes::default();
        let Err(SftpError::Server(why)) = target_state(Ok(silent.clone()), true) else {
            panic!("a target without permissions must be refused");
        };
        assert!(why.contains("mode"), "{why}");
        assert!(matches!(target_state(Ok(silent), false), Ok(Some(_))));
        let known = FileAttributes {
            permissions: Some(0o100_600),
            ..FileAttributes::default()
        };
        assert!(matches!(target_state(Ok(known), true), Ok(Some(_))));
    }

    #[test]
    fn the_mode_must_be_confirmed_and_no_wider_than_asked() {
        assert!(check_mode(Some(0o600), 0o600).is_ok());
        assert!(
            check_mode(Some(0o100_400), 0o644).is_ok(),
            "the file type is not a mode"
        );
        assert!(check_mode(Some(0o400), 0o644).is_ok(), "narrower is fine");
        // Wider, by a permission bit or by a special bit.
        assert!(check_mode(Some(0o600), 0o400).is_err());
        assert!(check_mode(Some(0o4600), 0o600).is_err(), "setuid is wider");
        assert!(check_mode(Some(0o2600), 0o600).is_err(), "setgid is wider");
        assert!(check_mode(Some(0o1600), 0o600).is_err(), "sticky is wider");
        assert!(check_mode(Some(0o4600), 0o4755).is_ok());
        // No report: nothing is assumed.
        let Err(SftpError::Server(why)) = check_mode(None, 0o600) else {
            panic!("an omitted mode must fail");
        };
        assert!(why.contains("did not confirm"), "{why}");
    }
}
