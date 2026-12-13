// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::provider::Ec2Scope;
use super::*;

pub(super) fn ledger_checkout(ledger: &Path, folder: &Path) -> Checkout {
    use sha2::{Digest as _, Sha256};
    if folder.is_dir() {
        return Checkout::fixture(folder);
    }
    // These provider fixtures use synthetic display paths. Hold a real directory
    // across retries and ledger reopens, including for oversized display paths.
    let key = Sha256::digest(folder.as_os_str().as_encoded_bytes());
    let physical = ledger
        .join("test-checkouts")
        .join(tauminus_cloud::managed::hex_id(&key));
    std::fs::create_dir_all(&physical).unwrap();
    let mut checkout = Checkout::fixture(physical);
    checkout.folder = folder.to_owned();
    checkout
}

impl Machines {
    // Provider-only fixtures exercise the ledger after the checkout has been approved.
    #[cfg(unix)]
    async fn create(
        &self,
        ask: &CloudMachineAsk,
        folder: &Path,
    ) -> Result<CloudMachineView, CommandError> {
        self.create_checked(ask, &ledger_checkout(&self.directories.cli, folder), || {
            std::future::ready(Ok(()))
        })
        .await
    }
}

struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("tauminus-ec2-{:032x}", rand::random::<u128>())))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn ask(id: &str) -> CloudMachineAsk {
    serde_json::from_value(serde_json::json!({
        "scope": { "profile": "dev", "account": "123456789012", "region": "eu-west-1" },
        "worktree": id, "imageId": "ami-01234567", "instanceType": "t3.micro",
        "subnetId": "subnet-01234567", "securityGroupId": "sg-01234567",
        "keyName": "dev", "ttlHours": 1
    }))
    .unwrap()
}

fn setting(ask: &CloudMachineAsk, field: &str, value: &str) -> CloudMachineAsk {
    let mut json = serde_json::to_value(ask).unwrap();
    json[field] = serde_json::json!(value);
    serde_json::from_value(json).unwrap()
}

fn aws_scope(scope: &mut CloudMachineScope) -> &mut Ec2Scope {
    let CloudMachineScope::Ec2(s) = scope else {
        panic!("expected EC2 scope")
    };
    s
}

#[cfg(unix)]
fn aws_launch_fixture(dir: &Path) -> Machines {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let aws = dir.join("aws");
    std::fs::write(&aws, r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$*" in
*export-credentials*) echo '{"Version":1,"AccessKeyId":"fixture-id","SecretAccessKey":"fixture-secret","SessionToken":"fixture-session"}' ;;
*get-caller-identity*)
  if [ -d checkout-at-account-check ] && [ -f worktree-machines/reservations.json ]; then
    mv project before-account-check
    mv checkout-at-account-check project
  fi
  echo '{"Account":"123456789012"}' ;;
*describe-instances*)
  if [ -d next-checkout ]; then
    mv project before-inventory
    mv next-checkout project
  fi
  echo '{"Reservations":[]}' ;;
*run-instances*)
  token=''
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --client-token) token=$2; shift ;;
      --tag-specifications) tags=$2; shift ;;
    esac
    shift
  done
  printf '%s\n' "$token" >> launches
  case "$(cat mode)" in
    reject) echo 'An error occurred (InsufficientInstanceCapacity) when calling the RunInstances operation: image unavailable' >&2; exit 254 ;;
    ambiguous) echo 'incomplete receipt' ;;
    success)
      expiry=${tags##*tauminus:expires,Value=}
      expiry=${expiry%%\}*}
      worktree=${tags##*tauminus:worktree,Value=}
      worktree=${worktree%%\}*}
      printf '{"OwnerId":"123456789012","Instances":[{"InstanceId":"i-01234567","ClientToken":"%s","Tags":[{"Key":"tauminus:managed","Value":"worktree-v1"},{"Key":"tauminus:worktree","Value":"%s"},{"Key":"tauminus:launch","Value":"%s"},{"Key":"tauminus:expires","Value":"%s"}]}]}\n' "$token" "$worktree" "$token" "$expiry"
      ;;
  esac ;;
*) exit 3 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&aws, std::fs::Permissions::from_mode(0o700)).unwrap();
    Machines::new(
        dir,
        Clis::in_dirs(vec![dir.to_owned()], std::time::Duration::from_secs(5)),
    )
}

#[cfg(unix)]
#[tokio::test]
async fn invalid_requests_never_run_and_only_a_fresh_definitive_rejection_releases_the_token() {
    let dir = Scratch::new();
    let service = aws_launch_fixture(&dir.0);
    let ledger = &service.directories.cli;
    let folder = Path::new("/work/a");
    let mut request = ask("project-a");
    request = setting(&request, "imageId", "ami-bad");
    assert!(
        service
            .create(&request, folder)
            .await
            .unwrap_err()
            .message
            .contains("invalid EC2 launch")
    );
    assert!(!ledger.join("reservations.json").exists());
    assert!(!dir.0.join("launches").exists());
    request = setting(&request, "imageId", "ami-01234567");
    std::fs::write(dir.0.join("mode"), "reject").unwrap();
    assert!(
        service
            .create(&request, folder)
            .await
            .unwrap_err()
            .message
            .contains("InsufficientInstanceCapacity")
    );
    request = setting(&request, "imageId", "ami-76543210");
    std::fs::write(dir.0.join("mode"), "ambiguous").unwrap();
    assert!(service.create(&request, folder).await.is_err());
    std::fs::write(dir.0.join("mode"), "reject").unwrap();
    assert!(service.create(&request, folder).await.is_err());
    let changed = setting(&request, "subnetId", "subnet-76543210");
    assert!(service.create(&changed, folder).await.is_err());
    std::fs::write(dir.0.join("mode"), "success").unwrap();
    let receipt = service.create(&request, folder).await.unwrap();
    let log = std::fs::read_to_string(dir.0.join("launches")).unwrap();
    let tokens: Vec<_> = log.lines().collect();
    assert_eq!(tokens.len(), 4);
    assert_ne!(tokens[0], tokens[1]);
    assert_eq!(&tokens[1..], [receipt.client_token.as_str(); 3]);
}

