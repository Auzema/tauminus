// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The one boundary between what a probed program or host printed and what the inventory
//! stores and shows. A reason comes only from the closed [`Reason`] set, each with a fixed
//! message. The only free text that survives is a version token and a shell path after a
//! strict shape filter, and short labels (a tool name, a user name, an architecture)
//! after a label filter. [`merge_probe`] is the single place that decides what happens to
//! a previously verified fact when a check is conclusive or not.

use tauminus_domain::preflight::{CheckStatus, Discovery, ProbeResult};

/// Every reason the inventory can state, as a code with a fixed message. Nothing a host or
/// a program wrote can become part of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Timeout,
    Overflow,
    ToolOverflow,
    ToolTimeout,
    NotRunnable,
    NotStarted,
    PolicyRefused,
    AccountFailed,
    AccountOverflow,
    AccountMissing,
    NoShellsUnverified,
    VersionFailed,
    ClaudeExeFailed,
    ClaudeCmdFailed,
    ClaudeScriptFailed,
    ProbeExited,
    Unreachable,
    ConnectFailed,
    NotConnected,
    LeaseTimeout,
    NotUtf8,
    BadRecord,
    BadState,
    FactsMissing,
    NotInstalled,
    Unsupported,
    WindowsSsh,
}

impl Reason {
    /// Every code, for the tests that check the closed set.
    #[cfg(test)]
    pub(super) const ALL: [Self; 27] = [
        Self::Timeout,
        Self::Overflow,
        Self::ToolOverflow,
        Self::ToolTimeout,
        Self::NotRunnable,
        Self::NotStarted,
        Self::PolicyRefused,
        Self::AccountFailed,
        Self::AccountOverflow,
        Self::AccountMissing,
        Self::NoShellsUnverified,
        Self::VersionFailed,
        Self::ClaudeExeFailed,
        Self::ClaudeCmdFailed,
        Self::ClaudeScriptFailed,
        Self::ProbeExited,
        Self::Unreachable,
        Self::ConnectFailed,
        Self::NotConnected,
        Self::LeaseTimeout,
        Self::NotUtf8,
        Self::BadRecord,
        Self::BadState,
        Self::FactsMissing,
        Self::NotInstalled,
        Self::Unsupported,
        Self::WindowsSsh,
    ];

    pub const fn message(self) -> &'static str {
        match self {
            Self::Timeout => "probe exceeded 15 s",
            Self::Overflow => "probe output exceeded 1 MiB",
            Self::ToolOverflow => "tool output exceeded the capture limit",
            Self::ToolTimeout => "tool did not answer within the 10 s deadline",
            Self::NotRunnable => "tool cannot be run: unsupported file type or path",
            Self::NotStarted => "tool could not be started",
            Self::PolicyRefused => {
                "the PowerShell execution policy did not allow running this script shim"
            }
            Self::AccountFailed => "the account lookup failed",
            Self::AccountOverflow => "account lookup output exceeded the capture limit",
            Self::AccountMissing => "no account entry: the login shell is unverified",
            Self::NoShellsUnverified => {
                "no shell was found and the login shell could not be verified"
            }
            Self::VersionFailed => "a version check did not complete",
            Self::ClaudeExeFailed => {
                "claude.exe --version failed. Run Get-Command claude.exe -All in PowerShell, then scan again."
            }
            Self::ClaudeCmdFailed => {
                "claude.cmd --version failed. Run Get-Command claude.cmd -All in PowerShell, then scan again."
            }
            Self::ClaudeScriptFailed => {
                "claude.ps1 --version failed. Run Get-Command claude.ps1 -All in PowerShell, then scan again."
            }
            Self::ProbeExited => "the probe exited with an error",
            Self::Unreachable => "the host could not be reached",
            Self::ConnectFailed => "the connection could not be opened",
            Self::NotConnected => "not connected",
            Self::LeaseTimeout => "preflight lease acquisition exceeded 15 s",
            Self::NotUtf8 => "probe output is not UTF-8",
            Self::BadRecord => "invalid probe record",
            Self::BadState => "invalid sign-in or login state",
            Self::FactsMissing => "required host facts were not reported",
            Self::NotInstalled => "not installed",
            Self::Unsupported => "not supported on this host",
            Self::WindowsSsh => "SSH execution on a Windows login shell is not supported",
        }
    }
}

