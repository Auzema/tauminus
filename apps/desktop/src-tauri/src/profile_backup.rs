// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Restores only into a newly allocated profile. Its completion marker is
//! published after all receiving stores have validated and committed.
//! Startup refuses a recovery ID without that marker, including after a crash.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use rand::TryRng as _;
use tauminus_app::ports::HostStore as _;
use tauminus_app::settings::SettingsStore;
use tauminus_app::state::StateStore;
use tauminus_app::vault::Vault;
use tauminus_domain::settings::Registry;
use tauminus_store::interchange::{hosts_to_json, settings_from_json, settings_to_json};
use tauminus_store::state::SqliteStateStore;
use tauminus_store::vault::VaultFile;
use tauminus_store::{JsonHostStore, JsonSettingsStore};
use tauminus_sync::profile_backup::{MAX_ARCHIVE, OpenBackup, Parts};
use tauri::{AppHandle, Manager, Runtime};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use zeroize::Zeroizing;

use crate::ipc::{CommandError, ErrorCode};
use crate::settings::{Settings, StateDb};

const BASE_ID: &str = "io.github.kkloudtarus.tauminus";
const MARKER: &str = "recovery-complete-v1";
const ARG: &str = "--recovery-profile";
type Result<T> = std::result::Result<T, CommandError>;
type DeviceRows = Vec<(String, String)>;

fn invalid(message: &str) -> CommandError {
    CommandError::new(ErrorCode::InvalidArgument, message)
}

#[derive(Default)]
pub(crate) struct BackupGate {
    operation: tokio::sync::Mutex<()>,
    latest: std::sync::Mutex<Option<RecoveredProfile>>,
}

impl BackupGate {
    async fn record(
        &self,
        state: &StateDb,
        id: String,
        flush_confirmed: bool,
        unmatched_host_count: u32,
    ) -> RecoveredProfile {
        let mut receipt = RecoveredProfile {
            id,
            flush_confirmed,
            receipt_saved: true,
            unmatched_host_count,
        };
        receipt.receipt_saved = match (&state.store, serde_json::to_string(&receipt)) {
            (Ok(db), Ok(row)) => {
                db.put_setting(RECENT.into(), row).await.is_ok() && db.make_durable().await.is_ok()
            }
            _ => false,
        };
        *self
            .latest
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(receipt.clone());
        receipt
    }
}

fn identifier(id: &str) -> Result<String> {
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(invalid("Invalid recovery profile ID."));
    }
    Ok(format!("{BASE_ID}.recovery-{id}"))
}

pub(crate) fn requested_profile() -> anyhow::Result<Option<String>> {
    requested_profile_from(std::env::args_os().skip(1))
}

pub(crate) fn requested_profile_from(
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> anyhow::Result<Option<String>> {
    while let Some(arg) = args.next() {
        if arg == ARG {
            let id = args
                .next()
                .and_then(|id| id.into_string().ok())
                .ok_or_else(|| anyhow::anyhow!("Missing recovery profile ID."))?;
            identifier(&id).map_err(|err| anyhow::anyhow!(err.message))?;
            return Ok(Some(id));
        }
    }
    Ok(None)
}

pub(crate) fn configure_recovery<R: Runtime>(
    context: &mut tauri::Context<R>,
    id: &str,
) -> anyhow::Result<()> {
    let name = identifier(id).map_err(|error| anyhow::anyhow!(error.message))?;
    let webview_profile = u128::from_str_radix(id, 16)?.to_be_bytes();
    let config = context.config_mut();
    config.identifier = name;
    // Old webview migration keys must never be read from the original profile.
    for window in &mut config.app.windows {
        window.profile_identifier = Some(webview_profile);
        #[cfg(not(target_os = "macos"))]
        {
            window.data_directory = Some(PathBuf::from("recovery-webview").join(id));
        }
        #[cfg(target_os = "macos")]
        {
            window.incognito = true;
        }
    }
    Ok(())
}

pub(crate) fn complete(dir: &Path) -> bool {
    let path = dir.join(MARKER);
    if !std::fs::symlink_metadata(&path).is_ok_and(|info| info.is_file()) {
        return false;
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        nix::libc::O_NONBLOCK | nix::libc::O_NOFOLLOW,
    );
    let Ok(mut file) = options.open(path) else {
        return false;
    };
    let mut marker = [0; 1];
    if !file
        .metadata()
        .is_ok_and(|info| info.is_file() && info.len() == 1)
        || file.read_exact(&mut marker).is_err()
        || marker[0] > 3
    {
        return false;
    }
    let regular =
        |name: &str| std::fs::symlink_metadata(dir.join(name)).is_ok_and(|entry| entry.is_file());
    regular("settings.json")
        && regular("state.db")
        && (marker[0] & 1 == 0 || regular("vault.json"))
        && (marker[0] & 2 == 0 || regular("hosts.json"))
}

pub(crate) struct BackupPicker<R: Runtime>(
    pub(crate) fn(&AppHandle<R>, bool) -> Result<Option<PathBuf>>,
);

pub(crate) fn pick<R: Runtime>(app: &AppHandle<R>, save: bool) -> Result<Option<PathBuf>> {
    let picker = app
        .dialog()
        .file()
        .add_filter("Protected Tauminus backup", &["taubackup"]);
    let file = if save {
        picker
            .set_title("Save settings and vault backup")
            .set_file_name("Tauminus.taubackup")
            .blocking_save_file()
    } else {
        picker
            .set_title("Restore settings and vault backup")
            .blocking_pick_file()
    };
    file.map(|file| {
        file.into_path()
            .map_err(|_| invalid("Choose a local file."))
    })
    .transpose()
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .map_err(|_| invalid("The backup operation was interrupted."))?
}

async fn deriving<T: Send + 'static>(
    vault: &Vault,
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    let admission = vault.admit_derivation().await;
    blocking(move || {
        let _admission = admission;
        work()
    })
    .await
}