#[test]
fn an_oversized_ledger_save_preserves_the_readable_reservation_for_retry() {
    let dir = Scratch::new();
    let ledger = dir.0.join("reservations.json");
    let mut book = Book::open(&dir.0).unwrap();
    let request = ask("original");
    let original = book
        .reserve_fixture(&request, Path::new("/original"), &[], 10)
        .unwrap()
        .0;
    let before = std::fs::read(&ledger).unwrap();
    let unrelated = dir.0.join("pending-unrelated.json");
    std::fs::write(&unrelated, b"unrelated").unwrap();
    let size = std::fs::read_dir(&dir.0).unwrap().count();
    let too_long = PathBuf::from("x".repeat(512 * 1024));
    assert!(
        book.reserve_fixture(&ask("large"), &too_long, &[], 20)
            .unwrap_err()
            .message
            .contains("exceeds its limit")
    );
    assert_eq!(std::fs::read(&ledger).unwrap(), before);
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), size);
    assert_eq!(std::fs::read(&unrelated).unwrap(), b"unrelated");
    drop(book);
    let mut restored = Book::open(&dir.0).unwrap();
    assert_eq!(
        restored
            .reserve_fixture(&request, Path::new("/original"), &[], 30)
            .unwrap()
            .0,
        original
    );
    assert!(
        restored
            .reserve_fixture(&ask("large"), Path::new("/corrected"), &[], 30)
            .unwrap()
            .1
    );
}

#[test]
fn a_restart_reuses_the_exact_reservation_and_aliases_cannot_bypass_quota() {
    let dir = Scratch::new();
    let first = ask("project-a");
    let folder = Path::new("/work/a");
    let (launch, fresh) = Book::open(&dir.0)
        .unwrap()
        .reserve_fixture(&first, folder, &[], 10)
        .unwrap();
    assert!(fresh);
    let mut after = Book::open(&dir.0).unwrap();
    assert!(Book::open(&dir.0).is_err());
    assert_eq!(
        after.reserve_fixture(&first, folder, &[], 20).unwrap(),
        (launch, false)
    );
    assert!(
        after
            .reserve_fixture(&first, Path::new("/replacement"), &[], 20)
            .is_err()
    );
    for i in 1..4 {
        let mut next = ask(&format!("project-{i}"));
        aws_scope(&mut next.scope).profile = "alias".into();
        after
            .reserve_fixture(&next, &PathBuf::from(format!("/work/{i}")), &[], 20)
            .unwrap();
    }
    assert!(
        after
            .reserve_fixture(&ask("project-5"), Path::new("/fifth"), &[], 20)
            .is_err()
    );
    assert_eq!(after.scopes().len(), 2);
    assert!(after.reserve_fixture(&first, folder, &[], 3611).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn manual_inventory_preserves_verified_receipts_when_local_labels_are_unavailable() {
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;

    let dir = Scratch::new();
    let ledger = dir.0.join("worktree-machines");
    let mut request = ask("project-a");
    request.checkout = Some("/work/notes-task-first".into());
    let mut book = Book::open(&ledger).unwrap();
    let (launch, _) = book
        .reserve_fixture(
            &request,
            Path::new(request.checkout.as_deref().unwrap()),
            &[],
            100,
        )
        .unwrap();
    let id = "i-01234567";
    let row = json!({
        "InstanceId": id, "ClientToken": launch.client_token, "PublicIpAddress": "192.0.2.1",
        "State": {"Name":"running"}, "Tags": [
            {"Key":"tauminus:managed","Value":"worktree-v1"},
            {"Key":"tauminus:worktree","Value":launch.worktree},
            {"Key":"tauminus:launch","Value":launch.client_token},
            {"Key":"tauminus:expires","Value":launch.expires_at.to_string()}
        ]
    });
    let inventory = |rows| {
        json!({"Reservations":[{"OwnerId":request.scope.location().0,"Instances":rows}]})
            .to_string()
    };
    let healthy = inventory(vec![row.clone()]);
    std::fs::write(dir.0.join("target"), &healthy).unwrap();
    let mut damaged = row.clone();
    damaged["InstanceId"] = json!("i-76543210");
    damaged["Tags"].as_array_mut().unwrap().pop();
    let mixed = inventory(vec![damaged, row]);
    let aws = dir.0.join("aws");
    std::fs::write(&aws, r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$*" in
*export-credentials*) echo '{"Version":1,"AccessKeyId":"fixture-id","SecretAccessKey":"fixture-secret","SessionToken":"fixture-session"}' ;;
*get-caller-identity*) echo '{"Account":"123456789012"}' ;;
*describe-instances*--instance-ids*i-01234567*) cat target ;;
*describe-instances*--filters*) cat inventory ;;
*) exit 3 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&aws, std::fs::Permissions::from_mode(0o700)).unwrap();
    let service = Machines::new(
        &dir.0,
        Clis::in_dirs(vec![dir.0.clone()], std::time::Duration::from_secs(5)),
    );
    // This manual scan takes place while another operation owns the ledger.
    for (contents, incomplete) in [(&healthy, false), (&mixed, true)] {
        std::fs::write(dir.0.join("inventory"), contents).unwrap();
        let listed = service.list(&request.scope).await.unwrap();
        assert_eq!(listed.incomplete, incomplete);
        let [receipt] = listed.machines.as_slice() else {
            panic!("expected one usable EC2 receipt");
        };
        assert_eq!(receipt.project_id, None);
        assert_eq!(receipt.checkout, None);
        assert_eq!(receipt.scope, request.scope);
        assert_eq!(receipt.instance_id, id);
        assert_eq!(receipt.worktree, launch.worktree);
        assert_eq!(receipt.client_token, launch.client_token);
        assert_eq!(u64::from(receipt.expires_at), launch.expires_at);
        assert_eq!(receipt.address.as_deref(), Some("192.0.2.1"));
        assert_eq!(service.current(receipt).await.unwrap().instance_id, id);
    }
    drop(book);
    let listed = service.list(&request.scope).await.unwrap();
    assert!(listed.incomplete);
    assert_eq!(listed.machines[0].project_id.as_deref(), Some("project-a"));
    assert_eq!(listed.machines[0].checkout, request.checkout);
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one reservation from launch through shutdown ack to confirmed termination"
)]
async fn a_shutdown_ack_keeps_an_expired_reservation_until_ec2_confirms_termination() {
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new();
    let ledger = dir.0.join("worktree-machines");
    let request = ask("project-a");
    let folder = Path::new("/work/a");
    let mut book = Book::open(&ledger).unwrap();
    let (launch, _) = book
        .reserve_fixture(&request, folder, &[], now().unwrap() - 7200)
        .unwrap();
    drop(book);
    let id = "i-01234567";
    let row = json!({
        "InstanceId": id, "ClientToken": launch.client_token, "State":{"Name":"running"},
        "Tags":[{"Key":"tauminus:managed","Value":"worktree-v1"},
                {"Key":"tauminus:worktree","Value":request.worktree},
                {"Key":"tauminus:launch","Value":launch.client_token},
                {"Key":"tauminus:expires","Value":launch.expires_at.to_string()}]
    });
    let inventory = |rows: Vec<serde_json::Value>| {
        json!({"Reservations":[{"OwnerId":request.scope.location().0,"Instances":rows}]})
            .to_string()
    };
    let empty = inventory(vec![]);
    let write = |name, value| std::fs::write(dir.0.join(name), value).unwrap();
    let mut damaged = row.clone();
    damaged["InstanceId"] = json!("i-76543210");
    damaged["Tags"].as_array_mut().unwrap().pop();
    write("tagged", inventory(vec![damaged, row.clone()]));
    write("target", inventory(vec![row.clone()]));
    write("empty", empty.clone());
    let aws = dir.0.join("aws");
    std::fs::write(&aws, r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$*" in
*export-credentials*) echo '{"Version":1,"AccessKeyId":"fixture-id","SecretAccessKey":"fixture-secret","SessionToken":"fixture-session"}' ;;
*get-caller-identity*) echo '{"Account":"123456789012"}' ;;
*describe-instances*--instance-ids*) cat target ;;
*describe-instances*Name=client-token,Values=*) cat token ;;
*describe-instances*) cat tagged ;;
*terminate-instances*)
  echo terminate >> writes
  cp empty tagged
  echo '{"TerminatingInstances":[{"InstanceId":"i-01234567","CurrentState":{"Name":"shutting-down"}}]}' ;;
