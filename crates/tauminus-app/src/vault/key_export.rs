// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Identity, Secret, Used, Vault, VaultError};
use sha2::{Digest, Sha256};
use tokio::sync::watch;

/// A single authenticated export. Only Rust can create or consume it.
pub struct PrivateKeyExport {
    authenticated_at: Used,
    session: u64,
    id: String,
    revision: watch::Receiver<u64>,
    digest: [u8; 32],
}

impl PrivateKeyExport {
    /// The authenticated record to name in the native confirmation.
    pub fn identity_id(&self) -> &str {
        &self.id
    }
}

impl std::fmt::Debug for PrivateKeyExport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivateKeyExport").finish_non_exhaustive()
    }
}

fn local_key(identity: &Identity) -> Result<&Secret, VaultError> {
    identity
        .private_key
        .as_ref()
        .filter(|key| !key.is_empty() && identity.references.private_key.is_none())
        .ok_or_else(|| {
            VaultError::Invalid(
                "This identity has no private key stored in the personal vault.".into(),
            )
        })
}

impl Vault {
    /// Proves the current master password against the stored key. References
    /// to an external password manager never authorize reading that manager.
    pub async fn authorize_private_key_export(
        &self,
        id: String,
        name: &str,
        public_key: Option<&str>,
        password: Secret,
    ) -> Result<PrivateKeyExport, VaultError> {
        if id.is_empty() || id.len() > super::MAX_ID || password.len() > 1024 {
            return Err(VaultError::Invalid(
                "Invalid identity or master password length.".into(),
            ));
        }
        let session = self.session().await.ok_or(VaultError::Locked)?;
        let revision = self.identities.subscribe(&id);
        let admission = std::sync::Arc::new(self.admit_derivation().await);
        let authenticated = self.open_with_password(password, &admission).await?;
        drop(admission);
        let digest = {
            let identity = authenticated
                .identity(&id)?
                .ok_or_else(|| VaultError::NoSuchIdentity(id.clone()))?;
            if identity.name != name || identity.public_key.as_deref() != public_key {
                return Err(VaultError::Conflict);
            }
            Sha256::digest(local_key(&identity)?.as_bytes()).into()
        };
        drop(authenticated);
        if self.session().await != Some(session) || revision.has_changed().unwrap_or(true) {
            return Err(VaultError::Conflict);
        }
        Ok(PrivateKeyExport {
            authenticated_at: Used::now(),
            session,
            id,
            revision,
            digest,
        })
    }

    /// Consumes the approval after the native dialog. The final identity check
    /// and the write hold the same open vault, so a concurrent edit or lock
    /// cannot substitute a key between them.
    pub async fn export_private_key(
        &self,
        approval: PrivateKeyExport,
        write: impl FnOnce(&[u8]) -> Result<(), VaultError> + Send + 'static,
    ) -> Result<(), VaultError> {
        let mut state = std::sync::Arc::clone(&self.state).lock_owned().await;
        state.expire();
        if state.open.is_none() {
            return Err(VaultError::Locked);
        }
        if state.sessions != approval.session || approval.revision.has_changed().unwrap_or(true) {
            return Err(VaultError::Conflict);
        }
        tokio::spawn(async move {
            Self::work_on_open(state, true, move |open| {
                let identity = open
                    .identity(&approval.id)?
                    .ok_or(VaultError::NoSuchIdentity(approval.id))?;
                let key = local_key(&identity)?;
                if <[u8; 32]>::from(Sha256::digest(key.as_bytes())) != approval.digest {
                    return Err(VaultError::Conflict.into());
                }
                Ok(open.while_current(Box::new(|| {
                    // Waiting for another vault writer counts against approval.
                    if approval.authenticated_at.elapsed() >= std::time::Duration::from_mins(5) {
                        return Err(VaultError::Invalid(
                            "Export confirmation expired. Enter the master password again.".into(),
                        ));
                    }
                    write(key.as_bytes())
                }))?)
            })
            .await
        })
        .await
        .map_err(|_| VaultError::Io("The private key export worker stopped.".into()))?
    }
}
