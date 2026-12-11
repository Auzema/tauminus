// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The production locator and journal source of the saved hosts, over the fake
//! connection of `helper_host`: a host with a helper in its place, with none,
//! and with one that is not this app's.

use std::sync::Arc;

use tauminus_domain::HostRef;
use tauminus_domain::agent_journal::{HELPER_PROTOCOL, HELPER_VERSION, Position};

use super::*;
use crate::SshBroker;
use crate::helper_host::{HelperHosts, helper_hosts};
use crate::ports::{AgentEventSource, EntryKind, HelperLocator, TerminalEvent};

fn reference(hosts: &HelperHosts) -> HostRef {
    HostRef::Saved(hosts.id.clone())
}

fn version_runs(hosts: &HelperHosts) -> usize {
    let path = hosts.host.helper_path();
    hosts.host.record(|state| {
        state
            .execs
            .iter()
            .filter(|command| command.contains(&path) && command.contains("'version'"))
            .count()
    })
}

/// A helper in its place that prints this app's version and protocol is
/// verified, and its absolute path is the answer. It is run once, as `version`,
/// and a second ask reads the verdict kept for the connection.
#[tokio::test]
async fn a_helper_in_its_place_with_this_apps_version_is_verified_once() {
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    let path = HelperLocator::path(&*hosts.hosts, &host).await;
    assert_eq!(path, Some(hosts.host.helper_path()));
    assert!(
        path.unwrap()
            .starts_with("/home/dev/.local/share/tauminus/guard/")
    );
    assert_eq!(version_runs(&hosts), 1);
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        Some(hosts.host.helper_path())
    );
    assert_eq!(version_runs(&hosts), 1, "the verdict was kept");
}

/// A look that began before the host's verdict was forgotten (an install ended
/// there while the helper was being run) answers its caller and keeps nothing:
/// the next look asks the host again.
#[tokio::test]
async fn a_look_that_began_before_a_forget_keeps_no_verdict() {
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    let locator = Arc::clone(&hosts.hosts);
    let forgotten = host.clone();
    hosts
        .host
        .on_version(move || HelperLocator::forget(&*locator, &forgotten));
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        Some(hosts.host.helper_path())
    );
    assert_eq!(version_runs(&hosts), 1);
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        Some(hosts.host.helper_path())
    );
    assert_eq!(
        version_runs(&hosts),
        2,
        "a verdict from before the forget was kept"
    );
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        Some(hosts.host.helper_path())
    );
    assert_eq!(
        version_runs(&hosts),
        2,
        "a look after the forget keeps its verdict"
    );
}

/// With no helper nothing is run on the host and the answer is none; a host
/// that is not connected has none either.
#[tokio::test]
async fn a_host_with_no_helper_has_none_and_nothing_of_the_helper_is_run() {
    let hosts = helper_hosts("web").await;
    let host = reference(&hosts);
    assert_eq!(HelperLocator::path(&*hosts.hosts, &host).await, None);
    assert_eq!(version_runs(&hosts), 0);
    // Not a saved host of this adapter: no link, no helper.
    let other = HostRef::Saved(HostId::parse("elsewhere").unwrap());
    assert_eq!(HelperLocator::path(&*hosts.hosts, &other).await, None);
}

