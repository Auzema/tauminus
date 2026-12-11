// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Copying an agent CLI token from the vault to a host (spec 27-R9,
//! ADR 0038).
//!
//! A copy takes two calls. [`AgentTokens::review`] reads what the copy would
//! do and writes nothing: the vault record by name, the file it would create
//! and the host's other accounts. [`AgentTokens::copy`] runs one reviewed
//! copy. It first asks through [`CopyConsent`], a native dialog that names
//! the host and warns about its other accounts and that the web view cannot
//! answer. A cancel before the write, a "no", an expired review, a reconnect
//! or a change in the host's accounts writes nothing.
//!
//! The token reaches the host only on the command's standard input, never in
//! a temporary file outside the destination folder, and lands in a new file
//! created with mode 0600 only when every byte arrived. An existing file is never replaced. The token is never
//! returned, logged, put in an argument, or kept outside the vault.
//!
//! Tokens never sync: a vault record that this device shares through sync is
//! refused. A copy marks its record device-only in the vault before the token
//! is read ([`Vault::keep_on_device`]), so sharing can never be turned on for
//! it afterwards and the shared export leaves it out. Nothing else about a
//! copy is stored.
//!
//! Complexity: a review is one account probe of the host (at most
//! [`PROBE_OUTPUT`] bytes read, each listing held to [`LISTING_LIMIT`] bytes on
//! the host, O(n log n) to sort the names it lists) and a copy
//! adds one write. At most [`MAX_REVIEWS`] reviews wait at once; finding one
//! is O(1) and pruning the expired ones is O([`MAX_REVIEWS`]).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use thiserror::Error;
use tokio::sync::watch;
use tokio::time::Instant;
use zeroize::Zeroizing;

use tauminus_domain::agent_launch::AgentCli;
use tauminus_domain::agent_token::{
    MAX_LISTED_USERS, TokenDestination, is_shown_user, is_token_text,
};
use tauminus_domain::{HostRef, SecretSlot};

use crate::hosts::HostBook;
use crate::ports::{BoundHostExec, BoxFuture, ExecError, ExecOutput, ExecRequest, HostExec};
use crate::vault::{Vault, VaultError};

/// Reviews that may wait at once. A new one past this drops the oldest
/// review that is not copying.
pub const MAX_REVIEWS: usize = 16;
/// How long a review stays valid.
pub const REVIEW_LIFETIME: Duration = Duration::from_mins(5);
/// Bytes of the account probe's output read; more is treated as unknown.
pub const PROBE_OUTPUT: usize = 64 * 1024;
/// Bytes of one listing (`who`, or the account database) the probe reads on
/// the host, which bounds the host shell's memory; a longer listing is
/// treated as unknown. [`PROBE`] spells it out. The probe's whole output is
/// still read only up to [`PROBE_OUTPUT`], the limit that binds first.
pub const LISTING_LIMIT: usize = 1024 * 1024;
const HOST_TIMEOUT: Duration = Duration::from_secs(20);
const PROBE_END: &str = "tauminus-users-end";
/// `$0` of both scripts, so a process listing names what runs.
const SCRIPT_NAME: &str = "tauminus-agent-token";

