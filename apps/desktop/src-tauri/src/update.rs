// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Updates (ADR 0033): the release's `latest.json`, over HTTPS, names a
//! newer version and its bundle; the bundle installs only when its
//! minisign signature checks against the key in `tauri.conf.json`, and
//! only when the user asks. Installing and restarting are two separate
//! steps: `update_install` downloads and verifies the bundle (installing on
//! macOS/Linux without restarting, and persisting a staged verified bundle
//! on Windows so the Windows installer cannot exit the running app before
//! confirmation), `update_postpone` marks a staged bundle to be applied on
//! the next start (reverified offline before launch), and `update_restart`
//! launches the staged installer or restarts only when the user confirms.
//! The webview reaches the updater only through these commands.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use minisign_verify::{PublicKey, Signature};
use serde::{Deserialize, Serialize};
use specta::Type;
use tauri::State;
use tauri::ipc::Channel;
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::ipc::{CommandError, ErrorCode};

/// Characters of release notes shown; the release page has the rest.
const MAX_NOTES: usize = 4000;
/// Characters of a version or date shown.
const MAX_FIELD: usize = 64;
/// How long asking for `latest.json` may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a download may go without a byte before it is given up.
const STALL: Duration = Duration::from_secs(60);
/// How often the download is looked at for a stall.
const WATCH: Duration = Duration::from_secs(5);
/// On Windows, `Update::install` launches the NSIS/MSI installer and exits the
/// running process immediately. Stage the verified bytes until `update_restart`
/// (or next start after `update_postpone`) so Download and Later never
/// interrupt running sessions.
const STAGE_INSTALL_UNTIL_RESTART: bool = cfg!(target_os = "windows");

const STAGED_MANIFEST_FILE: &str = "staged.json";
const STAGED_BUNDLE_FILE: &str = "staged.bin";

static BUNDLE_NONCE: AtomicU64 = AtomicU64::new(1);

fn default_bundle_file() -> String {
    STAGED_BUNDLE_FILE.to_owned()
}

fn next_bundle_filename(version: &str) -> String {
    let safe_ver: String = version
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(32)
        .collect();
    let nonce = BUNDLE_NONCE.fetch_add(1, Ordering::Relaxed);
    format!("staged-{safe_ver}-{}-{nonce}.bin", std::process::id())
}

#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "only the exact lowercase names this module writes are accepted"
)]
fn is_valid_bundle_filename(name: &str) -> bool {
    if name == STAGED_BUNDLE_FILE {
        return true;
    }
    name.starts_with("staged-")
        && name.ends_with(".bin")
        && name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
        && !name.contains("..")
}

fn safe_bundle_path(dir: &Path, bundle_file: &str) -> Option<PathBuf> {
    if !is_valid_bundle_filename(bundle_file) {
        return None;
    }
    let rel = Path::new(bundle_file);
    let mut comps = rel.components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Some(dir.join(rel)),
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
enum InstallerKind {
    #[serde(rename = "update.exe")]
    Exe,
    #[serde(rename = "update.msi")]
    Msi,
}

impl InstallerKind {
    fn from_url(url: &tauri::Url) -> Self {
        if url.path().to_ascii_lowercase().ends_with(".msi") {
            Self::Msi
        } else {
            Self::Exe
        }
    }
}

impl TryFrom<String> for InstallerKind {
    type Error = &'static str;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        match value.as_str() {
            "update.exe" => Ok(Self::Exe),
            "update.msi" => Ok(Self::Msi),
            // Older manifests stored the download URL. Keep only its installer kind.
            url => tauri::Url::parse(url)
                .map(|url| Self::from_url(&url))
                .map_err(|_| "invalid staged installer kind"),
        }
    }
}

/// Persisted metadata needed to reverify and apply a postponed staged update
/// offline on the next launch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StagedManifest {
    pub(crate) version: String,
    pub(crate) current_version: String,
    pub(crate) target: String,
    pub(crate) signature: String,
    // Older releases require this key and select the installer by its filename suffix.
    #[serde(rename = "downloadUrl")]
    installer_kind: InstallerKind,
    pub(crate) postponed: bool,
    #[serde(default = "default_bundle_file")]
    pub(crate) bundle_file: String,
}

/// Result of inspecting the staging directory on startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PostponedOutcome {
    /// No staged update was waiting on disk.
    None,
    /// The running app is already at or newer than the staged version; cleaned up.
    AlreadyInstalled,
    /// The staged bundle failed offline reverification; cleaned up without running.
    Rejected(String),
    /// The staged bundle was reverified offline and handed to the installer.
    Applied(String),
    /// A postponed launch failed; the verified bundle was kept on disk with
    /// `postponed = false` so it will not auto-loop and can be retried offline.
    LaunchFailed { version: String, error: String },
    /// A previously recovered bundle (with `postponed = false`) was loaded for
    /// explicit offline retry without auto-launching.
    Recovered(String),
}

/// An update that has finished downloading and signature verification, waiting
/// for the user to confirm restart or postpone to the next start.
pub(crate) enum ReadyUpdate {
    /// Already installed on disk (macOS/Linux); ready for `app.restart()`.
    Installed { version: String },
    /// Verified bundle staged in the current session (Windows);
    /// `update.install(bytes)` runs on Restart now or on next start after Later.
    Staged {
        update: Box<Update>,
        bytes: Vec<u8>,
        manifest: StagedManifest,
    },
    /// Verified bundle recovered from disk after a failed postponed launch (or
    /// previous session); ready for explicit offline Retry via `update_restart`.
    Recovered {
        manifest: StagedManifest,
        bytes: Vec<u8>,
        error: Option<String>,
    },
}

