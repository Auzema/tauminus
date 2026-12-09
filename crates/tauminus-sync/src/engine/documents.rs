// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Independently versioned parts, outside the records older clients stamp.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;

use super::{
    Clash, Clock, Doc, Flat, Inner, Read, State, SyncData, SyncError, interchange, projects,
    settings, short,
};

/// Surplus held fields keep their effective values beside the exact cells they
/// refer to, in the same sealed write. The ordinary document is a JSON object.
/// Older readers reject the tuple while a backlog exists.
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct LocalDocument {
    pub(super) doc: Doc,
    pub(super) deferred: Flat,
}

impl LocalDocument {
    fn save(&self, inner: &Inner, path: &std::path::Path, name: &str) -> Result<(), SyncError> {
        if self.deferred.is_empty() {
            inner.save_local(path, name, &self.doc)
        } else {
            inner.save_local(path, name, &(&self.doc, &self.deferred))
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Projects,
    Settings,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Projects => "projects",
            Self::Settings => "settings",
        }
    }

    fn version(self) -> u32 {
        match self {
            Self::Projects => interchange::PROJECTS_VERSION,
            Self::Settings => interchange::SETTINGS_VERSION,
        }
    }

    fn limit(self) -> usize {
        match self {
            Self::Projects => 24 << 20,
            Self::Settings => 2 << 20,
        }
    }

    pub(super) fn check_size(self, doc: &Doc) -> Result<(), String> {
        let part = Document {
            version: self.version(),
            doc,
        };
        let bytes = serde_json::to_vec(&part).map_err(|e| e.to_string())?;
        if bytes.len() > self.limit() {
            return Err(format!(
                "the {} part exceeds {} MiB",
                self.name(),
                self.limit() >> 20
            ));
        }
        Ok(())
    }

    pub(super) fn record(self, key: &str) -> bool {
        match self {
            Self::Projects => key.starts_with("project:"),
            Self::Settings => key.starts_with("setting:"),
        }
    }

    pub(super) fn path(self, inner: &Inner, ext: &str) -> PathBuf {
        inner
            .state_path
            .with_extension(format!("{}.{ext}", self.name()))
    }

    pub(super) fn base(self, state: &State) -> &LocalDocument {
        match self {
            Self::Projects => &state.projects,
            Self::Settings => &state.settings,
        }
    }

    fn base_mut(self, state: &mut State) -> &mut LocalDocument {
        match self {
            Self::Projects => &mut state.projects,
            Self::Settings => &mut state.settings,
        }
    }

    fn metadata(self, state: &State) -> &Metadata {
        match self {
            Self::Projects => &state.project_sync,
            Self::Settings => &state.settings_sync,
        }
    }

    pub(super) fn available(self, data: &SyncData) -> bool {
        match self {
            Self::Projects => data.preferences.records.projects && !data.projects_unavailable,
            Self::Settings => data.preferences.settings && data.settings.is_some(),
        }
    }

    pub(super) fn load(
        self,
        inner: &Inner,
        state: &mut State,
        on_disk: bool,
        local: &SyncData,
    ) -> Result<Files, SyncError> {
        let load = |ext| -> Result<Option<LocalDocument>, SyncError> {
            let path = self.path(inner, ext);
            let name = format!("{}.{ext}", self.name());
            let Some(bytes) = inner.read_local(&path, &name)? else {
                return Ok(None);
            };
            let mut stored = if matches!(self, Self::Settings)
                && bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'[')
            {
                serde_json::from_slice(&bytes)
                    .map(|(doc, deferred)| LocalDocument { doc, deferred })
            } else {
                serde_json::from_slice(&bytes).map(|doc| LocalDocument {
                    doc,
                    ..Default::default()
                })
            }
            .map_err(|e| SyncError::Invalid(format!("the sync state: {e}")))?;
            self.retain_records(&mut stored.doc);
            Ok(Some(stored))
        };
        let base = if on_disk { load("doc")? } else { None };
        let first = base.is_none();
        *self.base_mut(state) = base.unwrap_or_default();
        let staged = if on_disk && self.available(local) {
            load("staged")?
        } else {
            None
        };
        Ok(Files { first, staged })
    }

    fn retain_records(self, doc: &mut Doc) {
        // Settings scopes are permanent. A removal must name the individual field.
        doc.records.retain(|key, record| {
            self.record(key) && (matches!(self, Self::Projects) || record.alive())
        });
    }

    pub(super) fn adopt(
        self,
        inner: &Inner,
        accepted: Option<&LocalDocument>,
        state: &mut State,
    ) -> Result<(), SyncError> {
        if let Some(saved) = accepted
            && (saved != self.base(state) || !self.path(inner, "doc").is_file())
        {
            saved.save(
                inner,
                &self.path(inner, "doc"),
                &format!("{}.doc", self.name()),
            )?;
            self.base_mut(state).clone_from(saved);
        }
        Ok(())
    }
}

pub(super) struct MergePass<'a> {
    pub(super) inner: &'a Inner,
    pub(super) state: &'a mut State,
    pub(super) read: &'a mut Read,
    pub(super) local: &'a mut SyncData,
    pub(super) now: u64,
}

