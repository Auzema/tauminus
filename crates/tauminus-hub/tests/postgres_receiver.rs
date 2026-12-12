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

#[path = "postgres_receiver/member_requests.rs"]
mod member_requests;
#[path = "postgres_receiver/saved_items.rs"]
mod saved_items;
#[path = "postgres_receiver/team_logs.rs"]
mod team_logs_receiver;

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

fn framed_membership(entries: &[Entry]) -> Vec<u8> {
    let mut framed = Vec::new();
    for entry in entries {
        let bytes = entry.to_bytes();
        framed.extend(u32::try_from(bytes.len()).unwrap().to_be_bytes());
        framed.extend(bytes);
    }
    framed
}

fn membership(pin: Invite, entries: &[Entry]) -> Child {
    start(
        &[
            "accept-membership",
            &hex(&pin.first),
            &pin.seq.to_string(),
            &hex(&pin.head),
        ],
        &framed_membership(entries),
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

fn gate_vault(db: &mut Client, vault: VaultId) -> (postgres::Transaction<'_>, i32) {
    let mut tx = db.transaction().unwrap();
    let pid = tx
        .query_one(
            "SELECT pg_backend_pid() FROM tauminus_hub.vaults WHERE id=$1 FOR UPDATE",
            &[&&vault.0[..]],
        )
        .unwrap()
        .get(0);
    (tx, pid)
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
    if let Ok(password) = std::env::var("TAUMINUS_HUB_PGPASSWORD") {
        config.password(password);
    }
    config
}

#[test]
#[ignore = "requires isolated PostgreSQL, Python 3, and OpenSSL (ci/hub-postgres.sh)"]
fn admin_can_revoke_using_a_bounded_extension_of_a_long_verified_history() {
    let config = database_config();
    ok(&invoke(&["init-db"], &[]));
    let mut db = config.connect(NoTls).unwrap();
    let temp = tempfile::tempdir().unwrap();
    let admin = saved_items::prepare_owner(temp.path());
    let member = device("fixture-member");
    let vault = VaultId::random().unwrap();
    let (mut log, first) = Log::create(vault, &admin).unwrap();
    let pin = log.invite();
    let ring = Keyring::open(&log, &admin).unwrap();
    let add = log
        .add_member(&admin, &ring, member.card(), Role::Use, false)
        .unwrap();
    log = log.append([&add]).unwrap();
    let mut prefix = vec![first, add];
    // Model routine changes of access on the corrected receiver. The original
    // request stays within one upload, and future changes travel as a suffix.
    for sequence in 2..4096 {
        let role = if sequence % 2 == 0 {
            Role::Edit
        } else {
            Role::Use
        };
        let entry = log
            .set_access(&admin, &ring, &member.card().user, (role, false), &[])
            .unwrap();
        log = log.append([&entry]).unwrap();
        prefix.push(entry);
    }
    ok(&submit(pin, &prefix));
    let data = put_fixture(&log, &admin, &ring, KeyKind::Data, 38);
    let (vault_id, device_id, digest) = (hex(&vault.0), hex(&member.id().0), hex(&data.digest()));
    let read = ["use-item", &vault_id, &device_id, &digest];
    delivered(&invoke(&read, &[]), &data);

    let anchor = log.invite();
    let removal = log
        .remove_member(&admin, &ring, &member.card().user, &[])
        .unwrap();
    let change = [removal];
    ok(&submit(anchor, &change));
    ok(&submit(anchor, &change));
    let row = db
        .query_one(
            "SELECT v.sequence, count(b.first_sequence)::bigint FROM tauminus_hub.vaults v
         JOIN tauminus_hub.membership_batches b ON b.vault=v.id WHERE v.id=$1 GROUP BY v.sequence",
            &[&&vault.0[..]],
        )
        .unwrap();
    assert_eq!(row.get::<_, i64>(0), 4096);
    assert_eq!(row.get::<_, i64>(1), 1);
    refused(
        &invoke(&read, &[]),
        "not allowed: the device is not a current vault member",
    );

    let log = log.append(&change).unwrap();
    prefix.extend(change);
    assert_eq!(prefix.len(), 4097);
    saved_items::share_after_extension(temp.path(), &mut db, &admin, &log, &prefix);
}

#[test]
#[ignore = "requires an isolated local PostgreSQL database named tauminus_hub_test"]
fn persisted_audit_checks_the_current_admin_before_emitting_filtered_rows() {
    let config = database_config();
    ok(&invoke(&["init-db"], &[]));
    let mut db = config.connect(NoTls).unwrap();
    let owner = device("fixture-owner-private-label");
    let reader = device("fixture-reader-private-label");
    let vault = VaultId::random().unwrap();
    let (mut log, first) = Log::create(vault, &owner).unwrap();
    let pin = log.invite();
    let ring = Keyring::open(&log, &owner).unwrap();
    let mut history = vec![first];
    let vault_hex = hex(&vault.0);
    let owner_hex = hex(&owner.id().0);
    let reader_hex = hex(&reader.id().0);
    let read = ["audit-vault", &vault_hex, &reader_hex];
    let filtered = [
        "audit-vault",
        &vault_hex,
        &reader_hex,
        "--event",
        "add-member",
    ];
    let denied = "only a current vault admin may read its membership audit";

    let add = log
        .add_member(&owner, &ring, reader.card(), Role::Edit, true)
        .unwrap();
    publish_change(&mut log, &mut history, pin, add);
    refused(&invoke(&filtered, &[]), denied);
    let grant = log
        .set_access(&owner, &ring, &reader.card().user, (Role::Admin, true), &[])
        .unwrap();
    publish_change(&mut log, &mut history, pin, grant);
    let row = |index: usize, event: &str| format!("{}\t{event}\t{owner_hex}\n", history[index].seq);
    let expected = row(0, "create") + &row(1, "add-member") + &row(2, "set-access");
    for (args, stdout) in [(&read[..], expected), (&filtered[..], row(1, "add-member"))] {
        let result = invoke(args, &[]);
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(result.stdout, stdout.as_bytes());
        assert_eq!(result.stderr.as_slice(), b"");
    }
    ok(&invoke(
        &[
            "audit-vault",
            &vault_hex,
            &reader_hex,
            "--event",
            "remove-device",
        ],
        &[],
    ));

    check_audit_device_scope(&mut log, &mut history, pin, &owner, &reader);
    let ring = Keyring::open(&log, &owner).unwrap();
    let demote = log
        .set_access(&owner, &ring, &reader.card().user, (Role::Edit, true), &[])
        .unwrap();
    log.extend([&demote]).unwrap();
    history.push(demote);
    let mut gate = config.connect(NoTls).unwrap();
    let gate_pid = gate
        .query_one("SELECT pg_backend_pid()", &[])
        .unwrap()
        .get(0);
    let mut held = gate.transaction().unwrap();
    held.query_one(
        "SELECT id FROM tauminus_hub.vaults WHERE id=$1 FOR UPDATE",
        &[&&vault.0[..]],
    )
    .unwrap();
    let demotion = membership(pin, &history);
    let demotion_pid = blocked_receiver(&mut db, gate_pid);
    let pending_read = start(&filtered, &[]);
    blocked_receiver(&mut db, demotion_pid);
    held.commit().unwrap();
    ok(&demotion.wait_with_output().unwrap());
    refused(
        &pending_read.wait_with_output().unwrap(),
        "membership changed before this audit could be released",
    );
    refused(&invoke(&read, &[]), denied);

    // Even a filter matching the first entry cannot release a prefix of a corrupt history.
    db.execute(
        "UPDATE tauminus_hub.membership_batches SET history=set_byte(history, octet_length(history)-1,
         get_byte(history, octet_length(history)-1) # 1) WHERE vault=$1 AND first_sequence=(
         SELECT max(first_sequence) FROM tauminus_hub.membership_batches WHERE vault=$1)",
        &[&&vault.0[..]],
    )
    .unwrap();
    let corrupt = invoke(
        &["audit-vault", &vault_hex, &owner_hex, "--event", "create"],
        &[],
    );
    assert_eq!(corrupt.status.code(), Some(1));
    assert_eq!(corrupt.stdout.as_slice(), b"");
    assert_ne!(corrupt.stderr.as_slice(), b"");
    assert!(!String::from_utf8_lossy(&corrupt.stderr).contains("private-label"));
}

fn check_audit_device_scope(
    log: &mut Log,
    history: &mut Vec<Entry>,
    pin: Invite,
    owner: &DeviceKeys,
    reader: &DeviceKeys,
) {
    let vault_hex = hex(&log.vault().0);
    let reader_hex = hex(&reader.id().0);
    let denied = "only a current vault admin may read its membership audit";
    let second_device = DeviceKeys::generate(reader.card().user.clone()).unwrap();
    let reader_ring = Keyring::open(log, reader).unwrap();
    let added = log
        .add_device(reader, &reader_ring, second_device.card())
        .unwrap();
    let added_seq = added.seq;
    publish_change(log, history, pin, added);
    let device_id = hex(&second_device.id().0);
    let from_second = invoke(
        &[
            "audit-vault",
            &vault_hex,
            &device_id,
            "--event",
            "add-device",
        ],
        &[],
    );
    assert!(from_second.status.success());
    assert_eq!(
        from_second.stdout,
        format!("{added_seq}\tadd-device\t{reader_hex}\n").as_bytes()
    );
    assert_eq!(from_second.stderr.as_slice(), b"");
    let removed = log
        .remove_device(reader, &reader_ring, second_device.id(), &[])
        .unwrap();
    publish_change(log, history, pin, removed);
    refused(
        &invoke(&["audit-vault", &vault_hex, &device_id], &[]),
        denied,
    );

    let other = VaultId::random().unwrap();
    let (other_log, first) = Log::create(other, owner).unwrap();
    ok(&submit(other_log.invite(), &[first]));
    refused(
        &invoke(&["audit-vault", &hex(&other.0), &reader_hex], &[]),
        denied,
    );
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
