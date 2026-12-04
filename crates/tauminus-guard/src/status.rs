// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `tauminus-guard status`: the status hook an agent CLI runs on each event
//! (ADR 0037, "One journal per host"). It appends one line to the host's
//! journal and always exits 0 with nothing on stdout or stderr, so it never
//! blocks or decides a tool call. The guard's pre-tool hook is `check`.
//!
//! The line holds the agent key, its sequence number, the host time, the
//! event name, the Needs input kind and the tool name. Nothing else: no
//! prompt, tool input, message or file content, since those can hold secrets
//! and have no bound.
//!
//! Order of a write: the agent's sequence lock exclusive, the number up by
//! one and its file replaced whole, `journal.lock` shared, the journal
//! opened with `O_APPEND` and no `O_CREAT`, the line written once, both
//! locks released. A lost write is always a skipped number, so the reader
//! sees the gap.

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Instant;

use nix::fcntl::OFlag;
use serde::{Deserialize, Serialize};
use tauminus_domain::agent_journal::MAX_LINE;
use tauminus_domain::agent_launch::LaunchToken;

use crate::journal::{Journal, LOCK_WAIT};
use crate::sys;

/// Most bytes of hook input parsed. The fields read come first in practice,
/// and the rest is skipped as it streams by.
pub(crate) const MAX_INPUT: u64 = 64 << 20;
/// Most bytes of an event name.
const MAX_EVENT: usize = 64;
/// Most bytes of a tool name; a longer one is left out.
const MAX_TOOL: usize = 128;
/// Most bytes of a sequence file.
const MAX_SEQ: u64 = 32;

/// What the hook read from its environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Env {
    /// `TAUMINUS_AGENT`, `None` when unset or not UTF-8.
    pub(crate) agent: Option<String>,
    /// `TAUMINUS_SESSION`, `None` when unset or not UTF-8.
    pub(crate) session: Option<String>,
    /// `HOME`, `None` when unset.
    pub(crate) home: Option<PathBuf>,
}

/// What the hook did. Only tests read it; the hook exits 0 either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Written {
    Line { seq: u64 },
    Skipped(Skip),
}

/// Why no line was written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Skip {
    /// `TAUMINUS_AGENT` or `TAUMINUS_SESSION` is unset or malformed: not a
    /// launch of Tauminus, such as Claude Code `-p` or `codex exec`.
    NoLaunch,
    /// The input is not a hook event.
    BadInput,
    /// No home folder, or a journal file or folder fails its rule.
    Refused,
    /// The sequence lock timed out: the next event skips a number.
    SeqBusy,
    /// The journal lock timed out: the number is spent.
    JournalBusy,
    /// The line would be over the limit: the number is spent.
    TooLong,
    /// The write failed or was short: the number is spent.
    WriteFailed,
}

/// The fields read from the hook input. Every other field is skipped.
#[derive(Deserialize)]
struct HookInput {
    hook_event_name: String,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    notification_type: Option<String>,
}

/// One journal line.
#[derive(Serialize)]
struct Line<'a> {
    agent: &'a str,
    seq: u64,
    ms: u64,
    event: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    kind: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<&'a str>,
}

/// Runs the hook for the user `uid`, at the host time `now_ms` gives.
pub(crate) fn run(env: &Env, stdin: impl Read, uid: u32, now_ms: impl Fn() -> u64) -> Written {
    match write(env, stdin, uid, &now_ms) {
        Ok(seq) => Written::Line { seq },
        Err(skip) => Written::Skipped(skip),
    }
}

