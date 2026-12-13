// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(windows)]

//! Exercise the local Windows scan with the same request and deadline as Inspector.

use std::net::TcpListener;
use tauminus_app::ports::HostExec;
use tauminus_domain::{HostRef, OsFamily};
use tauminus_pty::LocalHost;

async fn my_listeners(host: &LocalHost) -> (Option<String>, Vec<String>) {
    let request = tauminus_app::listeners::request(&HostRef::Local, OsFamily::Windows);
    let result = host
        .run(&HostRef::Local, request)
        .await
        .expect("Windows Inspector scan");
    assert_eq!(
        result.code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert!(result.stderr.is_empty() && !result.truncated && !result.stopped_at_cap);

    let owner = format!("p{}", std::process::id());
    let mut mine = false;
    let mut name = None;
    let mut endpoints = Vec::new();
    for line in String::from_utf8_lossy(&result.stdout).lines() {
        if line.starts_with('p') {
            mine = line == owner;
        } else if mine {
            if let Some(image) = line.strip_prefix('c') {
                name = Some(image.to_owned());
            } else if let Some(endpoint) = line.strip_prefix('n') {
                endpoints.push(endpoint.to_owned());
            }
        }
    }
    (name, endpoints)
}

#[tokio::test]
async fn windows_inspector_scan_tracks_a_local_listener_until_it_closes() {
    let host = LocalHost::new();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let control = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = listener.local_addr().unwrap().to_string();
    let control_endpoint = control.local_addr().unwrap().to_string();
    let image = std::env::current_exe().unwrap();
    let (name, before) = my_listeners(&host).await;
    assert_eq!(name.as_deref(), image.file_name().unwrap().to_str());
    assert!(before.contains(&endpoint) && before.contains(&control_endpoint));

    drop(listener);
    let (_, after) = my_listeners(&host).await;
    assert!(!after.contains(&endpoint));
    assert!(after.contains(&control_endpoint));
}
