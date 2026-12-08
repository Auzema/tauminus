// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::atomic::Ordering;
use std::time::Duration;

use tauminus_domain::{
    Bind, BindAddress, Destination, Forward, ForwardRule, HostName, Label, PreviewFailure,
};

use super::*;
use crate::connections::{Connections, Login};
use crate::fakes::{FakeClock, FakeConnector, FakePorts, login, prompter};
use crate::ports::{Clock, LocalPorts, SshConnector};

const BOUNDS: Bounds = Bounds {
    x: 10.0,
    y: 20.0,
    width: 800.0,
    height: 600.0,
};

#[derive(Default)]
struct FakeHost {
    calls: Mutex<Vec<String>>,
    /// While true, `navigate` records its call and then waits, so a test
    /// can act between a lookup and its dispatch.
    pause: (Mutex<bool>, std::sync::Condvar),
    refuse_create: std::sync::atomic::AtomicBool,
    /// How many native closes fail before one works.
    fail_close: Mutex<u32>,
    /// While true, `close` records its call and then waits.
    pause_close: (Mutex<bool>, std::sync::Condvar),
}

impl FakeHost {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl PreviewHost for FakeHost {
    fn create(
        &self,
        label: &str,
        port: u16,
        _bounds: Bounds,
        _events: PreviewEvents,
    ) -> Result<(), PreviewHostError> {
        if self.refuse_create.load(Ordering::Relaxed) {
            return Err(PreviewHostError("no room".into()));
        }
        self.calls
            .lock()
            .unwrap()
            .push(format!("create {label} {port}"));
        Ok(())
    }

    fn navigate(&self, label: &str, url: &str) -> Result<(), PreviewHostError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("navigate {label} {url}"));
        let (paused, wake) = &self.pause;
        let mut paused = paused.lock().unwrap();
        while *paused {
            paused = wake.wait(paused).unwrap();
        }
        Ok(())
    }

    fn reload(&self, label: &str) -> Result<(), PreviewHostError> {
        self.calls.lock().unwrap().push(format!("reload {label}"));
        Ok(())
    }

    fn place(&self, label: &str, _bounds: Bounds) -> Result<(), PreviewHostError> {
        self.calls.lock().unwrap().push(format!("place {label}"));
        Ok(())
    }

    fn close(&self, label: &str) -> Result<(), PreviewHostError> {
        self.calls.lock().unwrap().push(format!("close {label}"));
        {
            let (paused, wake) = &self.pause_close;
            let mut paused = paused.lock().unwrap();
            while *paused {
                paused = wake.wait(paused).unwrap();
            }
        }
        let mut failing = self.fail_close.lock().unwrap();
        if *failing > 0 {
            *failing -= 1;
            return Err(PreviewHostError("the webview would not close".into()));
        }
        Ok(())
    }
}

fn rule(id: &str, forward: Forward) -> ForwardRule {
    ForwardRule {
        id: ForwardId::parse(id).unwrap(),
        label: Label::parse(id).unwrap(),
        forward,
        auto_start: false,
        project: None,
    }
}

fn bind(port: u16) -> Bind {
    Bind {
        address: BindAddress::Loopback,
        port,
    }
}

fn to(host: &str, port: u16) -> Destination {
    Destination::new(HostName::parse(host).unwrap(), port).unwrap()
}

fn local(id: &str) -> ForwardRule {
    rule(
        id,
        Forward::Local {
            bind: bind(0),
            to: to("dev-box", 3000),
        },
    )
}

struct Rig {
    connector: Arc<FakeConnector>,
    forwards: Arc<Forwards>,
    host: Arc<FakeHost>,
    previews: Previews,
    login: Login,
    events: Arc<Mutex<Vec<PreviewEvent>>>,
}

fn rig() -> Rig {
    let connector = Arc::new(FakeConnector::default());
    let connections = Arc::new(Connections::new(
        Arc::clone(&connector) as Arc<dyn SshConnector>
    ));
    let ports = Arc::new(FakePorts::default());
    let forwards = Arc::new(Forwards::with_clock(
        connections,
        ports as Arc<dyn LocalPorts>,
        Arc::new(FakeClock::default()) as Arc<dyn Clock>,
    ));
    let host = Arc::new(FakeHost::default());
    let previews = Previews::new(
        Arc::clone(&forwards),
        Arc::clone(&host) as Arc<dyn PreviewHost>,
    );
    Rig {
        connector,
        forwards,
        host,
        previews,
        login: login("db", "db.internal"),
        events: Arc::default(),
    }
}

impl Rig {
    async fn start(&self, rule: &ForwardRule) {
        let ticket = self.forwards.ticket(&self.login.host, &rule.id);
        self.forwards
            .start(&self.login, rule, ticket, prompter())
            .await
            .unwrap();
    }

    fn request(&self, project: &str, rule: &str) -> OpenPreview {
        let sink = Arc::clone(&self.events);
        OpenPreview {
            project: ProjectId::parse(project).unwrap(),
            host: self.login.host.clone(),
            rule: ForwardId::parse(rule).unwrap(),
            prod: false,
            confirmed: false,
            allow_writes: false,
            bounds: BOUNDS,
            epoch: self.previews.page_epoch(),
            events: Arc::new(move |event| sink.lock().unwrap().push(event)),
        }
    }

    fn connection(&self) -> Arc<crate::fakes::FakeConnection> {
        Arc::clone(&self.connector.made.lock().unwrap()[0])
    }
}

