// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The desktop broker talks directly to the helper over pipes in place of SSH.
//! The hook's exit status and the encrypted store are both observable here.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use sha2::{Digest, Sha256};
use tauminus_app::guard_broker::audit::{
    AuditError, GuardAudit, GuardBatch, GuardEvent, GuardEventPhase,
};
use tauminus_app::guard_broker::{
    Availability, BrokerTransport, Expected, ExpectedHelper, GuardBroker, GuardDeps, LiveInfo,
    OpenError, Opened, PolicyError, PolicySource, Snapshot, Unavailable,
};
use tauminus_app::ports::{
    BoxFuture, Secret, TerminalEvent, TerminalInput, TerminalStream, Terminator,
};
use tauminus_app::vault::{DEFAULT_IDLE, Vault};
use tauminus_domain::HostId;
use tauminus_domain::agent_journal::{HELPER_PROTOCOL, HELPER_VERSION};
use tauminus_store::vault::{Kdf, VaultFile};
use tauminus_store::{FileGuardEventStore, FileVaultBackend, OsKeychain, SealedGuardAudit};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::Command;
use tokio::sync::{Notify, mpsc};
use tokio::time::{sleep, timeout};

#[path = "guard/codex_fixture.rs"]
mod codex_fixture;

const HELPER: &str = env!("CARGO_BIN_EXE_tauminus-guard");
const SESSION: &str = "10000000000000000000000000000001";
const AGENT: &str = "20000000000000000000000000000002";
const DELAYED: &str = "printf sealedfixturelate";
const FAIL_AUTHORIZATION: &str = "printf sealedfixtureauthorization";
const FAIL_CONFIRMATION: &str = "printf sealedfixtureconfirmation";
const DENY_CONFIRMATION: &str = "printf sealedfixturedenial";

struct PausedWriter {
    writer: SealedGuardAudit,
    entered: Notify,
    resume: Notify,
    confirmation_id: std::sync::Mutex<Option<String>>,
    confirmation_failed: Notify,
}

impl GuardAudit for PausedWriter {
    fn append(&self, batch: GuardBatch) -> BoxFuture<'_, Result<(), AuditError>> {
        Box::pin(async move {
            if let GuardBatch::Call(event) = &batch {
                if event.phase == GuardEventPhase::Authorization
                    && event.command.as_deref() == Some(FAIL_AUTHORIZATION)
                {
                    return Err(AuditError::Failed);
                }
                if event.phase == GuardEventPhase::Proposal
                    && matches!(
                        event.command.as_deref(),
                        Some(FAIL_CONFIRMATION | DENY_CONFIRMATION)
                    )
                {
                    self.confirmation_id
                        .lock()
                        .unwrap()
                        .clone_from(&event.call_id);
                }
                if event.phase == GuardEventPhase::Final
                    && event.call_id.is_some()
                    && *self.confirmation_id.lock().unwrap() == event.call_id
                {
                    self.confirmation_failed.notify_one();
                    return Err(AuditError::Failed);
                }
            }
            if matches!(&batch, GuardBatch::Call(event) if event.phase == GuardEventPhase::Proposal && event.command.as_deref() == Some(DELAYED))
            {
                self.entered.notify_one();
                self.resume.notified().await;
            }
            self.writer.append(batch).await
        })
    }
}

struct LocalHelper(PathBuf);