/// The result of reading one probe group's output.
#[derive(Debug)]
pub(super) struct Parsed {
    pub(super) status: CheckStatus,
    /// A fixed note on a conclusive result, such as an unverified login shell.
    pub(super) note: Option<Reason>,
    pub(super) data: Vec<Discovery>,
    /// What the probe found when it tested the cached login shell: `Some(true)` still
    /// executable, `Some(false)` proven gone, `None` not tested.
    pub(super) cached: Option<bool>,
}

/// Characters that reorder or hide text: bidirectional controls and zero-width marks.
fn hides_text(c: char) -> bool {
    matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}' | '\u{061c}')
}

/// A version token: it starts with a digit, holds only letters, digits, dot, hyphen, plus,
/// slash and underscore, and is 64 characters at most. `93u+m/1.0.8` is one token.
fn token_shape(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 64
        && token.as_bytes()[0].is_ascii_digit()
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+' | b'/' | b'_'))
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '/' | '_')
}

/// The digits at the start of `text`, as a count.
fn digit_run(text: &str) -> usize {
    text.bytes().take_while(u8::is_ascii_digit).count()
}

/// `1.2` to `1.2.3.4`: two to four numbers separated by dots, and nothing else.
fn dotted(text: &str) -> Option<&str> {
    let (mut end, mut parts) = (0, 0);
    loop {
        let run = digit_run(&text[end..]);
        if run == 0 {
            break;
        }
        end += run;
        parts += 1;
        if text[end..].starts_with('.') && digit_run(&text[end + 1..]) > 0 {
            end += 1;
        } else {
            break;
        }
    }
    ((2..=4).contains(&parts)).then(|| &text[end..])
}

/// A version in the form tools print: a dotted number, an optional lowercase letter (tmux
/// `3.3a`) and up to three short build parts (`4.0.2-1-g1a2b3c`). A token that merely starts
/// with a digit is not one.
fn strict_version(token: &str) -> bool {
    if token.len() > 64 {
        return false;
    }
    let Some(mut rest) = dotted(token) else {
        return false;
    };
    if rest.starts_with(|c: char| c.is_ascii_lowercase()) {
        rest = &rest[1..];
    }
    let mut builds = 0;
    while let Some(after) = rest.strip_prefix('-') {
        let n = after
            .bytes()
            .take_while(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || *b == b'.')
            .count();
        if !(1..=16).contains(&n) || builds == 3 {
            return false;
        }
        rest = &after[n..];
        builds += 1;
    }
    rest.is_empty()
}

/// A Korn shell version: three plain numbers (`1.0.8`), or the ksh93 release form of two digits,
/// a lowercase letter, an optional `+` and `m`, and an optional `/` with three plain numbers
/// (`93u`, `93u+`, `93u+m/1.0.8`).
fn ksh_version(token: &str) -> bool {
    let plain3 = |text: &str| {
        let parts: Vec<_> = text.split('.').collect();
        parts.len() == 3
            && parts
                .iter()
                .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    };
    if plain3(token) {
        return true;
    }
    let bytes = token.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_digit()
        || !bytes[1].is_ascii_digit()
        || !bytes[2].is_ascii_lowercase()
    {
        return false;
    }
    let mut rest = &token[3..];
    rest = rest.strip_prefix('+').unwrap_or(rest);
    rest = rest.strip_prefix('m').unwrap_or(rest);
    rest.is_empty() || rest.strip_prefix('/').is_some_and(plain3)
}

