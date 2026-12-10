// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A bounded write-ahead record links note revisions to the SDK's durable user row.
use super::{Prepared, evidence};
use crate::diff_notes::DiffNoteVersionSpec;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

mod writer;
pub(super) use writer::Writer;

const UNCERTAIN: &str =
    "The previous note delivery could not be verified. Its notes have been retained.";
const MAX_RECORD: u64 = 512 * 1024;
pub(super) type Receipt = Option<Vec<DiffNoteVersionSpec>>;

pub(super) struct Request {
    pub directory: PathBuf,
    pub batch: Batch,
    pub saved: HashMap<String, u32>,
}

#[derive(Serialize, Deserialize)]
pub(super) struct Batch {
    pub id: String,
    pub digest: [u8; 32],
    pub versions: Vec<DiffNoteVersionSpec>,
}
impl Batch {
    pub(super) fn new(id: String, versions: Vec<DiffNoteVersionSpec>, text: &str) -> Self {
        Self {
            id,
            versions,
            digest: Sha256::digest(text.as_bytes()).into(),
        }
    }

    fn still_outstanding(&self, next: &Request) -> bool {
        self.versions.iter().any(|old| {
            next.saved.get(&old.id) == Some(&old.revision)
                || next
                    .batch
                    .versions
                    .binary_search_by(|v| v.id.cmp(&old.id))
                    .is_ok_and(|i| next.batch.versions[i].revision == old.revision)
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Checkpoint {
    pub size: u64,
    pub dev: u64,
    pub ino: u64,
    pub digest: [u8; 32],
}

#[derive(Serialize, Deserialize)]
pub(super) struct Record {
    scope: String,
    lock_id: [u64; 2],
    pub batch: Batch,
    pub checkpoint: Checkpoint,
    // Older receipts can still prove presence. They cannot prove that a missing row is safe to retry.
    #[serde(default)]
    writer: Option<Writer>,
}

pub(super) struct History {
    #[cfg(target_os = "linux")]
    pub stamp: (i64, i64),
    pub current: bool,
    pub previous: bool,
    pub checkpoint: Checkpoint,
    pub parents: [[u64; 2]; 2],
    pub file: File,
}

pub(super) struct Lease {
    _journal: File,
    _history: File,
}

pub(super) enum Decision {
    Confirmed(Receipt),
    Write(String, Lease),
}

fn scope(project: &tauminus_domain::ProjectId, session: &str) -> String {
    let digest = Sha256::digest(format!("{}\0{session}", project.as_str()).as_bytes());
    let mut scope = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        write!(&mut scope, "{byte:02x}").expect("writing to a string cannot fail");
    }
    scope
}

/// Sample the process while the newly spawned child handle still owns its PID.
pub(super) fn capture_writer(pid: Option<u32>) -> Option<Writer> {
    pid.and_then(|pid| Writer::capture(pid).ok())
}

pub(super) fn reconcile(
    context: &Prepared,
    session: &str,
    request: Request,
    sdk_writer: Option<Writer>,
) -> Result<Decision, &'static str> {
    let scope = scope(&context.project, session);
    let mut journal = Journal::open(&request.directory, &scope).map_err(|_| UNCERTAIN)?;
    let (confirmed, history) = inspect(context, session, &request, &scope, &mut journal)?;
    if let Some(versions) = confirmed {
        return Ok(Decision::Confirmed(Some(versions)));
    }
    let id = request.batch.id.clone();
    let writer = sdk_writer.ok_or(UNCERTAIN)?;
    journal
        .save(&Record {
            scope,
            lock_id: identity(&journal.lock).map_err(|_| UNCERTAIN)?,
            batch: request.batch,
            writer: Some(writer),
            checkpoint: history.checkpoint.clone(),
        })
        .map_err(|_| UNCERTAIN)?;
    if !evidence::current_history(context, session, &history) {
        return Err(UNCERTAIN);
    }
    Ok(Decision::Write(
        id,
        Lease {
            _journal: journal.lock,
            _history: history.file,
        },
    ))
}

/// Read-only comparison for Raw. Never prepare a new SDK write or replace its witness.
pub(super) fn raw_receipt(
    context: &Prepared,
    session: &str,
    request: &Request,
) -> Result<Receipt, &'static str> {
    let scope = scope(&context.project, session);
    let mut journal = Journal::open(&request.directory, &scope).map_err(|_| UNCERTAIN)?;
    inspect(context, session, request, &scope, &mut journal).map(|(receipt, _)| receipt)
}

pub(super) fn has_journal(
    directory: &Path,
    project: &tauminus_domain::ProjectId,
    session: &str,
) -> Result<bool, &'static str> {
    let scope = scope(project, session);
    let locks = directory
        .parent()
        .ok_or(UNCERTAIN)?
        .join("chat-note-delivery-locks");
    for path in [
        locks.join(format!("{scope}.lock")),
        directory.join(format!("{scope}.json")),
    ] {
        match path.symlink_metadata() {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(_) => return Err(UNCERTAIN),
        }
    }
    Ok(false)
}

