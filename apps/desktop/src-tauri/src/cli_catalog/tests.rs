// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Mutex;
use tauminus_app::ports::{BoxFuture, ExecError};

struct Fixture {
    replies: Mutex<VecDeque<ExecOutput>>,
    calls: Mutex<Vec<ExecRequest>>,
}

fn output(code: i32, stdout: &str, stderr: &str) -> ExecOutput {
    ExecOutput {
        code: Some(code),
        stdout: stdout.as_bytes().to_vec(),
        stderr: stderr.as_bytes().to_vec(),
        truncated: false,
        stopped_at_cap: false,
        post_pin_error: None,
    }
}

impl Fixture {
    fn new(replies: impl IntoIterator<Item = ExecOutput>) -> Self {
        Self {
            replies: Mutex::new(replies.into_iter().collect()),
            calls: Mutex::default(),
        }
    }

    fn tool<'a>(&'a self, command: &'a str) -> Tool<'a> {
        Tool {
            exec: self,
            host: &HostRef::Local,
            family: OsFamily::Posix,
            command,
            path: "/home/me/a folder/cli",
        }
    }
}

impl HostExec for Fixture {
    fn run<'a>(
        &'a self,
        _: &'a HostRef,
        req: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        self.calls.lock().unwrap().push(req);
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected CLI call");
        Box::pin(async move { Ok(reply) })
    }
}

#[test]
fn validates_the_operation_and_host_before_dispatch() {
    for (value, check) in [
        (json!({"command":"codex"}), false),
        (
            json!({"command":"codex","hostId":null,"inference":true}),
            false,
        ),
        (
            json!({"command":"agy","hostId":null,"model":"example"}),
            false,
        ),
        (
            json!({"command":"agy","hostId":null,"args":["--print"]}),
            false,
        ),
        (json!({"command":"sh","hostId":null}), false),
        (json!({"command":"../agy","hostId":null}), false),
        (
            json!({"command":"aider","hostId":null,"model":"example","inference":true}),
            true,
        ),
        (json!({"command":"codex","hostId":null}), true),
    ] {
        assert!(
            Request::parse(&value.to_string(), check).is_err(),
            "{value}"
        );
    }
    for model in [
        "",
        "--help",
        "/tmp/file",
        "x/../z",
        "one two",
        "m\n",
        "m|x",
        "m&x",
        "m%1",
        "m;z",
        "m'",
        "m$(test)",
    ] {
        assert!(!valid_model(model), "{model:?}");
    }
    let request = r#"{"command":"opencode","hostId":null,"model":"vendor/model-1.0:free"}"#;
    let (parsed, host) = Request::parse(request, true).unwrap();
    assert_eq!(host, HostRef::Local);
    assert!(!parsed.inference);
    assert!(parsed.discovered(&HostInventory::default()).is_err());
}

#[tokio::test]
async fn inspect_reads_only_display_fields_and_catalog_never_submits_a_prompt() {
    let fixture = Fixture::new([
        output(
            0,
            r#"{"account":{"email":"a@example.org"},"plan":"Pro","quota":{"remainingFraction":0.375},"other":"private"}"#,
            "",
        ),
        output(0, "gemini-pro\ngemini-pro\ngemini-flash\n", "private"),
        output(0, "gemini-pro\n", ""),
        output(0, "OK\n", ""),
    ]);
    let cli = fixture.tool("agy");
    let info = serde_json::to_value(cli.inspect().await.unwrap()).unwrap();
    assert_eq!(info["models"], json!(["gemini-pro", "gemini-flash"]));
    assert_eq!(info["usage"], "38% remaining");
    assert_eq!(info["account"], "a@example.org");
    assert_eq!(info["canCheck"], true);
    assert!(!info.to_string().contains("private"));
    assert_eq!(
        serde_json::to_value(cli.check("gemini-pro", false).await.unwrap()).unwrap()["status"],
        "available"
    );
    assert_eq!(
        serde_json::to_value(cli.check("gemini-pro", true).await.unwrap()).unwrap()["status"],
        "available"
    );
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 4);
    for req in &*calls {
        assert!(req.live_only && req.max_output <= 1024 * 1024);
        assert!(!req.argv[2].contains(cli.path));
        assert!(!req.argv[2].contains("gemini-pro"));
    }
    for req in &calls[..3] {
        assert!(!req.argv.iter().any(|a| a == TEST_PROMPT));
    }
    assert_eq!(&calls[0].argv[6..], ["usage", "--json"]);
    assert_eq!(&calls[2].argv[6..], ["models"]);
    assert_eq!(calls[3].argv.last().unwrap(), TEST_PROMPT);
}

