// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Consent and local checkout identity live on the desktop. The operator receives an opaque
//! checkout identifier and a short-lived approval, never the directory, code, or cloud profile.
use super::machines::{approve, project_folder, trust};
use crate::{
    ipc::{CommandError, ErrorCode},
    projects::ProjectsState,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use specta::Type;
use std::{
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use tauminus_app::ports::HostExec as _;
use tauminus_cloud::managed::{
    Lease, ManagedStatus as WireStatus, Reply, Request, hex_id, valid_console_key, valid_id,
};
use tauminus_cloud::managed_http::Endpoint;
use tauri::State;

fn failed(msg: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::CheckFailed, msg)
}
fn now() -> Result<u64, CommandError> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .map_err(|_| failed("The system clock is unavailable."))
}

pub(crate) struct Managed {
    dir: PathBuf,
    endpoint: Option<String>,
    #[cfg(test)]
    token: Option<String>,
}
impl Managed {
    pub(crate) fn configured(dir: PathBuf) -> Self {
        Self {
            dir,
            endpoint: std::env::var("TAUMINUS_MANAGED_ENDPOINT").ok(),
            #[cfg(test)]
            token: None,
        }
    }
    fn endpoint(&self) -> Result<Endpoint, CommandError> {
        Endpoint::parse(
            self.endpoint
                .as_deref()
                .ok_or_else(|| failed("Configure a managed service endpoint."))?,
        )
        .map_err(failed)
    }
    async fn credential(
        &self,
        endpoint: &Endpoint,
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, CommandError> {
        #[cfg(test)]
        if let Some(token) = &self.token {
            return Ok(zeroize::Zeroizing::new(token.as_bytes().to_vec()));
        }
        let name = format!(
            "managed-vm-{}",
            hex_id(&Sha256::digest(endpoint.as_str().as_bytes()))
        );
        tokio::task::spawn_blocking(move || {
            use tauminus_store::KeyStore as _;
            tauminus_store::OsKeychain::new().get(&name).ok().flatten()
        })
        .await
        .ok()
        .flatten()
        .ok_or_else(|| failed("Configure the managed account credential in the OS keychain."))
    }
    async fn call(&self, request: &Request) -> Result<Reply, CommandError> {
        let endpoint = self.endpoint()?;
        let credential = self.credential(&endpoint).await?;
        tauminus_cloud::managed_http::call(endpoint, &credential, request)
            .await
            .map_err(failed)
    }
    fn namespace(&self) -> Result<Vec<u8>, CommandError> {
        let path = self.dir.join("installation");
        if !path.exists() {
            let mut dir = fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt as _;
                dir.mode(0o700);
            }
            dir.recursive(true)
                .create(&self.dir)
                .map_err(|_| failed("Could not open the managed settings directory."))?;
            let mut stage = tempfile::NamedTempFile::new_in(&self.dir)
                .map_err(|_| failed("Could not create the managed installation identity."))?;
            stage
                .write_all(&rand::random::<[u8; 16]>())
                .and_then(|()| stage.as_file().sync_all())
                .map_err(|_| failed("Could not save the managed installation identity."))?;
            if let Err(e) = stage.persist_noclobber(&path)
                && e.error.kind() != std::io::ErrorKind::AlreadyExists
            {
                return Err(failed(
                    "Could not publish the managed installation identity.",
                ));
            }
        }
        let bytes = fs::read(path)
            .map_err(|_| failed("Could not read the managed installation identity."))?;
        if bytes.len() != 16 {
            return Err(failed("Invalid managed installation identity."));
        }
        Ok(bytes)
    }
    async fn checkout_id(&self, project: &str, folder: &Path) -> Result<String, CommandError> {
        let local = tauminus_pty::LocalHost::new()
            .bind(&tauminus_domain::HostRef::Local, false)
            .await
            .map_err(|_| failed("Could not identify the local checkout."))?;
        let mut hash = Sha256::new();
        hash.update(self.namespace()?);
        hash.update(project.as_bytes());
        hash.update([0]);
        hash.update(folder.as_os_str().as_encoded_bytes());
        let git = folder.join(".git");
        for path in [folder, git.as_path()] {
            let text = path
                .to_str()
                .ok_or_else(|| failed("Invalid checkout path."))?;
            let metadata = match fs::symlink_metadata(path) {
                Ok(m) => m,
                Err(e) if path == git && e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(_) => return Err(failed("Could not identify the checkout.")),
            };
            let id = if metadata.is_dir() {
                local
                    .dir_identity(text)
                    .await
                    .ok()
                    .flatten()
                    .ok_or_else(|| failed("Could not identify the checkout directory."))?
            } else if path == git && metadata.is_file() {
                let (f, id) = tauminus_pty::open_pinned_file(path)
                    .map_err(|_| failed("Could not pin the checkout's Git link."))?;
                let mut bytes = Vec::new();
                f.take(8193)
                    .read_to_end(&mut bytes)
                    .map_err(|_| failed("Could not read the checkout's Git link."))?;
                if bytes.len() > 8192 {
                    return Err(failed("Invalid Git link."));
                }
                hash.update(bytes);
                id
            } else {
                return Err(failed("Unexpected checkout or Git link type."));
            };
            hash.update(id.device.to_le_bytes());
            hash.update(id.inode.to_le_bytes());
        }
        Ok(hex_id(&hash.finalize()))
    }
}

