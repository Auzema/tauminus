// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use tauminus_app::host_links::{CheckedSnapshot, HostLinks, LinkFailure, LinkSource};
use tauminus_app::ports::{
    ConnectError, Credentials, ForwardHandle, ScriptOutcome, SftpPort, SshConnector,
    TerminalStream, TunnelError,
};
use tauminus_app::{LiveKey, Login, SavedLiveKey};
use tauminus_domain::{
    AuthOptions, Endpoint, Forward, HostName, Route, SessionOptions, SshTarget, TerminalSize,
    UserName,
};
use tauminus_pty::LocalProjectFs;
use tokio::sync::{Notify, watch};

use crate::sftp::{Sftp, SftpProjectFs, idle_test_peer};
use tokio::time::advance;

use super::*;

#[tokio::test]
async fn passive_inspector_never_dials_and_reuses_only_an_authorized_live_connection() {
    let (hosts, connector, _, host) = setup();
    assert!(matches!(
        hosts.open_live(&host).await,
        Err(FsError::Disconnected(_))
    ));
    assert_eq!(connector.logins.load(Ordering::SeqCst), 0);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 0);
    let HostRef::Saved(id) = &host else {
        panic!("saved host")
    };
    let lease = hosts
        .connections
        .acquire(&Logins::configured_login(id), Arc::new(NoPrompts))
        .await
        .unwrap();
    let first = hosts.open_live(&host).await.unwrap();
    let second = hosts.open_live(&host).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert!(lease.is_open());
    assert_eq!(connector.logins.load(Ordering::SeqCst), 1);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
}

#[derive(Default)]
struct Logins {
    locked: AtomicBool,
    review: Option<watch::Receiver<u64>>,
    after_lookup: Option<Box<dyn Fn(Login) -> Login + Send + Sync>>,
}

impl Logins {
    fn configured_login(host: &HostId) -> Login {
        let endpoint = Endpoint::new(
            UserName::parse("editor").unwrap(),
            HostName::parse("host.example").unwrap(),
            22,
        )
        .unwrap();
        Login::new(
            host.clone(),
            SshTarget::new(endpoint, vec![], Route::Direct, AuthOptions::default()).unwrap(),
            None,
            Arc::default(),
        )
    }
}

impl LoginSource for Logins {
    fn login<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Login, String>> {
        Box::pin(async move {
            if self.locked.load(Ordering::SeqCst) {
                return Err("the vault is locked".into());
            }
            let login = Self::configured_login(host).with_sign_in_sources(self.review.clone());
            Ok(match &self.after_lookup {
                Some(hook) => hook(login),
                None => login,
            })
        })
    }

    fn live_key<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<SavedLiveKey, String>> {
        Box::pin(async move {
            let login = Self::configured_login(host).with_sign_in_sources(self.review.clone());
            Ok(SavedLiveKey::from_login(&login))
        })
    }
}

struct UnusedLinkSource;

impl LinkSource for UnusedLinkSource {
    fn revisions(&self, _: &HostId) -> watch::Receiver<u64> {
        watch::channel(0).1
    }

    fn login<'a>(&'a self, _: &'a HostId) -> BoxFuture<'a, Result<Login, LinkFailure>> {
        panic!("retirement must not look up a login")
    }

    fn refresh<'a>(
        &'a self,
        _: &'a HostId,
        _: &'a Arc<dyn SshConnection>,
    ) -> BoxFuture<'a, Result<CheckedSnapshot, String>> {
        panic!("retirement must not refresh a snapshot")
    }
}

