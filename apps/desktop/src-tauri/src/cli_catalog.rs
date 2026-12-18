// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Checks of a previously discovered CLI. Inventory reads and scans never run these
//! commands. A worker catalog lookup only lists models.
mod endpoint;
mod provider;
#[cfg(test)]
mod tests;

use crate::ipc::{CommandError, ErrorCode};
use crate::preflight::PreflightState;
use provider::{Info, ModelCheck, valid_model};
use serde::Deserialize;
use std::time::Duration;
use tauminus_app::ports::{ExecError, ExecOutput, ExecRequest, HostExec};
use tauminus_app::preflight::{OTHER_CLIS, POSIX_CLI_LOOKUP, WINDOWS_CLI_LOOKUP};
use tauminus_domain::agent_launch::AgentCli;
use tauminus_domain::preflight::{CheckStatus, HostInventory};
use tauminus_domain::{HostId, HostRef, OsFamily};
use tauminus_pty::LocalHost;
use tauri::State;

const RESCAN: &str = "Scan this host again before checking the CLI.";
const MAX_OUTPUT: usize = 512 * 1024;
const TIMED_OUT: &str = "The CLI check timed out.";
const TEST_PROMPT: &str = "Reply with only OK. Do not use tools or read files.";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    // A missing host must never silently redirect an operation to this computer.
    #[serde(deserialize_with = "Deserialize::deserialize")]
    host_id: Option<String>,
    command: String,
    model: Option<String>,
    provider: Option<endpoint::Provider>,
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
            || (request.provider.is_some()
                && (check || request.host_id.is_some() || request.command != "opencode"))
            || request.model.as_deref().is_some_and(|m| !valid_model(m))
            || (!request.known() && !OTHER_CLIS.contains(&request.command.as_str()))
            || (request.inference && !request.known())
        {
            return Err(invalid());
        }
        let host = request.host()?;
        Ok((request, host))
    }

    fn host(&self) -> Result<HostRef, CommandError> {
        match self.host_id.as_deref() {
            Some(id) => HostId::parse(id).map(HostRef::Saved).map_err(|_| invalid()),
            None => Ok(HostRef::Local),
        }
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
    let (mut request, host) = Request::parse(input, check)?;
    let provider = request.provider.take();
    with_cli(state, host, &request, async |cli| {
        if let Some(p) = provider {
            return endpoint::check(p).await;
        }
        let reply = match request.model.as_deref() {
            Some(model) => serde_json::to_string(&cli.check(model, request.inference).await?),
            None => serde_json::to_string(&cli.inspect().await?),
        };
        reply.map_err(|_| failed("The CLI result could not be displayed."))
    })
    .await
}

pub(crate) const ASTRA_MODEL: &str = "gpt-6.3-astra-gservices";

/// Worker selection never asks for account details, usage, or a test completion.
pub(crate) async fn worker_models(
    state: &PreflightState,
    host_id: Option<String>,
    command: &str,
) -> Result<(Vec<String>, bool), CommandError> {
    if !matches!(command, "agy" | "opencode" | "codex") {
        return Err(invalid());
    }
    let request = Request {
        command: command.to_owned(),
        host_id,
        model: None,
        inference: false,
        provider: None,
    };
    with_cli(state, request.host()?, &request, async |cli| {
        let info = cli.catalog().await?;
        Ok((info.models, info.astra_persistent_fast))
    })
    .await
}

async fn with_cli<T>(
    state: &PreflightState,
    host: HostRef,
    request: &Request,
    action: impl AsyncFnOnce(Tool<'_>) -> Result<T, CommandError>,
) -> Result<T, CommandError> {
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
    let reply = action(cli).await?;
    if !preflight
        .binding_is_current(&host, inventory.host_binding.as_deref())
        .await
    {
        return Err(failed(RESCAN));
    }
    Ok(reply)
}

struct Tool<'a> {
    exec: &'a dyn HostExec,
    host: &'a HostRef,
    family: OsFamily,
    command: &'a str,
    path: &'a str,
}

