// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The vault over IPC. Secrets go in and never come back out: the view
//! sends a password or a key to store, and gets back only whether one is
//! stored. Every secret is moved into a wiped buffer as soon as it arrives.

#[cfg(target_os = "linux")]
pub(crate) mod idle_policy;
pub(crate) mod key_export;

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::ports::Secret;
use tauminus_app::vault::{
    IdentityInput, IdentitySummary, KeychainState, MAX_SECRET, PresenceError, SecretRefs, Vault,
    VaultError, VaultStatus,
};
use tauminus_domain::SecretSlot;
use tauri::{Manager as _, State};

use crate::ipc::{CommandError, ErrorCode};

impl From<VaultError> for CommandError {
    fn from(error: VaultError) -> Self {
        let code = match &error {
            VaultError::Locked => ErrorCode::VaultLocked,
            VaultError::WrongKey
            | VaultError::WrongPasswordAttempts(_)
            | VaultError::PasswordCooldown => ErrorCode::WrongPassword,
            VaultError::Missing | VaultError::NoSuchIdentity(_) => ErrorCode::NotFound,
            VaultError::Exists | VaultError::Invalid(_) | VaultError::DeviceOnly => {
                ErrorCode::InvalidArgument
            }
            VaultError::KeychainUnavailable(_)
            | VaultError::Presence(PresenceError::Unavailable(_)) => ErrorCode::Unavailable,
            VaultError::Corrupt(_) | VaultError::Io(_) | VaultError::Conflict => {
                ErrorCode::StoreFailed
            }
            VaultError::Presence(PresenceError::Cancelled | PresenceError::TimedOut) => {
                ErrorCode::Cancelled
            }
            VaultError::Presence(PresenceError::Denied) => ErrorCode::AuthFailed,
        };
        Self::new(code, error.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub(crate) enum KeychainSpec {
    Unavailable {
        reason: String,
    },
    Off,
    /// With `presence`, the OS confirms the user is present before the
    /// keychain's key is used.
    On {
        presence: bool,
    },
}

/// The OS's presence check: what it is called, and why it cannot run
/// here, when it cannot.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PresenceSpec {
    pub(crate) name: String,
    pub(crate) unavailable: Option<String>,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VaultStatusSpec {
    pub(crate) exists: bool,
    pub(crate) unlocked: bool,
    pub(crate) keychain: KeychainSpec,
    pub(crate) presence: PresenceSpec,
    /// Minutes unused before the vault locks itself.
    pub(crate) idle_minutes: u32,
    /// Maximum idle minutes allowed by the system administrator.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) idle_limit_minutes: Option<u32>,
}

impl From<VaultStatus> for VaultStatusSpec {
    fn from(status: VaultStatus) -> Self {
        Self {
            exists: status.exists,
            unlocked: status.unlocked,
            keychain: match status.keychain {
                KeychainState::Unavailable(reason) => KeychainSpec::Unavailable { reason },
                KeychainState::Off => KeychainSpec::Off,
                KeychainState::On { presence } => KeychainSpec::On { presence },
            },
            presence: PresenceSpec {
                name: status.presence.name,
                unavailable: status.presence.available.err(),
            },
            idle_minutes: u32::try_from(status.idle.as_secs() / 60).unwrap_or(u32::MAX),
            idle_limit_minutes: status
                .idle_limit
                .map(|limit| u32::try_from(limit.as_secs() / 60).unwrap_or(u32::MAX)),
        }
    }
}

/// An identity as the view sees it: no secret, only whether one is stored.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "four independent facts the view shows, not a state machine"
)]
pub(crate) struct IdentityView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) user: Option<String>,
    pub(crate) has_password: bool,
    pub(crate) has_key: bool,
    pub(crate) public_key: Option<String>,
    pub(crate) certificate_validity: Option<[String; 2]>,
    /// This device shares it through sync.
    pub(crate) sync: bool,
    /// It held an agent token copied to a host: it stays on this device, and
    /// sharing through sync cannot be turned on.
    pub(crate) device_only: bool,
    /// Where a password manager holds a secret: names only.
    pub(crate) references: crate::secrets::SecretRefsView,
}

