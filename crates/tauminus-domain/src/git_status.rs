// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Bounded parsers and refresh policy for the Changes view.

use memchr::memchr;
use thiserror::Error;

use crate::OsFamily;

pub const EMPTY_TREE_SHA1: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
pub const EMPTY_TREE_SHA256: &str =
    "6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum DiffScope {
    #[default]
    Head,
    /// HEAD comparison for a view that shows an unresolved file as a conflict.
    TabHead,
    Staged,
    Unstaged,
}

pub const MAX_STATUS_ENTRIES: usize = 20_000;
pub const MAX_STATUS_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_STDERR_BYTES: usize = 4 * 1024;
pub const MAX_COMMIT_MESSAGE_BYTES: usize = 64 * 1024;
pub const MAX_REPO_PATH_BYTES: usize = 4096;
pub const GIT_TIMEOUT_MS: u64 = 15_000;
pub const REFRESH_DEBOUNCE_MS: u64 = 500;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitFileState {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GitBranch {
    pub name: Option<String>,
    pub oid: Option<String>,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: u32,
    pub behind: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitStatusEntry {
    pub path: String,
    pub orig_path: Option<String>,
    pub state: GitFileState,
    pub staged: bool,
    pub exact_path: bool,
    /// Verified line counts for this side of the status entry, when requested.
    pub stats: Option<DiffStats>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct GitStatus {
    pub repo_root: String,
    pub branch: GitBranch,
    pub entries: Vec<GitStatusEntry>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum GitParseError {
    #[error("incomplete Git status record")]
    IncompleteStatus,
    #[error("invalid Git status record")]
    Status,
    #[error("invalid Git diff hunk")]
    Hunk,
    #[error("invalid quoted Git path")]
    QuotedPath,
    #[error("Git returned multiple files for a single file diff")]
    MultipleFiles,
    #[error("invalid Git diff statistics")]
    Numstat,
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn token<'a>(bytes: &mut &'a [u8]) -> Option<&'a [u8]> {
    let end = memchr(0, bytes)?;
    let (value, rest) = bytes.split_at(end);
    *bytes = &rest[1..];
    Some(value)
}

/// Parses the complete records of Git porcelain v2, retaining both sides of XY.
///
/// # Errors
/// Returns an error if a complete record is malformed or input ends mid-record
/// without having been truncated.
pub fn parse_status(bytes: &[u8], input_truncated: bool) -> Result<GitStatus, GitParseError> {
    let mut status = GitStatus {
        truncated: input_truncated || bytes.len() > MAX_STATUS_BYTES,
        ..GitStatus::default()
    };
    let mut remaining = &bytes[..bytes.len().min(MAX_STATUS_BYTES)];
    while !remaining.is_empty() {
        let Some(record) = token(&mut remaining) else {
            if status.truncated {
                break;
            }
            return Err(GitParseError::IncompleteStatus);
        };
        let mut capped = false;
        match record {
            [b'#', b' ', header @ ..] => parse_branch(header, &mut status.branch),
            [b'1' | b'2', b' ', fields @ ..] => {
                let rename = record[0] == b'2';
                let orig = if rename {
                    match token(&mut remaining) {
                        Some(path) if !path.is_empty() => Some(path),
                        None if status.truncated => break,
                        None => return Err(GitParseError::IncompleteStatus),
                        Some(_) => return Err(GitParseError::Status),
                    }
                } else {
                    None
                };
                let (xy, path) = status_fields(fields, if rename { 8 } else { 7 })?;
                let [index, worktree] = xy else {
                    return Err(GitParseError::Status);
                };
                for (code, staged) in [(*index, true), (*worktree, false)] {
                    let source = orig.filter(|_| matches!(code, b'R' | b'C'));
                    if let Some(state) = file_state(code)? {
                        capped |= !push_status(&mut status, path, source, state, staged);
                    }
                }
            }
            [b'u', b' ', fields @ ..] => {
                let (_, path) = status_fields(fields, 9)?;
                capped = !push_status(&mut status, path, None, GitFileState::Conflicted, false);
            }
            [b'?', b' ', path @ ..] if !path.is_empty() => {
                capped = !push_status(&mut status, path, None, GitFileState::Untracked, false);
            }
            [b'!', b' ', ..] => (),
            _ => return Err(GitParseError::Status),
        }
        if capped {
            break;
        }
    }
    Ok(status)
}

/// Parses `git diff-tree -r -z --name-status --find-renames` between two
/// trees: what a commit of the second tree changes against the first. A
/// type change reads as modified and a copy as added. O(n) in the bytes.
///
/// # Errors
/// Returns an error for truncated input, more than [`MAX_STATUS_ENTRIES`]
/// files, or a malformed record.
pub fn parse_tree_changes(
    bytes: &[u8],
    input_truncated: bool,
) -> Result<Vec<GitStatusEntry>, GitParseError> {
    if input_truncated || bytes.len() > MAX_STATUS_BYTES {
        return Err(GitParseError::IncompleteStatus);
    }
    let mut status = GitStatus::default();
    let mut remaining = bytes;
    while !remaining.is_empty() {
        let code = token(&mut remaining).ok_or(GitParseError::IncompleteStatus)?;
        let (state, paths) = match code {
            [b'M' | b'T'] => (GitFileState::Modified, 1),
            [b'A'] => (GitFileState::Added, 1),
            [b'D'] => (GitFileState::Deleted, 1),
            [b'C', score @ ..] if number(score).is_some() => (GitFileState::Added, 2),
            [b'R', score @ ..] if number(score).is_some() => (GitFileState::Renamed, 2),
            _ => return Err(GitParseError::Status),
        };
        let mut next = || match token(&mut remaining) {
            Some(path) if !path.is_empty() => Ok(path),
            Some(_) => Err(GitParseError::Status),
            None => Err(GitParseError::IncompleteStatus),
        };
        let first = next()?;
        let (path, orig) = if paths == 2 {
            let path = next()?;
            (path, (state == GitFileState::Renamed).then_some(first))
        } else {
            (first, None)
        };
        if !push_status(&mut status, path, orig, state, true) {
            return Err(GitParseError::Status);
        }
    }
    Ok(status.entries)
}

fn status_fields(fields: &[u8], preceding: usize) -> Result<(&[u8], &[u8]), GitParseError> {
    let mut fields = fields.splitn(preceding + 1, |&b| b == b' ');
    let xy = fields.next().ok_or(GitParseError::Status)?;
    let path = fields
        .nth(preceding - 1)
        .filter(|p| !p.is_empty())
        .ok_or(GitParseError::Status)?;
    Ok((xy, path))
}

fn parse_branch(header: &[u8], branch: &mut GitBranch) {
    if let Some(oid) = header.strip_prefix(b"branch.oid ") {
        branch.oid = (oid != b"(initial)").then(|| text(oid));
    } else if let Some(name) = header.strip_prefix(b"branch.head ") {
        branch.detached = name == b"(detached)";
        branch.name = (!branch.detached).then(|| text(name));
    } else if let Some(upstream) = header.strip_prefix(b"branch.upstream ") {
        branch.upstream = Some(text(upstream));
    } else if let Some(ab) = header.strip_prefix(b"branch.ab +")
        && let Some(space) = memchr(b' ', ab)
        && let Some(behind) = ab[space + 1..].strip_prefix(b"-")
    {
        branch.ahead = number(&ab[..space]).unwrap_or_default();
        branch.behind = number(behind).unwrap_or_default();
    }
}

fn file_state(code: u8) -> Result<Option<GitFileState>, GitParseError> {
    Ok(Some(match code {
        b'M' | b'T' => GitFileState::Modified,
        b'A' | b'C' => GitFileState::Added,
        b'D' => GitFileState::Deleted,
        b'R' => GitFileState::Renamed,
        b'.' => return Ok(None),
        _ => return Err(GitParseError::Status),
    }))
}

fn push_status(
    status: &mut GitStatus,
    path: &[u8],
    orig: Option<&[u8]>,
    state: GitFileState,
    staged: bool,
) -> bool {
    if status.entries.len() == MAX_STATUS_ENTRIES {
        status.truncated = true;
        false
    } else {
        status.entries.push(GitStatusEntry {
            path: text(path),
            orig_path: orig.map(text),
            state,
            staged,
            stats: None,
            exact_path: std::str::from_utf8(path).is_ok()
                && orig.is_none_or(|source| std::str::from_utf8(source).is_ok()),
        });
        true
    }
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DiffStats {
    pub additions: u32,
    pub deletions: u32,
    pub binary: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Addition,
    Deletion,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffLine {
    pub kind: DiffLineKind,
    pub old_line: Option<u32>,
    pub new_line: Option<u32>,
    pub text: String,
    pub no_newline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffHunk {
    pub header: String,
    pub old_start: u32,
    pub old_count: u32,
    pub new_start: u32,
    pub new_count: u32,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DiffContent {
    Empty,
    Conflicted,
    Patch {
        hunks: Vec<DiffHunk>,
        stats: DiffStats,
    },
    Binary {
        stats: DiffStats,
    },
    TooLarge {
        limit_bytes: u32,
        stats: Option<DiffStats>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileDiff {
    pub metadata: Vec<String>,
    pub path: String,
    pub orig_path: Option<String>,
    pub content: DiffContent,
}

impl FileDiff {
    #[must_use]
    pub fn oversized(path: &str, stats: Option<DiffStats>) -> Self {
        Self {
            path: path.to_owned(),
            orig_path: None,
            metadata: Vec::new(),
            content: if let Some(stats) = stats.filter(|stats| stats.binary) {
                DiffContent::Binary { stats }
            } else {
                DiffContent::TooLarge {
                    limit_bytes: 2_097_152,
                    stats,
                }
            },
        }
    }
}

fn number(bytes: &[u8]) -> Option<u32> {
    std::str::from_utf8(bytes).ok()?.parse().ok()
}

#[derive(Debug, Default, Clone, Copy)]
struct Range {
    line: u32,
    remaining: u32,
}

impl Range {
    fn parse(bytes: &[u8], prefix: u8) -> Option<Self> {
        let bytes = bytes.strip_prefix(&[prefix])?;
        let (start, count) = match memchr(b',', bytes) {
            Some(i) => (number(&bytes[..i])?, number(&bytes[i + 1..])?),
            None => (number(bytes)?, 1),
        };
        if count != 0 {
            start.checked_add(count - 1)?;
        }
        Some(Self {
            line: start,
            remaining: count,
        })
    }

    // A zero-count range starts just after the named line. Use zero-based
    // boundaries so inserts and deletes can be compared to nonempty ranges.
    fn end_after(self, previous: u64) -> Result<u64, GitParseError> {
        let start = if self.remaining == 0 {
            self.line
        } else {
            self.line.checked_sub(1).ok_or(GitParseError::Hunk)?
        };
        let start = u64::from(start);
        if start < previous {
            return Err(GitParseError::Hunk);
        }
        Ok(start + u64::from(self.remaining))
    }

    fn take(&mut self) -> Result<u32, GitParseError> {
        self.remaining = self.remaining.checked_sub(1).ok_or(GitParseError::Hunk)?;
        let line = self.line;
        self.line = line.saturating_add(1);
        Ok(line)
    }
}

fn hunk_ranges(line: &[u8]) -> Option<(Range, Range)> {
    let mut fields = line.strip_prefix(b"@@ ")?.split(|&b| b == b' ');
    let old = Range::parse(fields.next()?, b'-')?;
    let new = Range::parse(fields.next()?, b'+')?;
    (fields.next()? == b"@@").then_some((old, new))
}

fn patch_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut rest = bytes;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        if let Some(end) = memchr(b'\n', rest) {
            let line = &rest[..end];
            rest = &rest[end + 1..];
            Some(line)
        } else {
            Some(std::mem::take(&mut rest))
        }
    })
}

/// The full object names Git computed for the two sides of this patch.
pub fn diff_blob_pair(output: &[u8]) -> Option<&[u8]> {
    patch_lines(output)
        .skip_while(|line| !line.starts_with(b"diff --git "))
        .take_while(|line| !line.starts_with(b"@@"))
        .find_map(|line| line.strip_prefix(b"index "))?
        .split(u8::is_ascii_whitespace)
        .next()
        .filter(|pair| {
            [40, 64].into_iter().any(|width| {
                pair.len() == 2 * width + 2
                    && &pair[width..width + 2] == b".."
                    && pair[..width]
                        .iter()
                        .chain(&pair[width + 2..])
                        .all(u8::is_ascii_hexdigit)
            })
        })
}

/// Recover each snapshot's bounded raw header directly from Git's line records.
/// A later hunk alone is insufficient when a key header lies outside the patch.
pub fn diff_snapshot_headers(
    output: &[u8],
    all_context: bool,
    truncated: bool,
) -> Option<[Vec<u8>; 2]> {
    // A capped final record may end in the middle of its first substantive line.
    let complete = if truncated {
        &output[..=output.iter().rposition(|&b| b == b'\n')?]
    } else {
        output
    };
    // A bounded context request need not cover both ends of a very large file.
    // Only a single hunk starting at the beginning can establish a full snapshot.
    if all_context
        && patch_lines(complete)
            .filter_map(hunk_ranges)
            .nth(1)
            .is_some()
    {
        return None;
    }
    let mut lines = patch_lines(complete);
    let (mut old, mut new) = lines.find_map(hunk_ranges)?;
    if old.line > 1 || new.line > 1 {
        return None;
    }
    let mut headers = [Vec::new(), Vec::new()];
    for line in lines {
        if line == b"\\ No newline at end of file" || (old.remaining == 0 && new.remaining == 0) {
            if old.remaining == 0 && new.remaining == 0 {
                break;
            }
            continue;
        }
        let (prefix, body) = diff_record(line);
        if !matches!(prefix, b'-' | b'+' | b' ') {
            return None;
        }
        for (include, range, header) in
            [(prefix != b'+', &mut old, 0), (prefix != b'-', &mut new, 1)]
        {
            if include {
                range.take().ok()?;
                let head = &mut headers[header];
                head.extend(
                    body.iter()
                        .copied()
                        .chain(std::iter::once(b'\n'))
                        .take(512 - head.len()),
                );
            }
        }
        if headers
            .iter()
            .all(|h| crate::project_files::key_header_complete(h))
        {
            break;
        }
    }
    let pair = diff_blob_pair(output);
    for (side, header) in headers.iter().enumerate() {
        let absent = pair.is_some_and(|ids| {
            let width = ids.len() / 2 - 1;
            let start = side * (width + 2);
            ids[start..start + width].iter().all(|b| *b == b'0')
        });
        let complete = absent
            || (all_context && !truncated && old.remaining == 0 && new.remaining == 0)
            || crate::project_files::key_header_complete(header);
        if !complete {
            return None;
        }
    }
    Some(headers)
}

fn binary_marker(line: &[u8]) -> bool {
    line == b"GIT binary patch"
        || (line.starts_with(b"Binary files ") && line.ends_with(b" differ"))
}

fn quoted_path(bytes: &[u8]) -> Result<String, GitParseError> {
    let Some(inner) = bytes.strip_prefix(b"\"") else {
        return Ok(text(bytes));
    };
    let mut input = inner
        .strip_suffix(b"\"")
        .ok_or(GitParseError::QuotedPath)?
        .iter()
        .copied();
    let mut decoded = Vec::new();
    while let Some(byte) = input.next() {
        let byte = if byte == b'\\' {
            match input.next().ok_or(GitParseError::QuotedPath)? {
                b'a' => 7,
                b'b' => 8,
                b't' => b'\t',
                b'n' => b'\n',
                b'v' => 11,
                b'f' => 12,
                b'r' => b'\r',
                byte @ (b'"' | b'\\') => byte,
                first @ b'0'..=b'3' => {
                    let second = input
                        .next()
                        .filter(|b| matches!(b, b'0'..=b'7'))
                        .ok_or(GitParseError::QuotedPath)?;
                    let third = input
                        .next()
                        .filter(|b| matches!(b, b'0'..=b'7'))
                        .ok_or(GitParseError::QuotedPath)?;
                    (first - b'0') * 64 + (second - b'0') * 8 + (third - b'0')
                }
                _ => return Err(GitParseError::QuotedPath),
            }
        } else {
            byte
        };
        decoded.push(byte);
    }
    Ok(text(&decoded))
}

/// Parses a Git unified diff, with metadata-only results for binary or oversized input.
///
/// # Errors
/// Returns an error for malformed hunk ranges, lines or C-quoted rename paths.
pub fn parse_unified_diff(path: &str, bytes: &[u8]) -> Result<FileDiff, GitParseError> {
    if is_conflict_diff(bytes) {
        return Ok(FileDiff {
            path: path.to_owned(),
            orig_path: None,
            metadata: Vec::new(),
            content: DiffContent::Conflicted,
        });
    }
    reject_multiple_headers(bytes)?;
    if bytes.len() > MAX_DIFF_BYTES {
        return Ok(FileDiff::oversized(path, None));
    }
    if memchr(0, bytes).is_some() {
        return Ok(FileDiff::oversized(
            path,
            Some(DiffStats {
                binary: true,
                ..DiffStats::default()
            }),
        ));
    }
    let mut diff = FileDiff {
        path: path.to_owned(),
        orig_path: None,
        metadata: Vec::new(),
        content: DiffContent::Empty,
    };
    if bytes.is_empty() {
        return Ok(diff);
    }
    let mut hunks: Vec<DiffHunk> = Vec::new();
    let mut previous_end = [0_u64; 2];
    let mut stats = DiffStats::default();
    let (mut old, mut new) = (Range::default(), Range::default());
    for line in patch_lines(bytes) {
        let header_line = line.strip_suffix(b"\r").unwrap_or(line);
        if old.remaining == 0
            && new.remaining == 0
            && [
                b"old mode ".as_slice(),
                b"new mode ",
                b"deleted file mode ",
                b"new file mode ",
                b"similarity index ",
                b"dissimilarity index ",
                b"rename from ",
                b"rename to ",
                b"copy from ",
                b"copy to ",
            ]
            .iter()
            .any(|prefix| header_line.starts_with(prefix))
        {
            diff.metadata.push(text(header_line));
        }
        if header_line == b"\\ No newline at end of file" {
            if let Some(last) = hunks.last_mut().and_then(|hunk| hunk.lines.last_mut()) {
                last.no_newline = true;
            }
        } else if old.remaining != 0 || new.remaining != 0 {
            let line = parse_diff_line(line, &mut old, &mut new, &mut stats)?;
            hunks
                .last_mut()
                .ok_or(GitParseError::Hunk)?
                .lines
                .push(line);
        } else if binary_marker(header_line) {
            diff.content = DiffContent::Binary {
                stats: DiffStats {
                    binary: true,
                    ..DiffStats::default()
                },
            };
            return Ok(diff);
        } else if let Some(orig) = header_line
            .strip_prefix(b"rename from ")
            .or_else(|| header_line.strip_prefix(b"copy from "))
        {
            diff.orig_path = Some(quoted_path(orig)?);
        } else if header_line.starts_with(b"@@") {
            (old, new) = hunk_ranges(header_line).ok_or(GitParseError::Hunk)?;
            previous_end = [
                old.end_after(previous_end[0])?,
                new.end_after(previous_end[1])?,
            ];
            hunks.push(DiffHunk {
                header: text(header_line),
                old_start: old.line,
                old_count: old.remaining,
                new_start: new.line,
                new_count: new.remaining,
                lines: Vec::new(),
            });
        }
    }
    if old.remaining != 0 || new.remaining != 0 {
        return Err(GitParseError::Hunk);
    }
    diff.content = DiffContent::Patch { hunks, stats };
    Ok(diff)
}

// With diff.suppressBlankEmpty, Git omits the indicator on a blank context line.
fn diff_record(line: &[u8]) -> (u8, &[u8]) {
    line.split_first()
        .map_or((b' ', &[][..]), |(prefix, body)| (*prefix, body))
}

fn parse_diff_line(
    line: &[u8],
    old: &mut Range,
    new: &mut Range,
    stats: &mut DiffStats,
) -> Result<DiffLine, GitParseError> {
    let (prefix, body) = diff_record(line);
    let (kind, old_line, new_line) = match prefix {
        b' ' => (DiffLineKind::Context, Some(old.take()?), Some(new.take()?)),
        b'+' => {
            stats.additions += 1;
            (DiffLineKind::Addition, None, Some(new.take()?))
        }
        b'-' => {
            stats.deletions += 1;
            (DiffLineKind::Deletion, Some(old.take()?), None)
        }
        _ => return Err(GitParseError::Hunk),
    };
    Ok(DiffLine {
        kind,
        old_line,
        new_line,
        text: text(body),
        no_newline: false,
    })
}

fn reject_multiple_headers(bytes: &[u8]) -> Result<(), GitParseError> {
    if patch_lines(bytes)
        .filter(|line| line.starts_with(b"diff --git "))
        .nth(1)
        .is_some()
    {
        return Err(GitParseError::MultipleFiles);
    }
    Ok(())
}

fn numstat(line: &[u8]) -> Option<(DiffStats, &[u8])> {
    let mut fields = line.splitn(3, |&byte| byte == b'\t');
    let (added, removed, path) = (fields.next()?, fields.next()?, fields.next()?);
    let stats = if (added, removed) == (b"-", b"-") {
        DiffStats {
            binary: true,
            ..DiffStats::default()
        }
    } else {
        DiffStats {
            additions: number(added)?,
            deletions: number(removed)?,
            binary: false,
        }
    };
    Some((stats, path))
}

/// Reads a NUL-delimited numstat stream without decoding or quoting filenames.
/// A rename includes both the old and the new path.
///
/// # Errors
/// Returns an error for an incomplete record or an invalid count.
pub fn visit_numstat_z(
    mut bytes: &[u8],
    mut visit: impl FnMut(&[u8], Option<&[u8]>, DiffStats),
) -> Result<(), GitParseError> {
    while !bytes.is_empty() {
        let (stats, path) = token(&mut bytes)
            .and_then(numstat)
            .ok_or(GitParseError::Numstat)?;
        if path.is_empty() {
            let mut next_path = || {
                token(&mut bytes)
                    .filter(|p| !p.is_empty())
                    .ok_or(GitParseError::Numstat)
            };
            let old = next_path()?;
            visit(next_path()?, Some(old), stats);
        } else {
            visit(path, None, stats);
        }
    }
    Ok(())
}

/// Parses at most one NUL-terminated numstat record, including a rename pair.
///
/// # Errors
/// Returns an error for malformed statistics or multiple file records.
pub fn parse_numstat_z(mut bytes: &[u8]) -> Result<Option<DiffStats>, GitParseError> {
    if bytes.is_empty() {
        return Ok(None);
    }
    let (stats, path) = token(&mut bytes)
        .and_then(numstat)
        .ok_or(GitParseError::Numstat)?;
    if path.is_empty() {
        for _ in 0..2 {
            token(&mut bytes)
                .filter(|path| !path.is_empty())
                .ok_or(GitParseError::Numstat)?;
        }
    }
    if !bytes.is_empty() {
        return Err(GitParseError::MultipleFiles);
    }
    Ok(Some(stats))
}

/// Parses a single comparison produced by Git with `--numstat --patch`.
///
/// # Errors
/// Returns an error for malformed output or multiple file records.
fn is_conflict_diff(bytes: &[u8]) -> bool {
    bytes.starts_with(b"* Unmerged path ")
        || bytes.starts_with(b"diff --cc ")
        || bytes.starts_with(b"diff --combined ")
}

pub fn parse_diff_with_numstat(
    path: &str,
    bytes: &[u8],
    truncated: bool,
) -> Result<FileDiff, GitParseError> {
    if is_conflict_diff(bytes) || (bytes.is_empty() && !truncated) {
        return parse_unified_diff(path, bytes);
    }
    if truncated && bytes.starts_with(b"diff --git ") {
        reject_multiple_headers(bytes)?;
        return Ok(FileDiff::oversized(path, None));
    }
    let separator = bytes.iter().enumerate().find_map(|(index, &byte)| {
        if byte != b'\n' {
            return None;
        }
        let rest = &bytes[index + 1..];
        if rest.starts_with(b"\n") {
            Some((index, index + 2))
        } else if rest.starts_with(b"\r\n") {
            Some((index, index + 3))
        } else {
            None
        }
    });
    let Some((preamble_end, patch_start)) = separator else {
        if truncated {
            return Ok(FileDiff::oversized(path, None));
        }
        return Err(GitParseError::Numstat);
    };
    let preamble = &bytes[..preamble_end];
    if preamble.contains(&b'\n') {
        return Err(GitParseError::MultipleFiles);
    }
    let Some((stats, _)) = numstat(preamble.strip_suffix(b"\r").unwrap_or(preamble))
        .filter(|(_, name)| !name.is_empty())
    else {
        if truncated {
            return Ok(FileDiff::oversized(path, None));
        }
        return Err(GitParseError::Numstat);
    };
    let unified = &bytes[patch_start..];
    if is_conflict_diff(unified) {
        return parse_unified_diff(path, unified);
    }
    reject_multiple_headers(unified)?;
    if !truncated && !unified.starts_with(b"diff --git ") {
        return Err(GitParseError::Numstat);
    }
    if stats.binary || truncated || unified.len() > MAX_DIFF_BYTES {
        return Ok(FileDiff::oversized(path, Some(stats)));
    }
    parse_unified_diff(path, unified)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("expected a nonempty repository-relative path without parent components")]
pub struct GitPathError;

/// # Errors
/// Rejects paths that are absolute, ambiguous, over the limit, or have a parent component.
pub fn validate_repo_path(family: OsFamily, path: &str) -> Result<(), GitPathError> {
    let bytes = path.as_bytes();
    let windows = family == OsFamily::Windows;
    let drive = windows && bytes.get(1) == Some(&b':') && bytes[0].is_ascii_alphabetic();
    if path.len() > MAX_REPO_PATH_BYTES
        || path.contains('\0')
        || drive
        || path
            .split(|c| c == '/' || (windows && c == '\\'))
            .any(|part| matches!(part, "" | "." | ".."))
    {
        Err(GitPathError)
    } else {
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum GitMessageError {
    #[error("enter a commit message")]
    Empty,
    #[error("commit message exceeds 64 KiB or contains a NUL byte")]
    Invalid,
}

/// # Errors
/// Rejects blank messages, messages containing NUL, and messages over 64 KiB.
pub fn validate_commit_message(message: &str) -> Result<(), GitMessageError> {
    if message.len() > MAX_COMMIT_MESSAGE_BYTES || message.contains('\0') {
        Err(GitMessageError::Invalid)
    } else if message.trim().is_empty() {
        Err(GitMessageError::Empty)
    } else {
        Ok(())
    }
}

#[must_use]
pub fn cap_stderr(bytes: &[u8]) -> String {
    let mut message = text(&bytes[..bytes.len().min(MAX_STDERR_BYTES)]);
    message.truncate(message.floor_char_boundary(MAX_STDERR_BYTES.min(message.len())));
    message
}

#[must_use]
pub fn is_not_a_repository(code: Option<i32>, stderr: &[u8]) -> bool {
    code == Some(128) && stderr_contains(stderr, b"not a git repository")
}

/// True when the host has no `git` to run: the shell's or `env`'s "not
/// found" with exit status 127, the status POSIX gives a command it cannot
/// find. A `git` that runs and fails never exits 127.
#[must_use]
pub fn is_git_missing(code: Option<i32>, stderr: &[u8]) -> bool {
    // `git` must be the program the shell or `env` could not find, not a
    // word elsewhere in the line: a hook at `.git/hooks/pre-commit` that
    // calls a missing `npx` also exits 127 and says "not found".
    code == Some(127)
        && [
            b"'git': no such file or directory".as_slice(),
            // GNU env quotes with the locale's marks: `env: ‘git’: No such ...`.
            "\u{2018}git\u{2019}: no such file or directory".as_bytes(),
            b"can't execute 'git': no such file or directory",
            b": git: no such file or directory",
            b": git: not found",
            b" git: command not found",
            b"command not found: git",
        ]
        .iter()
        .any(|message| stderr_contains(stderr, message))
}

#[must_use]
pub fn is_unborn_head(code: Option<i32>, stderr: &[u8]) -> bool {
    code == Some(128)
        && [
            b"bad revision 'head'".as_slice(),
            b"ambiguous argument 'head'",
            b"failed to resolve 'head'",
            b"invalid reference: head",
        ]
        .iter()
        .any(|message| stderr_contains(stderr, message))
}

fn stderr_contains(stderr: &[u8], message: &[u8]) -> bool {
    stderr[..stderr.len().min(MAX_STDERR_BYTES)]
        .windows(message.len())
        .any(|window| window.eq_ignore_ascii_case(message))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshTrigger {
    OpenChanges,
    EditorSaved,
    CommandEnded,
    AgentTurnEnded,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshDirective {
    Idle,
    WaitUntil(u64),
    RunNow,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RefreshSchedule {
    due: Option<u64>,
    manual: bool,
    running: bool,
}

impl RefreshSchedule {
    pub fn trigger(&mut self, trigger: RefreshTrigger, now: u64) -> RefreshDirective {
        self.queue(trigger, now, REFRESH_DEBOUNCE_MS);
        self.poll(now)
    }

    pub fn queue(&mut self, trigger: RefreshTrigger, now: u64, debounce_ms: u64) {
        self.manual |= trigger == RefreshTrigger::Manual;
        self.due = Some(if self.manual {
            now
        } else {
            now.saturating_add(debounce_ms)
        });
    }

    #[must_use]
    pub fn manual_pending(&self) -> bool {
        self.manual
    }

    pub fn clear_pending(&mut self) {
        self.due = None;
        self.manual = false;
    }

    pub fn poll(&mut self, now: u64) -> RefreshDirective {
        match (self.running, self.due) {
            (false, Some(due)) if due <= now => {
                self.due = None;
                self.manual = false;
                self.running = true;
                RefreshDirective::RunNow
            }
            (false, Some(due)) => RefreshDirective::WaitUntil(due),
            _ => RefreshDirective::Idle,
        }
    }

    pub fn complete(&mut self) {
        self.running = false;
    }

    pub fn finish(&mut self, now: u64) -> RefreshDirective {
        self.complete();
        self.poll(now)
    }
}

#[cfg(test)]
mod tests;
