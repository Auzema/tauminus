// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::ipc_tests::{app_with_builder, call};
use serde_json::json;
use std::sync::atomic::AtomicUsize;
use tauminus_app::ports::{
    BoxFuture, ConnectError, Credentials, ForwardHandle, HostStore, ProjectFs, Prompter,
    ScriptOutcome, SftpPort, SshConnection, SshConnector, TerminalStream, TunnelError,
};
use tauminus_domain::{
    Forward, Host, HostId, HostName, Inventory, Label, SessionOptions, SshTarget, TerminalSize,
};

#[derive(Default)]
struct OneSlot {
    logins: std::sync::Mutex<Vec<String>>,
    opens: Arc<AtomicUsize>,
}

impl SshConnector for OneSlot {
    fn connection<'a>(
        &'a self,
        target: &'a SshTarget,
        _: Arc<dyn Prompter>,
        _: Arc<Credentials>,
        _: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, ConnectError>> {
        self.logins
            .lock()
            .unwrap()
            .push(target.destination.user.as_str().to_owned());
        Box::pin(async {
            Ok(Arc::new(SingleSubsystem(self.opens.clone())) as Arc<dyn SshConnection>)
        })
    }
    fn run_script<'a>(
        &'a self,
        _: &'a SshTarget,
        _: Arc<dyn Prompter>,
        _: Arc<Credentials>,
        _: &'a str,
    ) -> BoxFuture<'a, Result<ScriptOutcome, ConnectError>> {
        panic!("unexpected script")
    }
}

struct SingleSubsystem(Arc<AtomicUsize>);

impl SshConnection for SingleSubsystem {
    fn open_project_fs(&self) -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, ConnectError>> {
        let attempt = self.0.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if attempt != 0 {
                return Err(ConnectError::Protocol(
                    "server limits sessions to one".into(),
                ));
            }
            Ok(Arc::new(LocalProjectFs::new()) as Arc<dyn ProjectFs>)
        })
    }
    fn open_shell<'a>(
        &'a self,
        _: TerminalSize,
        _: &'a SessionOptions,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        panic!("unexpected shell")
    }
    fn start_forward<'a>(
        &'a self,
        _: &'a Forward,
    ) -> BoxFuture<'a, Result<ForwardHandle, TunnelError>> {
        panic!("unexpected forward")
    }
    fn open_sftp(&self) -> BoxFuture<'_, Result<Arc<dyn SftpPort>, ConnectError>> {
        panic!("unexpected transfer")
    }
    fn is_open(&self) -> bool {
        true
    }
    fn closed(&self) -> BoxFuture<'_, ()> {
        Box::pin(std::future::pending())
    }
}

