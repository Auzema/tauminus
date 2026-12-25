// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use tauminus_app::ports::{
    AdmissionFence, Answer, ConnectError, ControlChannel, Credentials, ForwardHandle, OutputSink,
    Prompt, Prompter, ScriptOutcome, SftpPort, SinkClosed, SshConnection, SshConnector,
    TerminalStream, Terminator, TunnelError,
};
use tauminus_domain::{Label, SessionKind, SessionMeta, SshTarget};

use super::*;
use crate::ipc_tests::{app, call};

impl SavedLinks {
    pub(crate) fn status_task_handles(&self) -> Vec<tokio::task::AbortHandle> {
        self.streams
            .lock()
            .unwrap()
            .tasks
            .values()
            .flat_map(|streams| {
                streams
                    .values()
                    .map(|stream| stream.task.inner().abort_handle())
            })
            .collect()
    }
}

#[test]
fn sync_removal_retires_the_old_worker_and_stream_before_recreation() {
    let (app, _scratch) = app("link-retirement");
    let create = |label: &str| {
        let inventory = call(
            &app,
            "host_save",
            json!({
                "host": {"label": label, "address": format!("{label}.invalid")}
            }),
        )
        .unwrap();
        let saved = inventory["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|host| host["label"] == label)
            .unwrap();
        HostId::parse(saved["id"].as_str().unwrap()).unwrap()
    };
    let removed = create("removed");
    let retained = create("retained");
    let subscribe = |id: &HostId| {
        call(
            &app,
            "link_status",
            json!({
                "id": id.as_str(), "onStatus": "__CHANNEL__:3"
            }),
        )
    };
    subscribe(&removed).unwrap();
    subscribe(&retained).unwrap();

    let hosts = app.state::<Hosts>();
    let book = hosts.book().unwrap();
    let saved = app.state::<Arc<SavedLinks>>();
    let links = saved.links().unwrap();
    let mut old_status = links.status(&removed);
    let retained_status = links.status(&retained);
    let has_stream = |id| saved.streams.lock().unwrap().tasks.contains_key(id);
    assert!(has_stream(&removed) && has_stream(&retained));

    let (previous, original, after_removal) = tauri::async_runtime::block_on(async {
        let previous = with_ssh_host(&hosts, removed.as_str(), |id| Ok(links.disable(&id, true)))
            .await
            .unwrap();
        let original = book.snapshot().await;
        let mut next = original.clone();
        next.remove_host(&removed).unwrap();
        let mut edit = next.host(&retained).unwrap().clone();
        edit.label = Label::parse("new label").unwrap();
        next.put_host(edit).unwrap();
        assert!(book.replace_if(&original, next).await.unwrap());
        (previous, original, book.snapshot().await)
    });
    assert!(!has_stream(&removed));
    assert!(has_stream(&retained));
    assert!(retained_status.has_changed().is_ok());
    assert_eq!(subscribe(&removed).unwrap_err()["code"], "not_found");

    assert!(tauri::async_runtime::block_on(book.replace_if(&after_removal, original)).unwrap());
    subscribe(&removed).unwrap();
    assert!(!tauri::async_runtime::block_on(previous));
    assert_eq!(*links.status(&removed).borrow(), LinkStatus::Idle);
    assert!(has_stream(&removed));
    assert!(tauri::async_runtime::block_on(async {
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            old_status.wait_for(|_| false),
        )
        .await
        .unwrap()
        .is_err()
    }));

    call(&app, "host_delete", json!({"id": removed.as_str()})).unwrap();
    assert!(!has_stream(&removed));
    assert!(has_stream(&retained));
    saved.clear_streams();
}

