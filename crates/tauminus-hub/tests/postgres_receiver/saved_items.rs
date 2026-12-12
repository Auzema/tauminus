// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{member_requests::client as fixture, *};
use std::{
    fs,
    io::{BufRead as _, BufReader},
    path::Path,
};
use zeroize::Zeroizing;

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.wait();
    }
}

fn member(dir: &Path, who: &str, seed: u8) -> DeviceKeys {
    let pair = [seed; 64];
    fs::write(dir.join(format!("{who}.device")), pair).unwrap();
    let mut identity = fs::read(dir.join(format!("{who}.pem"))).unwrap();
    identity.extend(fs::read(dir.join(format!("{who}.key"))).unwrap());
    fs::write(dir.join(format!("{who}.identity")), identity).unwrap();
    fs::write(dir.join(format!("{who}.token")), who).unwrap();
    DeviceKeys::from_secrets(
        UserId::new(who).unwrap(),
        &[seed; 32],
        Zeroizing::new([seed; 32]),
    )
}

struct Member<'a> {
    dir: &'a Path,
    url: &'a str,
    who: &'a str,
}

impl Member<'_> {
    fn invoke(&self, log: &Log, args: &[&str], data: &[u8]) -> Output {
        let pin = log.invite();
        let path = |ext: &str| self.dir.join(format!("{}.{ext}", self.who));
        let mut child = Command::new(env!("CARGO_BIN_EXE_tauminus-hub"))
            .current_dir(self.dir)
            .arg("member")
            .args(args)
            .env("TAUMINUS_MEMBER_URL", self.url)
            .env("TAUMINUS_MEMBER_AUDIENCE", "tauminus-test")
            .env("TAUMINUS_MEMBER_CA", self.dir.join("ca.pem"))
            .env("TAUMINUS_MEMBER_IDENTITY", path("identity"))
            .env("TAUMINUS_MEMBER_TOKEN", path("token"))
            .env("TAUMINUS_MEMBER_SUBJECT", self.who)
            .env("TAUMINUS_MEMBER_DEVICE", path("device"))
            .env("TAUMINUS_MEMBER_FIRST", hex(&pin.first))
            .env("TAUMINUS_MEMBER_HEAD", hex(&pin.head))
            .env("TAUMINUS_MEMBER_SEQUENCE", pin.seq.to_string())
            .env("TAUMINUS_MEMBER_MEMBERSHIP", self.dir.join("history"))
            .env_remove("TAUMINUS_HUB_PGHOST")
            .env_remove("TAUMINUS_HUB_PGPASSWORD")
            .env_remove("TAUMINUS_HUB_PGDATABASE")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(data).unwrap();
        child.wait_with_output().unwrap()
    }
}

fn success(output: Output) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(output.stderr.as_slice(), b"");
    output.stdout
}

fn denied(output: &Output) {
    assert!(!output.status.success());
    assert_eq!(output.stdout.as_slice(), b"");
    assert!(!String::from_utf8_lossy(&output.stderr).contains("fixture-private"));
}

const HOST:&[u8]=br#"{"version":1,"groups":[{"id":"lab","name":"Lab","parent":null,"port":2222}],
"hosts":[{"id":"one","label":"A, B","address":"fixture-private.example","protocol":"ssh","group":"lab","port":null},
{"id":"two","label":"C","address":"unselected.example","protocol":"ssh","group":null,"port":null}]}"#;
const SETTING: &[u8] =
    br#"{"version":1,"app":{"terminal.size":17,"terminal.font":"Consolas"},"hosts":{}}"#;
const SNIPPET: &[u8] =
    br#"{"version":1,"snippet":{"name":"Greeting","folder":"Lab","body":"echo fixture-private"}}"#;
const ATTACHMENT: &[u8] = b"fixture-private-attachment\x00\xff";

struct Shared<'a> {
    kind: &'a str,
    item: String,
    version: String,
    credential: String,
}

