// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    path::Path,
};
use tauminus_team::seal_team_log;

pub(super) fn client(dir: &Path, mode: &str) -> Command {
    let mut command = Command::new(if cfg!(windows) { "python" } else { "python3" });
    command
        .env_remove("TAUMINUS_HUB_REQUIRED_ACR")
        .env_remove("TAUMINUS_HUB_REQUIRED_AMR")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/member_requests.py"
        ))
        .arg(mode)
        .arg(dir)
        .arg(env!("CARGO_BIN_EXE_tauminus-hub"));
    command
}
fn proof(dir: &Path, name: &str, vault: VaultId, device: &DeviceKeys) -> Value {
    let der = std::fs::read(dir.join(format!("{name}.der"))).unwrap();
    let hash = digest(&SHA256, &der);
    let signature =
        device.bind_hub_certificate("tauminus-test", vault, hash.as_ref().try_into().unwrap());
    json!({"vault":hex(&vault.0),"device":hex(&device.id().0),"binding":hex(&signature)})
}

fn request_fixtures(dir: &Path, log: &Log, owner: &DeviceKeys, reader: &DeviceKeys) -> Value {
    let keys = Keyring::open(log, owner).unwrap();
    let seal = |kind, id: u8, plain: &[u8]| {
        let item = seal_item(log, &keys, owner, [id; 16], kind, u64::from(id), plain).unwrap();
        json!({"envelope": STANDARD.encode(item.to_bytes()), "version": hex(&item.digest())})
    };
    let (other, _) = Log::create(VaultId::random().unwrap(), owner).unwrap();
    let other_keys = Keyring::open(&other, owner).unwrap();
    // Exercise the larger upload limit and require Base64 padding.
    let recording = seal_team_log(log, &keys, owner, [7; 16], 1, &[b't'; 8193]).unwrap();
    let selected = seal_team_log(log, &keys, owner, [8; 16], 3, b"selected").unwrap();
    let mut binding = b"tauminus-team/recording-note/1".to_vec();
    binding.extend(selected.digest());
    let id = digest(&SHA256, &binding).as_ref()[..16].try_into().unwrap();
    let note = seal_team_log(log, &keys, owner, id, 4, b"private note").unwrap();
    let foreign_log = seal_team_log(&other, &other_keys, owner, [7; 16], 2, b"other").unwrap();
    let foreign = seal_item(
        &other,
        &other_keys,
        owner,
        [1; 16],
        KeyKind::Data,
        1,
        b"other",
    )
    .unwrap();
    json!({
        "owner": proof(dir, "owner", log.vault(), owner),
        "reader": proof(dir, "reader", log.vault(), reader),
        "membership_sequence": log.head().0,
        "version": hex(&recording.digest()),
        "selected": hex(&selected.digest()),
        "selected_wire": STANDARD.encode(selected.to_bytes()),
        "note": STANDARD.encode(note.to_bytes()),
        "envelope": STANDARD.encode(recording.to_bytes()),
        "foreign_log": STANDARD.encode(foreign_log.to_bytes()),
        "items": {
            "data": seal(KeyKind::Data, 2, &[b'x'; 8192]),
            "secret": seal(KeyKind::Secrets, 3, b"synthetic credential"),
            "foreign": STANDARD.encode(foreign.to_bytes()),
        },
    })
}

fn queue_export_behind_downgrade(
    db: &mut Client,
    vault: VaultId,
    input: &mut std::process::ChildStdin,
) {
    let mut observer = database_config().connect(NoTls).unwrap();
    let (gate, pid) = gate_vault(db, vault);
    writeln!(input, "start downgrade").unwrap();
    let setter = blocked_receiver(&mut observer, pid);
    writeln!(input, "queue export").unwrap();
    blocked_receiver(&mut observer, setter);
    gate.commit().unwrap();
}

fn exercise_admin_demotion(
    db: &mut Client,
    log: &mut Log,
    owner: &DeviceKeys,
    reader: &DeviceKeys,
    input: &mut std::process::ChildStdin,
    output: &mut impl BufRead,
) {
    let keys = Keyring::open(log, owner).unwrap();
    let subject = &reader.card().user;
    let promote = log
        .set_access(owner, &keys, subject, (Role::Admin, true), &[])
        .unwrap();
    ok(&submit(log.invite(), std::slice::from_ref(&promote)));
    log.extend([&promote]).unwrap();
    writeln!(input, "promoted").unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), "demote");

    let demote = log
        .set_access(owner, &keys, subject, (Role::View, false), &[])
        .unwrap();
    let mut observer = database_config().connect(NoTls).unwrap();
    let (gate, pid) = gate_vault(db, log.vault());
    let writer = membership(log.invite(), std::slice::from_ref(&demote));
    let demotion_pid = blocked_receiver(&mut observer, pid);
    writeln!(input, "queue grant").unwrap();
    blocked_receiver(&mut observer, demotion_pid);
    gate.commit().unwrap();
    ok(&writer.wait_with_output().unwrap());
    log.extend([&demote]).unwrap();
}

