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
    /// A navigation the view refused: a link, a script, a redirect, a
    /// popup or a download. The URL is cleaned and cut to 200 bytes.
    Blocked { url: String },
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

    /// Moves the view, clamped to the window.
    fn place(&self, label: &str, bounds: Bounds) -> Result<(), PreviewHostError>;

    /// Destroys the webview and its data directory. Does nothing for an
    /// unknown label.
    fn close(&self, label: &str);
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
        }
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
        let (label, id) = {
            let mut table = lock(&self.table);
            if table
                .slots
                .values()
                .any(|s| !s.closing && s.project == request.project)
            {
                return Err(PreviewError::ProjectHasOne);
            }
            let label = table.free_label().ok_or(PreviewError::TooMany)?;
            table.last_id += 1;
            let id = table.last_id;
            table.slots.insert(
                label.clone(),
                Slot {
                    id,
                    closing: false,
                    project: request.project.clone(),
                    host: request.host.clone(),
                    rule: request.rule.clone(),
                    open: None,
                },
            );
            (label, id)
        };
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
                Some(slot) if slot.id == id && !slot.closing => {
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
            // The slot stays until the webview and the listener are gone.
            if owns_slot(&self.table, &label, id) {
                self.host.close(&label);
            }
            listener.stop(RELEASE).await;
            remove_slot(&self.table, &label, id);
            return Err(PreviewError::NoSuchPreview(id));
        }
        self.watch_failures(&label, id, &request.host, &request.rule, watcher, events);
        Ok(PreviewOpened {
            origin: preview_origin(port),
            id,
            port,
        })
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
                        if matches!(failure, PreviewFailure::ServiceNotResponding(_)) {
                            let _ = forwards.preview_failed(&host, &rule).await;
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
        retire(&self.table, &self.host, id).await
    }

    /// Closes every view, as at the end of the app or when the main page
    /// reloads and every tab with it.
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
/// itself. False when there is nothing to close.
async fn retire(table: &Mutex<Table>, host: &Arc<dyn PreviewHost>, id: PreviewId) -> bool {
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
    host.close(&label);
    open.listener.stop(RELEASE).await;
    remove_slot(table, &label, id);
    true
}

/// In a debug build the app's own page loads from `localhost:1420`, which
/// Tauri counts as a local origin.
fn is_own_dev_server(destination: &Destination) -> bool {
    destination.port() == 1420
        && matches!(destination.host.as_str(), "localhost" | "127.0.0.1" | "::1")
}

#[cfg(test)]
mod tests;
