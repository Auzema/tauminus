// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The host read of a dependency check, through the lease and the command layer, into a fake SSH
//! connection that records what the channel is sent.

use super::*;
use crate::host_install::facts_request;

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

/// The OS-only background check reads over this lease: it must never open a connection.
#[tokio::test]
async fn a_background_live_lease_never_logs_in_and_needs_a_connection_that_is_open() {
    let r = rig();
    let failure = r.hosts.live_lease(&r.web).await.unwrap_err();
    assert_eq!(failure.reason, crate::preflight::Reason::NotConnected);
    assert_eq!(r.connector.logins.load(Ordering::SeqCst), 0);
    assert!(r.conn.commands.lock().unwrap().is_empty());
    let r = connected().await;
    let logins = r.connector.logins.load(Ordering::SeqCst);
    let lease = r.hosts.live_lease(&r.web).await.unwrap();
    assert_eq!(lease.family, OsFamily::Posix);
    assert_eq!(r.connector.logins.load(Ordering::SeqCst), logins);
}

/// The helper's link on a connection with no family known yet reads it over
/// SFTP. A refused SFTP channel there leaves the helper unchecked while the SSH
/// connection is up, and the next link over the same connection works; once
/// the connection closes, the host has no link.
#[tokio::test]
async fn a_failed_family_read_on_a_live_connection_is_unchecked_and_retries() {
    use crate::guard_broker::{InstallLinks, Unavailable};
    let r = connected().await;
    let id = match &r.web {
        HostRef::Saved(id) => id.clone(),
        HostRef::Local => unreachable!(),
    };
    r.hosts.families.lock().unwrap().clear();
    r.conn.refuse_next_sftp.store(true, Ordering::SeqCst);
    let logins = r.connector.logins.load(Ordering::SeqCst);
    let refused = InstallLinks::link(&r.hosts, &id).await.err();
    assert_eq!(refused, Some(Unavailable::Unchecked));
    let link = InstallLinks::link(&r.hosts, &id).await.ok().unwrap();
    assert_eq!(link.family(), OsFamily::Posix);
    assert!(link.is_open());
    assert_eq!(
        r.connector.logins.load(Ordering::SeqCst),
        logins,
        "no login was made"
    );
    r.hosts.families.lock().unwrap().clear();
    r.conn.refuse_next_sftp.store(true, Ordering::SeqCst);
    r.conn.ended.store(true, Ordering::SeqCst);
    let closed = InstallLinks::link(&r.hosts, &id).await.err();
    assert_eq!(closed, Some(Unavailable::NoLink));
}

#[tokio::test]
async fn the_facts_read_goes_out_as_one_plain_line() {
    let r = connected().await;
    let lease = r.hosts.install_lease(&r.web).await.unwrap();
    r.conn.reply_with("printf %b", Reply::Out("done\n", 0));
    let output = lease.run(&r.web, facts_request()).await.unwrap();
    assert_eq!(output.code, Some(0));
    let commands = r.conn.commands.lock().unwrap();
    let sent = commands.last().unwrap();
    assert!(!sent.chars().any(char::is_control), "{sent:?}");
}
