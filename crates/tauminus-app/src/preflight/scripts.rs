// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Scripts contain no host-supplied text. Never run hc: it can start Herdr Core.
use std::borrow::Cow;
use std::fmt::Write as _;
use tauminus_domain::OsFamily;

pub const GROUPS: [&str; 9] = [
    "os",
    "shells",
    "access",
    "claude",
    "codex",
    "opencode",
    "agy",
    "other-clis",
    "runtimes",
];

/// These can be selected as custom commands. Looking up a path never runs the tool.
pub const OTHER_CLIS: &[&str] = &[
    "aider",
    "amp",
    "cline",
    "copilot",
    "cursor-agent",
    "droid",
    "goose",
    "grok",
    "hermes",
    "kilo",
    "kilocode",
    "kiro-cli",
    "mistral-vibe",
    "ollama",
    "omp",
    "pi",
    "qwen",
    "vibe",
];

#[cfg(test)]
pub(super) fn argv(family: OsFamily, group: &str) -> Vec<String> {
    argv_for(family, group, None)
}

/// The argv as an SSH exec channel must carry it. A login shell may be csh, which cannot quote
/// a newline, and the command layer refuses a word with a control character. The fixed script
/// of `sh -c <script>` is therefore sent as one word without any: `eval "$(printf %b '...')"`,
/// where the payload escapes backslash, quote and every control character as octal text, which
/// `printf` turns back into the exact script. Words after the script are untouched, so a
/// host-derived argument with a control character is still refused by the command layer.
pub(crate) fn wire_argv(argv: &[String]) -> Vec<String> {
    let mut wire = argv.to_vec();
    // The script follows `sh -c`, and for the facts read (`/usr/bin/env -i ... /bin/sh -c`, the
    // launchers of the install path) `/bin/sh -c` behind the env words. Nothing else is touched.
    let at = if argv.first().is_some_and(|w| w == "sh") {
        Some(0)
    } else if argv
        .first()
        .is_some_and(|w| w == crate::host_access::ENV_LAUNCHER)
    {
        argv.windows(2)
            .position(|w| w[0] == crate::host_access::SH_LAUNCHER && w[1] == "-c")
    } else {
        None
    };
    if let Some(at) = at
        && argv.get(at + 1).is_some_and(|flag| flag == "-c")
        && let Some(script) = argv.get(at + 2)
    {
        wire[at + 2] = wire_script(script);
    }
    wire
}

fn wire_script(script: &str) -> String {
    format!("eval \"$(printf %b '{}')\"", payload(script))
}

/// The text that `printf %b` turns back into `script`: backslash, quote and every control
/// character as escapes, so the text has no newline and no quote of its own.
pub(crate) fn payload(script: &str) -> String {
    let mut payload = String::with_capacity(script.len() * 2);
    for c in script.chars() {
        match c {
            '\\' => payload.push_str("\\\\"),
            '\'' => payload.push_str("\\047"),
            c if c.is_control() => {
                let _ = write!(payload, "\\0{:03o}", u32::from(c));
            }
            c => payload.push(c),
        }
    }
    payload
}

/// The argv of a group. A cached login shell path, when there is one, is a separate argument
/// of the script (`$1`) and never part of its text, so no host data is interpolated.
pub(super) fn argv_for(family: OsFamily, group: &str, cached: Option<&str>) -> Vec<String> {
    match family {
        OsFamily::Posix => {
            let mut argv = vec!["sh".into(), "-c".into(), posix(group)];
            if let Some(path) = cached.filter(|_| group == "shells") {
                argv.push("tauminus".into());
                argv.push(path.to_owned());
            }
            argv
        }
        OsFamily::Windows => vec![
            "powershell.exe".into(),
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
            windows(group),
        ],
    }
}