/// A helper that is not this app's is no helper: another version, another
/// protocol, extra output, a failed run.
#[tokio::test]
async fn a_helper_of_another_version_or_protocol_is_not_used() {
    for line in [
        format!("tauminus-guard 9.9.9 protocol {HELPER_PROTOCOL}\n"),
        format!(
            "tauminus-guard {HELPER_VERSION} protocol {}\n",
            HELPER_PROTOCOL + 1
        ),
        format!("tauminus-guard {HELPER_VERSION} protocol {HELPER_PROTOCOL}\nmore\n"),
        format!("tauminus-guard {HELPER_VERSION} protocol {HELPER_PROTOCOL}"),
        format!("not-the-helper {HELPER_VERSION} protocol {HELPER_PROTOCOL}\n"),
        String::new(),
    ] {
        let hosts = helper_hosts("web").await;
        hosts.host.install_helper();
        hosts.host.say_version(&line);
        let host = reference(&hosts);
        assert_eq!(
            HelperLocator::path(&*hosts.hosts, &host).await,
            None,
            "{line:?}"
        );
        // It was run to be asked, as `version` and nothing else.
        assert_eq!(version_runs(&hosts), 1, "{line:?}");
    }
    // A helper that exits with a failure.
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.say_version(&format!(
        "tauminus-guard {HELPER_VERSION} protocol {HELPER_PROTOCOL}\n"
    ));
    hosts.host.record(|_| ());
    hosts.host.set_version_status(1);
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &reference(&hosts)).await,
        None
    );
}

/// A file that is not the helper of this account is never run, not even to
/// ask its version: another owner, a group or other write bit, no execute bit,
/// not a regular file, empty.
#[tokio::test]
async fn a_file_that_is_not_a_trusted_helper_is_never_run() {
    type Change = Box<dyn Fn(&mut RemoteMetadata)>;
    let cases: [(&str, Change); 6] = [
        ("another owner", Box::new(|m| m.owner = Some(0))),
        ("group writable", Box::new(|m| m.mode = Some(0o775))),
        ("other writable", Box::new(|m| m.mode = Some(0o757))),
        ("not executable", Box::new(|m| m.mode = Some(0o644))),
        ("a link", Box::new(|m| m.kind = EntryKind::Link)),
        ("empty", Box::new(|m| m.len = Some(0))),
    ];
    for (name, change) in cases {
        let hosts = helper_hosts("web").await;
        hosts.host.install_helper();
        hosts.host.change_file(change);
        assert_eq!(
            HelperLocator::path(&*hosts.hosts, &reference(&hosts)).await,
            None,
            "{name}"
        );
        // Ruled out by what the server reported, never "none".
        assert_eq!(
            HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
            Located::Unusable,
            "{name}"
        );
        assert_eq!(version_runs(&hosts), 0, "{name}: it was run");
    }
}

/// A folder on the way to the helper that another party could change makes the
/// helper no helper, and it is never run: a link, a group or other write bit,
/// another owner, or a folder that is not there.
#[tokio::test]
async fn a_folder_on_the_way_that_others_could_change_leaves_no_helper() {
    type Change = Box<dyn Fn(&mut RemoteMetadata)>;
    let cases: [(&str, Change); 6] = [
        ("a link", Box::new(|m| m.kind = EntryKind::Link)),
        ("group writable", Box::new(|m| m.mode = Some(0o040_775))),
        ("other writable", Box::new(|m| m.mode = Some(0o040_757))),
        ("another owner", Box::new(|m| m.owner = Some(0))),
        ("a file", Box::new(|m| m.kind = EntryKind::File)),
        ("no mode", Box::new(|m| m.mode = None)),
    ];
    let probe = helper_hosts("web").await;
    let folders = probe.host.helper_folders();
    assert_eq!(folders.len(), 6);
    for (n, folder) in folders.iter().enumerate() {
        for (name, change) in &cases {
            let hosts = helper_hosts("web").await;
            hosts.host.install_helper();
            hosts.host.change_path(folder, change);
            assert_eq!(
                HelperLocator::path(&*hosts.hosts, &reference(&hosts)).await,
                None,
                "{name} at {n}: {folder}"
            );
            assert_eq!(version_runs(&hosts), 0, "{name} at {n}: it was run");
            let said = if *name == "no mode" {
                Located::Inconclusive
            } else {
                Located::Unusable
            };
            assert_eq!(
                HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
                said,
                "{name} at {n}"
            );
        }
    }
    // A folder that is missing.
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.remove_path(&hosts.host.helper_folders()[3]);
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &reference(&hosts)).await,
        None
    );
    assert_eq!(version_runs(&hosts), 0);
}