impl Drop for LocalHelper {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl ExpectedHelper for LocalHelper {
    fn expected<'a>(&'a self, _: &'a HostId) -> BoxFuture<'a, Result<Expected, Unavailable>> {
        Box::pin(async {
            Ok(Expected {
                version: HELPER_VERSION.into(),
                protocol: HELPER_PROTOCOL,
                sha256: tauminus_app::guard_broker::ports::hex(&Sha256::digest(
                    fs::read(HELPER).unwrap(),
                )),
                os: std::env::consts::OS.into(),
                arch: std::env::consts::ARCH.into(),
                socket: String::new(),
            })
        })
    }
}

impl PolicySource for LocalHelper {
    fn snapshot<'a>(&'a self, _: &'a HostId) -> BoxFuture<'a, Result<Snapshot, PolicyError>> {
        Box::pin(async {
            Ok(Snapshot {
                revision: 1,
                active: true,
                allow: vec![],
                // Mark these harmless commands for the user's explicit decision.
                deny: vec![FAIL_CONFIRMATION.into(), DENY_CONFIRMATION.into()],
                confirm_name: None,
            })
        })
    }
}

struct End(Arc<Notify>);
impl Terminator for End {
    fn terminate(&self) {
        self.0.notify_one();
    }
}

impl BrokerTransport for LocalHelper {
    fn open<'a>(&'a self, _: &'a HostId) -> BoxFuture<'a, Result<Opened, OpenError>> {
        Box::pin(async {
            let socket = self
                .0
                .join("run/tauminus/guard/1234567890abcdef-1234567890abcdef.sock");
            let child = Command::new(HELPER)
                .args(["broker", "--socket"])
                .arg(&socket)
                .env_clear()
                .env("HOME", &self.0)
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            Ok(broker_pipe(child, &socket))
        })
    }
}

fn broker_pipe(mut child: tokio::process::Child, socket: &Path) -> Opened {
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let (input, mut writes) = mpsc::channel(64);
    let (events, reads) = mpsc::channel(64);
    let end = Arc::new(Notify::new());
    let stop = Arc::clone(&end);
    tokio::spawn(async move {
        let mut buf = [0; 8192];
        loop {
            tokio::select! {
                () = stop.notified() => break,
                write = writes.recv() => {
                    let Some(TerminalInput::Data(bytes)) = write else { break };
                    if stdin.write_all(&bytes).await.is_err() { break }
                }
                read = stdout.read(&mut buf) => match read {
                    Ok(0) | Err(_) => break,
                    Ok(n) => if events.send(TerminalEvent::Output(buf[..n].to_vec())).await.is_err() { break },
                }
            }
        }
        drop(stdin);
        let _ = child.wait().await;
    });
    Opened {
        socket: socket.to_str().unwrap().into(),
        stream: TerminalStream {
            input,
            events: reads,
            terminator: Box::new(End(end)),
        },
    }
}

fn fixture_broker(remote: &Arc<LocalHelper>, audit: Arc<dyn GuardAudit>) -> Arc<GuardBroker> {
    GuardBroker::new(
        GuardDeps {
            audit,
            transport: Arc::clone(remote) as _,
            helper: Arc::clone(remote) as _,
            policy: Arc::clone(remote) as _,
            jitter: Arc::new(|| 0.5),
            stable: Duration::from_secs(10),
        },
        0,
    )
}

#[derive(Default)]
struct Recorded(std::sync::Mutex<Vec<GuardEvent>>);

impl GuardAudit for Recorded {
    fn append(&self, batch: GuardBatch) -> BoxFuture<'_, Result<(), AuditError>> {
        Box::pin(async move {
            if let GuardBatch::Call(event) = batch {
                self.0.lock().unwrap().push(event);
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn desktop_broker_records_the_codex_corpus_denials() {
    use tauminus_app::guard_broker::{ApprovalEvent, wire::Choice};

    let root = Path::new("/tmp").join(format!("tgc-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let remote = Arc::new(LocalHelper(root.clone()));
    let (exe, codex_home) = codex_fixture::prepare(&root, &root);
    let corpus = codex_fixture::corpus(&root);
    let audit = Arc::new(Recorded::default());
    let broker = fixture_broker(&remote, Arc::clone(&audit) as _);
    let host = HostId::parse("codex-fixture").unwrap();
    let live = registered(&broker, &host, 1).await;
    let mut approvals = broker.subscribe();
    let mut fixture = Command::new(HELPER);
    fixture
        .args([
            "codex",
            "--socket",
            &live.socket,
            "--spool",
            &live.spool,
            "--codex",
        ])
        .arg(exe)
        .current_dir(&root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", &root)
        .env("CODEX_HOME", codex_home)
        .env("TAUMINUS_AGENT", AGENT)
        .env("TAUMINUS_SESSION", SESSION)
        .env("FIXTURE_ROOT", &root)
        .env("FIXTURE_SCENARIO", "corpus")
        .kill_on_drop(true);
    let outcome = fixture.output();
    let output = timeout(Duration::from_secs(40), async {
        tokio::pin!(outcome);
        loop {
            tokio::select! {
                output = &mut outcome => break output.unwrap(),
                approval = approvals.next() => {
                    if let Some(ApprovalEvent::Request { approval, .. }) = approval {
                        broker.reply(&host, approval.id, approval.revision, Choice::Deny, None)
                            .await.unwrap();
                    }
                }
            }
        }
    })
    .await
    .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stderr),
        fs::read_to_string(root.join("fixture-errors")).unwrap_or_default()
    );
    timeout(Duration::from_secs(10), async {
        while audit
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|event| event.phase == GuardEventPhase::Final)
            .count()
            < corpus.len()
        {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let events = audit.0.lock().unwrap();
    let proposals: Vec<_> = events
        .iter()
        .filter(|event| event.phase == GuardEventPhase::Proposal)
        .collect();
    let finals: std::collections::HashMap<_, _> = events
        .iter()
        .filter(|event| event.phase == GuardEventPhase::Final)
        .map(|event| (event.call_id.as_ref().unwrap(), event))
        .collect();
    assert_eq!(proposals.len(), corpus.len());
    assert_eq!(finals.len(), corpus.len());
    for ((rule, command), proposal) in corpus.iter().zip(proposals) {
        assert_eq!(proposal.command.as_ref(), Some(command));
        assert!(proposal.command_class.iter().any(|finding| finding == rule));
        assert_eq!(
            finals[proposal.call_id.as_ref().unwrap()].decision,
            "denied"
        );
    }
    broker.stop(&host, None);
}

async fn registered(broker: &Arc<GuardBroker>, host: &HostId, incarnation: u64) -> LiveInfo {
    broker.start(host, incarnation);
    let live = timeout(Duration::from_secs(15), async {
        loop {
            if let Availability::Live(info) = broker.availability(host) {
                return info;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("both brokers completed the handshake");
    broker
        .register(host, AGENT, Some(SESSION), "fixture")
        .await
        .unwrap();
    live
}

async fn hook(live: &LiveInfo, command: &str) -> std::process::Output {
    hook_for(live, command, AGENT, Some(SESSION)).await
}

async fn hook_for(
    live: &LiveInfo,
    command: &str,
    agent: &str,
    token: Option<&str>,
) -> std::process::Output {
    let mut check = Command::new(HELPER);
    check
        .args(["check", "--socket", &live.socket, "--spool", &live.spool])
        .env_clear()
        .env("TAUMINUS_AGENT", agent);
    if let Some(token) = token {
        check.env("TAUMINUS_SESSION", token);
    }
    let mut child = check
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let input =
        serde_json::json!({"cwd": "/work", "tool_name": "Bash", "tool_input":{"command": command}});
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.to_string().as_bytes())
        .await
        .unwrap();
    timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn a_real_hook_waits_for_the_locked_vault_writer_and_denies_when_the_write_fails() {
    let root = Path::new("/tmp").join(format!("tg-sealed-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let remote = Arc::new(LocalHelper(root.clone()));
    let vault = Vault::new(
        Arc::new(
            FileVaultBackend::new(
                VaultFile::new(root.join("vault.json")),
                Arc::new(OsKeychain::new()),
            )
            .with_kdf(Kdf {
                memory_kib: 19 * 1024,
                iterations: 2,
                parallelism: 1,
            }),
        ),
        DEFAULT_IDLE,
    );
    let password = || Secret::new("local fixture password".to_owned());
    vault.create(password()).await.unwrap();
    vault.recording_public_key().await.unwrap();
    vault.lock().await;

    let dir = root.join("audit");
    // A regular file where the writer needs its directory makes the first
    // actual filesystem write fail after both brokers accepted the request.
    fs::write(&dir, b"fixture").unwrap();
    let store = Arc::new(FileGuardEventStore::new(dir.clone()));
    let audit = Arc::new(PausedWriter {
        writer: SealedGuardAudit::new(Arc::clone(&vault), Arc::clone(&store)),
        entered: Notify::new(),
        resume: Notify::new(),
        confirmation_id: Default::default(),
        confirmation_failed: Notify::new(),
    });
    let broker = fixture_broker(&remote, audit.clone());
    let host = HostId::parse("fixture").unwrap();
    let live = registered(&broker, &host, 1).await;
    let denied = hook(&live, "printf first").await;
    assert_eq!(denied.status.code(), Some(2));
    assert!(denied.stdout.is_empty());
    assert!(
        String::from_utf8(denied.stderr)
            .unwrap()
            .contains("recording-failed")
    );

    broker.stop(&host, None);
    fs::remove_file(&dir).unwrap();
    let live = registered(&broker, &host, 2).await;
    let delayed_live = live.clone();
    let delayed = tokio::spawn(async move { hook(&delayed_live, DELAYED).await });
    timeout(Duration::from_secs(5), audit.entered.notified())
        .await
        .unwrap();
    let denied = delayed.await.unwrap();
    assert_eq!(denied.status.code(), Some(2));
    assert!(
        String::from_utf8(denied.stderr)
            .unwrap()
            .contains("recording-failed")
    );
    audit.resume.notify_one();
    let denied = hook(&live, FAIL_AUTHORIZATION).await;
    assert_eq!(denied.status.code(), Some(2));
    assert!(
        String::from_utf8(denied.stderr)
            .unwrap()
            .contains("recording-failed")
    );
    for command in ["printf sealedfixtureone", "printf sealedfixturetwo"] {
        let accepted = hook(&live, command).await;
        assert!(accepted.status.success(), "{:?}", accepted.stderr);
    }
    use tauminus_app::guard_broker::{ApprovalEvent, wire::Choice};
    let mut live = live;
    for (incarnation, command, choice) in [
        (3, DENY_CONFIRMATION, Choice::Deny),
        (4, FAIL_CONFIRMATION, Choice::Allow),
    ] {
        let mut approvals = broker.subscribe();
        let answer = async {
            let Some(ApprovalEvent::Request { approval, .. }) = approvals.next().await else {
                panic!("missing approval");
            };
            assert_eq!(approval.command, command);
            broker
                .reply(&host, approval.id, approval.revision, choice, None)
                .await
        };
        let (delivered, answer) = timeout(Duration::from_secs(20), async {
            tokio::join!(hook(&live, command), answer)
        })
        .await
        .unwrap();
        assert!(
            answer.is_err(),
            "failed live final must leave the reply unconfirmed"
        );
        match choice {
            Choice::Allow => assert!(delivered.status.success(), "{:?}", delivered.stderr),
            Choice::Deny => {
                assert_eq!(delivered.status.code(), Some(2));
                assert!(
                    String::from_utf8(delivered.stderr)
                        .unwrap()
                        .contains("denied-by-user")
                );
            }
        }
        timeout(
            Duration::from_secs(10),
            audit.confirmation_failed.notified(),
        )
        .await
        .unwrap();
        broker.stop(&host, None);
        live = registered(&broker, &host, incarnation).await;
    }
    let locked = fs::read_dir(&dir).unwrap();
    for file in locked {
        let bytes = fs::read(file.unwrap().path()).unwrap();
        assert!(
            !bytes
                .windows(b"sealedfixture".len())
                .any(|s| s == b"sealedfixture")
        );
    }
    vault.unlock(password()).await.unwrap();
    let keys = vault.recording_keys().await.unwrap();
    // The socket write precedes the final outcome frame. Wait until the writer
    // commits that frame before inspecting the session's durable history.
    let rows = timeout(Duration::from_secs(10), async {
        loop {
            let rows = store.read_session(&keys.secret, SESSION).unwrap();
            if rows.iter().any(|e| {
                e.phase == GuardEventPhase::Final
                    && e.command.as_deref() == Some(FAIL_CONFIRMATION)
                    && e.decision == "allowed"
            }) {
                break rows;
            }
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    broker.stop(&host, None);
    let proposal = rows
        .iter()
        .find(|e| e.phase == GuardEventPhase::Proposal && e.command.as_deref() == Some(DELAYED))
        .unwrap();
    assert_eq!(proposal.decision, "proposed-allow");
    assert!(proposal.call_id.is_some());
    let same_call = || rows.iter().filter(|e| e.call_id == proposal.call_id);
    assert!(same_call().any(|e| e.phase == GuardEventPhase::Final
        && e.decision == "denied"
        && e.reason == "recording-failed"));
    assert!(same_call().all(|e| e.decision != "allowed"));
    let authorization_failure = rows
        .iter()
        .find(|e| {
            e.phase == GuardEventPhase::Proposal && e.command.as_deref() == Some(FAIL_AUTHORIZATION)
        })
        .unwrap();
    assert!(
        rows.iter()
            .any(|e| e.call_id == authorization_failure.call_id
                && e.phase == GuardEventPhase::Final
                && e.decision == "denied")
    );
    assert!(rows.iter().all(|e| e.call_id != authorization_failure.call_id || e.decision != "authorized-allow"));
    let authorize = rows
        .iter()
        .position(|e| {
            e.phase == GuardEventPhase::Authorization
                && e.command.as_deref() == Some(FAIL_CONFIRMATION)
        })
        .unwrap();
    let recovered = rows
        .iter()
        .position(|e| {
            e.phase == GuardEventPhase::Final
                && e.command.as_deref() == Some(FAIL_CONFIRMATION)
                && e.decision == "allowed"
        })
        .unwrap();
    assert!(authorize < recovered);
    assert_eq!(rows[authorize].call_id, rows[recovered].call_id);
    assert_eq!(rows[authorize].decided_by, "user");
    assert_eq!(rows[recovered].decided_by, "user");
    assert!(
        rows.iter()
            .any(|event| event.phase == GuardEventPhase::Final
                && event.command.as_deref() == Some(DENY_CONFIRMATION)
                && event.decision == "denied"
                && event.reason == "denied-by-user"
                && event.decided_by == "user")
    );
    assert_eq!(
        rows.iter()
            .filter(|r| r.phase == GuardEventPhase::Final && r.decision == "allowed")
            .filter_map(|r| r.command.as_deref())
            .collect::<Vec<_>>(),
        [
            "printf sealedfixtureone",
            "printf sealedfixturetwo",
            FAIL_CONFIRMATION
        ]
    );
    assert!(
        rows.iter()
            .all(|e| e.host == "fixture" && e.agent.as_deref() == Some(AGENT))
    );
}

#[tokio::test]
async fn an_offline_call_replays_into_its_project_before_reregistration() {
    use tauminus_app::guard_broker::{LaunchGuard, LinkIncarnations};
    use tauminus_app::ports::AgentStarted;
    use tauminus_domain::agent_launch::LaunchToken;
    use tauminus_domain::{HostRef, ProjectId, RuntimeId, RuntimeInstance, SessionKey};

    struct Link;
    impl LinkIncarnations for Link {
        fn incarnation(&self, _: &HostId) -> Option<u64> {
            Some(1)
        }
    }

    let root = Path::new("/tmp").join(format!("tg-offline-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let remote = Arc::new(LocalHelper(root.clone()));
    let open_vault = || {
        Vault::new(
            Arc::new(
                FileVaultBackend::new(
                    VaultFile::new(root.join("vault.json")),
                    Arc::new(OsKeychain::new()),
                )
                .with_kdf(Kdf {
                    memory_kib: 19 * 1024,
                    iterations: 2,
                    parallelism: 1,
                }),
            ),
            DEFAULT_IDLE,
        )
    };
    let password = || Secret::new("offline fixture".to_owned());
    let vault = open_vault();
    vault.create(password()).await.unwrap();
    vault.recording_public_key().await.unwrap();
    vault.lock().await;
    let host = HostId::parse("fixture").unwrap();
    let project = ProjectId::parse("project-one").unwrap();
    let store_dir = root.join("audit");
    let start = |vault: Arc<Vault>, store: Arc<FileGuardEventStore>| {
        fixture_broker(&remote, Arc::new(SealedGuardAudit::new(vault, store)))
    };
    let live = {
        let broker = start(vault, Arc::new(FileGuardEventStore::new(store_dir.clone())));
        let launch = LaunchGuard::new(Arc::clone(&broker), Arc::new(Link), |_| true);
        let started = AgentStarted {
            mode: None,
            session: None,
            key: SessionKey::new(
                HostRef::Saved(host.clone()),
                RuntimeInstance::tmux(123, 234),
                RuntimeId::parse("$7").unwrap(),
            ),
            agent: LaunchToken::parse(AGENT).unwrap(),
            conversation: None,
            pane: None,
            witness: 0,
            created_millis: 0,
        };
        launch
            .start_guarded(
                &host,
                Some(&project),
                tauminus_domain::agent_launch::AgentCli::Codex,
                |_| async { Ok(started) },
            )
            .await
            .unwrap();
        let Availability::Live(live) = broker.availability(&host) else {
            panic!("registration lost its broker")
        };
        broker.stop(&host, None);
        live
    };
    timeout(Duration::from_secs(10), async {
        while Path::new(&live.socket).exists() {
            sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let denied = hook_for(&live, "printf offline", AGENT, None).await;
    assert_eq!(denied.status.code(), Some(2));
    assert!(
        String::from_utf8(denied.stderr)
            .unwrap()
            .contains("no-broker")
    );
    let vault = open_vault();
    let store = Arc::new(FileGuardEventStore::new(store_dir));
    let fresh = start(Arc::clone(&vault), Arc::clone(&store));
    fresh.start(&host, 2);
    vault.unlock(password()).await.unwrap();
    let keys = vault.recording_keys().await.unwrap();
    let history = timeout(Duration::from_secs(15), async {
        loop {
            let rows = store
                .read_session(&keys.secret, "fixture/tmux:123:234/$7")
                .unwrap();
            if !rows.is_empty() {
                return rows;
            }
            sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].phase, GuardEventPhase::Final);
    assert_eq!(history[0].reason, "no-broker");
    assert_eq!(history[0].project.as_deref(), Some("project-one"));
    assert!(history[0].command.is_none());
    assert!(history[0].command_sha256.is_some());
    fresh.stop(&host, None);
}

#[path = "sealed_events/demo_m6.rs"]
mod demo_m6;
