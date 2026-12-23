// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::ports::{BoxFuture, OutputLimit};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

const OLD_HEAD: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const NEW_HEAD: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

struct Script {
    resolved: watch::Sender<bool>,
    calls: Mutex<Vec<ExecRequest>>,
    replies: Mutex<VecDeque<(&'static str, Result<ExecOutput, ExecError>)>>,
    git_version: Mutex<Result<ExecOutput, ExecError>>,
    conversion_config: Mutex<Option<ExecOutput>>,
    heads: Mutex<HashMap<String, Vec<u8>>>,
    external_attributes: Mutex<HashMap<String, Result<Vec<u8>, ExecError>>>,
    present_paths: Mutex<HashSet<String>>,
    online: AtomicBool,
    hold_status: AtomicBool,
    status_started: Notify,
    release_status: Notify,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            resolved: watch::channel(false).0,
            calls: Mutex::default(),
            replies: Mutex::default(),
            git_version: Mutex::new(Ok(ok(b"git version 2.56.1\n"))),
            conversion_config: Mutex::default(),
            heads: Mutex::default(),
            external_attributes: Mutex::default(),
            present_paths: Mutex::default(),
            online: AtomicBool::new(true),
            hold_status: AtomicBool::default(),
            status_started: Notify::new(),
            release_status: Notify::new(),
        }
    }
}

#[derive(Clone, Default)]
struct ScriptedGit(Arc<Script>);

impl HostExec for ScriptedGit {
    fn run<'a>(
        &'a self,
        _host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        BoundHostExec::run(self, request)
    }

    fn bind<'a>(
        &'a self,
        _host: &'a HostRef,
        _live_only: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
        Box::pin(async move {
            if !self.0.online.load(Ordering::SeqCst) {
                return Err(ExecError::Unreachable("offline".into()));
            }
            let bound: Arc<dyn BoundHostExec> = Arc::new(self.clone());
            Ok(bound)
        })
    }

    fn is_live<'a>(&'a self, _host: &'a HostRef) -> BoxFuture<'a, Result<bool, ExecError>> {
        Box::pin(async move { Ok(self.0.online.load(Ordering::SeqCst)) })
    }
}

impl BoundHostExec for ScriptedGit {
    fn default_git_ignore(&self) -> BoxFuture<'_, Result<Option<String>, ExecError>> {
        Box::pin(async { Ok(Some("/home/test/.config/git/ignore".into())) })
    }

    fn inspect_file<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<PinnedFile>, ExecError>> {
        Box::pin(async move {
            let bytes = if path.ends_with("/.git/HEAD") {
                Some(b"ref: refs/heads/main\n".to_vec())
            } else if let Some(root) = path.strip_suffix("/.git/refs/heads/main") {
                self.0.heads.lock().unwrap().get(root).cloned()
            } else {
                self.0
                    .external_attributes
                    .lock()
                    .unwrap()
                    .get(path)
                    .cloned()
                    .transpose()?
            };
            Ok(bytes.map(|bytes| PinnedFile {
                generation: None,
                id: crate::ports::DirIdentity {
                    device: 1,
                    inode: 1,
                },
                bytes,
            }))
        })
    }

    fn pending_resolution(&self) -> Option<watch::Receiver<bool>> {
        Some(self.0.resolved.subscribe())
    }

    fn path_absent<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool, ExecError>> {
        let present = self.0.present_paths.lock().unwrap().contains(path);
        Box::pin(async move { Ok(!present) })
    }
    fn run_cancellable(
        &self,
        request: ExecRequest,
        _cancel: Option<watch::Receiver<bool>>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            let (cwd, command) = command(&request);
            let command = match (command, request.argv.last().map(String::as_str)) {
                ("rev-parse", Some("config.worktree")) => "discover",
                ("rev-parse", Some("--is-inside-work-tree")) => "probe",
                ("rev-parse", Some("HEAD^{commit}")) => "attr-head",
                ("rev-parse", Some("BISECT_LOG")) => "publication-paths",
                ("rev-parse", Some("packed-refs")) => "head-paths",
                ("config", Some("--list")) => "config-origins",
                ("config", Some("core.excludesFile")) => "excludes-config",
                ("config", Some("core.attributesFile")) => "attributes-config",
                ("var", Some("GIT_ATTR_SYSTEM")) => "attributes-system",
                ("config", Some("core.fileMode")) => "file-mode-config",
                ("config", Some(CONVERSION_CONFIG_KEYS)) => "conversion-config",
                ("config", Some(key)) if key.starts_with("diff.") && key.ends_with(".binary") => {
                    "diff-driver"
                }
                ("ls-files", Some(":(glob,icase,top)**/.gitattributes")) => "list-attributes",
                ("status", Some(".gitattributes")) => "attr-status",
                _ => command,
            };
            let output = {
                let mut replies = self.0.replies.lock().unwrap();
                if replies
                    .front()
                    .is_some_and(|(expected, _)| expected == &command)
                {
                    replies.pop_front().unwrap().1
                } else {
                    let output = match command {
                        "discover" => ok(format!(
                            "{cwd}\n{cwd}/.git\nsha1\ntrue\n{cwd}/.git/info/attributes\n{cwd}/.git/config\n{cwd}/.git/config.worktree\n"
                        )
                        .as_bytes()),
                        "probe" => ok(b"true\n"),
                        "--exec-path" => ok(b"/usr/libexec/git-core\n"),
                        "--version" => self.0.git_version.lock().unwrap().clone()?,
                        "symbolic-ref" => ok(b"refs/heads/main\n"),
                        "publication-paths" => ok([
                            "MERGE_HEAD",
                            "CHERRY_PICK_HEAD",
                            "REVERT_HEAD",
                            "REBASE_HEAD",
                            "rebase-merge",
                            "rebase-apply",
                            "BISECT_LOG",
                        ]
                        .map(|path| format!("{cwd}/.git/{path}\n"))
                        .concat()
                        .as_bytes()),
                        "head-paths" => ok(format!(
                            "{cwd}/.git/HEAD\n{cwd}/.git/refs/heads/main\n{cwd}/.git/packed-refs\n"
                        ).as_bytes()),
                        "rev-parse" if request.argv.last().is_some_and(|word| word == "HEAD") => {
                            output(1, b"", b"")
                        }
                        "config" | "attr-head" | "excludes-config" | "attributes-config" | "attributes-system" | "file-mode-config" | "var" => output(1, b"", b""),
                        "conversion-config" => self.0.conversion_config.lock().unwrap().clone().unwrap_or_else(|| output(1, b"", b"")),
                        "hook" if request.argv.iter().any(|word| word == "list") => {
                            output(1, b"", b"")
                        }
                        "hook" | "ls-tree" | "diff-tree" | "cat-file" | "attr-status" | "config-origins" | "list-attributes" => ok(b""),
                        "ls-files" => {
                            if let Some(paths) = request.argv.split(|word| word == "--").nth(1) {
                                ok(format!("{}\0", paths.join("\0")).as_bytes())
                            } else {
                                assert_eq!(request.argv.last().unwrap(), "--cached");
                                ok(b"")
                            }
                        }
                        _ => panic!(
                            "unexpected Git invocation: {:?}, pending: {:?}",
                            request.argv,
                            replies.front()
                        ),
                    };
                    Ok(output)
                }
            };
            if command == "rev-parse"
                && request.argv.last().is_some_and(|word| word == "HEAD")
                && let Ok(out) = &output
            {
                let mut heads = self.0.heads.lock().unwrap();
                if out.code == Some(0) {
                    heads.insert(cwd.to_owned(), out.stdout.clone());
                } else {
                    heads.remove(cwd);
                }
            }
            let hold = command == "status" && self.0.hold_status.swap(false, Ordering::SeqCst);
            self.0.calls.lock().unwrap().push(request);
            if hold {
                self.0.status_started.notify_one();
                self.0.release_status.notified().await;
            }
            output
        })
    }
}

fn output(code: i32, stdout: &[u8], stderr: &[u8]) -> ExecOutput {
    ExecOutput {
        post_pin_error: None,
        code: Some(code),
        stdout: stdout.to_vec(),
        stderr: stderr.to_vec(),
        truncated: false,
        stopped_at_cap: false,
    }
}

fn ok(bytes: &[u8]) -> ExecOutput {
    output(0, bytes, b"")
}

fn diff_attributes(path: &str, driver: &str) -> ExecOutput {
    let conversions = ["text", "crlf", "ident", "eol", "working-tree-encoding"]
        .map(|attr| format!("{path}\0{attr}\0unspecified\0"))
        .concat();
    ok(format!("{path}\0diff\0{driver}\0{conversions}").as_bytes())
}

fn scope(path: &str) -> ProjectScope {
    ProjectScope {
        host: HostRef::Local,
        root: HostPath::parse(OsFamily::Posix, path).unwrap(),
    }
}

fn setup(
    replies: impl IntoIterator<Item = (&'static str, ExecOutput)>,
) -> (Arc<Script>, GitChanges, ProjectId, ProjectScope) {
    let exec = ScriptedGit::default();
    exec.0.replies.lock().unwrap().extend(
        replies
            .into_iter()
            .map(|(command, reply)| (command, Ok(reply))),
    );
    let git = GitChanges::new(Arc::new(exec.clone()));
    (exec.0, git, ProjectId::home(), scope("/repo"))
}

fn command(request: &ExecRequest) -> (&str, &str) {
    let index = request.argv.iter().position(|word| word == "-C").unwrap();
    (&request.argv[index + 1], &request.argv[index + 2])
}

#[tokio::test]
async fn every_read_after_discovery_is_pinned_and_disables_configured_filters() {
    let (exec, git, id, scope) = setup([
        (
            "config",
            ok(b"filter.probe.clean\nconvert\0filter.My.Filter.process\0filter.probe.required\0"),
        ),
        ("status", ok(b"? literal\0")),
    ]);
    let status = git
        .status(&id, &scope, RefreshTrigger::Manual)
        .await
        .unwrap();
    assert_eq!(status.status.entries[0].path, "literal");
    let calls = exec.calls.lock().unwrap();
    let expected = "rev-parse rev-parse config config var config var config config config rev-parse status ls-files ls-files";
    assert!(
        calls
            .iter()
            .map(|request| command(request).1)
            .eq(expected.split(' '))
    );
    for request in calls.iter() {
        let host_policy = request.argv.last().is_some_and(|word| {
            matches!(
                word.as_str(),
                "core.excludesFile"
                    | "core.attributesFile"
                    | "GIT_CONFIG_GLOBAL"
                    | "GIT_ATTR_SYSTEM"
                    | "core.fileMode"
                    | CONVERSION_CONFIG_KEYS
                    | FILTER_CONFIG_KEYS
            )
        });
        for pair in [
            ("GIT_OPTIONAL_LOCKS", "0"),
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_ALLOW_PROTOCOL", ""),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_SYSTEM", "/dev/null"),
            ("LC_MESSAGES", "C"),
        ] {
            assert_eq!(
                request.env.contains(&(pair.0.into(), pair.1.into())),
                !host_policy || !pair.0.starts_with("GIT_CONFIG"),
            );
        }
        for arg in [
            "credential.helper=",
            "diff.external=",
            "core.fsmonitor=false",
            "--no-optional-locks",
            "--no-pager",
        ] {
            assert!(request.argv.iter().any(|word| word == arg));
        }
        assert_eq!(
            request
                .argv
                .iter()
                .any(|word| word == "core.hooksPath=/dev/null"),
            !host_policy,
        );
        assert!(request.env_remove.iter().any(|name| name == "LC_ALL"));
        for name in ["GIT_ATTR_GLOBAL", "GIT_ATTR_SYSTEM"] {
            assert!(request.env_remove.iter().any(|removed| removed == name));
        }
    }
    let request = calls
        .iter()
        .find(|request| command(request).1 == "status")
        .unwrap();
    assert!(request.git_snapshot.is_some());
    assert!(
        request
            .argv
            .contains(&format!("--attr-source={EMPTY_TREE_SHA1}"))
    );
    assert!(
        request
            .argv
            .contains(&"core.attributesFile=/dev/null".to_owned())
    );
    assert!(
        request
            .env
            .contains(&("GIT_ATTR_NOSYSTEM".into(), "1".into()))
    );
    for args in [["--git-dir", "/repo/.git"], ["--work-tree", "/repo"]] {
        assert!(request.argv.windows(2).any(|pair| pair == args));
    }
    for filter in ["probe", "My.Filter"] {
        for suffix in ["clean=", "smudge=", "process=", "required=false"] {
            assert!(request.argv.contains(&format!("filter.{filter}.{suffix}")));
        }
    }
}

#[tokio::test]
async fn status_reuses_head_attribute_blobs_for_all_paths() {
    let mut replies = Vec::new();
    for _ in 0..2 {
        replies.extend([
            ("attr-head", ok(format!("{OLD_HEAD}\n").as_bytes())),
            ("diff-tree", ok(format!(
                ":000000 100644 {EMPTY_TREE_SHA1} {OLD_HEAD} A\0.gitattributes\0:000000 100644 {EMPTY_TREE_SHA1} {OLD_HEAD} A\0nested/.gitattributes\0:000000 100644 {EMPTY_TREE_SHA1} {NEW_HEAD} A\0other/.gitattributes\0",
            ).as_bytes())),
            ("cat-file", ok(b"# identical comment\n")),
            ("cat-file", ok(b"# different comment\n")),
            ("status", ok(b"")),
        ]);
    }
    let (exec, git, id, scope) = setup(replies);
    for _ in 0..2 {
        git.status(&id, &scope, RefreshTrigger::Manual)
            .await
            .unwrap();
    }
    let calls = exec.calls.lock().unwrap();
    let reads = calls
        .iter()
        .filter(|r| command(r).1 == "cat-file")
        .map(|r| (r.argv.last().unwrap().as_str(), r.git_snapshot.is_some()))
        .collect::<Vec<_>>();
    assert_eq!(
        reads,
        [
            (OLD_HEAD, true),
            (NEW_HEAD, true),
            (OLD_HEAD, true),
            (NEW_HEAD, true)
        ]
    );
}

#[tokio::test]
async fn rejects_unconditional_worktree_override_and_ambiguous_filter_subsections() {
    for keys in [
        b"core.worktree\0".as_slice(),
        b"filter.My=Filter.process\0",
        b"filter.My\nFilter.clean\0",
    ] {
        let (exec, git, id, scope) = setup([("config", ok(keys))]);
        assert!(matches!(
            git.status(&id, &scope, RefreshTrigger::Manual).await,
            Err(GitError::Unavailable(_))
        ));
        assert_eq!(exec.calls.lock().unwrap().len(), 10);
    }
}

