// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Consent and local checkout identity live on the desktop. The operator receives an opaque
//! checkout identifier and a short-lived approval, never the directory, code, or cloud profile.
use super::machines::{approve, project_folder, trust};
use crate::{
    ipc::{CommandError, ErrorCode},
    projects::ProjectsState,
};
use reqwest::{Client, Url, redirect::Policy};
use rustls_platform_verifier::BuilderVerifierExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use specta::Type;
use std::{
    fs,
    io::Write as _,
    net::IpAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tauminus_cloud::managed::{
    ENDPOINT, Lease, ManagedStatus, Reply, Request, hex_id, valid_console_key, valid_id,
};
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
    tokens: std::collections::HashMap<String, String>,
}
impl Managed {
    pub(crate) fn configured(dir: PathBuf) -> Self {
        Self {
            dir,
            endpoint: std::env::var_os("TAUMINUS_MANAGED_ENDPOINT")
                .map(|value| value.into_string().unwrap_or_default()),
            #[cfg(test)]
            tokens: std::collections::HashMap::new(),
        }
    }
    fn parse_endpoint(input: &str) -> Result<Url, CommandError> {
        if input.len() > 2048 {
            return Err(failed("The managed service endpoint is too long."));
        }
        let mut url = Url::parse(input).map_err(|_| failed("Invalid managed service endpoint."))?;
        let loopback = url
            .host_str()
            .and_then(|h| h.trim_matches(['[', ']']).parse::<IpAddr>().ok())
            .is_some_and(|ip| ip.is_loopback());
        if !url.has_host()
            || (url.scheme() != "https" && !(url.scheme() == "http" && loopback))
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(failed(
                "Use an HTTPS operator endpoint or an HTTP loopback fixture.",
            ));
        }
        let path = format!("{}{}", url.path().trim_end_matches('/'), ENDPOINT);
        url.set_path(&path);
        Ok(url)
    }
    fn selection(&self) -> Result<Option<String>, CommandError> {
        use std::io::Read as _;
        let mut bytes = Vec::new();
        match fs::File::open(self.dir.join("endpoint.json")) {
            Ok(f) => {
                f.take(16_385)
                    .read_to_end(&mut bytes)
                    .map_err(|_| failed("Could not read managed endpoint settings."))?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(self.endpoint.clone()),
            Err(_) => return Err(failed("Could not read managed endpoint settings.")),
        }
        if bytes.len() > 16_384 {
            return Err(failed("Invalid managed endpoint settings."));
        }
        serde_json::from_slice(&bytes).map_err(|_| failed("Invalid managed endpoint settings."))
    }

    fn settings(&self) -> Result<ManagedSettings, CommandError> {
        let endpoint = self.selection()?;
        if let Some(value) = &endpoint {
            Self::parse_endpoint(value)?;
        }
        Ok(ManagedSettings { endpoint })
    }

    fn save_selection(&self, endpoint: Option<String>) -> Result<ManagedSettings, CommandError> {
        let endpoint = endpoint.map(|v| v.trim().to_owned());
        if let Some(value) = &endpoint {
            Self::parse_endpoint(value)?;
        }
        self.create_settings_dir()?;
        let mut stage = tempfile::NamedTempFile::new_in(&self.dir)
            .map_err(|_| failed("Could not save managed endpoint settings."))?;
        serde_json::to_writer(&mut stage, &endpoint)
            .map_err(|_| failed("Could not write managed endpoint settings."))?;
        stage
            .as_file()
            .sync_all()
            .map_err(|_| failed("Could not sync managed endpoint settings."))?;
        stage
            .persist(self.dir.join("endpoint.json"))
            .map_err(|_| failed("Could not publish managed endpoint settings."))?;
        tauminus_pty::transfer_recovery::sync_directory(&self.dir)
            .map_err(|_| failed("Could not sync managed endpoint settings."))?;
        Ok(ManagedSettings { endpoint })
    }
    fn endpoint(&self) -> Result<Url, CommandError> {
        Self::parse_endpoint(
            &self
                .selection()?
                .ok_or_else(|| failed("Configure a managed service endpoint."))?,
        )
    }

    fn credential_name(endpoint: &Url) -> String {
        format!(
            "managed-vm-{}",
            hex_id(&Sha256::digest(endpoint.as_str().as_bytes()))
        )
    }

    async fn credential(
        &self,
        endpoint: &Url,
    ) -> Result<zeroize::Zeroizing<Vec<u8>>, CommandError> {
        let name = Self::credential_name(endpoint);
        #[cfg(test)]
        if let Some(token) = self.tokens.get(&name) {
            return Ok(zeroize::Zeroizing::new(token.as_bytes().to_vec()));
        }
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
        self.call_at(self.endpoint()?, request).await
    }
    async fn call_at(&self, endpoint: Url, request: &Request) -> Result<Reply, CommandError> {
        let credential = self.credential(&endpoint).await?;
        let token = std::str::from_utf8(&credential)
            .ok()
            .filter(|s| s.len() >= 32 && s.len() <= 256 && s.bytes().all(|b| b.is_ascii_graphic()))
            .ok_or_else(|| failed("Invalid managed account credential."))?;
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let tls = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .and_then(BuilderVerifierExt::with_platform_verifier)
            .map_err(|_| failed("Could not configure operator TLS."))?
            .with_no_client_auth();
        let client = Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .tls_backend_preconfigured(tls)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(300))
            .build()
            .map_err(|_| failed("Could not configure the managed service client."))?;
        let mut response=client.post(endpoint).bearer_auth(token).json(request).send().await.map_err(|_|failed("The managed service did not confirm the request. Check its inventory before retrying."))?;
        let status = response.status();
        if !status.is_success() {
            return Err(failed(format!(
                "The managed service refused or could not confirm the request (HTTP {}).",
                status.as_u16()
            )));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| failed("Incomplete managed service reply."))?
        {
            if chunk.len() > 32768 - bytes.len() {
                return Err(failed("The managed service reply is too large."));
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| failed("Unexpected managed service reply."))
    }
    fn create_settings_dir(&self) -> Result<(), CommandError> {
        let mut dir = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            dir.mode(0o700);
        }
        dir.recursive(true)
            .create(&self.dir)
            .map_err(|_| failed("Could not open the managed settings directory."))
    }

    fn namespace(&self) -> Result<Vec<u8>, CommandError> {
        let path = self.dir.join("installation");
        if !path.exists() {
            self.create_settings_dir()?;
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
        let mut hash = Sha256::new();
        hash.update(self.namespace()?);
        hash.update(project.as_bytes());
        hash.update([0]);
        hash.update(folder.as_os_str().as_encoded_bytes());
        super::checkout::hash_identity(folder, &mut hash).await?;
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
            status: lease.status,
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
pub(crate) fn managed_machine_settings(
    managed: State<'_, Managed>,
) -> Result<ManagedSettings, CommandError> {
    managed.settings()
}

#[tauri::command]
#[specta::specta]
#[allow(
    clippy::needless_pass_by_value,
    reason = "Tauri extracts command state by value."
)]
pub(crate) fn managed_machine_set_endpoint(
    managed: State<'_, Managed>,
    endpoint: Option<String>,
) -> Result<ManagedSettings, CommandError> {
    managed.save_selection(endpoint)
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
    match managed.call_at(endpoint, &request).await? {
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
    let endpoint = managed.endpoint()?;
    let reply = managed
        .call_at(
            endpoint.clone(),
            &Request::Ssh {
                lease_id: lease_id.to_owned(),
                checkout_id: checkout_id.to_owned(),
            },
        )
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
    let endpoint = managed.endpoint()?;
    approve(
        app,
        format!("Terminate managed lease {lease_id} for checkout {checkout_id} at {endpoint}?"),
        "Terminate managed VM",
    )
    .await?;
    match managed
        .call_at(
            endpoint,
            &Request::Remove {
                lease_id,
                checkout_id,
            },
        )
        .await?
    {
        Reply::Removed => Ok(()),
        _ => Err(failed("The operator did not acknowledge cleanup.")),
    }
}

#[cfg(test)]
mod tests;
