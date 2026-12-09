// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The preview view (ADR 0046): a child webview over the preview tab that
//! loads one forward of a running local rule through a listener of its
//! own.
//!
//! The use case owns what the ADR keeps out of the page's reach. It
//! resolves the host and the destination from the running rule, never from
//! the caller. It opens a second listener in preview mode, so the tunnel's
//! own listener, state and connections never change, and closing the view
//! closes only that listener. Up to 8 previews open at once, one per
//! project.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tauminus_domain::{
    Destination, ForwardId, HostId, NavigationError, PreviewFailure, ProjectId, RefusalClass,
    address_path, preview_origin, report_url,
};
use thiserror::Error;
use tokio::sync::watch;

use crate::forwards::{Forwards, PreviewSourceError};
use crate::ports::{BoxFuture, TunnelError};

/// Previews open at once.
pub const MAX_PREVIEWS: usize = 8;
/// How long closing a preview waits for its port to be free.
const RELEASE: Duration = Duration::from_secs(2);

/// What a preview listener counted and last saw.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PreviewStatus {
    /// Requests refused, by [`RefusalClass::index`].
    pub refused: [u64; RefusalClass::COUNT],
    /// The Host value of the last refused request, cleaned and cut to 64
    /// bytes. Never a cookie, a header, a path or a query.
    pub last_host: Option<String>,
    /// Connections carried now.
    pub open: usize,
    /// Why the last load failed, until the next one works.
    pub failure: Option<PreviewFailure>,
    /// The listener has ended for good: its connection closed, or an open
    /// stayed unanswered past the bound. The view on it is retired.
    pub ended: bool,
}

impl PreviewStatus {
    /// How many requests were refused for `class`.
    pub fn refused(&self, class: RefusalClass) -> u64 {
        self.refused[class.index()]
    }
}

/// A preview listener on 127.0.0.1. Dropping it closes the listener and
/// every connection it carries.
#[derive(Debug)]
pub struct PreviewListener {
    port: u16,
    status: watch::Receiver<PreviewStatus>,
    stop: watch::Sender<()>,
    finished: watch::Receiver<()>,
}

impl PreviewListener {
    /// `stop` is dropped with the listener, which the adapter's tasks
    /// watch. The senders of `finished` live in the tasks that hold the
    /// socket, so it closes once the port is free.
    pub fn new(
        port: u16,
        status: watch::Receiver<PreviewStatus>,
        stop: watch::Sender<()>,
        finished: watch::Receiver<()>,
    ) -> Self {
        Self {
            port,
            status,
            stop,
            finished,
        }
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn status(&self) -> PreviewStatus {
        self.status.borrow().clone()
    }

    pub fn watch(&self) -> watch::Receiver<PreviewStatus> {
        self.status.clone()
    }

    /// Closes the listener and waits, at most `limit`, until its port is
    /// free.
    pub async fn stop(self, limit: Duration) {
        let Self {
            stop, mut finished, ..
        } = self;
        drop(stop);
        let _ =
            tokio::time::timeout(limit, async { while finished.changed().await.is_ok() {} }).await;
    }
}

/// Opens a preview listener for one running local rule, over the
/// connection the rule runs on. The argument is `read_only`: only `GET`,
/// `HEAD` and `OPTIONS` pass, and no upgrade (a prod host without Allow
/// writes).
#[derive(Clone)]
pub struct PreviewStarter(
    Arc<dyn Fn(bool) -> BoxFuture<'static, Result<PreviewListener, TunnelError>> + Send + Sync>,
);

impl PreviewStarter {
    pub fn new(
        start: impl Fn(bool) -> BoxFuture<'static, Result<PreviewListener, TunnelError>>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self(Arc::new(start))
    }

    pub fn start(
        &self,
        read_only: bool,
    ) -> BoxFuture<'static, Result<PreviewListener, TunnelError>> {
        (self.0)(read_only)
    }
}

impl fmt::Debug for PreviewStarter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PreviewStarter")
    }
}

