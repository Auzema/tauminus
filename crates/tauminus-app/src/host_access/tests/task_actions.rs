// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Reviewed merge, push and conflict resolution for a task checkout on a saved host.
//! Every command goes through the SSH adapter's exec channels into a POSIX shell and
//! real Git on this machine, so the remote scripts run as they would on the host.

use super::*;
use crate::{TaskCheckout, TaskWorktreeError};
use std::path::{Path, PathBuf};
use tauminus_domain::{Project, ProjectId};

/// A project list whose guard records how many host commands were sent while it was held.
/// Other windows wait for that lock for at most two seconds.
struct SavedProjects {
    list: StdMutex<ProjectList>,
    commands: Arc<StdMutex<Vec<String>>>,
    spans: Arc<StdMutex<Vec<usize>>>,
    /// Holds taken so far.
    holds: AtomicUsize,
    /// From this hold on, the held list no longer has the project, as when another window
    /// removed it after the reads that do not hold the list.
    gone_from_hold: StdMutex<Option<usize>>,
}

struct HeldProject {
    from: usize,
    commands: Arc<StdMutex<Vec<String>>>,
    spans: Arc<StdMutex<Vec<usize>>>,
}

impl Drop for HeldProject {
    fn drop(&mut self) {
        let sent = self.commands.lock().unwrap().len() - self.from;
        self.spans.lock().unwrap().push(sent);
    }
}

impl ProjectStore for SavedProjects {
    fn hold_project<'a>(
        &'a self,
        id: &'a ProjectId,
    ) -> BoxFuture<'a, Result<(crate::ports::StoreLock, Option<Project>), StoreError>> {
        let hold = self.holds.fetch_add(1, Ordering::SeqCst);
        let gone = self
            .gone_from_hold
            .lock()
            .unwrap()
            .is_some_and(|from| hold >= from);
        let project = if gone {
            None
        } else {
            self.list.lock().unwrap().get(id).cloned()
        };
        let guard = HeldProject {
            from: self.commands.lock().unwrap().len(),
            commands: Arc::clone(&self.commands),
            spans: Arc::clone(&self.spans),
        };
        Box::pin(async move { Ok((Box::new(guard) as crate::ports::StoreLock, project)) })
    }
    fn read_committed(&self) -> BoxFuture<'_, Result<ProjectList, StoreError>> {
        self.load()
    }
    fn load(&self) -> BoxFuture<'_, Result<ProjectList, StoreError>> {
        let list = self.list.lock().unwrap().clone();
        Box::pin(async move { Ok(list) })
    }
    fn save<'a>(&'a self, projects: &'a ProjectList) -> BoxFuture<'a, Result<(), StoreError>> {
        *self.list.lock().unwrap() = projects.clone();
        Box::pin(async { Ok(()) })
    }
    fn new_id(&self) -> String {
        "saved".into()
    }
}

/// A project on the saved host `web` with one task checkout, `task/review`.
struct SshTask {
    base: PathBuf,
    root: PathBuf,
    checkout: PathBuf,
    home: PathBuf,
    rig: Rig,
    ssh: Arc<SshHosts>,
    projects: Projects,
    id: ProjectId,
    identity: String,
    spans: Arc<StdMutex<Vec<usize>>>,
    store: Arc<SavedProjects>,
}

#[expect(
    clippy::disallowed_methods,
    reason = "fixture setup runs before and between the awaited calls under test"
)]
fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim_end().to_owned()
}

#[expect(
    clippy::disallowed_methods,
    reason = "fixture setup runs before and between the awaited calls under test"
)]
/// `git init` in `dir`, with `ref_format` when given. False when this Git refuses it.
fn git_init(dir: &Path, ref_format: Option<&str>) -> bool {
    let format = ref_format.map(|format| format!("--ref-format={format}"));
    std::process::Command::new("git")
        .current_dir(dir)
        .args(["init", "-q", "-b", "main"])
        .args(format)
        .output()
        .unwrap()
        .status
        .success()
}

impl SshTask {
    async fn new(tag: &str) -> Self {
        Self::with_ref_format(tag, None)
            .await
            .expect("Git creates a files repository")
    }

