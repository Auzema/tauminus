// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    BoxFuture, ExecError, ExecOutput, ExecRequest, GitSnapshotDir, Semaphore, directory_pin,
    inspect_file, local_run,
};
use crate::local_fs::GitLocks;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tauminus_app::ports::{DirIdentity, PinnedFile};

struct ReservationParent(PathBuf);
impl Drop for ReservationParent {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

fn retained(path: &Path) -> ExecError {
    ExecError::Unresolved(format!(
        "Git could not confirm the operation. Inspect the retained worktree at {}.",
        path.display()
    ))
}

fn read_link(path: &Path) -> Result<PinnedFile, ExecError> {
    inspect_file(path.to_str().ok_or_else(|| retained(path))?)?.ok_or_else(|| retained(path))
}

fn linked_path<'a>(
    file: &'a PinnedFile,
    prefix: &[u8],
    path: &Path,
) -> Result<&'a Path, ExecError> {
    let bytes = file
        .bytes
        .strip_prefix(prefix)
        .ok_or_else(|| retained(path))?;
    let text = std::str::from_utf8(bytes)
        .map_err(|_| retained(path))?
        .trim_end_matches(['\r', '\n']);
    let target = Path::new(text);
    if !target.is_absolute() {
        return Err(retained(path));
    }
    Ok(target)
}

/// What a reftable repository writes in a linked worktree's `HEAD` file. The real `HEAD`
/// lives in the worktree's own reftable stack.
const REFTABLE_HEAD: &[u8] = b"ref: refs/heads/.invalid";

/// A no-checkout worktree has no working files and contains only its Git link.
struct Reservation {
    path: PathBuf,
    dir_id: DirIdentity,
    link: PinnedFile,
    admin: PathBuf,
    admin_id: DirIdentity,
    destination: String,
    /// The `HEAD` file holds [`REFTABLE_HEAD`]: Git is asked which branch the reservation
    /// holds instead ([`symbolic_head`]).
    reftable: bool,
}
impl Reservation {
    fn capture(path: PathBuf, common: &str, destination: String) -> Result<Self, ExecError> {
        let link_path = path.join(".git");
        let link = read_link(&link_path)?;
        let admin = fs::canonicalize(linked_path(&link, b"gitdir: ", &path)?)
            .map_err(|_| retained(&path))?;
        let registrations =
            fs::canonicalize(Path::new(common).join("worktrees")).map_err(|_| retained(&path))?;
        if admin.parent() != Some(registrations.as_path()) {
            return Err(retained(&path));
        }
        let reftable = read_link(&admin.join("HEAD"))?.bytes.trim_ascii_end() == REFTABLE_HEAD;
        let reservation = Self {
            dir_id: directory_pin(&path)?,
            admin_id: directory_pin(&admin)?,
            path,
            link,
            admin,
            destination,
            reftable,
        };
        reservation.verify()?;
        Ok(reservation)
    }

    fn verify(&self) -> Result<(), ExecError> {
        let path = &self.path;
        let link_path = path.join(".git");
        let current = read_link(&link_path)?;
        let backlink = read_link(&self.admin.join("gitdir"))?;
        let head = read_link(&self.admin.join("HEAD"))?;
        if directory_pin(path)? != self.dir_id
            || directory_pin(&self.admin)? != self.admin_id
            || current.id != self.link.id
            || current.bytes != self.link.bytes
            || fs::canonicalize(linked_path(&backlink, b"", path)?).map_err(|_| retained(path))?
                != fs::canonicalize(&link_path).map_err(|_| retained(path))?
            || (head.bytes.trim_ascii_end()
                != format!("ref: refs/heads/{}", self.destination).as_bytes()
                && !(self.reftable && head.bytes.trim_ascii_end() == REFTABLE_HEAD))
        {
            return Err(retained(path));
        }
        Ok(())
    }

    fn lock(&self) -> Result<GitLocks, ExecError> {
        let mut guard = GitLocks::open(&self.admin).map_err(|_| retained(&self.path))?;
        guard
            .lock(Path::new("HEAD.lock"))
            .map_err(|_| retained(&self.path))?;
        self.verify()?;
        Ok(guard)
    }

    async fn advance(
        &self,
        slots: &Arc<Semaphore>,
        request: ExecRequest,
        gone: tokio::sync::watch::Receiver<bool>,
    ) -> Result<(GitLocks, Result<ExecOutput, ExecError>), ExecError> {
        let guard = self.lock()?;
        let result = local_run(slots, request, Some(gone), None, None).await;
        Ok((guard, result))
    }