/// Startup staging error tracked in memory until resolved or retried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StartupError {
    /// Completed rejection (corrupt, missing, or tampered): staged files were
    /// already removed; retain until the user explicitly triggers `update_check`.
    Rejected(String),
    /// Unresolved read error (e.g., Windows sharing violation): staged files
    /// remain on disk and must be rechecked without launching on Retry.
    UnresolvedRead(String),
}

impl StartupError {
    fn message(&self) -> &str {
        match self {
            Self::Rejected(msg) | Self::UnresolvedRead(msg) => msg,
        }
    }

    fn is_unresolved(&self) -> bool {
        matches!(self, Self::UnresolvedRead(_))
    }
}

pub(crate) struct UpdateState {
    require_release_origin: bool,
    /// Directory where staged updates are persisted across restarts.
    pub(crate) staging_dir: Option<PathBuf>,
    /// The update the user was last told of, kept for them to download and install.
    pub(crate) pending: Option<Update>,
    /// The update waiting in Ready to restart.
    pub(crate) ready: Option<ReadyUpdate>,
    /// Startup rejection or unresolved staging read error, surfaced in Settings.
    pub(crate) startup_error: Option<StartupError>,
}

impl Default for UpdateState {
    fn default() -> Self {
        Self {
            require_release_origin: !cfg!(debug_assertions),
            staging_dir: None,
            pending: None,
            ready: None,
            startup_error: None,
        }
    }
}

/// Update workflow state shared between `update_version`, `update_check`,
/// `update_install`, `update_postpone`, and `update_restart`.
#[derive(Default)]
pub(crate) struct Updates(pub(crate) Mutex<UpdateState>);

impl Updates {
    /// Configures the directory where staged updates are persisted on disk.
    pub(crate) fn set_staging_dir(&self, dir: PathBuf) {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .staging_dir = Some(dir);
    }
}

/// A newer version, as the user sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateView {
    pub(crate) version: String,
    pub(crate) current: String,
    pub(crate) date: Option<String>,
    pub(crate) notes: String,
}

/// A staged update recovered on startup so the user can retry offline.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReadyUpdateView {
    pub(crate) version: String,
    pub(crate) current: String,
    pub(crate) postponed: bool,
    pub(crate) error: Option<String>,
}

/// Initial status returned by `update_version`: always includes the running
/// version, plus any staged update waiting for explicit offline retry or any
/// startup rejection/read error from a postponed update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateStatusView {
    pub(crate) current: String,
    pub(crate) ready: Option<ReadyUpdateView>,
    pub(crate) startup_error: Option<String>,
    pub(crate) startup_unresolved: bool,
}

/// Answer to `update_check`: always carries the running app's version, plus the
/// newer release when one is available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateCheckView {
    pub(crate) current: String,
    pub(crate) update: Option<UpdateView>,
}

/// Text from the release, which its author wrote: control characters out
/// but line ends, cut to `max` characters.
fn shown(text: &str, max: usize) -> String {
    let mut out: String = text
        .chars()
        .filter(|&c| c == '\n' || !(c.is_control() || crate::hosts::is_bidi_control(c)))
        .take(max + 1)
        .collect();
    if out.chars().count() > max {
        out.pop();
        out.push('…');
    }
    out
}

/// Where release builds take a bundle from: the project's download host,
/// under the folder the release workflow uploads to (ADR 0033).
const DOWNLOAD_HOST: &str = "download.kkloudtarus.net";
const DOWNLOAD_FOLDER: &str = "/tauminus/";

/// Release builds accept bundles from the project's release hosts: GitHub,
/// or the download host's folder for the project. The refusal is public IPC
/// data.
fn check_release_source(url: &tauri::Url) -> Result<(), CommandError> {
    let host = url.host_str();
    let ours = host == Some("github.com")
        || (host == Some(DOWNLOAD_HOST)
            && url.port().is_none()
            && url.path().starts_with(DOWNLOAD_FOLDER));
    if url.scheme() == "https" && ours {
        Ok(())
    } else {
        Err(CommandError::new(
            ErrorCode::ProtocolError,
            "the update names a download outside the project's releases",
        ))
    }
}

fn view(update: &Update) -> UpdateView {
    UpdateView {
        version: shown(&update.version, MAX_FIELD),
        current: shown(&update.current_version, MAX_FIELD),
        date: update.date.map(|d| shown(&d.to_string(), MAX_FIELD)),
        notes: shown(update.body.as_deref().unwrap_or_default(), MAX_NOTES),
    }
}

