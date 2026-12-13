// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The preview view over IPC (ADR 0046): a bare child webview of the main
//! window, with no capability, no initialisation script, its own data
//! directory and no way to navigate off its own forward.
//!
//! The isolation invariants, all enforced here or in the files they name:
//!
//! 1. No capability matches the pair (window `main`, webview
//!    `preview-<n>`). `capabilities/main.json` names `webviews: ["main"]`
//!    and a test scans every capability file.
//! 2. The webview is built by [`view_config`] and [`TauriPreviewHost`] and
//!    nowhere else, so the frontend never passes a URL, a label or a path.
//! 3. A navigation is allowed only to `about:blank` and
//!    `http://127.0.0.1:<port>`, the address of the preview's own listener.
//!    Everything else is refused and reported to the tab.
//! 4. Popups, downloads, permission prompts and devtools are refused.
//!    Dropped files do not reach the app's drop handler.
//! 5. Cookies and storage live in an incognito store and in a directory
//!    that belongs to this one preview and goes with it.
//! 6. The backend sends no app-wide event. Output reaches the tab through
//!    the channel the tab registered.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::{
    Bounds, OpenPreview, PreviewError, PreviewEvent, PreviewHost, PreviewHostError, Previews,
};
use tauminus_domain::{
    ForwardId, HostId, MAX_PREVIEW_PATH, PROD_TAG, PreviewFailure, ProjectId, allow_navigation,
    preview_origin, report_url,
};
use tauri::ipc::Channel;
use tauri::webview::{DownloadEvent, NewWindowResponse, PermissionResponse, WebviewBuilder};
use tauri::{AppHandle, LogicalPosition, LogicalSize, Manager, Runtime, State, WebviewUrl};

use crate::ipc::{CommandError, ErrorCode};

/// Whether the native engine checks of ADR 0046 (cookie isolation from the
/// main webview, redirect and frame navigation, popup, download, permission
/// prompt, `__TAURI__` undefined) were run on this platform's engine. They
/// cannot run in unit tests, so each is false until someone runs the list in
/// `docs/adr/0046-preview-view.md` ("Native engine checks") and sets it.
/// While false, the preview is unavailable here.
#[cfg(target_os = "linux")]
// WebKitGTK 2.52.6 passed the ADR 0046 native fixture on 2026-12-07 UTC.
pub(crate) const NATIVE_CHECKED: bool = true;
#[cfg(target_os = "windows")]
pub(crate) const NATIVE_CHECKED: bool = false;
#[cfg(target_os = "macos")]
pub(crate) const NATIVE_CHECKED: bool = false;
#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
pub(crate) const NATIVE_CHECKED: bool = false;

/// Why the preview is unavailable, or `None` when it is available.
pub(crate) fn unavailable_reason(checked: bool) -> Option<String> {
    (!checked).then(|| {
        "The preview is off on this platform until its engine's isolation checks \
         have been run (ADR 0046). Open the address in the external browser."
            .to_owned()
    })
}

/// The gate of `preview_open`: refuses with a typed error while the native
/// checks of this platform are not done.
pub(crate) fn require_native_checks(checked: bool) -> Result<(), CommandError> {
    match unavailable_reason(checked) {
        None => Ok(()),
        Some(reason) => Err(CommandError::new(ErrorCode::UnsupportedPlatform, reason)),
    }
}

/// Whether the preview can be opened here, and if not why.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewAvailability {
    pub(crate) available: bool,
    pub(crate) reason: Option<String>,
}

/// Whether the preview is available on this platform. The tab shows the
/// reason instead of a view when it is not.
#[tauri::command]
#[specta::specta]
pub(crate) fn preview_available() -> PreviewAvailability {
    let reason = unavailable_reason(NATIVE_CHECKED);
    PreviewAvailability {
        available: reason.is_none(),
        reason,
    }
}

