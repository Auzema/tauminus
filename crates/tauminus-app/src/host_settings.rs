// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Settings stored on the host (spec 22.2): the default runtime belongs to
//! the host itself, so every device that connects to it reads the same
//! value, and it changes only while the host is connected.
//!
//! The values live in `~/.config/tauminus/host-settings.json` on the saved
//! host, written whole through a temporary file and a rename. Every command
//! runs over a connection that is already open ([`ExecRequest::live_only`]):
//! nothing logs in to a host for a setting, and a host that is not connected
//! refuses the change with [`HostSettingsError::Offline`] before anything is
//! stored anywhere.
//!
//! The device's [`SettingsBook`] keeps a copy of the host's values in the
//! host's scope, so new sessions and an offline Settings dialog still use
//! the last value read. A change reaches the host first and the copy only
//! after the host saved it; [`HostSettings::refresh`] replaces the copy with
//! what the host holds now, which is how a second device sees an edit.
//!
//! A host's value that is removed stays in the file as `null`, so every
//! device tells a deliberate removal from a setting the host has never
//! held. A device that still has its own value from before settings moved
//! to the host (an override in its book) and finds the setting absent from
//! the host's file moves that value to the host on its first read, rather
//! than dropping it; a `null` clears the device's copy instead.
//!
//! Ids this build does not know stay in the file as read, so an older device
//! never erases a value that a newer one saved. Every write is a
//! compare-and-set: the read reports the file's checksum, and the host
//! replaces the file only while it still has that checksum. A file another
//! device changed in between is read again and the change made on what it
//! holds now, so neither a value nor a removal written meanwhile is lost.
//!
//! The compare and the rename happen under one lock on the host, so no other
//! writer commits between them. It is a kernel advisory lock (`flock(2)`) on
//! `.host-settings.flock`, held by the writing shell's open descriptor, so
//! the system releases it when that shell ends, however it ends: there is no
//! stale lock to recover, and nothing a waiter does can take a live writer's
//! lock. `flock(1)` takes it where the host has it (Linux), else `perl`
//! (macOS, which has no `flock(1)`, and nearly every Linux); a host with
//! neither refuses the write rather than write unlocked. A writer that
//! cannot take the lock within [`LOCK_WAIT`] gives up without writing, and
//! the change is read and made again like a moved file.
//!
//! The settings path must hold a regular file or nothing. A folder, a
//! symbolic link or any other kind of file there is refused by the read and
//! by the write, before staging and again under the lock before the rename:
//! a rename onto a folder would put the new file inside it and look like a
//! successful save.
//!
//! Complexity: one exec per read, two per change (read, then write), each
//! bounded by [`TIMEOUT`] and [`MAX_FILE`] bytes; a change retried because
//! the file moved under it takes at most [`ATTEMPTS`] of those pairs.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value as Json};
use tauminus_domain::settings::{Kind, STORED_ON_HOST, Scope, Value, ValueSource, stored_on_host};
use tauminus_domain::{HostId, HostRef};
use thiserror::Error;

use crate::ports::{ExecError, ExecRequest, HostExec};
use crate::settings::{SettingsBook, SettingsBookError, check_value};

/// Largest host file read or written, in bytes.
pub const MAX_FILE: usize = 64 * 1024;
/// How long one read or write on the host may take.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// The version this build writes, and the newest it reads.
const VERSION: u64 = 1;
/// How many times a change reads and writes the file when another device
/// keeps changing it in between.
pub const ATTEMPTS: usize = 3;
/// The checksum line that stands for a host with no file yet.
const NO_FILE: &str = "none";
/// The exit code of [`WRITE`] when the file no longer has the checksum read.
const MOVED: i32 = 75;
/// The exit code of [`WRITE`] when another writer held the lock throughout
/// [`LOCK_WAIT`].
const BUSY: i32 = 76;
/// The exit code of [`WRITE`] when the host cannot lock the file: it has
/// neither `flock` nor `perl`, or locking failed. Nothing is written.
const NO_LOCK: i32 = 77;
/// The exit code of [`READ`] and [`WRITE`] when something other than a
/// regular file is at the settings path: a folder, a symbolic link (to a
/// folder or to anything else), a device or a pipe. A rename onto a folder
/// would move the new file inside it and report success; nothing is read or
/// written instead.
const NOT_FILE: i32 = 78;
/// What [`NOT_FILE`] tells the user.
const NOT_FILE_TEXT: &str =
    "~/.config/tauminus/host-settings.json on the host is not a regular file; move it away";
