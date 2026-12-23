// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Scripts contain no host-supplied text.
use std::borrow::Cow;
use std::fmt::Write as _;
use tauminus_domain::OsFamily;

pub(super) const GROUPS: [&str; 7] = [
    "os", "shells", "access", "claude", "codex", "opencode", "gemini",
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
  path=$(command -v "$1") || return 0
  case "$path" in /*) ;; *) return 0;; esac
  [ -x "$path" ] || return 0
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
        "gemini" => "discover gemini --version".into(),
        _ => unreachable!("fixed probe group"),
    };
    format!("{POSIX}\n{body}\n")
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
    # A shim such as an npm gemini.cmd cannot start without cmd.exe. A path that cmd.exe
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
function Discover($name, $flag) {
  # Every match, then one by a fixed preference: a real executable, then the command
  # shims, and a PowerShell script last because an execution policy may refuse it while a
  # .cmd shim of the same package still runs.
  $command = $null
  foreach ($wanted in @('.exe','.com','.cmd','.bat','.ps1')) {
    # Explicit extensions keep the preference deterministic even without PATHEXT.
    $command = Get-Command ($name + $wanted) -All -CommandType Application,ExternalScript -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($command) { break }
  }
  if (!$command) { return }
  # The full path, as the inventory spells it: a `PATH` entry with `/`, `..` or a short name
  # gives the same file one spelling in both checks.
  $path = [IO.Path]::GetFullPath($command.Source)
  Emit $name $path @($flag)
  if ($name -in @('claude','codex')) {
    [Console]::Write("auth`t$name`t")
    if ($name -eq 'claude') { [Console]::Write((Native $path @('auth','status','--json'))) }
    else { [Console]::Write((Native $path @('login','status'))) }
    [Console]::WriteLine()
  }
}
"#;

/// The argv of the agent CLI inventory. Its script lists every file on `PATH` named like a
/// catalog command and reads bounded metadata next to it; it starts none of them. Like the
/// groups, it holds no host-supplied text: the command names are the catalog's own.
pub(super) fn agents_argv(family: OsFamily) -> Vec<String> {
    let commands = tauminus_domain::agent_inventory::commands().join(" ");
    match family {
        OsFamily::Posix => vec![
            "sh".into(),
            "-c".into(),
            POSIX_AGENTS.replace("@COMMANDS@", &commands),
        ],
        OsFamily::Windows => {
            let list = tauminus_domain::agent_inventory::commands()
                .iter()
                .map(|c| format!("'{c}'"))
                .collect::<Vec<_>>()
                .join(",");
            vec![
                "powershell.exe".into(),
                "-NoLogo".into(),
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-Command".into(),
                format!(
                    "{WINDOWS}\n{}\nexit 0\n",
                    WINDOWS_AGENTS.replace("@COMMANDS@", &list)
                ),
            ]
        }
    }
}

/// The largest `package.json` the inventory reads, and the largest shim it parses.
pub(super) const PACKAGE_CAP: usize = 16384;

/// One record per file on `PATH` named like a catalog command:
/// `agent  command  path  state  target  runner  package  product  version`, where `state` is
/// self, ok, missing, denied or unknown; `runner` is native, script, python or `-`, from the
/// program the first line of the target names; `package` is the target's
/// npm `package.json` as one line, or `-`, `big` or `denied`. The last two fields are empty
/// here: only Windows has version resources. Nothing found is started: `dd` reads 128 bytes.
const POSIX_AGENTS: &str = r#"export LC_ALL=C
set -f
# The package.json of the npm package root $1, in $pkg, as one line of ASCII: a byte outside
# it is dropped, as a package's name and version are ASCII. Every file at most 16 KiB and all
# of them at most 512 KiB together ($left); past either, big.
meta() {
  f=$1/package.json
  if [ ! -e "$f" ]; then pkg=-
  elif [ ! -f "$f" ] || [ ! -r "$f" ]; then pkg=denied
  else
    size=$(wc -c < "$f" 2>/dev/null | tr -d ' ') || size=
    case "$size" in ''|*[!0-9]*) pkg=denied;; *)
      if [ "$size" -gt 16384 ] || [ "$size" -gt "$left" ]; then pkg=big
      else left=$((left - size)); pkg=$(tr '\t\r\n' '   ' < "$f" | tr -d '\200-\377'); fi;;
    esac
  fi
}
# The npm package root of the target $1, in $r: the components after its last node_modules.
root_of() {
  r=
  case "$1" in */node_modules/*)
    rest=${1##*/node_modules/}; base=${1%"$rest"}
    case "$rest" in
      @*/*/*) scope=${rest%%/*}; tail=${rest#*/}; r=$base$scope/${tail%%/*};;
      @*) ;;
      */*) r=$base${rest%%/*};;
    esac;;
  esac
}
# The canonical path of $1, in $c, or nothing.
canon() {
  c=$(readlink -f -- "$1" 2>/dev/null) || c=$(realpath -- "$1" 2>/dev/null) || c=
  case "$c" in /*) ;; *) c=;; esac
}
# Where the link $1 leads when canon cannot tell, in $c: canon gives nothing once a parent of
# the target is gone or cannot be searched. The path is resolved as the kernel does, one
# component at a time from the root: every link met on the way, a linked directory included,
# is replaced by what it names (at most 40 links), and `..` then leaves the real directory, not
# the spelled one. Once the path reached is not a directory the account can search, or the next
# component does not exist, the rest is kept as written, `..` included: the kernel would stop
# there too. A loop, or a link readlink cannot read, gives nothing.
follow() {
  c= rest=${1#/} hops=0
  while [ -n "$rest" ]; do
    case "$rest" in */*) part=${rest%%/*}; rest=${rest#*/};; *) part=$rest; rest=;; esac
    case "$part" in ''|.) continue;; esac
    if { [ -n "$c" ] && { [ ! -d "$c" ] || [ ! -x "$c" ]; }; } ||
      { [ "$part" != .. ] && [ ! -e "$c/$part" ] && [ ! -L "$c/$part" ]; }; then
      c=$c/$part${rest:+/$rest}
      break
    fi
    if [ "$part" = .. ]; then c=${c%/*}; continue; fi
    if [ -L "$c/$part" ]; then
      hops=$((hops + 1))
      [ "$hops" -le 40 ] || { c=; return 0; }
      next=$(readlink -- "$c/$part" 2>/dev/null) || next=
      case "$next" in '') c=; return 0;; /*) c=;; esac
      rest=${next#/}${rest:+/$rest}
    else
      c=$c/$part
    fi
  done
  c=${c:-/}
}
# The state of a target $1 that does not exist for this account, in $state: denied when the
# nearest path above it that exists is a directory the account cannot search, else missing (a
# component gone, or a regular file where a directory should be).
gone() {
  d=${1%/*}
  while [ -n "$d" ] && [ ! -e "$d" ]; do d=${d%/*}; done
  if [ -n "$d" ] && [ -d "$d" ] && [ ! -x "$d" ]; then state=denied; else state=missing; fi
}
# The next blank-separated word of $line, in $w, taken off $line. No file is written.
word() {
  line=${line#"${line%%[![:blank:]]*}"}
  w=${line%%[[:blank:]]*}
  line=${line#"$w"}
}
item() {
  state=self t=$2
  if [ -L "$2" ]; then
    canon "$2"
    [ -n "$c" ] || follow "$2"
    t=$c
    if [ -z "$t" ]; then state=unknown
    elif [ ! -e "$t" ]; then gone "$t"
    elif [ ! -f "$t" ]; then return 0
    elif [ ! -r "$t" ]; then state=denied
    else state=ok; fi
  else
    # The same file through a linked directory (/bin to /usr/bin) is one install.
    canon "$2"; [ -z "$c" ] || t=$c
    [ -r "$2" ] || state=denied
  fi
  case "$t" in *[[:cntrl:]]*) t=; state=unknown;; esac
  runner=- pkg=-
  if [ "$state" = ok ] || [ "$state" = self ]; then
    first=$(dd if="$t" bs=128 count=1 2>/dev/null | tr -d '\000' | head -n 1) || first=
    case "$first" in
      '#!'*)
        # The program the line names, by its own file name, after `env` and its options:
        # an interpreter whose path merely contains `bun` (/home/ubuntu/...) is not Bun.
        line=${first#??}
        word; prog=$w
        if [ "${prog##*/}" = env ]; then
          word
          while case "$w" in -*|*=*) true;; *) false;; esac; do word; done
          prog=$w
        fi
        case "${prog##*/}" in
          node|nodejs|node[0-9]*|bun) runner=script;;
          python|python[0-9]*) runner=python;;
        esac;;
      *) runner=native;;
    esac
    root_of "$t"
    [ -z "$r" ] || meta "$r"
  fi
  printf 'agent\t%s\t%s\t%s\t%s\t%s\t%s\t\t\n' "$1" "$2" "$state" "$t" "$runner" "$pkg"
}
seen=: dirs=0 left=524288
oldifs=$IFS; IFS=:; set -- $PATH; IFS=$oldifs
for dir do
  case "$dir" in /*) ;; *) continue;; esac
  while case "$dir" in ?*/) true;; *) false;; esac; do dir=${dir%/}; done
  case "$dir" in *[[:cntrl:]]*) continue;; esac
  case "$seen" in *":$dir:"*) continue;; esac
  seen=$seen$dir:
  dirs=$((dirs + 1))
  # More directories than the scan reads: fail rather than list part as if it were all.
  [ "$dirs" -le 256 ] || { echo toomany; exit 0; }
  for name in @COMMANDS@; do
    p=$dir/$name
    [ ! -d "$p" ] || continue
    if [ -L "$p" ] || { [ -f "$p" ] && [ -x "$p" ]; }; then item "$name" "$p"; fi
  done
