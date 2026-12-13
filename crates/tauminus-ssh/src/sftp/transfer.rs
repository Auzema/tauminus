// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Downloads and uploads, pipelined, resumable.
//!
//! A download writes `<file>.tauminus-part`, created new and private, with
//! a record beside it of the host, remote path, size, and modification
//! time it copies. An upload writes `<file>.tauminus-part` on the server
//! and keeps its record in a local state directory. A resume needs the
//! record to match the source as it is now and the last 64 KiB before the
//! resume point to match on both sides (`tauminus_domain::plan`);
//! anything else starts over, so two versions are never spliced together.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use russh_sftp::client::error::Error as RawError;
use russh_sftp::protocol::{FileAttributes, OpenFlags};
use tauminus_app::ports::{
    Download, DownloadReceipt, EntryKind, HostCopy, OWNER_ID_BITS, SftpError, TransferJob,
    TransferProgress, Upload,
};
use tauminus_domain::{Source, Start, plan, tail_start};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::watch;

use super::{InFlight, Sftp, is_eof, server_error};

mod exclusive_copy;
mod relay;
pub use relay::{RemoteSwapInfo, read_remote_swap_info};

pub(super) use relay::{open_read, open_write};

const PART: &str = ".tauminus-part";
const RECORD_VERSION: &str = "tauminus-part 1";

async fn canonical_location(sftp: &Sftp, path: &str) -> Result<(), SftpError> {
    use tauminus_app::ports::SftpPort as _;
    if sftp.canonicalize(path).await? == path {
        Ok(())
    } else {
        Err(SftpError::Changed)
    }
}

async fn check_download_source(sftp: &Sftp, job: &Download) -> Result<(), SftpError> {
    if job.local.held_by_selection() {
        canonical_location(sftp, &job.remote).await?;
    }
    Ok(())
}

