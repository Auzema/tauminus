// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The agent CLI inventory of a full check (issue #1057): one more read-only script after the
//! probe groups. It lists the catalog's commands on the host's `PATH` with bounded metadata,
//! and `tauminus_domain::agent_inventory::resolve` groups them by installation. Nothing found
//! is started: the existing explicit groups (`claude --version` and the like) stay the only
//! checks that run an agent CLI, and their answers this same check read are the only version
//! commands the inventory uses.

use super::outcome::{self, Reason};
use super::scripts;
use crate::ports::{EXEC_TIMEOUT, ExecRequest, HostExec};
use tauminus_domain::agent_inventory::{
    self, AgentInstall, AgentInventory, ExplicitCheck, FileMeta, MAX_MATCHES, PackageMeta,
    PathMatch, TargetState,
};
use tauminus_domain::agent_product::{AgentProduct, EntryKind, Key};
use tauminus_domain::preflight::{CheckStatus, HostInventory};
use tauminus_domain::{HostRef, OsFamily};

/// Runs the inventory and stores its result in `inventory.agents`. Reads the explicit groups
/// this check stored at `checked_ms`, so it runs after them.
pub(super) async fn scan(
    host: &HostRef,
    family: OsFamily,
    checked_ms: i64,
    exec: &dyn HostExec,
    inventory: &mut HostInventory,
) {
    let previous = inventory.agents.take();
    if family == OsFamily::Windows && matches!(host, HostRef::Saved(_)) {
        // The same boundary as the groups: no SSH exec on a Windows login shell.
        inventory.agents = Some(kept(
            previous,
            CheckStatus::Unsupported,
            Reason::WindowsSsh,
            checked_ms,
        ));
        return;
    }
    let mut request = ExecRequest::new(scripts::agents_argv(family));
    request.live_only = true;
    let output =
        super::output_of(tokio::time::timeout(EXEC_TIMEOUT, exec.run(host, request)).await);
    let installs = output.and_then(|bytes| {
        let matches = parse(&bytes, family)?;
        let explicit = explicit_checks(inventory, checked_ms);
        Ok(agent_inventory::resolve(&matches, &explicit, family))
    });
    inventory.agents = Some(merge(previous, installs, checked_ms));
}

/// Marks the inventory failed for a check that could not reach the host, keeping what the
/// last conclusive check read.
pub(super) fn failed(inventory: &mut HostInventory, reason: Reason, checked_ms: i64) {
    let previous = inventory.agents.take();
    inventory.agents = Some(kept(previous, CheckStatus::Failed, reason, checked_ms));
}

/// The explicit version checks of this run: each probe group the catalog names, read at
/// `checked_ms` and found, with the path it ran and the version its banner gave.
fn explicit_checks(inventory: &HostInventory, checked_ms: i64) -> Vec<ExplicitCheck<'_>> {
    let mut checks = Vec::new();
    for product in AgentProduct::ALL {
        let Some(group) = product.key(Key::ProbeGroup) else {
            continue;
        };
        let Some(probe) = inventory
            .probe(group)
            .filter(|p| p.status == CheckStatus::Found && p.checked_ms == checked_ms)
        else {
            continue;
        };
        for fact in probe.data.iter().filter(|d| d.name == group) {
            checks.push(ExplicitCheck {
                product,
                path: &fact.path,
                version: fact.version.as_deref(),
                names_product: outcome::banner_names_tool(group),
            });
        }
    }
    checks
}

/// What the inventory shows after a check, by what the check read:
///
/// | the check | status | installs |
/// |---|---|---|
/// | listed some | Found | the new ones, observed now |
/// | listed none | `NotFound` | none: every earlier install is gone |
/// | failed (exec, output, record) | Failed | the earlier ones, with their own old times |
pub(super) fn merge(
    previous: Option<AgentInventory>,
    outcome: Result<Vec<AgentInstall>, Reason>,
    checked_ms: i64,
) -> AgentInventory {
    match outcome {
        Err(reason) => kept(previous, CheckStatus::Failed, reason, checked_ms),
        Ok(installs) if installs.is_empty() => AgentInventory {
            status: CheckStatus::NotFound,
            reason: Some(Reason::NotInstalled.message().to_owned()),
            checked_ms,
            observed_ms: Some(checked_ms),
            installs,
        },
        Ok(mut installs) => {
            for install in &mut installs {
                install.observed_ms = Some(checked_ms);
            }
            AgentInventory {
                status: CheckStatus::Found,
                reason: None,
                checked_ms,
                observed_ms: Some(checked_ms),
                installs,
            }
        }
    }
}

fn kept(
    previous: Option<AgentInventory>,
    status: CheckStatus,
    reason: Reason,
    checked_ms: i64,
) -> AgentInventory {
    let (observed_ms, installs) =
        previous.map_or((None, Vec::new()), |p| (p.observed_ms, p.installs));
    AgentInventory {
        status,
        reason: Some(reason.message().to_owned()),
        checked_ms,
        observed_ms,
        installs,
    }
}