#[test]
fn a_disabled_host_refuses_new_shell_opens_before_sign_in() {
    let (app, _scratch) = app("disabled-opens");
    let inventory = call(
        &app,
        "host_save",
        json!({
            "host": {"label": "db", "address": "db.invalid", "settings": {"identity": "ops"}}
        }),
    )
    .unwrap();
    let id = inventory["hosts"][0]["id"].as_str().unwrap();
    call(&app, "link_disable", json!({"id": id, "disabled": true})).unwrap();
    let attempt = call(&app, "host_open_begin", json!({"hostId": id})).unwrap();
    let error = call(
        &app,
        "host_connect",
        json!({
            "id": id, "attempt": attempt, "size": {"cols": 80, "rows": 24},
            "onPrompt": "__CHANNEL__:2", "onOutput": "__CHANNEL__:3", "onExit": "__CHANNEL__:4"
        }),
    )
    .unwrap_err();
    assert_eq!(error["code"], "not_allowed", "{error}");
}

/// Goes on without the app.
struct Outliving;

impl Terminator for Outliving {
    fn terminate(&self) {}

    fn outlives(&self) -> bool {
        true
    }
}

struct NoView;

impl OutputSink for NoView {
    fn send_output(&self, _: u64, _: Vec<u8>) -> Result<(), SinkClosed> {
        Ok(())
    }

    fn send_exit(&self, _: Option<u32>) {}
}

/// Else the session waits for a connection that nobody opens.
#[test]
fn enabling_a_host_connects_to_it_only_for_a_session_kept_there() {
    for kept in [false, true] {
        let (app, _scratch) = app("enable-kept");
        let host = json!({"host": {"label": "db", "address": "db.invalid"}});
        let inventory = call(&app, "host_save", host).unwrap();
        let host = HostId::parse(inventory["hosts"][0]["id"].as_str().unwrap()).unwrap();
        let (_events, events) = tokio::sync::mpsc::channel(8);
        let (input, _input) = tokio::sync::mpsc::channel(8);
        let mut meta = SessionMeta::of(SessionKind::Ssh);
        meta.opened_from = kept.then(|| host.clone());
        let sessions = app.state::<Arc<SessionManager>>();
        let stream = TerminalStream {
            input,
            events,
            terminator: Box::new(Outliving),
        };
        tauri::async_runtime::block_on(async {
            sessions.attach(sessions.reserve().unwrap(), stream, NoView, meta);
        });
        let disable = |disabled: bool| {
            let args = json!({"id": host.as_str(), "disabled": disabled});
            call(&app, "link_disable", args).unwrap();
        };
        let saved = app.state::<Arc<SavedLinks>>();
        let status = saved.links().unwrap().status(&host);
        disable(true);
        assert_eq!(*status.borrow(), LinkStatus::Disabled);
        disable(false);
        assert_eq!(*status.borrow() != LinkStatus::Idle, kept);
    }
}

#[test]
fn releasing_an_old_status_subscription_keeps_the_new_one() {
    let (app, _scratch) = app("link-status-release");
    let inventory = call(
        &app,
        "host_save",
        json!({
            "host": {"label": "database", "address": "db.invalid"}
        }),
    )
    .unwrap();
    let host = inventory["hosts"][0]["id"].as_str().unwrap();
    let subscribe = |channel: &str| {
        call(
            &app,
            "link_status",
            json!({
                "id": host,
                "onStatus": channel,
            }),
        )
        .unwrap()
    };
    let old = subscribe("__CHANNEL__:1");
    let current = subscribe("__CHANNEL__:2");
    assert_ne!(old, current);
    let release = |id| {
        call(
            &app,
            "link_status_release",
            json!({
                "id": host,
                "subscription": id,
            }),
        )
        .unwrap()
    };
    release(old.clone());
    release(old);

    let saved = app.state::<Arc<SavedLinks>>();
    let host = HostId::parse(host).unwrap();
    let has_current = || {
        saved
            .streams
            .lock()
            .unwrap()
            .tasks
            .get(&host)
            .is_some_and(|tasks| {
                tasks
                    .keys()
                    .any(|id| current.as_u64() == Some(u64::from(*id)))
            })
    };
    assert!(has_current());
    saved.clear_streams();
    assert!(!has_current());
}

#[derive(Default)]
struct CheckedDial(AtomicUsize);

