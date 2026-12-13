// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    BTreeSet, DIFF_ATTRIBUTES, DiffAttributePolicy, ExecOutput, ExecRequest, GitError,
    GitFileState, GitHost, GitStatus, HashMap, MAX_BATCH_BYTES, MAX_PINNED_FILE_BYTES,
    MAX_STATUS_BYTES, SMALL_OUTPUT, invalid_attributes, next_batch, nul_records,
    validate_repo_path,
};
use tauminus_domain::git_status::visit_numstat_z;

const NUMSTAT: &[&str] = &[
    "diff",
    "--numstat",
    "-z",
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--no-relative",
    "--ignore-submodules=dirty",
];

impl GitHost<'_> {
    pub(super) async fn populate_counts(&self, status: &mut GitStatus) -> Result<(), GitError> {
        if status.entries.is_empty() {
            return Ok(());
        }
        self.check_status_attributes(status, false).await?;
        let drivers = self
            .runner
            .binary_driver_config(r"^diff\..*\.binary$", SMALL_OUTPUT)
            .await?;
        if drivers.keys().map(String::len).sum::<usize>() + drivers.len() * 16 > MAX_BATCH_BYTES {
            return Err(invalid_attributes());
        }
        let policy = DiffAttributePolicy {
            binary_drivers: drivers,
            ..Default::default()
        };
        // Older Git can consult a live system attributes file. On newer Git the
        // isolated command omits system rules. Compare the effective policies
        // in bounded batches before trusting numbers from either environment.
        let verify = !self.repo().isolate_system_attributes
            || self
                .repo()
                .external_attributes
                .system_bytes
                .as_ref()
                .is_some_and(|b| !b.is_empty());
        if verify {
            let mut pending = status.clone();
            let before = self.count_attributes(&pending, &policy).await?;
            self.read_counts(&mut pending, &policy).await?;
            let after = self.count_attributes(&pending, &policy).await?;
            for (entry, candidate) in status.entries.iter_mut().zip(pending.entries) {
                if std::iter::once(entry.path.as_str())
                    .chain(entry.orig_path.as_deref())
                    .all(|p| {
                        before
                            .get(p)
                            .is_some_and(|value| after.get(p) == Some(value))
                    })
                {
                    entry.stats = candidate.stats;
                }
            }
        } else {
            self.read_counts(status, &policy).await?;
        }
        Ok(())
    }

    async fn count_attributes(
        &self,
        status: &GitStatus,
        policy: &DiffAttributePolicy,
    ) -> Result<HashMap<String, Vec<u8>>, GitError> {
        let paths = status
            .entries
            .iter()
            .filter(|e| e.exact_path && e.state != GitFileState::Conflicted)
            .flat_map(|e| std::iter::once(e.path.as_str()).chain(e.orig_path.as_deref()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let mut args = vec!["check-attr", "-z", "--stdin"];
        args.extend(DIFF_ATTRIBUTES);
        let mut values = HashMap::new();
        let mut remaining = paths.as_slice();
        while !remaining.is_empty() {
            let (batch, rest) = next_batch(remaining);
            remaining = rest;
            let input: Vec<_> = batch.iter().flat_map(|p| p.bytes().chain([0])).collect();
            let cap = MAX_PINNED_FILE_BYTES;
            let actual = self
                .runner
                .read_attribute_policy_input(&args, cap, Some(input.clone()))
                .await?;
            let mut request = self.runner.request(&args, cap, true, false);
            request.stdin = Some(input);
            let isolated = self.runner.read_request(request).await?;
            if [&actual, &isolated]
                .iter()
                .any(|o| o.code != Some(0) || o.truncated || !o.stderr.is_empty())
            {
                continue;
            }
            let mut actual = nul_records(&actual).ok_or_else(invalid_attributes)?;
            let mut isolated = nul_records(&isolated).ok_or_else(invalid_attributes)?;
            for &path in batch {
                let mut verified = true;
                let mut attrs = Vec::new();
                for attr in DIFF_ATTRIBUTES {
                    let value = attribute_value(&mut actual, path, attr)?;
                    verified &= value == attribute_value(&mut isolated, path, attr)?;
                    if attr == "diff"
                        && !self.repo().isolate_system_attributes
                        && matches!(value, b"set" | b"unset" | b"unspecified")
                    {
                        // Git cannot distinguish a same-named driver from an attribute sentinel.
                        let key = format!("diff.{}.binary", String::from_utf8_lossy(value));
                        verified &= value != b"unset" && !policy.binary_drivers.contains_key(&key);
                    }
                    attrs.extend_from_slice(value);
                    attrs.push(0);
                }
                if verified {
                    values.insert(path.to_owned(), attrs);
                }
            }
            if actual.next().is_some() || isolated.next().is_some() {
                return Err(invalid_attributes());
            }
        }
        Ok(values)
    }

    // Status-specific rename settings override their diff counterparts. Read
    // them from the same isolated Git configuration used by porcelain status.
    async fn status_rename_config(&self) -> Result<Vec<String>, GitError> {
        let out = self
            .runner
            .read(
                &[
                    "config",
                    "--null",
                    "--get-regexp",
                    r"^status\.(renames|renamelimit)$",
                ],
                SMALL_OUTPUT,
            )
            .await?;
        if out.code == Some(1) && out.stdout.is_empty() && out.stderr.is_empty() && !out.truncated {
            return Ok(Vec::new());
        }
        if out.code != Some(0) || !out.stderr.is_empty() {
            return Err(invalid_attributes());
        }
        let mut overrides = Vec::new();
        for record in nul_records(&out).ok_or_else(invalid_attributes)? {
            let record = std::str::from_utf8(record).map_err(|_| invalid_attributes())?;
            let (key, value) = record
                .split_once('\n')
                .map_or((record, None), |(k, v)| (k, Some(v)));
            let key = match key {
                "status.renames" => "diff.renames",
                "status.renamelimit" => "diff.renameLimit",
                _ => return Err(invalid_attributes()),
            };
            overrides.extend([
                "-c".to_owned(),
                value.map_or_else(|| key.to_owned(), |v| format!("{key}={v}")),
            ]);
        }
        Ok(overrides)
    }

    async fn read_counts(
        &self,
        status: &mut GitStatus,
        policy: &DiffAttributePolicy,
    ) -> Result<(), GitError> {
        let mut rename_config = None;
        for staged in [true, false] {
            let mut indices = HashMap::new();
            for (i, e) in status.entries.iter().enumerate() {
                if e.staged == staged
                    && e.exact_path
                    && !matches!(e.state, GitFileState::Conflicted | GitFileState::Untracked)
                    && validate_repo_path(self.repo().identity.toplevel.family(), &e.path).is_ok()
                {
                    indices.insert(
                        (e.path.as_bytes(), e.orig_path.as_deref().map(str::as_bytes)),
                        i,
                    );
                }
            }
            if indices.is_empty() {
                continue;
            }
            let mut args = NUMSTAT.to_vec();
            if staged {
                args.push("--cached");
            }
            args.push("--");
            let mut request = self.numstat_request(&args, policy);
            let overrides = match &rename_config {
                Some(config) => config,
                None => rename_config.insert(self.status_rename_config().await?),
            };
            request.argv.splice(1..1, overrides.iter().cloned());
            let out = self.runner.read_request(request).await?;
            if !complete_numstat(&out, true) {
                continue;
            }
            let mut counts = HashMap::new();
            visit_numstat_z(&out.stdout, |path, old, stats| {
                if let Some(&i) = indices.get(&(path, old)) {
                    counts.insert(i, stats);
                }
            })?;
            for (i, stats) in counts {
                status.entries[i].stats = Some(stats);
            }
        }
        // An intent-to-add index lets Git count new files in bounded batches with
        // normal binary detection and conversion. The adapters isolate both the
        // index and the empty blob that add -N may write from the live repository.
        let untracked: Vec<_> = status
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.exact_path
                    && e.state == GitFileState::Untracked
                    && validate_repo_path(self.repo().identity.toplevel.family(), &e.path).is_ok()
            })
            .map(|(i, e)| (e.path.clone(), i))
            .collect();
        let indices: HashMap<_, _> = untracked.iter().map(|(p, i)| (p.as_bytes(), *i)).collect();
        let paths: Vec<_> = untracked.iter().map(|(p, _)| p.as_str()).collect();
        let mut remaining = paths.as_slice();
        while !remaining.is_empty() {
            let (batch, rest) = next_batch(remaining);
            remaining = rest;
            let filtered = self.active_clean_filter_batch(batch).await?;
            if filtered.len() == batch.len() {
                continue;
            }
            let mut args = NUMSTAT.to_vec();
            args.extend(["--no-renames", "--ita-invisible-in-index", "--"]);
            args.extend(batch.iter().copied().filter(|p| !filtered.contains(p)));
            let mut request = self.numstat_request(&args, policy);
            request
                .git_snapshot
                .as_mut()
                .ok_or_else(invalid_attributes)?
                .untracked_comparison = true;
            let out = self.runner.read_request(request).await?;
            if !complete_numstat(&out, false) {
                continue;
            }
            let mut counts = Vec::new();
            visit_numstat_z(&out.stdout, |path, old, stats| {
                if old.is_none()
                    && let Some(&i) = indices.get(path)
                {
                    counts.push((i, stats));
                }
            })?;
            for (i, stats) in counts {
                status.entries[i].stats = Some(stats);
            }
        }
        Ok(())
    }

    fn numstat_request(&self, args: &[&str], policy: &DiffAttributePolicy) -> ExecRequest {
        let mut request = self.diff_request(args, policy);
        request.max_output = MAX_STATUS_BYTES;
        // Git can emit one conversion warning per path in the same comparison.
        request.max_stderr = MAX_STATUS_BYTES;
        request
    }
}