async fn pick_file<R: Runtime>(app: &AppHandle<R>, save: bool) -> Result<Option<PathBuf>> {
    let app = app.clone();
    blocking(move || (app.state::<BackupPicker<R>>().0)(&app, save)).await
}

fn validate_device(rows: &DeviceRows) -> Result<()> {
    let registry = Registry::builtin();
    let mut ids = BTreeSet::new();
    for (id, value) in rows {
        let def = registry.get(id).filter(|def| def.device).ok_or_else(|| {
            invalid("This backup contains a device preference that this version cannot restore.")
        })?;
        if !ids.insert(id) || def.kind.from_plain(def.id, value).is_err() {
            return Err(invalid("The backup contains an invalid device preference."));
        }
    }
    Ok(())
}

fn read_archive(path: &Path) -> Result<Vec<u8>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY,
    );
    let file = options
        .open(path)
        .map_err(|_| invalid("Could not open the selected backup."))?;
    let metadata = file
        .metadata()
        .map_err(|_| invalid("Could not read the selected backup."))?;
    if !metadata.is_file() || metadata.len() > MAX_ARCHIVE as u64 {
        return Err(invalid(
            "Choose a regular Tauminus backup within the size limit.",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_ARCHIVE as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid("Could not read the backup."))?;
    if bytes.len() > MAX_ARCHIVE {
        return Err(invalid("The backup exceeds the size limit."));
    }
    Ok(bytes)
}

fn persist_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| invalid("Choose a destination folder."))?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|_| invalid("Could not create a private backup file."))?;
    tmp.write_all(bytes)
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|_| invalid("Could not finish writing the backup."))?;
    tmp.persist_noclobber(path)
        .map_err(|_| invalid("Could not save the backup. Choose an unused file name."))?;
    Ok(())
}

#[derive(serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BackupReceipt {
    flush_confirmed: bool,
}

fn save_archive(
    path: &Path,
    bytes: &[u8],
    flush: impl FnOnce(&Path) -> Result<()>,
) -> Result<BackupReceipt> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Missing backup folder."))?;
    persist_new(path, bytes)?;
    Ok(BackupReceipt {
        flush_confirmed: flush(parent).is_ok() && cfg!(unix),
    })
}

