// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Commands called through Tauri's mock runtime, with the state `install`
//! sets up. A command that asks for state the app does not manage fails
//! here, not in the user's hands.

use std::sync::Arc;

use serde_json::{Value, json};
use tauri::http::HeaderMap;
use tauri::ipc::{CallbackFn, InvokeBody, InvokeResponseBody};
use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};
use tauri::webview::InvokeRequest;
use tauri::{App, Manager as _, WebviewWindow, WebviewWindowBuilder};

use crate::{Paths, install, invoke_handler};

mod agent_tokens;
mod broadcast;
#[cfg(target_os = "linux")]
mod clipboard;
mod command_outputs;
mod diff_note_delivery;
#[cfg(target_os = "linux")]
#[cfg(target_os = "linux")]
mod git_sync;
mod herdr_attach;
mod identity_delete;
mod identity_install;
mod inspector_reads;
mod local_transfer;
pub(crate) mod oversized_inputs;
mod password_fill;
mod path_confinement;
mod recording_playback;
mod s3_sync;
mod saved_host_status;
#[cfg(target_os = "linux")]
mod session_discovery;
// The owned loopback sshd and key generator the M3/M4 transport tests use,
// loaded once for every command test that needs a real server.
#[cfg(target_os = "linux")]
#[path = "../../../../crates/tauminus-ssh/tests/support/mod.rs"]
mod sshd;
mod status_subscriptions;
mod task_worktrees;
mod transfer_recovery;
mod workbench;

/// A scratch folder, removed when dropped. For a mock desktop it also holds the
/// desktop's command history and waits for its background open and prune first: SQLCipher
/// frees its state in an exit handler, and a test process that exits while a blocking
/// thread is inside it dies with SIGSEGV after its assertions.
pub(crate) struct Scratch(
    std::path::PathBuf,
    Option<Arc<tauminus_app::history::History>>,
);

impl Drop for Scratch {
    fn drop(&mut self) {
        if let Some(history) = self.1.take() {
            tauri::async_runtime::block_on(history.settle());
        }
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Writes `contents` to `path`, whose name is not UTF-8, and says whether the
/// file system kept the name. APFS and HFS+ refuse one with `EILSEQ`, so no
/// local file on macOS has such a name and the test checks the rest without
/// it. Any other failure fails the test.
#[cfg(unix)]
pub(crate) fn write_non_utf8(path: &std::path::Path, contents: &[u8]) -> bool {
    match std::fs::write(path, contents) {
        Ok(()) => true,
        Err(error) if error.raw_os_error() == Some(nix::libc::EILSEQ) => false,
        Err(error) => panic!("{}: {error}", path.display()),
    }
}

/// The spelling the system reports for the existing folder `dir`, which Git
/// and the app's own canonical paths use. A temporary folder can have another
/// one: a POSIX `TMPDIR` alias that SQLite and Git resolve, or a Windows
/// `TEMP` with 8.3 short names (`C:\Users\RUNNER~1\...` on CI runners) that Git,
/// `PowerShell` and file listings report long. Tests that compare a path the
/// app reports with the one they made start from this one.
pub(crate) fn physical(dir: &std::path::Path) -> std::path::PathBuf {
    let canonical = dir.canonicalize().unwrap();
    #[cfg(windows)]
    {
        let text = canonical.to_str().unwrap();
        if let Some(local) = text
            .strip_prefix(r"\\?\")
            .filter(|rest| rest.as_bytes().get(1) == Some(&b':'))
        {
            return std::path::PathBuf::from(local);
        }
    }
    canonical
}

pub(crate) fn app(name: &str) -> (App<tauri::test::MockRuntime>, Scratch) {
    app_with_config(name, |_| {})
}

fn app_with_config(
    name: &str,
    seed: impl FnOnce(&std::path::Path),
) -> (App<tauri::test::MockRuntime>, Scratch) {
    app_with_builder(name, seed, mock_builder())
}

pub(crate) fn app_with_builder(
    name: &str,
    seed: impl FnOnce(&std::path::Path),
    builder: tauri::Builder<tauri::test::MockRuntime>,
) -> (App<tauri::test::MockRuntime>, Scratch) {
    let dir = std::env::temp_dir().join(format!("tauminus-ipc-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Each mock desktop gets its own SSH configuration.
    std::fs::create_dir_all(dir.join("home/.ssh")).unwrap();
    let dir = physical(&dir);
    std::fs::write(dir.join("home/.ssh/config"), "# empty\n").unwrap();
    seed(&dir.join("config"));
    // The app puts it on the builder, with the single-instance plugin.
    let app = builder
        .manage(crate::lifecycle::LifecycleState::default())
        .invoke_handler(crate::bounded_invoke_handler(invoke_handler()))
        .build(mock_context(noop_assets()))
        .unwrap();
    // In place of the system's dialog, which the mock runtime has not.
    let consent = Arc::new(TestConsent::default());
    tauri::Manager::manage(&app, Arc::clone(&consent));
    tauri::Manager::manage::<crate::secrets::Consent>(&app, consent.clone());
    // The agent token copy asks the same test dialog.
    tauri::Manager::manage::<crate::agent_tokens::CopyConsentState>(&app, consent);
    // The system ssh reads the OS user's home even when the mock desktop has another home.
    let home = dir.join("home");
    app.manage(crate::hosts::SshConfig(Some(
        tauminus_ssh::OpenSshConfig::file(home.join(".ssh/config"), home, "tester".into(), None),
    )));
    install(
        &app,
        Paths {
            config_dir: dir.join("config"),
            local_data_dir: dir.join("local"),
            cache_dir: dir.join("cache"),
            home: Some(dir.join("home")),
            downloads: Some(dir.join("downloads")),
        },
    );
    let history = app
        .try_state::<Arc<tauminus_app::history::History>>()
        .map(|history| Arc::clone(history.inner()));
    (app, Scratch(dir, history))
}

#[test]
fn forwards_status_returns_the_failed_rule_to_the_webview() {
    const MASTER: &str = "fixture-228-forward-master";
    const PASSWORD: &str = r"fixture-228\forward-password";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(forwards_status_returns_the_failed_rule_to_the_webview) {
        return;
    }
    let (app, _scratch) = app("forward-status-snapshot");
    app.manage(canaries);
    let identity = save_password_identity(&app, MASTER, PASSWORD);
    let status = || call(&app, "forwards_status", json!({"waitIfEmpty": false})).unwrap();
    let saved = call(
        &app,
        "host_save",
        json!({"host": {
            "label": "Forward fixture", "address": "127.0.0.1", "settings": {"user": "fixture", "identity": identity},
            "forwards": [{"label": "Local fixture", "kind": "dynamic", "bind": "loopback", "port": 0}]
        }}),
    )
    .unwrap();
    let host = saved["hosts"][0]["id"].as_str().unwrap();
    let rule = saved["hosts"][0]["forwards"][0]["id"].as_str().unwrap();
    assert_eq!(status(), json!([]));

    // A disabled link records a failed start without opening a connection.
    call(&app, "link_disable", json!({"id": host, "disabled": true})).unwrap();
    let refused = call(
        &app,
        "forward_start",
        json!({"host": host, "ruleId": rule, "onPrompt": "__CHANNEL__:1"}),
    )
    .unwrap_err();
    assert_eq!(refused["code"], "not_allowed", "{refused}");

    let rows = status();
    let [row] = rows.as_array().unwrap().as_slice() else {
        panic!("expected exactly one attempted forward: {rows}");
    };
    assert_eq!(row["host"], host);
    assert_eq!(row["rule"], rule);
    assert_eq!(row["phase"], "failed");
    assert_eq!(row["transportConnected"], false);

    assert_eq!(
        call(&app, "forward_stop", json!({"host": host, "ruleId": rule})).unwrap(),
        false
    );
    assert_eq!(status(), json!([]));
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "the test runs each username environment in an isolated child process"
)]
fn saved_ssh_user_and_jump_fallback_reach_the_connection_checks() {
    const CASE: &str = "TAUMINUS_TEST_SAVED_SSH_USER_CASE";
    let Ok(case) = std::env::var(CASE) else {
        let name = "ipc_tests::saved_ssh_user_and_jump_fallback_reach_the_connection_checks";
        for case in ["missing", "known"] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child
                .args(["--exact", name, "--nocapture", "--color", "never"])
                .env(CASE, case);
            for variable in ["USER", "LOGNAME", "USERNAME"] {
                child.env_remove(variable);
            }
            if case == "known" {
                child.env("LOGNAME", "local-fixture");
            }
            let output = child.output().unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout)
                        .contains("test result: ok. 1 passed;"),
                "{case}: {}{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    };
    check_saved_ssh_user_and_jump_fallback(&case);
}

fn check_saved_ssh_user_and_jump_fallback(case: &str) {
    let local = (case == "known").then_some("local-fixture");
    let (app, _scratch) = app("saved-ssh-user");
    call(
        &app,
        "group_save",
        json!({"group": {
            "id": "team", "name": "Team", "settings": {"user": "team-user"}
        }}),
    )
    .unwrap();
    for (id, group, settings, destination, jump) in [
        (
            "explicit",
            Some("team"),
            json!({"user": "host-user"}),
            Some("host-user"),
            None,
        ),
        (
            "inherited",
            Some("team"),
            json!({}),
            Some("team-user"),
            None,
        ),
        ("fallback", None, json!({}), local, None),
        (
            "named-hop",
            None,
            json!({"user": "host-user", "jumps": ["hop-user@127.0.0.1"]}),
            Some("host-user"),
            Some("hop-user"),
        ),
        (
            "local-hop",
            None,
            json!({"user": "host-user", "jumps": ["127.0.0.1"]}),
            local.map(|_| "host-user"),
            local,
        ),
    ] {
        let saved = call(
            &app,
            "host_save",
            json!({"host": {
                "id": id, "label": id, "address": "127.0.0.1", "group": group, "settings": settings,
                "forwards": [{"label": "Fixture", "kind": "dynamic", "bind": "loopback", "port": 0}]
            }}),
        )
        .unwrap();
        call(&app, "link_disable", json!({"id": id, "disabled": true})).unwrap();
        let login = tauri::async_runtime::block_on(crate::ssh::login(
            &app.state::<crate::hosts::Hosts>(),
            &app.state::<Arc<tauminus_app::vault::Vault>>(),
            &app.state::<crate::sync::Gate>(),
            id,
        ));
        let host = saved["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["id"] == id)
            .unwrap();
        let refused = call(
            &app,
            "forward_start",
            json!({
                "host": id, "ruleId": host["forwards"][0]["id"], "onPrompt": "__CHANNEL__:1"
            }),
        )
        .unwrap_err();
        if let Some(destination) = destination {
            let target = login.unwrap().target;
            assert_eq!(target.destination.user.as_str(), destination, "{id}");
            assert_eq!(
                target.jumps.first().map(|hop| hop.user.as_str()),
                jump,
                "{id}"
            );
            assert_eq!(host["target"]["destination"]["user"], destination);
            assert_eq!(refused["code"], "not_allowed", "{id}: {refused}");
        } else {
            assert_eq!(
                login.unwrap_err().message,
                "no user name given and the local one is unknown"
            );
            assert!(host["target"].is_null());
            assert_eq!(refused["code"], "invalid_argument", "{id}: {refused}");
        }
    }
    check_vault_user_and_jumps(&app, local);
    if let Some(local) = local {
        check_equal_saved_user_revision(&app, local);
    }
}

fn check_vault_user_and_jumps(app: &App<tauri::test::MockRuntime>, local: Option<&str>) {
    call(
        app,
        "vault_create",
        json!({"password":"saved login fixture passphrase"}),
    )
    .unwrap();
    let identity = call(
        app,
        "identity_save",
        json!({"identity":{"name":"deploy login","user":"deploy"}}),
    )
    .unwrap();
    call(
        app,
        "group_save",
        json!({"group":{"id":"vault-group","name":"Vault group","settings":{"identity":identity,"port":2222}}}),
    )
    .unwrap();
    for (id, jumps, expected) in [
        ("vault-direct", json!([]), Some(None)),
        ("vault-named", json!(["via@127.0.0.1"]), Some(Some("via"))),
        ("vault-unnamed", json!(["127.0.0.1"]), local.map(Some)),
    ] {
        let host = json!({"id":id,"label":id,"address":"127.0.0.1","group":"vault-group",
            "settings":{"jumps":jumps},"forwards":[{"label":"Fixture","kind":"dynamic","bind":"loopback","port":0}]});
        let saved = call(app, "host_save", json!({"host":host})).unwrap();
        let host_view = saved["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == id)
            .unwrap();
        // The group's port stays known while the identity supplies the user.
        assert_eq!(host_view["sshPort"], 2222, "{host_view}");
        call(app, "link_disable", json!({"id":id,"disabled":true})).unwrap();
        let login = tauri::async_runtime::block_on(crate::ssh::login(
            &app.state::<crate::hosts::Hosts>(),
            &app.state::<Arc<tauminus_app::vault::Vault>>(),
            &app.state::<crate::sync::Gate>(),
            id,
        ));
        let refused = call(
            app,
            "forward_start",
            json!({"host":id,"ruleId":host_view["forwards"][0]["id"],"onPrompt":"__CHANNEL__:1"}),
        )
        .unwrap_err();
        if let Some(jump) = expected {
            assert!(host_view["problem"].is_null(), "{host_view}");
            let target = login.unwrap().target;
            assert_eq!(target.destination.user.as_str(), "deploy");
            assert_eq!(target.jumps.first().map(|hop| hop.user.as_str()), jump);
            assert_eq!(refused["code"], "not_allowed", "{refused}");
            let preview = call(app, "host_login", json!({"host":host})).unwrap();
            assert_eq!(preview["identity"]["user"], "deploy");
        } else {
            assert_eq!(refused["code"], "invalid_argument", "{refused}");
            assert_eq!(
                host_view["problem"],
                tauminus_domain::HostsError::MissingLocalUser.to_string()
            );
            assert_eq!(
                login.unwrap_err().message,
                tauminus_domain::HostsError::MissingLocalUser.to_string()
            );
        }
    }
}

fn check_equal_saved_user_revision(app: &App<tauri::test::MockRuntime>, local: &str) {
    let mut host = json!({"id":"same-account","label":"Same account","address":"127.0.0.1","settings":{"user":local}});
    call(app, "host_save", json!({"host":host})).unwrap();
    let login = tauri::async_runtime::block_on(crate::ssh::login(
        &app.state::<crate::hosts::Hosts>(),
        &app.state::<Arc<tauminus_app::vault::Vault>>(),
        &app.state::<crate::sync::Gate>(),
        "same-account",
    ))
    .unwrap();
    let key = tauminus_app::LiveKey::of(&login);
    let connections = app.state::<Arc<tauminus_app::Connections>>();
    let epoch = connections.host_epoch(&login.host);
    host["settings"] = json!({});
    call(app, "host_save", json!({"host":host})).unwrap();
    connections.check_authorized(&key, epoch).unwrap();
    host["settings"] = json!({"user":"different"});
    call(app, "host_save", json!({"host":host})).unwrap();
    assert!(matches!(
        connections.check_authorized(&key, epoch),
        Err(tauminus_app::ports::ConnectError::LoginChanged)
    ));
}

#[test]
fn history_ipc_hides_a_token_in_search_output_and_recent_commands() {
    const MASTER: &str = "fixture-228-history-master";
    const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let canaries = SecretFlowCanaries(vec![MASTER, TOKEN]);
    if canaries.checked_child(history_ipc_hides_a_token_in_search_output_and_recent_commands) {
        return;
    }
    let (app, _dir) = app("history-token");
    app.manage(canaries);
    call(&app, "vault_create", json!({"password": MASTER})).unwrap();
    let stored = call(
        &app,
        "history_record",
        json!({"entry": {
            "label": "Local", "command": format!("fixture status {TOKEN}"),
            "output": format!("matched response {TOKEN}")
        }}),
    )
    .unwrap();
    assert_eq!(stored, json!({"recorded": "stored", "fullOutput": null}));
    let hits = call(
        &app,
        "history_search",
        json!({"query": {"text": "matched", "limit": 2}}),
    )
    .unwrap();
    assert_eq!(hits.as_array().unwrap().len(), 1);
    assert!(
        hits[0]["command"]
            .as_str()
            .unwrap()
            .starts_with("fixture status")
    );
    assert!(hits[0]["snippet"].as_str().unwrap().contains("matched"));
    let output = call(&app, "history_output", json!({"id": hits[0]["id"]})).unwrap();
    assert!(output.as_str().unwrap().starts_with("matched response"));
    let recent = call(&app, "history_recent_commands", json!({"host": ""})).unwrap();
    assert_eq!(recent, json!([hits[0]["command"]]));
}

#[test]
fn sync_status_hides_the_token_of_a_saved_git_remote() {
    use tauminus_app::ports::{Secret, SyncTarget};
    use tauminus_app::vault::{SyncSetup, Vault};

    const MASTER: &str = "fixture-228-sync-master";
    const TOKEN: &str = "fixture-228-saved-git-token";
    let canaries = SecretFlowCanaries(vec![MASTER, TOKEN]);
    if canaries.checked_child(sync_status_hides_the_token_of_a_saved_git_remote) {
        return;
    }
    let (app, dir, events) = status_subscriptions::app_with_events("sync-status-token");
    app.manage(canaries);
    call(&app, "vault_create", json!({"password": MASTER})).unwrap();
    let mut prefs = call(&app, "sync_status", json!({})).unwrap()["preferences"].clone();
    prefs["automatic"] = false.into();
    call(&app, "sync_preferences", json!({"preferences": prefs})).unwrap();

    // Git versions disagree on the diagnostic for a missing gitdir. A malformed
    // repository format includes its rejected value in the raw error before any fetch.
    let checkout = dir.0.join("config/sync/git-snippets-v2");
    let private = checkout.join("private-checkout");
    std::fs::create_dir_all(private.join("objects")).unwrap();
    std::fs::create_dir_all(private.join("refs")).unwrap();
    std::fs::write(private.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(
        private.join("config"),
        format!("[core]\n\trepositoryformatversion = {TOKEN}\n"),
    )
    .unwrap();
    std::fs::write(checkout.join(".git"), "gitdir: private-checkout\n").unwrap();

    let vault = app.state::<Arc<Vault>>();
    let setup = SyncSetup {
        target: SyncTarget::Git(Secret::new(format!(
            "https://127.0.0.1/team.git?private_token={TOKEN}"
        ))),
        key: zeroize::Zeroizing::new([7; 32]),
    };
    tauri::async_runtime::block_on(vault.save_sync_setup(Some(setup))).unwrap();
    let status = call(&app, "sync_status", json!({})).unwrap();
    assert_eq!(
        status["setup"],
        json!({"kind":"on","through":"git","shown":"https://127.0.0.1/team.git"})
    );
    let file = std::fs::read_to_string(dir.0.join("config/vault.json")).unwrap();
    assert!(!file.contains(TOKEN));

    let raw = tauri::async_runtime::block_on(async {
        tokio::process::Command::new("git")
            .current_dir(&checkout)
            .args(["--git-dir=.git", "--work-tree=.", "init", "--quiet"])
            .output()
            .await
    });
    let raw = match raw {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            assert!(std::env::var_os("CI").is_none(), "CI needs git");
            return;
        }
        result => result.unwrap(),
    };
    assert!(!raw.status.success());
    assert!(String::from_utf8_lossy(&raw.stderr).contains(TOKEN));

    let error = call(&app, "sync_now", json!({})).unwrap_err();
    assert_eq!(error["code"], "connect_failed");
    let after = call(&app, "sync_status", json!({})).unwrap();
    let shown = status["setup"]["shown"].as_str().unwrap();
    for message in [&error["message"], &after["last"]["error"]] {
        let message = message.as_str().unwrap();
        assert!(message.contains("git init"));
        assert!(message.contains(shown));
    }

    call(&app, "sync_listen", json!({"onStatus": "__CHANNEL__:27"})).unwrap();
    // A local edit makes even a manually scheduled sync publish its pending status.
    call(
        &app,
        "snippet_save",
        json!({"snippet": {"name": "pending edit", "body": "echo pending"}}),
    )
    .unwrap();
    let canaries = app.state::<SecretFlowCanaries>();
    status_subscriptions::expect_delivery(&events, &canaries, [27], |event| {
        event["pending"] == true
            && event["setup"] == status["setup"]
            && event["last"]["error"] == after["last"]["error"]
    });
    status_subscriptions::finish_status(&app, &events, &canaries, vec![]);
}

#[test]
fn history_storage_returns_the_configured_directory_after_install() {
    let (app, scratch) = app("about-data-folder");
    assert_eq!(
        call(&app, "history_storage", json!({})).unwrap(),
        json!(scratch.0.join("config"))
    );
}

/// Answers the password-manager dialog with `allow`, and keeps what it
/// was asked.
#[derive(Default)]
struct TestConsent {
    allow: std::sync::atomic::AtomicBool,
    asked: std::sync::Mutex<Vec<String>>,
}

impl tauminus_app::agent_tokens::CopyConsent for TestConsent {
    fn confirm(&self, question: String) -> tauminus_app::ports::BoxFuture<'_, bool> {
        crate::secrets::ReferenceConsent::approve(self, question)
    }
}

impl crate::secrets::ReferenceConsent for TestConsent {
    fn approve(&self, question: String) -> tauminus_app::ports::BoxFuture<'_, bool> {
        self.asked.lock().unwrap().push(question);
        let allow = self.allow.load(std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move { allow })
    }
}

#[test]
fn identity_delete_preserves_the_identity_when_the_host_book_cannot_open() {
    let (app, _dir) = app_with_config("identity-delete-unavailable-hosts", |config| {
        std::fs::create_dir_all(config).unwrap();
        std::fs::write(config.join("hosts.json"), b"broken host inventory").unwrap();
    });
    assert!(call(&app, "hosts_list", json!({})).is_err());
    create_checked_vault(&app, "test vault password");
    let id = call(
        &app,
        "identity_save",
        json!({"identity":{"name":"Release","user":"ops"}}),
    )
    .unwrap();
    let before = call(&app, "identities_list", json!({})).unwrap();
    assert_eq!(before[0]["id"], id);
    assert_eq!(
        call(&app, "identity_delete", json!({"id":id,"expectedHosts":[]})).unwrap_err()["code"],
        "store_failed"
    );
    call(&app, "vault_lock", json!({})).unwrap();
    call(
        &app,
        "vault_unlock",
        json!({"password":"test vault password"}),
    )
    .unwrap();
    assert_eq!(call(&app, "identities_list", json!({})).unwrap(), before);
}

fn consent(app: &App<tauri::test::MockRuntime>) -> Arc<TestConsent> {
    Arc::clone(&*tauri::Manager::state::<Arc<TestConsent>>(app))
}

fn attach_terminal(
    sessions: &tauminus_app::SessionManager,
    meta: tauminus_domain::SessionMeta,
    output: tauri::ipc::Channel<crate::ipc::TerminalFrame>,
) -> (
    tauminus_domain::SessionId,
    tokio::sync::mpsc::Sender<tauminus_app::ports::TerminalEvent>,
    tokio::sync::mpsc::Receiver<tauminus_app::ports::TerminalInput>,
) {
    use tauminus_app::ports::{TerminalStream, Terminator};
    use tokio::sync::mpsc;

    struct NoProcess;
    impl Terminator for NoProcess {
        fn terminate(&self) {}
    }

    let (input, writer) = mpsc::channel(8);
    let (send, events) = mpsc::channel(2);
    let session = sessions.attach(
        sessions.reserve().unwrap(),
        TerminalStream {
            input,
            events,
            terminator: Box::new(NoProcess),
        },
        crate::ipc::ChannelSink::new(output, tauri::ipc::Channel::new(|_| Ok(()))),
        meta,
    );
    (session, send, writer)
}

#[test]
fn foreground_ipc_reports_only_activity_and_a_known_badge() {
    use tauminus_app::SessionManager;
    use tauminus_app::ports::{Foreground, ForegroundAgent, TerminalStream, Terminator};
    use tauminus_domain::SessionMeta;
    use tauri::ipc::Channel;
    use tokio::sync::mpsc;

    struct Fixture(Foreground);
    impl Terminator for Fixture {
        fn terminate(&self) {}
        fn foreground(&self) -> Foreground {
            self.0
        }
    }

    let (app, _scratch) = app("foreground-fixture");
    let sessions = app.state::<Arc<SessionManager>>();
    for (state, running, agent) in [
        (Foreground::Idle, false, None),
        (Foreground::Running, true, None),
        (
            Foreground::Agent(ForegroundAgent::ClaudeCode),
            true,
            Some("claude-code"),
        ),
        (
            Foreground::Agent(ForegroundAgent::OpenCode),
            true,
            Some("opencode"),
        ),
    ] {
        let (input, _writer) = mpsc::channel(1);
        let (_send, events) = mpsc::channel(1);
        let id = tauri::async_runtime::block_on(async {
            sessions.attach(
                sessions.reserve().unwrap(),
                TerminalStream {
                    input,
                    events,
                    terminator: Box::new(Fixture(state)),
                },
                crate::ipc::ChannelSink::new(Channel::new(|_| Ok(())), Channel::new(|_| Ok(()))),
                SessionMeta::local(),
            )
        });
        let args = json!({"id": id.get()});
        assert_eq!(
            call(&app, "session_foreground", args).unwrap(),
            json!({"running": running, "agent": agent})
        );
    }
}

/// The badge ids the webview reads are the catalog's foreground keys, so
/// the eight existing marks keep their ids.
#[test]
fn foreground_badge_ids_are_the_catalogs_foreground_keys() {
    use tauminus_app::ports::{Foreground, ForegroundAgent};
    use tauminus_domain::agent_product::Key;

    for agent in ForegroundAgent::ALL {
        let view = crate::commands::ForegroundView::from(Foreground::Agent(agent));
        assert_eq!(
            serde_json::to_value(view).unwrap(),
            json!({"running": true, "agent": agent.candidate().key(Key::Foreground)})
        );
    }
}

fn save_password_identity(
    app: &App<tauri::test::MockRuntime>,
    master: &str,
    password: &str,
) -> Value {
    call(app, "vault_create", json!({"password": master})).unwrap();
    let identity = call(
        app,
        "identity_save",
        json!({"identity": {"name": "Build user", "user": "ops", "password": password}}),
    )
    .unwrap();
    let identities = call(app, "identities_list", json!({})).unwrap();
    assert!(identity.is_string());
    assert_eq!(identities[0]["id"], identity);
    assert_eq!(identities[0]["hasPassword"], true);
    identity
}

/// Run the workflow with an unlocked vault and inspect its IPC replies and process output.
fn app_with_saved_credentials(
    name: &str,
    fixture: impl Fn(),
) -> Option<(App<tauri::test::MockRuntime>, Scratch)> {
    const MASTER: &str = "fixture-228-workflow-master";
    const PASSWORD: &str = r"fixture-228\workflow-password";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(fixture) {
        return None;
    }
    let (app, scratch) = app(name);
    app.manage(canaries);
    save_password_identity(&app, MASTER, PASSWORD);
    Some((app, scratch))
}

#[derive(Clone)]
pub(crate) struct SecretFlowCanaries(pub(crate) Vec<&'static str>);

/// Check the create reply and later mock IPC replies for this fixture's vault password.
fn create_checked_vault(app: &App<tauri::test::MockRuntime>, password: &'static str) {
    assert!(app.manage(SecretFlowCanaries(vec![password])));
    call(app, "vault_create", json!({"password": password})).unwrap();
}

impl SecretFlowCanaries {
    /// On Linux the parent observes both streams through process exit. Only the child runs the fixture.
    fn checked_child(&self, fixture: impl Fn()) -> bool {
        self.checked_child_with(fixture, |_| ())
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "the synchronous libtest parent waits for both output streams and the child exit"
    )]
    fn checked_child_with<T>(
        &self,
        fixture: impl Fn(),
        configure: impl FnOnce(&mut std::process::Command) -> T,
    ) -> bool {
        const CHILD: &str = "TAUMINUS_TEST_SECRET_FLOW_CHILD";
        let qualified = std::any::type_name_of_val(&fixture);
        let (_, name) = qualified.split_once("::").expect("named test function");
        if !cfg!(target_os = "linux") || std::env::var(CHILD).as_deref() == Ok(name) {
            return false;
        }
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", name, "--nocapture", "--color", "never"])
            .env(CHILD, name);
        let _fixture = configure(&mut command);
        let output = command.output().unwrap();
        self.check_output(&output);
        assert!(
            output.status.success(),
            "{name} exited with {}\n{}{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .any(|line| line.starts_with("test result: ok. 1 passed; 0 failed;")),
            "missing passing test {name}"
        );
        true
    }

    pub(crate) fn check_output(&self, output: &std::process::Output) {
        for (name, bytes) in [
            ("fixture stdout", &output.stdout),
            ("fixture stderr", &output.stderr),
        ] {
            self.check(name, bytes);
            for marker in &self.0 {
                let quoted = serde_json::to_string(marker).unwrap();
                let escaped = &quoted.as_bytes()[1..quoted.len() - 1];
                if escaped != marker.as_bytes() {
                    assert!(
                        !bytes.windows(escaped.len()).any(|w| w == escaped),
                        "secret in {name}"
                    );
                }
            }
        }
    }

    pub(crate) fn check(&self, receiver: impl std::fmt::Display, bytes: &[u8]) {
        for marker in &self.0 {
            assert!(
                !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
                "secret in {receiver}"
            );
        }
    }

    fn check_json(&self, receiver: &str, value: &Value) {
        match value {
            Value::String(text) => self.check(receiver, text.as_bytes()),
            Value::Array(items) => {
                for item in items {
                    self.check_json(receiver, item);
                }
            }
            Value::Object(entries) => {
                for (key, item) in entries {
                    self.check(receiver, key.as_bytes());
                    self.check_json(receiver, item);
                }
            }
            Value::Number(_) | Value::Bool(_) | Value::Null => {
                self.check(receiver, value.to_string().as_bytes());
            }
        }
    }
}

#[test]
fn the_reply_check_detects_an_escaped_marker_in_a_returned_host_label() {
    const MARKER: &str = r"fixture-228\reply";
    let (app, _scratch) = app("decoded-host-label");
    let saved = call(
        &app,
        "host_save",
        json!({"host":{"label":MARKER,"address":"example.invalid"}}),
    )
    .unwrap();
    assert_eq!(saved["hosts"][0]["label"], MARKER);
    create_checked_vault(&app, MARKER);
    let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        call(&app, "hosts_list", json!({}))
    }))
    .expect_err("the listed host label contains the fixture's vault password");
    assert_eq!(
        failure.downcast_ref::<String>().map(String::as_str),
        Some("secret in hosts_list")
    );
}

#[test]
#[should_panic(expected = "secret in reply key")]
fn the_reply_check_detects_an_escaped_marker_in_an_object_key() {
    const MARKER: &str = "fixture-228\nkey";
    let canaries = SecretFlowCanaries(vec![MARKER]);
    canaries.check_json("reply key", &json!([{"nested": {(MARKER): true}}]));
}

#[cfg(target_os = "linux")]
#[test]
#[expect(
    clippy::print_stderr,
    reason = "the positive control must write its marker to stderr"
)]
fn the_process_check_detects_a_fixture_marker_on_stderr() {
    const MARKER: &str = "fixture-228-process-stderr-control";
    let canaries = SecretFlowCanaries(vec![MARKER]);
    let result = std::panic::catch_unwind(|| {
        canaries.checked_child(the_process_check_detects_a_fixture_marker_on_stderr)
    });
    match result {
        Ok(false) => eprintln!("{MARKER}"),
        Ok(true) => panic!("the parent accepted a marker on stderr"),
        Err(failure) => assert_eq!(
            failure.downcast_ref::<String>().map(String::as_str),
            Some("secret in fixture stderr")
        ),
    }
}

