// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Serialize own-CLI admission across canonical checkouts. The existing
//! provider ledgers remain the durable record, including launches saved by
//! earlier versions. There is no second record to reconcile after a crash.

use super::{azure, machines, managed::Managed};
use crate::ipc::CommandError;
use std::path::{Path, PathBuf};

pub(super) struct Directories {
    pub(super) cli: PathBuf,
    pub(super) azure: PathBuf,
    pub(super) managed: Managed,
}

pub(super) struct Books {
    pub(super) folder: PathBuf,
    pub(super) cli: machines::state::Book,
    pub(super) azure: azure::Book,
}

impl Directories {
    pub(super) fn new(config: &Path) -> Self {
        Self {
            cli: config.join("worktree-machines"),
            azure: config.join("azure-worktree-machines"),
            managed: Managed::configured(config.join("managed-worktree-machines")),
        }
    }

    /// All create paths take both process-wide file locks in this order,
    /// after consent and checkout revalidation, before any paid dispatch.
    pub(super) fn lock(&self, folder: &Path) -> Result<Books, CommandError> {
        Ok(Books {
            folder: folder.into(),
            cli: machines::state::Book::open(&self.cli)?,
            azure: azure::Book::open(&self.azure)?,
        })
    }
}

#[cfg(all(test, unix))]
mod tests;