// A non-interactive SSH login often omits the user's installation directories.
// Look there only after PATH, without sourcing shell profiles or walking the filesystem.
pub const POSIX_CLI_LOOKUP: &str = r#"locate_cli() {
  candidate=$(command -v "$1") || candidate=
  case "$candidate" in
    /*) if [ -f "$candidate" ] && [ -x "$candidate" ]; then printf '%s' "$candidate"; return; fi;;
  esac
  case "$1" in tmux|herdr-core) return 1;; esac
  case "${HOME:-}" in /*) ;; *) return 1;; esac
  for bin in .local/bin .opencode/bin .agy/bin .antigravity/bin .antigravity/antigravity/bin .npm-global/bin .bun/bin .volta/bin .cargo/bin; do
    candidate=$HOME/$bin/$1
    if [ -f "$candidate" ] && [ -x "$candidate" ]; then printf '%s' "$candidate"; return; fi
  done
  return 1
}"#;

const POSIX: &str = r#"set -eu
export LC_ALL=C
found() { printf 'found\t%s\t%s\t%s\t%s\t%s\n' "$1" "$2" "$3" "$4" "$5"; }
# Stream child output to HostExec's cap. Never capture a child's output in a variable.
emit() {
  printf 'found\t%s\t%s\t' "$1" "$2"
  if [ -n "$3" ]; then
    # The version command runs once, through the stream HostExec counts: output over the
    # cap fails the group before the exit status is read. A soft shell (5th argument) may
    # reject the flag, so its status is marked and the parser decides after the cap check.
    (set +e; "$2" "$3" 2>&1 </dev/null; s=$?; [ "${5:-}" != soft ] || s=soft-$s; printf '\037%s\037' "$s") | tr '\t\r\n' '  \036'
  fi
  printf '\tunknown\t%s\n' "$4"
}
auth() {
  printf 'auth\t%s\t' "$1"
  case "$1" in
    codex) ("$2" login status 2>&1 || :) | tr '\t\r\n' '   ';;
    claude) ("$2" auth status --json 2>&1 || :) | tr '\t\r\n' '   ';;
  esac
  printf '\n'
}
discover() {
  path=$(locate_cli "$1") || return 0
  emit "$1" "$path" "$2" no
  case "$1" in codex|claude) auth "$1" "$path";; esac
}
"#;

fn posix(group: &str) -> String {
    let body: Cow<str> = match group {
        "os" => r#"os=$(uname -s); arch=$(uname -m)
printf 'found\t%s\t%s\t%s\tunknown\tno' "$os" "$arch" "$(uname -r)"
if [ "$os" = Linux ] && [ -f /etc/os-release ] && [ -r /etc/os-release ]; then
  # Read only ID as data. Its optional seventh field cannot contain record delimiters.
  awk '/^ID=/ {
    id = substr($0, 4)
    sub(/\r$/, "", id)
    if (id ~ /^".*"$/ || id ~ /^\047.*\047$/) id = substr(id, 2, length(id) - 2)
  }
  END { if (length(id) <= 64 && id ~ /^[a-z0-9._-]+$/) printf "\t%s", id }' /etc/os-release || :
fi
printf '\n'"#.into(),
        "access" => {
            r#"uid=$(id -u); user=$(id -un); groups=$(id -G); found "$user" "$uid" "$groups" unknown no
root=no; [ "$uid" != 0 ] || root=yes
found root "$root" '' unknown no"#
            .into()
        }
        "shells" => shells_body(),
        "claude" => "discover claude --version".into(),
        "codex" => "discover codex --version".into(),
        "opencode" => "discover opencode --version".into(),
        "agy" => "discover agy --version".into(),
        "other-clis" => format!("for cli in {}; do discover \"$cli\" ''; done", OTHER_CLIS.join(" ")).into(),
        "runtimes" => "discover tmux -V\ndiscover herdr-core --version".into(),
        _ => unreachable!("fixed probe group"),
    };
    format!("{POSIX}\n{POSIX_CLI_LOOKUP}\n{body}\n")
}

/// Every shell name the POSIX probe looks up on PATH, in one place. The login shell and
/// the absolute entries of /etc/shells are discovered on top of these.
///
/// Excluded on purpose: `busybox` is a multi-call binary, not a shell (its shells are the
/// `sh` and `ash` names it is linked as, which are listed). `nologin`, `false` and `tmux`
/// can appear in /etc/shells; they are shells only by that file's say, so they are listed
/// without a version and no flag is run on them.
pub(super) const POSIX_SHELLS: [&str; 22] = [
    "sh", "bash", "dash", "ksh", "mksh", "pdksh", "oksh", "zsh", "fish", "csh", "tcsh", "rbash",
    "nu", "elvish", "xonsh", "ash", "yash", "posh", "es", "rc", "scsh", "pwsh",
];

/// Shells whose `--version` is known to exit 0 everywhere they exist. Every other name of
/// [`POSIX_SHELLS`] is asked too, but may reject the flag (dash and ash have no version
/// command, sh may be dash, csh may be BSD csh), so its status is judged afterwards.
pub(super) const HARD_VERSION_SHELLS: [&str; 4] = ["bash", "zsh", "fish", "pwsh"];

fn shells_body() -> Cow<'static, str> {
    let soft: Vec<_> = POSIX_SHELLS
        .iter()
        .filter(|name| !HARD_VERSION_SHELLS.contains(name))
        .copied()
        .collect();
    let template = r#"login=${SHELL:-}
# The cached login shell, when one is passed as $1: tested here, in the counted stream, so a
# shell that was removed is dropped only when this run proves it is gone.
for cached in "$@"; do
  if [ -f "$cached" ] && [ -x "$cached" ]; then printf 'cached\tyes\n'; else printf 'cached\tno\n'; fi
done
nl='
'
# One bounded lookup for the account database. The command runs once, and its output and
# its exit status travel in one stream cut at 4100 bytes by dd before anything is held in
# memory: a status marker that never arrives means the output overflowed. Exactly one
# outcome is printed: found (exit 0 and a parseable entry), missing (the documented
# not-found status with no entry), overflow, or failed (anything else, whatever the output).
lookup() {
  out=$( { set +e; "$@" 2>&1 </dev/null; printf '\n%s' "rc=$?"; } | dd bs=1 count=4100 2>/dev/null )
  case "$out" in
    *"${nl}rc="[0-9]*)
      rc=${out##*"${nl}"rc=}; body=${out%"${nl}"rc=*}; over=no
      while [ "${body%"$nl"}" != "$body" ]; do body=${body%"$nl"}; done;;
    *) rc=; body=; over=yes;;
  esac
}
outcome=missing; body=
if command -v getent >/dev/null 2>&1; then
  lookup getent passwd "$(id -u)"
  if [ "$over" = yes ]; then outcome=overflow
  elif [ "$rc" = 0 ]; then
    case "$body" in *:*) outcome=found; login=${body##*:};; *) outcome=failed;; esac
  elif [ "$rc" = 2 ] && [ -z "$body" ]; then outcome=missing
  else outcome=failed; fi
elif command -v dscl >/dev/null 2>&1; then
  lookup dscl . -read "/Users/$(id -un)" UserShell
  if [ "$over" = yes ]; then outcome=overflow
  elif [ "$rc" = 0 ]; then
    case "$body" in "UserShell: "*) outcome=found; login=${body#UserShell: };; *) outcome=failed;; esac
  else
    case "$body" in
      *eDSRecordNotFound*|*"No such key"*) outcome=missing;;
      *) outcome=failed;;
    esac
  fi
fi
printf 'account\t%s\t' "$outcome"
printf '%s' "$body" | tr '\t\r\n' '   '
printf '\n'
seen='|'
shell() {
  name=$1
  [ -n "$name" ] || return 0
  path=$(command -v "$name") || return 0
  case "$path" in /*) ;; *) return 0;; esac
  [ -x "$path" ] || return 0
  case "$seen" in *"|$path|"*) return 0;; esac
  seen="$seen$path|"
  is_login=no; [ "$path" != "$login" ] || is_login=yes
  flag=; kind=
  case "${path##*/}" in
    @HARD@) flag=--version;;
    @SOFT@) flag=--version; kind=soft;;
  esac
  emit "${path##*/}" "$path" "$flag" "$is_login" "$kind"
}
for name in "$login" @NAMES@; do shell "$name"; done
if [ -r /etc/shells ]; then
  while IFS= read -r name; do
    case "$name" in /*) shell "$name";; esac
  done < /etc/shells
fi"#;
    template
        .replace("@HARD@", &HARD_VERSION_SHELLS.join("|"))
        .replace("@SOFT@", &soft.join("|"))
        .replace("@NAMES@", &POSIX_SHELLS.join(" "))
        .into()
}

/// The status a Windows script reports for a tool that wrote more than the script's
/// 4000-byte limit (stdout and stderr together). Probe fields hold 4096 bytes at most,
/// so such a tool cannot yield a record.
///
/// Windows PowerShell splits native output into lines before any pipeline stage sees
/// it, so a tool printing past the cap without a newline would be buffered whole.
/// `Native` reads the raw pipes in blocks and stops the tool at the limit, before any
/// text is parsed.
pub(super) const OVER_CAP: &str = "over-cap";

// Module autoloading is off and only PowerShell's own modules are loaded. A command
// PowerShell has not loaded (a utility cmdlet on first use, or a tool name with an extension
// that is not installed) is otherwise looked up in every module on `PSModulePath`, and the
// module that answers is imported. Windows PowerShell imports a module such as
// `AWSPowerShell` just to list its commands, about ten seconds on every run, and a host
// module that exports one of these names would run inside the probe. The explanation stays
// out of the script, which travels on a command line.
const WINDOWS: &str = r#"$ErrorActionPreference = 'Stop'
$PSModuleAutoLoadingPreference = 'None'
Import-Module ([IO.Path]::Combine($PSHOME, 'Modules', 'Microsoft.PowerShell.Utility')), ([IO.Path]::Combine($PSHOME, 'Modules', 'Microsoft.PowerShell.Management'))
$deadline = [DateTime]::UtcNow.AddSeconds(10)
[Console]::OutputEncoding = New-Object System.Text.UTF8Encoding($false)
function Clean($value) { ("$value" -replace '[\t\r]', ' ') -replace '\n', [string][char]30 }
function Found($name, $path, $version, $signed = 'unknown', $login = 'no') {
  [Console]::WriteLine("found`t$name`t$path`t$version`t$signed`t$login")
}
# Fixed flags and simple values need no quoting. In particular cmd.exe parses /c's
# command specially: a quoted "ver" becomes a literal command name, not its builtin.
# Everything containing spaces or shell metacharacters still takes the quoted path.
function Quote($value) { if ("$value" -match '^[A-Za-z0-9_./:=+-]+$') { return "$value" }; [string][char]34 + ("$value" -replace [string][char]34, ('\' + [char]34)) + [char]34 }
function Native($path, $arguments) {
  $limit = 4000
  $unit = [char]31
  # The one launcher of every tool. The resolved path decides how it starts; the argument
  # vector is always one of the fixed arrays of this script, never text from the host.
  $extension = [System.IO.Path]::GetExtension("$path").ToLowerInvariant()
  $parts = (@($arguments) | ForEach-Object { Quote $_ }) -join ' '
  $file = $path
  $line = $parts
  if ($extension -eq '.exe' -or $extension -eq '.com') {
  } elseif ($extension -eq '.cmd' -or $extension -eq '.bat') {
    # A shim such as an npm opencode.cmd cannot start without cmd.exe. A path that cmd.exe
    # would expand or split is refused rather than quoted.
    if ("$path" -match '[%\r\n]' -or "$path".Contains([string][char]34)) {
      return "$unit" + 'not-runnable' + "$unit"
    }
    $file = $env:ComSpec
    if (!$file) { $file = 'cmd.exe' }
    $line = '/d /s /c ' + [char]34 + (Quote $path) + ' ' + $parts + [char]34
  } elseif ($extension -eq '.ps1') {
    # No policy bypass, and no guess about the policy either: PowerShell enforces it when the
    # script runs, so a trusted signed shim still works under AllSigned. A refusal is
    # recognized afterwards from PowerShell's own message.
    $file = 'powershell.exe'
    $line = '-NoLogo -NoProfile -NonInteractive -File ' + (Quote $path) + ' ' + $parts
  } elseif ($extension -eq '' -and $PSVersionTable.PSEdition -eq 'Core' -and -not $IsWindows -and (Test-Path -LiteralPath $path -PathType Leaf)) {
    # PowerShell on Linux or macOS runs a native program by its extensionless path, and
    # only an existing file whose mode allows it to run.
    $item = Get-Item -LiteralPath $path
    if ($item.PSObject.Properties['UnixFileMode'] -and -not ("$($item.UnixFileMode)" -match 'Execute')) {
      return "$unit" + 'not-runnable' + "$unit"
    }
  } else {
    return "$unit" + 'not-runnable' + "$unit"
  }
  try {
    $info = New-Object System.Diagnostics.ProcessStartInfo
    $info.FileName = $file
    $info.Arguments = $line
    $info.UseShellExecute = $false
    $info.CreateNoWindow = $true
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    $process = [System.Diagnostics.Process]::Start($info)
  } catch { return "$unit" + 'spawn-failed' + "$unit" }
  $stream = @($process.StandardOutput.BaseStream, $process.StandardError.BaseStream)
  $buffer = @((New-Object byte[] 4096), (New-Object byte[] 4096))
  $pending = @($stream[0].ReadAsync($buffer[0], 0, 4096), $stream[1].ReadAsync($buffer[1], 0, 4096))
  $captured = New-Object System.IO.MemoryStream
  $over = $false
  $late = $false
  while (-not $over) {
    $live = @(0, 1 | Where-Object { $null -ne $pending[$_] })
    if ($live.Count -eq 0) { break }
    $tasks = [System.Threading.Tasks.Task[]]@($live | ForEach-Object { $pending[$_] })
    # One deadline for every tool of the script, inside HostExec's own 15 s.
    $left = [int][Math]::Max(0, ($deadline - [DateTime]::UtcNow).TotalMilliseconds)
    $slot = [System.Threading.Tasks.Task]::WaitAny($tasks, $left)
    if ($slot -lt 0) { $late = $true; break }
    $i = $live[$slot]
    $count = $pending[$i].Result
    if ($count -le 0) { $pending[$i] = $null; continue }
    $room = [int]($limit - $captured.Length)
    if ($count -gt $room) { $captured.Write($buffer[$i], 0, $room); $over = $true; break }
    $captured.Write($buffer[$i], 0, $count)
    $pending[$i] = $stream[$i].ReadAsync($buffer[$i], 0, 4096)
  }
  $text = Clean ([System.Text.Encoding]::UTF8.GetString($captured.ToArray()))
  if ($over -or $late) {
    try { $process.Kill() } catch { }
    if ($over) { $status = 'over-cap' } else { $status = 'timed-out' }
  } else {
    $process.WaitForExit()
    $status = "$($process.ExitCode)"
    # Only PowerShell's own security exception, raised before the script body ran, counts
    # as a policy refusal. Any other failure of the shim stays an ordinary failed check.
    if ($extension -eq '.ps1' -and $status -ne '0' -and $text -match 'PSSecurityException') {
      $status = 'blocked-by-policy'
    }
  }
  return $text + ' ' + $unit + $status + $unit
}
function Emit($name, $path, $arguments, $login = 'no') {
  [Console]::Write("found`t$name`t$path`t")
  [Console]::Write((Native $path $arguments))
  [Console]::WriteLine("`tunknown`t$login")
}
"#;

/// Shared by preflight and explicit CLI checks. Only absolute local paths are eligible.
pub const WINDOWS_CLI_LOOKUP: &str = r"function LocateCli($name) {
  # Every match, then one by a fixed preference: a real executable, then the command
  # shims, and a PowerShell script last because an execution policy may refuse it while a
  # .cmd shim of the same package still runs.
  $command = $null
  foreach ($wanted in @('.exe','.com','.cmd','.bat','.ps1')) {
    # Explicit extensions keep the preference deterministic even without PATHEXT.
    $command = Get-Command ($name + $wanted) -All -CommandType Application,ExternalScript -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($command) { break }
  }
  if ($command) { return $command.Source }
  if ($name -in @('tmux','herdr-core')) { return }
  $homeDir = [Environment]::GetFolderPath('UserProfile')
  $appData = [Environment]::GetFolderPath('ApplicationData')
  $localData = [Environment]::GetFolderPath('LocalApplicationData')
  $bins = @(
    [IO.Path]::Combine($homeDir,'.local\bin'),
    [IO.Path]::Combine($homeDir,'.opencode\bin'),
    [IO.Path]::Combine($homeDir,'.agy\bin'),
    [IO.Path]::Combine($homeDir,'.antigravity\bin'),
    [IO.Path]::Combine($homeDir,'.antigravity\antigravity\bin'),
    [IO.Path]::Combine($homeDir,'.bun\bin'),
    [IO.Path]::Combine($homeDir,'.cargo\bin'),
    [IO.Path]::Combine($homeDir,'scoop\shims'),
    [IO.Path]::Combine($appData,'npm'),
    [IO.Path]::Combine($localData,'agy\bin'),
    [IO.Path]::Combine($localData,'Volta\bin'),
    [IO.Path]::Combine($localData,'pnpm'),
    [IO.Path]::Combine($localData,'Programs\Antigravity\bin')
  )
  foreach ($bin in $bins) {
    if ($bin -notmatch '^[a-z]:[\\/]') { continue }
    foreach ($ext in @('.exe','.com','.cmd','.bat','.ps1')) {
      $candidate = [IO.Path]::Combine($bin, $name + $ext)
      if ([IO.File]::Exists($candidate)) { return $candidate }
    }
  }
}";

const WINDOWS_DISCOVER: &str = r#"function Discover($name, $flag) {
  $path = LocateCli $name
  if (!$path) { return }
  if (!$flag) { Found $name $path ''; return }
  if ($name -eq 'claude') {
    $version = Native $path @($flag)
    # Native appends its own status after the tool's output. A failed
    # version cannot yield a usable record. Keep the failure, skip auth.
    $status = $version.Split([char]31)[-2]
    if ($status -ne '0') {
      Found $name $path ([string][char]31 + $status + [char]31)
      return
    }
    Found $name $path $version
  } else { Emit $name $path @($flag) }
  if ($name -in @('claude','codex')) {
    [Console]::Write("auth`t$name`t")
    if ($name -eq 'claude') { [Console]::Write((Native $path @('auth','status','--json'))) }
    else { [Console]::Write((Native $path @('login','status'))) }
    [Console]::WriteLine()
  }
}
"#;

/// The helper functions every Windows script starts with.
#[cfg(test)]
pub(super) fn windows_prelude() -> &'static str {
    WINDOWS
}

pub(super) fn windows(group: &str) -> String {
    let extra;
    let body = match group {
        "os" => {
            "Found Windows $env:PROCESSOR_ARCHITECTURE ([Environment]::OSVersion.Version.ToString())"
        }
        "access" => {
            "Found ([Environment]::UserName) ([Security.Principal.WindowsIdentity]::GetCurrent().User.Value) ''; $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent()); Found administrator ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator).ToString()) ''"
        }
        "shells" => {
            r"$comspec = ([string]$env:COMSPEC).Replace('/', '\')
foreach ($name in @('cmd.exe', 'powershell.exe', 'pwsh.exe', 'bash.exe', 'zsh.exe', 'fish.exe')) {
  $command = Get-Command $name -All -CommandType Application -ErrorAction SilentlyContinue |
    Where-Object {
      $candidate = $_.Source.Replace('/', '\')
      $candidate -notmatch '(?i)\\AppData\\Local\\Microsoft\\WindowsApps\\' -and
        !($name -eq 'bash.exe' -and $candidate -match '(?i)\\System32\\bash.exe$')
    } | Select-Object -First 1
  if (!$command) { continue }
  $path = $command.Source
  if ($name -eq 'cmd.exe') { $arguments = @('/d','/c','ver') }
  elseif ($name -eq 'powershell.exe') { $arguments = @('-NoProfile','-NonInteractive','-Command','$PSVersionTable.PSVersion.ToString()') }
  else { $arguments = @('--version') }
  $login = 'no'; if ($path.Replace('/', '\') -eq $comspec) { $login = 'yes' }
  Emit $name $path $arguments $login
}"
        }
        "claude" => "Discover claude --version",
        "codex" => "Discover codex --version",
        "opencode" => "Discover opencode --version",
        "agy" => "Discover agy --version",
        "other-clis" => {
            extra = format!(
                "foreach ($cli in @('{}')) {{ Discover $cli '' }}",
                OTHER_CLIS.join("','")
            );
            &extra
        }
        "runtimes" => "Discover tmux -V\nDiscover herdr-core --version",
        _ => unreachable!("fixed probe group"),
    };
    format!("{WINDOWS}\n{WINDOWS_CLI_LOOKUP}\n{WINDOWS_DISCOVER}\n{body}\nexit 0\n")
}