    fn release_directory(&self) -> Result<PathBuf, ExecError> {
        self.verify()?;
        let unexpected = fs::read_dir(&self.path)
            .map_err(|_| retained(&self.path))?
            .any(|entry| entry.map_or(true, |entry| entry.file_name() != ".git"));
        if unexpected {
            return Err(retained(&self.path));
        }
        let link = self.path.join(".git");
        let backup = self.path.with_file_name("registration.git");
        // Keep the exact link available through rmdir. An entry arriving after
        // enumeration makes rmdir fail, in which case restore the live Git link.
        fs::rename(&link, &backup).map_err(|_| retained(&self.path))?;
        if fs::remove_dir(&self.path).is_err() {
            if fs::hard_link(&backup, &link).is_ok() {
                let _ = fs::remove_file(&backup);
            }
            return Err(retained(&self.path));
        }
        Ok(backup)
    }
}

/// Whether Git says the reservation at `path` holds `destination`: the check a reftable
/// reservation needs, whose `HEAD` file names no branch.
async fn symbolic_head(
    slots: &Arc<Semaphore>,
    request: &ExecRequest,
    path: &str,
    destination: &str,
) -> bool {
    let mut command = request.clone();
    let Some(at) = command.argv.iter().position(|arg| arg == "-C") else {
        return false;
    };
    command.argv.truncate(at);
    command
        .argv
        .extend(["-C", path, "symbolic-ref", "HEAD"].map(str::to_owned));
    command.stdin = None;
    command.atomic_stdin = false;
    command.max_output = 4096;
    local_run(slots, command, None, None, None)
        .await
        .is_ok_and(|out| {
            out.code == Some(0)
                && out.stdout.trim_ascii_end() == format!("refs/heads/{destination}").as_bytes()
        })
}

async fn worktree(
    slots: &Arc<Semaphore>,
    request: &ExecRequest,
    args: Vec<String>,
) -> Result<ExecOutput, ExecError> {
    let mut command = request.clone();
    let end = command
        .argv
        .iter()
        .position(|arg| arg == "-C")
        .ok_or_else(|| ExecError::Spawn("Missing Git checkout".into()))?
        + 2;
    command.argv.truncate(end);
    command.argv.extend([
        "-c".into(),
        "worktree.useRelativePaths=false".into(),
        "worktree".into(),
    ]);
    command.argv.extend(args);
    command.stdin = None;
    command.atomic_stdin = false;
    local_run(slots, command, None, None, None).await
}