fn failed(error: &tauri_plugin_updater::Error) -> CommandError {
    use tauri_plugin_updater::Error;

    tracing::warn!("desktop updater operation failed");
    // Transport and manifest errors can include the complete URL or other remote input.
    let message = match error {
        Error::Reqwest(err) if err.is_connect() || err.is_timeout() => {
            return CommandError::new(
                ErrorCode::ConnectFailed,
                "could not reach the update server",
            );
        }
        Error::Reqwest(_) | Error::Network(_) => "the request to the update server failed",
        Error::Minisign(minisign_verify::Error::UnexpectedKeyId) => {
            "the update was signed with a different key"
        }
        Error::Minisign(_) | Error::Base64(_) | Error::SignatureUtf8(_) => {
            "update signature verification failed"
        }
        Error::SignedVersionMismatch { .. } => "the update was signed for a different version",
        Error::MissingSignedVersion => "the update signature does not specify the version",
        // This recovery message identifies the local backup of the app if restoration failed.
        Error::PreviousAppNotRestored(_) => {
            return CommandError::new(ErrorCode::ProtocolError, error.to_string());
        }
        _ => "the update could not be completed",
    };
    CommandError::new(ErrorCode::ProtocolError, message)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

fn persist_staged_files(
    dir: &Path,
    manifest: &StagedManifest,
    bytes: &[u8],
) -> Result<(), CommandError> {
    let Some(bundle_path) = safe_bundle_path(dir, &manifest.bundle_file) else {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "invalid staged bundle filename",
        ));
    };
    let manifest_path = dir.join(STAGED_MANIFEST_FILE);
    // Remember any previous validated bundle file so we can remove it only
    // AFTER the new manifest is durably committed, never clobbering an
    // existing pair or following an untrusted path outside `dir`.
    let previous_bundle_name = std::fs::read(&manifest_path)
        .ok()
        .and_then(|raw| serde_json::from_slice::<StagedManifest>(&raw).ok())
        .map(|prev| prev.bundle_file);
    let previous_bundle_path = previous_bundle_name
        .as_deref()
        .filter(|prev| *prev != manifest.bundle_file)
        .and_then(|prev| safe_bundle_path(dir, prev));
    let is_newly_reserved = previous_bundle_name.as_deref() != Some(manifest.bundle_file.as_str());

    let manifest_bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))?;
    write_atomic(&bundle_path, bytes)
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))?;
    if let Err(err) = write_atomic(&manifest_path, &manifest_bytes) {
        // Only remove a newly reserved, unpublished bundle on rollback so we
        // never delete a bundle referenced by the already-committed manifest.
        if is_newly_reserved {
            let _ = std::fs::remove_file(&bundle_path);
        }
        return Err(CommandError::new(ErrorCode::StoreFailed, err.to_string()));
    }
    if let Some(prev_path) = previous_bundle_path {
        let _ = std::fs::remove_file(prev_path);
    }
    Ok(())
}

fn persist_manifest_only(dir: &Path, manifest: &StagedManifest) -> Result<(), CommandError> {
    let manifest_path = dir.join(STAGED_MANIFEST_FILE);
    let manifest_bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))?;
    write_atomic(&manifest_path, &manifest_bytes)
        .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))?;
    Ok(())
}

/// A valid legacy manifest keeps its on-disk form until the next staging write.
fn read_staged_manifest(dir: &Path) -> Result<Option<StagedManifest>, StartupError> {
    let raw = match std::fs::read(dir.join(STAGED_MANIFEST_FILE)) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(StartupError::UnresolvedRead(format!(
                "Could not read the staged update manifest ({err}); any postponed update may still launch on a later start."
            )));
        }
    };
    serde_json::from_slice(&raw).map(Some).map_err(|_| {
        clear_staged_files(dir);
        StartupError::Rejected("staged update manifest is corrupt".to_owned())
    })
}

fn read_staged_bundle(dir: &Path, manifest: &StagedManifest) -> Result<Vec<u8>, StartupError> {
    let Some(path) = safe_bundle_path(dir, &manifest.bundle_file) else {
        clear_staged_files(dir);
        return Err(StartupError::Rejected(
            "staged update manifest references an invalid bundle path".to_owned(),
        ));
    };
    let bytes = match std::fs::read(path) {
        Ok(bytes) => Some(bytes),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
        Err(err) => {
            return Err(StartupError::UnresolvedRead(format!(
                "Could not read the staged update bundle ({err}); any postponed update may still launch on a later start."
            )));
        }
    };
    // A replacement publishes its manifest before it removes the previous bundle.
    if read_staged_manifest(dir)?.as_ref() != Some(manifest) {
        return Err(StartupError::UnresolvedRead(
            "The staged update changed during recovery. Retry to read the current update."
                .to_owned(),
        ));
    }
    bytes.ok_or_else(|| {
        clear_staged_files(dir);
        StartupError::Rejected("staged update bundle is missing".to_owned())
    })
}

fn clear_staged_files(dir: &Path) {
    let manifest_path = dir.join(STAGED_MANIFEST_FILE);
    if let Ok(raw) = std::fs::read(&manifest_path)
        && let Ok(manifest) = serde_json::from_slice::<StagedManifest>(&raw)
        && let Some(bundle_path) = safe_bundle_path(dir, &manifest.bundle_file)
    {
        let _ = std::fs::remove_file(bundle_path);
    }
    let _ = std::fs::remove_file(&manifest_path);
    let _ = std::fs::remove_file(dir.join(STAGED_BUNDLE_FILE));
}

fn signed_version(trusted_comment: &str) -> Option<&str> {
    trusted_comment
        .split('\t')
        .flat_map(str::split_whitespace)
        .find_map(|token| token.strip_prefix("version:"))
        .filter(|v| !v.is_empty())
}