impl SshConnector for CheckedDial {
    fn connection<'a>(
        &'a self,
        _target: &'a SshTarget,
        _prompter: Arc<dyn Prompter>,
        _credentials: Arc<Credentials>,
        _forward_agent: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, ConnectError>> {
        self.0.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Err(ConnectError::Cancelled) })
    }

    fn run_script<'a>(
        &'a self,
        _target: &'a SshTarget,
        _prompter: Arc<dyn Prompter>,
        _credentials: Arc<Credentials>,
        _script: &'a str,
    ) -> BoxFuture<'a, Result<ScriptOutcome, ConnectError>> {
        Box::pin(async { Err(ConnectError::Cancelled) })
    }
}

struct Decline;

impl Prompter for Decline {
    fn ask(&self, _prompt: Prompt) -> BoxFuture<'_, Answer> {
        Box::pin(async { Answer::Cancel })
    }
}

#[test]
fn saved_source_watches_transport_settings_even_during_admission() {
    let (app, _scratch) = app("link-settings");
    let inventory = call(
        &app,
        "host_save",
        json!({
            "host": {"label": "database", "address": "db.invalid"}
        }),
    )
    .unwrap();
    let host = HostId::parse(inventory["hosts"][0]["id"].as_str().unwrap()).unwrap();
    let hosts = app.state::<Hosts>();
    let Hosts::Ready(book) = &*hosts else {
        panic!("expected the saved host book");
    };
    let source = SavedSource {
        hosts: Arc::clone(book),
        vault: Arc::clone(app.state::<Arc<Vault>>().inner()),
        gate: app.state::<sync::Gate>().inner().clone(),
        user: Some(UserName::parse("ops").unwrap()),
    };
    tauri::async_runtime::block_on(async {
        let changes = source.revisions(&host);
        let login = source.login(&host).await.unwrap();
        source
            .hosts
            .edit(|inventory| {
                let mut saved = inventory.host(&host).unwrap().clone();
                saved.settings.history = Some(false);
                inventory.put_host(saved)
            })
            .await
            .unwrap();
        assert!(!changes.has_changed().unwrap());
        let connector = Arc::new(CheckedDial::default());
        let connections = Connections::new(Arc::clone(&connector) as Arc<dyn SshConnector>);
        assert!(matches!(
            connections.acquire(&login, Arc::new(Decline)).await,
            Err(ConnectError::Cancelled)
        ));
        assert_eq!(connector.0.load(Ordering::Relaxed), 1);
    });
}

/// A connection that counts whatever is opened on it and opens nothing.
#[derive(Default)]
struct Silent {
    opened: AtomicUsize,
}

impl Silent {
    fn refuse<T: Send + 'static>(&self) -> BoxFuture<'static, Result<T, ConnectError>> {
        self.opened.fetch_add(1, Ordering::Relaxed);
        Box::pin(async { Err(ConnectError::Cancelled) })
    }
}

impl tauminus_app::ports::SshLink for Silent {
    fn idle_for(&self) -> std::time::Duration {
        std::time::Duration::ZERO
    }
    fn ping(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { true })
    }
    fn disconnect(&self) {}
}

impl SshConnection for Silent {
    fn link(&self) -> Option<&dyn tauminus_app::ports::SshLink> {
        Some(self)
    }

    fn open_shell<'a>(
        &'a self,
        _: tauminus_domain::TerminalSize,
        _: &'a tauminus_domain::SessionOptions,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        self.refuse()
    }

    fn start_forward<'a>(
        &'a self,
        _: &'a tauminus_domain::Forward,
    ) -> BoxFuture<'a, Result<ForwardHandle, TunnelError>> {
        self.opened.fetch_add(1, Ordering::Relaxed);
        Box::pin(std::future::pending())
    }

    fn open_agent_pty<'a>(
        &'a self,
        _: tauminus_domain::TerminalSize,
        _: &'a str,
        _: &'a AdmissionFence,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        self.refuse()
    }

    fn open_stdout_control<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        self.refuse()
    }

    fn open_session(&self) -> BoxFuture<'_, Result<Box<dyn ControlChannel>, ConnectError>> {
        self.refuse()
    }

    fn open_sftp(&self) -> BoxFuture<'_, Result<Arc<dyn SftpPort>, ConnectError>> {
        self.refuse()
    }

    fn is_open(&self) -> bool {
        true
    }

    fn closed(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }
}