impl Member<'_> {
    fn publish(&self, log: &Log, args: &[&str], document: &[u8]) -> (String, String) {
        let receipt = String::from_utf8(success(self.invoke(log, args, document))).unwrap();
        let (id, version) = receipt.trim_end().split_once(' ').unwrap();
        assert_eq!(id.len(), 32);
        assert_eq!(version.len(), 64);
        assert!(
            id.bytes()
                .chain(version.bytes())
                .all(|b| b.is_ascii_hexdigit())
        );
        (id.to_owned(), version.to_owned())
    }

    fn share<'a>(&self, log: &Log, args: &[&'a str], document: &[u8]) -> Shared<'a> {
        let (item, version) = self.publish(log, args, document);
        let digest = String::from_utf8(success(self.invoke(
            log,
            &["attach", &item, &version],
            ATTACHMENT,
        )))
        .unwrap();
        let credential = digest.trim().to_owned();
        assert_eq!(credential.len(), 64);
        Shared {
            kind: args[1],
            item,
            version,
            credential,
        }
    }
    fn receive(&self, log: &Log, data: &Shared<'_>, path: &str) -> Output {
        self.invoke(
            log,
            &["receive", data.kind, &data.item, &data.version, path],
            &[],
        )
    }
    fn credential(&self, log: &Log, data: &Shared<'_>, path: &str) -> Output {
        self.invoke(
            log,
            &[
                "receive-credential",
                &data.item,
                &data.version,
                &data.credential,
                path,
            ],
            &[],
        )
    }
}

pub(super) fn prepare_owner(dir: &Path) -> DeviceKeys {
    assert!(fixture(dir, "prepare").status().unwrap().success());
    member(dir, "owner", 51)
}

pub(super) fn share_after_extension(
    dir: &Path,
    db: &mut Client,
    admin: &DeviceKeys,
    log: &Log,
    entries: &[Entry],
) {
    use tauminus_hub::saved::{Selection, encode};
    fs::write(dir.join("history"), framed_membership(entries)).unwrap();
    let (_server, url) = serve(dir);
    let sender = Member {
        dir,
        url: url.trim(),
        who: "owner",
    };
    let (id, version) = sender.publish(log, &["share", "host", "one"], HOST);
    let rows = stored(db, log.vault());
    assert_eq!(rows.len(), 2);
    let item = rows
        .iter()
        .map(|wire| tauminus_team::SealedItem::from_bytes(wire).unwrap())
        .find(|item| hex(&item.digest()) == version)
        .unwrap();
    assert_eq!(hex(&item.header.item), id);
    assert_eq!((item.header.seq, item.header.head), log.head());
    assert_eq!(item.header.writer, admin.id());
    let ring = Keyring::open(log, admin).unwrap();
    assert_eq!(
        item.open(log, &ring).unwrap().as_slice(),
        encode(Selection::Host("one"), HOST).unwrap().as_slice()
    );
}

fn check_contents(dir: &Path) {
    let csv = fs::read_to_string(dir.join("host")).unwrap();
    let rows = tauminus_import::csv::hosts(&csv);
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert!(row.problem.is_none() && row.user.is_none());
    assert_eq!(row.alias, "A, B");
    assert_eq!(row.hostname, "fixture-private.example");
    assert_eq!(row.port, Some(2222));
    let doc = |name: &str| {
        serde_json::from_slice::<serde_json::Value>(&fs::read(dir.join(name)).unwrap()).unwrap()
    };
    assert_eq!(
        doc("setting"),
        serde_json::json!({"version":1,"app":{"terminal.size":17},"hosts":{}})
    );
    assert_eq!(
        doc("snippet"),
        serde_json::json!({"name":"Greeting","folder":"Lab","body":"echo fixture-private"})
    );
}