#[test]
fn clean_filter_configuration_uses_effective_values_independently_of_other_properties() {
    let (all, active) = configured_filters(&ok(
        b"filter.disabled.clean\nconvert\0filter.disabled.clean\n\0filter.disabled.smudge\nkeep\0filter.process.process\nconvert\0filter.process.clean\0filter.clean.clean\nconvert\nwith arguments\0filter.clean.required\nfalse\0",
    ))
    .unwrap();
    assert_eq!(
        all,
        BTreeSet::from(["clean".into(), "disabled".into(), "process".into()])
    );
    assert_eq!(active, BTreeSet::from(["clean".into(), "process".into()]));
}

#[test]
fn round18_required_filters_are_active_without_helpers() {
    let (all, active) = configured_filters(&ok(
        b"filter.flag.required\0filter.numeric.required\n-1\0filter.override.required\nYES\0filter.override.required\nfalse\0filter.empty.required\n\0filter.zero.required\n0\0",
    ))
    .unwrap();
    assert_eq!(
        all,
        BTreeSet::from([
            "empty".into(),
            "flag".into(),
            "numeric".into(),
            "override".into(),
            "zero".into(),
        ])
    );
    assert_eq!(active, BTreeSet::from(["flag".into(), "numeric".into()]));
    for malformed in [b"maybe".as_slice(), b"\xff"] {
        let mut raw = b"filter.invalid.required\n".to_vec();
        raw.extend_from_slice(malformed);
        raw.push(0);
        assert!(matches!(
            configured_filters(&ok(&raw)),
            Err(GitError::Unavailable(_))
        ));
    }
}

#[tokio::test]
async fn output_cap_with_exit_one_is_only_accepted_after_intentional_stop() {
    for stopped_at_cap in [true, false] {
        let capped = ExecOutput {
            truncated: true,
            stopped_at_cap,
            ..output(1, b"? file\0", b"")
        };
        let (_, git, id, scope) = setup([("status", capped)]);
        let status = git.status(&id, &scope, RefreshTrigger::Manual).await;
        if stopped_at_cap {
            assert!(status.unwrap().status.truncated);
        } else {
            assert!(matches!(
                status,
                Err(GitError::CommandFailed { code: Some(1), .. })
            ));
        }
    }
    for stopped_at_cap in [true, false] {
        let capped = ExecOutput {
            truncated: true,
            stopped_at_cap,
            ..output(1, b"500\t40\tfile\n\ndiff --git a/file b/file\n", b"")
        };
        let (_, git, id, scope) = setup([
            ("status", ok(b"")),
            (
                "status",
                ok(format!("# branch.oid {OLD_HEAD}\0").as_bytes()),
            ),
            ("check-attr", diff_attributes("file", "unspecified")),
            ("diff", capped),
        ]);
        let diff = git.diff(&id, &scope, "file", DiffScope::Head).await;
        if stopped_at_cap {
            assert!(matches!(
                diff.unwrap().content,
                DiffContent::TooLarge {
                    stats: Some(DiffStats {
                        additions: 500,
                        deletions: 40,
                        ..
                    }),
                    ..
                }
            ));
        } else {
            assert!(matches!(
                diff,
                Err(GitError::CommandFailed { code: Some(1), .. })
            ));
        }
    }
}

#[tokio::test]
async fn diff_propagates_connection_loss_and_timeout() {
    for error in [ExecError::TimedOut, ExecError::Unreachable("lost".into())] {
        let (exec, git, id, scope) = setup([
            ("status", ok(b"")),
            (
                "status",
                ok(format!("# branch.oid {OLD_HEAD}\0").as_bytes()),
            ),
            ("check-attr", diff_attributes("file", "unspecified")),
        ]);
        exec.replies
            .lock()
            .unwrap()
            .push_back(("diff", Err(error.clone())));
        assert_eq!(
            git.diff(&id, &scope, "file", DiffScope::Head).await,
            Err(error.into())
        );
    }
}

#[tokio::test]
async fn a_tab_head_read_reports_an_unmerged_index_before_requesting_any_patch() {
    let (exec, git, id, scope) = setup([(
        "status",
        ok(b"u UU N... 100644 100644 100644 100644 a b c file\0"),
    )]);
    let result = git
        .diff(&id, &scope, "file", DiffScope::TabHead)
        .await
        .unwrap();
    assert_eq!(result.content, DiffContent::Conflicted);
    assert!(
        exec.calls
            .lock()
            .unwrap()
            .iter()
            .all(|r| command(r).1 != "diff")
    );
}