/// A file replaced by one of the same size and mode, only with another
/// modification time, is not the file that was verified: it is not run, and the
/// verdict is forgotten. A file with no modification time is verified by its
/// `version` run each time, since no kept verdict could tell it apart.
#[tokio::test]
async fn a_replaced_file_with_the_same_size_and_mode_is_not_run() {
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    assert!(HelperLocator::path(&*hosts.hosts, &host).await.is_some());
    hosts.host.change_file(|m| m.mtime = m.mtime.map(|t| t + 1));
    let _feed = hosts.host.next_journal();
    let replaced = AgentEventSource::open(&*hosts.hosts, &host, None).await;
    assert!(
        matches!(replaced, Err(EventSourceError::Refused(_))),
        "{:?}",
        replaced.err()
    );
    assert!(
        hosts.host.record(|s| s.journals.is_empty()),
        "it was not run"
    );
    // Looked at again, it is a helper of this version: the new file is verified
    // as a whole, with its own modification time.
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        Some(hosts.host.helper_path())
    );
    assert_eq!(version_runs(&hosts), 2);

    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.change_file(|m| m.mtime = None);
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &reference(&hosts)).await,
        Some(hosts.host.helper_path())
    );
    assert_eq!(version_runs(&hosts), 1);
}

/// The review's case: a server that leaves the modification time out, over an
/// intact helper. The locator runs `version`, says verified, and keeps
/// nothing, so the next look runs it again. The same file saying another
/// version is ruled out only because the run ended so; a run with no exit
/// status is no verdict.
#[tokio::test]
async fn an_intact_helper_with_no_modification_time_is_verified_by_its_run_and_not_kept() {
    use crate::ports::Located;
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.change_file(|m| m.mtime = None);
    let host = reference(&hosts);
    for runs in 1..=2 {
        assert_eq!(
            HelperLocator::locate(&*hosts.hosts, &host).await,
            Located::Verified(hosts.host.helper_path())
        );
        assert_eq!(version_runs(&hosts), runs, "a verdict was kept");
    }
    // The broker runs it, checked right before as any helper is.
    let _feed = hosts.host.next_journal();
    let broker = SshBroker::new(Arc::clone(&hosts.hosts), "device-a");
    assert!(
        crate::guard_broker::BrokerTransport::open(&broker, &hosts.id)
            .await
            .is_ok()
    );

    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.change_file(|m| m.mtime = None);
    hosts.host.say_version("tauminus-guard 9.9.9 protocol 1\n");
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
        Located::Unusable
    );
    assert_eq!(version_runs(&hosts), 1, "ruled out without a run");

    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.change_file(|m| m.mtime = None);
    hosts.host.set_version_unreported(true);
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
        Located::Unknown
    );
}

/// A file or folder whose owner, mode or size the server left out cannot be
/// checked: the locator says inconclusive, runs nothing, and keeps nothing.
/// It is never "none", which only the server's "no such file" is.
#[tokio::test]
async fn an_attribute_left_out_is_inconclusive_and_never_none() {
    use crate::ports::Located;
    type Change = Box<dyn Fn(&mut RemoteMetadata)>;
    // "no type" is the SFTP adapter's shape for permissions left out.
    let file: [(&str, Change); 4] = [
        ("no owner", Box::new(|m| m.owner = None)),
        ("no mode", Box::new(|m| m.mode = None)),
        ("no size", Box::new(|m| m.len = None)),
        (
            "no type",
            Box::new(|m| {
                m.kind = EntryKind::Unknown;
                m.mode = None;
            }),
        ),
    ];
    for (name, change) in file {
        let hosts = helper_hosts("web").await;
        hosts.host.install_helper();
        hosts.host.change_file(change);
        let host = reference(&hosts);
        assert_eq!(
            HelperLocator::locate(&*hosts.hosts, &host).await,
            Located::Inconclusive,
            "{name}"
        );
        assert_eq!(version_runs(&hosts), 0, "{name}: it was run");
        // Not kept: put right, the next look verifies it.
        hosts.host.install_helper();
        assert_eq!(
            HelperLocator::locate(&*hosts.hosts, &host).await,
            Located::Verified(hosts.host.helper_path()),
            "{name}"
        );
    }
    let folder: [(&str, Change); 3] = [
        ("no owner", Box::new(|m| m.owner = None)),
        ("no mode", Box::new(|m| m.mode = None)),
        (
            "no type",
            Box::new(|m| {
                m.kind = EntryKind::Unknown;
                m.mode = None;
            }),
        ),
    ];
    for (name, change) in folder {
        let hosts = helper_hosts("web").await;
        hosts.host.install_helper();
        let folders = hosts.host.helper_folders();
        hosts.host.change_path(&folders[2], change);
        assert_eq!(
            HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
            Located::Inconclusive,
            "{name}"
        );
        assert_eq!(version_runs(&hosts), 0, "{name}: it was run");
    }
}