fn save_new(path: &Path, bytes: &[u8]) -> Result<()> {
    persist_new(path, bytes)?;
    sync_directory(
        path.parent()
            .ok_or_else(|| invalid("Missing backup folder."))?,
    )
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn profile_backup_save<R: Runtime>(
    app: AppHandle<R>,
    passphrase: String,
) -> Result<Option<BackupReceipt>> {
    let passphrase = Zeroizing::new(passphrase);
    let gate = app.state::<BackupGate>();
    let _operation = gate
        .operation
        .try_lock()
        .map_err(|_| invalid("Another backup operation is in progress."))?;
    let Some(path) = pick_file(&app, true).await? else {
        return Ok(None);
    };
    let config = app.state::<crate::Paths>().config_dir.clone();
    let settings = app.state::<Settings>();
    let book = settings.book()?;
    let state = app.state::<StateDb>();
    let state = state
        .store
        .as_ref()
        .map_err(|_| invalid("Device preferences are unavailable."))?;
    // Identity deletion also takes the saved inventory before the settings lock.
    let hosts = app.state::<crate::hosts::Hosts>();
    let (inventory, host_writers) = hosts.book()?.reading_saved().await?;
    let locks = book
        .hold_saved_settings()
        .await
        .map_err(|_| invalid("Could not read saved settings."))?;
    let shared = JsonSettingsStore::new(config.join("settings.json"))
        .load()
        .await
        .map_err(|_| invalid("Could not read saved settings."))?;
    let mut rows = state
        .settings()
        .await
        .map_err(|_| invalid("Could not read device preferences."))?;
    rows.retain(|(id, _)| book.registry().get(id).is_some_and(|def| def.device));
    validate_device(&rows)?;
    let host_bytes = Zeroizing::new(
        hosts_to_json(&inventory).map_err(|_| invalid("Could not encode saved hosts."))?,
    );
    let vault = blocking(move || {
        VaultFile::new(config.join("vault.json"))
            .portable_image()
            .map_err(|_| invalid("Could not read the personal vault."))
    })
    .await?;
    drop(locks);
    drop(inventory);
    drop(host_writers);
    let active = app.state::<std::sync::Arc<Vault>>();
    let archive = deriving(&active, move || {
        let settings = Zeroizing::new(
            settings_to_json(&shared).map_err(|_| invalid("Could not encode settings."))?,
        );
        let device = Zeroizing::new(
            serde_json::to_vec(&rows)
                .map_err(|_| invalid("Could not encode device preferences."))?,
        );
        Parts {
            settings: &settings,
            device: &device,
            vault: vault.as_deref().unwrap_or_default(),
            hosts: Some(&host_bytes),
        }
        .seal(&passphrase)
        .map_err(|error| invalid(&error.to_string()))
    })
    .await?;
    blocking(move || save_archive(&path, &archive, sync_directory).map(Some)).await
}

fn sync_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| invalid("Could not finish saving the recovery profile."))?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

async fn restore(
    active: &Vault,
    path: PathBuf,
    target: PathBuf,
    passphrase: Zeroizing<String>,
    master: Zeroizing<String>,
    admit_kdf: impl FnOnce(tauminus_store::vault::Kdf) -> bool + Send + 'static,
) -> Result<(bool, u32)> {
    let bytes = blocking(move || read_archive(&path)).await?;
    let archive = deriving(active, move || {
        OpenBackup::open(&bytes, &passphrase).map_err(|error| invalid(&error.to_string()))
    })
    .await?;
    let parts = archive
        .parts()
        .map_err(|_| invalid("Invalid backup contents."))?;
    let doc = settings_from_json(parts.settings)
        .map_err(|_| invalid("Invalid shared settings in the backup."))?;
    let rows: DeviceRows = serde_json::from_slice(parts.device)
        .map_err(|_| invalid("Invalid device preferences in the backup."))?;
    validate_device(&rows)?;
    let parent = target
        .parent()
        .ok_or_else(|| invalid("Missing recovery profile folder."))?;
    // Temporary folders are private and cannot be selected as recovery IDs.
    let mut staging = tempfile::Builder::new();
    staging.prefix(".tauminus-restoring-");
    #[cfg(unix)]
    staging.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let temp = staging
        .tempdir_in(parent)
        .map_err(|_| invalid("Could not create a private restore folder."))?;
    let dir = temp.path().to_owned();
    // V1 has no inventory. Never associate its overrides with a host from
    // the importing profile, even if a name or address happens to match.
    let hosts = dir.join("hosts.json");
    if let Some(bytes) = parts.hosts {
        save_new(&hosts, bytes)?;
    } else {
        save_new(
            &hosts,
            &hosts_to_json(&tauminus_domain::Inventory::default())
                .map_err(|_| invalid("Could not initialize saved hosts."))?,
        )?;
    }
    let (inventory, _) = JsonHostStore::new(hosts)
        .load()
        .await
        .map_err(|_| invalid("Invalid saved host inventory in the backup."))?;
    let unmatched_host_count = u32::try_from(
        doc.hosts
            .iter()
            .filter(|(id, values)| !values.is_empty() && inventory.host(id).is_none())
            .count(),
    )
    .map_err(|_| invalid("Too many host settings in the backup."))?;
    let with_vault = !parts.vault.is_empty();
    if with_vault {
        if master.is_empty() || master.len() > 1024 {
            return Err(invalid("Enter the original vault master password."));
        }
        save_new(&dir.join("incoming-vault"), parts.vault)?;
        recover_vault(active, dir.clone(), master, admit_kdf).await?;
    }
    let shared = JsonSettingsStore::new(dir.join("settings.json"));
    shared
        .load()
        .await
        .map_err(|_| invalid("Could not open the recovery settings."))?;
    shared
        .save(&doc)
        .await
        .map_err(|_| invalid("Could not restore shared settings."))?;
    let location = dir.clone();
    let db = blocking(move || {
        SqliteStateStore::open(&location)
            .map(|opened| opened.store)
            .map_err(|_| invalid("Could not create the recovery state database."))
    })
    .await?;
    for (id, value) in rows {
        db.put_setting(id, value)
            .await
            .map_err(|_| invalid("Could not restore device preferences."))?;
    }
    // Only the staging connection owns this database. Closing it joins the
    // writer and checkpoints even when the profile has zero device overrides.
    blocking(move || {
        drop(db);
        finish_restore(&dir, &target, with_vault, |path| {
            OpenOptions::new().write(true).open(path)?.sync_all()
        })
        .map(|confirmed| (confirmed, unmatched_host_count))
    })
    .await
}