    /// A task fixture whose repository uses `ref_format`; `None` when this Git cannot
    /// create one.
    async fn with_ref_format(tag: &str, ref_format: Option<&str>) -> Option<Self> {
        let base = std::env::temp_dir().join(format!("tm-ssh-task-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("demo");
        let home = base.join("home");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(home.join("tmp")).unwrap();
        if !git_init(&root, ref_format) {
            let _ = std::fs::remove_dir_all(&base);
            return None;
        }
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.test"),
            ("commit.gpgSign", "false"),
            ("core.hooksPath", "/dev/null"),
        ] {
            git(&root, &["config", key, value]);
        }
        std::fs::write(root.join("tracked.txt"), "base").unwrap();
        git(&root, &["add", "tracked.txt"]);
        git(&root, &["commit", "-qm", "base"]);
        git(&root, &["branch", "integration"]);
        let checkout = base.join("demo-task-review");
        git(
            &root,
            &[
                "worktree",
                "add",
                "-qb",
                "task/review",
                checkout.to_str().unwrap(),
            ],
        );
        let rig = rig_with(false);
        *rig.conn.shell_home.lock().unwrap() = Some(home.clone());
        let book = Arc::new(
            HostBook::open(Arc::new(MemoryHosts::default()))
                .await
                .unwrap(),
        );
        book.edit(|i| {
            i.put_host(Host::new(
                HostId::parse("web").unwrap(),
                Label::parse("web").unwrap(),
                HostName::parse("web.internal").unwrap(),
            ))
        })
        .await
        .unwrap();
        let id = ProjectId::parse("saved-demo").unwrap();
        let spans = Arc::new(StdMutex::new(Vec::new()));
        let store = Arc::new(SavedProjects {
            list: StdMutex::default(),
            commands: Arc::clone(&rig.conn.commands),
            spans: Arc::clone(&spans),
            holds: AtomicUsize::default(),
            gone_from_hold: StdMutex::default(),
        });
        let mut list = ProjectList::default();
        list.add(
            id.clone(),
            rig.web.clone(),
            path(OsFamily::Posix, root.to_str().unwrap()),
            Label::parse("Demo").unwrap(),
            ProjectOrigin::Manual,
        )
        .unwrap();
        store.save(&list).await.unwrap();
        // The rig keeps the fake connection; the projects use the adapter it built.
        let ssh = Arc::new(SshHosts::new(
            Arc::clone(&rig.logins) as Arc<dyn LoginSource>,
            Arc::clone(&rig.hosts.connections),
        ));
        ssh.connect(&rig.web, Arc::new(NoPrompts)).await.unwrap();
        let projects = Projects::open(
            Arc::clone(&store) as Arc<dyn ProjectStore>,
            Arc::clone(&ssh) as Arc<dyn HostFolders>,
            Arc::clone(&ssh) as Arc<dyn HostExec>,
            book,
            None,
        )
        .await
        .unwrap();
        let mut task = Self {
            base,
            root,
            checkout,
            home,
            rig,
            ssh,
            projects,
            id,
            identity: String::new(),
            spans,
            store,
        };
        task.identity = task.list_identity().await;
        Some(task)
    }

    async fn list_identity(&self) -> String {
        let trees = self.projects.task_worktrees(&self.id).await.unwrap();
        let tree = trees
            .iter()
            .find(|tree| tree.branch == "task/review")
            .unwrap();
        tree.identity.clone().unwrap()
    }

    fn commit(&self, name: &str) -> String {
        std::fs::write(self.checkout.join("tracked.txt"), name).unwrap();
        git(&self.checkout, &["add", "tracked.txt"]);
        git(&self.checkout, &["commit", "-qm", name]);
        git(&self.checkout, &["rev-parse", "HEAD"])
    }

    async fn open(&self, identity: &str) -> Result<TaskCheckout, TaskWorktreeError> {
        self.projects
            .task_checkout(
                &self.id,
                self.root.to_str().unwrap(),
                "task/review",
                self.checkout.to_str().unwrap(),
                identity,
            )
            .await
    }

    async fn merge(
        &self,
        destination: &str,
        approved: Option<&str>,
    ) -> Result<String, TaskWorktreeError> {
        self.open(&self.identity)
            .await?
            .merge_to_branch("task/review", destination, approved)
            .await
    }

    async fn push(&self, approved: Option<&str>) -> Result<String, TaskWorktreeError> {
        self.open(&self.identity)
            .await?
            .push_branch(
                &self.projects,
                self.root.to_str().unwrap(),
                "task/review",
                approved,
            )
            .await
    }

    fn tip(&self, branch: &str) -> String {
        git(&self.root, &["rev-parse", branch])
    }

    fn registrations(&self) -> String {
        git(&self.root, &["worktree", "list", "--porcelain"])
    }

    /// Private folders the remote scripts made and did not remove.
    fn leftovers(&self) -> Vec<String> {
        std::fs::read_dir(self.home.join("tmp"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with("tm-branch") || name.starts_with("tm-transport"))
            .collect()
    }

    /// Hold every exec channel of the live connection, as three running commands would.
    fn occupy(&self) -> OwnedSemaphorePermit {
        let channels = self.ssh.exec_channels(
            &HostId::parse("web").unwrap(),
            &(Arc::clone(&self.rig.conn) as Arc<dyn SshConnection>),
        );
        Arc::clone(&channels.active)
            .try_acquire_many_owned(3)
            .unwrap()
    }

    /// Commands sent while the project list was held, one entry per hold, since the last call.
    fn holds(&self) -> Vec<usize> {
        std::mem::take(&mut *self.spans.lock().unwrap())
    }

    fn sent(&self) -> usize {
        self.rig.conn.commands.lock().unwrap().len()
    }
}

impl Drop for SshTask {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.base);
    }
}

