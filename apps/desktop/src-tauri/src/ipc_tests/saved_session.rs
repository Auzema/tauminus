// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tauminus_app::Files;
use tauminus_app::notify::TransferNotice;
use tauri::test::MockRuntime;
use tauri::{App, Manager as _};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use super::status_subscriptions::{app_with_events, expect_delivery};
use super::{SecretFlowCanaries, call, sshd};

const MASTER: &str = "fixture-228-discovery-master";
const PHRASE: &str = r"fixture-228\discovery-key-passphrase";

const UPLOAD_BODY: &str = r"fixture-228\upload-private-body";

fn save_host(app: &App<MockRuntime>, port: u16, key_file: &Path) -> String {
    call(app, "vault_create", json!({"password": MASTER})).unwrap();
    let identity = call(
        app,
        "identity_save",
        json!({"identity": {
            "name": "Build identity", "user": sshd::current_user(), "passphrase": PHRASE,
            "privateKey": std::fs::read_to_string(key_file).unwrap()
        }}),
    )
    .unwrap();
    std::fs::remove_file(key_file).unwrap();
    let saved = call(
        app,
        "host_save",
        json!({"host": {
            "label": "Build host", "address": "127.0.0.1",
            "settings": {"port": port, "identity": identity, "identityAgent": "none"}
        }}),
    )
    .unwrap();
    assert_eq!(saved["hosts"][0]["settings"]["identity"], identity);
    saved["hosts"][0]["id"].as_str().unwrap().to_owned()
}

fn check_upload(app: &App<MockRuntime>, host: &str, local: &Path, remote: &Path) {
    let source = local.join("release.txt");
    std::fs::write(&source, UPLOAD_BODY).unwrap();
    let opened = call(
        app,
        "sftp_open",
        json!({"host": host, "onPrompt": "__CHANNEL__:51", "onClosed": "__CHANNEL__:52"}),
    )
    .unwrap();
    let session = opened["id"].as_u64().unwrap();
    // The user picked the file and approved the remote folder, as the SFTP pane asks.
    let plan = app
        .state::<crate::files::grants::TransferGrants>()
        .upload_plan(&source, u32::try_from(session).unwrap(), remote);
    let upload = |into: &Path| {
        call(
            app,
            "transfer_sftp_file",
            json!({"spec":{"from":null,"path":source,"to":session,"into":into,"name":"release.txt","replace":null},"plan":plan}),
        )
    };
    let mut notices = app.state::<Arc<Files>>().notice_events();
    let transfer = upload(remote).unwrap().as_u64().unwrap();
    let (_, status) = tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(10), notices.recv())
            .await
            .expect("upload completion notice")
            .unwrap()
    });
    assert_eq!(status, TransferNotice::Completed);
    let rows = call(app, "transfers_status", json!({})).unwrap();
    let [row] = rows.as_array().unwrap().as_slice() else {
        panic!("expected one upload")
    };
    let destination = remote.join("release.txt");
    assert_eq!(row["id"], transfer);
    assert_eq!(row["session"], session);
    assert_eq!(row["direction"], "upload");
    assert_eq!(row["status"]["kind"], "completed");
    assert_eq!(row["source"], json!(source));
    assert_eq!(row["destination"], json!(destination));
    assert!(
        std::fs::read(destination).unwrap() == UPLOAD_BODY.as_bytes(),
        "wrong uploaded file contents"
    );

    call(app, "sftp_close", json!({"id": session})).unwrap();
    let refused = remote.join("closed-session");
    std::fs::create_dir(&refused).unwrap();
    assert_eq!(
        upload(&refused).unwrap_err(),
        super::local_transfer::closed_session_refusal()
    );
    let remaining = call(app, "transfers_status", json!({})).unwrap();
    assert_eq!(remaining, rows);
    assert!(std::fs::read_dir(refused).unwrap().next().is_none());
}