/// Each way the locator says "none" is the server's "no such file": for the
/// helper's file, and for each folder on the way to it.
#[tokio::test]
async fn none_is_only_a_file_or_folder_the_server_says_is_not_there() {
    use crate::ports::Located;
    let hosts = helper_hosts("web").await;
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
        Located::None
    );
    let probe = helper_hosts("web").await;
    let folders = probe.host.helper_folders();
    for (n, folder) in folders.iter().enumerate() {
        let hosts = helper_hosts("web").await;
        hosts.host.install_helper();
        hosts.host.remove_path(folder);
        assert_eq!(
            HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
            Located::None,
            "{n}: {folder}"
        );
    }
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.remove_path(&hosts.host.helper_path());
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
        Located::None
    );
    assert_eq!(version_runs(&hosts), 0);
}

/// A "none" kept from before another desktop installed the helper does not
/// park the broker as having none: the file found there drops the verdict, the
/// open is a retried failure, and the next open runs the helper.
#[tokio::test]
async fn a_kept_none_contradicted_by_a_file_is_dropped_and_never_parks_the_broker() {
    use crate::guard_broker::{BrokerTransport, OpenError};
    let hosts = helper_hosts("web").await;
    let broker = SshBroker::new(Arc::clone(&hosts.hosts), "device-a");
    assert_eq!(
        broker.open(&hosts.id).await.err(),
        Some(OpenError::NoHelper)
    );
    hosts.host.install_helper();
    assert!(matches!(
        broker.open(&hosts.id).await.err(),
        Some(OpenError::Failed(_))
    ));
    let _feed = hosts.host.next_journal();
    assert!(broker.open(&hosts.id).await.is_ok());
}

/// A helper found is trusted for 30 s and no longer: past it the planning of a
/// hook looks at the folders and the file again, and one that became unfit is no
/// helper any more, though the connection is the same. One that is the same costs
/// no second run of `version`.
#[tokio::test(start_paused = true)]
async fn a_verdict_is_looked_at_again_after_its_time_and_not_trusted_for_the_connection() {
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    assert!(HelperLocator::path(&*hosts.hosts, &host).await.is_some());
    assert_eq!(version_runs(&hosts), 1);

    // Within 30 s a change is not seen: this is the window.
    tokio::time::advance(Duration::from_secs(29)).await;
    hosts.host.change_file(|m| m.mode = Some(0o100_775));
    assert!(HelperLocator::path(&*hosts.hosts, &host).await.is_some());
    // Past it the file is looked at again, and it is no longer fit.
    tokio::time::advance(Duration::from_secs(2)).await;
    assert_eq!(HelperLocator::path(&*hosts.hosts, &host).await, None);
    assert_eq!(version_runs(&hosts), 1, "an unfit file is not run");

    // A helper that is the same after the time is kept without another run.
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    assert!(HelperLocator::path(&*hosts.hosts, &host).await.is_some());
    tokio::time::advance(Duration::from_secs(31)).await;
    assert!(HelperLocator::path(&*hosts.hosts, &host).await.is_some());
    assert_eq!(version_runs(&hosts), 1);
}

