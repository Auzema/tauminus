// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::super::{
    azure::{self, Azure, AzureAsk},
    machines::{self, CloudMachineAsk, Machines},
};
use crate::ipc::{CommandError, ErrorCode};
use serde_json::json;
use tauminus_cloud::Clis;

const FIXTURE: &str = r#"#!/usr/bin/env python3
import json, pathlib, sys, time
root=pathlib.Path(__file__).parent
args=sys.argv[1:]
arg=lambda key: args[args.index(key)+1]
def out(value): print(json.dumps(value))
def record(name, value):
    with (root/name).open('a') as f: print(value,file=f)
def mode():
    return (root/'mode').read_text()
if pathlib.Path(__file__).name=='aws':
    if 'export-credentials' in args:out(dict(Version=1,AccessKeyId='fixture-id',SecretAccessKey='fixture-secret',SessionToken='fixture-session'))
    elif 'get-caller-identity' in args:out({'Account':'123456789012'})
    elif 'describe-instances' in args:
        filters=' '.join(args)
        if 'Name=client-token,Values=' in filters:
            token=filters.split('Name=client-token,Values=')[1].split()[0]
            record('tokens-probed',token)
            if mode()=='failed':sys.exit(9)
            if mode() in ['terminated','active','shutting-down','replacement']:
                row=dict(ClientToken=token,InstanceId='i-00000002' if mode()=='replacement' else 'i-00000001',State={'Name':'running' if mode()=='active' else ('shutting-down' if mode()=='shutting-down' else 'terminated')})
                out(dict(Reservations=[dict(OwnerId='123456789012',Instances=[row])]))
                sys.exit()
        if mode()=='visible' and 'Name=client-token,Values=' not in filters:
            out(dict(Reservations=[dict(OwnerId='123456789012',Instances=[json.loads((root/'aws-vm').read_text())])]))
        else:out(dict(Reservations=[]))
    elif 'run-instances' in args:
        token=arg('--client-token')
        record('aws-writes',token)
        if mode()=='pause':
            for _ in range(600):
                if (root/'resume').exists():break
                time.sleep(0.02)
        if mode()=='success':
            tags=arg('--tag-specifications')
            expiry=tags.split('Key=tauminus:expires,Value=')[1].split('}')[0]
            row=dict(InstanceId='i-00000001',ClientToken=token,Tags=[dict(Key='tauminus:'+k,Value=v) for k,v in [('managed','worktree-v1'),('worktree',tags.split('Key=tauminus:worktree,Value=')[1].split('}')[0]),('launch',token),('expires',expiry)]])
            row['State']={'Name':'running'}
            (root/'aws-vm').write_text(json.dumps(row))
            out(dict(OwnerId='123456789012',Instances=[row]))
        else:out({})
    else:sys.exit(3)
else:
    scope='/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/rg/providers/Microsoft.DevTestLab/labs/lab'
    lab=arg('--name') if args[:2]==['lab','show'] else (arg('--lab-name') if '--lab-name' in args else 'lab')
    scope=scope.rsplit('/',1)[0]+'/'+lab
    if args[:2]==['lab','show']:out(dict(id=scope,location='eastus',uniqueIdentifier='11111111-2222-3333-4444-aaaaaaaaaaaa'))
    elif args[:3]==['lab','vm','list']:
        record('azure-inventories',arg('--lab-name'))
        out([json.loads((root/'azure-vm').read_text())] if lab=='lab' and mode()=='visible' and (root/'azure-vm').exists() else [])
    elif args[:2]==['resource','show']:
        record('azure-probes',arg('--ids'))
        if mode()=='absent':
            print('ERROR: (ResourceNotFound) No such VM.', file=sys.stderr);sys.exit(1)
        if mode()=='failed':sys.exit(9)
        out(dict(id=arg('--ids'),properties={'provisioningState':'Deleting' if mode()=='shutting-down' else 'Succeeded'}))
    elif args[:3]==['rest','--method','post']:
        body=json.loads(arg('--body'));record('azure-writes',body['name'])
        if mode()=='ambiguous':sys.exit(8)
        row=dict(id=scope+'/virtualMachines/'+body['name'],name=body['name'],tags=body['tags'],expirationDate=body['properties']['expirationDate'],uniqueIdentifier='11111111-2222-3333-4444-bbbbbbbbbbbb')
        (root/'azure-vm').write_text(json.dumps(row))
    elif args[:3]==['lab','vm','show']:print((root/'azure-vm').read_text())
    else:sys.exit(4)