async fn upload_parent(sftp: &Sftp, job: &Upload) -> Result<(), SftpError> {
    if job.local.held_by_selection() {
        canonical_location(
            sftp,
            tauminus_domain::remote_parent(&job.remote).ok_or(SftpError::Changed)?,
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn download(
    sftp: &Sftp,
    job: &Download,
    progress: watch::Sender<TransferProgress>,
    mut cancel: watch::Receiver<()>,
    interactive: bool,
    approval: Option<tauminus_app::FileVersion>,
) -> Result<DownloadReceipt, SftpError> {
    check_download_source(sftp, job).await?;
    // One stat: the size it reports is the most this copies.
    let remote = sftp.stat_path(&job.remote).await?;
    if remote.kind != EntryKind::File {
        return Err(SftpError::Server(format!("{} is not a file", job.remote)));
    }
    if job.max.is_some_and(|max| remote.size > max) {
        return Err(SftpError::TooLarge(job.remote.clone()));
    }
    let baseline = download_baseline(job, approval).await?;
    let (mut file, part, record, offset) = open_download_part(sftp, job, &remote).await?;
    progress.send_replace(TransferProgress {
        done: offset,
        total: remote.size,
        resumed_from: offset,
    });
    check_download_source(sftp, job).await?;
    let handle = sftp
        .raw
        .open(
            job.remote.as_str(),
            OpenFlags::READ,
            FileAttributes::default(),
        )
        .await
        .map_err(server_error)?
        .handle;
    let copied = tokio::select! {
        copied = read_into(sftp, &handle, offset, remote.size, &mut file, &progress) => copied,
        _ = cancel.changed() => Err(SftpError::Cancelled),
    };
    let _ = sftp.raw.close(handle.as_str()).await;
    let copied = copied?;
    check_download_source(sftp, job).await?;
    // The copy is the file only if the file did not change while it ran.
    let after = sftp.stat_path(&job.remote).await?;
    if after.size != remote.size || after.modified != remote.modified {
        return Err(SftpError::Changed);
    }
    file.flush().await?;
    file.sync_all().await?;
    // The partial copy at that name must still be the file written: if
    // another transfer replaced it meanwhile, moving it would put the
    // wrong bytes in place.
    if !same_file(&file, &part).await {
        return Err(SftpError::Changed);
    }
    let file = file.into_std().await;
    if let Some(seconds) = remote.modified {
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(seconds))?;
    }
    let staged = file.metadata()?;
    #[cfg(not(unix))]
    drop(file);
    if cancel.has_changed().unwrap_or(true) {
        return Err(SftpError::Cancelled);
    }
    let mut warning = None;
    let fresh = if let (Some(approval), Some(baseline)) = (approval, baseline) {
        let recovery = job.recovery.clone();
        let stage = part.clone();
        let destination = job.local.clone();
        warning = tokio::task::spawn_blocking(move || {
            if cancel.has_changed().unwrap_or(true) {
                return Err(SftpError::Cancelled);
            }
            tauminus_pty::publish_download_replacement(
                &stage,
                &staged,
                &destination,
                approval,
                &baseline,
                recovery.as_deref(),
            )
        })
        .await
        .map_err(std::io::Error::other)??;
        false
    } else {
        commit(
            &part,
            &job.local,
            job.overwrite,
            interactive,
            staged,
            remote.mode,
            cancel,
        )
        .await?
    };
    #[cfg(unix)]
    if fresh && let Some(mode) = remote.mode {
        use std::os::unix::fs::PermissionsExt as _;
        // Only widen a newly published file, through the handle we wrote.
        file.set_permissions(std::fs::Permissions::from_mode(mode & 0o777))?;
    }
    #[cfg(not(unix))]
    let _ = fresh;
    remove_download_records(&record, approval.map(|_| job.local.as_ref()), &mut warning).await;
    Ok(DownloadReceipt {
        bytes: copied,
        warning,
    })
}

async fn download_baseline(
    job: &Download,
    approval: Option<tauminus_app::FileVersion>,
) -> Result<Option<std::fs::Metadata>, SftpError> {
    let baseline = if let Some(approval) = approval {
        match tokio::fs::symlink_metadata(&job.local).await {
            Ok(metadata) if approval.matches_local_metadata(&metadata) => Some(metadata),
            Ok(_) => return Err(SftpError::Exists(job.local.display().to_string())),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(SftpError::Exists(job.local.display().to_string()));
            }
            Err(error) => return Err(error.into()),
        }
    } else {
        None
    };
    if !job.overwrite && tokio::fs::symlink_metadata(&job.local).await.is_ok() {
        return Err(SftpError::Exists(job.local.display().to_string()));
    }
    Ok(baseline)
}

async fn open_download_part(
    sftp: &Sftp,
    job: &Download,
    remote: &tauminus_app::ports::RemoteEntry,
) -> Result<(tokio::fs::File, PathBuf, PathBuf, u64), SftpError> {
    let now = Source {
        host: job.host.clone(),
        path: job.remote.clone(),
        size: remote.size,
        modified: remote.modified.unwrap_or(0),
    };
    let part = with_suffix(&job.local, PART);
    let record = with_suffix(&part, ".info");
    let partial = private_file_len(&part).await;
    // Without a time from the server, a changed file cannot be told apart.
    let recorded = if job.resume && remote.modified.is_some() {
        read_record(&record).await
    } else {
        None
    };
    let mut start = plan(recorded.as_ref(), &now, partial);
    if let Start::Resume { offset } = start {
        let from = tail_start(offset);
        let here = read_local(&part, from, offset).await;
        let there = read_remote(sftp, &job.remote, from, offset).await;
        if here.is_none() || here != there {
            start = Start::Fresh;
        }
    }
    let (file, offset) = match start {
        Start::Resume { offset } => {
            let mut file = open_private(&part).await?;
            // A resumed part file is now this run's to discard.
            write_owner(&record, job.owner).await?;
            file.set_len(offset).await?;
            file.seek(std::io::SeekFrom::Start(offset)).await?;
            (file, offset)
        }
        Start::Fresh => {
            remove_if_file(&part).await?;
            remove_if_file(&record).await?;
            let file = create_private(&part).await?;
            write_record(&record, &now).await?;
            write_owner(&record, job.owner).await?;
            (file, 0)
        }
    };
    Ok((file, part, record, offset))
}

/// A replacement has already reached its destination. Attempt both removals
/// and keep any earlier recovery warning when a resume record remains.
async fn remove_download_records(
    record: &Path,
    replacement: Option<&Path>,
    warning: &mut Option<String>,
) {
    use std::fmt::Write as _;
    let owner = owner_path(record);
    for path in [record, &owner] {
        if let Err(error) = tokio::fs::remove_file(path).await
            && error.kind() != std::io::ErrorKind::NotFound
            && let Some(destination) = replacement
        {
            let note = warning
                .get_or_insert_with(|| format!("Replacement reached {}.", destination.display()));
            let _ = write!(
                note,
                " Could not remove download record {} ({error}).",
                path.display()
            );
        }
    }
}

/// What [`download`] or [`upload`] would do for `job` now, without moving
/// a byte. The tail comparison needs the file's bytes and runs at the
/// start of the transfer.
pub(super) async fn resume_plan(sftp: &Sftp, job: &TransferJob) -> Result<Start, SftpError> {
    match job {
        TransferJob::Download(job) => {
            let remote = sftp.stat_path(&job.remote).await?;
            if remote.kind != EntryKind::File || !job.resume || remote.modified.is_none() {
                return Ok(Start::Fresh);
            }
            let now = Source {
                host: job.host.clone(),
                path: job.remote.clone(),
                size: remote.size,
                modified: remote.modified.unwrap_or(0),
            };
            let part = with_suffix(&job.local, PART);
            let recorded = read_record(&with_suffix(&part, ".info")).await;
            Ok(plan(recorded.as_ref(), &now, private_file_len(&part).await))
        }
        TransferJob::Copy(job) => {
            // Against its own record: the source is not at hand on this
            // session, so a source that changed since is only found when the
            // copy starts and turns the resume into a fresh start.
            let record = job.state.join(copy_record_name(&job.to_host, &job.to));
            let recorded = if job.resume {
                read_record(&record)
                    .await
                    .zip(read_part_record(&with_suffix(&record, ".part")).await)
            } else {
                None
            };
            // A record made with other logins is of another source.
            let recorded = recorded.filter(|(source, _)| source.host == copy_hosts(job));
            let Some((source, (part, acked, _owner))) = recorded else {
                return Ok(Start::Fresh);
            };
            if !is_part_name(&part, &job.to) {
                return Ok(Start::Fresh);
            }
            let Some(size) = resumable(sftp, &part).await else {
                return Ok(Start::Fresh);
            };
            Ok(plan(Some(&source), &source, size.min(acked)))
        }
        TransferJob::Upload(job) => {
            let (file, _) = open_selected_upload_source(&job.local).await?;
            let local = file.metadata().await?;
            let now = Source {
                host: job.host.clone(),
                path: upload_source_key(job),
                size: local.len(),
                modified: modified_nanos(&local),
            };
            let record = job.state.join(record_name(&job.host, &job.remote));
            let recorded = if job.resume {
                read_record(&record)
                    .await
                    .zip(read_part_record(&with_suffix(&record, ".part")).await)
            } else {
                None
            };
            let Some((source, (part, acked, _owner))) = recorded else {
                return Ok(Start::Fresh);
            };
            if !is_part_name(&part, &job.remote) {
                return Ok(Start::Fresh);
            }
            let Some(size) = resumable(sftp, &part).await else {
                return Ok(Start::Fresh);
            };
            Ok(plan(Some(&source), &now, size.min(acked)))
        }
    }
}

/// Whether `part` is a name [`fresh_part`] gives a partial upload of
/// `remote`: the target, the part marker, a dash and 16 hex digits. A
/// record that names anything else is not trusted to delete a file.
fn is_part_name(part: &str, remote: &str) -> bool {
    part.strip_prefix(remote)
        .and_then(|rest| rest.strip_prefix(PART))
        .and_then(|rest| rest.strip_prefix('-'))
        .is_some_and(|tag| tag.len() == 16 && tag.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Removes what a transfer of `job` left half done: the partial file and
/// its record. A download's are beside the local file and an upload's are
/// a partial file on the server, named by the record, and the record in the
/// state folder. The finished file at the destination is never touched.
pub(super) async fn discard(sftp: &Sftp, job: &TransferJob) -> Result<(), SftpError> {
    match job {
        TransferJob::Download(job) => {
            let part = with_suffix(&job.local, PART);
            let record = with_suffix(&part, ".info");
            // A part file with no record of ours is not ours, and a record
            // of another source belongs to another transfer to this file.
            if read_record(&record)
                .await
                .is_some_and(|source| download_is_for(&source, job))
                && may_discard(job.owner, read_owner(&record).await)
            {
                remove_if_file(&part).await?;
                remove_if_file(&record).await?;
                remove_if_file(&owner_path(&record)).await?;
            }
        }
        TransferJob::Upload(job) => {
            if let Some(swap) = upload_swap(job) {
                relay::reconcile_swap(sftp, &swap, false).await?;
            }
            let record = job.state.join(record_name(&job.host, &job.remote));
            discard_upload(sftp, job, &record).await?;
        }
        TransferJob::Copy(job) => {
            // A swap cut short leaves the original under another name:
            // it is put back first, or its loss is reported.
            relay::reconcile_swap(sftp, job, false).await?;
            discard_remote(
                sftp,
                state_record(&job.state, copy_record_name(&job.to_host, &job.to)),
                &job.to,
                job.owner,
                |source| copy_is_for(source, job),
            )
            .await?;
        }
    }
    Ok(())
}

/// The path of a record named `name` in the state folder `state`.
fn state_record(state: &Path, name: String) -> PathBuf {
    state.join(name)
}

/// Removes the partial file on the server that `record` names, and the
/// records, unless the record is of another
/// transfer (`is_for` says whose it is) or of a newer owner. A part file
/// that cannot be removed keeps its records, so a later try or a resume
/// still finds it.
async fn discard_remote(
    sftp: &Sftp,
    record: PathBuf,
    remote: &str,
    owner: u64,
    is_for: impl Fn(&Source) -> bool,
) -> Result<(), SftpError> {
    let part_record = with_suffix(&record, ".part");
    if read_record(&record)
        .await
        .is_some_and(|source| !is_for(&source))
        || !may_discard(owner, read_owner(&record).await)
    {
        return Ok(());
    }
    if let Some((part, _, _)) = read_part_record(&part_record).await
        && is_part_name(&part, remote)
    {
        remove_part(sftp, &part).await?;
    }
    remove_if_file(&part_record).await?;
    remove_if_file(&record).await?;
    remove_if_file(&owner_path(&record)).await?;
    Ok(())
}

/// Cancellation revokes the current stage before contacting the server.
async fn discard_upload(sftp: &Sftp, job: &Upload, record: &Path) -> Result<(), SftpError> {
    if retire_upload_stage(job, record).await? {
        discard_invalid_upload_part(sftp, record, &job.remote).await?;
    }
    Ok(())
}

/// Move the writable receipt out of resume discovery before remote cleanup.
/// An older job leaves the active owner's records alone.
async fn retire_upload_stage(job: &Upload, record: &Path) -> Result<bool, SftpError> {
    if !may_discard(job.owner, read_owner(record).await)
        || read_record(record)
            .await
            .is_some_and(|source| !upload_is_for(&source, job))
    {
        return Ok(false);
    }
    let active = with_suffix(record, ".part");
    match tokio::fs::symlink_metadata(&active).await {
        Ok(_) => archive_upload_receipt(job, record, &active).await?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    remove_if_file(record).await?;
    remove_if_file(&owner_path(record)).await?;
    Ok(true)
}

async fn archive_upload_receipt(
    job: &Upload,
    record: &Path,
    active: &Path,
) -> Result<(), SftpError> {
    let (part, _, _) = read_part_record(active)
        .await
        .filter(|(part, _, _)| is_part_name(part, &job.remote))
        .ok_or_else(|| {
            SftpError::Local(std::io::Error::other("Invalid writable upload receipt"))
        })?;
    let directory = with_suffix(record, ".discards");
    match tokio::fs::create_dir(&directory).await {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            if !tokio::fs::symlink_metadata(&directory).await?.is_dir() {
                return Err(SftpError::Local(std::io::Error::other(
                    "Invalid upload receipt directory",
                )));
            }
        }
        Err(error) => return Err(error.into()),
    }
    let tag = part.rsplit_once('-').expect("validated stage name").1;
    tokio::fs::rename(active, directory.join(tag)).await?;
    Ok(())
}

/// Retry legacy and current deletion receipts independently of resume discovery.
async fn discard_invalid_upload_part(
    sftp: &Sftp,
    record: &Path,
    remote: &str,
) -> Result<(), SftpError> {
    let legacy = with_suffix(record, ".discard");
    let legacy_result = match tokio::fs::symlink_metadata(&legacy).await {
        Ok(_) => discard_receipt(sftp, &legacy, remote).await,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    };
    // A locked legacy stage must not prevent other receipts from being processed.
    if matches!(legacy_result, Err(SftpError::Closed)) {
        return legacy_result;
    }
    let current_result = discard_stage_directory(sftp, record, remote).await;
    current_result.and(legacy_result)
}

async fn discard_stage_directory(
    sftp: &Sftp,
    record: &Path,
    remote: &str,
) -> Result<(), SftpError> {
    let directory = with_suffix(record, ".discards");
    match tokio::fs::symlink_metadata(&directory).await {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(SftpError::Local(std::io::Error::other(
                "Invalid upload receipt directory",
            )));
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.into()),
    }
    let mut entries = tokio::fs::read_dir(&directory).await?;
    let mut failure = None;
    while let Some(entry) = entries.next_entry().await? {
        let name = entry.file_name();
        if !name
            .to_str()
            .is_some_and(|tag| tag.len() == 16 && tag.bytes().all(|ch| ch.is_ascii_hexdigit()))
        {
            return Err(SftpError::Local(std::io::Error::other(
                "Invalid upload receipt name",
            )));
        }
        match discard_receipt(sftp, &entry.path(), remote).await {
            Ok(()) => {}
            Err(SftpError::Closed) => return Err(SftpError::Closed),
            Err(error) => failure = Some(error),
        }
    }
    if let Some(error) = failure {
        return Err(error);
    }
    drop(entries);
    tokio::fs::remove_dir(directory).await?;
    Ok(())
}

async fn discard_receipt(sftp: &Sftp, pending: &Path, remote: &str) -> Result<(), SftpError> {
    let (part, _, uid) = read_part_record(pending)
        .await
        .filter(|(part, _, _)| is_part_name(part, remote))
        .ok_or_else(|| {
            SftpError::Local(std::io::Error::other(
                "Invalid pending upload cleanup receipt",
            ))
        })?;
    remove_part_if(sftp, &part, |attrs| match (uid, attrs.uid) {
        _ if attrs.permissions.unwrap_or(0) & 0o170_000 == 0 => Err(SftpError::Server(format!(
            "Could not verify the file type of the upload stage at {part}. Its cleanup receipt was kept."
        ))),
        (Some(recorded), Some(current)) => Ok(recorded == current),
        _ => Err(SftpError::Server(format!(
            "Could not verify the owner of the upload stage at {part}. Its cleanup receipt was kept."
        ))),
    }).await?;
    remove_if_file(pending).await?;
    Ok(())
}

/// The file beside a record that names who owns the part file.
fn owner_path(record: &Path) -> PathBuf {
    with_suffix(record, ".owner")
}

/// Records `owner` beside `record`, replacing an earlier one. Nothing is
/// written for owner 0.
async fn write_owner(record: &Path, owner: u64) -> Result<(), SftpError> {
    if owner == 0 {
        return Ok(());
    }
    let path = owner_path(record);
    let next = with_suffix(&path, ".next");
    remove_if_file(&next).await?;
    let mut file = create_private(&next).await?;
    file.write_all(format!("{owner}\n").as_bytes()).await?;
    file.sync_all().await?;
    drop(file);
    tokio::fs::rename(&next, &path).await?;
    Ok(())
}

async fn read_owner(record: &Path) -> Option<u64> {
    let path = owner_path(record);
    let text = read_private_text(&path, 64).await?;
    text.trim().parse().ok()
}

/// Whether a job of `owner` may remove a part file recorded for
/// `recorded`: unless both are known and differ. An owner of an earlier run
/// of the program (the bits above [`OWNER_ID_BITS`]) is gone, so what it
/// left is anyone's to remove.
fn may_discard(owner: u64, recorded: Option<u64>) -> bool {
    owner == 0
        || recorded
            .is_none_or(|r| r == 0 || r == owner || r >> OWNER_ID_BITS != owner >> OWNER_ID_BITS)
}

/// Whether `source`, the record beside a partial download, was made for
/// `job`: the same host and remote file.
fn download_is_for(source: &Source, job: &Download) -> bool {
    source.host == job.host && source.path == job.remote
}

/// Whether `source`, the record of a partial upload, was made for `job`:
/// the same host, remote file and local file.
fn upload_location(job: &Upload) -> String {
    format!("{}\n{}", job.remote, job.local.display())
}

/// Names survive process restart. For native selections the durable match
/// also identifies the actual file. NUL cannot occur in either pathname.
fn upload_source_key(job: &Upload) -> String {
    let location = upload_location(job);
    match job.local.selected_file {
        Some(id) => format!("{location}\0file-id:{}:{}", id.device, id.inode),
        None => location,
    }
}

fn upload_is_for(source: &Source, job: &Upload) -> bool {
    // Ownership permits cleanup of a legacy or replaced-file receipt. Only
    // the full source key participates in the decision to reuse file bytes.
    let location = source
        .path
        .split_once("\0file-id:")
        .map_or(source.path.as_str(), |(path, _)| path);
    source.host == job.host && location == upload_location(job)
}

/// Removes the partial upload `part` if it is a regular file of its own.
/// Fine when it is not there; any other failure, such as a lost
/// connection, is returned.
async fn remove_part(sftp: &Sftp, part: &str) -> Result<(), SftpError> {
    remove_part_if(sftp, part, |_| Ok(true)).await
}

async fn remove_part_if(
    sftp: &Sftp,
    part: &str,
    can_remove: impl FnOnce(&FileAttributes) -> Result<bool, SftpError>,
) -> Result<(), SftpError> {
    let gone = |error: &RawError| matches!(error, RawError::Status(s) if s.status_code == russh_sftp::protocol::StatusCode::NoSuchFile);
    match sftp.raw.lstat(part).await {
        Ok(found)
            if can_remove(&found.attrs)?
                && found.attrs.is_regular()
                && !found.attrs.is_symlink() => {}
        Ok(_) => return Ok(()),
        Err(error) if gone(&error) => return Ok(()),
        Err(error) => return Err(server_error(error)),
    }
    match sftp.raw.remove(part).await {
        Ok(_) => Ok(()),
        Err(error) if gone(&error) => Ok(()),
        Err(error) => Err(server_error(error)),
    }
}

/// Whether `source`, the record of a partial host-to-host copy, was made
/// for `job`: the same two hosts and the same two files.
fn copy_is_for(source: &Source, job: &HostCopy) -> bool {
    source.host == copy_hosts(job) && source.path == format!("{}\n{}", job.to, job.from)
}

/// The two hosts of a copy and the logins they resolve to, as its record
/// keeps them.
fn copy_hosts(job: &HostCopy) -> String {
    format!(
        "{}\n{}\n{}\n{}",
        job.from_host, job.to_host, job.from_login, job.to_login
    )
}

#[cfg(unix)]
async fn same_file(open: &tokio::fs::File, path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (
        open.metadata().await,
        tokio::fs::symlink_metadata(path).await,
    ) {
        (Ok(a), Ok(b)) => a.dev() == b.dev() && a.ino() == b.ino(),
        _ => false,
    }
}

/// Windows refuses to delete a file another handle has open, so the name
/// cannot have been taken over.
#[cfg(not(unix))]
async fn same_file(_open: &tokio::fs::File, path: &Path) -> bool {
    tokio::fs::symlink_metadata(path).await.is_ok()
}

/// Puts a finished partial copy in place: replacing what is there only
/// when asked to. True when the final name was created exclusively.
async fn commit(
    part: &Path,
    local: &Path,
    overwrite: bool,
    interactive: bool,
    staged: std::fs::Metadata,
    mode: Option<u32>,
    cancel: watch::Receiver<()>,
) -> Result<bool, SftpError> {
    if interactive && !overwrite {
        let from = part.to_owned();
        let to = local.to_owned();
        return tokio::task::spawn_blocking(move || {
            tauminus_pty::publish_new_local_file(&from, &to, &staged, mode, &|| {
                cancel.has_changed().unwrap_or(true)
            })
        })
        .await
        .map_err(std::io::Error::other)?;
    }
    match tokio::fs::hard_link(part, local).await {
        Ok(()) => {
            tokio::fs::remove_file(part).await?;
            return Ok(true);
        }
        Err(_) if overwrite => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(SftpError::Exists(local.display().to_string()));
        }
        // FAT, exFAT, and some network shares have no hard links.
        Err(error)
            if !interactive
                && matches!(
                    error.kind(),
                    std::io::ErrorKind::Unsupported | std::io::ErrorKind::PermissionDenied
                ) =>
        {
            if tokio::fs::symlink_metadata(local).await.is_ok() {
                return Err(SftpError::Exists(local.display().to_string()));
            }
        }
        Err(error) => return Err(error.into()),
    }
    tokio::fs::rename(part, local).await?;
    Ok(false)
}

/// A read request's offset, length, when it was sent, and its reply.
type Read = (u64, u32, Instant, Result<Vec<u8>, RawError>);

/// How many bytes a transfer keeps in flight: two round trips of the rate
/// measured over the last second, as BBR sizes its window. With the round
/// trip at its floor, each round doubles what is sent until the link's
/// queue starts to fill; then the rate stops growing and so does the
/// window. Data past that only waits in queues, where a folder listing or
/// a shell on the same connection would wait behind it, and a request's
/// 30 s timer starts when it is queued. Keeps 128 KiB for its first
/// second, then stays within 32 KiB
/// and 8 MiB; requests shrink to a quarter of the window when it holds
/// fewer than four, so a slow link still has a few in flight.
pub(super) struct Pace {
    min_rtt: Option<Duration>,
    /// (when, bytes moved so far), over the last second.
    samples: VecDeque<(Instant, u64)>,
    total: u64,
    /// When the first reply came; the rate means little before a second.
    first: Option<Instant>,
    /// Transfers warming up on the same session share one start, so four
    /// begun together on a slow link do not queue four starts at once.
    active: Arc<AtomicUsize>,
}

impl Drop for Pace {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Pace {
    const START: u64 = 128 * 1024;
    const FLOOR: u64 = 32 * 1024;
    const MAX: u64 = 8 * 1024 * 1024;
    const MAX_REQUESTS: usize = 256;
    /// Bounds the samples whatever the rate.
    const MAX_SAMPLES: usize = 4096;

    /// Counts itself in `active` until it is dropped.
    pub(super) fn new(active: &Arc<AtomicUsize>) -> Self {
        active.fetch_add(1, Ordering::Relaxed);
        Self {
            min_rtt: None,
            samples: VecDeque::new(),
            total: 0,
            first: None,
            active: Arc::clone(active),
        }
    }

    /// This transfer's share of the start.
    fn start(&self) -> u64 {
        let share = u64::try_from(self.active.load(Ordering::Relaxed).max(1)).unwrap_or(1);
        (Self::START / share).max(Self::FLOOR)
    }

    /// `bytes` came back `rtt` after they were asked for.
    pub(super) fn moved(&mut self, bytes: u64, rtt: Duration) {
        self.moved_at(bytes, rtt, Instant::now());
    }

    fn moved_at(&mut self, bytes: u64, rtt: Duration, now: Instant) {
        self.total += bytes;
        self.first.get_or_insert(now);
        self.min_rtt = Some(self.min_rtt.map_or(rtt, |m| m.min(rtt)));
        self.samples.push_back((now, self.total));
        while self.samples.len() > 2
            && (self.samples.len() > Self::MAX_SAMPLES
                || now.duration_since(self.samples[0].0) > Duration::from_secs(1))
        {
            self.samples.pop_front();
        }
    }

    /// Bytes that may be in flight now.
    fn budget(&self) -> u64 {
        let (Some(rtt), Some(first), Some(last)) =
            (self.min_rtt, self.samples.front(), self.samples.back())
        else {
            return self.start();
        };
        let span = last
            .0
            .duration_since(first.0)
            .as_secs_f64()
            .max(rtt.as_secs_f64())
            .max(1e-3);
        #[allow(clippy::cast_precision_loss, reason = "a rate estimate")]
        let rate = (last.1 - first.1) as f64 / span;
        // Two round trips of the recent rate, and never under 20 ms of it.
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "positive, and clamped below"
        )]
        let bdp = (rate * (2.0 * rtt.as_secs_f64()).max(0.02)) as u64;
        let warming = self
            .first
            .is_none_or(|first| last.0.duration_since(first) < Duration::from_secs(1));
        let floor = if warming { self.start() } else { Self::FLOOR };
        bdp.clamp(floor, Self::MAX)
    }

    /// The size of the next request, at most `chunk`.
    pub(super) fn len(&self, chunk: u32) -> u32 {
        let budget = self.budget();
        if budget >= 4 * u64::from(chunk) {
            return chunk;
        }
        u32::try_from((budget / 4).max(Self::FLOOR))
            .unwrap_or(chunk)
            .min(chunk)
    }

    /// Requests of [`Self::len`] bytes that may be in flight now: at least
    /// one, at most [`Self::MAX_REQUESTS`].
    pub(super) fn requests(&self, chunk: u32) -> usize {
        let len = u64::from(self.len(chunk).max(1));
        usize::try_from(self.budget() / len).map_or(1, |n| n.clamp(1, Self::MAX_REQUESTS))
    }
}

