// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A detached agent, the real hook helper and two loopback jump hosts.

#![cfg(unix)]

// The guard fixture shares the SSH integration tests' loopback servers and cuttable proxy.
#[path = "demo_m5/agent_fill.rs"]
mod agent_fill;
#[path = "../../tauminus-ssh/tests/support/cut.rs"]
mod cut;
#[path = "../../tauminus-ssh/tests/support/mod.rs"]
mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cut::CuttableProxy;
use support::*;
use tauminus_agents::journal::{JournalReader, Watched};
use tauminus_app::ports::{
    AdmissionFence, AgentAdmission, AgentRuntimeError, Answer, BoxFuture, Credentials, JournalItem,
    SshConnection,
};
use tauminus_app::{Connections, Login, LoginSource, SavedLiveKey, SshHosts};
use tauminus_domain::agent_journal::{HELPER_FILE, HELPER_FOLDER, HELPER_VERSION};
use tauminus_domain::agent_launch::LaunchToken;
use tauminus_domain::agent_status::{Activity, AgentState, Evidence, HostTime, TurnResult};
use tauminus_domain::{HostId, HostRef, Route};
use tauminus_ssh::{AgentSource, HostKeyStore, RusshConnector};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, timeout};

struct DemoHost {
    login: Login,
    revision: watch::Sender<u64>,
    order: Arc<Mutex<()>>,
}

impl LoginSource for DemoHost {
    fn login<'a>(&'a self, id: &'a HostId) -> BoxFuture<'a, Result<Login, String>> {
        assert_eq!(id, &self.login.host);
        Box::pin(async { Ok(self.login.clone()) })
    }

    fn live_key<'a>(&'a self, _: &'a HostId) -> BoxFuture<'a, Result<SavedLiveKey, String>> {
        Box::pin(async { Ok(SavedLiveKey::from_login(&self.login)) })
    }
}

impl AgentAdmission for DemoHost {
    fn admit<'a>(
        &'a self,
        host: &'a HostId,
    ) -> BoxFuture<'a, Result<AdmissionFence, AgentRuntimeError>> {
        assert_eq!(host, &self.login.host);
        Box::pin(async {
            Ok(AdmissionFence::new(
                self.revision.subscribe(),
                self.order.clone(),
            ))
        })
    }
}

async fn connect(
    host: &Arc<DemoHost>,
    connector: &RusshConnector,
) -> (SshHosts, Arc<dyn SshConnection>) {
    let pool = Arc::new(Connections::new(Arc::new(connector.clone())));
    let access = SshHosts::new(host.clone(), pool.clone());
    access.set_agent_admission(host.clone());
    let trust = ScriptedPrompter::new(
        (0..3)
            .map(|_| Answer::TrustHostKey { remember: true })
            .collect(),
    );
    access
        .connect(&HostRef::Saved(host.login.host.clone()), trust)
        .await
        .unwrap();
    let connection = pool.live(&host.login).unwrap();
    (access, connection)
}

/// Starts `command` with no terminal, so it outlives the channel and the
/// connection that started it.
async fn start_detached(connection: &dyn SshConnection, command: &str) {
    let mut control = connection
        .open_stdout_control(&format!(
            "cd \"$HOME\" && {{ nohup {command} </dev/null >/dev/null 2>&1 & }}"
        ))
        .await
        .unwrap();
    assert_eq!(collect(&mut control).await.1, Some(0));
}

async fn read_until_caught_up(access: &SshHosts, reader: &mut JournalReader) -> Vec<JournalItem> {
    let (to, mut events) = mpsc::channel(16);
    let read = reader.read(access, &to);
    tokio::pin!(read);
    timeout(Duration::from_secs(15), async {
        let mut items = Vec::new();
        loop {
            tokio::select! {
                end = &mut read => panic!("journal ended before catch-up: {end:?}"),
                item = events.recv() => {
                    let item = item.expect("the reader holds the sender");
                    let caught_up = matches!(item, JournalItem::CaughtUp { .. });
                    items.push(item);
                    if caught_up {
                        return items;
                    }
                }
            }
        }
    })
    .await
    .expect("the journal caught up")
}