/// How long [`WRITE`] waits for the lock, in tries a second apart; well
/// within [`TIMEOUT`]. A writer holds it for a few milliseconds.
pub const LOCK_WAIT: Duration = Duration::from_secs(5);

/// Prints the file's checksum on a line of its own, then the file; or only
/// [`NO_FILE`] when the host has none yet. Exits [`NOT_FILE`] when the path
/// holds something other than a regular file.
pub(crate) const READ: &str = concat!(
    r#"f="$HOME/.config/tauminus/host-settings.json"; "#,
    r#"if [ -L "$f" ] || { [ -e "$f" ] && [ ! -f "$f" ]; }; then exit 78; fi; "#,
    r#"if [ -f "$f" ]; then cksum < "$f" && cat -- "$f"; else echo none; fi"#,
);
/// Replaces the file with standard input, through a temporary file in the
/// same folder, so a reader never sees half of it, and only while the file
/// still has the checksum given as `$1` ([`NO_FILE`] for none): otherwise it
/// exits [`MOVED`] and changes nothing.
///
/// The checksum is compared and the file renamed while the shell holds an
/// exclusive `flock(2)` lock on `.host-settings.flock` through descriptor 9.
/// `flock -n 9`, or `perl` locking the same inherited descriptor, takes it
/// and exits; the lock stays with the shell's descriptor until the shell
/// ends, when the kernel drops it. A busy lock is tried again each second;
/// after [`LOCK_WAIT`] the shell exits [`BUSY`]. Without either tool, or
/// when locking fails, it exits [`NO_LOCK`]. Neither writes anything.
///
/// Something other than a regular file at the settings path exits
/// [`NOT_FILE`]: checked before anything is staged, and again under the
/// lock right before the rename, since `mv` onto a folder would move the
/// new file inside it and succeed.
pub(crate) const WRITE: &str = concat!(
    r#"umask 077; d="$HOME/.config/tauminus"; f="$d/host-settings.json"; "#,
    r#"mkdir -p -- "$d" || exit 1; "#,
    // Opened before anything is staged: a shell such as dash exits at once
    // when the redirection of `exec` fails, before any cleanup could run.
    r#"exec 9>>"$d/.host-settings.flock" || exit 77; "#,
    r#"if [ -L "$f" ] || { [ -e "$f" ] && [ ! -f "$f" ]; }; then exit 78; fi; "#,
    r#"t="$d/.host-settings.json.$$"; "#,
    r#"cat > "$t" || { rm -f -- "$t"; exit 1; }; "#,
    r#"if command -v flock >/dev/null 2>&1; then k=flock; "#,
    r#"elif command -v perl >/dev/null 2>&1; then k=perl; "#,
    r#"else rm -f -- "$t"; exit 77; fi; "#,
    r#"n=0; "#,
    r#"while :; do "#,
    r#"if [ "$k" = flock ]; then flock -n 9; "#,
    r#"else perl -MFcntl=:flock -e 'open(my $h, ">>&=", 9) or exit 2; flock($h, LOCK_EX | LOCK_NB) or exit 1'; fi; "#,
    r#"r=$?; if [ "$r" -eq 0 ]; then break; fi; "#,
    r#"if [ "$r" -ne 1 ]; then rm -f -- "$t"; exit 77; fi; "#,
    r#"n=$((n + 1)); if [ "$n" -ge 5 ]; then rm -f -- "$t"; exit 76; fi; "#,
    r#"sleep 1; "#,
    r#"done; "#,
    r#"if [ -L "$f" ] || { [ -e "$f" ] && [ ! -f "$f" ]; }; then rm -f -- "$t"; exit 78; fi; "#,
    r#"if [ -f "$f" ]; then c=$(cksum < "$f") || { rm -f -- "$t"; exit 1; }; else c=none; fi; "#,
    r#"if [ "$c" != "$1" ]; then rm -f -- "$t"; exit 75; fi; "#,
    r#"if mv -f -- "$t" "$f"; then exit 0; fi; "#,
    r#"rm -f -- "$t"; exit 1"#,
);

