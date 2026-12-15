// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Commands' full output on disk (ADR 0048): one file per command,
//! `<id>.out.sealed`, in one folder, sealed to the vault's recordings key
//! (see `sealed_stream`). Nothing about them is kept in the clear but the
//! file's name, size and age; the history entry that names a file is in
//! the encrypted history. The folder and files are this user's only.

use std::fs::DirEntry;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use tauminus_app::ports::{OutputFile, OutputFileSink, OutputFileStore};
use tauminus_domain::command_output::OutputId;
use zeroize::{Zeroize, Zeroizing};

use crate::sealed_stream::{Ending, Kind, SealedError, SealedWriter, read};

const SUFFIX: &str = ".out.sealed";
/// Plain bytes gathered before they are sealed as one frame.
const GATHER: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct FileOutputStore {
    dir: PathBuf,
}

impl FileOutputStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The folder, this user's only, even if it was there before.
    fn ensure_dir(&self) -> Result<(), String> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&self.dir).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// The file of `id`: an [`OutputId`] is 32 hex digits, so it names a
    /// file in the folder and nothing else.
    fn path(&self, id: &OutputId) -> PathBuf {
        self.dir.join(format!("{id}{SUFFIX}"))
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "a map_err adapter takes the error by value"
)]
fn sealed(error: SealedError) -> String {
    error.to_string()
}

struct FileSink {
    writer: SealedWriter,
    /// Records not yet sealed; wiped as they go.
    pending: Zeroizing<Vec<u8>>,
}

impl FileSink {
    fn seal_pending(&mut self) -> Result<(), String> {
        if !self.pending.is_empty() {
            self.writer.write(&self.pending).map_err(sealed)?;
            Zeroize::zeroize(&mut *self.pending);
            self.pending.clear();
        }
        Ok(())
    }
}

impl OutputFileSink for FileSink {
    /// Never grows the gathered bytes past their first buffer, so no copy
    /// of them is freed unwiped: what does not fit is sealed straight.
    fn write(&mut self, mut records: &[u8]) -> Result<(), String> {
        while !records.is_empty() {
            let room = GATHER - self.pending.len();
            let (now, rest) = records.split_at(room.min(records.len()));
            self.pending.extend_from_slice(now);
            records = rest;
            if self.pending.len() >= GATHER {
                self.seal_pending()?;
            }
        }
        Ok(())
    }

    /// Seals what is gathered and writes it out, so a crash loses at most
    /// the time since.
    fn flush(&mut self) -> Result<(), String> {
        self.seal_pending()?;
        self.writer.flush().map_err(sealed)
    }

    fn finish(mut self: Box<Self>) -> Result<(), String> {
        self.seal_pending()?;
        let Self { writer, .. } = *self;
        writer.finish(b"").map_err(sealed)
    }
}

impl OutputFileStore for FileOutputStore {
    fn new_id(&self) -> OutputId {
        let mut bytes = [0u8; 16];
        if rand::TryRng::try_fill_bytes(&mut rand::rngs::SysRng, &mut bytes).is_err() {
            // Unique enough for a file name; not a secret.
            let now = std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            bytes = now.to_le_bytes();
        }
        OutputId::from_random(bytes)
    }

    fn create(&self, id: &OutputId, public: &[u8; 32]) -> Result<Box<dyn OutputFileSink>, String> {
        self.ensure_dir()?;
        let writer = SealedWriter::create(&self.path(id), Kind::CommandOutput, id.as_str(), public)
            .map_err(sealed)?;
        Ok(Box::new(FileSink {
            writer,
            pending: Zeroizing::new(Vec::with_capacity(GATHER)),
        }))
    }

    fn read(
        &self,
        id: &OutputId,
        secret: &[u8; 32],
        each: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Option<bool>, String> {
        match read(
            &self.path(id),
            Kind::CommandOutput,
            id.as_str(),
            secret,
            each,
        ) {
            Ok(Ending::Complete) => Ok(Some(true)),
            Ok(Ending::CutShort) => Ok(Some(false)),
            Err(SealedError::Io(e)) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(sealed(e)),
        }
    }

    /// Tries every file; one that will not go does not keep the rest.
    fn delete(&self, ids: &[OutputId]) -> Result<usize, String> {
        let mut removed = 0;
        let mut failed = None;
        for id in ids {
            match std::fs::remove_file(self.path(id)) {
                Ok(()) => removed += 1,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => {
                    failed.get_or_insert_with(|| format!("could not remove output {id}: {e}"));
                }
            }
        }
        failed.map_or(Ok(removed), Err)
    }

    /// One look per id: no link is followed and only a file counts.
    fn present(&self, ids: &[OutputId]) -> Result<Vec<OutputId>, String> {
        let mut found = Vec::new();
        for id in ids {
            match std::fs::symlink_metadata(self.path(id)) {
                Ok(meta) if meta.is_file() => found.push(id.clone()),
                Ok(_) => {}
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => return Err(e.to_string()),
            }
        }
        Ok(found)
    }

    fn list(&self) -> Result<Vec<OutputFile>, String> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e.to_string()),
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|e| e.to_string())?;
            if let Some(file) = listed(&entry) {
                files.push(file);
            }
        }
        Ok(files)
    }
}

/// The output `entry` is, when its name is one this store makes and it is
/// a file, not a link or a folder. Its facts come with the listing, not a
/// call per file: no link is followed.
fn listed(entry: &DirEntry) -> Option<OutputFile> {
    let name = entry.file_name();
    let id = OutputId::parse(name.to_str()?.strip_suffix(SUFFIX)?).ok()?;
    if !entry.file_type().ok()?.is_file() {
        return None;
    }
    let meta = entry.metadata().ok()?;
    let modified_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
    Some(OutputFile {
        id,
        bytes: meta.len(),
        modified_ms,
    })
}

#[cfg(test)]
mod tests;
