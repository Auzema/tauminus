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
//!
//! Each write holds an exclusive kernel write lease, which only Linux grants
//! to an unprivileged process. A macOS host, whose kernel keeps leases for
//! Apple-entitled callers, refuses with [`EntryError::LeaseUnavailable`].

use std::sync::Arc;
pub mod registry;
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
const ADD: &str = concat!(
    r#"umask 077
f=$1 l=$2
[ ! -L "$f" ] || exit 5
if [ -f "$f" ]; then
    grep -qxF -- "$l" "$f"
    case $? in 0) exit 3;; 1) ;; *) exit 1;; esac
fi
command -v python3 >/dev/null 2>&1 || exit 9
python3 -I - "$f" <<'PY'
"#,
    include_str!("config_entry/lease.py"),
    r#"PY
status=$?
[ "$status" -eq 0 ] || exit "$status"
if [ -s "$f" ] && [ -n "$(tail -c 1 "$f")" ]; then printf '\n' >> "$f" || exit 1; fi
printf '%s\n' "$l" >> "$f""#
);

/// Removes the recorded line only if it is unambiguous, keeping the file and its mode.
const REMOVE: &str = concat!(
    r#"umask 077
f=$1 l=$2 receipt=$3
# Walk the parent before treating a missing name as absent. A refused
# traversal or directory read keeps the receipt for another attempt.
parent=${f%/*}; name=${f##*/}
cd "${parent:-/}" || exit 1
[ -x . ] || exit 1
f=./$name
[ ! -L "$f" ] || exit 1
# A killed remover may have captured the file without publishing yet.
# Restore only this receipt's verified regular inode, without replacing
# any newer public file. A still-running remover owns its transaction.
for previous in "./.tauminus-hook-$receipt-"????????; do
    [ -d "$previous" ] && [ ! -L "$previous" ] || continue
    old=$previous/held/$name
    if [ ! -e "$old" ] && [ ! -L "$old" ]; then continue; fi
    [ -f "$old" ] && [ ! -L "$old" ] || exit 7
    IFS= read -r pid < "$previous/pid" || exit 7
    case $pid in ''|*[!0-9]*) exit 7;; esac
    kill -0 "$pid" 2>/dev/null && exit 7
    [ ! -L "$previous/held" ] && [ ! -L "$previous/new" ] && [ ! -L "$previous/original" ] || exit 7
    if [ "$old" -ef "$previous/sentinel" ]; then
        # Nothing was displaced. An editor may have replaced or removed the
        # public name since then; inspect that current name from scratch.
        [ ! -L "$previous/sentinel" ] || exit 7
    elif [ ! "$old" -ef "$previous/original" ]; then
        exit 7
    elif [ -e "$f" ]; then
        # A replacement may contain only the racing writer's settings.
        # Preserve both versions until the user reconciles them.
        [ "$f" -ef "$old" ] || [ "$f" -ef "$previous/new/$name" ] || exit 7
    else
        ln -P "$old" . || exit 7
    fi
    rm -f "$old" "$previous/original" "$previous/base" "$previous/sentinel" \
        "$previous/new/$name" "$previous/pid"
    rmdir "$previous/held" "$previous/new" "$previous" || exit 7
done
if [ ! -f "$f" ]; then
    # An abrupt host shutdown can interrupt publication after the name was
    # claimed. Keep the receipt and the captured config available for recovery.
    for held in ./.tauminus-hook-*/held/"$name" "$f".tauminus.????????/held/"$name"; do
        if [ -e "$held" ] || [ -L "$held" ]; then exit 7; fi
    done
    # The recorded path has no control characters. A complete, successful
    # directory listing must lack its basename; any ambiguity keeps it.
    names=$(LC_ALL=C ls -1A .) || exit 1
    printf '%s\n' "$names" | grep -qxF -- "$name"
    case $? in 1) exit 0;; *) exit 1;; esac
fi
[ -r "$f" ] && [ -w "$f" ] || exit 1
work=$(mktemp -d "./.tauminus-hook-$receipt-XXXXXXXX") || exit 1
held=$work/held/$name
next=$work/new/$name
cleanup() {
    # A racing save can fill the public name. Never replace it while restoring.
    # Leave the displaced file in the private directory if both versions exist.
    if [ -e "$held" ] || [ -L "$held" ]; then
        if [ "$held" -ef "$work/sentinel" ] || [ "$published" = yes ] ||
           ln -P "$held" .; then
            rm -f "$held"
        else
            exit 7
        fi
    fi
    rm -f "$work/original" "$work/base" "$work/sentinel" "$work/pid" "$next"
    rmdir "$work/held" "$work/new" "$work" 2>/dev/null || :
}
published=no
trap cleanup 0
trap 'exit 1' HUP INT TERM
printf '%s\n' "$$" > "$work/pid" || exit 1
mkdir "$work/held" "$work/new" || exit 1
# Retain the original inode and a byte snapshot. A writer may change the
# existing inode or publish an entirely new one while the removal is staged.
ln -P "$f" "$work/original" || exit 1
[ ! -L "$work/original" ] && [ -f "$work/original" ] || exit 5
cp -p "$work/original" "$work/base" || exit 1
unchanged() {
    [ ! -L "$1" ] && [ "$1" -ef "$work/original" ] && cmp -s "$work/base" "$1"
}
count=$(grep -xcF -- "$l" "$work/base")
case $? in 1) unchanged "$f" || exit 6; exit 0;; 0) ;; *) exit 1;; esac
[ "$count" = 1 ] || exit 4
cp -p "$work/base" "$next" || exit 1
while :; do
    IFS= read -r current
    s=$?
    if [ "$s" -ne 0 ] && [ -z "$current" ]; then break; fi
    if [ "$current" != "$l" ]; then
        printf '%s' "$current" || exit 1
        if [ "$s" -eq 0 ]; then printf '\n' || exit 1; fi
    fi
    if [ "$s" -ne 0 ]; then break; fi
