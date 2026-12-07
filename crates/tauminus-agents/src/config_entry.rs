// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A hook entry in an agent CLI's user config on a host (ADR 0037, "Hooks
//! without editing the user's files"; spec 4.5-R6). It is the one change
//! preflight makes to a host, and only after the user's yes to that exact
//! entry, file and host. What was added is returned for the host's settings,
//! which list it with Remove.
//!
//! No CLI this build supports needs one: Claude Code takes its hooks per run
//! with `--settings`, and the Codex hook flag has its own yes. The gate is
//! here for the first CLI whose hooks can only live in its user config.
//!
//! The entry is one line of a line-based config file. The host runs a fixed
//! POSIX `sh` script; the path and the line reach it as arguments, never as
//! script text.

use std::sync::Arc;
use std::time::Duration;

use tauminus_app::ports::{ExecError, ExecRequest, HostExec};
use tauminus_domain::HostRef;
use tauminus_domain::agent_launch::AgentCli;
use thiserror::Error;

/// Most bytes of an entry's line.
pub const MAX_ENTRY: usize = 1024;
/// Most bytes of the file's path.
pub const MAX_PATH: usize = 4096;
/// Each write's deadline.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// Adds the line unless the file already holds it, after ending a last
/// line that lacks its newline. Created files get mode 0600.
const ADD: &str = r#"umask 077
f=$1 l=$2
if [ -f "$f" ]; then
    grep -qxF -- "$l" "$f"
    case $? in 0) exit 3;; 1) ;; *) exit 1;; esac
fi
if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then printf '\n' >> "$f" || exit 1; fi
printf '%s\n' "$l" >> "$f""#;

/// Removes the recorded line only if it is unambiguous, keeping the file and its mode.
const REMOVE: &str = r#"umask 077
f=$1 l=$2
[ -f "$f" ] || exit 0
count=$(grep -xcF -- "$l" "$f")
case $? in 1) exit 0;; 0) ;; *) exit 1;; esac
[ "$count" = 1 ] || exit 4
t=$(mktemp "${f}.tauminus.XXXXXXXX") || exit 1
trap 'rm -f "$t"' 0
grep -vxF -- "$l" "$f" > "$t"
s=$?
if [ "$s" -gt 1 ]; then rm -f "$t"; exit "$s"; fi
cat "$t" > "$f" && rm -f "$t""#;

/// One line for one CLI's user config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEntry {
    pub cli: AgentCli,
    /// The file's absolute path on the host.
    pub file: String,
    /// The whole line written.
    pub line: String,
}

/// The user's answer to the question that showed this entry for this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Consent {
    pub host: HostRef,
    pub entry: ConfigEntry,
    pub answer: Answer,
    pub change: Change,
    /// When the user answered, in Unix milliseconds.
    pub at_ms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Add,
    Remove,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
}

/// An entry this device added, as the host's settings list it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AddedEntry {
    pub host: HostRef,
    pub entry: ConfigEntry,
    /// The yes it was added under.
    pub consented_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EntryError {
    /// No yes was recorded for this entry, file and host.
    #[error("the user has not agreed to this entry on this host")]
    NoConsent,
    #[error("the entry is not a single line under {MAX_ENTRY} bytes for an absolute path")]
    Invalid,
    #[error("the config file already contains this entry")]
    AlreadyPresent,
    #[error("the config file contains multiple matching entries")]
    Ambiguous,
    #[error(transparent)]
    Exec(#[from] ExecError),
    #[error("the host could not change the file (status {0:?})")]
    Failed(Option<i32>),
}

/// Adds and removes hook entries through the host's exec channel.
#[derive(Clone)]
pub struct ConfigEntries {
    exec: Arc<dyn HostExec>,
}

impl std::fmt::Debug for ConfigEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigEntries").finish_non_exhaustive()
    }
}

impl ConfigEntries {
    #[must_use]
    pub fn new(exec: Arc<dyn HostExec>) -> Self {
        Self { exec }
    }

    /// Adds `entry` on `host` if `consent` is a yes to exactly it there.
    /// Without one, nothing runs on the host.
    pub async fn add(
        &self,
        host: &HostRef,
        entry: &ConfigEntry,
        consent: Option<&Consent>,
    ) -> Result<AddedEntry, EntryError> {
        let consent = consent
            .filter(|c| {
                c.change == Change::Add
                    && c.answer == Answer::Yes
                    && c.host == *host
                    && c.entry == *entry
            })
            .ok_or(EntryError::NoConsent)?;
        check(entry)?;
        match self.run(host, ADD, entry).await {
            Err(EntryError::Failed(Some(3))) => return Err(EntryError::AlreadyPresent),
            result => result?,
        }
        Ok(AddedEntry {
            host: host.clone(),
            entry: entry.clone(),
            consented_at_ms: consent.at_ms,
        })
    }

    /// Removes an entry this device added: the user's Remove in the host's
    /// settings.
    pub async fn remove(
        &self,
        added: &AddedEntry,
        confirmation: Option<&Consent>,
    ) -> Result<(), EntryError> {
        confirmation
            .filter(|c| {
                c.change == Change::Remove
                    && c.answer == Answer::Yes
                    && c.host == added.host
                    && c.entry == added.entry
            })
            .ok_or(EntryError::NoConsent)?;
        check(&added.entry)?;
        match self.run(&added.host, REMOVE, &added.entry).await {
            Err(EntryError::Failed(Some(4))) => Err(EntryError::Ambiguous),
            result => result,
        }
    }

    async fn run(
        &self,
        host: &HostRef,
        script: &str,
        entry: &ConfigEntry,
    ) -> Result<(), EntryError> {
        let request = ExecRequest::new(vec![
            "sh".into(),
            "-c".into(),
            script.into(),
            "sh".into(),
            entry.file.clone(),
            entry.line.clone(),
        ])
        .limited(4096, WRITE_TIMEOUT);
        let output = self.exec.run(host, request).await?;
        if output.code == Some(0) {
            Ok(())
        } else {
            Err(EntryError::Failed(output.code))
        }
    }
}

/// One line with no control character, for an absolute POSIX path.
fn check(entry: &ConfigEntry) -> Result<(), EntryError> {
    let line_ok = !entry.line.is_empty()
        && entry.line.len() <= MAX_ENTRY
        && !entry.line.chars().any(char::is_control);
    let file_ok = entry.file.starts_with('/')
        && entry.file.len() <= MAX_PATH
        && !entry.file.chars().any(char::is_control);
    if line_ok && file_ok {
        Ok(())
    } else {
        Err(EntryError::Invalid)
    }
}

#[cfg(test)]
mod tests;
