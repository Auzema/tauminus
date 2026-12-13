// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauminus_agents::journal::{Decoder, Watched};
use tauminus_app::SessionManager;
use tauminus_app::recording::Recordings;
use tauminus_domain::{HostRef, SessionKey, SessionMeta};
use tauri::{Manager as _, ipc::Channel};

use crate::agents::{AgentKeyView, AgentsState, app_with_test_agents};
use crate::ipc_tests::{attach_terminal, call, git_test_project, init_test_git};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario through the IPC commands, checked step by step"
)]
fn only_the_attached_launch_and_current_journal_reach_the_sealed_recording() {
    let (app, scratch) = app_with_test_agents("recorded-agent-journal");
    call(
        &app,
        "vault_create",
        json!({"password":"ordinary fixture passphrase"}),
    )
    .unwrap();
    let folder = scratch.0.join("project");
    init_test_git(&folder);
    let project = git_test_project(&app, &folder);
    let key: AgentKeyView = serde_json::from_value(
        call(
            &app,
            "agent_start",
            json!({"request":{
                "hostId":null,"cli":"claude-code","args":[],"projectId":project,"folder":folder
            }}),
        )
        .unwrap(),
    )
    .unwrap();
    let key = SessionKey::try_from(key).unwrap();
    let agents = &app.state::<AgentsState>().sessions;
    let manager = app.state::<Arc<SessionManager>>();
    let attach = || {
        tauri::async_runtime::block_on(async {
            attach_terminal(
                &manager,
                SessionMeta {
                    agent: true,
                    ..SessionMeta::local()
                },
                Channel::new(|_| Ok(())),
            )
        })
    };
    let (attached, _output, _input) = attach();
    let (other, _other_output, _other_input) = attach();
    agents
        .attach(agents.reserve(&key).unwrap(), attached)
        .unwrap();
    let launch = agents.recording_agent(attached).unwrap().launch;
    let start =
        |id| {
            call(&app, "recording_start", json!({
        "session":id,"size":{"cols":80,"rows":24},"title":"recorded pane","project":project,
        "sessionKey":"same renderer display key","host":null,"initial":null
    })).unwrap()["id"].as_str().unwrap().to_owned()
        };
    let recordings = [start(attached.get()), start(other.get())];
    let host = HostRef::Local;
    let old = agents.install_follower(&host);
    let current = agents.install_follower(&host);
    let watched = Watched::default();
    watched.watch(launch.clone());
    let mut decoder = Decoder::new(host.clone(), watched, None);
    let mut deliver = |follower, bytes: &[u8]| {
        let mut items = Vec::new();
        decoder.feed(bytes, &mut items);
        for item in items {
            agents.journal_from(&host, follower, item);
        }
    };
    deliver(
        current,
        b"{\"start\":\"restart\"}\n{\"generation\":1,\"created_ms\":1}\n",
    );
    let backlog =
        json!({"agent":launch.as_str(),"seq":1,"ms":1,"event":"PreToolUse","tool":"BeforeCatchUp"});
    deliver(current, format!("{backlog}\n").as_bytes());
    deliver(current, b"{\"caught_up\":true}\n");
    // The remote clock predates the recording. Fresh observations still belong to this run.
    let at = 1_u64;
    for (seq, follower, name) in [(2, old, "StaleFollower"), (3, current, "Read")] {
        let mut line =
            json!({"agent":launch.as_str(),"seq":seq,"ms":at,"event":"PreToolUse","tool":name})
                .to_string();
        line.push('\n');
        deliver(follower, line.as_bytes());
        deliver(follower, line.as_bytes());
    }
    for id in [attached, other] {
        call(&app, "recording_stop", json!({"session":id.get()})).unwrap();
    }
    let service = app.state::<Arc<Recordings>>();
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(15), async {
            while service
                .list()
                .await
                .unwrap()
                .iter()
                .filter(|meta| meta.complete && recordings.contains(&meta.id))
                .count()
                < 2
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    });
    call(&app, "vault_lock", json!({})).unwrap();
    assert_eq!(
        call(
            &app,
            "recording_read",
            json!({"id":recordings[0],"onChunk":"__CHANNEL__:78"})
        )
        .unwrap_err()["code"],
        "vault_locked"
    );
    call(
        &app,
        "vault_unlock",
        json!({"password":"ordinary fixture passphrase"}),
    )
    .unwrap();
    for (index, id) in recordings.into_iter().enumerate() {
        let out = Arc::new(Mutex::new(Vec::new()));
        let copy = Arc::clone(&out);
        assert!(
            tauri::async_runtime::block_on(service.read(id, move |bytes| {
                copy.lock().unwrap().extend_from_slice(bytes);
                true
            }))
            .unwrap()
        );
        let bytes = out.lock().unwrap();
        let lines: Vec<Value> = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .skip(1)
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let markers: Vec<_> = lines
            .iter()
            .filter(|event| event[1] == "m")
            .map(|event| event[2].as_str().unwrap())
            .collect();
        if index == 0 {
            assert_eq!(markers, ["tauminus:tool:Read"]);
        } else {
            assert_eq!(markers, Vec::<&str>::new());
        }
    }
}