/// A home folder that is not a plain path (a space, a quote) leaves no path
/// that can be run without quoting: no helper, and nothing run.
#[tokio::test]
async fn a_home_that_is_not_a_plain_path_has_no_helper() {
    // A space, a quote, and an `=`, which GNU `env` reads as an assignment and
    // so runs the next word from the `PATH` (`env /home/a=b/... version`).
    for home in ["/home/dev name", "/home/it's", "/home/a=b", "/home/$HOME"] {
        let hosts = helper_hosts("web").await;
        hosts.host.set_home(home);
        hosts.host.install_helper();
        assert_eq!(
            HelperLocator::path(&*hosts.hosts, &reference(&hosts)).await,
            None,
            "{home}"
        );
        assert_eq!(version_runs(&hosts), 0, "{home}");
        // Nothing was looked at: no verdict on any file.
        assert_eq!(
            HelperLocator::locate(&*hosts.hosts, &reference(&hosts)).await,
            Located::Inconclusive,
            "{home}"
        );
        let none = AgentEventSource::open(&*hosts.hosts, &reference(&hosts), None).await;
        assert!(matches!(none, Err(EventSourceError::Refused(_))), "{home}");
        assert!(hosts.host.record(|s| s.journals.is_empty()), "{home}");
    }
}

/// Two asks at once for one host make one probe: the second waits and reads
/// the verdict. A "none" holds for a while and is asked again after it, since
/// an install may have happened.
#[tokio::test(start_paused = true)]
async fn one_probe_runs_for_a_host_at_a_time_and_a_none_is_asked_again_later() {
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    let (a, b) = tokio::join!(
        HelperLocator::path(&*hosts.hosts, &host),
        HelperLocator::path(&*hosts.hosts, &host)
    );
    assert_eq!(a, b);
    assert!(a.is_some());
    assert_eq!(version_runs(&hosts), 1, "one probe");

    let hosts = helper_hosts("web").await;
    let host = reference(&hosts);
    assert_eq!(HelperLocator::path(&*hosts.hosts, &host).await, None);
    hosts.host.install_helper();
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        None,
        "the none still holds"
    );
    tokio::time::advance(NO_HELPER_TTL + Duration::from_secs(1)).await;
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        Some(hosts.host.helper_path())
    );
}

/// A host with no helper is probed less and less often: after each "none" in a
/// row the wait doubles, from 1 minute to 10, and does not reach the host in
/// between.
#[tokio::test(start_paused = true)]
async fn a_host_with_no_helper_is_probed_at_growing_intervals_up_to_ten_minutes() {
    let hosts = helper_hosts("web").await;
    let host = reference(&hosts);
    let probes = |hosts: &HelperHosts| hosts.host.record(|s| s.env_reads);
    assert_eq!(HelperLocator::path(&*hosts.hosts, &host).await, None);
    assert_eq!(probes(&hosts), 1);
    let mut expected = 1;
    for wait in [60_u64, 120, 240, 480, 600, 600, 600] {
        tokio::time::advance(Duration::from_secs(wait - 1)).await;
        assert_eq!(HelperLocator::path(&*hosts.hosts, &host).await, None);
        assert_eq!(probes(&hosts), expected, "not yet after {wait} s");
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(HelperLocator::path(&*hosts.hosts, &host).await, None);
        expected += 1;
        assert_eq!(probes(&hosts), expected, "asked again after {wait} s");
    }
    // A helper that was installed meanwhile is found at the next ask, and the
    // wait starts again from a minute after it is gone.
    hosts.host.install_helper();
    tokio::time::advance(Duration::from_secs(601)).await;
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        Some(hosts.host.helper_path())
    );
}