#[tokio::test]
async fn ssh_task_merge_writes_only_the_reviewed_destination_on_its_host() {
    let t = SshTask::new("merge").await;
    let original = t.tip("integration");
    let head = t.commit("one");
    git(&t.root, &["branch", "other"]);

    // Reviewing writes nothing. Leaving the review there (Cancel) is the same as never confirming.
    let preview = t.merge("integration", None).await.unwrap();
    assert!(preview.contains("Fast-forward integration"), "{preview}");
    assert!(preview.contains("tracked.txt"), "{preview}");
    assert_eq!(t.tip("integration"), original);

    // The approval names its destination: another destination with it is refused.
    assert!(matches!(
        t.merge("other", Some(&preview)).await,
        Err(TaskWorktreeError::ActionChanged)
    ));
    assert_eq!(t.tip("other"), original);

    // A destination that moved after the review is refused.
    let moved = t.commit("moved");
    let stale = t.merge("integration", None).await.unwrap();
    git(&t.root, &["branch", "-f", "integration", &head]);
    assert!(matches!(
        t.merge("integration", Some(&stale)).await,
        Err(TaskWorktreeError::ActionChanged)
    ));
    assert_eq!(t.tip("integration"), head);
    git(&t.root, &["branch", "-f", "integration", &original]);

    let registrations = t.registrations();
    let fresh = t.merge("integration", None).await.unwrap();
    t.holds();
    t.merge("integration", Some(&fresh)).await.unwrap();
    // The resolution releases the project list before its first read. Only the
    // queued update holds it again.
    assert_eq!(t.holds(), [0, 1]);
    assert_eq!(t.tip("integration"), moved);
    assert_eq!(t.tip("other"), original);
    assert_eq!(
        t.registrations(),
        registrations,
        "the reservation is released"
    );
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
    assert_eq!(git(&t.root, &["rev-parse", "HEAD"]), original);
}

/// A reftable repository writes `ref: refs/heads/.invalid` in a linked worktree's `HEAD`
/// file. The SSH reservation asks Git which branch it holds, so an approved merge goes
/// through, leaves no registration, lock or private folder, and a second merge goes too
/// (12-R7).
#[tokio::test]
#[expect(clippy::print_stderr, reason = "says why the test checked nothing")]
async fn ssh_task_merge_in_a_reftable_repository_releases_its_reservation() {
    let Some(t) = SshTask::with_ref_format("merge-reftable", Some("reftable")).await else {
        eprintln!("skipped: this Git cannot create a reftable repository");
        return;
    };
    assert_eq!(
        git(&t.root, &["rev-parse", "--show-ref-format"]),
        "reftable"
    );
    for round in ["one", "two"] {
        let head = t.commit(round);
        let registrations = t.registrations();
        let preview = t.merge("integration", None).await.unwrap();
        t.merge("integration", Some(&preview)).await.unwrap();
        assert_eq!(t.tip("integration"), head, "{round}");
        assert_eq!(t.registrations(), registrations, "{round}");
        assert!(
            !git(&t.root, &["worktree", "list", "--porcelain"]).contains("locked"),
            "{round}"
        );
        assert!(t.leftovers().is_empty(), "{round}: {:?}", t.leftovers());
        let admin = t.root.join(".git/worktrees");
        let kept: Vec<_> = std::fs::read_dir(&admin)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(kept, ["demo-task-review"], "{round}");
    }
}

#[tokio::test]
async fn ssh_task_merge_refuses_a_destination_checked_out_at_dispatch() {
    let t = SshTask::new("merge-occupied").await;
    let original = t.tip("integration");
    t.commit("one");
    let preview = t.merge("integration", None).await.unwrap();
    let occupied = t.base.join("occupied");
    git(
        &t.root,
        &[
            "worktree",
            "add",
            "-q",
            occupied.to_str().unwrap(),
            "integration",
        ],
    );
    assert!(matches!(
        t.merge("integration", Some(&preview)).await,
        Err(TaskWorktreeError::ActionCheckedOut)
    ));
    assert_eq!(git(&occupied, &["rev-parse", "HEAD"]), original);

    // The adapter's reservation refuses the same claim when the app's check misses it.
    let bound = t.ssh.bind(&t.rig.web, true).await.unwrap();
    let common = t.root.join(".git");
    let mut request = crate::project_git::request(
        &path(OsFamily::Posix, t.checkout.to_str().unwrap()),
        &["update-ref", "--no-deref", "--stdin"],
        1024,
        Duration::from_secs(30),
    )
    .with_stderr(2048);
    let head = t.tip("task/review");
    request.stdin = Some(
        format!("start\nupdate refs/heads/integration {head} {original}\nprepare\ncommit\n")
            .into_bytes(),
    );
    request.atomic_stdin = true;
    let out = bound
        .run_git_branch_merge(
            request.clone(),
            common.to_str().unwrap().to_owned(),
            "integration".into(),
        )
        .await
        .unwrap();
    assert_eq!(out.code, Some(120));
    assert_eq!(t.tip("integration"), original);
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());

    // A checkout replaced after the review fails its pin before Git registers anything.
    git(&t.root, &["worktree", "remove", occupied.to_str().unwrap()]);
    let registrations = t.registrations();
    request.pins = vec![PathPin::Dir {
        path: t.checkout.to_str().unwrap().to_owned(),
        id: DirIdentity {
            device: 0,
            inode: 0,
        },
    }];
    let changed = bound
        .run_git_branch_merge(
            request,
            common.to_str().unwrap().to_owned(),
            "integration".into(),
        )
        .await;
    assert!(
        matches!(changed, Err(ExecError::ScopeChanged(_))),
        "{changed:?}"
    );
    assert_eq!(t.registrations(), registrations);
    assert_eq!(t.tip("integration"), original);
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
}

