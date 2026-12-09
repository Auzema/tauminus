// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The M7 editor and Git boundary on a saved host, using a throwaway repository on sshd.
use super::*;
use std::path::Path;
use std::sync::Mutex;
use tauminus_app::ports::{Admission, FsError};
use tauminus_app::project_files::contract::project_files_for_test;
use tauminus_app::project_files::{
    Baseline, Expected, ProjectFilesError, ProjectScope, ReadOutcome, SaveGate, WriteOptions,
};
use tauminus_app::{Connections, GitChanges, SshHosts};
use tauminus_domain::{
    GuardSettings, Host, HostName, HostRef, Inventory, Label, OsFamily, ProjectId,
};

const FILE: &str = "README.md";
const ORIGINAL: &str = "# Demo\n";
const EDIT: &str = "# Demo\nDocument the editor workflow.\n";

struct Repository {
    _server: Sshd,
    client: Client,
    login: Login,
    connections: Arc<Connections>,
    scope: ProjectScope,
}

impl Repository {
    async fn start(subsystem: &str) -> Option<Self> {
        let binary = sshd_binary()?;
        let client = Client::new("");
        let key = client.user_key("id", "");
        let sshd = Sshd::start(
            &binary,
            &[&client.scratch.path("id.pub")],
            None,
            SshdOptions {
                extra: vec![format!("Subsystem sftp {subsystem}")],
                ..SshdOptions::default()
            },
        );
        let host = HostId::parse("dev-box").unwrap();
        let target = target(sshd.endpoint(), vec![], Route::Direct, key_auth(&[key]));
        let login = Login::new(host.clone(), target, None, Arc::default());
        let connections = Arc::new(Connections::new(Arc::new(client.connector.clone())));
        let root = client.scratch.path("demo");
        std::fs::create_dir(&root).unwrap();
        let scope = ProjectScope {
            host: HostRef::Saved(host),
            root: HostPath::parse(OsFamily::Posix, root.to_str().unwrap()).unwrap(),
        };
        let repo = Self {
            _server: sshd,
            client,
            login,
            connections,
            scope,
        };
        repo.git(&["init", "-q", "-b", "main"]).await;
        repo.git(&["config", "user.name", "Demo"]).await;
        repo.git(&["config", "user.email", "demo@example.invalid"])
            .await;
        repo.git(&["config", "commit.gpgsign", "false"]).await;
        std::fs::write(repo.file(), ORIGINAL).unwrap();
        repo.git(&["add", "--", FILE]).await;
        repo.git(&["commit", "-qm", "Initial README"]).await;
        Some(repo)
    }

    fn file(&self) -> std::path::PathBuf {
        self.client.scratch.path("demo").join(FILE)
    }

    async fn git(&self, args: &[&str]) -> String {
        let result = tokio::process::Command::new("git")
            .args(args)
            .current_dir(Path::new(self.scope.root.as_str()))
            .output()
            .await
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    }

    async fn files(&self) -> tauminus_app::ProjectFiles {
        let connection = self
            .connections
            .acquire(&self.login, prompter(&ScriptedPrompter::trust()))
            .await
            .unwrap();
        project_files_for_test(
            connection.open_project_fs().await.unwrap(),
            tauminus_pty::create_download_stage,
        )
    }

    async fn baseline(&self, files: &tauminus_app::ProjectFiles) -> Baseline {
        let ReadOutcome::Text {
            entry,
            bytes,
            sha256,
            ..
        } = files.read(&self.scope, FILE, None).await.unwrap()
        else {
            panic!("README is not editable")
        };
        assert_eq!(bytes, ORIGINAL.as_bytes());
        Baseline {
            size: entry.size,
            modified: entry.modified,
            sha256,
        }
    }
}

