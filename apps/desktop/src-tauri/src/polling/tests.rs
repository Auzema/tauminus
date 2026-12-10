// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use serde_json::{Value, json};
use std::sync::{
    Mutex as StdMutex,
    atomic::{AtomicUsize, Ordering},
};
use tauminus_app::ports::{BoxFuture, ExecError, ExecOutput, ExecRequest};
use tauri::Manager as _;

use super::*;
use crate::ipc_tests::{app_with_builder, call};

const LINEAR_PROJECT: &str = "12345678-1234-4234-8234-123456789abc";

/// The CLI boundary has no Hub, network, or credentials. Serve the same issue
/// order and forward/backward cursor arguments as each provider.
struct Fixture {
    provider: PollProvider,
    actors: StdMutex<Vec<&'static str>>,
    calls: AtomicUsize,
    reply: StdMutex<Reply>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reply {
    Complete,
    Partial,
    Failed,
    Truncated,
    AccountChanged,
}

impl Fixture {
    fn new(provider: PollProvider) -> Self {
        Self {
            provider,
            actors: StdMutex::new(vec!["owner"]),
            calls: AtomicUsize::new(0),
            reply: StdMutex::new(Reply::Complete),
        }
    }

    fn source(&self) -> &'static str {
        match self.provider {
            PollProvider::Github => "org/work",
            PollProvider::Linear => LINEAR_PROJECT,
        }
    }
}

impl HostExec for Fixture {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        req: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            assert_eq!(host, &HostRef::Local);
            assert!(req.timeout.as_secs() <= 25 && req.max_output <= 256 * 1024);
            self.calls.fetch_add(1, Ordering::SeqCst);
            let gh = self.provider == PollProvider::Github;
            let (query, vars) = if gh {
                assert_eq!(
                    req.argv,
                    [
                        "gh",
                        "api",
                        "--hostname",
                        "github.com",
                        "graphql",
                        "--input",
                        "-"
                    ]
                );
                assert!(req.env.contains(&("GH_PROMPT_DISABLED".into(), "1".into())));
                let body: Value = serde_json::from_slice(&req.stdin.unwrap()).unwrap();
                assert_eq!(body["variables"]["owner"], "org");
                assert_eq!(body["variables"]["repo"], "work");
                (
                    body["query"].as_str().unwrap().to_owned(),
                    body["variables"].clone(),
                )
            } else {
                assert_eq!(&req.argv[..2], ["linear", "api"]);
                assert_eq!(req.argv.len(), 5);
                assert_eq!(req.argv[3], "--variables-json");
                assert!(req.env.contains(&(
                    "LINEAR_GRAPHQL_ENDPOINT".into(),
                    "https://api.linear.app/graphql".into()
                )));
                let vars: Value = serde_json::from_str(&req.argv[4]).unwrap();
                assert_eq!(vars["project"], LINEAR_PROJECT);
                (req.argv[2].clone(), vars)
            };
            assert!(query.starts_with("query ") && !query.contains("mutation"));
            let actors = self.actors.lock().unwrap();
            let baseline = vars[if gh { "last" } else { "first" }] == 1;
            let count = actors.len();
            let at = vars["cursor"].as_str().map_or(0, |cursor| {
                cursor.strip_prefix('c').unwrap().parse::<usize>().unwrap()
            });
            let nums: Vec<_> = if baseline {
                assert!(vars["cursor"].is_null());
                (count > 0).then_some(count).into_iter().collect()
            } else {
                assert_eq!(vars[if gh { "first" } else { "last" }], 25);
                (at + 1..=count).take(25).collect()
            };
            let edges: Vec<_> = nums
                .into_iter()
                .map(|n| {
                    let mut node = json!({"actor":{"id":actors[n-1]}});
                    if gh {
                        node["number"] = json!(n);
                    } else {
                        node["identifier"] = json!(format!("APP-{n}"));
                    }
                    json!({"cursor":format!("c{n}"),"node":node})
                })
                .collect();
            let mut body = json!({"data":{"viewer":{"id":"owner"},"source":{"id":self.source(),"issues":{"edges":edges}}}});
            let reply = *self.reply.lock().unwrap();
            if reply == Reply::AccountChanged {
                body["data"]["viewer"]["id"] = json!("someone-else");
            }
            if reply == Reply::Partial {
                body["errors"] = json!([{"message":"private failure detail"}]);
            }
            Ok(ExecOutput {
                stdout: serde_json::to_vec(&body).unwrap(),
                stderr: vec![],
                code: Some(i32::from(reply == Reply::Failed)),
                truncated: reply == Reply::Truncated,
                stopped_at_cap: false,
                post_pin_error: None,
            })
        })
    }
}

