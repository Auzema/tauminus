// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Review choices live only in the sealed local header. A choice names a
//! specific cell and stamp so a later edit can never receive an old approval.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tauminus_app::ports::SyncChoice;
use tauminus_domain::settings::{Registry, SyncPolicy};

use super::{Clash, Clock, Doc, Kind, State, settings, short, shown};
use crate::doc::Cell;
use crate::stamp::Stamp;

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Choice {
    pub(super) record: String,
    pub(super) field: String,
    pub(super) at: Stamp,
    pub(super) local: Value,
    pub(super) remote: Value,
    pub(super) device: String,
    pub(super) held: bool,
    pub(super) use_remote: Option<bool>,
    /// An interrupted adoption still needs this older choice to replay a
    /// decision or recognize the prior effective value.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) recovery_only: bool,
}

impl Choice {
    pub(super) fn id(&self) -> String {
        use std::fmt::Write as _;

        use sha2::{Digest as _, Sha256};
        let bytes = serde_json::to_vec(&(
            &self.record,
            &self.field,
            &self.at,
            &self.local,
            &self.remote,
            &self.device,
        ))
        .expect("JSON values and strings serialize");
        Sha256::digest(bytes)
            .iter()
            .fold(String::with_capacity(64), |mut id, byte| {
                let _ = write!(id, "{byte:02x}");
                id
            })
    }

    pub(super) fn view(&self) -> SyncChoice {
        SyncChoice {
            id: self.id(),
            record: self.record.clone(),
            field: self.field.clone(),
            local: shown(&self.local),
            remote: shown(&self.remote),
            device: short(&self.device).to_owned(),
            held: self.held,
        }
    }

    pub(super) fn current(&self, doc: &Doc) -> bool {
        doc.records
            .get(&self.record)
            .and_then(|r| r.fields.get(&self.field))
            .is_some_and(|cell| self.matches(cell))
    }

    fn matches(&self, cell: &Cell) -> bool {
        cell.at == self.at && (!self.held || cell.value == self.remote)
    }

    /// Returns the exact value selected locally if its reviewed cell still matches.
    pub(super) fn apply(&self, doc: &mut Doc, clock: &mut Clock, now: u64) -> Option<&Value> {
        let remote = self.use_remote?;
        let cell = doc
            .records
            .get_mut(&self.record)?
            .fields
            .get_mut(&self.field)?;
        if !self.matches(cell) {
            return None;
        }
        let selected = if remote { &self.remote } else { &self.local };
        cell.value.clone_from(selected);
        cell.at = clock.tick(now);
        Some(selected)
    }

    pub(super) fn from_clash(state: &State, doc: &Doc, clash: &Clash) -> Option<Self> {
        if !allows_clash(&clash.record, &clash.field) {
            return None;
        }
        let cell = doc.records.get(&clash.record)?.fields.get(&clash.field)?;
        if cell.value != clash.kept || clash.winner.as_ref() != Some(&cell.at) {
            return None;
        }
        let (local, remote, device) =
            if clash.loser == state.device || state.publisher_history.contains_key(&clash.loser) {
                (&clash.lost, &clash.kept, &cell.at.device)
            } else if cell.at.device == state.device
                || state.publisher_history.contains_key(&cell.at.device)
            {
                (&clash.kept, &clash.lost, &clash.loser)
            } else {
                return None;
            };
        Some(Self {
            record: clash.record.clone(),
            field: clash.field.clone(),
            at: cell.at.clone(),
            local: local.clone(),
            remote: remote.clone(),
            device: device.clone(),
            held: false,
            use_remote: None,
            recovery_only: false,
        })
    }
}

/// Held settings get their choice from the effective value on this device.
pub(super) fn allows_clash(record: &str, field: &str) -> bool {
    static REGISTRY: std::sync::LazyLock<Registry> = std::sync::LazyLock::new(Registry::builtin);
    !record.starts_with("identity:")
        && record != super::HOST_ORDER_RECORD
        && (!Kind::Settings.record(record)
            || settings::policy(&REGISTRY, field) == SyncPolicy::Shared)
}

pub(super) fn apply(choices: &[Choice], doc: &mut Doc, clock: &mut Clock, now: u64) -> bool {
    let mut edited = false;
    for choice in choices {
        edited |= choice.apply(doc, clock, now).is_some();
    }
    edited
}