#[tokio::test]
async fn sftp_fallback_refuses_a_login_resolved_after_host_retirement() {
    let (mut hosts, connector, _, host) = setup();
    let links = HostLinks::new(Arc::clone(&hosts.connections), Arc::new(UnusedLinkSource));
    hosts.logins = Arc::new(Logins {
        after_lookup: Some(Box::new(move |login| {
            links.remove(&login.host);
            login
        })),
        ..Logins::default()
    });
    assert_eq!(
        hosts.open(&host).await.err(),
        Some(FsError::Disconnected(
            ConnectError::HostDisabled.to_string()
        ))
    );
    assert_eq!(connector.logins.load(Ordering::SeqCst), 0);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sftp_fallback_refuses_a_login_whose_review_was_revoked() {
    let (mut hosts, connector, _, host) = setup();
    let (review, revision) = watch::channel(0);
    hosts.logins = Arc::new(Logins {
        after_lookup: Some(Box::new(move |login| {
            let login = login.with_sign_in_sources([revision.clone()]);
            review.send_replace(2);
            login
        })),
        ..Logins::default()
    });
    assert_eq!(
        hosts.open(&host).await.err(),
        Some(FsError::Disconnected(
            ConnectError::LoginChanged.to_string()
        ))
    );
    assert_eq!(connector.logins.load(Ordering::SeqCst), 0);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn sftp_fallback_drops_an_in_flight_login_when_review_changes() {
    let (review, revision) = watch::channel(0);
    let logins = Arc::new(Logins {
        after_lookup: Some(Box::new(move |login| {
            login.with_sign_in_sources([revision.clone()])
        })),
        ..Logins::default()
    });
    let dialed = Arc::new(Notify::new());
    let connector = Arc::new(Connector {
        dialed: Some(Arc::clone(&dialed)),
        ..Connector::default()
    });
    let connections = Arc::new(Connections::new(connector.clone()));
    let hosts = SshHostFs::new(Arc::new(LocalProjectFs::new()), logins, connections);
    let id = HostId::parse("host").unwrap();
    let host = HostRef::Saved(id.clone());
    let mut opened = hosts.open(&host);
    tokio::select! {
        () = dialed.notified() => {}
        _ = &mut opened => panic!("the connection completed before the review changed"),
    }
    review.send_replace(2);
    assert_eq!(
        opened.await.err(),
        Some(FsError::Disconnected(
            ConnectError::LoginChanged.to_string()
        ))
    );
    assert_eq!(connector.logins.load(Ordering::SeqCst), 1);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 0);
    assert!(
        hosts
            .connections
            .live(&Logins::configured_login(&id))
            .is_none()
    );
}

#[tokio::test]
async fn sftp_open_revalidates_review_after_waiting_for_a_cached_slot() {
    for captured in [false, true] {
        let (mut hosts, connector, _, host) = setup();
        let (review, revision) = watch::channel(0);
        hosts.logins = Arc::new(Logins {
            review: Some(revision),
            ..Logins::default()
        });
        let existing = hosts.open(&host).await.unwrap();
        let HostRef::Saved(id) = &host else {
            unreachable!()
        };
        let slot = Arc::clone(&hosts.hosts.lock().unwrap()[id]);
        let locked = slot.lock().await;
        let hosts = Arc::new(hosts);
        let HostRef::Saved(saved_id) = &host else {
            unreachable!()
        };
        let _lease = hosts
            .connections
            .acquire(&Logins::configured_login(saved_id), Arc::new(NoPrompts))
            .await
            .unwrap();
        let adapter: Arc<dyn HostFs> = if captured {
            capture(&hosts, &host).await
        } else {
            hosts.clone()
        };
        let mut request = adapter.open(&host);
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(request.as_mut().poll(cx)))
                .await
                .is_pending()
        );
        review.send_replace(2);
        drop(locked);
        assert_eq!(
            request.await.err(),
            Some(FsError::Disconnected(
                ConnectError::LoginChanged.to_string()
            ))
        );
        assert!(Arc::ptr_eq(
            &existing,
            &slot.lock().await.as_ref().unwrap().fs
        ));
        assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn sftp_open_revalidates_review_before_caching_a_new_channel() {
    for captured in [false, true] {
        let (mut hosts, connector, _, host) = setup();
        let (review, revision) = watch::channel(0);
        hosts.logins = Arc::new(Logins {
            review: Some(revision),
            ..Logins::default()
        });
        let opening = Arc::new(Notify::new());
        let resume = Arc::new(Notify::new());
        *connector.pause_open.lock().unwrap() = Some((Arc::clone(&opening), Arc::clone(&resume)));
        let hosts = Arc::new(hosts);
        let HostRef::Saved(saved_id) = &host else {
            unreachable!()
        };
        let _lease = hosts
            .connections
            .acquire(&Logins::configured_login(saved_id), Arc::new(NoPrompts))
            .await
            .unwrap();
        let adapter: Arc<dyn HostFs> = if captured {
            capture(&hosts, &host).await
        } else {
            hosts.clone()
        };
        let mut request = adapter.open(&host);
        tokio::select! {
            () = opening.notified() => {}
            _ = &mut request => panic!("the channel opened before the review changed"),
        }
        review.send_replace(2);
        resume.notify_one();
        assert_eq!(
            request.await.err(),
            Some(FsError::Disconnected(
                ConnectError::LoginChanged.to_string()
            ))
        );
        let HostRef::Saved(id) = &host else {
            unreachable!()
        };
        let slot = Arc::clone(&hosts.hosts.lock().unwrap()[id]);
        assert!(slot.lock().await.is_none());
        assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
    }
}

#[derive(Default)]
struct Connector {
    logins: AtomicUsize,
    interactive: AtomicBool,
    opens: Arc<AtomicUsize>,
    last_closed: Mutex<Option<watch::Sender<bool>>>,
    channel: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    dialed: Option<Arc<Notify>>,
    pause_open: Mutex<Option<(Arc<Notify>, Arc<Notify>)>>,
}

impl SshConnector for Connector {
    fn connection<'a>(
        &'a self,
        _: &'a SshTarget,
        prompter: Arc<dyn Prompter>,
        _: Arc<Credentials>,
        forward_agent: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, ConnectError>> {
        Box::pin(async move {
            assert!(!forward_agent);
            let answer = prompter
                .ask(Prompt::Password {
                    endpoint: "host.example".into(),
                })
                .await;
            assert!(matches!(answer, Answer::Cancel));
            self.logins.fetch_add(1, Ordering::SeqCst);
            if let Some(dialed) = &self.dialed {
                dialed.notify_one();
                std::future::pending::<()>().await;
            }
            if self.interactive.load(Ordering::SeqCst) {
                return Err(ConnectError::Cancelled);
            }
            let (tx, rx) = watch::channel(false);
            *self.last_closed.lock().unwrap() = Some(tx);
            Ok(Arc::new(Connection {
                closed: rx,
                opens: Arc::clone(&self.opens),
                channel: Arc::clone(&self.channel),
                pause_open: self.pause_open.lock().unwrap().take(),
            }) as Arc<dyn SshConnection>)
        })
    }

    fn run_script<'a>(
        &'a self,
        _: &'a SshTarget,
        _: Arc<dyn Prompter>,
        _: Arc<Credentials>,
        _: &'a str,
    ) -> BoxFuture<'a, Result<ScriptOutcome, ConnectError>> {
        panic!("project files must not open shell scripts")
    }
}

