// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use serde_json::json;
use std::{os::unix::fs::PermissionsExt as _, time::Duration};
use tauminus_cloud::managed::{Reply, Request};

#[tokio::test]
async fn an_empty_post_purge_ledger_does_not_hide_a_historical_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let directory = root.join("ledger");
    let template: Template = serde_json::from_value(json!({
        "profile":"historical","account":"111122223333","region":"eu-west-1",
        "imageId":"ami-01234567","instanceType":"t3.micro","subnetId":"subnet-01234567",
        "securityGroupId":"sg-01234567","keyName":"fixture"
    }))
    .unwrap();
    let mut service =
        Service::open(&directory, "customer", OperatorEc2::new(&template).unwrap()).unwrap();
    let token = "ab".repeat(16);
    let db = rusqlite::Connection::open(directory.join("managed.sqlite3")).unwrap();
    db.execute(
        "INSERT INTO leases(id,checkout,expires,ttl,provider,attempted) VALUES(?,?,1,1,?,1)",
        rusqlite::params![
            token,
            "cd".repeat(32),
            serde_json::to_string(&template).unwrap()
        ],
    )
    .unwrap();
    assert_eq!(
        db.execute("DELETE FROM leases WHERE id=?", [&token])
            .unwrap(),
        1
    );
    let empty = Reply::Inventory { leases: Vec::new() };
    assert_eq!(service.handle(Request::List, 100).await.unwrap(), empty);
    let retained = "vol-00000000000000001";
    let unrelated = "vol-00000000000000002";
    let catalog = json!([
        {"VolumeId":retained,"Tags":[{"Key":"tauminus:launch","Value":token}]},
        {"VolumeId":unrelated,"Tags":[{"Key":"customer","Value":"keep"}]}
    ])
    .to_string();
    fs::write(root.join("catalog.json"), &catalog).unwrap();
    let aws = root.join("aws");
    fs::write(
        &aws,
        r#"#!/usr/bin/env python3
import json, os, pathlib, sys
d = pathlib.Path(__file__).parent
a = sys.argv[1:]
if "export-credentials" in a:
    assert a[a.index("--profile") + 1] == "historical"
    print(json.dumps({"Version":1,"AccessKeyId":"fixture","SecretAccessKey":"fixture"}))
    sys.exit()
assert os.environ["AWS_ACCESS_KEY_ID"] == "fixture"
assert a[:4] == ["--region","eu-west-1","--output","json"]
with (d/"calls").open("a") as f: print(" ".join(a[4:]), file=f)
if a[4:] == ["sts","get-caller-identity"]:
    print(json.dumps({"Account":(d/"account").read_text()}))
elif a[4:] == ["ec2","describe-volumes","--filters","Name=tag-key,Values=tauminus:launch"]:
    catalog = json.loads((d/"catalog.json").read_text())
    result = {"Volumes":[v for v in catalog if any(t["Key"]=="tauminus:launch" for t in v["Tags"])]}
    if (d/"partial").exists(): result["NextToken"]="more"
    print(json.dumps(result))
else: sys.exit(5)
"#,
    )
    .unwrap();
    fs::set_permissions(aws, fs::Permissions::from_mode(0o700)).unwrap();
    let clis = Clis::in_dirs(vec![root.into()], Duration::from_secs(6));
    let args = [
        "list-launch-volumes",
        "historical",
        "111122223333",
        "eu-west-1",
    ]
    .map(str::to_owned);
    fs::write(root.join("account"), "999999999999").unwrap();
    assert!(historical_volumes(&clis, &args).await.is_err());
    assert_eq!(
        fs::read_to_string(root.join("calls")).unwrap(),
        "sts get-caller-identity\n"
    );
    fs::write(root.join("account"), "111122223333").unwrap();
    let report = historical_volumes(&clis, &args).await.unwrap();
    assert_eq!(
        report,
        json!({"account":"111122223333","region":"eu-west-1","volumeLaunchTokens":{(retained):token}})
    );
    fs::write(root.join("partial"), "").unwrap();
    assert!(historical_volumes(&clis, &args).await.is_err());
    assert_eq!(
        fs::read_to_string(root.join("catalog.json")).unwrap(),
        catalog
    );
    assert!(
        fs::read_to_string(root.join("calls"))
            .unwrap()
            .lines()
            .all(|line| line == "sts get-caller-identity"
                || line == "ec2 describe-volumes --filters Name=tag-key,Values=tauminus:launch")
    );
    assert_eq!(service.handle(Request::List, 101).await.unwrap(), empty);
}