/// Copies `[offset, size)` of the open remote file into `file`, keeping
/// reads going as [`Pace`] allows and writing their replies in order.
async fn read_into(
    sftp: &Sftp,
    handle: &str,
    offset: u64,
    size: u64,
    file: &mut tokio::fs::File,
    progress: &watch::Sender<TransferProgress>,
) -> Result<u64, SftpError> {
    let mut inflight: InFlight<Read> = InFlight::new();
    let mut next = offset;
    let mut copied = 0;
    let mut pace = Pace::new(&sftp.active);
    // Lowered to what a server returns when it gives less than asked, so
    // later requests are not short too.
    let mut chunk = sftp.read_len;
    let read = |at: u64, len: u32| {
        let raw = Arc::clone(&sftp.raw);
        let handle = handle.to_owned();
        let sent = Instant::now();
        tokio::spawn(async move {
            let r = raw.read(handle, at, len).await.map(|d| d.data);
            (at, len, sent, r)
        })
    };
    loop {
        while inflight.len() < pace.requests(chunk) && next < size {
            let len = u32::try_from((size - next).min(u64::from(pace.len(chunk)))).unwrap_or(1);
            inflight.push_back(read(next, len));
            next += u64::from(len);
        }
        let Some(front) = inflight.pop_front() else {
            return Ok(copied);
        };
        let (at, len, sent, result) = front.await.map_err(|_| SftpError::Closed)?;
        let rtt = sent.elapsed();
        let data = match result {
            Ok(data) => data,
            // The file is shorter than it was when the copy began.
            Err(error) if is_eof(&error) => return Err(SftpError::Changed),
            Err(error) => return Err(server_error(error)),
        };
        if data.len() > len as usize {
            return Err(SftpError::Server(
                "the server sent more than was asked".into(),
            ));
        }
        let mut got = data.len() as u64;
        if !data.is_empty() && (data.len() as u64) < u64::from(len) && next < size {
            // Never below the floor, so a server answering one byte at a
            // time cannot make a request of each byte.
            chunk = u32::try_from(data.len())
                .unwrap_or(chunk)
                .clamp(super::MIN_CHUNK, chunk.max(super::MIN_CHUNK));
        }
        file.write_all(&data).await?;
        // A short read is not the end: ask for the rest of this range
        // before the replies after it are written.
        while got < u64::from(len) {
            let rest = u32::try_from(u64::from(len) - got).unwrap_or(len);
            match sftp.raw.read(handle, at + got, rest).await {
                Ok(more) if !more.data.is_empty() && more.data.len() <= rest as usize => {
                    file.write_all(&more.data).await?;
                    got += more.data.len() as u64;
                }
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
        copied += got;
        pace.moved(got, rtt);
        progress.send_modify(|p| p.done += got);
    }
}

pub(super) async fn upload(
    sftp: &Sftp,
    job: &Upload,
    progress: watch::Sender<TransferProgress>,
    cancel: watch::Receiver<()>,
    interactive: bool,
    approval: Option<tauminus_app::FileVersion>,
) -> Result<u64, SftpError> {
    let mut attempt = tauminus_app::ports::UploadAttempt {
        interactive,
        approval,
        ..Default::default()
    };
    upload_attempt(sftp, job, progress, cancel, &mut attempt).await
}

struct PinnedUploadSource {
    file: tokio::fs::File,
    identity: tauminus_app::ports::DirIdentity,
    metadata: std::fs::Metadata,
}

/// All reconnects of a queue run read the original open file.
pub(super) async fn upload_attempt(
    sftp: &Sftp,
    job: &Upload,
    progress: watch::Sender<TransferProgress>,
    cancel: watch::Receiver<()>,
    attempt: &mut tauminus_app::ports::UploadAttempt,
) -> Result<u64, SftpError> {
    let record = job.state.join(record_name(&job.host, &job.remote));
    upload_parent(sftp, job).await?;
    if attempt.retire_previous.load(Ordering::Acquire) {
        retire_upload_stage(job, &record).await?;
        attempt.retire_previous.store(false, Ordering::Release);
    }
    if attempt.source.is_none() {
        let (file, identity) = match open_selected_upload_source(&job.local).await {
            Ok(opened) => opened,
            Err(SftpError::Changed) => return reject_changed_upload(sftp, job, &record).await,
            Err(error) => return Err(error),
        };
        let metadata = file.metadata().await?;
        attempt.source = Some(Box::new(PinnedUploadSource {
            file,
            identity,
            metadata,
        }));
    }
    let source = attempt
        .source
        .as_deref()
        .and_then(|source| source.downcast_ref::<PinnedUploadSource>())
        .ok_or_else(|| {
            SftpError::Local(std::io::Error::other(
                "Upload source belongs to another adapter",
            ))
        })?;
    let result = if upload_source_matches(source, &job.local).await {
        Box::pin(upload_pinned(
            sftp,
            job,
            progress,
            cancel,
            source,
            (attempt.interactive, attempt.approval),
            &record,
        ))
        .await
    } else {
        Err(SftpError::Changed)
    };
    if matches!(result, Err(SftpError::Changed))
        || (matches!(result, Err(SftpError::Closed))
            && !upload_source_matches(source, &job.local).await)
    {
        return reject_changed_upload(sftp, job, &record).await;
    }
    result
}

async fn reject_changed_upload(sftp: &Sftp, job: &Upload, record: &Path) -> Result<u64, SftpError> {
    upload_parent(sftp, job).await?;
    retire_upload_stage(job, record)
        .await
        .map_err(|error| SftpError::UploadSourceChangedWithStage(error.to_string()))?;
    discard_invalid_upload_part(sftp, record, &job.remote)
        .await
        .map_err(|error| SftpError::UploadSourceChangedWithStage(error.to_string()))?;
    Err(SftpError::Changed)
}

async fn upload_source_matches(source: &PinnedUploadSource, path: &Path) -> bool {
    source.file.metadata().await.is_ok_and(|current| {
        current.len() == source.metadata.len()
            && modified_nanos(&current) == modified_nanos(&source.metadata)
    }) && open_upload_source(path)
        .await
        .is_ok_and(|(_, id)| id == source.identity)
}

async fn upload_pinned(
    sftp: &Sftp,
    job: &Upload,
    progress: watch::Sender<TransferProgress>,
    mut cancel: watch::Receiver<()>,
    source: &PinnedUploadSource,
    (interactive, approval): (bool, Option<tauminus_app::FileVersion>),
    record: &Path,
) -> Result<u64, SftpError> {
    let destination = UploadDestination {
        sftp,
        job,
        interactive,
    };
    let (swap, mut file, existing) = destination.prepare(source, approval, record).await?;
    let local = &source.metadata;
    let now = Source {
        host: job.host.clone(),
        path: upload_source_key(job),
        size: local.len(),
        modified: modified_nanos(local),
    };
    tokio::fs::create_dir_all(&job.state).await?;
    let part_record = with_suffix(record, ".part");
    let recorded = if job.resume {
        read_record(record)
            .await
            .zip(read_part_record(&part_record).await)
    } else {
        None
    };
    let (part, handle, offset, owner) =
        prepare_part(sftp, job, &mut file, recorded, &now, record, &part_record).await?;
    progress.send_replace(TransferProgress {
        done: offset,
        total: now.size,
        resumed_from: offset,
    });
    let acked = AtomicU64::new(offset);
    let saved = PartRecord {
        path: &part_record,
        part: &part,
        acked: &acked,
        uid: owner,
    };
    let mut hashing = relay::Hashing::from(offset);
    let copied = async {
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        let copied = tokio::select! {
            copied = write_from(sftp, &handle, offset, now.size, &mut file, &progress,
                (&saved, approval.map(|_| &mut hashing))) => copied,
            _ = cancel.changed() => Err(SftpError::Cancelled),
        }?;
        if !upload_source_matches(source, &job.local).await {
            return Err(SftpError::Changed);
        }
        upload_parent(sftp, job).await?;
        Ok(copied)
    }
    .await;
    let copied = match copied {
        Ok(copied) => copied,
        Err(error) => {
            let _ = sftp.raw.close(handle.as_str()).await;
            if matches!(error, SftpError::Changed) {
                return Err(error);
            }
            if job.resume {
                // A resume starts where every byte before is known written.
                let _ = saved.save().await;
            } else {
                discard_upload(sftp, job, record).await?;
            }
            return Err(error);
        }
    };
    if interactive && cancel.has_changed().unwrap_or(true) {
        let _ = sftp.raw.close(handle.as_str()).await;
        let _ = saved.save().await;
        return Err(SftpError::Cancelled);
    }
    if let Some(swap) = swap.filter(|_| interactive && approval.is_some()) {
        relay::finish_upload(
            sftp,
            swap,
            approval,
            (now, record.to_owned(), part_record),
            (part, handle, owner),
            hashing,
            upload_copy_metadata(local),
        )
        .await?;
        return Ok(copied);
    }
    destination
        .publish(
            &part,
            &handle,
            &part_record,
            existing.as_ref(),
            local,
            &cancel,
        )
        .await?;
    let _ = tokio::fs::remove_file(record).await;
    let _ = tokio::fs::remove_file(&part_record).await;
    let _ = tokio::fs::remove_file(owner_path(record)).await;
    Ok(copied)
}

fn upload_copy_metadata(local: &std::fs::Metadata) -> tauminus_app::ports::CopyMeta {
    tauminus_app::ports::CopyMeta {
        mode: Some(local_mode(local)),
        modified: local.modified().ok().and_then(|time| {
            time.duration_since(std::time::UNIX_EPOCH)
                .ok()
                .map(|elapsed| elapsed.as_secs())
        }),
    }
}

struct UploadDestination<'a> {
    sftp: &'a Sftp,
    job: &'a Upload,
    interactive: bool,
}

impl UploadDestination<'_> {
    async fn prepare(
        &self,
        source: &PinnedUploadSource,
        approval: Option<tauminus_app::FileVersion>,
        record: &Path,
    ) -> Result<(Option<HostCopy>, tokio::fs::File, Option<FileAttributes>), SftpError> {
        let Self {
            sftp,
            job,
            interactive,
        } = *self;
        let swap = upload_swap(job);
        if let Some(swap) = &swap {
            relay::reconcile_swap(sftp, swap, interactive).await?;
        } else if interactive && approval.is_some() {
            return Err(SftpError::Server(
                "The interactive upload is missing its destination login".into(),
            ));
        }
        let file = source.file.try_clone().await?;
        // Pending deletion is independent of the new writable stage. A closed
        // session still goes through the original source check before reconnect.
        if let Err(error) = discard_invalid_upload_part(sftp, record, &job.remote).await {
            if matches!(error, SftpError::Closed) {
                return Err(error);
            }
            tracing::warn!("earlier upload stage remains pending cleanup");
        }
        let existing = self.inspect(approval).await?;
        Ok((swap, file, existing))
    }

    async fn inspect(
        &self,
        approval: Option<tauminus_app::FileVersion>,
    ) -> Result<Option<FileAttributes>, SftpError> {
        let Self {
            sftp,
            job,
            interactive,
        } = *self;
        let lookup = sftp
            .raw
            .lstat(job.remote.as_str())
            .await
            .map(|reply| reply.attrs);
        let existing = if interactive {
            target_state(lookup, job.overwrite)?
        } else {
            lookup.ok()
        };
        if !approval_matches(approval, existing.as_ref()) {
            return Err(SftpError::Exists(job.remote.clone()));
        }
        if let Some(attrs) = &existing
            && (!job.overwrite || (interactive && (approval.is_none() || !attrs.is_regular())))
        {
            return Err(SftpError::Exists(job.remote.clone()));
        }
        if interactive && job.overwrite {
            sftp.require_exclusive_move().await?;
        }
        Ok(existing)
    }

    async fn publish(
        &self,
        part: &str,
        handle: &str,
        part_record: &Path,
        existing: Option<&FileAttributes>,
        local: &std::fs::Metadata,
        cancel: &watch::Receiver<()>,
    ) -> Result<(), SftpError> {
        let Self {
            sftp,
            job,
            interactive,
        } = *self;
        // A source with an owner-unreadable final mode can still be transferred.
        // Open the read handle while the private stage is readable; keep it through publication.
        let stage_read = if interactive && !job.overwrite && local_mode(local) & 0o400 == 0 {
            Some(stage_reader(sftp, part).await?)
        } else {
            None
        };
        finish_upload(sftp, handle, existing, local).await?;
        if interactive {
            if job.overwrite {
                sftp.move_exclusive(part, &job.remote).await?;
            } else {
                publish_new(
                    sftp,
                    part,
                    &job.remote,
                    part_record,
                    Some(cancel),
                    stage_read,
                )
                .await?;
            }
        } else if job.overwrite {
            sftp.rename_over(part, &job.remote).await?;
        } else if let Err(error) = sftp.raw.rename(part, job.remote.as_str()).await {
            if sftp.raw.lstat(job.remote.as_str()).await.is_ok() {
                return Err(SftpError::Exists(job.remote.clone()));
            }
            return Err(server_error(error));
        }
        Ok(())
    }
}