/// What the page is built with, apart from its handlers. The test below
/// holds these values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ViewConfig {
    pub(crate) label: String,
    /// Cookies and storage stay in memory on every OS.
    pub(crate) incognito: bool,
    /// The engine's own files, apart from the main webview's and from every
    /// other preview's.
    pub(crate) data_directory: PathBuf,
    /// Off in debug builds too.
    pub(crate) devtools: bool,
    /// A file dropped on the view cannot reach the transfer code.
    pub(crate) drag_drop_handler: bool,
}

/// The configuration of preview `label` with data under `root`, whose
/// directory name no other preview shares.
pub(crate) fn view_config(label: &str, root: &Path, unique: &str) -> ViewConfig {
    ViewConfig {
        label: label.to_owned(),
        incognito: true,
        data_directory: root.join(format!("{label}-{unique}")),
        devtools: false,
        drag_drop_handler: false,
    }
}

/// A directory name no other preview, and no earlier run, has used.
fn unique_name() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!(
        "{}-{nanos:x}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Removes every preview data directory a run left behind. No preview
/// survives a restart.
pub(crate) fn clear_previews(root: &Path) {
    if let Err(error) = std::fs::remove_dir_all(root)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove old preview data");
    }
}

/// Removes a preview's data directory. The engine may still hold a file
/// for a moment after its webview closed, so one more try follows a short
/// wait, and a failure is logged.
pub(crate) fn remove_data_dir(path: &Path) {
    let missing = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    if std::fs::remove_dir_all(path).is_ok_and(|()| true)
        || std::fs::metadata(path).is_err_and(|e| missing(&e))
    {
        return;
    }
    let path = path.to_owned();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if let Err(error) = std::fs::remove_dir_all(&path)
            && !missing(&error)
        {
            tracing::warn!(%error, path = %path.display(), "could not remove a preview data directory");
        }
    });
}

fn create_private_dir(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// At most one blocked report per view in this long.
pub(crate) const REPORT_EVERY: Duration = Duration::from_secs(1);

/// Lets one `Blocked` report of a view through per interval and counts the
/// rest, so a page that navigates, opens popups or starts downloads in a
/// loop cannot flood the tab with events. The count of dropped reports
/// goes out with the next one that passes. A flood that stops leaves its
/// last count unsent until the next report: no timer runs. The state is one
/// instant and one counter, and a report costs O(200) for its URL.
pub(crate) struct Coalescer {
    every: Duration,
    state: Mutex<CoalescerState>,
}

struct CoalescerState {
    last: Option<Instant>,
    suppressed: u32,
}

impl Coalescer {
    pub(crate) fn new(every: Duration) -> Self {
        Self {
            every,
            state: Mutex::new(CoalescerState {
                last: None,
                suppressed: 0,
            }),
        }
    }

    /// The event to send for a blocked `url` at `now`, or `None` when this
    /// report is dropped and counted. `url` is whatever the caller has: the
    /// engine's `Url::as_str` (canonical, and it keeps the credentials it
    /// parsed) from the guard. `report_url` normalizes and redacts it
    /// itself, so no caller prepares it, and the one other caller, the
    /// refusal of a typed address in the app crate, passes raw text.
    pub(crate) fn report(&self, url: &str, now: Instant) -> Option<PreviewEvent> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let due = state
            .last
            .is_none_or(|last| now.saturating_duration_since(last) >= self.every);
        if !due {
            state.suppressed = state.suppressed.saturating_add(1);
            return None;
        }
        state.last = Some(now);
        Some(PreviewEvent::Blocked {
            url: report_url(url),
            suppressed: std::mem::take(&mut state.suppressed),
        })
    }
}

