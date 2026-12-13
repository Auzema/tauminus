// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use super::{AddedEntry, ConfigEntry, EntryError};
use serde::{Deserialize, Serialize};
use tauminus_domain::agent_launch::AgentCli;
use tauminus_domain::{HostId, HostRef};

#[derive(Debug, Clone)]
pub(super) struct Registry(PathBuf);

#[derive(Debug)]
pub struct Receipt {
    pub id: String,
    pub confirmed: bool,
    pub added: AddedEntry,
    pub(super) binding: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    host: Option<String>,
    binding: Option<String>,
    cli: String,
    file: String,
    line: String,
    at_ms: u64,
}

fn error(e: impl std::fmt::Display) -> EntryError {
    EntryError::Receipt(e.to_string())
}
const ACK: &[u8] = b"\nowned\n";

fn receipt_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

struct RegistryLock(File);
impl Drop for RegistryLock {
    fn drop(&mut self) {
        // A concurrently spawned child can briefly inherit the descriptor before exec.
        // Release this critical section without waiting for that child to close its copy.
        let _ = self.0.unlock();
    }
}
impl Registry {
    pub(super) fn new(path: PathBuf) -> Self {
        Self(path)
    }
    fn lock(&self) -> Result<RegistryLock, EntryError> {
        fs::create_dir_all(&self.0).map_err(error)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(self.0.join("registry.lock"))
            .map_err(error)?;
        lock.try_lock().map_err(error)?;
        Ok(RegistryLock(lock))
    }
    fn read(path: &Path, id: &str) -> Result<Receipt, EntryError> {
        let file = File::open(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                EntryError::Unknown
            } else {
                error(e)
            }
        })?;
        if file.metadata().map_err(error)?.len() > 64 * 1024 {
            return Err(error("oversize receipt"));
        }
        let mut bytes = Vec::new();
        file.take(64 * 1024)
            .read_to_end(&mut bytes)
            .map_err(error)?;
        // Legacy .json receipts were published only after success. New receipts
        // are visible before dispatch; only a full post-success marker grants removal.
        let (json, confirmed) = if path.extension().is_some_and(|e| e == "json") {
            (bytes.as_slice(), true)
        } else if let Some((i, _)) = bytes.iter().enumerate().find(|(_, b)| **b == b'\n') {
            (&bytes[..i], &bytes[i..] == ACK)
        } else {
            (bytes.as_slice(), false)
        };
        let r: Record = serde_json::from_slice(json).map_err(error)?;
        let host = match r.host {
            Some(s) => HostRef::Saved(HostId::parse(&s).map_err(error)?),
            None => HostRef::Local,
        };
        let cli = AgentCli::ALL
            .into_iter()
            .find(|cli| cli.id() == r.cli)
            .ok_or_else(|| error("unknown agent"))?;
        let entry = ConfigEntry {
            cli,
            file: r.file,
            line: r.line,
        };
        super::check(&entry)?;
        Ok(Receipt {
            id: id.to_owned(),
            confirmed,
            binding: r.binding,
            added: AddedEntry {
                host,
                entry,
                consented_at_ms: r.at_ms,
            },
        })
    }
    pub(super) fn list(&self, host: &HostRef) -> Result<Vec<Receipt>, EntryError> {
        let files = match fs::read_dir(&self.0) {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(error(e)),
        };
        let mut rows = Vec::new();
        for file in files {
            let path = file.map_err(error)?.path();
            if path
                .extension()
                .is_none_or(|e| e != "json" && e != "pending")
            {
                continue;
            }
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| receipt_id(s))
                .ok_or_else(|| error("invalid receipt name"))?;
            let row = match Self::read(&path, id) {
                Err(EntryError::Unknown) => continue,
                result => result?,
            };
            if row.added.host == *host {
                rows.push(row);
            }
        }
        rows.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(rows)
    }
    pub(super) fn reserve(
        &self,
        host: &HostRef,
        entry: &ConfigEntry,
        at_ms: u64,
        binding: Option<&str>,
    ) -> Result<Pending, EntryError> {
        let lock = self.lock()?;
        let id = format!("{:032x}", rand::random::<u128>());
        let path = self.0.join(format!("{id}.pending"));
        let temporary = path.with_extension("tmp");
        let record = Record {
            host: match host {
                HostRef::Local => None,
                HostRef::Saved(id) => Some(id.to_string()),
            },
            binding: binding.map(str::to_owned),
            cli: entry.cli.id().into(),
            file: entry.file.clone(),
            line: entry.line.clone(),
            at_ms,
        };
        let mut options = File::options();
        options.create_new(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary).map_err(error)?;
        let write = (|| {
            file.write_all(&serde_json::to_vec(&record).map_err(error)?)
                .map_err(error)?;
            file.sync_all().map_err(error)?;
            fs::rename(&temporary, &path).map_err(error)?;
            sync_parent(&path)
        })();
        if let Err(e) = write {
            let _ = fs::remove_file(&temporary);
            return Err(e);
        }
        Ok(Pending {
            path,
            file,
            _lock: lock,
        })
    }
    pub(super) fn claim(&self, host: &HostRef, id: &str) -> Result<Claim, EntryError> {
        if !receipt_id(id) {
            return Err(EntryError::Unknown);
        }
        let lock = self.lock()?;
        let pending = self.0.join(format!("{id}.pending"));
        let (path, receipt) = match Self::read(&pending, id) {
            Ok(receipt) => (pending, receipt),
            Err(EntryError::Unknown) => {
                let legacy = self.0.join(format!("{id}.json"));
                let receipt = Self::read(&legacy, id)?;
                (legacy, receipt)
            }
            Err(e) => return Err(e),
        };
        if receipt.added.host != *host {
            return Err(EntryError::Unknown);
        }
        if !receipt.confirmed {
            return Err(EntryError::Unconfirmed);
        }
        Ok(Claim {
            path,
            receipt,
            _lock: lock,
        })
    }
}
pub(super) struct Pending {
    path: PathBuf,
    file: File,
    _lock: RegistryLock,
}
impl Pending {
    /// The filename and intent are already durable. Mark only a positive host
    /// acknowledgement; a crash or failed acknowledgement write leaves the intent visible.
    pub(super) fn commit(mut self) -> Result<(), EntryError> {
        self.file
            .write_all(ACK)
            .and_then(|()| self.file.sync_all())
            .map_err(error)
    }
    pub(super) fn discard(self) -> Result<(), EntryError> {
        drop(self.file);
        fs::remove_file(&self.path).map_err(error)?;
        sync_parent(&self.path)
    }
}
pub(super) struct Claim {
    path: PathBuf,
    pub receipt: Receipt,
    _lock: RegistryLock,
}
impl Claim {
    pub(super) fn retire(self) -> Result<(), EntryError> {
        fs::remove_file(&self.path).map_err(error)?;
        sync_parent(&self.path)
    }
}
#[cfg_attr(
    not(unix),
    expect(clippy::unnecessary_wraps, reason = "only Unix flushes a folder")
)]
fn sync_parent(path: &Path) -> Result<(), EntryError> {
    #[cfg(unix)]
    File::open(path.parent().expect("receipt directory"))
        .and_then(|f| f.sync_all())
        .map_err(error)?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_acknowledgement_keeps_the_intent_visible_without_ownership() {
        let root =
            std::env::temp_dir().join(format!("tauminus-hook-ack-{:032x}", rand::random::<u128>()));
        let reg = Registry::new(root.clone());
        let entry = ConfigEntry {
            cli: AgentCli::Custom,
            file: "/fixture/hooks".into(),
            line: "on_status = test".into(),
        };
        let mut intent = reg.reserve(&HostRef::Local, &entry, 17, None).unwrap();
        // Force the post-success ownership write to fail on the already reserved file.
        intent.file = File::open(&intent.path).unwrap();
        assert!(intent.commit().is_err());
        let reopened = Registry::new(root.clone());
        let row = reopened.list(&HostRef::Local).unwrap().pop().unwrap();
        assert!(!row.confirmed);
        assert_eq!(row.added.entry, entry);
        assert_eq!(
            reopened.claim(&HostRef::Local, &row.id).err(),
            Some(EntryError::Unconfirmed)
        );
        let path = root.join(format!("{}.pending", row.id));
        File::options()
            .append(true)
            .open(path)
            .unwrap()
            .write_all(b"\now")
            .unwrap();
        assert!(!reopened.list(&HostRef::Local).unwrap()[0].confirmed);
        fs::remove_dir_all(root).unwrap();
    }
}