/// The journal is streamed from the verified helper with the stored position,
/// one stream per host, and it stops the helper when it is dropped.
#[tokio::test]
async fn the_journal_is_streamed_from_the_verified_helper_with_the_stored_position() {
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    let path = hosts.host.helper_path();
    let feed = hosts.host.next_journal();
    let mut stream = AgentEventSource::open(&*hosts.hosts, &host, None)
        .await
        .unwrap();
    feed.send(TerminalEvent::Output(
        b"{\"start\":\"continue\"}\n".to_vec(),
    ))
    .await
    .unwrap();
    assert_eq!(
        stream.next().await.unwrap().as_deref(),
        Some(&b"{\"start\":\"continue\"}\n"[..])
    );
    // One stream per host: another open is refused while this one lives.
    let again = AgentEventSource::open(&*hosts.hosts, &host, None).await;
    assert!(
        matches!(again, Err(EventSourceError::Busy)),
        "{:?}",
        again.err()
    );
    // It ends with the link or the helper, and a reader asks again.
    feed.send(TerminalEvent::Lost).await.unwrap();
    assert!(stream.next().await.unwrap().is_none());
    drop(stream);
    assert_eq!(
        hosts.host.record(|s| s.terminated),
        1,
        "the helper was asked to stop"
    );

    // From the position the reader stored.
    let feed = hosts.host.next_journal();
    let mut stream = AgentEventSource::open(
        &*hosts.hosts,
        &host,
        Some(Position {
            generation: 3,
            offset: 99,
        }),
    )
    .await
    .unwrap();
    feed.send(TerminalEvent::Exited { code: Some(2) })
        .await
        .unwrap();
    assert!(matches!(
        stream.next().await,
        Err(EventSourceError::Failed(_))
    ));
    let commands = hosts.host.record(|s| s.journals.clone());
    assert_eq!(commands.len(), 2);
    assert!(commands[0].contains(&path) && commands[0].contains("journal"));
    assert!(!commands[0].contains("--generation"), "{}", commands[0]);
    assert!(
        commands[1].contains("'--generation' '3' '--offset' '99'"),
        "{}",
        commands[1]
    );
    // Only the verified path was ever run.
    for command in hosts
        .host
        .record(|s| s.execs.clone())
        .into_iter()
        .chain(commands)
    {
        if command.contains("'version'") || command.contains("'journal'") {
            assert!(command.contains(&path), "{command}");
        }
    }
}

/// No stream without a verified helper: the answer says why, nothing is opened,
/// and a file that changed since it was verified is not run.
#[tokio::test]
async fn no_journal_is_opened_without_a_verified_helper_or_after_it_changed() {
    let hosts = helper_hosts("web").await;
    let host = reference(&hosts);
    let none = AgentEventSource::open(&*hosts.hosts, &host, None).await;
    assert!(
        matches!(none, Err(EventSourceError::Refused(_))),
        "{:?}",
        none.err()
    );
    assert!(hosts.host.record(|s| s.journals.is_empty()));

    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    assert!(HelperLocator::path(&*hosts.hosts, &host).await.is_some());
    // The file is made group-writable after it was verified.
    hosts.host.change_file(|m| m.mode = Some(0o775));
    let _feed = hosts.host.next_journal();
    let changed = AgentEventSource::open(&*hosts.hosts, &host, None).await;
    assert!(
        matches!(changed, Err(EventSourceError::Refused(_))),
        "{:?}",
        changed.err()
    );
    assert!(
        hosts.host.record(|s| s.journals.is_empty()),
        "it was not run"
    );
    // The verdict was forgotten: the next ask looks again and finds it unfit.
    assert_eq!(HelperLocator::path(&*hosts.hosts, &host).await, None);
}

/// The stream ends when the host is disabled, and an open for a host that is
/// not connected is refused as such.
#[tokio::test]
async fn the_journal_stream_ends_when_the_host_is_disabled() {
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    let _feed = hosts.host.next_journal();
    let mut stream = AgentEventSource::open(&*hosts.hosts, &host, None)
        .await
        .unwrap();
    hosts.hosts.connections.set_disabled(&hosts.id, true);
    assert!(matches!(
        stream.next().await,
        Err(EventSourceError::Failed(_))
    ));
    drop(stream);
    let refused = AgentEventSource::open(&*hosts.hosts, &host, None).await;
    assert!(
        matches!(refused, Err(EventSourceError::NotConnected)),
        "{:?}",
        refused.err()
    );
}