/// What the engine asks of a preview view, decided without the engine so
/// a test can ask it the same questions. Every answer fails closed: a URL
/// that is not exactly the preview's origin is refused and reported, a
/// popup and a download are always refused. The engine hands over a parsed
/// and normalised URL, so a decimal, hex or short spelling of 127.0.0.1
/// arrives as `127.0.0.1` and a `user@` part arrives as a user. O(URL
/// length) per question.
pub(crate) struct Guard {
    port: u16,
    blocked: Box<dyn Fn(&str) + Send + Sync>,
}

impl Guard {
    pub(crate) fn new(port: u16, blocked: impl Fn(&str) + Send + Sync + 'static) -> Self {
        Self {
            port,
            blocked: Box::new(blocked),
        }
    }

    /// A top-level navigation, a redirect or a frame the engine reports.
    /// Allowed only for `about:blank` and this preview's own origin.
    pub(crate) fn navigation(&self, url: &tauri::Url) -> bool {
        if allow_navigation(self.port, url.as_str()) {
            return true;
        }
        (self.blocked)(url.as_str());
        false
    }

    /// `window.open` and `target=_blank`: always refused, reported.
    pub(crate) fn new_window<R: Runtime>(&self, url: &tauri::Url) -> NewWindowResponse<R> {
        (self.blocked)(url.as_str());
        NewWindowResponse::Deny
    }

    /// A download: never saved, reported when requested.
    pub(crate) fn download(&self, event: &DownloadEvent<'_>) -> bool {
        if let DownloadEvent::Requested { url, .. } = event {
            (self.blocked)(url.as_str());
        }
        false
    }
}

fn page_event(port: u16, url: &str, loading: bool) -> Option<PreviewEvent> {
    if url == "about:blank" || !allow_navigation(port, url) {
        return None;
    }
    let address = (!loading && url.len() <= preview_origin(port).len() + MAX_PREVIEW_PATH)
        .then(|| url.to_owned());
    Some(PreviewEvent::Page { address, loading })
}

struct View {
    port: u16,
    data: PathBuf,
}

/// The window side of the preview use case: builds, moves and destroys the
/// child webviews of the main window.
pub(crate) struct TauriPreviewHost<R: Runtime> {
    app: AppHandle<R>,
    root: PathBuf,
    /// The interval of [`Coalescer`] for each view.
    report_every: Duration,
    views: Mutex<HashMap<String, View>>,
}

impl<R: Runtime> TauriPreviewHost<R> {
    pub(crate) fn new(app: AppHandle<R>, root: PathBuf) -> Self {
        Self {
            app,
            root,
            report_every: REPORT_EVERY,
            views: Mutex::default(),
        }
    }

    /// A host whose views report every blocked navigation, for a test that
    /// counts them.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn reporting_every(mut self, every: Duration) -> Self {
        self.report_every = every;
        self
    }

    fn views(&self) -> std::sync::MutexGuard<'_, HashMap<String, View>> {
        self.views.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn webview(&self, label: &str) -> Result<tauri::Webview<R>, PreviewHostError> {
        self.app
            .get_webview(label)
            .ok_or_else(|| PreviewHostError(format!("no preview view {label}")))
    }
}

fn host_error(error: impl std::fmt::Display) -> PreviewHostError {
    PreviewHostError(error.to_string())
}

/// `bounds` inside a window of `width` by `height` logical pixels, at least
/// 1 by 1. O(1).
pub(crate) fn clamp(bounds: Bounds, width: f64, height: f64) -> Bounds {
    let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
    let x = finite(bounds.x).clamp(0.0, (width - 1.0).max(0.0));
    let y = finite(bounds.y).clamp(0.0, (height - 1.0).max(0.0));
    Bounds {
        x,
        y,
        width: finite(bounds.width).clamp(1.0, (width - x).max(1.0)),
        height: finite(bounds.height).clamp(1.0, (height - y).max(1.0)),
    }
}

