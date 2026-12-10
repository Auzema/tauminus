// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use serde_json::{Value, json};
use std::{fs, os::unix::fs::PermissionsExt as _, path::Path, time::Duration};

const IMAGE: &str = "ami-00000000000000001";
const INSTANCE: &str = "i-00000000000000001";
const OTHER: &str = "i-00000000000000099";

// The executable records the argument vector delivered to each mutating operation.
// Its two local instance files model the observable scope of termination.
const AWS: &str = r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$*" in
*export-credentials*) echo '{"Version":1,"AccessKeyId":"fixture","SecretAccessKey":"fixture"}'; exit ;;
esac
test "$AWS_ACCESS_KEY_ID" = fixture
test "$1 $2 $3 $4" = "--region eu-west-1 --output json"
shift 4
printf '%s\n' "$1 $2" >> operations
case "$1 $2" in
"sts get-caller-identity") echo '{"Account":"111122223333"}' ;;
"ec2 describe-images")
    shift 2
    echo "$*" >> inspected
    cat image.json ;;
"ec2 run-instances")
    echo launch >> launches
    printf '%s\0' "$@" > launch-args
    cat reservation.json ;;
"ec2 describe-volumes")
    test "$#" = 4 && test "$3" = "--filters"
    echo "$4" >> volume-filters
    test "$4" = "Name=tag:tauminus:launch,Values=$(cat lease-token)"
    cat volume-inventory.json ;;
"ec2 describe-instances")
    if test "$3" = "--filters"; then
        test "$4" = "Name=client-token,Values=$(cat lease-token)"
        cat token-inventory.json
        exit
    fi
    test "$3 $4" = "--instance-ids i-00000000000000001"
    printf '{"Reservations":[%s]}\n' "$(cat reservation.json)" ;;
"ec2 terminate-instances")
    test "$#" = 4 && test "$3" = "--instance-ids"
    echo "$4" >> terminated
    echo terminated > "$4"
    printf '{"TerminatingInstances":[{"InstanceId":"%s","CurrentState":{"Name":"terminated"}}]}\n' "$4" ;;
*) exit 9 ;;
esac
"#;

fn image(data: &Value) -> Value {
    json!({"Images":[{"ImageId":IMAGE,"RootDeviceType":"ebs","RootDeviceName":"/dev/sda1",
        "BlockDeviceMappings":[{"DeviceName":"/dev/sda1","Ebs":{"DeleteOnTermination":true}},
            {"DeviceName":"/dev/sdf","Ebs":data}]}]})
}

fn fixture(dir: &Path) -> (OperatorEc2, Record) {
    let template = Template {
        profile: "operator".into(),
        account: "111122223333".into(),
        region: "eu-west-1".into(),
        image_id: IMAGE.into(),
        instance_type: "t3.small".into(),
        subnet_id: "subnet-00000000000000001".into(),
        security_group_id: "sg-00000000000000001".into(),
        key_name: "fixture".into(),
    };
    let mut operator = OperatorEc2::new(&template).unwrap();
    operator.clis = Clis::in_dirs(vec![dir.to_owned()], Duration::from_secs(3));
    let record = Record {
        id: "ab".repeat(16),
        checkout: "cd".repeat(32),
        expires: 2_000_000_000,
        ttl: 1,
        instance: None,
        pin: None,
        terminating: false,
        configuration: operator.configuration.clone(),
        absent_since: None,
    };
    let aws = dir.join("aws");
    fs::write(&aws, AWS).unwrap();
    fs::set_permissions(aws, fs::Permissions::from_mode(0o700)).unwrap();
    (operator, record)
}

#[path = "legacy_storage_tests.rs"]
mod legacy;