fn attribute_value<'a>(
    fields: &mut impl Iterator<Item = &'a [u8]>,
    path: &str,
    attr: &str,
) -> Result<&'a [u8], GitError> {
    if fields.next() != Some(path.as_bytes()) || fields.next() != Some(attr.as_bytes()) {
        return Err(invalid_attributes());
    }
    fields.next().ok_or_else(invalid_attributes)
}

fn complete_numstat(out: &ExecOutput, detect_renames: bool) -> bool {
    // The adapters cap stderr separately. A full buffer may hide another diagnostic.
    if out.code != Some(0)
        || out.truncated
        || out.stopped_at_cap
        || out.stderr.len() >= MAX_STATUS_BYTES
    {
        return false;
    }
    let stderr = out.stderr.as_slice();
    if stderr.is_empty() {
        return true;
    }
    let Some(stderr) = stderr.strip_suffix(b"\n") else {
        return false;
    };
    let mut lines = stderr
        .split(|&byte| byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter(|line| !conversion_warning(line));
    let Some(warning) = lines.next() else {
        return true;
    };
    // Even when exhaustive matching is skipped, Git returns complete numstat records.
    if !detect_renames
        || warning != b"warning: exhaustive rename detection was skipped due to too many files."
    {
        return false;
    }
    let Some(hint) = lines.next() else {
        return true;
    };
    let minimum = hint
        .strip_prefix(b"warning: you may want to set your diff.renameLimit variable to at least ")
        .and_then(|rest| rest.strip_suffix(b" and retry the command."));
    lines.next().is_none()
        && minimum.is_some_and(|digits| {
            matches!(digits.first(), Some(b'1'..=b'9'))
                && digits.iter().all(u8::is_ascii_digit)
                && std::str::from_utf8(digits).is_ok_and(|s| s.parse::<i32>().is_ok())
        })
}

// Git reports a future working-copy conversion while counting the current contents.
fn conversion_warning(line: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(b"warning: in the working copy of '") else {
        return false;
    };
    rest.strip_suffix(b"', LF will be replaced by CRLF the next time Git touches it")
        .or_else(|| {
            rest.strip_suffix(b"', CRLF will be replaced by LF the next time Git touches it")
        })
        .is_some_and(|path| !path.is_empty() && !path.contains(&0))
}