/// `2020-06-26` or `2020/10/31`.
fn long_date(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10
        && matches!(b[4], b'-' | b'/')
        && b[4] == b[7]
        && [0, 1, 2, 3, 5, 6, 8, 9]
            .iter()
            .all(|i| b[*i].is_ascii_digit())
}

/// `06/26/20` and the pdksh form `99/07/13.2`.
fn short_date(text: &str, build: bool) -> bool {
    let (date, tail) = text
        .split_once('.')
        .map_or((text, None), |(d, t)| (d, Some(t)));
    let b = date.as_bytes();
    let numbers = b.len() == 8
        && b[2] == b'/'
        && b[5] == b'/'
        && [0, 1, 3, 4, 6, 7].iter().all(|i| b[*i].is_ascii_digit());
    numbers && tail.is_none_or(|t| build && !t.is_empty() && t.bytes().all(|b| b.is_ascii_digit()))
}

/// Matches a whole line against a banner pattern and returns what its `{v}` captured. Text
/// outside the capture must match exactly, so a line that only starts like a banner does not.
///
/// | piece | matches |
/// |---|---|
/// | `{v}` | the version, captured: a dotted number as tools print it (`strict_version`) |
/// | `{kv}` | the version of a Korn shell, captured: `93u+m/1.0.8` or `1.0.8` (`ksh_version`) |
/// | `{rv}` | the captured version of mksh: `R` and digits |
/// | `{kw}` | the ksh93 flavour word: `A`, `AJM`, `JM` or `M` |
/// | `{w}` | one word of 1 to 16 letters, digits, dot, underscore or hyphen |
/// | `{date}` | a date such as `2023-03-14` or `2020/10/31` |
/// | `{kdate}` | a ksh93 date: `2020-06-26` or `06/26/20` |
/// | `{date2}` | a pdksh date such as `99/07/13.2` |
/// | `{paren}` | a parenthesized group of short printable text, as in `(x86_64-pc-linux-gnu)` |
/// | `{tail}` | the rest of the line, printable ASCII, 160 characters at most |
/// | `{sp}` | one or more spaces |
///
/// Anything else is a literal. A pattern with no `{v}` or `{rv}` never matches.
fn match_banner<'a>(pattern: &str, line: &'a str) -> Option<&'a str> {
    let (mut pat, mut rest, mut capture) = (pattern, line, None);
    while !pat.is_empty() {
        let Some(open) = pat.strip_prefix('{') else {
            let end = pat.find('{').unwrap_or(pat.len());
            rest = rest.strip_prefix(&pat[..end])?;
            pat = &pat[end..];
            continue;
        };
        let (name, after) = open.split_once('}')?;
        pat = after;
        let run = |ok: fn(char) -> bool| rest.find(|c| !ok(c)).unwrap_or(rest.len());
        match name {
            "v" | "kv" => {
                let n = run(token_char);
                let ok = if name == "v" {
                    strict_version(&rest[..n])
                } else {
                    ksh_version(&rest[..n])
                };
                ok.then_some(())?;
                capture = Some(&rest[..n]);
                rest = &rest[n..];
            }
            "kw" => {
                let n = run(|c| c.is_ascii_uppercase());
                matches!(&rest[..n], "A" | "AJM" | "JM" | "M").then_some(())?;
                rest = &rest[n..];
            }
            "rv" => {
                let n = run(|c| c.is_ascii_alphanumeric());
                let digits = rest[..n].strip_prefix('R')?;
                (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(())?;
                capture = Some(&rest[..n]);
                rest = &rest[n..];
            }
            "w" => {
                let n = run(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
                (1..=16).contains(&n).then_some(())?;
                rest = &rest[n..];
            }
            "date" | "kdate" | "date2" => {
                let n = run(|c| c.is_ascii_digit() || matches!(c, '-' | '/' | '.'));
                let text = &rest[..n];
                let ok = match name {
                    "date" => long_date(text),
                    "kdate" => long_date(text) || short_date(text, false),
                    _ => short_date(text, true),
                };
                ok.then_some(())?;
                rest = &rest[n..];
            }
            "paren" => {
                let inner = rest.strip_prefix('(')?;
                let close = inner.find(')')?;
                let text = &inner[..close];
                (close <= 80
                    && text
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || " ._,;:/@+-&_".contains(c)))
                .then_some(())?;
                rest = &inner[close + 1..];
            }
            "tail" => {
                (rest.len() <= 160 && rest.chars().all(|c| c.is_ascii() && !c.is_ascii_control()))
                    .then_some(())?;
                rest = "";
            }
            "sp" => {
                let n = run(|c| c == ' ');
                (n > 0).then_some(())?;
                rest = &rest[n..];
            }
            _ => return None,
        }
    }
    rest.is_empty().then_some(capture).flatten()
}