/// Reads the inventory's records. A record that is not exactly the script's shape fails the
/// whole read, as a group's does; metadata that cannot be read (a `package.json` that is not
/// JSON, a version resource without a product name) only leaves that fact unknown. The POSIX
/// script sends a `package.json` as ASCII, so only a path that is not UTF-8 fails the read
/// with `NotUtf8`, which keeps the last inventory, stale.
pub(super) fn parse(bytes: &[u8], family: OsFamily) -> Result<Vec<PathMatch>, Reason> {
    let text = std::str::from_utf8(bytes).map_err(|_| Reason::NotUtf8)?;
    let commands = agent_inventory::commands();
    let mut matches = Vec::new();
    for line in text.lines() {
        if line == "late" {
            return Err(Reason::AgentScanLate);
        }
        if line == "toomany" {
            return Err(Reason::TooManyAgentPaths);
        }
        let fields: Vec<&str> = line.split('\t').collect();
        let [
            "agent",
            command,
            path,
            state,
            target,
            runner,
            package,
            product,
            version,
        ] = fields[..]
        else {
            return Err(Reason::BadRecord);
        };
        if matches.len() == MAX_MATCHES {
            return Err(Reason::TooManyAgentPaths);
        }
        let command = commands
            .iter()
            .find(|c| **c == command)
            .ok_or(Reason::BadRecord)?;
        let path = outcome::tool_path(path)
            .filter(|path| names(path, command, family))
            .ok_or(Reason::BadRecord)?;
        let mut state = match state {
            "self" => TargetState::Itself,
            "ok" => TargetState::Resolved,
            "missing" => TargetState::Missing,
            "denied" => TargetState::Denied,
            "unknown" => TargetState::Unknown,
            _ => return Err(Reason::BadRecord),
        };
        let runner = match runner {
            "native" => Some(EntryKind::Native),
            "script" => Some(EntryKind::Script),
            "python" => Some(EntryKind::Python),
            "-" => None,
            _ => return Err(Reason::BadRecord),
        };
        // A target the check refuses (a hidden or bidirectional character, too long) costs only
        // this match: it is kept as one whose target is unknown, with nothing read from it.
        let target = match target {
            "" => None,
            target => outcome::tool_path(target).or_else(|| {
                state = TargetState::Unknown;
                None
            }),
        };
        let unknown = state == TargetState::Unknown;
        matches.push(PathMatch {
            command: (*command).to_owned(),
            path,
            target: target.filter(|_| !unknown),
            state,
            runner: runner.filter(|_| !unknown),
            package: package_meta(package).filter(|_| !unknown),
            file: file_meta(product, version).filter(|_| !unknown),
        });
    }
    Ok(matches)
}

/// Whether `path` names the file of `command`: the command itself, or on Windows the command
/// with one of the extensions the script looks for.
fn names(path: &str, command: &str, family: OsFamily) -> bool {
    let file = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match family {
        OsFamily::Posix => file == command,
        OsFamily::Windows => {
            let file = file.to_ascii_lowercase();
            [".exe", ".com", ".cmd", ".bat", ".ps1"]
                .iter()
                .any(|ext| file.strip_suffix(ext) == Some(command))
        }
    }
}

/// The `name` and plain `version` of a `package.json` sent as one line. `-`, `big`, `denied`
/// or anything that is not a JSON object with a package name gives nothing.
fn package_meta(text: &str) -> Option<PackageMeta> {
    if !text.starts_with('{') || text.len() > scripts::PACKAGE_CAP {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(text).ok()?;
    let name = value.get("name")?.as_str().filter(|name| npm_name(name))?;
    let version = value
        .get("version")
        .and_then(serde_json::Value::as_str)
        .and_then(outcome::plain_version);
    Some(PackageMeta {
        name: name.to_owned(),
        version,
    })
}

/// An npm package name as the registry accepts it: lower case, at most 214 characters, an
/// optional `@scope/`.
fn npm_name(name: &str) -> bool {
    let bare = |part: &str| {
        !part.is_empty()
            && !part.starts_with('.')
            && part.bytes().all(|b| {
                b.is_ascii_lowercase()
                    || b.is_ascii_digit()
                    || matches!(b, b'-' | b'.' | b'_' | b'~')
            })
    };
    name.len() <= 214
        && match name.strip_prefix('@').map(|rest| rest.split_once('/')) {
            Some(Some((scope, rest))) => bare(scope) && bare(rest),
            Some(None) => false,
            None => bare(name),
        }
}

/// A version resource's product name, letters, digits, spaces and `.-_()` only, with its
/// plain version.
fn file_meta(product: &str, version: &str) -> Option<FileMeta> {
    let product = product.trim();
    let shaped = !product.is_empty()
        && product.len() <= 64
        && product
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '.' | '-' | '_' | '(' | ')'));
    shaped.then(|| FileMeta {
        product: product.to_owned(),
        version: outcome::plain_version(version.trim()),
    })
}

#[cfg(test)]
mod tests;