#[tokio::test]
async fn an_active_local_rule_opens_a_view_on_its_own_listener() {
    let rig = rig();
    rig.start(&local("web")).await;
    let opened = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert_eq!(opened.id, 1);
    assert_eq!(opened.origin, format!("http://127.0.0.1:{}", opened.port));
    assert_eq!(
        rig.host.calls(),
        [format!("create preview-1 {}", opened.port)]
    );
    let connection = rig.connection();
    let previews = connection.previews.lock().unwrap();
    assert_eq!(previews.len(), 1);
    assert!(!previews[0].read_only);
    assert_eq!(previews[0].port, opened.port);
    assert_eq!(rig.previews.list().len(), 1);
}

#[tokio::test]
async fn a_rule_that_is_not_active_has_no_preview() {
    let rig = rig();
    let error = rig
        .previews
        .open(rig.request("p1", "web"))
        .await
        .unwrap_err();
    assert!(matches!(error, PreviewError::TunnelNotRunning), "{error}");
    assert_eq!(error.to_string(), "Tunnel not running");
    assert_eq!(rig.host.calls().len(), 0);

    rig.start(&local("web")).await;
    rig.forwards
        .stop(&rig.login.host, &ForwardId::parse("web").unwrap());
    let error = rig
        .previews
        .open(rig.request("p1", "web"))
        .await
        .unwrap_err();
    assert!(matches!(error, PreviewError::TunnelNotRunning), "{error}");
}

#[tokio::test]
async fn a_dropped_connection_ends_the_preview_source() {
    let rig = rig();
    rig.start(&local("web")).await;
    let connection = rig.connection();
    connection.forwards.lock().unwrap()[0]
        .send_modify(|s| s.ended = Some("the connection closed".into()));
    let error = rig
        .previews
        .open(rig.request("p1", "web"))
        .await
        .unwrap_err();
    assert!(matches!(error, PreviewError::TunnelNotRunning), "{error}");
}

#[tokio::test]
async fn remote_and_dynamic_rules_have_no_preview() {
    let rig = rig();
    rig.start(&rule("socks", Forward::Dynamic { bind: bind(0) }))
        .await;
    rig.start(&rule(
        "back",
        Forward::Remote {
            bind: bind(0),
            to: to("localhost", 3000),
        },
    ))
    .await;
    for id in ["socks", "back"] {
        let error = rig.previews.open(rig.request("p1", id)).await.unwrap_err();
        assert!(
            matches!(error, PreviewError::NotPreviewable),
            "{id}: {error}"
        );
    }
    assert!(rig.connection().previews.lock().unwrap().is_empty());
}

#[tokio::test]
async fn one_view_per_project_and_eight_in_all() {
    let rig = rig();
    rig.start(&local("web")).await;
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let error = rig
        .previews
        .open(rig.request("p1", "web"))
        .await
        .unwrap_err();
    assert!(matches!(error, PreviewError::ProjectHasOne), "{error}");
    for n in 2..=8 {
        let opened = rig
            .previews
            .open(rig.request(&format!("p{n}"), "web"))
            .await
            .unwrap();
        assert_eq!(opened.id, n);
    }
    let error = rig
        .previews
        .open(rig.request("p9", "web"))
        .await
        .unwrap_err();
    assert!(matches!(error, PreviewError::TooMany), "{error}");
    // A closed view frees its label.
    assert!(rig.previews.close(3).await);
    let again = rig.previews.open(rig.request("p9", "web")).await.unwrap();
    assert_eq!(again.id, 9);
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-3 {}", again.port)),
        "the label is reused, the id is not"
    );
}

#[tokio::test]
async fn closing_frees_the_view_and_its_listener_and_leaves_the_tunnel_running() {
    let rig = rig();
    rig.start(&local("web")).await;
    let opened = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let connection = rig.connection();
    let tunnel_stop = connection.stops.lock().unwrap()[0].clone();
    let preview_stop = connection.previews.lock().unwrap()[0].stopped.clone();
    assert!(rig.previews.close(opened.id).await);
    assert!(
        rig.host.calls().contains(&"close preview-1".to_owned()),
        "the webview is gone"
    );
    assert!(
        preview_stop.has_changed().is_err(),
        "the preview listener closed"
    );
    // The tunnel's own listener and state are as they were.
    assert!(
        tunnel_stop.has_changed().is_ok(),
        "the tunnel listener runs"
    );
    let states = rig.forwards.list();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].phase, crate::Phase::Active);
    assert_eq!(states[0].status.ended, None);
    assert_eq!(rig.previews.list().len(), 0);
    assert!(
        !rig.previews.close(opened.id).await,
        "a second close is a no-op"
    );
    assert!(matches!(
        rig.previews.reload(opened.id),
        Err(PreviewError::NoSuchPreview(_))
    ));
}

#[tokio::test]
async fn a_view_that_cannot_be_created_gives_back_its_slot_and_listener() {
    let rig = rig();
    rig.start(&local("web")).await;
    rig.host.refuse_create.store(true, Ordering::Relaxed);
    let error = rig
        .previews
        .open(rig.request("p1", "web"))
        .await
        .unwrap_err();
    assert!(matches!(error, PreviewError::Host(_)), "{error}");
    assert_eq!(rig.previews.list().len(), 0);
    let stopped = rig.connection().previews.lock().unwrap()[0].stopped.clone();
    assert!(stopped.has_changed().is_err());
    rig.host.refuse_create.store(false, Ordering::Relaxed);
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
}

