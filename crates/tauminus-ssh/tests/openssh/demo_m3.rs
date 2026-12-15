// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The M3 exit gate over the saved host's real SSH transport.
use super::*;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use tauminus_app::host_links::{
    CheckedSnapshot, HostLinks, HostSnapshot, LinkFailure, LinkSource, LinkStatus, TmuxSessionScan,
};
use tauminus_app::ports::{Clock as _, SshConnection, SystemClock};
use tauminus_app::preflight::Preflight;
use tauminus_app::{Connections, SshHosts};
use tauminus_domain::HostRef;
use tauminus_domain::preflight::{CheckStatus, Discovery, can_host_terminal};
use tauminus_store::{preflight::StateInventory, state::SqliteStateStore};
use tokio::sync::watch;
use tokio::time::{Instant, timeout};

struct DemoHost {
    login: Login,
    access: Arc<SshHosts>,
    revisions: watch::Sender<u64>,
}

impl LinkSource for DemoHost {
    fn revisions(&self, _: &HostId) -> watch::Receiver<u64> {
        self.revisions.subscribe()
    }

    fn login<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Login, LinkFailure>> {
        assert_eq!(host, &self.login.host);
        Box::pin(async { Ok(self.login.clone()) })
    }

    fn refresh<'a>(
        &'a self,
        host: &'a HostId,
        connection: &'a Arc<dyn SshConnection>,
    ) -> BoxFuture<'a, Result<CheckedSnapshot, String>> {
        Box::pin(async move {
            let (tmux, tmux_version) = self
                .access
                .scan_tmux_state(host, connection)
                .await
                .map_err(|err| err.to_string())?;
            let (herdr, journal) = self
                .access
                .scan_snapshot_sources(host, connection)
                .await
                .map_err(|err| err.to_string())?;
            Ok(CheckedSnapshot::new(
                Ok(HostSnapshot {
                    tmux,
                    tmux_version,
                    herdr,
                    journal,
                }),
                [],
            ))
        })
    }
}

async fn check_preflight(access: &Arc<SshHosts>, host: &HostRef, scratch: &Scratch, tmux: &Path) {
    let db = SqliteStateStore::open(&scratch.path("state")).unwrap();
    let checker = Preflight::new(
        access.clone(),
        Arc::new(StateInventory::new(Arc::new(db.store))),
        access.clone(),
    );
    let lease = access.preflight_lease(host).await.unwrap();
    let facts = checker
        .run_with(host, lease.family, 1, Some(lease.binding.clone()), &lease)
        .await
        .unwrap();
    assert_eq!(checker.inventory_get(host).await.unwrap(), facts);
    let shells = facts.probe("shells").unwrap();
    assert_eq!(shells.status, CheckStatus::Found, "{shells:?}");
    assert_ne!(shells.data, Vec::<Discovery>::new());
    for found in &shells.data {
        let file = std::fs::metadata(&found.path).unwrap();
        assert!(
            file.is_file() && file.permissions().mode() & 0o111 != 0,
            "{found:?}"
        );
    }
    // The fixture's sshd runs on this machine. Check its independently installed
    // shells, including distinct /bin and /usr/bin paths when the system lists both.
    let listed = std::fs::read_to_string("/etc/shells").unwrap();
    for path in listed
        .lines()
        .map(str::trim)
        .filter(|p| p.starts_with('/') && can_host_terminal(p))
    {
        if std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        {
            assert!(
                shells.data.iter().any(|shell| shell.path == path),
                "{path} missing from {shells:?}"
            );
        }
    }
    let runtimes = facts.probe("runtimes").unwrap();
    assert_eq!(runtimes.status, CheckStatus::Found, "{runtimes:?}");
    let discovered = runtimes.data.iter().find(|r| r.name == "tmux").unwrap();
    let version = tokio::process::Command::new(tmux)
        .arg("-V")
        .output()
        .await
        .unwrap();
    assert!(version.status.success());
    let output = std::str::from_utf8(&version.stdout).unwrap().trim();
    assert_eq!(
        discovered.version.as_deref(),
        Some(output.strip_prefix("tmux ").unwrap())
    );
}

async fn status(
    watch: &mut watch::Receiver<LinkStatus>,
    predicate: impl Fn(&LinkStatus) -> bool,
) -> LinkStatus {
    timeout(Duration::from_secs(30), async {
        watch.wait_for(predicate).await.unwrap().clone()
    })
    .await
    .unwrap_or_else(|_| {
        panic!(
            "timed out waiting for host status, last was {:?}",
            *watch.borrow()
        )
    })
}

