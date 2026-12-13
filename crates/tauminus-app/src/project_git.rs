// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Explicit, bounded, read-only Inspector Git metadata. Never connects a host.

use crate::{
    ProjectFiles, ProjectScope,
    ports::{ExecRequest, HostExec},
};
use std::fmt::Write as _;
use std::{collections::BTreeMap, sync::Arc, time::Duration};
use tauminus_domain::{HostPath, OsFamily};
use zeroize::Zeroize;

/// Device-state key includes the exact project/root/host generation so late writes
/// from a former target cannot overwrite another target's expansion state.
#[must_use]
pub fn tree_state_key(project: &str, scope: &ProjectScope, context: &str) -> String {
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(&(
        project,
        format!("{:?}", scope.host),
        scope.root.as_str(),
        context,
    ))
    .unwrap_or_default();
    Sha256::digest(bytes)
        .iter()
        .fold(String::from("inspector.tree."), |mut text, byte| {
            write!(text, "{byte:02x}").expect("formatting a String cannot fail");
            text
        })
}

const TIMEOUT: Duration = Duration::from_secs(15);
const STATUS_LIMIT: usize = 8 * 1024 * 1024;
const DIFF_LIMIT: usize = 2 * 1024 * 1024;

/// Variables inherited from a parent Git operation that can select its checkout or index.
pub const REPOSITORY_SELECTORS: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_GRAFT_FILE",
    "GIT_SHALLOW_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INTERNAL_SUPER_PREFIX",
];

/// Git probes and reviewed setup also ignore inherited config overrides.
pub(crate) fn repository_env() -> impl Iterator<Item = &'static str> {
    REPOSITORY_SELECTORS.iter().copied().chain([
        "GIT_CONFIG*",
        "GIT_CONFIG",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_PARAMETERS",
    ])
}

/// Shared repository-discovery guard; callers choose whether a connection is required.
pub(crate) fn request(
    path: &HostPath,
    args: &[&str],
    cap: usize,
    timeout: Duration,
) -> ExecRequest {
    let null = if path.family() == OsFamily::Windows {
        "NUL"
    } else {
        "/dev/null"
    };
    let mut command = vec![
        "git".into(),
        "-c".into(),
        "core.fsmonitor=false".into(),
        "-c".into(),
        format!("core.hooksPath={null}"),
        "--no-optional-locks".into(),
        "-C".into(),
        path.as_str().into(),
    ];
    command.extend(args.iter().map(|s| (*s).into()));
    let mut request = ExecRequest::new(command).limited(cap, timeout);
    request.env = [("GIT_TERMINAL_PROMPT", "0"), ("GIT_OPTIONAL_LOCKS", "0")]
        .map(|(k, v)| (k.into(), v.into()))
        .into();
    request.env_remove = [
        "GIT_SSH",
        "GIT_SSH_COMMAND",
        "GIT_EXTERNAL_DIFF",
        "GIT_ASKPASS",
        "GIT_EXEC_PATH",
        "GIT_GLOB_PATHSPECS",
        "GIT_NOGLOB_PATHSPECS",
        "GIT_LITERAL_PATHSPECS",
        "GIT_ICASE_PATHSPECS",
    ]
    .into_iter()
    .chain(repository_env())
    .map(str::to_owned)
    .collect();
    request
}

/// A project-relative, exact filename and porcelain status letters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    pub status: String,
}

/// Verified repository status. Missing branch means detached HEAD.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitStatus {
    /// Working files not inspected (nonregular, denied, or beyond the raw byte budget).
    pub skipped: usize,
    pub changes: Vec<Change>,
    pub branch: Option<String>,
}

/// Bounded metadata reader. Errors deliberately omit command output/config values.
pub struct ProjectGit {
    exec: Arc<dyn HostExec>,
    files: Arc<ProjectFiles>,
    /// Longest time working files may be inspected (never more than what is left of `TIMEOUT`).
    working_budget: Duration,
}

impl std::fmt::Debug for ProjectGit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProjectGit").finish_non_exhaustive()
    }
}

impl ProjectGit {
    #[must_use]
    pub fn new(exec: Arc<dyn HostExec>, files: Arc<ProjectFiles>) -> Self {
        Self {
            exec,
            files,
            working_budget: TIMEOUT,
        }
    }