*run-instances*) echo launch >> writes; echo '{}' ;;
*) exit 3 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&aws, std::fs::Permissions::from_mode(0o700)).unwrap();
    let service = Machines::new(
        &dir.0,
        Clis::in_dirs(vec![dir.0.clone()], std::time::Duration::from_secs(5)),
    );
    let listed = service.list(&request.scope).await.unwrap();
    assert!(listed.incomplete);
    assert_eq!(listed.machines.len(), 1);
    let receipt = listed.machines.into_iter().next().unwrap();
    assert_eq!(receipt.instance_id, id);
    assert!(
        service
            .create(&ask("different"), Path::new("/different"))
            .await
            .unwrap_err()
            .message
            .contains("incomplete inventory")
    );
    assert!(service.forget(&request.scope).await.is_err());
    assert!(!dir.0.join("writes").exists());
    let before = std::fs::read(ledger.join("reservations.json")).unwrap();
    let denied = approved_termination(&service, &receipt, async |_| {
        Err(CommandError::new(ErrorCode::Cancelled, "Cancelled"))
    })
    .await
    .unwrap_err();
    assert_eq!(denied.code, ErrorCode::Cancelled);
    assert!(!dir.0.join("writes").exists());
    assert_eq!(
        std::fs::read(ledger.join("reservations.json")).unwrap(),
        before
    );
    approved_termination(&service, &receipt, async |question| {
        assert!(question.contains(id) && question.contains("project-a"));
        Ok(())
    })
    .await
    .unwrap();

    let mut probe_row = row;
    probe_row["State"]["Name"] = json!("shutting-down");
    write("token", inventory(vec![probe_row.clone()]));
    assert!(
        service
            .create(&request, folder)
            .await
            .unwrap_err()
            .message
            .contains("provider still has this launch")
    );
    write("token", empty);
    assert!(
        service
            .create(&request, folder)
            .await
            .unwrap_err()
            .message
            .contains("previously acknowledged")
    );
    assert_eq!(
        std::fs::read_to_string(dir.0.join("writes")).unwrap(),
        "terminate\n"
    );
    probe_row["State"]["Name"] = json!("terminated");
    write("token", inventory(vec![probe_row]));
    // The fake refuses the new receipt after recording the actual RunInstances call.
    assert!(service.create(&request, folder).await.is_err());
    assert_eq!(
        std::fs::read_to_string(dir.0.join("writes")).unwrap(),
        "terminate\nlaunch\n"
    );
}

#[tokio::test]
async fn an_ambiguous_or_untagged_live_launch_keeps_its_slot_until_ec2_confirms_cleanup() {
    use std::future::ready;
    use tauminus_cloud::machines::Ec2LaunchState::{Absent, Active, Terminated};

    let dir = Scratch::new();
    let mut book = Book::open(&dir.0).unwrap();
    let request = ask("project-a");
    let folder = Path::new("/work/a");
    let (launch, _) = book.reserve_fixture(&request, folder, &[], 10).unwrap();
    book.reconcile(&request, folder, None, &[], 20, |scope, token, _| {
        assert_eq!(scope, launch.scope);
        assert_eq!(token, launch.client_token);
        ready(Ok(Absent))
    })
    .await
    .unwrap();
    assert_eq!(
        book.reserve_fixture(&request, folder, &[], 20).unwrap(),
        (launch.clone(), false)
    );
    let corrected = setting(&request, "instanceType", "t3.small");
    assert!(book.reserve_fixture(&corrected, folder, &[], 20).is_err());
    assert!(
        book.reconcile(&request, folder, None, &[], 5000, |_, _, _| ready(Ok(
            Active
        )))
        .await
        .is_err()
    );
    assert!(
        book.reconcile(&request, folder, None, &[], 5000, |_, _, _| ready(Err(
            "partial inventory".into()
        )))
        .await
        .is_err()
    );
    book.reconcile(&request, folder, None, &[], 4199, |_, _, _| {
        ready(Ok(Absent))
    })
    .await
    .unwrap();
    assert!(book.reserve_fixture(&corrected, folder, &[], 4199).is_err());
    book.reconcile(&request, folder, None, &[], 4210, |_, _, _| {
        ready(Ok(Absent))
    })
    .await
    .unwrap();
    let (replacement, fresh) = book.reserve_fixture(&corrected, folder, &[], 4210).unwrap();
    assert!(fresh);
    assert_ne!(replacement.client_token, launch.client_token);
    book.observed(
        &Receipt {
            gce_settings: None,
            scope: replacement.scope.clone(),
            worktree: corrected.worktree.clone(),
            expires_at: replacement.expires_at,
            instance_id: "i-01234567".into(),
            address: None,
            client_token: replacement.client_token.clone(),
        },
        4210,
        ReceiptSource::Inventory,
    )
    .unwrap();
    drop(book);
    let mut book = Book::open(&dir.0).unwrap();
    assert!(
        book.reconcile(&corrected, folder, None, &[], 4300, |_, _, _| ready(Ok(
            Absent
        )))
        .await
        .is_err()
    );
    book.reconcile(&corrected, folder, None, &[], 4300, |_, _, _| {
        ready(Ok(Terminated))
    })
    .await
    .unwrap();
    assert!(book.reserve_fixture(&request, folder, &[], 4300).unwrap().1);
}