#[derive(Debug, Error)]
pub enum HostSettingsError {
    #[error("{0} is not stored on the host")]
    NotStoredOnHost(String),
    /// No connection to the host is open. Nothing was stored.
    #[error("the host is not connected. Connect to it to change a setting stored on the host")]
    Offline,
    #[error("the host's settings could not be read: {0}")]
    Unreadable(String),
    #[error("the host's settings could not be saved: {0}")]
    Unwritable(String),
    #[error(transparent)]
    Book(#[from] SettingsBookError),
}

/// Reads and changes the settings stored on saved hosts.
pub struct HostSettings {
    exec: Arc<dyn HostExec>,
}

impl std::fmt::Debug for HostSettings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSettings").finish_non_exhaustive()
    }
}

impl HostSettings {
    #[must_use]
    pub fn new(exec: Arc<dyn HostExec>) -> Self {
        Self { exec }
    }

    /// Replaces `book`'s copy of the values stored on `host` with what the
    /// host holds now. A setting the host has never held, absent from its
    /// file, takes the device's own value when the book has one: that value
    /// was set before settings moved to the host, and is written to the host
    /// now instead of being lost. A `null` is a removal and clears the copy.
    /// A value the host holds that does not fit its setting leaves the copy
    /// as it is.
    ///
    /// # Errors
    /// [`HostSettingsError::Offline`] when the host is not connected, and
    /// the book is left as it was; the other variants when the host could
    /// not be read or the book could not save the copy.
    pub async fn refresh(
        &self,
        book: &SettingsBook,
        host: &HostId,
    ) -> Result<(), HostSettingsError> {
        let (_, file) = self.read(host).await?;
        let mut unmoved = Vec::new();
        for id in STORED_ON_HOST {
            if let Some(value) = apply(book, host, id, file.get(*id)).await? {
                unmoved.push((*id, value));
            }
        }
        if unmoved.is_empty() {
            return Ok(());
        }
        // The device's value moves only while the host still holds none, in
        // the file the write replaces: a value or a removal another device
        // stored since the first read wins, and the book takes it instead.
        let mut held = Vec::new();
        self.change(host, |file| {
            held.clear();
            let mut moved = false;
            for (id, value) in &unmoved {
                match file.get(*id) {
                    None => {
                        file.insert((*id).to_owned(), encode(value));
                        moved = true;
                    }
                    Some(json) => held.push((*id, json.clone())),
                }
            }
            moved
        })
        .await?;
        for (id, json) in held {
            apply(book, host, id, Some(&json)).await?;
        }
        Ok(())
    }

    /// Sets `id` on `host` to `value`, or removes the host's value when it is
    /// `None` so the host inherits the App value again. The host saves it
    /// first; `book` changes only after that.
    ///
    /// # Errors
    /// [`HostSettingsError::NotStoredOnHost`] for another setting,
    /// [`HostSettingsError::Book`] for a value that does not fit,
    /// [`HostSettingsError::Offline`] when the host is not connected; in
    /// each case nothing is stored. The other variants when the host could
    /// not be read or saved.
    pub async fn write(
        &self,
        book: &SettingsBook,
        host: &HostId,
        id: &str,
        value: Option<Value>,
    ) -> Result<(), HostSettingsError> {
        if !stored_on_host(id) {
            return Err(HostSettingsError::NotStoredOnHost(id.to_owned()));
        }
        if let Some(value) = &value {
            let def = book
                .registry()
                .get(id)
                .ok_or_else(|| HostSettingsError::NotStoredOnHost(id.to_owned()))?;
            check_value(def, value).map_err(SettingsBookError::from)?;
        }
        self.change(host, |file| {
            // A removal stays as null, so other devices clear their copy.
            let json = value.as_ref().map_or(Json::Null, encode);
            file.insert(id.to_owned(), json);
            true
        })
        .await?;
        match value {
            Some(value) => book.write(&Scope::Host(host.clone()), id, value).await?,
            None => book.clear_override(host, id).await?,
        }
        Ok(())
    }

