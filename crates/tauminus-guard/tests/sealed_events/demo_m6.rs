// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The broker uses one SSH login. Each fake-agent call runs on an independent
//! login, so the host can still call its installed hook when the desktop is gone.

use super::*;
use std::os::unix::fs::DirBuilderExt as _;
use std::process::Output;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use tauminus_app::guard_broker::{
    ApprovalEvent, LaunchGuard, LinkIncarnations, ReplyError, wire::Choice,
};
use tauminus_app::ports::AgentStarted;
use tauminus_domain::agent_launch::LaunchToken;
use tauminus_domain::{HostRef, ProjectId, RuntimeId, RuntimeInstance, SessionKey};

#[path = "../../../tauminus-ssh/tests/support/mod.rs"]
mod sshd;

const ALLOW: &str = "printf approved";
const STALE: &str = "printf stale";
const OFFLINE: &str = "printf offline";
const PROD: &str = "dev-box";
const PROJECT: &str = "demo-project";
const HISTORY: &str = "dev-box/tmux:123:234/$7";

struct Fixture {
    server: sshd::Sshd,
    home: Arc<LocalHelper>,
    online: AtomicBool,
    revision: AtomicU64,
}

impl Fixture {
    async fn install(binary: &Path) -> Self {
        // Short even on macOS, whose system temp folder may exceed sun_path.
        let path = Path::new("/tmp").join(format!("tg-m6-{}", std::process::id()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        let home = Arc::new(LocalHelper(path));
        sshd::keygen(&home.0, &["-q", "-t", "ed25519", "-N", "", "-f", "id"]);
        let server = sshd::Sshd::start(
            binary,
            &[&home.0.join("id.pub")],
            None,
            sshd::SshdOptions::default(),
        );
        fs::write(
            home.0.join("known_hosts"),
            format!("[127.0.0.1]:{} {}", server.port, server.host_public_key()),
        )
        .unwrap();
        let fixture = Self {
            server,
            home,
            online: AtomicBool::new(true),
            revision: AtomicU64::new(1),
        };
        let result = fixture
            .ssh()
            .arg("umask 077 && cat > guard && chmod 700 guard")
            .stdin(fs::File::open(HELPER).unwrap())
            .output()
            .await
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        fixture
    }

    /// The fixture has its own key, host key, working folder and remote HOME.
    fn ssh(&self) -> Command {
        let mut command = Command::new("ssh");
        command
            .args([
                "-F",
                "/dev/null",
                "-o",
                "BatchMode=yes",
                "-o",
                "IdentitiesOnly=yes",
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
            ])
            .arg(format!(
                "UserKnownHostsFile={}",
                self.home.0.join("known_hosts").display()
            ))
            .arg("-i")
            .arg(self.home.0.join("id"))
            .arg("-p")
            .arg(self.server.port.to_string())
            .arg("127.0.0.1")
            .arg(format!("export HOME={0}; cd {0} &&", self.home.0.display()))
            .kill_on_drop(true);
        command
    }

    async fn agent(&self, live: &LiveInfo, command_text: &'static str) -> Output {
        // The hook receives exactly the command the agent will run. The result
        // file belongs to the host and only the successful shell branch writes it.
        let mut child = self
            .ssh()
            .arg(format!(
                "TAUMINUS_AGENT={AGENT} ./guard check --socket '{}' --spool '{}' && {command_text} >> ran",
                live.socket, live.spool
            ))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let request = serde_json::json!({"cwd": self.home.0, "tool_name": "Bash", "tool_input": {"command": command_text}});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(request.to_string().as_bytes())
            .await
            .unwrap();
        child.wait_with_output().await.unwrap()
    }

    fn ran(&self) -> String {
        fs::read_to_string(self.home.0.join("ran")).unwrap()
    }
}

impl BrokerTransport for Fixture {
    fn open<'a>(&'a self, _: &'a HostId) -> BoxFuture<'a, Result<Opened, OpenError>> {
        Box::pin(async {
            if !self.online.load(Ordering::SeqCst) {
                return Err(OpenError::NoLink);
            }
            let socket = self
                .home
                .0
                .join("run/tauminus/guard/1234567890abcdef-1234567890abcdef.sock");
            let child = self
                .ssh()
                .arg(format!("exec ./guard broker --socket {}", socket.display()))
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            Ok(broker_pipe(child, &socket))
        })
    }
}

impl PolicySource for Fixture {
    fn snapshot<'a>(&'a self, _: &'a HostId) -> BoxFuture<'a, Result<Snapshot, PolicyError>> {
        Box::pin(async {
            Ok(Snapshot {
                revision: self.revision.load(Ordering::SeqCst),
                active: true,
                allow: vec![],
                deny: vec![ALLOW.into(), STALE.into()],
                confirm_name: Some(PROD.into()),
            })
        })
    }
}

impl LinkIncarnations for Fixture {
    fn incarnation(&self, _: &HostId) -> Option<u64> {
        Some(1)
    }
}

async fn wait_live(broker: &GuardBroker, host: &HostId) -> LiveInfo {
    loop {
        if let Availability::Live(live) = broker.availability(host) {
            return live;
        }
        sleep(Duration::from_millis(20)).await;
    }
}

fn denied(result: &Output, reason: &str) {
    assert_eq!(result.status.code(), Some(2), "{result:?}");
    assert!(
        String::from_utf8_lossy(&result.stderr).contains(reason),
        "{result:?}"
    );
}

#[tokio::test]
async fn m6_guard_demo_on_sshd() {
    let Some(binary) = sshd::sshd_binary() else {
        return;
    };
    timeout(Duration::from_secs(90), demo(&binary))
        .await
        .expect("the M6 demo completed");
}

async fn demo(binary: &Path) {
    let fixture = Arc::new(Fixture::install(binary).await);
    let root = &fixture.home.0;
    let password = || Secret::new("demo fixture".to_owned());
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
    vault.create(password()).await.unwrap();
    vault.recording_public_key().await.unwrap();
    vault.lock().await;
    let store = Arc::new(FileGuardEventStore::new(root.join("audit")));
    let broker = GuardBroker::new(
        GuardDeps {
            audit: Arc::new(SealedGuardAudit::new(vault.clone(), store.clone())),
            helper: fixture.home.clone(),
            transport: fixture.clone(),
            policy: fixture.clone(),
            jitter: Arc::new(|| 0.5),
            stable: Duration::from_secs(10),
        },
        0,
    );
    let host = HostId::parse(PROD).unwrap();
    broker.start(&host, 1);
    let live = wait_live(&broker, &host).await;
    let launch = LaunchGuard::new(broker.clone(), fixture.clone(), |_| true);
    let started = AgentStarted {
        recovered: false,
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
            Some(&ProjectId::parse(PROJECT).unwrap()),
            tauminus_domain::agent_launch::AgentCli::Codex,
            |_| async { Ok(started) },
        )
        .await
        .unwrap();
    fs::write(root.join("ran"), "").unwrap();

    exercise_holds(&fixture, &broker, &host, &live).await;

    fixture.online.store(false, Ordering::SeqCst);
    fixture.server.kill_sessions();
    while matches!(broker.availability(&host), Availability::Live(_)) {
        sleep(Duration::from_millis(20)).await;
    }
    broker.stop(&host, None);
    denied(&fixture.agent(&live, OFFLINE).await, "policy unavailable");
    assert_eq!(fixture.ran(), "approved");
    let offline_digest =
        tauminus_app::guard_broker::ports::hex(&Sha256::digest(OFFLINE.as_bytes()));
    let offline_receipt = fs::read_to_string(&live.spool)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .find(|record| record["d"] == offline_digest)
        .expect("the offline hook wrote its denial before returning");

    fixture.online.store(true, Ordering::SeqCst);
    broker.start(&host, 2);
    let next = wait_live(&broker, &host).await;
    assert_ne!(next.run, live.run);
    broker
        .register(&host, AGENT, None, "demo-agent")
        .await
        .unwrap();
    // A safe corpus command confirms a new call really reaches the host.
    let result = fixture.agent(&next, "pwd").await;
    assert!(result.status.success(), "{result:?}");
    vault.unlock(password()).await.unwrap();
    let keys = vault.recording_keys().await.unwrap();
    check_history(&store, &keys.secret, &offline_receipt, &offline_digest).await;
    assert_eq!(fixture.ran(), format!("approved{}\n", root.display()));
    broker.stop(&host, None);
}

async fn exercise_holds(fixture: &Fixture, broker: &GuardBroker, host: &HostId, live: &LiveInfo) {
    for line in [ALLOW, STALE] {
        let mut changes = broker.subscribe();
        let respond = async {
            let Some(ApprovalEvent::Request {
                host: saved,
                approval,
            }) = changes.next().await
            else {
                panic!("missing held call")
            };
            assert_eq!(&saved, host);
            assert_eq!(approval.command, line);
            assert!(approval.confirm_required);
            let answer = |name| {
                broker.reply(
                    host,
                    approval.id,
                    approval.revision,
                    Choice::Allow,
                    Some(name),
                )
            };
            if line == ALLOW {
                assert_eq!(answer("dev").await, Err(ReplyError::Confirm));
                assert_eq!(fixture.ran(), "");
                answer(PROD).await.unwrap();
            } else {
                fixture.revision.fetch_add(1, Ordering::SeqCst);
                broker.policy_changed(host);
                let Some(ApprovalEvent::Withdrawn { id, why, .. }) = changes.next().await else {
                    panic!("missing withdrawal")
                };
                assert_eq!(id, approval.id);
                assert_eq!(why, tauminus_app::guard_broker::Why::PolicyChanged);
                assert!(answer(PROD).await.is_err());
            }
        };
        let (result, ()) = tokio::join!(fixture.agent(live, line), respond);
        if line == ALLOW {
            assert!(result.status.success(), "{result:?}");
        } else {
            denied(&result, "policy changed");
        }
        assert_eq!(fixture.ran(), "approved");
    }
}

async fn check_history(
    store: &FileGuardEventStore,
    secret: &[u8; 32],
    offline_receipt: &serde_json::Value,
    offline_digest: &str,
) {
    let offline_id = offline_receipt["q"].as_str().expect("offline call id");
    let rows = loop {
        let rows = store.read_session(secret, HISTORY).unwrap();
        if rows
            .iter()
            .any(|row| row.call_id.as_deref() == Some(offline_id))
        {
            break rows;
        }
        sleep(Duration::from_millis(20)).await;
    };
    for (line, decision, actor) in [
        (ALLOW, "allowed", "user"),
        (STALE, "denied", "guard-helper"),
        (OFFLINE, "denied", "guard-helper"),
    ] {
        let matches: Vec<_> = rows
            .iter()
            .filter(|row| {
                row.phase == GuardEventPhase::Final
                    && if line == OFFLINE {
                        row.command_sha256.as_deref() == Some(offline_digest)
                    } else {
                        row.command.as_deref() == Some(line)
                    }
            })
            .collect();
        assert_eq!(matches.len(), 1, "{line}");
        let row = matches[0];
        assert_eq!(row.decision, decision);
        assert_eq!(row.decided_by, actor);
        assert_eq!(row.host, PROD);
        assert_eq!(row.project.as_deref(), Some(PROJECT));
        assert_eq!(row.session.as_deref(), Some(HISTORY));
        assert_eq!(row.agent.as_deref(), Some(AGENT));
        assert!(row.call_id.is_some());
        assert!(
            rows.iter()
                .filter(
                    |event| event.call_id == row.call_id && event.phase == GuardEventPhase::Final
                )
                .all(|event| event.decision == decision),
            "conflicting final outcomes for {line}"
        );
        if line == OFFLINE {
            assert_eq!(row.call_id.as_deref(), Some(offline_id));
            assert_eq!(Some(row.reason.as_str()), offline_receipt["r"].as_str());
            assert!(matches!(row.reason.as_str(), "no-broker" | "broker-gone"));
        } else {
            assert!(
                rows.iter()
                    .any(|event| event.phase == GuardEventPhase::Proposal
                        && event.command.as_deref() == Some(line)
                        && event.call_id == row.call_id)
            );
        }
    }
}