fn write(env: &Env, stdin: impl Read, uid: u32, now_ms: &impl Fn() -> u64) -> Result<u64, Skip> {
    let agent = launch_key(env.agent.as_deref())?;
    launch_key(env.session.as_deref())?;
    let home = env
        .home
        .as_ref()
        .filter(|home| home.is_absolute())
        .ok_or(Skip::Refused)?;
    let input: HookInput =
        serde_json::from_reader(stdin.take(MAX_INPUT)).map_err(|_| Skip::BadInput)?;
    let event = input.hook_event_name.as_str();
    if event.is_empty()
        || event.len() > MAX_EVENT
        || !event.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(Skip::BadInput);
    }
    let tool = input
        .tool_name
        .as_deref()
        .filter(|tool| !tool.is_empty() && tool.len() <= MAX_TOOL)
        .filter(|tool| !tool.chars().any(char::is_control));
    let kind = needs_input_kind(event, input.notification_type.as_deref());

    let journal = Journal::new(home, uid);
    journal.prepare().map_err(|_| Skip::Refused)?;
    let seq_path = journal.seq(agent.as_str());
    let lost_path = journal.lost(agent.as_str());
    let lock_path = journal.seq_lock(agent.as_str());
    let lock_file = sys::open_private(&lock_path, false).map_err(|_| Skip::Refused)?;
    let Ok(seq_lock) = sys::lock_until(lock_file, Instant::now() + LOCK_WAIT) else {
        // No number yet: the marker makes the next event skip one. It needs
        // no lock.
        let _ = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(OFlag::O_NOFOLLOW.bits() | OFlag::O_CLOEXEC.bits())
            .open(&lost_path);
        return Err(Skip::SeqBusy);
    };
    let before = read_seq(&journal, &seq_path)?;
    let marked = fs::symlink_metadata(&lost_path).is_ok();
    let seq = before.saturating_add(if marked { 2 } else { 1 });
    store_seq(&journal, agent.as_str(), seq)?;
    if marked {
        let _ = fs::remove_file(&lost_path);
    }

    let mut line = serde_json::to_vec(&Line {
        agent: agent.as_str(),
        seq,
        ms: now_ms(),
        event,
        kind,
        tool,
    })
    .map_err(|_| Skip::BadInput)?;
    line.push(b'\n');
    if line.len() > MAX_LINE {
        return Err(Skip::TooLong);
    }
    append(&journal, &line, now_ms)?;

    if event == "SessionEnd" {
        // A key is never reused, so its number is not needed after the end.
        // A hook already waiting on the removed lock gets a number from 1,
        // which the reader drops as a repeat: nothing follows a session's
        // end.
        let _ = fs::remove_file(&seq_path);
        let _ = fs::remove_file(&lost_path);
        let _ = fs::remove_file(&lock_path);
    }
    drop(seq_lock);
    Ok(seq)
}

/// A launch key: 32 lower-case hex digits.
fn launch_key(value: Option<&str>) -> Result<LaunchToken, Skip> {
    value
        .and_then(|text| LaunchToken::parse(text).ok())
        .ok_or(Skip::NoLaunch)
}

/// The Needs input kind an event gives. Both measured CLIs send
/// `PermissionRequest`; Claude Code's `Notification` says
/// `permission_prompt` (ADR 0037, spike `M5-01`). Other kinds were not seen.
fn needs_input_kind(event: &str, notification: Option<&str>) -> Option<&'static str> {
    match (event, notification) {
        ("PermissionRequest", _) | ("Notification", Some("permission_prompt")) => {
            Some("permission")
        }
        _ => None,
    }
}

/// The last number in the agent's sequence file: 0 when the file is
/// missing, before the agent's first event. Anything else that is not a
/// number is refused, so a number never restarts. The file is only ever
/// replaced whole, so it is never empty.
fn read_seq(journal: &Journal, path: &Path) -> Result<u64, Skip> {
    let Some(file) = journal.open_read(path).map_err(|_| Skip::Refused)? else {
        return Ok(0);
    };
    let mut text = String::new();
    file.take(MAX_SEQ)
        .read_to_string(&mut text)
        .map_err(|_| Skip::Refused)?;
    text.trim_end().parse().map_err(|_| Skip::Refused)
}

/// Writes `seq` to the staging file, `fsync`s it and renames it over the
/// sequence file, so an interrupted hook leaves the old number or the new
/// one, never an empty file. The caller holds the agent's sequence lock.
fn store_seq(journal: &Journal, agent: &str, seq: u64) -> Result<(), Skip> {
    let next = journal.seq_next(agent);
    let mut file = journal.open_staging(&next).map_err(|_| Skip::Refused)?;
    file.write_all(seq.to_string().as_bytes())
        .and_then(|()| file.sync_data())
        .map_err(|_| Skip::Refused)?;
    drop(file);
    fs::rename(&next, journal.seq(agent)).map_err(|_| Skip::Refused)
}

/// Appends `line` under `journal.lock` shared, repairing a missing journal
/// under the lock exclusive first.
fn append(journal: &Journal, line: &[u8], now_ms: &impl Fn() -> u64) -> Result<(), Skip> {
    let mut shared = journal
        .lock_shared(Instant::now() + LOCK_WAIT)
        .ok_or(Skip::JournalBusy)?;
    let file = if let Some(file) = journal.open_append().map_err(|_| Skip::Refused)? {
        file
    } else {
        drop(shared);
        let exclusive = journal
            .lock_exclusive(Instant::now() + LOCK_WAIT)
            .ok_or(Skip::JournalBusy)?;
        journal.repair(now_ms()).map_err(|_| Skip::Refused)?;
        drop(exclusive);
        shared = journal
            .lock_shared(Instant::now() + LOCK_WAIT)
            .ok_or(Skip::JournalBusy)?;
        journal
            .open_append()
            .map_err(|_| Skip::Refused)?
            .ok_or(Skip::Refused)?
    };
    // One write: a line of at most 4 KiB with `O_APPEND` does not tear.
    let written = (&file).write(line);
    drop(file);
    drop(shared);
    match written {
        Ok(count) if count == line.len() => Ok(()),
        _ => Err(Skip::WriteFailed),
    }
}

#[cfg(test)]
mod tests;