#[test]
fn console_pin_is_immutable_and_the_config_requires_it() {
    let dir = Scratch::new();
    let m = Receipt {
        gce_settings: None,
        scope: ask("a").scope,
        instance_id: "i-01234567".into(),
        client_token: "approved".into(),
        worktree: "a".into(),
        expires_at: 1000,
        address: Some("192.0.2.1".into()),
    };
    let pin = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9";
    let got = trust::config(&dir.0, &m, "192.0.2.1", pin).unwrap();
    assert_eq!(got.host_key, pin);
    let cfg = std::fs::read_to_string(&got.config_path).unwrap();
    assert!(cfg.contains("StrictHostKeyChecking yes\n"));
    assert!(cfg.contains("GlobalKnownHostsFile none\n"));
    assert!(cfg.contains("HostKeyAlias i-01234567.eu-west-1.123456789012.tauminus\n"));
    assert_eq!(
        std::fs::read_to_string(Path::new(&got.config_path).with_file_name("known_hosts")).unwrap(),
        format!("i-01234567.eu-west-1.123456789012.tauminus {pin}\n")
    );
    assert!(trust::config(&dir.0, &m, "192.0.2.1", "another key").is_err());
    assert!(trust::config(&dir.0, &m, "-oProxyCommand", pin).is_err());
}

#[test]
#[cfg(target_os = "linux")]
#[expect(
    clippy::disallowed_methods,
    reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
)]
fn openssh_resolves_the_generated_config_and_finds_the_console_key() {
    let dir = Scratch::new();
    let m = Receipt {
        gce_settings: None,
        scope: ask("a").scope,
        instance_id: "i-01234567".into(),
        client_token: "fixture".into(),
        worktree: "a".into(),
        expires_at: 1234,
        address: Some("192.0.2.1".into()),
    };
    let pin = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9";
    let result = trust::config(&dir.0.join("with spaces"), &m, "192.0.2.1", pin).unwrap();
    let config = std::process::Command::new("ssh")
        .args(["-G", "-F", &result.config_path, "fixture@192.0.2.1"])
        .output()
        .unwrap();
    assert!(
        config.status.success(),
        "{}",
        String::from_utf8_lossy(&config.stderr)
    );
    let effective = String::from_utf8(config.stdout).unwrap();
    let alias = "i-01234567.eu-west-1.123456789012.tauminus";
    let hosts = Path::new(&result.config_path).with_file_name("known_hosts");
    for expected in [
        "hostname 192.0.2.1",
        "stricthostkeychecking true",
        "globalknownhostsfile none",
        &format!("hostkeyalias {alias}"),
        &format!("userknownhostsfile {}", hosts.display()),
    ] {
        assert!(effective.lines().any(|line| line == expected), "{expected}");
    }
    let found = std::process::Command::new("ssh-keygen")
        .args(["-F", alias, "-f"])
        .arg(hosts)
        .output()
        .unwrap();
    assert!(found.status.success());
    assert!(
        String::from_utf8(found.stdout)
            .unwrap()
            .lines()
            .any(|line| line == format!("{alias} {pin}"))
    );
}

#[tokio::test]
async fn declining_or_changing_the_project_during_native_confirmation_never_reserves_a_launch() {
    use std::cell::Cell;
    let dir = Scratch::new();
    let service = Machines::new(
        &dir.0,
        Clis::in_dirs(Vec::new(), std::time::Duration::from_secs(1)),
    );
    let request = ask("project-a");
    let result = approved_create(
        &service,
        &request,
        || std::future::ready(Ok(Checkout::fixture("/work/a"))),
        async |question| {
            for field in [
                "billable",
                "project-a",
                "/work/a",
                "123456789012",
                "eu-west-1",
                "ami-01234567",
                "t3.micro",
                "subnet-01234567",
                "sg-01234567",
                "SSH key pair: dev",
                "1 hours",
            ] {
                assert!(question.contains(field), "missing {field}");
            }
            Err(CommandError::new(ErrorCode::Cancelled, "Cancelled"))
        },
    )
    .await;
    assert!(matches!(result.unwrap_err().code, ErrorCode::Cancelled));
    let calls = Cell::new(0);
    let result = approved_create(
        &service,
        &request,
        || {
            let n = calls.get();
            calls.set(n + 1);
            std::future::ready(Ok(Checkout::fixture(if n == 0 {
                "/work/a"
            } else {
                "/work/replacement"
            })))
        },
        async |_| Ok(()),
    )
    .await;
    assert!(
        result
            .unwrap_err()
            .message
            .contains("changed during confirmation")
    );
    assert!(!dir.0.exists());
}

#[cfg(windows)]
#[test]
fn registered_ec2_project_without_file_ids_passes_checkout_consent() {
    use crate::ipc_tests::{app, call};
    use std::cell::Cell;
    use tauri::Manager as _;

    let (app, _app_dir) = app("machine-checkout-without-file-ids");
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("project");
    assert!(
        std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(&folder)
            .status()
            .unwrap()
            .success()
    );
    let added = call(
        &app,
        "project_add",
        serde_json::json!({"input":{"path":folder}}),
    )
    .unwrap();
    let project = added["added"]["id"].as_str().unwrap();
    let projects = app.state::<ProjectsState>();
    let service = Machines::new(
        temp.path(),
        Clis::in_dirs(Vec::new(), std::time::Duration::from_secs(1)),
    );
    let approvals = Cell::new(0);
    let result = tauri::async_runtime::block_on(approved_create(
        &service,
        &ask(project),
        || {
            project_folder_with(
                &projects,
                project,
                None,
                directory::HeldDirectory::open_without_file_ids,
            )
        },
        |question| {
            assert!(question.contains(&folder.canonicalize().unwrap().display().to_string()));
            for path in [&folder, &folder.join(".git")] {
                let error = std::fs::rename(path, temp.path().join("moved")).unwrap_err();
                assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error}");
            }
            approvals.set(approvals.get() + 1);
            std::future::ready(Ok(()))
        },
    ));
    assert_eq!(approvals.get(), 1);
    // The empty provider search path stops this request at inventory after revalidation.
    assert_eq!(
        result.unwrap_err().message,
        service.clis.program("aws").unwrap_err()
    );
    assert!(service.directories.cli.join("machines.lock").is_file());
    assert!(!service.directories.cli.join("reservations.json").exists());
    std::fs::rename(&folder, temp.path().join("moved")).unwrap();
}