/// Offline minisign + signed-version verification matching `tauri-plugin-updater`
/// with `requireSignedVersion = true` (ADR 0033).
pub(crate) fn verify_staged_bundle(
    bytes: &[u8],
    signature_b64: &str,
    pubkey_b64: &str,
    expected_version: &str,
) -> Result<(), String> {
    let pubkey_raw = BASE64
        .decode(pubkey_b64.trim())
        .map_err(|e| format!("invalid updater public key: {e}"))?;
    let pubkey_text =
        String::from_utf8(pubkey_raw).map_err(|e| format!("invalid updater public key: {e}"))?;
    let public_key =
        PublicKey::decode(&pubkey_text).map_err(|e| format!("invalid updater public key: {e}"))?;

    let sig_raw = BASE64
        .decode(signature_b64.trim())
        .map_err(|e| format!("invalid staged signature: {e}"))?;
    let sig_text =
        String::from_utf8(sig_raw).map_err(|e| format!("invalid staged signature: {e}"))?;
    let signature =
        Signature::decode(&sig_text).map_err(|e| format!("invalid staged signature: {e}"))?;

    public_key
        .verify(bytes, &signature, true)
        .map_err(|e| format!("staged bundle signature verification failed: {e}"))?;

    let Some(signed) = signed_version(signature.trusted_comment()) else {
        return Err("staged bundle signature does not specify the version".to_owned());
    };
    if signed != expected_version {
        return Err(format!(
            "staged bundle was signed for version {signed}, not {expected_version}"
        ));
    }
    Ok(())
}

/// Full `SemVer` 2.0.0 precedence comparison (matching `tauri-plugin-updater`),
/// including numeric prerelease identifiers such as `0.15.0-1` < `0.15.0-2`.
/// Returns `Err` when either version string is malformed rather than silently
/// treating invalid metadata as already installed.
pub(crate) fn is_newer_version(candidate: &str, running: &str) -> Result<bool, String> {
    let parse = |s: &str| semver::Version::parse(s.trim().trim_start_matches('v'));
    let next = parse(candidate)
        .map_err(|e| format!("staged update manifest has an invalid version ({e})"))?;
    let curr =
        parse(running).map_err(|e| format!("running app version could not be parsed ({e})"))?;
    Ok(next > curr)
}

/// Builds the Windows installer executable and argument list for passive
/// installation with automatic relaunch after completion, matching
/// `tauri-plugin-updater`'s default passive mode for both NSIS and MSI.
#[cfg(any(windows, all(test, debug_assertions)))]
pub(crate) fn windows_installer_command(
    manifest: &StagedManifest,
    installer_path: &Path,
    recovery_id: Option<&str>,
) -> (String, Vec<String>) {
    let path = installer_path.to_string_lossy().into_owned();
    let (program, mut args) = if manifest.installer_kind == InstallerKind::Msi {
        (
            "msiexec.exe".to_owned(),
            vec![
                "/i".to_owned(),
                path,
                "/passive".to_owned(),
                "/promptrestart".to_owned(),
                "AUTOLAUNCHAPP=True".to_owned(),
            ],
        )
    } else {
        (
            path,
            vec!["/P".to_owned(), "/UPDATE".to_owned(), "/R".to_owned()],
        )
    };
    if let Some(id) = recovery_id {
        if manifest.installer_kind == InstallerKind::Msi {
            args.push(format!("LAUNCHAPPARGS=--recovery-profile {id}"));
        } else {
            args.extend([
                "/ARGS".to_owned(),
                "--recovery-profile".to_owned(),
                id.to_owned(),
            ]);
        }
    }
    (program, args)
}

/// Checks `staging_dir` for a staged update on startup, reverifies its
/// signature and version offline, and either launches it (when `postponed`) or
/// loads it into `updates` for explicit offline retry (when a prior launch
/// failed or was not marked postponed).
pub(crate) fn apply_postponed_from_dir<F>(
    staging_dir: &Path,
    running_version: &str,
    pubkey_b64: &str,
    updates: Option<&Updates>,
    apply_fn: F,
) -> PostponedOutcome
where
    F: FnOnce(&StagedManifest, &[u8]) -> Result<(), String>,
{
    apply_postponed_with_verifier(
        staging_dir,
        running_version,
        updates,
        |bytes, manifest| {
            verify_staged_bundle(bytes, &manifest.signature, pubkey_b64, &manifest.version)
        },
        apply_fn,
    )
}