async fn wait_for(path: &Path) {
    timeout(Duration::from_secs(15), async {
        while !path.is_file() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the agent acknowledged its fixture input");
}

struct Fixture {
    home: Scratch,
    source: Arc<DemoHost>,
    connector: RusshConnector,
    proxy: CuttableProxy,
    agent: LaunchToken,
    /// Runs the fixture agent with the environment a launch gives its hooks.
    command: String,
    _sshd: [Sshd; 3],
}

async fn private_host() -> Option<Fixture> {
    let sshd = sshd_binary()?;
    let home = Scratch::new("m5");
    let key = home.path("id");
    keygen(&home.0, &["-q", "-t", "ed25519", "-N", "", "-f", "id"]);
    let public = home.path("id.pub");
    let jump1 = Sshd::start(&sshd, &[&public], None, SshdOptions::default());
    let jump2 = Sshd::start(&sshd, &[&public], None, SshdOptions::default());
    let proxy = CuttableProxy::start(jump1.port).await;
    let isolated = home.0.display();
    let destination = Sshd::start(
        &sshd,
        &[&public],
        None,
        SshdOptions {
            extra: vec![
                format!("Subsystem sftp internal-sftp -d {isolated}"),
                format!("SetEnv HOME={isolated} PATH=/usr/bin:/bin"),
            ],
            ..SshdOptions::default()
        },
    );
    let mut target = target(
        destination.endpoint(),
        vec![endpoint("127.0.0.1", proxy.port), jump2.endpoint()],
        Route::Direct,
        key_auth(&[key]),
    );
    target.session.forward_agent = true;
    let host_id = HostId::parse("m5-demo").unwrap();
    // The synthetic vault password is a canary. All three SSH servers use key authentication.
    let credentials = Credentials {
        password: Some(String::from("m5-vault-fixture-42").into()),
        ..Credentials::default()
    };
    let source = Arc::new(DemoHost {
        login: Login::new(host_id, target, None, Arc::new(credentials)),
        revision: watch::Sender::new(0),
        order: Arc::default(),
    });
    let connector = RusshConnector::new(
        HostKeyStore::new(vec![], home.path("known_hosts")),
        Some(home.0.clone()),
        AgentSource::None,
    );
    let helper_dir = home.path(HELPER_FOLDER).join(HELPER_VERSION);
    fs::create_dir_all(&helper_dir).unwrap();
    let helper = helper_dir.join(HELPER_FILE);
    fs::copy(env!("CARGO_BIN_EXE_tauminus-guard"), &helper).unwrap();
    fs::set_permissions(&helper, fs::Permissions::from_mode(0o700)).unwrap();
    let executable = home.path("agent");
    fs::write(&executable, include_str!("fixtures/m5-agent.sh")).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let agent = LaunchToken::parse("0123456789abcdef0123456789abcdef").unwrap();
    let command = format!(
        "env TAUMINUS_AGENT={} TAUMINUS_SESSION=fedcba9876543210fedcba9876543210 {} {}",
        agent.as_str(),
        executable.display(),
        helper.display(),
    );
    Some(Fixture {
        home,
        source,
        connector,
        proxy,
        agent,
        command,
        _sshd: [jump1, jump2, destination],
    })
}

#[tokio::test]
async fn m5_agent_keeps_its_key_and_replays_the_events_written_during_a_thirty_second_cut() {
    let Some(fixture) = private_host().await else {
        return;
    };
    let Fixture {
        home,
        source,
        connector,
        proxy,
        agent: token,
        command,
        _sshd,
    } = fixture;
    let host = HostRef::Saved(source.login.host.clone());
    let (access, first) = connect(&source, &connector).await;
    start_detached(first.as_ref(), &command).await;
    wait_for(&home.path("working")).await;
    assert_eq!(fs::read(home.path("environment")).unwrap(), b"clean\n");
    let watched = Watched::default();
    watched.watch(token.clone());
    let mut reader = JournalReader::new(host.clone(), watched, None);
    let mut state = AgentState::launched(HostTime(0));
    let mut observed = Vec::new();
    let mut first_hook = None;
    let mut observe = |items: Vec<JournalItem>| -> Vec<(u64, Activity, Option<TurnResult>)> {
        items
            .into_iter()
            .filter_map(|item| match item {
                JournalItem::Evidence {
                    agent,
                    evidence: evidence @ Evidence::Hook(stamp, _),
                    ..
                } => {
                    assert_eq!(agent, token);
                    first_hook.get_or_insert(evidence);
                    state = state.apply(evidence);
                    Some((stamp.seq, state.activity(), state.result()))
                }
                JournalItem::CaughtUp { .. } => None,
                other => panic!("unexpected journal event {other:?}"),
            })
            .collect()
    };
    let initial = read_until_caught_up(&access, &mut reader).await;
    assert!(matches!(
        initial.first(),
        Some(JournalItem::Restarted { .. })
    ));
    observed.extend(observe(initial.into_iter().skip(1).collect()));
    assert_eq!(observed, [(1, Activity::Working, None)]);
    proxy.set_cut(true);
    let cut = Instant::now();
    assert!(
        timeout(Duration::from_secs(2), first.link().unwrap().ping())
            .await
            .is_err()
    );
    fs::write(home.path("advance"), []).unwrap();
    wait_for(&home.path("completed")).await;
    drop(first);
    drop(access);
    tokio::time::sleep_until(cut + Duration::from_secs(30)).await;
    proxy.set_cut(false);
    let (access, _reconnected) = connect(&source, &connector).await;
    observed.extend(observe(read_until_caught_up(&access, &mut reader).await));
    assert_eq!(
        observed,
        [
            (1, Activity::Working, None),
            (2, Activity::NeedsInput, None),
            (3, Activity::Idle, Some(TurnResult::Completed))
        ]
    );
    assert_eq!(
        observe(read_until_caught_up(&access, &mut reader).await),
        []
    );
    assert_eq!(
        state.apply(first_hook.unwrap()),
        state,
        "a delayed Working hook must preserve the newer Completed result"
    );
    fs::write(home.path("finish"), []).unwrap();
    wait_for(&home.path("exited")).await;
}
