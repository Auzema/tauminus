// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Linux process birth ticks survive a wall-clock step, while the wall time
//! computed from them changes. Retain the timestamp decision for an unchanged
//! record. The actual socket owner and process birth are still checked per RPC.

use std::collections::VecDeque;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt as _;
use std::sync::Mutex;
use tokio::fs::File;

#[derive(PartialEq, Eq)]
struct FileVersion {
    device: u64,
    inode: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl From<&Metadata> for FileVersion {
    fn from(metadata: &Metadata) -> Self {
        Self {
            device: metadata.dev(),
            inode: metadata.ino(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Registration {
    pid: u32,
    birth: u128,
    file: FileVersion,
    contents_hash: [u8; 32],
}

pub(super) async fn check(
    pid: u32,
    birth: u128,
    contents: &str,
    file: File,
    before: &Metadata,
    current_by_clock: bool,
) -> Option<bool> {
    // Pin each recorded inode so its number cannot be recycled. Limit the
    // descriptors retained by this process, favoring recently used records.
    const LIMIT: usize = 32;
    static RECENT: Mutex<VecDeque<(Registration, File)>> = Mutex::new(VecDeque::new());
    let version = FileVersion::from(before);
    if FileVersion::from(&file.metadata().await.ok()?) != version {
        return None;
    }
    let digest = ring::digest::digest(&ring::digest::SHA256, contents.as_bytes());
    let identity = Registration {
        pid,
        birth,
        file: version,
        contents_hash: digest.as_ref().try_into().ok()?,
    };
    let mut recent = RECENT.lock().ok()?;
    if let Some(index) = recent.iter().position(|(known, _)| known == &identity) {
        let known = recent.remove(index)?;
        recent.push_back(known);
        return Some(true);
    }
    if current_by_clock {
        if recent.len() == LIMIT {
            recent.pop_front();
        }
        recent.push_back((identity, file));
    }
    Some(current_by_clock)
}