impl From<IdentitySummary> for IdentityView {
    fn from(summary: IdentitySummary) -> Self {
        let certificate_validity = summary
            .public_key
            .as_deref()
            .zip(summary.certificate.as_deref())
            .and_then(|(key, line)| tauminus_ssh::certificate_for(key, line).ok())
            .map(|cert| {
                [
                    cert.valid_after().to_string(),
                    cert.valid_before().to_string(),
                ]
            });
        Self {
            certificate_validity,
            id: summary.id,
            name: summary.name,
            user: summary.user,
            has_password: summary.has_password,
            has_key: summary.has_key,
            public_key: summary.public_key,
            sync: summary.sync,
            device_only: summary.device_only,
            references: summary.references.into(),
        }
    }
}

/// A key Tauminus generates for an identity.
#[derive(Debug, Clone, Copy, Deserialize, Type)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum KeyKindSpec {
    Ed25519,
    EcdsaP256,
    EcdsaP384,
    EcdsaP521,
    Rsa3072,
    Rsa4096,
}

impl From<KeyKindSpec> for tauminus_domain::KeyKind {
    fn from(kind: KeyKindSpec) -> Self {
        match kind {
            KeyKindSpec::Ed25519 => Self::Ed25519,
            KeyKindSpec::EcdsaP256 => Self::EcdsaP256,
            KeyKindSpec::EcdsaP384 => Self::EcdsaP384,
            KeyKindSpec::EcdsaP521 => Self::EcdsaP521,
            KeyKindSpec::Rsa3072 => Self::Rsa3072,
            KeyKindSpec::Rsa4096 => Self::Rsa4096,
        }
    }
}

/// An edit. Secrets are write-only: leave one out to keep it, send "" to
/// remove it. `generate` makes a new key in place of `private_key`.
#[derive(Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IdentityEdit {
    #[serde(default)]
    pub(crate) id: Option<String>,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) user: Option<String>,
    #[serde(default)]
    pub(crate) password: Option<String>,
    #[serde(default)]
    pub(crate) private_key: Option<String>,
    #[serde(default)]
    pub(crate) certificate: Option<String>,
    #[serde(default)]
    pub(crate) passphrase: Option<String>,
    #[serde(default)]
    pub(crate) generate: Option<KeyKindSpec>,
    /// Whether this device shares it through sync; left out keeps it.
    #[serde(default)]
    pub(crate) sync: Option<bool>,
    /// Where a password manager holds a secret; left out keeps them. A new
    /// one is read only once the user allows it in a system dialog.
    #[serde(default)]
    pub(crate) references: Option<crate::secrets::SecretRefsSpec>,
}