impl<R: Runtime> PreviewHost for TauriPreviewHost<R> {
    fn create(
        &self,
        label: &str,
        port: u16,
        bounds: Bounds,
        events: tauminus_app::PreviewEvents,
    ) -> Result<(), PreviewHostError> {
        let window = self
            .app
            .get_window("main")
            .ok_or_else(|| PreviewHostError("the main window is gone".into()))?;
        let config = view_config(label, &self.root, &unique_name());
        // The root too, so the leaf's name is not listable by others.
        create_private_dir(&self.root).map_err(host_error)?;
        create_private_dir(&config.data_directory).map_err(host_error)?;
        let guard = Arc::new(Guard::new(port, {
            let events = Arc::clone(&events);
            let coalescer = Coalescer::new(self.report_every);
            move |url| {
                if let Some(event) = coalescer.report(url, Instant::now()) {
                    events(event);
                }
            }
        }));
        let (on_navigation, on_window, on_download) =
            (Arc::clone(&guard), Arc::clone(&guard), guard);
        let builder = WebviewBuilder::new(
            &config.label,
            WebviewUrl::External("about:blank".parse().map_err(host_error)?),
        )
        .incognito(config.incognito)
        .data_directory(config.data_directory.clone())
        .devtools(config.devtools)
        .disable_drag_drop_handler()
        .on_page_load(move |_, payload| {
            let loading = payload.event() == tauri::webview::PageLoadEvent::Started;
            if let Some(event) = page_event(port, payload.url().as_str(), loading) {
                events(event);
            }
        })
        .on_navigation(move |url| on_navigation.navigation(url))
        .on_new_window(move |url, _| on_window.new_window(&url))
        .on_download(move |_, event| on_download.download(&event))
        .on_permission_request(|_, _| PermissionResponse::Deny);
        let scale = window.scale_factor().map_err(host_error)?;
        let size = window.inner_size().map_err(host_error)?;
        let hidden = bounds.width == 0.0 || bounds.height == 0.0;
        let bounds = clamp(
            bounds,
            f64::from(size.width) / scale,
            f64::from(size.height) / scale,
        );
        let added = window.add_child(
            builder,
            LogicalPosition::new(bounds.x, bounds.y),
            LogicalSize::new(bounds.width, bounds.height),
        );
        #[cfg(target_os = "linux")]
        let added = added.and_then(|webview| {
            use webkit2gtk::{SettingsExt as _, WebViewExt as _};
            // Route script-initiated popups through the same deny-and-report
            // handler as clicked links. Otherwise WebKit silently drops them.
            if let Err(error) = webview.with_webview(move |platform| {
                design_pick::install(&platform.inner(), port);
                if let Some(settings) = platform.inner().settings() {
                    settings.set_javascript_can_open_windows_automatically(true);
                }
            }) {
                webview.close()?;
                return Err(error);
            }
            Ok(webview)
        });
        let added = added.and_then(|webview| {
            if hidden && let Err(error) = webview.hide() {
                webview.close()?;
                return Err(error);
            }
            Ok(webview)
        });
        if let Err(error) = added {
            let _ = std::fs::remove_dir_all(&config.data_directory);
            return Err(host_error(error));
        }
        self.views().insert(
            label.to_owned(),
            View {
                port,
                data: config.data_directory,
            },
        );
        Ok(())
    }

    #[cfg(target_os = "linux")]
    fn pick_element(
        &self,
        label: &str,
        port: u16,
        reply: tokio::sync::oneshot::Sender<Result<Option<String>, PreviewHostError>>,
    ) -> Result<(), PreviewHostError> {
        design_pick::pick(&self.webview(label)?, port, reply)
    }

    fn navigate(&self, label: &str, url: &str) -> Result<(), PreviewHostError> {
        let port = self
            .views()
            .get(label)
            .map(|v| v.port)
            .ok_or_else(|| PreviewHostError(format!("no preview view {label}")))?;
        let parsed: tauri::Url = url.parse().map_err(host_error)?;
        // The URL was built from the origin and a checked path, and is
        // compared again as the engine will see it.
        if !allow_navigation(port, parsed.as_str()) {
            return Err(PreviewHostError("outside this preview".into()));
        }
        self.webview(label)?.navigate(parsed).map_err(host_error)
    }

