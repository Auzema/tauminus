// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The app's own view of a session: one at a time, and replaceable. A view
//! that attaches gets a checkpoint of the screen and then every byte after
//! it. The switch happens in the session's pump, between two events, so the
//! new view misses nothing and repeats nothing, and the old one hears nothing
//! more.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use tauminus_domain::{FlowControl, SessionId, SessionMeta, TerminalSize};
use tokio::sync::{mpsc, oneshot};
use tracing::debug;

use super::screen::ScreenHistory;
use super::{Pump, SessionError, SessionManager, SessionSlot, ShellState, lock};
use crate::ports::OutputSink;

/// The number of the view a session starts with. Later ones count up.
pub const FIRST_VIEW: u32 = 1;

pub(super) struct View {
    pub(super) number: u32,
    pub(super) sink: Box<dyn OutputSink>,
}

/// What view `view` has processed and the pump has not counted yet.
#[derive(Debug, Default)]
pub(super) struct Acks {
    pub(super) view: u32,
    pub(super) bytes: usize,
}

/// How a session's stream ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SessionEnd {
    /// The exit status, when the stream reported one.
    pub code: Option<u32>,
    /// The connection went; what ran may still run on its host.
    pub lost: bool,
}

impl SessionEnd {
    pub(super) fn report(self, sink: &dyn OutputSink) {
        if self.lost {
            sink.send_lost();
        } else {
            sink.send_exit(self.code);
        }
    }
}

/// What a view that attached to a session starts from. The checkpoint, the
/// output after it and the end come through the view's sink.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttachedView {
    /// Names this view in [`SessionManager::acknowledge`].
    pub view: u32,
    pub size: TerminalSize,
    /// Bytes of output the checkpoint includes: the next batch starts here.
    pub at: u64,
    /// Set when the stream had ended already.
    pub end: Option<SessionEnd>,
    pub shell: ShellState,
    pub meta: SessionMeta,
}

/// One session a view may attach to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    pub id: SessionId,
    pub meta: SessionMeta,
    /// It goes on when the app ends.
    pub outlives: bool,
    /// The release of what keeps it, where that can become a newer one.
    pub keeper: Option<String>,
    /// Set when its stream ended.
    pub end: Option<SessionEnd>,
    /// A view has shown that end. Its own tab may still ask for it; no other
    /// has to.
    pub seen: bool,
}

pub(super) enum ViewRequest {
    /// The view missed output and wants the screen as it is now.
    Recover(oneshot::Sender<Result<(), SessionError>>),
    Attach {
        view: View,
        reply: oneshot::Sender<Result<AttachedView, SessionError>>,
    },
}

impl ViewRequest {
    /// Answers a request the pump had not read when the stream ended.
    pub(super) fn answer_ended(self, id: SessionId, ended: &Mutex<EndedSessions>) {
        match self {
            Self::Recover(reply) => {
                let _ = reply.send(Err(SessionError::NotFound(id)));
            }
            Self::Attach { view, reply } => {
                let _ = reply.send(lock(ended).show(id, &view));
            }
        }
    }
}

/// A session whose stream ended.
struct Ended {
    screen: ScreenHistory,
    at: u64,
    meta: SessionMeta,
    end: SessionEnd,
    /// Held until a view has seen the end.
    unseen: Option<SessionSlot>,
    /// Orders the sessions by when they ended.
    order: u64,
}

/// Sessions that ended, until they are closed. One nobody has seen keeps its
/// session slot; of those seen, only the latest are kept. So this never holds
/// more than twice the session limit.
pub(super) struct EndedSessions {
    kept: HashMap<SessionId, Ended>,
    max_seen: usize,
    order: u64,
    /// The page now loaded, as [`SessionManager::page`] counts them.
    page: u64,
}

impl std::fmt::Debug for EndedSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EndedSessions")
            .field("kept", &self.kept.len())
            .finish_non_exhaustive()
    }
}

impl EndedSessions {
    pub(super) fn new(max_seen: usize) -> Self {
        Self {
            kept: HashMap::new(),
            max_seen,
            order: 0,
            page: 0,
        }
    }

    pub(super) fn keep(
        &mut self,
        id: SessionId,
        screen: ScreenHistory,
        at: u64,
        meta: SessionMeta,
        end: SessionEnd,
        unseen: Option<SessionSlot>,
    ) {
        self.order += 1;
        self.kept.insert(
            id,
            Ended {
                screen,
                at,
                meta,
                end,
                unseen,
                order: self.order,
            },
        );
        self.trim();
    }

