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
        out(dict(Reservations=[]))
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
            out(dict(OwnerId='123456789012',Instances=[row]))
        else:out({})
    else:sys.exit(3)
else:
    scope='/subscriptions/11111111-2222-3333-4444-555555555555/resourceGroups/rg/providers/Microsoft.DevTestLab/labs/lab'
    if args[:2]==['lab','show']:out(dict(id=scope,location='eastus',uniqueIdentifier='11111111-2222-3333-4444-aaaaaaaaaaaa'))
    elif args[:3]==['lab','vm','list']:out([])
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
    serde_json::from_value(json!({"scope":{"subscription":"11111111-2222-3333-4444-555555555555","group":"rg","lab":"lab"},"project":project,"checkout":checkout,"image":"Canonical:ubuntu:server:latest","size":"Standard_B2s","network":"labnet","subnet":"workers","login":"worker","publicKey":"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIF/+r8x67ZzAUv8IZLLT72pEjQB+3gWVHhYNz4Cwkcb9","ttlHours":1})).unwrap()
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