impl std::fmt::Debug for IdentityEdit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdentityEdit")
            .field("id", &self.id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

fn secret(text: String) -> Secret {
    Secret::new(text)
}

/// The user's yes to each reference `next` adds to identity `id`, asked
/// in the system's own dialog. Checked first, so nothing unusable is
/// put to the user. Returns the references the yes was against, for the
/// save to hold to.
async fn allowed(
    vault: &Vault,
    consent: &dyn crate::secrets::ReferenceConsent,
    id: Option<&str>,
    name: &str,
    next: &SecretRefs,
    sync: Option<bool>,
) -> Result<SecretRefs, CommandError> {
    let invalid = |e: &str| CommandError::new(ErrorCode::InvalidArgument, e);
    // The name goes into the dialog: nothing in it may draw a line of its
    // own or change how the rest reads.
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > 128
        || tauminus_cli::shown(name, 128) != name
        || name.contains(['\u{2028}', '\u{2029}'])
    {
        return Err(invalid(
            "a name that reads a password manager holds no control, format or line-breaking characters",
        ));
    }
    for slot in [
        SecretSlot::Password,
        SecretSlot::PrivateKey,
        SecretSlot::Passphrase,
    ] {
        if let Some(reference) = next.get(slot) {
            reference.check(slot).map_err(|e| invalid(&e.to_string()))?;
        }
    }
    let (before, shared) = match id {
        Some(id) => vault
            .peek(id)
            .await?
            .map(|summary| (summary.references, summary.sync))
            .unwrap_or_default(),
        None => (SecretRefs::default(), false),
    };
    // Shared as it stands, unless this edit turns sharing off.
    if sync.unwrap_or(shared) && !next.is_empty() {
        return Err(invalid(
            "an identity that reads a password manager is not shared through sync",
        ));
    }
    let added = crate::secrets::added(&before, next);
    if added.is_empty()
        || consent
            .approve(crate::secrets::question(name, &added))
            .await
    {
        Ok(before)
    } else {
        Err(CommandError::new(
            ErrorCode::Cancelled,
            "reading the password manager was not allowed",
        ))
    }
}

/// One known host key, with public metadata and an opaque token for owned records.
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct KnownHostView {
    host: String,
    algorithm: String,
    fingerprint: String,
    source: String,
    status: String,
    line: u32,
    #[serde(rename = "lineDigest")]
    token: Option<String>,
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn known_hosts_list(
    store: State<'_, tauminus_ssh::HostKeyStore>,
) -> Result<Vec<KnownHostView>, CommandError> {
    let rows = store
        .records()
        .await
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))?;
    Ok(rows
        .into_iter()
        .map(|r| KnownHostView {
            host: r.host,
            algorithm: r.algorithm,
            fingerprint: r.fingerprint,
            source: r.source,
            status: r.status,
            line: r.line,
            token: r.token,
        })
        .collect())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn known_host_remove(
    store: State<'_, tauminus_ssh::HostKeyStore>,
    line: u32,
    token: String,
) -> Result<(), CommandError> {
    store
        .remove_record(line, &token)
        .await
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))
}

pub(crate) fn idle_duration(book: &tauminus_app::settings::SettingsBook) -> Duration {
    match book.get("vault.idleMinutes", None) {
        Ok((tauminus_domain::settings::Value::Int(minutes), _)) => u64::try_from(minutes)
            .ok()
            .map_or(tauminus_app::vault::DEFAULT_IDLE, Duration::from_mins),
        _ => tauminus_app::vault::DEFAULT_IDLE,
    }
}

type VaultState<'a> = State<'a, Arc<Vault>>;

#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_status(vault: VaultState<'_>) -> Result<VaultStatusSpec, CommandError> {
    Ok(vault.status().await.into())
}

