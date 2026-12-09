// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An optional system-owned ceiling for the Linux vault idle timer.

use nix::fcntl::OFlag;
use std::fs::OpenOptions;
use std::io::{self, ErrorKind, Read as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;
use std::time::Duration;
use tauminus_app::vault::{MAX_IDLE, MIN_IDLE};

const FILE: &str = "/etc/tauminus-vault-idle-max-minutes";

pub(crate) fn system_limit() -> Option<Duration> {
    limit_at(Path::new(FILE), 0)
}

fn limit_at(path: &Path, owner: u32) -> Option<Duration> {
    match read_limit(path, owner) {
        Ok(limit) => limit,
        Err(error) => {
            tracing::warn!(%error, "could not read the vault idle policy; applying the one-minute limit");
            Some(MIN_IDLE)
        }
    }
}

fn read_limit(path: &Path, owner: u32) -> io::Result<Option<Duration>> {
    // Inspect the opened file. Refuse symlinks and avoid blocking on a FIFO.
    let file = match OpenOptions::new()
        .read(true)
        .custom_flags((OFlag::O_NOFOLLOW | OFlag::O_NONBLOCK).bits())
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.uid() != owner || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "unsafe policy file ownership or mode",
        ));
    }
    let mut text = String::new();
    file.take(17).read_to_string(&mut text)?;
    let value = text.trim();
    let minutes = value
        .parse::<u64>()
        .ok()
        .filter(|minutes| {
            text.len() <= 16
                && value.bytes().all(|b| b.is_ascii_digit())
                && (MIN_IDLE.as_secs() / 60..=MAX_IDLE.as_secs() / 60).contains(minutes)
        })
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::InvalidData,
                "expected whole minutes from 1 through 1440",
            )
        })?;
    Ok(Some(Duration::from_mins(minutes)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    #[test]
    fn only_absence_leaves_the_timeout_unmanaged() {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("idle-limit");
        let owner = temp.path().metadata().unwrap().uid();
        assert_eq!(limit_at(&file, owner), None);
        fs::write(&file, "30\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(limit_at(&file, owner), Some(Duration::from_mins(30)));
        assert_eq!(limit_at(&file, owner.wrapping_add(1)), Some(MIN_IDLE));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o664)).unwrap();
        assert_eq!(limit_at(&file, owner), Some(MIN_IDLE));
        fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
        for invalid in ["", "0", "+30", "1441", "30 seconds", "                2"] {
            fs::write(&file, invalid).unwrap();
            assert_eq!(limit_at(&file, owner), Some(MIN_IDLE));
        }
        fs::remove_file(&file).unwrap();
        symlink("missing", &file).unwrap();
        assert_eq!(limit_at(&file, owner), Some(MIN_IDLE));
        assert_eq!(limit_at(temp.path(), owner), Some(MIN_IDLE));
    }
}