/// The banner patterns of each tool, with a real banner each one was written from. A line that
/// matches none of them is not a banner and is never read.
///
/// | tool | pattern | real banner |
/// |---|---|---|
/// | bash, rbash | `GNU bash, version {v}({w})-{w} {paren}` | `GNU bash, version 5.2.21(1)-release (x86_64-pc-linux-gnu)` |
/// | zsh | `zsh {v} {paren}` | `zsh 5.9 (x86_64-ubuntu-linux-gnu)` |
/// | fish | `fish, version {v}` | `fish, version 3.7.1` |
/// | tcsh, csh | `tcsh {v} ({w}) {date} {paren} options {tail}` | `tcsh 6.24.10 (Astron) 2023-03-14 (x86_64-unknown-linux) options wide,nls,dl` |
/// | ksh93 | `version{sp}sh (AT&T Research) {kv}` (optionally ` {kdate}`), `Version {kw} {kv} {kdate}` | `  version         sh (AT&T Research) 93u+m/1.0.8`, `Version AJM 93u+m/1.0.8 2020-06-26` |
/// | mksh | `@(#)MIRBSD KSH {rv} {date}`, `@(#)LEGACY KSH {rv} {date}` | `@(#)MIRBSD KSH R59 2020/10/31` |
/// | pdksh | `@(#)PD KSH v{v} {date2}` | `@(#)PD KSH v5.2.14 99/07/13.2` |
/// | oksh | `oksh {v}` | `oksh 7.5` |
/// | pwsh | `PowerShell {v}` | `PowerShell 7.4.5` |
/// | xonsh | `xonsh/{v}` | `xonsh/0.18.4` |
/// | yash | `Yet another shell, version {v}` | `Yet another shell, version 2.57` |
/// | cmd | `Microsoft Windows [Version {v}]` | `Microsoft Windows [Version 10.0.19045.4651]` |
/// | claude | `{v} (Claude Code)` | `1.0.30 (Claude Code)` |
/// | codex | `codex-cli {v}` | `codex-cli 0.20.0` |
/// | tmux | `tmux {v}` | `tmux 3.4` |
/// | agy, herdr-core | `agy {v}`, `Antigravity CLI v{v}`, `herdr-core {v}`, or `{v}` alone on a one-line output | `agy 1.5.30` |
/// | opencode | `opencode v{v}`, `opencode {v}`, or `{v}` alone on a one-line output | `opencode v2.4.1`, `0.15.3` |
/// | nu, elvish, powershell | `{v}` alone on a one-line output | `0.99.1` |
fn banner_patterns(tool: &str) -> &'static [&'static str] {
    const BASH: &str = "GNU bash, version {v}({w})-{w} {paren}";
    const ZSH: &str = "zsh {v} {paren}";
    const TCSH: &str = "tcsh {v} ({w}) {date} {paren} options {tail}";
    match tool.strip_suffix(".exe").unwrap_or(tool) {
        "bash" | "rbash" => &[BASH],
        "zsh" => &[ZSH],
        "fish" => &["fish, version {v}"],
        "tcsh" | "csh" => &[TCSH],
        "pwsh" => &["PowerShell {v}"],
        "xonsh" => &["xonsh/{v}"],
        "yash" => &["Yet another shell, version {v}"],
        "ksh" => &KSH93,
        "mksh" => &MKSH,
        "pdksh" => &["@(#)PD KSH v{v} {date2}"],
        "oksh" => &["oksh {v}"],
        "sh" => &[BASH, ZSH, TCSH],
        "cmd" => &["Microsoft Windows [Version {v}]"],
        "claude" => &["{v} (Claude Code)"],
        "codex" => &["codex-cli {v}"],
        "tmux" => &["tmux {v}"],
        "herdr-core" => &["herdr-core {v}"],
        "agy" => &[
            "agy {v}",
            "agy v{v}",
            "Antigravity CLI {v}",
            "Antigravity CLI v{v}",
        ],
        "opencode" => &["opencode {v}", "opencode v{v}"],
        _ => &[],
    }
}