    /// Shortens the working-file inspection deadline (tests inject latency instead of waiting).
    #[must_use]
    pub fn with_working_budget(mut self, budget: Duration) -> Self {
        self.working_budget = budget;
        self
    }

    async fn run(
        &self,
        scope: &ProjectScope,
        args: &[String],
        cap: usize,
        accept_one: bool,
    ) -> Result<Vec<u8>, String> {
        let refs: Vec<_> = args.iter().map(String::as_str).collect();
        let mut req = request(&scope.root, &refs, cap, TIMEOUT);
        req.argv.splice(
            1..1,
            [
                "--no-pager".into(),
                "--no-replace-objects".into(),
                "--literal-pathspecs".into(),
                "--no-lazy-fetch".into(),
            ],
        );
        req.env.extend([
            ("GIT_NO_LAZY_FETCH".into(), "1".into()),
            ("GIT_ALLOW_PROTOCOL".into(), String::new()),
        ]);
        req.live_only = true;
        let out = self.exec.run(&scope.host, req).await.map_err(|_| {
            "Git needs an available connection and a supported Git installation.".to_owned()
        })?;
        if out.truncated {
            return Err("Git output exceeded the Inspector limit.".into());
        }
        if out.code != Some(0) && !(accept_one && out.code == Some(1)) {
            return Err(
                "No Git repository could be verified for this folder. Files are still available."
                    .into(),
            );
        }
        Ok(out.stdout)
    }

    async fn supported(&self, scope: &ProjectScope) -> Result<(), String> {
        let mut req = request(&scope.root, &["--version"], 1024, TIMEOUT);
        req.live_only = true;
        let output = self
            .exec
            .run(&scope.host, req)
            .await
            .map_err(|_| "Git is unavailable on this connection.".to_owned())?;
        let text = std::str::from_utf8(&output.stdout)
            .map_err(|_| "Git version could not be verified.")?;
        let release = text
            .trim()
            .strip_prefix("git version ")
            .ok_or("Git version could not be verified.")?;
        let mut parts = release.split('.');
        let major = parts.next().and_then(|p| p.parse::<u32>().ok());
        let minor = parts.next().and_then(|p| p.parse::<u32>().ok());
        if output.code != Some(0) || output.truncated {
            return Err("Git version could not be verified.".into());
        }
        match (major, minor) {
            (Some(major), Some(minor)) if major > 2 || (major == 2 && minor >= 45) => Ok(()),
            _ => Err(
                "Read-only Git inspection requires Git 2.45 or newer. Files are still available."
                    .into(),
            ),
        }
    }

    /// Status is requested explicitly, never as a side effect of listing Files.
    ///
    /// Git metadata (index, HEAD, untracked, branch) is collected first under `TIMEOUT`.
    /// Working files are then inspected under their own deadline; files left when it
    /// expires are counted in `skipped` and the partial status is still returned.
    pub async fn status(&self, scope: &ProjectScope) -> Result<GitStatus, String> {
        let started = tokio::time::Instant::now();
        let (index, head, format, untracked, branch, file_mode) =
            tokio::time::timeout(TIMEOUT, self.metadata(scope))
                .await
                .map_err(|_| "Git did not finish in time.".to_owned())??;
        let deadline = tokio::time::Instant::now()
            + TIMEOUT
                .saturating_sub(started.elapsed())
                .min(self.working_budget);
        let (mut records, skipped) = self
            .worktree_changes(scope, &index, &head, &format, file_mode, deadline)
            .await?;
        for path in untracked {
            records.entry(path).or_insert(('?', '?'));
        }
        if records.len() > 20_000 {
            return Err("Git has more than 20,000 changes.".into());
        }
        let changes = records
            .into_iter()
            .map(|(path, (x, y))| Change {
                path,
                status: format!("{x}{y}"),
            })
            .collect();
        Ok(GitStatus {
            skipped,
            changes,
            branch,
        })
    }

