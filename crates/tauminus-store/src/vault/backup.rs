// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
//! Portable password-authenticated snapshot. The webview never receives vault bytes.
use super::{
    File, Sealed, SecretKey, SlotKind, VaultError, decode, decode_exact, encode, fill, hex,
    open_password, parse_file, seal, unseal,
};
use crate::{MAX_FILE, lock_writers, read_with_limit, settings, sync_directory, write_atomic};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use tauminus_domain::settings::{MAX_FILE_BYTES, Registry, SettingsDoc};
use zeroize::Zeroizing;

const FORMAT: &str = "tauminus-protected-backup-1";
const MAX_BACKUP: u64 = 32 * 1024 * 1024;
pub(crate) type Device = BTreeMap<String, String>;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Preferences {
    shared: String,
    device: Device,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Backup {
    format: String,
    vault: String,
    preferences: Sealed,
}

// A restore must survive a restart without persisting either master password
// or the vault data key. Seal the whole journal with an independent key in a
// separate private profile file. Remove both after publication or cancellation.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Pending {
    vault: String,
    preferences: Preferences,
    old_vault: Option<[u8; 32]>,
    old_shared: Option<[u8; 32]>,
    old_device: [u8; 32],
}

pub(crate) fn error(e: impl std::fmt::Display) -> VaultError {
    VaultError::Corrupt(e.to_string())
}

const PENDING: &str = "vault-restore.pending";
const APPLYING: &str = "vault-restore.applying";
const LOCAL_KEY: &str = "vault-restore.key";
const LOCAL_AAD: &[u8] = b"tauminus-local-restore-1";

pub(crate) fn restore_requested(dir: &Path) -> std::io::Result<bool> {
    Ok(dir.join(PENDING).try_exists()? || dir.join(APPLYING).try_exists()?)
}

/// An intervening edit cancels an unstarted restore, allowing the user to
/// keep working or request it again after reviewing their current profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreOutcome {
    None,
    Applied,
    Cancelled,
}

pub(crate) fn device_values(rows: Vec<(String, String)>) -> Device {
    let registry = Registry::builtin();
    rows.into_iter()
        .filter(|(id, _)| registry.get(id).is_some_and(|def| def.device))
        .collect()
}

fn digest_device(values: &Device) -> [u8; 32] {
    let mut hash = Sha256::new();
    for (id, value) in values {
        for field in [id, value] {
            hash.update((field.len() as u64).to_be_bytes());
            hash.update(field.as_bytes());
        }
    }
    hash.finalize().into()
}

fn digest(value: &[u8]) -> [u8; 32] {
    Sha256::digest(value).into()
}

fn aad(vault: &str) -> Vec<u8> {
    [FORMAT.as_bytes(), &digest(vault.as_bytes())].concat()
}

fn shared(dir: &Path) -> Result<Option<Vec<u8>>, VaultError> {
    let bytes = read_with_limit(&dir.join("settings.json"), true, MAX_FILE_BYTES as u64)?;
    if let Some(data) = &bytes {
        settings::from_json(data).map_err(error)?;
    }
    Ok(bytes)
}

fn password_open(vault: &[u8], password: &[u8]) -> Result<super::OpenVault, VaultError> {
    open_password(parse_file(vault)?, crate::fingerprint(vault), password)
}

fn portable(file: &mut File) -> Result<String, VaultError> {
    file.slots.retain(|slot| slot.kind == SlotKind::Password);
    serde_json::to_string(file).map_err(error)
}