/// Reports what [`parse_users`] needs to name the host's other people,
/// one tagged line each: this login (`me`), the terminal this command runs
/// on when it has one (`tty`, from `$SSH_TTY` or `tty`, plain device names
/// only), the `passwd:`
/// sources of `/etc/nsswitch.conf` (`nss`, after `nss-read` when the file
/// could be read), the login sessions (`who`), and each account whose shell
/// lets it log in (`user <uid> <name>`), whatever its UID. A shell named
/// `nologin`, `false`, `sync`, `halt` or `shutdown` does not; an empty one is
/// `/bin/sh` and does. macOS says `os darwin`: its directory services are not
/// read.
///
/// `bounded` streams a listing through `head -c` and `awk`, so the shell
/// never holds more than [`LISTING_LIMIT`] bytes of it. Its producer's exit
/// status comes back on file descriptor 3, which is all the command
/// substitution captures; the listing itself goes to file descriptor 4, the
/// script's output. `who` prints nothing and succeeds when the host keeps no
/// session database, so a host without a readable one exits 74 as well. The
/// completion marker follows only listings that succeeded: a missing session
/// database, a failed `who`, `getent` or `/etc/passwd` read, a listing past
/// the limit, an empty account listing or a failed filter exits 74 without
/// it, and the host's other people are then unknown.
const PROBE: &str = r#"exec 4>&1
me=$(id -un) || exit 70
printf 'me %s\n' "$me"
own_tty=${SSH_TTY:-}
if test -z "$own_tty"; then own_tty=$(tty 2>/dev/null) || own_tty=; fi
case $own_tty in
  /dev/*[!A-Za-z0-9/._-]*) ;;
  /dev/?*) printf 'tty %s\n' "${own_tty#/dev/}" ;;
esac
if test "$(uname -s)" = Darwin; then printf 'os darwin\n'; fi
if test -r /etc/nsswitch.conf; then
  printf 'nss-read\n'
  sed -n 's/^[[:space:]]*passwd[[:space:]]*:/nss /p' /etc/nsswitch.conf
fi
sessions() {
  for db in /run/utmp /var/run/utmp /var/run/utx.active /var/adm/utmpx; do
    if test -r "$db"; then LC_ALL=C who; return; fi
  done
  return 74
}
accounts() {
  if command -v getent >/dev/null 2>&1; then getent passwd
  elif test -r /etc/passwd; then cat /etc/passwd
  else return 74
  fi
}
bounded() {
  rc=$({ { "$2" 2>/dev/null; printf '%s\n' "$?" >&3; } | head -c 1048577 |
    LC_ALL=C awk -v max=1048576 "{ n += length(\$0) + 1 } n > max { exit 75 } $1" >&4; } 3>&1) &&
    test "$rc" = 0
}
bounded '{ print "who " $0 }' sessions || exit 74
bounded 'BEGIN { FS = ":" } $7 !~ /(^|\/)(nologin|false|sync|halt|shutdown)$/ { print "user " $3 " " $1 } END { if (NR == 0) exit 74 }' accounts || exit 74
printf '%s\n' tauminus-users-end
"#;

/// Creates `$HOME/$1/$2` from standard input, `$3` bytes, mode 0600, and
/// never replaces a file: the bytes go to a new private file first, and a
/// hard link publishes it only when the name is free. The folder must be a
/// real folder this account owns that neither its group nor others can
/// write to (exit 71), so no one else can swap the file or its link.
const WRITE: &str = r#"set -euf
umask 077
case "${HOME:-}" in /*) ;; *) exit 70 ;; esac
dir=$HOME/$1
dest=$dir/$2
unsafe() { printf 'tauminus: %s\n' "$1" >&2; exit 71; }
if test -e "$dir" || test -L "$dir"; then
  if test -L "$dir" || ! test -d "$dir"; then unsafe "$dir is not a folder"; fi
else
  mkdir "$dir" || unsafe "$dir could not be created"
fi
set -- "$2" "$3" $(LC_ALL=C ls -ldn -- "$dir")
test "$5" = "$(id -u)" || unsafe "$dir is owned by another account"
case $3 in
  ?????w*|????????w*) unsafe "$dir can be written by other accounts" ;;
esac
if test -e "$dest" || test -L "$dest"; then exit 72; fi
tmp=
trap 'if test -n "$tmp"; then rm -f "$tmp"; fi' EXIT HUP INT TERM
tmp=$(mktemp "$dir/.tauminus-token.XXXXXX") || exit 73
cat > "$tmp" || exit 73
test "$(wc -c < "$tmp" | tr -d ' ')" = "$2" || exit 73
if ! ln "$tmp" "$dest"; then
  if test -e "$dest"; then exit 72; fi
  exit 73
fi
if test -L "$dest" || ! test -f "$dest"; then exit 73; fi
"#;

/// The host's login accounts other than the one the copy runs as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OtherUsers {
    /// `names` holds at most [`MAX_LISTED_USERS`] of the `count` other
    /// accounts, those plain enough to show. `sessions` counts the logins of
    /// the copy's own account other than the one session the probe ran on,
    /// when the probe could name its terminal; otherwise every one of them.
    Known {
        count: usize,
        names: Vec<String>,
        sessions: usize,
    },
    /// The host did not say, said more than was read, could not list its
    /// login sessions, or keeps accounts in a directory that cannot be listed
    /// (`passwd:` names a source other than files, compat or systemd, or
    /// macOS directory services).
    Unknown,
}

impl OtherUsers {
    /// Whether the confirmation warns: other accounts, other sessions of
    /// this account, or none known.
    #[must_use]
    pub fn shared(&self) -> bool {
        !matches!(
            self,
            Self::Known {
                count: 0,
                sessions: 0,
                ..
            }
        )
    }
}

/// What a copy would do, as the confirmation shows it. Holds no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopyReview {
    /// Names this review in [`AgentTokens::copy`] and [`AgentTokens::cancel`].
    pub review: String,
    pub host: HostRef,
    pub host_label: String,
    pub cli: AgentCli,
    pub record_name: String,
    /// Such as `~/.codex/auth.json`.
    pub destination: String,
    pub others: OtherUsers,
}

impl CopyReview {
    /// The question the native dialog asks: the host, the file, and the
    /// warning about the host's other accounts and sessions.
    #[must_use]
    pub fn question(&self) -> String {
        let mut text = format!(
            "Copy the {} token from the vault record \"{}\" to {}?\n\nTauminus creates {} there. Your account on that host and its administrators can read it.",
            self.cli.name(),
            self.record_name,
            self.host_label,
            self.destination,
        );
        match &self.others {
            OtherUsers::Known {
                count,
                names,
                sessions,
            } => {
                if *count == 0 {
                    text.push_str("\n\nTauminus found no other local accounts on this host.");
                } else {
                    let _ = write!(
                        text,
                        "\n\nWarning: this host has {count} other {}",
                        if *count == 1 { "account" } else { "accounts" }
                    );
                    if !names.is_empty() {
                        let _ = write!(text, ": {}", names.join(", "));
                        if names.len() < *count {
                            let _ = write!(text, " and {} more", count - names.len());
                        }
                    }
                    text.push_str(". An administrator of the host can read the token.");
                }
                if *sessions > 0 {
                    let _ = write!(
                        text,
                        "\n\nWarning: your account has {sessions} other login {} on this host. Anyone using {} can read the token.",
                        if *sessions == 1 {
                            "session"
                        } else {
                            "sessions"
                        },
                        if *sessions == 1 { "it" } else { "them" },
                    );
                }
            }
            OtherUsers::Unknown => text.push_str(
                "\n\nWarning: Tauminus could not tell whether other people use this host.",
            ),
        }
        text
    }
}

/// The person's own yes, asked in a dialog the web view cannot answer.
pub trait CopyConsent: Send + Sync + 'static {
    fn confirm(&self, question: String) -> BoxFuture<'_, bool>;
}

/// Why a review or a copy did not happen. No variant holds the token.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AgentTokenError {
    #[error("{0} reads its token from no file Tauminus can create. Sign in to it on the host.")]
    Unsupported(AgentCli),
    #[error("Unlock the vault to copy an agent token.")]
    Locked,
    #[error("The vault record is gone or has no password.")]
    Missing,
    #[error(
        "This vault record is shared through sync. Agent tokens never sync: turn sync off for the record, or choose another."
    )]
    Synced,
    #[error(
        "The vault record must hold one token of printable characters with no spaces or quotes."
    )]
    NotToken,
    #[error("The vault record could not be read: {0}")]
    Unavailable(String),
    #[error("The saved host is gone.")]
    HostGone,
    #[error("The host could not be reached. Connect to it and review the copy again.")]
    Unreachable,
    #[error("The host needs a POSIX shell for Tauminus to copy a token.")]
    NoShell,
    #[error("This review expired or was cancelled. Review the copy again.")]
    Expired,
    #[error("This copy is already running.")]
    Busy,
    #[error(
        "The host changed since the review: it reconnected or its accounts changed. Nothing was written. Review the copy again."
    )]
    Changed,
    #[error("The copy was cancelled. Nothing was written.")]
    Cancelled,
    #[error(
        "{0} already exists on the host. Tauminus never replaces it: remove it there first, or sign in to the CLI on the host."
    )]
    Exists(String),
    #[error(
        "Tauminus writes a token only into a folder your account owns and no other account can write to. Check {0} on the host. Nothing was written."
    )]
    UnsafeFolder(String),
    #[error("The host did not create {0}. Nothing was replaced.")]
    Failed(String),
    #[error("The copy stopped while it ran. Check {0} on the host.")]
    Unconfirmed(String),
}

struct Pending {
    host: HostRef,
    cli: AgentCli,
    record: String,
    destination: TokenDestination,
    others: OtherUsers,
    question: String,
    bound: Arc<dyn BoundHostExec>,
    generation: Option<u64>,
    cancel: watch::Sender<bool>,
    at: Instant,
    copying: bool,
}

/// A review taken for its copy.
struct Taken {
    host: HostRef,
    record: String,
    destination: TokenDestination,
    others: OtherUsers,
    question: String,
    bound: Arc<dyn BoundHostExec>,
    generation: Option<u64>,
    cancel: watch::Receiver<bool>,
}

/// Makes a review id: 16 random bytes.
pub type NewReviewId = Arc<dyn Fn() -> [u8; 16] + Send + Sync>;

/// The agent token copy use case.
pub struct AgentTokens {
    vault: Arc<Vault>,
    exec: Arc<dyn HostExec>,
    hosts: Arc<HostBook>,
    consent: Arc<dyn CopyConsent>,
    new_id: NewReviewId,
    reviews: StdMutex<HashMap<String, Pending>>,
}

impl std::fmt::Debug for AgentTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentTokens").finish_non_exhaustive()
    }
}

impl AgentTokens {
    #[must_use]
    pub fn new(
        vault: Arc<Vault>,
        exec: Arc<dyn HostExec>,
        hosts: Arc<HostBook>,
        consent: Arc<dyn CopyConsent>,
        new_id: NewReviewId,
    ) -> Self {
        Self {
            vault,
            exec,
            hosts,
            consent,
            new_id,
            reviews: StdMutex::new(HashMap::new()),
        }
    }

    /// What copying `record`'s password to `host` for `cli` would do.
    /// Writes nothing.
    ///
    /// # Errors
    /// [`AgentTokenError`] for a CLI without a token file, a locked vault, a
    /// record that is gone, empty or synced, or a host that cannot be asked.
    pub async fn review(
        &self,
        host: HostRef,
        cli: AgentCli,
        record: &str,
    ) -> Result<CopyReview, AgentTokenError> {
        let destination =
            TokenDestination::for_cli(cli).ok_or(AgentTokenError::Unsupported(cli))?;
        let record_name = self.usable_record(record).await?;
        let host_label = match &host {
            HostRef::Local => "This computer".to_owned(),
            HostRef::Saved(id) => self
                .hosts
                .label(id)
                .ok_or(AgentTokenError::HostGone)?
                .as_str()
                .to_owned(),
        };
        let bound = self
            .exec
            .bind(&host, false)
            .await
            .map_err(|_| AgentTokenError::Unreachable)?;
        let others = probe(bound.as_ref(), &host).await?;
        let id = (self.new_id)().iter().fold(String::new(), |mut hex, b| {
            let _ = write!(hex, "{b:02x}");
            hex
        });
        let review = CopyReview {
            review: id.clone(),
            host: host.clone(),
            host_label,
            cli,
            record_name,
            destination: destination.display(),
            others: others.clone(),
        };
        let pending = Pending {
            host,
            cli,
            record: record.to_owned(),
            destination,
            others,
            question: review.question(),
            generation: bound.ssh_connection_generation(),
            bound,
            cancel: watch::channel(false).0,
            at: Instant::now(),
            copying: false,
        };
        let mut reviews = self.reviews();
        prune(&mut reviews);
        if reviews.len() >= MAX_REVIEWS
            && let Some(oldest) = reviews
                .iter()
                .filter(|(_, p)| !p.copying)
                .min_by_key(|(_, p)| p.at)
                .map(|(id, _)| id.clone())
        {
            reviews.remove(&oldest);
        }
        if reviews.len() >= MAX_REVIEWS {
            return Err(AgentTokenError::Busy);
        }
        reviews.insert(id, pending);
        Ok(review)
    }

    /// Runs the reviewed copy once, after the person's yes in the native
    /// dialog. The review is spent whatever the outcome.
    ///
    /// # Errors
    /// [`AgentTokenError::Cancelled`] for a "no" or a cancel before the
    /// write, [`AgentTokenError::Changed`] when the host reconnected or its
    /// accounts changed, and the others as [`AgentTokens::review`] gives
    /// them. Each of those writes nothing.
    pub async fn copy(
        &self,
        review: &str,
        host: &HostRef,
        cli: AgentCli,
    ) -> Result<(), AgentTokenError> {
        let taken = {
            let mut reviews = self.reviews();
            prune(&mut reviews);
            let pending = reviews.get_mut(review).ok_or(AgentTokenError::Expired)?;
            if pending.copying {
                return Err(AgentTokenError::Busy);
            }
            if pending.host != *host || pending.cli != cli {
                reviews.remove(review);
                return Err(AgentTokenError::Changed);
            }
            pending.copying = true;
            Taken {
                host: pending.host.clone(),
                record: pending.record.clone(),
                destination: pending.destination,
                others: pending.others.clone(),
                question: pending.question.clone(),
                bound: Arc::clone(&pending.bound),
                generation: pending.generation,
                cancel: pending.cancel.subscribe(),
            }
        };
        let outcome = self.run_copy(taken).await;
        self.reviews().remove(review);
        outcome
    }

    /// Drops a review, and stops its copy if one runs. `false` when no such
    /// review waits. A review dropped before its write writes nothing.
    pub fn cancel(&self, review: &str) -> bool {
        let mut reviews = self.reviews();
        match reviews.get(review) {
            Some(pending) if pending.copying => {
                pending.cancel.send_replace(true);
                true
            }
            Some(_) => reviews.remove(review).is_some(),
            None => false,
        }
    }

    async fn run_copy(&self, taken: Taken) -> Result<(), AgentTokenError> {
        let stopped = || *taken.cancel.borrow();
        if !self.consent.confirm(taken.question.clone()).await || stopped() {
            return Err(AgentTokenError::Cancelled);
        }
        // The reviewed connection, still open, with the reviewed accounts. A
        // live-only bind never logs in again.
        let current = self
            .exec
            .bind(&taken.host, true)
            .await
            .map_err(|_| AgentTokenError::Changed)?;
        if current.ssh_connection_generation() != taken.generation
            || probe(taken.bound.as_ref(), &taken.host).await.ok() != Some(taken.others.clone())
        {
            return Err(AgentTokenError::Changed);
        }
        self.usable_record(&taken.record).await?;
        let secret = self
            .vault
            .credentials(&taken.record)
            .await
            .map_err(record_error)?
            .fetch(SecretSlot::Password)
            .await
            .map_err(|e| AgentTokenError::Unavailable(e.to_string()))?
            .ok_or(AgentTokenError::Missing)?;
        if !is_token_text(&secret) {
            return Err(AgentTokenError::NotToken);
        }
        // Kept on this device for good before the token leaves the vault, and only once it is
        // a token: the mark and the sharing check are one vault operation. A record another
        // device's sync put under this id since the read is shared, and refused here.
        if self
            .vault
            .keep_on_device(&taken.record)
            .await
            .map_err(record_error)?
            .sync
        {
            return Err(AgentTokenError::Synced);
        }
        let (head, tail) = taken.destination.frame();
        let contents = Zeroizing::new(format!("{head}{}{tail}", secret.as_str()));
        drop(secret);
        if stopped() {
            return Err(AgentTokenError::Cancelled);
        }
        let shown = taken.destination.display();
        let folder = taken.destination.folder;
        let request = write_request(taken.destination, contents.as_bytes());
        drop(contents);
        let output = taken
            .bound
            .run_cancellable(request, Some(taken.cancel.clone()))
            .await;
        match output {
            Ok(out) if out.code == Some(0) => Ok(()),
            Ok(out) if out.code == Some(72) => Err(AgentTokenError::Exists(shown)),
            Ok(out) if out.code == Some(71) => {
                Err(AgentTokenError::UnsafeFolder(format!("~/{folder}")))
            }
            Ok(out) if matches!(out.code, Some(70 | 73)) => Err(AgentTokenError::Failed(shown)),
            Ok(_) | Err(ExecError::Cancelled | ExecError::TimedOut) => {
                Err(AgentTokenError::Unconfirmed(shown))
            }
            Err(ExecError::Spawn(_)) => Err(AgentTokenError::NoShell),
            Err(_) => Err(AgentTokenError::Unconfirmed(shown)),
        }
    }

    /// The record's name, when it is open, has a password and stays on
    /// this device.
    async fn usable_record(&self, record: &str) -> Result<String, AgentTokenError> {
        let summary = self
            .vault
            .peek(record)
            .await
            .map_err(record_error)?
            .ok_or(AgentTokenError::Missing)?;
        if !summary.has_password {
            return Err(AgentTokenError::Missing);
        }
        if summary.sync {
            return Err(AgentTokenError::Synced);
        }
        Ok(summary.name)
    }

    fn reviews(&self) -> std::sync::MutexGuard<'_, HashMap<String, Pending>> {
        self.reviews.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The write of `contents` to `destination`. The token reaches the host on
/// standard input only, never buffered outside the destination folder: the
/// request is not atomic, because an atomic one is first written to a file
/// in the host's `${TMPDIR:-/tmp}`. [`WRITE`] itself counts the bytes and
/// removes a short file, so a cut transfer publishes nothing.
fn write_request(destination: TokenDestination, contents: &[u8]) -> ExecRequest {
    let mut request = ExecRequest::new(vec![
        "sh".into(),
        "-c".into(),
        WRITE.into(),
        SCRIPT_NAME.into(),
        destination.folder.into(),
        destination.file.into(),
        contents.len().to_string(),
    ])
    .limited(4096, HOST_TIMEOUT)
    .with_stdin(contents.to_vec());
    request.atomic_stdin = false;
    request
}

fn record_error(error: VaultError) -> AgentTokenError {
    match error {
        VaultError::Locked => AgentTokenError::Locked,
        VaultError::Missing | VaultError::NoSuchIdentity(_) => AgentTokenError::Missing,
        other => AgentTokenError::Unavailable(other.to_string()),
    }
}

/// Drops expired reviews that are not copying.
fn prune(reviews: &mut HashMap<String, Pending>) {
    reviews.retain(|_, p| p.copying || p.at.elapsed() < REVIEW_LIFETIME);
}

/// Asks the host for its other login accounts. A host that answers oddly
/// gives [`OtherUsers::Unknown`]; one that cannot run `sh` is an error.
/// On this computer `SSH_TTY` is whatever the app was started with, which
/// may name a terminal another session uses now, so the probe runs without it.
async fn probe(bound: &dyn BoundHostExec, host: &HostRef) -> Result<OtherUsers, AgentTokenError> {
    let mut request = ExecRequest::new(vec![
        "sh".into(),
        "-c".into(),
        PROBE.into(),
        SCRIPT_NAME.into(),
    ])
    .limited(PROBE_OUTPUT, HOST_TIMEOUT);
    if *host == HostRef::Local {
        request.env_remove.push("SSH_TTY".into());
    }
    match bound.run(request).await {
        Ok(out) => Ok(probed_users(&out)),
        Err(ExecError::TimedOut) => Ok(OtherUsers::Unknown),
        Err(ExecError::Spawn(_)) => Err(AgentTokenError::NoShell),
        Err(_) => Err(AgentTokenError::Unreachable),
    }
}

/// The other accounts a finished probe reported: unknown unless it exited 0
/// with all of its output, which then ends with the completion marker.
fn probed_users(out: &ExecOutput) -> OtherUsers {
    if out.code == Some(0) && !out.truncated && !out.stopped_at_cap {
        parse_users(&out.stdout)
    } else {
        OtherUsers::Unknown
    }
}

/// Whether the `passwd:` sources keep every account where `getent` lists
/// it: local files, or systemd's own users. A directory such as LDAP, SSSD
/// or NIS may list nothing even when it holds accounts.
fn local_sources(sources: &str) -> bool {
    let sources = sources
        .split_once('#')
        .map_or(sources, |(before, _)| before);
    let mut rest = sources;
    let mut words = Vec::new();
    // `[NOTFOUND=return]` and the like are actions, not sources.
    while let Some(open) = rest.find('[') {
        words.extend(rest[..open].split_whitespace());
        rest = rest[open..].split_once(']').map_or("", |(_, after)| after);
    }
    words.extend(rest.split_whitespace());
    words
        .iter()
        .all(|source| matches!(*source, "files" | "compat" | "systemd"))
}

/// The other accounts and sessions in the probe's output. O(n log n) in
/// the output, to sort and count the names once.
fn parse_users(stdout: &[u8]) -> OtherUsers {
    let Ok(text) = std::str::from_utf8(stdout) else {
        return OtherUsers::Unknown;
    };
    let Some(body) = text.strip_suffix(&format!("{PROBE_END}\n")) else {
        return OtherUsers::Unknown;
    };
    let mut me = None;
    let mut own_tty = None;
    let mut nss_read = false;
    let mut nss_local = true;
    let mut sessions = Vec::new();
    let mut accounts = Vec::new();
    for line in body.lines() {
        let (tag, rest) = line.split_once(' ').unwrap_or((line, ""));
        match tag {
            "me" => me = Some(rest),
            "tty" => own_tty = Some(rest),
            "nss-read" => nss_read = true,
            "nss" => nss_local &= local_sources(rest),
            "who" => sessions.push(rest),
            "user" => accounts.push(rest),
            "" => {}
            // `os darwin`, or a line Tauminus does not understand.
            _ => return OtherUsers::Unknown,
        }
    }
    let Some(me) = me.filter(|me| !me.is_empty()) else {
        return OtherUsers::Unknown;
    };
    if !nss_read || !nss_local {
        return OtherUsers::Unknown;
    }
    let mut others: Vec<&str> = Vec::new();
    for account in accounts {
        let (uid, name) = account.split_once(' ').unwrap_or((account, ""));
        // Every account that can log in counts, below `UID_MIN` too: a person's
        // account may have any UID. UID 0 is the administrator the question
        // already names. A UID that does not parse is counted.
        if name.is_empty() || uid.parse::<u64>() == Ok(0) {
            continue;
        }
        others.push(name);
    }
    // Another person may share this login from the same address, so the
    // address names no session. Only the terminal this probe ran on does,
    // and it leaves out at most that one session.
    let mut own_sessions = 0;
    let mut own_tty = own_tty.filter(|tty| !tty.is_empty());
    for session in sessions {
        let mut fields = session.split_whitespace();
        let Some(user) = fields.next() else {
            continue;
        };
        if user != me {
            others.push(user);
        } else if own_tty.is_some() && fields.next() == own_tty {
            own_tty = None;
        } else {
            own_sessions += 1;
        }
    }
    others.retain(|name| *name != me);
    others.sort_unstable();
    others.dedup();
    let names = others
        .iter()
        .filter(|name| is_shown_user(name))
        .take(MAX_LISTED_USERS)
        .map(|name| (*name).to_owned())
        .collect();
    OtherUsers::Known {
        count: others.len(),
        names,
        sessions: own_sessions,
    }
}

#[cfg(test)]
mod tests;
