// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::Dir;
use crate::machines::{Ec2Launch, Ec2Scope};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

fn launch() -> Ec2Launch {
    Ec2Launch {
        scope: Ec2Scope {
            profile: "dev".into(),
            account: "111122223333".into(),
            region: "eu-west-1".into(),
        },
        image_id: "ami-00000000000000001".into(),
        instance_type: "t3.small".into(),
        subnet_id: "subnet-00000000000000002".into(),
        security_group_id: "sg-00000000000000003".into(),
        key_name: "my-key".into(),
        worktree: "worktree1".into(),
        client_token: "launch1".into(),
        expires_at: 2_000_000_000,
    }
}

fn row() -> Value {
    json!({"InstanceId":"i-00000000000000001","ClientToken":"launch1","PrivateIpAddress":"10.0.0.1",
        "Tags":[{"Key":"tauminus:managed","Value":"worktree-v1"},{"Key":"tauminus:worktree","Value":"worktree1"},{"Key":"tauminus:launch","Value":"launch1"},{"Key":"tauminus:expires","Value":"2000000000"}]})
}

fn public_key(byte: u8) -> String {
    let mut wire = b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x20".to_vec();
    wire.extend([byte; 32]);
    format!("ssh-ed25519 {}", STANDARD.encode(wire))
}

fn machine_cli(dir: &Dir, body: &str) {
    // Optionally switch the simulated named profile as soon as STS verifies
    // account A. Only the already-exported credentials still select A.
    let identity = r#"
here=$(dirname "$0")
case "$*" in
  *export-credentials*)
    case "$*" in *"--profile dev"*) ;; *) exit 3 ;; esac
    id=fixture-id
    if [ -f "$here/changed" ]; then id=fixture-other; fi
    printf '{"Version":1,"AccessKeyId":"%s","SecretAccessKey":"fixture-secret","SessionToken":"fixture-session"}\n' "$id"
    exit 0 ;;
  *--profile*|*fixture-secret*|*fixture-session*) exit 4 ;;
esac
[ -z "${AWS_PROFILE+x}" ] && [ -z "${AWS_DEFAULT_PROFILE+x}" ] || exit 7
[ "$AWS_CONFIG_FILE" = /dev/null ] && [ "$AWS_SHARED_CREDENTIALS_FILE" = /dev/null ] &&
  [ "$AWS_SECRET_ACCESS_KEY" = fixture-secret ] && [ "$AWS_SESSION_TOKEN" = fixture-session ] &&
  [ "$AWS_SECURITY_TOKEN" = fixture-session ] || exit 5
case "$*" in
  *get-caller-identity*)
    if [ "$AWS_ACCESS_KEY_ID" = fixture-other ]; then echo '{"Account":"999999999999"}'; exit 0; fi
    if [ -f "$here/rotate-after-sts" ]; then : > "$here/changed"; fi ;;
esac
[ "$AWS_ACCESS_KEY_ID" = fixture-id ] || exit 6
"#;
    dir.cli("aws", &format!("{identity}\n{body}"));
}

fn fixture(dir: &Dir, observed: &Value, console: &Value, termination: &Value) {
    let created = json!({"OwnerId":"111122223333","Instances":[row()]});
    let script = format!(
        r#"case "$*" in
*get-caller-identity*) echo '{{"Account":"111122223333"}}' ;;
*run-instances*) echo '{created}' ;;
*describe-instances*) echo '{observed}' ;;
*get-console-output*) echo '{console}' ;;
*terminate-instances*) echo '{termination}' ;;
*) exit 2 ;;
esac"#
    );
    machine_cli(dir, &script);
}

fn inventory(row: &Value) -> Value {
    json!({"Reservations":[{"OwnerId":"111122223333","Instances":[row]}]})
}