#[tokio::test]
async fn ssh_task_merge_refuses_a_changed_selection_or_a_reconnected_host() {
    let t = SshTask::new("merge-selection").await;
    let original = t.tip("integration");
    t.commit("one");
    let preview = t.merge("integration", None).await.unwrap();

    // Another task checkout selected with this approval: its own preview differs.
    let second = t.base.join("demo-task-second");
    git(
        &t.root,
        &[
            "worktree",
            "add",
            "-qb",
            "task/second",
            second.to_str().unwrap(),
        ],
    );
    std::fs::write(second.join("tracked.txt"), "second").unwrap();
    git(&second, &["commit", "-qam", "second"]);
    let trees = t.projects.task_worktrees(&t.id).await.unwrap();
    let other = trees
        .iter()
        .find(|tree| tree.branch == "task/second")
        .unwrap();
    let selected = t
        .projects
        .task_checkout(
            &t.id,
            t.root.to_str().unwrap(),
            "task/second",
            second.to_str().unwrap(),
            other.identity.as_deref().unwrap(),
        )
        .await
        .unwrap();
    assert!(matches!(
        selected
            .merge_to_branch("task/second", "integration", Some(&preview))
            .await,
        Err(TaskWorktreeError::ActionChanged)
    ));
    // The reviewed identity does not open the other checkout either.
    assert!(matches!(
        t.projects
            .task_checkout(
                &t.id,
                t.root.to_str().unwrap(),
                "task/second",
                second.to_str().unwrap(),
                &t.identity,
            )
            .await,
        Err(TaskWorktreeError::Selection)
    ));
    assert_eq!(t.tip("integration"), original);

    // The host reconnects between the review and the confirmation: the reviewed
    // identity belongs to the old connection, so nothing is sent to the new one.
    let fresh = Arc::new(FakeConn::default());
    *fresh.sftp.home.lock().unwrap() = "/home/ops".to_owned();
    *fresh.shell_home.lock().unwrap() = Some(t.home.clone());
    t.rig.conn.ended.store(true, Ordering::SeqCst);
    *t.rig.connector.conn.lock().unwrap() = Arc::clone(&fresh);
    t.ssh
        .connect(&t.rig.web, Arc::new(NoPrompts))
        .await
        .unwrap();
    let before = fresh.commands.lock().unwrap().len();
    assert!(matches!(
        t.merge("integration", Some(&preview)).await,
        Err(TaskWorktreeError::Selection)
    ));
    assert_eq!(
        fresh.commands.lock().unwrap().len(),
        before,
        "the new connection ran nothing"
    );
    assert_eq!(t.tip("integration"), original);
}

#[tokio::test]
async fn ssh_task_merge_on_a_busy_connection_writes_nothing_and_can_be_retried() {
    let t = SshTask::new("merge-busy").await;
    let original = t.tip("integration");
    let head = t.commit("one");
    let preview = t.merge("integration", None).await.unwrap();
    let channels = t.occupy();
    let before = t.sent();
    assert!(matches!(
        t.merge("integration", Some(&preview)).await,
        Err(TaskWorktreeError::HostBusy)
    ));
    assert_eq!(t.sent(), before, "the busy connection ran nothing");
    assert_eq!(t.tip("integration"), original);

    // Busy at the write itself: the adapter admits the whole merge as one command.
    drop(channels);
    let bound = t.ssh.bind(&t.rig.web, true).await.unwrap();
    let channels = t.occupy();
    let before = t.sent();
    let request = crate::project_git::request(
        &path(OsFamily::Posix, t.checkout.to_str().unwrap()),
        &["update-ref", "--no-deref", "--stdin"],
        1024,
        Duration::from_secs(30),
    )
    .with_stdin(format!("update refs/heads/integration {head} {original}\n").into_bytes());
    let mut request = request;
    request.atomic_stdin = true;
    let refused = bound
        .run_git_branch_merge(
            request,
            t.root.join(".git").to_str().unwrap().to_owned(),
            "integration".into(),
        )
        .await
        .unwrap_err();
    assert!(refused.is_busy(), "{refused:?}");
    assert_eq!(t.sent(), before);
    drop(channels);

    // The same approval works once a channel is free.
    t.merge("integration", Some(&preview)).await.unwrap();
    assert_eq!(t.tip("integration"), head);
}

