// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An older process can have a publication staged before the two libraries
//! split. A separate local base and a separate publisher are both necessary.

use super::{Doc, Flat, Inner, SNIPPET_KINDS, SyncError, interchange, json_flat, target_error};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use tauminus_store::JsonSnippetStore;

const PARTS: [(&str, &str); 6] = [
    ("doc", "doc"),
    ("staged", "staged"),
    ("projects.doc", "projects.doc"),
    ("projects.staged", "projects.staged"),
    ("settings.doc", "settings.doc"),
    ("settings.staged", "settings.staged"),
];

/// The independently editable v2 library and the old writer last shared `seed`.
/// Reconcile their visible edits before the usual stamped base/staged/peer merge.
#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct LibraryFork {
    pub(super) generation: Option<String>,
    pub(super) seed: Option<Flat>,
    previous: Option<Flat>,
}

impl LibraryFork {
    fn read(directory: &Path) -> Result<Option<Self>, SyncError> {
        let Some(inputs) = JsonSnippetStore::fork_libraries(directory)
            .map_err(|error| SyncError::Target(error.to_string()))?
        else {
            return Ok(None);
        };
        let flat = |library| {
            json_flat(
                &interchange::snippets_to_json(library).map_err(SyncError::Invalid)?,
                &SNIPPET_KINDS,
            )
        };
        Ok(Some(Self {
            generation: inputs.generation,
            seed: inputs.seed.as_ref().map(flat).transpose()?,
            previous: inputs.previous.as_ref().map(flat).transpose()?,
        }))
    }

    pub(super) fn reconcile(
        &self,
        current: &mut Flat,
        base: &Doc,
        staged: Option<&Doc>,
    ) -> Result<BTreeSet<String>, SyncError> {
        let mut deleted = BTreeSet::new();
        // A backup can lack the old list. Earlier upgraded builds also have no
        // recorded ancestor. Only a known ancestor proves a v2 removal.
        let empty = Flat::new();
        let seed = self.seed.as_ref().unwrap_or(&empty);
        // With no old library, the adopted and staged cells are still evidence
        // for values the old writer received. Preserve a seed-only record when
        // the backup has no stamp for it.
        let recovered;
        let previous = if let Some(previous) = &self.previous {
            previous
        } else {
            let snippets_only = |doc: &Doc| Doc {
                records: doc
                    .records
                    .iter()
                    .filter(|(key, _)| key.starts_with("snippet:"))
                    .map(|(key, record)| (key.clone(), record.clone()))
                    .collect(),
            };
            let mut known = snippets_only(base);
            if let Some(staged) = staged {
                known.merge(&snippets_only(staged));
            }
            recovered = known
                .records
                .into_iter()
                .filter(|(_, record)| record.alive())
                .fold(seed.clone(), |mut records, (key, record)| {
                    records.insert(key, record.values());
                    records
                });
            &recovered
        };
        if self.seed.is_none()
            && previous.iter().any(|(key, fields)| {
                current.get(key).is_some_and(|local| {
                    fields
                        .iter()
                        .any(|(field, value)| local.get(field).is_some_and(|held| held != value))
                })
            })
        {
            return Err(SyncError::Invalid(
                "the two snippet libraries differ and their common ancestor is missing; reconcile the different values in snippets-v2.json with snippets.json before syncing".into()
            ));
        }
        if self.seed.is_none() || self.previous.is_none() {
            for doc in [Some(base), staged].into_iter().flatten() {
                for (key, record) in &doc.records {
                    if key.starts_with("snippet:") && record.alive() && !seed.contains_key(key) {
                        current.entry(key.clone()).or_insert_with(|| {
                            previous
                                .get(key)
                                .cloned()
                                .unwrap_or_else(|| record.values())
                        });
                    }
                }
            }
        }
        for (key, seed) in seed {
            let (Some(local), Some(previous)) = (current.get_mut(key), previous.get(key)) else {
                // A known record removed on either branch remains a deletion,
                // including a first sync whose backup retained no stamped base.
                current.remove(key);
                deleted.insert(key.clone());
                continue;
            };
            for field in seed.keys().chain(previous.keys()) {
                if local.get(field) == seed.get(field) {
                    if let Some(value) = previous.get(field) {
                        local.insert(field.clone(), value.clone());
                    } else {
                        local.remove(field);
                    }
                }
            }
        }
        for (key, previous) in previous {
            if !seed.contains_key(key) {
                current
                    .entry(key.clone())
                    .or_insert_with(|| previous.clone());
            }
        }
        Ok(deleted)
    }
}

