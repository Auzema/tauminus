// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Agent notifications are derived exclusively from the backend's live list.
use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use tauminus_app::agents::{AgentChange, AgentRow, ListEvent};
use tauminus_domain::agent_status::Activity;
use tauminus_domain::notify_gate::{Notice, NotifyGate};
use tauminus_domain::settings::Value;
use tauminus_domain::{HostRef, SessionKey};
use tauri::{AppHandle, Manager, Runtime, State};

use crate::agents::{AgentKeyView, AgentsState};
use crate::hosts::Hosts;
use crate::ipc::CommandError;
use crate::projects::ProjectsState;
use crate::settings::Settings;

pub(crate) struct AgentNotices {
    started: Instant,
    state: Mutex<Device>,
}

#[derive(Default)]
struct Device {
    gate: NotifyGate,
    pane: Option<SessionKey>,
    focused: bool,
}

impl Default for AgentNotices {
    fn default() -> Self {
        Self {
            started: Instant::now(),
            state: Mutex::default(),
        }
    }
}

impl AgentNotices {
    fn lock(&self) -> std::sync::MutexGuard<'_, Device> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub(crate) fn focus(&self, focused: bool) {
        let mut s = self.lock();
        s.focused = focused;
        let shown = s.pane.clone().filter(|_| focused);
        s.gate.shown(shown);
    }
    pub(crate) fn cancel_if(&self, key: &SessionKey, still_current: impl FnOnce() -> bool) {
        let mut device = self.lock();
        if still_current() {
            device.gate.cancel(key);
        }
    }
    pub(crate) fn seen_if(&self, key: &SessionKey, still_current: impl FnOnce() -> bool) {
        let mut device = self.lock();
        // A delayed acknowledgement cannot discard a newer pending notification.
        if still_current() {
            device.gate.seen(key);
        }
    }
}

/// The live agent pane currently selected on this device, if any.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn agent_notice_pane(
    notices: State<'_, AgentNotices>,
    key: Option<AgentKeyView>,
) -> Result<(), CommandError> {
    let key = key.map(SessionKey::try_from).transpose()?;
    let mut s = notices.lock();
    s.pane.clone_from(&key);
    let focused = s.focused;
    s.gate.shown(key.filter(|_| focused));
    Ok(())
}

/// Read this session's mute state, optionally changing it on this device.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn agent_notice_mute(
    notices: State<'_, AgentNotices>,
    agents: State<'_, AgentsState>,
    key: AgentKeyView,
    muted: Option<bool>,
) -> Result<bool, CommandError> {
    let key = SessionKey::try_from(key)?;
    if !agents.sessions.is_agent(&key) {
        return Ok(false);
    }
    let mut state = notices.lock();
    if let Some(muted) = muted {
        state.gate.mute(&key, muted);
    }
    Ok(state.gate.is_muted(&key))
}

#[derive(Clone, PartialEq, Eq)]
struct Observation {
    activity: Activity,
    serial: u64,
    input: Option<tauminus_domain::agent_status::InputKind>,
    /// Identifies the question and offered keys observed by the pending delivery.
    question: Option<(tauminus_domain::agent_status::HostTime, u64)>,
    stale: bool,
}

impl From<&AgentRow> for Observation {
    fn from(row: &AgentRow) -> Self {
        Self {
            activity: row.state.activity(),
            serial: row.state.result_serial(),
            input: row.state.input_kind(),
            question: row
                .question
                .as_ref()
                .map(|(at, _)| (*at, row.state.prompt_revision())),
            stale: row.state.is_stale(),
        }
    }
}

pub(crate) fn watch<R: Runtime>(app: AppHandle<R>) {
    let mut list = app.state::<AgentsState>().sessions.subscribe();
    tauri::async_runtime::spawn(async move {
        let mut watcher = Watcher::default();
        while let Some(event) = list.next().await {
            watcher.observe(&app, event, show_native);
        }
    });
}

#[derive(Default)]
struct Watcher {
    known: HashMap<SessionKey, Observation>,
    timers: HashMap<SessionKey, tauri::async_runtime::JoinHandle<()>>,
}

