// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An explicit check of one previously discovered CLI. Nothing here is run by inventory
//! reads, scans or launches. Only a model check with inference enabled can send a prompt.
mod provider;
#[cfg(test)]
mod tests;

use crate::ipc::{CommandError, ErrorCode};
use crate::preflight::PreflightState;
use provider::{Info, ModelCheck, valid_model};
use serde::Deserialize;
use std::time::Duration;
use tauminus_app::ports::{ExecOutput, ExecRequest, HostExec};
use tauminus_app::preflight::{OTHER_CLIS, POSIX_CLI_LOOKUP, WINDOWS_CLI_LOOKUP};
use tauminus_domain::agent_launch::AgentCli;
use tauminus_domain::preflight::{CheckStatus, HostInventory};
use tauminus_domain::{HostId, HostRef, OsFamily};
use tauminus_pty::LocalHost;
use tauri::State;

const RESCAN: &str = "Scan this host again before checking the CLI.";
const TEST_PROMPT: &str = "Reply with only OK. Do not use tools or read files.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    // A missing host must never silently redirect an operation to this computer.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    host_id: Option<String>,
    command: String,
    model: Option<String>,
    #[serde(default)]
    inference: bool,
}

fn invalid() -> CommandError {
    CommandError::new(
        ErrorCode::InvalidArgument,
        "Check the host, CLI and model ID.",
    )
}

fn failed(message: &'static str) -> CommandError {
    CommandError::new(ErrorCode::CheckFailed, message)
}

impl Request {
    fn parse(input: &str, check: bool) -> Result<(Self, HostRef), CommandError> {
        let request: Self = serde_json::from_str(input).map_err(|_| invalid())?;
        if check != request.model.is_some()
            || (!check && request.inference)
            || request.model.as_deref().is_some_and(|m| !valid_model(m))
            || (!request.known() && !OTHER_CLIS.contains(&request.command.as_str()))
            || (request.inference && !request.known())
        {
            return Err(invalid());
        }
        let host = match request.host_id.as_deref() {
            Some(id) => HostRef::Saved(HostId::parse(id).map_err(|_| invalid())?),
            None => HostRef::Local,
        };
        Ok((request, host))
    }

    fn known(&self) -> bool {
        AgentCli::ALL
            .iter()
            .any(|cli| cli.command() == Some(self.command.as_str()))
    }

    fn discovered<'a>(&self, inventory: &'a HostInventory) -> Result<&'a str, CommandError> {
        let group = if self.known() {
            &self.command
        } else {
            "other-clis"
        };
        inventory
            .probe(group)
            .filter(|p| p.status == CheckStatus::Found)
            .and_then(|p| p.data.iter().find(|d| d.name == self.command))
            .map(|d| d.path.as_str())
            .ok_or_else(|| failed(RESCAN))
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cli_inspect(
    state: State<'_, PreflightState>,
    request: String,
) -> Result<String, CommandError> {
    respond(&state, &request, false).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn cli_check_model(
    state: State<'_, PreflightState>,
    request: String,
) -> Result<String, CommandError> {
    respond(&state, &request, true).await
}

async fn respond(state: &PreflightState, input: &str, check: bool) -> Result<String, CommandError> {
    let (request, host) = Request::parse(input, check)?;
    let (preflight, folders) = state.ready()?;
    let inventory = preflight
        .inventory_get(&host)
        .await
        .map_err(|_| failed(RESCAN))?;
    let path = request.discovered(&inventory)?;
    // Use only a live, authorized connection. All subcommands share its endpoint.
    let local;
    let lease;
    let (exec, family): (&dyn HostExec, _) = match &host {
        HostRef::Local => {
            local = LocalHost::new();
            (
                &local,
                folders
                    .family_live(&host)
                    .await
                    .map_err(|_| failed(RESCAN))?,
            )
        }
        HostRef::Saved(_) => {
            lease = state
                .1
                .as_ref()
                .ok_or_else(|| failed(RESCAN))?
                .install_lease(&host)
                .await
                .map_err(|_| failed("Connect this host before checking the CLI."))?;
            if lease.family != OsFamily::Posix
                || Some(&lease.binding) != inventory.host_binding.as_ref()
            {
                return Err(failed(RESCAN));
            }
            (&lease, lease.family)
        }
    };
    let cli = Tool {
        exec,
        host: &host,
        family,
        command: &request.command,
        path,
    };
    let reply = match request.model {
        Some(model) => serde_json::to_string(&cli.check(&model, request.inference).await?),
        None => serde_json::to_string(&cli.inspect().await?),
    };
    if !preflight
        .binding_is_current(&host, inventory.host_binding.as_deref())
        .await
    {
        return Err(failed(RESCAN));
    }
    reply.map_err(|_| failed("The CLI result could not be displayed."))
}

struct Tool<'a> {
    exec: &'a dyn HostExec,
    host: &'a HostRef,
    family: OsFamily,
    command: &'a str,
    path: &'a str,
}

