// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

mod ipc;

use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use super::machines::DirectoryId;
use crate::ipc::{CommandError, ErrorCode};
use crate::projects::ProjectsState;
#[cfg(test)]
mod tests;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use specta::Type;
use tauminus_cloud::{
    Clis,
    azure::{AzureInventory, AzureLab, AzureLaunch, AzureMachine, AzureScope},
};
use tauri::State;

const MAX_LEDGER: usize = 512 * 1024;

#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct AzureAsk {
    scope: ipc::AzureScope,
    project: String,
    checkout: Option<String>,
    image: String,
    size: String,
    network: String,
    subnet: String,
    login: String,
    public_key: String,
    ttl_hours: u8,
}

#[derive(Serialize, Deserialize)]
struct Reservation {
    request: AzureLaunch,
    folder: PathBuf,
    #[serde(default)]
    directory: Option<DirectoryId>,
    identity: Option<String>,
    ttl_hours: u8,
}

pub(super) struct Book {
    _lock: AzureLock,
    dir: PathBuf,
    rows: Vec<Reservation>,
}

struct AzureLock(File);

impl Drop for AzureLock {
    fn drop(&mut self) {
        // A concurrently starting CLI can inherit the descriptor until exec.
        let _ = self.0.unlock();
    }
}

fn failed(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::CheckFailed, e.to_string())
}

impl Book {
    pub(super) fn open(dir: &Path) -> Result<Self, CommandError> {
        fs::create_dir_all(dir).map_err(failed)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("azure.lock"))
            .map_err(failed)?;
        lock.try_lock()
            .map_err(|_| failed("Azure inventory is busy. Try again."))?;
        let lock = AzureLock(lock);
        let rows = match File::open(dir.join("reservations.json")) {
            Ok(f) => {
                let mut buf = Vec::new();
                f.take(MAX_LEDGER as u64 + 1)
                    .read_to_end(&mut buf)
                    .map_err(failed)?;
                if buf.len() > MAX_LEDGER {
                    return Err(failed("Azure reservations exceed their size limit"));
                }
                serde_json::from_slice(&buf).map_err(failed)?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(failed(e)),
        };
        Ok(Self {
            _lock: lock,
            dir: dir.into(),
            rows,
        })
    }
    fn save(&self) -> Result<(), CommandError> {
        let bytes = serde_json::to_vec(&self.rows).map_err(failed)?;
        if bytes.len() > MAX_LEDGER {
            return Err(failed("Azure reservations exceed their size limit"));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(&self.dir).map_err(failed)?;
        tmp.write_all(&bytes).map_err(failed)?;
        tmp.as_file().sync_all().map_err(failed)?;
        tmp.persist(self.dir.join("reservations.json"))
            .map_err(failed)?;
        tauminus_pty::transfer_recovery::sync_directory(&self.dir).map_err(failed)
    }
}

impl Book {
    async fn reconcile(
        &mut self,
        clis: &Clis,
        directory: Option<&DirectoryId>,
        at: u32,
        current: Option<(&AzureScope, &AzureInventory)>,
    ) -> Result<(), CommandError> {
        // A damaged ownership tag can hide a live VM. Check the native resource
        // name and exact ARM resource before releasing a previously observed VM.
        let mut released = Vec::new();
        for r in &self.rows {
            let same_scope = current.filter(|(scope, _)| **scope == r.request.scope);
            let unsettled = r.identity.is_none() && at <= r.request.expiry.saturating_add(86_400);
            if (same_scope.is_none() && !DirectoryId::may_match(r.directory.as_ref(), directory))
                || unsettled
            {
                continue;
            }
            let visible = if let Some((_, list)) = same_scope {
                list.machines
                    .iter()
                    .any(|m| m.launch_token == r.request.token)
            } else {
                let previous = clis
                    .azure_machines(&r.request.scope)
                    .await
                    .map_err(failed)?;
                if previous.incomplete {
                    return Err(failed(
                        "The previous Azure lab inventory is incomplete; its reservation is retained.",
                    ));
                }
                previous
                    .machines
                    .iter()
                    .any(|m| m.launch_token == r.request.token)
            };
            if !visible
                && !clis
                    .azure_name_present(&r.request.scope, &r.request.token)
                    .await
                    .map_err(failed)?
                && clis
                    .azure_vm_absent(&r.request.scope, &r.request.token)
                    .await
                    .map_err(failed)?
            {
                released.push(r.request.token.clone());
            }
        }
        if !released.is_empty() {
            self.rows.retain(|r| !released.contains(&r.request.token));
            self.save()?;
        }
        Ok(())
    }