/// All vault records and shared, host-scoped and device settings. Authenticate the
/// exact snapshot, including any opaque settings, with the vault's existing key.
pub fn export(
    dir: &Path,
    password: &[u8],
    device: Vec<(String, String)>,
) -> Result<Vec<u8>, VaultError> {
    let path = dir.join("vault.json");
    let _guard = lock_writers(&path, "vault")?;
    let bytes = read_with_limit(&path, true, MAX_FILE)?.ok_or(VaultError::Missing)?;
    let opened = password_open(&bytes, password)?;
    let vault = portable(&mut parse_file(&bytes)?)?;
    let shared = match shared(dir)? {
        Some(bytes) => String::from_utf8(bytes).map_err(error)?,
        None => String::from_utf8(settings::to_json(&SettingsDoc::default()).map_err(error)?)
            .map_err(error)?,
    };
    let prefs = Preferences {
        shared,
        device: device_values(device),
    };
    validate(&prefs)?;
    let plain = Zeroizing::new(serde_json::to_vec(&prefs).map_err(error)?);
    let mut nonce = [0; super::NONCE_LEN];
    fill(&mut nonce)?;
    let data = seal(&opened.data_key, &nonce, &plain, &aad(&vault))?;
    let out = serde_json::to_vec(&Backup {
        format: FORMAT.into(),
        vault,
        preferences: Sealed {
            nonce: encode(&nonce),
            data: encode(&data),
        },
    })
    .map_err(error)?;
    if out.len() as u64 > MAX_BACKUP {
        return Err(VaultError::Limit(
            "The backup exceeds the size limit.".into(),
        ));
    }
    Ok(out)
}

fn validate(preferences: &Preferences) -> Result<(), VaultError> {
    settings::from_json(preferences.shared.as_bytes()).map_err(error)?;
    let registry = Registry::builtin();
    for (id, value) in &preferences.device {
        let def = registry
            .get(id)
            .filter(|d| d.device)
            .ok_or_else(|| error("Unsupported device preference in backup."))?;
        tauminus_app::state::check_setting(id, value).map_err(error)?;
        def.kind.from_plain(def.id, value).map_err(error)?;
    }
    Ok(())
}

/// Authenticate and stage a user-confirmed restore. Cancellation and failed
/// authentication never create a pending record or change the current profile.
pub fn stage(
    dir: &Path,
    source: &Path,
    password: &[u8],
    current_password: Option<&[u8]>,
    device: Vec<(String, String)>,
) -> Result<(), VaultError> {
    let data = read_with_limit(source, true, MAX_BACKUP)?
        .ok_or_else(|| error("Backup file does not exist."))?;
    let backup: Backup =
        serde_json::from_slice(&data).map_err(|_| error("Invalid backup file."))?;
    if backup.format != FORMAT || backup.vault.len() as u64 > MAX_FILE {
        return Err(error("Unsupported backup format."));
    }
    let opened = password_open(backup.vault.as_bytes(), password).map_err(|err| match err {
        VaultError::WrongKey => VaultError::BackupPassword,
        other => other,
    })?;
    let nonce = decode_exact::<{ super::NONCE_LEN }>(&backup.preferences.nonce, "nonce")?;
    let plain = unseal(
        &opened.data_key,
        &nonce,
        &decode(&backup.preferences.data)?,
        &aad(&backup.vault),
    )
    .map_err(|()| error("Backup authentication failed."))?;
    let preferences: Preferences =
        serde_json::from_slice(&plain).map_err(|_| error("Invalid backup settings."))?;
    validate(&preferences)?;
    let vault = portable(&mut parse_file(backup.vault.as_bytes())?)?;
    let target = dir.join("vault.json");
    let _guard = lock_writers(&target, "vault")?;
    let current = read_with_limit(&target, true, MAX_FILE)?;
    if let Some(bytes) = &current {
        password_open(bytes, current_password.ok_or(VaultError::WrongKey)?)?;
    } else if current_password.is_some() {
        return Err(VaultError::Conflict);
    }
    let pending = Pending {
        vault,
        preferences,
        old_vault: current.as_deref().map(digest),
        old_shared: shared(dir)?.as_deref().map(digest),
        old_device: digest_device(&device_values(device)),
    };
    let journal = Zeroizing::new(serde_json::to_vec(&pending).map_err(error)?);
    if (journal.len() + super::NONCE_LEN + super::TAG_LEN) as u64 > MAX_BACKUP {
        return Err(VaultError::Limit(
            "Restored profile exceeds the size limit.".into(),
        ));
    }
    let mut nonce = [0; super::NONCE_LEN];
    fill(&mut nonce)?;
    let key = if let Some(key) = journal_key(dir)? {
        key
    } else {
        let key = SecretKey::random()?;
        write_atomic(&dir.join(LOCAL_KEY), key.as_bytes(), &hex(&nonce))?;
        key
    };
    let mut sealed = nonce.to_vec();
    sealed.extend(seal(&key, &nonce, &journal, LOCAL_AAD)?);
    write_atomic(&dir.join(PENDING), &sealed, &hex(&nonce))?;
    Ok(())
}