const KSH93: [&str; 3] = [
    "version{sp}sh (AT&T Research) {kv}",
    "version{sp}sh (AT&T Research) {kv} {kdate}",
    "Version {kw} {kv} {kdate}",
];
const MKSH: [&str; 2] = ["@(#)MIRBSD KSH {rv} {date}", "@(#)LEGACY KSH {rv} {date}"];

/// Tools that print the bare version and nothing else.
fn prints_bare_version(tool: &str) -> bool {
    matches!(
        tool.strip_suffix(".exe").unwrap_or(tool),
        "nu" | "elvish" | "powershell" | "opencode" | "agy" | "herdr-core"
    )
}

/// The version a recognized banner line carries, for the tool that printed it. Every pattern
/// is anchored to the whole line, and the version comes only from its capture.
fn banner_version<'a>(tool: &str, line: &'a str, alone: bool) -> Option<&'a str> {
    banner_patterns(tool)
        .iter()
        .find_map(|pattern| match_banner(pattern, line))
        .or_else(|| {
            // The bare version counts only as the whole, one-line output, and is dotted.
            (alone && prints_bare_version(tool))
                .then(|| match_banner("{v}", line))
                .flatten()
                .filter(|version| version.contains('.'))
        })
}

/// The version of a tool from its output (lines joined by U+001E or newlines): the version of
/// the one line that is the tool's banner. A line that is not a banner is discarded, so text a
/// program prints around its banner never reaches the inventory. No banner line, or two banner
/// lines with different versions, means the version is unknown.
pub(super) fn version(tool: &str, output: &str) -> Option<String> {
    let lines: Vec<_> = output
        .split(['\u{1e}', '\n'])
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let alone = lines.len() == 1;
    let mut found: Vec<&str> = lines
        .into_iter()
        .filter_map(|line| banner_version(tool, line, alone))
        .collect();
    found.dedup();
    // Two banner lines that disagree are an anomaly, not a banner: the version is unknown.
    match found.as_slice() {
        [only] => Some((*only).to_owned()),
        _ => None,
    }
}

/// A kernel release printed by a fixed script: the whole value must have the token shape.
pub(super) fn release(text: &str) -> Option<String> {
    let text = text.trim();
    token_shape(text).then(|| text.to_owned())
}

/// A short label: letters, digits, dot, underscore and hyphen, 64 characters at most.
pub(super) fn label(text: &str) -> Option<String> {
    let ok = !text.is_empty()
        && text.chars().count() <= 64
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    ok.then(|| text.to_owned())
}

/// A program path: absolute POSIX or drive-letter Windows, 512 characters at most, and no
/// control, bidirectional or zero-width character.
pub(super) fn tool_path(text: &str) -> Option<String> {
    let rooted = text.starts_with('/')
        || matches!(text.as_bytes(), [drive, b':', b'/' | b'\\', ..] if drive.is_ascii_alphabetic());
    let ok = rooted
        && text.chars().count() <= 512
        && !text.chars().any(|c| c.is_control() || hides_text(c));
    ok.then(|| text.to_owned())
}