#[tokio::test]
async fn concurrent_ssh_task_merges_write_once() {
    let t = SshTask::new("merge-race").await;
    let head = t.commit("one");
    let registrations = t.registrations();
    let preview = t.merge("integration", None).await.unwrap();
    let (first, second) = tokio::join!(
        t.merge("integration", Some(&preview)),
        t.merge("integration", Some(&preview))
    );
    assert_eq!(
        usize::from(first.is_ok()) + usize::from(second.is_ok()),
        1,
        "{first:?} {second:?}"
    );
    assert_eq!(t.tip("integration"), head);
    assert_eq!(t.registrations(), registrations);
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
}

struct Daemon(std::process::Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Daemon {
    /// Serve `remote` over git:// on a free loopback port, with pushes enabled.
    async fn serve(base: &Path, remote: &Path) -> (Self, u16) {
        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        // `git daemon` runs `git-daemon` as its child, which outlives a kill of `git`: start
        // the daemon itself, so `Drop` kills and reaps the process that listens.
        let exec_path = git(base, &["--exec-path"]);
        let daemon = Self(
            std::process::Command::new(Path::new(&exec_path).join("git-daemon"))
                .args([
                    "--listen=127.0.0.1",
                    &format!("--port={port}"),
                    "--export-all",
                    "--enable=receive-pack",
                    &format!("--base-path={}", base.display()),
                    remote.to_str().unwrap(),
                ])
                .spawn()
                .unwrap(),
        );
        let until = std::time::Instant::now() + Duration::from_secs(8);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                std::time::Instant::now() < until,
                "Git daemon did not start"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        (daemon, port)
    }
}

#[tokio::test]
async fn ssh_task_push_refuses_a_loopback_origin_and_transports_from_a_private_directory() {
    let t = SshTask::new("push").await;
    let head = t.commit("one");
    let remote = t.base.join("fixture.git");
    git(&t.base, &["init", "-q", "--bare", remote.to_str().unwrap()]);
    let (daemon, port) = Daemon::serve(&t.base, &remote).await;
    let url = format!("git://127.0.0.1:{port}/fixture.git");
    git(&t.root, &["remote", "add", "origin", &url]);
    let refs = || git(&remote, &["for-each-ref"]);

    // Other accounts on an SSH host can serve its loopback interface: refuse git://.
    let sent = t.sent();
    assert!(matches!(
        t.push(None).await,
        Err(TaskWorktreeError::RemotePushDestination)
    ));
    assert!(matches!(
        t.push(Some("Push refs/heads/task/review")).await,
        Err(TaskWorktreeError::RemotePushDestination)
    ));
    assert!(t.sent() > sent, "the origin was read on the host");
    assert_eq!(refs(), "", "nothing reached the origin");

    // The transport the approved push uses: a private Git directory holding only
    // the source's objects, admitted as one channel.
    let bound = t.ssh.bind(&t.rig.web, true).await.unwrap();
    let transport = |args: &[&str]| {
        let mut argv: Vec<String> = [
            "git",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "credential.helper=",
        ]
        .map(str::to_owned)
        .into();
        argv.extend(args.iter().map(|arg| (*arg).to_owned()));
        let mut request = ExecRequest::new(argv)
            .limited(16384, Duration::from_secs(45))
            .with_stderr(2048);
        request.env = vec![
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("GIT_ALLOW_PROTOCOL".into(), "git".into()),
        ];
        request
    };
    let common = t.root.join(".git").to_str().unwrap().to_owned();
    let refspec = format!("{head}:refs/heads/task/review");
    let push = ["push", "--porcelain", "--", url.as_str(), refspec.as_str()];
    let channels = t.occupy();
    let sent = t.sent();
    let refused = bound
        .run_git_transport(transport(&push), common.clone(), false, None)
        .await
        .unwrap_err();
    assert!(refused.is_busy(), "{refused:?}");
    assert_eq!(t.sent(), sent, "the busy connection ran nothing");
    drop(channels);
    assert_eq!(refs(), "");

    let out = bound
        .run_git_transport(transport(&push), common.clone(), false, None)
        .await
        .unwrap();
    assert_eq!(
        out.code,
        Some(0),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let listed = bound
        .run_git_transport(
            transport(&["ls-remote", "--refs", "--", url.as_str()]),
            common,
            false,
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        String::from_utf8(listed.stdout).unwrap(),
        format!("{head}\trefs/heads/task/review\n")
    );
    assert_eq!(git(&remote, &["rev-parse", "refs/heads/task/review"]), head);
    assert_eq!(
        refs().lines().count(),
        1,
        "only the pushed branch exists on the origin"
    );
    assert!(t.leftovers().is_empty(), "{:?}", t.leftovers());
    // The daemon's own process is the one stopped: nothing listens on its port afterwards.
    drop(daemon);
    assert!(std::net::TcpStream::connect(("127.0.0.1", port)).is_err());
}

/// Reads this machine's files, as the host's file session would on the host.
struct DiskFs;

struct DiskFile(Vec<u8>);

impl crate::ports::ProjectReadHandle for DiskFile {
    fn stat(&self) -> BoxFuture<'_, Result<crate::ports::FsStat, FsError>> {
        Box::pin(async { Err(FsError::Unsupported("stat".into())) })
    }
    fn read_at(&self, offset: u64, len: u64) -> BoxFuture<'_, Result<Vec<u8>, FsError>> {
        let start = usize::try_from(offset).unwrap().min(self.0.len());
        let end = start
            .saturating_add(usize::try_from(len).unwrap())
            .min(self.0.len());
        let bytes = self.0[start..end].to_vec();
        Box::pin(async move { Ok(bytes) })
    }
}