/// Where the view sits, in logical pixels of the main window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// What the tab is told about the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PreviewEvent {
    /// A load on the checked origin. Only a finished, navigable address is sent.
    Page {
        address: Option<String>,
        loading: bool,
    },
    /// A navigation the view refused: a link, a script, a redirect, a
    /// popup or a download. The URL is cleaned, has no query, fragment or
    /// user part, and is cut to 200 bytes. `suppressed` counts the reports
    /// of this view that were dropped since the last one that was sent, so
    /// a page that navigates in a loop cannot flood the tab.
    Blocked { url: String, suppressed: u32 },
    /// A load failed, by class.
    Failed(PreviewFailure),
}

/// Where events go: the channel of the tab that opened the view.
pub type PreviewEvents = Arc<dyn Fn(PreviewEvent) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0}")]
pub struct PreviewHostError(pub String);

/// The windowing side of the view: a bare child webview with no capability
/// and no way into the app. Implemented where Tauri is known.
pub trait PreviewHost: Send + Sync {
    /// Creates the webview `label` over `bounds`, on `about:blank`. The
    /// host allows navigation to `http://127.0.0.1:<port>` only, and
    /// reports every refusal to `events`.
    ///
    /// # Errors
    ///
    /// When the window cannot hold another view.
    fn create(
        &self,
        label: &str,
        port: u16,
        bounds: Bounds,
        events: PreviewEvents,
    ) -> Result<(), PreviewHostError>;

    /// Loads `url`, which the use case built from the preview's origin.
    fn navigate(&self, label: &str, url: &str) -> Result<(), PreviewHostError>;

    fn reload(&self, label: &str) -> Result<(), PreviewHostError>;

    /// Starts a bounded element selection in an isolated browser world.
    fn pick_element(
        &self,
        _label: &str,
        _port: u16,
        _reply: tokio::sync::oneshot::Sender<Result<Option<String>, PreviewHostError>>,
    ) -> Result<(), PreviewHostError> {
        Err(PreviewHostError(
            "Element selection is unavailable on this platform.".into(),
        ))
    }

    /// Moves the view, clamped to the window.
    fn place(&self, label: &str, bounds: Bounds) -> Result<(), PreviewHostError>;

    /// Destroys the webview and its data directory. Does nothing for an
    /// unknown label.
    ///
    /// # Errors
    ///
    /// When the webview could not be closed and may still exist. The
    /// caller then keeps the label reserved and tries again.
    fn close(&self, label: &str) -> Result<(), PreviewHostError>;
}

#[derive(Debug, Error)]
pub enum PreviewError {
    #[error("at most {MAX_PREVIEWS} previews can be open")]
    TooMany,
    #[error("this project already has a preview open")]
    ProjectHasOne,
    /// The rule is stopped, starting or failed, or its connection dropped.
    #[error("Tunnel not running")]
    TunnelNotRunning,
    #[error("only a local rule has a preview")]
    NotPreviewable,
    #[error("this service is the app's own dev server")]
    OwnServer,
    #[error("a prod host asks first: this page can send requests to its service")]
    NeedsConfirmation,
    #[error(transparent)]
    Tunnel(TunnelError),
    #[error(transparent)]
    Host(#[from] PreviewHostError),
    /// The id is not an open preview: it was closed, or never was.
    #[error("no preview {0}")]
    NoSuchPreview(PreviewId),
    /// An earlier preview of this project could not be closed and may still
    /// exist, so a new one waits for it.
    #[error("the earlier preview of this project could not be closed: {0}")]
    CloseFailed(String),
    /// The page that asked reloaded while the open was pending.
    #[error("the page reloaded while the preview opened")]
    PageGone,
    #[error(transparent)]
    Navigation(#[from] NavigationError),
}

/// What opening a preview needs from the caller.
pub struct OpenPreview {
    pub project: ProjectId,
    pub host: HostId,
    pub rule: ForwardId,
    /// The host carries the `prod` tag.
    pub prod: bool,
    /// The user confirmed the prod dialog for this destination.
    pub confirmed: bool,
    /// Allow writes was set for this view.
    pub allow_writes: bool,
    pub bounds: Bounds,
    pub events: PreviewEvents,
    /// [`Previews::page_epoch`] as it was when the caller began, before it
    /// resolved anything. An open whose epoch is no longer current is for
    /// a page that is gone and registers nothing.
    pub epoch: u64,
}

impl fmt::Debug for OpenPreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenPreview")
            .field("project", &self.project)
            .field("host", &self.host)
            .field("rule", &self.rule)
            .field("prod", &self.prod)
            .finish_non_exhaustive()
    }
}