    fn reload(&self, label: &str) -> Result<(), PreviewHostError> {
        self.webview(label)?.reload().map_err(host_error)
    }

    fn place(&self, label: &str, bounds: Bounds) -> Result<(), PreviewHostError> {
        let webview = self.webview(label)?;
        if bounds.width == 0.0 || bounds.height == 0.0 {
            #[cfg(target_os = "linux")]
            design_pick::cancel(&webview)?;
            return webview.hide().map_err(host_error);
        }
        let window = webview.window();
        let scale = window.scale_factor().map_err(host_error)?;
        let size = window.inner_size().map_err(host_error)?;
        let bounds = clamp(
            bounds,
            f64::from(size.width) / scale,
            f64::from(size.height) / scale,
        );
        webview
            .set_position(LogicalPosition::new(bounds.x, bounds.y))
            .map_err(host_error)?;
        webview
            .set_size(LogicalSize::new(bounds.width, bounds.height))
            .map_err(host_error)?;
        webview.show().map_err(host_error)
    }

    fn close(&self, label: &str) -> Result<(), PreviewHostError> {
        // A webview that cannot be closed may still exist: its entry and
        // data directory stay, and the caller keeps the label reserved.
        if let Some(webview) = self.app.get_webview(label) {
            webview.close().map_err(host_error)?;
        }
        if let Some(view) = self.views().remove(label) {
            remove_data_dir(&view.data);
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewBounds {
    pub(crate) x: f64,
    pub(crate) y: f64,
    pub(crate) width: f64,
    pub(crate) height: f64,
}

impl From<PreviewBounds> for Bounds {
    fn from(b: PreviewBounds) -> Self {
        Self {
            x: b.x,
            y: b.y,
            width: b.width,
            height: b.height,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PreviewFailureClass {
    TunnelNotRunning,
    DnsError,
    TlsError,
    ServiceNotResponding,
    /// Refused over SSH with the cause not known: DNS cannot be told from
    /// a stopped service.
    RemoteUnknown,
}

/// What the tab hears from the view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum PreviewEventSpec {
    /// A load on the checked loopback origin. Only a finished address within the path limit is sent.
    Page {
        address: Option<String>,
        loading: bool,
    },
    /// A navigation, popup or download the view refused. `url` is cleaned,
    /// has no query, fragment or user part, and is cut to 200 bytes.
    /// `suppressed` counts the reports dropped since the last one sent.
    Blocked { url: String, suppressed: u32 },
    /// A load failed, by class.
    Failed {
        class: PreviewFailureClass,
        message: String,
    },
}

impl From<PreviewEvent> for PreviewEventSpec {
    fn from(event: PreviewEvent) -> Self {
        match event {
            PreviewEvent::Page { address, loading } => Self::Page { address, loading },
            PreviewEvent::Blocked { url, suppressed } => Self::Blocked { url, suppressed },
            PreviewEvent::Failed(failure) => {
                let (class, message) = match failure {
                    PreviewFailure::TunnelNotRunning => (
                        PreviewFailureClass::TunnelNotRunning,
                        "Tunnel not running".to_owned(),
                    ),
                    PreviewFailure::DnsError => (
                        PreviewFailureClass::DnsError,
                        "The name of the service did not resolve".to_owned(),
                    ),
                    PreviewFailure::TlsError => (
                        PreviewFailureClass::TlsError,
                        "The service answers TLS to a plain request".to_owned(),
                    ),
                    PreviewFailure::RemoteUnknown => (
                        PreviewFailureClass::RemoteUnknown,
                        tauminus_domain::REMOTE_UNKNOWN_TEXT.to_owned(),
                    ),
                    PreviewFailure::ServiceNotResponding(cause) => {
                        (PreviewFailureClass::ServiceNotResponding, cause)
                    }
                };
                Self::Failed { class, message }
            }
        }
    }
}

/// An open preview, as the tab needs it.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewOpenedSpec {
    /// Names this open, to pass to the other commands. Opaque, and never
    /// the id of a later open. The webview's label stays in the backend.
    pub(crate) id: String,
    /// `http://127.0.0.1:<port>`, the only origin the view loads.
    pub(crate) origin: String,
}

impl From<PreviewError> for CommandError {
    fn from(error: PreviewError) -> Self {
        let message = error.to_string();
        let code = match error {
            PreviewError::TooMany | PreviewError::ProjectHasOne => ErrorCode::LimitReached,
            PreviewError::TunnelNotRunning | PreviewError::OwnServer => ErrorCode::NotAllowed,
            PreviewError::PageGone => ErrorCode::Cancelled,
            PreviewError::CloseFailed(_) => ErrorCode::Busy,
            PreviewError::NeedsConfirmation => ErrorCode::NeedsConfirmation,
            PreviewError::NotPreviewable => ErrorCode::Unsupported,
            PreviewError::Tunnel(_) => ErrorCode::ConnectFailed,
            PreviewError::Host(_) => ErrorCode::Unavailable,
            PreviewError::NoSuchPreview(_) => ErrorCode::NotFound,
            PreviewError::Navigation(_) => ErrorCode::InvalidArgument,
        };
        Self::new(code, message)
    }
}

/// The id a command was given, as the use case names it.
fn parse_id(id: &str) -> Result<tauminus_app::PreviewId, CommandError> {
    id.parse().map_err(|_| invalid("not a preview id"))
}

fn invalid(error: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::InvalidArgument, error.to_string())
}

/// The running rule `rule` as the app knows it: the host that runs it, and
/// whether that host carries the `prod` tag. The caller names a project and
/// a rule, never a host or a destination. The saved rule must belong to the
/// project.
async fn resolve(
    hosts: &crate::hosts::Hosts,
    forwards: &tauminus_app::Forwards,
    project: &ProjectId,
    rule: &ForwardId,
) -> Result<(HostId, bool), CommandError> {
    let book = hosts.book()?;
    // Rule ids are scoped per host, so every host that runs this id is a
    // candidate, and the project of its saved rule decides.
    let mut candidates = Vec::new();
    for state in forwards
        .list()
        .into_iter()
        .filter(|s| s.rule == *rule && s.phase == tauminus_app::Phase::Active)
    {
        let saved = book
            .forward_rules(&state.host)
            .await
            .ok()
            .and_then(|rules| rules.into_iter().find(|r| r.id == *rule));
        if let Some(saved) = saved {
            candidates.push((state.host, saved.project));
        }
    }
    let host = pick_host(candidates, project)?;
    let prod = book
        .reading()
        .await
        .host(&host)
        .is_some_and(|h| h.tags().iter().any(|t| t.as_str() == PROD_TAG));
    Ok((host, prod))
}

/// The one host whose running rule belongs to `project`. None is a rule
/// that is not running or belongs to another project, and more than one is
/// refused rather than guessed.
pub(crate) fn pick_host(
    candidates: Vec<(HostId, Option<ProjectId>)>,
    project: &ProjectId,
) -> Result<HostId, CommandError> {
    let mut mine = candidates
        .into_iter()
        .filter(|(_, p)| p.as_ref() == Some(project))
        .map(|(host, _)| host);
    match (mine.next(), mine.next()) {
        (Some(host), None) => Ok(host),
        (None, _) => Err(CommandError::new(
            ErrorCode::NotAllowed,
            "Tunnel not running, or the rule belongs to another project",
        )),
        (Some(_), Some(_)) => Err(CommandError::new(
            ErrorCode::NotAllowed,
            "this rule id runs on more than one host of the project",
        )),
    }
}

/// Opens the preview of a running local rule over the tab's area. The tab
/// passes the project, the rule and where to draw; the host, the
/// destination and the address come from the app. Fails with `notAllowed`
/// and the text "Tunnel not running" when the rule is not Active, and with
/// `needsConfirmation` for a prod host until `confirm_prod` is set.
/// `on_event` hears about blocked navigations and failed loads.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri passes each IPC argument separately"
)]
pub(crate) async fn preview_open(
    hosts: State<'_, crate::hosts::Hosts>,
    forwards: State<'_, Arc<tauminus_app::Forwards>>,
    previews: State<'_, Arc<Previews>>,
    project: String,
    rule: String,
    bounds: PreviewBounds,
    confirm_prod: bool,
    allow_writes: bool,
    on_event: Channel<PreviewEventSpec>,
) -> Result<PreviewOpenedSpec, CommandError> {
    require_native_checks(NATIVE_CHECKED)?;
    // Before anything is resolved: a reload of the main page while this
    // waits makes the open stale, and it registers nothing.
    let epoch = previews.page_epoch();
    let project = ProjectId::parse(&project).map_err(invalid)?;
    let rule = ForwardId::parse(&rule).map_err(invalid)?;
    let (host, prod) = resolve(&hosts, &forwards, &project, &rule).await?;
    let opened = previews
        .open(OpenPreview {
            project,
            host,
            rule,
            prod,
            confirmed: confirm_prod,
            allow_writes,
            bounds: bounds.into(),
            epoch,
            events: Arc::new(move |event| {
                let _ = on_event.send(PreviewEventSpec::from(event));
            }),
        })
        .await?;
    Ok(PreviewOpenedSpec {
        id: opened.id.to_string(),
        origin: opened.origin,
    })
}

/// Loads a path of the preview, or an address whose origin is the
/// preview's or the rule's destination, which becomes a path. Any other
/// address is refused with "outside this preview" and reported to the tab.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn preview_navigate(
    previews: State<'_, Arc<Previews>>,
    id: String,
    address: String,
) -> Result<(), CommandError> {
    Ok(previews.navigate(parse_id(&id)?, &address)?)
}