/// Creates the vault with a master password of at least 8 characters.
#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_create(
    vault: VaultState<'_>,
    password: String,
) -> Result<(), CommandError> {
    Ok(vault.create(secret(password)).await?)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_unlock(
    vault: VaultState<'_>,
    password: String,
) -> Result<(), CommandError> {
    Ok(vault.unlock(secret(password)).await?)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_unlock_keychain(vault: VaultState<'_>) -> Result<(), CommandError> {
    Ok(vault.unlock_with_keychain().await?)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_lock(vault: VaultState<'_>) -> Result<(), CommandError> {
    vault.lock().await;
    Ok(())
}

/// Counts as activity for the idle timer.
#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_touch(vault: VaultState<'_>) -> Result<(), CommandError> {
    vault.touch().await;
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_set_idle(
    vault: VaultState<'_>,
    minutes: u32,
) -> Result<(), CommandError> {
    Ok(vault
        .set_idle(Duration::from_secs(u64::from(minutes) * 60))
        .await?)
}

/// Replaces the master password; the current one is asked again. Returns
/// why the keychain was turned off, if it refused its new key: the password
/// changed all the same.
#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_change_password(
    vault: VaultState<'_>,
    current: String,
    next: String,
) -> Result<Option<String>, CommandError> {
    Ok(vault.change_password(secret(current), secret(next)).await?)
}

/// Makes unlocking with the keychain ask the OS to confirm the user is
/// present (Touch ID, Windows Hello, polkit), or stop asking. The OS asks
/// once now, either way; the check runs here, not in the view.
#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_set_presence(
    vault: VaultState<'_>,
    on: bool,
) -> Result<(), CommandError> {
    Ok(vault.set_presence(on).await?)
}

/// Lets the OS keychain unlock the vault, or stops it. Turning it on takes
/// the master password again.
#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_set_keychain(
    vault: VaultState<'_>,
    on: bool,
    password: Option<String>,
) -> Result<(), CommandError> {
    Ok(vault.set_keychain(on, password.map(secret)).await?)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn identities_list(
    vault: VaultState<'_>,
    import: State<'_, crate::import::csv_preview::CsvImport>,
    preview_token: Option<u32>,
) -> Result<Vec<IdentityView>, CommandError> {
    let identities = match preview_token {
        Some(token) => import.identities(token, &vault).await?,
        None => vault.identities().await?,
    };
    Ok(identities.into_iter().map(IdentityView::from).collect())
}

/// Refuses an edit that keeps a secret both in the vault and in a password
/// manager, or shares a password-manager identity through sync. The three
/// flags say whether a password, private key and passphrase were typed.
fn refuse_mixed_sources(
    next: &SecretRefs,
    [password, private_key, passphrase]: [bool; 3],
    generate: bool,
    sync: Option<bool>,
) -> Result<(), CommandError> {
    let both = (password && next.password.is_some())
        || ((private_key || generate) && next.private_key.is_some())
        || (passphrase && next.passphrase.is_some());
    if both {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "a secret is kept in the vault or in a password manager, not both",
        ));
    }
    if sync == Some(true) && !next.is_empty() {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "an identity that reads a password manager is not shared through sync",
        ));
    }
    Ok(())
}