async fn recover_vault(
    active: &Vault,
    dir: PathBuf,
    master: Zeroizing<String>,
    admit_kdf: impl FnOnce(tauminus_store::vault::Kdf) -> bool + Send + 'static,
) -> Result<()> {
    let incoming = dir.join("incoming-vault");
    let prepared = blocking(move || {
        let vault = VaultFile::new(incoming.clone());
        let prepared = vault
            .prepare_password_unlock()
            .map_err(|_| invalid("Invalid vault in the backup."))?;
        if prepared.has_keychain_slot() {
            return Err(invalid("The backup contains a device-bound unlock slot."));
        }
        std::fs::remove_file(incoming)
            .map_err(|_| invalid("Could not finish preparing the recovered vault."))?;
        if !admit_kdf(prepared.costs()) {
            return Err(invalid("Recovery of this higher-cost vault was cancelled."));
        }
        Ok(prepared)
    })
    .await?;
    let mut recovered = derive_recovered(
        active,
        prepared,
        master,
        tauminus_store::vault::OpenVault::into_recovered,
    )
    .await?;
    blocking(move || {
        recovered
            .save(&VaultFile::new(dir.join("vault.json")))
            .map_err(|_| invalid("Could not write the recovered personal vault."))
    })
    .await
}

async fn derive_recovered(
    active: &Vault,
    prepared: tauminus_store::vault::PasswordUnlock,
    master: Zeroizing<String>,
    rekey: impl FnOnce(
        tauminus_store::vault::OpenVault,
        &[u8],
    ) -> std::result::Result<
        tauminus_store::vault::OpenVault,
        tauminus_store::vault::VaultError,
    > + Send
    + 'static,
) -> Result<tauminus_store::vault::OpenVault> {
    deriving(active, move || {
        let opened = prepared.open(master.as_bytes()).map_err(|_| {
            invalid("The original vault master password is incorrect or the vault is damaged.")
        })?;
        rekey(opened, master.as_bytes())
            .map_err(|_| invalid("Could not prepare the recovered personal vault."))
    })
    .await
}

fn finish_restore(
    dir: &Path,
    target: &Path,
    with_vault: bool,
    flush_db: impl FnOnce(&Path) -> std::io::Result<()>,
) -> Result<bool> {
    let failed = || invalid("Could not finish writing device preferences.");
    match std::fs::metadata(dir.join("state.db-wal")) {
        Ok(wal) if wal.len() == 0 => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => return Err(failed()),
    }
    flush_db(&dir.join("state.db")).map_err(|_| failed())?;
    publish(dir, target, with_vault, sync_directory)
}

fn publish(
    dir: &Path,
    target: &Path,
    with_vault: bool,
    flush_marker: impl FnOnce(&Path) -> Result<()>,
) -> Result<bool> {
    let parent = target
        .parent()
        .ok_or_else(|| invalid("Missing recovery profile folder."))?;
    let mut builder = tempfile::Builder::new();
    builder.prefix(".complete-");
    #[cfg(unix)]
    builder.permissions(std::os::unix::fs::PermissionsExt::from_mode(0o700));
    let publication = builder
        .tempdir_in(dir)
        .map_err(|_| invalid("Could not prepare the complete recovery profile."))?;
    for name in ["settings.json", "state.db", "hosts.json", "vault.json"] {
        if name == "vault.json" && !with_vault {
            continue;
        }
        std::fs::hard_link(dir.join(name), publication.path().join(name))
            .map_err(|_| invalid("Could not prepare the recovered files."))?;
    }
    persist_new(
        &publication.path().join(MARKER),
        &[2 | u8::from(with_vault)],
    )?;
    sync_directory(publication.path())?;
    // Move the complete private directory in one no-replace operation. No
    // incomplete public name exists if preparation or the exclusive move fails.
    tauminus_pty::move_local_exclusive(publication.path(), target)
        .map_err(|_| invalid("Could not publish the recovery profile."))?;
    Ok(flush_marker(parent).is_ok() && cfg!(unix))
}