#[test]
fn saved_preview_commands_share_files_single_subsystem() {
    let connector = Arc::new(OneSlot::default());
    let (app, _scratch) = app_with_builder(
        "single-subsystem-preview",
        |config| {
            let root = config.join("work");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("small"), b"hello").unwrap();
            std::fs::write(root.join("large"), vec![b'z'; 11 * 1024 * 1024]).unwrap();
            let mut hosts = Inventory::default();
            let mut host = Host::new(
                HostId::parse("saved").unwrap(),
                Label::parse("Saved").unwrap(),
                HostName::parse("test.invalid").unwrap(),
            );
            host.settings.user = Some(tauminus_domain::UserName::parse("preview-user").unwrap());
            hosts.put_host(host).unwrap();
            let store = tauminus_store::JsonHostStore::new(config.join("hosts.json"));
            tauri::async_runtime::block_on(async {
                let (_, version) = store.load().await.unwrap();
                store.save(&hosts, version).await.unwrap();
            });
            std::fs::write(
                config.join("projects.json"),
                serde_json::to_vec(&json!({
            "version": 1, "projects": [{"id":"work", "name":"work", "path":root, "host":"saved",
            "origin":{"kind":"manual"}, "order":0}]}))
                .unwrap(),
            )
            .unwrap();
        },
        tauri::test::mock_builder().manage(connector.clone() as Arc<dyn SshConnector>),
    );
    let listing = call(&app, "fs_list", json!({"projectId":"work", "path":""})).unwrap();
    assert_eq!(listing["entries"].as_array().unwrap().len(), 2);
    let context = call(&app, "inspector_context", json!({"projectId":"work"})).unwrap();
    let scope = InspectorReadScope {
        host: Some("saved".into()),
        root: fs::resolve_scope(&app.state::<ProjectsState>(), "work")
            .unwrap()
            .root
            .as_str()
            .into(),
        context: context.as_str().unwrap().into(),
    };
    let scope_json = serde_json::to_value(&scope).unwrap();
    // The saved host's files are this machine's, through the one subsystem.
    let root = PathBuf::from(&scope.root);
    tauri::async_runtime::block_on(async {
        reject_stale_mutations(app.handle(), &scope).await;
        let (channel, bytes) = preview_bytes();
        let read = inspector_read(
            "work".into(),
            scope.clone(),
            "small".into(),
            channel,
            app.handle().clone(),
        )
        .await
        .unwrap();
        assert!(matches!(read, fs::FsReadView::Text { .. }));
        assert_eq!(*bytes.lock().unwrap(), b"hello");
        let (channel, bytes) = preview_bytes();
        let read = inspector_read(
            "work".into(),
            scope.clone(),
            "large".into(),
            channel,
            app.handle().clone(),
        )
        .await
        .unwrap();
        assert!(matches!(read, fs::FsReadView::ReadOnlyRange { .. }));
        assert!(bytes.lock().unwrap().is_empty());
        let (channel, bytes) = preview_bytes();
        inspector_read_range(
            "work".into(),
            scope,
            "large".into(),
            InspectorRange {
                offset: 1.0,
                length: 3.0,
            },
            channel,
            app.handle().clone(),
        )
        .await
        .unwrap();
        assert_eq!(*bytes.lock().unwrap(), b"zzz");
    });
    // A save from the editor goes over the same file subsystem the reads used.
    save_small(&app, &scope_json, &root);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
    assert_eq!(connector.logins.lock().unwrap().len(), 1);
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the child clears the local login environment without affecting other tests"
)]
fn identity_only_inspector_reads_on_the_connected_account() {
    const CHILD: &str = "TAUMINUS_TEST_IDENTITY_ONLY_INSPECTOR";
    if std::env::var_os(CHILD).is_none() {
        let thread = std::thread::current();
        let name = thread.name().expect("named libtest thread");
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture", "--color", "never"])
            .env(CHILD, "1")
            .env_remove("USER")
            .env_remove("LOGNAME")
            .env_remove("USERNAME")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("test result: ok. 1 passed;"),
            "{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    for variable in ["USER", "LOGNAME", "USERNAME"] {
        assert!(std::env::var_os(variable).is_none(), "{variable}");
    }
    check_identity_only_project_reads();
}

