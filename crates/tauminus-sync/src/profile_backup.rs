// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Password-protected personal settings and vault recovery archive.
//! All lengths are big-endian. Version 1 fixes the password-wrapping costs.
//! Only the magic, wrapped random key and sealed payload leave the device.

use crate::seal::{Kdf, SyncKey};
use zeroize::Zeroizing;

const MAGIC: &[u8] = b"Tauminus backup\0\x01";
const PURPOSE: &str = "personal settings and vault backup v1";
const KEY_FILE_BYTES: usize = 4 + 4 + 4 + 16 + 24 + 32 + 16;
const MAX_SETTINGS: usize = tauminus_domain::settings::MAX_FILE_BYTES;
const MAX_DEVICE: usize = 1024 * 1024;
const MAX_VAULT: usize = 16 * 1024 * 1024;
/// Maximum length checked on the opened regular file before decryption.
pub const MAX_ARCHIVE: usize =
    MAGIC.len() + KEY_FILE_BYTES + 4 + 24 + 16 + 3 * 4 + MAX_SETTINGS + MAX_DEVICE + MAX_VAULT;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("The backup passphrase must contain at least 12 characters and at most 1024 bytes.")]
    Password,
    #[error("The backup is damaged or its passphrase is incorrect.")]
    Invalid,
    #[error("Could not protect the backup.")]
    Encrypt,
}

pub struct Parts<'a> {
    pub settings: &'a [u8],
    pub device: &'a [u8],
    /// Empty only for a profile which has never created a personal vault.
    pub vault: &'a [u8],
}

impl std::fmt::Debug for Parts<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parts").finish_non_exhaustive()
    }
}

impl Parts<'_> {
    pub fn seal(&self, passphrase: &str) -> Result<Vec<u8>, BackupError> {
        if passphrase.chars().count() < 12 || passphrase.len() > 1024 {
            return Err(BackupError::Password);
        }
        let mut plain = Zeroizing::new(Vec::new());
        for (part, max) in [
            (self.settings, MAX_SETTINGS),
            (self.device, MAX_DEVICE),
            (self.vault, MAX_VAULT),
        ] {
            if part.len() > max {
                return Err(BackupError::Invalid);
            }
            plain.extend_from_slice(
                &u32::try_from(part.len())
                    .map_err(|_| BackupError::Invalid)?
                    .to_be_bytes(),
            );
            plain.extend_from_slice(part);
        }
        let key = SyncKey::random().map_err(|_| BackupError::Encrypt)?;
        let wrapped = key
            .wrap(passphrase, Kdf::DEFAULT)
            .map_err(|_| BackupError::Encrypt)?;
        let sealed = key
            .seal_local(PURPOSE, &plain)
            .map_err(|_| BackupError::Encrypt)?;
        Ok([MAGIC, &wrapped, &sealed].concat())
    }
}

/// Owned, zeroized plaintext. The caller borrows each bounded section.
pub struct OpenBackup(Zeroizing<Vec<u8>>);

impl std::fmt::Debug for OpenBackup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenBackup").finish_non_exhaustive()
    }
}

impl OpenBackup {
    pub fn open(file: &[u8], passphrase: &str) -> Result<Self, BackupError> {
        if file.len() > MAX_ARCHIVE || passphrase.len() > 1024 {
            return Err(BackupError::Invalid);
        }
        let (wrapped, sealed) = file
            .strip_prefix(MAGIC)
            .and_then(|body| body.split_at_checked(KEY_FILE_BYTES))
            .ok_or(BackupError::Invalid)?;
        if wrapped[4..8] != Kdf::DEFAULT.memory_kib.to_be_bytes()
            || wrapped[8..12] != Kdf::DEFAULT.iterations.to_be_bytes()
        {
            return Err(BackupError::Invalid);
        }
        let key = SyncKey::unwrap(wrapped, passphrase).map_err(|_| BackupError::Invalid)?;
        let plain = key
            .open_local(PURPOSE, sealed)
            .map_err(|_| BackupError::Invalid)?;
        let backup = Self(plain);
        backup.parts()?;
        Ok(backup)
    }

    pub fn parts(&self) -> Result<Parts<'_>, BackupError> {
        fn take<'a>(rest: &mut &'a [u8], max: usize) -> Result<&'a [u8], BackupError> {
            let (header, data) = rest.split_at_checked(4).ok_or(BackupError::Invalid)?;
            let len =
                u32::from_be_bytes(header.try_into().map_err(|_| BackupError::Invalid)?) as usize;
            let (part, tail) = data
                .split_at_checked(len)
                .filter(|_| len <= max)
                .ok_or(BackupError::Invalid)?;
            *rest = tail;
            Ok(part)
        }
        let mut rest = self.0.as_slice();
        let parts = Parts {
            settings: take(&mut rest, MAX_SETTINGS)?,
            device: take(&mut rest, MAX_DEVICE)?,
            vault: take(&mut rest, MAX_VAULT)?,
        };
        if !rest.is_empty() {
            return Err(BackupError::Invalid);
        }
        Ok(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn protected_sections_require_an_intact_archive_and_its_passphrase() {
        let pass = "synthetic recovery password";
        let parts = Parts {
            settings: b"synthetic-setting",
            device: b"synthetic-device",
            vault: b"synthetic-vault",
        };
        let mut bytes = parts.seal(pass).unwrap();
        for marker in [parts.settings, parts.device, parts.vault, pass.as_bytes()] {
            assert!(!bytes.windows(marker.len()).any(|window| window == marker));
        }
        assert!(OpenBackup::open(&bytes, "different password").is_err());
        let opened = OpenBackup::open(&bytes, pass).unwrap();
        let restored = opened.parts().unwrap();
        assert_eq!(
            (restored.settings, restored.device, restored.vault),
            (parts.settings, parts.device, parts.vault)
        );
        *bytes.last_mut().unwrap() ^= 1;
        assert!(OpenBackup::open(&bytes, pass).is_err());
        assert!(OpenBackup::open(&bytes[..20], pass).is_err());
    }
}
