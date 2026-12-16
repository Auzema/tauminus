// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read Claude Code's per-process registration and its saved project conversation.
use super::Prepared;

#[cfg(target_os = "linux")]
pub(super) use linux::{Baseline, Config, Index};

#[cfg(target_os = "linux")]
pub(super) use linux::{current_history, history, registered_turn};
#[cfg(not(target_os = "linux"))]
pub(super) fn registered_turn(_: u32, _: &Prepared, _: &super::RawProof, _: &str) -> Option<u64> {
    None
}
#[cfg(not(target_os = "linux"))]
pub(super) fn history(
    _: &Prepared,
    _: &str,
    _: &super::delivery::Batch,
    _: Option<&super::delivery::Record>,
) -> Result<super::delivery::History, &'static str> {
    Err("Chat delivery requires Linux.")
}
#[cfg(not(target_os = "linux"))]
pub(super) fn current_history(_: &Prepared, _: &str, history: &super::delivery::History) -> bool {
    let _ = history.parents;
    false
}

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
        #[cfg(test)]
        pub(in super::super) after_scan: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>>,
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
            Some(Self {
                path,
                root,
                #[cfg(test)]
                after_scan: std::sync::Mutex::default(),
            })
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
        let mut digest = Sha256::new();
        hash_bytes(file, len, &mut digest)?;
        Some(digest.finalize().into())
    }

    fn hash_bytes(file: &File, len: u64, digest: &mut Sha256) -> Option<()> {
        let mut reader = file.take(len);
        let mut buf = [0; 8192];
        while reader.limit() > 0 {
            let n = reader.read(&mut buf).ok()?;
            if n == 0 {
                return None;
            }
            digest.update(&buf[..n]);
        }
        Some(())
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
            .map(|unit| match u8::try_from(unit) {
                Ok(byte) if byte.is_ascii_alphanumeric() => char::from(byte),
                _ => '-',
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
        if let Some((held, len, expected)) = &base.prefix
            && (!same(held, file) || size <= *len || prefix_digest(file, *len)? != *expected)
        {
            return None;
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

    struct Transcript {
        projects: File,
        project: File,
        file: File,
    }
    impl Transcript {
        // Only a Claude Code launch captures a configuration directory.
        fn open(config: Option<&Config>, key: &str, name: &str) -> Option<Self> {
            let projects = relative(config?.current()?, "projects", true)?;
            let project = relative(&projects, key, true)?;
            let file = relative(&project, name, false)?;
            Some(Self {
                projects,
                project,
                file,
            })
        }
        fn still_current(&self, config: Option<&Config>, key: &str, name: &str) -> bool {
            Self::open(config, key, name).is_some_and(|now| {
                same(&self.projects, &now.projects)
                    && same(&self.project, &now.project)
                    && same(&self.file, &now.file)
            })
        }
    }

    pub(in super::super) fn current_history(
        context: &Prepared,
        session: &str,
        history: &super::super::delivery::History,
    ) -> bool {
        let Some(key) = project_key(&context.folder) else {
            return false;
        };
        let Some(now) =
            Transcript::open(context.config.as_ref(), &key, &format!("{session}.jsonl"))
        else {
            return false;
        };
        let id = |f: &File| f.metadata().ok().map(|m| [m.dev(), m.ino()]);
        id(&now.projects) == Some(history.parents[0])
            && id(&now.project) == Some(history.parents[1])
            && same(&history.file, &now.file)
            && now.file.metadata().is_ok_and(|m| {
                m.len() == history.checkpoint.size && (m.ctime(), m.ctime_nsec()) == history.stamp
            })
    }

    struct PrefixCheck {
        stamp: (i64, i64),
        size: u64,
        digest: [u8; 32],
        offset: u64,
        hash: Sha256,
    }

    struct SavedNote {
        offset: u64,
        length: u64,
    }

    // SDK note UUIDs use version 8. Keep offsets, never assistant output or note bodies.
    pub(in super::super) struct Index {
        session: String,
        source: Transcript,
        size: u64,
        hash: Sha256,
        fingerprint: (i64, i64),
        observed_size: u64,
        rebuilding: bool,
        prefix: Option<PrefixCheck>,
        scoped: bool,
        invalid: bool,
        notes: std::collections::HashMap<String, SavedNote>,
    }

    const UNKNOWN: &str =
        "The saved conversation could not confirm this note batch. Its notes have been retained.";
    const MAX_ROWS: usize = 65_536;
    // Even a malformed unterminated record must not allocate the entire growing transcript.
    fn next_line(
        reader: &mut impl std::io::BufRead,
        line: &mut Vec<u8>,
    ) -> Result<usize, &'static str> {
        line.clear();
        let len = reader
            .take(LIMIT + 1)
            .read_until(b'\n', line)
            .map_err(|_| UNKNOWN)?;
        if len as u64 > LIMIT {
            return Err(UNKNOWN);
        }
        Ok(len)
    }

    impl Index {
        fn new(
            context: &Prepared,
            session: &str,
            key: &str,
            name: &str,
        ) -> Result<Self, &'static str> {
            Ok(Self {
                session: session.into(),
                source: Transcript::open(context.config.as_ref(), key, name).ok_or(UNKNOWN)?,
                size: 0,
                hash: Sha256::new(),
                fingerprint: (0, 0),
                observed_size: 0,
                rebuilding: true,
                prefix: None,
                scoped: false,
                invalid: false,
                notes: std::collections::HashMap::new(),
            })
        }
        fn extend(
            &mut self,
            context: &Prepared,
            file: &File,
            size: u64,
        ) -> Result<bool, &'static str> {
            use std::io::{Seek as _, SeekFrom};
            let mut file = file;
            file.seek(SeekFrom::Start(self.size)).map_err(|_| UNKNOWN)?;
            let window = size.checked_sub(self.size).ok_or(UNKNOWN)?.min(LIMIT);
            let mut reader = BufReader::new(file.take(window));
            let mut line = Vec::new();
            // Only commit complete rows. A row crossing the window is reread from its
            // beginning next time. Even a corrupt row cannot force a larger read.
            let stop = self.size.saturating_add(LIMIT).min(size);
            while self.size < stop && next_line(&mut reader, &mut line)? != 0 {
                if line.last() != Some(&b'\n') {
                    if line.len() as u64 == LIMIT {
                        return Err(UNKNOWN);
                    }
                    // Re-read this suffix from the previous newline on the next attempt.
                    return Ok(false);
                }
                let row: serde_json::Value = serde_json::from_slice(&line).map_err(|_| UNKNOWN)?;
                self.scoped |= row["sessionId"] == self.session
                    && row["cwd"].as_str() == context.folder.to_str()
                    && matches!(row["type"].as_str(), Some("user" | "assistant"));
                if let Some(id) = row["uuid"].as_str()
                    && id.as_bytes().get(14) == Some(&b'8')
                    && tauminus_agents::launch::is_conversation_uuid(id)
                {
                    if self.notes.len() >= MAX_ROWS || self.notes.contains_key(id) {
                        return Err(UNKNOWN);
                    }
                    self.notes.insert(
                        id.to_owned(),
                        SavedNote {
                            offset: self.size,
                            length: line.len() as u64,
                        },
                    );
                }
                self.hash.update(&line);
                self.size += line.len() as u64;
            }
            Ok(self.size == size && self.scoped)
        }

        fn refresh(
            &mut self,
            context: &Prepared,
            file: &File,
            size: u64,
            stamp: (i64, i64),
            key: &str,
            name: &str,
        ) -> Result<(), &'static str> {
            let verified = (self.size, self.hash.clone(), self.scoped);
            let progress = self.extend(context, file, size);
            #[cfg(test)]
            if let Some(append) = context
                .config
                .as_ref()
                .and_then(|config| config.after_scan.lock().unwrap().take())
            {
                append();
            }
            let end = file.metadata().map_err(|_| {
                self.invalid = true;
                UNKNOWN
            })?;
            if !self
                .source
                .still_current(context.config.as_ref(), key, name)
                || end.len() < size
            {
                self.invalid = true;
                return Err(UNKNOWN);
            }
            if end.len() > size {
                // No decision may use rows from a scan raced by an append. Restore
                // its starting checkpoint and inspect the stable suffix on retry.
                (self.size, self.hash, self.scoped) = verified;
                self.notes.retain(|_, note| note.offset < self.size);
                return Err(UNKNOWN);
            }
            let complete = match progress {
                Ok(complete)
                    if (end.ctime(), end.ctime_nsec()) == stamp
                        && (complete || self.size < size) =>
                {
                    complete
                }
                _ => {
                    self.invalid = true;
                    return Err(UNKNOWN);
                }
            };
            self.observed_size = size;
            self.fingerprint = stamp;
            if !complete {
                return Err(
                    "More saved conversation history remains to be verified. Reopen Send notes to continue.",
                );
            }
            Ok(())
        }

        // An absent SDK row may authorize a retry only against the original prefix.
        // Digest a bounded window per attempt and discard partial work if the file changes.
        fn verify_prefix(
            &mut self,
            file: &File,
            checkpoint: &super::super::delivery::Checkpoint,
            stamp: (i64, i64),
        ) -> Result<(), &'static str> {
            use std::io::{Seek as _, SeekFrom};
            if self.prefix.as_ref().is_none_or(|p| {
                p.stamp != stamp || p.size != checkpoint.size || p.digest != checkpoint.digest
            }) {
                self.prefix = Some(PrefixCheck {
                    stamp,
                    size: checkpoint.size,
                    digest: checkpoint.digest,
                    offset: 0,
                    hash: Sha256::new(),
                });
            }
            let prefix = self.prefix.as_mut().ok_or(UNKNOWN)?;
            let len = (prefix.size - prefix.offset).min(LIMIT);
            let mut file = file;
            file.seek(SeekFrom::Start(prefix.offset))
                .map_err(|_| UNKNOWN)?;
            hash_bytes(file, len, &mut prefix.hash).ok_or(UNKNOWN)?;
            prefix.offset += len;
            if prefix.offset != prefix.size {
                return Err(
                    "More of the previous note delivery remains to be verified. Reopen Send notes to continue.",
                );
            }
            if <[u8; 32]>::from(prefix.hash.clone().finalize()) != prefix.digest {
                return Err(UNKNOWN);
            }
            Ok(())
        }

        fn recorded(
            &self,
            context: &Prepared,
            file: &File,
            batch: &super::super::delivery::Batch,
        ) -> Result<bool, &'static str> {
            use std::os::unix::fs::FileExt as _;
            let Some(note) = self.notes.get(&batch.id) else {
                return Ok(false);
            };
            let mut bytes = vec![0; usize::try_from(note.length).map_err(|_| UNKNOWN)?];
            file.read_exact_at(&mut bytes, note.offset)
                .map_err(|_| UNKNOWN)?;
            let row: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| UNKNOWN)?;
            if row["sessionId"] != self.session
                || row["cwd"].as_str() != context.folder.to_str()
                || row["type"] != "user"
                || row["message"]["role"] != "user"
                || row["uuid"] != batch.id
            {
                return Err(UNKNOWN);
            }
            let body = &row["message"]["content"];
            let text = body
                .as_str()
                .or_else(|| {
                    let [block] = body.as_array()?.as_slice() else {
                        return None;
                    };
                    (block["type"] == "text")
                        .then(|| block["text"].as_str())
                        .flatten()
                })
                .ok_or(UNKNOWN)?;
            if <[u8; 32]>::from(Sha256::digest(text.as_bytes())) != batch.digest {
                return Err(UNKNOWN);
            }
            Ok(true)
        }
    }

    pub(in super::super) fn history(
        context: &Prepared,
        session: &str,
        batch: &super::super::delivery::Batch,
        prior: Option<&super::super::delivery::Record>,
    ) -> Result<super::super::delivery::History, &'static str> {
        use super::super::delivery::{Checkpoint, History};
        let key = project_key(&context.folder).ok_or(UNKNOWN)?;
        let name = format!("{session}.jsonl");
        let source = Transcript::open(context.config.as_ref(), &key, &name).ok_or(UNKNOWN)?;
        let file = &source.file;
        file.try_lock()
            .map_err(|_| "Another note delivery is checking this conversation.")?;
        let meta = file.metadata().map_err(|_| UNKNOWN)?;
        let size = meta.len();
        if size == 0
            || prior.is_some_and(|old| {
                old.checkpoint.dev != meta.dev()
                    || old.checkpoint.ino != meta.ino()
                    || old.checkpoint.size > size
            })
        {
            return Err(UNKNOWN);
        }
        let stamp = (meta.ctime(), meta.ctime_nsec());
        let mut cached = context
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cached.is_none() {
            *cached = Some(Index::new(context, session, &key, &name)?);
        }
        let index = cached.as_mut().ok_or(UNKNOWN)?;
        if index.session != session
            || !index
                .source
                .still_current(context.config.as_ref(), &key, &name)
            || !same(&index.source.file, file)
            || index.observed_size > size
            || index.invalid
            || (size == index.observed_size && stamp != index.fingerprint)
        {
            index.invalid = true;
            return Err(UNKNOWN);
        }
        if index.rebuilding && index.observed_size != 0 && index.observed_size != size {
            // A writer may have edited an already scanned row as well as appending.
            // Restart the partial snapshot on the same pinned transcript.
            index.size = 0;
            index.hash = Sha256::new();
            index.notes.clear();
            index.prefix = None;
            index.scoped = false;
        }
        index.refresh(context, file, size, stamp, &key, &name)?;
        let current = index.recorded(context, file, batch)?;
        let mut previous = false;
        if let Some(old) = prior {
            previous = index.recorded(context, file, &old.batch)?;
            // Absence is authorization to retry. Verify the *actual* prior prefix, even
            // when an in-place edit and an append happen between index reads.
            if !previous || index.rebuilding {
                index.verify_prefix(file, &old.checkpoint, stamp)?;
            }
        }
        let end = file.metadata().map_err(|_| UNKNOWN)?;
        if size != end.len()
            || (end.ctime(), end.ctime_nsec()) != stamp
            || !source.still_current(context.config.as_ref(), &key, &name)
        {
            return Err(UNKNOWN);
        }
        let projects = source.projects.metadata().map_err(|_| UNKNOWN)?;
        let project = source.project.metadata().map_err(|_| UNKNOWN)?;
        let digest = index.hash.clone().finalize().into();
        index.fingerprint = stamp;
        index.rebuilding = false;
        drop(cached);
        Ok(History {
            current,
            previous,
            stamp,
            parents: [
                [projects.dev(), projects.ino()],
                [project.dev(), project.ino()],
            ],
            checkpoint: Checkpoint {
                size,
                dev: meta.dev(),
                ino: meta.ino(),
                digest,
            },
            file: source.file,
        })
    }

    #[cfg(test)]
    #[test]
    fn note_history_reopens_both_parent_directories_before_accepting_its_transcript() {
        for swap_projects in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let config = Config {
                path: tmp.path().into(),
                root: OnceLock::new(),
                after_scan: std::sync::Mutex::default(),
            };
            let projects = tmp.path().join("projects");
            let project = projects.join("project");
            std::fs::create_dir_all(&project).unwrap();
            std::fs::write(project.join("session.jsonl"), b"saved").unwrap();
            let held = Transcript::open(Some(&config), "project", "session.jsonl").unwrap();
            assert!(held.still_current(Some(&config), "project", "session.jsonl"));
            if swap_projects {
                let old = tmp.path().join("old-projects");
                std::fs::rename(&projects, &old).unwrap();
                std::fs::create_dir(&projects).unwrap();
                std::fs::rename(old.join("project"), &project).unwrap();
            } else {
                let old = projects.join("old-project");
                std::fs::rename(&project, &old).unwrap();
                std::fs::create_dir(&project).unwrap();
                std::fs::hard_link(old.join("session.jsonl"), project.join("session.jsonl"))
                    .unwrap();
            }
            assert!(same(
                &held.file,
                &File::open(project.join("session.jsonl")).unwrap()
            ));
            assert!(!held.still_current(Some(&config), "project", "session.jsonl"));
        }
    }

    fn registration(pid: u32, context: &Prepared) -> Option<(Registration, File, String)> {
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
        let config = context.config.as_ref()?.current()?;
        let sessions = relative(config, "sessions", true)?;
        let registration = relative(&sessions, format!("{pid}.json"), false)?;
        let mut data = Vec::new();
        (&registration).take(16_385).read_to_end(&mut data).ok()?;
        if data.len() > 16_384 {
            return None;
        }
        let record: Registration = serde_json::from_slice(&data).ok()?;
        if record.pid != pid
            || record.proc_start != ticks
            || record.cwd != context.folder
            || record.kind != "interactive"
            || !tauminus_agents::launch::is_conversation_uuid(&record.session_id)
        {
            return None;
        }
        Some((record, registration, ticks.to_owned()))
    }

    pub(in super::super) fn registered_turn(
        pid: u32,
        context: &Prepared,
        proof: &super::super::RawProof,
        id: &str,
    ) -> Option<u64> {
        let (record, _, ticks) = registration(pid, context)?;
        // A verified Stop can predate new activity in the same conversation.
        if record.session_id != id || record.status != "idle" {
            return None;
        }
        let transcript = context
            .config
            .as_ref()?
            .path
            .join("projects")
            .join(project_key(&record.cwd)?)
            .join(format!("{id}.jsonl"));
        proof.stop.as_ref()?.raw_turn(&proof.input, |receipt| {
            receipt.conversation == id
                && receipt.cwd == record.cwd
                && receipt.transcript == transcript
                && receipt
                    .ancestors
                    .iter()
                    .any(|(owner, born)| *owner == pid && *born == ticks)
        })
    }

    pub(super) fn conversation(
        pid: u32,
        context: &Prepared,
        proof: &super::super::RawProof,
        prompt: &[tauminus_app::SubmittedPrompt],
    ) -> Option<String> {
        let baseline = proof.baseline.as_ref()?;
        let receipts = proof.stop.as_ref()?.receipts();
        let receipt = receipts.last()?;
        if receipts.iter().any(|r| {
            r.conversation != receipt.conversation
                || r.cwd != context.folder
                || r.transcript != baseline.path
        }) {
            return None;
        }
        let (record, registration, ticks) = registration(pid, context)?;
        if !receipts.iter().all(|r| {
            r.ancestors
                .iter()
                .any(|(owner, born)| *owner == pid && born == &ticks)
        }) {
            return None;
        }
        let id = record.session_id;
        let config_dir = context.config.as_ref()?;
        let config = config_dir.current()?;
        if record.status != "idle" || id != receipt.conversation {
            return None;
        }
        let key = project_key(&record.cwd)?;
        let projects = relative(config, "projects", true)?;
        let project = relative(&projects, &key, true)?;
        let filename = format!("{id}.jsonl");
        let transcript = relative(&project, &filename, false)?;
        saved(&transcript, baseline, &receipts, prompt)?;
        let fresh = config_dir.current()?;
        let project_now = relative(&relative(fresh, "projects", true)?, &key, true)?;
        let registered_now = relative(
            &relative(fresh, "sessions", true)?,
            format!("{pid}.json"),
            false,
        )?;
        if !same(&registration, &registered_now)
            || !same(&transcript, &relative(&project_now, &filename, false)?)
            || !same(
                &context.project_directory,
                &current_directory(&context.folder)?,
            )
        {
            return None;
        }
        // Pin and index the verified transcript while this exact Raw process is
        // suspended. Future note sends scan only the complete rows appended in Chat.
        let mut index = Index::new(context, &id, &key, &filename).ok()?;
        let source = &index.source;
        if !same(&transcript, &source.file)
            || !same(&projects, &source.projects)
            || !same(&project, &source.project)
        {
            return None;
        }
        let meta = transcript.metadata().ok()?;
        let size = meta.len();
        if size > LIMIT {
            return None;
        }
        if !index.extend(context, &transcript, size).ok()? {
            return None;
        }
        index.rebuilding = false;
        index.observed_size = size;
        index.fingerprint = (meta.ctime(), meta.ctime_nsec());
        *context
            .history
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(index);
        Some(id)
    }
}