// HostExec closes its input after writing. Keep a separate app-server pipe open
// until the requested replies arrive. The enclosing LocalHost job owns the whole
// process tree and its deadline, including cmd.exe / node for an npm shim.
const WINDOWS_CODEX: &str = r#"
$start = [Diagnostics.ProcessStartInfo]::new()
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.WorkingDirectory = $env:SystemRoot
$start.RedirectStandardInput = $true
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$start.FileName = $tool
$start.Arguments = 'app-server'
switch ([IO.Path]::GetExtension($tool)) {
  { $_ -in '.exe','.com' } { }
  { $_ -in '.cmd','.bat' } {
    $start.FileName = [IO.Path]::Combine($env:SystemRoot,'System32','cmd.exe')
    $start.Arguments = '/d /v:off /s /c ""' + $tool + '" app-server"'
  }
  '.ps1' {
    $start.FileName = [IO.Path]::Combine($PSHOME,'powershell.exe')
    $start.Arguments = '-NoLogo -NoProfile -NonInteractive -File "' + $tool + '" app-server'
  }
  default { exit 125 }
}
$server = [Diagnostics.Process]::Start($start)
try {
  $drain = $server.StandardError.BaseStream.CopyToAsync([IO.Stream]::Null)
  $writer = $server.StandardInput
  $writer.AutoFlush = $true
  $writer.WriteLine([Console]::In.ReadLine())
  $pending = @(1)
  # Bound raw bytes, including notifications and unterminated lines, before decoding.
  $buffer = [byte[]]::new($plan.limit)
  $stream = $server.StandardOutput.BaseStream
  $offset = $used = 0
  while ($pending.Count) {
    if ($used -eq $buffer.Length) { exit 124 }
    $count = $stream.Read($buffer, $used, $buffer.Length - $used)
    if (!$count) { exit 124 }
    $used += $count
    while ($pending.Count) {
      $end = [Array]::IndexOf($buffer, [byte]10, $offset, $used - $offset)
      if ($end -lt 0) { break }
      $line = [Text.Encoding]::UTF8.GetString($buffer, $offset, $end - $offset)
      $offset = $end + 1
      try { $reply = ConvertFrom-Json -InputObject $line } catch { continue }
      if ($reply.id -isnot [int] -and $reply.id -isnot [long]) { continue }
      if ($reply.method -or $pending -notcontains $reply.id) { continue }
      if (!$reply.PSObject.Properties['result'] -and !$reply.PSObject.Properties['error']) { continue }
      $pending = @($pending | Where-Object { $_ -ne $reply.id })
      if ($reply.id -eq 1) {
        if ($null -eq $reply.result) { exit 124 }
        while ($null -ne ($rpc = [Console]::In.ReadLine())) {
          $id = (ConvertFrom-Json -InputObject $rpc).id
          if ($null -ne $id) { $pending += $id }
          $writer.WriteLine($rpc)
        }
      } else {
        [Console]::WriteLine($line.TrimEnd([char]13))
      }
    }
  }
} finally {
  $server.StandardInput.Close()
  if (!$server.WaitForExit(1000)) { $server.Kill() }
  $server.Dispose()
}
exit 0"#;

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
                let invoke = if input.is_some() {
                    if self.command != "codex"
                        || args != ["app-server"]
                        || *self.host != HostRef::Local
                    {
                        return Err(invalid());
                    }
                    WINDOWS_CODEX
                } else {
                    r"$words = @($plan.words)
& $tool @words
if ($null -ne $LASTEXITCODE) { exit $LASTEXITCODE }
if (!$?) { exit 1 }"
                };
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
{invoke}"#
                );
                let mut req = ExecRequest::new(vec![
                    shell.to_string_lossy().into_owned(),
                    "-NoLogo".into(),
                    "-NoProfile".into(),
                    "-NonInteractive".into(),
                    "-Command".into(),
                    script,
                ]);
                let plan = serde_json::json!({
                    "name": self.command, "path": self.path, "words": args, "limit": MAX_OUTPUT,
                });
                req.env
                    .push(("TAUMINUS_CLI_CHECK".into(), plan.to_string()));
                req
            }
        };
        req.stdin = input;
        req.live_only = true;
        Ok(req
            .limited(MAX_OUTPUT, Duration::from_secs(30))
            .with_stderr(16 * 1024))
    }

    async fn run(&self, args: &[&str], input: Option<Vec<u8>>) -> Result<ExecOutput, CommandError> {
        let request = self.request(args, input)?;
        let output = tokio::time::timeout(request.timeout, self.exec.run(self.host, request))
            .await
            .map_err(|_| failed(TIMED_OUT))?
            .map_err(|error| match error {
                ExecError::TimedOut => failed(TIMED_OUT),
                _ => failed("The CLI could not finish. Check the host connection."),
            })?;
        if output.code == Some(125) {
            return Err(failed(RESCAN));
        }
        if output.truncated
            || output.stopped_at_cap
            || output.code.is_none()
            || (self.family == OsFamily::Windows
                && args == ["app-server"]
                && output.code != Some(0))
        {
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

    async fn catalog(&self) -> Result<Info, CommandError> {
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
        Ok(info)
    }

    async fn check(&self, model: &str, inference: bool) -> Result<ModelCheck, CommandError> {
        if !inference {
            return Ok(self.catalog().await?.check(model));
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
                &[
                    "run",
                    "--format",
                    "json",
                    "--agent",
                    "plan",
                    "--model",
                    model,
                    TEST_PROMPT,
                ]
            }
            _ => return Err(invalid()),
        };
        Ok(provider::test_result(
            self.command,
            &self.run(args, None).await?,
        ))
    }
}