/// Digits separated by single spaces, as `id -G` prints them.
pub(super) fn numbers(text: &str) -> Option<String> {
    let ok = !text.is_empty()
        && text.len() <= 256
        && text
            .split(' ')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    ok.then(|| text.to_owned())
}

/// Facts a group may hold; the shells group lists every candidate, and the app never writes
/// more than its own decoder reads.
pub const MAX_RECORDS: usize = 64;

/// What the inventory shows for a fact, by what the current check read of it.
///
/// | what the current check read | what is shown |
/// |---|---|
/// | a value (found) | the value, observed now |
/// | nothing by its answer (no banner, no sign-in check, a shell with no version command) | unknown, observed now: an old value is never put back |
/// | nothing because the check was inconclusive (failed, overflow, timeout, unsupported) | the old facts with their own old observation times; the group reads Failed |
/// | the login shell, with an unverified account lookup | the old login flag; an old login shell the scan no longer lists stays only when the probe found it executable or could not test it |
/// | confirmed absent by a clean check | dropped |
pub(super) fn merge_probe(
    group: &str,
    previous: Option<&ProbeResult>,
    outcome: Result<Parsed, Reason>,
    checked_ms: i64,
) -> ProbeResult {
    let kept = || previous.map(|p| p.data.clone()).unwrap_or_default();
    let observed = previous.and_then(|p| p.observed_ms);
    let (status, reason, data, observed_ms) = match outcome {
        Err(reason) => (CheckStatus::Failed, Some(reason), kept(), observed),
        Ok(Parsed {
            status: CheckStatus::Unsupported,
            ..
        }) => (
            CheckStatus::Unsupported,
            Some(Reason::Unsupported),
            kept(),
            observed,
        ),
        Ok(Parsed {
            status: CheckStatus::NotFound,
            ..
        }) => (
            CheckStatus::NotFound,
            Some(Reason::NotInstalled),
            Vec::new(),
            Some(checked_ms),
        ),
        Ok(Parsed {
            status,
            note,
            data,
            cached,
        }) => (
            status,
            note,
            keep_login(group, previous, stamp(data, checked_ms), note, cached),
            Some(checked_ms),
        ),
    };
    ProbeResult {
        group: group.to_owned(),
        status,
        reason: reason.map(|r| r.message().to_owned()),
        checked_ms,
        observed_ms,
        data,
    }
}

/// Every fact the current check read is observed now.
fn stamp(mut data: Vec<Discovery>, checked_ms: i64) -> Vec<Discovery> {
    for fact in &mut data {
        fact.observed_ms = Some(checked_ms);
    }
    data
}

/// The login flag under an unverified account lookup, and the record limit on the result.
fn keep_login(
    group: &str,
    previous: Option<&ProbeResult>,
    mut data: Vec<Discovery>,
    note: Option<Reason>,
    cached: Option<bool>,
) -> Vec<Discovery> {
    if let Some(previous) = previous
        && group == "shells"
        && note == Some(Reason::AccountMissing)
    {
        for fact in &mut data {
            fact.login = previous
                .data
                .iter()
                .any(|old| old.path == fact.path && old.login);
        }
        if cached != Some(false) {
            for old in previous.data.iter().filter(|old| old.login) {
                if !data.iter().any(|fact| fact.path == old.path) {
                    data.push(old.clone());
                }
            }
        }
    }
    cap_records(data)
}

/// At most [`MAX_RECORDS`] facts, in a deterministic order: login shells stay, and the other
/// facts are dropped from the end.
fn cap_records(data: Vec<Discovery>) -> Vec<Discovery> {
    if data.len() <= MAX_RECORDS {
        return data;
    }
    let logins = data.iter().filter(|fact| fact.login).count();
    let mut room = MAX_RECORDS.saturating_sub(logins);
    data.into_iter()
        .filter(|fact| {
            fact.login || {
                let keep = room > 0;
                room = room.saturating_sub(1);
                keep
            }
        })
        .collect()
}