#[tokio::test]
async fn navigation_stays_inside_the_preview_and_the_rest_is_reported() {
    let rig = rig();
    rig.start(&local("web")).await;
    let opened = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let origin = opened.origin.clone();

    rig.previews.navigate(1, "/docs?x=1").unwrap();
    rig.previews.navigate(1, &format!("{origin}/a#b")).unwrap();
    rig.previews.navigate(1, "http://dev-box:3000/c").unwrap();
    let navigated: Vec<String> = rig
        .host
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("navigate"))
        .collect();
    assert_eq!(
        navigated,
        [
            format!("navigate preview-1 {origin}/docs?x=1"),
            format!("navigate preview-1 {origin}/a#b"),
            format!("navigate preview-1 {origin}/c"),
        ]
    );

    for url in [
        "http://internal.example/",
        "https://dev-box:3000/",
        "http://localhost:3000/",
        "http://[::1]/",
        "file:///etc/passwd",
        "javascript:alert(1)",
    ] {
        let error = rig.previews.navigate(1, url).unwrap_err();
        assert!(
            matches!(error, PreviewError::Navigation(NavigationError::Outside)),
            "{url}: {error}"
        );
    }
    let after: Vec<String> = rig
        .host
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("navigate"))
        .collect();
    assert_eq!(after.len(), 3, "nothing else was loaded");
    let events = rig.events.lock().unwrap();
    assert_eq!(events.len(), 6);
    assert_eq!(
        events[0],
        PreviewEvent::Blocked {
            url: "http://internal.example/".into(),
            suppressed: 0
        }
    );
}

#[tokio::test]
async fn reload_and_place_reach_the_view() {
    let rig = rig();
    rig.start(&local("web")).await;
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
    rig.previews.reload(1).unwrap();
    rig.previews.place(1, BOUNDS).unwrap();
    let calls = rig.host.calls();
    assert!(calls.contains(&"reload preview-1".to_owned()));
    assert!(calls.contains(&"place preview-1".to_owned()));
}