#[cfg(unix)]
#[test]
fn launch_consent_follows_the_selected_checkout_across_confirmation_and_inventory() {
    use crate::ipc_tests::{app, call};
    use tauri::Manager as _;
    let (app, _scratch) = app("machine-checkout-consent");
    let dir = Scratch::new();
    let service = aws_launch_fixture(&dir.0);
    let folder = dir.0.join("project");
    let init = |path: &Path| {
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .arg(path)
                .status()
                .unwrap()
                .success()
        );
    };
    init(&folder);
    let added = call(
        &app,
        "project_add",
        serde_json::json!({"input":{"path":folder}}),
    )
    .unwrap();
    let project = added["added"]["id"].as_str().unwrap();
    let request = ask(project);
    let projects = app.state::<ProjectsState>();
    let resolve = || project_folder(&projects, project, None);
    let no_launch = || {
        assert!(!service.directories.cli.join("reservations.json").exists());
        assert!(!dir.0.join("launches").exists());
    };
    tauri::async_runtime::block_on(async {
        let changed = approved_create(&service, &request, resolve, async |_| {
            std::fs::rename(&folder, dir.0.join("old-project")).unwrap();
            init(&folder);
            Ok(())
        })
        .await
        .unwrap_err();
        assert!(changed.message.contains("changed during confirmation"));
        no_launch();

        let changed = approved_create(&service, &request, resolve, async |_| {
            std::fs::rename(folder.join(".git"), dir.0.join("old-git")).unwrap();
            init(&folder);
            Ok(())
        })
        .await
        .unwrap_err();
        assert!(changed.message.contains("changed during confirmation"));
        no_launch();
        init(&dir.0.join("next-checkout"));
        let changed = approved_create(&service, &request, resolve, async |_| Ok(()))
            .await
            .unwrap_err();
        assert!(dir.0.join("before-inventory").is_dir());
        assert!(changed.message.contains("changed during confirmation"));
        no_launch();
        init(&dir.0.join("checkout-at-account-check"));
        let changed = approved_create(&service, &request, resolve, async |_| Ok(()))
            .await
            .unwrap_err();
        assert!(dir.0.join("before-account-check").is_dir());
        assert!(changed.message.contains("changed during confirmation"));
        assert!(!dir.0.join("launches").exists());
        let ledger: serde_json::Value = serde_json::from_slice(
            &std::fs::read(service.directories.cli.join("reservations.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(ledger["reservations"], serde_json::json!([]));

        std::fs::write(dir.0.join("mode"), "success").unwrap();
        let machine = approved_create(&service, &request, resolve, async |_| Ok(()))
            .await
            .unwrap();
        assert_eq!(machine.worktree, project);
        assert_eq!(
            std::fs::read_to_string(dir.0.join("launches"))
                .unwrap()
                .lines()
                .count(),
            1
        );
    });
}

#[test]
fn sibling_checkouts_keep_their_own_tags_tokens_and_receipt_labels_across_restart() {
    let dir = Scratch::new();
    let parent = ask("project-a");
    let mut first = parent.clone();
    first.checkout = Some("/work/notes-task-one".into());
    let mut second = parent.clone();
    second.checkout = Some("/work/notes-task-two".into());
    let mut book = Book::open(&dir.0).unwrap();
    let (primary, _) = book
        .reserve_fixture(&parent, Path::new("/work/notes"), &[], 10)
        .unwrap();
    assert_eq!(primary.worktree, parent.worktree);
    let first_path = Path::new(first.checkout.as_deref().unwrap());
    let second_path = Path::new(second.checkout.as_deref().unwrap());
    let (one, _) = book.reserve_fixture(&first, first_path, &[], 11).unwrap();
    let (two, _) = book.reserve_fixture(&second, second_path, &[], 12).unwrap();
    assert_ne!(one.worktree, two.worktree);
    assert_ne!(one.client_token, two.client_token);
    assert!(!one.worktree.contains("notes-task-one"));
    assert!(first.question(first_path).contains("/work/notes-task-one"));
    assert!(
        second
            .question(second_path)
            .contains("/work/notes-task-two")
    );
    drop(book);
    let mut book = Book::open(&dir.0).unwrap();
    let (retry, fresh) = book.reserve_fixture(&first, first_path, &[], 30).unwrap();
    assert!(!fresh);
    assert_eq!(retry, one);
    let machine = Receipt {
        gce_settings: None,
        scope: one.scope,
        worktree: one.worktree,
        instance_id: "i-01234567".into(),
        client_token: one.client_token,
        expires_at: one.expires_at,
        address: None,
    };
    let view = book.view(&machine).unwrap();
    assert_eq!(view.project_id.as_deref(), Some("project-a"));
    assert_eq!(view.checkout, first.checkout);
}

#[tokio::test]
async fn forgetting_a_checked_empty_scope_at_capacity_preserves_unresolved_aliases() {
    use std::future::ready;
    use tauminus_cloud::machines::Ec2LaunchState::{Absent, Active, Terminated};
    let dir = Scratch::new();
    let mut book = Book::open(&dir.0).unwrap();
    for i in 0..32 {
        let mut r = ask(&format!("tree-{i}"));
        aws_scope(&mut r.scope).account = format!("{i:012}");
        let (_, fresh) = book
            .reserve_fixture(&r, Path::new(&r.worktree), &[], 100)
            .unwrap();
        assert!(fresh);
    }
    let mut next = ask("new");
    aws_scope(&mut next.scope).account = "999999999999".into();
    assert!(
        book.reserve_fixture(&next, Path::new("new"), &[], 101)
            .is_err()
    );
    let scope = book.scopes()[0].clone();
    for state in [Absent, Active] {
        assert!(
            book.forget(&scope, 101, |_, _, _| ready(Ok(state)))
                .await
                .is_err()
        );
    }
    assert!(
        book.forget(&scope, 101, |_, _, _| ready(Err("partial lookup".into())))
            .await
            .is_err()
    );
    assert_eq!(book.scopes().len(), 32);
    book.forget(&scope, 101, |s, token, _| {
        assert_eq!(s, scope);
        assert_ne!(token, "");
        ready(Ok(Terminated))
    })
    .await
    .unwrap();
    drop(book);
    let mut recovered = Book::open(&dir.0).unwrap();
    assert!(!recovered.scopes().contains(&scope));
    assert!(
        recovered
            .reserve_fixture(&next, Path::new("new"), &[], 102)
            .unwrap()
            .1
    );
}

#[tokio::test]
async fn google_confirmation_and_project_quota_survive_a_restart_and_zone_change() {
    let dir = Scratch::new();
    let service = Machines::new(
        &dir.0,
        Clis::in_dirs(vec![], std::time::Duration::from_secs(1)),
    );
    let mut request: CloudMachineAsk = serde_json::from_value(serde_json::json!({
        "scope":{"project":"example-project","zone":"us-central1-a"},
        "worktree":"example","checkout":"/work/task-a","machineType":"e2-micro","subnet":"default","ttlHours":1
    })).unwrap();
    let denied = approved_create(
        &service,
        &request,
        || std::future::ready(Ok(Checkout::fixture("/work/task-a"))),
        async |message| {
            for expected in [
                "billable Google Cloud",
                "example-project",
                "us-central1-a",
                "e2-micro",
                "default",
                "/work/task-a",
                "1 hours",
                "Stopping or suspending the VM early clears the termination time",
                "Disk charges continue",
                "manually",
            ] {
                assert!(message.contains(expected), "{message}");
            }
            Err(CommandError::new(ErrorCode::Cancelled, "Cancelled"))
        },
    )
    .await
    .unwrap_err();
    assert_eq!(denied.code, ErrorCode::Cancelled);
    assert!(!dir.0.exists());
    let path = Path::new("/work/task-a");
    let (first, fresh) = Book::open(&dir.0)
        .unwrap()
        .reserve_fixture(&request, path, &[], 100)
        .unwrap();
    assert!(fresh);
    let mut book = Book::open(&dir.0).unwrap();
    assert_eq!(
        book.reserve_fixture(&request, path, &[], 101).unwrap(),
        (first, false)
    );
    assert!(book.reserve_fixture(&ask("ec2"), path, &[], 101).is_err());
    let CloudMachineScope::Google(ref mut scope) = request.scope else {
        panic!("expected Google scope")
    };
    scope.zone = "us-central1-b".into();
    for index in 1..=4 {
        let checkout = format!("/work/other-{index}");
        request.checkout = Some(checkout.clone());
        let result = book.reserve_fixture(&request, Path::new(&checkout), &[], 102);
        if index == 4 {
            assert_eq!(result.unwrap_err().code, ErrorCode::LimitReached);
        } else {
            assert!(result.unwrap().1);
        }
    }
}

#[cfg(unix)]
pub(in crate::cloud) fn google_launch_fixture(dir: &Path) -> impl Fn() -> Machines + '_ {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::create_dir_all(dir).unwrap();
    let cli = dir.join("gcloud");
    std::fs::write(
        &cli,
        r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
operation() {
  printf '{"id":"517","name":"fixture-insert","operationType":"insert","zone":"%s","selfLink":"%s/operations/fixture-insert","targetLink":"%s/instances/%s",%s}' "$scope" "$scope" "$scope" "$name" "$1"
}
case "$2:$3" in
  disks:list) cat disks; exit 0 ;;
  images:list) cat images; exit 0 ;;
  operations:describe) echo read >> operation-reads; cat operation; exit 0 ;;
