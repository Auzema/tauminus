// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use tauminus_team::{Role, SealedTeamLog, UserId, VaultId};

const HUB: HubConfig<'static> = HubConfig {
    base_url: "https://hub.invalid:8443/",
    audience: "test-hub",
    bearer: "synthetic-bearer",
    identity_pem: b"synthetic-identity",
    leaf_der: b"synthetic-leaf",
};
const ITEM: [u8; 16] = [0xda; 16];

fn device(name: &str) -> DeviceKeys {
    DeviceKeys::generate(UserId::new(name).unwrap()).unwrap()
}

fn member<'a>(log: &'a Log, device: &'a DeviceKeys, ring: &'a Keyring) -> Member<'a> {
    Member::new(log, device, ring, HUB.audience, HUB.leaf_der).unwrap()
}

fn envelope(request: &Value) -> Vec<u8> {
    STANDARD
        .decode(request["envelope"].as_str().unwrap())
        .unwrap()
}

#[test]
fn validates_origin_audience_and_credentials_without_disclosing_them() {
    assert_eq!(HUB.origin().unwrap().as_str(), HUB.base_url);
    for base_url in [
        "http://localhost",
        "https:hub.invalid",
        "https://hub.invalid/other/..",
        "https://@hub.invalid",
        "https://name:pass@hub.invalid",
        "https://hub.invalid/other",
        "https://hub.invalid/?query",
        "https://hub.invalid/#fragment",
        "https://hub.invalid\n",
    ] {
        assert!(HubConfig { base_url, ..HUB }.origin().is_err());
    }
    for audience in ["", " ", "test\nhub", &"x".repeat(4097)] {
        assert!(HubConfig { audience, ..HUB }.origin().is_err());
    }
    for bearer in ["", "a b", "a\rb", &"x".repeat(8193)] {
        assert!(HubConfig { bearer, ..HUB }.origin().is_err());
    }
    assert!(!format!("{HUB:?}").contains("synthetic"));
    let owner = device("owner");
    let (log, _) = Log::create(VaultId([1; 16]), &owner).unwrap();
    let ring = Keyring::open(&log, &owner).unwrap();
    let err = ItemClient::new(HUB, &log, &owner, &ring).unwrap_err();
    assert_eq!(err, ClientError::Configuration);
}

#[test]
fn proof_and_sealed_version_match_the_member_wire_format() {
    let owner = device("owner");
    let (log, _) = Log::create(VaultId([0xab; 16]), &owner).unwrap();
    let ring = Keyring::open(&log, &owner).unwrap();
    let writer = member(&log, &owner, &ring);
    let (path, version, put) = writer
        .put_request(
            ITEM,
            Upload::Item(KeyKind::Data),
            9,
            b"synthetic shared host",
        )
        .unwrap();
    assert_eq!(path, "/v1/items/put");
    let hash = digest(&SHA256, HUB.leaf_der);
    let binding =
        owner.bind_hub_certificate(HUB.audience, log.vault(), hash.as_ref().try_into().unwrap());
    let wire = envelope(&put);
    let sealed = SealedItem::from_bytes(&wire).unwrap();
    assert!(SealedTeamLog::from_bytes(&wire).is_err());
    assert_eq!(sealed.header.counter, 9);
    assert_eq!(version, sealed.digest());
    assert_eq!(
        put,
        json!({
            "vault": "ab".repeat(16), "device": hex(&owner.id().0), "binding": hex(&binding),
            "envelope": STANDARD.encode(sealed.to_bytes()),
        })
    );
    assert!(!put.to_string().contains("synthetic shared host"));
    assert_eq!(
        writer.use_request(KeyKind::Data, version).unwrap(),
        json!({
            "vault": "ab".repeat(16), "device": hex(&owner.id().0), "binding": hex(&binding),
            "version": hex(&version),
        })
    );
}