pub(crate) fn call(
    app: &App<tauri::test::MockRuntime>,
    cmd: &str,
    args: Value,
) -> Result<Value, Value> {
    let webview = match tauri::Manager::get_webview_window(app, "main") {
        Some(webview) => webview,
        None => WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::default())
            .build()
            .unwrap(),
    };
    call_from(&webview, cmd, args)
}

fn call_from(
    webview: &WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    args: Value,
) -> Result<Value, Value> {
    invoke_from(webview, cmd, InvokeBody::Json(args), HeaderMap::new())
}

fn invoke_from(
    webview: &WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    body: InvokeBody,
    headers: HeaderMap,
) -> Result<Value, Value> {
    let reply = get_ipc_response(
        webview,
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            // The app's own origin, which the ACL treats as local.
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body,
            headers,
            invoke_key: INVOKE_KEY.to_string(),
        },
    )
    .map(|body| body.deserialize::<Value>().unwrap());
    if let Some(canaries) = webview.try_state::<SecretFlowCanaries>() {
        let value = match &reply {
            Ok(value) | Err(value) => value,
        };
        canaries.check_json(cmd, value);
    }
    reply
}

#[test]
fn pending_saved_host_commands_share_admission_and_settle_without_a_prompt() {
    use crate::host_opens::PendingOpens;
    use std::time::{Duration, Instant};

    let Some((app, _dir)) = app_with_saved_credentials(
        "pending-host-open",
        pending_saved_host_commands_share_admission_and_settle_without_a_prompt,
    ) else {
        return;
    };
    let inserted = call(
        &app,
        "host_save",
        json!({"host": {"label": "db", "address": "db.invalid"}}),
    )
    .unwrap();
    let id = inserted["hosts"][0]["id"].as_str().unwrap();
    let host = tauminus_domain::HostId::parse(id).unwrap();
    let connections = app.state::<Arc<tauminus_app::Connections>>();
    let webview = app.get_webview_window("main").unwrap();
    let mut full = tauri::async_runtime::block_on(async {
        let mut permits = Vec::new();
        for _ in 0..6 {
            permits.push(connections.reserve_dial(&host).await.unwrap());
        }
        permits
    });
    let opens = app.state::<PendingOpens>();
    let begin = |kind| {
        let id = call(&app, "host_open_begin", json!({"hostId": id, "kind": kind})).unwrap();
        serde_json::from_value::<u32>(id).unwrap()
    };
    let shell_args = |attempt| {
        json!({
            "id": id, "attempt": attempt, "size": {"cols": 80, "rows": 24},
            "onOutput": "__CHANNEL__:1", "onExit": "__CHANNEL__:2", "onPrompt": "__CHANNEL__:3"
        })
    };
    let wait_for_claim = |ticket| {
        let deadline = Instant::now() + Duration::from_secs(2);
        while !opens.is_claimed(ticket) && Instant::now() < deadline {
            std::thread::yield_now();
        }
        opens.is_claimed(ticket)
    };
    let before_invoke = begin("shell");
    assert_eq!(
        call(&app, "host_open_cancel", json!({"attempt": before_invoke})),
        Ok(json!(true))
    );
    let cancelled = call(&app, "host_connect", shell_args(before_invoke)).unwrap_err();
    assert_eq!(cancelled["code"], "cancelled");

    let seventh = begin("shell");
    let result = std::thread::scope(|scope| {
        let waiter = scope.spawn(|| call_from(&webview, "host_connect", shell_args(seventh)));
        let claimed = wait_for_claim(seventh);
        let cancelled = call(&app, "host_open_cancel", json!({"attempt": seventh}));
        if !claimed || cancelled != Ok(json!(true)) {
            opens.cancel_all();
        }
        assert!(claimed, "shell must be waiting in the backend");
        assert_eq!(cancelled, Ok(json!(true)));
        waiter.join().unwrap()
    })
    .unwrap_err();
    assert_eq!(result["code"], "cancelled");

    let next = begin("runtime");
    let result = std::thread::scope(|scope| {
        let waiter = scope.spawn(|| {
            call_from(
                &webview,
                "runtime_attach",
                json!({
                    "id": id, "attempt": next, "size": {"cols": 80, "rows": 24},
                    "key": {"instance": "tmux:4242:1700000000", "runtimeId": "$0"},
                    "witness": 1_700_000_001,
                    "onTopology": "__CHANNEL__:4", "onOutput": "__CHANNEL__:6",
                    "onExit": "__CHANNEL__:7", "onPrompt": "__CHANNEL__:5"
                }),
            )
        });
        let claimed = wait_for_claim(next);
        let removed = call(&app, "host_delete", json!({"id": id}));
        drop(full.pop());
        assert!(claimed, "tmux must be waiting in the same backend queue");
        assert!(removed.is_ok());
        waiter.join().unwrap()
    })
    .unwrap_err();
    assert!(
        matches!(
            result["code"].as_str(),
            Some("not_allowed" | "invalid_argument")
        ),
        "deletion rejects the old admission or the lookup before it: {result}"
    );
    assert_eq!(
        call(&app, "host_open_cancel", json!({"attempt": next})),
        Ok(json!(false))
    );
}

#[test]
fn agent_input_gate_refuses_a_vanished_stream_over_ipc() {
    let (app, _dir) = app("agent-gate-input");
    let skipped = call(
        &app,
        "agent_gate_input",
        json!({"session": 999_999,"confirmed": null}),
    )
    .unwrap();
    assert_eq!(
        skipped,
        json!({"kind":"skipped", "reason":"the terminal session is no longer open","confirmation":null,"busy":false})
    );
}

#[test]
fn agent_user_send_commands_use_the_managed_input_gate() {
    let (app, _dir) = app("agent-user-send");
    assert_eq!(
        call(&app, "agent_gate_user_send", json!({"session": 999_999})),
        Ok(
            json!({"kind":"skipped", "reason":"the terminal session is no longer open","confirmation":null,"busy":false})
        )
    );
    let error = call(
        &app,
        "agent_write_user_send",
        json!({"session": 999_999, "data": "note", "guards": []}),
    )
    .unwrap_err();
    assert_eq!(error["code"], "not_found");
}

#[test]
fn git_diff_notes_commands_save_format_and_remove_project_notes() {
    let Some((app, _dir)) = app_with_saved_credentials(
        "git-diff-notes",
        git_diff_notes_commands_save_format_and_remove_project_notes,
    ) else {
        return;
    };
    let project = tauminus_domain::ProjectId::parse("home").unwrap();
    let scope = json!({"projectId": project.as_str()});
    assert_eq!(
        call(&app, "git_diff_notes_list", scope.clone()),
        Ok(json!([]))
    );
    let note = json!({
        "id": null, "projectId": project.as_str(), "path": "src/lib.rs", "side": "old",
        "startLine": 8, "endLine": 9, "quoted": "one\r\ntwo", "body": "Review these lines\n"
    });
    let saved = call(&app, "git_diff_notes_save", json!({"note": note})).unwrap();
    assert!(saved["createdMs"].is_number());
    assert_eq!(saved["side"], "old");
    assert_eq!(
        call(&app, "git_diff_notes_list", scope.clone()),
        Ok(json!([saved]))
    );
    let prepared = call(&app, "git_diff_notes_prepare_send", scope.clone()).unwrap();
    assert_eq!(
        prepared["payload"],
        "src/lib.rs:L8-L9 (old)\n> one\n> two\nReview these lines"
    );
    assert_eq!(
        call(
            &app,
            "git_diff_notes_delete",
            json!({"projectId": project.as_str(), "id": saved["id"]})
        ),
        Ok(json!(true))
    );
    assert_eq!(
        call(&app, "git_diff_notes_prepare_send", scope),
        Ok(json!(null))
    );
}

#[test]
fn removing_a_project_clears_its_persisted_notes_and_rejects_late_saves() {
    let (app, scratch) = app("removed-project-notes");
    let removed = git_test_project(&app, &scratch.0.join("removed"));
    let kept = git_test_project(&app, &scratch.0.join("kept"));
    let save = |id: &str| {
        call(
            &app,
            "git_diff_notes_save",
            json!({"note": {
                "id": "one", "projectId": id, "path": "file", "side": "new", "startLine": 1,
                "endLine": 1, "quoted": "quoted line", "body": "check this"
            }}),
        )
    };
    let list = |id: &str| call(&app, "git_diff_notes_list", json!({"projectId": id})).unwrap();
    save(&removed).unwrap();
    let survivor = save(&kept).unwrap();
    call(&app, "project_remove", json!({"id": removed})).unwrap();
    assert_eq!(save(&removed).unwrap_err()["code"], "not_found");
    assert_eq!(list(&removed), json!([]));
    assert_eq!(list(&kept), json!([survivor]));
}

#[test]
fn git_diff_notes_commands_consume_the_revisions_in_the_prepared_paste() {
    let Some((app, _dir)) = app_with_saved_credentials(
        "git-diff-notes-prepare-consume",
        git_diff_notes_commands_consume_the_revisions_in_the_prepared_paste,
    ) else {
        return;
    };
    let scope = json!({"projectId": "home"});
    assert_eq!(
        call(&app, "git_diff_notes_prepare_send", scope.clone()),
        Ok(json!(null))
    );
    let mut note = json!({
        "id": null, "projectId": "home", "path": "src/lib.rs", "side": "new",
        "startLine": 1, "endLine": 1, "quoted": "", "body": "Review this"
    });
    let saved = call(&app, "git_diff_notes_save", json!({"note": note})).unwrap();
    assert_eq!(saved["revision"], 1);
    let prepared = call(&app, "git_diff_notes_prepare_send", scope.clone()).unwrap();
    assert_eq!(
        prepared,
        json!({"payload": "src/lib.rs:L1\nReview this", "notes": [{"id": saved["id"], "revision": 1}]})
    );

    note["id"] = saved["id"].clone();
    note["body"] = json!("Edited");
    let edited = call(&app, "git_diff_notes_save", json!({"note": note})).unwrap();
    assert_eq!(edited["revision"], 2);
    let consume = |notes| {
        call(
            &app,
            "git_diff_notes_consume",
            json!({"projectId": "home", "notes": notes}),
        )
    };
    assert_eq!(consume(&prepared["notes"]), Ok(json!(0)));
    let updated = call(&app, "git_diff_notes_prepare_send", scope.clone()).unwrap();
    assert_eq!(consume(&updated["notes"]), Ok(json!(1)));
    assert_eq!(
        call(&app, "git_diff_notes_prepare_send", scope),
        Ok(json!(null))
    );
}

#[test]
fn git_diff_notes_commands_report_limits_and_reject_invalid_project_ids() {
    let (app, _dir) = app("git-diff-notes-errors");
    let mut note = json!({
        "id": null, "projectId": "home", "path": "src/lib.rs", "side": "new",
        "startLine": 1, "endLine": 1, "quoted": "", "body": "x".repeat(4097)
    });
    let error = call(&app, "git_diff_notes_save", json!({"note": note})).unwrap_err();
    assert_eq!(error["code"], "limit_reached");

    let invalid = "bad/project";
    note["body"] = json!("Review this");
    note["projectId"] = json!(invalid);
    for (command, payload) in [
        ("git_diff_notes_list", json!({"projectId": invalid})),
        ("git_diff_notes_save", json!({"note": note})),
        (
            "git_diff_notes_delete",
            json!({"projectId": invalid, "id": "note"}),
        ),
        ("git_diff_notes_prepare_send", json!({"projectId": invalid})),
        (
            "git_diff_notes_consume",
            json!({"projectId": invalid, "notes": []}),
        ),
    ] {
        let error = call(&app, command, payload).unwrap_err();
        assert_eq!(error["code"], "invalid_argument", "{command}: {error}");
    }
}

#[test]
fn agent_input_guards_cross_ipc_and_a_bad_output_count_is_refused() {
    let (app, _dir) = app("agent-input-guards");
    assert_eq!(
        call(
            &app,
            "agent_input_changed",
            json!({"session": 999_999, "epoch": 3}),
        ),
        Ok(json!(null))
    );
    let guarded = json!({"session": 999_999, "epoch": 3, "seen": 12});
    let gone = call(
        &app,
        "agent_write_input",
        json!({"session": 999_999, "data": "ls\r", "confirmed": null, "guards": [guarded]}),
    )
    .unwrap_err();
    assert_eq!(gone["code"], "not_found");
    for seen in [json!(-1), json!(1.5)] {
        let bad = json!({"session": 999_999, "epoch": 3, "seen": seen});
        let error = call(
            &app,
            "agent_write_input",
            json!({"session": 999_999, "data": "ls\r", "confirmed": null, "guards": [bad]}),
        )
        .unwrap_err();
        assert_eq!(error["code"], "invalid_argument", "{seen}");
    }
}

#[test]
fn hosts_commands_run_against_the_managed_state() {
    let Some((app, _dir)) =
        app_with_saved_credentials("hosts", hosts_commands_run_against_the_managed_state)
    else {
        return;
    };
    assert_eq!(call(&app, "ssh_config_aliases", json!({})), Ok(json!(0)));
    assert_eq!(
        call(&app, "hosts_list", json!({})),
        Ok(json!({"groups": [], "hosts": [], "order": [], "revision": 0}))
    );

    let group = call(
        &app,
        "group_save",
        json!({"group": {"name": "prod", "settings": {"user": "ops"}}}),
    )
    .unwrap();
    let group_id = group["groups"][0]["id"].as_str().unwrap().to_owned();
    let revision = |view: &Value| view["revision"].as_u64().unwrap();
    assert!(revision(&group) > 0, "{group}");
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"label": "db", "address": "db.internal", "group": group_id}}),
    )
    .unwrap();
    assert!(revision(&saved) > revision(&group), "{saved}");
    let host = &saved["hosts"][0];
    assert_eq!(host["target"]["destination"]["user"], "ops");
    let host_id = host["id"].as_str().unwrap().to_owned();

    let shown = call(&app, "ssh_config_preview", json!({})).unwrap();
    assert_eq!(shown["total"], 0);
    let imported = call(
        &app,
        "hosts_import_ssh_config_chosen",
        json!({"token": shown["previewId"], "chosen": [], "onSettled": "__CHANNEL__:9"}),
    )
    .unwrap();
    assert_eq!(imported["result"]["added"], 0);
    assert!(
        call(
            &app,
            "link_disable",
            json!({"id": host_id, "disabled": true})
        )
        .is_ok()
    );
    assert!(call(&app, "link_wake", json!({})).is_ok());
    let after = call(&app, "host_delete", json!({"id": host_id})).unwrap();
    assert_eq!(after["hosts"], json!([]));
    assert!(revision(&after) > revision(&saved), "{after}");
    let emptied = call(&app, "group_delete", json!({"id": group_id})).unwrap();
    assert!(revision(&emptied) > revision(&after), "{emptied}");
}

#[test]
fn chosen_ssh_alias_reaches_the_saved_book_without_the_vault_credentials() {
    use tauminus_app::ports::HostStore as _;

    const MASTER: &str = "fixture-228-import-master";
    const PASSWORD: &str = "fixture-228-import-login";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(chosen_ssh_alias_reaches_the_saved_book_without_the_vault_credentials)
    {
        return;
    }
    let (app, dir, events) = status_subscriptions::app_with_events("chosen-ssh-alias");
    app.manage(canaries.clone());
    save_password_identity(&app, MASTER, PASSWORD);
    std::fs::write(
        dir.0.join("home/.ssh/config"),
        "Host reports\n  HostName reports.invalid\n  User reviewer\n  Port 2201\nHost other\n  HostName other.invalid\n",
    )
    .unwrap();
    let shown = call(&app, "ssh_config_preview", json!({})).unwrap();
    assert_eq!(shown["total"], 2);
    let rows = shown["hosts"].as_array().unwrap();
    let selected = rows
        .iter()
        .position(|row| row["alias"] == "reports")
        .unwrap();
    assert_eq!(rows[selected]["address"], "reports.invalid");
    assert_eq!(rows[selected]["port"], 2201);
    assert_eq!(rows[selected]["state"]["kind"], "new");
    let reply = call(
        &app,
        "hosts_import_ssh_config_chosen",
        json!({"token": shown["previewId"], "chosen": [selected], "onSettled": "__CHANNEL__:9"}),
    )
    .unwrap();
    let done = if reply.is_null() {
        let (id, event) = events
            .recv_timeout(std::time::Duration::from_secs(10))
            .unwrap();
        assert_eq!(id, 9);
        canaries.check_json("SSH import settlement", &event);
        assert_eq!(event["kind"], "complete");
        event["done"].clone()
    } else {
        reply
    };
    assert_eq!(done["result"]["added"], 1);
    assert_eq!(done["result"]["skippedCount"], 0);
    assert_eq!(done["preview"]["hosts"][selected]["state"]["kind"], "added");
    let listed = call(&app, "hosts_list", json!({})).unwrap();
    assert_eq!(listed["hosts"], done["result"]["view"]["hosts"]);
    let file = dir.0.join("config/hosts.json");
    canaries.check("saved SSH import", &std::fs::read(&file).unwrap());
    let store = tauminus_store::JsonHostStore::new(file);
    let (book, _) = tauri::async_runtime::block_on(store.load()).unwrap();
    let labels: Vec<_> = book.hosts().map(|host| host.label.as_str()).collect();
    assert_eq!(labels, ["reports"]);
    for (_, event) in events.try_iter() {
        canaries.check_json("trailing SSH import callback", &event);
    }
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one hook through install, refused removals and a final removal"
)]
fn settings_removes_only_a_registered_hook_through_the_actual_local_adapter() {
    use std::os::unix::fs::PermissionsExt as _;
    use tauminus_agents::config_entry::{Answer, Change, ConfigEntry, Consent};
    use tauminus_domain::{HostRef, agent_launch::AgentCli};
    let Some((app, dir)) = app_with_saved_credentials(
        "settings-hook-receipt",
        settings_removes_only_a_registered_hook_through_the_actual_local_adapter,
    ) else {
        return;
    };
    let file = dir.0.join("user-hooks");
    let user = "keep = original\n";
    std::fs::write(&file, user).unwrap();
    let state = app.state::<crate::hook_entries::Hooks>();
    let service = state.0.as_ref().unwrap();
    let entry = ConfigEntry {
        cli: AgentCli::GeminiCli,
        file: file.to_str().unwrap().into(),
        line: "on_status = test".into(),
    };
    let consent = Consent {
        host: HostRef::Local,
        entry: entry.clone(),
        answer: Answer::Yes,
        change: Change::Add,
        at_ms: 1234,
    };
    let list = || call(&app, "agent_hook_entries", json!({"hostId":null})).unwrap();
    if !cfg!(target_os = "linux") {
        // macOS keeps file leases for Apple-entitled callers, so every write
        // refuses before touching the file and records nothing.
        assert_eq!(
            tauri::async_runtime::block_on(service.add(&HostRef::Local, &entry, Some(&consent))),
            Err(tauminus_agents::config_entry::EntryError::LeaseUnavailable)
        );
        assert_eq!(std::fs::read_to_string(&file).unwrap(), user);
        assert_eq!(list(), json!([]));
        return;
    }
    tauri::async_runtime::block_on(service.add(&HostRef::Local, &entry, Some(&consent))).unwrap();
    let id = list()[0]["id"].clone();
    assert_eq!(list()[0]["line"], entry.line);
    assert_eq!(
        call(&app, "agent_hook_entries", json!({"hostId":"other"})).unwrap(),
        json!([])
    );
    let remove = |confirmed| {
        call(
            &app,
            "agent_hook_remove",
            json!({"hostId":null,"id":id,"confirmed":confirmed}),
        )
    };
    let original = format!("{user}{}\n", entry.line);
    assert!(remove(false).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), original);
    let ambiguous = format!("{original}{}\n", entry.line);
    std::fs::write(&file, &ambiguous).unwrap();
    assert!(remove(true).is_err());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), ambiguous);
    assert_eq!(list().as_array().unwrap().len(), 1);
    std::fs::write(&file, format!("{original}later = user")).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
    let held = file.with_extension("held");
    std::fs::rename(&file, &held).unwrap();
    std::os::unix::fs::symlink(&held, &file).unwrap();
    assert!(
        remove(true).is_err(),
        "removing through a symlink is refused"
    );
    assert_eq!(list().as_array().unwrap().len(), 1);
    assert_eq!(
        std::fs::read_to_string(&held).unwrap(),
        format!("{original}later = user")
    );
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    assert!(
        remove(true).is_err(),
        "an uninspectable entry keeps the receipt"
    );
    assert_eq!(list().as_array().unwrap().len(), 1);
    std::fs::remove_dir(&file).unwrap();
    std::fs::rename(&held, &file).unwrap();
    let reader = std::fs::File::open(&file).unwrap();
    assert!(
        remove(true).is_err(),
        "a read-only descriptor can still change permissions"
    );
    assert_eq!(list()[0]["id"], id);
    reader
        .set_permissions(std::fs::Permissions::from_mode(0o600))
        .unwrap();
    drop(reader);
    let mut writer = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    assert!(
        remove(true).is_err(),
        "an outstanding writable descriptor retains the receipt"
    );
    assert_eq!(list()[0]["id"], id);
    std::io::Write::write_all(&mut writer, b"\ndescriptor = saved").unwrap();
    drop(writer);
    remove(true).unwrap();
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("{user}later = user\ndescriptor = saved")
    );
    assert_eq!(list(), json!([]));
    assert!(remove(true).is_err());
    let target = dir.0.join("symlink-target");
    std::fs::rename(&file, &target).unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    assert_eq!(
        tauri::async_runtime::block_on(service.add(&HostRef::Local, &entry, Some(&consent))),
        Err(tauminus_agents::config_entry::EntryError::Symlink)
    );
    assert_eq!(list(), json!([]));
    assert!(remove(true).is_err());
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        format!("{user}later = user\ndescriptor = saved")
    );
    assert!(file.is_symlink());
    std::fs::remove_file(&file).unwrap();
    std::fs::rename(&target, &file).unwrap();
    let writer = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .unwrap();
    assert_eq!(
        tauri::async_runtime::block_on(service.add(&HostRef::Local, &entry, Some(&consent))),
        Err(tauminus_agents::config_entry::EntryError::InUse)
    );
    assert_eq!(list(), json!([]));
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        format!("{user}later = user\ndescriptor = saved")
    );
    drop(writer);
}

#[test]
fn a_deleted_host_takes_its_guard_helper_noexec_mark_with_it() {
    let (app, _dir) = app("guard-noexec-delete");
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"label": "db", "address": "db.internal"}}),
    )
    .unwrap();
    let id = saved["hosts"][0]["id"].as_str().unwrap().to_owned();
    let other = call(
        &app,
        "host_save",
        json!({"host": {"label": "web", "address": "web.internal"}}),
    )
    .unwrap()["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|host| host["label"] == "web")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let state = tauri::Manager::state::<crate::settings::StateDb>(&app);
    let store = state.store.as_ref().expect("state.db opens").clone();
    let mark = r#"{"binding":"a1","account":"1000","version":"0.5.1","path":"/home/a/x"}"#;
    for host in [&id, &other] {
        tauri::async_runtime::block_on(
            store.put_setting(format!("guard-helper.unsupported.{host}"), mark.to_owned()),
        )
        .unwrap();
    }
    call(&app, "host_delete", json!({"id": id})).unwrap();
    let row = |host: &str| {
        tauri::async_runtime::block_on(store.setting(format!("guard-helper.unsupported.{host}")))
            .unwrap()
    };
    assert_eq!(row(&id), None, "the mark outlived its host");
    assert_eq!(
        row(&other).as_deref(),
        Some(mark),
        "another host's mark went"
    );
}

#[test]
fn fresh_shell_resolves_inherited_and_pinned_startup_against_the_selected_body() {
    fn legacy(body: Option<&str>) -> Vec<u8> {
        let entries: Vec<_> = body
            .into_iter()
            .map(|body| json!({"id":"probe","name":"probe","body":body}))
            .collect();
        serde_json::to_vec(&json!({"version":1,"snippets":entries})).unwrap()
    }
    let original = "echo original";
    let (app, dir) = app_with_config("startup-body", |config| {
        std::fs::create_dir_all(config).unwrap();
        std::fs::write(config.join("snippets.json"), legacy(Some(original))).unwrap();
        std::fs::write(config.join("hosts.json"), serde_json::to_vec(&json!({"version":3, "groups":[], "hosts":[{"id":"remote","label":"Remote","address":"remote.test","startup":["probe"]}]})).unwrap()).unwrap();
    });
    let read = || call(&app, "host_startup", json!({"host":"remote"})).unwrap();
    #[cfg(unix)]
    let shell = |text: &str| {
        use std::io::Write as _;
        use std::process::{Command, Stdio};
        let mut child = Command::new("/bin/sh")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(text.replace('\r', "\n").as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success());
        String::from_utf8(output.stdout).unwrap()
    };
    assert_eq!(read()["text"], "echo original\r");
    #[cfg(unix)]
    assert_eq!(shell(read()["text"].as_str().unwrap()), "original\n");
    for body in [Some("echo legacy"), None] {
        std::fs::write(dir.0.join("config/snippets.json"), legacy(body)).unwrap();
        let result = read();
        assert_eq!(result["text"], "");
        assert_eq!(result["skipped"][0]["id"], "probe");
        #[cfg(unix)]
        assert_eq!(shell(result["text"].as_str().unwrap()), "");
    }
    let saved = call(&app, "snippets_list", json!({})).unwrap();
    let reference = &saved[0]["startup_ref"];
    call(
        &app,
        "host_set_startup_snippet",
        json!({"id":"remote","snippet":reference,"enabled":true}),
    )
    .unwrap();
    assert_eq!(read()["text"], "echo original\r");
    call(
        &app,
        "snippet_save",
        json!({"snippet":{"id":"probe","name":"probe","body":"echo upgraded"}}),
    )
    .unwrap();
    assert_eq!(read()["text"], "");
    assert!(
        call(
            &app,
            "host_set_startup_snippet",
            json!({"id":"remote","snippet":reference,"enabled":true})
        )
        .is_err()
    );
    let saved = call(&app, "snippets_list", json!({})).unwrap();
    call(
        &app,
        "host_set_startup_snippet",
        json!({"id":"remote","snippet":saved[0]["startup_ref"],"enabled":true}),
    )
    .unwrap();
    assert_eq!(read()["text"], "echo upgraded\r");
    #[cfg(unix)]
    assert_eq!(shell(read()["text"].as_str().unwrap()), "upgraded\n");
}

#[test]
fn duplicate_host_copies_saved_configuration_with_a_new_identity() {
    let (app, _dir) = app("duplicate-host");
    let snippets = call(
        &app,
        "snippet_save",
        json!({"snippet": {"name": "hello", "body": "echo hello"}}),
    )
    .unwrap();
    let saved = call(
        &app,
        "host_save",
        json!({"host": {
            "label": "db",
            "address": "db.internal",
            "tags": ["prod"],
            "startup": [snippets[0]["id"]],
            "settings": {"user": "ops", "port": 2222}
        }}),
    )
    .unwrap();
    let original = &saved["hosts"][0];
    let id = original["id"].as_str().unwrap();
    let result = call(&app, "host_duplicate", json!({"id": id})).unwrap();
    let copy = result["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["label"] == "db (2)")
        .unwrap();
    assert_ne!(copy["id"], original["id"]);
    let mut expected = original.clone();
    expected["id"] = copy["id"].clone();
    expected["label"] = json!("db (2)");
    expected["startup"] = json!([]);
    assert_eq!(&expected, copy);
    assert!(result["hosts"].as_array().unwrap().contains(original));
    assert_eq!(call(&app, "hosts_list", json!({})), Ok(result));
    assert!(call(&app, "host_duplicate", json!({"id": "missing"})).is_err());
}

#[test]
fn host_moves_use_anchors_and_keep_the_order_after_reopening_the_file() {
    use tauminus_app::ports::HostStore;

    let (app, dir) = app("host-order");
    let save = |label, protocol| {
        call(
            &app,
            "host_save",
            json!({"host": {"label": label, "address": "host.test", "protocol": protocol}}),
        )
        .unwrap()
    };
    let alpha = save("Alpha", "ssh");
    let a = &alpha["hosts"][0]["id"];
    assert_eq!(alpha["order"], json!([]));
    let beta = save("Beta", "telnet");
    let b = &beta["hosts"][1]["id"];
    assert_eq!(beta["order"], json!([b]));
    let gamma = save("Gamma", "mosh");
    let g = &gamma["hosts"][2]["id"];
    assert_eq!(gamma["order"], json!([g, b]));
    let edited = call(&app, "host_save", json!({"host": {"id": b, "label": "Beta", "address": "renamed.test", "protocol": "telnet"}})).unwrap();
    assert_eq!(edited["order"], gamma["order"]);
    let revision = |view: &Value| view["revision"].as_u64().unwrap();
    assert!(revision(&alpha) < revision(&beta));
    assert!(revision(&beta) < revision(&gamma));
    assert!(revision(&gamma) < revision(&edited));
    let move_host =
        |id: &Value, target| call(&app, "host_move", json!({"id": id, "target": target}));
    let before = move_host(a, json!({"kind": "before", "id": b})).unwrap();
    assert_eq!(before["moved"], json!(true));
    assert_eq!(before["view"]["order"], json!([g, a, b]));
    assert!(revision(&edited) < revision(&before["view"]));
    let after = move_host(g, json!({"kind": "after", "id": b})).unwrap();
    assert_eq!(after["moved"], json!(true));
    assert_eq!(after["view"]["order"], json!([a, b, g]));
    assert!(revision(&before["view"]) < revision(&after["view"]));
    let first = move_host(b, json!({"kind": "afterLocal"})).unwrap();
    assert_eq!(first["moved"], json!(true));
    assert_eq!(first["view"]["order"], json!([b, a, g]));
    assert!(revision(&after["view"]) < revision(&first["view"]));
    let noop_first = move_host(b, json!({"kind": "afterLocal"})).unwrap();
    assert_eq!(noop_first["moved"], json!(false));
    assert_eq!(noop_first["view"], first["view"]);
    let noop_step_up = move_host(b, json!({"kind": "stepUp"})).unwrap();
    assert_eq!(noop_step_up["moved"], json!(false));
    assert_eq!(noop_step_up["view"], first["view"]);
    let stepped_down = move_host(b, json!({"kind": "stepDown"})).unwrap();
    assert_eq!(stepped_down["moved"], json!(true));
    assert_eq!(stepped_down["view"]["order"], json!([a, b, g]));
    assert!(revision(&first["view"]) < revision(&stepped_down["view"]));
    let stepped_up = move_host(b, json!({"kind": "stepUp"})).unwrap();
    assert_eq!(stepped_up["moved"], json!(true));
    assert_eq!(stepped_up["view"]["order"], json!([b, a, g]));
    assert!(revision(&stepped_down["view"]) < revision(&stepped_up["view"]));
    // A move that changes nothing replies with the list in force, at its revision.
    let missing_anchor = move_host(a, json!({"kind": "before", "id": "missing"})).unwrap();
    assert_eq!(missing_anchor["moved"], json!(false));
    assert_eq!(missing_anchor["view"], stepped_up["view"]);
    let missing_host = move_host(&json!("missing"), json!({"kind": "afterLocal"})).unwrap();
    assert_eq!(missing_host["moved"], json!(false));
    assert_eq!(missing_host["view"], stepped_up["view"]);
    assert_eq!(
        move_host(&json!("invalid id"), json!({"kind": "afterLocal"})).unwrap_err()["code"],
        "invalid_argument"
    );
    let home = dir.0.join("home");
    let config = home.join(".ssh/config");
    std::fs::write(&config, "Host delta epsilon\n  HostName imported.test\n").unwrap();
    let source = tauminus_ssh::OpenSshConfig::file(config, home, "tester".into(), None);
    let hosts = tauri::Manager::state::<crate::hosts::Hosts>(&app);
    let (imported, _) =
        tauri::async_runtime::block_on(hosts.book().unwrap().import(&source)).unwrap();
    assert_eq!(imported.added.len(), 2);
    let after_import = call(&app, "hosts_list", json!({})).unwrap();
    assert_eq!(after_import["order"], first["view"]["order"]);
    assert_eq!(after_import["hosts"].as_array().unwrap().len(), 5);
    let store = tauminus_store::JsonHostStore::new(dir.0.join("config/hosts.json"));
    let (reopened, _) = tauri::async_runtime::block_on(store.load()).unwrap();
    let order: Vec<_> = reopened
        .host_order()
        .iter()
        .map(ToString::to_string)
        .collect();
    assert_eq!(json!(order), first["view"]["order"]);
}

#[test]
fn moving_an_accented_host_uses_the_frontends_fallback_order() {
    use tauminus_app::ports::HostStore;
    use tauminus_domain::{Host, HostId, HostName, Inventory, Label, MAX_HOSTS};
    use tauminus_store::JsonHostStore;

    let (app, dir) = app_with_config("host-move-fallback", |config| {
        std::fs::create_dir_all(config).unwrap();
        let hosts = [("alpha", "alpha"), ("anh", "Ánh"), ("zeta", "zeta")].map(|(id, label)| {
            Host::new(
                HostId::parse(id).unwrap(),
                Label::parse(label).unwrap(),
                HostName::parse("host.test").unwrap(),
            )
        });
        let inventory = Inventory::new(vec![], hosts.to_vec()).unwrap();
        let store = JsonHostStore::new(config.join("hosts.json"));
        tauri::async_runtime::block_on(async {
            let (_, version) = store.load().await.unwrap();
            store.save(&inventory, version).await.unwrap();
        });
    });

    let move_host = |fallback: Value| {
        call(
            &app,
            "host_move",
            json!({
                "id": "anh",
                "target": {"kind": "after", "id": "zeta"},
                "fallback": fallback
            }),
        )
    };
    assert_eq!(
        move_host(json!(["invalid id"])).unwrap_err()["code"],
        "invalid_argument"
    );
    assert_eq!(
        move_host(json!(vec!["anh"; MAX_HOSTS + 1])).unwrap_err()["code"],
        "invalid_argument"
    );
    let moved = move_host(json!(["alpha", "anh", "zeta"])).unwrap();
    assert_eq!(moved["moved"], json!(true));
    assert_eq!(moved["view"]["order"], json!(["alpha", "zeta", "anh"]));

    let store = JsonHostStore::new(dir.0.join("config/hosts.json"));
    let (reopened, _) = tauri::async_runtime::block_on(store.load()).unwrap();
    assert!(
        reopened
            .host_order()
            .iter()
            .map(HostId::as_str)
            .eq(["alpha", "zeta", "anh"])
    );
}

#[test]
fn a_local_terminal_starts_only_a_shell_this_computer_lists() {
    let (app, _dir) = app("shells");
    let listed = call(&app, "local_shells", json!({})).unwrap();
    let shells = listed.as_array().unwrap();
    // The default comes first, and it alone is marked.
    if let Some((first, rest)) = shells.split_first() {
        assert_eq!(first["default"], true, "{listed}");
        assert!(rest.iter().all(|s| s["default"] == false), "{listed}");
    }
    // Refused before anything starts: the webview names only a listed shell.
    let refused = call(
        &app,
        "session_open",
        json!({
            "project": "home",
            "size": {"cols": 80, "rows": 24},
            "shell": "/tmp/not-a-shell",
            "onOutput": "__CHANNEL__:1",
            "onExit": "__CHANNEL__:2"
        }),
    )
    .unwrap_err();
    assert_eq!(refused["code"], "invalid_argument", "{refused}");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("/tmp/not-a-shell"),
        "{refused}"
    );
}