#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManagedSettings {
    endpoint: Option<String>,
}
#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ManagedAsk {
    project_id: String,
    checkout: Option<String>,
    ttl_hours: u8,
}
#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ManagedStatus {
    Pending,
    Unverified,
    Active,
    Terminating,
}

impl From<WireStatus> for ManagedStatus {
    fn from(status: WireStatus) -> Self {
        match status {
            WireStatus::Pending => Self::Pending,
            WireStatus::Unverified => Self::Unverified,
            WireStatus::Active => Self::Active,
            WireStatus::Terminating => Self::Terminating,
        }
    }
}

#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManagedLease {
    lease_id: String,
    checkout_id: String,
    expires_at: u32,
    status: ManagedStatus,
}
impl TryFrom<Lease> for ManagedLease {
    type Error = CommandError;
    fn try_from(lease: Lease) -> Result<Self, Self::Error> {
        if !valid_id(&lease.lease_id, 16) || !valid_id(&lease.checkout_id, 32) {
            return Err(failed("Invalid managed receipt."));
        }
        Ok(Self {
            lease_id: lease.lease_id,
            checkout_id: lease.checkout_id,
            expires_at: lease
                .expires_at
                .try_into()
                .map_err(|_| failed("Invalid managed expiry."))?,
            status: lease.status.into(),
        })
    }
}
#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ManagedSsh {
    address: String,
    host_key: String,
    config_path: String,
}

#[tauri::command]
#[specta::specta]
#[allow(
    clippy::needless_pass_by_value,
    reason = "Tauri extracts command state by value."
)]
pub(crate) fn managed_machine_settings(managed: State<'_, Managed>) -> ManagedSettings {
    ManagedSettings {
        endpoint: managed.endpoint().ok().map(|url| url.to_string()),
    }
}