fn exercise_item_grants(
    db: &mut Client,
    log: &mut Log,
    owner: &DeviceKeys,
    reader: &DeviceKeys,
    input: &mut std::process::ChildStdin,
    output: &mut impl BufRead,
) {
    let keys = Keyring::open(log, owner).unwrap();
    let subject = &reader.card().user;
    for (step, credentials) in [("grant use", false), ("grant credentials", true)] {
        let mut line = String::new();
        output.read_line(&mut line).unwrap();
        assert_eq!(line.trim_end(), step);
        let grant = log
            .set_access(owner, &keys, subject, (Role::Use, credentials), &[])
            .unwrap();
        ok(&submit(log.invite(), std::slice::from_ref(&grant)));
        log.extend([&grant]).unwrap();
        writeln!(input, "{step}").unwrap();
    }
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), "remove member");
    let removal = log.remove_member(owner, &keys, subject, &[]).unwrap();
    let mut observer = database_config().connect(NoTls).unwrap();
    let (gate, pid) = gate_vault(db, log.vault());
    let writer = membership(log.invite(), &[removal]);
    let removal_pid = blocked_receiver(&mut observer, pid);
    writeln!(input, "remove member").unwrap();
    blocked_receiver(&mut observer, removal_pid);
    gate.commit().unwrap();
    ok(&writer.wait_with_output().unwrap());
}

#[test]
#[ignore = "requires isolated PostgreSQL, Python 3, and OpenSSL (ci/hub-postgres.sh)"]
fn signed_in_members_use_enrolled_devices_for_each_log_request() {
    let mut db = database_config().connect(NoTls).unwrap();
    ok(&invoke(&["init-db"], &[]));
    let dir = tempfile::tempdir().unwrap();
    assert!(client(dir.path(), "prepare").status().unwrap().success());
    let owner = device("owner");
    let reader = device("reader");
    let vault = VaultId::random().unwrap();
    let (mut log, first) = Log::create(vault, &owner).unwrap();
    let keys = Keyring::open(&log, &owner).unwrap();
    let pin = log.invite();
    let add = log
        .add_member(&owner, &keys, reader.card(), Role::View, false)
        .unwrap();
    log.extend([&add]).unwrap();
    ok(&submit(pin, &[first, add]));
    // An older installation has the signed history but no eligibility index.
    db.execute(
        "DELETE FROM tauminus_hub.member_devices WHERE vault=$1",
        &[&&vault.0[..]],
    )
    .unwrap();
    db.execute(
        "UPDATE tauminus_hub.vaults SET member_devices_head=NULL WHERE id=$1",
        &[&&vault.0[..]],
    )
    .unwrap();
    ok(&invoke(&["init-db"], &[]));
    let indexed: i64 = db
        .query_one(
            "SELECT count(*) FROM tauminus_hub.member_devices WHERE vault=$1",
            &[&&vault.0[..]],
        )
        .unwrap()
        .get(0);
    assert_eq!(indexed, 2);
    let inputs = request_fixtures(dir.path(), &log, &owner, &reader);
    let mut sign_in = client(dir.path(), "signin")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(sign_in.stdin.take().unwrap(), "{inputs}").unwrap();
    assert!(sign_in.wait().unwrap().success());

    let mut child = client(dir.path(), "exercise")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    writeln!(input, "{inputs}").unwrap();
    let mut line = String::new();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), "queue request");
    let (mut gate, pid) = gate_vault(&mut db, vault);
    writeln!(input, "queue request").unwrap();
    blocked_receiver(&mut database_config().connect(NoTls).unwrap(), pid);
    gate.query_one("SELECT pg_sleep(4)", &[]).unwrap();
    gate.commit().unwrap();
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), "queue export downgrade");
    queue_export_behind_downgrade(&mut db, vault, &mut input);
    line.clear();
    output.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), "promote");
    exercise_admin_demotion(&mut db, &mut log, &owner, &reader, &mut input, &mut output);
    exercise_item_grants(&mut db, &mut log, &owner, &reader, &mut input, &mut output);
    drop(input);
    assert!(child.wait().unwrap().success());
    assert_eq!(stored(&mut db, vault).len(), 2);
    assert!(
        db.query_opt(
            "SELECT 1 FROM tauminus_hub.team_log_notes WHERE vault=$1",
            &[&&vault.0[..]]
        )
        .unwrap()
        .is_none()
    );
    let recording = db
        .query_one(
            "SELECT envelope FROM tauminus_hub.team_log_versions WHERE vault=$1",
            &[&&vault.0[..]],
        )
        .unwrap();
    assert_eq!(
        STANDARD.encode(recording.get::<_, &[u8]>(0)),
        inputs["envelope"]
    );
}