impl MergePass<'_> {
    pub(super) fn prepare(
        &mut self,
        kind: Kind,
        files: &Files,
        encoded: &[u8],
    ) -> Result<Prepared, SyncError> {
        let ext = match kind {
            Kind::Projects => &mut self.read.projects,
            Kind::Settings => &mut self.read.settings,
        };
        let mut metadata = Metadata {
            enabled: kind.available(self.local),
            newer: std::mem::take(&mut ext.newer),
            retry: BTreeSet::new(),
        };
        let mut result = Prepared::default();
        if kind.available(self.local) {
            let old = kind.metadata(self.state);
            result.edited = !old.enabled && !kind.base(self.state).doc.records.is_empty();
            metadata.retry.extend(
                old.retry
                    .iter()
                    .filter(|d| self.read.seen.contains_key(*d) && !self.read.from.contains(*d))
                    .cloned(),
            );
            let merged = match kind {
                Kind::Projects => projects::merge(
                    self.state,
                    &ext.doc,
                    encoded,
                    files.staged.as_ref().map(|s| &s.doc),
                    files.first,
                    &mut self.local.projects,
                    self.now,
                ),
                Kind::Settings => settings::merge(
                    self.state,
                    &ext.doc,
                    files.staged.as_ref(),
                    files.first,
                    self.local.settings.as_mut().expect("available settings"),
                    self.now,
                )
                .map(|(merged, resolved)| {
                    result.resolved = resolved;
                    merged
                }),
            };
            match merged {
                Ok(merged) => {
                    let staged = kind.path(self.inner, "staged");
                    if merged.saved != *kind.base(self.state) || staged.is_file() {
                        merged.saved.save(
                            self.inner,
                            &staged,
                            &format!("{}.staged", kind.name()),
                        )?;
                    }
                    self.state.clock = merged.clock;
                    result.held = merged.held;
                    result.saved = Some(merged.saved);
                    result.edited |= merged.edited;
                    result.clashes = merged.clashes;
                    result.notices = merged.notices;
                }
                Err(reason) => {
                    result
                        .notices
                        .push(format!("{} could not be synced: {reason}", kind.name()));
                    metadata.retry.append(&mut ext.sources);
                }
            }
        }
        result.metadata = metadata;
        Ok(result)
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Metadata {
    pub(super) enabled: bool,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) newer: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub(super) retry: BTreeSet<String>,
}

pub(super) struct Files {
    pub(super) first: bool,
    staged: Option<LocalDocument>,
}

#[derive(Default)]
pub(super) struct Prepared {
    pub(super) held: Vec<super::choices::Choice>,
    pub(super) resolved: Vec<String>,
    pub(super) saved: Option<LocalDocument>,
    pub(super) edited: bool,
    pub(super) clashes: Vec<Clash>,
    pub(super) notices: Vec<String>,
    pub(super) metadata: Metadata,
}

pub(super) struct MergedDocument {
    pub(super) held: Vec<super::choices::Choice>,
    pub(super) saved: LocalDocument,
    pub(super) clashes: Vec<Clash>,
    pub(super) edited: bool,
    pub(super) clock: Clock,
    pub(super) notices: Vec<String>,
}

#[derive(Serialize)]
pub(super) struct DocumentsOut<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    projects: Option<Document<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    settings: Option<Document<'a>>,
}

#[derive(Serialize)]
struct Document<'a> {
    version: u32,
    doc: &'a Doc,
}

impl<'a> DocumentsOut<'a> {
    pub(super) fn of(state: &'a State) -> Option<Self> {
        let part = |kind: Kind| {
            let doc = &kind.base(state).doc;
            let enabled = match kind {
                Kind::Projects => state.preferences.records.projects,
                Kind::Settings => state.preferences.settings,
            };
            (enabled && !doc.records.is_empty()).then_some(Document {
                version: kind.version(),
                doc,
            })
        };
        let projects = part(Kind::Projects);
        let settings = part(Kind::Settings);
        (projects.is_some() || settings.is_some()).then_some(Self { projects, settings })
    }
}

#[derive(Default, Deserialize)]
pub(super) struct DocumentsIn {
    projects: Option<Box<RawValue>>,
    settings: Option<Box<RawValue>>,
}

#[derive(Default)]
pub(super) struct Incoming {
    pub(super) doc: Doc,
    pub(super) newer: BTreeSet<String>,
    pub(super) sources: BTreeSet<String>,
}

impl Read {
    pub(super) fn merge_documents(&mut self, device: &str, documents: DocumentsIn) {
        #[derive(Deserialize)]
        struct Header {
            version: u32,
        }
        #[derive(Deserialize)]
        struct Part {
            doc: Doc,
        }

        for (kind, raw, incoming) in [
            (Kind::Projects, documents.projects, &mut self.projects),
            (Kind::Settings, documents.settings, &mut self.settings),
        ] {
            let Some(raw) = raw else { continue };
            let name = kind.name();
            if raw.get().len() > kind.limit() {
                self.notices.push(format!(
                    "device {} sent {name} over the {} MiB limit",
                    short(device),
                    kind.limit() >> 20
                ));
                continue;
            }
            let version = serde_json::from_str::<Header>(raw.get())
                .ok()
                .map(|h| h.version);
            if version.is_some_and(|v| v > kind.version()) {
                if incoming.newer.insert(device.to_owned()) {
                    let singular = name.trim_end_matches('s');
                    self.notices.push(format!("device {} uses a newer {singular} format; update Tauminus to sync its {name}", short(device)));
                }
                continue;
            }
            if version.is_some_and(|v| v > 0)
                && let Ok(mut part) = serde_json::from_str::<Part>(raw.get())
            {
                kind.retain_records(&mut part.doc);
                if matches!(kind, Kind::Settings) && settings::filter_incoming(&mut part.doc) {
                    self.notices.push(format!(
                        "ignored invalid settings entries from device {}",
                        short(device)
                    ));
                }
                incoming.doc.merge(&part.doc);
                incoming.sources.insert(device.to_owned());
            } else {
                self.notices.push(format!(
                    "device {} sent an unreadable {name} document",
                    short(device)
                ));
            }
        }
    }
}