/// Reloads the page. Its cookies stay.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn preview_reload(
    previews: State<'_, Arc<Previews>>,
    id: String,
) -> Result<(), CommandError> {
    Ok(previews.reload(parse_id(&id)?)?)
}

#[cfg(target_os = "linux")]
mod design_pick;

/// Captures sanitized element context from the selected preview on user request.
#[tauri::command]
#[specta::specta]
pub(crate) async fn preview_pick_element(
    previews: State<'_, Arc<Previews>>,
    id: String,
) -> Result<Option<String>, CommandError> {
    require_native_checks(NATIVE_CHECKED)?;
    Ok(previews.pick_element(parse_id(&id)?).await?)
}

/// Moves the view with its tab, in logical pixels of the main window. The
/// backend clamps it to the window.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn preview_place(
    previews: State<'_, Arc<Previews>>,
    id: String,
    bounds: PreviewBounds,
) -> Result<(), CommandError> {
    Ok(previews.place(parse_id(&id)?, bounds.into())?)
}

/// Closes the view and its listener. The tunnel keeps running and no
/// command runs on the host. False when no such view was open.
#[tauri::command]
#[specta::specta]
pub(crate) async fn preview_close(
    previews: State<'_, Arc<Previews>>,
    id: String,
) -> Result<bool, CommandError> {
    Ok(previews.close(parse_id(&id)?).await)
}

/// The native engine checks drive a real WebKitGTK webview from a test
/// thread, with a Tauri builder call that macOS does not expose. The module
/// is built for Linux test targets alone until a harness for another engine
/// exists.
#[cfg(all(test, target_os = "linux"))]
mod native;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use native::on_private_display_checked;
#[cfg(test)]
mod tests;