#[tokio::test]
async fn approved_parameters_and_the_pinned_key_reach_the_provider_boundary() {
    let dir = Dir::new("ec2-managed");
    let clis = dir.clis();
    let request = launch();
    let key = public_key(42);
    let id = "i-00000000000000001";
    let console = json!({"InstanceId":id,"Output":STANDARD.encode(format!("boot\nTAUMINUS_EC2_HOST_KEY_V1 {key} root@guest\n"))});
    fixture(
        &dir,
        &inventory(&row()),
        &console,
        &json!({"TerminatingInstances":[{"InstanceId":id,"CurrentState":{"Name":"shutting-down"}}]}),
    );
    let machine = clis.ec2_create(&request).await.unwrap();
    let listing = clis.ec2_machines(&request.scope).await.unwrap();
    assert!(!listing.incomplete);
    assert_eq!(listing.machines.as_slice(), std::slice::from_ref(&machine));
    assert_eq!(clis.ec2_host_key(&machine).await.unwrap(), key);
    clis.ec2_terminate(&machine).await.unwrap();
    let log = dir.log("aws");
    let tags = "Tags=[{Key=tauminus:managed,Value=worktree-v1},{Key=tauminus:worktree,Value=worktree1},{Key=tauminus:launch,Value=launch1},{Key=tauminus:expires,Value=2000000000}]";
    assert!(log.contains(&format!(
        "--tag-specifications|ResourceType=instance,{tags}|ResourceType=volume,{tags}|"
    )));
    for arg in [
        "--profile|dev|--region|eu-west-1|",
        "--count|1|",
        "--instance-initiated-shutdown-behavior|terminate|",
        "--client-token|launch1|",
        "--key-name|my-key|",
        "--security-group-ids|sg-00000000000000003|",
        "tauminus:expires,Value=2000000000",
        "get-console-output|--latest|--instance-id|i-00000000000000001",
        "terminate-instances|--instance-ids|i-00000000000000001",
    ] {
        assert!(log.contains(arg), "{arg}");
    }
    let data = log
        .split("--user-data|")
        .nth(1)
        .unwrap()
        .split("|--instance-initiated-shutdown-behavior|")
        .next()
        .unwrap();
    for part in [
        "OnCalendar=@2000000000",
        "Persistent=true",
        "WantedBy=timers.target",
        r"printf 'TAUMINUS_EC2_HOST_KEY_V1 %s\n'",
        "systemctl enable --now tauminus-expiry.timer",
        "exec systemctl --no-block poweroff",
        "/etc/ssh/ssh_host_ed25519_key.pub",
    ] {
        assert!(data.contains(part), "{part}");
    }
    assert!(!data.contains("@EXPIRY@"));
    assert!(!data.contains("AWS_") && !data.contains("my-key") && !data.contains("dev|"));
}

#[tokio::test]
async fn a_replacement_or_altered_tag_stops_console_and_cleanup() {
    let dir = Dir::new("ec2-resources");
    let clis = dir.clis();
    let request = launch();
    let machine = fixture_machine(&dir).await;
    let mut changed = row();
    changed["Tags"][1]["Value"] = json!("new-owner");
    let mut replacement = row();
    replacement["InstanceId"] = json!("i-00000000000000099");
    let mut forged = row();
    forged["ClientToken"] = json!("other-launch");
    let mut wrong = inventory(&row());
    wrong["Reservations"][0]["OwnerId"] = json!("999999999999");
    for response in [
        inventory(&changed),
        inventory(&replacement),
        inventory(&forged),
        wrong,
        json!({"Reservations":[]}),
    ] {
        fixture(&dir, &response, &Value::Null, &Value::Null);
        assert!(clis.ec2_host_key(&machine).await.is_err());
        assert!(clis.ec2_terminate(&machine).await.is_err());
    }
    let mut mismatch = request.clone();
    mismatch.scope.account = "999999999999".into();
    assert!(clis.ec2_create(&mismatch).await.is_err());
    let mut bad = request;
    bad.key_name = "--endpoint-url".into();
    assert!(clis.ec2_create(&bad).await.is_err());
    let log = dir.log("aws");
    assert_eq!(log.matches("run-instances|").count(), 1);
    assert!(!log.contains("get-console-output|") && !log.contains("terminate-instances|"));
}

async fn fixture_machine(dir: &Dir) -> crate::machines::Ec2Machine {
    fixture(dir, &inventory(&row()), &Value::Null, &Value::Null);
    dir.clis().ec2_create(&launch()).await.unwrap()
}

