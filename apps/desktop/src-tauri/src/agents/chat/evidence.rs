// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read Claude Code's per-process registration and its saved project conversation.
use super::Prepared;

#[cfg(target_os = "linux")]
pub(super) use linux::{Baseline, Config};

#[cfg(not(target_os = "linux"))]
pub(super) fn conversation(
    _: u32,
    _: &Prepared,
    _: &super::RawProof,
    _: &[tauminus_app::SubmittedPrompt],
) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
pub(super) fn conversation(
    pid: u32,
    context: &Prepared,
    proof: &super::RawProof,
    prompt: &[tauminus_app::SubmittedPrompt],
) -> Option<String> {
    linux::conversation(pid, context, proof, prompt)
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

    use sha2::{Digest, Sha256};
    const LIMIT: u64 = 16 * 1024 * 1024;

    pub(in super::super) struct Baseline {
        path: PathBuf,
        prefix: Option<(File, u64, [u8; 32])>,
    }

    fn prefix_digest(file: &File, len: u64) -> Option<[u8; 32]> {
        let mut reader = file.take(len);
        let mut digest = Sha256::new();
        let mut buf = [0; 8192];
        while reader.limit() > 0 {
            let n = reader.read(&mut buf).ok()?;
            if n == 0 {
                return None;
            }
            digest.update(&buf[..n]);
        }
        Some(digest.finalize().into())
    }

    impl Baseline {
        pub(in super::super) fn capture(context: &Prepared, id: &str) -> Option<Self> {
            let key = project_key(&context.folder)?;
            let path = context
                .config
                .as_ref()?
                .path
                .join("projects")
                .join(key)
                .join(format!("{id}.jsonl"));
            let prefix = match std::fs::symlink_metadata(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Ok(_) => {
                    let file = open(&path, false)?;
                    let len = file.metadata().ok()?.len();
                    if len > LIMIT {
                        return None;
                    }
                    let digest = prefix_digest(&file, len)?;
                    Some((file, len, digest))
                }
                _ => return None,
            };
            Some(Self { path, prefix })
        }
    }

    fn project_key(cwd: &Path) -> Option<String> {
        let key: String = cwd
            .to_str()?
            .encode_utf16()
            .map(|c| {
                if c <= 127 && (c as u8).is_ascii_alphanumeric() {
                    char::from(c as u8)
                } else {
                    '-'
                }
            })
            .collect();
        (key.len() <= 200).then_some(key)
    }

    fn saved(
        file: &File,
        base: &Baseline,
        receipts: &[super::super::stop::Receipt],
        prompt: &[tauminus_app::SubmittedPrompt],
    ) -> Option<()> {
        use serde_json::Value;
        let size = file.metadata().ok()?.len();
        if size > LIMIT {
            return None;
        }
        if let Some((held, len, expected)) = &base.prefix {
            if !same(held, file) || size <= *len || prefix_digest(file, *len)? != *expected {
                return None;
            }
        }
        if prompt.is_empty() || receipts.len() != prompt.len() {
            return None;
        }
        let mut index = 0;
        let mut unique = std::collections::HashSet::new();
        let mut chain = None;
        let mut done = false;
        let mut total = base.prefix.as_ref().map_or(0, |(_, len, _)| *len);
        let mut reader = BufReader::new(file.take(size - total + 1));
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line).ok()? != 0 {
            total += u64::try_from(line.len()).ok()?;
            if total > size || line.last() != Some(&b'\n') {
                return None;
            }
            let row: Value = serde_json::from_slice(&line).ok()?;
            line.clear();
            let kind = row.get("type")?.as_str()?;
            if !matches!(kind, "user" | "assistant" | "attachment" | "system") {
                continue;
            }
            let role = row["message"]["role"].as_str();
            if kind == "user" {
                if done {
                    index += 1;
                    chain = None;
                    done = false;
                }
                let receipt = receipts.get(index)?;
                if !unique.insert(&receipt.prompt) {
                    return None;
                }
                if chain.is_some()
                    || row["sessionId"] != receipt.conversation
                    || row["cwd"].as_str() != receipt.cwd.to_str()
                    || role != Some("user")
                    || row["promptId"] != receipt.prompt
                {
                    return None;
                }
                let body = row["message"]["content"].as_str()?;
                if !body.chars().next().is_some_and(char::is_alphanumeric)
                    || body.chars().any(char::is_control)
                    || <[u8; 32]>::from(Sha256::digest(body.as_bytes())) != prompt.get(index)?.0
                {
                    return None;
                }
                chain = Some(row["uuid"].as_str()?.to_owned());
                continue;
            }
            let Some(last) = &chain else {
                if kind == "assistant" {
                    return None;
                }
                continue;
            };
            let receipt = receipts.get(index)?;
            if row["parentUuid"] != *last || row["sessionId"] != receipt.conversation {
                if kind == "assistant" {
                    return None;
                }
                continue;
            }
            chain = Some(row["uuid"].as_str()?.to_owned());
            if kind == "assistant" {
                if done
                    || role != Some("assistant")
                    || row["cwd"].as_str() != receipt.cwd.to_str()
                    || row["message"]["stop_reason"] != "end_turn"
                {
                    return None;
                }
                let [block] = row["message"]["content"].as_array()?.as_slice() else {
                    return None;
                };
                if block["type"] != "text"
                    || <[u8; 32]>::from(Sha256::digest(block["text"].as_str()?.as_bytes()))
                        != receipt.assistant
                {
                    return None;
                }
                done = true;
            }
        }
        (done && index + 1 == prompt.len() && total == size).then_some(())
    }

    pub(super) fn conversation(
        pid: u32,
        context: &Prepared,
        proof: &super::super::RawProof,
        prompt: &[tauminus_app::SubmittedPrompt],
    ) -> Option<String> {
        let (stop, baseline) = proof.claude.as_ref()?;
        let receipts = stop.receipts();
        let receipt = receipts.last()?;
        if receipts.iter().any(|r| {
            r.conversation != receipt.conversation
                || r.cwd != context.folder
                || r.transcript != baseline.path
        }) {
            return None;
        }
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
        if !receipts.iter().all(|r| {
            r.ancestors
                .iter()
                .any(|(owner, born)| *owner == pid && born == ticks)
        }) {
            return None;
        }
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
        if id != receipt.conversation {
            return None;
        }
        let key = project_key(&record.cwd)?;
        let projects = relative(config, "projects", true)?;
        let project = relative(&projects, &key, true)?;
        let filename = format!("{id}.jsonl");
        let transcript = relative(&project, &filename, false)?;
        saved(&transcript, baseline, &receipts, prompt)?;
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