fn inspect(
    context: &Prepared,
    session: &str,
    request: &Request,
    scope: &str,
    journal: &mut Journal,
) -> Result<(Receipt, History), &'static str> {
    let mut previous = journal.read().map_err(|_| UNCERTAIN)?;
    if let Some(old) = &mut previous {
        let actual = super::peer::batch_id(&context.project, session, &mut old.batch.versions)
            .map_err(|_| UNCERTAIN)?;
        if old.scope != scope
            || old.lock_id != identity(&journal.lock).map_err(|_| UNCERTAIN)?
            || actual != old.batch.id
            || (actual == request.batch.id && old.batch.digest != request.batch.digest)
        {
            return Err(UNCERTAIN);
        }
    }
    // Establish death before reading history. If an orphan writes and exits during the scan,
    // an earlier observation of absence must never authorize another submission.
    let prior_gone = previous
        .as_ref()
        .is_none_or(|record| record.writer.as_ref().is_some_and(Writer::gone));
    let history = evidence::history(context, session, &request.batch, previous.as_ref())?;
    if previous.is_some() && !history.previous && !prior_gone {
        return Err(
            "The previous SDK writer may still save these notes. Retry after its delivery can be verified.",
        );
    }
    journal.check().map_err(|_| UNCERTAIN)?;
    if !evidence::current_history(context, session, &history) {
        return Err(UNCERTAIN);
    }
    let confirmed = if let Some(old) = previous
        && history.previous
        && old.batch.id != request.batch.id
        && old.batch.still_outstanding(request)
    {
        Some(old.batch.versions)
    } else if history.current {
        Some(request.batch.versions.clone())
    } else {
        None
    };
    Ok((confirmed, history))
}

fn changed() -> io::Error {
    io::Error::other("Note delivery storage changed")
}

fn identity(file: &File) -> io::Result<[u64; 2]> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = file.metadata()?;
        Ok([meta.dev(), meta.ino()])
    }
    #[cfg(not(unix))]
    {
        let _ = file;
        Err(changed())
    }
}

fn open(path: &Path, directory: bool, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(create).create(create);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600).custom_flags(
            nix::libc::O_NOFOLLOW
                | nix::libc::O_NONBLOCK
                | if directory { nix::libc::O_DIRECTORY } else { 0 },
        );
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
        return Err(changed());
    }
    Ok(file)
}

struct Journal {
    root: PathBuf,
    dir: File,
    lock: File,
    lock_path: PathBuf,
    record_name: String,
    original: Option<(File, Vec<u8>)>,
}