esac
case "$3" in
  list) cat inventory ;;
  describe) cat instance ;;
  get-serial-port-output) cat serial; cp after-serial instance ;;
  create)
    name=$4
    while [ "$#" -gt 0 ]; do
      if [ "$1" = --labels ]; then printf '%s' "$2" > labels; fi
      if [ "$1" = --termination-time ]; then expiry=$2; fi
      if [ "$1" = --zone ]; then zone=$2; fi
      shift
    done
    echo "$zone" >> attempted-zones
    if [ -f deny ]; then
      echo "ERROR: (gcloud.compute.instances.create) Could not fetch resource:" >&2
      cat deny >&2
      exit 1
    fi
    project="https://www.googleapis.com/compute/v1/projects/example-project"
    scope="$project/zones/$zone"
    result='"status":"PENDING"'
    if [ "$zone" = us-central1-b ]; then
      reply=$(cat first-zone-reply)
      case "$reply" in
        operation) operation '"status":"DONE","error":{"errors":[{"code":"POOL_CAPACITY_INSUFFICIENT"}]}' > operation ;;
        unreadable) printf '{' > operation ;;
        unreadable-insert) printf '{'; exit 0 ;;
        *) printf 'ERROR: (gcloud.compute.instances.create) %s\n' "$reply" >&2; exit 1 ;;
      esac
    else
      echo create >> writes
      image="https://www.googleapis.com/compute/v1/projects/debian-cloud/global/images/debian-12-fixture"
      disk="$scope/disks/worktree-boot"
      printf '[{"selfLink":"%s","sourceImage":"%s","sourceImageId":"302"}]' "$disk" "$image" > disks
      printf '[{"selfLink":"%s","family":"debian-12","id":"302"}]' "$image" > images
      labels=$(sed 's/=/":"/g;s/,/","/g' labels)
      cat > candidate <<EOF
{"id":"123456","name":"$name","zone":"$scope","selfLink":"$scope/instances/$name","labels":{"$labels"},
 "scheduling":{"terminationTime":"$expiry","instanceTerminationAction":"DELETE"},
 "disks":[{"boot":true,"autoDelete":true,"source":"$disk"}],"serviceAccounts":[],
 "metadata":{"items":[{"key":"enable-oslogin","value":"TRUE"}]},"machineType":"$scope/machineTypes/n2-standard-2",
 "networkInterfaces":[{"subnetwork":"$project/regions/us-central1/subnetworks/default","accessConfigs":[{"natIP":"192.0.2.9"}]}]}
EOF
      if [ -f first-zone-reply ]; then
        cp candidate instance
        result='"status":"DONE","targetId":"123456"'
      fi
    fi
    printf '[%s]\n' "$(operation "$result")" ;;
  *) exit 3 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(dir.join("inventory"), "[]").unwrap();
    move || {
        Machines::new(
            dir,
            Clis::in_dirs(vec![dir.to_owned()], std::time::Duration::from_secs(5)),
        )
    }
}

#[cfg(unix)]
fn google_launch_request(zone: &str) -> CloudMachineAsk {
    serde_json::from_value(serde_json::json!({
        "scope":{"project":"example-project","zone":zone},
        "worktree":"notes","checkout":"/work/task","machineType":"n2-standard-2","subnet":"default","ttlHours":1
    })).unwrap()
}