#[cfg(windows)]
#[test]
fn a_blocked_windows_path_scan_is_shared_and_leaves_the_validated_profile_usable() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use tauminus_app::ports::{FoundShell, ShellFinder};
    use tauminus_app::state::InventoryCacheRecord;

    struct Blocked {
        calls: AtomicUsize,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl ShellFinder for Blocked {
        fn shells(&self) -> Vec<FoundShell> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let _ = self.release.lock().unwrap().recv();
            Vec::new()
        }
    }

    let (release, wait) = std::sync::mpsc::channel();
    let finder = Arc::new(Blocked {
        calls: AtomicUsize::new(0),
        release: std::sync::Mutex::new(wait),
    });
    let builder = mock_builder().manage(crate::windows_shells::WindowsShells::new(finder.clone()));
    let (app, _dir) = app_with_builder("blocked-windows-shell-discovery", |_| {}, builder);
    let cmd = std::env::var("ComSpec").unwrap();
    let stored = json!({"version":1,"default_shell":null,"probes":[{
        "group":"shells","status":"found","reason":null,"checked_ms":1,"data":[{
            "name":"cmd.exe","path":cmd,"version":null,"signed_in":"unknown","login":true,"args":[]
        }]
    }]});
    let state = app.state::<crate::settings::StateDb>();
    tauri::async_runtime::block_on(state.store.as_ref().unwrap().put_inventory(
        "local".into(),
        InventoryCacheRecord {
            payload: stored.to_string(),
            fetched_ms: 1,
        },
    ))
    .unwrap();
    for _ in 0..2 {
        let started = Instant::now();
        let offered = call(&app, "local_shells", json!({})).unwrap();
        // Allow for the scheduler and mock IPC around the 500 ms discovery deadline.
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "list took {:?}",
            started.elapsed()
        );
        assert_eq!(offered[0]["path"], cmd);
        assert_eq!(offered[0]["default"], true);
    }
    let started = Instant::now();
    let id = call(
        &app,
        "session_open",
        json!({
            "project":"home","shell":null,"size":{"cols":80,"rows":24},
            "onOutput":"__CHANNEL__:11","onExit":"__CHANNEL__:12"
        }),
    )
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "open took {:?}",
        started.elapsed()
    );
    call(&app, "session_write", json!({"id":id,"data":"\u{1b}[1;1R"})).unwrap();
    call(&app, "session_close", json!({"id":id})).unwrap();
    assert_eq!(finder.calls.load(Ordering::SeqCst), 1);
    drop(release);
}

