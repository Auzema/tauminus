// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Serialize own-CLI admission across canonical checkouts. The existing
//! provider ledgers remain the durable record, including launches saved by
//! earlier versions. There is no second record to reconcile after a crash.

use super::{azure, machines};
use crate::ipc::CommandError;
use std::path::{Path, PathBuf};

pub(super) struct Directories {
    pub(super) ec2: PathBuf,
    pub(super) azure: PathBuf,
}

pub(super) struct Books {
    pub(super) ec2: machines::state::Book,
    pub(super) azure: azure::Book,
}

impl Directories {
    pub(super) fn new(config: &Path) -> Self {
        Self {
            ec2: config.join("worktree-machines"),
            azure: config.join("azure-worktree-machines"),
        }
    }

    /// All create paths take both process-wide file locks in this order,
    /// after consent and checkout revalidation, before any paid dispatch.
    pub(super) fn lock(&self) -> Result<Books, CommandError> {
        Ok(Books {
            ec2: machines::state::Book::open(&self.ec2)?,
            azure: azure::Book::open(&self.azure)?,
        })
    }
}

#[cfg(all(test, unix))]
mod tests;