    async fn file_mode(&self, scope: &ProjectScope) -> Result<bool, String> {
        Ok(if scope.root.family() == OsFamily::Posix {
            let value = self
                .run(
                    scope,
                    &[
                        "config".into(),
                        "--type=bool".into(),
                        "--default=true".into(),
                        "--get".into(),
                        "core.fileMode".into(),
                    ],
                    32,
                    false,
                )
                .await?;
            match value.as_slice() {
                b"true\n" | b"true\r\n" => true,
                b"false\n" | b"false\r\n" => false,
                _ => return Err("Git file mode configuration could not be verified.".into()),
            }
        } else {
            false
        })
    }

    async fn metadata(
        &self,
        scope: &ProjectScope,
    ) -> Result<
        (
            ObjectMap,
            ObjectMap,
            String,
            Vec<String>,
            Option<String>,
            bool,
        ),
        String,
    > {
        self.supported(scope).await?;
        let file_mode = self.file_mode(scope).await?;
        let prefix_owned = self.project_prefix(scope).await?;
        let prefix = prefix_owned.as_str();
        let (index, head) = self.index_head(scope, prefix).await?;
        let format = self
            .run(
                scope,
                &["rev-parse".into(), "--show-object-format".into()],
                32,
                false,
            )
            .await?;
        let format = std::str::from_utf8(&format)
            .map_err(|_| "Unsupported Git object format.")?
            .trim()
            .to_owned();
        if !matches!(format.as_str(), "sha1" | "sha256") {
            return Err("Unsupported Git object format.".into());
        }
        let untracked_bytes = self
            .run(
                scope,
                &[
                    "ls-files".into(),
                    "--full-name".into(),
                    "--others".into(),
                    "--exclude-standard".into(),
                    "-z".into(),
                    "--".into(),
                    ".".into(),
                ],
                STATUS_LIMIT,
                false,
            )
            .await?;
        let mut untracked = Vec::new();
        for raw in untracked_bytes.split(|b| *b == 0).filter(|r| !r.is_empty()) {
            let path = std::str::from_utf8(raw).map_err(|_| "Unsupported Git path encoding.")?;
            if let Some(path) = path.strip_prefix(prefix) {
                if !safe_status_path(path) {
                    return Err("Unsupported Git path.".into());
                }
                untracked.push(path.to_owned());
            }
            if untracked.len() > 20_000 {
                return Err("Git has more than 20,000 changes.".into());
            }
        }
        let branch = self
            .run(
                scope,
                &[
                    "symbolic-ref".into(),
                    "--short".into(),
                    "--quiet".into(),
                    "HEAD".into(),
                ],
                4096,
                true,
            )
            .await?;
        let branch = std::str::from_utf8(&branch)
            .map_err(|_| "Unsupported Git branch encoding.")?
            .trim_end_matches(['\r', '\n']);
        if branch.chars().any(char::is_control) {
            return Err("Invalid Git branch output.".into());
        }
        Ok((
            index,
            head,
            format,
            untracked,
            (!branch.is_empty()).then(|| branch.to_owned()),
            file_mode,
        ))
    }

    async fn project_prefix(&self, scope: &ProjectScope) -> Result<String, String> {
        let prefix_bytes = self
            .run(
                scope,
                &["rev-parse".into(), "--show-prefix".into()],
                4096,
                false,
            )
            .await?;
        let prefix = std::str::from_utf8(&prefix_bytes)
            .map_err(|_| "Unsupported Git path encoding.")?
            .strip_suffix('\n')
            .ok_or("Invalid Git project prefix.")?
            .trim_end_matches('\r');
        if !prefix.is_empty()
            && (!prefix.ends_with('/')
                || prefix.chars().any(char::is_control)
                || prefix.split('/').any(|p| p == ".."))
        {
            return Err("Invalid Git project prefix.".into());
        }
        Ok(prefix.into())
    }