struct SilentDial(Arc<Silent>);

impl SshConnector for SilentDial {
    fn connection<'a>(
        &'a self,
        _target: &'a SshTarget,
        _prompter: Arc<dyn Prompter>,
        _credentials: Arc<Credentials>,
        _forward_agent: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, ConnectError>> {
        let connection: Arc<dyn SshConnection> = self.0.clone();
        Box::pin(async move { Ok(connection) })
    }

    fn run_script<'a>(
        &'a self,
        _target: &'a SshTarget,
        _prompter: Arc<dyn Prompter>,
        _credentials: Arc<Credentials>,
        _script: &'a str,
    ) -> BoxFuture<'a, Result<ScriptOutcome, ConnectError>> {
        self.0.refuse()
    }
}

/// The app's own source, whose sign-in changes while a refresh runs.
struct ChangesDuringRefresh {
    source: SavedSource,
    change: Option<tokio::sync::watch::Sender<u64>>,
}

impl LinkSource for ChangesDuringRefresh {
    fn revisions(&self, host: &HostId) -> tokio::sync::watch::Receiver<u64> {
        self.source.revisions(host)
    }

    fn login<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Login, LinkFailure>> {
        self.source.login(host)
    }

    fn refresh<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<CheckedSignIn, String>> {
        Box::pin(async move {
            let checked = self.source.refresh(host).await?;
            let Some(change) = &self.change else {
                return Ok(checked);
            };
            let checked = CheckedSignIn::new([change.subscribe()]);
            change.send_modify(|revision| *revision += 2);
            Ok(checked)
        })
    }
}

#[test]
fn a_saved_host_connects_without_running_anything_on_it() {
    for changes in [false, true] {
        let (app, _scratch) = app("link-silent");
        let inventory = call(
            &app,
            "host_save",
            json!({"host": {"label": "database", "address": "db.invalid"}}),
        )
        .unwrap();
        let host = HostId::parse(inventory["hosts"][0]["id"].as_str().unwrap()).unwrap();
        let hosts = app.state::<Hosts>();
        let Hosts::Ready(book) = &*hosts else {
            panic!("expected the saved host book");
        };
        let source = ChangesDuringRefresh {
            source: SavedSource {
                hosts: Arc::clone(book),
                vault: Arc::clone(app.state::<Arc<Vault>>().inner()),
                gate: app.state::<sync::Gate>().inner().clone(),
                user: Some(UserName::parse("ops").unwrap()),
            },
            change: changes.then(|| tokio::sync::watch::Sender::new(0)),
        };
        let connection = Arc::new(Silent::default());
        let reached = tauri::async_runtime::block_on(async {
            let links = HostLinks::new(
                Arc::new(Connections::new(Arc::new(SilentDial(Arc::clone(
                    &connection,
                ))))),
                Arc::new(source),
            );
            let mut status = links.status(&host);
            assert!(links.reconnect(&host, Arc::new(Decline)).await);
            tokio::time::timeout(
                std::time::Duration::from_secs(10),
                status.wait_for(|status| {
                    !matches!(
                        status,
                        LinkStatus::Idle | LinkStatus::Connecting | LinkStatus::Syncing
                    )
                }),
            )
            .await
            .unwrap()
            .unwrap()
            .clone()
        });
        if changes {
            assert!(
                matches!(&reached, LinkStatus::StateUnavailable(reason) if reason.contains("authorization changed")),
                "{reached:?}"
            );
        } else {
            assert_eq!(reached, LinkStatus::Connected);
        }
        // No channel, no SFTP, no script: connecting asks the host nothing.
        assert_eq!(connection.opened.load(Ordering::Relaxed), 0);
    }
}