/// Adds or edits an identity. Returns its id.
#[tauri::command]
#[specta::specta]
pub(crate) async fn identity_save(
    vault: VaultState<'_>,
    gate: State<'_, crate::sync::Gate>,
    hosts: State<'_, crate::hosts::Hosts>,
    consent: State<'_, crate::secrets::Consent>,
    identity: IdentityEdit,
) -> Result<String, CommandError> {
    // Into wiped buffers first, so every return below wipes them.
    let IdentityEdit {
        id,
        name,
        user,
        password,
        private_key,
        passphrase,
        generate,
        certificate,
        sync,
        references,
    } = identity;
    let references: Option<SecretRefs> = references.map(Into::into);
    // What the save would refuse is refused before the user is asked.
    if let Some(next) = &references {
        let typed = [&password, &private_key, &passphrase]
            .map(|given| given.as_ref().is_some_and(|s| !s.is_empty()));
        refuse_mixed_sources(next, typed, generate.is_some(), sync)?;
    }
    let references_seen = match &references {
        Some(next) => {
            let consent = consent.inner().as_ref();
            Some(allowed(&vault, consent, id.as_deref(), &name, next, sync).await?)
        }
        None => None,
    };
    let password = password.map(secret);
    let mut private_key = private_key.map(secret);
    let mut passphrase = passphrase.map(secret);
    let mut generated = None;
    if generate.is_some() && private_key.as_ref().is_some_and(|k| k.is_empty()) {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "a key cannot be generated and removed at once",
        ));
    }
    if let Some(kind) = generate {
        // The comment names the identity, as ssh-keygen names user@host.
        let comment: String = name
            .chars()
            .filter(|c| c.is_ascii_graphic() && *c != '\'')
            .take(64)
            .collect();
        let key = tauri::async_runtime::spawn_blocking(move || {
            tauminus_ssh::generate_key(kind.into(), &format!("tauminus-{comment}"))
        })
        .await
        .map_err(|e| CommandError::new(ErrorCode::Internal, e.to_string()))?
        .map_err(|e| CommandError::new(ErrorCode::Internal, e))?;
        private_key = Some(Secret::new(key.private_key.to_string()));
        // A generated key has no passphrase: the vault encrypts it.
        passphrase = Some(Secret::new(String::new()));
        generated = Some(key.public_key);
    }
    let public_key = match &private_key {
        // Already known; decoding the new key again would only cost time.
        _ if generated.is_some() => generated,
        Some(pem) if !pem.is_empty() => {
            // Bounded before decoding: the key's own KDF runs on decode.
            if pem.len() > MAX_SECRET {
                return Err(CommandError::new(
                    ErrorCode::InvalidArgument,
                    "the private key is over 16 KiB",
                ));
            }
            let pem = pem.clone();
            let passphrase = passphrase.clone();
            let line = tauri::async_runtime::spawn_blocking(move || {
                public_key_of(&pem, passphrase.as_deref().map(String::as_str))
            })
            .await
            .map_err(|e| CommandError::new(ErrorCode::Internal, e.to_string()))??;
            Some(line)
        }
        _ => None,
    };
    if let Some(line) = certificate.as_deref() {
        let key = public_key.as_deref().ok_or_else(|| {
            CommandError::new(
                ErrorCode::InvalidArgument,
                "Import the matching private key with the certificate",
            )
        })?;
        tauminus_ssh::certificate_for(key, line)
            .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e))?;
    }
    let input = IdentityInput {
        certificate,
        id,
        name,
        user,
        password,
        private_key,
        passphrase,
        public_key,
        sync,
        references,
        references_seen,
    };
    let (id, before, after) = vault.save_identity_printed(input).await?;
    gate.identities_edited(&hosts, &before, &after).await;
    Ok(id)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn identity_delete<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    id: String,
    mut expected_hosts: Vec<(String, String)>,
) -> Result<(), CommandError> {
    // Keep both source locks until the vault worker commits, even if the
    // webview closes after the command starts.
    tauri::async_runtime::spawn(async move {
        let hosts = app.state::<crate::hosts::Hosts>();
        let book = hosts.book()?;
        let settings = app.state::<crate::settings::Settings>();
        let vault = app.state::<Arc<Vault>>();
        let (before, after) = {
            let (inventory, _host_writers) = book.reading_saved().await?;
            let mut settings_guard = None;
            let mut actual = Vec::new();
            for host in inventory
                .hosts()
                .filter(|host| host.protocol != tauminus_domain::Protocol::Telnet)
            {
                let mut assigned = inventory
                    .identity(&host.id)
                    .map_err(|err| CommandError::new(ErrorCode::StoreFailed, err.to_string()))?;
                if assigned.is_none() {
                    if settings_guard.is_none() {
                        settings_guard = Some(settings.book()?.hold_saved_settings().await?);
                    }
                    assigned = book.link_settings(&host.id).identity;
                }
                if assigned.as_ref().is_some_and(|value| value.as_str() == id) {
                    actual.push((host.id.as_str().to_owned(), host.label.as_str().to_owned()));
                }
            }
            actual.sort_unstable();
            expected_hosts.sort_unstable();
            if actual != expected_hosts {
                return Err(CommandError::new(
                    ErrorCode::NeedsReview,
                    "Host assignments changed. Review the updated list before confirming deletion.",
                ));
            }
            vault.delete_identity_printed(id).await?
        };
        app.state::<crate::sync::Gate>()
            .identities_edited(&hosts, &before, &after)
            .await;
        Ok(())
    })
    .await
    .map_err(|err| CommandError::new(ErrorCode::StoreFailed, err.to_string()))?
}

/// The `authorized_keys` line of an OpenSSH private key, which must decode
/// with `passphrase` so a typo is caught when saving, not when connecting.
fn public_key_of(pem: &str, passphrase: Option<&str>) -> Result<String, CommandError> {
    let invalid = |e: &dyn std::fmt::Display| {
        CommandError::new(
            ErrorCode::InvalidArgument,
            format!("the private key does not open: {e}"),
        )
    };
    let passphrase = passphrase.filter(|p| !p.is_empty());
    tauminus_ssh::public_key_line(pem, passphrase).map_err(|e| invalid(&e))
}

#[cfg(test)]
mod tests;