done < "$work/base" > "$next" || exit 1
unchanged "$f" || exit 6
# Claim the actual directory entry, then validate what the rename captured.
# The existing regular sentinel also precludes moving a directory into it.
: > "$work/sentinel" && ln "$work/sentinel" "$held" || exit 1
mv -f "$f" "$held" || exit 1
unchanged "$held" || exit 6
# A descriptor opened before the claim can modify bytes or permissions.
# Hold an exclusive kernel lease across the final checks and publication.
command -v python3 >/dev/null 2>&1 || exit 9
python3 -I - "$held" "$work/base" "$next" "$f" <<'PY'
"#,
    include_str!("config_entry/lease.py"),
    r#"PY
status=$?
[ "$status" -eq 0 ] || exit "$status"
published=yes"#
);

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
    #[error("choose a regular config file directly instead of a symbolic link")]
    Symlink,
    #[error("the config file changed during removal; inspect it and retry")]
    Changed,
    #[error(
        "hook removal is incomplete; inspect the sibling Tauminus recovery directory under held and try again"
    )]
    Interrupted,
    #[error("another process has the config open; close it and try again")]
    InUse,
    #[error(
        "this host cannot verify exclusive access to config writes; removal needs Python 3 and filesystem lease support"
    )]
    LeaseUnavailable,
    #[error("the recorded hook entry was not found on this host")]
    Unknown,
    #[error("ownership is unconfirmed; inspect this entry on its host")]
    Unconfirmed,
    #[error("the saved host now points to a different login")]
    Replaced,
    #[error("open a connection to the recorded host first")]
    Offline,
    #[error("cannot access the hook receipt: {0}")]
    Receipt(String),
    #[error(transparent)]
    Exec(#[from] ExecError),
    #[error("the host could not change the file (status {0:?})")]
    Failed(Option<i32>),
}

/// Adds and removes hook entries through the host's exec channel.
#[derive(Clone)]
pub struct ConfigEntries {
    leases: Arc<dyn tauminus_app::host_install::InstallLeases>,
    registry: registry::Registry,
}

impl std::fmt::Debug for ConfigEntries {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfigEntries").finish_non_exhaustive()
    }
}

impl ConfigEntries {
    #[must_use]
    pub fn new(
        leases: Arc<dyn tauminus_app::host_install::InstallLeases>,
        directory: std::path::PathBuf,
    ) -> Self {
        Self {
            leases,
            registry: registry::Registry::new(directory),
        }
    }

    /// Reads only local ownership receipts. Listing never connects to the host.
    pub fn list(&self, host: &HostRef) -> Result<Vec<registry::Receipt>, EntryError> {
        self.registry.list(host)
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
        let lease = self
            .leases
            .lease(host)
            .await
            .map_err(|_| EntryError::Offline)?;
        let pending =
            self.registry
                .reserve(host, entry, consent.at_ms, lease.binding.as_deref())?;
        match Self::run(lease.exec.as_ref(), host, ADD, entry, None).await {
            Err(EntryError::Failed(Some(3))) => {
                pending.discard()?;
                return Err(EntryError::AlreadyPresent);
            }
            Err(EntryError::Failed(Some(5))) => {
                pending.discard()?;
                return Err(EntryError::Symlink);
            }
            Err(EntryError::Failed(Some(code @ (8 | 9)))) => {
                pending.discard()?;
                return Err(if code == 8 {
                    EntryError::InUse
                } else {
                    EntryError::LeaseUnavailable
                });
            }
            result => result?,
        }
        pending.commit()?;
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
        host: &HostRef,
        receipt: &str,
        confirmation: Option<&Consent>,
    ) -> Result<(), EntryError> {
        let owned = self.registry.claim(host, receipt)?;
        let added = &owned.receipt.added;
        confirmation
            .filter(|c| {
                c.change == Change::Remove
                    && c.answer == Answer::Yes
                    && c.host == added.host
                    && c.entry == added.entry
            })
            .ok_or(EntryError::NoConsent)?;
        check(&added.entry)?;
        let lease = self
            .leases
            .lease(host)
            .await
            .map_err(|_| EntryError::Offline)?;
        if lease.binding != owned.receipt.binding {
            return Err(EntryError::Replaced);
        }
        match Self::run(
            lease.exec.as_ref(),
            host,
            REMOVE,
            &added.entry,
            Some(receipt),
        )
        .await
        {
            Err(EntryError::Failed(Some(4))) => Err(EntryError::Ambiguous),
            Err(EntryError::Failed(Some(5))) => Err(EntryError::Symlink),
            Err(EntryError::Failed(Some(6))) => Err(EntryError::Changed),
            Err(EntryError::Failed(Some(7))) => Err(EntryError::Interrupted),
            Err(EntryError::Failed(Some(8))) => Err(EntryError::InUse),
            Err(EntryError::Failed(Some(9))) => Err(EntryError::LeaseUnavailable),
            Ok(()) => owned.retire(),
            Err(error) => Err(error),
        }
    }

    async fn run(
        exec: &dyn HostExec,
        host: &HostRef,
        script: &str,
        entry: &ConfigEntry,
        receipt: Option<&str>,
    ) -> Result<(), EntryError> {
        let mut argv = vec![
            "sh".into(),
            "-c".into(),
            script.into(),
            "sh".into(),
            entry.file.clone(),
            entry.line.clone(),
        ];
        argv.extend(receipt.map(str::to_owned));
        let request = ExecRequest::new(argv).limited(4096, WRITE_TIMEOUT);
        let output = exec.run(host, request).await?;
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