impl Watcher {
    fn observe<R: Runtime>(
        &mut self,
        app: &AppHandle<R>,
        event: ListEvent,
        show: impl FnOnce(&AppHandle<R>, &AgentNotification) + Send + 'static,
    ) {
        let notices = app.state::<AgentNotices>();
        match event {
            ListEvent::Rows(rows) => {
                for (_, timer) in self.timers.drain() {
                    timer.abort();
                }
                let snapshot: HashMap<_, _> = rows
                    .iter()
                    .map(|r| (r.key.clone(), Observation::from(r)))
                    .collect();
                let mut device = notices.lock();
                for key in self.known.keys() {
                    if snapshot.contains_key(key) {
                        device.gate.seen(key);
                    } else {
                        device.gate.remove(key);
                    }
                }
                self.known = snapshot;
            }
            ListEvent::Change(AgentChange::Removed(key)) => {
                self.known.remove(&key);
                if let Some(t) = self.timers.remove(&key) {
                    t.abort();
                }
                notices.lock().gate.remove(&key);
            }
            ListEvent::Change(AgentChange::Row(row, kind)) => {
                let kind = kind.filter(|notice| {
                    !matches!(notice, Notice::Completed | Notice::Failed) || row.unseen
                });
                let current = Observation::from(row.as_ref());
                let last = self.known.insert(row.key.clone(), current.clone());
                let finished = last
                    .as_ref()
                    .map_or(current.serial != 0, |l| l.serial != current.serial);
                let mut s = notices.lock();
                if current.stale || (finished && kind.is_none()) {
                    s.gate.seen(&row.key);
                    return;
                }
                if current.activity.is_working() && last.is_none_or(|l| !l.activity.is_working()) {
                    s.gate.working(&row.key);
                }
                let Some(kind) = kind else {
                    return;
                };
                let now = notices.started.elapsed();
                let Some(due) = s.gate.report(now, &row.key, kind) else {
                    return;
                };
                if let Some(t) = self.timers.remove(&row.key) {
                    t.abort();
                }
                let handle = app.clone();
                let key = row.key.clone();
                let project = row.project.clone();
                self.timers.insert(
                    row.key.clone(),
                    tauri::async_runtime::spawn(async move {
                        tokio::time::sleep(due.saturating_sub(now)).await;
                        deliver(handle, key, project, current, show).await;
                    }),
                );
            }
        }
    }
}

fn agent_body(host: &str, project: &str) -> String {
    super::notice_text(
        &format!("{host} / {project}"),
        120,
        cfg!(target_os = "linux"),
    )
}

fn enabled(
    book: &tauminus_app::settings::SettingsBook,
    id: &str,
    host: Option<&tauminus_domain::HostId>,
) -> bool {
    matches!(book.get(id, host), Ok((Value::Bool(true), _)))
}

async fn deliver<R: Runtime>(
    app: AppHandle<R>,
    key: SessionKey,
    project_id: Option<tauminus_domain::ProjectId>,
    witness: Observation,
    show: impl FnOnce(&AppHandle<R>, &AgentNotification) + Send + 'static,
) {
    if let Err(error) = tauri::async_runtime::spawn_blocking(move || {
        let Some(row) = app.state::<AgentsState>().sessions.row(&key) else {
            return;
        };
        if row.project != project_id || Observation::from(&row) != witness {
            return;
        }
        let saved_host = match &key.host {
            HostRef::Saved(id) => Some(id),
            HostRef::Local => None,
        };
        let settings = app.state::<Settings>();
        let Ok(book) = settings.book() else {
            return;
        };
        let notices = app.state::<AgentNotices>();
        let kind = notices.lock().gate.take(
            notices.started.elapsed(),
            &key,
            project_id.as_ref(),
            |kind| {
                (!matches!(kind, Notice::Completed | Notice::Failed) || row.unseen)
                    && tauminus_app::notify::permitted(book, kind.setting(), saved_host)
            },
        );
        let Some(kind) = kind else {
            return;
        };
        let sound = enabled(book, "notify.sound", None);
        show(
            &app,
            &AgentNotification {
                key,
                project: project_id,
                kind,
                sound,
            },
        );
    })
    .await
    {
        tracing::warn!(%error, "agent notification delivery task failed");
    }
}

struct AgentNotification {
    key: SessionKey,
    project: Option<tauminus_domain::ProjectId>,
    kind: Notice,
    sound: bool,
}

fn show_native<R: Runtime>(app: &AppHandle<R>, notice: &AgentNotification) {
    let host = match &notice.key.host {
        HostRef::Saved(id) => app
            .state::<Hosts>()
            .book()
            .ok()
            .and_then(|book| book.label(id))
            .map_or_else(|| id.as_str().to_owned(), |label| label.as_str().to_owned()),
        HostRef::Local => "This computer".to_owned(),
    };
    let project = notice
        .project
        .as_ref()
        .and_then(|id| app.state::<ProjectsState>().projects().ok()?.label(id))
        .map_or_else(
            || "Unassigned".to_owned(),
            |label| label.as_str().to_owned(),
        );
    let body = agent_body(&host, &project);
    let title = format!("Tauminus - {}", notice.kind.label());
    if let Err(error) = super::activity::native(app, &title, &body, notice.sound)
        .extra("agentSession", AgentKeyView::from(&notice.key))
        .show()
    {
        tracing::warn!(%error, "could not show agent notification");
    }
}