#[derive(Clone, serde::Deserialize, serde::Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveredProfile {
    id: String,
    receipt_saved: bool,
    flush_confirmed: bool,
    #[serde(default)]
    unmatched_host_count: u32,
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn profile_backup_restore<R: Runtime>(
    app: AppHandle<R>,
    passphrase: String,
    master_password: String,
) -> Result<Option<RecoveredProfile>> {
    let passphrase = Zeroizing::new(passphrase);
    let master = Zeroizing::new(master_password);
    let gate = app.state::<BackupGate>();
    let _operation = gate
        .operation
        .try_lock()
        .map_err(|_| invalid("Another backup operation is in progress."))?;
    let Some(file) = pick_file(&app, false).await? else {
        return Ok(None);
    };
    let mut random = [0u8; 16];
    rand::rngs::SysRng
        .try_fill_bytes(&mut random)
        .map_err(|_| invalid("Could not allocate a new recovery profile ID."))?;
    let id = format!("{:032x}", u128::from_be_bytes(random));
    let target = app
        .state::<crate::Paths>()
        .config_dir
        .with_file_name(identifier(&id)?);
    let dialog = app.clone();
    let active = app.state::<std::sync::Arc<Vault>>();
    let (flush_confirmed, unmatched_host_count) = restore(&active, file, target, passphrase, master, move |costs| {
        let usual = tauminus_store::vault::DEFAULT_KDF;
        if costs.memory_kib <= usual.memory_kib && costs.iterations <= usual.iterations
            && costs.parallelism <= usual.parallelism {
            return true;
        }
        dialog.dialog().message(format!(
            "This vault requests {} KiB of memory, {} passes and {} lanes for password derivation. Recovery derives the key twice. Continue?",
            costs.memory_kib, costs.iterations, costs.parallelism
        )).title("Recover a higher-cost vault?").buttons(MessageDialogButtons::OkCancelCustom(
            "Continue recovery".into(), "Cancel".into()
        )).blocking_show()
    }).await?;
    // Own the receipt in the source profile so a restore that outlives the
    // requesting webview is still discoverable after its renderer restarts.
    Ok(Some(
        gate.record(
            &app.state::<StateDb>(),
            id,
            flush_confirmed,
            unmatched_host_count,
        )
        .await,
    ))
}

const RECENT: &str = "_recovery.latestProfile";

#[tauri::command]
#[specta::specta]
pub(crate) async fn profile_backup_recent(
    state: tauri::State<'_, StateDb>,
    gate: tauri::State<'_, BackupGate>,
) -> Result<Option<RecoveredProfile>> {
    // A replacement renderer may start while its predecessor's restore is
    // writing. Only resolve once that operation has published its receipt.
    let _operation = gate.operation.lock().await;
    if let Some(id) = gate
        .latest
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
    {
        return Ok(Some(id));
    }
    let db = state
        .store
        .as_ref()
        .map_err(|_| invalid("Recovery receipts are unavailable."))?;
    let row = db
        .setting(RECENT.into())
        .await
        .map_err(|_| invalid("Could not read the recovery receipt."))?;
    let Some(row) = row else {
        return Ok(None);
    };
    if identifier(&row).is_ok() {
        return Ok(Some(RecoveredProfile {
            id: row,
            receipt_saved: true,
            flush_confirmed: false,
            unmatched_host_count: 0,
        }));
    }
    let receipt: RecoveredProfile =
        serde_json::from_str(&row).map_err(|_| invalid("Invalid recovery receipt."))?;
    identifier(&receipt.id)?;
    Ok(Some(receipt))
}

const LAUNCH_REQUEST: &str = "TAUMINUS_RECOVERY_LAUNCH_REQUEST";
const LAUNCH_PREFIX: &str = ".tauminus-recovery-launch-";

/// Held for the process lifetime, before any profile-scoped startup cleanup.
pub(crate) struct RecoveryWindow {
    _owner: File,
    request: Option<PathBuf>,
    // A completed navigation and a mounted main application can arrive in either order.
    ready: std::sync::Mutex<(bool, bool)>,
}