#[tokio::test]
async fn demo_m7_commits_the_editor_bytes_through_saved_host_git() {
    let Some(repo) = Repository::start("internal-sftp").await else {
        return;
    };
    let files = repo.files().await;
    let base = repo.baseline(&files).await;
    files
        .save(
            &repo.scope,
            FILE,
            EDIT,
            WriteOptions::default(),
            &Expected::Baseline(base),
            None,
        )
        .await
        .unwrap();
    let access = Arc::new(SshHosts::new(
        Arc::new(DemoLogin(repo.login.clone())),
        repo.connections.clone(),
    ));
    access
        .connect(&repo.scope.host, prompter(&ScriptedPrompter::trust()))
        .await
        .unwrap();
    let git = GitChanges::new(access);
    let project = ProjectId::parse("demo").unwrap();
    git.stage(&project, &repo.scope, &[FILE.into()])
        .await
        .unwrap();
    assert_eq!(repo.git(&["show", ":README.md"]).await, EDIT);
    git.commit(&project, &repo.scope, "Document the editor workflow")
        .await
        .unwrap();
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s"]).await.trim_end(),
        "Document the editor workflow"
    );
    assert_eq!(repo.git(&["show", "HEAD:README.md"]).await, EDIT);
    assert!(repo.git(&["status", "--porcelain"]).await.is_empty());
}

#[tokio::test]
async fn demo_m7_conflicting_hash_and_missing_rename_over_preserve_the_original() {
    let Some(repo) = Repository::start("internal-sftp -P posix-rename").await else {
        return;
    };
    let files = repo.files().await;
    let base = repo.baseline(&files).await;
    let expected = Expected::Baseline(base.clone());
    let modified = std::fs::metadata(repo.file()).unwrap().modified().unwrap();
    // Give the competing writer the same byte count and modification time.
    let changed = "# Edit\n";
    std::fs::write(repo.file(), changed).unwrap();
    std::fs::File::open(repo.file())
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let conflict = files
        .save(
            &repo.scope,
            FILE,
            EDIT,
            WriteOptions::default(),
            &expected,
            None,
        )
        .await;
    assert!(
        matches!(conflict, Err(ProjectFilesError::Conflict { ref observed })
        if observed.size == base.size && observed.modified == base.modified && observed.sha256 != base.sha256),
        "{conflict:?}"
    );
    assert_eq!(std::fs::read_to_string(repo.file()).unwrap(), changed);
    std::fs::write(repo.file(), ORIGINAL).unwrap();
    let fresh = Expected::Baseline(repo.baseline(&files).await);
    let result = files
        .save(
            &repo.scope,
            FILE,
            EDIT,
            WriteOptions::default(),
            &fresh,
            None,
        )
        .await;
    assert!(
        matches!(&result, Err(ProjectFilesError::Fs(FsError::CannotReplace { reason, .. })) if reason.contains("posix-rename")),
        "{result:?}"
    );
    assert_eq!(std::fs::read_to_string(repo.file()).unwrap(), ORIGINAL);
    assert!(
        repo.git(&["status", "--porcelain", "--untracked-files=all"])
            .await
            .is_empty()
    );
}

struct AutoSavePolicy {
    inventory: Arc<Mutex<Inventory>>,
    host: HostId,
}

