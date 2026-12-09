// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::provider::Ec2Scope;
use super::*;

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
#[tokio::test]
async fn invalid_requests_never_run_and_only_a_fresh_definitive_rejection_releases_the_token() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new();
    std::fs::create_dir_all(&dir.0).unwrap();
    let aws = dir.0.join("aws");
    std::fs::write(&aws, r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$*" in
*export-credentials*) echo '{"Version":1,"AccessKeyId":"fixture-id","SecretAccessKey":"fixture-secret","SessionToken":"fixture-session"}' ;;
*get-caller-identity*) echo '{"Account":"123456789012"}' ;;
*describe-instances*) echo '{"Reservations":[]}' ;;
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
      printf '{"OwnerId":"123456789012","Instances":[{"InstanceId":"i-01234567","ClientToken":"%s","Tags":[{"Key":"tauminus:managed","Value":"worktree-v1"},{"Key":"tauminus:worktree","Value":"project-a"},{"Key":"tauminus:launch","Value":"%s"},{"Key":"tauminus:expires","Value":"%s"}]}]}\n' "$token" "$token" "$expiry"
      ;;
  esac ;;
*) exit 3 ;;
esac
"#).unwrap();
    std::fs::set_permissions(&aws, std::fs::Permissions::from_mode(0o700)).unwrap();
    let ledger = dir.0.join("book");
    let service = Machines::new(
        ledger.clone(),
        Clis::in_dirs(vec![dir.0.clone()], std::time::Duration::from_secs(5)),
    );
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
        .reserve(&request, Path::new("/original"), &[], 10)
        .unwrap()
        .0;
    let before = std::fs::read(&ledger).unwrap();
    let unrelated = dir.0.join("pending-unrelated.json");
    std::fs::write(&unrelated, b"unrelated").unwrap();
    let size = std::fs::read_dir(&dir.0).unwrap().count();
    let too_long = PathBuf::from("x".repeat(512 * 1024));
    assert!(
        book.reserve(&ask("large"), &too_long, &[], 20)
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
            .reserve(&request, Path::new("/original"), &[], 30)
            .unwrap()
            .0,
        original
    );
    assert!(
        restored
            .reserve(&ask("large"), Path::new("/corrected"), &[], 30)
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
        .reserve(&first, folder, &[], 10)
        .unwrap();
    assert!(fresh);
    let mut after = Book::open(&dir.0).unwrap();
    assert!(Book::open(&dir.0).is_err());
    assert_eq!(
        after.reserve(&first, folder, &[], 20).unwrap(),
        (launch, false)
    );
    assert!(
        after
            .reserve(&first, Path::new("/replacement"), &[], 20)
            .is_err()
    );
    for i in 1..4 {
        let mut next = ask(&format!("project-{i}"));
        aws_scope(&mut next.scope).profile = "alias".into();
        after
            .reserve(&next, &PathBuf::from(format!("/work/{i}")), &[], 20)
            .unwrap();
    }
    assert!(
        after
            .reserve(&ask("project-5"), Path::new("/fifth"), &[], 20)
            .is_err()
    );
    assert_eq!(after.scopes().len(), 2);
    assert!(after.reserve(&first, folder, &[], 3611).is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn a_shutdown_ack_keeps_an_expired_reservation_until_ec2_confirms_termination() {
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new();
    let ledger = dir.0.join("book");
    let request = ask("project-a");
    let folder = Path::new("/work/a");
    let mut book = Book::open(&ledger).unwrap();
    let (launch, _) = book
        .reserve(&request, folder, &[], now().unwrap() - 7200)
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
        ledger.clone(),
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
    use tauminus_cloud::machines::Ec2LaunchState::{Absent, Active, Terminated};

    let dir = Scratch::new();
    let mut book = Book::open(&dir.0).unwrap();
    let request = ask("project-a");
    let folder = Path::new("/work/a");
    let (launch, _) = book.reserve(&request, folder, &[], 10).unwrap();
    use std::future::ready;
    book.reconcile(&request, folder, &[], 20, |scope, token| {
        assert_eq!(scope, launch.scope);
        assert_eq!(token, launch.client_token);
        ready(Ok(Absent))
    })
    .await
    .unwrap();
    assert_eq!(
        book.reserve(&request, folder, &[], 20).unwrap(),
        (launch.clone(), false)
    );
    let corrected = setting(&request, "instanceType", "t3.small");
    assert!(book.reserve(&corrected, folder, &[], 20).is_err());
    assert!(
        book.reconcile(&request, folder, &[], 5000, |_, _| ready(Ok(Active)))
            .await
            .is_err()
    );
    assert!(
        book.reconcile(&request, folder, &[], 5000, |_, _| ready(Err(
            "partial inventory".into()
        )))
        .await
        .is_err()
    );
    book.reconcile(&request, folder, &[], 4199, |_, _| ready(Ok(Absent)))
        .await
        .unwrap();
    assert!(book.reserve(&corrected, folder, &[], 4199).is_err());
    book.reconcile(&request, folder, &[], 4210, |_, _| ready(Ok(Absent)))
        .await
        .unwrap();
    let (replacement, fresh) = book.reserve(&corrected, folder, &[], 4210).unwrap();
    assert!(fresh);
    assert_ne!(replacement.client_token, launch.client_token);
    book.observed(
        &Receipt {
            scope: replacement.scope.clone(),
            worktree: corrected.worktree.clone(),
            expires_at: replacement.expires_at,
            instance_id: "i-01234567".into(),
            address: None,
            client_token: replacement.client_token.clone(),
        },
        4210,
    )
    .unwrap();
    drop(book);
    let mut book = Book::open(&dir.0).unwrap();
    assert!(
        book.reconcile(&corrected, folder, &[], 4300, |_, _| ready(Ok(Absent)))
            .await
            .is_err()
    );
    book.reconcile(&corrected, folder, &[], 4300, |_, _| ready(Ok(Terminated)))
        .await
        .unwrap();
    assert!(book.reserve(&request, folder, &[], 4300).unwrap().1);
}

#[test]
fn console_pin_is_immutable_and_the_config_requires_it() {
    let dir = Scratch::new();
    let m = Receipt {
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
fn openssh_resolves_the_generated_config_and_finds_the_console_key() {
    let dir = Scratch::new();
    let m = Receipt {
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
        dir.0.clone(),
        Clis::in_dirs(Vec::new(), std::time::Duration::from_secs(1)),
    );
    let request = ask("project-a");
    let result = approved_create(
        &service,
        &request,
        || std::future::ready(Ok(PathBuf::from("/work/a"))),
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
            std::future::ready(Ok(PathBuf::from(if n == 0 {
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
        .reserve(&parent, Path::new("/work/notes"), &[], 10)
        .unwrap();
    assert_eq!(primary.worktree, parent.worktree);
    let first_path = Path::new(first.checkout.as_deref().unwrap());
    let second_path = Path::new(second.checkout.as_deref().unwrap());
    let (one, _) = book.reserve(&first, first_path, &[], 11).unwrap();
    let (two, _) = book.reserve(&second, second_path, &[], 12).unwrap();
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
    let (retry, fresh) = book.reserve(&first, first_path, &[], 30).unwrap();
    assert!(!fresh);
    assert_eq!(retry, one);
    let machine = Receipt {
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
        let (_, fresh) = book.reserve(&r, Path::new(&r.worktree), &[], 100).unwrap();
        assert!(fresh);
    }
    let mut next = ask("new");
    aws_scope(&mut next.scope).account = "999999999999".into();
    assert!(book.reserve(&next, Path::new("new"), &[], 101).is_err());
    let scope = book.scopes()[0].clone();
    for state in [Absent, Active] {
        assert!(
            book.forget(&scope, 101, |_, _| ready(Ok(state)))
                .await
                .is_err()
        );
    }
    assert!(
        book.forget(&scope, 101, |_, _| ready(Err("partial lookup".into())))
            .await
            .is_err()
    );
    assert_eq!(book.scopes().len(), 32);
    book.forget(&scope, 101, |s, token| {
        assert_eq!(s, scope);
        assert!(!token.is_empty());
        ready(Ok(Terminated))
    })
    .await
    .unwrap();
    drop(book);
    let mut recovered = Book::open(&dir.0).unwrap();
    assert!(!recovered.scopes().contains(&scope));
    assert!(
        recovered
            .reserve(&next, Path::new("new"), &[], 102)
            .unwrap()
            .1
    );
}

#[tokio::test]
async fn google_confirmation_and_project_quota_survive_a_restart_and_zone_change() {
    let dir = Scratch::new();
    let service = Machines::new(
        dir.0.clone(),
        Clis::in_dirs(vec![], std::time::Duration::from_secs(1)),
    );
    let mut request: CloudMachineAsk = serde_json::from_value(serde_json::json!({
        "scope":{"project":"example-project","zone":"us-central1-a"},
        "worktree":"example","checkout":"/work/task-a","machineType":"e2-micro","subnet":"default","ttlHours":1
    })).unwrap();
    let denied = approved_create(
        &service,
        &request,
        || std::future::ready(Ok(PathBuf::from("/work/task-a"))),
        async |message| {
            for expected in [
                "billable Google Cloud",
                "example-project",
                "us-central1-a",
                "e2-micro",
                "default",
                "/work/task-a",
                "1 hours",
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
        .reserve(&request, path, &[], 100)
        .unwrap();
    assert!(fresh);
    let mut book = Book::open(&dir.0).unwrap();
    assert_eq!(
        book.reserve(&request, path, &[], 101).unwrap(),
        (first, false)
    );
    assert!(book.reserve(&ask("ec2"), path, &[], 101).is_err());
    let CloudMachineScope::Google(ref mut scope) = request.scope else {
        panic!("expected Google scope")
    };
    scope.zone = "us-central1-b".into();
    for index in 1..=4 {
        let checkout = format!("/work/other-{index}");
        request.checkout = Some(checkout.clone());
        let result = book.reserve(&request, Path::new(&checkout), &[], 102);
        if index == 4 {
            assert_eq!(result.unwrap_err().code, ErrorCode::LimitReached);
        } else {
            assert!(result.unwrap().1);
        }
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_lost_google_create_response_recovers_the_owned_vm_without_a_second_paid_request() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = Scratch::new();
    std::fs::create_dir_all(&dir.0).unwrap();
    let cli = dir.0.join("gcloud");
    std::fs::write(
        &cli,
        r#"#!/bin/sh
set -eu
cd "$(dirname "$0")"
case "$3" in
  list) cat inventory ;;
  create)
    echo create >> writes
    while [ "$#" -gt 0 ]; do
      if [ "$1" = --labels ]; then printf '%s' "$2" > labels; fi
      shift
    done
    printf 'interrupted receipt' ;;
  *) exit 3 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&cli, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(dir.0.join("inventory"), "[]").unwrap();
    let ledger = dir.0.join("ledger");
    let start = || {
        Machines::new(
            ledger.clone(),
            Clis::in_dirs(vec![dir.0.clone()], std::time::Duration::from_secs(5)),
        )
    };
    let request: CloudMachineAsk = serde_json::from_value(serde_json::json!({
        "scope":{"project":"example-project","zone":"us-central1-a"},
        "worktree":"notes","checkout":"/work/task","machineType":"e2-micro","subnet":"default","ttlHours":1
    })).unwrap();
    let folder = Path::new("/work/task");
    assert!(start().create(&request, folder).await.is_err());
    assert!(
        start()
            .create(&request, folder)
            .await
            .unwrap_err()
            .message
            .contains("pending")
    );
    let labels = std::fs::read_to_string(dir.0.join("labels")).unwrap();
    let fields: std::collections::BTreeMap<_, _> = labels
        .split(',')
        .map(|s| s.split_once('=').unwrap())
        .collect();
    let token = fields["tauminus-launch"];
    let zone = "https://www.googleapis.com/compute/v1/projects/example-project/zones/us-central1-a";
    let name = format!("tauminus-{token}");
    let inventory = serde_json::json!([{"id":"123456", "name":name, "zone":zone,
        "selfLink":format!("{zone}/instances/{name}"), "labels":fields}]);
    std::fs::write(
        dir.0.join("inventory"),
        serde_json::to_vec(&inventory).unwrap(),
    )
    .unwrap();
    let recovered = start().create(&request, folder).await.unwrap();
    assert_eq!(recovered.instance_id, "123456");
    assert_eq!(recovered.client_token, token);
    assert_eq!(recovered.checkout.as_deref(), Some("/work/task"));
    assert_eq!(
        std::fs::read_to_string(dir.0.join("writes")).unwrap(),
        "create\n"
    );
}