#[tokio::test]
async fn wrong_console_receipts_partial_inventory_and_unconfirmed_termination_are_errors() {
    let dir = Dir::new("ec2-receipts");
    let clis = dir.clis();
    let m = fixture_machine(&dir).await;
    let other = "i-00000000000000098";
    let key = public_key(1);
    for console in [
        json!({"InstanceId":other,"Output":format!("TAUMINUS_EC2_HOST_KEY_V1 {key}")}),
        json!({"InstanceId":m.instance_id,"Output":"booting"}),
        json!({"InstanceId":m.instance_id,"Output":"TAUMINUS_EC2_HOST_KEY_V1 ssh-ed25519 AAAA"}),
        json!({"InstanceId":m.instance_id,"Output":format!("TAUMINUS_EC2_HOST_KEY_V1 {key}\nTAUMINUS_EC2_HOST_KEY_V1 {}",public_key(2))}),
    ] {
        fixture(
            &dir,
            &inventory(&row()),
            &console,
            &json!({"TerminatingInstances":[{"InstanceId":other,"CurrentState":{"Name":"terminated"}}]}),
        );
        assert!(clis.ec2_host_key(&m).await.is_err());
    }
    assert!(clis.ec2_terminate(&m).await.is_err());
    let mut paged = inventory(&row());
    paged["NextToken"] = json!("more");
    fixture(&dir, &paged, &Value::Null, &Value::Null);
    let listing = clis.ec2_machines(&m.scope).await.unwrap();
    assert!(listing.incomplete);
    assert_eq!(listing.machines, vec![m]);
}

#[tokio::test]
async fn a_damaged_sibling_leaves_verified_rows_available_for_exact_cleanup() {
    let dir = Dir::new("ec2-damaged-sibling");
    let clis = dir.clis();
    let receipt = fixture_machine(&dir).await;
    let mut damaged = row();
    damaged["InstanceId"] = json!("i-00000000000000099");
    damaged["Tags"].as_array_mut().unwrap().pop();
    let mut list = inventory(&row());
    list["Reservations"][0]["Instances"]
        .as_array_mut()
        .unwrap()
        .push(damaged);
    let mut current = row();
    current["PublicIpAddress"] = json!("192.0.2.17");
    let exact = inventory(&current);
    let ack = json!({"TerminatingInstances":[{"InstanceId":receipt.instance_id,"CurrentState":{"Name":"shutting-down"}}]});
    machine_cli(
        &dir,
        &format!(
            r#"case "$*" in
*get-caller-identity*) echo '{{"Account":"111122223333"}}' ;;
*describe-instances*"--instance-ids i-00000000000000001"*) echo '{exact}' ;;
*describe-instances*--filters*) echo '{list}' ;;
*terminate-instances*"--instance-ids i-00000000000000001"*) echo '{ack}' ;;
*) exit 2 ;;
esac"#
        ),
    );
    let listing = clis.ec2_machines(&receipt.scope).await.unwrap();
    assert!(listing.incomplete);
    assert_eq!(listing.machines.as_slice(), std::slice::from_ref(&receipt));
    let selected = clis.ec2_machine(&receipt).await.unwrap();
    assert_eq!(selected.address.as_deref(), Some("192.0.2.17"));
    clis.ec2_terminate(&selected).await.unwrap();
    let log = dir.log("aws");
    assert_eq!(
        log.matches("terminate-instances|--instance-ids|i-00000000000000001|")
            .count(),
        1
    );
    assert!(!log.contains("terminate-instances|--instance-ids|i-00000000000000099|"));
}

#[tokio::test]
async fn only_a_run_instances_service_refusal_releases_a_new_reservation() {
    use crate::machines::Ec2CreateError;
    let dir = Dir::new("ec2-create-errors");
    let request = launch();
    for (reply, status, rejected) in [
        (
            "An error occurred (InsufficientInstanceCapacity) when calling the RunInstances operation: capacity unavailable",
            254,
            true,
        ),
        (
            "An error occurred (InvalidAMIID.NotFound) when calling the RunInstances operation: absent image",
            254,
            true,
        ),
        (
            "An error occurred (InvalidAMIID.NotFound) when calling the RunInstances operation: absent image",
            1,
            false,
        ),
        (
            "An error occurred (InternalError) when calling the RunInstances operation: lost acknowledgement",
            254,
            false,
        ),
        (
            "An error occurred (IdempotentParameterMismatch) when calling the RunInstances operation: existing token",
            254,
            false,
        ),
        ("unexpected JSON after sending request", 0, false),
    ] {
        machine_cli(
            &dir,
            &format!(
                r#"case "$*" in
*get-caller-identity*) echo '{{"Account":"111122223333"}}' ;;
*run-instances*) printf '%s\n' '{reply}' >&2; exit {status} ;;
*) exit 2 ;;
esac"#
            ),
        );
        let error = dir.clis().ec2_create(&request).await.unwrap_err();
        assert_eq!(
            matches!(error, Ec2CreateError::Rejected(_)),
            rejected,
            "{reply}"
        );
    }
}