"#;

struct Fixture {
    root: tempfile::TempDir,
    managed_credentials: std::cell::RefCell<std::collections::HashMap<String, String>>,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for name in ["aws", "az"] {
            let path = root.path().join(name);
            fs::write(&path, FIXTURE).unwrap();
            fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        Self {
            root,
            managed_credentials: Default::default(),
        }
    }
    fn mode(&self, value: &str) {
        fs::write(self.root.path().join("mode"), value).unwrap();
    }
    fn writes(&self, name: &str) -> Vec<String> {
        match fs::read_to_string(self.root.path().join(name)) {
            Ok(s) => s.lines().map(str::to_owned).collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => vec![],
            Err(e) => panic!("{e}"),
        }
    }
    fn clients(&self) -> (Machines, Azure) {
        let c = Clis::in_dirs(vec![self.root.path().into()], Duration::from_secs(20));
        (
            Machines::new(self.root.path(), c.clone()),
            Azure::new(self.root.path(), c),
        )
    }
}

fn aws_ask() -> CloudMachineAsk {
    serde_json::from_value(json!({"scope":{"profile":"dev","account":"123456789012","region":"eu-west-1"},"worktree":"project-a","checkout":null,"imageId":"ami-01234567","instanceType":"t3.micro","subnetId":"subnet-01234567","securityGroupId":"sg-01234567","keyName":"dev","ttlHours":1})).unwrap()
}
fn azure_ask(checkout: Option<&str>) -> AzureAsk {
    azure_project_ask("project-a", checkout)
}
fn azure_project_ask(project: &str, checkout: Option<&str>) -> AzureAsk {
    azure_lab_ask(project, checkout, "lab")
}
fn azure_lab_ask(project: &str, checkout: Option<&str>, lab: &str) -> AzureAsk {
    serde_json::from_value(json!({"scope":{"subscription":"11111111-2222-3333-4444-555555555555","group":"rg","lab":lab},"project":project,"checkout":checkout,"image":"Canonical:ubuntu:server:latest","size":"Standard_B2s","network":"labnet","subnet":"workers","login":"worker","publicKey":"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9","ttlHours":1})).unwrap()
}
fn project(root: &Path) -> PathBuf {
    let path = root.join("work/project");
    fs::create_dir_all(&path).unwrap();
    path
}
async fn approved(question: String) -> Result<(), CommandError> {
    assert!(question.contains("/work/"));
    Ok(())
}

