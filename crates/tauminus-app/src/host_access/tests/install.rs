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
                // A writing step runs the guard first, on the same wire; the sudo check does not.
                if sent.contains("tauminus-managed-outside") {
                    assert!(sent.contains(r#"exec "$@""#), "{sent}");
                } else {
                    assert!(sent.contains(r#"exec 2>&1; exec "$@""#), "{sent}");
                }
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
    let call = lease.run_stoppable(
        &r.web,
        request,
        &sink,
        signal,
        false,
        crate::ports::dispatch_always(),
    );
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
async fn a_channel_closed_locally_with_no_remote_exit_leaves_the_stop_unconfirmed() {
    let r = connected().await;
    let run = stopped_call(&r, Reply::ClosesOnTerminate).await;
    assert_eq!(run, crate::ports::Run::Stopped { confirmed: false });
    assert!(
        r.conn.kills.load(Ordering::SeqCst) >= 1,
        "the channel was ended by force"
    );
}

#[tokio::test(start_paused = true)]
async fn a_channel_that_closes_with_no_exit_report_is_never_a_finished_command() {
    let r = connected().await;
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    r.conn.reply_with("tauminus", Reply::ClosesAtOnce);
    let (_, request) = sample_requests(PackageManager::Apk, "/sbin/apk", false)
        .into_iter()
        .next()
        .unwrap();
    let (_keep, signal) = watch::channel(false);
    let sink = |_: &[u8]| {};
    let run = lease
        .run_stoppable(
            &r.web,
            request,
            &sink,
            signal,
            false,
            crate::ports::dispatch_always(),
        )
        .await;
    assert!(matches!(run, Err(ExecError::Unreachable(_))), "{run:?}");
}

#[tokio::test(start_paused = true)]
async fn a_channel_that_reports_no_exit_leaves_the_stop_unconfirmed_and_is_killed() {
    let r = connected().await;
    let run = stopped_call(&r, Reply::Hang).await;
    assert_eq!(run, crate::ports::Run::Stopped { confirmed: false });
    assert!(r.conn.kills.load(Ordering::SeqCst) >= 1);
}

/// A stoppable call on the first sample command whose channel opens after `OPEN_AFTER`, with the
/// given dispatch check and stop signal. Returns the call's result and what the fake saw.
const OPEN_AFTER: Duration = Duration::from_secs(1);

async fn call_held_at_the_open(
    r: &Rig,
    dispatch: crate::ports::Dispatch,
    signal: watch::Receiver<bool>,
) -> crate::ports::Run {
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    r.conn.set_mode(OpenMode::Late(OPEN_AFTER));
    r.conn.reply_with("tauminus", Reply::Out("done\n", 0));
    let (_, mut request) = sample_requests(PackageManager::Apk, "/sbin/apk", false)
        .into_iter()
        .next()
        .unwrap();
    request.timeout = Duration::from_secs(600);
    let sink = |_: &[u8]| {};
    lease
        .run_stoppable(&r.web, request, &sink, signal, false, dispatch)
        .await
        .unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_dispatch_check_that_refuses_after_the_channel_opened_sends_nothing_and_closes_it() {
    let r = connected().await;
    let (_keep, signal) = watch::channel(false);
    // Allowed while the channel is pending, refused once it is open: only a check made at the
    // dispatch boundary sees the change.
    let denied = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&denied);
    let dispatch: crate::ports::Dispatch = Arc::new(move || {
        let refuse = flag.load(Ordering::SeqCst);
        Box::pin(async move { !refuse })
    });
    let change = async {
        tokio::time::sleep(OPEN_AFTER / 2).await;
        denied.store(true, Ordering::SeqCst);
    };
    let (run, ()) = tokio::join!(call_held_at_the_open(&r, dispatch, signal), change);
    assert_eq!(run, crate::ports::Run::NotSent);
    assert!(
        r.conn.commands.lock().unwrap().is_empty(),
        "a command was sent"
    );
    assert_eq!(r.conn.closed_channels.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_stop_that_came_while_the_channel_opened_sends_nothing_and_closes_it() {
    let r = connected().await;
    let (stop, signal) = watch::channel(false);
    let change = async {
        tokio::time::sleep(OPEN_AFTER / 2).await;
        stop.send_replace(true);
    };
    let (run, ()) = tokio::join!(
        call_held_at_the_open(&r, crate::ports::dispatch_always(), signal),
        change
    );
    assert_eq!(run, crate::ports::Run::NotSent);
    assert!(
        r.conn.commands.lock().unwrap().is_empty(),
        "a command was sent"
    );
    assert_eq!(r.conn.closed_channels.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn an_allowed_dispatch_check_sends_the_command_once_the_channel_is_open() {
    let r = connected().await;
    let (_keep, signal) = watch::channel(false);
    let run = call_held_at_the_open(&r, crate::ports::dispatch_always(), signal).await;
    assert!(matches!(run, crate::ports::Run::Finished(_)));
    assert_eq!(r.conn.commands.lock().unwrap().len(), 1);
}

/// A stoppable call whose send queue has no room until the test opens the gate. `during` runs
/// while the send waits; the gate opens after it.
async fn call_with_a_full_send_queue(
    r: &Rig,
    dispatch: crate::ports::Dispatch,
    signal: watch::Receiver<bool>,
    during: impl Future<Output = ()>,
) -> crate::ports::Run {
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    let gate = Arc::new(tokio::sync::Notify::new());
    *r.conn.send_gate.lock().unwrap() = Some(Arc::clone(&gate));
    r.conn.reply_with("tauminus", Reply::Out("done\n", 0));
    let (_, mut request) = sample_requests(PackageManager::Apk, "/sbin/apk", false)
        .into_iter()
        .next()
        .unwrap();
    request.timeout = Duration::from_secs(600);
    let sink = |_: &[u8]| {};
    let call = lease.run_stoppable(&r.web, request, &sink, signal, false, dispatch);
    let change = async {
        during.await;
        // Room comes after the change.
        tokio::time::sleep(Duration::from_millis(50)).await;
        gate.notify_one();
    };
    let (run, ()) = tokio::join!(call, change);
    run.unwrap()
}

#[tokio::test(start_paused = true)]
async fn a_policy_edit_while_the_send_waits_for_queue_room_sends_nothing() {
    let r = connected().await;
    let (_keep, signal) = watch::channel(false);
    // Allowed when the send starts to wait, refused when room comes. Nothing wakes the call at
    // the edit, so only a check made as the queue accepts the command sees it.
    let denied = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&denied);
    let dispatch: crate::ports::Dispatch = Arc::new(move || {
        let refuse = flag.load(Ordering::SeqCst);
        Box::pin(async move { !refuse })
    });
    let edit = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        denied.store(true, Ordering::SeqCst);
    };
    let run = call_with_a_full_send_queue(&r, dispatch, signal, edit).await;
    assert_eq!(run, crate::ports::Run::NotSent);
    assert!(
        r.conn.commands.lock().unwrap().is_empty(),
        "a command was written"
    );
    assert_eq!(r.conn.closed_channels.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_cancel_while_the_send_waits_for_queue_room_sends_nothing() {
    let r = connected().await;
    let (stop, signal) = watch::channel(false);
    let cancel = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.send_replace(true);
    };
    let run =
        call_with_a_full_send_queue(&r, crate::ports::dispatch_always(), signal, cancel).await;
    assert_eq!(run, crate::ports::Run::NotSent);
    assert!(
        r.conn.commands.lock().unwrap().is_empty(),
        "a command was written"
    );
    assert_eq!(r.conn.closed_channels.load(Ordering::SeqCst), 1);
}

#[tokio::test(start_paused = true)]
async fn a_send_that_waits_for_queue_room_with_nothing_changed_is_written() {
    let r = connected().await;
    let (_keep, signal) = watch::channel(false);
    let run = call_with_a_full_send_queue(
        &r,
        crate::ports::dispatch_always(),
        signal,
        std::future::ready(()),
    )
    .await;
    assert!(matches!(run, crate::ports::Run::Finished(_)), "{run:?}");
    assert_eq!(r.conn.commands.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_homebrew_commands_go_out_with_the_environment_that_stops_an_update() {
    let r = connected().await;
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    r.conn.reply_with("tauminus", Reply::Out("done\n", 0));
    let program = "/opt/homebrew/bin/brew";
    let env = "'env' '-u' 'HOMEBREW_FORCE_API_AUTO_UPDATE' 'HOMEBREW_NO_INSTALL_UPGRADE=1' 'HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK=1' 'HOMEBREW_NO_AUTO_UPDATE=1' 'HOMEBREW_NO_INSTALL_CLEANUP=1' 'HOMEBREW_NO_ANALYTICS=1' 'HOMEBREW_NO_ENV_HINTS=1'";
    let sent = |text: &str| {
        let commands = r.conn.commands.lock().unwrap();
        assert!(
            commands.last().unwrap().ends_with(text),
            "{}",
            commands.last().unwrap()
        );
    };
    let requests = sample_requests(PackageManager::Brew, program, false);
    assert_eq!(requests.len(), 2, "the dry run and the install");
    for (shown, request) in requests {
        let output = lease.run(&r.web, request).await.unwrap();
        assert_eq!(output.code, Some(0));
        // The exact wire command: the environment, the program, then the shown words.
        assert!(shown.starts_with(env), "{shown}");
        sent(&format!(" 'tauminus' {shown}"));
    }
}