fn serve(dir: &Path) -> (Server, String) {
    let mut server = Server(
        fixture(dir, "saved")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut url = String::new();
    BufReader::new(server.0.stdout.take().unwrap())
        .read_line(&mut url)
        .unwrap();
    assert!(url.starts_with("https://127.0.0.1:"));
    (server, url)
}

#[test]
#[ignore = "requires isolated PostgreSQL, Python 3, and OpenSSL (ci/hub-postgres.sh)"]
fn saved_items_recheck_the_member_and_credential_grants() {
    let config = database_config();
    ok(&invoke(&["init-db"], &[]));
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    assert!(fixture(dir, "prepare").status().unwrap().success());
    let owner = member(dir, "owner", 31);
    let reader = member(dir, "reader", 43);
    let vault = VaultId::random().unwrap();
    let (mut log, first) = Log::create(vault, &owner).unwrap();
    let mut entries = vec![first];
    let ring = Keyring::open(&log, &owner).unwrap();
    let invite = log.invite();
    let join = log
        .add_member(&owner, &ring, reader.card(), Role::Use, false)
        .unwrap();
    publish_change(&mut log, &mut entries, invite, join);
    fs::write(dir.join("history"), framed_membership(&entries)).unwrap();
    let (_server, url) = serve(dir);
    let url = url.trim();
    let sender = Member {
        dir,
        url,
        who: "owner",
    };
    let recipient = Member {
        dir,
        url,
        who: "reader",
    };

    let items = [
        sender.share(&log, &["share", "host", "one"], HOST),
        sender.share(&log, &["share", "setting", "terminal.size"], SETTING),
        sender.share(&log, &["share", "snippet"], SNIPPET),
    ];
    check_storage(&mut config.connect(NoTls).unwrap(), vault);
    for data in &items {
        ok(&recipient.receive(&log, data, data.kind));
        denied(&recipient.credential(&log, data, "denied"));
        assert!(!dir.join("denied").exists());
    }
    check_contents(dir);
    let invite = log.invite();
    let grant = log
        .set_access(&owner, &ring, &reader.card().user, (Role::Use, true), &[])
        .unwrap();
    publish_change(&mut log, &mut entries, invite, grant);
    fs::write(dir.join("history"), framed_membership(&entries)).unwrap();
    for data in &items {
        let name = format!("{}.attachment", data.kind);
        ok(&recipient.credential(&log, data, &name));
        assert_eq!(fs::read(dir.join(name)).unwrap(), ATTACHMENT);
    }
    let host = &items[0];
    let wrong = recipient.invoke(
        &log,
        &[
            "receive-credential",
            &host.item,
            &items[1].version,
            &host.credential,
            "wrong",
        ],
        &[],
    );
    denied(&wrong);
    assert!(!dir.join("wrong").exists());
    denied(&recipient.receive(&log, &items[1], "host"));
    check_contents(dir);

    // Keep the reader's trusted local log and keys stale throughout both cuts.
    let stale = log.clone();
    let invite = log.invite();
    let downgrade = log
        .set_access(&owner, &ring, &reader.card().user, (Role::Use, false), &[])
        .unwrap();
    publish_change(&mut log, &mut entries, invite, downgrade);
    refused(
        &recipient.credential(&stale, host, "denied"),
        "unexpected Hub status (HTTP 403)",
    );
    ok(&recipient.receive(&stale, host, "still-allowed"));
    let ring = Keyring::open(&log, &owner).unwrap();
    let invite = log.invite();
    let removal = log
        .remove_member(&owner, &ring, &reader.card().user, &[])
        .unwrap();
    publish_change(&mut log, &mut entries, invite, removal);
    for data in &items {
        refused(
            &recipient.receive(&stale, data, "denied"),
            "unexpected Hub status (HTTP 403)",
        );
    }
    assert!(!dir.join("denied").exists());
    check_contents(dir);
}

fn check_storage(db: &mut Client, vault: VaultId) {
    let rows = stored(db, vault);
    assert_eq!(rows.len(), 6);
    let mut secrets = 0;
    for envelope in rows {
        let item = tauminus_team::SealedItem::from_bytes(&envelope).unwrap();
        secrets += usize::from(item.header.kind == KeyKind::Secrets);
        for marker in [
            b"fixture-private".as_slice(),
            b"terminal.size",
            b"unselected.example",
        ] {
            assert!(!envelope.windows(marker.len()).any(|w| w == marker));
        }
    }
    assert_eq!(secrets, 3);
}

#[test]
#[ignore = "requires isolated PostgreSQL, Python 3, and OpenSSL (ci/hub-postgres.sh)"]
fn three_member_receipts_match_their_sealed_rows() {
    use ring::digest::{SHA256, digest};
    use tauminus_hub::saved::{self, Kind};
    use tauminus_team::{SealedItem, SealedTeamLog};

    let config = database_config();
    ok(&invoke(&["init-db"], &[]));
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    assert!(fixture(dir, "prepare").status().unwrap().success());
    let owner = member(dir, "owner", 67);
    let vault = VaultId::random().unwrap();
    let (log, first) = Log::create(vault, &owner).unwrap();
    let entries = [first];
    ok(&submit(log.invite(), &entries));
    fs::write(dir.join("history"), framed_membership(&entries)).unwrap();
    let (_server, url) = serve(dir);
    let sender = Member {
        dir,
        url: url.trim(),
        who: "owner",
    };

    let (host, item_version) = sender.publish(&log, &["share", "host", "one"], HOST);
    let terminal = b"synthetic-terminal-output\r\n";
    let transcript = br#"{"message":"synthetic-agent-transcript"}"#;
    let recordings = [terminal.as_slice(), transcript.as_slice()].map(|body| {
        let (id, version) = sender.publish(&log, &["share-log"], body);
        (id, version, body)
    });

    let mut db = config.connect(NoTls).unwrap();
    let key = &&vault.0[..];
    let items = stored(&mut db, vault);
    assert_eq!(items.len(), 1);
    let item = SealedItem::from_bytes(&items[0]).unwrap();
    assert_eq!(hex(&item.header.item), host);
    assert_eq!(hex(digest(&SHA256, &items[0]).as_ref()), item_version);
    verify_share_events(
        &mut db,
        vault,
        &owner,
        &items[0],
        (&host, &item_version),
        &recordings,
    );
    let ring = Keyring::open(&log, &owner).unwrap();
    let opened = item.open(&log, &ring).unwrap();
    let csv = saved::decode(Kind::Host, &opened).unwrap();
    assert!(
        std::str::from_utf8(&csv)
            .unwrap()
            .contains("fixture-private.example")
    );
    let rows = db.query(
        "SELECT encode(digest,'hex'),envelope FROM tauminus_hub.team_log_versions WHERE vault=$1",
        &[key],
    ).unwrap();
    assert_eq!(rows.len(), 2);
    for (id, version, body) in recordings {
        let row = rows
            .iter()
            .find(|r| r.get::<_, &str>(0) == version)
            .unwrap();
        let wire = row.get::<_, &[u8]>(1);
        assert_eq!(hex(digest(&SHA256, wire).as_ref()), version);
        let record = SealedTeamLog::from_bytes(wire).unwrap();
        assert_eq!(hex(&record.header.item), id);
        assert_eq!(record.open(&log, &ring).unwrap().as_slice(), body);
        for marker in [
            b"fixture-private".as_slice(),
            b"synthetic-terminal",
            b"synthetic-agent",
        ] {
            for bytes in [wire, items[0].as_slice()] {
                assert!(!bytes.windows(marker.len()).any(|part| part == marker));
            }
        }
    }
    // Uploading a recording never grants permission to read or export it.
    assert!(
        db.query_opt(
            "SELECT 1 FROM tauminus_hub.team_log_access WHERE vault=$1",
            &[key]
        )
        .unwrap()
        .is_none()
    );
}

fn verify_share_events(
    db: &mut Client,
    vault: VaultId,
    owner: &DeviceKeys,
    first: &[u8],
    (host, item_version): (&str, &str),
    recordings: &[(String, String, &[u8])],
) {
    // Replay the exact member upload through the operator transport.
    ok(&invoke(&["put-item"], first));
    let actor = hex(&owner.id().0);
    let key = &&vault.0[..];
    let vault_hex = hex(&vault.0);
    let mut audit = vec!["audit-vault", &vault_hex, &actor, "--event", "share"];
    let mut expected = format!("1\tshare\t{actor}\t{host}\t{item_version}\t0\n");
    for (index, (id, version, _)) in recordings.iter().enumerate() {
        use std::fmt::Write as _;
        let wire: Vec<u8> = db.query_one(
            "SELECT envelope FROM tauminus_hub.team_log_versions WHERE vault=$1 AND encode(digest,'hex')=$2",
            &[key,version],
        ).unwrap().get(0);
        ok(&invoke(&["put-team-log"], &wire));
        writeln!(
            expected,
            "{}\tshare\t{actor}\t{id}\t{version}\t0",
            index + 2
        )
        .unwrap();
    }
    assert_eq!(success(invoke(&audit, &[])), expected.as_bytes());
    let outsider = hex(&device("not-an-admin").id().0);
    refused(
        &invoke(
            &["audit-vault", &vault_hex, &outsider, "--event", "share"],
            &[],
        ),
        "only a current vault admin may read its membership audit",
    );
    audit.extend(["--after", "3"]);
    ok(&invoke(&audit, &[]));
}