impl RecoveryWindow {
    pub(crate) fn claim(dir: &Path) -> anyhow::Result<Self> {
        let request = std::env::var(LAUNCH_REQUEST)
            .ok()
            .filter(|name| {
                name.strip_prefix(LAUNCH_PREFIX).is_some_and(|suffix| {
                    suffix.len() == 16 && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                })
            })
            .map(|name| dir.join(name));
        let owner = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("recovery-window.lock"))?;
        if let Err(error) = owner.try_lock() {
            if matches!(error, std::fs::TryLockError::WouldBlock) {
                if let Some(path) = &request {
                    let _ = File::create_new(path.join("already-open"));
                }
                anyhow::bail!("This recovery profile is already open.");
            }
            return Err(std::io::Error::from(error).into());
        }
        Ok(Self {
            _owner: owner,
            request,
            ready: std::sync::Mutex::default(),
        })
    }

    pub(crate) fn page_event(&self, finished: bool) {
        let mut state = self
            .ready
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if finished {
            state.0 = true;
        } else {
            *state = (false, false);
        }
        self.confirm(*state);
    }

    fn mounted(&self) {
        let mut state = self
            .ready
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.1 = true;
        self.confirm(*state);
    }

    fn confirm(&self, state: (bool, bool)) {
        if state == (true, true)
            && let Some(path) = &self.request
        {
            let _ = File::create_new(path.join("ready"));
        }
    }
}

#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects the calling webview by value"
)]
pub(crate) fn profile_backup_ready<R: Runtime>(window: tauri::WebviewWindow<R>) {
    if window.label() == "main"
        && let Some(owner) = window.try_state::<RecoveryWindow>()
    {
        owner.mounted();
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn profile_backup_open<R: Runtime>(app: AppHandle<R>, id: String) -> Result<()> {
    let target = app
        .state::<crate::Paths>()
        .config_dir
        .with_file_name(identifier(&id)?);
    if !complete(&target) {
        return Err(invalid(
            "That recovery profile is incomplete or unavailable.",
        ));
    }
    let request = tempfile::Builder::new()
        .prefix(LAUNCH_PREFIX)
        .rand_bytes(16)
        .tempdir_in(&target)
        .map_err(|_| invalid("Could not prepare the recovered profile window."))?;
    let name = request
        .path()
        .file_name()
        .ok_or_else(|| invalid("Invalid launch request."))?;
    let binary = std::env::current_exe().map_err(|_| invalid("Could not locate Tauminus."))?;
    let mut child = tokio::process::Command::new(binary)
        .args([ARG, &id])
        .env(LAUNCH_REQUEST, name)
        .spawn()
        .map_err(|_| invalid("Could not start the recovered profile."))?;
    let result = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        loop {
            let exited = child
                .try_wait()
                .map_err(|_| invalid("Could not check the recovery window."))?
                .is_some();
            if launch_ready(request.path(), exited)? {
                return Ok(());
            }
            tokio::time::sleep(std::time::Duration::from_millis(75)).await;
        }
    })
    .await;
    tauri::async_runtime::spawn(async move {
        let _ = child.wait().await;
    });
    result.map_err(|_| invalid("Tauminus started, but its window has not confirmed opening. Your recovery profile is saved."))?
}