/// Identifies one open of a preview, for as long as the app runs.
pub type PreviewId = u64;

/// An open preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewOpened {
    /// Names this open and no other, for every later call. It only grows,
    /// so the id of a closed preview is never the id of its successor. The
    /// webview's own label stays inside.
    pub id: PreviewId,
    pub port: u16,
    /// `http://127.0.0.1:<port>`.
    pub origin: String,
}

struct Slot {
    /// Tells this open from every later one that reuses the label.
    id: u64,
    /// Being torn down: the label stays taken until the webview and the
    /// listener are gone, and no command finds it.
    closing: bool,
    /// The native close failed: the webview may still exist, so the label
    /// stays reserved and the close is retried.
    close_failed: bool,
    close_attempts: u32,
    /// A close retry has claimed the slot: no other one starts until it
    /// finishes, and the label stays reserved meanwhile.
    retrying: bool,
    /// The page epoch the open began under. A reload retires the slots of
    /// older epochs and no others.
    epoch: u64,
    project: ProjectId,
    host: HostId,
    rule: ForwardId,
    /// Absent while the listener starts.
    open: Option<Open>,
}

struct Open {
    listener: PreviewListener,
    destination: Destination,
    events: PreviewEvents,
}

#[derive(Default)]
struct Table {
    slots: HashMap<String, Slot>,
    /// The id of the last open, which only grows.
    last_id: u64,
}

impl Table {
    /// The smallest free `preview-<n>`.
    fn free_label(&self) -> Option<String> {
        (1..=MAX_PREVIEWS)
            .map(|n| format!("preview-{n}"))
            .find(|label| !self.slots.contains_key(label))
    }
}

pub struct Previews {
    forwards: Arc<Forwards>,
    host: Arc<dyn PreviewHost>,
    table: Arc<Mutex<Table>>,
    /// Bumped each time the main page reloads.
    epoch: std::sync::atomic::AtomicU64,
}

impl fmt::Debug for Previews {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Previews").finish_non_exhaustive()
    }
}