    pub(super) async fn check_other_provider(
        &mut self,
        clis: &Clis,
        directory: Option<&DirectoryId>,
        at: u32,
    ) -> Result<(), CommandError> {
        self.reconcile(clis, directory, at, None).await?;
        if self
            .rows
            .iter()
            .any(|r| DirectoryId::may_match(r.directory.as_ref(), directory))
        {
            return Err(CommandError::new(
                ErrorCode::LimitReached,
                "An Azure VM or unresolved launch already owns this checkout. Check its lab inventory.",
            ));
        }
        Ok(())
    }
}

pub(crate) struct Azure {
    pub(super) directories: super::quota::Directories,
    clis: Clis,
}
impl Azure {
    pub(crate) fn new(config: &Path, clis: Clis) -> Self {
        Self {
            directories: super::quota::Directories::new(config),
            clis,
        }
    }
}

fn now() -> Result<u32, CommandError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(failed)?
        .as_secs()
        .try_into()
        .map_err(failed)
}

impl AzureAsk {
    fn request(&self, folder: &Path, at: u32) -> Result<AzureLaunch, CommandError> {
        use std::fmt::Write as _;
        let path = folder
            .to_str()
            .ok_or_else(|| failed("Azure requires a UTF-8 checkout path"))?;
        if !(1..=24).contains(&self.ttl_hours) {
            return Err(failed("Choose an expiry of 1–24 hours"));
        }
        let mut checkout = String::with_capacity(67);
        checkout.push_str("wt-");
        for byte in Sha256::digest(path.as_bytes()) {
            write!(&mut checkout, "{byte:02x}").expect("writing a digest into a String");
        }
        let request = AzureLaunch {
            scope: AzureScope::from(self.scope.clone()).canonical(),
            token: format!("{:032x}", rand::random::<u128>()),
            checkout,
            expiry: at
                .checked_add(u32::from(self.ttl_hours) * 3600)
                .ok_or_else(|| failed("Expiry out of range"))?,
            image: self.image.clone(),
            size: self.size.clone(),
            network: self.network.clone(),
            subnet: self.subnet.clone(),
            login: self.login.clone(),
            public_key: self.public_key.clone(),
        };
        if !request.valid() {
            return Err(failed(
                "Invalid Azure lab scope, launch settings or Ed25519 public key",
            ));
        }
        Ok(request)
    }
    fn question(&self, folder: &Path, lab: &AzureLab) -> String {
        format!(
            "Create one billable Azure DevTest Lab VM?\n\nProject: {}\nCheckout: {}\nSubscription: {}\nResource group: {}\nLab: {}\nAzure ARM path authorized for creation: {}\nCurrent lab identity: {}\nRegion: {}\nAzure routes this operation by resource path.\nMarketplace image: {}\nSize: {}\nPrivate network/subnet: {} / {}\nLogin: {}\nSSH public key: {}\nExpiry: {} hours. Azure can take up to 24 additional hours to delete the VM.",
            self.project,
            folder.display(),
            self.scope.subscription,
            self.scope.group,
            self.scope.lab,
            lab.path,
            lab.identity,
            lab.location,
            self.image,
            self.size,
            self.network,
            self.subnet,
            self.login,
            self.public_key,
            self.ttl_hours
        )
    }
}

