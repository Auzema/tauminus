// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeSet;
use std::sync::{
    Arc,
    mpsc::{Receiver, channel},
};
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

/// Close the three subscription producers, including tasks released earlier in the test,
/// before checking every callback left after the last expected delivery.
pub(super) fn finish_status(
    app: &App<MockRuntime>,
    events: &Receiver<(u32, Value)>,
    canaries: &SecretFlowCanaries,
    mut tasks: Vec<tokio::task::AbortHandle>,
) {
    let links = app.state::<Arc<crate::host_links::SavedLinks>>();
    let agents = app.state::<crate::agents::AgentsState>();
    tasks.extend(links.status_task_handles());
    tasks.extend(agents.list_task_handles());
    links.clear_streams();
    agents.clear_streams();
    // The sync publisher holds this same lock throughout its channel send.
    app.state::<crate::sync::SyncState>()
        .channel
        .lock()
        .unwrap()
        .take();
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while tasks.iter().any(|task| !task.is_finished()) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("status subscriptions stopped");
    });
    for (_, event) in events.try_iter() {
        canaries.check_json("status channel", &event);
    }
}

#[test]
fn replacing_a_guard_subscription_closes_the_oldest_renderer_callback() {
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    let (app, _scratch, events) = app_with_events("guard-subscription-limit");
    let subscribe = |callback: u32| {
        call(
            &app,
            "guard_approvals",
            json!({"onEvent": format!("__CHANNEL__:{callback}")}),
        )
        .unwrap();
    };
    for callback in 1..=8 {
        subscribe(callback);
    }
    // Reload through a second generation. Each new callback is admitted at
    // the tail and eventually receives the same closure as the original ones.
    for oldest in 1..=9 {
        subscribe(oldest + 8);
        expect_delivery(&events, &canaries, [oldest], |event| {
            event["kind"] == "closed"
        });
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

    let retiring = app
        .state::<Arc<crate::host_links::SavedLinks>>()
        .status_task_handles();
    call(
        &app,
        "link_status_release",
        json!({"id": host, "subscription": subscriptions[0]}),
    )
    .unwrap();
    subscribe(&host, 19).unwrap();
    expect_delivery(&events, &canaries, [19], disabled);
    assert_eq!(subscribe(&host, 20).unwrap_err()["code"], "not_allowed");
    finish_status(&app, &events, &canaries, retiring);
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

    let retiring = agents.list_task_handles();
    agents.clear_streams();
    subscribe(18).unwrap();
    expect_delivery(&events, &canaries, [18], |event| {
        event["kind"] == "rows" && event["rows"][0]["key"]["runtimeId"] == "$1"
    });
    finish_status(&app, &events, &canaries, retiring);
}

#[test]
fn trailing_link_agent_and_sync_callbacks_are_checked_through_shutdown() {
    use tauri::ipc::JavaScriptChannelId;

    let canaries = SecretFlowCanaries(vec![PASSWORD]);
    for leak in [None, Some(19), Some(18), Some(27)] {
        let (app, _scratch, events) = app_with_events("trailing-status-control");
        let saved = call(
            &app,
            "host_save",
            json!({"host": {"label": "local fixture", "address": "127.0.0.1"}}),
        )
        .unwrap();
        let host = &saved["hosts"][0]["id"];
        call(&app, "link_disable", json!({"id": host, "disabled": true})).unwrap();
        call(
            &app,
            "link_status",
            json!({"id": host, "onStatus": "__CHANNEL__:19"}),
        )
        .unwrap();
        call(&app, "agent_list", json!({"onEvent": "__CHANNEL__:18"})).unwrap();
        call(&app, "sync_listen", json!({"onStatus": "__CHANNEL__:27"})).unwrap();

        let view = app.get_webview_window("main").unwrap();
        let channels = [19, 18, 27].map(|id| {
            let callback = format!("__CHANNEL__:{id}")
                .parse::<JavaScriptChannelId>()
                .unwrap();
            (id, callback.channel_on::<_, Value>(view.as_ref().clone()))
        });
        for (_, channel) in &channels {
            channel
                .send(json!({"fixture": "final expected delivery"}))
                .unwrap();
        }
        expect_delivery(&events, &canaries, [19, 18, 27], |value| {
            value["fixture"] == "final expected delivery"
        });
        for (id, channel) in &channels {
            let note = if Some(*id) == leak {
                PASSWORD
            } else {
                "ordinary trailing event"
            };
            channel.send(json!({"status": [{"note": note}]})).unwrap();
        }
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            finish_status(&app, &events, &canaries, vec![]);
        }));
        if let Some(id) = leak {
            let panic = result.expect_err("a trailing callback contained the fixture password");
            assert!(
                panic.downcast_ref::<String>().map(String::as_str)
                    == Some("secret in status channel"),
                "unexpected diagnostic for trailing callback {id}"
            );
        } else {
            result.unwrap();
        }
    }
}