pub(crate) fn apply_postponed_with_verifier<V, F>(
    staging_dir: &Path,
    running_version: &str,
    updates: Option<&Updates>,
    verify_fn: V,
    apply_fn: F,
) -> PostponedOutcome
where
    V: FnOnce(&[u8], &StagedManifest) -> Result<(), String>,
    F: FnOnce(&StagedManifest, &[u8]) -> Result<(), String>,
{
    let record_error = |err: StartupError| -> PostponedOutcome {
        let reason = err.message().to_owned();
        if let Some(store) = updates {
            store
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .startup_error = Some(err);
        }
        PostponedOutcome::Rejected(reason)
    };
    // Keeps the verified package for an explicit offline Restart or Later.
    let keep_recovered = |manifest: StagedManifest, bytes: Vec<u8>, error: Option<String>| {
        if let Some(store) = updates {
            store
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .ready = Some(ReadyUpdate::Recovered {
                manifest,
                bytes,
                error,
            });
        }
    };
    let mut manifest = match read_staged_manifest(staging_dir) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => return PostponedOutcome::None,
        Err(err) => {
            tracing::warn!(reason = %err.message(), "could not recover staged update manifest");
            return record_error(err);
        }
    };
    match is_newer_version(&manifest.version, running_version) {
        Ok(true) => {}
        Ok(false) => {
            clear_staged_files(staging_dir);
            return PostponedOutcome::AlreadyInstalled;
        }
        Err(reason) => {
            clear_staged_files(staging_dir);
            return record_error(StartupError::Rejected(reason));
        }
    }
    let bytes = match read_staged_bundle(staging_dir, &manifest) {
        Ok(bytes) => bytes,
        Err(err) => {
            if let StartupError::UnresolvedRead(reason) = &err {
                tracing::warn!(%reason, version = %manifest.version, "staged update bundle could not be read on startup");
            }
            return record_error(err);
        }
    };
    if let Err(reason) = verify_fn(&bytes, &manifest) {
        tracing::warn!(%reason, version = %manifest.version, "refusing tampered staged update");
        clear_staged_files(staging_dir);
        return record_error(StartupError::Rejected(reason));
    }
    if !manifest.postponed {
        // Keep the verified package recoverable for explicit offline Restart/Later,
        // without triggering an automatic launch.
        let version = manifest.version.clone();
        keep_recovered(manifest, bytes, None);
        return PostponedOutcome::Recovered(version);
    }
    // Disarm automatic startup launch BEFORE invoking the installer so a
    // launch failure or crash never traps the app in an auto-launch loop,
    // while keeping `staged.bin` on disk until launch succeeds. If disarming
    // cannot be persisted, do NOT launch (otherwise a failed/canceled install
    // would loop on the next start); restore `manifest.postponed = true` so
    // Settings accurately reflects that the on-disk flag is still armed.
    manifest.postponed = false;
    if let Err(err) = persist_manifest_only(staging_dir, &manifest) {
        manifest.postponed = true;
        let reason = format!(
            "could not disarm postponed update before launch: {}",
            err.message
        );
        tracing::warn!(%reason, version = %manifest.version, "stopping postponed launch because disarm failed");
        let version = manifest.version.clone();
        keep_recovered(manifest, bytes, Some(reason.clone()));
        return PostponedOutcome::LaunchFailed {
            version,
            error: reason,
        };
    }

    match apply_fn(&manifest, &bytes) {
        Ok(()) => {
            clear_staged_files(staging_dir);
            PostponedOutcome::Applied(manifest.version)
        }
        Err(reason) => {
            tracing::warn!(%reason, version = %manifest.version, "could not launch postponed update; keeping staged package for offline retry");
            let version = manifest.version.clone();
            keep_recovered(manifest, bytes, Some(reason.clone()));
            PostponedOutcome::LaunchFailed {
                version,
                error: reason,
            }
        }
    }
}

fn configured_pubkey<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Option<String> {
    app.config()
        .plugins
        .0
        .get("updater")
        .and_then(|v| v.get("pubkey"))
        .and_then(|v| v.as_str())
        .map(ToOwned::to_owned)
}

/// Applies a postponed Windows update at startup before opening the main window,
/// or loads a recoverable verified bundle into `Updates` for offline retry.
pub(crate) fn apply_postponed_on_startup<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    updates: &Updates,
    staging_dir: &Path,
) -> PostponedOutcome {
    let Some(pubkey) = configured_pubkey(app) else {
        return PostponedOutcome::None;
    };
    let running = app.package_info().version.to_string();
    apply_postponed_from_dir(
        staging_dir,
        &running,
        &pubkey,
        Some(updates),
        launch_postponed_installer,
    )
}

#[cfg(windows)]
fn launch_postponed_installer(manifest: &StagedManifest, bytes: &[u8]) -> Result<(), String> {
    let ext = match manifest.installer_kind {
        InstallerKind::Exe => "exe",
        InstallerKind::Msi => "msi",
    };
    let temp_path = std::env::temp_dir().join(format!(
        "tauminus-update-{}-{}.{ext}",
        manifest.version,
        std::process::id()
    ));
    std::fs::write(&temp_path, bytes)
        .map_err(|e| format!("failed to write staged installer: {e}"))?;
    let recovery = crate::profile_backup::requested_profile().map_err(|e| e.to_string())?;
    let (program, args) = windows_installer_command(manifest, &temp_path, recovery.as_deref());
    std::process::Command::new(&program)
        .args(&args)
        .spawn()
        .map_err(|e| format!("failed to launch staged installer: {e}"))?;
    tracing::info!(version = %manifest.version, "launched staged update installer; exiting");
    std::process::exit(0);
}

#[cfg(not(windows))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "shares the Windows signature, where launching the installer can fail"
)]
fn launch_postponed_installer(_manifest: &StagedManifest, _bytes: &[u8]) -> Result<(), String> {
    // macOS and Linux install directly to disk during `update_install` without
    // restarting, so postponed updates take effect automatically on next start.
    Ok(())
}