fn check_identity_only_project_reads() {
    let connector = Arc::new(OneSlot::default());
    let (send, chunks) = std::sync::mpsc::channel();
    let builder = tauri::test::mock_builder()
        .manage(connector.clone() as Arc<dyn SshConnector>)
        .channel_interceptor(move |_, tauri::ipc::CallbackFn(id), _, body| {
            if let tauri::ipc::InvokeResponseBody::Raw(bytes) = body {
                send.send((id, bytes.clone())).unwrap();
            }
            true
        });
    let (app, _scratch) = app_with_builder(
        "identity-only-inspector",
        |config| {
            let root = config.join("work");
            std::fs::create_dir_all(&root).unwrap();
            std::fs::write(root.join("notes.txt"), b"public notes\n").unwrap();
            std::fs::write(
                config.join("projects.json"),
                serde_json::to_vec(&json!({
                    "version": 1, "projects": [{"id": "work", "name": "work", "path": root,
                        "host": "saved", "origin": {"kind": "manual"}, "order": 0}]
                }))
                .unwrap(),
            )
            .unwrap();
        },
        builder,
    );
    call(
        &app,
        "vault_create",
        json!({"password": "fixture passphrase"}),
    )
    .unwrap();
    let identity = call(
        &app,
        "identity_save",
        json!({"identity": {"name": "Project reader", "user": "report-reader"}}),
    )
    .unwrap();
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"id": "saved", "label": "Saved", "address": "fixture.invalid",
            "settings": {"identity": identity}}}),
    )
    .unwrap();
    assert_eq!(saved["hosts"][0]["settings"]["identity"], identity);
    assert!(saved["hosts"][0]["settings"]["user"].is_null());
    assert!(saved["hosts"][0]["target"].is_null());
    assert!(
        saved["hosts"][0]["problem"].is_null(),
        "{}",
        saved["hosts"][0]
    );
    call(
        &app,
        "project_connect",
        json!({"host": "saved", "onPrompt": "__CHANNEL__:70"}),
    )
    .unwrap();
    assert_eq!(*connector.logins.lock().unwrap(), ["report-reader"]);

    let entries = call(&app, "fs_list", json!({"projectId": "work", "path": ""})).unwrap();
    assert_eq!(entries["entries"][0]["name"], "notes.txt");
    let context = call(&app, "inspector_context", json!({"projectId": "work"})).unwrap();
    let root = fs::resolve_scope(&app.state::<ProjectsState>(), "work")
        .unwrap()
        .root;
    let read = call(
        &app,
        "inspector_read",
        json!({"projectId": "work", "scope": {"host": "saved", "root": root.as_str(), "context": context},
            "path": "notes.txt", "onData": "__CHANNEL__:73"}),
    )
    .unwrap();
    assert_eq!(read["kind"], "text");
    assert_eq!(read["byteLength"], json!(13.0));
    assert_eq!(
        chunks.try_iter().collect::<Vec<_>>(),
        [(73, b"public notes\n".to_vec())]
    );
    assert_eq!(*connector.logins.lock().unwrap(), ["report-reader"]);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
}

/// Saves `small`, which held `hello`, as `edited`.
fn save_small(
    app: &tauri::App<tauri::test::MockRuntime>,
    scope_json: &serde_json::Value,
    root: &std::path::Path,
) {
    let saved = crate::ipc_tests::call_raw_write(
        app,
        "inspector_write",
        &json!({
            "projectId": "work",
            "scope": scope_json,
            "path": "small",
            "expected": {
                "kind": "baseline",
                "size": 5,
                "modified": null,
                "sha256": "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
            }
        }),
        tauri::ipc::InvokeBody::Raw(b"edited".to_vec()),
    )
    .unwrap();
    assert_eq!(saved["kind"], "saved", "{saved}");
    assert_eq!(saved["bytesWritten"], json!(6.0));
    assert_eq!(std::fs::read(root.join("small")).unwrap(), b"edited");
}

async fn reject_stale_mutations<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    scope: &InspectorReadScope,
) {
    for stale in [
        InspectorReadScope {
            root: "/changed".into(),
            ..scope.clone()
        },
        InspectorReadScope {
            host: None,
            ..scope.clone()
        },
        InspectorReadScope {
            context: "obsolete".into(),
            ..scope.clone()
        },
    ] {
        let error = inspector_mutate(
            "work".into(),
            stale,
            InspectorAction::Create {
                path: "unintended".into(),
                entry: fs::CreateKindSpec::File,
            },
            app.clone(),
        )
        .await
        .unwrap_err();
        assert!(error.message.contains("scope changed"));
    }
}