    /// Forgets the oldest sessions seen past the limit. O(kept).
    fn trim(&mut self) {
        loop {
            let seen = self.kept.iter().filter(|(_, e)| e.unseen.is_none());
            if seen.clone().count() <= self.max_seen {
                return;
            }
            let Some(oldest) = seen.min_by_key(|(_, e)| e.order).map(|(id, _)| *id) else {
                return;
            };
            self.kept.remove(&oldest);
        }
    }

    pub(super) fn forget(&mut self, id: SessionId) -> bool {
        self.kept.remove(&id).is_some()
    }

    /// Gives `view` the last screen of `id` and how it ended. A page that
    /// went may have asked before it did. Its channel need not fail, and it
    /// must not count as having seen the end.
    fn show(&mut self, id: SessionId, view: &View) -> Result<AttachedView, SessionError> {
        if view.sink.page().is_some_and(|page| page != self.page) {
            return Err(SessionError::ViewReplaced);
        }
        let ended = self.kept.get_mut(&id).ok_or(SessionError::NotFound(id))?;
        let shell = ended.screen.shell();
        let drawn = match ended.screen.snapshot_with_above(true) {
            Ok(snapshot) => view.sink.send_screen(ended.at, snapshot),
            // Too much for the model to draw. How it ended still counts.
            Err(_) => true,
        };
        if !drawn {
            return Err(SessionError::ViewReplaced);
        }
        ended.end.report(&*view.sink);
        let attached = AttachedView {
            view: view.number,
            size: ended.screen.size(),
            at: ended.at,
            end: Some(ended.end),
            shell,
            meta: ended.meta.clone(),
        };
        ended.unseen = None;
        self.trim();
        Ok(attached)
    }
}

impl SessionManager {
    /// Shows session `id` in a new view: `sink` gets a checkpoint, then every
    /// byte after it, then the end. The view before it gets nothing from then
    /// on, so of two that attach in a row the last one stays. A session that
    /// ended gives its last screen and its end, as often as it is asked, until
    /// it is closed. Nothing is ever started.
    ///
    /// # Errors
    /// [`SessionError::NotFound`] for an id with no session, and
    /// [`SessionError::ViewReplaced`] when a later view, or a page load, came
    /// first.
    pub async fn attach_view(
        &self,
        id: SessionId,
        sink: impl OutputSink,
    ) -> Result<AttachedView, SessionError> {
        let page = sink.page();
        let mut sink: Box<dyn OutputSink> = Box::new(sink);
        loop {
            let (requests, number) = {
                let sessions = lock(&self.sessions);
                if page.is_some_and(|page| page != self.page.load(Ordering::Relaxed)) {
                    return Err(SessionError::ViewReplaced);
                }
                let Some(entry) = sessions.get(&id) else {
                    drop(sessions);
                    return lock(&self.ended).show(
                        id,
                        &View {
                            number: FIRST_VIEW,
                            sink,
                        },
                    );
                };
                // The pump gave up without a word: nobody would answer.
                if entry.views.is_closed() {
                    return Err(SessionError::NotFound(id));
                }
                // Numbered here, so the order of the calls decides which
                // view is the newest, not the order they reach the pump.
                let number = entry.control.last_view.fetch_add(1, Ordering::Relaxed) + 1;
                (entry.views.clone(), number)
            };
            let (reply, attached) = oneshot::channel();
            let view = View { number, sink };
            match requests.send(ViewRequest::Attach { view, reply }).await {
                Ok(()) => return attached.await.map_err(|_| SessionError::NotFound(id))?,
                // The stream ended meanwhile, and the pump reads no more
                // requests: the session is among the ended by now, or closed.
                Err(mpsc::error::SendError(ViewRequest::Attach { view, .. })) => sink = view.sink,
                Err(_) => return Err(SessionError::NotFound(id)),
            }
        }
    }

    /// Requests a checkpoint on the already-open local output channel.
    pub async fn recover_local_screen(&self, id: SessionId) -> Result<(), SessionError> {
        let requests = lock(&self.sessions)
            .get(&id)
            .ok_or(SessionError::NotFound(id))?
            .views
            .clone();
        let (reply, result) = oneshot::channel();
        requests
            .send(ViewRequest::Recover(reply))
            .await
            .map_err(|_| SessionError::NotFound(id))?;
        result.await.map_err(|_| SessionError::NotFound(id))?
    }

    /// The page now loaded, for [`OutputSink::page`]. Read it as a request
    /// from the page comes in, before anything is awaited.
    pub fn page(&self) -> u64 {
        self.page.load(Ordering::Relaxed)
    }