    /// Removes the host's values of every setting of `group` stored on the
    /// host, as a group reset in the host's scope does. A group with none
    /// asks nothing of the host.
    ///
    /// # Errors
    /// As [`write`](Self::write).
    pub async fn reset_group(
        &self,
        book: &SettingsBook,
        host: &HostId,
        group: &str,
    ) -> Result<(), HostSettingsError> {
        let ids: Vec<&str> = STORED_ON_HOST
            .iter()
            .copied()
            .filter(|id| {
                book.registry()
                    .get(id)
                    .is_some_and(|def| def.group == group)
            })
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        self.change(host, |file| {
            for id in &ids {
                file.insert((*id).to_owned(), Json::Null);
            }
            true
        })
        .await?;
        for id in ids {
            book.clear_override(host, id).await?;
        }
        Ok(())
    }

    /// The file's checksum as the host reports it, and the host's settings
    /// object, empty when the host has no file yet.
    async fn read(&self, host: &HostId) -> Result<(String, Map<String, Json>), HostSettingsError> {
        let output = self
            .run(host, READ, &[], None)
            .await
            .map_err(|error| failed(&error, HostSettingsError::Unreadable))?;
        if output.code == Some(NOT_FILE) {
            return Err(HostSettingsError::Unreadable(NOT_FILE_TEXT.to_owned()));
        }
        if output.code != Some(0) || output.truncated || output.stopped_at_cap {
            return Err(HostSettingsError::Unreadable(if output.code == Some(0) {
                format!("the file is larger than {} KiB", MAX_FILE / 1024)
            } else {
                "the host could not read the file".to_owned()
            }));
        }
        let unreadable =
            || HostSettingsError::Unreadable("the host's answer is not valid".to_owned());
        let at = output
            .stdout
            .iter()
            .position(|b| *b == b'\n')
            .ok_or_else(unreadable)?;
        let (sum, text) = output.stdout.split_at(at);
        let sum = std::str::from_utf8(sum).map_err(|_| unreadable())?.trim();
        if sum.is_empty() {
            return Err(unreadable());
        }
        let text = &text[1..];
        if sum == NO_FILE && !text.is_empty() {
            return Err(unreadable());
        }
        Ok((sum.to_owned(), parse(text)?))
    }

    /// Reads the host's file, changes it with `edit`, and writes it back
    /// while the host still holds the file read. `edit` returns whether it
    /// changed anything; a file it leaves alone is not written. A file that
    /// changed in between is read again and edited again, up to
    /// [`ATTEMPTS`] times.
    async fn change(
        &self,
        host: &HostId,
        mut edit: impl FnMut(&mut Map<String, Json>) -> bool,
    ) -> Result<(), HostSettingsError> {
        for _ in 0..ATTEMPTS {
            let (sum, mut file) = self.read(host).await?;
            if !edit(&mut file) {
                return Ok(());
            }
            let mut doc = Map::new();
            doc.insert("version".to_owned(), Json::from(VERSION));
            doc.insert("settings".to_owned(), Json::Object(file));
            let bytes = serde_json::to_vec_pretty(&Json::Object(doc))
                .map_err(|error| HostSettingsError::Unwritable(error.to_string()))?;
            if bytes.len() > MAX_FILE {
                return Err(HostSettingsError::Unwritable(format!(
                    "the file would be larger than {} KiB",
                    MAX_FILE / 1024
                )));
            }
            let output = self
                .run(host, WRITE, &[sum], Some(bytes))
                .await
                .map_err(|error| failed(&error, HostSettingsError::Unwritable))?;
            match output.code {
                Some(0) => return Ok(()),
                // Changed since the read, or never free: read it again.
                Some(MOVED | BUSY) => {}
                Some(NOT_FILE) => {
                    return Err(HostSettingsError::Unwritable(NOT_FILE_TEXT.to_owned()));
                }
                // Never written unlocked.
                Some(NO_LOCK) => {
                    return Err(HostSettingsError::Unwritable(
                        "the host could not lock the file: it needs flock or perl".to_owned(),
                    ));
                }
                _ => {
                    return Err(HostSettingsError::Unwritable(
                        "the host could not replace the file".to_owned(),
                    ));
                }
            }
        }
        Err(HostSettingsError::Unwritable(
            "another device kept changing the file".to_owned(),
        ))
    }