/// Re-inspects the staging directory without launching an installer, used when
/// the user retries after an unresolved startup staging read error.
pub(crate) fn recheck_staged_without_launching(
    staging_dir: &Path,
    running_version: &str,
    pubkey_b64: &str,
    updates: &Updates,
) -> PostponedOutcome {
    let manifest = match read_staged_manifest(staging_dir) {
        Ok(Some(manifest)) => manifest,
        Ok(None) => {
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .startup_error = None;
            return PostponedOutcome::None;
        }
        Err(err) => {
            let reason = err.message().to_owned();
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .startup_error = Some(err);
            return PostponedOutcome::Rejected(reason);
        }
    };
    match is_newer_version(&manifest.version, running_version) {
        Ok(true) => {}
        Ok(false) => {
            clear_staged_files(staging_dir);
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .startup_error = None;
            return PostponedOutcome::AlreadyInstalled;
        }
        Err(reason) => {
            clear_staged_files(staging_dir);
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .startup_error = Some(StartupError::Rejected(reason.clone()));
            return PostponedOutcome::Rejected(reason);
        }
    }
    let bytes = match read_staged_bundle(staging_dir, &manifest) {
        Ok(bytes) => bytes,
        Err(err) => {
            let reason = err.message().to_owned();
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .startup_error = Some(err);
            return PostponedOutcome::Rejected(reason);
        }
    };
    if let Err(reason) =
        verify_staged_bundle(&bytes, &manifest.signature, pubkey_b64, &manifest.version)
    {
        clear_staged_files(staging_dir);
        updates
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .startup_error = Some(StartupError::Rejected(reason.clone()));
        return PostponedOutcome::Rejected(reason);
    }
    let version = manifest.version.clone();
    let mut state = updates
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    state.startup_error = None;
    state.ready = Some(ReadyUpdate::Recovered {
        manifest,
        bytes,
        error: None,
    });
    PostponedOutcome::Recovered(version)
}

/// Returns the running application's version string and any staged update
/// recovered on startup that can be retried offline. Only re-inspects the
/// local staging directory when a prior startup error was an unresolved read
/// error; completed rejections remain visible until the user retries.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects the app handle and State by value into command handlers"
)]
pub(crate) fn update_version<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    updates: State<'_, Updates>,
) -> UpdateStatusView {
    let current = shown(&app.package_info().version.to_string(), MAX_FIELD);
    let recheck_dir = {
        let state = updates
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.ready.is_none()
            && state
                .startup_error
                .as_ref()
                .is_some_and(StartupError::is_unresolved)
        {
            state.staging_dir.clone()
        } else {
            None
        }
    };
    if let Some(dir) = recheck_dir
        && let Some(pubkey) = configured_pubkey(&app)
    {
        let _ = recheck_staged_without_launching(&dir, &current, &pubkey, &updates);
    }
    let (ready, startup_error, startup_unresolved) = {
        let state = updates
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let ready = match &state.ready {
            Some(ReadyUpdate::Recovered {
                manifest, error, ..
            }) => Some(ReadyUpdateView {
                version: shown(&manifest.version, MAX_FIELD),
                current: current.clone(),
                postponed: manifest.postponed,
                error: error.clone(),
            }),
            _ => None,
        };
        let startup_error = state.startup_error.as_ref().map(|e| e.message().to_owned());
        let startup_unresolved = state
            .startup_error
            .as_ref()
            .is_some_and(StartupError::is_unresolved);
        (ready, startup_error, startup_unresolved)
    };
    UpdateStatusView {
        current,
        ready,
        startup_error,
        startup_unresolved,
    }
}

/// Asks the release for a newer version. `update` is `None` when this one is
/// the newest; `current` is always the running app's version.
#[tauri::command]
#[specta::specta]
pub(crate) async fn update_check<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    updates: State<'_, Updates>,
) -> Result<UpdateCheckView, CommandError> {
    let current = shown(&app.package_info().version.to_string(), MAX_FIELD);
    let found = app
        .updater_builder()
        .timeout(CHECK_TIMEOUT)
        .build()
        .map_err(|e| failed(&e))?
        .check()
        .await
        .map_err(|e| failed(&e))?;
    let mut state = updates
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.require_release_origin
        && let Some(update) = &found
    {
        check_release_source(&update.download_url)?;
    }
    let shown_update = found.as_ref().map(view);
    state.pending = found;
    state.startup_error = None;
    Ok(UpdateCheckView {
        current,
        update: shown_update,
    })
}

/// Downloads the update last found, verifies its signature, and prepares it
/// for restart without restarting the app. Call [`update_restart`] once the
/// user confirms the restart impact list, or [`update_postpone`] for Later.
#[tauri::command]
#[specta::specta]
pub(crate) async fn update_install(
    updates: State<'_, Updates>,
    on_progress: Channel<u8>,
) -> Result<(), CommandError> {
    install_with_options(
        &updates,
        on_progress,
        STALL,
        WATCH,
        STAGE_INSTALL_UNTIL_RESTART,
    )
    .await
}