async fn exchange_forward_http(service: TcpListener, port: u16, canaries: &SecretFlowCanaries) {
    const PAGE: &str =
        include_str!("../../../../../crates/tauminus-ssh/tests/fixtures/m8-index.html");
    let request =
        format!("GET /index.html HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
        PAGE.len()
    );
    let serve = async {
        // The startup reachability probe opens the service and closes it without a request.
        let (mut peer, received) = loop {
            let (mut peer, _) = service.accept().await.unwrap();
            let mut received = Vec::new();
            peer.read_to_end(&mut received).await.unwrap();
            if !received.is_empty() {
                break (peer, received);
            }
        };
        canaries.check("request at the forwarded service", &received);
        assert!(
            received == request.as_bytes(),
            "wrong request at the service"
        );
        peer.write_all(response.as_bytes()).await.unwrap();
    };
    let fetch = async {
        let mut client = TcpStream::connect((Ipv4Addr::LOCALHOST, port))
            .await
            .unwrap();
        client.write_all(request.as_bytes()).await.unwrap();
        client.shutdown().await.unwrap();
        let mut received = Vec::new();
        client.read_to_end(&mut received).await.unwrap();
        canaries.check("response from the local tunnel", &received);
        assert!(
            received == response.as_bytes(),
            "wrong response from the tunnel"
        );
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(serve, fetch)
    })
    .await
    .expect("request and response through the saved forward");
}

fn check_local_forward(app: &App<MockRuntime>, host: &str, canaries: &SecretFlowCanaries) {
    let service =
        tauri::async_runtime::block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))).unwrap();
    let service_port = service.local_addr().unwrap().port();
    let shape = json!({
        "kind": "local", "bind": "loopback", "port": 0, "toHost": "127.0.0.1", "toPort": service_port
    });
    let mut draft = shape.clone();
    draft["label"] = json!("M8 page");
    let saved = call(
        app,
        "host_edit_forward",
        json!({"id": host, "edit": {"kind": "save", "rule": draft}}),
    )
    .unwrap();
    let rule = saved["hosts"][0]["forwards"][0]["id"].as_str().unwrap();
    let status = || call(app, "forwards_status", json!({"waitIfEmpty": false})).unwrap();
    assert_eq!(status(), json!([]));
    let started = call(
        app,
        "forward_start",
        json!({"host": host, "ruleId": rule, "onPrompt": "__CHANNEL__:61"}),
    )
    .unwrap();
    let port: u16 = serde_json::from_value(started).unwrap();
    assert_ne!(port, 0);
    assert_ne!(port, service_port);
    tauri::async_runtime::block_on(exchange_forward_http(service, port, canaries));

    let rows = status();
    let [row] = rows.as_array().unwrap().as_slice() else {
        panic!("expected one active local tunnel")
    };
    assert_eq!(row["host"], host);
    assert_eq!(row["rule"], rule);
    assert_eq!(row["running"], shape);
    assert_eq!(row["port"], port);
    assert_eq!(row["phase"], "active");
    assert_eq!(row["transportConnected"], true);
    assert_eq!(row["exposed"], false);
    assert_eq!(row["total"], 1);
    assert_eq!(
        call(app, "forward_stop", json!({"host": host, "ruleId": rule})).unwrap(),
        true
    );
    assert_eq!(status(), json!([]));
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Err(error) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
                assert_eq!(error.kind(), std::io::ErrorKind::AddrInUse);
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("stopped tunnel releases its loopback port");
    });
}

fn start_remote(binary: &Path, host_dir: &sshd::Scratch) -> sshd::Sshd {
    let dir = host_dir.0.to_str().unwrap();
    sshd::keygen(
        &host_dir.0,
        &["-q", "-t", "ed25519", "-N", PHRASE, "-f", "identity"],
    );
    sshd::Sshd::start(
        binary,
        &[&host_dir.path("identity.pub")],
        None,
        sshd::SshdOptions {
            extra: vec![
                "Subsystem sftp internal-sftp".into(),
                format!("SetEnv PATH=/usr/bin:/bin HOME={dir}"),
            ],
            ..sshd::SshdOptions::default()
        },
    )
}

