// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauminus_domain::{HostRef, RuntimeId, RuntimeInstance, SessionKey};
use tauri::ipc::{CallbackFn, InvokeResponseBody};
use tauri::test::{MockRuntime, mock_builder};
use tauri::{App, Manager as _};

use super::{Scratch, SecretFlowCanaries, app_with_builder, call, save_password_identity};

const MASTER: &str = "fixture-228-status-master";
const PASSWORD: &str = r"fixture-228\status-password";

pub(super) fn app_with_events(name: &str) -> (App<MockRuntime>, Scratch, Receiver<(u32, Value)>) {
    let (send, receive) = channel();
    let builder = mock_builder().channel_interceptor(move |_, CallbackFn(id), _, body| {
        if let InvokeResponseBody::Json(text) = body {
            let _ = send.send((id, serde_json::from_str(text).unwrap()));
        }
        true
    });
    let (app, scratch) = app_with_builder(name, |_| {}, builder);
    (app, scratch, receive)
}

/// Wait for the matching event on each distinct renderer callback.
pub(super) fn expect_delivery(
    events: &Receiver<(u32, Value)>,
    canaries: &SecretFlowCanaries,
    expected: impl IntoIterator<Item = u32>,
    matches: impl Fn(&Value) -> bool,
) {
    let expected: BTreeSet<_> = expected.into_iter().collect();
    let mut pending = expected.clone();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !pending.is_empty() {
        let (callback, event) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|error| panic!("missing callbacks {pending:?}: {error}"));
        canaries.check_json("status channel", &event);
        if matches(&event) {
            assert!(
                expected.contains(&callback),
                "unexpected callback {callback}"
            );
            pending.remove(&callback);
        }
    }
}

#[test]
fn status_subscription_limit_is_per_host_and_releases_one_slot() {
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(status_subscription_limit_is_per_host_and_releases_one_slot) {
        return;
    }
    let (app, _scratch, events) = app_with_events("link-subscription-limit");
    app.manage(canaries.clone());
    let identity = save_password_identity(&app, MASTER, PASSWORD);
    let save = |label: &str| {
        let saved = call(
            &app,
            "host_save",
            json!({"host": {
                "label": label, "address": format!("{label}.invalid"), "settings": {"identity": identity}
            }}),
        )
        .unwrap();
        let host = saved["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["label"] == label)
            .unwrap();
        assert_eq!(host["settings"]["identity"], identity);
        host["id"].clone()
    };
    let host = save("first");
    let other = save("second");
    let subscribe = |host: &Value, callback: u32| {
        call(
            &app,
            "link_status",
            json!({"id": host, "onStatus": format!("__CHANNEL__:{callback}")}),
        )
    };
    let subscriptions: Vec<_> = (1..=16)
        .map(|callback| subscribe(&host, callback).unwrap())
        .collect();
    expect_delivery(&events, &canaries, 1..=16, |event| {
        event["kind"] == "status"
    });

    assert_eq!(subscribe(&host, 17).unwrap_err()["code"], "not_allowed");
    subscribe(&other, 18).unwrap();
    expect_delivery(&events, &canaries, [18], |event| event["kind"] == "status");
    call(&app, "link_disable", json!({"id": host, "disabled": true})).unwrap();
    let disabled = |event: &Value| event["connection"]["kind"] == "disabled";
    expect_delivery(&events, &canaries, 1..=16, disabled);

    call(
        &app,
        "link_status_release",
        json!({"id": host, "subscription": subscriptions[0]}),
    )
    .unwrap();
    subscribe(&host, 19).unwrap();
    expect_delivery(&events, &canaries, [19], disabled);
    assert_eq!(subscribe(&host, 20).unwrap_err()["code"], "not_allowed");
}

#[test]
fn status_subscription_limit_keeps_all_agents_list_receivers() {
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(status_subscription_limit_keeps_all_agents_list_receivers) {
        return;
    }
    let (app, _scratch, events) = app_with_events("agent-list-subscription-limit");
    app.manage(canaries.clone());
    save_password_identity(&app, MASTER, PASSWORD);
    let subscribe = |callback: u32| {
        call(
            &app,
            "agent_list",
            json!({"onEvent": format!("__CHANNEL__:{callback}")}),
        )
    };
    for callback in 1..=16 {
        subscribe(callback).unwrap();
    }
    expect_delivery(&events, &canaries, 1..=16, |event| {
        event == &json!({"kind":"rows","rows":[]})
    });
    assert_eq!(subscribe(17).unwrap_err()["code"], "limit_reached");

    let agents = app.state::<crate::agents::AgentsState>();
    let key = SessionKey::new(
        HostRef::Local,
        RuntimeInstance::tmux(41, 23),
        RuntimeId::parse("$1").unwrap(),
    );
    agents.sessions.discovered(key, None, None, None).unwrap();
    expect_delivery(&events, &canaries, 1..=16, |event| {
        event["kind"] == "row" && event["row"]["key"]["runtimeId"] == "$1"
    });

    agents.clear_streams();
    subscribe(18).unwrap();
    expect_delivery(&events, &canaries, [18], |event| {
        event["kind"] == "rows" && event["rows"][0]["key"]["runtimeId"] == "$1"
    });
}