    async fn index_head(
        &self,
        scope: &ProjectScope,
        prefix: &str,
    ) -> Result<(ObjectMap, ObjectMap), String> {
        let index_bytes = self
            .run(
                scope,
                &[
                    "ls-files".into(),
                    "--full-name".into(),
                    "-v".into(),
                    "--stage".into(),
                    "-z".into(),
                    "--".into(),
                    ".".into(),
                ],
                STATUS_LIMIT,
                false,
            )
            .await?;
        let index = parse_objects(&index_bytes, prefix, false)?;
        let head_id = self
            .run(
                scope,
                &[
                    "rev-parse".into(),
                    "--verify".into(),
                    "--quiet".into(),
                    "HEAD".into(),
                ],
                128,
                true,
            )
            .await?;
        let head = if head_id.is_empty() {
            BTreeMap::new()
        } else {
            let bytes = self
                .run(
                    scope,
                    &[
                        "ls-tree".into(),
                        "-r".into(),
                        "--full-name".into(),
                        "-z".into(),
                        "HEAD".into(),
                        "--".into(),
                        ".".into(),
                    ],
                    STATUS_LIMIT,
                    false,
                )
                .await?;
            parse_objects(&bytes, prefix, true)?
        };
        Ok((index, head))
    }

    async fn worktree_changes(
        &self,
        scope: &ProjectScope,
        index: &ObjectMap,
        head: &ObjectMap,
        format: &str,
        file_mode: bool,
        deadline: tokio::time::Instant,
    ) -> Result<(StatusMap, usize), String> {
        let mut records = BTreeMap::<String, (char, char)>::new();
        let mut remaining = STATUS_LIMIT;
        let mut skipped = 0usize;
        let mut expired = tokio::time::Instant::now() >= deadline;
        for (path, entry) in index {
            if entry.conflict != 0 {
                // Unmerged paths are reported from their index stages; the file is never hashed.
                records.insert(path.clone(), conflict_status(entry.conflict));
                continue;
            }
            let staged = match head.get(path) {
                None => 'A',
                Some(old) if old.mode != entry.mode || old.oid != entry.oid => 'M',
                _ => ' ',
            };
            let working =
                if entry.skip || (entry.mode != "100644" && entry.mode != "100755") || expired {
                    skipped += 1;
                    ' '
                } else {
                    match tokio::time::timeout_at(
                        deadline,
                        self.files.live_only().comparison_snapshot(
                            scope,
                            path,
                            remaining.min(DIFF_LIMIT),
                            &mut remaining,
                        ),
                    )
                    .await
                    {
                        Err(_) => {
                            expired = true;
                            skipped += 1;
                            ' '
                        }
                        Ok(Ok((mut bytes, executable))) => {
                            let oid = blob_hash(&bytes, format);
                            bytes.zeroize();
                            if oid != entry.oid
                                || (file_mode
                                    && executable
                                        .is_some_and(|bit| bit != (entry.mode == "100755")))
                            {
                                'M'
                            } else {
                                if file_mode && executable.is_none() {
                                    skipped += 1;
                                }
                                ' '
                            }
                        }
                        Ok(Err(crate::ProjectFilesError::Fs(crate::ports::FsError::NotFound(
                            _,
                        )))) => 'D',
                        Ok(Err(crate::ProjectFilesError::Fs(
                            crate::ports::FsError::Disconnected(_),
                        ))) => {
                            return Err("Git needs an available connection.".into());
                        }
                        Ok(Err(_)) => {
                            skipped += 1;
                            ' '
                        }
                    }
                };
            if staged != ' ' || working != ' ' {
                records.insert(path.clone(), (staged, working));
            }
        }
        for path in head.keys() {
            if !index.contains_key(path) {
                records.insert(path.clone(), ('D', ' '));
            }
        }
        Ok((records, skipped))
    }