async fn stage_reader(sftp: &Sftp, part: &str) -> Result<(String, OpenGuard), SftpError> {
    let handle = sftp
        .raw
        .open(part, OpenFlags::READ, FileAttributes::default())
        .await
        .map_err(server_error)?
        .handle;
    let guard = OpenGuard::new(sftp, None);
    guard.set_handle(&handle);
    Ok((handle, guard))
}

/// Copy an already completed stage using two open handles. A v3 RENAME
/// failure does not identify why it refused an occupied probe name. EXCL
/// establishes the no-replace contract on the actual destination instead.
async fn publish_free_copy(
    sftp: &Sftp,
    part: &str,
    target: &str,
    stop: Option<&watch::Receiver<()>>,
    reader: &mut Option<(String, OpenGuard)>,
) -> Result<bool, SftpError> {
    let cancelled = || stop.is_some_and(|s| s.has_changed().unwrap_or(true));
    if cancelled() {
        return Err(SftpError::Cancelled);
    }
    match sftp.try_move_exclusive(part, target).await {
        Ok(true) => return Ok(false),
        Ok(false) => {}
        Err(e @ SftpError::Exists(_)) => return Err(e),
        Err(error) => {
            return Err(SftpError::PublicationIncomplete(format!(
                "The server did not confirm the move from {part} to {target} ({error}). Check both names before retrying."
            )));
        }
    }
    if reader.is_none() {
        *reader = Some(stage_reader(sftp, part).await?);
    }
    let source = reader.as_ref().ok_or(SftpError::Changed)?.0.as_str();
    let attrs = sftp.raw.fstat(source).await.map_err(server_error)?.attrs;
    let size = attrs.size.ok_or(SftpError::Changed)?;
    if !attrs.is_regular() {
        return Err(SftpError::Changed);
    }
    let permissions = attrs.permissions.unwrap_or(0o600) & 0o777;
    if cancelled() {
        return Err(SftpError::Cancelled);
    }
    let output = create_free_destination(sftp, part, target).await?;
    let output_guard = OpenGuard::new(sftp, None);
    output_guard.set_handle(&output);
    let copied = async {
        let opened = sftp
            .raw
            .fstat(output.as_str())
            .await
            .map_err(server_error)?
            .attrs;
        if !opened.is_regular()
            || opened.size != Some(0)
            || opened.permissions.is_none_or(|mode| mode & 0o7177 != 0)
        {
            return Err(SftpError::Changed);
        }
        exclusive_copy::copy(sftp, source, &output, size, &cancelled).await?;
        let meta = FileAttributes {
            permissions: Some(permissions),
            atime: attrs.atime.zip(attrs.mtime).map(|t| t.0),
            mtime: attrs.atime.zip(attrs.mtime).map(|t| t.1),
            ..FileAttributes::default()
        };
        // Some servers refuse SETSTAT on a newly created private file.
        // The mode and size on the open handle decide whether it is usable.
        let _ = sftp.raw.fsetstat(output.as_str(), meta).await;
        let received = sftp
            .raw
            .fstat(output.as_str())
            .await
            .map_err(server_error)?
            .attrs;
        if received.size != Some(size)
            || !received.is_regular()
            || received
                .permissions
                .is_none_or(|mode| mode & 0o7777 & !permissions != 0)
        {
            return Err(SftpError::Changed);
        }
        sftp.raw
            .close(output.as_str())
            .await
            .map_err(server_error)?;
        output_guard.disarm();
        if received.permissions.map(|p| p & 0o777) != Some(permissions) || received.mtime != attrs.mtime {
            tracing::warn!(%target, requested_mode=?permissions, actual_mode=?received.permissions,
                requested_time=?attrs.mtime, actual_time=?received.mtime, "published with server-provided metadata");
        }
        Ok(())
    }
    .await;
    if let Err(error) = copied {
        // The public name may now refer to somebody else's file. Do not
        // reopen or unlink it; the completed stage remains available.
        return Err(SftpError::PublicationIncomplete(format!(
            "Could not finish {target} ({error}). The destination may be incomplete; the completed file is at {part}"
        )));
    }
    Ok(true)
}

