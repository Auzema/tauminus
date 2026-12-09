// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Fixture, approved, aws_ask, azure, azure_ask, machines};
use crate::cloud::managed::{self, Managed, ManagedAsk};
use crate::ipc::CommandError;
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};
use tauminus_cloud::{
    Clis,
    managed::{Reply, Request},
};
use tauminus_managed::{
    Fault, Record, Service, http,
    provider::{LaunchFailure, Observed, Provider},
};

const TOKEN: &str = "fixture-token-for-local-managed-admission-only";

#[derive(Default)]
struct State {
    vms: HashMap<String, bool>,
    failure: Option<LaunchFailure>,
    terminated: Vec<String>,
}
#[derive(Clone, Default)]
struct Vms(Rc<RefCell<State>>);
impl Provider for Vms {
    fn configuration(&self) -> &str {
        "local-fixture"
    }
    async fn create(&self, r: &Record) -> Result<String, LaunchFailure> {
        let mut state = self.0.borrow_mut();
        let failure = state.failure.take();
        if failure == Some(LaunchFailure::Rejected) {
            return Err(LaunchFailure::Rejected);
        }
        assert!(
            state.vms.insert(r.id.clone(), false).is_none(),
            "second allocation"
        );
        failure.map_or_else(|| Ok(r.id.clone()), Err)
    }
    async fn observe(&self, r: &Record) -> Result<Observed, Fault> {
        Ok(match self.0.borrow().vms.get(&r.id) {
            Some(true) => Observed::Terminated(r.id.clone()),
            Some(false) => Observed::Active(r.id.clone()),
            None => Observed::Absent,
        })
    }
    async fn terminate(&self, r: &Record, id: &str) -> Result<(), Fault> {
        assert_eq!(r.id, id);
        self.0.borrow_mut().terminated.push(id.into());
        Ok(())
    }
    async fn connection(&self, _: &Record, _: &str) -> Result<(std::net::IpAddr, String), Fault> {
        Err(Fault::Unavailable)
    }
}
async fn server(
    root: &Path,
    bind: &str,
    vms: &Vms,
) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    let listener = tokio::net::TcpListener::bind(bind).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let svc = Service::open(&root.join("operator"), "fixture", vms.clone()).unwrap();
    (
        url,
        tokio::task::spawn_local(http::serve(listener, svc, TOKEN, http::unix_seconds)),
    )
}
async fn stop(task: tokio::task::JoinHandle<std::io::Result<()>>) {
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}
fn client(f: &Fixture, endpoint: &str) -> Managed {
    Managed::fixture(
        f.root.path().join("managed-worktree-machines"),
        endpoint,
        TOKEN,
    )
}
fn checkout(f: &Fixture, name: &str) -> PathBuf {
    let path = f.root.path().join("work").join(name);
    std::fs::create_dir_all(&path).unwrap();
    std::fs::canonicalize(path).unwrap()
}
async fn launch(f: &Fixture, endpoint: &str, path: &Path) -> Result<Value, CommandError> {
    let ask: ManagedAsk =
        serde_json::from_value(json!({"projectId":"project-a","checkout":null,"ttlHours":1}))
            .unwrap();
    let clis = Clis::in_dirs(vec![f.root.path().into()], Duration::from_secs(10));
    let lease = managed::approved_create_with_clis(
        &client(f, endpoint),
        &clis,
        &ask,
        || async { Ok(path.to_owned()) },
        approved,
    )
    .await?;
    Ok(serde_json::to_value(lease).unwrap())
}
async fn own(f: &Fixture, endpoint: &str, path: &Path, aws: bool) -> Result<(), CommandError> {
    let (mut ec2, mut azure) = f.clients();
    ec2.directories.managed = client(f, endpoint);
    azure.directories.managed = client(f, endpoint);
    if aws {
        machines::approved_create(&ec2, &aws_ask(), || async { Ok(path.to_owned()) }, approved)
            .await?;
    } else {
        azure::create(
            &azure,
            &azure_ask(Some(path.to_str().unwrap())),
            || async { Ok(path.to_owned()) },
            approved,
        )
        .await?;
    }
    Ok(())
}