/// The broker's channel: the verified helper's `broker --socket <path>`, one
/// channel, a socket named by digests of the device and the host.
#[tokio::test]
async fn the_broker_runs_the_verified_helper_with_a_socket_named_by_digests() {
    use crate::guard_broker::BrokerTransport;
    use sha2::Digest as _;
    let digest =
        |text: &str| crate::guard_broker::ports::hex(&sha2::Sha256::digest(text.as_bytes())[..8]);
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let path = hosts.host.helper_path();
    let broker = SshBroker::new(Arc::clone(&hosts.hosts), "device-a");
    let feed = hosts.host.next_journal();
    let mut stream = broker.open(&hosts.id).await.unwrap();
    let commands = hosts.host.record(|s| s.journals.clone());
    assert_eq!(commands.len(), 1);
    let socket = format!(
        "/home/dev/.local/state/tauminus/guard/{}-{}.sock",
        digest("device-a"),
        digest("web")
    );
    assert!(commands[0].contains(&path), "{}", commands[0]);
    assert!(
        commands[0].contains(&format!("'broker' '--socket' '{socket}'")),
        "{}",
        commands[0]
    );
    // The channel carries the helper's frames and ends with the link.
    feed.send(TerminalEvent::Output(b"x".to_vec()))
        .await
        .unwrap();
    assert!(matches!(
        stream.stream.events.recv().await,
        Some(TerminalEvent::Output(_))
    ));
    // Another device gets another socket on the same host.
    let other = SshBroker::new(Arc::clone(&hosts.hosts), "device-b");
    let _second = hosts.host.next_journal();
    drop(other.open(&hosts.id).await.unwrap());
    let commands = hosts.host.record(|s| s.journals.clone());
    assert!(commands[1].contains(&digest("device-b")), "{}", commands[1]);
    assert!(!commands[1].contains(&digest("device-a")));
    // Dropping the stream's terminator asks the helper to stop.
    let before = hosts.host.record(|s| s.terminated);
    drop(stream);
    assert!(hosts.host.record(|s| s.terminated) > before);
}

/// No broker without a verified helper, or when it changed since it was
/// verified, or when the host is not connected.
#[tokio::test]
async fn no_broker_channel_opens_without_a_verified_helper() {
    use crate::guard_broker::{BrokerTransport, OpenError};
    let hosts = helper_hosts("web").await;
    let broker = SshBroker::new(Arc::clone(&hosts.hosts), "device-a");
    assert_eq!(
        broker.open(&hosts.id).await.err(),
        Some(OpenError::NoHelper)
    );
    assert!(hosts.host.record(|s| s.journals.is_empty()));
    hosts.host.install_helper();
    // The "none" kept for the host is stale after an install: `forget` ends it.
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &reference(&hosts)).await,
        None
    );
    HelperLocator::forget(&*hosts.hosts, &reference(&hosts));
    assert!(
        HelperLocator::path(&*hosts.hosts, &reference(&hosts))
            .await
            .is_some()
    );
    hosts.host.change_file(|m| m.mode = Some(0o775));
    let _feed = hosts.host.next_journal();
    // Not run, and not a host with no helper: the check is tried again, and then
    // finds a file that cannot be used.
    assert!(matches!(
        broker.open(&hosts.id).await.err(),
        Some(OpenError::Failed(_))
    ));
    assert_eq!(
        broker.open(&hosts.id).await.err(),
        Some(OpenError::Unusable)
    );
    assert!(
        hosts.host.record(|s| s.journals.is_empty()),
        "it was not run"
    );
    hosts.host.drop_link();
    assert_eq!(broker.open(&hosts.id).await.err(), Some(OpenError::NoLink));
}

