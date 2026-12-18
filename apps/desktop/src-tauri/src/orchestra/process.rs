// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Headless CLI adapters for an explicitly approved, bounded batch.
//! Prompts are data on stdin. No generated text becomes a command, path or flag.
use std::time::Duration;

use serde_json::Value;
use tauminus_app::ports::{ExecOutput, ExecRequest};
use tauminus_pty::LocalHost;

use super::{AgentCli, Arc, Destination, Job, Target, clipped};

const MAX_BYTES: usize = 1024 * 1024;
const TIME_LIMIT: Duration = Duration::from_mins(30);

#[derive(Debug)]
pub(super) enum Failure {
    Credit {
        message: String,
        resume: Option<String>,
    },
    Other(String),
}

impl Failure {
    pub(super) fn message(self) -> String {
        match self {
            Self::Credit { message, .. } | Self::Other(message) => message,
        }
    }
}

fn arguments(cli: AgentCli, settings: &Target, resume: Option<&str>) -> Vec<String> {
    let mut words = match cli {
        AgentCli::ClaudeCode => vec![
            "--print",
            "--output-format",
            "text",
            "--permission-mode",
            if settings.full_access {
                "bypassPermissions"
            } else {
                "default"
            },
        ],
        AgentCli::Codex => {
            let mut args = vec!["exec"];
            if settings.full_access {
                args.push("--dangerously-bypass-approvals-and-sandbox");
            } else {
                args.extend(["--sandbox", "workspace-write"]);
            }
            if !settings.profile.is_empty() {
                args.extend(["--profile", &settings.profile]);
            }
            args.extend_from_slice(settings.preset_args());
            args
        }
        AgentCli::GeminiCli => Vec::new(),
        AgentCli::Antigravity => vec![
            "--print",
            "Process the task on stdin.",
            if settings.full_access {
                "--dangerously-skip-permissions"
            } else {
                "--sandbox"
            },
        ],
        AgentCli::OpenCode => {
            let mut args = vec!["run", "--format", "json"];
            if let Some(session) = resume {
                args.extend(["--session", session]);
            }
            if !settings.profile.is_empty() {
                args.extend(["--agent", &settings.profile]);
            }
            if settings.full_access {
                args.push("--auto");
            }
            args
        }
        AgentCli::Custom => Vec::new(),
    };
    if !settings.model.is_empty() {
        words.extend(["--model", &settings.model]);
    }
    if cli == AgentCli::Codex {
        words.push("-");
    }
    words.into_iter().map(str::to_owned).collect()
}

fn command(
    dest: &Destination,
    path: &str,
    settings: &Target,
    input: &str,
    resume: Option<&str>,
) -> Result<ExecRequest, Failure> {
    if dest.cli == AgentCli::GeminiCli {
        return Err(Failure::Other(
            "This CLI has been retired. Choose Antigravity.".to_owned(),
        ));
    }
    let args = arguments(dest.cli, settings, resume);
    let mut request = if dest.remote.is_none() && cfg!(windows) {
        // A fixed wrapper sets the working directory without interpolating
        // paths, flags or the task into PowerShell source. Windows package
        // managers often install a .cmd or .ps1 shim alongside the executable.
        let root = std::env::var_os("SystemRoot")
            .ok_or_else(|| Failure::Other("SystemRoot unavailable.".into()))?;
        let ps =
            std::path::PathBuf::from(root).join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let script = r"$ErrorActionPreference='Stop'
$OutputEncoding=[Console]::OutputEncoding=[Console]::InputEncoding=[Text.UTF8Encoding]::new($false)
$plan=ConvertFrom-Json -InputObject $env:TAUMINUS_BATCH
Remove-Item Env:TAUMINUS_BATCH
Set-Location -LiteralPath $plan.folder
$tool=$plan.program
$words=@($plan.words)
$msg=[Console]::In.ReadToEnd()
$msg | & $tool @words
if ($null -ne $LASTEXITCODE) {exit $LASTEXITCODE}
if (-not $?) {exit 1}";
        let mut req = ExecRequest::new(vec![
            ps.to_string_lossy().into_owned(),
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            script.into(),
        ]);
        let value = serde_json::json!({"program":dest.program,"folder":path,"words":args});
        req.env.push(("TAUMINUS_BATCH".into(), value.to_string()));
        req
    } else {
        let mut command_words = vec![
            "/bin/sh".into(),
            "-c".into(),
            "CDPATH=; export CDPATH; cd \"$1\" || exit 125; shift; exec \"$@\"".into(),
            "tauminus-agent".into(),
            path.to_owned(),
            dest.program.clone(),
        ];
        command_words.extend(args);
        ExecRequest::new(command_words)
    };
    request.live_only = true;
    Ok(request
        .limited(MAX_BYTES, TIME_LIMIT)
        .with_stderr(16_384)
        .with_stdin(input.as_bytes().to_vec()))
}