struct Connection {
    pause_open: Option<(Arc<Notify>, Arc<Notify>)>,
    closed: watch::Receiver<bool>,
    channel: Arc<Mutex<Option<tokio::task::JoinHandle<()>>>>,
    opens: Arc<AtomicUsize>,
}

impl SshConnection for Connection {
    fn open_shell<'a>(
        &'a self,
        _: TerminalSize,
        _: &'a SessionOptions,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        panic!("project files must not open a shell")
    }

    fn start_forward<'a>(
        &'a self,
        _: &'a Forward,
    ) -> BoxFuture<'a, Result<ForwardHandle, TunnelError>> {
        panic!("project files must not open a forward")
    }

    fn open_control<'a>(
        &'a self,
        _: &'a str,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        panic!("project files must not run a control command")
    }

    fn open_sftp(&self) -> BoxFuture<'_, Result<Arc<dyn SftpPort>, ConnectError>> {
        panic!("project files use a separate SFTP session")
    }

    fn open_project_fs(&self) -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, ConnectError>> {
        self.opens.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if let Some((opening, resume)) = &self.pause_open {
                opening.notify_one();
                resume.notified().await;
            }
            let (client, peer) = tokio::io::duplex(1024);
            *self.channel.lock().unwrap() = Some(tokio::spawn(idle_test_peer(peer)));
            let fs = SftpProjectFs::new(Sftp::from_stream(client, None).await?);
            Ok(Arc::new(fs) as Arc<dyn ProjectFs>)
        })
    }

    fn is_open(&self) -> bool {
        !*self.closed.borrow()
    }

    fn closed(&self) -> BoxFuture<'_, ()> {
        let mut closed = self.closed.clone();
        Box::pin(async move {
            let _ = closed.wait_for(|closed| *closed).await;
        })
    }
}

