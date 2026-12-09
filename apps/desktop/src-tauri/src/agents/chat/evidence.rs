// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read Claude Code's per-process registration and its saved project conversation.
use super::Prepared;

/// A persisted per-PID registration may still refer to an earlier branch. Only
/// the native fixture presently supplies an independent live conversation ID.
pub(super) fn can_confirm_active() -> bool {
    #[cfg(all(test, target_os = "linux"))]
    {
        matches!(
            std::env::var("TAUMINUS_CHAT_SENTINEL_CHILD").as_deref(),
            Ok("new" | "resume")
        )
    }
    #[cfg(not(all(test, target_os = "linux")))]
    {
        false
    }
}

pub(super) const UNCONFIRMED: &str = "This Claude Code version cannot confirm the active conversation and its saved history. You can continue in the raw CLI.";

#[cfg(target_os = "linux")]
pub(super) use linux::Config;

#[cfg(not(target_os = "linux"))]
pub(super) fn conversation(_: u32, _: &Prepared) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
pub(super) fn conversation(pid: u32, context: &Prepared) -> Option<String> {
    if !can_confirm_active() {
        return None;
    }
    let registered = linux::conversation(pid, context)?;
    #[cfg(test)]
    {
        use std::io::Read as _;
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
        let mut live = String::new();
        let source = std::fs::File::options()
            .read(true)
            .custom_flags(nix::libc::O_NONBLOCK)
            .open(format!("/proc/{pid}/fd/194"))
            .ok()?;
        let target = source.metadata().ok()?;
        let fixture = std::fs::metadata(context.folder.join("fixture-active")).ok()?;
        if !target.is_file() || (target.dev(), target.ino()) != (fixture.dev(), fixture.ino()) {
            return None;
        }
        source.take(37).read_to_string(&mut live).ok()?;
        (registered == live).then_some(registered)
    }
    #[cfg(not(test))]
    {
        let _ = registered;
        None
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::Prepared;
    use serde::Deserialize;
    use std::fs::File;
    use std::io::{BufRead as _, BufReader, Read as _};
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::path::{Component, Path, PathBuf};
    use std::sync::OnceLock;

    pub(in super::super) struct Config {
        path: PathBuf,
        root: OnceLock<File>,
    }

    fn open(path: &Path, directory: bool) -> Option<File> {
        let flags = nix::libc::O_NOFOLLOW
            | nix::libc::O_NONBLOCK
            | if directory { nix::libc::O_DIRECTORY } else { 0 };
        let file = File::options()
            .read(true)
            .custom_flags(flags)
            .open(path)
            .ok()?;
        (directory || file.metadata().ok()?.is_file()).then_some(file)
    }

    fn relative(parent: &File, name: impl AsRef<Path>, directory: bool) -> Option<File> {
        let parent = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
        open(&parent.join(name), directory)
    }

    fn directory(path: &Path) -> Option<File> {
        if !path.is_absolute() {
            return None;
        }
        let mut dir = File::open("/").ok()?;
        for part in path.components() {
            match part {
                Component::RootDir => (),
                Component::Normal(name) => dir = relative(&dir, name, true)?,
                _ => return None,
            }
        }
        Some(dir)
    }

    fn current_directory(path: &Path) -> Option<File> {
        File::options()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NONBLOCK)
            .open(path)
            .ok()
    }

    fn same(a: &File, b: &File) -> bool {
        a.metadata()
            .ok()
            .zip(b.metadata().ok())
            .is_some_and(|(a, b)| (a.dev(), a.ino()) == (b.dev(), b.ino()))
    }

    impl Config {
        pub(in super::super) fn capture(raw: &tauminus_domain::LocalShell) -> Option<Self> {
            let value = |key: &str| {
                raw.env
                    .iter()
                    .rev()
                    .find(|(k, _)| k == key)
                    .map(|(_, v)| std::ffi::OsString::from(v))
                    .or_else(|| std::env::var_os(key))
            };
            if value("CLAUDE_CODE_SKIP_PROMPT_HISTORY")
                .is_some_and(|v| !v.is_empty() && v != "0" && v != "false")
            {
                return None;
            }
            let path = match value("CLAUDE_CONFIG_DIR").filter(|v| !v.is_empty()) {
                Some(path) => PathBuf::from(path),
                None => PathBuf::from(value("HOME")?).join(".claude"),
            };
            if !path.is_absolute() {
                return None;
            }
            let root = OnceLock::new();
            if let Some(dir) = directory(&path) {
                let _ = root.set(dir);
            }
            Some(Self { path, root })
        }

        fn current(&self) -> Option<&File> {
            let current = directory(&self.path)?;
            if let Some(pinned) = self.root.get() {
                return same(pinned, &current).then_some(pinned);
            }
            let _ = self.root.set(current);
            let pinned = self.root.get()?;
            same(pinned, &directory(&self.path)?).then_some(pinned)
        }

        pub(in super::super) fn unchanged(&self) -> bool {
            self.root.get().is_none() || self.current().is_some()
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Registration {
        pid: u32,
        proc_start: String,
        cwd: PathBuf,
        kind: String,
        status: String,
        session_id: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Entry {
        #[serde(rename = "type")]
        kind: String,
        session_id: Option<String>,
        cwd: Option<PathBuf>,
        message: Option<Message>,
    }

    #[derive(Deserialize)]
    struct Message {
        role: Option<String>,
        content: Option<serde::de::IgnoredAny>,
    }

    fn saved(file: &File, id: &str, cwd: &Path) -> Option<()> {
        // Bound work while the interactive process is stopped. Unsupported formats and
        // over-budget transcripts leave the same PTY available to the user.
        const LIMIT: u64 = 16 * 1024 * 1024;
        let size = file.metadata().ok()?.len();
        if size == 0 || size > LIMIT {
            return None;
        }
        let mut reader = BufReader::new(file.take(LIMIT + 1));
        let mut line = Vec::new();
        let mut total = 0;
        let mut user = false;
        let mut assistant = false;
        while reader.read_until(b'\n', &mut line).ok()? != 0 {
            total += u64::try_from(line.len()).ok()?;
            if total > size || line.last() != Some(&b'\n') {
                return None;
            }
            let entry: Entry = serde_json::from_slice(&line).ok()?;
            if matches!(entry.kind.as_str(), "user" | "assistant") {
                let msg = entry.message?;
                if entry.session_id.as_deref() != Some(id)
                    || entry.cwd.as_deref() != Some(cwd)
                    || msg.role.as_deref() != Some(&entry.kind)
                    || msg.content.is_none()
                {
                    return None;
                }
                user |= entry.kind == "user";
                assistant |= entry.kind == "assistant";
            }
            line.clear();
        }
        (total == size && user && assistant).then_some(())
    }

    pub(super) fn conversation(pid: u32, context: &Prepared) -> Option<String> {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        if !same(&context.program_file, &File::open(proc.join("exe")).ok()?)
            || !same(
                &context.project_directory,
                &File::open(proc.join("cwd")).ok()?,
            )
            || !same(
                &context.project_directory,
                &current_directory(&context.folder)?,
            )
        {
            return None;
        }
        let stat = std::fs::read_to_string(proc.join("stat")).ok()?;
        // comm is parenthesized and may contain spaces or ')'. Start time is field 22.
        let ticks = stat.rsplit_once(')')?.1.split_ascii_whitespace().nth(19)?;
        let config_dir = context.config.as_ref()?;
        let config = config_dir.current()?;
        let sessions = relative(config, "sessions", true)?;
        let registration = relative(&sessions, format!("{pid}.json"), false)?;
        let mut data = Vec::new();
        (&registration).take(16_385).read_to_end(&mut data).ok()?;
        if data.len() > 16_384 {
            return None;
        }
        let record: Registration = serde_json::from_slice(&data).ok()?;
        let id = record.session_id;
        if record.pid != pid
            || record.proc_start != ticks
            || record.cwd != context.folder
            || record.kind != "interactive"
            || record.status != "idle"
            || !tauminus_agents::launch::is_conversation_uuid(&id)
        {
            return None;
        }
        // The CLI's short project key replaces non-ASCII-alphanumerics with '-'.
        // Hashed long paths and any unrecognized layout fail closed.
        let key: String = record
            .cwd
            .to_str()?
            .encode_utf16()
            .map(|c| {
                if c <= 127 && (c as u8).is_ascii_alphanumeric() {
                    c as u8 as char
                } else {
                    '-'
                }
            })
            .collect();
        if key.len() > 200 {
            return None;
        }
        let projects = relative(config, "projects", true)?;
        let project = relative(&projects, &key, true)?;
        let filename = format!("{id}.jsonl");
        let transcript = relative(&project, &filename, false)?;
        saved(&transcript, &id, &record.cwd)?;
        let fresh = config_dir.current()?;
        let project_now = relative(&relative(fresh, "projects", true)?, key, true)?;
        let registered_now = relative(
            &relative(fresh, "sessions", true)?,
            format!("{pid}.json"),
            false,
        )?;
        if !same(&registration, &registered_now)
            || !same(&transcript, &relative(&project_now, filename, false)?)
            || !same(
                &context.project_directory,
                &current_directory(&context.folder)?,
            )
        {
            return None;
        }
        Some(id)
    }
}