impl Journal {
    fn open(root: &Path, scope: &str) -> io::Result<Self> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder.create(root)?;
        // Keep the witness outside the records directory. Replacing that entire
        // directory between launches must not look like the first delivery.
        let parent = root.parent().ok_or_else(changed)?;
        let witnesses = parent.join("chat-note-delivery-locks");
        builder.create(&witnesses)?;
        let dir = open(root, true, false)?;
        let witness_dir = open(&witnesses, true, false)?;
        let lock_path = witnesses.join(format!("{scope}.lock"));
        let lock = open(&lock_path, false, true)?;
        witness_dir.sync_all()?;
        lock.try_lock().map_err(io::Error::other)?;
        if let Some(parent) = root.parent() {
            open(parent, true, false)?.sync_all()?;
        }
        let journal = Self {
            root: root.into(),
            dir,
            lock,
            lock_path,
            record_name: format!("{scope}.json"),
            original: None,
        };
        journal.check_directory()?;
        journal.recover_publication()?;
        Ok(journal)
    }

    // The named stage stays linked until the new record and its sealed witness
    // are durable. No frame can be sent in this interval. A replacement keeps
    // the old witness at offset zero until the new inode is published.
    fn recover_publication(&self) -> io::Result<()> {
        let directory = self.pinned();
        let target = directory.join(&self.record_name);
        let pending = directory.join(format!("{}.pending", self.record_name));
        let stage = match open(&pending, false, false) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        };
        let proposed = self.file_witness(&stage)?;
        let mut evidence = Vec::new();
        open(&self.lock_path, false, false)?
            .take(129)
            .read_to_end(&mut evidence)?;
        let published = match open(&target, false, false) {
            Ok(file) => Some(self.file_witness(&file)?),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let prepared_first = evidence.strip_suffix(b"P") == Some(proposed.as_slice());
        self.check_directory()?;
        match published {
            // First prepare, including a short witness or the legacy synced marker.
            None if proposed.starts_with(&evidence) || prepared_first => self.lock.set_len(0)?,
            Some(current) if current == proposed => {
                // A sealed or first-published record, or a replacement whose second
                // witness still authenticates it while the first is being sealed.
                if evidence != proposed
                    && !prepared_first
                    && !(evidence.len() == 128 && evidence[64..] == proposed)
                {
                    return Err(changed());
                }
                let mut lock = &self.lock;
                lock.rewind()?;
                lock.write_all(&proposed)?;
                self.lock.sync_all()?;
                self.lock.set_len(64)?;
            }
            Some(current)
                if evidence.starts_with(&current)
                    && proposed.starts_with(&evidence[current.len()..]) =>
            {
                // The previous record is still authoritative. Only drop its staged successor.
                self.lock.set_len(64)?;
            }
            _ => return Err(changed()),
        }
        self.lock.sync_all()?;
        std::fs::remove_file(pending)?;
        self.dir.sync_all()
    }

    fn file_witness(&self, file: &File) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        file.take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(changed());
        }
        self.witness(file, &bytes)
    }

    fn pinned(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd as _;
            PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd()))
        }
        #[cfg(not(target_os = "linux"))]
        {
            self.root.clone()
        }
    }

    fn check_directory(&self) -> io::Result<()> {
        if identity(&self.dir)? != identity(&open(&self.root, true, false)?)?
            || identity(&self.lock)? != identity(&open(&self.lock_path, false, false)?)?
        {
            return Err(changed());
        }
        Ok(())
    }

    fn check(&self) -> io::Result<()> {
        self.check_directory()?;
        match (
            self.original.as_ref(),
            open(&self.pinned().join(&self.record_name), false, false),
        ) {
            (Some((old, expected)), Ok(now)) if identity(old)? == identity(&now)? => {
                let mut bytes = Vec::new();
                (&now).take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
                let mut witness = Vec::new();
                open(&self.lock_path, false, false)?
                    .take(65)
                    .read_to_end(&mut witness)?;
                if bytes.len() as u64 > MAX_RECORD
                    || &witness != expected
                    || self.witness(&now, &bytes)? != witness
                {
                    return Err(changed());
                }
                Ok(())
            }
            (None, Err(e))
                if e.kind() == io::ErrorKind::NotFound && self.lock.metadata()?.len() == 0 =>
            {
                Ok(())
            }
            _ => Err(changed()),
        }
    }

    // The durable lock inode remembers which exact record was published. A missing,
    // replaced or rolled-back record cannot turn an uncertain send into a new one.
    fn witness(&self, file: &File, bytes: &[u8]) -> io::Result<Vec<u8>> {
        let [dev, ino] = identity(file)?;
        let mut witness = Vec::with_capacity(64);
        for part in identity(&self.dir)? {
            witness.extend(part.to_be_bytes());
        }
        witness.extend(dev.to_be_bytes());
        witness.extend(ino.to_be_bytes());
        witness.extend(Sha256::digest(bytes));
        Ok(witness)
    }

    fn read(&mut self) -> io::Result<Option<Record>> {
        let name = self.pinned().join(&self.record_name);
        let file = match open(&name, false, false) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound && self.lock.metadata()?.len() == 0 => {
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        if self.lock.metadata()?.len() != 64 || file.metadata()?.len() > MAX_RECORD {
            return Err(changed());
        }
        let mut bytes = Vec::new();
        (&file).take(MAX_RECORD + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(changed());
        }
        let mut witness = Vec::new();
        self.lock.rewind()?;
        (&self.lock).take(65).read_to_end(&mut witness)?;
        if witness != self.witness(&file, &bytes)? {
            return Err(changed());
        }
        let record = serde_json::from_slice(&bytes)?;
        self.original = Some((file, witness));
        self.check()?;
        Ok(Some(record))
    }

    fn save(&mut self, record: &Record) -> io::Result<()> {
        let bytes = serde_json::to_vec(record)?;
        if bytes.len() as u64 > MAX_RECORD {
            return Err(changed());
        }
        let directory = self.pinned();
        let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
        staged.write_all(&bytes)?;
        staged.as_file().sync_all()?;
        self.check()?;
        let first = self.original.is_none();
        let pending = directory.join(format!("{}.pending", self.record_name));
        std::fs::hard_link(staged.path(), &pending)?;
        self.dir.sync_all()?;
        let witness = self.witness(staged.as_file(), &bytes)?;
        self.lock.seek(io::SeekFrom::End(0))?;
        #[cfg(all(test, target_os = "linux"))]
        if std::env::var("TAUMINUS_JOURNAL_CRASH").as_deref()
            == Ok(if first {
                "first-short"
            } else {
                "replacement-short"
            })
        {
            self.lock.write_all(&witness[..32])?;
            std::process::exit(76);
        }
        self.lock.write_all(&witness)?;
        #[cfg(all(test, target_os = "linux"))]
        crash_at(first, "witness");
        if first {
            self.lock.write_all(b"P")?;
        }
        self.lock.sync_all()?;
        #[cfg(all(test, target_os = "linux"))]
        crash_at(first, "prepared");
        let target = directory.join(&self.record_name);
        let published = if first {
            staged.persist_noclobber(target)
        } else {
            staged.persist(target)
        };
        let published = published.map_err(|e| e.error)?;
        self.dir.sync_all()?;
        #[cfg(all(test, target_os = "linux"))]
        crash_at(first, "published");
        if !first {
            self.lock.rewind()?;
            self.lock.write_all(&witness)?;
            self.lock.sync_all()?;
        }
        self.lock.set_len(64)?;
        self.lock.sync_all()?;
        #[cfg(all(test, target_os = "linux"))]
        crash_at(first, "sealed");
        std::fs::remove_file(pending)?;
        self.dir.sync_all()?;
        self.original = Some((published, witness));
        self.check()
    }
}

