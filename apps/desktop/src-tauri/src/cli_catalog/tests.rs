// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::Mutex;
use tauminus_app::ports::BoxFuture;

struct Fixture {
    replies: Mutex<VecDeque<ExecOutput>>,
    calls: Mutex<Vec<ExecRequest>>,
}

#[test]
fn astra_is_offered_only_when_the_selected_host_reports_both_options_on_that_model() {
    let item = json!({"model": ASTRA_MODEL,
        "supportedReasoningEfforts":[{"reasoningEffort":"persistent"}],
        "serviceTiers":[{"id":"priority","name":"Fast"}]});
    let reports = |data: Value| {
        let mut info = Info::new("codex");
        info.codex(&output(
            0,
            &json!({"id":2,"result":{"data":data}}).to_string(),
            "",
        ));
        info.astra_persistent_fast
    };
    assert!(reports(json!([item])));
    for (key, value) in [
        ("model", json!("unrelated")),
        ("hidden", json!(true)),
        (
            "supportedReasoningEfforts",
            json!([{"reasoningEffort":"high"}]),
        ),
        ("serviceTiers", json!([{"id":"standard"}])),
    ] {
        let mut changed = item.clone();
        changed[key] = value;
        assert!(!reports(json!([changed])));
    }
    assert!(!reports(json!([
        {"model":ASTRA_MODEL,"supportedReasoningEfforts":item["supportedReasoningEfforts"]},
        {"model":"unrelated","serviceTiers":item["serviceTiers"]}
    ])));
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
    let input = std::str::from_utf8(calls[0].stdin.as_ref().unwrap()).unwrap();
    let requests: Vec<Value> = input
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[3]["method"], "account/read");
    assert_eq!(requests[3]["params"], json!({"refreshToken":false}));
    assert_eq!(requests[4]["method"], "account/rateLimits/read");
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