/// The network goes away for 30 seconds. The real supervisor retires the
/// transport, retries automatically and fetches the host's changed state.
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one outage, reconnect and state refresh story against real sshd"
)]
async fn a_thirty_second_outage_is_survived_by_reconnecting_to_tmux() {
    let Some(sshd_bin) = sshd_binary() else {
        return;
    };
    let Some(tmux) = which("tmux") else {
        assert!(
            std::env::var_os("CI").is_none() || !cfg!(target_os = "linux"),
            "CI needs tmux"
        );
        return;
    };
    let client = Client::new("");
    let key = client.user_key("id", "");
    let home = &client.scratch.0;
    let path = tmux.parent().unwrap().display();
    let isolated = PrivateTmux {
        program: tmux.clone(),
        sockets: home.clone(),
        marker: home.join("unused-marker"),
    };
    let sshd = Sshd::start(
        &sshd_bin,
        &[&client.scratch.path("id.pub")],
        None,
        SshdOptions {
            extra: vec![
                "Subsystem sftp internal-sftp".into(),
                format!(
                    "SetEnv PATH={path}:/usr/bin:/bin HOME={0} TMUX_TMPDIR={0} XDG_RUNTIME_DIR={0} XDG_STATE_HOME={0} XDG_CONFIG_HOME={0}",
                    home.display(),
                ),
            ],
            ..SshdOptions::default()
        },
    );
    let proxy = CuttableProxy::start(sshd.port).await;
    let mut target = target(
        endpoint("127.0.0.1", proxy.port),
        vec![],
        Route::Direct,
        key_auth(&[key]),
    );
    target.tuning.connect_timeout = Duration::from_secs(5);
    // Reattach to the private fixture session so its original screen survives.
    target.session.command = Some("exec tmux -f /dev/null -u attach-session -t =work".to_owned());
    let host = HostId::parse("dev-box").unwrap();
    let login = Login::new(host.clone(), target, None, Arc::default());
    let connections = Arc::new(Connections::new(Arc::new(client.connector.clone())));
    let access = Arc::new(SshHosts::new(
        Arc::new(DemoLogin(login.clone())),
        connections.clone(),
    ));
    let links = HostLinks::new(
        connections.clone(),
        Arc::new(DemoHost {
            login: login.clone(),
            access: access.clone(),
            revisions: watch::channel(0).0,
        }),
    );
    let mut statuses = links.status(&host);
    assert!(
        links
            .reconnect(&host, prompter(&ScriptedPrompter::trust()))
            .await
    );
    let connected = |s: &LinkStatus| matches!(s, LinkStatus::Connected(_));
    let initial = status(&mut statuses, connected).await;
    assert!(
        matches!(&initial, LinkStatus::Connected(s) if s.tmux == TmuxSessionScan::NotRunning),
        "{initial:?}"
    );
    check_preflight(
        &access,
        &HostRef::Saved(host.clone()),
        &client.scratch,
        &tmux,
    )
    .await;

    // The prompt proves that the shell has started and the first screen reached
    // the SSH client. Attaching to the same target can never create a new shell.
    let started = tokio::process::Command::from(isolated.command())
        .env("HOME", home)
        .env("SHELL", "/bin/sh")
        .env_remove("ENV")
        .args([
            "new-session",
            "-d",
            "-s",
            "work",
            "-e",
            "PS1=demo-ready",
            "/bin/sh",
            "-i",
        ])
        .output()
        .await
        .unwrap();
    assert!(started.status.success(), "{started:?}");
    let connection = connections.live(&login).unwrap();
    let mut first = connection
        .open_shell(SIZE(), &login.target.session)
        .await
        .unwrap();
    output_until(&mut first, "demo-ready").await;
    first
        .input
        .send(TerminalInput::Text("echo MARK-$((40+2))\r".into()))
        .await
        .unwrap();
    output_until(&mut first, "MARK-42").await;
    let link = connection.link().unwrap();
    assert_eq!(timeout(Duration::from_secs(5), link.ping()).await, Ok(true));

    proxy.set_cut(true);
    let cut = Instant::now();
    let cut_ms = SystemClock.unix_ms();
    assert!(timeout(Duration::from_secs(5), link.ping()).await.is_err());
    let mut previous = cut_ms;
    for attempt in 1..=2 {
        let retry = status(
            &mut statuses,
            |s| matches!(s, LinkStatus::Reconnecting { attempt: n, .. } if *n == attempt),
        )
        .await;
        let LinkStatus::Reconnecting { retry_at_ms, .. } = retry else {
            unreachable!()
        };
        assert!(
            retry_at_ms > previous,
            "next retry at {retry_at_ms}, prior deadline {previous}"
        );
        previous = retry_at_ms;
    }
    timeout(Duration::from_secs(5), async {
        loop {
            match first.events.recv().await {
                Some(TerminalEvent::Lost) => break,
                Some(TerminalEvent::Output(_) | TerminalEvent::Drawn) => {}
                other => panic!("expected transport loss, got {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    // A change made directly on the fixture while the client cannot reach it
    // distinguishes a new remote snapshot from the initial cached one.
    isolated
        .run(&[
            "new-session",
            "-d",
            "-s",
            "during-outage",
            "/bin/sleep",
            "120",
        ])
        .await;
    tokio::time::sleep_until(cut + Duration::from_secs(30)).await;
    proxy.set_cut(false);

    let recovered = status(&mut statuses, connected).await;
    assert!(
        matches!(&recovered, LinkStatus::Connected(s) if matches!(&s.tmux, TmuxSessionScan::Sessions(ids) if ids.len() == 2)),
        "{recovered:?}"
    );
    let replacement = connections.live(&login).unwrap();
    assert!(!Arc::ptr_eq(&connection, &replacement));
    let mut second = replacement
        .open_shell(SIZE(), &login.target.session)
        .await
        .unwrap();
    output_until(&mut second, "MARK-42").await;
    second
        .input
        .send(TerminalInput::Text("echo BACK-$((40+3))\r".into()))
        .await
        .unwrap();
    output_until(&mut second, "BACK-43").await;
    second
        .input
        .send(TerminalInput::Text("exit\r".into()))
        .await
        .unwrap();
    assert_eq!(collect(&mut second).await.1, Some(0));
    links.remove(&host);
}