#[cfg(all(test, target_os = "linux"))]
fn crash_at(first: bool, boundary: &str) {
    let publication = if first { "first" } else { "replacement" };
    if std::env::var("TAUMINUS_JOURNAL_CRASH").as_deref()
        == Ok(&format!("{publication}-{boundary}"))
    {
        std::process::exit(76);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    #[test]
    fn note_journal_refuses_in_place_corruption_rolled_back_files_and_partial_witnesses() {
        for damage in ["content", "identity", "witness", "directory"] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("state");
            let mut journal = Journal::open(&root, "scope").unwrap();
            let record = Record {
                scope: "scope".into(),
                lock_id: identity(&journal.lock).unwrap(),
                batch: Batch::new("id".into(), vec![], "text"),
                writer: None,
                checkpoint: Checkpoint {
                    size: 1,
                    dev: 1,
                    ino: 1,
                    digest: [0; 32],
                },
            };
            journal.save(&record).unwrap();
            let file = root.join("scope.json");
            let original = std::fs::read(&file).unwrap();
            match damage {
                "content" => {
                    let mut changed = original.clone();
                    changed.push(b' ');
                    std::fs::write(&file, changed).unwrap();
                }
                "identity" => {
                    let copy = root.join("copy");
                    std::fs::write(&copy, &original).unwrap();
                    std::fs::rename(copy, &file).unwrap();
                }
                "witness" => {
                    std::fs::write(&journal.lock_path, b"interrupted").unwrap();
                }
                _ => {
                    std::fs::remove_file(&file).unwrap();
                    std::fs::create_dir(&file).unwrap();
                }
            }
            assert!(journal.check().is_err(), "{damage}");
            drop(journal);
            assert!(
                Journal::open(&root, "scope").unwrap().read().is_err(),
                "{damage}"
            );
        }
    }

    #[test]
    fn note_journal_refuses_concurrent_writers_missing_records_and_directory_replacement() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("state");
        let mut one = Journal::open(&path, "scope").unwrap();
        assert!(one.read().unwrap().is_none());
        assert!(Journal::open(&path, "scope").is_err());
        let record = Record {
            scope: "scope".into(),
            lock_id: identity(&one.lock).unwrap(),
            batch: Batch::new("id".into(), vec![], "secret note"),
            writer: None,
            checkpoint: Checkpoint {
                size: 1,
                dev: 1,
                ino: 1,
                digest: [0; 32],
            },
        };
        one.save(&record).unwrap();
        let bytes = std::fs::read_to_string(path.join("scope.json")).unwrap();
        assert!(!bytes.contains("secret note"));
        std::fs::rename(&path, tmp.path().join("old")).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(one.save(&record).is_err());
        assert!(!path.join("scope.json").exists());
        drop(one);
        assert!(Journal::open(&path, "scope").unwrap().read().is_err());
        let old = tmp.path().join("old");
        std::fs::remove_file(old.join("scope.json")).unwrap();
        assert!(Journal::open(&old, "scope").unwrap().read().is_err());
    }
}