#[tokio::test(start_paused = true)]
async fn sftp_channel_close_evicts_session_without_closing_ssh() {
    exercise_channel_close(true).await;
}

#[tokio::test(start_paused = true)]
async fn a_request_does_not_reuse_a_closed_sftp_channel_before_eviction() {
    exercise_channel_close(false).await;
}

async fn exercise_channel_close(wait_for_eviction: bool) {
    let (hosts, connector, _, host) = setup();
    let HostRef::Saved(id) = &host else {
        panic!("expected saved host")
    };
    let shared = hosts
        .connections
        .acquire(&Logins::configured_login(id), Arc::new(NoPrompts))
        .await
        .unwrap();
    let first = hosts.open(&host).await.unwrap();
    let retired = Arc::downgrade(&first);
    let slot = Arc::clone(&hosts.hosts.lock().unwrap()[id]);
    if !wait_for_eviction {
        // Force this request to exercise the cache-hit check without help from eviction.
        slot.lock().await.as_ref().unwrap().eviction.abort();
    }
    let peer = connector.channel.lock().unwrap().take().unwrap();
    peer.abort();
    let _ = peer.await;
    tokio::time::timeout(Duration::from_secs(1), first.closed())
        .await
        .unwrap();
    assert!(!first.is_open());
    drop(first);
    if wait_for_eviction {
        tokio::task::yield_now().await;
        assert!(retired.upgrade().is_none());
    } else {
        assert!(retired.upgrade().is_some());
    }
    let next = hosts.open(&host).await.unwrap();
    assert!(!Weak::ptr_eq(&retired, &Arc::downgrade(&next)));
    assert!(shared.is_open());
    assert_eq!(connector.logins.load(Ordering::SeqCst), 1);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 2);
}

fn setup() -> (SshHostFs, Arc<Connector>, Arc<dyn ProjectFs>, HostRef) {
    let connector = Arc::new(Connector::default());
    let local: Arc<dyn ProjectFs> = Arc::new(LocalProjectFs::new());
    let pool = Arc::new(Connections::new(connector.clone()));
    let hosts = SshHostFs::new(Arc::clone(&local), Arc::new(Logins::default()), pool);
    let host = HostRef::Saved(HostId::parse("host").unwrap());
    (hosts, connector, local, host)
}

#[tokio::test]
async fn local_uses_the_supplied_fs_without_logging_in() {
    let (hosts, connector, local, _) = setup();
    let resolved = hosts.open(&HostRef::Local).await.unwrap();
    assert!(Arc::ptr_eq(&resolved, &local));
    assert_eq!(connector.logins.load(Ordering::SeqCst), 0);
}

#[tokio::test(start_paused = true)]
async fn idle_session_is_evicted_five_minutes_after_last_request() {
    let (hosts, connector, _, host) = setup();
    let HostRef::Saved(id) = &host else {
        panic!("expected saved host")
    };
    let login = Logins::configured_login(id);
    let shared = hosts
        .connections
        .acquire(&login, Arc::new(NoPrompts))
        .await
        .unwrap();

    let (first, concurrent) = tokio::join!(hosts.open(&host), hosts.open(&host));
    let first = first.unwrap();
    assert!(Arc::ptr_eq(&first, &concurrent.unwrap()));
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
    let retired = Arc::downgrade(&first);
    drop(first);

    advance(Duration::from_mins(4)).await;
    let last = hosts.open(&host).await.unwrap();
    assert!(Weak::ptr_eq(&retired, &Arc::downgrade(&last)));
    advance(Duration::from_mins(4)).await;
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
    drop(last);
    assert!(retired.upgrade().is_some());

    advance(Duration::from_mins(1)).await;
    tokio::task::yield_now().await;
    assert!(retired.upgrade().is_none());
    let reopened = hosts.open(&host).await.unwrap();
    assert!(!Weak::ptr_eq(&retired, &Arc::downgrade(&reopened)));
    assert_eq!(connector.opens.load(Ordering::SeqCst), 2);
    assert_eq!(connector.logins.load(Ordering::SeqCst), 1);
    assert!(shared.is_open());
}

