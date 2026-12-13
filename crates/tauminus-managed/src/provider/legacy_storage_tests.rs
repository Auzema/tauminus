// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{INSTANCE, fixture};
use crate::{Fault, Reply, Request, Service, Status};
use rusqlite::{Connection, params};
use serde_json::json;
use std::fs;

fn seed_legacy_ledger(dir: &std::path::Path) -> crate::Record {
    let db_dir = dir.join("ledger");
    let (operator, record) = fixture(dir);
    drop(Service::open(&db_dir, "operator", operator).unwrap());
    let sql = Connection::open(db_dir.join("managed.sqlite3")).unwrap();
    // Original schema and provider JSON, with an attempted launch and known VM.
    let expires = u32::try_from(record.expires).unwrap();
    let insert = "INSERT INTO leases(id,checkout,expires,ttl,instance,provider,attempted)
                  VALUES(?,?,?,1,?,?,1)";
    sql.execute(
        insert,
        params![
            record.id,
            record.checkout,
            expires,
            INSTANCE,
            record.configuration
        ],
    )
    .unwrap();
    for i in 0..crate::MAX_PER_ACCOUNT - 1 {
        sql.execute(
            insert,
            params![
                format!("{i:032x}"),
                format!("{i:064x}"),
                expires + 86_400,
                INSTANCE,
                record.configuration
            ],
        )
        .unwrap();
    }
    drop(sql);
    record
}

#[tokio::test]
async fn persisted_lease_holds_capacity_until_its_tagged_volumes_are_gone() {
    for terminated in [true, false] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let record = seed_legacy_ledger(dir);
        let db_dir = dir.join("ledger");
        let now = record.expires + 3600;
        let (operator, _) = fixture(dir);
        let mut service = Service::open(&db_dir, "operator", operator).unwrap();
        let inactive = if terminated {
            json!({"Reservations":[{"OwnerId":"111122223333","Instances":[{
                "ClientToken":record.id,"InstanceId":INSTANCE,"State":{"Name":"terminated"}
            }]}]})
        } else {
            json!({"Reservations":[]})
        };
        fs::write(dir.join("token-inventory.json"), inactive.to_string()).unwrap();
        fs::write(dir.join("lease-token"), &record.id).unwrap();
        fs::write(dir.join("unrelated-volume"), "customer data").unwrap();
        let retained = json!({"Volumes":[{"VolumeId":"vol-00000000000000001","State":"available",
            "Tags":[{"Key":"tauminus:launch","Value":record.id}]}]});
        let volumes = dir.join("volume-inventory.json");
        for reply in [
            None,
            Some(json!({"NextToken":"more","Volumes":[]})),
            Some(json!({})),
            Some(retained),
        ] {
            if let Some(reply) = reply {
                fs::write(&volumes, reply.to_string()).unwrap();
            }
            let Reply::Inventory { leases } = service.handle(Request::List, now).await.unwrap()
            else {
                panic!("expected inventory")
            };
            assert_eq!(
                leases
                    .iter()
                    .find(|lease| lease.lease_id == record.id)
                    .unwrap()
                    .status,
                Status::Unverified
            );
            assert_eq!(service.reap(now).await, Err(Fault::Unavailable));
            assert_eq!(service.reap(now + 601).await, Err(Fault::Unavailable));
            assert!(matches!(
                service
                    .handle(
                        Request::Create {
                            operator_id: None,
                            checkout_id: "ef".repeat(32),
                            approval_id: "ef".repeat(16),
                            approved_at: now,
                            ttl_hours: 1,
                        },
                        now
                    )
                    .await,
                Err(Fault::Conflict)
            ));
        }
        drop(service);
        let (operator, _) = fixture(dir);
        let mut service = Service::open(&db_dir, "operator", operator).unwrap();
        assert_eq!(service.reap(now + 1202).await, Err(Fault::Unavailable));
        // The operator removes the lease-tagged disk. The next complete filtered
        // inventory is empty even though an unrelated volume remains in the account.
        fs::write(volumes, r#"{"Volumes":[]}"#).unwrap();
        service.reap(now + 1203).await.unwrap();
        service.reap(now + 1804).await.unwrap();
        let Reply::Inventory { leases } = service.handle(Request::List, now + 1805).await.unwrap()
        else {
            panic!("expected inventory")
        };
        assert!(leases.iter().all(|lease| lease.lease_id != record.id));
        assert_eq!(leases.len(), (crate::MAX_PER_ACCOUNT - 1) as usize);
        let filters = fs::read_to_string(dir.join("volume-filters")).unwrap();
        assert!(
            filters
                .lines()
                .all(|f| f == format!("Name=tag:tauminus:launch,Values={}", record.id))
        );
        assert_eq!(
            fs::read_to_string(dir.join("unrelated-volume")).unwrap(),
            "customer data"
        );
        let operations = fs::read_to_string(dir.join("operations")).unwrap();
        assert!(operations.lines().all(|op| matches!(
            op,
            "sts get-caller-identity" | "ec2 describe-instances" | "ec2 describe-volumes"
        )));
    }
}