    /// A single file's read-only comparison. Both complete snapshots are classified
    /// before a byte leaves the backend; a patch alone can omit a key header.
    pub async fn diff(
        &self,
        scope: &ProjectScope,
        path: &str,
        staged: bool,
    ) -> Result<Vec<u8>, String> {
        let name = path.rsplit('/').next().unwrap_or(path);
        if !relative(path) || tauminus_domain::project_files::is_private_key(name, &[]) {
            return Err("This file cannot be previewed.".into());
        }
        let lexical = tauminus_domain::project_files::resolve_lexical(&scope.root, path)
            .map_err(|_| "Invalid project-relative path.")?;
        if lexical == scope.root {
            return Err("Choose a file.".into());
        }
        tokio::time::timeout(TIMEOUT, async {
            self.supported(scope).await?;
            let pathspec = format!("./{path}");
            let config: Vec<String> = Vec::new();
            let mut args = config.clone();
            args.extend([
                "ls-files".into(),
                "--stage".into(),
                "-z".into(),
                "--".into(),
                pathspec.clone(),
            ]);
            let index = self.run(scope, &args, 16 * 1024, false).await?;
            let index_object = object_id(&index, false, path)?;
            let index_mode = index_object.map(|(_, mode)| mode);
            let index_oid = index_object.map(|(oid, _)| oid);
            let (old, new, old_mode, new_mode) = if staged {
                let head = self
                    .run(
                        scope,
                        &[
                            "rev-parse".into(),
                            "--verify".into(),
                            "--quiet".into(),
                            "HEAD".into(),
                        ],
                        128,
                        true,
                    )
                    .await?;
                let (old, old_mode) = if head.is_empty() {
                    (Vec::new(), None)
                } else {
                    let mut args = config;
                    args.extend([
                        "ls-tree".into(),
                        "-z".into(),
                        "HEAD".into(),
                        "--".into(),
                        pathspec,
                    ]);
                    let tree = self.run(scope, &args, 16 * 1024, false).await?;
                    let object = object_id(&tree, true, path)?;
                    (
                        self.blob(scope, object.map(|(oid, _)| oid)).await?,
                        object.map(|(_, mode)| mode.to_owned()),
                    )
                };
                (
                    old,
                    self.blob(scope, index_oid).await?,
                    old_mode,
                    index_mode.map(str::to_owned),
                )
            } else {
                let old = self.blob(scope, index_oid).await?;
                let file_mode = self.file_mode(scope).await?;
                let mut budget = DIFF_LIMIT;
                let (new, executable) = match self
                    .files
                    .live_only()
                    .comparison_snapshot(scope, path, DIFF_LIMIT, &mut budget)
                    .await
                {
                    Ok(snapshot) => snapshot,
                    Err(crate::ProjectFilesError::Fs(crate::ports::FsError::NotFound(_))) => {
                        (Vec::new(), None)
                    }
                    _ => return Err("This file cannot be previewed as text.".into()),
                };
                let new_mode = if file_mode {
                    executable.map(|bit| if bit { "100755" } else { "100644" }.to_owned())
                } else {
                    None
                };
                (old, new, index_mode.map(str::to_owned), new_mode)
            };
            text_diff(name, &old, &new, old_mode.as_deref(), new_mode.as_deref())
        })
        .await
        .map_err(|_| "Git did not finish in time.".to_owned())?
    }

    async fn blob(&self, scope: &ProjectScope, oid: Option<&str>) -> Result<Vec<u8>, String> {
        match oid {
            None => Ok(Vec::new()),
            Some(oid) => {
                self.run(
                    scope,
                    &["cat-file".into(), "blob".into(), oid.into()],
                    DIFF_LIMIT,
                    false,
                )
                .await
            }
        }
    }
}

