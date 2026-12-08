// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::sync::Arc;

use tauminus_app::Projects;
use tauminus_app::ports::{
    BoxFuture, ExecError, ExecOutput, ExecRequest, FolderProblem, FolderScan, HostExec, HostFolders,
};
use tauminus_domain::{HostId, HostPath, HostRef, OsFamily, ProjectOrigin};
use tauminus_store::JsonProjectStore;

use super::{Device, new_host, pair};

/// The saved demo host exposes one POSIX folder. Adding a project checks that
/// folder just as it would over SSH. The two config stores and sync target are real.
struct DemoHost;

impl HostFolders for DemoHost {
    fn family<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<OsFamily, FolderProblem>> {
        assert_eq!(host, &HostRef::Saved(HostId::parse("dev-box").unwrap()));
        Box::pin(async { Ok(OsFamily::Posix) })
    }

    fn probe<'a>(
        &'a self,
        _: &'a HostRef,
        path: &'a HostPath,
    ) -> BoxFuture<'a, Result<(), FolderProblem>> {
        assert_eq!(path.as_str(), "/work/demo");
        Box::pin(async { Ok(()) })
    }

    fn home<'a>(&'a self, _: &'a HostRef) -> BoxFuture<'a, Result<HostPath, FolderProblem>> {
        panic!("the demo adds a known folder")
    }

    fn list<'a>(
        &'a self,
        _: &'a HostRef,
        _: &'a HostPath,
    ) -> BoxFuture<'a, Result<FolderScan, FolderProblem>> {
        panic!("the demo adds a known folder")
    }
}

impl HostExec for DemoHost {
    fn run<'a>(
        &'a self,
        _: &'a HostRef,
        _: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async { Err(ExecError::Spawn("no git on the demo host".into())) })
    }
}

pub(super) async fn projects(config: &Path, device: &Device) -> Projects {
    Projects::open(
        Arc::new(JsonProjectStore::new(config.join("projects.json"))),
        Arc::new(DemoHost),
        Arc::new(DemoHost),
        Arc::clone(&device.hosts),
        None,
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn m9_project_added_on_a_reaches_b_through_the_folder_target() {
    use tauminus_app::ports::ProjectStore;

    let (a, b, root) = pair("m9-project").await;
    let a_projects = projects(&root.join("a"), &a).await;
    let b_projects = projects(&root.join("b"), &b).await;
    let b_store = JsonProjectStore::new(root.join("b/projects.json"));
    let host = new_host("dev-box", "dev-box", "dev.test");
    let target = HostRef::Saved(host.id.clone());
    a.hosts.edit(|book| book.put_host(host)).await.unwrap();
    a.sync_with_projects(Some(&a_projects)).await;
    b.sync_with_projects(Some(&b_projects)).await;

    let added = a_projects
        .add(
            target.clone(),
            "/work/demo",
            Some("Demo"),
            ProjectOrigin::Manual,
        )
        .await
        .unwrap()
        .project;
    a.sync_with_projects(Some(&a_projects)).await;
    assert!(b_store.load().await.unwrap().get(&added.id).is_none());
    b.sync_with_projects(Some(&b_projects)).await;

    let reopened = b_store.load().await.unwrap();
    let received = reopened.get(&added.id).unwrap();
    assert_eq!(received.name.as_str(), "Demo");
    assert_eq!(received.path.as_str(), "/work/demo");
    assert_eq!(received.host, target);
    std::fs::remove_dir_all(root).unwrap();
}