pub(crate) async fn install_with_options(
    updates: &Updates,
    on_progress: Channel<u8>,
    stall: Duration,
    watch: Duration,
    stage_until_restart: bool,
) -> Result<(), CommandError> {
    let (found, staging_dir) = {
        let mut state = updates
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.pending.take(), state.staging_dir.clone())
    };
    let Some(update) = found else {
        return Err(CommandError::new(
            ErrorCode::NotFound,
            "no update to install: check again",
        ));
    };
    let version = update.version.clone();
    tracing::info!(version = %version, stage_until_restart, "downloading and preparing an update");
    let bytes = match download_with_timeouts(&update, on_progress, stall, watch).await {
        Ok(bytes) => bytes,
        Err(err) => {
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pending = Some(update);
            return Err(err);
        }
    };
    if stage_until_restart {
        let manifest = StagedManifest {
            version: update.version.clone(),
            current_version: update.current_version.clone(),
            target: update.target.clone(),
            signature: update.signature.clone(),
            installer_kind: InstallerKind::from_url(&update.download_url),
            postponed: false,
            bundle_file: next_bundle_filename(&update.version),
        };
        if let Some(dir) = &staging_dir
            && let Err(err) = persist_staged_files(dir, &manifest, &bytes)
        {
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pending = Some(update);
            return Err(err);
        }
        updates
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ready = Some(ReadyUpdate::Staged {
            update: Box::new(update),
            bytes,
            manifest,
        });
        return Ok(());
    }
    // A `.deb` or `.rpm` waits on a password dialog: off the async workers.
    let install_result = tauri::async_runtime::spawn_blocking(move || {
        let outcome = update.install(bytes);
        (update, outcome)
    })
    .await
    .map_err(|e| CommandError::new(ErrorCode::Internal, e.to_string()))?;
    match install_result {
        (_update, Ok(())) => {
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .ready = Some(ReadyUpdate::Installed { version });
            Ok(())
        }
        (update, Err(e)) => {
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .pending = Some(update);
            Err(failed(&e))
        }
    }
}

/// Marks the prepared update to be applied on the next start (Later).
/// Persists the postponed flag alongside the staged bundle so quitting and
/// reopening offline still applies the verified update.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn update_postpone(updates: State<'_, Updates>) -> Result<(), CommandError> {
    postpone_ready(&updates)
}

pub(crate) fn postpone_ready(updates: &Updates) -> Result<(), CommandError> {
    let mut state = updates
        .0
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let staging_dir = state.staging_dir.clone();
    match &mut state.ready {
        None => Err(CommandError::new(
            ErrorCode::NotFound,
            "no update is ready to postpone",
        )),
        Some(ReadyUpdate::Installed { .. }) => Ok(()),
        Some(ReadyUpdate::Staged { manifest, .. }) => {
            let mut next = manifest.clone();
            next.postponed = true;
            if let Some(dir) = &staging_dir {
                persist_manifest_only(dir, &next)?;
            }
            manifest.postponed = true;
            Ok(())
        }
        Some(ReadyUpdate::Recovered {
            manifest, error, ..
        }) => {
            let mut next = manifest.clone();
            next.postponed = true;
            if let Some(dir) = &staging_dir {
                persist_manifest_only(dir, &next)?;
            }
            manifest.postponed = true;
            *error = None;
            Ok(())
        }
    }
}

fn disarm_before_launch(
    staging_dir: Option<&Path>,
    manifest: &mut StagedManifest,
) -> Result<(), CommandError> {
    let prev = manifest.postponed;
    manifest.postponed = false;
    if let Some(dir) = staging_dir
        && let Err(err) = persist_manifest_only(dir, manifest)
    {
        manifest.postponed = prev;
        return Err(CommandError::new(
            ErrorCode::StoreFailed,
            format!(
                "could not disarm postponed update before launch: {}",
                err.message
            ),
        ));
    }
    Ok(())
}

fn retry_recovered_payload<F>(
    updates: &Updates,
    staging_dir: Option<&Path>,
    mut manifest: StagedManifest,
    bytes: Vec<u8>,
    pubkey_b64: &str,
    apply_fn: F,
) -> Result<(), CommandError>
where
    F: FnOnce(&StagedManifest, &[u8]) -> Result<(), String>,
{
    if let Err(reason) =
        verify_staged_bundle(&bytes, &manifest.signature, pubkey_b64, &manifest.version)
    {
        if let Some(dir) = staging_dir {
            clear_staged_files(dir);
        }
        return Err(CommandError::new(ErrorCode::ProtocolError, reason));
    }
    if let Err(err) = disarm_before_launch(staging_dir, &mut manifest) {
        updates
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ready = Some(ReadyUpdate::Recovered {
            manifest,
            bytes,
            error: Some(err.message.clone()),
        });
        return Err(err);
    }
    match apply_fn(&manifest, &bytes) {
        Ok(()) => {
            if let Some(dir) = staging_dir {
                clear_staged_files(dir);
            }
            Ok(())
        }
        Err(reason) => {
            updates
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .ready = Some(ReadyUpdate::Recovered {
                manifest,
                bytes,
                error: Some(reason.clone()),
            });
            Err(CommandError::new(ErrorCode::LaunchFailed, reason))
        }
    }
}