#[tokio::test]
async fn codex_reads_only_account_limits_and_visible_model_ids() {
    let reply = r#"{"id":1,"result":{"userAgent":"private"}}
{"id":3,"result":{"account":{"type":"chatgpt","email":"a@example.org","planType":"plus","token":"private"}}}
{"id":4,"result":{"rateLimits":{"primary":{"usedPercent":19,"windowDurationMins":300},"credits":{"balance":"2.30"}}}}
{"id":2,"result":{"data":[{"model":"gpt-example"},{"model":"--print"},{"model":"bad\nprivate"}],"nextCursor":"next"}}"#;
    let fixture = Fixture::new([output(0, reply, ""), output(0, reply, "")]);
    let cli = fixture.tool("codex");
    let info = serde_json::to_value(cli.inspect().await.unwrap()).unwrap();
    assert_eq!(info["signedIn"], "signedIn");
    assert_eq!(info["plan"], "plus");
    assert_eq!(info["models"], json!(["gpt-example"]));
    assert_eq!(info["balance"], "2.30 credits");
    assert_eq!(info["usage"], "5 hours 19%");
    assert!(!info.to_string().contains("private"));
    assert_eq!(
        serde_json::to_value(cli.check("missing", false).await.unwrap()).unwrap()["status"],
        "unknown"
    );
    let calls = fixture.calls.lock().unwrap();
    let input = std::str::from_utf8(calls[1].stdin.as_ref().unwrap()).unwrap();
    let methods: Vec<_> = input
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap()["method"].clone())
        .collect();
    assert_eq!(methods, ["initialize", "initialized", "model/list"]);
}

#[tokio::test]
async fn catalogs_only_return_ids_and_local_costs_or_quota_fields() {
    let fixture = Fixture::new([
        output(0, "provider/model-1\ninvalid id\nprovider/model-1\n", ""),
        output(0, "│ Total Cost   │ $1.23 │\n│ Project │ private │", ""),
        output(
            0,
            r#"{"result":"Gemini models 5h 71%\nWeekly 90%\nprivate"}"#,
            "",
        ),
        output(
            0,
            "Google Gemini (gemini-flash)\nClaude (claude-sonnet)\n",
            "",
        ),
        output(0, "NAME ID SIZE\nlocal:latest 0123456789ab 1 GB\n", ""),
    ]);
    let open = serde_json::to_value(fixture.tool("opencode").inspect().await.unwrap()).unwrap();
    assert_eq!(open["models"], json!(["provider/model-1"]));
    assert_eq!(open["usage"], "$1.23 in 30 days");
    assert!(!open.to_string().contains("private"));
    let agy = serde_json::to_value(fixture.tool("agy").inspect().await.unwrap()).unwrap();
    assert_eq!(agy["models"], json!(["gemini-flash", "claude-sonnet"]));
    assert_eq!(
        agy["usage"],
        "Gemini 5h 71% remaining, Gemini weekly 90% remaining"
    );
    let local = serde_json::to_value(fixture.tool("ollama").inspect().await.unwrap()).unwrap();
    assert_eq!(local["models"], json!(["local:latest"]));
    assert_eq!(local["canCheck"], false);
}

#[tokio::test]
async fn invalid_results_and_unsupported_commands_never_disclose_output() {
    let mut over = output(0, "OK", "private");
    over.truncated = true;
    let fixture = Fixture::new([
        output(
            0,
            r#"{"loggedIn":true,"email":"invalid","subscriptionType":"bad\nprivate","key":"private"}"#,
            "",
        ),
        output(1, "", "429 rate limit private"),
        output(0, "unrelated private output", ""),
        over,
        output(125, "", "private"),
    ]);
    let custom = fixture.tool("aider");
    assert_eq!(
        serde_json::to_value(custom.inspect().await.unwrap()).unwrap()["canCheck"],
        false
    );
    assert!(custom.check("model", true).await.is_err());
    assert!(fixture.calls.lock().unwrap().is_empty());
    let cli = fixture.tool("claude");
    let info = serde_json::to_value(cli.inspect().await.unwrap()).unwrap();
    assert!(info["account"].is_null() && info["plan"].is_null());
    assert!(!info.to_string().contains("private"));
    for expected in ["limited", "unknown"] {
        let result = serde_json::to_value(cli.check("model", true).await.unwrap()).unwrap();
        assert_eq!(result["status"], expected);
        assert!(!result.to_string().contains("private"));
    }
    assert!(cli.check("model", true).await.is_err());
    assert!(cli.check("model", true).await.is_err());
}