#[cfg(unix)]
#[tokio::test]
async fn google_zone_retry_requires_a_definitive_capacity_refusal() {
    let folder = Path::new("/work/task");
    let first = google_launch_request("us-central1-b");
    let retry = google_launch_request("us-central1-a");
    let exhausted = "The zone 'projects/example-project/zones/us-central1-b' does not have enough \
        resources available to fulfill the request. Try a different zone, or try again later.";
    let exhausted_with_details = "\
---
code: ZONE_RESOURCE_POOL_EXHAUSTED_WITH_DETAILS
errorDetails:
- errorInfo:
    domain: compute.googleapis.com
    metadata:
      vmType: n2-standard-2
      zone: us-central1-b
      zonesAvailable: us-central1-a
    reason: cpu_availability
message: A n2-standard-2 VM instance is currently unavailable in the us-central1-b
  zone, because of cpu_availability root cause(s). Consider trying your request in
  the us-central1-a zone(s), which currently has capacity to accommodate your request.";
    let localized = exhausted_with_details.replace(
        "- errorInfo:",
        "- localizedMessage:
    locale: en-US
    message: A n2-standard-2 VM instance is currently unavailable in the us-central1-b zone.
- errorInfo:",
    );
    let wrong_zone = localized.replace("zone: us-central1-b", "zone: us-central1-a");
    let pool_capacity = "The system can't create 1 instance(s) because there is not enough \
        resource(s) in the selected us-central1-b zone. Request fewer resources, select a \
        different machine type or zone, or use a reservation to secure the required capacity.";
    let mixed = format!("{pool_capacity}, Operation status unknown");
    for (reply, definitive) in [
        (exhausted, true),
        (exhausted_with_details, true),
        (pool_capacity, true),
        (mixed.as_str(), false),
        ("operation", true),
        ("unreadable", false),
        ("unreadable-insert", false),
        ("Connection reset", false),
        (wrong_zone.as_str(), false),
        (localized.as_str(), true),
    ] {
        let dir = Scratch::new();
        let start = google_launch_fixture(&dir.0);
        std::fs::write(dir.0.join("first-zone-reply"), reply).unwrap();
        let error = start().create(&first, folder).await.unwrap_err();
        assert_eq!(
            dir.0.join("operation-reads").exists(),
            matches!(reply, "operation" | "unreadable"),
            "{reply}"
        );
        let dispatched_token = || {
            std::fs::read_to_string(dir.0.join("labels"))
                .unwrap()
                .split(',')
                .find_map(|label| label.strip_prefix("tauminus-launch="))
                .filter(|token| !token.is_empty())
                .expect("gcloud create must receive a launch token")
                .to_owned()
        };
        let previous = dispatched_token();
        let next = start().create(&retry, folder).await;
        let attempts = std::fs::read_to_string(dir.0.join("attempted-zones")).unwrap();
        if definitive {
            assert_eq!(attempts, "us-central1-b\nus-central1-a\n", "{reply}");
            let machine = next.unwrap();
            assert_eq!(machine.scope, retry.scope);
            assert_eq!(machine.checkout.as_deref(), Some("/work/task"));
            assert_eq!(machine.original_instance_id.as_deref(), Some("123456"));
            assert_eq!(dispatched_token(), machine.client_token, "{reply}");
            assert_ne!(previous, machine.client_token, "{reply}");
        } else {
            assert!(
                next.unwrap_err().message.contains("already reserved"),
                "{reply}"
            );
            assert_eq!(attempts, "us-central1-b\n", "{reply}");
        }
        assert_eq!(
            error.message.contains("rejected"),
            definitive,
            "{reply}: {}",
            error.message
        );
    }
}

#[cfg(unix)]
#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one refused, lost and recovered create against the same ledger"
)]
async fn a_lost_google_create_response_recovers_the_owned_vm_without_a_second_paid_request() {
    let dir = Scratch::new();
    let start = google_launch_fixture(&dir.0);
    let ledger = dir.0.join("worktree-machines");
    let request = google_launch_request("us-central1-a");
    let folder = Path::new("/work/task");
    for refusal in [
        " - Required 'compute.subnetworks.use' permission for the selected subnet",
        " - Quota 'N2_CPUS' exceeded. Limit: 4 in region us-central1.",
    ] {
        std::fs::write(dir.0.join("deny"), refusal).unwrap();
        let denied = start().create(&request, folder).await.unwrap_err();
        assert!(denied.message.contains("rejected"), "{}", denied.message);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(ledger.join("reservations.json")).unwrap())
                .unwrap();
        assert_eq!(saved["reservations"], serde_json::json!([]));
    }
    std::fs::remove_file(dir.0.join("deny")).unwrap();
    let denied_labels = std::fs::read_to_string(dir.0.join("labels")).unwrap();
    assert!(start().create(&request, folder).await.is_err());
    assert_eq!(
        std::fs::read_to_string(dir.0.join("operation-reads")).unwrap(),
        "read\n"
    );
    assert!(
        start()
            .create(&request, folder)
            .await
            .unwrap_err()
            .message
            .contains("pending")
    );
    let labels = std::fs::read_to_string(dir.0.join("labels")).unwrap();
    assert_ne!(denied_labels, labels);
    let row: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.0.join("candidate")).unwrap()).unwrap();
    let token = row["labels"]["tauminus-launch"].as_str().unwrap();
    let name = row["name"].as_str().unwrap();
    let zone = row["zone"].as_str().unwrap();
    let subnet = row["networkInterfaces"][0]["subnetwork"].as_str().unwrap();
    let publish = |vm: &serde_json::Value| {
        std::fs::write(dir.0.join("instance"), serde_json::to_vec(vm).unwrap()).unwrap();
        std::fs::write(dir.0.join("inventory"), serde_json::to_vec(&[vm]).unwrap()).unwrap();
    };
    for (path, changed) in [
        ("/scheduling/terminationTime", serde_json::Value::Null),
        (
            "/scheduling/terminationTime",
            serde_json::json!("2020-01-01T00:00:00Z"),
        ),
        (
            "/scheduling/instanceTerminationAction",
            serde_json::json!("STOP"),
        ),
        (
            "/serviceAccounts",
            serde_json::json!([{"email":"synthetic@example.invalid"}]),
        ),
        ("/disks/0/autoDelete", serde_json::json!(false)),
        (
            "/disks/0/source",
            serde_json::json!(format!("{zone}/disks/replacement-boot")),
        ),
        (
            "/machineType",
            serde_json::json!(format!("{zone}/machineTypes/e2-standard-8")),
        ),
        (
            "/networkInterfaces/0/subnetwork",
            serde_json::json!(subnet.replace("default", "other")),
        ),
        ("/metadata/items/0/key", serde_json::json!("other")),
        ("/metadata/items/0/value", serde_json::json!("FALSE")),
    ] {
        let mut vm = row.clone();
        *vm.pointer_mut(path).unwrap() = changed;
        publish(&vm);
        assert!(start().create(&request, folder).await.is_err(), "{path}");
        let inventory = start().list(&request.scope).await.unwrap();
        let [listed] = inventory.machines.as_slice() else {
            panic!("missing cleanup row for {path}")
        };
        assert_eq!(listed.instance_id, "123456");
        assert_eq!(listed.original_instance_id, None);
        assert!(
            listed.cleanup_reason.is_some()
                && listed.checkout.is_none()
                && listed.project_id.is_none()
        );
        assert!(prepare_ssh(&start(), listed).await.is_err(), "{path}");
        assert!(!ledger.join("pins").exists());
    }
    publish(&row);
    let mut changed_after_listing = row.clone();
    changed_after_listing["scheduling"]["instanceTerminationAction"] = serde_json::json!("STOP");
    std::fs::write(
        dir.0.join("instance"),
        serde_json::to_vec(&changed_after_listing).unwrap(),
    )
    .unwrap();
    assert!(start().create(&request, folder).await.is_err());
    publish(&row);
    let pending = start()
        .list(&request.scope)
        .await
        .unwrap()
        .machines
        .pop()
        .unwrap();
    let cleanup = approved_termination(&start(), &pending, async |_| panic!("no cloud delete"))
        .await
        .unwrap_err();
    assert!(
        cleanup.message.contains("no recorded original instance ID"),
        "{}",
        cleanup.message
    );
    let recovered = start().create(&request, folder).await.unwrap();
    assert_eq!(recovered.instance_id, "123456");
    assert_eq!(recovered.client_token, token);
    assert_eq!(recovered.checkout.as_deref(), Some("/work/task"));
    assert!(recovered.cleanup_reason.is_none());
    assert_eq!(recovered.original_instance_id, None);
    let cleanup = approved_termination(&start(), &recovered, async |_| {
        panic!("GCE must never ask to dispatch a delete")
    })
    .await
    .unwrap_err();
    for value in [
        "Compute Engine",
        "example-project",
        "us-central1-a",
        name,
        "123456",
    ] {
        assert!(cleanup.message.contains(value), "{}", cleanup.message);
    }
    let key = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9";
    std::fs::write(
        dir.0.join("serial"),
        format!("TAUMINUS_GCE_HOST_KEY_V1 123456 {token} {key}\n"),
    )
    .unwrap();
    let mut moved = row.clone();
    moved["networkInterfaces"][0]["accessConfigs"][0]["natIP"] = serde_json::json!("192.0.2.18");
    std::fs::write(
        dir.0.join("after-serial"),
        serde_json::to_vec(&moved).unwrap(),
    )
    .unwrap();
    let ssh = prepare_ssh(&start(), &recovered).await.unwrap();
    assert_eq!(ssh.address, "192.0.2.18");
    assert_eq!(ssh.host_key, key);
    let mut replacement = row.clone();
    replacement["id"] = serde_json::json!("654321");
    publish(&replacement);
    let listed = start()
        .list(&request.scope)
        .await
        .unwrap()
        .machines
        .pop()
        .unwrap();
    assert!(
        listed
            .cleanup_reason
            .as_deref()
            .unwrap()
            .contains("different VM")
    );
    assert_eq!(listed.original_instance_id, None);
    assert!(start().current(&listed).await.is_err());
    let cleanup = approved_termination(&start(), &listed, async |_| panic!("no cloud delete"))
        .await
        .unwrap_err();
    assert!(
        cleanup.message.contains("no recorded original instance ID"),
        "{}",
        cleanup.message
    );
    assert!(start().create(&request, folder).await.is_err());
    assert_eq!(
        std::fs::read_to_string(dir.0.join("writes")).unwrap(),
        "create\n"
    );
}