#[test]
fn provider_sources_accept_only_a_repository_or_project_id() {
    for value in ["https://github.com/a/b", "a/..", "a/b?q=x", "--owner/repo"] {
        assert!(provider::check_source(PollProvider::Github, value).is_err());
    }
    assert!(provider::check_source(PollProvider::Linear, "https://example.invalid").is_err());
}

#[cfg(unix)]
fn seed_agent(app: &tauri::App<tauri::test::MockRuntime>, executable: &std::path::Path) {
    use tauminus_app::preflight::InventoryStore;
    use tauminus_domain::{
        agent_launch::AgentMode,
        preflight::{CheckStatus, Discovery, HostInventory, ProbeResult, SignIn},
    };
    let db = app.state::<StateDb>();
    let state = db.store.as_ref().unwrap();
    let inventory = tauminus_store::preflight::StateInventory::new(state.clone());
    tauri::async_runtime::block_on(async {
        state
            .put_setting(
                AgentMode::host_setting_key(&HostRef::Local),
                AgentMode::FullAccess.id().into(),
            )
            .await
            .unwrap();
        inventory
            .put(
                &HostRef::Local,
                &HostInventory {
                    probes: vec![ProbeResult {
                        group: "claude".into(),
                        status: CheckStatus::Found,
                        reason: None,
                        checked_ms: 1,
                        observed_ms: Some(1),
                        data: vec![Discovery {
                            name: "claude".into(),
                            path: executable.to_str().unwrap().into(),
                            version: Some("2.1.0".into()),
                            signed_in: SignIn::Unknown,
                            login: false,
                            args: vec![],
                            observed_ms: Some(1),
                        }],
                    }],
                    ..HostInventory::default()
                },
                1,
            )
            .await
            .unwrap();
    });
}

#[cfg(unix)]
fn open(app: &tauri::App<tauri::test::MockRuntime>, request: &Value) -> Result<Value, Value> {
    call(
        app,
        "agent_open_plain",
        json!({"request":request,"size":{"cols":200,"rows":24},"onOutput":"__CHANNEL__:1","onExit":"__CHANNEL__:2"}),
    )
}

#[cfg(unix)]
fn qualifying_issue(
    app: &tauri::App<tauri::test::MockRuntime>,
    fixture: &Fixture,
    project_id: &Value,
    path: &std::path::Path,
    next: impl Fn() -> Result<Value, Value>,
) -> Value {
    fixture.actors.lock().unwrap().push("unlisted");
    assert!(next().unwrap().is_null());
    fixture.actors.lock().unwrap().extend(["unlisted", "owner"]);
    for (reply, code) in [
        (Reply::Partial, "unavailable"),
        (Reply::Failed, "unavailable"),
        (Reply::Truncated, "unavailable"),
        (Reply::AccountChanged, "stale"),
    ] {
        *fixture.reply.lock().unwrap() = reply;
        assert_eq!(next().unwrap_err()["code"], code);
    }
    *fixture.reply.lock().unwrap() = Reply::Complete;
    let first = next().unwrap();
    let other = tempfile::tempdir().unwrap();
    let move_project = |path: &std::path::Path| {
        call(
            app,
            "project_set_path",
            json!({"id":project_id,"path":path}),
        )
        .unwrap()
    };
    move_project(other.path());
    assert!(next().is_err());
    move_project(path);
    let offer = next().unwrap();
    assert_eq!(offer, first);
    assert_eq!(
        offer,
        next().unwrap(),
        "overlapping polls offer the same delivery"
    );
    offer
}

#[cfg(unix)]
fn launch_fixture(
    app: &tauri::App<tauri::test::MockRuntime>,
    project_id: &Value,
    offer: &Value,
    label: &str,
    executable: &std::path::Path,
    output: &std::sync::mpsc::Receiver<Vec<u8>>,
    next: impl Fn() -> Result<Value, Value>,
) {
    let request = json!({"hostId":null,"cli":"claude-code","args":[],"projectId":project_id,"folder":offer["folder"],"pollTicket":offer["ticket"]});
    let guarded = call(
        app,
        "host_save",
        json!({"host":{"label":"Production","address":"prod.invalid","tags":["prod"]}}),
    )
    .unwrap();
    for (field, value) in [
        ("hostId", guarded["hosts"][0]["id"].clone()),
        ("folder", json!("/")),
        ("args", json!(["--dangerously-skip-permissions"])),
        ("mode", json!("fullAccess")),
    ] {
        let mut tampered = request.clone();
        tampered[field] = value;
        open(app, &tampered).unwrap_err();
    }
    // A failed exec has no process to duplicate. Fix the installation and
    // admit the same issue again, this time through a real PTY.
    assert!(open(app, &request).is_err());
    std::os::unix::fs::symlink("/bin/echo", executable).unwrap();
    let mut request = request;
    let retry = next().unwrap();
    assert_eq!(retry["label"], label);
    request["pollTicket"] = retry["ticket"].clone();
    open(app, &request).unwrap();
    let mut bytes = vec![];
    while !bytes.contains(&b'\n') {
        bytes.extend(
            output
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap(),
        );
    }
    let argv = String::from_utf8(bytes).unwrap();
    assert!(
        argv.contains("--permission-mode default")
            && argv.contains(&format!("issue {label} with the user.")),
        "{argv}"
    );
    assert!(!argv.contains("bypassPermissions"));
    assert_eq!(open(app, &request).unwrap_err()["code"], "stale");
}

