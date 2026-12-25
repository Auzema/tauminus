// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The observed agent commands (ADR 0051, #1047) through the IPC layer the
//! view calls: the production switch, and a passive hub a fake producer
//! drives in place of the observer (#1045, #1046).

use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauminus_app::observer::fake::FakeProducer;
use tauminus_domain::SessionId;
use tauri::Manager as _;
use tauri::ipc::{CallbackFn, InvokeResponseBody};
use tauri::test::mock_builder;

use crate::observed_agents::ObservedAgents;

use super::{app, app_with_builder, call};

const CHANNEL: u32 = 41;

const ONE: &str = "00000000000000000000000000000001";

/// What the view sees with the production switch before any session
/// attaches: no claim, nothing observed, this computer as its probe
/// reports and a saved host as remote.
#[test]
fn the_shipped_switch_observes_this_computer_only() {
    let (app, _scratch) = app("observed-passive");
    let id = call(
        &app,
        "observed_agents_watch",
        json!({"onEvent": format!("__CHANNEL__:{CHANNEL}")}),
    )
    .unwrap();
    assert!(id.is_u64(), "{id}");
    assert_eq!(
        call(&app, "observed_agents_snapshot", json!({})).unwrap(),
        json!({"watermark": 0, "rows": [], "badges": []})
    );
    for session in [1, 7, 4_000_000].map(|id| SessionId::new(id).hex()) {
        assert_eq!(
            call(
                &app,
                "observed_agents_detector",
                json!({"session": session})
            )
            .unwrap(),
            Value::Null
        );
    }
    let local = serde_json::to_value(crate::observed_agents::ObserverCapabilityView::from(
        tauminus_pty::local_probe().capability(),
    ))
    .unwrap();
    assert_eq!(
        call(&app, "observed_agents_capability", json!({"host": null})).unwrap(),
        local
    );
    assert_eq!(
        call(
            &app,
            "observed_agents_capability",
            json!({"host": "0190a8c4-1d2e-7f00-8000-000000000001"})
        )
        .unwrap(),
        json!({"status": "unsupported", "reason": "remote"})
    );
    let invalid = call(&app, "observed_agents_capability", json!({"host": "a/b"})).unwrap_err();
    assert_eq!(invalid["code"], "invalid_argument", "{invalid}");
    call(&app, "observed_agents_release", json!({"subscription": id})).unwrap();
    call(
        &app,
        "observed_agents_release",
        json!({"subscription": 999}),
    )
    .unwrap();
    assert_eq!(app.state::<ObservedAgents>().live_streams(), 0);
}

fn receive_on(events: &Receiver<(u32, Value)>, callback: u32) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (id, event) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("an observed agent event");
        if id == callback {
            return event;
        }
    }
}

/// The next `count` changes on `callback`. One wake of the stream sends what
/// is waiting as one event, so the changes of one batch can arrive in one
/// event or in several, as the forwarder happens to wake.
fn changes_on(events: &Receiver<(u32, Value)>, callback: u32, count: usize) -> Vec<Value> {
    let mut changes = Vec::new();
    while changes.len() < count {
        let event = receive_on(events, callback);
        assert_eq!(event["kind"], "changes", "{event}");
        changes.extend(event["changes"].as_array().unwrap().iter().cloned());
    }
    assert_eq!(changes.len(), count, "{changes:?}");
    changes
}

/// The commands carry what a producer reports: rows, badges, the managed
/// takeover and the claim, and never a key a managed action accepts.
#[test]
fn a_passive_hub_reaches_the_view_through_the_commands() {
    let producer = FakeProducer::new();
    let hub = Arc::clone(&producer.hub);
    let (send, events) = channel();
    let builder = mock_builder()
        .channel_interceptor(move |_, CallbackFn(id), _, body| {
            if let InvokeResponseBody::Json(text) = body {
                let _ = send.send((id, serde_json::from_str(text).unwrap()));
            }
            true
        })
        // Managed before the app installs its own, which then keeps this one.
        .manage(ObservedAgents::new(hub.clone()));
    let (app, _scratch) = app_with_builder("observed-passive", |_| {}, builder);

    let subscription = call(
        &app,
        "observed_agents_watch",
        json!({"onEvent": format!("__CHANNEL__:{CHANNEL}")}),
    )
    .unwrap();
    assert_eq!(hub.subscribers(), 1);
    assert_eq!(
        call(&app, "observed_agents_snapshot", json!({})).unwrap(),
        json!({"watermark": 0, "rows": [], "badges": []})
    );
    assert_eq!(
        call(&app, "observed_agents_detector", json!({"session": ONE})).unwrap(),
        Value::Null,
        "no claim before the session attaches"
    );

    let generation = producer.attach(1);
    assert_eq!(
        call(&app, "observed_agents_detector", json!({"session": ONE})).unwrap(),
        json!({"detector": "observer"})
    );
    producer
        .recognize(1, generation, Some("gemini-cli"))
        .unwrap();
    assert_eq!(
        receive_on(&events, CHANNEL),
        json!({"kind": "changes", "changes": [
            {"kind": "badge", "seq": 1, "sessionId": ONE, "cliId": "gemini-cli"}
        ]})
    );
    producer.found(1, generation, "claude-code", 7).unwrap();
    let changes = changes_on(&events, CHANNEL, 2);
    assert_eq!(changes[0]["kind"], "badge");
    assert_eq!(changes[0]["cliId"], Value::Null);
    let row = changes[1]["row"].clone();
    assert_eq!(row["cliId"], "claude-code");
    assert_eq!(row["sessionId"], ONE);
    let snapshot = call(&app, "observed_agents_snapshot", json!({})).unwrap();
    assert_eq!(snapshot["watermark"], 3);
    assert_eq!(snapshot["rows"], json!([row]));
    assert_eq!(snapshot["badges"], json!([]));

    // An observed run is not a managed agent: no managed action accepts it.
    let id = row["observationId"].as_str().unwrap();
    for key in [
        row.clone(),
        json!({"hostId": null, "instance": id, "runtimeId": id}),
    ] {
        let refused = call(&app, "agent_cancel", json!({"key": key})).unwrap_err();
        assert_ne!(refused, Value::Null, "{key}");
    }

    // A managed takeover of the exact session removes the run.
    producer.managed(1);
    assert_eq!(
        receive_on(&events, CHANNEL),
        json!({"kind": "changes", "changes": [
            {"kind": "removed", "seq": 4, "observationId": id}
        ]})
    );
    assert_eq!(
        call(&app, "observed_agents_detector", json!({"session": ONE})).unwrap(),
        json!({"detector": "managed"})
    );
    assert_eq!(
        call(&app, "observed_agents_capability", json!({"host": null})).unwrap(),
        json!({"status": "supported"})
    );

    // Releasing the subscription unsubscribes from the hub.
    call(
        &app,
        "observed_agents_release",
        json!({"subscription": subscription}),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while hub.subscribers() > 0 {
        assert!(Instant::now() < deadline, "the release unsubscribes");
        std::thread::yield_now();
    }
    let later = producer.attach(2);
    producer.found(2, later, "codex", 8).unwrap();
    assert!(
        events
            .recv_timeout(Duration::from_millis(100))
            .into_iter()
            .all(|(id, _)| id != CHANNEL),
        "nothing reaches a released subscription"
    );
}