#[test]
fn team_log_upload_uses_the_signed_log_domain_and_member_wire_format() {
    let owner = device("owner");
    let (log, _) = Log::create(VaultId([1; 16]), &owner).unwrap();
    let ring = Keyring::open(&log, &owner).unwrap();
    let writer = member(&log, &owner, &ring);
    let recording = b"\xff\x00synthetic team recording\n";
    let (path, version, body) = writer
        .put_request(ITEM, Upload::TeamLog, 17, recording)
        .unwrap();
    assert_eq!(path, "/v1/team-logs/put");
    let wire = envelope(&body);
    let sealed = SealedTeamLog::from_bytes(&wire).unwrap();
    assert!(SealedItem::from_bytes(&wire).is_err());
    assert_eq!(sealed.header.item, ITEM);
    assert_eq!(sealed.header.kind, KeyKind::Data);
    assert_eq!(sealed.header.counter, 17);
    assert_eq!(sealed.header.writer, owner.id());
    assert_eq!(version, sealed.digest());
    sealed.verify_new_write(&log).unwrap();
    assert_eq!(sealed.open(&log, &ring).unwrap().as_slice(), recording);
    assert!(
        !wire
            .windows(recording.len())
            .any(|bytes| bytes == recording)
    );
    let mut expected = writer.proof.clone();
    let encoded = STANDARD.encode(sealed.to_bytes());
    assert!(encoded.ends_with('='));
    expected["envelope"] = Value::String(encoded);
    assert_eq!(body, expected);
}

#[test]
fn team_log_upload_limits_both_input_and_sealed_bytes() {
    let owner = device("owner");
    let (log, _) = Log::create(VaultId([1; 16]), &owner).unwrap();
    let ring = Keyring::open(&log, &owner).unwrap();
    let writer = member(&log, &owner, &ring);
    let overhead = seal_team_log(&log, &ring, &owner, ITEM, 1, b"")
        .unwrap()
        .to_bytes()
        .len();
    let max_plain = MAX_ENTRY - overhead;
    let bytes = vec![0; MAX_ENTRY + 1];
    let (_, _, body) = writer
        .put_request(ITEM, Upload::TeamLog, 2, &bytes[..max_plain])
        .unwrap();
    assert_eq!(envelope(&body).len(), MAX_ENTRY);
    for input in [&bytes[..=max_plain], &bytes[..]] {
        assert_eq!(
            writer
                .put_request(ITEM, Upload::TeamLog, 3, input)
                .unwrap_err(),
            ClientError::TooLarge
        );
    }
}

#[test]
fn rejects_substitution_and_invalid_signatures_even_with_the_requested_digest() {
    let owner = device("owner");
    let (log, _) = Log::create(VaultId([1; 16]), &owner).unwrap();
    let ring = Keyring::open(&log, &owner).unwrap();
    let writer = member(&log, &owner, &ring);
    let (_, version, put) = writer
        .put_request(ITEM, Upload::Item(KeyKind::Data), 1, b"test")
        .unwrap();
    let wire = envelope(&put);
    for (item, kind, hash) in [
        ([2; 16], KeyKind::Data, version),
        (ITEM, KeyKind::Secrets, version),
        (ITEM, KeyKind::Data, [0; 32]),
    ] {
        assert_eq!(
            writer.open(item, kind, hash, &wire).unwrap_err(),
            ClientError::InvalidResponse
        );
    }
    let mut altered = SealedItem::from_bytes(&wire).unwrap();
    altered.signature[0] ^= 1;
    assert_eq!(
        writer
            .open(ITEM, KeyKind::Data, altered.digest(), &altered.to_bytes())
            .unwrap_err(),
        ClientError::Team(TeamError::BadSignature)
    );
    let (other, _) = Log::create(VaultId([2; 16]), &owner).unwrap();
    assert!(Member::new(&other, &owner, &ring, HUB.audience, HUB.leaf_der).is_err());
    let other_ring = Keyring::open(&other, &owner).unwrap();
    assert!(
        member(&other, &owner, &other_ring)
            .open(ITEM, KeyKind::Data, version, &wire)
            .is_err()
    );
}