#[tokio::test]
async fn each_failure_class_reaches_the_tab() {
    let rig = rig();
    rig.start(&local("web")).await;
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let status = Arc::clone(&rig.connection().previews.lock().unwrap()[0].status);
    let classes = [
        PreviewFailure::DnsError,
        PreviewFailure::TlsError,
        PreviewFailure::ServiceNotResponding("Connection refused".into()),
        // Last: it retires the view.
        PreviewFailure::TunnelNotRunning,
    ];
    for class in &classes {
        status.send_modify(|s| s.failure = Some(class.clone()));
        tokio::time::timeout(Duration::from_secs(2), async {
            while !rig
                .events
                .lock()
                .unwrap()
                .contains(&PreviewEvent::Failed(class.clone()))
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{class:?} was not reported"));
    }
    // Only the service class asks the service whether it answers.
    assert_eq!(rig.connection().service.asked.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn a_prod_host_asks_first_and_passes_reads_only_until_writes_are_allowed() {
    let rig = rig();
    rig.start(&local("web")).await;
    let mut request = rig.request("p1", "web");
    request.prod = true;
    let error = rig.previews.open(request).await.unwrap_err();
    assert!(matches!(error, PreviewError::NeedsConfirmation), "{error}");
    assert!(
        rig.host.calls().is_empty(),
        "nothing opened before the answer"
    );

    let mut request = rig.request("p1", "web");
    request.prod = true;
    request.confirmed = true;
    rig.previews.open(request).await.unwrap();
    assert!(rig.connection().previews.lock().unwrap()[0].read_only);

    let mut request = rig.request("p2", "web");
    request.prod = true;
    request.confirmed = true;
    request.allow_writes = true;
    rig.previews.open(request).await.unwrap();
    assert!(!rig.connection().previews.lock().unwrap()[1].read_only);

    // A host that is not prod is never read only.
    rig.previews.open(rig.request("p3", "web")).await.unwrap();
    assert!(!rig.connection().previews.lock().unwrap()[2].read_only);
}

#[tokio::test]
async fn closing_every_view_closes_every_listener() {
    let rig = rig();
    rig.start(&local("web")).await;
    for n in 1..=3 {
        rig.previews
            .open(rig.request(&format!("p{n}"), "web"))
            .await
            .unwrap();
    }
    rig.previews.close_all().await;
    assert_eq!(rig.previews.list().len(), 0);
    for preview in rig.connection().previews.lock().unwrap().iter() {
        assert!(preview.stopped.has_changed().is_err());
    }
}

#[tokio::test]
async fn a_late_open_that_was_closed_is_never_attributed_to_a_later_preview() {
    let rig = rig();
    rig.start(&local("web")).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *rig.connection().preview_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let first = rig.previews.open(rig.request("p1", "web"));
    tokio::pin!(first);
    // Drive it to the point where it waits for its listener.
    tokio::select! {
        biased;
        _ = &mut first => panic!("the open finished before its listener"),
        () = tokio::task::yield_now() => {}
    }
    assert!(rig.previews.close(1).await, "the opening is closed");
    *rig.connection().preview_gate.lock().unwrap() = None;
    // The label is still held by the half-closed open, so the next open
    // gets another one.
    let second = rig.previews.open(rig.request("p2", "web")).await.unwrap();
    assert_eq!(second.id, 2);
    gate.notify_one();
    let late = first.await.unwrap_err();
    assert!(matches!(late, PreviewError::NoSuchPreview(_)), "{late}");
    // The late completion touched only its own view.
    let list = rig.previews.list();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].0, 2);
    assert!(rig.previews.status(2).is_some());
    let calls = rig.host.calls();
    assert!(calls.contains(&"close preview-1".to_owned()));
    assert!(!calls.contains(&"close preview-2".to_owned()));
    // The label is free again afterwards.
    let third = rig.previews.open(rig.request("p3", "web")).await.unwrap();
    assert_eq!(third.id, 3);
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-1 {}", third.port))
    );
}

#[tokio::test]
async fn losing_the_connection_retires_the_view_and_its_listener() {
    let rig = rig();
    rig.start(&local("web")).await;
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let (status, stopped) = {
        let connection = rig.connection();
        let previews = connection.previews.lock().unwrap();
        (Arc::clone(&previews[0].status), previews[0].stopped.clone())
    };
    status.send_modify(|s| s.failure = Some(PreviewFailure::TunnelNotRunning));
    tokio::time::timeout(Duration::from_secs(2), async {
        while !rig.previews.list().is_empty() || stopped.has_changed().is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the view was retired");
    assert!(rig.host.calls().contains(&"close preview-1".to_owned()));
    assert!(
        rig.events
            .lock()
            .unwrap()
            .contains(&PreviewEvent::Failed(PreviewFailure::TunnelNotRunning)),
        "the tab was told first"
    );
}

#[tokio::test]
async fn an_old_id_is_refused_and_never_touches_the_view_that_replaced_it() {
    let rig = rig();
    rig.start(&local("web")).await;
    let old = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert!(rig.previews.close(old.id).await);
    let new = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert_ne!(old.id, new.id, "an id is never reused");
    // Both took the same webview label.
    let creates: Vec<String> = rig
        .host
        .calls()
        .into_iter()
        .filter(|c| c.starts_with("create"))
        .collect();
    assert_eq!(creates.len(), 2);
    assert!(creates.iter().all(|c| c.starts_with("create preview-1 ")));
    let before = rig.host.calls().len();

    assert!(matches!(
        rig.previews.navigate(old.id, "/x"),
        Err(PreviewError::NoSuchPreview(id)) if id == old.id
    ));
    assert!(matches!(
        rig.previews.place(old.id, BOUNDS),
        Err(PreviewError::NoSuchPreview(_))
    ));
    assert!(matches!(
        rig.previews.reload(old.id),
        Err(PreviewError::NoSuchPreview(_))
    ));
    assert!(
        !rig.previews.close(old.id).await,
        "a stale close is a no-op"
    );
    assert!(rig.previews.status(old.id).is_none());
    assert_eq!(
        rig.host.calls().len(),
        before,
        "the new view was not touched"
    );
    assert_eq!(rig.previews.list().len(), 1);
    assert!(rig.previews.status(new.id).is_some());
    // The new id still works.
    rig.previews.navigate(new.id, "/y").unwrap();
}

#[tokio::test]
async fn a_cancelled_start_keeps_its_slot_until_the_webview_and_listener_are_gone() {
    let rig = rig();
    rig.start(&local("web")).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *rig.connection().preview_gate.lock().unwrap() = Some(Arc::clone(&gate));
    rig.connection().preview_hold.store(true, Ordering::Relaxed);
    let first = rig.previews.open(rig.request("p1", "web"));
    tokio::pin!(first);
    tokio::select! {
        biased;
        _ = &mut first => panic!("the open finished before its listener"),
        () = tokio::task::yield_now() => {}
    }
    assert!(rig.previews.close(1).await, "the opening is cancelled");
    *rig.connection().preview_gate.lock().unwrap() = None;
    gate.notify_one();
    // The listener is up but its port is held, so the teardown is under way.
    let mut late = Box::pin(&mut first);
    let waiting = tokio::time::timeout(Duration::from_millis(150), &mut late).await;
    assert!(waiting.is_err(), "the teardown waits for the port");
    assert!(
        rig.host.calls().contains(&"close preview-1".to_owned()),
        "the webview is closed first"
    );
    // Meanwhile the label is still taken and nothing lists it.
    assert_eq!(rig.previews.list().len(), 0);
    let other = rig.previews.open(rig.request("p2", "web")).await.unwrap();
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-2 {}", other.port)),
        "the label of the half-closed open was not reused"
    );
    // Free the port: the teardown ends and only then the slot goes.
    rig.connection().previews.lock().unwrap()[0]
        .finished
        .lock()
        .unwrap()
        .take();
    let error = late.await.unwrap_err();
    assert!(matches!(error, PreviewError::NoSuchPreview(1)), "{error}");
    let third = rig.previews.open(rig.request("p3", "web")).await.unwrap();
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-1 {}", third.port)),
        "now the label is free"
    );
}

#[tokio::test]
async fn a_listener_that_ends_for_good_retires_its_view_and_frees_the_slot() {
    let rig = rig();
    rig.start(&local("web")).await;
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let (status, stopped) = {
        let connection = rig.connection();
        let previews = connection.previews.lock().unwrap();
        (Arc::clone(&previews[0].status), previews[0].stopped.clone())
    };
    // An open stayed unanswered past the bound: the listener ended with a
    // service failure, not with its connection.
    status.send_modify(|s| {
        s.failure = Some(PreviewFailure::ServiceNotResponding("no answer".into()));
        s.ended = true;
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !rig.previews.list().is_empty() || stopped.has_changed().is_ok() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the view was retired");
    assert!(rig.host.calls().contains(&"close preview-1".to_owned()));
    assert!(
        rig.events.lock().unwrap().contains(&PreviewEvent::Failed(
            PreviewFailure::ServiceNotResponding("no answer".into())
        )),
        "the tab was told why"
    );
    // The slot is free again once teardown is done.
    let again = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert_eq!(again.id, 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn closing_and_reopening_between_lookup_and_dispatch_never_touches_the_replacement() {
    let rig = Arc::new(rig());
    rig.start(&local("web")).await;
    let old = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    *rig.host.pause.0.lock().unwrap() = true;
    let dispatching = {
        let rig = Arc::clone(&rig);
        tokio::task::spawn_blocking(move || rig.previews.navigate(old.id, "/old"))
    };
    // The dispatch is in the host, paused.
    tokio::time::timeout(Duration::from_secs(2), async {
        while !rig.host.calls().iter().any(|c| c.starts_with("navigate")) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the dispatch reached the host");
    // A close now has to wait for the dispatch: retirement and dispatch
    // take the same lock.
    let closing = {
        let rig = Arc::clone(&rig);
        tokio::spawn(async move { rig.previews.close(old.id).await })
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(!closing.is_finished(), "the close waits for the dispatch");
    {
        let (paused, wake) = &rig.host.pause;
        *paused.lock().unwrap() = false;
        wake.notify_all();
    }
    dispatching.await.unwrap().unwrap();
    assert!(closing.await.unwrap());
    let new = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert_ne!(new.id, old.id);
    let calls = rig.host.calls();
    let navigate = calls
        .iter()
        .position(|c| c.starts_with("navigate"))
        .unwrap();
    let close = calls.iter().position(|c| c == "close preview-1").unwrap();
    let create = calls
        .iter()
        .rposition(|c| c.starts_with("create preview-1"))
        .unwrap();
    assert!(navigate < close && close < create, "{calls:?}");
    assert_eq!(
        calls.iter().filter(|c| c.starts_with("navigate")).count(),
        1,
        "nothing reached the replacement"
    );
}

#[tokio::test]
async fn an_open_pending_while_the_main_page_reloads_registers_no_view() {
    let rig = rig();
    rig.start(&local("web")).await;
    let gate = Arc::new(tokio::sync::Notify::new());
    *rig.connection().preview_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let request = rig.request("p1", "web");
    let first = rig.previews.open(request);
    tokio::pin!(first);
    tokio::select! {
        biased;
        _ = &mut first => panic!("the open finished before its listener"),
        () = tokio::task::yield_now() => {}
    }
    // The page reloads: its tabs are closed, then the pending open resumes.
    rig.previews.page_reloaded();
    rig.previews.close_all().await;
    *rig.connection().preview_gate.lock().unwrap() = None;
    gate.notify_one();
    let error = first.await.unwrap_err();
    assert!(matches!(error, PreviewError::PageGone), "{error}");
    assert_eq!(rig.previews.list().len(), 0);
    assert!(
        !rig.host.calls().iter().any(|c| c.starts_with("create")),
        "no native view was registered for a page that is gone"
    );
    let stopped = rig.connection().previews.lock().unwrap()[0].stopped.clone();
    assert!(stopped.has_changed().is_err(), "its listener was closed");
    // An open that began before the reload and only now reaches the app is
    // refused up front, and a new one on the new page works.
    let mut stale = rig.request("p2", "web");
    stale.epoch = 0;
    assert!(matches!(
        rig.previews.open(stale).await,
        Err(PreviewError::PageGone)
    ));
    rig.previews.open(rig.request("p2", "web")).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn a_failed_native_close_keeps_the_label_reserved_and_is_retried_until_it_works() {
    let rig = rig();
    rig.start(&local("web")).await;
    *rig.host.fail_close.lock().unwrap() = 2;
    let first = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert!(rig.previews.close(first.id).await);
    // The webview may still exist: another open must not take its label.
    let other = rig.previews.open(rig.request("p2", "web")).await.unwrap();
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-2 {}", other.port)),
        "preview-1 stayed reserved"
    );
    // The retries run in the background until the close works.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let closes = rig
        .host
        .calls()
        .iter()
        .filter(|c| *c == "close preview-1")
        .count();
    assert_eq!(closes, 3, "two failures, then success");
    let third = rig.previews.open(rig.request("p3", "web")).await.unwrap();
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-1 {}", third.port)),
        "the label is free once the close worked"
    );
}

#[tokio::test(start_paused = true)]
async fn a_native_close_that_never_works_is_tried_a_bounded_number_of_times() {
    let rig = rig();
    rig.start(&local("web")).await;
    *rig.host.fail_close.lock().unwrap() = 1000;
    let first = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert!(rig.previews.close(first.id).await);
    tokio::time::sleep(Duration::from_secs(30)).await;
    let closes = |rig: &Rig| {
        rig.host
            .calls()
            .iter()
            .filter(|c| *c == "close preview-1")
            .count()
    };
    assert_eq!(closes(&rig), CLOSE_RETRIES as usize, "bounded");
    // Still reserved: a child may still exist.
    let other = rig.previews.open(rig.request("p2", "web")).await.unwrap();
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-2 {}", other.port))
    );
}

#[tokio::test]
async fn a_reload_retires_only_the_views_of_the_page_that_went() {
    let rig = rig();
    rig.start(&local("web")).await;
    let old = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    rig.previews.page_reloaded();
    // The new page opens its view before the old page's cleanup runs.
    let new = rig.previews.open(rig.request("p2", "web")).await.unwrap();
    rig.previews.close_retired().await;
    let alive: Vec<_> = rig.previews.list().into_iter().map(|v| v.0).collect();
    assert_eq!(
        alive,
        [new.id],
        "the new view survived, the old one is gone"
    );
    assert!(!rig.previews.close(old.id).await);
    // A second cleanup changes nothing.
    rig.previews.close_retired().await;
    assert_eq!(rig.previews.list().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_close_retries_are_one_and_never_reach_a_newer_view() {
    let rig = Arc::new(rig());
    rig.start(&local("web")).await;
    *rig.host.fail_close.lock().unwrap() = 1;
    let first = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert!(
        rig.previews.close(first.id).await,
        "the native close failed once"
    );
    *rig.host.pause_close.0.lock().unwrap() = true;
    let table = Arc::clone(&rig.previews.table);
    let host = Arc::clone(&rig.previews.host);
    let retry = |table: Arc<Mutex<Table>>, host: Arc<dyn PreviewHost>| {
        tokio::task::spawn_blocking(move || retry_close(&table, &host, "preview-1", first.id, true))
    };
    let a = retry(Arc::clone(&table), Arc::clone(&host));
    tokio::time::timeout(Duration::from_secs(2), async {
        while rig
            .host
            .calls()
            .iter()
            .filter(|c| *c == "close preview-1")
            .count()
            < 2
        {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the first retrier is inside the host");
    // The second finds the slot claimed and does nothing.
    let b = retry(table, host).await.unwrap();
    assert!(!b, "the second retrier was a no-op");
    let closes = |rig: &Rig| {
        rig.host
            .calls()
            .iter()
            .filter(|c| *c == "close preview-1")
            .count()
    };
    assert_eq!(closes(&rig), 2, "no second native close was made");
    {
        let (paused, wake) = &rig.host.pause_close;
        *paused.lock().unwrap() = false;
        wake.notify_all();
    }
    assert!(a.await.unwrap(), "the first one freed the label");
    let newer = rig.previews.open(rig.request("p2", "web")).await.unwrap();
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-1 {}", newer.port)),
        "the label is free for a newer view"
    );
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(closes(&rig), 2, "nothing closed the newer view");
}

#[tokio::test(start_paused = true)]
async fn the_next_open_recovers_a_close_the_passive_retries_gave_up_on() {
    let rig = rig();
    rig.start(&local("web")).await;
    // The initial close and the four passive retries fail, a sixth works.
    *rig.host.fail_close.lock().unwrap() = CLOSE_RETRIES;
    let first = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert!(rig.previews.close(first.id).await);
    tokio::time::sleep(Duration::from_secs(30)).await;
    let closes = |rig: &Rig| {
        rig.host
            .calls()
            .iter()
            .filter(|c| *c == "close preview-1")
            .count()
    };
    assert_eq!(
        closes(&rig),
        CLOSE_RETRIES as usize,
        "the passive tries stopped"
    );
    // Another project's open does not recover it, and the label stays held.
    let other = rig.previews.open(rig.request("p2", "web")).await.unwrap();
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-2 {}", other.port))
    );
    assert_eq!(closes(&rig), CLOSE_RETRIES as usize);
    // The same project opening again performs the recovery, which works.
    let again = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert_eq!(closes(&rig), CLOSE_RETRIES as usize + 1);
    assert!(
        rig.host
            .calls()
            .contains(&format!("create preview-1 {}", again.port))
    );
}

#[tokio::test(start_paused = true)]
async fn a_recovery_that_fails_keeps_the_label_and_says_so() {
    let rig = rig();
    rig.start(&local("web")).await;
    *rig.host.fail_close.lock().unwrap() = 1000;
    let first = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert!(rig.previews.close(first.id).await);
    tokio::time::sleep(Duration::from_secs(30)).await;
    let error = rig
        .previews
        .open(rig.request("p1", "web"))
        .await
        .unwrap_err();
    assert!(matches!(error, PreviewError::CloseFailed(_)), "{error}");
    // Closing by its id again is the other way to ask, and also tries.
    assert!(!rig.previews.close(first.id).await);
    *rig.host.fail_close.lock().unwrap() = 0;
    assert!(rig.previews.close(first.id).await, "now it works");
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
}

#[tokio::test]
async fn a_probe_that_never_answers_delays_neither_the_failure_nor_the_retirement() {
    let rig = rig();
    rig.start(&local("web")).await;
    *rig.connection().service.delay.lock().unwrap() = Duration::from_secs(3600);
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let status = Arc::clone(&rig.connection().previews.lock().unwrap()[0].status);
    status.send_modify(|s| {
        s.failure = Some(PreviewFailure::RemoteUnknown);
        s.ended = true;
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while !rig.previews.list().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("retired while the probe is still pending");
    assert!(
        rig.events
            .lock()
            .unwrap()
            .contains(&PreviewEvent::Failed(PreviewFailure::RemoteUnknown))
    );
    assert_eq!(
        rig.connection().service.asked.load(Ordering::Relaxed),
        1,
        "it was asked"
    );
}

async fn retired(rig: &Rig, was: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while rig.previews.list().len() >= was {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the view was retired");
}

#[tokio::test]
async fn stopping_the_rule_retires_its_preview_while_the_connection_stays_open() {
    let rig = rig();
    rig.start(&local("web")).await;
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let stopped = rig.connection().previews.lock().unwrap()[0].stopped.clone();
    assert!(
        rig.forwards
            .stop(&rig.login.host, &ForwardId::parse("web").unwrap())
    );
    retired(&rig, 1).await;
    assert!(rig.host.calls().contains(&"close preview-1".to_owned()));
    assert!(stopped.has_changed().is_err(), "its listener closed");
    assert!(
        crate::ports::SshConnection::is_open(&*rig.connection()),
        "the shared connection stays open"
    );
    assert!(
        rig.events
            .lock()
            .unwrap()
            .contains(&PreviewEvent::Failed(PreviewFailure::TunnelNotRunning))
    );
    // The rule is gone, so there is nothing to preview.
    let error = rig
        .previews
        .open(rig.request("p1", "web"))
        .await
        .unwrap_err();
    assert!(matches!(error, PreviewError::TunnelNotRunning), "{error}");
}

#[tokio::test]
async fn apply_replacing_the_rule_retires_the_old_preview_and_a_new_one_works() {
    let rig = rig();
    let rule = local("web");
    rig.start(&rule).await;
    let old = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let ticket = rig.forwards.ticket(&rig.login.host, &rule.id);
    rig.forwards
        .apply(&rig.login, &rule, ticket, prompter())
        .await
        .unwrap();
    retired(&rig, 1).await;
    assert!(!rig.previews.close(old.id).await, "the old one is gone");
    let new = rig.previews.open(rig.request("p1", "web")).await.unwrap();
    assert_ne!(new.id, old.id);
    assert_eq!(rig.previews.list().len(), 1);
    // The new preview is on the new rule instance's listener.
    assert_eq!(rig.connection().previews.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn a_start_against_an_instance_that_already_stopped_is_refused() {
    let rig = rig();
    rig.start(&local("web")).await;
    let id = ForwardId::parse("web").unwrap();
    let source = rig.forwards.preview_source(&rig.login.host, &id).unwrap();
    rig.forwards.stop(&rig.login.host, &id);
    let error = source.starter.start(false).await.unwrap_err();
    assert!(matches!(error, TunnelError::Closed), "{error}");
    assert!(rig.connection().previews.lock().unwrap().is_empty());
}

/// A host that knows which views are alive and records every call that
/// breaks the lifecycle: a use of a view that is not alive, a second view
/// on a live label, a close of a view that is not alive.
#[derive(Default)]
struct ModelHost {
    live: Mutex<std::collections::BTreeSet<String>>,
    calls: Mutex<u64>,
    violations: Mutex<Vec<String>>,
}

impl ModelHost {
    fn used(&self, what: &str, label: &str) {
        *self.calls.lock().unwrap() += 1;
        if !self.live.lock().unwrap().contains(label) {
            self.violations
                .lock()
                .unwrap()
                .push(format!("{what} of {label}, which is not alive"));
        }
    }
}

impl PreviewHost for ModelHost {
    fn create(
        &self,
        label: &str,
        _port: u16,
        _bounds: Bounds,
        _events: PreviewEvents,
    ) -> Result<(), PreviewHostError> {
        *self.calls.lock().unwrap() += 1;
        if !self.live.lock().unwrap().insert(label.to_owned()) {
            self.violations
                .lock()
                .unwrap()
                .push(format!("create on {label}, which is alive"));
        }
        Ok(())
    }

    fn navigate(&self, label: &str, _url: &str) -> Result<(), PreviewHostError> {
        self.used("navigate", label);
        Ok(())
    }

    fn reload(&self, label: &str) -> Result<(), PreviewHostError> {
        self.used("reload", label);
        Ok(())
    }

    fn place(&self, label: &str, _bounds: Bounds) -> Result<(), PreviewHostError> {
        self.used("place", label);
        Ok(())
    }

    fn close(&self, label: &str) -> Result<(), PreviewHostError> {
        *self.calls.lock().unwrap() += 1;
        if !self.live.lock().unwrap().remove(label) {
            self.violations
                .lock()
                .unwrap()
                .push(format!("close of {label}, which is not alive"));
        }
        Ok(())
    }
}

/// xorshift64, so a failing sequence replays from its seed.
struct Dice(u64);

impl Dice {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    /// An index into a slice of `len` items.
    fn index(&mut self, len: usize) -> usize {
        let drawn = self.below(u64::try_from(len).unwrap());
        usize::try_from(drawn).unwrap()
    }
}

/// Waits until the listeners and views of a retirement that runs on its
/// own task are gone, or fails.
async fn settled(previews: &Previews, host: &ModelHost, rig: &Rig, want: usize) {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let live = host.live.lock().unwrap().len();
            if previews.list().len() == want && live == want && live_listeners(rig) == want {
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "no settling to {want}: table {}, webviews {}, listeners {}",
            previews.list().len(),
            host.live.lock().unwrap().len(),
            live_listeners(rig)
        )
    });
}

/// Preview listeners that have not ended, over every connection made.
fn live_listeners(rig: &Rig) -> usize {
    rig.connector
        .made
        .lock()
        .unwrap()
        .iter()
        .flat_map(|c| {
            c.previews
                .lock()
                .unwrap()
                .iter()
                .map(|p| p.stopped.has_changed().is_ok())
                .collect::<Vec<_>>()
        })
        .filter(|alive| *alive)
        .count()
}

/// Every order of open, navigate, reload, place, close (twice too),
/// window close (`close_all`), a reload of the main page, a stop of the
/// rule and its start again, drawn from a seed. After each event, once
/// the retirements that run on their own tasks have finished, the table,
/// the webviews and the listeners are the same set: no webview leaks, none
/// is used after its close, close is idempotent, and an id that was closed
/// never reaches the view that took its label.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one walk over every event, kept in one place"
)]
async fn any_order_of_the_lifecycle_events_leaks_no_view_and_uses_none_after_close() {
    for seed in [1_u64, 7, 42, 2026, 0x9e37_79b9_7f4a_7c15] {
        let rig = rig();
        let host = Arc::new(ModelHost::default());
        let previews = Previews::new(
            Arc::clone(&rig.forwards),
            Arc::clone(&host) as Arc<dyn PreviewHost>,
        );
        let rule = local("web");
        rig.start(&rule).await;
        let mut running = true;
        let mut dice = Dice(seed);
        // Every id ever issued, and whether it is still open.
        let mut issued: Vec<(PreviewId, bool)> = Vec::new();
        let mut trace = Vec::new();
        let (mut opened_n, mut stale_n, mut closed_n) = (0, 0, 0);
        for step in 0..200 {
            // Weighted: closing the world (7, 8, 9) is rare, as it is in use.
            const EVENTS: [u64; 24] = [
                0, 0, 0, 0, 0, 0, 3, 3, 3, 4, 4, 5, 5, 6, 6, 6, 6, 7, 8, 9, 0, 0, 3, 6,
            ];
            let event = EVENTS[dice.index(EVENTS.len())];
            trace.push(event);
            // Half the time an id that is open, so the events act on
            // views and not only on stale ids.
            let pick = |dice: &mut Dice, issued: &[(PreviewId, bool)]| {
                let open: Vec<_> = issued.iter().filter(|(_, open)| *open).collect();
                if !open.is_empty() && dice.below(2) == 0 {
                    return Some(*open[dice.index(open.len())]);
                }
                (!issued.is_empty()).then(|| issued[dice.index(issued.len())])
            };
            match event {
                0..=2 => {
                    let project = format!("p{}", dice.below(10));
                    let request = OpenPreview {
                        epoch: previews.page_epoch(),
                        ..rig.request(&project, "web")
                    };
                    match previews.open(request).await {
                        Ok(opened) => {
                            assert!(running, "seed {seed} step {step}: opened with no rule");
                            assert!(issued.iter().all(|(id, _)| *id < opened.id));
                            opened_n += 1;
                            issued.push((opened.id, true));
                        }
                        Err(error) => assert!(
                            matches!(
                                error,
                                PreviewError::ProjectHasOne
                                    | PreviewError::TooMany
                                    | PreviewError::TunnelNotRunning
                            ),
                            "seed {seed} step {step}: {error}"
                        ),
                    }
                }
                3..=5 => {
                    if let Some((id, open)) = pick(&mut dice, &issued) {
                        let before = *host.calls.lock().unwrap();
                        let result = match event {
                            3 => previews.navigate(id, "/x"),
                            4 => previews.reload(id),
                            _ => previews.place(id, BOUNDS),
                        };
                        let now_open = previews.list().iter().any(|v| v.0 == id);
                        assert_eq!(result.is_ok(), now_open, "seed {seed} step {step}");
                        if !now_open {
                            stale_n += 1;
                            assert!(!open || !running || result.is_err());
                            assert_eq!(
                                *host.calls.lock().unwrap(),
                                before,
                                "seed {seed} step {step}: a stale id reached the host"
                            );
                        }
                    }
                }
                6 => {
                    if let Some((id, _)) = pick(&mut dice, &issued) {
                        let was_open = previews.list().iter().any(|v| v.0 == id);
                        assert_eq!(
                            previews.close(id).await,
                            was_open,
                            "seed {seed} step {step}"
                        );
                        closed_n += u32::from(was_open);
                        // Idempotent: the second close finds nothing.
                        let calls = *host.calls.lock().unwrap();
                        assert!(!previews.close(id).await, "seed {seed} step {step}");
                        assert_eq!(*host.calls.lock().unwrap(), calls);
                    }
                }
                7 => previews.close_all().await,
                8 => {
                    previews.page_reloaded();
                    previews.close_retired().await;
                }
                _ => {
                    if running {
                        rig.forwards.stop(&rig.login.host, &rule.id);
                    } else {
                        rig.start(&rule).await;
                    }
                    running = !running;
                }
            }
            // A stop leaves views only for a moment: wait for the
            // retirements that run on their own task.
            let want = if running { previews.list().len() } else { 0 };
            settled(&previews, &host, &rig, want).await;
            assert!(
                host.violations.lock().unwrap().is_empty(),
                "seed {seed} step {step}, events {trace:?}: {:?}",
                host.violations.lock().unwrap()
            );
            let projects: std::collections::BTreeSet<_> =
                previews.list().into_iter().map(|v| v.1).collect();
            assert_eq!(projects.len(), previews.list().len(), "one per project");
            assert!(previews.list().len() <= MAX_PREVIEWS);
            for (id, open) in &mut issued {
                *open = previews.list().iter().any(|v| v.0 == *id);
            }
        }
        // The sequence did exercise the lifecycle, not only refusals.
        assert!(
            opened_n >= 10 && stale_n >= 10 && closed_n >= 3,
            "seed {seed}: {opened_n} opens, {stale_n} stale uses, {closed_n} closes"
        );
        // The end of the app: nothing is left.
        previews.close_all().await;
        settled(&previews, &host, &rig, 0).await;
        assert!(host.violations.lock().unwrap().is_empty());
    }
}

/// An address typed or pasted in the tab is raw text, not the engine's
/// parsed URL, so the refusal reports it through the same rule: any `@`
/// omits the whole text, whatever surrounds it, and a query or fragment is
/// never shown.
#[tokio::test]
async fn a_refused_address_is_reported_omitted_or_without_its_query() {
    let rig = rig();
    rig.start(&local("web")).await;
    rig.previews.open(rig.request("p1", "web")).await.unwrap();
    let long_scheme = "a".repeat(64);
    let pasted = [
        "  https://user:pw@evil.test/x?token=s3cret#f".to_owned(),
        "	https://us
er:pw@evil.test/x?token=s3cret"
            .to_owned(),
        format!(" {long_scheme}://user:pw@evil.test/x?token=s3cret"),
        "user:pw@evil.test/x".to_owned(),
        "(https://user:pw@evil.test/x".to_owned(),
        r"x-app://user:some\password@outside.test/x".to_owned(),
        "  https://evil.test/x?token=s3cret#f  ".to_owned(),
    ];
    for text in &pasted {
        assert!(rig.previews.navigate(1, text).is_err(), "{text:?}");
    }
    let reported: Vec<String> = rig
        .events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            PreviewEvent::Blocked { url, .. } => Some(url.clone()),
            PreviewEvent::Failed(_) | PreviewEvent::Page { .. } => None,
        })
        .collect();
    let mut expected = vec!["[omitted]".to_owned(); 6];
    expected.push("https://evil.test/x".to_owned());
    assert_eq!(reported, expected);
}