#[tokio::test]
async fn aws_in_flight_and_ambiguous_after_restart_block_azure_until_the_native_token_settles() {
    let f = Fixture::new();
    let path = project(f.root.path());
    let folder = || async { Ok(machines::Checkout::fixture(path.clone())) };
    let (ec2, az) = f.clients();
    let a = aws_ask();
    let b = azure_ask(None);
    f.mode("pause");
    let creating = machines::approved_create(&ec2, &a, folder, approved);
    let concurrent = async {
        tokio::time::timeout(Duration::from_secs(12), async {
            while f.writes("aws-writes").is_empty() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        let decision = azure::create(&az, &b, folder, approved).await;
        fs::write(f.root.path().join("resume"), "").unwrap();
        assert!(decision.is_err());
        assert!(f.writes("azure-writes").is_empty());
    };
    let (result, ()) = tokio::join!(creating, concurrent);
    assert!(result.is_err());
    let writes = f.writes("aws-writes");
    assert_eq!(writes.len(), 1);
    let (_, restarted) = f.clients();
    for mode in ["failed", "empty", "active"] {
        f.mode(mode);
        assert!(
            azure::create(&restarted, &b, folder, approved)
                .await
                .is_err()
        );
        assert!(f.writes("azure-writes").is_empty());
    }
    assert!(f.writes("tokens-probed").iter().all(|s| s == &writes[0]));
    assert_eq!(f.writes("tokens-probed").len(), 3);
    f.mode("terminated");
    assert!(
        azure::create(&restarted, &b, folder, async |_| Err(CommandError::new(
            ErrorCode::Cancelled,
            "Declined"
        )))
        .await
        .is_err()
    );
    assert!(f.writes("azure-writes").is_empty());
    let vm = azure::create(&restarted, &b, folder, approved)
        .await
        .unwrap();
    assert_eq!(f.writes("azure-writes"), [vm.name]);
    assert_eq!(f.writes("aws-writes"), writes);
}

#[tokio::test]
async fn a_replaced_ec2_receipt_and_a_live_azure_checkout_retain_their_slots() {
    let f = Fixture::new();
    let path = project(f.root.path());
    let folder = || async { Ok(machines::Checkout::fixture(path.clone())) };
    let (ec2, az) = f.clients();
    f.mode("success");
    machines::approved_create(&ec2, &aws_ask(), folder, approved)
        .await
        .unwrap();
    f.mode("replacement");
    assert!(
        azure::create(&az, &azure_ask(None), folder, approved)
            .await
            .is_err()
    );
    assert!(f.writes("azure-writes").is_empty());
    // Distinct registered sibling checkouts in the same project have independent slots.
    let sibling = f.root.path().join("work/sibling");
    fs::create_dir(&sibling).unwrap();
    azure::create(
        &az,
        &azure_ask(sibling.to_str()),
        || async { Ok(machines::Checkout::fixture(sibling.to_owned())) },
        approved,
    )
    .await
    .unwrap();
    f.mode("terminated");
    azure::create(&az, &azure_ask(None), folder, approved)
        .await
        .unwrap();
    let (restarted, _) = f.clients();
    for mode in ["failed", "active"] {
        f.mode(mode);
        assert!(
            machines::approved_create(&restarted, &aws_ask(), folder, approved)
                .await
                .is_err()
        );
        assert_eq!(f.writes("aws-writes").len(), 1);
    }
    assert_eq!(f.writes("azure-writes").len(), 2);
    f.mode("absent");
    assert!(
        machines::approved_create(&restarted, &aws_ask(), folder, approved)
            .await
            .is_err()
    );
    assert_eq!(f.writes("aws-writes").len(), 2); // fixture now returns an ambiguous AWS reply
}

#[tokio::test]
async fn only_termination_of_the_original_ec2_id_allows_a_google_insert_after_restart() {
    let f = Fixture::new();
    let root = f.root.path();
    let path = project(root);
    let folder = || async { Ok(machines::Checkout::fixture(&path)) };
    let aws = aws_ask();
    let scope =
        serde_json::from_value(serde_json::to_value(&aws).unwrap()["scope"].clone()).unwrap();
    f.mode("success");
    let (first, _) = f.clients();
    machines::approved_create(&first, &aws, folder, approved)
        .await
        .unwrap();
    drop(first);
    let google = machines::tests::google_launch_fixture(root);
    fs::write(root.join("first-zone-reply"), "operation").unwrap();
    let ask = serde_json::from_value(json!({
        "scope":{"project":"example-project","zone":"us-central1-a"},"worktree":"project-a",
        "machineType":"n2-standard-2","subnet":"default","ttlHours":1
    }))
    .unwrap();
    let ledger = root.join("worktree-machines/reservations.json");
    let saved = fs::read(&ledger).unwrap();
    f.mode("replacement");
    let forget = google().forget(&scope).await.unwrap_err();
    assert!(forget.message.contains("different instance"), "{forget:?}");
    let denied = machines::approved_create(&google(), &ask, folder, approved)
        .await
        .unwrap_err();
    assert!(denied.message.contains("different instance"), "{denied:?}");
    assert_eq!(fs::read(&ledger).unwrap(), saved);
    assert!(f.writes("attempted-zones").is_empty());
    f.mode("terminated");
    machines::approved_create(&google(), &ask, folder, approved)
        .await
        .unwrap();
    assert_eq!(f.writes("attempted-zones"), ["us-central1-a"]);
    assert_eq!(f.writes("writes"), ["create"]);
    let aws_writes = f.writes("aws-writes");
    assert_eq!(aws_writes.len(), 1);
    assert_eq!(f.writes("tokens-probed"), vec![aws_writes[0].clone(); 3]);
}

mod managed;

#[test]
fn azure_retry_recovers_only_the_original_receipt_after_move_and_registration() {
    use crate::ipc_tests::{app, call};
    use crate::projects::{project_add, project_remove, project_set_path};
    use tauri::Manager as _;

    let f = Fixture::new();
    let original = project(f.root.path());
    let moved = original.with_file_name("moved");
    let (app, _scratch) = app("azure-retry-moved-checkout");
    let added = call(&app, "project_add", json!({"input":{"path":original}})).unwrap();
    let original_id = added["added"]["id"].as_str().unwrap();
    tauri::async_runtime::block_on(async {
        let launch_in = async |id: String, lab: &str| {
            let (_, azure) = f.clients();
            let projects = app.state::<crate::projects::ProjectsState>();
            azure::create(
                &azure,
                &azure_lab_ask(&id, None, lab),
                || machines::project_folder(&projects, &id, None),
                approved,
            )
            .await
        };
        let launch = |id| launch_in(id, "lab");
        f.mode("success");
        let first = launch(original_id.to_owned()).await.unwrap();
        let inventories_before_retry = f.writes("azure-inventories").len();
        fs::rename(&original, &moved).unwrap();
        project_set_path(
            app.state(),
            original_id.into(),
            moved.to_str().unwrap().into(),
        )
        .await
        .unwrap();
        fs::create_dir(&original).unwrap();
        f.mode("visible");
        let retry = launch(original_id.to_owned()).await.unwrap();
        assert_eq!(f.writes("azure-writes"), [first.name.clone()]);
        assert_eq!(retry.identity, first.identity);
        assert_eq!(retry.token, first.token);
        project_remove(app.state(), app.state(), original_id.into())
            .await
            .unwrap();
        let added = project_add(
            app.state(),
            serde_json::from_value(json!({"path":moved})).unwrap(),
        )
        .await
        .unwrap();
        let added = serde_json::to_value(added).unwrap();
        let new_id = added["added"]["id"].as_str().unwrap();
        assert_ne!(new_id, original_id);
        assert_eq!(launch(new_id.into()).await.unwrap().token, first.token);
        assert_eq!(
            &f.writes("azure-inventories")[inventories_before_retry..],
            ["lab", "lab"]
        );

        let ledger = f
            .root
            .path()
            .join("azure-worktree-machines/reservations.json");
        let saved = fs::read(&ledger).unwrap();
        assert!(launch_in(new_id.into(), "other-lab").await.is_err());
        assert_eq!(saved, fs::read(&ledger).unwrap());
        let receipt = f.root.path().join("azure-vm");
        let original_receipt = fs::read(&receipt).unwrap();
        let mut replaced: serde_json::Value = serde_json::from_slice(&original_receipt).unwrap();
        replaced["uniqueIdentifier"] = json!("11111111-2222-3333-4444-cccccccccccc");
        fs::write(&receipt, serde_json::to_vec(&replaced).unwrap()).unwrap();
        assert!(launch(new_id.into()).await.is_err());
        fs::write(receipt, original_receipt).unwrap();
        let ledger = f
            .root
            .path()
            .join("azure-worktree-machines/reservations.json");
        assert_eq!(saved, fs::read(&ledger).unwrap());
        let replacement = project_add(
            app.state(),
            serde_json::from_value(json!({"path":original})).unwrap(),
        )
        .await
        .unwrap();
        let replacement = serde_json::to_value(replacement).unwrap();
        assert!(
            launch(replacement["added"]["id"].as_str().unwrap().into())
                .await
                .is_err()
        );
        assert_eq!(saved, fs::read(&ledger).unwrap());
        let mut legacy: serde_json::Value = serde_json::from_slice(&saved).unwrap();
        legacy[0].as_object_mut().unwrap().remove("directory");
        let legacy = serde_json::to_vec(&legacy).unwrap();
        fs::write(&ledger, &legacy).unwrap();
        assert!(launch(new_id.into()).await.is_err());
        assert!(
            launch(replacement["added"]["id"].as_str().unwrap().into())
                .await
                .is_err()
        );
        assert_eq!(legacy, fs::read(&ledger).unwrap());
        assert_eq!(f.writes("azure-writes"), [first.name]);
    });
}

#[tokio::test]
async fn moved_and_replaced_checkouts_retry_only_the_original_ec2_or_google_instance() {
    let mut observed = Vec::new();
    for google in [false, true] {
        let f = Fixture::new();
        let original = project(f.root.path());
        let moved = original.with_file_name("moved");
        if google {
            let _client = machines::tests::google_launch_fixture(f.root.path());
            fs::write(f.root.path().join("first-zone-reply"), "operation").unwrap();
        }
        let launch = async |folder: &Path, project: &str| {
            let mut value = if google {
                json!({"scope":{"project":"example-project","zone":"us-central1-a"},"machineType":"n2-standard-2","subnet":"default","ttlHours":1})
            } else {
                serde_json::to_value(aws_ask()).unwrap()
            };
            value["worktree"] = project.into();
            let (client, _) = f.clients();
            let vm = machines::approved_create(
                &client,
                &serde_json::from_value(value).unwrap(),
                || std::future::ready(Ok(machines::Checkout::fixture(folder))),
                approved,
            )
            .await?;
            Ok::<_, CommandError>(serde_json::to_value(vm).unwrap())
        };
        f.mode("success");
        let first = launch(&original, "project-a").await.unwrap();
        if google {
            let row: serde_json::Value =
                serde_json::from_slice(&fs::read(f.root.path().join("candidate")).unwrap())
                    .unwrap();
            fs::write(f.root.path().join("inventory"), json!([row]).to_string()).unwrap();
        }
        fs::rename(&original, &moved).unwrap();
        fs::create_dir(&original).unwrap();
        f.mode("visible");
        let replacement_received_first = launch(&original, "project-a")
            .await
            .is_ok_and(|vm| vm["clientToken"] == first["clientToken"]);
        let retry_received_first = launch(&moved, "project-b").await.is_ok_and(|vm| {
            vm["clientToken"] == first["clientToken"] && vm["instanceId"] == first["instanceId"]
        });
        let writes = f.writes(if google { "writes" } else { "aws-writes" }).len();
        let ledger = f.root.path().join("worktree-machines/reservations.json");
        let mut saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
        saved["reservations"][0]
            .as_object_mut()
            .unwrap()
            .remove("directory");
        let legacy = serde_json::to_vec(&saved).unwrap();
        fs::write(&ledger, &legacy).unwrap();
        assert!(launch(&moved, "project-b").await.is_err());
        assert!(launch(&original, "project-a").await.is_err());
        assert_eq!(fs::read(&ledger).unwrap(), legacy);
        assert_eq!(
            f.writes(if google { "writes" } else { "aws-writes" }).len(),
            writes
        );
        observed.push((
            google,
            replacement_received_first,
            retry_received_first,
            writes,
        ));
    }
    assert_eq!(
        observed,
        [(false, false, true, 1), (true, false, true, 1)],
        "(Google, replacement got original VM, moved checkout recovered original VM, provider creates)"
    );
}