type ObjectMap = BTreeMap<String, ObjectEntry>;
type StatusMap = BTreeMap<String, (char, char)>;
#[derive(PartialEq, Eq)]
struct ObjectEntry {
    mode: String,
    oid: String,
    skip: bool,
    /// Bit 0, 1, 2 set when index stage 1 (base), 2 (ours), 3 (theirs) exists; 0 when merged.
    conflict: u8,
}
/// Porcelain-style unmerged codes by which stages exist.
fn conflict_status(stages: u8) -> (char, char) {
    match stages {
        0b001 => ('D', 'D'),
        0b010 => ('A', 'U'),
        0b100 => ('U', 'A'),
        0b101 => ('D', 'U'),
        0b011 => ('U', 'D'),
        0b110 => ('A', 'A'),
        _ => ('U', 'U'),
    }
}
fn safe_status_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('/') && !path.split('/').any(|p| p == "..")
}
fn parse_objects(
    bytes: &[u8],
    prefix: &str,
    tree: bool,
) -> Result<BTreeMap<String, ObjectEntry>, String> {
    let mut entries = BTreeMap::new();
    for raw in bytes.split(|b| *b == 0).filter(|r| !r.is_empty()) {
        let tab = raw
            .iter()
            .position(|b| *b == b'\t')
            .ok_or("Invalid Git object metadata.")?;
        let metadata = std::str::from_utf8(&raw[..tab])
            .map_err(|_| "Invalid Git object metadata.")?
            .split(' ')
            .collect::<Vec<_>>();
        let tagged = !tree && metadata.first().is_some_and(|tag| tag.len() == 1);
        let shift = usize::from(tagged);
        let mode = metadata.get(shift).ok_or("Invalid Git object metadata.")?;
        let oid = metadata
            .get(if tree { 2 } else { 1 + shift })
            .ok_or("Invalid Git object metadata.")?;
        let stage = if tree {
            0
        } else {
            match metadata.get(2 + shift) {
                Some(&"0") => 0,
                Some(&"1") => 1,
                Some(&"2") => 2,
                Some(&"3") => 3,
                _ => return Err("Invalid Git index metadata.".into()),
            }
        };
        if ![40, 64].contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("Invalid Git object metadata.".into());
        }
        let raw_path =
            std::str::from_utf8(&raw[tab + 1..]).map_err(|_| "Unsupported Git path encoding.")?;
        if let Some(path) = raw_path.strip_prefix(prefix) {
            if !safe_status_path(path) {
                return Err("Unsupported Git path.".into());
            }
            let entry = entries
                .entry(String::from(path))
                .or_insert_with(|| ObjectEntry {
                    mode: (*mode).into(),
                    oid: (*oid).into(),
                    skip: tagged
                        && metadata[0]
                            .chars()
                            .any(|c| c == 'S' || c.is_ascii_lowercase()),
                    conflict: 0,
                });
            if stage != 0 {
                entry.conflict |= 1 << (stage - 1);
            }
        }
        if entries.len() > 20_000 {
            return Err("Git index exceeds 20,000 paths.".into());
        }
    }
    Ok(entries)
}
fn blob_hash(bytes: &[u8], format: &str) -> String {
    use sha2::Digest as _;
    let header = format!("blob {}\0", bytes.len());
    let digest = if format == "sha256" {
        let mut hash = sha2::Sha256::new();
        hash.update(header.as_bytes());
        hash.update(bytes);
        hash.finalize().to_vec()
    } else {
        let mut hash = sha1::Sha1::new();
        hash.update(header.as_bytes());
        hash.update(bytes);
        hash.finalize().to_vec()
    };
    digest.iter().fold(String::new(), |mut text, byte| {
        write!(text, "{byte:02x}").expect("formatting String");
        text
    })
}