#[tokio::test]
async fn closed_watch_evicts_the_session_before_the_next_open() {
    let (hosts, connector, _, host) = setup();
    let first = hosts.open(&host).await.unwrap();
    let retired = Arc::downgrade(&first);
    drop(first);
    connector
        .last_closed
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .send(true)
        .unwrap();
    tokio::task::yield_now().await;
    assert!(retired.upgrade().is_none());

    let next = hosts.open(&host).await.unwrap();
    assert!(!Weak::ptr_eq(&retired, &Arc::downgrade(&next)));
    assert_eq!(connector.logins.load(Ordering::SeqCst), 2);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_gated_live_key_reuses_the_connection_with_the_vault_locked() {
    let (mut hosts, connector, _, host) = setup();
    let logins = Arc::new(Logins::default());
    hosts.logins = logins.clone();
    let first = hosts.open(&host).await.unwrap();
    logins.locked.store(true, Ordering::SeqCst);
    let second = hosts.open(&host).await.unwrap();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(connector.logins.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn interactive_or_locked_connection_reports_connect_first() {
    let (mut hosts, connector, _, host) = setup();
    connector.interactive.store(true, Ordering::SeqCst);
    let expected = FsError::Disconnected(
        "host requires interactive sign-in; connect to the host first".into(),
    );
    assert_eq!(hosts.open(&host).await.err(), Some(expected.clone()));

    let logins = Arc::new(Logins::default());
    logins.locked.store(true, Ordering::SeqCst);
    hosts.logins = logins;
    assert_eq!(hosts.open(&host).await.err(), Some(expected));
    assert_eq!(connector.logins.load(Ordering::SeqCst), 1);
}

async fn capture(hosts: &Arc<SshHostFs>, host: &HostRef) -> Arc<dyn HostFs> {
    let HostRef::Saved(id) = host else {
        unreachable!()
    };
    let key = hosts.logins.live_key(id).await.unwrap();
    let epoch = hosts.connections.host_epoch(id);
    let (key, live) = hosts
        .connections
        .authorized_saved_target_by(&key, epoch)
        .unwrap()
        .unwrap();
    hosts.captured(key, epoch, live.connection)
}

#[tokio::test]
async fn cold_files_and_captured_requests_coalesce_into_one_open() {
    let (hosts, connector, _, host) = setup();
    let hosts = Arc::new(hosts);
    let HostRef::Saved(id) = &host else {
        unreachable!()
    };
    let opening = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    *connector.pause_open.lock().unwrap() = Some((opening.clone(), resume.clone()));
    let _lease = hosts
        .connections
        .acquire(&Logins::configured_login(id), Arc::new(NoPrompts))
        .await
        .unwrap();
    let preview = capture(&hosts, &host).await;
    let mut files_request = hosts.open(&host);
    tokio::select! {
        () = opening.notified() => {}
        _ = &mut files_request => panic!("cold open should pause"),
    }
    let mut preview_request = preview.open(&host);
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(preview_request.as_mut().poll(cx)))
            .await
            .is_pending()
    );
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
    resume.notify_one();
    let (files, preview) = tokio::join!(files_request, preview_request);
    assert!(Arc::ptr_eq(&files.unwrap(), &preview.unwrap()));
    assert_eq!(connector.logins.load(Ordering::SeqCst), 1);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn replaced_capture_cannot_evict_new_session() {
    let (hosts, connector, _, host) = setup();
    let hosts = Arc::new(hosts);
    let HostRef::Saved(id) = &host else {
        unreachable!()
    };
    let mut login = Logins::configured_login(id);
    let first = hosts
        .connections
        .acquire(&login, Arc::new(NoPrompts))
        .await
        .unwrap();
    let stale = capture(&hosts, &host).await;
    login.target.destination.user = UserName::parse("replacement").unwrap();
    let second = hosts
        .connections
        .acquire(&login, Arc::new(NoPrompts))
        .await
        .unwrap();
    assert!(!Arc::ptr_eq(&first, &second));
    let current = hosts.captured(
        LiveKey::of(&login),
        hosts.connections.host_epoch(id),
        second,
    );
    let newer_fs = current.open(&host).await.unwrap();
    assert!(stale.open(&host).await.is_err());
    assert!(Arc::ptr_eq(&newer_fs, &current.open(&host).await.unwrap()));
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
}