pub(super) async fn create<F>(
    azure: &Azure,
    ask: &AzureAsk,
    resolve: impl Fn() -> F,
    consent: impl AsyncFnOnce(String) -> Result<(), CommandError>,
) -> Result<AzureMachine, CommandError>
where
    F: Future<Output = Result<super::machines::Checkout, CommandError>>,
{
    let checkout = resolve().await?;
    let folder = &checkout.folder;
    let directory = checkout.persistent_directory();
    let identity = super::checkout::identity(folder).await?;
    let request = ask.request(folder, now()?)?;
    let lab = azure.clis.azure_lab(&request.scope).await.map_err(failed)?;
    consent(ask.question(folder, &lab)).await?;
    let revalidate = || async {
        let current = resolve().await?;
        if current != checkout || super::checkout::identity(&current.folder).await? != identity {
            return Err(failed("The checkout changed during confirmation"));
        }
        Ok(())
    };
    revalidate().await?;
    let mut books = azure.directories.lock()?;
    azure
        .directories
        .managed
        .check_cli(&books, &ask.project, &checkout)
        .await?;
    books
        .cli
        .check_other_provider(&azure.clis, directory.as_ref(), now()?)
        .await?;
    let book = &mut books.azure;
    let list = azure
        .clis
        .azure_machines(&request.scope)
        .await
        .map_err(failed)?;
    if list.incomplete {
        return Err(failed(
            "Incomplete Azure inventory; resolve unreadable VMs before launching",
        ));
    }
    let at = now()?;
    if request.expiry <= at {
        return Err(failed("The approved expiry has passed"));
    }
    book.reconcile(
        &azure.clis,
        directory.as_ref(),
        at,
        Some((&request.scope, &list)),
    )
    .await?;
    revalidate().await?;
    if let Some(existing) = resume(book, directory.as_ref(), ask, &request, &list.machines)? {
        return Ok(existing);
    }
    ensure_capacity(book, &request, &list.machines)?;
    book.rows.push(Reservation {
        request: request.clone(),
        folder: folder.clone(),
        directory,
        identity: None,
        ttl_hours: ask.ttl_hours,
    });
    book.save()?;
    let vm = match azure
        .clis
        .azure_create_checked(&request, &lab, async {
            revalidate().await.map_err(|err| err.message)
        })
        .await
    {
        Ok(vm) => vm,
        Err(tauminus_cloud::azure::AzureCreateError::Rejected(reason)) => {
            book.rows.retain(|r| r.request.token != request.token);
            book.save()?;
            return Err(failed(reason));
        }
        Err(tauminus_cloud::azure::AzureCreateError::Unconfirmed(reason)) => {
            return Err(failed(reason));
        }
    };
    book.rows
        .last_mut()
        .ok_or_else(|| failed("Missing Azure reservation"))?
        .identity = Some(vm.identity.clone());
    book.save()?;
    Ok(vm)
}

/// Returns the VM an earlier launch created for this checkout, when exactly one
/// reservation for the same launch settings owns it.
fn resume(
    book: &mut Book,
    directory: Option<&DirectoryId>,
    ask: &AzureAsk,
    request: &AzureLaunch,
    machines: &[AzureMachine],
) -> Result<Option<AzureMachine>, CommandError> {
    let mut candidates = book
        .rows
        .iter_mut()
        .filter(|r| DirectoryId::may_match(r.directory.as_ref(), directory));
    let Some(r) = candidates.next() else {
        return Ok(None);
    };
    if directory.is_none() || r.directory.is_none() || candidates.next().is_some() {
        return Err(failed(
            "An existing Azure reservation may own this checkout. Review the original lab inventory before retrying.",
        ));
    }
    if r.ttl_hours != ask.ttl_hours
        || r.request.scope != request.scope
        || r.request.image != request.image
        || r.request.size != request.size
        || r.request.network != request.network
        || r.request.subnet != request.subnet
        || r.request.login != request.login
        || r.request.public_key != request.public_key
    {
        return Err(failed(
            "This checkout has a reservation for different Azure launch settings",
        ));
    }
    let existing = machines
        .iter()
        .find(|m| {
            m.launch_token == r.request.token
                && m.checkout == r.request.checkout
                && m.expiry == r.request.expiry
                && r.identity.as_ref().is_none_or(|id| id == &m.identity)
        })
        .cloned()
        .ok_or_else(|| {
            failed("An Azure launch is unresolved for this checkout. Refresh the inventory.")
        })?;
    if r.identity.is_none() {
        r.identity = Some(existing.identity.clone());
        book.save()?;
    }
    Ok(Some(existing))
}