async fn create_free_destination(
    sftp: &Sftp,
    part: &str,
    target: &str,
) -> Result<String, SftpError> {
    let flags = OpenFlags::CREATE | OpenFlags::EXCLUDE | OpenFlags::WRITE;
    let create = sftp
        .raw
        .open(
            target,
            flags,
            FileAttributes {
                permissions: Some(0o600),
                ..FileAttributes::default()
            },
        )
        .await;
    match create {
        Ok(opened) => Ok(opened.handle),
        Err(error @ RawError::Status(_)) => {
            if sftp.raw.lstat(target).await.is_ok() {
                return Err(SftpError::Exists(target.to_owned()));
            }
            Err(server_error(error))
        }
        Err(error) => Err(SftpError::PublicationIncomplete(format!(
            "The server did not confirm creation of {target} ({error}). Check the destination; the completed file is at {part}"
        ))),
    }
}

/// Retire the writable receipt before publication: a lost link reply may
/// leave a public alias to the stage. Close any private reader before cleanup
/// because some servers refuse to remove an open file.
pub(super) async fn publish_new(
    sftp: &Sftp,
    part: &str,
    target: &str,
    part_record: &Path,
    stop: Option<&watch::Receiver<()>>,
    mut reader: Option<(String, OpenGuard)>,
) -> Result<(), SftpError> {
    remove_if_file(part_record).await?;
    let result = async {
        if sftp.hardlink {
            match sftp.hardlink(part, target).await {
                Ok(()) => return Ok(true),
                Err(RawError::Status(_)) => match sftp.raw.lstat(target).await {
                    Ok(_) => return Err(SftpError::Exists(target.to_owned())),
                    Err(missing) if relay::is_absent(&missing) => {}
                    Err(lookup) => return Err(SftpError::PublicationIncomplete(format!(
                        "Could not establish whether {target} exists ({lookup}). The staging name is at {part}"
                    ))),
                },
                Err(error) => return Err(SftpError::PublicationIncomplete(format!(
                    "The server did not confirm whether {target} was published ({error}). Check the destination and staging name {part}."
                ))),
            }
        }
        publish_free_copy(sftp, part, target, stop, &mut reader).await
    }.await;
    if let Some((handle, guard)) = reader {
        match sftp.raw.close(handle.as_str()).await {
            Ok(_) => guard.disarm(),
            Err(error) => {
                // The guard retries CLOSE without unlinking the staged name.
                return match result {
                    Err(SftpError::Exists(_)) => Err(SftpError::ConflictWithStage(format!(
                        "{target} already exists. The server did not confirm closing {part} ({error}); the staged file is kept."
                    ))),
                    Err(previous) => Err(SftpError::PublicationIncomplete(format!(
                        "{previous}. The close of {part} was not confirmed ({error}); check {target} and {part}."
                    ))),
                    Ok(_) => Err(SftpError::PublicationIncomplete(format!(
                        "Published {target}, but the server did not confirm closing {part} ({error}). Check both names."
                    ))),
                };
            }
        }
    }
    match result {
        Ok(true) => match sftp.raw.remove(part).await {
            Ok(_) => Ok(()),
            Err(e) if relay::is_absent(&e) => Ok(()),
            Err(e) => Err(SftpError::PublicationIncomplete(format!(
                "The file was published at {target}. Its staging name {part} could not be removed: {e}"
            ))),
        },
        Ok(false) => Ok(()),
        Err(e @ SftpError::Exists(_)) => {
            remove_part(sftp, part).await?;
            Err(e)
        }
        Err(e) => Err(e),
    }
}

fn upload_swap(job: &Upload) -> Option<HostCopy> {
    Some(HostCopy {
        from: job.local.display().to_string(),
        from_host: "local".into(),
        from_login: String::new(),
        to: job.remote.clone(),
        to_host: job.host.clone(),
        to_login: job.destination_login.clone()?,
        overwrite: job.overwrite,
        state: job.state.clone(),
        resume: job.resume,
        owner: job.owner,
    })
}