/// Register a branch with Git, pin the two-way registration, then hold the
/// reservation's HEAD lock until the actual compare-and-swap has completed.
pub(super) fn merge(
    slots: Arc<Semaphore>,
    request: ExecRequest,
    common: String,
    destination: String,
) -> BoxFuture<'static, Result<ExecOutput, ExecError>> {
    Box::pin(async move {
        let parent = ReservationParent(
            GitSnapshotDir::create_private_path(&std::env::temp_dir(), "tm-branch")
                .map_err(|error| ExecError::Spawn(error.to_string()))?,
        );
        let path = parent.0.join("reservation");
        let path_arg = path.to_str().ok_or_else(|| retained(&path))?.to_owned();
        let (_alive, gone) = tokio::sync::watch::channel(false);
        let owner = tokio::spawn(async move {
            let registered = worktree(
                &slots,
                &request,
                vec![
                    "add".into(),
                    "--lock".into(),
                    "--no-checkout".into(),
                    "--no-guess-remote".into(),
                    "--".into(),
                    path_arg.clone(),
                    destination.clone(),
                ],
            )
            .await?;
            if registered.code != Some(0) {
                return Ok(registered);
            }
            if registered.post_pin_error.is_some() {
                return Err(retained(&path));
            }
            let reservation = match Reservation::capture(path.clone(), &common, destination) {
                Ok(reservation)
                    if !reservation.reftable
                        || symbolic_head(&slots, &request, &path_arg, &reservation.destination)
                            .await =>
                {
                    reservation
                }
                // Release what was registered, so no locked worktree keeps the branch.
                captured => {
                    let _ = worktree(
                        &slots,
                        &request,
                        vec!["unlock".into(), "--".into(), path_arg.clone()],
                    )
                    .await;
                    let _ = worktree(
                        &slots,
                        &request,
                        vec!["remove".into(), "--".into(), path_arg.clone()],
                    )
                    .await;
                    return Err(captured.err().unwrap_or_else(|| retained(&path)));
                }
            };
            let (guard, result) = reservation.advance(&slots, request.clone(), gone).await?;
            reservation.verify()?;
            let unlocked = worktree(
                &slots,
                &request,
                vec!["unlock".into(), "--".into(), path_arg.clone()],
            )
            .await?;
            if unlocked.code != Some(0) || unlocked.post_pin_error.is_some() {
                return Err(retained(&path));
            }
            let backup = reservation.release_directory()?;
            drop(guard);
            let released = worktree(
                &slots,
                &request,
                vec!["remove".into(), "--".into(), path_arg],
            )
            .await;
            if !released.is_ok_and(|out| out.code == Some(0) && out.post_pin_error.is_none()) {
                if reservation.admin.exists() && fs::create_dir(&path).is_ok() {
                    let _ = fs::rename(&backup, path.join(".git"));
                }
                return Err(retained(&path));
            }
            fs::remove_file(backup).map_err(|_| retained(&path))?;
            drop(parent);
            result
        });
        owner
            .await
            .map_err(|e| ExecError::Unresolved(e.to_string()))?
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Output};

    #[expect(
        clippy::disallowed_methods,
        reason = "fixture setup runs before and between the awaited calls under test"
    )]
    fn git(cwd: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .output()
            .unwrap()
    }

    fn successful(cwd: &Path, args: &[&str]) -> String {
        let output = git(cwd, args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .unwrap()
            .trim_end()
            .to_owned()
    }

    #[tokio::test]
    async fn reviewed_task_advances_and_releases_the_reservation_with_relative_paths() {
        let scratch = GitSnapshotDir::create_at(&std::env::temp_dir(), "tm-relative-test").unwrap();
        let root = scratch.path();
        successful(root, &["init", "-b", "main"]);
        successful(root, &["config", "user.name", "Fixture"]);
        successful(root, &["config", "user.email", "fixture@example.test"]);
        successful(root, &["config", "worktree.useRelativePaths", "true"]);
        successful(
            root,
            &[
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "old",
            ],
        );
        let old = successful(root, &["rev-parse", "HEAD"]);
        successful(root, &["branch", "integration"]);
        successful(
            root,
            &[
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "new",
            ],
        );
        let new = successful(root, &["rev-parse", "HEAD"]);
        let request = ExecRequest::new(
            [
                "git",
                "-C",
                root.to_str().unwrap(),
                "update-ref",
                "refs/heads/integration",
                &new,
                &old,
            ]
            .map(str::to_owned)
            .into(),
        );
        let before = successful(root, &["worktree", "list", "--porcelain"]);
        let out = merge(
            Arc::new(Semaphore::new(1)),
            request,
            root.join(".git").to_str().unwrap().into(),
            "integration".into(),
        )
        .await
        .unwrap();
        assert_eq!(out.code, Some(0));
        assert_eq!(successful(root, &["rev-parse", "integration"]), new);
        assert_eq!(
            successful(root, &["worktree", "list", "--porcelain"]),
            before
        );
        successful(root, &["switch", "integration"]);
        assert_eq!(
            successful(root, &["symbolic-ref", "HEAD"]),
            "refs/heads/integration"
        );
    }

    /// A reftable repository's reservation `HEAD` file names no branch: Git is asked, and a
    /// branch delete under the reservation goes through. A branch another worktree has
    /// checked out is refused and nothing stays registered.
    #[tokio::test]
    async fn a_reftable_reservation_deletes_a_free_branch_and_refuses_one_in_use() {
        let scratch = GitSnapshotDir::create_at(&std::env::temp_dir(), "tm-reftable-test").unwrap();
        let root = scratch.path().join("source");
        fs::create_dir(&root).unwrap();
        let init = git(
            &root,
            &["init", "-q", "-b", "main", "--ref-format=reftable"],
        );
        if !init.status.success() {
            // This Git has no reftable support: nothing to check.
            return;
        }
        successful(&root, &["config", "user.name", "Fixture"]);
        successful(&root, &["config", "user.email", "fixture@example.test"]);
        successful(
            &root,
            &[
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        );
        let start = successful(&root, &["rev-parse", "HEAD"]);
        let delete = |branch: &str| {
            ExecRequest::new(
                [
                    "git",
                    "-C",
                    root.to_str().unwrap(),
                    "update-ref",
                    "-d",
                    &format!("refs/heads/{branch}"),
                    &start,
                ]
                .map(str::to_owned)
                .into(),
            )
        };
        let common = root.join(".git").to_str().unwrap().to_owned();
        let before = successful(&root, &["worktree", "list", "--porcelain"]);
        successful(&root, &["branch", "task/free"]);
        let out = merge(
            Arc::new(Semaphore::new(1)),
            delete("task/free"),
            common.clone(),
            "task/free".into(),
        )
        .await
        .unwrap();
        assert_eq!(out.code, Some(0));
        assert!(
            !git(&root, &["rev-parse", "--verify", "refs/heads/task/free"])
                .status
                .success()
        );
        assert_eq!(
            successful(&root, &["worktree", "list", "--porcelain"]),
            before
        );

        let other = scratch.path().join("other");
        successful(&root, &["branch", "task/used"]);
        successful(
            &root,
            &["worktree", "add", other.to_str().unwrap(), "task/used"],
        );
        let registered = successful(&root, &["worktree", "list", "--porcelain"]);
        let refused = merge(
            Arc::new(Semaphore::new(1)),
            delete("task/used"),
            common,
            "task/used".into(),
        )
        .await
        .unwrap();
        assert_ne!(refused.code, Some(0));
        assert_eq!(
            successful(&root, &["rev-parse", "refs/heads/task/used"]),
            start
        );
        assert_eq!(
            successful(&other, &["symbolic-ref", "HEAD"]),
            "refs/heads/task/used"
        );
        assert_eq!(
            successful(&root, &["worktree", "list", "--porcelain"]),
            registered
        );
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one reservation scenario: each unexpected file is checked where it was left"
    )]
    async fn reviewed_task_reservation_guards_attached_head_and_preserves_unexpected_files() {
        let scratch =
            GitSnapshotDir::create_at(&std::env::temp_dir(), "tm-reservation-test").unwrap();
        let root = scratch.path().join("source");
        let path = scratch.path().join("reservation");
        let other = scratch.path().join("other");
        fs::create_dir(&root).unwrap();
        successful(&root, &["init", "-b", "main"]);
        successful(&root, &["config", "user.name", "Fixture"]);
        successful(&root, &["config", "user.email", "fixture@example.test"]);
        successful(
            &root,
            &[
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "old",
            ],
        );
        let old = successful(&root, &["rev-parse", "HEAD"]);
        successful(&root, &["branch", "integration"]);
        successful(
            &root,
            &[
                "-c",
                "commit.gpgSign=false",
                "commit",
                "--allow-empty",
                "-m",
                "new",
            ],
        );
        let new = successful(&root, &["rev-parse", "HEAD"]);
        successful(
            &root,
            &[
                "worktree",
                "add",
                "--lock",
                "--no-checkout",
                path.to_str().unwrap(),
                "integration",
            ],
        );
        let common = root.join(".git");
        let reservation =
            Reservation::capture(path.clone(), common.to_str().unwrap(), "integration".into())
                .unwrap();

        let guard = reservation.lock().unwrap();
        assert!(!git(&path, &["switch", "--detach"]).status.success());
        assert!(
            !git(
                &root,
                &["worktree", "add", other.to_str().unwrap(), "integration"]
            )
            .status
            .success()
        );
        assert_eq!(
            successful(&path, &["symbolic-ref", "HEAD"]),
            "refs/heads/integration"
        );
        drop(guard);

        let link = fs::read(path.join(".git")).unwrap();
        fs::write(path.join("notes.txt"), b"retain my notes").unwrap();
        assert!(reservation.release_directory().is_err());
        assert_eq!(fs::read(path.join(".git")).unwrap(), link);
        assert_eq!(
            fs::read(path.join("notes.txt")).unwrap(),
            b"retain my notes"
        );
        assert_eq!(
            successful(&path, &["symbolic-ref", "HEAD"]),
            "refs/heads/integration"
        );

        successful(&path, &["switch", "--detach"]);
        successful(
            &root,
            &["worktree", "add", other.to_str().unwrap(), "integration"],
        );
        let request = ExecRequest::new(
            [
                "git",
                "-C",
                root.to_str().unwrap(),
                "update-ref",
                "refs/heads/integration",
                &new,
                &old,
            ]
            .map(str::to_owned)
            .into(),
        );
        let (_keep, cancel) = tokio::sync::watch::channel(false);
        assert!(
            reservation
                .advance(&Arc::new(Semaphore::new(1)), request, cancel)
                .await
                .is_err()
        );
        assert_eq!(successful(&other, &["rev-parse", "HEAD"]), old);
        assert_eq!(successful(&other, &["status", "--porcelain"]), "");
        assert_eq!(fs::read(path.join(".git")).unwrap(), link);
        assert_eq!(
            fs::read(path.join("notes.txt")).unwrap(),
            b"retain my notes"
        );
    }
}