/// Saves the host `saved` and the project `work` on it at `path`. Only the
/// Unix link test uses it.
#[cfg(unix)]
fn seed_saved_project(config: &std::path::Path, path: &std::path::Path) {
    let mut hosts = Inventory::default();
    let mut host = Host::new(
        HostId::parse("saved").unwrap(),
        Label::parse("Saved").unwrap(),
        HostName::parse("test.invalid").unwrap(),
    );
    host.settings.user = Some(tauminus_domain::UserName::parse("preview-user").unwrap());
    hosts.put_host(host).unwrap();
    let store = tauminus_store::JsonHostStore::new(config.join("hosts.json"));
    tauri::async_runtime::block_on(async {
        let (_, version) = store.load().await.unwrap();
        store.save(&hosts, version).await.unwrap();
    });
    std::fs::write(
        config.join("projects.json"),
        serde_json::to_vec(
            &json!({"version": 1, "projects": [{"id": "work", "name": "work",
            "path": path, "host": "saved", "origin": {"kind": "manual"}, "order": 0}]}),
        )
        .unwrap(),
    )
    .unwrap();
}

/// The captured connection a saved host's Inspector reads over implements
/// only `open`: a linked project root and a link in an outside folder
/// resolve over it, and a folder spelled another way resolves to the
/// project's own root.
#[cfg(unix)]
#[test]
fn saved_host_links_resolve_over_the_captured_connection() {
    use std::os::unix::fs::symlink;
    let connector = Arc::new(OneSlot::default());
    let (app, _scratch) = app_with_builder(
        "saved-links-preview",
        |config| {
            let work = config.join("work");
            std::fs::create_dir_all(work.join("src")).unwrap();
            symlink(&work, config.join("work-link")).unwrap();
            symlink(&work, config.join("second-link")).unwrap();
            std::fs::create_dir_all(config.join("outside/real")).unwrap();
            symlink("real", config.join("outside/lib")).unwrap();
            seed_saved_project(config, &config.join("work-link"));
        },
        tauri::test::mock_builder().manage(connector.clone() as Arc<dyn SshConnector>),
    );
    let stored = fs::resolve_scope(&app.state::<ProjectsState>(), "work")
        .unwrap()
        .root;
    let config = PathBuf::from(stored.as_str()).parent().unwrap().to_owned();
    let work = std::fs::canonicalize(config.join("work")).unwrap();
    // Before the host is connected the root cannot be resolved: an error,
    // never the stored root passed off as resolved.
    assert!(call(&app, "inspector_project_root", json!({"projectId": "work"})).is_err());
    call(&app, "fs_list", json!({"projectId": "work", "path": ""})).unwrap();
    let root = call(&app, "inspector_project_root", json!({"projectId": "work"})).unwrap();
    assert_eq!(root.as_str(), work.to_str());
    let context = call(&app, "inspector_context", json!({"projectId": "work"})).unwrap();
    let scope = |root: &std::path::Path| json!({"host": "saved", "root": root.to_str().unwrap(), "context": context});
    let link = call(
        &app,
        "inspector_folder_link_target",
        json!({"projectId": "work", "scope": scope(&config.join("outside")), "path": "lib"}),
    )
    .unwrap();
    assert_eq!(link, json!({"path": "real", "directory": true}));
    // The project's folder through a second link is the project's root.
    let resolve = |folder: &std::path::Path| {
        call(
            &app,
            "inspector_folder_resolve",
            json!({"projectId": "work", "scope": scope(folder)}),
        )
    };
    assert_eq!(
        resolve(&config.join("second-link/src")).unwrap().as_str(),
        work.join("src").to_str()
    );
    // In another letter case on a disk that ignores it, the disk's spelling.
    let shouted = config.join("WORK");
    if std::fs::metadata(&shouted).is_ok() {
        assert_eq!(resolve(&shouted).unwrap().as_str(), work.to_str());
    }
    // A folder really outside stays itself; one that does not exist fails.
    assert_eq!(
        resolve(&config.join("outside")).unwrap().as_str(),
        std::fs::canonicalize(config.join("outside"))
            .unwrap()
            .to_str()
    );
    assert!(resolve(&config.join("missing")).is_err());
    assert_eq!(connector.logins.lock().unwrap().len(), 1);
    assert_eq!(connector.opens.load(Ordering::SeqCst), 1);
}