/// Refuses a launch when a VM already owns the checkout or the lab holds four
/// VMs and unresolved launches.
fn ensure_capacity(
    book: &Book,
    request: &AzureLaunch,
    machines: &[AzureMachine],
) -> Result<(), CommandError> {
    if machines.iter().any(|m| m.checkout == request.checkout) {
        return Err(failed("An Azure VM already owns this checkout"));
    }
    let pending = book
        .rows
        .iter()
        .filter(|r| {
            r.request.scope == request.scope
                && !machines.iter().any(|m| m.launch_token == r.request.token)
        })
        .count();
    if machines.len().saturating_add(pending) >= 4 {
        return Err(failed(
            "Four VMs or unresolved launches occupy this Azure lab",
        ));
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn azure_machine_create<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    azure: State<'_, Azure>,
    projects: State<'_, ProjectsState>,
    ask: AzureAsk,
) -> Result<ipc::AzureMachine, CommandError> {
    create(
        &azure,
        &ask,
        || super::machines::project_folder(&projects, &ask.project, ask.checkout.as_deref()),
        async |q| super::machines::approve(app, q, "Create Azure VM").await,
    )
    .await
    .map(Into::into)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn azure_machine_scopes(
    azure: State<'_, Azure>,
) -> Result<Vec<ipc::AzureScope>, CommandError> {
    let book = Book::open(&azure.directories.azure)?;
    let mut out = Vec::new();
    for r in book.rows {
        if !out.contains(&r.request.scope) {
            out.push(r.request.scope);
        }
    }
    Ok(out.into_iter().map(Into::into).collect())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn azure_machine_list(
    azure: State<'_, Azure>,
    scope: ipc::AzureScope,
) -> Result<ipc::AzureInventory, CommandError> {
    azure
        .clis
        .azure_machines(&AzureScope::from(scope).canonical())
        .await
        .map(Into::into)
        .map_err(failed)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn azure_machine_cleanup_page(
    azure: State<'_, Azure>,
    machine: ipc::AzureMachine,
) -> Result<String, CommandError> {
    azure
        .clis
        .azure_cleanup_page(&machine.into())
        .await
        .map_err(failed)
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AzureSsh {
    address: String,
    config_path: String,
    host_key: String,
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn azure_machine_ssh(
    azure: State<'_, Azure>,
    machine: ipc::AzureMachine,
) -> Result<AzureSsh, CommandError> {
    let machine = AzureMachine::from(machine);
    if machine.expiry <= now()? {
        return Err(failed("The Azure VM has expired"));
    }
    let (compute, ip, key) = azure.clis.azure_console(&machine).await.map_err(failed)?;
    if machine.expiry <= now()? {
        return Err(failed(
            "The Azure VM expired while reading boot diagnostics",
        ));
    }
    let dir = azure
        .directories
        .azure
        .join("pins")
        .join(&machine.scope.subscription)
        .join(&machine.identity);
    let alias = format!(
        "{}.{}.azure.tauminus",
        machine.identity, machine.scope.subscription
    );
    let address = ip.to_string();
    let config_path =
        super::machines::trust::pinned_config(&dir, &alias, &address, &key, Some(&compute))?;
    Ok(AzureSsh {
        address,
        config_path,
        host_key: key,
    })
}
