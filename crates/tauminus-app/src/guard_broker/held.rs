// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The table of calls the broker holds for the user, as the desktop knows
//! them (ADR 0045, "Held calls"). Pure: no clock, no channel.
//!
//! An entry is one call the desktop showed or may show. It binds to the broker's
//! request `id` and the policy `revision` it was held under. It leaves the
//! table on the first of: an answer written, a broker `cancelled`, a policy
//! write, an `unregister` of its agent, its deadline and the end of the link.
//! A reply finds an entry only while it is in the table, so a reply never
//! applies to a call that ended, to a policy that changed, or to a link that
//! was replaced.

use std::collections::BTreeMap;

use super::wire::Key;

/// Calls held at once: the broker's own limit (ADR 0045, "Limits").
pub const MAX_HELD: usize = 16;

/// What the table keeps of one held call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub request: Key,
    pub revision: u64,
    pub agent: Key,
    /// When the entry is dropped if nothing answered it, in the caller's
    /// clock (milliseconds).
    pub deadline: u64,
}

/// Why a call could not enter the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// [`MAX_HELD`] calls are held already.
    Full,
    /// The id is at or below one the table took before: the broker counts up
    /// and never repeats an id.
    NotNew,
}

/// What a lookup for an answer found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    /// The call is held under this revision.
    Held(Entry),
    /// No such call: it ended, was never held here or belongs to another link.
    Unknown,
}

/// At most [`MAX_HELD`] entries by the broker's request id, O(log 16) each.
#[derive(Debug, Clone, Default)]
pub struct HeldTable {
    entries: BTreeMap<u64, Entry>,
    /// The highest id taken, so an id is never taken twice.
    last: u64,
}

impl HeldTable {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes a call.
    ///
    /// # Errors
    /// [`Refused`], leaving the table as it was. The id counts as seen only
    /// when taken.
    pub fn insert(&mut self, id: u64, entry: Entry) -> Result<(), Refused> {
        if id <= self.last {
            return Err(Refused::NotNew);
        }
        if self.entries.len() >= MAX_HELD {
            return Err(Refused::Full);
        }
        self.last = id;
        self.entries.insert(id, entry);
        Ok(())
    }

    /// Notes that the broker used `id` for a call this side did not keep, so
    /// no later call may reuse it.
    ///
    /// # Errors
    /// [`Refused::NotNew`] for an id that was used.
    pub fn skip(&mut self, id: u64) -> Result<(), Refused> {
        if id <= self.last {
            return Err(Refused::NotNew);
        }
        self.last = id;
        Ok(())
    }

    #[must_use]
    pub fn get(&self, id: u64) -> Found {
        self.entries
            .get(&id)
            .map_or(Found::Unknown, |entry| Found::Held(entry.clone()))
    }

    /// Removes the entry, whether it was there.
    pub fn remove(&mut self, id: u64) -> Option<Entry> {
        self.entries.remove(&id)
    }

    /// Removes every entry, oldest id first.
    pub fn drain(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.entries).into_keys().collect()
    }

    /// Removes the entries of `agent`.
    pub fn remove_agent(&mut self, agent: &Key) -> Vec<u64> {
        let ids: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, entry)| &entry.agent == agent)
            .map(|(id, _)| *id)
            .collect();
        for id in &ids {
            self.entries.remove(id);
        }
        ids
    }

    /// Removes the entries whose deadline is at or before `now`.
    pub fn expire(&mut self, now: u64) -> Vec<u64> {
        let ids: Vec<u64> = self
            .entries
            .iter()
            .filter(|(_, entry)| entry.deadline <= now)
            .map(|(id, _)| *id)
            .collect();
        for id in &ids {
            self.entries.remove(id);
        }
        ids
    }

    /// The earliest deadline, `None` for an empty table.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        self.entries.values().map(|entry| entry.deadline).min()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}