impl Tool<'_> {
    // Re-resolve the same fixed name and compare it with the scan. Neither a cached path
    // nor a model becomes script text. Use a neutral working directory outside the project.
    fn request(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<ExecRequest, CommandError> {
        let mut req = match self.family {
            OsFamily::Posix => {
                let script = format!(
                    r#"{POSIX_CLI_LOOKUP}
tool=$(locate_cli "$1") || exit 125
[ "$tool" = "$2" ] || exit 125
shift 2
cd / || exit 125
export NO_COLOR=1
exec "$tool" "$@""#
                );
                let mut words = vec![
                    "sh".into(),
                    "-c".into(),
                    script,
                    "tauminus".into(),
                    self.command.into(),
                    self.path.into(),
                ];
                words.extend(args.iter().map(|s| (*s).to_owned()));
                ExecRequest::new(words)
            }
            OsFamily::Windows => {
                let root = std::env::var_os("SystemRoot").ok_or_else(|| failed(RESCAN))?;
                let shell = std::path::PathBuf::from(root)
                    .join("System32/WindowsPowerShell/v1.0/powershell.exe");
                let script = format!(
                    r#"$ErrorActionPreference = 'Stop'
$PSModuleAutoLoadingPreference = 'None'
Import-Module ([IO.Path]::Combine($PSHOME,'Modules','Microsoft.PowerShell.Utility')), ([IO.Path]::Combine($PSHOME,'Modules','Microsoft.PowerShell.Management'))
$OutputEncoding = [Console]::OutputEncoding = [Console]::InputEncoding = [Text.UTF8Encoding]::new($false)
{WINDOWS_CLI_LOOKUP}
$plan = ConvertFrom-Json -InputObject $env:TAUMINUS_CLI_CHECK
Remove-Item Env:TAUMINUS_CLI_CHECK
$tool = LocateCli $plan.name
if (!$tool -or $tool -ne $plan.path -or $tool -notmatch '^[a-z]:[\\/]' -or $tool -match '[%!\r\n"]') {{ exit 125 }}
Set-Location -LiteralPath $env:SystemRoot
$env:NO_COLOR='1'
$words = @($plan.words)
if ($plan.pipe) {{ [Console]::In.ReadToEnd() | & $tool @words }} else {{ & $tool @words }}
if ($null -ne $LASTEXITCODE) {{ exit $LASTEXITCODE }}
if (!$?) {{ exit 1 }}"#
                );
                let mut req = ExecRequest::new(vec![
                    shell.to_string_lossy().into_owned(),
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    script,
                ]);
                let plan = serde_json::json!({"name":self.command, "path":self.path, "words":args, "pipe":input.is_some()});
                req.env
                    .push(("TAUMINUS_CLI_CHECK".into(), plan.to_string()));
                req
            }
        };
        req.stdin = input;
        req.live_only = true;
        Ok(req
            .limited(512 * 1024, Duration::from_secs(30))
            .with_stderr(16 * 1024))
    }

    async fn run(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<ExecOutput, CommandError> {
        let request = self.request(args, input)?;
        let output = tokio::time::timeout(request.timeout, self.exec.run(self.host, request))
            .await
            .map_err(|_| failed("The CLI check timed out."))?
            .map_err(|_| failed("The CLI could not finish. Check the host connection."))?;
        if output.code == Some(125) {
            return Err(failed(RESCAN));
        }
        if output.truncated || output.stopped_at_cap || output.code.is_none() {
            return Err(failed("The CLI did not return a complete result."));
        }
        Ok(output)
    }

    async fn inspect(&self) -> Result<Info, CommandError> {
        let mut info = Info::new(self.command);
        match self.command {
            "agy" => {
                info.agy_usage(&self.run(&["usage", "--json"], None).await?);
                info.models(&self.run(&["models"], None).await?, self.command);
            }
            "codex" => {
                info.codex(
                    &self
                        .run(&["app-server"], Some(provider::codex_input(true)))
                        .await?,
                );
                if info.signed_in == "unknown" {
                    info.codex_login(&self.run(&["login", "status"], None).await?);
                }
            }
            "claude" => info.claude(&self.run(&["auth", "status", "--json"], None).await?),
            "opencode" => {
                info.models(&self.run(&["models"], None).await?, self.command);
                info.stats(&self.run(&["stats", "--days", "30"], None).await?);
            }
            "ollama" => info.models(&self.run(&["list"], None).await?, self.command),
            _ => {}
        }
        Ok(info)
    }

    async fn check(&self, model: &str, inference: bool) -> Result<ModelCheck, CommandError> {
        if !inference {
            let mut info = Info::new(self.command);
            match self.command {
                "codex" => info.codex(
                    &self
                        .run(&["app-server"], Some(provider::codex_input(false)))
                        .await?,
                ),
                "agy" | "opencode" => {
                    info.models(&self.run(&["models"], None).await?, self.command);
                }
                "ollama" => info.models(&self.run(&["list"], None).await?, self.command),
                _ => {}
            }
            return Ok(info.check(model));
        }
        let args: &[&str] = match self.command {
            "codex" => &[
                "exec",
                "--ephemeral",
                "--skip-git-repo-check",
                "--sandbox",
                "read-only",
                "--model",
                model,
                TEST_PROMPT,
            ],
            "agy" => &[
                "--sandbox",
                "--mode",
                "plan",
                "--disable-slash-commands",
                "--model",
                model,
                "--print",
                TEST_PROMPT,
            ],
            "claude" => &[
                "--no-session-persistence",
                "--disable-slash-commands",
                "--permission-mode",
                "plan",
                "--model",
                model,
                "--print",
                TEST_PROMPT,
            ],
            "opencode"
                if model
                    .split_once('/')
                    .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty()) =>
            {
                &["run", "--agent", "plan", "--model", model, TEST_PROMPT]
            }
            "gemini" => &[
                "--approval-mode",
                "plan",
                "--model",
                model,
                "--prompt",
                TEST_PROMPT,
            ],
            _ => return Err(invalid()),
        };
        Ok(provider::test_result(&self.run(args, None).await?))
    }
}