impl Inner {
    pub(super) fn prepare_snippet_profile(&self) -> Result<(), SyncError> {
        let Some(legacy) = self.legacy_path.as_deref() else {
            return Ok(());
        };
        if self.state_path.try_exists().map_err(|e| target_error(&e))? {
            return Ok(());
        }
        let dir = self
            .state_path
            .parent()
            .expect("the versioned sync state is in a directory");
        let mut dirs = fs::DirBuilder::new();
        dirs.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut dirs, 0o700);
        dirs.create(dir).map_err(|e| target_error(&e))?;
        let mut open = fs::OpenOptions::new();
        open.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut open, 0o600);
        let lock = open
            .open(dir.join("initialize.lock"))
            .map_err(|e| target_error(&e))?;
        lock.lock().map_err(|e| target_error(&e))?;
        if self.state_path.try_exists().map_err(|e| target_error(&e))? {
            return Ok(());
        }
        let directory = self
            .snippet_directory
            .as_ref()
            .expect("a fork has a library directory");
        self.fork_snippet_profile(legacy, directory)
    }

    fn fork_snippet_profile(&self, legacy: &Path, directory: &Path) -> Result<(), SyncError> {
        let fork = LibraryFork::read(directory)?;
        let header = self.read_local(legacy, "state")?;
        let (mut state, imported) =
            Self::decode_header(self.max_schema, header.as_deref().map(Vec::as_slice))?;
        // The old process uses atomic replacements but cannot take our lock.
        // Recheck the files after collecting the snapshot. A changing source
        // is retried on the next sync, before any publisher can be exposed.
        let mut parts = Vec::new();
        for (extension, kind) in PARTS {
            let source = legacy.with_extension(extension);
            parts.push((
                source.clone(),
                extension,
                kind,
                if imported && (kind != "staged" || state.staged) {
                    self.read_local(&source, kind)?
                } else {
                    None
                },
            ));
        }
        let changed = || {
            SyncError::Target(
                "the previous sync profile changed during upgrade; try sync again".into(),
            )
        };
        let mut has_base = false;
        for (source, extension, kind, bytes) in parts {
            if imported
                && (kind != "staged" || state.staged)
                && self.read_local(&source, kind)? != bytes
            {
                return Err(changed());
            }
            let destination = self.state_path.with_extension(extension);
            if let Some(bytes) = bytes {
                let doc: Doc = serde_json::from_slice(&bytes)
                    .map_err(|e| SyncError::Invalid(format!("the sync state: {e}")))?;
                self.save_local(&destination, kind, &doc)?;
                if kind == "doc" {
                    has_base = true;
                    state.doc = doc;
                }
            } else {
                match fs::remove_file(destination) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        return Err(target_error(&e));
                    }
                    _ => {}
                }
            }
        }
        if self.read_local(legacy, "state")? != header || LibraryFork::read(directory)? != fork {
            return Err(changed());
        }
        state.snippet_fork = fork;
        if imported && !has_base && state.joined {
            // A header-only backup knows the watermarks, but its missing base
            // cannot stand in for the data. Read the same objects again.
            state.reread.extend(state.seen.keys().cloned());
            state.reread.insert(state.device.clone());
        }
        // Only the final header makes the new generation usable. The old
        // writer can still finish or restart using its untouched files.
        if imported {
            self.switch_publisher(&mut state)
        } else {
            self.save_state(&mut state, None)
        }
    }
}

#[cfg(test)]
mod tests;