/// The channel ends when the host is disabled, as the journal does.
#[tokio::test]
async fn the_broker_channel_is_ended_when_the_host_is_disabled() {
    use crate::guard_broker::BrokerTransport;
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let broker = SshBroker::new(Arc::clone(&hosts.hosts), "device-a");
    let _feed = hosts.host.next_journal();
    let _stream = broker.open(&hosts.id).await.unwrap();
    assert_eq!(hosts.host.record(|s| s.terminated), 0);
    hosts.hosts.connections.set_disabled(&hosts.id, true);
    for _ in 0..1000 {
        if hosts.host.record(|s| s.terminated) > 0 {
            return;
        }
        tokio::task::yield_now().await;
    }
    panic!("the channel was not ended");
}

/// What stands behind "no verified helper" decides what the broker does: a
/// host that has no file is parked as having none, a file that cannot be used is
/// said so, and a look that failed is tried again.
#[tokio::test]
async fn a_failed_look_at_the_helper_is_a_retried_failure_and_only_no_file_means_none() {
    use crate::guard_broker::{BrokerTransport, OpenError};
    // No file at all.
    let hosts = helper_hosts("web").await;
    let broker = SshBroker::new(Arc::clone(&hosts.hosts), "device-a");
    assert_eq!(
        broker.open(&hosts.id).await.err(),
        Some(OpenError::NoHelper)
    );
    // A file that is there and says another version.
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.say_version("tauminus-guard 9.9.9 protocol 1\n");
    let broker = SshBroker::new(Arc::clone(&hosts.hosts), "device-a");
    assert_eq!(
        broker.open(&hosts.id).await.err(),
        Some(OpenError::Unusable)
    );
    // The channel to the host drops while it is looked at: not a missing file.
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.record(|_| ());
    hosts.host.set_fail_metadata(true);
    let broker = SshBroker::new(Arc::clone(&hosts.hosts), "device-a");
    assert!(matches!(
        broker.open(&hosts.id).await.err(),
        Some(OpenError::Failed(_))
    ));
}

/// A look that fails partway is not a verdict: the locator says it is unknown,
/// keeps nothing, and the next ask probes again and finds the helper without
/// waiting out the "none" interval or being told to forget.
#[tokio::test]
async fn a_failed_look_is_unknown_and_not_kept_as_none() {
    use crate::ports::Located;
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    let host = reference(&hosts);
    hosts.host.set_fail_metadata(true);
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &host).await,
        Located::Unknown
    );
    assert_eq!(HelperLocator::path(&*hosts.hosts, &host).await, None);
    hosts.host.set_fail_metadata(false);
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &host).await,
        Located::Verified(hosts.host.helper_path())
    );
    assert_eq!(
        HelperLocator::path(&*hosts.hosts, &host).await,
        Some(hosts.host.helper_path())
    );
    // A host that answered with no helper is a verdict, and is kept.
    let hosts = helper_hosts("web").await;
    let host = reference(&hosts);
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &host).await,
        Located::None
    );
    hosts.host.install_helper();
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &host).await,
        Located::None
    );
}

/// A `version` run the server reported no exit status for (a signal, or a
/// channel that closed first) is no verdict on the file: the locator says it
/// is unknown and keeps nothing, so a status never tells the user to remove a
/// helper on its strength. The next look runs it again.
#[tokio::test]
async fn a_version_run_with_no_exit_status_is_unknown_and_not_kept() {
    use crate::ports::Located;
    let hosts = helper_hosts("web").await;
    hosts.host.install_helper();
    hosts.host.say_version(&format!(
        "tauminus-guard {HELPER_VERSION} protocol {HELPER_PROTOCOL}\n"
    ));
    hosts.host.set_version_status(0);
    hosts.host.set_version_unreported(true);
    let host = reference(&hosts);
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &host).await,
        Located::Unknown
    );
    hosts.host.set_version_unreported(false);
    assert_eq!(
        HelperLocator::locate(&*hosts.hosts, &host).await,
        Located::Verified(hosts.host.helper_path())
    );
    assert_eq!(version_runs(&hosts), 2);
}