fn journal_key(dir: &Path) -> Result<Option<SecretKey>, VaultError> {
    read_with_limit(&dir.join(LOCAL_KEY), true, super::KEY_LEN as u64)?
        .map(|bytes| SecretKey::from_bytes(&Zeroizing::new(bytes)))
        .transpose()
}

fn open_journal(dir: &Path, bytes: &[u8]) -> Result<Pending, VaultError> {
    let bad = || error("The prepared restore could not be authenticated.");
    let key = journal_key(dir)?.ok_or_else(bad)?;
    let (nonce, ciphertext) = bytes
        .split_first_chunk::<{ super::NONCE_LEN }>()
        .ok_or_else(bad)?;
    let plain = unseal(&key, nonce, ciphertext, LOCAL_AAD).map_err(|()| bad())?;
    serde_json::from_slice(&plain).map_err(|_| bad())
}

fn remove_journal(dir: &Path, journal: &Path) -> Result<(), VaultError> {
    std::fs::remove_file(journal)?;
    sync_directory(dir)?;
    // Only remove the key once loss of the journal is durable.
    match std::fs::remove_file(dir.join(LOCAL_KEY)) {
        Ok(()) => sync_directory(dir)?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(())
}

/// Called with the exclusive state.db lock. A change to the profile after
/// confirmation cancels a pending restore before its first write. Renaming
/// the journal durably marks the decision to commit. A restart then replays
/// any interrupted writes before the desktop can open the profile.
pub(crate) fn finish(
    dir: &Path,
    current_device: &Device,
    room_for: usize,
    write_device: impl FnOnce(&Device) -> Result<(), VaultError>,
) -> Result<RestoreOutcome, VaultError> {
    let queued = dir.join(PENDING);
    let applying = dir.join(APPLYING);
    let vault_path = dir.join("vault.json");
    let shared_path = dir.join("settings.json");
    let _settings_guard = lock_writers(&shared_path, "settings")?;
    let _vault_guard = lock_writers(&vault_path, "vault")?;
    let active = applying.try_exists()?;
    let path = if active { &applying } else { &queued };
    let Some(bytes) = read_with_limit(path, true, MAX_BACKUP)? else {
        return Ok(RestoreOutcome::None);
    };
    let pending = match open_journal(dir, &bytes) {
        Err(VaultError::Corrupt(_)) if !active => {
            remove_journal(dir, &queued)?;
            return Ok(RestoreOutcome::Cancelled);
        }
        result => result?,
    };
    validate(&pending.preferences)?;
    let current_vault = read_with_limit(&vault_path, true, MAX_FILE)?;
    let current_shared = read_with_limit(&shared_path, true, MAX_FILE_BYTES as u64)?;
    let changes = [
        (
            &vault_path,
            current_vault.as_deref(),
            pending.vault.as_bytes(),
            pending.old_vault,
        ),
        (
            &shared_path,
            current_shared.as_deref(),
            pending.preferences.shared.as_bytes(),
            pending.old_shared,
        ),
    ];
    if !active {
        if changes
            .iter()
            .any(|(_, current, _, expected)| current.map(digest) != *expected)
            || digest_device(current_device) != pending.old_device
            || pending.preferences.device.len() > room_for
        {
            remove_journal(dir, &queued)?;
            return Ok(RestoreOutcome::Cancelled);
        }
        std::fs::rename(&queued, &applying)?;
        sync_directory(dir)?;
    }
    let mut random = [0; 16];
    fill(&mut random)?;
    if current_device != &pending.preferences.device {
        write_device(&pending.preferences.device)?;
    }
    for (path, old, next, _) in changes {
        if old != Some(next) {
            write_atomic(path, next, &hex(&random))?;
        }
    }
    remove_journal(dir, &applying)?;
    Ok(RestoreOutcome::Applied)
}