fn launch_ready(request: &Path, exited: bool) -> Result<bool> {
    if request.join("already-open").is_file() {
        return Err(invalid("This recovery profile is already open."));
    }
    if exited {
        return Err(invalid(
            "Tauminus exited before its recovery window opened.",
        ));
    }
    Ok(request.join("ready").is_file())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;
    use tauminus_store::{FileVaultBackend, OsKeychain, vault::Kdf};

    fn poll_once<F: Future>(future: std::pin::Pin<&mut F>) -> std::task::Poll<F::Output> {
        future.poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    }

    const WAIT: Duration = Duration::from_secs(15);
    const COSTS: Kdf = Kdf {
        memory_kib: 19 * 1024,
        iterations: 2,
        parallelism: 1,
    };

    fn password() -> Zeroizing<String> {
        Zeroizing::new("fixture derivation password".into())
    }

    fn active_vault(file: VaultFile) -> Arc<Vault> {
        file.create(password().as_bytes(), COSTS).unwrap();
        Vault::new(
            Arc::new(FileVaultBackend::new(file, Arc::new(OsKeychain::new()))),
            Duration::from_mins(15),
        )
    }

    #[test]
    fn recovery_queues_behind_ordinary_unlock_before_deriving() {
        tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let root = tempfile::tempdir().unwrap();
                let path = root.path().join("original");
                let active = active_vault(VaultFile::new(path.clone()));
                let image = VaultFile::new(path).prepare_password_unlock().unwrap();
                let (release, resume) = std::sync::mpsc::channel();
                let occupied =
                    tokio::task::spawn_blocking(move || resume.recv_timeout(WAIT).unwrap());
                let mut unlock = Box::pin(active.unlock(password()));
                assert!(poll_once(unlock.as_mut()).is_pending());
                let ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let observed = Arc::clone(&ran);
                let mut cancelled = Box::pin(deriving(&active, move || {
                    observed.store(true, std::sync::atomic::Ordering::SeqCst);
                    Ok(())
                }));
                assert!(poll_once(cancelled.as_mut()).is_pending());
                drop(cancelled);
                let (rekeyed, at_rekey) = tokio::sync::oneshot::channel();
                let (release_rekey, hold_rekey) = std::sync::mpsc::channel();
                let mut recovering = Box::pin(derive_recovered(
                    &active,
                    image,
                    password(),
                    move |opened, pass| {
                        let recovered = opened.into_recovered(pass)?;
                        rekeyed.send(()).unwrap();
                        hold_rekey.recv_timeout(WAIT).unwrap();
                        Ok(recovered)
                    },
                ));
                assert!(poll_once(recovering.as_mut()).is_pending());
                // This third waiter pins the order. Once unlock returns, the mutex
                // must be reserved for recovery even before we poll recovery again.
                let mut next = Box::pin(active.admit_derivation());
                assert!(poll_once(next.as_mut()).is_pending());
                release.send(()).unwrap();
                occupied.await.unwrap();
                tokio::time::timeout(WAIT, unlock).await.unwrap().unwrap();
                assert!(poll_once(next.as_mut()).is_pending());
                drop(next);
                // The real second rekey has succeeded but has not returned from
                // the worker. An ordinary unlock must still wait for its permit.
                let check_second = async {
                    tokio::time::timeout(WAIT, at_rekey).await.unwrap().unwrap();
                    let mut later = Box::pin(active.unlock(password()));
                    assert!(poll_once(later.as_mut()).is_pending());
                    tokio::time::timeout(WAIT, tokio::task::spawn_blocking(|| ()))
                        .await
                        .unwrap()
                        .unwrap();
                    assert!(poll_once(later.as_mut()).is_pending());
                    release_rekey.send(()).unwrap();
                    tokio::time::timeout(WAIT, later).await.unwrap().unwrap();
                };
                let (recovered, ()) =
                    tokio::join!(tokio::time::timeout(WAIT, recovering), check_second);
                let mut recovered = recovered.unwrap().unwrap();
                assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
                let dest = VaultFile::new(root.path().join("rekeyed"));
                recovered.save(&dest).unwrap();
                let reopened = dest.open_with_password(password().as_bytes()).unwrap();
                assert_ne!(
                    reopened.id(),
                    VaultFile::new(root.path().join("original"))
                        .vault_id()
                        .unwrap()
                );
            });
    }

    #[tokio::test]
    async fn waiting_for_recovery_consent_leaves_ordinary_unlock_available() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("original");
        let active = active_vault(VaultFile::new(path.clone()));
        std::fs::copy(path, root.path().join("incoming-vault")).unwrap();
        let (entered, asked) = tokio::sync::oneshot::channel();
        let (release, answer) = std::sync::mpsc::channel();
        let stage = root.path().to_owned();
        let checking = Arc::clone(&active);
        let recovery = tokio::spawn(async move {
            recover_vault(&checking, stage, password(), move |costs| {
                assert_eq!(costs, COSTS);
                entered.send(()).unwrap();
                answer.recv_timeout(WAIT).unwrap()
            })
            .await
        });
        tokio::time::timeout(WAIT, asked).await.unwrap().unwrap();
        tokio::time::timeout(WAIT, active.unlock(password()))
            .await
            .unwrap()
            .unwrap();
        release.send(false).unwrap();
        assert!(
            tokio::time::timeout(WAIT, recovery)
                .await
                .unwrap()
                .unwrap()
                .is_err()
        );
        assert!(!root.path().join("vault.json").exists());
    }

    #[test]
    fn ordinary_unlock_waits_even_if_the_recovery_caller_is_cancelled() {
        // A single FIFO blocking lane gives us a fence after any backend
        // unlock that was dispatched. Recovery runs on Tauri's own runtime.
        let rt = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let root = tempfile::tempdir().unwrap();
            let incoming = VaultFile::new(root.path().join("incoming-vault"));
            let active = active_vault(incoming);
            let (entered, started) = tokio::sync::oneshot::channel();
            let (release, resume) = std::sync::mpsc::channel();
            let recovering = Arc::clone(&active);
            let restore = tokio::spawn(async move {
                deriving(&recovering, move || {
                    entered.send(()).unwrap();
                    resume.recv_timeout(WAIT).unwrap();
                    Ok(())
                })
                .await
            });
            tokio::time::timeout(WAIT, started).await.unwrap().unwrap();
            restore.abort();
            assert!(restore.await.unwrap_err().is_cancelled());
            let mut unlock = Box::pin(active.unlock(password()));
            assert!(poll_once(unlock.as_mut()).is_pending());
            tokio::time::timeout(WAIT, tokio::task::spawn_blocking(|| ()))
                .await
                .unwrap()
                .unwrap();
            assert!(poll_once(unlock.as_mut()).is_pending());
            release.send(()).unwrap();
            tokio::time::timeout(WAIT, unlock).await.unwrap().unwrap();
            assert!(active.is_open().await);
            assert!(!root.path().join("vault.json").exists());
        });
    }

    #[test]
    fn an_exited_child_cannot_confirm_with_a_stale_ready_marker() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join("ready"), []).unwrap();
        assert!(launch_ready(root.path(), false).unwrap());
        assert!(launch_ready(root.path(), true).is_err());
    }

    #[test]
    fn neither_uncheckpointed_data_nor_a_failed_database_flush_publishes_a_profile() {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("staging");
        let target = root.path().join("recovery");
        std::fs::create_dir(&stage).unwrap();
        for name in ["settings.json", "state.db", "state.db-wal"] {
            std::fs::write(stage.join(name), b"synthetic fixture").unwrap();
        }
        assert!(finish_restore(&stage, &target, false, |_| panic!("unexpected flush")).is_err());
        assert!(!target.exists() && !complete(&target));
        std::fs::remove_file(stage.join("state.db-wal")).unwrap();
        assert!(
            finish_restore(&stage, &target, false, |_| Err(std::io::Error::other(
                "injected flush refusal"
            )))
            .is_err()
        );
        assert!(!target.exists() && !complete(&target));
    }

    #[test]
    fn published_archive_retains_its_receipt_after_a_failed_directory_flush() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("saved");
        let receipt = save_archive(&file, b"fixture bytes", |_| Err(invalid("fixture"))).unwrap();
        assert!(!receipt.flush_confirmed);
        assert_eq!(std::fs::read(&file).unwrap(), b"fixture bytes");
        assert!(save_archive(&file, b"another archive", sync_directory).is_err());
    }

    #[test]
    fn a_second_owner_is_refused_while_the_first_waits_for_its_frontend() {
        let root = tempfile::tempdir().unwrap();
        let mut first = RecoveryWindow::claim(root.path()).unwrap();
        first.request = Some(root.path().into());
        first.page_event(true);
        assert!(!root.path().join("ready").exists());
        assert!(RecoveryWindow::claim(root.path()).is_err());
        first.mounted();
        assert!(root.path().join("ready").exists());
        assert!(RecoveryWindow::claim(root.path()).is_err());
        drop(first);
        assert!(RecoveryWindow::claim(root.path()).is_ok());
    }

    #[test]
    fn partial_publication_cannot_open_and_existing_destinations_are_preserved() {
        let root = tempfile::tempdir().unwrap();
        let staged = root.path().join("staged");
        let target = root.path().join("target");
        std::fs::create_dir(&staged).unwrap();
        std::fs::write(staged.join("settings.json"), b"staged settings").unwrap();
        assert!(publish(&staged, &target, true, sync_directory).is_err());
        assert!(!target.exists());
        std::fs::create_dir(&target).unwrap();
        assert!(!complete(&target));
        std::fs::write(target.join("settings.json"), b"newer destination").unwrap();
        std::fs::write(staged.join("state.db"), b"db").unwrap();
        std::fs::write(staged.join("hosts.json"), b"hosts").unwrap();
        assert!(publish(&staged, &target, false, sync_directory).is_err());
        assert_eq!(
            std::fs::read(target.join("settings.json")).unwrap(),
            b"newer destination"
        );
        assert!(!target.join("state.db").exists());
        assert!(!complete(&target));
        let second = root.path().join("second");
        std::fs::write(staged.join("settings.json"), b"staged settings").unwrap();
        let confirmed = publish(&staged, &second, false, |_| {
            Err(invalid("injected directory flush failure"))
        })
        .unwrap();
        assert!(!confirmed);
        assert!(complete(&second));
        std::fs::remove_file(second.join("hosts.json")).unwrap();
        assert!(!complete(&second));
        std::fs::write(second.join("hosts.json"), b"hosts").unwrap();
        std::fs::remove_file(second.join("state.db")).unwrap();
        assert!(
            !complete(&second),
            "a marker alone cannot open a partial profile"
        );
        std::fs::write(second.join("state.db"), b"db").unwrap();
        std::fs::write(second.join(MARKER), [1]).unwrap();
        assert!(
            !complete(&second),
            "a profile backed up with a vault must still have its vault"
        );
    }
}
