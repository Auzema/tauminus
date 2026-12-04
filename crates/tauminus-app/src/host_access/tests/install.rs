// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The install commands from their generator, through the lease and the command layer, into a
//! fake SSH connection that records what the channel is sent.

use super::*;
use crate::host_install::{facts_request, sample_requests};
use std::sync::Mutex as StdLock;
use tauminus_domain::host_install::PackageManager;

#[tokio::test]
async fn an_install_lease_never_logs_in_and_needs_a_connection_that_is_open() {
    let r = rig();
    let failure = r.hosts.install_lease(&r.web).await.unwrap_err();
    assert_eq!(failure.reason, crate::preflight::Reason::NotConnected);
    assert_eq!(
        r.connector.logins.load(Ordering::SeqCst),
        0,
        "no login was made"
    );
    assert!(r.conn.commands.lock().unwrap().is_empty());
    let r = connected().await;
    let logins = r.connector.logins.load(Ordering::SeqCst);
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    assert_eq!(lease.family, OsFamily::Posix);
    assert_eq!(r.connector.logins.load(Ordering::SeqCst), logins);
}

#[tokio::test]
async fn the_command_the_channel_gets_ends_with_the_text_the_dialog_showed() {
    let r = connected().await;
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    r.conn.reply_with("tauminus", Reply::Out("done\n", 0));
    for manager in PackageManager::ALL {
        for sudo in [false, true] {
            r.conn.commands.lock().unwrap().clear();
            for (shown, request) in sample_requests(manager, "/usr/bin/pm", sudo) {
                let seen = StdLock::new(Vec::new());
                let sink = |bytes: &[u8]| seen.lock().unwrap().extend_from_slice(bytes);
                let output = lease.run_streaming(&r.web, request, &sink).await.unwrap();
                assert_eq!(output.code, Some(0));
                assert!(output.stdout.is_empty(), "a streamed call keeps no output");
                assert_eq!(&*seen.lock().unwrap(), b"done\n");
                let commands = r.conn.commands.lock().unwrap();
                let sent = commands.last().unwrap();
                // Byte for byte: the quoted words after the fixed wrapper are the shown text.
                assert!(sent.ends_with(&format!(" 'tauminus' {shown}")), "{sent}");
                // One plain line: a csh or fish login shell refuses a control character.
                assert!(!sent.chars().any(char::is_control), "{sent:?}");
                assert!(sent.contains(r#"exec 2>&1; exec "$@""#), "{sent}");
                assert!(sent.starts_with("sh -c 'exec \"$@\" 2>/dev/null' sh 'env' 'sh' '-c' "));
            }
        }
    }
}

#[tokio::test]
async fn the_facts_read_goes_out_as_one_plain_line_and_asks_for_no_install() {
    let r = connected().await;
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    r.conn.reply_with("printf %b", Reply::Out("uid\t0\t\n", 0));
    let output = lease.run(&r.web, facts_request()).await.unwrap();
    assert_eq!(output.code, Some(0));
    let commands = r.conn.commands.lock().unwrap();
    let sent = commands.last().unwrap();
    assert!(!sent.chars().any(char::is_control), "{sent:?}");
    for word in [
        "apt-get install",
        "dnf install",
        "apk add",
        "pacman -S",
        "pkg install",
    ] {
        assert!(!sent.contains(word), "{word}");
    }
}

#[tokio::test]
async fn a_streamed_install_is_not_cut_at_the_output_cap_but_a_plain_call_is() {
    let r = connected().await;
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    // More than the 1 MiB cap, delivered by the fake as one chunk.
    let big: &'static str = Box::leak("x".repeat(2 * 1024 * 1024).into_boxed_str());
    r.conn.reply_with("tauminus", Reply::Out(big, 0));
    let (_, request) = sample_requests(PackageManager::Apk, "/sbin/apk", false)
        .into_iter()
        .next()
        .unwrap();
    let seen = StdLock::new(0usize);
    let sink = |bytes: &[u8]| *seen.lock().unwrap() += bytes.len();
    let streamed = lease
        .run_streaming(&r.web, request.clone(), &sink)
        .await
        .unwrap();
    assert_eq!((streamed.code, streamed.truncated), (Some(0), false));
    assert_eq!(*seen.lock().unwrap(), big.len());
    let plain = lease.run(&r.web, request).await.unwrap();
    assert!(plain.truncated);
    assert!(plain.stdout.len() <= crate::ports::EXEC_OUTPUT);
}

#[tokio::test]
async fn a_streamed_call_has_its_deadline_and_a_lost_link_is_reported() {
    let r = connected().await;
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    let (_, mut request) = sample_requests(PackageManager::Apk, "/sbin/apk", false)
        .into_iter()
        .next()
        .unwrap();
    let sink = |_: &[u8]| {};
    r.conn.reply_with("tauminus", Reply::Lost);
    let lost = lease.run_streaming(&r.web, request.clone(), &sink).await;
    assert!(matches!(lost, Err(ExecError::Unreachable(_))));
    r.conn.replies.lock().unwrap().clear();
    r.conn.reply_with("tauminus", Reply::Hang);
    request.timeout = Duration::from_millis(50);
    let slow = lease.run_streaming(&r.web, request, &sink).await;
    assert_eq!(slow, Err(ExecError::TimedOut));
}

/// Calls `run_stoppable` on the first sample command and asks it to stop after a moment.
async fn stopped_call(r: &Rig, reply: Reply) -> crate::ports::Run {
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    r.conn.reply_with("tauminus", reply);
    let (_, mut request) = sample_requests(PackageManager::Apk, "/sbin/apk", false)
        .into_iter()
        .next()
        .unwrap();
    request.timeout = Duration::from_secs(600);
    let (stop, signal) = watch::channel(false);
    let sink = |_: &[u8]| {};
    let call = lease.run_stoppable(&r.web, request, &sink, signal, false);
    let ask = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        stop.send_replace(true);
    };
    let (result, ()) = tokio::join!(call, ask);
    result.unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_stop_on_an_ssh_channel_is_confirmed_only_by_the_exit_the_channel_reports() {
    let r = connected().await;
    let run = stopped_call(&r, Reply::EndsOnTerminate).await;
    assert_eq!(run, crate::ports::Run::Stopped { confirmed: true });
    assert_eq!(r.conn.kills.load(Ordering::SeqCst), 0, "nothing was killed");
}

#[tokio::test(start_paused = true)]
async fn a_channel_that_reports_no_exit_leaves_the_stop_unconfirmed_and_is_killed() {
    let r = connected().await;
    let run = stopped_call(&r, Reply::Hang).await;
    assert_eq!(run, crate::ports::Run::Stopped { confirmed: false });
    assert!(r.conn.kills.load(Ordering::SeqCst) >= 1);
}