impl SaveGate for AutoSavePolicy {
    fn check(&self) -> BoxFuture<'_, Result<(), String>> {
        let admission = self.admission();
        Box::pin(async move { admission() })
    }
    fn admission(&self) -> Admission {
        let inventory = self.inventory.clone();
        let host = self.host.clone();
        Box::new(move || {
            let guarded = inventory
                .lock()
                .unwrap()
                .guarded(&host)
                .map_err(|e| e.to_string())?;
            if guarded {
                Err("Host is guarded".into())
            } else {
                Ok(())
            }
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardAt {
    Recheck,
    Rename,
}

/// Trigger the inventory edit at the selected save boundary on the loopback server.
struct StagedPolicy {
    policy: AutoSavePolicy,
    guard_at: GuardAt,
    checks: Mutex<usize>,
    enable_guard: Arc<dyn Fn() + Send + Sync>,
}

impl SaveGate for StagedPolicy {
    fn check(&self) -> BoxFuture<'_, Result<(), String>> {
        let mut checks = self.checks.lock().unwrap();
        *checks += 1;
        if *checks == 2 && self.guard_at == GuardAt::Recheck {
            (self.enable_guard)();
        }
        self.policy.check()
    }

    fn admission(&self) -> Admission {
        let admit = self.policy.admission();
        let guard_at = self.guard_at;
        let enable_guard = Arc::clone(&self.enable_guard);
        Box::new(move || {
            if guard_at == GuardAt::Rename {
                enable_guard();
            }
            admit()
        })
    }
}

async fn save_after_staged_policy_change(guard_at: GuardAt) {
    let Some(repo) = Repository::start("internal-sftp").await else {
        return;
    };
    let files = repo.files().await;
    let expected = Expected::Baseline(repo.baseline(&files).await);
    let mut host = Host::new(
        repo.login.host.clone(),
        Label::parse("dev-box").unwrap(),
        HostName::parse("localhost").unwrap(),
    );
    let inventory = Arc::new(Mutex::new(
        Inventory::new(vec![], vec![host.clone()]).unwrap(),
    ));
    let policy = AutoSavePolicy {
        inventory: inventory.clone(),
        host: host.id.clone(),
    };
    let file = repo.file();
    host.settings.guard = GuardSettings::new(Some(true), vec![], vec![]).unwrap();
    let gate = StagedPolicy {
        policy,
        guard_at,
        checks: Mutex::new(0),
        enable_guard: Arc::new(move || {
            // Inspect the sshd's actual directory before changing the saved host.
            let stages: Vec<_> = std::fs::read_dir(file.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".README.md.tauminus-save-")
                })
                .collect();
            assert_eq!(stages.len(), 1);
            assert_eq!(std::fs::read(stages[0].path()).unwrap(), EDIT.as_bytes());
            assert_eq!(std::fs::read(&file).unwrap(), ORIGINAL.as_bytes());
            inventory.lock().unwrap().put_host(host.clone()).unwrap();
        }),
    };
    let result = files
        .save(
            &repo.scope,
            FILE,
            EDIT,
            WriteOptions::default(),
            &expected,
            Some(&gate),
        )
        .await;
    assert!(
        matches!(result, Err(ProjectFilesError::NotEligible(ref reason)) if reason == "Host is guarded"),
        "{result:?}"
    );
    assert_eq!(*gate.checks.lock().unwrap(), 2);
    assert_eq!(std::fs::read(repo.file()).unwrap(), ORIGINAL.as_bytes());
    assert!(
        repo.git(&["status", "--porcelain", "--untracked-files=all"])
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn demo_m7_guard_at_the_staged_recheck_discards_the_edit() {
    save_after_staged_policy_change(GuardAt::Recheck).await;
}

#[tokio::test]
async fn demo_m7_guard_at_rename_admission_discards_the_edit() {
    save_after_staged_policy_change(GuardAt::Rename).await;
}

#[tokio::test]
async fn demo_m7_enabling_the_guard_while_an_edit_is_pending_keeps_it_unsaved() {
    let Some(repo) = Repository::start("internal-sftp").await else {
        return;
    };
    let files = repo.files().await;
    let base = Expected::Baseline(repo.baseline(&files).await);
    let mut host = Host::new(
        repo.login.host.clone(),
        Label::parse("dev-box").unwrap(),
        HostName::parse("localhost").unwrap(),
    );
    let inventory = Arc::new(Mutex::new(
        Inventory::new(vec![], vec![host.clone()]).unwrap(),
    ));
    let gate = AutoSavePolicy {
        inventory: inventory.clone(),
        host: host.id.clone(),
    };
    assert!(gate.check().await.is_ok());

    // Release the pending automatic save after the user has changed this saved host's policy.
    let (elapsed, delay) = tokio::sync::oneshot::channel();
    let scope = repo.scope.clone();
    let save = tokio::spawn(async move {
        delay.await.unwrap();
        files
            .save(
                &scope,
                FILE,
                EDIT,
                WriteOptions::default(),
                &base,
                Some(&gate),
            )
            .await
    });
    host.settings.guard = GuardSettings::new(Some(true), vec![], vec![]).unwrap();
    inventory.lock().unwrap().put_host(host).unwrap();
    elapsed.send(()).unwrap();
    assert!(
        matches!(save.await.unwrap(), Err(ProjectFilesError::NotEligible(ref reason)) if reason == "Host is guarded")
    );
    assert_eq!(std::fs::read_to_string(repo.file()).unwrap(), ORIGINAL);
    assert!(
        repo.git(&["status", "--porcelain", "--untracked-files=all"])
            .await
            .is_empty()
    );
}