// Do not infer credit loss from assistant output, a tool log, a generic 429,
// or a permission failure. A replay after a tool call may duplicate edits.
fn provider_failure(error: &Value, did_work: bool, session: Option<&str>) -> Failure {
    let status = error
        .pointer("/data/statusCode")
        .or_else(|| error.get("statusCode"))
        .and_then(Value::as_u64);
    let reason = error
        .pointer("/data/message")
        .or_else(|| error.get("message"))
        .and_then(Value::as_str)
        .unwrap_or("OpenCode reported a provider error.");
    let code = error
        .pointer("/data/code")
        .or_else(|| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let evidence = format!("{code} {reason}").to_ascii_lowercase();
    let credit = status == Some(402)
        || [
            "insufficient_quota",
            "insufficient_credits",
            "insufficient balance",
            "insufficient credits",
            "credit balance is too low",
            "out of credits",
            "quota exceeded",
            "exceeded your current quota",
            "quota exhausted",
            "credit limit reached",
            "payment required",
        ]
        .iter()
        .any(|word| evidence.contains(word));
    if credit && !matches!(status, Some(401 | 403)) {
        if did_work && session.is_none() {
            return Failure::Other("Credit exhausted after a tool ran. Review the checkout before retrying to avoid duplicate edits.".into());
        }
        return Failure::Credit {
            message: "Provider reported exhausted credit or quota.".into(),
            resume: if did_work {
                session.map(str::to_owned)
            } else {
                None
            },
        };
    }
    // Provider errors can contain request data. Keep only the public error class.
    let label = match status {
        Some(401 | 403) => "Sign-in or model permission refused. Check this account.",
        Some(429) => "Rate limited. Try again later.",
        _ => "OpenCode reported an error. Check the CLI and selected model.",
    };
    Failure::Other(label.into())
}

fn decode(cli: AgentCli, out: &ExecOutput) -> Result<String, Failure> {
    if out.truncated || out.stopped_at_cap {
        return Err(Failure::Other(
            "CLI output exceeded the capture limit. Review the checkout before continuing.".into(),
        ));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let mut answer = String::new();
    if cli == AgentCli::OpenCode {
        let mut did_work = false;
        let mut session = None;
        let mut consistent = true;
        for line in stdout.lines() {
            let Ok(event) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            // Only resume the one session named by this process. A missing
            // or contradictory session on a tool event rules out continuation.
            let id = event["sessionID"].as_str().filter(|s| {
                s.len() <= 100
                    && s.strip_prefix("ses_").is_some_and(|suffix| {
                        !suffix.is_empty()
                            && suffix
                                .bytes()
                                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
                    })
            });
            if let Some(next) = id {
                if session.as_deref().is_some_and(|old| old != next) {
                    consistent = false;
                }
                session = Some(next.to_owned());
            } else if event.get("sessionID").is_some() {
                consistent = false;
            }
            match event["type"].as_str() {
                Some("error") => {
                    return Err(provider_failure(
                        &event["error"],
                        did_work,
                        session.as_deref().filter(|_| consistent),
                    ));
                }
                Some("tool_use" | "tool" | "tool_call") => {
                    did_work = true;
                    consistent &= id.is_some();
                }
                Some("text") => {
                    if let Some(text) = event.pointer("/part/text").and_then(Value::as_str) {
                        answer.push_str(text);
                        answer.push('\n');
                    }
                }
                _ => {}
            }
        }
    } else {
        answer.push_str(&stdout);
    }
    if out.code != Some(0) {
        return Err(Failure::Other(out.code.map_or_else(
            || "CLI stopped without an exit code.".to_owned(),
            |status| {
                format!(
                    "{} exited with code {status}. Check sign-in, model and CLI version.",
                    cli.name()
                )
            },
        )));
    }
    if answer.trim().is_empty() {
        return Err(Failure::Other("The CLI returned no reply.".into()));
    }
    Ok(clipped(answer.trim(), 32_768))
}

pub(super) async fn ask(
    job: &Arc<Job>,
    index: usize,
    dest: &Destination,
    input: &str,
) -> Result<String, Failure> {
    ask_turn(job, index, dest, input, None).await
}

pub(super) async fn ask_turn(
    job: &Arc<Job>,
    index: usize,
    dest: &Destination,
    input: &str,
    resume: Option<&str>,
) -> Result<String, Failure> {
    if job.stopped(index) {
        return Err(Failure::Other("Stopped.".into()));
    }
    let (path, settings) = job.node(index, |n| (n.path.clone(), n.target.clone()));
    // Only structured OpenCode events can prove whether an interrupted task
    // already used tools. Never replay work based on untrusted TUI output.
    let requires_receipts = dest.cli == AgentCli::OpenCode
        && (!settings.fallback_models.is_empty() || resume.is_some());
    if index > 0
        && !requires_receipts
        && let Some(launch) = &dest.pty
        && job
            .view
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .parent_key
            .is_some()
    {
        return super::terminal::run(job, index, dest, launch, &path, &settings, input, resume)
            .await;
    }
    let request = command(dest, &path, &settings, input, resume)?;
    let runner = LocalHost::new();
    let exec = dest.remote.as_deref().unwrap_or(&runner);
    // The streaming port is for read-only preflight and closes stdin.
    // The bounded argv port delivers stdin and tears down its process group
    // (or the pinned SSH channel) when the receiver is dropped.
    let mut stop = job.stop[index].subscribe();
    tokio::select! {
        biased;
        _ = stop.wait_for(|cancel| *cancel) => Err(Failure::Other("Stopped.".into())),
        out = exec.run(&dest.host,request) => {
            let output=out.map_err(|_|Failure::Other(format!("{} could not finish. Check the connection, executable and time limit.",dest.cli.name())))?;
            decode(dest.cli,&output)
        }
    }
}

pub(super) async fn git(dest: &Destination, path: &str, args: &[&str]) -> Option<String> {
    let local = LocalHost::new();
    let exec = dest.remote.as_deref().unwrap_or(&local);
    let mut command_words = vec![
        "git".into(),
        "-c".into(),
        "core.fsmonitor=false".into(),
        "-C".into(),
        path.to_owned(),
    ];
    command_words.extend(args.iter().map(|s| (*s).to_owned()));
    let mut req = ExecRequest::new(command_words)
        .limited(65_536, Duration::from_secs(8))
        .drain_stdout();
    req.live_only = true;
    let result = exec.run(&dest.host, req).await.ok()?;
    if result.code != Some(0) {
        return None;
    }
    Some(clipped(
        String::from_utf8_lossy(&result.stdout).trim_end(),
        16_384,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headless_astra_keeps_the_sandbox_and_reads_the_task_from_stdin() {
        let mut request = serde_json::json!({
            "hostId": null, "projectId": "one", "cli": "codex",
            "model": crate::cli_catalog::ASTRA_MODEL, "preset": "astra-persistent-fast"
        });
        let target: Target = serde_json::from_value(request.clone()).unwrap();
        let cli = target.validate(false).unwrap();
        assert_eq!(
            arguments(cli, &target, None),
            [
                "exec",
                "--sandbox",
                "workspace-write",
                "-c",
                "model_reasoning_effort=persistent",
                "-c",
                "service_tier=priority",
                "--model",
                crate::cli_catalog::ASTRA_MODEL,
                "-"
            ]
        );
        request["preset"] = serde_json::json!("unknown");
        assert!(serde_json::from_value::<Target>(request).is_err());
    }

    fn decode_stream(events: &str, status: i32) -> Result<String, Failure> {
        decode(
            AgentCli::OpenCode,
            &ExecOutput {
                code: Some(status),
                stdout: events.as_bytes().to_vec(),
                stderr: vec![],
                truncated: false,
                post_pin_error: None,
                stopped_at_cap: false,
            },
        )
    }

    #[test]
    fn authentic_credit_event_is_not_confused_with_model_text_or_rate_limit() {
        let credit = r#"{"type":"error","error":{"data":{"statusCode":402,"message":"insufficient credits"}}}"#;
        assert!(matches!(
            decode_stream(credit, 1),
            Err(Failure::Credit { resume: None, .. })
        ));
        let limit =
            r#"{"type":"error","error":{"data":{"statusCode":429,"message":"retry after 30s"}}}"#;
        assert!(matches!(decode_stream(limit, 1), Err(Failure::Other(_))));
        let refused =
            r#"{"type":"error","error":{"data":{"statusCode":403,"message":"quota exhausted"}}}"#;
        assert!(matches!(decode_stream(refused, 1), Err(Failure::Other(_))));
        let text = r#"{"type":"text","part":{"text":"quota exhausted"}}"#;
        assert_eq!(decode_stream(text, 0).unwrap(), "quota exhausted");
        let resumable = format!(
            r#"{{"type":"tool_use","sessionID":"ses_234abc"}}
{credit}"#
        );
        assert!(
            matches!(decode_stream(&resumable, 1), Err(Failure::Credit {resume:Some(ref id),..}) if id=="ses_234abc")
        );
        let inconsistent = format!(
            r#"{{"type":"step_start","sessionID":"ses_other"}}
{resumable}"#
        );
        assert!(matches!(
            decode_stream(&inconsistent, 1),
            Err(Failure::Other(_))
        ));
        let after = format!("{{\"type\":\"tool_use\"}}\n{credit}");
        assert!(matches!(decode_stream(&after, 1), Err(Failure::Other(_))));
    }
}