/// Opens an agent on the saved host's link, types a line to it and closes it.
fn check_agent(
    app: &App<MockRuntime>,
    host: &str,
    folder: &str,
    events: &std::sync::mpsc::Receiver<(u32, Value)>,
    canaries: &SecretFlowCanaries,
) {
    call(app, "agent_list", json!({"onEvent": "__CHANNEL__:41"})).unwrap();
    let opened = call(
        app,
        "agent_open_plain",
        json!({
            "request": {
                "hostId": host, "cli": "custom", "executable": "/bin/sh", "folder": folder,
                "args": ["-c", "env > environment; read line; printf %s \"$line\" > typed; read end"]
            },
            "size": {"cols": 80, "rows": 24},
            "onOutput": "__CHANNEL__:42", "onExit": "__CHANNEL__:43"
        }),
    )
    .unwrap();
    canaries.check_json("opened agent", &opened);
    let key = &opened["key"];
    assert_eq!(key["hostId"], host);
    expect_delivery(events, canaries, [41], |v| {
        v["kind"] == "row" && v["row"]["key"] == *key && v["row"]["attached"] == true
    });
    let session = &opened["session"];
    call(
        app,
        "session_write",
        json!({"id": session, "data": "release\r"}),
    )
    .unwrap();
    let typed = Path::new(folder).join("typed");
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(10), async {
            while std::fs::read_to_string(&typed).unwrap_or_default() != "release" {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the agent read the line");
    });
    canaries.check(
        "agent environment",
        &std::fs::read(Path::new(folder).join("environment")).unwrap(),
    );
    call(app, "session_close", json!({"id": session})).unwrap();
    expect_delivery(events, canaries, [41], |v| {
        v["kind"] == "removed" && v["key"] == *key
    });
}

fn connect_saved_host(
    app: &App<MockRuntime>,
    host: &str,
    events: &std::sync::mpsc::Receiver<(u32, Value)>,
    canaries: &SecretFlowCanaries,
) -> Vec<tokio::task::AbortHandle> {
    let subscription = call(
        app,
        "link_status",
        json!({"id": host, "onStatus": "__CHANNEL__:31"}),
    )
    .unwrap();
    call(
        app,
        "link_reconnect",
        json!({"id": host, "onPrompt": "__CHANNEL__:32"}),
    )
    .unwrap();
    expect_delivery(events, canaries, [31], |v| {
        v["connection"]["kind"] == "connected"
    });
    let retiring = app
        .state::<Arc<crate::host_links::SavedLinks>>()
        .status_task_handles();
    call(
        app,
        "link_status_release",
        json!({"id": host, "subscription": subscription}),
    )
    .unwrap();
    retiring
}

#[test]
fn saved_host_agent_upload_and_tunnel_publish_only_public_state() {
    let Some(binary) = sshd::sshd_binary() else {
        return;
    };
    let canaries = SecretFlowCanaries(vec![
        MASTER,
        PHRASE,
        "BEGIN OPENSSH PRIVATE KEY",
        UPLOAD_BODY,
    ]);
    if canaries.checked_child(saved_host_agent_upload_and_tunnel_publish_only_public_state) {
        return;
    }
    let host_dir = sshd::Scratch::new("saved-session-host");
    let folder = host_dir.path("build folder");
    std::fs::create_dir(&folder).unwrap();
    let folder = folder.to_str().unwrap();

    let sshd = start_remote(&binary, &host_dir);

    let (app, scratch, events) = app_with_events("saved-session");
    app.manage(canaries.clone());
    std::fs::write(
        scratch.0.join("config/known_hosts"),
        format!("[127.0.0.1]:{} {}", sshd.port, sshd.host_public_key()),
    )
    .unwrap();
    let host = save_host(&app, sshd.port, &host_dir.path("identity"));
    let retiring = connect_saved_host(&app, &host, &events, &canaries);
    check_agent(&app, &host, folder, &events, &canaries);
    check_upload(&app, &host, &scratch.0, Path::new(folder));
    check_local_forward(&app, &host, &canaries);
    super::status_subscriptions::finish_status(&app, &events, &canaries, retiring);
}