/// Retries launching a recovered staged update offline, reverifying its
/// signature and version first and keeping it recoverable if launch fails.
#[cfg(all(test, debug_assertions))]
pub(crate) fn retry_recovered_update<F>(
    updates: &Updates,
    pubkey_b64: &str,
    apply_fn: F,
) -> Result<(), CommandError>
where
    F: FnOnce(&StagedManifest, &[u8]) -> Result<(), String>,
{
    let (manifest, bytes, staging_dir) = {
        let mut state = updates
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let dir = state.staging_dir.clone();
        match state.ready.take() {
            Some(ReadyUpdate::Recovered {
                manifest, bytes, ..
            }) => (manifest, bytes, dir),
            other => {
                state.ready = other;
                return Err(CommandError::new(
                    ErrorCode::NotFound,
                    "no recovered update is waiting to retry",
                ));
            }
        }
    };
    retry_recovered_payload(
        updates,
        staging_dir.as_deref(),
        manifest,
        bytes,
        pubkey_b64,
        apply_fn,
    )
}

/// Restarts the app into the update prepared by [`update_install`] (or a
/// recovered staged update from a failed postponed launch). On Windows,
/// launches the staged verified installer here rather than during download.
/// Refuses to restart when no update is waiting in Ready to restart.
#[tauri::command]
#[specta::specta]
pub(crate) async fn update_restart<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    updates: State<'_, Updates>,
) -> Result<(), CommandError> {
    let (ready, staging_dir) = {
        let mut state = updates
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (state.ready.take(), state.staging_dir.clone())
    };
    let Some(ready) = ready else {
        return Err(CommandError::new(
            ErrorCode::NotFound,
            "no update is ready to restart",
        ));
    };
    match ready {
        ReadyUpdate::Installed { version } => {
            if let Some(dir) = &staging_dir {
                clear_staged_files(dir);
            }
            tracing::info!(version = %version, "restarting into installed update");
            app.restart();
        }
        ReadyUpdate::Staged {
            update,
            bytes,
            mut manifest,
        } => {
            if let Err(err) = disarm_before_launch(staging_dir.as_deref(), &mut manifest) {
                updates
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .ready = Some(ReadyUpdate::Staged {
                    update,
                    bytes,
                    manifest,
                });
                return Err(err);
            }
            let version = update.version.clone();
            tracing::info!(version = %version, "installing staged update and restarting");
            let install_result = tauri::async_runtime::spawn_blocking(move || {
                let outcome = update.install(&bytes);
                (update, bytes, outcome)
            })
            .await
            .map_err(|e| CommandError::new(ErrorCode::Internal, e.to_string()))?;
            match install_result {
                (_update, _bytes, Ok(())) => {
                    if let Some(dir) = &staging_dir {
                        clear_staged_files(dir);
                    }
                    app.restart();
                }
                (update, bytes, Err(e)) => {
                    // The disarmed manifest and verified bundle are already on
                    // disk from `disarm_before_launch`; do not redundantly
                    // restage them.
                    updates
                        .0
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .ready = Some(ReadyUpdate::Staged {
                        update,
                        bytes,
                        manifest,
                    });
                    Err(failed(&e))
                }
            }
        }
        ReadyUpdate::Recovered {
            manifest,
            bytes,
            error,
        } => {
            let Some(pubkey) = configured_pubkey(&app) else {
                updates
                    .0
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .ready = Some(ReadyUpdate::Recovered {
                    manifest,
                    bytes,
                    error,
                });
                return Err(CommandError::new(
                    ErrorCode::Internal,
                    "updater public key is missing",
                ));
            };
            retry_recovered_payload(
                &updates,
                staging_dir.as_deref(),
                manifest,
                bytes,
                &pubkey,
                launch_postponed_installer,
            )
        }
    }
}

/// Downloads `update`, telling `progress` each whole percent; given up
/// once no byte has come for `stall`, however long the whole takes.
/// Borrows `update` so the caller keeps it for Retry when this fails.
async fn download_with_timeouts(
    update: &Update,
    progress: Channel<u8>,
    stall: Duration,
    watch: Duration,
) -> Result<Vec<u8>, CommandError> {
    let started = Instant::now();
    let elapsed = |at: Instant| u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX);
    // Milliseconds after `started` that the last bytes came.
    let last = AtomicU64::new(0);
    let stall_ms = u64::try_from(stall.as_millis()).unwrap_or(u64::MAX);

    let mut got = 0u64;
    let mut told = 0u8;
    let download_fut = update.download(
        |chunk, total| {
            last.store(elapsed(started), Ordering::Relaxed);
            got += chunk as u64;
            if let Some(total) = total.filter(|t| *t > 0) {
                let percent = u8::try_from((got * 100 / total).min(100)).unwrap_or(100);
                if percent > told {
                    told = percent;
                    let _ = progress.send(percent);
                }
            }
        },
        || {},
    );
    let watchdog = async {
        loop {
            tokio::time::sleep(watch).await;
            let quiet = elapsed(started).saturating_sub(last.load(Ordering::Relaxed));
            if quiet > stall_ms {
                return CommandError::new(
                    ErrorCode::ConnectFailed,
                    format!("the download stopped: no data for {} s", stall.as_secs()),
                );
            }
        }
    };
    tokio::select! {
        res = download_fut => res.map_err(|e| failed(&e)),
        err = watchdog => Err(err),
    }
}

#[cfg(all(test, debug_assertions))]
async fn download(update: &Update, progress: Channel<u8>) -> Result<Vec<u8>, CommandError> {
    download_with_timeouts(update, progress, STALL, WATCH).await
}

#[cfg(test)]
mod tests;
