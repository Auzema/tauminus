// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

use postgres::{Client, NoTls};
use tauminus_team::{
    DeviceKeys, Entry, Invite, KeyKind, Keyring, Log, Role, UserId, VaultId, seal_item,
};

fn start(args: &[&str], bytes: &[u8]) -> Child {
    let mut child = Command::new(env!("CARGO_BIN_EXE_tauminus-hub"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    child
}

fn invoke(args: &[&str], bytes: &[u8]) -> Output {
    start(args, bytes).wait_with_output().unwrap()
}

fn hex(bytes: &[u8]) -> String {
    let mut result = String::new();
    for byte in bytes {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

fn membership(pin: Invite, entries: &[Entry]) -> Child {
    let mut framed = Vec::new();
    for entry in entries {
        let bytes = entry.to_bytes();
        framed.extend(u32::try_from(bytes.len()).unwrap().to_be_bytes());
        framed.extend(bytes);
    }
    start(
        &[
            "accept-membership",
            &hex(&pin.first),
            &pin.seq.to_string(),
            &hex(&pin.head),
        ],
        &framed,
    )
}

fn submit(pin: Invite, entries: &[Entry]) -> Output {
    membership(pin, entries).wait_with_output().unwrap()
}

fn device(name: &str) -> DeviceKeys {
    DeviceKeys::generate(UserId::new(name).unwrap()).unwrap()
}

fn ok(result: &Output) {
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout.as_slice(), b"");
    assert_eq!(result.stderr.as_slice(), b"");
}

fn refused(result: &Output, reason: &str) {
    assert_eq!(result.status.code(), Some(1));
    assert_eq!(result.stdout.as_slice(), b"");
    assert_eq!(result.stderr.as_slice(), format!("{reason}\n").as_bytes());
}

fn stored(db: &mut Client, vault: VaultId) -> Vec<Vec<u8>> {
    db.query(
        "SELECT envelope FROM tauminus_hub.item_versions WHERE vault=$1 ORDER BY digest",
        &[&&vault.0[..]],
    )
    .unwrap()
    .into_iter()
    .map(|row| row.get(0))
    .collect()
}

fn blocked_receiver(db: &mut Client, blocker: i32) -> i32 {
    let deadline = Instant::now() + Duration::from_secs(6);
    loop {
        if let Some(row) = db
            .query_opt(
                "SELECT pid FROM pg_stat_activity WHERE application_name='tauminus-hub'
             AND $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
                &[&blocker],
            )
            .unwrap()
        {
            return row.get(0);
        }
        assert!(
            Instant::now() < deadline,
            "receiver never waited on the vault row"
        );
        // This synchronous observer waits in PostgreSQL between lock snapshots.
        db.query_one("SELECT pg_sleep(0.02)", &[]).unwrap();
    }
}

fn database_config() -> postgres::Config {
    assert_eq!(
        std::env::var("TAUMINUS_HUB_PGDATABASE").unwrap(),
        "tauminus_hub_test"
    );
    let host = std::env::var("TAUMINUS_HUB_PGHOST").unwrap();
    let user = std::env::var("TAUMINUS_HUB_PGUSER").unwrap();
    let port = std::env::var("TAUMINUS_HUB_PGPORT")
        .unwrap()
        .parse()
        .unwrap();
    let mut config = postgres::Config::new();
    config
        .host(&host)
        .user(&user)
        .dbname("tauminus_hub_test")
        .port(port);
    config
}

#[test]
#[ignore = "requires an isolated local PostgreSQL database named tauminus_hub_test"]
fn use_grant_is_vault_scoped_and_independent_of_credentials() {
    let _config = database_config();
    ok(&invoke(&["init-db"], &[]));
    let admin = device("fixture-admin");
    let guest = device("fixture-member");
    let vault = VaultId::random().unwrap();
    let (mut log, first) = Log::create(vault, &admin).unwrap();
    let mut entries = vec![first];
    let pin = log.invite();
    let ring = Keyring::open(&log, &admin).unwrap();
    let vault_text = hex(&vault.0);
    let guest_text = hex(&guest.id().0);

    let invite = log
        .add_member(&admin, &ring, guest.card(), Role::View, true)
        .unwrap();
    publish_change(&mut log, &mut entries, pin, invite);
    let data = put_fixture(&log, &admin, &ring, KeyKind::Data, 19);
    let secret = put_fixture(&log, &admin, &ring, KeyKind::Secrets, 20);
    let data_version = hex(&data.digest());
    let secret_version = hex(&secret.digest());
    let request = [
        "use-item",
        vault_text.as_str(),
        guest_text.as_str(),
        data_version.as_str(),
    ];
    let credential_request = ["use-item", &vault_text, &guest_text, &secret_version];
    refused(
        &invoke(&request, &[]),
        "not allowed: the member may only view the vault",
    );

    let grant = log
        .set_access(&admin, &ring, &guest.card().user, (Role::Use, false), &[])
        .unwrap();
    publish_change(&mut log, &mut entries, pin, grant);
    delivered(&invoke(&request, &[]), &data);
    refused(
        &invoke(&credential_request, &[]),
        "not allowed: the member has no credentials grant",
    );
    let guest_ring = Keyring::open(&log, &guest).unwrap();
    assert_eq!(
        seal_item(
            &log,
            &guest_ring,
            &guest,
            [18; 16],
            KeyKind::Data,
            1,
            b"fixture"
        )
        .unwrap_err(),
        tauminus_team::TeamError::NotAllowed("the writer has no edit grant"),
    );

    let second = VaultId::random().unwrap();
    let (other, other_first) = Log::create(second, &admin).unwrap();
    ok(&submit(other.invite(), &[other_first]));
    refused(
        &invoke(
            &["use-item", &hex(&second.0), &guest_text, &data_version],
            &[],
        ),
        "not allowed: the device is not a current vault member",
    );

    let ring = Keyring::open(&log, &admin).unwrap();
    let allowed = log
        .set_access(&admin, &ring, &guest.card().user, (Role::Use, true), &[])
        .unwrap();
    publish_change(&mut log, &mut entries, pin, allowed);
    delivered(&invoke(&credential_request, &[]), &secret);
    let removed = log
        .remove_member(&admin, &ring, &guest.card().user, &[])
        .unwrap();
    publish_change(&mut log, &mut entries, pin, removed);
    refused(
        &invoke(&request, &[]),
        "not allowed: the device is not a current vault member",
    );
}

fn publish_change(log: &mut Log, entries: &mut Vec<Entry>, pin: Invite, entry: Entry) {
    log.extend([&entry]).unwrap();
    entries.push(entry);
    ok(&submit(pin, entries));
}

fn put_fixture(
    log: &Log,
    owner: &DeviceKeys,
    ring: &Keyring,
    kind: KeyKind,
    id: u8,
) -> tauminus_team::SealedItem {
    let item = seal_item(
        log,
        ring,
        owner,
        [id; 16],
        kind,
        u64::from(id),
        b"synthetic fixture",
    )
    .unwrap();
    ok(&invoke(&["put-item"], &item.to_bytes()));
    item
}

fn delivered(output: &Output, item: &tauminus_team::SealedItem) {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stdout, item.to_bytes());
    assert_eq!(output.stderr.as_slice(), b"");
}

#[test]
#[ignore = "requires an isolated local PostgreSQL database named tauminus_hub_test"]
fn grant_then_revoke_changes_the_receivers_actual_write_authority() {
    let config = database_config();
    let mut db = config.connect(NoTls).unwrap();
    ok(&invoke(&["init-db"], &[]));
    let owner = device("fixture-owner");
    let editor = device("fixture-contributor");
    let vault = VaultId::random().unwrap();
    let (mut log, first) = Log::create(vault, &owner).unwrap();
    let mut entries = vec![first];
    let pin = log.invite();
    let owner_keys = Keyring::open(&log, &owner).unwrap();
    let invite = log
        .add_member(&owner, &owner_keys, editor.card(), Role::View, false)
        .unwrap();
    log.extend([&invite]).unwrap();
    entries.push(invite);
    ok(&submit(pin, &entries));

    let grant = log
        .set_access(
            &owner,
            &owner_keys,
            &editor.card().user,
            (Role::Edit, false),
            &[],
        )
        .unwrap();
    log.extend([&grant]).unwrap();
    entries.push(grant);
    let editor_keys = Keyring::open(&log, &editor).unwrap();
    let original = seal_item(
        &log,
        &editor_keys,
        &editor,
        [17; 16],
        KeyKind::Data,
        1,
        b"canary-original-fixture",
    )
    .unwrap()
    .to_bytes();
    let late = seal_item(
        &log,
        &editor_keys,
        &editor,
        [17; 16],
        KeyKind::Data,
        2,
        b"canary-replacement-fixture",
    )
    .unwrap()
    .to_bytes();
    refused(
        &invoke(&["put-item"], &original),
        "the writer has a stale membership log",
    );
    assert_eq!(stored(&mut db, vault).len(), 0);

    ok(&submit(pin, &entries));
    ok(&invoke(&["put-item"], &original));
    ok(&invoke(&["put-item"], &original));
    let accepted = stored(&mut db, vault);
    assert_eq!(accepted.as_slice(), std::slice::from_ref(&original));
    assert!(!accepted[0].windows(6).any(|bytes| bytes == b"canary"));

    let remove = log
        .remove_member(&owner, &owner_keys, &editor.card().user, &[])
        .unwrap();
    log.extend([&remove]).unwrap();
    entries.push(remove);
    // Queue the actual revocation behind a held vault row. Only after PostgreSQL
    // observes that waiter do we send an update signed before the revocation.
    let mut gate = config.connect(NoTls).unwrap();
    let gate_pid: i32 = gate
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut hold = gate.transaction().unwrap();
    hold.query_one(
        "SELECT id FROM tauminus_hub.vaults WHERE id=$1 FOR UPDATE",
        &[&&vault.0[..]],
    )
    .unwrap();
    let revocation = membership(pin, &entries);
    let revoke_pid = blocked_receiver(&mut db, gate_pid);
    let queued = start(&["put-item"], &late);
    blocked_receiver(&mut db, revoke_pid);
    hold.commit().unwrap();
    ok(&revocation.wait_with_output().unwrap());
    refused(
        &queued.wait_with_output().unwrap(),
        "membership changed before this write could commit",
    );
    refused(
        &submit(pin, &entries[..entries.len() - 1]),
        "the submitted history rolls back or forks the current membership",
    );
    refused(
        &invoke(&["put-item"], &late),
        "the writer has a stale membership log",
    );
    assert_eq!(stored(&mut db, vault), accepted);
}
