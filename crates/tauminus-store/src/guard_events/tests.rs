// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use curve25519_dalek::montgomery::MontgomeryPoint;
use rand::TryRng as _;
use tauminus_app::ports::Secret;
use tauminus_app::vault::{DEFAULT_IDLE, Vault, VaultError};

use super::*;
use crate::vault::{Kdf, VaultFile};
use crate::{FileVaultBackend, OsKeychain};

struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let mut suffix = [0u8; 8];
        rand::rngs::SysRng.try_fill_bytes(&mut suffix).unwrap();
        let dir = std::env::temp_dir().join(format!("tauminus-guard-events-{suffix:02x?}"));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn event(time_ms: u64, session: &str, reason: &str) -> GuardEvent {
    GuardEvent {
        time_ms,
        call_id: None,
        phase: GuardEventPhase::Final,
        host: "build".into(),
        project: Some("project-a".into()),
        session: Some(session.into()),
        agent: Some("agent-a".into()),
        command_class: vec!["fixture-rule".into()],
        decision: "denied".into(),
        policy_revision: Some(4),
        decided_by: "guard-helper".into(),
        reason: reason.into(),
        command: Some("printf fixture-sealed-command-canary".into()),
        command_sha256: None,
    }
}

fn fixture_vault(dir: &Dir) -> Arc<Vault> {
    Vault::new(
        Arc::new(
            FileVaultBackend::new(
                VaultFile::new(dir.0.join("vault.json")),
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
}

#[tokio::test]
async fn locked_writes_reopen_with_the_vault_in_session_order() {
    let dir = Dir::new();
    let store_dir = dir.0.join("events");
    let vault = fixture_vault(&dir);
    let password = || Secret::new("fixture master password".into());
    let store = Arc::new(FileGuardEventStore::new(store_dir.clone()));
    let audit = SealedGuardAudit::new(Arc::clone(&vault), Arc::clone(&store));
    assert_eq!(
        audit
            .append(GuardBatch::Call(event(0, "one", "no-key-yet")))
            .await,
        Err(AuditError::Failed)
    );
    vault.create(password()).await.unwrap();
    let checked_public = vault.recording_public_key().await.unwrap();
    vault.lock().await;
    assert!(matches!(
        vault.recording_keys().await,
        Err(VaultError::Locked)
    ));
    let public = vault.recording_public_key().await.unwrap();
    assert_eq!(public, checked_public);

    for (time, session, reason) in [
        (30, "one", "policy-unavailable"),
        (40, "two", "denied"),
        (20, "one", "user-denied"),
    ] {
        audit
            .append(GuardBatch::Call(event(time, session, reason)))
            .await
            .unwrap();
    }
    drop(audit);
    drop(store);
    for entry in fs::read_dir(&store_dir).unwrap() {
        let raw = fs::read(entry.unwrap().path()).unwrap();
        for marker in [
            b"fixture-sealed-command-canary".as_slice(),
            b"fixture-rule",
            b"policy-unavailable",
        ] {
            assert!(!raw.windows(marker.len()).any(|bytes| bytes == marker));
        }
    }
    let store = FileGuardEventStore::new(store_dir);
    assert!(store.read_session(&[19; 32], "one").is_err());
    vault.unlock(password()).await.unwrap();
    let keys = vault.recording_keys().await.unwrap();
    let rows = store.read_session(&keys.secret, "one").unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(
        (rows[0].time_ms, rows[0].reason.as_str()),
        (30, "policy-unavailable")
    );
    assert_eq!(
        (rows[1].time_ms, rows[1].reason.as_str()),
        (20, "user-denied")
    );
    assert_eq!(
        rows[0].command.as_deref(),
        Some("printf fixture-sealed-command-canary")
    );
    assert_eq!(rows[0].project.as_deref(), Some("project-a"));
    assert_eq!(store.read_session(&keys.secret, "two").unwrap().len(), 1);
}

fn spool(host: &str, epoch: &str, sequences: &[u64], dropped: Option<u64>) -> GuardBatch {
    GuardBatch::Spool {
        host: host.into(),
        epoch: epoch.into(),
        records: sequences
            .iter()
            .map(|&seq| {
                let mut row = event(seq, "one", "policy-unavailable");
                row.host = host.into();
                row.command = None;
                row.command_sha256 = Some("cd".repeat(32));
                (seq, row)
            })
            .collect(),
        dropped,
        time_ms: 100,
    }
}

fn reasons(store: &FileGuardEventStore, secret: &[u8; 32]) -> Vec<String> {
    let mut all = Vec::new();
    store.for_each(secret, |row| all.push(row.reason)).unwrap();
    all
}

#[test]
fn partial_spool_batch_rolls_back_and_overlapping_replays_commit_once() {
    let dir = Dir::new();
    let secret = [7; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    assert!(
        store
            .append(&public, &spool("build", "a", &[1, 1], Some(2)))
            .is_err()
    );
    assert_eq!(reasons(&store, &secret), Vec::<String>::new());
    let parallel = FileGuardEventStore::new(dir.0.clone());
    let batch = spool("build", "a", &[1, 3], Some(2));
    std::thread::scope(|scope| {
        let first = scope.spawn(|| store.append(&public, &batch));
        let second = scope.spawn(|| parallel.append(&public, &batch));
        first.join().unwrap().unwrap();
        second.join().unwrap().unwrap();
    });
    drop(parallel);
    drop(store);
    let store = FileGuardEventStore::new(dir.0.clone());
    store
        .append(&public, &spool("build", "a", &[3, 5], None))
        .unwrap();
    store
        .append(&public, &spool("build", "a", &[5], Some(4)))
        .unwrap();
    assert_eq!(
        reasons(&store, &secret),
        [
            "policy-unavailable",
            "policy-unavailable",
            "guard spool dropped 2 denials (total 2)",
            "policy-unavailable",
            "guard spool dropped 2 denials (total 4)",
        ]
    );
}

#[test]
fn four_recent_epochs_survive_restart_and_only_the_removed_hosts_marks_are_forgotten() {
    let dir = Dir::new();
    let secret = [8; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    for epoch in ["a", "b", "c", "d", "e"] {
        store
            .append(&public, &spool("build", epoch, &[1], None))
            .unwrap();
    }
    store
        .append(&public, &spool("other", "e", &[1], None))
        .unwrap();
    drop(store);
    let store = FileGuardEventStore::new(dir.0.clone());
    for epoch in ["b", "c", "d", "e"] {
        store
            .append(&public, &spool("build", epoch, &[1], None))
            .unwrap();
    }
    assert_eq!(reasons(&store, &secret).len(), 6);
    store
        .append(&public, &spool("build", "a", &[1], None))
        .unwrap();
    assert_eq!(reasons(&store, &secret).len(), 7);
    store.forget_host("build").unwrap();
    assert_eq!(reasons(&store, &secret).len(), 7);
    store
        .append(&public, &spool("build", "e", &[1], None))
        .unwrap();
    store
        .append(&public, &spool("other", "e", &[1], None))
        .unwrap();
    assert_eq!(reasons(&store, &secret).len(), 8);
}

#[test]
fn a_write_failure_is_reported_and_a_later_append_can_recover() {
    let dir = Dir::new();
    let secret = [9; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let path = dir.0.join("events");
    fs::write(&path, b"fixture blocks creation of the database directory").unwrap();
    let store = FileGuardEventStore::new(path.clone());
    let batch = GuardBatch::Call(event(1, "one", "allowed"));
    assert!(store.append(&public, &batch).is_err());
    fs::remove_file(path).unwrap();
    assert!(store.append(&[0; 32], &batch).is_err());
    assert_eq!(reasons(&store, &secret), Vec::<String>::new());
    store.append(&public, &batch).unwrap();
    assert_eq!(reasons(&store, &secret), ["allowed"]);
}

#[test]
fn an_incomplete_record_is_reported_before_its_event_is_emitted() {
    let dir = Dir::new();
    let secret = [10; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    store
        .append(&public, &GuardBatch::Call(event(1, "one", "first")))
        .unwrap();
    store
        .append(&public, &GuardBatch::Call(event(2, "one", "second")))
        .unwrap();
    drop(store);
    // An interrupted import left a partial final stream.
    let db = Connection::open(dir.0.join(FILE)).unwrap();
    db.execute(
        "UPDATE events SET sealed=substr(sealed, 1, length(sealed)-1) WHERE id=2",
        [],
    )
    .unwrap();
    drop(db);
    let store = FileGuardEventStore::new(dir.0.clone());
    let mut seen = Vec::new();
    let result = store.for_each(&secret, |row| seen.push(row.time_ms));
    assert!(result.is_err());
    assert_eq!(seen, [1]);
}

#[test]
fn a_history_reader_does_not_block_writes_or_include_later_appends() {
    let dir = Dir::new();
    let secret = [11; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    store
        .append(&public, &GuardBatch::Call(event(1, "one", "first")))
        .unwrap();
    let mut seen = Vec::new();
    store
        .for_each(&secret, |row| {
            seen.push(row.time_ms);
            store
                .append(&public, &GuardBatch::Call(event(2, "one", "second")))
                .unwrap();
        })
        .unwrap();
    assert_eq!(seen, [1]);
    assert_eq!(reasons(&store, &secret), ["first", "second"]);
}

#[test]
fn stalled_allow_stays_a_proposal_and_its_replayed_denial_recovers_the_original_scope() {
    let dir = Dir::new();
    let secret = [12; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let request = "0123456789abcdef0123456789abcdef";
    let mut proposal = event(10, "one", "clean");
    proposal.call_id = Some(request.into());
    proposal.phase = GuardEventPhase::Proposal;
    let store = FileGuardEventStore::new(dir.0.clone());
    proposal.decision = "allowed".into();
    assert!(
        store
            .append(&public, &GuardBatch::Call(proposal.clone()))
            .is_err()
    );
    proposal.decision = "proposed-allow".into();
    store
        .append(&public, &GuardBatch::Call(proposal.clone()))
        .unwrap();
    let mut other = proposal.clone();
    other.host = "other-host".into();
    other.project = Some("different-project".into());
    other.session = Some("two".into());
    store.append(&public, &GuardBatch::Call(other)).unwrap();
    drop(store);
    let store = FileGuardEventStore::new(dir.0.clone());
    assert_eq!(
        store.read_session(&secret, "one").unwrap(),
        [proposal.clone()]
    );

    let mut denied = event(40, "one", "recording-failed");
    denied.call_id = Some(request.into());
    denied.session = None;
    denied.project = None;
    denied.agent = None;
    denied.command = None;
    denied.command_class.clear();
    denied.policy_revision = None;
    denied.command_sha256 = Some("cd".repeat(32));
    store
        .append(
            &public,
            &GuardBatch::Spool {
                host: denied.host.clone(),
                epoch: "fixture-epoch".into(),
                records: vec![(1, denied)],
                dropped: None,
                time_ms: 50,
            },
        )
        .unwrap();
    let events = store.read_session(&secret, "one").unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0], proposal);
    let final_event = &events[1];
    assert_eq!(final_event.call_id, proposal.call_id);
    assert_eq!(final_event.phase, GuardEventPhase::Final);
    assert_eq!(final_event.decision, "denied");
    assert_eq!(final_event.reason, "recording-failed");
    assert_eq!(final_event.command, proposal.command);
    assert_eq!(final_event.command_class, proposal.command_class);
    assert_eq!(final_event.policy_revision, proposal.policy_revision);
    assert_eq!(final_event.project, proposal.project);
    assert_eq!(final_event.session, proposal.session);
    assert_eq!(final_event.agent, proposal.agent);
    assert!(final_event.command_sha256.is_some());
    assert_eq!(store.read_session(&secret, "two").unwrap().len(), 1);
}

#[test]
fn earlier_unconfirmed_allows_reopen_as_legacy_proposals() {
    let dir = Dir::new();
    let secret = [13; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    // The old on-disk payload had neither a phase nor a hook request ID.
    let old = br#"{"time_ms":3,"host":"build","project":null,"session":"one","agent":"old","command_class":[],"decision":"allowed","policy_revision":1,"decided_by":"guard-helper","reason":"clean","command":"pwd","command_sha256":null}"#;
    let db = Connection::open(dir.0.join(FILE)).unwrap();
    db.execute_batch(INIT).unwrap();
    db.pragma_update(None, "user_version", 1).unwrap();
    let id = format!("{}/1", identity(&db).unwrap());
    let sealed = seal_event(&id, &public, old).unwrap();
    db.execute("INSERT INTO events (id, sealed) VALUES (1, ?1)", [sealed])
        .unwrap();
    drop(db);
    let store = FileGuardEventStore::new(dir.0.clone());
    let rows = store.read_session(&secret, "one").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].phase, GuardEventPhase::Legacy);
    assert_eq!(rows[0].decision, "proposed-allow");
    assert_eq!(rows[0].call_id, None);
    assert_eq!(rows[0].command.as_deref(), Some("pwd"));
    store
        .append(&public, &GuardBatch::Call(event(4, "one", "denied")))
        .unwrap();
    let migrated = store.read_session(&secret, "one").unwrap();
    assert_eq!(migrated.len(), 2);
    assert_eq!(migrated[0], rows[0]);
    assert_eq!(
        version(&Connection::open(dir.0.join(FILE)).unwrap()).unwrap(),
        SCHEMA_VERSION
    );
}

#[test]
fn replay_enriches_the_first_matching_final_and_preserves_other_calls_and_outcomes() {
    let dir = Dir::new();
    let secret = [14; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    let mut live = event(1, "one", "recording-failed");
    live.call_id = Some("01".repeat(16));
    store
        .append(&public, &GuardBatch::Call(live.clone()))
        .unwrap();
    let mut same_command = live.clone();
    same_command.call_id = Some("02".repeat(16));
    same_command.time_ms = 2;
    store
        .append(&public, &GuardBatch::Call(same_command.clone()))
        .unwrap();
    let mut replay = live.clone();
    replay.session = None;
    replay.time_ms = 3;
    replay.command = None;
    replay.command_sha256 = Some("ab".repeat(32));
    let mut other_replay = replay.clone();
    other_replay.call_id.clone_from(&same_command.call_id);
    let mut other_reason = replay.clone();
    other_reason.reason = "no-verdict".to_owned();
    store
        .append(
            &public,
            &GuardBatch::Spool {
                host: "build".into(),
                epoch: "fixture-epoch".into(),
                records: vec![(1, replay), (2, other_replay), (3, other_reason)],
                dropped: None,
                time_ms: 4,
            },
        )
        .unwrap();
    let rows = store.read_session(&secret, "one").unwrap();
    assert_eq!(rows.len(), 3);
    assert_eq!((rows[0].time_ms, &rows[0].call_id), (1, &live.call_id));
    assert_eq!(
        (rows[1].time_ms, &rows[1].call_id),
        (2, &same_command.call_id)
    );
    assert_eq!(rows[2].reason, "no-verdict");
    assert_eq!(rows[2].call_id, live.call_id);
    assert!(
        rows.iter()
            .all(|row| row.command_sha256 == Some("ab".repeat(32)))
    );
    assert_eq!(
        reasons(&store, &secret).len(),
        5,
        "raw sealed observations are preserved"
    );
}

#[test]
fn a_new_offline_request_uses_its_durable_launch_scope_after_reopen() {
    let dir = Dir::new();
    let secret = [15; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let first_session = "build/first/canonical-runtime";
    let second_session = "build/second/canonical-runtime";
    let registration = |session: &str, token: Option<&str>| GuardBatch::RegisterScope {
        host: "build".into(),
        agent: "agent-a".into(),
        token: token.map(str::to_owned),
        session: session.into(),
        project: Some("local-project-canary".into()),
    };
    let store = FileGuardEventStore::new(dir.0.clone());
    // A verified launch can have no helper session token. An idempotent
    // registration is accepted; the same tuple cannot be retargeted.
    store
        .append(&public, &registration(first_session, None))
        .unwrap();
    store
        .append(&public, &registration(first_session, None))
        .unwrap();
    assert!(
        store
            .append(&public, &registration(second_session, None))
            .is_err()
    );
    drop(store);
    let replay = |seq: u64, token: Option<&str>| {
        let mut denial = event(seq, "unused", "no-broker");
        denial.call_id = Some(format!("{seq:032x}"));
        denial.session = token.map(str::to_owned);
        denial.project = None;
        denial.command = None;
        denial.command_class.clear();
        denial.policy_revision = None;
        denial.command_sha256 = Some("cd".repeat(32));
        GuardBatch::Spool {
            host: "build".into(),
            epoch: "a".into(),
            records: vec![(seq, denial)],
            dropped: None,
            time_ms: 100,
        }
    };
    // Fresh adapter and only the recordings public key. No proposal ever
    // reached a broker for any of these requests.
    let store = FileGuardEventStore::new(dir.0.clone());
    store.append(&public, &replay(1, None)).unwrap();
    store
        .append(&public, &replay(2, Some("unmatched-token")))
        .unwrap();
    store.forget_host("build").unwrap();
    store
        .append(
            &public,
            &registration(second_session, Some("replacement-token")),
        )
        .unwrap();
    store
        .append(&public, &replay(3, Some("replacement-token")))
        .unwrap();
    drop(store);
    for entry in fs::read_dir(&dir.0).unwrap() {
        let raw = fs::read(entry.unwrap().path()).unwrap();
        for canary in [first_session, second_session, "local-project-canary"] {
            assert!(
                !raw.windows(canary.len())
                    .any(|bytes| bytes == canary.as_bytes())
            );
        }
    }
    let store = FileGuardEventStore::new(dir.0.clone());
    let rows = store.read_session(&secret, first_session).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].time_ms, 1);
    assert_eq!(rows[0].reason, "no-broker");
    assert_eq!(rows[0].project.as_deref(), Some("local-project-canary"));
    assert!(rows[0].command.is_none());
    assert!(rows[0].command_sha256.is_some());
    let other = store.read_session(&secret, "unmatched-token").unwrap();
    assert_eq!(other.len(), 1);
    assert!(other[0].project.is_none());
    let replacement = store.read_session(&secret, second_session).unwrap();
    assert_eq!(replacement.len(), 1);
    assert_eq!(replacement[0].time_ms, 3);
}

#[test]
fn a_positive_hook_receipt_requires_its_local_authorization_after_restart() {
    let dir = Dir::new();
    let secret = [16; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    let mut authorization = event(1, "one", "clean");
    authorization.call_id = Some("01".repeat(16));
    authorization.phase = GuardEventPhase::Authorization;
    authorization.decision = "authorized-allow".into();
    store
        .append(&public, &GuardBatch::Call(authorization.clone()))
        .unwrap();
    drop(store);
    let store = FileGuardEventStore::new(dir.0.clone());
    let mut receipt = authorization.clone();
    receipt.phase = GuardEventPhase::Final;
    receipt.decision = "allowed".into();
    receipt.reason = "allow-received".into();
    receipt.command = None;
    receipt.command_sha256 = None;
    let mut another_agent = receipt.clone();
    another_agent.agent = Some("other-agent".into());
    let mut another_request = receipt.clone();
    another_request.call_id = Some("02".repeat(16));
    let mut wrong_digest = receipt.clone();
    wrong_digest.command_sha256 = Some("55".repeat(32));
    store
        .append(
            &public,
            &GuardBatch::Spool {
                host: "build".into(),
                epoch: "receipt-epoch".into(),
                records: vec![
                    (1, another_agent),
                    (2, another_request),
                    (3, wrong_digest),
                    (4, receipt.clone()),
                ],
                dropped: None,
                time_ms: 50,
            },
        )
        .unwrap();
    let mut raw = Vec::new();
    store
        .for_each(&secret, |row| raw.push(row.decision))
        .unwrap();
    assert_eq!(
        raw,
        [
            "authorized-allow",
            "unverified",
            "unverified",
            "unverified",
            "allowed"
        ]
    );
    receipt.reason.clear();
    store.append(&public, &GuardBatch::Call(receipt)).unwrap();
    let session = store.read_session(&secret, "one").unwrap();
    assert_eq!(
        session.iter().filter(|r| r.decision == "allowed").count(),
        1
    );
    assert_eq!(session[0], authorization);
}

#[test]
fn live_and_replayed_positives_report_the_authorizing_actor_to_both_views() {
    let dir = Dir::new();
    let secret = [17; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    for (n, actor) in [(1u64, "user"), (2, "guard-helper")] {
        let mut authorization = event(n, "one", "decision");
        authorization.phase = GuardEventPhase::Authorization;
        authorization.decision = "authorized-allow".into();
        authorization.decided_by = actor.into();
        authorization.call_id = Some(format!("{n:032x}"));
        store
            .append(&public, &GuardBatch::Call(authorization))
            .unwrap();
    }
    drop(store);
    let store = FileGuardEventStore::new(dir.0.clone());
    for n in 1..=3 {
        let mut observed = event(n, "one", "");
        observed.call_id = Some(format!("{n:032x}"));
        observed.decision = "allowed".into();
        observed.decided_by = "transport".into();
        observed.command = None;
        if n == 2 {
            store.append(&public, &GuardBatch::Call(observed)).unwrap();
        } else {
            observed.reason = "allow-received".into();
            store
                .append(
                    &public,
                    &GuardBatch::Spool {
                        host: "build".into(),
                        epoch: "actor-epoch".into(),
                        records: vec![(n, observed)],
                        dropped: None,
                        time_ms: 4,
                    },
                )
                .unwrap();
        }
    }
    let mut unmatched = event(4, "one", "");
    unmatched.call_id = Some(format!("{:032x}", 4));
    unmatched.decision = "allowed".into();
    store.append(&public, &GuardBatch::Call(unmatched)).unwrap();
    drop(store);
    let store = FileGuardEventStore::new(dir.0.clone());
    let mut raw = Vec::new();
    store.for_each(&secret, |e| raw.push(e)).unwrap();
    for view in [raw, store.read_session(&secret, "one").unwrap()] {
        assert_eq!(
            view.iter()
                .filter(|e| e.decision == "allowed")
                .map(|e| e.decided_by.as_str())
                .collect::<Vec<_>>(),
            ["user", "guard-helper"]
        );
        assert_eq!(
            view.iter().filter(|e| e.decision == "unverified").count(),
            2
        );
    }
}

#[test]
fn recovered_denials_only_credit_a_user_for_the_request_and_reason_they_decided() {
    let dir = Dir::new();
    let secret = [20; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    let mut user = event(1, "one", "denied-by-user");
    user.call_id = Some("cd".repeat(16));
    user.phase = GuardEventPhase::Authorization;
    user.decision = "authorized-deny".into();
    user.decided_by = "user".into();
    store
        .append(&public, &GuardBatch::Call(user.clone()))
        .unwrap();
    drop(store);
    let store = FileGuardEventStore::new(dir.0.clone());
    let mut received = user;
    received.phase = GuardEventPhase::Final;
    received.decision = "denied".into();
    received.decided_by = "guard-helper".into();
    received.command = None;
    let mut other_reason = received.clone();
    other_reason.reason = "recording-failed".into();
    let mut other_request = received.clone();
    other_request.call_id = Some("ef".repeat(16));
    store
        .append(
            &public,
            &GuardBatch::Spool {
                host: "build".into(),
                epoch: "denials".into(),
                records: vec![(1, received), (2, other_reason), (3, other_request)],
                dropped: None,
                time_ms: 3,
            },
        )
        .unwrap();
    let mut raw = Vec::new();
    store.for_each(&secret, |e| raw.push(e)).unwrap();
    for rows in [raw, store.read_session(&secret, "one").unwrap()] {
        let final_actors: Vec<_> = rows
            .iter()
            .filter(|e| e.phase == GuardEventPhase::Final)
            .map(|e| e.decided_by.as_str())
            .collect();
        assert_eq!(final_actors, ["user", "guard-helper", "guard-helper"]);
    }
}

#[tokio::test]
async fn a_restarted_writer_requires_an_open_vault_to_compare_a_launch_binding() {
    let dir = Dir::new();
    let vault = fixture_vault(&dir);
    let password = || Secret::new("fixture master password".into());
    vault.create(password()).await.unwrap();
    let registration = |project: &str| GuardBatch::RegisterScope {
        host: "build".into(),
        agent: "agent-a".into(),
        token: None,
        session: "build/project/runtime".into(),
        project: Some(project.into()),
    };
    let adapter = || {
        SealedGuardAudit::new(
            Arc::clone(&vault),
            Arc::new(FileGuardEventStore::new(dir.0.clone())),
        )
    };
    let writer = adapter();
    writer
        .append(registration("private-project"))
        .await
        .unwrap();
    vault.lock().await;
    writer
        .append(registration("private-project"))
        .await
        .unwrap();
    drop(writer);
    let writer = adapter();
    assert!(
        writer
            .append(registration("private-project"))
            .await
            .is_err()
    );
    vault.unlock(password()).await.unwrap();
    assert!(writer.append(registration("other-project")).await.is_err());
    writer
        .append(registration("private-project"))
        .await
        .unwrap();
    vault.lock().await;
    writer
        .append(registration("private-project"))
        .await
        .unwrap();
    assert!(writer.append(registration("other-project")).await.is_err());
    let db = Connection::open(dir.0.join(FILE)).unwrap();
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM pragma_table_info('launch_scopes') WHERE name='fingerprint'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
}

#[test]
fn version_two_migration_keeps_the_sealed_actor_and_removes_the_clear_comparison_value() {
    let dir = Dir::new();
    let secret = [19; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let path = dir.0.join(FILE);
    let db = Connection::open(&path).unwrap();
    db.execute_batch(INIT).unwrap();
    db.execute_batch("CREATE TABLE launch_scopes(host TEXT, agent TEXT, token TEXT,
        fingerprint BLOB NOT NULL, sealed BLOB NOT NULL, PRIMARY KEY(host,agent,token)) WITHOUT ROWID;
        CREATE TABLE authorized_calls(binding BLOB PRIMARY KEY) WITHOUT ROWID; PRAGMA user_version=2;").unwrap();
    let id = identity(&db).unwrap();
    let mut auth = event(1, "one", "decision");
    auth.call_id = Some("01".repeat(16));
    auth.phase = GuardEventPhase::Authorization;
    auth.decision = "authorized-allow".into();
    auth.decided_by = "user".into();
    let mut receipt = auth.clone();
    receipt.phase = GuardEventPhase::Final;
    receipt.decision = "allowed".into();
    receipt.decided_by = "guard-helper".into();
    receipt.command = None;
    for (seq, event) in [(1, &auth), (2, &receipt)] {
        let sealed = seal_event(
            &format!("{id}/{seq}"),
            &public,
            &serde_json::to_vec(event).unwrap(),
        )
        .unwrap();
        db.execute(
            "INSERT INTO events(id,sealed) VALUES (?1,?2)",
            params![seq, sealed],
        )
        .unwrap();
    }
    db.execute(
        "INSERT INTO authorized_calls VALUES (?1)",
        [binding(&id, &auth).unwrap()],
    )
    .unwrap();
    let obsolete = b"old-public-scope-equality-marker";
    db.execute(
        "INSERT INTO launch_scopes VALUES ('build','old','',?1,x'1122')",
        [obsolete.as_slice()],
    )
    .unwrap();
    drop(db);
    let store = FileGuardEventStore::new(dir.0.clone());
    assert_eq!(
        store.read_session(&secret, "one").unwrap()[1].decided_by,
        "user"
    );
    store.append(&public, &GuardBatch::Call(receipt)).unwrap();
    drop(store);
    let bytes = fs::read(path).unwrap();
    assert!(!bytes.windows(obsolete.len()).any(|part| part == obsolete));
    let mut raw = Vec::new();
    FileGuardEventStore::new(dir.0.clone())
        .for_each(&secret, |e| raw.push(e))
        .unwrap();
    assert_eq!(raw.len(), 3);
    assert!(raw.iter().all(|e| e.decided_by == "user"));
}

#[test]
fn release_alone_is_unconfirmed_and_its_later_hook_receipt_survives_restart() {
    let dir = Dir::new();
    let secret = [21; 32];
    let public = MontgomeryPoint::mul_base_clamped(secret).to_bytes();
    let store = FileGuardEventStore::new(dir.0.clone());
    let mut authorization = event(1, "one", "");
    authorization.phase = GuardEventPhase::Authorization;
    authorization.decision = "authorized-allow".into();
    authorization.call_id = Some("17".repeat(16));
    authorization.decided_by = "user".into();
    store
        .append(&public, &GuardBatch::Call(authorization.clone()))
        .unwrap();
    let mut release = authorization;
    release.phase = GuardEventPhase::Release;
    release.decision = "released-allow".into();
    release.reason = "allow-released".into();
    release.decided_by = "guard-helper".into();
    release.command = None;
    release.session = None;
    release.project = None;
    let batch = |records| GuardBatch::Spool {
        host: "build".into(),
        epoch: "epoch".into(),
        records,
        dropped: None,
        time_ms: 5,
    };
    store
        .append(&public, &batch(vec![(1, release.clone())]))
        .unwrap();
    drop(store);
    let store = FileGuardEventStore::new(dir.0.clone());
    let open = store.read_session(&secret, "one").unwrap();
    assert_eq!(open.len(), 2);
    assert_eq!(open[1].phase, GuardEventPhase::Release);
    assert_eq!(open[1].decision, "released-allow");
    assert_eq!(open[1].decided_by, "user");
    assert!(open.iter().all(|row| row.phase != GuardEventPhase::Final));

    let mut received = release.clone();
    received.phase = GuardEventPhase::Final;
    received.decision = "allowed".into();
    received.reason = "allow-received".into();
    let both = batch(vec![(1, release.clone()), (2, received)]);
    store.append(&public, &both).unwrap();
    store.append(&public, &both).unwrap();
    let complete = store.read_session(&secret, "one").unwrap();
    assert_eq!(complete.len(), 3);
    assert_eq!(complete[..2], open);
    assert_eq!(complete[2].decision, "allowed");
    assert_eq!(complete[2].decided_by, "user");

    release.call_id = Some("18".repeat(16));
    store.append(&public, &batch(vec![(3, release)])).unwrap();
    let mut unmatched = None;
    store
        .for_each(&secret, |row| unmatched = Some(row))
        .unwrap();
    let unmatched = unmatched.unwrap();
    assert_eq!(unmatched.phase, GuardEventPhase::Release);
    assert_eq!(unmatched.decision, "unverified");
    assert_eq!(unmatched.decided_by, "unverified");
}