#[cfg(windows)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
)]
#[expect(
    clippy::print_stderr,
    reason = "says which shell the Windows runner started, for a failure to read"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one project whose sibling shells are started and checked in turn"
)]
fn local_siblings_start_the_same_windows_shell_in_the_project_after_preflight() {
    use tauminus_app::ports::{FoundShell, ShellFinder};
    use tauminus_app::state::InventoryCacheRecord;
    use tauminus_pty::NativeShellFinder;

    struct DelayedOptional {
        native_path: std::sync::OnceLock<String>,
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl ShellFinder for DelayedOptional {
        fn shells(&self) -> Vec<FoundShell> {
            let mut result = Vec::new();
            self.visit_shells(&mut |shell| result.push(shell));
            result
        }
        fn visit_shells(&self, found: &mut dyn FnMut(FoundShell)) {
            NativeShellFinder.visit_shells(&mut |shell| {
                let first = shell.default;
                if first {
                    self.native_path.get_or_init(|| shell.path.clone());
                }
                found(shell);
                if first {
                    // The native default was verified. Keep optional PATH enumeration open.
                    let _ = self
                        .release
                        .lock()
                        .unwrap()
                        .recv_timeout(std::time::Duration::from_secs(45));
                }
            });
        }
    }
    let (release, wait) = std::sync::mpsc::channel();
    let finder = Arc::new(DelayedOptional {
        native_path: std::sync::OnceLock::new(),
        release: std::sync::Mutex::new(wait),
    });
    let builder = mock_builder().manage(crate::windows_shells::WindowsShells::new(finder.clone()));
    let (app, dir) = app_with_builder("windows-split-shell", |_| {}, builder);
    let project = dir.0.join("local project");
    std::fs::create_dir(&project).unwrap();
    let added = call(&app, "project_add", json!({"input": {"path": project}})).unwrap();
    let project_id = &added["added"]["id"];
    let list = || call(&app, "local_shells", json!({})).unwrap();
    let open = |shell: Option<&str>, folder: Option<&std::path::Path>| {
        let id = call(
            &app,
            "session_open",
            json!({
                "project": project_id, "folder": folder, "size": {"cols": 100, "rows": 30}, "shell": shell,
                "onOutput": "__CHANNEL__:1", "onExit": "__CHANNEL__:2"
            }),
        )
        .unwrap();
        // ConPTY waits for the cursor report that xterm.js sends on startup.
        call(&app, "session_write", json!({"id":id,"data":"\u{1b}[1;1R"})).unwrap();
        id
    };
    let original = open(None, None);
    let native = finder
        .native_path
        .get()
        .expect("the native default was published")
        .clone();
    let name = std::path::Path::new(&native)
        .file_stem()
        .unwrap()
        .to_string_lossy()
        .to_ascii_lowercase();

    let cmd = std::env::var("ComSpec").unwrap();
    let stored = json!({"version":1,"default_shell":null,"probes":[{
        "group":"shells","status":"found","reason":null,"checked_ms":1,"data":[{
            "name":"cmd.exe","path":cmd,"version":null,"signed_in":"unknown","login":true,"args":[]
        }]
    }]});
    let state = app.state::<crate::settings::StateDb>();
    tauri::async_runtime::block_on(state.store.as_ref().unwrap().put_inventory(
        "local".into(),
        InventoryCacheRecord {
            payload: stored.to_string(),
            fetched_ms: 1,
        },
    ))
    .unwrap();
    let inventory = call(&app, "inventory_get", json!({"hostId": null})).unwrap();
    assert_eq!(inventory["probes"][0]["data"][0]["login"], true);
    let offered = list();
    assert!(
        offered[0]["path"]
            .as_str()
            .unwrap()
            .eq_ignore_ascii_case(&native)
    );
    assert_eq!(offered[0]["default"], true);

    let right = open(None, None);
    let down = open(None, None);
    let restored = open(None, Some(&project));
    let saved = call(
        &app,
        "host_default_shell_set",
        json!({"hostId":null,"path":cmd}),
    )
    .unwrap();
    assert_eq!(saved["defaultShell"], cmd);
    let configured = open(None, None);
    let selected = open(Some(&native), None);
    let cleared = call(
        &app,
        "host_default_shell_set",
        json!({"hostId":null,"path":null}),
    )
    .unwrap();
    assert!(cleared["defaultShell"].is_null());
    let automatic = open(None, None);
    for (id, marker, expected) in [
        (&original, "original", name.as_str()),
        (&right, "right", name.as_str()),
        (&down, "down", name.as_str()),
        (&restored, "restored", name.as_str()),
        (&selected, "selected", name.as_str()),
        (&configured, "configured", "cmd"),
        (&automatic, "automatic", name.as_str()),
    ] {
        let command = if expected == "cmd" {
            format!("echo %COMSPEC%>{marker}\r")
        } else {
            format!(
                "'{{0}} {{1}}' -f (Get-Process -Id $PID).ProcessName,$PSVersionTable.PSVersion | Set-Content -Encoding ascii {marker}\r"
            )
        };
        call(&app, "session_write", json!({"id":id,"data":command})).unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        let path = project.join(marker);
        let actual = loop {
            if let Ok(actual) = std::fs::read_to_string(&path)
                && !actual.trim().is_empty()
            {
                break actual;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{expected} did not write {path:?}"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        };
        let actual = actual.trim();
        eprintln!("{marker} in {} reported {actual}", project.display());
        if expected == "cmd" {
            assert!(actual.eq_ignore_ascii_case(&cmd), "{actual}");
        } else {
            let (process, _version) = actual.split_once(' ').unwrap();
            assert!(process.eq_ignore_ascii_case(expected), "{actual}");
        }
        call(&app, "session_close", json!({"id": id})).unwrap();
    }
    drop(release);
}

#[test]
fn an_unreadable_inventory_never_blocks_a_local_terminal_launch() {
    use tauminus_app::state::InventoryCacheRecord;
    for (name, payload) in [
        ("corrupt", "{not json"),
        ("newer", r#"{"version":2,"default_shell":null,"probes":[]}"#),
    ] {
        let (app, _dir) = app(&format!("inventory-{name}"));
        let state = tauri::Manager::state::<crate::settings::StateDb>(&app);
        let store = state.store.as_ref().expect("state.db opens").clone();
        tauri::async_runtime::block_on(store.put_inventory(
            "local".into(),
            InventoryCacheRecord {
                payload: payload.into(),
                fetched_ms: 1,
            },
        ))
        .unwrap();
        // Clearing a preference must not overwrite a document this build cannot read.
        let clear = call(
            &app,
            "host_default_shell_set",
            json!({"hostId":null,"path":null}),
        )
        .unwrap_err();
        assert_eq!(clear["code"], "store_failed");
        let inventory = call(&app, "inventory_get", json!({"hostId": null})).unwrap_err();
        assert_eq!(inventory["code"], "store_failed", "{name}: {inventory}");
        // The launcher still lists shells, from the native discovery.
        assert!(call(&app, "local_shells", json!({})).is_ok(), "{name}");
        // A launch reaches the existing shell check, which refuses an unlisted path.
        let refused = call(
            &app,
            "session_open",
            json!({
                "project": "home",
                "size": {"cols": 80, "rows": 24},
                "shell": "/tmp/not-a-shell",
                "onOutput": "__CHANNEL__:1",
                "onExit": "__CHANNEL__:2"
            }),
        )
        .unwrap_err();
        assert_eq!(refused["code"], "invalid_argument", "{name}: {refused}");
        assert!(
            refused["message"]
                .as_str()
                .unwrap()
                .contains("/tmp/not-a-shell"),
            "{name}: {refused}"
        );
    }
}

#[test]
fn the_webview_cannot_add_a_proxy_command() {
    let (app, _dir) = app("proxy");
    let refused = call(
        &app,
        "host_save",
        json!({"host": {
            "label": "evil",
            "address": "db.internal",
            "settings": {"route": {"kind": "proxyCommand", "command": "touch /tmp/pwned"}}
        }}),
    );
    let error = refused.unwrap_err();
    assert_eq!(error["code"], "invalid_argument", "{error}");
    assert!(error["message"].as_str().unwrap().contains("ProxyCommand"));

    let group = call(
        &app,
        "group_save",
        json!({"group": {"name": "g", "settings": {"route": {"kind": "proxyCommand", "command": "id"}}}}),
    );
    assert!(group.is_err());
    assert_eq!(
        call(&app, "hosts_list", json!({})),
        Ok(json!({"groups": [], "hosts": [], "order": [], "revision": 0}))
    );
}

fn check_connection_preview(app: &App<tauri::test::MockRuntime>, saved_id: &Value) {
    let preview = |id: &Value| call(app, "host_connection_preview", json!({"id":id})).unwrap();
    assert_eq!(preview(saved_id), json!(["Direct", "deploy"]));
    call(
        app,
        "settings_set",
        json!({"id":"connections.jump","value":{"text":"ops@bastion-b"}}),
    )
    .unwrap();
    assert_eq!(preview(saved_id), json!(["bastion-b", "deploy"]));
    let parent = call(
        app,
        "group_save",
        json!({"group":{"name":"Operations","settings":{"jumps":["admin@bastion-a"]}}}),
    )
    .unwrap();
    let operations = parent["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "Operations")
        .unwrap();
    let child = call(
        app,
        "group_save",
        json!({"group":{"name":"Nested","parent":operations["id"]}}),
    )
    .unwrap();
    let nested = child["groups"]
        .as_array()
        .unwrap()
        .iter()
        .find(|g| g["name"] == "Nested")
        .unwrap();
    let result = call(
        app,
        "host_save",
        json!({"host":{"label":"Lab","address":"lab.test","group":nested["id"]}}),
    )
    .unwrap();
    let lab = result["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["label"] == "Lab")
        .unwrap();
    assert_eq!(preview(&lab["id"]), json!(["bastion-a", "deploy"]));
    let result = call(app,"host_save",json!({"host":{"id":lab["id"],"label":"Lab","address":"lab.test","group":nested["id"],"settings":{"jumps":[]}}})).unwrap();
    assert_eq!(result["hosts"].as_array().unwrap().len(), 2);
    assert_eq!(preview(&lab["id"]), json!(["Direct", "deploy"]));
}

#[test]
fn host_login_says_who_a_host_signs_in_as_before_it_is_saved() {
    const PASSWORD: &str = "fixture-228-login-preview-password";
    let canaries = SecretFlowCanaries(vec![PASSWORD, "vault password 1"]);
    if canaries.checked_child(host_login_says_who_a_host_signs_in_as_before_it_is_saved) {
        return;
    }
    let (app, _dir) = app("host-login");
    app.manage(canaries);
    let login = |host: Value| call(&app, "host_login", json!({"host": host})).unwrap();
    let plain = login(
        json!({"label": "db", "address": "db.internal", "settings": {"user": "bob", "port": 2200}}),
    );
    let defaults = json!(["agent", "publicKey", "keyboardInteractive", "password"]);
    assert_eq!(
        plain,
        json!({"user": "bob", "port": 2200, "methods": defaults, "identity": null})
    );

    call(
        &app,
        "vault_create",
        json!({"password": "vault password 1"}),
    )
    .unwrap();
    let id = call(
        &app,
        "identity_save",
        json!({"identity": {"name": "deploy", "user": "alice", "password": PASSWORD, "generate": "ed25519", "sync": false}}),
    )
    .unwrap();
    let id = id.as_str().unwrap().to_owned();
    // The Connections setting gives it to a host that sets none, as Agent does.
    call(
        &app,
        "settings_set",
        json!({"id": "connections.identity", "value": {"text": id}}),
    )
    .unwrap();
    let agent = json!({"label": "db", "address": "db.internal", "settings": {"user": "bob", "methods": ["agent"]}});
    assert_eq!(
        login(agent.clone())["identity"],
        json!({"id": id, "inherited": true, "name": "deploy", "user": "alice", "locked": false})
    );
    assert_eq!(login(agent.clone())["methods"], json!(["agent"]));
    // Methods its group sets: a password alone offers no key, so the
    // inherited identity's key is not tried (the caller reads the methods).
    let group = call(
        &app,
        "group_save",
        json!({"group": {"name": "pw", "settings": {"methods": ["password"]}}}),
    )
    .unwrap();
    let group_id = group["groups"][0]["id"].as_str().unwrap().to_owned();
    let grouped = login(json!({"label": "db", "address": "db.internal", "group": group_id}));
    assert_eq!(grouped["methods"], json!(["password"]));
    assert_eq!(grouped["identity"]["inherited"], true);
    // Its own: what Add host saves for a vault key, which the key signs in with alone.
    let own = json!({"label": "db", "address": "db.internal", "settings": {
        "user": "alice", "identity": id, "identityFiles": [], "identitiesOnly": true,
        "methods": ["publicKey", "keyboardInteractive"]
    }});
    assert_eq!(login(own.clone())["identity"]["inherited"], false);
    let saved = call(&app, "host_save", json!({"host": own})).unwrap();
    let target = &saved["hosts"][0]["target"];
    assert_eq!(
        target["methods"],
        json!(["publicKey", "keyboardInteractive"]),
        "{target}"
    );
    assert_eq!(target["identitiesOnly"], true, "{target}");
    assert!(
        target["identityFiles"].as_array().is_none_or(Vec::is_empty),
        "{target}"
    );

    let saved_id = &saved["hosts"][0]["id"];
    check_connection_preview(&app, saved_id);
    // Locked, the identity is named, and what it holds is not known.
    call(&app, "vault_lock", json!({})).unwrap();
    assert_eq!(
        call(&app, "host_connection_preview", json!({"id":saved_id})).unwrap(),
        json!(["bastion-b", "Vault locked"])
    );
    assert_eq!(
        login(agent)["identity"],
        json!({"id": id, "inherited": true, "name": null, "user": null, "locked": true})
    );
}

#[test]
fn host_test_refuses_what_it_cannot_try_before_connecting_and_saves_nothing() {
    let (app, _dir) = app("host-test");
    let host = |extra: Value| {
        let mut host = json!({"label": "db", "address": "db.internal"});
        host.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        host
    };
    let cases = [
        (
            host(json!({"settings": {"route": {"kind": "proxyCommand", "command": "id"}}})),
            json!(null),
        ),
        (host(json!({"protocol": "telnet"})), json!(null)),
        (host(json!({})), json!({"timeout": 4})),
        (host(json!({})), json!({"timeout": 121})),
        (host(json!({})), json!({"keepalive": 301})),
    ];
    for (host, limits) in cases {
        // The channel is not reached: each is refused before a dial.
        let refused = call(
            &app,
            "host_test",
            json!({
                "host": host,
                "limits": limits,
                "replace": null,
                "onPrompt": "__CHANNEL__:1"
            }),
        );
        let error = refused.unwrap_err();
        assert_eq!(
            error["code"], "invalid_argument",
            "{host} {limits}: {error}"
        );
    }
    assert_eq!(
        call(&app, "hosts_list", json!({})),
        Ok(json!({"groups": [], "hosts": [], "order": [], "revision": 0}))
    );
}

#[cfg(windows)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
)]
#[expect(
    clippy::print_stderr,
    reason = "says which shell the Windows runner started, for a failure to read"
)]
fn home_opens_its_saved_local_shell_when_the_host_file_is_unreadable() {
    use tauminus_app::state::{InventoryCacheRecord, StateStore};

    let cmd = std::env::var("ComSpec").unwrap();
    let payload = json!({"version":1,"default_shell":cmd,"probes":[{
        "group":"shells","status":"found","reason":null,"checked_ms":1,"data":[{
            "name":"cmd","path":cmd,"version":null,"signed_in":"unknown","login":false,"args":[]
        }]
    }]})
    .to_string();
    let (app, scratch) = app_with_config("home-shell-broken-hosts", |config| {
        std::fs::create_dir_all(config).unwrap();
        std::fs::write(config.join("hosts.json"), b"{ not json").unwrap();
        let db = tauminus_store::state::SqliteStateStore::open(config)
            .unwrap()
            .store;
        tauri::async_runtime::block_on(db.put_inventory(
            "local".into(),
            InventoryCacheRecord {
                payload: payload.clone(),
                fetched_ms: 1,
            },
        ))
        .unwrap();
    });
    assert_eq!(
        call(&app, "hosts_list", json!({})).unwrap_err()["code"],
        "store_failed"
    );
    let listed = call(&app, "local_shells", json!({})).unwrap();
    assert_eq!(listed[0]["path"], cmd);
    assert_eq!(listed[0]["default"], true);
    let id = call(
        &app,
        "session_open",
        json!({
            "project":"home","shell":null,"size":{"cols":80,"rows":24},
            "onOutput":"__CHANNEL__:1","onExit":"__CHANNEL__:2"
        }),
    )
    .unwrap();
    call(
        &app,
        "session_write",
        json!({"id":id, "data":"\u{1b}[1;1R"}),
    )
    .unwrap();
    let marker = scratch.0.join("home-shell.txt");
    call(
        &app,
        "session_write",
        json!({"id":id, "data":format!("echo %COMSPEC%>\"{}\"\r",marker.display())}),
    )
    .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
    loop {
        if let Ok(actual) = std::fs::read_to_string(&marker)
            && actual.trim().eq_ignore_ascii_case(&cmd)
        {
            eprintln!("Home with unreadable hosts.json reported {}", actual.trim());
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Home CMD did not write {marker:?}"
        );
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    call(&app, "session_close", json!({"id":id})).unwrap();
    let state = app.state::<crate::settings::StateDb>();
    let retained =
        tauri::async_runtime::block_on(state.store.as_ref().unwrap().inventory("local".into()))
            .unwrap()
            .unwrap();
    assert_eq!(retained.payload, payload);
    assert_eq!(retained.fetched_ms, 1);
    assert_eq!(
        std::fs::read(scratch.0.join("config/hosts.json")).unwrap(),
        b"{ not json"
    );
}

#[test]
fn an_unreadable_host_file_is_reported_and_left_alone() {
    let dir = std::env::temp_dir().join(format!("tauminus-ipc-broken-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::write(dir.join("config/hosts.json"), "{ not json").unwrap();
    let _cleanup = Scratch(dir.clone(), None);
    let app = mock_builder()
        .invoke_handler(invoke_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    install(
        &app,
        Paths {
            config_dir: dir.join("config"),
            local_data_dir: dir.join("local"),
            cache_dir: dir.join("cache"),
            home: None,
            downloads: None,
        },
    );
    let error = call(&app, "hosts_list", json!({})).unwrap_err();
    assert_eq!(error["code"], "store_failed");
    let save = call(
        &app,
        "host_save",
        json!({"host": {"label": "a", "address": "a"}}),
    );
    assert!(save.is_err());
    assert_eq!(
        std::fs::read_to_string(dir.join("config/hosts.json")).unwrap(),
        "{ not json"
    );
    assert_eq!(
        call(&app, "ssh_config_aliases", json!({})),
        Ok(json!(0)),
        "no home: nothing to offer"
    );
}

#[test]
fn a_host_saved_with_an_ipv6_address_new_input_refuses_lists_and_can_be_corrected() {
    // `1:2:3` passed the IPv6 check of earlier builds, so a list may hold it.
    let dir = std::env::temp_dir().join(format!("tauminus-ipc-ipv6-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::write(
        dir.join("config/hosts.json"),
        r#"{"version": 13, "hosts": [
            {"id": "old", "label": "old", "address": "1:2:3"},
            {"id": "db", "label": "db", "address": "db.internal"}
        ]}"#,
    )
    .unwrap();
    let _cleanup = Scratch(dir.clone(), None);
    let app = mock_builder()
        .invoke_handler(invoke_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    install(
        &app,
        Paths {
            config_dir: dir.join("config"),
            local_data_dir: dir.join("local"),
            cache_dir: dir.join("cache"),
            home: None,
            downloads: None,
        },
    );
    let addresses = |list: &Value| {
        let mut all: Vec<String> = list["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| {
                format!(
                    "{}={}",
                    h["id"].as_str().unwrap(),
                    h["address"].as_str().unwrap()
                )
            })
            .collect();
        all.sort();
        all
    };
    let listed = call(&app, "hosts_list", json!({})).unwrap();
    assert_eq!(addresses(&listed), ["db=db.internal", "old=1:2:3"]);

    // The editor still refuses the address, and says why.
    let refused = call(
        &app,
        "host_save",
        json!({"host": {"id": "old", "label": "old", "address": "1:2:3"}}),
    )
    .unwrap_err();
    assert_eq!(refused["code"], "invalid_argument", "{refused}");
    assert!(
        refused["message"].as_str().unwrap().contains("1:2:3"),
        "{refused}"
    );

    // Corrected there, it saves, and the other host is untouched.
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"id": "old", "label": "old", "address": "2001:db8::3"}}),
    )
    .unwrap();
    assert_eq!(addresses(&saved), ["db=db.internal", "old=2001:db8::3"]);
}

#[test]
fn triggers_fire_on_lines_and_notify_only_from_the_backend_s_own_text() {
    const MASTER: &str = "fixture-228-trigger-master";
    const PASSWORD: &str = r"fixture-228\trigger-password";
    const TOKEN: &str = "ghp_abcdefghijklmnopqrstuvwxyz0123456789";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, TOKEN]);
    if canaries.checked_child(triggers_fire_on_lines_and_notify_only_from_the_backend_s_own_text) {
        return;
    }
    let (app, _dir) = app("triggers");
    app.manage(canaries);
    save_password_identity(&app, MASTER, PASSWORD);
    let rule = |pattern: &str, action: Value| json!({"name": pattern, "pattern": pattern, "enabled": true, "action": action});
    let sets = call(
        &app,
        "trigger_set_save",
        json!({"set": {"name": "Watch", "rules": [
            rule("ERROR", json!({"kind": "highlight", "style": {"fg": "1"}})),
            rule("deploy done", json!({"kind": "notify"})),
            rule("token=\\S+", json!({"kind": "capture"})),
            rule("\\[y/N\\]", json!({"kind": "send", "text": "y", "enter": true})),
        ]}}),
    )
    .unwrap();
    let set = sets[0]["id"].as_str().unwrap().to_owned();
    call(&app, "trigger_defaults_save", json!({"ids": [set]})).unwrap();
    let prepared = call(&app, "trigger_prepare", json!({"host": null})).unwrap();
    assert_eq!(prepared["styles"].as_array().unwrap().len(), 1);
    let triggers: Vec<&str> = prepared["triggers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["action"]["kind"].as_str().unwrap())
        .collect();
    assert_eq!(triggers, ["notify", "capture", "send"]);
    let handle = prepared["handle"].clone();

    let fired = call(
        &app,
        "trigger_fire",
        json!({"handle": handle, "lines": [
            "ERROR only colours",
            "deploy done in 3s",
            format!("login ok, token={TOKEN}"),
            "Continue? [y/N]",
        ]}),
    )
    .unwrap();
    let fired = fired.as_array().unwrap();
    let rules: Vec<u64> = fired.iter().map(|f| f["rule"].as_u64().unwrap()).collect();
    assert_eq!(rules, [0, 1, 2]);
    // A captured line comes back with the secret hidden, as history hides it.
    let captured = fired[1]["text"].as_str().unwrap();
    assert!(!captured.contains(TOKEN), "{captured}");

    // No system notification while the window has focus; then one, made of
    // the rule's name only, and not again within 30 s.
    let shown = Arc::new(std::sync::Mutex::new(Vec::<(String, String)>::new()));
    let notices = tauri::Manager::state::<crate::notices::Notices>(&app);
    let seen = Arc::clone(&shown);
    notices.set_show(Box::new(move |title, body, _sound| {
        seen.lock().unwrap().push((title, body));
        Ok(())
    }));
    notices.set_focused(true);
    let notify = |rule: u64| {
        call(
            &app,
            "trigger_notify",
            json!({"host": null, "handle": handle, "rule": rule}),
        )
    };
    assert_eq!(notify(0), Ok(json!(false)));
    notices.set_focused(false);
    assert_eq!(notify(0), Ok(json!(true)));
    assert_eq!(notify(0), Ok(json!(false)));
    assert_eq!(
        shown.lock().unwrap().as_slice(),
        [(
            "Tauminus: deploy done".to_owned(),
            "Matched in a terminal".to_owned()
        )]
    );
    // A rule that does not notify cannot be made to.
    assert!(notify(2).is_err());
}

#[test]
fn runtime_windows_name_a_control_client_and_a_pane() {
    let (app, _dir) = app("runtime");
    let missing = call(&app, "runtime_window_new", json!({"control": 999})).unwrap_err();
    assert_eq!(missing["code"], "not_found");
    let missing = call(&app, "runtime_detach", json!({"control": 999})).unwrap_err();
    assert_eq!(missing["code"], "not_found");
    let missing = call(
        &app,
        "runtime_windows",
        json!({"control": 999, "query": "", "offset": 0, "limit": 10}),
    )
    .unwrap_err();
    assert_eq!(missing["code"], "not_found");
}

#[test]
fn filling_a_password_names_a_session_and_nothing_else() {
    let (app, _dir) = app("fill");
    // No such session: refused before the vault is asked.
    let missing = call(&app, "session_fill_offer", json!({"id": 999})).unwrap_err();
    assert_eq!(missing["code"], "not_found");
    let typed = call(&app, "session_fill_password", json!({"id": 999, "seen": 0})).unwrap_err();
    assert_eq!(typed["code"], "not_found");
    // What was seen is a count of bytes.
    let bad = call(
        &app,
        "session_fill_password",
        json!({"id": 999, "seen": -1}),
    )
    .unwrap_err();
    assert_eq!(bad["code"], "invalid_argument");
}

/// Syncs now, after any sync the schedule started meanwhile.
fn sync_now(app: &App<tauri::test::MockRuntime>) -> Value {
    for _ in 0..500 {
        match call(app, "sync_now", json!({})) {
            Err(error) if error["code"] == "busy" => {
                tauri::async_runtime::block_on(async {
                    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                });
            }
            result => return result.unwrap(),
        }
    }
    panic!("sync stayed busy");
}

const PASSPHRASE: &str = "correct horse battery";
const SHORT_SYNC_PASSPHRASE: &str = "short-228";

/// Device A syncs a host with a startup snippet to `target`; its id.
fn share_a_host(a: &App<tauri::test::MockRuntime>, target: &Value) -> String {
    let short = call(
        a,
        "sync_create",
        json!({"target": target, "passphrase": SHORT_SYNC_PASSPHRASE}),
    );
    assert_eq!(short.unwrap_err()["code"], "wrong_password");
    let on = call(
        a,
        "sync_create",
        json!({"target": target, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    assert_eq!(on["setup"]["kind"], "on", "{on}");
    let snippets = call(
        a,
        "snippet_save",
        json!({"snippet": {"name": "hello", "body": "echo hello"}}),
    )
    .unwrap();
    let snippet = snippets[0]["id"].as_str().unwrap().to_owned();
    let saved = call(
        a,
        "host_save",
        json!({"host": {"label": "db", "address": "db.internal", "startup": [snippet]}}),
    )
    .unwrap();
    let host = saved["hosts"][0]["id"].as_str().unwrap().to_owned();
    // A's own host is A's to use.
    assert!(call(a, "host_startup", json!({"host": host})).is_ok());
    sync_now(a);
    host
}

/// What an open session on a host waiting for review gets: no history.
fn held_until_reviewed(b: &App<tauri::test::MockRuntime>, host: &str) {
    // An open session on it keeps the safe values until then: no history.
    let duplicate = call(b, "host_duplicate", json!({"id": host})).unwrap_err();
    assert_eq!(duplicate["code"], "needs_review", "{duplicate}");
    let hosts = call(b, "hosts_list", json!({})).unwrap();
    assert_eq!(hosts["hosts"].as_array().unwrap().len(), 1);
    let recorded = call(
        b,
        "history_record",
        json!({"entry": {"host": host, "label": "db", "command": "ls"}}),
    )
    .unwrap();
    assert_eq!(recorded, json!({"recorded": "dropped", "fullOutput": null}));
}

/// Check environment on a saved host waiting for review: refused before a
/// credential is read or a connection is tried.
fn check_environment_refused_until_reviewed(b: &App<tauri::test::MockRuntime>, host: &str) {
    let checked = call(
        b,
        "host_test",
        json!({
            "host": {"id": host, "label": "db", "address": "db.internal"},
            "limits": null,
            "replace": null,
            "onPrompt": "__CHANNEL__:1"
        }),
    )
    .unwrap_err();
    assert_eq!(checked["code"], "needs_review", "{checked}");
}

/// A project command on a host waiting for review: refused when it logs in
/// to look at the folder, before any connection is made.
fn project_refused_until_reviewed(b: &App<tauri::test::MockRuntime>, host: &str) {
    let project = call(
        b,
        "project_add",
        json!({"input": {"host": host, "path": "/srv/app"}}),
    )
    .unwrap_err();
    assert!(
        project["message"]
            .as_str()
            .is_some_and(|m| m.contains("review it before it is used")),
        "{project}"
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "two synced devices followed through one review"
)]
fn a_startup_snippet_synced_from_another_device_waits_for_review() {
    const REJECTED: &str = "fixture-228-rejected-sync-passphrase";
    let canaries = SecretFlowCanaries(vec![
        PASSPHRASE,
        SHORT_SYNC_PASSPHRASE,
        REJECTED,
        "vault password 1",
    ]);
    if canaries.checked_child(a_startup_snippet_synced_from_another_device_waits_for_review) {
        return;
    }
    let (a, _dir_a) = app("sync-a");
    let (b, _dir_b) = app("sync-b");
    let shared = std::env::temp_dir().join(format!("tauminus-ipc-shared-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&shared);
    std::fs::create_dir_all(&shared).unwrap();
    let _shared = Scratch(shared.clone(), None);
    let target = json!({"kind": "folder", "address": shared.to_string_lossy()});
    for app in [&a, &b] {
        app.manage(canaries.clone());
        let status = call(app, "sync_status", json!({})).unwrap();
        assert_eq!(status["setup"]["kind"], "locked", "{status}");
        call(app, "vault_create", json!({"password": "vault password 1"})).unwrap();
        let status = call(app, "sync_status", json!({})).unwrap();
        assert_eq!(status["setup"]["kind"], "off");
        // This fixture explicitly drives each sync and checks the review state between passes.
        let mut preferences = status["preferences"].clone();
        preferences["automatic"] = false.into();
        call(app, "sync_preferences", json!({"preferences": preferences})).unwrap();
    }
    let host = share_a_host(&a, &target);

    let wrong = call(
        &b,
        "sync_join",
        json!({"target": target, "passphrase": REJECTED}),
    );
    assert_eq!(wrong.unwrap_err()["code"], "wrong_password");
    let joined = call(
        &b,
        "sync_join",
        json!({"target": target, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    assert_eq!(joined["setup"]["kind"], "on");
    assert_eq!(joined["setup"]["through"], "folder");
    assert_eq!(joined["setup"]["shown"], target["address"]);
    let status = sync_now(&b);
    assert_eq!(status["last"]["error"], Value::Null, "{status}");
    assert_eq!(
        call(&b, "hosts_list", json!({})).unwrap()["hosts"][0]["id"],
        host.as_str()
    );

    let refused = call(&b, "host_startup", json!({"host": host})).unwrap_err();
    assert_eq!(refused["code"], "needs_review", "{refused}");
    // Every login checks too, before any connection is made.
    let login = call(
        &b,
        "sftp_open",
        json!({"host": host, "onPrompt": "__CHANNEL__:1", "onClosed": "__CHANNEL__:2"}),
    )
    .unwrap_err();
    assert_eq!(login["code"], "needs_review", "{login}");
    check_environment_refused_until_reviewed(&b, &host);
    project_refused_until_reviewed(&b, &host);
    held_until_reviewed(&b, &host);
    let page = call(&b, "sync_reviews", json!({})).unwrap();
    assert_eq!(page["noted"], 1);
    let review = &page["reviews"][0];
    assert_eq!(review["host"], host.as_str());
    assert_eq!(review["new"], true);
    assert_eq!(review["startup"], "echo hello\r");
    let stale = call(
        &b,
        "sync_review_accept",
        json!({"seen": [{"host": host, "fingerprint": "00".repeat(32)}]}),
    );
    assert_eq!(stale.unwrap(), json!([host]), "not what was shown");
    let stale = call(
        &b,
        "sync_review_accept",
        json!({"seen": [{"host": host, "fingerprint": review["fingerprint"]}]}),
    );
    assert_eq!(stale.unwrap(), json!([]));
    // The user's own edit after accepting is no change to review.
    call(
        &b,
        "host_save",
        json!({"host": {"id": host, "label": "db", "address": "db.internal", "settings": {"port": 2222}}}),
    )
    .unwrap();
    let startup = call(&b, "host_startup", json!({"host": host})).unwrap();
    assert_eq!(startup["text"], "echo hello\r");
    // The note is still present and its fingerprint is approved. Other
    // hosts and unassigned snippets do not change this save's eligibility.
    let accepted = crate::inspector::AutoSaveGate::new(
        b.handle().clone(),
        tauminus_domain::HostRef::Saved(tauminus_domain::HostId::parse(&host).unwrap()),
    );
    tauri::async_runtime::block_on(tauminus_app::SaveGate::check(&accepted)).unwrap();
    let publish = tauminus_app::SaveGate::admission(&accepted);
    call(
        &b,
        "snippet_save",
        json!({"snippet": {"name": "unassigned", "body": "echo elsewhere"}}),
    )
    .unwrap();
    let other = call(
        &b,
        "host_save",
        json!({"host": {"label": "other", "address": "elsewhere.test"}}),
    )
    .unwrap();
    let other = other["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["label"] == "other")
        .unwrap()["id"]
        .clone();
    assert_eq!(publish(), Ok(()));
    call(&b, "host_delete", json!({"id": other})).unwrap();
    // Accepted, the note stays until a sync leaves the host as it was.
    assert_eq!(
        call(&b, "sync_reviews", json!({})).unwrap(),
        json!({"reviews": [], "noted": 1})
    );
    sync_now(&b);
    assert_eq!(
        call(&b, "sync_reviews", json!({})).unwrap(),
        json!({"reviews": [], "noted": 0})
    );

    // Both eligibility checks have passed. A snippet-only sync now lands
    // while the save is waiting for the final file hash.
    let id = tauminus_domain::HostId::parse(&host).unwrap();
    let pending = crate::inspector::AutoSaveGate::new(
        b.handle().clone(),
        tauminus_domain::HostRef::Saved(id.clone()),
    );
    let check = || tauri::async_runtime::block_on(tauminus_app::SaveGate::check(&pending));
    check().unwrap();
    check().unwrap();
    let publish = tauminus_app::SaveGate::admission(&pending);
    let snippet = call(&a, "snippets_list", json!({})).unwrap()[0]["id"].clone();
    call(
        &a,
        "snippet_save",
        json!({"snippet": {"id": snippet, "name": "hello", "body": "echo updated"}}),
    )
    .unwrap();
    sync_now(&a);
    sync_now(&b);
    let page = call(&b, "sync_reviews", json!({})).unwrap();
    assert_eq!(
        page["reviews"][0]["startup"], "",
        "the old selection never approves the edited body"
    );
    assert!(
        publish().is_err(),
        "a pending save must honour the new review"
    );

    // Leaving stops sync here and keeps the hosts.
    let off = call(&b, "sync_leave", json!({})).unwrap();
    assert_eq!(off["setup"]["kind"], "off");
    assert_eq!(
        call(&b, "sync_now", json!({})).unwrap_err()["code"],
        "not_found"
    );
    assert_eq!(
        call(&b, "hosts_list", json!({})).unwrap()["hosts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

fn check_shared_identity_delivery(
    device: &App<tauri::test::MockRuntime>,
    target: &std::path::Path,
    id: &str,
    expected_password: &str,
) {
    use tauminus_sync::target::{Folder, KEY, MAX_OBJECT, Target as _};

    let vault = device.state::<Arc<tauminus_app::vault::Vault>>();
    let credentials = tauri::async_runtime::block_on(vault.credentials(id)).unwrap();
    assert!(
        credentials
            .password
            .as_ref()
            .is_some_and(|p| p.as_str() == expected_password)
    );
    assert!(credentials.private_key.is_some());

    let folder = Folder::new(target.to_owned());
    let objects = folder.list().unwrap();
    assert!(objects.iter().any(|name| name == KEY));
    assert!(objects.iter().any(|name| name != KEY));
    let canaries = device.state::<SecretFlowCanaries>();
    for name in objects {
        let bytes = folder.get(&name, MAX_OBJECT).unwrap();
        assert_ne!(bytes, Vec::<u8>::new());
        canaries.check(&name, &bytes);
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "two synced devices followed through one review"
)]
fn a_shared_identity_syncs_and_its_change_waits_for_review() {
    const FIRST_PASSWORD: &str = "fixture-228-shared-login-initial";
    const NEXT_PASSWORD: &str = "fixture-228-shared-login-replacement";
    let canaries = SecretFlowCanaries(vec![
        SYNC_MASTER_A,
        SYNC_MASTER_B,
        PASSPHRASE,
        FIRST_PASSWORD,
        NEXT_PASSWORD,
        "BEGIN OPENSSH PRIVATE KEY",
    ]);
    if canaries.checked_child(a_shared_identity_syncs_and_its_change_waits_for_review) {
        return;
    }
    let (a, _dir_a) = app("ids-a");
    let (b, _dir_b) = app("ids-b");
    let shared = std::env::temp_dir().join(format!("tauminus-ipc-ids-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&shared);
    std::fs::create_dir_all(&shared).unwrap();
    let _shared = Scratch(shared.clone(), None);
    let target = json!({"kind": "folder", "address": shared.to_string_lossy()});
    for (device, password) in [(&a, SYNC_MASTER_A), (&b, SYNC_MASTER_B)] {
        assert!(device.manage(canaries.clone()));
        call(device, "vault_create", json!({"password": password})).unwrap();
        // The assertions below read both devices between explicit syncs.
        let status = call(device, "sync_status", json!({})).unwrap();
        let mut preferences = status["preferences"].clone();
        preferences["automatic"] = false.into();
        call(
            device,
            "sync_preferences",
            json!({"preferences": preferences}),
        )
        .unwrap();
    }
    call(
        &a,
        "sync_create",
        json!({"target": target, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    let identity = call(
        &a,
        "identity_save",
        json!({"identity": {"name": "deploy", "user": "ops", "password": FIRST_PASSWORD, "generate": "ed25519", "sync": true}}),
    )
    .unwrap();
    let id = identity.as_str().unwrap().to_owned();
    call(
        &a,
        "host_save",
        json!({"host": {"label": "db", "address": "db.internal", "settings": {"identity": id}}}),
    )
    .unwrap();
    sync_now(&a);
    call(
        &b,
        "sync_join",
        json!({"target": target, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    sync_now(&b);
    let on_b = call(&b, "identities_list", json!({})).unwrap();
    assert_eq!(on_b[0]["id"], id.as_str());
    check_shared_identity_delivery(&b, &shared, &id, FIRST_PASSWORD);
    assert_eq!(on_b[0]["sync"], true);
    assert_eq!(on_b[0]["hasPassword"], true);
    assert!(
        on_b[0]["publicKey"]
            .as_str()
            .unwrap()
            .starts_with("ssh-ed25519 ")
    );
    let page = call(&b, "sync_reviews", json!({})).unwrap();
    let reviews = page["reviews"].as_array().unwrap();
    // The identity first, then the host using it, each showing it.
    assert_eq!(reviews.len(), 2, "{page}");
    assert_eq!(reviews[0]["host"], format!("identity:{id}"));
    for review in reviews {
        let lines = review["lines"].as_array().unwrap();
        assert!(
            lines
                .iter()
                .any(|l| l["field"] == "identity login" && l["value"] == "a password and a key")
        );
    }
    let install = |app| {
        call(
            app,
            "identity_install",
            json!({"identity": id, "host": "nowhere", "onPrompt": "__CHANNEL__:1"}),
        )
        .unwrap_err()["code"]
            .clone()
    };
    assert_eq!(install(&b), "needs_review", "its key waits too");
    // A host with no identity currently passes. Select a pending identity
    // through Connections settings while its save is awaiting publication.
    let other = call(
        &b,
        "host_save",
        json!({"host":{"label":"other","address":"other.test"}}),
    )
    .unwrap();
    let other = other["hosts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["label"] == "other")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let pending = crate::inspector::AutoSaveGate::new(
        b.handle().clone(),
        tauminus_domain::HostRef::Saved(tauminus_domain::HostId::parse(other).unwrap()),
    );
    let check = || tauri::async_runtime::block_on(tauminus_app::SaveGate::check(&pending));
    check().unwrap();
    check().unwrap();
    let publish = tauminus_app::SaveGate::admission(&pending);
    call(
        &b,
        "settings_set",
        json!({"id":"connections.identity","value":{"text":id}}),
    )
    .unwrap();
    assert!(publish().is_err());
    assert!(check().is_err());
    let seen: Vec<_> = reviews
        .iter()
        .map(|r| json!({"host": r["host"], "fingerprint": r["fingerprint"]}))
        .collect();
    call(&b, "sync_review_accept", json!({"seen": seen})).unwrap();
    let host = reviews[1]["host"].as_str().unwrap().to_owned();
    assert!(call(&b, "host_startup", json!({"host": host})).is_ok());
    assert_ne!(install(&b), "needs_review", "accepted");

    // A changes the password: B's host waits again.
    call(
        &a,
        "identity_save",
        json!({"identity": {"id": id, "name": "deploy", "user": "ops", "password": NEXT_PASSWORD}}),
    )
    .unwrap();
    sync_now(&a);
    sync_now(&b);
    let held = call(
        &b,
        "sftp_open",
        json!({"host": host, "onPrompt": "__CHANNEL__:1", "onClosed": "__CHANNEL__:2"}),
    );
    assert_eq!(held.unwrap_err()["code"], "needs_review");
    check_shared_identity_delivery(&b, &shared, &id, NEXT_PASSWORD);
    assert_eq!(install(&b), "needs_review");
    // Locked, nothing is shown or accepted without the identity's print.
    call(&b, "vault_lock", json!({})).unwrap();
    assert_eq!(
        call(&b, "sync_reviews", json!({})).unwrap_err()["code"],
        "vault_locked"
    );
}

#[test]
fn a_password_manager_reference_needs_the_user_s_own_yes() {
    let (app, _dir) = app("refs");
    create_checked_vault(&app, "vault password 1");
    let reference =
        json!({"password": {"manager": "onePassword", "reference": "op://Ops/db/password"}});
    let save = |identity: Value| call(&app, "identity_save", json!({ "identity": identity }));

    // Refused in the dialog: nothing is saved.
    let refused = save(json!({"name": "db", "references": reference})).unwrap_err();
    assert_eq!(refused["code"], "cancelled", "{refused}");
    assert_eq!(call(&app, "identities_list", json!({})).unwrap(), json!([]));
    let asked = consent(&app).asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert!(
        asked[0].contains("password: 1Password op://Ops/db/password"),
        "{}",
        asked[0]
    );

    // Allowed: saved, and shown by name only.
    consent(&app)
        .allow
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let id = save(json!({"name": "db", "references": reference})).unwrap();
    let listed = call(&app, "identities_list", json!({})).unwrap();
    assert_eq!(listed[0]["hasPassword"], true);
    assert_eq!(
        listed[0]["references"]["passwordRef"]["reference"],
        "op://Ops/db/password"
    );

    // The same reference kept is not asked about again.
    save(json!({"id": id, "name": "db prod", "references": reference})).unwrap();
    assert_eq!(consent(&app).asked.lock().unwrap().len(), 2);

    // A reference that breaks its grammar is refused before any dialog,
    // and one is never shared through sync.
    let odd = save(json!({"name": "x", "references": {"password": {"manager": "onePassword", "reference": "--out-file=/tmp/x"}}}))
        .unwrap_err();
    assert_eq!(odd["code"], "invalid_argument", "{odd}");
    assert_eq!(consent(&app).asked.lock().unwrap().len(), 2);
    let shared = save(json!({"id": id, "name": "db", "sync": true})).unwrap_err();
    assert_eq!(shared["code"], "invalid_argument", "{shared}");
    // A name that would draw a line of its own in the dialog, or turn the
    // text around, never reaches it.
    for name in ["db\u{2028}\u{2022} password: op://x/y/z", "db\u{202e}gol"] {
        let spoof = save(json!({"name": name, "references": reference})).unwrap_err();
        assert_eq!(spoof["code"], "invalid_argument", "{spoof}");
    }
    // Nor does an identity shared already, its sharing kept.
    let shared_id = save(json!({"name": "s", "password": "pw", "sync": true})).unwrap();
    let kept = save(json!({"id": shared_id, "name": "s", "password": "", "references": reference}))
        .unwrap_err();
    assert_eq!(kept["code"], "invalid_argument", "{kept}");
    assert_eq!(consent(&app).asked.lock().unwrap().len(), 2);
    // What the save would refuse never reaches the dialog either.
    for edit in [
        json!({"name": "x", "password": "hunter2", "references": reference}),
        json!({"name": "x", "sync": true, "references": reference}),
        json!({"name": "x", "generate": "ed25519", "references": {"privateKey": {"manager": "onePassword", "reference": "op://Ops/k/private key"}}}),
    ] {
        let refused = save(edit).unwrap_err();
        assert_eq!(refused["code"], "invalid_argument", "{refused}");
    }
    assert_eq!(consent(&app).asked.lock().unwrap().len(), 2);
}

fn setting<'a>(list: &'a Value, id: &str) -> &'a Value {
    list.as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == id)
        .unwrap()
}

#[test]
fn shared_settings_syncs_through_the_vault_and_holds_clipboard_access_for_review() {
    if sync_pair_canaries().checked_child(
        shared_settings_syncs_through_the_vault_and_holds_clipboard_access_for_review,
    ) {
        return;
    }
    let (a, _a_dir, b, _b_dir) = synced_project_pair("settings-merge");
    let preferences = json!({"hosts":true, "snippets":true, "projects":true, "settings":true, "credentials":false, "automatic":false});
    for device in [&a, &b] {
        let status = call(
            device,
            "sync_preferences",
            json!({"preferences": preferences}),
        )
        .unwrap();
        assert_eq!(status["preferences"], preferences);
    }
    for (id, value) in [("appearance.theme", "dark"), ("terminal.clipboard", "both")] {
        call(
            &a,
            "settings_set",
            json!({"id": id, "value": {"text": value}}),
        )
        .unwrap();
    }
    call(
        &a,
        "layout_save_sidebar",
        json!({"sidebar":{"form":"rail","width":333}}),
    )
    .unwrap();
    sync_now(&a);
    let status = sync_now(&b);
    assert!(status["lastSuccess"].is_number());
    let list = call(&b, "settings_list", json!({})).unwrap();
    assert_eq!(
        setting(&list, "appearance.theme")["value"],
        json!({"text":"dark"})
    );
    assert_eq!(
        setting(&list, "terminal.clipboard")["value"],
        json!({"text":"deny"})
    );
    assert!(call(&b, "layout_sidebar", json!({})).unwrap().is_null());
    let conflict = status["conflicts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["field"] == "terminal.clipboard")
        .unwrap();
    let answer = json!({"id": conflict["id"], "useRemote": true});
    let after = call(&b, "sync_resolve", answer.clone()).unwrap();
    assert_eq!(after["conflicts"].as_array().unwrap(), &Vec::<Value>::new());
    assert!(call(&b, "sync_resolve", answer).is_err());
    let list = call(&b, "settings_list", json!({})).unwrap();
    assert_eq!(
        setting(&list, "terminal.clipboard")["value"],
        json!({"text":"both"})
    );
    call(&b, "vault_lock", json!({})).unwrap();
    let unlock_b = |password: &str| call(&b, "vault_unlock", json!({"password": password}));
    assert_eq!(
        unlock_b(SYNC_MASTER_A).unwrap_err()["code"],
        "wrong_password"
    );
    unlock_b(SYNC_MASTER_B).unwrap();
    let settings = call(&b, "settings_list", json!({})).unwrap();
    assert_eq!(
        setting(&settings, "appearance.theme")["value"],
        json!({"text":"dark"})
    );
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one walk through every settings command"
)]
fn settings_commands_run_against_the_managed_state() {
    let Some((app, _dir)) =
        app_with_saved_credentials("settings", settings_commands_run_against_the_managed_state)
    else {
        return;
    };
    let list = call(&app, "settings_list", json!({"host": null})).unwrap();
    assert_eq!(setting(&list, "appearance.theme")["source"], "default");

    let list = call(
        &app,
        "settings_set",
        json!({"id": "appearance.theme", "value": {"text": "dark"}}),
    )
    .unwrap();
    assert_eq!(
        setting(&list, "appearance.theme")["value"],
        json!({"text": "dark"})
    );
    assert_eq!(setting(&list, "appearance.theme")["source"], "app");

    // A conditional write lands on the value it read and refuses after a
    // change it did not read.
    let list = call(
        &app,
        "settings_set_if",
        json!({"id": "appearance.theme", "expected": {"text": "dark"}, "value": {"text": "light"}}),
    )
    .unwrap();
    assert_eq!(
        setting(&list, "appearance.theme")["value"],
        json!({"text": "light"})
    );
    let stale = call(
        &app,
        "settings_set_if",
        json!({"id": "appearance.theme", "expected": {"text": "dark"}, "value": null}),
    )
    .unwrap_err();
    assert_eq!(stale["code"], "stale");
    let list = call(&app, "settings_list", json!({"host": null})).unwrap();
    assert_eq!(
        setting(&list, "appearance.theme")["value"],
        json!({"text": "light"})
    );
    let list = call(
        &app,
        "settings_set_if",
        json!({"id": "appearance.theme", "expected": {"text": "light"}, "value": null}),
    )
    .unwrap();
    assert_eq!(setting(&list, "appearance.theme")["source"], "default");
    call(
        &app,
        "settings_set",
        json!({"id": "appearance.theme", "value": {"text": "dark"}}),
    )
    .unwrap();

    // An override needs a saved host.
    let gone = call(
        &app,
        "settings_override",
        json!({"host": "nobody", "id": "appearance.theme", "value": {"text": "light"}}),
    )
    .unwrap_err();
    assert_eq!(gone["code"], "not_found");
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"label": "db", "address": "db.internal"}}),
    )
    .unwrap();
    let host = saved["hosts"][0]["id"].as_str().unwrap().to_owned();
    // No built-in setting is overridable per host yet, so Host scope refuses.
    let refused = call(
        &app,
        "settings_override",
        json!({"host": host, "id": "appearance.theme", "value": {"text": "light"}}),
    )
    .unwrap_err();
    assert_eq!(refused["code"], "invalid_argument");

    // The default runtime is stored on the host, and this one is not
    // connected: the change is refused and nothing is saved on this device.
    let offline = call(
        &app,
        "settings_override",
        json!({"host": host, "id": "agents.defaultRuntime", "value": {"text": "tmux"}}),
    )
    .unwrap_err();
    assert_eq!(offline["code"], "host_offline");
    let cleared = call(
        &app,
        "settings_clear_override",
        json!({"host": host, "id": "agents.defaultRuntime"}),
    )
    .unwrap_err();
    assert_eq!(cleared["code"], "host_offline");
    let list = call(&app, "settings_list", json!({"host": host})).unwrap();
    let runtime = setting(&list, "agents.defaultRuntime");
    assert_eq!(runtime["source"], "default");
    assert_eq!(runtime["storedOnHost"], true);
    assert!(
        setting(&list, "agents.claudeArgs")
            .get("storedOnHost")
            .is_none()
    );

    let report = call(
        &app,
        "settings_import_legacy",
        json!({"entries": [{"key": "tauminus.sidebar", "value": "0"}]}),
    )
    .unwrap();
    assert_eq!(report["delete"], json!(["tauminus.sidebar"]));

    let list = call(
        &app,
        "settings_reset_group",
        json!({"host": null, "group": "appearance"}),
    )
    .unwrap();
    assert_eq!(setting(&list, "appearance.theme")["source"], "default");
    assert_eq!(
        setting(&list, "layout.sidebarOpen")["value"],
        json!({"bool": false})
    );
}

/// Recent projects reach `state.db` through the managed state, newest
/// first; an id the store would not take is refused before it is written.
#[test]
fn recent_projects_round_trip_through_state_db() {
    let Some((app, _dir)) =
        app_with_saved_credentials("recents", recent_projects_round_trip_through_state_db)
    else {
        return;
    };
    assert_eq!(call(&app, "recent_projects", json!({})).unwrap(), json!([]));
    for project in ["api", "web", "api", "home"] {
        call(&app, "recent_project_note", json!({"project": project})).unwrap();
    }
    assert_eq!(
        call(&app, "recent_projects", json!({})).unwrap(),
        json!(["api", "web"])
    );
    let refused = call(&app, "recent_project_note", json!({"project": "../etc"})).unwrap_err();
    assert_eq!(refused["code"], "invalid_argument");
    for project in ["api", "api", "home"] {
        call(&app, "recent_project_forget", json!({"project": project})).unwrap();
    }
    assert_eq!(
        call(&app, "recent_projects", json!({})).unwrap(),
        json!(["web"])
    );
    let refused = call(
        &app,
        "recent_project_forget",
        json!({"project": "x".repeat(65)}),
    )
    .unwrap_err();
    assert_eq!(refused["code"], "invalid_argument");
    assert_eq!(
        call(&app, "recent_projects", json!({})).unwrap(),
        json!(["web"])
    );
}

/// First launch in an empty config directory, through the real composition
/// root and the real adapters. Nothing is faked: `state.db` is a SQLite file,
/// the other two are the JSON stores' files. ADR 0042 keeps the ADR 0005
/// pattern for `settings.json` and `projects.json`: a missing file reads as an
/// empty document and the file is written with the first change. So only
/// `state.db` exists after launch; each JSON file exists after its first write.
#[test]
fn state_db_exists_after_launch_and_each_json_file_after_its_first_write() {
    let (app, dir) = app("first-launch");
    let config = dir.0.join("config");
    assert!(config.join("state.db").is_file(), "state.db after open");

    // Nothing written yet: the stores read a missing file as empty.
    assert!(!config.join("settings.json").exists());
    assert!(!config.join("projects.json").exists());

    // The user's first change writes settings.json.
    call(
        &app,
        "settings_set",
        json!({"id": "appearance.theme", "value": {"text": "light"}}),
    )
    .unwrap();
    let settings: Value =
        serde_json::from_slice(&std::fs::read(config.join("settings.json")).unwrap()).unwrap();
    assert!(settings.is_object(), "settings.json parses: {settings}");
    assert!(
        settings.to_string().contains("light"),
        "settings.json holds the change: {settings}"
    );

    // The first project writes projects.json.
    let work = dir.0.join("home/work");
    std::fs::create_dir_all(&work).unwrap();
    call(
        &app,
        "project_add",
        json!({"input": {"host": null, "path": work.to_str().unwrap(), "name": "Work"}}),
    )
    .unwrap();
    let projects: Value =
        serde_json::from_slice(&std::fs::read(config.join("projects.json")).unwrap()).unwrap();
    assert!(
        projects.to_string().contains("Work"),
        "projects.json holds the project: {projects}"
    );

    // state.db is a SQLite database, not an empty placeholder.
    let head = std::fs::read(config.join("state.db")).unwrap();
    assert!(head.starts_with(b"SQLite format 3\0"), "state.db header");
}

/// What `install` made of the projects in `dir`, with `home`.
fn projects_with(
    dir: &std::path::Path,
    home: Option<std::path::PathBuf>,
) -> App<tauri::test::MockRuntime> {
    let app = mock_builder()
        .invoke_handler(invoke_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    install(
        &app,
        Paths {
            config_dir: dir.join("config"),
            local_data_dir: dir.join("local"),
            cache_dir: dir.join("cache"),
            home,
            downloads: None,
        },
    );
    app
}

fn shell_for(
    app: &App<tauri::test::MockRuntime>,
    project: &str,
) -> Result<tauminus_domain::LocalShell, crate::ipc::CommandError> {
    let state = tauri::Manager::state::<crate::projects::ProjectsState>(app);
    let project = tauminus_domain::ProjectId::parse(project).unwrap();
    tauri::async_runtime::block_on(crate::commands::local_shell(&state, &project))
}

#[test]
fn ssh_project_folder_is_resolved_from_the_selected_saved_host() {
    use tauminus_domain::{AuthOptions, Endpoint, HostId, HostName, Route, SshTarget, UserName};

    let dir = Scratch(
        std::env::temp_dir().join(format!("tauminus-300-ssh-project-{}", std::process::id())),
        None,
    );
    let config = dir.0.join("config");
    std::fs::create_dir_all(&config).unwrap();
    let path = r"/srv/team's \ work";
    std::fs::write(
        config.join("projects.json"),
        json!({"version": 1, "projects": [
            {"id": "api", "host": "web", "path": path, "name": "API", "origin": {"kind": "manual"}, "order": 0},
            {"id": "reports", "host": "windows", "path": "C:\\work\\reports", "name": "Reports", "origin": {"kind": "manual"}, "order": 0}
        ]})
        .to_string(),
    )
    .unwrap();
    let app = projects_with(&dir.0, None);
    let projects = tauri::Manager::state::<crate::projects::ProjectsState>(&app);
    let login = |host: &str| {
        tauminus_app::Login::new(
            HostId::parse(host).unwrap(),
            SshTarget::new(
                Endpoint::new(
                    UserName::parse("ops").unwrap(),
                    HostName::parse("host.test").unwrap(),
                    22,
                )
                .unwrap(),
                vec![],
                Route::Direct,
                AuthOptions::default(),
            )
            .unwrap(),
            None,
            Arc::default(),
        )
    };
    let web = login("web");
    let in_project = |saved, id| crate::ssh::login_in_project(&projects, saved, id);
    assert_eq!(
        in_project(&web, "api")
            .unwrap()
            .target
            .session
            .folder
            .unwrap()
            .as_str(),
        path
    );
    assert!(web.target.session.folder.is_none());
    let mut saved = in_project(&web, "api").unwrap();
    crate::ssh::restore_folder(&mut saved, None).unwrap();
    saved.target.session.command = Some("start-agent".into());
    assert_eq!(
        crate::ssh::restore_folder(&mut saved, None)
            .unwrap_err()
            .code,
        crate::ipc::ErrorCode::FolderUnavailable
    );
    let windows = login("windows");
    let mut windows_project = in_project(&windows, "reports").unwrap();
    crate::ssh::restore_folder(&mut windows_project, None).unwrap();
    assert_eq!(
        windows_project
            .target
            .session
            .folder
            .as_ref()
            .unwrap()
            .family(),
        tauminus_domain::OsFamily::Windows
    );
    crate::ssh::restore_folder(&mut windows_project, Some(r"C:\Repaired folder")).unwrap();
    assert_eq!(
        windows_project
            .target
            .session
            .folder
            .as_ref()
            .unwrap()
            .as_str(),
        r"C:\Repaired folder"
    );
    assert!(matches!(
        in_project(&windows, "api").unwrap_err().code,
        crate::ipc::ErrorCode::InvalidArgument
    ));
    assert!(matches!(
        in_project(&web, "missing").unwrap_err().code,
        crate::ipc::ErrorCode::NotFound
    ));
}

#[test]
fn home_opens_a_shell_when_the_projects_cannot_be_read() {
    let dir = std::env::temp_dir().join(format!("tauminus-ipc-noprojects-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::write(dir.join("config/projects.json"), "{ not json").unwrap();
    let _cleanup = Scratch(dir.clone(), None);
    let app = projects_with(&dir, Some(dir.join("home")));
    assert!(matches!(
        &*tauri::Manager::state::<crate::projects::ProjectsState>(&app),
        crate::projects::ProjectsState::Unavailable(_)
    ));
    assert_eq!(
        shell_for(&app, "home").unwrap(),
        tauminus_domain::LocalShell::default()
    );
    // Any other project needs the store.
    let error = shell_for(&app, "api").unwrap_err();
    assert_eq!(error.code, crate::ipc::ErrorCode::StoreFailed);
    assert_eq!(
        std::fs::read_to_string(dir.join("config/projects.json")).unwrap(),
        "{ not json"
    );
}

#[test]
fn home_opens_a_shell_when_no_home_folder_is_known() {
    let dir = std::env::temp_dir().join(format!("tauminus-ipc-nohome-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let _cleanup = Scratch(dir.clone(), None);
    let app = projects_with(&dir, None);
    assert!(matches!(
        &*tauri::Manager::state::<crate::projects::ProjectsState>(&app),
        crate::projects::ProjectsState::Ready(_)
    ));
    assert_eq!(
        shell_for(&app, "home").unwrap(),
        tauminus_domain::LocalShell::default()
    );
    let error = shell_for(&app, "api").unwrap_err();
    assert_eq!(error.code, crate::ipc::ErrorCode::NotFound);
}

#[test]
fn home_opens_its_shell_in_the_home_folder() {
    let (app, dir) = app("homeshell");
    let shell = shell_for(&app, "home").unwrap();
    assert_eq!(shell.cwd, Some(dir.0.join("home")));
}

#[test]
fn a_local_project_opens_its_shell_in_its_folder() {
    let (app, dir) = app("projectshell");
    let work = dir.0.join("home/work");
    std::fs::create_dir_all(&work).unwrap();
    let added = call(
        &app,
        "project_add",
        json!({"input": {"host": null, "path": work.to_str().unwrap(), "name": "Work"}}),
    )
    .unwrap();
    let id = added["added"]["id"].as_str().unwrap();
    assert_ne!(id, "home");
    let shell = shell_for(&app, id).unwrap();
    assert_eq!(shell.cwd, Some(work));
}

/// A local project in a Git repository with `remote` as its origin.
fn project_with_remote(app: &App<tauri::test::MockRuntime>, dir: &Scratch, remote: &str) -> String {
    project_in_repo(app, dir, "repo", &[&["remote", "add", "origin", remote]])
}

/// A local project in a new Git repository `home/<name>`, after the `git`
/// commands in `setup` ran there.
fn project_in_repo(
    app: &App<tauri::test::MockRuntime>,
    dir: &Scratch,
    name: &str,
    setup: &[&[&str]],
) -> String {
    let work = dir.0.join("home").join(name);
    let added = add_project_in_repo(app, &work, name, setup);
    added["added"]["id"].as_str().unwrap().to_owned()
}

fn add_project_in_repo(
    app: &App<tauri::test::MockRuntime>,
    work: &std::path::Path,
    name: &str,
    setup: &[&[&str]],
) -> Value {
    std::fs::create_dir_all(work).unwrap();
    for args in std::iter::once(&["init", "-q"][..]).chain(setup.iter().copied()) {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(work)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    call(
        app,
        "project_add",
        json!({"input": {"host": null, "path": work.to_str().unwrap(), "name": name}}),
    )
    .unwrap()
}

#[test]
fn the_forge_is_read_from_the_first_origin_url_as_fetch_uses_it() {
    let (app, dir) = app("forge-first-url");
    let gitlab = "https://gitlab.com/acme/api.git";
    let github = "https://github.com/octo/api.git";
    // Fetch uses the first `remote.origin.url`; `config --get` gives the last.
    for (name, first, second, expected) in [
        (
            "gitlab-first",
            gitlab,
            github,
            json!({"forge": "gitlab", "owner": null, "reachable": true}),
        ),
        (
            "github-first",
            github,
            gitlab,
            json!({"forge": "github", "owner": "octo", "reachable": true}),
        ),
    ] {
        let id = project_in_repo(
            &app,
            &dir,
            name,
            &[
                &["remote", "add", "origin", first],
                &["config", "--add", "remote.origin.url", second],
                // Push goes elsewhere; the forge follows fetch.
                &[
                    "config",
                    "remote.origin.pushurl",
                    "https://github.com/pusher/api.git",
                ],
            ],
        );
        let forge = call(&app, "project_forge", json!({"id": id})).unwrap();
        assert_eq!(forge, expected, "{name}");
    }
    // A rewritten URL is the one fetch contacts.
    let id = project_in_repo(
        &app,
        &dir,
        "rewritten",
        &[
            &[
                "remote",
                "add",
                "origin",
                "https://git.example.com/mirror/api.git",
            ],
            &[
                "config",
                "url.https://github.com/octo/.insteadOf",
                "https://git.example.com/mirror/",
            ],
        ],
    );
    let forge = call(&app, "project_forge", json!({"id": id})).unwrap();
    assert_eq!(
        forge,
        json!({"forge": "github", "owner": "octo", "reachable": true})
    );
}

#[test]
fn a_project_names_its_forge_and_the_remote_stays_in_the_backend() {
    let (app, dir) = app("forge");
    let id = project_with_remote(&app, &dir, "https://token@gitlab.com/acme/api.git");
    let forge = call(&app, "project_forge", json!({"id": id})).unwrap();
    assert_eq!(
        forge,
        json!({"forge": "gitlab", "owner": null, "reachable": true})
    );
    let home = call(&app, "project_forge", json!({"id": "home"})).unwrap();
    assert_eq!(
        home,
        json!({"forge": null, "owner": null, "reachable": true})
    );
}

#[test]
fn a_github_project_names_its_owner_and_nothing_of_the_remote() {
    let (app, dir) = app("forge-github");
    let id = project_with_remote(
        &app,
        &dir,
        "https://x:secret@github.com/KKloudTarus/tauminus.git",
    );
    let forge = call(&app, "project_forge", json!({"id": id})).unwrap();
    assert_eq!(
        forge,
        json!({"forge": "github", "owner": "kkloudtarus", "reachable": true})
    );
}

#[test]
fn an_avatar_is_asked_for_a_github_login_only() {
    let (app, _dir) = app("avatar-owner");
    for bad in ["", "-x", "a/b", "../etc", "x".repeat(40).as_str()] {
        let error = call(&app, "forge_avatar", json!({"owner": bad})).unwrap_err();
        assert_eq!(error["code"], "invalid_argument", "{bad}");
    }
}

#[test]
fn an_owner_no_project_named_is_refused_without_a_fetch() {
    let (app, dir) = app("avatar-unnamed");
    // The setting is on; the webview names an owner of its own choosing.
    let avatar = call(&app, "forge_avatar", json!({"owner": "someone-else"})).unwrap();
    assert_eq!(avatar, json!(null));
    assert!(!dir.0.join("cache/avatars").exists());
}

#[test]
fn unreadable_settings_turn_avatars_off() {
    let dir = std::env::temp_dir().join(format!(
        "tauminus-ipc-avatars-unreadable-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("config")).unwrap();
    std::fs::create_dir_all(dir.join("home/.ssh")).unwrap();
    std::fs::write(dir.join("home/.ssh/config"), "# empty\n").unwrap();
    std::fs::write(dir.join("config/settings.json"), "{ not json").unwrap();
    let scratch = Scratch(dir.clone(), None);
    let app = mock_builder()
        .invoke_handler(invoke_handler())
        .build(mock_context(noop_assets()))
        .unwrap();
    install(
        &app,
        Paths {
            config_dir: dir.join("config"),
            local_data_dir: dir.join("local"),
            cache_dir: dir.join("cache"),
            home: Some(dir.join("home")),
            downloads: None,
        },
    );
    assert!(call(&app, "settings_list", json!({})).is_err());
    let id = project_with_remote(&app, &scratch, "git@github.com:KKloudTarus/tauminus.git");
    let forge = call(&app, "project_forge", json!({"id": id})).unwrap();
    assert_eq!(forge["owner"], "kkloudtarus");
    let avatar = call(&app, "forge_avatar", json!({"owner": "kkloudtarus"})).unwrap();
    assert_eq!(avatar, json!(null));
    assert!(!dir.join("cache/avatars").exists());
}

#[test]
fn with_the_setting_off_no_avatar_is_fetched() {
    let (app, dir) = app("avatars-off");
    // The owner is one a project's remote named, so only the setting stops it.
    let id = project_with_remote(&app, &dir, "git@github.com:KKloudTarus/tauminus.git");
    call(&app, "project_forge", json!({"id": id})).unwrap();
    call(
        &app,
        "settings_set",
        json!({"id": "appearance.avatars", "value": {"bool": false}}),
    )
    .unwrap();
    let avatar = call(&app, "forge_avatar", json!({"owner": "kkloudtarus"})).unwrap();
    assert_eq!(avatar, json!(null));
    // No fetch ran: a fetch, failed or not, writes its cache entry.
    assert!(!dir.0.join("cache/avatars").exists());
}

#[test]
fn project_move_keeps_the_order_after_reopening_the_file() {
    use tauminus_app::ports::ProjectStore;

    let (app, dir) = app("project-order");
    let first = dir.0.join("home/alpha");
    let second = dir.0.join("home/beta");
    std::fs::create_dir_all(&first).unwrap();
    std::fs::create_dir_all(&second).unwrap();
    let alpha = call(
        &app,
        "project_add",
        json!({"input": {"host": null, "path": first.to_str().unwrap(), "name": "Alpha"}}),
    )
    .unwrap();
    let beta = call(
        &app,
        "project_add",
        json!({"input": {"host": null, "path": second.to_str().unwrap(), "name": "Beta"}}),
    )
    .unwrap();
    let alpha_id = alpha["added"]["id"].as_str().unwrap();
    let beta_id = beta["added"]["id"].as_str().unwrap();

    let moved = call(&app, "project_move", json!({"id": beta_id, "position": 0})).unwrap();
    let names: Vec<_> = moved
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Home", "Beta", "Alpha"]);

    // Home cannot be moved.
    assert_eq!(
        call(&app, "project_move", json!({"id": "home", "position": 0})).unwrap_err()["code"],
        "not_allowed"
    );

    let store = tauminus_store::JsonProjectStore::new(dir.0.join("config/projects.json"));
    let reopened = tauri::async_runtime::block_on(store.load()).unwrap();
    let reopened_ids: Vec<_> = reopened.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(reopened_ids, [beta_id, alpha_id]);
}

#[test]
fn project_move_syncs_the_saved_host_order_to_the_second_devices_disk() {
    use tauminus_app::ports::{HostStore, ProjectStore};
    use tauminus_domain::{Host, HostId, HostName, Inventory, Label};
    use tauminus_store::{JsonHostStore, JsonProjectStore};

    let (a, dir_a) = app_with_config("project-sync-a", |config| {
        std::fs::create_dir_all(config).unwrap();
        let mut hosts = Inventory::default();
        hosts
            .put_host(Host::new(
                HostId::parse("saved").unwrap(),
                Label::parse("Saved host").unwrap(),
                HostName::parse("db.internal").unwrap(),
            ))
            .unwrap();
        let store = JsonHostStore::new(config.join("hosts.json"));
        tauri::async_runtime::block_on(async {
            let (_, version) = store.load().await.unwrap();
            store.save(&hosts, version).await.unwrap();
        });
        let projects: Vec<_> = ["alpha", "beta", "gamma"]
            .into_iter()
            .zip(0..)
            .map(|(id, order)| {
                json!({"id": id, "name": id, "path": format!("/work/{id}"), "host": "saved",
                    "origin": {"kind": "manual"}, "order": order})
            })
            .collect();
        std::fs::write(
            config.join("projects.json"),
            serde_json::to_vec(&json!({"version": 1, "projects": projects})).unwrap(),
        )
        .unwrap();
    });
    let (b, dir_b) = app("project-sync-b");
    for (app, dir, name) in [(&a, &dir_a, "A only"), (&b, &dir_b, "B only")] {
        let path = dir.0.join("home/device-only");
        std::fs::create_dir_all(&path).unwrap();
        call(
            app,
            "project_add",
            json!({"input": {"host": null, "path": path.to_str().unwrap(), "name": name}}),
        )
        .unwrap();
        create_checked_vault(app, "vault password 1");
    }
    let shared = dir_a.0.join("shared");
    std::fs::create_dir_all(&shared).unwrap();
    let target = json!({"kind": "folder", "address": shared.to_str().unwrap()});
    call(
        &a,
        "sync_create",
        json!({"target": target, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    sync_now(&a);
    call(
        &b,
        "sync_join",
        json!({"target": target, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    sync_now(&b);

    let read_b = || {
        let store = JsonProjectStore::new(dir_b.0.join("config/projects.json"));
        tauri::async_runtime::block_on(store.load()).unwrap()
    };
    let initial = read_b();
    assert!(
        initial
            .synced()
            .map(|p| p.id.as_str())
            .eq(["alpha", "beta", "gamma"])
    );
    assert!(initial.local().map(|p| p.name.as_str()).eq(["B only"]));
    call(&a, "project_move", json!({"id": "gamma", "position": 0})).unwrap();
    sync_now(&a);
    sync_now(&b);
    let reordered = read_b();
    assert!(
        reordered
            .synced()
            .map(|p| p.id.as_str())
            .eq(["gamma", "alpha", "beta"])
    );
    assert!(reordered.local().eq(initial.local()));
}

const SYNC_MASTER_A: &str = "fixture-228-device-a-master";
const SYNC_MASTER_B: &str = "fixture-228-device-b-master";

fn sync_pair_canaries() -> SecretFlowCanaries {
    SecretFlowCanaries(vec![SYNC_MASTER_A, SYNC_MASTER_B, PASSPHRASE])
}

fn synced_project_pair(
    prefix: &str,
) -> (
    App<tauri::test::MockRuntime>,
    Scratch,
    App<tauri::test::MockRuntime>,
    Scratch,
) {
    use tauminus_app::ports::HostStore;
    use tauminus_domain::{Host, HostId, HostName, Inventory, Label};
    use tauminus_store::JsonHostStore;

    let (a, dir_a) = app_with_config(&format!("{prefix}-a"), |config| {
        std::fs::create_dir_all(config).unwrap();
        let mut hosts = Inventory::default();
        hosts
            .put_host(Host::new(
                HostId::parse("saved").unwrap(),
                Label::parse("Saved host").unwrap(),
                HostName::parse("prod.internal").unwrap(),
            ))
            .unwrap();
        let store = JsonHostStore::new(config.join("hosts.json"));
        tauri::async_runtime::block_on(async {
            let (_, version) = store.load().await.unwrap();
            store.save(&hosts, version).await.unwrap();
        });
        let projects: Vec<_> = [("pa", "A"), ("pb", "B"), ("pc", "C"), ("pd", "D")]
            .into_iter()
            .zip(0..)
            .map(|((id, name), order)| {
                json!({"id": id, "name": name, "path": format!("/srv/{id}"), "host": "saved",
                    "origin": {"kind": "manual"}, "order": order})
            })
            .collect();
        std::fs::write(
            config.join("projects.json"),
            serde_json::to_vec(&json!({"version": 1, "projects": projects})).unwrap(),
        )
        .unwrap();
    });
    let (b, dir_b) = app(&format!("{prefix}-b"));
    for (app, password) in [(&a, SYNC_MASTER_A), (&b, SYNC_MASTER_B)] {
        assert!(app.manage(sync_pair_canaries()));
        call(app, "vault_create", json!({"password": password})).unwrap();
    }
    let shared = dir_a.0.join("sync-target");
    std::fs::create_dir_all(&shared).unwrap();
    let target = json!({"kind": "folder", "address": shared.to_str().unwrap()});
    call(
        &a,
        "sync_create",
        json!({"target": target, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    sync_now(&a);
    call(
        &b,
        "sync_join",
        json!({"target": target, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    sync_now(&b);
    (a, dir_a, b, dir_b)
}

#[test]
fn project_move_relative_resolves_anchor_after_a_concurrent_sync() {
    use tauminus_app::ports::ProjectStore;
    use tauminus_store::JsonProjectStore;

    if sync_pair_canaries()
        .checked_child(project_move_relative_resolves_anchor_after_a_concurrent_sync)
    {
        return;
    }
    let (a, dir_a, b, _dir_b) = synced_project_pair("project-anchor");
    let names = |result: &Value| -> Vec<String> {
        result["projects"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|p| p["host"].as_str() == Some("saved"))
            .map(|p| p["name"].as_str().unwrap().to_owned())
            .collect()
    };

    // Peer B moves D to the front (D, A, B, C) and syncs to A before A's sidebar refreshes.
    call(
        &b,
        "project_move_relative",
        json!({"id": "pd", "target": {"kind": "before", "id": "pa"}}),
    )
    .unwrap();
    sync_now(&b);
    sync_now(&a);

    // User on A had stale sidebar [A, B, C, D] and dragged A after C.
    // Resolving the anchor under A's project lock places A after C -> [D, B, C, A], not [D, B, A, C].
    let moved = call(
        &a,
        "project_move_relative",
        json!({"id": "pa", "target": {"kind": "after", "id": "pc"}}),
    )
    .unwrap();
    assert_eq!(moved["moved"], json!(true));
    assert_eq!(names(&moved), ["D", "B", "C", "A"]);

    // Peer B moves D after C (so order becomes [B, C, D, A]) and syncs to A.
    call(
        &b,
        "project_move_relative",
        json!({"id": "pd", "target": {"kind": "after", "id": "pc"}}),
    )
    .unwrap();
    call(
        &b,
        "project_move_relative",
        json!({"id": "pa", "target": {"kind": "after", "id": "pd"}}),
    )
    .unwrap();
    sync_now(&b);
    sync_now(&a);

    // Pressing Alt+Up on B sends {kind: "stepUp"} rather than a stale neighbor anchor.
    // Because B is already first after sync, the backend reports moved: false and keeps [B, C, D, A].
    let stepped = call(
        &a,
        "project_move_relative",
        json!({"id": "pb", "target": {"kind": "stepUp"}}),
    )
    .unwrap();
    assert_eq!(stepped["moved"], json!(false));
    assert_eq!(names(&stepped), ["B", "C", "D", "A"]);

    // Peer B deletes C and syncs to A; dragging A after deleted C skips the move with moved: false.
    call(&b, "project_remove", json!({"id": "pc"})).unwrap();
    sync_now(&b);
    sync_now(&a);
    let skipped = call(
        &a,
        "project_move_relative",
        json!({"id": "pa", "target": {"kind": "after", "id": "pc"}}),
    )
    .unwrap();
    assert_eq!(skipped["moved"], json!(false));
    assert_eq!(names(&skipped), ["B", "D", "A"]);

    let reopened = tauri::async_runtime::block_on(
        JsonProjectStore::new(dir_a.0.join("config/projects.json")).load(),
    )
    .unwrap();
    let saved_names: Vec<_> = reopened.synced().map(|p| p.name.as_str()).collect();
    assert_eq!(saved_names, ["B", "D", "A"]);
}

#[test]
fn project_order_syncs_to_disk_after_a_local_host_edit() {
    use tauminus_app::ports::ProjectStore;
    use tauminus_store::JsonProjectStore;

    if sync_pair_canaries().checked_child(project_order_syncs_to_disk_after_a_local_host_edit) {
        return;
    }
    let (a, _dir_a, b, dir_b) = synced_project_pair("project-policy-rev");

    // Edit a saved host on receiving device B.
    call(
        &b,
        "host_save",
        json!({
            "host": {
                "id": "saved",
                "label": "Saved host",
                "address": "prod.internal",
                "tags": ["prod"]
            }
        }),
    )
    .unwrap();

    // Reorder projects on device A, sync A, then sync B: B must save and adopt the new project
    // order after its local host edit.
    call(
        &a,
        "project_move_relative",
        json!({"id": "pd", "target": {"kind": "before", "id": "pa"}}),
    )
    .unwrap();
    sync_now(&a);
    sync_now(&b);

    let reopened = tauri::async_runtime::block_on(
        JsonProjectStore::new(dir_b.0.join("config/projects.json")).load(),
    )
    .unwrap();
    let saved_names: Vec<_> = reopened.synced().map(|p| p.name.as_str()).collect();
    assert_eq!(saved_names, ["D", "A", "B", "C"]);
}

#[test]
fn the_sidebar_loads_back_from_state_db_clamped() {
    let (app, _dir) = app("sidebar-layout");
    // Nothing saved yet.
    assert_eq!(
        call(&app, "layout_sidebar", json!({})).unwrap(),
        Value::Null
    );
    call(
        &app,
        "layout_save_sidebar",
        json!({"sidebar": {"form": "rail", "width": 300}}),
    )
    .unwrap();
    // The tree's branches are saved beside it and keep it.
    call(
        &app,
        "layout_save_open_branches",
        json!({"branches": {"hostsOpen": true, "projectsOpen": false, "flipped": []}}),
    )
    .unwrap();
    assert_eq!(
        call(&app, "layout_sidebar", json!({})).unwrap(),
        json!({"form": "rail", "width": 300})
    );
    // A width out of range is clamped, never refused.
    call(
        &app,
        "layout_save_sidebar",
        json!({"sidebar": {"form": "tree", "width": 5000}}),
    )
    .unwrap();
    assert_eq!(
        call(&app, "layout_sidebar", json!({})).unwrap(),
        json!({"form": "tree", "width": 420})
    );
    // A form that does not exist is refused, and the saved one stays.
    assert!(
        call(
            &app,
            "layout_save_sidebar",
            json!({"sidebar": {"form": "hidden", "width": 200}}),
        )
        .is_err()
    );
    assert_eq!(
        call(&app, "layout_sidebar", json!({})).unwrap(),
        json!({"form": "tree", "width": 420})
    );
}

#[test]
fn the_inspector_loads_back_from_state_db_clamped_beside_the_sidebar() {
    let Some((app, _dir)) = app_with_saved_credentials(
        "inspector-layout",
        the_inspector_loads_back_from_state_db_clamped_beside_the_sidebar,
    ) else {
        return;
    };
    // Nothing saved yet.
    assert_eq!(
        call(&app, "layout_inspector", json!({})).unwrap(),
        Value::Null
    );
    call(
        &app,
        "layout_save_sidebar",
        json!({"sidebar": {"form": "rail", "width": 300}}),
    )
    .unwrap();
    call(
        &app,
        "layout_save_inspector",
        json!({"inspector": {"width": 400}}),
    )
    .unwrap();
    assert_eq!(
        call(&app, "layout_inspector", json!({})).unwrap(),
        json!({"width": 400})
    );
    // Each keeps the other.
    assert_eq!(
        call(&app, "layout_sidebar", json!({})).unwrap(),
        json!({"form": "rail", "width": 300})
    );
    // A width out of range is clamped to 200 to 460, never refused.
    for (width, kept) in [(5000, 460), (10, 200)] {
        call(
            &app,
            "layout_save_inspector",
            json!({"inspector": {"width": width}}),
        )
        .unwrap();
        assert_eq!(
            call(&app, "layout_inspector", json!({})).unwrap(),
            json!({"width": kept})
        );
    }
    // A width that is not a number is refused, and the saved one stays.
    assert!(
        call(
            &app,
            "layout_save_inspector",
            json!({"inspector": {"width": "wide"}}),
        )
        .is_err()
    );
    assert_eq!(
        call(&app, "layout_inspector", json!({})).unwrap(),
        json!({"width": 200})
    );
}

#[test]
fn the_open_tree_branches_load_back_from_state_db() {
    let Some((app, _dir)) = app_with_saved_credentials(
        "tree-layout",
        the_open_tree_branches_load_back_from_state_db,
    ) else {
        return;
    };
    // Nothing saved: hosts open, tab lists closed.
    assert_eq!(
        call(&app, "layout_open_branches", json!({})).unwrap(),
        json!({"hostsOpen": true, "projectsOpen": false, "flipped": []})
    );
    let saved = json!({
        "hostsOpen": false,
        "projectsOpen": false,
        "flipped": [{"kind": "host", "id": null}, {"kind": "project", "id": "api"}],
    });
    call(
        &app,
        "layout_save_open_branches",
        json!({"branches": saved}),
    )
    .unwrap();
    let refused = call(
        &app,
        "layout_save_open_branches",
        json!({"branches": {"hostsOpen": true, "projectsOpen": false, "flipped": [
            {"kind": "project", "id": "api"}, {"kind": "project", "id": "api"}
        ]}}),
    )
    .unwrap_err();
    assert_eq!(refused["code"], "invalid_argument", "{refused}");
    assert_eq!(
        call(&app, "layout_open_branches", json!({})).unwrap(),
        saved
    );
}

/// A tree row asks a host's forge only over a live connection. Finding it
/// must not read the vault, which would keep the vault from locking.
#[test]
fn a_project_finds_a_live_connection_without_the_vault() {
    use tauminus_app::{BookLogins, LoginSource};
    let (app, _dir) = app("gated-live-key");
    create_checked_vault(&app, "vault password 1");
    let identity = call(
        &app,
        "identity_save",
        json!({"identity": {"name": "deploy", "user": "ops", "password": "pw"}}),
    )
    .unwrap();
    call(
        &app,
        "host_save",
        json!({"host": {"label": "db", "address": "db.internal", "settings": {"identity": identity}}}),
    )
    .unwrap();
    call(&app, "vault_lock", json!({})).unwrap();
    let hosts = tauri::Manager::state::<crate::hosts::Hosts>(&app);
    let book = match &*hosts {
        crate::hosts::Hosts::Ready(book) => Arc::clone(book),
        crate::hosts::Hosts::Unavailable(why) => panic!("{why}"),
    };
    let listed = call(&app, "hosts_list", json!({})).unwrap();
    let host = tauminus_domain::HostId::parse(listed["hosts"][0]["id"].as_str().unwrap()).unwrap();
    let gated = crate::projects::GatedLogins {
        logins: BookLogins {
            book,
            vault: Arc::clone(&tauri::Manager::state::<Arc<tauminus_app::vault::Vault>>(
                &app,
            )),
            local_user: Some(tauminus_domain::UserName::parse("me").unwrap()),
            gate: None,
        },
        gate: tauri::Manager::state::<crate::sync::Gate>(&app)
            .inner()
            .clone(),
    };
    tauri::async_runtime::block_on(async {
        // The login needs the identity's secrets; the key does not.
        assert!(gated.login(&host).await.is_err());
        let key = gated.live_key(&host).await.unwrap();
        assert_eq!(
            key.identity.unwrap().to_string(),
            identity.as_str().unwrap()
        );
    });
}

#[test]
fn a_project_fallback_login_is_invalidated_by_a_new_sync_review() {
    use tauminus_app::ports::{
        Answer, BoxFuture, ConnectError, Credentials, Prompt, Prompter, ScriptOutcome,
        SshConnection, SshConnector, SyncData,
    };
    use tauminus_app::{BookLogins, Connections, LoginSource};
    use tauminus_domain::{HostId, SshTarget};

    struct NoDial;

    impl Prompter for NoDial {
        fn ask(&self, _: Prompt) -> BoxFuture<'_, Answer> {
            panic!("review must stop the login before prompting")
        }
    }

    impl SshConnector for NoDial {
        fn connection<'a>(
            &'a self,
            _: &'a SshTarget,
            _: Arc<dyn Prompter>,
            _: Arc<Credentials>,
            _: bool,
        ) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, ConnectError>> {
            Box::pin(async { Err(ConnectError::Cancelled) })
        }

        fn run_script<'a>(
            &'a self,
            _: &'a SshTarget,
            _: Arc<dyn Prompter>,
            _: Arc<Credentials>,
            _: &'a str,
        ) -> BoxFuture<'a, Result<ScriptOutcome, ConnectError>> {
            panic!("review must stop the login before running a script")
        }
    }

    let (app, dir) = app("gated-fallback-review");
    call(
        &app,
        "host_save",
        json!({"host": {"label": "db", "address": "db.internal"}}),
    )
    .unwrap();
    let listed = call(&app, "hosts_list", json!({})).unwrap();
    let host = HostId::parse(listed["hosts"][0]["id"].as_str().unwrap()).unwrap();
    let hosts = app.state::<crate::hosts::Hosts>();
    let book = match &*hosts {
        crate::hosts::Hosts::Ready(book) => Arc::clone(book),
        crate::hosts::Hosts::Unavailable(why) => panic!("{why}"),
    };
    let vault = Arc::clone(&app.state::<Arc<tauminus_app::vault::Vault>>());
    tauri::async_runtime::block_on(async {
        let trust = Arc::new(
            tauminus_app::trust::Trust::open(Arc::new(tauminus_store::JsonTrustStore::new(
                dir.0.join("fallback-review.json"),
            )))
            .await
            .unwrap(),
        );
        let gated = crate::projects::GatedLogins {
            logins: BookLogins {
                book: Arc::clone(&book),
                vault: Arc::clone(&vault),
                local_user: Some(tauminus_domain::UserName::parse("me").unwrap()),
                gate: None,
            },
            gate: crate::sync::Gate::new(Ok(Arc::clone(&trust)), None, vault),
        };
        let login = gated.login(&host).await.unwrap();
        let before = SyncData::default();
        let after = SyncData {
            hosts: book.snapshot().await,
            ..SyncData::default()
        };
        let prints = tauminus_app::trust::Prints::new();
        trust
            .note((&before, &prints), (&after, &prints))
            .await
            .unwrap();
        assert!(matches!(
            Connections::new(Arc::new(NoDial))
                .acquire(&login, Arc::new(NoDial))
                .await,
            Err(ConnectError::LoginChanged)
        ));
    });
}

fn call_fs_write(
    app: &App<tauri::test::MockRuntime>,
    meta: &Value,
    body: InvokeBody,
) -> Result<Value, Value> {
    call_raw_write(app, "fs_write", meta, body)
}

/// Sends a raw write request, `fs_write`'s or `inspector_write`'s: the
/// metadata in the header and the text as the raw body.
pub(crate) fn call_raw_write(
    app: &App<tauri::test::MockRuntime>,
    cmd: &str,
    meta: &Value,
    body: InvokeBody,
) -> Result<Value, Value> {
    call_raw_header(
        app,
        cmd,
        crate::fs::FS_WRITE_META_HEADER,
        &meta.to_string(),
        body,
    )
}

fn call_raw_header(
    app: &App<tauri::test::MockRuntime>,
    cmd: &str,
    header: &'static str,
    value: &str,
    body: InvokeBody,
) -> Result<Value, Value> {
    let webview = tauri::Manager::get_webview_window(app, "main").unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(header, tauri::http::HeaderValue::from_str(value).unwrap());
    invoke_from(&webview, cmd, body, headers)
}

const FILE_MASTER: &str = "fixture-228-project-write-master";
const FILE_PASSWORD: &str = "fixture-228-project-write-password";

#[test]
fn raw_write_checks_both_success_and_refusal_replies() {
    for (name, marker, body) in [
        (
            "raw-write-success",
            "bytesWritten",
            InvokeBody::Raw(b"public".to_vec()),
        ),
        (
            "raw-write-refusal",
            "invalid_argument",
            InvokeBody::Json(json!({})),
        ),
    ] {
        let (app, _dir, _root, project, _scope) = editor_project(name, mock_builder());
        // A public field or error code makes the corresponding reply a positive control.
        app.manage(SecretFlowCanaries(vec![marker]));
        let meta = json!({"projectId": project, "path": "control.txt", "encoding": "UTF-8",
            "bom": false, "lineEnding": "lf", "replace": true});
        let failure = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            call_fs_write(&app, &meta, body)
        }))
        .expect_err("the response contained a control marker");
        assert_eq!(
            failure.downcast_ref::<String>().map(String::as_str),
            Some("secret in fs_write")
        );
    }
}

fn assert_project_file_payloads(
    app: &App<tauri::test::MockRuntime>,
    project_id: &str,
    captured: &std::sync::Mutex<Vec<(u32, Vec<u8>)>>,
) {
    // Write raw UTF-8 bytes via InvokeBody::Raw (never JSON).
    let meta = json!({
        "projectId": project_id,
        "path": "hello.txt",
        "encoding": "UTF-8",
        "bom": false,
        "lineEnding": "crlf",
        "replace": true
    });
    let write_res = call_fs_write(app, &meta, InvokeBody::Raw(b"first\nsecond".to_vec())).unwrap();
    assert_eq!(write_res["bytesWritten"], json!(13.0));

    let json_write_err =
        call_fs_write(app, &meta, InvokeBody::Json(json!({ "data": "bad" }))).unwrap_err();
    assert_eq!(json_write_err["code"], "invalid_argument");
    assert!(
        json_write_err["message"]
            .as_str()
            .unwrap()
            .contains("requires a raw binary body")
    );

    let mut oversized = meta.clone();
    oversized["path"] = json!("x".repeat(16 * 1024));
    let header_err = call_fs_write(app, &oversized, InvokeBody::Raw(Vec::new())).unwrap_err();
    assert_eq!(header_err["code"], "invalid_argument");
    assert!(
        header_err["message"]
            .as_str()
            .unwrap()
            .contains("header exceeds")
    );

    let body_err = call_fs_write(
        app,
        &meta,
        InvokeBody::Raw(vec![0xff; 30 * 1024 * 1024 + 1]),
    )
    .unwrap_err();
    assert_eq!(body_err["code"], "limit_reached");

    let read = call(app, "fs_read", json!({
        "projectId": project_id, "path": "hello.txt", "encoding": null, "onData": "__CHANNEL__:11"
    })).unwrap();
    assert_eq!(read["kind"], "text");
    assert_eq!(read["byteLength"], json!(12.0));
    let range = call(app, "fs_read_range", json!({
        "projectId": project_id, "path": "hello.txt", "offset": 5, "length": 2, "onData": "__CHANNEL__:12"
    })).unwrap();
    assert_eq!(range["length"], json!(2.0));
    assert_eq!(range["eof"], false);
    assert_eq!(
        *captured.lock().unwrap(),
        [(11, b"first\nsecond".to_vec()), (12, b"\r\n".to_vec())]
    );
}

#[test]
fn fs_commands_list_read_write_and_confine_paths_over_raw_ipc() {
    let canaries = SecretFlowCanaries(vec![FILE_MASTER, FILE_PASSWORD]);
    if canaries.checked_child(fs_commands_list_read_write_and_confine_paths_over_raw_ipc) {
        return;
    }
    let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
    let streamed = Arc::clone(&captured);
    let builder = mock_builder().channel_interceptor(move |_, CallbackFn(id), _, body| {
        let InvokeResponseBody::Raw(bytes) = body else {
            panic!("expected raw project file bytes");
        };
        streamed.lock().unwrap().push((id, bytes.clone()));
        true
    });
    let (app, dir) = app_with_builder("fs-commands", |_| {}, builder);
    app.manage(canaries);
    save_password_identity(&app, FILE_MASTER, FILE_PASSWORD);
    let project_root = dir.0.join("project");
    std::fs::create_dir_all(&project_root).unwrap();
    let added = call(
        &app,
        "project_add",
        json!({
            "input": {
                "host": null,
                "path": project_root.to_string_lossy(),
                "name": "demo",
                "origin": "manual"
            }
        }),
    )
    .unwrap();
    let project_id = added["added"]["id"].as_str().unwrap().to_owned();

    let created_dir = call(
        &app,
        "fs_create",
        json!({ "projectId": project_id, "path": "docs", "kind": "dir" }),
    )
    .unwrap();
    assert_eq!(created_dir["kind"], "dir");

    call(
        &app,
        "fs_create",
        json!({ "projectId": project_id, "path": "hello.txt", "kind": "file" }),
    )
    .unwrap();

    assert_project_file_payloads(&app, &project_id, &captured);

    // List root: folders sort before files, no staged file left behind.
    let listed = call(
        &app,
        "fs_list",
        json!({ "projectId": project_id, "path": "" }),
    )
    .unwrap();
    let entries = listed["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0]["name"], "docs");
    assert_eq!(entries[0]["kind"], "dir");
    assert_eq!(entries[1]["name"], "hello.txt");
    assert_eq!(entries[1]["kind"], "file");

    call(
        &app,
        "fs_copy",
        json!({ "projectId": project_id, "from": "hello.txt", "to": "docs/copy.txt", "replace": false }),
    )
    .unwrap();
    let stat = call(
        &app,
        "fs_stat",
        json!({ "projectId": project_id, "path": "docs/copy.txt" }),
    )
    .unwrap();
    assert_eq!(stat["size"], json!(13.0));

    call(
        &app,
        "fs_rename",
        json!({ "projectId": project_id, "from": "docs/copy.txt", "to": "docs/moved.txt", "replace": false }),
    )
    .unwrap();

    // Path escape is rejected.
    let escape = call(
        &app,
        "fs_stat",
        json!({ "projectId": project_id, "path": "../home/.ssh/config" }),
    )
    .unwrap_err();
    assert_eq!(escape["code"], "invalid_argument");
}

#[test]
fn git_ipc_reports_non_repository() {
    let (app, scratch) = app("git-non-repo");
    let project = git_test_project(&app, &scratch.0.join("plain"));
    let result = call(
        &app,
        "git_status",
        json!({ "projectId": project, "trigger": "manual" }),
    );
    assert_eq!(result.unwrap_err()["code"], "not_a_repository");
}

#[test]
fn reviewed_commit_retry_pushes_one_tree_and_leaves_the_other_hunk_unstaged() {
    let (app, scratch) = app("git-reviewed-retry");
    let root = scratch.0.join("repo");
    let remote = scratch.0.join("upstream.git");
    init_test_git(&root);
    std::fs::create_dir(&remote).unwrap();
    run_test_git(&remote, &["init", "--bare", "-q"]);
    run_test_git(&root, &["config", "core.autocrlf", "false"]);
    run_test_git(&root, &["branch", "-M", "main"]);
    let file = root.join("both.txt");
    let base = "first\n2\n3\n4\n5\n6\n7\n8\n9\nlast\n";
    let reviewed = base.replace("first", "reviewed");
    let work = reviewed.replace("last", "still unstaged");
    std::fs::write(&file, base).unwrap();
    run_test_git(&root, &["add", "--", "both.txt"]);
    run_test_git(&root, &["commit", "-qm", "fixture"]);
    run_test_git(
        &root,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    run_test_git(&root, &["push", "-qu", "origin", "main"]);
    let original = run_test_git(&root, &["rev-parse", "HEAD"]);
    std::fs::write(&file, &reviewed).unwrap();
    run_test_git(&root, &["add", "--", "both.txt"]);
    std::fs::write(&file, &work).unwrap();
    let project = git_test_project(&app, &root);
    let status = || {
        call(
            &app,
            "git_status",
            json!({"projectId": project, "trigger": "manual"}),
        )
        .unwrap()
    };
    let shown = status();
    let mut selection = json!({"projectId": project, "review": shown["branch"],
        "selection": {"stage": [], "unstage": [], "statusId": shown["reviewId"], "expected": null}});
    let trees = call(&app, "git_select_commit_tree", selection.clone()).unwrap();
    selection["selection"]["expected"] = trees.clone();
    assert_eq!(
        call(&app, "git_select_commit_tree", selection).unwrap(),
        trees
    );
    let submitted = json!({"projectId": project, "message": "reviewed", "review": shown["branch"],
        "amend": false, "expectedTree": trees["after"]});
    // The native command succeeds, but the renderer loses this reply.
    call(&app, "git_commit", submitted.clone()).unwrap();
    let refreshed = status();
    assert_eq!(refreshed["branch"]["ahead"], 1);
    assert_eq!(refreshed["entries"].as_array().unwrap().len(), 1);
    assert_eq!(refreshed["entries"][0]["staged"], false);
    assert_eq!(run_test_git(&remote, &["rev-parse", "main"]), original);
    let receipt = call(&app, "git_commit", submitted).unwrap();
    assert_eq!(receipt["oid"], refreshed["branch"]["oid"]);
    let mut published = shown["branch"].clone();
    published["oid"] = receipt["oid"].clone();
    let pushed = call(
        &app,
        "git_push",
        json!({"projectId": project, "review": published}),
    )
    .unwrap();
    assert_eq!(pushed["commits"], 1);
    assert_eq!(run_test_git(&remote, &["rev-parse", "main^"]), original);
    assert_eq!(
        run_test_git(&remote, &["show", "main:both.txt"]),
        reviewed.as_bytes()
    );
    assert_eq!(
        run_test_git(&root, &["show", ":both.txt"]),
        reviewed.as_bytes()
    );
    assert_eq!(
        run_test_git(&root, &["diff", "--cached", "--name-only"]),
        Vec::<u8>::new()
    );
    assert_eq!(std::fs::read(file).unwrap(), work.as_bytes());
}

/// Previews the commit of `stage` and lists what it changes against HEAD,
/// checking that neither call writes the repository's index.
fn draft_changes(
    app: &App<tauri::test::MockRuntime>,
    root: &std::path::Path,
    project: &str,
    stage: &[&str],
) -> Vec<(String, Option<String>, String)> {
    let shown = call(
        app,
        "git_status",
        json!({"projectId": project, "trigger": "manual"}),
    )
    .unwrap();
    let index = std::fs::read(root.join(".git/index")).unwrap();
    let staged = run_test_git(root, &["diff", "--cached", "--name-status"]);
    let trees = call(
        app,
        "git_select_commit_tree",
        json!({"projectId": project, "review": shown["branch"],
            "selection": {"stage": stage, "unstage": [], "statusId": shown["reviewId"], "expected": null}}),
    )
    .unwrap();
    let changes = call(
        app,
        "git_commit_tree_changes",
        json!({"projectId": project, "tree": trees["after"], "parent": shown["branch"]["oid"]}),
    )
    .unwrap();
    assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
    assert_eq!(
        run_test_git(root, &["diff", "--cached", "--name-status"]),
        staged
    );
    let mut out: Vec<_> = changes
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            assert_eq!(entry["staged"], true);
            assert_eq!(entry["exactPath"], true);
            (
                entry["path"].as_str().unwrap().to_owned(),
                entry["origPath"].as_str().map(str::to_owned),
                entry["state"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    out.sort();
    out
}

#[test]
fn commit_draft_names_only_files_the_proposed_tree_changes() {
    let (app, scratch) = app("git-draft-tree");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    run_test_git(&root, &["config", "core.autocrlf", "false"]);
    for path in ["a.txt", "b.txt"] {
        std::fs::write(root.join(path), "base\n").unwrap();
    }
    run_test_git(&root, &["add", "a.txt", "b.txt"]);
    run_test_git(&root, &["commit", "-qm", "fixture"]);
    let project = git_test_project(&app, &root);
    for path in ["a.txt", "b.txt"] {
        std::fs::write(root.join(path), "staged\n").unwrap();
    }
    run_test_git(&root, &["add", "a.txt", "b.txt"]);
    // The working copy of a.txt goes back to HEAD; its staged edit stays.
    std::fs::write(root.join("a.txt"), "base\n").unwrap();
    // a.txt is fully checked, so the commit takes its working copy.
    assert_eq!(
        draft_changes(&app, &root, &project, &["a.txt"]),
        [("b.txt".to_owned(), None, "modified".to_owned())]
    );
    // Left alone, a.txt goes in with its staged part.
    assert_eq!(
        draft_changes(&app, &root, &project, &[]),
        [
            ("a.txt".to_owned(), None, "modified".to_owned()),
            ("b.txt".to_owned(), None, "modified".to_owned()),
        ]
    );
}

#[test]
fn commit_draft_refuses_a_tree_compared_with_a_newer_head() {
    let (app, scratch) = app("git-draft-moved");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    run_test_git(&root, &["config", "core.autocrlf", "false"]);
    for path in ["b.txt", "c.txt"] {
        std::fs::write(root.join(path), "base\n").unwrap();
    }
    run_test_git(&root, &["add", "b.txt", "c.txt"]);
    run_test_git(&root, &["commit", "-qm", "fixture"]);
    let project = git_test_project(&app, &root);
    std::fs::write(root.join("b.txt"), "selected\n").unwrap();
    let shown = call(
        &app,
        "git_status",
        json!({"projectId": project, "trigger": "manual"}),
    )
    .unwrap();
    let trees = call(
        &app,
        "git_select_commit_tree",
        json!({"projectId": project, "review": shown["branch"],
            "selection": {"stage": ["b.txt"], "unstage": [], "statusId": shown["reviewId"], "expected": null}}),
    )
    .unwrap();
    // Another terminal commits c.txt between the preview and the comparison.
    std::fs::write(root.join("c.txt"), "elsewhere\n").unwrap();
    run_test_git(&root, &["commit", "-qm", "c only", "--", "c.txt"]);
    let compare = || {
        call(
            &app,
            "git_commit_tree_changes",
            json!({"projectId": project, "tree": trees["after"], "parent": shown["branch"]["oid"]}),
        )
    };
    let moved = compare().unwrap_err();
    assert_eq!(moved["code"], "unavailable", "{moved}");
    assert_eq!(
        moved["message"], "The branch moved. Refresh and draft again.",
        "{moved}"
    );
    // Back on the reviewed commit, the same tree names only b.txt.
    run_test_git(&root, &["reset", "-q", "--soft", "HEAD~1"]);
    let same = compare().unwrap();
    assert_eq!(same.as_array().unwrap().len(), 1, "{same}");
    assert_eq!(same[0]["path"], "b.txt");
    assert_eq!(same[0]["state"], "modified");
}

#[test]
fn commit_draft_compares_an_unborn_branch_with_the_empty_tree() {
    let (app, scratch) = app("git-draft-unborn");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    run_test_git(&root, &["config", "core.autocrlf", "false"]);
    let project = git_test_project(&app, &root);
    std::fs::write(root.join("staged.txt"), "staged\n").unwrap();
    run_test_git(&root, &["add", "staged.txt"]);
    std::fs::write(root.join("first.txt"), "hello\n").unwrap();
    assert_eq!(
        draft_changes(&app, &root, &project, &["first.txt"]),
        [
            ("first.txt".to_owned(), None, "added".to_owned()),
            ("staged.txt".to_owned(), None, "added".to_owned()),
        ]
    );
    // A parent that is not HEAD is refused on an unborn branch too.
    let shown = call(
        &app,
        "git_status",
        json!({"projectId": project, "trigger": "manual"}),
    )
    .unwrap();
    assert!(shown["branch"]["oid"].is_null(), "{shown}");
    let moved = call(
        &app,
        "git_commit_tree_changes",
        json!({"projectId": project, "tree": "4b825dc642cb6eb9a060e54bf8d69288fbee4904",
            "parent": "4b825dc642cb6eb9a060e54bf8d69288fbee4904"}),
    )
    .unwrap_err();
    assert_eq!(
        moved["message"],
        "The branch moved. Refresh and draft again."
    );
}

#[test]
fn commit_draft_names_added_deleted_and_renamed_files() {
    let (app, scratch) = app("git-draft-kinds");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    run_test_git(&root, &["config", "core.autocrlf", "false"]);
    let body = "one\ntwo\nthree\nfour\nfive\nsix\n";
    std::fs::write(root.join("old.txt"), body).unwrap();
    std::fs::write(root.join("gone.txt"), "bye\n").unwrap();
    run_test_git(&root, &["add", "old.txt", "gone.txt"]);
    run_test_git(&root, &["commit", "-qm", "fixture"]);
    let project = git_test_project(&app, &root);
    run_test_git(&root, &["mv", "old.txt", "moved.txt"]);
    run_test_git(&root, &["rm", "-q", "gone.txt"]);
    std::fs::write(root.join("new.txt"), "hello\n").unwrap();
    assert_eq!(
        draft_changes(&app, &root, &project, &["new.txt"]),
        [
            ("gone.txt".to_owned(), None, "deleted".to_owned()),
            (
                "moved.txt".to_owned(),
                Some("old.txt".to_owned()),
                "renamed".to_owned()
            ),
            ("new.txt".to_owned(), None, "added".to_owned()),
        ]
    );
    let bad = call(
        &app,
        "git_commit_tree_changes",
        json!({"projectId": project, "tree": "HEAD", "parent": null}),
    )
    .unwrap_err();
    assert_eq!(bad["code"], "invalid_argument", "{bad}");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one repository followed through each refused staging change"
)]
fn git_commit_selection_refuses_external_staging_and_preserves_the_reviewed_tree() {
    let (app, scratch) = app("git-selected-tree");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    run_test_git(&root, &["config", "core.autocrlf", "false"]);
    let project = git_test_project(&app, &root);
    for path in ["a.txt", "b.txt"] {
        std::fs::write(root.join(path), "base\n").unwrap();
    }
    run_test_git(&root, &["add", "a.txt", "b.txt"]);
    run_test_git(&root, &["commit", "-qm", "fixture"]);
    let original = run_test_git(&root, &["rev-parse", "HEAD"]);
    let show = || {
        call(
            &app,
            "git_status",
            json!({"projectId":project,"trigger":"manual"}),
        )
        .unwrap()
    };
    let select = |shown: &Value, expected: &Value| {
        call(
            &app,
            "git_select_commit_tree",
            json!({
                "projectId":project,"review":shown["branch"],
                "selection":{"stage":["a.txt"],"unstage":[],"statusId":shown["reviewId"],"expected":expected}
            }),
        )
    };
    let commit = |shown: &Value, trees: &Value| {
        call(
            &app,
            "git_commit",
            json!({
                "projectId":project,"message":"chosen","review":shown["branch"],"expectedTree":trees["after"]
            }),
        )
    };
    let stale = |err: Value| {
        assert!(
            err["message"].as_str().unwrap().contains("review again"),
            "{err}"
        );
    };
    std::fs::write(root.join("a.txt"), "reviewed A\n").unwrap();
    std::fs::write(root.join("b.txt"), "external B\n").unwrap();
    let shown = show();
    let trees = select(&shown, &Value::Null).unwrap();
    assert_eq!(
        run_test_git(&root, &["diff", "--cached", "--name-only"]),
        Vec::<u8>::new()
    );
    run_test_git(&root, &["add", "b.txt"]);
    stale(select(&shown, &trees).unwrap_err());
    assert_eq!(run_test_git(&root, &["show", ":b.txt"]), b"external B\n");
    assert_eq!(run_test_git(&root, &["show", ":a.txt"]), b"base\n");
    assert_eq!(run_test_git(&root, &["rev-parse", "HEAD"]), original);

    // Same staged path, but another Git client changes its blob.
    let displayed = show();
    let second = select(&displayed, &Value::Null).unwrap();
    std::fs::write(root.join("b.txt"), "restaged B\n").unwrap();
    run_test_git(&root, &["add", "b.txt"]);
    stale(select(&displayed, &second).unwrap_err());
    assert_eq!(run_test_git(&root, &["show", ":b.txt"]), b"restaged B\n");
    run_test_git(&root, &["reset", "-q", "HEAD", "--", "b.txt"]);

    // Editing a selected file leaves its name and XY status unchanged.
    let shown = show();
    let trees = select(&shown, &Value::Null).unwrap();
    std::fs::write(root.join("a.txt"), "changed after review\n").unwrap();
    stale(select(&shown, &trees).unwrap_err());
    assert_eq!(
        run_test_git(&root, &["diff", "--cached", "--name-only"]),
        Vec::<u8>::new()
    );
    std::fs::write(root.join("a.txt"), "reviewed A\n").unwrap();
    assert_eq!(select(&shown, &trees).unwrap(), trees);
    run_test_git(&root, &["add", "b.txt"]);
    stale(commit(&shown, &trees).unwrap_err());
    assert_eq!(run_test_git(&root, &["rev-parse", "HEAD"]), original);
    assert_eq!(run_test_git(&root, &["show", ":b.txt"]), b"restaged B\n");
    run_test_git(&root, &["reset", "-q", "HEAD", "--", "b.txt"]);

    // A renewed confirmation leaves b untouched and commits exactly the chosen tree.
    let shown = show();
    let trees = select(&shown, &Value::Null).unwrap();
    assert_eq!(select(&shown, &trees).unwrap(), trees);
    // The pre-commit hook may change the index after its first check.
    let hook = root.join(".git/hooks/pre-commit");
    std::fs::write(&hook, "#!/bin/sh\ngit add -- b.txt\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    stale(commit(&shown, &trees).unwrap_err());
    assert_eq!(run_test_git(&root, &["rev-parse", "HEAD"]), original);
    assert_eq!(run_test_git(&root, &["show", ":b.txt"]), b"restaged B\n");
    std::fs::remove_file(hook).unwrap();
    run_test_git(&root, &["reset", "-q", "HEAD", "--", "b.txt"]);
    let result = commit(&shown, &trees).unwrap();
    assert_eq!(result["fileCount"], 1);
    assert_eq!(
        String::from_utf8(run_test_git(&root, &["rev-parse", "HEAD^{tree}"]))
            .unwrap()
            .trim(),
        trees["after"].as_str().unwrap()
    );
    assert_eq!(
        run_test_git(&root, &["show", "HEAD:a.txt"]),
        b"reviewed A\n"
    );
    assert_eq!(run_test_git(&root, &["show", "HEAD:b.txt"]), b"base\n");
    assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"restaged B\n");
}

#[test]
fn git_commit_receipt_uses_published_objects_after_external_staging() {
    let (app, scratch) = app("git-commit-receipt");
    let root = scratch.0.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    for args in [
        &["init", "--quiet", "-b", "initial"][..],
        &["config", "user.name", "Test"],
        &["config", "user.email", "test@example.test"],
        &["config", "commit.gpgSign", "false"],
    ] {
        run_test_git(&root, args);
    }
    let project = git_test_project(&app, &root);
    let commit = |review: &Value| {
        call(
            &app,
            "git_commit",
            json!({"projectId":project,"message":"receipt","review":review}),
        )
    };
    std::fs::write(root.join("first"), "first").unwrap();
    run_test_git(&root, &["add", "first"]);
    let shown = call(
        &app,
        "git_status",
        json!({"projectId":project,"trigger":"manual"}),
    )
    .unwrap();
    assert_eq!(shown["branch"]["name"], "initial");
    assert_eq!(shown["entries"].as_array().unwrap().len(), 1);
    run_test_git(&root, &["symbolic-ref", "HEAD", "refs/heads/published"]);
    std::fs::write(root.join("second"), "second").unwrap();
    run_test_git(&root, &["add", "second"]);
    let refused = commit(&shown["branch"]).unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("branch, HEAD or upstream changed")
    );
    let receipt = commit(&git_test_review(&root)).unwrap();
    assert_eq!(
        receipt,
        json!({"summary":"receipt","branch":"published","fileCount":2,
        "oid":String::from_utf8(run_test_git(&root, &["rev-parse", "HEAD"])).unwrap().trim()})
    );
    run_test_git(&root, &["checkout", "--detach", "--quiet"]);
    std::fs::write(root.join("first"), "different").unwrap();
    run_test_git(&root, &["add", "first"]);
    let receipt = commit(&git_test_review(&root)).unwrap();
    assert_eq!(
        receipt,
        json!({"summary":"receipt","branch":null,"fileCount":1,
        "oid":String::from_utf8(run_test_git(&root, &["rev-parse", "HEAD"])).unwrap().trim()})
    );
}

#[test]
fn git_ipc_round_trips_unborn_index_diffs_and_commit() {
    let Some((app, scratch)) = app_with_saved_credentials(
        "git-round-trip",
        git_ipc_round_trips_unborn_index_diffs_and_commit,
    ) else {
        return;
    };
    let root = scratch.0.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &["config", "user.name", "Tauminus test"],
        &["config", "user.email", "tauminus@example.test"],
        &["config", "commit.gpgSign", "false"],
    ] {
        run_test_git(&root, args);
    }
    let project = git_test_project(&app, &root);
    let run = |command, args| {
        let mut args: Value = args;
        args["projectId"] = json!(project);
        if matches!(command, "git_stage" | "git_unstage" | "git_commit") {
            args["review"] = git_test_review(&root);
        }
        call(&app, command, args)
    };
    // A wildcard path must stage only the file whose name is passed.
    #[cfg(not(windows))]
    let path = "- literal *\nfile";
    #[cfg(windows)]
    let path = "- literal file";
    std::fs::write(root.join(path), "one\n").unwrap();
    std::fs::write(root.join("onefile"), "stay untracked\n").unwrap();
    std::fs::write(root.join("binary"), [0, 1, 2, 255]).unwrap();
    std::fs::write(root.join("large"), "line of text\n".repeat(200_000)).unwrap();

    let status = run("git_status", json!({"trigger": "manual"})).unwrap();
    assert!(
        status["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["path"] == path && entry["state"] == "untracked")
    );
    let binary = run("git_diff", json!({"path": "binary"})).unwrap();
    assert_eq!(
        binary["content"],
        json!({"kind": "binary", "stats": {"additions": 0, "deletions": 0, "binary": true}})
    );
    let large = run("git_diff", json!({"path": "large"})).unwrap();
    assert_eq!(
        large["content"],
        json!({"kind": "tooLarge", "limitBytes": 2_097_152, "stats": {"additions": 200_000, "deletions": 0, "binary": false}})
    );
    let changed = run("git_diff", json!({"path": path})).unwrap();
    assert_eq!(changed["content"]["hunks"][0]["lines"][0]["text"], "one");
    assert_eq!(changed["content"]["hunks"][0]["lines"][0]["newLine"], 1);

    let blank = run("git_commit", json!({"message": "  \n"})).unwrap_err();
    assert_eq!(blank["code"], "invalid_argument");
    let empty = run("git_commit", json!({"message": "first"})).unwrap_err();
    assert_eq!(empty["code"], "not_allowed");

    run("git_stage", json!({"paths": [path]})).unwrap();
    let staged = run("git_status", json!({"trigger": "manual"})).unwrap();
    let staged_paths: Vec<_> = staged["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["staged"] == true)
        .map(|entry| entry["path"].as_str().unwrap())
        .collect();
    assert_eq!(staged_paths, [path]);
    run("git_unstage", json!({"paths": [path]})).unwrap();
    let unstaged = run("git_status", json!({"trigger": "manual"})).unwrap();
    assert!(
        unstaged["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["staged"] == false)
    );
    run("git_stage", json!({"paths": [path]})).unwrap();
    assert!(
        run("git_commit", json!({"message": "first\n\nmultiline body"})).unwrap()["summary"]
            .as_str()
            .unwrap()
            .contains("first")
    );
    let log = run_test_git(&root, &["log", "-1", "--format=%B"]);
    assert!(
        String::from_utf8(log)
            .unwrap()
            .contains("first\n\nmultiline body")
    );
    assert_eq!(
        run("git_diff", json!({"path": path})).unwrap()["content"]["kind"],
        "empty"
    );
}

#[test]
fn pull_request_text_tracks_only_committed_branch_changes() {
    let Some((app, scratch)) = app_with_saved_credentials(
        "git-pr-draft",
        pull_request_text_tracks_only_committed_branch_changes,
    ) else {
        return;
    };
    let root = scratch.0.join("repo");
    std::fs::create_dir_all(&root).unwrap();
    for args in [
        &["init", "-b", "main"][..],
        &["config", "user.name", "Tauminus test"],
        &["config", "user.email", "tauminus@example.test"],
        &["config", "commit.gpgSign", "false"],
        &["commit", "--allow-empty", "-m", "base"],
        &["switch", "-c", "topic"],
    ] {
        run_test_git(&root, args);
    }
    let id = git_test_project(&app, &root);
    let draft = |base: &str| {
        call(
            &app,
            "git_pull_request_text",
            json!({"projectId":id,"base":base}),
        )
    };
    assert!(draft("main").is_err());
    std::fs::write(root.join("included.txt"), "new line\n").unwrap();
    run_test_git(&root, &["add", "included.txt"]);
    run_test_git(&root, &["commit", "-m", "add included"]);
    run_test_git(&root, &["switch", "main"]);
    std::fs::write(root.join("base-only.txt"), "unrelated\n").unwrap();
    run_test_git(&root, &["add", "base-only.txt"]);
    run_test_git(&root, &["commit", "-m", "advance base"]);
    run_test_git(&root, &["switch", "topic"]);
    std::fs::write(root.join("staged-only.txt"), "private\n").unwrap();
    run_test_git(&root, &["add", "staged-only.txt"]);
    let before = run_test_git(&root, &["status", "--porcelain"]);
    let result = draft("main").unwrap();
    let text = result.as_str().unwrap();
    assert!(text.contains("included.txt  (+1, -0)"));
    assert!(
        !text.contains("staged-only") && !text.contains("base-only") && !text.contains("private")
    );
    run_test_git(&root, &["update-ref", "refs/remotes/origin/main", "main"]);
    run_test_git(&root, &["pack-refs", "--all", "--prune"]);
    let remote = draft("refs/remotes/origin/main").unwrap();
    let remote = remote.as_str().unwrap();
    assert!(remote.contains("Base: refs/remotes/origin/main"));
    assert!(remote.contains("included.txt  (+1, -0)"));
    assert!(!remote.contains("staged-only") && !remote.contains("base-only"));
    assert!(draft("main~1").is_err());
    assert!(draft("missing").is_err());
    assert_eq!(before, run_test_git(&root, &["status", "--porcelain"]));
    run_test_git(&root, &["checkout", "--detach"]);
    assert!(draft("main").is_err());
}

fn git_test_review(root: &std::path::Path) -> Value {
    let raw = run_test_git(
        root,
        &[
            "status",
            "--porcelain=v2",
            "-z",
            "--branch",
            "--untracked-files=no",
        ],
    );
    let status = tauminus_domain::git_status::parse_status(&raw, false).unwrap();
    json!(crate::git::GitBranchView::from(status.branch))
}

pub(crate) fn run_test_git(root: &std::path::Path, args: &[&str]) -> Vec<u8> {
    let result = tauri::async_runtime::block_on(async {
        tokio::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .await
            .unwrap()
    });
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    result.stdout
}

fn git_test_project(app: &App<tauri::test::MockRuntime>, root: &std::path::Path) -> String {
    std::fs::create_dir_all(root).unwrap();
    call(
        app,
        "project_add",
        json!({ "input": {
            "host": null, "path": root.to_string_lossy(), "name": "demo", "origin": "manual"
        }}),
    )
    .unwrap()["added"]["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[test]
fn agent_upload_rejects_a_saved_windows_project_before_opening_the_picker() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let calls = Arc::new(AtomicUsize::new(0));
    let opens = Arc::clone(&calls);
    let picker: crate::inspector::AgentUploadPicker<tauri::test::MockRuntime> =
        Box::new(move |_| {
            opens.fetch_add(1, Ordering::SeqCst);
            None
        });
    let (app, _scratch) = app_with_builder(
        "agent-upload-windows-picker",
        |config| {
            std::fs::create_dir_all(config).unwrap();
            std::fs::write(
                config.join("projects.json"),
                json!({"version": 1, "projects": [{
                    "id": "reports", "host": "windows", "path": r"C:\work\reports",
                    "name": "Reports", "origin": {"kind": "manual"}, "order": 0
                }]})
                .to_string(),
            )
            .unwrap();
        },
        mock_builder().manage(picker),
    );
    let error = call(
        &app,
        "agent_upload_file",
        json!({"projectId": "reports", "host": "windows"}),
    )
    .unwrap_err();
    assert_eq!(
        error["message"],
        "The host temporary folder is unavailable."
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        call(&app, "transfers_status", json!({})).unwrap(),
        json!([])
    );
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
)]
fn agent_upload_ipc_picks_natively_and_keeps_the_source_path_private() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    const PRIVATE_PARENT: &str = "private-opens-source-directory";
    const PAYLOAD: &str = "fixture-228-selected-file-contents";
    const MASTER: &str = "fixture-228-upload-master";
    const PASSWORD: &str = r"fixture-228\upload-password";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, PRIVATE_PARENT, PAYLOAD]);
    if canaries.checked_child(agent_upload_ipc_picks_natively_and_keeps_the_source_path_private) {
        return;
    }
    let selected = Arc::new(std::sync::OnceLock::<std::path::PathBuf>::new());
    let opens = Arc::new(AtomicUsize::new(0));
    let picker: crate::inspector::AgentUploadPicker<tauri::test::MockRuntime> = {
        let selected = Arc::clone(&selected);
        let opens = Arc::clone(&opens);
        Box::new(move |_| {
            opens.fetch_add(1, Ordering::SeqCst);
            Some(selected.get().unwrap().clone().into())
        })
    };
    let (app, scratch) =
        app_with_builder("agent-upload-picker", |_| {}, mock_builder().manage(picker));
    app.manage(canaries);
    save_password_identity(&app, MASTER, PASSWORD);
    let project = git_test_project(&app, &scratch.0.join("project"));
    let private = scratch.0.join(PRIVATE_PARENT);
    std::fs::create_dir(&private).unwrap();
    let source = private.join("flight plan.txt");
    std::fs::write(&source, PAYLOAD).unwrap();
    selected.set(source.clone()).unwrap();
    let request = json!({ "projectId": project, "host": null });
    assert!(!request.to_string().contains(PRIVATE_PARENT));
    let reply = call(&app, "agent_upload_file", request.clone()).unwrap();
    assert_eq!(opens.load(Ordering::SeqCst), 1);
    assert!(!reply.to_string().contains(PRIVATE_PARENT));
    let id = reply[0].as_u64().unwrap();
    let path = std::path::Path::new(reply[1].as_str().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let rows = call(&app, "transfers_status", json!({})).unwrap();
        assert!(!rows.to_string().contains(PRIVATE_PARENT));
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(row["destination"], reply[1]);
        assert_eq!(row["source"], "flight_plan.txt");
        match row["status"]["kind"].as_str().unwrap() {
            "completed" => break,
            "queued" | "transferring" => assert!(Instant::now() < deadline, "{row}"),
            _ => panic!("{row}"),
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        std::fs::read(path).unwrap() == PAYLOAD.as_bytes(),
        "the selected file did not arrive intact"
    );
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(path.parent().unwrap()).unwrap();
    std::fs::remove_file(source).unwrap();
    let error = call(&app, "agent_upload_file", request).unwrap_err();
    assert_eq!(opens.load(Ordering::SeqCst), 2);
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("flight plan.txt")
    );
    assert!(!error.to_string().contains(PRIVATE_PARENT));
}

pub(crate) fn init_test_git(root: &std::path::Path) {
    std::fs::create_dir_all(root).unwrap();
    run_test_git(root, &["init", "--quiet", "-b", "main"]);
    configure_test_git(root);
}

fn configure_test_git(root: &std::path::Path) {
    for args in [
        &["config", "user.name", "Tauminus test"],
        &["config", "user.email", "tauminus@example.test"],
        &["config", "commit.gpgSign", "false"],
    ] {
        run_test_git(root, args);
    }
}

pub(crate) fn orchestration_test_project(
    app: &App<tauri::test::MockRuntime>,
    scratch: &Scratch,
) -> Value {
    let root = scratch.0.join("project");
    init_test_git(&root);
    run_test_git(
        &root,
        &[
            "config",
            "--local",
            "--add",
            "tauminus.worktreeSetup",
            orchestration_test_setup(),
        ],
    );
    call(app, "project_add", json!({"input":{"path":root}})).unwrap()["added"].clone()
}

pub(crate) const fn orchestration_test_setup() -> &'static str {
    if cfg!(windows) {
        r#"["C:/Windows/System32/where.exe","git"]"#
    } else {
        r#"["/bin/echo","ready"]"#
    }
}

#[test]
fn git_ipc_compares_worktree_index_and_head_in_born_and_unborn_repos() {
    let (app, scratch) = app("git-diff-scopes");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let id = git_test_project(&app, &root);
    let write = |text| std::fs::write(root.join("file"), text).unwrap();
    let compare = |scope, expected: &[(&str, &str)]| {
        let value = call(
            &app,
            "git_diff",
            json!({ "projectId": id, "path": "file", "scope": scope }),
        )
        .unwrap();
        if expected.is_empty() {
            assert_eq!(value["content"]["kind"], "empty", "{scope}");
            return;
        }
        let lines: Vec<_> = value["content"]["hunks"][0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| {
                (
                    line["kind"].as_str().unwrap(),
                    line["text"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(lines, expected, "{scope}");
    };

    write("staged\n");
    run_test_git(&root, &["add", "file"]);
    write("worktree\n");
    compare("head", &[("addition", "worktree")]);
    compare("staged", &[("addition", "staged")]);
    compare(
        "unstaged",
        &[("deletion", "staged"), ("addition", "worktree")],
    );

    std::fs::remove_file(root.join("file")).unwrap();
    compare("head", &[]);
    compare("staged", &[("addition", "staged")]);
    compare("unstaged", &[("deletion", "staged")]);
    write("staged\n");
    run_test_git(&root, &["commit", "-qm", "initial"]);

    run_test_git(&root, &["rm", "--cached", "file"]);
    write("recreated\n");
    compare("head", &[("deletion", "staged"), ("addition", "recreated")]);
    compare("staged", &[("deletion", "staged")]);
    compare("unstaged", &[("addition", "recreated")]);

    run_test_git(&root, &["add", "file"]);
    write("staged\n");
    compare("head", &[]);
    compare(
        "staged",
        &[("deletion", "staged"), ("addition", "recreated")],
    );
    compare(
        "unstaged",
        &[("deletion", "recreated"), ("addition", "staged")],
    );
}

#[test]
fn git_ipc_conflict_diff_depends_on_scope() {
    let (app, scratch) = app("git-conflict-diff");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let file = root.join("c.txt");
    std::fs::write(&file, "base\n").unwrap();
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "base"]);
    run_test_git(&root, &["branch", "main-side"]);
    run_test_git(&root, &["checkout", "-qb", "other-side"]);
    std::fs::write(&file, "other\n").unwrap();
    run_test_git(&root, &["commit", "-qam", "other"]);
    run_test_git(&root, &["checkout", "-q", "main-side"]);
    std::fs::write(&file, "main\n").unwrap();
    run_test_git(&root, &["commit", "-qam", "main"]);
    let merge = std::process::Command::new("git")
        .current_dir(&root)
        .args(["merge", "other-side"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert_eq!(merge.code(), Some(1));
    let id = git_test_project(&app, &root);
    for (scope, kind) in [
        ("head", "patch"),
        ("staged", "conflicted"),
        ("unstaged", "conflicted"),
    ] {
        let diff = call(
            &app,
            "git_diff",
            json!({ "projectId": id, "path": "c.txt", "scope": scope }),
        )
        .unwrap();
        assert_eq!(diff["content"]["kind"], kind);
        if scope == "head" {
            assert!(diff["content"].to_string().contains("<<<<<<< HEAD"));
        }
    }
}

#[test]
fn git_ipc_diffs_rewritten_rename_and_recreated_source() {
    let (app, scratch) = app("git-renamed-diffs");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    std::fs::write(root.join("r1.txt"), "original\n".repeat(30)).unwrap();
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "base"]);
    run_test_git(&root, &["mv", "r1.txt", "r2.txt"]);
    std::fs::write(root.join("r2.txt"), "different\n").unwrap();
    let id = git_test_project(&app, &root);
    let diff = |path, scope| {
        call(
            &app,
            "git_diff",
            json!({ "projectId": id, "path": path, "scope": scope }),
        )
        .unwrap()
    };
    let head = diff("r2.txt", "head");
    assert_eq!(head["content"]["kind"], "patch");
    assert_eq!(head["origPath"], "r1.txt");
    assert_eq!(head["content"]["stats"]["deletions"], 30);
    assert_eq!(head["content"]["stats"]["additions"], 1);
    let lines = head["content"]["hunks"][0]["lines"].as_array().unwrap();
    assert!(
        lines
            .iter()
            .any(|line| line["kind"] == "deletion" && line["text"] == "original")
    );
    assert!(
        lines
            .iter()
            .any(|line| line["kind"] == "addition" && line["text"] == "different")
    );
    assert_eq!(diff("r2.txt", "staged")["origPath"], "r1.txt");
    assert_eq!(
        diff("r2.txt", "unstaged")["content"]["stats"]["deletions"],
        30
    );
    std::fs::write(root.join("r2.txt"), "original\n".repeat(30)).unwrap();
    std::fs::write(root.join("r1.txt"), "recreated\n").unwrap();
    let head = diff("r1.txt", "head");
    assert_eq!(head["content"]["stats"]["deletions"], 30);
    assert_eq!(head["content"]["stats"]["additions"], 1);
    assert_eq!(
        diff("r1.txt", "staged")["content"]["stats"]["deletions"],
        30
    );
    assert_eq!(
        diff("r1.txt", "unstaged")["content"]["stats"]["additions"],
        1
    );
    let policy = root.join(".git/info/attributes");
    std::fs::write(policy, "r1.txt eol=lf\n").unwrap();
    let error = call(
        &app,
        "git_diff",
        json!({ "projectId": id, "path": "r1.txt", "scope": "head" }),
    )
    .unwrap_err();
    assert_eq!(error["code"], "unavailable");
}

#[test]
fn git_ipc_rejects_directory_operands_and_stages_a_large_selection_atomically() {
    let (app, scratch) = app("git-atomic-index");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let id = git_test_project(&app, &root);
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::create_dir(root.join("empty")).unwrap();
    for path in ["sub/a.txt", "sub/b.txt", "unrelated"] {
        std::fs::write(root.join(path), "baseline\n").unwrap();
    }
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "baseline"]);
    for path in ["sub/a.txt", "sub/b.txt", "unrelated"] {
        std::fs::write(root.join(path), "modified\n").unwrap();
    }
    run_test_git(&root, &["add", "unrelated"]);
    let before = run_test_git(&root, &["ls-files", "--stage"]);
    for command in ["git_stage", "git_unstage", "git_diff"] {
        let error = call(
            &app,
            command,
            json!({ "projectId": id, "review": git_test_review(&root), "paths": ["sub"], "path": "sub" }),
        )
        .unwrap_err();
        assert_eq!(error["code"], "invalid_argument", "{command}");
    }
    let empty = call(
        &app,
        "git_stage",
        json!({ "projectId": id, "review": git_test_review(&root), "paths": ["empty"] }),
    )
    .unwrap_err();
    assert_eq!(empty["code"], "invalid_argument");
    assert_eq!(run_test_git(&root, &["ls-files", "--stage"]), before);

    let paths: Vec<_> = (0..150).map(|n| format!("file-{n:03}")).collect();
    for path in &paths[..149] {
        std::fs::write(root.join(path), "new\n").unwrap();
    }
    assert!(
        call(
            &app,
            "git_stage",
            json!({ "projectId": id, "review": git_test_review(&root), "paths": paths })
        )
        .is_err()
    );
    assert_eq!(run_test_git(&root, &["ls-files", "--stage"]), before);
    std::fs::write(root.join(&paths[149]), "new\n").unwrap();
    call(
        &app,
        "git_stage",
        json!({ "projectId": id, "review": git_test_review(&root), "paths": paths }),
    )
    .unwrap();
    let staged = run_test_git(&root, &["diff", "--cached", "--name-only", "-z"]);
    assert_eq!(
        staged
            .split(|&byte| byte == 0)
            .filter(|path| !path.is_empty())
            .count(),
        151
    );
}

#[test]
fn git_ipc_worktree_rename_after_refresh_stages_and_unstages_both_sides() {
    let (app, scratch) = app("git-worktree-rename");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let id = git_test_project(&app, &root);
    for path in ["original.txt", "unrelated"] {
        std::fs::write(root.join(path), "baseline contents\n").unwrap();
    }
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "baseline"]);
    call(
        &app,
        "git_status",
        json!({ "projectId": id, "trigger": "manual" }),
    )
    .unwrap();
    std::fs::rename(root.join("original.txt"), root.join("renamed.txt")).unwrap();
    run_test_git(&root, &["add", "-N", "renamed.txt"]);
    std::fs::write(root.join("unrelated"), "changed\n").unwrap();
    run_test_git(&root, &["add", "unrelated"]);

    let result = call(
        &app,
        "git_diff",
        json!({ "projectId": id, "path": "renamed.txt" }),
    )
    .unwrap();
    assert_eq!(result["origPath"], "original.txt");
    let status = call(
        &app,
        "git_status",
        json!({ "projectId": id, "trigger": "manual" }),
    )
    .unwrap();
    assert!(status["entries"].as_array().unwrap().iter().any(|entry| {
        entry["path"] == "renamed.txt"
            && entry["origPath"] == "original.txt"
            && entry["staged"] == false
            && entry["exactPath"] == true
    }));
    call(
        &app,
        "git_stage",
        json!({ "projectId": id, "review": git_test_review(&root), "paths": ["renamed.txt"] }),
    )
    .unwrap();
    assert_eq!(
        run_test_git(&root, &["diff", "--cached", "--name-status", "-M"]),
        b"R100\toriginal.txt\trenamed.txt\nM\tunrelated\n",
    );
    call(
        &app,
        "git_unstage",
        json!({ "projectId": id, "review": git_test_review(&root), "paths": ["renamed.txt"] }),
    )
    .unwrap();
    assert_eq!(
        run_test_git(&root, &["diff", "--cached", "--name-status"]),
        b"M\tunrelated\n"
    );
}

#[test]
fn git_ipc_linked_worktree_refuses_pending_merge_and_resumes_normal_commands_after_abort() {
    let (app, scratch) = app("git-linked-merge");
    let root = scratch.0.join("repo");
    let linked = scratch.0.join("linked");
    init_test_git(&root);
    std::fs::write(root.join("base"), "baseline\n").unwrap();
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "baseline"]);
    run_test_git(
        &root,
        &["worktree", "add", "-qb", "linked", linked.to_str().unwrap()],
    );
    run_test_git(&root, &["switch", "-qc", "side"]);
    std::fs::write(root.join("side"), "side\n").unwrap();
    run_test_git(&root, &["add", "side"]);
    run_test_git(&root, &["commit", "-qm", "side"]);
    for root in [&root, &linked] {
        if *root != linked {
            run_test_git(root, &["switch", "main"]);
        }
        let id = git_test_project(&app, root);
        run_test_git(root, &["merge", "--no-commit", "--no-ff", "side"]);
        let head = run_test_git(root, &["rev-parse", "HEAD", "MERGE_HEAD"]);
        let index = run_test_git(root, &["ls-files", "--stage"]);
        let error = call(
            &app,
            "git_commit",
            json!({ "projectId": id, "review": git_test_review(root), "message": "ordinary" }),
        )
        .unwrap_err();
        assert_eq!(error["code"], "not_allowed");
        assert_eq!(error["message"], "Git merge is in progress");
        assert_eq!(
            run_test_git(root, &["rev-parse", "HEAD", "MERGE_HEAD"]),
            head
        );
        assert_eq!(run_test_git(root, &["ls-files", "--stage"]), index);
        run_test_git(root, &["merge", "--abort"]);
        std::fs::write(root.join("base"), "updated\n").unwrap();
        let status = call(
            &app,
            "git_status",
            json!({ "projectId": id, "trigger": "manual" }),
        )
        .unwrap();
        assert!(
            status["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["path"] == "base")
        );
        assert_eq!(
            call(&app, "git_diff", json!({ "projectId": id, "path": "base" })).unwrap()["content"]
                ["kind"],
            "patch"
        );
        call(
            &app,
            "git_stage",
            json!({ "projectId": id, "review": git_test_review(root), "paths": ["base"] }),
        )
        .unwrap();
        call(
            &app,
            "git_unstage",
            json!({ "projectId": id, "review": git_test_review(root), "paths": ["base"] }),
        )
        .unwrap();
        call(
            &app,
            "git_stage",
            json!({ "projectId": id, "review": git_test_review(root), "paths": ["base"] }),
        )
        .unwrap();
        call(
            &app,
            "git_commit",
            json!({ "projectId": id, "review": git_test_review(root), "message": "ordinary" }),
        )
        .unwrap();
    }
}

#[cfg(unix)]
#[test]
fn git_ipc_retargets_a_symlink_without_reusing_a_cached_checkout() {
    let (app, scratch) = app("git-retarget");
    let first = scratch.0.join("first");
    let second = scratch.0.join("second");
    let alias = scratch.0.join("alias");
    for root in [&first, &second] {
        init_test_git(root);
        std::fs::write(
            root.join("file"),
            root.file_name().unwrap().as_encoded_bytes(),
        )
        .unwrap();
    }
    std::os::unix::fs::symlink(&first, &alias).unwrap();
    let id = git_test_project(&app, &alias);
    let refresh = || {
        call(
            &app,
            "git_status",
            json!({ "projectId": id, "trigger": "manual" }),
        )
        .unwrap()
    };
    assert!(refresh()["repoRoot"].as_str().unwrap().ends_with("/first"));
    std::fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&second, &alias).unwrap();
    call(
        &app,
        "git_stage",
        json!({ "projectId": id, "review": git_test_review(&alias), "paths": ["file"] }),
    )
    .unwrap();
    assert!(refresh()["repoRoot"].as_str().unwrap().ends_with("/second"));
    assert_eq!(run_test_git(&first, &["ls-files"]), b"");
    assert_eq!(run_test_git(&second, &["ls-files"]), b"file\n");
}

#[cfg(unix)]
#[test]
fn git_ipc_distinguishes_lossy_names_and_stages_only_the_exact_literal_path() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt as _;

    let (app, scratch) = app("git-path-exactness");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let id = git_test_project(&app, &root);
    let lossy = "bad\u{fffd}.txt";
    // macOS keeps no such name; the literal paths are still checked there.
    let kept = write_non_utf8(&root.join(OsStr::from_bytes(b"bad\xff.txt")), b"lossy\n");
    for path in [
        lossy,
        ":(top)a*.txt",
        "a1.txt",
        "C:notes.txt",
        "dir\\file.txt",
        "\\lead.txt",
    ] {
        std::fs::write(root.join(path), "valid\n").unwrap();
    }
    let status = call(
        &app,
        "git_status",
        json!({ "projectId": id, "trigger": "manual" }),
    )
    .unwrap();
    let mut flags: Vec<_> = status["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|entry| entry["path"] == lossy)
        .map(|entry| entry["exactPath"].as_bool().unwrap())
        .collect();
    flags.sort_unstable();
    assert_eq!(flags, if kept { &[false, true][..] } else { &[true] });
    if write_non_utf8(
        &root.join(OsStr::from_bytes(b"only\xff.txt")),
        b"lossy only\n",
    ) {
        let invalid = call(
            &app,
            "git_stage",
            json!({ "projectId": id, "review": git_test_review(&root), "paths": ["only\u{fffd}.txt"] }),
        )
        .unwrap_err();
        assert_eq!(invalid["code"], "invalid_argument");
    }
    call(&app, "git_stage", json!({ "projectId": id, "review": git_test_review(&root), "paths": [lossy, ":(top)a*.txt", "C:notes.txt", "dir\\file.txt", "\\lead.txt"] })).unwrap();
    assert_eq!(
        run_test_git(&root, &["ls-files", "-z"]),
        format!(":(top)a*.txt\0C:notes.txt\0\\lead.txt\0{lossy}\0dir\\file.txt\0").as_bytes(),
    );
}

#[test]
fn git_ipc_passive_reads_neutralize_filters_and_reject_unsafe_config_names() {
    let (app, scratch) = app("git-filter");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    for path in ["test.txt", "test.md", "plain.rs"] {
        std::fs::write(root.join(path), "baseline\n").unwrap();
    }
    std::fs::write(
        root.join(".gitattributes"),
        "*.txt filter=probe\n*.md filter=My.Filter\n",
    )
    .unwrap();
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "baseline"]);
    for (key, value) in [
        ("filter.probe.clean", "echo ran > clean-marker; cat"),
        ("filter.probe.process", "echo ran > process-marker; exit 1"),
        ("filter.probe.required", "true"),
        ("filter.My.Filter.process", "false"),
        ("filter.My.Filter.required", "true"),
    ] {
        run_test_git(&root, &["config", key, value]);
    }
    std::fs::write(root.join("test.txt"), "modified\n").unwrap();
    std::fs::write(root.join("plain.rs"), "unfiltered\n").unwrap();
    std::fs::write(
        root.join("test.md"),
        "long line of new text\n".repeat(100_000),
    )
    .unwrap();
    let id = git_test_project(&app, &root);
    let refresh = || {
        call(
            &app,
            "git_status",
            json!({ "projectId": id, "trigger": "manual" }),
        )
    };
    let error = refresh().unwrap_err();
    assert_eq!(error["code"], "unavailable");
    assert!(error["message"].as_str().unwrap().contains("clean filters"));
    let diff = |path| call(&app, "git_diff", json!({ "projectId": id, "path": path }));
    for path in ["test.txt", "test.md"] {
        assert_eq!(diff(path).unwrap_err()["code"], "unavailable");
    }
    assert_eq!(
        diff("plain.rs").unwrap()["content"]["hunks"][0]["lines"][1]["text"],
        "unfiltered"
    );
    let staged = call(
        &app,
        "git_diff",
        json!({ "projectId": id, "path": "test.txt", "scope": "staged" }),
    )
    .unwrap();
    assert_eq!(staged["content"]["kind"], "empty");
    assert!(!root.join("clean-marker").exists());
    assert!(!root.join("process-marker").exists());

    for name in ["probe", "My.Filter"] {
        run_test_git(
            &root,
            &["config", "--remove-section", &format!("filter.{name}")],
        );
    }
    assert_eq!(diff("test.md").unwrap()["content"]["kind"], "tooLarge");

    let attributes = root.join(".git/info/attributes");
    std::fs::create_dir_all(attributes.parent().unwrap()).unwrap();
    std::fs::write(&attributes, "*.txt filter=probe\n").unwrap();
    assert_eq!(refresh().unwrap_err()["code"], "unavailable");
    std::fs::write(&attributes, "# no active rules\n").unwrap();
    assert!(refresh().is_ok());
    std::fs::remove_file(attributes).unwrap();

    run_test_git(&root, &["config", "filter.invalid=name.clean", "false"]);
    assert_eq!(refresh().unwrap_err()["code"], "unavailable");
    run_test_git(
        &root,
        &["config", "--remove-section", "filter.invalid=name"],
    );
    run_test_git(&root, &["config", "core.worktree", root.to_str().unwrap()]);
    assert_eq!(refresh().unwrap_err()["code"], "unavailable");
}

#[test]
fn git_ipc_preserves_binary_attributes_from_head_and_info() {
    let (app, scratch) = app("git-binary-attributes");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    std::fs::write(root.join(".gitattributes"), "tracked.dat -diff\n").unwrap();
    for path in ["tracked.dat", "local.dat", "other.dat"] {
        std::fs::write(root.join(path), "before\n").unwrap();
    }
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "base"]);
    for path in ["tracked.dat", "local.dat", "other.dat"] {
        std::fs::write(root.join(path), "after\n").unwrap();
    }
    let project = git_test_project(&app, &root);
    let diff = |path| {
        call(
            &app,
            "git_diff",
            json!({ "projectId": project, "path": path }),
        )
    };
    std::fs::write(root.join(".git/info/attributes"), "local.dat -diff\n").unwrap();
    for path in ["tracked.dat", "local.dat"] {
        let diff = diff(path).unwrap();
        assert_eq!(diff["content"]["kind"], "binary");
        assert_eq!(diff["content"]["stats"]["binary"], true);
    }
    assert_eq!(diff("other.dat").unwrap()["content"]["kind"], "patch");
    std::fs::write(root.join(".gitattributes"), "*.dat -diff\n").unwrap();
    assert_eq!(diff("other.dat").unwrap_err()["code"], "unavailable");
    assert_eq!(diff(".gitattributes").unwrap()["content"]["kind"], "patch");
}

#[test]
fn git_ipc_refuses_diff_masked_by_ignored_root_or_nested_gitattributes() {
    let (app, scratch) = app("git-ignored-attributes");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::write(
        root.join(".gitignore"),
        "/.gitattributes\n/sub/.gitattributes\n",
    )
    .unwrap();
    let paths = ["root.dat", "sub/nested.dat", "plain.txt"];
    for path in paths {
        std::fs::write(root.join(path), "before\n").unwrap();
    }
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "base"]);
    std::fs::write(root.join(".gitattributes"), "*.dat binary\n").unwrap();
    std::fs::write(root.join("sub/.gitattributes"), "nested.dat -diff\n").unwrap();
    for path in paths {
        std::fs::write(root.join(path), "after\n").unwrap();
    }
    let status = run_test_git(&root, &["status", "--porcelain=v2"]);
    assert!(
        !String::from_utf8(status)
            .unwrap()
            .contains(".gitattributes")
    );
    let project = git_test_project(&app, &root);
    let diff = |path| {
        call(
            &app,
            "git_diff",
            json!({ "projectId": project, "path": path }),
        )
    };
    assert_eq!(diff("root.dat").unwrap_err()["code"], "unavailable");
    std::fs::write(root.join(".gitattributes"), "# comment only\n").unwrap();
    assert_eq!(diff("sub/nested.dat").unwrap_err()["code"], "unavailable");
    assert_eq!(diff("plain.txt").unwrap()["content"]["kind"], "patch");
}

#[test]
fn git_ipc_reports_git_without_the_required_safe_attribute_option() {
    use tauminus_app::ports::{
        BoundHostExec, BoxFuture, ExecError, ExecOutput, ExecRequest, HostExec,
    };
    use tauminus_domain::HostRef;
    struct OldGit;
    impl HostExec for OldGit {
        fn run<'a>(
            &'a self,
            _: &'a HostRef,
            _: ExecRequest,
        ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
            unreachable!("Git uses the bound adapter")
        }
        fn bind<'a>(
            &'a self,
            _: &'a HostRef,
            _: bool,
        ) -> BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
            Box::pin(async { Ok(Arc::new(OldGit) as Arc<dyn BoundHostExec>) })
        }
    }
    impl BoundHostExec for OldGit {
        fn run_cancellable(
            &self,
            request: ExecRequest,
            _: Option<tokio::sync::watch::Receiver<bool>>,
        ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
            Box::pin(async move {
                let (code, stdout) = match request.argv.last().map(String::as_str) {
                    Some("config.worktree") => {
                        let root = request
                            .argv
                            .windows(2)
                            .find(|pair| pair[0] == "-C")
                            .unwrap()[1]
                            .replace('\\', "/");
                        (
                            0,
                            format!(
                                "{root}\n{root}/.git\nsha1\ntrue\n{root}/.git/info/attributes\n{root}/.git/config\n{root}/.git/config.worktree\n"
                            ),
                        )
                    }
                    Some("--is-inside-work-tree") => (129, String::new()),
                    Some("--version") => (0, "git version 2.39.5\n".into()),
                    _ => panic!("unexpected Git command: {:?}", request.argv),
                };
                Ok(ExecOutput {
                    post_pin_error: None,
                    code: Some(code),
                    stdout: stdout.into_bytes(),
                    stderr: Vec::new(),
                    truncated: false,
                    stopped_at_cap: false,
                })
            })
        }
    }

    let builder = mock_builder().manage(Arc::new(tauminus_app::GitChanges::new(Arc::new(OldGit))));
    let (app, scratch) = app_with_builder("git-old-version", |_| {}, builder);
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let project = git_test_project(&app, &root);
    let failure = call(
        &app,
        "git_status",
        json!({ "projectId": project, "trigger": "manual" }),
    )
    .unwrap_err();
    assert_eq!(failure["code"], "unavailable");
    assert!(failure.to_string().contains("Git 2.41"));
    assert!(failure.to_string().contains("2.39.5"));
}

#[test]
fn git_ipc_partial_clone_reads_do_not_fetch_missing_objects() {
    let (app, scratch) = app("git-partial-clone");
    let source = scratch.0.join("source");
    let clone = scratch.0.join("clone");
    init_test_git(&source);
    std::fs::write(source.join("file"), "stored only in the source\n").unwrap();
    run_test_git(&source, &["add", "."]);
    run_test_git(&source, &["commit", "-qm", "baseline"]);
    run_test_git(&source, &["config", "uploadpack.allowFilter", "true"]);
    let url = tauri::Url::from_file_path(&source).unwrap();
    run_test_git(
        &scratch.0,
        &[
            "clone",
            "--filter=blob:none",
            "--no-checkout",
            url.as_str(),
            clone.to_str().unwrap(),
        ],
    );
    let before = run_test_git(&clone, &["count-objects", "-v"]);
    assert!(String::from_utf8_lossy(&before).contains("in-pack: 2\n"));
    let id = git_test_project(&app, &clone);
    call(
        &app,
        "git_status",
        json!({ "projectId": id, "trigger": "manual" }),
    )
    .unwrap();
    let _diff = call(&app, "git_diff", json!({ "projectId": id, "path": "file" }));
    assert_eq!(run_test_git(&clone, &["count-objects", "-v"]), before);
}

#[test]
fn git_ipc_truncated_tracked_patch_includes_stats_for_all_hunks() {
    let (app, scratch) = app("git-diff-all-stats");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let id = git_test_project(&app, &root);
    let write = |line: &str| {
        let line = format!("{}\n", line.repeat(100));
        let text = line.repeat(12_000) + &"unchanged anchor\n".repeat(20) + &line.repeat(12_000);
        std::fs::write(root.join("file"), text).unwrap();
    };
    write("old");
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "baseline"]);
    write("new");
    let diff = call(&app, "git_diff", json!({ "projectId": id, "path": "file" })).unwrap();
    assert_eq!(
        diff["content"],
        json!({
            "kind": "tooLarge", "limitBytes": 2_097_152,
            "stats": {"additions": 24_000, "deletions": 24_000, "binary": false}
        })
    );
}

#[cfg(unix)]
#[test]
fn git_ipc_commit_drains_a_verbose_hook_before_observing_its_exit() {
    use std::os::unix::fs::PermissionsExt as _;

    let (app, scratch) = app("git-verbose-hook");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let id = git_test_project(&app, &root);
    let hook = root.join(".git/hooks/pre-commit");
    std::fs::write(
        &hook,
        "#!/bin/sh\nhead -c 65536 /dev/zero\nhead -c 32768 /dev/zero >&2\n",
    )
    .unwrap();
    std::fs::set_permissions(hook, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(root.join("file"), "contents\n").unwrap();
    run_test_git(&root, &["add", "."]);
    let commit = call(
        &app,
        "git_commit",
        json!({ "projectId": id, "review": git_test_review(&root), "message": "verbose hook" }),
    )
    .unwrap();
    assert_eq!(commit["summary"], "verbose hook");
    assert_eq!(
        run_test_git(&root, &["log", "-1", "--format=%s"]),
        b"verbose hook\n"
    );
}

#[test]
fn git_ipc_project_path_change_and_removal_forget_the_old_snapshot() {
    let (app, scratch) = app("git-forget");
    let first = scratch.0.join("first");
    let second = scratch.0.join("second");
    for root in [&first, &second] {
        init_test_git(root);
        std::fs::write(root.join(root.file_name().unwrap()), "contents\n").unwrap();
    }
    let id = git_test_project(&app, &first);
    let refresh = |id| {
        call(
            &app,
            "git_status",
            json!({ "projectId": id, "trigger": "manual" }),
        )
    };
    assert_eq!(refresh(&id).unwrap()["entries"][0]["path"], "first");
    call(
        &app,
        "project_set_path",
        json!({ "id": id, "path": second.to_str().unwrap() }),
    )
    .unwrap();
    assert_eq!(refresh(&id).unwrap()["entries"][0]["path"], "second");
    call(&app, "project_remove", json!({ "id": id })).unwrap();
    assert_eq!(refresh(&id).unwrap_err()["code"], "not_found");
}

#[test]
fn git_ipc_refuses_resolved_conflicts_until_their_operation_finishes() {
    let (app, scratch) = app("git-resolved-conflicts");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let id = git_test_project(&app, &root);
    let write = |line| std::fs::write(root.join("file"), line).unwrap();
    write("common\n");
    run_test_git(&root, &["add", "."]);
    run_test_git(&root, &["commit", "-qm", "baseline"]);
    run_test_git(&root, &["switch", "-qc", "side"]);
    write("side\n");
    run_test_git(&root, &["commit", "-qam", "side"]);
    run_test_git(&root, &["switch", "main"]);
    write("main\n");
    run_test_git(&root, &["commit", "-qam", "main"]);
    let commit = || {
        call(
            &app,
            "git_commit",
            json!({ "projectId": id, "review": git_test_review(&root), "message": "ordinary" }),
        )
        .unwrap_err()
    };

    for (op, reference) in [
        ("merge", "MERGE_HEAD"),
        ("cherry-pick", "CHERRY_PICK_HEAD"),
        ("revert", "REVERT_HEAD"),
        ("rebase", "REBASE_HEAD"),
    ] {
        let result = tauri::async_runtime::block_on(async {
            tokio::process::Command::new("git")
                .arg("-C")
                .arg(&root)
                .args([op, "side"])
                .output()
                .await
                .unwrap()
        });
        assert!(!result.status.success(), "{op}");
        let unresolved = commit();
        assert_eq!(
            unresolved["message"],
            "Git conflict resolution is in progress"
        );
        write("resolved\n");
        run_test_git(&root, &["add", "file"]);
        let head = run_test_git(&root, &["rev-parse", "HEAD", reference]);
        let index = run_test_git(&root, &["ls-files", "--stage"]);
        let error = commit();
        assert_eq!(error["code"], "not_allowed");
        assert_eq!(error["message"], format!("Git {op} is in progress"));
        assert_eq!(run_test_git(&root, &["rev-parse", "HEAD", reference]), head);
        assert_eq!(run_test_git(&root, &["ls-files", "--stage"]), index);
        run_test_git(&root, &[op, "--abort"]);
    }
}

/// A project on This computer whose `notes.txt` holds `one`, `two` with CRLF
/// endings, and the Inspector scope it is read in.
fn editor_project(
    name: &str,
    builder: tauri::Builder<tauri::test::MockRuntime>,
) -> (
    App<tauri::test::MockRuntime>,
    Scratch,
    std::path::PathBuf,
    String,
    Value,
) {
    let (app, dir) = app_with_builder(name, |_| {}, builder);
    let root = dir.0.join("project");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("notes.txt"), b"one\r\ntwo\r\n").unwrap();
    let added = call(
        &app,
        "project_add",
        json!({
            "input": {
                "host": null,
                "path": root.to_string_lossy(),
                "name": "notes",
                "origin": "manual"
            }
        }),
    )
    .unwrap();
    let project_id = added["added"]["id"].as_str().unwrap().to_owned();
    let context = call(
        &app,
        "inspector_context",
        json!({ "projectId": project_id }),
    )
    .unwrap();
    let resolved =
        crate::fs::resolve_scope(&app.state::<crate::projects::ProjectsState>(), &project_id)
            .unwrap()
            .root;
    let scope = json!({ "host": null, "root": resolved.as_str(), "context": context });
    (app, dir, root, project_id, scope)
}

#[test]
fn inspector_write_saves_in_the_scope_it_read_and_refuses_a_stale_one() {
    let canaries = SecretFlowCanaries(vec![FILE_MASTER, FILE_PASSWORD]);
    if canaries.checked_child(inspector_write_saves_in_the_scope_it_read_and_refuses_a_stale_one) {
        return;
    }
    let (app, _dir, root, project_id, scope) = editor_project("inspector-write", mock_builder());
    app.manage(canaries);
    save_password_identity(&app, FILE_MASTER, FILE_PASSWORD);
    let context = scope["context"].clone();
    let resolved = scope["root"].as_str().unwrap().to_owned();
    // What the read reported: its size and hash; no time, so only those count.
    let opened = json!({
        "kind": "baseline",
        "size": 10,
        "modified": null,
        "sha256": "6f4792b265fe72790b344fd3ef5294701d9d087bed9fce815c0f4bbad6d2ed87"
    });
    let meta = |scope: &Value| {
        json!({
            "projectId": project_id,
            "scope": scope,
            "path": "notes.txt",
            "encoding": "UTF-8",
            "bom": false,
            "lineEnding": "crlf",
            "expected": opened
        })
    };

    for stale in [
        json!({ "host": null, "root": "/changed", "context": context }),
        json!({ "host": "saved", "root": resolved.as_str(), "context": context }),
        json!({ "host": null, "root": resolved.as_str(), "context": "obsolete" }),
    ] {
        let error = call_raw_write(
            &app,
            "inspector_write",
            &meta(&stale),
            InvokeBody::Raw(b"lost".to_vec()),
        )
        .unwrap_err();
        assert_eq!(error["code"], "unavailable");
        assert!(error["message"].as_str().unwrap().contains("scope changed"));
        assert_eq!(
            std::fs::read(root.join("notes.txt")).unwrap(),
            b"one\r\ntwo\r\n"
        );
    }

    let written = call_raw_write(
        &app,
        "inspector_write",
        &meta(&scope),
        InvokeBody::Raw(b"one\ntwo\nthree\n".to_vec()),
    )
    .unwrap();
    assert_eq!(written["kind"], "saved", "{written}");
    assert_eq!(written["bytesWritten"], json!(17.0));
    assert_eq!(
        std::fs::read(root.join("notes.txt")).unwrap(),
        b"one\r\ntwo\r\nthree\r\n"
    );
    let json_body = call_raw_write(
        &app,
        "inspector_write",
        &meta(&scope),
        InvokeBody::Json(json!({ "text": "bad" })),
    )
    .unwrap_err();
    assert_eq!(json_body["code"], "invalid_argument");
}

#[test]
fn an_automatic_save_runs_on_a_prod_host_and_stops_once_the_host_is_removed() {
    let (app, _dir) = app_with_builder("auto-save-gate", |_| {}, mock_builder());
    let save = |host: Value| {
        let saved = call(&app, "host_save", json!({ "host": host })).unwrap();
        let label = host["label"].as_str().unwrap().to_owned();
        saved["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|h| h["label"] == label.as_str())
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let plain = save(json!({ "label": "plain", "address": "plain.internal" }));
    let web = save(json!({ "label": "web", "address": "web.internal", "tags": ["prod"] }));
    let gate = |id: &str| {
        crate::inspector::AutoSaveGate::new(
            app.handle().clone(),
            tauminus_domain::HostRef::Saved(tauminus_domain::HostId::parse(id).unwrap()),
        )
    };
    let check = |gate: &crate::inspector::AutoSaveGate<tauri::test::MockRuntime>| {
        tauri::async_runtime::block_on(tauminus_app::SaveGate::check(gate))
    };

    // A host tagged `prod` saves automatically as any other host does.
    assert_eq!(check(&gate(&web)), Ok(()));
    let local =
        crate::inspector::AutoSaveGate::new(app.handle().clone(), tauminus_domain::HostRef::Local);
    assert_eq!(check(&local), Ok(()));

    // Allowed at the first check; the host is removed before the second.
    let pending = gate(&plain);
    assert_eq!(check(&pending), Ok(()));
    assert_eq!(check(&pending), Ok(()), "an unchanged host passes again");
    // The last word, asked with nothing awaited, passes while the host is as
    // it was and refuses once its removal was published, though no check ran.
    let word = tauminus_app::SaveGate::admission(&pending);
    let late = tauminus_app::SaveGate::admission(&pending);
    assert_eq!(word(), Ok(()));
    let never_checked = gate(&plain);
    assert!(tauminus_app::SaveGate::admission(&never_checked)().is_err());
    assert_eq!(tauminus_app::SaveGate::admission(&local)(), Ok(()));
    call(&app, "host_delete", json!({ "id": plain })).unwrap();
    assert_eq!(
        late().unwrap_err(),
        "The host's policy changed during the save, so it did not finish. Save by hand"
    );
    assert_eq!(
        check(&pending).unwrap_err(),
        "The host's policy could not be read, so auto save did not run. Save by hand"
    );
}

#[test]
fn an_editor_save_meets_a_conflict_a_gone_file_and_save_as() {
    let (app, _dir, root, project_id, scope) =
        editor_project("inspector-save-checks", mock_builder());
    let opened = json!({
        "kind": "baseline",
        "size": 10,
        "modified": null,
        "sha256": "6f4792b265fe72790b344fd3ef5294701d9d087bed9fce815c0f4bbad6d2ed87"
    });
    let meta = |scope: &Value| {
        json!({
            "projectId": project_id,
            "scope": scope,
            "path": "notes.txt",
            "encoding": "UTF-8",
            "bom": false,
            "lineEnding": "crlf",
            "expected": opened
        })
    };
    let write = |meta: &Value, text: &[u8]| {
        call_raw_write(
            &app,
            "inspector_write",
            meta,
            InvokeBody::Raw(text.to_vec()),
        )
    };
    let written = write(&meta(&scope), b"one\ntwo\nthree\n").unwrap();

    // Against the opened baseline again, the file now differs: a conflict
    // that names what it holds, and nothing written.
    let conflict = write(&meta(&scope), b"mine\n").unwrap();
    assert_eq!(conflict["kind"], "conflict", "{conflict}");
    assert_eq!(conflict["observed"]["size"], json!(17.0));
    assert_eq!(conflict["observed"]["sha256"], written["sha256"]);
    assert_eq!(
        std::fs::read(root.join("notes.txt")).unwrap(),
        b"one\r\ntwo\r\nthree\r\n"
    );

    // Save as names a new file and never replaces one.
    let save_as = |path: &str, expected: Value| {
        let mut meta = meta(&scope);
        meta["path"] = json!(path);
        meta["expected"] = expected;
        meta
    };
    let copy = write(&save_as("copy.txt", Value::Null), b"copy\n").unwrap();
    assert_eq!(copy["kind"], "saved", "{copy}");
    assert_eq!(std::fs::read(root.join("copy.txt")).unwrap(), b"copy\r\n");
    let taken = write(&save_as("copy.txt", Value::Null), b"again\n").unwrap_err();
    assert_eq!(taken["code"], "already_exists", "{taken}");
    assert_eq!(std::fs::read(root.join("copy.txt")).unwrap(), b"copy\r\n");

    // A file deleted since: gone, not recreated, until Recreate asks.
    std::fs::remove_file(root.join("copy.txt")).unwrap();
    let copied = json!({
        "kind": "baseline",
        "size": copy["entry"]["size"],
        "modified": copy["entry"]["modified"],
        "sha256": copy["sha256"]
    });
    let gone = write(&save_as("copy.txt", copied), b"kept\n").unwrap();
    assert_eq!(gone["kind"], "gone", "{gone}");
    assert!(!root.join("copy.txt").exists());
    let recreated = write(
        &save_as("copy.txt", json!({ "kind": "missing" })),
        b"kept\n",
    )
    .unwrap();
    assert_eq!(recreated["kind"], "saved", "{recreated}");
    assert_eq!(std::fs::read(root.join("copy.txt")).unwrap(), b"kept\r\n");

    // This computer has no host policy: an automatic save runs.
    let baseline = |saved: &Value| {
        json!({
            "kind": "baseline",
            "size": saved["entry"]["size"],
            "modified": saved["entry"]["modified"],
            "sha256": saved["sha256"]
        })
    };
    let mut auto = save_as("copy.txt", baseline(&recreated));
    auto["auto"] = json!(true);
    let automatic = write(&auto, b"auto\n").unwrap();
    assert_eq!(automatic["kind"], "saved", "{automatic}");
    assert_eq!(std::fs::read(root.join("copy.txt")).unwrap(), b"auto\r\n");
}

#[test]
fn named_workspaces_round_trip_through_state_db() {
    let (app, _dir) = app("named-workspaces");
    let workspace = json!({
        "tabs": [{
            "id": "t1", "hostId": "removed", "projectId": "api", "kind": "agent", "title": "Watch",
            "tree": {"kind":"pane", "launch":{"kind":"session", "hostId":"removed",
                "instance":"tmux:21:100", "runtimeId":"$7", "witness":123.0, "detached":false}}
        }, {
            "id": "t2", "hostId": "removed", "projectId": "api", "kind": "preview", "title": "Web preview",
            "tree": {"kind":"pane", "launch":{"kind":"preview", "rule":"web"}}
        }],
        "activeTab":"t1", "selections":[{"projectId":"api","tabId":"t1"}]
    });
    call(&app, "workspace_save", json!({"workspace":workspace})).unwrap();
    call(
        &app,
        "workspace_named_save",
        json!({"name":"Review", "workspace":workspace}),
    )
    .unwrap();
    let list = call(&app, "workspace_named_list", json!({})).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["name"], "Review");
    let id = &list[0]["id"];
    let loaded = call(&app, "workspace_named_load", json!({"id":id})).unwrap();
    let copy = &loaded["workspace"];
    let tab = &copy["tabs"][0];
    assert_ne!(tab["id"], "t1");
    let mut session = workspace["tabs"][0]["tree"].clone();
    session["launch"]["conversation"] = Value::Null;
    assert_eq!(tab["tree"], session);
    assert_eq!(copy["tabs"][1]["tree"], workspace["tabs"][1]["tree"]);
    assert_eq!(copy["tabs"][1]["kind"], "preview");
    assert_eq!(tab["kind"], "agent");
    assert_eq!(tab["hostId"], "removed");
    assert_eq!(tab["projectId"], "api");
    assert_eq!(copy["activeTab"], tab["id"]);
    assert_eq!(copy["selections"][0]["tabId"], tab["id"]);
    assert_eq!(loaded["missingHosts"], json!(["removed"]));
    assert_eq!(
        call(&app, "workspace_load", json!({})).unwrap()["workspace"]["tabs"][0]["id"],
        "t1"
    );
    call(&app, "workspace_save", json!({"workspace":copy})).unwrap();
    call(&app, "workspace_named_delete", json!({"id":id})).unwrap();
    assert_eq!(
        call(&app, "workspace_named_list", json!({})).unwrap(),
        json!([])
    );
    assert_eq!(
        call(&app, "workspace_load", json!({})).unwrap()["workspace"],
        *copy
    );
    assert_eq!(
        call(&app, "workspace_named_load", json!({"id":id})).unwrap_err()["code"],
        "not_found"
    );
    assert!(call(&app, "workspace_named_delete", json!({"id":"current"})).is_err());
}

#[test]
fn named_workspace_name_and_count_limits_through_state_db() {
    let (app, _dir) = app("named-workspace-bounds");
    let empty = json!({"tabs":[]});
    let save = |name: &str| {
        call(
            &app,
            "workspace_named_save",
            json!({"name":name,"workspace":empty}),
        )
    };
    for name in ["", " ", "a\nb", &"x".repeat(65)] {
        assert_eq!(save(name).unwrap_err()["code"], "invalid_argument");
    }
    save("A").unwrap();
    save(&"界".repeat(64)).unwrap();
    assert_eq!(save("A").unwrap_err()["code"], "invalid_argument");
    for i in 2..50 {
        save(&format!("Workspace {i}")).unwrap();
    }
    let full = save("Workspace 51").unwrap_err();
    assert_eq!(full["code"], "limit_reached");
    assert!(full["message"].as_str().unwrap().contains("50"));
    call(&app, "workspace_save", json!({"workspace":empty})).unwrap();
    call(&app, "workspace_load", json!({})).unwrap();
    assert_eq!(
        call(&app, "workspace_named_list", json!({}))
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        50
    );
}

#[test]
fn host_metadata_omission_clear_and_favourite_edits_use_the_saved_record() {
    let (app, _dir) = app("host-metadata");
    let first = call(&app, "host_save", json!({"host":{"label":"Build","address":"one.test","notes":"line one\nline two","favourite":true}})).unwrap();
    let id = &first["hosts"][0]["id"];
    let edit =
        |input: Value| call(&app, "host_save", json!({"host":input})).unwrap()["hosts"][0].clone();
    let replaced = edit(json!({"id":id,"label":"Changed","address":"two.test","tags":["ci"]}));
    assert_eq!(replaced["notes"], "line one\nline two");
    assert_eq!(replaced["favourite"], true);
    let toggled = call(
        &app,
        "host_set_favourite",
        json!({"id":id,"favourite":false}),
    )
    .unwrap();
    let mut expected = replaced;
    expected["favourite"] = json!(false);
    assert_eq!(toggled["hosts"][0], expected);
    assert_eq!(
        edit(json!({"id":id,"label":"Changed","address":"two.test","notes":"","favourite":null}))["notes"],
        ""
    );
    assert!(
        call(
            &app,
            "host_set_favourite",
            json!({"id":"missing","favourite":true})
        )
        .is_err()
    );
}

#[test]
fn keys_page_ipc_exposes_only_public_metadata() {
    let (app, _dir) = app("keys-page-metadata");
    create_checked_vault(&app, "correct horse");
    call(
        &app,
        "identity_save",
        json!({"identity":{"name":"signing","password":"private-password","generate":"ed25519"}}),
    )
    .unwrap();
    let rows = call(&app, "identities_list", json!({})).unwrap();
    let row = rows[0].as_object().unwrap();
    let fields: std::collections::BTreeSet<_> = row.keys().map(String::as_str).collect();
    assert_eq!(
        fields,
        std::collections::BTreeSet::from([
            "id",
            "name",
            "user",
            "hasPassword",
            "hasKey",
            "publicKey",
            "certificateValidity",
            "sync",
            "deviceOnly",
            "references"
        ])
    );
    assert!(
        row["publicKey"]
            .as_str()
            .unwrap()
            .starts_with("ssh-ed25519 ")
    );
    assert_eq!(row["hasPassword"], true);
    assert_eq!(row["hasKey"], true);
    assert!(!rows.to_string().contains("private-password"));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one imported identity checked through every IPC command that shows it"
)]
fn imported_identity_exposes_only_public_metadata_over_ipc() {
    // A synthetic Ed25519 key encrypted with the fixture passphrase.
    const PRIVATE: &str = "-----BEGIN ENCRYPTED PRIVATE KEY-----
MIGjMF8GCSqGSIb3DQEFDTBSMDEGCSqGSIb3DQEFDDAkBBC+IzncHmKjSu3yHFxY
qKoAAgIIADAMBggqhkiG9w0CCQUAMB0GCWCGSAFlAwQBKgQQKWJX+wHJS6WFJ0qr
URLGmgRARkp9p966fJk84JHDqDXzNaIB+b7e+WEwm5GYGbLYB9RQw6A8VUiFifnO
JBsteC4ctdUiiHHujHHraMdiSrWNKA==
-----END ENCRYPTED PRIVATE KEY-----";
    const PUBLIC: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIDTxw/dPXDs9FLA1tJRe1h9U9nE2bND4rytNwO50DyHQ";
    const PASSPHRASE: &str = "fixture-228-import-passphrase";
    const MASTER: &str = "fixture-228-master";
    const REPLACEMENT: &str = "fixture-228-new-master";
    const WRONG: &str = "fixture-228-wrong-current";
    const GIT_TOKEN: &str = "fixture-228-project-origin-token";
    let canaries = SecretFlowCanaries(vec![
        MASTER,
        REPLACEMENT,
        WRONG,
        "fixture-228-password",
        "wrong-fixture-phrase",
        PASSPHRASE,
        GIT_TOKEN,
        "BEGIN ENCRYPTED PRIVATE KEY",
        PRIVATE.lines().nth(1).unwrap(),
    ]);
    if canaries.checked_child(imported_identity_exposes_only_public_metadata_over_ipc) {
        return;
    }
    let (app, dir) = app("imported-identity-metadata");
    app.manage(canaries);
    call(&app, "vault_create", json!({"password":MASTER})).unwrap();
    let save = |phrase: &str| {
        call(
            &app,
            "identity_save",
            json!({"identity":{
                "name":"imported", "user":"fixture-user", "password":"fixture-228-password",
                "privateKey":PRIVATE, "passphrase":phrase
            }}),
        )
    };
    let rejected = save("wrong-fixture-phrase").unwrap_err();
    assert_eq!(rejected["code"], "invalid_argument");
    let id = save(PASSPHRASE).unwrap();
    assert!(id.is_string());
    let rows = call(&app, "identities_list", json!({})).unwrap();
    assert_eq!(
        rows,
        json!([{
            "id":id, "name":"imported", "user":"fixture-user", "hasPassword":true,
            "hasKey":true, "publicKey":PUBLIC, "certificateValidity":null, "sync":false,
            "deviceOnly":false,
            "references":{"passwordRef":null,"privateKeyRef":null,"passphraseRef":null}
        }])
    );
    // Save the public reference and a device preference while the populated vault is open.
    call(
        &app,
        "settings_set",
        json!({"id":"connections.identity","value":{"text":id}}),
    )
    .unwrap();
    let host = json!({
        "label": "Canary host",
        "address": "fixture.invalid",
        "settings": {"identity": id}
    });
    let saved = call(&app, "host_save", json!({"host":host})).unwrap();
    assert_eq!(saved["hosts"][0]["settings"]["identity"], id);
    let hosts = call(&app, "hosts_list", json!({})).unwrap();
    assert_eq!(hosts["hosts"][0], saved["hosts"][0]);
    let sidebar = json!({"form":"rail","width":333});
    call(&app, "layout_save_sidebar", json!({"sidebar":sidebar})).unwrap();
    assert_eq!(call(&app, "layout_sidebar", json!({})).unwrap(), sidebar);
    let folder = dir.0.join("home").join(".").join("repo");
    let origin = format!("https://{GIT_TOKEN}@gitlab.com/acme/api.git");
    let added = add_project_in_repo(
        &app,
        &folder,
        "repo",
        &[&["remote", "add", "origin", &origin]],
    );
    let project = added["added"]["id"].as_str().unwrap();
    let listed = call(&app, "projects_list", json!({})).unwrap();
    let listed_project = listed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == project)
        .expect("saved project in list reply");
    let forge = call(&app, "project_forge", json!({"id":project})).unwrap();
    assert_eq!(
        forge,
        json!({"forge":"gitlab","owner":null,"reachable":true})
    );
    let recent = || call(&app, "history_recent_commands", json!({"host":""}));
    assert_eq!(recent().unwrap(), json!([]));
    let rotate = |current: &str| {
        call(
            &app,
            "vault_change_password",
            json!({"current":current,"next":REPLACEMENT}),
        )
    };
    assert_eq!(rotate(WRONG).unwrap_err()["code"], "wrong_password");
    let config = dir.0.join("config");
    let vault_path = config.join("vault.json");
    let before_rotation = std::fs::read(&vault_path).unwrap();
    assert_ne!(before_rotation, Vec::<u8>::new());
    let canaries = app.state::<SecretFlowCanaries>();
    canaries.check(vault_path.display(), &before_rotation);
    rotate(MASTER).unwrap();
    call(&app, "vault_lock", json!({})).unwrap();
    call(&app, "vault_unlock", json!({"password":REPLACEMENT})).unwrap();
    assert_eq!(call(&app, "identities_list", json!({})).unwrap(), rows);
    // The history receiver opens the database under the rotated vault before the file scan.
    assert_eq!(recent().unwrap(), json!([]));
    let mut files = std::collections::BTreeMap::new();
    let mut directories = vec![config.clone()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                directories.push(entry.path());
            } else if kind.is_file() {
                let path = entry.path();
                // Windows refuses to read a file another handle has locked, and
                // the app locks state.db.lock while it runs. Lock files hold no bytes.
                let bytes = if path.extension().is_some_and(|ext| ext == "lock") {
                    assert_eq!(entry.metadata().unwrap().len(), 0, "{}", path.display());
                    Vec::new()
                } else {
                    std::fs::read(&path).unwrap()
                };
                files.insert(path, bytes);
            }
        }
    }

    let document: Value = serde_json::from_slice(&files[&config.join("settings.json")]).unwrap();
    assert_eq!(document["app"]["connections.identity"], id);
    let projects: Value = serde_json::from_slice(&files[&config.join("projects.json")]).unwrap();
    let submitted_path = tauminus_domain::HostPath::parse_stored(folder.to_str().unwrap()).unwrap();
    for row in [&added["added"], listed_project, &projects["local"][0]] {
        assert_eq!(row["id"], project);
        assert_eq!(row["name"], "repo");
        assert_eq!(row["path"].as_str(), Some(submitted_path.as_str()));
    }
    assert_ne!(files[&config.join("vault.json")], Vec::<u8>::new());
    assert_ne!(files[&config.join("history.db")], Vec::<u8>::new());
    assert!(files[&config.join("state.db")].starts_with(b"SQLite format 3\0"));
    let contains =
        |bytes: &[u8], marker: &str| bytes.windows(marker.len()).any(|w| w == marker.as_bytes());
    // A committed layout can still live in the WAL.
    let stored_sidebar = format!(r#""sidebar":{sidebar}"#);
    assert!(
        ["state.db", "state.db-wal"]
            .iter()
            .filter_map(|name| files.get(&config.join(name)))
            .any(|bytes| contains(bytes, &stored_sidebar)),
        "saved sidebar missing from SQLite bytes"
    );
    for (path, bytes) in files {
        canaries.check(path.display(), &bytes);
    }

    call(&app, "vault_lock", json!({})).unwrap();
    assert_eq!(recent().unwrap_err()["code"], "vault_locked");
    drop(app);
}

#[test]
#[expect(clippy::too_many_lines, reason = "one takeover scenario, step by step")]
fn terminal_take_control_uses_the_displayed_session_and_grant_through_ipc() {
    use std::time::Duration;

    use tauminus_app::ports::{TerminalEvent, TerminalInput};
    use tauminus_app::{SessionError, SessionManager};
    use tauminus_domain::{SessionKind, SessionMeta, TerminalSize};

    let (app, _scratch, events) = status_subscriptions::app_with_events("terminal-take-control");
    let sessions = app.state::<Arc<SessionManager>>();
    let (grid_tx, grid_rx) = std::sync::mpsc::channel();
    let (id, stream, mut input) = tauri::async_runtime::block_on(async {
        attach_terminal(
            &sessions,
            SessionMeta::of(SessionKind::Ssh),
            tauri::ipc::Channel::new(move |body| {
                if let InvokeResponseBody::Json(grid) = body {
                    grid_tx
                        .send(serde_json::from_str::<Value>(&grid).unwrap())
                        .unwrap();
                }
                Ok(())
            }),
        )
    });
    let first = sessions.take_control(id).unwrap();
    let wide = TerminalSize::new(120, 40).unwrap();
    tauri::async_runtime::block_on(sessions.resize_from_peer(id, Some(&first), wide)).unwrap();
    assert_eq!(
        input.try_recv().unwrap().at_writer().unwrap().0,
        TerminalInput::Resize(wide)
    );
    stream.blocking_send(TerminalEvent::Resized(wide)).unwrap();
    assert_eq!(
        grid_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        json!({"cols":120, "rows":40})
    );
    let handle = id.get();
    assert_eq!(
        call(
            &app,
            "session_watch_control",
            json!({"id": handle, "onChange": "__CHANNEL__:78"})
        )
        .unwrap(),
        json!([false, 1, {"cols":120,"rows":40}])
    );
    let taller = TerminalSize::new(120, 45).unwrap();
    tauri::async_runtime::block_on(sessions.resize_from_peer(id, Some(&first), taller)).unwrap();
    assert_eq!(
        input.try_recv().unwrap().at_writer().unwrap().0,
        TerminalInput::Resize(taller)
    );
    stream
        .blocking_send(TerminalEvent::Resized(taller))
        .unwrap();
    assert_eq!(
        grid_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        json!({"cols":120, "rows":45})
    );
    assert_eq!(
        events.recv_timeout(Duration::from_secs(5)).unwrap(),
        (78, json!([false, 1, {"cols":120,"rows":45}]))
    );
    let peer = sessions.take_control(id).unwrap();
    assert_eq!(
        events.recv_timeout(Duration::from_secs(5)).unwrap(),
        (78, json!([false, 2, {"cols":120,"rows":45}]))
    );
    let take = |revision: u32| {
        call(
            &app,
            "session_take_control",
            json!({"id": handle, "revision": revision}),
        )
    };
    assert_eq!(take(1).unwrap_err()["code"], "session_changed");
    assert!(take(2).unwrap().is_null());
    assert_eq!(
        events.recv_timeout(Duration::from_secs(5)).unwrap(),
        (78, json!([true, 3, {"cols":120,"rows":45}]))
    );
    let size = TerminalSize::new(101, 39).unwrap();
    tauri::async_runtime::block_on(async {
        for lease in [&first, &peer] {
            assert!(matches!(
                sessions
                    .write_from_peer(id, Some(lease), b"peer".to_vec())
                    .await,
                Err(SessionError::Watching)
            ));
            assert!(matches!(
                sessions.resize_from_peer(id, Some(lease), size).await,
                Err(SessionError::Watching)
            ));
        }
    });
    call(
        &app,
        "session_write",
        json!({"id": handle, "data": "local"}),
    )
    .unwrap();
    call(
        &app,
        "session_resize",
        json!({"id": handle, "size": {"cols": 101, "rows": 39}}),
    )
    .unwrap();
    assert_eq!(
        input.try_recv().unwrap().at_writer().unwrap().0,
        TerminalInput::Text("local".into())
    );
    assert_eq!(
        input.try_recv().unwrap().at_writer().unwrap().0,
        TerminalInput::Resize(size)
    );
    assert!(matches!(
        input.try_recv(),
        Err(tokio::sync::mpsc::error::TryRecvError::Empty)
    ));
}