#[test]
fn a_use_grant_is_separate_from_credentials_and_revocation_stops_new_requests() {
    const SECRET: [u8; 16] = [0xce; 16];
    let owner = device("owner");
    let reader = device("reader");
    let (mut log, first) = Log::create(VaultId([1; 16]), &owner).unwrap();
    let keys = Keyring::open(&log, &owner).unwrap();
    let add = log
        .add_member(&owner, &keys, reader.card(), Role::Use, false)
        .unwrap();
    log.extend([&add]).unwrap();
    let writer = member(&log, &owner, &keys);
    let (_, data, host) = writer
        .put_request(ITEM, Upload::Item(KeyKind::Data), 1, b"shared host")
        .unwrap();
    let (_, secret, credential) = writer
        .put_request(
            SECRET,
            Upload::Item(KeyKind::Secrets),
            2,
            b"synthetic secret",
        )
        .unwrap();
    let mut pinned = Log::join(&log.invite(), [&first, &add]).unwrap();
    let ring = Keyring::open(&pinned, &reader).unwrap();
    let user = member(&pinned, &reader, &ring);
    assert!(user.use_request(KeyKind::Data, data).is_ok());
    assert_eq!(
        user.open(ITEM, KeyKind::Data, data, &envelope(&host))
            .unwrap()
            .as_slice(),
        b"shared host"
    );
    for upload in [Upload::Item(KeyKind::Data), Upload::TeamLog] {
        assert!(matches!(
            user.put_request(ITEM, upload, 3, b"edit"),
            Err(ClientError::Team(TeamError::NotAllowed(_)))
        ));
    }
    assert!(user.use_request(KeyKind::Secrets, secret).is_err());
    assert!(
        user.open(SECRET, KeyKind::Data, secret, &envelope(&credential))
            .is_err()
    );

    let grant = log
        .set_access(&owner, &keys, &reader.card().user, (Role::Use, true), &[])
        .unwrap();
    log.extend([&grant]).unwrap();
    pinned.extend([&grant]).unwrap();
    let unlocked = Keyring::open(&pinned, &reader).unwrap();
    let user = member(&pinned, &reader, &unlocked);
    assert!(user.use_request(KeyKind::Secrets, secret).is_ok());
    assert_eq!(
        user.open(SECRET, KeyKind::Secrets, secret, &envelope(&credential))
            .unwrap()
            .as_slice(),
        b"synthetic secret"
    );

    let revoke = log
        .set_access(&owner, &keys, &reader.card().user, (Role::Use, false), &[])
        .unwrap();
    log.extend([&revoke]).unwrap();
    pinned.extend([&revoke]).unwrap();
    let restricted = member(&pinned, &reader, &unlocked);
    assert!(restricted.use_request(KeyKind::Data, data).is_ok());
    assert!(restricted.use_request(KeyKind::Secrets, secret).is_err());

    let keys = Keyring::open(&log, &owner).unwrap();
    let removal = log
        .remove_member(&owner, &keys, &reader.card().user, &[])
        .unwrap();
    pinned.extend([&removal]).unwrap();
    let removed = member(&pinned, &reader, &unlocked);
    assert!(removed.use_request(KeyKind::Data, data).is_err());
    assert!(removed.use_request(KeyKind::Secrets, secret).is_err());
}

#[test]
fn accepts_only_the_exact_status_and_a_bounded_body() {
    fn reply(status: u16, body: Vec<u8>) -> Response {
        hyper::Response::builder()
            .status(status)
            .body(body)
            .unwrap()
            .into()
    }
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(async {
            let ok = StatusCode::OK;
            let empty = StatusCode::NO_CONTENT;
            assert_eq!(
                read_response(reply(204, vec![]), empty)
                    .await
                    .unwrap()
                    .as_slice(),
                b""
            );
            assert_eq!(read_response(reply(200, vec![1]), ok).await.unwrap(), [1]);
            for (code, expected) in [(200, empty), (201, empty), (204, ok), (307, ok), (403, ok)] {
                let err = read_response(reply(code, b"sensitive response".to_vec()), expected)
                    .await
                    .unwrap_err();
                assert_eq!(err, ClientError::Status(code));
            }
            assert_eq!(
                read_response(reply(204, vec![1]), empty).await.unwrap_err(),
                ClientError::InvalidResponse
            );
            assert_eq!(
                read_response(reply(200, vec![0; MAX_ENTRY + 1]), ok)
                    .await
                    .unwrap_err(),
                ClientError::TooLarge
            );
        });
}