fn text_diff(
    name: &str,
    old: &[u8],
    new: &[u8],
    old_mode: Option<&str>,
    new_mode: Option<&str>,
) -> Result<Vec<u8>, String> {
    for bytes in [old, new] {
        if bytes.len() > DIFF_LIMIT
            || tauminus_domain::project_files::is_private_key(name, bytes)
            || bytes.contains(&0)
        {
            return Err("This file cannot be previewed.".into());
        }
    }
    let old = std::str::from_utf8(old).map_err(|_| "The original file is not UTF-8 text.")?;
    let new = std::str::from_utf8(new).map_err(|_| "The file is not UTF-8 text.")?;
    let modes = match (old_mode, new_mode) {
        (Some(old), Some(new)) if old != new => format!("old mode {old}\nnew mode {new}\n"),
        _ => String::new(),
    };
    if old == new {
        return Ok(modes.into_bytes());
    }
    let old_lines: Vec<_> = old.split_inclusive('\n').collect();
    let new_lines: Vec<_> = new.split_inclusive('\n').collect();
    let prefix = old_lines
        .iter()
        .zip(&new_lines)
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = old_lines[prefix..]
        .iter()
        .rev()
        .zip(new_lines[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let old_span = &old_lines[prefix..old_lines.len() - suffix];
    let new_span = &new_lines[prefix..new_lines.len() - suffix];
    let ending = |text: &str| {
        if text.contains("\r\n") {
            if text.replace("\r\n", "").contains('\n') {
                "mixed CRLF/LF"
            } else {
                "CRLF"
            }
        } else {
            "LF"
        }
    };
    let endings = if ending(old) == ending(new) {
        String::new()
    } else {
        format!("Line endings changed: {} -> {}\n", ending(old), ending(new))
    };
    let mut diff = format!(
        "{modes}{endings}--- original\n+++ current\n@@ -{},{} +{},{} @@\n",
        if old_span.is_empty() {
            prefix
        } else {
            prefix + 1
        },
        old_span.len(),
        if new_span.is_empty() {
            prefix
        } else {
            prefix + 1
        },
        new_span.len()
    );
    for (sign, lines) in [('-', old_span), ('+', new_span)] {
        for line in lines {
            diff.push(sign);
            diff.push_str(line);
            if !line.ends_with('\n') {
                diff.push_str("\n\\ No newline at end of file\n");
            }
            if diff.len() > DIFF_LIMIT {
                return Err("Diff exceeded 2 MiB.".into());
            }
        }
    }
    Ok(diff.into_bytes())
}

fn object_id<'a>(
    bytes: &'a [u8],
    tree: bool,
    path: &str,
) -> Result<Option<(&'a str, &'a str)>, String> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let record = bytes
        .strip_suffix(&[0])
        .ok_or("Invalid Git object metadata.")?;
    if record.contains(&0) {
        return Err("Ambiguous Git object metadata.".into());
    }
    let tab = record
        .iter()
        .position(|b| *b == b'\t')
        .ok_or("Invalid Git object metadata.")?;
    let (metadata, name) = (&record[..tab], &record[tab + 1..]);
    if name != path.as_bytes() {
        return Err("Git returned a different file.".into());
    }
    let fields = std::str::from_utf8(metadata)
        .map_err(|_| "Invalid Git object metadata.")?
        .split(' ')
        .collect::<Vec<_>>();
    if !matches!(fields.first(), Some(&"100644" | &"100755")) {
        return Err("Choose a regular Git file.".into());
    }
    let oid = fields
        .get(if tree { 2 } else { 1 })
        .ok_or("Invalid Git object metadata.")?;
    if ![40, 64].contains(&oid.len())
        || !oid.bytes().all(|b| b.is_ascii_hexdigit())
        || (!tree && fields.get(2) != Some(&"0"))
    {
        return Err("Unsupported Git object metadata.".into());
    }
    if tree && fields.get(1) != Some(&"blob") {
        return Err("Choose a regular Git file.".into());
    }
    Ok(Some((oid, fields[0])))
}

fn relative(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && !path.contains(':')
        && !path.chars().any(char::is_control)
        && path
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
}

#[cfg(test)]
fn parse_status(bytes: &[u8], prefix: &str) -> Result<Vec<Change>, String> {
    let mut records = bytes.split(|b| *b == 0).filter(|r| !r.is_empty());
    let mut result = Vec::new();
    while let Some(record) = records.next() {
        if record.len() < 4 || record[2] != b' ' {
            return Err("Invalid Git status output.".into());
        }
        let status = std::str::from_utf8(&record[..2]).map_err(|_| "Invalid Git status output.")?;
        if status.contains(['R', 'C']) {
            records.next().ok_or("Incomplete Git rename output.")?;
        }
        let path =
            std::str::from_utf8(&record[3..]).map_err(|_| "Unsupported Git path encoding.")?;
        if let Some(path) = path.strip_prefix(prefix) {
            if path.is_empty() || path.starts_with('/') || path.split('/').any(|p| p == "..") {
                return Err("Unsupported Git path.".into());
            }
            result.push(Change {
                path: path.into(),
                status: status.into(),
            });
            if result.len() > 20_000 {
                return Err("Git has more than 20,000 changes.".into());
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nul_status_preserves_names_and_project_scope() {
        assert_eq!(
            parse_status(b" M sub/a b\0?? outside\0R  sub/new\0sub/old\0", "sub/").unwrap(),
            vec![
                Change {
                    path: "a b".into(),
                    status: " M".into()
                },
                Change {
                    path: "new".into(),
                    status: "R ".into()
                }
            ]
        );
        assert!(parse_status(b"?? ../escape\0", "").is_err());
    }
}