#[tokio::test]
async fn diff_rejects_a_different_snapshot_when_reading_omitted_context() {
    let patch = |new_oid: &str, at: u32| {
        ok(format!(
            "1\t1\tfile\n\ndiff --git a/file b/file\nindex {OLD_HEAD}..{new_oid} 100644\n--- a/file\n+++ b/file\n@@ -{at} +{at} @@\n-before\n+after\n"
        ).as_bytes())
    };
    let (exec, git, id, scope) = setup([
        ("status", ok(b"")),
        ("status", ok(b"")),
        ("check-attr", diff_attributes("file", "unspecified")),
        ("diff", patch(NEW_HEAD, 15)),
        ("diff", patch("cccccccccccccccccccccccccccccccccccccccc", 1)),
    ]);
    assert_eq!(
        git.diff(&id, &scope, "file", DiffScope::Staged).await,
        Err(GitError::Unavailable(
            "Git content changed while reading the diff.".into()
        ))
    );
    let calls = exec.calls.lock().unwrap();
    let diffs: Vec<_> = calls.iter().filter(|r| command(r).1 == "diff").collect();
    assert_eq!(diffs.len(), 2);
    for (diff, context) in diffs.iter().zip(["--unified=3", "--unified=1048576"]) {
        assert!(diff.argv.iter().any(|arg| arg == context));
        assert!(diff.argv.iter().any(|arg| arg == "--inter-hunk-context=0"));
    }
    assert!(exec.replies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_host_without_git_says_so_in_words() {
    let (_, git, id, scope) = setup([(
        "status",
        output(127, b"", b"env: 'git': No such file or directory\n"),
    )]);
    let status = git.status(&id, &scope, RefreshTrigger::Manual).await;
    let Err(error) = status else {
        panic!("status ran without git");
    };
    assert_eq!(error, GitError::NotInstalled);
    assert_eq!(
        error.to_string(),
        "Git isn't installed on this host. Install it, then retry"
    );
}

#[test]
fn a_failed_git_names_its_exit_status_as_a_number() {
    let failed = GitError::CommandFailed {
        code: Some(128),
        stderr: "fatal: bad object".into(),
    };
    assert_eq!(
        failed.to_string(),
        "git exited with status 128: fatal: bad object"
    );
    let stopped = GitError::CommandFailed {
        code: None,
        stderr: "killed".into(),
    };
    assert_eq!(
        stopped.to_string(),
        "git stopped without an exit status: killed"
    );
}

#[tokio::test]
async fn failed_diff_preserves_passive_command_bounds_and_policy() {
    let (exec, git, id, scope) = setup([
        ("status", ok(b"")),
        ("status", ok(b"")),
        ("check-attr", diff_attributes("file", "unspecified")),
        ("diff", output(128, b"", &vec![b'x'; MAX_STDERR_BYTES * 2])),
    ]);
    assert_eq!(
        git.diff(&id, &scope, "file", DiffScope::Head).await,
        Err(GitError::CommandFailed {
            code: Some(128),
            stderr: "x".repeat(MAX_STDERR_BYTES),
        })
    );
    let calls = exec.calls.lock().unwrap();
    let request = calls
        .iter()
        .find(|request| command(request).1 == "diff")
        .unwrap();
    assert_eq!(request.max_stderr, 4096);
    for arg in [
        "--no-optional-locks",
        "--no-pager",
        "core.fileMode=true",
        "credential.helper=",
        "diff.external=",
        "core.fsmonitor=false",
        "core.hooksPath=/dev/null",
        "core.attributesFile=/dev/null",
    ] {
        assert!(request.argv.iter().any(|word| word == arg), "{arg}");
    }
    assert!(
        request
            .argv
            .iter()
            .any(|word| word.starts_with("--attr-source="))
    );
    assert!(request.git_snapshot.is_some());
    for (name, value) in [
        ("GIT_OPTIONAL_LOCKS", "0"),
        ("GIT_NO_LAZY_FETCH", "1"),
        ("GIT_ALLOW_PROTOCOL", ""),
        ("GIT_TERMINAL_PROMPT", "0"),
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_SYSTEM", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_ATTR_NOSYSTEM", "1"),
    ] {
        assert!(
            request
                .env
                .iter()
                .any(|(key, val)| key == name && val == value),
            "{name}"
        );
    }
}

#[tokio::test]
async fn round14_check_attr_honors_host_policy_while_diff_stays_isolated() {
    let (exec, git, id, scope) = setup([
        ("excludes-config", ok(b"external-ignore\0")),
        ("attributes-config", ok(b"external-attributes\0")),
        ("attributes-system", ok(b"/etc/gitattributes\n")),
        ("config", ok(b"filter.opaque.clean\nconvert\0")),
        ("status", ok(b"")),
        ("status", ok(b"")),
        ("check-attr", ok(b"--git-path\0filter\0unspecified\0")),
        ("check-attr", diff_attributes("--git-path", "opaque")),
        ("diff-driver", ok(b"true\n")),
        ("diff", ok(b"")),
    ]);
    for path in ["/repo/external-attributes", "/etc/gitattributes"] {
        exec.external_attributes
            .lock()
            .unwrap()
            .insert(path.into(), Ok(b"* diff=opaque\n".to_vec()));
    }
    git.diff(&id, &scope, "--git-path", DiffScope::Unstaged)
        .await
        .unwrap();
    assert!(exec.replies.lock().unwrap().is_empty());
    let calls = exec.calls.lock().unwrap();
    let attribute_reads: Vec<_> = calls
        .iter()
        .filter(|request| command(request).1 == "check-attr")
        .collect();
    let [filter, diff_attr] = attribute_reads.as_slice() else {
        panic!("expected one filter lookup and one diff attribute lookup");
    };
    assert_eq!(filter.stdin.as_deref(), Some(b"--git-path\0".as_slice()));
    assert_eq!(
        calls
            .iter()
            .filter(|request| request
                .argv
                .last()
                .is_some_and(|arg| arg == "core.attributesFile"))
            .count(),
        1
    );
    let diff = calls
        .iter()
        .find(|request| command(request).1 == "diff")
        .unwrap();
    let status = calls
        .iter()
        .find(|request| command(request).1 == "status")
        .unwrap();
    assert!(
        status
            .git_snapshot
            .as_ref()
            .unwrap()
            .excludes_file_argument(&status.argv)
            .is_some()
    );
    for (request, isolated) in [
        (*filter, false),
        (*diff_attr, false),
        (diff, true),
        (status, true),
    ] {
        let snapshot = request.git_snapshot.as_ref().unwrap();
        assert!(snapshot.attributes_file_argument(&request.argv).is_some());
        for arg in [
            "core.hooksPath=/dev/null",
            "filter.opaque.clean=",
            "--no-optional-locks",
            "diff.external=",
            "credential.helper=",
        ] {
            assert!(request.argv.iter().any(|actual| actual == arg));
        }
        for expected in ["/repo/external-attributes", "/etc/gitattributes"] {
            assert!(request.pins.iter().any(|pin| matches!(
                pin,
                PathPin::FileSnapshot { path, .. } if path == expected
            )));
        }
        assert_eq!(
            request
                .argv
                .iter()
                .filter(|arg| arg.starts_with("core.attributesFile="))
                .count(),
            1
        );
        for name in [
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_ATTR_NOSYSTEM",
        ] {
            assert_eq!(request.env.iter().any(|(key, _)| key == name), isolated);
        }
    }
}

#[tokio::test]
async fn round14_check_attr_inspects_default_xdg_paths_on_supported_git_versions() {
    for (global, path) in [
        (
            ok(b"/custom/git/config\n/home/test/.gitconfig\n"),
            "/custom/git/attributes",
        ),
        (
            output(129, b"", b"usage: git var"),
            "/home/test/.config/git/attributes",
        ),
    ] {
        let (exec, git, id, scope) = setup([
            ("excludes-config", ok(b"\0")),
            ("var", global),
            ("attributes-system", ok(b"/etc/gitattributes\n")),
            ("status", ok(b"")),
            ("status", ok(b"")),
            ("check-attr", diff_attributes("file", "unset")),
            (
                "diff",
                ok(b"-\t-\tfile\n\ndiff --git a/file b/file\nBinary files a/file and b/file differ\n"),
            ),
        ]);
        exec.external_attributes
            .lock()
            .unwrap()
            .insert(path.into(), Ok(b"* -diff\n".to_vec()));
        let file = git
            .diff(&id, &scope, "file", DiffScope::Staged)
            .await
            .unwrap();
        assert!(matches!(file.content, DiffContent::Binary { .. }));
        let calls = exec.calls.lock().unwrap();
        let request = calls
            .iter()
            .find(|request| command(request).1 == "check-attr")
            .unwrap();
        assert!(request.pins.iter().any(|pin| matches!(
            pin, PathPin::FileSnapshot { path: actual, .. } if actual == path
        )));
    }
}

#[tokio::test]
async fn round15_only_null_policy_devices_skip_file_inspection() {
    for (family, root, configured, inspected, disabled) in [
        (OsFamily::Posix, "/repo", "/dev/null", "/dev/null", true),
        (OsFamily::Posix, "/repo", "/dev/zero", "/dev/zero", false),
        (OsFamily::Windows, "C:/repo", "NUL", r"C:\repo/NUL", true),
        (OsFamily::Windows, "C:/repo", "nul", r"C:\repo/nul", true),
        (OsFamily::Windows, "C:/repo", r"\\.\NUL", "//./NUL", true),
        (OsFamily::Windows, "C:/repo", "//./NUL", "//./NUL", true),
        (
            OsFamily::Windows,
            "C:/repo",
            "device",
            r"C:\repo/device",
            false,
        ),
    ] {
        let (exec, git, id, mut scope) = setup([
            ("attributes-config", ok(format!("{configured}\0").as_bytes())),
            ("status", ok(b"")),
            ("status", ok(b"")),
            ("check-attr", diff_attributes("file", "unspecified")),
            ("diff", ok(b"1\t1\tfile\n\ndiff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -1 +1 @@\n-before\n+after\n")),
        ]);
        scope.root = HostPath::parse(family, root).unwrap();
        exec.external_attributes.lock().unwrap().insert(
            inspected.into(),
            Err(ExecError::ScopeChanged("special file".into())),
        );
        let result = git.diff(&id, &scope, "file", DiffScope::Staged).await;
        if disabled {
            let diff = result.unwrap_or_else(|error| panic!("{configured}: {error:?}"));
            assert!(matches!(diff.content, DiffContent::Patch { .. }));
            let calls = exec.calls.lock().unwrap();
            let attrs = calls
                .iter()
                .find(|call| command(call).1 == "check-attr")
                .unwrap();
            let null = if family == OsFamily::Windows {
                "NUL"
            } else {
                "/dev/null"
            };
            assert!(attrs.argv.contains(&format!("core.attributesFile={null}")));
        } else {
            assert!(
                matches!(result, Err(GitError::Unavailable(_))),
                "{configured}: {result:?}"
            );
        }
    }
}

#[tokio::test]
async fn round15_unset_sentinel_defers_to_isolated_diff_or_verifies_external_rules() {
    for (path, external, isolated, binary_config, expected_binary) in [
        ("literal.dat", None, None, false, Some(false)),
        ("negative.dat", None, None, false, Some(true)),
        (
            "literal.dat",
            Some("* diff=unset\n"),
            Some("unset"),
            false,
            Some(false),
        ),
        (
            "negative.dat",
            Some("* -diff\n"),
            Some("unspecified"),
            false,
            Some(true),
        ),
        (
            "literal.dat",
            Some("* diff=unset\n"),
            Some("unspecified"),
            false,
            None,
        ),
        (
            "literal.dat",
            Some("* diff=unset\n"),
            None,
            true,
            Some(true),
        ),
    ] {
        let mut replies = vec![
            ("attributes-system", ok(b"/etc/gitattributes\n")),
            ("status", ok(b"")),
            ("status", ok(b"")),
            ("check-attr", diff_attributes(path, "unset")),
            (
                "config",
                ok(format!("diff.unset.binary\n{binary_config}\0").as_bytes()),
            ),
        ];
        if let Some(value) = isolated {
            replies.push((
                "check-attr",
                ok(format!("{path}\0diff\0{value}\0").as_bytes()),
            ));
        }
        if expected_binary.is_some() {
            let output = if path == "negative.dat" && external.is_none() {
                format!(
                    "-\t-\t{path}\n\ndiff --git a/{path} b/{path}\nBinary files a/{path} and b/{path} differ\n"
                )
            } else {
                format!(
                    "1\t1\t{path}\n\ndiff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -1 +1 @@\n-before\n+after\n"
                )
            };
            replies.push(("diff", ok(output.as_bytes())));
        }
        let (exec, git, id, scope) = setup(replies);
        if let Some(rule) = external {
            exec.external_attributes
                .lock()
                .unwrap()
                .insert("/etc/gitattributes".into(), Ok(rule.as_bytes().to_vec()));
        }
        let result = git.diff(&id, &scope, path, DiffScope::Staged).await;
        match expected_binary {
            Some(true) => assert!(matches!(
                result.unwrap().content,
                DiffContent::Binary { .. }
            )),
            Some(false) => assert!(matches!(result.unwrap().content, DiffContent::Patch { .. })),
            None => assert!(matches!(result, Err(GitError::Unavailable(_)))),
        }
        assert!(exec.replies.lock().unwrap().is_empty());
        let calls = exec.calls.lock().unwrap();
        assert_eq!(
            calls
                .iter()
                .any(|call| call.argv.iter().any(|arg| arg == "diff.unset.binary=true")),
            binary_config
        );
    }
}

#[tokio::test]
async fn round14_uninspectable_external_attributes_fail_closed() {
    let (exec, git, id, scope) = setup([
        ("attributes-config", ok(b"external-attributes\0")),
        ("attributes-system", ok(b"/etc/gitattributes\n")),
        ("status", ok(b"")),
        ("status", ok(b"")),
        ("check-attr", diff_attributes("file", "unspecified")),
        ("diff", ok(b"")),
    ]);
    exec.external_attributes.lock().unwrap().insert(
        "/repo/external-attributes".into(),
        Err(ExecError::ScopeChanged("symlink or unreadable file".into())),
    );
    assert!(matches!(
        git.diff(&id, &scope, "file", DiffScope::Staged).await,
        Err(GitError::Unavailable(_))
    ));
    assert!(
        exec.calls
            .lock()
            .unwrap()
            .iter()
            .all(|call| command(call).1 != "diff")
    );
}

#[tokio::test]
async fn round16_system_attributes_gate_status_before_git_can_use_conversion() {
    for rules in [
        None,
        Some("file text\n"),
        Some("file -text\n"),
        Some("file text=auto\n"),
        Some("file -crlf\n"),
        Some("file -ident\n"),
        Some("file eol=lf\n"),
        Some("file working-tree-encoding=UTF-16\n"),
        Some("file filter=probe\n"),
        Some("[attr]custom diff=opaque\n"),
        Some("file binary\n"),
    ] {
        let (exec, git, id, scope) = setup([
            ("attributes-system", ok(b"/etc/gitattributes\n")),
            ("status", ok(b"")),
        ]);
        if let Some(rules) = rules {
            exec.external_attributes
                .lock()
                .unwrap()
                .insert("/etc/gitattributes".into(), Ok(rules.as_bytes().to_vec()));
        }
        let result = git.status(&id, &scope, RefreshTrigger::Manual).await;
        let calls = exec.calls.lock().unwrap();
        let status = calls.iter().find(|request| command(request).1 == "status");
        if rules.is_some() {
            assert!(matches!(result, Err(GitError::Unavailable(_))), "{rules:?}");
            assert!(status.is_none());
        } else {
            result.unwrap();
            assert!(status.unwrap().pins.contains(&PathPin::Absent {
                path: "/etc/gitattributes".into(),
            }));
        }
    }
}

#[tokio::test]
async fn round17_snapshots_use_effective_builtin_conversion_config() {
    let (exec, git, id, scope) = setup([("status", ok(b""))]);
    *exec.conversion_config.lock().unwrap() = Some(ok(b"core.autocrlf\0core.eol\nNATIVE\0core.checkroundtripencoding\nSHIFT-JIS\0core.autocrlf\nOFF\0core.eol\nCrLf\0core.checkroundtripencoding\nUTF-16, SHIFT-JIS\0"));
    git.status(&id, &scope, RefreshTrigger::Manual)
        .await
        .unwrap();
    let calls = exec.calls.lock().unwrap();
    let status = calls
        .iter()
        .find(|call| command(call).1 == "status")
        .unwrap();
    assert!(status.git_snapshot.is_some());
    for (key, expected) in [
        ("core.autocrlf=", "core.autocrlf=false"),
        ("core.eol=", "core.eol=crlf"),
        (
            "core.checkRoundtripEncoding=",
            "core.checkRoundtripEncoding=UTF-16,SHIFT-JIS",
        ),
    ] {
        assert!(
            status
                .argv
                .iter()
                .filter(|arg| arg.starts_with(key))
                .eq([expected])
        );
    }
}

#[test]
fn round18_conversion_config_canonicalizes_git_values() {
    for (raw, expected) in [
        ("core.autocrlf", "core.autocrlf=true"),
        ("core.autocrlf\n", "core.autocrlf=false"),
        ("core.autocrlf\n2", "core.autocrlf=true"),
        ("core.autocrlf\n-1", "core.autocrlf=true"),
        ("core.autocrlf\n+0", "core.autocrlf=false"),
        ("core.autocrlf\nInPuT", "core.autocrlf=input"),
    ] {
        let config = ConversionConfig::parse(&ok(format!("{raw}\0").as_bytes())).unwrap();
        assert!(config.args().eq(["-c", expected]), "{raw:?}");
    }
    for (value, expected) in [
        ("", ""),
        (",", ""),
        ("\t", ""),
        ("   \t  ", ""),
        ("UTF-8\tSHIFT-JIS", "UTF-8,SHIFT-JIS"),
        ("UTF-16\n, UTF-8", "UTF-16,UTF-8"),
        ("UTF-8\u{000c}SHIFT-JIS", "UTF-8,SHIFT-JIS"),
    ] {
        let raw = format!("core.checkroundtripencoding\n{value}\0");
        let config = ConversionConfig::parse(&ok(raw.as_bytes())).unwrap();
        assert!(
            config.args().eq([
                "-c".into(),
                format!("core.checkRoundtripEncoding={expected}")
            ]),
            "{value:?}"
        );
    }
}

#[tokio::test]
async fn round17_invalid_builtin_conversion_config_refuses_status() {
    for config in [
        ok(b"core.autocrlf\nmaybe\0"),
        ok(b"core.eol\r\0"),
        ok(b"core.eol\0"),
        ok(b"core.eol\ncr\0"),
        ok(b"core.checkroundtripencoding\0"),
        ok(b"core.checkroundtripencoding\nUTF-16\x1fUTF-8\0"),
        ok("core.checkroundtripencoding\nUTF-16\u{00a0}UTF-8\0".as_bytes()),
        ok(b"core.autocrlf\ntrue"),
        output(0, b"core.autocrlf\ntrue\0", b"warning"),
        output(2, b"", b""),
        output(1, b"core.eol\nlf\0", b""),
        ExecOutput {
            truncated: true,
            ..ok(b"core.eol\nlf\0")
        },
    ] {
        let (exec, git, id, scope) = setup([("status", ok(b""))]);
        *exec.conversion_config.lock().unwrap() = Some(config);
        let status = git.status(&id, &scope, RefreshTrigger::Manual).await;
        assert!(
            matches!(status, Err(GitError::Unavailable(_))),
            "{status:?}"
        );
        assert!(
            exec.calls
                .lock()
                .unwrap()
                .iter()
                .all(|call| command(call).1 != "status")
        );
    }
}

#[tokio::test]
async fn round17_status_checks_clean_filter_on_unchanged_index_paths() {
    let (exec, git, id, scope) = setup([
        ("config", ok(b"filter.upper.clean\nconvert\0")),
        ("status", ok(b"")),
        ("ls-files", ok(b"norm.txt\0norm.txt\0")),
        ("check-attr", ok(b"norm.txt\0filter\0upper\0")),
    ]);
    let status = git.status(&id, &scope, RefreshTrigger::Manual).await;
    assert!(
        matches!(status, Err(GitError::Unavailable(message)) if message.contains("clean filters"))
    );
    assert!(exec.replies.lock().unwrap().is_empty());
}

#[tokio::test]
async fn round17_status_refuses_an_incomplete_tracked_path_list_with_active_filters() {
    for files in [
        ok(b"norm.txt"),
        ok(b"norm.txt\0\0"),
        ok(b"\xff\0"),
        output(0, b"", b"warning"),
        output(1, b"", b""),
        ExecOutput {
            truncated: true,
            ..ok(b"norm.txt\0")
        },
    ] {
        let (_, git, id, scope) = setup([
            ("config", ok(b"filter.upper.clean\nconvert\0")),
            ("status", ok(b"")),
            ("ls-files", files),
        ]);
        let status = git.status(&id, &scope, RefreshTrigger::Manual).await;
        assert!(
            matches!(status, Err(GitError::Unavailable(message)) if message.contains("clean filters"))
        );
    }
}

#[tokio::test]
async fn round17_git_241_keeps_system_attributes_enabled_for_status_and_diff() {
    let usage = || output(129, b"", b"usage: git var");
    for (global, system, isolate) in [
        (None, usage(), false),
        (Some(usage()), usage(), false),
        (Some(usage()), ok(b"/etc/gitattributes\n"), true),
        (None, output(1, b"", b""), true),
    ] {
        for diff in [false, true] {
            let mut replies = Vec::new();
            if let Some(global) = &global {
                replies.push(("var", global.clone()));
            }
            replies.extend([("attributes-system", system.clone()), ("status", ok(b""))]);
            if diff {
                replies.extend([
                    ("status", ok(b"")),
                    ("check-attr", diff_attributes("norm.txt", "unspecified")),
                    ("diff", ok(b"")),
                ]);
                if !isolate {
                    replies.push(("check-attr", diff_attributes("norm.txt", "unspecified")));
                }
            }
            let (exec, git, id, scope) = setup(replies);
            if !isolate {
                *exec.git_version.lock().unwrap() = Ok(ok(b"git version 2.41.0\n"));
            }
            exec.external_attributes.lock().unwrap().insert(
                "/etc/gitattributes".into(),
                Ok(b"# non-converting\n".to_vec()),
            );
            if diff {
                git.diff(&id, &scope, "norm.txt", DiffScope::Head)
                    .await
                    .unwrap();
            } else {
                git.status(&id, &scope, RefreshTrigger::Manual)
                    .await
                    .unwrap();
            }
            assert!(exec.replies.lock().unwrap().is_empty());
            for request in exec.calls.lock().unwrap().iter() {
                let name = command(request).1;
                if matches!(name, "status" | "diff" | "check-attr") {
                    if !isolate {
                        assert!(request.pins.iter().any(|pin| matches!(pin, PathPin::FileSnapshot { path, .. } if path == "/etc/gitattributes")));
                        assert!(request.pins.contains(&PathPin::Absent {
                            path: "/usr/etc/gitattributes".into()
                        }));
                    }
                    assert_eq!(
                        request.env.iter().find_map(|(key, value)| {
                            (key == "GIT_ATTR_NOSYSTEM").then_some(value.as_str())
                        }),
                        (isolate && name != "check-attr").then_some("1"),
                        "{:?}",
                        request.argv
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn git_241_rejects_ambiguous_binary_sentinel_drivers_before_diff() {
    for driver in ["set", "unspecified"] {
        let (exec, git, id, scope) = setup([
            ("attributes-system", output(129, b"", b"usage: git var")),
            ("status", ok(b"")),
            ("status", ok(b"")),
            ("check-attr", diff_attributes("x.dat", driver)),
            (
                "config",
                ok(format!("diff.{driver}.binary\ntrue\0").as_bytes()),
            ),
            ("diff", ok(b"")),
            ("check-attr", diff_attributes("x.dat", driver)),
        ]);
        *exec.git_version.lock().unwrap() = Ok(ok(b"git version 2.41.0\n"));
        let result = git.diff(&id, &scope, "x.dat", DiffScope::Head).await;
        assert!(
            matches!(result, Err(GitError::Unavailable(_))),
            "{driver}: {result:?}"
        );
        assert!(
            exec.calls
                .lock()
                .unwrap()
                .iter()
                .all(|call| command(call).1 != "diff")
        );
    }
}

#[tokio::test]
async fn git_241_defers_pinned_unset_to_git_with_tristate_drivers() {
    let (exec, git, id, scope) = setup([
        ("attributes-system", output(129, b"", b"usage: git var")),
        ("status", ok(b"")),
        ("status", ok(b"")),
        ("check-attr", diff_attributes("x.dat", "unset")),
        ("config", ok(b"diff.unused.binary\ntrue\0diff.unused.binary\nauto\0diff.unset.binary\nauto\0diff.unset.binary\nfalse\0")),
        ("check-attr",ok(b"x.dat\0diff\0unset\0")),
        ("diff", ok(b"1\t1\tx.dat\n\ndiff --git a/x.dat b/x.dat\n--- a/x.dat\n+++ b/x.dat\n@@ -1 +1 @@\n-before\n+after\n")),
        ("check-attr", diff_attributes("x.dat", "unset")),
    ]);
    *exec.git_version.lock().unwrap() = Ok(ok(b"git version 2.41.0\n"));
    let diff = git
        .diff(&id, &scope, "x.dat", DiffScope::Head)
        .await
        .unwrap();
    assert!(
        matches!(diff.content, DiffContent::Patch { .. }),
        "{diff:?}"
    );
    assert!(exec.replies.lock().unwrap().is_empty());
    let calls = exec.calls.lock().unwrap();
    assert!(calls.iter().any(|r| {
        command(r).1 == "check-attr"
            && r.env
                .iter()
                .any(|(k, v)| k == "GIT_ATTR_NOSYSTEM" && v == "1")
    }));
    let request = calls.iter().find(|call| command(call).1 == "diff").unwrap();
    assert!(
        request
            .argv
            .iter()
            .any(|arg| arg == "diff.unused.binary=auto")
    );
    assert!(
        request
            .argv
            .iter()
            .any(|arg| arg == "diff.unset.binary=false")
    );
}

#[tokio::test]
async fn git_241_rejects_a_system_driver_change_during_diff() {
    let (exec, git, id, scope) = setup([
        ("attributes-system", output(129, b"", b"usage: git var")),
        ("status", ok(b"")),
        ("status", ok(b"")),
        ("check-attr", diff_attributes("x.dat", "original")),
        (
            "config",
            ok(b"diff.original.binary\ntrue\0diff.opaque.binary\nfalse\0diff.opaque.binary\ntrue\0diff.text.binary\nfalse\0"),
        ),
        ("diff", ok(b"")),
        ("check-attr", diff_attributes("x.dat", "opaque")),
    ]);
    let result = git.diff(&id, &scope, "x.dat", DiffScope::Head).await;
    assert!(
        matches!(result, Err(GitError::Unavailable(ref message)) if message == "Git system attributes changed during comparison"),
        "{result:?}"
    );
    assert!(exec.replies.lock().unwrap().is_empty());
    let calls = exec.calls.lock().unwrap();
    let diff = calls
        .iter()
        .find(|request| command(request).1 == "diff")
        .unwrap();
    for setting in [
        "diff.original.binary=true",
        "diff.opaque.binary=true",
        "diff.text.binary=false",
    ] {
        assert!(
            diff.argv.windows(2).any(|pair| pair == ["-c", setting]),
            "{setting}"
        );
    }
    assert!(
        !diff
            .argv
            .iter()
            .any(|arg| arg == "diff.opaque.binary=false")
    );
}

#[tokio::test]
async fn git_241_rejects_an_unverifiable_exec_path() {
    for exec_path in [
        output(1, b"", b""),
        output(0, b"/usr/libexec/git-core\n", b"unexpected diagnostic"),
        ok(b"relative/libexec/git-core\n"),
        ok(b"/first/libexec/git-core\n/second/libexec/git-core\n"),
        ExecOutput {
            truncated: true,
            ..ok(b"/usr/libexec/git-core\n")
        },
    ] {
        let (exec, git, id, scope) = setup([
            ("attributes-system", output(129, b"", b"usage: git var")),
            ("--exec-path", exec_path),
        ]);
        assert!(matches!(
            git.status(&id, &scope, RefreshTrigger::Manual).await,
            Err(GitError::Unavailable(_))
        ));
        assert!(exec.replies.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn malformed_system_attributes_probe_fails_closed() {
    for system in [
        output(129, b"/etc/gitattributes\n", b"usage: git var"),
        ExecOutput {
            truncated: true,
            ..output(129, b"", b"usage: git var")
        },
    ] {
        let (_, git, id, scope) = setup([("attributes-system", system)]);
        assert!(matches!(
            git.status(&id, &scope, RefreshTrigger::Manual).await,
            Err(GitError::Unavailable(_))
        ));
    }
}

#[tokio::test]
async fn round14_sentinel_binary_config_respects_precedence_and_external_rules() {
    for driver in ["unspecified", "set"] {
        let key = format!("diff.{driver}.binary");
        let rule = format!("* diff={driver}\n");
        for (bytes, effective, reject) in [
            (None, true, false),
            (Some(b"* unrelated\n".as_slice()), true, false),
            (Some(rule.as_bytes()), true, true),
            (Some(b"[attr]opaque -diff\n".as_slice()), true, true),
            (Some(rule.as_bytes()), false, false),
        ] {
            let records = format!("{key}\n{}\0{key}\n{effective}\0", !effective);
            let (exec, git, id, scope) = setup([
                ("attributes-system", ok(b"/etc/gitattributes\n")),
                ("status", ok(b"")),
                ("status", ok(b"")),
                ("check-attr", diff_attributes("file", driver)),
                ("config", ok(records.as_bytes())),
                ("diff", ok(b"1\t1\tfile\n\ndiff --git a/file b/file\n--- a/file\n+++ b/file\n@@ -1 +1 @@\n-before\n+after\n")),
            ]);
            if let Some(bytes) = bytes {
                exec.external_attributes
                    .lock()
                    .unwrap()
                    .insert("/etc/gitattributes".into(), Ok(bytes.to_vec()));
            }
            let result = git.diff(&id, &scope, "file", DiffScope::Staged).await;
            if reject {
                assert!(
                    matches!(result, Err(GitError::Unavailable(_))),
                    "{driver}: {result:?}"
                );
                assert!(
                    exec.calls
                        .lock()
                        .unwrap()
                        .iter()
                        .all(|call| command(call).1 != "diff")
                );
            } else {
                let file = result.unwrap();
                assert!(
                    matches!(file.content, DiffContent::Patch { .. }),
                    "{file:?}"
                );
                let calls = exec.calls.lock().unwrap();
                let request = calls
                    .iter()
                    .find(|request| command(request).1 == "diff")
                    .unwrap();
                assert_eq!(
                    request.argv.iter().any(|arg| arg == &format!("{key}=true")),
                    effective
                );
            }
        }
    }
}

#[tokio::test]
async fn round14_sentinel_binary_config_rejects_malformed_results() {
    for config in [
        output(128, b"", b"invalid boolean"),
        output(1, b"", b"warning"),
        output(1, b"diff.set.binary\ntrue\0", b""),
        ok(b""),
        ok(b"diff.set.binary\ntrue"),
        ok(b"diff.set.binary\0"),
        ok(b"diff.set.binary\ninvalid\0"),
        ok(b"diff.other.binary\ntrue\0"),
        ExecOutput {
            truncated: true,
            ..ok(b"diff.set.binary\ntrue\0")
        },
    ] {
        let (exec, git, id, scope) = setup([
            ("status", ok(b"")),
            ("status", ok(b"")),
            ("check-attr", diff_attributes("file", "set")),
            ("config", config),
        ]);
        assert!(matches!(
            git.diff(&id, &scope, "file", DiffScope::Staged).await,
            Err(GitError::Unavailable(_))
        ));
        assert!(exec.replies.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn diff_attribute_query_has_room_to_echo_long_paths() {
    let path = format!("{}file", "directory-with-a-long-name/".repeat(115));
    let attributes = diff_attributes(&path, "unspecified");
    let response_size = attributes.stdout.len();
    let (exec, git, id, scope) = setup([
        ("status", ok(b"")),
        ("status", ok(b"")),
        ("check-attr", attributes),
        ("diff", ok(b"")),
    ]);
    git.diff(&id, &scope, &path, DiffScope::Staged)
        .await
        .unwrap();
    let calls = exec.calls.lock().unwrap();
    let request = calls
        .iter()
        .find(|request| command(request).1 == "check-attr")
        .unwrap();
    assert!(request.max_output >= response_size);
}

#[tokio::test]
async fn diff_rejects_unverified_binary_driver_policy_before_reading_patch() {
    for (attributes, driver_read) in [
        (diff_attributes("file", "opaque=other"), None),
        (diff_attributes("other", "opaque"), None),
        (
            ExecOutput {
                stderr: b"attribute warning".to_vec(),
                ..diff_attributes("file", "opaque")
            },
            None,
        ),
        (
            ExecOutput {
                truncated: true,
                ..diff_attributes("file", "opaque")
            },
            None,
        ),
        (
            diff_attributes("file", "opaque"),
            Some(output(0, b"true\n", b"config warning")),
        ),
        (
            diff_attributes("file", "opaque"),
            Some(output(128, b"", b"invalid boolean")),
        ),
        (
            diff_attributes("file", "opaque"),
            Some(ExecOutput {
                truncated: true,
                ..ok(b"true\n")
            }),
        ),
    ] {
        let (exec, git, id, scope) = setup(
            [
                ("status", ok(b"")),
                ("status", ok(b"")),
                ("check-attr", attributes),
            ]
            .into_iter()
            .chain(driver_read.map(|reply| ("diff-driver", reply))),
        );
        assert!(matches!(
            git.diff(&id, &scope, "file", DiffScope::Staged).await,
            Err(GitError::Unavailable(_))
        ));
        assert!(exec.replies.lock().unwrap().is_empty());
        assert!(
            exec.calls
                .lock()
                .unwrap()
                .iter()
                .all(|request| command(request).1 != "diff")
        );
    }
}

#[tokio::test]
async fn git_241_can_discover_default_ignore_without_the_global_config_var() {
    let (exec, git, id, scope) = setup([
        ("var", output(129, b"", b"usage: git var (-l | <variable>)")),
        ("status", ok(b"")),
    ]);
    assert!(
        git.status(&id, &scope, RefreshTrigger::Manual)
            .await
            .is_ok()
    );
    let calls = exec.calls.lock().unwrap();
    let status = calls
        .iter()
        .find(|request| command(request).1 == "status")
        .unwrap();
    assert_eq!(
        status.git_snapshot.as_ref().unwrap().excludes_file,
        Some(PathPin::Absent {
            path: "/home/test/.config/git/ignore".into(),
        })
    );
    assert_eq!(
        status.git_snapshot.as_ref().unwrap().attributes_file,
        Some(PathPin::Absent {
            path: "/home/test/.config/git/attributes".into(),
        })
    );
    assert_eq!(
        calls
            .iter()
            .filter(|request| request
                .argv
                .last()
                .is_some_and(|arg| arg == "GIT_CONFIG_GLOBAL"))
            .count(),
        1
    );
}

#[tokio::test]
async fn index_commands_send_one_literal_nul_selection_and_never_enable_hooks() {
    let path = "- literal\n'; other";
    let branch = ok(format!("# branch.oid {OLD_HEAD}\0").as_bytes());
    let (exec, git, id, scope) = setup([
        ("status", branch.clone()),
        ("status", ok(b"")),
        ("update-index", ok(b"")),
        ("status", branch),
        ("status", ok(b"")),
        ("rev-parse", oid(OLD_HEAD)),
        ("update-index", ok(b"")),
    ]);
    let paths = [path.to_owned(), path.to_owned()];
    git.stage(&id, &scope, &paths).await.unwrap();
    git.unstage(&id, &scope, &paths).await.unwrap();
    let calls = exec.calls.lock().unwrap();
    let writes: Vec<_> = calls
        .iter()
        .filter(|request| command(request).1 == "update-index")
        .collect();
    let [stage, unstage] = writes.as_slice() else {
        panic!("expected exactly two index writes");
    };
    assert!(
        stage
            .argv
            .ends_with(&["--add".into(), "-z".into(), "--stdin".into()])
    );
    assert_eq!(stage.stdin.as_deref(), Some(format!("{path}\0").as_bytes()));
    assert!(stage.git_index_transaction.is_none());
    assert!(
        unstage
            .argv
            .ends_with(&["-z".into(), "--index-info".into()])
    );
    assert_eq!(
        unstage.stdin.as_deref(),
        Some(format!("0 {}\t{path}\0", "0".repeat(40)).as_bytes())
    );
    assert_eq!(
        unstage.git_index_transaction.as_ref(),
        Some(&GitIndexTransaction {
            reviewed_index: None,
            git_dir: "/repo/.git".into(),
            common_dir: "/repo/.git".into(),
            symbolic_ref: Some("refs/heads/main".into()),
            selection: None,
        })
    );
    for request in writes {
        assert!(request.atomic_stdin);
        assert_eq!(request.stdout_limit, OutputLimit::Drain);
        assert!(request.argv.contains(&"core.hooksPath=/dev/null".into()));
        assert!(
            request
                .env
                .contains(&("GIT_LITERAL_PATHSPECS".into(), "1".into()))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn offline_refresh_is_dropped_before_reconnect_inside_debounce() {
    let (exec, git, id, mut scope) =
        setup([("status", ok(b"? before\0")), ("status", ok(b"? after\0"))]);
    scope.host = HostRef::Saved(tauminus_domain::HostId::parse("saved").unwrap());
    git.status(&id, &scope, RefreshTrigger::Manual)
        .await
        .unwrap();
    exec.online.store(false, Ordering::SeqCst);
    let stale = git
        .status(&id, &scope, RefreshTrigger::EditorSaved)
        .await
        .unwrap();
    assert!(stale.stale);
    assert_eq!(stale.status.entries[0].path, "before");
    tokio::time::advance(Duration::from_millis(100)).await;
    exec.online.store(true, Ordering::SeqCst);
    tokio::time::advance(Duration::from_millis(1_000)).await;
    assert_eq!(exec.calls.lock().unwrap().len(), 13);
    let fresh = git
        .status(&id, &scope, RefreshTrigger::AgentTurnEnded)
        .await
        .unwrap();
    assert!(!fresh.stale);
    assert_eq!(fresh.status.entries[0].path, "after");
    assert_eq!(exec.calls.lock().unwrap().len(), 26);
}

#[tokio::test(start_paused = true)]
async fn unresolved_write_fences_stage_and_commit_until_the_peer_closes() {
    let (exec, git, id, mut scope) = setup([]);
    scope.host = HostRef::Saved(tauminus_domain::HostId::parse("saved").unwrap());
    exec.replies.lock().unwrap().extend([
        ("status", Ok(ok(b"? file\0"))),
        ("status", Ok(ok(b"? file\0"))),
        (
            "update-index",
            Err(ExecError::Unresolved("peer did not close".into())),
        ),
        ("status", Ok(ok(b"? file\0"))),
        ("status", Ok(ok(b"? file\0"))),
        ("update-index", Ok(ok(b""))),
    ]);
    let files = ["file".into()];
    assert!(matches!(
        git.stage(&id, &scope, &files).await,
        Err(GitError::Unavailable(_))
    ));
    git.forget(&id);
    let alias = ProjectId::parse("alias").unwrap();
    assert!(matches!(
        git.stage(&alias, &scope, &files).await,
        Err(GitError::Unavailable(_))
    ));
    assert!(matches!(
        git.commit(&id, &scope, "message").await,
        Err(GitError::Unavailable(_))
    ));
    exec.resolved.send_replace(true);
    git.stage(&id, &scope, &files).await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn retired_project_cannot_dispatch_after_preflight() {
    let (exec, git, id, scope) = setup([
        ("status", ok(b"? file\0")),
        ("status", ok(b"? file\0")),
        ("update-index", ok(b"")),
    ]);
    exec.hold_status.store(true, Ordering::SeqCst);
    let git = Arc::new(git);
    let write = {
        let (git, id, scope) = (git.clone(), id.clone(), scope.clone());
        tokio::spawn(async move { git.stage(&id, &scope, &["file".into()]).await })
    };
    exec.status_started.notified().await;
    git.forget(&id);
    exec.release_status.notify_one();
    assert!(matches!(
        write.await.unwrap(),
        Err(GitError::Unavailable(_))
    ));
    assert!(
        !exec
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|r| command(r).1 == "update-index")
    );
}

#[tokio::test(start_paused = true)]
async fn scope_persistence_waits_for_retired_preflight_and_blocks_new_dispatch() {
    let (exec, git, id, scope) = setup([("status", ok(b"? file\0"))]);
    let state = git.project(&id, &scope).unwrap();
    let mut retired = state.retired.subscribe();
    exec.hold_status.store(true, Ordering::SeqCst);
    let git = Arc::new(git);
    let write = {
        let (git, id, scope) = (git.clone(), id.clone(), scope.clone());
        tokio::spawn(async move { git.stage(&id, &scope, &["file".into()]).await })
    };
    exec.status_started.notified().await;
    let persistence = {
        let (git, id) = (git.clone(), id.clone());
        tokio::spawn(async move {
            {
                let _fence = git.fence(&[id]).await;
                true
            }
        })
    };
    retired.wait_for(|value| *value).await.unwrap();
    assert!(!persistence.is_finished());
    assert!(matches!(
        git.stage(&id, &scope, &["file".into()]).await,
        Err(GitError::Unavailable(_))
    ));
    exec.release_status.notify_one();
    assert!(matches!(
        write.await.unwrap(),
        Err(GitError::Unavailable(_))
    ));
    assert!(persistence.await.unwrap());
    assert_eq!(exec.calls.lock().unwrap().len(), 12);
}

#[tokio::test(start_paused = true)]
async fn newer_offline_observation_fences_refresh_publication() {
    let (exec, git, id, mut scope) = setup([
        ("status", ok(b"? v1\0")),
        ("status", ok(b"? v2\0")),
        ("status", ok(b"? v3\0")),
    ]);
    scope.host = HostRef::Saved(tauminus_domain::HostId::parse("saved").unwrap());
    git.status(&id, &scope, RefreshTrigger::Manual)
        .await
        .unwrap();
    exec.hold_status.store(true, Ordering::SeqCst);
    let git = Arc::new(git);
    let in_flight = {
        let (git, id, scope) = (git.clone(), id.clone(), scope.clone());
        tokio::spawn(async move {
            git.status(&id, &scope, RefreshTrigger::Manual)
                .await
                .unwrap()
        })
    };
    exec.status_started.notified().await;
    exec.online.store(false, Ordering::SeqCst);
    let offline = git
        .status(&id, &scope, RefreshTrigger::EditorSaved)
        .await
        .unwrap();
    exec.release_status.notify_one();
    for result in [
        offline,
        in_flight.await.unwrap(),
        git.status(&id, &scope, RefreshTrigger::EditorSaved)
            .await
            .unwrap(),
    ] {
        assert!(result.stale);
        assert_eq!(result.status.entries[0].path, "v1");
    }
    exec.online.store(true, Ordering::SeqCst);
    let fresh = git
        .status(&id, &scope, RefreshTrigger::Manual)
        .await
        .unwrap();
    assert!(!fresh.stale);
    assert_eq!(fresh.status.entries[0].path, "v3");
}

#[tokio::test(start_paused = true)]
async fn manual_refresh_waits_for_in_flight_status_and_merges_pending_events() {
    let (exec, git, id, scope) =
        setup([("status", ok(b"? before\0")), ("status", ok(b"? after\0"))]);
    exec.hold_status.store(true, Ordering::SeqCst);
    let git = Arc::new(git);
    let request = |trigger| {
        let (git, id, scope) = (git.clone(), id.clone(), scope.clone());
        tokio::spawn(async move { git.status(&id, &scope, trigger).await.unwrap() })
    };
    let before = request(RefreshTrigger::Manual);
    exec.status_started.notified().await;
    let command = request(RefreshTrigger::CommandEnded);
    let manual = request(RefreshTrigger::Manual);
    let agent = request(RefreshTrigger::AgentTurnEnded);
    tokio::task::yield_now().await;
    assert_eq!(exec.calls.lock().unwrap().len(), 12);
    let now = Instant::now();
    exec.release_status.notify_one();
    assert_eq!(before.await.unwrap().status.entries[0].path, "before");
    for result in [command, manual, agent] {
        assert_eq!(result.await.unwrap().status.entries[0].path, "after");
    }
    assert_eq!(Instant::now(), now);
    assert_eq!(exec.calls.lock().unwrap().len(), 26);
}

#[test]
fn cache_evicts_lru_snapshots_by_entry_byte_and_project_budgets_and_forgets_state() {
    let (_, git, _, scope) = setup([]);
    for (items, path_bytes, projects) in [(20_000, 3, 4), (8_000, 2_000, 4), (1, 3, 70)] {
        for n in 0..projects {
            let id = ProjectId::parse(&format!("repo-{n}")).unwrap();
            let state = git.project(&id, &scope).unwrap();
            let status = GitStatus {
                entries: vec![
                    GitStatusEntry {
                        path: "x".repeat(path_bytes),
                        orig_path: None,
                        state: GitFileState::Modified,
                        staged: false,
                        stats: None,
                        exact_path: true,
                    };
                    items
                ],
                ..GitStatus::default()
            };
            git.projects.lock().unwrap().store(
                &state,
                CachedGitStatus {
                    status: Arc::new(status),
                    review_id: String::new(),
                    stale: false,
                },
            );
        }
        let r = git.projects.lock().unwrap();
        let gauges: Vec<_> =
            r.states
                .values()
                .filter_map(|state| {
                    let guard = state.cache();
                    guard.last_status.as_ref().map(|snapshot| {
                        (snapshot.value.status.entries.len(), snapshot.approx_bytes)
                    })
                })
                .collect();
        assert!(gauges.len() <= MAX_CACHED_PROJECTS);
        assert!(gauges.iter().map(|g| g.0).sum::<usize>() <= MAX_CACHED_STATUS_ENTRIES);
        assert!(gauges.iter().map(|g| g.1).sum::<usize>() <= MAX_CACHED_STATUS_BYTES);
        assert!(!r.states.contains_key(&ProjectId::parse("repo-0").unwrap()));
        drop(r);
        for n in 0..projects {
            git.forget(&ProjectId::parse(&format!("repo-{n}")).unwrap());
        }
        assert!(git.projects.lock().unwrap().states.is_empty());
    }
}

const OLD_TREE: &str = "cccccccccccccccccccccccccccccccccccccccc";
const NEW_TREE: &str = "dddddddddddddddddddddddddddddddddddddddd";
const ADVANCED_HEAD: &str = "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee";
const MISSING_OPS: &[u8] =
    b"MERGE_HEAD missing\nCHERRY_PICK_HEAD missing\nREVERT_HEAD missing\nREBASE_HEAD missing\n";

fn oid(value: &str) -> ExecOutput {
    ok(format!("{value}\n").as_bytes())
}

fn commit_preflight(cleaned: &[u8]) -> [(&'static str, ExecOutput); 14] {
    [
        ("rev-parse", oid(OLD_HEAD)),
        ("status", ok(b"1 M. N... 100644 100644 100644 a b file\0")),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("stripspace", ok(cleaned)),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("rev-parse", oid(OLD_HEAD)),
        ("write-tree", oid(NEW_TREE)),
        ("rev-parse", oid(OLD_TREE)),
        ("commit-tree", oid(NEW_HEAD)),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("rev-parse", oid(OLD_HEAD)),
    ]
}

#[tokio::test]
async fn commit_comment_auto_uses_the_host_git_config_keys_and_scan() {
    const DUAL: &str = "subject\n\n# note\n// note\n";
    const TRAILING: &str = "subject\n\n# note\n";
    const CUSTOM_SCISSORS: &str =
        "subject\n// ------------------------ >8 ------------------------\n# note\nbody\n";
    for (version, policy, input, marker, body) in [
        (
            &b"git version 2.44.4\n"[..],
            &b"core.commentchar\nAuTo\0"[..],
            DUAL,
            Some("core.commentChar=;"),
            DUAL.as_bytes(),
        ),
        (
            b"git version 2.45.0\n",
            b"core.commentchar\nauto\0core.commentstring\n//\0",
            DUAL,
            None,
            &b"subject\n\n# note\n"[..],
        ),
        (
            b"git version 2.50.2.windows.1\r\n",
            b"core.commentchar\nauto\0",
            TRAILING,
            Some("core.commentChar=;"),
            &b"subject\n\n# note\n"[..],
        ),
        (
            b"git version 2.51.0\n",
            b"core.commentchar\nauto\0",
            TRAILING,
            Some("core.commentChar=#"),
            &b"subject\n"[..],
        ),
        (
            b"git version 2.51.2\n",
            b"core.commentstring\n//\0core.commentchar\nAuTo\0",
            CUSTOM_SCISSORS,
            Some("core.commentChar=#"),
            b"subject\n// ------------------------ >8 ------------------------\nbody\n",
        ),
        (
            b"git version 2.52.0 (Apple Git-155.1)\n",
            b"core.commentstring\n//\0core.commentchar\nAuTo\0",
            CUSTOM_SCISSORS,
            Some("core.commentChar=;"),
            CUSTOM_SCISSORS.as_bytes(),
        ),
    ] {
        let mut replies = Vec::from(commit_preflight(body));
        let mut cleanup = vec![("config", ok(b"strip\n")), ("config", ok(policy))];
        if marker.is_some() {
            cleanup.push(("stripspace", ok(input.as_bytes())));
        }
        replies.splice(4..4, cleanup);
        replies.push(("update-ref", ok(b"")));
        let (exec, git, id, scope) = setup(replies);
        *exec.git_version.lock().unwrap() = Ok(ok(version));
        git.commit(&id, &scope, input).await.unwrap();

        let calls = exec.calls.lock().unwrap();
        let policy = calls
            .iter()
            .filter_map(|request| request.argv.last())
            .find(|argument| argument.contains("commentchar"))
            .unwrap();
        assert_eq!(
            policy.contains("commentstring"),
            version != b"git version 2.44.4\n",
            "Git version {version:?}"
        );
        let strip = calls
            .iter()
            .find(|request| request.argv.last().unwrap() == "--strip-comments")
            .unwrap();
        assert_eq!(
            strip
                .argv
                .iter()
                .find(|arg| arg.starts_with("core.commentChar="))
                .map(String::as_str),
            marker
        );
        let create = calls
            .iter()
            .find(|request| command(request).1 == "commit-tree")
            .unwrap();
        assert_eq!(create.stdin.as_deref(), Some(body));
        assert!(
            calls
                .iter()
                .any(|request| command(request).1 == "update-ref")
        );
    }
}

#[tokio::test]
async fn commit_refuses_an_unreadable_host_git_version_before_publishing() {
    let mut truncated = ok(b"git version 2.44.4\n");
    truncated.truncated = true;
    for version in [
        Ok(truncated),
        Ok(ok(b"git version 2.44\n")),
        Ok(ok(b"git version 2.44.4\nextra\n")),
        Ok(ok(b"git version 2.44.4garbage\n")),
        Ok(output(0, b"git version 2.44.4\n", b"warning")),
        Ok(output(1, b"git version 2.44.4\n", b"")),
        Err(ExecError::Unreachable("Git unavailable".into())),
    ] {
        let mut replies = Vec::from(commit_preflight(b"subject\n"));
        replies.splice(
            4..4,
            [
                ("config", ok(b"strip\n")),
                ("config", ok(b"core.commentchar\nauto\0")),
                ("stripspace", ok(b"subject\n")),
            ],
        );
        replies.push(("update-ref", ok(b"")));
        let (exec, git, id, scope) = setup(replies);
        *exec.git_version.lock().unwrap() = version;
        let result = git.commit(&id, &scope, "subject").await;
        assert!(matches!(result, Err(GitError::Unavailable(reason)) if reason.contains("version")));
        assert!(!exec.calls.lock().unwrap().iter().any(|request| matches!(
            command(request).1,
            "stripspace" | "hook" | "commit-tree" | "update-ref"
        )));
    }
}

#[tokio::test]
async fn successful_ref_update_with_failed_post_pin_is_reconciled_on_retry() {
    for error in [
        ExecError::ScopeChanged("directory changed".into()),
        ExecError::Unreachable("link lost".into()),
    ] {
        let (exec, git, id, scope) = setup(commit_preflight(b"change\n"));
        let mut published = ok(b"");
        published.post_pin_error = Some(error.clone());
        exec.replies.lock().unwrap().extend([
            ("update-ref", Ok(published)),
            ("rev-parse", Err(error)),
            ("status", Ok(ok(b""))),
            ("rev-parse", Ok(oid(NEW_HEAD))),
            ("merge-base", Ok(ok(b""))),
        ]);
        let result = git.commit(&id, &scope, "change").await;
        assert!(
            matches!(result, Err(GitError::Unavailable(message)) if message.contains("retry will reconcile"))
        );
        let state = git.project(&id, &scope).unwrap();
        assert!(state.cache().pending_commit.is_some());
        git.status(&id, &scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        assert!(state.cache().pending_commit.is_some());
        assert_eq!(
            git.commit(&id, &scope, "change").await.unwrap().summary,
            "change"
        );
        assert!(state.cache().pending_commit.is_none());
        for word in ["commit-tree", "update-ref"] {
            assert_eq!(
                exec.calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|request| command(request).1 == word)
                    .count(),
                1
            );
        }
    }
}

#[tokio::test]
async fn index_writes_mark_cached_status_unverified_after_a_successful_exit() {
    for (unstage, error) in [
        (false, ExecError::ScopeChanged("directory changed".into())),
        (true, ExecError::ScopeChanged("directory changed".into())),
        (false, ExecError::Unreachable("link lost".into())),
        (true, ExecError::Unreachable("link lost".into())),
    ] {
        let scope_changed = matches!(error, ExecError::ScopeChanged(_));
        let mut written = ok(b"");
        written.post_pin_error = Some(error);
        let (_, git, id, scope) = setup([
            ("status", ok(b"? file\0")),
            ("status", ok(b"? file\0")),
            ("status", ok(b"? file\0")),
            ("update-index", written),
        ]);
        git.status(&id, &scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        let paths = ["file".into()];
        let result = if unstage {
            git.unstage(&id, &scope, &paths).await
        } else {
            git.stage(&id, &scope, &paths).await
        };
        assert!(
            matches!(result, Err(GitError::Unavailable(message)) if message.contains("index update exited cleanly"))
        );
        let state = git.project(&id, &scope).unwrap();
        let cache = state.cache();
        if scope_changed {
            assert!(cache.repo.is_none());
            assert!(cache.last_status.is_none());
        } else {
            assert!(cache.last_status.as_ref().unwrap().value.stale);
        }
    }
}

#[tokio::test]
async fn status_discards_successful_output_when_its_post_pin_fails() {
    let mut tainted = ok(b"? file\0");
    tainted.post_pin_error = Some(ExecError::ScopeChanged("attributes changed".into()));
    let (_, git, id, scope) = setup([("status", tainted)]);
    let result = git.status(&id, &scope, RefreshTrigger::Manual).await;
    assert!(
        matches!(result, Err(GitError::Unavailable(message)) if message == "attributes changed")
    );
    assert!(
        git.project(&id, &scope)
            .unwrap()
            .cache()
            .last_status
            .is_none()
    );
}

#[tokio::test]
async fn reviewed_commit_reconciles_a_lost_host_acknowledgement_after_reconnecting() {
    let branch = |head: &str| {
        format!("# branch.oid {head}\0# branch.head main\0# branch.upstream origin/main\0")
    };
    let mut replies = Vec::from(commit_preflight(b"reviewed\n"));
    let mut shown = branch(OLD_HEAD);
    shown.push_str("1 MM N... 100644 100644 100644 a b both.txt\0");
    replies[1] = ("status", ok(shown.as_bytes()));
    replies.insert(4, ("write-tree", oid(NEW_TREE)));
    let (exec, git, id, scope) = setup(replies);
    let git = git
        .reviewed(parse_status(shown.as_bytes(), false).unwrap().branch)
        .with_commit_tree(Some(NEW_TREE.into()));
    exec.replies.lock().unwrap().extend([
        (
            "update-ref",
            Err(ExecError::Unreachable("lost after publication".into())),
        ),
        ("status", Ok(ok(branch(NEW_HEAD).as_bytes()))),
        ("rev-parse", Ok(oid(NEW_HEAD))),
        ("merge-base", Ok(ok(b""))),
        ("status", Ok(ok(branch(NEW_HEAD).as_bytes()))),
    ]);
    assert!(matches!(
        git.commit(&id, &scope, "reviewed").await,
        Err(GitError::CommitUnconfirmed(_))
    ));
    exec.online.store(false, Ordering::SeqCst);
    assert!(matches!(
        git.commit(&id, &scope, "reviewed").await,
        Err(GitError::CommitUnconfirmed(_))
    ));
    exec.online.store(true, Ordering::SeqCst);
    git.status(&id, &scope, RefreshTrigger::Manual)
        .await
        .unwrap();
    let receipt = git.commit(&id, &scope, "reviewed").await.unwrap();
    assert_eq!(receipt.oid, NEW_HEAD);
    assert_eq!(
        exec.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|r| command(r).1 == "update-ref")
            .count(),
        1
    );
}

#[tokio::test]
async fn disconnected_commit_survives_status_refresh_and_confirms_once_by_oid() {
    let (exec, git, id, scope) = setup(commit_preflight(b"change\n"));
    exec.replies.lock().unwrap().extend([
        ("update-ref", Err(ExecError::Unreachable("lost".into()))),
        (
            "status",
            Ok(ok(format!("# branch.oid {NEW_HEAD}\0").as_bytes())),
        ),
        ("rev-parse", Ok(oid(NEW_HEAD))),
        ("merge-base", Ok(ok(b""))),
        ("rev-parse", Ok(oid(NEW_HEAD))),
        ("status", Ok(ok(b""))),
        ("cat-file", Ok(ok(MISSING_OPS))),
        ("status", Ok(ok(b"On branch main\n"))),
    ]);
    assert!(matches!(
        git.commit(&id, &scope, "change").await,
        Err(GitError::Unreachable(_))
    ));
    assert_eq!(
        git.status(&id, &scope, RefreshTrigger::Manual)
            .await
            .unwrap()
            .status
            .entries,
        [],
    );
    let receipt = git.commit(&id, &scope, "change").await.unwrap();
    assert_eq!(receipt.summary, "change");
    assert_eq!(receipt.branch.as_deref(), Some("main"));
    assert_eq!(receipt.file_count, None);
    assert_eq!(
        git.commit(&id, &scope, "change").await,
        Err(GitError::NothingStaged)
    );
    let calls = exec.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|r| command(r).1 == "update-ref")
            .count(),
        1
    );
    assert!(calls.iter().any(|r| {
        r.argv
            .windows(4)
            .any(|words| words == ["merge-base", "--is-ancestor", NEW_HEAD, NEW_HEAD])
    }));
    assert!(
        git.project(&id, &scope)
            .unwrap()
            .cache()
            .pending_commit
            .is_none()
    );
}

#[tokio::test]
async fn timed_out_ref_update_clears_pending_after_confirming_it_was_not_published() {
    let (exec, git, id, scope) = setup(commit_preflight(b"change\n"));
    exec.replies.lock().unwrap().extend([
        ("update-ref", Err(ExecError::TimedOut)),
        ("rev-parse", Ok(oid(OLD_HEAD))),
        ("merge-base", Ok(output(1, b"", b""))),
    ]);
    assert_eq!(
        git.commit(&id, &scope, "change").await,
        Err(GitError::TimedOut)
    );
    assert!(
        git.project(&id, &scope)
            .unwrap()
            .cache()
            .pending_commit
            .is_none()
    );
}

#[tokio::test]
async fn commit_reconciliation_does_not_misattribute_other_commit_with_same_message() {
    let (exec, git, id, scope) = setup(commit_preflight(b"same message\n"));
    exec.replies.lock().unwrap().extend([
        ("update-ref", Err(ExecError::Unreachable("lost".into()))),
        ("rev-parse", Ok(oid(ADVANCED_HEAD))),
        ("merge-base", Ok(output(1, b"", b""))),
        ("rev-parse", Ok(oid(ADVANCED_HEAD))),
        ("status", Ok(ok(b""))),
        ("cat-file", Ok(ok(MISSING_OPS))),
        ("status", Ok(ok(b"On branch main\n"))),
    ]);
    assert!(matches!(
        git.commit(&id, &scope, "same message").await,
        Err(GitError::Unreachable(_))
    ));
    assert_eq!(
        git.commit(&id, &scope, "same message").await,
        Err(GitError::NothingStaged)
    );
    assert!(
        git.project(&id, &scope)
            .unwrap()
            .cache()
            .pending_commit
            .is_none()
    );
}

#[tokio::test]
async fn diff_and_stage_still_work_when_untracked_files_truncate_full_status() {
    let untracked = ok(b"? fresh.txt\0");
    let full_truncated = ExecOutput {
        truncated: true,
        stopped_at_cap: true,
        ..ok(b"? other.txt\0")
    };
    let tracked_ok = ok(format!("# branch.oid {OLD_HEAD}\0").as_bytes());
    let head = ok(format!("{OLD_HEAD}\n").as_bytes());
    let no_index = output(
        1,
        b"1\t0\t/dev/null => fresh.txt\n\ndiff --git a/fresh.txt b/fresh.txt\nnew file mode 100644\nindex 0000000000000000000000000000000000000000..1111111111111111111111111111111111111111\n--- /dev/null\n+++ b/fresh.txt\n@@ -0,0 +1 @@\n+hello\n",
        b"",
    );
    let (exec, git, id, scope) = setup([
        // diff()
        ("status", untracked.clone()),
        ("status", full_truncated.clone()),
        ("rev-parse", head),
        ("check-attr", diff_attributes("fresh.txt", "unspecified")),
        ("diff", ok(b"")),
        ("diff", no_index),
        // stage()
        ("status", full_truncated),
        ("status", tracked_ok),
        ("status", untracked),
        ("update-index", ok(b"")),
    ]);
    let diff = git
        .diff(&id, &scope, "fresh.txt", DiffScope::Head)
        .await
        .unwrap();
    assert!(matches!(diff.content, DiffContent::Patch { .. }));
    git.stage(&id, &scope, &["fresh.txt".into()]).await.unwrap();
    let calls = exec.calls.lock().unwrap();
    assert!(
        calls
            .iter()
            .filter(|r| command(r).1 == "status")
            .any(|r| r.argv.iter().any(|arg| arg == "--untracked-files=no"))
    );
}

#[tokio::test]
async fn commit_reconciliation_confirms_when_head_advances_after_publication() {
    let message = "subject  \r\n\r\nbody \r\n";
    let (exec, git, id, scope) = setup(commit_preflight(b"subject\n\nbody\n"));
    exec.replies.lock().unwrap().extend([
        ("update-ref", Err(ExecError::Unreachable("lost".into()))),
        ("rev-parse", Ok(oid(ADVANCED_HEAD))),
        ("merge-base", Ok(ok(b""))),
    ]);
    assert!(matches!(
        git.commit(&id, &scope, message).await,
        Err(GitError::Unreachable(_))
    ));
    assert_eq!(
        git.commit(&id, &scope, message).await.unwrap().summary,
        "subject"
    );
    assert!(exec.calls.lock().unwrap().iter().any(|r| {
        r.argv
            .windows(4)
            .any(|words| words == ["merge-base", "--is-ancestor", NEW_HEAD, ADVANCED_HEAD])
    }));
    assert!(
        git.project(&id, &scope)
            .unwrap()
            .cache()
            .pending_commit
            .is_none()
    );
}

#[tokio::test]
async fn commit_reconciliation_clears_pending_when_unreferenced_oid_was_pruned() {
    let (exec, git, id, scope) = setup(commit_preflight(b"change\n"));
    exec.replies.lock().unwrap().extend([
        ("update-ref", Err(ExecError::Unreachable("lost".into()))),
        ("rev-parse", Ok(oid(OLD_HEAD))),
        (
            "merge-base",
            Ok(output(
                128,
                b"",
                b"fatal: Not a valid commit name bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\n",
            )),
        ),
        ("rev-parse", Ok(output(1, b"", b""))),
        ("rev-parse", Ok(oid(OLD_HEAD))),
        ("status", Ok(ok(b""))),
        ("cat-file", Ok(ok(MISSING_OPS))),
        ("status", Ok(ok(b"On branch main\n"))),
    ]);
    assert!(matches!(
        git.commit(&id, &scope, "change").await,
        Err(GitError::Unreachable(_))
    ));
    assert_eq!(
        git.commit(&id, &scope, "change").await,
        Err(GitError::NothingStaged)
    );
    assert!(
        git.project(&id, &scope)
            .unwrap()
            .cache()
            .pending_commit
            .is_none()
    );
}

#[tokio::test]
async fn commit_falls_back_to_hook_paths_when_git_hook_list_is_unsupported() {
    let preflight = [
        ("rev-parse", ok(format!("{OLD_HEAD}\n").as_bytes())),
        ("status", ok(b"1 A. N... 000000 100644 100644 0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 a\0")),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("config", output(1, b"", b"")),
        ("stripspace", ok(b"change\n")),
        ("config", output(1, b"", b"")),
    ];
    let (exec, git, id, scope) = setup(preflight.clone());
    exec.replies.lock().unwrap().extend([
        (
            "hook",
            Ok(output(129, b"", b"error: unknown subcommand: `list'\n")),
        ),
        (
            "rev-parse",
            Ok(ok(
                b"/repo/.git/hooks/prepare-commit-msg\n/repo/.git/hooks/commit-msg\n",
            )),
        ),
        ("hook", Ok(ok(b""))),
        ("cat-file", Ok(ok(MISSING_OPS))),
        ("status", Ok(ok(b"On branch main\n"))),
        ("rev-parse", Ok(oid(OLD_HEAD))),
        ("write-tree", Ok(oid(NEW_TREE))),
        ("rev-parse", Ok(oid(OLD_TREE))),
        ("commit-tree", Ok(oid(NEW_HEAD))),
        ("cat-file", Ok(ok(MISSING_OPS))),
        ("status", Ok(ok(b"On branch main\n"))),
        ("rev-parse", Ok(oid(OLD_HEAD))),
        ("update-ref", Ok(ok(b""))),
        ("hook", Ok(ok(b""))),
    ]);
    assert_eq!(
        git.commit(&id, &scope, "change").await.unwrap().summary,
        "change"
    );

    let (exec, git, id, scope) = setup(preflight);
    exec.present_paths
        .lock()
        .unwrap()
        .insert("/repo/.git/hooks/commit-msg".into());
    exec.replies.lock().unwrap().extend([
        (
            "hook",
            Ok(output(129, b"", b"error: unknown subcommand: `list'\n")),
        ),
        (
            "rev-parse",
            Ok(ok(
                b"/repo/.git/hooks/prepare-commit-msg\n/repo/.git/hooks/commit-msg\n",
            )),
        ),
    ]);
    assert_eq!(
        git.commit(&id, &scope, "change").await,
        Err(GitError::Unavailable(
            "Git commit-msg hooks require a terminal commit".into(),
        ))
    );
}

#[tokio::test]
async fn a_pre_commit_hook_that_cannot_find_a_tool_keeps_its_own_words() {
    let (exec, git, id, scope) = setup([
        ("rev-parse", ok(format!("{OLD_HEAD}\n").as_bytes())),
        ("status", ok(b"1 A. N... 000000 100644 100644 0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 a\0")),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("config", output(1, b"", b"")),
        ("stripspace", ok(b"change\n")),
        ("config", output(1, b"", b"")),
    ]);
    // Git ran the hook, so its 127 is the hook's, even when the program the
    // hook missed is `git` on the hook's own PATH.
    let stderr = b".git/hooks/pre-commit: 3: git: not found\n";
    exec.replies.lock().unwrap().extend([
        (
            "hook",
            Ok(output(129, b"", b"error: unknown subcommand: `list'\n")),
        ),
        (
            "rev-parse",
            Ok(ok(
                b"/repo/.git/hooks/prepare-commit-msg\n/repo/.git/hooks/commit-msg\n",
            )),
        ),
        ("hook", Ok(output(127, b"", stderr))),
    ]);
    let Err(GitError::CommandFailed {
        code,
        stderr: words,
    }) = git.commit(&id, &scope, "change").await
    else {
        panic!("the hook's failure became another error");
    };
    assert_eq!(code, Some(127));
    assert!(words.contains("pre-commit: 3: git: not found"), "{words}");
}

#[tokio::test]
async fn old_git_on_a_saved_host_reports_the_missing_safe_attribute_capability() {
    let (_, git, id, mut scope) = setup([
        ("probe", output(129, b"", b"unknown option")),
        ("--version", ok(b"git version 2.39.5\n")),
    ]);
    scope.host = HostRef::Saved(tauminus_domain::HostId::parse("saved").unwrap());
    let error = git
        .status(&id, &scope, RefreshTrigger::Manual)
        .await
        .unwrap_err();
    assert!(matches!(error, GitError::Unavailable(ref message)
        if message.contains("Git 2.41") && message.contains("2.39.5")));
}

#[tokio::test]
async fn synced_scope_changes_retire_paused_writes_and_reject_delayed_requests() {
    for remove in [false, true] {
        let (projects, project) = crate::projects::tests::saved_project_fixture().await;
        let projects = Arc::new(projects);
        let exec = ScriptedGit::default();
        exec.0
            .replies
            .lock()
            .unwrap()
            .push_back(("status", Ok(ok(b"? file\0"))));
        exec.0.hold_status.store(true, Ordering::SeqCst);
        let git = Arc::new(GitChanges::new(Arc::new(exec.clone())));
        projects.attach_scope_fence(Arc::clone(&git) as Arc<dyn ProjectScopeFence>);
        let current = Arc::downgrade(&projects);
        git.attach_scope_lookup(Arc::new(move |id| {
            let project = current.upgrade()?.find(id).ok()?;
            Some(ProjectScope {
                host: project.host,
                root: project.path,
            })
        }));
        let id = project.id.clone();
        let scope = ProjectScope {
            host: project.host.clone(),
            root: project.path.clone(),
        };
        let state = git.project(&id, &scope).unwrap();
        let writer = {
            let (git, id, scope) = (Arc::clone(&git), id.clone(), scope.clone());
            tokio::spawn(async move { git.stage(&id, &scope, &["file".into()]).await })
        };
        exec.0.status_started.notified().await;
        let sync = {
            let projects = Arc::clone(&projects);
            let mut updated = project.clone();
            updated.path = HostPath::parse(OsFamily::Posix, "/srv/web").unwrap();
            let merged = if remove { vec![] } else { vec![updated] };
            tokio::spawn(async move { projects.replace_synced_if(&[project], merged).await })
        };
        state
            .retired
            .subscribe()
            .wait_for(|retired| *retired)
            .await
            .unwrap();
        assert_eq!(projects.find(&id).unwrap().path, scope.root);
        exec.0.release_status.notify_one();
        assert!(matches!(
            writer.await.unwrap(),
            Err(GitError::Unavailable(_))
        ));
        assert!(sync.await.unwrap().unwrap());
        assert_eq!(
            projects
                .find(&id)
                .ok()
                .map(|project| project.path.as_str().to_owned()),
            (!remove).then(|| "/srv/web".to_owned())
        );
        let calls = exec.0.calls.lock().unwrap().len();
        assert!(matches!(
            git.diff(&id, &scope, "file", DiffScope::Head).await,
            Err(GitError::Unavailable(_))
        ));
        assert!(matches!(
            git.stage(&id, &scope, &["file".into()]).await,
            Err(GitError::Unavailable(_))
        ));
        assert!(matches!(
            git.commit(&id, &scope, "message").await,
            Err(GitError::Unavailable(_))
        ));
        assert_eq!(exec.0.calls.lock().unwrap().len(), calls);
    }
}

#[tokio::test]
async fn status_counts_read_one_linear_numstat_stream_for_one_33_and_1000_paths() {
    let mut command_count = None;
    for n in [1, 33, 1000] {
        let mut status = String::new();
        let mut counts = String::new();
        for i in 0..n {
            use std::fmt::Write as _;
            write!(
                status,
                "1 .M N... 100644 100644 100644 {OLD_HEAD} {OLD_HEAD} file-{i}\0"
            )
            .unwrap();
            write!(counts, "3\t1\tfile-{i}\0").unwrap();
        }
        let bytes = status.len() + counts.len();
        let (exec, git, id, scope) = setup([
            ("status", ok(status.as_bytes())),
            ("diff", ok(counts.as_bytes())),
        ]);
        let result = git
            .status_with_counts(&id, &scope, RefreshTrigger::OpenChanges, true)
            .await
            .unwrap();
        assert_eq!(result.status.entries.len(), n);
        assert!(result.status.entries.iter().all(|e| e.stats
            == Some(DiffStats {
                additions: 3,
                deletions: 1,
                binary: false
            })));
        let calls = exec.calls.lock().unwrap();
        assert_eq!(calls.len(), *command_count.get_or_insert(calls.len()));
        assert_eq!(calls.iter().filter(|r| command(r).1 == "status").count(), 1);
        assert_eq!(calls.iter().filter(|r| command(r).1 == "diff").count(), 1);
        assert!(!calls.iter().any(|r| r.argv.iter().any(|a| a == "--patch")));
        assert!(bytes <= 160 * n);
    }
}

#[tokio::test]
async fn status_counts_reject_a_changed_host_scope_during_optional_reads() {
    let record = format!("1 .M N... 100644 100644 100644 {OLD_HEAD} {OLD_HEAD} f\0");
    let (exec, git, id, scope) = setup([("status", ok(record.as_bytes()))]);
    exec.replies.lock().unwrap().push_back((
        "diff",
        Err(ExecError::ScopeChanged("repository moved".into())),
    ));
    assert!(
        matches!(git.status_with_counts(&id, &scope, RefreshTrigger::Manual, true).await,
        Err(GitError::Unavailable(message)) if message == "repository moved")
    );
}

#[tokio::test]
async fn status_counts_accept_only_complete_worktree_conversion_warnings() {
    let path = "-it's [new]";
    let tracked = format!("1 .M N... 100644 100644 100644 {OLD_HEAD} {OLD_HEAD} {path}\0");
    let untracked = format!("? {path}\0");
    let counts = format!("2\t0\t{path}\0");
    let lf = format!(
        "warning: in the working copy of '{path}', LF will be replaced by CRLF the next time Git touches it\n"
    );
    let crlf = lf.replace("LF will be replaced by CRLF", "CRLF will be replaced by LF");
    // A full stderr buffer can end on a complete line and still omit an error.
    let capped = lf.replace(path, &"a".repeat(MAX_STATUS_BYTES - lf.len() + path.len()));
    let many = lf.repeat(MAX_STDERR_BYTES / lf.len() + 1);
    for record in [tracked, untracked] {
        for (stderr, code, truncated, stopped_at_cap, counted) in [
            (lf.clone(), 0, false, false, true),
            (many.clone(), 0, false, false, true),
            (
                format!("{crlf}{lf}").replace('\n', "\r\n"),
                0,
                false,
                false,
                true,
            ),
            (
                format!("{lf}error: could not read file\n"),
                0,
                false,
                false,
                false,
            ),
            (format!("warning: unknown\n{lf}"), 0, false, false, false),
            (lf.trim_end().to_owned(), 0, false, false, false),
            (lf.replace("will be", "might be"), 0, false, false, false),
            (lf.replace(path, ""), 0, false, false, false),
            (
                format!(
                    "{lf}warning: exhaustive rename detection was skipped due to too many files.\n"
                ),
                0,
                false,
                false,
                record.starts_with('1'),
            ),
            (capped.clone(), 0, false, false, false),
            (lf.clone(), 1, false, false, false),
            (lf.clone(), 0, true, false, false),
            (lf.clone(), 0, false, true, false),
        ] {
            let mut diff = output(code, counts.as_bytes(), stderr.as_bytes());
            diff.truncated = truncated;
            diff.stopped_at_cap = stopped_at_cap;
            let (exec, git, id, scope) = setup([("status", ok(record.as_bytes())), ("diff", diff)]);
            let snapshot = git
                .status_with_counts(&id, &scope, RefreshTrigger::Manual, true)
                .await
                .unwrap();
            if counted {
                let calls = exec.calls.lock().unwrap();
                let diff = calls.iter().find(|req| command(req).1 == "diff").unwrap();
                assert!(diff.max_stderr >= stderr.len());
            }
            assert_eq!(
                snapshot.status.entries[0]
                    .stats
                    .map(|s| (s.additions, s.deletions)),
                counted.then_some((2, 0)),
                "{record:?}, {stderr:?}, code={code}, truncated={truncated}, stopped_at_cap={stopped_at_cap}"
            );
        }
    }
}

#[tokio::test]
async fn status_counts_accept_only_complete_rename_limit_diagnostics() {
    let warning = "warning: exhaustive rename detection was skipped due to too many files.";
    let hint = "warning: you may want to set your diff.renameLimit variable to at least 2 and retry the command.";
    let conversion = "warning: in the working copy of 'notes.txt', LF will be replaced by CRLF the next time Git touches it";
    let record = format!("1 M. N... 100644 100644 100644 {OLD_HEAD} {OLD_HEAD} notes.txt\0");
    for (diagnostics, code, truncated, known) in [
        (format!("{warning}\n"), 0, false, true),
        (format!("{warning}\n{hint}\n"), 0, false, true),
        (format!("{warning}\r\n{hint}\r\n"), 0, false, true),
        (format!("{conversion}\n{warning}\n{hint}\n"), 0, false, true),
        (format!("{hint}\n"), 0, false, false),
        (
            format!("{warning}\nwarning: something else\n"),
            0,
            false,
            false,
        ),
        (format!("unexpected\n{warning}\n"), 0, false, false),
        (
            format!("{warning}\n{}\n", hint.replace("2 and", "2x and")),
            0,
            false,
            false,
        ),
        (format!("{warning}\n{hint}\nextra\n"), 0, false, false),
        (format!("{warning}\n"), 1, false, false),
        (format!("{warning}\n"), 0, true, false),
    ] {
        let mut numstat = output(code, b"1\t0\tnotes.txt\0", diagnostics.as_bytes());
        numstat.truncated = truncated;
        let (_, git, id, scope) = setup([("status", ok(record.as_bytes())), ("diff", numstat)]);
        let snapshot = git
            .status_with_counts(&id, &scope, RefreshTrigger::Manual, true)
            .await
            .unwrap();
        assert_eq!(
            snapshot.status.entries[0]
                .stats
                .map(|s| (s.additions, s.deletions)),
            known.then_some((1, 0)),
            "{diagnostics:?} code={code} truncated={truncated}"
        );
    }
}

/// A porcelain v2 branch header for `main` at `OLD_HEAD`, tracking `origin/main`.
fn tracking(ahead: u32, behind: u32) -> String {
    format!(
        "# branch.oid {OLD_HEAD}\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +{ahead} -{behind}\0"
    )
}

const PARENT: &str = "ffffffffffffffffffffffffffffffffffffffff";

#[tokio::test]
async fn amend_replaces_head_with_a_commit_on_its_parents() {
    let (exec, git, id, scope) = setup([
        ("rev-parse", oid(OLD_HEAD)),
        ("status", ok(b"1 M. N... 100644 100644 100644 a b file\0")),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("rev-list", ok(format!("{OLD_HEAD} {PARENT}\n").as_bytes())),
        ("stripspace", ok(b"better\n")),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("rev-parse", oid(OLD_HEAD)),
        ("write-tree", oid(NEW_TREE)),
        ("log", ok(b"Ada\0ada@example.test\x001700000000 +0700\n")),
        ("commit-tree", oid(NEW_HEAD)),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("rev-parse", oid(OLD_HEAD)),
        ("update-ref", ok(b"")),
    ]);
    let result = git.amend(&id, &scope, "better").await.unwrap();
    assert_eq!(result.summary, "better");
    let calls = exec.calls.lock().unwrap();
    let find = |word: &str| {
        calls
            .iter()
            .find(|request| command(request).1 == word)
            .unwrap()
            .argv
            .clone()
    };
    let tree = find("commit-tree");
    let parent = tree.iter().position(|word| word == "-p").unwrap();
    assert_eq!(tree[parent + 1], PARENT);
    assert_eq!(tree.iter().filter(|word| *word == "-p").count(), 1);
    // The amended commit keeps the replaced commit's author.
    let author = &calls
        .iter()
        .find(|request| command(request).1 == "commit-tree")
        .unwrap()
        .env;
    for pair in [
        ("GIT_AUTHOR_NAME", "Ada"),
        ("GIT_AUTHOR_EMAIL", "ada@example.test"),
        ("GIT_AUTHOR_DATE", "1700000000 +0700"),
    ] {
        assert!(author.contains(&(pair.0.into(), pair.1.into())), "{pair:?}");
    }
    let update = find("update-ref");
    assert!(update.iter().any(|word| word == "commit (amend): better"));
    assert!(update.ends_with(&[NEW_HEAD.to_owned(), OLD_HEAD.to_owned()]));
}

#[tokio::test]
async fn commit_and_amend_reject_an_inexact_staged_name_before_any_write() {
    let mut changed = tracking(1, 0).into_bytes();
    changed.extend_from_slice(b"1 M. N... 100644 100644 100644 a b regular\0");
    changed.extend_from_slice(b"1 A. N... 000000 100644 100644 a b name-\xff\0");
    for amend in [false, true] {
        let (exec, git, id, scope) =
            setup([("rev-parse", oid(OLD_HEAD)), ("status", ok(&changed))]);
        let result = if amend {
            git.amend(&id, &scope, "reviewed").await
        } else {
            git.commit(&id, &scope, "reviewed").await
        };
        assert_eq!(result.unwrap_err(), unrepresentable_staged_name());
        assert!(
            exec.calls
                .lock()
                .unwrap()
                .iter()
                .all(|r| !r.argv.iter().any(|a| matches!(
                    a.as_str(),
                    "hook" | "write-tree" | "commit-tree" | "update-ref"
                )))
        );
    }
}

#[tokio::test]
async fn amend_refuses_a_pushed_commit_and_an_empty_history() {
    let pushed = format!(
        "{}1 M. N... 100644 100644 100644 a b file\0",
        tracking(0, 0)
    );
    let (exec, git, id, scope) = setup([
        ("rev-parse", oid(OLD_HEAD)),
        ("status", ok(pushed.as_bytes())),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
    ]);
    let result = git.amend(&id, &scope, "better").await;
    assert!(
        matches!(&result, Err(GitError::Unavailable(reason)) if reason.contains("force push")),
        "{result:?}"
    );
    assert!(
        !exec
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|request| matches!(command(request).1, "commit-tree" | "update-ref"))
    );

    // No commit yet: HEAD does not resolve.
    let (_, git, id, scope) = setup([
        ("rev-parse", output(1, b"", b"")),
        ("status", ok(b"1 A. N... 000000 100644 100644 a b file\0")),
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
    ]);
    assert!(matches!(
        git.amend(&id, &scope, "first").await,
        Err(GitError::Unavailable(reason)) if reason.contains("no commit to amend")
    ));
}

#[tokio::test]
async fn push_sends_the_read_commit_to_the_configured_upstream_branch() {
    let status = tracking(2, 0);
    let (exec, git, id, scope) = setup([
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("status", ok(status.as_bytes())),
        (
            "for-each-ref",
            // As Git prints it for push.default=simple: no push refspec, so the
            // upstream's names are the ones read.
            ok(b"origin/main\0refs/remotes/origin/main\0refs/remotes/origin/main\0origin\0refs/heads/main\n"),
        ),
        ("push", ok(b"")),
    ]);
    let pushed = git.push(&id, &scope).await.unwrap();
    assert_eq!(
        pushed,
        PushResult {
            branch: "main".into(),
            upstream: "origin/main".into(),
            commits: 2,
        }
    );
    let calls = exec.calls.lock().unwrap();
    let push = calls
        .iter()
        .find(|request| command(request).1 == "push")
        .unwrap();
    assert!(push.argv.ends_with(&[
        "push".to_owned(),
        "--porcelain".to_owned(),
        "--".to_owned(),
        "origin".to_owned(),
        format!("{OLD_HEAD}:refs/heads/main"),
    ]));
    assert!(
        !push
            .argv
            .iter()
            .any(|word| word == "--force" || word.starts_with('+'))
    );
    assert!(
        push.argv
            .iter()
            .any(|word| word == "protocol.ext.allow=never")
    );
    assert_eq!(push.timeout, Duration::from_millis(PUSH_TIMEOUT_MS));
    assert!(
        push.env
            .contains(&("GIT_TERMINAL_PROMPT".into(), "0".into()))
    );
}

#[tokio::test]
async fn push_says_why_it_cannot_push() {
    const SAME: &str = "origin/main\0refs/remotes/origin/main\0refs/remotes/origin/main";
    for (status, destination, expected) in [
        (
            format!("# branch.oid {OLD_HEAD}\0# branch.head main\0"),
            None,
            "no upstream",
        ),
        (tracking(1, 3), None, "behind"),
        (
            tracking(1, 0),
            Some("origin/other\0refs/remotes/origin/other\0refs/remotes/origin/other\0origin\0refs/heads/other\n".to_owned()),
            "upstream changed",
        ),
        // push.default=simple refuses a branch whose upstream has another name.
        (
            tracking(1, 0),
            Some("origin/main\0refs/remotes/origin/main\0\0origin\0refs/heads/main\n".to_owned()),
            "other than its upstream",
        ),
        // A pushRemote that is not the upstream's remote.
        (
            tracking(1, 0),
            Some(
                "origin/main\0refs/remotes/origin/main\0refs/remotes/fork/main\0fork\0refs/heads/main\n"
                    .to_owned(),
            ),
            "other than its upstream",
        ),
        (
            tracking(1, 0),
            Some(format!("{SAME}\0--upload-pack=x\0refs/heads/main\n")),
            "other than its upstream",
        ),
        (
            tracking(1, 0),
            Some(format!("{SAME}\0origin\0refs/tags/v1\n")),
            "other than its upstream",
        ),
    ] {
        let mut replies = vec![
            ("cat-file", ok(MISSING_OPS)),
            ("status", ok(b"On branch main\n")),
            ("status", ok(status.as_bytes())),
        ];
        if let Some(destination) = &destination {
            replies.push(("for-each-ref", ok(destination.as_bytes())));
        }
        let (exec, git, id, scope) = setup(replies);
        let result = git.push(&id, &scope).await;
        assert!(
            matches!(&result, Err(GitError::Unavailable(reason)) if reason.contains(expected)),
            "{expected}: {result:?}"
        );
        assert!(
            !exec
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|request| command(request).1 == "push")
        );
    }
    let (_, git, id, scope) = setup([
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        ("status", ok(tracking(0, 0).as_bytes())),
    ]);
    assert_eq!(git.push(&id, &scope).await, Err(GitError::NothingToPush));
}

#[tokio::test]
async fn rollback_restores_modified_and_deleted_files_from_head() {
    let (exec, git, id, scope) = setup([
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        (
            "status",
            ok(format!(
                "# branch.oid {OLD_HEAD}\0# branch.head main\0\
                 1 .M N... 100644 100644 100644 a b file\x001 D. N... 100644 000000 000000 a 0 gone\0"
            )
            .as_bytes()),
        ),
        ("rev-parse", oid(OLD_HEAD)),
        ("restore", ok(b"")),
    ]);
    git.rollback(&id, &scope, &["gone".into(), "file".into()])
        .await
        .unwrap();
    let calls = exec.calls.lock().unwrap();
    let restore = calls
        .iter()
        .find(|request| command(request).1 == "restore")
        .unwrap();
    assert!(restore.argv.ends_with(&[
        "restore".to_owned(),
        format!("--source={OLD_HEAD}"),
        "--staged".to_owned(),
        "--worktree".to_owned(),
        "--pathspec-from-file=-".to_owned(),
        "--pathspec-file-nul".to_owned(),
    ]));
    assert_eq!(restore.stdin.as_deref(), Some(&b"file\0gone\0"[..]));
    // HEAD's reference is pinned for the write.
    assert_ne!(restore.dispatch_pins.len(), 0);
    assert!(
        restore
            .env
            .contains(&("GIT_LITERAL_PATHSPECS".into(), "1".into()))
    );
}

#[tokio::test]
async fn rollback_refuses_files_without_a_committed_version() {
    for (status, path, expected) in [
        (&b"? new\0"[..], "new", "not in Git yet"),
        (
            &b"1 A. N... 000000 100644 100644 0 a added\0"[..],
            "added",
            "new in this commit",
        ),
        (
            &b"1 .M N... 100644 100644 100644 a b file\0"[..],
            "other",
            "no change to roll back",
        ),
    ] {
        let (exec, git, id, scope) = setup([
            ("cat-file", ok(MISSING_OPS)),
            ("status", ok(b"On branch main\n")),
            ("status", ok(status)),
        ]);
        let result = git.rollback(&id, &scope, &[path.into()]).await;
        assert!(
            matches!(&result, Err(GitError::Unavailable(reason)) if reason.contains(expected)),
            "{expected}: {result:?}"
        );
        assert!(
            !exec
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|request| command(request).1 == "restore")
        );
    }
    let (exec, git, id, scope) = setup([]);
    *exec.git_version.lock().unwrap() = Ok(ok(b"git version 2.25.1\n"));
    assert!(matches!(
        git.rollback(&id, &scope, &["file".into()]).await,
        Err(GitError::Unavailable(reason)) if reason.contains("2.26")
    ));
    assert!(
        !exec
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|request| command(request).1 == "status")
    );
}

#[tokio::test]
async fn rollback_never_overwrites_what_stands_at_a_deleted_path() {
    let deleted = format!(
        "# branch.oid {OLD_HEAD}\0# branch.head main\0\
         1 D. N... 100644 000000 000000 a 0 gone\x001 .D N... 100644 100644 000000 a a dir/inner\0"
    );
    // A folder, or a file still on disk after `git rm --cached`, now at the path.
    for (present, path) in [("/repo/gone", "gone"), ("/repo/dir", "dir/inner")] {
        let (exec, git, id, scope) = setup([
            ("cat-file", ok(MISSING_OPS)),
            ("status", ok(b"On branch main\n")),
            ("status", ok(deleted.as_bytes())),
        ]);
        exec.present_paths.lock().unwrap().insert(present.into());
        let result = git.rollback(&id, &scope, &[path.into()]).await;
        assert!(
            matches!(&result, Err(GitError::Unavailable(reason)) if reason.contains("something else is now at")),
            "{path}: {result:?}"
        );
    }
    // A link to a folder where the deleted file's folder was.
    let linked = format!("{deleted}? dir\0");
    {
        let (exec, git, id, scope) = setup([
            ("cat-file", ok(MISSING_OPS)),
            ("status", ok(b"On branch main\n")),
            ("status", ok(linked.as_bytes())),
        ]);
        let path = "dir/inner";
        let result = git.rollback(&id, &scope, &[path.into()]).await;
        assert!(
            matches!(&result, Err(GitError::Unavailable(reason)) if reason.contains("something else is now at")),
            "{path}: {result:?}"
        );
        assert!(
            !exec
                .calls
                .lock()
                .unwrap()
                .iter()
                .any(|request| command(request).1 == "restore")
        );
    }
}

#[tokio::test]
async fn rollback_refuses_when_head_moved_since_the_status_read() {
    let (exec, git, id, scope) = setup([
        ("cat-file", ok(MISSING_OPS)),
        ("status", ok(b"On branch main\n")),
        (
            "status",
            ok(format!(
                "# branch.oid {OLD_HEAD}\0# branch.head main\0\
                 1 .M N... 100644 100644 100644 a b file\0"
            )
            .as_bytes()),
        ),
        ("rev-parse", oid(NEW_HEAD)),
    ]);
    let result = git.rollback(&id, &scope, &["file".into()]).await;
    assert!(
        matches!(&result, Err(GitError::Unavailable(reason)) if reason.contains("HEAD changed")),
        "{result:?}"
    );
    assert!(
        !exec
            .calls
            .lock()
            .unwrap()
            .iter()
            .any(|request| command(request).1 == "restore")
    );
}

#[tokio::test]
async fn head_message_reads_the_last_commit_message_and_none_before_one() {
    let (exec, git, id, scope) = setup([
        ("rev-parse", oid(OLD_HEAD)),
        ("log", ok(b"subject\n\nbody\n\n")),
    ]);
    assert_eq!(
        git.head_message(&id, &scope).await.unwrap().as_deref(),
        Some("subject\n\nbody")
    );
    let log = exec
        .calls
        .lock()
        .unwrap()
        .iter()
        .find(|request| command(request).1 == "log")
        .unwrap()
        .argv
        .clone();
    assert!(log.ends_with(&[
        "log".to_owned(),
        "-1".to_owned(),
        "--no-show-signature".to_owned(),
        "--format=%B".to_owned(),
        OLD_HEAD.to_owned(),
        "--".to_owned(),
    ]));
    let (_, git, id, scope) = setup([("rev-parse", output(1, b"", b""))]);
    assert_eq!(git.head_message(&id, &scope).await.unwrap(), None);
}

#[tokio::test]
async fn ignored_asks_check_ignore_and_treats_none_ignored_as_an_answer() {
    let (exec, git, id, scope) = setup([("check-ignore", ok(b"node_modules\0dist\0"))]);
    let asked = [
        "src".to_owned(),
        "node_modules".to_owned(),
        "dist".to_owned(),
    ];
    assert_eq!(
        git.ignored(&id, &scope, &asked).await.unwrap(),
        ["node_modules", "dist"]
    );
    let argv = exec
        .calls
        .lock()
        .unwrap()
        .iter()
        .find(|request| command(request).1 == "check-ignore")
        .unwrap()
        .argv
        .clone();
    assert!(argv.ends_with(&[
        "check-ignore".to_owned(),
        "-z".to_owned(),
        "--".to_owned(),
        "dist".to_owned(),
        "node_modules".to_owned(),
        "src".to_owned(),
    ]));
    // Exit 1: nothing among the paths is ignored.
    let (_, git, id, scope) = setup([("check-ignore", output(1, b"", b""))]);
    assert_eq!(
        git.ignored(&id, &scope, &asked).await.unwrap(),
        Vec::<String>::new()
    );
    // Nothing asked, nothing run; a path leaving the repository is refused.
    let (exec, git, id, scope) = setup([]);
    assert_eq!(
        git.ignored(&id, &scope, &[]).await.unwrap(),
        Vec::<String>::new()
    );
    assert!(exec.calls.lock().unwrap().is_empty());
    assert!(
        git.ignored(&id, &scope, &["../outside".to_owned()])
            .await
            .is_err()
    );
}