fn axes(view: &LinkView) -> (&ConnectionView, FreshnessView, Option<&str>) {
    match view {
        LinkView::Status {
            connection,
            freshness,
            unconfirmed,
        } => (connection, *freshness, unconfirmed.as_deref()),
        LinkView::Removed => panic!("a status, not removal"),
    }
}

/// The shared record as the link keeps it.
fn fresh(at_ms: u64) -> Fresh {
    Fresh { at_ms: Some(at_ms) }
}

#[test]
fn status_axes_change_independently_and_freshness_follows_the_link() {
    let mut tracker = StatusTracker::new();
    let first = tracker.update(&LinkStatus::Connecting, &Fresh::default());
    assert_eq!(
        axes(&first),
        (
            &ConnectionView::Connecting { syncing: false },
            FreshnessView::NeverRead,
            None
        )
    );
    let live = tracker.update(&LinkStatus::Connected, &fresh(20));
    assert_eq!(
        axes(&live),
        (
            &ConnectionView::Connected,
            FreshnessView::Live { at_ms: 20.0 },
            None
        )
    );
    // A lost link reads Cached at the time the host was last confirmed.
    let lost = tracker.update(
        &LinkStatus::Reconnecting {
            attempt: 1,
            retry_at_ms: 1_500,
            reason: "The SSH link stopped answering".into(),
            class: ConnectionErrorClass::Timeout,
        },
        &fresh(30),
    );
    assert!(matches!(
        axes(&lost).0,
        ConnectionView::Reconnecting {
            attempt: 1,
            class: ErrorClassView::Timeout,
            ..
        }
    ));
    assert_eq!(axes(&lost).1, FreshnessView::Cached { at_ms: 30.0 });
    // Connected again but not yet confirmed keeps the cached time.
    let syncing = tracker.update(&LinkStatus::Syncing, &fresh(30));
    assert_eq!(axes(&syncing).1, FreshnessView::Cached { at_ms: 30.0 });
    let again = tracker.update(&LinkStatus::Connected, &fresh(50));
    assert_eq!(axes(&again).1, FreshnessView::Live { at_ms: 50.0 });
}

#[test]
fn a_late_subscriber_reads_the_links_cached_time() {
    // The view reloaded while the host was down: its new tracker has seen
    // nothing, yet reads the time the link kept, not its own subscription time.
    let view = StatusTracker::new().update(
        &LinkStatus::Unreachable {
            since_ms: 900,
            reason: "refused".into(),
            class: ConnectionErrorClass::NetworkOrDns,
        },
        &fresh(800),
    );
    assert_eq!(
        axes(&view),
        (
            &ConnectionView::Unreachable {
                since_ms: 900.0,
                reason: "refused".into(),
                class: ErrorClassView::NetworkOrDns,
            },
            FreshnessView::Cached { at_ms: 800.0 },
            None
        )
    );
}

#[test]
fn a_connected_host_whose_sign_in_is_unconfirmed_says_why_and_is_not_live() {
    let unavailable = LinkStatus::StateUnavailable("the sign-in changed".to_owned());
    let view = StatusTracker::new().update(&unavailable, &fresh(20));
    assert_eq!(
        axes(&view),
        (
            &ConnectionView::Connected,
            FreshnessView::Cached { at_ms: 20.0 },
            Some("the sign-in changed")
        )
    );
    let view = StatusTracker::new().update(&unavailable, &Fresh::default());
    assert_eq!(axes(&view).1, FreshnessView::NeverRead);
}

#[test]
fn needs_attention_carries_its_class_to_the_view() {
    let view = StatusTracker::new().update(
        &LinkStatus::NeedsAttention {
            reason: "host key changed".into(),
            retry_at_ms: None,
            class: ConnectionErrorClass::HostKey,
        },
        &Fresh::default(),
    );
    let json = serde_json::to_value(&view).unwrap();
    assert_eq!(json["kind"], "status");
    assert_eq!(json["connection"]["kind"], "needsAttention");
    assert_eq!(json["connection"]["class"], "hostKey");
    assert_eq!(json["freshness"]["kind"], "neverRead");
}