#[test]
fn agy_nested_windows_confirm_login_without_an_email() {
    let usage = json!({
        "command": {"data": {"groups": [
            {"name":"Gemini Models","buckets":[
                {"name":"Weekly Limit Remaining","remaining_fraction":0.79},
                {"name":"Five Hour Limit Remaining","remaining_fraction":0.97},
                {"name":"private","remaining_fraction":1.1}
            ]},
            {"name":"Claude and GPT models","buckets":[
                {"name":"Weekly Limit Remaining","remaining_fraction":1},
                {"name":"Five Hour Limit Remaining","remaining_fraction":0}
            ]},
            {"name":"private","buckets":[{"name":"private","remaining_fraction":1}]}
        ]}},
        "response":"Gemini Models Weekly Limit Remaining 1%",
        "conversation_id":"private"
    });
    let mut info = Info::new("agy");
    info.agy_usage(&output(0, &usage.to_string(), ""));
    let view = serde_json::to_value(info).unwrap();
    assert_eq!(view["signedIn"], "signedIn");
    assert!(view["account"].is_null());
    assert_eq!(
        view["usage"],
        "Gemini weekly 79% remaining, Gemini 5h 97% remaining, Claude/GPT weekly 100% remaining, Claude/GPT 5h 0% remaining"
    );
    assert!(!view.to_string().contains("private"));

    let mut info = Info::new("agy");
    let rows = json!({"response":"Gemini Models Weekly Limit Remaining: 75%\nClaude and GPT models Five Hour Limit Remaining: 99%"});
    info.agy_usage(&output(0, &rows.to_string(), ""));
    let view = serde_json::to_value(info).unwrap();
    assert_eq!(view["signedIn"], "signedIn");
    assert_eq!(
        view["usage"],
        "Gemini weekly 75% remaining, Claude/GPT 5h 99% remaining"
    );

    let mut info = Info::new("agy");
    info.agy_usage(&output(1, &usage.to_string(), "private"));
    info.agy_usage(&output(0, r#"{"response":"Gemini 45% used"}"#, ""));
    assert_eq!(info.signed_in, "unknown");
}

#[test]
fn opencode_checks_only_the_structured_reply_and_api_error() {
    let ok = r#"{"type":"text","part":{"text":"OK."}}"#;
    let error = r#"{"type":"error","error":{"name":"APIError","data":{"statusCode":429}}}"#;
    for (code, body, expected) in [
        (0, ok, "available"),
        (0, "OK", "unknown"),
        (0, r#"{"type":"error","error":{"code":429}}"#, "limited"),
        (1, ok, "unknown"),
        (
            0,
            r#"{"type":"error","message":"429 quota exceeded"}"#,
            "limited",
        ),
        (
            0,
            r#"{"type":"error","message":"401 denied"}"#,
            "unavailable",
        ),
        (
            0,
            r#"{"type":"error","error":{"data":{"statusCode":402}}}"#,
            "limited",
        ),
        (
            1,
            r#"{"type":"error","error":{"data":{"statusCode":"403","message":"quota"}}}"#,
            "unavailable",
        ),
        (
            1,
            r#"{"type":"error","error":{"name":"ProviderAuthError"}}"#,
            "unavailable",
        ),
        (
            0,
            r#"{"type":"error","error":{"name":"ModelNotFoundError"}}"#,
            "unavailable",
        ),
        (
            0,
            r#"{"type":"error","error":{"data":{"message":"private insufficient_credits"}}}"#,
            "limited",
        ),
        (
            0,
            r#"{"type":"error","sessionID":"ses_429","timestamp":401,"error":{"data":{"message":"private"}}}"#,
            "unknown",
        ),
        (
            1,
            r#"{"type":"text","part":{"text":"429 quota private"}}"#,
            "unknown",
        ),
        (0, &format!("{ok}\n{error}"), "limited"),
    ] {
        let result = provider::test_result("opencode", &output(code, body, "private"));
        let check = serde_json::to_value(result).unwrap();
        assert_eq!(check["status"], expected, "{body}");
        assert!(!check.to_string().contains("private"));
    }
}

#[tokio::test]
async fn opencode_only_sends_the_fixed_test_on_explicit_inference() {
    let fixture = Fixture::new([output(0, r#"{"type":"text","part":{"text":"OK"}}"#, "")]);
    let cli = fixture.tool("opencode");
    assert!(cli.check("unqualified", true).await.is_err());
    let result = cli.check("vendor/model", true).await.unwrap();
    assert_eq!(serde_json::to_value(result).unwrap()["status"], "available");
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(
        &calls[0].argv[6..],
        [
            "run",
            "--format",
            "json",
            "--agent",
            "plan",
            "--model",
            "vendor/model",
            TEST_PROMPT
        ]
    );
}

#[test]
fn provider_checks_require_a_local_opencode_inspection() {
    let provider = json!({"baseUrl":"https://example.org/v1","model":"example"});
    let input = json!({"hostId":null,"command":"opencode","provider":provider});
    let (request, host) = Request::parse(&input.to_string(), false).unwrap();
    assert_eq!(host, HostRef::Local);
    assert!(request.provider.is_some());
    assert!(request.discovered(&HostInventory::default()).is_err());
    for (input, check) in [
        (json!({"command":"opencode","provider":provider}), false),
        (
            json!({"hostId":"prod","command":"opencode","provider":provider}),
            false,
        ),
        (
            json!({"hostId":null,"command":"codex","provider":provider}),
            false,
        ),
        (
            json!({"hostId":null,"command":"opencode","provider":provider,"model":"vendor/test"}),
            true,
        ),
        (
            json!({"hostId":null,"command":"opencode","provider":provider,"inference":true}),
            false,
        ),
    ] {
        assert!(Request::parse(&input.to_string(), check).is_err());
    }
}

#[tokio::test]
async fn worker_catalog_only_lists_models_from_the_allowlist() {
    let state = PreflightState(None, None);
    for command in ["claude", "ollama", "other", "agy --print", "codex.exe"] {
        let error = worker_models(&state, None, command).await.unwrap_err();
        assert!(matches!(error.code, ErrorCode::InvalidArgument));
    }
    let fixture = Fixture::new([
        output(0, "gemini-test (Gemini)\n", ""),
        output(0, "vendor/example\n", ""),
        output(0, r#"{"id":2,"result":{"data":[{"model":"test"}]}}"#, ""),
    ]);
    for (command, model) in [
        ("agy", "gemini-test"),
        ("opencode", "vendor/example"),
        ("codex", "test"),
    ] {
        let info = fixture.tool(command).catalog().await.unwrap();
        assert_eq!(info.models, [model]);
    }
    let calls = fixture.calls.lock().unwrap();
    assert_eq!(calls.len(), 3);
    for req in &calls[..2] {
        assert_eq!(&req.argv[6..], ["models"]);
        assert!(req.stdin.is_none());
    }
    assert_eq!(&calls[2].argv[6..], ["app-server"]);
    assert_eq!(
        calls[2].stdin.as_deref(),
        Some(provider::codex_input(false).as_slice())
    );
}

#[cfg(windows)]
#[tokio::test]
async fn windows_codex_shim_waits_for_all_replies_and_rejects_incomplete_output() {
    let dir = tempfile::Builder::new()
        .prefix("catalog shim ")
        .tempdir()
        .unwrap();
    let path = dir.path().join("codex.cmd");
    let exec = LocalHost::new();
    let cli = Tool {
        exec: &exec,
        host: &HostRef::Local,
        family: OsFamily::Windows,
        command: "codex",
        path: path.to_str().unwrap(),
    };
    let mock = r"
function ReadRpc { ConvertFrom-Json -InputObject ([Console]::In.ReadLine()) }
function Reply($obj) { [Console]::WriteLine((ConvertTo-Json -InputObject $obj -Compress -Depth 6)) }
if ((ReadRpc).method -ne 'initialize') { exit 1 };
Reply @{id=1;result=@{}};
if ((ReadRpc).method -ne 'initialized' -or (ReadRpc).method -ne 'model/list') { exit 2 };
if ((ReadRpc).params.refreshToken -ne $false -or (ReadRpc).method -ne 'account/rateLimits/read') { exit 3 };
Reply @{method='notification';id=2;result=@{}};
Reply @{id=4;error=@{message='private'}};
Reply @{id=4;result=@{}};
Reply @{id=3;result=@{account=$null;requiresOpenaiAuth=$true}};
Start-Sleep -Milliseconds 50;
Reply @{id=2;result=@{data=@(@{model='example'})}};
if ($null -ne [Console]::In.ReadLine()) { exit 4 };
";
    for (script, limit, success) in [
        (mock, MAX_OUTPUT, true),
        ("[Console]::WriteLine('incomplete')", MAX_OUTPUT, false),
        ("[Console]::Write('x' * 256)", 128, false),
    ] {
        let shim = format!(
            r#"@"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoLogo -NoProfile -NonInteractive -Command "{}""#,
            script.replace('\n', " ")
        );
        std::fs::write(&path, shim).unwrap();
        let mut req = cli
            .request(&["app-server"], Some(provider::codex_input(true)))
            .unwrap();
        assert!(req.live_only && req.timeout == Duration::from_secs(30));
        req.env
            .push(("PATH".into(), dir.path().to_str().unwrap().into()));
        let mut plan: Value = serde_json::from_str(&req.env[0].1).unwrap();
        plan["limit"] = json!(limit);
        req.env[0].1 = plan.to_string();
        let out = exec.run(cli.host, req).await.unwrap();
        if success {
            assert_eq!(out.code, Some(0));
            let mut info = Info::new("codex");
            info.codex(&out);
            assert_eq!(info.signed_in, "signedOut");
            assert_eq!(info.models, ["example"]);
            assert_eq!(std::str::from_utf8(&out.stdout).unwrap().lines().count(), 3);
        } else {
            assert_eq!(out.code, Some(124));
        }
    }
}