fn lock(table: &Mutex<Table>) -> std::sync::MutexGuard<'_, Table> {
    table.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Previews {
    pub fn new(forwards: Arc<Forwards>, host: Arc<dyn PreviewHost>) -> Self {
        Self {
            forwards,
            host,
            table: Arc::default(),
            epoch: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// The page's lifetime counter. A caller reads it before it resolves
    /// anything for an open and passes it in [`OpenPreview::epoch`].
    pub fn page_epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The main page reloaded or navigated: every tab it had is gone. Opens
    /// begun for the old page are refused from here on. Call it before
    /// [`Previews::close_all`], so no registration slips between.
    pub fn page_reloaded(&self) {
        self.epoch.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    fn page_is(&self, epoch: u64) -> bool {
        self.page_epoch() == epoch
    }

    /// Opens a preview of a running local rule.
    ///
    /// The rule must be Active. A prod host needs `confirmed`, and passes
    /// only reads and no WebSocket unless `allow_writes`. The label and the
    /// slot are taken before anything waits, so two opens never exceed
    /// [`MAX_PREVIEWS`] or give a project two views. A failure at any step
    /// gives the slot and the listener back.
    ///
    /// # Errors
    ///
    /// [`PreviewError`].
    pub async fn open(&self, request: OpenPreview) -> Result<PreviewOpened, PreviewError> {
        self.retry_failed_closes();
        self.recover_project(&request.project)?;
        if !self.page_is(request.epoch) {
            return Err(PreviewError::PageGone);
        }
        let source = self
            .forwards
            .preview_source(&request.host, &request.rule)
            .map_err(|error| match error {
                PreviewSourceError::NotRunning => PreviewError::TunnelNotRunning,
                PreviewSourceError::NotLocal => PreviewError::NotPreviewable,
            })?;
        if cfg!(debug_assertions) && is_own_dev_server(&source.destination) {
            return Err(PreviewError::OwnServer);
        }
        if request.prod && !request.confirmed {
            return Err(PreviewError::NeedsConfirmation);
        }
        let (label, id) = self.reserve(&request)?;
        let read_only = request.prod && !request.allow_writes;
        let listener = match source.starter.start(read_only).await {
            Ok(listener) => listener,
            Err(error) => {
                remove_slot(&self.table, &label, id);
                return Err(PreviewError::Tunnel(error));
            }
        };
        let port = listener.port();
        let watcher = listener.watch();
        // After the await: the page may have reloaded while it started.
        if !self.page_is(request.epoch) {
            listener.stop(RELEASE).await;
            remove_slot(&self.table, &label, id);
            return Err(PreviewError::PageGone);
        }
        if let Err(error) =
            self.host
                .create(&label, port, request.bounds, Arc::clone(&request.events))
        {
            listener.stop(RELEASE).await;
            remove_slot(&self.table, &label, id);
            return Err(error.into());
        }
        let events = Arc::clone(&request.events);
        // A close that came while the listener started is finished here,
        // for this open only: a later open of the label is not touched.
        let kept = {
            let mut table = lock(&self.table);
            match table.slots.get_mut(&label) {
                Some(slot)
                    if slot.id == id
                        && !slot.closing
                        && self.epoch.load(std::sync::atomic::Ordering::SeqCst)
                            == request.epoch =>
                {
                    slot.open = Some(Open {
                        listener,
                        destination: source.destination,
                        events: request.events,
                    });
                    None
                }
                _ => Some(listener),
            }
        };
        if let Some(listener) = kept {
            return Err(self
                .finish_cancelled(&label, id, request.epoch, listener)
                .await);
        }
        self.watch_failures(&label, id, &request.host, &request.rule, watcher, events);
        Ok(PreviewOpened {
            origin: preview_origin(port),
            id,
            port,
        })
    }

    /// Takes the label and the slot for an open, under the table lock the
    /// reload's teardown also takes.
    fn reserve(&self, request: &OpenPreview) -> Result<(String, PreviewId), PreviewError> {
        let mut table = lock(&self.table);
        if table
            .slots
            .values()
            .any(|s| !s.closing && s.project == request.project)
        {
            return Err(PreviewError::ProjectHasOne);
        }
        // Checked under the lock the reload's teardown also takes.
        if !self.page_is(request.epoch) {
            return Err(PreviewError::PageGone);
        }
        let label = table.free_label().ok_or(PreviewError::TooMany)?;
        table.last_id += 1;
        let id = table.last_id;
        table.slots.insert(
            label.clone(),
            Slot {
                id,
                closing: false,
                close_failed: false,
                close_attempts: 0,
                retrying: false,
                epoch: request.epoch,
                project: request.project.clone(),
                host: request.host.clone(),
                rule: request.rule.clone(),
                open: None,
            },
        );
        Ok((label, id))
    }

    /// An open that was closed, or whose page reloaded, while it started:
    /// the slot stays until the webview and the listener are gone.
    async fn finish_cancelled(
        &self,
        label: &str,
        id: PreviewId,
        epoch: u64,
        listener: PreviewListener,
    ) -> PreviewError {
        let closed = owns_slot(&self.table, label, id).then(|| self.host.close(label));
        listener.stop(RELEASE).await;
        match closed {
            Some(Err(error)) => note_close_failed(&self.table, &self.host, label, id, &error),
            _ => {
                remove_slot(&self.table, label, id);
            }
        }
        if self.page_is(epoch) {
            PreviewError::NoSuchPreview(id)
        } else {
            PreviewError::PageGone
        }
    }

    /// Tells the tab why a load failed, and asks the rule's service once
    /// whether it answers (at most once per 2 s per rule).
    fn watch_failures(
        &self,
        label: &str,
        id: u64,
        host: &HostId,
        rule: &ForwardId,
        mut status: watch::Receiver<PreviewStatus>,
        events: PreviewEvents,
    ) {
        let forwards = Arc::clone(&self.forwards);
        let table = Arc::clone(&self.table);
        let window = Arc::clone(&self.host);
        let (label, host, rule) = (label.to_owned(), host.clone(), rule.clone());
        tokio::spawn(async move {
            let mut last: Option<PreviewFailure> = None;
            while status.changed().await.is_ok() {
                let (failure, ended) = {
                    let seen = status.borrow_and_update();
                    (seen.failure.clone(), seen.ended)
                };
                // Only while this open is still the one on the label.
                let current = lock(&table)
                    .slots
                    .get(&label)
                    .is_some_and(|s| s.id == id && !s.closing);
                if !current {
                    return;
                }
                if failure != last {
                    last.clone_from(&failure);
                    if let Some(failure) = failure.clone() {
                        if matches!(
                            failure,
                            PreviewFailure::ServiceNotResponding(_) | PreviewFailure::RemoteUnknown
                        ) {
                            // On its own task: the probe is optional and must
                            // never delay the failure or the retirement below.
                            let (forwards, host, rule) =
                                (Arc::clone(&forwards), host.clone(), rule.clone());
                            tokio::spawn(async move {
                                let _ = forwards.preview_failed(&host, &rule).await;
                            });
                        }
                        events(PreviewEvent::Failed(failure));
                    }
                }
                // The listener is gone, with its connection or with an open
                // that never answered: the view would stay attached to an
                // address nothing serves.
                if ended || failure == Some(PreviewFailure::TunnelNotRunning) {
                    retire(&table, &window, id).await;
                    return;
                }
            }
        });
    }

    /// Loads an address typed in the tab or a path. Only the preview's
    /// origin and the rule's destination are accepted, and both become a
    /// path on the preview's origin. Anything else is reported to the tab
    /// as blocked and refused.
    ///
    /// # Errors
    ///
    /// [`PreviewError`].
    pub fn navigate(&self, id: PreviewId, text: &str) -> Result<(), PreviewError> {
        self.dispatch(id, |host, label, view| {
            match address_path(
                view.listener.port(),
                view.destination.host.as_str(),
                view.destination.port(),
                text,
            ) {
                Ok(path) => Ok(host.navigate(
                    label,
                    &format!("{}{path}", preview_origin(view.listener.port())),
                )?),
                Err(error) => {
                    (view.events)(PreviewEvent::Blocked {
                        url: report_url(text),
                        suppressed: 0,
                    });
                    Err(error.into())
                }
            }
        })
    }

    /// Reloads the page. Cookies and storage of the view stay.
    ///
    /// # Errors
    ///
    /// [`PreviewError`].
    pub fn reload(&self, id: PreviewId) -> Result<(), PreviewError> {
        self.dispatch(id, |host, label, _| Ok(host.reload(label)?))
    }

    /// Waits for a user-selected element of this exact open, then rechecks that
    /// it still exists before passing its untrusted text to the main window.
    ///
    /// # Errors
    /// A stale view, a failed native selection or an unresponsive engine.
    pub async fn pick_element(&self, id: PreviewId) -> Result<Option<String>, PreviewError> {
        let (send, receive) = tokio::sync::oneshot::channel();
        self.dispatch(id, |host, label, open| {
            Ok(host.pick_element(label, open.listener.port(), send)?)
        })?;
        let result = tokio::time::timeout(Duration::from_secs(35), receive)
            .await
            .map_err(|_| PreviewHostError("Element selection timed out.".into()))?
            .map_err(|_| PreviewHostError("The preview was closed.".into()))??;
        self.dispatch(id, |_, _, _| Ok(result))
    }

    /// Moves the view with its tab.
    ///
    /// # Errors
    ///
    /// [`PreviewError`].
    pub fn place(&self, id: PreviewId, bounds: Bounds) -> Result<(), PreviewError> {
        self.dispatch(id, |host, label, _| Ok(host.place(label, bounds)?))
    }

    /// Closes the view: the webview and its data go, and the preview
    /// listener closes. The tunnel rule is not touched, and no command runs
    /// on the host (spec 25 rule 6). False when no such preview was open.
    pub async fn close(&self, id: PreviewId) -> bool {
        self.retry_failed_closes();
        // A close the person asks for again after the passive retries gave
        // up is tried once more, not limited by their count.
        if let Some(label) = failed_label(&self.table, |s| s.id == id) {
            return retry_close(&self.table, &self.host, &label, id, true);
        }
        retire(&self.table, &self.host, id).await
    }

    /// The person opens a preview of a project whose earlier view could not
    /// be closed: one serialized attempt at that close, not limited by the
    /// passive retries. Success frees the label. Failure keeps it reserved
    /// and says so.
    fn recover_project(&self, project: &ProjectId) -> Result<(), PreviewError> {
        let Some((label, id)) = lock(&self.table)
            .slots
            .iter()
            .find(|(_, s)| s.close_failed && &s.project == project)
            .map(|(label, s)| (label.clone(), s.id))
        else {
            return Ok(());
        };
        if retry_close(&self.table, &self.host, &label, id, true) {
            Ok(())
        } else if lock(&self.table)
            .slots
            .get(&label)
            .is_some_and(|s| s.id == id)
        {
            Err(PreviewError::CloseFailed(format!("{label} is still open")))
        } else {
            Ok(())
        }
    }

    /// Tries again every native close that failed and is within its bound.
    fn retry_failed_closes(&self) {
        let failed: Vec<(String, PreviewId)> = lock(&self.table)
            .slots
            .iter()
            .filter(|(_, s)| s.close_failed && s.close_attempts < CLOSE_RETRIES)
            .map(|(label, s)| (label.clone(), s.id))
            .collect();
        for (label, id) in failed {
            retry_close(&self.table, &self.host, &label, id, false);
        }
    }

    /// Closes the views of pages that reloaded: the slots opened under an
    /// epoch older than the current one. A view opened for the new page
    /// stays, even when this runs after it was opened. O(n).
    pub async fn close_retired(&self) {
        let now = self.page_epoch();
        let ids: Vec<PreviewId> = lock(&self.table)
            .slots
            .values()
            .filter(|s| s.epoch < now)
            .map(|s| s.id)
            .collect();
        for id in ids {
            self.close(id).await;
        }
    }

    /// Closes every view, as at the end of the app.
    pub async fn close_all(&self) {
        let ids: Vec<PreviewId> = lock(&self.table).slots.values().map(|s| s.id).collect();
        for id in ids {
            self.close(id).await;
        }
    }

    /// What the preview's listener counted, for the dialog.
    pub fn status(&self, id: PreviewId) -> Option<PreviewStatus> {
        lock(&self.table)
            .slots
            .values()
            .find(|s| s.id == id && !s.closing)?
            .open
            .as_ref()
            .map(|open| open.listener.status())
    }

    /// The ids open, with their project, host and rule. O(n).
    pub fn list(&self) -> Vec<(PreviewId, ProjectId, HostId, ForwardId)> {
        let mut views: Vec<_> = lock(&self.table)
            .slots
            .iter()
            .filter(|(_, s)| !s.closing)
            .map(|(_, s)| (s.id, s.project.clone(), s.host.clone(), s.rule.clone()))
            .collect();
        views.sort_by_key(|view| view.0);
        views
    }

    /// Runs `call` on the view of open `id` with the table locked, so
    /// closing and reopening cannot slip between the lookup and the host
    /// call and aim it at a replacement that took the label. Retirement
    /// takes the same lock to start, and a retiring slot is not found. The
    /// host calls are quick and take no lock of this table.
    fn dispatch<T>(
        &self,
        id: PreviewId,
        call: impl FnOnce(&dyn PreviewHost, &str, &Open) -> Result<T, PreviewError>,
    ) -> Result<T, PreviewError> {
        let table = lock(&self.table);
        let (label, open) = table
            .slots
            .iter()
            .find(|(_, slot)| slot.id == id && !slot.closing)
            .and_then(|(label, slot)| Some((label, slot.open.as_ref()?)))
            .ok_or(PreviewError::NoSuchPreview(id))?;
        call(&*self.host, label, open)
    }
}

/// Whether the slot `label` still belongs to open `id`.
fn owns_slot(table: &Mutex<Table>, label: &str, id: u64) -> bool {
    lock(table).slots.get(label).is_some_and(|s| s.id == id)
}

/// Removes the slot `label` if it still belongs to open `id`.
fn remove_slot(table: &Mutex<Table>, label: &str, id: u64) -> bool {
    let mut table = lock(table);
    if table.slots.get(label).is_some_and(|s| s.id == id) {
        table.slots.remove(label);
        true
    } else {
        false
    }
}

/// Tears down open `id`: the webview, then the listener, and only then the
/// slot. The label stays taken until they are gone, so a later open cannot
/// meet a half-closed one, and an id that is not the slot's current one is
/// refused. When the open is still starting, it finishes the teardown
/// itself. When the webview cannot be closed, the slot stays with the label
/// reserved and the close is retried. False when there is nothing to close.
async fn retire(table: &Arc<Mutex<Table>>, host: &Arc<dyn PreviewHost>, id: PreviewId) -> bool {
    let (label, open) = {
        let mut table = lock(table);
        let Some((label, slot)) = table
            .slots
            .iter_mut()
            .find(|(_, slot)| slot.id == id && !slot.closing)
        else {
            return false;
        };
        slot.closing = true;
        let label = label.clone();
        match slot.open.take() {
            Some(open) => (label, open),
            None => return true,
        }
    };
    let closed = host.close(&label);
    open.listener.stop(RELEASE).await;
    match closed {
        Ok(()) => {
            remove_slot(table, &label, id);
        }
        Err(error) => note_close_failed(table, host, &label, id, &error),
    }
    true
}

/// How many times a failed native close is tried again, and how often.
const CLOSE_RETRIES: u32 = 5;
const CLOSE_RETRY_EVERY: Duration = Duration::from_millis(250);

/// The webview could not be closed and may still exist: the slot keeps its
/// label, and the close is retried in the background and on the next open
/// or close.
fn note_close_failed(
    table: &Arc<Mutex<Table>>,
    host: &Arc<dyn PreviewHost>,
    label: &str,
    id: PreviewId,
    error: &PreviewHostError,
) {
    tracing::warn!(%error, label, "could not close a preview view; keeping its label");
    {
        let mut table = lock(table);
        let Some(slot) = table.slots.get_mut(label).filter(|s| s.id == id) else {
            return;
        };
        slot.close_failed = true;
        slot.close_attempts = 1;
    }
    let (table, host, label) = (Arc::clone(table), Arc::clone(host), label.to_owned());
    tokio::spawn(async move {
        while lock(&table)
            .slots
            .get(&label)
            .is_some_and(|s| s.id == id && s.close_failed && s.close_attempts < CLOSE_RETRIES)
        {
            tokio::time::sleep(CLOSE_RETRY_EVERY).await;
            retry_close(&table, &host, &label, id, false);
        }
        if lock(&table).slots.get(&label).is_some_and(|s| s.id == id) {
            tracing::warn!(
                label,
                "gave up closing a preview view; its label stays reserved"
            );
        }
    });
}

/// The label of the failed-close slot `pick` selects, if any.
fn failed_label(table: &Mutex<Table>, pick: impl Fn(&Slot) -> bool) -> Option<String> {
    lock(table)
        .slots
        .iter()
        .find(|(_, s)| s.close_failed && pick(s))
        .map(|(label, _)| label.clone())
}

/// One more try at a failed native close, by one caller at a time: the
/// slot is claimed (`retrying`) under the table lock before the host is
/// called, so a second retrier finds it claimed and does nothing, and the
/// label stays reserved until this one finishes. The close can therefore
/// only ever reach the view of this slot, never a newer one on the label.
/// `user` lifts the limit on passive tries. True when the slot is gone.
fn retry_close(
    table: &Arc<Mutex<Table>>,
    host: &Arc<dyn PreviewHost>,
    label: &str,
    id: PreviewId,
    user: bool,
) -> bool {
    {
        let mut table = lock(table);
        match table.slots.get_mut(label) {
            Some(slot)
                if slot.id == id
                    && slot.close_failed
                    && !slot.retrying
                    && (user || slot.close_attempts < CLOSE_RETRIES) =>
            {
                slot.retrying = true;
            }
            Some(_) => return false,
            None => return true,
        }
    }
    if host.close(label).is_ok() {
        return remove_slot(table, label, id);
    }
    if let Some(slot) = lock(table).slots.get_mut(label).filter(|s| s.id == id) {
        slot.close_attempts += 1;
        slot.retrying = false;
    }
    false
}

/// In a debug build the app's own page loads from `localhost:1420`, which
/// Tauri counts as a local origin.
fn is_own_dev_server(destination: &Destination) -> bool {
    destination.port() == 1420
        && matches!(destination.host.as_str(), "localhost" | "127.0.0.1" | "::1")
}

#[cfg(test)]
mod tests;