    async fn run(
        &self,
        host: &HostId,
        script: &str,
        operands: &[String],
        stdin: Option<Vec<u8>>,
    ) -> Result<crate::ports::ExecOutput, ExecError> {
        let mut argv = vec!["sh".into(), "-c".into(), script.into(), "sh".into()];
        argv.extend_from_slice(operands);
        // The checksum line comes before the file.
        let mut request = ExecRequest::new(argv)
            .limited(MAX_FILE + 64, TIMEOUT)
            .with_stderr(1024);
        if let Some(stdin) = stdin {
            request = request.with_stdin(stdin);
            request.atomic_stdin = true;
        }
        // A setting never logs in to a host: not connected is a refusal.
        request.live_only = true;
        self.exec.run(&HostRef::Saved(host.clone()), request).await
    }
}

/// Brings `book`'s copy of `id` in line with what the host holds for it,
/// `json`, or `None` when the host has never held it. Returns the device's
/// own value to move to the host in that last case, when the book has one.
async fn apply(
    book: &SettingsBook,
    host: &HostId,
    id: &str,
    json: Option<&Json>,
) -> Result<Option<Value>, HostSettingsError> {
    let (current, source) = book.get(id, Some(host)).map_err(SettingsBookError::from)?;
    match json {
        // Never held by the host: the device's own value moves there.
        None if source == ValueSource::Host => return Ok(Some(current)),
        // A removal clears the device's copy.
        Some(Json::Null) if source == ValueSource::Host => book.clear_override(host, id).await?,
        None | Some(Json::Null) => {}
        Some(json) => match decode(book, id, json) {
            Some(value) if source != ValueSource::Host || current != value => {
                book.write(&Scope::Host(host.clone()), id, value).await?;
            }
            _ => {}
        },
    }
    Ok(None)
}

/// An exec error as the caller's kind: a host with no open connection is
/// [`HostSettingsError::Offline`], whatever the step.
fn failed(error: &ExecError, kind: fn(String) -> HostSettingsError) -> HostSettingsError {
    match error {
        ExecError::Unreachable(_) if !error.is_busy() => HostSettingsError::Offline,
        other => kind(other.to_string()),
    }
}

/// The `settings` object of the file's text. Empty text is an empty object.
fn parse(text: &[u8]) -> Result<Map<String, Json>, HostSettingsError> {
    if text.iter().all(u8::is_ascii_whitespace) {
        return Ok(Map::new());
    }
    let unreadable = || HostSettingsError::Unreadable("the file is not valid".to_owned());
    let Json::Object(mut doc) = serde_json::from_slice(text).map_err(|_| unreadable())? else {
        return Err(unreadable());
    };
    match doc.get("version") {
        None => {}
        Some(version) if version.as_u64().is_some_and(|v| v <= VERSION) => {}
        Some(_) => {
            return Err(HostSettingsError::Unreadable(
                "the file was written by a newer version of Tauminus".to_owned(),
            ));
        }
    }
    match doc.remove("settings") {
        None => Ok(Map::new()),
        Some(Json::Object(settings)) => Ok(settings),
        Some(_) => Err(unreadable()),
    }
}

fn encode(value: &Value) -> Json {
    match value {
        Value::Bool(b) => Json::Bool(*b),
        Value::Int(i) => Json::from(*i),
        Value::Text(t) | Value::Opaque(t) => Json::String(t.clone()),
    }
}

/// `json` as a value of `id`, or `None` when it does not fit the setting.
fn decode(book: &SettingsBook, id: &str, json: &Json) -> Option<Value> {
    let def = book.registry().get(id)?;
    let value = match (&def.kind, json) {
        (Kind::Bool, Json::Bool(b)) => Value::Bool(*b),
        (Kind::Int { .. }, Json::Number(n)) => Value::Int(n.as_i64()?),
        (Kind::Choice(_) | Kind::Text { .. }, Json::String(t)) => Value::Text(t.clone()),
        _ => return None,
    };
    check_value(def, &value).ok().map(|()| value)
}

#[cfg(test)]
mod tests;