    /// The page is going, and every view with it: each session goes on
    /// unwatched until a view attaches. A session the old page asked for that
    /// has yet to start ends as it does, since no page will know its id.
    /// Returns how many sessions run on.
    pub fn page_gone(&self) -> usize {
        let sessions = lock(&self.sessions);
        let page = self.page.fetch_add(1, Ordering::Relaxed) + 1;
        lock(&self.ended).page = page;
        for entry in sessions.values() {
            // A dead page's channel need not fail, so the pump is told.
            let control = &entry.control;
            control
                .views_gone
                .store(control.last_view.load(Ordering::Relaxed), Ordering::Relaxed);
            control.view_gone.notify_one();
        }
        sessions.len()
    }

    /// Every session a view may attach to: those running, and those that
    /// ended and were not closed yet.
    pub fn list(&self) -> Vec<SessionSummary> {
        let mut list: Vec<_> = lock(&self.sessions)
            .iter()
            .map(|(id, entry)| {
                let terminator = entry.terminator.upgrade();
                SessionSummary {
                    id: *id,
                    meta: entry.meta.clone(),
                    outlives: terminator.as_ref().is_some_and(|one| one.outlives()),
                    keeper: terminator.and_then(|one| one.keeper()),
                    end: None,
                    seen: false,
                }
            })
            .collect();
        for (id, session) in &lock(&self.ended).kept {
            // One that ended since the first look is in both.
            if !list.iter().any(|one| one.id == *id) {
                list.push(SessionSummary {
                    id: *id,
                    meta: session.meta.clone(),
                    outlives: false,
                    keeper: None,
                    end: Some(session.end),
                    seen: session.unseen.is_none(),
                });
            }
        }
        list
    }
}

impl Pump {
    pub(super) fn answer_view(&mut self, request: ViewRequest) {
        match request {
            ViewRequest::Recover(reply) => {
                let _ = reply.send(self.recover_desktop());
            }
            ViewRequest::Attach { view, reply } => {
                let _ = reply.send(self.attach_view(view));
            }
        }
    }

    /// Nobody watches from here on. What was held for the view goes, and with
    /// nothing in flight the program is never paused.
    pub(super) fn drop_view(&mut self) {
        self.view = None;
        self.desktop_pending.clear();
        self.desktop_marks.clear();
        self.desktop_gapped = false;
        self.flow = FlowControl::new(self.watermarks);
    }

    pub(super) fn drop_gone_view(&mut self) {
        let gone = self.control.views_gone.load(Ordering::Relaxed);
        if self.view.as_ref().is_some_and(|view| view.number <= gone) {
            debug!(id = %self.id, "the page went; the session goes on unwatched");
            self.drop_view();
        }
    }

    fn attach_view(&mut self, view: View) -> Result<AttachedView, SessionError> {
        let newer = self
            .view
            .as_ref()
            .is_some_and(|current| current.number > view.number);
        if newer || view.number <= self.control.views_gone.load(Ordering::Relaxed) {
            return Err(SessionError::ViewReplaced);
        }
        self.drop_view();
        // The model has every byte received, a batch not yet sent included.
        // With no view the batch goes to the taps alone, once.
        self.flush();
        let (size, snapshot, shell, lacks_rows) = {
            let mut screen = lock(&self.control.screen);
            let lacks_rows = screen.lacks_rows();
            let snapshot = screen.snapshot_with_above(false);
            (screen.size(), snapshot, screen.shell(), lacks_rows)
        };
        if self.terminator.outlives() {
            view.sink.send_answered();
        }
        if self.control.away.load(Ordering::Relaxed) {
            view.sink.send_away(true);
        }
        if let Ok(snapshot) = snapshot {
            if !view.sink.send_screen(self.delivered, snapshot) {
                return Err(SessionError::ViewReplaced);
            }
        } else {
            // The view asks for the screen, is told there is none to draw, and
            // may go on from the next output, as after any other gap.
            self.desktop_gapped = true;
            view.sink.send_gap();
        }
        *lock(&self.control.acks) = Acks {
            view: view.number,
            bytes: 0,
        };
        let number = view.number;
        self.view = Some(view);
        if lacks_rows {
            // The view has the screen by now, and gets it again with them.
            self.terminator.replay();
        }
        if let Some(transfer) = &self.transfer {
            transfer.restate();
        }
        Ok(AttachedView {
            view: number,
            size,
            at: self.delivered,
            end: None,
            shell,
            meta: self.meta.clone(),
        })
    }
}