/// Continues the partial upload its record names, when it may, or starts
/// a new one. Returns its name, an open handle, and where writing starts.
/// A record that names anything but a part file of `job.remote` is not
/// trusted: that file is neither written, renamed over the target, nor
/// removed, as [`discard`] and the host-to-host copy treat it.
async fn prepare_part(
    sftp: &Sftp,
    job: &Upload,
    file: &mut tokio::fs::File,
    recorded: Option<(Source, Recorded)>,
    now: &Source,
    record: &Path,
    part_record: &Path,
) -> Result<(String, String, u64, Option<u32>), SftpError> {
    let recorded = recorded.filter(|(_, (part, _, _))| is_part_name(part, &job.remote));
    if let Some((source, (part, acked, owner))) = &recorded
        && let Some(size) = resumable(sftp, part).await
        // Writes may land out of order; only the prefix acknowledged in
        // order is known whole.
        && let Start::Resume { offset } = plan(Some(source), now, size.min(*acked))
    {
        let from = tail_start(offset);
        let here = read_local_range(file, from, offset).await;
        let there = read_remote(sftp, part, from, offset).await;
        if here.is_some()
            && here == there
            && let Some(handle) = open_resumable(sftp, part, offset, *owner).await
        {
            if let Err(error) = write_owner(record, job.owner).await {
                let _ = sftp.raw.close(handle.as_str()).await;
                return Err(error);
            }
            return Ok((part.clone(), handle, offset, *owner));
        }
    }
    if let Some((_, (old, _, _))) = &recorded {
        let _ = sftp.raw.remove(old.as_str()).await;
    }
    fresh_part(sftp, (&job.remote, job.owner), record, part_record, now).await
}

fn approval_matches(
    approval: Option<tauminus_app::FileVersion>,
    existing: Option<&FileAttributes>,
) -> bool {
    approval.is_none_or(|approved| {
        existing.is_some_and(|attributes| {
            attributes.is_regular()
                && attributes.size == Some(approved.size)
                && attributes.mtime.map(u64::from) == approved.modified
                && attributes.permissions.map(|mode| mode & 0o7777) == approved.mode
        })
    })
}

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

/// Sets the finished file's permissions on its handle, so nothing at the
/// path is followed, and closes it: the target's when it replaces one, the
/// local file's for a new one, never with setuid, setgid, or sticky bits
/// and never wider than what was there.
async fn finish_upload(
    sftp: &Sftp,
    handle: &str,
    existing: Option<&FileAttributes>,
    local: &std::fs::Metadata,
) -> Result<(), SftpError> {
    let mode = existing
        .filter(|e| !e.is_symlink())
        .and_then(|e| e.permissions)
        .unwrap_or_else(|| local_mode(local))
        & 0o777;
    let seconds = local
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .and_then(|elapsed| u32::try_from(elapsed.as_secs()).ok());
    if let Some(seconds) = seconds {
        // SFTP v3 encodes access and modification time together. A server may
        // reject setting the times while still accepting the mode below.
        let times = FileAttributes {
            atime: Some(seconds),
            mtime: Some(seconds),
            ..FileAttributes::default()
        };
        let _ = sftp.raw.fsetstat(handle, times).await;
    }
    let attrs = FileAttributes {
        permissions: Some(mode),
        ..FileAttributes::default()
    };
    // Best effort: some servers refuse it (AWS Transfer by default), and
    // the file is the point; the handle closes either way.
    let _ = sftp.raw.fsetstat(handle, attrs).await;
    sftp.raw.close(handle).await.map(drop).map_err(server_error)
}

#[cfg(unix)]
fn local_mode(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o777
}

/// Windows has no mode; a new file gets what a server usually gives.
#[cfg(not(unix))]
fn local_mode(_metadata: &std::fs::Metadata) -> u32 {
    0o644
}

/// The size of a partial upload that is a regular file of its own, not a
/// link someone put in its place, or `None`.
async fn resumable(sftp: &Sftp, part: &str) -> Option<u64> {
    let attrs = sftp.raw.lstat(part).await.ok()?.attrs;
    (attrs.is_regular() && !attrs.is_symlink()).then(|| attrs.size.unwrap_or(0))
}

/// Opens a partial upload to continue it, checking through the handle that
/// it is still the regular file just checked by name: if a link took its
/// place in between, the sizes or times differ and it starts over.
async fn open_resumable(
    sftp: &Sftp,
    part: &str,
    offset: u64,
    owner: Option<u32>,
) -> Option<String> {
    let named = sftp.raw.lstat(part).await.ok()?.attrs;
    if !named.is_regular() || named.is_symlink() || named.size.is_none_or(|size| size < offset) {
        return None;
    }
    let handle = sftp
        .raw
        .open(part, OpenFlags::WRITE, FileAttributes::default())
        .await
        .ok()?
        .handle;
    let opened = sftp.raw.fstat(handle.as_str()).await.ok()?.attrs;
    if opened.size != named.size
        || opened.mtime != named.mtime
        || opened.uid != named.uid
        // A server that names owners must name the one that made it.
        || (owner.is_some() && opened.uid != owner)
    {
        let _ = sftp.raw.close(handle.as_str()).await;
        return None;
    }
    Some(handle)
}

/// Closes an open remote handle, and removes the part file a try made, when
/// the future that holds it is dropped before it finishes: a pause or a
/// cancel does not wait for the steps that open a destination, and must not
/// leave a handle or an unrecorded part file behind. The cleanup runs in the
/// background.
pub(super) struct OpenGuard {
    sftp: Sftp,
    handle: std::sync::Mutex<Option<String>>,
    part: Option<String>,
    armed: std::sync::atomic::AtomicBool,
}

impl OpenGuard {
    /// Guards the part file `part`, if the open makes one.
    pub(super) fn new(sftp: &Sftp, part: Option<&str>) -> Self {
        Self {
            sftp: sftp.clone(),
            handle: std::sync::Mutex::new(None),
            part: part.map(str::to_owned),
            armed: std::sync::atomic::AtomicBool::new(true),
        }
    }

    /// The handle the open got, to close.
    pub(super) fn set_handle(&self, handle: &str) {
        *self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(handle.to_owned());
    }

    /// The open finished: what it opened is the caller's now.
    pub(super) fn disarm(&self) {
        self.armed.store(false, Ordering::Relaxed);
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        if !self.armed.load(Ordering::Relaxed) {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let handle = self
            .handle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let (sftp, part) = (self.sftp.clone(), self.part.take());
        runtime.spawn(async move {
            if let Some(handle) = handle {
                let _ = sftp.raw.close(handle.as_str()).await;
            }
            if let Some(part) = part {
                let _ = sftp.raw.remove(part.as_str()).await;
            }
        });
    }
}

/// A new partial upload under an unguessable name, created exclusively so
/// a link planted there is refused, and its records.
async fn fresh_part(
    sftp: &Sftp,
    (remote, job_owner): (&str, u64),
    record: &Path,
    part_record: &Path,
    now: &Source,
) -> Result<(String, String, u64, Option<u32>), SftpError> {
    use rand::RngExt;
    let tag: u64 = rand::rng().random();
    let part = format!("{remote}{PART}-{tag:016x}");
    // From before the open request goes out: a drop while its reply is on
    // the way must still remove the file the server may be making.
    let guard = OpenGuard::new(sftp, Some(&part));
    remove_if_file(record).await?;
    remove_if_file(part_record).await?;
    let private = FileAttributes {
        permissions: Some(0o600),
        ..FileAttributes::default()
    };
    let handle = sftp
        .raw
        .open(
            part.as_str(),
            OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
            private,
        )
        .await
        .map_err(server_error)?
        .handle;
    guard.set_handle(&handle);
    let owner = sftp
        .raw
        .fstat(handle.as_str())
        .await
        .ok()
        .and_then(|a| a.attrs.uid);
    let acked = AtomicU64::new(0);
    let saved = async {
        write_record(record, now).await?;
        write_owner(record, job_owner).await?;
        PartRecord {
            path: part_record,
            part: &part,
            acked: &acked,
            uid: owner,
        }
        .save()
        .await?;
        Ok::<(), SftpError>(())
    }
    .await;
    if let Err(error) = saved {
        // No record names the new part file: it must not outlive the try.
        guard.disarm();
        let _ = sftp.raw.close(handle.as_str()).await;
        let _ = sftp.raw.remove(part.as_str()).await;
        return Err(error);
    }
    guard.disarm();
    Ok((part, handle, 0, owner))
}

/// Where a partial upload is and how much of it is known whole, kept so a
/// resume finds it.
struct PartRecord<'a> {
    path: &'a Path,
    part: &'a str,
    acked: &'a AtomicU64,
    /// The owner the server gave the part when it was created; a resume
    /// refuses a file of the same name owned by anyone else.
    uid: Option<u32>,
}

impl PartRecord<'_> {
    /// Written beside the old record and renamed over it, so a crash
    /// leaves one or the other, never neither.
    async fn save(&self) -> std::io::Result<()> {
        let text = format!(
            "{}\n{}\n{}\n",
            data_encoding::HEXLOWER.encode(self.part.as_bytes()),
            self.acked.load(Ordering::Relaxed),
            self.uid.map_or_else(String::new, |uid| uid.to_string())
        );
        let next = with_suffix(self.path, ".next");
        remove_if_file(&next).await?;
        let mut file = create_private(&next).await?;
        file.write_all(text.as_bytes()).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(&next, self.path).await
    }
}

/// The partial upload a record names: its name, the prefix known whole,
/// and its owner when created.
type Recorded = (String, u64, Option<u32>);

async fn read_part_record(path: &Path) -> Option<Recorded> {
    let text = read_private_text(path, MAX_RECORD).await?;
    let mut lines = text.lines();
    let bytes = data_encoding::HEXLOWER
        .decode(lines.next()?.as_bytes())
        .ok()?;
    let acked = lines.next()?.parse().ok()?;
    let uid = lines.next().and_then(|line| line.parse().ok());
    Some((String::from_utf8(bytes).ok()?, acked, uid))
}

