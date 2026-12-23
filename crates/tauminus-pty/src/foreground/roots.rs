// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The probe roots a native adapter mints (ADR 0051): each stands for one
//! shell, bound to its start time so a reused process id never reads as
//! the shell. Shared by the Windows walk and the Linux group reader.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use tauminus_app::ports::ProbeRoot;

/// The shell a root stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shell {
    pub pid: u32,
    /// Its creation (Windows) or start (Linux) time.
    pub created: u64,
}

/// The roots an adapter minted, by number.
#[derive(Debug, Default)]
pub(crate) struct Roots {
    next: AtomicU64,
    shells: Mutex<HashMap<u64, Shell>>,
}

impl Roots {
    pub(crate) fn get(&self, root: ProbeRoot) -> Option<Shell> {
        self.shells
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&root.get())
            .copied()
    }

    /// Mints a root for `shell`, held by the returned lease.
    pub(crate) fn mint(self: &Arc<Self>, shell: Shell) -> RootLease {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        self.shells
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(id, shell);
        RootLease {
            id,
            roots: Arc::downgrade(self),
        }
    }
}

/// A root a session holds. Dropping it, when the session ends, forgets it:
/// later reads of it are [`Unavailable::RootUnknown`].
///
/// [`Unavailable::RootUnknown`]: tauminus_app::ports::Unavailable::RootUnknown
#[derive(Debug)]
pub(crate) struct RootLease {
    id: u64,
    roots: Weak<Roots>,
}

impl RootLease {
    pub(crate) fn root(&self) -> ProbeRoot {
        ProbeRoot::new(self.id)
    }
}

impl Drop for RootLease {
    fn drop(&mut self) {
        if let Some(roots) = self.roots.upgrade() {
            roots
                .shells
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&self.id);
        }
    }
}