#[tokio::test]
async fn unsafe_or_unverifiable_image_never_dispatches_a_managed_launch() {
    let safe = image(&json!({"DeleteOnTermination":true}));
    let mut wrong_image = safe.clone();
    wrong_image["Images"][0]["ImageId"] = json!("ami-00000000000000002");
    let mut missing_root = safe.clone();
    missing_root["Images"][0]["RootDeviceName"] = json!("/dev/sdz");
    let mut duplicate = safe.clone();
    duplicate["Images"][0]["BlockDeviceMappings"][1]["DeviceName"] = json!("/dev/sda1");
    let mut unknown = safe.clone();
    unknown["Images"][0]["BlockDeviceMappings"][1] = json!({"DeviceName":"/dev/sdf"});
    let mut partial = safe.clone();
    partial["NextToken"] = json!("more");
    for (case, reply) in [
        (
            "retained data disk",
            Some(image(&json!({"DeleteOnTermination":false}))),
        ),
        ("missing delete flag", Some(image(&json!({})))),
        (
            "nonboolean delete flag",
            Some(image(&json!({"DeleteOnTermination":"true"}))),
        ),
        ("image lookup failure", None),
        ("wrong image", Some(wrong_image)),
        ("missing root disk", Some(missing_root)),
        ("unknown mapping", Some(unknown)),
        ("duplicate device", Some(duplicate)),
        ("incomplete inventory", Some(partial)),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let (operator, record) = fixture(dir);
        if let Some(reply) = reply {
            fs::write(dir.join("image.json"), reply.to_string()).unwrap();
        }
        assert_eq!(
            operator.create(&record).await,
            Err(LaunchFailure::Rejected),
            "{case}"
        );
        assert_eq!(
            fs::read_to_string(dir.join("inspected")).unwrap(),
            format!("--image-ids {IMAGE}\n"),
            "{case}"
        );
        assert!(!dir.join("launches").exists(), "{case}");
    }
}

#[tokio::test]
async fn deletable_image_launches_once_and_terminates_only_the_owned_instance() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let (operator, record) = fixture(dir);
    let safe =
        image(&json!({"DeleteOnTermination":true, "SnapshotId":"snap-1234", "VolumeType":"gp3"}));
    fs::write(dir.join("image.json"), safe.to_string()).unwrap();
    let reservation = json!({"OwnerId":"111122223333","Instances":[{"ClientToken":record.id,"InstanceId":INSTANCE,
        "State":{"Name":"running"},"Tags":[{"Key":"tauminus:managed","Value":"worktree-v1"},
        {"Key":"tauminus:worktree","Value":record.tag()},{"Key":"tauminus:launch","Value":record.id},
        {"Key":"tauminus:expires","Value":record.expires.to_string()}]}]});
    fs::write(dir.join("reservation.json"), reservation.to_string()).unwrap();
    fs::write(dir.join(INSTANCE), "running\n").unwrap();
    fs::write(dir.join(OTHER), "running\n").unwrap();

    let id = operator.create(&record).await.unwrap();
    assert_eq!(id, INSTANCE);
    assert_eq!(
        fs::read_to_string(dir.join("inspected")).unwrap(),
        format!("--image-ids {IMAGE}\n")
    );
    assert_eq!(
        fs::read_to_string(dir.join("launches")).unwrap(),
        "launch\n"
    );
    let bytes = fs::read_to_string(dir.join("launch-args")).unwrap();
    let args: Vec<_> = bytes.split_terminator('\0').collect();
    for pair in [
        ["--image-id", IMAGE],
        ["--client-token", &record.id],
        ["--instance-initiated-shutdown-behavior", "terminate"],
    ] {
        assert!(args.windows(2).any(|received| received == pair), "{pair:?}");
    }
    // AWS applies the image's original snapshot, size, encryption and volume type.
    assert!(!args.contains(&"--block-device-mappings"));
    operator.terminate(&record, &id).await.unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("terminated")).unwrap(),
        format!("{INSTANCE}\n")
    );
    assert_eq!(
        fs::read_to_string(dir.join(INSTANCE)).unwrap(),
        "terminated\n"
    );
    assert_eq!(fs::read_to_string(dir.join(OTHER)).unwrap(), "running\n");
}