/// Sends `[offset, size)` of `file`, keeping writes going as [`Pace`]
/// allows.
async fn write_from(
    sftp: &Sftp,
    handle: &str,
    offset: u64,
    size: u64,
    file: &mut tokio::fs::File,
    progress: &watch::Sender<TransferProgress>,
    (saved, mut hashing): (&PartRecord<'_>, Option<&mut relay::Hashing>),
) -> Result<u64, SftpError> {
    /// How often the acknowledged prefix is saved, so a crash loses little.
    const SAVE_EVERY: u64 = 32 * 1024 * 1024;
    let mut inflight: InFlight<(u64, Duration, Result<(), RawError>)> = InFlight::new();
    let mut at = offset;
    // Replies are taken oldest first, so each one extends the prefix.
    let settle =
        |done: (u64, Duration, Result<(), RawError>)| -> Result<(u64, Duration), SftpError> {
            let (len, rtt, result) = done;
            result.map_err(server_error)?;
            progress.send_modify(|p| p.done += len);
            saved.acked.fetch_add(len, Ordering::Relaxed);
            Ok((len, rtt))
        };
    let mut last_saved = offset;
    let mut pace = Pace::new(&sftp.active);
    let mut copied = 0;
    while at < size {
        let len =
            usize::try_from((size - at).min(u64::from(pace.len(sftp.write_len)))).unwrap_or(1);
        let mut chunk = vec![0_u8; len];
        let read = read_full(file, &mut chunk).await?;
        if read < len {
            // Shorter than when the upload began.
            return Err(SftpError::Changed);
        }
        if let Some(hashing) = hashing.as_deref_mut() {
            hashing.feed(at, &chunk);
        }
        let raw = Arc::clone(&sftp.raw);
        let handle = handle.to_owned();
        let written_at = at;
        let sent = Instant::now();
        inflight.push_back(tokio::spawn(async move {
            let result = raw.write(handle, written_at, chunk).await.map(drop);
            (len as u64, sent.elapsed(), result)
        }));
        at += len as u64;
        while inflight.len() >= pace.requests(sftp.write_len)
            && let Some(oldest) = inflight.pop_front()
        {
            let (len, rtt) = settle(oldest.await.map_err(|_| SftpError::Closed)?)?;
            copied += len;
            pace.moved(len, rtt);
        }
        let acked = saved.acked.load(Ordering::Relaxed);
        if acked - last_saved >= SAVE_EVERY {
            saved.save().await?;
            last_saved = acked;
        }
    }
    while let Some(oldest) = inflight.pop_front() {
        copied += settle(oldest.await.map_err(|_| SftpError::Closed)?)?.0;
    }
    Ok(copied)
}

/// Reads until `buffer` is full or the file ends. Returns the bytes read.
async fn read_full(file: &mut tokio::fs::File, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        let read = file.read(&mut buffer[filled..]).await?;
        if read == 0 {
            break;
        }
        filled += read;
    }
    Ok(filled)
}

/// `[from, to)` of a local file, or `None` when it cannot be read whole.
async fn read_local(path: &Path, from: u64, to: u64) -> Option<Vec<u8>> {
    let mut file = open_private(path).await.ok()?;
    read_local_range(&mut file, from, to).await
}

async fn read_local_range(file: &mut tokio::fs::File, from: u64, to: u64) -> Option<Vec<u8>> {
    file.seek(std::io::SeekFrom::Start(from)).await.ok()?;
    let mut buffer = vec![0_u8; usize::try_from(to - from).ok()?];
    file.read_exact(&mut buffer).await.ok()?;
    Some(buffer)
}

/// `[from, to)` of a remote file, short reads included, or `None`.
async fn read_remote(sftp: &Sftp, path: &str, from: u64, to: u64) -> Option<Vec<u8>> {
    let handle = sftp
        .raw
        .open(path, OpenFlags::READ, FileAttributes::default())
        .await
        .ok()?
        .handle;
    let mut out = Vec::new();
    let mut at = from;
    while at < to {
        let len = u32::try_from((to - at).min(u64::from(sftp.read_len))).ok()?;
        match sftp.raw.read(handle.as_str(), at, len).await {
            Ok(data) if !data.data.is_empty() && data.data.len() <= len as usize => {
                at += data.data.len() as u64;
                out.extend_from_slice(&data.data);
            }
            _ => break,
        }
    }
    let _ = sftp.raw.close(handle.as_str()).await;
    (at == to).then_some(out)
}

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

/// The local file's modification time in nanoseconds, so two saves in one
/// second still differ.
fn modified_nanos(metadata: &std::fs::Metadata) -> u64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
}

/// The upload record's file name: a hash, so a remote path cannot name
/// anything in the state directory.
fn record_name(host: &str, remote: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(host.as_bytes())
        .chain_update([0])
        .chain_update(remote.as_bytes())
        .finalize();
    format!("{}.upload", data_encoding::HEXLOWER.encode(&digest))
}

/// The record of a host-to-host copy to `remote`: a name of its own, so a
/// copy and an upload to one target keep separate records and each finds
/// its own part file to resume or discard.
fn copy_record_name(host: &str, remote: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::new()
        .chain_update(b"copy")
        .chain_update([0])
        .chain_update(host.as_bytes())
        .chain_update([0])
        .chain_update(remote.as_bytes())
        .finalize();
    format!("{}.copy", data_encoding::HEXLOWER.encode(&digest))
}

fn record_text(source: &Source) -> String {
    let hex = |text: &str| data_encoding::HEXLOWER.encode(text.as_bytes());
    format!(
        "{RECORD_VERSION}\n{}\n{}\n{}\n{}\n",
        hex(&source.host),
        hex(&source.path),
        source.size,
        source.modified
    )
}

fn parse_record(text: &str) -> Option<Source> {
    let unhex = |line: &str| {
        let bytes = data_encoding::HEXLOWER.decode(line.as_bytes()).ok()?;
        String::from_utf8(bytes).ok()
    };
    let mut lines = text.lines();
    if lines.next()? != RECORD_VERSION {
        return None;
    }
    Some(Source {
        host: unhex(lines.next()?)?,
        path: unhex(lines.next()?)?,
        size: lines.next()?.parse().ok()?,
        modified: lines.next()?.parse().ok()?,
    })
}

/// Most bytes a record may have; anything larger is not ours.
const MAX_RECORD: u64 = 64 * 1024;

async fn read_private_text(path: &Path, limit: u64) -> Option<String> {
    let file = open_private(path).await.ok()?;
    if file.metadata().await.ok()?.len() > limit {
        return None;
    }
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text).await.ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

async fn read_record(path: &Path) -> Option<Source> {
    let text = read_private_text(path, MAX_RECORD).await?;
    parse_record(&text)
}

async fn write_record(path: &Path, source: &Source) -> Result<(), SftpError> {
    let mut file = create_private(path).await?;
    file.write_all(record_text(source).as_bytes()).await?;
    file.sync_all().await?;
    Ok(())
}

/// The length of a regular file this user owns and only it may write, not
/// reached through a link; 0 for anything else.
async fn private_file_len(path: &Path) -> u64 {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_file() && private(&metadata) => metadata.len(),
        _ => 0,
    }
}

#[cfg(unix)]
fn private(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    metadata.uid() == nix::unistd::getuid().as_raw()
        && metadata.mode() & 0o022 == 0
        // A second name for it could be anyone's.
        && metadata.nlink() == 1
}

#[cfg(not(unix))]
fn private(_metadata: &std::fs::Metadata) -> bool {
    true
}

/// A new file only this user can read, never through an existing file or
/// link.
async fn create_private(path: &Path) -> std::io::Result<tokio::fs::File> {
    let mut options = tokio::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    options.open(path).await
}

async fn open_selected_upload_source(
    path: &tauminus_app::ports::TransferLocalPath,
) -> Result<(tokio::fs::File, tauminus_app::ports::DirIdentity), SftpError> {
    let opened = match open_upload_source(path).await {
        Ok(opened) => opened,
        Err(_) if path.selected_file.is_some() => return Err(SftpError::Changed),
        Err(error) => return Err(error.into()),
    };
    if path
        .selected_file
        .is_some_and(|expected| expected != opened.1)
    {
        return Err(SftpError::Changed);
    }
    Ok(opened)
}

/// Open the same kind of pinned regular file that the local Git adapter uses.
async fn open_upload_source(
    path: &Path,
) -> std::io::Result<(tokio::fs::File, tauminus_app::ports::DirIdentity)> {
    let path = path.to_owned();
    let (file, id) = tokio::task::spawn_blocking(move || tauminus_pty::open_pinned_file(&path))
        .await
        .map_err(std::io::Error::other)??;
    Ok((tokio::fs::File::from_std(file), id))
}

/// An existing private file, refusing a link in its place.
async fn open_private(path: &Path) -> std::io::Result<tokio::fs::File> {
    let path = path.to_owned();
    let file = tokio::task::spawn_blocking(move || {
        let file = tauminus_pty::open_single_link_file_for_update(&path)?;
        if !private(&file.metadata()?) {
            return Err(std::io::Error::other(format!(
                "{} is not a private file",
                path.display()
            )));
        }
        Ok(file)
    })
    .await
    .map_err(std::io::Error::other)??;
    Ok(tokio::fs::File::from_std(file))
}

