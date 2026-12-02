// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An in-memory [`SettingsStore`] with the adapter's conflict rule, for
//! tests of the book and of the IPC layer.

use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tauminus_domain::settings::SettingsDoc;

use super::SettingsStore;
use crate::ports::{BoxFuture, StoreError};

#[derive(Debug, Default)]
struct Held {
    file: SettingsDoc,
    /// What this store last loaded or saved.
    seen: SettingsDoc,
    saves: usize,
    /// Test hooks.
    save_delay: Duration,
    forget_on_load: bool,
}

/// Holds one document. [`MemorySettingsStore::change_elsewhere`] plays
/// another window writing the file.
#[derive(Debug, Default)]
pub struct MemorySettingsStore(Mutex<Held>);

impl MemorySettingsStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn held(&self) -> std::sync::MutexGuard<'_, Held> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Replaces the file's contents without telling this store.
    pub fn change_elsewhere(&self, doc: SettingsDoc) {
        self.held().file = doc;
    }

    /// The file's contents now.
    #[must_use]
    pub fn contents(&self) -> SettingsDoc {
        self.held().file.clone()
    }

    /// Makes every load and save take `delay` before it applies, to test that
    /// reads do not wait for a write and that a store that hangs times out.
    pub fn set_save_delay(&self, delay: Duration) {
        self.held().save_delay = delay;
    }

    /// Makes `load` answer with an empty App record, as a disk that lost
    /// what was just written would.
    pub fn forget_on_load(&self, forget: bool) {
        self.held().forget_on_load = forget;
    }

    /// Successful saves so far.
    #[must_use]
    pub fn saves(&self) -> usize {
        self.held().saves
    }
}

impl SettingsStore for MemorySettingsStore {
    fn load(&self) -> BoxFuture<'_, Result<SettingsDoc, StoreError>> {
        Box::pin(async move {
            let delay = self.held().save_delay;
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let mut h = self.held();
            h.seen = h.file.clone();
            let mut doc = h.file.clone();
            if h.forget_on_load {
                doc.app.clear();
            }
            Ok(doc)
        })
    }

    fn save<'a>(&'a self, doc: &'a SettingsDoc) -> BoxFuture<'a, Result<(), StoreError>> {
        let delay = self.held().save_delay;
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let mut h = self.held();
            if h.file == h.seen {
                h.file = doc.clone();
                h.seen = doc.clone();
                h.saves += 1;
                Ok(())
            } else {
                Err(StoreError::Conflict)
            }
        })
    }
}