#[tokio::test]
async fn profile_rotation_preserves_the_verified_identity_for_launch_and_termination() {
    let dir = Dir::new("ec2-identity-snapshot");
    let clis = dir.clis();
    let request = launch();
    let id = "i-00000000000000001";
    fixture(
        &dir,
        &inventory(&row()),
        &Value::Null,
        &json!({"TerminatingInstances":[{"InstanceId":id,"CurrentState":{"Name":"shutting-down"}}]}),
    );
    std::fs::write(dir.0.join("rotate-after-sts"), "").unwrap();
    let receipt = clis.ec2_create(&request).await.unwrap();
    assert!(dir.0.join("changed").exists());
    // The next action sees B from the outset and cannot terminate.
    assert!(
        clis.ec2_terminate(&receipt)
            .await
            .unwrap_err()
            .contains("different account")
    );
    assert!(!dir.log("aws").contains("terminate-instances|"));
    std::fs::remove_file(dir.0.join("changed")).unwrap();
    clis.ec2_terminate(&receipt).await.unwrap();
    assert!(dir.0.join("changed").exists());
    let log = dir.log("aws");
    assert_eq!(log.matches("export-credentials|").count(), 3);
    assert_eq!(log.matches("run-instances|").count(), 1);
    assert_eq!(log.matches("terminate-instances|").count(), 1);
    assert!(!log.contains("fixture-secret") && !log.contains("fixture-session"));
}

#[tokio::test]
async fn an_unavailable_credential_snapshot_stops_before_dispatch_and_hides_cli_diagnostics() {
    let dir = Dir::new("ec2-unavailable-snapshot");
    for body in [
        "echo fixture-sensitive-diagnostic >&2; exit 2",
        r#"echo '{"Version":1,"AccessKeyId":"fixture-sensitive-diagnostic"}'"#,
    ] {
        dir.cli("aws", body);
        let error = dir.clis().ec2_create(&launch()).await.unwrap_err();
        assert!(matches!(
            error,
            crate::machines::Ec2CreateError::Rejected(_)
        ));
        assert!(!error.to_string().contains("fixture-sensitive-diagnostic"));
    }
    let log = dir.log("aws");
    assert!(!log.contains("get-caller-identity|") && !log.contains("run-instances|"));
}

#[tokio::test]
async fn recovery_checks_the_native_token_even_when_the_managed_tags_are_gone() {
    use crate::machines::Ec2LaunchState::{Absent, Active, Terminated};
    let dir = Dir::new("ec2-client-token");
    let clis = dir.clis();
    let scope = launch().scope;
    fixture(
        &dir,
        &json!({"Reservations":[]}),
        &Value::Null,
        &Value::Null,
    );
    assert_eq!(
        clis.ec2_launch_state(&scope, "launch1").await.unwrap(),
        Absent
    );
    for (name, expected) in [
        ("stopped", Active),
        ("shutting-down", Active),
        ("terminated", Terminated),
    ] {
        let row = json!({"InstanceId":"i-00000000000000001","ClientToken":"launch1","State":{"Name":name}});
        fixture(&dir, &inventory(&row), &Value::Null, &Value::Null);
        assert_eq!(
            clis.ec2_launch_state(&scope, "launch1").await.unwrap(),
            expected
        );
    }
    let row = json!({"InstanceId":"i-00000000000000001","ClientToken":"launch1","State":{"Name":"stopped"}});
    let mut wrong_token = row.clone();
    wrong_token["ClientToken"] = json!("other");
    let mut unknown = row.clone();
    unknown["State"]["Name"] = json!("new-state");
    for response in [
        inventory(&wrong_token),
        inventory(&unknown),
        json!({"Reservations":[{"OwnerId":scope.account,"Instances":[row,row]}]}),
    ] {
        fixture(&dir, &response, &Value::Null, &Value::Null);
        assert!(clis.ec2_launch_state(&scope, "launch1").await.is_err());
    }
    let log = dir.log("aws");
    assert!(log.contains("--filters|Name=client-token,Values=launch1|"));
    assert!(!log.contains("Name=tag:") && !log.contains("terminate-instances"));
}