fn opened_session(action: &tauri_plugin_notification::ActionPerformed) -> Option<AgentKeyView> {
    if action.action_id() != "tap" {
        return None;
    }
    let key = action.notification()?.extra().get("agentSession")?;
    serde_json::from_value(key.clone()).ok()
}

pub(crate) fn listen<R: Runtime>(app: &AppHandle<R>) -> tauri_plugin_notification::Result<()> {
    use tauri_plugin_notification::NotificationExt as _;
    let handle = app.clone();
    app.notification().on_action(move |action| {
        if let Some(key) = opened_session(action) {
            activate_session(&handle, key);
        }
    })
}

pub(crate) fn activate_session<R: Runtime>(app: &AppHandle<R>, key: AgentKeyView) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        crate::lifecycle::restore_main_window(&handle);
        handle
            .state::<crate::lifecycle::LifecycleState>()
            .send(crate::lifecycle::LifecycleEvent::AgentNoticeOpened { key });
    }) {
        tracing::warn!(%error, "could not activate the agent notification on the main thread");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tauminus_domain::settings::Scope;

    pub(crate) fn enable_os_notices(app: &tauri::App<tauri::test::MockRuntime>) {
        let settings = app.state::<Settings>();
        tauri::async_runtime::block_on(settings.book().unwrap().write(
            &Scope::App,
            "notify.os",
            Value::Bool(true),
        ))
        .unwrap();
    }

    #[test]
    fn a_delayed_notice_cannot_consume_a_replacement_questions_delivery() {
        use std::sync::mpsc;
        use std::time::Duration;
        use tauminus_app::ports::PaneSignal;
        use tauminus_domain::agent_status::{Evidence, HostTime, InputKind, Stamp};
        use tauminus_domain::osc_status::{AgentQuestion, StatusState};
        use tauminus_domain::{RuntimeId, RuntimeInstance, SessionId};

        let (app, _scratch) = crate::ipc_tests::app("agent-notice-question-revision");
        enable_os_notices(&app);
        let agents = app.state::<AgentsState>();
        let key = SessionKey::new(
            HostRef::Local,
            RuntimeInstance::tmux(42, 1000),
            RuntimeId::parse("$1").unwrap(),
        );
        agents
            .sessions
            .discovered(key.clone(), None, None, None)
            .unwrap();
        let stream = SessionId::new(1);
        let slot = agents.sessions.reserve(&key).unwrap();
        agents.sessions.attach(slot, stream).unwrap();
        let report = |seq, choice| {
            agents
                .sessions
                .pane(
                    stream,
                    &PaneSignal::Question {
                        evidence: Evidence::Osc7501(
                            Stamp {
                                seq,
                                at: HostTime(100),
                            },
                            StatusState::Blocked(Some(InputKind::Question)),
                        ),
                        question: AgentQuestion {
                            text: "Choose".into(),
                            keys: vec![(choice, "Select".into())],
                        },
                    },
                )
                .unwrap();
            Observation::from(&agents.sessions.row(&key).unwrap())
        };
        let first = report(1, 'y');
        let current = report(2, 'n');
        let notices = app.state::<AgentNotices>();
        let due = notices
            .lock()
            .gate
            .report(Duration::ZERO, &key, Notice::NeedsInput)
            .unwrap();
        tauri::async_runtime::block_on(async {
            tokio::time::sleep(due.saturating_sub(notices.started.elapsed())).await;
        });
        let (shown, displays) = mpsc::channel();
        for (witness, expected) in [(first, None), (current, Some(Notice::NeedsInput))] {
            let shown = shown.clone();
            tauri::async_runtime::block_on(deliver(
                app.handle().clone(),
                key.clone(),
                None,
                witness,
                move |_, notice| {
                    shown.send(notice.kind).unwrap();
                },
            ));
            assert_eq!(displays.try_recv().ok(), expected);
        }
    }

    /// Schedule a candidate, then let the test run the real delivery check after Stop.
    pub(crate) fn pending_notice(
        app: &tauri::App<tauri::test::MockRuntime>,
        key: SessionKey,
    ) -> impl FnOnce() -> Option<Notice> {
        let row = app.state::<AgentsState>().sessions.row(&key).unwrap();
        let witness = Observation::from(&row);
        let notices = app.state::<AgentNotices>();
        let now = notices.started.elapsed();
        assert_eq!(
            notices.lock().gate.report(now, &key, Notice::NeedsInput),
            Some(now)
        );
        let app = app.handle().clone();
        move || {
            let (tx, rx) = std::sync::mpsc::channel();
            tauri::async_runtime::block_on(deliver(
                app,
                key,
                row.project,
                witness,
                move |_, notice| {
                    tx.send(notice.kind).unwrap();
                },
            ));
            rx.try_recv().ok()
        }
    }

    fn permission_event(
        agent: tauminus_domain::agent_launch::LaunchToken,
        offset: u64,
    ) -> tauminus_app::ports::JournalItem {
        use tauminus_app::ports::JournalItem;
        use tauminus_domain::agent_journal::Position;
        use tauminus_domain::agent_status::{Evidence, HookReport, HostTime, InputKind, Stamp};

        JournalItem::Evidence {
            agent,
            evidence: Evidence::Hook(
                Stamp {
                    seq: 1,
                    at: HostTime(10),
                },
                HookReport::NeedsInput(Some(InputKind::Permission)),
            ),
            position: Position {
                generation: 1,
                offset,
            },
            restart: 0,
        }
    }

    #[test]
    fn quiet_mode_keeps_the_needs_input_mark_and_only_suppresses_native_display() {
        use std::sync::{Arc, mpsc};
        use std::time::Duration;
        use tauminus_domain::agent_launch::LaunchToken;
        use tauminus_domain::{RuntimeId, RuntimeInstance};

        let (app, _scratch) = crate::ipc_tests::app("quiet-agent-mark");
        enable_os_notices(&app);
        let sessions = &app.state::<AgentsState>().sessions;
        let shown = Arc::new(Mutex::new(Vec::new()));
        let (marks_tx, marks) = mpsc::channel();
        let channel = tauri::ipc::Channel::new(move |body| {
            let tauri::ipc::InvokeResponseBody::Json(text) = body else {
                panic!("expected a list event")
            };
            marks_tx
                .send(serde_json::from_str::<serde_json::Value>(&text).unwrap())
                .unwrap();
            Ok(())
        });
        crate::agents::agent_list(app.state(), channel).unwrap();
        let timeout = Duration::from_secs(5);
        assert_eq!(marks.recv_timeout(timeout).unwrap()["kind"], "rows");

        let mut list = sessions.subscribe();
        let mut watcher = Watcher::default();
        let next = |watcher: &mut Watcher, list: &mut tauminus_app::agents::AgentList| {
            let event = tauri::async_runtime::block_on(async {
                tokio::time::timeout(timeout, list.next())
                    .await
                    .unwrap()
                    .unwrap()
            });
            let shown = Arc::clone(&shown);
            watcher.observe(app.handle(), event, move |_, notice| {
                shown
                    .lock()
                    .unwrap()
                    .push((AgentKeyView::from(&notice.key), notice.kind));
            });
        };
        next(&mut watcher, &mut list);
        for (id, quiet) in [(1u8, true), (2, false)] {
            let key = SessionKey::new(
                HostRef::Local,
                RuntimeInstance::tmux(42, 1000),
                RuntimeId::parse(&format!("${id}")).unwrap(),
            );
            let agent = LaunchToken::from_bytes([id; 16]);
            let settings = app.state::<Settings>();
            tauri::async_runtime::block_on(settings.book().unwrap().write(
                &Scope::App,
                "notify.quiet",
                Value::Bool(quiet),
            ))
            .unwrap();
            sessions
                .discovered(key.clone(), Some(agent.clone()), None, None)
                .unwrap();
            next(&mut watcher, &mut list);
            let before = marks.recv_timeout(timeout).unwrap();
            assert_ne!(before["row"]["activity"], "needsInput");

            sessions.journal(&HostRef::Local, permission_event(agent, u64::from(id)));
            next(&mut watcher, &mut list);
            let delivery = watcher
                .timers
                .remove(&key)
                .expect("input schedules a delivery decision");
            tauri::async_runtime::block_on(async {
                tokio::time::timeout(timeout, delivery)
                    .await
                    .unwrap()
                    .unwrap();
            });

            let update = marks.recv_timeout(timeout).unwrap();
            assert_eq!(update["attention"], "needsInput");
            let row = &update["row"];
            let view = AgentKeyView::from(&key);
            assert_eq!(row["key"], serde_json::to_value(&view).unwrap());
            assert_eq!(row["activity"], "needsInput");
            assert_eq!(row["inputKind"], "permission");
            assert_eq!(row["stale"], false);
            let displayed = shown.lock().unwrap();
            if quiet {
                assert!(displayed.is_empty());
            } else {
                assert_eq!(displayed.as_slice(), [(view, Notice::NeedsInput)]);
            }
        }
    }

    #[test]
    fn only_the_acknowledged_result_cancels_the_pending_notice() {
        use std::time::Duration;
        use tauminus_app::ports::JournalItem;
        use tauminus_domain::agent_journal::Position;
        use tauminus_domain::agent_launch::LaunchToken;
        use tauminus_domain::agent_status::{Evidence, HookReport, HostTime, Outcome, Stamp};
        use tauminus_domain::{RuntimeId, RuntimeInstance};

        let (app, _scratch) = crate::ipc_tests::app("agent-notice-observed-result");
        let key = SessionKey::new(
            HostRef::Local,
            RuntimeInstance::tmux(42, 1000),
            RuntimeId::parse("$1").unwrap(),
        );
        let agents = app.state::<AgentsState>();
        let token = LaunchToken::from_bytes([1; 16]);
        agents
            .sessions
            .discovered(key.clone(), Some(token.clone()), None, None)
            .unwrap();
        for (seq, report) in [
            (1, HookReport::Working),
            (2, HookReport::TurnEnded(Outcome::Completed)),
        ] {
            agents.sessions.journal(
                &HostRef::Local,
                JournalItem::Evidence {
                    agent: token.clone(),
                    evidence: Evidence::Hook(
                        Stamp {
                            seq,
                            at: HostTime(seq),
                        },
                        report,
                    ),
                    position: Position {
                        generation: 1,
                        offset: seq,
                    },
                    restart: 0,
                },
            );
        }
        let serial = agents.sessions.row(&key).unwrap().state.result_serial();
        assert!(serial > 0);
        let notices = app.state::<AgentNotices>();
        let other = SessionKey::new(
            HostRef::Local,
            RuntimeInstance::tmux(42, 1000),
            RuntimeId::parse("$2").unwrap(),
        );
        agents
            .sessions
            .discovered(other.clone(), None, None, None)
            .unwrap();
        let due = notices
            .lock()
            .gate
            .report(Duration::ZERO, &key, Notice::Completed)
            .unwrap();
        crate::agents::agent_seen(
            app.state(),
            app.state(),
            AgentKeyView::from(&other),
            Some(crate::layout::PaneLayoutClass::Desktop),
            Some("0".into()),
        )
        .unwrap();
        assert_eq!(
            notices.lock().gate.take(due, &key, None, |_| true),
            Some(Notice::Completed)
        );
        for (at, observed, expected) in [
            (10, Some(serial - 1), Some(Notice::Completed)),
            (20, Some(serial), None),
            (30, None, None),
        ] {
            let due = notices
                .lock()
                .gate
                .report(Duration::from_secs(at), &key, Notice::Completed)
                .unwrap();
            crate::agents::agent_seen(
                app.state(),
                app.state(),
                AgentKeyView::from(&key),
                Some(crate::layout::PaneLayoutClass::Phone),
                observed.map(|value| value.to_string()),
            )
            .unwrap();
            assert_eq!(
                notices.lock().gate.take(due, &key, None, |_| true),
                expected
            );
        }
    }

    #[test]
    fn only_an_agent_notification_tap_returns_the_session_from_the_plugin() {
        let view = AgentKeyView {
            host_id: Some("web".into()),
            instance: "tmux:4242:1700000000".into(),
            runtime_id: "$2".into(),
        };
        let read = |action, extra| {
            let event = serde_json::from_value(serde_json::json!({
                "actionId": action, "notification": { "id": 7, "extra": extra },
            }))
            .unwrap();
            opened_session(&event)
        };
        assert_eq!(
            read("tap", serde_json::json!({"agentSession": view})),
            Some(view.clone())
        );
        assert_eq!(
            read("dismiss", serde_json::json!({"agentSession": view})),
            None
        );
        assert_eq!(read("tap", serde_json::json!({})), None);
        assert_eq!(
            read("tap", serde_json::json!({"agentSession": "invalid"})),
            None
        );
    }

    #[test]
    fn os_body_contains_only_host_and_project_labels() {
        assert_eq!(agent_body("production", "Billing"), "production / Billing");
        assert_eq!(agent_body("workers\nwest", "Build"), "workers west / Build");
    }
}