fn unsupported<T: Send + 'static>() -> BoxFuture<'static, Result<T, FsError>> {
    Box::pin(async { Err(FsError::Unsupported("not used by conflict review".into())) })
}

impl ProjectFs for DiskFs {
    fn bind_root(
        self: Arc<Self>,
        _root: &str,
    ) -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, FsError>> {
        Box::pin(async move { Ok(self as Arc<dyn ProjectFs>) })
    }
    fn family(&self) -> OsFamily {
        OsFamily::Posix
    }
    fn canonicalize<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<String, FsError>> {
        unsupported()
    }
    fn stat<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<crate::ports::FsStat, FsError>> {
        unsupported()
    }
    fn lstat<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<crate::ports::FsStat, FsError>> {
        unsupported()
    }
    fn list<'a>(&'a self, _dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteEntry>, FsError>> {
        unsupported()
    }
    fn open_read<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn crate::ports::ProjectReadHandle>, FsError>> {
        let bytes = std::fs::read(path);
        Box::pin(async move {
            bytes
                .map(|bytes| Box::new(DiskFile(bytes)) as Box<dyn crate::ports::ProjectReadHandle>)
                .map_err(|error| FsError::Io(error.to_string()))
        })
    }
    fn probe_writable<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        unsupported()
    }
    fn staged_write_actions(
        &self,
        _staged_path: &str,
        _size: u64,
        _mode: Option<u32>,
    ) -> Vec<crate::ports::HostAction> {
        Vec::new()
    }
    fn write_staged<'a>(
        &'a self,
        _staged_path: &'a str,
        _data: &'a [u8],
        _mode: Option<u32>,
    ) -> BoxFuture<'a, Result<Box<dyn crate::ports::ProjectStage>, FsError>> {
        unsupported()
    }
    fn copy_to_staged<'a>(
        &'a self,
        _from: &'a str,
        _staged_to: &'a str,
        _mode: Option<u32>,
    ) -> BoxFuture<'a, Result<Box<dyn crate::ports::ProjectStage>, FsError>> {
        unsupported()
    }
    fn rename_no_replace<'a>(
        &'a self,
        _from: &'a str,
        _to: &'a str,
    ) -> BoxFuture<'a, Result<(), FsError>> {
        unsupported()
    }
    fn rename_replace<'a>(
        &'a self,
        _from: &'a str,
        _to: &'a str,
    ) -> BoxFuture<'a, Result<(), FsError>> {
        unsupported()
    }
    fn mkdir<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        unsupported()
    }
    fn create_empty_file<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<(), FsError>> {
        unsupported()
    }
}

