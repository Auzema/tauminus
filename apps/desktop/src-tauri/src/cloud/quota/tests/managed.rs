// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Fixture, approved, aws_ask, azure, azure_ask, machines};
use crate::cloud::managed::{self, Managed, ManagedAsk};
use crate::ipc::{CommandError, ErrorCode};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    collections::HashMap,
    fs,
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
    fn configuration(&self) -> &'static str {
        "local-fixture"
    }
    fn create(&self, r: &Record) -> impl Future<Output = Result<String, LaunchFailure>> {
        let mut state = self.0.borrow_mut();
        let failure = state.failure.take();
        if failure == Some(LaunchFailure::Rejected) {
            return std::future::ready(Err(LaunchFailure::Rejected));
        }
        assert!(
            state.vms.insert(r.id.clone(), false).is_none(),
            "second allocation"
        );
        std::future::ready(failure.map_or_else(|| Ok(r.id.clone()), Err))
    }
    fn observe(&self, r: &Record) -> impl Future<Output = Result<Observed, Fault>> {
        std::future::ready(Ok(match self.0.borrow().vms.get(&r.id) {
            Some(true) => Observed::Terminated(r.id.clone()),
            Some(false) => Observed::Active(r.id.clone()),
            None => Observed::Absent,
        }))
    }
    fn terminate(&self, r: &Record, id: &str) -> impl Future<Output = Result<(), Fault>> {
        assert_eq!(r.id, id);
        self.0.borrow_mut().terminated.push(id.into());
        std::future::ready(Ok(()))
    }
    fn connection(
        &self,
        _: &Record,
        _: &str,
    ) -> impl Future<Output = Result<(std::net::IpAddr, String), Fault>> {
        std::future::ready(Err(Fault::Unavailable))
    }
}
async fn server(
    root: &Path,
    bind: &str,
    vms: &Vms,
) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    serve_as(root, bind, "operator", TOKEN, vms).await
}
async fn serve_as(
    root: &Path,
    bind: &str,
    account_dir: &str,
    token: &'static str,
    vms: &Vms,
) -> (String, tokio::task::JoinHandle<std::io::Result<()>>) {
    let listener = managed::tests::bind_fixture(bind).await;
    let url = format!("http://{}", listener.local_addr().unwrap());
    let svc = Service::open(&root.join(account_dir), "fixture", vms.clone()).unwrap();
    (
        url,
        tokio::task::spawn_local(http::serve(listener, svc, token, http::unix_seconds)),
    )
}
async fn stop(task: tokio::task::JoinHandle<std::io::Result<()>>) {
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
}
fn client(f: &Fixture, endpoint: &str) -> Managed {
    client_as(f, endpoint, TOKEN)
}
fn client_as(f: &Fixture, endpoint: &str, token: &str) -> Managed {
    let mut credentials = f.managed_credentials.borrow_mut();
    credentials.insert(endpoint.to_owned(), token.to_owned());
    Managed::fixture(
        f.root.path().join("managed-worktree-machines"),
        endpoint,
        &credentials,
    )
}
fn checkout(f: &Fixture, name: &str) -> PathBuf {
    let path = f.root.path().join("work").join(name);
    fs::create_dir_all(&path).unwrap();
    fs::canonicalize(path).unwrap()
}
async fn launch(f: &Fixture, endpoint: &str, path: &Path) -> Result<Value, CommandError> {
    launch_as(f, endpoint, path, TOKEN).await
}
async fn launch_as(
    f: &Fixture,
    endpoint: &str,
    path: &Path,
    token: &str,
) -> Result<Value, CommandError> {
    let ask: ManagedAsk =
        serde_json::from_value(json!({"projectId":"project-a","checkout":null,"ttlHours":1}))
            .unwrap();
    let clis = Clis::in_dirs(vec![f.root.path().into()], Duration::from_secs(10));
    let lease = managed::approved_create_with_clis(
        &client_as(f, endpoint, token),
        &clis,
        &tauminus_cloud::managed_http::Endpoint::parse(endpoint).unwrap(),
        &ask,
        || async { Ok(machines::Checkout::fixture(path.to_owned())) },
        approved,
    )
    .await?;
    Ok(serde_json::to_value(lease).unwrap())
}
async fn own(f: &Fixture, endpoint: &str, path: &Path, aws: bool) -> Result<(), CommandError> {
    own_as(f, endpoint, path, aws, TOKEN).await
}
async fn own_as(
    f: &Fixture,
    endpoint: &str,
    path: &Path,
    aws: bool,
    token: &str,
) -> Result<(), CommandError> {
    let (mut ec2, mut azure) = f.clients();
    ec2.directories.managed = client_as(f, endpoint, token);
    azure.directories.managed = client_as(f, endpoint, token);
    if aws {
        machines::approved_create(
            &ec2,
            &aws_ask(),
            || async { Ok(machines::Checkout::fixture(path.to_owned())) },
            approved,
        )
        .await?;
    } else {
        azure::create(
            &azure,
            &azure_ask(Some(path.to_str().unwrap())),
            || async { Ok(machines::Checkout::fixture(path.to_owned())) },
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
                assert_eq!(vms.0.borrow().terminated, Vec::<String>::new());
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
            let Reply::Identity { operator_id } = remote.call(&Request::Identity).await.unwrap()
            else {
                panic!("operator identity")
            };
            let checkout_id = "cd".repeat(32);
            let approval_id = "ab".repeat(16);
            assert!(matches!(
                remote
                    .call(&Request::ReconcileApproval {
                        operator_id,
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
                        operator_id: None,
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

async fn pre_upgrade_lease(
    f: &Fixture,
    desktop: &Managed,
    url: &str,
    project: &str,
    folder: &Path,
) -> tauminus_cloud::managed::Lease {
    // A pre-admission desktop retained only its installation namespace.
    let dir = f.root.path().join("managed-worktree-machines");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("installation"), [7; 16]).unwrap();
    let cid = desktop.checkout_id(project, folder).await.unwrap();
    let Reply::Lease { lease } = desktop
        .call(&Request::Create {
            operator_id: None,
            checkout_id: cid.clone(),
            ttl_hours: 1,
            approval_id: "ab".repeat(16),
            approved_at: http::unix_seconds(),
        })
        .await
        .unwrap()
    else {
        panic!("legacy launch")
    };
    let Reply::Identity { operator_id } = desktop.call(&Request::Identity).await.unwrap() else {
        panic!("historical ledger identity")
    };
    fs::write(
        dir.join("legacy-operators.json"),
        json!([{"endpoint":url,"operatorId":operator_id}]).to_string(),
    )
    .unwrap();
    lease
}

#[test]
fn re_registered_project_cannot_launch_azure_until_legacy_operator_confirms_cleanup() {
    use crate::ipc_tests::{app, call};
    use crate::projects::{ProjectsState, project_add, project_remove};
    use tauri::Manager as _;

    let f = Fixture::new();
    f.mode("success");
    let folder = checkout(&f, "registered");
    let (app, _scratch) = app("managed-legacy-registration");
    let input = json!({"path": folder});
    let original = call(&app, "project_add", json!({"input": input})).unwrap();
    let original = original["added"]["id"].as_str().unwrap();
    let projects = app.state::<ProjectsState>();
    tauri::async_runtime::block_on(tokio::task::LocalSet::new().run_until(async {
        let vms = Vms::default();
        let (url, first) = server(f.root.path(), "127.0.0.1:0", &vms).await;
        let desktop = client(&f, &url);
        let lease = pre_upgrade_lease(&f, &desktop, &url, original, &folder).await;
        let cid = lease.checkout_id.clone();
        project_remove(app.state(), app.state(), original.into())
            .await
            .unwrap();
        let added = project_add(app.state(), serde_json::from_value(input).unwrap())
            .await
            .unwrap();
        let added = serde_json::to_value(added).unwrap();
        let current = added["added"]["id"].as_str().unwrap();
        assert_ne!(original, current);
        assert_ne!(cid, desktop.checkout_id(current, &folder).await.unwrap());
        let ask = super::azure_project_ask(current, None);
        let launch = || async {
            let (_, mut azure) = f.clients();
            azure.directories.managed = client(&f, &url);
            azure::create(
                &azure,
                &ask,
                || machines::project_folder(&projects, current, None),
                approved,
            )
            .await
        };
        let result = launch().await;
        assert!(
            f.writes("azure-writes").is_empty(),
            "ARM received a launch for a live legacy lease"
        );
        assert!(result.is_err());
        stop(first).await;
        let (_, second) = server(f.root.path(), url.trim_start_matches("http://"), &vms).await;
        assert!(launch().await.is_err());
        desktop
            .call(&Request::Remove {
                checkout_id: cid,
                lease_id: lease.lease_id.clone(),
            })
            .await
            .unwrap();
        assert!(launch().await.is_err());
        assert_eq!(f.writes("azure-writes"), Vec::<String>::new());
        *vms.0.borrow_mut().vms.get_mut(&lease.lease_id).unwrap() = true;
        launch().await.unwrap();
        assert_eq!(f.writes("azure-writes").len(), 1);
        stop(second).await;
    }));
}

/// Creates a lease through desktop admission and returns its checkout and lease IDs.
async fn tracked_lease(
    f: &Fixture,
    desktop: &Managed,
    url: &str,
    projects: &crate::projects::ProjectsState,
    project: &str,
) -> (String, String) {
    let ask =
        serde_json::from_value(json!({"projectId":project,"checkout":null,"ttlHours":1})).unwrap();
    let clis = Clis::in_dirs(vec![f.root.path().to_owned()], Duration::from_secs(10));
    let lease = managed::approved_create_with_clis(
        desktop,
        &clis,
        &tauminus_cloud::managed_http::Endpoint::parse(url).unwrap(),
        &ask,
        || machines::project_folder(projects, project, None),
        approved,
    )
    .await
    .unwrap();
    let lease = serde_json::to_value(lease).unwrap();
    (
        lease["checkoutId"].as_str().unwrap().to_owned(),
        lease["leaseId"].as_str().unwrap().to_owned(),
    )
}

/// Rewrites the saved record of a path-only lease so that only its pathname
/// associates it with the checkout.
async fn keep_only_the_path(
    f: &Fixture,
    desktop: &Managed,
    saved: SavedLease,
    cid: &str,
    original: &Path,
) {
    let dir = f.root.path().join("managed-worktree-machines");
    match saved {
        SavedLease::PathOnlyHistorical => {
            let Reply::Identity { operator_id } = desktop.call(&Request::Identity).await.unwrap()
            else {
                panic!("operator")
            };
            fs::write(
                dir.join(format!("legacy-folders-{operator_id}.json")),
                json!({(cid): original}).to_string(),
            )
            .unwrap();
        }
        SavedLease::PathOnlyClaim => {
            let path = dir.join("admission.json");
            let mut rows: Vec<Value> = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            rows[0].as_object_mut().unwrap().remove("directory");
            fs::write(path, serde_json::to_vec(&rows).unwrap()).unwrap();
        }
        SavedLease::Historical | SavedLease::Tracked => {}
    }
}

#[derive(Clone, Copy)]
enum SavedLease {
    Historical,
    Tracked,
    PathOnlyHistorical,
    PathOnlyClaim,
}

#[test]
fn moved_checkout_keeps_its_managed_quota_through_replacement_restart_and_cleanup() {
    use crate::ipc_tests::{app, call};
    use crate::projects::{ProjectsState, project_set_path};
    use tauri::Manager as _;

    for saved in [
        SavedLease::Historical,
        SavedLease::Tracked,
        SavedLease::PathOnlyHistorical,
        SavedLease::PathOnlyClaim,
    ] {
        let f = Fixture::new();
        f.mode("success");
        let original = checkout(&f, "original");
        let moved = original.with_file_name("moved");
        let (app, _scratch) = app("managed-moved-checkout");
        let added = call(&app, "project_add", json!({"input":{"path": original}})).unwrap();
        let project = added["added"]["id"].as_str().unwrap();
        let projects = app.state::<ProjectsState>();
        tauri::async_runtime::block_on(tokio::task::LocalSet::new().run_until(async {
            let vms = Vms::default();
            let (url, first) = server(f.root.path(), "127.0.0.1:0", &vms).await;
            let desktop = client(&f, &url);
            let (cid, id) = match saved {
                SavedLease::Historical | SavedLease::PathOnlyHistorical => {
                    let lease = pre_upgrade_lease(&f, &desktop, &url, project, &original).await;
                    (lease.checkout_id, lease.lease_id)
                }
                SavedLease::Tracked | SavedLease::PathOnlyClaim => {
                    tracked_lease(&f, &desktop, &url, &projects, project).await
                }
            };
            let azure_launch = || async {
                let (_, mut azure) = f.clients();
                azure.directories.managed = client(&f, &url);
                azure::create(
                    &azure,
                    &super::azure_project_ask(project, None),
                    || machines::project_folder(&projects, project, None),
                    approved,
                )
                .await
            };
            assert!(azure_launch().await.is_err()); // recognizes the original before it moves
            assert_eq!(f.writes("azure-writes"), Vec::<String>::new());
            keep_only_the_path(&f, &desktop, saved, &cid, &original).await;
            fs::rename(&original, &moved).unwrap();
            fs::create_dir(&original).unwrap();
            project_set_path(app.state(), project.into(), moved.to_str().unwrap().into())
                .await
                .unwrap();
            stop(first).await;
            let (_, restarted) =
                server(f.root.path(), url.trim_start_matches("http://"), &vms).await;
            let result = azure_launch().await;
            assert!(
                f.writes("azure-writes").is_empty(),
                "ARM received a launch for the moved checkout"
            );
            assert!(result.is_err());

            let replacement = launch(&f, &url, &original).await;
            if matches!(saved, SavedLease::Historical | SavedLease::Tracked) {
                assert_ne!(replacement.unwrap()["leaseId"], id);
                assert_eq!(vms.0.borrow().vms.len(), 2);
            } else {
                assert!(
                    replacement.is_err(),
                    "the old pathname alone cannot identify its new occupant"
                );
                assert_eq!(vms.0.borrow().vms.len(), 1);
            }
            assert!(azure_launch().await.is_err());
            desktop
                .call(&Request::Remove {
                    checkout_id: cid,
                    lease_id: id.clone(),
                })
                .await
                .unwrap();
            assert!(azure_launch().await.is_err());
            assert_eq!(f.writes("azure-writes"), Vec::<String>::new());
            *vms.0.borrow_mut().vms.get_mut(&id).unwrap() = true;
            azure_launch().await.unwrap();
            assert_eq!(f.writes("azure-writes").len(), 1);
            stop(restarted).await;
        }));
    }
}

#[tokio::test]
async fn legacy_installation_requires_every_original_operator_before_switching_providers() {
    tokio::task::LocalSet::new()
        .run_until(async {
            let f = Fixture::new();
            f.mode("success");
            let a = Vms::default();
            let b = Vms::default();
            let (url_a, task_a) = serve_as(f.root.path(), "127.0.0.1:0", "a", TOKEN, &a).await;
            let (url_b, task_b) = serve_as(f.root.path(), "127.0.0.1:0", "b", TOKEN, &b).await;
            let selected = checkout(&f, "selected");
            let other = checkout(&f, "other");
            let lease = launch(&f, &url_a, &selected).await.unwrap();
            let cid = lease["checkoutId"].as_str().unwrap();
            let id = lease["leaseId"].as_str().unwrap();
            let dir = f.root.path().join("managed-worktree-machines");
            fs::write(
                dir.join("endpoint.json"),
                serde_json::to_vec(&url_b).unwrap(),
            )
            .unwrap();
            // Recreate the data available to an f613573c installation: namespace
            // only, without per-checkout admissions or an originating endpoint.
            fs::remove_file(dir.join("admission.json")).unwrap();
            fs::remove_file(dir.join("quota-tracked")).unwrap();
            assert!(own(&f, &url_b, &selected, false).await.is_err());
            assert!(launch(&f, &url_b, &selected).await.is_err());
            assert!(b.0.borrow().vms.is_empty() && f.writes("azure-writes").is_empty());
            let Reply::Identity { operator_id: a_id } = client(&f, &url_a)
                .call_at(
                    &tauminus_cloud::managed_http::Endpoint::parse(&url_a).unwrap(),
                    &Request::Identity,
                )
                .await
                .unwrap()
            else {
                panic!("initial operator")
            };
            let origins = dir.join("legacy-operators.json");
            let save = |url: &str| {
                fs::write(
                    &origins,
                    json!([{"endpoint":url,"operatorId":a_id}]).to_string(),
                )
                .unwrap();
            };
            save(&url_b);
            assert!(own(&f, &url_b, &selected, true).await.is_err()); // B cannot speak for A.
            save(&url_a);
            assert!(launch(&f, &url_b, &selected).await.is_err());
            assert!(own(&f, &url_b, &selected, false).await.is_err());
            launch(&f, &url_b, &other).await.unwrap(); // A has no lease on this sibling.
            client(&f, &url_a)
                .call_at(
                    &tauminus_cloud::managed_http::Endpoint::parse(&url_a).unwrap(),
                    &Request::Remove {
                        checkout_id: cid.into(),
                        lease_id: id.into(),
                    },
                )
                .await
                .unwrap();
            assert!(own(&f, &url_b, &selected, false).await.is_err());
            *a.0.borrow_mut().vms.get_mut(id).unwrap() = true;
            own(&f, &url_b, &selected, false).await.unwrap();
            // An old client's previously unseen request arrives after A attested absence.
            let delayed = Request::Create {
                operator_id: None,
                checkout_id: cid.into(),
                ttl_hours: 1,
                approval_id: "da".repeat(16),
                approved_at: http::unix_seconds(),
            };
            assert!(
                client(&f, &url_a)
                    .call_at(
                        &tauminus_cloud::managed_http::Endpoint::parse(&url_a).unwrap(),
                        &delayed
                    )
                    .await
                    .is_err()
            );
            assert_eq!(a.0.borrow().vms.len(), 1);
            assert_eq!(b.0.borrow().vms.len(), 1);
            assert_eq!(f.writes("azure-writes").len(), 1);
            stop(task_b).await;
            stop(task_a).await;
        })
        .await;
}

#[tokio::test]
async fn credential_rotation_preserves_claim_but_a_different_ledger_at_the_same_url_cannot_release_it()
 {
    tokio::task::LocalSet::new()
        .run_until(async {
            const ROTATED: &str = "another-local-fixture-token-after-rotation";
            let f = Fixture::new();
            f.mode("success");
            let a = Vms::default();
            let b = Vms::default();
            let (url, first) = serve_as(f.root.path(), "127.0.0.1:0", "original", TOKEN, &a).await;
            let bind = url.trim_start_matches("http://");
            let path = checkout(&f, "rotation");
            let receipt = launch(&f, &url, &path).await.unwrap();
            let id = receipt["leaseId"].as_str().unwrap();
            stop(first).await;
            let (_, replacement) =
                serve_as(f.root.path(), bind, "other-account", ROTATED, &b).await;
            assert!(own_as(&f, &url, &path, false, ROTATED).await.is_err());
            assert!(launch_as(&f, &url, &path, ROTATED).await.is_err());
            assert!(f.writes("azure-writes").is_empty() && b.0.borrow().vms.is_empty());
            stop(replacement).await;
            let (_, restored) = serve_as(f.root.path(), bind, "original", ROTATED, &a).await;
            assert_eq!(
                launch_as(&f, &url, &path, ROTATED).await.unwrap()["leaseId"],
                id
            );
            assert!(own_as(&f, &url, &path, false, ROTATED).await.is_err());
            *a.0.borrow_mut().vms.get_mut(id).unwrap() = true;
            own_as(&f, &url, &path, false, ROTATED).await.unwrap();
            assert_eq!(a.0.borrow().vms.len(), 1);
            assert_eq!(f.writes("azure-writes").len(), 1);
            stop(restored).await;
        })
        .await;
}

#[tokio::test]
async fn google_and_other_providers_share_checkout_admission_after_restart() {
    tokio::task::LocalSet::new().run_until(async {
        for use_managed in [false, true] {
            for google_first in [false, true] {
                let f = Fixture::new();
                let root = f.root.path();
                let google = machines::tests::google_launch_fixture(root);
                fs::write(root.join("first-zone-reply"), "operation").unwrap();
                let vms = Vms::default();
                let (url, task) = server(root, "127.0.0.1:0", &vms).await;
                let folder = checkout(&f, "project");
                f.mode("success");
                let request = serde_json::from_value(json!({
                    "scope":{"project":"example-project","zone":"us-central1-a"},
                    "worktree":"project-a","machineType":"n2-standard-2","subnet":"default","ttlHours":1
                })).unwrap();
                let launch_google = || async {
                    let mut machines = google();
                    machines.directories.managed = client(&f, &url);
                    machines::approved_create(&machines, &request,
                        || async { Ok(machines::Checkout::fixture(&folder)) }, approved).await
                };
                let launch_other = || async {
                    if use_managed {
                        launch(&f, &url, &folder).await.map(|_| ())
                    } else {
                        own(&f, &url, &folder, false).await
                    }
                };
                if google_first {
                    launch_google().await.unwrap();
                    let row: Value = serde_json::from_slice(&fs::read(root.join("candidate")).unwrap()).unwrap();
                    for inventory in [json!([row]), json!([])] {
                        fs::write(root.join("inventory"), inventory.to_string()).unwrap();
                        let err = launch_other().await.unwrap_err();
                        assert_eq!(err.code, ErrorCode::LimitReached, "{err:?}");
                    }
                    assert_eq!(f.writes("writes"), ["create"]);
                    assert!(f.writes("azure-writes").is_empty() && vms.0.borrow().vms.is_empty());
                } else {
                    launch_other().await.unwrap();
                    let err = launch_google().await.unwrap_err();
                    assert!(err.message.contains("checkout"), "{err:?}");
                    assert_eq!(f.writes("attempted-zones"), Vec::<String>::new());
                    assert_eq!(f.writes("azure-writes").len() + vms.0.borrow().vms.len(), 1);
                }
                stop(task).await;
            }
        }
    }).await;
}

#[test]
fn moved_droplet_checkout_keeps_both_managed_and_ec2_from_allocating() {
    use crate::ipc_tests::{app, call};
    use crate::projects::{ProjectsState, project_set_path};
    use std::os::unix::fs::PermissionsExt as _;
    use tauri::Manager as _;

    for managed_after_cleanup in [false, true] {
        let f = Fixture::new();
        f.mode("success");
        let dir = f.root.path();
        let cli = dir.join("doctl");
        fs::write(&cli, include_str!("../../machines/tests/doctl.py")).unwrap();
        fs::set_permissions(&cli, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(dir.join("do-mode"), "ok").unwrap();
        fs::write(dir.join("context-token"), "fixture-approved").unwrap();
        fs::write(dir.join("droplets.json"), "[]").unwrap();
        let original = checkout(&f, "original");
        let moved = original.with_file_name("moved");
        let (app, _scratch) = app("moved-droplet-first");
        let added = call(&app, "project_add", json!({"input":{"path":original}})).unwrap();
        let project = added["added"]["id"].as_str().unwrap();
        let projects = app.state::<ProjectsState>();
        let resolve = || machines::project_folder(&projects, project, None);
        tauri::async_runtime::block_on(tokio::task::LocalSet::new().run_until(async {
            let (service, _) = f.clients();
            let ask = serde_json::from_value(json!({
                "scope":{"context":"review","team":"a".repeat(40),"region":"nyc3"},
                "worktree":project,"dropletSize":"s-1vcpu-1gb","sshKeyId":"77","ttlHours":1
            }))
            .unwrap();
            let receipt = machines::approved_create(&service, &ask, resolve, approved)
                .await
                .unwrap();
            fs::rename(&original, &moved).unwrap();
            project_set_path(app.state(), project.into(), moved.to_str().unwrap().into())
                .await
                .unwrap();
            fs::create_dir(&original).unwrap();
            let (service, _) = f.clients();
            let vms = Vms::default();
            let (url, server) = server(dir, "127.0.0.1:0", &vms).await;
            let desktop = client(&f, &url);
            let clis = Clis::in_dirs(vec![dir.into()], Duration::from_secs(10));
            let endpoint = tauminus_cloud::managed_http::Endpoint::parse(&url).unwrap();
            let managed_ask =
                serde_json::from_value(json!({"projectId":project,"checkout":null,"ttlHours":1}))
                    .unwrap();
            let managed = || {
                managed::approved_create_with_clis(
                    &desktop,
                    &clis,
                    &endpoint,
                    &managed_ask,
                    resolve,
                    approved,
                )
            };
            let mut ec2 = serde_json::to_value(aws_ask()).unwrap();
            ec2["worktree"] = project.into();
            let ec2 = serde_json::from_value(ec2).unwrap();
            let aws = || machines::approved_create(&service, &ec2, resolve, approved);
            let path = dir.join("droplets.json");
            let mut rows: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
            for (power, mode) in [("active", "ok"), ("off", "ok"), ("off", "gpu-list-failed")] {
                rows[0]["status"] = power.into();
                rows[0]["gpu"] = true.into();
                fs::write(&path, rows.to_string()).unwrap();
                fs::write(dir.join("do-mode"), mode).unwrap();
                assert!(managed().await.is_err() && aws().await.is_err());
                assert!(vms.0.borrow().vms.is_empty() && f.writes("aws-writes").is_empty());
            }
            fs::write(dir.join("do-mode"), "ok").unwrap();
            machines::approved_termination(&service, &receipt, async |question| {
                assert!(question.contains("8001") && question.contains("nyc3"));
                Ok(())
            })
            .await
            .unwrap();
            if managed_after_cleanup {
                managed().await.unwrap();
            } else {
                aws().await.unwrap();
            }
            assert_eq!(vms.0.borrow().vms.len() + f.writes("aws-writes").len(), 1);
            assert_eq!(f.writes("droplet-deletes"), ["8001"]);
            assert_eq!(f.writes("droplet-creates").len(), 1);
            stop(server).await;
        }));
    }
}

#[test]
fn moved_own_cli_checkout_blocks_managed_until_the_original_vm_is_gone() {
    use crate::ipc_tests::{app, call};
    use crate::projects::{ProjectsState, project_set_path};
    use tauri::Manager as _;

    for aws in [false, true] {
        for legacy in [false, true] {
            let f = Fixture::new();
            f.mode("success");
            let original = checkout(&f, "original");
            let moved = original.with_file_name("moved");
            let (app, _scratch) = app("own-cli-moved-checkout");
            let added = call(&app, "project_add", json!({"input":{"path": original}})).unwrap();
            let project = added["added"]["id"].as_str().unwrap();
            let projects = app.state::<ProjectsState>();
            tauri::async_runtime::block_on(tokio::task::LocalSet::new().run_until(async {
                let vms = Vms::default();
                let (url, first) = server(f.root.path(), "127.0.0.1:0", &vms).await;
                let resolve = || machines::project_folder(&projects, project, None);
                let (ec2, azure) = f.clients();
                if aws {
                    let mut ask = serde_json::to_value(aws_ask()).unwrap();
                    ask["worktree"] = project.into();
                    machines::approved_create(&ec2, &serde_json::from_value(ask).unwrap(), resolve, approved).await.unwrap();
                } else {
                    azure::create(&azure, &super::azure_project_ask(project, None), resolve, approved).await.unwrap();
                }
                if legacy {
                    let dir = if aws { &ec2.directories.cli } else { &azure.directories.azure };
                    let ledger = dir.join("reservations.json");
                    let mut value: Value = serde_json::from_slice(&fs::read(&ledger).unwrap()).unwrap();
                    let rows = if aws { &mut value["reservations"] } else { &mut value };
                    rows[0].as_object_mut().unwrap().remove("directory");
                    fs::write(ledger, serde_json::to_vec(&value).unwrap()).unwrap();
                }
                fs::rename(&original, &moved).unwrap();
                project_set_path(app.state(), project.into(), moved.to_str().unwrap().into()).await.unwrap();
                fs::create_dir(&original).unwrap();
                stop(first).await;
                let (_, restarted) = server(f.root.path(), url.trim_start_matches("http://"), &vms).await;
                let desktop = client(&f, &url);
                let clis = Clis::in_dirs(vec![f.root.path().into()], Duration::from_secs(10));
                let endpoint = tauminus_cloud::managed_http::Endpoint::parse(&url).unwrap();
                let ask = serde_json::from_value(json!({"projectId":project,"checkout":null,"ttlHours":1})).unwrap();
                let desktop_reservations = f.root.path().join("managed-worktree-machines/admission.json");
                let managed_launch = || managed::approved_create_with_clis(&desktop, &clis, &endpoint, &ask, resolve, approved);
                for mode in ["active", "failed", "shutting-down"] {
                    f.mode(mode);
                    let result = managed_launch().await;
                    assert_eq!(vms.0.borrow().vms.len(), 0, "managed provider allocated while own VM was {mode}, aws={aws}, legacy={legacy}");
                    assert!(result.is_err());
                    assert!(!desktop_reservations.exists(), "a paid approval was recorded");
                }
                let replacement = launch(&f, &url, &original).await;
                assert_eq!(replacement.is_err(), legacy);
                f.mode(if aws { "terminated" } else { "absent" });
                managed_launch().await.unwrap();
                assert_eq!(vms.0.borrow().vms.len(), if legacy { 1 } else { 2 });
                assert_eq!(f.writes(if aws { "aws-writes" } else { "azure-writes" }).len(), 1);
                stop(restarted).await;
            }));
        }
    }
}