#[tokio::test]
async fn google_cleanup_uses_the_insert_target_and_distrusts_legacy_name_receipts() {
    let dir = Scratch::new();
    let folder = Path::new("/work/google");
    let request: CloudMachineAsk = serde_json::from_value(serde_json::json!({
        "scope":{"project":"example-project","zone":"us-central1-a"},
        "worktree":"example","machineType":"e2-micro","subnet":"default","ttlHours":1
    }))
    .unwrap();
    let mut book = Book::open(&dir.0.join("worktree-machines")).unwrap();
    let (launch, _) = book.reserve_fixture(&request, folder, &[], 100).unwrap();
    let (ec2, _) = book
        .reserve_fixture(&ask("legacy-ec2"), Path::new("/work/ec2"), &[], 100)
        .unwrap();
    let ledger = dir.0.join("worktree-machines/reservations.json");
    let mut legacy: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
    let replacement = Receipt {
        scope: request.scope.clone(),
        worktree: launch.worktree.clone(),
        client_token: launch.client_token.clone(),
        expires_at: launch.expires_at,
        instance_id: "904282".into(),
        address: None,
        gce_settings: Some(tauminus_cloud::gce::GceSettings {
            machine_type: "e2-micro".into(),
            subnet: "default".into(),
        }),
    };
    book.record_gce_insert(&launch.client_token, "904281")
        .unwrap();
    drop(book);
    let mut book = Book::open(&dir.0.join("worktree-machines")).unwrap();
    let listed = book.view(&replacement).unwrap();
    assert_eq!(listed.original_instance_id.as_deref(), Some("904281"));
    assert_eq!(listed.instance_id, "904282");
    assert!(listed.project_id.is_none() && listed.cleanup_reason.is_some());
    assert!(
        book.observed(&replacement, 101, ReceiptSource::Inventory)
            .is_err()
    );
    assert!(
        book.reserve_fixture(&request, folder, std::slice::from_ref(&replacement), 101)
            .is_err()
    );
    drop(book);
    let service = Machines::new(
        &dir.0,
        Clis::in_dirs(vec![], std::time::Duration::from_secs(1)),
    );
    let cleanup = approved_termination(&service, &listed, async |_| panic!("no GCE delete"))
        .await
        .unwrap_err();
    assert!(
        cleanup.message.contains("inventory ID 904282")
            && cleanup.message.contains("original instance ID 904281")
    );

    for (r, id) in legacy["reservations"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .zip(["904282", "i-01234567"])
    {
        r.as_object_mut().unwrap().remove("gce_insert_confirmed");
        r["instance_id"] = serde_json::json!(id);
        r["create_confirmed"] = serde_json::json!(true);
    }
    std::fs::write(&ledger, serde_json::to_vec(&legacy).unwrap()).unwrap();
    let mut book = Book::open(&dir.0.join("worktree-machines")).unwrap();
    assert_eq!(
        book.original_id(&ec2.scope, &ec2.client_token),
        Some("i-01234567")
    );
    book.observed(&replacement, 102, ReceiptSource::Inventory)
        .unwrap();
    let listed = book.view(&replacement).unwrap();
    assert_eq!(listed.original_instance_id, None);
    drop(book);
    let cleanup = approved_termination(&service, &listed, async |_| panic!("no GCE delete"))
        .await
        .unwrap_err();
    assert!(cleanup.message.contains("no recorded original instance ID"));
}

#[cfg(unix)]
mod digitalocean;