async fn approved_create<F>(
    managed: &Managed,
    ask: &ManagedAsk,
    resolve: impl Fn() -> F,
    consent: impl AsyncFnOnce(String) -> Result<(), CommandError>,
) -> Result<ManagedLease, CommandError>
where
    F: Future<Output = Result<PathBuf, CommandError>>,
{
    if !(1..=24).contains(&ask.ttl_hours) {
        return Err(failed("Choose an expiry of 1 to 24 hours."));
    }
    let endpoint = managed.endpoint()?;
    let folder = resolve().await?;
    let checkout_id = managed.checkout_id(&ask.project_id, &folder).await?;
    consent(format!("Create a managed VM at {endpoint} for {} for {} hours? The operator runs your code on its machines. It keeps opaque checkout, lease and VM IDs, expiry and the console public key until cleanup is confirmed. A short-lived approval receipt prevents duplicate launches.",folder.display(),ask.ttl_hours)).await?;
    let current = resolve().await?;
    if current != folder || managed.checkout_id(&ask.project_id, &current).await? != checkout_id {
        return Err(failed("The checkout changed during managed VM approval."));
    }
    let request = Request::Create {
        checkout_id: checkout_id.clone(),
        ttl_hours: ask.ttl_hours,
        approval_id: format!("{:032x}", rand::random::<u128>()),
        approved_at: now()?,
    };
    match managed.call(&request).await? {
        Reply::Lease { lease } if lease.checkout_id == checkout_id => lease.try_into(),
        _ => Err(failed("The operator returned a different checkout.")),
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn managed_machine_create<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    managed: State<'_, Managed>,
    projects: State<'_, ProjectsState>,
    ask: ManagedAsk,
) -> Result<ManagedLease, CommandError> {
    approved_create(
        &managed,
        &ask,
        || project_folder(&projects, &ask.project_id, ask.checkout.as_deref()),
        async |message| approve(app, message, "Create managed VM").await,
    )
    .await
}
#[tauri::command]
#[specta::specta]
pub(crate) async fn managed_machine_list(
    managed: State<'_, Managed>,
) -> Result<Vec<ManagedLease>, CommandError> {
    match managed.call(&Request::List).await? {
        Reply::Inventory { leases } if leases.len() <= 4 => {
            leases.into_iter().map(TryInto::try_into).collect()
        }
        _ => Err(failed("Unexpected managed inventory.")),
    }
}
#[tauri::command]
#[specta::specta]
pub(crate) async fn managed_machine_ssh(
    managed: State<'_, Managed>,
    lease_id: String,
    checkout_id: String,
) -> Result<ManagedSsh, CommandError> {
    connection(&managed, &lease_id, &checkout_id).await
}
async fn connection(
    managed: &Managed,
    lease_id: &str,
    checkout_id: &str,
) -> Result<ManagedSsh, CommandError> {
    if !valid_id(lease_id, 16) || !valid_id(checkout_id, 32) {
        return Err(failed("Invalid managed lease selection."));
    }
    let reply = managed
        .call(&Request::Ssh {
            lease_id: lease_id.to_owned(),
            checkout_id: checkout_id.to_owned(),
        })
        .await?;
    let Reply::Connection {
        lease_id: returned,
        checkout_id: checkout,
        expires_at,
        address,
        host_key,
    } = reply
    else {
        return Err(failed("Missing authoritative managed connection."));
    };
    if expires_at <= now()?
        || returned != lease_id
        || checkout != checkout_id
        || !valid_console_key(&host_key)
    {
        return Err(failed("Invalid managed console key or lease identity."));
    }
    let endpoint = managed.endpoint()?;
    let scope = hex_id(&Sha256::digest(endpoint.as_str().as_bytes()));
    let dir = managed
        .dir
        .join("pins")
        .join(scope)
        .join(checkout_id)
        .join(lease_id);
    let address = address.to_string();
    let config_path = trust::pinned_config(
        &dir,
        &format!("{lease_id}.managed.tauminus"),
        &address,
        &host_key,
        Some(lease_id),
    )?;
    Ok(ManagedSsh {
        address,
        host_key,
        config_path,
    })
}
#[tauri::command]
#[specta::specta]
pub(crate) async fn managed_machine_remove<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    managed: State<'_, Managed>,
    lease_id: String,
    checkout_id: String,
) -> Result<(), CommandError> {
    if !valid_id(&lease_id, 16) || !valid_id(&checkout_id, 32) {
        return Err(failed("Invalid managed lease selection."));
    }
    approve(
        app,
        format!(
            "Terminate managed lease {lease_id} for checkout {checkout_id} at {}?",
            managed.endpoint()?
        ),
        "Terminate managed VM",
    )
    .await?;
    match managed
        .call(&Request::Remove {
            lease_id,
            checkout_id,
        })
        .await?
    {
        Reply::Removed => Ok(()),
        _ => Err(failed("The operator did not acknowledge cleanup.")),
    }
}

#[cfg(test)]
mod tests;