/// Removes `path` when it is a file or a link (never what a link points
/// to); a missing one is fine.
async fn remove_if_file(path: &Path) -> std::io::Result<()> {
    match tokio::fs::symlink_metadata(path).await {
        Ok(metadata) if metadata.is_dir() => Err(std::io::Error::other(format!(
            "{} is a directory",
            path.display()
        ))),
        Ok(_) => tokio::fs::remove_file(path).await,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Seed the historical single-receipt format for adapter compatibility tests.
#[cfg(test)]
pub(super) async fn write_pending_upload_fixture(job: &Upload, part: &str, uid: Option<u32>) {
    let record = job.state.join(record_name(&job.host, &job.remote));
    PartRecord {
        path: &with_suffix(&record, ".discard"),
        part,
        acked: &AtomicU64::new(2),
        uid,
    }
    .save()
    .await
    .unwrap();
}

/// A partially acknowledged upload, encoded exactly as the adapter saves it.
#[cfg(test)]
pub(super) async fn write_active_upload_fixture(job: &Upload, part: &str, uid: u32) {
    let record = job.state.join(record_name(&job.host, &job.remote));
    let (file, _) = open_upload_source(&job.local).await.unwrap();
    let metadata = file.metadata().await.unwrap();
    let source = Source {
        host: job.host.clone(),
        path: upload_source_key(job),
        size: metadata.len(),
        modified: modified_nanos(&metadata),
    };
    write_record(&record, &source).await.unwrap();
    write_owner(&record, job.owner).await.unwrap();
    PartRecord {
        path: &with_suffix(&record, ".part"),
        part,
        acked: &AtomicU64::new(2),
        uid: Some(uid),
    }
    .save()
    .await
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn published_download_attempts_both_record_removals_and_preserves_earlier_warnings() {
        let root = std::env::temp_dir().join(format!(
            "tauminus-replacement-records-{}",
            std::process::id()
        ));
        std::fs::create_dir(&root).unwrap();
        let destination = root.join("report");
        std::fs::write(&destination, b"incoming").unwrap();
        let record = root.join("report.tauminus-part.info");
        let owner = owner_path(&record);
        std::fs::create_dir(&record).unwrap();
        std::fs::write(&owner, b"previous owner").unwrap();
        let mut warning = Some("Earlier journal warning.".to_owned());
        remove_download_records(&record, Some(&destination), &mut warning).await;
        let note = warning.as_deref().unwrap();
        assert!(note.starts_with("Earlier journal warning."), "{note}");
        assert!(note.contains(&record.display().to_string()), "{note}");
        assert!(record.is_dir());
        assert!(!owner.exists());
        assert_eq!(std::fs::read(&destination).unwrap(), b"incoming");
        std::fs::remove_dir(&record).unwrap();
        let mut warning = None;
        remove_download_records(&record, Some(&destination), &mut warning).await;
        assert!(warning.is_none());
        std::fs::remove_file(destination).unwrap();
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn a_record_of_another_source_is_not_this_jobs() {
        let source = |host: &str, path: &str| Source {
            host: host.into(),
            path: path.into(),
            size: 1,
            modified: 1,
        };
        let down = Download {
            recovery: None,
            remote: "/a/x.txt".into(),
            local: "/home/me/x.txt".into(),
            host: "db".into(),
            overwrite: true,
            resume: true,
            max: None,
            owner: 0,
        };
        assert!(download_is_for(&source("db", "/a/x.txt"), &down));
        assert!(!download_is_for(&source("db", "/b/x.txt"), &down));
        assert!(!download_is_for(&source("web", "/a/x.txt"), &down));
        let up = Upload {
            local: "/home/me/x.txt".into(),
            remote: "/srv/x.txt".into(),
            host: "db".into(),
            destination_login: None,
            overwrite: true,
            state: "/state".into(),
            resume: true,
            owner: 0,
        };
        let path = "/srv/x.txt\n/home/me/x.txt";
        assert!(upload_is_for(&source("db", path), &up));
        assert!(!upload_is_for(
            &source("db", "/srv/x.txt\n/other/x.txt"),
            &up
        ));
        assert!(!upload_is_for(&source("web", path), &up));
    }

    #[tokio::test]
    async fn reselected_upload_matches_the_journal_by_its_user_visible_path() {
        use tauminus_app::ports::TransferLocalPath;
        let scratch = std::env::temp_dir().join(format!(
            "tauminus-selected-record-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        std::fs::create_dir(&scratch).unwrap();
        let name = scratch.join("meeting.txt");
        std::fs::write(&name, b"notes").unwrap();
        let select = || {
            let dir = tauminus_pty::TransferDirectory::open(&scratch).unwrap();
            let io = dir.io_path().unwrap().join("meeting.txt");
            let (file, identity) = tauminus_pty::open_pinned_file(&io).unwrap();
            Upload {
                local: TransferLocalPath::held(
                    name.clone(),
                    io,
                    Arc::new((dir, file)),
                    Some(identity),
                ),
                remote: "/srv/meeting.txt".into(),
                host: "fixture".into(),
                destination_login: None,
                overwrite: false,
                state: scratch.join("state"),
                resume: true,
                owner: 1,
            }
        };
        let first = select();
        let written = Source {
            host: first.host.clone(),
            path: upload_source_key(&first),
            size: 5,
            modified: 1,
        };
        drop(first);
        let next = select();
        assert!(upload_is_for(&written, &next));
        assert_eq!(upload_source_key(&next), written.path);
        assert_eq!(next.local.named(), name);
        let renamed = scratch.join("archived.txt");
        std::fs::rename(&name, &renamed).unwrap();
        std::fs::write(&name, b"notes").unwrap();
        assert!(matches!(
            open_selected_upload_source(&next.local).await,
            Err(SftpError::Changed)
        ));
        let changed = select();
        assert_ne!(upload_source_key(&changed), written.path);
        assert!(upload_is_for(&written, &changed));
        let legacy = Source {
            path: upload_location(&changed),
            ..written
        };
        assert!(upload_is_for(&legacy, &changed));
        assert_ne!(upload_source_key(&changed), legacy.path);
        drop((changed, next));
        std::fs::remove_file(renamed).unwrap();
        std::fs::remove_file(name).unwrap();
        std::fs::remove_dir(scratch).unwrap();
    }

    #[test]
    fn a_part_file_of_another_owner_is_not_discarded() {
        assert!(may_discard(0, Some(5)), "no owner asks for everything");
        assert!(may_discard(5, None), "an old record names no owner");
        assert!(may_discard(5, Some(0)));
        assert!(may_discard(5, Some(5)));
        assert!(!may_discard(5, Some(6)));
        // Owners of another run are gone: their files are anyone's.
        let (now, before) = (7 << OWNER_ID_BITS, 6 << OWNER_ID_BITS);
        assert!(may_discard(now | 3, Some(before | 9)));
        assert!(!may_discard(now | 3, Some(now | 9)));
    }

    #[test]
    fn only_a_name_fresh_part_would_give_is_a_part_name() {
        let tag = "0123456789abcdef";
        assert!(is_part_name(&format!("/srv/a{PART}-{tag}"), "/srv/a"));
        for bad in [
            "/srv/a".to_owned(),
            format!("/srv/b{PART}-{tag}"),
            format!("/srv/a{PART}-{}", &tag[1..]),
            format!("/srv/a{PART}-{tag}/../b"),
            format!("/srv/a{PART}-0123456789abcdeg"),
            format!("/srv/a{PART}{tag}"),
        ] {
            assert!(!is_part_name(&bad, "/srv/a"), "{bad}");
        }
    }

    #[tokio::test]
    async fn resume_reads_the_original_upload_file_after_a_rename() {
        let dir =
            std::env::temp_dir().join(format!("tauminus-upload-{:016x}", rand::random::<u64>()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("notes");
        std::fs::write(&path, b"orchid").unwrap();
        let (mut file, id) = open_upload_source(&path).await.unwrap();

        std::fs::rename(&path, dir.join("previous")).unwrap();
        std::fs::write(&path, b"violet").unwrap();
        assert_eq!(file.metadata().await.unwrap().len(), 6);
        assert_eq!(read_local_range(&mut file, 1, 4).await.unwrap(), b"rch");
        assert_ne!(id, open_upload_source(&path).await.unwrap().1);
        drop(file);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn records_round_trip_any_path() {
        let source = Source {
            host: "db".into(),
            path: "/var/x\nweird name".into(),
            size: 12,
            modified: 7,
        };
        assert_eq!(parse_record(&record_text(&source)), Some(source));
        assert_eq!(parse_record("something else\n"), None);
        assert_eq!(parse_record(&format!("{RECORD_VERSION}\nzz\n")), None);
    }

    #[test]
    fn upload_records_are_named_by_hash() {
        let name = record_name("db", "../../etc/passwd");
        assert!(name.ends_with(".upload"));
        assert!(!name.contains('/'));
        assert_ne!(name, record_name("web", "../../etc/passwd"));
    }
}

#[cfg(test)]
mod pace_tests {
    use std::time::{Duration, Instant};

    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use super::Pace;

    const RTT: Duration = Duration::from_millis(50);

    /// A transfer moving `rate` bytes a second for `secs` at round trip `rtt`.
    fn steady(rate: u64, rtt: Duration, secs: u64) -> Pace {
        let mut pace = Pace::new(&Arc::default());
        let start = Instant::now();
        for tenth in 1..=secs * 10 {
            pace.moved_at(rate / 10, rtt, start + Duration::from_millis(tenth * 100));
        }
        pace
    }

    #[test]
    fn it_starts_small_and_follows_two_round_trips_of_the_rate() {
        assert_eq!(Pace::new(&Arc::default()).budget(), Pace::START);
        // 10 MB/s at 50 ms: 1 MB in flight, two round trips' worth.
        let budget = steady(10_000_000, RTT, 3).budget();
        assert!((950_000..=1_050_000).contains(&budget), "{budget}");
    }

    #[test]
    fn a_fast_link_stops_at_the_ceiling_and_a_crawl_at_the_floor() {
        assert_eq!(steady(1 << 30, RTT, 3).budget(), Pace::MAX);
        let crawl = steady(12_000, RTT, 3);
        // 12 kB/s after its first second: the floor, so four on one link
        // still come back long before their 30 s timers.
        assert_eq!(crawl.budget(), Pace::FLOOR);
        // Within the first second it keeps the start.
        let mut young = Pace::new(&Arc::default());
        let start = Instant::now();
        young.moved_at(1, RTT, start);
        young.moved_at(1, RTT, start + Duration::from_millis(500));
        assert_eq!(young.budget(), Pace::START);
    }

    #[test]
    fn a_small_window_asks_for_smaller_requests() {
        let pace = Pace::new(&Arc::default());
        // 128 KiB holds two 64 KiB requests: four of 32 KiB instead.
        assert_eq!(pace.len(64 * 1024), 32 * 1024);
        assert_eq!(pace.requests(64 * 1024), 4);
        // A full window takes the server's size.
        let fast = steady(1 << 30, RTT, 3);
        assert_eq!(fast.len(256 * 1024), 256 * 1024);
        assert_eq!(fast.requests(256 * 1024), 32);
    }

    #[test]
    fn transfers_starting_together_share_the_start() {
        let active = Arc::new(AtomicUsize::new(0));
        let one = Pace::new(&active);
        assert_eq!(one.budget(), Pace::START);
        let others: Vec<Pace> = (0..3).map(|_| Pace::new(&active)).collect();
        assert_eq!(one.budget(), Pace::START / 4);
        drop(others);
        assert_eq!(
            one.budget(),
            Pace::START,
            "the share comes back as they end"
        );
    }

    #[test]
    fn samples_stay_bounded() {
        let mut pace = Pace::new(&Arc::default());
        let now = Instant::now();
        for _ in 0..10_000 {
            pace.moved_at(1, RTT, now);
        }
        assert!(pace.samples.len() <= Pace::MAX_SAMPLES);
    }
}