fn write_index(checkout: &Path, records: &str) {
    use std::io::Write as _;
    let mut child = std::process::Command::new("git")
        .current_dir(checkout)
        .args(["update-index", "--index-info"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(records.as_bytes())
        .unwrap();
    assert!(child.wait().unwrap().success());
}

#[tokio::test]
async fn ssh_task_conflict_stages_only_the_approved_saved_file_on_its_host() {
    let t = SshTask::new("conflict").await;
    let checkout = &t.checkout;
    let theirs = git(&t.root, &["hash-object", "-w", "tracked.txt"]);
    std::fs::write(checkout.join("tracked.txt"), b"saved resolution\n").unwrap();
    let ours = git(checkout, &["hash-object", "-w", "tracked.txt"]);
    write_index(
        checkout,
        &format!(
            "0 {}\ttracked.txt\n100644 {ours} 2\ttracked.txt\n100644 {theirs} 3\ttracked.txt\n",
            "0".repeat(ours.len())
        ),
    );
    let unmerged = || git(checkout, &["ls-files", "-u", "--", "tracked.txt"]);
    let before = unmerged();
    let fs: Arc<dyn ProjectFs> = Arc::new(DiskFs);
    let selected = &t;
    let review = |approved: Option<String>| {
        let fs = Arc::clone(&fs);
        async move {
            selected
                .open(&selected.identity)
                .await
                .unwrap()
                .review_conflict("tracked.txt", approved.as_deref(), fs)
                .await
        }
    };

    // Review, then cancel: nothing is staged.
    let preview = review(None).await.unwrap();
    assert!(preview.contains("saved resolution"), "{preview}");
    assert_eq!(unmerged(), before);

    // The saved file changed after the review.
    std::fs::write(checkout.join("tracked.txt"), b"changed resolution\r\n").unwrap();
    assert!(review(Some(preview)).await.is_err());
    assert_eq!(unmerged(), before);

    // The index changed after the review.
    let stale = review(None).await.unwrap();
    std::fs::write(checkout.join("unrelated.txt"), b"keep this staged change").unwrap();
    git(checkout, &["add", "unrelated.txt"]);
    assert!(review(Some(stale)).await.is_err());
    assert_eq!(unmerged(), before);

    // A busy connection refuses before the host runs anything.
    let fresh = review(None).await.unwrap();
    let task = t.open(&t.identity).await.unwrap();
    let channels = t.occupy();
    let commands = t.sent();
    let refused = task
        .review_conflict("tracked.txt", Some(&fresh), Arc::clone(&fs))
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("too many commands"),
        "{refused}"
    );
    assert_eq!(t.sent(), commands);
    drop(channels);
    assert_eq!(unmerged(), before);

    task.review_conflict("tracked.txt", Some(&fresh), Arc::clone(&fs))
        .await
        .unwrap();
    assert_eq!(unmerged(), "");
    // The exact saved bytes, line ending included, without clean filters.
    let raw = git(checkout, &["hash-object", "--no-filters", "tracked.txt"]);
    assert_eq!(
        git(checkout, &["ls-files", "--stage", "--", "tracked.txt"]),
        format!("100644 {raw} 0\ttracked.txt")
    );
    assert_eq!(
        git(checkout, &["show", ":unrelated.txt"]),
        "keep this staged change"
    );
    assert_eq!(git(&t.root, &["show", ":tracked.txt"]), "base");
}

#[tokio::test]
async fn ssh_index_transaction_refuses_an_index_changed_after_its_review() {
    use std::os::unix::fs::MetadataExt as _;
    let t = SshTask::new("index-review").await;
    let checkout = &t.checkout;
    let git_dir = PathBuf::from(git(checkout, &["rev-parse", "--absolute-git-dir"]));
    let index = git_dir.join("index");
    let reviewed = {
        let meta = std::fs::metadata(&index).unwrap();
        crate::ports::GitIndexFingerprint {
            id: DirIdentity {
                device: meta.dev(),
                inode: meta.ino(),
            },
            sha256: crate::ports::sha256_hex(&std::fs::read(&index).unwrap()),
        }
    };
    let bound = t.ssh.bind(&t.rig.web, true).await.unwrap();
    assert_eq!(
        bound
            .fingerprint_git_index(index.to_str().unwrap())
            .await
            .unwrap(),
        reviewed
    );
    std::fs::write(checkout.join("unrelated.txt"), b"later").unwrap();
    git(checkout, &["add", "unrelated.txt"]);
    let staged = git(checkout, &["ls-files", "--stage"]);
    let blob = git(checkout, &["hash-object", "-w", "--stdin"]);
    let transaction = |reviewed_index| {
        let mut request = crate::project_git::request(
            &path(OsFamily::Posix, checkout.to_str().unwrap()),
            &["update-index", "-z", "--index-info"],
            1024,
            Duration::from_secs(30),
        )
        .with_stdin(format!("100644 {blob}\tother.txt\0").into_bytes())
        .with_stderr(4096);
        request.atomic_stdin = true;
        request.env_remove.push("GIT_INDEX_FILE".into());
        request.git_index_transaction = Some(crate::ports::GitIndexTransaction {
            reviewed_index,
            git_dir: git_dir.to_str().unwrap().to_owned(),
            common_dir: t.root.join(".git").to_str().unwrap().to_owned(),
            symbolic_ref: Some("refs/heads/task/review".into()),
            selection: None,
        });
        request
    };
    let refused = bound.run(transaction(Some(reviewed))).await;
    assert!(
        matches!(refused, Err(ExecError::ScopeChanged(_))),
        "{refused:?}"
    );
    assert_eq!(git(checkout, &["ls-files", "--stage"]), staged);
    assert!(!git_dir.join("index.lock").exists());

    let current = bound
        .fingerprint_git_index(index.to_str().unwrap())
        .await
        .unwrap();
    let out = bound.run(transaction(Some(current))).await.unwrap();
    assert_eq!(
        out.code,
        Some(0),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(git(checkout, &["ls-files", "--", "other.txt"]).contains("other.txt"));
}

#[tokio::test]
async fn ssh_task_conflict_refuses_a_parent_swapped_for_a_link_and_stages_a_nested_file() {
    let t = SshTask::new("conflict-nested").await;
    let checkout = &t.checkout;
    let nested = checkout.join("nested");
    std::fs::create_dir(&nested).unwrap();
    std::fs::write(nested.join("inner.txt"), b"saved nested resolution\n").unwrap();
    let ours = git(checkout, &["hash-object", "-w", "nested/inner.txt"]);
    let theirs = git(&t.root, &["hash-object", "-w", "tracked.txt"]);
    write_index(
        checkout,
        &format!("100644 {ours} 2\tnested/inner.txt\n100644 {theirs} 3\tnested/inner.txt\n"),
    );
    let unmerged = || git(checkout, &["ls-files", "-u", "--", "nested/inner.txt"]);
    let staged = || git(checkout, &["ls-files", "--stage"]);
    let fs: Arc<dyn ProjectFs> = Arc::new(DiskFs);
    let selected = &t;
    let review = |approved: Option<String>| {
        let fs = Arc::clone(&fs);
        async move {
            selected
                .open(&selected.identity)
                .await
                .unwrap()
                .review_conflict("nested/inner.txt", approved.as_deref(), fs)
                .await
        }
    };
    let preview = review(None).await.unwrap();
    assert!(preview.contains("saved nested resolution"), "{preview}");
    let before = staged();

    // After the review the parent becomes a link to the same folder outside the
    // checkout. The file, its bytes and the index are unchanged, so only the
    // containment check in the staging shell can see it.
    let outside = t.base.join("outside");
    std::fs::rename(&nested, &outside).unwrap();
    std::os::unix::fs::symlink(&outside, &nested).unwrap();
    let refused = review(Some(preview.clone())).await.unwrap_err();
    assert!(refused.to_string().contains("symbolic link"), "{refused}");
    assert_eq!(staged(), before, "nothing was staged");
    assert_ne!(unmerged(), "");

    std::fs::remove_file(&nested).unwrap();
    std::fs::rename(&outside, &nested).unwrap();
    let fresh = review(None).await.unwrap();
    assert_eq!(fresh, preview);
    review(Some(fresh)).await.unwrap();
    assert_eq!(unmerged(), "");
    let raw = git(
        checkout,
        &["hash-object", "--no-filters", "nested/inner.txt"],
    );
    assert_eq!(
        git(checkout, &["ls-files", "--stage", "--", "nested/inner.txt"]),
        format!("100644 {raw} 0\tnested/inner.txt")
    );
}

#[tokio::test]
async fn ssh_task_conflict_writes_nothing_when_the_project_is_gone_at_dispatch() {
    let t = SshTask::new("conflict-project").await;
    let checkout = &t.checkout;
    std::fs::write(checkout.join("tracked.txt"), b"ours\n").unwrap();
    let ours = git(checkout, &["hash-object", "-w", "tracked.txt"]);
    let theirs = git(&t.root, &["hash-object", "-w", "tracked.txt"]);
    write_index(
        checkout,
        &format!(
            "0 {}\ttracked.txt\n100644 {ours} 2\ttracked.txt\n100644 {theirs} 3\ttracked.txt\n",
            "0".repeat(ours.len())
        ),
    );
    // The saved resolution is in no Git object yet: staging it would write one.
    std::fs::write(checkout.join("tracked.txt"), b"resolved by hand\n").unwrap();
    let resolved = git(checkout, &["hash-object", "tracked.txt"]);
    let written = || {
        std::process::Command::new("git")
            .current_dir(checkout)
            .args(["cat-file", "-e", &resolved])
            .status()
            .unwrap()
            .success()
    };
    let staged = || git(checkout, &["ls-files", "--stage"]);
    let before = staged();
    let fs: Arc<dyn ProjectFs> = Arc::new(DiskFs);
    let preview = t
        .open(&t.identity)
        .await
        .unwrap()
        .review_conflict("tracked.txt", None, Arc::clone(&fs))
        .await
        .unwrap();
    assert!(preview.contains("resolved by hand"), "{preview}");

    // The project goes after the checkout was opened and confirmed: only the writes' own
    // dispatch, which takes the project list, can see it.
    let task = t.open(&t.identity).await.unwrap();
    *t.store.gone_from_hold.lock().unwrap() = Some(t.store.holds.load(Ordering::SeqCst));
    t.holds();
    let refused = task
        .review_conflict("tracked.txt", Some(&preview), Arc::clone(&fs))
        .await
        .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains(&TaskWorktreeError::ProjectChanged.to_string()),
        "{refused}"
    );
    assert_eq!(
        t.holds(),
        [0],
        "the first write took the project and sent nothing"
    );
    assert!(!written(), "no object was written");
    assert_eq!(staged(), before, "nothing was staged");

    // With the project back, the same approval stages the file, taking the project for each write.
    *t.store.gone_from_hold.lock().unwrap() = None;
    task.review_conflict("tracked.txt", Some(&preview), fs)
        .await
        .unwrap();
    assert_eq!(t.holds(), [1, 1]);
    assert!(written());
    assert_eq!(
        git(checkout, &["ls-files", "--stage", "--", "tracked.txt"]),
        format!("100644 {resolved} 0\ttracked.txt")
    );
}