#[cfg(unix)]
fn offline_run(provider: PollProvider, name: &str) {
    use tauri::ipc::{CallbackFn, InvokeResponseBody};

    let fixture = Arc::new(Fixture::new(provider));
    let (send, output) = std::sync::mpsc::channel();
    let builder = tauri::test::mock_builder()
        .manage(Polling::new(fixture.clone()))
        .channel_interceptor(move |_, CallbackFn(id), _, body| {
            if let (1, InvokeResponseBody::Raw(bytes)) = (id, body) {
                send.send(bytes.clone()).unwrap();
            }
            true
        });
    let mut config = std::path::PathBuf::new();
    let (app, _scratch) = app_with_builder(name, |p| config = p.to_owned(), builder);
    let work = tempfile::tempdir().unwrap();
    let path = work.path().canonicalize().unwrap();
    let executable = path.join("fixture-agent");
    let project_id = call(
        &app,
        "project_add",
        json!({"input":{"path":path,"name":"Work"}}),
    )
    .unwrap()["added"]["id"]
        .clone();
    let target = json!({"source":fixture.source(),"projectId":project_id});
    let next = || call(&app, "polling_next", json!({"provider":provider}));
    let configure = |target: &Value| {
        call(
            &app,
            "polling_configure",
            json!({"provider":provider,"target":target}),
        )
    };
    let target_read = || call(&app, "polling_target", json!({"provider":provider})).unwrap();
    assert!(target_read().is_null());
    assert!(next().unwrap().is_null());
    assert_eq!(fixture.calls.load(Ordering::SeqCst), 0);
    seed_agent(&app, &executable);
    configure(&target).unwrap();
    assert_eq!(target_read(), target);
    assert!(
        next().unwrap().is_null(),
        "pre-existing issues are the baseline"
    );
    let offer = qualifying_issue(&app, &fixture, &project_id, &path, next);
    let label = if provider == PollProvider::Github {
        "org/work#4"
    } else {
        "APP-4"
    };
    assert_eq!(offer["label"], label);
    launch_fixture(&app, &project_id, &offer, label, &executable, &output, next);
    assert!(next().unwrap().is_null());
    // Restart from just the durable files. The first desktop still holds its
    // exclusive database lock, so the second gets its own profile directory.
    let (restarted, _restart_scratch) = app_with_builder(
        &format!("{name}-restart"),
        |to| {
            std::fs::create_dir_all(to).unwrap();
            for file in ["state.db", "projects.json"] {
                std::fs::copy(config.join(file), to.join(file)).unwrap();
            }
        },
        tauri::test::mock_builder().manage(Polling::new(fixture.clone())),
    );
    assert_eq!(
        call(&restarted, "polling_target", json!({"provider":provider})).unwrap(),
        target
    );
    assert!(
        call(&restarted, "polling_next", json!({"provider":provider}))
            .unwrap()
            .is_null()
    );
    fixture.actors.lock().unwrap().push("owner");
    let queued = next().unwrap();
    configure(&Value::Null).unwrap();
    assert!(target_read().is_null());
    let count = fixture.calls.load(Ordering::SeqCst);
    assert!(next().unwrap().is_null());
    assert_eq!(fixture.calls.load(Ordering::SeqCst), count);
    let stale_request = json!({
        "hostId": null, "cli": "claude-code", "args": [], "projectId": project_id,
        "folder": queued["folder"], "pollTicket": queued["ticket"]
    });
    assert!(open(&app, &stale_request).is_err());
}

#[cfg(unix)]
#[test]
fn github_offline_delivery_reaches_the_supervised_pty_once() {
    offline_run(PollProvider::Github, "poll-github");
}

#[cfg(unix)]
#[test]
fn linear_offline_delivery_reaches_the_supervised_pty_once() {
    offline_run(PollProvider::Linear, "poll-linear");
}