done
"#;

/// The Windows inventory, with the same records as [`POSIX_AGENTS`]. A `.exe` or `.com` is the
/// program, or a symbolic link to it; a `.cmd`, `.bat` or `.ps1` is followed only when it is an
/// npm-style shim of at most 16 KiB naming one file under its own directory. Nothing off a drive
/// is opened: before any file is looked up, every directory above it is walked from the drive
/// one component at a time, and every link met there or on the file itself (the `.exe`, a
/// shim's target, a package directory or its `package.json`, and each further hop) is read
/// from its own entry. The path it names must be on a drive (`C:\...`), as `PATH` entries must;
/// a UNC share, in either spelling Windows `PowerShell` gives, a device path or another kind of
/// reparse point leaves that file unread, with state unknown or no package. A `PATH` entry that
/// leads off the drives is skipped. A target is spelled from the `PATH` directory with its links
/// followed, so two spellings of one folder give one installation; a short name (`PROGRA~1`)
/// is expanded only once every folder above it is checked, and a link whose kind cannot be
/// read is not walked through. A shim that is itself a link
/// is not read at all. A program that is a uv trampoline is followed to the interpreter its
/// last bytes name, run as `python`; its tool environment names the package. A native target's
/// version resource gives the last two fields. A run past
/// the shared deadline prints `late` instead of a partial list.
const WINDOWS_AGENTS: &str = r#"$script:left = 524288
# Whether a followed path is on a drive. A UNC share or a device path is never opened.
function OnDrive($target) { return $target -match '^[A-Za-z]:\\' }
# Whether $file is a link or another reparse point, from its own entry: what it names is not
# opened. A file that cannot be read is not one; State reports it.
function IsLink($file) {
  try { return ([IO.File]::GetAttributes($file) -band [IO.FileAttributes]::ReparsePoint) -ne 0 }
  catch { return $false }
}
# The text the symbolic link or junction $file names, or nothing for another kind of reparse
# point (an app execution alias, a cloud placeholder) or a name off the drives. Windows
# PowerShell 5.1 strips only `\??\` from the stored name, so a link to `\\server\share` reads
# `UNC\server\share`, which is not rooted and would otherwise join the link's folder.
function LinkText($file) {
  $item = Get-Item -LiteralPath $file -Force
  if ($item.LinkType -ne 'SymbolicLink' -and $item.LinkType -ne 'Junction') { return $null }
  $text = [string]@($item.Target)[0]
  if (!$text -or $text -match '^(\\\\|\\\?\?\\|\\\\\?\\|UNC\\|GLOBALROOT\\|Volume\{)') { return $null }
  return $text
}
# The full path of $path by its text alone: `.`, `..` and repeated separators fold, and a
# short name such as `PROGRA~1` stays as written. GetFullPath expands a short name by looking
# it up, through every folder above it, so with `~` hidden it looks nothing up. A short name
# is expanded only on a path the walk has checked.
function Lexical($path) {
  $mark = [string][char]0xE000
  return [IO.Path]::GetFullPath($path.Replace('~', $mark)).Replace($mark, '~')
}
# The full path a link in $dir names by $text, or nothing when that is not on a drive. The
# check comes first, and the path is folded by its text alone: nothing under it is looked up.
function Hop($dir, $text) {
  if (!$text -or $text -match '^(UNC\\|GLOBALROOT\\|Volume\{)') { return $null }
  if ([IO.Path]::IsPathRooted($text)) { $full = $text } else { $full = [IO.Path]::Combine($dir, $text) }
  if (!(OnDrive $full)) { return $null }
  return Lexical $full
}
# Whether a junction's whole text names the root of a local volume, as a volume mounted in a
# folder (a second disk, a Dev Drive) does: that folder is the volume's root, on this machine.
function MountedVolume($text) {
  return [bool]($text -match '^(\\\\\?\\)?Volume\{[0-9A-Fa-f-]{36}\}\\$')
}
# Whether Real walks into the reparse point $dir as an ordinary directory: a volume mounted in
# it, or a kind that is no link at all (a cloud-synced folder such as OneDrive's, deduplicated
# data), whose contents are where they are spelled. Hop still refuses such text as a link target.
# A link whose kind cannot be read is not passable: `LinkType` reads empty when the read fails
# (a link that denies it, such as `C:\Users\All Users`), so the kind is read directly.
function Passable($dir) {
  try {
    $item = Get-Item -LiteralPath $dir -Force
    $type = [Microsoft.PowerShell.Commands.InternalSymbolicLinkLinkCodeMethods]::GetLinkType([psobject]$item)
  } catch { return $false }
  if ($type -ne 'SymbolicLink' -and $type -ne 'Junction') { return $true }
  return ($type -eq 'Junction' -and (MountedVolume ([string]@($item.Target)[0])))
}
# The directory $path really is, every link on it followed one component at a time from the
# drive (at most 40), each hop checked before anything under it is looked up; nothing when one
# leaves the drives or cannot be read. From the first component that does not exist, the rest
# is kept as written. Short names are expanded only on the checked result, so a short and a
# long spelling of one folder give one directory.
function Real($path) {
  if (!$path -or !(OnDrive $path)) { return $null }
  $full = Lexical $path
  $c = $full.Substring(0, 2)
  $rest = New-Object Collections.Generic.List[string]
  $rest.AddRange([string[]]@($full.Substring(3).Split('\') | Where-Object { $_ }))
  $hops = 0
  while ($rest.Count) {
    $part = $rest[0]; $rest.RemoveAt(0)
    if ($part -eq '.') { continue }
    if ($part -eq '..') { $at = $c.LastIndexOf('\'); if ($at -ge 2) { $c = $c.Substring(0, $at) }; continue }
    $next = $c + '\' + $part
    if ((IsLink $next) -and !(Passable $next)) {
      if (++$hops -gt 40) { return $null }
      $text = LinkText $next
      $to = Hop ($c + '\') $text
      if (!$to) { return $null }
      $parts = [string[]]@($to.Substring(3).Split('\') | Where-Object { $_ })
      $c = $to.Substring(0, 2)
      $rest.InsertRange(0, $parts)
    } else { $c = $next }
  }
  if ($c.Length -eq 2) { return $c + '\' }
  return [IO.Path]::GetFullPath($c)
}
# Where $path leads once every link on it is followed, at most 8: before each file is looked
# up, every directory above it is walked by Real, so a directory link off the drives is never
# opened. The directories keep their spelling, which names an npm package that is a junction;
# a link's own text is read against the real directory, as Windows reads it.
function Resolve($path) {
  $p = $path
  for ($i = 0; $i -lt 8; $i++) {
    $parent = Real ([IO.Path]::GetDirectoryName($p))
    if (!$parent) { return $null }
    # Every folder above $p is checked: its short names may be expanded now.
    if (!(IsLink $p)) { return [IO.Path]::GetFullPath($p) }
    $p = Hop $parent (LinkText $p)
    if (!$p) { return $null }
  }
  return $null
}
function Meta($root) {
  try {
    $folder = Resolve $root
    if (!$folder) { return 'denied' }
    $file = Resolve ([IO.Path]::Combine($folder, 'package.json'))
    if (!$file) { return 'denied' }
    $info = New-Object IO.FileInfo($file)
    if (!$info.Exists) { return '-' }
    if ($info.Length -gt 16384 -or $info.Length -gt $script:left) { return 'big' }
    $script:left -= $info.Length
    return ([IO.File]::ReadAllText($file) -replace '[\t\r\n]', ' ')
  } catch { return 'denied' }
}
function State($target) {
  try {
    $null = [IO.File]::GetAttributes($target)
    if ([IO.Directory]::Exists($target)) { return 'missing' }
    $stream = [IO.File]::Open($target, 'Open', 'Read', 'ReadWrite')
    $stream.Dispose()
    return 'ok'
  } catch {
    $e = $_.Exception
    while ($e.InnerException) { $e = $e.InnerException }
    if ($e -is [IO.FileNotFoundException] -or $e -is [IO.DirectoryNotFoundException]) { return 'missing' }
    if ($e -is [UnauthorizedAccessException] -or $e -is [IO.IOException]) { return 'denied' }
    return 'unknown'
  }
}
# The interpreter a uv trampoline names, or nothing. uv's console-script `.exe` ends with the
# interpreter's path, its length as a little-endian u32, then `UVSC`; only those last bytes
# are read, never the program run.
function UvPython($file) {
  if ($script:left -lt 1032) { return $null }
  try {
    $stream = [IO.File]::Open($file, 'Open', 'Read', 'ReadWrite')
    try {
      if ($stream.Length -lt 16) { return $null }
      $tail = New-Object byte[] 8
      $null = $stream.Seek(-8, 'End')
      if ($stream.Read($tail, 0, 8) -ne 8) { return $null }
      if ([Text.Encoding]::ASCII.GetString($tail, 4, 4) -ne 'UVSC') { return $null }
      $length = [BitConverter]::ToUInt32($tail, 0)
      if ($length -lt 1 -or $length -gt 1024 -or $length + 8 -gt $stream.Length) { return $null }
      $bytes = New-Object byte[] $length
      $null = $stream.Seek(-8 - [long]$length, 'End')
      if ($stream.Read($bytes, 0, $length) -ne $length) { return $null }
      $script:left -= $length + 8
      $text = (New-Object Text.UTF8Encoding($false, $true)).GetString($bytes)
      if ($text -notmatch '(^|\\)pythonw?\.exe$' -or $text -match '[\x00-\x1f]') { return $null }
      return $text
    } finally { $stream.Dispose() }
  } catch { return $null }
}
function RootOf($target) {
  $at = $target.ToLowerInvariant().LastIndexOf('\node_modules\')
  if ($at -lt 0) { return $null }
  $base = $target.Substring(0, $at + 14)
  $parts = $target.Substring($at + 14).Split('\')
  if ($parts[0].StartsWith('@')) {
    if ($parts.Count -lt 3) { return $null }
    return $base + $parts[0] + '\' + $parts[1]
  }
  if ($parts.Count -lt 2) { return $null }
  return $base + $parts[0]
}
# $path as spelled on PATH, and $real, the directory it is in with its links followed: one
# installation reached through two spellings of a folder (a version manager's `current`
# junction) gets one target.
function Item($name, $path, $real) {
  $state = 'self'; $runner = '-'
  $pkg = '-'; $product = ''; $version = ''
  $dir = $real
  $target = [IO.Path]::Combine($real, [IO.Path]::GetFileName($path))
  $extension = [IO.Path]::GetExtension($path).ToLowerInvariant()
  try {
    if ($extension -eq '.exe' -or $extension -eq '.com') {
      $runner = 'native'
      if (IsLink $path) {
        $target = Resolve $target
        if ($target) { $state = State $target } else { $target = ''; $state = 'unknown' }
      } else {
        $state = State $path
        if ($state -eq 'ok') {
          $state = 'self'
          # A uv trampoline starts the interpreter of its tool environment, which names it.
          $python = UvPython $path
          if ($python) {
            $first = Hop $dir $python
            if ($first) { $first = Resolve $first }
            if ($first) { $target = $first; $state = State $first; $runner = 'python' }
          }
        }
      }
    } else {
      $state = 'unknown'; $target = ''
      $info = New-Object IO.FileInfo($path)
      # A shim that is a link is left unread: its text may lie on a share, and its own length
      # says nothing of the file it names.
      if (!(IsLink $path) -and $info.Length -le 16384) {
        $text = [IO.File]::ReadAllText($path)
        if ($extension -eq '.ps1') {
          $found = [regex]::Matches($text, '"\$basedir/([^"$`]+)"')
          $node = $text.Contains('node$exe')
        } else {
          $found = [regex]::Matches($text, '"%(?:~dp0|dp0%)\\([^"%]+)"')
          $node = $text.Contains('%_prog%') -or $text -match '(?im)node(\.exe)?"?\s+"%'
        }
        $files = @($found | ForEach-Object { $_.Groups[1].Value.Replace('/', '\') } | Where-Object { $_ -notmatch '^node(\.exe)?$' } | Select-Object -Unique)
        if ($files.Count -eq 1) {
          $first = Hop $dir $files[0]
          if ($first) { $target = Resolve $first }
          if ($target) {
            $state = State $target
            if ($node) { $runner = 'script' } else { $runner = 'native' }
          } else { $target = '' }
        }
      }
    }
  } catch { $state = 'denied' }
  if ($state -eq 'ok' -or $state -eq 'self') {
    $root = RootOf $target
    if ($root) { $pkg = Meta $root }
    if ($runner -eq 'native') {
      try {
        $resource = [Diagnostics.FileVersionInfo]::GetVersionInfo($target)
        $product = Clean $resource.ProductName
        $version = Clean $resource.ProductVersion
      } catch { }
    }
  }
  [Console]::WriteLine("agent`t$name`t$(Clean $path)`t$state`t$(Clean $target)`t$runner`t$(Clean $pkg)`t$product`t$version")
}
$seen = @{}
$dirs = 0
# A quoted entry may hold a ';', unless a stray quote leaves them unpaired. A UNC entry is
# skipped: reading it could reach the network.
$raw = "$env:PATH"
if (($raw.Split([char]34).Count - 1) % 2) { $entries = $raw -split ';' }
else { $entries = [regex]::Split($raw, ';(?=(?:[^"]*"[^"]*")*[^"]*$)') }
foreach ($dir in $entries) {
  if ([DateTime]::UtcNow -gt $deadline) { [Console]::WriteLine('late'); break }
  $dir = $dir.Trim().Trim([char]34)
  if ($dir -notmatch '^[A-Za-z]:[\\/]') { continue }
  try { $full = Lexical $dir } catch { continue }
  # An entry that is, or passes through, a link off the drives is skipped like a UNC entry.
  try { $real = Real $full } catch { $real = $null }
  if (!$real) { continue }
  # Checked: a short name in the entry may be expanded now, so its spellings share one key.
  try { $full = [IO.Path]::GetFullPath($full) } catch { continue }
  $key = $full.TrimEnd('\')
  if ($seen.ContainsKey($key)) { continue }
  $seen[$key] = 1
  $dirs++
  if ($dirs -gt 256) { [Console]::WriteLine('toomany'); break }
  foreach ($name in @(@COMMANDS@)) {
    foreach ($wanted in @('.exe','.com','.cmd','.bat','.ps1')) {
      $path = [IO.Path]::Combine($full, $name + $wanted)
      if ([IO.File]::Exists($path)) { Item $name $path $real }
    }
  }
}"#;

/// The helper functions every Windows script starts with.
#[cfg(test)]
pub(super) fn windows_prelude() -> &'static str {
    WINDOWS
}

/// The Windows inventory's functions, without the scan that follows them.
#[cfg(all(test, windows))]
pub(super) fn windows_agent_functions() -> &'static str {
    let end = WINDOWS_AGENTS
        .find("$seen = @{}")
        .expect("the scan follows the functions");
    &WINDOWS_AGENTS[..end]
}

pub(super) fn windows(group: &str) -> String {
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
        "gemini" => "Discover gemini --version",
        _ => unreachable!("fixed probe group"),
    };
    format!("{WINDOWS}\n{body}\nexit 0\n")
}
