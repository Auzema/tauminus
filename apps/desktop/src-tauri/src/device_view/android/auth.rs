// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Android Emulator's client-owned JWK flow. Publish a public key in the
//! verified instance's directory, wait for its acknowledgement, sign for one
//! RPC, and remove the public key once the receiver has finished.

use super::*;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use ring::signature::KeyPair as _;
use ring::{hmac, rand::SystemRandom, signature};
use serde_json::{Value, json};
use std::io::Write as _;
use std::sync::LazyLock;
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::http::HeaderValue;

pub(super) enum Mode {
    Open { birth: u128 },
    Token(String),
    Jwt { root: PathBuf, dir: PathBuf },
}

pub(super) fn launch_id(registration: &[u8], mode: &Mode) -> String {
    static KEY: LazyLock<hmac::Key> =
        LazyLock::new(|| hmac::Key::new(hmac::HMAC_SHA256, &rand::random::<[u8; 32]>()));
    let mut digest = hmac::Context::with_key(&KEY);
    if let Mode::Open { birth } = mode {
        digest.update(b"open-emulator\0");
        digest.update(&birth.to_be_bytes());
    }
    digest.update(registration);
    B64.encode(&digest.sign().as_ref()[..16])
}

pub(super) struct Credential {
    pub(super) header: HeaderValue,
    _published: Option<PublishedKey>,
}

struct PublishedKey {
    path: PathBuf,
    contents: String,
}

impl PublishedKey {
    fn publish(dir: &Path, jwk: &Value) -> Result<Self, CommandError> {
        let contents = json!({"keys":[jwk]}).to_string();
        let nonce = rand::random::<u128>();
        let temporary = dir.join(format!("tauminus-{nonce:032x}.tmp"));
        let mut file = std::fs::File::create_new(&temporary).map_err(|_| unavailable())?;
        let written = file.write_all(contents.as_bytes());
        drop(file);
        let path = dir.join(format!("tauminus-{:032x}.jwk", rand::random::<u128>()));
        // The emulator watches .jwk files. Publish only a complete public key.
        #[cfg(target_os = "linux")]
        let publish = || std::fs::hard_link(&temporary, &path);
        #[cfg(not(target_os = "linux"))]
        let publish = || std::fs::rename(&temporary, &path);
        // The emulator's inotify watch accepts CREATE/MODIFY/DELETE but
        // not MOVED_TO. Linking the finished inode emits CREATE on the .jwk.
        if written.and_then(|()| publish()).is_err() {
            let _ = std::fs::remove_file(temporary);
            return Err(unavailable());
        }
        #[cfg(target_os = "linux")]
        if std::fs::remove_file(temporary).is_err() {
            let _ = std::fs::remove_file(path);
            return Err(unavailable());
        }
        Ok(Self { path, contents })
    }
}

impl Drop for PublishedKey {
    fn drop(&mut self) {
        use std::io::Read as _;
        if std::fs::symlink_metadata(&self.path)
            .is_ok_and(|m| m.is_file() && m.len() == self.contents.len() as u64)
            && let Ok(file) = std::fs::File::open(&self.path)
        {
            let mut bytes = Vec::new();
            if file
                .take(self.contents.len() as u64 + 1)
                .read_to_end(&mut bytes)
                .is_ok()
                && bytes == self.contents.as_bytes()
            {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

fn bearer(token: &str) -> Result<HeaderValue, CommandError> {
    let mut value = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| unavailable())?;
    value.set_sensitive(true);
    Ok(value)
}

pub(super) async fn credential(
    mode: &Mode,
    method: &str,
) -> Result<Option<Credential>, CommandError> {
    let (root, dir) = match mode {
        Mode::Open { .. } => return Ok(None),
        Mode::Jwt { root, dir } => (root, dir),
        Mode::Token(token) => {
            return Ok(Some(Credential {
                header: bearer(token)?,
                _published: None,
            }));
        }
    };
    let resolved_root = tokio::fs::canonicalize(root)
        .await
        .map_err(|_| unavailable())?;
    let resolved = tokio::fs::canonicalize(dir)
        .await
        .map_err(|_| unavailable())?;
    if resolved != resolved_root.join(dir.strip_prefix(root).map_err(|_| unavailable())?) {
        return Err(unavailable());
    }
    let rng = SystemRandom::new();
    let algorithm = &signature::ECDSA_P256_SHA256_FIXED_SIGNING;
    let private =
        signature::EcdsaKeyPair::generate_pkcs8(algorithm, &rng).map_err(|_| unavailable())?;
    let signer = signature::EcdsaKeyPair::from_pkcs8(algorithm, private.as_ref(), &rng)
        .map_err(|_| unavailable())?;
    let public = signer.public_key().as_ref();
    let kid = B64.encode(rand::random::<u32>().to_be_bytes());
    let jwk = json!({"kty":"EC","crv":"P-256","alg":"ES256","use":"sig","key_ops":["verify"],
        "x":B64.encode(&public[1..33]),"y":B64.encode(&public[33..65]),"kid":kid});
    let published = PublishedKey::publish(&resolved, &jwk)?;
    let active = resolved.join("active.jwk");
    let acknowledgement = async {
        loop {
            if acknowledged(&active, &jwk).await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(2), acknowledgement)
        .await
        .map_err(|_| unavailable())?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| unavailable())?
        .as_secs();
    let header = B64.encode(json!({"alg":"ES256","kid":kid}).to_string());
    let claims =
        B64.encode(json!({"iss":"tauminus","aud":[method],"iat":now,"exp":now+60}).to_string());
    let signing_input = format!("{header}.{claims}");
    let sig = signer
        .sign(&rng, signing_input.as_bytes())
        .map_err(|_| unavailable())?;
    Ok(Some(Credential {
        header: bearer(&format!("{signing_input}.{}", B64.encode(sig.as_ref())))?,
        _published: Some(published),
    }))
}

async fn acknowledged(active: &Path, ours: &Value) -> bool {
    if !tokio::fs::symlink_metadata(active)
        .await
        .is_ok_and(|m| m.is_file() && m.len() <= AD_LIMIT)
    {
        return false;
    }
    let Ok(file) = tokio::fs::File::open(active).await else {
        return false;
    };
    let mut bytes = Vec::new();
    if file
        .take(AD_LIMIT + 1)
        .read_to_end(&mut bytes)
        .await
        .is_err()
        || bytes.len() as u64 > AD_LIMIT
    {
        return false;
    }
    let Ok(set) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    set["keys"].as_array().is_some_and(|keys| {
        keys.iter().any(|k| {
            ["kid", "kty", "crv", "alg", "x", "y"]
                .iter()
                .all(|f| k[*f] == ours[*f])
        })
    })
}