#[tokio::test]
async fn managed_ambiguity_blocks_both_clis_across_restart_until_exact_operator_cleanup() {
    tokio::task::LocalSet::new()
        .run_until(async {
            for aws in [false, true] {
                let f = Fixture::new();
                let vms = Vms::default();
                let (url, first) = server(f.root.path(), "127.0.0.1:0", &vms).await;
                let path = checkout(&f, "project");
                let sibling = checkout(&f, "sibling");
                f.mode("success");
                vms.0.borrow_mut().failure = Some(LaunchFailure::Uncertain);
                assert!(launch(&f, &url, &path).await.is_err());
                assert_eq!(vms.0.borrow().vms.len(), 1);
                stop(first).await;
                let (url, restarted) =
                    server(f.root.path(), url.trim_start_matches("http://"), &vms).await;
                assert!(own(&f, &url, &path, aws).await.is_err());
                assert!(f.writes("aws-writes").is_empty() && f.writes("azure-writes").is_empty());
                let selected = launch(&f, &url, &path).await.unwrap();
                let id = selected["leaseId"].as_str().unwrap();
                let cid = selected["checkoutId"].as_str().unwrap();
                let other = launch(&f, &url, &sibling).await.unwrap();
                assert_ne!(other["checkoutId"], cid);
                assert_eq!(vms.0.borrow().vms.len(), 2);
                let remote = client(&f, &url);
                assert!(
                    remote
                        .call(&Request::Remove {
                            checkout_id: other["checkoutId"].as_str().unwrap().into(),
                            lease_id: id.into()
                        })
                        .await
                        .is_err()
                );
                assert!(vms.0.borrow().terminated.is_empty());
                assert_eq!(
                    remote
                        .call(&Request::Remove {
                            checkout_id: cid.into(),
                            lease_id: id.into()
                        })
                        .await
                        .unwrap(),
                    Reply::Removed
                );
                assert!(own(&f, &url, &path, aws).await.is_err());
                assert_eq!(vms.0.borrow().terminated, [id]);
                *vms.0.borrow_mut().vms.get_mut(id).unwrap() = true;
                own(&f, &url, &path, aws).await.unwrap();
                assert_eq!(
                    f.writes(if aws { "aws-writes" } else { "azure-writes" })
                        .len(),
                    1
                );
                assert!(own(&f, &url, &sibling, aws).await.is_err());
                assert_eq!(
                    vms.0.borrow().vms.get(other["leaseId"].as_str().unwrap()),
                    Some(&false)
                );
                stop(restarted).await;
            }
        })
        .await;
}

#[tokio::test]
async fn own_cli_reservations_block_managed_after_restart_without_blocking_siblings() {
    tokio::task::LocalSet::new()
        .run_until(async {
            for aws in [false, true] {
                let f = Fixture::new();
                let vms = Vms::default();
                let (url, task) = server(f.root.path(), "127.0.0.1:0", &vms).await;
                let path = checkout(&f, "project");
                let sibling = checkout(&f, "sibling");
                f.mode("success");
                own(&f, &url, &path, aws).await.unwrap();
                f.mode("active");
                assert!(launch(&f, &url, &path).await.is_err());
                assert!(vms.0.borrow().vms.is_empty());
                assert!(launch(&f, &url, &sibling).await.is_ok());
                f.mode(if aws { "terminated" } else { "absent" });
                assert!(launch(&f, &url, &path).await.is_ok());
                assert_eq!(vms.0.borrow().vms.len(), 2);
                assert_eq!(
                    f.writes(if aws { "aws-writes" } else { "azure-writes" })
                        .len(),
                    1
                );
                stop(task).await;
            }
        })
        .await;
}

#[tokio::test]
async fn definitive_refusal_releases_checkout_and_a_fenced_late_create_cannot_allocate() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let f = Fixture::new();
            let vms = Vms::default();
            let (url, task) = server(f.root.path(), "127.0.0.1:0", &vms).await;
            let path = checkout(&f, "project");
            f.mode("success");
            vms.0.borrow_mut().failure = Some(LaunchFailure::Rejected);
            assert!(launch(&f, &url, &path).await.is_err());
            assert!(vms.0.borrow().vms.is_empty());
            own(&f, &url, &path, false).await.unwrap();
            assert_eq!(f.writes("azure-writes").len(), 1);
            let remote = client(&f, &url);
            let approved_at = http::unix_seconds();
            let checkout_id = "cd".repeat(32);
            let approval_id = "ab".repeat(16);
            assert!(matches!(
                remote
                    .call(&Request::ReconcileApproval {
                        checkout_id: checkout_id.clone(),
                        approval_id: approval_id.clone(),
                        approved_at
                    })
                    .await
                    .unwrap(),
                Reply::Admission { lease: None, .. }
            ));
            assert!(
                remote
                    .call(&Request::Create {
                        checkout_id,
                        ttl_hours: 1,
                        approval_id,
                        approved_at
                    })
                    .await
                    .is_err()
            );
            assert!(vms.0.borrow().vms.is_empty());
            stop(task).await;
        })
        .await;
}
